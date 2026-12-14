use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

const PM_HDR_MAGIC: &[u8; 8] = b"PMHDRv1\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HdrMergeReport {
    pub ok: bool,
    pub input_frames: usize,
    pub merged_frames: usize,
    pub dropped_frames: usize,
    pub headroom_stops: f32,
    #[serde(default)]
    pub frame_aligned_ratios: Vec<f32>,
    #[serde(default)]
    pub ref_noise_std: f32,
    #[serde(default)]
    pub merged_noise_std: f32,
    #[serde(default)]
    pub empirical_gain_ratios: Vec<f32>,
    #[serde(default)]
    pub dng_white_level: u32,
    #[serde(default)]
    pub dng_baseline_exposure: f32,
    #[serde(default)]
    pub highlight_dropped: usize,
    #[serde(default)]
    pub shadow_dropped: usize,
    #[serde(default)]
    pub base_partial_frames: usize,
    pub error: Option<String>,
}

/// In-memory Bayer RAW frame used for multi-frame alignment and HDR/denoise merging.
#[derive(Debug, Clone)]
pub struct RawBurstFrame {
    pub width: usize,
    pub height: usize,
    pub data: Vec<f32>,
    pub black: [f32; 4],
    pub white: [f32; 4],
    /// Relative exposure product (`exposure_time_sec * iso`). Larger means brighter capture.
    pub exposure_product: f32,
}

trait RawFramePixels: Sync {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn len(&self) -> usize;
    fn sample_f32(&self, idx: usize) -> f32;
    fn black(&self) -> [f32; 4];
    fn white(&self) -> [f32; 4];
    fn exposure_product(&self) -> f32;
}

impl RawFramePixels for RawBurstFrame {
    #[inline(always)]
    fn width(&self) -> usize { self.width }
    #[inline(always)]
    fn height(&self) -> usize { self.height }
    #[inline(always)]
    fn len(&self) -> usize { self.data.len() }
    #[inline(always)]
    fn sample_f32(&self, idx: usize) -> f32 { self.data[idx] }
    #[inline(always)]
    fn black(&self) -> [f32; 4] { self.black }
    #[inline(always)]
    fn white(&self) -> [f32; 4] { self.white }
    #[inline(always)]
    fn exposure_product(&self) -> f32 { self.exposure_product }
}

enum CompactRawData {
    U16(Vec<u16>),
    F32(Vec<f32>),
}

struct CompactRawFrame {
    width: usize,
    height: usize,
    data: CompactRawData,
    black: [f32; 4],
    white: [f32; 4],
    exposure_product: f32,
}

impl RawFramePixels for CompactRawFrame {
    #[inline(always)]
    fn width(&self) -> usize { self.width }
    #[inline(always)]
    fn height(&self) -> usize { self.height }
    #[inline(always)]
    fn len(&self) -> usize {
        match &self.data {
            CompactRawData::U16(v) => v.len(),
            CompactRawData::F32(v) => v.len(),
        }
    }
    #[inline(always)]
    fn sample_f32(&self, idx: usize) -> f32 {
        match &self.data {
            CompactRawData::U16(v) => v[idx] as f32,
            CompactRawData::F32(v) => v[idx],
        }
    }
    #[inline(always)]
    fn black(&self) -> [f32; 4] { self.black }
    #[inline(always)]
    fn white(&self) -> [f32; 4] { self.white }
    #[inline(always)]
    fn exposure_product(&self) -> f32 { self.exposure_product }
}


/// In-place pre-merge Bayer hot-pixel suppression for raw burst frames (zero full-frame copy).
/// Removes both isolated 1-pixel hot defects and 2-pixel paired clusters before pyramid alignment
/// and 8x8 DCT fusion so fixed-pattern ultrawide sensor defects never stack across burst frames.
fn suppress_compact_frame_hot_pixels(frame: &mut CompactRawFrame) -> usize {
    let w = frame.width;
    let h = frame.height;
    if w < 5 || h < 5 {
        return 0;
    }
    let blk_avg = (frame.black[0] + frame.black[1] + frame.black[2] + frame.black[3]) * 0.25;
    let wht_avg = (frame.white[0] + frame.white[1] + frame.white[2] + frame.white[3]) * 0.25;
    match &mut frame.data {
        CompactRawData::F32(v) => {
            crate::decode::suppress_bayer_hot_pixels(v, w, h, 0, 0, w, h, blk_avg, wht_avg)
        }
        CompactRawData::U16(v) => {
            let dyn_range = (wht_avg - blk_avg).max(1.0);
            let min_spike_floor = dyn_range * 0.0045;
            let additive_margin = dyn_range * 0.0060;
            let ratio_thresh = 1.65_f32;
            let raw_ref: &[u16] = v;
            let patches: Vec<(usize, u16)> = (2..(h - 2))
                .into_par_iter()
                .flat_map_iter(|y| {
                    let row = y * w;
                    let row_u = (y - 2) * w;
                    let row_d = (y + 2) * w;
                    let mut local = Vec::new();
                    for x in 2..(w - 2) {
                        let val = raw_ref[row + x] as f32;
                        let v_rel = val - blk_avg;
                        if v_rel <= min_spike_floor {
                            continue;
                        }
                        let mut nb = [
                            raw_ref[row_u + x - 2] as f32,
                            raw_ref[row_u + x] as f32,
                            raw_ref[row_u + x + 2] as f32,
                            raw_ref[row + x - 2] as f32,
                            raw_ref[row + x + 2] as f32,
                            raw_ref[row_d + x - 2] as f32,
                            raw_ref[row_d + x] as f32,
                            raw_ref[row_d + x + 2] as f32,
                        ];
                        nb.sort_by(|a, b| a.total_cmp(b));
                        let nb_second_max = nb[6];
                        let nb_med = 0.5 * (nb[3] + nb[4]);
                        let second_rel = (nb_second_max - blk_avg).max(0.0);
                        let med_rel = (nb_med - blk_avg).max(0.0);
                        let robust_spread = (nb[6] - nb[1]).max(0.0);
                        if v_rel > second_rel * ratio_thresh + additive_margin
                            && v_rel > med_rel * 1.95 + robust_spread * 1.25 + min_spike_floor
                        {
                            local.push((row + x, nb_med.round().clamp(0.0, 65535.0) as u16));
                        }
                    }
                    local
                })
                .collect();
            let count = patches.len();
            for (idx, fixed) in patches {
                v[idx] = fixed;
            }
            count
        }
    }
}

struct BorrowedF32Frame<'a> {
    width: usize,
    height: usize,
    data: &'a [f32],
    black: [f32; 4],
    white: [f32; 4],
    exposure_product: f32,
}

impl<'a> RawFramePixels for BorrowedF32Frame<'a> {
    #[inline(always)]
    fn width(&self) -> usize { self.width }
    #[inline(always)]
    fn height(&self) -> usize { self.height }
    #[inline(always)]
    fn len(&self) -> usize { self.data.len() }
    #[inline(always)]
    fn sample_f32(&self, idx: usize) -> f32 { self.data[idx] }
    #[inline(always)]
    fn black(&self) -> [f32; 4] { self.black }
    #[inline(always)]
    fn white(&self) -> [f32; 4] { self.white }
    #[inline(always)]
    fn exposure_product(&self) -> f32 { self.exposure_product }
}

#[derive(Debug, Clone)]
pub struct MergedBayerResult {
    pub width: usize,
    pub height: usize,
    /// Merged linear signal in reference-frame exposure units (`0.0 = black`, `1.0 = ref white`,
    /// `> 1.0` = recovered highlight headroom up to `2^headroom_stops`).
    pub linear_bayer: Vec<f32>,
    pub merged_frames: usize,
    pub dropped_frames: usize,
    pub headroom_stops: f32,
    pub frame_aligned_ratios: Vec<f32>,
    pub ref_noise_std: f32,
    pub merged_noise_std: f32,
    pub empirical_gain_ratios: Vec<f32>,
    pub highlight_dropped: usize,
    pub shadow_dropped: usize,
    pub base_partial_frames: usize,
}

/// Reads the optional 16-byte `PMHDRv1\0` footer appended to merged HDR DNGs.
/// Returns `Some(headroom_stops)` when present and finite in `0.0..=8.0`.
pub fn read_pm_hdr_headroom_stops(path: &Path) -> Option<f32> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 16 {
        return None;
    }
    f.seek(SeekFrom::End(-16)).ok()?;
    let mut tail = [0u8; 16];
    f.read_exact(&mut tail).ok()?;
    if &tail[0..8] != PM_HDR_MAGIC {
        return None;
    }
    let stops = f32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]);
    if stops.is_finite() && (0.0..=12.0).contains(&stops) {
        Some(stops)
    } else {
        None
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Builds a 2x2 Bayer half-resolution luma plane normalized to reference exposure units
/// and clamped to `[0.0, 1.0]` for robust multi-exposure pyramid alignment.
fn build_bayer_half_luma<F: RawFramePixels>(frame: &F, gain_to_ref: f32) -> (usize, usize, Vec<f32>, Vec<u8>) {
    let hw = frame.width() / 2;
    let hh = frame.height() / 2;
    let w = frame.width();
    let black = frame.black();
    let white = frame.white();

    let mut luma = vec![0.0_f32; hw * hh];
    let mut sat = vec![0u8; hw * hh];

    luma.par_chunks_mut(hw)
        .zip(sat.par_chunks_mut(hw))
        .enumerate()
        .for_each(|(hy, (l_row, s_row))| {
            let y0 = hy * 2;
            let y1 = y0 + 1;
            for hx in 0..hw {
                let x0 = hx * 2;
                let x1 = x0 + 1;
                let n00 = (frame.sample_f32(y0 * w + x0) - black[0]) / (white[0] - black[0]).max(1.0);
                let n01 = (frame.sample_f32(y0 * w + x1) - black[1]) / (white[1] - black[1]).max(1.0);
                let n10 = (frame.sample_f32(y1 * w + x0) - black[2]) / (white[2] - black[2]).max(1.0);
                let n11 = (frame.sample_f32(y1 * w + x1) - black[3]) / (white[3] - black[3]).max(1.0);
                let max_n = n00.max(n01).max(n10).max(n11);
                let avg = 0.25 * (n00 + n01 + n10 + n11);
                // Tone-compressed log-like proxy for alignment stability across +/-6 EV brackets
                let scaled = (avg.max(0.0) * gain_to_ref).min(1.0);
                l_row[hx] = scaled.sqrt();
                s_row[hx] = if max_n >= 0.94 { 1 } else { 0 };
            }
        });

    (hw, hh, luma, sat)
}

fn downsample_2x_box(src: &[f32], w: usize, h: usize) -> (usize, usize, Vec<f32>) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let mut dst = vec![0.0_f32; nw * nh];
    for y in 0..nh {
        let sy0 = (y * 2).min(h - 1);
        let sy1 = (y * 2 + 1).min(h - 1);
        for x in 0..nw {
            let sx0 = (x * 2).min(w - 1);
            let sx1 = (x * 2 + 1).min(w - 1);
            dst[y * nw + x] = 0.25
                * (src[sy0 * w + sx0]
                    + src[sy0 * w + sx1]
                    + src[sy1 * w + sx0]
                    + src[sy1 * w + sx1]);
        }
    }
    (nw, nh, dst)
}

fn downsample_2x_mask(src: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let mut dst = vec![0u8; nw * nh];
    for y in 0..nh {
        let sy0 = (y * 2).min(h - 1);
        let sy1 = (y * 2 + 1).min(h - 1);
        for x in 0..nw {
            let sx0 = (x * 2).min(w - 1);
            let sx1 = (x * 2 + 1).min(w - 1);
            let sum = src[sy0 * w + sx0] as u32
                + src[sy0 * w + sx1] as u32
                + src[sy1 * w + sx0] as u32
                + src[sy1 * w + sx1] as u32;
            dst[y * nw + x] = if sum >= 2 { 1 } else { 0 };
        }
    }
    (nw, nh, dst)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameRole {
    Base0Ev,
    HighlightMinusEv,
    ShadowPlusEv,
}

impl FrameRole {
    fn from_gain_to_ref(gain_to_ref: f32) -> Self {
        if gain_to_ref > 1.25 {
            Self::HighlightMinusEv
        } else if gain_to_ref < 0.80 {
            Self::ShadowPlusEv
        } else {
            Self::Base0Ev
        }
    }
}

struct TileAlignment {
    tiles_x: usize,
    tiles_y: usize,
    tile_size: usize,
    /// Per-tile `(dy, dx)` integer shift in half-res coordinates (sensor shift = `2*dy, 2*dx`).
    shifts: Vec<(isize, isize)>,
    /// Per-tile `(dy, dx)` sub-pixel shift in half-res coordinates for smear-free 0-EV DCT fusion.
    shifts_f: Vec<(f32, f32)>,
    /// Per-tile alignment confidence in `[0.0, 1.0]`; `0.0` rejects moving/mismatched regions.
    confidences: Vec<f32>,
    /// Whether each tile had enough unsaturated informative pixels for direct matching.
    is_info_flags: Vec<bool>,
    /// Fraction of informative tiles that aligned cleanly (`conf >= 0.45`).
    aligned_ratio: f32,
    /// Count of informative tiles with `conf >= 0.45`.
    good_info_tiles: usize,
    /// Alignment ratio specifically over informative tiles in/adjacent to highlight zones (`-EV`).
    highlight_zone_ratio: f32,
    /// Alignment ratio specifically over informative tiles in unsaturated shadow zones (`+EV`).
    shadow_zone_ratio: f32,
    shadow_info_tiles: usize,
    /// Fraction of 0-EV saturated pixels (`ref_s0 != 0`) that align onto bright `-EV` pixels.
    highlight_silhouette_overlap: f32,
}

fn smooth_3x3_box(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut dst = vec![0.0_f32; w * h];
    dst.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let y0 = y.saturating_sub(1);
        let y2 = (y + 1).min(h.saturating_sub(1));
        for x in 0..w {
            let x0 = x.saturating_sub(1);
            let x2 = (x + 1).min(w.saturating_sub(1));
            let s = src[y0 * w + x0] + src[y0 * w + x] + src[y0 * w + x2]
                + src[y * w + x0] + src[y * w + x] + src[y * w + x2]
                + src[y2 * w + x0] + src[y2 * w + x] + src[y2 * w + x2];
            row[x] = s * (1.0 / 9.0);
        }
    });
    dst
}

fn align_half_luma_pyramid(
    ref_l0: &[f32],
    ref_s0: &[u8],
    alt_l0: &[f32],
    alt_s0: &[u8],
    hw: usize,
    hh: usize,
    gain_to_ref: f32,
    sigma_read_sq: f32,
    shot_slope: f32,
) -> TileAlignment {
    let ref_noise_std = sigma_read_sq.sqrt();
    let tile_size = 16_usize;
    let tiles_x = (hw / tile_size).max(1);
    let tiles_y = (hh / tile_size).max(1);

    // Pre-smooth Level 0 luma with a 3x3 box filter for large exposure gaps OR noisy night/high-ISO
    // frames so random sensor noise is never mistaken for motion and never causes false frame drops.
    let use_smooth = gain_to_ref >= 2.0 || gain_to_ref <= 0.5 || ref_noise_std >= 0.010;
    let ref_s_buf;
    let alt_s_buf;
    let (r0, a0): (&[f32], &[f32]) = if use_smooth {
        ref_s_buf = smooth_3x3_box(ref_l0, hw, hh);
        alt_s_buf = smooth_3x3_box(alt_l0, hw, hh);
        (&ref_s_buf, &alt_s_buf)
    } else {
        (ref_l0, alt_l0)
    };

    // Adaptive error tolerance: scales with exposure gap AND measured reference noise floor so
    // stationary night high-ISO frames align reliably without dropping.
    let noise_factor = if gain_to_ref > 1.0 {
        (1.0 + 0.30 * gain_to_ref.log2().max(0.0)).min(3.2)
    } else {
        (1.0 + 0.12 * (1.0 / gain_to_ref.max(1e-3)).log2().max(0.0)).min(1.8)
    };
    let night_boost = if ref_noise_std > 0.030 { (1.0 + (ref_noise_std * 22.0)).min(3.2) } else { (1.0 + (ref_noise_std * 18.0)).min(2.6) };
    let tile_err_scale = 0.085_f32 * noise_factor * night_boost;
    let global_err_thresh = 0.105_f32 * noise_factor * night_boost;

    let (w1, h1, ref_l1) = downsample_2x_box(r0, hw, hh);
    let (_, _, alt_l1) = downsample_2x_box(a0, hw, hh);
    let (_, _, ref_s1) = downsample_2x_mask(ref_s0, hw, hh);
    let (_, _, alt_s1) = downsample_2x_mask(alt_s0, hw, hh);

    let (w2, h2, ref_l2) = downsample_2x_box(&ref_l1, w1, h1);
    let (_, _, alt_l2) = downsample_2x_box(&alt_l1, w1, h1);
    let (_, _, ref_s2) = downsample_2x_mask(&ref_s1, w1, h1);
    let (_, _, alt_s2) = downsample_2x_mask(&alt_s1, w1, h1);

    // Fast global brightness-ratio pre-normalization before coarse search so indoor 50/60Hz
    // LED flicker or subtle ZSL/manual boost drift cannot pull Level 2/1 coarse shift off-axis.
    let coarse_gain_corr = {
        let is_same_ev = (gain_to_ref - 1.0).abs() <= 0.15;
        let mut ratios: Vec<f32> = Vec::with_capacity(512);
        let step_c = (((w2 * h2) as f32 / 512.0).sqrt().round() as usize).max(1);
        let mut idx = 0_usize;
        while idx < w2 * h2 {
            if ref_s2[idx] == 0 && alt_s2[idx] == 0 {
                let rv = ref_l2[idx];
                let av = alt_l2[idx];
                if (0.08..=0.85).contains(&rv) && (0.05..=0.85).contains(&av) {
                    ratios.push(rv / av);
                }
            }
            idx += step_c;
        }
        if ratios.len() >= 16 {
            ratios.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med = ratios[ratios.len() / 2];
            if is_same_ev {
                med.clamp(0.80, 1.25)
            } else {
                med.clamp(0.72, 1.38)
            }
        } else {
            1.0_f32
        }
    };

    let role = FrameRole::from_gain_to_ref(gain_to_ref);
    let is_minus_ev = role == FrameRole::HighlightMinusEv;

    // Level 2: global coarse shift search (±8 px at 1/4 half-res => ±64 full sensor pixels).
    // For HighlightMinusEv (-EV), `alt_l` is already clamped at 1.0 to match 0-EV clipping,
    // so saturated highlight silhouettes (`ref_s == 1`) are the highest-SNR rigid anchor in the
    // frame and MUST be included rather than masked out (otherwise bright lamps drift onto flat ceilings).
    let mut best_gdy = 0_isize;
    let mut best_gdx = 0_isize;
    let mut best_gerr = f32::MAX;
    let margin_y = (h2 / 16).clamp(1, 8);
    let margin_x = (w2 / 16).clamp(1, 8);
    let search2 = 8_isize.min((w2 / 4) as isize).min((h2 / 4) as isize);

    let coarse_robust_cap: f32 = if is_minus_ev { 0.45 } else { 0.18 };
    for dy in -search2..=search2 {
        for dx in -search2..=search2 {
            let mut sum = 0.0_f32;
            let mut cnt = 0_usize;
            let mut in_bounds_cnt = 0_usize;
            for y in margin_y..h2.saturating_sub(margin_y) {
                let ay = y as isize + dy;
                for x in margin_x..w2.saturating_sub(margin_x) {
                    if !is_minus_ev && ref_s2[y * w2 + x] != 0 {
                        continue;
                    }
                    let ax = x as isize + dx;
                    if ay < 0 || ay >= h2 as isize || ax < 0 || ax >= w2 as isize {
                        // Penalize out-of-bounds equally to the robust cap so shifting a moving
                        // object off the frame edge cannot beat a true static-background lock.
                        sum += coarse_robust_cap;
                        cnt += 1;
                        continue;
                    }
                    let ayu = ay as usize;
                    let axu = ax as usize;
                    if !is_minus_ev && alt_s2[ayu * w2 + axu] != 0 {
                        continue;
                    }
                    let alt_v = if is_minus_ev {
                        (alt_l2[ayu * w2 + axu] * coarse_gain_corr).min(1.0)
                    } else {
                        alt_l2[ayu * w2 + axu] * coarse_gain_corr
                    };
                    sum += (ref_l2[y * w2 + x] - alt_v).abs().min(coarse_robust_cap);
                    cnt += 1;
                    in_bounds_cnt += 1;
                }
            }
            if in_bounds_cnt >= 4 && cnt >= 4 {
                let shift_prior = if is_minus_ev {
                    0.00015 * ((dy.abs() + dx.abs()) as f32)
                } else {
                    0.0
                };
                let err = sum / cnt as f32 + shift_prior;
                if err < best_gerr {
                    best_gerr = err;
                    best_gdy = dy;
                    best_gdx = dx;
                }
            }
        }
    }

    // Refine global shift at Level 1 (±2 around 2*global)
    let init_g1_dy = best_gdy * 2;
    let init_g1_dx = best_gdx * 2;
    let mut g1_dy = init_g1_dy;
    let mut g1_dx = init_g1_dx;
    let mut best_g1_err = f32::MAX;
    let m1y = (h1 / 16).clamp(1, 12);
    let m1x = (w1 / 16).clamp(1, 12);
    for ddy in -2_isize..=2 {
        for ddx in -2_isize..=2 {
            let dy = init_g1_dy + ddy;
            let dx = init_g1_dx + ddx;
            let mut sum = 0.0_f32;
            let mut cnt = 0_usize;
            let step = ((h1 / 48).max(1)).min(4);
            let mut y = m1y;
            while y < h1.saturating_sub(m1y) {
                let ay = y as isize + dy;
                let mut x = m1x;
                while x < w1.saturating_sub(m1x) {
                    if is_minus_ev || ref_s1[y * w1 + x] == 0 {
                        let ax = x as isize + dx;
                        if ay < 0 || ay >= h1 as isize || ax < 0 || ax >= w1 as isize {
                            sum += coarse_robust_cap;
                            cnt += 1;
                        } else {
                            let ayu = ay as usize;
                            let axu = ax as usize;
                            if is_minus_ev || alt_s1[ayu * w1 + axu] == 0 {
                                let alt_v = if is_minus_ev {
                                    (alt_l1[ayu * w1 + axu] * coarse_gain_corr).min(1.0)
                                } else {
                                    alt_l1[ayu * w1 + axu] * coarse_gain_corr
                                };
                                sum += (ref_l1[y * w1 + x] - alt_v)
                                    .abs()
                                    .min(coarse_robust_cap);
                                cnt += 1;
                            }
                        }
                    }
                    x += step;
                }
                y += step;
            }
            if cnt >= 8 {
                let shift_prior = if is_minus_ev {
                    0.00005 * ((dy.abs() + dx.abs()) as f32)
                } else {
                    0.0
                };
                let err = sum / cnt as f32 + shift_prior;
                if err < best_g1_err {
                    best_g1_err = err;
                    g1_dy = dy;
                    g1_dx = dx;
                }
            }
        }
    }

    // Level 0: per-tile local refinement (±3 half-res px around 2*g1) in parallel.
    // First apply a fast global empirical luma gain correction at the coarse (base_dy, base_dx) shift
    // so a 5-15% nominal-vs-actual ISO/DCG mismatch on -EV/+EV frames never penalizes tile confidence
    // or causes shift drift on smooth highlight gradients.
    let base_dy = g1_dy * 2;
    let base_dx = g1_dx * 2;
    // Always estimate fast global empirical luma gain correction (even for same-EV frames)
    // so indoor 50/60Hz LED flicker or subtle AE drift at medium-high ISO never causes false drops.
    let luma_gain_corr = {
        let is_same_ev = (gain_to_ref - 1.0).abs() <= 0.15;
        let step_g = (((hw * hh) as f32 / 2048.0).sqrt().round() as usize).max(1);
        let mut ratios: Vec<f32> = Vec::with_capacity(1024);
        let mut y = 0_usize;
        while y < hh {
            let ay = y as isize + base_dy;
            if ay >= 0 && ay < hh as isize {
                let ayu = ay as usize;
                let mut x = 0_usize;
                while x < hw {
                    let ax = x as isize + base_dx;
                    if ax >= 0 && ax < hw as isize {
                        let axu = ax as usize;
                        if ref_s0[y * hw + x] == 0 && alt_s0[ayu * hw + axu] == 0 {
                            let rv = r0[y * hw + x];
                            let av = a0[ayu * hw + axu];
                            if (0.08..=0.85).contains(&rv) && (0.05..=0.85).contains(&av) {
                                ratios.push(rv / av);
                            }
                        }
                    }
                    x += step_g;
                }
            }
            y += step_g;
        }
        if ratios.len() >= 24 {
            ratios.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med = ratios[ratios.len() / 2];
            if is_same_ev {
                med.clamp(0.86, 1.16)
            } else {
                med.clamp(0.78, 1.28)
            }
        } else {
            1.0_f32
        }
    };

    let refine_tile = |ty: usize, tx: usize, prior_dy: isize, prior_dx: isize, radius: isize| -> ((isize, isize), (f32, f32), f32, bool, f32) {
        let y0 = ty * tile_size;
        let x0 = tx * tile_size;
        let y1 = (y0 + tile_size).min(hh);
        let x1 = (x0 + tile_size).min(hw);
        let tile_area = (y1 - y0) * (x1 - x0);
        // Require at least ~16% unsaturated overlap (capped to [16, 64]) so a nearly-saturated
        // highlight-edge tile cannot be pulled off-axis by a handful of noisy boundary pixels.
        let min_cnt = (tile_area / 12).clamp(16, 64).min(tile_area.max(1));

        // Measure local tile mean and contrast in sqrt-luma domain for physics-based noise scaling
        // and to distinguish highlight-rim tiles (strong silhouette edges) from flat clipped interiors.
        let mut r_mean_sum = 0.0_f32;
        let mut r_mean_cnt = 0_usize;
        let mut r_min = f32::MAX;
        let mut r_max = 0.0_f32;
        for y in y0..y1 {
            let row = y * hw;
            for x in x0..x1 {
                let rv = r0[row + x];
                if rv < r_min {
                    r_min = rv;
                }
                if rv > r_max {
                    r_max = rv;
                }
                if ref_s0[row + x] == 0 {
                    r_mean_sum += rv;
                    r_mean_cnt += 1;
                }
            }
        }
        let tile_mean_r0 = if r_mean_cnt > 0 {
            r_mean_sum / r_mean_cnt as f32
        } else if is_minus_ev {
            0.95_f32
        } else {
            0.25_f32
        };
        let has_hl_edge_structure = is_minus_ev
            && (r_max - r_min) >= 0.06
            && r_mean_cnt >= (tile_area / 16).clamp(4, 16).min(tile_area.max(1));

        let grid_w = (2 * radius + 1) as usize;
        let mut err_grid = [f32::MAX; 81]; // supports radius <= 4 (9x9)

        let mut best_dy = prior_dy;
        let mut best_dx = prior_dx;
        let mut best_gy = radius as usize;
        let mut best_gx = radius as usize;
        let mut best_cost = f32::MAX;
        let mut best_err = f32::MAX;
        let mut best_cnt = 0_usize;

        for ddy in -radius..=radius {
            let gy = (ddy + radius) as usize;
            for ddx in -radius..=radius {
                let gx = (ddx + radius) as usize;
                let dy = prior_dy + ddy;
                let dx = prior_dx + ddx;
                let mut sum = 0.0_f32;
                let mut cnt = 0_usize;
                for y in y0..y1 {
                    let ay = y as isize + dy;
                    if ay < 0 || ay >= hh as isize {
                        continue;
                    }
                    let ayu = ay as usize;
                    for x in x0..x1 {
                        let ax = x as isize + dx;
                        if ax < 0 || ax >= hw as isize {
                            continue;
                        }
                        let axu = ax as usize;
                        if !is_minus_ev && (ref_s0[y * hw + x] != 0 || alt_s0[ayu * hw + axu] != 0) {
                            continue;
                        }
                        let alt_v = if is_minus_ev {
                            (a0[ayu * hw + axu] * luma_gain_corr).min(1.0)
                        } else {
                            a0[ayu * hw + axu] * luma_gain_corr
                        };
                        sum += (r0[y * hw + x] - alt_v).abs();
                        cnt += 1;
                    }
                }
                if cnt >= min_cnt {
                    let err = sum / cnt as f32;
                    if grid_w <= 9 {
                        err_grid[gy * grid_w + gx] = err;
                    }
                    // Tiny L1 prior toward (prior_dy, prior_dx) stabilizes flat / low-texture tiles
                    let cost = err + 0.00005 * ((ddy.abs() + ddx.abs()) as f32);
                    if cost < best_cost {
                        best_cost = cost;
                        best_err = err;
                        best_dy = dy;
                        best_dx = dx;
                        best_gy = gy;
                        best_gx = gx;
                        best_cnt = cnt;
                    }
                }
            }
        }

        // Parabolic 1D sub-pixel refinement around (best_dy, best_dx) in half-res coordinates.
        let mut sub_dy = 0.0_f32;
        let mut sub_dx = 0.0_f32;
        if best_cnt >= min_cnt && grid_w <= 9 {
            if best_gy > 0 && best_gy + 1 < grid_w {
                let e_m = err_grid[(best_gy - 1) * grid_w + best_gx];
                let e_0 = err_grid[best_gy * grid_w + best_gx];
                let e_p = err_grid[(best_gy + 1) * grid_w + best_gx];
                if e_m < 1e9 && e_p < 1e9 {
                    let denom = 2.0 * (e_m - 2.0 * e_0 + e_p);
                    if denom > 1e-5 {
                        sub_dy = ((e_m - e_p) / denom).clamp(-0.48, 0.48);
                    }
                }
            }
            if best_gx > 0 && best_gx + 1 < grid_w {
                let e_m = err_grid[best_gy * grid_w + (best_gx - 1)];
                let e_0 = err_grid[best_gy * grid_w + best_gx];
                let e_p = err_grid[best_gy * grid_w + (best_gx + 1)];
                if e_m < 1e9 && e_p < 1e9 {
                    let denom = 2.0 * (e_m - 2.0 * e_0 + e_p);
                    if denom > 1e-5 {
                        sub_dx = ((e_m - e_p) / denom).clamp(-0.48, 0.48);
                    }
                }
            }
        }

        // Local noise-adaptive error tolerance in sqrt-luma space:
        // accounts for both Bayer 2x2 averaging (1/4 variance), 3x3 smoothing when active,
        // and the 1/(2*sqrt(x)) Jacobian amplification in darker midtones/shadows.
        // Use 0.48 (not 0.25) for 3x3 smoothed correlated mobile-sensor noise and lower the
        // dark-tile sqrt-Jacobian floor to 0.035 so dim ultrawide tiles are not over-penalized.
        let smooth_var_factor = if use_smooth { 0.48_f32 } else { 1.0_f32 };
        let lin_m = (tile_mean_r0 * tile_mean_r0).max(0.001);
        let var_ref_lin = (sigma_read_sq + shot_slope * lin_m) * 0.25 * smooth_var_factor;
        let var_alt_lin =
            (sigma_read_sq * gain_to_ref * gain_to_ref + shot_slope * gain_to_ref * lin_m)
                * 0.25
                * smooth_var_factor;
        let sigma_sqrt_diff =
            (var_ref_lin + var_alt_lin).sqrt() / (2.0 * tile_mean_r0.max(0.035));
        // Expected L1 noise residual is sqrt(2/pi) * sigma_sqrt_diff (~0.80);
        // allow ~3.1x sigma so stationary medium/high-ISO frames align reliably while real motion drops.
        let sigma_mult = if ref_noise_std > 0.030 { 3.35 } else { 3.1 };
        let local_err_scale = (tile_err_scale * 0.78)
            .max(sigma_mult * sigma_sqrt_diff)
            .clamp(0.060, 0.38);

        let tile_is_info = if is_minus_ev {
            best_cnt >= min_cnt && (r_mean_cnt >= min_cnt || has_hl_edge_structure)
        } else {
            best_cnt >= min_cnt
        };
        let conf = if !tile_is_info {
            if best_g1_err < global_err_thresh {
                0.75
            } else {
                0.0
            }
        } else {
            // Smooth Cauchy decay (replaces 4th-power cliff that false-dropped noisy stationary tiles)
            let r = best_err / local_err_scale;
            (1.0 / (1.0 + r * r)).clamp(0.0, 1.0)
        };

        (
            (best_dy, best_dx),
            (best_dy as f32 + sub_dy, best_dx as f32 + sub_dx),
            conf,
            tile_is_info,
            if tile_is_info { best_err } else { f32::MAX },
        )
    };

    let probe_zero_fallback =
        matches!(role, FrameRole::Base0Ev | FrameRole::HighlightMinusEv)
            && (base_dy.abs() > 2 || base_dx.abs() > 2);
    let tile_results: Vec<((isize, isize), (f32, f32), f32, bool, f32)> = (0..(tiles_y * tiles_x))
        .into_par_iter()
        .map(|tid| {
            let ty = tid / tiles_x;
            let tx = tid % tiles_x;
            let primary_r: isize = if hw.min(hh) >= 256 { 4 } else { 3 };
            let primary = refine_tile(ty, tx, base_dy, base_dx, primary_r);
            if probe_zero_fallback && primary.2 < 0.45 {
                let zero_alt = refine_tile(ty, tx, 0, 0, 2);
                if zero_alt.3 && zero_alt.2 > primary.2 + 0.15 {
                    return zero_alt;
                }
            }
            primary
        })
        .collect();

    let mut shifts = Vec::with_capacity(tile_results.len());
    let mut shifts_f = Vec::with_capacity(tile_results.len());
    let mut confidences = Vec::with_capacity(tile_results.len());
    let mut is_info_flags = Vec::with_capacity(tile_results.len());
    let mut tile_errs = Vec::with_capacity(tile_results.len());
    for (sh, sh_f, c, is_info, err) in tile_results {
        shifts.push(sh);
        shifts_f.push(sh_f);
        confidences.push(c);
        is_info_flags.push(is_info);
        tile_errs.push(err);
    }

    // Fit a global 2D affine motion field (translation + roll/scale) using IRLS over
    // high-confidence informative tiles so frame edges/corners with slight handheld roll
    // never snap saturated highlights back to the center translation.
    fn solve_3x3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
        for col in 0..3 {
            let mut pivot = col;
            let mut max_v = a[col][col].abs();
            for row in (col + 1)..3 {
                let v = a[row][col].abs();
                if v > max_v {
                    max_v = v;
                    pivot = row;
                }
            }
            if max_v < 1e-9 {
                return None;
            }
            if pivot != col {
                a.swap(col, pivot);
                b.swap(col, pivot);
            }
            let diag = a[col][col];
            for row in (col + 1)..3 {
                let f = a[row][col] / diag;
                for k in col..3 {
                    a[row][k] -= f * a[col][k];
                }
                b[row] -= f * b[col];
            }
        }
        let mut x = [0.0_f64; 3];
        for i in (0..3).rev() {
            let mut s = b[i];
            for j in (i + 1)..3 {
                s -= a[i][j] * x[j];
            }
            x[i] = s / a[i][i];
            if !x[i].is_finite() {
                return None;
            }
        }
        Some(x)
    }

    let fit_affine = |cur_shifts: &[(isize, isize)], cur_confs: &[f32], cur_info: &[bool]| -> Option<([f64; 3], [f64; 3])> {
        let mut pts: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
        for ty in 0..tiles_y {
            let v = (ty as f64 + 0.5) / (tiles_y.max(1) as f64) - 0.5;
            for tx in 0..tiles_x {
                let tid = ty * tiles_x + tx;
                if cur_info[tid] && cur_confs[tid] >= 0.45 {
                    let u = (tx as f64 + 0.5) / (tiles_x.max(1) as f64) - 0.5;
                    pts.push((u, v, cur_shifts[tid].0 as f64, cur_shifts[tid].1 as f64, cur_confs[tid] as f64));
                }
            }
        }
        if pts.len() < 6 {
            return None;
        }
        let mut coeff_y = [base_dy as f64, 0.0, 0.0];
        let mut coeff_x = [base_dx as f64, 0.0, 0.0];
        for iter in 0..2 {
            let mut ata = [[0.0_f64; 3]; 3];
            let mut atby = [0.0_f64; 3];
            let mut atbx = [0.0_f64; 3];
            ata[1][1] = 0.08;
            ata[2][2] = 0.08;
            for &(u, v, dy, dx, base_w) in &pts {
                let w = if iter == 0 {
                    base_w
                } else {
                    let py = coeff_y[0] + coeff_y[1] * u + coeff_y[2] * v;
                    let px = coeff_x[0] + coeff_x[1] * u + coeff_x[2] * v;
                    let res = ((dy - py).powi(2) + (dx - px).powi(2)).sqrt();
                    base_w / (1.0 + (res / 1.25).powi(2))
                };
                let row = [1.0, u, v];
                for r in 0..3 {
                    for c in 0..3 {
                        ata[r][c] += w * row[r] * row[c];
                    }
                    atby[r] += w * row[r] * dy;
                    atbx[r] += w * row[r] * dx;
                }
            }
            coeff_y = solve_3x3(ata, atby)?;
            coeff_x = solve_3x3(ata, atbx)?;
        }
        let max_slope = 12.0_f64;
        if coeff_y[1].abs() > max_slope
            || coeff_y[2].abs() > max_slope
            || coeff_x[1].abs() > max_slope
            || coeff_x[2].abs() > max_slope
        {
            coeff_y[1] = 0.0;
            coeff_y[2] = 0.0;
            coeff_x[1] = 0.0;
            coeff_x[2] = 0.0;
        }
        Some((coeff_y, coeff_x))
    };

    let mut affine_model = fit_affine(&shifts, &confidences, &is_info_flags);

    // Second-pass local refinement around the fitted affine prediction for edge/corner tiles
    // whose local motion deviated >= 1 half-res px from the center translation.
    if let Some((cy, cx)) = affine_model {
        let refined: Vec<Option<((isize, isize), (f32, f32), f32, bool, f32)>> = (0..(tiles_y * tiles_x))
            .into_par_iter()
            .map(|tid| {
                let ty = tid / tiles_x;
                let tx = tid % tiles_x;
                let u = (tx as f64 + 0.5) / (tiles_x.max(1) as f64) - 0.5;
                let v = (ty as f64 + 0.5) / (tiles_y.max(1) as f64) - 0.5;
                let pred_dy = (cy[0] + cy[1] * u + cy[2] * v).round() as isize;
                let pred_dx = (cx[0] + cx[1] * u + cx[2] * v).round() as isize;
                if (pred_dy - base_dy).abs() >= 1 || (pred_dx - base_dx).abs() >= 1 {
                    let affine_r: isize = if hw.min(hh) >= 256 { 3 } else { 2 };
                    Some(refine_tile(ty, tx, pred_dy, pred_dx, affine_r))
                } else {
                    None
                }
            })
            .collect();
        for (tid, item) in refined.into_iter().enumerate() {
            if let Some((sh, sh_f, c, is_info, err)) = item {
                if is_info && c >= confidences[tid] {
                    shifts[tid] = sh;
                    shifts_f[tid] = sh_f;
                    confidences[tid] = c;
                    is_info_flags[tid] = true;
                    tile_errs[tid] = err;
                }
            }
        }
        if let Some(m2) = fit_affine(&shifts, &confidences, &is_info_flags) {
            affine_model = Some(m2);
        }
    }

    // Affine-shift spatial consensus & empirical inlier-residual confidence calibration:
    // On high-noise ultrawide sensors, stationary frames can have real cross-frame noise/FPN
    // higher than the single-frame theoretical model, yet >55% of tiles independently vote for
    // the exact same rigid/affine shift field. Calibrate confidence against the measured inlier
    // median residual while leaving moving-object outliers (high residual or non-affine shift)
    // unboosted so ghost protection stays strict.
    if let Some((cy, cx)) = affine_model {
        let mut n_info_all = 0_usize;
        let mut inlier_errs: Vec<f32> = Vec::new();
        let mut agrees_affine = vec![false; tiles_y * tiles_x];
        for ty in 0..tiles_y {
            let v = (ty as f64 + 0.5) / (tiles_y.max(1) as f64) - 0.5;
            for tx in 0..tiles_x {
                let tid = ty * tiles_x + tx;
                if !is_info_flags[tid] {
                    continue;
                }
                n_info_all += 1;
                let u = (tx as f64 + 0.5) / (tiles_x.max(1) as f64) - 0.5;
                let pred_dy = (cy[0] + cy[1] * u + cy[2] * v).round() as isize;
                let pred_dx = (cx[0] + cx[1] * u + cx[2] * v).round() as isize;
                let ddy = shifts[tid].0 - pred_dy;
                let ddx = shifts[tid].1 - pred_dx;
                if ddy * ddy + ddx * ddx <= 2 && tile_errs[tid] < 0.22 {
                    agrees_affine[tid] = true;
                    inlier_errs.push(tile_errs[tid]);
                }
            }
        }
        let consensus_ratio = inlier_errs.len() as f32 / n_info_all.max(1) as f32;
        if inlier_errs.len() >= 6 && consensus_ratio >= 0.55 {
            inlier_errs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med_err = inlier_errs[inlier_errs.len() / 2];
            if med_err <= 0.145 {
                let emp_scale = (med_err * 1.95).clamp(0.055, 0.24);
                for tid in 0..(tiles_y * tiles_x) {
                    if agrees_affine[tid] {
                        let r_emp = tile_errs[tid] / emp_scale;
                        let conf_emp = (1.0 / (1.0 + r_emp * r_emp)).clamp(0.0, 1.0);
                        if conf_emp > confidences[tid] {
                            confidences[tid] = conf_emp;
                        }
                    }
                }
            }
        }
    }

    // Compute per-tile reference brightness / saturation and alt unsaturation stats so
    // highlight (-EV) and shadow (+EV) brackets are judged on their own target exposure zones.
    let num_tiles = tiles_x * tiles_y;
    let mut tile_ref_mean = vec![0.0_f32; num_tiles];
    let mut tile_ref_has_sat = vec![false; num_tiles];
    let mut tile_alt_unsat_frac = vec![0.0_f32; num_tiles];
    for ty in 0..tiles_y {
        let y0 = ty * tile_size;
        let y1 = (y0 + tile_size).min(hh);
        for tx in 0..tiles_x {
            let x0 = tx * tile_size;
            let x1 = (x0 + tile_size).min(hw);
            let mut sum_l = 0.0_f32;
            let mut cnt = 0_usize;
            let mut has_sat = false;
            let mut alt_unsat = 0_usize;
            for y in y0..y1 {
                let row = y * hw;
                for x in x0..x1 {
                    let idx = row + x;
                    sum_l += ref_l0[idx];
                    if ref_s0[idx] != 0 {
                        has_sat = true;
                    }
                    if alt_s0[idx] == 0 {
                        alt_unsat += 1;
                    }
                    cnt += 1;
                }
            }
            let tid = ty * tiles_x + tx;
            if cnt > 0 {
                tile_ref_mean[tid] = sum_l / cnt as f32;
                tile_ref_has_sat[tid] = has_sat;
                tile_alt_unsat_frac[tid] = alt_unsat as f32 / cnt as f32;
            }
        }
    }

    let mut good_tiles = 0_usize;
    let mut info_tiles = 0_usize;
    let mut good_info_tiles = 0_usize;
    let mut highlight_info_tiles = 0_usize;
    let mut highlight_good_tiles = 0_usize;
    let mut shadow_info_tiles = 0_usize;
    let mut shadow_good_tiles = 0_usize;
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let i = ty * tiles_x + tx;
            let c = confidences[i];
            if c >= 0.45 {
                good_tiles += 1;
            }
            if is_info_flags[i] {
                info_tiles += 1;
                if c >= 0.45 {
                    good_info_tiles += 1;
                }
                let mut near_sat = tile_ref_has_sat[i];
                if !near_sat {
                    'sat_scan: for ny in ty.saturating_sub(1)..=(ty + 1).min(tiles_y - 1) {
                        for nx in tx.saturating_sub(1)..=(tx + 1).min(tiles_x - 1) {
                            if tile_ref_has_sat[ny * tiles_x + nx] {
                                near_sat = true;
                                break 'sat_scan;
                            }
                        }
                    }
                }
                if near_sat || tile_ref_mean[i] >= 0.55 {
                    highlight_info_tiles += 1;
                    if c >= 0.45 {
                        highlight_good_tiles += 1;
                    }
                }
                if tile_ref_mean[i] <= 0.42 && tile_alt_unsat_frac[i] >= 0.50 {
                    shadow_info_tiles += 1;
                    if c >= 0.45 {
                        shadow_good_tiles += 1;
                    }
                }
            }
        }
    }

    // Evaluate alignment ratio on informative (unsaturated-in-both) tiles so +6 EV frames
    // with mostly clipped midtones are judged on their valid shadow tiles instead of false-dropped.
    let aligned_ratio = if info_tiles > 0 {
        good_info_tiles as f32 / info_tiles as f32
    } else {
        good_tiles as f32 / num_tiles.max(1) as f32
    };
    let highlight_zone_ratio = if highlight_info_tiles > 0 {
        highlight_good_tiles as f32 / highlight_info_tiles as f32
    } else {
        aligned_ratio
    };
    let shadow_zone_ratio = if shadow_info_tiles > 0 {
        shadow_good_tiles as f32 / shadow_info_tiles as f32
    } else {
        aligned_ratio
    };

    // Inherit smooth affine prediction into saturated/untextured tiles ONLY when supported by
    // verified high-confidence neighboring anchors, preventing misaligned highlight cores or
    // flat moving objects from ghosting into the merged frame.
    let predict_shift = |ty: usize, tx: usize| -> (isize, isize) {
        if let Some((cy, cx)) = affine_model {
            let u = (tx as f64 + 0.5) / (tiles_x.max(1) as f64) - 0.5;
            let v = (ty as f64 + 0.5) / (tiles_y.max(1) as f64) - 0.5;
            (
                (cy[0] + cy[1] * u + cy[2] * v).round() as isize,
                (cx[0] + cx[1] * u + cx[2] * v).round() as isize,
            )
        } else {
            (base_dy, base_dx)
        }
    };

    let allow_propagation = match role {
        FrameRole::Base0Ev => aligned_ratio >= 0.15 && good_info_tiles >= 3,
        FrameRole::HighlightMinusEv => {
            (aligned_ratio >= 0.25 || highlight_zone_ratio >= 0.35) && good_info_tiles >= 1
        }
        FrameRole::ShadowPlusEv => {
            ((shadow_info_tiles >= 4 && shadow_zone_ratio >= 0.30)
                || (shadow_info_tiles < 4 && aligned_ratio >= 0.30))
                && good_info_tiles >= 1
        }
    };

    if allow_propagation {
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let i = ty * tiles_x + tx;
                if is_info_flags[i] && confidences[i] < 0.35 {
                    let pred = predict_shift(ty, tx);
                    shifts[i] = pred;
                    shifts_f[i] = (pred.0 as f32, pred.1 as f32);
                }
            }
        }

        let mut verified = vec![false; num_tiles];
        for i in 0..num_tiles {
            if is_info_flags[i] && confidences[i] >= 0.45 {
                verified[i] = true;
            }
        }
        let min_verified_neighbors = match role {
            FrameRole::HighlightMinusEv => 1_usize,
            FrameRole::Base0Ev | FrameRole::ShadowPlusEv => 2_usize,
        };
        for _pass in 0..2 {
            let prev_verified = verified.clone();
            let prev_confs = confidences.clone();
            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    let i = ty * tiles_x + tx;
                    if is_info_flags[i] || prev_verified[i] {
                        continue;
                    }
                    let mut n_ok = 0_usize;
                    let mut n_moving = 0_usize;
                    let mut conf_sum = 0.0_f32;
                    for ny in ty.saturating_sub(1)..=(ty + 1).min(tiles_y - 1) {
                        for nx in tx.saturating_sub(1)..=(tx + 1).min(tiles_x - 1) {
                            if ny == ty && nx == tx {
                                continue;
                            }
                            let nid = ny * tiles_x + nx;
                            if prev_verified[nid] {
                                n_ok += 1;
                                conf_sum += prev_confs[nid];
                            } else if is_info_flags[nid] && prev_confs[nid] < 0.35 {
                                n_moving += 1;
                            }
                        }
                    }
                    let pred = predict_shift(ty, tx);
                    shifts[i] = pred;
                    shifts_f[i] = (pred.0 as f32, pred.1 as f32);
                    if n_ok >= min_verified_neighbors && n_moving == 0 {
                        let inherited = (conf_sum / n_ok as f32).min(0.80);
                        confidences[i] = inherited;
                        verified[i] = true;
                    } else if role != FrameRole::HighlightMinusEv {
                        confidences[i] = 0.0;
                    }
                }
            }
        }
    } else {
        for i in 0..num_tiles {
            if !is_info_flags[i] {
                confidences[i] = 0.0;
            }
        }
    }

    // 3x3 spatial median regularization on tile shifts eliminates isolated tile shear
    // and guarantees smooth continuity across adjacent 64x64 Bayer blocks.
    if tiles_x >= 2 && tiles_y >= 2 {
        let orig_shifts = shifts.clone();
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let mut dys = [0_isize; 9];
                let mut dxs = [0_isize; 9];
                let mut n = 0_usize;
                for ny in ty.saturating_sub(1)..=(ty + 1).min(tiles_y - 1) {
                    for nx in tx.saturating_sub(1)..=(tx + 1).min(tiles_x - 1) {
                        let nid = ny * tiles_x + nx;
                        if is_info_flags[nid] && confidences[nid] >= 0.35 {
                            dys[n] = orig_shifts[nid].0;
                            dxs[n] = orig_shifts[nid].1;
                            n += 1;
                        }
                    }
                }
                if n >= 3 {
                    dys[..n].sort_unstable();
                    dxs[..n].sort_unstable();
                    let med_dy = dys[n / 2];
                    let med_dx = dxs[n / 2];
                    let tid = ty * tiles_x + tx;
                    let (cur_dy, cur_dx) = orig_shifts[tid];
                    if (cur_dy - med_dy).abs() > 1 || (cur_dx - med_dx).abs() > 1 {
                        shifts[tid] = (med_dy, med_dx);
                        shifts_f[tid] = (med_dy as f32, med_dx as f32);
                    }
                }
            }
        }
    }

    let highlight_silhouette_overlap = if is_minus_ev {
        let mut sat_total = 0_usize;
        let mut sat_matched = 0_usize;
        let step_s = (((hw * hh) as f32 / 8192.0).sqrt().round() as usize).max(1);
        let mut y = 0_usize;
        while y < hh {
            let ty = (y / tile_size).min(tiles_y - 1);
            let mut x = 0_usize;
            while x < hw {
                if ref_s0[y * hw + x] != 0 {
                    sat_total += 1;
                    let tx = (x / tile_size).min(tiles_x - 1);
                    let (dy, dx) = shifts[ty * tiles_x + tx];
                    let ay = y as isize + dy;
                    let ax = x as isize + dx;
                    if ay >= 0 && ay < hh as isize && ax >= 0 && ax < hw as isize {
                        let av = (alt_l0[ay as usize * hw + ax as usize] * luma_gain_corr).min(1.0);
                        if av >= 0.62 {
                            sat_matched += 1;
                        }
                    }
                }
                x += step_s;
            }
            y += step_s;
        }
        if sat_total >= 32 {
            sat_matched as f32 / sat_total as f32
        } else {
            1.0_f32
        }
    } else {
        1.0_f32
    };

    TileAlignment {
        tiles_x,
        tiles_y,
        tile_size,
        shifts,
        shifts_f,
        confidences,
        is_info_flags,
        aligned_ratio,
        good_info_tiles,
        highlight_zone_ratio,
        shadow_zone_ratio,
        shadow_info_tiles,
        highlight_silhouette_overlap,
    }
}

/// Aligns and merges up to 4 Bayer RAW frames (0-EV ZSL reference + optional ZSL extra +
/// `-N EV` underexposed + `+N EV` overexposed) into a single denoised HDR linear Bayer frame.
/// Unalignable frames are cleanly dropped rather than ghosting into the output.
/// Calibrates the actual per-Bayer-channel physical gain ratio (`v_ref / v_alt`) between an
/// aligned alternative frame and the reference frame using overlapping unsaturated midtones.
/// Eliminates color banding rings at highlight transitions caused by nominal vs actual ISO/DCG
/// gain mismatches on mobile sensors.
fn calibrate_empirical_channel_gains<F: RawFramePixels>(
    ref_f: &F,
    alt_f: &F,
    align: &TileAlignment,
    nominal_gain: f32,
    hw: usize,
    hh: usize,
) -> [f32; 4] {
    let w = ref_f.width();
    let h = ref_f.height();
    let ref_black = ref_f.black();
    let ref_white = ref_f.white();
    let alt_black = alt_f.black();
    let alt_white = alt_f.white();
    let cell_w = w / 2;
    let cell_h = h / 2;
    if cell_w == 0 || cell_h == 0 {
        return [nominal_gain; 4];
    }
    let step = (((cell_w * cell_h) as f32 / 4096.0).sqrt().round() as usize).max(1);
    let mut samples: [Vec<f32>; 4] = [
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
    ];

    let mut cy = 0_usize;
    while cy < cell_h {
        let hy = cy.min(hh.saturating_sub(1));
        let ty = (hy / align.tile_size).min(align.tiles_y - 1);
        let mut cx = 0_usize;
        while cx < cell_w {
            let hx = cx.min(hw.saturating_sub(1));
            let tx = (hx / align.tile_size).min(align.tiles_x - 1);
            let tid = ty * align.tiles_x + tx;
            if align.is_info_flags[tid] && align.confidences[tid] >= 0.50 {
                let (dy_h, dx_h) = align.shifts[tid];
                let y0 = cy * 2;
                let x0 = cx * 2;
                let sy0 = y0 as isize + dy_h * 2;
                let sx0 = x0 as isize + dx_h * 2;
                if sy0 >= 0 && sy0 + 1 < h as isize && sx0 >= 0 && sx0 + 1 < w as isize {
                    for sub in 0..4 {
                        let oy = sub / 2;
                        let ox = sub % 2;
                        let r_denom = (ref_white[sub] - ref_black[sub]).max(1.0);
                        let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
                        let v0 = (ref_f.sample_f32((y0 + oy) * w + (x0 + ox)) - ref_black[sub]) / r_denom;
                        let vn = (alt_f.sample_f32((sy0 as usize + oy) * w + (sx0 as usize + ox))
                            - alt_black[sub])
                            / a_denom;
                        if (0.10..=0.85).contains(&v0) && (0.008..=0.85).contains(&vn) {
                            let ratio = v0 / vn;
                            if ratio.is_finite() && ratio > 0.0 {
                                samples[sub].push(ratio);
                            }
                        }
                    }
                }
            }
            cx += step;
        }
        cy += step;
    }

    let lo = nominal_gain * 0.80;
    let hi = nominal_gain * 1.25;
    let mut out = [nominal_gain; 4];
    let mut valid_meds: Vec<f32> = Vec::with_capacity(4);
    let mut has_sub = [false; 4];
    for sub in 0..4 {
        if samples[sub].len() >= 12 {
            samples[sub].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med = samples[sub][samples[sub].len() / 2].clamp(lo, hi);
            out[sub] = med;
            has_sub[sub] = true;
            valid_meds.push(med);
        }
    }
    if !valid_meds.is_empty() {
        valid_meds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let global_med = valid_meds[valid_meds.len() / 2];
        for sub in 0..4 {
            if !has_sub[sub] {
                out[sub] = global_med;
            } else if nominal_gain > 1.15 {
                // Constrain per-channel drift on -EV highlight brackets to +-2% around the global
                // median gain so sparse midtone samples cannot tint recovered highlights.
                out[sub] = out[sub].clamp(global_med * 0.98, global_med * 1.02);
            }
        }
    }
    out
}

pub fn merge_bayer_burst_in_memory(
    frames: &[RawBurstFrame],
    max_extend_stops: f32,
) -> MergedBayerResult {
    merge_bayer_burst_generic(frames, max_extend_stops)
}

fn merge_bayer_burst_generic<F: RawFramePixels>(
    frames: &[F],
    max_extend_stops: f32,
) -> MergedBayerResult {
    assert!(!frames.is_empty(), "frames must not be empty");
    let ref_f = &frames[0];
    let w = ref_f.width();
    let h = ref_f.height();
    let ref_black_arr = ref_f.black();
    let ref_white_arr = ref_f.white();
    let max_stops = max_extend_stops.clamp(1.0, 10.0);
    let max_headroom = 2.0_f32.powf(max_stops);

    // Estimate actual single-frame noise floor (read variance + shot slope) directly from the
    // reference Bayer plane BEFORE alignment so night high-ISO alignment scales cleanly.
    let (sigma_read_sq, shot_slope) = estimate_bayer_noise_model(ref_f);
    let ref_noise_std = sigma_read_sq.sqrt();

    let ref_ev = ref_f.exposure_product().max(1e-9);
    let (hw, hh, ref_l0, ref_s0) = build_bayer_half_luma(ref_f, 1.0);

    // Align candidate frames 1..N with role-aware policies:
    // - Highlight (-EV) and Shadow (+EV) brackets are evaluated and dropped independently
    //   against their own target exposure zones so a failure in one never degrades the other.
    // - Base 0-EV frames use region-based partial fusion instead of whole-frame discard when
    //   only part of the scene moves, falling back to the reference frame strictly on moving tiles.
    struct ActiveFrame<'a, F: RawFramePixels> {
        frame: &'a F,
        gain_to_ref: f32,
        empirical_gains: [f32; 4],
        align: TileAlignment,
        /// Motion-guarded per-tile fusion weight in `[0.0, 1.0]` for DCT denoising.
        fusion_confs: Vec<f32>,
    }

    let mut active: Vec<ActiveFrame<'_, F>> = Vec::new();
    let mut dropped = 0_usize;
    let mut highlight_dropped = 0_usize;
    let mut shadow_dropped = 0_usize;
    let mut base_partial_frames = 0_usize;
    let mut effective_headroom = 1.0_f32;
    let mut frame_aligned_ratios: Vec<f32> = Vec::with_capacity(frames.len().saturating_sub(1));
    let mut empirical_gain_ratios: Vec<f32> = Vec::with_capacity(frames.len().saturating_sub(1));

    for f in frames.iter().skip(1) {
        if f.width() != w || f.height() != h || f.len() != w * h {
            dropped += 1;
            frame_aligned_ratios.push(0.0);
            empirical_gain_ratios.push(1.0);
            continue;
        }
        let f_ev = f.exposure_product().max(1e-9);
        let gain_to_ref = (ref_ev / f_ev).clamp(1.0 / max_headroom, max_headroom);
        let role = FrameRole::from_gain_to_ref(gain_to_ref);
        let (_, _, alt_l0, alt_s0) = build_bayer_half_luma(f, gain_to_ref);
        let align = align_half_luma_pyramid(
            &ref_l0,
            &ref_s0,
            &alt_l0,
            &alt_s0,
            hw,
            hh,
            gain_to_ref,
            sigma_read_sq,
            shot_slope,
        );
        frame_aligned_ratios.push(align.aligned_ratio);

        let should_drop = match role {
            FrameRole::HighlightMinusEv => {
                (align.aligned_ratio < 0.20 && align.highlight_zone_ratio < 0.28)
                    || align.good_info_tiles == 0
                    || align.highlight_silhouette_overlap < 0.35
            }
            FrameRole::ShadowPlusEv => {
                (align.shadow_info_tiles >= 4 && align.shadow_zone_ratio < 0.25)
                    || (align.shadow_info_tiles < 4 && align.aligned_ratio < 0.25)
                    || align.good_info_tiles == 0
            }
            FrameRole::Base0Ev => {
                // Only drop a 0-EV frame on catastrophic whole-frame mismatch; otherwise keep it
                // and merge strictly across the static aligned tiles.
                align.aligned_ratio < 0.15 || align.good_info_tiles < 3
            }
        };

        if should_drop {
            dropped += 1;
            match role {
                FrameRole::HighlightMinusEv => highlight_dropped += 1,
                FrameRole::ShadowPlusEv => shadow_dropped += 1,
                FrameRole::Base0Ev => {}
            }
            empirical_gain_ratios.push(1.0);
            continue;
        }

        if role == FrameRole::Base0Ev && align.aligned_ratio < 0.95 {
            base_partial_frames += 1;
        }

        // Build motion-guarded per-tile fusion weight map:
        // - Smoothly ramps confidence to 0.0 on moving/low-conf tiles (no ghosting).
        // - Erodes 1-tile perimeter around detected moving tiles (x0.45) so 8x8 overlapped
        //   DCT blocks straddling a moving object's edge transition cleanly to the reference.
        let n_tiles = align.tiles_x * align.tiles_y;
        let (lo_c, hi_c) = match role {
            FrameRole::ShadowPlusEv => (0.38_f32, 0.62_f32),
            FrameRole::Base0Ev | FrameRole::HighlightMinusEv => (0.35_f32, 0.60_f32),
        };
        let mut fusion_confs = vec![0.0_f32; n_tiles];
        for ty in 0..align.tiles_y {
            for tx in 0..align.tiles_x {
                let tid = ty * align.tiles_x + tx;
                let mut w_c = smoothstep(lo_c, hi_c, align.confidences[tid]);
                if w_c > 0.0 {
                    let mut touches_motion = false;
                    let neighbors = [
                        (ty.wrapping_sub(1), tx, ty > 0),
                        (ty + 1, tx, ty + 1 < align.tiles_y),
                        (ty, tx.wrapping_sub(1), tx > 0),
                        (ty, tx + 1, tx + 1 < align.tiles_x),
                    ];
                    for (ny, nx, ok) in neighbors {
                        if ok {
                            let nid = ny * align.tiles_x + nx;
                            if align.is_info_flags[nid] && align.confidences[nid] < 0.35 {
                                touches_motion = true;
                                break;
                            }
                        }
                    }
                    if touches_motion {
                        w_c *= 0.45;
                    }
                }
                fusion_confs[tid] = w_c;
            }
        }

        let empirical_gains = calibrate_empirical_channel_gains(ref_f, f, &align, gain_to_ref, hw, hh);
        let avg_emp = (empirical_gains[0] + empirical_gains[1] + empirical_gains[2] + empirical_gains[3]) * 0.25;
        empirical_gain_ratios.push(if gain_to_ref > 1e-6 { avg_emp / gain_to_ref } else { 1.0 });
        if gain_to_ref > 1.15 {
            let max_emp = empirical_gains
                .iter()
                .copied()
                .fold(gain_to_ref, f32::max);
            effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
        }
        active.push(ActiveFrame {
            frame: f,
            gain_to_ref,
            empirical_gains,
            align,
            fusion_confs,
        });
    }

    drop(ref_l0);
    drop(ref_s0);
    let merged_frames = 1 + active.len();

    // Precompute 8-point orthonormal DCT-II basis and raised-cosine WOLA window (50% overlap sums to 1.0).
    let mut dct_cos = [[0.0_f32; 8]; 8];
    let mut win1d = [0.0_f32; 8];
    for u in 0..8 {
        let scale = if u == 0 {
            (1.0_f32 / 8.0).sqrt()
        } else {
            (2.0_f32 / 8.0).sqrt()
        };
        for x in 0..8 {
            dct_cos[u][x] =
                scale * (std::f32::consts::PI * (x as f32 + 0.5) * u as f32 / 8.0).cos();
        }
        let s = (std::f32::consts::PI * (u as f32 + 0.5) / 8.0).sin();
        win1d[u] = s * s;
    }

    // Merge each of the 4 Bayer sub-channels independently using 8x8 overlapped 2D-DCT Wiener
    // shrinkage (Google HDR+ principle):
    // - Random noise below the measured noise floor is cancelled cleanly across frames.
    // - Fine textures, edges, and any sub-pixel / 1px handheld misalignment have high DCT
    //   difference energy and automatically shrink back to the sharp reference frame (zero smear).
    // - Clipped reference highlights (v0 > 0.90) blend smoothly into unsaturated -EV recovery.
    let cell_w = w / 2;
    let cell_h = h / 2;
    let mut ref_cell_max = vec![0.0_f32; cell_w * cell_h];
    for cy in 0..cell_h {
        let y0 = cy * 2;
        let r0 = y0 * w;
        let r1 = (y0 + 1) * w;
        let c_off = cy * cell_w;
        for cx in 0..cell_w {
            let x0 = cx * 2;
            let v00 = (ref_f.sample_f32(r0 + x0) - ref_black_arr[0])
                / (ref_white_arr[0] - ref_black_arr[0]).max(1.0);
            let v01 = (ref_f.sample_f32(r0 + x0 + 1) - ref_black_arr[1])
                / (ref_white_arr[1] - ref_black_arr[1]).max(1.0);
            let v10 = (ref_f.sample_f32(r1 + x0) - ref_black_arr[2])
                / (ref_white_arr[2] - ref_black_arr[2]).max(1.0);
            let v11 = (ref_f.sample_f32(r1 + x0 + 1) - ref_black_arr[3])
                / (ref_white_arr[3] - ref_black_arr[3]).max(1.0);
            ref_cell_max[c_off + cx] = v00.max(v01).max(v10).max(v11);
        }
    }
    // Continuous 1-cell (3x3) soft dilation around clipped highlights (no hard binary cliff at 0.86)
    // followed by 3x3 Gaussian smoothing of the 2x2 cell saturation weight so curved/diagonal
    // highlight rims transition seamlessly without 2x2 pixel block staircases.
    let mut ref_cell_max_eff = ref_cell_max.clone();
    if cell_w >= 3 && cell_h >= 3 {
        for cy in 1..(cell_h - 1) {
            let r_u = (cy - 1) * cell_w;
            let r_c = cy * cell_w;
            let r_d = (cy + 1) * cell_w;
            for cx in 1..(cell_w - 1) {
                let nb_max = ref_cell_max[r_u + cx - 1]
                    .max(ref_cell_max[r_u + cx])
                    .max(ref_cell_max[r_u + cx + 1])
                    .max(ref_cell_max[r_c + cx - 1])
                    .max(ref_cell_max[r_c + cx + 1])
                    .max(ref_cell_max[r_d + cx - 1])
                    .max(ref_cell_max[r_d + cx])
                    .max(ref_cell_max[r_d + cx + 1]);
                let dil_w = smoothstep(0.76, 0.90, nb_max);
                if dil_w > 1e-4 {
                    let lifted = ref_cell_max[r_c + cx] + dil_w * (nb_max * 0.93 - ref_cell_max[r_c + cx]).max(0.0);
                    ref_cell_max_eff[r_c + cx] = ref_cell_max[r_c + cx].max(lifted);
                }
            }
        }
    }
    let mut sat0_w_cell = vec![1.0_f32; cell_w * cell_h];
    for i in 0..(cell_w * cell_h) {
        sat0_w_cell[i] = 1.0 - smoothstep(0.76, 0.92, ref_cell_max_eff[i]);
    }
    let mut sat0_w_smooth = sat0_w_cell.clone();
    if cell_w >= 3 && cell_h >= 3 {
        for cy in 1..(cell_h - 1) {
            let r_u = (cy - 1) * cell_w;
            let r_c = cy * cell_w;
            let r_d = (cy + 1) * cell_w;
            for cx in 1..(cell_w - 1) {
                let idx = r_c + cx;
                // Strictly keep 0.0 inside genuinely clipped cores so clipped 0-EV pixels never leak back.
                if ref_cell_max[idx] >= 0.92 {
                    sat0_w_smooth[idx] = 0.0;
                    continue;
                }
                let g = (sat0_w_cell[r_u + cx - 1]
                    + 2.0 * sat0_w_cell[r_u + cx]
                    + sat0_w_cell[r_u + cx + 1]
                    + 2.0 * sat0_w_cell[r_c + cx - 1]
                    + 4.0 * sat0_w_cell[idx]
                    + 2.0 * sat0_w_cell[r_c + cx + 1]
                    + sat0_w_cell[r_d + cx - 1]
                    + 2.0 * sat0_w_cell[r_d + cx]
                    + sat0_w_cell[r_d + cx + 1])
                    * (1.0 / 16.0);
                sat0_w_smooth[idx] = g.min(sat0_w_cell[idx] + 0.15).clamp(0.0, 1.0);
            }
        }
    }
    drop(sat0_w_cell);

    // Process the 4 Bayer sub-channels sequentially and scatter directly into `merged`
    // so only 1 sub-channel's working buffers (`ref_plane`, `acc_val`, `acc_w`) exist at a time,
    // cutting peak mobile RAM by >55% while producing bit-for-bit identical results.
    let mut merged = vec![0.0_f32; w * h];
    for sub_idx in 0..4_usize {
            let oy = sub_idx / 2;
            let ox = sub_idx % 2;
            let sw = (w.saturating_sub(ox) + 1) / 2;
            let sh = (h.saturating_sub(oy) + 1) / 2;
            let ref_denom = (ref_white_arr[sub_idx] - ref_black_arr[sub_idx]).max(1.0);
            let ref_black = ref_black_arr[sub_idx];

            // Extract normalized reference sub-plane
            let mut ref_plane = vec![0.0_f32; sw * sh];
            for py in 0..sh {
                let y = py * 2 + oy;
                let row_off = y * w;
                let p_off = py * sw;
                for px in 0..sw {
                    let x = px * 2 + ox;
                    ref_plane[p_off + px] = (ref_f.sample_f32(row_off + x) - ref_black) / ref_denom;
                }
            }

            if active.is_empty() || sw < 8 || sh < 8 {
                for py in 0..sh {
                    let y = py * 2 + oy;
                    let row_off = y * w;
                    let p_off = py * sw;
                    for px in 0..sw {
                        merged[row_off + px * 2 + ox] =
                            ref_plane[p_off + px].clamp(-0.08, effective_headroom);
                    }
                }
                continue;
            }

            let mut acc_val = vec![0.0_f32; sw * sh];
            let mut acc_w = vec![0.0_f32; sw * sh];

            // Tile origins with stride 4 (50% overlap) ensuring full coverage to right/bottom edge.
            let mut y_starts: Vec<usize> = (0..=sh.saturating_sub(8)).step_by(4).collect();
            if y_starts.last().copied() != Some(sh - 8) {
                y_starts.push(sh - 8);
            }
            let mut x_starts: Vec<usize> = (0..=sw.saturating_sub(8)).step_by(4).collect();
            if x_starts.last().copied() != Some(sw - 8) {
                x_starts.push(sw - 8);
            }

            let mut ref_blk = [0.0_f32; 64];
            let mut alt_blk = [0.0_f32; 64];
            let mut tmp_blk = [0.0_f32; 64];
            let mut ref_dct = [0.0_f32; 64];
            let mut alt_dct = [0.0_f32; 64];
            let mut sum_dct = [0.0_f32; 64];
            let mut wgt_dct = [0.0_f32; 64];
            let mut out_blk = [0.0_f32; 64];

            for &by in &y_starts {
                let center_hy = (by + 4).min(hh.saturating_sub(1));
                for &bx in &x_starts {
                    let center_hx = (bx + 4).min(hw.saturating_sub(1));

                    let mut ref_mean = 0.0_f32;
                    let mut ref_unsat_cnt = 0_usize;
                    for dy in 0..8 {
                        let p_off = (by + dy) * sw + bx;
                        for dx in 0..8 {
                            let v0 = ref_plane[p_off + dx];
                            ref_blk[dy * 8 + dx] = v0;
                            if v0 < 0.90 {
                                ref_mean += v0.max(0.0);
                                ref_unsat_cnt += 1;
                            }
                        }
                    }
                    let mean_v0 = if ref_unsat_cnt > 0 {
                        ref_mean / ref_unsat_cnt as f32
                    } else {
                        0.95
                    };

                    dct8x8_forward(&ref_blk, &dct_cos, &mut tmp_blk, &mut ref_dct);
                    for k in 0..64 {
                        sum_dct[k] = ref_dct[k];
                        wgt_dct[k] = 1.0_f32;
                    }

                    let ref_var = (sigma_read_sq + shot_slope * mean_v0.max(0.002)).max(1e-7);

                    for af in &active {
                        // Underexposed (-EV) highlight brackets have vastly worse SNR in unsaturated
                        // midtones/shadows (variance scales as gain^2) and are dedicated to highlight
                        // recovery below; exclude them from the 0-EV DCT denoiser.
                        if af.gain_to_ref > 1.25 {
                            continue;
                        }
                        let ty = (center_hy / af.align.tile_size).min(af.align.tiles_y - 1);
                        let tx = (center_hx / af.align.tile_size).min(af.align.tiles_x - 1);
                        let tid = ty * af.align.tiles_x + tx;
                        let conf = af.fusion_confs[tid];
                        if conf <= 1e-3 {
                            continue;
                        }
                        let (dy_h, dx_h) = af.align.shifts[tid];
                        let (dy_f, dx_f) = af.align.shifts_f[tid];
                        let use_subpx = (af.gain_to_ref - 1.0).abs() <= 0.35
                            && ((dy_f - dy_f.round()).abs() > 0.08
                                || (dx_f - dx_f.round()).abs() > 0.08);
                        let f_black_arr = af.frame.black();
                        let f_white_arr = af.frame.white();
                        let f_denom = (f_white_arr[sub_idx] - f_black_arr[sub_idx]).max(1.0);
                        let f_black = f_black_arr[sub_idx];

                        let mut valid_px = 0_usize;
                        if use_subpx {
                            for dy in 0..8 {
                                let spy_f = (by + dy) as f32 + dy_f;
                                for dx in 0..8 {
                                    let spx_f = (bx + dx) as f32 + dx_f;
                                    let idx = dy * 8 + dx;
                                    if spy_f < 0.0 || spx_f < 0.0 {
                                        alt_blk[idx] = ref_blk[idx];
                                        continue;
                                    }
                                    let spy0 = spy_f.floor() as usize;
                                    let spx0 = spx_f.floor() as usize;
                                    let spy1 = (spy0 + 1).min(sh.saturating_sub(1));
                                    let spx1 = (spx0 + 1).min(sw.saturating_sub(1));
                                    let ry0 = spy0 * 2 + oy;
                                    let ry1 = spy1 * 2 + oy;
                                    let rx0 = spx0 * 2 + ox;
                                    let rx1 = spx1 * 2 + ox;
                                    if ry0 >= h || rx0 >= w || ry1 >= h || rx1 >= w {
                                        alt_blk[idx] = ref_blk[idx];
                                        continue;
                                    }
                                    let s00 = (af.frame.sample_f32(ry0 * w + rx0) - f_black) / f_denom;
                                    let s01 = (af.frame.sample_f32(ry0 * w + rx1) - f_black) / f_denom;
                                    let s10 = (af.frame.sample_f32(ry1 * w + rx0) - f_black) / f_denom;
                                    let s11 = (af.frame.sample_f32(ry1 * w + rx1) - f_black) / f_denom;
                                    if s00.max(s01).max(s10).max(s11) >= 0.92 {
                                        alt_blk[idx] = ref_blk[idx];
                                    } else {
                                        let fy_s = spy_f - spy0 as f32;
                                        let fx_s = spx_f - spx0 as f32;
                                        let vn = (1.0 - fy_s) * ((1.0 - fx_s) * s00 + fx_s * s01)
                                            + fy_s * ((1.0 - fx_s) * s10 + fx_s * s11);
                                        alt_blk[idx] = vn * af.empirical_gains[sub_idx];
                                        valid_px += 1;
                                    }
                                }
                            }
                        } else {
                            for dy in 0..8 {
                                let sy = ((by + dy) * 2 + oy) as isize + dy_h * 2;
                                for dx in 0..8 {
                                    let sx = ((bx + dx) * 2 + ox) as isize + dx_h * 2;
                                    let idx = dy * 8 + dx;
                                    if sy < 0 || sy >= h as isize || sx < 0 || sx >= w as isize {
                                        alt_blk[idx] = ref_blk[idx];
                                        continue;
                                    }
                                    let vn = (af.frame.sample_f32(sy as usize * w + sx as usize) - f_black)
                                        / f_denom;
                                    if vn >= 0.92 {
                                        // Clipped in alternative frame (+EV): substitute ref so clipped
                                        // values never corrupt the 8x8 DCT of unclipped neighbors.
                                        alt_blk[idx] = ref_blk[idx];
                                    } else {
                                        alt_blk[idx] = vn * af.empirical_gains[sub_idx];
                                        valid_px += 1;
                                    }
                                }
                            }
                        }
                        if valid_px < 24 {
                            continue;
                        }
                        let valid_frac = valid_px as f32 / 64.0;

                        dct8x8_forward(&alt_blk, &dct_cos, &mut tmp_blk, &mut alt_dct);

                        // Expected noise variance of (alt - ref) in DCT domain (orthonormal DCT
                        // preserves white-noise variance).
                        let g = af.empirical_gains[sub_idx];
                        let alt_var_scaled =
                            (sigma_read_sq * g * g + shot_slope * g * mean_v0.max(0.002)).max(1e-7);
                        let diff_var = ref_var + alt_var_scaled;

                        // Allow stronger +EV SNR boost in deep shadows (where reference is
                        // read-noise limited) while capping midtone weight <= 2.0 so reference
                        // sharpness dominates; Wiener shrinkage still guards all fine textures.
                        let shadow_blend = 1.0 - smoothstep(0.04, 0.14, mean_v0);
                        let plus_ev_cap = 2.0 + 3.0 * shadow_blend;
                        let w_snr = if g < 0.95 {
                            (1.0 / g.max(0.06)).powf(0.5 + 0.35 * shadow_blend).min(plus_ev_cap)
                        } else {
                            (1.0 / g).clamp(0.12, 1.0)
                        };
                        let base_w = conf * valid_frac * w_snr;

                        for u in 0..8 {
                            for v in 0..8 {
                                let k = u * 8 + v;
                                let d = alt_dct[k] - ref_dct[k];
                                let d2 = d * d;
                                // Tighter Wiener shrinkage on higher spatial frequencies protects
                                // fine textures and edges from any sub-pixel / 1px shift blur.
                                let c_freq = if u + v == 0 {
                                    4.5_f32
                                } else if u + v <= 2 {
                                    3.0_f32
                                } else {
                                    2.2_f32
                                };
                                let w_wiener = (c_freq * diff_var) / (d2 + c_freq * diff_var);
                                let wk = base_w * w_wiener;
                                sum_dct[k] += wk * alt_dct[k];
                                wgt_dct[k] += wk;
                            }
                        }
                    }

                    for k in 0..64 {
                        tmp_blk[k] = sum_dct[k] / wgt_dct[k].max(1e-6);
                    }
                    dct8x8_inverse(&tmp_blk, &dct_cos, &mut alt_dct, &mut out_blk);

                    for dy in 0..8 {
                        let wy = win1d[dy];
                        let p_off = (by + dy) * sw + bx;
                        for dx in 0..8 {
                            let ww = wy * win1d[dx];
                            acc_val[p_off + dx] += ww * out_blk[dy * 8 + dx];
                            acc_w[p_off + dx] += ww;
                        }
                    }
                }
            }

            // Finalize per-pixel output: combine DCT-denoised reference with unsaturated -EV
            // highlight recovery strictly where the reference pixel is clipping (v0 > 0.90).
            // Write finalized pixels directly into `merged` (eliminates extra `out_plane` allocation).
            for py in 0..sh {
                let y = py * 2 + oy;
                let hy = (y / 2).min(hh.saturating_sub(1));
                let p_off = py * sw;
                for px in 0..sw {
                    let x = px * 2 + ox;
                    let idx = p_off + px;
                    let v0 = ref_plane[idx];
                    let denoised = if acc_w[idx] > 1e-6 {
                        acc_val[idx] / acc_w[idx]
                    } else {
                        v0
                    };
                    let cell_idx = if cell_w > 0 && cell_h > 0 {
                        py.min(cell_h - 1) * cell_w + px.min(cell_w - 1)
                    } else {
                        0
                    };
                    let cell_v0_raw = if cell_w > 0 && cell_h > 0 {
                        ref_cell_max[cell_idx]
                    } else {
                        v0
                    };
                    // Bilinearly sample the smoothed 2x2 cell saturation weight at full-res pixel (x, y)
                    // so curved and diagonal highlight borders never show 2x2 block staircases.
                    let sat0_w = if cell_w > 1 && cell_h > 1 {
                        let fcy = ((y as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (cell_h - 1) as f32);
                        let fcx = ((x as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (cell_w - 1) as f32);
                        let cy0 = fcy.floor() as usize;
                        let cx0 = fcx.floor() as usize;
                        let cy1 = (cy0 + 1).min(cell_h - 1);
                        let cx1 = (cx0 + 1).min(cell_w - 1);
                        let ty = fcy - cy0 as f32;
                        let tx = fcx - cx0 as f32;
                        let w00 = sat0_w_smooth[cy0 * cell_w + cx0];
                        let w01 = sat0_w_smooth[cy0 * cell_w + cx1];
                        let w10 = sat0_w_smooth[cy1 * cell_w + cx0];
                        let w11 = sat0_w_smooth[cy1 * cell_w + cx1];
                        let w_bi = (1.0 - ty) * ((1.0 - tx) * w00 + tx * w01)
                            + ty * ((1.0 - tx) * w10 + tx * w11);
                        if cell_v0_raw >= 0.94 { 0.0 } else { w_bi }
                    } else if cell_w > 0 && cell_h > 0 {
                        sat0_w_smooth[cell_idx]
                    } else {
                        1.0 - smoothstep(0.76, 0.92, v0)
                    };
                    if sat0_w >= 0.999 {
                        merged[y * w + x] = denoised.clamp(-0.02, effective_headroom);
                        continue;
                    }
                    // Reference 2x2 cell is near or at saturation: recover highlight detail from -EV frames.
                    let hx = (x / 2).min(hw.saturating_sub(1));
                    let mut rec_w_sum = 0.0_f32;
                    let mut rec_v_sum = 0.0_f32;
                    let mut sat_floor = 0.0_f32;
                    for af in &active {
                        if af.gain_to_ref <= 1.05 {
                            continue;
                        }
                        // Smoothly interpolate the tile shift bilinearly across tile centers so
                        // highlight edges straddling a tile boundary never experience a 2px step shear.
                        let tsf = af.align.tile_size as f32;
                        let gy = ((hy as f32 + 0.5) / tsf - 0.5)
                            .clamp(0.0, (af.align.tiles_y - 1) as f32);
                        let gx = ((hx as f32 + 0.5) / tsf - 0.5)
                            .clamp(0.0, (af.align.tiles_x - 1) as f32);
                        let ty0 = gy.floor() as usize;
                        let tx0 = gx.floor() as usize;
                        let ty1 = (ty0 + 1).min(af.align.tiles_y - 1);
                        let tx1 = (tx0 + 1).min(af.align.tiles_x - 1);
                        let fy = gy - ty0 as f32;
                        let fx = gx - tx0 as f32;

                        let id00 = ty0 * af.align.tiles_x + tx0;
                        let id01 = ty0 * af.align.tiles_x + tx1;
                        let id10 = ty1 * af.align.tiles_x + tx0;
                        let id11 = ty1 * af.align.tiles_x + tx1;

                        let w00 = (1.0 - fy) * (1.0 - fx);
                        let w01 = (1.0 - fy) * fx;
                        let w10 = fy * (1.0 - fx);
                        let w11 = fy * fx;

                        let raw_conf = w00 * af.align.confidences[id00]
                            + w01 * af.align.confidences[id01]
                            + w10 * af.align.confidences[id10]
                            + w11 * af.align.confidences[id11];
                        let conf = smoothstep(0.25, 0.50, raw_conf);
                        if conf <= 1e-4 {
                            continue;
                        }
                        // Interpolate sub-pixel shifts_f (half-res) so high-contrast highlight edges
                        // align accurately without 1-2px full-res chromatic fringing.
                        let dy_f = w00 * af.align.shifts_f[id00].0
                            + w01 * af.align.shifts_f[id01].0
                            + w10 * af.align.shifts_f[id10].0
                            + w11 * af.align.shifts_f[id11].0;
                        let dx_f = w00 * af.align.shifts_f[id00].1
                            + w01 * af.align.shifts_f[id01].1
                            + w10 * af.align.shifts_f[id10].1
                            + w11 * af.align.shifts_f[id11].1;

                        // Bilinearly sample the same-color Bayer sub-plane at (py + dy_f, px + dx_f)
                        // preserving exact Bayer CFA phase with zero tile-boundary stair-stepping.
                        let spy_f = py as f32 + dy_f;
                        let spx_f = px as f32 + dx_f;
                        if spy_f < 0.0 || spx_f < 0.0 {
                            continue;
                        }
                        let spy0 = spy_f.floor() as usize;
                        let spx0 = spx_f.floor() as usize;
                        if spy0 >= sh || spx0 >= sw {
                            continue;
                        }
                        let spy1 = (spy0 + 1).min(sh.saturating_sub(1));
                        let spx1 = (spx0 + 1).min(sw.saturating_sub(1));
                        let fy_s = spy_f - spy0 as f32;
                        let fx_s = spx_f - spx0 as f32;
                        let ry0 = spy0 * 2 + oy;
                        let ry1 = spy1 * 2 + oy;
                        let rx0 = spx0 * 2 + ox;
                        let rx1 = spx1 * 2 + ox;
                        if ry0 >= h || rx0 >= w || ry1 >= h || rx1 >= w {
                            continue;
                        }
                        let f_black_arr = af.frame.black();
                        let f_white_arr = af.frame.white();
                        let f_denom = (f_white_arr[sub_idx] - f_black_arr[sub_idx]).max(1.0);
                        let f_black = f_black_arr[sub_idx];
                        let s00 = (af.frame.sample_f32(ry0 * w + rx0) - f_black) / f_denom;
                        let s01 = (af.frame.sample_f32(ry0 * w + rx1) - f_black) / f_denom;
                        let s10 = (af.frame.sample_f32(ry1 * w + rx0) - f_black) / f_denom;
                        let s11 = (af.frame.sample_f32(ry1 * w + rx1) - f_black) / f_denom;
                        let vn = (1.0 - fy_s) * ((1.0 - fx_s) * s00 + fx_s * s01)
                            + fy_s * ((1.0 - fx_s) * s10 + fx_s * s11);
                        let emp_g = af.empirical_gains[sub_idx];
                        let vi = vn * emp_g;

                        // Evaluate -EV saturation jointly across the bilinearly sampled 2x2 Bayer cell
                        // so all 4 channels share identical sub-pixel coordinates with zero rounding jitter.
                        let mut alt_cell_max_vn = vn;
                        if (spy0 * 2 + 1) < h && (spx0 * 2 + 1) < w && (spy1 * 2 + 1) < h && (spx1 * 2 + 1) < w {
                            let mut c_max = 0.0_f32;
                            for c_sub in 0..4_usize {
                                let coy = c_sub / 2;
                                let cox = c_sub % 2;
                                let c_denom = (f_white_arr[c_sub] - f_black_arr[c_sub]).max(1.0);
                                let c_black = f_black_arr[c_sub];
                                let cy0 = spy0 * 2 + coy;
                                let cy1 = spy1 * 2 + coy;
                                let cx0 = spx0 * 2 + cox;
                                let cx1 = spx1 * 2 + cox;
                                let cs00 = (af.frame.sample_f32(cy0 * w + cx0) - c_black) / c_denom;
                                let cs01 = (af.frame.sample_f32(cy0 * w + cx1) - c_black) / c_denom;
                                let cs10 = (af.frame.sample_f32(cy1 * w + cx0) - c_black) / c_denom;
                                let cs11 = (af.frame.sample_f32(cy1 * w + cx1) - c_black) / c_denom;
                                let cv = (1.0 - fy_s) * ((1.0 - fx_s) * cs00 + fx_s * cs01)
                                    + fy_s * ((1.0 - fx_s) * cs10 + fx_s * cs11);
                                if cv > c_max {
                                    c_max = cv;
                                }
                            }
                            alt_cell_max_vn = c_max;
                        }

                        let sat_i_w = 1.0 - smoothstep(0.84, 0.94, alt_cell_max_vn);
                        if sat_i_w <= 1e-4 {
                            // Even this underexposed frame saturated here: keep neutral cell floor.
                            sat_floor = sat_floor.max(vi);
                            continue;
                        }
                        // Smooth 2x2 cell-level consistency ramp (identical across all 4 Bayer channels):
                        // - Lower bound protects bloomed lamp rims while rejecting misaligned dark -EV samples.
                        // - Upper bound protects genuinely unclipped 0-EV transition/ceiling pixels (< 0.93)
                        //   from misaligned bright -EV lamp ghosts while leaving clipped cores (>= 0.94)
                        //   100% unconstrained so highlight recovery never drops or causes purple blocks.
                        let cell_vi_est = alt_cell_max_vn * af.gain_to_ref;
                        let consist_ref = cell_v0_raw.max(0.15);
                        let consist_lo = smoothstep(consist_ref * 0.45, consist_ref * 0.68, cell_vi_est);
                        let clipped_relax = smoothstep(0.88, 0.94, cell_v0_raw);
                        let upper_allowed = cell_v0_raw * 1.45 + 0.12;
                        let consist_hi = (1.0 - smoothstep(upper_allowed, upper_allowed * 1.60, cell_vi_est))
                            .max(clipped_relax);
                        let consist_w = consist_lo * consist_hi;
                        if consist_w > 1e-4 {
                            // Uniform cell-level monotonicity floor: if -EV is slightly darker than a
                            // near-saturated 0-EV cell due to edge shift, lift all 4 channels by the
                            // same scalar ratio so no dark hole is punched and WB ratios stay neutral.
                            let cell_floor = if cell_v0_raw >= 0.78 {
                                cell_v0_raw * (0.82 + 0.12 * smoothstep(0.78, 0.96, cell_v0_raw))
                            } else {
                                0.0
                            };
                            let lift_scale = if cell_vi_est > 1e-4 && cell_vi_est < cell_floor {
                                (cell_floor / cell_vi_est).min(1.6)
                            } else {
                                1.0
                            };
                            let w_i = conf * sat_i_w * consist_w / af.gain_to_ref.sqrt().max(1.0);
                            rec_w_sum += w_i;
                            rec_v_sum += w_i * (vi * lift_scale);
                        }
                    }
                    let final_v = if rec_w_sum > 1e-5 {
                        let rec_v = (rec_v_sum / rec_w_sum).max(sat_floor);
                        sat0_w * denoised + (1.0 - sat0_w) * rec_v
                    } else if sat_floor > denoised {
                        sat0_w * denoised + (1.0 - sat0_w) * sat_floor
                    } else {
                        denoised
                    };
                    merged[y * w + x] = final_v.clamp(-0.02, effective_headroom);
                }
            }
    }
    drop(ref_cell_max);
    drop(ref_cell_max_eff);
    drop(sat0_w_smooth);

    // Post-merge Bayer hot-pixel cleanup in 0-EV normalized space (black=0, white=1)
    // so any residual sensor defect that survived across burst frames is cleared cleanly
    // before headroom scaling.
    crate::decode::suppress_bayer_hot_pixels(&mut merged, w, h, 0, 0, w, h, 0.0, 1.0);

    // Note: Because highlight transition, -EV saturation, and consistency gating are now
    // evaluated jointly per 2x2 Bayer cell (using empirical per-channel gains), all 4 channels
    // in every 2x2 cell transition synchronously between 0-EV and -EV without cyan/magenta rings.

    // Reserve highlight headroom around the 99.5th percentile and cap external DNG headroom at
    // +1.50 EV (2.828x) so tiny 0.05% lamp filaments do not push BaselineExposure to +3.0 EV,
    // which causes extreme contrast & lifted grey shadows in third-party RAW editors.
    let total_px = merged.len();
    let step = (total_px / 65536).max(1);
    let mut hi_samples: Vec<f32> = Vec::with_capacity((total_px / step) + 1);
    let mut si = 0_usize;
    while si < total_px {
        hi_samples.push(merged[si]);
        si += step;
    }
    let p995_peak = if hi_samples.is_empty() {
        1.0_f32
    } else {
        hi_samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let q_idx = ((hi_samples.len() as f32 * 0.9995) as usize).min(hi_samples.len() - 1);
        hi_samples[q_idx]
    };
    let used_headroom = if p995_peak > 1.04 {
        (p995_peak * 1.05).clamp(1.0, effective_headroom.max(1.0))
    } else {
        1.0_f32
    };
    let headroom_stops = used_headroom.log2().max(0.0);

    let merged_probe_frame = BorrowedF32Frame {
        width: w,
        height: h,
        data: &merged,
        black: [0.0; 4],
        white: [1.0; 4],
        exposure_product: ref_f.exposure_product(),
    };
    let (merged_read_var, _) = estimate_bayer_noise_model(&merged_probe_frame);
    let merged_noise_std = merged_read_var.sqrt();

    MergedBayerResult {
        width: w,
        height: h,
        linear_bayer: merged,
        merged_frames,
        dropped_frames: dropped,
        headroom_stops,
        frame_aligned_ratios,
        ref_noise_std,
        merged_noise_std,
        empirical_gain_ratios,
        highlight_dropped,
        shadow_dropped,
        base_partial_frames,
    }
}

/// Estimates `(read_noise_var, shot_noise_slope)` directly from the reference Bayer frame
/// using a 2D diagonal high-pass filter `|(a + d) - (b + c)| / 2` on one green sub-channel.
fn estimate_bayer_noise_model<F: RawFramePixels>(ref_f: &F) -> (f32, f32) {
    let w = ref_f.width();
    let h = ref_f.height();
    let sw = w / 2;
    let sh = h / 2;
    if sw < 8 || sh < 8 {
        return (1e-5, 4e-4);
    }
    let sub_idx = 1; // Gr channel
    let r_white = ref_f.white();
    let r_black = ref_f.black();
    let denom = (r_white[sub_idx] - r_black[sub_idx]).max(1.0);
    let black = r_black[sub_idx];
    let step_y = (sh / 64).max(1);
    let step_x = (sw / 64).max(1);
    let mut low_res: Vec<f32> = Vec::new();
    let mut mid_res: Vec<f32> = Vec::new();
    let mut mid_vals: Vec<f32> = Vec::new();
    let mut py = 0;
    while py + 1 < sh {
        let y0 = py * 2;
        let y1 = (py + 1) * 2;
        let mut px = 0;
        while px + 1 < sw {
            let x0 = px * 2 + 1;
            let x1 = (px + 1) * 2 + 1;
            let a = (ref_f.sample_f32(y0 * w + x0) - black) / denom;
            let b = (ref_f.sample_f32(y0 * w + x1) - black) / denom;
            let c = (ref_f.sample_f32(y1 * w + x0) - black) / denom;
            let d = (ref_f.sample_f32(y1 * w + x1) - black) / denom;
            let m = 0.25 * (a + b + c + d);
            if m > -0.01 && m < 0.85 {
                let hp = ((a + d) - (b + c)).abs() * 0.5;
                if m < 0.08 {
                    low_res.push(hp);
                } else {
                    mid_res.push(hp);
                    mid_vals.push(m);
                }
            }
            px += step_x;
        }
        py += step_y;
    }
    fn mad_sigma(vals: &mut [f32]) -> Option<f32> {
        if vals.len() < 16 {
            return None;
        }
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        // Use 45th percentile to reject textured patches without under-biasing dark sensor noise.
        let q = vals[(vals.len() as f32 * 0.45) as usize];
        // For N(0, sigma^2), |X| 45th percentile is ~0.5978 * sigma.
        Some((q / 0.5978).clamp(0.0005, 0.18))
    }
    let s_low = mad_sigma(&mut low_res);
    let s_mid = mad_sigma(&mut mid_res);
    let read_var = match (s_low, s_mid) {
        (Some(sl), _) => (sl * sl).clamp(1e-6, 0.012),
        (None, Some(sm)) => (sm * sm * 0.5).clamp(1e-6, 0.012),
        (None, None) => 1.5e-5,
    };
    let shot_slope = if let Some(sm) = s_mid {
        let avg_m = (mid_vals.iter().sum::<f32>() / mid_vals.len().max(1) as f32).max(0.1);
        let var_mid = sm * sm;
        ((var_mid - read_var).max(0.0) / avg_m).clamp(1e-5, 0.015)
    } else {
        (read_var * 3.0).clamp(1e-5, 0.010)
    };
    (read_var, shot_slope)
}

#[inline]
fn dct8x8_forward(
    input: &[f32; 64],
    cos: &[[f32; 8]; 8],
    tmp: &mut [f32; 64],
    out: &mut [f32; 64],
) {
    for r in 0..8 {
        let row = &input[r * 8..r * 8 + 8];
        let t_off = r * 8;
        for u in 0..8 {
            let c = &cos[u];
            tmp[t_off + u] = row[0] * c[0]
                + row[1] * c[1]
                + row[2] * c[2]
                + row[3] * c[3]
                + row[4] * c[4]
                + row[5] * c[5]
                + row[6] * c[6]
                + row[7] * c[7];
        }
    }
    for col in 0..8 {
        for v in 0..8 {
            let c = &cos[v];
            out[v * 8 + col] = tmp[col] * c[0]
                + tmp[8 + col] * c[1]
                + tmp[16 + col] * c[2]
                + tmp[24 + col] * c[3]
                + tmp[32 + col] * c[4]
                + tmp[40 + col] * c[5]
                + tmp[48 + col] * c[6]
                + tmp[56 + col] * c[7];
        }
    }
}

#[inline]
fn dct8x8_inverse(
    input: &[f32; 64],
    cos: &[[f32; 8]; 8],
    tmp: &mut [f32; 64],
    out: &mut [f32; 64],
) {
    for col in 0..8 {
        for r in 0..8 {
            tmp[r * 8 + col] = input[col] * cos[0][r]
                + input[8 + col] * cos[1][r]
                + input[16 + col] * cos[2][r]
                + input[24 + col] * cos[3][r]
                + input[32 + col] * cos[4][r]
                + input[40 + col] * cos[5][r]
                + input[48 + col] * cos[6][r]
                + input[56 + col] * cos[7][r];
        }
    }
    for r in 0..8 {
        let t_off = r * 8;
        let o_off = r * 8;
        for x in 0..8 {
            out[o_off + x] = tmp[t_off] * cos[0][x]
                + tmp[t_off + 1] * cos[1][x]
                + tmp[t_off + 2] * cos[2][x]
                + tmp[t_off + 3] * cos[3][x]
                + tmp[t_off + 4] * cos[4][x]
                + tmp[t_off + 5] * cos[5][x]
                + tmp[t_off + 6] * cos[6][x]
                + tmp[t_off + 7] * cos[7][x];
        }
    }
}

/// Minimal TIFF/DNG metadata helper for reading ExposureTime/ISO and patching uncompressed
/// 16-bit Bayer CFA strips OR tiles + WhiteLevel in-place on Android DngCreator files.
enum DngPixelStorage {
    Strips {
        offsets: Vec<u64>,
        byte_counts: Vec<u64>,
    },
    Tiles {
        tile_width: usize,
        tile_length: usize,
        offsets: Vec<u64>,
        byte_counts: Vec<u64>,
    },
}

struct DngPatchLayout {
    little_endian: bool,
    storage: DngPixelStorage,
    white_level_value_offset: Option<(u64, u16, u32)>, // (file_offset, type_id, count)
    baseline_exposure_offset: Option<u64>,             // file offset of 8-byte SRATIONAL (num, den)
}

fn read_u16_e(buf: &[u8], off: usize, le: bool) -> u16 {
    if le {
        u16::from_le_bytes([buf[off], buf[off + 1]])
    } else {
        u16::from_be_bytes([buf[off], buf[off + 1]])
    }
}

fn read_u32_e(buf: &[u8], off: usize, le: bool) -> u32 {
    if le {
        u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    } else {
        u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }
}

fn write_u16_e(buf: &mut [u8], off: usize, val: u16, le: bool) {
    let b = if le { val.to_le_bytes() } else { val.to_be_bytes() };
    buf[off..off + 2].copy_from_slice(&b);
}

fn write_u32_e(buf: &mut [u8], off: usize, val: u32, le: bool) {
    let b = if le { val.to_le_bytes() } else { val.to_be_bytes() };
    buf[off..off + 4].copy_from_slice(&b);
}

fn read_tiff_u32_array(buf: &[u8], entry_off: usize, type_id: u16, count: u32, le: bool) -> Vec<u64> {
    let elem_size = match type_id {
        3 => 2_usize, // SHORT
        4 => 4_usize, // LONG
        _ => return Vec::new(),
    };
    let total = elem_size * count as usize;
    let data_off = if total <= 4 {
        entry_off + 8
    } else {
        read_u32_e(buf, entry_off + 8, le) as usize
    };
    if data_off + total > buf.len() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let p = data_off + i * elem_size;
        let v = if elem_size == 2 {
            read_u16_e(buf, p, le) as u64
        } else {
            read_u32_e(buf, p, le) as u64
        };
        out.push(v);
    }
    out
}

fn read_dng_exposure_product_from_bytes(buf: &[u8]) -> Option<f32> {
    if buf.len() < 16 {
        return None;
    }
    let le = match &buf[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let ifd0 = read_u32_e(buf, 4, le) as usize;
    let mut exp_sec: Option<f32> = None;
    let mut iso_val: Option<f32> = None;

    let mut scan_ifd = |ifd_off: usize, sub_ifds: &mut Vec<usize>| {
        if ifd_off + 2 > buf.len() {
            return;
        }
        let n = read_u16_e(buf, ifd_off, le) as usize;
        for i in 0..n {
            let e = ifd_off + 2 + i * 12;
            if e + 12 > buf.len() {
                break;
            }
            let tag = read_u16_e(buf, e, le);
            let typ = read_u16_e(buf, e + 2, le);
            let cnt = read_u32_e(buf, e + 4, le);
            match tag {
                0x8769 => {
                    // ExifIFDPointer
                    let off = read_u32_e(buf, e + 8, le) as usize;
                    if off > 0 && off < buf.len() {
                        sub_ifds.push(off);
                    }
                }
                0x829A if typ == 5 && cnt >= 1 => {
                    // ExposureTime (RATIONAL)
                    let off = read_u32_e(buf, e + 8, le) as usize;
                    if off + 8 <= buf.len() {
                        let num = read_u32_e(buf, off, le) as f32;
                        let den = read_u32_e(buf, off + 4, le) as f32;
                        if den > 0.0 && num > 0.0 {
                            exp_sec = Some(num / den);
                        }
                    }
                }
                0x8827 | 0x8832 if cnt >= 1 => {
                    // ISOSpeedRatings / RecommendedExposureIndex
                    let vals = read_tiff_u32_array(buf, e, typ, cnt, le);
                    if let Some(&v) = vals.first() {
                        if v > 0 && iso_val.is_none() {
                            iso_val = Some(v as f32);
                        }
                    }
                }
                0x014A => {
                    // SubIFDs
                    for sub in read_tiff_u32_array(buf, e, typ, cnt, le) {
                        if (sub as usize) > 0 && (sub as usize) < buf.len() {
                            sub_ifds.push(sub as usize);
                        }
                    }
                }
                _ => {}
            }
        }
        let next_ptr_off = ifd_off + 2 + n * 12;
        if next_ptr_off + 4 <= buf.len() {
            let next_ifd = read_u32_e(buf, next_ptr_off, le) as usize;
            if next_ifd > 0 && next_ifd < buf.len() {
                sub_ifds.push(next_ifd);
            }
        }
    };

    let mut queue = vec![ifd0];
    let mut visited = 0_usize;
    while let Some(off) = queue.pop() {
        if visited > 16 {
            break;
        }
        visited += 1;
        scan_ifd(off, &mut queue);
    }

    match (exp_sec, iso_val) {
        (Some(e), Some(i)) => Some((e * i).max(1e-7)),
        (Some(e), None) => Some((e * 100.0).max(1e-7)),
        _ => None,
    }
}

fn find_uncompressed_cfa_layout(buf: &[u8], expected_w: usize, expected_h: usize) -> Option<DngPatchLayout> {
    if buf.len() < 16 {
        return None;
    }
    let le = match &buf[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let ifd0 = read_u32_e(buf, 4, le) as usize;
    let mut queue = vec![ifd0];
    let mut visited = 0_usize;
    let mut baseline_exposure_loc: Option<u64> = None;

    while let Some(ifd_off) = queue.pop() {
        if visited > 16 || ifd_off + 2 > buf.len() {
            continue;
        }
        visited += 1;
        let n = read_u16_e(buf, ifd_off, le) as usize;
        let mut width = 0_usize;
        let mut height = 0_usize;
        let mut compression = 1_u64;
        let mut photometric = 0_u64;
        let mut bps = 0_u64;
        let mut strip_offsets = Vec::new();
        let mut strip_byte_counts = Vec::new();
        let mut tile_width = 0_usize;
        let mut tile_length = 0_usize;
        let mut tile_offsets = Vec::new();
        let mut tile_byte_counts = Vec::new();
        let mut white_level_loc: Option<(u64, u16, u32)> = None;

        for i in 0..n {
            let e = ifd_off + 2 + i * 12;
            if e + 12 > buf.len() {
                break;
            }
            let tag = read_u16_e(buf, e, le);
            let typ = read_u16_e(buf, e + 2, le);
            let cnt = read_u32_e(buf, e + 4, le);
            match tag {
                0x0100 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        width = v as usize;
                    }
                }
                0x0101 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        height = v as usize;
                    }
                }
                0x0102 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        bps = v;
                    }
                }
                0x0103 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        compression = v;
                    }
                }
                0x0106 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        photometric = v;
                    }
                }
                0x0111 => {
                    strip_offsets = read_tiff_u32_array(buf, e, typ, cnt, le);
                }
                0x0117 => {
                    strip_byte_counts = read_tiff_u32_array(buf, e, typ, cnt, le);
                }
                0x0142 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        tile_width = v as usize;
                    }
                }
                0x0143 => {
                    if let Some(&v) = read_tiff_u32_array(buf, e, typ, cnt, le).first() {
                        tile_length = v as usize;
                    }
                }
                0x0144 => {
                    tile_offsets = read_tiff_u32_array(buf, e, typ, cnt, le);
                }
                0x0145 => {
                    tile_byte_counts = read_tiff_u32_array(buf, e, typ, cnt, le);
                }
                0x014A => {
                    // SubIFDs
                    for sub in read_tiff_u32_array(buf, e, typ, cnt, le) {
                        if (sub as usize) > 0 && (sub as usize) < buf.len() {
                            queue.push(sub as usize);
                        }
                    }
                }
                0xC61D => {
                    // WhiteLevel
                    let elem_size = if typ == 3 { 2 } else { 4 };
                    let total = elem_size * cnt as usize;
                    let data_off = if total <= 4 {
                        (e + 8) as u64
                    } else {
                        read_u32_e(buf, e + 8, le) as u64
                    };
                    white_level_loc = Some((data_off, typ, cnt));
                }
                0xC62A if typ == 10 && cnt >= 1 => {
                    // BaselineExposure (SRATIONAL: 8 bytes at offset)
                    let off = read_u32_e(buf, e + 8, le) as u64;
                    if (off as usize) + 8 <= buf.len() && baseline_exposure_loc.is_none() {
                        baseline_exposure_loc = Some(off);
                    }
                }
                _ => {}
            }
        }

        // Follow TIFF next_ifd_offset chain (Android DngCreator may place CFA in IFD1 after IFD0 thumbnail)
        let next_ptr_off = ifd_off + 2 + n * 12;
        if next_ptr_off + 4 <= buf.len() {
            let next_ifd = read_u32_e(buf, next_ptr_off, le) as usize;
            if next_ifd > 0 && next_ifd < buf.len() {
                queue.push(next_ifd);
            }
        }

        if width == expected_w
            && height == expected_h
            && compression == 1
            && photometric == 32803
            && bps == 16
        {
            let expected_bytes = (expected_w * expected_h * 2) as u64;
            let total_strip_bytes: u64 = strip_byte_counts.iter().sum();
            if !strip_offsets.is_empty()
                && strip_offsets.len() == strip_byte_counts.len()
                && total_strip_bytes >= expected_bytes
            {
                return Some(DngPatchLayout {
                    little_endian: le,
                    storage: DngPixelStorage::Strips {
                        offsets: strip_offsets,
                        byte_counts: strip_byte_counts,
                    },
                    white_level_value_offset: white_level_loc,
                    baseline_exposure_offset: baseline_exposure_loc,
                });
            }
            if tile_width > 0
                && tile_length > 0
                && !tile_offsets.is_empty()
                && tile_offsets.len() == tile_byte_counts.len()
            {
                let tiles_across = (expected_w + tile_width - 1) / tile_width;
                let tiles_down = (expected_h + tile_length - 1) / tile_length;
                if tile_offsets.len() == tiles_across * tiles_down {
                    return Some(DngPatchLayout {
                        little_endian: le,
                        storage: DngPixelStorage::Tiles {
                            tile_width,
                            tile_length,
                            offsets: tile_offsets,
                            byte_counts: tile_byte_counts,
                        },
                        white_level_value_offset: white_level_loc,
                        baseline_exposure_offset: baseline_exposure_loc,
                    });
                }
            }
        }
    }
    None
}

/// Decodes `1..=4` Android Camera2 DNG files, aligns and merges them in linear Bayer RAW space
/// (dropping unalignable frames cleanly), and writes the merged high-dynamic-range 16-bit Bayer
/// image into `out_dng_path` while preserving 100% of the base DNG's OEM metadata/EXIF/LSC.
pub fn merge_raw_dng_burst(
    frame_paths: &[&Path],
    out_dng_path: &Path,
    max_extend_stops: f32,
) -> HdrMergeReport {
    merge_raw_dng_burst_with_exposures(frame_paths, None, out_dng_path, max_extend_stops)
}

pub fn merge_raw_dng_burst_with_exposures(
    frame_paths: &[&Path],
    exposure_products: Option<&[f32]>,
    out_dng_path: &Path,
    max_extend_stops: f32,
) -> HdrMergeReport {
    let input_frames = frame_paths.len();
    if input_frames == 0 {
        return HdrMergeReport {
            ok: false,
            input_frames: 0,
            merged_frames: 0,
            dropped_frames: 0,
            headroom_stops: 0.0,
            frame_aligned_ratios: Vec::new(),
            ref_noise_std: 0.0,
            merged_noise_std: 0.0,
            empirical_gain_ratios: Vec::new(),
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped: 0,
            shadow_dropped: 0,
            base_partial_frames: 0,
            error: Some("no input frames".to_string()),
        };
    }

    let base_path = frame_paths[0];
    if input_frames == 1 {
        if base_path != out_dng_path {
            if let Err(e) = fs::copy(base_path, out_dng_path) {
                return HdrMergeReport {
                    ok: false,
                    input_frames: 1,
                    merged_frames: 0,
                    dropped_frames: 0,
                    headroom_stops: 0.0,
                    frame_aligned_ratios: Vec::new(),
                    ref_noise_std: 0.0,
                    merged_noise_std: 0.0,
                    empirical_gain_ratios: Vec::new(),
                    dng_white_level: 0,
                    dng_baseline_exposure: 0.0,
                    highlight_dropped: 0,
                    shadow_dropped: 0,
                    base_partial_frames: 0,
                    error: Some(e.to_string()),
                };
            }
        }
        return HdrMergeReport {
            ok: true,
            input_frames: 1,
            merged_frames: 1,
            dropped_frames: 0,
            headroom_stops: 0.0,
            frame_aligned_ratios: Vec::new(),
            ref_noise_std: 0.0,
            merged_noise_std: 0.0,
            empirical_gain_ratios: Vec::new(),
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped: 0,
            shadow_dropped: 0,
            base_partial_frames: 0,
            error: None,
        };
    }

    let mut burst_frames: Vec<CompactRawFrame> = Vec::with_capacity(input_frames);
    for (idx, p) in frame_paths.iter().enumerate() {
        let raw = match rawler::decode_file(p) {
            Ok(r) => r,
            Err(_) if idx > 0 => continue,
            Err(e) => {
                return HdrMergeReport {
                    ok: false,
                    input_frames,
                    merged_frames: 0,
                    dropped_frames: 0,
                    headroom_stops: 0.0,
                    frame_aligned_ratios: Vec::new(),
                    ref_noise_std: 0.0,
                    merged_noise_std: 0.0,
                    empirical_gain_ratios: Vec::new(),
                    dng_white_level: 0,
                    dng_baseline_exposure: 0.0,
                    highlight_dropped: 0,
                    shadow_dropped: 0,
                    base_partial_frames: 0,
                    error: Some(format!("failed decoding base RAW: {e}")),
                }
            }
        };
        if raw.cpp != 1 {
            if idx == 0 {
                return HdrMergeReport {
                    ok: false,
                    input_frames,
                    merged_frames: 0,
                    dropped_frames: 0,
                    headroom_stops: 0.0,
                    frame_aligned_ratios: Vec::new(),
                    ref_noise_std: 0.0,
                    merged_noise_std: 0.0,
                    empirical_gain_ratios: Vec::new(),
                    dng_white_level: 0,
                    dng_baseline_exposure: 0.0,
                    highlight_dropped: 0,
                    shadow_dropped: 0,
                    base_partial_frames: 0,
                    error: Some("base RAW is not single-channel CFA".to_string()),
                };
            }
            continue;
        }
        let width = raw.width;
        let height = raw.height;
        let black = raw.blacklevel.as_bayer_array();
        let white = raw.whitelevel.as_bayer_array();
        let compact_data = match raw.data {
            rawler::RawImageData::Integer(v) => CompactRawData::U16(v),
            rawler::RawImageData::Float(v) => CompactRawData::F32(v),
        };
        let px_len = match &compact_data {
            CompactRawData::U16(v) => v.len(),
            CompactRawData::F32(v) => v.len(),
        };
        if px_len != width * height {
            continue;
        }
        let explicit_ev = exposure_products
            .and_then(|arr| arr.get(idx).copied())
            .filter(|&v| v.is_finite() && v > 1e-9);
        let ev_prod = explicit_ev
            .or_else(|| {
                fs::read(p)
                    .ok()
                    .and_then(|b| read_dng_exposure_product_from_bytes(&b))
            })
            .unwrap_or(1.0);
        burst_frames.push(CompactRawFrame {
            width,
            height,
            data: compact_data,
            black,
            white,
            exposure_product: ev_prod,
        });
    }

    if burst_frames.len() <= 1 {
        if base_path != out_dng_path {
            let _ = fs::copy(base_path, out_dng_path);
        }
        return HdrMergeReport {
            ok: true,
            input_frames,
            merged_frames: 1,
            dropped_frames: input_frames.saturating_sub(1),
            headroom_stops: 0.0,
            frame_aligned_ratios: Vec::new(),
            ref_noise_std: 0.0,
            merged_noise_std: 0.0,
            empirical_gain_ratios: Vec::new(),
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped: 0,
            shadow_dropped: 0,
            base_partial_frames: 0,
            error: None,
        };
    }

    // Pre-suppress isolated & paired Bayer hot pixels on each burst frame before alignment/DCT
    // so fixed-pattern ultrawide sensor defects do not stack across frames or inflate tile errors.
    for bf in &mut burst_frames {
        suppress_compact_frame_hot_pixels(bf);
    }
    let base_black = burst_frames[0].black;
    let base_white_0 = burst_frames[0].white[0];
    let merged = merge_bayer_burst_generic(&burst_frames, max_extend_stops);
    // Free all raw burst frame buffers BEFORE reading the full base DNG bytes for patching.
    drop(burst_frames);
    let w = merged.width;
    let h = merged.height;

    let mut base_bytes = match fs::read(base_path) {
        Ok(b) => b,
        Err(e) => {
            return HdrMergeReport {
                ok: false,
                input_frames,
                merged_frames: 0,
                dropped_frames: 0,
                headroom_stops: 0.0,
                frame_aligned_ratios: Vec::new(),
                ref_noise_std: 0.0,
                merged_noise_std: 0.0,
                empirical_gain_ratios: Vec::new(),
                dng_white_level: 0,
                dng_baseline_exposure: 0.0,
                highlight_dropped: 0,
                shadow_dropped: 0,
                base_partial_frames: 0,
                error: Some(format!("failed reading base DNG: {e}")),
            }
        }
    };

    let Some(layout) = find_uncompressed_cfa_layout(&base_bytes, w, h) else {
        // Fallback: keep base DNG untouched if compressed DNG cannot be patched in-place
        if base_path != out_dng_path {
            let _ = fs::copy(base_path, out_dng_path);
        }
        return HdrMergeReport {
            ok: false,
            input_frames,
            merged_frames: 1,
            dropped_frames: input_frames.saturating_sub(1),
            headroom_stops: 0.0,
            frame_aligned_ratios: Vec::new(),
            ref_noise_std: 0.0,
            merged_noise_std: 0.0,
            empirical_gain_ratios: Vec::new(),
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped: 0,
            shadow_dropped: 0,
            base_partial_frames: 0,
            error: Some("base DNG is not uncompressed 16-bit strip/tile CFA; kept base frame".to_string()),
        };
    };

    let new_white = 65535.0_f32;
    // Honor the user's configured HDR extension range (up to 6.0 EV) instead of hard-capping at 1.5 EV.
    // For extreme speculars above 94% of headroom, apply a shared 2x2 Bayer-cell ratio-preserving
    // rational shoulder so R:G:B chromaticity stays strictly locked (zero highlight hue shift).
    let dng_headroom_stops = merged.headroom_stops.min(max_extend_stops.clamp(1.0, 10.0));
    let headroom = 2.0_f32.powf(dng_headroom_stops);
    let knee = headroom * 0.94;
    let roll_span = (headroom - knee).max(1e-4);

    let encode_px = |y: usize, x: usize| -> u16 {
        let px_idx = y * w + x;
        let sub = (y % 2) * 2 + (x % 2);
        let blk = base_black[sub];
        let mut lin = merged.linear_bayer[px_idx];
        // Compute joint 2x2 Bayer cell peak so all 4 channels in the cell share the exact same
        // shoulder compression factor, preventing per-channel magenta/cyan/yellow highlight casts.
        let cy0 = y & !1;
        let cx0 = x & !1;
        if cy0 + 1 < h && cx0 + 1 < w {
            let p00 = merged.linear_bayer[cy0 * w + cx0];
            let p01 = merged.linear_bayer[cy0 * w + cx0 + 1];
            let p10 = merged.linear_bayer[(cy0 + 1) * w + cx0];
            let p11 = merged.linear_bayer[(cy0 + 1) * w + cx0 + 1];
            let cell_peak = p00.max(p01).max(p10).max(p11);
            if cell_peak > knee {
                let excess = cell_peak - knee;
                let compressed_peak = knee + roll_span * (excess / (excess + roll_span));
                lin *= compressed_peak / cell_peak;
            }
        } else if lin > knee {
            let excess = lin - knee;
            lin = knee + roll_span * (excess / (excess + roll_span));
        }
        // Keep symmetric signed readout noise around `blk` (clamp to 0..65535, NOT blk..65535)
        // so dark shadow mean stays strictly 0.0 after BlackLevel subtraction in external RAW editors.
        let v_scaled = lin / headroom;
        (blk + v_scaled * (new_white - blk))
            .round()
            .clamp(0.0, 65535.0) as u16
    };

    // Pack merged linear Bayer into 16-bit little/big-endian matching base DNG strip or tile layout
    match &layout.storage {
        DngPixelStorage::Strips { offsets, byte_counts } => {
            let mut pixel_cursor = 0_usize;
            for (&strip_off, &strip_len) in offsets.iter().zip(byte_counts.iter()) {
                let start = strip_off as usize;
                let len = strip_len as usize;
                if start + len > base_bytes.len() {
                    break;
                }
                let count_px = len / 2;
                for i in 0..count_px {
                    let px_idx = pixel_cursor + i;
                    if px_idx >= w * h {
                        break;
                    }
                    let y = px_idx / w;
                    let x = px_idx % w;
                    write_u16_e(&mut base_bytes, start + i * 2, encode_px(y, x), layout.little_endian);
                }
                pixel_cursor += count_px;
            }
        }
        DngPixelStorage::Tiles {
            tile_width,
            tile_length,
            offsets,
            byte_counts,
        } => {
            let tiles_across = (w + *tile_width - 1) / *tile_width;
            for (tid, (&tile_off, &tile_len)) in offsets.iter().zip(byte_counts.iter()).enumerate() {
                let start = tile_off as usize;
                let len = tile_len as usize;
                if start + len > base_bytes.len() {
                    continue;
                }
                let ty = tid / tiles_across;
                let tx = tid % tiles_across;
                let base_y = ty * *tile_length;
                let base_x = tx * *tile_width;
                for ly in 0..*tile_length {
                    let y = base_y + ly;
                    if y >= h {
                        break;
                    }
                    for lx in 0..*tile_width {
                        let x = base_x + lx;
                        if x >= w {
                            break;
                        }
                        let byte_pos = start + (ly * *tile_width + lx) * 2;
                        if byte_pos + 2 <= start + len && byte_pos + 2 <= base_bytes.len() {
                            write_u16_e(&mut base_bytes, byte_pos, encode_px(y, x), layout.little_endian);
                        }
                    }
                }
            }
        }
    }

    // Patch WhiteLevel tag to 65535 so full 16-bit shadow + HDR highlight range is active
    let mut patched_white_level = 65535_u32;
    if let Some((wl_off, typ, cnt)) = layout.white_level_value_offset {
        let elem_size = if typ == 3 { 2 } else { 4 };
        let start = wl_off as usize;
        if start + elem_size * cnt as usize <= base_bytes.len() {
            for i in 0..cnt as usize {
                let p = start + i * elem_size;
                if typ == 3 {
                    write_u16_e(&mut base_bytes, p, 65535, layout.little_endian);
                } else {
                    write_u32_e(&mut base_bytes, p, 65535, layout.little_endian);
                }
            }
        } else {
            patched_white_level = base_white_0.round() as u32;
        }
    } else {
        patched_white_level = base_white_0.round() as u32;
    }

    // Keep standard DNG BaselineExposure (Tag 0xC62A, SRATIONAL) aligned with HDR headroom scaling
    // so third-party viewers (system gallery, Snapseed, Lightroom) display exact 0-EV exposure.
    let mut patched_baseline_ev = 0.0_f32;
    if let Some(be_off) = layout.baseline_exposure_offset {
        let off = be_off as usize;
        if off + 8 <= base_bytes.len() {
            let orig_num = read_u32_e(&base_bytes, off, layout.little_endian) as i32;
            let orig_den = read_u32_e(&base_bytes, off + 4, layout.little_endian) as i32;
            let orig_ev = if orig_den != 0 {
                orig_num as f32 / orig_den as f32
            } else {
                0.0
            };
            patched_baseline_ev = orig_ev;
            if dng_headroom_stops > 1e-3 {
                let new_ev = (orig_ev + dng_headroom_stops).clamp(-8.0, 12.0);
                let new_num = (new_ev * 1000.0).round() as i32;
                write_u32_e(&mut base_bytes, off, new_num as u32, layout.little_endian);
                write_u32_e(&mut base_bytes, off + 4, 1000_u32, layout.little_endian);
                patched_baseline_ev = new_ev;
            }
        }
    }

    // Strip any old PMHDRv1 footer before appending the fresh one
    if base_bytes.len() >= 16 && &base_bytes[base_bytes.len() - 16..base_bytes.len() - 8] == PM_HDR_MAGIC {
        base_bytes.truncate(base_bytes.len() - 16);
    }
    base_bytes.extend_from_slice(PM_HDR_MAGIC);
    base_bytes.extend_from_slice(&dng_headroom_stops.to_le_bytes());
    base_bytes.extend_from_slice(&(merged.merged_frames as u32).to_le_bytes());

    let write_res = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(out_dng_path)
        .and_then(|mut f| f.write_all(&base_bytes));

    match write_res {
        Ok(()) => HdrMergeReport {
            ok: true,
            input_frames,
            merged_frames: merged.merged_frames,
            dropped_frames: merged.dropped_frames,
            headroom_stops: dng_headroom_stops,
            frame_aligned_ratios: merged.frame_aligned_ratios,
            ref_noise_std: merged.ref_noise_std,
            merged_noise_std: merged.merged_noise_std,
            empirical_gain_ratios: merged.empirical_gain_ratios,
            dng_white_level: patched_white_level,
            dng_baseline_exposure: patched_baseline_ev,
            highlight_dropped: merged.highlight_dropped,
            shadow_dropped: merged.shadow_dropped,
            base_partial_frames: merged.base_partial_frames,
            error: None,
        },
        Err(e) => HdrMergeReport {
            ok: false,
            input_frames,
            merged_frames: 0,
            dropped_frames: 0,
            headroom_stops: 0.0,
            frame_aligned_ratios: Vec::new(),
            ref_noise_std: 0.0,
            merged_noise_std: 0.0,
            empirical_gain_ratios: Vec::new(),
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped: 0,
            shadow_dropped: 0,
            base_partial_frames: 0,
            error: Some(format!("failed writing merged DNG: {e}")),
        },
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round70_compact_u16_hdr_merge_matches_f32_exactly() {
        let w = 64_usize;
        let h = 64_usize;
        let make_plane = |base: u16, delta: u16| -> Vec<u16> {
            let mut v = vec![0u16; w * h];
            for y in 0..h {
                for x in 0..w {
                    v[y * w + x] = base.saturating_add(((x + y) as u16) % delta.max(1));
                }
            }
            v
        };
        let u0 = make_plane(4000, 120);
        let u1 = make_plane(2000, 60);
        let u2 = make_plane(4010, 120);
        let compact = vec![
            CompactRawFrame {
                width: w,
                height: h,
                data: CompactRawData::U16(u0.clone()),
                black: [64.0; 4],
                white: [16383.0; 4],
                exposure_product: 1.0,
            },
            CompactRawFrame {
                width: w,
                height: h,
                data: CompactRawData::U16(u1.clone()),
                black: [64.0; 4],
                white: [16383.0; 4],
                exposure_product: 0.5,
            },
            CompactRawFrame {
                width: w,
                height: h,
                data: CompactRawData::U16(u2.clone()),
                black: [64.0; 4],
                white: [16383.0; 4],
                exposure_product: 1.0,
            },
        ];
        let f32_frames = vec![
            RawBurstFrame {
                width: w,
                height: h,
                data: u0.iter().map(|&x| x as f32).collect(),
                black: [64.0; 4],
                white: [16383.0; 4],
                exposure_product: 1.0,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: u1.iter().map(|&x| x as f32).collect(),
                black: [64.0; 4],
                white: [16383.0; 4],
                exposure_product: 0.5,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: u2.iter().map(|&x| x as f32).collect(),
                black: [64.0; 4],
                white: [16383.0; 4],
                exposure_product: 1.0,
            },
        ];
        let r_compact = merge_bayer_burst_generic(&compact, 3.0);
        let r_f32 = merge_bayer_burst_in_memory(&f32_frames, 3.0);
        assert_eq!(r_compact.merged_frames, r_f32.merged_frames);
        assert_eq!(r_compact.linear_bayer, r_f32.linear_bayer);
        assert!((r_compact.headroom_stops - r_f32.headroom_stops).abs() < 1e-6);
    }

    #[test]
    fn round71_high_iso_flicker_frames_align_and_denoise_without_dropping() {
        let w = 128_usize;
        let h = 128_usize;
        let mut seed = 0x1234_5678_u64;
        let mut next_noise = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u1 = ((seed >> 33) as f32 / (u32::MAX as f32)).clamp(1e-5, 0.9999);
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u2 = (seed >> 33) as f32 / (u32::MAX as f32);
            (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
        };
        let black = [64.0_f32; 4];
        let white = [16383.0_f32; 4];
        let span = white[0] - black[0];
        let mut base_clean = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let grad = 0.08 + 0.14 * (x as f32 / w as f32);
                let tex = if ((x / 8) + (y / 8)) % 2 == 0 { 0.04 } else { 0.0 };
                base_clean[y * w + x] = grad + tex;
            }
        }
        // Simulate 4 medium-high ISO frames with std=0.045 linear noise and 8% indoor LED flicker
        let flicker = [1.0_f32, 1.07, 0.94, 1.05];
        let frames: Vec<RawBurstFrame> = flicker
            .iter()
            .map(|&fl| {
                let data = base_clean
                    .iter()
                    .map(|&v| (black[0] + (v * fl + next_noise() * 0.045) * span).clamp(0.0, 16383.0))
                    .collect();
                RawBurstFrame {
                    width: w,
                    height: h,
                    data,
                    black,
                    white,
                    exposure_product: 1.0,
                }
            })
            .collect();
        let res = merge_bayer_burst_in_memory(&frames, 3.0);
        assert_eq!(res.merged_frames, 4, "all 4 high-ISO flicker frames should align, ratios={:?}", res.frame_aligned_ratios);
        assert_eq!(res.dropped_frames, 0);
        let ref_rms: f32 = (frames[0]
            .data
            .iter()
            .zip(base_clean.iter())
            .map(|(&raw_v, &clean)| {
                let v = (raw_v - black[0]) / span;
                (v - clean).powi(2)
            })
            .sum::<f32>()
            / (w * h) as f32)
            .sqrt();
        let merged_rms: f32 = (res
            .linear_bayer
            .iter()
            .zip(base_clean.iter())
            .map(|(&v, &clean)| (v - clean).powi(2))
            .sum::<f32>()
            / (w * h) as f32)
            .sqrt();
        assert!(
            merged_rms < ref_rms * 0.75,
            "4-frame denoise should reduce RMS noise significantly: ref_rms={} merged_rms={}",
            ref_rms,
            merged_rms
        );
    }

    #[test]
    fn round71_scheme_a_6frame_recovers_deep_highlights_without_color_cast() {
        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [16383.0_f32; 4];
        let span = white[0] - black[0];
        // Neutral scene with midtones at 0.25 and a bright +4.5 EV (22.6x) neutral highlight patch
        let make_frame = |exp_prod: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let in_hl = (44..84).contains(&y) && (44..84).contains(&x);
                    let sig = if in_hl { 22.6_f32 } else { 0.25_f32 + 0.05 * ((x % 16) as f32 / 16.0) };
                    let raw_n = (sig * exp_prod).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + raw_n * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp_prod,
            }
        };
        // Scheme A: 4x 0EV + -3EV (1/8) + -6EV (1/64)
        let frames = vec![
            make_frame(1.0),
            make_frame(1.0),
            make_frame(1.0),
            make_frame(1.0),
            make_frame(1.0 / 8.0),
            make_frame(1.0 / 64.0),
        ];
        let res = merge_bayer_burst_in_memory(&frames, 6.0);
        assert_eq!(res.merged_frames, 6);
        assert!(res.headroom_stops > 4.0, "expected >4.0 EV headroom, got {}", res.headroom_stops);
        // Check center highlight 2x2 Bayer cell is neutral (no color cast) and near 22.6
        let c00 = res.linear_bayer[64 * w + 64];
        let c01 = res.linear_bayer[64 * w + 65];
        let c10 = res.linear_bayer[65 * w + 64];
        let c11 = res.linear_bayer[65 * w + 65];
        assert!(c00 > 18.0 && c00 < 26.0, "highlight value out of range: {c00}");
        let max_c = c00.max(c01).max(c10).max(c11);
        let min_c = c00.min(c01).min(c10).min(c11);
        assert!(
            (max_c - min_c) / max_c.max(1e-3) < 0.03,
            "recovered highlight must stay neutral (no color cast): [{c00}, {c01}, {c10}, {c11}]"
        );
    }

    #[test]
    fn round75_base_0ev_partial_motion_merges_static_region_without_dropping_frame() {
        let w = 160_usize;
        let h = 160_usize;
        let black = [64.0_f32; 4];
        let white = [16383.0_f32; 4];
        let span = white[0] - black[0];
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next_noise = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u1 = ((seed >> 32) as f32 / (u32::MAX as f32)).clamp(1e-5, 0.9999);
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u2 = (seed >> 32) as f32 / (u32::MAX as f32);
            (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
        };

        // Non-periodic multi-scale natural-like texture so global alignment locks uniquely at (0,0)
        let mut base_clean = vec![0.0_f32; w * h];
        for y in 0..h {
            let fy = y as f32 / h as f32;
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let blob1 = 0.14 * (-( (fx - 0.25).powi(2) + (fy - 0.30).powi(2) ) * 18.0).exp();
                let blob2 = 0.12 * (-( (fx - 0.72).powi(2) + (fy - 0.25).powi(2) ) * 22.0).exp();
                let wave = 0.05 * (fx * 11.0 + fy * 7.0).sin() * (fx * 5.0 - fy * 13.0).cos();
                base_clean[y * w + x] = (0.20 + 0.10 * fx + 0.06 * fy + blob1 + blob2 + wave).clamp(0.05, 0.75);
            }
        }

        let mut frames = Vec::with_capacity(4);
        for f_idx in 0..4 {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let is_moving_obj = y >= 64 && x >= 64; // 36% corner moving subject, 64% static
                    let sig = if f_idx == 0 || !is_moving_obj {
                        base_clean[y * w + x]
                    } else {
                        // High-contrast moving subject that must not ghost into the merged frame
                        0.84_f32
                    };
                    data[y * w + x] =
                        (black[0] + (sig + next_noise() * 0.035) * span).clamp(0.0, 16383.0);
                }
            }
            frames.push(RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0,
            });
        }

        let res = merge_bayer_burst_in_memory(&frames, 3.0);
        assert_eq!(
            res.merged_frames, 4,
            "partial-motion 0-EV frames should be kept for regional fusion, ratios={:?}",
            res.frame_aligned_ratios
        );
        assert_eq!(res.dropped_frames, 0);
        assert!(res.base_partial_frames >= 3);

        // Static zone (interior 8..56, 8..56) should get strong multi-frame noise reduction.
        let mut ref_sq_static = 0.0_f32;
        let mut merged_sq_static = 0.0_f32;
        let mut n_static = 0_usize;
        for y in 8..56 {
            for x in 8..56 {
                let idx = y * w + x;
                let ref_n = (frames[0].data[idx] - black[0]) / span;
                let clean = base_clean[idx];
                ref_sq_static += (ref_n - clean).powi(2);
                merged_sq_static += (res.linear_bayer[idx] - clean).powi(2);
                n_static += 1;
            }
        }
        let ref_rms_static = (ref_sq_static / n_static as f32).sqrt();
        let merged_rms_static = (merged_sq_static / n_static as f32).sqrt();
        assert!(
            merged_rms_static < ref_rms_static * 0.78,
            "static region must still denoise cleanly: ref_rms={} merged_rms={}",
            ref_rms_static,
            merged_rms_static
        );

        // Moving zone (interior 112..148, 112..148) must stay faithful to ref (zero ghosting).
        let mut diff_sq_move = 0.0_f32;
        let mut n_move = 0_usize;
        for y in 112..148 {
            for x in 112..148 {
                let idx = y * w + x;
                let ref_n = (frames[0].data[idx] - black[0]) / span;
                diff_sq_move += (res.linear_bayer[idx] - ref_n).powi(2);
                n_move += 1;
            }
        }
        let move_rms = (diff_sq_move / n_move as f32).sqrt();
        assert!(
            move_rms < 0.03,
            "moving region must fall back cleanly to reference without ghosting: move_rms={}",
            move_rms
        );
    }

    #[test]
    fn round75_highlight_and_shadow_brackets_drop_independently() {
        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [16383.0_f32; 4];
        let span = white[0] - black[0];

        let make_scene_frame = |exp_prod: f32, scramble: bool| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sig = if scramble {
                        // Completely mismatched bright uniform-vs-dark inversion (cannot align to dark ref)
                        if (x + y) % 64 < 32 { 3.2_f32 } else { 0.002_f32 }
                    } else if (44..84).contains(&y) && (44..84).contains(&x) {
                        6.0_f32
                    } else {
                        let tex = if ((x / 8) + (y / 8)) % 2 == 0 { 0.04 } else { 0.0 };
                        0.05 + 0.12 * (x as f32 / w as f32) + tex
                    };
                    let raw_n = (sig * exp_prod).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + raw_n * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp_prod,
            }
        };

        // Case 1: -EV highlight frame is unalignable, +EV shadow frame is aligned -> drop ONLY -EV.
        let frames_bad_hl = vec![
            make_scene_frame(1.0, false),
            make_scene_frame(0.25, true), // -2 EV scrambled
            make_scene_frame(4.0, false), // +2 EV aligned
        ];
        let res_bad_hl = merge_bayer_burst_in_memory(&frames_bad_hl, 3.0);
        assert_eq!(res_bad_hl.highlight_dropped, 1, "only -EV should be dropped");
        assert_eq!(res_bad_hl.shadow_dropped, 0, "+EV must remain active");
        assert_eq!(res_bad_hl.merged_frames, 2, "ref + +EV should merge");

        // Case 2: +EV shadow frame is unalignable, -EV highlight frame is aligned -> drop ONLY +EV.
        let frames_bad_sh = vec![
            make_scene_frame(1.0, false),
            make_scene_frame(0.25, false), // -2 EV aligned
            make_scene_frame(4.0, true),   // +2 EV scrambled
        ];
        let res_bad_sh = merge_bayer_burst_in_memory(&frames_bad_sh, 3.0);
        assert_eq!(res_bad_sh.highlight_dropped, 0, "-EV must remain active");
        assert_eq!(res_bad_sh.shadow_dropped, 1, "only +EV should be dropped");
        assert_eq!(res_bad_sh.merged_frames, 2, "ref + -EV should merge");
        assert!(
            res_bad_sh.headroom_stops > 1.5,
            "retained -EV should still recover highlights: headroom={}",
            res_bad_sh.headroom_stops
        );
    }

    #[test]
    fn round76_highlight_edge_no_color_fringe_and_10ev_headroom() {
        let w = 128usize;
        let h = 128usize;
        // Simulate a neutral bright lamp box (5.5x white = +2.45 EV, plus a 10-EV core)
        // on a textured midtone background, where G channel clips earlier than R/B in 0-EV
        // (white balance sensitivity G=1.0, R=0.65, B=0.55) to verify edge color ratio stays neutral.
        let make_frame = |exp_prod: f32, max_core: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let cy = y / 2;
                    let cx = x / 2;
                    // Neutral lamp core with soft 2-cell edge
                    let dy = (cy as f32 - 32.0).abs();
                    let dx = (cx as f32 - 32.0).abs();
                    let dist = dy.max(dx);
                    let true_luma = if dist <= 8.0 {
                        max_core
                    } else if dist <= 10.0 {
                        // Steep edge from max_core down to 0.30
                        let t = (dist - 8.0) / 2.0;
                        max_core * (1.0 - t) + 0.30 * t
                    } else {
                        // Textured midtone background
                        0.22 + 0.08 * ((cx as f32 * 0.25).sin() * (cy as f32 * 0.25).cos())
                    };
                    // RGGB channel sensitivities (G clips first in 0-EV)
                    let ch_sens = match (y % 2, x % 2) {
                        (0, 0) => 0.65_f32, // R
                        (0, 1) | (1, 0) => 1.00_f32, // G
                        _ => 0.55_f32, // B
                    };
                    let val = (true_luma * ch_sens * exp_prod).clamp(0.0, 1.0);
                    data[y * w + x] = 64.0 + val * (4095.0 - 64.0);
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [64.0; 4],
                white: [4095.0; 4],
                exposure_product: exp_prod,
            }
        };

        // 10-EV extend test: 0-EV + -3 EV + -7 EV + -10 EV with 128x (+7 EV) lamp core
        let frames = vec![
            make_frame(1.0, 128.0),
            make_frame(0.125, 128.0),      // -3 EV
            make_frame(1.0 / 128.0, 128.0), // -7 EV
            make_frame(1.0 / 1024.0, 128.0), // -10 EV
        ];
        let res = merge_bayer_burst_in_memory(&frames, 10.0);
        assert!(
            res.headroom_stops > 6.5,
            "10-stop HDR merge must recover >6.5 EV headroom, got {}",
            res.headroom_stops
        );
        // Check lamp edge cells (dist in 8..10): R/G ratio should remain close to true 0.65
        // and B/G close to true 0.55 (no magenta/cyan/blue fringe).
        let mut max_rb_err = 0.0_f32;
        for cy in 22..43 {
            for cx in 22..43 {
                let dist = (cy as f32 - 32.0).abs().max((cx as f32 - 32.0).abs());
                if (7.5..=10.5).contains(&dist) {
                    let r = res.linear_bayer[(cy * 2) * w + (cx * 2)];
                    let g = 0.5
                        * (res.linear_bayer[(cy * 2) * w + (cx * 2 + 1)]
                            + res.linear_bayer[(cy * 2 + 1) * w + (cx * 2)]);
                    let b = res.linear_bayer[(cy * 2 + 1) * w + (cx * 2 + 1)];
                    if g > 0.2 {
                        let rg_err = (r / g - 0.65).abs();
                        let bg_err = (b / g - 0.55).abs();
                        max_rb_err = max_rb_err.max(rg_err).max(bg_err);
                    }
                }
            }
        }
        assert!(
            max_rb_err < 0.08,
            "highlight edge R/G and B/G ratios must stay clean without color fringe, max_err={max_rb_err}"
        );
    }

    #[test]
    fn round77_ultrawide_high_noise_and_flicker_stationary_burst_merges_and_denoises() {
        let w = 160usize;
        let h = 160usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let dyn_r = white[0] - black[0];

        let make_noisy_frame = |seed: u64, flicker: f32, shift_y: isize, shift_x: isize| -> RawBurstFrame {
            let mut rng = seed ^ 0x9E37_79B9_7F4A_7C15;
            let mut next_gauss = || -> f32 {
                let mut acc = 0.0_f32;
                for _ in 0..4 {
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let u = ((rng >> 33) as f32) / (u32::MAX as f32) * 2.0 - 1.0;
                    acc += u;
                }
                acc * 0.866
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sy = (y as isize - shift_y).clamp(0, h as isize - 1) as f32;
                    let sx = (x as isize - shift_x).clamp(0, w as isize - 1) as f32;
                    let base = 0.06
                        + 0.07 * ((sx * 0.14).sin() * (sy * 0.11).cos() * 0.5 + 0.5)
                        + if ((sx as usize / 20) + (sy as usize / 20)) % 2 == 0 { 0.04 } else { 0.0 };
                    let noisy = (base * flicker + next_gauss() * 0.022).clamp(-0.02, 1.0);
                    data[y * w + x] = black[0] + noisy * dyn_r;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0,
            }
        };

        let frames = vec![
            make_noisy_frame(1, 1.00, 0, 0),
            make_noisy_frame(2, 1.14, 0, 2),
            make_noisy_frame(3, 0.88, 2, 0),
            make_noisy_frame(4, 1.06, 2, 2),
        ];
        let res = merge_bayer_burst_in_memory(&frames, 6.0);
        assert_eq!(
            res.merged_frames, 4,
            "all 4 stationary noisy ultrawide frames must merge: merged={}, dropped={}, ratios={:?}",
            res.merged_frames, res.dropped_frames, res.frame_aligned_ratios
        );
        assert!(
            res.merged_noise_std < res.ref_noise_std * 0.72,
            "merged ultrawide noise must drop significantly: ref={}, merged={}",
            res.ref_noise_std, res.merged_noise_std
        );
    }

    #[test]
    fn round78_diagonal_hdr_highlight_edge_has_no_punched_black_dots() {
        let w = 128usize;
        let h = 128usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let range = 4095.0 - 64.0;

        let make_diag_frame = |exp_scale: f32, dx: f32, dy: f32, exp_ns: f64| -> RawBurstFrame {
            let mut pixels = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let xf = x as f32 + dx;
                    let yf = y as f32 + dy;
                    // ~22-degree diagonal ceiling cove edge: dark ceiling (0.12) vs bright 4x HDR light (4.2)
                    let signed_dist = yf - (36.0 + 0.42 * xf);
                    let edge_t = ((signed_dist + 1.5) / 3.0).clamp(0.0, 1.0);
                    let scene = 0.12 + (4.2 - 0.12) * edge_t;
                    let lin = (scene * exp_scale).clamp(0.0, 1.0);
                    pixels[y * w + x] = (64.0 + lin * range).round().clamp(0.0, 4095.0);
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data: pixels,
                black,
                white,
                exposure_product: (exp_ns * 200.0) as f32,
            }
        };

        // 0-EV ref + 0-EV burst + -3 EV underexposure with 0.8px sub-pixel edge mismatch
        let frames = vec![
            make_diag_frame(1.0, 0.0, 0.0, 0.01),
            make_diag_frame(1.0, 0.0, 0.0, 0.01),
            make_diag_frame(0.125, 0.8, -0.5, 0.00125),
        ];
        let out = merge_bayer_burst_in_memory(&frames, 6.0);
        assert!(out.merged_frames >= 2);
        // Along the bright side of the diagonal edge, no pixel may drop into a dark/black dot (< 0.55)
        let mut dark_holes = 0usize;
        for y in 16..(h - 16) {
            for x in 16..(w - 16) {
                let signed_dist = (y as f32) - (36.0 + 0.42 * (x as f32));
                if signed_dist >= 1.5 {
                    let v = out.linear_bayer[y * w + x];
                    if v < 0.55 {
                        dark_holes += 1;
                    }
                }
            }
        }
        assert_eq!(
            dark_holes, 0,
            "diagonal HDR highlight edge must have zero punched black dots, found {dark_holes}"
        );
    }

    #[test]
    fn round82_bright_ceiling_chandelier_minus6ev_flicker_has_no_highlight_drift() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = white[0] - black[0];

        // Realistic indoor chandelier scene:
        // - Bright flat white ceiling (0.86) surrounding the lampshades (unsaturated in 0-EV)
        // - Two super-bright overexposed lampshades (8.0x white, clipped in 0-EV)
        // - Dark brown chandelier arm (0.08) crossing in front of the lower lampshade
        let sample_scene = |yf: f32, xf: f32| -> f32 {
            // Dark curved chandelier arm
            let arm_y = 172.0 + 0.18 * (xf - 128.0);
            if (yf - arm_y).abs() <= 7.0 && (48.0..=208.0).contains(&xf) {
                return 0.08;
            }
            // Upper-right bright lampshade
            if (52.0..=108.0).contains(&yf) && (120.0..=164.0).contains(&xf) {
                return 8.0;
            }
            // Lower-middle bright lampshade
            if (148.0..=196.0).contains(&yf) && (72.0..=116.0).contains(&xf) {
                return 8.0;
            }
            // Bright unsaturated white ceiling with gentle shading
            0.84 + 0.04 * (xf / w as f32)
        };

        let make_frame = |exp_prod: f32, flicker: f32, shift_y: isize, shift_x: isize, noise_std: f32, mut seed: u64| -> RawBurstFrame {
            let mut next_n = || -> f32 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((seed >> 33) as f32 / (u32::MAX as f32)).clamp(1e-5, 0.9999);
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (seed >> 33) as f32 / (u32::MAX as f32);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sy = (y as isize - shift_y).clamp(0, h as isize - 1) as f32;
                    let sx = (x as isize - shift_x).clamp(0, w as isize - 1) as f32;
                    let sig = sample_scene(sy, sx) * flicker;
                    let raw_n = (sig * exp_prod + next_n() * noise_std).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + raw_n * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp_prod,
            }
        };

        // Case 1: Stationary shot with -6 EV under 0.80x AC flicker + read noise.
        // Previously, skipping ref_s!=0 allowed the -6 EV lampshades to drift 40-60px onto the ceiling.
        let frames_static = vec![
            make_frame(1.0, 1.0, 0, 0, 0.004, 0x1111),
            make_frame(1.0 / 64.0, 0.80, 0, 0, 0.0012, 0x2222),
        ];
        let res_static = merge_bayer_burst_in_memory(&frames_static, 6.0);
        assert_eq!(res_static.merged_frames, 2, "stationary -6 EV chandelier must merge");
        assert_eq!(res_static.highlight_dropped, 0);
        // Inside the upper-right lampshade: must recover bright HDR highlight (> 5.0)
        let lamp_v = res_static.linear_bayer[80 * w + 142];
        assert!(lamp_v > 5.0, "lampshade core must recover >5.0, got {lamp_v}");
        // Ceiling 16..56px to the right of the upper-right lampshade: must NOT have shifted lamp ghost (> 1.25)
        let mut ceiling_ghost_max = 0.0_f32;
        for y in 52..108 {
            for x in 176..224 {
                ceiling_ghost_max = ceiling_ghost_max.max(res_static.linear_bayer[y * w + x]);
            }
        }
        assert!(
            ceiling_ghost_max < 1.25,
            "ceiling beside lampshade must have zero brushstroke drift, max={ceiling_ghost_max}"
        );
        // Dark chandelier arm crossing the lower lampshade: must stay dark (< 0.25), zero white smear
        let mut arm_max = 0.0_f32;
        for x in 76..112 {
            let y = (172.0 + 0.18 * (x as f32 - 128.0)).round() as usize;
            arm_max = arm_max.max(res_static.linear_bayer[y * w + x]);
        }
        assert!(
            arm_max < 0.25,
            "dark chandelier arm must have zero white highlight smear, max={arm_max}"
        );

        // Case 2: Small real handheld shift (+4, -6) full-res px between 0-EV and -6 EV
        let frames_shift = vec![
            make_frame(1.0, 1.0, 0, 0, 0.004, 0x3333),
            make_frame(1.0 / 64.0, 0.85, 4, -6, 0.0012, 0x4444),
        ];
        let res_shift = merge_bayer_burst_in_memory(&frames_shift, 6.0);
        assert_eq!(res_shift.merged_frames, 2, "shifted -6 EV chandelier must align and merge");
        let lamp_s = res_shift.linear_bayer[80 * w + 142];
        assert!(lamp_s > 5.0, "shifted lampshade core must recover >5.0, got {lamp_s}");
        let mut shift_ghost_max = 0.0_f32;
        for y in 52..108 {
            for x in 176..224 {
                shift_ghost_max = shift_ghost_max.max(res_shift.linear_bayer[y * w + x]);
            }
        }
        assert!(
            shift_ghost_max < 1.25,
            "shifted -6 EV ceiling must have zero brushstroke ghost, max={shift_ghost_max}"
        );
    }
}

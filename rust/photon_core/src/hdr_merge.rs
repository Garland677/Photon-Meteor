use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

const PM_HDR_MAGIC: &[u8; 8] = b"PMHDRv1\0";
const PMRAW_MAGIC: &[u8; 4] = b"PMRW";
const PMRAW_HEADER_LEN: usize = 64;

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
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub decode_ms: u64,
    #[serde(default)]
    pub align_ms: u64,
    #[serde(default)]
    pub fusion_ms: u64,
    #[serde(default)]
    pub encode_ms: u64,
    pub error: Option<String>,
}

impl HdrMergeReport {
    fn failure(input_frames: usize, error: impl Into<String>) -> Self {
        Self {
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
            elapsed_ms: 0,
            decode_ms: 0,
            align_ms: 0,
            fusion_ms: 0,
            encode_ms: 0,
            error: Some(error.into()),
        }
    }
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

#[derive(Clone, Copy)]
enum FastRawData<'a> {
    U16(&'a [u16]),
    F32(&'a [f32]),
}

/// Zero-vtable concrete view over either a full frame or a horizontal disk-streamed slab window.
#[derive(Clone, Copy)]
struct FastRawWindow<'a> {
    data: FastRawData<'a>,
    width: usize,
    y_start: usize,
    band_h: usize,
    black: [f32; 4],
    inv_span: [f32; 4],
}

impl<'a> FastRawWindow<'a> {
    #[inline(always)]
    fn from_slices(
        data: FastRawData<'a>,
        width: usize,
        y_start: usize,
        band_h: usize,
        black: [f32; 4],
        white: [f32; 4],
    ) -> Self {
        let inv_span = [
            1.0 / (white[0] - black[0]).max(1.0),
            1.0 / (white[1] - black[1]).max(1.0),
            1.0 / (white[2] - black[2]).max(1.0),
            1.0 / (white[3] - black[3]).max(1.0),
        ];
        Self {
            data,
            width,
            y_start,
            band_h,
            black,
            inv_span,
        }
    }

    #[inline(always)]
    fn sample_norm(&self, y: usize, x: usize, sub_idx: usize) -> f32 {
        let ly = y.saturating_sub(self.y_start).min(self.band_h.saturating_sub(1));
        let idx = ly * self.width + x;
        let raw = match self.data {
            FastRawData::U16(s) => s[idx] as f32,
            FastRawData::F32(s) => s[idx],
        };
        (raw - self.black[sub_idx]) * self.inv_span[sub_idx]
    }
}

trait RawFramePixels: Sync {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn len(&self) -> usize;
    fn sample_f32(&self, idx: usize) -> f32;
    fn black(&self) -> [f32; 4];
    fn white(&self) -> [f32; 4];
    fn exposure_product(&self) -> f32;
    fn as_fast_window(&self) -> FastRawWindow<'_>;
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
    #[inline(always)]
    fn as_fast_window(&self) -> FastRawWindow<'_> {
        FastRawWindow::from_slices(
            FastRawData::F32(&self.data),
            self.width,
            0,
            self.height,
            self.black,
            self.white,
        )
    }
}

pub(crate) enum CompactRawData {
    U16(Vec<u16>),
    F32(Vec<f32>),
}

pub(crate) struct CompactRawFrame {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) data: CompactRawData,
    pub(crate) black: [f32; 4],
    pub(crate) white: [f32; 4],
    pub(crate) exposure_product: f32,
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
    #[inline(always)]
    fn as_fast_window(&self) -> FastRawWindow<'_> {
        let slice = match &self.data {
            CompactRawData::U16(v) => FastRawData::U16(v),
            CompactRawData::F32(v) => FastRawData::F32(v),
        };
        FastRawWindow::from_slices(slice, self.width, 0, self.height, self.black, self.white)
    }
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
        CompactRawData::U16(v) => suppress_u16_hot_pixels_band(v, w, h, frame.black, frame.white),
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
    #[inline(always)]
    fn as_fast_window(&self) -> FastRawWindow<'_> {
        FastRawWindow::from_slices(
            FastRawData::F32(self.data),
            self.width,
            0,
            self.height,
            self.black,
            self.white,
        )
    }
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

struct RefAlignPyramid {
    hw: usize,
    hh: usize,
    w1: usize,
    h1: usize,
    w2: usize,
    h2: usize,
    ref_l0: Vec<f32>,
    ref_l0_smooth: Vec<f32>,
    ref_l1_raw: Vec<f32>,
    ref_l2_raw: Vec<f32>,
    ref_l1_smooth: Vec<f32>,
    ref_l2_smooth: Vec<f32>,
    ref_s0: Vec<u8>,
    ref_s1: Vec<u8>,
    ref_s2: Vec<u8>,
}

impl RefAlignPyramid {
    fn build(ref_l0: Vec<f32>, ref_s0: Vec<u8>, hw: usize, hh: usize) -> Self {
        let ref_l0_smooth = smooth_3x3_box(&ref_l0, hw, hh);
        let (w1, h1, ref_l1_raw) = downsample_2x_box(&ref_l0, hw, hh);
        let (_, _, ref_l1_smooth) = downsample_2x_box(&ref_l0_smooth, hw, hh);
        let (_, _, ref_s1) = downsample_2x_mask(&ref_s0, hw, hh);
        let (w2, h2, ref_l2_raw) = downsample_2x_box(&ref_l1_raw, w1, h1);
        let (_, _, ref_l2_smooth) = downsample_2x_box(&ref_l1_smooth, w1, h1);
        let (_, _, ref_s2) = downsample_2x_mask(&ref_s1, w1, h1);
        Self {
            hw,
            hh,
            w1,
            h1,
            w2,
            h2,
            ref_l0,
            ref_l0_smooth,
            ref_l1_raw,
            ref_l2_raw,
            ref_l1_smooth,
            ref_l2_smooth,
            ref_s0,
            ref_s1,
            ref_s2,
        }
    }
}

fn align_half_luma_pyramid(
    ref_pyr: &RefAlignPyramid,
    alt_l0: &[f32],
    alt_s0: &[u8],
    gain_to_ref: f32,
    sigma_read_sq: f32,
    shot_slope: f32,
) -> TileAlignment {
    let hw = ref_pyr.hw;
    let hh = ref_pyr.hh;
    let ref_l0 = ref_pyr.ref_l0.as_slice();
    let ref_s0 = ref_pyr.ref_s0.as_slice();
    let ref_noise_std = sigma_read_sq.sqrt();
    let role = FrameRole::from_gain_to_ref(gain_to_ref);
    // Resolution-adaptive tile size:
    // - Base0Ev / ShadowPlusEv: 32 half-res (64x64 sensor px, Google HDR+ standard) for >= 12MP
    //   cuts tile count 4x while 8x8 WOLA Wiener frequency weights reject sub-tile local motion.
    // - HighlightMinusEv (-EV): retain finer 16 half-res (32x32 sensor px) on <= 20MP sensors
    //   (only 1-2 frames, <15ms) so narrow lamps/window edges align tightly without dropping
    //   mid-underexposure tiles; use 32 on >20MP (e.g. 50MP) sensors.
    let tile_size = if role == FrameRole::HighlightMinusEv {
        if hw.min(hh) >= 2500 { 32_usize } else { 16_usize }
    } else if hw.min(hh) >= 768 {
        32_usize
    } else {
        16_usize
    };
    let tiles_x = (hw / tile_size).max(1);
    let tiles_y = (hh / tile_size).max(1);

    // Pre-smooth Level 0 luma with a 3x3 box filter for large exposure gaps OR noisy night/high-ISO
    // frames so random sensor noise is never mistaken for motion and never causes false frame drops.
    let use_smooth = gain_to_ref >= 2.0 || gain_to_ref <= 0.5 || ref_noise_std >= 0.010;
    let alt_s_buf;
    let (r0, a0, ref_l1, ref_l2): (&[f32], &[f32], &[f32], &[f32]) = if use_smooth {
        alt_s_buf = smooth_3x3_box(alt_l0, hw, hh);
        (
            &ref_pyr.ref_l0_smooth,
            &alt_s_buf,
            &ref_pyr.ref_l1_smooth,
            &ref_pyr.ref_l2_smooth,
        )
    } else {
        (
            &ref_pyr.ref_l0,
            alt_l0,
            &ref_pyr.ref_l1_raw,
            &ref_pyr.ref_l2_raw,
        )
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

    let w1 = ref_pyr.w1;
    let h1 = ref_pyr.h1;
    let w2 = ref_pyr.w2;
    let h2 = ref_pyr.h2;
    let ref_s1 = ref_pyr.ref_s1.as_slice();
    let ref_s2 = ref_pyr.ref_s2.as_slice();
    let (_, _, alt_l1) = downsample_2x_box(a0, hw, hh);
    let (_, _, alt_s1) = downsample_2x_mask(alt_s0, hw, hh);
    let (_, _, alt_l2) = downsample_2x_box(&alt_l1, w1, h1);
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

        let eval_shift = |dy: isize, dx: isize, px_step: usize| -> (f32, usize) {
            let mut sum = 0.0_f32;
            let mut cnt = 0_usize;
            if is_minus_ev {
                let mut y = y0;
                while y < y1 {
                    let ay = y as isize + dy;
                    if ay >= 0 && ay < hh as isize {
                        let r_row = y * hw;
                        let a_row = (ay as usize) * hw;
                        let mut x = x0;
                        while x < x1 {
                            let ax = x as isize + dx;
                            if ax >= 0 && ax < hw as isize {
                                let alt_v = (a0[a_row + ax as usize] * luma_gain_corr).min(1.0);
                                sum += (r0[r_row + x] - alt_v).abs();
                                cnt += 1;
                            }
                            x += px_step;
                        }
                    }
                    y += px_step;
                }
            } else {
                let mut y = y0;
                while y < y1 {
                    let ay = y as isize + dy;
                    if ay >= 0 && ay < hh as isize {
                        let r_row = y * hw;
                        let a_row = (ay as usize) * hw;
                        let mut x = x0;
                        while x < x1 {
                            let ax = x as isize + dx;
                            if ax >= 0 && ax < hw as isize {
                                let axu = ax as usize;
                                if ref_s0[r_row + x] == 0 && alt_s0[a_row + axu] == 0 {
                                    let alt_v = a0[a_row + axu] * luma_gain_corr;
                                    sum += (r0[r_row + x] - alt_v).abs();
                                    cnt += 1;
                                }
                            }
                            x += px_step;
                        }
                    }
                    y += px_step;
                }
            }
            (sum, cnt)
        };

        if radius >= 3 {
            // Coarse-to-fine 2-stage search (~6x-8x faster than brute-force 9x9 full-pixel L1):
            // Stage 1: stride-2 shifts with stride-2 pixels.
            let coarse_offsets: &[isize] = if radius >= 4 {
                &[-4, -2, 0, 2, 4]
            } else {
                &[-2, 0, 2]
            };
            let min_cnt_coarse = (min_cnt / 4).max(4);
            let mut coarse_best_ddy = 0_isize;
            let mut coarse_best_ddx = 0_isize;
            let mut coarse_best_cost = f32::MAX;
            for &ddy in coarse_offsets {
                for &ddx in coarse_offsets {
                    let (sum, cnt) = eval_shift(prior_dy + ddy, prior_dx + ddx, 2);
                    if cnt >= min_cnt_coarse {
                        let err = sum / cnt as f32;
                        let cost = err + 0.00005 * ((ddy.abs() + ddx.abs()) as f32);
                        if cost < coarse_best_cost {
                            coarse_best_cost = cost;
                            coarse_best_ddy = ddy;
                            coarse_best_ddx = ddx;
                        }
                    }
                }
            }

            // Stage 2: exact full-pixel 3x3 refinement around the coarse winner.
            {
                let mut record_fine = |ddy: isize, ddx: isize| {
                    if ddy < -radius || ddy > radius || ddx < -radius || ddx > radius {
                        return;
                    }
                    let gy = (ddy + radius) as usize;
                    let gx = (ddx + radius) as usize;
                    if grid_w <= 9 && err_grid[gy * grid_w + gx] < 1e9 {
                        return;
                    }
                    let dy = prior_dy + ddy;
                    let dx = prior_dx + ddx;
                    let (sum, cnt) = eval_shift(dy, dx, 1);
                    if cnt >= min_cnt {
                        let err = sum / cnt as f32;
                        if grid_w <= 9 {
                            err_grid[gy * grid_w + gx] = err;
                        }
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
                };
                for oy in -1_isize..=1 {
                    for ox in -1_isize..=1 {
                        record_fine(coarse_best_ddy + oy, coarse_best_ddx + ox);
                    }
                }
            }
            // Ensure immediate 4-neighbors of the winner are populated for parabolic sub-pixel fit
            if best_cnt >= min_cnt {
                let win_ddy = best_dy - prior_dy;
                let win_ddx = best_dx - prior_dx;
                for (ddy, ddx) in [
                    (win_ddy - 1, win_ddx),
                    (win_ddy + 1, win_ddx),
                    (win_ddy, win_ddx - 1),
                    (win_ddy, win_ddx + 1),
                ] {
                    if ddy < -radius || ddy > radius || ddx < -radius || ddx > radius {
                        continue;
                    }
                    let gy = (ddy + radius) as usize;
                    let gx = (ddx + radius) as usize;
                    if grid_w <= 9 && err_grid[gy * grid_w + gx] < 1e9 {
                        continue;
                    }
                    let dy = prior_dy + ddy;
                    let dx = prior_dx + ddx;
                    let (sum, cnt) = eval_shift(dy, dx, 1);
                    if cnt >= min_cnt {
                        let err = sum / cnt as f32;
                        if grid_w <= 9 {
                            err_grid[gy * grid_w + gx] = err;
                        }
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
        } else {
            for ddy in -radius..=radius {
                let gy = (ddy + radius) as usize;
                for ddx in -radius..=radius {
                    let gx = (ddx + radius) as usize;
                    let dy = prior_dy + ddy;
                    let dx = prior_dx + ddx;
                    let (sum, cnt) = eval_shift(dy, dx, 1);
                    if cnt >= min_cnt {
                        let err = sum / cnt as f32;
                        if grid_w <= 9 {
                            err_grid[gy * grid_w + gx] = err;
                        }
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
    let mut high_snr_cnt = 0_usize;
    let mut total_midtone_cnt = 0_usize;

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
                        if (0.10..=0.85).contains(&v0) {
                            total_midtone_cnt += 1;
                            if (0.008..=0.85).contains(&vn) {
                                let ratio = v0 / vn;
                                if ratio.is_finite() && ratio > 0.0 {
                                    samples[sub].push(ratio);
                                    if vn >= (0.025_f32).max(16.0 / a_denom) {
                                        high_snr_cnt += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            cx += step;
        }
        cy += step;
    }

    finalize_empirical_channel_gains(&mut samples, high_snr_cnt, total_midtone_cnt, nominal_gain)
}

fn finalize_empirical_channel_gains(
    samples: &mut [Vec<f32>; 4],
    high_snr_cnt: usize,
    total_midtone_cnt: usize,
    nominal_gain: f32,
) -> [f32; 4] {
    let wide_high_snr = nominal_gain > 1.15
        && high_snr_cnt >= 64
        && total_midtone_cnt > 0
        && high_snr_cnt * 4 >= total_midtone_cnt;
    let (lo, hi) = if wide_high_snr {
        ((nominal_gain * 0.12).max(0.85), nominal_gain * 1.60)
    } else {
        (nominal_gain * 0.80, nominal_gain * 1.25)
    };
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

struct ActiveFrameMeta {
    gain_to_ref: f32,
    empirical_gains: [f32; 4],
    align: TileAlignment,
    /// Motion-guarded per-tile fusion weight in `[0.0, 1.0]` for DCT denoising.
    fusion_confs: Vec<f32>,
}

struct ActiveSlabView<'a> {
    view: FastRawWindow<'a>,
    meta: &'a ActiveFrameMeta,
}

#[derive(Default)]
struct WolaStripScratch {
    local_raw_max: Vec<f32>,
    local_sat_cell: Vec<f32>,
    local_sat_smooth: Vec<f32>,
    ref_plane: Vec<f32>,
    acc_val: Vec<f32>,
    acc_w: Vec<f32>,
    strip_denoised: Vec<f32>,
    strip_raw_rec: Vec<f32>,
    strip_ch_snr: Vec<f32>,
    strip_sat0_w: Vec<f32>,
}

#[inline]
fn build_block_starts(len: usize) -> Vec<usize> {
    let mut starts: Vec<usize> = (0..=len.saturating_sub(8)).step_by(4).collect();
    if starts.last().copied() != Some(len - 8) {
        starts.push(len - 8);
    }
    starts
}

fn prepare_tile_fusion_confs(align: &TileAlignment, role: FrameRole) -> Vec<f32> {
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
    fusion_confs
}

#[allow(clippy::too_many_arguments)]
fn run_streaming_wola_slab<R: RawFramePixels>(
    ref_f: &R,
    active_views: &[ActiveSlabView<'_>],
    out_slab: &mut [f32],
    slab_y0: usize,
    slab_y1: usize,
    w: usize,
    h: usize,
    hw: usize,
    hh: usize,
    sigma_read_sq: f32,
    shot_slope: f32,
    effective_headroom: f32,
    win1d: &[f32; 8],
) {
    const STRIP_SENSOR_ROWS: usize = 128; // 64 Bayer sub-channel rows per Rayon task (cuts halo + alloc overhead)
    let ref_black_arr = ref_f.black();
    let ref_white_arr = ref_f.white();
    let ref_inv_arr = [
        1.0 / (ref_white_arr[0] - ref_black_arr[0]).max(1.0),
        1.0 / (ref_white_arr[1] - ref_black_arr[1]).max(1.0),
        1.0 / (ref_white_arr[2] - ref_black_arr[2]).max(1.0),
        1.0 / (ref_white_arr[3] - ref_black_arr[3]).max(1.0),
    ];
    let cell_w = w / 2;
    let cell_h = h / 2;

    // Pre-build sub-channel block-start tables once outside the parallel strip loop.
    let sub_x_starts: [Vec<usize>; 4] = [
        build_block_starts((w + 1) / 2),
        build_block_starts(w / 2),
        build_block_starts((w + 1) / 2),
        build_block_starts(w / 2),
    ];
    let sub_y_starts: [Vec<usize>; 4] = [
        build_block_starts((h + 1) / 2),
        build_block_starts((h + 1) / 2),
        build_block_starts(h / 2),
        build_block_starts(h / 2),
    ];

    out_slab
        .par_chunks_mut(STRIP_SENSOR_ROWS * w)
        .enumerate()
        .for_each_init(WolaStripScratch::default, |scratch, (strip_idx, chunk)| {
            let strip_y0 = slab_y0 + strip_idx * STRIP_SENSOR_ROWS;
            let strip_rows = chunk.len() / w;
            if strip_rows == 0 {
                return;
            }
            let strip_y1 = (strip_y0 + strip_rows).min(slab_y1);

            let has_minus_ev_frame = active_views.iter().any(|af| af.meta.gain_to_ref > 1.05);
            // Compute exact local ref_cell_max & sat0_w_smooth strictly over the cell rows
            // touched by this strip (with +-2 cell halo so 3x3 dilation & smoothing match full-frame bit-for-bit).
            // Fast path: if no -EV frame exists or the strip peak is < 0.74, skip dilation/blur/bilinear sat0_w.
            let mut src_cy0 = 0_usize;
            let mut strip_has_highlights = false;
            if has_minus_ev_frame && cell_w > 0 && cell_h > 0 {
                let need_cy0 = (strip_y0 / 2).saturating_sub(1);
                let need_cy1 = ((strip_y1 - 1) / 2 + 1).min(cell_h - 1);
                src_cy0 = need_cy0.saturating_sub(2);
                let src_cy1 = (need_cy1 + 2).min(cell_h - 1);
                let local_ch = src_cy1 - src_cy0 + 1;
                let cell_cnt = local_ch * cell_w;

                scratch.local_raw_max.clear();
                scratch.local_raw_max.resize(cell_cnt, 0.0);
                let local_raw_max = &mut scratch.local_raw_max;
                let mut strip_peak = 0.0_f32;
                for lcy in 0..local_ch {
                    let cy = src_cy0 + lcy;
                    let y0 = cy * 2;
                    let r0 = y0 * w;
                    let r1 = (y0 + 1) * w;
                    let c_off = lcy * cell_w;
                    for cx in 0..cell_w {
                        let x0 = cx * 2;
                        let v00 = (ref_f.sample_f32(r0 + x0) - ref_black_arr[0]) * ref_inv_arr[0];
                        let v01 = (ref_f.sample_f32(r0 + x0 + 1) - ref_black_arr[1]) * ref_inv_arr[1];
                        let v10 = (ref_f.sample_f32(r1 + x0) - ref_black_arr[2]) * ref_inv_arr[2];
                        let v11 = (ref_f.sample_f32(r1 + x0 + 1) - ref_black_arr[3]) * ref_inv_arr[3];
                        let m = v00.max(v01).max(v10).max(v11);
                        local_raw_max[c_off + cx] = m;
                        if m > strip_peak {
                            strip_peak = m;
                        }
                    }
                }
                strip_has_highlights = strip_peak >= 0.74;
                if strip_has_highlights {
                scratch.local_sat_cell.clear();
                scratch.local_sat_cell.resize(cell_cnt, 1.0);
                let local_sat_cell = &mut scratch.local_sat_cell;
                for lcy in 0..local_ch {
                    let cy = src_cy0 + lcy;
                    let r_c = lcy * cell_w;
                    if cell_w >= 3 && cell_h >= 3 && cy >= 1 && cy + 1 < cell_h && lcy >= 1 && lcy + 1 < local_ch {
                        let r_u = (lcy - 1) * cell_w;
                        let r_d = (lcy + 1) * cell_w;
                        for cx in 0..cell_w {
                            let c_val = local_raw_max[r_c + cx];
                            let eff = if cx >= 1 && cx + 1 < cell_w {
                                let nb_max = local_raw_max[r_u + cx - 1]
                                    .max(local_raw_max[r_u + cx])
                                    .max(local_raw_max[r_u + cx + 1])
                                    .max(local_raw_max[r_c + cx - 1])
                                    .max(local_raw_max[r_c + cx + 1])
                                    .max(local_raw_max[r_d + cx - 1])
                                    .max(local_raw_max[r_d + cx])
                                    .max(local_raw_max[r_d + cx + 1]);
                                let dil_w = smoothstep(0.76, 0.90, nb_max);
                                if dil_w > 1e-4 {
                                    let lifted = c_val + dil_w * (nb_max * 0.93 - c_val).max(0.0);
                                    c_val.max(lifted)
                                } else {
                                    c_val
                                }
                            } else {
                                c_val
                            };
                            local_sat_cell[r_c + cx] = 1.0 - smoothstep(0.76, 0.92, eff);
                        }
                    } else {
                        for cx in 0..cell_w {
                            local_sat_cell[r_c + cx] =
                                1.0 - smoothstep(0.76, 0.92, local_raw_max[r_c + cx]);
                        }
                    }
                }

                scratch.local_sat_smooth.clear();
                scratch.local_sat_smooth.extend_from_slice(local_sat_cell);
                let local_sat_smooth = &mut scratch.local_sat_smooth;
                if cell_w >= 3 && cell_h >= 3 {
                    let eff_lcy0 = need_cy0 - src_cy0;
                    let eff_lcy1 = need_cy1 - src_cy0;
                    for lcy in eff_lcy0..=eff_lcy1 {
                        let cy = src_cy0 + lcy;
                        if cy == 0 || cy + 1 >= cell_h || lcy == 0 || lcy + 1 >= local_ch {
                            continue;
                        }
                        let r_u = (lcy - 1) * cell_w;
                        let r_c = lcy * cell_w;
                        let r_d = (lcy + 1) * cell_w;
                        for cx in 1..(cell_w - 1) {
                            let idx = r_c + cx;
                            if local_raw_max[idx] >= 0.92 {
                                local_sat_smooth[idx] = 0.0;
                                continue;
                            }
                            let g = (local_sat_cell[r_u + cx - 1]
                                + 2.0 * local_sat_cell[r_u + cx]
                                + local_sat_cell[r_u + cx + 1]
                                + 2.0 * local_sat_cell[r_c + cx - 1]
                                + 4.0 * local_sat_cell[idx]
                                + 2.0 * local_sat_cell[r_c + cx + 1]
                                + local_sat_cell[r_d + cx - 1]
                                + 2.0 * local_sat_cell[r_d + cx]
                                + local_sat_cell[r_d + cx + 1])
                                * (1.0 / 16.0);
                            local_sat_smooth[idx] = g.min(local_sat_cell[idx] + 0.15).clamp(0.0, 1.0);
                        }
                    }
                }
                } // end if strip_has_highlights
            }
            if strip_has_highlights {
                let strip_len = strip_rows * w;
                scratch.strip_denoised.clear();
                scratch.strip_denoised.resize(strip_len, 0.0);
                scratch.strip_raw_rec.clear();
                scratch.strip_raw_rec.resize(strip_len, -1.0);
                scratch.strip_ch_snr.clear();
                scratch.strip_ch_snr.resize(strip_len, 1.0);
                scratch.strip_sat0_w.clear();
                scratch.strip_sat0_w.resize(strip_len, 1.0);
            }
            let local_raw_max = &scratch.local_raw_max;
            let local_sat_smooth = &scratch.local_sat_smooth;

            let mut ref_blk = [0.0_f32; 64];
            let mut alt_blk = [0.0_f32; 64];
            let mut tmp_blk = [0.0_f32; 64];
            let mut ref_dct = [0.0_f32; 64];
            let mut alt_dct = [0.0_f32; 64];
            let mut sum_dct = [0.0_f32; 64];
            let mut wgt_dct = [0.0_f32; 64];
            let mut out_blk = [0.0_f32; 64];

            for sub_idx in 0..4_usize {
                let oy = sub_idx / 2;
                let ox = sub_idx % 2;
                let sw = (w.saturating_sub(ox) + 1) / 2;
                let sh = (h.saturating_sub(oy) + 1) / 2;
                let py_start = strip_y0 / 2;
                let py_end = ((strip_y1 + 1).saturating_sub(oy) / 2).min(sh);
                if py_start >= py_end {
                    continue;
                }
                let ref_inv = ref_inv_arr[sub_idx];
                let ref_black = ref_black_arr[sub_idx];

                if active_views.is_empty() || sw < 8 || sh < 8 {
                    for py in py_start..py_end {
                        let y = py * 2 + oy;
                        let out_off = (y - strip_y0) * w;
                        let src_off = y * w;
                        for px in 0..sw {
                            let x = px * 2 + ox;
                            let v = (ref_f.sample_f32(src_off + x) - ref_black) * ref_inv;
                            chunk[out_off + x] = v.clamp(-0.08, effective_headroom);
                        }
                    }
                    continue;
                }

                let x_starts = &sub_x_starts[sub_idx];
                let all_y = &sub_y_starts[sub_idx];
                let first_idx = all_y.partition_point(|&by| by + 8 <= py_start);
                let mut last_idx = first_idx;
                while last_idx < all_y.len() && all_y[last_idx] < py_end {
                    last_idx += 1;
                }
                let overlap_y = &all_y[first_idx..last_idx];
                let buf_y0 = overlap_y.first().copied().unwrap_or(py_start).min(py_start);
                let buf_y1 = overlap_y
                    .last()
                    .map(|&b| b + 8)
                    .unwrap_or(py_end)
                    .max(py_end)
                    .min(sh);
                let buf_h = buf_y1 - buf_y0;
                let plane_len = sw * buf_h;

                scratch.ref_plane.clear();
                scratch.ref_plane.resize(plane_len, 0.0);
                let ref_plane = &mut scratch.ref_plane;
                for lpy in 0..buf_h {
                    let y = (buf_y0 + lpy) * 2 + oy;
                    let src_off = y * w;
                    let p_off = lpy * sw;
                    for px in 0..sw {
                        let x = px * 2 + ox;
                        ref_plane[p_off + px] = (ref_f.sample_f32(src_off + x) - ref_black) * ref_inv;
                    }
                }
                scratch.acc_val.clear();
                scratch.acc_val.resize(plane_len, 0.0);
                scratch.acc_w.clear();
                scratch.acc_w.resize(plane_len, 0.0);
                let acc_val = &mut scratch.acc_val;
                let acc_w = &mut scratch.acc_w;

                for &by in overlap_y {
                    let center_hy = (by + 4).min(hh.saturating_sub(1));
                    for &bx in x_starts {
                        let center_hx = (bx + 4).min(hw.saturating_sub(1));

                        let mut ref_mean = 0.0_f32;
                        let mut ref_unsat_cnt = 0_usize;
                        for dy in 0..8 {
                            let p_off = (by - buf_y0 + dy) * sw + bx;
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

                        dct8x8_forward_fast(&ref_blk, &mut ref_dct);
                        sum_dct.copy_from_slice(&ref_dct);
                        wgt_dct.fill(1.0);

                        let ref_var = (sigma_read_sq + shot_slope * mean_v0.max(0.002)).max(1e-7);

                        for af in active_views {
                            let m = af.meta;
                            if m.gain_to_ref > 1.25 {
                                continue;
                            }
                            let ty = (center_hy / m.align.tile_size).min(m.align.tiles_y - 1);
                            let tx = (center_hx / m.align.tile_size).min(m.align.tiles_x - 1);
                            let tid = ty * m.align.tiles_x + tx;
                            let conf = m.fusion_confs[tid];
                            if conf <= 1e-3 {
                                continue;
                            }
                            let (dy_h, dx_h) = m.align.shifts[tid];
                            let (dy_f, dx_f) = m.align.shifts_f[tid];
                            let use_subpx = (m.gain_to_ref - 1.0).abs() <= 0.35
                                && ((dy_f - dy_f.round()).abs() > 0.08
                                    || (dx_f - dx_f.round()).abs() > 0.08);
                            let view = af.view;
                            let emp_g = m.empirical_gains[sub_idx];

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
                                        let s00 = view.sample_norm(ry0, rx0, sub_idx);
                                        let s01 = view.sample_norm(ry0, rx1, sub_idx);
                                        let s10 = view.sample_norm(ry1, rx0, sub_idx);
                                        let s11 = view.sample_norm(ry1, rx1, sub_idx);
                                        if s00.max(s01).max(s10).max(s11) >= 0.92 {
                                            alt_blk[idx] = ref_blk[idx];
                                        } else {
                                            let fy_s = spy_f - spy0 as f32;
                                            let fx_s = spx_f - spx0 as f32;
                                            let vn = (1.0 - fy_s) * ((1.0 - fx_s) * s00 + fx_s * s01)
                                                + fy_s * ((1.0 - fx_s) * s10 + fx_s * s11);
                                            alt_blk[idx] = vn * emp_g;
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
                                        let vn = view.sample_norm(sy as usize, sx as usize, sub_idx);
                                        if vn >= 0.92 {
                                            alt_blk[idx] = ref_blk[idx];
                                        } else {
                                            alt_blk[idx] = vn * emp_g;
                                            valid_px += 1;
                                        }
                                    }
                                }
                            }
                            if valid_px < 24 {
                                continue;
                            }
                            let valid_frac = valid_px as f32 / 64.0;

                            dct8x8_forward_fast(&alt_blk, &mut alt_dct);

                            let g = m.empirical_gains[sub_idx];
                            let alt_var_scaled = (sigma_read_sq * g * g
                                + shot_slope * g * mean_v0.max(0.002))
                            .max(1e-7);
                            let diff_var = ref_var + alt_var_scaled;

                            let shadow_blend = 1.0 - smoothstep(0.04, 0.14, mean_v0);
                            let plus_ev_cap = 2.0 + 3.0 * shadow_blend;
                            let w_snr = if g < 0.95 {
                                (1.0 / g.max(0.06)).powf(0.5 + 0.35 * shadow_blend).min(plus_ev_cap)
                            } else {
                                (1.0 / g).clamp(0.12, 1.0)
                            };
                            let base_w = conf * valid_frac * w_snr;

                            const C_FREQ: [f32; 64] = [
                                4.5, 3.0, 3.0, 2.2, 2.2, 2.2, 2.2, 2.2,
                                3.0, 3.0, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                                3.0, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                                2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                                2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                                2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                                2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                                2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                            ];
                            for k in 0..64 {
                                let d = alt_dct[k] - ref_dct[k];
                                let c_var = C_FREQ[k] * diff_var;
                                let wk = base_w * (c_var / (d * d + c_var));
                                sum_dct[k] += wk * alt_dct[k];
                                wgt_dct[k] += wk;
                            }
                        }

                        for k in 0..64 {
                            tmp_blk[k] = sum_dct[k] / wgt_dct[k].max(1e-6);
                        }
                        dct8x8_inverse_fast(&tmp_blk, &mut out_blk);

                        for dy in 0..8 {
                            let wy = win1d[dy];
                            let p_off = (by - buf_y0 + dy) * sw + bx;
                            for dx in 0..8 {
                                let ww = wy * win1d[dx];
                                acc_val[p_off + dx] += ww * out_blk[dy * 8 + dx];
                                acc_w[p_off + dx] += ww;
                            }
                        }
                    }
                }

                // Finalize rows [py_start..py_end) directly into output strip chunk
                for py in py_start..py_end {
                    let y = py * 2 + oy;
                    let hy = (y / 2).min(hh.saturating_sub(1));
                    let p_off = (py - buf_y0) * sw;
                    let out_off = (y - strip_y0) * w;
                    for px in 0..sw {
                        let x = px * 2 + ox;
                        let idx = p_off + px;
                        let v0 = ref_plane[idx];
                        let denoised = if acc_w[idx] > 1e-6 {
                            acc_val[idx] / acc_w[idx]
                        } else {
                            v0
                        };
                        if !strip_has_highlights {
                            chunk[out_off + x] = denoised.clamp(-0.02, effective_headroom);
                            continue;
                        }
                        let cell_v0_raw = if cell_w > 0 && cell_h > 0 {
                            let lcy = py.min(cell_h - 1) - src_cy0;
                            local_raw_max[lcy * cell_w + px.min(cell_w - 1)]
                        } else {
                            v0
                        };
                        let sat0_w = if cell_w > 1 && cell_h > 1 {
                            let fcy = ((y as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (cell_h - 1) as f32);
                            let fcx = ((x as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (cell_w - 1) as f32);
                            let cy0 = fcy.floor() as usize;
                            let cx0 = fcx.floor() as usize;
                            let cy1 = (cy0 + 1).min(cell_h - 1);
                            let cx1 = (cx0 + 1).min(cell_w - 1);
                            let ty = fcy - cy0 as f32;
                            let tx = fcx - cx0 as f32;
                            let lcy0 = cy0 - src_cy0;
                            let lcy1 = cy1 - src_cy0;
                            let w00 = local_sat_smooth[lcy0 * cell_w + cx0];
                            let w01 = local_sat_smooth[lcy0 * cell_w + cx1];
                            let w10 = local_sat_smooth[lcy1 * cell_w + cx0];
                            let w11 = local_sat_smooth[lcy1 * cell_w + cx1];
                            let w_bi = (1.0 - ty) * ((1.0 - tx) * w00 + tx * w01)
                                + ty * ((1.0 - tx) * w10 + tx * w11);
                            w_bi.min(1.0 - smoothstep(0.90, 0.96, cell_v0_raw))
                        } else if cell_w > 0 && cell_h > 0 {
                            let lcy = py.min(cell_h - 1) - src_cy0;
                            local_sat_smooth[lcy * cell_w + px.min(cell_w - 1)]
                        } else {
                            1.0 - smoothstep(0.76, 0.92, v0)
                        };
                        scratch.strip_denoised[out_off + x] = denoised;
                        scratch.strip_sat0_w[out_off + x] = sat0_w;
                        if sat0_w >= 0.999 {
                            chunk[out_off + x] = denoised.clamp(-0.02, effective_headroom);
                            continue;
                        }

                        let hx = (x / 2).min(hw.saturating_sub(1));
                        let mut rec_w_sum = 0.0_f64;
                        let mut rec_v_sum = 0.0_f64;
                        let mut rec_snr_sum = 0.0_f64;
                        let mut sat_floor = 0.0_f32;
                        for af in active_views {
                            let m = af.meta;
                            if m.gain_to_ref <= 1.05 {
                                continue;
                            }
                            let tsf = m.align.tile_size as f32;
                            let gy = ((hy as f32 + 0.5) / tsf - 0.5)
                                .clamp(0.0, (m.align.tiles_y - 1) as f32);
                            let gx = ((hx as f32 + 0.5) / tsf - 0.5)
                                .clamp(0.0, (m.align.tiles_x - 1) as f32);
                            let ty0 = gy.floor() as usize;
                            let tx0 = gx.floor() as usize;
                            let ty1 = (ty0 + 1).min(m.align.tiles_y - 1);
                            let tx1 = (tx0 + 1).min(m.align.tiles_x - 1);
                            let fy = gy - ty0 as f32;
                            let fx = gx - tx0 as f32;

                            let id00 = ty0 * m.align.tiles_x + tx0;
                            let id01 = ty0 * m.align.tiles_x + tx1;
                            let id10 = ty1 * m.align.tiles_x + tx0;
                            let id11 = ty1 * m.align.tiles_x + tx1;

                            let w00 = (1.0 - fy) * (1.0 - fx);
                            let w01 = (1.0 - fy) * fx;
                            let w10 = fy * (1.0 - fx);
                            let w11 = fy * fx;

                            let raw_conf = w00 * m.align.confidences[id00]
                                + w01 * m.align.confidences[id01]
                                + w10 * m.align.confidences[id10]
                                + w11 * m.align.confidences[id11];
                            let conf = smoothstep(0.25, 0.50, raw_conf);
                            if conf <= 1e-4 {
                                continue;
                            }
                            let dy_f = w00 * m.align.shifts_f[id00].0
                                + w01 * m.align.shifts_f[id01].0
                                + w10 * m.align.shifts_f[id10].0
                                + w11 * m.align.shifts_f[id11].0;
                            let dx_f = w00 * m.align.shifts_f[id00].1
                                + w01 * m.align.shifts_f[id01].1
                                + w10 * m.align.shifts_f[id10].1
                                + w11 * m.align.shifts_f[id11].1;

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
                            let view = af.view;
                            let s00 = view.sample_norm(ry0, rx0, sub_idx);
                            let s01 = view.sample_norm(ry0, rx1, sub_idx);
                            let s10 = view.sample_norm(ry1, rx0, sub_idx);
                            let s11 = view.sample_norm(ry1, rx1, sub_idx);
                            let vn = (1.0 - fy_s) * ((1.0 - fx_s) * s00 + fx_s * s01)
                                + fy_s * ((1.0 - fx_s) * s10 + fx_s * s11);
                            let vn_pos = vn.max(0.0);
                            let emp_g = m.empirical_gains[sub_idx];
                            let vi = vn_pos * emp_g;

                            let mut alt_cell_max_vn = vn;
                            if (spy0 * 2 + 1) < h
                                && (spx0 * 2 + 1) < w
                                && (spy1 * 2 + 1) < h
                                && (spx1 * 2 + 1) < w
                            {
                                let mut c_max = 0.0_f32;
                                for c_sub in 0..4_usize {
                                    let coy = c_sub / 2;
                                    let cox = c_sub % 2;
                                    let cy0 = spy0 * 2 + coy;
                                    let cy1 = spy1 * 2 + coy;
                                    let cx0 = spx0 * 2 + cox;
                                    let cx1 = spx1 * 2 + cox;
                                    let cs00 = view.sample_norm(cy0, cx0, c_sub);
                                    let cs01 = view.sample_norm(cy0, cx1, c_sub);
                                    let cs10 = view.sample_norm(cy1, cx0, c_sub);
                                    let cs11 = view.sample_norm(cy1, cx1, c_sub);
                                    let cv = (1.0 - fy_s) * ((1.0 - fx_s) * cs00 + fx_s * cs01)
                                        + fy_s * ((1.0 - fx_s) * cs10 + fx_s * cs11);
                                    if cv > c_max {
                                        c_max = cv;
                                    }
                                }
                                alt_cell_max_vn = c_max;
                            }

                            let sat_i_w = 1.0 - smoothstep(0.78, 0.94, alt_cell_max_vn);
                            if sat_i_w <= 1e-4 {
                                sat_floor = sat_floor.max(vi);
                                continue;
                            }
                            let cell_vi_est = alt_cell_max_vn * m.gain_to_ref;
                            let consist_ref = cell_v0_raw.max(0.15);
                            let consist_lo = smoothstep(consist_ref * 0.45, consist_ref * 0.68, cell_vi_est);
                            let clipped_relax = smoothstep(0.88, 0.94, cell_v0_raw);
                            let upper_allowed = cell_v0_raw * 1.45 + 0.12;
                            let consist_hi = (1.0 - smoothstep(upper_allowed, upper_allowed * 1.60, cell_vi_est))
                                .max(clipped_relax);
                            let consist_w = consist_lo * consist_hi;
                            if consist_w > 1e-4 {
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
                                // Bit-depth-adaptive black-floor SNR gate for this specific subchannel:
                                // Prevents read-noise / dynamic black-level drift in extreme -EV frames
                                // from collapsing an unclipped R (cool) or B (warm) channel into cyan/yellow blotches.
                                let inv_span = view.inv_span[sub_idx];
                                let alt_floor_lo = (4.0 * inv_span).max(0.004);
                                let alt_floor_hi = (14.0 * inv_span).max(0.015);
                                let ch_snr_w = smoothstep(alt_floor_lo, alt_floor_hi, vn_pos);
                                // Inverse-variance frame weighting (1 / gain^2): unsaturated mid-EV
                                // frames (e.g. -5EV) dominate highlight shoulders over extreme -10EV
                                // frames, handing off to -10EV only as mid-EV approaches saturation.
                                let g_f64 = (m.gain_to_ref as f64).max(1.0);
                                let w_i = (conf * sat_i_w * consist_w) as f64 / (g_f64 * g_f64);
                                rec_w_sum += w_i;
                                rec_v_sum += w_i * ((vi * lift_scale) as f64);
                                rec_snr_sum += w_i * (ch_snr_w as f64);
                            }
                        }
                        if rec_w_sum > 1e-12 {
                            let rec_v = ((rec_v_sum / rec_w_sum) as f32).max(sat_floor);
                            let avg_ch_snr = ((rec_snr_sum / rec_w_sum) as f32).clamp(0.0, 1.0);
                            scratch.strip_raw_rec[out_off + x] = rec_v;
                            scratch.strip_ch_snr[out_off + x] = avg_ch_snr;
                            chunk[out_off + x] = (sat0_w * denoised + (1.0 - sat0_w) * rec_v)
                                .clamp(-0.02, effective_headroom);
                        } else if sat_floor > denoised {
                            scratch.strip_raw_rec[out_off + x] = sat_floor;
                            scratch.strip_ch_snr[out_off + x] = 1.0;
                            chunk[out_off + x] = (sat0_w * denoised + (1.0 - sat0_w) * sat_floor)
                                .clamp(-0.02, effective_headroom);
                        } else {
                            chunk[out_off + x] = denoised.clamp(-0.02, effective_headroom);
                        }
                    }
                }
            }

            // 2x2 Bayer cell-coherent chromaticity guard:
            // Anchor all 4 subchannels together using clean unclipped channel(s)' measured ratio
            // so -EV exposure overshoots never tear R/B back to 0-EV while leaving G/R inflated
            // (which created neon green outer rings and bright yellow inner cores on white walls).
            if strip_has_highlights && w >= 2 && strip_rows >= 2 {
                let mut ly = 0_usize;
                while ly + 1 < strip_rows {
                    let row0 = ly * w;
                    let row1 = (ly + 1) * w;
                    let mut x = 0_usize;
                    while x + 1 < w {
                        let idxs = [row0 + x, row0 + x + 1, row1 + x, row1 + x + 1];
                        let mut any_rec = false;
                        let mut min_sat0_w = 1.0_f32;
                        for &id in &idxs {
                            if scratch.strip_raw_rec[id] >= 0.0 {
                                any_rec = true;
                            }
                            if scratch.strip_sat0_w[id] < min_sat0_w {
                                min_sat0_w = scratch.strip_sat0_w[id];
                            }
                        }
                        if any_rec && min_sat0_w < 0.999 {
                            let mut err_w_sum = 0.0_f32;
                            let mut err_ratio_sum = 0.0_f32;
                            for &id in &idxs {
                                let d = scratch.strip_denoised[id];
                                let r = scratch.strip_raw_rec[id];
                                let snr = scratch.strip_ch_snr[id];
                                if r > 0.02 && d > 0.04 && d < 0.82 && snr >= 0.35 {
                                    let unclip_w = 1.0 - smoothstep(0.68, 0.82, d);
                                    let luma_w = smoothstep(0.04, 0.12, d);
                                    let wc = unclip_w * luma_w * snr;
                                    if wc > 1e-4 {
                                        err_w_sum += wc;
                                        err_ratio_sum += wc * (r / d);
                                    }
                                }
                            }
                            let cell_scale = if err_w_sum > 1e-4 {
                                let gain_err = err_ratio_sum / err_w_sum;
                                let ref_conf = (err_w_sum / 0.35).clamp(0.0, 1.0);
                                if gain_err > 1.12 {
                                    let target_s = (1.0 / gain_err).clamp(0.18, 1.0);
                                    let blend = smoothstep(1.12, 1.32, gain_err) * ref_conf;
                                    1.0 - blend * (1.0 - target_s)
                                } else if gain_err < 0.88 && gain_err > 0.30 {
                                    let target_s = (1.0 / gain_err).clamp(1.0, 1.50);
                                    let blend = smoothstep(0.88, 0.72, gain_err) * ref_conf;
                                    1.0 + blend * (target_s - 1.0)
                                } else {
                                    1.0
                                }
                            } else {
                                1.0
                            };

                            for &id in &idxs {
                                let d = scratch.strip_denoised[id];
                                let raw_r = scratch.strip_raw_rec[id];
                                let sw = scratch.strip_sat0_w[id];
                                if raw_r < 0.0 || sw >= 0.999 {
                                    continue;
                                }
                                let adj_r = raw_r * cell_scale;
                                let snr = scratch.strip_ch_snr[id];
                                let ch_unclipped_w = 1.0 - smoothstep(0.76, 0.90, d);
                                let safe_rec_v = if ch_unclipped_w > 1e-4 && d > 0.02 {
                                    let drop_w = 1.0 - smoothstep(d * 0.55, d * 0.85, adj_r);
                                    let keep_0ev_w = (ch_unclipped_w * (1.0 - snr).max(drop_w)).clamp(0.0, 1.0);
                                    adj_r * (1.0 - keep_0ev_w) + d * keep_0ev_w
                                } else {
                                    adj_r
                                };
                                chunk[id] = (sw * d + (1.0 - sw) * safe_rec_v)
                                    .clamp(-0.02, effective_headroom);
                            }
                        }
                        x += 2;
                    }
                    ly += 2;
                }
            }
        });
}

fn finalize_merged_bayer_result(
    mut merged: Vec<f32>,
    w: usize,
    h: usize,
    merged_frames: usize,
    dropped_frames: usize,
    highlight_dropped: usize,
    shadow_dropped: usize,
    base_partial_frames: usize,
    effective_headroom: f32,
    ref_noise_std: f32,
    ref_exposure_product: f32,
    frame_aligned_ratios: Vec<f32>,
    empirical_gain_ratios: Vec<f32>,
) -> MergedBayerResult {
    crate::decode::suppress_bayer_hot_pixels(&mut merged, w, h, 0, 0, w, h, 0.0, 1.0);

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
        exposure_product: ref_exposure_product,
    };
    let (merged_read_var, _) = estimate_bayer_noise_model(&merged_probe_frame);
    let merged_noise_std = merged_read_var.sqrt();

    MergedBayerResult {
        width: w,
        height: h,
        linear_bayer: merged,
        merged_frames,
        dropped_frames,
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

fn merge_bayer_burst_generic<F: RawFramePixels>(
    frames: &[F],
    max_extend_stops: f32,
) -> MergedBayerResult {
    assert!(!frames.is_empty(), "frames must not be empty");
    let ref_f = &frames[0];
    let w = ref_f.width();
    let h = ref_f.height();
    let max_stops = max_extend_stops.clamp(1.0, 10.0);
    let max_headroom = 2.0_f32.powf(max_stops);

    let (sigma_read_sq, shot_slope) = estimate_bayer_noise_model(ref_f);
    let ref_noise_std = sigma_read_sq.sqrt();

    let ref_ev = ref_f.exposure_product().max(1e-9);
    let (hw, hh, ref_l0, ref_s0) = build_bayer_half_luma(ref_f, 1.0);
    let ref_pyr = RefAlignPyramid::build(ref_l0, ref_s0, hw, hh);

    let mut active_indices: Vec<usize> = Vec::new();
    let mut active_metas: Vec<ActiveFrameMeta> = Vec::new();
    let mut dropped = 0_usize;
    let mut highlight_dropped = 0_usize;
    let mut shadow_dropped = 0_usize;
    let mut base_partial_frames = 0_usize;
    let mut effective_headroom = 1.0_f32;
    let mut frame_aligned_ratios: Vec<f32> = Vec::with_capacity(frames.len().saturating_sub(1));
    let mut empirical_gain_ratios: Vec<f32> = Vec::with_capacity(frames.len().saturating_sub(1));

    for (idx_m1, f) in frames.iter().skip(1).enumerate() {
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
            &ref_pyr,
            &alt_l0,
            &alt_s0,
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
            FrameRole::Base0Ev => align.aligned_ratio < 0.15 || align.good_info_tiles < 3,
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

        let fusion_confs = prepare_tile_fusion_confs(&align, role);
        let empirical_gains = calibrate_empirical_channel_gains(ref_f, f, &align, gain_to_ref, hw, hh);
        let avg_emp = (empirical_gains[0] + empirical_gains[1] + empirical_gains[2] + empirical_gains[3]) * 0.25;
        empirical_gain_ratios.push(if gain_to_ref > 1e-6 { avg_emp / gain_to_ref } else { 1.0 });
        let effective_gain_to_ref = if role == FrameRole::HighlightMinusEv {
            if avg_emp < 1.12 { 1.0 } else { avg_emp }
        } else {
            gain_to_ref
        };
        if effective_gain_to_ref > 1.15 {
            let max_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::max);
            effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
        }
        active_indices.push(idx_m1 + 1);
        active_metas.push(ActiveFrameMeta {
            gain_to_ref: effective_gain_to_ref,
            empirical_gains,
            align,
            fusion_confs,
        });
    }

    drop(ref_pyr);
    let merged_frames = 1 + active_metas.len();

    let mut win1d = [0.0_f32; 8];
    for u in 0..8 {
        let s = (std::f32::consts::PI * (u as f32 + 0.5) / 8.0).sin();
        win1d[u] = s * s;
    }

    let active_views: Vec<ActiveSlabView<'_>> = active_indices
        .iter()
        .zip(active_metas.iter())
        .map(|(&fi, meta)| ActiveSlabView {
            view: frames[fi].as_fast_window(),
            meta,
        })
        .collect();

    let mut merged = vec![0.0_f32; w * h];
    run_streaming_wola_slab(
        ref_f,
        &active_views,
        &mut merged,
        0,
        h,
        w,
        h,
        hw,
        hh,
        sigma_read_sq,
        shot_slope,
        effective_headroom,
        &win1d,
    );

    finalize_merged_bayer_result(
        merged,
        w,
        h,
        merged_frames,
        dropped,
        highlight_dropped,
        shadow_dropped,
        base_partial_frames,
        effective_headroom,
        ref_noise_std,
        ref_ev,
        frame_aligned_ratios,
        empirical_gain_ratios,
    )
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

#[inline(always)]
fn dct1d_8_cols_fwd(v: &mut [[f32; 8]; 8]) {
    const INV_SQRT8: f32 = std::f32::consts::FRAC_1_SQRT_2 * 0.5;
    const C1: f32 = 0.9807852804;
    const S1: f32 = 0.1950903220;
    const C2: f32 = 0.9238795325;
    const S2: f32 = 0.3826834324;
    const C3: f32 = 0.8314696123;
    const S3: f32 = 0.5555702330;

    for col in 0..8 {
        let x0 = v[0][col];
        let x1 = v[1][col];
        let x2 = v[2][col];
        let x3 = v[3][col];
        let x4 = v[4][col];
        let x5 = v[5][col];
        let x6 = v[6][col];
        let x7 = v[7][col];

        let e0 = x0 + x7;
        let e1 = x1 + x6;
        let e2 = x2 + x5;
        let e3 = x3 + x4;

        let o0 = x0 - x7;
        let o1 = x1 - x6;
        let o2 = x2 - x5;
        let o3 = x3 - x4;

        let p0 = e0 + e3;
        let p1 = e1 + e2;
        let p2 = e1 - e2;
        let p3 = e0 - e3;

        v[0][col] = (p0 + p1) * INV_SQRT8;
        v[4][col] = (p0 - p1) * INV_SQRT8;
        v[2][col] = (p3 * C2 + p2 * S2) * 0.5;
        v[6][col] = (p3 * S2 - p2 * C2) * 0.5;

        v[1][col] = (o0 * C1 + o1 * C3 + o2 * S3 + o3 * S1) * 0.5;
        v[3][col] = (o0 * C3 - o1 * S1 - o2 * C1 - o3 * S3) * 0.5;
        v[5][col] = (o0 * S3 - o1 * C1 + o2 * S1 + o3 * C3) * 0.5;
        v[7][col] = (o0 * S1 - o1 * S3 + o2 * C3 - o3 * C1) * 0.5;
    }
}

#[inline(always)]
fn dct1d_8_cols_inv(v: &mut [[f32; 8]; 8]) {
    const INV_SQRT8: f32 = std::f32::consts::FRAC_1_SQRT_2 * 0.5;
    const C1: f32 = 0.9807852804;
    const S1: f32 = 0.1950903220;
    const C2: f32 = 0.9238795325;
    const S2: f32 = 0.3826834324;
    const C3: f32 = 0.8314696123;
    const S3: f32 = 0.5555702330;

    for col in 0..8 {
        let y0 = v[0][col];
        let y1 = v[1][col];
        let y2 = v[2][col];
        let y3 = v[3][col];
        let y4 = v[4][col];
        let y5 = v[5][col];
        let y6 = v[6][col];
        let y7 = v[7][col];

        let t0 = (y0 + y4) * INV_SQRT8;
        let t1 = (y0 - y4) * INV_SQRT8;
        let t2 = (y2 * C2 + y6 * S2) * 0.5;
        let t3 = (y2 * S2 - y6 * C2) * 0.5;

        let e0 = t0 + t2;
        let e3 = t0 - t2;
        let e1 = t1 + t3;
        let e2 = t1 - t3;

        let z0 = (y1 * C1 + y3 * C3 + y5 * S3 + y7 * S1) * 0.5;
        let z1 = (y1 * C3 - y3 * S1 - y5 * C1 - y7 * S3) * 0.5;
        let z2 = (y1 * S3 - y3 * C1 + y5 * S1 + y7 * C3) * 0.5;
        let z3 = (y1 * S1 - y3 * S3 + y5 * C3 - y7 * C1) * 0.5;

        v[0][col] = e0 + z0;
        v[7][col] = e0 - z0;
        v[1][col] = e1 + z1;
        v[6][col] = e1 - z1;
        v[2][col] = e2 + z2;
        v[5][col] = e2 - z2;
        v[3][col] = e3 + z3;
        v[4][col] = e3 - z3;
    }
}

#[inline]
fn dct8x8_forward_fast(input: &[f32; 64], out: &mut [f32; 64]) {
    let mut m = [[0.0_f32; 8]; 8];
    // Transpose on load so 8-row transform runs across SIMD-friendly columns,
    // then a second pass transforms columns directly with zero extra transpose.
    for r in 0..8 {
        let off = r * 8;
        m[0][r] = input[off];
        m[1][r] = input[off + 1];
        m[2][r] = input[off + 2];
        m[3][r] = input[off + 3];
        m[4][r] = input[off + 4];
        m[5][r] = input[off + 5];
        m[6][r] = input[off + 6];
        m[7][r] = input[off + 7];
    }
    dct1d_8_cols_fwd(&mut m);
    let mut t = [[0.0_f32; 8]; 8];
    for u in 0..8 {
        for r in 0..8 {
            t[r][u] = m[u][r];
        }
    }
    dct1d_8_cols_fwd(&mut t);
    for v in 0..8 {
        out[v * 8..v * 8 + 8].copy_from_slice(&t[v]);
    }
}

#[inline]
fn dct8x8_inverse_fast(input: &[f32; 64], out: &mut [f32; 64]) {
    let mut m = [[0.0_f32; 8]; 8];
    for r in 0..8 {
        m[r].copy_from_slice(&input[r * 8..r * 8 + 8]);
    }
    dct1d_8_cols_inv(&mut m);
    let mut t = [[0.0_f32; 8]; 8];
    for r in 0..8 {
        for u in 0..8 {
            t[u][r] = m[r][u];
        }
    }
    dct1d_8_cols_inv(&mut t);
    for y in 0..8 {
        let off = y * 8;
        out[off] = t[0][y];
        out[off + 1] = t[1][y];
        out[off + 2] = t[2][y];
        out[off + 3] = t[3][y];
        out[off + 4] = t[4][y];
        out[off + 5] = t[5][y];
        out[off + 6] = t[6][y];
        out[off + 7] = t[7][y];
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

struct CompressedCfaIfdLoc {
    little_endian: bool,
    ifd_offset: usize,
    pointer_loc: usize,
    baseline_exposure_offset: Option<u64>,
}

fn find_compressed_cfa_ifd(buf: &[u8], expected_w: usize, expected_h: usize) -> Option<CompressedCfaIfdLoc> {
    if buf.len() < 16 {
        return None;
    }
    let le = match &buf[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let ifd0 = read_u32_e(buf, 4, le) as usize;
    let mut queue: Vec<(usize, usize)> = vec![(ifd0, 4)];
    let mut visited = 0_usize;
    let mut baseline_exposure_loc: Option<u64> = None;

    while let Some((ifd_off, ptr_loc)) = queue.pop() {
        if visited > 16 || ifd_off + 2 > buf.len() {
            continue;
        }
        visited += 1;
        let n = read_u16_e(buf, ifd_off, le) as usize;
        let mut width = 0_usize;
        let mut height = 0_usize;
        let mut compression = 1_u64;
        let mut photometric = 0_u64;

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
                0x014A => {
                    // SubIFDs: track exact 4-byte pointer slot for each sub-IFD
                    if typ == 4 || typ == 13 {
                        if cnt == 1 {
                            let sub = read_u32_e(buf, e + 8, le) as usize;
                            if sub > 0 && sub < buf.len() {
                                queue.push((sub, e + 8));
                            }
                        } else if cnt > 1 {
                            let arr_off = read_u32_e(buf, e + 8, le) as usize;
                            for k in 0..(cnt as usize).min(16) {
                                let slot = arr_off + k * 4;
                                if slot + 4 <= buf.len() {
                                    let sub = read_u32_e(buf, slot, le) as usize;
                                    if sub > 0 && sub < buf.len() {
                                        queue.push((sub, slot));
                                    }
                                }
                            }
                        }
                    }
                }
                0xC62A if typ == 10 && cnt >= 1 => {
                    let off = read_u32_e(buf, e + 8, le) as u64;
                    if (off as usize) + 8 <= buf.len() && baseline_exposure_loc.is_none() {
                        baseline_exposure_loc = Some(off);
                    }
                }
                _ => {}
            }
        }

        let next_ptr_off = ifd_off + 2 + n * 12;
        if next_ptr_off + 4 <= buf.len() {
            let next_ifd = read_u32_e(buf, next_ptr_off, le) as usize;
            if next_ifd > 0 && next_ifd < buf.len() {
                queue.push((next_ifd, next_ptr_off));
            }
        }

        if width == expected_w && height == expected_h && photometric == 32803 && compression != 1 {
            return Some(CompressedCfaIfdLoc {
                little_endian: le,
                ifd_offset: ifd_off,
                pointer_loc: ptr_loc,
                baseline_exposure_offset: baseline_exposure_loc,
            });
        }
    }
    None
}

fn make_tiff_ifd_entry(tag: u16, typ: u16, cnt: u32, val: u32, le: bool) -> [u8; 12] {
    let mut e = [0_u8; 12];
    let t = if le { tag.to_le_bytes() } else { tag.to_be_bytes() };
    let ty = if le { typ.to_le_bytes() } else { typ.to_be_bytes() };
    let c = if le { cnt.to_le_bytes() } else { cnt.to_be_bytes() };
    e[0..2].copy_from_slice(&t);
    e[2..4].copy_from_slice(&ty);
    e[4..8].copy_from_slice(&c);
    if typ == 3 && cnt == 1 {
        let v = if le { (val as u16).to_le_bytes() } else { (val as u16).to_be_bytes() };
        e[8..10].copy_from_slice(&v);
    } else {
        let v = if le { val.to_le_bytes() } else { val.to_be_bytes() };
        e[8..12].copy_from_slice(&v);
    }
    e
}

/// Rewrites a compressed (e.g. Android 16 / SDK 36 Lossless JPEG Compression=7) CFA RAW IFD
/// into an uncompressed 16-bit single-strip CFA IFD appended to the DNG while preserving 100%
/// of IFD0 / EXIF / GPS / ColorMatrix / CameraCalibration / ForwardMatrix / OpcodeList3 metadata.
fn rewrite_compressed_base_dng_to_uncompressed<F>(
    base_bytes: &mut Vec<u8>,
    expected_w: usize,
    expected_h: usize,
    encode_px: F,
) -> Option<(bool, Option<(u64, u16, u32)>, Option<u64>)>
where
    F: Fn(usize, usize) -> u16,
{
    let loc = find_compressed_cfa_ifd(base_bytes, expected_w, expected_h)?;
    let le = loc.little_endian;
    let ifd_off = loc.ifd_offset;
    if ifd_off + 2 > base_bytes.len() {
        return None;
    }
    let n = read_u16_e(base_bytes, ifd_off, le) as usize;
    let next_ptr_off = ifd_off + 2 + n * 12;
    if next_ptr_off + 4 > base_bytes.len() {
        return None;
    }
    let orig_next_ifd = read_u32_e(base_bytes, next_ptr_off, le);

    // Strip any old PMHDRv1 footer before appending uncompressed pixels and rewritten IFD
    if base_bytes.len() >= 16 && &base_bytes[base_bytes.len() - 16..base_bytes.len() - 8] == PM_HDR_MAGIC {
        base_bytes.truncate(base_bytes.len() - 16);
    }

    // 4-byte align before appending uncompressed 16-bit Bayer strip
    while base_bytes.len() % 4 != 0 {
        base_bytes.push(0);
    }
    let raw_data_off = u32::try_from(base_bytes.len()).ok()?;
    let raw_byte_count = u32::try_from(expected_w.checked_mul(expected_h)?.checked_mul(2)?).ok()?;
    base_bytes.reserve(raw_byte_count as usize + 512);
    for y in 0..expected_h {
        for x in 0..expected_w {
            let px = encode_px(y, x);
            let b = if le { px.to_le_bytes() } else { px.to_be_bytes() };
            base_bytes.extend_from_slice(&b);
        }
    }

    // Copy all non-layout/non-compression tags from original RAW IFD
    let mut entries: Vec<(u16, [u8; 12])> = Vec::with_capacity(n + 6);
    for i in 0..n {
        let e = ifd_off + 2 + i * 12;
        let tag = read_u16_e(base_bytes, e, le);
        match tag {
            0x0102 | 0x0103 | 0x0111 | 0x0116 | 0x0117 | 0x0142 | 0x0143 | 0x0144 | 0x0145 => {
                continue;
            }
            _ => {
                let mut raw_entry = [0_u8; 12];
                raw_entry.copy_from_slice(&base_bytes[e..e + 12]);
                entries.push((tag, raw_entry));
            }
        }
    }

    entries.push((0x0102, make_tiff_ifd_entry(0x0102, 3, 1, 16, le)));
    entries.push((0x0103, make_tiff_ifd_entry(0x0103, 3, 1, 1, le)));
    entries.push((0x0111, make_tiff_ifd_entry(0x0111, 4, 1, raw_data_off, le)));
    entries.push((0x0116, make_tiff_ifd_entry(0x0116, 4, 1, expected_h as u32, le)));
    entries.push((0x0117, make_tiff_ifd_entry(0x0117, 4, 1, raw_byte_count, le)));
    entries.sort_by_key(|(tag, _)| *tag);

    while base_bytes.len() % 4 != 0 {
        base_bytes.push(0);
    }
    let new_ifd_off = u32::try_from(base_bytes.len()).ok()?;
    let new_count = u16::try_from(entries.len()).ok()?;
    base_bytes.extend_from_slice(&if le { new_count.to_le_bytes() } else { new_count.to_be_bytes() });

    let mut white_level_loc: Option<(u64, u16, u32)> = None;
    for (idx, (tag, raw_entry)) in entries.iter().enumerate() {
        let entry_off = new_ifd_off as usize + 2 + idx * 12;
        base_bytes.extend_from_slice(raw_entry);
        if *tag == 0xC61D {
            let typ = read_u16_e(raw_entry, 2, le);
            let cnt = read_u32_e(raw_entry, 4, le);
            let elem_size = if typ == 3 { 2 } else { 4 };
            let total = elem_size * cnt as usize;
            let data_off = if total <= 4 {
                (entry_off + 8) as u64
            } else {
                read_u32_e(raw_entry, 8, le) as u64
            };
            white_level_loc = Some((data_off, typ, cnt));
        }
    }
    base_bytes.extend_from_slice(&if le { orig_next_ifd.to_le_bytes() } else { orig_next_ifd.to_be_bytes() });

    // Atomically redirect the parent pointer (IFD0 header / SubIFDs slot / next_ifd_offset)
    write_u32_e(base_bytes, loc.pointer_loc, new_ifd_off, le);

    Some((le, white_level_loc, loc.baseline_exposure_offset))
}


#[derive(Debug, Clone)]
pub struct PmRawHeader {
    pub width: usize,
    pub height: usize,
    pub cfa_pattern: [u8; 4],
    pub black: [f32; 4],
    pub white: [f32; 4],
    pub exposure_product: f32,
}

pub fn write_pmraw_burst_frame(
    path: &Path,
    width: usize,
    height: usize,
    cfa_pattern: [u8; 4],
    black: [f32; 4],
    white: [f32; 4],
    exposure_product: f32,
    pixels: &[u16],
) -> std::io::Result<()> {
    if pixels.len() != width * height {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "pmraw pixel buffer length mismatch",
        ));
    }
    let mut header = [0u8; PMRAW_HEADER_LEN];
    header[0..4].copy_from_slice(PMRAW_MAGIC);
    header[4..8].copy_from_slice(&1_u32.to_le_bytes());
    header[8..12].copy_from_slice(&(width as u32).to_le_bytes());
    header[12..16].copy_from_slice(&(height as u32).to_le_bytes());
    header[16..20].copy_from_slice(&cfa_pattern);
    for i in 0..4 {
        header[20 + i * 4..24 + i * 4].copy_from_slice(&black[i].to_le_bytes());
        header[36 + i * 4..40 + i * 4].copy_from_slice(&white[i].to_le_bytes());
    }
    header[52..56].copy_from_slice(&exposure_product.to_le_bytes());

    let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(path)?;
    f.write_all(&header)?;
    #[cfg(target_endian = "little")]
    {
        let byte_slice = unsafe {
            std::slice::from_raw_parts(pixels.as_ptr() as *const u8, pixels.len() * 2)
        };
        f.write_all(byte_slice)?;
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut buf = Vec::with_capacity(pixels.len() * 2);
        for &v in pixels {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        f.write_all(&buf)?;
    }
    Ok(())
}

pub fn read_pmraw_header(path: &Path) -> Option<PmRawHeader> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len() as usize;
    if file_len < PMRAW_HEADER_LEN {
        return None;
    }
    let mut hdr = [0u8; PMRAW_HEADER_LEN];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != PMRAW_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if ver != 1 {
        return None;
    }
    let width = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
    let height = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let expected_bytes = width.checked_mul(height)?.checked_mul(2)?;
    if file_len < PMRAW_HEADER_LEN + expected_bytes || width < 4 || height < 4 {
        return None;
    }
    let cfa_pattern = [hdr[16], hdr[17], hdr[18], hdr[19]];
    let mut black = [0.0_f32; 4];
    let mut white = [65535.0_f32; 4];
    for i in 0..4 {
        black[i] = f32::from_le_bytes([
            hdr[20 + i * 4],
            hdr[21 + i * 4],
            hdr[22 + i * 4],
            hdr[23 + i * 4],
        ]);
        white[i] = f32::from_le_bytes([
            hdr[36 + i * 4],
            hdr[37 + i * 4],
            hdr[38 + i * 4],
            hdr[39 + i * 4],
        ]);
    }
    let exposure_product = f32::from_le_bytes([hdr[52], hdr[53], hdr[54], hdr[55]]);
    Some(PmRawHeader {
        width,
        height,
        cfa_pattern,
        black,
        white,
        exposure_product: if exposure_product.is_finite() && exposure_product > 1e-9 {
            exposure_product
        } else {
            1.0
        },
    })
}

/// Fast short-circuiting Bayer hot-pixel suppression on u16 strips/frames.
/// Checks an exact integer lower-bound threshold against the 8 same-CFA neighbors first so
/// >99.95% of pixels skip sorting (and even f32 conversion) completely with bit-identical results.
fn suppress_u16_hot_pixels_band(v: &mut [u16], w: usize, band_h: usize, black: [f32; 4], white: [f32; 4]) -> usize {
    if w < 5 || band_h < 5 {
        return 0;
    }
    let blk_avg = (black[0] + black[1] + black[2] + black[3]) * 0.25;
    let wht_avg = (white[0] + white[1] + white[2] + white[3]) * 0.25;
    let dyn_range = (wht_avg - blk_avg).max(1.0);
    let min_spike_floor = dyn_range * 0.0045;
    let additive_margin = dyn_range * 0.0060;
    let ratio_thresh = 1.65_f32;
    let inv_ratio = 1.0 / ratio_thresh;
    let min_trigger_u16 = (blk_avg + additive_margin).floor().clamp(0.0, 65535.0) as u16;
    let raw_ref: &[u16] = v;
    let patches: Vec<(usize, u16)> = (2..(band_h - 2))
        .into_par_iter()
        .flat_map_iter(|y| {
            let row = y * w;
            let row_u = (y - 2) * w;
            let row_d = (y + 2) * w;
            let mut local = Vec::new();
            for x in 2..(w - 2) {
                let raw_u = raw_ref[row + x];
                if raw_u <= min_trigger_u16 {
                    continue;
                }
                let val = raw_u as f32;
                let v_rel = val - blk_avg;
                if v_rel <= additive_margin {
                    continue;
                }
                let req_f = blk_avg + (v_rel - additive_margin) * inv_ratio + 1e-3;
                let req_u16 = req_f.ceil().clamp(0.0, 65535.0) as u16;
                let n0 = raw_ref[row_u + x - 2];
                let n1 = raw_ref[row_u + x];
                let n2 = raw_ref[row_u + x + 2];
                let n3 = raw_ref[row + x - 2];
                let n4 = raw_ref[row + x + 2];
                let n5 = raw_ref[row_d + x - 2];
                let n6 = raw_ref[row_d + x];
                let n7 = raw_ref[row_d + x + 2];
                let ge_cnt = (n0 >= req_u16) as u32
                    + (n1 >= req_u16) as u32
                    + (n2 >= req_u16) as u32
                    + (n3 >= req_u16) as u32
                    + (n4 >= req_u16) as u32
                    + (n5 >= req_u16) as u32
                    + (n6 >= req_u16) as u32
                    + (n7 >= req_u16) as u32;
                if ge_cnt >= 2 {
                    continue;
                }
                let mut nb = [
                    n0 as f32,
                    n1 as f32,
                    n2 as f32,
                    n3 as f32,
                    n4 as f32,
                    n5 as f32,
                    n6 as f32,
                    n7 as f32,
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

fn read_pmraw_into_compact(path: &Path, hdr: &PmRawHeader) -> std::io::Result<CompactRawFrame> {
    let px_cnt = hdr.width * hdr.height;
    let mut pixels = vec![0u16; px_cnt];
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(PMRAW_HEADER_LEN as u64))?;
    #[cfg(target_endian = "little")]
    {
        let dst_bytes = unsafe {
            std::slice::from_raw_parts_mut(pixels.as_mut_ptr() as *mut u8, px_cnt * 2)
        };
        f.read_exact(dst_bytes)?;
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut tmp = vec![0u8; px_cnt * 2];
        f.read_exact(&mut tmp)?;
        for (i, pair) in tmp.chunks_exact(2).enumerate() {
            pixels[i] = u16::from_le_bytes([pair[0], pair[1]]);
        }
    }
    Ok(CompactRawFrame {
        width: hdr.width,
        height: hdr.height,
        data: CompactRawData::U16(pixels),
        black: hdr.black,
        white: hdr.white,
        exposure_product: hdr.exposure_product,
    })
}

/// Streams a `.pmraw` sidecar from disk in small row chunks (~8 MB) to produce its 2x2 half-res
/// luma & saturation planes for pyramid alignment without allocating the full raw frame on heap.
fn build_pmraw_half_luma_streaming(
    path: &Path,
    hdr: &PmRawHeader,
    gain_to_ref: f32,
) -> std::io::Result<(usize, usize, Vec<f32>, Vec<u8>)> {
    let w = hdr.width;
    let h = hdr.height;
    let hw = w / 2;
    let hh = h / 2;
    let mut luma = vec![0.0_f32; hw * hh];
    let mut sat = vec![0u8; hw * hh];

    let mut f = BufReader::with_capacity(256 * 1024, File::open(path)?);
    let mut chunk_u16: Vec<u16> = Vec::new();
    const CHUNK_CELL_ROWS: usize = 256; // 512 sensor rows (~8.4 MB @ 50MP)

    let d0 = (hdr.white[0] - hdr.black[0]).max(1.0);
    let d1 = (hdr.white[1] - hdr.black[1]).max(1.0);
    let d2 = (hdr.white[2] - hdr.black[2]).max(1.0);
    let d3 = (hdr.white[3] - hdr.black[3]).max(1.0);

    let mut hy0 = 0_usize;
    while hy0 < hh {
        let hy1 = (hy0 + CHUNK_CELL_ROWS).min(hh);
        let y_core0 = hy0 * 2;
        let y_core1 = hy1 * 2;
        let y_read0 = y_core0.saturating_sub(2);
        let y_read1 = (y_core1 + 2).min(h);
        let read_rows = y_read1 - y_read0;
        let px_cnt = read_rows * w;
        chunk_u16.resize(px_cnt, 0);

        let byte_off = (PMRAW_HEADER_LEN + y_read0 * w * 2) as u64;
        f.seek(SeekFrom::Start(byte_off))?;
        #[cfg(target_endian = "little")]
        {
            let dst_bytes = unsafe {
                std::slice::from_raw_parts_mut(chunk_u16.as_mut_ptr() as *mut u8, px_cnt * 2)
            };
            f.read_exact(dst_bytes)?;
        }
        #[cfg(not(target_endian = "little"))]
        {
            let mut tmp = vec![0u8; px_cnt * 2];
            f.read_exact(&mut tmp)?;
            for (i, pair) in tmp.chunks_exact(2).enumerate() {
                chunk_u16[i] = u16::from_le_bytes([pair[0], pair[1]]);
            }
        }

        // Skip full-res hot-pixel pass during half-res alignment luma generation (2x2 box averaging
        // + truncated L1 cost is already immune to isolated single-photosite impulses).

        let local_hy_count = hy1 - hy0;
        let out_off = hy0 * hw;
        luma[out_off..out_off + local_hy_count * hw]
            .par_chunks_mut(hw)
            .zip(sat[out_off..out_off + local_hy_count * hw].par_chunks_mut(hw))
            .enumerate()
            .for_each(|(lhy, (l_row, s_row))| {
                let y0 = (hy0 + lhy) * 2 - y_read0;
                let y1 = y0 + 1;
                let row0 = y0 * w;
                let row1 = y1 * w;
                for hx in 0..hw {
                    let x0 = hx * 2;
                    let n00 = (chunk_u16[row0 + x0] as f32 - hdr.black[0]) / d0;
                    let n01 = (chunk_u16[row0 + x0 + 1] as f32 - hdr.black[1]) / d1;
                    let n10 = (chunk_u16[row1 + x0] as f32 - hdr.black[2]) / d2;
                    let n11 = (chunk_u16[row1 + x0 + 1] as f32 - hdr.black[3]) / d3;
                    let max_n = n00.max(n01).max(n10).max(n11);
                    let avg = 0.25 * (n00 + n01 + n10 + n11);
                    let scaled = (avg.max(0.0) * gain_to_ref).min(1.0);
                    l_row[hx] = scaled.sqrt();
                    s_row[hx] = if max_n >= 0.94 { 1 } else { 0 };
                }
            });

        hy0 = hy1;
    }

    Ok((hw, hh, luma, sat))
}

fn calibrate_empirical_channel_gains_pmraw(
    ref_f: &CompactRawFrame,
    alt_path: &Path,
    alt_hdr: &PmRawHeader,
    align: &TileAlignment,
    nominal_gain: f32,
    hw: usize,
    hh: usize,
) -> [f32; 4] {
    let w = ref_f.width;
    let h = ref_f.height;
    let ref_black = ref_f.black;
    let ref_white = ref_f.white;
    let alt_black = alt_hdr.black;
    let alt_white = alt_hdr.white;
    let cell_w = w / 2;
    let cell_h = h / 2;
    if cell_w == 0 || cell_h == 0 {
        return [nominal_gain; 4];
    }
    let Ok(mut f) = File::open(alt_path) else {
        return [nominal_gain; 4];
    };
    let step = (((cell_w * cell_h) as f32 / 4096.0).sqrt().round() as usize).max(1);
    let mut samples: [Vec<f32>; 4] = [
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
    ];
    let mut high_snr_cnt = 0_usize;
    let mut total_midtone_cnt = 0_usize;
    let mut row_pair_bytes = vec![0u8; w * 4]; // 2 sensor rows of u16

    let mut cy = 0_usize;
    while cy < cell_h {
        let hy = cy.min(hh.saturating_sub(1));
        let ty = (hy / align.tile_size).min(align.tiles_y - 1);
        let y0 = cy * 2;
        // Row shifts within a single row of tiles vary slightly; find distinct target sy0 rows first.
        let mut cx = 0_usize;
        let mut last_sy0: Option<usize> = None;
        while cx < cell_w {
            let hx = cx.min(hw.saturating_sub(1));
            let tx = (hx / align.tile_size).min(align.tiles_x - 1);
            let tid = ty * align.tiles_x + tx;
            if align.is_info_flags[tid] && align.confidences[tid] >= 0.50 {
                let (dy_h, dx_h) = align.shifts[tid];
                let sy0_i = y0 as isize + dy_h * 2;
                let sx0_i = (cx * 2) as isize + dx_h * 2;
                if sy0_i >= 0 && sy0_i + 1 < h as isize && sx0_i >= 0 && sx0_i + 1 < w as isize {
                    let sy0 = sy0_i as usize;
                    if last_sy0 != Some(sy0) {
                        let byte_off = (PMRAW_HEADER_LEN + sy0 * w * 2) as u64;
                        if f.seek(SeekFrom::Start(byte_off)).is_ok()
                            && f.read_exact(&mut row_pair_bytes).is_ok()
                        {
                            last_sy0 = Some(sy0);
                        } else {
                            cx += step;
                            continue;
                        }
                    }
                    let sx0 = sx0_i as usize;
                    let x0 = cx * 2;
                    for sub in 0..4 {
                        let oy = sub / 2;
                        let ox = sub % 2;
                        let r_denom = (ref_white[sub] - ref_black[sub]).max(1.0);
                        let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
                        let v0 = (ref_f.sample_f32((y0 + oy) * w + (x0 + ox)) - ref_black[sub]) / r_denom;
                        let px_off = (oy * w + sx0 + ox) * 2;
                        let alt_u = u16::from_le_bytes([row_pair_bytes[px_off], row_pair_bytes[px_off + 1]]);
                        let vn = (alt_u as f32 - alt_black[sub]) / a_denom;
                        if (0.10..=0.85).contains(&v0) {
                            total_midtone_cnt += 1;
                            if (0.008..=0.85).contains(&vn) {
                                let ratio = v0 / vn;
                                if ratio.is_finite() && ratio > 0.0 {
                                    samples[sub].push(ratio);
                                    if vn >= (0.025_f32).max(16.0 / a_denom) {
                                        high_snr_cnt += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            cx += step;
        }
        cy += step;
    }

    finalize_empirical_channel_gains(&mut samples, high_snr_cnt, total_midtone_cnt, nominal_gain)
}

struct SlabPixelWindow {
    width: usize,
    y_start: usize,
    band_h: usize,
    black: [f32; 4],
    white: [f32; 4],
    data: Vec<u16>,
}

impl SlabPixelWindow {
    #[inline(always)]
    fn as_fast_window(&self) -> FastRawWindow<'_> {
        FastRawWindow::from_slices(
            FastRawData::U16(&self.data),
            self.width,
            self.y_start,
            self.band_h,
            self.black,
            self.white,
        )
    }
}

fn load_pmraw_slab_window_into(
    file: &mut File,
    hdr: &PmRawHeader,
    meta: &ActiveFrameMeta,
    slab_y0: usize,
    slab_y1: usize,
    win: &mut SlabPixelWindow,
) -> std::io::Result<()> {
    let w = hdr.width;
    let h = hdr.height;
    let hy_min = (slab_y0 / 2).saturating_sub(10);
    let hy_max = (slab_y1 / 2) + 10;
    let ty_min = (hy_min / meta.align.tile_size).min(meta.align.tiles_y.saturating_sub(1));
    let ty_max = (hy_max / meta.align.tile_size + 1).min(meta.align.tiles_y.saturating_sub(1));

    let mut min_dy = isize::MAX;
    let mut max_dy = isize::MIN;
    for ty in ty_min..=ty_max {
        let row = ty * meta.align.tiles_x;
        for tx in 0..meta.align.tiles_x {
            let tid = row + tx;
            let dy_h = meta.align.shifts[tid].0 * 2;
            let dy_f0 = meta.align.shifts_f[tid].0.floor() as isize * 2;
            let dy_f1 = meta.align.shifts_f[tid].0.ceil() as isize * 2;
            min_dy = min_dy.min(dy_h).min(dy_f0);
            max_dy = max_dy.max(dy_h).max(dy_f1);
        }
    }
    if min_dy == isize::MAX {
        min_dy = 0;
        max_dy = 0;
    }

    let read_y0 = (slab_y0 as isize + min_dy - 20).clamp(0, (h - 1) as isize) as usize;
    let read_y1 = (slab_y1 as isize + max_dy + 20).clamp(1, h as isize) as usize;
    let read_rows = read_y1.saturating_sub(read_y0).max(1);
    let px_cnt = read_rows * w;
    win.width = w;
    win.y_start = read_y0;
    win.band_h = read_rows;
    win.black = hdr.black;
    win.white = hdr.white;
    win.data.resize(px_cnt, 0);

    file.seek(SeekFrom::Start((PMRAW_HEADER_LEN + read_y0 * w * 2) as u64))?;
    #[cfg(target_endian = "little")]
    {
        let dst_bytes = unsafe {
            std::slice::from_raw_parts_mut(win.data.as_mut_ptr() as *mut u8, px_cnt * 2)
        };
        file.read_exact(dst_bytes)?;
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut tmp = vec![0u8; px_cnt * 2];
        file.read_exact(&mut tmp)?;
        for (i, pair) in tmp.chunks_exact(2).enumerate() {
            win.data[i] = u16::from_le_bytes([pair[0], pair[1]]);
        }
    }
    let _ = suppress_u16_hot_pixels_band(&mut win.data, w, read_rows, hdr.black, hdr.white);
    Ok(())
}

pub(crate) enum FastDngStorage {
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

pub(crate) struct FastUncompressedDngMeta {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) little_endian: bool,
    pub(crate) storage: FastDngStorage,
    pub(crate) black: [f32; 4],
    pub(crate) white: [f32; 4],
    pub(crate) cfa_pattern: Option<[u8; 4]>,
    pub(crate) as_shot_neutral: Option<[f32; 3]>,
    pub(crate) orientation: u16,
    pub(crate) crop_rect: (usize, usize, usize, usize),
    pub(crate) make: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) exposure_product: Option<f32>,
}

#[allow(dead_code)]
fn read_tiff_ascii(buf: &[u8], entry_off: usize, count: u32, le: bool) -> Option<String> {
    let cnt = count as usize;
    if cnt == 0 || cnt > 256 {
        return None;
    }
    let bytes = if cnt <= 4 {
        &buf[entry_off + 8..entry_off + 8 + cnt]
    } else {
        let off = read_u32_e(buf, entry_off + 8, le) as usize;
        if off + cnt > buf.len() {
            return None;
        }
        &buf[off..off + cnt]
    };
    let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
    let s = std::str::from_utf8(trimmed).ok()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[allow(dead_code)]
fn read_tiff_rational_array(buf: &[u8], entry_off: usize, typ: u16, count: u32, le: bool) -> Vec<f32> {
    let cnt = (count as usize).min(16);
    if typ == 5 {
        let off = read_u32_e(buf, entry_off + 8, le) as usize;
        if off + cnt * 8 > buf.len() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(cnt);
        for k in 0..cnt {
            let num = read_u32_e(buf, off + k * 8, le) as f32;
            let den = read_u32_e(buf, off + k * 8 + 4, le) as f32;
            if den > 0.0 {
                out.push(num / den);
            }
        }
        out
    } else if typ == 3 || typ == 4 {
        read_tiff_u32_array(buf, entry_off, typ, count, le)
            .into_iter()
            .take(cnt)
            .map(|v| v as f32)
            .collect()
    } else {
        Vec::new()
    }
}

fn seek_read_exact(f: &mut BufReader<File>, file_len: u64, off: u64, buf: &mut [u8]) -> bool {
    let end = match off.checked_add(buf.len() as u64) {
        Some(e) if e <= file_len => e,
        _ => return false,
    };
    let _ = end;
    f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(buf).is_ok()
}

fn seek_tiff_u32_array(
    f: &mut BufReader<File>,
    file_len: u64,
    entry: &[u8; 12],
    typ: u16,
    cnt: u32,
    le: bool,
) -> Vec<u64> {
    if cnt == 0 || cnt > 1_048_576 {
        return Vec::new();
    }
    let elem_size: usize = match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 => 4,
        _ => return Vec::new(),
    };
    let total_bytes = (cnt as usize).saturating_mul(elem_size);
    let mut owned;
    let data: &[u8] = if total_bytes <= 4 {
        &entry[8..8 + total_bytes]
    } else {
        let off = read_u32_e(entry, 8, le) as u64;
        owned = vec![0u8; total_bytes];
        if !seek_read_exact(f, file_len, off, &mut owned) {
            return Vec::new();
        }
        &owned
    };
    let mut out = Vec::with_capacity(cnt as usize);
    for i in 0..cnt as usize {
        let p = i * elem_size;
        let v = match typ {
            1 | 2 | 6 | 7 => data[p] as u64,
            3 | 8 => read_u16_e(data, p, le) as u64,
            4 | 9 => read_u32_e(data, p, le) as u64,
            _ => 0,
        };
        out.push(v);
    }
    out
}

fn seek_tiff_ascii(
    f: &mut BufReader<File>,
    file_len: u64,
    entry: &[u8; 12],
    cnt: u32,
    le: bool,
) -> Option<String> {
    if cnt == 0 || cnt > 4096 {
        return None;
    }
    let len = cnt as usize;
    let mut owned;
    let raw: &[u8] = if len <= 4 {
        &entry[8..8 + len]
    } else {
        let off = read_u32_e(entry, 8, le) as u64;
        owned = vec![0u8; len];
        if !seek_read_exact(f, file_len, off, &mut owned) {
            return None;
        }
        &owned
    };
    let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
    let s = String::from_utf8_lossy(trimmed).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn seek_tiff_rational_array(
    f: &mut BufReader<File>,
    file_len: u64,
    entry: &[u8; 12],
    typ: u16,
    cnt: u32,
    le: bool,
) -> Vec<f32> {
    if cnt == 0 || cnt > 64 {
        return Vec::new();
    }
    match typ {
        3 | 4 => seek_tiff_u32_array(f, file_len, entry, typ, cnt, le)
            .into_iter()
            .map(|v| v as f32)
            .collect(),
        5 | 10 => {
            let off = read_u32_e(entry, 8, le) as u64;
            let mut buf = vec![0u8; (cnt as usize) * 8];
            if !seek_read_exact(f, file_len, off, &mut buf) {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(cnt as usize);
            for i in 0..cnt as usize {
                let p = i * 8;
                if typ == 5 {
                    let num = read_u32_e(&buf, p, le) as f32;
                    let den = read_u32_e(&buf, p + 4, le) as f32;
                    out.push(if den != 0.0 { num / den } else { 0.0 });
                } else {
                    let num = read_u32_e(&buf, p, le) as i32 as f32;
                    let den = read_u32_e(&buf, p + 4, le) as i32 as f32;
                    out.push(if den != 0.0 { num / den } else { 0.0 });
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Probes an uncompressed 16-bit single-channel CFA DNG (supporting both Striped and Tiled storage)
/// using seek-based IFD traversal so IFDs located anywhere in the file (including EOF-appended IFD0
/// written by Android EXIF patching) are parsed in < 64 KB of I/O without decoding full pixel data.
/// Returns true if `path` is an uncompressed 16-bit CFA DNG supported by the seek-based fast decoder.
pub fn is_fast_uncompressed_dng_path(path: &Path) -> bool {
    probe_uncompressed_dng_meta(path).is_some()
}

pub(crate) fn probe_uncompressed_dng_meta(path: &Path) -> Option<FastUncompressedDngMeta> {
    let mut f = BufReader::with_capacity(64 * 1024, File::open(path).ok()?);
    let file_len = f.get_ref().metadata().ok()?.len();
    if file_len < 64 {
        return None;
    }
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    let le = match &head[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if read_u16_e(&head, 2, le) != 42 {
        return None;
    }
    let ifd0 = read_u32_e(&head, 4, le) as u64;

    let mut queue = vec![ifd0];
    let mut visited = std::collections::HashSet::<u64>::with_capacity(16);
    let mut exp_sec: Option<f32> = None;
    let mut iso_val: Option<f32> = None;
    let mut orientation: u16 = 1;
    let mut as_shot_neutral: Option<[f32; 3]> = None;
    let mut make: Option<String> = None;
    let mut model: Option<String> = None;
    let mut ifd0_black: Option<[f32; 4]> = None;
    let mut ifd0_white: Option<[f32; 4]> = None;

    struct FoundCfa {
        width: usize,
        height: usize,
        storage: FastDngStorage,
        black: [f32; 4],
        white: [f32; 4],
        cfa_pattern: Option<[u8; 4]>,
        active_area: Option<[usize; 4]>,
        crop_origin: Option<[usize; 2]>,
        crop_size: Option<[usize; 2]>,
    }
    let mut found: Option<FoundCfa> = None;

    while let Some(ifd_off) = queue.pop() {
        if visited.len() > 24 || ifd_off == 0 || ifd_off + 2 > file_len || !visited.insert(ifd_off) {
            continue;
        }
        let mut cnt_buf = [0u8; 2];
        if !seek_read_exact(&mut f, file_len, ifd_off, &mut cnt_buf) {
            continue;
        }
        let n = read_u16_e(&cnt_buf, 0, le) as usize;
        if n == 0 || n > 1024 {
            continue;
        }
        let entries_bytes = n * 12 + 4;
        let mut ifd_buf = vec![0u8; entries_bytes];
        let has_next = seek_read_exact(&mut f, file_len, ifd_off + 2, &mut ifd_buf);
        if !has_next {
            ifd_buf.resize(n * 12, 0);
            if !seek_read_exact(&mut f, file_len, ifd_off + 2, &mut ifd_buf) {
                continue;
            }
        }

        let mut width = 0_usize;
        let mut height = 0_usize;
        let mut compression = 1_u64;
        let mut photometric = 0_u64;
        let mut bps = 0_u64;
        let mut spp = 1_u64;
        let mut has_lin_table = false;
        let mut strip_offsets = Vec::new();
        let mut strip_byte_counts = Vec::new();
        let mut tile_width = 0_usize;
        let mut tile_length = 0_usize;
        let mut tile_offsets = Vec::new();
        let mut tile_byte_counts = Vec::new();
        let mut black_arr: Option<[f32; 4]> = None;
        let mut white_arr: Option<[f32; 4]> = None;
        let mut cfa_dim: Option<(u64, u64)> = None;
        let mut cfa_pat: Option<[u8; 4]> = None;
        let mut active_area: Option<[usize; 4]> = None;
        let mut crop_origin: Option<[usize; 2]> = None;
        let mut crop_size: Option<[usize; 2]> = None;

        for i in 0..n {
            let e = i * 12;
            let entry: [u8; 12] = ifd_buf[e..e + 12].try_into().unwrap();
            let tag = read_u16_e(&entry, 0, le);
            let typ = read_u16_e(&entry, 2, le);
            let cnt = read_u32_e(&entry, 4, le);
            match tag {
                0x0100 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        width = v as usize;
                    }
                }
                0x0101 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        height = v as usize;
                    }
                }
                0x0102 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        bps = v;
                    }
                }
                0x0103 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        compression = v;
                    }
                }
                0x0106 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        photometric = v;
                    }
                }
                0x010F if make.is_none() => {
                    make = seek_tiff_ascii(&mut f, file_len, &entry, cnt, le);
                }
                0x0110 if model.is_none() => {
                    model = seek_tiff_ascii(&mut f, file_len, &entry, cnt, le);
                }
                0x0112 if orientation == 1 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        if (1..=8).contains(&v) {
                            orientation = v as u16;
                        }
                    }
                }
                0x0115 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        spp = v;
                    }
                }
                0x0111 => strip_offsets = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le),
                0x0117 => strip_byte_counts = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le),
                0x0142 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        tile_width = v as usize;
                    }
                }
                0x0143 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        tile_length = v as usize;
                    }
                }
                0x0144 => tile_offsets = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le),
                0x0145 => tile_byte_counts = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le),
                0x828D => {
                    let vals = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() >= 2 {
                        cfa_dim = Some((vals[0], vals[1]));
                    }
                }
                0x828E if cnt == 4 => {
                    cfa_pat = Some([entry[8], entry[9], entry[10], entry[11]]);
                }
                0x8769 => {
                    let off = read_u32_e(&entry, 8, le) as u64;
                    if off > 0 && off < file_len {
                        queue.push(off);
                    }
                }
                0x829A if typ == 5 && cnt >= 1 => {
                    let vals = seek_tiff_rational_array(&mut f, file_len, &entry, typ, 1, le);
                    if let Some(&v) = vals.first() {
                        if v > 0.0 {
                            exp_sec = Some(v);
                        }
                    }
                }
                0x8827 | 0x8832 if cnt >= 1 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        if v > 0 && iso_val.is_none() {
                            iso_val = Some(v as f32);
                        }
                    }
                }
                0x014A => {
                    for sub in seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le) {
                        if sub > 0 && sub < file_len {
                            queue.push(sub);
                        }
                    }
                }
                0xC618 => has_lin_table = true,
                0xC61A => {
                    let vals = seek_tiff_rational_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() == 1 {
                        black_arr = Some([vals[0]; 4]);
                    } else if vals.len() >= 4 {
                        black_arr = Some([vals[0], vals[1], vals[2], vals[3]]);
                    }
                }
                0xC61D => {
                    let vals = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() == 1 {
                        white_arr = Some([vals[0] as f32; 4]);
                    } else if vals.len() >= 4 {
                        white_arr = Some([
                            vals[0] as f32,
                            vals[1] as f32,
                            vals[2] as f32,
                            vals[3] as f32,
                        ]);
                    }
                }
                0xC61F => {
                    let vals = seek_tiff_rational_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() >= 2 {
                        crop_origin = Some([
                            vals[0].round().max(0.0) as usize,
                            vals[1].round().max(0.0) as usize,
                        ]);
                    }
                }
                0xC620 => {
                    let vals = seek_tiff_rational_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() >= 2 {
                        crop_size = Some([
                            vals[0].round().max(1.0) as usize,
                            vals[1].round().max(1.0) as usize,
                        ]);
                    }
                }
                0xC628 if as_shot_neutral.is_none() => {
                    let vals = seek_tiff_rational_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() >= 3 && vals[0] > 1e-6 && vals[1] > 1e-6 && vals[2] > 1e-6 {
                        as_shot_neutral = Some([vals[0], vals[1], vals[2]]);
                    }
                }
                0xC68D => {
                    let vals = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le);
                    if vals.len() >= 4 {
                        active_area = Some([
                            vals[0] as usize,
                            vals[1] as usize,
                            vals[2] as usize,
                            vals[3] as usize,
                        ]);
                    }
                }
                _ => {}
            }
        }

        if ifd_off == ifd0 {
            if black_arr.is_some() {
                ifd0_black = black_arr;
            }
            if white_arr.is_some() {
                ifd0_white = white_arr;
            }
        }

        if has_next && ifd_buf.len() >= n * 12 + 4 {
            let next_ifd = read_u32_e(&ifd_buf, n * 12, le) as u64;
            if next_ifd > 0 && next_ifd < file_len {
                queue.push(next_ifd);
            }
        }

        if width >= 16
            && height >= 16
            && compression == 1
            && photometric == 32803
            && bps == 16
            && spp == 1
            && !has_lin_table
        {
            let valid_cfa_dim = cfa_dim.map(|(r, c)| r == 2 && c == 2).unwrap_or(true);
            if !valid_cfa_dim {
                continue;
            }
            let storage = if !strip_offsets.is_empty() && strip_offsets.len() == strip_byte_counts.len() {
                let expected_bytes = (width * height * 2) as u64;
                let total_bytes: u64 = strip_byte_counts.iter().sum();
                if total_bytes == expected_bytes {
                    Some(FastDngStorage::Strips {
                        offsets: strip_offsets,
                        byte_counts: strip_byte_counts,
                    })
                } else {
                    None
                }
            } else if tile_width > 0
                && tile_length > 0
                && !tile_offsets.is_empty()
                && tile_offsets.len() == tile_byte_counts.len()
            {
                let tiles_x = width.div_ceil(tile_width);
                let tiles_y = height.div_ceil(tile_length);
                let expected_tile_bytes = (tile_width * tile_length * 2) as u64;
                if tile_offsets.len() == tiles_x * tiles_y
                    && tile_byte_counts.iter().all(|&c| c >= expected_tile_bytes)
                {
                    Some(FastDngStorage::Tiles {
                        tile_width,
                        tile_length,
                        offsets: tile_offsets,
                        byte_counts: tile_byte_counts,
                    })
                } else {
                    None
                }
            } else {
                None
            };
            if let (Some(storage), Some(white)) = (storage, white_arr.or(ifd0_white)) {
                found = Some(FoundCfa {
                    width,
                    height,
                    storage,
                    black: black_arr.or(ifd0_black).unwrap_or([0.0; 4]),
                    white,
                    cfa_pattern: cfa_pat,
                    active_area,
                    crop_origin,
                    crop_size,
                });
            }
        }
    }

    let cfa = found?;
    let (act_x, act_y, act_w, act_h) = match cfa.active_area {
        Some([top, left, bottom, right]) if bottom > top && right > left && bottom <= cfa.height && right <= cfa.width => {
            (left, top, right - left, bottom - top)
        }
        _ => (0, 0, cfa.width, cfa.height),
    };
    let crop_rect = match (cfa.crop_origin, cfa.crop_size) {
        (Some([ox, oy]), Some([cw, ch])) => {
            let cx = (act_x + ox).min(cfa.width.saturating_sub(1));
            let cy = (act_y + oy).min(cfa.height.saturating_sub(1));
            let w_clamped = cw.min(cfa.width - cx).max(1);
            let h_clamped = ch.min(cfa.height - cy).max(1);
            (cx, cy, w_clamped, h_clamped)
        }
        _ => (act_x, act_y, act_w, act_h),
    };

    let exposure_product = match (exp_sec, iso_val) {
        (Some(e), Some(i)) => Some((e * i).max(1e-7)),
        (Some(e), None) => Some((e * 100.0).max(1e-7)),
        _ => None,
    };

    Some(FastUncompressedDngMeta {
        width: cfa.width,
        height: cfa.height,
        little_endian: le,
        storage: cfa.storage,
        black: cfa.black,
        white: cfa.white,
        cfa_pattern: cfa.cfa_pattern,
        as_shot_neutral,
        orientation,
        crop_rect,
        make,
        model,
        exposure_product,
    })
}

/// Reads all 16-bit Bayer pixels from a probed uncompressed Striped or Tiled DNG directly into a flat `Vec<u16>`.
pub(crate) fn read_uncompressed_dng_pixels(path: &Path, meta: &FastUncompressedDngMeta) -> Option<Vec<u16>> {
    let mut f = BufReader::with_capacity(256 * 1024, File::open(path).ok()?);
    let file_len = f.get_ref().metadata().ok()?.len() as usize;
    let w = meta.width;
    let h = meta.height;
    let total_px = w * h;
    let mut pixels = vec![0u16; total_px];
    let le = meta.little_endian;

    match &meta.storage {
        FastDngStorage::Strips { offsets, byte_counts } => {
            let mut px_cursor = 0_usize;
            for (&off, &len) in offsets.iter().zip(byte_counts.iter()) {
                let len_u = len as usize;
                if (off as usize) + len_u > file_len || len_u % 2 != 0 {
                    return None;
                }
                let strip_px = (len_u / 2).min(total_px.saturating_sub(px_cursor));
                f.seek(SeekFrom::Start(off)).ok()?;
                #[cfg(target_endian = "little")]
                if le {
                    let dst_bytes = unsafe {
                        std::slice::from_raw_parts_mut(
                            pixels.as_mut_ptr().add(px_cursor) as *mut u8,
                            strip_px * 2,
                        )
                    };
                    f.read_exact(dst_bytes).ok()?;
                } else {
                    let mut tmp = vec![0u8; strip_px * 2];
                    f.read_exact(&mut tmp).ok()?;
                    for (i, pair) in tmp.chunks_exact(2).enumerate() {
                        pixels[px_cursor + i] = u16::from_be_bytes([pair[0], pair[1]]);
                    }
                }
                #[cfg(not(target_endian = "little"))]
                {
                    let mut tmp = vec![0u8; strip_px * 2];
                    f.read_exact(&mut tmp).ok()?;
                    for (i, pair) in tmp.chunks_exact(2).enumerate() {
                        pixels[px_cursor + i] = if le {
                            u16::from_le_bytes([pair[0], pair[1]])
                        } else {
                            u16::from_be_bytes([pair[0], pair[1]])
                        };
                    }
                }
                px_cursor += strip_px;
            }
            if px_cursor != total_px {
                return None;
            }
        }
        FastDngStorage::Tiles {
            tile_width,
            tile_length,
            offsets,
            byte_counts,
        } => {
            let tw = *tile_width;
            let th = *tile_length;
            let tiles_x = w.div_ceil(tw);
            let tile_px = tw * th;
            let mut tile_u16 = vec![0u16; tile_px];
            let mut tile_bytes_tmp = Vec::new();
            for (t_idx, (&off, &len)) in offsets.iter().zip(byte_counts.iter()).enumerate() {
                let need_bytes = tile_px * 2;
                if (len as usize) < need_bytes || (off as usize) + need_bytes > file_len {
                    return None;
                }
                f.seek(SeekFrom::Start(off)).ok()?;
                #[cfg(target_endian = "little")]
                if le {
                    let dst_bytes = unsafe {
                        std::slice::from_raw_parts_mut(tile_u16.as_mut_ptr() as *mut u8, need_bytes)
                    };
                    f.read_exact(dst_bytes).ok()?;
                } else {
                    tile_bytes_tmp.resize(need_bytes, 0);
                    f.read_exact(&mut tile_bytes_tmp).ok()?;
                    for (i, pair) in tile_bytes_tmp.chunks_exact(2).enumerate() {
                        tile_u16[i] = u16::from_be_bytes([pair[0], pair[1]]);
                    }
                }
                #[cfg(not(target_endian = "little"))]
                {
                    tile_bytes_tmp.resize(need_bytes, 0);
                    f.read_exact(&mut tile_bytes_tmp).ok()?;
                    for (i, pair) in tile_bytes_tmp.chunks_exact(2).enumerate() {
                        tile_u16[i] = if le {
                            u16::from_le_bytes([pair[0], pair[1]])
                        } else {
                            u16::from_be_bytes([pair[0], pair[1]])
                        };
                    }
                }
                let ty = t_idx / tiles_x;
                let tx = t_idx % tiles_x;
                let dst_y0 = ty * th;
                let dst_x0 = tx * tw;
                let copy_h = th.min(h.saturating_sub(dst_y0));
                let copy_w = tw.min(w.saturating_sub(dst_x0));
                for dy in 0..copy_h {
                    let src_off = dy * tw;
                    let dst_off = (dst_y0 + dy) * w + dst_x0;
                    pixels[dst_off..dst_off + copy_w].copy_from_slice(&tile_u16[src_off..src_off + copy_w]);
                }
            }
        }
    }

    Some(pixels)
}

/// Fast streaming reader for uncompressed 16-bit single-channel CFA DNGs (Striped or Tiled),
/// avoiding `rawler::decode_file` full-file double-allocation while preserving exact metadata.
pub(crate) fn try_decode_uncompressed_dng_fast(path: &Path, explicit_ev: Option<f32>) -> Option<CompactRawFrame> {
    let meta = probe_uncompressed_dng_meta(path)?;
    let pixels = read_uncompressed_dng_pixels(path, &meta)?;
    Some(CompactRawFrame {
        width: meta.width,
        height: meta.height,
        data: CompactRawData::U16(pixels),
        black: meta.black,
        white: meta.white,
        exposure_product: explicit_ev.or(meta.exposure_product).unwrap_or(1.0),
    })
}

/// Decodes `1..=6` Android Camera2 DNG (or `.pmraw` sidecar) files, aligns and merges them in
/// linear Bayer RAW space (dropping unalignable frames cleanly), and writes the merged
/// high-dynamic-range 16-bit Bayer image into `out_dng_path` while preserving 100% of base metadata.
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
    let t_total = Instant::now();
    let input_frames = frame_paths.len();
    if input_frames == 0 {
        return HdrMergeReport::failure(0, "no input frames");
    }

    let base_path = frame_paths[0];
    if input_frames == 1 {
        if base_path != out_dng_path {
            if let Err(e) = fs::copy(base_path, out_dng_path) {
                return HdrMergeReport::failure(1, e.to_string());
            }
        }
        let ms = t_total.elapsed().as_millis() as u64;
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
            elapsed_ms: ms,
            decode_ms: 0,
            align_ms: 0,
            fusion_ms: 0,
            encode_ms: ms,
            error: None,
        };
    }

    let t_decode = Instant::now();
    let decode_dng_compact = |p: &Path, idx: usize| -> Result<CompactRawFrame, String> {
        let explicit_ev = exposure_products
            .and_then(|arr| arr.get(idx).copied())
            .filter(|&v| v.is_finite() && v > 1e-9);
        if let Some(fast) = try_decode_uncompressed_dng_fast(p, explicit_ev) {
            return Ok(fast);
        }
        let raw = rawler::decode_file(p).map_err(|e| e.to_string())?;
        if raw.cpp != 1 {
            return Err("base RAW is not single-channel CFA".to_string());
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
            return Err("RAW buffer dimension mismatch".to_string());
        }
        let ev_prod = explicit_ev
            .or_else(|| {
                fs::read(p)
                    .ok()
                    .and_then(|b| read_dng_exposure_product_from_bytes(&b))
            })
            .unwrap_or(1.0);
        Ok(CompactRawFrame {
            width,
            height,
            data: compact_data,
            black,
            white,
            exposure_product: ev_prod,
        })
    };

    let mut ref_frame = match decode_dng_compact(base_path, 0) {
        Ok(r) => r,
        Err(msg) => return HdrMergeReport::failure(input_frames, format!("failed decoding base RAW: {msg}")),
    };
    suppress_compact_frame_hot_pixels(&mut ref_frame);
    let mut decode_ms = t_decode.elapsed().as_millis() as u64;

    let w = ref_frame.width;
    let h = ref_frame.height;
    let base_black = ref_frame.black;
    let base_white_0 = ref_frame.white[0];
    let max_stops = max_extend_stops.clamp(1.0, 10.0);
    let max_headroom = 2.0_f32.powf(max_stops);

    let (sigma_read_sq, shot_slope) = estimate_bayer_noise_model(&ref_frame);
    let ref_noise_std = sigma_read_sq.sqrt();
    let ref_ev = ref_frame.exposure_product.max(1e-9);
    let (hw, hh, ref_l0, ref_s0) = build_bayer_half_luma(&ref_frame, 1.0);
    let ref_pyr = RefAlignPyramid::build(ref_l0, ref_s0, hw, hh);

    enum ActiveDiskOrMem {
        PmRaw {
            path: PathBuf,
            hdr: PmRawHeader,
            meta: ActiveFrameMeta,
        },
        Mem {
            frame: CompactRawFrame,
            meta: ActiveFrameMeta,
        },
    }

    let mut active_frames: Vec<ActiveDiskOrMem> = Vec::with_capacity(input_frames.saturating_sub(1));
    let mut dropped = 0_usize;
    let mut highlight_dropped = 0_usize;
    let mut shadow_dropped = 0_usize;
    let mut base_partial_frames = 0_usize;
    let mut effective_headroom = 1.0_f32;
    let mut frame_aligned_ratios: Vec<f32> = Vec::with_capacity(input_frames.saturating_sub(1));
    let mut empirical_gain_ratios: Vec<f32> = Vec::with_capacity(input_frames.saturating_sub(1));
    let mut align_ms_acc = 0_u64;

    // Resolution-adaptive memory strategy:
    // - <= 18 MP (e.g. 12 MP main sensor, 24 MB/frame): load `.pmraw` directly into RAM in one
    //   sequential read (eliminates repeated disk I/O, random seeks, and slab halo overhead; dropped
    //   frames are freed immediately, keeping peak RAM < 240 MB).
    // - > 18 MP (e.g. 50 MP, 100 MB/frame): stream from disk via large 1024-row macro-slabs with
    //   persistent File handles and reused slab buffers.
    let stream_pmraw_from_disk = w * h > 18_000_000;

    for (idx_m1, &p) in frame_paths.iter().skip(1).enumerate() {
        let idx = idx_m1 + 1;
        if let Some(mut hdr) = read_pmraw_header(p) {
            if let Some(exp_v) = exposure_products
                .and_then(|arr| arr.get(idx).copied())
                .filter(|&v| v.is_finite() && v > 1e-9)
            {
                hdr.exposure_product = exp_v;
            }
            if hdr.width != w || hdr.height != h {
                dropped += 1;
                frame_aligned_ratios.push(0.0);
                empirical_gain_ratios.push(1.0);
                continue;
            }
            let f_ev = hdr.exposure_product.max(1e-9);
            let gain_to_ref = (ref_ev / f_ev).clamp(1.0 / max_headroom, max_headroom);
            let role = FrameRole::from_gain_to_ref(gain_to_ref);

            if !stream_pmraw_from_disk {
                let t_d = Instant::now();
                let Ok(mut frame) = read_pmraw_into_compact(p, &hdr) else {
                    dropped += 1;
                    frame_aligned_ratios.push(0.0);
                    empirical_gain_ratios.push(1.0);
                    continue;
                };
                suppress_compact_frame_hot_pixels(&mut frame);
                decode_ms += t_d.elapsed().as_millis() as u64;

                let t_a = Instant::now();
                let (_, _, alt_l0, alt_s0) = build_bayer_half_luma(&frame, gain_to_ref);
                let align = align_half_luma_pyramid(
                    &ref_pyr,
                    &alt_l0,
                    &alt_s0,
                    gain_to_ref,
                    sigma_read_sq,
                    shot_slope,
                );
                drop(alt_l0);
                drop(alt_s0);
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
                    FrameRole::Base0Ev => align.aligned_ratio < 0.15 || align.good_info_tiles < 3,
                };
                if should_drop {
                    dropped += 1;
                    match role {
                        FrameRole::HighlightMinusEv => highlight_dropped += 1,
                        FrameRole::ShadowPlusEv => shadow_dropped += 1,
                        FrameRole::Base0Ev => {}
                    }
                    empirical_gain_ratios.push(1.0);
                    drop(frame);
                    align_ms_acc += t_a.elapsed().as_millis() as u64;
                    continue;
                }

                if role == FrameRole::Base0Ev && align.aligned_ratio < 0.95 {
                    base_partial_frames += 1;
                }
                let fusion_confs = prepare_tile_fusion_confs(&align, role);
                let empirical_gains =
                    calibrate_empirical_channel_gains(&ref_frame, &frame, &align, gain_to_ref, hw, hh);
                let avg_emp =
                    (empirical_gains[0] + empirical_gains[1] + empirical_gains[2] + empirical_gains[3])
                        * 0.25;
                empirical_gain_ratios.push(if gain_to_ref > 1e-6 {
                    avg_emp / gain_to_ref
                } else {
                    1.0
                });
                let effective_gain_to_ref = if role == FrameRole::HighlightMinusEv {
                    if avg_emp < 1.12 { 1.0 } else { avg_emp }
                } else {
                    gain_to_ref
                };
                if effective_gain_to_ref > 1.15 {
                    let max_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::max);
                    effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
                }
                align_ms_acc += t_a.elapsed().as_millis() as u64;
                active_frames.push(ActiveDiskOrMem::Mem {
                    frame,
                    meta: ActiveFrameMeta {
                        gain_to_ref: effective_gain_to_ref,
                        empirical_gains,
                        align,
                        fusion_confs,
                    },
                });
                continue;
            }

            let t_a = Instant::now();
            let Ok((_, _, alt_l0, alt_s0)) = build_pmraw_half_luma_streaming(p, &hdr, gain_to_ref) else {
                dropped += 1;
                frame_aligned_ratios.push(0.0);
                empirical_gain_ratios.push(1.0);
                continue;
            };
            let align = align_half_luma_pyramid(
                &ref_pyr,
                &alt_l0,
                &alt_s0,
                gain_to_ref,
                sigma_read_sq,
                shot_slope,
            );
            drop(alt_l0);
            drop(alt_s0);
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
                FrameRole::Base0Ev => align.aligned_ratio < 0.15 || align.good_info_tiles < 3,
            };
            if should_drop {
                dropped += 1;
                match role {
                    FrameRole::HighlightMinusEv => highlight_dropped += 1,
                    FrameRole::ShadowPlusEv => shadow_dropped += 1,
                    FrameRole::Base0Ev => {}
                }
                empirical_gain_ratios.push(1.0);
                align_ms_acc += t_a.elapsed().as_millis() as u64;
                continue;
            }

            if role == FrameRole::Base0Ev && align.aligned_ratio < 0.95 {
                base_partial_frames += 1;
            }
            let fusion_confs = prepare_tile_fusion_confs(&align, role);
            let empirical_gains = calibrate_empirical_channel_gains_pmraw(
                &ref_frame,
                p,
                &hdr,
                &align,
                gain_to_ref,
                hw,
                hh,
            );
            let avg_emp =
                (empirical_gains[0] + empirical_gains[1] + empirical_gains[2] + empirical_gains[3])
                    * 0.25;
            empirical_gain_ratios.push(if gain_to_ref > 1e-6 {
                avg_emp / gain_to_ref
            } else {
                1.0
            });
            let effective_gain_to_ref = if role == FrameRole::HighlightMinusEv {
                if avg_emp < 1.12 { 1.0 } else { avg_emp }
            } else {
                gain_to_ref
            };
            if effective_gain_to_ref > 1.15 {
                let max_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::max);
                effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
            }
            align_ms_acc += t_a.elapsed().as_millis() as u64;
            active_frames.push(ActiveDiskOrMem::PmRaw {
                path: p.to_path_buf(),
                hdr,
                meta: ActiveFrameMeta {
                    gain_to_ref: effective_gain_to_ref,
                    empirical_gains,
                    align,
                    fusion_confs,
                },
            });
            continue;
        }

        // Standard DNG auxiliary frame fallback
        let t_d = Instant::now();
        let Ok(mut frame) = decode_dng_compact(p, idx) else {
            continue;
        };
        decode_ms += t_d.elapsed().as_millis() as u64;
        if frame.width != w || frame.height != h {
            dropped += 1;
            frame_aligned_ratios.push(0.0);
            empirical_gain_ratios.push(1.0);
            continue;
        }
        suppress_compact_frame_hot_pixels(&mut frame);

        let t_a = Instant::now();
        let f_ev = frame.exposure_product.max(1e-9);
        let gain_to_ref = (ref_ev / f_ev).clamp(1.0 / max_headroom, max_headroom);
        let role = FrameRole::from_gain_to_ref(gain_to_ref);
        let (_, _, alt_l0, alt_s0) = build_bayer_half_luma(&frame, gain_to_ref);
        let align = align_half_luma_pyramid(
            &ref_pyr,
            &alt_l0,
            &alt_s0,
            gain_to_ref,
            sigma_read_sq,
            shot_slope,
        );
        drop(alt_l0);
        drop(alt_s0);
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
            FrameRole::Base0Ev => align.aligned_ratio < 0.15 || align.good_info_tiles < 3,
        };
        if should_drop {
            dropped += 1;
            match role {
                FrameRole::HighlightMinusEv => highlight_dropped += 1,
                FrameRole::ShadowPlusEv => shadow_dropped += 1,
                FrameRole::Base0Ev => {}
            }
            empirical_gain_ratios.push(1.0);
            drop(frame); // Immediately free dropped 100 MB frame!
            align_ms_acc += t_a.elapsed().as_millis() as u64;
            continue;
        }

        if role == FrameRole::Base0Ev && align.aligned_ratio < 0.95 {
            base_partial_frames += 1;
        }
        let fusion_confs = prepare_tile_fusion_confs(&align, role);
        let empirical_gains =
            calibrate_empirical_channel_gains(&ref_frame, &frame, &align, gain_to_ref, hw, hh);
        let avg_emp =
            (empirical_gains[0] + empirical_gains[1] + empirical_gains[2] + empirical_gains[3])
                * 0.25;
        empirical_gain_ratios.push(if gain_to_ref > 1e-6 {
            avg_emp / gain_to_ref
        } else {
            1.0
        });
        let effective_gain_to_ref = if role == FrameRole::HighlightMinusEv {
            if avg_emp < 1.12 { 1.0 } else { avg_emp }
        } else {
            gain_to_ref
        };
        if effective_gain_to_ref > 1.15 {
            let max_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::max);
            effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
        }
        align_ms_acc += t_a.elapsed().as_millis() as u64;
        active_frames.push(ActiveDiskOrMem::Mem {
            frame,
            meta: ActiveFrameMeta {
                gain_to_ref: effective_gain_to_ref,
                empirical_gains,
                align,
                fusion_confs,
            },
        });
    }

    drop(ref_pyr);

    if active_frames.is_empty() {
        drop(ref_frame);
        if base_path != out_dng_path {
            let _ = fs::copy(base_path, out_dng_path);
        }
        let ms = t_total.elapsed().as_millis() as u64;
        return HdrMergeReport {
            ok: true,
            input_frames,
            merged_frames: 1,
            dropped_frames: input_frames.saturating_sub(1),
            headroom_stops: 0.0,
            frame_aligned_ratios,
            ref_noise_std,
            merged_noise_std: ref_noise_std,
            empirical_gain_ratios,
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped,
            shadow_dropped,
            base_partial_frames,
            elapsed_ms: ms,
            decode_ms,
            align_ms: align_ms_acc,
            fusion_ms: 0,
            encode_ms: 0,
            error: None,
        };
    }

    let t_fusion = Instant::now();
    let merged_frames_cnt = 1 + active_frames.len();
    let mut win1d = [0.0_f32; 8];
    for u in 0..8 {
        let s = (std::f32::consts::PI * (u as f32 + 0.5) / 8.0).sin();
        win1d[u] = s * s;
    }

    let mut merged = vec![0.0_f32; w * h];
    let has_disk_pmraw = active_frames
        .iter()
        .any(|f| matches!(f, ActiveDiskOrMem::PmRaw { .. }));

    if !has_disk_pmraw {
        let active_views: Vec<ActiveSlabView<'_>> = active_frames
            .iter()
            .filter_map(|af| match af {
                ActiveDiskOrMem::Mem { frame, meta } => Some(ActiveSlabView {
                    view: frame.as_fast_window(),
                    meta,
                }),
                ActiveDiskOrMem::PmRaw { .. } => None,
            })
            .collect();
        run_streaming_wola_slab(
            &ref_frame,
            &active_views,
            &mut merged,
            0,
            h,
            w,
            h,
            hw,
            hh,
            sigma_read_sq,
            shot_slope,
            effective_headroom,
            &win1d,
        );
    } else {
        // Large 1024-row macro-slabs for >18MP sensors with persistent open File handles &
        // reused slab buffers (only ~6 slabs @ 50MP instead of 24, cutting halo I/O by 4x).
        const SLAB_SENSOR_ROWS: usize = 1024;
        let mut disk_slots: Vec<Option<(File, SlabPixelWindow)>> = active_frames
            .iter()
            .map(|af| match af {
                ActiveDiskOrMem::PmRaw { path, hdr, .. } => File::open(path).ok().map(|f| {
                    (
                        f,
                        SlabPixelWindow {
                            width: hdr.width,
                            y_start: 0,
                            band_h: 0,
                            black: hdr.black,
                            white: hdr.white,
                            data: Vec::new(),
                        },
                    )
                }),
                ActiveDiskOrMem::Mem { .. } => None,
            })
            .collect();

        let mut slab_y0 = 0_usize;
        while slab_y0 < h {
            let slab_y1 = (slab_y0 + SLAB_SENSOR_ROWS).min(h);
            for (af_idx, af) in active_frames.iter().enumerate() {
                if let ActiveDiskOrMem::PmRaw { hdr, meta, .. } = af {
                    if let Some((ref mut f, ref mut win)) = disk_slots[af_idx] {
                        let _ = load_pmraw_slab_window_into(f, hdr, meta, slab_y0, slab_y1, win);
                    }
                }
            }
            let mut active_views: Vec<ActiveSlabView<'_>> = Vec::with_capacity(active_frames.len());
            for (af_idx, af) in active_frames.iter().enumerate() {
                match af {
                    ActiveDiskOrMem::Mem { frame, meta } => {
                        active_views.push(ActiveSlabView {
                            view: frame.as_fast_window(),
                            meta,
                        });
                    }
                    ActiveDiskOrMem::PmRaw { meta, .. } => {
                        if let Some((_, ref win)) = disk_slots[af_idx] {
                            if win.band_h > 0 {
                                active_views.push(ActiveSlabView {
                                    view: win.as_fast_window(),
                                    meta,
                                });
                            }
                        }
                    }
                }
            }
            let out_slice = &mut merged[slab_y0 * w..slab_y1 * w];
            run_streaming_wola_slab(
                &ref_frame,
                &active_views,
                out_slice,
                slab_y0,
                slab_y1,
                w,
                h,
                hw,
                hh,
                sigma_read_sq,
                shot_slope,
                effective_headroom,
                &win1d,
            );
            slab_y0 = slab_y1;
        }
    }

    // Free all raw burst frame buffers BEFORE post-cleanup/DNG patching to cap peak RAM!
    drop(active_frames);
    drop(ref_frame);

    let merged = finalize_merged_bayer_result(
        merged,
        w,
        h,
        merged_frames_cnt,
        dropped,
        highlight_dropped,
        shadow_dropped,
        base_partial_frames,
        effective_headroom,
        ref_noise_std,
        ref_ev,
        frame_aligned_ratios,
        empirical_gain_ratios,
    );
    let fusion_ms = t_fusion.elapsed().as_millis() as u64;

    let t_encode = Instant::now();
    let mut base_bytes = match fs::read(base_path) {
        Ok(b) => b,
        Err(e) => return HdrMergeReport::failure(input_frames, format!("failed reading base DNG: {e}")),
    };

    let new_white = 65535.0_f32;
    let dng_headroom_stops = merged.headroom_stops.min(max_extend_stops.clamp(1.0, 10.0));
    let headroom = 2.0_f32.powf(dng_headroom_stops);
    let knee = headroom * 0.94;
    let roll_span = (headroom - knee).max(1e-4);

    let encode_px = |y: usize, x: usize| -> u16 {
        let px_idx = y * w + x;
        let sub = (y % 2) * 2 + (x % 2);
        let blk = base_black[sub];
        let mut lin = merged.linear_bayer[px_idx];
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
        let v_scaled = lin / headroom;
        (blk + v_scaled * (new_white - blk))
            .round()
            .clamp(0.0, 65535.0) as u16
    };

    // Pack merged linear Bayer into 16-bit little/big-endian matching base DNG strip or tile layout,
    // using Rayon parallel chunks inside large strips so 50MP packing finishes in ~15 ms with 0 extra RAM.
    // For Android 16 (SDK 36) / Xiaomi Lossless JPEG (Compression=7) compressed base DNGs, rewrite the
    // RAW SubIFD/IFD into an uncompressed 16-bit single strip while preserving all IFD0/EXIF/GPS/ColorMatrix tags.
    let (layout_little_endian, layout_white_level_offset, layout_baseline_exposure_offset) =
        if let Some(layout) = find_uncompressed_cfa_layout(&base_bytes, w, h) {
            match &layout.storage {
        DngPixelStorage::Strips { offsets, byte_counts } => {
            let le = layout.little_endian;
            let mut pixel_cursor = 0_usize;
            for (&strip_off, &strip_len) in offsets.iter().zip(byte_counts.iter()) {
                let start = strip_off as usize;
                let len = strip_len as usize;
                if start + len > base_bytes.len() {
                    break;
                }
                let count_px = (len / 2).min((w * h).saturating_sub(pixel_cursor));
                let slice = &mut base_bytes[start..start + count_px * 2];
                let base_px = pixel_cursor;
                slice
                    .par_chunks_mut(2 * 4096)
                    .enumerate()
                    .for_each(|(chunk_idx, out_bytes)| {
                        let px_start = base_px + chunk_idx * 4096;
                        for (j, pair) in out_bytes.chunks_exact_mut(2).enumerate() {
                            let px_idx = px_start + j;
                            let y = px_idx / w;
                            let x = px_idx % w;
                            let val = encode_px(y, x);
                            let b = if le { val.to_le_bytes() } else { val.to_be_bytes() };
                            pair[0] = b[0];
                            pair[1] = b[1];
                        }
                    });
                pixel_cursor += len / 2;
            }
        }
        DngPixelStorage::Tiles {
            tile_width,
            tile_length,
            offsets,
            byte_counts,
        } => {
            let tw = *tile_width;
            let tl = *tile_length;
            let le = layout.little_endian;
            let tiles_across = (w + tw - 1) / tw;
            let packed_tiles: Vec<(usize, Vec<u8>)> = offsets
                .par_iter()
                .zip(byte_counts.par_iter())
                .enumerate()
                .filter_map(|(tid, (&tile_off, &tile_len))| {
                    let start = tile_off as usize;
                    let len = tile_len as usize;
                    if start + len > base_bytes.len() {
                        return None;
                    }
                    let ty = tid / tiles_across;
                    let tx = tid % tiles_across;
                    let base_y = ty * tl;
                    let base_x = tx * tw;
                    let mut buf = base_bytes[start..start + len].to_vec();
                    for ly in 0..tl {
                        let y = base_y + ly;
                        if y >= h {
                            break;
                        }
                        for lx in 0..tw {
                            let x = base_x + lx;
                            if x >= w {
                                break;
                            }
                            let byte_pos = (ly * tw + lx) * 2;
                            if byte_pos + 2 <= buf.len() {
                                let b = if le {
                                    encode_px(y, x).to_le_bytes()
                                } else {
                                    encode_px(y, x).to_be_bytes()
                                };
                                buf[byte_pos] = b[0];
                                buf[byte_pos + 1] = b[1];
                            }
                        }
                    }
                    Some((start, buf))
                })
                .collect();
            for (start, buf) in packed_tiles {
                base_bytes[start..start + buf.len()].copy_from_slice(&buf);
            }
        }
            }
            (layout.little_endian, layout.white_level_value_offset, layout.baseline_exposure_offset)
        } else if let Some(rewritten) = rewrite_compressed_base_dng_to_uncompressed(&mut base_bytes, w, h, &encode_px) {
            rewritten
        } else {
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
                elapsed_ms: t_total.elapsed().as_millis() as u64,
                decode_ms,
                align_ms: align_ms_acc,
                fusion_ms,
                encode_ms: 0,
                error: Some("base DNG is not uncompressed 16-bit strip/tile CFA and compressed rewrite failed; kept base frame".to_string()),
            };
        };

    // Patch WhiteLevel tag to 65535 so full 16-bit shadow + HDR highlight range is active
    let mut patched_white_level = 65535_u32;
    if let Some((wl_off, typ, cnt)) = layout_white_level_offset {
        let elem_size = if typ == 3 { 2 } else { 4 };
        let start = wl_off as usize;
        if start + elem_size * cnt as usize <= base_bytes.len() {
            for i in 0..cnt as usize {
                let p = start + i * elem_size;
                if typ == 3 {
                    write_u16_e(&mut base_bytes, p, 65535, layout_little_endian);
                } else {
                    write_u32_e(&mut base_bytes, p, 65535, layout_little_endian);
                }
            }
        } else {
            patched_white_level = base_white_0.round() as u32;
        }
    } else {
        patched_white_level = base_white_0.round() as u32;
    }

    // Keep standard DNG BaselineExposure (Tag 0xC62A, SRATIONAL) aligned with HDR headroom scaling
    let mut patched_baseline_ev = 0.0_f32;
    if let Some(be_off) = layout_baseline_exposure_offset {
        let off = be_off as usize;
        if off + 8 <= base_bytes.len() {
            let orig_num = read_u32_e(&base_bytes, off, layout_little_endian) as i32;
            let orig_den = read_u32_e(&base_bytes, off + 4, layout_little_endian) as i32;
            let orig_ev = if orig_den != 0 {
                orig_num as f32 / orig_den as f32
            } else {
                0.0
            };
            patched_baseline_ev = orig_ev;
            if dng_headroom_stops > 1e-3 {
                let new_ev = (orig_ev + dng_headroom_stops).clamp(-8.0, 12.0);
                let new_num = (new_ev * 1000.0).round() as i32;
                write_u32_e(&mut base_bytes, off, new_num as u32, layout_little_endian);
                write_u32_e(&mut base_bytes, off + 4, 1000_u32, layout_little_endian);
                patched_baseline_ev = new_ev;
            }
        }
    }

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

    let encode_ms = t_encode.elapsed().as_millis() as u64;
    let elapsed_ms = t_total.elapsed().as_millis() as u64;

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
            elapsed_ms,
            decode_ms,
            align_ms: align_ms_acc,
            fusion_ms,
            encode_ms,
            error: None,
        },
        Err(e) => HdrMergeReport::failure(input_frames, format!("failed writing merged DNG: {e}")),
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

    #[test]
    fn round83_fast_dct8x8_matches_orthonormal_reference() {
        let dct_ref_fwd = |inp: &[f32; 64]| -> [f32; 64] {
            let mut c = [[0.0_f32; 8]; 8];
            for k in 0..8 {
                let alpha = if k == 0 { (1.0_f32 / 8.0).sqrt() } else { (2.0_f32 / 8.0).sqrt() };
                for n in 0..8 {
                    c[k][n] = alpha * (std::f32::consts::PI * (n as f32 + 0.5) * k as f32 / 8.0).cos();
                }
            }
            let mut tmp = [0.0_f32; 64];
            for r in 0..8 {
                for u in 0..8 {
                    let mut s = 0.0_f32;
                    for x in 0..8 {
                        s += inp[r * 8 + x] * c[u][x];
                    }
                    tmp[r * 8 + u] = s;
                }
            }
            let mut out = [0.0_f32; 64];
            for v in 0..8 {
                for u in 0..8 {
                    let mut s = 0.0_f32;
                    for y in 0..8 {
                        s += c[v][y] * tmp[y * 8 + u];
                    }
                    out[v * 8 + u] = s;
                }
            }
            out
        };

        let mut inp = [0.0_f32; 64];
        for i in 0..64 {
            inp[i] = ((i as f32 * 0.37).sin() * 2.5 + (i as f32) * 0.08) - 1.2;
        }
        let ref_spec = dct_ref_fwd(&inp);
        let mut fast_spec = [0.0_f32; 64];
        dct8x8_forward_fast(&inp, &mut fast_spec);
        for i in 0..64 {
            assert!(
                (ref_spec[i] - fast_spec[i]).abs() < 1e-4,
                "DCT mismatch at {i}: ref={} fast={}",
                ref_spec[i],
                fast_spec[i]
            );
        }
        let mut recon = [0.0_f32; 64];
        dct8x8_inverse_fast(&fast_spec, &mut recon);
        for i in 0..64 {
            assert!(
                (inp[i] - recon[i]).abs() < 1e-4,
                "IDCT roundtrip mismatch at {i}: in={} recon={}",
                inp[i],
                recon[i]
            );
        }
    }

    fn write_minimal_uncompressed_rggb_dng(
        path: &Path,
        w: usize,
        h: usize,
        pixels: &[u16],
        black: u32,
        white: u32,
    ) {
        assert_eq!(pixels.len(), w * h);
        // Header (8) + IFD0 (2 + 14*12 + 4 = 174) -> 182 -> 8B BaselineExposure SRATIONAL -> padded to 192 -> pixel data
        let ifd_off = 8_u32;
        let num_entries = 14_u16;
        let be_off = ifd_off + 2 + (num_entries as u32) * 12 + 4;
        let pixel_off = (be_off + 8 + 3) & !3;

        let mut buf = Vec::with_capacity(pixel_off as usize + pixels.len() * 2);
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&42_u16.to_le_bytes());
        buf.extend_from_slice(&ifd_off.to_le_bytes());
        buf.extend_from_slice(&num_entries.to_le_bytes());

        let push_entry = |b: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val_or_off: u32| {
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&typ.to_le_bytes());
            b.extend_from_slice(&cnt.to_le_bytes());
            b.extend_from_slice(&val_or_off.to_le_bytes());
        };
        // Tags sorted ascending:
        push_entry(&mut buf, 0x0100, 4, 1, w as u32); // ImageWidth
        push_entry(&mut buf, 0x0101, 4, 1, h as u32); // ImageLength
        push_entry(&mut buf, 0x0102, 3, 1, 16); // BitsPerSample
        push_entry(&mut buf, 0x0103, 3, 1, 1); // Compression = Uncompressed
        push_entry(&mut buf, 0x0106, 3, 1, 32803); // Photometric = CFA
        push_entry(&mut buf, 0x0111, 4, 1, pixel_off); // StripOffsets
        push_entry(&mut buf, 0x0115, 3, 1, 1); // SamplesPerPixel
        push_entry(&mut buf, 0x0116, 4, 1, h as u32); // RowsPerStrip
        push_entry(&mut buf, 0x0117, 4, 1, (w * h * 2) as u32); // StripByteCounts
        push_entry(&mut buf, 0x828D, 3, 2, 2_u32 | (2_u32 << 16)); // CFARepeatPatternDim
        push_entry(&mut buf, 0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2])); // CFAPattern inline
        push_entry(&mut buf, 0xC61A, 4, 1, black); // BlackLevel
        push_entry(&mut buf, 0xC61D, 4, 1, white); // WhiteLevel
        push_entry(&mut buf, 0xC62A, 10, 1, be_off); // BaselineExposure (SRATIONAL)
        buf.extend_from_slice(&0_u32.to_le_bytes()); // next IFD = 0
        // BaselineExposure = 0 / 1000
        buf.extend_from_slice(&0_i32.to_le_bytes());
        buf.extend_from_slice(&1000_i32.to_le_bytes());
        while buf.len() < pixel_off as usize {
            buf.push(0);
        }
        for &px in pixels {
            buf.extend_from_slice(&px.to_le_bytes());
        }
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn round84_pmraw_sidecar_streaming_merge_and_timing_report() {
        let dir = std::env::temp_dir().join(format!(
            "photon_pmraw_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let w = 256_usize;
        let h = 256_usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let make_pixels = |exp_prod: f32, seed_init: u64| -> Vec<u16> {
            let mut seed = seed_init;
            let mut out = vec![0_u16; w * h];
            for y in 0..h {
                for x in 0..w {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let noise = (((seed >> 33) as f32 / (u32::MAX as f32)) - 0.5) * 0.006;
                    let sig = if (96..160).contains(&y) && (96..160).contains(&x) {
                        6.0_f32
                    } else {
                        0.18 + 0.06 * ((x as f32 * 0.05).sin() + (y as f32 * 0.05).cos())
                    };
                    let val = black + (sig * exp_prod + noise).clamp(0.0, 1.0) * span;
                    out[y * w + x] = val.round().clamp(0.0, 65535.0) as u16;
                }
            }
            out
        };

        let p0 = dir.join("frame0.dng");
        let p1 = dir.join("frame1.pmraw");
        let p2 = dir.join("frame2.pmraw");
        let out_dng = dir.join("merged.dng");

        let px0 = make_pixels(1.0, 0xAAAA);
        let px1 = make_pixels(1.0, 0xBBBB);
        let px2 = make_pixels(1.0 / 16.0, 0xCCCC);

        write_minimal_uncompressed_rggb_dng(&p0, w, h, &px0, 64, 4095);
        write_pmraw_burst_frame(&p1, w, h, [0, 1, 1, 2], [black; 4], [white; 4], 1.0, &px1).unwrap();
        write_pmraw_burst_frame(&p2, w, h, [0, 1, 1, 2], [black; 4], [white; 4], 1.0 / 16.0, &px2).unwrap();

        let report = merge_raw_dng_burst_with_exposures(
            &[p0.as_path(), p1.as_path(), p2.as_path()],
            Some(&[1.0, 1.0, 1.0 / 16.0]),
            &out_dng,
            4.0,
        );
        assert!(report.ok, "pmraw streaming merge failed: {:?}", report.error);
        assert_eq!(report.merged_frames, 3, "all 3 frames should merge");
        assert_eq!(report.dropped_frames, 0);
        assert!(report.dng_white_level > 4095, "expected expanded HDR white level, got {}", report.dng_white_level);
        assert!(report.dng_baseline_exposure > 2.0, "expected patched BaselineExposure > 2.0 EV, got {}", report.dng_baseline_exposure);

        // Verify the patched DNG is readable by the fast DNG reader and recovers bright core
        let merged_frame = try_decode_uncompressed_dng_fast(&out_dng, Some(1.0)).expect("patched merged.dng readable");
        assert_eq!((merged_frame.width, merged_frame.height), (w, h));
        let core_dn = match &merged_frame.data {
            CompactRawData::U16(v) => v[128 * w + 128] as f32,
            CompactRawData::F32(v) => v[128 * w + 128],
        };
        let norm_core = (core_dn - black) / (merged_frame.white[0] - black);
        let hdr_core = norm_core * 2.0_f32.powf(report.dng_baseline_exposure);
        assert!(hdr_core > 4.5, "recovered HDR core must exceed 4.5, got {hdr_core}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round85_tiled_dng_fast_read_and_coarse_to_fine_align() {
        let dir = std::env::temp_dir().join(format!(
            "photon_tiled_dng_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let w = 128_usize;
        let h = 128_usize;
        let tile_w = 64_usize;
        let tile_l = 64_usize;
        let tiles_x = w / tile_w;
        let tiles_y = h / tile_l;
        let num_tiles = tiles_x * tiles_y; // 4 tiles

        let mut expected = vec![0_u16; w * h];
        for y in 0..h {
            for x in 0..w {
                let wave = 0.22 + 0.14 * ((x as f32 * 0.13).sin() * (y as f32 * 0.11).cos());
                expected[y * w + x] = (64.0 + wave * (4095.0 - 64.0)).round() as u16;
            }
        }

        // Write minimal 16-bit uncompressed TILED RGGB DNG (tags 0x0142, 0x0143, 0x0144, 0x0145)
        let tiled_path = dir.join("tiled_frame0.dng");
        {
            let ifd_off = 8_u32;
            let num_entries = 15_u16;
            let extra_off = ifd_off + 2 + (num_entries as u32) * 12 + 4;
            let tile_offsets_off = extra_off;
            let tile_counts_off = tile_offsets_off + (num_tiles as u32) * 4;
            let be_off = tile_counts_off + (num_tiles as u32) * 4;
            let pixel_off = (be_off + 8 + 3) & !3;
            let tile_bytes = (tile_w * tile_l * 2) as u32;

            let mut buf = Vec::with_capacity(pixel_off as usize + num_tiles * tile_bytes as usize);
            buf.extend_from_slice(b"II");
            buf.extend_from_slice(&42_u16.to_le_bytes());
            buf.extend_from_slice(&ifd_off.to_le_bytes());
            buf.extend_from_slice(&num_entries.to_le_bytes());
            let push_entry = |b: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val_or_off: u32| {
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(&typ.to_le_bytes());
                b.extend_from_slice(&cnt.to_le_bytes());
                b.extend_from_slice(&val_or_off.to_le_bytes());
            };
            push_entry(&mut buf, 0x0100, 4, 1, w as u32);
            push_entry(&mut buf, 0x0101, 4, 1, h as u32);
            push_entry(&mut buf, 0x0102, 3, 1, 16);
            push_entry(&mut buf, 0x0103, 3, 1, 1);
            push_entry(&mut buf, 0x0106, 3, 1, 32803);
            push_entry(&mut buf, 0x0115, 3, 1, 1);
            push_entry(&mut buf, 0x0142, 4, 1, tile_w as u32);
            push_entry(&mut buf, 0x0143, 4, 1, tile_l as u32);
            push_entry(&mut buf, 0x0144, 4, num_tiles as u32, tile_offsets_off);
            push_entry(&mut buf, 0x0145, 4, num_tiles as u32, tile_counts_off);
            push_entry(&mut buf, 0x828D, 3, 2, 2_u32 | (2_u32 << 16));
            push_entry(&mut buf, 0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2]));
            push_entry(&mut buf, 0xC61A, 4, 1, 64);
            push_entry(&mut buf, 0xC61D, 4, 1, 4095);
            push_entry(&mut buf, 0xC62A, 10, 1, be_off);
            buf.extend_from_slice(&0_u32.to_le_bytes());
            for ti in 0..num_tiles {
                buf.extend_from_slice(&(pixel_off + (ti as u32) * tile_bytes).to_le_bytes());
            }
            for _ in 0..num_tiles {
                buf.extend_from_slice(&tile_bytes.to_le_bytes());
            }
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&1000_i32.to_le_bytes());
            while buf.len() < pixel_off as usize {
                buf.push(0);
            }
            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    for ly in 0..tile_l {
                        let y = ty * tile_l + ly;
                        for lx in 0..tile_w {
                            let x = tx * tile_w + lx;
                            buf.extend_from_slice(&expected[y * w + x].to_le_bytes());
                        }
                    }
                }
            }
            fs::write(&tiled_path, &buf).unwrap();
        }

        let fast = try_decode_uncompressed_dng_fast(&tiled_path, Some(1.0))
            .expect("tiled uncompressed 16-bit DNG must be fast-decoded");
        assert_eq!((fast.width, fast.height), (w, h));
        match &fast.data {
            CompactRawData::U16(v) => assert_eq!(v.as_slice(), expected.as_slice()),
            _ => panic!("expected U16 compact data"),
        }

        // Also test coarse-to-fine pyramid alignment on a shifted pmraw burst frame (+4px, -2px sensor shift)
        let mut shifted = vec![0_u16; w * h];
        for y in 0..h {
            for x in 0..w {
                let sx = (x as isize + 4).clamp(0, (w - 1) as isize) as usize;
                let sy = (y as isize - 2).clamp(0, (h - 1) as isize) as usize;
                shifted[y * w + x] = expected[sy * w + sx];
            }
        }
        let pm_path = dir.join("frame1.pmraw");
        let out_dng = dir.join("merged_tiled.dng");
        write_pmraw_burst_frame(&pm_path, w, h, [0, 1, 1, 2], [64.0; 4], [4095.0; 4], 1.0, &shifted).unwrap();
        let rep = merge_raw_dng_burst_with_exposures(
            &[tiled_path.as_path(), pm_path.as_path()],
            Some(&[1.0, 1.0]),
            &out_dng,
            4.0,
        );
        assert!(rep.ok, "tiled DNG + shifted pmraw merge failed: {:?}", rep.error);
        assert_eq!(rep.merged_frames, 2, "shifted frame should align cleanly via coarse-to-fine search");
        assert!(
            rep.frame_aligned_ratios.first().copied().unwrap_or(0.0) > 0.75,
            "expected high aligned_ratio on shifted frame, got {:?}",
            rep.frame_aligned_ratios
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round91_probe_uncompressed_dng_meta_eof_ifd0() {
        let dir = std::env::temp_dir().join(format!(
            "pm_eof_ifd0_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let dng_path = dir.join("eof_ifd0.dng");

        let w = 64_usize;
        let h = 48_usize;
        let pixel_bytes_len = w * h * 2;
        let pixel_off = 16_u32;
        let ifd0_off = 2_600_000_u32;

        let mut buf = vec![0u8; ifd0_off as usize];
        buf[0..2].copy_from_slice(b"II");
        buf[2..4].copy_from_slice(&42u16.to_le_bytes());
        buf[4..8].copy_from_slice(&ifd0_off.to_le_bytes());
        for i in 0..(w * h) {
            let v = (256 + (i % 2000)) as u16;
            let o = pixel_off as usize + i * 2;
            buf[o..o + 2].copy_from_slice(&v.to_le_bytes());
        }

        let n_entries: u16 = 13;
        let payload_off = ifd0_off + 2 + (n_entries as u32) * 12 + 4;
        let make_off = payload_off;
        let make_bytes = b"TestCam\0";
        let black_off = make_off + 8;
        let white_off = black_off + 32;

        let push_entry = |v: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val: u32| {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&typ.to_le_bytes());
            v.extend_from_slice(&cnt.to_le_bytes());
            v.extend_from_slice(&val.to_le_bytes());
        };
        let mut ifd = Vec::new();
        ifd.extend_from_slice(&n_entries.to_le_bytes());
        push_entry(&mut ifd, 0x0100, 4, 1, w as u32);
        push_entry(&mut ifd, 0x0101, 4, 1, h as u32);
        push_entry(&mut ifd, 0x0102, 3, 1, 16);
        push_entry(&mut ifd, 0x0103, 3, 1, 1);
        push_entry(&mut ifd, 0x0106, 3, 1, 32803);
        push_entry(&mut ifd, 0x010F, 2, make_bytes.len() as u32, make_off);
        push_entry(&mut ifd, 0x0111, 4, 1, pixel_off);
        push_entry(&mut ifd, 0x0112, 3, 1, 6);
        push_entry(&mut ifd, 0x0115, 3, 1, 1);
        push_entry(&mut ifd, 0x0117, 4, 1, pixel_bytes_len as u32);
        push_entry(&mut ifd, 0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2]));
        push_entry(&mut ifd, 0xC61A, 5, 4, black_off);
        push_entry(&mut ifd, 0xC61D, 4, 4, white_off);
        ifd.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(ifd0_off as usize + ifd.len(), payload_off as usize);
        buf.extend_from_slice(&ifd);
        buf.extend_from_slice(make_bytes);
        for _ in 0..4 {
            buf.extend_from_slice(&256u32.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
        }
        for _ in 0..4 {
            buf.extend_from_slice(&4095u32.to_le_bytes());
        }
        fs::write(&dng_path, &buf).unwrap();

        let meta = probe_uncompressed_dng_meta(&dng_path)
            .expect("seek-based probe must detect EOF-appended IFD0 past 2 MB");
        assert_eq!(meta.width, w);
        assert_eq!(meta.height, h);
        assert_eq!(meta.orientation, 6);
        assert_eq!(meta.make.as_deref(), Some("TestCam"));
        assert!((meta.black[0] - 256.0).abs() < 1e-3);
        assert!((meta.white[0] - 4095.0).abs() < 1e-3);

        let px = read_uncompressed_dng_pixels(&dng_path, &meta).expect("pixel read");
        assert_eq!(px.len(), w * h);
        assert_eq!(px[0], 256);
        assert_eq!(px[123], (256 + 123) as u16);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round91_ref_align_pyramid_and_tile32_local_motion() {
        let hw = 768_usize;
        let hh = 768_usize;
        let mut ref_l0 = vec![0.0_f32; hw * hh];
        for y in 0..hh {
            for x in 0..hw {
                let fx = x as f32 * 0.045;
                let fy = y as f32 * 0.055;
                ref_l0[y * hw + x] = (0.35 + 0.18 * fx.sin() * fy.cos() + 0.08 * ((fx + fy) * 1.7).sin())
                    .clamp(0.05, 0.85);
            }
        }
        let ref_s0 = vec![0u8; hw * hh];
        let ref_pyr = RefAlignPyramid::build(ref_l0.clone(), ref_s0, hw, hh);

        let mut alt_l0 = vec![0.35_f32; hw * hh];
        for y in 0..hh {
            for x in 0..hw {
                let sy = (y as isize - 2).clamp(0, hh as isize - 1) as usize;
                let sx = (x as isize + 2).clamp(0, hw as isize - 1) as usize;
                alt_l0[y * hw + x] = ref_l0[sy * hw + sx];
            }
        }
        for y in 300..340 {
            for x in 300..340 {
                alt_l0[y * hw + x] = 0.88;
            }
        }
        let alt_s0 = vec![0u8; hw * hh];
        let align = align_half_luma_pyramid(&ref_pyr, &alt_l0, &alt_s0, 1.0, 1e-4, 1e-4);
        assert_eq!(align.tile_size, 32, "expected tile_size=32 for >= 768 half-res");
        assert!(
            align.aligned_ratio > 0.85,
            "static background should align cleanly with tile_size=32, got {}",
            align.aligned_ratio
        );
        let mov_ty = 320 / align.tile_size;
        let mov_tx = 320 / align.tile_size;
        let mov_conf = align.confidences[mov_ty * align.tiles_x + mov_tx];
        assert!(
            mov_conf < 0.6,
            "localized moving patch tile should drop confidence, got {mov_conf}"
        );
    }
    #[test]
    fn round92_highlight_recovery_no_cyan_yellow_blotches_10bit_extreme_ev() {
        let w = 128_usize;
        let h = 128_usize;
        let black = 64.0_f32;
        let white = 1023.0_f32;
        let span = white - black;

        // Synthetic 10-bit RGGB scene:
        // - Background midtone (y < 32): textured neutral gray (for reliable alignment & gain cal)
        // - Cool daylight curtain shoulder (y in 32..64): R=0.55 (unclipped), G=1.8, B=1.5
        // - Warm sunlit countertop shoulder (y in 64..96): R=1.8, G=2.0, B=0.45 (unclipped)
        // - Brightest pure white core (y >= 96): R=8.0, G=10.0, B=6.0 (all clipped in 0-EV)
        let scene_rgb = |y: usize, x: usize| -> [f32; 3] {
            if (24..56).contains(&y) && (16..56).contains(&x) {
                // Cool daylight curtain shoulder: R=0.55 unclipped, G=1.8, B=1.5 clipped
                [0.55, 1.80, 1.50]
            } else if (24..56).contains(&y) && (72..112).contains(&x) {
                // Warm sunlit countertop shoulder: R=1.8, G=2.0 clipped, B=0.45 unclipped
                [1.80, 2.00, 0.45]
            } else if (72..112).contains(&y) && (24..104).contains(&x) {
                // Brightest pure white core (+5.5 EV): all 3 channels above black in -10EV
                [40.00, 52.00, 32.00]
            } else {
                let pat = 0.25 + 0.15 * (((x as f32) * 0.25).sin() * ((y as f32) * 0.25).cos());
                [pat, pat, pat]
            }
        };

        let make_10bit_frame = |stops: f32, drift_adu: f32, seed: u32| -> CompactRawFrame {
            let gain = 2.0_f32.powf(stops);
            let mut data = vec![0u16; w * h];
            let mut st = seed.wrapping_add(1);
            for y in 0..h {
                for x in 0..w {
                    let rgb = scene_rgb(y, x);
                    let ch = match (y % 2, x % 2) {
                        (0, 0) => 0,
                        (1, 1) => 2,
                        _ => 1,
                    };
                    // Deterministic pseudo-Gaussian read noise (~2 ADU std)
                    st = st.wrapping_mul(1664525).wrapping_add(1013904223);
                    let u1 = ((st >> 16) as f32) / 65536.0 - 0.5;
                    st = st.wrapping_mul(1664525).wrapping_add(1013904223);
                    let u2 = ((st >> 16) as f32) / 65536.0 - 0.5;
                    let noise_adu = (u1 + u2) * 3.5;
                    let raw = (black - drift_adu + (rgb[ch] / gain) * span + noise_adu)
                        .round()
                        .clamp(0.0, white);
                    data[y * w + x] = raw as u16;
                }
            }
            CompactRawFrame {
                width: w,
                height: h,
                data: CompactRawData::U16(data),
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain,
            }
        };

        // Test extreme -10EV burst (both single -10EV and stepped -5EV + -10EV)
        for &(label, evs) in &[
            ("single_-8EV", &[0.0_f32, 0.0, 8.0][..]),
            ("single_-10EV", &[0.0_f32, 0.0, 10.0][..]),
            ("stepped_-5EV_-10EV", &[0.0_f32, 0.0, 5.0, 10.0][..]),
        ] {
            let frames: Vec<CompactRawFrame> = evs
                .iter()
                .enumerate()
                .map(|(i, &st)| make_10bit_frame(st, if st >= 6.0 { 1.8 } else { 0.0 }, 100 + i as u32 * 17))
                .collect();
            let merged = merge_bayer_burst_generic(&frames, 10.0);

            // Check cool curtain shoulder (y=48, x=32..96): R must NOT collapse to 0 (no cyan blotches)
            let mut cool_r_min = f32::MAX;
            let mut cool_r_sum = 0.0_f32;
            let mut cool_g_sum = 0.0_f32;
            let mut cool_cnt = 0_usize;
            for y in (30..50).step_by(2) {
                for x in (22..50).step_by(2) {
                    let r = merged.linear_bayer[y * w + x];
                    let g = merged.linear_bayer[y * w + x + 1];
                    cool_r_min = cool_r_min.min(r);
                    cool_r_sum += r;
                    cool_g_sum += g;
                    cool_cnt += 1;
                }
            }
            let cool_r_avg = cool_r_sum / cool_cnt as f32;
            let cool_g_avg = cool_g_sum / cool_cnt as f32;
            assert!(
                cool_r_min > 0.38 && (cool_r_avg - 0.55).abs() < 0.12,
                "[{label}] cool curtain R collapsed (cyan blotch): min={cool_r_min:.3}, avg={cool_r_avg:.3}, g_avg={cool_g_avg:.3}"
            );

            // Check warm sunlit countertop shoulder (y=80, x=32..96): B must NOT collapse to 0 (no yellow blotches)
            let mut warm_b_min = f32::MAX;
            let mut warm_b_sum = 0.0_f32;
            let mut warm_g_sum = 0.0_f32;
            let mut warm_cnt = 0_usize;
            for y in (30..50).step_by(2) {
                for x in (78..106).step_by(2) {
                    let g = merged.linear_bayer[y * w + x + 1];
                    let b = merged.linear_bayer[(y + 1) * w + x + 1];
                    warm_b_min = warm_b_min.min(b);
                    warm_b_sum += b;
                    warm_g_sum += g;
                    warm_cnt += 1;
                }
            }
            let warm_b_avg = warm_b_sum / warm_cnt as f32;
            let warm_g_avg = warm_g_sum / warm_cnt as f32;
            assert!(
                warm_b_min > 0.30 && (warm_b_avg - 0.45).abs() < 0.12,
                "[{label}] warm countertop B collapsed (yellow blotch): min={warm_b_min:.3}, avg={warm_b_avg:.3}, g_avg={warm_g_avg:.3}"
            );

            // Verify -EV frame(s) were actually aligned and merged (not dropped)
            assert_eq!(
                merged.highlight_dropped, 0,
                "[{label}] -EV highlight frame should align and merge, not drop"
            );
            // Check brightest core (y=104..120, x=64): all 3 channels recovered well above 1.0
            let core_g = merged.linear_bayer[92 * w + 65];
            assert!(
                core_g > 20.0,
                "[{label}] bright core should retain HDR recovery, got g={core_g:.3}"
            );
        }
    }

    #[test]
    fn round92_highlight_minus_ev_inverse_variance_weighting() {
        let w = 96_usize;
        let h = 96_usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        // Frame 0: 0-EV clipped in bottom half (true = 3.0)
        // Frame 1: -4EV (gain=16), clean exact 3.0 / 16
        // Frame 2: -10EV (gain=1024), intentionally perturbed by +40% on highlight to verify -4EV dominates >99%
        let make_frame = |stops: f32, hi_scale: f32| -> CompactRawFrame {
            let gain = 2.0_f32.powf(stops);
            let mut data = vec![0u16; w * h];
            for y in 0..h {
                for x in 0..w {
                    let v = if y < h / 2 {
                        0.30 + 0.12 * (((x as f32) * 0.2).sin() * ((y as f32) * 0.2).cos())
                    } else {
                        3.0 * hi_scale
                    };
                    let raw = (black + (v / gain) * span).round().clamp(0.0, white);
                    data[y * w + x] = raw as u16;
                }
            }
            CompactRawFrame {
                width: w,
                height: h,
                data: CompactRawData::U16(data),
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain,
            }
        };

        let frames = vec![
            make_frame(0.0, 1.0),
            make_frame(4.0, 1.0),
            make_frame(10.0, 1.4),
        ];
        let merged = merge_bayer_burst_generic(&frames, 10.0);
        let center_hi = merged.linear_bayer[(h * 3 / 4) * w + (w / 2)];
        assert!(
            (center_hi - 3.0).abs() < 0.15,
            "unsaturated -4EV should dominate over noisy -10EV via 1/gain^2 weighting, got {center_hi:.3}"
        );
    }

    #[test]
    fn round92_probe_dng_subifd_inherits_ifd0_black_white() {
        let dir = std::env::temp_dir().join(format!(
            "pm_subifd_inherit_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let dng_path = dir.join("subifd_inherit.dng");

        let w = 32_usize;
        let h = 24_usize;
        let pixel_bytes_len = w * h * 2;

        // Build TIFF: Header (8B) + IFD0 (has BlackLevel, WhiteLevel, SubIFDs) + SubIFD (CFA without BlackLevel/WhiteLevel) + pixels
        let ifd0_off = 8_u32;
        let ifd0_entries = 3_u16;
        let subifd_off = ifd0_off + 2 + (ifd0_entries as u32) * 12 + 4;
        let sub_entries = 9_u16;
        let pixel_off = subifd_off + 2 + (sub_entries as u32) * 12 + 4;

        let push_entry = |v: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val: u32| {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&typ.to_le_bytes());
            v.extend_from_slice(&cnt.to_le_bytes());
            v.extend_from_slice(&val.to_le_bytes());
        };

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&42u16.to_le_bytes());
        buf.extend_from_slice(&ifd0_off.to_le_bytes());

        // IFD0: SubIFDs + BlackLevel (64) + WhiteLevel (1023)
        buf.extend_from_slice(&ifd0_entries.to_le_bytes());
        push_entry(&mut buf, 0x014A, 4, 1, subifd_off);
        push_entry(&mut buf, 0xC61A, 4, 1, 64);
        push_entry(&mut buf, 0xC61D, 4, 1, 1023);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), subifd_off as usize);

        // SubIFD: CFA 16-bit uncompressed, omitting BlackLevel & WhiteLevel
        buf.extend_from_slice(&sub_entries.to_le_bytes());
        push_entry(&mut buf, 0x0100, 4, 1, w as u32);
        push_entry(&mut buf, 0x0101, 4, 1, h as u32);
        push_entry(&mut buf, 0x0102, 3, 1, 16);
        push_entry(&mut buf, 0x0103, 3, 1, 1);
        push_entry(&mut buf, 0x0106, 3, 1, 32803);
        push_entry(&mut buf, 0x0111, 4, 1, pixel_off);
        push_entry(&mut buf, 0x0115, 3, 1, 1);
        push_entry(&mut buf, 0x0117, 4, 1, pixel_bytes_len as u32);
        push_entry(&mut buf, 0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2]));
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), pixel_off as usize);

        for i in 0..(w * h) {
            buf.extend_from_slice(&((64 + (i % 500)) as u16).to_le_bytes());
        }
        fs::write(&dng_path, &buf).unwrap();

        let meta = probe_uncompressed_dng_meta(&dng_path)
            .expect("SubIFD should inherit BlackLevel and WhiteLevel from IFD0");
        assert!((meta.black[0] - 64.0).abs() < 1e-3);
        assert!((meta.white[0] - 1023.0).abs() < 1e-3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compressed_ljpeg_subifd_dng_rewrites_cleanly_to_uncompressed_16bit_strip() {
        // Synthesize a minimal little-endian DNG with IFD0 (BaselineExposure + SubIFDs)
        // pointing to a Compression=7 tiled CFA SubIFD (mirroring Android 16 / Xiaomi 15 Ultra DngCreator).
        let w = 8_usize;
        let h = 6_usize;
        let mut dng: Vec<u8> = Vec::new();
        // TIFF header: "II", 42, IFD0 @ 8
        dng.extend_from_slice(b"II");
        dng.extend_from_slice(&42_u16.to_le_bytes());
        dng.extend_from_slice(&8_u32.to_le_bytes());

        // IFD0 @ 8: 2 entries -> 2 + 24 + 4 = 30 bytes -> ends at 38 -> align to 40
        let be_val_off = 40_u32; // 8 bytes SRATIONAL (0/1000)
        let subifd_off = 48_u32;
        dng.extend_from_slice(&2_u16.to_le_bytes());
        dng.extend_from_slice(&make_tiff_ifd_entry(0x014A, 4, 1, subifd_off, true));
        dng.extend_from_slice(&make_tiff_ifd_entry(0xC62A, 10, 1, be_val_off, true));
        dng.extend_from_slice(&0_u32.to_le_bytes()); // next IFD
        while dng.len() < be_val_off as usize {
            dng.push(0);
        }
        // BaselineExposure = 0 / 1000
        dng.extend_from_slice(&0_i32.to_le_bytes());
        dng.extend_from_slice(&1000_i32.to_le_bytes());
        assert_eq!(dng.len(), subifd_off as usize);

        // SubIFD @ 48: compressed (Compression=7) tiled 10-bit CFA with WhiteLevel=1023
        let mut sub_entries = vec![
            (0x0100, make_tiff_ifd_entry(0x0100, 4, 1, w as u32, true)),
            (0x0101, make_tiff_ifd_entry(0x0101, 4, 1, h as u32, true)),
            (0x0102, make_tiff_ifd_entry(0x0102, 3, 1, 10, true)),
            (0x0103, make_tiff_ifd_entry(0x0103, 3, 1, 7, true)), // Lossless JPEG
            (0x0106, make_tiff_ifd_entry(0x0106, 3, 1, 32803, true)), // CFA
            (0x0142, make_tiff_ifd_entry(0x0142, 4, 1, 4, true)), // TileWidth
            (0x0143, make_tiff_ifd_entry(0x0143, 4, 1, 6, true)), // TileLength
            (0x0144, make_tiff_ifd_entry(0x0144, 4, 1, 200, true)), // TileOffsets
            (0x0145, make_tiff_ifd_entry(0x0145, 4, 1, 16, true)), // TileByteCounts
            (0xC61D, make_tiff_ifd_entry(0xC61D, 4, 1, 1023, true)), // WhiteLevel
        ];
        sub_entries.sort_by_key(|(t, _)| *t);
        dng.extend_from_slice(&(sub_entries.len() as u16).to_le_bytes());
        for (_, e) in &sub_entries {
            dng.extend_from_slice(e);
        }
        dng.extend_from_slice(&0_u32.to_le_bytes());
        // Dummy compressed tile payload
        while dng.len() < 216 {
            dng.push(0xAA);
        }

        // Before rewrite: find_uncompressed_cfa_layout must return None
        assert!(find_uncompressed_cfa_layout(&dng, w, h).is_none());

        let (le, wl_loc, be_loc) = rewrite_compressed_base_dng_to_uncompressed(&mut dng, w, h, |y, x| {
            (y * 100 + x * 10 + 64) as u16
        })
        .expect("compressed SubIFD DNG must rewrite cleanly");
        assert!(le);
        assert!(wl_loc.is_some());
        assert_eq!(be_loc, Some(be_val_off as u64));

        // After rewrite: find_uncompressed_cfa_layout must succeed and read exact 16-bit pixels
        let layout = find_uncompressed_cfa_layout(&dng, w, h)
            .expect("rewritten DNG must be a valid uncompressed 16-bit strip CFA");
        match layout.storage {
            DngPixelStorage::Strips { offsets, byte_counts } => {
                assert_eq!(offsets.len(), 1);
                assert_eq!(byte_counts[0] as usize, w * h * 2);
                let base = offsets[0] as usize;
                for y in 0..h {
                    for x in 0..w {
                        let got = read_u16_e(&dng, base + (y * w + x) * 2, true);
                        assert_eq!(got, (y * 100 + x * 10 + 64) as u16);
                    }
                }
            }
            _ => panic!("expected single uncompressed strip storage"),
        }
    }

    #[test]
    fn test_highlight_recovery_10bit_gbrg_overshoot_no_green_yellow_blotch() {
        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = 959.0_f32;
        let mut ref_px = vec![0.0_f32; w * h];
        let mut alt_px = vec![0.0_f32; w * h];

        let actual_gain = 6.4_f32;
        for y in 0..h {
            for x in 0..w {
                let cy = y / 2;
                let cx = x / 2;
                let dx = cx as f32 - 32.0;
                let dy = cy as f32 - 32.0;
                let r2 = dx * dx + dy * dy;
                let tex = 0.08 * ((cx as f32 * 0.45).sin() * (cy as f32 * 0.45).cos());
                let g_true = if r2 < 100.0 {
                    1.60
                } else if r2 < 256.0 {
                    1.20
                } else {
                    (0.38 + tex).clamp(0.15, 0.65)
                };
                let r_true = g_true * 0.72;
                let b_true = g_true * 0.52;
                let ch_val = match (y % 2, x % 2) {
                    (0, 0) | (1, 1) => g_true,
                    (0, 1) => b_true,
                    _ => r_true,
                };
                ref_px[y * w + x] = (black[0] + ch_val.min(1.0) * span).round().clamp(0.0, 1023.0);
                alt_px[y * w + x] = (black[0] + (ch_val / actual_gain).min(1.0) * span).round().clamp(0.0, 1023.0);
            }
        }

        let frames = vec![
            RawBurstFrame {
                width: w,
                height: h,
                data: ref_px,
                black,
                white,
                exposure_product: 16.0,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: alt_px,
                black,
                white,
                exposure_product: 1.0,
            },
        ];

        let res = merge_bayer_burst_in_memory(&frames, 4.0);
        assert_eq!(res.merged_frames, 2, "minus-EV frame should align and merge");

        let oy = (32 + 13) * 2;
        let ox = 32 * 2;
        let g_out = 0.5 * (res.linear_bayer[oy * w + ox] + res.linear_bayer[(oy + 1) * w + (ox + 1)]);
        let b_out = res.linear_bayer[oy * w + (ox + 1)];
        let r_out = res.linear_bayer[(oy + 1) * w + ox];
        let rg_out = r_out / g_out.max(1e-4);
        let bg_out = b_out / g_out.max(1e-4);
        assert!(
            (rg_out - 0.72).abs() < 0.08 && (bg_out - 0.52).abs() < 0.08,
            "outer ring must stay neutral without neon-green tint: R/G={rg_out:.3} (exp 0.72), B/G={bg_out:.3} (exp 0.52), raw=[G={g_out:.3}, R={r_out:.3}, B={b_out:.3}]"
        );

        let iy = 32 * 2;
        let ix = 32 * 2;
        let g_in = 0.5 * (res.linear_bayer[iy * w + ix] + res.linear_bayer[(iy + 1) * w + (ix + 1)]);
        let b_in = res.linear_bayer[iy * w + (ix + 1)];
        let r_in = res.linear_bayer[(iy + 1) * w + ix];
        let rg_in = r_in / g_in.max(1e-4);
        let bg_in = b_in / g_in.max(1e-4);
        assert!(
            (rg_in - 0.72).abs() < 0.08 && (bg_in - 0.52).abs() < 0.08,
            "inner core must stay neutral without neon-yellow tint: R/G={rg_in:.3} (exp 0.72), B/G={bg_in:.3} (exp 0.52), raw=[G={g_in:.3}, R={r_in:.3}, B={b_in:.3}]"
        );
    }

    #[test]
    fn round97_three_underexposure_brackets_smooth_handoff_no_cliffs() {
        // Verify stepped -3 EV / -6 EV / -9 EV brackets (max 4 EV jump per bracket)
        // hand off smoothly and monotonically across a continuous 0.4x -> 220x highlight ramp.
        let w = 192_usize;
        let h = 64_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];

        let make_frame = |ev_div: f32, exp_prod: f32| -> RawBurstFrame {
            let mut px = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let tx = x as f32 / (w - 1) as f32;
                    // Exponential highlight ramp from 0.4x (unclipped in 0 EV) to ~220x (needs -9 EV)
                    let lum = 0.4 * (2.0_f32).powf(tx * 9.1);
                    let scaled = (lum / ev_div).min(1.0);
                    px[y * w + x] = (black[0] + scaled * span).round().clamp(0.0, 1023.0);
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data: px,
                black,
                white,
                exposure_product: exp_prod,
            }
        };

        let frames = vec![
            make_frame(1.0, 512.0),   // 0 EV base
            make_frame(8.0, 64.0),    // -3 EV
            make_frame(64.0, 8.0),    // -6 EV
            make_frame(512.0, 1.0),   // -9 EV
        ];
        let res = merge_bayer_burst_in_memory(&frames, 9.0);
        assert_eq!(res.merged_frames, 4, "all 4 stepped brackets should merge");

        let row = h / 2;
        let mut prev = 0.0_f32;
        let mut max_ratio_jump = 1.0_f32;
        for x in (4..(w - 4)).step_by(2) {
            let v = res.linear_bayer[row * w + x];
            if x > 4 && prev > 0.3 {
                assert!(
                    v >= prev * 0.94,
                    "3-bracket highlight ramp must stay monotonic at x={x}: prev={prev:.4}, cur={v:.4}"
                );
                let ratio = (v / prev).max(prev / v.max(1e-4));
                max_ratio_jump = max_ratio_jump.max(ratio);
            }
            prev = v;
        }
        assert!(
            prev > 120.0,
            "9 EV highlight ramp must recover deep highlights (>120x), got {prev:.2}"
        );
        assert!(
            max_ratio_jump < 1.35,
            "Stepped -3/-6/-9 EV handoff should be smooth without abrupt ratio cliffs (max_ratio_jump={max_ratio_jump:.3})"
        );
    }
}

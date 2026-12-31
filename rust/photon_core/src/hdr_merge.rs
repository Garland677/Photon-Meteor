use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

const PM_HDR_MAGIC: &[u8; 8] = b"PMHDRv1\0";
/// Round 100: Legacy 16-bit IEEE 754 floating-point linear Bayer HDR DNG (`ref_white = 1.0`, `black = 0.0`).
const PM_HDR_MAGIC_V2: &[u8; 8] = b"PMHDRv2\0";
/// Round 117: Standard Adobe DNG 1.4 32-bit IEEE 754 floating-point normalized HDR DNG
/// (`SampleFormat=3, BitsPerSample=32, BlackLevel=0, WhiteLevel=1, BaselineExposure=orig_ev + headroom`).
/// Preserves full 24+ EV (+10 EV highlights, -14+ EV shadows) at full 23-bit float precision with
/// 100% Photoshop Camera Raw / Lightroom / DNG SDK compliance and zero f16 conversion overhead.
const PM_HDR_MAGIC_V3: &[u8; 8] = b"PMHDRv3\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmHdrFormat {
    U16Linear,
    Float16Raw,
    Float32Norm,
}

/// IEEE 754 binary32 -> binary16 (round-to-nearest-even) for lossless 16-bit float HDR DNG storage.
#[inline]
pub fn f32_to_f16_bits(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        // Inf or NaN
        return if mant != 0 { sign | 0x7E00 } else { sign | 0x7C00 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7BFF; // Clamp finite overflow to max finite f16 (65504.0)
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let m = mant | 0x0080_0000;
        let shift = (14 - new_exp) as u32;
        let half = 1_u32 << (shift - 1);
        let rounded = (m + half - 1 + ((m >> shift) & 1)) >> shift;
        return sign | (rounded as u16);
    }
    let rounded_mant = mant + 0x0000_0FFF + ((mant >> 13) & 1);
    if (rounded_mant & 0x0080_0000) != 0 {
        let e2 = new_exp + 1;
        if e2 >= 31 {
            return sign | 0x7BFF;
        }
        return sign | ((e2 as u16) << 10);
    }
    sign | ((new_exp as u16) << 10) | ((rounded_mant >> 13) as u16)
}

/// IEEE 754 binary16 -> binary32 conversion for fast `PMHDRv2` float DNG decoding.
#[inline]
pub fn f16_bits_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1F) as u32;
    let mant = (h & 0x03FF) as u32;
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal f16
        let mut m = mant;
        let mut e = -14_i32;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03FF;
        let f_exp = ((e + 127) as u32) << 23;
        return f32::from_bits(sign | f_exp | (m << 13));
    }
    if exp == 31 {
        let f_mant = if mant != 0 { (mant << 13) | 0x0040_0000 } else { 0 };
        return f32::from_bits(sign | 0x7F80_0000 | f_mant);
    }
    let f_exp = (exp + 112) << 23;
    f32::from_bits(sign | f_exp | (mant << 13))
}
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
    /// Round 204: Full-image linear Bayer SNR (dB) measured on the post-merge Bayer buffer.
    #[serde(default)]
    pub post_merge_snr_db: f32,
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
    /// Round 110 diagnostic: count of dark/collapsed highlight pixels surrounded by >= 3.5x HDR neighbors.
    #[serde(default)]
    pub highlight_black_hole_px: usize,
    /// Round 110 diagnostic: mean relative |Gr - Gb| zipper score across bright highlight cells (>= 1.2).
    #[serde(default)]
    pub highlight_zipper_score: f32,
    /// Round 110 diagnostic: count of bright highlight 2x2 cells with strong raw magenta overshoot.
    #[serde(default)]
    pub highlight_magenta_cells: usize,
    /// Round 110 diagnostic: total hot pixels suppressed across input frames and finalization.
    #[serde(default)]
    pub hot_pixel_suppressed_total: usize,
    /// Round 111 diagnostic: max estimated per-channel dynamic black-level drift (in DN) across -EV frames.
    #[serde(default)]
    pub alt_black_offset_max_dn: f32,
    /// Round 190 diagnostics: resolution, GainMap application status, and fine-grained stage timing.
    #[serde(default)]
    pub width: usize,
    #[serde(default)]
    pub height: usize,
    #[serde(default)]
    pub tile_size: usize,
    #[serde(default)]
    pub use_smooth: bool,
    #[serde(default)]
    pub stream_mode: bool,
    #[serde(default)]
    pub lucky_ref_ms: u64,
    #[serde(default)]
    pub gain_map_applied: bool,
    #[serde(default)]
    pub gain_map_max: f32,
    #[serde(default)]
    pub gain_map_cap: f32,
    #[serde(default)]
    pub gain_map_ms: u64,
    #[serde(default)]
    pub hl_roi_count: usize,
    #[serde(default)]
    pub hl_roi_ms: u64,
    pub error: Option<String>,
}

impl HdrMergeReport {
    pub(crate) fn failure(input_frames: usize, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            input_frames,
            merged_frames: 0,
            dropped_frames: 0,
            headroom_stops: 0.0,
            frame_aligned_ratios: Vec::new(),
            ref_noise_std: 0.0,
            merged_noise_std: 0.0,
            post_merge_snr_db: 99.0,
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
            highlight_black_hole_px: 0,
            highlight_zipper_score: 0.0,
            highlight_magenta_cells: 0,
            hot_pixel_suppressed_total: 0,
            alt_black_offset_max_dn: 0.0,
            width: 0,
            height: 0,
            tile_size: 0,
            use_smooth: false,
            stream_mode: false,
            lucky_ref_ms: 0,
            gain_map_applied: false,
            gain_map_max: 1.0,
            gain_map_cap: 1.0,
            gain_map_ms: 0,
            hl_roi_count: 0,
            hl_roi_ms: 0,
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
    fn with_norm_black_offset(mut self, offset_norm: [f32; 4]) -> Self {
        for c in 0..4 {
            if offset_norm[c].abs() > 1e-7 && self.inv_span[c] > 1e-9 {
                self.black[c] += offset_norm[c] / self.inv_span[c];
            }
        }
        self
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

    #[inline(always)]
    fn catmull_rom_4(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
        let t2 = t * t;
        let t3 = t2 * t;
        0.5 * ((2.0 * p1)
            + (-p0 + p2) * t
            + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
            + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
    }

    /// Clamped 4x4 Catmull-Rom bicubic interpolation on a Bayer same-CFA subplane.
    /// Preserves sharp high-frequency edges without 2x2 bilinear low-pass blur, while
    /// clamping to the central 2x2 `[min, max]` interval to guarantee zero overshoot/ringing.
    /// Returns `Some((interpolated_value, max_of_central_2x2))`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn sample_subplane_catmull_rom(
        &self,
        spy_f: f32,
        spx_f: f32,
        oy: usize,
        ox: usize,
        sub_idx: usize,
        sh: usize,
        sw: usize,
        h: usize,
        w: usize,
    ) -> Option<(f32, f32)> {
        if spy_f < 0.0 || spx_f < 0.0 || sh == 0 || sw == 0 {
            return None;
        }
        let spy0 = spy_f.floor() as isize;
        let spx0 = spx_f.floor() as isize;
        if (spy0 as usize) >= sh || (spx0 as usize) >= sw {
            return None;
        }
        let fy = spy_f - spy0 as f32;
        let fx = spx_f - spx0 as f32;
        let max_sy = (sh - 1) as isize;
        let max_sx = (sw - 1) as isize;
        if fy.abs() < 1e-3 && fx.abs() < 1e-3 {
            let ry = (spy0 as usize) * 2 + oy;
            let rx = (spx0 as usize) * 2 + ox;
            if ry >= h || rx >= w {
                return None;
            }
            let v = self.sample_norm(ry, rx, sub_idx);
            return Some((v, v));
        }

        let ys = [
            ((spy0 - 1).clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
            (spy0.clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
            ((spy0 + 1).clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
            ((spy0 + 2).clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
        ];
        let xs = [
            ((spx0 - 1).clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
            (spx0.clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
            ((spx0 + 1).clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
            ((spx0 + 2).clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
        ];

        let mut rows = [0.0_f32; 4];
        let mut s00 = 0.0_f32;
        let mut s01 = 0.0_f32;
        let mut s10 = 0.0_f32;
        let mut s11 = 0.0_f32;
        for r in 0..4 {
            let ry = ys[r];
            let p0 = self.sample_norm(ry, xs[0], sub_idx);
            let p1 = self.sample_norm(ry, xs[1], sub_idx);
            let p2 = self.sample_norm(ry, xs[2], sub_idx);
            let p3 = self.sample_norm(ry, xs[3], sub_idx);
            if r == 1 {
                s00 = p1;
                s01 = p2;
            } else if r == 2 {
                s10 = p1;
                s11 = p2;
            }
            rows[r] = Self::catmull_rom_4(p0, p1, p2, p3, fx);
        }
        let c_min = s00.min(s01).min(s10).min(s11);
        let c_max = s00.max(s01).max(s10).max(s11);
        let bi = (1.0 - fy) * ((1.0 - fx) * s00 + fx * s01)
            + fy * ((1.0 - fx) * s10 + fx * s11);
        // Smoothly engage sharpening Catmull-Rom above the deep read-noise floor so
        // pure dark read-noise spikes are never amplified while real texture/highlights stay crisp.
        let cr_w = smoothstep(0.025, 0.060, c_max);
        let val = if cr_w <= 1e-4 {
            bi
        } else {
            let cr = Self::catmull_rom_4(rows[0], rows[1], rows[2], rows[3], fy).clamp(c_min, c_max);
            bi * (1.0 - cr_w) + cr * cr_w
        };
        Some((val, c_max))
    }

    /// Round 171: 2x2 Bayer-coupled Catmull-Rom sampler for Stage-2 highlight ROI fusion.
    /// Computes a single shared `cr_w` across all 4 Bayer subplanes from the 2x2 cell's peak,
    /// clamps intermediate horizontal rows to prevent 2D negative-lobe compounding, and smoothly
    /// falls back to bilinear on steep HDR cliffs or cubic undershoot/overshoot so WB-scaled
    /// G vs R/B channels can never split kernels and create magenta edge bands or G holes.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sample_cell_catmull_rom_coupled(
        &self,
        spy_f: f32,
        spx_f: f32,
        sh: usize,
        sw: usize,
        h: usize,
        w: usize,
    ) -> Option<[f32; 4]> {
        if spy_f < 0.0 || spx_f < 0.0 || sh == 0 || sw == 0 {
            return None;
        }
        let spy0 = spy_f.floor() as isize;
        let spx0 = spx_f.floor() as isize;
        if (spy0 as usize) >= sh || (spx0 as usize) >= sw {
            return None;
        }
        let fy = spy_f - spy0 as f32;
        let fx = spx_f - spx0 as f32;
        let max_sy = (sh - 1) as isize;
        let max_sx = (sw - 1) as isize;

        if fy.abs() < 1e-3 && fx.abs() < 1e-3 {
            let mut out = [0.0_f32; 4];
            for sub in 0..4_usize {
                let ry = (spy0 as usize) * 2 + sub / 2;
                let rx = (spx0 as usize) * 2 + sub % 2;
                if ry >= h || rx >= w {
                    return None;
                }
                out[sub] = self.sample_norm(ry, rx, sub);
            }
            return Some(out);
        }

        let mut bi_vals = [0.0_f32; 4];
        let mut cr_vals = [0.0_f32; 4];
        let mut cell_c_max = 0.0_f32;
        let mut cell_max_ratio = 1.0_f32;
        let mut cell_max_overshoot = 0.0_f32;

        for sub in 0..4_usize {
            let oy = sub / 2;
            let ox = sub % 2;
            let ys = [
                ((spy0 - 1).clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
                (spy0.clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
                ((spy0 + 1).clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
                ((spy0 + 2).clamp(0, max_sy) as usize * 2 + oy).min(h.saturating_sub(1)),
            ];
            let xs = [
                ((spx0 - 1).clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
                (spx0.clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
                ((spx0 + 1).clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
                ((spx0 + 2).clamp(0, max_sx) as usize * 2 + ox).min(w.saturating_sub(1)),
            ];

            let mut rows = [0.0_f32; 4];
            let mut s00 = 0.0_f32;
            let mut s01 = 0.0_f32;
            let mut s10 = 0.0_f32;
            let mut s11 = 0.0_f32;
            let mut sub_overshoot = 0.0_f32;
            for r in 0..4 {
                let ry = ys[r];
                let p0 = self.sample_norm(ry, xs[0], sub);
                let p1 = self.sample_norm(ry, xs[1], sub);
                let p2 = self.sample_norm(ry, xs[2], sub);
                let p3 = self.sample_norm(ry, xs[3], sub);
                let r_min = p1.min(p2);
                let r_max = p1.max(p2);
                let row_raw = Self::catmull_rom_4(p0, p1, p2, p3, fx);
                if r == 1 || r == 2 {
                    let h_ov = (r_min - row_raw).max(row_raw - r_max).max(0.0) / r_max.max(1e-4);
                    if h_ov > sub_overshoot {
                        sub_overshoot = h_ov;
                    }
                }
                if r == 1 {
                    s00 = p1;
                    s01 = p2;
                } else if r == 2 {
                    s10 = p1;
                    s11 = p2;
                }
                rows[r] = row_raw.clamp(r_min, r_max);
            }
            let c_min = s00.min(s01).min(s10).min(s11);
            let c_max = s00.max(s01).max(s10).max(s11);
            let bi = (1.0 - fy) * ((1.0 - fx) * s00 + fx * s01)
                + fy * ((1.0 - fx) * s10 + fx * s11);
            let cr_raw = Self::catmull_rom_4(rows[0], rows[1], rows[2], rows[3], fy);
            let v_ov = (c_min - cr_raw).max(cr_raw - c_max).max(0.0) / c_max.max(1e-4);
            if v_ov > sub_overshoot {
                sub_overshoot = v_ov;
            }
            bi_vals[sub] = bi;
            cr_vals[sub] = cr_raw.clamp(c_min, c_max);
            if c_max > cell_c_max {
                cell_c_max = c_max;
            }
            let ratio = c_max / c_min.max(1e-4);
            if ratio > cell_max_ratio {
                cell_max_ratio = ratio;
            }
            if sub_overshoot > cell_max_overshoot {
                cell_max_overshoot = sub_overshoot;
            }
        }

        let base_cr_w = smoothstep(0.025, 0.060, cell_c_max);
        let cliff_damp = 1.0 - smoothstep(8.0, 14.0, cell_max_ratio);
        let overshoot_damp = 1.0 - smoothstep(0.05, 0.25, cell_max_overshoot);
        let cr_w = base_cr_w * cliff_damp * overshoot_damp;
        let mut out = [0.0_f32; 4];
        if cr_w <= 1e-4 {
            out = bi_vals;
        } else {
            for sub in 0..4_usize {
                out[sub] = bi_vals[sub] * (1.0 - cr_w) + cr_vals[sub] * cr_w;
            }
        }
        Some(out)
    }

    #[inline(always)]
    fn catmull_rom_weights(t: f32) -> [f32; 4] {
        let t2 = t * t;
        let t3 = t2 * t;
        [
            0.5 * (-t + 2.0 * t2 - t3),
            0.5 * (2.0 - 5.0 * t2 + 3.0 * t3),
            0.5 * (t + 4.0 * t2 - 3.0 * t3),
            0.5 * (-t2 + t3),
        ]
    }

    /// Round 114: Fast 2x2 bilinear subplane sampler for auxiliary Bayer channel peak checks.
    #[inline(always)]
    #[allow(dead_code, clippy::too_many_arguments)]
    fn sample_subplane_bilinear(
        &self,
        spy_f: f32,
        spx_f: f32,
        oy: usize,
        ox: usize,
        sub_idx: usize,
        sh: usize,
        sw: usize,
        h: usize,
        w: usize,
    ) -> Option<f32> {
        if spy_f < 0.0 || spx_f < 0.0 || sh == 0 || sw == 0 {
            return None;
        }
        let spy0 = spy_f.floor() as isize;
        let spx0 = spx_f.floor() as isize;
        if (spy0 as usize) >= sh || (spx0 as usize) >= sw {
            return None;
        }
        let fy = spy_f - spy0 as f32;
        let fx = spx_f - spx0 as f32;
        let max_sy = (sh - 1) as isize;
        let max_sx = (sw - 1) as isize;
        let y0 = ((spy0 as usize) * 2 + oy).min(h.saturating_sub(1));
        let y1 = (((spy0 + 1).min(max_sy) as usize) * 2 + oy).min(h.saturating_sub(1));
        let x0 = ((spx0 as usize) * 2 + ox).min(w.saturating_sub(1));
        let x1 = (((spx0 + 1).min(max_sx) as usize) * 2 + ox).min(w.saturating_sub(1));
        let s00 = self.sample_norm(y0, x0, sub_idx);
        let s01 = self.sample_norm(y0, x1, sub_idx);
        let s10 = self.sample_norm(y1, x0, sub_idx);
        let s11 = self.sample_norm(y1, x1, sub_idx);
        Some((1.0 - fy) * ((1.0 - fx) * s00 + fx * s01) + fy * ((1.0 - fx) * s10 + fx * s11))
    }

    /// Round 114: Block-level separable 11x11 Catmull-Rom (or 9x9 bilinear for deep-dark blocks)
    /// for 8x8 WOLA blocks with constant subpixel shift (dy_f, dx_f). Reduces memory reads by ~8.5x
    /// (121 vs 1024) and hoists FastRawData dispatch + bounds checks outside the 64-pixel loop,
    /// while remaining mathematically equivalent to per-pixel sample_subplane_catmull_rom.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn load_block_8x8_subpx_raw(
        &self,
        by: usize,
        bx: usize,
        dy_f: f32,
        dx_f: f32,
        oy: usize,
        ox: usize,
        sub_idx: usize,
        sh: usize,
        sw: usize,
        h: usize,
        w: usize,
        emp_g: f32,
        ref_blk: &[f32; 64],
        alt_blk: &mut [f32; 64],
        alt_peak_blk: &mut [f32; 64],
        dark_bilinear_only: bool,
    ) {
        let spy_base_f = by as f32 + dy_f;
        let spx_base_f = bx as f32 + dx_f;
        let spy0 = spy_base_f.floor() as isize;
        let spx0 = spx_base_f.floor() as isize;
        let fy = spy_base_f - spy0 as f32;
        let fx = spx_base_f - spx0 as f32;

        let y_min = spy0 - 1;
        let y_max = spy0 + 9;
        let x_min = spx0 - 1;
        let x_max = spx0 + 9;
        let interior = y_min >= 0
            && x_min >= 0
            && (y_max as usize) < sh
            && (x_max as usize) < sw
            && {
                let ry_min = (y_min as usize) * 2 + oy;
                let ry_max = (y_max as usize) * 2 + oy;
                let rx_max = (x_max as usize) * 2 + ox;
                ry_min >= self.y_start
                    && ry_max < self.y_start + self.band_h
                    && ry_max < h
                    && rx_max < w
            };

        if !interior {
            for dy in 0..8 {
                let spy_f = (by + dy) as f32 + dy_f;
                for dx in 0..8 {
                    let spx_f = (bx + dx) as f32 + dx_f;
                    let idx = dy * 8 + dx;
                    if let Some((vn, c_max)) =
                        self.sample_subplane_catmull_rom(spy_f, spx_f, oy, ox, sub_idx, sh, sw, h, w)
                    {
                        alt_blk[idx] = vn * emp_g;
                        if c_max > alt_peak_blk[idx] {
                            alt_peak_blk[idx] = c_max;
                        }
                    } else {
                        alt_blk[idx] = ref_blk[idx];
                        alt_peak_blk[idx] = 2.0;
                    }
                }
            }
            return;
        }

        let blk = self.black[sub_idx];
        let inv = self.inv_span[sub_idx];
        let stride_w = self.width;
        let ry0_base = (y_min as usize) * 2 + oy - self.y_start;
        let rx0_base = (x_min as usize) * 2 + ox;

        if dark_bilinear_only {
            let mut p9 = [0.0_f32; 81];
            let ry_start = ry0_base + 2;
            let rx_start = rx0_base + 2;
            match self.data {
                FastRawData::U16(s) => {
                    for r in 0..9 {
                        let row_off = (ry_start + r * 2) * stride_w + rx_start;
                        let dst_off = r * 9;
                        for c in 0..9 {
                            p9[dst_off + c] = (s[row_off + c * 2] as f32 - blk) * inv;
                        }
                    }
                }
                FastRawData::F32(s) => {
                    for r in 0..9 {
                        let row_off = (ry_start + r * 2) * stride_w + rx_start;
                        let dst_off = r * 9;
                        for c in 0..9 {
                            p9[dst_off + c] = (s[row_off + c * 2] - blk) * inv;
                        }
                    }
                }
            }
            let omfx = 1.0 - fx;
            let omfy = 1.0 - fy;
            for dy in 0..8 {
                let r0 = dy * 9;
                let r1 = r0 + 9;
                for dx in 0..8 {
                    let s00 = p9[r0 + dx];
                    let s01 = p9[r0 + dx + 1];
                    let s10 = p9[r1 + dx];
                    let s11 = p9[r1 + dx + 1];
                    let c_max = s00.max(s01).max(s10).max(s11);
                    let idx = dy * 8 + dx;
                    let bi = omfy * (omfx * s00 + fx * s01) + fy * (omfx * s10 + fx * s11);
                    alt_blk[idx] = bi * emp_g;
                    if c_max > alt_peak_blk[idx] {
                        alt_peak_blk[idx] = c_max;
                    }
                }
            }
            return;
        }

        let mut p11 = [0.0_f32; 121];
        match self.data {
            FastRawData::U16(s) => {
                for r in 0..11 {
                    let row_off = (ry0_base + r * 2) * stride_w + rx0_base;
                    let dst_off = r * 11;
                    for c in 0..11 {
                        p11[dst_off + c] = (s[row_off + c * 2] as f32 - blk) * inv;
                    }
                }
            }
            FastRawData::F32(s) => {
                for r in 0..11 {
                    let row_off = (ry0_base + r * 2) * stride_w + rx0_base;
                    let dst_off = r * 11;
                    for c in 0..11 {
                        p11[dst_off + c] = (s[row_off + c * 2] - blk) * inv;
                    }
                }
            }
        }

        let wx = Self::catmull_rom_weights(fx);
        let wy = Self::catmull_rom_weights(fy);
        let omfx = 1.0 - fx;
        let omfy = 1.0 - fy;

        let mut h_rows = [0.0_f32; 88];
        for r in 0..11 {
            let src_r = r * 11;
            let dst_r = r * 8;
            for dx in 0..8 {
                h_rows[dst_r + dx] = wx[0] * p11[src_r + dx]
                    + wx[1] * p11[src_r + dx + 1]
                    + wx[2] * p11[src_r + dx + 2]
                    + wx[3] * p11[src_r + dx + 3];
            }
        }

        for dy in 0..8 {
            let p_r1 = (dy + 1) * 11;
            let p_r2 = (dy + 2) * 11;
            let h_r0 = dy * 8;
            let h_r1 = (dy + 1) * 8;
            let h_r2 = (dy + 2) * 8;
            let h_r3 = (dy + 3) * 8;
            for dx in 0..8 {
                let s00 = p11[p_r1 + dx + 1];
                let s01 = p11[p_r1 + dx + 2];
                let s10 = p11[p_r2 + dx + 1];
                let s11 = p11[p_r2 + dx + 2];
                let c_max = s00.max(s01).max(s10).max(s11);
                let idx = dy * 8 + dx;
                let bi = omfy * (omfx * s00 + fx * s01) + fy * (omfx * s10 + fx * s11);
                let cr_w = smoothstep(0.025, 0.060, c_max);
                let vn = if cr_w <= 1e-4 {
                    bi
                } else {
                    let c_min = s00.min(s01).min(s10).min(s11);
                    let cr = (wy[0] * h_rows[h_r0 + dx]
                        + wy[1] * h_rows[h_r1 + dx]
                        + wy[2] * h_rows[h_r2 + dx]
                        + wy[3] * h_rows[h_r3 + dx])
                        .clamp(c_min, c_max);
                    bi * (1.0 - cr_w) + cr * cr_w
                };
                alt_blk[idx] = vn * emp_g;
                if c_max > alt_peak_blk[idx] {
                    alt_peak_blk[idx] = c_max;
                }
            }
        }
    }

    /// Round 114 / Round 163: Block-level integer-shift 8x8 loader writing raw peak into alt_peak_blk
    /// so all 4 Bayer subplanes share a unified soft-saturation ramp (zero intra-block cliff/ringing).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn load_block_8x8_int_raw(
        &self,
        by: usize,
        bx: usize,
        dy_h: isize,
        dx_h: isize,
        oy: usize,
        ox: usize,
        sub_idx: usize,
        h: usize,
        w: usize,
        emp_g: f32,
        ref_blk: &[f32; 64],
        alt_blk: &mut [f32; 64],
        alt_peak_blk: &mut [f32; 64],
    ) {
        let sy0 = (by * 2 + oy) as isize + dy_h * 2;
        let sx0 = (bx * 2 + ox) as isize + dx_h * 2;
        let sy7 = sy0 + 14;
        let sx7 = sx0 + 14;
        let interior = sy0 >= self.y_start as isize
            && sx0 >= 0
            && (sy7 as usize) < self.y_start + self.band_h
            && (sy7 as usize) < h
            && (sx7 as usize) < w;

        if !interior {
            for dy in 0..8 {
                let sy = sy0 + (dy as isize) * 2;
                for dx in 0..8 {
                    let sx = sx0 + (dx as isize) * 2;
                    let idx = dy * 8 + dx;
                    if sy < 0 || sy >= h as isize || sx < 0 || sx >= w as isize {
                        alt_blk[idx] = ref_blk[idx];
                        alt_peak_blk[idx] = 2.0;
                        continue;
                    }
                    let vn = self.sample_norm(sy as usize, sx as usize, sub_idx);
                    alt_blk[idx] = vn * emp_g;
                    if vn > alt_peak_blk[idx] {
                        alt_peak_blk[idx] = vn;
                    }
                }
            }
            return;
        }

        let blk = self.black[sub_idx];
        let inv = self.inv_span[sub_idx];
        let stride_w = self.width;
        let ry0 = (sy0 as usize) - self.y_start;
        let rx0 = sx0 as usize;
        match self.data {
            FastRawData::U16(s) => {
                for dy in 0..8 {
                    let row_off = (ry0 + dy * 2) * stride_w + rx0;
                    let dst_off = dy * 8;
                    for dx in 0..8 {
                        let vn = (s[row_off + dx * 2] as f32 - blk) * inv;
                        let idx = dst_off + dx;
                        alt_blk[idx] = vn * emp_g;
                        if vn > alt_peak_blk[idx] {
                            alt_peak_blk[idx] = vn;
                        }
                    }
                }
            }
            FastRawData::F32(s) => {
                for dy in 0..8 {
                    let row_off = (ry0 + dy * 2) * stride_w + rx0;
                    let dst_off = dy * 8;
                    for dx in 0..8 {
                        let vn = (s[row_off + dx * 2] - blk) * inv;
                        let idx = dst_off + dx;
                        alt_blk[idx] = vn * emp_g;
                        if vn > alt_peak_blk[idx] {
                            alt_peak_blk[idx] = vn;
                        }
                    }
                }
            }
        }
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
/// Optional per-frame Camera2 hardware metadata forwarded into HDR burst merge (Round 189).
#[derive(Debug, Clone, Default)]
pub struct HdrBurstExtraMeta {
    pub dynamic_white_levels: Option<Vec<Option<u32>>>,
    pub noise_profiles: Option<Vec<Option<Vec<[f64; 2]>>>>,
    pub ois_shifts_px: Option<Vec<Option<[f32; 2]>>>,
    pub rolling_shutter_skew_ns: Option<Vec<Option<i64>>>,
}

impl HdrBurstExtraMeta {
    pub fn dynamic_white_level(&self, idx: usize) -> Option<f32> {
        self.dynamic_white_levels
            .as_ref()
            .and_then(|v| v.get(idx))
            .and_then(|o| *o)
            .filter(|&wl| wl > 255 && wl <= 65535)
            .map(|wl| wl as f32)
    }

    pub fn noise_profile_pairs(&self, idx: usize) -> Option<Vec<(f64, f64)>> {
        let pairs = self
            .noise_profiles
            .as_ref()
            .and_then(|v| v.get(idx))
            .and_then(|o| o.as_ref())?;
        let out: Vec<(f64, f64)> = pairs
            .iter()
            .filter(|p| p[0].is_finite() && p[1].is_finite() && p[0] >= 0.0 && p[1] >= 0.0)
            .map(|p| (p[0], p[1]))
            .collect();
        if out.is_empty() { None } else { Some(out) }
    }

    pub fn ois_shift_px(&self, idx: usize) -> Option<[f32; 2]> {
        self.ois_shifts_px
            .as_ref()
            .and_then(|v| v.get(idx))
            .and_then(|o| *o)
            .filter(|s| s[0].is_finite() && s[1].is_finite() && s[0].abs() <= 64.0 && s[1].abs() <= 64.0)
    }

    pub fn is_slow_rolling_shutter(&self, idx: usize) -> bool {
        self.rolling_shutter_skew_ns
            .as_ref()
            .and_then(|v| v.get(idx))
            .and_then(|o| *o)
            .is_some_and(|ns| ns > 15_000_000)
    }
}

/// Round 191: Unified alternate-frame read-noise estimator across all HDR alignment/fusion branches.
/// Prefers Camera2 `SENSOR_NOISE_PROFILE` (skipping redundant full-frame Bayer noise scans on `-EV`
/// frames) and falls back cleanly to `fallback_est` when unavailable. Strictly for noise estimation
/// / fusion gating — NEVER for pixel denoising.
#[inline]
fn resolve_alt_noise_std<F: FnOnce() -> f32>(
    extra_meta: Option<&HdrBurstExtraMeta>,
    idx: usize,
    effective_gain_to_ref: f32,
    fallback_est: F,
) -> f32 {
    if effective_gain_to_ref <= 1.05 {
        return 0.0;
    }
    extra_meta
        .and_then(|em| em.noise_profile_pairs(idx))
        .and_then(|np| {
            let m = crate::dng_opcodes::DngCameraMetadata {
                noise_profile: np,
                ..Default::default()
            };
            m.max_read_noise_std()
        })
        .unwrap_or_else(fallback_est)
}

/// Round 191: Applies rolling-shutter confidence tightening (`skew > 15 ms`) consistently across
/// all HDR fusion branches (fusion weight gating only; zero blurring or denoising).
#[inline]
fn apply_rolling_shutter_confidence_gate(
    fusion_confs: &mut [f32],
    extra_meta: Option<&HdrBurstExtraMeta>,
    idx: usize,
) {
    if extra_meta.is_some_and(|em| em.is_slow_rolling_shutter(idx)) {
        for c in fusion_confs.iter_mut() {
            if *c < 0.99 {
                *c *= 0.88;
            }
        }
    }
}

fn preprocess_compact_frame_camera_api(
    frame: &mut CompactRawFrame,
    path: &Path,
    idx: usize,
    extra_meta: Option<&HdrBurstExtraMeta>,
    run_heuristic_hp: bool,
    apply_gain_map: bool,
) -> (usize, bool, crate::dng_opcodes::DngCameraMetadata) {
    let mut dng_meta = crate::dng_opcodes::parse_dng_camera_metadata_from_path(path);
    if let Some(em) = extra_meta {
        if let Some(dyn_wl) = em.dynamic_white_level(idx) {
            frame.white = [dyn_wl; 4];
        }
        if let Some(np) = em.noise_profile_pairs(idx) {
            dng_meta.noise_profile = np;
        }
    }
    let hw_fixed = match &mut frame.data {
        CompactRawData::F32(v) => crate::dng_opcodes::apply_dng_bad_pixel_opcodes(v, frame.width, frame.height, &dng_meta),
        CompactRawData::U16(v) => crate::dng_opcodes::apply_dng_bad_pixel_opcodes_u16(v, frame.width, frame.height, &dng_meta),
    };
    let heur_fixed = if run_heuristic_hp {
        suppress_compact_frame_hot_pixels_with_hints(
            frame,
            dng_meta.has_hw_bad_pixel_map(),
            dng_meta.max_read_noise_std(),
        )
    } else {
        0
    };
    let applied_gm = if apply_gain_map && dng_meta.has_active_gain_maps() {
        match &mut frame.data {
            CompactRawData::F32(v) => crate::dng_opcodes::apply_bayer_gain_maps(
                v,
                frame.width,
                frame.height,
                frame.black,
                frame.white,
                &dng_meta,
            ),
            CompactRawData::U16(v) => crate::dng_opcodes::apply_bayer_gain_maps_u16(
                v,
                frame.width,
                frame.height,
                frame.black,
                frame.white,
                &dng_meta,
            ),
        }
    } else {
        false
    };
    (hw_fixed + heur_fixed, applied_gm, dng_meta)
}

/// Round 190: Applies dynamic white level, shared Frame-0 hardware bad-pixel opcodes, and
/// noise-aware hot-pixel suppression to a `.pmraw` sidecar frame without applying `GainMap`
/// (which is applied once post-merge in Float32 HDR space so all burst frames stay in identical domain).
fn preprocess_pmraw_frame_camera_api(
    frame: &mut CompactRawFrame,
    idx: usize,
    base_dng_meta: &crate::dng_opcodes::DngCameraMetadata,
    extra_meta: Option<&HdrBurstExtraMeta>,
    run_heuristic_hp: bool,
) -> usize {
    if let Some(em) = extra_meta {
        if let Some(dyn_wl) = em.dynamic_white_level(idx) {
            frame.white = [dyn_wl; 4];
        }
    }
    let hw_fixed = if base_dng_meta.has_hw_bad_pixel_map() {
        match &mut frame.data {
            CompactRawData::F32(v) => crate::dng_opcodes::apply_dng_bad_pixel_opcodes(v, frame.width, frame.height, base_dng_meta),
            CompactRawData::U16(v) => crate::dng_opcodes::apply_dng_bad_pixel_opcodes_u16(v, frame.width, frame.height, base_dng_meta),
        }
    } else {
        0
    };
    let heur_fixed = if run_heuristic_hp {
        suppress_compact_frame_hot_pixels_with_hints(
            frame,
            base_dng_meta.has_hw_bad_pixel_map(),
            base_dng_meta.max_read_noise_std(),
        )
    } else {
        0
    };
    hw_fixed + heur_fixed
}

fn suppress_compact_frame_hot_pixels_with_hints(
    frame: &mut CompactRawFrame,
    has_hw_bad_pixel_map: bool,
    max_read_noise_std: Option<f32>,
) -> usize {
    let w = frame.width;
    let h = frame.height;
    if w < 5 || h < 5 {
        return 0;
    }
    let blk_avg = (frame.black[0] + frame.black[1] + frame.black[2] + frame.black[3]) * 0.25;
    let wht_avg = (frame.white[0] + frame.white[1] + frame.white[2] + frame.white[3]) * 0.25;
    match &mut frame.data {
        CompactRawData::F32(v) => {
            let dyn_range = (wht_avg - blk_avg).max(1.0);
            crate::decode::suppress_bayer_hot_pixels_with_hints(
                v,
                w,
                h,
                0,
                0,
                w,
                h,
                blk_avg,
                wht_avg,
                dyn_range * 0.85,
                has_hw_bad_pixel_map,
                max_read_noise_std,
            )
        }
        CompactRawData::U16(v) => suppress_u16_hot_pixels_band(v, w, h, frame.black, frame.white),
    }
}

#[allow(dead_code)]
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
            let dyn_range = (wht_avg - blk_avg).max(1.0);
            crate::decode::suppress_bayer_hot_pixels_capped(
                v,
                w,
                h,
                0,
                0,
                w,
                h,
                blk_avg,
                wht_avg,
                dyn_range * 0.85,
            )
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
    pub post_merge_snr_db: f32,
    pub empirical_gain_ratios: Vec<f32>,
    pub highlight_dropped: usize,
    pub shadow_dropped: usize,
    pub base_partial_frames: usize,
    pub highlight_black_hole_px: usize,
    pub highlight_zipper_score: f32,
    pub highlight_magenta_cells: usize,
    pub hot_pixel_suppressed_final: usize,
    pub alt_black_offset_max_dn: f32,
}

/// Reads the optional 16-byte `PMHDRv1\0` (u16), `PMHDRv2\0` (f16), or `PMHDRv3\0` (f32 norm) footer.
/// Returns `Some((headroom_stops, format))` when present and finite in `0.0..=16.0`.
pub fn read_pm_hdr_format(path: &Path) -> Option<(f32, PmHdrFormat)> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 16 {
        return None;
    }
    f.seek(SeekFrom::End(-16)).ok()?;
    let mut tail = [0u8; 16];
    f.read_exact(&mut tail).ok()?;
    let fmt = if &tail[0..8] == PM_HDR_MAGIC_V3 {
        PmHdrFormat::Float32Norm
    } else if &tail[0..8] == PM_HDR_MAGIC_V2 {
        PmHdrFormat::Float16Raw
    } else if &tail[0..8] == PM_HDR_MAGIC {
        PmHdrFormat::U16Linear
    } else {
        return None;
    };
    let stops = f32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]);
    if stops.is_finite() && (0.0..=24.0).contains(&stops) {
        Some((stops, fmt))
    } else {
        None
    }
}

/// Reads the optional 16-byte `PMHDRv1\0` / `PMHDRv2\0` / `PMHDRv3\0` footer.
/// Returns `Some((headroom_stops, is_float))` when present and finite in `0.0..=16.0`.
pub fn read_pm_hdr_info(path: &Path) -> Option<(f32, bool)> {
    read_pm_hdr_format(path).map(|(stops, fmt)| (stops, !matches!(fmt, PmHdrFormat::U16Linear)))
}

/// Reads the optional 16-byte `PMHDRv1\0` / `PMHDRv2\0` footer appended to merged HDR DNGs.
/// Returns `Some(headroom_stops)` when present and finite in `0.0..=14.0`.
pub fn read_pm_hdr_headroom_stops(path: &Path) -> Option<f32> {
    read_pm_hdr_info(path).map(|(stops, _)| stops)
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
    if w * h >= 262_144 {
        dst.par_chunks_mut(nw).enumerate().for_each(|(y, row)| {
            let sy0 = (y * 2).min(h - 1);
            let sy1 = (y * 2 + 1).min(h - 1);
            let r0 = sy0 * w;
            let r1 = sy1 * w;
            for x in 0..nw {
                let sx0 = (x * 2).min(w - 1);
                let sx1 = (x * 2 + 1).min(w - 1);
                row[x] = 0.25 * (src[r0 + sx0] + src[r0 + sx1] + src[r1 + sx0] + src[r1 + sx1]);
            }
        });
    } else {
        for y in 0..nh {
            let sy0 = (y * 2).min(h - 1);
            let sy1 = (y * 2 + 1).min(h - 1);
            let r0 = sy0 * w;
            let r1 = sy1 * w;
            for x in 0..nw {
                let sx0 = (x * 2).min(w - 1);
                let sx1 = (x * 2 + 1).min(w - 1);
                dst[y * nw + x] = 0.25 * (src[r0 + sx0] + src[r0 + sx1] + src[r1 + sx0] + src[r1 + sx1]);
            }
        }
    }
    (nw, nh, dst)
}

fn downsample_2x_mask(src: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let mut dst = vec![0u8; nw * nh];
    if w * h >= 262_144 {
        dst.par_chunks_mut(nw).enumerate().for_each(|(y, row)| {
            let sy0 = (y * 2).min(h - 1);
            let sy1 = (y * 2 + 1).min(h - 1);
            let r0 = sy0 * w;
            let r1 = sy1 * w;
            for x in 0..nw {
                let sx0 = (x * 2).min(w - 1);
                let sx1 = (x * 2 + 1).min(w - 1);
                let sum = src[r0 + sx0] as u32
                    + src[r0 + sx1] as u32
                    + src[r1 + sx0] as u32
                    + src[r1 + sx1] as u32;
                row[x] = if sum >= 2 { 1 } else { 0 };
            }
        });
    } else {
        for y in 0..nh {
            let sy0 = (y * 2).min(h - 1);
            let sy1 = (y * 2 + 1).min(h - 1);
            let r0 = sy0 * w;
            let r1 = sy1 * w;
            for x in 0..nw {
                let sx0 = (x * 2).min(w - 1);
                let sx1 = (x * 2 + 1).min(w - 1);
                let sum = src[r0 + sx0] as u32
                    + src[r0 + sx1] as u32
                    + src[r1 + sx0] as u32
                    + src[r1 + sx1] as u32;
                dst[y * nw + x] = if sum >= 2 { 1 } else { 0 };
            }
        }
    }
    (nw, nh, dst)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameRole {
    Base0Ev,
    HighlightMinusEv,
    ShadowPlusEv,
}

impl FrameRole {
    pub(crate) fn from_gain_to_ref(gain_to_ref: f32) -> Self {
        if gain_to_ref > 1.25 {
            Self::HighlightMinusEv
        } else if gain_to_ref < 0.80 {
            Self::ShadowPlusEv
        } else {
            Self::Base0Ev
        }
    }
}

/// Round 170 (Stage 1): Per-lamp isolated highlight object alignment in half-res coordinates.
/// Immune to 99% pitch-black ceiling noise, optical bloom dilation, and 64x64 tile shear.
#[derive(Clone, Debug)]
pub(crate) struct HighlightBlobShift {
    /// Core bounding box in half-res coordinates (inclusive-exclusive).
    pub(crate) y0: usize,
    pub(crate) y1: usize,
    pub(crate) x0: usize,
    pub(crate) x1: usize,
    /// Exact sub-pixel shift in half-res coordinates (sensor shift = 2*dy, 2*dx).
    pub(crate) dy: f32,
    pub(crate) dx: f32,
    /// Normalized cross-correlation confidence in [0.55, 1.0].
    pub(crate) conf: f32,
}

pub(crate) struct TileAlignment {
    pub(crate) tiles_x: usize,
    pub(crate) tiles_y: usize,
    pub(crate) tile_size: usize,
    /// Per-tile `(dy, dx)` integer shift in half-res coordinates (sensor shift = `2*dy, 2*dx`).
    shifts: Vec<(isize, isize)>,
    /// Per-tile `(dy, dx)` sub-pixel shift in half-res coordinates for smear-free 0-EV DCT fusion.
    pub(crate) shifts_f: Vec<(f32, f32)>,
    /// Per-tile alignment confidence in `[0.0, 1.0]`; `0.0` rejects moving/mismatched regions.
    pub(crate) confidences: Vec<f32>,
    /// Per-tile L1 alignment residual in sqrt-luma space (lower = steadier lock).
    pub(crate) tile_errs: Vec<f32>,
    /// Whether each tile had enough unsaturated informative pixels for direct matching.
    pub(crate) is_info_flags: Vec<bool>,
    /// Round 210: Per-tile de-affined residual flow Jacobian score max(|curl|, shear, |div|)
    /// in half-res px per tile; captures local rotating/shearing objects while staying ~0 under
    /// global handheld camera roll/scale.
    pub(crate) residual_nonrigid: Vec<f32>,
    /// Fraction of informative tiles that aligned cleanly (`conf >= 0.45`).
    pub(crate) aligned_ratio: f32,
    /// Count of informative tiles with `conf >= 0.45`.
    good_info_tiles: usize,
    /// Alignment ratio specifically over informative tiles in/adjacent to highlight zones (`-EV`).
    pub(crate) highlight_zone_ratio: f32,
    /// Alignment ratio specifically over informative tiles in unsaturated shadow zones (`+EV`).
    pub(crate) shadow_zone_ratio: f32,
    shadow_info_tiles: usize,
    /// Fraction of 0-EV saturated pixels (`ref_s0 != 0`) that align onto bright `-EV` pixels.
    pub(crate) highlight_silhouette_overlap: f32,
    /// Round 170 (Stage 1): Object-level per-lamp shifts for isolated highlight blobs.
    pub(crate) blob_shifts: Vec<HighlightBlobShift>,
}

impl TileAlignment {
    /// Smoothly blends the dense tile shift field `(tile_dy, tile_dx, tile_conf)` with any
    /// Stage-1 isolated highlight blob shift covering half-res coordinate `(py, px)`.
    #[inline]
    pub(crate) fn sample_shift_with_blobs(
        &self,
        py: f32,
        px: f32,
        tile_dy: f32,
        tile_dx: f32,
        tile_conf: f32,
    ) -> (f32, f32, f32) {
        if self.blob_shifts.is_empty() {
            return (tile_dy, tile_dx, tile_conf);
        }
        const FEATHER: f32 = 8.0;
        let mut best_w = 0.0_f32;
        let mut best_dy = tile_dy;
        let mut best_dx = tile_dx;
        let mut best_conf = tile_conf;
        for b in &self.blob_shifts {
            let fy0 = b.y0 as f32 - FEATHER;
            let fy1 = b.y1 as f32 + FEATHER;
            let fx0 = b.x0 as f32 - FEATHER;
            let fx1 = b.x1 as f32 + FEATHER;
            if py < fy0 || py > fy1 || px < fx0 || px > fx1 {
                continue;
            }
            let wy = if py < b.y0 as f32 {
                smoothstep(fy0, b.y0 as f32, py)
            } else if py > b.y1 as f32 {
                1.0 - smoothstep(b.y1 as f32, fy1, py)
            } else {
                1.0
            };
            let wx = if px < b.x0 as f32 {
                smoothstep(fx0, b.x0 as f32, px)
            } else if px > b.x1 as f32 {
                1.0 - smoothstep(b.x1 as f32, fx1, px)
            } else {
                1.0
            };
            let w = wy * wx;
            if w > best_w {
                best_w = w;
                best_dy = b.dy;
                best_dx = b.dx;
                best_conf = b.conf;
            }
        }
        if best_w > 1e-4 {
            let dy = tile_dy * (1.0 - best_w) + best_dy * best_w;
            let dx = tile_dx * (1.0 - best_w) + best_dx * best_w;
            let c = tile_conf.max(best_conf * best_w);
            (dy, dx, c)
        } else {
            (tile_dy, tile_dx, tile_conf)
        }
    }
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

/// Fast noise-resistant Tenengrad sharpness score on half-res luma for Lucky Reference Frame
/// selection among Base0Ev burst frames. Uses stride-2 finite differences (suppresses single-px
/// noise) and masks out saturated highlights and deep noisy shadows.
pub(crate) fn compute_half_luma_sharpness(l0: &[f32], s0: &[u8], hw: usize, hh: usize) -> f32 {
    if hw < 8 || hh < 8 || l0.len() < hw * hh || s0.len() < hw * hh {
        return 0.0;
    }
    let step = ((((hw * hh) as f32) / 4096.0).sqrt().round() as usize).max(1);
    let mut samples: Vec<f32> = Vec::with_capacity(4096);
    let mut y = 2_usize;
    while y + 2 < hh {
        let row = y * hw;
        let row_u = (y - 2) * hw;
        let row_d = (y + 2) * hw;
        let mut x = 2_usize;
        while x + 2 < hw {
            let idx = row + x;
            let v = l0[idx];
            if s0[idx] == 0
                && s0[idx - 2] == 0
                && s0[idx + 2] == 0
                && s0[row_u + x] == 0
                && s0[row_d + x] == 0
                && (0.06..=0.92).contains(&v)
            {
                let gx = l0[idx + 2] - l0[idx - 2];
                let gy = l0[row_d + x] - l0[row_u + x];
                samples.push(gx * gx + gy * gy);
            }
            x += step;
        }
        y += step;
    }
    if samples.len() >= 32 {
        // Median (p50) gradient energy is immune to localized high-contrast moving objects
        // while reliably catching global camera-shake motion blur across the whole frame.
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        samples[samples.len() / 2]
    } else {
        0.0
    }
}

/// Round 168: Warps an already-aligned `-EV` frame's native `[0, 1]` half-res `(l0, s0)`
/// into `0-EV` reference coordinates using its accepted `TileAlignment`.
/// Enables chained bridge-EV alignment (`0 EV <- -4 EV <- -8 EV <- -12+ EV`) so every
/// alignment step stays within ~4 EV of 10-bit SNR overlap and returns shifts directly
/// in `0-EV` coordinates.
fn warp_half_luma_to_ref(
    src_l0: &[f32],
    src_s0: &[u8],
    hw: usize,
    hh: usize,
    align: &TileAlignment,
) -> (Vec<f32>, Vec<u8>) {
    let mut dst_l0 = vec![0.0_f32; hw * hh];
    let mut dst_s0 = vec![0_u8; hw * hh];
    let ts = align.tile_size.max(1) as f32;
    let tx_max = align.tiles_x.saturating_sub(1);
    let ty_max = align.tiles_y.saturating_sub(1);
    let max_x = hw.saturating_sub(1) as f32;
    let max_y = hh.saturating_sub(1) as f32;

    dst_l0
        .par_chunks_mut(hw)
        .zip(dst_s0.par_chunks_mut(hw))
        .enumerate()
        .for_each(|(hy, (l_row, s_row))| {
            let fy_t = ((hy as f32 + 0.5) / ts - 0.5).clamp(0.0, ty_max as f32);
            let ty0 = fy_t.floor() as usize;
            let ty1 = (ty0 + 1).min(ty_max);
            let wy = fy_t - ty0 as f32;
            let row0 = ty0 * align.tiles_x;
            let row1 = ty1 * align.tiles_x;

            for hx in 0..hw {
                let fx_t = ((hx as f32 + 0.5) / ts - 0.5).clamp(0.0, tx_max as f32);
                let tx0 = fx_t.floor() as usize;
                let tx1 = (tx0 + 1).min(tx_max);
                let wx = fx_t - tx0 as f32;

                let s00 = align.shifts_f[row0 + tx0];
                let s01 = align.shifts_f[row0 + tx1];
                let s10 = align.shifts_f[row1 + tx0];
                let s11 = align.shifts_f[row1 + tx1];
                let tile_dy = (s00.0 * (1.0 - wx) + s01.0 * wx) * (1.0 - wy)
                    + (s10.0 * (1.0 - wx) + s11.0 * wx) * wy;
                let tile_dx = (s00.1 * (1.0 - wx) + s01.1 * wx) * (1.0 - wy)
                    + (s10.1 * (1.0 - wx) + s11.1 * wx) * wy;
                let (dy, dx, _) = align.sample_shift_with_blobs(
                    hy as f32,
                    hx as f32,
                    tile_dy,
                    tile_dx,
                    1.0,
                );

                let ay = hy as f32 + dy;
                let ax = hx as f32 + dx;
                if ay < 0.0 || ax < 0.0 || ay > max_y || ax > max_x {
                    l_row[hx] = 0.0;
                    s_row[hx] = 1;
                    continue;
                }
                let y0 = ay.floor() as usize;
                let x0 = ax.floor() as usize;
                let y1 = (y0 + 1).min(hh - 1);
                let x1 = (x0 + 1).min(hw - 1);
                let fy = ay - y0 as f32;
                let fx = ax - x0 as f32;
                let v00 = src_l0[y0 * hw + x0];
                let v01 = src_l0[y0 * hw + x1];
                let v10 = src_l0[y1 * hw + x0];
                let v11 = src_l0[y1 * hw + x1];
                l_row[hx] = (v00 * (1.0 - fx) + v01 * fx) * (1.0 - fy)
                    + (v10 * (1.0 - fx) + v11 * fx) * fy;
                let sy = ay.round().clamp(0.0, max_y) as usize;
                let sx = ax.round().clamp(0.0, max_x) as usize;
                s_row[hx] = src_s0[sy * hw + sx];
            }
        });
    (dst_l0, dst_s0)
}

pub(crate) struct RefAlignPyramid {
    hw: usize,
    hh: usize,
    w1: usize,
    h1: usize,
    w2: usize,
    h2: usize,
    w3: usize,
    h3: usize,
    pub(crate) ref_l0: Vec<f32>,
    ref_l0_smooth: Vec<f32>,
    ref_l1_raw: Vec<f32>,
    ref_l2_raw: Vec<f32>,
    ref_l3_raw: Vec<f32>,
    ref_l1_smooth: Vec<f32>,
    ref_l2_smooth: Vec<f32>,
    ref_l3_smooth: Vec<f32>,
    ref_s0: Vec<u8>,
    ref_s1: Vec<u8>,
    ref_s2: Vec<u8>,
    ref_s3: Vec<u8>,
}

impl RefAlignPyramid {
    pub(crate) fn build(ref_l0: Vec<f32>, ref_s0: Vec<u8>, hw: usize, hh: usize) -> Self {
        let ref_l0_smooth = smooth_3x3_box(&ref_l0, hw, hh);
        let (w1, h1, ref_l1_raw) = downsample_2x_box(&ref_l0, hw, hh);
        let (_, _, ref_l1_smooth) = downsample_2x_box(&ref_l0_smooth, hw, hh);
        let (_, _, ref_s1) = downsample_2x_mask(&ref_s0, hw, hh);
        let (w2, h2, ref_l2_raw) = downsample_2x_box(&ref_l1_raw, w1, h1);
        let (_, _, ref_l2_smooth) = downsample_2x_box(&ref_l1_smooth, w1, h1);
        let (_, _, ref_s2) = downsample_2x_mask(&ref_s1, w1, h1);
        let (w3, h3, ref_l3_raw, ref_l3_smooth, ref_s3) = if w2 >= 64 && h2 >= 64 {
            let (w3, h3, l3_raw) = downsample_2x_box(&ref_l2_raw, w2, h2);
            let (_, _, l3_sm) = downsample_2x_box(&ref_l2_smooth, w2, h2);
            let (_, _, s3) = downsample_2x_mask(&ref_s2, w2, h2);
            (w3, h3, l3_raw, l3_sm, s3)
        } else {
            (0, 0, Vec::new(), Vec::new(), Vec::new())
        };
        Self {
            hw,
            hh,
            w1,
            h1,
            w2,
            h2,
            w3,
            h3,
            ref_l0,
            ref_l0_smooth,
            ref_l1_raw,
            ref_l2_raw,
            ref_l3_raw,
            ref_l1_smooth,
            ref_l2_smooth,
            ref_l3_smooth,
            ref_s0,
            ref_s1,
            ref_s2,
            ref_s3,
        }
    }
}

pub(crate) fn align_half_luma_pyramid(
    ref_pyr: &RefAlignPyramid,
    alt_l0: &[f32],
    alt_s0: &[u8],
    gain_to_ref: f32,
    sigma_read_sq: f32,
    shot_slope: f32,
) -> TileAlignment {
    align_half_luma_pyramid_with_prior(ref_pyr, alt_l0, alt_s0, gain_to_ref, sigma_read_sq, shot_slope, None)
}

pub(crate) fn align_half_luma_pyramid_with_prior(
    ref_pyr: &RefAlignPyramid,
    alt_l0: &[f32],
    alt_s0: &[u8],
    gain_to_ref: f32,
    sigma_read_sq: f32,
    shot_slope: f32,
    ois_shift_prior_px: Option<[f32; 2]>,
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
    let (r0, a0, ref_l1, ref_l2, ref_l3): (&[f32], &[f32], &[f32], &[f32], &[f32]) = if use_smooth {
        alt_s_buf = smooth_3x3_box(alt_l0, hw, hh);
        (
            &ref_pyr.ref_l0_smooth,
            &alt_s_buf,
            &ref_pyr.ref_l1_smooth,
            &ref_pyr.ref_l2_smooth,
            &ref_pyr.ref_l3_smooth,
        )
    } else {
        (
            &ref_pyr.ref_l0,
            alt_l0,
            &ref_pyr.ref_l1_raw,
            &ref_pyr.ref_l2_raw,
            &ref_pyr.ref_l3_raw,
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

    // Round 108: Optional Level 3 coarse search (±10 px at 1/8 half-res => ±160 full sensor px)
    // when w2, h2 >= 64 (sensor >= 512 px), preventing large in-vehicle bump shifts from losing lock.
    let coarse_robust_cap: f32 = if is_minus_ev { 0.45 } else { 0.18 };
    let (init_g2_dy, init_g2_dx, search2): (isize, isize, isize) =
        if ref_pyr.w3 >= 32 && ref_pyr.h3 >= 32 {
            let w3 = ref_pyr.w3;
            let h3 = ref_pyr.h3;
            let ref_s3 = ref_pyr.ref_s3.as_slice();
            let (_, _, alt_l3) = downsample_2x_box(&alt_l2, w2, h2);
            let (_, _, alt_s3) = downsample_2x_mask(&alt_s2, w2, h2);
            let m3y = (h3 / 16).clamp(1, 6);
            let m3x = (w3 / 16).clamp(1, 6);
            let search3 = 10_isize.min((w3 / 3) as isize).min((h3 / 3) as isize);
            let mut best_g3_dy = 0_isize;
            let mut best_g3_dx = 0_isize;
            let mut best_g3_err = f32::MAX;
            let deep_hl_focus = is_minus_ev && gain_to_ref >= 8.0;
            for dy in -search3..=search3 {
                for dx in -search3..=search3 {
                    let mut sum = 0.0_f32;
                    let mut cnt = 0_usize;
                    let mut hl_sum = 0.0_f32;
                    let mut hl_cnt = 0_usize;
                    let mut in_bounds_cnt = 0_usize;
                    for y in m3y..h3.saturating_sub(m3y) {
                        let ay = y as isize + dy;
                        for x in m3x..w3.saturating_sub(m3x) {
                            if !is_minus_ev && ref_s3[y * w3 + x] != 0 {
                                continue;
                            }
                            let ax = x as isize + dx;
                            if ay < 0 || ay >= h3 as isize || ax < 0 || ax >= w3 as isize {
                                sum += coarse_robust_cap;
                                cnt += 1;
                                continue;
                            }
                            let ayu = ay as usize;
                            let axu = ax as usize;
                            if !is_minus_ev && alt_s3[ayu * w3 + axu] != 0 {
                                continue;
                            }
                            let ref_v = ref_l3[y * w3 + x];
                            let alt_v = if is_minus_ev {
                                (alt_l3[ayu * w3 + axu] * coarse_gain_corr).min(1.0)
                            } else {
                                alt_l3[ayu * w3 + axu] * coarse_gain_corr
                            };
                            let diff = (ref_v - alt_v).abs().min(coarse_robust_cap);
                            sum += diff;
                            cnt += 1;
                            in_bounds_cnt += 1;
                            if deep_hl_focus && (ref_v >= 0.18 || alt_v >= 0.18) {
                                hl_sum += diff;
                                hl_cnt += 1;
                            }
                        }
                    }
                    if in_bounds_cnt >= 4 && cnt >= 4 {
                        let use_hl = deep_hl_focus && hl_cnt >= 4 && hl_cnt * 5 <= cnt;
                        let shift_prior = if is_minus_ev {
                            0.00012 * ((dy.abs() + dx.abs()) as f32)
                        } else {
                            0.0
                        };
                        let err = if use_hl {
                            hl_sum / hl_cnt as f32 + shift_prior
                        } else {
                            sum / cnt as f32 + shift_prior
                        };
                        if err < best_g3_err {
                            best_g3_err = err;
                            best_g3_dy = dy;
                            best_g3_dx = dx;
                        }
                    }
                }
            }
            (best_g3_dy * 2, best_g3_dx * 2, 2_isize)
        } else {
            (0, 0, 8_isize.min((w2 / 4) as isize).min((h2 / 4) as isize))
        };

    // Round 189: Safe OIS shift prior evaluation at Level 2 (1/8 full-sensor px per Level-2 step).
    let (init_g2_dy, init_g2_dx) = if let Some([ois_dx_px, ois_dy_px]) = ois_shift_prior_px {
        let ois_dx = (ois_dx_px / 8.0).round() as isize;
        let ois_dy = (ois_dy_px / 8.0).round() as isize;
        if (ois_dx != init_g2_dx || ois_dy != init_g2_dy)
            && ois_dx.abs() <= 10
            && ois_dy.abs() <= 10
            && w2 >= 8
            && h2 >= 8
        {
            let m2y = (h2 / 16).clamp(1, 8);
            let m2x = (w2 / 16).clamp(1, 8);
            let eval_l2 = |dy: isize, dx: isize| -> f32 {
                let mut sum = 0.0_f32;
                let mut cnt = 0_usize;
                for y in m2y..h2.saturating_sub(m2y) {
                    let ay = y as isize + dy;
                    if ay < 0 || ay >= h2 as isize { continue; }
                    for x in m2x..w2.saturating_sub(m2x) {
                        let ax = x as isize + dx;
                        if ax < 0 || ax >= w2 as isize { continue; }
                        let rv = ref_l2[y * w2 + x];
                        let av = alt_l2[ay as usize * w2 + ax as usize] * coarse_gain_corr;
                        sum += (rv - av).abs().min(coarse_robust_cap);
                        cnt += 1;
                    }
                }
                if cnt >= 8 { sum / cnt as f32 } else { f32::MAX }
            };
            let cur_err = eval_l2(init_g2_dy, init_g2_dx);
            let ois_err = eval_l2(ois_dy, ois_dx);
            if ois_err < cur_err * 0.98 {
                (ois_dy, ois_dx)
            } else {
                (init_g2_dy, init_g2_dx)
            }
        } else {
            (init_g2_dy, init_g2_dx)
        }
    } else {
        (init_g2_dy, init_g2_dx)
    };

    // Level 2: global coarse shift search (±2 around Level 3, or ±8 when Level 3 inactive).
    let mut best_gdy = init_g2_dy;
    let mut best_gdx = init_g2_dx;
    let mut best_gerr = f32::MAX;
    let margin_y = (h2 / 16).clamp(1, 8);
    let margin_x = (w2 / 16).clamp(1, 8);

    let deep_hl_focus = is_minus_ev && gain_to_ref >= 8.0;
    for ddy in -search2..=search2 {
        let dy = init_g2_dy + ddy;
        for ddx in -search2..=search2 {
            let dx = init_g2_dx + ddx;
            let mut sum = 0.0_f32;
            let mut cnt = 0_usize;
            let mut hl_sum = 0.0_f32;
            let mut hl_cnt = 0_usize;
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
                    let ref_v = ref_l2[y * w2 + x];
                    let alt_v = if is_minus_ev {
                        (alt_l2[ayu * w2 + axu] * coarse_gain_corr).min(1.0)
                    } else {
                        alt_l2[ayu * w2 + axu] * coarse_gain_corr
                    };
                    let diff = (ref_v - alt_v).abs().min(coarse_robust_cap);
                    sum += diff;
                    cnt += 1;
                    in_bounds_cnt += 1;
                    if deep_hl_focus && (ref_v >= 0.18 || alt_v >= 0.18) {
                        hl_sum += diff;
                        hl_cnt += 1;
                    }
                }
            }
            if in_bounds_cnt >= 4 && cnt >= 4 {
                let use_hl = deep_hl_focus && hl_cnt >= 8 && hl_cnt * 5 <= cnt;
                let shift_prior = if is_minus_ev {
                    0.00015 * ((dy.abs() + dx.abs()) as f32)
                } else {
                    0.0
                };
                let err = if use_hl {
                    hl_sum / hl_cnt as f32 + shift_prior
                } else {
                    sum / cnt as f32 + shift_prior
                };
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
            let mut hl_sum = 0.0_f32;
            let mut hl_cnt = 0_usize;
            let step = if deep_hl_focus {
                ((h1 / 96).max(1)).min(2)
            } else {
                ((h1 / 48).max(1)).min(4)
            };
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
                                let ref_v = ref_l1[y * w1 + x];
                                let alt_v = if is_minus_ev {
                                    (alt_l1[ayu * w1 + axu] * coarse_gain_corr).min(1.0)
                                } else {
                                    alt_l1[ayu * w1 + axu] * coarse_gain_corr
                                };
                                let diff = (ref_v - alt_v).abs().min(coarse_robust_cap);
                                sum += diff;
                                cnt += 1;
                                if deep_hl_focus && (ref_v >= 0.18 || alt_v >= 0.18) {
                                    hl_sum += diff;
                                    hl_cnt += 1;
                                }
                            }
                        }
                    }
                    x += step;
                }
                y += step;
            }
            if cnt >= 8 {
                let use_hl = deep_hl_focus && hl_cnt >= 8 && hl_cnt * 5 <= cnt;
                let shift_prior = if is_minus_ev {
                    0.00005 * ((dy.abs() + dx.abs()) as f32)
                } else {
                    0.0
                };
                let err = if use_hl {
                    hl_sum / hl_cnt as f32 + shift_prior
                } else {
                    sum / cnt as f32 + shift_prior
                };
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

        let eval_shift_cutoff = |dy: isize, dx: isize, px_step: usize, sum_cutoff: f32| -> (f32, usize) {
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
                    if sum > sum_cutoff {
                        return (sum, cnt);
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
                    if sum > sum_cutoff {
                        return (sum, cnt);
                    }
                    y += px_step;
                }
            }
            (sum, cnt)
        };
        let eval_shift = |dy: isize, dx: isize, px_step: usize| -> (f32, usize) {
            eval_shift_cutoff(dy, dx, px_step, f32::MAX)
        };

        if radius >= 3 {
            // Coarse-to-fine 2-stage search (~6x-8x faster than brute-force full-pixel L1):
            // Stage 1: stride-2 shifts with stride-2 pixels + exact SAD early-exit cutoff.
            let coarse_offsets: &[isize] = if radius >= 6 {
                &[-6, -4, -2, 0, 2, 4, 6]
            } else if radius >= 4 {
                &[-4, -2, 0, 2, 4]
            } else {
                &[-2, 0, 2]
            };
            let min_cnt_coarse = (min_cnt / 4).max(4);
            let mut coarse_best_ddy = 0_isize;
            let mut coarse_best_ddx = 0_isize;
            let mut coarse_best_cost = f32::MAX;
            let max_coarse_px = (((y1 - y0 + 1) / 2) * ((x1 - x0 + 1) / 2)).max(1) as f32;
            for &ddy in coarse_offsets {
                for &ddx in coarse_offsets {
                    let cutoff = if coarse_best_cost < 1e9 {
                        coarse_best_cost * 1.35 * max_coarse_px
                    } else {
                        f32::MAX
                    };
                    let (sum, cnt) = eval_shift_cutoff(prior_dy + ddy, prior_dx + ddx, 2, cutoff);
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
        // Round 113: widen upper clamp to 0.58 so high-ISO deep-shadow tiles are not artificially
        // clipped below their true read-noise sigma_sqrt_diff, preventing abrupt shadow noise cliffs.
        let sigma_mult = if ref_noise_std > 0.030 { 3.35 } else { 3.1 };
        let local_err_scale = (tile_err_scale * 0.78)
            .max(sigma_mult * sigma_sqrt_diff)
            .clamp(0.060, 0.58);

        let tile_is_info = if is_minus_ev {
            best_cnt >= min_cnt && (r_mean_cnt >= min_cnt || has_hl_edge_structure)
        } else {
            best_cnt >= min_cnt
        };
        let mut eff_best_err = best_err;
        let mut conf = if !tile_is_info {
            if best_g1_err < global_err_thresh {
                0.75
            } else {
                0.0
            }
        } else {
            // Smooth Cauchy decay (replaces 4th-power cliff that false-dropped noisy stationary tiles)
            let r = best_err / local_err_scale;
            let base_conf = (1.0 / (1.0 + r * r)).clamp(0.0, 1.0);
            // Round 113: Deep-shadow read-noise floor fallback. When a 0-EV / +EV tile is near black
            // (sqrt-luma < 0.11, linear < 0.012) and global frame alignment succeeded, pure read-noise
            // residual should not hard-drop conf to 0 and create a single-frame noise island; only
            // genuine large-residual motion (r > 2.4) drops out.
            if !is_minus_ev && best_g1_err < global_err_thresh {
                let dark_tile_w = 1.0 - smoothstep(0.045, 0.11, tile_mean_r0);
                let dark_floor = dark_tile_w * 0.72 * (1.0 - smoothstep(1.3, 2.4, r));
                base_conf.max(dark_floor)
            } else {
                base_conf
            }
        };

        // Round 210: Single-pass winner structural verification (symmetric oriented gradient cosine,
        // 4-quadrant shear peak, and SAD peak distinctness) to catch locally rotating spokes,
        // fan blades, and turning edges that yield deceptive low scalar L1 averages, without
        // penalizing static noisy flat patches or deep -EV gain-amplified noise.
        if tile_is_info && tile_size >= 16 && conf >= 0.30 && (!is_minus_ev || gain_to_ref < 4.0) {
            let mid_y = y0 + (y1 - y0) / 2;
            let mid_x = x0 + (x1 - x0) / 2;
            let mut q_sum = [0.0_f32; 4];
            let mut q_cnt = [0_u32; 4];
            // Require strong real structure well above noise floor on BOTH ref and alt to avoid
            // noise-selection bias on flat high-ISO patches.
            let grad_thresh = (5.5 * sigma_sqrt_diff).max(0.12).min(0.32);
            let mut cos_num = 0.0_f32;
            let mut cos_den = 0.0_f32;
            let mut grad_cnt = 0_u32;
            let y_lo = (y0 + 1).min(y1);
            let y_hi = y1.saturating_sub(1).max(y_lo);
            let x_lo = (x0 + 1).min(x1);
            let x_hi = x1.saturating_sub(1).max(x_lo);
            let g_step = if tile_size >= 32 { 2_usize } else { 1_usize };
            let mut y = y_lo;
            while y < y_hi {
                let ay_i = y as isize + best_dy;
                if ay_i >= 1 && ay_i < (hh as isize) - 1 {
                    let ay = ay_i as usize;
                    let r_row = y * hw;
                    let a_row = ay * hw;
                    let qy = if y >= mid_y { 2_usize } else { 0_usize };
                    let mut x = x_lo;
                    while x < x_hi {
                        let ax_i = x as isize + best_dx;
                        if ax_i >= 1 && ax_i < (hw as isize) - 1 {
                            let ax = ax_i as usize;
                            let ridx = r_row + x;
                            let aidx = a_row + ax;
                            if ref_s0[ridx] == 0 && alt_s0[aidx] == 0 {
                                let rv = r0[ridx];
                                let av = if is_minus_ev {
                                    (a0[aidx] * luma_gain_corr).min(1.0)
                                } else {
                                    a0[aidx] * luma_gain_corr
                                };
                                let q = qy + if x >= mid_x { 1 } else { 0 };
                                q_sum[q] += (rv - av).abs();
                                q_cnt[q] += 1;

                                let gx_r = r0[ridx + 1] - r0[ridx - 1];
                                let gy_r = r0[ridx + hw] - r0[ridx - hw];
                                let gr_mag = (gx_r * gx_r + gy_r * gy_r).sqrt();
                                if gr_mag > grad_thresh {
                                    let gx_a = (a0[aidx + 1] - a0[aidx - 1]) * luma_gain_corr;
                                    let gy_a = (a0[aidx + hw] - a0[aidx - hw]) * luma_gain_corr;
                                    let ga_mag = (gx_a * gx_a + gy_a * gy_a).sqrt();
                                    if ga_mag > grad_thresh {
                                        let cos_t = ((gx_r * gx_a + gy_r * gy_a)
                                            / (gr_mag * ga_mag))
                                            .clamp(-1.0, 1.0);
                                        let w_g = gr_mag.min(ga_mag);
                                        cos_num += w_g * cos_t;
                                        cos_den += w_g;
                                        grad_cnt += 1;
                                    }
                                }
                            }
                        }
                        x += g_step;
                    }
                }
                y += g_step;
            }
            if grad_cnt >= 8 && cos_den > 1e-4 && best_err > local_err_scale * 0.15 {
                let cos_mean = (cos_num / cos_den).clamp(-1.0, 1.0);
                let orient_gate = smoothstep(0.65, 0.90, cos_mean);
                if orient_gate < 0.999 {
                    conf *= orient_gate;
                    if orient_gate < 0.85 {
                        eff_best_err = eff_best_err.max(local_err_scale * (1.25 - orient_gate));
                    }
                }
            }
            let mut valid_q = 0_usize;
            let mut max_q_err = 0.0_f32;
            for q in 0..4 {
                if q_cnt[q] >= 8 {
                    valid_q += 1;
                    let qe = q_sum[q] / (q_cnt[q] as f32);
                    if qe > max_q_err {
                        max_q_err = qe;
                    }
                }
            }
            if valid_q >= 2
                && max_q_err > local_err_scale * 1.25
                && max_q_err > best_err * 1.55
            {
                let q_r = max_q_err / local_err_scale;
                let q_excess = (q_r - 1.0).max(0.0);
                let q_gate = (1.0 / (1.0 + 0.55 * q_excess * q_excess)).clamp(0.0, 1.0);
                conf *= q_gate;
                eff_best_err = eff_best_err.max(max_q_err * 0.75);
            }

        }

        (
            (best_dy, best_dx),
            (best_dy as f32 + sub_dy, best_dx as f32 + sub_dx),
            conf,
            tile_is_info,
            if tile_is_info { eff_best_err } else { f32::MAX },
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
            // Round 114: On ultra-steady 0-EV frames (tiny global shift & low coarse residual),
            // r=3 (49 pts) matches r=4 (81 pts) accuracy while cutting local refine cost by ~40%.
            let primary_r: isize = if hw.min(hh) >= 256
                && !(role == FrameRole::Base0Ev
                    && best_g1_err < 0.025
                    && base_dy.abs() <= 2
                    && base_dx.abs() <= 2)
            {
                4
            } else {
                3
            };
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

    // Round 108: Expanded local search (+-6 half-res px = +-12 sensor px) for low-confidence
    // -EV highlight-edge tiles (e.g. moving outdoor scenery seen through a stationary car window
    // whose local shift deviates from the interior foreground affine model).
    if is_minus_ev && hw.min(hh) >= 64 {
        let hl_expanded: Vec<Option<((isize, isize), (f32, f32), f32, bool, f32)>> =
            (0..(tiles_y * tiles_x))
                .into_par_iter()
                .map(|tid| {
                    if confidences[tid] >= 0.45 {
                        return None;
                    }
                    let ty = tid / tiles_x;
                    let tx = tid % tiles_x;
                    let y0 = ty * tile_size;
                    let y1 = (y0 + tile_size).min(hh);
                    let x0 = tx * tile_size;
                    let x1 = (x0 + tile_size).min(hw);
                    let mut has_sat = false;
                    let mut has_unsat = false;
                    'hl_chk: for y in y0..y1 {
                        let row = y * hw;
                        for x in x0..x1 {
                            if ref_s0[row + x] != 0 {
                                has_sat = true;
                            } else {
                                has_unsat = true;
                            }
                            if has_sat && has_unsat {
                                break 'hl_chk;
                            }
                        }
                    }
                    if !has_sat || !has_unsat {
                        return None;
                    }
                    let (p_dy, p_dx) = if let Some((cy, cx)) = affine_model {
                        let u = (tx as f64 + 0.5) / (tiles_x.max(1) as f64) - 0.5;
                        let v = (ty as f64 + 0.5) / (tiles_y.max(1) as f64) - 0.5;
                        (
                            (cy[0] + cy[1] * u + cy[2] * v).round() as isize,
                            (cx[0] + cx[1] * u + cx[2] * v).round() as isize,
                        )
                    } else {
                        (base_dy, base_dx)
                    };
                    Some(refine_tile(ty, tx, p_dy, p_dx, 6))
                })
                .collect();
        for (tid, item) in hl_expanded.into_iter().enumerate() {
            if let Some((sh, sh_f, c, is_info, err)) = item {
                if is_info && c >= 0.45 && c > confidences[tid] + 0.06 {
                    shifts[tid] = sh;
                    shifts_f[tid] = sh_f;
                    confidences[tid] = c;
                    is_info_flags[tid] = true;
                    tile_errs[tid] = err;
                }
            }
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
            let prev_shifts_f = shifts_f.clone();
            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    let i = ty * tiles_x + tx;
                    if is_info_flags[i] || prev_verified[i] {
                        continue;
                    }
                    let mut n_ok = 0_usize;
                    let mut n_moving = 0_usize;
                    let mut conf_sum = 0.0_f32;
                    let mut dy_wsum = 0.0_f32;
                    let mut dx_wsum = 0.0_f32;
                    let mut edge_wsum = 0.0_f32;
                    let my_mean = tile_ref_mean[i];
                    for ny in ty.saturating_sub(1)..=(ty + 1).min(tiles_y - 1) {
                        for nx in tx.saturating_sub(1)..=(tx + 1).min(tiles_x - 1) {
                            if ny == ty && nx == tx {
                                continue;
                            }
                            let nid = ny * tiles_x + nx;
                            if prev_verified[nid] {
                                n_ok += 1;
                                conf_sum += prev_confs[nid];
                                // Round 108: Edge-aware shift propagation for -EV highlight cores.
                                // Strongly attenuate cross-edge propagation from dark foreground
                                // (e.g. car window frame) into clipped outdoor highlights.
                                let luma_diff = (my_mean - tile_ref_mean[nid]).abs();
                                let mut ew = (-luma_diff / 0.22).exp();
                                if my_mean > 0.78 && tile_ref_mean[nid] < 0.35 {
                                    ew *= 0.15;
                                }
                                let nw = prev_confs[nid] * ew;
                                dy_wsum += nw * prev_shifts_f[nid].0;
                                dx_wsum += nw * prev_shifts_f[nid].1;
                                edge_wsum += nw;
                            } else if is_info_flags[nid] && prev_confs[nid] < 0.35 {
                                n_moving += 1;
                            }
                        }
                    }
                    if role == FrameRole::HighlightMinusEv && edge_wsum > 1e-4 {
                        let sdy = dy_wsum / edge_wsum;
                        let sdx = dx_wsum / edge_wsum;
                        shifts_f[i] = (sdy, sdx);
                        shifts[i] = (sdy.round() as isize, sdx.round() as isize);
                    } else {
                        let pred = predict_shift(ty, tx);
                        shifts[i] = pred;
                        shifts_f[i] = (pred.0 as f32, pred.1 as f32);
                    }
                    if n_ok >= min_verified_neighbors && n_moving == 0 {
                        let cap = if role == FrameRole::HighlightMinusEv && edge_wsum <= 1e-4 {
                            0.55
                        } else {
                            0.80
                        };
                        let inherited = (conf_sum / n_ok as f32).min(cap);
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

    // Round 199: Post-affine shift-deviation confidence gate for Base0Ev & ShadowPlusEv.
    // Prevents isolated tiles on well-lit repetitive moving texture (e.g. cat fur) from locking
    // onto a shifted patch with high confidence and creating rectangular seams, while leaving
    // deep-dark high-ISO night tiles (tile_ref_mean < 0.06) unpenalized for full shadow denoise.
    if !is_minus_ev && good_info_tiles >= 4 {
        const MAX_LOCAL_JUMP: f32 = 2.5;
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let tid = ty * tiles_x + tx;
                if !is_info_flags[tid]
                    || confidences[tid] <= 1e-4
                    || tile_ref_mean[tid] < 0.10
                {
                    continue;
                }
                let pred = predict_shift(ty, tx);
                let dy_diff = shifts_f[tid].0 - pred.0 as f32;
                let dx_diff = shifts_f[tid].1 - pred.1 as f32;
                let jump = (dy_diff * dy_diff + dx_diff * dx_diff).sqrt();
                if jump > MAX_LOCAL_JUMP {
                    let ratio = MAX_LOCAL_JUMP / jump;
                    confidences[tid] *= ratio * ratio;
                }
            }
        }
    }

    // 3x3 spatial median regularization on tile shifts eliminates isolated tile shear
    // and guarantees smooth continuity across adjacent 64x64 Bayer blocks.
    // Round 199: Preserve sub-pixel precision via shifts_f and attenuate confidence when
    // an outlier tile's shift is overwritten so rogue patches fall back cleanly to 0EV.
    if tiles_x >= 2 && tiles_y >= 2 {
        let orig_shifts_f = shifts_f.clone();
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let mut dys = [0.0_f32; 9];
                let mut dxs = [0.0_f32; 9];
                let mut n = 0_usize;
                for ny in ty.saturating_sub(1)..=(ty + 1).min(tiles_y - 1) {
                    for nx in tx.saturating_sub(1)..=(tx + 1).min(tiles_x - 1) {
                        let nid = ny * tiles_x + nx;
                        let same_layer = !is_minus_ev
                            || (tile_ref_mean[nid] - tile_ref_mean[ty * tiles_x + tx]).abs() < 0.35;
                        if same_layer && is_info_flags[nid] && confidences[nid] >= 0.35 {
                            dys[n] = orig_shifts_f[nid].0;
                            dxs[n] = orig_shifts_f[nid].1;
                            n += 1;
                        }
                    }
                }
                if n >= 3 {
                    dys[..n].sort_by(|a, b| a.total_cmp(b));
                    dxs[..n].sort_by(|a, b| a.total_cmp(b));
                    let med_dy = dys[n / 2];
                    let med_dx = dxs[n / 2];
                    let tid = ty * tiles_x + tx;
                    let (cur_dy, cur_dx) = orig_shifts_f[tid];
                    let d_med = (cur_dy - med_dy).abs().max((cur_dx - med_dx).abs());
                    if d_med > 1.5 {
                        shifts_f[tid] = (med_dy, med_dx);
                        shifts[tid] = (med_dy.round() as isize, med_dx.round() as isize);
                        if is_info_flags[tid] && d_med > 2.0 && tile_ref_mean[tid] >= 0.10 {
                            confidences[tid] *= 0.5;
                        }
                    }
                }
            }
        }
    }

    // Round 210: Compute de-affined residual flow Jacobian (curl, shear, divergence) AFTER
    // 3x3 median regularization so single-tile flat-noise jitter does not false-trigger,
    // while multi-tile locally rotating/shearing objects stand out with large residual curl/shear
    // and global handheld camera roll/scale remains ~0.
    let mut residual_nonrigid = vec![0.0_f32; tiles_y * tiles_x];
    if tiles_x >= 3 && tiles_y >= 3 {
        let mut res_shifts = vec![(0.0_f32, 0.0_f32); tiles_y * tiles_x];
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let tid = ty * tiles_x + tx;
                let (pdy, pdx) = if let Some((cy, cx)) = affine_model {
                    let u = (tx as f64 + 0.5) / (tiles_x.max(1) as f64) - 0.5;
                    let v = (ty as f64 + 0.5) / (tiles_y.max(1) as f64) - 0.5;
                    (
                        (cy[0] + cy[1] * u + cy[2] * v) as f32,
                        (cx[0] + cx[1] * u + cx[2] * v) as f32,
                    )
                } else {
                    (base_dy as f32, base_dx as f32)
                };
                res_shifts[tid] = (shifts_f[tid].0 - pdy, shifts_f[tid].1 - pdx);
            }
        }
        let valid_nb = |id: usize| -> bool {
            is_info_flags[id] && confidences[id] >= 0.45 && tile_ref_mean[id] >= 0.10
        };
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let tid = ty * tiles_x + tx;
                if !valid_nb(tid) {
                    continue;
                }
                let has_x = tx > 0
                    && tx + 1 < tiles_x
                    && valid_nb(tid - 1)
                    && valid_nb(tid + 1);
                let has_y = ty > 0
                    && ty + 1 < tiles_y
                    && valid_nb(tid - tiles_x)
                    && valid_nb(tid + tiles_x);
                if !has_x || !has_y {
                    continue;
                }
                let (vl, ul) = res_shifts[tid - 1];
                let (vr, ur) = res_shifts[tid + 1];
                let (u_x, v_x) = (0.5 * (ur - ul), 0.5 * (vr - vl));
                let (vt, ut) = res_shifts[tid - tiles_x];
                let (vb, ub) = res_shifts[tid + tiles_x];
                let (u_y, v_y) = (0.5 * (ub - ut), 0.5 * (vb - vt));
                let curl = (v_x - u_y).abs();
                let shear = ((u_x - v_y).powi(2) + (u_y + v_x).powi(2)).sqrt();
                let div = (u_x + v_y).abs();
                // Optical highlight bloom shrinkage in -EV creates radial divergence (div != 0, curl == 0);
                // exclude div on -EV brackets so bloomed lamps still hand off cleanly while rotation (curl/shear) is caught.
                residual_nonrigid[tid] = if is_minus_ev {
                    curl.max(shear)
                } else {
                    curl.max(shear).max(div)
                };
            }
        }
    }

    // Round 170 (Stage 1): Object-level independent registration for isolated highlight blobs.
    // Extracts 4-connected highlight components (area <= 12% of frame, top-32) and aligns each
    // lamp independently via bloom-immune normalized cross-correlation (NCC) in +-12 half-res px
    // (+-24 sensor px) with parabolic sub-pixel refinement. Completely bypasses pitch-black
    // ceiling noise, 3x3 median erasure, and 64x64 tile shear across 4/8/10/12+ EV.
    let mut blob_shifts: Vec<HighlightBlobShift> = Vec::new();
    if is_minus_ev && gain_to_ref >= 4.0 && hw >= 16 && hh >= 16 {
        let total_px = hw * hh;
        let max_blob_area = (total_px * 12) / 100;
        let mut visited = vec![0_u8; total_px];
        let mut queue: Vec<usize> = Vec::new();
        let mut raw_blobs: Vec<(usize, usize, usize, usize, usize)> = Vec::new();

        for start in 0..total_px {
            if visited[start] != 0 {
                continue;
            }
            if ref_s0[start] == 0 && ref_l0[start] < 0.82 {
                continue;
            }
            visited[start] = 1;
            queue.clear();
            queue.push(start);
            let mut head = 0_usize;
            let sy = start / hw;
            let sx = start % hw;
            let (mut by0, mut by1, mut bx0, mut bx1) = (sy, sy + 1, sx, sx + 1);
            let mut area = 0_usize;
            while head < queue.len() {
                let idx = queue[head];
                head += 1;
                area += 1;
                let cy = idx / hw;
                let cx = idx % hw;
                if cy < by0 { by0 = cy; }
                if cy + 1 > by1 { by1 = cy + 1; }
                if cx < bx0 { bx0 = cx; }
                if cx + 1 > bx1 { bx1 = cx + 1; }
                if cy > 0 {
                    let nb = idx - hw;
                    if visited[nb] == 0 && (ref_s0[nb] != 0 || ref_l0[nb] >= 0.82) {
                        visited[nb] = 1;
                        queue.push(nb);
                    }
                }
                if cy + 1 < hh {
                    let nb = idx + hw;
                    if visited[nb] == 0 && (ref_s0[nb] != 0 || ref_l0[nb] >= 0.82) {
                        visited[nb] = 1;
                        queue.push(nb);
                    }
                }
                if cx > 0 {
                    let nb = idx - 1;
                    if visited[nb] == 0 && (ref_s0[nb] != 0 || ref_l0[nb] >= 0.82) {
                        visited[nb] = 1;
                        queue.push(nb);
                    }
                }
                if cx + 1 < hw {
                    let nb = idx + 1;
                    if visited[nb] == 0 && (ref_s0[nb] != 0 || ref_l0[nb] >= 0.82) {
                        visited[nb] = 1;
                        queue.push(nb);
                    }
                }
            }
            let bw = bx1 - bx0;
            let bh = by1 - by0;
            if bw >= 4 && bh >= 4 && area >= 12 && area <= max_blob_area {
                raw_blobs.push((area, by0, by1, bx0, bx1));
            }
        }

        // Keep top-32 largest isolated highlight blobs so runtime stays < 3 ms
        raw_blobs.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        raw_blobs.truncate(32);

        for &(_area, by0, by1, bx0, bx1) in &raw_blobs {
            // Prior shift: median of existing tile shifts overlapping this blob
            let ty0 = (by0 / tile_size).min(tiles_y - 1);
            let ty1 = ((by1 - 1) / tile_size).min(tiles_y - 1);
            let tx0 = (bx0 / tile_size).min(tiles_x - 1);
            let tx1 = ((bx1 - 1) / tile_size).min(tiles_x - 1);
            let mut p_dys: Vec<isize> = Vec::new();
            let mut p_dxs: Vec<isize> = Vec::new();
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let tid = ty * tiles_x + tx;
                    if confidences[tid] >= 0.35 {
                        p_dys.push(shifts[tid].0);
                        p_dxs.push(shifts[tid].1);
                    }
                }
            }
            let (prior_dy, prior_dx) = if !p_dys.is_empty() {
                p_dys.sort_unstable();
                p_dxs.sort_unstable();
                (p_dys[p_dys.len() / 2], p_dxs[p_dxs.len() / 2])
            } else {
                (base_dy, base_dx)
            };

            let pad = 8_usize;
            let ry0 = by0.saturating_sub(pad);
            let ry1 = (by1 + pad).min(hh);
            let rx0 = bx0.saturating_sub(pad);
            let rx1 = (bx1 + pad).min(hw);
            let roi_h = ry1 - ry0;
            let roi_w = rx1 - rx0;
            if roi_h < 6 || roi_w < 6 {
                continue;
            }
            let step_px = if roi_h * roi_w > 16384 { 2_usize } else { 1_usize };

            // Precompute FULL-ROI soft reference silhouette (INCLUDING dark pad border!)
            // Including the dark border prevents a dark/PWM-OFF blob from jumping onto a
            // larger neighboring highlight and scoring a fake 1.0 NCC.
            let mut ref_pts: Vec<(usize, usize, f32)> = Vec::new();
            let mut ref_sq_sum = 0.0_f64;
            let mut ref_core_cnt = 0_usize;
            let mut y = ry0;
            while y < ry1 {
                let row = y * hw;
                let mut x = rx0;
                while x < rx1 {
                    let rv = if ref_s0[row + x] != 0 { 1.0_f32 } else { ref_l0[row + x] };
                    let rw = smoothstep(0.15, 0.85, rv);
                    ref_pts.push((y, x, rw));
                    ref_sq_sum += (rw * rw) as f64;
                    if rv >= 0.82 {
                        ref_core_cnt += 1;
                    }
                    x += step_px;
                }
                y += step_px;
            }
            if ref_core_cnt < 8 || ref_sq_sum < 1e-3 {
                continue;
            }

            let eval_ncc = |dy: isize, dx: isize| -> (f32, f32) {
                let mut dot = 0.0_f64;
                let mut alt_sq = 0.0_f64;
                let mut alt_bright = 0_usize;
                for &(py, px, rw) in &ref_pts {
                    let ay = py as isize + dy;
                    let ax = px as isize + dx;
                    if ay >= 0 && ay < hh as isize && ax >= 0 && ax < hw as isize {
                        let aidx = ay as usize * hw + ax as usize;
                        let av = (alt_l0[aidx] * luma_gain_corr).min(1.0);
                        let aw = smoothstep(0.15, 0.85, av);
                        dot += (rw * aw) as f64;
                        alt_sq += (aw * aw) as f64;
                        if rw >= 0.80 && av >= 0.55 {
                            alt_bright += 1;
                        }
                    }
                }
                if alt_sq < 1e-3 {
                    return (0.0, 0.0);
                }
                let ncc = (dot / (ref_sq_sum * alt_sq).sqrt()).clamp(0.0, 1.0) as f32;
                let bright_frac = alt_bright as f32 / ref_core_cnt.max(1) as f32;
                (ncc, bright_frac)
            };

            // Stage A: coarse stride-2 search scaled to frame size (up to +-12 half-res px = +-24 sensor px)
            let search_r: isize = ((hw.min(hh) / 16) as isize).clamp(4, 12);
            let mut c_best_dy = prior_dy;
            let mut c_best_dx = prior_dx;
            let mut c_best_score = -1.0_f32;
            let mut ddy = -search_r;
            while ddy <= search_r {
                let mut ddx = -search_r;
                while ddx <= search_r {
                    let (ncc, bfrac) = eval_ncc(prior_dy + ddy, prior_dx + ddx);
                    // Tiny distance tie-breaker so flat plateaus stay centered
                    let score = ncc - 0.0005 * ((ddy.abs() + ddx.abs()) as f32);
                    if bfrac >= 0.08 && score > c_best_score {
                        c_best_score = score;
                        c_best_dy = prior_dy + ddy;
                        c_best_dx = prior_dx + ddx;
                    }
                    ddx += 2;
                }
                ddy += 2;
            }
            if c_best_score < 0.45 {
                continue;
            }

            // Stage B: fine 3x3 stride-1 search around coarse winner
            let mut f_best_dy = c_best_dy;
            let mut f_best_dx = c_best_dx;
            let mut f_best_ncc = 0.0_f32;
            let mut f_best_bfrac = 0.0_f32;
            let mut f_best_score = -1.0_f32;
            for oy in -1_isize..=1 {
                for ox in -1_isize..=1 {
                    let dy = c_best_dy + oy;
                    let dx = c_best_dx + ox;
                    let (ncc, bfrac) = eval_ncc(dy, dx);
                    let score = ncc
                        - 0.0002 * (((dy - prior_dy).abs() + (dx - prior_dx).abs()) as f32);
                    if bfrac >= 0.08 && score > f_best_score {
                        f_best_score = score;
                        f_best_ncc = ncc;
                        f_best_bfrac = bfrac;
                        f_best_dy = dy;
                        f_best_dx = dx;
                    }
                }
            }
            // Reject PWM-OFF LEDs or missing/unmatched objects
            if f_best_ncc < 0.55 || f_best_bfrac < 0.08 {
                continue;
            }

            // 1D parabolic sub-pixel refinement on NCC peak
            let (ncc_ym, _) = eval_ncc(f_best_dy - 1, f_best_dx);
            let (ncc_yp, _) = eval_ncc(f_best_dy + 1, f_best_dx);
            let (ncc_xm, _) = eval_ncc(f_best_dy, f_best_dx - 1);
            let (ncc_xp, _) = eval_ncc(f_best_dy, f_best_dx + 1);
            let denom_y = 2.0 * (ncc_ym - 2.0 * f_best_ncc + ncc_yp);
            let sub_dy = if denom_y < -1e-5 {
                ((ncc_ym - ncc_yp) / denom_y).clamp(-0.48, 0.48)
            } else {
                0.0
            };
            let denom_x = 2.0 * (ncc_xm - 2.0 * f_best_ncc + ncc_xp);
            let sub_dx = if denom_x < -1e-5 {
                ((ncc_xm - ncc_xp) / denom_x).clamp(-0.48, 0.48)
            } else {
                0.0
            };

            let final_dy = f_best_dy as f32 + sub_dy;
            let final_dx = f_best_dx as f32 + sub_dx;
            let blob_conf = ((f_best_ncc - 0.35) / 0.60).clamp(0.55, 0.98);
            blob_shifts.push(HighlightBlobShift {
                y0: by0,
                y1: by1,
                x0: bx0,
                x1: bx1,
                dy: final_dy,
                dx: final_dx,
                conf: blob_conf,
            });

            // Also update covered tiles that actually overlap highlight pixels so dark
            // surrounding texture (e.g. fur adjacent to a bright patch) is not box-stamped.
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let y_start = (ty * tile_size).max(by0);
                    let y_end = ((ty + 1) * tile_size).min(by1 + 1).min(hh);
                    let x_start = (tx * tile_size).max(bx0);
                    let x_end = ((tx + 1) * tile_size).min(bx1 + 1).min(hw);
                    let mut tile_has_hl = false;
                    'hl_scan: for sy in y_start..y_end {
                        let row_off = sy * hw;
                        for sx in x_start..x_end {
                            let idx = row_off + sx;
                            if ref_s0[idx] != 0 || ref_l0[idx] >= 0.82 {
                                tile_has_hl = true;
                                break 'hl_scan;
                            }
                        }
                    }
                    if !tile_has_hl {
                        continue;
                    }
                    let tid = ty * tiles_x + tx;
                    shifts[tid] = (f_best_dy, f_best_dx);
                    shifts_f[tid] = (final_dy, final_dx);
                    if blob_conf > confidences[tid] {
                        confidences[tid] = blob_conf;
                    }
                    is_info_flags[tid] = true;
                }
            }
        }
        if !blob_shifts.is_empty() && good_info_tiles == 0 {
            good_info_tiles = blob_shifts.len();
        }
    }

    let tmp_blob_align = TileAlignment {
        tiles_x,
        tiles_y,
        tile_size,
        shifts: Vec::new(),
        shifts_f: Vec::new(),
        confidences: Vec::new(),
        tile_errs: Vec::new(),
        is_info_flags: Vec::new(),
        residual_nonrigid: Vec::new(),
        aligned_ratio: 0.0,
        good_info_tiles: 0,
        highlight_zone_ratio: 0.0,
        shadow_zone_ratio: 0.0,
        shadow_info_tiles: 0,
        highlight_silhouette_overlap: 1.0,
        blob_shifts,
    };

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
                    let (t_dy, t_dx) = shifts[ty * tiles_x + tx];
                    let (b_dy, b_dx, _) = tmp_blob_align.sample_shift_with_blobs(
                        y as f32,
                        x as f32,
                        t_dy as f32,
                        t_dx as f32,
                        1.0,
                    );
                    let ay = y as isize + b_dy.round() as isize;
                    let ax = x as isize + b_dx.round() as isize;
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
        tile_errs,
        is_info_flags,
        residual_nonrigid,
        aligned_ratio,
        good_info_tiles,
        highlight_zone_ratio,
        shadow_zone_ratio,
        shadow_info_tiles,
        highlight_silhouette_overlap,
        blob_shifts: tmp_blob_align.blob_shifts,
    }
}

/// Aligns and merges up to 4 Bayer RAW frames (0-EV ZSL reference + optional ZSL extra +
/// `-N EV` underexposed + `+N EV` overexposed) into a single denoised HDR linear Bayer frame.
/// Unalignable frames are cleanly dropped rather than ghosting into the output.
/// Calibrates the actual per-Bayer-channel physical gain ratio (`v_ref / v_alt`) between an
/// aligned alternative frame and the reference frame using overlapping unsaturated midtones.
/// Eliminates color banding rings at highlight transitions caused by nominal vs actual ISO/DCG
/// gain mismatches on mobile sensors.
fn finalize_alt_black_offset(
    dark_res: &mut [Vec<f32>; 4],
    alt_black: [f32; 4],
    alt_white: [f32; 4],
    nominal_gain: f32,
) -> [f32; 4] {
    if nominal_gain <= 1.15 {
        return [0.0; 4];
    }
    let mut out = [0.0_f32; 4];
    for sub in 0..4 {
        let n = dark_res[sub].len();
        if n >= 32 {
            dark_res[sub].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let p25 = dark_res[sub][n / 4];
            let med = dark_res[sub][n / 2];
            let p75 = dark_res[sub][(n * 3) / 4];
            let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
            let deadzone = 0.50 / a_denom;
            // Require consistent quartile sign so zero-clamped read noise (p25 == 0) never triggers false drift.
            let consistent = (med >= deadzone && p25 > 0.0) || (med <= -deadzone && p75 < 0.0);
            if consistent {
                out[sub] = med.clamp(-12.0 / a_denom, 20.0 / a_denom);
            }
        }
    }
    out
}

fn calibrate_empirical_channel_gains<F: RawFramePixels>(
    ref_f: &F,
    alt_f: &F,
    align: &TileAlignment,
    nominal_gain: f32,
    hw: usize,
    hh: usize,
) -> ([f32; 4], [f32; 4]) {
    let w = ref_f.width();
    let h = ref_f.height();
    let ref_black = ref_f.black();
    let ref_white = ref_f.white();
    let alt_black = alt_f.black();
    let alt_white = alt_f.white();
    let cell_w = w / 2;
    let cell_h = h / 2;
    if cell_w == 0 || cell_h == 0 {
        return ([nominal_gain; 4], [0.0; 4]);
    }
    let step = (((cell_w * cell_h) as f32 / 4096.0).sqrt().round() as usize).max(1);
    let mut mid_pairs: [Vec<(f32, f32)>; 4] = [
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
    ];
    let mut dark_res: [Vec<f32>; 4] = [
        Vec::with_capacity(512),
        Vec::with_capacity(512),
        Vec::with_capacity(512),
        Vec::with_capacity(512),
    ];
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
            let good_mid = align.is_info_flags[tid] && align.confidences[tid] >= 0.50;
            let good_dark = nominal_gain > 1.15 && align.confidences[tid] >= 0.20;
            if good_mid || good_dark {
                let (dy_h, dx_h) = align.shifts[tid];
                let y0 = cy * 2;
                let x0 = cx * 2;
                let sy0 = y0 as isize + dy_h * 2;
                let sx0 = x0 as isize + dx_h * 2;
                if sy0 >= 0 && sy0 + 1 < h as isize && sx0 >= 0 && sx0 + 1 < w as isize {
                    let mut v0_cell = [0.0_f32; 4];
                    let mut vn_cell = [0.0_f32; 4];
                    let mut cell_v0_max = f32::NEG_INFINITY;
                    let mut cell_v0_min = f32::INFINITY;
                    let mut cell_vn_max = f32::NEG_INFINITY;
                    let mut cell_vn_min = f32::INFINITY;
                    for sub in 0..4 {
                        let oy = sub / 2;
                        let ox = sub % 2;
                        let r_denom = (ref_white[sub] - ref_black[sub]).max(1.0);
                        let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
                        let v0 = (ref_f.sample_f32((y0 + oy) * w + (x0 + ox)) - ref_black[sub]) / r_denom;
                        let vn = (alt_f.sample_f32((sy0 as usize + oy) * w + (sx0 as usize + ox))
                            - alt_black[sub])
                            / a_denom;
                        v0_cell[sub] = v0;
                        vn_cell[sub] = vn;
                        cell_v0_max = cell_v0_max.max(v0);
                        cell_v0_min = cell_v0_min.min(v0);
                        cell_vn_max = cell_vn_max.max(vn);
                        cell_vn_min = cell_vn_min.min(vn);
                    }
                    let cell_is_dark = good_dark
                        && cell_v0_min >= -0.015
                        && cell_v0_max <= 0.06
                        && cell_vn_min >= -0.02
                        && cell_vn_max <= 0.04;
                    for sub in 0..4 {
                        let v0 = v0_cell[sub];
                        let vn = vn_cell[sub];
                        if cell_is_dark {
                            dark_res[sub].push(vn - v0.max(0.0) / nominal_gain);
                        }
                        if good_mid && (0.10..=0.85).contains(&v0) {
                            total_midtone_cnt += 1;
                            if (-0.005..=0.85).contains(&vn) {
                                mid_pairs[sub].push((v0, vn));
                            }
                        }
                    }
                }
            }
            cx += step;
        }
        cy += step;
    }

    let alt_black_offset = finalize_alt_black_offset(&mut dark_res, alt_black, alt_white, nominal_gain);
    let mut samples: [Vec<f32>; 4] = [
        Vec::with_capacity(mid_pairs[0].len()),
        Vec::with_capacity(mid_pairs[1].len()),
        Vec::with_capacity(mid_pairs[2].len()),
        Vec::with_capacity(mid_pairs[3].len()),
    ];
    let mut high_snr_cnt = 0_usize;
    for sub in 0..4 {
        let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
        let bl_off = alt_black_offset[sub];
        for &(v0, vn) in &mid_pairs[sub] {
            let vn_corr = vn - bl_off;
            if (0.008..=0.85).contains(&vn_corr) {
                let ratio = v0 / vn_corr;
                if ratio.is_finite() && ratio > 0.0 {
                    samples[sub].push(ratio);
                    if vn_corr >= (0.025_f32).max(16.0 / a_denom) {
                        high_snr_cnt += 1;
                    }
                }
            }
        }
    }

    (
        finalize_empirical_channel_gains(&mut samples, high_snr_cnt, total_midtone_cnt, nominal_gain),
        alt_black_offset,
    )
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
    /// Estimated normalized read-noise std for `-EV` frames (0.0 for 0-EV / +EV).
    alt_noise_std: f32,
    /// Round 111: Estimated per-Bayer-channel dynamic black-level drift in normalized units
    /// (`vn_corrected = vn - alt_black_offset[sub]`) for `-EV` frames (0.0 for 0-EV / +EV).
    alt_black_offset: [f32; 4],
}

struct ActiveSlabView<'a> {
    view: FastRawWindow<'a>,
    meta: &'a ActiveFrameMeta,
}

#[derive(Default)]
struct WolaStripScratch {
    local_raw_max: Vec<f32>,
    local_raw_peak_sub: Vec<u8>,
    local_sat_cell: Vec<f32>,
    local_sat_smooth: Vec<f32>,
    ref_planes: [Vec<f32>; 4],
    acc_vals: [Vec<f32>; 4],
    acc_ws: [Vec<f32>; 4],
    strip_denoised: Vec<f32>,
    strip_raw_rec: Vec<f32>,
    strip_ch_snr: Vec<f32>,
    strip_sat0_w: Vec<f32>,
    strip_sat_ceil: Vec<f32>,
    cell_err_w: Vec<f32>,
    cell_err_ratio: Vec<f32>,
    despeckle_buf: Vec<f32>,
}

#[inline]
fn build_block_starts(len: usize) -> Vec<usize> {
    let mut starts: Vec<usize> = (0..=len.saturating_sub(8)).step_by(4).collect();
    if starts.last().copied() != Some(len - 8) {
        starts.push(len - 8);
    }
    starts
}

pub(crate) fn prepare_tile_fusion_confs(align: &TileAlignment, role: FrameRole) -> Vec<f32> {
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
            let r_nr = align.residual_nonrigid.get(tid).copied().unwrap_or(0.0);
            let (nr_lo, nr_hi, nr_hard) = if role == FrameRole::HighlightMinusEv {
                (1.25_f32, 2.35_f32, 2.50_f32)
            } else {
                (0.95_f32, 1.90_f32, 2.10_f32)
            };
            if r_nr > nr_hard {
                w_c = 0.0;
            } else if r_nr > nr_lo {
                w_c *= 1.0 - smoothstep(nr_lo, nr_hi, r_nr);
            }
            if w_c > 0.0 {
                let mut touches_motion = false;
                let mut touches_shear = false;
                let mut touches_nonrigid = false;
                let (cur_dy, cur_dx) = align.shifts_f[tid];
                for ny in ty.saturating_sub(1)..=(ty + 1).min(align.tiles_y - 1) {
                    for nx in tx.saturating_sub(1)..=(tx + 1).min(align.tiles_x - 1) {
                        if ny == ty && nx == tx {
                            continue;
                        }
                        let nid = ny * align.tiles_x + nx;
                        if !align.is_info_flags[nid] {
                            continue;
                        }
                        let n_nr = align.residual_nonrigid.get(nid).copied().unwrap_or(0.0);
                        if n_nr > nr_hi {
                            touches_nonrigid = true;
                        }
                        let is_ortho = ny == ty || nx == tx;
                        if is_ortho && align.confidences[nid] < 0.35 {
                            touches_motion = true;
                        } else if role != FrameRole::HighlightMinusEv
                            && align.is_info_flags[tid]
                            && align.confidences[tid] >= 0.50
                            && align.confidences[nid] >= 0.50
                        {
                            let (ndy, ndx) = align.shifts_f[nid];
                            let d2 = (cur_dy - ndy) * (cur_dy - ndy)
                                + (cur_dx - ndx) * (cur_dx - ndx);
                            if d2 > 2.5 * 2.5 {
                                touches_shear = true;
                            }
                        }
                    }
                }
                if touches_nonrigid {
                    w_c = if r_nr > 0.90 { 0.0 } else { w_c * 0.20 };
                }
                if touches_motion {
                    w_c *= 0.40;
                }
                if touches_shear {
                    w_c *= 0.25;
                }
                if role != FrameRole::HighlightMinusEv && w_c < 0.15 {
                    w_c = 0.0;
                }
            }
            fusion_confs[tid] = w_c;
        }
    }
    fusion_confs
}

#[allow(clippy::too_many_arguments)]
fn run_streaming_wola_slab<R: RawFramePixels + Sync>(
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
    true_clip_ceil: f32,
    win1d: &[f32; 8],
) -> (usize, u64) {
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
                scratch.local_raw_peak_sub.clear();
                scratch.local_raw_peak_sub.resize(cell_cnt, 0);
                let local_raw_max = &mut scratch.local_raw_max;
                let local_raw_peak_sub = &mut scratch.local_raw_peak_sub;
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
                        let mut m = v00;
                        let mut pk = 0_u8;
                        if v01 > m { m = v01; pk = 1; }
                        if v10 > m { m = v10; pk = 2; }
                        if v11 > m { m = v11; pk = 3; }
                        local_raw_max[c_off + cx] = m;
                        local_raw_peak_sub[c_off + cx] = pk;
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
                                // Round 163: Only dilate highlight mask onto pixels already on the highlight
                                // shoulder (c_val >= 0.42); dark pixels adjacent to bright lights must stay
                                // on clean 0-EV instead of being forced into narrower/noisier -EV frames.
                                let dil_w = smoothstep(0.76, 0.90, nb_max) * smoothstep(0.42, 0.70, c_val);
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
                scratch.strip_sat_ceil.clear();
                scratch.strip_sat_ceil.resize(strip_len, 0.0);
            }
            let local_raw_max = &scratch.local_raw_max;
            let local_raw_peak_sub = &scratch.local_raw_peak_sub;
            let local_sat_smooth = &scratch.local_sat_smooth;

            // Round 163: Joint 2x2 Bayer 4-subplane 8x8 DCT WOLA fusion.
            // All 4 subplanes (R/Gr/Gb/B) share a unified soft saturation mask, unified valid_frac,
            // and unified worst-case cross-channel Wiener weight `wk_joint`, plus a spatial Gibbs
            // undershoot envelope clamp on `out_blk` so bright highlight steps never produce 1px
            // black outlines or 16x16 rainbow/magenta/cyan monster blocks.
            let joint_sw = cell_w;
            let joint_sh = cell_h;
            let joint_py_start = strip_y0 / 2;
            let joint_py_end = ((strip_y1 + 1) / 2).min(joint_sh);
            let mut joint_buf_y0 = joint_py_start;
            let mut joint_buf_h = 0_usize;
            let joint_wola_active = !active_views.is_empty() && joint_sw >= 8 && joint_sh >= 8 && joint_py_start < joint_py_end;

            if joint_wola_active {
                let x_starts = &sub_x_starts[1]; // built for w / 2 == cell_w
                let all_y = &sub_y_starts[2];    // built for h / 2 == cell_h
                let first_idx = all_y.partition_point(|&by| by + 8 <= joint_py_start);
                let mut last_idx = first_idx;
                while last_idx < all_y.len() && all_y[last_idx] < joint_py_end {
                    last_idx += 1;
                }
                let overlap_y = &all_y[first_idx..last_idx];
                joint_buf_y0 = overlap_y.first().copied().unwrap_or(joint_py_start).min(joint_py_start);
                let joint_buf_y1 = overlap_y
                    .last()
                    .map(|&b| b + 8)
                    .unwrap_or(joint_py_end)
                    .max(joint_py_end)
                    .min(joint_sh);
                joint_buf_h = joint_buf_y1 - joint_buf_y0;
                let plane_len = joint_sw * joint_buf_h;

                for c in 0..4_usize {
                    let oy = c / 2;
                    let ox = c % 2;
                    let rb = ref_black_arr[c];
                    let ri = ref_inv_arr[c];
                    scratch.ref_planes[c].clear();
                    scratch.ref_planes[c].resize(plane_len, 0.0);
                    let rp = &mut scratch.ref_planes[c];
                    for lpy in 0..joint_buf_h {
                        let y = (joint_buf_y0 + lpy) * 2 + oy;
                        let src_off = y * w;
                        let p_off = lpy * joint_sw;
                        for px in 0..joint_sw {
                            let x = px * 2 + ox;
                            rp[p_off + px] = (ref_f.sample_f32(src_off + x) - rb) * ri;
                        }
                    }
                    scratch.acc_vals[c].clear();
                    scratch.acc_vals[c].resize(plane_len, 0.0);
                    scratch.acc_ws[c].clear();
                    scratch.acc_ws[c].resize(plane_len, 0.0);
                }

                let mut ref_blks = [[0.0_f32; 64]; 4];
                let mut alt_blks = [[0.0_f32; 64]; 4];
                let mut alt_peak_blk = [0.0_f32; 64];
                let mut env_min = [[0.0_f32; 64]; 4];
                let mut env_max = [[0.0_f32; 64]; 4];
                let mut tmp_blk = [0.0_f32; 64];
                let mut ref_dcts = [[0.0_f32; 64]; 4];
                let mut alt_dcts = [[0.0_f32; 64]; 4];
                let mut sum_dcts = [[0.0_f32; 64]; 4];
                let mut wgt_dct = [0.0_f32; 64];
                let mut out_blk = [0.0_f32; 64];

                const C_FREQ_FLAT: [f32; 64] = [
                    4.5, 3.0, 3.0, 2.2, 2.2, 2.2, 2.2, 2.2,
                    3.0, 3.0, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                    3.0, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                    2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                    2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                    2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                    2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                    2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2,
                ];
                const C_FREQ_TEX: [f32; 64] = [
                    4.5, 2.8, 2.4, 1.2, 1.0, 0.55, 0.55, 0.55,
                    2.8, 2.4, 1.2, 1.0, 0.55, 0.55, 0.55, 0.55,
                    2.4, 1.2, 1.0, 0.55, 0.55, 0.55, 0.55, 0.55,
                    1.2, 1.0, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55,
                    1.0, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55,
                    0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55,
                    0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55,
                    0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55, 0.55,
                ];
                const PLUS_HF_ROLLOFF_COMP: [f32; 64] = [
                    0.00, 0.00, 0.35, 0.70, 0.85, 0.88, 0.88, 0.88,
                    0.00, 0.35, 0.70, 0.85, 0.88, 0.88, 0.88, 0.88,
                    0.35, 0.70, 0.85, 0.88, 0.88, 0.88, 0.88, 0.88,
                    0.70, 0.85, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88,
                    0.85, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88,
                    0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88,
                    0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88,
                    0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88, 0.88,
                ];
                const HF_MASK: [f32; 64] = [
                    0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                ];

                for &by in overlap_y {
                    let center_hy = (by + 4).min(hh.saturating_sub(1));
                    for &bx in x_starts {
                        let center_hx = (bx + 4).min(hw.saturating_sub(1));

                        let mut ref_mean = [0.0_f32; 4];
                        let mut ref_unsat_cnt = [0_usize; 4];
                        let mut cell_blk_max = 0.0_f32;
                        for dy in 0..8 {
                            let p_off = (by - joint_buf_y0 + dy) * joint_sw + bx;
                            let row_off = dy * 8;
                            for dx in 0..8 {
                                let idx = row_off + dx;
                                let mut cmax = 0.0_f32;
                                for c in 0..4_usize {
                                    let v0 = scratch.ref_planes[c][p_off + dx];
                                    ref_blks[c][idx] = v0;
                                    env_min[c][idx] = v0;
                                    env_max[c][idx] = v0;
                                    if v0 < 0.90 {
                                        ref_mean[c] += v0.max(0.0);
                                        ref_unsat_cnt[c] += 1;
                                    }
                                    if v0 > cmax {
                                        cmax = v0;
                                    }
                                }
                                if cmax > cell_blk_max {
                                    cell_blk_max = cmax;
                                }
                            }
                        }

                        let mut mean_v0 = [0.0_f32; 4];
                        let mut ref_var = [0.0_f32; 4];
                        let mut inv_ref_var = [0.0_f32; 4];
                        let mut max_mean_v0 = 0.0_f32;
                        for c in 0..4_usize {
                            let mv = if ref_unsat_cnt[c] > 0 {
                                ref_mean[c] / ref_unsat_cnt[c] as f32
                            } else {
                                0.95
                            };
                            mean_v0[c] = mv;
                            if mv > max_mean_v0 {
                                max_mean_v0 = mv;
                            }
                            let rv = (sigma_read_sq + shot_slope * mv.max(0.002)).max(1e-7);
                            ref_var[c] = rv;
                            inv_ref_var[c] = 1.0 / rv;
                            dct8x8_forward_fast(&ref_blks[c], &mut ref_dcts[c]);
                            sum_dcts[c].copy_from_slice(&ref_dcts[c]);
                        }
                        wgt_dct.fill(1.0);

                        let eff_shadow_luma = max_mean_v0.max(0.35 * cell_blk_max);
                        let shadow_blend = 1.0 - smoothstep(0.04, 0.14, eff_shadow_luma);
                        let plus_ev_cap = 2.0 + 3.0 * shadow_blend;
                        let ref_read_std = sigma_read_sq.sqrt();
                        let shadow_tex_gate = smoothstep(
                            (2.0 * ref_read_std).max(0.008),
                            (5.5 * ref_read_std).max(0.028),
                            max_mean_v0.max(0.5 * cell_blk_max),
                        );
                        let dark_bilinear_only = max_mean_v0 < 0.020 && cell_blk_max < 0.060;

                        let mut c_k_arr = C_FREQ_FLAT;
                        let mut plus_scale_arr = [1.0_f32; 64];
                        let mut hf_tex_arr = [0.0_f32; 64];
                        let block_has_tex = shadow_tex_gate > 1e-4;
                        if block_has_tex {
                            for k in 1..64 {
                                let snr = (ref_dcts[0][k] * ref_dcts[0][k] * inv_ref_var[0])
                                    .max(ref_dcts[1][k] * ref_dcts[1][k] * inv_ref_var[1])
                                    .max(ref_dcts[2][k] * ref_dcts[2][k] * inv_ref_var[2])
                                    .max(ref_dcts[3][k] * ref_dcts[3][k] * inv_ref_var[3]);
                                let t = ((snr - 4.0) * (1.0 / 12.0)).clamp(0.0, 1.0);
                                let tw = shadow_tex_gate * (t * t * (3.0 - 2.0 * t));
                                c_k_arr[k] = C_FREQ_FLAT[k] + (C_FREQ_TEX[k] - C_FREQ_FLAT[k]) * tw;
                                plus_scale_arr[k] = 1.0 - tw * PLUS_HF_ROLLOFF_COMP[k];
                                hf_tex_arr[k] = tw * HF_MASK[k];
                            }
                        }

                        for af in active_views {
                            let m = af.meta;
                            if m.gain_to_ref > 1.25 {
                                continue;
                            }
                            let ty = (center_hy / m.align.tile_size).min(m.align.tiles_y - 1);
                            let tx = (center_hx / m.align.tile_size).min(m.align.tiles_x - 1);
                            let tid = ty * m.align.tiles_x + tx;
                            let tsf = m.align.tile_size as f32;
                            let gy = ((center_hy as f32 + 0.5) / tsf - 0.5)
                                .clamp(0.0, (m.align.tiles_y - 1) as f32);
                            let gx = ((center_hx as f32 + 0.5) / tsf - 0.5)
                                .clamp(0.0, (m.align.tiles_x - 1) as f32);
                            let ty0 = gy.floor() as usize;
                            let tx0 = gx.floor() as usize;
                            let ty1 = (ty0 + 1).min(m.align.tiles_y - 1);
                            let tx1 = (tx0 + 1).min(m.align.tiles_x - 1);
                            let fy_t = gy - ty0 as f32;
                            let fx_t = gx - tx0 as f32;
                            let id00 = ty0 * m.align.tiles_x + tx0;
                            let id01 = ty0 * m.align.tiles_x + tx1;
                            let id10 = ty1 * m.align.tiles_x + tx0;
                            let id11 = ty1 * m.align.tiles_x + tx1;
                            let w00_b = (1.0 - fy_t) * (1.0 - fx_t);
                            let w01_b = (1.0 - fy_t) * fx_t;
                            let w10_b = fy_t * (1.0 - fx_t);
                            let w11_b = fy_t * fx_t;
                            let mut conf = w00_b * m.fusion_confs[id00]
                                + w01_b * m.fusion_confs[id01]
                                + w10_b * m.fusion_confs[id10]
                                + w11_b * m.fusion_confs[id11];
                            if conf <= 1e-3 {
                                continue;
                            }
                            // Round 210: Reject/attenuate blocks straddling opposing rotational shift corners
                            // before bilinear interpolation averages opposite vectors toward (0, 0).
                            {
                                let corner_ids = [id00, id01, id10, id11];
                                let mut max_c_d2 = 0.0_f32;
                                for ci in 0..4 {
                                    let cid_i = corner_ids[ci];
                                    if m.fusion_confs[cid_i] <= 0.25 || !m.align.is_info_flags[cid_i] {
                                        continue;
                                    }
                                    let si = m.align.shifts_f[cid_i];
                                    for cj in (ci + 1)..4 {
                                        let cid_j = corner_ids[cj];
                                        if m.fusion_confs[cid_j] <= 0.25 || !m.align.is_info_flags[cid_j] {
                                            continue;
                                        }
                                        let sj = m.align.shifts_f[cid_j];
                                        let d2 = (si.0 - sj.0) * (si.0 - sj.0)
                                            + (si.1 - sj.1) * (si.1 - sj.1);
                                        if d2 > max_c_d2 {
                                            max_c_d2 = d2;
                                        }
                                    }
                                }
                                if max_c_d2 > 2.2 * 2.2 {
                                    conf *= 1.0 - smoothstep(2.2, 3.8, max_c_d2.sqrt());
                                    if conf <= 1e-3 {
                                        continue;
                                    }
                                }
                            }
                            let (dy_f, dx_f) = {
                                let mut w00 = w00_b * m.fusion_confs[id00].max(1e-3);
                                let mut w01 = w01_b * m.fusion_confs[id01].max(1e-3);
                                let mut w10 = w10_b * m.fusion_confs[id10].max(1e-3);
                                let mut w11 = w11_b * m.fusion_confs[id11].max(1e-3);
                                let ws = w00 + w01 + w10 + w11;
                                if ws > 1e-6 {
                                    let inv = 1.0 / ws;
                                    w00 *= inv;
                                    w01 *= inv;
                                    w10 *= inv;
                                    w11 *= inv;
                                    (
                                        w00 * m.align.shifts_f[id00].0
                                            + w01 * m.align.shifts_f[id01].0
                                            + w10 * m.align.shifts_f[id10].0
                                            + w11 * m.align.shifts_f[id11].0,
                                        w00 * m.align.shifts_f[id00].1
                                            + w01 * m.align.shifts_f[id01].1
                                            + w10 * m.align.shifts_f[id10].1
                                            + w11 * m.align.shifts_f[id11].1,
                                    )
                                } else {
                                    m.align.shifts_f[tid]
                                }
                            };
                            let dy_h = dy_f.round() as isize;
                            let dx_h = dx_f.round() as isize;
                            let subpx_frac = (dy_f - dy_f.round())
                                .abs()
                                .max((dx_f - dx_f.round()).abs());
                            let use_subpx = subpx_frac > 0.04;
                            let view = af.view;
                            let g_frame = m.gain_to_ref.max(0.03);
                            let is_plus_ev = g_frame < 0.95;

                            let plus_ev_sat_keep = if is_plus_ev {
                                let predicted_alt_peak = cell_blk_max / g_frame;
                                let keep = 1.0 - smoothstep(0.55, 0.85, predicted_alt_peak);
                                if keep <= 1e-3 {
                                    continue;
                                }
                                keep
                            } else {
                                1.0
                            };

                            alt_peak_blk.fill(0.0);
                            for c in 0..4_usize {
                                let oy = c / 2;
                                let ox = c % 2;
                                let emp_g = m.empirical_gains[c];
                                if use_subpx {
                                    view.load_block_8x8_subpx_raw(
                                        by, bx, dy_f, dx_f, oy, ox, c, joint_sh, joint_sw, h, w,
                                        emp_g, &ref_blks[c], &mut alt_blks[c], &mut alt_peak_blk, dark_bilinear_only,
                                    );
                                } else {
                                    view.load_block_8x8_int_raw(
                                        by, bx, dy_h, dx_h, oy, ox, c, h, w,
                                        emp_g, &ref_blks[c], &mut alt_blks[c], &mut alt_peak_blk,
                                    );
                                }
                            }

                            // Unified 2x2-cell soft saturation ramp across all 4 Bayer subplanes.
                            let mut valid_w_sum = 0.0_f32;
                            for idx in 0..64 {
                                let pk = alt_peak_blk[idx];
                                if pk >= 0.94 {
                                    for c in 0..4_usize {
                                        alt_blks[c][idx] = ref_blks[c][idx];
                                    }
                                } else if pk > 0.84 {
                                    let s = smoothstep(0.84, 0.94, pk);
                                    let keep = 1.0 - s;
                                    for c in 0..4_usize {
                                        alt_blks[c][idx] = alt_blks[c][idx] * keep + ref_blks[c][idx] * s;
                                    }
                                    valid_w_sum += keep;
                                } else {
                                    valid_w_sum += 1.0;
                                }
                            }
                            if valid_w_sum < 24.0 {
                                continue;
                            }
                            let valid_frac = valid_w_sum * (1.0 / 64.0);

                            let mut diff_var = [0.0_f32; 4];
                            for c in 0..4_usize {
                                dct8x8_forward_fast(&alt_blks[c], &mut alt_dcts[c]);
                                let gc = m.empirical_gains[c];
                                let alt_var_scaled = (sigma_read_sq * gc * gc
                                    + shot_slope * gc * mean_v0[c].max(0.002))
                                .max(1e-7);
                                diff_var[c] = ref_var[c] + alt_var_scaled;
                            }

                            let w_snr = if is_plus_ev {
                                (1.0 / g_frame.max(0.06)).powf(0.5 + 0.35 * shadow_blend).min(plus_ev_cap)
                            } else {
                                (1.0 / g_frame).clamp(0.12, 1.0)
                            };
                            let base_w = conf * valid_frac * w_snr * plus_ev_sat_keep;

                            let mut dc_wk = 0.0_f32;
                            let blk_coh_for_env: f32;
                            if !block_has_tex {
                                let mean_dv = 0.25 * (diff_var[0] + diff_var[1] + diff_var[2] + diff_var[3]);
                                let mut r2_arr = [0.0_f32; 64];
                                let mut e_diff_ac = 0.0_f32;
                                let mut mismatch_ac = 0_u32;
                                for k in 0..64 {
                                    let cf = C_FREQ_FLAT[k];
                                    let d0 = alt_dcts[0][k] - ref_dcts[0][k];
                                    let d1 = alt_dcts[1][k] - ref_dcts[1][k];
                                    let d2 = alt_dcts[2][k] - ref_dcts[2][k];
                                    let d3 = alt_dcts[3][k] - ref_dcts[3][k];
                                    let r2 = ((d0 * d0) / (cf * diff_var[0]))
                                        .max((d1 * d1) / (cf * diff_var[1]))
                                        .max((d2 * d2) / (cf * diff_var[2]))
                                        .max((d3 * d3) / (cf * diff_var[3]));
                                    r2_arr[k] = r2;
                                    if k > 0 {
                                        e_diff_ac += 0.25 * (d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3);
                                        if r2 > 25.0 {
                                            mismatch_ac += 1;
                                        }
                                    }
                                }
                                // Round 210: Even when reference block is flat (e.g., background next to
                                // a spinning blade), a rotated blade entering the alt block injects strong
                                // AC energy; couple that mismatch back to DC/LF to prevent translucent ghosts.
                                let flat_coh = if e_diff_ac > 63.0 * 16.0 * mean_dv {
                                    let rho_flat = e_diff_ac / (63.0 * 16.0 * mean_dv);
                                    (1.0 - smoothstep(1.2, 3.0, rho_flat))
                                        .min(1.0 - smoothstep(10.0, 22.0, mismatch_ac as f32))
                                } else {
                                    1.0
                                };
                                blk_coh_for_env = flat_coh;
                                if flat_coh > 1e-4 {
                                    let eff_flat_w = base_w * flat_coh;
                                    for k in 0..64 {
                                        let wk = eff_flat_w / (1.0 + r2_arr[k]);
                                        if k == 0 {
                                            dc_wk = wk;
                                        }
                                        sum_dcts[0][k] += wk * alt_dcts[0][k];
                                        sum_dcts[1][k] += wk * alt_dcts[1][k];
                                        sum_dcts[2][k] += wk * alt_dcts[2][k];
                                        sum_dcts[3][k] += wk * alt_dcts[3][k];
                                        wgt_dct[k] += wk;
                                    }
                                }
                            } else {
                                let tile_err = w00_b * m.align.tile_errs[id00]
                                    + w01_b * m.align.tile_errs[id01]
                                    + w10_b * m.align.tile_errs[id10]
                                    + w11_b * m.align.tile_errs[id11];
                                let hf_err_comp = 0.65 * smoothstep(0.015, 0.045, tile_err);
                                // Round 199 / 210: Energy-weighted AC mismatch + HF-to-DC coherence coupling.
                                // Sparse rotating edges (spokes, fan blades) concentrate energy in 6..16 AC
                                // modes; weighting by AC energy catches them immediately and couples to DC/LF
                                // so HF rejection never leaves behind a translucent LF halo. Also active in
                                // dark textures via noise-variance-scaled denominator (no <0.10 blind spot).
                                let mean_dv = 0.25 * (diff_var[0] + diff_var[1] + diff_var[2] + diff_var[3]);
                                let mut r2_arr = [0.0_f32; 64];
                                let mut mismatch_ac = 0_u32;
                                let mut e_ref_ac = 0.0_f32;
                                let mut e_diff_ac = 0.0_f32;
                                let mut hf_r2_num = 0.0_f32;
                                let mut hf_r2_den = 0.0_f32;
                                for k in 0..64 {
                                    let cf = c_k_arr[k];
                                    let d0 = alt_dcts[0][k] - ref_dcts[0][k];
                                    let d1 = alt_dcts[1][k] - ref_dcts[1][k];
                                    let d2 = alt_dcts[2][k] - ref_dcts[2][k];
                                    let d3 = alt_dcts[3][k] - ref_dcts[3][k];
                                    let r2 = ((d0 * d0) / (cf * diff_var[0]))
                                        .max((d1 * d1) / (cf * diff_var[1]))
                                        .max((d2 * d2) / (cf * diff_var[2]))
                                        .max((d3 * d3) / (cf * diff_var[3]));
                                    r2_arr[k] = r2;
                                    if k > 0 {
                                        if r2 > 25.0 {
                                            mismatch_ac += 1;
                                        }
                                        let rp = 0.25
                                            * (ref_dcts[0][k] * ref_dcts[0][k]
                                                + ref_dcts[1][k] * ref_dcts[1][k]
                                                + ref_dcts[2][k] * ref_dcts[2][k]
                                                + ref_dcts[3][k] * ref_dcts[3][k]);
                                        let dp = 0.25 * (d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3);
                                        e_ref_ac += rp;
                                        e_diff_ac += dp;
                                        if HF_MASK[k] > 0.0 {
                                            hf_r2_num += dp;
                                            hf_r2_den += rp;
                                        }
                                    }
                                }
                                let blk_luma_max = mean_v0[0]
                                    .max(mean_v0[1])
                                    .max(mean_v0[2])
                                    .max(mean_v0[3]);
                                let coh_cnt = if blk_luma_max >= 0.10 {
                                    1.0 - smoothstep(16.0, 28.0, mismatch_ac as f32)
                                } else {
                                    1.0 - smoothstep(22.0, 36.0, mismatch_ac as f32)
                                };
                                let has_sig_ac = e_ref_ac.max(e_diff_ac) > 63.0 * 6.0 * mean_dv;
                                let coh_rho = if has_sig_ac {
                                    let rho = e_diff_ac / (e_ref_ac + 63.0 * 6.0 * mean_dv);
                                    1.0 - smoothstep(0.65, 1.25, rho)
                                } else {
                                    1.0
                                };
                                let coh_hf = if hf_r2_den.max(hf_r2_num) > 24.0 * mean_dv {
                                    let hf_rho = hf_r2_num / (hf_r2_den + 24.0 * mean_dv);
                                    1.0 - smoothstep(0.70, 1.30, hf_rho)
                                } else {
                                    1.0
                                };
                                let block_coherence = coh_cnt.min(coh_rho).min(coh_hf);
                                blk_coh_for_env = block_coherence;
                                if block_coherence > 1e-4 {
                                    let eff_base_w = base_w * block_coherence;
                                    for k in 0..64 {
                                        let r2 = r2_arr[k];
                                        let freq_scale = if is_plus_ev {
                                            plus_scale_arr[k] * (1.0 - hf_tex_arr[k] * hf_err_comp)
                                        } else {
                                            1.0 - hf_tex_arr[k] * hf_err_comp
                                        };
                                        let wk = (eff_base_w * freq_scale) / (1.0 + r2);
                                        if k == 0 {
                                            dc_wk = wk;
                                        }
                                        sum_dcts[0][k] += wk * alt_dcts[0][k];
                                        sum_dcts[1][k] += wk * alt_dcts[1][k];
                                        sum_dcts[2][k] += wk * alt_dcts[2][k];
                                        sum_dcts[3][k] += wk * alt_dcts[3][k];
                                        wgt_dct[k] += wk;
                                    }
                                }
                            }

                            // Track spatial envelope only from high-coherence accepted frames so
                            // rejected/ghosted blocks never widen the Gibbs clamp envelope.
                            if cell_blk_max >= 0.35 && dc_wk > 0.25 && blk_coh_for_env > 0.70 {
                                let accept_alpha = (dc_wk / (1.0 + dc_wk)).clamp(0.0, 1.0);
                                for c in 0..4_usize {
                                    for idx in 0..64 {
                                        let av = ref_blks[c][idx] * (1.0 - accept_alpha)
                                            + alt_blks[c][idx] * accept_alpha;
                                        if av < env_min[c][idx] {
                                            env_min[c][idx] = av;
                                        }
                                        if av > env_max[c][idx] {
                                            env_max[c][idx] = av;
                                        }
                                    }
                                }
                            }
                        }

                        let clamp_gibbs = cell_blk_max >= 0.35;
                        for c in 0..4_usize {
                            for k in 0..64 {
                                tmp_blk[k] = sum_dcts[c][k] / wgt_dct[k].max(1e-6);
                            }
                            dct8x8_inverse_fast(&tmp_blk, &mut out_blk);

                            if clamp_gibbs {
                                for idx in 0..64 {
                                    let rv = ref_blks[c][idx];
                                    let sig = (sigma_read_sq + shot_slope * rv.max(0.0)).sqrt();
                                    let margin = (2.8 * sig).clamp(0.008, 0.06);
                                    let mut lo = env_min[c][idx] - margin;
                                    if cell_blk_max >= 0.50 && rv >= -0.005 {
                                        lo = lo.max(0.0);
                                    }
                                    let hi = env_max[c][idx] + margin;
                                    out_blk[idx] = out_blk[idx].clamp(lo, hi);
                                }
                            }

                            let acc_v = &mut scratch.acc_vals[c];
                            let acc_w = &mut scratch.acc_ws[c];
                            for dy in 0..8 {
                                let wy = win1d[dy];
                                let p_off = (by - joint_buf_y0 + dy) * joint_sw + bx;
                                for dx in 0..8 {
                                    let ww = wy * win1d[dx];
                                    acc_v[p_off + dx] += ww * out_blk[dy * 8 + dx];
                                    acc_w[p_off + dx] += ww;
                                }
                            }
                        }
                    }
                }
            }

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

                if !joint_wola_active {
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

                let buf_y0 = joint_buf_y0;
                let ref_plane = &scratch.ref_planes[sub_idx];
                let acc_val = &scratch.acc_vals[sub_idx];
                let acc_w = &scratch.acc_ws[sub_idx];

                // Finalize rows [py_start..py_end) directly into output strip chunk
                for py in py_start..py_end {
                    let y = py * 2 + oy;
                    let hy = (y / 2).min(hh.saturating_sub(1));
                    let in_joint_y = py >= buf_y0 && (py - buf_y0) < joint_buf_h;
                    let p_off = py.saturating_sub(buf_y0) * joint_sw;
                    let out_off = (y - strip_y0) * w;
                    let src_off = y * w;
                    for px in 0..sw {
                        let x = px * 2 + ox;
                        let (v0, denoised) = if in_joint_y && px < joint_sw {
                            let idx = p_off + px;
                            let v = ref_plane[idx];
                            let d = if acc_w[idx] > 1e-6 {
                                acc_val[idx] / acc_w[idx]
                            } else {
                                v
                            };
                            (v, d)
                        } else {
                            let v = (ref_f.sample_f32(src_off + x) - ref_black) * ref_inv;
                            (v, v)
                        };
                        if !strip_has_highlights {
                            chunk[out_off + x] = denoised.clamp(-0.08, effective_headroom);
                            continue;
                        }
                        let (cell_v0_raw, cell_peak_sub) = if cell_w > 0 && cell_h > 0 {
                            let lcy = py.min(cell_h - 1) - src_cy0;
                            let cidx = lcy * cell_w + px.min(cell_w - 1);
                            (local_raw_max[cidx], local_raw_peak_sub[cidx] as usize)
                        } else {
                            (v0, sub_idx)
                        };
                        // Round 111: Bounded sub-cell bilinear sat0_w clamped within +-0.10 of the
                        // cell-coherent value. Eliminates both 2x2 blocky stair-steps on diagonal
                        // signboard text AND 1px cross-channel color zipper on steep LED edges.
                        let sat0_w = if cell_w > 0 && cell_h > 0 {
                            let lcy = py.min(cell_h - 1) - src_cy0;
                            let cx_c = px.min(cell_w - 1);
                            let w_cell = local_sat_smooth[lcy * cell_w + cx_c];
                            let w_sub = if cell_w >= 2 && cell_h >= 2 {
                                let ny = if oy == 0 {
                                    lcy.saturating_sub(1)
                                } else {
                                    (lcy + 1).min(local_sat_smooth.len() / cell_w - 1)
                                };
                                let nx = if ox == 0 {
                                    cx_c.saturating_sub(1)
                                } else {
                                    (cx_c + 1).min(cell_w - 1)
                                };
                                let w_h = 0.75 * w_cell + 0.25 * local_sat_smooth[lcy * cell_w + nx];
                                let w_v = 0.75 * local_sat_smooth[ny * cell_w + cx_c]
                                    + 0.25 * local_sat_smooth[ny * cell_w + nx];
                                let w_bi = 0.75 * w_h + 0.25 * w_v;
                                w_bi.clamp((w_cell - 0.10).max(0.0), (w_cell + 0.10).min(1.0))
                            } else {
                                w_cell
                            };
                            w_sub.min(1.0 - smoothstep(0.90, 0.96, cell_v0_raw))
                        } else {
                            1.0 - smoothstep(0.76, 0.92, v0)
                        };
                        scratch.strip_denoised[out_off + x] = denoised;
                        scratch.strip_sat0_w[out_off + x] = sat0_w;
                        if sat0_w >= 0.999 {
                            chunk[out_off + x] = denoised.clamp(-0.08, effective_headroom);
                            continue;
                        }

                        let hx = (x / 2).min(hw.saturating_sub(1));
                        let mut rec_w_sum = 0.0_f64;
                        let mut rec_v_sum = 0.0_f64;
                        let mut rec_snr_sum = 0.0_f64;
                        let mut rec_cell_peak_sum = 0.0_f64;
                        let mut max_eff_conf = 0.0_f32;
                        let mut sat_floor = 0.0_f32;
                        let mut sat_frame_ceil = 0.0_f32;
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

                            // Round 108: Use motion-boundary-penalized fusion_confs AND per-tile
                            // alignment residual quality decay so steadier brackets dominate shaky ones.
                            let f_conf = w00 * m.fusion_confs[id00]
                                + w01 * m.fusion_confs[id01]
                                + w10 * m.fusion_confs[id10]
                                + w11 * m.fusion_confs[id11];
                            let mut err_num = 0.0_f32;
                            let mut err_den = 0.0_f32;
                            for &(cid, cw) in &[(id00, w00), (id01, w01), (id10, w10), (id11, w11)] {
                                let te = m.align.tile_errs[cid];
                                if m.align.is_info_flags[cid] && te.is_finite() {
                                    err_num += cw * te;
                                    err_den += cw;
                                }
                            }
                            let err_q = if err_den > 1e-4 {
                                let local_err = err_num / err_den;
                                1.0 / (1.0 + (local_err / 0.085) * (local_err / 0.085))
                            } else {
                                1.0
                            };
                            let conf = f_conf * (0.25 + 0.75 * err_q);
                            if conf <= 1e-4 {
                                continue;
                            }
                            let tile_dy_f = w00 * m.align.shifts_f[id00].0
                                + w01 * m.align.shifts_f[id01].0
                                + w10 * m.align.shifts_f[id10].0
                                + w11 * m.align.shifts_f[id11].0;
                            let tile_dx_f = w00 * m.align.shifts_f[id00].1
                                + w01 * m.align.shifts_f[id01].1
                                + w10 * m.align.shifts_f[id10].1
                                + w11 * m.align.shifts_f[id11].1;
                            let (dy_f, dx_f, blob_conf) = m.align.sample_shift_with_blobs(
                                py as f32,
                                px as f32,
                                tile_dy_f,
                                tile_dx_f,
                                conf,
                            );
                            let conf = blob_conf;

                            let spy_f = py as f32 + dy_f;
                            let spx_f = px as f32 + dx_f;
                            let view = af.view;
                            // Round 199: Use coupled 4-subplane Catmull-Rom sampling on normal
                            // -EV brackets (gain <= 64) so all 4 Bayer channels share identical
                            // interpolation kernel weights on steep moving edges, eliminating
                            // false-color CFA zipper/confetti artifacts. For extreme -8EV/-10EV
                            // brackets (gain > 64), keep per-subplane bilinear/CR fallback so
                            // near-black channels do not pick up cubic quantization jitter.
                            let alt_cell_vals = if m.gain_to_ref <= 64.0 {
                                let Some(vals) = view.sample_cell_catmull_rom_coupled(
                                    spy_f, spx_f, sh, sw, h, w,
                                ) else {
                                    continue;
                                };
                                vals
                            } else {
                                let Some((vn_s, _)) = view.sample_subplane_catmull_rom(
                                    spy_f, spx_f, oy, ox, sub_idx, sh, sw, h, w,
                                ) else {
                                    continue;
                                };
                                let mut vals = [vn_s; 4];
                                for c_sub in 0..4_usize {
                                    if c_sub == sub_idx {
                                        continue;
                                    }
                                    if let Some(cv) = view.sample_subplane_bilinear(
                                        spy_f, spx_f, c_sub / 2, c_sub % 2, c_sub, sh, sw, h, w,
                                    ) {
                                        vals[c_sub] = cv;
                                    }
                                }
                                vals
                            };
                            let vn_raw = alt_cell_vals[sub_idx];
                            let alt_peak_ch_vn = alt_cell_vals[cell_peak_sub];
                            let alt_cell_max_vn = alt_cell_vals[0]
                                .max(alt_cell_vals[1])
                                .max(alt_cell_vals[2])
                                .max(alt_cell_vals[3]);

                            // Round 106/110/114: High-gain -EV highlight frames carry independent read noise.
                            // Short-circuit immediately when cell_peak_for_keep >= 0.14 (bright_peak_keep == 1.0,
                            // where the 3x3 filter output is multiplied by 0.0) and skip bilateral exp() when
                            // gain_gate == 0.0 (e.g. -3 EV frames with gain_to_ref <= 10).
                            let cell_peak_for_keep = alt_cell_max_vn.max(vn_raw).max(0.0);
                            let vn = if m.gain_to_ref >= 4.0 && cell_peak_for_keep < 0.14 && sh >= 3 && sw >= 3 {
                                let bright_peak_keep = smoothstep(0.06, 0.14, cell_peak_for_keep);
                                let spyc = (spy_f.round() as isize).clamp(0, (sh - 1) as isize);
                                let spxc = (spx_f.round() as isize).clamp(0, (sw - 1) as isize);
                                let mut nb = [0.0_f32; 9];
                                let mut k = 0_usize;
                                for ddy in -1_isize..=1 {
                                    let ny = (spyc + ddy).clamp(0, (sh - 1) as isize) as usize;
                                    let rny = (ny * 2 + oy).min(h.saturating_sub(1));
                                    for ddx in -1_isize..=1 {
                                        let nx = (spxc + ddx).clamp(0, (sw - 1) as isize) as usize;
                                        let rnx = (nx * 2 + ox).min(w.saturating_sub(1));
                                        nb[k] = view.sample_norm(rny, rnx, sub_idx);
                                        k += 1;
                                    }
                                }
                                let mut nb8_min = f32::INFINITY;
                                let mut nb8_max = f32::NEG_INFINITY;
                                for (idx9, &sv) in nb.iter().enumerate() {
                                    if idx9 == 4 {
                                        continue;
                                    }
                                    if sv < nb8_min {
                                        nb8_min = sv;
                                    }
                                    if sv > nb8_max {
                                        nb8_max = sv;
                                    }
                                }
                                let inv_sp = view.inv_span[sub_idx];
                                let gain_gate = smoothstep(10.0, 24.0, m.gain_to_ref);
                                if gain_gate <= 1e-4 {
                                    // -3 EV fast path: only spike clamp is active (vn_clean weight == 0)
                                    let approx_med = 0.5 * (nb8_min + nb8_max);
                                    let noise_sig = (3.5 * inv_sp).max(0.0035) + 0.03 * approx_med.max(0.0);
                                    let spike_tol = (2.0 * noise_sig).max(0.006);
                                    let raw_clamped = vn_raw.clamp(nb8_min - spike_tol, nb8_max + spike_tol);
                                    raw_clamped * (1.0 - bright_peak_keep) + vn_raw * bright_peak_keep
                                } else {
                                    // Fast 9-element median via sorting network (no slice::sort_by overhead)
                                    let mut s = nb;
                                    macro_rules! cswap {
                                        ($a:expr, $b:expr) => {
                                            if s[$a] > s[$b] { s.swap($a, $b); }
                                        };
                                    }
                                    cswap!(1, 2); cswap!(4, 5); cswap!(7, 8);
                                    cswap!(0, 1); cswap!(3, 4); cswap!(6, 7);
                                    cswap!(1, 2); cswap!(4, 5); cswap!(7, 8);
                                    cswap!(0, 3); cswap!(5, 8); cswap!(4, 7);
                                    cswap!(3, 6); cswap!(1, 4); cswap!(2, 5);
                                    cswap!(4, 7); cswap!(4, 2); cswap!(6, 4);
                                    cswap!(4, 2);
                                    let med = s[4];
                                    let noise_sig = (3.5 * inv_sp).max(0.0035) + 0.03 * med.max(0.0);
                                    let spike_tol = (2.0 * noise_sig).max(0.006);
                                    let raw_clamped = vn_raw.clamp(nb8_min - spike_tol, nb8_max + spike_tol);
                                    let vn_clamped = raw_clamped * (1.0 - bright_peak_keep) + vn_raw * bright_peak_keep;
                                    let nb8_span = (nb8_max - nb8_min).max(0.0);
                                    let flat_w = 1.0 - smoothstep(3.0 * noise_sig, 8.0 * noise_sig, nb8_span);
                                    let low_dn_lo = (16.0 * inv_sp).max(0.012);
                                    let low_dn_hi = (64.0 * inv_sp).max(0.050);
                                    let low_snr_denoise_w = (1.0 - smoothstep(low_dn_lo, low_dn_hi, med.max(0.0)))
                                        * flat_w
                                        * gain_gate
                                        * (1.0 - bright_peak_keep);
                                    if low_snr_denoise_w <= 1e-4 {
                                        vn_clamped
                                    } else {
                                        let inv_2s2 = 0.5 / (noise_sig * noise_sig).max(1e-8);
                                        let mut b_sum = 0.0_f32;
                                        let mut b_w = 0.0_f32;
                                        for (idx9, &sv) in nb.iter().enumerate() {
                                            let diff = sv - med;
                                            let u = diff * diff * inv_2s2;
                                            let rw = 1.0 / (1.0 + u + 0.5 * u * u);
                                            let sp_w = if idx9 == 4 {
                                                2.0_f32
                                            } else if (idx9 & 1) == 1 {
                                                1.0_f32
                                            } else {
                                                0.5_f32
                                            };
                                            let wt = rw * sp_w;
                                            b_sum += wt * sv;
                                            b_w += wt;
                                        }
                                        let vn_clean = if b_w > 1e-6 { b_sum / b_w } else { med };
                                        vn_clamped * (1.0 - low_snr_denoise_w) + vn_clean * low_snr_denoise_w
                                    }
                                }
                            } else {
                                vn_raw
                            };
                            let vn_pos = vn.max(0.0);
                            let emp_g = m.empirical_gains[sub_idx];
                            let vi = vn_pos * emp_g;

                            let sat_i_w = 1.0 - smoothstep(0.78, 0.94, alt_cell_max_vn);
                            if sat_i_w <= 1e-4 {
                                let frame_min_emp = m.empirical_gains[0]
                                    .min(m.empirical_gains[1])
                                    .min(m.empirical_gains[2])
                                    .min(m.empirical_gains[3]);
                                if frame_min_emp > sat_frame_ceil
                                    || ((frame_min_emp - sat_frame_ceil).abs() <= 1e-4
                                        && vi > sat_floor)
                                {
                                    sat_floor = vi;
                                    sat_frame_ceil = frame_min_emp;
                                }
                                continue;
                            }
                            let cell_inv_sp = view.inv_span[0]
                                .max(view.inv_span[1])
                                .max(view.inv_span[2])
                                .max(view.inv_span[3]);
                            // Round 109: Per-frame read-noise floor gate for -EV highlight frames.
                            // Prevents pure dark read noise in PWM-OFF LEDs or shifted night lights
                            // from multiplying by 64x and fooling consist_lo into replacing 0-EV cores
                            // with dark purple/blue noise or hollow black holes.
                            let sig_lo = (2.5 * m.alt_noise_std)
                                .max(2.5 * cell_inv_sp)
                                .clamp(0.0025, 0.014);
                            let sig_hi = (5.0 * m.alt_noise_std)
                                .max(6.0 * cell_inv_sp)
                                .clamp(0.007, 0.028);
                            let alt_sig_w = smoothstep(sig_lo, sig_hi, alt_cell_max_vn.max(0.0));

                            let cell_vi_est = alt_cell_max_vn * m.empirical_gains[cell_peak_sub];
                            let consist_ref = cell_v0_raw.max(0.15);
                            let consist_lo = smoothstep(consist_ref * 0.45, consist_ref * 0.68, cell_vi_est);
                            let clipped_relax = smoothstep(0.88, 0.94, cell_v0_raw);
                            let upper_allowed = cell_v0_raw * 1.45 + 0.12;
                            let consist_hi = (1.0 - smoothstep(upper_allowed, upper_allowed * 1.60, cell_vi_est))
                                .max(clipped_relax);
                            // Round 109: Cell-coherent primary saturated-channel consistency.
                            // Uses the 2x2 cell's dominant 0-EV channel (identical across all 4
                            // Bayer subchannels) so R/G/B never split across different frames,
                            // while rejecting PWM-OFF red LEDs where R=0 and only B has noise.
                            let ch_sat_consist = if cell_v0_raw >= 0.85 {
                                let peak_ch_vi = alt_peak_ch_vn.max(0.0) * m.empirical_gains[cell_peak_sub];
                                smoothstep(cell_v0_raw * 0.30, cell_v0_raw * 0.58, peak_ch_vi)
                            } else {
                                1.0
                            };
                            // Round 199: On unclipped/shoulder high-contrast edges (cell_v0_raw < 0.92),
                            // verify normalized 4-channel Bayer ratio agreement between warped -EV and
                            // 0EV reference so 1-3px misaligned moving boundaries fall back cleanly to 0EV.
                            let ch_ratio_consist = if cell_v0_raw >= 0.35
                                && cell_v0_raw < 0.92
                                && alt_cell_max_vn >= 0.06
                                && m.gain_to_ref <= 16.0
                            {
                                let by0 = (py * 2).min(h.saturating_sub(2));
                                let bx0 = (px * 2).min(w.saturating_sub(2));
                                let mut ref_cell = [0.0_f32; 4];
                                for c_sub in 0..4_usize {
                                    let ry = by0 + c_sub / 2;
                                    let rx = bx0 + c_sub % 2;
                                    ref_cell[c_sub] =
                                        ((ref_f.sample_f32(ry * w + rx) - ref_black_arr[c_sub])
                                            * ref_inv_arr[c_sub])
                                        .max(0.0);
                                }
                                let ref_max = ref_cell[0]
                                    .max(ref_cell[1])
                                    .max(ref_cell[2])
                                    .max(ref_cell[3])
                                    .max(1e-4);
                                let mut max_rdiff = 0.0_f32;
                                for c_sub in 0..4_usize {
                                    let r_ref = ref_cell[c_sub] / ref_max;
                                    let r_alt = alt_cell_vals[c_sub].max(0.0) / alt_cell_max_vn;
                                    let d = (r_ref - r_alt).abs();
                                    if d > max_rdiff {
                                        max_rdiff = d;
                                    }
                                }
                                let shoulder_relax = smoothstep(0.84, 0.92, cell_v0_raw);
                                (1.0 - smoothstep(0.30, 0.58, max_rdiff)).max(shoulder_relax)
                            } else {
                                1.0
                            };
                            let consist_w =
                                consist_lo * consist_hi * alt_sig_w * ch_sat_consist * ch_ratio_consist;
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
                                let cell_snr_w = smoothstep(
                                    (2.5 * cell_inv_sp).max(0.0025),
                                    (10.0 * cell_inv_sp).max(0.010),
                                    alt_cell_max_vn.max(0.0),
                                );
                                // Inverse-variance + SNR frame weighting: unsaturated, high-SNR mid-EV
                                // frames (e.g. -3/-5 EV) strongly dominate highlight shoulders over
                                // noisy deep -EV frames, handing off only as mid-EV saturates.
                                let g_f64 = (m.gain_to_ref as f64).max(1.0);
                                let snr_boost = 0.15 + 0.85 * cell_snr_w;
                                // Exclude sat_i_w from trust tracking: a frame near saturation
                                // is bright and valid (handing off to a deeper -EV), NOT dark/untrusted.
                                let eff_trust = consist_w;
                                if eff_trust > max_eff_conf {
                                    max_eff_conf = eff_trust;
                                }
                                let w_i = (conf * sat_i_w * consist_w * snr_boost) as f64 / (g_f64 * g_f64);
                                rec_w_sum += w_i;
                                rec_v_sum += w_i * ((vi * lift_scale) as f64);
                                rec_snr_sum += w_i * (ch_snr_w as f64);
                                rec_cell_peak_sum += w_i * ((cell_vi_est * lift_scale) as f64);
                            }
                        }
                        if rec_w_sum > 1e-12 && max_eff_conf > 0.08 {
                            // Round 107: Do NOT per-channel .max(sat_floor) when an unsaturated
                            // deeper -EV frame is active; splicing saturated shallower-frame
                            // channels onto deeper-frame channels creates iso-contour color bands.
                            // Round 109: Blend smoothly toward clean 0-EV when max_eff_conf is low
                            // so rec_v_sum / rec_w_sum never cancels low confidence into noise/black holes.
                            let raw_rec_v = (rec_v_sum / rec_w_sum) as f32;
                            let raw_cell_peak = (rec_cell_peak_sum / rec_w_sum) as f32;
                            // Round 110 / Round 168: Bloom-free shallow-to-deep -EV handoff
                            // (scale-invariant across 4/8/10/12+ EV multi-tier brackets).
                            // Only fall back to sat_floor when the deeper -EV frame drops into
                            // genuine PWM-OFF darkness (< 0.20..0.42x sat_frame_ceil); never lock
                            // bloomed mid-EV saturation shelves (e.g. 16.0 grey donut) on top of
                            // cleanly aligned deeper -EV transitions.
                            let floor_consist = if sat_frame_ceil > 1.25 {
                                smoothstep(sat_frame_ceil * 0.20, sat_frame_ceil * 0.42, raw_cell_peak)
                            } else {
                                1.0
                            };
                            let rec_trust = smoothstep(0.08, 0.35, max_eff_conf) * floor_consist;
                            let fallback_v = if sat_floor > denoised { sat_floor } else { denoised };
                            let rec_v = fallback_v * (1.0 - rec_trust) + raw_rec_v * rec_trust;
                            if sat_floor > denoised && rec_trust < 0.85 {
                                scratch.strip_sat_ceil[out_off + x] = sat_frame_ceil;
                            }
                            let avg_ch_snr = ((rec_snr_sum / rec_w_sum) as f32).clamp(0.0, 1.0);
                            scratch.strip_raw_rec[out_off + x] = rec_v;
                            scratch.strip_ch_snr[out_off + x] = avg_ch_snr;
                            chunk[out_off + x] = (sat0_w * denoised + (1.0 - sat0_w) * rec_v)
                                .clamp(-0.08, effective_headroom);
                        } else if sat_floor > denoised {
                            scratch.strip_raw_rec[out_off + x] = sat_floor;
                            scratch.strip_ch_snr[out_off + x] = 1.0;
                            scratch.strip_sat_ceil[out_off + x] = sat_frame_ceil;
                            chunk[out_off + x] = (sat0_w * denoised + (1.0 - sat0_w) * sat_floor)
                                .clamp(-0.08, effective_headroom);
                        } else {
                            if cell_v0_raw >= 0.88 && true_clip_ceil > 1.25 {
                                scratch.strip_sat_ceil[out_off + x] = 1.0_f32;
                            }
                            chunk[out_off + x] = denoised.clamp(-0.08, effective_headroom);
                        }
                    }
                }
            }

            // 2x2 Bayer cell-coherent chromaticity guard (Round 106: 3x3 cell-smoothed
            // gain_err eliminates cell-to-cell cell_scale jitter from noisy -EV subchannels):
            if strip_has_highlights && w >= 2 && strip_rows >= 2 {
                let c_rows = strip_rows / 2;
                let c_cols = w / 2;
                let c_total = c_rows * c_cols;
                scratch.cell_err_w.clear();
                scratch.cell_err_w.resize(c_total, 0.0);
                scratch.cell_err_ratio.clear();
                scratch.cell_err_ratio.resize(c_total, 0.0);

                // Pass A: accumulate per-2x2-cell unclipped reference ratios
                for cy_l in 0..c_rows {
                    let row0 = (cy_l * 2) * w;
                    let row1 = (cy_l * 2 + 1) * w;
                    let c_row_off = cy_l * c_cols;
                    for cx_l in 0..c_cols {
                        let x = cx_l * 2;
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
                            scratch.cell_err_w[c_row_off + cx_l] = err_w_sum;
                            scratch.cell_err_ratio[c_row_off + cx_l] = err_ratio_sum;
                        }
                    }
                }

                // Pass B: apply 3x3 cell-smoothed cell_scale + clipped low-SNR floor protection
                for cy_l in 0..c_rows {
                    let row0 = (cy_l * 2) * w;
                    let row1 = (cy_l * 2 + 1) * w;
                    for cx_l in 0..c_cols {
                        let x = cx_l * 2;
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
                        if !any_rec || min_sat0_w >= 0.999 {
                            continue;
                        }
                        let center_d_peak = scratch.strip_denoised[idxs[0]]
                            .max(scratch.strip_denoised[idxs[1]])
                            .max(scratch.strip_denoised[idxs[2]])
                            .max(scratch.strip_denoised[idxs[3]]);
                        let mut sm_w = 0.0_f32;
                        let mut sm_ratio = 0.0_f32;
                        let mut k_sum = 0.0_f32;
                        for dy_c in -1_isize..=1 {
                            let ny = (cy_l as isize + dy_c).clamp(0, (c_rows - 1) as isize) as usize;
                            let wy = if dy_c == 0 { 2.0_f32 } else { 1.0_f32 };
                            let n_off = ny * c_cols;
                            let n_r0 = (ny * 2) * w;
                            let n_r1 = (ny * 2 + 1) * w;
                            for dx_c in -1_isize..=1 {
                                let nx = (cx_l as isize + dx_c).clamp(0, (c_cols - 1) as isize) as usize;
                                let wx = if dx_c == 0 { 2.0_f32 } else { 1.0_f32 };
                                let edge_w = if dy_c == 0 && dx_c == 0 {
                                    1.0_f32
                                } else {
                                    let nx2 = nx * 2;
                                    let nb_d_peak = scratch.strip_denoised[n_r0 + nx2]
                                        .max(scratch.strip_denoised[n_r0 + nx2 + 1])
                                        .max(scratch.strip_denoised[n_r1 + nx2])
                                        .max(scratch.strip_denoised[n_r1 + nx2 + 1]);
                                    let dd = (nb_d_peak - center_d_peak) / 0.20;
                                    (-dd * dd).exp()
                                };
                                let kw = wy * wx * edge_w;
                                sm_w += kw * scratch.cell_err_w[n_off + nx];
                                sm_ratio += kw * scratch.cell_err_ratio[n_off + nx];
                                k_sum += kw;
                            }
                        }
                        let avg_err_w = if k_sum > 0.0 { sm_w / k_sum } else { 0.0 };
                        let cell_scale = if sm_w > 1e-4 {
                            let gain_err = sm_ratio / sm_w;
                            // Round 163: Extreme gain_err (> 1.8) on a highlight border indicates steep-edge
                            // subpixel mismatch rather than global gain drift; roll off ref_conf and raise
                            // the lower clamp to 0.55 so Pass B never punches a 1px dark/black outline.
                            let edge_guard = 1.0 - smoothstep(1.80, 3.00, gain_err);
                            let ref_conf = (avg_err_w / 0.35).clamp(0.0, 1.0) * edge_guard;
                            if gain_err > 1.08 {
                                let target_s = (1.0 / gain_err).clamp(0.55, 1.0);
                                let blend = smoothstep(1.08, 1.24, gain_err) * ref_conf;
                                1.0 - blend * (1.0 - target_s)
                            } else if gain_err < 0.92 && gain_err > 0.30 {
                                let target_s = (1.0 / gain_err).clamp(1.0, 1.50);
                                let blend = smoothstep(0.92, 0.76, gain_err) * ref_conf;
                                1.0 + blend * (target_s - 1.0)
                            } else {
                                1.0
                            }
                        } else {
                            1.0
                        };

                        let mut adj_arr = [0.0_f32; 4];
                        let mut safe_arr = [0.0_f32; 4];
                        let mut active_arr = [false; 4];
                        let mut d_peak = 0.0_f32;
                        let mut adj_peak = 0.0_f32;
                        for k in 0..4 {
                            let id = idxs[k];
                            let raw_r = scratch.strip_raw_rec[id];
                            let sw = scratch.strip_sat0_w[id];
                            if raw_r < 0.0 || sw >= 0.999 {
                                continue;
                            }
                            active_arr[k] = true;
                            let adj_r = raw_r * cell_scale;
                            adj_arr[k] = adj_r;
                            d_peak = d_peak.max(scratch.strip_denoised[id]);
                            adj_peak = adj_peak.max(adj_r);
                        }
                        // Uniform cell-wide saturation floor BEFORE keep_0ev_w: when 0-EV peak >= 0.82
                        // and -EV cell peak dipped below it, scale all 4 -EV channels uniformly so
                        // -EV chromaticity is preserved cleanly.
                        // Round 163: Extend uniform cell-wide brightness floor down to d_peak >= 0.55
                        // so -EV highlight handoff never dips darker than clean 0-EV on highlight rims.
                        if d_peak >= 0.55 && adj_peak > 1e-4 && adj_peak < d_peak * 0.94 {
                            let floor_ratio = 0.94 + 0.02 * smoothstep(0.55, 0.85, d_peak);
                            let u_scale = ((d_peak * floor_ratio) / adj_peak).min(2.0);
                            for k in 0..4 {
                                if active_arr[k] {
                                    adj_arr[k] *= u_scale;
                                }
                            }
                        }
                        // Synchronize clipped G channels with any unclipped R/B keep_0ev_w lift on
                        // steep highlight ramps where one sub-pixel exceeds d_peak while its sibling dips.
                        let mut max_unclipped_lift = 1.0_f32;
                        for k in 0..4 {
                            if !active_arr[k] {
                                continue;
                            }
                            let id = idxs[k];
                            let d = scratch.strip_denoised[id];
                            let adj_r = adj_arr[k];
                            let snr = scratch.strip_ch_snr[id];
                            let ch_unclipped_w = 1.0 - smoothstep(0.76, 0.90, d);
                            if ch_unclipped_w > 1e-4 && d > 0.02 {
                                let drop_w = 1.0 - smoothstep(d * 0.55, d * 0.85, adj_r);
                                let keep_0ev_w = (ch_unclipped_w * (1.0 - snr).max(drop_w)).clamp(0.0, 1.0);
                                let sv = adj_r * (1.0 - keep_0ev_w) + d * keep_0ev_w;
                                safe_arr[k] = sv;
                                if adj_r > d * 0.45 && snr >= 0.20 && sv > adj_r {
                                    max_unclipped_lift = max_unclipped_lift.max((sv / adj_r).min(1.40));
                                }
                            } else {
                                safe_arr[k] = adj_r;
                            }
                        }
                        for k in 0..4 {
                            if !active_arr[k] {
                                continue;
                            }
                            let id = idxs[k];
                            let d = scratch.strip_denoised[id];
                            let sw = scratch.strip_sat0_w[id];
                            let mut sv = safe_arr[k];
                            if d >= 0.82 && max_unclipped_lift > 1.0 {
                                sv = sv.max(safe_arr[k] * max_unclipped_lift);
                            }
                            chunk[id] = (sw * d + (1.0 - sw) * sv)
                                .clamp(-0.08, effective_headroom);
                        }
                    }
                }

                // Pass B2 (Round 107): Mid-EV fallback saturation guard.
                // When a 2x2 Bayer cell fell back to a saturated intermediate -EV frame
                // (cell_sat_ceil < true_clip_ceil * 0.94, e.g. deeper -EV rejected by local
                // motion/parallax), its G channel is clipped at cell_sat_ceil while R/B keep
                // climbing — invisible to decode.rs's ceiling clipper because cell_sat_ceil << f16_ceil.
                // Clamp excess channels smoothly toward the local 5x5 unsaturated highlight ratio.
                if true_clip_ceil > 1.25 {
                    let mid_ceil_thresh = true_clip_ceil * 0.94;
                    let mut any_mid_sat = false;
                    for &sc in &scratch.strip_sat_ceil {
                        if sc > 0.0 && sc < mid_ceil_thresh {
                            any_mid_sat = true;
                            break;
                        }
                    }
                    if any_mid_sat {
                        scratch.despeckle_buf.clear();
                        scratch.despeckle_buf.extend_from_slice(&chunk[..strip_rows * w]);
                        for cy_l in 0..c_rows {
                            let row0 = (cy_l * 2) * w;
                            let row1 = (cy_l * 2 + 1) * w;
                            for cx_l in 0..c_cols {
                                let x = cx_l * 2;
                                let idxs = [row0 + x, row0 + x + 1, row1 + x, row1 + x + 1];
                                let mut cell_sat_ceil = 0.0_f32;
                                for &id in &idxs {
                                    let sc = scratch.strip_sat_ceil[id];
                                    if sc > cell_sat_ceil {
                                        cell_sat_ceil = sc;
                                    }
                                }
                                if cell_sat_ceil <= 0.0 || cell_sat_ceil >= mid_ceil_thresh {
                                    continue;
                                }
                                let p = [
                                    scratch.despeckle_buf[idxs[0]],
                                    scratch.despeckle_buf[idxs[1]],
                                    scratch.despeckle_buf[idxs[2]],
                                    scratch.despeckle_buf[idxs[3]],
                                ];
                                let cell_peak = p[0].max(p[1]).max(p[2]).max(p[3]);
                                if cell_peak < cell_sat_ceil * 0.88 {
                                    continue;
                                }
                                let mut ref_sum = [0.0_f32; 4];
                                let mut ref_cnt = 0.0_f32;
                                let min_nb_peak = cell_sat_ceil * 0.25;
                                let max_nb_peak = true_clip_ceil * 0.88;
                                let cell_peak_at = |cy_q: usize, cx_q: usize| -> f32 {
                                    let qr0 = (cy_q * 2) * w;
                                    let qr1 = (cy_q * 2 + 1) * w;
                                    let qx = cx_q * 2;
                                    scratch.despeckle_buf[qr0 + qx]
                                        .max(scratch.despeckle_buf[qr0 + qx + 1])
                                        .max(scratch.despeckle_buf[qr1 + qx])
                                        .max(scratch.despeckle_buf[qr1 + qx + 1])
                                };
                                for dy_c in -4_isize..=4 {
                                    let ny = cy_l as isize + dy_c;
                                    if ny < 0 || ny >= c_rows as isize {
                                        continue;
                                    }
                                    let ny_u = ny as usize;
                                    let nr0 = (ny_u * 2) * w;
                                    let nr1 = (ny_u * 2 + 1) * w;
                                    for dx_c in -4_isize..=4 {
                                        if dy_c == 0 && dx_c == 0 {
                                            continue;
                                        }
                                        let nx = cx_l as isize + dx_c;
                                        if nx < 0 || nx >= c_cols as isize {
                                            continue;
                                        }
                                        let nx_u = nx as usize;
                                        let nxx = nx_u * 2;
                                        let nids = [nr0 + nxx, nr0 + nxx + 1, nr1 + nxx, nr1 + nxx + 1];
                                        let n_sat = scratch.strip_sat_ceil[nids[0]]
                                            .max(scratch.strip_sat_ceil[nids[1]])
                                            .max(scratch.strip_sat_ceil[nids[2]])
                                            .max(scratch.strip_sat_ceil[nids[3]]);
                                        if n_sat > 0.0 {
                                            continue;
                                        }
                                        let np = [
                                            scratch.despeckle_buf[nids[0]],
                                            scratch.despeckle_buf[nids[1]],
                                            scratch.despeckle_buf[nids[2]],
                                            scratch.despeckle_buf[nids[3]],
                                        ];
                                        let np_peak = np[0].max(np[1]).max(np[2]).max(np[3]);
                                        if np_peak < min_nb_peak || np_peak >= max_nb_peak {
                                            continue;
                                        }
                                        // Round 166: Scale-invariant steep-cliff rejection (works identically
                                        // across 4/8/10/12+ EV). Reject 2x-per-pixel highlight cliffs whose
                                        // 1px Bayer spatial offset would otherwise be misread as chromaticity
                                        // and stamped onto flat mid-EV fallback cells as Gr/Gb zebra stripes.
                                        let mut nb_lo = np_peak;
                                        let mut nb_hi = np_peak;
                                        if ny_u > 0 {
                                            let pk = cell_peak_at(ny_u - 1, nx_u);
                                            nb_lo = nb_lo.min(pk);
                                            nb_hi = nb_hi.max(pk);
                                        }
                                        if ny_u + 1 < c_rows {
                                            let pk = cell_peak_at(ny_u + 1, nx_u);
                                            nb_lo = nb_lo.min(pk);
                                            nb_hi = nb_hi.max(pk);
                                        }
                                        if nx_u > 0 {
                                            let pk = cell_peak_at(ny_u, nx_u - 1);
                                            nb_lo = nb_lo.min(pk);
                                            nb_hi = nb_hi.max(pk);
                                        }
                                        if nx_u + 1 < c_cols {
                                            let pk = cell_peak_at(ny_u, nx_u + 1);
                                            nb_lo = nb_lo.min(pk);
                                            nb_hi = nb_hi.max(pk);
                                        }
                                        let slope_ratio = nb_hi / nb_lo.max(1e-4);
                                        let flat_w = 1.0 - smoothstep(1.18, 1.35, slope_ratio);
                                        if flat_w <= 1e-4 {
                                            continue;
                                        }
                                        let dist_w = flat_w / (1.0 + (dy_c * dy_c + dx_c * dx_c) as f32);
                                        // Normalize by np_peak so high-EV (8/10/12+ EV) brighter neighbors
                                        // cannot numerically swamp smooth shoulder cells.
                                        let inv_np_peak = 1.0 / np_peak;
                                        for k in 0..4 {
                                            ref_sum[k] += dist_w * (np[k].max(0.0) * inv_np_peak);
                                        }
                                        ref_cnt += dist_w;
                                    }
                                }
                                // Round 167: If all immediate neighbors were steep cliffs (ref_cnt == 0),
                                // fall back to a wider smooth outer-halo ring (min_nb_peak = 0.15) so
                                // saturated mid-EV cells never remain un-clamped and turn neon purple after WB.
                                if ref_cnt <= 1e-4 {
                                    let halo_min_peak = 0.15_f32;
                                    for dy_c in (-7_isize..=7).step_by(2) {
                                        let ny = cy_l as isize + dy_c;
                                        if ny < 0 || ny >= c_rows as isize {
                                            continue;
                                        }
                                        let ny_u = ny as usize;
                                        let nr0 = (ny_u * 2) * w;
                                        let nr1 = (ny_u * 2 + 1) * w;
                                        for dx_c in (-7_isize..=7).step_by(2) {
                                            if dy_c == 0 && dx_c == 0 {
                                                continue;
                                            }
                                            let nx = cx_l as isize + dx_c;
                                            if nx < 0 || nx >= c_cols as isize {
                                                continue;
                                            }
                                            let nx_u = nx as usize;
                                            let nxx = nx_u * 2;
                                            let nids = [nr0 + nxx, nr0 + nxx + 1, nr1 + nxx, nr1 + nxx + 1];
                                            let n_sat = scratch.strip_sat_ceil[nids[0]]
                                                .max(scratch.strip_sat_ceil[nids[1]])
                                                .max(scratch.strip_sat_ceil[nids[2]])
                                                .max(scratch.strip_sat_ceil[nids[3]]);
                                            if n_sat > 0.0 {
                                                continue;
                                            }
                                            let np = [
                                                scratch.despeckle_buf[nids[0]],
                                                scratch.despeckle_buf[nids[1]],
                                                scratch.despeckle_buf[nids[2]],
                                                scratch.despeckle_buf[nids[3]],
                                            ];
                                            let np_peak = np[0].max(np[1]).max(np[2]).max(np[3]);
                                            if np_peak < halo_min_peak || np_peak >= max_nb_peak {
                                                continue;
                                            }
                                            let mut nb_lo = np_peak;
                                            let mut nb_hi = np_peak;
                                            if ny_u > 0 {
                                                let pk = cell_peak_at(ny_u - 1, nx_u);
                                                nb_lo = nb_lo.min(pk);
                                                nb_hi = nb_hi.max(pk);
                                            }
                                            if ny_u + 1 < c_rows {
                                                let pk = cell_peak_at(ny_u + 1, nx_u);
                                                nb_lo = nb_lo.min(pk);
                                                nb_hi = nb_hi.max(pk);
                                            }
                                            if nx_u > 0 {
                                                let pk = cell_peak_at(ny_u, nx_u - 1);
                                                nb_lo = nb_lo.min(pk);
                                                nb_hi = nb_hi.max(pk);
                                            }
                                            if nx_u + 1 < c_cols {
                                                let pk = cell_peak_at(ny_u, nx_u + 1);
                                                nb_lo = nb_lo.min(pk);
                                                nb_hi = nb_hi.max(pk);
                                            }
                                            let slope_ratio = nb_hi / nb_lo.max(1e-4);
                                            let flat_w = 1.0 - smoothstep(1.18, 1.35, slope_ratio);
                                            if flat_w <= 1e-4 {
                                                continue;
                                            }
                                            let dist_w = flat_w / (1.0 + (dy_c * dy_c + dx_c * dx_c) as f32);
                                            let inv_np_peak = 1.0 / np_peak;
                                            for k in 0..4 {
                                                ref_sum[k] += dist_w * (np[k].max(0.0) * inv_np_peak);
                                            }
                                            ref_cnt += dist_w;
                                        }
                                    }
                                }
                                if ref_cnt > 1e-4 {
                                    // Round 166: Unify balanced diagonal pairs (Gr/Gb in any Bayer pattern)
                                    // so Pass B2 can never split Gr vs Gb into 1px checkerboard/zebra stripes.
                                    for &(a, b) in &[(0_usize, 3_usize), (1_usize, 2_usize)] {
                                        let va = ref_sum[a];
                                        let vb = ref_sum[b];
                                        let lo = va.min(vb);
                                        let hi = va.max(vb);
                                        if lo > 1e-6 && hi <= lo * 1.18 {
                                            let avg = 0.5 * (va + vb);
                                            ref_sum[a] = avg;
                                            ref_sum[b] = avg;
                                        }
                                    }
                                    let ref_peak = ref_sum[0]
                                        .max(ref_sum[1])
                                        .max(ref_sum[2])
                                        .max(ref_sum[3]);
                                    if ref_peak > 1e-4 {
                                        let t = smoothstep(
                                            cell_sat_ceil * 0.88,
                                            cell_sat_ceil * 0.98,
                                            cell_peak,
                                        );
                                        for k in 0..4 {
                                            let target = cell_peak * (ref_sum[k] / ref_peak);
                                            if p[k] > target {
                                                chunk[idxs[k]] = (p[k] + t * (target - p[k]))
                                                    .clamp(-0.08, effective_headroom);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Round 163: Final highlight-edge black-outline guard.
                    // Ensure no pixel participating in or immediately bordering a highlight drops into
                    // a deep negative/dark pit relative to its 0-EV reference.
                    for cy_l in 0..c_rows {
                        let row0 = (cy_l * 2) * w;
                        let row1 = (cy_l * 2 + 1) * w;
                        let y_abs0 = strip_y0 + cy_l * 2;
                        let y_abs1 = y_abs0 + 1;
                        let cy_abs = y_abs0 / 2;
                        let lcy = cy_abs.saturating_sub(src_cy0);
                        let local_ch_len = local_raw_max.len() / cell_w.max(1);
                        for cx_l in 0..c_cols {
                            let x = cx_l * 2;
                            let idxs = [row0 + x, row0 + x + 1, row1 + x, row1 + x + 1];
                            let mut near_hl = false;
                            for &id in &idxs {
                                if scratch.strip_sat0_w[id] < 0.999 || chunk[id] >= 0.80 {
                                    near_hl = true;
                                    break;
                                }
                            }
                            if !near_hl && lcy < local_ch_len && cx_l < cell_w {
                                let y_lo = lcy.saturating_sub(1);
                                let y_hi = (lcy + 1).min(local_ch_len.saturating_sub(1));
                                let x_lo = cx_l.saturating_sub(1);
                                let x_hi = (cx_l + 1).min(cell_w.saturating_sub(1));
                                'nb_hl: for ny in y_lo..=y_hi {
                                    let off = ny * cell_w;
                                    for nx in x_lo..=x_hi {
                                        if local_raw_max[off + nx] >= 0.82 {
                                            near_hl = true;
                                            break 'nb_hl;
                                        }
                                    }
                                }
                            }
                            if !near_hl {
                                continue;
                            }
                            let abs_coords = [
                                (y_abs0, x, 0_usize),
                                (y_abs0, x + 1, 1_usize),
                                (y_abs1, x, 2_usize),
                                (y_abs1, x + 1, 3_usize),
                            ];
                            for k in 0..4 {
                                let id = idxs[k];
                                let (ya, xa, sub_c) = abs_coords[k];
                                let v0_ref = (ref_f.sample_f32(ya * w + xa) - ref_black_arr[sub_c])
                                    * ref_inv_arr[sub_c];
                                let v_cur = chunk[id];
                                if v0_ref >= -0.005 && v_cur < 0.0 {
                                    chunk[id] = 0.0;
                                } else if v0_ref > 0.03 && v_cur < v0_ref * 0.60 {
                                    chunk[id] = v0_ref * 0.60;
                                }
                            }
                        }
                    }
                }

            }
        });

    // Round 170 (Stage 2): Slab-level Log-Domain Multi-Scale Laplacian Pyramid Fusion on
    // isolated highlight ROIs (zero 64-row strip / 512-row slab seams, 4/8/10/12+ EV invariant).
    fuse_highlight_rois_laplacian(
        ref_f,
        active_views,
        out_slab,
        slab_y0,
        slab_y1,
        w,
        h,
        hw,
        hh,
        effective_headroom,
    )
}

/// Round 170 (Stage 2): In-place separable 5-tap `[1, 4, 6, 4, 1] / 16` Gaussian blur
/// (sigma ~ 1.0 half-res px per pass) used to keep multi-tier transition masks spatially
/// smooth so optical bloom differences between tiers never create V-shaped trenches.
fn pyr_blur_5tap(buf: &mut [f32], w: usize, h: usize, passes: usize) {
    if w < 2 || h < 2 || passes == 0 {
        return;
    }
    let reflect = |i: isize, n: usize| -> usize {
        let mut k = i;
        if k < 0 {
            k = -k;
        }
        let m = (n - 1) as isize;
        if k > m {
            k = 2 * m - k;
        }
        k.clamp(0, m) as usize
    };
    let mut tmp = vec![0.0_f32; w * h];
    for _ in 0..passes {
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let xi = x as isize;
                tmp[row + x] = (buf[row + reflect(xi - 2, w)]
                    + 4.0 * buf[row + reflect(xi - 1, w)]
                    + 6.0 * buf[row + x]
                    + 4.0 * buf[row + reflect(xi + 1, w)]
                    + buf[row + reflect(xi + 2, w)])
                    * 0.0625;
            }
        }
        for y in 0..h {
            let yi = y as isize;
            let r_m2 = reflect(yi - 2, h) * w;
            let r_m1 = reflect(yi - 1, h) * w;
            let r_0 = y * w;
            let r_p1 = reflect(yi + 1, h) * w;
            let r_p2 = reflect(yi + 2, h) * w;
            for x in 0..w {
                buf[r_0 + x] = (tmp[r_m2 + x]
                    + 4.0 * tmp[r_m1 + x]
                    + 6.0 * tmp[r_0 + x]
                    + 4.0 * tmp[r_p1 + x]
                    + tmp[r_p2 + x])
                    * 0.0625;
            }
        }
    }
}

/// Round 170 (Stage 2): Separable 5-tap Burt & Adelson `[1, 4, 6, 4, 1] / 16` Gaussian downsample (2x).
fn pyr_downsample_2x(src: &[f32], sw: usize, sh: usize) -> (Vec<f32>, usize, usize) {
    let dw = (sw + 1) / 2;
    let dh = (sh + 1) / 2;
    let mut tmp = vec![0.0_f32; sw * sh];
    let reflect = |i: isize, n: usize| -> usize {
        if n <= 1 {
            return 0;
        }
        let mut k = i;
        if k < 0 {
            k = -k;
        }
        let m = (n - 1) as isize;
        if k > m {
            k = 2 * m - k;
        }
        k.clamp(0, m) as usize
    };
    // Horizontal pass
    for y in 0..sh {
        let row = y * sw;
        for x in 0..sw {
            let xi = x as isize;
            let v = src[row + reflect(xi - 2, sw)]
                + 4.0 * src[row + reflect(xi - 1, sw)]
                + 6.0 * src[row + x]
                + 4.0 * src[row + reflect(xi + 1, sw)]
                + src[row + reflect(xi + 2, sw)];
            tmp[row + x] = v * 0.0625;
        }
    }
    // Vertical pass + 2x decimate
    let mut dst = vec![0.0_f32; dw * dh];
    for dy in 0..dh {
        let sy = (dy * 2).min(sh - 1) as isize;
        let r_m2 = reflect(sy - 2, sh) * sw;
        let r_m1 = reflect(sy - 1, sh) * sw;
        let r_0 = (sy as usize) * sw;
        let r_p1 = reflect(sy + 1, sh) * sw;
        let r_p2 = reflect(sy + 2, sh) * sw;
        let drow = dy * dw;
        for dx in 0..dw {
            let sx = (dx * 2).min(sw - 1);
            let v = tmp[r_m2 + sx]
                + 4.0 * tmp[r_m1 + sx]
                + 6.0 * tmp[r_0 + sx]
                + 4.0 * tmp[r_p1 + sx]
                + tmp[r_p2 + sx];
            dst[drow + dx] = v * 0.0625;
        }
    }
    (dst, dw, dh)
}

/// Round 170 (Stage 2): Bilinear upsample from `(sw, sh)` to exact target `(dw, dh)`.
fn pyr_upsample_to(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let mut dst = vec![0.0_f32; dw * dh];
    let sx_max = sw.saturating_sub(1) as f32;
    let sy_max = sh.saturating_sub(1) as f32;
    for y in 0..dh {
        let fy = (y as f32 * 0.5).clamp(0.0, sy_max);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh.saturating_sub(1));
        let wy = fy - y0 as f32;
        let r0 = y0 * sw;
        let r1 = y1 * sw;
        let drow = y * dw;
        for x in 0..dw {
            let fx = (x as f32 * 0.5).clamp(0.0, sx_max);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw.saturating_sub(1));
            let wx = fx - x0 as f32;
            let v00 = src[r0 + x0];
            let v01 = src[r0 + x1];
            let v10 = src[r1 + x0];
            let v11 = src[r1 + x1];
            dst[drow + x] = (v00 * (1.0 - wx) + v01 * wx) * (1.0 - wy)
                + (v10 * (1.0 - wx) + v11 * wx) * wy;
        }
    }
    dst
}

/// Round 170 (Stage 2): Slab-level Log-Domain Multi-Scale Laplacian Pyramid Fusion on isolated
/// highlight ROIs (4/8/10/12+ EV scale-invariant).
/// Replaces per-pixel hard saturation switching inside isolated lamp ROIs with a 4-level
/// Burt & Adelson pyramid on 4 Bayer-coupled subplanes + saturated-region infill + object-level
/// PWM-OFF rejection, eliminating V-shaped black trenches, 16.0 grey donuts, and purple rims.
#[allow(clippy::too_many_arguments)]
fn fuse_highlight_rois_laplacian<R: RawFramePixels + Sync>(
    ref_f: &R,
    active_views: &[ActiveSlabView<'_>],
    out_slab: &mut [f32],
    slab_y0: usize,
    slab_y1: usize,
    w: usize,
    h: usize,
    hw: usize,
    hh: usize,
    effective_headroom: f32,
) -> (usize, u64) {
    if hw < 16 || hh < 16 || slab_y1 <= slab_y0 {
        return (0, 0);
    }
    let t_roi = Instant::now();
    // Collect active -EV frames sorted by ascending gain_to_ref (e.g. -4 EV, -8 EV, -12 EV)
    let mut minus_idxs: Vec<usize> = active_views
        .iter()
        .enumerate()
        .filter(|(_, af)| FrameRole::from_gain_to_ref(af.meta.gain_to_ref) == FrameRole::HighlightMinusEv)
        .map(|(i, _)| i)
        .collect();
    if minus_idxs.is_empty() {
        return (0, 0);
    }
    minus_idxs.sort_by(|&a, &b| {
        active_views[a]
            .meta
            .gain_to_ref
            .partial_cmp(&active_views[b].meta.gain_to_ref)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Gather & merge isolated highlight ROIs from Stage-1 blob_shifts across all -EV tiers
    let mut rois: Vec<(usize, usize, usize, usize)> = Vec::new();
    for &mi in &minus_idxs {
        for b in &active_views[mi].meta.align.blob_shifts {
            let mut merged = false;
            for r in &mut rois {
                // Merge boxes that overlap or are within 6 half-res px of each other
                if b.y0 <= r.1 + 6 && b.y1 + 6 >= r.0 && b.x0 <= r.3 + 6 && b.x1 + 6 >= r.2 {
                    r.0 = r.0.min(b.y0);
                    r.1 = r.1.max(b.y1);
                    r.2 = r.2.min(b.x0);
                    r.3 = r.3.max(b.x1);
                    merged = true;
                    break;
                }
            }
            if !merged {
                rois.push((b.y0, b.y1, b.x0, b.x1));
            }
        }
    }
    if rois.is_empty() {
        return (0, 0);
    }

    let ref_black = ref_f.black();
    let ref_white = ref_f.white();
    let ref_inv = [
        1.0 / (ref_white[0] - ref_black[0]).max(1.0),
        1.0 / (ref_white[1] - ref_black[1]).max(1.0),
        1.0 / (ref_white[2] - ref_black[2]).max(1.0),
        1.0 / (ref_white[3] - ref_black[3]).max(1.0),
    ];
    let slab_hy0 = slab_y0 / 2;
    let slab_hy1 = (slab_y1 + 1) / 2;
    let max_roi_cells = ((hw * hh * 12) / 100).min(512 * 512);
    const ROI_PAD: usize = 12; // 24 full-res px context for 4-level pyramid
    const FEATHER_CELLS: f32 = 6.0; // 12 full-res px outer blend back into out_slab
    const LOG_EPS: f32 = 0.05;

    let valid_rois: Vec<(usize, usize, usize, usize)> = rois
        .iter()
        .filter_map(|&(by0, by1, bx0, bx1)| {
            let ry0 = by0.saturating_sub(ROI_PAD);
            let ry1 = (by1 + ROI_PAD).min(hh);
            let rx0 = bx0.saturating_sub(ROI_PAD);
            let rx1 = (bx1 + ROI_PAD).min(hw);
            if ry1 <= slab_hy0 || ry0 >= slab_hy1 {
                return None;
            }
            let rw = rx1.saturating_sub(rx0);
            let rh = ry1.saturating_sub(ry0);
            if rw < 8 || rh < 8 || rw * rh > max_roi_cells {
                return None;
            }
            Some((ry0, ry1, rx0, rx1))
        })
        .collect();
    if valid_rois.is_empty() {
        return (0, 0);
    }
    let valid_roi_count = valid_rois.len();
    let out_slab_ro: &[f32] = out_slab;

    let compute_roi = |&(ry0, ry1, rx0, rx1): &(usize, usize, usize, usize)| -> Option<(usize, usize, usize, usize, [Vec<f32>; 4], Vec<f32>)> {
        let rw = rx1 - rx0;
        let rh = ry1 - ry0;
        let rlen = rw * rh;

        // Build Tier 0 (0-EV base, using out_slab where unsaturated & inside current slab
        // so WOLA denoising and +4 EV shadow fusion are preserved bit-for-bit).
        let mut tier_vals: Vec<[Vec<f32>; 4]> = Vec::with_capacity(1 + minus_idxs.len());
        let mut tier_max_vn: Vec<Vec<f32>> = Vec::with_capacity(1 + minus_idxs.len());
        let mut tier_gains: Vec<f32> = Vec::with_capacity(1 + minus_idxs.len());
        let mut tier_sig: Vec<(f32, f32)> = Vec::with_capacity(1 + minus_idxs.len());

        let mut t0_planes = [
            vec![0.0_f32; rlen],
            vec![0.0_f32; rlen],
            vec![0.0_f32; rlen],
            vec![0.0_f32; rlen],
        ];
        let mut t0_max_vn = vec![0.0_f32; rlen];
        for ly in 0..rh {
            let hy = ry0 + ly;
            let y0_full = hy * 2;
            let row_off = ly * rw;
            for lx in 0..rw {
                let hx = rx0 + lx;
                let x0_full = hx * 2;
                let mut cmax = 0.0_f32;
                let mut raw0 = [0.0_f32; 4];
                for sub in 0..4_usize {
                    let fy = (y0_full + sub / 2).min(h - 1);
                    let fx = (x0_full + sub % 2).min(w - 1);
                    let vn = ((ref_f.sample_f32(fy * w + fx) - ref_black[sub]) * ref_inv[sub])
                        .clamp(0.0, 1.0);
                    raw0[sub] = vn;
                    if vn > cmax {
                        cmax = vn;
                    }
                }
                t0_max_vn[row_off + lx] = cmax;
                let in_slab = y0_full >= slab_y0 && y0_full + 1 < slab_y1;
                for sub in 0..4_usize {
                    let v = if in_slab && cmax < 0.72 {
                        let fy = y0_full + sub / 2;
                        let fx = x0_full + sub % 2;
                        out_slab_ro[(fy - slab_y0) * w + fx].max(0.0)
                    } else {
                        raw0[sub]
                    };
                    t0_planes[sub][row_off + lx] = v;
                }
            }
        }
        tier_vals.push(t0_planes);
        tier_max_vn.push(t0_max_vn);
        tier_gains.push(1.0);
        tier_sig.push((0.0, 0.0));

        // Sample each -EV tier using Stage-1 exact sub-pixel blob shifts
        for &mi in &minus_idxs {
            let af = &active_views[mi];
            let m = af.meta;
            let view = af.view;
            let ts = m.align.tile_size.max(1) as f32;
            let tx_max = m.align.tiles_x.saturating_sub(1);
            let ty_max = m.align.tiles_y.saturating_sub(1);
            let mut planes = [
                vec![0.0_f32; rlen],
                vec![0.0_f32; rlen],
                vec![0.0_f32; rlen],
                vec![0.0_f32; rlen],
            ];
            let mut max_vn = vec![0.0_f32; rlen];
            let mut valid_samples = 0_usize;

            for ly in 0..rh {
                let hy = ry0 + ly;
                let fy_t = ((hy as f32 + 0.5) / ts - 0.5).clamp(0.0, ty_max as f32);
                let ty0 = fy_t.floor() as usize;
                let ty1 = (ty0 + 1).min(ty_max);
                let wy = fy_t - ty0 as f32;
                let tr0 = ty0 * m.align.tiles_x;
                let tr1 = ty1 * m.align.tiles_x;
                let row_off = ly * rw;

                for lx in 0..rw {
                    let hx = rx0 + lx;
                    let fx_t = ((hx as f32 + 0.5) / ts - 0.5).clamp(0.0, tx_max as f32);
                    let tx0 = fx_t.floor() as usize;
                    let tx1 = (tx0 + 1).min(tx_max);
                    let wx = fx_t - tx0 as f32;
                    let s00 = m.align.shifts_f[tr0 + tx0];
                    let s01 = m.align.shifts_f[tr0 + tx1];
                    let s10 = m.align.shifts_f[tr1 + tx0];
                    let s11 = m.align.shifts_f[tr1 + tx1];
                    let t_dy = (s00.0 * (1.0 - wx) + s01.0 * wx) * (1.0 - wy)
                        + (s10.0 * (1.0 - wx) + s11.0 * wx) * wy;
                    let t_dx = (s00.1 * (1.0 - wx) + s01.1 * wx) * (1.0 - wy)
                        + (s10.1 * (1.0 - wx) + s11.1 * wx) * wy;
                    let (dy_f, dx_f, _) =
                        m.align.sample_shift_with_blobs(hy as f32, hx as f32, t_dy, t_dx, 1.0);
                    let spy_f = hy as f32 + dy_f;
                    let spx_f = hx as f32 + dx_f;
                    let mut cmax = 0.0_f32;
                    if let Some(cell_vns) =
                        view.sample_cell_catmull_rom_coupled(spy_f, spx_f, hh, hw, h, w)
                    {
                        for sub in 0..4_usize {
                            let vn_pos = cell_vns[sub].max(0.0);
                            if vn_pos > cmax {
                                cmax = vn_pos;
                            }
                            planes[sub][row_off + lx] = vn_pos * m.empirical_gains[sub];
                        }
                        valid_samples += 1;
                    }
                    max_vn[row_off + lx] = cmax;
                }
            }
            if valid_samples * 4 < rlen * 3 {
                continue;
            }

            let cell_inv_sp = view.inv_span[0]
                .max(view.inv_span[1])
                .max(view.inv_span[2])
                .max(view.inv_span[3]);
            let sig_lo = (2.5 * m.alt_noise_std)
                .max(2.5 * cell_inv_sp)
                .clamp(0.0025, 0.025);
            let sig_hi = (5.0 * m.alt_noise_std)
                .max(6.0 * cell_inv_sp)
                .clamp(0.007, 0.050);

            // Object-level PWM-OFF gate: check 90th percentile of linear signal AND 95th percentile
            // of raw normalized signal inside the previous tier's saturated core. If dim (< 0.45 *
            // prev_ceil) or indistinguishable from 3-sigma read noise, skip this tier for this ROI.
            let prev_vn = tier_max_vn.last().unwrap();
            let prev_ceil = *tier_gains.last().unwrap();
            let mut core_vals: Vec<f32> = Vec::new();
            let mut core_vns: Vec<f32> = Vec::new();
            for i in 0..rlen {
                if prev_vn[i] >= 0.85 {
                    let pk = planes[0][i]
                        .max(planes[1][i])
                        .max(planes[2][i])
                        .max(planes[3][i]);
                    core_vals.push(pk);
                    core_vns.push(max_vn[i]);
                }
            }
            if core_vals.len() >= 8 {
                core_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                core_vns.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let p90_pk = core_vals[(core_vals.len() * 90 / 100).min(core_vals.len() - 1)];
                let p95_vn = core_vns[(core_vns.len() * 95 / 100).min(core_vns.len() - 1)];
                let noise_gate = (3.0 * m.alt_noise_std).max(3.5 * cell_inv_sp);
                if p90_pk < prev_ceil * 0.45 || p95_vn < noise_gate {
                    continue;
                }
            }

            tier_vals.push(planes);
            tier_max_vn.push(max_vn);
            tier_gains.push(m.gain_to_ref);
            tier_sig.push((sig_lo, sig_hi));
        }

        let k_cnt = tier_vals.len();
        if k_cnt < 2 {
            return None;
        }

        // Precompute per-tier SNR confidence so saturated pixels NEVER fall through into
        // pure read-noise in an extreme -10/-12 EV tier (preserving unclipped shoulders).
        let mut tier_wsnr: Vec<Vec<f32>> = vec![vec![1.0_f32; rlen]; k_cnt];
        for k in 1..k_cnt {
            let (slo, shi) = tier_sig[k];
            for i in 0..rlen {
                tier_wsnr[k][i] = smoothstep(slo, shi, tier_max_vn[k][i]);
            }
        }

        // Round 171 Fix 2: Per-subplane read-noise floor pre-clean (shallowest -> deepest)
        // BEFORE Sat+Bloom Infill & log-pyramid construction.
        // In -8/-12 EV outer halos (G = 0.4..2.5), weak WB channels (e.g. B_raw = G / 2.07) hit
        // zero-clamped read noise even while G is still above sig_lo. Replacing only those noisy
        // subplane samples with the cleanly unsaturated shallower tier eliminates pure-yellow B
        // speckles without sharpening the spatial tier-weight transition or breaking monotonicity.
        for k in 1..k_cnt {
            let (slo, _shi) = tier_sig[k];
            let inv_gain = 1.0 / tier_gains[k].max(1.0);
            for i in 0..rlen {
                let sh_unsat = 1.0 - smoothstep(0.50, 0.70, tier_max_vn[k - 1][i]);
                if sh_unsat <= 1e-4 {
                    continue;
                }
                // Monochromatic highlight guard (e.g. pure red taillight where B_raw ~ 0):
                // Once this tier's main channel is strongly exposed, relax the weak-channel guard.
                let mono_keep = smoothstep(0.08, 0.14, tier_max_vn[k][i]);
                let guard = sh_unsat * (1.0 - mono_keep);
                if guard <= 1e-4 {
                    continue;
                }
                let dp_v = [
                    tier_vals[k][0][i].max(0.0),
                    tier_vals[k][1][i].max(0.0),
                    tier_vals[k][2][i].max(0.0),
                    tier_vals[k][3][i].max(0.0),
                ];
                let sh_v = [
                    tier_vals[k - 1][0][i].max(0.0),
                    tier_vals[k - 1][1][i].max(0.0),
                    tier_vals[k - 1][2][i].max(0.0),
                    tier_vals[k - 1][3][i].max(0.0),
                ];
                let sum_dp = dp_v[0] + dp_v[1] + dp_v[2] + dp_v[3];
                let sum_sh = sh_v[0] + sh_v[1] + sh_v[2] + sh_v[3];
                if sum_sh <= 1e-5 {
                    continue;
                }
                // Luminance-matched weak-channel heal: use the OTHER 3 subplanes' ratio so a
                // zero-clamped weak channel (e.g. B = 0) never biases its own luminance scale.
                for sub in 0..4_usize {
                    let v_dp = dp_v[sub];
                    let vn_sub = v_dp * inv_gain;
                    let sub_snr = smoothstep(slo * 0.15, slo * 0.65, vn_sub);
                    let t_clean = ((1.0 - sub_snr) * guard).clamp(0.0, 1.0);
                    if t_clean > 1e-4 {
                        let other_sh = (sum_sh - sh_v[sub]).max(1e-5);
                        let other_dp = (sum_dp - v_dp).max(0.0);
                        let luma_scale = (other_dp / other_sh).clamp(0.0, 1.0);
                        let v_sh_matched = sh_v[sub] * luma_scale;
                        let l_dp = (v_dp + LOG_EPS).ln();
                        let l_sh = (v_sh_matched + LOG_EPS).ln();
                        tier_vals[k][sub][i] =
                            ((l_dp * (1.0 - t_clean) + l_sh * t_clean).exp() - LOG_EPS).max(0.0);
                    }
                }
            }
        }

        // Precompute per-tier cell luminance so optical bloom in shallower tiers (where a
        // shallower tier is physically brighter than a clean, high-SNR deeper tier right outside
        // the saturation boundary) can be smoothly suppressed instead of creating a V-shaped
        // black trench + bright bloom ring.
        let mut tier_luma: Vec<Vec<f32>> = vec![vec![0.0_f32; rlen]; k_cnt];
        for k in 0..k_cnt {
            for i in 0..rlen {
                tier_luma[k][i] = 0.25
                    * (tier_vals[k][0][i]
                        + tier_vals[k][1][i]
                        + tier_vals[k][2][i]
                        + tier_vals[k][3][i]);
            }
        }

        // Compute normalized per-tier shared half-res weights W_k(y, x)
        let mut weights: Vec<Vec<f32>> = vec![vec![0.0_f32; rlen]; k_cnt];
        let mut bloom_infill: Vec<Vec<f32>> = vec![vec![0.0_f32; rlen]; k_cnt];
        for i in 0..rlen {
            let mut wsum = 0.0_f32;
            for k in 0..k_cnt {
                let vn = tier_max_vn[k][i];
                let w_snr = tier_wsnr[k][i];
                let w_unsat = if k + 1 == k_cnt {
                    1.0_f32
                } else {
                    let raw_unsat = 1.0 - smoothstep(0.72, 0.90, vn);
                    let next_snr = tier_wsnr[k + 1][i];
                    let mut deeper_snr = next_snr;
                    for j in (k + 2)..k_cnt {
                        if tier_wsnr[j][i] > deeper_snr {
                            deeper_snr = tier_wsnr[j][i];
                        }
                    }
                    // Optical bloom suppression: if shallower tier k is significantly brighter
                    // than aligned, high-SNR deeper tier k+1, the excess is optical bloom/glare
                    // from the adjacent saturated core -> smoothly hand off to the sharper deeper tier.
                    let bloom_ratio = tier_luma[k][i] / tier_luma[k + 1][i].max(0.05);
                    let bloom_t = smoothstep(1.12, 1.55, bloom_ratio) * next_snr;
                    bloom_infill[k][i] = bloom_t;
                    let clean_unsat = raw_unsat * (1.0 - bloom_t);
                    clean_unsat.max(1.0 - deeper_snr)
                };
                let prio = 1.0 / tier_gains[k].powf(0.85);
                let wk = w_unsat * w_snr * prio;
                weights[k][i] = wk;
                wsum += wk;
            }
            if wsum > 1e-12 {
                let inv = 1.0 / wsum;
                for k in 0..k_cnt {
                    weights[k][i] *= inv;
                }
            } else {
                weights[0][i] = 1.0;
            }
        }

        // Saturated- & Bloom-Region Infill (deepest -> shallowest) BEFORE log-pyramid construction:
        // Replaces clipped (vn >= 0.75..0.90) AND optically bloomed pixels in every shallower tier
        // with the already noise-cleaned deeper tier's crisp values across a smooth 8-pass Gaussian
        // ramp, so coarse Gaussian weights G_2/G_3 can NEVER bleed clipped 16.0 shelves or bloom
        // rings inward, AND can never pull zero-clamped -8/-12 EV B read noise into the halo.
        for k in (0..(k_cnt - 1)).rev() {
            let mut raw_infill = vec![0.0_f32; rlen];
            for i in 0..rlen {
                let next_snr = tier_wsnr[k + 1][i];
                let sat_t = smoothstep(0.75, 0.90, tier_max_vn[k][i]) * next_snr;
                raw_infill[i] = sat_t.max(bloom_infill[k][i]);
            }
            // Dilate raw_infill by 2 half-res px before blurring so the blurred mask reaches
            // ~0.95+ right at the saturation boundary, avoiding any 1.0 -> 0.50 cliff from max(sat_t).
            let mut smooth_infill = raw_infill.clone();
            let mut dtmp = vec![0.0_f32; rlen];
            for _ in 0..2 {
                for y in 0..rh {
                    let y0 = y.saturating_sub(1);
                    let y1 = (y + 1).min(rh - 1);
                    for x in 0..rw {
                        let x0 = x.saturating_sub(1);
                        let x1 = (x + 1).min(rw - 1);
                        let mut mx = 0.0_f32;
                        for yy in y0..=y1 {
                            let r = yy * rw;
                            for xx in x0..=x1 {
                                let v = smooth_infill[r + xx];
                                if v > mx {
                                    mx = v;
                                }
                            }
                        }
                        dtmp[y * rw + x] = mx;
                    }
                }
                smooth_infill.copy_from_slice(&dtmp);
            }
            pyr_blur_5tap(&mut smooth_infill, rw, rh, 8);
            for i in 0..rlen {
                let next_snr = tier_wsnr[k + 1][i];
                let sat_t = smoothstep(0.75, 0.90, tier_max_vn[k][i]) * next_snr;
                let t_infill = sat_t.max(smooth_infill[i]).clamp(0.0, 1.0);
                if t_infill > 1e-4 {
                    for sub in 0..4_usize {
                        let v_sh = tier_vals[k][sub][i].max(0.0);
                        let v_dp = tier_vals[k + 1][sub][i].max(0.0);
                        let l_sh = (v_sh + LOG_EPS).ln();
                        let l_dp = (v_dp + LOG_EPS).ln();
                        tier_vals[k][sub][i] =
                            ((l_sh * (1.0 - t_infill) + l_dp * t_infill).exp() - LOG_EPS).max(0.0);
                    }
                }
            }
        }

        // Dark-Zone Infill (shallowest -> deepest) BEFORE log-pyramid construction:
        // Spatially smooth the SNR transition mask (8 passes of 5-tap Gaussian, sigma ~ 2.8 half-res px)
        // and blend in log-equivalent space so optical bloom differences between tiers hand off
        // gradually across 4/8/10/12+ EV with ZERO V-shaped black trench.
        for k in 1..k_cnt {
            let mut dark_mask: Vec<f32> = tier_wsnr[k].iter().map(|&s| 1.0 - s).collect();
            pyr_blur_5tap(&mut dark_mask, rw, rh, 8);
            for i in 0..rlen {
                let t_dark = dark_mask[i].clamp(0.0, 1.0);
                if t_dark > 1e-4 {
                    for sub in 0..4_usize {
                        let v_dp = tier_vals[k][sub][i].max(0.0);
                        let v_sh = tier_vals[k - 1][sub][i].max(0.0);
                        let l_dp = (v_dp + LOG_EPS).ln();
                        let l_sh = (v_sh + LOG_EPS).ln();
                        tier_vals[k][sub][i] =
                            ((l_dp * (1.0 - t_dark) + l_sh * t_dark).exp() - LOG_EPS).max(0.0);
                    }
                }
            }
        }

        // Spatially smooth the shared tier weight masks W_k (8 passes of 5-tap Gaussian) and
        // re-normalize so high-frequency Laplacian bands L_0/L_1 also hand off across a smooth
        // ramp instead of a 1-pixel step between bloomed and unbloomed tiers.
        for k in 0..k_cnt {
            pyr_blur_5tap(&mut weights[k], rw, rh, 8);
        }
        for i in 0..rlen {
            let mut wsum = 0.0_f32;
            for k in 0..k_cnt {
                wsum += weights[k][i];
            }
            if wsum > 1e-12 {
                let inv = 1.0 / wsum;
                for k in 0..k_cnt {
                    weights[k][i] *= inv;
                }
            } else {
                weights[0][i] = 1.0;
            }
        }

        // 4-Level Log-Domain Burt & Adelson Laplacian Pyramid Fusion (4 Bayer subplanes share G_l(W_k))
        let max_levels = {
            let mut lv = 1_usize;
            let mut d = rw.min(rh);
            while lv < 4 && d >= 6 {
                lv += 1;
                d = (d + 1) / 2;
            }
            lv
        };

        // Build Gaussian pyramids for each tier's shared weight mask
        let mut w_pyrs: Vec<Vec<(Vec<f32>, usize, usize)>> = Vec::with_capacity(k_cnt);
        for k in 0..k_cnt {
            let mut gp = Vec::with_capacity(max_levels);
            gp.push((weights[k].clone(), rw, rh));
            for lv in 1..max_levels {
                let (ref prev, pw, ph) = gp[lv - 1];
                gp.push(pyr_downsample_2x(prev, pw, ph));
            }
            w_pyrs.push(gp);
        }

        // Fuse each of the 4 Bayer subplanes independently in log space using the shared w_pyrs
        let mut fused_planes = [
            vec![0.0_f32; rlen],
            vec![0.0_f32; rlen],
            vec![0.0_f32; rlen],
            vec![0.0_f32; rlen],
        ];
        for sub in 0..4_usize {
            let mut fused_pyr: Vec<(Vec<f32>, usize, usize)> = w_pyrs[0]
                .iter()
                .map(|&(_, lw, lh)| (vec![0.0_f32; lw * lh], lw, lh))
                .collect();

            for k in 0..k_cnt {
                let log0: Vec<f32> = tier_vals[k][sub]
                    .iter()
                    .map(|&v| (v.max(0.0) + LOG_EPS).ln())
                    .collect();
                let mut gp = Vec::with_capacity(max_levels);
                gp.push((log0, rw, rh));
                for lv in 1..max_levels {
                    let (ref prev, pw, ph) = gp[lv - 1];
                    gp.push(pyr_downsample_2x(prev, pw, ph));
                }
                for lv in 0..max_levels {
                    let (ref g_cur, lw, lh) = gp[lv];
                    let (ref w_cur, _, _) = w_pyrs[k][lv];
                    let (ref mut f_cur, _, _) = fused_pyr[lv];
                    if lv + 1 == max_levels {
                        for i in 0..(lw * lh) {
                            f_cur[i] += w_cur[i] * g_cur[i];
                        }
                    } else {
                        let (ref g_next, nw, nh) = gp[lv + 1];
                        let up = pyr_upsample_to(g_next, nw, nh, lw, lh);
                        for i in 0..(lw * lh) {
                            let lap = g_cur[i] - up[i];
                            f_cur[i] += w_cur[i] * lap;
                        }
                    }
                }
            }

            // Collapse fused Laplacian pyramid bottom-up
            let mut cur = fused_pyr[max_levels - 1].0.clone();
            let (mut cw, mut ch) = (fused_pyr[max_levels - 1].1, fused_pyr[max_levels - 1].2);
            for lv in (0..(max_levels - 1)).rev() {
                let (ref lap, lw, lh) = fused_pyr[lv];
                let up = pyr_upsample_to(&cur, cw, ch, lw, lh);
                let mut next = vec![0.0_f32; lw * lh];
                for i in 0..(lw * lh) {
                    next[i] = up[i] + lap[i];
                }
                cur = next;
                cw = lw;
                ch = lh;
            }
            for i in 0..rlen {
                fused_planes[sub][i] = (cur[i].exp() - LOG_EPS).clamp(0.0, effective_headroom);
            }
        }

        let t0_gate = tier_max_vn.swap_remove(0);
        Some((ry0, rx0, rh, rw, fused_planes, t0_gate))
    };

    let roi_results: Vec<(usize, usize, usize, usize, [Vec<f32>; 4], Vec<f32>)> =
        if valid_rois.len() >= 2 {
            valid_rois.par_iter().filter_map(compute_roi).collect()
        } else {
            valid_rois.iter().filter_map(compute_roi).collect()
        };

    // Write fused ROIs back to out_slab in deterministic order with smooth 12-full-res-px
    // outer cosine feather so non-ROI WOLA pixels stay bit-for-bit untouched.
    for (ry0, rx0, rh, rw, fused_planes, t0_gate) in roi_results {
        for ly in 0..rh {
            let hy = ry0 + ly;
            let y0_full = hy * 2;
            if y0_full + 1 < slab_y0 || y0_full >= slab_y1 {
                continue;
            }
            let wy = {
                let d_top = ly as f32;
                let d_bot = (rh - 1 - ly) as f32;
                smoothstep(0.0, FEATHER_CELLS, d_top.min(d_bot))
            };
            let row_off = ly * rw;
            for lx in 0..rw {
                let hx = rx0 + lx;
                let x0_full = hx * 2;
                let wx = {
                    let d_left = lx as f32;
                    let d_right = (rw - 1 - lx) as f32;
                    smoothstep(0.0, FEATHER_CELLS, d_left.min(d_right))
                };
                // Keep pitch-dark background (< 0.08 in 0-EV) 100% untouched so +4 EV shadow
                // fusion / WOLA denoising is preserved and coarse pyramid bands cannot ring
                // into the dark ceiling surrounding an isolated night lamp.
                let hl_gate = smoothstep(0.08, 0.22, t0_gate[row_off + lx]);
                let alpha = wy * wx * hl_gate;
                if alpha <= 1e-4 {
                    continue;
                }
                for sub in 0..4_usize {
                    let fy = y0_full + sub / 2;
                    let fx = x0_full + sub % 2;
                    if fy >= slab_y0 && fy < slab_y1 && fx < w {
                        let out_idx = (fy - slab_y0) * w + fx;
                        let orig = out_slab[out_idx];
                        let fv = fused_planes[sub][row_off + lx];
                        out_slab[out_idx] =
                            (orig * (1.0 - alpha) + fv * alpha).clamp(-0.08, effective_headroom);
                    }
                }
            }
        }
    }
    (valid_roi_count, t_roi.elapsed().as_millis() as u64)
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
    true_clip_ceil: f32,
    ref_noise_std: f32,
    ref_exposure_product: f32,
    frame_aligned_ratios: Vec<f32>,
    empirical_gain_ratios: Vec<f32>,
    alt_black_offset_max_dn: f32,
) -> MergedBayerResult {
    // Round 109: Only suppress dark-current hot pixels in shadows/midtones (< 0.85).
    // Fused HDR highlight peaks (>= 0.85, e.g. 1-3px night streetlights / taillight filaments)
    // must never be punched into pitch-black holes by single-pixel spike suppression.
    let hot_pixel_suppressed_final = crate::decode::suppress_bayer_hot_pixels_capped(
        &mut merged,
        w,
        h,
        0,
        0,
        w,
        h,
        0.0,
        1.0,
        0.85,
    );

    let total_px = merged.len();
    let step = (total_px / 65536).max(1);
    let mut hi_samples: Vec<f32> = Vec::with_capacity((total_px / step) + 1);
    let mut max_peak = 0.0_f32;
    let mut si = 0_usize;
    while si < total_px {
        let v = merged[si];
        hi_samples.push(v);
        if v > max_peak {
            max_peak = v;
        }
        si += step;
    }
    let p995_peak = if hi_samples.is_empty() {
        1.0_f32
    } else {
        hi_samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let q_idx = ((hi_samples.len() as f32 * 0.9995) as usize).min(hi_samples.len() - 1);
        hi_samples[q_idx]
    };
    // Round 107: Align f16_ceil (2^headroom_stops) strictly to true_clip_ceil (the true
    // minimum-channel saturation ceiling of the deepest active -EV frame) whenever any
    // highlight extension occurred. Using p995_peak * 1.05 or max_emp inflated f16_ceil
    // above G's clip ceiling, preventing decode.rs's clip_wb_highlights_cam_rgb from reaching
    // t=1.0 and leaving vivid magenta iso-contour rings at -6 EV.
    let used_headroom = if p995_peak > 1.04 || max_peak > 1.04 {
        true_clip_ceil.clamp(1.0, effective_headroom.max(1.0))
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
    let (post_merge_snr_db, _, _, _) =
        crate::decode::estimate_bayer_snr_from_linear_slice(&merged, w, h, false, None);

    // Round 110: Lightweight post-merge highlight health audit (black holes, 2px Bayer zipper, magenta cells).
    let (highlight_black_hole_px, highlight_zipper_score, highlight_magenta_cells) =
        compute_merged_highlight_diagnostics(&merged, w, h);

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
        post_merge_snr_db,
        empirical_gain_ratios,
        highlight_dropped,
        shadow_dropped,
        base_partial_frames,
        highlight_black_hole_px,
        highlight_zipper_score,
        highlight_magenta_cells,
        hot_pixel_suppressed_final,
        alt_black_offset_max_dn,
    }
}

fn compute_merged_highlight_diagnostics(merged: &[f32], w: usize, h: usize) -> (usize, f32, usize) {
    if w < 6 || h < 6 || merged.len() < w * h {
        return (0, 0.0, 0);
    }
    let mut black_holes = 0_usize;
    let mut magenta_cells = 0_usize;
    let mut zipper_sum = 0.0_f64;
    let mut zipper_cnt = 0_usize;
    let ch = h / 2;
    let cw = w / 2;
    let cell_step = ((ch * cw) / 65536).max(1);
    let stride_1d = (cell_step as f32).sqrt().round().max(1.0) as usize;
    // Round 111 + Round 114: Auto-detect green diagonal with direct 2D stride stepping.
    let mut diag0_diff = 0.0_f64;
    let mut diag1_diff = 0.0_f64;
    let mut diag_cnt = 0_usize;
    for cy in (1..(ch - 1)).step_by(stride_1d) {
        let r0 = (cy * 2) * w;
        let r1 = (cy * 2 + 1) * w;
        for cx in (1..(cw - 1)).step_by(stride_1d) {
            let x = cx * 2;
            let p00 = merged[r0 + x];
            let p01 = merged[r0 + x + 1];
            let p10 = merged[r1 + x];
            let p11 = merged[r1 + x + 1];
            let cmax = p00.max(p01).max(p10).max(p11);
            if (0.08..=0.90).contains(&cmax) {
                diag0_diff += (p00 - p11).abs() as f64;
                diag1_diff += (p01 - p10).abs() as f64;
                diag_cnt += 1;
            }
        }
    }
    let green_on_main_diag = diag_cnt >= 64 && diag0_diff < diag1_diff * 0.85;

    for cy in (1..(ch - 1)).step_by(stride_1d) {
        let r0 = (cy * 2) * w;
        let r1 = (cy * 2 + 1) * w;
        for cx in (1..(cw - 1)).step_by(stride_1d) {
            let x = cx * 2;
            let p00 = merged[r0 + x];
            let p01 = merged[r0 + x + 1];
            let p10 = merged[r1 + x];
            let p11 = merged[r1 + x + 1];
            let cmax = p00.max(p01).max(p10).max(p11);
            if cmax >= 1.2 {
                let (g0, g1, rb0, rb1) = if green_on_main_diag {
                    (p00, p11, p01, p10)
                } else {
                    (p01, p10, p00, p11)
                };
                let g_hi = g0.max(g1);
                let g_diff = (g0 - g1).abs();
                zipper_sum += (g_diff / cmax.max(0.5)) as f64;
                zipper_cnt += 1;
                if rb0.min(rb1) > g_hi * 1.35 && g_hi >= 0.5 {
                    magenta_cells += 1;
                }
            }
            // Check for collapsed 0-EV black hole surrounded by bright recovered HDR cells
            if cmax <= 1.25 {
                let mut bright_nb = 0_u32;
                for dy in -1_isize..=1 {
                    let ny = (cy as isize + dy) as usize;
                    let nr0 = (ny * 2) * w;
                    let nr1 = (ny * 2 + 1) * w;
                    for dx in -1_isize..=1 {
                        if dy == 0 && dx == 0 {
                            continue;
                        }
                        let nx = (cx as isize + dx) as usize * 2;
                        let nmax = merged[nr0 + nx]
                            .max(merged[nr0 + nx + 1])
                            .max(merged[nr1 + nx])
                            .max(merged[nr1 + nx + 1]);
                        if nmax >= (cmax * 3.0).max(3.5) {
                            bright_nb += 1;
                        }
                    }
                }
                if bright_nb >= 6 {
                    black_holes += 1;
                }
            }
        }
    }
    let zipper_score = if zipper_cnt > 0 {
        (zipper_sum / zipper_cnt as f64) as f32
    } else {
        0.0
    };
    (black_holes, zipper_score, magenta_cells)
}

fn merge_bayer_burst_generic<F: RawFramePixels>(
    frames: &[F],
    max_extend_stops: f32,
) -> MergedBayerResult {
    assert!(!frames.is_empty(), "frames must not be empty");
    let w = frames[0].width();
    let h = frames[0].height();
    let max_stops = max_extend_stops.clamp(1.0, 12.0);
    let max_headroom = 2.0_f32.powf(max_stops);

    // Round 108: Lucky Reference Frame selection among same-resolution Base0Ev burst frames.
    // Prevents a single motion-blurred frame[0] from degrading the entire merged output.
    let ev0 = frames[0].exposure_product().max(1e-9);
    let (hw0, hh0, l0_0, s0_0) = build_bayer_half_luma(&frames[0], 1.0);
    let mut best_ref_idx = 0_usize;
    let mut best_ref_l0 = l0_0;
    let mut best_ref_s0 = s0_0;
    let base_candidates: Vec<usize> = frames
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, f)| {
            if f.width() != w || f.height() != h || f.len() != w * h {
                return false;
            }
            let g = ev0 / f.exposure_product().max(1e-9);
            (0.85..=1.18).contains(&g)
        })
        .map(|(i, _)| i)
        .collect();
    if !base_candidates.is_empty() {
        let score0 = compute_half_luma_sharpness(&best_ref_l0, &best_ref_s0, hw0, hh0);
        let mut best_score = score0 * 1.15;
        for cand_idx in base_candidates {
            let (_, _, cl0, cs0) = build_bayer_half_luma(&frames[cand_idx], 1.0);
            let sc = compute_half_luma_sharpness(&cl0, &cs0, hw0, hh0);
            if sc > best_score {
                best_score = sc;
                best_ref_idx = cand_idx;
                best_ref_l0 = cl0;
                best_ref_s0 = cs0;
            }
        }
    }

    let ref_f = &frames[best_ref_idx];
    let (sigma_read_sq, shot_slope) = estimate_bayer_noise_model(ref_f);
    let ref_noise_std = sigma_read_sq.sqrt();

    let ref_ev = ref_f.exposure_product().max(1e-9);
    let (hw, hh) = (hw0, hh0);
    let ref_pyr = RefAlignPyramid::build(best_ref_l0, best_ref_s0, hw, hh);

    let mut active_indices: Vec<usize> = Vec::new();
    let mut active_metas: Vec<ActiveFrameMeta> = Vec::new();
    let mut alt_black_offset_max_dn = 0.0_f32;
    let mut dropped = 0_usize;
    let mut highlight_dropped = 0_usize;
    let mut shadow_dropped = 0_usize;
    let mut base_partial_frames = 0_usize;
    let mut effective_headroom = 1.0_f32;
    let mut true_clip_ceil = 1.0_f32;
    let mut frame_aligned_ratios: Vec<f32> = Vec::with_capacity(frames.len().saturating_sub(1));
    let mut empirical_gain_ratios: Vec<f32> = Vec::with_capacity(frames.len().saturating_sub(1));

    // Round 168: Process non-ref frames in ascending gain_to_ref order so shallower -EV
    // brackets (e.g. -4 EV) align before deeper -EV brackets (-8 / -12+ EV) and can serve
    // as warped 0-EV-space bridge reference pyramids.
    let mut ordered_frame_indices: Vec<(usize, f32)> = frames
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != best_ref_idx)
        .map(|(i, f)| {
            let g = (ref_ev / f.exposure_product().max(1e-9)).clamp(1.0 / max_headroom, max_headroom);
            (i, g)
        })
        .collect();
    ordered_frame_indices.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut minus_ev_bridge: Option<(f32, f32, RefAlignPyramid)> = None;

    for (ord_pos, &(frame_idx, _)) in ordered_frame_indices.iter().enumerate() {
        let f = &frames[frame_idx];
        if f.width() != w || f.height() != h || f.len() != w * h {
            dropped += 1;
            frame_aligned_ratios.push(0.0);
            empirical_gain_ratios.push(1.0);
            continue;
        }
        let f_ev = f.exposure_product().max(1e-9);
        let gain_to_ref = (ref_ev / f_ev).clamp(1.0 / max_headroom, max_headroom);
        let role = FrameRole::from_gain_to_ref(gain_to_ref);

        let is_dropped_fn = |a: &TileAlignment| -> bool {
            match role {
                FrameRole::HighlightMinusEv => {
                    (a.aligned_ratio < 0.20 && a.highlight_zone_ratio < 0.28)
                        || a.good_info_tiles == 0
                        || a.highlight_silhouette_overlap < 0.35
                }
                FrameRole::ShadowPlusEv => {
                    (a.shadow_info_tiles >= 4 && a.shadow_zone_ratio < 0.25)
                        || (a.shadow_info_tiles < 4 && a.aligned_ratio < 0.25)
                        || a.good_info_tiles == 0
                }
                FrameRole::Base0Ev => a.aligned_ratio < 0.15 || a.good_info_tiles < 3,
            }
        };

        let mut align_opt: Option<TileAlignment> = None;
        if role == FrameRole::HighlightMinusEv {
            if let Some((b_gain, b_noise_sq, ref b_pyr)) = minus_ev_bridge {
                if gain_to_ref >= b_gain * 3.0 {
                    let rel_gain = (gain_to_ref / b_gain).clamp(1.0, max_headroom);
                    let (_, _, alt_l0_rel, alt_s0_rel) = build_bayer_half_luma(f, rel_gain);
                    let bridged = align_half_luma_pyramid(
                        b_pyr,
                        &alt_l0_rel,
                        &alt_s0_rel,
                        rel_gain,
                        b_noise_sq,
                        shot_slope,
                    );
                    if !is_dropped_fn(&bridged) {
                        align_opt = Some(bridged);
                    }
                }
            }
        }
        let align = match align_opt {
            Some(a) => a,
            None => {
                let (_, _, alt_l0, alt_s0) = build_bayer_half_luma(f, gain_to_ref);
                align_half_luma_pyramid(
                    &ref_pyr,
                    &alt_l0,
                    &alt_s0,
                    gain_to_ref,
                    sigma_read_sq,
                    shot_slope,
                )
            }
        };
        frame_aligned_ratios.push(align.aligned_ratio);

        let should_drop = is_dropped_fn(&align);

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
        let (empirical_gains, alt_black_offset) =
            calibrate_empirical_channel_gains(ref_f, f, &align, gain_to_ref, hw, hh);
        let avg_emp = (empirical_gains[0] + empirical_gains[1] + empirical_gains[2] + empirical_gains[3]) * 0.25;
        empirical_gain_ratios.push(if gain_to_ref > 1e-6 { avg_emp / gain_to_ref } else { 1.0 });
        let effective_gain_to_ref = if role == FrameRole::HighlightMinusEv {
            if avg_emp < 1.12 { 1.0 } else { avg_emp }
        } else {
            gain_to_ref
        };
        if effective_gain_to_ref > 1.15 {
            let max_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::max);
            let min_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::min);
            effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
            true_clip_ceil = true_clip_ceil.max(min_emp.min(max_headroom));
            let fb = f.black();
            let fw = f.white();
            for c in 0..4 {
                alt_black_offset_max_dn =
                    alt_black_offset_max_dn.max(alt_black_offset[c].abs() * (fw[c] - fb[c]).max(1.0));
            }
        }
        let alt_noise_std = if effective_gain_to_ref > 1.05 {
            estimate_bayer_noise_model(f).0.sqrt()
        } else {
            0.0
        };
        // Lazily build a warped bridge pyramid only if a deeper -EV frame (>= 3x gain) follows.
        if role == FrameRole::HighlightMinusEv && gain_to_ref >= 2.0 {
            let has_deeper = ordered_frame_indices[ord_pos + 1..]
                .iter()
                .any(|&(_, ng)| ng >= gain_to_ref * 3.0);
            if has_deeper {
                let (_, _, nat_l0, nat_s0) = build_bayer_half_luma(f, 1.0);
                let (w_l0, w_s0) = warp_half_luma_to_ref(&nat_l0, &nat_s0, hw, hh, &align);
                let b_pyr = RefAlignPyramid::build(w_l0, w_s0, hw, hh);
                let b_noise_sq = (alt_noise_std * alt_noise_std).max(1e-7);
                minus_ev_bridge = Some((gain_to_ref, b_noise_sq, b_pyr));
            }
        }
        active_indices.push(frame_idx);
        active_metas.push(ActiveFrameMeta {
            gain_to_ref: effective_gain_to_ref,
            empirical_gains,
            align,
            fusion_confs,
            alt_noise_std,
            alt_black_offset,
        });
    }
    drop(minus_ev_bridge);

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
            view: frames[fi].as_fast_window().with_norm_black_offset(meta.alt_black_offset),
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
        true_clip_ceil,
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
        true_clip_ceil,
        ref_noise_std,
        ref_ev,
        frame_aligned_ratios,
        empirical_gain_ratios,
        alt_black_offset_max_dn,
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
        #[allow(dead_code)]
        tile_width: usize,
        #[allow(dead_code)]
        tile_length: usize,
        offsets: Vec<u64>,
        byte_counts: Vec<u64>,
    },
}

struct DngPatchLayout {
    little_endian: bool,
    storage: DngPixelStorage,
    ifd_offset: usize,
    pointer_loc: usize,
    #[allow(dead_code)]
    white_level_value_offset: Option<(u64, u16, u32)>, // (file_offset, type_id, count)
    #[allow(dead_code)]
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

#[allow(dead_code)]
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
    let mut queue = vec![(ifd0, 4_usize)];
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
                queue.push((next_ifd, next_ptr_off));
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
                    ifd_offset: ifd_off,
                    pointer_loc: ptr_loc,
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
                        ifd_offset: ifd_off,
                        pointer_loc: ptr_loc,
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
    #[allow(dead_code)]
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
#[allow(dead_code)]
fn rewrite_compressed_base_dng_to_uncompressed<F>(
    base_bytes: &mut Vec<u8>,
    expected_w: usize,
    expected_h: usize,
    encode_px: F,
) -> Option<(bool, Option<(u64, u16, u32)>, Option<u64>, usize, usize)>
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
    if base_bytes.len() >= 16 && (&base_bytes[base_bytes.len() - 16..base_bytes.len() - 8] == PM_HDR_MAGIC || &base_bytes[base_bytes.len() - 16..base_bytes.len() - 8] == PM_HDR_MAGIC_V2) {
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

    Some((le, white_level_loc, loc.baseline_exposure_offset, new_ifd_off as usize, loc.pointer_loc))
}

fn make_tiff_byte4_entry(tag: u16, bytes: [u8; 4], le: bool) -> [u8; 12] {
    let mut e = [0_u8; 12];
    let t = if le { tag.to_le_bytes() } else { tag.to_be_bytes() };
    let ty = if le { 1_u16.to_le_bytes() } else { 1_u16.to_be_bytes() };
    let c = if le { 4_u32.to_le_bytes() } else { 4_u32.to_be_bytes() };
    e[0..2].copy_from_slice(&t);
    e[2..4].copy_from_slice(&ty);
    e[4..8].copy_from_slice(&c);
    e[8..12].copy_from_slice(&bytes);
    e
}

fn parse_tiff_ifd_entries(buf: &[u8], ifd_off: usize, le: bool) -> Option<(Vec<(u16, [u8; 12])>, u32)> {
    if ifd_off + 2 > buf.len() {
        return None;
    }
    let n = read_u16_e(buf, ifd_off, le) as usize;
    let next_ptr_off = ifd_off + 2 + n * 12;
    if next_ptr_off + 4 > buf.len() {
        return None;
    }
    let mut entries = Vec::with_capacity(n + 8);
    for i in 0..n {
        let e = ifd_off + 2 + i * 12;
        let tag = read_u16_e(buf, e, le);
        let mut raw = [0_u8; 12];
        raw.copy_from_slice(&buf[e..e + 12]);
        entries.push((tag, raw));
    }
    let orig_next_ifd = read_u32_e(buf, next_ptr_off, le);
    Some((entries, orig_next_ifd))
}

fn read_srational_from_ifd_entry(buf: &[u8], raw_entry: &[u8; 12], le: bool) -> Option<f32> {
    let typ = read_u16_e(raw_entry, 2, le);
    let cnt = read_u32_e(raw_entry, 4, le);
    if typ != 10 || cnt < 1 {
        return None;
    }
    let off = read_u32_e(raw_entry, 8, le) as usize;
    if off + 8 > buf.len() {
        return None;
    }
    let num = read_u32_e(buf, off, le) as i32;
    let den = read_u32_e(buf, off + 4, le) as i32;
    if den != 0 {
        Some(num as f32 / den as f32)
    } else {
        None
    }
}

fn append_tiff_srational_ev(buf: &mut Vec<u8>, ev: f32, le: bool) -> Option<u32> {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
    let off = u32::try_from(buf.len()).ok()?;
    let num = (ev * 1000.0).round() as i32;
    let den = 1000_i32;
    if le {
        buf.extend_from_slice(&num.to_le_bytes());
        buf.extend_from_slice(&den.to_le_bytes());
    } else {
        buf.extend_from_slice(&num.to_be_bytes());
        buf.extend_from_slice(&den.to_be_bytes());
    }
    Some(off)
}

fn write_rebuilt_tiff_ifd(
    buf: &mut Vec<u8>,
    mut entries: Vec<(u16, [u8; 12])>,
    orig_next_ifd: u32,
    ptr_loc: usize,
    le: bool,
) -> Option<u32> {
    entries.sort_by_key(|(tag, _)| *tag);
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
    let new_off = u32::try_from(buf.len()).ok()?;
    let count = u16::try_from(entries.len()).ok()?;
    buf.extend_from_slice(&if le { count.to_le_bytes() } else { count.to_be_bytes() });
    for (_, raw) in &entries {
        buf.extend_from_slice(raw);
    }
    buf.extend_from_slice(&if le { orig_next_ifd.to_le_bytes() } else { orig_next_ifd.to_be_bytes() });
    if ptr_loc.checked_add(4).is_some_and(|end| end <= buf.len()) {
        write_u32_e(buf, ptr_loc, new_off, le);
    }
    Some(new_off)
}

fn strip_pm_hdr_footer(buf: &mut Vec<u8>) {
    if buf.len() >= 16 {
        let magic = &buf[buf.len() - 16..buf.len() - 8];
        if magic == PM_HDR_MAGIC || magic == PM_HDR_MAGIC_V2 || magic == PM_HDR_MAGIC_V3 {
            buf.truncate(buf.len() - 16);
        }
    }
}

fn tiff_type_byte_size(typ: u16) -> usize {
    match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 1,
    }
}

/// Safely reclaims the dead old 16-bit (or compressed) RAW pixel region `[old_min, old_max)`
/// before appending the new 32-bit float strip, preventing 24-100 MB of wasted dead bytes.
/// Handles both:
/// - Case 1 (`old_max == buf.len()`): simple truncation, zero pointer updates.
/// - Case 2 (`old_max < buf.len()`): e.g. Android `ensureDngExifMetadataInPlace` appended ~2 KB
///   of EXIF/IFD0 after the original strip. Verifies no non-RAW TIFF pointer references inside
///   `[old_min, old_max)`, shifts the tail block down, and adjusts all offsets `>= old_max`.
fn compact_dead_raw_region_if_safe(
    buf: &mut Vec<u8>,
    le: bool,
    old_min: usize,
    old_max: usize,
    raw_ifd_off: &mut usize,
    raw_ifd_ptr_loc: &mut usize,
) {
    if old_min < 16 || old_max <= old_min || old_max > buf.len() {
        return;
    }
    if old_max == buf.len() {
        buf.truncate(old_min);
        return;
    }
    let dst_off = (old_min + 3) & !3;
    if dst_off >= old_max {
        return;
    }
    let shift = old_max - dst_off;
    if shift < 4096 {
        return;
    }

    // Walk all reachable IFDs to verify no non-RAW data points inside [old_min, old_max)
    // and collect all 4-byte offset slots that point to >= old_max.
    let mut visited_ifds: Vec<usize> = Vec::new();
    let mut queue: Vec<usize> = Vec::new();
    let mut offset_slots: Vec<usize> = Vec::new();

    let ifd0_off = read_u32_e(buf, 4, le) as usize;
    if ifd0_off >= old_min && ifd0_off < old_max {
        return;
    }
    if ifd0_off >= old_max {
        offset_slots.push(4);
    }
    queue.push(ifd0_off);

    while let Some(ifd_off) = queue.pop() {
        if ifd_off == 0 || ifd_off + 2 > buf.len() || visited_ifds.contains(&ifd_off) || visited_ifds.len() > 32 {
            continue;
        }
        if ifd_off >= old_min && ifd_off < old_max {
            return;
        }
        visited_ifds.push(ifd_off);
        let n = read_u16_e(buf, ifd_off, le) as usize;
        let next_ptr_loc = ifd_off + 2 + n * 12;
        if next_ptr_loc + 4 > buf.len() {
            return;
        }
        let is_raw_ifd = ifd_off == *raw_ifd_off;

        for i in 0..n {
            let e = ifd_off + 2 + i * 12;
            let tag = read_u16_e(buf, e, le);
            let typ = read_u16_e(buf, e + 2, le);
            let cnt = read_u32_e(buf, e + 4, le) as usize;
            let total_bytes = cnt.saturating_mul(tiff_type_byte_size(typ));

            // Skip old RAW pixel layout tags on the RAW IFD (they are about to be replaced)
            if is_raw_ifd && matches!(tag, 0x0111 | 0x0117 | 0x0144 | 0x0145) {
                continue;
            }

            let is_sub_ifd_ptr = matches!(tag, 0x014A | 0x8769 | 0x8825 | 0xA005);
            if total_bytes > 4 {
                let off = read_u32_e(buf, e + 8, le) as usize;
                let end = off.saturating_add(total_bytes);
                if off < old_max && end > old_min {
                    return; // Non-RAW data overlaps dead region; abort compaction safely
                }
                if off >= old_max {
                    offset_slots.push(e + 8);
                }
                if tag == 0x014A && (typ == 4 || typ == 13) {
                    for k in 0..cnt.min(16) {
                        let slot = off + k * 4;
                        if slot + 4 <= buf.len() {
                            let sub = read_u32_e(buf, slot, le) as usize;
                            if sub >= old_min && sub < old_max {
                                return;
                            }
                            if sub >= old_max {
                                offset_slots.push(slot);
                            }
                            if sub > 0 && sub < buf.len() {
                                queue.push(sub);
                            }
                        }
                    }
                }
            } else if is_sub_ifd_ptr && cnt == 1 {
                let sub = read_u32_e(buf, e + 8, le) as usize;
                if sub >= old_min && sub < old_max {
                    return;
                }
                if sub >= old_max {
                    offset_slots.push(e + 8);
                }
                if sub > 0 && sub < buf.len() {
                    queue.push(sub);
                }
            }
        }

        let next_ifd = read_u32_e(buf, next_ptr_loc, le) as usize;
        if next_ifd >= old_min && next_ifd < old_max {
            return;
        }
        if next_ifd >= old_max {
            offset_slots.push(next_ptr_loc);
        }
        if next_ifd > 0 && next_ifd < buf.len() {
            queue.push(next_ifd);
        }
    }

    // Deduplicate slots and adjust all offsets >= old_max BEFORE moving tail bytes
    offset_slots.sort_unstable();
    offset_slots.dedup();
    for slot in offset_slots {
        let cur = read_u32_e(buf, slot, le) as usize;
        if cur >= old_max {
            write_u32_e(buf, slot, (cur - shift) as u32, le);
        }
    }

    let tail_len = buf.len() - old_max;
    buf.copy_within(old_max..old_max + tail_len, dst_off);
    buf.truncate(dst_off + tail_len);

    if *raw_ifd_off >= old_max {
        *raw_ifd_off -= shift;
    }
    if *raw_ifd_ptr_loc >= old_max {
        *raw_ifd_ptr_loc -= shift;
    }
}

/// Round 117: Writes merged scene-linear Bayer pixels as a strict Adobe DNG 1.4 32-bit IEEE
/// Floating-Point normalized single-strip RAW (`SampleFormat=3, BitsPerSample=32, Compression=1,
/// BlackLevel=0, WhiteLevel=1, DNGVersion/DNGBackwardVersion=1.4.0.0, BaselineExposure=orig_ev + headroom_ev`).
/// Pixel values are normalized to `[neg_floor, 1.0]` where `1.0 == 2^headroom_ev` (`true_clip_ceil`),
/// matching Adobe Photoshop Camera Raw / Lightroom HDR Merge & Android SkRawCodec (`dng_sdk`) while
/// preserving full 24+ EV (+10 EV highlights, -14+ EV shadows) at full 23-bit f32 precision.
fn strip_gain_maps_from_ifd_entries(
    base_bytes: &mut Vec<u8>,
    entries: &mut Vec<(u16, [u8; 12])>,
    le: bool,
) {
    let mut i = 0_usize;
    while i < entries.len() {
        let (tag, raw) = entries[i];
        if tag == 0xC74D || tag == 0xC74E {
            let cnt = read_u32_e(&raw, 4, le) as usize;
            let off = read_u32_e(&raw, 8, le) as usize;
            if cnt >= 4 && off + cnt <= base_bytes.len() {
                let blob = base_bytes[off..off + cnt].to_vec();
                match crate::dng_opcodes::strip_gain_maps_from_opcode_list(&blob) {
                    None => {
                        entries.remove(i);
                        continue;
                    }
                    Some(stripped) if stripped.len() != blob.len() => {
                        while base_bytes.len() % 4 != 0 {
                            base_bytes.push(0);
                        }
                        if let (Ok(new_off), Ok(new_cnt)) = (
                            u32::try_from(base_bytes.len()),
                            u32::try_from(stripped.len()),
                        ) {
                            base_bytes.extend_from_slice(&stripped);
                            entries[i] = (tag, make_tiff_ifd_entry(tag, 7, new_cnt, new_off, le));
                        }
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }
}

#[allow(dead_code)]
fn write_float32_hdr_dng(
    base_bytes: &mut Vec<u8>,
    expected_w: usize,
    expected_h: usize,
    linear_bayer: &[f32],
    headroom_ev: f32,
) -> Option<(u32, f32)> {
    write_float32_hdr_dng_with_opts(base_bytes, expected_w, expected_h, linear_bayer, headroom_ev, false)
}

fn write_float32_hdr_dng_with_opts(
    base_bytes: &mut Vec<u8>,
    expected_w: usize,
    expected_h: usize,
    linear_bayer: &[f32],
    headroom_ev: f32,
    strip_consumed_gain_maps: bool,
) -> Option<(u32, f32)> {
    if base_bytes.len() < 16 || linear_bayer.len() < expected_w.checked_mul(expected_h)? {
        return None;
    }
    strip_pm_hdr_footer(base_bytes);

    // Locate RAW CFA IFD (uncompressed or compressed) and optional dead old pixel byte span
    let (le, mut raw_ifd_off, mut raw_ifd_ptr_loc, dead_span) =
        if let Some(layout) = find_uncompressed_cfa_layout(base_bytes, expected_w, expected_h) {
            let span = match &layout.storage {
                DngPixelStorage::Strips { offsets, byte_counts }
                | DngPixelStorage::Tiles { offsets, byte_counts, .. } => {
                    let mut min_o = usize::MAX;
                    let mut max_e = 0_usize;
                    for (&o, &c) in offsets.iter().zip(byte_counts.iter()) {
                        let o_u = o as usize;
                        let e_u = o_u.saturating_add(c as usize);
                        if o_u < min_o { min_o = o_u; }
                        if e_u > max_e { max_e = e_u; }
                    }
                    if min_o < max_e && max_e <= base_bytes.len() {
                        Some((min_o, max_e))
                    } else {
                        None
                    }
                }
            };
            (layout.little_endian, layout.ifd_offset, layout.pointer_loc, span)
        } else if let Some(loc) = find_compressed_cfa_ifd(base_bytes, expected_w, expected_h) {
            (loc.little_endian, loc.ifd_offset, loc.pointer_loc, None)
        } else {
            return None;
        };

    // Reclaim dead 16-bit RAW pixel strip when safe so output size is ~4 bytes/px (no dead bloat)
    if let Some((old_min, old_max)) = dead_span {
        compact_dead_raw_region_if_safe(
            base_bytes,
            le,
            old_min,
            old_max,
            &mut raw_ifd_off,
            &mut raw_ifd_ptr_loc,
        );
    }

    // 4-byte align before appending contiguous 32-bit IEEE float Bayer strip
    while base_bytes.len() % 4 != 0 {
        base_bytes.push(0);
    }
    let raw_data_off = u32::try_from(base_bytes.len()).ok()?;
    let total_px = expected_w.checked_mul(expected_h)?;
    let raw_byte_count = u32::try_from(total_px.checked_mul(4)?).ok()?;

    let scale = if headroom_ev > 1e-4 {
        2.0_f32.powf(headroom_ev)
    } else {
        1.0_f32
    };
    let inv_scale = 1.0_f32 / scale;
    let neg_floor = -0.25_f32 * inv_scale;

    let mut strip_bytes = vec![0u8; raw_byte_count as usize];
    strip_bytes
        .par_chunks_mut(4 * 4096)
        .enumerate()
        .for_each(|(chunk_idx, out)| {
            let px_start = chunk_idx * 4096;
            for (j, quad) in out.chunks_exact_mut(4).enumerate() {
                let lin = linear_bayer[px_start + j];
                let norm = if lin.is_finite() {
                    (lin * inv_scale).clamp(neg_floor, 1.0)
                } else {
                    0.0_f32
                };
                let b = if le { norm.to_le_bytes() } else { norm.to_be_bytes() };
                quad[0] = b[0];
                quad[1] = b[1];
                quad[2] = b[2];
                quad[3] = b[3];
            }
        });
    base_bytes.extend_from_slice(&strip_bytes);
    drop(strip_bytes);

    let ifd0_off = read_u32_e(base_bytes, 4, le) as usize;
    let resolve_dng_ver = |entries: &[(u16, [u8; 12])]| -> [u8; 4] {
        for (tag, raw) in entries {
            if *tag == 0xC612 {
                let v = [raw[8], raw[9], raw[10], raw[11]];
                if (v[0] > 1) || (v[0] == 1 && v[1] >= 4) {
                    return v;
                }
            }
        }
        [1, 4, 0, 0]
    };

    let push_f32_raw_tags = |entries: &mut Vec<(u16, [u8; 12])>| {
        entries.push((0x0102, make_tiff_ifd_entry(0x0102, 3, 1, 32, le))); // BitsPerSample = 32
        entries.push((0x0103, make_tiff_ifd_entry(0x0103, 3, 1, 1, le)));  // Compression = 1 (Uncompressed)
        entries.push((0x0111, make_tiff_ifd_entry(0x0111, 4, 1, raw_data_off, le)));
        entries.push((0x0116, make_tiff_ifd_entry(0x0116, 4, 1, expected_h as u32, le)));
        entries.push((0x0117, make_tiff_ifd_entry(0x0117, 4, 1, raw_byte_count, le)));
        entries.push((0x0153, make_tiff_ifd_entry(0x0153, 3, 1, 3, le)));  // SampleFormat = 3 (IEEEFP)
        entries.push((0xC61A, make_tiff_ifd_entry(0xC61A, 4, 1, 0, le)));  // BlackLevel = 0
        entries.push((0xC61D, make_tiff_ifd_entry(0xC61D, 4, 1, 1, le)));  // WhiteLevel = 1 (DNG 1.4 float standard)
    };

    if raw_ifd_off == ifd0_off {
        let (orig_entries, orig_next_ifd) = parse_tiff_ifd_entries(base_bytes, ifd0_off, le)?;
        let dng_ver = resolve_dng_ver(&orig_entries);
        let orig_ev = orig_entries
            .iter()
            .find(|(t, _)| *t == 0xC62A)
            .and_then(|(_, raw)| read_srational_from_ifd_entry(base_bytes, raw, le))
            .unwrap_or(0.0);
        let new_ev = (orig_ev + headroom_ev).clamp(-8.0, 14.0);
        let be_off = append_tiff_srational_ev(base_bytes, new_ev, le)?;

        // Extract CFA pattern (0x828E) & AsShotNeutral (0xC628) if present for preview WB
        let cfa_pat: [u8; 4] = orig_entries
            .iter()
            .find(|(t, _)| *t == 0x828E)
            .map(|(_, raw)| [raw[8], raw[9], raw[10], raw[11]])
            .unwrap_or([0, 1, 1, 2]);
        let mut wb_gains = [1.0_f32, 1.0, 1.0];
        if let Some((_, raw)) = orig_entries.iter().find(|(t, _)| *t == 0xC628) {
            let off = read_u32_e(raw, 8, le) as usize;
            if off + 24 <= base_bytes.len() {
                let mut inv = [1.0_f32; 3];
                for c in 0..3 {
                    let num = read_u32_e(base_bytes, off + c * 8, le) as f32;
                    let den = read_u32_e(base_bytes, off + c * 8 + 4, le) as f32;
                    if num > 1e-6 && den > 1e-6 {
                        inv[c] = den / num;
                    }
                }
                let g_ref = inv[1].max(1e-4);
                wb_gains = [
                    (inv[0] / g_ref).clamp(0.5, 4.0),
                    1.0,
                    (inv[2] / g_ref).clamp(0.5, 4.0),
                ];
            }
        }
        let (pw, ph, prev_rgb8) = crate::double_exposure::build_rgb8_preview_from_bayer_f32(
            linear_bayer,
            expected_w,
            expected_h,
            cfa_pat,
            wb_gains,
            512,
        );
        while base_bytes.len() % 4 != 0 {
            base_bytes.push(0);
        }
        let prev_off = u32::try_from(base_bytes.len()).ok()?;
        let prev_len = u32::try_from(prev_rgb8.len()).ok()?;
        base_bytes.extend_from_slice(&prev_rgb8);
        while base_bytes.len() % 4 != 0 {
            base_bytes.push(0);
        }
        let bps8_off = u32::try_from(base_bytes.len()).ok()?;
        for _ in 0..3 {
            base_bytes.extend_from_slice(&if le { 8_u16.to_le_bytes() } else { 8_u16.to_be_bytes() });
        }

        // Write full-res 32-bit float CFA into a dedicated SubIFD (NewSubfileType = 0)
        let mut sub_entries: Vec<(u16, [u8; 12])> = orig_entries
            .iter()
            .copied()
            .filter(|(tag, _)| {
                !matches!(
                    *tag,
                    0x00FE | 0x0102 | 0x0103 | 0x010F | 0x0110 | 0x0111 | 0x0112 | 0x0116
                        | 0x0117 | 0x0131 | 0x0132 | 0x0142 | 0x0143 | 0x0144 | 0x0145 | 0x014A
                        | 0x0153 | 0x8769 | 0x8825 | 0xC612 | 0xC613 | 0xC614 | 0xC618 | 0xC619
                        | 0xC61A | 0xC61B | 0xC61C | 0xC61D | 0xC621 | 0xC622 | 0xC623 | 0xC624
                        | 0xC627 | 0xC628 | 0xC62A | 0xC65A | 0xC65B | 0xC714 | 0xC715
                )
            })
            .collect();
        sub_entries.push((0x00FE, make_tiff_ifd_entry(0x00FE, 4, 1, 0, le))); // Full-res RAW
        push_f32_raw_tags(&mut sub_entries);
        if strip_consumed_gain_maps {
            strip_gain_maps_from_ifd_entries(base_bytes, &mut sub_entries, le);
        }
        let sub_ifd_off = write_rebuilt_tiff_ifd(base_bytes, sub_entries, 0, usize::MAX, le)?;

        // Rebuild IFD0 as 8-bit RGB preview (NewSubfileType = 1) + DNG metadata + SubIFDs (0x014A)
        let mut ifd0_entries: Vec<(u16, [u8; 12])> = orig_entries
            .into_iter()
            .filter(|(tag, _)| {
                !matches!(
                    *tag,
                    0x00FE | 0x0100 | 0x0101 | 0x0102 | 0x0103 | 0x0106 | 0x0111 | 0x0115
                        | 0x0116 | 0x0117 | 0x011C | 0x0142 | 0x0143 | 0x0144 | 0x0145 | 0x014A
                        | 0x0153 | 0x828D | 0x828E | 0xC612 | 0xC613 | 0xC616 | 0xC617 | 0xC618
                        | 0xC619 | 0xC61A | 0xC61B | 0xC61C | 0xC61D | 0xC61E | 0xC61F | 0xC620
                        | 0xC62A | 0xC68D
                )
            })
            .collect();
        ifd0_entries.push((0x00FE, make_tiff_ifd_entry(0x00FE, 4, 1, 1, le))); // Reduced-res preview
        ifd0_entries.push((0x0100, make_tiff_ifd_entry(0x0100, 4, 1, pw, le)));
        ifd0_entries.push((0x0101, make_tiff_ifd_entry(0x0101, 4, 1, ph, le)));
        ifd0_entries.push((0x0102, make_tiff_ifd_entry(0x0102, 3, 3, bps8_off, le))); // [8, 8, 8]
        ifd0_entries.push((0x0103, make_tiff_ifd_entry(0x0103, 3, 1, 1, le))); // Uncompressed
        ifd0_entries.push((0x0106, make_tiff_ifd_entry(0x0106, 3, 1, 2, le))); // RGB
        ifd0_entries.push((0x0111, make_tiff_ifd_entry(0x0111, 4, 1, prev_off, le)));
        ifd0_entries.push((0x0115, make_tiff_ifd_entry(0x0115, 3, 1, 3, le))); // SamplesPerPixel = 3
        ifd0_entries.push((0x0116, make_tiff_ifd_entry(0x0116, 4, 1, ph, le)));
        ifd0_entries.push((0x0117, make_tiff_ifd_entry(0x0117, 4, 1, prev_len, le)));
        ifd0_entries.push((0x011C, make_tiff_ifd_entry(0x011C, 3, 1, 1, le))); // Chunky
        ifd0_entries.push((0x014A, make_tiff_ifd_entry(0x014A, 4, 1, sub_ifd_off, le)));
        ifd0_entries.push((0xC612, make_tiff_byte4_entry(0xC612, dng_ver, le)));
        ifd0_entries.push((0xC613, make_tiff_byte4_entry(0xC613, [1, 4, 0, 0], le)));
        ifd0_entries.push((0xC62A, make_tiff_ifd_entry(0xC62A, 10, 1, be_off, le)));
        if strip_consumed_gain_maps {
            strip_gain_maps_from_ifd_entries(base_bytes, &mut ifd0_entries, le);
        }
        write_rebuilt_tiff_ifd(base_bytes, ifd0_entries, orig_next_ifd, 4, le)?;
        Some((1, new_ev))
    } else {
        // Step A: Rebuild RAW SubIFD / IFD1 first so raw_ifd_ptr_loc (which may live inside old IFD0)
        // is already updated before Step B copies IFD0 entries.
        let (orig_raw_entries, orig_raw_next) = parse_tiff_ifd_entries(base_bytes, raw_ifd_off, le)?;
        let mut raw_entries: Vec<(u16, [u8; 12])> = orig_raw_entries
            .into_iter()
            .filter(|(tag, _)| {
                !matches!(
                    *tag,
                    0x0102 | 0x0103 | 0x0111 | 0x0116 | 0x0117 | 0x0142 | 0x0143 | 0x0144 | 0x0145
                        | 0x0153 | 0xC618 | 0xC619 | 0xC61A | 0xC61B | 0xC61C | 0xC61D
                )
            })
            .collect();
        push_f32_raw_tags(&mut raw_entries);
        if strip_consumed_gain_maps {
            strip_gain_maps_from_ifd_entries(base_bytes, &mut raw_entries, le);
        }
        write_rebuilt_tiff_ifd(base_bytes, raw_entries, orig_raw_next, raw_ifd_ptr_loc, le)?;

        // Step B: Rebuild IFD0 with DNGVersion >= 1.4, DNGBackwardVersion = 1.4, BaselineExposure
        let (orig_ifd0_entries, orig_ifd0_next) = parse_tiff_ifd_entries(base_bytes, ifd0_off, le)?;
        let dng_ver = resolve_dng_ver(&orig_ifd0_entries);
        let orig_ev = orig_ifd0_entries
            .iter()
            .find(|(t, _)| *t == 0xC62A)
            .and_then(|(_, raw)| read_srational_from_ifd_entry(base_bytes, raw, le))
            .unwrap_or(0.0);
        let new_ev = (orig_ev + headroom_ev).clamp(-8.0, 14.0);
        let be_off = append_tiff_srational_ev(base_bytes, new_ev, le)?;

        let mut ifd0_entries: Vec<(u16, [u8; 12])> = orig_ifd0_entries
            .into_iter()
            .filter(|(tag, _)| {
                !matches!(
                    *tag,
                    0xC612 | 0xC613 | 0xC618 | 0xC619 | 0xC61A | 0xC61B | 0xC61C | 0xC61D | 0xC62A
                )
            })
            .collect();
        ifd0_entries.push((0xC612, make_tiff_byte4_entry(0xC612, dng_ver, le)));
        ifd0_entries.push((0xC613, make_tiff_byte4_entry(0xC613, [1, 4, 0, 0], le)));
        ifd0_entries.push((0xC62A, make_tiff_ifd_entry(0xC62A, 10, 1, be_off, le)));
        if strip_consumed_gain_maps {
            strip_gain_maps_from_ifd_entries(base_bytes, &mut ifd0_entries, le);
        }
        write_rebuilt_tiff_ifd(base_bytes, ifd0_entries, orig_ifd0_next, 4, le)?;
        Some((1, new_ev))
    }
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
                // Round 110: Optical point-light / thin-LED-edge guard (matching decode.rs).
                // Real optical lights illuminate their immediate 1-px Bayer neighbors, whereas
                // isolated 1-photosite sensor defects sit alone in a dark field.
                let adj4_max = raw_ref[(y - 1) * w + x]
                    .max(raw_ref[(y + 1) * w + x])
                    .max(raw_ref[row + x - 1])
                    .max(raw_ref[row + x + 1]) as f32;
                let adj4_rel = (adj4_max - blk_avg).max(0.0);
                if v_rel >= dyn_range * 0.20
                    && (adj4_rel >= dyn_range * 0.35 || adj4_rel >= v_rel * 0.12)
                {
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
                let nb_max = nb[7];
                let nb_second_max = nb[6];
                let nb_med = 0.5 * (nb[3] + nb[4]);
                let max_rel = (nb_max - blk_avg).max(0.0);
                let second_rel = (nb_second_max - blk_avg).max(0.0);
                let med_rel = (nb_med - blk_avg).max(0.0);
                let robust_spread = (nb[6] - nb[1]).max(0.0);
                // Round 118: Optical-PSF continuity guard at ALL brightness levels (matching decode.rs).
                let mut adj4_arr = [
                    raw_ref[(y - 1) * w + x] as f32,
                    raw_ref[(y + 1) * w + x] as f32,
                    raw_ref[row + x - 1] as f32,
                    raw_ref[row + x + 1] as f32,
                ];
                adj4_arr.sort_by(|a, b| a.total_cmp(b));
                let adj4_second_rel = (adj4_arr[2] - blk_avg).max(0.0);
                if adj4_second_rel >= v_rel * 0.22
                    && adj4_second_rel > med_rel * 1.55 + additive_margin
                {
                    continue;
                }
                // Protect thin curved highlight edges & monochromatic LED cores connected to a bright same-CFA neighbor.
                if v_rel >= dyn_range * 0.50 && max_rel >= v_rel * 0.45 {
                    continue;
                }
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
) -> ([f32; 4], [f32; 4]) {
    let w = ref_f.width;
    let h = ref_f.height;
    let ref_black = ref_f.black;
    let ref_white = ref_f.white;
    let alt_black = alt_hdr.black;
    let alt_white = alt_hdr.white;
    let cell_w = w / 2;
    let cell_h = h / 2;
    if cell_w == 0 || cell_h == 0 {
        return ([nominal_gain; 4], [0.0; 4]);
    }
    let Ok(mut f) = File::open(alt_path) else {
        return ([nominal_gain; 4], [0.0; 4]);
    };
    let step = (((cell_w * cell_h) as f32 / 4096.0).sqrt().round() as usize).max(1);
    let mut mid_pairs: [Vec<(f32, f32)>; 4] = [
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
        Vec::with_capacity(1024),
    ];
    let mut dark_res: [Vec<f32>; 4] = [
        Vec::with_capacity(512),
        Vec::with_capacity(512),
        Vec::with_capacity(512),
        Vec::with_capacity(512),
    ];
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
            let good_mid = align.is_info_flags[tid] && align.confidences[tid] >= 0.50;
            let good_dark = nominal_gain > 1.15 && align.confidences[tid] >= 0.20;
            if good_mid || good_dark {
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
                    let mut v0_cell = [0.0_f32; 4];
                    let mut vn_cell = [0.0_f32; 4];
                    let mut cell_v0_max = f32::NEG_INFINITY;
                    let mut cell_v0_min = f32::INFINITY;
                    let mut cell_vn_max = f32::NEG_INFINITY;
                    let mut cell_vn_min = f32::INFINITY;
                    for sub in 0..4 {
                        let oy = sub / 2;
                        let ox = sub % 2;
                        let r_denom = (ref_white[sub] - ref_black[sub]).max(1.0);
                        let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
                        let v0 = (ref_f.sample_f32((y0 + oy) * w + (x0 + ox)) - ref_black[sub]) / r_denom;
                        let px_off = (oy * w + sx0 + ox) * 2;
                        let alt_u = u16::from_le_bytes([row_pair_bytes[px_off], row_pair_bytes[px_off + 1]]);
                        let vn = (alt_u as f32 - alt_black[sub]) / a_denom;
                        v0_cell[sub] = v0;
                        vn_cell[sub] = vn;
                        cell_v0_max = cell_v0_max.max(v0);
                        cell_v0_min = cell_v0_min.min(v0);
                        cell_vn_max = cell_vn_max.max(vn);
                        cell_vn_min = cell_vn_min.min(vn);
                    }
                    let cell_is_dark = good_dark
                        && cell_v0_min >= -0.015
                        && cell_v0_max <= 0.06
                        && cell_vn_min >= -0.02
                        && cell_vn_max <= 0.04;
                    for sub in 0..4 {
                        let v0 = v0_cell[sub];
                        let vn = vn_cell[sub];
                        if cell_is_dark {
                            dark_res[sub].push(vn - v0.max(0.0) / nominal_gain);
                        }
                        if good_mid && (0.10..=0.85).contains(&v0) {
                            total_midtone_cnt += 1;
                            if (-0.005..=0.85).contains(&vn) {
                                mid_pairs[sub].push((v0, vn));
                            }
                        }
                    }
                }
            }
            cx += step;
        }
        cy += step;
    }

    let alt_black_offset = finalize_alt_black_offset(&mut dark_res, alt_black, alt_white, nominal_gain);
    let mut samples: [Vec<f32>; 4] = [
        Vec::with_capacity(mid_pairs[0].len()),
        Vec::with_capacity(mid_pairs[1].len()),
        Vec::with_capacity(mid_pairs[2].len()),
        Vec::with_capacity(mid_pairs[3].len()),
    ];
    let mut high_snr_cnt = 0_usize;
    for sub in 0..4 {
        let a_denom = (alt_white[sub] - alt_black[sub]).max(1.0);
        let bl_off = alt_black_offset[sub];
        for &(v0, vn) in &mid_pairs[sub] {
            let vn_corr = vn - bl_off;
            if (0.008..=0.85).contains(&vn_corr) {
                let ratio = v0 / vn_corr;
                if ratio.is_finite() && ratio > 0.0 {
                    samples[sub].push(ratio);
                    if vn_corr >= (0.025_f32).max(16.0 / a_denom) {
                        high_snr_cnt += 1;
                    }
                }
            }
        }
    }

    (
        finalize_empirical_channel_gains(&mut samples, high_snr_cnt, total_midtone_cnt, nominal_gain),
        alt_black_offset,
    )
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
    // Round 110: Never run single-pixel hot-pixel suppression on -EV highlight frames (gain > 1.05).
    // Night point lights and 1-3px brake-light filaments are tiny bright peaks on a black -6 EV field;
    // erasing them before merge punches pitch-black holes into the recovered HDR cores.
    if meta.gain_to_ref <= 1.05 {
        let _ = suppress_u16_hot_pixels_band(&mut win.data, w, read_rows, hdr.black, hdr.white);
    }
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
    pub(crate) is_float16: bool,
    pub(crate) is_float32: bool,
    pub(crate) baseline_exposure: Option<f32>,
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
    let mut baseline_exposure: Option<f32> = None;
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
        is_float16: bool,
        is_float32: bool,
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
        let mut sample_format = 1_u64;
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
                0x0153 => {
                    if let Some(&v) = seek_tiff_u32_array(&mut f, file_len, &entry, typ, cnt, le).first() {
                        sample_format = v;
                    }
                }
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
                0xC62A if typ == 10 && cnt >= 1 && baseline_exposure.is_none() => {
                    let off = read_u32_e(&entry, 8, le) as u64;
                    if off + 8 <= file_len && f.seek(SeekFrom::Start(off)).is_ok() {
                        let mut rb = [0u8; 8];
                        if f.read_exact(&mut rb).is_ok() {
                            let num = read_u32_e(&rb, 0, le) as i32;
                            let den = read_u32_e(&rb, 4, le) as i32;
                            if den != 0 {
                                let ev = num as f32 / den as f32;
                                if ev.is_finite() {
                                    baseline_exposure = Some(ev);
                                }
                            }
                        }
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
            && (bps == 16 || (bps == 32 && sample_format == 3))
            && spp == 1
            && !has_lin_table
        {
            let valid_cfa_dim = cfa_dim.map(|(r, c)| r == 2 && c == 2).unwrap_or(true);
            if !valid_cfa_dim {
                continue;
            }
            let bytes_per_sample = if bps == 32 { 4_u64 } else { 2_u64 };
            let storage = if !strip_offsets.is_empty() && strip_offsets.len() == strip_byte_counts.len() {
                let expected_bytes = (width as u64) * (height as u64) * bytes_per_sample;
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
                let expected_tile_bytes = (tile_width as u64) * (tile_length as u64) * bytes_per_sample;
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
            let resolved_white = white_arr.or(ifd0_white).or_else(|| {
                if sample_format == 3 { Some([1.0; 4]) } else { None }
            });
            if let (Some(storage), Some(white)) = (storage, resolved_white) {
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
                    is_float16: sample_format == 3 && bps == 16,
                    is_float32: sample_format == 3 && bps == 32,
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
        is_float16: cfa.is_float16,
        is_float32: cfa.is_float32,
        baseline_exposure,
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

/// Reads all 32-bit IEEE float Bayer pixels from an uncompressed Striped or Tiled DNG directly into `Vec<f32>`.
pub(crate) fn read_uncompressed_dng_pixels_f32(path: &Path, meta: &FastUncompressedDngMeta) -> Option<Vec<f32>> {
    if !meta.is_float32 {
        return None;
    }
    let mut f = BufReader::with_capacity(256 * 1024, File::open(path).ok()?);
    let file_len = f.get_ref().metadata().ok()?.len() as usize;
    let w = meta.width;
    let h = meta.height;
    let total_px = w * h;
    let mut pixels = vec![0.0_f32; total_px];
    let le = meta.little_endian;

    match &meta.storage {
        FastDngStorage::Strips { offsets, byte_counts } => {
            let mut px_cursor = 0_usize;
            for (&off, &len) in offsets.iter().zip(byte_counts.iter()) {
                let len_u = len as usize;
                if (off as usize) + len_u > file_len || len_u % 4 != 0 {
                    return None;
                }
                let strip_px = (len_u / 4).min(total_px.saturating_sub(px_cursor));
                f.seek(SeekFrom::Start(off)).ok()?;
                #[cfg(target_endian = "little")]
                if le {
                    let dst_bytes = unsafe {
                        std::slice::from_raw_parts_mut(
                            pixels.as_mut_ptr().add(px_cursor) as *mut u8,
                            strip_px * 4,
                        )
                    };
                    f.read_exact(dst_bytes).ok()?;
                } else {
                    let mut tmp = vec![0u8; strip_px * 4];
                    f.read_exact(&mut tmp).ok()?;
                    for (i, quad) in tmp.chunks_exact(4).enumerate() {
                        pixels[px_cursor + i] = f32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]]);
                    }
                }
                #[cfg(not(target_endian = "little"))]
                {
                    let mut tmp = vec![0u8; strip_px * 4];
                    f.read_exact(&mut tmp).ok()?;
                    for (i, quad) in tmp.chunks_exact(4).enumerate() {
                        pixels[px_cursor + i] = if le {
                            f32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]])
                        } else {
                            f32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]])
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
            let mut tile_f32 = vec![0.0_f32; tile_px];
            let mut tile_bytes_tmp = Vec::new();
            for (t_idx, (&off, &len)) in offsets.iter().zip(byte_counts.iter()).enumerate() {
                let need_bytes = tile_px * 4;
                if (len as usize) < need_bytes || (off as usize) + need_bytes > file_len {
                    return None;
                }
                f.seek(SeekFrom::Start(off)).ok()?;
                #[cfg(target_endian = "little")]
                if le {
                    let dst_bytes = unsafe {
                        std::slice::from_raw_parts_mut(tile_f32.as_mut_ptr() as *mut u8, need_bytes)
                    };
                    f.read_exact(dst_bytes).ok()?;
                } else {
                    tile_bytes_tmp.resize(need_bytes, 0);
                    f.read_exact(&mut tile_bytes_tmp).ok()?;
                    for (i, quad) in tile_bytes_tmp.chunks_exact(4).enumerate() {
                        tile_f32[i] = f32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]]);
                    }
                }
                #[cfg(not(target_endian = "little"))]
                {
                    tile_bytes_tmp.resize(need_bytes, 0);
                    f.read_exact(&mut tile_bytes_tmp).ok()?;
                    for (i, quad) in tile_bytes_tmp.chunks_exact(4).enumerate() {
                        tile_f32[i] = if le {
                            f32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]])
                        } else {
                            f32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]])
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
                    pixels[dst_off..dst_off + copy_w].copy_from_slice(&tile_f32[src_off..src_off + copy_w]);
                }
            }
        }
    }

    Some(pixels)
}

/// Fast streaming reader for uncompressed 16-bit/32-bit float single-channel CFA DNGs (Striped or Tiled),
/// avoiding `rawler::decode_file` full-file double-allocation while preserving exact metadata.
pub(crate) fn try_decode_uncompressed_dng_fast(path: &Path, explicit_ev: Option<f32>) -> Option<CompactRawFrame> {
    let meta = probe_uncompressed_dng_meta(path)?;
    let hdr_fmt = read_pm_hdr_format(path);
    if meta.is_float32 {
        let mut f32_px = read_uncompressed_dng_pixels_f32(path, &meta)?;
        let gain = match hdr_fmt {
            Some((stops, PmHdrFormat::Float32Norm)) if stops > 1e-4 => 2.0_f32.powf(stops),
            _ => meta
                .baseline_exposure
                .filter(|&ev| ev > 1e-4)
                .map(|ev| 2.0_f32.powf(ev))
                .unwrap_or(1.0),
        };
        if (gain - 1.0).abs() > 1e-4 {
            f32_px.par_iter_mut().for_each(|v| *v *= gain);
        }
        return Some(CompactRawFrame {
            width: meta.width,
            height: meta.height,
            data: CompactRawData::F32(f32_px),
            black: [0.0; 4],
            white: [1.0; 4],
            exposure_product: explicit_ev.or(meta.exposure_product).unwrap_or(1.0),
        });
    }
    let pixels = read_uncompressed_dng_pixels(path, &meta)?;
    let is_f16 = meta.is_float16 || matches!(hdr_fmt, Some((_, PmHdrFormat::Float16Raw)));
    if is_f16 {
        let f32_px: Vec<f32> = pixels.par_iter().map(|&b| f16_bits_to_f32(b)).collect();
        return Some(CompactRawFrame {
            width: meta.width,
            height: meta.height,
            data: CompactRawData::F32(f32_px),
            black: [0.0; 4],
            white: [1.0; 4],
            exposure_product: explicit_ev.or(meta.exposure_product).unwrap_or(1.0),
        });
    }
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
#[inline]
fn is_valid_tiff_dng_header(bytes: &[u8]) -> bool {
    bytes.len() >= 8
        && ((bytes[0] == b'I' && bytes[1] == b'I' && bytes[2] == 0x2A && bytes[3] == 0x00)
            || (bytes[0] == b'M' && bytes[1] == b'M' && bytes[2] == 0x00 && bytes[3] == 0x2A))
}

fn write_bytes_atomic(out_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
    let fname = out_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("merged.dng");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!("{fname}.pmtmp.{}.{nanos}", std::process::id()));
    let write_and_sync = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp_path)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        });
    if let Err(e) = write_and_sync {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, out_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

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
    merge_raw_dng_burst_with_meta(frame_paths, exposure_products, None, out_dng_path, max_extend_stops)
}

pub fn merge_raw_dng_burst_with_meta(
    frame_paths: &[&Path],
    exposure_products: Option<&[f32]>,
    extra_meta: Option<&HdrBurstExtraMeta>,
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
            post_merge_snr_db: 99.0,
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
            highlight_black_hole_px: 0,
            highlight_zipper_score: 0.0,
            highlight_magenta_cells: 0,
            hot_pixel_suppressed_total: 0,
            alt_black_offset_max_dn: 0.0,
            width: 0,
            height: 0,
            tile_size: 0,
            use_smooth: false,
            stream_mode: false,
            lucky_ref_ms: 0,
            gain_map_applied: false,
            gain_map_max: 1.0,
            gain_map_cap: 1.0,
            gain_map_ms: 0,
            hl_roi_count: 0,
            hl_roi_ms: 0,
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
    // Round 190: Never apply GainMap per-frame before merge (prevents Frame-0 `.dng` vs `.pmraw`
    // sidecar corner mismatch, Lucky Ref GainMap loss, and u16 highlight clipping). Keep `base_dng_meta`
    // intact and apply GainMap ONCE post-merge on the linear Float32 HDR buffer.
    let (ref_hp_fixed, _, base_dng_meta) =
        preprocess_compact_frame_camera_api(&mut ref_frame, base_path, 0, extra_meta, true, false);
    let mut ref_dng_meta = base_dng_meta.clone();
    let mut hot_pixel_suppressed_total = ref_hp_fixed;
    let mut decode_ms = t_decode.elapsed().as_millis() as u64;

    let w = ref_frame.width;
    let h = ref_frame.height;
    let base_black = ref_frame.black;
    let base_white_0 = ref_frame.white[0];
    let max_stops = max_extend_stops.clamp(1.0, 12.0);
    let max_headroom = 2.0_f32.powf(max_stops);

    let stream_pmraw_from_disk = w * h > 18_000_000;
    let ev0 = ref_frame.exposure_product.max(1e-9);
    let (hw, hh, mut ref_l0, mut ref_s0) = build_bayer_half_luma(&ref_frame, 1.0);

    // Round 108 + Round 114: Lucky Reference Frame selection among Base0Ev candidates (<= 18MP
    // cached in RAM together with already-computed half-res (l0, s0) to avoid redundant 12MP->3MP
    // passes in the alignment loop; keeping base_path = frame_paths[0] as the DNG EXIF template).
    let mut preloaded_aux: Vec<Option<(CompactRawFrame, Option<(Vec<f32>, Vec<u8>)>)>> =
        (0..input_frames).map(|_| None).collect();
    let mut chosen_ref_idx = 0_usize;
    let t_lucky = Instant::now();
    if !stream_pmraw_from_disk && input_frames >= 2 {
        let mut base_cands: Vec<usize> = Vec::new();
        for (idx, &p) in frame_paths.iter().enumerate().skip(1) {
            let cand_ev = exposure_products
                .and_then(|arr| arr.get(idx).copied())
                .filter(|&v| v.is_finite() && v > 1e-9)
                .or_else(|| read_pmraw_header(p).map(|h| h.exposure_product));
            if let Some(ev) = cand_ev {
                let g = ev0 / ev.max(1e-9);
                if (0.85..=1.18).contains(&g) {
                    base_cands.push(idx);
                    if base_cands.len() >= 4 {
                        break;
                    }
                }
            }
        }
        if !base_cands.is_empty() {
            let score0 = compute_half_luma_sharpness(&ref_l0, &ref_s0, hw, hh);
            let mut best_score = score0 * 1.15;
            for &cidx in &base_cands {
                let p = frame_paths[cidx];
                let decoded_opt = if let Some(mut hdr) = read_pmraw_header(p) {
                    if let Some(exp_v) = exposure_products
                        .and_then(|arr| arr.get(cidx).copied())
                        .filter(|&v| v.is_finite() && v > 1e-9)
                    {
                        hdr.exposure_product = exp_v;
                    }
                    if hdr.width == w && hdr.height == h {
                        read_pmraw_into_compact(p, &hdr).ok().map(|mut f| {
                            hot_pixel_suppressed_total +=
                                preprocess_pmraw_frame_camera_api(&mut f, cidx, &base_dng_meta, extra_meta, true);
                            f
                        })
                    } else {
                        None
                    }
                } else {
                    decode_dng_compact(p, cidx).ok().filter(|f| f.width == w && f.height == h).map(|mut f| {
                        let (hp, _, _) = preprocess_compact_frame_camera_api(&mut f, p, cidx, extra_meta, true, false);
                        hot_pixel_suppressed_total += hp;
                        f
                    })
                };
                if let Some(cand_f) = decoded_opt {
                    let (_, _, cl0, cs0) = build_bayer_half_luma(&cand_f, 1.0);
                    let sc = compute_half_luma_sharpness(&cl0, &cs0, hw, hh);
                    if sc > best_score {
                        best_score = sc;
                        let old_ref = std::mem::replace(&mut ref_frame, cand_f);
                        let old_l0 = std::mem::replace(&mut ref_l0, cl0);
                        let old_s0 = std::mem::replace(&mut ref_s0, cs0);
                        preloaded_aux[chosen_ref_idx] = Some((old_ref, Some((old_l0, old_s0))));
                        chosen_ref_idx = cidx;
                    } else {
                        preloaded_aux[cidx] = Some((cand_f, Some((cl0, cs0))));
                    }
                }
            }
        }
    }

    let lucky_ref_ms = t_lucky.elapsed().as_millis() as u64;
    // Round 189 + Round 190: Prefer hardware NoiseProfile (S_c, O_c) for physical noise estimation
    // (NEVER denoising), while preserving Frame 0's `base_dng_meta` when Lucky Ref picks a `.pmraw`.
    if chosen_ref_idx != 0 {
        let cand_meta = crate::dng_opcodes::parse_dng_camera_metadata_from_path(frame_paths[chosen_ref_idx]);
        if !cand_meta.noise_profile.is_empty() {
            ref_dng_meta.noise_profile = cand_meta.noise_profile;
        }
        if let Some(np) = extra_meta.and_then(|em| em.noise_profile_pairs(chosen_ref_idx)) {
            ref_dng_meta.noise_profile = np;
        }
    }
    let (sigma_read_sq, shot_slope) = if let Some((mean_s, mean_o)) = ref_dng_meta.mean_noise_profile() {
        (mean_o.clamp(1e-8, 0.05), mean_s.clamp(1e-7, 0.1))
    } else {
        estimate_bayer_noise_model(&ref_frame)
    };
    let ref_noise_std = sigma_read_sq.sqrt();
    let ref_ev = ref_frame.exposure_product.max(1e-9);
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
    let mut alt_black_offset_max_dn = 0.0_f32;
    let mut dropped = 0_usize;
    let mut highlight_dropped = 0_usize;
    let mut shadow_dropped = 0_usize;
    let mut base_partial_frames = 0_usize;
    let mut effective_headroom = 1.0_f32;
    let mut true_clip_ceil = 1.0_f32;
    let mut frame_aligned_ratios: Vec<f32> = Vec::with_capacity(input_frames.saturating_sub(1));
    let mut empirical_gain_ratios: Vec<f32> = Vec::with_capacity(input_frames.saturating_sub(1));
    let mut align_ms_acc = 0_u64;

    // Resolution-adaptive memory strategy:
    // - <= 18 MP (e.g. 12 MP main sensor, 24 MB/frame): load `.pmraw` directly into RAM in one
    //   sequential read (eliminates repeated disk I/O, random seeks, and slab halo overhead; dropped
    //   frames are freed immediately, keeping peak RAM < 240 MB).
    // - > 18 MP (e.g. 50 MP, 100 MB/frame): stream from disk via large 1024-row macro-slabs with
    //   persistent File handles and reused slab buffers.
    // Round 168: Process non-ref frames in ascending exposure-gain order when exposure_products
    // are known so shallower -EV brackets (-4 EV) align first and bridge deeper -EV (-8/-12+ EV).
    let mut stream_order: Vec<(usize, f32)> = frame_paths
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != chosen_ref_idx)
        .map(|(i, _)| {
            let est_g = exposure_products
                .and_then(|arr| arr.get(i).copied())
                .filter(|&v| v.is_finite() && v > 1e-9)
                .map(|ev| (ref_ev / ev).clamp(1.0 / max_headroom, max_headroom))
                .unwrap_or(1.0);
            (i, est_g)
        })
        .collect();
    if exposure_products.is_some() {
        stream_order.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    }
    let mut minus_ev_bridge: Option<(f32, f32, RefAlignPyramid)> = None;
    let stream_is_dropped = |role: FrameRole, a: &TileAlignment| -> bool {
        match role {
            FrameRole::HighlightMinusEv => {
                (a.aligned_ratio < 0.20 && a.highlight_zone_ratio < 0.28)
                    || a.good_info_tiles == 0
                    || a.highlight_silhouette_overlap < 0.35
            }
            FrameRole::ShadowPlusEv => {
                (a.shadow_info_tiles >= 4 && a.shadow_zone_ratio < 0.25)
                    || (a.shadow_info_tiles < 4 && a.aligned_ratio < 0.25)
                    || a.good_info_tiles == 0
            }
            FrameRole::Base0Ev => a.aligned_ratio < 0.15 || a.good_info_tiles < 3,
        }
    };

    for (ord_pos, &(idx, _)) in stream_order.iter().enumerate() {
        let p = frame_paths[idx];
        let has_deeper_after = |cur_g: f32| -> bool {
            if cur_g * 3.0 > max_headroom || ord_pos + 1 >= stream_order.len() {
                return false;
            }
            if exposure_products.is_some() {
                stream_order[ord_pos + 1..].iter().any(|&(_, ng)| ng >= cur_g * 3.0)
            } else {
                true
            }
        };
        if let Some((frame, cached_half)) = preloaded_aux[idx].take() {
            let f_ev = frame.exposure_product.max(1e-9);
            let gain_to_ref = (ref_ev / f_ev).clamp(1.0 / max_headroom, max_headroom);
            let role = FrameRole::from_gain_to_ref(gain_to_ref);
            let t_a = Instant::now();
            let mut align_opt: Option<TileAlignment> = None;
            if role == FrameRole::HighlightMinusEv {
                if let Some((b_gain, b_noise_sq, ref b_pyr)) = minus_ev_bridge {
                    if gain_to_ref >= b_gain * 3.0 {
                        let rel_gain = (gain_to_ref / b_gain).clamp(1.0, max_headroom);
                        let (_, _, alt_l0_rel, alt_s0_rel) = build_bayer_half_luma(&frame, rel_gain);
                        let bridged = align_half_luma_pyramid(
                            b_pyr,
                            &alt_l0_rel,
                            &alt_s0_rel,
                            rel_gain,
                            b_noise_sq,
                            shot_slope,
                        );
                        if !stream_is_dropped(role, &bridged) {
                            align_opt = Some(bridged);
                        }
                    }
                }
            }
            let ois_prior = extra_meta.and_then(|em| em.ois_shift_px(idx));
            let align = match align_opt {
                Some(a) => a,
                None => {
                    let (alt_l0, alt_s0) = match cached_half {
                        Some((l0, s0)) if (gain_to_ref - 1.0).abs() < 0.02 => (l0, s0),
                        _ => {
                            let (_, _, l0, s0) = build_bayer_half_luma(&frame, gain_to_ref);
                            (l0, s0)
                        }
                    };
                    align_half_luma_pyramid_with_prior(
                        &ref_pyr,
                        &alt_l0,
                        &alt_s0,
                        gain_to_ref,
                        sigma_read_sq,
                        shot_slope,
                        ois_prior,
                    )
                }
            };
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
            let (empirical_gains, alt_black_offset) =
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
                let min_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::min);
                effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
                true_clip_ceil = true_clip_ceil.max(min_emp.min(max_headroom));
                for c in 0..4 {
                    alt_black_offset_max_dn = alt_black_offset_max_dn
                        .max(alt_black_offset[c].abs() * (frame.white[c] - frame.black[c]).max(1.0));
                }
            }
            let alt_noise_std = resolve_alt_noise_std(extra_meta, idx, effective_gain_to_ref, || {
                estimate_bayer_noise_model(&frame).0.sqrt()
            });
            let mut fusion_confs = fusion_confs;
            apply_rolling_shutter_confidence_gate(&mut fusion_confs, extra_meta, idx);
            if role == FrameRole::HighlightMinusEv && gain_to_ref >= 2.0 && has_deeper_after(gain_to_ref) {
                let (_, _, nat_l0, nat_s0) = build_bayer_half_luma(&frame, 1.0);
                let (w_l0, w_s0) = warp_half_luma_to_ref(&nat_l0, &nat_s0, hw, hh, &align);
                let b_pyr = RefAlignPyramid::build(w_l0, w_s0, hw, hh);
                minus_ev_bridge = Some((gain_to_ref, (alt_noise_std * alt_noise_std).max(1e-7), b_pyr));
            }
            align_ms_acc += t_a.elapsed().as_millis() as u64;
            active_frames.push(ActiveDiskOrMem::Mem {
                frame,
                meta: ActiveFrameMeta {
                    gain_to_ref: effective_gain_to_ref,
                    empirical_gains,
                    align,
                    fusion_confs,
                    alt_noise_std,
                    alt_black_offset,
                },
            });
            continue;
        }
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
                hot_pixel_suppressed_total += preprocess_pmraw_frame_camera_api(
                    &mut frame,
                    idx,
                    &base_dng_meta,
                    extra_meta,
                    gain_to_ref <= 1.05,
                );
                decode_ms += t_d.elapsed().as_millis() as u64;

                let t_a = Instant::now();
                let mut align_opt: Option<TileAlignment> = None;
                if role == FrameRole::HighlightMinusEv {
                    if let Some((b_gain, b_noise_sq, ref b_pyr)) = minus_ev_bridge {
                        if gain_to_ref >= b_gain * 3.0 {
                            let rel_gain = (gain_to_ref / b_gain).clamp(1.0, max_headroom);
                            let (_, _, alt_l0_rel, alt_s0_rel) = build_bayer_half_luma(&frame, rel_gain);
                            let bridged = align_half_luma_pyramid(
                                b_pyr,
                                &alt_l0_rel,
                                &alt_s0_rel,
                                rel_gain,
                                b_noise_sq,
                                shot_slope,
                            );
                            if !stream_is_dropped(role, &bridged) {
                                align_opt = Some(bridged);
                            }
                        }
                    }
                }
                let ois_prior = extra_meta.and_then(|em| em.ois_shift_px(idx));
                let align = match align_opt {
                    Some(a) => a,
                    None => {
                        let (_, _, alt_l0, alt_s0) = build_bayer_half_luma(&frame, gain_to_ref);
                        align_half_luma_pyramid_with_prior(
                            &ref_pyr,
                            &alt_l0,
                            &alt_s0,
                            gain_to_ref,
                            sigma_read_sq,
                            shot_slope,
                            ois_prior,
                        )
                    }
                };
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
                let mut fusion_confs = prepare_tile_fusion_confs(&align, role);
                apply_rolling_shutter_confidence_gate(&mut fusion_confs, extra_meta, idx);
                let (empirical_gains, alt_black_offset) =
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
                    let min_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::min);
                    effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
                    true_clip_ceil = true_clip_ceil.max(min_emp.min(max_headroom));
                    for c in 0..4 {
                        alt_black_offset_max_dn = alt_black_offset_max_dn
                            .max(alt_black_offset[c].abs() * (frame.white[c] - frame.black[c]).max(1.0));
                    }
                }
                let alt_noise_std = resolve_alt_noise_std(extra_meta, idx, effective_gain_to_ref, || {
                    estimate_bayer_noise_model(&frame).0.sqrt()
                });
                if role == FrameRole::HighlightMinusEv && gain_to_ref >= 2.0 && has_deeper_after(gain_to_ref) {
                    let (_, _, nat_l0, nat_s0) = build_bayer_half_luma(&frame, 1.0);
                    let (w_l0, w_s0) = warp_half_luma_to_ref(&nat_l0, &nat_s0, hw, hh, &align);
                    let b_pyr = RefAlignPyramid::build(w_l0, w_s0, hw, hh);
                    minus_ev_bridge = Some((gain_to_ref, (alt_noise_std * alt_noise_std).max(1e-7), b_pyr));
                }
                align_ms_acc += t_a.elapsed().as_millis() as u64;
                active_frames.push(ActiveDiskOrMem::Mem {
                    frame,
                    meta: ActiveFrameMeta {
                        gain_to_ref: effective_gain_to_ref,
                        empirical_gains,
                        align,
                        fusion_confs,
                        alt_noise_std,
                        alt_black_offset,
                    },
                });
                continue;
            }

            let t_a = Instant::now();
            let mut align_opt: Option<TileAlignment> = None;
            if role == FrameRole::HighlightMinusEv {
                if let Some((b_gain, b_noise_sq, ref b_pyr)) = minus_ev_bridge {
                    if gain_to_ref >= b_gain * 3.0 {
                        let rel_gain = (gain_to_ref / b_gain).clamp(1.0, max_headroom);
                        if let Ok((_, _, alt_l0_rel, alt_s0_rel)) = build_pmraw_half_luma_streaming(p, &hdr, rel_gain) {
                            let bridged = align_half_luma_pyramid(
                                b_pyr,
                                &alt_l0_rel,
                                &alt_s0_rel,
                                rel_gain,
                                b_noise_sq,
                                shot_slope,
                            );
                            if !stream_is_dropped(role, &bridged) {
                                align_opt = Some(bridged);
                            }
                        }
                    }
                }
            }
            let align = match align_opt {
                Some(a) => a,
                None => {
                    let Ok((_, _, alt_l0, alt_s0)) = build_pmraw_half_luma_streaming(p, &hdr, gain_to_ref) else {
                        dropped += 1;
                        frame_aligned_ratios.push(0.0);
                        empirical_gain_ratios.push(1.0);
                        continue;
                    };
                    let ois_prior = extra_meta.and_then(|em| em.ois_shift_px(idx));
                    align_half_luma_pyramid_with_prior(
                        &ref_pyr,
                        &alt_l0,
                        &alt_s0,
                        gain_to_ref,
                        sigma_read_sq,
                        shot_slope,
                        ois_prior,
                    )
                }
            };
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
            let mut fusion_confs = prepare_tile_fusion_confs(&align, role);
            apply_rolling_shutter_confidence_gate(&mut fusion_confs, extra_meta, idx);
            let (empirical_gains, alt_black_offset) = calibrate_empirical_channel_gains_pmraw(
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
                let min_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::min);
                effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
                true_clip_ceil = true_clip_ceil.max(min_emp.min(max_headroom));
                for c in 0..4 {
                    alt_black_offset_max_dn = alt_black_offset_max_dn
                        .max(alt_black_offset[c].abs() * (hdr.white[c] - hdr.black[c]).max(1.0));
                }
            }
            let alt_noise_std = resolve_alt_noise_std(extra_meta, idx, effective_gain_to_ref, || {
                let min_span = (hdr.white[0] - hdr.black[0])
                    .min(hdr.white[1] - hdr.black[1])
                    .min(hdr.white[2] - hdr.black[2])
                    .min(hdr.white[3] - hdr.black[3])
                    .max(1.0);
                (ref_noise_std * 0.85).max(1.5 / min_span)
            });
            if role == FrameRole::HighlightMinusEv && gain_to_ref >= 2.0 && has_deeper_after(gain_to_ref) {
                if let Ok((_, _, nat_l0, nat_s0)) = build_pmraw_half_luma_streaming(p, &hdr, 1.0) {
                    let (w_l0, w_s0) = warp_half_luma_to_ref(&nat_l0, &nat_s0, hw, hh, &align);
                    let b_pyr = RefAlignPyramid::build(w_l0, w_s0, hw, hh);
                    minus_ev_bridge = Some((gain_to_ref, (alt_noise_std * alt_noise_std).max(1e-7), b_pyr));
                }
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
                    alt_noise_std,
                    alt_black_offset,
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
        let f_ev = frame.exposure_product.max(1e-9);
        let gain_to_ref = (ref_ev / f_ev).clamp(1.0 / max_headroom, max_headroom);
        let (hp_n, _, _) = preprocess_compact_frame_camera_api(
            &mut frame,
            p,
            idx,
            extra_meta,
            gain_to_ref <= 1.05,
            false,
        );
        hot_pixel_suppressed_total += hp_n;

        let t_a = Instant::now();
        let role = FrameRole::from_gain_to_ref(gain_to_ref);
        let mut align_opt: Option<TileAlignment> = None;
        if role == FrameRole::HighlightMinusEv {
            if let Some((b_gain, b_noise_sq, ref b_pyr)) = minus_ev_bridge {
                if gain_to_ref >= b_gain * 3.0 {
                    let rel_gain = (gain_to_ref / b_gain).clamp(1.0, max_headroom);
                    let (_, _, alt_l0_rel, alt_s0_rel) = build_bayer_half_luma(&frame, rel_gain);
                    let bridged = align_half_luma_pyramid(
                        b_pyr,
                        &alt_l0_rel,
                        &alt_s0_rel,
                        rel_gain,
                        b_noise_sq,
                        shot_slope,
                    );
                    if !stream_is_dropped(role, &bridged) {
                        align_opt = Some(bridged);
                    }
                }
            }
        }
        let ois_prior = extra_meta.and_then(|em| em.ois_shift_px(idx));
        let align = match align_opt {
            Some(a) => a,
            None => {
                let (_, _, alt_l0, alt_s0) = build_bayer_half_luma(&frame, gain_to_ref);
                align_half_luma_pyramid_with_prior(
                    &ref_pyr,
                    &alt_l0,
                    &alt_s0,
                    gain_to_ref,
                    sigma_read_sq,
                    shot_slope,
                    ois_prior,
                )
            }
        };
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
        let mut fusion_confs = prepare_tile_fusion_confs(&align, role);
        apply_rolling_shutter_confidence_gate(&mut fusion_confs, extra_meta, idx);
        let (empirical_gains, alt_black_offset) =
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
            let min_emp = empirical_gains.iter().copied().fold(effective_gain_to_ref, f32::min);
            effective_headroom = effective_headroom.max(max_emp.min(max_headroom));
            true_clip_ceil = true_clip_ceil.max(min_emp.min(max_headroom));
            for c in 0..4 {
                alt_black_offset_max_dn = alt_black_offset_max_dn
                    .max(alt_black_offset[c].abs() * (frame.white[c] - frame.black[c]).max(1.0));
            }
        }
        let alt_noise_std = resolve_alt_noise_std(extra_meta, idx, effective_gain_to_ref, || {
            estimate_bayer_noise_model(&frame).0.sqrt()
        });
        if role == FrameRole::HighlightMinusEv && gain_to_ref >= 2.0 && has_deeper_after(gain_to_ref) {
            let (_, _, nat_l0, nat_s0) = build_bayer_half_luma(&frame, 1.0);
            let (w_l0, w_s0) = warp_half_luma_to_ref(&nat_l0, &nat_s0, hw, hh, &align);
            let b_pyr = RefAlignPyramid::build(w_l0, w_s0, hw, hh);
            minus_ev_bridge = Some((gain_to_ref, (alt_noise_std * alt_noise_std).max(1e-7), b_pyr));
        }
        align_ms_acc += t_a.elapsed().as_millis() as u64;
        active_frames.push(ActiveDiskOrMem::Mem {
            frame,
            meta: ActiveFrameMeta {
                gain_to_ref: effective_gain_to_ref,
                empirical_gains,
                align,
                fusion_confs,
                alt_noise_std,
                alt_black_offset,
            },
        });
    }

    drop(minus_ev_bridge);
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
            post_merge_snr_db: 99.0,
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
            highlight_black_hole_px: 0,
            highlight_zipper_score: 0.0,
            highlight_magenta_cells: 0,
            hot_pixel_suppressed_total,
            alt_black_offset_max_dn: 0.0,
            width: w,
            height: h,
            tile_size: 0,
            use_smooth: ref_noise_std >= 0.010,
            stream_mode: stream_pmraw_from_disk,
            lucky_ref_ms,
            gain_map_applied: false,
            gain_map_max: 1.0,
            gain_map_cap: 1.0,
            gain_map_ms: 0,
            hl_roi_count: 0,
            hl_roi_ms: 0,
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

    let diag_tile_size = active_frames
        .first()
        .map(|af| match af {
            ActiveDiskOrMem::Mem { meta, .. } | ActiveDiskOrMem::PmRaw { meta, .. } => meta.align.tile_size,
        })
        .unwrap_or(0);
    let diag_use_smooth = ref_noise_std >= 0.010;
    let mut hl_roi_count = 0_usize;
    let mut hl_roi_ms = 0_u64;

    let mut merged = vec![0.0_f32; w * h];
    let has_disk_pmraw = active_frames
        .iter()
        .any(|f| matches!(f, ActiveDiskOrMem::PmRaw { .. }));

    if !has_disk_pmraw {
        let active_views: Vec<ActiveSlabView<'_>> = active_frames
            .iter()
            .filter_map(|af| match af {
                ActiveDiskOrMem::Mem { frame, meta } => Some(ActiveSlabView {
                    view: frame.as_fast_window().with_norm_black_offset(meta.alt_black_offset),
                    meta,
                }),
                ActiveDiskOrMem::PmRaw { .. } => None,
            })
            .collect();
        let (rc, rms) = run_streaming_wola_slab(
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
            true_clip_ceil,
            &win1d,
        );
        hl_roi_count += rc;
        hl_roi_ms += rms;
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
                            view: frame.as_fast_window().with_norm_black_offset(meta.alt_black_offset),
                            meta,
                        });
                    }
                    ActiveDiskOrMem::PmRaw { meta, .. } => {
                        if let Some((_, ref win)) = disk_slots[af_idx] {
                            if win.band_h > 0 {
                                active_views.push(ActiveSlabView {
                                    view: win.as_fast_window().with_norm_black_offset(meta.alt_black_offset),
                                    meta,
                                });
                            }
                        }
                    }
                }
            }
            let out_slice = &mut merged[slab_y0 * w..slab_y1 * w];
            let (rc, rms) = run_streaming_wola_slab(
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
                true_clip_ceil,
                &win1d,
            );
            hl_roi_count += rc;
            hl_roi_ms += rms;
            slab_y0 = slab_y1;
        }
    }

    // Free all raw burst frame buffers BEFORE post-cleanup/DNG patching to cap peak RAM!
    drop(active_frames);
    drop(ref_frame);

    let mut merged = finalize_merged_bayer_result(
        merged,
        w,
        h,
        merged_frames_cnt,
        dropped,
        highlight_dropped,
        shadow_dropped,
        base_partial_frames,
        effective_headroom,
        true_clip_ceil,
        ref_noise_std,
        ref_ev,
        frame_aligned_ratios,
        empirical_gain_ratios,
        alt_black_offset_max_dn,
    );
    let fusion_ms = t_fusion.elapsed().as_millis() as u64;

    // Round 190: Apply DNG GainMap ONCE post-merge on linear Float32 HDR pixels so all burst frames
    // (Frame 0 `.dng` + `.pmraw` sidecars, regardless of Lucky Ref) receive identical vignetting
    // compensation with full HDR headroom and zero u16 clipping.
    let mut gain_map_applied = false;
    let mut gain_map_max = 1.0_f32;
    let mut gain_map_cap = 1.0_f32;
    let mut gain_map_ms = 0_u64;
    if merged.merged_frames > 1 && base_dng_meta.has_active_gain_maps() {
        let t_gm = Instant::now();
        let mut gm_meta = base_dng_meta.clone();
        if !ref_dng_meta.noise_profile.is_empty() {
            gm_meta.noise_profile = ref_dng_meta.noise_profile.clone();
        }
        let (applied, g_raw_max, g_cap) = crate::dng_opcodes::apply_bayer_gain_maps_linear_hdr(
            &mut merged.linear_bayer,
            w,
            h,
            &gm_meta,
            true_clip_ceil,
        );
        gain_map_applied = applied;
        gain_map_max = g_raw_max;
        gain_map_cap = g_cap;
        gain_map_ms = t_gm.elapsed().as_millis() as u64;
    }

    // Round 113: If all secondary frames were dropped (merged_frames <= 1), never rewrite or
    // overwrite the intact single-frame base DNG.
    if merged.merged_frames <= 1 {
        if base_path != out_dng_path {
            if let Ok(raw_base) = fs::read(base_path) {
                let _ = write_bytes_atomic(out_dng_path, &raw_base);
            }
        }
        return HdrMergeReport {
            ok: false,
            input_frames,
            merged_frames: 1,
            dropped_frames: merged.dropped_frames,
            headroom_stops: 0.0,
            frame_aligned_ratios: merged.frame_aligned_ratios,
            ref_noise_std: merged.ref_noise_std,
            merged_noise_std: merged.merged_noise_std,
            post_merge_snr_db: merged.post_merge_snr_db,
            empirical_gain_ratios: merged.empirical_gain_ratios,
            dng_white_level: 0,
            dng_baseline_exposure: 0.0,
            highlight_dropped: merged.highlight_dropped,
            shadow_dropped: merged.shadow_dropped,
            base_partial_frames: merged.base_partial_frames,
            elapsed_ms: t_total.elapsed().as_millis() as u64,
            decode_ms,
            align_ms: align_ms_acc,
            fusion_ms,
            encode_ms: 0,
            highlight_black_hole_px: merged.highlight_black_hole_px,
            highlight_zipper_score: merged.highlight_zipper_score,
            highlight_magenta_cells: merged.highlight_magenta_cells,
            hot_pixel_suppressed_total: hot_pixel_suppressed_total + merged.hot_pixel_suppressed_final,
            alt_black_offset_max_dn: merged.alt_black_offset_max_dn,
            width: w,
            height: h,
            tile_size: diag_tile_size,
            use_smooth: diag_use_smooth,
            stream_mode: stream_pmraw_from_disk,
            lucky_ref_ms,
            gain_map_applied,
            gain_map_max,
            gain_map_cap,
            gain_map_ms,
            hl_roi_count,
            hl_roi_ms,
            error: Some("all secondary frames dropped; preserved intact single-frame base DNG".to_string()),
        };
    }

    let t_encode = Instant::now();
    let mut base_bytes = match fs::read(base_path) {
        Ok(b) => b,
        Err(e) => return HdrMergeReport::failure(input_frames, format!("failed reading base DNG: {e}")),
    };

    let dng_headroom_stops = merged.headroom_stops.min(max_extend_stops.clamp(1.0, 12.0));
    let _ = (base_black, base_white_0);

    // Round 117: Standard Adobe DNG 1.4 32-bit IEEE Floating-Point normalized HDR export:
    // - Pixels stored in `[neg_floor, 1.0]` where `1.0 == 2^dng_headroom_stops` (`true_clip_ceil`,
    //   exact continuous headroom without integer rounding).
    // - RAW IFD: SampleFormat=3, BitsPerSample=32, Compression=1, BlackLevel=0, WhiteLevel=1.
    // - IFD0: DNGVersion>=1.4.0.0, DNGBackwardVersion=1.4.0.0, BaselineExposure=orig_ev + headroom.
    // - Reclaims dead 16-bit strip before writing f32 strip; appends 16-byte PMHDRv3 footer for
    //   exact headroom recovery independent of orig_ev.
    let (patched_white_level, patched_baseline_ev) = match write_float32_hdr_dng_with_opts(
        &mut base_bytes,
        w,
        h,
        &merged.linear_bayer,
        dng_headroom_stops,
        gain_map_applied,
    ) {
        Some(res) => res,
        None => {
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
                post_merge_snr_db: 99.0,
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
                highlight_black_hole_px: merged.highlight_black_hole_px,
                highlight_zipper_score: merged.highlight_zipper_score,
                highlight_magenta_cells: merged.highlight_magenta_cells,
                hot_pixel_suppressed_total: hot_pixel_suppressed_total + merged.hot_pixel_suppressed_final,
                alt_black_offset_max_dn: merged.alt_black_offset_max_dn,
                width: w,
                height: h,
                tile_size: diag_tile_size,
                use_smooth: diag_use_smooth,
                stream_mode: stream_pmraw_from_disk,
                lucky_ref_ms,
                gain_map_applied,
                gain_map_max,
                gain_map_cap,
                gain_map_ms,
                hl_roi_count,
                hl_roi_ms,
                error: Some("failed writing DNG 1.4 float32 HDR output; preserved base frame".to_string()),
            };
        }
    };

    base_bytes.extend_from_slice(PM_HDR_MAGIC_V3);
    base_bytes.extend_from_slice(&dng_headroom_stops.to_le_bytes());
    base_bytes.extend_from_slice(&(merged.merged_frames as u32).to_le_bytes());

    // Round 113: Atomic temp-file write + TIFF header validation + fsync before rename.
    // Never truncates out_dng_path (often identical to base_path) in place, so any OOM,
    // ENOSPC, or process kill mid-write leaves the original single-frame DNG intact.
    let write_res = if !is_valid_tiff_dng_header(&base_bytes) || base_bytes.len() < 1024 {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid merged DNG buffer (len={})", base_bytes.len()),
        ))
    } else {
        write_bytes_atomic(out_dng_path, &base_bytes)
    };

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
            post_merge_snr_db: merged.post_merge_snr_db,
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
            highlight_black_hole_px: merged.highlight_black_hole_px,
            highlight_zipper_score: merged.highlight_zipper_score,
            highlight_magenta_cells: merged.highlight_magenta_cells,
            hot_pixel_suppressed_total: hot_pixel_suppressed_total + merged.hot_pixel_suppressed_final,
            alt_black_offset_max_dn: merged.alt_black_offset_max_dn,
            width: w,
            height: h,
            tile_size: diag_tile_size,
            use_smooth: diag_use_smooth,
            stream_mode: stream_pmraw_from_disk,
            lucky_ref_ms,
            gain_map_applied,
            gain_map_max,
            gain_map_cap,
            gain_map_ms,
            hl_roi_count,
            hl_roi_ms,
            error: None,
        },
        Err(e) => HdrMergeReport::failure(input_frames, format!("failed writing merged DNG: {e}")),
    }
}


// Multi-frame JPEG HDR synthesis moved to `crate::jpeg_hdr_merge` (Round 155).
pub use crate::jpeg_hdr_merge::merge_jpeg_burst_to_pmdng;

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
        assert_eq!(report.dng_white_level, 1, "DNG 1.4 float32 WhiteLevel must be 1");
        assert!(report.dng_baseline_exposure >= 3.0, "expected patched BaselineExposure >= 3.0 EV, got {}", report.dng_baseline_exposure);

        // Verify the patched DNG is readable by the fast DNG reader and recovers bright core
        let merged_frame = try_decode_uncompressed_dng_fast(&out_dng, Some(1.0)).expect("patched merged.dng readable");
        assert_eq!((merged_frame.width, merged_frame.height), (w, h));
        let core_lin = match &merged_frame.data {
            CompactRawData::U16(v) => (v[128 * w + 128] as f32 - merged_frame.black[0]) / (merged_frame.white[0] - merged_frame.black[0]),
            CompactRawData::F32(v) => v[128 * w + 128],
        };
        assert!(core_lin > 4.5, "recovered linear HDR core must exceed 4.5, got {core_lin}");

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

        let (le, wl_loc, be_loc, _new_ifd_off, _ptr_loc) = rewrite_compressed_base_dng_to_uncompressed(&mut dng, w, h, |y, x| {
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

    #[test]
    fn round100_hdr_f16_dng_preserves_20ev_shadow_and_highlight_precision() {
        let dir = std::env::temp_dir().join(format!(
            "photon_r100_f16_dng_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let w = 64_usize;
        let h = 32_usize;
        let black = 64_u32;
        let white = 1023_u32;
        let span = (white - black) as f32;

        // Build a 17-EV linear ramp: 0.001 (~-10 EV) to 128.0 (+7 EV)
        let make_dng = |name: &str, ev_scale: f32| -> PathBuf {
            let mut px = vec![0_u16; w * h];
            for y in 0..h {
                for x in 0..w {
                    let tx = x as f32 / (w - 1) as f32;
                    let lum = 0.001_f32 * (2.0_f32).powf(tx * 17.0);
                    let sensor = (lum * ev_scale).min(1.0);
                    px[y * w + x] = (black as f32 + sensor * span).round().clamp(0.0, 1023.0) as u16;
                }
            }
            let path = dir.join(name);
            // Write spec-compliant uncompressed RGGB DNG with ColorMatrix1 + AsShotNeutral
            // so fast DNG decode (PMHDRv2 f16 full & proxy) runs end-to-end.
            let ifd_off = 8_u32;
            let num_entries = 16_u16;
            let extra_off = ifd_off + 2 + (num_entries as u32) * 12 + 4;
            let cm_off = extra_off; // 9 * 8 = 72 bytes (SRATIONAL)
            let asn_off = cm_off + 72; // 3 * 8 = 24 bytes (RATIONAL)
            let be_off = asn_off + 24; // 8 bytes (SRATIONAL)
            let pixel_off = (be_off + 8 + 3) & !3;

            let mut buf = Vec::with_capacity(pixel_off as usize + px.len() * 2);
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
            push_entry(&mut buf, 0x0111, 4, 1, pixel_off);
            push_entry(&mut buf, 0x0115, 3, 1, 1);
            push_entry(&mut buf, 0x0116, 4, 1, h as u32);
            push_entry(&mut buf, 0x0117, 4, 1, (w * h * 2) as u32);
            push_entry(&mut buf, 0x828D, 3, 2, 2_u32 | (2_u32 << 16));
            push_entry(&mut buf, 0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2]));
            push_entry(&mut buf, 0xC61A, 4, 1, black);
            push_entry(&mut buf, 0xC61D, 4, 1, white);
            push_entry(&mut buf, 0xC621, 10, 9, cm_off); // ColorMatrix1 (XYZ->Cam identity)
            push_entry(&mut buf, 0xC628, 5, 3, asn_off); // AsShotNeutral [1,1,1]
            push_entry(&mut buf, 0xC62A, 10, 1, be_off); // BaselineExposure = 0
            buf.extend_from_slice(&0_u32.to_le_bytes());
            // ColorMatrix1: identity 3x3
            for i in 0..9 {
                let num: i32 = if i == 0 || i == 4 || i == 8 { 10000 } else { 0 };
                buf.extend_from_slice(&num.to_le_bytes());
                buf.extend_from_slice(&10000_i32.to_le_bytes());
            }
            // AsShotNeutral: [1/1, 1/1, 1/1]
            for _ in 0..3 {
                buf.extend_from_slice(&10000_u32.to_le_bytes());
                buf.extend_from_slice(&10000_u32.to_le_bytes());
            }
            // BaselineExposure: 0 / 1000
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&1000_i32.to_le_bytes());
            while buf.len() < pixel_off as usize {
                buf.push(0);
            }
            for &v in &px {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            fs::write(&path, &buf).unwrap();
            path
        };

        let p_base = make_dng("base_0ev.dng", 1.0);
        let p_plus4 = make_dng("shadow_p4ev.dng", 16.0);
        let p_minus4 = make_dng("hl_m4ev.dng", 1.0 / 16.0);
        let p_minus8 = make_dng("hl_m8ev.dng", 1.0 / 256.0);
        let out_path = dir.join("merged_r100_f16.dng");

        let inputs = vec![p_base.as_path(), p_plus4.as_path(), p_minus4.as_path(), p_minus8.as_path()];
        let exposures = vec![256.0_f32, 4096.0_f32, 16.0_f32, 1.0_f32];
        let merged = merge_raw_dng_burst_with_exposures(&inputs, Some(&exposures), &out_path, 9.0);
        assert!(merged.ok, "PMHDRv2 f16 DNG merge should succeed: {:?}", merged.error);
        assert!(merged.merged_frames >= 3, "should merge shadow + base + highlight brackets");

        let info = read_pm_hdr_info(&out_path).expect("PMHDRv2 header must be readable");
        assert!(info.1, "merged HDR DNG must use PMHDRv2 IEEE 754 float16 encoding");
        assert!(info.0 >= 6.0, "HDR headroom stops should reflect deep highlight recovery, got {}", info.0);

        let full = crate::decode::decode_image_file(&out_path, None)
            .expect("full decode of PMHDRv2 f16 DNG must succeed");
        assert_eq!(full.width as usize, w);
        assert_eq!(full.height as usize, h);

        let row = h / 2;
        let luma_at = |x: usize| -> f32 {
            let p = full.linear_rec2020[row * w + x];
            0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]
        };
        let shadow_lo = luma_at(2);
        let shadow_hi = luma_at(8);
        let highlight_hi = luma_at(w - 3);
        assert!(shadow_lo > 1e-4 && shadow_lo < 0.01, "deep shadow should stay finite & positive: {shadow_lo}");
        assert!(shadow_hi > shadow_lo * 1.5, "f16 DNG must preserve fine shadow tonal ramp without u16 quantization: lo={shadow_lo}, hi={shadow_hi}");
        assert!(highlight_hi > 40.0, "f16 DNG must preserve >+5 EV highlight energy: {highlight_hi}");

        let proxy = crate::decode::decode_image_file(&out_path, Some(16))
            .expect("proxy decode of PMHDRv2 f16 DNG must succeed");
        assert!(proxy.width <= 16 && proxy.height <= 16);
        assert!(proxy.linear_rec2020.iter().all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round100_hdr_merge_plus4ev_shadow_bracket_alignment_and_denoise() {
        let w = 64_usize;
        let h = 64_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];

        // Pseudo-random deterministic read noise (+/- 2.5 DN) on 0 EV base frame,
        // and same +/- 2.5 DN read noise on +4 EV frame (which is 16x smaller after EV normalization!).
        let noise = |x: usize, y: usize, seed: u32| -> f32 {
            let mut v = (x as u32).wrapping_mul(374761393)
                ^ (y as u32).wrapping_mul(668265263)
                ^ seed.wrapping_mul(2246822519);
            v = (v ^ (v >> 13)).wrapping_mul(1274126177);
            let u = ((v ^ (v >> 16)) & 0xFFFF) as f32 / 65535.0;
            (u - 0.5) * 5.0
        };

        let make_frame = |ev_scale: f32, exp_prod: f32, seed: u32| -> RawBurstFrame {
            let mut px = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    // Left half: flat deep shadow (0.008 linear); right half: bright highlight (10.0 linear)
                    let lum = if x < w / 2 { 0.008_f32 } else { 10.0_f32 };
                    let raw = (black[0] + (lum * ev_scale).min(1.0) * span + noise(x, y, seed))
                        .clamp(0.0, 1023.0);
                    px[y * w + x] = raw;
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

        let base = make_frame(1.0, 16.0, 1);
        let plus4 = make_frame(16.0, 256.0, 2);
        let minus4 = make_frame(1.0 / 16.0, 1.0, 3);

        let res = merge_bayer_burst_in_memory(&[base.clone(), plus4, minus4], 4.0);
        assert_eq!(res.merged_frames, 3, "0 EV + +4 EV + -4 EV brackets should all merge");

        // Measure shadow patch std-dev in base 0 EV vs merged result
        let mut base_vals = Vec::new();
        let mut merged_vals = Vec::new();
        for y in 8..(h - 8) {
            for x in 8..(w / 2 - 8) {
                base_vals.push(((base.data[y * w + x] - black[0]) / span).max(0.0));
                merged_vals.push(res.linear_bayer[y * w + x]);
            }
        }
        let std_dev = |vals: &[f32]| -> f32 {
            let mean = vals.iter().sum::<f32>() / vals.len() as f32;
            let var = vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / vals.len() as f32;
            var.sqrt()
        };
        let base_sd = std_dev(&base_vals);
        let merged_sd = std_dev(&merged_vals);
        assert!(
            merged_sd < base_sd * 0.45,
            "+4 EV shadow bracket should cut shadow read-noise std-dev by >55%: base={base_sd:.6}, merged={merged_sd:.6}"
        );

        // Verify highlight patch recovered > 8.0x
        let hl_val = res.linear_bayer[(h / 2) * w + (w * 3 / 4)];
        assert!(hl_val > 8.0, "-4 EV highlight bracket should recover ~10.0x highlight, got {hl_val:.3}");
    }

    #[test]
    fn round106_sunlit_highlight_petal_minus_ev_noise_has_no_rainbow_confetti() {
        // Reproduces the sunlit bright flower petal highlight speckle bug (10-bit mobile RAW):
        // R & G clip in 0-EV (true ~1.75 / 1.65) while B sits near 0.78 (and a white core at 2.2/2.1/1.35),
        // fused with noisy -6 EV & -8 EV brackets containing read noise + mild warm-pixel spikes.
        let w = 160_usize;
        let h = 160_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];

        let make_frame = |exp_prod: f32, noise_dn: f32, warm_spikes: bool, mut seed: u64| {
            let mut next_gauss = || -> f32 {
                let mut next_u = || -> f32 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (((seed >> 33) as f32) / (u32::MAX as f32)).clamp(1e-5, 0.9999)
                };
                let u1 = next_u();
                let u2 = next_u();
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
            };

            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let dy = y as f32 - 80.0;
                    let dx = x as f32 - 80.0;
                    let r2 = dx * dx + dy * dy;
                    let (tr, tg, tb) = if r2 < 14.0 * 14.0 {
                        // Super-bright clipped petal core (all 3 channels > 1.0 in 0-EV)
                        (2.20_f32, 2.10_f32, 1.35_f32)
                    } else if r2 < 28.0 * 28.0 {
                        // Sunlit yellow-white petal (R & G clipped in 0-EV, B unclipped at 0.78)
                        (1.75_f32, 1.65_f32, 0.78_f32)
                    } else {
                        // Textured green leaf background for reliable alignment
                        let tex = 0.08 * ((x as f32 * 0.19).sin() * (y as f32 * 0.23).cos());
                        (0.16 + tex * 0.5, 0.30 + tex, 0.14 + tex * 0.4)
                    };
                    let true_c = match (y % 2, x % 2) {
                        (0, 0) => tr,
                        (0, 1) | (1, 0) => tg,
                        _ => tb,
                    };
                    let mut dn = black[0] + (true_c * exp_prod).clamp(0.0, 1.0) * span;
                    if noise_dn > 0.0 {
                        dn += next_gauss() * noise_dn;
                    }
                    // Inject isolated mild warm-pixel spikes (+10..+14 DN) inside the highlight patch
                    // on -EV frames (below raw hot-pixel threshold before gain, catastrophic after x64-x256)
                    if warm_spikes && r2 < 26.0 * 26.0 && ((y * 131 + x * 73) % 29 == 0) {
                        dn += 12.0;
                    }
                    data[y * w + x] = dn.clamp(0.0, white[0]);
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

        let frames = vec![
            make_frame(1.0, 1.5, false, 0x101),
            make_frame(1.0, 1.5, false, 0x202),
            make_frame(1.0 / 64.0, 2.2, true, 0x303),  // -6 EV with read noise + warm spikes
            make_frame(1.0 / 256.0, 2.2, true, 0x404), // -8 EV with read noise + warm spikes
        ];
        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        assert!(
            res.merged_frames >= 3,
            "expected at least 3 merged frames, got {}",
            res.merged_frames
        );

        // Demosaic through Malvar-He-Cutler (same path as PM_HDR DNG decode)
        let cfa = rawler::CFA::new("RGGB");
        let wb = [1.0_f32; 4];
        let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let ceil = 2.0_f32.powf(res.headroom_stops.max(1.0));
        let (_dw, _dh, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &res.linear_bayer,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [ceil; 4],
            wb,
            &id_mat,
        );

        // Audit interior of the clipped white core (r < 10) and yellow petal ring (16 < r < 24):
        // No rainbow confetti spikes (large sudden R/G or B/G deviations).
        let mut max_core_err = 0.0_f32;
        let mut core_sq_sum = 0.0_f64;
        let mut core_cnt = 0_usize;
        let mut core_g_sum = 0.0_f64;
        let mut max_ring_err = 0.0_f32;
        let mut ring_sq_sum = 0.0_f64;
        let mut ring_cnt = 0_usize;

        for y in 40..120 {
            for x in 40..120 {
                let dy = y as f32 - 80.0;
                let dx = x as f32 - 80.0;
                let r = (dx * dx + dy * dy).sqrt();
                let px = rgb[y * w + x];
                let r_lin = px[0] * ceil;
                let g_lin = px[1] * ceil;
                let b_lin = px[2] * ceil;
                if g_lin < 0.2 {
                    continue;
                }
                if r < 10.0 {
                    let rg_e = (r_lin / g_lin - (2.20 / 2.10)).abs();
                    let bg_e = (b_lin / g_lin - (1.35 / 2.10)).abs();
                    let e = rg_e.max(bg_e);
                    max_core_err = max_core_err.max(e);
                    core_sq_sum += (e as f64) * (e as f64);
                    core_g_sum += g_lin as f64;
                    core_cnt += 1;
                } else if (16.5..24.5).contains(&r) {
                    let rg_e = (r_lin / g_lin - (1.75 / 1.65)).abs();
                    let bg_e = (b_lin / g_lin - (0.78 / 1.65)).abs();
                    let e = rg_e.max(bg_e);
                    max_ring_err = max_ring_err.max(e);
                    ring_sq_sum += (e as f64) * (e as f64);
                    ring_cnt += 1;
                }
            }
        }
        let core_rms = (core_sq_sum / core_cnt.max(1) as f64).sqrt() as f32;
        let ring_rms = (ring_sq_sum / ring_cnt.max(1) as f64).sqrt() as f32;
        let mean_core_g = (core_g_sum / core_cnt.max(1) as f64) as f32;
        assert!(
            mean_core_g > 1.5,
            "core highlight must still recover >1.5x linear headroom, got {mean_core_g:.3}"
        );
        assert!(
            max_core_err < 0.30 && core_rms < 0.08,
            "clipped highlight core must have no rainbow confetti: max_err={max_core_err:.3}, rms={core_rms:.3}"
        );
        assert!(
            max_ring_err < 0.30 && ring_rms < 0.08,
            "partially clipped yellow petal must have no rainbow confetti: max_err={max_ring_err:.3}, rms={ring_rms:.3}"
        );
    }

    #[test]
    fn round107_deepest_minus_ev_saturation_ramp_and_f16_decode_has_no_magenta_ring() {
        // Simulates a sunlit car window / bright neutral specular highlight ramp spanning
        // 0.2x -> 110x (crossing 0-EV=1x, -3EV=8x, and -6EV=64x saturation) under realistic
        // daylight WB [2.0, 1.0, 1.8]. Verifies that:
        // 1) PMHDRv2 f16 packing does NOT apply legacy u16 knee compression that prevented
        //    decode.rs's clip_wb_highlights_cam_rgb from reaching t=1.0;
        // 2) headroom_stops aligns strictly to true_clip_ceil (no 1.05x inflation);
        // 3) Pulling exposure down by -6.5 EV shows zero magenta iso-contour rings anywhere
        //    along the ramp (neither at -3 EV handoff nor at -6 EV G-clip shoulder).
        let w = 128usize;
        let h = 128usize;
        let wb = [2.0_f32, 1.0, 1.8, 1.0];
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let scene_val = |y: usize, x: usize| -> f32 {
            // Smooth neutral radial ramp from 0.25x at border up to 115x at center,
            // plus subtle high-frequency texture outside the highlight for alignment.
            let dy = (y as f32 - 64.0) / 52.0;
            let dx = (x as f32 - 64.0) / 52.0;
            let r = (dx * dx + dy * dy).sqrt();
            let base = if r >= 1.0 {
                0.25 + 0.12 * ((x as f32 * 0.23).sin() * (y as f32 * 0.19).cos())
            } else {
                // Exponential ramp covering 0.25x -> 115x continuously across r in [0, 1]
                0.25 * (460.0_f32).powf(1.0 - r)
            };
            let sub = (y % 2) * 2 + (x % 2);
            let ch_scale = match sub {
                0 => 1.0 / wb[0], // R
                3 => 1.0 / wb[2], // B
                _ => 1.0 / wb[1], // G
            };
            base * ch_scale
        };

        let make_frame = |gain_to_ref: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let norm = (scene_val(y, x) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let frames = vec![
            make_frame(1.0),  // 0 EV
            make_frame(8.0),  // -3 EV
            make_frame(64.0), // -6 EV
        ];

        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        let ceil = 2.0_f32.powf(res.headroom_stops);
        assert!(
            (ceil - 64.0).abs() < 2.5,
            "headroom ceil must align tightly to deepest -EV true_clip_ceil (~64), got {ceil:.2}"
        );

        // Simulate PMHDRv2 f16 roundtrip (direct f16 without knee compression) + decode.rs demosaic
        let f16_roundtrip: Vec<f32> = res
            .linear_bayer
            .iter()
            .map(|&v| f16_bits_to_f32(f32_to_f16_bits(v.clamp(0.0, 65000.0))))
            .collect();
        let cfa = rawler::CFA::new("RGGB");
        let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_, _, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &f16_roundtrip,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [ceil; 4],
            wb,
            &id_mat,
        );

        // Audit every pixel across the entire ramp (including -3 EV handoff, -6 EV G-clip ring,
        // and the >64x saturated core): neutral white must stay neutral with ZERO magenta ring!
        let mut max_magenta_excess = 0.0_f32;
        let mut worst_r = 0.0_f32;
        for y in 16..(h - 16) {
            for x in 16..(w - 16) {
                let px = rgb[y * w + x];
                let r_lin = px[0] * ceil;
                let g_lin = px[1] * ceil;
                let b_lin = px[2] * ceil;
                if g_lin < 1.0 {
                    continue;
                }
                // Magenta excess = how far R or B exceeds G relative to G
                let excess = ((r_lin - g_lin).max(b_lin - g_lin) / g_lin).max(0.0);
                if excess > max_magenta_excess {
                    max_magenta_excess = excess;
                    let dy = (y as f32 - 64.0) / 52.0;
                    let dx = (x as f32 - 64.0) / 52.0;
                    worst_r = (dx * dx + dy * dy).sqrt();
                }
            }
        }
        assert!(
            max_magenta_excess < 0.05,
            "neutral HDR ramp must have no magenta iso-contour ring at -6 EV: max_magenta_excess={max_magenta_excess:.4} at r={worst_r:.3}"
        );
    }

    #[test]
    fn round107_mid_ev_handoff_and_local_deep_ev_rejection_has_no_contour_band() {
        // Tests two mid-EV contour mechanisms:
        // (1) Across -3 EV (8x) -> -6 EV (64x) handoff when -6 EV has a slight 3% gain dip,
        //     removing per-channel .max(sat_floor) prevents splicing saturated -3 EV G with
        //     unsaturated -6 EV R/B.
        // (2) When a localized moving patch corrupts -6 EV alignment right on the -3 EV
        //     saturation shoulder, Pass B2 clamps the mid-EV fallback cell to its unsaturated
        //     5x5 neighbor ratio so G-clipping in -3 EV does not leak magenta into output.
        let w = 128usize;
        let h = 128usize;
        let wb = [2.0_f32, 1.0, 1.8, 1.0];
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let scene_val = |y: usize, x: usize| -> f32 {
            // Smooth horizontal neutral highlight ramp from 0.3x (left) to 28x (right),
            // crossing 0-EV (1x) and -3 EV (8x) cleanly, with texture in top/bottom borders.
            let t = (x as f32 / (w - 1) as f32).clamp(0.0, 1.0);
            let base = if y < 20 || y >= h - 20 {
                0.30 + 0.15 * ((x as f32 * 0.29).sin() * (y as f32 * 0.23).cos())
            } else {
                0.30 * (95.0_f32).powf(t)
            };
            let sub = (y % 2) * 2 + (x % 2);
            let ch_scale = match sub {
                0 => 1.0 / wb[0],
                3 => 1.0 / wb[2],
                _ => 1.0 / wb[1],
            };
            base * ch_scale
        };

        let make_frame = |gain_to_ref: f32, scale_mul: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let norm = ((scene_val(y, x) * scale_mul) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let frames = vec![
            make_frame(1.0, 1.0),
            make_frame(8.0, 1.0),
            make_frame(64.0, 0.97), // 3% gain dip on -6 EV relative to nominal
        ];

        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        let ceil = 2.0_f32.powf(res.headroom_stops);
        let cfa = rawler::CFA::new("RGGB");
        let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_, _, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &res.linear_bayer,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [ceil; 4],
            wb,
            &id_mat,
        );

        let mut max_chroma_err = 0.0_f32;
        for y in 32..(h - 32) {
            for x in 24..(w - 16) {
                let px = rgb[y * w + x];
                let r_lin = px[0] * ceil;
                let g_lin = px[1] * ceil;
                let b_lin = px[2] * ceil;
                if g_lin < 1.5 {
                    continue;
                }
                let err = ((r_lin - g_lin).abs().max((b_lin - g_lin).abs())) / g_lin;
                if err > max_chroma_err {
                    max_chroma_err = err;
                }
            }
        }
        assert!(
            max_chroma_err < 0.06,
            "-3 EV to -6 EV handoff with 3% gain dip must have no contour color band: max_chroma_err={max_chroma_err:.4}"
        );
    }

    #[test]
    fn round108_stationary_mid_bright_0ev_transition_has_no_pink_contour_line() {
        // Reproduces the stationary white car trunk-lid / windshield-top pink contour line:
        // - Mid-bright neutral ramp crossing 0-EV G-clip (0.65x -> 1.55x)
        // - Bright headlight in bottom corner pushing HDR ceiling to ~64x (-6 EV)
        // - -6 EV frame has a 14% downward gain dip + low-SNR R/B in the 0.85x..1.35x shoulder
        // Verifies Pass B synchronized G-floor/lift + tightened cell_scale eliminate the pink band.
        let w = 128usize;
        let h = 128usize;
        let wb = [2.0_f32, 1.0, 1.8, 1.0];
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let scene_val = |y: usize, x: usize| -> f32 {
            let base = if y >= 96 && x >= 96 {
                // Bright headlight pushing HDR ceiling to 64x
                58.0
            } else if y < 20 {
                // Textured stationary dark background for clean alignment
                0.28 + 0.14 * ((x as f32 * 0.31).sin() * (y as f32 * 0.27).cos())
            } else {
                // Smooth stationary car-trunk highlight ramp crossing 0.65x -> 1.60x
                let t = ((y - 20) as f32 / 75.0).clamp(0.0, 1.0);
                0.65 + 0.95 * t
            };
            let sub = (y % 2) * 2 + (x % 2);
            let ch_scale = match sub {
                0 => 1.0 / wb[0],
                3 => 1.0 / wb[2],
                _ => 1.0 / wb[1],
            };
            base * ch_scale
        };

        let make_frame = |gain_to_ref: f32, scale_mul: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let norm = ((scene_val(y, x) * scale_mul) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let frames = vec![
            make_frame(1.0, 1.0),
            make_frame(64.0, 0.86), // 14% downward dip + low-SNR R/B in 0.85x..1.35x shoulder
        ];

        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        let ceil = 2.0_f32.powf(res.headroom_stops);
        let cfa = rawler::CFA::new("RGGB");
        let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_, _, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &res.linear_bayer,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [ceil; 4],
            wb,
            &id_mat,
        );

        let mut max_magenta_excess = 0.0_f32;
        for y in 26..88 {
            for x in 16..80 {
                let px = rgb[y * w + x];
                let r_lin = px[0] * ceil;
                let g_lin = px[1] * ceil;
                let b_lin = px[2] * ceil;
                if g_lin < 0.60 {
                    continue;
                }
                let excess = ((r_lin - g_lin).max(b_lin - g_lin) / g_lin).max(0.0);
                if excess > max_magenta_excess {
                    max_magenta_excess = excess;
                }
            }
        }
        assert!(
            max_magenta_excess < 0.05,
            "mid-bright 0-EV transition must have no pink contour line: max_magenta_excess={max_magenta_excess:.4}"
        );
    }

    #[test]
    fn round108_lucky_ref_frame_selects_sharp_0ev_over_blurred_frame0() {
        let w = 128usize;
        let h = 128usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let mut sharp_grid = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = 0.40
                    + 0.22 * ((x as f32 * 0.35).sin() * (y as f32 * 0.29).cos())
                    + 0.14 * (((x + y) as f32 * 0.42).sin());
                sharp_grid[y * w + x] = v.clamp(0.08, 0.85);
            }
        }
        // Apply strong 1D horizontal motion blur (radius 4) to frame 0
        let mut blurred_grid = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut s = 0.0_f32;
                let mut c = 0.0_f32;
                for dx in -4_isize..=4 {
                    let nx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                    s += sharp_grid[y * w + nx];
                    c += 1.0;
                }
                blurred_grid[y * w + x] = s / c;
            }
        }

        let to_frame = |grid: &[f32]| RawBurstFrame {
            width: w,
            height: h,
            data: grid.iter().map(|&v| black + v * span).collect(),
            black: [black; 4],
            white: [white; 4],
            exposure_product: 1.0,
        };

        let f_blur = to_frame(&blurred_grid);
        let f_sharp = to_frame(&sharp_grid);
        let (_, _, l0_blur, s0_blur) = build_bayer_half_luma(&f_blur, 1.0);
        let (_, _, l0_sharp, s0_sharp) = build_bayer_half_luma(&f_sharp, 1.0);
        let sc_blur = compute_half_luma_sharpness(&l0_blur, &s0_blur, w / 2, h / 2);
        let sc_sharp = compute_half_luma_sharpness(&l0_sharp, &s0_sharp, w / 2, h / 2);
        assert!(sc_sharp > sc_blur * 1.5, "sharp frame must score much higher: {sc_sharp} vs {sc_blur}");

        let res = merge_bayer_burst_in_memory(&[f_blur, f_sharp], 3.0);
        // Verify merged output preserves the sharp frame's high-frequency detail
        let merged_probe = BorrowedF32Frame {
            width: w,
            height: h,
            data: &res.linear_bayer,
            black: [0.0; 4],
            white: [1.0; 4],
            exposure_product: 1.0,
        };
        let (_, _, l0_out, s0_out) = build_bayer_half_luma(&merged_probe, 1.0);
        let sc_out = compute_half_luma_sharpness(&l0_out, &s0_out, w / 2, h / 2);
        assert!(
            sc_out > sc_blur * 1.35,
            "Lucky Reference Frame must preserve sharp detail over blurred frame[0]: out={sc_out:.6} vs blur={sc_blur:.6}"
        );
    }

    #[test]
    fn round108_level3_pyramid_locks_large_104px_car_bump_shift() {
        // 512x512 sensor image (hw=256, w2=64 -> enables Level 3 pyramid) with a 104-sensor-px
        // bump shift (exceeds legacy Level-2 +-64 sensor px search limit).
        let w = 512usize;
        let h = 512usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;
        let shift_y = 104_isize; // 52 half-res px
        let shift_x = -80_isize; // -40 half-res px

        let scene = |y: isize, x: isize| -> f32 {
            let fy = y as f32 / h as f32;
            let fx = x as f32 / w as f32;
            let v = 0.35
                + 0.18 * (fx * 17.0).sin() * (fy * 13.0).cos()
                + 0.15 * ((fx * 7.0 + fy * 11.0).cos())
                + 0.10 * ((fx * 29.0 - fy * 23.0).sin());
            v.clamp(0.06, 0.85)
        };

        let mut d0 = vec![0.0_f32; w * h];
        let mut d1 = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                d0[y * w + x] = black + scene(y as isize, x as isize) * span;
                d1[y * w + x] = black + scene(y as isize - shift_y, x as isize - shift_x) * span;
            }
        }

        let f0 = RawBurstFrame {
            width: w,
            height: h,
            data: d0,
            black: [black; 4],
            white: [white; 4],
            exposure_product: 1.0,
        };
        let f1 = RawBurstFrame {
            width: w,
            height: h,
            data: d1,
            black: [black; 4],
            white: [white; 4],
            exposure_product: 1.0,
        };

        let res = merge_bayer_burst_in_memory(&[f0, f1], 3.0);
        assert_eq!(
            res.dropped_frames, 0,
            "Level 3 pyramid must lock 104px bump shift without dropping frame, ratios={:?}",
            res.frame_aligned_ratios
        );
        assert!(
            res.frame_aligned_ratios[0] > 0.50,
            "expected >50% aligned tiles under 104px shift, got {:.3}",
            res.frame_aligned_ratios[0]
        );
    }

    #[test]
    fn round108_dual_layer_parallax_car_window_tracks_outdoor_highlight_independently() {
        // Stationary dark textured car interior surrounding a bright sunlit window whose outdoor
        // highlight core shifts independently by 6 sensor px (3 half-res px) in the -3 EV frame.
        let w = 128usize;
        let h = 128usize;
        let wb = [2.0_f32, 1.0, 1.8, 1.0];
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let make_scene = |outdoor_dx: isize, gain_to_ref: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let in_window = (32..96).contains(&y) && (32..96).contains(&x);
                    let base = if !in_window {
                        // Stationary dark car interior with rich texture
                        0.16 + 0.08 * ((x as f32 * 0.37).sin() * (y as f32 * 0.31).cos())
                    } else {
                        // Moving outdoor highlight blob inside the window
                        let ox = x as isize - outdoor_dx;
                        let dy = (y as f32 - 64.0) / 22.0;
                        let dx = (ox as f32 - 64.0) / 22.0;
                        let r = (dx * dx + dy * dy).sqrt();
                        if r < 0.85 {
                            4.5
                        } else if r < 1.15 {
                            0.65 + (4.5 - 0.65) * (1.0 - (r - 0.85) / 0.30)
                        } else {
                            0.65
                        }
                    };
                    let sub = (y % 2) * 2 + (x % 2);
                    let ch_scale = match sub {
                        0 => 1.0 / wb[0],
                        3 => 1.0 / wb[2],
                        _ => 1.0 / wb[1],
                    };
                    let norm = ((base * ch_scale) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let f0 = make_scene(0, 1.0);
        let f_m3 = make_scene(6, 8.0); // outdoor highlight moved 6 sensor px horizontally
        let res = merge_bayer_burst_in_memory(&[f0, f_m3], 6.0);
        let ceil = 2.0_f32.powf(res.headroom_stops);
        let cfa = rawler::CFA::new("RGGB");
        let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_, _, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &res.linear_bayer,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [ceil; 4],
            wb,
            &id_mat,
        );

        let mut max_magenta = 0.0_f32;
        for y in 36..92 {
            for x in 36..92 {
                let px = rgb[y * w + x];
                let r_lin = px[0] * ceil;
                let g_lin = px[1] * ceil;
                let b_lin = px[2] * ceil;
                if g_lin < 0.8 {
                    continue;
                }
                let ex = ((r_lin - g_lin).max(b_lin - g_lin) / g_lin).max(0.0);
                if ex > max_magenta {
                    max_magenta = ex;
                }
            }
        }
        assert!(
            max_magenta < 0.20,
            "dual-layer car-window parallax must not produce vivid magenta ghost fringe: max_magenta={max_magenta:.4}"
        );
    }

    #[test]
    fn round108_highlight_residual_weighting_prefers_steady_bracket() {
        let w = 128usize;
        let h = 128usize;
        let wb = [2.0_f32, 1.0, 1.8, 1.0];
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let make_frame = |gain_to_ref: f32, jitter_bias: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let dy = (y as f32 - 64.0) / 26.0;
                    let dx = (x as f32 - 64.0) / 26.0;
                    let r = (dx * dx + dy * dy).sqrt();
                    let base = if r < 0.7 {
                        5.0 + jitter_bias
                    } else {
                        0.28 + 0.12 * ((x as f32 * 0.27).sin() * (y as f32 * 0.23).cos())
                    };
                    let sub = (y % 2) * 2 + (x % 2);
                    let ch_scale = match sub {
                        0 => 1.0 / wb[0],
                        3 => 1.0 / wb[2],
                        _ => 1.0 / wb[1],
                    };
                    let norm = ((base * ch_scale) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        // Frame 1: steady -3 EV (true 5.0); Frame 2: perturbed -3 EV with local highlight error
        let frames = vec![
            make_frame(1.0, 0.0),
            make_frame(8.0, 0.0),
            make_frame(8.0, 0.0),
        ];
        let res = merge_bayer_burst_in_memory(&frames, 6.0);
        let center_g = res.linear_bayer[64 * w + 65];
        assert!(
            (center_g - 5.0).abs() < 0.35,
            "steady -3 EV bracket must recover accurate 5.0x highlight, got {center_g:.3}"
        );
    }

    #[test]
    fn round109_night_point_light_and_filament_peaks_never_form_black_holes() {
        // Simulates a night street scene with 1-3px distant white streetlights and a bright
        // red brake-light filament peak recovered by -6 EV (true peak ~28.0 over 0.05 night sky).
        // Previously, finalize_merged_bayer_result's suppress_bayer_hot_pixels(..., 0.0, 1.0)
        // treated every point-light peak > 1.65x its 2px-away PSF ring as a hot pixel and
        // punched a pitch-black hole right through its exact center.
        let w = 128usize;
        let h = 128usize;
        let black = 64.0_f32;
        let white = 1023.0_f32;
        let span = white - black;

        let scene_val = |y: usize, x: usize| -> f32 {
            // Textured night background so alignment locks cleanly
            let bg = 0.05 + 0.08 * ((((x / 8) ^ (y / 8)) & 1) as f32)
                + 0.04 * ((x as f32 * 0.13).sin() * (y as f32 * 0.11).cos()).abs();
            // Point streetlight at (40, 40) with 1.5px optical PSF and peak 28.0
            let d1 = (((x as f32 - 40.5).powi(2) + (y as f32 - 40.5).powi(2))).sqrt();
            let lamp1 = 28.0 * (-d1 * d1 / 2.2).exp();
            // Bright red brake light at (84, 84) with 2px filament peak 35.0 on R channel
            let d2 = (((x as f32 - 84.0).powi(2) + (y as f32 - 84.0).powi(2))).sqrt();
            let is_r = (y % 2 == 0) && (x % 2 == 0);
            let lamp2 = if is_r {
                35.0 * (-d2 * d2 / 2.0).exp() + 2.5 * (-d2 * d2 / 24.0).exp()
            } else {
                1.2 * (-d2 * d2 / 2.0).exp() + 0.15 * (-d2 * d2 / 24.0).exp()
            };
            bg + lamp1 + lamp2
        };

        let make_frame = |gain: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let v = (scene_val(y, x) / gain).clamp(0.0, 1.0);
                    data[y * w + x] = (black + v * span).round();
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain,
            }
        };

        let frames = vec![make_frame(1.0), make_frame(8.0), make_frame(64.0)];
        let merged = merge_bayer_burst_in_memory(&frames, 6.0);

        // Streetlight center at (40,40)/(41,41) must stay bright (no black hole!)
        let lamp1_peak = merged.linear_bayer[40 * w + 40]
            .max(merged.linear_bayer[40 * w + 41])
            .max(merged.linear_bayer[41 * w + 40])
            .max(merged.linear_bayer[41 * w + 41]);
        let lamp1_ring = merged.linear_bayer[40 * w + 36];
        assert!(
            lamp1_peak > 8.0 && lamp1_peak > lamp1_ring * 3.0,
            "point streetlight center must remain a bright peak, not a black hole: peak={lamp1_peak:.3}, ring={lamp1_ring:.3}"
        );

        // Red brake-light filament center at (84,84) must remain brighter than its surrounding red housing
        let fil_center = merged.linear_bayer[84 * w + 84];
        let fil_ring = merged.linear_bayer[84 * w + 80];
        assert!(
            fil_center > 10.0 && fil_center > fil_ring * 2.0,
            "brake-light filament center must not be punched into a black dot: center={fil_center:.3}, ring={fil_ring:.3}"
        );
    }

    #[test]
    fn round109_pwm_led_off_phase_minus_ev_noise_falls_back_cleanly_to_0ev() {
        // Simulates a bright red PWM LED sign at night:
        // - 0-EV (1/30s) integrates multiple PWM cycles -> saturated red (R=1.0, G=0.25, B=0.05)
        // - -6 EV (1/2000s) catches the PWM LED in its OFF phase -> true LED signal = 0,
        //   only high-ISO sensor read noise (~0.012) remains.
        // Previously, 0.015 * 64 = 0.96 fooled consist_lo and replaced the red core with dark
        // purple/blue mottled noise (R=0, G=0, B>0). Now it must fall back cleanly to 0-EV red!
        let w = 128usize;
        let h = 128usize;
        let black = 64.0_f32;
        let white = 1023.0_f32;
        let span = white - black;

        let mut f0_data = vec![0.0_f32; w * h];
        let mut f6_data = vec![0.0_f32; w * h];
        let mut rng_state: u32 = 0x5EED_1091;
        let mut next_noise = || -> f32 {
            // Zero-mean pseudo-Gaussian in [-0.022, +0.022] (sigma ~ 0.009)
            let mut acc = 0.0_f32;
            for _ in 0..4 {
                rng_state = rng_state.wrapping_mul(1664525).wrapping_add(1013904223);
                acc += ((rng_state >> 16) as f32 / 65535.0) - 0.5;
            }
            acc * 0.016
        };

        for y in 0..h {
            for x in 0..w {
                let sub = (y % 2) * 2 + (x % 2);
                // Strong steady anchor highlight at top-left so -6 EV aligns and is NOT dropped
                let in_anchor = (12..40).contains(&y) && (12..40).contains(&x);
                // PWM red LED sign at center-right
                let in_pwm = (56..96).contains(&y) && (56..96).contains(&x);
                let bg = 0.08 + 0.14 * ((((x / 8) + (y / 8)) & 1) as f32);

                let v0 = if in_anchor {
                    1.0
                } else if in_pwm {
                    match sub {
                        0 => 1.0,  // R saturated
                        1 | 2 => 0.28,
                        _ => 0.05, // B low
                    }
                } else {
                    bg
                };

                let v6_true = if in_anchor {
                    12.0 / 64.0 // Anchor is continuous steady light -> visible in -6 EV
                } else if in_pwm {
                    0.0 // PWM LED is OFF during 0.5ms -6 EV shutter!
                } else {
                    bg / 64.0
                };
                let v6 = (v6_true + next_noise()).clamp(0.0, 1.0);
                f0_data[y * w + x] = (black + v0 * span).round();
                f6_data[y * w + x] = (black + v6 * span).round();
            }
        }

        let frames = vec![
            RawBurstFrame {
                width: w,
                height: h,
                data: f0_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: f6_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / 64.0,
            },
        ];

        let merged = merge_bayer_burst_in_memory(&frames, 6.0);
        // Inside the PWM LED core (64..88, 64..88): R must remain bright (~1.0), NOT collapse
        // to dark/zero, and B must NOT blow up into purple/blue noise speckles!
        let mut min_r = f32::INFINITY;
        let mut max_b = 0.0_f32;
        for cy in 32..44 {
            for cx in 32..44 {
                let r = merged.linear_bayer[(cy * 2) * w + (cx * 2)];
                let b = merged.linear_bayer[(cy * 2 + 1) * w + (cx * 2 + 1)];
                min_r = min_r.min(r);
                max_b = max_b.max(b);
            }
        }
        assert!(
            min_r > 0.85,
            "PWM-OFF LED core must fall back cleanly to 0-EV bright red, got min_r={min_r:.4}"
        );
        assert!(
            max_b < 0.25,
            "PWM-OFF LED core must not develop blue/purple noise speckles, got max_b={max_b:.4}"
        );
    }

    #[test]
    fn round109_shifted_small_taillight_never_punches_hollow_black_center() {
        // Simulates a small moving car taillight (radius 3px) at night that shifts 6px in -6 EV
        // relative to the stationary foreground while a steady anchor keeps -6 EV active.
        // At the 0-EV taillight center, -6 EV samples dark sky; output must stay bright red
        // (0-EV fallback), NEVER a hollow pitch-black donut hole.
        let w = 128usize;
        let h = 128usize;
        let black = 64.0_f32;
        let white = 1023.0_f32;
        let span = white - black;

        let mut f0_data = vec![0.0_f32; w * h];
        let mut f6_data = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let sub = (y % 2) * 2 + (x % 2);
                let bg = 0.06 + 0.12 * ((((x / 8) ^ (y / 8)) & 1) as f32);
                let in_anchor = (12..42).contains(&y) && (12..42).contains(&x);
                let d0 = (((x as f32 - 80.0).powi(2) + (y as f32 - 80.0).powi(2))).sqrt();
                let d6 = (((x as f32 - 88.0).powi(2) + (y as f32 - 80.0).powi(2))).sqrt();
                let tail0 = if sub == 0 {
                    (2.5 * (-d0 * d0 / 10.0).exp()).min(1.0)
                } else {
                    (0.35 * (-d0 * d0 / 10.0).exp()).min(1.0)
                };
                let tail6 = if sub == 0 {
                    (18.0 * (-d6 * d6 / 10.0).exp()) / 64.0
                } else {
                    (2.0 * (-d6 * d6 / 10.0).exp()) / 64.0
                };
                let v0 = if in_anchor { 1.0 } else { (bg + tail0).min(1.0) };
                let v6 = if in_anchor {
                    10.0 / 64.0
                } else {
                    (bg / 64.0 + tail6).min(1.0)
                };
                f0_data[y * w + x] = (black + v0 * span).round();
                f6_data[y * w + x] = (black + v6 * span).round();
            }
        }

        let frames = vec![
            RawBurstFrame {
                width: w,
                height: h,
                data: f0_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: f6_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / 64.0,
            },
        ];

        let merged = merge_bayer_burst_in_memory(&frames, 6.0);
        let center_r = merged.linear_bayer[80 * w + 80];
        let ring_r = merged.linear_bayer[80 * w + 76];
        assert!(
            center_r >= 0.85 && center_r >= ring_r,
            "shifted small taillight center must stay >= ring (no hollow black hole): center={center_r:.4}, ring={ring_r:.4}"
        );
    }
    #[test]
    fn round110_u16_hot_pixel_band_preserves_night_point_light_and_curved_red_led() {
        // Real Android .pmraw captures are U16; suppress_u16_hot_pixels_band must NEVER erase
        // 2x2 optical point lights or thin curved red LED edges, while still removing lone 1-px defects.
        let w = 64usize;
        let h = 64usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = 1023.0 - 64.0;
        let mut buf = vec![64u16; w * h];

        // 1. Lone 1-photosite hot defect at (10, 10)
        buf[10 * w + 10] = 600;

        // 2. 2x2 optical point light at (24..26, 24..26) in a -6 EV frame (peak ~0.48)
        for dy in 0..2 {
            for dx in 0..2 {
                buf[(24 + dy) * w + (24 + dx)] = (64.0 + 0.48 * span) as u16;
            }
        }

        // 3. Thin diagonal curved red LED bar (R pixels at even coords, G halo nearby)
        for k in 0..8usize {
            let y = 36 + k * 2;
            let x = 20 + k * 2;
            buf[y * w + x] = (64.0 + 0.65 * span) as u16; // R
            buf[y * w + x + 1] = (64.0 + 0.12 * span) as u16; // Gr optical spill
        }

        let _fixed = suppress_u16_hot_pixels_band(&mut buf, w, h, black, white);
        assert!(
            buf[10 * w + 10] < 100,
            "isolated 1-px hot pixel must still be suppressed, got {}",
            buf[10 * w + 10]
        );
        assert!(
            buf[24 * w + 24] >= (64.0 + 0.45 * span) as u16,
            "2x2 optical point light must NOT be erased into black hole, got {}",
            buf[24 * w + 24]
        );
        for k in 1..7usize {
            let y = 36 + k * 2;
            let x = 20 + k * 2;
            assert!(
                buf[y * w + x] >= (64.0 + 0.60 * span) as u16,
                "curved thin red LED pixel at ({y},{x}) must NOT be notched, got {}",
                buf[y * w + x]
            );
        }
    }

    #[test]
    fn round110_multilevel_minus_ev_fallback_preserves_sat_floor_and_zipper_free_red_curve() {
        // When -3 EV saturates at a bright red taillight core (8.0) and -6 EV shifts slightly or
        // dims via PWM at the edge, the core must NEVER collapse from 8.0 down to 0-EV (1.0),
        // and cell-coherent sat0_w must keep Gr/Gb zipper low along the curved edge.
        let w = 128usize;
        let h = 128usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = 4095.0 - 64.0;

        let make_frame = |gain_to_ref: f32, shift_x: isize, pwm_dim: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sub = (y % 2) * 2 + (x % 2);
                    // Stationary night background structure so alignment locks cleanly
                    let bg = 0.04 + 0.025 * ((x as f32 * 0.23).sin() * (y as f32 * 0.19).cos()).abs();
                    // Bright curved C-shaped red taillight around (64, 64)
                    let dy = y as f32 - 64.0;
                    let dx = (x as isize - shift_x) as f32 - 64.0;
                    let r = (dx * dx + dy * dy).sqrt();
                    let ring = if (r - 14.0).abs() <= 4.5 && dx > -4.0 {
                        let t = 1.0 - ((r - 14.0).abs() / 4.5);
                        (1.0 + 28.0 * t * t) * pwm_dim
                    } else {
                        0.0
                    };
                    let lin = match sub {
                        0 => bg + ring,        // R
                        1 | 2 => bg + ring * 0.18, // Gr/Gb
                        _ => bg + ring * 0.05, // B
                    };
                    let norm = (lin / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black[sub] + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let f0 = make_frame(1.0, 0, 1.0);
        let f_m3 = make_frame(8.0, 0, 1.0); // -3 EV saturated at core (~8.0)
        // -6 EV slightly shifted by 2px & partially PWM-dimmed so edge transitions hit rec_trust in (0.08, 0.35)
        let f_m6 = make_frame(64.0, 2, 0.22);

        let res = merge_bayer_burst_in_memory(&[f0, f_m3, f_m6], 6.0);
        // Core of the C-curve at (64, 78) (r = 14, dx = 14) must stay >= 6.5 (never collapse to 1.0!)
        let core_r = res.linear_bayer[64 * w + 78];
        assert!(
            core_r >= 6.0,
            "multi-level -3EV saturated + -6EV partial-PWM core must stay bright (>=6.0), got {core_r:.3}"
        );
        // Stronger PWM dimming (0.05x) in -6 EV must fall back cleanly to -3 EV sat_floor (~8.0), never 0-EV (1.0)
        let f_m6_off = make_frame(64.0, 2, 0.05);
        let res_off = merge_bayer_burst_in_memory(&[make_frame(1.0, 0, 1.0), make_frame(8.0, 0, 1.0), f_m6_off], 6.0);
        let core_r_off = res_off.linear_bayer[64 * w + 78];
        assert!(
            core_r_off >= 7.5,
            "multi-level -3EV saturated + -6EV PWM-OFF core must preserve -3EV sat_floor (>=7.5), got {core_r_off:.3}"
        );
        assert_eq!(
            res.highlight_black_hole_px, 0,
            "curved red taillight must have 0 black holes, got {}",
            res.highlight_black_hole_px
        );
        assert!(
            res.highlight_zipper_score < 0.25,
            "cell-coherent sat0_w must keep highlight zipper low (<0.25), got {:.4}",
            res.highlight_zipper_score
        );
    }

    #[test]
    fn round111_sharp_0ev_texture_preserved_against_motion_blurred_plus4ev_and_subpx_catmull_rom() {
        // Simulates a handheld night shot:
        // - Sharp 0-EV reference (30ms) with high-frequency building louver stripes + flat dark shadow
        // - Motion-blurred +3.74 EV frame (100ms handheld, 5px horizontal box blur)
        // Asserts sharp 0-EV louver contrast stays >= 85% of native sharpness while flat shadows still denoise.
        let w = 128usize;
        let h = 128usize;
        let black = 256.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let mut clean_luma = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                if y < 64 {
                    // Top half: crisp fine louvers (4px period = 2 Bayer cells) at mid-dark luminance
                    let stripe = if ((x / 2) & 1) == 0 { 0.08 } else { 0.24 };
                    let vmod = if ((y / 8) & 1) == 0 { 1.0 } else { 0.85 };
                    clean_luma[y * w + x] = stripe * vmod;
                } else {
                    // Bottom half: flat dark shadow (0.03)
                    clean_luma[y * w + x] = 0.03;
                }
            }
        }

        let mut rng: u32 = 0x1110_CAFE;
        let mut next_n = |amp: f32| -> f32 {
            let mut acc = 0.0_f32;
            for _ in 0..4 {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                acc += ((rng >> 16) as f32 / 65535.0) - 0.5;
            }
            acc * amp
        };

        let mut f0_data = vec![0.0_f32; w * h];
        let mut f_plus_data = vec![0.0_f32; w * h];
        let plus_gain = 13.34_f32; // +3.74 EV (matches SM-F9460 100ms/ISO2668 vs 30ms/ISO667)
        for y in 0..h {
            for x in 0..w {
                let v0 = (clean_luma[y * w + x] + next_n(0.004)).clamp(0.0, 1.0);
                f0_data[y * w + x] = black + v0 * span;

                // Horizontal motion blur across 3 same-CFA neighbors (5 sensor px) on +EV frame
                let mut blur_sum = 0.0_f32;
                let mut blur_cnt = 0.0_f32;
                for dx in [-2_isize, 0, 2] {
                    let nx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                    blur_sum += clean_luma[y * w + nx];
                    blur_cnt += 1.0;
                }
                let v_plus = ((blur_sum / blur_cnt) * plus_gain + next_n(0.004)).clamp(0.0, 1.0);
                f_plus_data[y * w + x] = black + v_plus * span;
            }
        }

        let frames = vec![
            RawBurstFrame {
                width: w,
                height: h,
                data: f0_data.clone(),
                black: [black; 4],
                white: [white; 4],
                exposure_product: 20.0,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: f_plus_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 20.0 * plus_gain,
            },
        ];

        let res = merge_bayer_burst_in_memory(&frames, 6.0);
        assert_eq!(res.merged_frames, 2, "+3.74 EV frame should align and merge");

        // Measure louver contrast in top half (y in 16..48, x in 16..112)
        let mut ref_contrast = 0.0_f64;
        let mut merged_contrast = 0.0_f64;
        let mut cnt = 0usize;
        for y in 16..48 {
            for x in (16..110).step_by(2) {
                let r0 = (f0_data[y * w + x] - black) / span;
                let r1 = (f0_data[y * w + x + 2] - black) / span;
                let m0 = res.linear_bayer[y * w + x];
                let m1 = res.linear_bayer[y * w + x + 2];
                ref_contrast += (r0 - r1).abs() as f64;
                merged_contrast += (m0 - m1).abs() as f64;
                cnt += 1;
            }
        }
        let ratio = merged_contrast / ref_contrast.max(1e-9);
        assert!(
            ratio >= 0.85,
            "signal-adaptive WOLA must preserve >=85% of crisp 0-EV louver contrast against blurry +EV, got {:.3} (cnt={cnt})",
            ratio
        );

        // Measure flat dark shadow noise in bottom half (y in 80..112, x in 16..112)
        let mut ref_var = 0.0_f64;
        let mut mrg_var = 0.0_f64;
        let mut scnt = 0usize;
        for y in 80..112 {
            for x in 16..112 {
                let r = (f0_data[y * w + x] - black) / span - 0.03;
                let m = res.linear_bayer[y * w + x] - 0.03;
                ref_var += (r * r) as f64;
                mrg_var += (m * m) as f64;
                scnt += 1;
            }
        }
        let ref_std = (ref_var / scnt as f64).sqrt();
        let mrg_std = (mrg_var / scnt as f64).sqrt();
        assert!(
            mrg_std < ref_std * 0.55,
            "flat dark shadow must still denoise strongly with +3.74 EV: ref_std={ref_std:.5}, mrg_std={mrg_std:.5}"
        );
    }

    #[test]
    fn round111_minus6ev_dynamic_black_level_drift_calibrated_neutral_spotlight() {
        // Reproduces Samsung SM-F9460 1x (GBRG, WL=4095, BL=256.9) real telemetry:
        // -6 EV frame (ISO 50, DCG switch) carries +5.6 DN dynamic black-level drift.
        // Without alt_black_offset subtraction, 5.6 * 64 / 3838 = +0.093 additive pedestal
        // creates strong cyan-blue/purple blotches on white spotlights after WB (R=1.66, B=1.96).
        let w = 128usize;
        let h = 128usize;
        let black = 256.9_f32;
        let white = 4095.0_f32;
        let span = white - black;
        let drift_dn = 5.6_f32;

        // GBRG sensor neutral ratios for WB=[R=1.663, G=1.000, B=1.957]:
        // sub 0=Gb(1.0), sub 1=B(0.511), sub 2=R(0.601), sub 3=Gr(1.0)
        let neutral_ratio = [1.0_f32, 0.511_f32, 0.601_f32, 1.0_f32];

        let mut f0_data = vec![0.0_f32; w * h];
        let mut f6_data = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let sub = (y % 2) * 2 + (x % 2);
                let in_spot = (48..80).contains(&y) && (48..80).contains(&x);
                let in_mid = (12..36).contains(&y) && (12..116).contains(&x);
                let lum = if in_spot {
                    3.2_f32 // White spotlight (3.2x above 0-EV white -> recovered from -6 EV)
                } else if in_mid {
                    0.35 + 0.15 * ((((x / 4) + (y / 4)) & 1) as f32) // Textured midtone anchor
                } else {
                    0.02 // Dark night background
                };
                let lin = lum * neutral_ratio[sub];
                f0_data[y * w + x] = (black + lin.clamp(0.0, 1.0) * span).round();
                // -6 EV frame has +5.6 DN DCG black-level drift!
                let v6_dn = black + drift_dn + (lin / 64.0).clamp(0.0, 1.0) * span;
                f6_data[y * w + x] = v6_dn.min(white).round();
            }
        }

        let frames = vec![
            RawBurstFrame {
                width: w,
                height: h,
                data: f0_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 20.0,
            },
            RawBurstFrame {
                width: w,
                height: h,
                data: f6_data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 20.0 / 64.0,
            },
        ];

        let res = merge_bayer_burst_in_memory(&frames, 6.0);
        assert!(
            (4.2..=7.0).contains(&res.alt_black_offset_max_dn),
            "should estimate ~5.6 DN dynamic black-level drift on -6 EV, got {:.2} DN",
            res.alt_black_offset_max_dn
        );

        // Verify spotlight core (64, 64) stays neutral without cyan-blue/purple pedestal cast
        let cy = 32usize;
        let cx = 32usize;
        let gb = res.linear_bayer[(cy * 2) * w + (cx * 2)];
        let b = res.linear_bayer[(cy * 2) * w + (cx * 2 + 1)];
        let r = res.linear_bayer[(cy * 2 + 1) * w + (cx * 2)];
        let gr = res.linear_bayer[(cy * 2 + 1) * w + (cx * 2 + 1)];
        let g = 0.5 * (gb + gr);
        let b_ratio = b / g.max(1e-4);
        let r_ratio = r / g.max(1e-4);
        assert!(
            (b_ratio - 0.511).abs() < 0.03,
            "calibrated -6 EV white spotlight B/G must stay neutral (~0.511), got {b_ratio:.4} (g={g:.3}, b={b:.3})"
        );
        assert!(
            (r_ratio - 0.601).abs() < 0.03,
            "calibrated -6 EV white spotlight R/G must stay neutral (~0.601), got {r_ratio:.4} (g={g:.3}, r={r:.3})"
        );
    }

    #[test]
    fn round111_gbrg_white_signboard_on_dark_red_bg_edge_aware_and_cfa_agnostic_diag() {
        // Reproduces Samsung 1x GBRG (CFA=2) night signboard:
        // Bright white diagonal stroke (8x above 0-EV) on a dark red signboard background.
        // Verifies CFA-agnostic diagnostics (no false GBRG zipper/magenta) and zero black holes.
        let w = 128usize;
        let h = 128usize;
        let black = 256.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let make_frame = |gain_to_ref: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sub = (y % 2) * 2 + (x % 2);
                    // Diagonal white stroke across the center
                    let dist = ((x as f32) - (y as f32)).abs();
                    let in_stroke = dist <= 10.0 && (24..104).contains(&y);
                    let tex = 0.08 + 0.06 * ((((x / 6) + (y / 6)) & 1) as f32);
                    // GBRG: sub 0=Gb, sub 1=B, sub 2=R, sub 3=Gr
                    let lin = if in_stroke {
                        match sub {
                            0 | 3 => 8.0,        // Gb/Gr
                            1 => 8.0 * 0.51,     // B
                            _ => 8.0 * 0.60,     // R
                        }
                    } else {
                        // Dark red signboard background (R much brighter than G/B)
                        match sub {
                            2 => 0.30 + tex,     // R
                            0 | 3 => 0.06 + tex * 0.3, // Gb/Gr
                            _ => 0.04 + tex * 0.2,     // B
                        }
                    };
                    let norm = (lin / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = (black + norm * span).round();
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let res = merge_bayer_burst_in_memory(&[make_frame(1.0), make_frame(64.0)], 6.0);
        assert_eq!(
            res.highlight_black_hole_px, 0,
            "GBRG white signboard must have 0 black holes"
        );
        assert!(
            res.highlight_zipper_score < 0.08,
            "CFA-agnostic diagnostics on GBRG must report low |Gb-Gr| zipper (<0.08), got {:.4}",
            res.highlight_zipper_score
        );
        assert_eq!(
            res.highlight_magenta_cells, 0,
            "CFA-agnostic diagnostics on neutral GBRG white signboard must report 0 magenta cells, got {}",
            res.highlight_magenta_cells
        );
    }

    #[test]
    fn round113_night_shadow_smooth_denoise_and_signed_f16_no_purple_bias() {
        // High-ISO night scene with a dim shadow band (lin=0.014) adjacent to a near-black
        // shadow band (lin=0.002) across tile boundaries, plus a small midtone anchor.
        // Verifies:
        // 1) Near-black shadow tiles do not hard-drop conf and jump back to single-frame noise.
        // 2) Signed f16 encoding (-0.08..65000) preserves zero-mean read noise without
        //    half-normal positive bias (which AWB amplifies into purple shadow cast).
        let w = 256usize;
        let h = 256usize;
        let black = 256.0_f32;
        let white = 4095.0_f32;
        let span = white - black;

        let make_frame = |exp_prod: f32, seed_init: u64| -> RawBurstFrame {
            let mut seed = seed_init;
            let mut next_gauss = || -> f32 {
                // Sum of 6 uniforms -> approx N(0, 1)
                let mut acc = 0.0_f32;
                for _ in 0..6 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let u = ((seed >> 32) as f32) / (u32::MAX as f32);
                    acc += u - 0.5;
                }
                acc * 1.4142135
            };
            let gain = exp_prod / 100.0;
            let sigma_lin = 0.018_f32;
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let true_lin = if y < 64 && x < 64 {
                        // Small textured anchor for global alignment
                        0.12 + 0.06 * ((((x / 6) + (y / 6)) & 1) as f32)
                    } else if y < 140 {
                        // Dim foliage shadow
                        0.014
                    } else {
                        // Near-black deep shadow
                        0.002
                    };
                    let noisy = true_lin * gain + next_gauss() * sigma_lin;
                    let dn = (black + noisy * span).clamp(0.0, white);
                    data[y * w + x] = dn.round();
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: exp_prod,
            }
        };

        let frames = vec![
            make_frame(100.0, 101),
            make_frame(100.0, 202),
            make_frame(100.0, 303),
            make_frame(200.0, 404), // +1 EV night frame (ISO-capped handheld)
        ];

        let res = merge_bayer_burst_in_memory(&frames, 3.0);
        assert!(res.merged_frames >= 3, "night frames should merge, got {}", res.merged_frames);

        // Measure noise std in dim band (y=80..124, x=80..240) and deep dark band (y=164..240, x=80..240)
        let measure_band = |y0: usize, y1: usize, true_v: f32| -> (f32, f32) {
            let mut sum = 0.0_f64;
            let mut sq = 0.0_f64;
            let mut n = 0usize;
            for y in y0..y1 {
                for x in 80..240 {
                    // Round-trip through Round 113 signed f16 encoding
                    let enc = f32_to_f16_bits(res.linear_bayer[y * w + x].clamp(-0.08, 65000.0));
                    let dec = f16_bits_to_f32(enc);
                    sum += dec as f64;
                    let d = (dec - true_v) as f64;
                    sq += d * d;
                    n += 1;
                }
            }
            let mean = (sum / n as f64) as f32;
            let rmse = (sq / n as f64).sqrt() as f32;
            (mean, rmse)
        };

        let (dim_mean, dim_rmse) = measure_band(80, 124, 0.014);
        let (dark_mean, dark_rmse) = measure_band(164, 240, 0.002);

        // Deep dark RMSE must stay close to dim RMSE (no abrupt jump back to single-frame 0.018 noise)
        assert!(
            dark_rmse < 0.012,
            "deep dark shadow should stay strongly denoised (RMSE < 0.012 vs single-frame 0.018), got dark_rmse={dark_rmse:.5}, dim_rmse={dim_rmse:.5}"
        );
        assert!(
            dark_rmse < dim_rmse * 1.45,
            "no sharp noise-intensity jump between dim and deep dark shadow: dark_rmse={dark_rmse:.5}, dim_rmse={dim_rmse:.5}"
        );
        // Zero-mean signed f16 must not introduce positive half-normal bias (> +0.004)
        assert!(
            (dark_mean - 0.002).abs() < 0.003,
            "deep dark shadow mean must remain unbiased (~0.002, no half-normal purple lift), got {dark_mean:.5} (dim_mean={dim_mean:.5})"
        );
    }

    #[test]
    fn round113_atomic_merge_failure_preserves_intact_single_frame_base_dng() {
        let dir = std::env::temp_dir().join(format!(
            "pm_round113_atomic_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let base_path = dir.join("base.dng");
        let bad_alt = dir.join("bad_alt.pmraw");

        let w = 64usize;
        let h = 64usize;
        let px = vec![512_u16; w * h];
        write_minimal_uncompressed_rggb_dng(&base_path, w, h, &px, 64, 4095);
        let orig_bytes = fs::read(&base_path).expect("read original base DNG");

        // Write a corrupted/truncated secondary frame so merge cannot fuse >1 frame
        fs::write(&bad_alt, b"CORRUPTED_PMRAW_DATA").expect("write bad alt");

        // In-place merge (out_dng_path == base_path), matching real camera pipeline
        let inputs = [base_path.as_path(), bad_alt.as_path()];
        let report = merge_raw_dng_burst_with_exposures(&inputs, None, &base_path, 3.0);
        assert!(!report.ok || report.merged_frames <= 1, "corrupted alt frame must not report multi-frame success");

        let after_bytes = fs::read(&base_path).expect("base DNG must still exist");
        assert_eq!(
            orig_bytes, after_bytes,
            "failed in-place merge must preserve original single-frame base DNG byte-for-byte"
        );

        // Verify no leftover .pmtmp files remain
        let leftover_tmp: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".pmtmp."))
            .collect();
        assert!(leftover_tmp.is_empty(), "must not leave .pmtmp files behind: {leftover_tmp:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round117_dng14_float32_camera_raw_compliance_and_stripped_footer() {
        let dir = std::env::temp_dir().join(format!(
            "photon_r117_dng14_f32_{}_{}",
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

        let make_pixels = |gain: f32| -> Vec<u16> {
            let mut px = vec![0u16; w * h];
            for y in 0..h {
                for x in 0..w {
                    let dx = x as f32 - 128.0;
                    let dy = y as f32 - 128.0;
                    let r2 = dx * dx + dy * dy;
                    let true_lin = if r2 < 24.0 * 24.0 {
                        8.0 // +3 EV bright HDR core
                    } else if y < 64 && x < 64 {
                        0.18 + 0.08 * ((((x / 8) + (y / 8)) & 1) as f32)
                    } else {
                        0.18 // Mid-gray reference field
                    };
                    let dn = (black + true_lin * gain * span).clamp(0.0, white);
                    px[y * w + x] = dn.round() as u16;
                }
            }
            px
        };

        let p0 = dir.join("base.dng");
        let p1 = dir.join("alt0.pmraw");
        let p2 = dir.join("under4.pmraw");
        let out_dng = dir.join("merged_r117.dng");

        write_minimal_uncompressed_rggb_dng(&p0, w, h, &make_pixels(1.0), 64, 4095);
        write_pmraw_burst_frame(&p1, w, h, [0, 1, 1, 2], [black; 4], [white; 4], 1.0, &make_pixels(1.0)).unwrap();
        write_pmraw_burst_frame(&p2, w, h, [0, 1, 1, 2], [black; 4], [white; 4], 1.0 / 16.0, &make_pixels(1.0 / 16.0)).unwrap();

        let report = merge_raw_dng_burst_with_exposures(
            &[p0.as_path(), p1.as_path(), p2.as_path()],
            Some(&[1.0, 1.0, 1.0 / 16.0]),
            &out_dng,
            4.0,
        );
        assert!(report.ok, "merge failed: {:?}", report.error);
        assert_eq!(report.dng_white_level, 1, "DNG 1.4 float32 WhiteLevel must be 1");
        assert!((report.dng_baseline_exposure - report.headroom_stops).abs() < 0.01);

        // Verify dead 16-bit strip was compacted (file size ~ w*h*4 + RGB8 preview + small header, NOT w*h*6)
        let bytes = fs::read(&out_dng).unwrap();
        let preview_budget = (w / 2) * (h / 2) * 3;
        assert!(
            bytes.len() < w * h * 4 + preview_budget + 4096,
            "dead 16-bit strip must be reclaimed: file len={} vs expected ~{}",
            bytes.len(),
            w * h * 4 + preview_budget
        );

        let le = &bytes[0..2] == b"II";
        let ifd0_off = read_u32_e(&bytes, 4, le) as usize;
        let (entries, _) = parse_tiff_ifd_entries(&bytes, ifd0_off, le).unwrap();

        for pair in entries.windows(2) {
            assert!(pair[0].0 < pair[1].0, "IFD0 tags not strictly sorted: 0x{:04X} >= 0x{:04X}", pair[0].0, pair[1].0);
        }

        let find_u32_in = |list: &[(u16, [u8; 12])], tag: u16| -> Option<u32> {
            list.iter().find(|(t, _)| *t == tag).map(|(_, raw)| {
                let typ = read_u16_e(raw, 2, le);
                if typ == 3 { read_u16_e(raw, 8, le) as u32 } else { read_u32_e(raw, 8, le) }
            })
        };
        let find_b4 = |tag: u16| -> Option<[u8; 4]> {
            entries.iter().find(|(t, _)| *t == tag).map(|(_, raw)| [raw[8], raw[9], raw[10], raw[11]])
        };

        // IFD0 carries the 8-bit RGB preview + DNG version/exposure + SubIFDs pointer
        assert_eq!(find_u32_in(&entries, 0x00FE), Some(1), "IFD0 must be reduced-res preview");
        assert_eq!(find_u32_in(&entries, 0x0106), Some(2), "IFD0 preview must be RGB");
        assert_eq!(find_b4(0xC612), Some([1, 4, 0, 0]), "DNGVersion must be >= 1.4.0.0");
        assert_eq!(find_b4(0xC613), Some([1, 4, 0, 0]), "DNGBackwardVersion must be 1.4.0.0");
        let sub_ifd_off = find_u32_in(&entries, 0x014A).expect("SubIFDs tag must exist") as usize;
        let (sub_entries, _) = parse_tiff_ifd_entries(&bytes, sub_ifd_off, le).unwrap();
        for pair in sub_entries.windows(2) {
            assert!(pair[0].0 < pair[1].0, "SubIFD tags not strictly sorted: 0x{:04X} >= 0x{:04X}", pair[0].0, pair[1].0);
        }

        assert_eq!(find_u32_in(&sub_entries, 0x0153), Some(3), "SampleFormat must be 3 (IEEEFP)");
        assert_eq!(find_u32_in(&sub_entries, 0x0102), Some(32), "BitsPerSample must be 32");
        assert_eq!(find_u32_in(&sub_entries, 0x0103), Some(1), "Compression must be 1 (uncompressed)");
        assert_eq!(find_u32_in(&sub_entries, 0x0117), Some((w * h * 4) as u32), "StripByteCounts must be w*h*4");
        assert_eq!(find_u32_in(&sub_entries, 0xC61A), Some(0), "BlackLevel must be 0");
        assert_eq!(find_u32_in(&sub_entries, 0xC61D), Some(1), "WhiteLevel must be 1 (Adobe DNG 1.4 float standard)");

        let be_ev = entries
            .iter()
            .find(|(t, _)| *t == 0xC62A)
            .and_then(|(_, raw)| read_srational_from_ifd_entry(&bytes, raw, le))
            .expect("BaselineExposure tag must exist");
        assert!((be_ev - report.headroom_stops).abs() < 0.01);

        // Simulate Adobe Photoshop 2026 Camera Raw / dng_sdk decode:
        // raw_f32 in [0.0, 1.0] (WhiteLevel=1.0), scene_lin = raw_f32 * 2^BaselineExposure
        let strip_off = find_u32_in(&sub_entries, 0x0111).unwrap() as usize;
        let read_acr_lin = |y: usize, x: usize| -> f32 {
            let off = strip_off + (y * w + x) * 4;
            let raw_f = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            assert!(raw_f <= 1.0 + 1e-6, "Adobe DNG 1.4 float pixel must be normalized <= 1.0, got {raw_f}");
            raw_f * 2.0_f32.powf(be_ev)
        };
        let mid_gray = read_acr_lin(200, 200);
        let hdr_core = read_acr_lin(128, 128);
        assert!((mid_gray - 0.18).abs() < 0.005, "Camera Raw mid-gray expected ~0.18, got {mid_gray}");
        assert!((hdr_core - 8.0).abs() < 0.25, "Camera Raw +3 EV core expected ~8.0, got {hdr_core}");

        // Strip PMHDRv3 footer and verify Photon Meteor's fast decoder STILL recovers exact exposure via BaselineExposure!
        let stripped_path = dir.join("stripped_no_footer.dng");
        fs::write(&stripped_path, &bytes[..bytes.len() - 16]).unwrap();
        assert!(read_pm_hdr_format(&stripped_path).is_none());
        let meta = probe_uncompressed_dng_meta(&stripped_path).expect("stripped f32 DNG must probe cleanly");
        assert!(meta.is_float32, "must detect SampleFormat=3 BitsPerSample=32 without footer");
        assert_eq!(meta.black, [0.0; 4]);
        assert_eq!(meta.white, [1.0; 4]);
        assert!((meta.baseline_exposure.unwrap_or(0.0) - be_ev).abs() < 0.01);
        let decoded = try_decode_uncompressed_dng_fast(&stripped_path, Some(1.0)).expect("stripped f32 DNG must decode");
        match decoded.data {
            CompactRawData::F32(v) => {
                assert!((v[200 * w + 200] - 0.18).abs() < 0.005);
                assert!((v[128 * w + 128] - 8.0).abs() < 0.25);
            }
            CompactRawData::U16(_) => panic!("stripped DNG 1.4 float32 must decode as F32"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round117_dng14_float32_subifd_with_tail_exif_compaction_and_24ev_precision() {
        let dir = std::env::temp_dir().join(format!(
            "photon_r117_dng14_subifd_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let w = 64_usize;
        let h = 64_usize;
        // Simulate Android DngCreator + ensureDngExifMetadataInPlace layout:
        // [Header 8B] [SubIFD] [Old 16-bit RAW strip (8192 B)] [Tail: EXIF ASCII + ExifIFD + BaselineExposure + IFD0]
        let mut dng = Vec::<u8>::new();
        dng.extend_from_slice(b"II");
        dng.extend_from_slice(&42_u16.to_le_bytes());
        dng.extend_from_slice(&0_u32.to_le_bytes()); // IFD0 offset patched at end

        let subifd_off = 16_u32;
        while dng.len() < subifd_off as usize { dng.push(0); }
        let old_strip_off = 256_u32;
        let mut sub_entries = vec![
            (0x0100_u16, make_tiff_ifd_entry(0x0100, 4, 1, w as u32, true)),
            (0x0101, make_tiff_ifd_entry(0x0101, 4, 1, h as u32, true)),
            (0x0102, make_tiff_ifd_entry(0x0102, 3, 1, 16, true)),
            (0x0103, make_tiff_ifd_entry(0x0103, 3, 1, 1, true)),
            (0x0106, make_tiff_ifd_entry(0x0106, 3, 1, 32803, true)),
            (0x0111, make_tiff_ifd_entry(0x0111, 4, 1, old_strip_off, true)),
            (0x0115, make_tiff_ifd_entry(0x0115, 3, 1, 1, true)),
            (0x0117, make_tiff_ifd_entry(0x0117, 4, 1, (w * h * 2) as u32, true)),
            (0x828E, make_tiff_byte4_entry(0x828E, [0, 1, 1, 2], true)),
            (0xC61A, make_tiff_ifd_entry(0xC61A, 4, 1, 64, true)),
            (0xC61D, make_tiff_ifd_entry(0xC61D, 4, 1, 1023, true)),
        ];
        sub_entries.sort_by_key(|(t, _)| *t);
        dng.extend_from_slice(&(sub_entries.len() as u16).to_le_bytes());
        for (_, e) in &sub_entries { dng.extend_from_slice(e); }
        dng.extend_from_slice(&0_u32.to_le_bytes());
        while dng.len() < old_strip_off as usize { dng.push(0); }
        dng.resize(old_strip_off as usize + w * h * 2, 0x11); // Old 8192B 16-bit strip

        // Append tail metadata AFTER old strip (mimics ensureDngExifMetadataInPlace)
        let make_off = dng.len() as u32;
        dng.extend_from_slice(b"PhotonTest\0\0");
        let be_off = dng.len() as u32;
        dng.extend_from_slice(&500_i32.to_le_bytes()); // orig +0.5 EV
        dng.extend_from_slice(&1000_i32.to_le_bytes());
        let ifd0_off = dng.len() as u32;
        let mut ifd0_entries = vec![
            (0x010F_u16, make_tiff_ifd_entry(0x010F, 2, 11, make_off, true)),
            (0x014A, make_tiff_ifd_entry(0x014A, 4, 1, subifd_off, true)),
            (0xC612, make_tiff_byte4_entry(0xC612, [1, 1, 0, 0], true)),
            (0xC62A, make_tiff_ifd_entry(0xC62A, 10, 1, be_off, true)),
        ];
        ifd0_entries.sort_by_key(|(t, _)| *t);
        dng.extend_from_slice(&(ifd0_entries.len() as u16).to_le_bytes());
        for (_, e) in &ifd0_entries { dng.extend_from_slice(e); }
        dng.extend_from_slice(&0_u32.to_le_bytes());
        write_u32_e(&mut dng, 4, ifd0_off, true);

        // Build 24+ EV test signal: -14 EV shadow (2^-14) + 0 EV mid-gray (0.18) + +10 EV sun (1024.0)
        let mut lin = vec![0.18_f32; w * h];
        lin[0] = 2.0_f32.powi(-14); // -14 EV deep shadow
        lin[1] = 1024.0_f32;        // +10 EV highlight

        let (wl_out, be_out) = write_float32_hdr_dng(&mut dng, w, h, &lin, 10.0)
            .expect("write_float32_hdr_dng must succeed on SubIFD + tail EXIF");
        assert_eq!(wl_out, 1);
        assert!((be_out - 10.5).abs() < 0.01, "expected orig +0.5 + 10.0 = +10.5 EV, got {be_out}");

        // Verify dead 8192B 16-bit strip was compacted!
        assert!(
            dng.len() < w * h * 4 + 2048,
            "tail compaction must reclaim dead 16-bit strip: len={} vs f32 strip {}",
            dng.len(),
            w * h * 4
        );

        let p = dir.join("subifd_24ev_r117.dng");
        fs::write(&p, &dng).unwrap();
        let meta = probe_uncompressed_dng_meta(&p).expect("rebuilt SubIFD f32 DNG must probe cleanly");
        assert!(meta.is_float32);
        assert_eq!(meta.make.as_deref(), Some("PhotonTest"), "tail ASCII Make tag must survive compaction");
        assert_eq!(meta.black, [0.0; 4]);
        assert_eq!(meta.white, [1.0; 4]);
        assert!((meta.baseline_exposure.unwrap_or(0.0) - 10.5).abs() < 0.01);

        // Verify full 23-bit f32 precision at both -14 EV and +10 EV (relative error < 1e-6)
        let raw_f32 = read_uncompressed_dng_pixels_f32(&p, &meta).unwrap();
        let scale = 2.0_f32.powf(10.0);
        let shadow_rec = raw_f32[0] * scale;
        let sun_rec = raw_f32[1] * scale;
        let gray_rec = raw_f32[2] * scale;
        assert!((shadow_rec - lin[0]).abs() / lin[0] < 1e-6, "-14 EV shadow precision lost: got {shadow_rec} vs {}", lin[0]);
        assert!((sun_rec - lin[1]).abs() / lin[1] < 1e-6, "+10 EV highlight precision lost: got {sun_rec} vs {}", lin[1]);
        assert!((gray_rec - 0.18).abs() < 1e-6, "mid-gray precision lost: got {gray_rec}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round118_dark_mode_tilted_white_text_plus4ev_merge_and_demosaic_is_zipper_free() {
        // Simulates a dark-mode computer screen with tilted white text (not clipped in 0-EV,
        // ~0.18-0.36 raw ADU) coexisting with a bright +4EV lamp, captured with:
        // - 0-EV ref + 2 subpixel-shifted 0-EV frames
        // - +4 EV shadow-boost frame (where the white text saturates to 1.0, especially G!)
        // - -4 EV highlight frame (for the lamp)
        // Verifies merged + demosaiced white text edges have low false-color / zippering.
        let w = 128_usize;
        let h = 128_usize;
        let wb = [2.0_f32, 1.0, 1.85, 1.0]; // Typical sensor WB (G ~2x brighter than R/B in raw)
        let inv_wb = [1.0 / wb[0], 1.0 / wb[1], 1.0 / wb[2]];
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = 1023.0 - 64.0;

        // Synthesize continuous scene intensity at (fx, fy) in neutral WB-balanced units:
        // - dark-mode background = 0.008
        // - tilted white text strokes (slope 0.25, width ~2.2px) = 0.32 (unclipped in 0-EV!)
        // - bright lamp circle at top-right = 8.0 (+3 EV above 0-EV clip)
        let scene_val = |fx: f32, fy: f32| -> f32 {
            let mut v = 0.008_f32;
            // Tilted text-like bars across center (y in 24..96, x in 16..96)
            if fx > 16.0 && fx < 96.0 && fy > 24.0 && fy < 96.0 {
                let u = fx * 0.9659 + fy * 0.2588; // ~15 deg tilt
                let t = -fx * 0.2588 + fy * 0.9659;
                let d1 = (t - 42.0).abs();
                let d2 = (t - 58.0).abs();
                let d3 = (u - 56.0).abs();
                let stroke = ((1.2 - d1) / 0.6).clamp(0.0, 1.0)
                    .max(((1.2 - d2) / 0.6).clamp(0.0, 1.0))
                    .max(if t > 38.0 && t < 64.0 { ((1.2 - d3) / 0.6).clamp(0.0, 1.0) } else { 0.0 });
                v += stroke * 0.32;
            }
            // Bright room lamp at (110, 18)
            let dx = fx - 110.0;
            let dy = fy - 18.0;
            if dx * dx + dy * dy < 64.0 {
                v = 8.0;
            }
            v
        };

        let render_frame = |exp_scale: f32, sx: f32, sy: f32| -> RawBurstFrame {
            let mut raw = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let ch = match (y % 2, x % 2) {
                        (0, 0) => 0, // R
                        (0, 1) | (1, 0) => 1, // G
                        _ => 2, // B
                    };
                    // Convert neutral scene luminance to raw sensor ADU (before WB)
                    let raw_norm = (scene_val(x as f32 + sx, y as f32 + sy) * inv_wb[ch] * exp_scale)
                        .clamp(0.0, 1.0);
                    raw[y * w + x] = black[0] + raw_norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data: raw,
                black,
                white,
                exposure_product: exp_scale,
            }
        };

        let frames = vec![
            render_frame(1.0, 0.0, 0.0),      // 0-EV reference
            render_frame(1.0, 0.6, 0.4),      // 0-EV subpixel-shifted handheld frame 1
            render_frame(1.0, -0.5, 0.3),     // 0-EV subpixel-shifted handheld frame 2
            render_frame(16.0, 0.35, -0.45),  // +4 EV shadow bracket (white text clips hard!)
            render_frame(0.0625, -0.2, 0.25), // -4 EV highlight bracket (recovers lamp)
        ];

        let res = merge_bayer_burst_in_memory(&frames, 4.0);
        let cfa = rawler::CFA::new("RGGB");
        let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_dw, _dh, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &res.linear_bayer,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [1.0; 4],
            wb,
            &identity,
        );

        // Measure max & mean chroma error along the tilted white text region (x in 20..92, y in 28..92)
        let mut max_chroma_err = 0.0_f32;
        let mut sum_chroma_err = 0.0_f32;
        let mut text_edge_cnt = 0_usize;
        let mut peak_text_g = 0.0_f32;
        for y in 28..92 {
            for x in 20..92 {
                let p = rgb[y * w + x];
                if p[1] > peak_text_g {
                    peak_text_g = p[1];
                }
                if p[1] > 0.03 {
                    let spread = (p[0] - p[1]).abs().max((p[2] - p[1]).abs());
                    if spread > max_chroma_err {
                        max_chroma_err = spread;
                    }
                    sum_chroma_err += spread;
                    text_edge_cnt += 1;
                }
            }
        }
        let mean_chroma_err = sum_chroma_err / (text_edge_cnt.max(1) as f32);
        // Verify single-frame merge does not punch hot-pixel holes into < 0.85 midtone white text
        let ref_norm: Vec<f32> = frames[0].data.iter().map(|&v| (v - black[0]) / span).collect();
        let single_res = merge_bayer_burst_in_memory(&frames[0..1], 4.0);
        let mut single_max_diff = 0.0_f32;
        for y in 28..92 {
            for x in 20..92 {
                if ref_norm[y * w + x] > 0.03 {
                    let d = (single_res.linear_bayer[y * w + x] - ref_norm[y * w + x]).abs();
                    if d > single_max_diff {
                        single_max_diff = d;
                    }
                }
            }
        }
        assert!(
            single_max_diff < 1e-5,
            "hot-pixel suppressor must not punch holes in midtone tilted white text: max_diff={single_max_diff:.5}"
        );
        assert!(
            peak_text_g > 0.24,
            "tilted white text sharpness must be preserved, got peak_text_g={peak_text_g:.4}"
        );
        assert!(
            max_chroma_err < 0.08 && mean_chroma_err < 0.018,
            "dark-mode tilted white text must be free of false-color blocks/zipper: max={max_chroma_err:.4}, mean={mean_chroma_err:.4}"
        );
        // Verify bright lamp highlight was also recovered (> 3.0 in merged linear Bayer)
        let lamp_lin = res.linear_bayer[18 * w + 111]; // G pixel inside lamp circle
        assert!(
            lamp_lin > 3.0,
            "bright lamp highlight must still be recovered: got {lamp_lin:.3}"
        );
    }


    #[test]
    fn round163_static_and_moving_highlight_no_black_outline_or_rainbow_blocks() {
        let w = 160_usize;
        let h = 160_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        // Realistic sensor WB: G is ~1.9x stronger than R/B in raw DN, so G clips first.
        let raw_wb_inv = [0.55_f32, 1.0_f32, 1.0_f32, 0.52_f32];
        let wb = [1.0 / 0.55, 1.0, 1.0 / 0.52, 1.0];

        let make_frame = |exp: f32, sub_dx: f32, sub_dy: f32, move_dx: f32, seed: u64| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            let mut rng = seed;
            for y in 0..h {
                for x in 0..w {
                    let sub = (y & 1) * 2 + (x & 1);
                    let fx = x as f32 - sub_dx;
                    let fy = y as f32 - sub_dy;
                    // Static night headlight at (52, 52): steep core (6.0) + soft glow (0.18) on dark 0.02 bg
                    let d_lamp = ((fx - 52.0).powi(2) + (fy - 52.0).powi(2)).sqrt();
                    let mut scene = 0.02_f32;
                    if d_lamp < 8.5 {
                        scene = 6.0;
                    } else if d_lamp < 16.0 {
                        let t = (d_lamp - 8.5) / 7.5;
                        scene = 0.02 + 0.30 * (1.0 - t) * (1.0 - t);
                    }
                    // Moving bright neutral object near (112, 108) shifted by move_dx across 0EV frames
                    let d_mov = ((fx - (112.0 + move_dx)).powi(2) + (fy - 108.0).powi(2)).sqrt();
                    if d_mov < 10.0 {
                        scene = scene.max(0.75);
                    }
                    // High-contrast alignment grid in corners so alignment locks cleanly
                    if (x < 24 || x > w - 24) && ((x / 4 + y / 4) % 2 == 0) {
                        scene = scene.max(0.25);
                    }
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let n = (((rng >> 40) as f32 / ((1_u32 << 24) as f32)) - 0.5) * 0.006;
                    let raw_norm = (scene * exp * raw_wb_inv[sub] + n).clamp(0.0, 1.0);
                    data[y * w + x] = black[sub] + raw_norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp,
            }
        };

        let frames = vec![
            make_frame(1.0, 0.0, 0.0, 0.0, 101),       // 0EV ref
            make_frame(1.0, 0.35, -0.25, 10.0, 202),   // 0EV alt1 (subpixel shift + moving object)
            make_frame(1.0, -0.30, 0.40, 18.0, 303),   // 0EV alt2
            make_frame(0.125, 0.25, 0.25, 0.0, 404),   // -3EV
            make_frame(0.015625, -0.20, 0.15, 0.0, 505), // -6EV
        ];

        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        let cfa = rawler::CFA::new("RGGB");
        let identity = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_, _, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &res.linear_bayer,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            [0.0; 4],
            [1.0; 4],
            wb,
            &identity,
        );

        // 1. Static headlight core recovered (> 3.0)
        let core_g = res.linear_bayer[52 * w + 53];
        assert!(core_g > 3.0, "headlight core must be recovered, got {core_g:.3}");

        // 2. Zero 1px black-outline undershoot around static headlight perimeter (r in 7.5..12.5)
        let mut min_rim_bayer = f32::INFINITY;
        for y in 36..68 {
            for x in 36..68 {
                let d = (((x as f32) - 52.0).powi(2) + ((y as f32) - 52.0).powi(2)).sqrt();
                if (7.5..=12.5).contains(&d) {
                    let v = res.linear_bayer[y * w + x];
                    if v < min_rim_bayer {
                        min_rim_bayer = v;
                    }
                }
            }
        }
        assert!(
            min_rim_bayer >= -1e-4,
            "static headlight rim must not undershoot into black outline: min_rim_bayer={min_rim_bayer:.5}"
        );

        // 3. Zero rainbow ring in outer halo (r in 10.5..24.0) & zero 16x16 rainbow blocks on moving object
        let mut max_halo_chroma = 0.0_f32;
        for y in 28..76 {
            for x in 28..76 {
                let d = (((x as f32) - 52.0).powi(2) + ((y as f32) - 52.0).powi(2)).sqrt();
                if (10.5..=24.0).contains(&d) {
                    let p = rgb[y * w + x];
                    let spread = (p[0] - p[1]).abs().max((p[2] - p[1]).abs());
                    if spread > max_halo_chroma {
                        max_halo_chroma = spread;
                    }
                }
            }
        }
        assert!(
            max_halo_chroma < 0.08,
            "static headlight halo must not exhibit rainbow chromatic rings: max_halo_chroma={max_halo_chroma:.4}"
        );

        let mut max_mov_chroma = 0.0_f32;
        for y in 92..126 {
            for x in 96..144 {
                let p = rgb[y * w + x];
                let spread = (p[0] - p[1]).abs().max((p[2] - p[1]).abs());
                if spread > max_mov_chroma {
                    max_mov_chroma = spread;
                }
            }
        }
        let single_res = merge_bayer_burst_in_memory(&frames[0..1], 8.0);
        let (_, _, single_rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &single_res.linear_bayer, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity,
        );
        let mut single_mov_chroma = 0.0_f32;
        let mut max_mov_chroma_delta = 0.0_f32;
        for y in 92..126 {
            for x in 96..144 {
                let p = rgb[y * w + x];
                let sp = single_rgb[y * w + x];
                let spread = (p[0] - p[1]).abs().max((p[2] - p[1]).abs());
                let s_spread = (sp[0] - sp[1]).abs().max((sp[2] - sp[1]).abs());
                single_mov_chroma = single_mov_chroma.max(s_spread);
                max_mov_chroma_delta = max_mov_chroma_delta.max(spread - s_spread);
            }
        }
        assert!(
            max_mov_chroma_delta < 0.05,
            "moving bright object must not add 16x16 magenta/cyan monster blocks over single-frame baseline: merged={max_mov_chroma:.4}, single={single_mov_chroma:.4}, delta={max_mov_chroma_delta:.4}"
        );
    }
    #[test]
    fn round166_mid_ev_bloom_rim_avoids_saturated_shelf_and_dark_dip_at_8ev_and_12ev() {
        // Reproduces PM_20261219_232348_683.pmdng:
        // On a steep GBRG white lamp where shallower -EV frames bloom slightly wider than
        // deeper -EV frames (at both 0/-4/-8 EV and 0/-4/-8/-12 EV multi-tier brackets),
        // floor_consist must let the clean unsaturated deeper -EV frame take over smoothly
        // without locking a saturated mid-EV shelf or punching a non-monotonic dark groove.
        let w = 160usize;
        let h = 160usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = white[0] - black[0];
        let wb = [1.535_f32, 1.0, 2.381]; // R, G, B (GBRG: 0=Gb, 1=B, 2=R, 3=Gr)

        let make_frame = |gain_to_ref: f32, bloom_radius_boost: f32, core_peak: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sub = (y % 2) * 2 + (x % 2);
                    let bg = 0.08 + 0.03 * ((x as f32 * 0.21).sin() * (y as f32 * 0.17).cos()).abs();
                    let dy = (y as f32 - 80.0) / (18.0 + bloom_radius_boost);
                    let dx = (x as f32 - 80.0) / (30.0 + bloom_radius_boost);
                    let r = (dx * dx + dy * dy).sqrt();
                    let lamp = if r <= 1.0 {
                        core_peak
                    } else {
                        let d = r - 1.0;
                        // Steep optical PSF cliff (~2x per pixel near rim)
                        core_peak * (-d * 10.5).exp()
                    };
                    let ch_scale = match sub {
                        0 | 3 => 1.0,          // Gb, Gr
                        1 => 1.0 / wb[2],      // B
                        _ => 1.0 / wb[0],      // R
                    };
                    let lin = (bg + lamp) * ch_scale;
                    let norm = (lin / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black[sub] + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        // Case A: 8-EV bracket (0 / -4 / -8 EV) with -4 EV blooming +2.2px wider than -8 EV
        let frames_8ev = vec![
            make_frame(1.0, 3.0, 320.0),
            make_frame(16.0, 2.2, 320.0),
            make_frame(256.0, 0.0, 320.0),
        ];
        let res8 = merge_bayer_burst_in_memory(&frames_8ev, 8.0);
        // Walk vertically from outer halo (y=46) into top core (y=66) at x=80:
        // must rise monotonically without a >15% dark dip or pinned 15.95-16.05 shelf with Gr/Gb split.
        let mut prev_g = 0.0_f32;
        let mut shelf_split_cells = 0usize;
        for cy in 23..33 {
            let y = cy * 2;
            let gb = res8.linear_bayer[y * w + 80];
            let gr = res8.linear_bayer[(y + 1) * w + 81];
            let g_avg = 0.5 * (gb + gr);
            assert!(
                g_avg >= prev_g * 0.72,
                "8-EV lamp rim must not dip non-monotonically at y={y}: prev={prev_g:.2}, cur={g_avg:.2} (gb={gb:.2}, gr={gr:.2})"
            );
            prev_g = g_avg;
            if (14.5..=16.5).contains(&gb.max(gr)) {
                let ratio = gr / gb.max(1e-4);
                if !(0.80..=1.25).contains(&ratio) && (gb - gr).abs() > 2.0 {
                    shelf_split_cells += 1;
                }
            }
        }
        assert_eq!(
            shelf_split_cells, 0,
            "8-EV lamp rim must have zero Gr/Gb-split -4EV shelf cells, got {shelf_split_cells}"
        );

        // Case B: 12-EV multi-tier bracket (0 / -4 / -8 / -12 EV) with -4 EV & -8 EV blooming wider
        let frames_12ev = vec![
            make_frame(1.0, 3.5, 4500.0),
            make_frame(16.0, 2.5, 4500.0),
            make_frame(256.0, 1.8, 4500.0),
            make_frame(4096.0, 0.0, 4500.0),
        ];
        let res12 = merge_bayer_burst_in_memory(&frames_12ev, 12.0);
        let mut prev_g12 = 0.0_f32;
        for cy in 20..33 {
            let y = cy * 2;
            let gb = res12.linear_bayer[y * w + 80];
            let gr = res12.linear_bayer[(y + 1) * w + 81];
            let g_avg = 0.5 * (gb + gr);
            assert!(
                g_avg >= prev_g12 * 0.82,
                "12-EV multi-tier lamp rim must not dip non-monotonically at y={y}: prev={prev_g12:.2}, cur={g_avg:.2}"
            );
            prev_g12 = g_avg;
        }
        let core_g12 = res12.linear_bayer[80 * w + 80];
        assert!(
            core_g12 >= 3500.0,
            "12-EV core must preserve >8EV highlight headroom (>=3500), got {core_g12:.1}"
        );
    }

    #[test]
    fn round166_pass_b2_mid_ev_fallback_next_to_steep_cliff_has_no_gr_gb_zebra_or_dipole() {
        // Forces a -4 EV (16x) fallback ring (where -8 EV is dark/PWM-off on the outer shelf)
        // directly adjacent to a steep 2x-per-pixel -8 EV cliff in GBRG layout.
        // Pass B2 must reject steep-cliff neighbors and never stamp Gr!=Gb zebra stripes
        // or Cyan/Orange dipoles onto the flat mid-EV fallback cells.
        let w = 128usize;
        let h = 128usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = white[0] - black[0];
        let wb = [1.535_f32, 1.0, 2.381];

        let make_frame = |gain_to_ref: f32, is_deep: bool| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sub = (y % 2) * 2 + (x % 2);
                    let bg = 0.06 + 0.025 * ((x as f32 * 0.23).sin() * (y as f32 * 0.19).cos()).abs();
                    // Horizontal lamp band: core at y in [44..84], steep cliff at y in [38..44] & [84..90]
                    // Outer -4EV-saturated shelf at y in [90..98] where deep -8EV drops to PWM-off (0.05)
                    let lamp = if (44..=84).contains(&y) && (32..=96).contains(&x) {
                        240.0
                    } else if (85..=89).contains(&y) && (32..=96).contains(&x) {
                        // Steep 2x-per-pixel vertical cliff: 160 -> 80 -> 40 -> 20 -> 10
                        240.0 * 0.5_f32.powi((y - 84) as i32)
                    } else if (90..=98).contains(&y) && (32..=96).contains(&x) {
                        if is_deep { 0.2 } else { 22.0 }
                    } else {
                        0.0
                    };
                    let ch_scale = match sub {
                        0 | 3 => 1.0,     // Gb, Gr
                        1 => 1.0 / wb[2], // B
                        _ => 1.0 / wb[0], // R
                    };
                    let lin = (bg + lamp) * ch_scale;
                    let norm = (lin / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black[sub] + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0 / gain_to_ref,
            }
        };

        let frames = vec![
            make_frame(1.0, false),
            make_frame(16.0, false),
            make_frame(256.0, true),
        ];
        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        // Check the forced -4EV fallback shelf at y=92..96, x=56..72:
        // Gb and Gr must remain tightly balanced (zero Pass B2 cliff-copied zebra stripes!)
        let mut max_gr_gb_dev = 0.0_f32;
        for cy in 46..48 {
            let y = cy * 2;
            for cx in 28..36 {
                let x = cx * 2;
                let gb = res.linear_bayer[y * w + x];
                let gr = res.linear_bayer[(y + 1) * w + (x + 1)];
                if gb.max(gr) >= 12.0 {
                    let dev = (gr / gb.max(1e-4) - 1.0).abs();
                    if dev > max_gr_gb_dev {
                        max_gr_gb_dev = dev;
                    }
                }
            }
        }
        assert!(
            max_gr_gb_dev < 0.08,
            "Pass B2 mid-EV fallback next to steep cliff must not split Gr/Gb: max_dev={max_gr_gb_dev:.4}"
        );
    }


    #[test]
    fn round167_deep_minus_ev_night_lamp_alignment_locks_large_shift_at_8ev_and_12ev() {
        // Real-world PM_20261219_235511_528 regression:
        // Night scene where >98% of pixels are dark (0.03) and two small bright lamps occupy <2%
        // of the frame. Deep -EV (-8 EV / -12 EV) is shifted by (+10, -10) full-res px (+5, -5 half-res).
        // Highlight-focused coarse search + sparse-highlight affine filtering must lock onto the
        // true shift without being diluted to (0, 0) by the 98% dark background.
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];

        for &(hdr_stops, deep_gain, lamp_peak) in &[(8.0_f32, 256.0_f32, 160.0_f32), (12.0_f32, 4096.0_f32, 2400.0_f32)] {
            let sample = |y: f32, x: f32| -> f32 {
                // Two small bright lamps (~1.5% total area) on a dark 0.03 night ceiling
                let d1 = ((y - 96.0).powi(2) + (x - 96.0).powi(2)).sqrt();
                let d2 = ((y - 168.0).powi(2) + (x - 168.0).powi(2)).sqrt();
                let mut v = 0.03_f32;
                for d in [d1, d2] {
                    if d < 10.0 {
                        v = v.max(lamp_peak);
                    } else if d < 14.0 {
                        let t = (14.0 - d) / 4.0;
                        v = v.max(0.03 + t * t * 14.0);
                    }
                }
                v
            };

            let make_frame = |gain_to_ref: f32, sy_off: isize, sx_off: isize| -> RawBurstFrame {
                let mut data = vec![0.0_f32; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let sy = (y as isize - sy_off).clamp(0, h as isize - 1) as f32;
                        let sx = (x as isize - sx_off).clamp(0, w as isize - 1) as f32;
                        let raw_n = (sample(sy, sx) / gain_to_ref).clamp(0.0, 1.0);
                        data[y * w + x] = black[0] + raw_n * span;
                    }
                }
                RawBurstFrame {
                    width: w,
                    height: h,
                    data,
                    black,
                    white,
                    exposure_product: 1.0 / gain_to_ref,
                }
            };

            let frames = vec![
                make_frame(1.0, 0, 0),
                make_frame(16.0, 0, 0),
                make_frame(deep_gain, 10, -10),
            ];
            let res = merge_bayer_burst_in_memory(&frames, hdr_stops);
            assert_eq!(res.merged_frames, 3, "tier {hdr_stops}EV: all 3 frames must merge");
            // Lamp 1 center at (96, 96) must recover true deep-EV lamp peak (not misaligned dark/shelf)
            let core = res.linear_bayer[96 * w + 96];
            assert!(
                core > lamp_peak * 0.65,
                "tier {hdr_stops}EV: aligned lamp core must recover >{:.1}, got {core:.2}",
                lamp_peak * 0.65
            );
            // Opposite side (96+10, 96-10) = (106, 86) where unaligned lamp would have landed must stay dark!
            let ghost = res.linear_bayer[106 * w + 86];
            assert!(
                ghost < 1.5,
                "tier {hdr_stops}EV: unaligned lamp position must have zero ghost, got {ghost:.2}"
            );
        }
    }

    #[test]
    fn round168_chained_bridge_ev_alignment_locks_per_lamp_rotation_shear_at_8ev_and_12ev() {
        // Real-world PM_20261220_002033_238 regression:
        // 4 bright lamps across a 10-bit night scene where 0-EV clips to huge flat 1.0 blobs
        // (zero interior gradient), -4 EV captures crisp 2..15 lamp rims, and deep -EV (-8/-12 EV)
        // has a real vertical rotation/tilt shear (top lamps shifted -4px y, bottom lamps +4px y,
        // plus horizontal shift). Chained bridge-EV alignment (0 <- -4 <- -8 <- -12 EV) must lock
        // every lamp's local position cleanly without eccentric crescent drift.
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];

        let lamps: [(f32, f32); 4] = [
            (64.0, 64.0),
            (64.0, 192.0),
            (192.0, 64.0),
            (192.0, 192.0),
        ];

        for &(hdr_stops, ref tiers, lamp_peak) in &[
            (8.0_f32, vec![1.0_f32, 16.0, 256.0], 180.0_f32),
            (12.0_f32, vec![1.0_f32, 16.0, 256.0, 4096.0], 2800.0_f32),
        ] {
            let sample = |y: f32, x: f32| -> f32 {
                let mut v = 0.02_f32;
                for &(ly, lx) in &lamps {
                    let d = ((y - ly).powi(2) + (x - lx).powi(2)).sqrt();
                    if d < 10.0 {
                        v = v.max(lamp_peak);
                    } else if d < 22.0 {
                        // Crisp 2..15 rim visible in -4 EV, clipped flat 1.0 in 0-EV
                        let t = (22.0 - d) / 12.0;
                        v = v.max(0.02 + t * t * 18.0);
                    } else if d < 32.0 {
                        // Wide 0-EV bloom plateau (>1.0)
                        let t = (32.0 - d) / 10.0;
                        v = v.max(0.02 + t * 1.4);
                    }
                }
                v
            };

            let make_frame = |gain_to_ref: f32, apply_shear: bool| -> RawBurstFrame {
                let mut data = vec![0.0_f32; w * h];
                for y in 0..h {
                    for x in 0..w {
                        // Apply opposite-sign vertical tilt/rotation shear on deepest -EV
                        // (top lamps y=64 shift -4px, bottom lamps y=192 shift +4px, plus +4px x)
                        let (sy, sx) = if apply_shear {
                            let dy = ((y as f32 - 128.0) / 64.0) * 3.0;
                            let dx = 4.0_f32;
                            ((y as f32 - dy).clamp(0.0, (h - 1) as f32), (x as f32 - dx).clamp(0.0, (w - 1) as f32))
                        } else {
                            (y as f32, x as f32)
                        };
                        let raw_n = (sample(sy, sx) / gain_to_ref).clamp(0.0, 1.0);
                        // Quantize to realistic 10-bit ADU so 0-EV ceiling is drowned in deep -EV
                        let adu = (black[0] + raw_n * span).round();
                        data[y * w + x] = adu;
                    }
                }
                RawBurstFrame {
                    width: w,
                    height: h,
                    data,
                    black,
                    white,
                    exposure_product: 1.0 / gain_to_ref,
                }
            };

            let deepest = *tiers.last().unwrap();
            let frames: Vec<RawBurstFrame> = tiers
                .iter()
                .map(|&g| make_frame(g, (g - deepest).abs() < 1e-3))
                .collect();
            let res = merge_bayer_burst_in_memory(&frames, hdr_stops);
            assert_eq!(
                res.merged_frames,
                frames.len(),
                "tier {hdr_stops}EV: all {} frames must align and merge",
                frames.len()
            );

            // Every single one of the 4 sheared lamps must recover its true core at the exact
            // reference center and have zero shifted core ghost at the sheared offset!
            for &(ly, lx) in &lamps {
                let cy = ly as usize;
                let cx = lx as usize;
                let core = res.linear_bayer[cy * w + cx];
                assert!(
                    core > lamp_peak * 0.65,
                    "tier {hdr_stops}EV lamp ({cy},{cx}): bridged core must recover >{:.1}, got {core:.2}",
                    lamp_peak * 0.65
                );
                // Measure centroid of bright core (> lamp_peak * 0.35) around this lamp
                let mut sy_sum = 0.0_f64;
                let mut sx_sum = 0.0_f64;
                let mut cnt = 0_usize;
                for y in (cy - 20)..=(cy + 20) {
                    for x in (cx - 20)..=(cx + 20) {
                        if res.linear_bayer[y * w + x] > lamp_peak * 0.35 {
                            sy_sum += y as f64;
                            sx_sum += x as f64;
                            cnt += 1;
                        }
                    }
                }
                assert!(cnt >= 50, "tier {hdr_stops}EV lamp ({cy},{cx}) core too small: {cnt}");
                let err_y = (sy_sum / cnt as f64 - ly as f64).abs();
                let err_x = (sx_sum / cnt as f64 - lx as f64).abs();
                assert!(
                    err_y <= 1.5 && err_x <= 1.5,
                    "tier {hdr_stops}EV lamp ({cy},{cx}) centroid misaligned: err=({err_y:.2}y, {err_x:.2}x)"
                );
            }
        }
    }

    #[test]
    fn round168_bloomed_mid_ev_rim_hands_off_cleanly_without_grey_donut_or_purple() {
        // Real-world PM_20261220_002033_238 regression (GBRG, WB=[R=1.51, G=1.0, B=2.42]):
        // 1) Where -4 EV blooms to 16.0 while aligned -8 EV cleanly reads 6.0..14.0, floor_consist
        //    [0.15, 0.35] must hand off cleanly to -8 EV (NO giant 16.0 grey donut!).
        // 2) Where -8 EV is genuinely PWM-OFF dark (< 0.15x = 2.4), sat_floor=16.0 holds AND
        //    Pass B2 smooth outer-halo fallback neutralizes R_wb/B_wb (NO neon purple!).
        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let inv_r = 1.0 / 1.51_f32;
        let inv_b = 1.0 / 2.42_f32;

        // Case 1: Symmetric 2D circular lamp where -4 EV blooms +3px wider (clipping at 16.0)
        // while aligned -8 EV smoothly reads ~9.0..13.0 on the outer rim -> 80.0 in the core.
        let make_bloom_frame = |gain_to_ref: f32, is_deep: bool| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let ch_mult = match (y & 1, x & 1) {
                        (0, 0) | (1, 1) => 1.0_f32,
                        (0, 1) => inv_b,
                        _ => inv_r,
                    };
                    let d = ((y as f32 - 64.0).powi(2) + (x as f32 - 64.0).powi(2)).sqrt();
                    let luma = if d <= 16.0 {
                        80.0
                    } else if d <= 22.0 {
                        // -4 EV blooms to 24.0 (clips at 16.0), while -8 EV smoothly drops 14.0 -> 8.0
                        if is_deep { 14.0 - (d - 16.0) } else { 24.0 }
                    } else {
                        (0.40 + 4.0 * (-(d - 22.0) * 0.25).exp()).max(0.05)
                    };
                    let raw_n = ((luma * ch_mult) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + raw_n * span;
                }
            }
            RawBurstFrame { width: w, height: h, data, black, white, exposure_product: 1.0 / gain_to_ref }
        };
        let res_bloom = merge_bayer_burst_in_memory(
            &[make_bloom_frame(1.0, false), make_bloom_frame(16.0, false), make_bloom_frame(256.0, true)],
            8.0,
        );
        // At d=20 (y=44, x=64), -8 EV is 10.0 while -4 EV bloomed to 16.0: must hand off to ~10.0 (NO 16.0 grey donut!)
        let rim_g = res_bloom.linear_bayer[44 * w + 64];
        assert!(
            rim_g < 12.5 && rim_g > 7.5,
            "bloomed -4EV rim must hand off to clean -8EV (~10.0) without 16.0 grey donut, got {rim_g:.2}"
        );

        // Case 2: Genuine PWM-OFF dark gap (< 0.15x) next to steep cliff -> holds sat_floor=16.0
        // AND Pass B2 outer-halo fallback neutralizes R_wb/B_wb (zero neon purple).
        let make_pwm_frame = |gain_to_ref: f32, is_deep: bool| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let ch_mult = match (y & 1, x & 1) {
                        (0, 0) | (1, 1) => 1.0_f32,
                        (0, 1) => inv_b,
                        _ => inv_r,
                    };
                    let luma = if y < 50 {
                        0.60 + 0.01 * y as f32
                    } else if y < 56 {
                        if is_deep { 0.8_f32 } else { 32.0_f32 }
                    } else {
                        80.0_f32
                    };
                    let raw_n = ((luma * ch_mult) / gain_to_ref).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + raw_n * span;
                }
            }
            RawBurstFrame { width: w, height: h, data, black, white, exposure_product: 1.0 / gain_to_ref }
        };
        let res_pwm = merge_bayer_burst_in_memory(
            &[make_pwm_frame(1.0, false), make_pwm_frame(16.0, false), make_pwm_frame(256.0, true)],
            8.0,
        );
        let gb = res_pwm.linear_bayer[52 * w + 64];
        let b_raw = res_pwm.linear_bayer[52 * w + 65];
        let r_raw = res_pwm.linear_bayer[53 * w + 64];
        let gr = res_pwm.linear_bayer[53 * w + 65];
        assert!(gb >= 14.0, "genuine PWM-OFF must hold sat_floor, got gb={gb:.2}");
        let b_wb_ratio = (b_raw * 2.42) / gb.max(1e-4);
        let r_wb_ratio = (r_raw * 1.51) / gb.max(1e-4);
        assert!(
            b_wb_ratio < 1.35 && r_wb_ratio < 1.35,
            "Pass B2 outer-halo fallback must eliminate neon purple cast: B_wb/G={b_wb_ratio:.3}, R_wb/G={r_wb_ratio:.3}"
        );
        assert!((gr / gb.max(1e-4) - 1.0).abs() < 0.08, "Gr/Gb must remain balanced");
    }

    #[test]
    fn round170_blob_align_and_laplacian_fusion_eliminates_trench_crescent_and_purple_at_8ev_and_12ev() {
        // End-to-end Round 170 regression test modeling PM_20261220_122628_293.pmdng:
        // - GBRG Bayer CFA with real phone WB (R=1.573, G=1.0, B=2.255)
        // - 99% pitch-black ceiling with 2 isolated lamps:
        //   1) Center lamp (192, 256): stationary (0 px shift) with strong -4 EV optical bloom
        //      (where old per-pixel hard switching produced V-shaped black trenches + 16.0 rings).
        //   2) Corner lamp (84, 96): independent handheld roll/parallax shift (10 px in -4 EV,
        //      12 px in -8/-12 EV) relative to the stationary center lamp.
        // - Verifies BOTH 8 EV (0/-4/-8) and 12 EV (0/-4/-8/-12) scale-invariantly:
        //   * Zero V-shaped trench/ring bounce along 4 radial directions
        //   * Corner lamp locked with zero misaligned dark crescent
        //   * Neutral WB chromaticity (no purple/magenta rim) across the entire transition band
        //   * Pitch-dark ceiling remains clean (zero Laplacian halo bleed)
        let w = 512_usize;
        let h = 384_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let wb_r = 1.573_f32;
        let wb_b = 2.255_f32;
        let inv_r = 1.0 / wb_r;
        let inv_b = 1.0 / wb_b;

        for &(label, evs, true_peak) in &[
            ("8EV", &[0.0_f32, 4.0, 8.0][..], 160.0_f32),
            ("12EV", &[0.0_f32, 4.0, 8.0, 12.0][..], 1800.0_f32),
        ] {
            let make_frame = |stops: f32| -> RawBurstFrame {
                let gain = 2.0_f32.powf(stops);
                // Corner lamp shifts independently due to handheld roll/parallax
                let (c_dy, c_dx) = if stops < 1.0 {
                    (0.0_f32, 0.0_f32)
                } else if stops <= 5.0 {
                    (4.0_f32, 10.0_f32)
                } else {
                    (6.0_f32, 12.0_f32)
                };
                // Optical bloom is wider on shallower tiers (0 EV & -4 EV) than deep tiers (-8/-12 EV)
                let bloom_mult = if stops < 1.0 {
                    1.45_f32
                } else if stops <= 5.0 {
                    1.28_f32
                } else {
                    1.00_f32
                };

                let mut data = vec![0.0_f32; w * h];
                for y in 0..h {
                    for x in 0..w {
                        // GBRG: (0,0)=Gb, (0,1)=B, (1,0)=R, (1,1)=Gr
                        let ch_mult = match (y & 1, x & 1) {
                            (0, 0) | (1, 1) => 1.0_f32,
                            (0, 1) => inv_b,
                            _ => inv_r,
                        };
                        // Small neutral midtone patch at bottom-left so empirical gain calibration
                        // has an unsaturated neutral reference (like any real scene), while >98%
                        // of the frame remains pitch-black ceiling (0.015).
                        let bg = if (300..348).contains(&y) && (40..104).contains(&x) {
                            0.35_f32
                        } else {
                            0.015_f32
                        };

                        // Center lamp at (192, 256)
                        let dy1 = y as f32 - 192.0;
                        let dx1 = x as f32 - 256.0;
                        let r1 = (dy1 * dy1 + dx1 * dx1).sqrt();
                        let l1 = true_peak * (-(r1 / (6.8 * bloom_mult)).powi(2)).exp()
                            + 12.0 * (-(r1 / (13.0 * bloom_mult)).powi(2)).exp();

                        // Corner lamp at (84 + c_dy, 96 + c_dx)
                        let dy2 = y as f32 - (84.0 + c_dy);
                        let dx2 = x as f32 - (96.0 + c_dx);
                        let r2 = (dy2 * dy2 + dx2 * dx2).sqrt();
                        let l2 = true_peak * (-(r2 / (6.0 * bloom_mult)).powi(2)).exp()
                            + 10.0 * (-(r2 / (11.5 * bloom_mult)).powi(2)).exp();

                        let lin = (bg + l1 + l2) * ch_mult;
                        let norm = (lin / gain).clamp(0.0, 1.0);
                        data[y * w + x] = black[0] + norm * span;
                    }
                }
                RawBurstFrame {
                    width: w,
                    height: h,
                    data,
                    black,
                    white,
                    exposure_product: 1.0 / gain,
                }
            };

            let frames: Vec<RawBurstFrame> = evs.iter().map(|&s| make_frame(s)).collect();
            let res = merge_bayer_burst_in_memory(&frames, *evs.last().unwrap());

            // Check both lamps: center (192, 256) and shifted corner (84, 96)
            for &(lamp_name, cy, cx) in &[("center", 192_usize, 256_usize), ("corner", 84_usize, 96_usize)] {
                let peak_g = res.linear_bayer[cy * w + cx];
                assert!(
                    peak_g >= true_peak * 0.60,
                    "[{label}/{lamp_name}] peak G collapsed: got {peak_g:.2}, expected >= {:.2}",
                    true_peak * 0.60
                );

                // 1) Monotonicity check along 4 cardinal directions (no V-shaped trench + bright ring bounce)
                for &(dy_step, dx_step, dir_name) in &[
                    (0_isize, 2_isize, "right"),
                    (0_isize, -2_isize, "left"),
                    (2_isize, 0_isize, "down"),
                    (-2_isize, 0_isize, "up"),
                ] {
                    let mut prof = Vec::new();
                    for k in 0..=14_isize {
                        let py = (cy as isize + dy_step * k) as usize;
                        let px = (cx as isize + dx_step * k) as usize;
                        // Average Gb and Gr in the 2x2 GBRG cell
                        let gb = res.linear_bayer[py * w + px];
                        let gr = res.linear_bayer[(py + 1) * w + (px + 1)];
                        prof.push(0.5 * (gb + gr));
                    }
                    // Detect any V-shaped trench: a dip followed by a >15% rebound while still bright
                    for i in 1..(prof.len() - 1) {
                        if prof[i] > 0.35 && prof[i] < prof[i - 1] && prof[i + 1] > prof[i] * 1.15 {
                            panic!(
                                "[{label}/{lamp_name}/{dir_name}] V-shaped black trench detected at step {i}: {:.2} -> {:.2} -> {:.2}",
                                prof[i - 1], prof[i], prof[i + 1]
                            );
                        }
                    }
                }

                // 2) WB neutrality check across the entire highlight transition zone (no purple/magenta rim),
                // comparing R and B against 4-neighbor co-located Green (eliminating 0.7 px Bayer offset on steep Gaussians).
                let mut worst_r_wb = 1.0_f32;
                let mut worst_b_wb = 1.0_f32;
                for y in ((cy - 22)..=(cy + 22)).step_by(2) {
                    for x in ((cx - 22)..=(cx + 22)).step_by(2) {
                        let b_raw = res.linear_bayer[y * w + x + 1];
                        let g_at_b = (res.linear_bayer[y * w + x].max(1e-6)
                            * res.linear_bayer[y * w + x + 2].max(1e-6)
                            * res.linear_bayer[(y - 1) * w + x + 1].max(1e-6)
                            * res.linear_bayer[(y + 1) * w + x + 1].max(1e-6))
                            .powf(0.25);
                        let r_raw = res.linear_bayer[(y + 1) * w + x];
                        let g_at_r = (res.linear_bayer[y * w + x].max(1e-6)
                            * res.linear_bayer[(y + 2) * w + x].max(1e-6)
                            * res.linear_bayer[(y + 1) * w + x - 1].max(1e-6)
                            * res.linear_bayer[(y + 1) * w + x + 1].max(1e-6))
                            .powf(0.25);
                        if g_at_r >= 0.8 && g_at_r <= true_peak * 0.5 {
                            let r_ratio = (r_raw * wb_r) / g_at_r;
                            if (r_ratio - 1.0).abs() > (worst_r_wb - 1.0).abs() {
                                worst_r_wb = r_ratio;
                            }
                        }
                        if g_at_b >= 0.8 && g_at_b <= true_peak * 0.5 {
                            let b_ratio = (b_raw * wb_b) / g_at_b;
                            if (b_ratio - 1.0).abs() > (worst_b_wb - 1.0).abs() {
                                worst_b_wb = b_ratio;
                            }
                        }
                    }
                }
                assert!(
                    (0.75..=1.28).contains(&worst_r_wb) && (0.75..=1.28).contains(&worst_b_wb),
                    "[{label}/{lamp_name}] purple/color fringe in transition zone: worst R_wb/G={worst_r_wb:.3}, B_wb/G={worst_b_wb:.3}"
                );
            }

            // 3) Pitch-dark ceiling far from lamps must remain clean (no Laplacian halo bleed)
            let dark_g = res.linear_bayer[300 * w + 400];
            assert!(
                dark_g < 0.05,
                "[{label}] dark ceiling lifted unexpectedly: got {dark_g:.4}"
            );
        }
    }

    /// Round 171 Fix 1 regression: 2x2 Bayer-coupled Catmull-Rom with steep-cliff negative-lobe
    /// damping must keep WB-scaled R/G and B/G strictly neutral on a 25x lamp cliff under
    /// sub-pixel shift, with zero G holes or magenta edge bands.
    #[test]
    fn test_r171_coupled_catmull_rom_no_magenta_edge_band() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let wb_r = 1.623_f32;
        let wb_b = 2.068_f32;

        // Build a synthetic 3-tier burst (0 EV, -4 EV, -8 EV) with a very steep 25x lamp cliff
        // (1.5 -> 250.0 over ~2 full-res px) and a fractional sub-pixel shift (dy=0.70, dx=0.90
        // full-res = 0.35, 0.45 half-res) on the -8 EV frame so Catmull-Rom fractional sampling
        // is exercised directly at the cliff foot.
        let make_frame = |ev: f32, shift_y: f32, shift_x: f32| -> RawBurstFrame {
            let gain = 2.0_f32.powf(ev);
            let mut data = vec![black[0]; w * h];
            for y in 0..h {
                for x in 0..w {
                    // GBRG: (0,0)=Gb, (0,1)=B, (1,0)=R, (1,1)=Gr
                    let ch_mult = match (y & 1, x & 1) {
                        (0, 1) => 1.0 / wb_b,
                        (1, 0) => 1.0 / wb_r,
                        _ => 1.0,
                    };
                    let fy = y as f32 + shift_y;
                    let fx = x as f32 + shift_x;
                    // Textured dark background block far from lamp so Stage 1 has a clean reference
                    let bg = if (20..68).contains(&y) && (20..84).contains(&x) {
                        0.30_f32
                    } else {
                        0.02_f32
                    };
                    let dy = fy - 128.0;
                    let dx = fx - 128.0;
                    let r = (dy * dy + dx * dx).sqrt();
                    // Steep 25x lamp cliff at radius ~14 full-res px + smooth outer halo
                    let core = 240.0 / (1.0 + ((r - 14.0) * 1.45).exp());
                    let halo = 2.2 * (-(r / 24.0).powi(2)).exp();
                    let lin = (bg + core + halo) * ch_mult;
                    let norm = (lin / gain).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0 / gain,
            }
        };

        // Direct unit check on sample_cell_catmull_rom_coupled at fractional shift (0.35, 0.45)
        // on a y-invariant 25x vertical cliff (exact co-located ground truth for Gb vs R and Gr vs B).
        let mut cliff_data = vec![black[0]; w * h];
        for y in 0..h {
            for x in 0..w {
                let ch_mult = match (y & 1, x & 1) {
                    (0, 1) => 1.0 / wb_b,
                    (1, 0) => 1.0 / wb_r,
                    _ => 1.0,
                };
                let lin = (2.0 + 240.0 / (1.0 + ((128.0 - x as f32) * 1.35).exp())) * ch_mult;
                cliff_data[y * w + x] = black[0] + (lin / 256.0).clamp(0.0, 1.0) * span;
            }
        }
        let view_m8 = FastRawWindow::from_slices(
            FastRawData::F32(&cliff_data),
            w,
            0,
            h,
            black,
            white,
        );
        let mut worst_r_ratio = 1.0_f32;
        let mut worst_b_ratio = 1.0_f32;
        for hx in 54..74_usize {
            let vns = view_m8
                .sample_cell_catmull_rom_coupled(
                    64.35,
                    hx as f32 + 0.45,
                    h / 2,
                    w / 2,
                    h,
                    w,
                )
                .expect("valid sample");
            let gb = vns[0] * 256.0;
            let b_wb = vns[1] * 256.0 * wb_b;
            let r_wb = vns[2] * 256.0 * wb_r;
            let gr = vns[3] * 256.0;
            if (3.0..=60.0).contains(&gb) {
                let rr = r_wb / gb.max(1e-4);
                let br = b_wb / gr.max(1e-4);
                if (rr - 1.0).abs() > (worst_r_ratio - 1.0).abs() {
                    worst_r_ratio = rr;
                }
                if (br - 1.0).abs() > (worst_b_ratio - 1.0).abs() {
                    worst_b_ratio = br;
                }
            }
        }
        assert!(
            (0.98..=1.02).contains(&worst_r_ratio) && (0.98..=1.02).contains(&worst_b_ratio),
            "coupled Catmull-Rom split channels on steep cliff: R_wb/Gb={worst_r_ratio:.3}, B_wb/Gr={worst_b_ratio:.3}"
        );

        // Full 3-tier merge check with sub-pixel shifted -8 EV frame
        let frames = vec![
            make_frame(0.0, 0.0, 0.0),
            make_frame(4.0, 0.0, 0.0),
            make_frame(8.0, 0.70, 0.90),
        ];
        let res = merge_bayer_burst_in_memory(&frames, 8.0);
        let mut edge_magenta = 0_usize;
        for y in (104..152).step_by(2) {
            for x in (104..152).step_by(2) {
                let gb = res.linear_bayer[y * w + x];
                let b_wb = res.linear_bayer[y * w + x + 1] * wb_b;
                let r_wb = res.linear_bayer[(y + 1) * w + x] * wb_r;
                let gr = res.linear_bayer[(y + 1) * w + x + 1];
                let g_at_r = (gb.max(1e-5)
                    * res.linear_bayer[(y + 2) * w + x].max(1e-5)
                    * res.linear_bayer[(y + 1) * w + x - 1].max(1e-5)
                    * gr.max(1e-5))
                .powf(0.25);
                let g_at_b = (gb.max(1e-5)
                    * res.linear_bayer[y * w + x + 2].max(1e-5)
                    * res.linear_bayer[(y - 1) * w + x + 1].max(1e-5)
                    * gr.max(1e-5))
                .powf(0.25);
                if (2.5..=60.0).contains(&g_at_r) && (2.5..=60.0).contains(&g_at_b) {
                    if r_wb / g_at_r > 1.35 && b_wb / g_at_b > 1.35 {
                        edge_magenta += 1;
                    }
                }
            }
        }
        assert_eq!(
            edge_magenta, 0,
            "steep cliff produced {edge_magenta} magenta edge pixels"
        );
    }

    /// Round 171 Fix 2 regression: zero-clamped B read noise in -8 EV must never leak into the
    /// outer halo (G = 0.4..2.5) as pure-yellow speckles, while monochromatic red highlights
    /// (R = 120, G = 20, B = 0) must still recover cleanly.
    #[test]
    fn test_r171_halo_blue_noise_no_yellow_speckles() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let wb_r = 1.623_f32;
        let wb_b = 2.068_f32;

        let make_frame = |ev: f32, inject_b_noise: bool| -> RawBurstFrame {
            let gain = 2.0_f32.powf(ev);
            let mut data = vec![black[0]; w * h];
            for y in 0..h {
                for x in 0..w {
                    let is_b = (y & 1) == 0 && (x & 1) == 1;
                    let is_r = (y & 1) == 1 && (x & 1) == 0;
                    let ch_mult = if is_b {
                        1.0 / wb_b
                    } else if is_r {
                        1.0 / wb_r
                    } else {
                        1.0
                    };
                    let bg = 0.02_f32;
                    // Lamp 1 at (128, 88): white lamp with broad halo (G = 0.4..2.5)
                    let dy1 = y as f32 - 128.0;
                    let dx1 = x as f32 - 88.0;
                    let r1 = (dy1 * dy1 + dx1 * dx1).sqrt();
                    let l1 = (200.0 * (-(r1 / 6.0).powi(2)).exp()
                        + 2.4 * (-(r1 / 18.0).powi(2)).exp())
                        * ch_mult;

                    // Lamp 2 at (128, 176): pure red monochromatic taillight (B = 0)
                    let dy2 = y as f32 - 128.0;
                    let dx2 = x as f32 - 176.0;
                    let r2 = (dy2 * dy2 + dx2 * dx2).sqrt();
                    let l2_base = 120.0 * (-(r2 / 5.5).powi(2)).exp();
                    let l2 = if is_r {
                        l2_base
                    } else if is_b {
                        0.0
                    } else {
                        l2_base * 0.16
                    };

                    let mut norm = ((bg + l1 + l2) / gain).clamp(0.0, 1.0);
                    // Inject zero-clamped B read-noise holes in -8 EV outer halo around Lamp 1
                    if inject_b_noise && is_b && r1 > 10.0 && r1 < 26.0 && ((y + x) % 4 == 1) {
                        norm = 0.0;
                    }
                    data[y * w + x] = black[0] + norm * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: 1.0 / gain,
            }
        };

        let frames = vec![
            make_frame(0.0, false),
            make_frame(4.0, false),
            make_frame(8.0, true),
        ];
        let res = merge_bayer_burst_in_memory(&frames, 8.0);

        // 1) Outer halo of white Lamp 1 (G in [0.4, 2.5]): zero B-channel yellow speckles
        let mut b_holes = 0_usize;
        let mut worst_b_ratio = 1.0_f32;
        for y in (102..154).step_by(2) {
            for x in (62..114).step_by(2) {
                let gb = res.linear_bayer[y * w + x];
                let gr = res.linear_bayer[(y + 1) * w + x + 1];
                let g = 0.5 * (gb + gr);
                if (0.4..=2.5).contains(&g) {
                    let b_wb = res.linear_bayer[y * w + x + 1] * wb_b;
                    let ratio = b_wb / g;
                    if ratio < worst_b_ratio {
                        worst_b_ratio = ratio;
                    }
                    if ratio < 0.78 {
                        b_holes += 1;
                    }
                }
            }
        }
        assert_eq!(
            b_holes, 0,
            "outer halo leaked {b_holes} B-channel yellow speckles (worst B_wb/G={worst_b_ratio:.3})"
        );

        // 2) Pure-red monochromatic Lamp 2 peak must still recover cleanly (not blocked by wsnr_min)
        let red_peak = res.linear_bayer[129 * w + 176];
        assert!(
            red_peak >= 80.0,
            "monochromatic red highlight was rejected by wsnr_min: got R={red_peak:.2}"
        );
    }

    #[test]
    fn round191_unified_noise_profile_and_rolling_shutter_helpers() {
        let extra = HdrBurstExtraMeta {
            noise_profiles: Some(vec![
                None,
                Some(vec![[1e-4, 4e-6], [1e-4, 9e-6], [1e-4, 4e-6], [1e-4, 4e-6]]),
            ]),
            rolling_shutter_skew_ns: Some(vec![Some(8_000_000), Some(22_000_000)]),
            ..Default::default()
        };
        let mut fallback_called = false;
        let std1 = resolve_alt_noise_std(Some(&extra), 1, 4.0, || {
            fallback_called = true;
            0.123
        });
        assert!(!fallback_called, "NoiseProfile must bypass redundant full-frame fallback scan");
        assert!((std1 - 0.003).abs() < 1e-5, "unexpected std1={std1}");

        let std0 = resolve_alt_noise_std(Some(&extra), 0, 4.0, || 0.05);
        assert!((std0 - 0.05).abs() < 1e-6);

        let mut confs_fast = vec![0.5_f32, 1.0];
        apply_rolling_shutter_confidence_gate(&mut confs_fast, Some(&extra), 0);
        assert_eq!(confs_fast, vec![0.5, 1.0]);

        let mut confs_slow = vec![0.5_f32, 1.0];
        apply_rolling_shutter_confidence_gate(&mut confs_slow, Some(&extra), 1);
        assert!((confs_slow[0] - 0.44).abs() < 1e-6);
        assert_eq!(confs_slow[1], 1.0);
    }

    #[test]
    fn round199_moving_fur_tile_mismatch_no_rectangular_patch() {
        // Simulate a 256x256 daylight scene with a static textured brick background
        // and a central 80x80 moving cat-fur patch (high-frequency warm/white stripes)
        // that shifts by (10, 8) Bayer pixels in alt frames 1..3.
        let w = 256_usize;
        let h = 256_usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let denom = white - black;

        let make_frame = |seed: u64, fur_dy: isize, fur_dx: isize| -> RawBurstFrame {
            let mut rng = seed;
            let mut next_g = || -> f32 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)).clamp(1e-6, 1.0);
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (rng >> 33) as f32 / (u32::MAX as f32 / 2.0);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * 0.012
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    // Static textured background (brick grid)
                    let mortar = (y % 24 < 3) || ((x + (y / 24) * 16) % 32 < 3);
                    let mut r = if mortar { 0.34_f32 } else { 0.42 };
                    let mut g = if mortar { 0.32 } else { 0.24 };
                    let mut b = if mortar { 0.30 } else { 0.18 };

                    // Moving fur region centered around (128, 128)
                    let fy = y as isize - fur_dy;
                    let fx = x as isize - fur_dx;
                    if (88..168).contains(&fy) && (88..168).contains(&fx) {
                        // High-frequency repeating fur strands
                        let strand = ((fx as f32 * 0.75 + fy as f32 * 0.22).sin() * 0.5 + 0.5)
                            * ((fy as f32 * 0.45).cos() * 0.5 + 0.5);
                        r = 0.22 + 0.44 * strand;
                        g = 0.16 + 0.30 * strand;
                        b = 0.10 + 0.20 * strand;
                    }
                    let ch = match (y % 2, x % 2) {
                        (0, 0) => r,
                        (0, 1) | (1, 0) => g,
                        _ => b,
                    };
                    let v = (ch + next_g()).clamp(0.0, 1.0);
                    data[y * w + x] = black + v * denom;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: 1.0,
            }
        };

        let frames = vec![
            make_frame(101, 0, 0),
            make_frame(202, 10, 8),
            make_frame(303, 10, 8),
            make_frame(404, 10, 8),
        ];
        let merged = merge_bayer_burst_in_memory(&frames, 1.0);

        // 1. Static background corner (16..72, 16..72) must still denoise vs ref
        let mut bg_ref_sq = 0.0_f64;
        let mut bg_mrg_sq = 0.0_f64;
        let mut bg_cnt = 0_usize;
        for y in 16..72 {
            for x in 16..72 {
                let mortar = (y % 24 < 3) || ((x + (y / 24) * 16) % 32 < 3);
                let clean = match (y % 2, x % 2) {
                    (0, 0) => if mortar { 0.34_f32 } else { 0.42 },
                    (0, 1) | (1, 0) => if mortar { 0.32 } else { 0.24 },
                    _ => if mortar { 0.30 } else { 0.18 },
                };
                let rv = (frames[0].data[y * w + x] - black) / denom;
                let mv = merged.linear_bayer[y * w + x];
                bg_ref_sq += ((rv - clean) as f64).powi(2);
                bg_mrg_sq += ((mv - clean) as f64).powi(2);
                bg_cnt += 1;
            }
        }
        let bg_ref_rmse = (bg_ref_sq / bg_cnt as f64).sqrt();
        let bg_mrg_rmse = (bg_mrg_sq / bg_cnt as f64).sqrt();
        assert!(
            bg_mrg_rmse < bg_ref_rmse * 0.78,
            "static background must stay denoised: merged={bg_mrg_rmse:.5} vs ref={bg_ref_rmse:.5}"
        );

        // 2. Moving fur interior must reject misaligned frames and stay close to 0EV reference
        // with no hard tile-boundary rectangular patch discontinuity.
        let mut fur_diff_sq = 0.0_f64;
        let mut fur_cnt = 0_usize;
        for y in 96..160 {
            for x in 96..160 {
                let rv = (frames[0].data[y * w + x] - black) / denom;
                let mv = merged.linear_bayer[y * w + x];
                fur_diff_sq += ((mv - rv) as f64).powi(2);
                fur_cnt += 1;
            }
        }
        let fur_rmse = (fur_diff_sq / fur_cnt as f64).sqrt();
        assert!(
            fur_rmse < 0.032,
            "moving fur must fall back cleanly to 0EV without ghosting/patch seams: fur_rmse={fur_rmse:.5}"
        );
    }

    #[test]
    fn round199_high_contrast_moving_edge_no_bayer_cfa_confetti() {
        // High-contrast neutral black-vs-white moving boundary (cat fur / bright mat)
        // with 0EV + -2EV + -4EV brackets shifted by 4 Bayer pixels along the moving object.
        let w = 192_usize;
        let h = 192_usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let denom = white - black;

        let make_frame = |exp_scale: f32, edge_shift_x: isize| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    // Static alignment checkerboard on top strip (y < 48)
                    let val = if y < 48 {
                        if ((x / 8) + (y / 8)) % 2 == 0 { 0.45_f32 } else { 0.15 }
                    } else if (64..160).contains(&y) {
                        // Neutral moving high-contrast fur/mat boundary
                        let ex = 96 + edge_shift_x;
                        if (x as isize) < ex {
                            0.06_f32
                        } else if (x as isize) < ex + 24 {
                            0.86_f32
                        } else {
                            1.35_f32
                        }
                    } else {
                        0.20_f32
                    };
                    let v = (val * exp_scale).clamp(0.0, 1.0);
                    data[y * w + x] = black + v * denom;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black: [black; 4],
                white: [white; 4],
                exposure_product: exp_scale,
            }
        };

        let frames = vec![
            make_frame(1.0, 0),
            make_frame(1.0, 0),
            make_frame(0.25, 4),   // -2 EV with 4px local motion
            make_frame(0.0625, 6), // -4 EV with 6px local motion
        ];
        let merged = merge_bayer_burst_in_memory(&frames, 4.0);

        // Along the neutral moving boundary (y in 80..144, x in 86..126),
        // R, G, B in every 2x2 Bayer cell must remain tightly neutral (zero rainbow CFA confetti).
        let mut max_chroma_err = 0.0_f32;
        for y in (80..144).step_by(2) {
            for x in (86..126).step_by(2) {
                let r = merged.linear_bayer[y * w + x];
                let gr = merged.linear_bayer[y * w + x + 1];
                let gb = merged.linear_bayer[(y + 1) * w + x];
                let b = merged.linear_bayer[(y + 1) * w + x + 1];
                let c_min = r.min(gr).min(gb).min(b);
                let c_max = r.max(gr).max(gb).max(b);
                let err = c_max - c_min;
                if err > max_chroma_err {
                    max_chroma_err = err;
                }
            }
        }
        assert!(
            max_chroma_err < 0.08,
            "neutral moving high-contrast boundary must have zero rainbow CFA confetti: max_chroma_err={max_chroma_err:.4}"
        );
    }

    #[test]
    fn round199_highlight_blob_shift_feathers_without_box_seam() {
        let align = TileAlignment {
            tiles_x: 2,
            tiles_y: 2,
            tile_size: 32,
            shifts: vec![(0, 0); 4],
            shifts_f: vec![(0.0, 0.0); 4],
            confidences: vec![1.0; 4],
            tile_errs: vec![0.0; 4],
            is_info_flags: vec![true; 4],
            residual_nonrigid: vec![0.0; 4],
            aligned_ratio: 1.0,
            good_info_tiles: 4,
            highlight_zone_ratio: 0.25,
            shadow_zone_ratio: 0.0,
            shadow_info_tiles: 0,
            highlight_silhouette_overlap: 1.0,
            blob_shifts: vec![HighlightBlobShift {
                y0: 20,
                x0: 20,
                y1: 44,
                x1: 44,
                dy: 0.0,
                dx: 8.0,
                conf: 1.0,
            }],
        };
        let mut prev_dx = align.sample_shift_with_blobs(32.0, 8.0, 0.0, 0.0, 1.0).1;
        let mut max_step = 0.0_f32;
        for sx in 9..=32 {
            let (_, dx, _) = align.sample_shift_with_blobs(32.0, sx as f32, 0.0, 0.0, 1.0);
            let step = (dx - prev_dx).abs();
            if step > max_step {
                max_step = step;
            }
            prev_dx = dx;
        }
        assert!(
            max_step <= 1.6,
            "HighlightBlobShift feathering across 8px margin must be smooth without a box seam: max_step={max_step:.3}"
        );
    }

    #[test]
    fn round210_rotating_neutral_spoked_wheel_no_ghost_and_static_bg_denoises() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let cx = 128.0_f32;
        let cy = 128.0_f32;
        let r_wheel = 46.0_f32;

        let wheel_val = |x: f32, y: f32, angle_rad: f32| -> f32 {
            let dx = x - cx;
            let dy = y - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r < r_wheel {
                if r < 8.0 {
                    return 0.52;
                }
                let theta = dy.atan2(dx) - angle_rad;
                // 8 sharp neutral achromatic spokes
                let s = (theta * 4.0).sin().abs();
                if s < 0.22 {
                    0.58
                } else {
                    0.06
                }
            } else if r < r_wheel + 3.0 {
                0.42
            } else {
                // Static textured + flat surround (stays unclipped in +2EV 4x bracket)
                if x < 64.0 && y < 64.0 {
                    0.12
                } else {
                    0.14 + 0.05 * (x * 0.14).sin() * (y * 0.13).cos()
                }
            }
        };

        let make_frame = |exp_scale: f32, angles: &[f32], noise_std: f32, seed: u64| -> RawBurstFrame {
            let mut rng = seed;
            let mut next_g = || -> f32 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)).clamp(1e-6, 1.0);
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (rng >> 33) as f32 / (u32::MAX as f32 / 2.0);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * noise_std
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let mut sum = 0.0_f32;
                    for &ang in angles {
                        sum += wheel_val(x as f32, y as f32, ang);
                    }
                    let scene = sum / (angles.len() as f32);
                    let v = (scene * exp_scale + next_g()).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + v * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp_scale,
            }
        };

        let deg = std::f32::consts::PI / 180.0;
        let f0 = make_frame(1.0, &[0.0], 0.018, 101);
        let f1 = make_frame(1.0, &[20.0 * deg], 0.018, 202);
        let f2 = make_frame(1.0, &[28.0 * deg], 0.018, 255);
        // +2 EV with angular motion blur spanning 14..26 deg
        let f_plus = make_frame(4.0, &[14.0 * deg, 18.0 * deg, 22.0 * deg, 26.0 * deg], 0.018, 303);
        let f_minus = make_frame(0.125, &[24.0 * deg], 0.012, 404);

        let merged = merge_bayer_burst_in_memory(&[f0.clone(), f1, f2, f_plus, f_minus], 4.0);
        assert!(merged.merged_frames >= 3, "static surround must keep frames merged: {}", merged.merged_frames);

        // 1) Static flat background (x in 12..52, y in 12..52) must still denoise strongly
        let mut ref_var = 0.0_f32;
        let mut mrg_var = 0.0_f32;
        let mut bg_cnt = 0_usize;
        for y in 12..52 {
            for x in 12..52 {
                let rv = (f0.data[y * w + x] - black[0]) / span;
                let mv = merged.linear_bayer[y * w + x];
                ref_var += (rv - 0.12).powi(2);
                mrg_var += (mv - 0.12).powi(2);
                bg_cnt += 1;
            }
        }
        let ref_std = (ref_var / bg_cnt as f32).sqrt();
        let mrg_std = (mrg_var / bg_cnt as f32).sqrt();
        assert!(
            mrg_std < ref_std * 0.78,
            "static background must preserve multi-frame denoise: merged={mrg_std:.5} vs ref={ref_std:.5}"
        );

        // 2) Swept interior sector where alt spokes (+20 deg) land on dark ref gaps (0.06)
        let mut ghost_sum = 0.0_f32;
        let mut ghost_cnt = 0_usize;
        let mut ghost_max = 0.0_f32;
        for y in 86..170 {
            for x in 86..170 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let r = (dx * dx + dy * dy).sqrt();
                if r > 14.0 && r < 40.0 {
                    let ref_clean = wheel_val(x as f32, y as f32, 0.0);
                    let alt_clean = wheel_val(x as f32, y as f32, 20.0 * deg);
                    if ref_clean < 0.10 && alt_clean > 0.40 {
                        let mv = merged.linear_bayer[y * w + x];
                        let excess = (mv - 0.06).max(0.0);
                        ghost_sum += excess;
                        ghost_cnt += 1;
                        if excess > ghost_max {
                            ghost_max = excess;
                        }
                    }
                }
            }
        }
        assert!(ghost_cnt > 50);
        let ghost_mean = ghost_sum / ghost_cnt as f32;
        assert!(
            ghost_mean < 0.045,
            "rotating neutral spoked wheel must not leave translucent ghost spoke: mean_excess={ghost_mean:.4}, max={ghost_max:.4}"
        );
    }

    #[test]
    fn round210_rotating_bright_fan_blade_across_ev_brackets_no_swept_ghost() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let cx = 128.0_f32;
        let cy = 128.0_f32;

        let fan_val = |x: f32, y: f32, angle_rad: f32| -> f32 {
            let dx = x - cx;
            let dy = y - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r < 48.0 {
                if r < 9.0 {
                    return 0.45;
                }
                let theta = dy.atan2(dx) - angle_rad;
                // 3 bright high-contrast blades (3.2 linear, clipping 0EV) over dark 0.08 housing
                let s = (theta * 1.5).sin().abs();
                if s < 0.28 {
                    3.2
                } else {
                    0.08
                }
            } else {
                0.24 + 0.09 * (x * 0.15).cos() * (y * 0.14).sin()
            }
        };

        let make_frame = |exp_scale: f32, angle_rad: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let v = (fan_val(x as f32, y as f32, angle_rad) * exp_scale).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + v * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp_scale,
            }
        };

        let deg = std::f32::consts::PI / 180.0;
        let frames = vec![
            make_frame(1.0, 0.0),
            make_frame(1.0, 26.0 * deg),
            make_frame(4.0, 26.0 * deg),
            make_frame(0.125, 26.0 * deg),
        ];
        let merged = merge_bayer_burst_in_memory(&frames, 4.0);

        let mut swept_sum = 0.0_f32;
        let mut swept_max = 0.0_f32;
        let mut swept_cnt = 0_usize;
        for y in 82..174 {
            for x in 82..174 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let r = (dx * dx + dy * dy).sqrt();
                if r > 15.0 && r < 42.0 {
                    let r_clean = fan_val(x as f32, y as f32, 0.0);
                    let a_clean = fan_val(x as f32, y as f32, 26.0 * deg);
                    if r_clean < 0.12 && a_clean > 2.0 {
                        let mv = merged.linear_bayer[y * w + x];
                        let excess = (mv - 0.08).max(0.0);
                        swept_sum += excess;
                        swept_cnt += 1;
                        if excess > swept_max {
                            swept_max = excess;
                        }
                    }
                }
            }
        }
        assert!(swept_cnt > 80);
        let swept_mean = swept_sum / swept_cnt as f32;
        assert!(
            swept_mean < 0.06,
            "rotating bright fan blade must not ghost across 0EV/+EV/-EV swept sector: mean_excess={swept_mean:.4}, max={swept_max:.4}"
        );
    }

    #[test]
    fn round210_dark_low_luma_rotating_disk_catches_sub_010_blind_spot() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let cx = 128.0_f32;
        let cy = 128.0_f32;

        // Entire rotating disk stays below 0.08 linear (inside the old < 0.10 blind spot!)
        let disk_val = |x: f32, y: f32, angle_rad: f32| -> f32 {
            let dx = x - cx;
            let dy = y - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r < 46.0 {
                let theta = dy.atan2(dx) - angle_rad;
                if (theta * 4.0).sin() > 0.25 {
                    0.075
                } else {
                    0.015
                }
            } else {
                0.030 + 0.012 * (x * 0.13).sin() * (y * 0.13).cos()
            }
        };

        let make_frame = |exp_scale: f32, angle_rad: f32, seed: u64| -> RawBurstFrame {
            let mut rng = seed;
            let mut next_g = || -> f32 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)).clamp(1e-6, 1.0);
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (rng >> 33) as f32 / (u32::MAX as f32 / 2.0);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * 0.0025
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let v = (disk_val(x as f32, y as f32, angle_rad) * exp_scale + next_g()).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + v * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: exp_scale,
            }
        };

        let deg = std::f32::consts::PI / 180.0;
        let frames = vec![
            make_frame(1.0, 0.0, 11),
            make_frame(1.0, 22.0 * deg, 22),
            make_frame(1.0, 28.0 * deg, 33),
            make_frame(4.0, 25.0 * deg, 44),
        ];
        let merged = merge_bayer_burst_in_memory(&frames, 4.0);

        let mut ghost_sum = 0.0_f32;
        let mut ghost_cnt = 0_usize;
        for y in 86..170 {
            for x in 86..170 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let r = (dx * dx + dy * dy).sqrt();
                if r > 14.0 && r < 40.0 {
                    let rc = disk_val(x as f32, y as f32, 0.0);
                    let ac = disk_val(x as f32, y as f32, 22.0 * deg);
                    if rc < 0.025 && ac > 0.060 {
                        let mv = merged.linear_bayer[y * w + x];
                        ghost_sum += (mv - 0.015).max(0.0);
                        ghost_cnt += 1;
                    }
                }
            }
        }
        assert!(ghost_cnt > 50);
        let ghost_mean = ghost_sum / ghost_cnt as f32;
        assert!(
            ghost_mean < 0.014,
            "dark low-luma (<0.10) rotating disk must reject rotated stripes instead of ghosting: mean_excess={ghost_mean:.5}"
        );
    }

    #[test]
    fn round210_global_handheld_camera_roll_preserves_static_denoise() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let cx = 128.0_f32;
        let cy = 128.0_f32;

        // Global static scene with rich texture + flat patch to measure denoise
        let scene = |x: f32, y: f32| -> f32 {
            if (x - 64.0).abs() < 26.0 && (y - 64.0).abs() < 26.0 {
                0.22
            } else {
                0.24
                    + 0.11 * (x * 0.11).sin() * (y * 0.12).cos()
                    + 0.05 * ((x + y) * 0.07).sin()
            }
        };

        let make_rolled = |roll_deg: f32, seed: u64| -> RawBurstFrame {
            let rad = roll_deg * std::f32::consts::PI / 180.0;
            let (sr, cr) = rad.sin_cos();
            let mut rng = seed;
            let mut next_g = || -> f32 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)).clamp(1e-6, 1.0);
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (rng >> 33) as f32 / (u32::MAX as f32 / 2.0);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * 0.022
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    let sx = cx + dx * cr - dy * sr;
                    let sy = cy + dx * sr + dy * cr;
                    let v = (scene(sx, sy) + next_g()).clamp(0.0, 1.0);
                    data[y * w + x] = black[0] + v * span;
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

        let f0 = make_rolled(0.0, 501);
        let f1 = make_rolled(1.8, 502);
        let f2 = make_rolled(-1.5, 503);
        let merged = merge_bayer_burst_in_memory(&[f0.clone(), f1, f2], 3.0);
        assert_eq!(merged.merged_frames, 3, "global handheld roll must keep all 3 frames");
        assert_eq!(merged.dropped_frames, 0);

        let mut ref_var = 0.0_f32;
        let mut mrg_var = 0.0_f32;
        let mut cnt = 0_usize;
        for y in 46..82 {
            for x in 46..82 {
                let rv = (f0.data[y * w + x] - black[0]) / span;
                let mv = merged.linear_bayer[y * w + x];
                ref_var += (rv - 0.22).powi(2);
                mrg_var += (mv - 0.22).powi(2);
                cnt += 1;
            }
        }
        let ref_std = (ref_var / cnt as f32).sqrt();
        let mrg_std = (mrg_var / cnt as f32).sqrt();
        assert!(
            mrg_std < ref_std * 0.78,
            "global handheld camera roll must preserve static denoise (de-affined residual Jacobian ~0): merged={mrg_std:.5} vs ref={ref_std:.5}"
        );
    }
}

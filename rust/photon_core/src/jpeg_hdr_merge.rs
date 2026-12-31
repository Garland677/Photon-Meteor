//! Multi-Frame 8-bit JPEG HDR -> Standard Bayer Float32 `.pmdng` (`PMHDRv3`).
//!
//! Separated from `hdr_merge.rs` so non-RAW / front-camera JPEG multi-frame fusion can
//! evolve independently without touching the RAW Bayer HDR pipeline.

use rayon::prelude::*;
use std::path::Path;
use std::time::Instant;

use crate::hdr_merge::{
    align_half_luma_pyramid, compute_half_luma_sharpness, prepare_tile_fusion_confs, FrameRole,
    HdrMergeReport, RefAlignPyramid, TileAlignment,
};

/// Lightweight EXIF APP1 parser for camera-captured JPEG frames.
/// Extracts camera Make/Model/DateTime/ExposureTime/FNumber/ISO/FocalLength and
/// computes `exposure_time_s * iso` as a fallback when HAL capture telemetry is absent.
fn parse_jpeg_exif_meta(path: &Path) -> (crate::double_exposure::PmdngExifMeta, Option<f32>) {
    let mut meta = crate::double_exposure::PmdngExifMeta {
        software: Some("Photon Meteor Camera JPEG-HDR".to_string()),
        ..Default::default()
    };
    let Ok(bytes) = std::fs::read(path) else {
        return (meta, None);
    };
    if bytes.len() < 16 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return (meta, None);
    }
    let mut pos = 2_usize;
    let mut tiff_slice: Option<&[u8]> = None;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        let marker = bytes[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > bytes.len() {
            break;
        }
        if marker == 0xE1 && seg_len >= 16 {
            let seg = &bytes[pos + 4..pos + 2 + seg_len];
            if seg.len() >= 14 && &seg[0..6] == b"Exif\0\0" {
                tiff_slice = Some(&seg[6..]);
                break;
            }
        }
        pos += 2 + seg_len;
    }
    let Some(tiff) = tiff_slice else {
        return (meta, None);
    };
    if tiff.len() < 14 {
        return (meta, None);
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return (meta, None),
    };
    let r16 = |o: usize| -> Option<u16> {
        let sl = tiff.get(o..o + 2)?;
        Some(if le {
            u16::from_le_bytes([sl[0], sl[1]])
        } else {
            u16::from_be_bytes([sl[0], sl[1]])
        })
    };
    let r32 = |o: usize| -> Option<u32> {
        let sl = tiff.get(o..o + 4)?;
        Some(if le {
            u32::from_le_bytes([sl[0], sl[1], sl[2], sl[3]])
        } else {
            u32::from_be_bytes([sl[0], sl[1], sl[2], sl[3]])
        })
    };
    let read_ascii = |entry_off: usize, count: usize| -> Option<String> {
        let raw = if count <= 4 {
            tiff.get(entry_off + 8..entry_off + 8 + count)?
        } else {
            let off = r32(entry_off + 8)? as usize;
            tiff.get(off..off + count)?
        };
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let s = String::from_utf8_lossy(&raw[..end]).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    };
    let read_rational = |entry_off: usize| -> Option<f64> {
        let off = r32(entry_off + 8)? as usize;
        let num = r32(off)? as f64;
        let den = r32(off + 4)? as f64;
        if den > 0.0 && num.is_finite() {
            Some(num / den)
        } else {
            None
        }
    };

    let Some(ifd0_off) = r32(4).map(|v| v as usize) else {
        return (meta, None);
    };
    let Some(ifd0_cnt) = r16(ifd0_off).map(|v| v as usize) else {
        return (meta, None);
    };
    let mut exif_ifd_off: Option<usize> = None;
    for i in 0..ifd0_cnt.min(128) {
        let e = ifd0_off + 2 + i * 12;
        let Some(tag) = r16(e) else { break };
        let Some(typ) = r16(e + 2) else { break };
        let Some(cnt) = r32(e + 4).map(|v| v as usize) else {
            break;
        };
        match tag {
            0x010F if typ == 2 => meta.make = read_ascii(e, cnt),
            0x0110 if typ == 2 => meta.model = read_ascii(e, cnt),
            0x0132 if typ == 2 => {
                if meta.date_time.is_none() {
                    meta.date_time = read_ascii(e, cnt);
                }
            }
            0x8769 => exif_ifd_off = r32(e + 8).map(|v| v as usize),
            _ => {}
        }
    }
    if let Some(ex_off) = exif_ifd_off {
        if let Some(ex_cnt) = r16(ex_off).map(|v| v as usize) {
            for i in 0..ex_cnt.min(128) {
                let e = ex_off + 2 + i * 12;
                let Some(tag) = r16(e) else { break };
                let Some(typ) = r16(e + 2) else { break };
                let Some(cnt) = r32(e + 4).map(|v| v as usize) else {
                    break;
                };
                match tag {
                    0x829A if typ == 5 => meta.exposure_time_s = read_rational(e),
                    0x829D if typ == 5 => meta.f_number = read_rational(e),
                    0x8827 => {
                        let iso = if typ == 3 {
                            r16(e + 8).map(|v| v as u32)
                        } else if typ == 4 {
                            r32(e + 8)
                        } else {
                            None
                        };
                        if let Some(v) = iso.filter(|&x| x > 0) {
                            meta.iso = Some(v);
                        }
                    }
                    0x9003 if typ == 2 => {
                        if let Some(dt) = read_ascii(e, cnt) {
                            meta.date_time = Some(dt);
                        }
                    }
                    0x920A if typ == 5 => meta.focal_length_mm = read_rational(e),
                    _ => {}
                }
            }
        }
    }
    let exp_prod = match (meta.exposure_time_s, meta.iso) {
        (Some(t), Some(iso)) if t > 0.0 && iso > 0 => Some((t * iso as f64) as f32),
        _ => None,
    };
    (meta, exp_prod)
}

#[inline]
fn rec2020_luma(p: [f32; 3]) -> f32 {
    0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]
}

#[inline]
fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn median_small(vals: &mut [f32]) -> f32 {
    let n = vals.len();
    if n == 0 {
        return 0.0;
    }
    for i in 1..n {
        let key = vals[i];
        let mut j = i;
        while j > 0 && vals[j - 1] > key {
            vals[j] = vals[j - 1];
            j -= 1;
        }
        vals[j] = key;
    }
    if n % 2 == 1 {
        vals[n / 2]
    } else {
        0.5 * (vals[n / 2 - 1] + vals[n / 2])
    }
}

/// Builds exposure-normalized `sqrt(luma)` half-resolution image and highlight-saturation mask
/// from a full-res Linear Rec.2020 image so it matches the exact domain expected by
/// `RefAlignPyramid` and `align_half_luma_pyramid` (identical to `build_bayer_half_luma`).
fn build_half_luma_from_rgb(
    pixels: &[[f32; 3]],
    w: usize,
    h: usize,
    gain_to_ref: f32,
) -> (Vec<f32>, Vec<u8>, usize, usize) {
    let hw = (w / 2).max(1);
    let hh = (h / 2).max(1);
    let mut l0 = vec![0.0_f32; hw * hh];
    let mut s0 = vec![0_u8; hw * hh];
    let gain = gain_to_ref.clamp(1.0 / 128.0, 128.0);
    l0.par_chunks_mut(hw)
        .zip(s0.par_chunks_mut(hw))
        .enumerate()
        .for_each(|(hy, (lrow, srow))| {
            let y0 = (hy * 2).min(h - 1);
            let y1 = (hy * 2 + 1).min(h - 1);
            for hx in 0..hw {
                let x0 = (hx * 2).min(w - 1);
                let x1 = (hx * 2 + 1).min(w - 1);
                let p00 = pixels[y0 * w + x0];
                let p01 = pixels[y0 * w + x1];
                let p10 = pixels[y1 * w + x0];
                let p11 = pixels[y1 * w + x1];
                let lum = 0.25
                    * (rec2020_luma(p00)
                        + rec2020_luma(p01)
                        + rec2020_luma(p10)
                        + rec2020_luma(p11));
                let peak = p00[0]
                    .max(p00[1])
                    .max(p00[2])
                    .max(p01[0].max(p01[1]).max(p01[2]))
                    .max(p10[0].max(p10[1]).max(p10[2]))
                    .max(p11[0].max(p11[1]).max(p11[2]));
                let scaled = (lum.max(0.0) * gain).min(1.0);
                lrow[hx] = scaled.sqrt();
                // 8-bit JPEG sRGB >= 247/255 (~0.93 linear) enters ISP highlight clipping shoulder
                srow[hx] = if peak >= 0.93 { 1 } else { 0 };
            }
        });
    (l0, s0, hw, hh)
}

#[inline]
fn sample_rgb_bilinear(pixels: &[[f32; 3]], w: usize, h: usize, fx: f32, fy: f32) -> [f32; 3] {
    let x = fx.clamp(0.0, (w - 1) as f32);
    let y = fy.clamp(0.0, (h - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let p00 = pixels[y0 * w + x0];
    let p10 = pixels[y0 * w + x1];
    let p01 = pixels[y1 * w + x0];
    let p11 = pixels[y1 * w + x1];
    [
        p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11,
        p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11,
        p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11,
    ]
}

#[inline]
fn sample_tile_shift_and_conf(aln: &TileAlignment, hx: f32, hy: f32) -> (f32, f32, f32) {
    let ts = aln.tile_size.max(1) as f32;
    let tx_f = (hx / ts - 0.5).clamp(0.0, (aln.tiles_x.saturating_sub(1)) as f32);
    let ty_f = (hy / ts - 0.5).clamp(0.0, (aln.tiles_y.saturating_sub(1)) as f32);
    let x0 = tx_f.floor() as usize;
    let y0 = ty_f.floor() as usize;
    let x1 = (x0 + 1).min(aln.tiles_x.saturating_sub(1));
    let y1 = (y0 + 1).min(aln.tiles_y.saturating_sub(1));
    let fx = tx_f - x0 as f32;
    let fy = ty_f - y0 as f32;
    let i00 = y0 * aln.tiles_x + x0;
    let i10 = y0 * aln.tiles_x + x1;
    let i01 = y1 * aln.tiles_x + x0;
    let i11 = y1 * aln.tiles_x + x1;
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    let c00 = aln.confidences[i00];
    let c10 = aln.confidences[i10];
    let c01 = aln.confidences[i01];
    let c11 = aln.confidences[i11];
    let (dy00, dx00) = aln.shifts_f[i00];
    let (dy10, dx10) = aln.shifts_f[i10];
    let (dy01, dx01) = aln.shifts_f[i01];
    let (dy11, dx11) = aln.shifts_f[i11];
    // Confidence-weighted shift interpolation so a low-confidence dark tile (conf ~ 0)
    // can never drag/warp an adjacent high-confidence straight edge (e.g. doorframe).
    let sw00 = w00 * c00.max(0.02);
    let sw10 = w10 * c10.max(0.02);
    let sw01 = w01 * c01.max(0.02);
    let sw11 = w11 * c11.max(0.02);
    let sw_sum = sw00 + sw10 + sw01 + sw11;
    let (dy, dx) = if sw_sum > 1e-6 {
        (
            (dy00 * sw00 + dy10 * sw10 + dy01 * sw01 + dy11 * sw11) / sw_sum,
            (dx00 * sw00 + dx10 * sw10 + dx01 * sw01 + dx11 * sw11) / sw_sum,
        )
    } else {
        (
            dy00 * w00 + dy10 * w10 + dy01 * w01 + dy11 * w11,
            dx00 * w00 + dx10 * w10 + dx01 * w01 + dx11 * w11,
        )
    };
    let conf = c00 * w00 + c10 * w10 + c01 * w01 + c11 * w11;
    (dx * 2.0, dy * 2.0, conf.clamp(0.0, 1.0))
}

/// Round 156: Regularizes JPEG per-tile alignment field to prevent wavy warp distortions on
/// low-texture dark straight edges (e.g. doorframes) and rejects catastrophically divergent
/// alignments. Returns `false` if the frame's tile shifts are globally incoherent and should be
/// dropped.
/// Round 210: Lightweight 3x3 central-difference luma gradient-orientation gate for JPEG HDR.
/// Catches locally rotating edges (spokes, fan blades, turning signs) even on achromatic objects
/// where RGB color-ratio gates return 1.0, while staying 1.0 in flat/noisy regions.
#[inline]
#[allow(clippy::too_many_arguments)]
fn jpeg_grad_orient_gate(
    ref_rgb: &[[f32; 3]],
    alt_rgb: &[[f32; 3]],
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    dx: f32,
    dy: f32,
    alt_scale: f32,
    grad_thresh: f32,
) -> f32 {
    if x == 0 || x + 1 >= w || y == 0 || y + 1 >= h {
        return 1.0;
    }
    let row = y * w;
    let r_l = rec2020_luma(ref_rgb[row + x - 1]);
    let r_r = rec2020_luma(ref_rgb[row + x + 1]);
    let r_t = rec2020_luma(ref_rgb[(y - 1) * w + x]);
    let r_b = rec2020_luma(ref_rgb[(y + 1) * w + x]);
    let gx_r = r_r - r_l;
    let gy_r = r_b - r_t;
    let gr_mag = (gx_r * gx_r + gy_r * gy_r).sqrt();
    if gr_mag <= grad_thresh {
        return 1.0;
    }
    let xf = x as f32 + dx;
    let yf = y as f32 + dy;
    let a_l = rec2020_luma(sample_rgb_bilinear(alt_rgb, w, h, xf - 1.0, yf)) * alt_scale;
    let a_r = rec2020_luma(sample_rgb_bilinear(alt_rgb, w, h, xf + 1.0, yf)) * alt_scale;
    let a_t = rec2020_luma(sample_rgb_bilinear(alt_rgb, w, h, xf, yf - 1.0)) * alt_scale;
    let a_b = rec2020_luma(sample_rgb_bilinear(alt_rgb, w, h, xf, yf + 1.0)) * alt_scale;
    let gx_a = a_r - a_l;
    let gy_a = a_b - a_t;
    let ga_mag = (gx_a * gx_a + gy_a * gy_a).sqrt();
    if ga_mag <= grad_thresh {
        // Only gate on symmetric strong-edge orientation disagreement (preserves single-frame speckle cancellation)
        return 1.0;
    }
    let cos_t = ((gx_r * gx_a + gy_r * gy_a) / (gr_mag * ga_mag)).clamp(-1.0, 1.0);
    smoothstep_f32(0.55, 0.85, cos_t)
}

fn regularize_jpeg_tile_alignment(aln: &mut TileAlignment, role: FrameRole) -> bool {
    let n = aln.shifts_f.len();
    if n == 0 || aln.tiles_x == 0 || aln.tiles_y == 0 {
        return false;
    }
    let mut hi_dy: Vec<f32> = Vec::with_capacity(n);
    let mut hi_dx: Vec<f32> = Vec::with_capacity(n);
    for i in 0..n {
        if aln.confidences[i] >= 0.45 {
            hi_dy.push(aln.shifts_f[i].0);
            hi_dx.push(aln.shifts_f[i].1);
        }
    }
    if hi_dy.len() < 3 {
        hi_dy.clear();
        hi_dx.clear();
        for i in 0..n {
            if aln.confidences[i] >= 0.25 {
                hi_dy.push(aln.shifts_f[i].0);
                hi_dx.push(aln.shifts_f[i].1);
            }
        }
    }
    if hi_dy.is_empty() {
        return role == FrameRole::HighlightMinusEv && aln.highlight_silhouette_overlap >= 0.45;
    }

    hi_dy.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    hi_dx.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med_dy = hi_dy[hi_dy.len() / 2];
    let med_dx = hi_dx[hi_dx.len() / 2];

    // Check global shift coherence across confident tiles
    let mut devs: Vec<f32> = Vec::with_capacity(hi_dy.len());
    for i in 0..n {
        if aln.confidences[i] >= 0.25 {
            let (dy, dx) = aln.shifts_f[i];
            devs.push(((dy - med_dy).powi(2) + (dx - med_dx).powi(2)).sqrt());
        }
    }
    if devs.len() >= 4 {
        devs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let p75 = devs[(devs.len() * 3) / 4];
        // If 75th-percentile tile shift diverges by > 6 half-res px (> 12 full px) AND aligned_ratio is low,
        // the alignment has lost lock rather than tracking smooth handheld camera motion.
        if p75 > 6.0 && aln.aligned_ratio < 0.45 {
            return false;
        }
    }

    let orig_shifts = aln.shifts_f.clone();
    let orig_confs = aln.confidences.clone();
    let tx_n = aln.tiles_x as isize;
    let ty_n = aln.tiles_y as isize;
    let max_local_jump: f32 = match role {
        FrameRole::Base0Ev | FrameRole::ShadowPlusEv => 2.25,
        FrameRole::HighlightMinusEv => 3.0,
    };

    for ty in 0..aln.tiles_y {
        for tx in 0..aln.tiles_x {
            let idx = ty * aln.tiles_x + tx;
            let (cur_dy, cur_dx) = orig_shifts[idx];
            let cur_c = orig_confs[idx];

            // Compute 3x3 neighborhood confident median shift
            let mut n_dy = [0.0_f32; 9];
            let mut n_dx = [0.0_f32; 9];
            let mut cnt = 0_usize;
            for oy in -1..=1 {
                let ny = ty as isize + oy;
                if ny < 0 || ny >= ty_n {
                    continue;
                }
                for ox in -1..=1 {
                    let nx = tx as isize + ox;
                    if nx < 0 || nx >= tx_n {
                        continue;
                    }
                    let nidx = ny as usize * aln.tiles_x + nx as usize;
                    if orig_confs[nidx] >= 0.35 {
                        n_dy[cnt] = orig_shifts[nidx].0;
                        n_dx[cnt] = orig_shifts[nidx].1;
                        cnt += 1;
                    }
                }
            }
            let (ref_dy, ref_dx) = if cnt >= 2 {
                (
                    median_small(&mut n_dy[..cnt]),
                    median_small(&mut n_dx[..cnt]),
                )
            } else {
                (med_dy, med_dx)
            };

            let jump = ((cur_dy - ref_dy).powi(2) + (cur_dx - ref_dx).powi(2)).sqrt();
            let r_nr = aln.residual_nonrigid.get(idx).copied().unwrap_or(0.0);
            if cur_c < 0.25 {
                // Low-confidence tile: snap to local/global consensus so it never warps neighbors
                aln.shifts_f[idx] = (ref_dy, ref_dx);
            } else if jump > max_local_jump {
                // Round 210: Hard-reject severe local jumps or high-curl/shear rotational tiles
                // instead of pulling them back with residual nonzero confidence.
                aln.shifts_f[idx] = (ref_dy, ref_dx);
                if jump > max_local_jump * 1.4 || r_nr > 1.4 {
                    aln.confidences[idx] = 0.0;
                } else {
                    let keep_frac = (max_local_jump / jump).clamp(0.0, 1.0);
                    aln.confidences[idx] = cur_c * (keep_frac * keep_frac) * 0.5;
                }
            }
        }
    }
    // Round 210: Apply shared neighbor motion / curl / shear gating and per-tile residual decay
    // so JPEG HDR enjoys the same rotational ghost suppression as RAW HDR.
    let gated_confs = prepare_tile_fusion_confs(aln, role);
    for (idx, gc) in gated_confs.into_iter().enumerate() {
        let err = aln.tile_errs.get(idx).copied().unwrap_or(0.0);
        let err_q = if err.is_finite() && err > 0.0 {
            1.0 / (1.0 + (err / 0.10) * (err / 0.10))
        } else {
            1.0
        };
        let combined = if role == FrameRole::HighlightMinusEv {
            gc * (0.25 + 0.75 * err_q)
        } else {
            gc * err_q
        };
        aln.confidences[idx] = if role != FrameRole::HighlightMinusEv && combined < 0.12 {
            0.0
        } else {
            combined
        };
    }
    true
}

/// Estimates empirical linear ratio `ref_luma / alt_luma` in the clean overlapping band
/// so OEM JPEG tone-curve shoulders/toes align seamlessly with the `0EV` reference frame.
/// Returns `(emp_gain, gain_confidence)` where `gain_confidence` drops when sample count is sparse
/// or actual camera exposure deviated strongly from nominal.
fn estimate_jpeg_empirical_gain(
    ref_rgb: &[[f32; 3]],
    alt_rgb: &[[f32; 3]],
    w: usize,
    h: usize,
    aln: &TileAlignment,
    nominal_gain: f32,
    is_highlight: bool,
) -> (f32, f32) {
    let mut ratios: Vec<f32> = Vec::with_capacity(2048);
    let step_y = (h / 48).max(2);
    let step_x = (w / 48).max(2);
    let (r_lo, r_hi, a_lo, a_hi) = if is_highlight {
        let hl_a_lo = (0.03_f32 / (nominal_gain / 8.0).max(1.0)).clamp(0.004, 0.03);
        (0.32_f32, 0.84_f32, hl_a_lo, 0.72_f32)
    } else {
        (0.04_f32, 0.28_f32, 0.14_f32, 0.80_f32)
    };
    let mut y = step_y;
    while y + step_y < h {
        let mut x = step_x;
        while x + step_x < w {
            let (dx, dy, conf) = sample_tile_shift_and_conf(aln, x as f32 * 0.5, y as f32 * 0.5);
            if conf >= 0.55 {
                let rp = ref_rgb[y * w + x];
                let r_peak = rp[0].max(rp[1]).max(rp[2]);
                let rl = rec2020_luma(rp);
                if r_peak < 0.90 && rl >= r_lo && rl <= r_hi {
                    let ap = sample_rgb_bilinear(alt_rgb, w, h, x as f32 + dx, y as f32 + dy);
                    let a_peak = ap[0].max(ap[1]).max(ap[2]);
                    let al = rec2020_luma(ap);
                    if a_peak < 0.88 && al >= a_lo && al <= a_hi {
                        let ratio = rl / al;
                        if ratio.is_finite()
                            && ratio > nominal_gain * 0.45
                            && ratio < nominal_gain * 2.2
                        {
                            ratios.push(ratio);
                        }
                    }
                }
            }
            x += step_x;
        }
        y += step_y;
    }
    if ratios.len() >= 24 {
        ratios.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med = ratios[ratios.len() / 2];
        let clamped = med.clamp(nominal_gain * 0.55, nominal_gain * 1.85);
        let rel = (med / nominal_gain.max(1e-6)).max(nominal_gain.max(1e-6) / med.max(1e-6));
        let gain_conf = if rel <= 1.55 { 1.0_f32 } else { 0.65_f32 };
        (clamped, gain_conf)
    } else {
        (nominal_gain, 0.55_f32)
    }
}

/// Round 155: Monotone piecewise-linear shadow tone curve mapping `+EV` JPEG luma -> `0EV` luma.
///
/// Front-camera OEM ISPs apply non-linear shadow toe / black-crush curves to 8-bit JPEGs, so a
/// single scalar `emp_gain` fitted in mid-shadows leaves a visible brightness/black-floor offset
/// in deep shadows (`lum < 0.04`). When blending weights vary across hair/sofa boundaries, that
/// offset causes synthesis seams ("合成断层"). Matching `+EV` to `0EV` across 8 log-spaced shadow
/// bins eliminates the tone jump while keeping `+EV`'s superior shadow SNR.
#[derive(Clone)]
struct ShadowToneCurve {
    knots_x: Vec<f32>,
    knots_y: Vec<f32>,
    fallback_gain: f32,
}

impl ShadowToneCurve {
    fn map_rgb(&self, ap_raw: [f32; 3]) -> [f32; 3] {
        let al = rec2020_luma(ap_raw);
        if al <= 1e-6 || self.knots_x.len() < 2 {
            return [
                ap_raw[0] * self.fallback_gain,
                ap_raw[1] * self.fallback_gain,
                ap_raw[2] * self.fallback_gain,
            ];
        }
        let target_luma = self.eval_luma(al);
        let scale = (target_luma / al)
            .clamp(self.fallback_gain * 0.40, self.fallback_gain * 2.25);
        [ap_raw[0] * scale, ap_raw[1] * scale, ap_raw[2] * scale]
    }

    #[inline]
    fn eval_luma(&self, x: f32) -> f32 {
        let n = self.knots_x.len();
        if n < 2 {
            return x * self.fallback_gain;
        }
        if x <= self.knots_x[0] {
            return self.knots_y[0];
        }
        let last = n - 1;
        if x >= self.knots_x[last] {
            let dx = (self.knots_x[last] - self.knots_x[last - 1]).max(1e-6);
            let slope = ((self.knots_y[last] - self.knots_y[last - 1]) / dx)
                .clamp(self.fallback_gain * 0.45, self.fallback_gain * 2.0);
            return (self.knots_y[last] + (x - self.knots_x[last]) * slope).max(0.0);
        }
        // Binary/linear search (n <= 10)
        for i in 0..last {
            if x <= self.knots_x[i + 1] {
                let x0 = self.knots_x[i];
                let x1 = self.knots_x[i + 1];
                let t = ((x - x0) / (x1 - x0).max(1e-6)).clamp(0.0, 1.0);
                return self.knots_y[i] + t * (self.knots_y[i + 1] - self.knots_y[i]);
            }
        }
        x * self.fallback_gain
    }
}

fn estimate_jpeg_shadow_tone_curve(
    ref_rgb: &[[f32; 3]],
    alt_rgb: &[[f32; 3]],
    w: usize,
    h: usize,
    aln: &TileAlignment,
    emp_gain: f32,
) -> ShadowToneCurve {
    // 8 log-spaced bins covering alt_luma in [0.004, 0.80]
    const NUM_BINS: usize = 8;
    let log_min = 0.004_f32.ln();
    let log_max = 0.80_f32.ln();
    let inv_span = (NUM_BINS as f32) / (log_max - log_min);

    let mut bins: Vec<Vec<(f32, f32)>> = (0..NUM_BINS).map(|_| Vec::with_capacity(128)).collect();
    let step_y = (h / 56).max(2);
    let step_x = (w / 56).max(2);
    let mut y = step_y;
    while y + step_y < h {
        let mut x = step_x;
        while x + step_x < w {
            let (dx, dy, conf) = sample_tile_shift_and_conf(aln, x as f32 * 0.5, y as f32 * 0.5);
            if conf >= 0.55 {
                let rp = ref_rgb[y * w + x];
                let r_peak = rp[0].max(rp[1]).max(rp[2]);
                let rl = rec2020_luma(rp);
                if r_peak < 0.85 && rl >= 0.0005 && rl <= 0.28 {
                    let ap = sample_rgb_bilinear(alt_rgb, w, h, x as f32 + dx, y as f32 + dy);
                    let a_peak = ap[0].max(ap[1]).max(ap[2]);
                    let al = rec2020_luma(ap);
                    if a_peak < 0.88 && al >= 0.004 && al <= 0.80 {
                        let ratio = rl / al;
                        if ratio.is_finite()
                            && ratio >= emp_gain * 0.35
                            && ratio <= emp_gain * 2.40
                        {
                            let b = (((al.ln() - log_min) * inv_span).floor() as isize)
                                .clamp(0, (NUM_BINS - 1) as isize)
                                as usize;
                            bins[b].push((al, rl));
                        }
                    }
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let mut knots_x: Vec<f32> = Vec::with_capacity(NUM_BINS + 1);
    let mut knots_y: Vec<f32> = Vec::with_capacity(NUM_BINS + 1);
    knots_x.push(0.0);
    knots_y.push(0.0);

    for bin in &mut bins {
        if bin.len() < 8 {
            continue;
        }
        bin.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let med_x = bin[bin.len() / 2].0;
        bin.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let med_y = bin[bin.len() / 2].1;
        let prev_x = *knots_x.last().unwrap_or(&0.0);
        let prev_y = *knots_y.last().unwrap_or(&0.0);
        if med_x > prev_x + 1e-4 {
            // Enforce strict monotonicity and reasonable local slope so curve never inverts
            let min_y = prev_y + (med_x - prev_x) * (emp_gain * 0.25);
            let max_y = prev_y + (med_x - prev_x) * (emp_gain * 2.40);
            let clamped_y = med_y.clamp(min_y, max_y);
            knots_x.push(med_x);
            knots_y.push(clamped_y);
        }
    }

    // Gentle 3-tap smoothing on interior knot ratios to keep curve C0-smooth across bins
    if knots_x.len() >= 4 {
        let mut smoothed_y = knots_y.clone();
        for i in 1..(knots_x.len() - 1) {
            let y_lin = knots_y[i - 1]
                + (knots_y[i + 1] - knots_y[i - 1])
                    * ((knots_x[i] - knots_x[i - 1]) / (knots_x[i + 1] - knots_x[i - 1]).max(1e-6));
            smoothed_y[i] = 0.70 * knots_y[i] + 0.30 * y_lin;
        }
        // Re-enforce monotonicity after smoothing
        for i in 1..smoothed_y.len() {
            if smoothed_y[i] < smoothed_y[i - 1] {
                smoothed_y[i] = smoothed_y[i - 1];
            }
        }
        knots_y = smoothed_y;
    }

    ShadowToneCurve {
        knots_x,
        knots_y,
        fallback_gain: emp_gain,
    }
}

/// Round 163: Monotone piecewise-linear highlight shoulder curve + conservative WB alignment
/// mapping `-EV` JPEG luma/chroma -> `0EV` OEM shoulder response, then smoothly extrapolating
/// past `1.0` with C1-matched upper slope. Eliminates hard contour lines inside front-camera
/// skin highlights caused by OEM S-curve / auto-WB divergence between 0EV and -EV JPEGs.
#[derive(Clone)]
struct HighlightToneCurve {
    knots_x: Vec<f32>,
    knots_y: Vec<f32>,
    fallback_gain: f32,
    wb_scale: [f32; 3],
}

impl HighlightToneCurve {
    #[inline]
    fn map_rgb(&self, ap_raw: [f32; 3], max_peak_cap: f32) -> [f32; 3] {
        let wb_ap = [
            ap_raw[0] * self.wb_scale[0],
            ap_raw[1] * self.wb_scale[1],
            ap_raw[2] * self.wb_scale[2],
        ];
        let al = rec2020_luma(wb_ap);
        if al <= 1e-6 || self.knots_x.len() < 2 {
            return [
                (wb_ap[0] * self.fallback_gain).min(max_peak_cap),
                (wb_ap[1] * self.fallback_gain).min(max_peak_cap),
                (wb_ap[2] * self.fallback_gain).min(max_peak_cap),
            ];
        }
        let target_luma = self.eval_luma(al);
        let scale = (target_luma / al)
            .clamp(self.fallback_gain * 0.55, self.fallback_gain * 1.90);
        [
            (wb_ap[0] * scale).min(max_peak_cap),
            (wb_ap[1] * scale).min(max_peak_cap),
            (wb_ap[2] * scale).min(max_peak_cap),
        ]
    }

    #[inline]
    fn eval_luma(&self, x: f32) -> f32 {
        let n = self.knots_x.len();
        if n < 2 {
            return x * self.fallback_gain;
        }
        if x <= self.knots_x[0] {
            return self.knots_y[0];
        }
        let last = n - 1;
        if x >= self.knots_x[last] {
            // Extrapolate smoothly with linear fallback_gain above the highest matched 0EV knot
            // so C0 continuity holds at the shoulder while full highlight headroom is preserved.
            return (self.knots_y[last] + (x - self.knots_x[last]) * self.fallback_gain).max(0.0);
        }
        for i in 0..last {
            if x <= self.knots_x[i + 1] {
                let x0 = self.knots_x[i];
                let x1 = self.knots_x[i + 1];
                let t = ((x - x0) / (x1 - x0).max(1e-6)).clamp(0.0, 1.0);
                return self.knots_y[i] + t * (self.knots_y[i + 1] - self.knots_y[i]);
            }
        }
        x * self.fallback_gain
    }
}

fn estimate_jpeg_highlight_tone_curve(
    ref_rgb: &[[f32; 3]],
    alt_rgb: &[[f32; 3]],
    w: usize,
    h: usize,
    aln: &TileAlignment,
    emp_gain: f32,
) -> HighlightToneCurve {
    const NUM_BINS: usize = 8;
    let a_min = (0.015_f32 / (emp_gain / 8.0).max(1.0)).clamp(0.003, 0.025);
    let a_max = 0.84_f32;
    let log_min = a_min.ln();
    let log_max = a_max.ln();
    let inv_span = (NUM_BINS as f32) / (log_max - log_min).max(1e-4);

    let mut bins: Vec<Vec<(f32, f32)>> = (0..NUM_BINS).map(|_| Vec::with_capacity(128)).collect();
    let mut ch_ratios: [Vec<f32>; 3] = [
        Vec::with_capacity(256),
        Vec::with_capacity(256),
        Vec::with_capacity(256),
    ];

    let step_y = (h / 56).max(2);
    let step_x = (w / 56).max(2);
    let mut y = step_y;
    while y + step_y < h {
        let mut x = step_x;
        while x + step_x < w {
            let (dx, dy, conf) = sample_tile_shift_and_conf(aln, x as f32 * 0.5, y as f32 * 0.5);
            if conf >= 0.55 {
                let rp = ref_rgb[y * w + x];
                let r_peak = rp[0].max(rp[1]).max(rp[2]);
                let rl = rec2020_luma(rp);
                if r_peak < 0.94 && rl >= 0.20 && rl <= 0.92 {
                    let ap = sample_rgb_bilinear(alt_rgb, w, h, x as f32 + dx, y as f32 + dy);
                    let a_peak = ap[0].max(ap[1]).max(ap[2]);
                    let al = rec2020_luma(ap);
                    if a_peak < 0.88 && al >= a_min && al <= a_max {
                        let ratio = rl / al;
                        if ratio.is_finite()
                            && ratio >= emp_gain * 0.45
                            && ratio <= emp_gain * 2.10
                        {
                            let b = (((al.ln() - log_min) * inv_span).floor() as isize)
                                .clamp(0, (NUM_BINS - 1) as isize)
                                as usize;
                            bins[b].push((al, rl));
                            // Collect shoulder WB ratio on well-exposed upper midtones / shoulder
                            if rl >= 0.48 && rl <= 0.88 {
                                for c in 0..3 {
                                    if ap[c] > a_min && rp[c] > 0.10 {
                                        let rel_c = (rp[c] / ap[c]) / ratio.max(1e-6);
                                        if rel_c.is_finite() && rel_c > 0.70 && rel_c < 1.40 {
                                            ch_ratios[c].push(rel_c);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let mut wb_scale = [1.0_f32; 3];
    if ch_ratios[0].len() >= 16 && ch_ratios[1].len() >= 16 && ch_ratios[2].len() >= 16 {
        for c in 0..3 {
            ch_ratios[c].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            wb_scale[c] = ch_ratios[c][ch_ratios[c].len() / 2].clamp(0.88, 1.12);
        }
        let luma_norm = rec2020_luma(wb_scale).max(1e-4);
        for c in 0..3 {
            wb_scale[c] = (wb_scale[c] / luma_norm).clamp(0.88, 1.12);
        }
    }

    let mut knots_x: Vec<f32> = Vec::with_capacity(NUM_BINS + 1);
    let mut knots_y: Vec<f32> = Vec::with_capacity(NUM_BINS + 1);
    knots_x.push(0.0);
    knots_y.push(0.0);

    for bin in &mut bins {
        if bin.len() < 8 {
            continue;
        }
        bin.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let med_x = bin[bin.len() / 2].0;
        bin.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let med_y = bin[bin.len() / 2].1;
        let prev_x = *knots_x.last().unwrap_or(&0.0);
        let prev_y = *knots_y.last().unwrap_or(&0.0);
        if med_x > prev_x + 1e-4 {
            let min_y = prev_y + (med_x - prev_x) * (emp_gain * 0.40);
            let max_y = prev_y + (med_x - prev_x) * (emp_gain * 2.10);
            let clamped_y = med_y.clamp(min_y, max_y);
            knots_x.push(med_x);
            knots_y.push(clamped_y);
        }
    }

    if knots_x.len() >= 4 {
        let mut smoothed_y = knots_y.clone();
        for i in 1..(knots_x.len() - 1) {
            let y_lin = knots_y[i - 1]
                + (knots_y[i + 1] - knots_y[i - 1])
                    * ((knots_x[i] - knots_x[i - 1]) / (knots_x[i + 1] - knots_x[i - 1]).max(1e-6));
            smoothed_y[i] = 0.65 * knots_y[i] + 0.35 * y_lin;
        }
        for i in 1..smoothed_y.len() {
            if smoothed_y[i] < smoothed_y[i - 1] {
                smoothed_y[i] = smoothed_y[i - 1];
            }
        }
        knots_y = smoothed_y;
    }

    HighlightToneCurve {
        knots_x,
        knots_y,
        fallback_gain: emp_gain,
        wb_scale,
    }
}

/// Round 150: Edge-preserving bilateral luma + chroma denoising & impulse clamp for amplified
/// 8-bit JPEG `-EV` highlight frames.
///
/// 8-bit JPEG underexposed frames suffer from independent per-channel quantization, 4:2:0 chroma
/// subsampling, and front-camera shot noise. When multiplied by `emp_gain` (8x..64x+) and
/// re-mosaiced into RGGB Bayer, BOTH chroma jitter and high-frequency pixel-to-pixel luma jitter
/// alias across adjacent R/G/B Bayer sites into dense rainbow confetti speckles and inflate DNG
/// `BaselineExposure`. Bilateral smoothing on both luma and chroma preserves real highlight edges
/// while eliminating single-pixel CFA aliasing.
fn denoise_jpeg_highlight_frame_chroma(
    src: &[[f32; 3]],
    w: usize,
    h: usize,
    emp_gain: f32,
) -> Vec<[f32; 3]> {
    if w < 5 || h < 5 || src.len() != w * h {
        return src.to_vec();
    }
    let radius: isize = if emp_gain >= 5.0 { 2 } else { 1 };
    let sigma_y_base = (0.055_f32 + 0.025_f32 * (emp_gain.max(1.0).log2() / 6.0)).clamp(0.05, 0.12);
    let mut out = vec![[0.0_f32; 3]; w * h];

    out.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
        let yi = y as isize;
        let wi = w as isize;
        let hi = h as isize;
        for x in 0..w {
            let xi = x as isize;
            let center = src[y * w + x];
            let cy = rec2020_luma(center);

            // 1. 3x3 neighbor luma envelope to clamp isolated hot/quantization spikes
            let mut n_y_min = f32::INFINITY;
            let mut n_y_max = f32::NEG_INFINITY;
            let mut n_y_sum = 0.0_f32;
            let mut n_cnt = 0.0_f32;
            for dy in -1..=1 {
                let ny = (yi + dy).clamp(0, hi - 1) as usize;
                let row_off = ny * w;
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = (xi + dx).clamp(0, wi - 1) as usize;
                    let ny_val = rec2020_luma(src[row_off + nx]);
                    if ny_val < n_y_min {
                        n_y_min = ny_val;
                    }
                    if ny_val > n_y_max {
                        n_y_max = ny_val;
                    }
                    n_y_sum += ny_val;
                    n_cnt += 1.0;
                }
            }
            let n_y_mean = if n_cnt > 0.0 { n_y_sum / n_cnt } else { cy };
            let spike_margin = (0.015_f32 + 0.10_f32 * n_y_mean).clamp(0.012, 0.10);
            let cy_clean = cy.clamp((n_y_min - spike_margin).max(0.0), n_y_max + spike_margin);

            // Adaptive range sigma scales gently with local luma so high-contrast edges stay crisp
            // while noisy highlight interiors smooth cleanly before RGGB re-mosaicing.
            let sigma_y = (sigma_y_base + 0.14_f32 * n_y_mean).clamp(0.05, 0.18);
            let inv_2sig_y2 = 1.0_f32 / (2.0_f32 * sigma_y * sigma_y);

            // 2. Joint edge-preserving bilateral filter on luma Y and chroma (R-Y, G-Y, B-Y)
            let mut y_acc = 0.0_f32;
            let mut wy_acc = 0.0_f32;
            let mut cr_acc = 0.0_f32;
            let mut cg_acc = 0.0_f32;
            let mut cb_acc = 0.0_f32;
            let mut wc_acc = 0.0_f32;
            for dy in -radius..=radius {
                let ny = (yi + dy).clamp(0, hi - 1) as usize;
                let row_off = ny * w;
                for dx in -radius..=radius {
                    let nx = (xi + dx).clamp(0, wi - 1) as usize;
                    let q = src[row_off + nx];
                    let qy = rec2020_luma(q);
                    let dy_diff = qy - cy_clean;
                    let range_w = (-dy_diff * dy_diff * inv_2sig_y2).exp();
                    let dist2 = (dx * dx + dy * dy) as f32;
                    let spatial_luma = 1.0_f32 / (1.0_f32 + 0.45_f32 * dist2);
                    let spatial_chroma = 1.0_f32 / (1.0_f32 + 0.20_f32 * dist2);
                    let wy = range_w * spatial_luma;
                    let wc = range_w * spatial_chroma;
                    y_acc += qy * wy;
                    wy_acc += wy;
                    cr_acc += (q[0] - qy) * wc;
                    cg_acc += (q[1] - qy) * wc;
                    cb_acc += (q[2] - qy) * wc;
                    wc_acc += wc;
                }
            }
            let y_out = if wy_acc > 1e-6 { y_acc / wy_acc } else { cy_clean };
            let inv_wc = if wc_acc > 1e-6 { 1.0_f32 / wc_acc } else { 0.0_f32 };
            let mut cr = cr_acc * inv_wc;
            let mut cg = cg_acc * inv_wc;
            let mut cb = cb_acc * inv_wc;

            // Gentle chroma damping for extremely dark 8-bit bins under high gain (e.g. -6EV/-9EV)
            // where 1 DN step exceeds 7..16% of full white and cannot carry reliable hue.
            if emp_gain >= 12.0 && y_out < 0.08 {
                let chroma_keep = smoothstep_f32(0.008, 0.08, y_out).clamp(0.15, 1.0);
                cr *= chroma_keep;
                cg *= chroma_keep;
                cb *= chroma_keep;
            }

            out_row[x] = [
                (y_out + cr).max(0.0),
                (y_out + cg).max(0.0),
                (y_out + cb).max(0.0),
            ];
        }
    });
    out
}

/// Computes the median luminance of the 8 spatial neighbors of `(x, y)` in `ref_rgb`.
/// Used strictly when temporal multi-frame consensus flags a candidate single-frame impulse
/// (such as a dark JPEG ISP speckle) in `ref_rgb`, so real moving objects (spatially coherent)
/// are never confused with isolated noise dots.
#[inline]
fn ref_3x3_neighbor_median_luma(ref_rgb: &[[f32; 3]], w: usize, h: usize, x: usize, y: usize) -> f32 {
    let mut nbrs = [0.0_f32; 8];
    let mut k = 0_usize;
    let xi = x as isize;
    let yi = y as isize;
    let wi = w as isize;
    let hi = h as isize;
    for dy in -1..=1 {
        let ny = (yi + dy).clamp(0, hi - 1) as usize;
        let row = ny * w;
        for dx in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let nx = (xi + dx).clamp(0, wi - 1) as usize;
            nbrs[k] = rec2020_luma(ref_rgb[row + nx]);
            k += 1;
        }
    }
    median_small(&mut nbrs)
}

/// Merges a multi-frame camera JPEG burst (e.g. standard 4x 0EV + 1x +EV + 1..3x -EV) into a
/// single compliant Adobe DNG 1.4 32-bit IEEE Float RGGB Bayer CFA `.pmdng` (`PMHDRv3`).
///
/// - Anchors midtones to the `0EV` reference frame while using spatio-temporal multi-frame
///   consensus to cancel single-frame black speckles / structured ISP impulse noise even when
///   they occur in the reference frame.
/// - Recovers deep shadows downward from `+EV` frames with a monotone shadow tone-curve
///   calibration and smooth confidence gating to prevent shadow discontinuities.
/// - Recovers clipped highlights upward from `-EV` frames with empirical shoulder matching and
///   joint 3-channel replacement (no magenta/cyan highlight rings).
pub fn merge_jpeg_burst_to_pmdng(
    frame_paths: &[&Path],
    exposure_products: Option<&[f32]>,
    out_dng_path: &Path,
    max_extend_stops: f32,
) -> HdrMergeReport {
    let t_total = Instant::now();
    if frame_paths.is_empty() {
        return HdrMergeReport::failure(0, "empty jpeg burst frame list");
    }

    // 1. Decode all JPEG frames to Linear Rec.2020 (EXIF-rotated, ICC-aware) + read EXIF
    let t_dec = Instant::now();
    // Round 190: Decode JPEG burst frames in parallel across CPU cores.
    let raw_decoded: Vec<Option<(usize, usize, Vec<[f32; 3]>, f32, crate::double_exposure::PmdngExifMeta)>> =
        frame_paths
            .par_iter()
            .enumerate()
            .map(|(idx, path)| {
                let (exif_meta, exif_exp_prod) = parse_jpeg_exif_meta(path);
                let dec = crate::decode::decode_image_file(path, None).ok()?;
                let fw = dec.width as usize;
                let fh = dec.height as usize;
                if fw < 8 || fh < 8 {
                    return None;
                }
                let exp_prod = exposure_products
                    .and_then(|v| v.get(idx).copied())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .or(exif_exp_prod)
                    .unwrap_or(1.0);
                Some((fw, fh, dec.linear_rec2020, exp_prod, exif_meta))
            })
            .collect();

    let mut decoded_frames: Vec<(Vec<[f32; 3]>, f32, crate::double_exposure::PmdngExifMeta)> =
        Vec::with_capacity(frame_paths.len());
    let mut ref_w = 0_usize;
    let mut ref_h = 0_usize;
    for item in raw_decoded.into_iter().flatten() {
        let (fw, fh, pix, exp_prod, exif_meta) = item;
        if ref_w == 0 {
            ref_w = fw;
            ref_h = fh;
        } else if fw != ref_w || fh != ref_h {
            continue;
        }
        decoded_frames.push((pix, exp_prod, exif_meta));
    }
    let decode_ms = t_dec.elapsed().as_millis() as u64;

    if decoded_frames.is_empty() || ref_w < 8 || ref_h < 8 {
        return HdrMergeReport::failure(frame_paths.len(), "no valid JPEG frames decoded");
    }

    // 2. Pick sharpest 0EV frame as reference and build its sqrt(luma) alignment pyramid
    let t_aln = Instant::now();
    let base_exp = decoded_frames[0].1;
    let mut ref_idx = 0_usize;
    let mut best_sharp = -1.0_f32;
    let mut ref_l0_s0: Option<(Vec<f32>, Vec<u8>, usize, usize)> = None;
    for (i, (pix, exp, _)) in decoded_frames.iter().enumerate() {
        let ratio = (*exp / base_exp.max(1e-9)).clamp(0.01, 100.0);
        if (0.82..=1.22).contains(&ratio) {
            let (l0, s0, w2, h2) = build_half_luma_from_rgb(pix, ref_w, ref_h, 1.0);
            let sh = compute_half_luma_sharpness(&l0, &s0, w2, h2);
            if sh > best_sharp {
                best_sharp = sh;
                ref_idx = i;
                ref_l0_s0 = Some((l0, s0, w2, h2));
            }
        }
    }
    let (ref_l0, ref_s0, hw, hh) = ref_l0_s0
        .unwrap_or_else(|| build_half_luma_from_rgb(&decoded_frames[ref_idx].0, ref_w, ref_h, 1.0));

    let ref_exp = decoded_frames[ref_idx].1;
    let ref_pyr = RefAlignPyramid::build(ref_l0, ref_s0, hw, hh);

    // Estimate sqrt-domain alignment noise std from ref_pyr.ref_l0 (for align_half_luma_pyramid)
    let mut align_noise_diffs: Vec<f32> = Vec::with_capacity(1024);
    let r_l0 = &ref_pyr.ref_l0;
    let step_y = (hh / 32).max(1);
    let step_x = (hw / 32).max(2);
    let mut y = 1;
    while y + 1 < hh {
        let mut x = 1;
        while x + 2 < hw {
            let v0 = r_l0[y * hw + x];
            let v1 = r_l0[y * hw + x + 1];
            if v0 > 0.18 && v0 < 0.86 && v1 > 0.18 && v1 < 0.86 {
                align_noise_diffs.push((v1 - v0).abs() * 0.7071);
            }
            x += step_x;
        }
        y += step_y;
    }
    let align_noise_std = if align_noise_diffs.len() >= 16 {
        align_noise_diffs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        (align_noise_diffs[align_noise_diffs.len() / 2] * 1.4826).clamp(0.002, 0.08)
    } else {
        0.010
    };
    let sigma_read_sq = (align_noise_std * align_noise_std).max(1e-5);
    let shot_slope = 0.0015_f32;

    // Estimate linear Rec.2020 noise std from ref_rgb (for linear-domain fusion ghost_sigma_base)
    let mut lin_noise_diffs: Vec<f32> = Vec::with_capacity(1024);
    let ref_rgb_est = &decoded_frames[ref_idx].0;
    let lstep_y = (ref_h / 32).max(1);
    let lstep_x = (ref_w / 32).max(2);
    let mut ly = 1;
    while ly + 1 < ref_h {
        let mut lx = 1;
        while lx + 2 < ref_w {
            let v0 = rec2020_luma(ref_rgb_est[ly * ref_w + lx]);
            let v1 = rec2020_luma(ref_rgb_est[ly * ref_w + lx + 1]);
            if v0 > 0.04 && v0 < 0.75 && v1 > 0.04 && v1 < 0.75 {
                lin_noise_diffs.push((v1 - v0).abs() * 0.7071);
            }
            lx += lstep_x;
        }
        ly += lstep_y;
    }
    let ref_noise_std = if lin_noise_diffs.len() >= 16 {
        lin_noise_diffs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        (lin_noise_diffs[lin_noise_diffs.len() / 2] * 1.4826).clamp(0.002, 0.08)
    } else {
        0.008
    };

    // 3. Align all other frames to ref_idx and classify roles
    struct AcceptedJpegFrame {
        frame_idx: usize,
        role: FrameRole,
        emp_gain: f32,
        gain_conf: f32,
        aln: TileAlignment,
        denoised_hl_rgb: Option<Vec<[f32; 3]>>,
        shadow_curve: Option<ShadowToneCurve>,
        highlight_curve: Option<HighlightToneCurve>,
    }
    let mut accepted: Vec<AcceptedJpegFrame> = Vec::new();
    let mut frame_aligned_ratios: Vec<f32> = Vec::with_capacity(decoded_frames.len());
    let mut empirical_gain_ratios: Vec<f32> = Vec::with_capacity(decoded_frames.len());
    let mut dropped_frames = 0_usize;
    let mut highlight_dropped = 0_usize;
    let mut shadow_dropped = 0_usize;

    for i in 0..decoded_frames.len() {
        if i == ref_idx {
            frame_aligned_ratios.push(1.0);
            empirical_gain_ratios.push(1.0);
            continue;
        }
        let alt_exp = decoded_frames[i].1;
        let gain_to_ref = (ref_exp / alt_exp.max(1e-9)).clamp(1.0 / 128.0, 128.0);
        let role = FrameRole::from_gain_to_ref(gain_to_ref);
        let (alt_l0, alt_s0, _, _) =
            build_half_luma_from_rgb(&decoded_frames[i].0, ref_w, ref_h, gain_to_ref);
        let mut aln = align_half_luma_pyramid(
            &ref_pyr,
            &alt_l0,
            &alt_s0,
            gain_to_ref,
            sigma_read_sq,
            shot_slope,
        );
        frame_aligned_ratios.push(aln.aligned_ratio);

        let keep_ratio = match role {
            FrameRole::Base0Ev => aln.aligned_ratio >= 0.30,
            FrameRole::HighlightMinusEv => {
                aln.aligned_ratio >= 0.25
                    || aln.highlight_zone_ratio >= 0.25
                    || aln.highlight_silhouette_overlap >= 0.45
            }
            FrameRole::ShadowPlusEv => aln.aligned_ratio >= 0.25 || aln.shadow_zone_ratio >= 0.25,
        };
        let keep = keep_ratio && regularize_jpeg_tile_alignment(&mut aln, role);
        if !keep {
            dropped_frames += 1;
            match role {
                FrameRole::HighlightMinusEv => highlight_dropped += 1,
                FrameRole::ShadowPlusEv => shadow_dropped += 1,
                FrameRole::Base0Ev => {}
            }
            empirical_gain_ratios.push(gain_to_ref);
            continue;
        }
        let (emp_gain, gain_conf) = match role {
            FrameRole::Base0Ev => (gain_to_ref.clamp(0.85, 1.18), 1.0_f32),
            FrameRole::HighlightMinusEv => estimate_jpeg_empirical_gain(
                &decoded_frames[ref_idx].0,
                &decoded_frames[i].0,
                ref_w,
                ref_h,
                &aln,
                gain_to_ref,
                true,
            ),
            FrameRole::ShadowPlusEv => estimate_jpeg_empirical_gain(
                &decoded_frames[ref_idx].0,
                &decoded_frames[i].0,
                ref_w,
                ref_h,
                &aln,
                gain_to_ref,
                false,
            ),
        };
        let denoised_hl_rgb = if role == FrameRole::HighlightMinusEv && emp_gain >= 2.2 {
            Some(denoise_jpeg_highlight_frame_chroma(
                &decoded_frames[i].0,
                ref_w,
                ref_h,
                emp_gain,
            ))
        } else {
            None
        };
        let shadow_curve = if role == FrameRole::ShadowPlusEv {
            Some(estimate_jpeg_shadow_tone_curve(
                &decoded_frames[ref_idx].0,
                &decoded_frames[i].0,
                ref_w,
                ref_h,
                &aln,
                emp_gain,
            ))
        } else {
            None
        };
        let highlight_curve = if role == FrameRole::HighlightMinusEv {
            Some(estimate_jpeg_highlight_tone_curve(
                &decoded_frames[ref_idx].0,
                &decoded_frames[i].0,
                ref_w,
                ref_h,
                &aln,
                emp_gain,
            ))
        } else {
            None
        };
        empirical_gain_ratios.push(emp_gain);
        accepted.push(AcceptedJpegFrame {
            frame_idx: i,
            role,
            emp_gain,
            gain_conf,
            aln,
            denoised_hl_rgb,
            shadow_curve,
            highlight_curve,
        });
    }
    let align_ms = t_aln.elapsed().as_millis() as u64;

    // 4. Multi-frame fusion in Linear Rec.2020 (anchored to 0EV reference with impulse consensus)
    let t_fus = Instant::now();
    let max_peak_cap = max_extend_stops.clamp(0.5, 12.0).exp2();
    let ref_rgb = &decoded_frames[ref_idx].0;

    let base_frames: Vec<&AcceptedJpegFrame> = accepted
        .iter()
        .filter(|f| f.role == FrameRole::Base0Ev)
        .collect();
    let shadow_frames: Vec<&AcceptedJpegFrame> = accepted
        .iter()
        .filter(|f| f.role == FrameRole::ShadowPlusEv)
        .collect();
    let mut highlight_frames: Vec<&AcceptedJpegFrame> = accepted
        .iter()
        .filter(|f| f.role == FrameRole::HighlightMinusEv)
        .collect();
    // Shallowest underexposure first, deepest last
    highlight_frames.sort_by(|a, b| {
        a.emp_gain
            .partial_cmp(&b.emp_gain)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let ghost_sigma_base = (ref_noise_std * 3.5).clamp(0.015, 0.08);
    let mut merged_rgb = vec![[0.0_f32; 3]; ref_w * ref_h];

    merged_rgb
        .par_chunks_mut(ref_w)
        .enumerate()
        .for_each(|(y, out_row)| {
            let yf = y as f32;
            let hy = yf * 0.5;
            for x in 0..ref_w {
                let xf = x as f32;
                let hx = xf * 0.5;
                let rp = ref_rgb[y * ref_w + x];
                let r_lum = rec2020_luma(rp);

                // Step A (Round 155): 4x 0EV spatio-temporal consensus denoise.
                // Collect aligned 0EV alternates first so we can detect single-frame black speckles
                // or structured ISP impulse dots even when they appear in `ref_idx`.
                let mut alt_rgbs = [[0.0_f32; 3]; 8];
                let mut alt_confs = [0.0_f32; 8];
                let mut alt_lums = [0.0_f32; 8];
                let mut alt_cnt = 0_usize;
                let mut strong_cnt = 0_usize;

                for bf in &base_frames {
                    if alt_cnt >= 8 {
                        break;
                    }
                    let (dx, dy, conf) = sample_tile_shift_and_conf(&bf.aln, hx, hy);
                    if conf < 0.20 {
                        continue;
                    }
                    let ap_raw = sample_rgb_bilinear(
                        &decoded_frames[bf.frame_idx].0,
                        ref_w,
                        ref_h,
                        xf + dx,
                        yf + dy,
                    );
                    let ap = [
                        ap_raw[0] * bf.emp_gain,
                        ap_raw[1] * bf.emp_gain,
                        ap_raw[2] * bf.emp_gain,
                    ];
                    let orient_g = jpeg_grad_orient_gate(
                        ref_rgb,
                        &decoded_frames[bf.frame_idx].0,
                        ref_w,
                        ref_h,
                        x,
                        y,
                        dx,
                        dy,
                        bf.emp_gain,
                        (ref_noise_std * 4.5).clamp(0.04, 0.14),
                    );
                    let eff_conf = conf * orient_g;
                    if eff_conf < 0.15 {
                        continue;
                    }
                    alt_rgbs[alt_cnt] = ap;
                    alt_confs[alt_cnt] = eff_conf;
                    alt_lums[alt_cnt] = rec2020_luma(ap);
                    if eff_conf >= 0.35 {
                        strong_cnt += 1;
                    }
                    alt_cnt += 1;
                }

                let mut anchor_rgb = rp;
                let mut ref_weight = 1.0_f32;
                let ghost_sig = ghost_sigma_base + 0.06 * r_lum;

                if strong_cnt >= 2 {
                    let mut s_lums = [0.0_f32; 8];
                    let mut s_r = [0.0_f32; 8];
                    let mut s_g = [0.0_f32; 8];
                    let mut s_b = [0.0_f32; 8];
                    let mut sn = 0_usize;
                    let mut min_l = f32::INFINITY;
                    let mut max_l = f32::NEG_INFINITY;
                    for k in 0..alt_cnt {
                        if alt_confs[k] >= 0.35 {
                            let l = alt_lums[k];
                            s_lums[sn] = l;
                            s_r[sn] = alt_rgbs[k][0];
                            s_g[sn] = alt_rgbs[k][1];
                            s_b[sn] = alt_rgbs[k][2];
                            if l < min_l {
                                min_l = l;
                            }
                            if l > max_l {
                                max_l = l;
                            }
                            sn += 1;
                        }
                    }
                    let alt_med_lum = median_small(&mut s_lums[..sn]);
                    let alt_spread = max_l - min_l;
                    let consensus_tol = (ghost_sig * 1.45 + 0.03 * alt_med_lum).max(0.035);
                    let dev_from_alt = (r_lum - alt_med_lum).abs();
                    let impulse_thresh = (ghost_sig * 0.75 + 0.02 * alt_med_lum).max(0.018);

                    // Round 163: Never allow Step A impulse cancellation to replace a bright
                    // highlight edge pixel (r_lum >= 0.55 and brighter than alternates) with dark
                    // shifted alternates, which otherwise punches 1px black rims around front-cam highlights.
                    let is_bright_highlight_edge = r_lum >= 0.55 && r_lum > alt_med_lum;
                    if !is_bright_highlight_edge && alt_spread <= consensus_tol && dev_from_alt > impulse_thresh {
                        // Verify spatial isolation in ref_rgb so real moving objects (spatially
                        // coherent across 3x3) keep ref_rgb anchor while isolated black speckles
                        // or structured ISP dots in ref_rgb are cancelled by the clean alternates.
                        let nbr_med = ref_3x3_neighbor_median_luma(ref_rgb, ref_w, ref_h, x, y);
                        let spatial_dev = (r_lum - nbr_med).abs();
                        let nbr_to_alt = (nbr_med - alt_med_lum).abs();
                        if spatial_dev > (0.012 + 0.05 * nbr_med) && nbr_to_alt < dev_from_alt * 0.65
                        {
                            anchor_rgb = [
                                median_small(&mut s_r[..sn]),
                                median_small(&mut s_g[..sn]),
                                median_small(&mut s_b[..sn]),
                            ];
                            ref_weight = 0.05;
                        }
                    }
                }

                let anchor_lum = rec2020_luma(anchor_rgb);
                let eff_ghost_sig = ghost_sigma_base + 0.06 * anchor_lum;
                let inv_2sig2 = 1.0 / (2.0 * eff_ghost_sig * eff_ghost_sig);

                let mut acc = [
                    rp[0] * ref_weight,
                    rp[1] * ref_weight,
                    rp[2] * ref_weight,
                ];
                let mut wsum = ref_weight;

                for k in 0..alt_cnt {
                    let ap = alt_rgbs[k];
                    let conf = alt_confs[k];
                    let diff = (ap[0] - anchor_rgb[0])
                        .abs()
                        .max((ap[1] - anchor_rgb[1]).abs())
                        .max((ap[2] - anchor_rgb[2]).abs());
                    let mut w = conf * (-diff * diff * inv_2sig2).exp();
                    // Extra suppression if an alternate frame has an isolated dark speckle relative
                    // to the clean consensus anchor.
                    let dark_drop = anchor_lum - alt_lums[k];
                    if dark_drop > eff_ghost_sig * 0.85 {
                        w *= 0.25;
                    }
                    acc[0] += ap[0] * w;
                    acc[1] += ap[1] * w;
                    acc[2] += ap[2] * w;
                    wsum += w;
                }
                let mut base_0ev = [acc[0] / wsum, acc[1] / wsum, acc[2] / wsum];

                // Step B (Round 155): +EV shadow extension with smooth confidence gate and
                // monotone shadow tone-curve matching to eliminate hair/sofa shadow seams.
                let lum_0ev = rec2020_luma(base_0ev);
                if !shadow_frames.is_empty() && lum_0ev < 0.14 {
                    let w_zone = smoothstep_f32(0.14, 0.02, lum_0ev);
                    let mut sh_acc = [0.0_f32; 3];
                    let mut sh_wsum = 0.0_f32;
                    let mut sh_best_gate = 0.0_f32;
                    for sf in &shadow_frames {
                        let (dx, dy, conf) = sample_tile_shift_and_conf(&sf.aln, hx, hy);
                        let conf_w = smoothstep_f32(0.20, 0.55, conf);
                        if conf_w <= 1e-4 {
                            continue;
                        }
                        let ap_raw = sample_rgb_bilinear(
                            &decoded_frames[sf.frame_idx].0,
                            ref_w,
                            ref_h,
                            xf + dx,
                            yf + dy,
                        );
                        let a_peak = ap_raw[0].max(ap_raw[1]).max(ap_raw[2]);
                        let unsat = smoothstep_f32(0.92, 0.72, a_peak);
                        if unsat <= 1e-4 {
                            continue;
                        }
                        let ap = if let Some(ref curve) = sf.shadow_curve {
                            curve.map_rgb(ap_raw)
                        } else {
                            [
                                ap_raw[0] * sf.emp_gain,
                                ap_raw[1] * sf.emp_gain,
                                ap_raw[2] * sf.emp_gain,
                            ]
                        };
                        let luma_diff = (rec2020_luma(ap) - lum_0ev).abs();
                        let rgb_diff = (ap[0] - base_0ev[0])
                            .abs()
                            .max((ap[1] - base_0ev[1]).abs())
                            .max((ap[2] - base_0ev[2]).abs());
                        let diff = luma_diff.max(rgb_diff * 0.75);
                        let g_sig = (0.020 + 0.20 * lum_0ev).max(0.016);
                        let ghost = (-diff * diff / (2.0 * g_sig * g_sig)).exp();
                        let orient_g = jpeg_grad_orient_gate(
                            ref_rgb,
                            &decoded_frames[sf.frame_idx].0,
                            ref_w,
                            ref_h,
                            x,
                            y,
                            dx,
                            dy,
                            sf.emp_gain,
                            (0.025 + 0.12 * lum_0ev).clamp(0.025, 0.08),
                        );
                        let gate = conf_w * unsat * ghost * orient_g;
                        if gate <= 1e-4 {
                            continue;
                        }
                        sh_acc[0] += ap[0] * gate;
                        sh_acc[1] += ap[1] * gate;
                        sh_acc[2] += ap[2] * gate;
                        sh_wsum += gate;
                        if gate > sh_best_gate {
                            sh_best_gate = gate;
                        }
                    }
                    if sh_wsum > 1e-4 && sh_best_gate > 1e-4 {
                        let sh_est = [
                            sh_acc[0] / sh_wsum,
                            sh_acc[1] / sh_wsum,
                            sh_acc[2] / sh_wsum,
                        ];
                        let alpha = (w_zone * sh_best_gate * 0.80).clamp(0.0, 0.80);
                        base_0ev[0] = base_0ev[0] * (1.0 - alpha) + sh_est[0] * alpha;
                        base_0ev[1] = base_0ev[1] * (1.0 - alpha) + sh_est[1] * alpha;
                        base_0ev[2] = base_0ev[2] * (1.0 - alpha) + sh_est[2] * alpha;
                    }
                }

                out_row[x] = [base_0ev[0].max(0.0), base_0ev[1].max(0.0), base_0ev[2].max(0.0)];
            }
        });

    // Step C (Round 163): Shoulder-matched -EV highlight extension with 5x5 edge-aware weight
    // feathering and monotonic non-darkening floor.
    // 1. Widens handoff shoulder from [0.91, 0.985] (0.11 EV) to [0.68, 0.96] (~0.50 EV).
    // 2. Uses HighlightToneCurve + conservative WB alignment to match OEM 0EV skin highlights.
    // 3. Prevents -EV narrower PSF/motion from darkening 0EV highlight rims (no 1px black outline).
    // 4. Feathers eff_w_hl spatially so smooth skin gradients have zero hard contour lines.
    if !highlight_frames.is_empty() {
        let total_px = ref_w * ref_h;
        let mut hl_cand_rgb = vec![[0.0_f32; 3]; total_px];
        let mut hl_raw_w = vec![0.0_f32; total_px];
        let any_hl_active = std::sync::atomic::AtomicBool::new(false);

        hl_cand_rgb
            .par_chunks_mut(ref_w)
            .zip(hl_raw_w.par_chunks_mut(ref_w))
            .enumerate()
            .for_each(|(y, (cand_row, w_row))| {
                let yf = y as f32;
                let hy = yf * 0.5;
                let row_off = y * ref_w;
                let mut row_has_hl = false;
                for x in 0..ref_w {
                    let base_0ev = merged_rgb[row_off + x];
                    let peak_0ev = base_0ev[0].max(base_0ev[1]).max(base_0ev[2]);
                    if peak_0ev <= 0.86 {
                        cand_row[x] = base_0ev;
                        w_row[x] = 0.0;
                        continue;
                    }
                    let xf = x as f32;
                    let hx = xf * 0.5;
                    let w_hl = smoothstep_f32(0.86, 0.99, peak_0ev);
                    let mut hl_acc = [0.0_f32; 3];
                    let mut hl_wsum = 0.0_f32;
                    let mut hl_best_gate = 0.0_f32;
                    let mut shallow_covered = 0.0_f32;

                    for (h_idx, hf) in highlight_frames.iter().enumerate() {
                        let (dx, dy, conf) = sample_tile_shift_and_conf(&hf.aln, hx, hy);
                        let conf_w = smoothstep_f32(0.12, 0.35, conf);
                        if conf_w <= 1e-4 {
                            continue;
                        }
                        let src_buf: &[[f32; 3]] = hf
                            .denoised_hl_rgb
                            .as_deref()
                            .unwrap_or(&decoded_frames[hf.frame_idx].0);
                        let ap_raw = sample_rgb_bilinear(src_buf, ref_w, ref_h, xf + dx, yf + dy);
                        let a_peak = ap_raw[0].max(ap_raw[1]).max(ap_raw[2]);
                        let is_deepest = h_idx + 1 == highlight_frames.len();
                        let unsat = if is_deepest {
                            1.0_f32
                        } else {
                            smoothstep_f32(0.93, 0.78, a_peak)
                        };
                        if unsat <= 1e-4 {
                            continue;
                        }
                        let ap = if let Some(ref curve) = hf.highlight_curve {
                            curve.map_rgb(ap_raw, max_peak_cap)
                        } else {
                            [
                                (ap_raw[0] * hf.emp_gain).min(max_peak_cap),
                                (ap_raw[1] * hf.emp_gain).min(max_peak_cap),
                                (ap_raw[2] * hf.emp_gain).min(max_peak_cap),
                            ]
                        };
                        // Reject dark moving-object occlusion or narrower -EV bloom rim
                        let a_scaled_peak = ap[0].max(ap[1]).max(ap[2]);
                        let bright_gate =
                            smoothstep_f32(peak_0ev * 0.42, peak_0ev * 0.80, a_scaled_peak);
                        if bright_gate <= 1e-4 {
                            continue;
                        }
                        let deep_suppress = (1.0_f32 - shallow_covered).clamp(0.0, 1.0);
                        if deep_suppress <= 1e-4 {
                            break;
                        }
                        let g = hf.emp_gain.max(1.0);
                        let snr_w = hf.gain_conf / (g * g);
                        // Round 199: On unclipped shoulder pixels, check normalized RGB chroma
                        // agreement so misaligned moving bright edges fall back cleanly to 0EV.
                        let chroma_gate = if peak_0ev >= 0.25
                            && peak_0ev < 0.96
                            && a_scaled_peak > 1e-4
                        {
                            let mut max_cdiff = 0.0_f32;
                            for c in 0..3_usize {
                                let d = (base_0ev[c] / peak_0ev - ap[c] / a_scaled_peak).abs();
                                if d > max_cdiff {
                                    max_cdiff = d;
                                }
                            }
                            let clip_relax = smoothstep_f32(0.88, 0.96, peak_0ev);
                            (1.0_f32 - smoothstep_f32(0.28, 0.55, max_cdiff)).max(clip_relax)
                        } else {
                            1.0_f32
                        };
                        let upper_gate = if peak_0ev < 0.72 {
                            let clip_relax = smoothstep_f32(0.55, 0.72, peak_0ev);
                            let u_lo = peak_0ev * 1.85 + 0.15;
                            let u_hi = peak_0ev * 2.80 + 0.25;
                            (1.0_f32 - smoothstep_f32(u_lo, u_hi, a_scaled_peak)).max(clip_relax)
                        } else {
                            1.0_f32
                        };
                        let orient_gate = if peak_0ev < 0.92 {
                            let clip_relax = smoothstep_f32(0.86, 0.92, peak_0ev);
                            jpeg_grad_orient_gate(
                                ref_rgb,
                                src_buf,
                                ref_w,
                                ref_h,
                                x,
                                y,
                                dx,
                                dy,
                                hf.emp_gain,
                                0.06,
                            )
                            .max(clip_relax)
                        } else {
                            1.0_f32
                        };
                        let gate_strength =
                            conf_w * unsat * bright_gate * chroma_gate * upper_gate * orient_gate;
                        let w = gate_strength * deep_suppress * snr_w;
                        hl_acc[0] += ap[0] * w;
                        hl_acc[1] += ap[1] * w;
                        hl_acc[2] += ap[2] * w;
                        hl_wsum += w;
                        if gate_strength > hl_best_gate {
                            hl_best_gate = gate_strength;
                        }
                        shallow_covered =
                            (shallow_covered + gate_strength * hf.gain_conf).min(1.0);
                    }

                    if hl_wsum > 1e-8 && hl_best_gate > 1e-4 {
                        let mut hl_est = [
                            hl_acc[0] / hl_wsum,
                            hl_acc[1] / hl_wsum,
                            hl_acc[2] / hl_wsum,
                        ];
                        // Non-darkening highlight floor: -EV highlight recovery must never punch a
                        // dark ring/outline darker than clean 0EV on highlight boundaries or skin.
                        let base_lum = rec2020_luma(base_0ev);
                        let hl_lum = rec2020_luma(hl_est);
                        let hl_peak = hl_est[0].max(hl_est[1]).max(hl_est[2]);
                        let mut eff_w_hl = (w_hl * hl_best_gate).clamp(0.0, 1.0);
                        if hl_peak < peak_0ev * 0.98 && hl_peak > 1e-4 {
                            // Smoothly pull back weight if -EV is significantly darker (edge PSF mismatch)
                            let non_drop_w = smoothstep_f32(peak_0ev * 0.72, peak_0ev * 0.98, hl_peak);
                            eff_w_hl *= non_drop_w;
                        }
                        if hl_lum > 1e-4 && hl_lum < base_lum * 0.98 {
                            let lift = (base_lum * 0.98 / hl_lum).min(1.35);
                            hl_est = [
                                (hl_est[0] * lift).min(max_peak_cap),
                                (hl_est[1] * lift).min(max_peak_cap),
                                (hl_est[2] * lift).min(max_peak_cap),
                            ];
                        }
                        cand_row[x] = hl_est;
                        w_row[x] = eff_w_hl;
                        if eff_w_hl > 1e-4 {
                            row_has_hl = true;
                        }
                    } else {
                        cand_row[x] = base_0ev;
                        w_row[x] = 0.0;
                    }
                }
                if row_has_hl {
                    any_hl_active.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });

        if any_hl_active.load(std::sync::atomic::Ordering::Relaxed) {
            // Edge-aware 5x5 spatial feathering of hl_raw_w so smooth skin highlights transition
            // with C1 visual continuity without bleeding across steep lamp-to-dark edges.
            const K5: [f32; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
            let base_luma_buf: Vec<f32> = merged_rgb.par_iter().map(|&p| rec2020_luma(p)).collect();
            let mut hl_w_h = vec![0.0_f32; total_px];
            let inv_2sig2 = 1.0_f32 / (2.0_f32 * 0.16_f32 * 0.16_f32);

            hl_w_h
                .par_chunks_mut(ref_w)
                .enumerate()
                .for_each(|(y, dst_row)| {
                    let row_off = y * ref_w;
                    let wi = ref_w as isize;
                    for x in 0..ref_w {
                        let wc = hl_raw_w[row_off + x];
                        let lc = base_luma_buf[row_off + x];
                        if wc <= 1e-5 && lc < 0.55 {
                            dst_row[x] = 0.0;
                            continue;
                        }
                        let mut acc = 0.0_f32;
                        let mut wsum = 0.0_f32;
                        for (ki, dx) in (-2_isize..=2).enumerate() {
                            let nx = (x as isize + dx).clamp(0, wi - 1) as usize;
                            let dl = base_luma_buf[row_off + nx] - lc;
                            let rw = (-dl * dl * inv_2sig2).exp();
                            let kw = K5[ki] * rw;
                            acc += hl_raw_w[row_off + nx] * kw;
                            wsum += kw;
                        }
                        dst_row[x] = if wsum > 1e-6 { acc / wsum } else { wc };
                    }
                });

            merged_rgb
                .par_chunks_mut(ref_w)
                .enumerate()
                .for_each(|(y, out_row)| {
                    let row_off = y * ref_w;
                    let hi = ref_h as isize;
                    for x in 0..ref_w {
                        let base_0ev = out_row[x];
                        let peak_0ev = base_0ev[0].max(base_0ev[1]).max(base_0ev[2]);
                        if peak_0ev <= 0.855 {
                            continue;
                        }
                        let lc = base_luma_buf[row_off + x];
                        let mut acc = 0.0_f32;
                        let mut wsum = 0.0_f32;
                        for (ki, dy) in (-2_isize..=2).enumerate() {
                            let ny = (y as isize + dy).clamp(0, hi - 1) as usize;
                            let nidx = ny * ref_w + x;
                            let dl = base_luma_buf[nidx] - lc;
                            let rw = (-dl * dl * inv_2sig2).exp();
                            let kw = K5[ki] * rw;
                            acc += hl_w_h[nidx] * kw;
                            wsum += kw;
                        }
                        let w_smooth = if wsum > 1e-6 {
                            (acc / wsum).clamp(0.0, 1.0)
                        } else {
                            hl_raw_w[row_off + x]
                        };
                        // Gate feathered weight to stay strictly 0 outside the highlight shoulder
                        // and allow full recovery inside clipped 0EV cores (peak_0ev >= 0.96).
                        let shoulder_gate = smoothstep_f32(0.855, 0.92, peak_0ev);
                        let eff_w = if peak_0ev >= 0.97 {
                            w_smooth.max(hl_raw_w[row_off + x])
                        } else {
                            w_smooth * shoulder_gate
                        };
                        if eff_w > 1e-5 {
                            let hl_est = hl_cand_rgb[row_off + x];
                            out_row[x] = [
                                (base_0ev[0] * (1.0 - eff_w) + hl_est[0] * eff_w).max(0.0),
                                (base_0ev[1] * (1.0 - eff_w) + hl_est[1] * eff_w).max(0.0),
                                (base_0ev[2] * (1.0 - eff_w) + hl_est[2] * eff_w).max(0.0),
                            ];
                        }
                    }
                });
        }
    }
    let fusion_ms = t_fus.elapsed().as_millis() as u64;

    // 5. Write standard Adobe DNG 1.4 32-bit float RGGB Bayer CFA `.pmdng` (`PMHDRv3`)
    let t_enc = Instant::now();
    let merged_frames = 1 + accepted.len();
    let mut out_exif = decoded_frames[ref_idx].2.clone();
    out_exif.merged_frame_count = Some(merged_frames as u32);
    if out_exif.software.is_none() {
        out_exif.software = Some("Photon Meteor Camera JPEG-HDR".to_string());
    }

    let (_, _, baseline_ev, _) = match crate::double_exposure::write_bayer_float32_rec2020_dng_with_meta(
        out_dng_path,
        ref_w as u32,
        ref_h as u32,
        &merged_rgb,
        Some(&out_exif),
    ) {
        Ok(v) => v,
        Err(e) => {
            return HdrMergeReport::failure(frame_paths.len(), format!("write pmdng failed: {e}"))
        }
    };
    let encode_ms = t_enc.elapsed().as_millis() as u64;

    HdrMergeReport {
        ok: true,
        input_frames: frame_paths.len(),
        merged_frames,
        dropped_frames,
        headroom_stops: baseline_ev,
        frame_aligned_ratios,
        ref_noise_std,
        merged_noise_std: ref_noise_std / ((1 + base_frames.len()) as f32).sqrt(),
        post_merge_snr_db: 99.0,
        empirical_gain_ratios,
        dng_white_level: 1,
        dng_baseline_exposure: baseline_ev,
        highlight_dropped,
        shadow_dropped,
        base_partial_frames: 0,
        elapsed_ms: t_total.elapsed().as_millis() as u64,
        decode_ms,
        align_ms,
        fusion_ms,
        encode_ms,
        highlight_black_hole_px: 0,
        highlight_zipper_score: 0.0,
        highlight_magenta_cells: 0,
        hot_pixel_suppressed_total: 0,
        alt_black_offset_max_dn: 0.0,
        width: ref_w,
        height: ref_h,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdr_merge::read_pm_hdr_info;

    fn lin_to_srgb_u8(v: f32) -> u8 {
        let c = v.clamp(0.0, 1.0);
        let s = if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0).round().clamp(0.0, 255.0) as u8
    }

    #[test]
    fn round149_jpeg_hdr_merge_to_bayer_pmdng_preserves_0ev_recovers_hl_and_denoises_shadows() {
        let dir = std::env::temp_dir().join(format!("pm_r149_jpg_hdr_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let w = 128_u32;
        let h = 128_u32;

        // Build a synthetic HDR scene in Linear Rec.2020:
        // - Midtone neutral + color patches (must match 0EV visually)
        // - Deep shadow patch (linear 0.008 -> 8-bit quantized/noisy in 0EV, clean in +3EV)
        // - Clipped highlight lamp (linear 6.0 -> clipped to 255 in 0EV, clean in -3EV & -6EV)
        let scene_at = |x: f32, y: f32| -> [f32; 3] {
            if x >= 88.0 && x < 116.0 && y >= 16.0 && y < 44.0 {
                [6.0, 5.2, 4.4] // Warm 6x highlight (> +2.5 EV)
            } else if x >= 12.0 && x < 48.0 && y >= 80.0 && y < 116.0 {
                [0.009, 0.011, 0.014] // Deep shadow
            } else if x >= 56.0 && x < 116.0 && y >= 64.0 && y < 116.0 {
                [0.24, 0.22, 0.19] // Midtone reference patch
            } else {
                // High-contrast alignment texture across background
                let checker = (((x as i32 / 8) + (y as i32 / 8)) & 1) as f32;
                let v = 0.06 + 0.16 * checker;
                [v, v * 0.98, v * 0.95]
            }
        };

        // 4x 0EV + 1x +3EV + 1x -3EV + 1x -6EV (exact standard 7-frame allocation!)
        let specs: &[(f32, f32, f32, u64)] = &[
            (1.0, 0.0, 0.0, 11),
            (1.0, 2.0, 0.0, 22),
            (1.0, -2.0, 2.0, 33),
            (1.0, 0.0, -2.0, 44),
            (8.0, 2.0, 2.0, 55),      // +3 EV shadow bracket
            (0.125, -2.0, 0.0, 66),   // -3 EV highlight bracket
            (0.015625, 0.0, 2.0, 77), // -6 EV deep highlight bracket
        ];

        let mut paths = Vec::new();
        let mut exp_prods = Vec::new();
        for (i, &(exp_scale, sx, sy, seed)) in specs.iter().enumerate() {
            let mut img = image::RgbImage::new(w, h);
            let mut rng = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            for y in 0..h {
                for x in 0..w {
                    let p = scene_at(
                        (x as f32 - sx).clamp(0.0, (w - 1) as f32),
                        (y as f32 - sy).clamp(0.0, (h - 1) as f32),
                    );
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let n = (((rng >> 40) as f32 / ((1_u32 << 24) as f32)) - 0.5) * 0.016;
                    img.put_pixel(
                        x,
                        y,
                        image::Rgb([
                            lin_to_srgb_u8(p[0] * exp_scale + n),
                            lin_to_srgb_u8(p[1] * exp_scale + n),
                            lin_to_srgb_u8(p[2] * exp_scale + n),
                        ]),
                    );
                }
            }
            let fp = dir.join(format!("frame_{i}.jpg"));
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img))
                .unwrap();
            std::fs::write(&fp, out).unwrap();
            paths.push(fp);
            exp_prods.push(exp_scale);
        }

        let out_pmdng = dir.join("merged_from_jpg.pmdng");
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let rep = merge_jpeg_burst_to_pmdng(&path_refs, Some(&exp_prods), &out_pmdng, 6.0);
        assert!(rep.ok, "jpeg hdr merge failed: {:?}", rep.error);
        assert_eq!(rep.input_frames, 7);
        assert!(
            rep.merged_frames >= 6,
            "expected >=6 merged frames, got {}",
            rep.merged_frames
        );
        assert!(
            rep.headroom_stops >= 2.25,
            "expected highlight headroom >= 2.25 EV, got {}",
            rep.headroom_stops
        );

        // Verify output is a standard Bayer Float32 PMHDRv3 .pmdng readable by decode_image_file
        let info = read_pm_hdr_info(&out_pmdng);
        assert!(info.is_some(), "missing PMHDRv3 footer");
        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");
        assert_eq!((dec.width, dec.height), (w, h));

        // 1. Midtone visual consistency with 0EV (within ~6% accounting for sRGB->Rec.2020 + Bayer roundtrip)
        let mid_px = dec.linear_rec2020[(90 * w + 86) as usize];
        let mid_luma = rec2020_luma(mid_px);
        assert!(
            (mid_luma - 0.22).abs() < 0.035,
            "0EV midtone luminance drifted: expected ~0.22, got {mid_luma:.4} ({mid_px:?})"
        );

        // 2. Highlight recovery well above 1.0 (true scene is ~5.2)
        let hl_px = dec.linear_rec2020[(30 * w + 102) as usize];
        let hl_luma = rec2020_luma(hl_px);
        assert!(
            hl_luma > 3.5,
            "clipped JPEG highlight was not recovered: got {hl_luma:.3} ({hl_px:?})"
        );

        // 3. Deep shadow preserved cleanly without black crush or lift
        let sh_px = dec.linear_rec2020[(98 * w + 30) as usize];
        let sh_luma = rec2020_luma(sh_px);
        assert!(
            sh_luma > 0.004 && sh_luma < 0.025,
            "deep shadow should stay grounded around ~0.011, got {sh_luma:.4}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round150_jpeg_hdr_highlight_suppresses_chroma_speckles_and_preserves_unclipped_white() {
        let dir = std::env::temp_dir().join(format!(
            "pm_round150_jpeg_hl_speckle_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 128_u32;
        let h = 128_u32;

        // True linear scene:
        // - Background midtone: 0.24
        // - Unclipped bright white sweater patch (x in 16..56, y in 16..56): linear 0.85 (sRGB ~237, NOT clipped!)
        // - Clipped highlight patch (x in 72..112, y in 16..56): linear 2.60 (clipped in 0EV, clean in -3EV, dark/noisy in -6EV)
        // - Texture bars on bottom for stable tile alignment
        let write_frame =
            |name: &str, ev_mult: f32, chroma_noise_dn: i32, seed: u32| -> std::path::PathBuf {
                let mut rgba = vec![255_u8; (w * h * 4) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let mut base = 0.24_f32;
                        if x >= 16 && x < 56 && y >= 16 && y < 56 {
                            base = 0.85;
                        } else if x >= 72 && x < 112 && y >= 16 && y < 56 {
                            base = 2.60;
                        } else if y >= 72 && y < 116 {
                            base = if ((x / 8) + (y / 8)) % 2 == 0 {
                                0.42
                            } else {
                                0.14
                            };
                        }
                        let mut r = lin_to_srgb_u8(base * ev_mult) as i32;
                        let mut g = lin_to_srgb_u8(base * ev_mult) as i32;
                        let mut b = lin_to_srgb_u8(base * ev_mult) as i32;
                        if chroma_noise_dn > 0 {
                            let h1 = (x.wrapping_mul(73856093)
                                ^ y.wrapping_mul(19349663)
                                ^ seed.wrapping_mul(83492791))
                                % 1009;
                            let h2 = (x.wrapping_mul(19349663)
                                ^ y.wrapping_mul(83492791)
                                ^ seed.wrapping_mul(73856093))
                                % 1009;
                            let h3 = (x.wrapping_mul(83492791)
                                ^ y.wrapping_mul(73856093)
                                ^ seed.wrapping_mul(19349663))
                                % 1009;
                            let dr = (h1 as i32 % (2 * chroma_noise_dn + 1)) - chroma_noise_dn;
                            let dg = (h2 as i32 % (2 * chroma_noise_dn + 1)) - chroma_noise_dn;
                            let db = (h3 as i32 % (2 * chroma_noise_dn + 1)) - chroma_noise_dn;
                            r = (r + dr).clamp(0, 255);
                            g = (g + dg).clamp(0, 255);
                            b = (b + db).clamp(0, 255);
                        }
                        let idx = ((y * w + x) * 4) as usize;
                        rgba[idx] = r as u8;
                        rgba[idx + 1] = g as u8;
                        rgba[idx + 2] = b as u8;
                        rgba[idx + 3] = 255;
                    }
                }
                let path = dir.join(name);
                let out = crate::jpeg_enc::encode_rgb8_420_optimized(w, h, &rgba, 96).unwrap();
                std::fs::write(&path, out).unwrap();
                path
            };

        let f0 = write_frame("f0.jpg", 1.0, 0, 1);
        let f1 = write_frame("f1.jpg", 1.0, 0, 2);
        let f2 = write_frame("f2.jpg", 1.0, 0, 3);
        let f3 = write_frame("f3.jpg", 1.0, 0, 4);
        let fp = write_frame("fp.jpg", 4.0, 0, 5);
        let fm3 = write_frame("fm3.jpg", 0.125, 10, 6);
        let fm6 = write_frame("fm6.jpg", 1.0 / 64.0, 16, 7);

        let paths = [
            f0.as_path(),
            f1.as_path(),
            f2.as_path(),
            f3.as_path(),
            fp.as_path(),
            fm3.as_path(),
            fm6.as_path(),
        ];
        let exps = [1.0_f32, 1.0, 1.0, 1.0, 4.0, 0.125, 1.0 / 64.0];
        let out_pmdng = dir.join("merged_r150.pmdng");

        let report = merge_jpeg_burst_to_pmdng(&paths, Some(&exps), &out_pmdng, 6.0);
        assert!(
            report.ok,
            "merge_jpeg_burst_to_pmdng failed: {:?}",
            report.error
        );

        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");

        // 1. Unclipped bright white (0.85) MUST stay clean from 0EV (near-zero chroma deviation)
        let mut unclipped_max_chroma = 0.0_f32;
        for y in 22..50 {
            for x in 22..50 {
                let p = dec.linear_rec2020[(y * w + x) as usize];
                let cdiff = (p[0] - p[1])
                    .abs()
                    .max((p[1] - p[2]).abs())
                    .max((p[0] - p[2]).abs());
                if cdiff > unclipped_max_chroma {
                    unclipped_max_chroma = cdiff;
                }
            }
        }
        assert!(
            unclipped_max_chroma < 0.03,
            "unclipped white sweater (0.85) was polluted by -EV chroma speckles: max_chroma={unclipped_max_chroma:.4}"
        );

        // 2. Clipped highlight (2.60) recovered from noisy -3EV/-6EV must have suppressed chroma speckles
        let mut hl_luma_sum = 0.0_f32;
        let mut hl_chroma_sq_sum = 0.0_f32;
        let mut hl_cnt = 0.0_f32;
        for y in 22..50 {
            for x in 78..106 {
                let p = dec.linear_rec2020[(y * w + x) as usize];
                let l = rec2020_luma(p);
                let cdiff = (p[0] - p[1])
                    .abs()
                    .max((p[1] - p[2]).abs())
                    .max((p[0] - p[2]).abs());
                hl_luma_sum += l;
                hl_chroma_sq_sum += cdiff * cdiff;
                hl_cnt += 1.0;
            }
        }
        let hl_luma_mean = hl_luma_sum / hl_cnt;
        let hl_chroma_rms = (hl_chroma_sq_sum / hl_cnt).sqrt();
        assert!(
            hl_luma_mean > 1.8 && hl_luma_mean < 3.6,
            "clipped highlight mean luma drifted: got {hl_luma_mean:.3}"
        );
        assert!(
            hl_chroma_rms < 0.12,
            "highlight chroma speckles too strong after denoising: rms={hl_chroma_rms:.4}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round155_jpeg_hdr_cancels_reference_black_speckles_across_4x_0ev() {
        let dir = std::env::temp_dir().join(format!(
            "pm_round155_jpeg_black_speckles_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 128_u32;
        let h = 128_u32;
        let speckle_coords: &[(u32, u32)] = &[
            (28, 28),
            (36, 32),
            (44, 40),
            (52, 26),
            (32, 48),
            (48, 48),
        ];

        let write_0ev = |name: &str, inject_speckles: bool| -> std::path::PathBuf {
            let mut img = image::RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let mut v = if x >= 16 && x < 64 && y >= 16 && y < 64 {
                        0.72_f32 // Bright white fabric patch
                    } else {
                        // Alignment checkerboard texture
                        if ((x / 8) + (y / 8)) % 2 == 0 {
                            0.36
                        } else {
                            0.12
                        }
                    };
                    if inject_speckles && speckle_coords.contains(&(x, y)) {
                        v = 0.18; // Dark structured speckle in reference frame
                    }
                    let u = lin_to_srgb_u8(v);
                    img.put_pixel(x, y, image::Rgb([u, u, u]));
                }
            }
            let fp = dir.join(name);
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 98);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img))
                .unwrap();
            std::fs::write(&fp, out).unwrap();
            fp
        };

        // Frame 0 (reference) has dark speckles; frames 1..3 are clean
        let f0 = write_0ev("f0.jpg", true);
        let f1 = write_0ev("f1.jpg", false);
        let f2 = write_0ev("f2.jpg", false);
        let f3 = write_0ev("f3.jpg", false);

        let paths = [f0.as_path(), f1.as_path(), f2.as_path(), f3.as_path()];
        let exps = [1.0_f32; 4];
        let out_pmdng = dir.join("merged_r155_speckles.pmdng");
        let rep = merge_jpeg_burst_to_pmdng(&paths, Some(&exps), &out_pmdng, 4.0);
        assert!(rep.ok, "merge failed: {:?}", rep.error);

        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");
        let mut min_speckle_luma = f32::INFINITY;
        for &(sx, sy) in speckle_coords {
            let l = rec2020_luma(dec.linear_rec2020[(sy * w + sx) as usize]);
            if l < min_speckle_luma {
                min_speckle_luma = l;
            }
        }
        assert!(
            min_speckle_luma > 0.60,
            "black speckles in reference 0EV frame should be cancelled by clean alternates: min_luma={min_speckle_luma:.4}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round155_jpeg_hdr_shadow_tone_curve_smooth_without_discontinuity() {
        let dir = std::env::temp_dir().join(format!(
            "pm_round155_jpeg_shadow_seam_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 128_u32;
        let h = 128_u32;

        // Smooth shadow ramp on top half (0.005 -> 0.20) + checkerboard on bottom half for alignment.
        // Simulate OEM ISP shadow toe mismatch where +2EV frame has a lifted black floor (+0.025).
        let write_frame = |name: &str, ev_mult: f32, black_lift: f32| -> std::path::PathBuf {
            let mut img = image::RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let base = if y < 64 {
                        0.005 + 0.195 * (x as f32 / (w - 1) as f32)
                    } else if ((x / 8) + (y / 8)) % 2 == 0 {
                        0.32
                    } else {
                        0.08
                    };
                    let u = lin_to_srgb_u8(base * ev_mult + black_lift);
                    img.put_pixel(x, y, image::Rgb([u, u, u]));
                }
            }
            let fp = dir.join(name);
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 96);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img))
                .unwrap();
            std::fs::write(&fp, out).unwrap();
            fp
        };

        let f0 = write_frame("f0.jpg", 1.0, 0.0);
        let f1 = write_frame("f1.jpg", 1.0, 0.0);
        let fp = write_frame("fp.jpg", 4.0, 0.025);
        let paths = [f0.as_path(), f1.as_path(), fp.as_path()];
        let exps = [1.0_f32, 1.0, 4.0];
        let out_pmdng = dir.join("merged_r155_shadow.pmdng");
        let rep = merge_jpeg_burst_to_pmdng(&paths, Some(&exps), &out_pmdng, 4.0);
        assert!(rep.ok, "merge failed: {:?}", rep.error);

        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");
        // Verify horizontal shadow ramp along y=32 has no sudden brightness step/seam
        let row = 32 * w as usize;
        let mut max_step = 0.0_f32;
        for x in 4..(w as usize - 5) {
            let l0 = rec2020_luma(dec.linear_rec2020[row + x]);
            let l1 = rec2020_luma(dec.linear_rec2020[row + x + 1]);
            let step = (l1 - l0).abs();
            if step > max_step {
                max_step = step;
            }
        }
        assert!(
            max_step < 0.015,
            "shadow ramp exhibited a synthesis seam/discontinuity: max_step={max_step:.4}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round156_high_contrast_shifted_lamp_and_shadow_align_without_drift() {
        let dir = std::env::temp_dir().join(format!(
            "pm_round156_high_contrast_drift_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 256_u32;
        let h = 256_u32;

        // High-contrast interior scene:
        // - Bright warm bedside lamp at x=[44..88], y=[44..88] (linear [8.0, 6.8, 5.2], clipped in 0EV)
        // - Dark head silhouette at x=[112..180], y=[168..236] (linear 0.008 against 0.06 wall)
        // - Textured midtone room background for realistic alignment
        let scene_at = |x: f32, y: f32| -> [f32; 3] {
            if x >= 44.0 && x < 88.0 && y >= 44.0 && y < 88.0 {
                [8.0, 6.8, 5.2]
            } else if x >= 112.0 && x < 180.0 && y >= 168.0 && y < 236.0 {
                [0.008, 0.008, 0.009]
            } else if x >= 92.0 && x < 224.0 && y >= 28.0 && y < 120.0 {
                // Clean wall right next to the lamp (must stay midtone, never receive a drifted white ghost!)
                let subtle = 0.015 * ((x * 0.15).sin() * (y * 0.15).cos());
                [0.14 + subtle, 0.13 + subtle, 0.11 + subtle]
            } else {
                let grid = (((x as i32 / 12) + (y as i32 / 12)) & 1) as f32;
                let v = 0.055 + 0.12 * grid;
                [v, v * 0.96, v * 0.92]
            }
        };

        // Non-trivial handheld shifts across 0EV, +3EV, -3EV, -6EV
        let specs: &[(f32, f32, f32)] = &[
            (1.0, 0.0, 0.0),
            (1.0, 4.0, -2.0),
            (8.0, -6.0, 4.0),       // +3EV shadow bracket
            (0.125, 8.0, -4.0),     // -3EV highlight bracket
            (0.015625, -6.0, -4.0), // -6EV deep highlight bracket
        ];

        let mut paths = Vec::new();
        let mut exps = Vec::new();
        for (i, &(exp_scale, sx, sy)) in specs.iter().enumerate() {
            let mut img = image::RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let p = scene_at(
                        (x as f32 - sx).clamp(0.0, (w - 1) as f32),
                        (y as f32 - sy).clamp(0.0, (h - 1) as f32),
                    );
                    img.put_pixel(
                        x,
                        y,
                        image::Rgb([
                            lin_to_srgb_u8(p[0] * exp_scale),
                            lin_to_srgb_u8(p[1] * exp_scale),
                            lin_to_srgb_u8(p[2] * exp_scale),
                        ]),
                    );
                }
            }
            let fp = dir.join(format!("hc_{i}.jpg"));
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 96);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img))
                .unwrap();
            std::fs::write(&fp, out).unwrap();
            paths.push(fp);
            exps.push(exp_scale);
        }

        let out_pmdng = dir.join("merged_r156_hc.pmdng");
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let rep = merge_jpeg_burst_to_pmdng(&path_refs, Some(&exps), &out_pmdng, 6.0);
        assert!(rep.ok, "merge failed: {:?}", rep.error);
        assert!(
            rep.merged_frames >= 4,
            "expected high-contrast shifted brackets to align cleanly, got merged_frames={} ratios={:?}",
            rep.merged_frames,
            rep.frame_aligned_ratios
        );

        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");
        // 1. Lamp interior must recover > 2.5 linear highlight (well above 1.0)
        let lamp_center = rec2020_luma(dec.linear_rec2020[(66 * w + 66) as usize]);
        assert!(
            lamp_center > 2.5,
            "lamp highlight should be recovered in-place: lamp_center={lamp_center:.3}"
        );
        // 2. Wall to the right of the lamp (x=115..165, y=50..80) must remain dark/midtone (~0.13),
        //    proving zero drifted lamp ghost copy!
        let mut max_wall_luma = 0.0_f32;
        for y in 52..80 {
            for x in 115..165 {
                let l = rec2020_luma(dec.linear_rec2020[(y * w + x) as usize]);
                if l > max_wall_luma {
                    max_wall_luma = l;
                }
            }
        }
        assert!(
            max_wall_luma < 0.28,
            "wall right of lamp should have no drifted highlight ghost: max_wall_luma={max_wall_luma:.3}"
        );
        // 3. Dark silhouette interior must stay dark (no drifted bright ghost)
        let head_center = rec2020_luma(dec.linear_rec2020[(200 * w + 146) as usize]);
        assert!(
            head_center < 0.03,
            "dark silhouette should stay clean without drifted ghost: head_center={head_center:.4}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round156_dark_doorframe_straight_edge_no_wavy_warp() {
        let dir = std::env::temp_dir().join(format!(
            "pm_round156_doorframe_warp_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 256_u32;
        let h = 256_u32;

        // Crisp vertical doorframe edge at x = 96 in deep shadow (left wall 0.045, dark doorway 0.012)
        // + subtle room structure on the far right for global alignment lock.
        let scene_at = |x: f32, y: f32| -> [f32; 3] {
            if x >= 200.0 {
                let grid = (((x as i32 / 12) + (y as i32 / 12)) & 1) as f32;
                let v = 0.05 + 0.14 * grid;
                [v, v, v]
            } else if x < 96.0 {
                [0.045, 0.046, 0.044]
            } else {
                [0.012, 0.012, 0.013]
            }
        };

        let specs: &[(f32, f32, f32, u64)] = &[
            (1.0, 0.0, 0.0, 101),
            (1.0, 2.0, 0.0, 202),
            (8.0, 4.0, -2.0, 303), // +3EV shifted shadow frame
        ];

        let mut paths = Vec::new();
        let mut exps = Vec::new();
        for (i, &(exp_scale, sx, sy, seed)) in specs.iter().enumerate() {
            let mut img = image::RgbImage::new(w, h);
            let mut rng = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            for y in 0..h {
                for x in 0..w {
                    let p = scene_at(
                        (x as f32 - sx).clamp(0.0, (w - 1) as f32),
                        (y as f32 - sy).clamp(0.0, (h - 1) as f32),
                    );
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let n = (((rng >> 40) as f32 / ((1_u32 << 24) as f32)) - 0.5) * 0.008;
                    img.put_pixel(
                        x,
                        y,
                        image::Rgb([
                            lin_to_srgb_u8(p[0] * exp_scale + n),
                            lin_to_srgb_u8(p[1] * exp_scale + n),
                            lin_to_srgb_u8(p[2] * exp_scale + n),
                        ]),
                    );
                }
            }
            let fp = dir.join(format!("df_{i}.jpg"));
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img))
                .unwrap();
            std::fs::write(&fp, out).unwrap();
            paths.push(fp);
            exps.push(exp_scale);
        }

        let out_pmdng = dir.join("merged_r156_doorframe.pmdng");
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let rep = merge_jpeg_burst_to_pmdng(&path_refs, Some(&exps), &out_pmdng, 4.0);
        assert!(rep.ok, "merge failed: {:?}", rep.error);

        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");
        // Measure the x position of the vertical edge (50% threshold 0.0285) across rows y=24..232.
        let mut min_edge_x = w as f32;
        let mut max_edge_x = 0.0_f32;
        for y in (24..232).step_by(4) {
            let mut found_x = None;
            for x in 86..106 {
                let l = rec2020_luma(dec.linear_rec2020[(y * w + x) as usize]);
                if l < 0.0285 {
                    found_x = Some(x as f32);
                    break;
                }
            }
            let ex = found_x.expect("vertical doorframe edge must remain present");
            if ex < min_edge_x {
                min_edge_x = ex;
            }
            if ex > max_edge_x {
                max_edge_x = ex;
            }
        }
        let wobble = max_edge_x - min_edge_x;
        assert!(
            wobble <= 2.0,
            "dark doorframe edge should remain straight with no wavy warp: min_x={min_edge_x}, max_x={max_edge_x}, wobble={wobble}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round163_front_jpeg_skin_highlight_smooth_shoulder_and_no_black_rim() {
        let dir = std::env::temp_dir().join(format!(
            "pm_jpeg_hdr_r163_skin_hl_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 256_u32;
        let h = 256_u32;
        let mut paths = Vec::new();
        let mut exps = Vec::new();

        // Simulate 4x 0EV (with OEM soft shoulder compression + mild warm WB shift) + 1x -3EV (narrower lamp PSF)
        let specs: &[(f32, bool, u64)] = &[
            (1.0, false, 11),
            (1.0, false, 22),
            (1.0, false, 33),
            (1.0, false, 44),
            (0.125, true, 55),
        ];

        for (i, &(exp_scale, is_hl, seed)) in specs.iter().enumerate() {
            let mut img = image::RgbImage::new(w, h);
            let mut rng = seed;
            for y in 0..h {
                for x in 0..w {
                    // Top half (y in 20..120): smooth warm skin highlight ramp (0.45 -> 1.85 across x)
                    // Bottom-right (180, 180): sharp bright lamp on dark background (narrower PSF in -EV)
                    let mut p = [0.18_f32, 0.16, 0.15];
                    if (20..120).contains(&y) && (20..236).contains(&x) {
                        let t = (x - 20) as f32 / 215.0;
                        let base = 0.45 + 1.40 * t;
                        p = [base * 1.06, base * 0.90, base * 0.76];
                    }
                    let d_lamp = (((x as f32) - 180.0).powi(2) + ((y as f32) - 180.0).powi(2)).sqrt();
                    let lamp_r = if is_hl { 10.0 } else { 12.0 };
                    if d_lamp < lamp_r {
                        p = [3.5, 3.5, 3.5];
                    } else if d_lamp < lamp_r + 5.0 {
                        let u = 1.0 - (d_lamp - lamp_r) / 5.0;
                        let glow = 0.10 + 0.85 * u * u;
                        p = [glow, glow, glow];
                    }
                    // Alignment texture in bottom-left
                    if y >= 140 && x < 120 && ((x / 8 + y / 8) % 2 == 0) {
                        p = [0.42, 0.40, 0.38];
                    }

                    // Apply OEM-like gentle shoulder compression on 0EV frames
                    let mut c = [p[0] * exp_scale, p[1] * exp_scale, p[2] * exp_scale];
                    if !is_hl {
                        // Subtle OEM skin shoulder compression + slight warm WB delta
                        for ch in &mut c {
                            if *ch > 0.75 {
                                *ch = 0.75 + 0.25 * (1.0 - (-(*ch - 0.75) * 2.2).exp());
                            }
                        }
                        c[0] *= 1.03;
                        c[2] *= 0.97;
                    }
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let n = (((rng >> 40) as f32 / ((1_u32 << 24) as f32)) - 0.5) * 0.004;
                    img.put_pixel(
                        x,
                        y,
                        image::Rgb([
                            lin_to_srgb_u8(c[0] + n),
                            lin_to_srgb_u8(c[1] + n),
                            lin_to_srgb_u8(c[2] + n),
                        ]),
                    );
                }
            }
            let fp = dir.join(format!("r163_{i}.jpg"));
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img))
                .unwrap();
            std::fs::write(&fp, out).unwrap();
            paths.push(fp);
            exps.push(exp_scale);
        }

        let out_pmdng = dir.join("merged_r163_skin_hl.pmdng");
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let rep = merge_jpeg_burst_to_pmdng(&path_refs, Some(&exps), &out_pmdng, 4.0);
        assert!(rep.ok, "merge failed: {:?}", rep.error);

        let dec =
            crate::decode::decode_image_file(&out_pmdng, None).expect("decode output .pmdng");

        // 1. Check skin highlight ramp along row y=70 for hard contour jumps / non-monotonic dips
        let y_row = 70_usize;
        let mut max_step_jump = 0.0_f32;
        let mut max_dip = 0.0_f32;
        let mut prev_l = rec2020_luma(dec.linear_rec2020[y_row * w as usize + 30]);
        for x in 31..225 {
            let l = rec2020_luma(dec.linear_rec2020[y_row * w as usize + x]);
            let diff = l - prev_l;
            if diff.abs() > max_step_jump {
                max_step_jump = diff.abs();
            }
            if diff < -max_dip {
                max_dip = -diff;
            }
            prev_l = l;
        }
        assert!(
            max_step_jump < 0.06 && max_dip < 0.025,
            "skin highlight transition must be smooth with no hard contour line: max_step_jump={max_step_jump:.4}, max_dip={max_dip:.4}"
        );

        // 2. Check sharp lamp rim (r in 9.5..14.0) has no black-outline trough
        let mut min_rim_luma = f32::INFINITY;
        for y in 164..196 {
            for x in 164..196 {
                let d = (((x as f32) - 180.0).powi(2) + ((y as f32) - 180.0).powi(2)).sqrt();
                if (9.5..=14.0).contains(&d) {
                    let l = rec2020_luma(dec.linear_rec2020[(y * w + x) as usize]);
                    if l < min_rim_luma {
                        min_rim_luma = l;
                    }
                }
            }
        }
        assert!(
            min_rim_luma > 0.25,
            "front-camera highlight rim must not collapse into a black outline: min_rim_luma={min_rim_luma:.4}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round199_jpeg_moving_bright_edge_chroma_gate() {
        // Verify that a misaligned -EV frame with false-color fringe on an unclipped neutral
        // shoulder edge (peak_0ev ~ 0.88) is cleanly rejected by chroma_gate while static
        // clipped highlights still recover.
        let dir = std::env::temp_dir().join("pm_r199_jpeg_chroma_gate");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 160_u32;
        let h = 160_u32;
        let mut paths = Vec::new();
        let exps = [1.0_f32, 1.0, 0.25];
        for (i, &exp_scale) in exps.iter().enumerate() {
            let is_hl = exp_scale < 0.5;
            let mut img = image::RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    // Static alignment checkerboard at top
                    let mut p = if y < 40 && ((x / 8 + y / 8) % 2 == 0) {
                        [0.40_f32, 0.40, 0.40]
                    } else {
                        [0.14, 0.14, 0.14]
                    };
                    // Unclipped neutral bright mat edge (y in 60..130, x in 60..120)
                    // In -EV, inject a misaligned false-color cyan/magenta fringe along x in 60..68
                    if (60..130).contains(&y) && (60..120).contains(&x) {
                        if is_hl && (60..68).contains(&x) {
                            p = [0.20, 0.90, 0.95];
                        } else {
                            p = [0.88, 0.88, 0.88];
                        }
                    }
                    let c = [p[0] * exp_scale, p[1] * exp_scale, p[2] * exp_scale];
                    img.put_pixel(
                        x,
                        y,
                        image::Rgb([
                            lin_to_srgb_u8(c[0]),
                            lin_to_srgb_u8(c[1]),
                            lin_to_srgb_u8(c[2]),
                        ]),
                    );
                }
            }
            let fp = dir.join(format!("r199_{i}.jpg"));
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img)).unwrap();
            std::fs::write(&fp, out).unwrap();
            paths.push(fp);
        }

        let out_dng = dir.join("r199_out.pmdng");
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let rep = merge_jpeg_burst_to_pmdng(&path_refs, Some(&exps), &out_dng, 4.0);
        assert!(rep.ok, "merge failed: {:?}", rep.error);

        let dec = crate::decode::decode_image_file(&out_dng, None).expect("decode output .pmdng");
        let mut max_chroma = 0.0_f32;
        for y in 70..120 {
            for x in 61..67 {
                let rgb = dec.linear_rec2020[(y * w + x) as usize];
                let spread = rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2]);
                if spread > max_chroma {
                    max_chroma = spread;
                }
            }
        }
        assert!(
            max_chroma < 0.14,
            "JPEG HDR chroma_gate must reject misaligned false-color fringe on unclipped shoulder: max_chroma={max_chroma:.4}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round210_jpeg_hdr_rotating_achromatic_spokes_no_ghost() {
        let dir = std::env::temp_dir().join(format!(
            "pm_jpeg_hdr_r210_rot_spokes_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let w = 256_u32;
        let h = 256_u32;
        let cx = 128.0_f32;
        let cy = 128.0_f32;
        let deg = std::f32::consts::PI / 180.0;

        let scene_val = |x: f32, y: f32, ang: f32| -> f32 {
            let dx = x - cx;
            let dy = y - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r < 46.0 {
                if r < 8.0 {
                    return 0.50;
                }
                let theta = dy.atan2(dx) - ang;
                if (theta * 4.0).sin().abs() < 0.24 {
                    0.62
                } else {
                    0.06
                }
            } else {
                0.22 + 0.08 * (x * 0.14).sin() * (y * 0.13).cos()
            }
        };

        let specs: &[(f32, f32, u64)] = &[
            (1.0, 0.0, 11),
            (1.0, 22.0 * deg, 22),
            (1.0, 26.0 * deg, 33),
            (4.0, 24.0 * deg, 44),
            (0.125, 24.0 * deg, 55),
        ];
        let mut paths = Vec::new();
        let mut exps = Vec::new();
        for (i, &(exp_scale, ang, seed)) in specs.iter().enumerate() {
            let mut img = image::RgbImage::new(w, h);
            let mut rng = seed;
            for y in 0..h {
                for x in 0..w {
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let n = (((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)) - 0.5) * 0.015;
                    let lin = (scene_val(x as f32, y as f32, ang) * exp_scale + n).clamp(0.0, 1.0);
                    let srgb = (lin.powf(1.0 / 2.2) * 255.0).round().clamp(0.0, 255.0) as u8;
                    img.put_pixel(x, y, image::Rgb([srgb, srgb, srgb]));
                }
            }
            let fp = dir.join(format!("f_{i}.jpg"));
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
            enc.encode_image(&image::DynamicImage::ImageRgb8(img)).unwrap();
            std::fs::write(&fp, out).unwrap();
            paths.push(fp);
            exps.push(exp_scale);
        }

        let out_dng = dir.join("r210_rot_out.pmdng");
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let rep = merge_jpeg_burst_to_pmdng(&path_refs, Some(&exps), &out_dng, 4.0);
        assert!(rep.ok, "JPEG HDR merge failed: {:?}", rep.error);

        let dec = crate::decode::decode_image_file(&out_dng, None).expect("decode output .pmdng");
        // Identify which 0EV frame lucky-ref selected by minimum L1 inside the wheel
        let mut best_k = 0_usize;
        let mut best_l1 = f32::MAX;
        for k in 0..3 {
            let ang = specs[k].1;
            let mut l1 = 0.0_f32;
            for y in 92..164 {
                for x in 92..164 {
                    let rgb = dec.linear_rec2020[(y * w + x) as usize];
                    let lum = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
                    l1 += (lum - scene_val(x as f32, y as f32, ang)).abs();
                }
            }
            if l1 < best_l1 {
                best_l1 = l1;
                best_k = k;
            }
        }
        let ref_ang = specs[best_k].1;
        let alt_ang = specs[if best_k == 0 { 1 } else { 0 }].1;
        let mut ghost_sum = 0.0_f32;
        let mut ghost_cnt = 0_usize;
        for y in 86..170 {
            for x in 86..170 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let r = (dx * dx + dy * dy).sqrt();
                if r > 14.0 && r < 40.0 {
                    let rc = scene_val(x as f32, y as f32, ref_ang);
                    let ac = scene_val(x as f32, y as f32, alt_ang);
                    if rc < 0.10 && ac > 0.45 {
                        let rgb = dec.linear_rec2020[(y * w + x) as usize];
                        let lum = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
                        ghost_sum += (lum - 0.06).max(0.0);
                        ghost_cnt += 1;
                    }
                }
            }
        }
        assert!(ghost_cnt > 50);
        let ghost_mean = ghost_sum / ghost_cnt as f32;
        assert!(
            ghost_mean < 0.075,
            "JPEG HDR rotating achromatic spokes must suppress swept-sector ghosting: mean_excess={ghost_mean:.4}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

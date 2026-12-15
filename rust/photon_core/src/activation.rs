//! Chromogenic layer Texture Activation (纹理激活) & Edge-Aware Multi-Scale Frequency Engine.
//!
//! Decomposes the single-wavelength normalized intensity field `single_wl_b in [0, 1)` into
//! 6 log-spaced spatial frequency bands via a Fast Self-Guided Edge-Preserving Pyramid:
//! - Band 0 (`s = 0.00`): ultra-fine pixel-scale texture & grain (`r = 1 px`, 3x3 tent envelope)
//! - Band 1 (`s = 0.20`): fine texture, skin pores, fabric weave (`r = 3 px`)
//! - Band 2 (`s = 0.40`): medium-fine detail & creases (`r = 7 px`)
//! - Band 3 (`s = 0.60`): medium local shading & tonal structure (`r = 15 px`)
//! - Band 4 (`s = 0.80`): coarse mid-low transitions (`r = 31 px`)
//! - Band 5 (`s = 1.00`): smooth low-frequency flat surfaces & large blocks
//!
//! Each chromogenic layer owns a `texture_activation_curve` (`x in [0, 1]`, `y in [0, 2]`,
//! default `y = 1.0`):
//! - `y < 1.0` releases **self-layer inhibitor** proportional to `(1.0 - y_bar)`
//! - `y > 1.0` releases **adjacent/cross-layer inhibitor** proportional to `(y_bar - 1.0)`
//!   using V-DIR complementary channel proportions toward `1.0` on top of existing DIR inhibition
//! - `y == 1.0` releases no additional inhibitor.
//!
//! Because Texture Activation operates in the post-absorption DIR inhibitor stage rather than
//! modulating optical absorption, there are zero optical causal loops and dragging the curve
//! hits the L2 `FreqSpectrumMap` cache 100% across all layers.

use crate::curve::{evaluate_curve, ExtrapolationMode};
use crate::schema::{ChromogenicLayer, Curve1D, WavelengthSource};
use crate::spectral::{spectral_basis, NUM_BANDS};
use rayon::prelude::*;

/// Number of log-spaced spatial frequency bands from fine high-frequency (`0`) to smooth low-frequency (`5`).
pub const NUM_FREQ_BANDS: usize = 6;

/// Precomputed per-pixel normalized local frequency spectrum (`[u8; 6]`, summing to `255`).
/// Depends ONLY on `single_wl_b` (L1), so dragging `texture_activation_curve` hits the L2
/// cache 100% with zero pyramid recomputation.
#[derive(Clone, Debug)]
pub struct FreqSpectrumMap {
    pub bands: Vec<[u8; NUM_FREQ_BANDS]>,
}

/// Per-pixel texture-driven inhibitor release maps in `[0, 1]` for a chromogenic layer.
/// - `self_inhib`: released onto the same layer (`y < 1` portion of `texture_activation_curve`)
/// - `inter_inhib`: released onto other layers via V-DIR complementary weights (`y > 1` portion)
#[derive(Clone, Debug, Default)]
pub struct TextureActivationMaps {
    pub self_inhib: Vec<f32>,
    pub inter_inhib: Vec<f32>,
    pub has_self: bool,
    pub has_inter: bool,
}

/// Evaluates a 32-band linear-interpolation probe vector that samples ONLY the exact center
/// wavelength(s) `W_i` of `sources` (not the full tolerance band), normalized by D65 at `W_i`
/// so a unit D65 spectrum yields `1.0`.
pub fn evaluate_single_wavelength_probe(sources: &[WavelengthSource]) -> [f32; NUM_BANDS] {
    let mut probe = [0.0_f32; NUM_BANDS];
    if sources.is_empty() {
        return probe;
    }
    let d65 = &spectral_basis().d65;
    let step = 400.0_f32 / (NUM_BANDS - 1) as f32;
    let inv_n = 1.0_f32 / sources.len() as f32;
    for src in sources {
        let nm = src.wavelength_nm.clamp(380.0, 780.0);
        let pos = ((nm - 380.0) / step).clamp(0.0, (NUM_BANDS - 1) as f32);
        let b0 = (pos.floor() as usize).min(NUM_BANDS - 1);
        let b1 = (b0 + 1).min(NUM_BANDS - 1);
        let frac = (pos - b0 as f32).clamp(0.0, 1.0);
        let w0 = 1.0 - frac;
        let w1 = frac;
        let d65_at_w = (w0 * d65[b0] + w1 * d65[b1]).max(1e-5);
        probe[b0] += (w0 / d65_at_w) * inv_n;
        probe[b1] += (w1 / d65_at_w) * inv_n;
    }
    probe
}

/// Separable O(N) box blur with clamp-to-edge boundaries (row-parallel & cache-friendly).
fn box_blur_f32(src: &[f32], dst: &mut [f32], tmp: &mut [f32], w: usize, h: usize, radius: usize) {
    let n = w * h;
    if n == 0 {
        return;
    }
    if radius == 0 {
        dst[..n].copy_from_slice(&src[..n]);
        return;
    }
    let win = (2 * radius + 1) as f32;
    let inv_win = 1.0_f32 / win;
    let r = radius as isize;
    let wi = w as isize;
    let hi = h as isize;

    // Horizontal pass: src -> tmp (parallelized across rows)
    tmp[..n]
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, tmp_row)| {
            let src_row = &src[y * w..(y + 1) * w];
            let mut acc = 0.0_f32;
            for dx in -r..=r {
                let sx = dx.clamp(0, wi - 1) as usize;
                acc += src_row[sx];
            }
            tmp_row[0] = acc * inv_win;
            for x in 1..w {
                let xi = x as isize;
                let add_x = (xi + r).clamp(0, wi - 1) as usize;
                let rem_x = (xi - r - 1).clamp(0, wi - 1) as usize;
                acc += src_row[add_x] - src_row[rem_x];
                tmp_row[x] = acc * inv_win;
            }
        });

    // Vertical pass: tmp -> dst (parallelized in horizontal row strips with SIMD-friendly inner x loop)
    let strip_rows = (h / (rayon::current_num_threads().max(1) * 2)).clamp(16, 128);
    dst[..n]
        .par_chunks_mut(w * strip_rows)
        .enumerate()
        .for_each(|(strip_idx, dst_strip)| {
            let y_start = strip_idx * strip_rows;
            let rows_in_strip = dst_strip.len() / w;
            let mut acc = vec![0.0_f32; w];
            let y0i = y_start as isize;
            for dy in -r..=r {
                let sy = (y0i + dy).clamp(0, hi - 1) as usize;
                let trow = &tmp[sy * w..(sy + 1) * w];
                for x in 0..w {
                    acc[x] += trow[x];
                }
            }
            let first_out = &mut dst_strip[..w];
            for x in 0..w {
                first_out[x] = acc[x] * inv_win;
            }
            for ly in 1..rows_in_strip {
                let yi = (y_start + ly) as isize;
                let add_y = (yi + r).clamp(0, hi - 1) as usize;
                let rem_y = (yi - r - 1).clamp(0, hi - 1) as usize;
                let add_row = &tmp[add_y * w..(add_y + 1) * w];
                let rem_row = &tmp[rem_y * w..(rem_y + 1) * w];
                let out_row = &mut dst_strip[ly * w..(ly + 1) * w];
                for x in 0..w {
                    acc[x] += add_row[x] - rem_row[x];
                    out_row[x] = acc[x] * inv_win;
                }
            }
        });
}

/// Ultra-crisp separable 3x3 tent filter `[1, 2, 1] / 4` (effective sigma ~0.7 px).
/// Prevents hard single-pixel staircase artifacts while preserving fine texture sharpness.
fn tent_blur_3x3(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let n = w * h;
    if n == 0 {
        return Vec::new();
    }
    let mut tmp = vec![0.0_f32; n];
    let mut dst = vec![0.0_f32; n];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, trow)| {
        let srow = &src[y * w..(y + 1) * w];
        for x in 0..w {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(w - 1);
            trow[x] = 0.25 * srow[xm] + 0.50 * srow[x] + 0.25 * srow[xp];
        }
    });
    dst.par_chunks_mut(w).enumerate().for_each(|(y, drow)| {
        let ym = y.saturating_sub(1) * w;
        let yc = y * w;
        let yp = (y + 1).min(h - 1) * w;
        let rm = &tmp[ym..ym + w];
        let rc = &tmp[yc..yc + w];
        let rp = &tmp[yp..yp + w];
        for x in 0..w {
            drow[x] = 0.25 * rm[x] + 0.50 * rc[x] + 0.25 * rp[x];
        }
    });
    dst
}

/// Box-averages `src` (`w x h`) by integer factor `sub` into `(sw x sh)`.
fn downsample_box(src: &[f32], w: usize, h: usize, sub: usize) -> (Vec<f32>, usize, usize) {
    let sw = w.div_ceil(sub).max(1);
    let sh = h.div_ceil(sub).max(1);
    let mut out = vec![0.0_f32; sw * sh];
    for sy in 0..sh {
        let y0 = sy * sub;
        let y1 = (y0 + sub).min(h);
        for sx in 0..sw {
            let x0 = sx * sub;
            let x1 = (x0 + sub).min(w);
            let mut sum = 0.0_f32;
            let mut cnt = 0u32;
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    sum += src[row + x];
                    cnt += 1;
                }
            }
            out[sy * sw + sx] = if cnt > 0 { sum / cnt as f32 } else { 0.0 };
        }
    }
    (out, sw, sh)
}

/// Bilinearly upsamples `src` (`sw x sh`) to `dst` (`w x h`).
fn upsample_bilinear(src: &[f32], sw: usize, sh: usize, w: usize, h: usize, dst: &mut [f32]) {
    let sx_scale = sw as f32 / w.max(1) as f32;
    let sy_scale = sh as f32 / h.max(1) as f32;
    dst[..w * h].par_chunks_mut(w).enumerate().for_each(|(y, drow)| {
        let fy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (sh.saturating_sub(1)) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        let row0 = &src[y0 * sw..(y0 + 1) * sw];
        let row1 = &src[y1 * sw..(y1 + 1) * sw];
        for x in 0..w {
            let fx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (sw.saturating_sub(1)) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;
            let v00 = row0[x0];
            let v10 = row0[x1];
            let v01 = row1[x0];
            let v11 = row1[x1];
            let top = v00 + (v10 - v00) * tx;
            let bot = v01 + (v11 - v01) * tx;
            drow[x] = top + (bot - top) * ty;
        }
    });
}

/// Fast Self-Guided Edge-Preserving Filter (He & Sun, 2015).
/// Preserves strong object boundaries (variance >> eps -> `a -> 1`) while smoothing
/// interior texture/noise (variance << eps -> `a -> 0`), preventing halo leakage into
/// high-frequency detail bands.
fn fast_self_guided_filter(
    src: &[f32],
    w: usize,
    h: usize,
    radius: usize,
    eps: f32,
    subsample: usize,
) -> Vec<f32> {
    let n = w * h;
    if n == 0 {
        return Vec::new();
    }
    let use_sub = subsample > 1 && w >= subsample * 8 && h >= subsample * 8;
    if !use_sub {
        let mut mean_i = vec![0.0_f32; n];
        let mut mean_ii = vec![0.0_f32; n];
        let mut sq = vec![0.0_f32; n];
        let mut tmp = vec![0.0_f32; n];
        for i in 0..n {
            sq[i] = src[i] * src[i];
        }
        box_blur_f32(src, &mut mean_i, &mut tmp, w, h, radius);
        box_blur_f32(&sq, &mut mean_ii, &mut tmp, w, h, radius);

        let mut a = sq; // reuse buffer
        let mut b = vec![0.0_f32; n];
        for i in 0..n {
            let var = (mean_ii[i] - mean_i[i] * mean_i[i]).max(0.0);
            let ai = var / (var + eps);
            a[i] = ai;
            b[i] = (1.0 - ai) * mean_i[i];
        }
        let mut mean_a = mean_i; // reuse
        let mut mean_b = mean_ii; // reuse
        box_blur_f32(&a, &mut mean_a, &mut tmp, w, h, radius);
        box_blur_f32(&b, &mut mean_b, &mut tmp, w, h, radius);

        let mut out = a; // reuse
        for i in 0..n {
            out[i] = (mean_a[i] * src[i] + mean_b[i]).clamp(0.0, 1.0);
        }
        out
    } else {
        let (sub_i, sw, sh) = downsample_box(src, w, h, subsample);
        let sn = sw * sh;
        let sr = (radius / subsample).max(1);
        let mut mean_i = vec![0.0_f32; sn];
        let mut mean_ii = vec![0.0_f32; sn];
        let mut sq = vec![0.0_f32; sn];
        let mut tmp = vec![0.0_f32; sn];
        for i in 0..sn {
            sq[i] = sub_i[i] * sub_i[i];
        }
        box_blur_f32(&sub_i, &mut mean_i, &mut tmp, sw, sh, sr);
        box_blur_f32(&sq, &mut mean_ii, &mut tmp, sw, sh, sr);

        let mut a = sq;
        let mut b = vec![0.0_f32; sn];
        for i in 0..sn {
            let var = (mean_ii[i] - mean_i[i] * mean_i[i]).max(0.0);
            let ai = var / (var + eps);
            a[i] = ai;
            b[i] = (1.0 - ai) * mean_i[i];
        }
        let mut mean_a_sub = mean_i;
        let mut mean_b_sub = mean_ii;
        box_blur_f32(&a, &mut mean_a_sub, &mut tmp, sw, sh, sr);
        box_blur_f32(&b, &mut mean_b_sub, &mut tmp, sw, sh, sr);

        let mut mean_a = vec![0.0_f32; n];
        let mut mean_b = vec![0.0_f32; n];
        upsample_bilinear(&mean_a_sub, sw, sh, w, h, &mut mean_a);
        upsample_bilinear(&mean_b_sub, sw, sh, w, h, &mut mean_b);

        for i in 0..n {
            mean_a[i] = (mean_a[i] * src[i] + mean_b[i]).clamp(0.0, 1.0);
        }
        mean_a
    }
}

/// Crisp local envelope blur:
/// - `radius == 0`: minimal 3x3 tent filter `[1,2,1]/4` (keeps ultra-fine texture sharp with zero hard cuts)
/// - `radius >= 1`: compact box blur (with optional subsampling for coarse bands)
fn fast_envelope_blur(src: &[f32], w: usize, h: usize, radius: usize, subsample: usize) -> Vec<f32> {
    let n = w * h;
    if n == 0 {
        return Vec::new();
    }
    if radius == 0 {
        return tent_blur_3x3(src, w, h);
    }
    let use_sub = subsample > 1 && w >= subsample * 8 && h >= subsample * 8;
    if !use_sub {
        let mut dst = vec![0.0_f32; n];
        let mut tmp = vec![0.0_f32; n];
        box_blur_f32(src, &mut dst, &mut tmp, w, h, radius);
        dst
    } else {
        let (sub, sw, sh) = downsample_box(src, w, h, subsample);
        let sr = (radius / subsample).max(1);
        let mut sub_dst = vec![0.0_f32; sw * sh];
        let mut sub_tmp = vec![0.0_f32; sw * sh];
        box_blur_f32(&sub, &mut sub_dst, &mut sub_tmp, sw, sh, sr);
        let mut dst = vec![0.0_f32; n];
        upsample_bilinear(&sub_dst, sw, sh, w, h, &mut dst);
        dst
    }
}

/// Computes the 6-band edge-aware local spatial frequency spectrum (`FreqSpectrumMap`)
/// from `single_wl_b`.
///
/// Envelope smoothing radii are deliberately kept tight (`0..6 px`) so high-frequency
/// texture extraction remains crisp and faithful to micro-detail while avoiding hard
/// pixel-step artifacts.
pub fn compute_freq_spectrum_map(w: usize, h: usize, single_wl_b: &[f32]) -> FreqSpectrumMap {
    let n = w * h;
    if n == 0 || single_wl_b.len() < n {
        return FreqSpectrumMap { bands: Vec::new() };
    }

    // 5 edge-preserving guided filter levels -> 5 detail bands + 1 smooth low-frequency residual
    // (radius, eps, guided_subsample, env_radius, env_subsample, octave_gain)
    const SCALES: [(usize, f32, usize, usize, usize, f32); 5] = [
        (1, 0.025, 1, 0, 1, 5.00), // Band 0: ultra-fine texture, 3x3 tent envelope
        (3, 0.030, 1, 1, 1, 3.20), // Band 1: fine texture, 3x3 box envelope
        (7, 0.036, 2, 2, 1, 2.10), // Band 2: medium-fine creases
        (15, 0.044, 4, 4, 2, 1.45), // Band 3: medium local shading
        (31, 0.055, 4, 6, 2, 1.05), // Band 4: coarse mid-low variation
    ];

    let mut energies: [Vec<f32>; 5] = std::array::from_fn(|_| Vec::new());
    let mut prev = single_wl_b[..n].to_vec();
    let mut detail = vec![0.0_f32; n];

    for (k, &(r, eps, g_sub, env_r, env_sub, gain)) in SCALES.iter().enumerate() {
        let smoothed = fast_self_guided_filter(&prev, w, h, r, eps, g_sub);
        for i in 0..n {
            detail[i] = (prev[i] - smoothed[i]).abs() * gain;
        }
        energies[k] = fast_envelope_blur(&detail, w, h, env_r, env_sub);
        prev = smoothed;
    }

    // `prev` is now the coarsest edge-preserving base layer L_4.
    // Smooth flat regions have negligible detail energy and map cleanly to Band 5 (low frequency).
    const LOW_BASE_SCALE: f32 = 0.022;
    let mut bands = vec![[0u8; NUM_FREQ_BANDS]; n];
    bands.par_iter_mut().enumerate().for_each(|(i, slot)| {
        let e0 = energies[0][i].max(0.0);
        let e1 = energies[1][i].max(0.0);
        let e2 = energies[2][i].max(0.0);
        let e3 = energies[3][i].max(0.0);
        let e4 = energies[4][i].max(0.0);
        let e5 = LOW_BASE_SCALE * (prev[i].max(0.0) + 0.05);
        let sum = (e0 + e1 + e2 + e3 + e4 + e5).max(1e-7);
        let inv = 255.0_f32 / sum;
        let q0 = (e0 * inv).round().clamp(0.0, 255.0) as u8;
        let q1 = (e1 * inv).round().clamp(0.0, 255.0) as u8;
        let q2 = (e2 * inv).round().clamp(0.0, 255.0) as u8;
        let q3 = (e3 * inv).round().clamp(0.0, 255.0) as u8;
        let q4 = (e4 * inv).round().clamp(0.0, 255.0) as u8;
        let used = (q0 as u16) + (q1 as u16) + (q2 as u16) + (q3 as u16) + (q4 as u16);
        let q5 = 255u16.saturating_sub(used) as u8;
        *slot = [q0, q1, q2, q3, q4, q5];
    });

    FreqSpectrumMap { bands }
}

/// Evaluates the 6 sub-band curve values `c_k in [0, 2]` by averaging 5 evenly spaced samples
/// inside each band interval `[k / 6, (k + 1) / 6]`.
pub fn evaluate_texture_curve_band_values(curve: &Curve1D) -> [f32; NUM_FREQ_BANDS] {
    let mut out = [1.0_f32; NUM_FREQ_BANDS];
    if curve.points.is_empty() {
        return out;
    }
    const SUB_SAMPLES: usize = 5;
    let band_width = 1.0_f32 / NUM_FREQ_BANDS as f32;
    let mode = ExtrapolationMode::HorizontalClamp { min: 0.0, max: 2.0 };
    for k in 0..NUM_FREQ_BANDS {
        let start = k as f32 * band_width;
        let mut acc = 0.0_f32;
        for s in 0..SUB_SAMPLES {
            let x = start + ((s as f32 + 0.5) / SUB_SAMPLES as f32) * band_width;
            acc += evaluate_curve(curve, x, mode).clamp(0.0, 2.0);
        }
        out[k] = (acc / SUB_SAMPLES as f32).clamp(0.0, 2.0);
    }
    out
}

/// Soft presence factor for single-wavelength W intensity `b in [0, 1)`.
/// Prevents pure-black zero-W pixels from releasing spurious inhibitors while keeping
/// dark shadow textures smoothly responsive without any brightness cutoff slider.
#[inline]
pub fn single_wl_presence(b: f32) -> f32 {
    if b <= 1e-6 {
        return 0.0;
    }
    let u = (b / 0.02_f32).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// Evaluates per-pixel texture inhibitor release maps (`self_inhib` for `y < 1`,
/// `inter_inhib` for `y > 1`) from a precomputed `FreqSpectrumMap` and `single_wl_b`.
pub fn compute_texture_activation_from_freq(
    w: usize,
    h: usize,
    single_wl_b: &[f32],
    freq: &FreqSpectrumMap,
    ch: &ChromogenicLayer,
) -> TextureActivationMaps {
    let n = w * h;
    if n == 0
        || single_wl_b.len() < n
        || freq.bands.len() < n
        || !ch.has_active_texture_activation()
    {
        return TextureActivationMaps::default();
    }

    let eff_curve = ch.effective_texture_activation_curve();
    let band_vals = evaluate_texture_curve_band_values(&eff_curve);
    let any_self = band_vals.iter().any(|&v| v < 1.0 - 1e-4);
    let any_inter = band_vals.iter().any(|&v| v > 1.0 + 1e-4);
    if !any_self && !any_inter {
        return TextureActivationMaps::default();
    }

    let inv_255 = 1.0_f32 / 255.0_f32;
    let bv = [
        band_vals[0] * inv_255,
        band_vals[1] * inv_255,
        band_vals[2] * inv_255,
        band_vals[3] * inv_255,
        band_vals[4] * inv_255,
        band_vals[5] * inv_255,
    ];

    let mut self_inhib = if any_self { vec![0.0_f32; n] } else { Vec::new() };
    let mut inter_inhib = if any_inter { vec![0.0_f32; n] } else { Vec::new() };
    let mut has_self = false;
    let mut has_inter = false;

    for i in 0..n {
        let presence = single_wl_presence(single_wl_b[i]);
        if presence <= 1e-6 {
            continue;
        }
        let q = freq.bands[i];
        let c_bar = q[0] as f32 * bv[0]
            + q[1] as f32 * bv[1]
            + q[2] as f32 * bv[2]
            + q[3] as f32 * bv[3]
            + q[4] as f32 * bv[4]
            + q[5] as f32 * bv[5];

        if c_bar < 1.0 - 1e-5 && any_self {
            let v = ((1.0 - c_bar).clamp(0.0, 1.0) * presence).clamp(0.0, 1.0);
            if v > 1e-5 {
                self_inhib[i] = v;
                has_self = true;
            }
        } else if c_bar > 1.0 + 1e-5 && any_inter {
            let v = ((c_bar - 1.0).clamp(0.0, 1.0) * presence).clamp(0.0, 1.0);
            if v > 1e-5 {
                inter_inhib[i] = v;
                has_inter = true;
            }
        }
    }

    if !has_self {
        self_inhib.clear();
    }
    if !has_inter {
        inter_inhib.clear();
    }

    TextureActivationMaps {
        self_inhib,
        inter_inhib,
        has_self,
        has_inter,
    }
}

/// Computes per-pixel texture inhibitor release maps directly from `single_wl_b`.
pub fn compute_texture_activation_maps(
    w: usize,
    h: usize,
    single_wl_b: &[f32],
    ch: &ChromogenicLayer,
) -> TextureActivationMaps {
    let n = w * h;
    if n == 0 || single_wl_b.len() < n || !ch.has_active_texture_activation() {
        return TextureActivationMaps::default();
    }
    let freq = compute_freq_spectrum_map(w, h, single_wl_b);
    compute_texture_activation_from_freq(w, h, single_wl_b, &freq, ch)
}

/// Computes single-wavelength normalized intensity `b = e / (e + 0.184)` on CPU from a 32-band
/// spectrum slice (used by `slider_viz` and tests).
pub fn compute_single_wl_b_cpu(specs: &[[f32; NUM_BANDS]], sources: &[WavelengthSource]) -> Vec<f32> {
    let probe = evaluate_single_wavelength_probe(sources);
    let mut out = Vec::with_capacity(specs.len());
    for sp in specs {
        let mut e = 0.0_f32;
        for b in 0..NUM_BANDS {
            e += sp[b] * probe[b];
        }
        let ep = e.max(0.0);
        out.push((ep / (ep + 0.184)).clamp(0.0, 1.0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::CurvePoint;

    #[test]
    fn flat_default_curve_is_noop() {
        let w = 32;
        let h = 32;
        let b = vec![0.6_f32; w * h];
        let ch = ChromogenicLayer::default();
        assert!(!ch.has_active_texture_activation());
        let maps = compute_texture_activation_maps(w, h, &b, &ch);
        assert!(!maps.has_self && !maps.has_inter);
        assert!(maps.self_inhib.is_empty() && maps.inter_inhib.is_empty());
    }

    #[test]
    fn disabled_toggle_suppresses_texture_activation() {
        let w = 32;
        let h = 32;
        let b = vec![0.6_f32; w * h];
        let mut ch = ChromogenicLayer::default();
        ch.texture_activation_curve = Curve1D {
            points: vec![
                CurvePoint { x: 0.0, y: 2.0 },
                CurvePoint { x: 1.0, y: 0.0 },
            ],
        };
        ch.texture_activation_enabled = false;
        assert!(!ch.has_active_texture_activation());
        let maps = compute_texture_activation_maps(w, h, &b, &ch);
        assert!(!maps.has_self && !maps.has_inter);
    }

    #[test]
    fn high_freq_boost_releases_inter_inhib_on_texture_and_spares_flat() {
        let w = 64;
        let h = 64;
        let mut b = vec![0.6_f32; w * h];
        for y in 4..60 {
            for x in 4..28 {
                b[y * w + x] = if (x + y) % 2 == 0 { 0.85 } else { 0.35 };
            }
        }
        let mut ch = ChromogenicLayer::default();
        // Boost high-freq (x=0 -> y=2.0), neutral low-freq (x=1 -> y=1.0)
        ch.texture_activation_curve = Curve1D {
            points: vec![
                CurvePoint { x: 0.0, y: 2.0 },
                CurvePoint { x: 0.35, y: 1.0 },
            ],
        };
        let maps = compute_texture_activation_maps(w, h, &b, &ch);
        assert!(maps.has_inter);
        assert!(!maps.has_self);

        let mut tex_sum = 0.0_f32;
        let mut tex_cnt = 0;
        let mut flat_sum = 0.0_f32;
        let mut flat_cnt = 0;
        for y in 12..52 {
            for x in 10..22 {
                tex_sum += maps.inter_inhib[y * w + x];
                tex_cnt += 1;
            }
            for x in 40..56 {
                flat_sum += maps.inter_inhib[y * w + x];
                flat_cnt += 1;
            }
        }
        let tex_mean = tex_sum / tex_cnt as f32;
        let flat_mean = flat_sum / flat_cnt as f32;
        assert!(
            tex_mean > 0.35 && flat_mean < 0.02,
            "high-freq boost should release inter-inhib on textured patch ({tex_mean:.3}) and spare flat ({flat_mean:.3})"
        );
    }

    #[test]
    fn low_freq_cut_releases_self_inhib_on_flat_and_spares_texture() {
        let w = 64;
        let h = 64;
        let mut b = vec![0.6_f32; w * h];
        for y in 4..60 {
            for x in 4..28 {
                b[y * w + x] = if (x + y) % 2 == 0 { 0.85 } else { 0.35 };
            }
        }
        let mut ch = ChromogenicLayer::default();
        // Neutral high-freq (y=1.0), suppress low-freq (x=1 -> y=0.0)
        ch.texture_activation_curve = Curve1D {
            points: vec![
                CurvePoint { x: 0.65, y: 1.0 },
                CurvePoint { x: 1.0, y: 0.0 },
            ],
        };
        let maps = compute_texture_activation_maps(w, h, &b, &ch);
        assert!(maps.has_self);
        assert!(!maps.has_inter);

        let mut tex_sum = 0.0_f32;
        let mut tex_cnt = 0;
        let mut flat_sum = 0.0_f32;
        let mut flat_cnt = 0;
        for y in 12..52 {
            for x in 10..22 {
                tex_sum += maps.self_inhib[y * w + x];
                tex_cnt += 1;
            }
            for x in 40..56 {
                flat_sum += maps.self_inhib[y * w + x];
                flat_cnt += 1;
            }
        }
        let tex_mean = tex_sum / tex_cnt as f32;
        let flat_mean = flat_sum / flat_cnt as f32;
        assert!(
            flat_mean > 0.70 && tex_mean < 0.12,
            "low-freq cut should release self-inhib on flat ({flat_mean:.3}) and spare texture ({tex_mean:.3})"
        );
    }

    #[test]
    fn bipolar_curve_mutually_exclusive_per_pixel() {
        let w = 64;
        let h = 64;
        let mut b = vec![0.6_f32; w * h];
        for y in 4..60 {
            for x in 4..28 {
                b[y * w + x] = if (x + y) % 2 == 0 { 0.85 } else { 0.35 };
            }
        }
        let mut ch = ChromogenicLayer::default();
        ch.texture_activation_curve = Curve1D {
            points: vec![
                CurvePoint { x: 0.0, y: 2.0 },
                CurvePoint { x: 0.5, y: 1.0 },
                CurvePoint { x: 1.0, y: 0.0 },
            ],
        };
        let maps = compute_texture_activation_maps(w, h, &b, &ch);
        assert!(maps.has_self && maps.has_inter);
        for i in 0..(w * h) {
            assert!(
                !(maps.self_inhib[i] > 1e-4 && maps.inter_inhib[i] > 1e-4),
                "pixel {i} should never release both self and inter inhibitors simultaneously"
            );
        }
    }

    #[test]
    fn zero_w_pixels_never_release_inhibitor() {
        let w = 32;
        let h = 32;
        let b = vec![0.0_f32; w * h];
        let mut ch = ChromogenicLayer::default();
        ch.texture_activation_curve = Curve1D {
            points: vec![
                CurvePoint { x: 0.0, y: 2.0 },
                CurvePoint { x: 1.0, y: 2.0 },
            ],
        };
        let maps = compute_texture_activation_maps(w, h, &b, &ch);
        assert!(!maps.has_self && !maps.has_inter);
    }
}

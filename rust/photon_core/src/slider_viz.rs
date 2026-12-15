use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::curve::{evaluate_curve, ExtrapolationMode};
use crate::decode::DecodedImage;
use crate::activation::{
    compute_single_wl_b_cpu, compute_texture_activation_maps, single_wl_presence,
};
use crate::schema::{
    resolve_chromogenic_inhibition_weights, resolve_chromogenic_vdir_unit_weights,
    ChromogenicLayer, EditDocument, InputMeteringMode, LayerKind,
};
use crate::spectral::{
    bake_layer_hue_rec2020_lut, band_visual_visibility, band_wavelength, compute_wb_rec2020_matrix,
    evaluate_sources_base_response, evaluate_sources_response, evaluate_stray_light_weights, hue_to_rec2020_pure, mul_mat3,
    rec2020_to_spectrum,
    spectral_basis, spectrum_to_rec2020, HUE_SPEC_LUT_SIZE, REC2020_TO_SRGB, NUM_BANDS,
};

pub const VIZ_STOPS: usize = 17;
pub const PROXY_MAX_EDGE: u32 = 32;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LayerSliderVizData {
    pub absorption: Option<Vec<[u8; 3]>>,
    pub stray_tolerance: Option<Vec<[u8; 3]>>,
    pub stray_permeability: Option<Vec<[u8; 3]>>,
    pub inhibition_tolerance: Option<Vec<[u8; 3]>>,
    pub inhibition_self: Option<Vec<[u8; 3]>>,
    pub inhibition_adjacent: Option<Vec<[u8; 3]>>,
    pub inhibition_cross: Option<Vec<[u8; 3]>>,
    pub v_dir_strength: Option<Vec<[u8; 3]>>,
    pub v_dir_tolerance: Option<Vec<[u8; 3]>>,
    pub texture_activation_y: Option<Vec<[u8; 3]>>,
    pub gain: Option<Vec<[u8; 3]>>,
    pub reflection: Option<Vec<[u8; 3]>>,
}

struct CachedProxyGrid {
    img_id: u64,
    input_hash: u64,
    width: u32,
    height: u32,
    restored_specs: Vec<[f32; NUM_BANDS]>,
}

static PROXY_CACHE: OnceLock<Mutex<Option<CachedProxyGrid>>> = OnceLock::new();

fn proxy_cache() -> &'static Mutex<Option<CachedProxyGrid>> {
    PROXY_CACHE.get_or_init(|| Mutex::new(None))
}

#[derive(Clone)]
#[allow(dead_code)]
struct CachedOpticalState {
    img_id: u64,
    input_hash: u64,
    optical_hash: u64,
    layer_idx: usize,
    pw: u32,
    ph: u32,
    n_px: usize,
    target_chromo_idx: Option<usize>,
    /// Unit-gain base emissions for visible chromogenic layers (target layer stored at gain=1.0).
    base_emits_actual_unit: Vec<Vec<[f32; 3]>>,
    target_latent: Vec<[f32; NUM_BANDS]>,
    target_ref_e: f32,
    absorption_stops: Vec<[u8; 3]>,
    fallback_w_hue: [f32; 3],
    filter_reflection_stops: Option<Vec<[u8; 3]>>,
}

static OPTICAL_SIM_CACHE: OnceLock<Mutex<Option<CachedOpticalState>>> = OnceLock::new();

fn optical_sim_cache() -> &'static Mutex<Option<CachedOpticalState>> {
    OPTICAL_SIM_CACHE.get_or_init(|| Mutex::new(None))
}

/// Downsamples a full/preview `DecodedImage` into a compact (`<= 32 px` long edge) proxy
/// suitable for independent non-blocking slider visualization computation.
pub fn downsample_to_slider_proxy(img: &DecodedImage) -> DecodedImage {
    let (pw, ph, px) = downsample_proxy_grid(img);
    DecodedImage {
        width: pw,
        height: ph,
        linear_rec2020: px,
        is_raw: img.is_raw,
        camera_make: img.camera_make.clone(),
        camera_model: img.camera_model.clone(),
        distortion: None,
        detected_color_space: img.detected_color_space,
    }
}

#[inline]
fn linear_to_srgb_byte(v: f32) -> u8 {
    let vc = v.clamp(0.0, 1.0);
    let oetf = if vc <= 0.0031308 {
        12.92 * vc
    } else {
        1.055 * vc.powf(1.0 / 2.4) - 0.055
    };
    (oetf * 255.0).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn linear_rgb_to_srgb_bytes(rgb: [f32; 3], scale: f32) -> [u8; 3] {
    [
        linear_to_srgb_byte(rgb[0] * scale),
        linear_to_srgb_byte(rgb[1] * scale),
        linear_to_srgb_byte(rgb[2] * scale),
    ]
}

#[inline]
fn mono_gray_byte(intensity_0_1: f32) -> [u8; 3] {
    let b = linear_to_srgb_byte(intensity_0_1);
    [b, b, b]
}

/// Forward CIE 1976 L* perceptual lightness in [0, 1] from linear luminance Y in [0, 1].
#[inline]
fn linear_y_to_perceptual(y: f32) -> f32 {
    let yc = y.clamp(0.0, 1.0);
    if yc <= 0.008856 {
        (yc * 9.032963).clamp(0.0, 1.0)
    } else {
        (1.16 * yc.cbrt() - 0.16).clamp(0.0, 1.0)
    }
}

/// Inverse CIE 1976 L*: converts perceptual lightness p in [0, 1] (0.5 -> L*=50) to linear Y in [0, 1].
#[inline]
fn perceptual_to_linear_y(p: f32) -> f32 {
    let pc = p.clamp(0.0, 1.0);
    let l = pc * 100.0;
    if l <= 8.0 {
        (l / 903.2963).clamp(0.0, 1.0)
    } else {
        ((l + 16.0) / 116.0).powi(3).clamp(0.0, 1.0)
    }
}

#[inline]
fn perceptual_gray_srgb(p: f32) -> [u8; 3] {
    mono_gray_byte(perceptual_to_linear_y(p))
}

#[inline]
fn perceptual_colored_srgb(pure_lin_hue: [f32; 3], p: f32) -> [u8; 3] {
    linear_rgb_to_srgb_bytes(pure_lin_hue, perceptual_to_linear_y(p))
}

#[inline]
fn complement_pure_srgb(s_lin: [f32; 3]) -> [f32; 3] {
    let inv = [
        (1.0 - s_lin[0]).max(0.0),
        (1.0 - s_lin[1]).max(0.0),
        (1.0 - s_lin[2]).max(0.0),
    ];
    let im = inv[0].max(inv[1]).max(inv[2]);
    if im > 1e-5 {
        [inv[0] / im, inv[1] / im, inv[2] / im]
    } else {
        [1.0, 1.0, 1.0]
    }
}

/// Converts a 32-band spectrum to a normalized pure sRGB hue in Linear sRGB [0, 1] (`max == 1.0`).
fn spectrum_to_pure_lin_srgb(spec: &[f32; NUM_BANDS]) -> Option<[f32; 3]> {
    let rec = spectrum_to_rec2020(spec);
    let srgb = mul_mat3(&REC2020_TO_SRGB, rec);
    let c = [srgb[0].max(0.0), srgb[1].max(0.0), srgb[2].max(0.0)];
    let m = c[0].max(c[1]).max(c[2]);
    if !m.is_finite() || m <= 1e-7 {
        None
    } else {
        Some([c[0] / m, c[1] / m, c[2] / m])
    }
}

/// Same as above for Linear Rec.2020 `[r, g, b]` -> pure Linear sRGB hue (`max == 1.0`).
fn rec2020_to_pure_lin_srgb(rec: [f32; 3]) -> Option<[f32; 3]> {
    let srgb = mul_mat3(&REC2020_TO_SRGB, rec);
    let c = [srgb[0].max(0.0), srgb[1].max(0.0), srgb[2].max(0.0)];
    let m = c[0].max(c[1]).max(c[2]);
    if !m.is_finite() || m <= 1e-7 {
        None
    } else {
        Some([c[0] / m, c[1] / m, c[2] / m])
    }
}

fn hash_restore_inputs(doc: &EditDocument) -> u64 {
    let mut h = DefaultHasher::new();
    std::mem::discriminant(&doc.input.auto_exposure_mode).hash(&mut h);
    std::mem::discriminant(&doc.input.pixel_binning).hash(&mut h);
    doc.input.exposure_ev.to_bits().hash(&mut h);
    doc.input.temperature.to_bits().hash(&mut h);
    doc.input.tint.to_bits().hash(&mut h);
    doc.input.highlights.to_bits().hash(&mut h);
    doc.input.shadows.to_bits().hash(&mut h);
    for p in &doc.input.luma_curve.points {
        p.x.to_bits().hash(&mut h);
        p.y.to_bits().hash(&mut h);
    }
    h.finish()
}

fn hash_curve_1d(h: &mut DefaultHasher, c: &crate::schema::Curve1D) {
    c.points.len().hash(h);
    for p in &c.points {
        p.x.to_bits().hash(h);
        p.y.to_bits().hash(h);
    }
}

/// Hashes all optical stack properties that affect absorption, stray fields, or
/// other-layer emissions, intentionally EXCLUDING target layer's `inhibition_*`,
/// `v_dir_*`, and `gain` so inhibition & gain slider drags reuse cached fields.
fn hash_optical_stack(doc: &EditDocument, target_layer_idx: usize) -> u64 {
    hash_optical_stack_ex(doc, target_layer_idx, false, false)
}

/// Same as `hash_optical_stack`, optionally skipping the target layer's own stray tolerance /
/// permeability so a slider's own value never invalidates (or influences) its own track.
fn hash_optical_stack_ex(
    doc: &EditDocument,
    target_layer_idx: usize,
    skip_target_tol: bool,
    skip_target_perm: bool,
) -> u64 {
    let mut h = DefaultHasher::new();
    doc.layers.len().hash(&mut h);
    for (li, layer) in doc.layers.iter().enumerate() {
        layer.visible.hash(&mut h);
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Chromogenic(ch) => {
                0_u8.hash(&mut h);
                ch.sources.len().hash(&mut h);
                for s in &ch.sources {
                    s.wavelength_nm.to_bits().hash(&mut h);
                    s.tolerance_nm.to_bits().hash(&mut h);
                    s.effective_left_half_nm().to_bits().hash(&mut h);
                    s.effective_right_half_nm().to_bits().hash(&mut h);
                    s.softness.to_bits().hash(&mut h);
                }
                ch.absorption.to_bits().hash(&mut h);
                if !(li == target_layer_idx && skip_target_tol) {
                    ch.stray_light_tolerance.to_bits().hash(&mut h);
                }
                if !(li == target_layer_idx && skip_target_perm) {
                    ch.stray_light_permeability.to_bits().hash(&mut h);
                }
                ch.curve_a_enabled.hash(&mut h);
                ch.curve_b_enabled.hash(&mut h);
                ch.curve_b_version.hash(&mut h);
                ch.output_softness.to_bits().hash(&mut h);
                hash_curve_1d(&mut h, &ch.curve_a);
                hash_curve_1d(&mut h, &ch.curve_b);
                if li != target_layer_idx {
                    ch.gain.to_bits().hash(&mut h);
                }
            }
            LayerKind::Filter(fl) => {
                1_u8.hash(&mut h);
                fl.reflection.to_bits().hash(&mut h);
                hash_curve_1d(&mut h, &fl.filter_curve);
            }
        }
    }
    h.finish()
}

fn downsample_proxy_grid(img: &DecodedImage) -> (u32, u32, Vec<[f32; 3]>) {
    let sw = img.width.max(1);
    let sh = img.height.max(1);
    let long = sw.max(sh);
    if long <= PROXY_MAX_EDGE {
        return (sw, sh, img.linear_rec2020.clone());
    }
    let scale = PROXY_MAX_EDGE as f32 / long as f32;
    let pw = ((sw as f32 * scale).round() as u32).max(1);
    let ph = ((sh as f32 * scale).round() as u32).max(1);
    let mut out = Vec::with_capacity((pw * ph) as usize);

    for py in 0..ph {
        let y0 = ((py as u64 * sh as u64) / ph as u64) as u32;
        let y1 = (((py + 1) as u64 * sh as u64) / ph as u64).max(y0 as u64 + 1) as u32;
        let y1 = y1.min(sh);
        for px in 0..pw {
            let x0 = ((px as u64 * sw as u64) / pw as u64) as u32;
            let x1 = (((px + 1) as u64 * sw as u64) / pw as u64).max(x0 as u64 + 1) as u32;
            let x1 = x1.min(sw);
            let mut sum = [0.0_f32; 3];
            let mut cnt = 0.0_f32;
            for sy in y0..y1 {
                let row = (sy * sw) as usize;
                for sx in x0..x1 {
                    let p = img.linear_rec2020[row + sx as usize];
                    sum[0] += p[0];
                    sum[1] += p[1];
                    sum[2] += p[2];
                    cnt += 1.0;
                }
            }
            let inv = 1.0 / cnt.max(1.0);
            out.push([sum[0] * inv, sum[1] * inv, sum[2] * inv]);
        }
    }
    (pw, ph, out)
}

fn compute_proxy_restored_spectra(
    img: &DecodedImage,
    doc: &EditDocument,
) -> (u32, u32, Vec<[f32; NUM_BANDS]>) {
    let (pw, ph, rec_pixels) = downsample_proxy_grid(img);
    let n = rec_pixels.len();
    let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);

    // Input auto metering matching pipeline::compute_input_meter_gain
    let meter_gain = if doc.input.auto_exposure_mode == InputMeteringMode::Manual {
        1.0
    } else {
        let mut sum_y = 0.0_f64;
        for p in &img.linear_rec2020 {
            let r = (wb_m[0][0] * p[0] + wb_m[0][1] * p[1] + wb_m[0][2] * p[2]).max(0.0);
            let g = (wb_m[1][0] * p[0] + wb_m[1][1] * p[1] + wb_m[1][2] * p[2]).max(0.0);
            let b = (wb_m[2][0] * p[0] + wb_m[2][1] * p[1] + wb_m[2][2] * p[2]).max(0.0);
            sum_y += (0.26270021 * r + 0.67799807 * g + 0.05930172 * b) as f64;
        }
        let avg_y = (sum_y / img.linear_rec2020.len().max(1) as f64) as f32;
        if avg_y > 1e-5 && avg_y.is_finite() {
            (0.184 / avg_y).clamp(1.0 / 64.0, 64.0)
        } else {
            1.0
        }
    };
    let exp_mul = meter_gain * doc.input.exposure_ev.exp2();

    let mut work = Vec::with_capacity(n);
    let mut log_y = Vec::with_capacity(n);
    for p in &rec_pixels {
        let wb = mul_mat3(&wb_m, *p);
        let rgb = [
            (wb[0] * exp_mul).max(0.0),
            (wb[1] * exp_mul).max(0.0),
            (wb[2] * exp_mul).max(0.0),
        ];
        let y = (0.26270021 * rgb[0] + 0.67799807 * rgb[1] + 0.05930172 * rgb[2]).max(1e-6);
        log_y.push((y / 0.184).log2());
        work.push((rgb, y));
    }

    let hi = doc.input.highlights;
    let sh = doc.input.shadows;
    let has_hi_sh = hi.abs() > 1e-4 || sh.abs() > 1e-4;
    let mut l_guide = log_y.clone();
    if has_hi_sh && pw > 2 && ph > 2 {
        let rad: isize = 2;
        let eps = 0.06_f32;
        let pwu = pw as usize;
        let phu = ph as usize;
        let mut mean_h = vec![(0.0_f32, 0.0_f32); n];
        for y in 0..phu {
            for x in 0..pwu {
                let mut si = 0.0_f32;
                let mut si2 = 0.0_f32;
                let mut c = 0.0_f32;
                for dx in -rad..=rad {
                    let sx = (x as isize + dx).clamp(0, pwu as isize - 1) as usize;
                    let v = log_y[y * pwu + sx];
                    si += v;
                    si2 += v * v;
                    c += 1.0;
                }
                mean_h[y * pwu + x] = (si / c, si2 / c);
            }
        }
        for y in 0..phu {
            for x in 0..pwu {
                let mut mi = 0.0_f32;
                let mut mii = 0.0_f32;
                let mut c = 0.0_f32;
                for dy in -rad..=rad {
                    let sy = (y as isize + dy).clamp(0, phu as isize - 1) as usize;
                    let (a, b) = mean_h[sy * pwu + x];
                    mi += a;
                    mii += b;
                    c += 1.0;
                }
                let mean_i = mi / c;
                let var_i = (mii / c - mean_i * mean_i).max(0.0);
                let a = var_i / (var_i + eps);
                let b = (1.0 - a) * mean_i;
                l_guide[y * pwu + x] = a * log_y[y * pwu + x] + b;
            }
        }
    }

    let mut specs = Vec::with_capacity(n);
    for idx in 0..n {
        let (rgb, y_in) = work[idx];
        let mut recovered = log_y[idx];
        if has_hi_sh {
            let lg = l_guide[idx];
            let p_h = (lg + 0.25).max(0.0);
            let q_h = (p_h * p_h) / (p_h + 0.30);
            let hi_coef = if hi >= 0.0 { 0.94 } else { 0.90 };
            let delta_hi = -hi * hi_coef * q_h;

            let p_s = (-lg + 0.25).max(0.0);
            let q_s = (p_s * p_s) / (p_s + 0.30);
            let sh_coef = if sh >= 0.0 { 0.94 } else { 1.00 };
            let delta_sh = sh * sh_coef * q_s;

            recovered += delta_hi + delta_sh;
        }
        let curved_log = evaluate_curve(
            &doc.input.luma_curve,
            recovered,
            ExtrapolationMode::Tangent,
        );
        let target_y = 0.184 * curved_log.clamp(-20.0, 20.0).exp2();
        let scale = target_y / y_in;
        let final_rgb = [
            (rgb[0] * scale).max(0.0),
            (rgb[1] * scale).max(0.0),
            (rgb[2] * scale).max(0.0),
        ];
        specs.push(rec2020_to_spectrum(final_rgb));
    }
    (pw, ph, specs)
}

fn get_or_build_proxy(
    img: &DecodedImage,
    img_id: u64,
    doc: &EditDocument,
) -> (u32, u32, Vec<[f32; NUM_BANDS]>) {
    let input_hash = hash_restore_inputs(doc);
    if img_id != 0 {
        if let Ok(guard) = proxy_cache().lock() {
            if let Some(ref entry) = *guard {
                if entry.img_id == img_id && entry.input_hash == input_hash {
                    return (entry.width, entry.height, entry.restored_specs.clone());
                }
            }
        }
    }
    let (pw, ph, specs) = compute_proxy_restored_spectra(img, doc);
    if img_id != 0 {
        if let Ok(mut guard) = proxy_cache().lock() {
            *guard = Some(CachedProxyGrid {
                img_id,
                input_hash,
                width: pw,
                height: ph,
                restored_specs: specs.clone(),
            });
        }
    }
    (pw, ph, specs)
}

struct SimResult {
    /// Absorbed latent spectra per visible chromogenic layer (ordered matching `chromo_layers`).
    latent: Vec<Vec<[f32; NUM_BANDS]>>,
    ref_energy: Vec<f32>,
    /// Per-layer pure W factor per pixel (for chromogenic layers)
    pure_factors: Vec<Vec<f32>>,
    /// Accumulated incident spectrum arriving at `target_layer_idx` (downward pass + upward reflection bounces).
    target_incident: Vec<[f32; NUM_BANDS]>,
    /// For filter layer reflection viz: accumulated spectrum transmitted by target filter.
    filter_incident_spec: [f32; NUM_BANDS],
}

/// Returns precomputed `(ew, band_vis)` for `compute_bypass_base_field_fast`.
fn precompute_ew_and_vis(
    beams: &[[f32; NUM_BANDS]],
    resp: &[f32; NUM_BANDS],
) -> (Vec<f32>, [f32; NUM_BANDS]) {
    let mut band_vis = [0.0_f32; NUM_BANDS];
    for (b, out) in band_vis.iter_mut().enumerate() {
        *out = band_visual_visibility(b);
    }
    let mut ew = Vec::with_capacity(beams.len());
    for beam in beams {
        let mut sw = 0.0_f32;
        for b in 0..NUM_BANDS {
            sw += beam[b] * resp[b] * band_vis[b];
        }
        ew.push(sw);
    }
    (ew, band_vis)
}

/// Fast bilateral stray-light bypass weight `g in [0, 1]` using precomputed `ew` and 3x3 spatial LUT.
fn compute_bypass_base_field_with_ew(
    beams: &[[f32; NUM_BANDS]],
    ew: &[f32],
    w: u32,
    h: u32,
    ch: &ChromogenicLayer,
    resp: &[f32; NUM_BANDS],
    ref_e: f32,
    stray_tol: f32,
) -> Vec<f32> {
    let n = beams.len();
    if stray_tol <= 1e-5 {
        return vec![0.0; n];
    }
    let stray_w = evaluate_stray_light_weights(&ch.sources, resp, stray_tol);
    let mut es = Vec::with_capacity(n);
    for beam in beams {
        let mut ss = 0.0_f32;
        for b in 0..NUM_BANDS {
            ss += beam[b] * stray_w[b];
        }
        es.push(ss);
    }

    let pwu = w as usize;
    let phu = h as usize;
    let rad: isize = if pwu * phu == 1 { 0 } else { 1 };
    let inv_2sig_sp = 1.0 / (2.0 * 2.0 * 2.0);
    let inv_2sig_rg = 1.0 / (2.0 * 0.90 * 0.90);
    let eps_floor = 0.002 * ref_e.max(1e-6);

    // Precompute spatial 3x3 Gaussian LUT and per-pixel log energy
    let mut sp_lut = [0.0_f32; 9];
    for dy in -1_isize..=1 {
        for dx in -1_isize..=1 {
            let idx = ((dy + 1) * 3 + (dx + 1)) as usize;
            sp_lut[idx] = (-((dx * dx + dy * dy) as f32) * inv_2sig_sp).exp();
        }
    }
    let log_tot: Vec<f32> = (0..n)
        .map(|i| (ew[i] + es[i]).max(1e-6).log2())
        .collect();

    let mut out = vec![0.0_f32; n];
    for y in 0..phu {
        for x in 0..pwu {
            let c_idx = y * pwu + x;
            let c_log = log_tot[c_idx];
            let mut acc_w = 0.0_f32;
            let mut acc_s = 0.0_f32;
            let mut w_sum = 0.0_f32;
            for dy in -rad..=rad {
                let sy = (y as isize + dy).clamp(0, phu as isize - 1) as usize;
                let lut_row = ((dy + 1) * 3) as usize;
                let row_off = sy * pwu;
                for dx in -rad..=rad {
                    let sx = (x as isize + dx).clamp(0, pwu as isize - 1) as usize;
                    let n_idx = row_off + sx;
                    let dlog = log_tot[n_idx] - c_log;
                    let wt = sp_lut[lut_row + (dx + 1) as usize]
                        * (-(dlog * dlog) * inv_2sig_rg).exp();
                    acc_w += ew[n_idx] * wt;
                    acc_s += es[n_idx] * wt;
                    w_sum += wt;
                }
            }
            let avg_w = acc_w / w_sum.max(1e-6);
            let avg_s = acc_s / w_sum.max(1e-6);
            if avg_s > 1e-7 {
                let r = avg_s / (avg_s + avg_w + eps_floor);
                let u_k = (1.35 * r).clamp(0.0, 1.0);
                let g = (u_k * u_k) / (u_k * u_k + (1.0 - u_k) * (1.0 - u_k) * 1.15 + 1e-6);
                out[c_idx] = g.clamp(0.0, 1.0);
            }
        }
    }
    out
}

fn compute_pure_factor_field(
    beams: &[[f32; NUM_BANDS]],
    w: u32,
    h: u32,
    ch: &ChromogenicLayer,
    resp: &[f32; NUM_BANDS],
    ref_e: f32,
) -> Vec<f32> {
    let n = beams.len();
    let perm = ch.stray_light_permeability.clamp(0.0, 1.0);
    if ch.stray_light_tolerance <= 1e-5 || perm <= 1e-5 {
        return vec![1.0; n];
    }
    let (ew, _) = precompute_ew_and_vis(beams, resp);
    let g = compute_bypass_base_field_with_ew(
        beams,
        &ew,
        w,
        h,
        ch,
        resp,
        ref_e,
        ch.stray_light_tolerance,
    );
    g.into_iter()
        .map(|gv| (1.0 - perm * gv).clamp(0.0, 1.0))
        .collect()
}

fn simulate_layer_stack(
    specs: &[[f32; NUM_BANDS]],
    w: u32,
    h: u32,
    doc: &EditDocument,
    target_layer_idx: usize,
) -> SimResult {
    let basis = spectral_basis();
    let n_px = specs.len();
    let n_layers = doc.layers.len();

    let mut layer_to_chromo = vec![None; n_layers];
    let mut chromo_resps = Vec::new();
    let mut ref_energy = Vec::new();
    let mut filter_trans = vec![None; n_layers];
    let mut has_refl = false;

    for (idx, layer) in doc.layers.iter().enumerate() {
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Chromogenic(ch) => {
                layer_to_chromo[idx] = Some(chromo_resps.len());
                let base_resp = evaluate_sources_base_response(&ch.sources);
                let resp = evaluate_sources_response(&ch.sources);
                let ref_e: f32 =
                    (0..NUM_BANDS).map(|b| base_resp[b] * basis.d65[b]).sum::<f32>() * 0.5;
                ref_energy.push(ref_e.max(1e-6));
                chromo_resps.push(resp);
            }
            LayerKind::Filter(fl) => {
                if fl.reflection > 1e-4 {
                    has_refl = true;
                }
                let mut tr = [1.0_f32; NUM_BANDS];
                for (b, out_t) in tr.iter_mut().enumerate() {
                    let av = evaluate_curve(
                        &fl.filter_curve,
                        band_wavelength(b),
                        ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
                    );
                    *out_t = (1.0 - av).clamp(0.0, 1.0);
                }
                filter_trans[idx] = Some(tr);
            }
        }
    }

    let c_count = chromo_resps.len();
    let mut latent = vec![vec![[0.0_f32; NUM_BANDS]; n_px]; c_count];
    let mut pure_factors = vec![vec![1.0_f32; n_px]; c_count];
    let mut target_incident = vec![[0.0_f32; NUM_BANDS]; n_px];
    let mut filter_incident_spec = [0.0_f32; NUM_BANDS];

    let max_bounces = if has_refl { 3 } else { 0 };
    let mut pending_up = vec![vec![[0.0_f32; NUM_BANDS]; n_px]; n_layers];
    let mut pending_down = vec![vec![[0.0_f32; NUM_BANDS]; n_px]; n_layers];
    let mut going_down = true;

    for pass in 0..=max_bounces {
        if going_down {
            let mut beam = if pass == 0 {
                specs.to_vec()
            } else {
                vec![[0.0_f32; NUM_BANDS]; n_px]
            };
            let mut next_up = vec![vec![[0.0_f32; NUM_BANDS]; n_px]; n_layers];

            for idx in 0..n_layers {
                if idx > 0 {
                    for p in 0..n_px {
                        for b in 0..NUM_BANDS {
                            beam[p][b] += pending_down[idx - 1][p][b];
                        }
                    }
                    pending_down[idx - 1].fill([0.0; NUM_BANDS]);
                }
                if idx == target_layer_idx {
                    for p in 0..n_px {
                        for b in 0..NUM_BANDS {
                            target_incident[p][b] += beam[p][b];
                        }
                    }
                }
                let layer = &doc.layers[idx];
                if !layer.visible {
                    continue;
                }
                match &layer.kind {
                    LayerKind::Chromogenic(ch) => {
                        let ci = layer_to_chromo[idx].unwrap();
                        let resp = &chromo_resps[ci];
                        let pf = compute_pure_factor_field(&beam, w, h, ch, resp, ref_energy[ci]);
                        if pass == 0 {
                            pure_factors[ci] = pf.clone();
                        }
                        let alpha = ch.absorption.clamp(0.0, 1.0);
                        for p in 0..n_px {
                            let fac = alpha * pf[p];
                            for b in 0..NUM_BANDS {
                                let ab = beam[p][b] * resp[b] * fac;
                                latent[ci][p][b] += ab;
                                beam[p][b] = (beam[p][b] - ab).max(0.0);
                            }
                        }
                    }
                    LayerKind::Filter(fl) => {
                        let tr = filter_trans[idx].as_ref().unwrap();
                        let refl = fl.reflection.clamp(0.0, 1.0);
                        for p in 0..n_px {
                            for b in 0..NUM_BANDS {
                                let flt = beam[p][b] * tr[b];
                                if idx == target_layer_idx {
                                    filter_incident_spec[b] += flt;
                                }
                                next_up[idx][p][b] += flt * refl;
                                beam[p][b] = flt * (1.0 - refl);
                            }
                        }
                    }
                }
            }
            pending_up = next_up;
        } else {
            let mut beam = vec![[0.0_f32; NUM_BANDS]; n_px];
            let mut next_down = vec![vec![[0.0_f32; NUM_BANDS]; n_px]; n_layers];

            for idx in (0..n_layers).rev() {
                if idx + 1 < n_layers {
                    for p in 0..n_px {
                        for b in 0..NUM_BANDS {
                            beam[p][b] += pending_up[idx + 1][p][b];
                        }
                    }
                    pending_up[idx + 1].fill([0.0; NUM_BANDS]);
                }
                if idx == target_layer_idx {
                    for p in 0..n_px {
                        for b in 0..NUM_BANDS {
                            target_incident[p][b] += beam[p][b];
                        }
                    }
                }
                let layer = &doc.layers[idx];
                if !layer.visible {
                    continue;
                }
                match &layer.kind {
                    LayerKind::Chromogenic(ch) => {
                        let ci = layer_to_chromo[idx].unwrap();
                        let resp = &chromo_resps[ci];
                        let pf = compute_pure_factor_field(&beam, w, h, ch, resp, ref_energy[ci]);
                        let alpha = ch.absorption.clamp(0.0, 1.0);
                        for p in 0..n_px {
                            let fac = alpha * pf[p];
                            for b in 0..NUM_BANDS {
                                let ab = beam[p][b] * resp[b] * fac;
                                latent[ci][p][b] += ab;
                                beam[p][b] = (beam[p][b] - ab).max(0.0);
                            }
                        }
                    }
                    LayerKind::Filter(fl) => {
                        let tr = filter_trans[idx].as_ref().unwrap();
                        let refl = fl.reflection.clamp(0.0, 1.0);
                        for p in 0..n_px {
                            for b in 0..NUM_BANDS {
                                let flt = beam[p][b] * tr[b];
                                next_down[idx][p][b] += flt * refl;
                                beam[p][b] = flt * (1.0 - refl);
                            }
                        }
                    }
                }
            }
            pending_down = next_down;
        }

        let rem: f32 = if going_down {
            pending_up.iter().flatten().flatten().sum()
        } else {
            pending_down.iter().flatten().flatten().sum()
        };
        if rem < 1e-4 * n_px as f32 {
            break;
        }
        going_down = !going_down;
    }

    SimResult {
        latent,
        ref_energy,
        pure_factors,
        target_incident,
        filter_incident_spec,
    }
}

fn scalar_blur_1px_separable(buf: &[f32], w: u32, h: u32) -> Vec<f32> {
    let n = buf.len();
    if w <= 1 && h <= 1 {
        return buf.to_vec();
    }
    let pwu = w as usize;
    let phu = h as usize;
    let weights = [0.24_f32, 0.52, 0.24];
    let mut tmp = vec![0.0_f32; n];
    for y in 0..phu {
        for x in 0..pwu {
            let mut acc = 0.0_f32;
            for (k, &wt) in weights.iter().enumerate() {
                let sx = (x as isize + k as isize - 1).clamp(0, pwu as isize - 1) as usize;
                acc += buf[y * pwu + sx] * wt;
            }
            tmp[y * pwu + x] = acc;
        }
    }
    let mut out = vec![0.0_f32; n];
    for y in 0..phu {
        for x in 0..pwu {
            let mut acc = 0.0_f32;
            for (k, &wt) in weights.iter().enumerate() {
                let sy = (y as isize + k as isize - 1).clamp(0, phu as isize - 1) as usize;
                acc += tmp[sy * pwu + x] * wt;
            }
            out[y * pwu + x] = acc;
        }
    }
    out
}

fn compute_dir_inhibitor(
    latent: &[[f32; NUM_BANDS]],
    ref_e: f32,
    gain: f32,
    w: u32,
    h: u32,
) -> Vec<f32> {
    let raw: Vec<f32> = latent
        .iter()
        .map(|s| {
            let sum: f32 = s.iter().sum();
            let e_norm = (sum / ref_e.max(1e-6)) * gain.max(0.0);
            e_norm / (e_norm + 0.184)
        })
        .collect();
    scalar_blur_1px_separable(&raw, w, h)
}

#[inline]
fn eval_dir_supp_weight(b_releaser: f32, strength: f32, tolerance: f32) -> f32 {
    let s = strength.clamp(0.0, 1.0);
    let tol = tolerance.clamp(0.0, 1.0);
    if s <= 1e-5 || tol <= 1e-5 {
        return 0.0;
    }
    let tau = 1.0 - 0.95 * tol;
    let excess = (b_releaser - tau).max(0.0);
    if excess <= 1e-6 {
        return 0.0;
    }
    let u = (excess / (1.0 - tau).max(0.05)).clamp(0.0, 1.0);
    let g = (u * u) / (u * u + (1.0 - u) * 0.28 + 1e-6);
    (s * g).clamp(0.0, 1.0)
}

fn compute_layer_base_emit_rec2020_with_lut(
    latent: &[[f32; NUM_BANDS]],
    ref_e: f32,
    ch: &ChromogenicLayer,
    gain_override: Option<f32>,
    hue_lut: &[[f32; 4]],
) -> Vec<[f32; 3]> {
    let eff_ca = ch.effective_curve_a();
    let eff_cb = ch.effective_curve_b();
    let gain = gain_override.unwrap_or(ch.gain).clamp(0.0, 4.0);
    let hue_n = HUE_SPEC_LUT_SIZE;
    latent
        .iter()
        .map(|s| {
            let sum: f32 = s.iter().sum();
            let e_norm = sum / ref_e.max(1e-6);
            if e_norm <= 1e-7 {
                return [0.0, 0.0, 0.0];
            }
            let log_e = (e_norm / 0.184).log2();
            let log_emit = evaluate_curve(&eff_ca, log_e, ExtrapolationMode::Tangent);
            let hue_norm = evaluate_curve(
                &eff_cb,
                log_e,
                ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
            )
            .clamp(0.0, 1.0);
            let h_pos = hue_norm * (hue_n - 1) as f32;
            let h0 = (h_pos.floor() as usize).min(hue_n - 2);
            let h1 = h0 + 1;
            let ht = h_pos - h0 as f32;
            let c0 = hue_lut[h0];
            let c1 = hue_lut[h1];
            let rec_unit = [
                c0[0] + (c1[0] - c0[0]) * ht,
                c0[1] + (c1[1] - c0[1]) * ht,
                c0[2] + (c1[2] - c0[2]) * ht,
            ];
            let emit_scale = 0.184 * log_emit.clamp(-16.0, 16.0).exp2() * gain;
            [
                (rec_unit[0] * emit_scale).max(0.0),
                (rec_unit[1] * emit_scale).max(0.0),
                (rec_unit[2] * emit_scale).max(0.0),
            ]
        })
        .collect()
}

fn build_optical_cache_state(
    img: &DecodedImage,
    img_id: u64,
    input_hash: u64,
    optical_hash: u64,
    doc: &EditDocument,
    layer_idx: usize,
) -> Option<CachedOpticalState> {
    let layer = &doc.layers[layer_idx];
    let (pw, ph, proxy_specs) = get_or_build_proxy(img, img_id, doc);
    let n_px = proxy_specs.len();
    if n_px == 0 {
        return None;
    }

    let sim = simulate_layer_stack(&proxy_specs, pw, ph, doc, layer_idx);
    let basis = spectral_basis();
    let white_spec = rec2020_to_spectrum([1.0, 1.0, 1.0]);

    let mut visible_chromo_indices = Vec::new();
    let mut visible_chromo_refs = Vec::new();
    let mut target_chromo_idx: Option<usize> = None;
    let mut upper_chromo_count = 0_usize;

    for (li, l) in doc.layers.iter().enumerate() {
        if let LayerKind::Chromogenic(ch) = &l.kind {
            if l.visible {
                let ci = visible_chromo_refs.len();
                if li == layer_idx {
                    target_chromo_idx = Some(ci);
                }
                if li < layer_idx {
                    upper_chromo_count += 1;
                }
                visible_chromo_indices.push(li);
                visible_chromo_refs.push(ch);
            }
        }
    }

    let visible_chromo_count = visible_chromo_refs.len();

    if let LayerKind::Filter(_) = &layer.kind {
        let refl_stops = if !layer.visible || upper_chromo_count == 0 {
            vec![[0, 0, 0]; VIZ_STOPS]
        } else {
            let mut upper_emit_sum = 0.0_f32;
            for (ci, &li) in visible_chromo_indices.iter().enumerate() {
                if li >= layer_idx {
                    continue;
                }
                let ch = visible_chromo_refs[ci];
                let hue_lut = bake_layer_hue_rec2020_lut(ch.output_softness.clamp(0.0, 1.0));
                let emits = compute_layer_base_emit_rec2020_with_lut(
                    &sim.latent[ci],
                    sim.ref_energy[ci],
                    ch,
                    None,
                    &hue_lut,
                );
                for rgb in emits {
                    upper_emit_sum += rgb[0] + rgb[1] + rgb[2];
                }
            }
            let flt_rgb = spectrum_to_rec2020(&sim.filter_incident_spec);
            let flt_rgb_sum =
                (flt_rgb[0].max(0.0) + flt_rgb[1].max(0.0) + flt_rgb[2].max(0.0)).max(0.0);
            let r_max = if upper_emit_sum <= 1e-6 {
                0.0
            } else {
                (flt_rgb_sum / upper_emit_sum.max(1e-6)).clamp(0.0, 1.0)
            };
            let lstar_max = linear_y_to_perceptual(r_max);
            (0..VIZ_STOPS)
                .map(|k| perceptual_gray_srgb((k as f32 / (VIZ_STOPS - 1) as f32) * lstar_max))
                .collect()
        };
        return Some(CachedOpticalState {
            img_id,
            input_hash,
            optical_hash,
            layer_idx,
            pw,
            ph,
            n_px,
            target_chromo_idx: None,
            base_emits_actual_unit: Vec::new(),
            target_latent: Vec::new(),
            target_ref_e: 1.0,
            absorption_stops: Vec::new(),
            fallback_w_hue: [1.0, 1.0, 1.0],
            filter_reflection_stops: Some(refl_stops),
        });
    }

    let LayerKind::Chromogenic(ch) = &layer.kind else {
        return None;
    };
    let Some(c_idx) = target_chromo_idx else {
        return Some(CachedOpticalState {
            img_id,
            input_hash,
            optical_hash,
            layer_idx,
            pw,
            ph,
            n_px,
            target_chromo_idx: None,
            base_emits_actual_unit: Vec::new(),
            target_latent: Vec::new(),
            target_ref_e: 1.0,
            absorption_stops: vec![[0, 0, 0]; VIZ_STOPS],
            fallback_w_hue: [1.0, 1.0, 1.0],
            filter_reflection_stops: None,
        });
    };

    let resp = evaluate_sources_response(&ch.sources);
    let ref_e = sim.ref_energy[c_idx];

    // Probe simulation: target layer made transparent (absorption = 0, no stray bypass) so the
    // incident spectrum used by the slider tracks never depends on the target's own sliders.
    let probe_doc = doc_with_target(doc, layer_idx, Some(0.0), 0.0, 0.0);
    let probe = simulate_layer_stack(&proxy_specs, pw, ph, &probe_doc, layer_idx);

    // 1. Absorption stops
    let mut max_abs_actual = 0.0_f32;
    let mut sum_abs_spec = [0.0_f32; NUM_BANDS];
    for (p, inc) in probe.target_incident.iter().enumerate() {
        let pf = sim.pure_factors[c_idx][p];
        let mut px_e = 0.0_f32;
        for b in 0..NUM_BANDS {
            let c = inc[b] * resp[b] * pf;
            px_e += c;
            sum_abs_spec[b] += c;
        }
        if px_e > max_abs_actual {
            max_abs_actual = px_e;
        }
    }
    let white_max_abs: f32 = (0..NUM_BANDS)
        .map(|b| white_spec[b] * resp[b])
        .sum::<f32>()
        .max(1e-6);
    let abs_right_val = (max_abs_actual / white_max_abs).clamp(0.0, 1.0);
    let abs_lstar_max = linear_y_to_perceptual(abs_right_val);
    let fallback_w_hue = {
        let mut w_spec = [0.0_f32; NUM_BANDS];
        for b in 0..NUM_BANDS {
            w_spec[b] = resp[b] * basis.d65[b];
        }
        spectrum_to_pure_lin_srgb(&w_spec).unwrap_or([1.0, 1.0, 1.0])
    };
    let abs_hue = spectrum_to_pure_lin_srgb(&sum_abs_spec).unwrap_or(fallback_w_hue);
    let absorption_stops: Vec<[u8; 3]> = (0..VIZ_STOPS)
        .map(|k| {
            let t = k as f32 / (VIZ_STOPS - 1) as f32;
            perceptual_colored_srgb(abs_hue, t * abs_lstar_max)
        })
        .collect();

    // Actual per-layer unit-gain emissions (target stored at gain = 1.0)
    let mut base_emits_actual_unit = Vec::with_capacity(visible_chromo_count);
    for (j, l_ref) in visible_chromo_refs.iter().enumerate() {
        let hue_lut = bake_layer_hue_rec2020_lut(l_ref.output_softness.clamp(0.0, 1.0));
        let gain_ovr = if j == c_idx { Some(1.0) } else { None };
        base_emits_actual_unit.push(compute_layer_base_emit_rec2020_with_lut(
            &sim.latent[j],
            sim.ref_energy[j],
            l_ref,
            gain_ovr,
            &hue_lut,
        ));
    }

    Some(CachedOpticalState {
        img_id,
        input_hash,
        optical_hash,
        layer_idx,
        pw,
        ph,
        n_px,
        target_chromo_idx: Some(c_idx),
        base_emits_actual_unit,
        target_latent: sim.latent[c_idx].clone(),
        target_ref_e: ref_e,
        absorption_stops,
        fallback_w_hue,
        filter_reflection_stops: None,
    })
}

/// Clones `doc` overriding the target chromogenic layer's absorption (optional) and stray settings.
fn doc_with_target(
    doc: &EditDocument,
    layer_idx: usize,
    absorption: Option<f32>,
    stray_tol: f32,
    stray_perm: f32,
) -> EditDocument {
    let mut d = doc.clone();
    if let Some(layer) = d.layers.get_mut(layer_idx) {
        if let LayerKind::Chromogenic(ref mut ch) = layer.kind {
            if let Some(a) = absorption {
                ch.absorption = a;
            }
            ch.stray_light_tolerance = stray_tol;
            ch.stray_light_permeability = stray_perm;
        }
    }
    d
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StrayKind {
    Tolerance,
    Permeability,
}

static STRAY_STOPS_CACHE: OnceLock<Mutex<HashMap<u64, Vec<[u8; 3]>>>> = OnceLock::new();

/// Total Linear Rec.2020 emission split into `(others_total, self_total)`.
fn split_total_emit(
    sim: &SimResult,
    refs: &[&ChromogenicLayer],
    luts: &[[[f32; 4]; HUE_SPEC_LUT_SIZE]],
    target_idx: usize,
) -> ([f32; 3], [f32; 3]) {
    let mut others = [0.0_f32; 3];
    let mut self_tot = [0.0_f32; 3];
    for (j, l_ref) in refs.iter().enumerate() {
        let emits = compute_layer_base_emit_rec2020_with_lut(
            &sim.latent[j],
            sim.ref_energy[j],
            l_ref,
            None,
            &luts[j],
        );
        let dst = if j == target_idx { &mut self_tot } else { &mut others };
        for rgb in emits {
            dst[0] += rgb[0];
            dst[1] += rgb[1];
            dst[2] += rgb[2];
        }
    }
    (others, self_tot)
}

/// Stray tolerance / permeability tracks. Every stop is simulated with the slider's own value
/// overridden, so the result never depends on that slider's current value (self-invariant).
/// Colour = incremental emission of the other layers caused by the bypassed light; brightness =
/// CIE L* of (bypassed energy / total raw self absorption). Zero effect => pure black.
fn compute_stray_stops(
    proxy_specs: &[[f32; NUM_BANDS]],
    pw: u32,
    ph: u32,
    doc: &EditDocument,
    layer_idx: usize,
    kind: StrayKind,
) -> Vec<[u8; 3]> {
    let black = vec![[0_u8, 0, 0]; VIZ_STOPS];
    let LayerKind::Chromogenic(ch) = &doc.layers[layer_idx].kind else {
        return black;
    };
    let alpha = ch.absorption.clamp(0.0, 1.0);
    let tol_cur = ch.stray_light_tolerance.clamp(0.0, 1.0);
    let perm_cur = ch.stray_light_permeability.clamp(0.0, 1.0);
    if alpha <= 1e-5 {
        return black;
    }
    match kind {
        StrayKind::Tolerance if perm_cur <= 1e-5 => return black,
        StrayKind::Permeability if tol_cur <= 1e-5 => return black,
        _ => {}
    }

    let mut refs: Vec<&ChromogenicLayer> = Vec::new();
    let mut c_idx = None;
    for (li, l) in doc.layers.iter().enumerate() {
        if let LayerKind::Chromogenic(c) = &l.kind {
            if l.visible {
                if li == layer_idx {
                    c_idx = Some(refs.len());
                }
                refs.push(c);
            }
        }
    }
    let Some(c_idx) = c_idx else {
        return black;
    };

    let resp = evaluate_sources_response(&ch.sources);
    let probe_doc = doc_with_target(doc, layer_idx, Some(0.0), 0.0, 0.0);
    let probe = simulate_layer_stack(proxy_specs, pw, ph, &probe_doc, layer_idx);
    let ref_e = probe.ref_energy[c_idx];
    let n_px = proxy_specs.len();

    let mut raw_abs = Vec::with_capacity(n_px);
    let mut total_raw = 0.0_f32;
    for inc in &probe.target_incident {
        let mut s = 0.0_f32;
        for b in 0..NUM_BANDS {
            s += inc[b] * resp[b];
        }
        let e = alpha * s;
        total_raw += e;
        raw_abs.push(e);
    }
    if total_raw <= 1e-7 {
        return black;
    }
    let (ew_inc, _) = precompute_ew_and_vis(&probe.target_incident, &resp);

    let luts: Vec<[[f32; 4]; HUE_SPEC_LUT_SIZE]> = refs
        .iter()
        .map(|c| bake_layer_hue_rec2020_lut(c.output_softness.clamp(0.0, 1.0)))
        .collect();
    let off_doc = doc_with_target(doc, layer_idx, None, 0.0, perm_cur);
    let sim_off = simulate_layer_stack(proxy_specs, pw, ph, &off_doc, layer_idx);
    let (others_off, self_off) = split_total_emit(&sim_off, &refs, &luts, c_idx);
    // Potential hue of the other layers (Curve B @ 0 EV) used only when no incremental emission exists.
    let potential_rgb = {
        let mut acc = [0.0_f32; 3];
        for (j, c) in refs.iter().enumerate() {
            if j == c_idx {
                continue;
            }
            let hue = evaluate_curve(
                &c.effective_curve_b(),
                0.0,
                ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
            )
            .clamp(0.0, 1.0);
            let p = hue_to_rec2020_pure(hue);
            acc[0] += p[0];
            acc[1] += p[1];
            acc[2] += p[2];
        }
        acc
    };

    (0..VIZ_STOPS)
        .map(|k| {
            let t = k as f32 / (VIZ_STOPS - 1) as f32;
            let (tol_v, perm_v) = match kind {
                StrayKind::Tolerance => ((((1.0 + 2.45_f32).powf(t) - 1.0) / 2.45).clamp(0.0, 1.0), perm_cur),
                StrayKind::Permeability => (tol_cur, t),
            };
            if tol_v <= 1e-5 || perm_v <= 1e-5 {
                return [0, 0, 0];
            }
            let g = compute_bypass_base_field_with_ew(
                &probe.target_incident,
                &ew_inc,
                pw,
                ph,
                ch,
                &resp,
                ref_e,
                tol_v,
            );
            let mut drop_sum = 0.0_f32;
            for p in 0..n_px {
                drop_sum += raw_abs[p] * (perm_v * g[p]).clamp(0.0, 1.0);
            }
            let lstar = linear_y_to_perceptual((drop_sum / total_raw).clamp(0.0, 1.0));
            if lstar <= 1e-6 {
                return [0, 0, 0];
            }
            let v_doc = doc_with_target(doc, layer_idx, None, tol_v, perm_v);
            let sim_v = simulate_layer_stack(proxy_specs, pw, ph, &v_doc, layer_idx);
            let (others_v, self_v) = split_total_emit(&sim_v, &refs, &luts, c_idx);

            // 1. Direct incremental colour highlighted in other layers by bypassed stray light.
            let delta_others = [
                (others_v[0] - others_off[0]).max(0.0),
                (others_v[1] - others_off[1]).max(0.0),
                (others_v[2] - others_off[2]).max(0.0),
            ];
            // 2. Complementary colour relatively highlighted across the whole stack when this layer
            //    sheds stray light and weakens its own emission (`self_drop = self_off - self_v`).
            let self_drop = [
                (self_off[0] - self_v[0]).max(0.0),
                (self_off[1] - self_v[1]).max(0.0),
                (self_off[2] - self_v[2]).max(0.0),
            ];
            let drop_max = self_drop[0].max(self_drop[1]).max(self_drop[2]);
            let drop_sum = self_drop[0] + self_drop[1] + self_drop[2];
            let raw_comp = [
                (drop_max - self_drop[0]).max(0.0),
                (drop_max - self_drop[1]).max(0.0),
                (drop_max - self_drop[2]).max(0.0),
            ];
            let comp_sum = raw_comp[0] + raw_comp[1] + raw_comp[2];
            let comp_weighted = if comp_sum > 1e-7 && drop_sum > 1e-7 {
                // Scale complementary contribution by shed energy so it blends physically with other layers' gain.
                let sc = (drop_sum * 0.65) / comp_sum;
                [raw_comp[0] * sc, raw_comp[1] * sc, raw_comp[2] * sc]
            } else {
                [0.0; 3]
            };
            let combined_highlight = [
                delta_others[0] + comp_weighted[0],
                delta_others[1] + comp_weighted[1],
                delta_others[2] + comp_weighted[2],
            ];
            let hue = rec2020_to_pure_lin_srgb(combined_highlight)
                .or_else(|| rec2020_to_pure_lin_srgb(delta_others))
                .or_else(|| rec2020_to_pure_lin_srgb(raw_comp))
                .or_else(|| rec2020_to_pure_lin_srgb(others_off))
                .or_else(|| rec2020_to_pure_lin_srgb(potential_rgb))
                .unwrap_or([1.0, 1.0, 1.0]);
            perceptual_colored_srgb(hue, lstar)
        })
        .collect()
}

fn stray_stops_cached(
    img: &DecodedImage,
    img_id: u64,
    doc: &EditDocument,
    layer_idx: usize,
    kind: StrayKind,
) -> Vec<[u8; 3]> {
    let key = {
        let mut h = DefaultHasher::new();
        img_id.hash(&mut h);
        hash_restore_inputs(doc).hash(&mut h);
        layer_idx.hash(&mut h);
        (kind == StrayKind::Tolerance).hash(&mut h);
        hash_optical_stack_ex(
            doc,
            layer_idx,
            kind == StrayKind::Tolerance,
            kind == StrayKind::Permeability,
        )
        .hash(&mut h);
        h.finish()
    };
    let cache = STRAY_STOPS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if img_id != 0 {
        if let Ok(g) = cache.lock() {
            if let Some(v) = g.get(&key) {
                return v.clone();
            }
        }
    }
    let (pw, ph, specs) = get_or_build_proxy(img, img_id, doc);
    let stops = compute_stray_stops(&specs, pw, ph, doc, layer_idx, kind);
    if img_id != 0 {
        if let Ok(mut g) = cache.lock() {
            if g.len() > 64 {
                g.clear();
            }
            g.insert(key, stops.clone());
        }
    }
    stops
}

/// Computes real-time 17-stop physical slider track visualizations for `layer_idx`
/// using the active image (downsampled to `<= 32 px` long edge and cached).
pub fn compute_layer_slider_viz(
    img: &DecodedImage,
    img_id: u64,
    doc: &EditDocument,
    layer_idx: usize,
) -> LayerSliderVizData {
    if layer_idx >= doc.layers.len() {
        return LayerSliderVizData::default();
    }
    let layer = &doc.layers[layer_idx];
    let input_hash = hash_restore_inputs(doc);
    let optical_hash = hash_optical_stack(doc, layer_idx);

    let cached_opt = {
        let mut hit = None;
        if img_id != 0 {
            if let Ok(guard) = optical_sim_cache().lock() {
                if let Some(ref st) = *guard {
                    if st.img_id == img_id
                        && st.input_hash == input_hash
                        && st.optical_hash == optical_hash
                        && st.layer_idx == layer_idx
                    {
                        hit = Some(st.clone());
                    }
                }
            }
        }
        match hit {
            Some(st) => st,
            None => {
                let Some(built) = build_optical_cache_state(
                    img,
                    img_id,
                    input_hash,
                    optical_hash,
                    doc,
                    layer_idx,
                ) else {
                    return LayerSliderVizData::default();
                };
                if img_id != 0 {
                    if let Ok(mut guard) = optical_sim_cache().lock() {
                        *guard = Some(built.clone());
                    }
                }
                built
            }
        }
    };

    if let Some(refl_stops) = cached_opt.filter_reflection_stops {
        return LayerSliderVizData {
            reflection: Some(refl_stops),
            ..Default::default()
        };
    }

    let LayerKind::Chromogenic(ch) = &layer.kind else {
        return LayerSliderVizData::default();
    };
    let Some(c_idx) = cached_opt.target_chromo_idx else {
        return LayerSliderVizData {
            absorption: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            stray_tolerance: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            stray_permeability: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            inhibition_tolerance: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            inhibition_self: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            inhibition_adjacent: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            inhibition_cross: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            v_dir_strength: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            v_dir_tolerance: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            texture_activation_y: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            gain: Some(vec![[0, 0, 0]; VIZ_STOPS]),
            reflection: None,
        };
    };

    let visible_chromo_refs: Vec<&ChromogenicLayer> = doc
        .layers
        .iter()
        .filter_map(|l| match &l.kind {
            LayerKind::Chromogenic(c) if l.visible => Some(c),
            _ => None,
        })
        .collect();
    let pw = cached_opt.pw;
    let ph = cached_opt.ph;
    let ref_e = cached_opt.target_ref_e;
    let self_g = ch.gain.clamp(0.0, 4.0);
    let fallback_w_hue = cached_opt.fallback_w_hue;

    // 4. Inhibition tolerance (CIE L* monochrome: active inhibitor-releasing pixels / total absorbed pixels)
    let mut absorbed_ds = Vec::new();
    for s in &cached_opt.target_latent {
        let sum: f32 = s.iter().sum();
        let e_norm = (sum / ref_e.max(1e-6)) * ch.gain.max(0.0);
        if sum > 1e-6 {
            absorbed_ds.push(e_norm / (e_norm + 0.184));
        }
    }
    let inhib_tol_stops: Vec<[u8; 3]> = (0..VIZ_STOPS)
        .map(|k| {
            let tol = k as f32 / (VIZ_STOPS - 1) as f32;
            if absorbed_ds.is_empty() || tol <= 1e-5 {
                return [0, 0, 0];
            }
            let tau = 1.0 - 0.95 * tol;
            let active = absorbed_ds.iter().filter(|&&d| d > tau).count();
            perceptual_gray_srgb(active as f32 / absorbed_ds.len() as f32)
        })
        .collect();

    // 5, 6 & 7. Self / Adjacent / Cross / V-DIR Strength & Tolerance (bucketed over b_rel in [0, 1])
    // Coupled with Texture Activation baseline: emission already suppressed by texture_activation_curve
    // reduces the remaining headroom shown on the inhibition sliders.
    let b_self_actual = compute_dir_inhibitor(&cached_opt.target_latent, ref_e, ch.gain, pw, ph);
    let single_wl_b = compute_single_wl_b_cpu(&cached_opt.target_latent, &ch.sources);
    let tex_maps = compute_texture_activation_maps(pw as usize, ph as usize, &single_wl_b, ch);
    let vdir_unit_w = resolve_chromogenic_vdir_unit_weights(&visible_chromo_refs, c_idx);
    let cur_dir_w = resolve_chromogenic_inhibition_weights(&visible_chromo_refs, c_idx);

    const B_BINS: usize = 64;
    let nc = cached_opt.base_emits_actual_unit.len();
    let mut act_layer_bins = vec![[[0.0_f32; 3]; B_BINS]; nc];
    let mut act_self_bins = [[0.0_f32; 3]; B_BINS];
    let mut act_adj_bins = [[0.0_f32; 3]; B_BINS];
    let mut act_cross_bins = [[0.0_f32; 3]; B_BINS];
    let mut tot_self_e = 0.0_f32;
    let mut tot_adj_e = 0.0_f32;
    let mut tot_cross_e = 0.0_f32;
    let mut has_adj_target = false;
    let mut has_cross_target = false;
    for (j, emit_vec) in cached_opt.base_emits_actual_unit.iter().enumerate() {
        let d = j.abs_diff(c_idx);
        let gain_scale = if d == 0 { self_g } else { 1.0 };
        if d == 1 {
            has_adj_target = true;
        } else if d >= 2 {
            has_cross_target = true;
        }
        let vj = vdir_unit_w.get(j).copied().unwrap_or(0.0);
        for (p, rgb) in emit_vec.iter().enumerate().take(b_self_actual.len()) {
            let r0 = rgb[0] * gain_scale;
            let g0 = rgb[1] * gain_scale;
            let b0 = rgb[2] * gain_scale;
            let e0 = r0 + g0 + b0;
            if d == 0 {
                tot_self_e += e0;
            } else if d == 1 {
                tot_adj_e += e0;
            } else {
                tot_cross_e += e0;
            }
            let tex_rem = if d == 0 {
                if tex_maps.has_self {
                    (1.0 - tex_maps.self_inhib[p]).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            } else if tex_maps.has_inter && vj > 1e-5 {
                (1.0 - tex_maps.inter_inhib[p] * vj).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let r = r0 * tex_rem;
            let g = g0 * tex_rem;
            let b = b0 * tex_rem;
            let bi = ((b_self_actual[p].clamp(0.0, 1.0)) * (B_BINS - 1) as f32).round() as usize;
            act_layer_bins[j][bi][0] += r;
            act_layer_bins[j][bi][1] += g;
            act_layer_bins[j][bi][2] += b;
            let group_bins = if d == 0 {
                &mut act_self_bins
            } else if d == 1 {
                &mut act_adj_bins
            } else {
                &mut act_cross_bins
            };
            group_bins[bi][0] += r;
            group_bins[bi][1] += g;
            group_bins[bi][2] += b;
        }
    }

    // Inhibition tracks are measured on the ACTUAL proxy image (no white-point reference):
    //   colour      = complement of the emission suppressed at full weight,
    //   brightness  = CIE L* of (suppressed emission / total emission of the affected group).
    // Zero actual suppression (or inhibition tolerance = 0) => pure black.
    let tol_inh = ch.inhibition_tolerance;
    let sum3 = |v: [f32; 3]| -> f32 { v[0] + v[1] + v[2] };
    let black_stops = || vec![[0_u8, 0, 0]; VIZ_STOPS];
    let stops_from = |hue: [f32; 3], r_max: f32| -> Vec<[u8; 3]> {
        let lstar_max = linear_y_to_perceptual(r_max.clamp(0.0, 1.0));
        (0..VIZ_STOPS)
            .map(|k| {
                perceptual_colored_srgb(hue, (k as f32 / (VIZ_STOPS - 1) as f32) * lstar_max)
            })
            .collect()
    };

    let make_group_inhib_stops =
        |act_bins: &[[f32; 3]; B_BINS], total_e: f32, has_target: bool| -> Vec<[u8; 3]> {
            if !has_target || tol_inh <= 1e-5 {
                return black_stops();
            }
            let mut supp = [0.0_f32; 3];
            for bi in 0..B_BINS {
                let b_val = bi as f32 / (B_BINS - 1) as f32;
                let s = eval_dir_supp_weight(b_val, 1.0, tol_inh);
                for c in 0..3 {
                    supp[c] += act_bins[bi][c] * s;
                }
            }
            let supp_e = sum3(supp);
            if total_e <= 1e-9 || supp_e <= 1e-9 {
                return black_stops();
            }
            let hue = rec2020_to_pure_lin_srgb(supp)
                .map(complement_pure_srgb)
                .unwrap_or_else(|| complement_pure_srgb(fallback_w_hue));
            stops_from(hue, supp_e / total_e)
        };

    let inhib_self_stops = make_group_inhib_stops(&act_self_bins, tot_self_e, true);
    let inhib_adj_stops = make_group_inhib_stops(&act_adj_bins, tot_adj_e, has_adj_target);
    let inhib_cross_stops = make_group_inhib_stops(&act_cross_bins, tot_cross_e, has_cross_target);

    let resolve_weights = |strength: f32, tol: f32| -> Vec<f32> {
        let mut cloned = (*ch).clone();
        cloned.v_dir_enabled = true;
        cloned.v_dir_strength = strength;
        cloned.v_dir_tolerance = tol;
        let mut temp_refs: Vec<&ChromogenicLayer> = visible_chromo_refs.clone();
        temp_refs[c_idx] = &cloned;
        resolve_chromogenic_inhibition_weights(&temp_refs, c_idx)
    };

    let eval_actual_vdir = |strength: f32, tol: f32| -> [f32; 3] {
        let weights = resolve_weights(strength, tol);
        let mut supp_rgb = [0.0_f32; 3];
        for (j, layer_bins) in act_layer_bins.iter().enumerate() {
            if j == c_idx {
                continue;
            }
            let w_j = weights.get(j).copied().unwrap_or(0.0);
            if w_j <= 1e-5 {
                continue;
            }
            for bi in 0..B_BINS {
                let b_val = bi as f32 / (B_BINS - 1) as f32;
                let s = eval_dir_supp_weight(b_val, w_j, tol_inh);
                for c in 0..3 {
                    supp_rgb[c] += layer_bins[bi][c] * s;
                }
            }
        }
        supp_rgb
    };

    let adj_cross_total = tot_adj_e + tot_cross_e;

    // V-DIR strength: right end = full strength at the layer's own (sibling) tolerance
    let supp_full = eval_actual_vdir(1.0, ch.v_dir_tolerance);
    let supp_full_e = sum3(supp_full);
    let v_dir_str_stops: Vec<[u8; 3]> =
        if visible_chromo_refs.len() < 2 || adj_cross_total <= 1e-9 || supp_full_e <= 1e-9 {
            black_stops()
        } else {
            let hue = rec2020_to_pure_lin_srgb(supp_full)
                .map(complement_pure_srgb)
                .unwrap_or_else(|| complement_pure_srgb(fallback_w_hue));
            stops_from(hue, supp_full_e / adj_cross_total)
        };

    // V-DIR tolerance: gray ramp = suppressed emission at tol_k / suppressed emission at tol = 1
    let eff_s_for_tol = if ch.v_dir_strength > 1e-4 {
        ch.v_dir_strength
    } else {
        1.0
    };
    let supp_tol_max_e = sum3(eval_actual_vdir(eff_s_for_tol, 1.0));
    let v_dir_tol_stops: Vec<[u8; 3]> = if visible_chromo_refs.len() < 2 || supp_tol_max_e <= 1e-9 {
        black_stops()
    } else {
        (0..VIZ_STOPS)
            .map(|k| {
                let tol = k as f32 / (VIZ_STOPS - 1) as f32;
                let e = sum3(eval_actual_vdir(eff_s_for_tol, tol));
                perceptual_gray_srgb((e / supp_tol_max_e).clamp(0.0, 1.0))
            })
            .collect()
    };

    // 8. Gain (CIE L* colored by self output emission hue; brightness = self unit emit / other layers emit)
    let mut other_emit_sum = 0.0_f32;
    for (j, emits) in cached_opt.base_emits_actual_unit.iter().enumerate() {
        if j == c_idx {
            continue;
        }
        for rgb in emits {
            other_emit_sum += rgb[0] + rgb[1] + rgb[2];
        }
    }
    let mut self_emit_sum_rec = [0.0_f32; 3];
    for rgb in &cached_opt.base_emits_actual_unit[c_idx] {
        self_emit_sum_rec[0] += rgb[0];
        self_emit_sum_rec[1] += rgb[1];
        self_emit_sum_rec[2] += rgb[2];
    }
    let self_unit_emit_sum = self_emit_sum_rec[0] + self_emit_sum_rec[1] + self_emit_sum_rec[2];
    let gain_right_val = if other_emit_sum > 1e-6 {
        (self_unit_emit_sum * 4.0 / other_emit_sum).clamp(0.0, 1.0)
    } else if self_unit_emit_sum > 1e-6 {
        1.0
    } else {
        0.0
    };
    let gain_lstar_max = linear_y_to_perceptual(gain_right_val);
    let self_emit_hue = rec2020_to_pure_lin_srgb(self_emit_sum_rec).unwrap_or_else(|| {
        let hue_norm = evaluate_curve(
            &ch.effective_curve_b(),
            0.0,
            ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
        )
        .clamp(0.0, 1.0);
        let lut = bake_layer_hue_rec2020_lut(ch.output_softness.clamp(0.0, 1.0));
        let pos = (hue_norm * (HUE_SPEC_LUT_SIZE - 1) as f32).round() as usize;
        let c = lut[pos.min(HUE_SPEC_LUT_SIZE - 1)];
        rec2020_to_pure_lin_srgb([c[0], c[1], c[2]]).unwrap_or(fallback_w_hue)
    });
    let gain_stops: Vec<[u8; 3]> = (0..VIZ_STOPS)
        .map(|k| {
            perceptual_colored_srgb(
                self_emit_hue,
                (k as f32 / (VIZ_STOPS - 1) as f32) * gain_lstar_max,
            )
        })
        .collect();

    // 9. Texture Activation Y-axis highlight color bar (`y in [0, 2]`, index 0 = y=0, 8 = y=1, 16 = y=2).
    // Coupled with existing DIR sliders: reflects the net additional highlight color produced on top of
    // existing `inhibition_self` (lower half y < 1) and existing V-DIR/manual inter-inhibition (upper half y > 1).
    let tex_self_headroom = (1.0 - ch.inhibition_self.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let mut self_tex_supp_full = [0.0_f32; 3];
    if let Some(self_emits) = cached_opt.base_emits_actual_unit.get(c_idx) {
        for (p, rgb) in self_emits.iter().enumerate().take(single_wl_b.len()) {
            let pres = single_wl_presence(single_wl_b[p]);
            if pres <= 1e-6 {
                continue;
            }
            let base_s = eval_dir_supp_weight(b_self_actual[p], ch.inhibition_self, tol_inh);
            let add_s = tex_self_headroom * pres;
            let net_gain = (1.0 - base_s) * add_s;
            self_tex_supp_full[0] += rgb[0] * self_g * net_gain;
            self_tex_supp_full[1] += rgb[1] * self_g * net_gain;
            self_tex_supp_full[2] += rgb[2] * self_g * net_gain;
        }
    }

    let mut inter_tex_supp_full = [0.0_f32; 3];
    for (j, emit_vec) in cached_opt.base_emits_actual_unit.iter().enumerate() {
        if j == c_idx {
            continue;
        }
        let vj = vdir_unit_w.get(j).copied().unwrap_or(0.0);
        if vj <= 1e-5 {
            continue;
        }
        let base_wj = cur_dir_w.get(j).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let tex_wj = ((1.0 - base_wj) * vj).clamp(0.0, 1.0);
        if tex_wj <= 1e-5 {
            continue;
        }
        for (p, rgb) in emit_vec.iter().enumerate().take(single_wl_b.len()) {
            let pres = single_wl_presence(single_wl_b[p]);
            if pres <= 1e-6 {
                continue;
            }
            let base_s = eval_dir_supp_weight(b_self_actual[p], base_wj, tol_inh);
            let add_s = tex_wj * pres;
            let net_gain = (1.0 - base_s) * add_s;
            inter_tex_supp_full[0] += rgb[0] * net_gain;
            inter_tex_supp_full[1] += rgb[1] * net_gain;
            inter_tex_supp_full[2] += rgb[2] * net_gain;
        }
    }

    let self_tex_e = sum3(self_tex_supp_full);
    let self_tex_hue = rec2020_to_pure_lin_srgb(self_tex_supp_full)
        .map(complement_pure_srgb)
        .unwrap_or_else(|| complement_pure_srgb(self_emit_hue));
    let self_tex_lstar_max = if tot_self_e > 1e-9 && self_tex_e > 1e-9 {
        linear_y_to_perceptual((self_tex_e / tot_self_e).clamp(0.0, 1.0))
    } else {
        0.0
    };

    let inter_tex_e = sum3(inter_tex_supp_full);
    let inter_tex_hue = rec2020_to_pure_lin_srgb(inter_tex_supp_full)
        .map(complement_pure_srgb)
        .unwrap_or(self_emit_hue);
    let inter_tex_lstar_max = if adj_cross_total > 1e-9 && inter_tex_e > 1e-9 {
        linear_y_to_perceptual((inter_tex_e / adj_cross_total).clamp(0.0, 1.0))
    } else {
        0.0
    };

    let mid_stop = (VIZ_STOPS - 1) as f32 * 0.5;
    let tex_act_y_stops: Vec<[u8; 3]> = (0..VIZ_STOPS)
        .map(|k| {
            let y_val = (k as f32 / mid_stop).clamp(0.0, 2.0);
            if y_val < 1.0 - 1e-4 {
                let frac = (1.0 - y_val).clamp(0.0, 1.0);
                perceptual_colored_srgb(self_tex_hue, frac * self_tex_lstar_max)
            } else if y_val > 1.0 + 1e-4 {
                let frac = (y_val - 1.0).clamp(0.0, 1.0);
                perceptual_colored_srgb(inter_tex_hue, frac * inter_tex_lstar_max)
            } else {
                [0, 0, 0]
            }
        })
        .collect();

    LayerSliderVizData {
        absorption: Some(cached_opt.absorption_stops),
        stray_tolerance: Some(stray_stops_cached(img, img_id, doc, layer_idx, StrayKind::Tolerance)),
        stray_permeability: Some(stray_stops_cached(
            img,
            img_id,
            doc,
            layer_idx,
            StrayKind::Permeability,
        )),
        inhibition_tolerance: Some(inhib_tol_stops),
        inhibition_self: Some(inhib_self_stops),
        inhibition_adjacent: Some(inhib_adj_stops),
        inhibition_cross: Some(inhib_cross_stops),
        v_dir_strength: Some(v_dir_str_stops),
        v_dir_tolerance: Some(v_dir_tol_stops),
        texture_activation_y: Some(tex_act_y_stops),
        gain: Some(gain_stops),
        reflection: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::WavelengthSource;

    fn test_img() -> DecodedImage {
        let (w, h) = (48_u32, 32_u32);
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let u = x as f32 / (w - 1) as f32;
                let v = y as f32 / (h - 1) as f32;
                px.push([0.05 + 2.0 * u, 0.05 + 1.5 * v, 0.1 + 1.2 * (1.0 - u)]);
            }
        }
        DecodedImage {
            width: w,
            height: h,
            linear_rec2020: px,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        }
    }

    fn overlap_doc() -> EditDocument {
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = InputMeteringMode::Manual;
        for (i, nm) in [520.0_f32, 545.0, 570.0].iter().enumerate() {
            if let LayerKind::Chromogenic(ref mut ch) = doc.layers[i].kind {
                ch.sources = vec![WavelengthSource {
                    wavelength_nm: *nm,
                    tolerance_nm: 130.0,
                    softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                }];
                ch.stray_light_tolerance = 0.5;
                ch.stray_light_permeability = 0.7;
                ch.inhibition_tolerance = 0.5;
                ch.inhibition_self = 0.3;
                ch.inhibition_adjacent = 0.3;
                ch.inhibition_cross = 0.3;
                ch.v_dir_enabled = false;
                ch.v_dir_strength = 0.5;
                ch.v_dir_tolerance = 0.5;
                ch.absorption = 0.6;
                ch.gain = 1.0;
            }
        }
        doc
    }

    fn set_field(doc: &mut EditDocument, idx: usize, field: &str, v: f32) {
        if let LayerKind::Chromogenic(ref mut ch) = doc.layers[idx].kind {
            match field {
                "absorption" => ch.absorption = v,
                "stray_tol" => ch.stray_light_tolerance = v,
                "stray_perm" => ch.stray_light_permeability = v,
                "inh_self" => ch.inhibition_self = v,
                "inh_adj" => ch.inhibition_adjacent = v,
                "inh_cross" => ch.inhibition_cross = v,
                "vdir_str" => {
                    ch.v_dir_enabled = true;
                    ch.v_dir_strength = v
                }
                "vdir_tol" => {
                    ch.v_dir_enabled = true;
                    ch.v_dir_tolerance = v
                }
                "gain" => ch.gain = v,
                _ => unreachable!(),
            }
        }
    }

    fn track<'a>(viz: &'a LayerSliderVizData, field: &str) -> &'a Vec<[u8; 3]> {
        match field {
            "absorption" => viz.absorption.as_ref(),
            "stray_tol" => viz.stray_tolerance.as_ref(),
            "stray_perm" => viz.stray_permeability.as_ref(),
            "inh_self" => viz.inhibition_self.as_ref(),
            "inh_adj" => viz.inhibition_adjacent.as_ref(),
            "inh_cross" => viz.inhibition_cross.as_ref(),
            "vdir_str" => viz.v_dir_strength.as_ref(),
            "vdir_tol" => viz.v_dir_tolerance.as_ref(),
            "gain" => viz.gain.as_ref(),
            _ => unreachable!(),
        }
        .unwrap()
    }

    const FIELDS: [&str; 9] = [
        "absorption", "stray_tol", "stray_perm", "inh_self", "inh_adj", "inh_cross", "vdir_str",
        "vdir_tol", "gain",
    ];

    #[test]
    fn slider_track_is_self_invariant_under_overlap() {
        let img = test_img();
        for target in [0_usize, 1, 2] {
            for field in FIELDS {
                for img_id in [0_u64, 901] {
                    let mut reference: Option<Vec<[u8; 3]>> = None;
                    for v in [0.2_f32, 0.55, 0.9] {
                        let mut doc = overlap_doc();
                        set_field(&mut doc, target, field, v);
                        let viz = compute_layer_slider_viz(&img, img_id, &doc, target);
                        let t = track(&viz, field).clone();
                        match &reference {
                            None => reference = Some(t),
                            Some(r) => assert_eq!(
                                r, &t,
                                "track of `{field}` (layer {target}, img_id {img_id}) changed while its own value moved to {v}"
                            ),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn slider_tracks_never_black_with_overlapping_sources() {
        let img = test_img();
        let doc = overlap_doc();
        // layer 0 has adjacent (1) and cross (2) layers; layer 1 has two adjacent layers
        for (target, fields) in [
            (0_usize, vec!["stray_tol", "stray_perm", "inh_self", "inh_adj", "inh_cross", "vdir_str", "vdir_tol"]),
            (1_usize, vec!["stray_tol", "stray_perm", "inh_self", "inh_adj", "vdir_str", "vdir_tol"]),
        ] {
            let mut d = doc.clone();
            if target == 0 {
                set_field(&mut d, 0, "vdir_str", 0.5);
            }
            let viz = compute_layer_slider_viz(&img, 902 + target as u64, &doc, target);
            for f in fields {
                let t = track(&viz, f);
                assert_eq!(t[0], [0, 0, 0], "{f} must start black");
                let m = t[16][0].max(t[16][1]).max(t[16][2]);
                assert!(m > 20, "track `{f}` of layer {target} is black at the right end: {:?}", t);
            }
        }
    }

    #[test]
    fn zero_effect_stays_black() {
        let img = test_img();
        let mut doc = overlap_doc();
        set_field(&mut doc, 0, "stray_tol", 0.0);
        let viz = compute_layer_slider_viz(&img, 910, &doc, 0);
        assert!(viz.stray_permeability.unwrap().iter().all(|c| *c == [0, 0, 0]));
        let mut doc = overlap_doc();
        if let LayerKind::Chromogenic(ref mut ch) = doc.layers[0].kind {
            ch.inhibition_tolerance = 0.0;
        }
        let viz = compute_layer_slider_viz(&img, 911, &doc, 0);
        assert!(viz.inhibition_adjacent.unwrap().iter().all(|c| *c == [0, 0, 0]));
    }
}

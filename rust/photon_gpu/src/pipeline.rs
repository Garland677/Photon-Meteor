use std::collections::HashMap;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytemuck::{Pod, Zeroable};
use photon_core::curve::{bake_circular_hue_curve_lut, bake_curve_lut, ExtrapolationMode};
use photon_core::decode::DecodedImage;
use photon_core::activation::{
    compute_freq_spectrum_map, compute_texture_activation_from_freq,
    compute_texture_activation_maps, evaluate_single_wavelength_probe, FreqSpectrumMap,
    TextureActivationMaps,
};
use photon_core::schema::{
    resolve_chromogenic_vdir_unit_weights, AutoExposureMode, EditDocument, InputMeteringMode,
    LayerKind, OutputColorSpace,
};
use photon_core::spectral::{
    bake_layer_hue_rec2020_lut, band_visual_visibility, compute_wb_rec2020_matrix,
    evaluate_sources_base_response, evaluate_sources_response, evaluate_stray_light_weights, hybrid_spectral_basis,
    spectral_basis, HUE_SPEC_LUT_SIZE, NUM_BANDS,
};
use rayon::prelude::*;
use thiserror::Error;
use wgpu::util::DeviceExt;


const CURVE_LUT_SAMPLES: usize = 256;
const CURVE_X_MIN: f32 = -8.0;
const CURVE_X_MAX: f32 = 8.0;

const SINGLE_PASS_MAX_PIXELS: usize = 1_920_000;
const DEFAULT_TILE_SIZE: u32 = 512;
const DEFAULT_TILE_HALO: u32 = 32;

#[derive(Debug, Error)]
pub enum GpuError {
    #[error("no compatible GPU adapter found")]
    NoAdapter,
    #[error("failed to create wgpu device: {0}")]
    DeviceInit(String),
    #[error("GPU buffer readback failed")]
    ReadbackFailed,
    #[error("GPU device error: {0}")]
    DeviceError(String),
}

#[derive(Debug, Clone)]
pub struct RenderOutput {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    pub rgba16: Option<Vec<u16>>,
    pub hdr_linear_rec2020: Option<Vec<[f32; 4]>>,
    pub gain_map_grid: Option<photon_core::export::GainMapGrid>,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct InputUniforms {
    dims_exp_hi: [f32; 4],
    sh_curve: [f32; 4],
    blur: [f32; 4],
    wb_row0: [f32; 4],
    wb_row1: [f32; 4],
    wb_row2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SpectralUniforms {
    dims_lut: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LayerOpUniforms {
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DirUniforms {
    dims_params: [f32; 4],
    curve_info: [f32; 4],
    extra: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SensorUniforms {
    dims: [f32; 4],
    exposure_dr: [f32; 4],
    crop_rect: [f32; 4],
    geom_cs: [f32; 4],
    dist_info: [f32; 4],
    roi_xform: [f32; 4],
    full_dims: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct ViewportRoiSpec {
    pub roi_left: f32,
    pub roi_top: f32,
    pub roi_w: f32,
    pub roi_h: f32,
    pub viewport_short_px: u32,
    pub is_zoomed: bool,
    pub quality_level: u8,
    pub max_work_px: u32,
}

#[derive(Clone, Copy)]
struct SensorOverride {
    out_w: u32,
    out_h: u32,
    crop_rect: [f32; 4],
    roi_xform: [f32; 4],
    full_dims: [f32; 4],
}

/// Pre-baked per-document LUT GPU buffers shared across every tile of a tiled export pass
/// so curve baking and GPU storage buffer creation run once per export instead of per tile.
/// Returns true when the document qualifies for the register-fused single-pass
/// `rgb_to_spectrum_and_absorb_stack` fast path (eliminates 64 B/px `beam_spec` & `aux_spec`
/// VRAM traffic and ~70% peak VRAM while staying numerically equivalent).
pub fn can_use_fused_chromo_absorb(doc: &EditDocument, bypass_imaging: bool) -> bool {
    if bypass_imaging {
        return false;
    }
    let mut visible_chromo = 0usize;
    for layer in &doc.layers {
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Chromogenic(ch) => {
                if ch.stray_light_tolerance.clamp(0.0, 1.0) > 1e-5
                    && ch.stray_light_permeability.clamp(0.0, 1.0) > 1e-5
                {
                    return false;
                }
                if ch.has_active_texture_activation() {
                    return false;
                }
                visible_chromo += 1;
            }
            LayerKind::Filter(_) => return false,
        }
    }
    (1..=8).contains(&visible_chromo)
}

fn build_gaussian_weights_lut(sigma: f32, radius: usize) -> Vec<f32> {
    let inv_2sig = 1.0 / (2.0 * sigma * sigma).max(1e-4);
    let len = (radius + 1).max(4);
    let mut w = vec![0.0_f32; len];
    let taper_start = (radius as f32) * 0.85;
    let taper_span = ((radius as f32) - taper_start).max(1e-4);
    for d in 0..=radius {
        let df = d as f32;
        let g = (-(df * df) * inv_2sig).exp();
        let win = if radius >= 4 && df > taper_start {
            let t = ((df - taper_start) / taper_span).clamp(0.0, 1.0);
            0.5 * (1.0 + (std::f32::consts::PI * t).cos())
        } else {
            1.0
        };
        w[d] = g * win;
    }
    w
}

struct PrebakedSpectralParams {
    luma_curve_buf: wgpu::Buffer,
    luma_curve_is_identity: bool,
    layer_resps: Vec<Option<wgpu::Buffer>>,
    filter_trans_bufs: Vec<Option<wgpu::Buffer>>,
    chromo_ref_energies: Vec<f32>,
    curve_a_bufs: Vec<wgpu::Buffer>,
    curve_b_bufs: Vec<wgpu::Buffer>,
    fused_layer_resps_buf: Option<wgpu::Buffer>,
}

/// Maximum pyramid depth for scale-invariant 5-octave variance-tracked Gaussian scattering (0.25% .. 4.0%).
/// Levels 5..7 consume <0.15% of full-res VRAM while enabling exact linear scale invariance up to 50MP+.
const SCATTER_MAX_PYR_LEVELS: usize = 8;

/// Reusable dynamic-offset Moffat scattering pyramid buffers sized for preview or export tiles.
/// Slimmed layout reuses caller's `aux_spec_buf` as the full-res tail target, shares one level-0
/// scratch buffer across separable blur & upsampling, and ping-pongs 2 raw pyramid buffers.
struct ScatterScratchPool {
    sharp_buf: wgpu::Buffer,
    pyr_down: Vec<wgpu::Buffer>,
    pyr_raw_ping: wgpu::Buffer,
    pyr_raw_pong: wgpu::Buffer,
    shared_scratch: wgpu::Buffer,
}

impl ScatterScratchPool {
    fn required_level_bytes(w: u32, h: u32) -> (usize, [usize; SCATTER_MAX_PYR_LEVELS]) {
        let full_bytes = ((w.max(1) as usize) * (h.max(1) as usize) * 16 * 4).max(64);
        let mut lvls = [64_usize; SCATTER_MAX_PYR_LEVELS];
        let mut cw = w.max(1);
        let mut ch = h.max(1);
        for slot in &mut lvls {
            let nw = cw.div_ceil(2).max(1);
            let nh = ch.div_ceil(2).max(1);
            *slot = ((nw as usize) * (nh as usize) * 16 * 4).max(64);
            cw = nw;
            ch = nh;
        }
        (full_bytes, lvls)
    }

    fn can_fit(&self, w: u32, h: u32) -> bool {
        let (full_bytes, lvls) = Self::required_level_bytes(w, h);
        if (self.sharp_buf.size() as usize) < full_bytes
            || self.pyr_down.len() < SCATTER_MAX_PYR_LEVELS
            || (self.pyr_raw_ping.size() as usize) < lvls[0]
            || (self.pyr_raw_pong.size() as usize) < lvls[1]
            || (self.shared_scratch.size() as usize) < lvls[0]
        {
            return false;
        }
        for i in 0..SCATTER_MAX_PYR_LEVELS {
            if (self.pyr_down[i].size() as usize) < lvls[i] {
                return false;
            }
        }
        true
    }

    fn new(device: &wgpu::Device, max_w: u32, max_h: u32) -> Self {
        let (full_bytes, raw_lvls) = Self::required_level_bytes(max_w, max_h);
        let sharp_buf = make_rw_buffer(device, "ws_scatter_sharp", full_bytes);
        let mut pyr_down = Vec::with_capacity(SCATTER_MAX_PYR_LEVELS);
        let mut lvl_caps = [64_usize; SCATTER_MAX_PYR_LEVELS];
        let mut cw = max_w.max(1);
        let mut ch = max_h.max(1);
        for (i, &raw_bytes) in raw_lvls.iter().enumerate() {
            let nw = cw.div_ceil(2).max(1);
            let nh = ch.div_ceil(2).max(1);
            // Add +4px margin per side (clamped to full_bytes) so odd-dimension / aspect-ratio
            // variations during gradual zoom-out still fit inside the pooled pyramid buffers.
            let lvl_bytes = (((nw as usize) + 4) * ((nh as usize) + 4) * 16 * 4)
                .max(raw_bytes)
                .min(full_bytes);
            lvl_caps[i] = lvl_bytes;
            pyr_down.push(make_rw_buffer(device, "ws_scatter_down", lvl_bytes));
            cw = nw;
            ch = nh;
        }
        let pyr_raw_ping = make_rw_buffer(device, "ws_scatter_raw_ping", lvl_caps[0]);
        let pyr_raw_pong = make_rw_buffer(device, "ws_scatter_raw_pong", lvl_caps[1]);
        let shared_scratch = make_rw_buffer(device, "ws_scatter_scratch", lvl_caps[0]);
        Self {
            sharp_buf,
            pyr_down,
            pyr_raw_ping,
            pyr_raw_pong,
            shared_scratch,
        }
    }
}

/// Precomputed global low-res 5-octave Gaussian pyramid scattering spectral buffers for a single Filter layer.
/// Enables seamless coarse-tail reconstruction in tiled exports (zero tile seams) and zoomed ROI previews
/// (off-screen highlights still bleed accurately into the zoomed viewport).
struct GlobalScatterLayerOctaves {
    octaves: Vec<(u32, u32, wgpu::Buffer)>,
}

struct CachedGlobalScatterField {
    key: u64,
    /// Indexed by `doc.layers` index; `Some` for visible Filter layers with `scattering > 1e-4`.
    per_layer: Vec<Option<GlobalScatterLayerOctaves>>,
}

#[derive(Clone, Copy)]
struct ScatterRegionContext<'a> {
    global_field: &'a CachedGlobalScatterField,
    /// Normalized full-image rect `[u0, v0, u_span, v_span]` of the current tile/ROI buffer.
    region_rect: [f32; 4],
    /// Reliable halo margin in current tile/ROI working pixels around the visible core.
    available_halo_px: f32,
}

/// Whole-image relative dynamic-range statistics (post input-meter & exposure_ev, in log2(Y) EV).
/// Shared across full preview, zoomed ROI, and tiled export so relative scattering thresholds and
/// DIR stretch remain 100% scale- and crop-invariant across SDR JPG, 12-bit RAW, and 20-EV HDR RAW.
#[derive(Clone, Copy, Debug)]
pub struct SceneDynamicRangeStats {
    pub log_p05: f32,
    pub log_geo_mean: f32,
    pub log_p995: f32,
    /// Pre-exposure_ev 0.5th percentile log2 luminance (for Restore 32-stop DR stretch).
    pub log_p005_base: f32,
    /// Pre-exposure_ev 99.9th percentile log2 luminance (for Restore 32-stop DR stretch).
    pub log_p999_base: f32,
}

impl Default for SceneDynamicRangeStats {
    fn default() -> Self {
        Self {
            log_p05: -6.44,
            log_geo_mean: -2.44,
            log_p995: 0.0,
            log_p005_base: -8.44,
            log_p999_base: 3.56,
        }
    }
}

/// Computes a dynamic f16 centering scale for the 32-band `pack2x16float` spectral buffer
/// so both standard photos and extreme 32-bit `.pmdng` HDR highlights stay safely below
/// the f16 ceiling (`65000.0`) without clipping.
#[inline]
fn compute_f16_spec_norm_scale(input_meter_gain: f32, exposure_ev: f32, log_p99: f32) -> f32 {
    let base = (1.0_f32 / (input_meter_gain * exposure_ev.exp2()).max(1e-6)).clamp(1.0 / 256.0, 256.0);
    let est_peak = log_p99.clamp(-16.0, 20.0).exp2();
    if est_peak * base > 4096.0_f32 {
        (4096.0_f32 / est_peak).clamp(1.0 / 4096.0, base)
    } else {
        base
    }
}

pub fn compute_scene_dr_stats(
    img: &DecodedImage,
    doc: &EditDocument,
    input_meter_gain: f32,
) -> SceneDynamicRangeStats {
    let n = img.linear_rec2020.len();
    if n == 0 {
        return SceneDynamicRangeStats::default();
    }
    let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
    let exp_gain = (input_meter_gain * doc.input.exposure_ev.exp2()).max(1e-6);
    let stride = (n / 16384).max(1);
    let mut logs: Vec<f32> = Vec::with_capacity((n / stride) + 1);
    let mut sum_log: f64 = 0.0;
    let mut idx = 0_usize;
    while idx < n {
        let p = img.linear_rec2020[idx];
        let r = (wb_m[0][0] * p[0] + wb_m[0][1] * p[1] + wb_m[0][2] * p[2]).max(0.0) * exp_gain;
        let g = (wb_m[1][0] * p[0] + wb_m[1][1] * p[1] + wb_m[1][2] * p[2]).max(0.0) * exp_gain;
        let b = (wb_m[2][0] * p[0] + wb_m[2][1] * p[1] + wb_m[2][2] * p[2]).max(0.0) * exp_gain;
        let y = (0.26270021 * r + 0.67799807 * g + 0.05930172 * b).max(0.0);
        let ly = y.max(1e-6).log2().clamp(-20.0, 20.0);
        logs.push(ly);
        sum_log += ly as f64;
        idx += stride;
    }
    if logs.is_empty() {
        return SceneDynamicRangeStats::default();
    }
    logs.sort_unstable_by(|a, b| a.total_cmp(b));
    let m = logs.len();
    let log_p005 = logs[((m - 1) as f32 * 0.005).round() as usize];
    let log_p05 = logs[((m - 1) as f32 * 0.05).round() as usize];
    let log_p995_raw = logs[((m - 1) as f32 * 0.995).round() as usize];
    let log_p999 = logs[((m - 1) as f32 * 0.999).round() as usize];
    let log_geo_mean = (sum_log / m as f64) as f32;
    let log_p995 = log_p995_raw.max(log_p05 + 1.0);
    let exp_ev = if doc.input.exposure_ev.is_finite() { doc.input.exposure_ev } else { 0.0 };
    SceneDynamicRangeStats {
        log_p05,
        log_geo_mean,
        log_p995,
        log_p005_base: log_p005 - exp_ev,
        log_p999_base: log_p999 - exp_ev,
    }
}

struct PreviewWorkspaceCache {
    cached_src_id: u64,
    cached_src_w: u32,
    cached_src_h: u32,
    cached_src_px_cap: usize,
    cached_src_buf: Option<wgpu::Buffer>,

    work_w: u32,
    work_h: u32,
    work_px_cap: usize,
    work_realloc_count: u64,
    work_rgb_buf: Option<wgpu::Buffer>,
    guide_a_buf: Option<wgpu::Buffer>,
    guide_b_buf: Option<wgpu::Buffer>,
    beam_buf: Option<wgpu::Buffer>,
    aux_spec_buf: Option<wgpu::Buffer>,
    emitted_buf: Option<wgpu::Buffer>,
    zero_scalar_buf: Option<wgpu::Buffer>,

    chromo_latent_bufs: Vec<wgpu::Buffer>,
    raw_d_bufs: Vec<wgpu::Buffer>,
    diffused_b_bufs: Vec<wgpu::Buffer>,

    reflect_cap: usize,
    pending_up_bufs: Vec<wgpu::Buffer>,
    pending_down_bufs: Vec<wgpu::Buffer>,

    scatter_pool: Option<ScatterScratchPool>,

    out_w: u32,
    out_h: u32,
    out_px_cap: usize,
    out_rgba8_buf: Option<wgpu::Buffer>,
    rb_rgba8_buf: Option<wgpu::Buffer>,

    dummy_hdr_buf: wgpu::Buffer,
    dummy_rgba16_buf: wgpu::Buffer,
    dummy_spec_param: wgpu::Buffer,
    dummy_curve_buf: wgpu::Buffer,
    default_dist_buf: wgpu::Buffer,
    luma_hist_buf: wgpu::Buffer,
    luma_partial_buf: wgpu::Buffer,
    luma_rb_buf: wgpu::Buffer,

    hue_lut_cache: HashMap<u16, (u64, wgpu::Buffer)>,
    hue_lut_clock: u64,

    last_roi_key: u64,
    last_roi_img: Option<DecodedImage>,

    last_scaled_key: u64,
    last_scaled_img: Option<DecodedImage>,

    cached_orig_meter_id: u64,
    cached_orig_meter_w: u32,
    cached_orig_meter_h: u32,
    cached_orig_meter_y: f32,

    last_act_maps: Vec<std::sync::Arc<CachedActivationMaps>>,
    last_global_scatter: Option<std::sync::Arc<CachedGlobalScatterField>>,
}

struct CachedActivationLayerState {
    /// L1 key: input + upstream optical layers + this layer's wavelength sources.
    b_key: u64,
    single_wl_b: Vec<f32>,
    /// L2 key: `b_key` (6-band edge-aware frequency spectrum depends only on `single_wl_b`).
    freq_key: u64,
    freq_map: FreqSpectrumMap,
    /// L3 key: `freq_key` + `texture_activation_enabled` + `texture_activation_curve`.
    self_key: u64,
    tex_maps: TextureActivationMaps,
}

struct CachedActivationMaps {
    key: u64,
    tex_curve_sig: u64,
    act_w: u32,
    act_h: u32,
    /// Per-layer 3-level incremental CPU cache (L1 single_wl_b, L2 freq_map, L3 tex_maps).
    layers: Vec<CachedActivationLayerState>,
    /// Per visible chromogenic layer, optional GPU-resident texture self-inhibitor map (`y < 1`).
    tex_self_gpu_bufs: Vec<Option<wgpu::Buffer>>,
    /// Per visible chromogenic layer, optional GPU-resident texture inter-inhibitor map (`y > 1`).
    tex_inter_gpu_bufs: Vec<Option<wgpu::Buffer>>,
}

/// Computes a stable FNV-1a cache key for global quarter-resolution activation maps.
/// Intentionally excludes ROI rect, zoom level, viewport size, Print params, Curve A/B, and DIR inhibition
/// so zooming/panning/grading print parameters hits the cache with zero recomputation.
fn compute_activation_cache_key(
    ref_id: u64,
    ref_w: u32,
    ref_h: u32,
    doc: &EditDocument,
    input_meter_gain: f32,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325_u64;
    #[inline]
    fn mix(h: &mut u64, v: u64) {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    }
    #[inline]
    fn mix_f32(h: &mut u64, v: f32) {
        mix(h, v.to_bits() as u64);
    }

    mix(&mut h, ref_id);
    mix(&mut h, ref_w as u64);
    mix(&mut h, ref_h as u64);
    mix_f32(&mut h, input_meter_gain);
    mix_f32(&mut h, doc.input.exposure_ev);
    mix_f32(&mut h, doc.input.temperature);
    mix_f32(&mut h, doc.input.tint);
    mix_f32(&mut h, doc.input.highlights);
    mix_f32(&mut h, doc.input.shadows);
    mix(&mut h, doc.input.luma_curve.points.len() as u64);
    for pt in &doc.input.luma_curve.points {
        mix_f32(&mut h, pt.x);
        mix_f32(&mut h, pt.y);
    }

    for layer in &doc.layers {
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Filter(fl) => {
                mix(&mut h, 1);
                mix_f32(&mut h, fl.scattering);
                mix_f32(&mut h, fl.scattering_threshold);
                mix_f32(&mut h, fl.reflection);
                mix(&mut h, fl.filter_curve.points.len() as u64);
                for pt in &fl.filter_curve.points {
                    mix_f32(&mut h, pt.x);
                    mix_f32(&mut h, pt.y);
                }
            }
            LayerKind::Chromogenic(ch) => {
                mix(&mut h, 2);
                mix(&mut h, ch.sources.len() as u64);
                for s in &ch.sources {
                    mix_f32(&mut h, s.wavelength_nm);
                    mix_f32(&mut h, s.effective_left_half_nm());
                    mix_f32(&mut h, s.effective_right_half_nm());
                    mix_f32(&mut h, s.softness);
                    if let Some(sc) = &s.sensitivity_curve {
                        mix(&mut h, sc.points.len() as u64);
                        for pt in &sc.points {
                            mix_f32(&mut h, pt.x);
                            mix_f32(&mut h, pt.y);
                        }
                    } else {
                        mix(&mut h, 0);
                    }
                }
                mix_f32(&mut h, ch.absorption);
                mix_f32(&mut h, ch.stray_light_tolerance);
                mix_f32(&mut h, ch.stray_light_permeability);
                mix(&mut h, if ch.texture_activation_enabled { 1 } else { 0 });
                mix(&mut h, ch.texture_activation_curve.points.len() as u64);
                for pt in &ch.texture_activation_curve.points {
                    mix_f32(&mut h, pt.x);
                    mix_f32(&mut h, pt.y);
                }
            }
        }
    }
    h
}

/// Signature of image identity + texture activation curve topology only.
/// Used during interactive dragging (`quality_level == 0`) so dragging upstream tone sliders
/// reuses the cached full-image activation map without GPU->CPU readback stalls, while
/// dragging `texture_activation_curve` itself still updates live via the L2 cache.
fn compute_tex_curve_sig(ref_id: u64, doc: &EditDocument) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325_u64;
    #[inline]
    fn mix(h: &mut u64, v: u64) {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    }
    mix(&mut h, ref_id);
    for layer in &doc.layers {
        if !layer.visible {
            continue;
        }
        if let LayerKind::Chromogenic(ch) = &layer.kind {
            mix(&mut h, if ch.texture_activation_enabled { 1 } else { 0 });
            mix(&mut h, ch.texture_activation_curve.points.len() as u64);
            for pt in &ch.texture_activation_curve.points {
                mix(&mut h, pt.x.to_bits() as u64);
                mix(&mut h, pt.y.to_bits() as u64);
            }
        }
    }
    h
}

/// Scoped FNV-1a cache key for `compute_or_get_global_scatter_field`.
/// Hashes ONLY input restore params and layers `0..=last_scatter_idx` (excluding downstream
/// layers, chromogenic emission curves, DIR inhibition, texture activation, and print params)
/// so dragging any downstream/grading slider hits 100% cache with zero global scatter rebuild.
fn compute_global_scatter_cache_key(
    ref_id: u64,
    ref_w: u32,
    ref_h: u32,
    doc: &EditDocument,
    input_meter_gain: f32,
    last_scatter_idx: usize,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325_u64;
    #[inline]
    fn mix(h: &mut u64, v: u64) {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    }
    #[inline]
    fn mix_f32(h: &mut u64, v: f32) {
        mix(h, v.to_bits() as u64);
    }

    mix(&mut h, ref_id);
    mix(&mut h, ref_w as u64);
    mix(&mut h, ref_h as u64);
    mix_f32(&mut h, input_meter_gain);
    mix_f32(&mut h, doc.input.exposure_ev);
    mix_f32(&mut h, doc.input.temperature);
    mix_f32(&mut h, doc.input.tint);
    mix_f32(&mut h, doc.input.highlights);
    mix_f32(&mut h, doc.input.shadows);
    mix(&mut h, doc.input.luma_curve.points.len() as u64);
    for pt in &doc.input.luma_curve.points {
        mix_f32(&mut h, pt.x);
        mix_f32(&mut h, pt.y);
    }

    for layer in doc.layers.iter().take(last_scatter_idx + 1) {
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Filter(fl) => {
                mix(&mut h, 1);
                mix_f32(&mut h, fl.scattering);
                mix_f32(&mut h, fl.scattering_threshold);
                mix_f32(&mut h, fl.reflection);
                mix(&mut h, fl.filter_curve.points.len() as u64);
                for pt in &fl.filter_curve.points {
                    mix_f32(&mut h, pt.x);
                    mix_f32(&mut h, pt.y);
                }
            }
            LayerKind::Chromogenic(ch) => {
                mix(&mut h, 2);
                mix(&mut h, ch.sources.len() as u64);
                for s in &ch.sources {
                    mix_f32(&mut h, s.wavelength_nm);
                    mix_f32(&mut h, s.effective_left_half_nm());
                    mix_f32(&mut h, s.effective_right_half_nm());
                    mix_f32(&mut h, s.softness);
                    if let Some(sc) = &s.sensitivity_curve {
                        mix(&mut h, sc.points.len() as u64);
                        for pt in &sc.points {
                            mix_f32(&mut h, pt.x);
                            mix_f32(&mut h, pt.y);
                        }
                    } else {
                        mix(&mut h, 0);
                    }
                }
                mix_f32(&mut h, ch.absorption);
                mix_f32(&mut h, ch.stray_light_tolerance);
                mix_f32(&mut h, ch.stray_light_permeability);
            }
        }
    }
    h
}

impl PreviewWorkspaceCache {
    fn new(device: &wgpu::Device) -> Self {
        let dummy_hdr_buf = make_rw_buffer(device, "cache_dummy_hdr", 16);
        let dummy_rgba16_buf = make_rw_buffer(device, "cache_dummy_rgba16", 16);
        let dummy_spec_param = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cache_dummy_spec_param"),
            contents: bytemuck::cast_slice(&[1.0_f32; NUM_BANDS * 3]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let dummy_curve_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cache_dummy_curve"),
            contents: bytemuck::cast_slice(&[0.0_f32; CURVE_LUT_SAMPLES]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let default_dist_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cache_default_dist_lut"),
            contents: bytemuck::cast_slice(&[1.0_f32; 64]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let luma_hist_buf = make_rw_buffer(device, "cache_luma_hist", 64 * 256 * 4);
        let luma_partial_buf = make_rw_buffer(device, "cache_luma_partial", 64 * 16);
        let luma_rb_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cache_luma_rb"),
            size: (64 * 16) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            cached_src_id: 0,
            cached_src_w: 0,
            cached_src_h: 0,
            cached_src_px_cap: 0,
            cached_src_buf: None,
            work_w: 0,
            work_h: 0,
            work_px_cap: 0,
            work_realloc_count: 0,
            work_rgb_buf: None,
            guide_a_buf: None,
            guide_b_buf: None,
            beam_buf: None,
            aux_spec_buf: None,
            emitted_buf: None,
            zero_scalar_buf: None,
            chromo_latent_bufs: Vec::new(),
            raw_d_bufs: Vec::new(),
            diffused_b_bufs: Vec::new(),
            reflect_cap: 0,
            pending_up_bufs: Vec::new(),
            pending_down_bufs: Vec::new(),
            scatter_pool: None,
            out_w: 0,
            out_h: 0,
            out_px_cap: 0,
            out_rgba8_buf: None,
            rb_rgba8_buf: None,
            dummy_hdr_buf,
            dummy_rgba16_buf,
            dummy_spec_param,
            dummy_curve_buf,
            default_dist_buf,
            luma_hist_buf,
            luma_partial_buf,
            luma_rb_buf,
            hue_lut_cache: HashMap::new(),
            hue_lut_clock: 0,
            last_roi_key: 0,
            last_roi_img: None,
            last_scaled_key: 0,
            last_scaled_img: None,
            cached_orig_meter_id: 0,
            cached_orig_meter_w: 0,
            cached_orig_meter_h: 0,
            cached_orig_meter_y: 0.184,
            last_act_maps: Vec::with_capacity(2),
            last_global_scatter: None,
        }
    }

    fn get_or_compute_orig_meter_y(&mut self, image_id: u64, img: &DecodedImage) -> f32 {
        if image_id != 0
            && self.cached_orig_meter_id == image_id
            && self.cached_orig_meter_w == img.width
            && self.cached_orig_meter_h == img.height
            && self.cached_orig_meter_y > 0.0
            && self.cached_orig_meter_y.is_finite()
        {
            return self.cached_orig_meter_y;
        }
        let y = compute_original_meter_luma(img);
        self.cached_orig_meter_id = image_id;
        self.cached_orig_meter_w = img.width;
        self.cached_orig_meter_h = img.height;
        self.cached_orig_meter_y = y;
        y
    }

    fn ensure_src_buf(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image_id: u64,
        w: u32,
        h: u32,
        pixels: &[[f32; 3]],
    ) {
        let px_count = (w as usize) * (h as usize);
        let need_recreate = self.cached_src_buf.is_none() || px_count > self.cached_src_px_cap;
        let need_upload = need_recreate
            || image_id == 0
            || self.cached_src_id != image_id
            || self.cached_src_w != w
            || self.cached_src_h != h;
        if need_recreate {
            // Drop old buffer before allocating new one to avoid 2x transient VRAM spikes on mobile.
            self.cached_src_buf = None;
            let cap = px_count.max(1);
            let byte_len = (cap * 16).max(16) as u64;
            self.cached_src_buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cached_src_rgb"),
                size: byte_len,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.cached_src_px_cap = cap;
        }
        if need_upload {
            let src_vec4: Vec<[f32; 4]> = pixels.iter().map(|p| [p[0], p[1], p[2], 1.0]).collect();
            queue.write_buffer(
                self.cached_src_buf.as_ref().unwrap(),
                0,
                bytemuck::cast_slice(&src_vec4),
            );
            self.cached_src_id = image_id;
            self.cached_src_w = w;
            self.cached_src_h = h;
        }
    }

    fn ensure_work_buffers(
        &mut self,
        device: &wgpu::Device,
        w: u32,
        h: u32,
        chromo_count: usize,
        reflect_count: usize,
    ) {
        let px_count = ((w as usize) * (h as usize)).max(1);
        // Round-98 Fix2: High-water-mark capacity reuse eliminates per-step buffer thrashing
        // when gradual zoom-out nudges (work_w, work_h) by a few pixels at the same pixel budget.
        if self.work_rgb_buf.is_none() || px_count > self.work_px_cap {
            // Drop ALL old GPU buffers FIRST before allocating replacements so VRAM never doubles.
            self.work_rgb_buf = None;
            self.guide_a_buf = None;
            self.guide_b_buf = None;
            self.beam_buf = None;
            self.aux_spec_buf = None;
            self.emitted_buf = None;
            self.zero_scalar_buf = None;
            self.scatter_pool = None;
            self.chromo_latent_bufs.clear();
            self.raw_d_bufs.clear();
            self.diffused_b_bufs.clear();
            self.pending_up_bufs.clear();
            self.pending_down_bufs.clear();
            self.reflect_cap = 0;

            let cap = px_count;
            let spec_byte_size = cap * 16 * 4;
            self.work_rgb_buf = Some(make_rw_buffer(device, "cache_work_rgb", cap * 16));
            self.guide_a_buf = Some(make_rw_buffer(device, "cache_guide_a", cap * 8));
            self.guide_b_buf = Some(make_rw_buffer(device, "cache_guide_b", cap * 8));
            self.beam_buf = Some(make_rw_buffer(device, "cache_beam_spec", spec_byte_size));
            self.aux_spec_buf = Some(make_rw_buffer(device, "cache_aux_spec", spec_byte_size));
            self.emitted_buf = Some(make_rw_buffer(device, "cache_emitted", cap * 16));
            self.zero_scalar_buf = Some(make_rw_buffer(device, "cache_zero_scalar", cap * 4));
            self.work_px_cap = cap;
            self.work_realloc_count = self.work_realloc_count.saturating_add(1);
        }
        self.work_w = w;
        self.work_h = h;
        let cap = self.work_px_cap.max(px_count);
        let spec_byte_size = cap * 16 * 4;
        while self.chromo_latent_bufs.len() < chromo_count {
            self.chromo_latent_bufs.push(make_rw_buffer(
                device,
                "cache_chromo_latent",
                (cap * 4).max(16),
            ));
            self.raw_d_bufs
                .push(make_rw_buffer(device, "cache_raw_d", (cap * 4).max(16)));
            self.diffused_b_bufs
                .push(make_rw_buffer(device, "cache_diffused_b", (cap * 4).max(16)));
        }
        while self.pending_up_bufs.len() < reflect_count {
            self.pending_up_bufs
                .push(make_rw_buffer(device, "cache_pending_up", spec_byte_size));
            self.pending_down_bufs
                .push(make_rw_buffer(device, "cache_pending_down", spec_byte_size));
            self.reflect_cap = self.pending_up_bufs.len();
        }
    }

    fn ensure_scatter_pool(
        &mut self,
        device: &wgpu::Device,
        w: u32,
        h: u32,
        doc_has_scatter: bool,
        need_scatter_this_pass: bool,
    ) {
        if !doc_has_scatter {
            self.scatter_pool = None;
            return;
        }
        if !need_scatter_this_pass {
            // Keep existing pool resident during bypass_imaging frames so graded/bypass alternation
            // does not thrash allocations.
            return;
        }
        if !self.scatter_pool.as_ref().is_some_and(|p| p.can_fit(w, h)) {
            self.scatter_pool = None;
            self.scatter_pool = Some(ScatterScratchPool::new(device, w, h));
        }
    }

    fn ensure_out_buffers(&mut self, device: &wgpu::Device, ow: u32, oh: u32) {
        let out_px = ((ow as usize) * (oh as usize)).max(1);
        if self.out_rgba8_buf.is_none() || out_px > self.out_px_cap {
            self.out_rgba8_buf = None;
            self.rb_rgba8_buf = None;
            let out_bytes = (out_px * 4).max(16);
            self.out_rgba8_buf = Some(make_rw_buffer(device, "cache_out_rgba8", out_bytes));
            self.rb_rgba8_buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cache_rb8"),
                size: out_bytes as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.out_px_cap = out_px;
        }
        self.out_w = ow;
        self.out_h = oh;
    }

    fn begin_hue_lut_frame(&mut self) -> u64 {
        self.hue_lut_clock = self.hue_lut_clock.saturating_add(1);
        self.hue_lut_clock
    }

    fn get_or_bake_hue_lut(&mut self, device: &wgpu::Device, output_softness: f32, frame_ts: u64) -> u16 {
        let key = (output_softness.clamp(0.0, 1.0) * 2000.0).round() as u16;
        if let Some(entry) = self.hue_lut_cache.get_mut(&key) {
            entry.0 = frame_ts;
            return key;
        }
        let baked = bake_layer_hue_rec2020_lut(output_softness);
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("baked_hue_rec2020_lut"),
            contents: bytemuck::cast_slice(&baked),
            usage: wgpu::BufferUsages::STORAGE,
        });
        // Evict only stale entries from earlier frames (never evict a key needed by the current frame).
        if self.hue_lut_cache.len() >= 64 {
            if let Some((&evict_key, _)) = self
                .hue_lut_cache
                .iter()
                .filter(|(_, (ts, _))| *ts < frame_ts)
                .min_by_key(|(_, (ts, _))| *ts)
            {
                self.hue_lut_cache.remove(&evict_key);
            }
        }
        self.hue_lut_cache.insert(key, (frame_ts, buf));
        key
    }
}

pub struct SpectralGpuEngine {
    device: wgpu::Device,
    queue: wgpu::Queue,
    hybrid_basis_buf: wgpu::Buffer,
    d65_buf: wgpu::Buffer,
    cie_basis_buf: wgpu::Buffer,
    hue_spec_lut_buf: wgpu::Buffer,
    d65_sum: f32,
    cie_y_cal_vals: [f32; NUM_BANDS],

    // Input pipelines
    bgl_input: wgpu::BindGroupLayout,
    pipe_exposure: wgpu::ComputePipeline,
    pipe_box_blur_h: wgpu::ComputePipeline,
    pipe_box_blur_v: wgpu::ComputePipeline,
    pipe_guide_ab: wgpu::ComputePipeline,
    pipe_guide_down4x: wgpu::ComputePipeline,
    pipe_input_tone: wgpu::ComputePipeline,

    // RGB -> 32-band spectrum (+ register-fused chromogenic stack fast path)
    bgl_rgb2spec: wgpu::BindGroupLayout,
    pipe_rgb2spec: wgpu::ComputePipeline,
    bgl_rgb2spec_fused: wgpu::BindGroupLayout,
    pipe_rgb2spec_fused: wgpu::ComputePipeline,

    // Layer ops
    bgl_layer_op: wgpu::BindGroupLayout,
    bgl_chromo_absorb: wgpu::BindGroupLayout,
    pipe_chromo_stray_energy: wgpu::ComputePipeline,
    pipe_chromo_stray_purity: wgpu::ComputePipeline,
    pipe_chromo_single_wl_b: wgpu::ComputePipeline,
    pipe_chromo_mul_factor: wgpu::ComputePipeline,
    pipe_act_upsample_bilinear: wgpu::ComputePipeline,
    pipe_chromo_absorb: wgpu::ComputePipeline,
    pipe_beam_to_rec2020: wgpu::ComputePipeline,
    pipe_filter_absorb: wgpu::ComputePipeline,
    pipe_filter_reflect: wgpu::ComputePipeline,
    pipe_spec_blur_h: wgpu::ComputePipeline,
    pipe_spec_blur_v: wgpu::ComputePipeline,
    pipe_buffer_add: wgpu::ComputePipeline,
    pipe_spec_down: wgpu::ComputePipeline,
    pipe_spec_up: wgpu::ComputePipeline,
    pipe_spec_up_roi_blend: wgpu::ComputePipeline,
    pipe_spec_blend: wgpu::ComputePipeline,
    pipe_spec_extract_scatter_src: wgpu::ComputePipeline,
    pipe_spec_scatter_thresh_blend: wgpu::ComputePipeline,

    // DIR & Emission
    bgl_dir: wgpu::BindGroupLayout,
    pipe_compute_inhib: wgpu::ComputePipeline,
    pipe_scalar_blur_h: wgpu::ComputePipeline,
    pipe_scalar_blur_v: wgpu::ComputePipeline,
    pipe_scalar_down4x: wgpu::ComputePipeline,
    pipe_scalar_up4x: wgpu::ComputePipeline,
    pipe_accum_competitive: wgpu::ComputePipeline,
    pipe_accum_texture_inhib: wgpu::ComputePipeline,
    pipe_chromo_emit: wgpu::ComputePipeline,

    // Ideal sensor
    bgl_sensor: wgpu::BindGroupLayout,
    pipe_sensor: wgpu::ComputePipeline,
    pipe_luma_hist_reduce: wgpu::ComputePipeline,
    pipe_luma_reduce: wgpu::ComputePipeline,
    pipe_gain_map_reduce: wgpu::ComputePipeline,

    preview_cache: Mutex<PreviewWorkspaceCache>,
    gpu_faulted: Arc<AtomicBool>,
}

impl SpectralGpuEngine {
    pub fn new() -> Result<Self, GpuError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL,
            ..Default::default()
        });

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok_or(GpuError::NoAdapter)?;

        let adapter_limits = adapter.limits();
        let mut required_limits = wgpu::Limits::downlevel_defaults();
        required_limits.max_storage_buffers_per_shader_stage = adapter_limits
            .max_storage_buffers_per_shader_stage
            .min(16)
            .max(8);
        required_limits.max_storage_buffer_binding_size = adapter_limits
            .max_storage_buffer_binding_size
            .min(256 * 1024 * 1024);
        required_limits.max_buffer_size = adapter_limits.max_buffer_size.min(512 * 1024 * 1024);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("photon_spectral_device"),
                required_features: wgpu::Features::empty(),
                required_limits,
                memory_hints: wgpu::MemoryHints::MemoryUsage,
            },
            None,
        ))
        .map_err(|e| GpuError::DeviceInit(e.to_string()))?;

        // Prevent uncaptured Vulkan OOM / DeviceLost errors from panicking across the FFI boundary,
        // and flag the engine as faulted so FFI can recreate a clean device instead of stalling.
        let gpu_faulted = Arc::new(AtomicBool::new(false));
        let fault_flag = Arc::clone(&gpu_faulted);
        device.on_uncaptured_error(Box::new(move |err| {
            fault_flag.store(true, Ordering::SeqCst);
            eprintln!("[photon_gpu] uncaptured wgpu error: {err}");
        }));

        // Upload static global spectral tables once.
        let hb = hybrid_spectral_basis();
        let hybrid_basis_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hybrid_spectral_basis"),
            contents: bytemuck::cast_slice(&hb.gpu_table),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let basis = spectral_basis();
        let d65_sum: f32 = basis.d65.iter().sum();
        let d65_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("d65_spd"),
            contents: bytemuck::cast_slice(&basis.d65),
            usage: wgpu::BufferUsages::STORAGE,
        });

        // Pack [0..32]=cie_x_cal, [32..64]=cie_y_cal, [64..96]=cie_z_cal, [96..128]=d65_spd
        let mut cie_packed = Vec::with_capacity(NUM_BANDS * 4);
        for i in 0..NUM_BANDS {
            cie_packed.push(basis.cie_x[i] * (0.95047 / basis.d65_xyz[0]));
        }
        let mut cie_y_cal_vals = [0.0_f32; NUM_BANDS];
        for i in 0..NUM_BANDS {
            let yv = basis.cie_y[i] * (1.00000 / basis.d65_xyz[1]);
            cie_y_cal_vals[i] = yv;
            cie_packed.push(yv);
        }
        for i in 0..NUM_BANDS {
            cie_packed.push(basis.cie_z[i] * (1.08883 / basis.d65_xyz[2]));
        }
        for i in 0..NUM_BANDS {
            cie_packed.push(basis.d65[i]);
        }
        let cie_basis_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cie_basis"),
            contents: bytemuck::cast_slice(&cie_packed),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let default_hue_rec2020 = bake_layer_hue_rec2020_lut(0.0);
        let hue_spec_lut_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hue_spec_lut"),
            contents: bytemuck::cast_slice(&default_hue_rec2020),
            usage: wgpu::BufferUsages::STORAGE,
        });

        // Compile shader modules
        let mod_input =
            compile_shader(&device, "input_adjust", include_str!("shaders/input_adjust.wgsl"));
        let mod_rgb2spec = compile_shader(
            &device,
            "rgb_to_spectrum",
            include_str!("shaders/rgb_to_spectrum.wgsl"),
        );
        let mod_rgb2spec_fused = compile_shader(
            &device,
            "rgb_to_spectrum_fused",
            include_str!("shaders/rgb_to_spectrum_fused.wgsl"),
        );
        let mod_layer =
            compile_shader(&device, "layer_ops", include_str!("shaders/layer_ops.wgsl"));
        let mod_dir =
            compile_shader(&device, "dir_inhibit", include_str!("shaders/dir_inhibit.wgsl"));
        let mod_sensor = compile_shader(
            &device,
            "ideal_sensor",
            include_str!("shaders/ideal_sensor.wgsl"),
        );

        let bgl_input = make_bgl(
            &device,
            "bgl_input",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRw),
                (3, BglKind::StorageRw),
                (4, BglKind::StorageRw),
                (5, BglKind::StorageRo),
            ],
        );
        let pipe_exposure =
            make_pipe(&device, "exposure_and_log", &bgl_input, &mod_input, "exposure_and_log");
        let pipe_box_blur_h =
            make_pipe(&device, "box_blur_vec2_h", &bgl_input, &mod_input, "box_blur_vec2_h");
        let pipe_box_blur_v =
            make_pipe(&device, "box_blur_vec2_v", &bgl_input, &mod_input, "box_blur_vec2_v");
        let pipe_guide_ab =
            make_pipe(&device, "guide_compute_ab", &bgl_input, &mod_input, "guide_compute_ab");
        let pipe_guide_down4x =
            make_pipe(&device, "guide_downsample_4x", &bgl_input, &mod_input, "guide_downsample_4x");
        let pipe_input_tone =
            make_pipe(&device, "apply_input_tone", &bgl_input, &mod_input, "apply_input_tone");

        let bgl_rgb2spec = make_bgl(
            &device,
            "bgl_rgb2spec",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRo),
                (3, BglKind::StorageRo),
                (4, BglKind::StorageRw),
            ],
        );
        let pipe_rgb2spec = make_pipe(&device, "rgb2spec", &bgl_rgb2spec, &mod_rgb2spec, "main");

        let bgl_rgb2spec_fused = make_bgl(
            &device,
            "bgl_rgb2spec_fused",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRo),
                (3, BglKind::StorageRo),
                (4, BglKind::StorageRo),
                (5, BglKind::StorageRw),
            ],
        );
        let pipe_rgb2spec_fused = make_pipe(
            &device,
            "rgb2spec_fused",
            &bgl_rgb2spec_fused,
            &mod_rgb2spec_fused,
            "main",
        );

        let bgl_layer_op = make_bgl(
            &device,
            "bgl_layer_op",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRw),
                (3, BglKind::StorageRw),
            ],
        );
        let bgl_chromo_absorb = make_bgl(
            &device,
            "bgl_chromo_absorb",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRw),
                (3, BglKind::StorageRw),
                (4, BglKind::StorageRo),
            ],
        );
        let pipe_chromo_stray_energy = make_pipe(
            &device,
            "chromogenic_stray_energy",
            &bgl_layer_op,
            &mod_layer,
            "chromogenic_stray_energy",
        );
        let pipe_chromo_stray_purity = make_pipe(
            &device,
            "chromogenic_stray_purity",
            &bgl_layer_op,
            &mod_layer,
            "chromogenic_stray_purity",
        );
        let pipe_chromo_single_wl_b = make_pipe(
            &device,
            "chromogenic_single_wl_b",
            &bgl_layer_op,
            &mod_layer,
            "chromogenic_single_wl_b",
        );
        let pipe_chromo_mul_factor = make_pipe(
            &device,
            "chromogenic_mul_factor",
            &bgl_layer_op,
            &mod_layer,
            "chromogenic_mul_factor",
        );
        let pipe_act_upsample_bilinear = make_pipe(
            &device,
            "act_upsample_bilinear",
            &bgl_layer_op,
            &mod_layer,
            "act_upsample_bilinear",
        );
        let pipe_chromo_absorb = make_pipe(
            &device,
            "chromogenic_absorb",
            &bgl_chromo_absorb,
            &mod_layer,
            "chromogenic_absorb",
        );
        let pipe_beam_to_rec2020 = make_pipe(
            &device,
            "beam_to_rec2020",
            &bgl_layer_op,
            &mod_layer,
            "beam_to_rec2020",
        );
        let pipe_filter_absorb = make_pipe(
            &device,
            "filter_absorb",
            &bgl_layer_op,
            &mod_layer,
            "filter_absorb",
        );
        let pipe_filter_reflect = make_pipe(
            &device,
            "filter_split_reflect",
            &bgl_layer_op,
            &mod_layer,
            "filter_split_reflect",
        );
        let pipe_spec_blur_h = make_pipe(
            &device,
            "spectral_blur_h",
            &bgl_layer_op,
            &mod_layer,
            "spectral_blur_h",
        );
        let pipe_spec_blur_v = make_pipe(
            &device,
            "spectral_blur_v",
            &bgl_layer_op,
            &mod_layer,
            "spectral_blur_v",
        );
        let pipe_buffer_add = make_pipe(
            &device,
            "buffer_add",
            &bgl_layer_op,
            &mod_layer,
            "buffer_add",
        );
        let pipe_spec_down = make_pipe(
            &device,
            "spec_downsample_2x",
            &bgl_layer_op,
            &mod_layer,
            "spec_downsample_2x",
        );
        let pipe_spec_up = make_pipe(
            &device,
            "spec_upsample_bilinear",
            &bgl_layer_op,
            &mod_layer,
            "spec_upsample_bilinear",
        );
        let pipe_spec_up_roi_blend = make_pipe(
            &device,
            "spec_upsample_roi_blend",
            &bgl_layer_op,
            &mod_layer,
            "spec_upsample_roi_blend",
        );
        let pipe_spec_blend = make_pipe(
            &device,
            "spec_blend_weighted",
            &bgl_layer_op,
            &mod_layer,
            "spec_blend_weighted",
        );
        let pipe_spec_extract_scatter_src = make_pipe(
            &device,
            "spec_extract_scatter_source",
            &bgl_layer_op,
            &mod_layer,
            "spec_extract_scatter_source",
        );
        let pipe_spec_scatter_thresh_blend = make_pipe(
            &device,
            "spec_scatter_threshold_blend",
            &bgl_layer_op,
            &mod_layer,
            "spec_scatter_threshold_blend",
        );

        let bgl_dir = make_bgl(
            &device,
            "bgl_dir",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRw),
                (3, BglKind::StorageRw),
                (4, BglKind::StorageRw),
                (5, BglKind::StorageRo),
                (6, BglKind::StorageRo),
                (7, BglKind::StorageRo),
                (8, BglKind::StorageRo),
            ],
        );
        let pipe_compute_inhib = make_pipe(
            &device,
            "compute_inhibitor",
            &bgl_dir,
            &mod_dir,
            "compute_inhibitor",
        );
        let pipe_scalar_blur_h = make_pipe(
            &device,
            "scalar_blur_h",
            &bgl_dir,
            &mod_dir,
            "scalar_blur_h",
        );
        let pipe_scalar_blur_v = make_pipe(
            &device,
            "scalar_blur_v",
            &bgl_dir,
            &mod_dir,
            "scalar_blur_v",
        );
        let pipe_scalar_down4x = make_pipe(
            &device,
            "scalar_downsample_4x",
            &bgl_dir,
            &mod_dir,
            "scalar_downsample_4x",
        );
        let pipe_scalar_up4x = make_pipe(
            &device,
            "scalar_upsample_4x",
            &bgl_dir,
            &mod_dir,
            "scalar_upsample_4x",
        );
        let pipe_accum_competitive = make_pipe(
            &device,
            "accumulate_competitive",
            &bgl_dir,
            &mod_dir,
            "accumulate_competitive",
        );
        let pipe_accum_texture_inhib = make_pipe(
            &device,
            "accumulate_texture_inhib",
            &bgl_dir,
            &mod_dir,
            "accumulate_texture_inhib",
        );
        let pipe_chromo_emit = make_pipe(
            &device,
            "chromogenic_emit_accumulate",
            &bgl_dir,
            &mod_dir,
            "chromogenic_emit_accumulate",
        );

        let bgl_sensor = make_bgl(
            &device,
            "bgl_sensor",
            &[
                (0, BglKind::Uniform),
                (1, BglKind::StorageRo),
                (2, BglKind::StorageRo),
                (3, BglKind::StorageRw),
                (4, BglKind::StorageRw),
                (5, BglKind::StorageRw),
            ],
        );
        let pipe_sensor = make_pipe(&device, "ideal_sensor", &bgl_sensor, &mod_sensor, "main");
        let pipe_luma_hist_reduce = make_pipe(
            &device,
            "luma_hist_reduce",
            &bgl_sensor,
            &mod_sensor,
            "luma_hist_reduce",
        );
        let pipe_luma_reduce = make_pipe(&device, "luma_reduce", &bgl_sensor, &mod_sensor, "luma_reduce");
        let pipe_gain_map_reduce = make_pipe(
            &device,
            "gain_map_reduce",
            &bgl_sensor,
            &mod_sensor,
            "gain_map_reduce",
        );
        let preview_cache = Mutex::new(PreviewWorkspaceCache::new(&device));

        Ok(Self {
            device,
            queue,
            hybrid_basis_buf,
            d65_buf,
            cie_basis_buf,
            hue_spec_lut_buf,
            d65_sum,
            cie_y_cal_vals,
            bgl_input,
            pipe_exposure,
            pipe_box_blur_h,
            pipe_box_blur_v,
            pipe_guide_ab,
            pipe_guide_down4x,
            pipe_input_tone,
            bgl_rgb2spec,
            pipe_rgb2spec,
            bgl_rgb2spec_fused,
            pipe_rgb2spec_fused,
            bgl_layer_op,
            bgl_chromo_absorb,
            pipe_chromo_stray_energy,
            pipe_chromo_stray_purity,
            pipe_chromo_single_wl_b,
            pipe_chromo_mul_factor,
            pipe_act_upsample_bilinear,
            pipe_chromo_absorb,
            pipe_beam_to_rec2020,
            pipe_filter_absorb,
            pipe_filter_reflect,
            pipe_spec_blur_h,
            pipe_spec_blur_v,
            pipe_buffer_add,
            pipe_spec_down,
            pipe_spec_up,
            pipe_spec_up_roi_blend,
            pipe_spec_blend,
            pipe_spec_extract_scatter_src,
            pipe_spec_scatter_thresh_blend,
            bgl_dir,
            pipe_compute_inhib,
            pipe_scalar_blur_h,
            pipe_scalar_blur_v,
            pipe_scalar_down4x,
            pipe_scalar_up4x,
            pipe_accum_competitive,
            pipe_accum_texture_inhib,
            pipe_chromo_emit,
            bgl_sensor,
            pipe_sensor,
            pipe_luma_hist_reduce,
            pipe_luma_reduce,
            pipe_gain_map_reduce,
            preview_cache,
            gpu_faulted,
        })
    }

    /// Returns true if the underlying wgpu device reported an uncaptured error (e.g. Vulkan OOM/DeviceLost).
    pub fn is_faulted(&self) -> bool {
        self.gpu_faulted.load(Ordering::SeqCst)
    }

    /// Returns the number of times `PreviewWorkspaceCache` reallocated its working buffers.
    #[cfg(test)]
    pub(crate) fn preview_work_realloc_count(&self) -> u64 {
        self.preview_cache.lock().unwrap().work_realloc_count
    }

    /// Computes a safe preview working-pixel cap respecting both single-buffer binding limits
    /// and total simultaneous GPU VRAM budget (especially critical on mobile with scattering).
    fn safe_preview_work_px(&self, doc: &EditDocument, bypass_imaging: bool) -> usize {
        let has_any_scatter = !bypass_imaging
            && doc.layers.iter().any(|l| {
                l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.scattering > 1e-4)
            });
        let use_fused_fast = !bypass_imaging && can_use_fused_chromo_absorb(doc, false);
        let chromo_count = if bypass_imaging {
            0
        } else {
            doc.layers
                .iter()
                .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
                .count()
        };
        let reflect_count = if bypass_imaging {
            0
        } else {
            doc.layers
                .iter()
                .filter(|l| l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.reflection > 1e-4))
                .count()
        };
        let device_max_bind = self.device.limits().max_storage_buffer_binding_size as usize;
        let single_buf_limit = if use_fused_fast {
            device_max_bind.min(240 * 1024 * 1024)
        } else {
            device_max_bind.min(220 * 1024 * 1024)
        };
        let single_buf_bpp = if use_fused_fast { 20 } else { 64 };
        let single_buf_cap_px = single_buf_limit / single_buf_bpp;

        // Total simultaneous VRAM per pixel across PreviewWorkspaceCache + slimmed ScatterScratchPool:
        // Base cache: src(16) + work_rgb(16) + guide_a/b(16) + beam(64) + aux(64) + emitted(16) + zero(4) = 196 B/px.
        // Slimmed ScatterScratchPool: sharp(64) + pyr_down(22) + raw_ping/pong(20) + scratch(16) ~= 124 B/px.
        let base_bpp = if use_fused_fast { 128 } else { 196 };
        let total_bpp = base_bpp
            + chromo_count * 12
            + reflect_count * 128
            + if has_any_scatter { 124 } else { 0 };
        #[cfg(target_os = "android")]
        let total_vram_budget: usize = 256 * 1024 * 1024;
        #[cfg(not(target_os = "android"))]
        let total_vram_budget: usize = 512 * 1024 * 1024;

        let total_vram_cap_px = total_vram_budget / total_bpp.max(64);
        single_buf_cap_px.min(total_vram_cap_px).max(65_536)
    }

    pub fn render_frame(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        request_high_bit: bool,
    ) -> Result<RenderOutput, GpuError> {
        let short_side = img.width.min(img.height) as f32;
        let max_scatter = doc
            .layers
            .iter()
            .filter(|l| l.visible)
            .filter_map(|l| match &l.kind {
                LayerKind::Filter(fl) => Some(fl.scattering.clamp(0.0, 1.0)),
                LayerKind::Chromogenic(_) => None,
            })
            .fold(0.0_f32, f32::max);
        let sigma_max = max_scatter * short_side * 0.0375;
        let guide_halo: u32 = 0;
        let has_dir_diff = doc.layers.iter().any(|l| {
            l.visible
                && matches!(&l.kind, LayerKind::Chromogenic(ch) if ch.inhibition_tolerance.clamp(0.0, 1.0) > 1e-5)
        });
        let dir_halo = if has_dir_diff {
            ((short_side * 0.004).max(0.5) * 2.0 + 4.0).ceil() as u32
        } else {
            0
        };
        let dynamic_halo = ((sigma_max * 2.0).ceil() as u32)
            .max(guide_halo)
            .max(dir_halo)
            .clamp(DEFAULT_TILE_HALO, 192);
        let tile_size = if dynamic_halo > 64 {
            768
        } else {
            DEFAULT_TILE_SIZE
        };

        self.render_frame_with_threshold(
            img,
            doc,
            request_high_bit,
            SINGLE_PASS_MAX_PIXELS,
            tile_size,
            dynamic_halo,
        )
    }

    /// Round 204: Measures the projection-stage spot metering EV delta using a fast low-resolution
    /// emitted lightplate (`img` should be decoded at preview scale, e.g. max_long_edge <= 640).
    pub fn measure_projection_spot_meter_ev(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        norm_x: f32,
        norm_y: f32,
        radius_frac: f32,
    ) -> Result<f32, GpuError> {
        let mut doc_zero = doc.clone();
        doc_zero.print.exposure_ev = 0.0;
        doc_zero.print.auto_exposure_mode = AutoExposureMode::SceneAverage;
        let target_y = compute_print_lock_restore_target_luma(img, &doc_zero);
        let emitted = self.render_emitted_full(img, &doc_zero)?;
        Ok(compute_spot_meter_delta_ev(
            &emitted,
            img.width,
            img.height,
            norm_x,
            norm_y,
            radius_frac,
            target_y,
        ))
    }

    /// Computes and returns the full-resolution emitted spectral linear Rec.2020 buffer
    /// (Restore + Chromogenic/Filter layers) prior to Ideal Sensor projection.
    pub fn render_emitted_full(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
    ) -> Result<Vec<[f32; 4]>, GpuError> {
        let short_side = img.width.min(img.height) as f32;
        let max_scatter = doc
            .layers
            .iter()
            .filter(|l| l.visible)
            .filter_map(|l| match &l.kind {
                LayerKind::Filter(fl) => Some(fl.scattering.clamp(0.0, 1.0)),
                LayerKind::Chromogenic(_) => None,
            })
            .fold(0.0_f32, f32::max);
        let sigma_max = max_scatter * short_side * 0.0375;
        let guide_halo: u32 = 0;
        let has_dir_diff = doc.layers.iter().any(|l| {
            l.visible
                && matches!(&l.kind, LayerKind::Chromogenic(ch) if ch.inhibition_tolerance.clamp(0.0, 1.0) > 1e-5)
        });
        let dir_halo = if has_dir_diff {
            ((short_side * 0.004).max(0.5) * 2.0 + 4.0).ceil() as u32
        } else {
            0
        };
        let dynamic_halo = ((sigma_max * 2.0).ceil() as u32)
            .max(guide_halo)
            .max(dir_halo)
            .clamp(DEFAULT_TILE_HALO, 192);
        let throttled = photon_core::is_background_throttled();
        let ui_yield = photon_core::is_ui_yield_mode();
        #[allow(unused_variables)] let pace_gpu = throttled || ui_yield;
        let use_fused_fast = can_use_fused_chromo_absorb(doc, false);
        let device_max_bind = self.device.limits().max_storage_buffer_binding_size as usize;
        // Keep peak spectral VRAM safe across low/mid/flagship GPUs.
        // Under the fused chromogenic fast path, 64 B/px beam_spec & aux_spec are not allocated,
        // so tile memory footprint drops ~70% and we can safely use 1536 tiles when binding limit permits.
        #[cfg(target_os = "android")]
        let (safe_spec_bytes, target_tile) = {
            // Mobile UMA shares GPU memory with system RAM: cap tile budgets tightly so
            // full-res exports never trigger Android LMKD background app kills.
            // Round 204: Use compact 640/768 tiles only when actively pacing for UI/camera
            // interaction; when idle inside Photon Meteor or screen-off, use 1024 tiles
            // within the same 72-96MB budget (~3x fewer tiles & halo recomputation on 12MP).
            let budget = if use_fused_fast {
                device_max_bind.min(96 * 1024 * 1024)
            } else if max_scatter > 1e-4 {
                device_max_bind.min(72 * 1024 * 1024)
            } else {
                device_max_bind.min(96 * 1024 * 1024)
            };
            let tile = if pace_gpu {
                if dynamic_halo <= 96 { 640_u32 } else { 768_u32 }
            } else {
                1024_u32
            };
            (budget, tile)
        };
        #[cfg(not(target_os = "android"))]
        let (safe_spec_bytes, target_tile) = {
            let budget = if use_fused_fast {
                device_max_bind.min(if throttled { 180 * 1024 * 1024 } else { 240 * 1024 * 1024 })
            } else if max_scatter > 1e-4 {
                device_max_bind.min(if throttled { 116 * 1024 * 1024 } else { 148 * 1024 * 1024 })
            } else {
                device_max_bind.min(if throttled { 148 * 1024 * 1024 } else { 220 * 1024 * 1024 })
            };
            (budget, if throttled { 1280_u32 } else { 1536_u32 })
        };
        let bytes_per_px_budget = if use_fused_fast { 20 } else { 64 };
        let max_padded_side = (((safe_spec_bytes / bytes_per_px_budget) as f64).sqrt().floor() as u32).max(320);
        let max_tile_by_limit = max_padded_side.saturating_sub(dynamic_halo * 2).max(256);
        let tile_size = target_tile.min(max_tile_by_limit);

        let total_px = (img.width as usize) * (img.height as usize);
        let visible_chromo_count = doc
            .layers
            .iter()
            .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
            .count();
        let input_meter_gain = compute_input_meter_gain(img, doc);

        if !cfg!(target_os = "android")
            && !throttled
            && total_px <= SINGLE_PASS_MAX_PIXELS
            && visible_chromo_count <= 6
            && (total_px * 64) <= safe_spec_bytes
        {
            let _gpu_slot = photon_core::acquire_export_gpu_slot();
            let act_maps = self.compute_or_get_activation_at_res(img, 0, doc, input_meter_gain, false);
            self.render_emitted_region(
                &img.linear_rec2020,
                img.width,
                img.height,
                doc,
                img.width,
                img.height,
                input_meter_gain,
                act_maps.as_deref().map(|m| (m, [0.0, 0.0, 1.0, 1.0])),
            )
        } else {
            self.render_emitted_tiled(
                img,
                doc,
                tile_size,
                dynamic_halo,
                input_meter_gain,
            )
        }
    }

    /// Runs the Ideal Sensor projection pass on a precomputed `emitted_full` buffer.
    pub fn finalize_ideal_sensor_public(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        request_high_bit: bool,
    ) -> Result<RenderOutput, GpuError> {
        self.finalize_ideal_sensor_selective(
            img,
            doc,
            emitted_full,
            request_high_bit,
            request_high_bit,
        )
    }

    pub fn finalize_ideal_sensor_selective(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        need_rgba16: bool,
        need_hdr_linear: bool,
    ) -> Result<RenderOutput, GpuError> {
        self.finalize_ideal_sensor_for_export(
            img,
            doc,
            emitted_full,
            need_rgba16,
            need_hdr_linear,
            false,
        )
    }

    pub fn finalize_ideal_sensor_for_export(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        need_rgba16: bool,
        need_hdr_linear: bool,
        need_gain_map_grid: bool,
    ) -> Result<RenderOutput, GpuError> {
        self.finalize_ideal_sensor_inner(
            img,
            doc,
            emitted_full,
            need_rgba16,
            need_hdr_linear,
            need_gain_map_grid,
            None,
        )
    }

    /// Memory-optimized export finalizer that accepts a precomputed `target_luma_override`
    /// so the caller can drop the full-resolution `DecodedImage` pixel buffer BEFORE
    /// allocating `rgba8`/`rgba16` output buffers.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_ideal_sensor_for_export_with_target_luma(
        &self,
        img_meta: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        need_rgba16: bool,
        need_hdr_linear: bool,
        need_gain_map_grid: bool,
        target_luma_override: Option<f32>,
    ) -> Result<RenderOutput, GpuError> {
        self.finalize_ideal_sensor_inner(
            img_meta,
            doc,
            emitted_full,
            need_rgba16,
            need_hdr_linear,
            need_gain_map_grid,
            target_luma_override,
        )
    }

    /// Publicly testable entry point allowing forced tiled execution to verify tile consistency.
    pub fn render_frame_with_threshold(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        request_high_bit: bool,
        single_pass_max_pixels: usize,
        tile_size: u32,
        tile_halo: u32,
    ) -> Result<RenderOutput, GpuError> {
        let total_px = (img.width as usize) * (img.height as usize);
        let visible_chromo_count = doc
            .layers
            .iter()
            .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
            .count();

        if !request_high_bit && total_px <= single_pass_max_pixels && visible_chromo_count <= 6 {
            return self.render_preview_cached(img, 0, doc, None, None, None, None);
        }

        let input_meter_gain = compute_input_meter_gain(img, doc);
        let emitted_full = if total_px <= single_pass_max_pixels && visible_chromo_count <= 6 {
            let act_maps = self.compute_or_get_activation_at_res(img, 0, doc, input_meter_gain, false);
            self.render_emitted_region(
                &img.linear_rec2020,
                img.width,
                img.height,
                doc,
                img.width,
                img.height,
                input_meter_gain,
                act_maps.as_deref().map(|m| (m, [0.0, 0.0, 1.0, 1.0])),
            )?
        } else {
            self.render_emitted_tiled(img, doc, tile_size, tile_halo, input_meter_gain)?
        };

        self.finalize_ideal_sensor(img, doc, &emitted_full, request_high_bit)
    }

    /// Reference single-frame render passing through full `emitted_full` readback + CPU finalize.
    #[doc(hidden)]
    pub fn render_frame_reference(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        request_high_bit: bool,
    ) -> Result<RenderOutput, GpuError> {
        let input_meter_gain = compute_input_meter_gain(img, doc);
        let act_maps = self.compute_or_get_activation_at_res(img, 0, doc, input_meter_gain, false);
        let emitted_full = self.render_emitted_region(
            &img.linear_rec2020,
            img.width,
            img.height,
            doc,
            img.width,
            img.height,
            input_meter_gain,
            act_maps.as_deref().map(|m| (m, [0.0, 0.0, 1.0, 1.0])),
        )?;
        self.finalize_ideal_sensor(img, doc, &emitted_full, request_high_bit)
    }

    /// Computes and returns the full-image `SceneAverage` auto-exposure gain on GPU via 1 KB reduction.
    pub fn compute_scene_average_gain(
        &self,
        img: &DecodedImage,
        image_id: u64,
        doc: &EditDocument,
        input_meter_gain: f32,
    ) -> Result<f32, GpuError> {
        self.compute_scene_average_gain_inner(img, image_id, doc, input_meter_gain, false)
    }

    /// Computes full-image `SceneAverage` gain in imaging-bypass mode (Restore -> Print passthrough).
    pub fn compute_scene_average_gain_bypass(
        &self,
        img: &DecodedImage,
        image_id: u64,
        doc: &EditDocument,
        input_meter_gain: f32,
    ) -> Result<f32, GpuError> {
        self.compute_scene_average_gain_inner(img, image_id, doc, input_meter_gain, true)
    }

    fn compute_scene_average_gain_inner(
        &self,
        img: &DecodedImage,
        image_id: u64,
        doc: &EditDocument,
        input_meter_gain: f32,
        bypass_imaging: bool,
    ) -> Result<f32, GpuError> {
        if self.is_faulted() {
            return Err(GpuError::DeviceError("GPU device previously faulted".into()));
        }
        let w = img.width;
        let h = img.height;
        let visible_chromo_count = if bypass_imaging {
            0
        } else {
            doc.layers
                .iter()
                .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
                .count()
        };
        let reflect_count = if bypass_imaging {
            0
        } else {
            doc.layers
                .iter()
                .filter(|l| l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.reflection > 1e-4))
                .count()
        };

        let act_maps = if bypass_imaging {
            None
        } else {
            self.compute_or_get_activation_at_res(img, image_id, doc, input_meter_gain, false)
        };
        let doc_has_scatter = doc.layers.iter().any(|l| {
            l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.scattering > 1e-4)
        });
        let mut cache = self.preview_cache.lock().unwrap();
        let target_y = if doc.input.auto_exposure_mode == InputMeteringMode::SceneAverage {
            0.184
        } else {
            cache.get_or_compute_orig_meter_y(image_id, img)
        };
        cache.ensure_src_buf(&self.device, &self.queue, image_id, w, h, &img.linear_rec2020);
        cache.ensure_work_buffers(&self.device, w, h, visible_chromo_count, reflect_count);
        cache.ensure_scatter_pool(&self.device, w, h, doc_has_scatter, doc_has_scatter && !bypass_imaging);

        let hue_frame_ts = cache.begin_hue_lut_frame();
        let mut hue_keys = Vec::with_capacity(visible_chromo_count);
        if !bypass_imaging {
            for layer in &doc.layers {
                if layer.visible {
                    if let LayerKind::Chromogenic(ch) = &layer.kind {
                        hue_keys.push(cache.get_or_bake_hue_lut(
                            &self.device,
                            ch.output_softness,
                            hue_frame_ts,
                        ));
                    }
                }
            }
        }

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene_avg_gain_enc"),
            });
        let c = &*cache;
        let hue_bufs: Vec<&wgpu::Buffer> =
            hue_keys.iter().map(|k| &c.hue_lut_cache[k].1).collect();
        let scene_dr = compute_scene_dr_stats(img, doc, input_meter_gain);
        self.encode_spectral_passes(
            &mut enc,
            c.cached_src_buf.as_ref().unwrap(),
            c.work_rgb_buf.as_ref().unwrap(),
            c.guide_a_buf.as_ref().unwrap(),
            c.guide_b_buf.as_ref().unwrap(),
            c.beam_buf.as_ref().unwrap(),
            c.aux_spec_buf.as_ref().unwrap(),
            c.emitted_buf.as_ref().unwrap(),
            c.zero_scalar_buf.as_ref().unwrap(),
            &c.dummy_spec_param,
            &c.dummy_curve_buf,
            &c.chromo_latent_bufs[..visible_chromo_count],
            &c.raw_d_bufs[..visible_chromo_count],
            &c.diffused_b_bufs[..visible_chromo_count],
            &c.pending_up_bufs[..reflect_count],
            &c.pending_down_bufs[..reflect_count],
            &hue_bufs,
            w,
            h,
            doc,
            w.min(h) as f32,
            input_meter_gain,
            scene_dr,
            2,
            bypass_imaging,
            act_maps.as_deref().map(|m| (m, [0.0, 0.0, 1.0, 1.0])),
            None,
            c.scatter_pool.as_ref(),
            None,
            false,
        );

        let reduce_u = make_uniform_buf(
            &self.device,
            "reduce_u",
            &SensorUniforms {
                dims: [w as f32, h as f32, w as f32, h as f32],
                exposure_dr: [1.0, 11.0, 1.0, 0.0],
                crop_rect: [0.0, 0.0, 1.0, 1.0],
                geom_cs: [0.0, 0.0, 0.0, 0.0],
                dist_info: [0.5, 0.5, 0.0, 0.0],
                roi_xform: [0.0, 0.0, 1.0, 1.0],
                full_dims: [0.0, 0.0, 0.0, 0.0],
            },
        );
        let bg_reduce = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_luma_reduce"),
            layout: &self.bgl_sensor,
            entries: &[
                entry_buf(0, &reduce_u),
                entry_buf(1, c.emitted_buf.as_ref().unwrap()),
                entry_buf(2, &c.dummy_spec_param),
                entry_buf(3, &c.luma_partial_buf),
                entry_buf(4, &c.luma_hist_buf),
                entry_buf(5, &c.dummy_rgba16_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_luma_hist_reduce);
            pass.set_bind_group(0, &bg_reduce, &[]);
            pass.dispatch_workgroups(64, 1, 1);
        }
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_luma_reduce);
            pass.set_bind_group(0, &bg_reduce, &[]);
            pass.dispatch_workgroups(64, 1, 1);
        }
        enc.copy_buffer_to_buffer(&c.luma_partial_buf, 0, &c.luma_rb_buf, 0, 64 * 16);
        self.queue.submit(Some(enc.finish()));
        let partials: Vec<[f32; 4]> = readback_vec(&self.device, &c.luma_rb_buf)?;
        let sum_p: f64 = partials.iter().map(|v| v[0] as f64).sum();
        let mean_p = (sum_p / ((w as usize) * (h as usize)).max(1) as f64) as f32;
        let mean_y = if mean_p > 0.0 && mean_p.is_finite() {
            mean_p.powf(1.0 / 0.6)
        } else {
            0.0
        };
        if mean_y > 1e-9 && mean_y.is_finite() {
            Ok((target_y / mean_y).clamp(1e-6, 1e6))
        } else {
            Ok(1.0)
        }
    }

    /// High-speed GPU-resident fused single-submission preview path (reusing workspace & baked LUTs).
    #[allow(clippy::too_many_arguments)]
    pub fn render_preview_cached(
        &self,
        img: &DecodedImage,
        image_id: u64,
        doc: &EditDocument,
        global_input_meter_gain: Option<f32>,
        sensor_auto_gain_override: Option<f32>,
        full_short_side_override: Option<f32>,
        target_output_short_px: Option<u32>,
    ) -> Result<RenderOutput, GpuError> {
        self.render_preview_cached_inner(
            img,
            image_id,
            doc,
            global_input_meter_gain,
            sensor_auto_gain_override,
            full_short_side_override,
            target_output_short_px,
            None,
            2,
            false,
            None,
            None,
            None,
            false,
        )
    }

    /// Lightweight single-submission preview path for live camera sub-preview streaming.
    /// Uses `quality_level = 0` (fast scattering pyramid) and skips multi-pass GPU->CPU
    /// texture activation readbacks that would otherwise stall every frame to 2-3 fps.
    #[allow(clippy::too_many_arguments)]
    pub fn render_preview_cached_fast_stream(
        &self,
        img: &DecodedImage,
        image_id: u64,
        doc: &EditDocument,
        global_input_meter_gain: Option<f32>,
        sensor_auto_gain_override: Option<f32>,
        full_short_side_override: Option<f32>,
        target_output_short_px: Option<u32>,
    ) -> Result<RenderOutput, GpuError> {
        self.render_preview_cached_inner(
            img,
            image_id,
            doc,
            global_input_meter_gain,
            sensor_auto_gain_override,
            full_short_side_override,
            target_output_short_px,
            None,
            0,
            false,
            None,
            None,
            None,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_preview_cached_inner(
        &self,
        img: &DecodedImage,
        image_id: u64,
        doc: &EditDocument,
        global_input_meter_gain: Option<f32>,
        sensor_auto_gain_override: Option<f32>,
        full_short_side_override: Option<f32>,
        target_output_short_px: Option<u32>,
        sensor_override: Option<SensorOverride>,
        quality_level: u8,
        bypass_imaging: bool,
        precomputed_act: Option<(std::sync::Arc<CachedActivationMaps>, [f32; 4])>,
        precomputed_scatter: Option<(std::sync::Arc<CachedGlobalScatterField>, [f32; 4], f32)>,
        scene_dr_override: Option<SceneDynamicRangeStats>,
        skip_activation: bool,
    ) -> Result<RenderOutput, GpuError> {
        if self.is_faulted() {
            return Err(GpuError::DeviceError("GPU device previously faulted".into()));
        }
        let orig_w = img.width.max(1);
        let orig_h = img.height.max(1);
        let doc_has_scatter = doc.layers.iter().any(|l| {
            l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.scattering > 1e-4)
        });
        let safe_work_px = self.safe_preview_work_px(doc, bypass_imaging);
        let clamped_img;
        let (img, image_id) = if (orig_w as usize) * (orig_h as usize) > safe_work_px {
            let s = (safe_work_px as f64 / ((orig_w as f64) * (orig_h as f64))).sqrt();
            let nw = ((orig_w as f64 * s).floor() as u32).max(64);
            let nh = ((orig_h as f64 * s).floor() as u32).max(64);
            clamped_img = resample_decoded_subrect(img, 0.0, 0.0, 1.0, 1.0, nw, nh);
            let clamped_id =
                image_id.wrapping_mul(0x100000001b3) ^ ((nw as u64) << 32) ^ (nh as u64);
            (&clamped_img, clamped_id)
        } else {
            (img, image_id)
        };
        let w = img.width.max(1);
        let h = img.height.max(1);
        let input_meter_gain =
            global_input_meter_gain.unwrap_or_else(|| compute_input_meter_gain(img, doc));
        let full_short_side = match full_short_side_override {
            Some(fs) if w != orig_w || h != orig_h => fs * (w as f32 / orig_w as f32),
            Some(fs) => fs,
            None => w.min(h) as f32,
        };

        let visible_chromo_count = if bypass_imaging {
            0
        } else {
            doc.layers
                .iter()
                .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
                .count()
        };
        let reflect_count = if bypass_imaging {
            0
        } else {
            doc.layers
                .iter()
                .filter(|l| l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.reflection > 1e-4))
                .count()
        };

        let (ow, oh, eff_crop, roi_xform, full_dims) = if let Some(ov) = sensor_override {
            (ov.out_w, ov.out_h, ov.crop_rect, ov.roi_xform, ov.full_dims)
        } else {
            let (q_turns, _) = doc.print.effective_rotation();
            let (rot_w, rot_h) = if q_turns & 1 == 1 { (h, w) } else { (w, h) };
            let res_scale = doc.print.resolution_scale.clamp(0.1, 2.0);
            let (cl, ct, cw, ch_crop) = doc.print.effective_crop();
            let mut base_ow = ((rot_w as f32 * cw * res_scale).round() as u32).max(1);
            let mut base_oh = ((rot_h as f32 * ch_crop * res_scale).round() as u32).max(1);
            if let Some(target_short) = target_output_short_px {
                let target_short = target_short.clamp(64, 2400) as f32;
                let cur_short = (base_ow.min(base_oh) as f32).max(1.0);
                let capped_short = target_short.min(cur_short);
                if (capped_short - cur_short).abs() > 1.5 {
                    let s = capped_short / cur_short;
                    base_ow = ((base_ow as f32 * s).round() as u32).max(1);
                    base_oh = ((base_oh as f32 * s).round() as u32).max(1);
                }
            }
            (
                base_ow,
                base_oh,
                [cl, ct, cw, ch_crop],
                [0.0, 0.0, 1.0, 1.0],
                [0.0, 0.0, 0.0, 0.0],
            )
        };

        let resolved_act = if bypass_imaging || skip_activation {
            None
        } else if precomputed_act.is_some() {
            precomputed_act
        } else {
            self.compute_or_get_activation_at_res(img, image_id, doc, input_meter_gain, quality_level == 0)
                .map(|m| (m, [0.0, 0.0, 1.0, 1.0]))
        };

        let mut cache = self.preview_cache.lock().unwrap();
        cache.ensure_src_buf(&self.device, &self.queue, image_id, w, h, &img.linear_rec2020);
        cache.ensure_work_buffers(&self.device, w, h, visible_chromo_count, reflect_count);
        cache.ensure_scatter_pool(&self.device, w, h, doc_has_scatter, doc_has_scatter && !bypass_imaging);
        cache.ensure_out_buffers(&self.device, ow, oh);

        let hue_frame_ts = cache.begin_hue_lut_frame();
        let mut hue_keys = Vec::with_capacity(visible_chromo_count);
        if !bypass_imaging {
            for layer in &doc.layers {
                if layer.visible {
                    if let LayerKind::Chromogenic(ch) = &layer.kind {
                        hue_keys.push(cache.get_or_bake_hue_lut(
                            &self.device,
                            ch.output_softness,
                            hue_frame_ts,
                        ));
                    }
                }
            }
        }

        let (custom_dist_buf, dist_center, dist_tan) = if let Some(d) = &img.distortion {
            let buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("preview_dist_lut"),
                    contents: bytemuck::cast_slice(&d.radial_scale_lut),
                    usage: wgpu::BufferUsages::STORAGE,
                });
            (Some(buf), d.center, d.tangential)
        } else {
            (None, [0.5, 0.5], [0.0, 0.0])
        };

        // Round 174: Interactive preview renders to Flutter's unmanaged sRGB RGBA8 canvas;
        // keep preview display gamut fixed at sRGB (0.0) while export paths use
        // `doc.print.output_color_space` with matching embedded ICC profiles.
        let cs_id = 0.0_f32;
        let (q_turns, fine_deg) = doc.print.effective_rotation();
        let rot_rad = fine_deg.to_radians();

        let gpu_scene_avg_target_y = if sensor_auto_gain_override.is_none()
            && doc.print.auto_exposure_mode == AutoExposureMode::SceneAverage
        {
            if doc.input.auto_exposure_mode == InputMeteringMode::SceneAverage {
                0.184
            } else {
                cache.get_or_compute_orig_meter_y(image_id, img)
            }
        } else {
            0.0
        };
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("fast_preview_enc"),
            });
        let c = &*cache;
        let dist_buf: &wgpu::Buffer = custom_dist_buf.as_ref().unwrap_or(&c.default_dist_buf);
        let hue_bufs: Vec<&wgpu::Buffer> =
            hue_keys.iter().map(|k| &c.hue_lut_cache[k].1).collect();
        let scene_dr =
            scene_dr_override.unwrap_or_else(|| compute_scene_dr_stats(img, doc, input_meter_gain));
        self.encode_spectral_passes(
            &mut enc,
            c.cached_src_buf.as_ref().unwrap(),
            c.work_rgb_buf.as_ref().unwrap(),
            c.guide_a_buf.as_ref().unwrap(),
            c.guide_b_buf.as_ref().unwrap(),
            c.beam_buf.as_ref().unwrap(),
            c.aux_spec_buf.as_ref().unwrap(),
            c.emitted_buf.as_ref().unwrap(),
            c.zero_scalar_buf.as_ref().unwrap(),
            &c.dummy_spec_param,
            &c.dummy_curve_buf,
            &c.chromo_latent_bufs[..visible_chromo_count],
            &c.raw_d_bufs[..visible_chromo_count],
            &c.diffused_b_bufs[..visible_chromo_count],
            &c.pending_up_bufs[..reflect_count],
            &c.pending_down_bufs[..reflect_count],
            &hue_bufs,
            w,
            h,
            doc,
            full_short_side,
            input_meter_gain,
            scene_dr,
            quality_level,
            bypass_imaging,
            resolved_act.as_ref().map(|(m, rect)| (m.as_ref(), *rect)),
            None,
            c.scatter_pool.as_ref(),
            precomputed_scatter.as_ref().map(|(field, rect, halo_px)| {
                let scaled_halo = if w != orig_w || h != orig_h {
                    halo_px * (w as f32 / orig_w as f32)
                } else {
                    *halo_px
                };
                ScatterRegionContext {
                    global_field: field.as_ref(),
                    region_rect: *rect,
                    available_halo_px: scaled_halo,
                }
            }),
            false,
        );

        let mut use_gpu_scene_avg = false;
        let auto_gain = if let Some(ov_gain) = sensor_auto_gain_override {
            ov_gain
        } else {
            match doc.print.auto_exposure_mode {
                AutoExposureMode::FollowRestore => 1.0,
                AutoExposureMode::SceneAverage => {
                    let reduce_u = make_uniform_buf(
                        &self.device,
                        "preview_reduce_u",
                        &SensorUniforms {
                            dims: [w as f32, h as f32, w as f32, h as f32],
                            exposure_dr: [1.0, 11.0, 1.0, 0.0],
                            crop_rect: [0.0, 0.0, 1.0, 1.0],
                            geom_cs: [0.0, 0.0, 0.0, 0.0],
                            dist_info: [0.5, 0.5, 0.0, 0.0],
                            roi_xform: [0.0, 0.0, 1.0, 1.0],
                            full_dims: [0.0, 0.0, 0.0, 0.0],
                        },
                    );
                    let bg_reduce = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("preview_bg_luma_reduce"),
                        layout: &self.bgl_sensor,
                        entries: &[
                            entry_buf(0, &reduce_u),
                            entry_buf(1, c.emitted_buf.as_ref().unwrap()),
                            entry_buf(2, dist_buf),
                            entry_buf(3, &c.luma_partial_buf),
                            entry_buf(4, &c.luma_hist_buf),
                            entry_buf(5, &c.dummy_rgba16_buf),
                        ],
                    });
                    {
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_pipeline(&self.pipe_luma_hist_reduce);
                        pass.set_bind_group(0, &bg_reduce, &[]);
                        pass.dispatch_workgroups(64, 1, 1);
                    }
                    {
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_pipeline(&self.pipe_luma_reduce);
                        pass.set_bind_group(0, &bg_reduce, &[]);
                        pass.dispatch_workgroups(64, 1, 1);
                    }
                    use_gpu_scene_avg = true;
                    1.0
                }
            }
        };

        let total_gain = auto_gain * doc.print.exposure_ev.exp2();
        let eff_dr_stops = if bypass_imaging {
            12.0
        } else {
            doc.print.dynamic_range_stops.clamp(3.0, 32.0)
        };
        let sensor_u_buf = make_uniform_buf(
            &self.device,
            "preview_sensor_u",
            &SensorUniforms {
                dims: [w as f32, h as f32, ow as f32, oh as f32],
                exposure_dr: [
                    total_gain,
                    eff_dr_stops,
                    doc.print.resolution_scale.clamp(0.1, 2.0),
                    rot_rad,
                ],
                crop_rect: eff_crop,
                geom_cs: [
                    doc.print.distortion_strength.clamp(0.0, 1.5),
                    cs_id,
                    q_turns as f32,
                    0.0, // preview skips HDR / rgba16 writes
                ],
                dist_info: [dist_center[0], dist_center[1], dist_tan[0], dist_tan[1]],
                roi_xform,
                full_dims: {
                    let eff_sw = if full_dims[0] > 0.5 { full_dims[0] } else { w as f32 };
                    let eff_sh = if full_dims[1] > 0.5 { full_dims[1] } else { h as f32 };
                    let dist_str = doc.print.distortion_strength.clamp(0.0, 1.5);
                    let zoom_in = img
                        .distortion
                        .as_ref()
                        .map(|d| d.compute_inscribe_zoom(eff_sw, eff_sh, dist_str))
                        .unwrap_or(1.0);
                    [
                        full_dims[0],
                        full_dims[1],
                        zoom_in,
                        if use_gpu_scene_avg { gpu_scene_avg_target_y } else { 0.0 },
                    ]
                },
            },
        );
        let bg_sensor = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("preview_bg_sensor"),
            layout: &self.bgl_sensor,
            entries: &[
                entry_buf(0, &sensor_u_buf),
                entry_buf(1, c.emitted_buf.as_ref().unwrap()),
                entry_buf(2, dist_buf),
                entry_buf(
                    3,
                    if use_gpu_scene_avg {
                        &c.luma_partial_buf
                    } else {
                        &c.dummy_hdr_buf
                    },
                ),
                entry_buf(4, c.out_rgba8_buf.as_ref().unwrap()),
                entry_buf(5, &c.dummy_rgba16_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_sensor);
            pass.set_bind_group(0, &bg_sensor, &[]);
            pass.dispatch_workgroups(ow.div_ceil(8), oh.div_ceil(8), 1);
        }
        let rb_bytes = (ow as usize) * (oh as usize) * 4;
        enc.copy_buffer_to_buffer(
            c.out_rgba8_buf.as_ref().unwrap(),
            0,
            c.rb_rgba8_buf.as_ref().unwrap(),
            0,
            rb_bytes as u64,
        );
        self.queue.submit(Some(enc.finish()));

        let rgba8: Vec<u8> = readback_vec_prefix(
            &self.device,
            c.rb_rgba8_buf.as_ref().unwrap(),
            rb_bytes,
        )?;
        if self.is_faulted() {
            return Err(GpuError::DeviceError("GPU uncaptured error during preview render".into()));
        }
        Ok(RenderOutput {
            width: ow,
            height: oh,
            rgba8,
            rgba16: None,
            hdr_linear_rec2020: None,
            gain_map_grid: None,
        })
    }

    /// Renders either the full-frame viewport preview (unzoomed) or a high-detail cropped ROI at
    /// physical viewport short-edge resolution from `full_img` (or `base_preview`).
    #[allow(clippy::too_many_arguments)]
    pub fn render_viewport_roi(
        &self,
        base_preview: &DecodedImage,
        base_id: u64,
        full_img: Option<&DecodedImage>,
        doc: &EditDocument,
        spec: &ViewportRoiSpec,
        global_input_meter_gain: f32,
        scene_avg_gain_override: Option<f32>,
    ) -> Result<RenderOutput, GpuError> {
        self.render_viewport_roi_inner(
            base_preview,
            base_id,
            full_img,
            doc,
            spec,
            global_input_meter_gain,
            scene_avg_gain_override,
            false,
        )
    }

    /// Renders a viewport / zoomed ROI in imaging-bypass mode (Restore -> Print passthrough).
    #[allow(clippy::too_many_arguments)]
    pub fn render_bypass_viewport_roi(
        &self,
        base_preview: &DecodedImage,
        base_id: u64,
        full_img: Option<&DecodedImage>,
        doc: &EditDocument,
        spec: &ViewportRoiSpec,
        global_input_meter_gain: f32,
        scene_avg_gain_override: Option<f32>,
    ) -> Result<RenderOutput, GpuError> {
        self.render_viewport_roi_inner(
            base_preview,
            base_id,
            full_img,
            doc,
            spec,
            global_input_meter_gain,
            scene_avg_gain_override,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_viewport_roi_inner(
        &self,
        base_preview: &DecodedImage,
        base_id: u64,
        full_img: Option<&DecodedImage>,
        doc: &EditDocument,
        spec: &ViewportRoiSpec,
        global_input_meter_gain: f32,
        scene_avg_gain_override: Option<f32>,
        bypass_imaging: bool,
    ) -> Result<RenderOutput, GpuError> {
        let roi_l = spec.roi_left.clamp(0.0, 0.99);
        let roi_t = spec.roi_top.clamp(0.0, 0.99);
        let roi_w = spec.roi_w.clamp(0.01, 1.0 - roi_l);
        let roi_h = spec.roi_h.clamp(0.01, 1.0 - roi_t);
        let q_level = spec.quality_level.min(2);
        let safe_gpu_px = self.safe_preview_work_px(doc, bypass_imaging);
        let work_px_cap = if spec.max_work_px == 0 {
            1_500_000_usize
        } else {
            (spec.max_work_px as usize).clamp(80_000, 3_600_000)
        }
        .min(safe_gpu_px);
        if !spec.is_zoomed || (roi_w >= 0.98 && roi_h >= 0.98) {
            let base_short = base_preview.width.min(base_preview.height);
            let base_px = (base_preview.width.max(1) as usize) * (base_preview.height.max(1) as usize);
            let use_full_for_fullscreen = full_img
                .map(|f| {
                    spec.viewport_short_px > base_short.saturating_add(16)
                        && work_px_cap > base_px
                        && f.width.min(f.height) > base_short
                })
                .unwrap_or(false);
            let src = if use_full_for_fullscreen {
                full_img.unwrap()
            } else {
                base_preview
            };
            let src_id = if use_full_for_fullscreen {
                base_id ^ 0x4655_4C4C_0000_0001_u64
            } else {
                base_id
            };
            let bw = src.width.max(1);
            let bh = src.height.max(1);
            let src_px = (bw as usize) * (bh as usize);
            if src_px > work_px_cap {
                let s = (work_px_cap as f32 / src_px as f32).sqrt();
                let work_w = ((bw as f32 * s).floor() as u32).max(64).min(bw);
                let work_h = ((bh as f32 * s).floor() as u32).max(64).min(bh);
                let mut scaled_key: u64 = 0x517cc1b727220a95_u64;
                for v in [src_id, work_w as u64, work_h as u64] {
                    scaled_key ^= v;
                    scaled_key = scaled_key.wrapping_mul(0x100000001b3);
                }
                scaled_key = (scaled_key & !(1_u64 << 63)) | (1_u64 << 62);
                let scaled_img = {
                    let cache = self.preview_cache.lock().unwrap();
                    if cache.last_scaled_key == scaled_key {
                        cache.last_scaled_img.clone()
                    } else {
                        None
                    }
                }
                .unwrap_or_else(|| {
                    let res = resample_decoded_subrect(src, 0.0, 0.0, 1.0, 1.0, work_w, work_h);
                    let mut cache = self.preview_cache.lock().unwrap();
                    cache.last_scaled_key = scaled_key;
                    cache.last_scaled_img = Some(res.clone());
                    res
                });
                let full_act = if bypass_imaging {
                    None
                } else {
                    self.compute_or_get_activation_at_res(
                        base_preview,
                        base_id,
                        doc,
                        global_input_meter_gain,
                        q_level == 0,
                    )
                    .map(|m| (m, [0.0, 0.0, 1.0, 1.0]))
                };
                return self.render_preview_cached_inner(
                    &scaled_img,
                    scaled_key,
                    doc,
                    Some(global_input_meter_gain),
                    scene_avg_gain_override,
                    None,
                    Some(spec.viewport_short_px.clamp(240, 2400)),
                    None,
                    q_level,
                    bypass_imaging,
                    full_act,
                    None,
                    None,
                    false,
                );
            }
            return self.render_preview_cached_inner(
                src,
                src_id,
                doc,
                Some(global_input_meter_gain),
                scene_avg_gain_override,
                None,
                Some(spec.viewport_short_px.clamp(240, 2400)),
                None,
                q_level,
                bypass_imaging,
                None,
                None,
                None,
                false,
            );
        }

        let src = full_img.unwrap_or(base_preview);
        let (cl, ct, cw, ch_crop) = doc.print.effective_crop();
        let (q_turns, fine_deg) = doc.print.effective_rotation();
        let rot_rad = fine_deg.to_radians();
        let cs_r = rot_rad.cos();
        let sn_r = rot_rad.sin();
        let sw_full = src.width.max(1) as f32;
        let sh_full = src.height.max(1) as f32;
        let (rot_w, rot_h) = if q_turns & 1 == 1 {
            (sh_full, sw_full)
        } else {
            (sw_full, sh_full)
        };
        let aspect = rot_w / rot_h.max(1.0);
        let eff_crop = [cl + roi_l * cw, ct + roi_t * ch_crop, roi_w * cw, roi_h * ch_crop];
        let dist_strength = doc.print.distortion_strength.clamp(0.0, 1.5);

        let mut min_sx = 1.0_f32;
        let mut min_sy = 1.0_f32;
        let mut max_sx = 0.0_f32;
        let mut max_sy = 0.0_f32;
        for gy in 0..=6 {
            let v = gy as f32 / 6.0;
            for gx in 0..=6 {
                let u = gx as f32 / 6.0;
                let cu = eff_crop[0] + u * eff_crop[2];
                let cv = eff_crop[1] + v * eff_crop[3];
                let (ou, ov) = if rot_rad.abs() > 1e-6 {
                    let px = (cu - 0.5) * aspect;
                    let py = cv - 0.5;
                    let rpx = px * cs_r + py * sn_r;
                    let rpy = -px * sn_r + py * cs_r;
                    (rpx / aspect + 0.5, rpy + 0.5)
                } else {
                    (cu, cv)
                };
                let (bu, bv) = match q_turns & 3 {
                    1 => (ov, 1.0 - ou),
                    2 => (1.0 - ou, 1.0 - ov),
                    3 => (1.0 - ov, ou),
                    _ => (ou, ov),
                };
                let (su, sv) = eval_distortion_uv_cpu(
                    [bu, bv],
                    src.width,
                    src.height,
                    src.distortion.as_ref(),
                    dist_strength,
                );
                min_sx = min_sx.min(su);
                min_sy = min_sy.min(sv);
                max_sx = max_sx.max(su);
                max_sy = max_sy.max(sv);
            }
        }
        min_sx = min_sx.clamp(0.0, 0.99);
        min_sy = min_sy.clamp(0.0, 0.99);
        max_sx = max_sx.clamp(min_sx + 0.01, 1.0);
        max_sy = max_sy.clamp(min_sy + 0.01, 1.0);

        let max_scatter = doc
            .layers
            .iter()
            .filter(|l| l.visible)
            .filter_map(|l| match &l.kind {
                LayerKind::Filter(fl) => Some(fl.scattering.clamp(0.0, 1.0)),
                LayerKind::Chromogenic(_) => None,
            })
            .fold(0.0_f32, f32::max);
        let min_halo = 0.012_f32;
        let span_min = (max_sx - min_sx).min(max_sy - min_sy).max(0.01);
        let halo_norm = if max_scatter <= 1e-4 {
            min_halo
        } else {
            (0.018 + max_scatter * 0.075)
                .min((span_min * 0.65).max(0.024))
                .clamp(min_halo.max(0.018), 0.12)
        };
        let mut sub_x0 = (min_sx - halo_norm).clamp(0.0, 0.98);
        let mut sub_y0 = (min_sy - halo_norm).clamp(0.0, 0.98);
        let sub_x1 = (max_sx + halo_norm).clamp(sub_x0 + 0.02, 1.0);
        let sub_y1 = (max_sy + halo_norm).clamp(sub_y0 + 0.02, 1.0);
        let mut sub_w = (sub_x1 - sub_x0).max(0.02);
        let mut sub_h = (sub_y1 - sub_y0).max(0.02);

        let vis_aspect = ((rot_w * eff_crop[2]) / (rot_h * eff_crop[3]).max(1e-5)).max(0.05);
        let native_vis_w = ((max_sx - min_sx) * sw_full).max(16.0);
        let native_vis_h = ((max_sy - min_sy) * sh_full).max(16.0);
        let native_vis_short = native_vis_w.min(native_vis_h);
        let static_zoom_detail = spec.viewport_short_px >= 900;
        let max_work_px = if static_zoom_detail {
            work_px_cap.max(3_600_000_usize)
        } else {
            work_px_cap
        }
        .min(safe_gpu_px);
        let target_short = (spec.viewport_short_px.clamp(240, 2200) as f32)
            .min((native_vis_short * 1.15).max(240.0));
        let (mut ow, mut oh) = if vis_aspect >= 1.0 {
            ((target_short * vis_aspect).round() as u32, target_short.round() as u32)
        } else {
            (target_short.round() as u32, (target_short / vis_aspect).round() as u32)
        };
        ow = ow.max(64);
        oh = oh.max(64);
        let max_out_px = max_work_px.min(3_200_000_usize);
        if (ow as usize) * (oh as usize) > max_out_px {
            let s = (max_out_px as f32 / ((ow as f32) * (oh as f32))).sqrt();
            ow = ((ow as f32 * s).floor() as u32).max(64);
            oh = ((oh as f32 * s).floor() as u32).max(64);
        }

        let rot_roi_w = if q_turns & 1 == 1 { oh } else { ow } as f32;
        let rot_roi_h = if q_turns & 1 == 1 { ow } else { oh } as f32;
        let span_x = (max_sx - min_sx).max(0.01);
        let span_y = (max_sy - min_sy).max(0.01);
        let desired_ww = (rot_roi_w * (sub_w / span_x)).round();
        let desired_wh = (rot_roi_h * (sub_h / span_y)).round();
        let native_ww = (sub_w * sw_full).round().max(32.0);
        let native_wh = (sub_h * sh_full).round().max(32.0);
        let mut work_w = desired_ww.min(native_ww).max(64.0) as u32;
        let mut work_h = desired_wh.min(native_wh).max(64.0) as u32;
        if (work_w as usize) * (work_h as usize) > max_work_px {
            let s = (max_work_px as f32 / ((work_w as f32) * (work_h as f32))).sqrt();
            work_w = ((work_w as f32 * s).floor() as u32).max(64);
            work_h = ((work_h as f32 * s).floor() as u32).max(64);
        }

        // At >=1:1 zoom (native ROI pixels fit inside work budget), slice exact integer pixels
        // directly from `src` with zero bilinear softening so max-zoom detail matches export.
        let mut exact_crop_rect: Option<(u32, u32, u32, u32)> = None;
        if (work_w as f32) >= native_ww - 0.5 && (work_h as f32) >= native_wh - 0.5 && src.width > 1 && src.height > 1 {
            let sw_u = src.width;
            let sh_u = src.height;
            let ix0 = ((sub_x0 * (sw_u - 1) as f32).floor() as i32).clamp(0, (sw_u - 2) as i32) as u32;
            let iy0 = ((sub_y0 * (sh_u - 1) as f32).floor() as i32).clamp(0, (sh_u - 2) as i32) as u32;
            let ix1 = (((sub_x0 + sub_w) * (sw_u - 1) as f32).ceil() as i32 + 1).clamp((ix0 + 2) as i32, sw_u as i32) as u32;
            let iy1 = (((sub_y0 + sub_h) * (sh_u - 1) as f32).ceil() as i32 + 1).clamp((iy0 + 2) as i32, sh_u as i32) as u32;
            let cw = ix1 - ix0;
            let ch = iy1 - iy0;
            if (cw as usize) * (ch as usize) <= max_work_px {
                work_w = cw;
                work_h = ch;
                sub_x0 = ix0 as f32 / (sw_u - 1) as f32;
                sub_y0 = iy0 as f32 / (sh_u - 1) as f32;
                sub_w = (cw - 1) as f32 / (sw_u - 1) as f32;
                sub_h = (ch - 1) as f32 / (sh_u - 1) as f32;
                exact_crop_rect = Some((ix0, iy0, cw, ch));
            }
        }

        // Cache cropped ROI DecodedImage so slider drags while zoomed stay zero-resample!
        let mut roi_key: u64 = 0xcbf29ce484222325_u64;
        for v in [
            base_id,
            if full_img.is_some() { 1 } else { 0 },
            if exact_crop_rect.is_some() { 1 } else { 0 },
            sub_x0.to_bits() as u64,
            sub_y0.to_bits() as u64,
            sub_w.to_bits() as u64,
            sub_h.to_bits() as u64,
            work_w as u64,
            work_h as u64,
        ] {
            roi_key ^= v;
            roi_key = roi_key.wrapping_mul(0x100000001b3);
        }
        roi_key |= 1_u64 << 63; // keep non-zero and disjoint from preview_gen_id

        let build_crop = || -> DecodedImage {
            if let Some((ix0, iy0, cw, ch)) = exact_crop_rect {
                crop_decoded_exact(src, ix0, iy0, cw, ch)
            } else {
                resample_decoded_subrect(src, sub_x0, sub_y0, sub_w, sub_h, work_w, work_h)
            }
        };

        let cropped = {
            let mut cache = self.preview_cache.lock().unwrap();
            if cache.last_roi_key == roi_key {
                if let Some(cached) = &cache.last_roi_img {
                    cached.clone()
                } else {
                    let res = build_crop();
                    cache.last_roi_key = roi_key;
                    cache.last_roi_img = Some(res.clone());
                    res
                }
            } else {
                drop(cache);
                let res = build_crop();
                let mut cache = self.preview_cache.lock().unwrap();
                cache.last_roi_key = roi_key;
                cache.last_roi_img = Some(res.clone());
                res
            }
        };

        let eq_full_sw = work_w as f32 / sub_w;
        let eq_full_sh = work_h as f32 / sub_h;
        let equiv_full_short_side = eq_full_sw.min(eq_full_sh);
        let full_scene_dr = compute_scene_dr_stats(base_preview, doc, global_input_meter_gain);
        let global_scatter = if bypass_imaging || max_scatter <= 1e-4 {
            None
        } else {
            self.compute_or_get_global_scatter_field(
                base_preview,
                base_id,
                doc,
                global_input_meter_gain,
                full_scene_dr,
            )
        };
        let roi_halo_px = halo_norm * equiv_full_short_side;
        let global_act = if bypass_imaging {
            None
        } else {
            self.compute_or_get_activation_at_res(
                base_preview,
                base_id,
                doc,
                global_input_meter_gain,
                q_level == 0,
            )
            .map(|m| (m, [sub_x0, sub_y0, sub_w, sub_h]))
        };

        self.render_preview_cached_inner(
            &cropped,
            roi_key,
            doc,
            Some(global_input_meter_gain),
            scene_avg_gain_override,
            Some(equiv_full_short_side),
            None,
            Some(SensorOverride {
                out_w: ow,
                out_h: oh,
                crop_rect: eff_crop,
                roi_xform: [sub_x0, sub_y0, sub_w, sub_h],
                full_dims: [eq_full_sw, eq_full_sh, 0.0, 0.0],
            }),
            q_level,
            bypass_imaging,
            global_act,
            global_scatter.map(|f| (f, [sub_x0, sub_y0, sub_w, sub_h], roi_halo_px)),
            Some(full_scene_dr),
            false,
        )
    }

    fn prebake_spectral_params(
        &self,
        doc: &EditDocument,
        bypass_imaging: bool,
        scene_dr: SceneDynamicRangeStats,
    ) -> PrebakedSpectralParams {
        const LOG2_MID_GREY: f32 = -2.4422223; // log2(0.184)
        let identity_luma_curve = photon_core::schema::Curve1D::linear_exposure_identity();
        let luma_curve_ref = if bypass_imaging {
            &identity_luma_curve
        } else {
            &doc.input.luma_curve
        };
        let ev_low_base = scene_dr.log_p005_base - LOG2_MID_GREY;
        let ev_high_base = scene_dr.log_p999_base - LOG2_MID_GREY;
        let luma_curve_data = photon_core::raw_engineer::bake_restore_combined_ev_lut(
            doc.input.highlights,
            doc.input.shadows,
            ev_low_base,
            ev_high_base,
            doc.input.exposure_ev,
            luma_curve_ref,
        );
        let luma_curve_is_identity = false;
        let luma_curve_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("luma_curve_lut"),
                contents: bytemuck::cast_slice(&luma_curve_data),
                usage: wgpu::BufferUsages::STORAGE,
            });

        if bypass_imaging {
            return PrebakedSpectralParams {
                luma_curve_buf,
                luma_curve_is_identity,
                layer_resps: Vec::new(),
                filter_trans_bufs: Vec::new(),
                chromo_ref_energies: Vec::new(),
                curve_a_bufs: Vec::new(),
                curve_b_bufs: Vec::new(),
                fused_layer_resps_buf: None,
            };
        }

        let basis = spectral_basis();
        let n_layers = doc.layers.len();
        let mut layer_resps: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(n_layers);
        let mut filter_trans_bufs: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(n_layers);
        let mut chromo_ref_energies: Vec<f32> = Vec::new();
        let mut curve_a_bufs: Vec<wgpu::Buffer> = Vec::new();
        let mut curve_b_bufs: Vec<wgpu::Buffer> = Vec::new();
        let use_fused = can_use_fused_chromo_absorb(doc, bypass_imaging);
        let mut fused_resps_packed: Vec<f32> = Vec::new();

        for layer in &doc.layers {
            if !layer.visible {
                layer_resps.push(None);
                filter_trans_bufs.push(None);
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    let base_resp = evaluate_sources_base_response(&ch.sources);
                    let resp = evaluate_sources_response(&ch.sources);
                    if use_fused {
                        let abs = ch.absorption.clamp(0.0, 1.0);
                        for &r in &resp {
                            fused_resps_packed.push(r * abs);
                        }
                    }
                    let stray_w = evaluate_stray_light_weights(
                        &ch.sources,
                        &base_resp,
                        ch.stray_light_tolerance,
                    );
                    let mut resp_vis = [0.0_f32; NUM_BANDS];
                    for b in 0..NUM_BANDS {
                        resp_vis[b] = base_resp[b] * band_visual_visibility(b);
                    }
                    let ref_e: f32 =
                        (0..NUM_BANDS).map(|b| base_resp[b] * basis.d65[b]).sum::<f32>() * 0.5;
                    chromo_ref_energies.push(ref_e.max(1e-6));
                    let wl_probe = evaluate_single_wavelength_probe(&ch.sources);
                    let mut packed = [0.0_f32; NUM_BANDS * 4];
                    packed[..NUM_BANDS].copy_from_slice(&resp);
                    packed[NUM_BANDS..NUM_BANDS * 2].copy_from_slice(&stray_w);
                    packed[NUM_BANDS * 2..NUM_BANDS * 3].copy_from_slice(&resp_vis);
                    packed[NUM_BANDS * 3..].copy_from_slice(&wl_probe);
                    let buf = self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("chromo_resp"),
                            contents: bytemuck::cast_slice(&packed),
                            usage: wgpu::BufferUsages::STORAGE,
                        });
                    layer_resps.push(Some(buf));
                    filter_trans_bufs.push(None);

                    let eff_ca = ch.effective_curve_a();
                    let ca_data = bake_curve_lut(
                        &eff_ca,
                        CURVE_X_MIN,
                        CURVE_X_MAX,
                        CURVE_LUT_SAMPLES,
                        ExtrapolationMode::Tangent,
                    );
                    let eff_cb = ch.effective_curve_b();
                    let cb_data = bake_circular_hue_curve_lut(
                        &eff_cb,
                        CURVE_X_MIN,
                        CURVE_X_MAX,
                        CURVE_LUT_SAMPLES,
                    );
                    curve_a_bufs.push(self.device.create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("curve_a_lut"),
                            contents: bytemuck::cast_slice(&ca_data),
                            usage: wgpu::BufferUsages::STORAGE,
                        },
                    ));
                    curve_b_bufs.push(self.device.create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("curve_b_lut"),
                            contents: bytemuck::cast_slice(&cb_data),
                            usage: wgpu::BufferUsages::STORAGE,
                        },
                    ));
                }
                LayerKind::Filter(fl) => {
                    let trans = photon_core::curve::eval_filter_emphasis_transmission(&fl.filter_curve);
                    let buf = self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("filter_trans"),
                            contents: bytemuck::cast_slice(&trans),
                            usage: wgpu::BufferUsages::STORAGE,
                        });
                    layer_resps.push(None);
                    filter_trans_bufs.push(Some(buf));
                }
            }
        }

        let fused_layer_resps_buf = if use_fused && !fused_resps_packed.is_empty() {
            Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("fused_layer_resps"),
                contents: bytemuck::cast_slice(&fused_resps_packed),
                usage: wgpu::BufferUsages::STORAGE,
            }))
        } else {
            None
        };

        PrebakedSpectralParams {
            luma_curve_buf,
            luma_curve_is_identity,
            layer_resps,
            filter_trans_bufs,
            chromo_ref_energies,
            curve_a_bufs,
            curve_b_bufs,
            fused_layer_resps_buf,
        }
    }

    fn render_emitted_tiled(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        tile_size: u32,
        tile_halo: u32,
        input_meter_gain: f32,
    ) -> Result<Vec<[f32; 4]>, GpuError> {
        let w = img.width;
        let h = img.height;
        let mut full_emitted = vec![[0.0_f32, 0.0, 0.0, 1.0]; (w as usize) * (h as usize)];
        if w == 0 || h == 0 {
            return Ok(full_emitted);
        }

        let has_active_tex = doc.layers.iter().any(|l| {
            l.visible
                && matches!(&l.kind, LayerKind::Chromogenic(ch) if ch.has_active_texture_activation())
        });
        let act_maps: Option<std::sync::Arc<CachedActivationMaps>> = if has_active_tex {
            let _gpu_slot = photon_core::acquire_export_gpu_slot();
            self.compute_or_get_activation_at_res(img, 0, doc, input_meter_gain, false)
        } else {
            None
        };

        // Balance tile grid evenly so edge tiles are never narrow slivers with disproportionately large halos.
        let eff_tile_size = tile_size.max(64);
        let nx = w.div_ceil(eff_tile_size).max(1);
        let ny = h.div_ceil(eff_tile_size).max(1);
        let step_x = w.div_ceil(nx).max(1);
        let step_y = h.div_ceil(ny).max(1);

        #[derive(Clone, Copy)]
        struct TileSpec {
            tx: u32,
            ty: u32,
            tile_w: u32,
            tile_h: u32,
            rx0: u32,
            ry0: u32,
            rw: u32,
            rh: u32,
        }

        let mut tiles: Vec<TileSpec> = Vec::with_capacity((nx * ny) as usize);
        let mut max_rw = 1_u32;
        let mut max_rh = 1_u32;
        let mut ty = 0_u32;
        while ty < h {
            let tile_h = step_y.min(h - ty);
            let mut tx = 0_u32;
            while tx < w {
                let tile_w = step_x.min(w - tx);
                let rx0 = tx.saturating_sub(tile_halo);
                let ry0 = ty.saturating_sub(tile_halo);
                let rx1 = (tx + tile_w + tile_halo).min(w);
                let ry1 = (ty + tile_h + tile_halo).min(h);
                let rw = rx1 - rx0;
                let rh = ry1 - ry0;
                max_rw = max_rw.max(rw);
                max_rh = max_rh.max(rh);
                tiles.push(TileSpec {
                    tx,
                    ty,
                    tile_w,
                    tile_h,
                    rx0,
                    ry0,
                    rw,
                    rh,
                });
                tx += step_x;
            }
            ty += step_y;
        }

        // Pre-allocate ExportTileWorkspace + pre-baked LUTs + scattering pyramid pool ONCE for the
        // largest padded tile dimensions, plus ping-pong double staging buffers for CPU/GPU overlap.
        let max_px = (max_rw as usize) * (max_rh as usize);
        let max_spec_bytes = (max_px * 16 * 4).max(64);
        let max_vec4_bytes = (max_px * 16).max(16);
        let max_vec2_bytes = (max_px * 8).max(16);
        let max_scalar_bytes = (max_px * 4).max(16);

        let android_no_pingpong = cfg!(target_os = "android")
            && (photon_core::is_background_throttled() || photon_core::is_ui_yield_mode());
        let slot1_vec4_bytes = if android_no_pingpong {
            16_u64
        } else {
            max_vec4_bytes as u64
        };
        let ws_src_bufs = [
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_src_rgb_0"),
                size: max_vec4_bytes as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_src_rgb_1"),
                size: slot1_vec4_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        ];
        let ws_work_rgb_buf = make_rw_buffer(&self.device, "ws_work_rgb", max_vec4_bytes);
        let ws_guide_a_buf = make_rw_buffer(&self.device, "ws_guide_a", max_vec2_bytes);
        let ws_guide_b_buf = make_rw_buffer(&self.device, "ws_guide_b", max_vec2_bytes);
        let use_fused_fast = can_use_fused_chromo_absorb(doc, false);
        let ws_spec_alloc = if use_fused_fast { 64 } else { max_spec_bytes };
        let ws_beam_buf = make_rw_buffer(&self.device, "ws_beam_spec", ws_spec_alloc);
        let ws_aux_spec_buf = make_rw_buffer(&self.device, "ws_aux_spec", ws_spec_alloc);
        let ws_emitted_buf = make_rw_buffer(&self.device, "ws_emitted_rec2020", max_vec4_bytes);
        let ws_zero_scalar_buf = make_rw_buffer(&self.device, "ws_zero_scalar", max_scalar_bytes);
        let ws_dummy_spec_param =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("ws_dummy_spec_param"),
                    contents: bytemuck::cast_slice(&[1.0_f32; NUM_BANDS * 3]),
                    usage: wgpu::BufferUsages::STORAGE,
                });
        let ws_dummy_curve_buf =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("ws_dummy_curve"),
                    contents: bytemuck::cast_slice(&[0.0_f32; CURVE_LUT_SAMPLES]),
                    usage: wgpu::BufferUsages::STORAGE,
                });
        let ws_readbacks = [
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_emitted_readback_0"),
                size: max_vec4_bytes as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_emitted_readback_1"),
                size: slot1_vec4_bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        ];

        let mut ws_chromo_latent_bufs = Vec::new();
        let mut ws_raw_d_bufs = Vec::new();
        let mut ws_diffused_b_bufs = Vec::new();
        let mut ws_hue_lut_bufs = Vec::new();
        let mut ws_pending_up_bufs = Vec::new();
        let mut ws_pending_down_bufs = Vec::new();
        let mut has_any_scatter = false;

        for layer in &doc.layers {
            if !layer.visible {
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    ws_chromo_latent_bufs.push(make_rw_buffer(
                        &self.device,
                        "ws_chromo_latent",
                        max_scalar_bytes,
                    ));
                    ws_raw_d_bufs.push(make_rw_buffer(&self.device, "ws_raw_d", max_scalar_bytes));
                    ws_diffused_b_bufs.push(make_rw_buffer(
                        &self.device,
                        "ws_diffused_b",
                        max_scalar_bytes,
                    ));
                    let baked = bake_layer_hue_rec2020_lut(ch.output_softness);
                    ws_hue_lut_bufs.push(self.device.create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("ws_layer_hue_lut"),
                            contents: bytemuck::cast_slice(&baked),
                            usage: wgpu::BufferUsages::STORAGE,
                        },
                    ));
                }
                LayerKind::Filter(fl) => {
                    if fl.scattering > 1e-4 {
                        has_any_scatter = true;
                    }
                    if fl.reflection > 1e-4 {
                        ws_pending_up_bufs.push(make_rw_buffer(
                            &self.device,
                            "ws_pending_up",
                            max_spec_bytes,
                        ));
                        ws_pending_down_bufs.push(make_rw_buffer(
                            &self.device,
                            "ws_pending_down",
                            max_spec_bytes,
                        ));
                    }
                }
            }
        }
        let hue_refs: Vec<&wgpu::Buffer> = ws_hue_lut_bufs.iter().collect();
        let scene_dr = compute_scene_dr_stats(img, doc, input_meter_gain);
        let prebaked = self.prebake_spectral_params(doc, false, scene_dr);
        let scatter_pool = has_any_scatter.then(|| ScatterScratchPool::new(&self.device, max_rw, max_rh));
        let global_scatter = if has_any_scatter {
            self.compute_or_get_global_scatter_field(img, 0, doc, input_meter_gain, scene_dr)
        } else {
            None
        };
        let short_side = w.min(h) as f32;

        let mut src_vec4: Vec<[f32; 4]> = Vec::with_capacity(max_px);
        let pack_tile = |tile: &TileSpec, buf: &mut Vec<[f32; 4]>| {
            buf.clear();
            let wu = w as usize;
            let rwu = tile.rw as usize;
            for py in tile.ry0..(tile.ry0 + tile.rh) {
                let row_start = (py as usize) * wu + (tile.rx0 as usize);
                for &p in &img.linear_rec2020[row_start..row_start + rwu] {
                    buf.push([p[0], p[1], p[2], 1.0]);
                }
            }
        };

        let submit_tile = |slot: usize, tile: &TileSpec| -> std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>> {
            let px_count = (tile.rw as usize) * (tile.rh as usize);
            let tile_sub = [
                tile.rx0 as f32 / (w.max(1) as f32),
                tile.ry0 as f32 / (h.max(1) as f32),
                tile.rw as f32 / (w.max(1) as f32),
                tile.rh as f32 / (h.max(1) as f32),
            ];
            let mut enc = self.device.create_command_encoder(
                &wgpu::CommandEncoderDescriptor {
                    label: Some("spectral_tile_ws_enc"),
                },
            );
            self.encode_spectral_passes(
                &mut enc,
                &ws_src_bufs[slot],
                &ws_work_rgb_buf,
                &ws_guide_a_buf,
                &ws_guide_b_buf,
                &ws_beam_buf,
                &ws_aux_spec_buf,
                &ws_emitted_buf,
                &ws_zero_scalar_buf,
                &ws_dummy_spec_param,
                &ws_dummy_curve_buf,
                &ws_chromo_latent_bufs,
                &ws_raw_d_bufs,
                &ws_diffused_b_bufs,
                &ws_pending_up_bufs,
                &ws_pending_down_bufs,
                &hue_refs,
                tile.rw,
                tile.rh,
                doc,
                short_side,
                input_meter_gain,
                scene_dr,
                2,
                false,
                act_maps.as_deref().map(|m| (m, tile_sub)),
                Some(&prebaked),
                scatter_pool.as_ref(),
                global_scatter.as_deref().map(|field| ScatterRegionContext {
                    global_field: field,
                    region_rect: tile_sub,
                    available_halo_px: tile_halo as f32,
                }),
                photon_core::is_background_throttled()
                    || photon_core::is_ui_yield_mode()
                    || photon_core::has_subpreview_waiter(),
            );
            let copy_bytes = (px_count * 16) as u64;
            enc.copy_buffer_to_buffer(&ws_emitted_buf, 0, &ws_readbacks[slot], 0, copy_bytes);
            self.queue.submit(Some(enc.finish()));
            let (tx_done, rx_done) = std::sync::mpsc::channel();
            ws_readbacks[slot]
                .slice(..copy_bytes)
                .map_async(wgpu::MapMode::Read, move |res| {
                    let _ = tx_done.send(res);
                });
            rx_done
        };

        let drain_tile = |slot: usize,
                          tile: &TileSpec,
                          rx_done: std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
                          dst_full: &mut [[f32; 4]]|
         -> Result<(), GpuError> {
            let px_count = (tile.rw as usize) * (tile.rh as usize);
            let copy_bytes = (px_count * 16) as u64;
            self.device.poll(wgpu::Maintain::Wait);
            rx_done
                .recv()
                .ok()
                .and_then(|r| r.ok())
                .ok_or(GpuError::ReadbackFailed)?;
            {
                let data = ws_readbacks[slot].slice(..copy_bytes).get_mapped_range();
                let mapped: &[[f32; 4]] = bytemuck::cast_slice(&data);
                let off_x = (tile.tx - tile.rx0) as usize;
                let off_y = (tile.ty - tile.ry0) as usize;
                let rwu = tile.rw as usize;
                let wu = w as usize;
                let twu = tile.tile_w as usize;
                for dy in 0..(tile.tile_h as usize) {
                    let src_start = (off_y + dy) * rwu + off_x;
                    let dst_start = ((tile.ty as usize) + dy) * wu + (tile.tx as usize);
                    dst_full[dst_start..dst_start + twu]
                        .copy_from_slice(&mapped[src_start..src_start + twu]);
                }
            }
            ws_readbacks[slot].unmap();
            Ok(())
        };

        if android_no_pingpong {
            // Round 204: Avoid zero-gap ping-pong saturation on Android only when actively
            // yielding to UI/camera interaction; release the GPU slot between tiles.
            for (k, tile) in tiles.iter().enumerate() {
                pack_tile(tile, &mut src_vec4);
                {
                    let _gpu_slot = photon_core::acquire_export_gpu_slot();
                    self.queue
                        .write_buffer(&ws_src_bufs[0], 0, bytemuck::cast_slice(&src_vec4));
                    let rx = submit_tile(0, tile);
                    drain_tile(0, tile, rx, &mut full_emitted)?;
                }
                if k + 1 < tiles.len()
                    && (photon_core::is_background_throttled()
                        || photon_core::is_ui_yield_mode()
                        || photon_core::has_subpreview_waiter())
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        } else {
            // Prime tile 0, then overlap CPU packing + staging of tile k with GPU execution of tile k-1.
            pack_tile(&tiles[0], &mut src_vec4);
            let mut gpu_slot = photon_core::acquire_export_gpu_slot();
            self.queue
                .write_buffer(&ws_src_bufs[0], 0, bytemuck::cast_slice(&src_vec4));
            let mut pending = Some((0_usize, tiles[0], submit_tile(0, &tiles[0])));

            for k in 1..tiles.len() {
                let next_slot = k & 1;
                let next_tile = tiles[k];
                // CPU packs and stages tile k while GPU computes tile k-1!
                pack_tile(&next_tile, &mut src_vec4);
                self.queue
                    .write_buffer(&ws_src_bufs[next_slot], 0, bytemuck::cast_slice(&src_vec4));

                if let Some((prev_slot, prev_tile, prev_rx)) = pending.take() {
                    drain_tile(prev_slot, &prev_tile, prev_rx, &mut full_emitted)?;
                }
                drop(gpu_slot);
                if photon_core::has_subpreview_waiter() {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                } else if photon_core::is_ui_yield_mode() {
                    std::thread::yield_now();
                }
                gpu_slot = photon_core::acquire_export_gpu_slot();
                pending = Some((next_slot, next_tile, submit_tile(next_slot, &next_tile)));
            }

            if let Some((last_slot, last_tile, last_rx)) = pending.take() {
                drain_tile(last_slot, &last_tile, last_rx, &mut full_emitted)?;
            }
            drop(gpu_slot);
        }
        Ok(full_emitted)
    }

    /// Dispatches energy-conserving scale-invariant 5-octave progressive Gaussian pyramid optical scattering PSF.
    /// Round-99: Defines all 4 geometric octaves strictly as linear fractions of `short_side`
    /// (`0.72% / 1.44% / 2.88% / 5.76%` at `s = 1.0`) via dynamic pyramid base-level shifting (`2x..128x`),
    /// and seamlessly delegates coarse octaves exceeding tile/ROI halo margins to a precomputed
    /// low-res full-image global scatter field when provided.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_spectral_scattering(
        &self,
        enc: &mut wgpu::CommandEncoder,
        beam_buf: &wgpu::Buffer,
        aux_spec_buf: &wgpu::Buffer,
        dummy_spec_param: &wgpu::Buffer,
        w: u32,
        h: u32,
        scattering: f32,
        scattering_threshold: f32,
        scene_dr: SceneDynamicRangeStats,
        spec_norm_scale: f32,
        short_side: f32,
        quality_level: u8,
        scatter_pool: Option<&ScatterScratchPool>,
        region_ctx: Option<(ScatterRegionContext<'_>, usize)>,
        mut capture_octaves: Option<&mut Vec<(u32, u32, wgpu::Buffer)>>,
    ) {
        let s = scattering.clamp(0.0, 1.0);
        if s <= 1e-4 {
            return;
        }
        let owned_pool;
        let pool = match scatter_pool.filter(|p| p.can_fit(w, h)) {
            Some(p) => p,
            None => {
                owned_pool = ScatterScratchPool::new(&self.device, w, h);
                &owned_pool
            }
        };

        let full_bytes = (w as usize) * (h as usize) * 16 * 4;
        let fallback_tail;
        let tail_buf: &wgpu::Buffer = if (aux_spec_buf.size() as usize) >= full_bytes {
            aux_spec_buf
        } else {
            fallback_tail = make_rw_buffer(&self.device, "scatter_tail_fallback", full_bytes);
            &fallback_tail
        };
        enc.copy_buffer_to_buffer(beam_buf, 0, &pool.sharp_buf, 0, full_bytes as u64);

        let thresh_norm = scattering_threshold.clamp(0.0, 1.0);
        let use_thresh = thresh_norm > 1e-4;
        let (y_thresh_beam, thresh_param_buf): (f32, Option<wgpu::Buffer>) = if use_thresh {
            let log_t = scene_dr.log_p05 + thresh_norm * (scene_dr.log_p995 - scene_dr.log_p05);
            let yt = (log_t.exp2() * spec_norm_scale).max(1e-6);
            let knee = (yt * 0.75).max(1e-5 * spec_norm_scale);
            let mut param_vals = [0.0_f32; NUM_BANDS + 1];
            param_vals[..NUM_BANDS].copy_from_slice(&self.cie_y_cal_vals);
            param_vals[NUM_BANDS] = knee;
            let pbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("scatter_thresh_y_param"),
                contents: bytemuck::cast_slice(&param_vals),
                usage: wgpu::BufferUsages::STORAGE,
            });
            let u_ext = make_uniform_buf(
                &self.device,
                "scatter_extract_u",
                &LayerOpUniforms {
                    params: [w as f32, h as f32, yt, knee],
                },
            );
            let bg_ext = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_extract"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_ext),
                    entry_buf(1, &pbuf),
                    entry_buf(2, beam_buf),
                    entry_buf(3, tail_buf),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_spec_extract_scatter_src);
                pass.set_bind_group(0, &bg_ext, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
            }
            (yt, Some(pbuf))
        } else {
            (0.0, None)
        };

        // Round 173: Physically continuous 5-octave variance-tracked Gaussian PSF with anti-aliased progressive
        // Gaussian pyramid and Beer-Lambert ballistic attenuation. Starts at fine micro-scatter
        // (0.22% of short_side at s=1.0 -> 0.22%, 0.44%, 0.88%, 1.76%, 3.52%, 7.04%) so
        // single and multi-layer stacked scattering always spread continuously with zero layering.
        const NUM_OCTAVES: usize = 5;
        const MOFFAT_WEIGHTS: [f32; NUM_OCTAVES] = [0.28, 0.24, 0.20, 0.16, 0.12];
        let fast_interactive = quality_level == 0 && capture_octaves.is_none();
        let max_rad: f32 = if fast_interactive { 8.0 } else { 12.0 };

        let eff_short = short_side.max(64.0);
        let target_sigma0 = eff_short * (0.0028 + 0.0024 * s);
        let mut k_base: usize = 0;
        while k_base < (SCATTER_MAX_PYR_LEVELS - NUM_OCTAVES)
            && (target_sigma0 / (1_u32 << (k_base + 1)) as f32) > 3.2
        {
            k_base += 1;
        }
        if fast_interactive
            && k_base < (SCATTER_MAX_PYR_LEVELS - NUM_OCTAVES)
            && (w >> (k_base + 3)) >= 16
            && (h >> (k_base + 3)) >= 16
        {
            k_base += 1;
        }
        let sig_local = target_sigma0 / (1_u32 << (k_base + 1)) as f32;
        let target_var = sig_local * sig_local;
        let rad_mult = if fast_interactive { 2.0 } else { 2.8 };

        // Determine if a global low-res scatter field is available for this layer and how many
        // fine octaves safely fit inside the current tile/ROI halo margin.
        let global_layer_octs: Option<(&GlobalScatterLayerOctaves, [f32; 4])> =
            region_ctx.and_then(|(ctx, layer_idx)| {
                ctx.global_field
                    .per_layer
                    .get(layer_idx)
                    .and_then(|o| o.as_ref())
                    .filter(|g| !g.octaves.is_empty())
                    .map(|g| (g, ctx.region_rect))
            });

        let local_target_count: usize = if let Some((ctx, _)) = region_ctx {
            if global_layer_octs.is_some() {
                let mut cnt = 0_usize;
                for oct_i in 0..NUM_OCTAVES {
                    let oct_sigma_px = target_sigma0 * (1_u32 << oct_i) as f32;
                    let lvl_shift = k_base + 1 + oct_i;
                    let dim_ok = (w >> lvl_shift) >= 10 && (h >> lvl_shift) >= 10;
                    if dim_ok && oct_sigma_px * 2.8 <= ctx.available_halo_px {
                        cnt = oct_i + 1;
                    } else {
                        break;
                    }
                }
                cnt
            } else {
                NUM_OCTAVES
            }
        } else {
            NUM_OCTAVES
        };

        let max_build_levels = if local_target_count == 0 {
            0
        } else {
            (k_base + local_target_count).min(SCATTER_MAX_PYR_LEVELS)
        };

        let mut level_dims: Vec<(u32, u32)> = vec![(w, h)];
        let mut cw = w;
        let mut ch = h;
        let mut carried_var: f32 = 0.0;

        for lvl_idx in 0..max_build_levels {
            if cw <= 4 || ch <= 4 {
                break;
            }
            let nw = cw.div_ceil(2).max(1);
            let nh = ch.div_ceil(2).max(1);
            let lvl_bytes = (nw as usize) * (nh as usize) * 16 * 4;
            let dst = &pool.pyr_down[lvl_idx];
            let scratch = &pool.shared_scratch;
            // Anti-aliased progressive pyramid: once lvl_idx > k_base, downsample directly from
            // the already-blurred previous octave (`pyr_down[lvl_idx - 1]`).
            let src_ref: &wgpu::Buffer = if lvl_idx == 0 {
                if use_thresh { tail_buf } else { beam_buf }
            } else {
                &pool.pyr_down[lvl_idx - 1]
            };

            let u_down = make_uniform_buf(
                &self.device,
                "scatter_down_u",
                &LayerOpUniforms {
                    params: [cw as f32, ch as f32, nw as f32, nh as f32],
                },
            );
            let bg_down = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_down"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_down),
                    entry_buf(1, dummy_spec_param),
                    entry_buf(2, src_ref),
                    entry_buf(3, dst),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_spec_down);
                pass.set_bind_group(0, &bg_down, &[]);
                pass.dispatch_workgroups(nw.div_ceil(8), nh.div_ceil(8), 1);
            }

            // Track exact variance through 2x box downsampling (v' = v/4 + 0.25 in child pixel units)
            // so preview, zoomed ROI, and full-res export maintain strict linear scale invariance.
            carried_var = carried_var * 0.25 + 0.0625;

            if lvl_idx >= k_base {
                let need_var = (target_var - carried_var).max(0.0);
                if need_var > 0.01 {
                    let lvl_sig = need_var.sqrt().min(4.5);
                    let lvl_rad = (lvl_sig * rad_mult).ceil().clamp(1.0, max_rad);
                    let lvl_weights = build_gaussian_weights_lut(lvl_sig, lvl_rad as usize);
                    let lvl_w_buf = self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("scatter_gauss_weights_lvl"),
                            contents: bytemuck::cast_slice(&lvl_weights),
                            usage: wgpu::BufferUsages::STORAGE,
                        });
                    let u_blur = make_uniform_buf(
                        &self.device,
                        "scatter_oct_blur_u",
                        &LayerOpUniforms {
                            params: [nw as f32, nh as f32, lvl_rad, lvl_sig],
                        },
                    );
                    let bg_blur = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg_scatter_oct_blur"),
                        layout: &self.bgl_layer_op,
                        entries: &[
                            entry_buf(0, &u_blur),
                            entry_buf(1, &lvl_w_buf),
                            entry_buf(2, dst),
                            entry_buf(3, scratch),
                        ],
                    });
                    {
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_bind_group(0, &bg_blur, &[]);
                        pass.set_pipeline(&self.pipe_spec_blur_h);
                        pass.dispatch_workgroups(nw.div_ceil(8), nh.div_ceil(8), 1);
                    }
                    {
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_bind_group(0, &bg_blur, &[]);
                        pass.set_pipeline(&self.pipe_spec_blur_v);
                        pass.dispatch_workgroups(nw.div_ceil(8), nh.div_ceil(8), 1);
                    }
                    carried_var += lvl_sig * lvl_sig;
                }
                if let Some(cap_vec) = capture_octaves.as_deref_mut() {
                    let oct_buf = make_rw_buffer(&self.device, "global_scatter_oct", lvl_bytes);
                    enc.copy_buffer_to_buffer(dst, 0, &oct_buf, 0, lvl_bytes as u64);
                    cap_vec.push((nw, nh, oct_buf));
                }
            }

            level_dims.push((nw, nh));
            cw = nw;
            ch = nh;
        }

        let total_built = level_dims.len() - 1;
        let built_local = total_built.saturating_sub(k_base).min(NUM_OCTAVES);
        if built_local == 0 && global_layer_octs.is_none() {
            return;
        }

        let use_global_tail = global_layer_octs.is_some() && built_local < NUM_OCTAVES;

        // 1) Reconstruct locally computed fine octaves into `tail_buf`.
        if built_local > 0 {
            let w_norm: f32 = if use_global_tail {
                1.0
            } else {
                MOFFAT_WEIGHTS[..built_local].iter().sum::<f32>().max(1e-6)
            };
            let first_oct_lvl = k_base + 1; // 1-indexed in `level_dims`
            let top_lvl = k_base + built_local;
            let mut cur_acc: &wgpu::Buffer = &pool.pyr_down[top_lvl - 1];
            let top_weight = MOFFAT_WEIGHTS[built_local - 1] / w_norm;

            let (c_w, c_h) = level_dims[top_lvl];
            {
                let u_scale = make_uniform_buf(
                    &self.device,
                    "scatter_scale_coarse",
                    &LayerOpUniforms {
                        params: [c_w as f32, c_h as f32, top_weight, 0.0],
                    },
                );
                let bg_scale = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_scatter_scale_coarse"),
                    layout: &self.bgl_layer_op,
                    entries: &[
                        entry_buf(0, &u_scale),
                        entry_buf(1, dummy_spec_param),
                        entry_buf(2, cur_acc),
                        entry_buf(3, tail_buf),
                    ],
                });
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_spec_blend);
                pass.set_bind_group(0, &bg_scale, &[]);
                pass.dispatch_workgroups(c_w.div_ceil(8), c_h.div_ceil(8), 1);
            }

            // Step down through blurred octaves: top_lvl - 1 ..= first_oct_lvl
            for lvl in (first_oct_lvl..top_lvl).rev() {
                let (sw_l, sh_l) = level_dims[lvl + 1];
                let (dw_l, dh_l) = level_dims[lvl];
                let dst_buf = &pool.pyr_down[lvl - 1];
                let upsampled = &pool.shared_scratch;

                let u_up = make_uniform_buf(
                    &self.device,
                    "scatter_up_u",
                    &LayerOpUniforms {
                        params: [sw_l as f32, sh_l as f32, dw_l as f32, dh_l as f32],
                    },
                );
                let bg_up = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_scatter_up"),
                    layout: &self.bgl_layer_op,
                    entries: &[
                        entry_buf(0, &u_up),
                        entry_buf(1, dummy_spec_param),
                        entry_buf(2, cur_acc),
                        entry_buf(3, upsampled),
                    ],
                });
                {
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_spec_up);
                    pass.set_bind_group(0, &bg_up, &[]);
                    pass.dispatch_workgroups(dw_l.div_ceil(8), dh_l.div_ceil(8), 1);
                }

                let oct_idx = lvl - first_oct_lvl;
                let fine_w = MOFFAT_WEIGHTS[oct_idx] / w_norm;
                let u_mix = make_uniform_buf(
                    &self.device,
                    "scatter_mix_u",
                    &LayerOpUniforms {
                        params: [dw_l as f32, dh_l as f32, fine_w, 1.0],
                    },
                );
                let bg_mix = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_scatter_mix"),
                    layout: &self.bgl_layer_op,
                    entries: &[
                        entry_buf(0, &u_mix),
                        entry_buf(1, dummy_spec_param),
                        entry_buf(2, dst_buf),
                        entry_buf(3, upsampled),
                    ],
                });
                {
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_spec_blend);
                    pass.set_bind_group(0, &bg_mix, &[]);
                    pass.dispatch_workgroups(dw_l.div_ceil(8), dh_l.div_ceil(8), 1);
                }
                cur_acc = dst_buf;
            }

            // Progressive 2x bilinear upsample through skipped unblurred base levels (k_base ..= 1)
            for lvl in (1..first_oct_lvl).rev() {
                let (sw_l, sh_l) = level_dims[lvl + 1];
                let (dw_l, dh_l) = level_dims[lvl];
                let dst_buf = &pool.pyr_down[lvl - 1];
                let u_up = make_uniform_buf(
                    &self.device,
                    "scatter_up_base_u",
                    &LayerOpUniforms {
                        params: [sw_l as f32, sh_l as f32, dw_l as f32, dh_l as f32],
                    },
                );
                let bg_up = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_scatter_up_base"),
                    layout: &self.bgl_layer_op,
                    entries: &[
                        entry_buf(0, &u_up),
                        entry_buf(1, dummy_spec_param),
                        entry_buf(2, cur_acc),
                        entry_buf(3, dst_buf),
                    ],
                });
                {
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_spec_up);
                    pass.set_bind_group(0, &bg_up, &[]);
                    pass.dispatch_workgroups(dw_l.div_ceil(8), dh_l.div_ceil(8), 1);
                }
                cur_acc = dst_buf;
            }

            // Final 2x upsample level 1 -> full resolution (`tail_buf`)
            let (s1w, s1h) = level_dims[1];
            let u_up_full = make_uniform_buf(
                &self.device,
                "scatter_up_full_u",
                &LayerOpUniforms {
                    params: [s1w as f32, s1h as f32, w as f32, h as f32],
                },
            );
            let bg_up_full = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_up_full"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_up_full),
                    entry_buf(1, dummy_spec_param),
                    entry_buf(2, cur_acc),
                    entry_buf(3, tail_buf),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_spec_up);
                pass.set_bind_group(0, &bg_up_full, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
            }
        }

        // 2) Seamlessly accumulate any remaining coarse octaves from the global low-res scatter field.
        if let Some((g_octs, rect)) = global_layer_octs {
            if built_local < NUM_OCTAVES {
                let mut wrote_tail = built_local > 0;
                for oct_idx in built_local..NUM_OCTAVES {
                    let g_idx = oct_idx.min(g_octs.octaves.len() - 1);
                    let (gw, gh, g_buf) = &g_octs.octaves[g_idx];
                    let w_dst = if wrote_tail { 1.0_f32 } else { 0.0_f32 };
                    let w_src = MOFFAT_WEIGHTS[oct_idx];
                    let u_roi = make_uniform_buf(
                        &self.device,
                        "scatter_roi_up_u",
                        &LayerOpUniforms {
                            params: [*gw as f32, *gh as f32, w as f32, h as f32],
                        },
                    );
                    let roi_param_buf = self.device.create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("scatter_roi_param"),
                            contents: bytemuck::cast_slice(&[
                                rect[0], rect[1], rect[2], rect[3], w_dst, w_src, 0.0_f32, 0.0_f32,
                            ]),
                            usage: wgpu::BufferUsages::STORAGE,
                        },
                    );
                    let bg_roi = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg_scatter_roi_up"),
                        layout: &self.bgl_layer_op,
                        entries: &[
                            entry_buf(0, &u_roi),
                            entry_buf(1, &roi_param_buf),
                            entry_buf(2, tail_buf),
                            entry_buf(3, g_buf),
                        ],
                    });
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_spec_up_roi_blend);
                    pass.set_bind_group(0, &bg_roi, &[]);
                    pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
                    wrote_tail = true;
                }
            }
        }

        // Beer-Lambert ballistic transmission T_b = exp(-2.8 * s^1.15), scattered fraction alpha = 1 - T_b.
        // At s=1.0: T_b = 6.1%, two stacked layers -> T_b^2 = 0.37% (no sharp core / bimodal layering).
        let alpha = (1.0 - (-2.8 * s.powf(1.15)).exp()).clamp(0.0, 0.94);
        enc.copy_buffer_to_buffer(&pool.sharp_buf, 0, beam_buf, 0, full_bytes as u64);
        if let Some(ref pbuf) = thresh_param_buf {
            let u_final = make_uniform_buf(
                &self.device,
                "scatter_thresh_blend_u",
                &LayerOpUniforms {
                    params: [w as f32, h as f32, alpha, y_thresh_beam],
                },
            );
            let bg_final = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_thresh_blend"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_final),
                    entry_buf(1, pbuf),
                    entry_buf(2, beam_buf),
                    entry_buf(3, tail_buf),
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_spec_scatter_thresh_blend);
            pass.set_bind_group(0, &bg_final, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        } else {
            let u_final = make_uniform_buf(
                &self.device,
                "scatter_final_blend_u",
                &LayerOpUniforms {
                    params: [w as f32, h as f32, 1.0 - alpha, alpha],
                },
            );
            let bg_final = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_final_blend"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_final),
                    entry_buf(1, dummy_spec_param),
                    entry_buf(2, beam_buf),
                    entry_buf(3, tail_buf),
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_spec_blend);
            pass.set_bind_group(0, &bg_final, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }
    }

    /// Computes (or fetches from cache) a lightweight low-res full-image 4-octave Moffat scatter
    /// field for all visible Filter layers with `scattering > 1e-4` (short_side <= 512).
    /// Zero CPU readback; cached across zoom/pan so ROI previews hit 100% cache.
    fn compute_or_get_global_scatter_field(
        &self,
        ref_img: &DecodedImage,
        ref_id: u64,
        doc: &EditDocument,
        input_meter_gain: f32,
        scene_dr: SceneDynamicRangeStats,
    ) -> Option<std::sync::Arc<CachedGlobalScatterField>> {
        let last_scatter_idx = doc.layers.iter().enumerate().rev().find_map(|(i, l)| {
            if l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.scattering > 1e-4) {
                Some(i)
            } else {
                None
            }
        })?;

        let key = compute_global_scatter_cache_key(
            ref_id,
            ref_img.width,
            ref_img.height,
            doc,
            input_meter_gain,
            last_scatter_idx,
        );
        if ref_id != 0 {
            let cache = self.preview_cache.lock().unwrap();
            if let Some(existing) = &cache.last_global_scatter {
                if existing.key == key {
                    return Some(std::sync::Arc::clone(existing));
                }
            }
        }

        const GLOBAL_SCATTER_MAX_SHORT: u32 = 512;
        let orig_w = ref_img.width.max(1);
        let orig_h = ref_img.height.max(1);
        let orig_short = orig_w.min(orig_h);
        let downsampled;
        let low_img = if orig_short > GLOBAL_SCATTER_MAX_SHORT {
            let s = GLOBAL_SCATTER_MAX_SHORT as f32 / orig_short as f32;
            let nw = ((orig_w as f32 * s).round() as u32).max(32);
            let nh = ((orig_h as f32 * s).round() as u32).max(32);
            downsampled = resample_decoded_subrect(ref_img, 0.0, 0.0, 1.0, 1.0, nw, nh);
            &downsampled
        } else {
            ref_img
        };

        let w = low_img.width.max(1);
        let h = low_img.height.max(1);
        let px_count = (w as usize) * (h as usize);
        let spec_bytes = (px_count * 16 * 4).max(64);
        let short_side = w.min(h) as f32;
        let wg_x = w.div_ceil(8);
        let wg_y = h.div_ceil(8);

        let src_vec4: Vec<[f32; 4]> = low_img
            .linear_rec2020
            .iter()
            .map(|p| [p[0], p[1], p[2], 1.0])
            .collect();
        let src_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gs_src_rgb"),
            contents: bytemuck::cast_slice(&src_vec4),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let work_rgb_buf = make_rw_buffer(&self.device, "gs_work_rgb", px_count * 16);
        let guide_a_buf = make_rw_buffer(&self.device, "gs_guide_a", px_count * 8);
        let guide_b_buf = make_rw_buffer(&self.device, "gs_guide_b", px_count * 8);
        let beam_buf = make_rw_buffer(&self.device, "gs_beam", spec_bytes);
        let aux_spec_buf = make_rw_buffer(&self.device, "gs_aux", spec_bytes);
        let dummy_latent_buf = make_rw_buffer(&self.device, "gs_dummy_latent", (px_count * 4).max(16));
        let dummy_spec_param = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gs_dummy_spec_param"),
            contents: bytemuck::cast_slice(&[1.0_f32; NUM_BANDS * 3]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let prebaked = self.prebake_spectral_params(doc, false, scene_dr);
        let pool = ScatterScratchPool::new(&self.device, w, h);

        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("global_scatter_field_enc"),
        });

        // Step 1: Input Restore (exposure/WB + 32-stop 3-layer Raw-Engineer expansion + luma curve)
        let has_hi_sh = false;
        let blur_rad = 0.0_f32;
        let skip_input_tone = prebaked.luma_curve_is_identity;
        let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
        let input_u = make_uniform_buf(
            &self.device,
            "gs_input_u",
            &InputUniforms {
                dims_exp_hi: [
                    w as f32,
                    h as f32,
                    input_meter_gain * doc.input.exposure_ev.exp2(),
                    0.0,
                ],
                sh_curve: [
                    0.0,
                    photon_core::raw_engineer::RESTORE_LUT_SAMPLES as f32,
                    photon_core::raw_engineer::RESTORE_LUT_X_MIN,
                    photon_core::raw_engineer::RESTORE_LUT_X_MAX,
                ],
                blur: [blur_rad, 0.06, 0.0, 0.0],
                wb_row0: [wb_m[0][0], wb_m[0][1], wb_m[0][2], 0.0],
                wb_row1: [wb_m[1][0], wb_m[1][1], wb_m[1][2], 0.0],
                wb_row2: [wb_m[2][0], wb_m[2][1], wb_m[2][2], 0.0],
            },
        );
        let bg_in = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_bg_input"),
            layout: &self.bgl_input,
            entries: &[
                entry_buf(0, &input_u),
                entry_buf(1, &src_buf),
                entry_buf(2, &work_rgb_buf),
                entry_buf(3, &guide_a_buf),
                entry_buf(4, &guide_b_buf),
                entry_buf(5, &prebaked.luma_curve_buf),
            ],
        });

        // Step 2: RGB -> 32-band spectrum (same dynamic f16 centering scale as encode_spectral_passes)
        let gs_spec_norm_scale =
            compute_f16_spec_norm_scale(input_meter_gain, doc.input.exposure_ev, scene_dr.log_p995);
        let rgb2spec_u = make_uniform_buf(
            &self.device,
            "gs_rgb2spec_u",
            &SpectralUniforms {
                dims_lut: [w as f32, h as f32, gs_spec_norm_scale, 0.0],
            },
        );
        let bg_r2s = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_bg_r2s"),
            layout: &self.bgl_rgb2spec,
            entries: &[
                entry_buf(0, &rgb2spec_u),
                entry_buf(1, &work_rgb_buf),
                entry_buf(2, &self.hybrid_basis_buf),
                entry_buf(3, &self.d65_buf),
                entry_buf(4, &beam_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_bind_group(0, &bg_in, &[]);
            pass.set_pipeline(&self.pipe_exposure);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
            if has_hi_sh {
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_guide_ab);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            if !skip_input_tone {
                pass.set_pipeline(&self.pipe_input_tone);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            pass.set_pipeline(&self.pipe_rgb2spec);
            pass.set_bind_group(0, &bg_r2s, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }

        // Step 3: Walk layers downward up to `last_scatter_idx`, capturing each scattering layer's 5 octaves.
        let mut per_layer: Vec<Option<GlobalScatterLayerOctaves>> =
            (0..doc.layers.len()).map(|_| None).collect();
        let mut chromo_cursor = 0_usize;

        for (idx, layer) in doc.layers.iter().enumerate() {
            if idx > last_scatter_idx {
                break;
            }
            if !layer.visible {
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    let c_idx = chromo_cursor;
                    chromo_cursor += 1;
                    self.dispatch_chromogenic_absorb(
                        &mut enc,
                        w,
                        h,
                        ch,
                        prebaked.chromo_ref_energies[c_idx] * gs_spec_norm_scale,
                        prebaked.layer_resps[idx].as_ref().unwrap(),
                        &dummy_spec_param,
                        &beam_buf,
                        &dummy_latent_buf,
                        &guide_a_buf,
                        &guide_b_buf,
                        None,
                        2,
                    );
                }
                LayerKind::Filter(fl) => {
                    let u_filt = make_uniform_buf(
                        &self.device,
                        "gs_filt_abs_u",
                        &LayerOpUniforms {
                            params: [w as f32, h as f32, 0.0, 0.0],
                        },
                    );
                    let bg_filt = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("gs_bg_filt_abs"),
                        layout: &self.bgl_layer_op,
                        entries: &[
                            entry_buf(0, &u_filt),
                            entry_buf(1, prebaked.filter_trans_bufs[idx].as_ref().unwrap()),
                            entry_buf(2, &beam_buf),
                            entry_buf(3, &aux_spec_buf),
                        ],
                    });
                    {
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_pipeline(&self.pipe_filter_absorb);
                        pass.set_bind_group(0, &bg_filt, &[]);
                        pass.dispatch_workgroups(wg_x, wg_y, 1);
                    }
                    if fl.scattering > 1e-4 {
                        let mut captured = Vec::with_capacity(5);
                        self.dispatch_spectral_scattering(
                            &mut enc,
                            &beam_buf,
                            &aux_spec_buf,
                            &dummy_spec_param,
                            w,
                            h,
                            fl.scattering,
                            fl.scattering_threshold,
                            scene_dr,
                            gs_spec_norm_scale,
                            short_side,
                            2,
                            Some(&pool),
                            None,
                            Some(&mut captured),
                        );
                        if !captured.is_empty() {
                            per_layer[idx] = Some(GlobalScatterLayerOctaves { octaves: captured });
                        }
                    }
                }
            }
        }

        self.queue.submit(Some(enc.finish()));
        let field = std::sync::Arc::new(CachedGlobalScatterField { key, per_layer });
        if ref_id != 0 {
            let mut cache = self.preview_cache.lock().unwrap();
            cache.last_global_scatter = Some(std::sync::Arc::clone(&field));
        }
        Some(field)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_emitted_region(
        &self,
        pixels: &[[f32; 3]],
        w: u32,
        h: u32,
        doc: &EditDocument,
        full_w: u32,
        full_h: u32,
        input_meter_gain: f32,
        precomputed_act: Option<(&CachedActivationMaps, [f32; 4])>,
    ) -> Result<Vec<[f32; 4]>, GpuError> {
        let px_count = (w as usize) * (h as usize);
        let spec_byte_size = px_count * 16 * 4;
        let short_side = full_w.min(full_h) as f32;
        let src_vec4: Vec<[f32; 4]> = pixels.iter().map(|p| [p[0], p[1], p[2], 1.0]).collect();

        let src_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("src_rgb"),
            contents: bytemuck::cast_slice(&src_vec4),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let work_rgb_buf = make_rw_buffer(&self.device, "work_rgb", px_count * 16);
        let guide_a_buf = make_rw_buffer(&self.device, "guide_a", px_count * 8);
        let guide_b_buf = make_rw_buffer(&self.device, "guide_b", px_count * 8);
        let use_fused_fast = can_use_fused_chromo_absorb(doc, false);
        let region_spec_alloc = if use_fused_fast { 64 } else { spec_byte_size };
        let beam_buf = make_rw_buffer(&self.device, "beam_spec", region_spec_alloc);
        let aux_spec_buf = make_rw_buffer(&self.device, "aux_spec", region_spec_alloc);
        let emitted_buf = make_rw_buffer(&self.device, "emitted_rec2020", px_count * 16);
        let zero_scalar_buf = make_rw_buffer(&self.device, "zero_scalar", px_count * 4);
        let dummy_spec_param = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("dummy_spec_param"),
                contents: bytemuck::cast_slice(&[1.0_f32; NUM_BANDS * 3]),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let dummy_curve_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("dummy_curve"),
                contents: bytemuck::cast_slice(&[0.0_f32; CURVE_LUT_SAMPLES]),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let mut chromo_latent_bufs = Vec::new();
        let mut raw_d_bufs = Vec::new();
        let mut diffused_b_bufs = Vec::new();
        let mut hue_lut_bufs = Vec::new();
        let mut pending_up_bufs = Vec::new();
        let mut pending_down_bufs = Vec::new();

        for layer in &doc.layers {
            if !layer.visible {
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    chromo_latent_bufs.push(make_rw_buffer(
                        &self.device,
                        "chromo_latent",
                        (px_count * 4).max(16),
                    ));
                    raw_d_bufs.push(make_rw_buffer(&self.device, "raw_d", px_count * 4));
                    diffused_b_bufs.push(make_rw_buffer(&self.device, "diffused_b", px_count * 4));
                    let baked = bake_layer_hue_rec2020_lut(ch.output_softness);
                    hue_lut_bufs.push(self.device.create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("layer_hue_lut"),
                            contents: bytemuck::cast_slice(&baked),
                            usage: wgpu::BufferUsages::STORAGE,
                        },
                    ));
                }
                LayerKind::Filter(fl) => {
                    if fl.reflection > 1e-4 {
                        pending_up_bufs.push(make_rw_buffer(
                            &self.device,
                            "pending_up",
                            spec_byte_size,
                        ));
                        pending_down_bufs.push(make_rw_buffer(
                            &self.device,
                            "pending_down",
                            spec_byte_size,
                        ));
                    }
                }
            }
        }
        let hue_refs: Vec<&wgpu::Buffer> = hue_lut_bufs.iter().collect();

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("spectral_region_enc"),
            });
        let region_dr_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels.to_vec(),
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let scene_dr = compute_scene_dr_stats(&region_dr_img, doc, input_meter_gain);
        self.encode_spectral_passes(
            &mut enc,
            &src_buf,
            &work_rgb_buf,
            &guide_a_buf,
            &guide_b_buf,
            &beam_buf,
            &aux_spec_buf,
            &emitted_buf,
            &zero_scalar_buf,
            &dummy_spec_param,
            &dummy_curve_buf,
            &chromo_latent_bufs,
            &raw_d_bufs,
            &diffused_b_bufs,
            &pending_up_bufs,
            &pending_down_bufs,
            &hue_refs,
            w,
            h,
            doc,
            short_side,
            input_meter_gain,
            scene_dr,
            2,
            false,
            precomputed_act,
            None,
            None,
            None,
            false,
        );

        let readback_len = (px_count * 16) as u64;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("emitted_readback"),
            size: readback_len,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(&emitted_buf, 0, &readback, 0, readback_len);
        self.queue.submit(Some(enc.finish()));

        readback_vec(&self.device, &readback)
    }

    /// Computes (or fetches from `preview_cache`) the activation maps at the exact resolution of
    /// `ref_img` (current preview/ROI resolution) using the 3-level incremental cache
    /// (L1 `single_wl_b`, L2 6-band `FreqSpectrumMap`, L3 `self_act`) and keeps the final combined
    /// maps resident on GPU.
    fn compute_or_get_activation_at_res(
        &self,
        ref_img: &DecodedImage,
        ref_id: u64,
        doc: &EditDocument,
        input_meter_gain: f32,
        allow_stale_reuse: bool,
    ) -> Option<std::sync::Arc<CachedActivationMaps>> {
        let has_active_tex = doc.layers.iter().any(|l| {
            l.visible
                && matches!(&l.kind, LayerKind::Chromogenic(ch) if ch.has_active_texture_activation())
        });
        if !has_active_tex {
            return None;
        }
        const PREVIEW_ACT_SHORT_CAP: u32 = 512;
        let src_w = ref_img.width.max(1);
        let src_h = ref_img.height.max(1);
        let src_short = src_w.min(src_h);
        let (act_w, act_h) = if src_short > PREVIEW_ACT_SHORT_CAP {
            let scale = PREVIEW_ACT_SHORT_CAP as f32 / src_short as f32;
            (
                ((src_w as f32 * scale).round() as u32).max(64),
                ((src_h as f32 * scale).round() as u32).max(64),
            )
        } else {
            (src_w, src_h)
        };

        let key = compute_activation_cache_key(
            ref_id,
            act_w,
            act_h,
            doc,
            input_meter_gain,
        );
        let tex_curve_sig = compute_tex_curve_sig(ref_id, doc);
        let mut prev_cached: Option<std::sync::Arc<CachedActivationMaps>> = None;

        if ref_id != 0 {
            let mut cache = self.preview_cache.lock().unwrap();
            if let Some(pos) = cache.last_act_maps.iter().position(|c| c.key == key) {
                let hit = cache.last_act_maps.remove(pos);
                let out = std::sync::Arc::clone(&hit);
                cache.last_act_maps.push(hit);
                return Some(out);
            }
            // Round 121: During interactive slider drag (quality_level == 0), if the user is
            // dragging an upstream tone slider (not texture_activation_curve itself), reuse
            // the cached full-image activation maps to avoid GPU->CPU readback stalls.
            if allow_stale_reuse {
                if let Some(stale) = cache
                    .last_act_maps
                    .iter()
                    .rev()
                    .find(|c| c.act_w == act_w && c.act_h == act_h && c.tex_curve_sig == tex_curve_sig)
                {
                    return Some(std::sync::Arc::clone(stale));
                }
            }
            if let Some(same_res) = cache
                .last_act_maps
                .iter()
                .rev()
                .find(|c| c.act_w == act_w && c.act_h == act_h)
            {
                prev_cached = Some(std::sync::Arc::clone(same_res));
            }
        }

        let down_owned = if act_w != src_w || act_h != src_h {
            Some(resample_decoded_subrect(
                ref_img, 0.0, 0.0, 1.0, 1.0, act_w, act_h,
            ))
        } else {
            None
        };
        let work_ref = down_owned.as_ref().unwrap_or(ref_img);

        let computed = self.compute_activation_incremental(
            work_ref,
            ref_id,
            doc,
            input_meter_gain,
            key,
            prev_cached.as_deref(),
        );
        let arc = std::sync::Arc::new(computed);
        if ref_id != 0 {
            let mut cache = self.preview_cache.lock().unwrap();
            cache.last_act_maps.retain(|c| !(c.act_w == act_w && c.act_h == act_h));
            if cache.last_act_maps.len() >= 2 {
                cache.last_act_maps.remove(0);
            }
            cache.last_act_maps.push(std::sync::Arc::clone(&arc));
        }
        Some(arc)
    }

    /// Incrementally computes preview-resolution activation maps for all visible chromogenic layers.
    /// Reuses L1 (`single_wl_b`), L2 (`trigger + area_px`), and L3 (`self_act`) from `prev` whenever
    /// upstream keys match — avoiding GPU spectral recomputation, GPU->CPU readbacks, and CCL when
    /// dragging `activation_self_*`, `activation_tolerance`, or `activation_adjacent/cross`.
    fn compute_activation_incremental(
        &self,
        small_img: &DecodedImage,
        ref_id: u64,
        doc: &EditDocument,
        input_meter_gain: f32,
        cache_key: u64,
        prev: Option<&CachedActivationMaps>,
    ) -> CachedActivationMaps {
        let w = small_img.width.max(1);
        let h = small_img.height.max(1);
        let px_count = (w as usize) * (h as usize);
        let short_side = w.min(h) as f32;
        let basis = spectral_basis();

        #[inline]
        fn mix(h: &mut u64, v: u64) {
            *h ^= v;
            *h = h.wrapping_mul(0x100000001b3);
        }
        #[inline]
        fn mix_f32(h: &mut u64, v: f32) {
            mix(h, v.to_bits() as u64);
        }

        // Compute base input hash (shared prefix for all layers)
        let mut prefix_h: u64 = 0xcbf29ce484222325_u64;
        mix(&mut prefix_h, ref_id);
        mix(&mut prefix_h, w as u64);
        mix(&mut prefix_h, h as u64);
        mix_f32(&mut prefix_h, input_meter_gain);
        mix_f32(&mut prefix_h, doc.input.exposure_ev);
        mix_f32(&mut prefix_h, doc.input.temperature);
        mix_f32(&mut prefix_h, doc.input.tint);
        mix_f32(&mut prefix_h, doc.input.highlights);
        mix_f32(&mut prefix_h, doc.input.shadows);
        mix(&mut prefix_h, doc.input.luma_curve.points.len() as u64);
        for pt in &doc.input.luma_curve.points {
            mix_f32(&mut prefix_h, pt.x);
            mix_f32(&mut prefix_h, pt.y);
        }

        let chromo_layers: Vec<&photon_core::schema::ChromogenicLayer> = doc
            .layers
            .iter()
            .filter(|l| l.visible)
            .filter_map(|l| match &l.kind {
                LayerKind::Chromogenic(ch) => Some(ch),
                LayerKind::Filter(_) => None,
            })
            .collect();
        let m_chromo = chromo_layers.len();

        // Precompute per-layer L1/L2/L3 keys to know whether GPU spectral pass is needed at all
        let mut layer_b_keys = vec![0u64; m_chromo];
        let mut layer_area_keys = vec![0u64; m_chromo];
        let mut layer_self_keys = vec![0u64; m_chromo];
        let mut layer_l1_hit = vec![false; m_chromo];
        let mut last_l1_miss: Option<usize> = None;
        let mut has_filter_before_miss = false;

        {
            let mut h_acc = prefix_h;
            let mut ci = 0usize;
            for layer in &doc.layers {
                if !layer.visible {
                    continue;
                }
                match &layer.kind {
                    LayerKind::Filter(fl) => {
                        mix(&mut h_acc, 1);
                        mix_f32(&mut h_acc, fl.scattering);
                        mix_f32(&mut h_acc, fl.reflection);
                        mix(&mut h_acc, fl.filter_curve.points.len() as u64);
                        for pt in &fl.filter_curve.points {
                            mix_f32(&mut h_acc, pt.x);
                            mix_f32(&mut h_acc, pt.y);
                        }
                    }
                    LayerKind::Chromogenic(ch) => {
                        // L1 key: upstream beam state + this layer's single-wavelength probe sources
                        let mut bk = h_acc;
                        mix(&mut bk, 2);
                        mix(&mut bk, ch.sources.len() as u64);
                        for s in &ch.sources {
                            mix_f32(&mut bk, s.wavelength_nm);
                        }
                        layer_b_keys[ci] = bk;

                        // L2 key: L1 only (edge-aware multi-scale frequency spectrum is threshold-independent)
                        layer_area_keys[ci] = bk;

                        // L3 key: L2 + texture_activation_enabled + texture_activation_curve
                        let mut sk = bk;
                        mix(&mut sk, if ch.texture_activation_enabled { 1 } else { 0 });
                        mix(&mut sk, ch.texture_activation_curve.points.len() as u64);
                        for pt in &ch.texture_activation_curve.points {
                            mix_f32(&mut sk, pt.x);
                            mix_f32(&mut sk, pt.y);
                        }
                        layer_self_keys[ci] = sk;

                        let hit = prev
                            .and_then(|p| p.layers.get(ci))
                            .map(|pl| pl.b_key == bk && pl.single_wl_b.len() == px_count)
                            .unwrap_or(false);
                        layer_l1_hit[ci] = hit;
                        if !hit {
                            last_l1_miss = Some(ci);
                        }

                        // Advance beam hash with this layer's full absorption + final activation state
                        for s in &ch.sources {
                            mix_f32(&mut h_acc, s.wavelength_nm);
                            mix_f32(&mut h_acc, s.effective_left_half_nm());
                            mix_f32(&mut h_acc, s.effective_right_half_nm());
                            mix_f32(&mut h_acc, s.softness);
                            if let Some(sc) = &s.sensitivity_curve {
                                mix(&mut h_acc, sc.points.len() as u64);
                                for pt in &sc.points {
                                    mix_f32(&mut h_acc, pt.x);
                                    mix_f32(&mut h_acc, pt.y);
                                }
                            } else {
                                mix(&mut h_acc, 0);
                            }
                        }
                        mix_f32(&mut h_acc, ch.absorption);
                        mix_f32(&mut h_acc, ch.stray_light_tolerance);
                        mix_f32(&mut h_acc, ch.stray_light_permeability);
                        ci += 1;
                    }
                }
            }
            if let Some(last_miss) = last_l1_miss {
                let mut ci2 = 0usize;
                for layer in &doc.layers {
                    if !layer.visible {
                        continue;
                    }
                    match &layer.kind {
                        LayerKind::Filter(_) => {
                            if ci2 <= last_miss {
                                has_filter_before_miss = true;
                            }
                        }
                        LayerKind::Chromogenic(_) => {
                            ci2 += 1;
                        }
                    }
                }
            }
        }

        struct GpuActPassCtx {
            enc: wgpu::CommandEncoder,
            beam_buf: wgpu::Buffer,
            aux_spec_buf: Option<wgpu::Buffer>,
            dummy_latent_buf: Option<wgpu::Buffer>,
            guide_a_buf: wgpu::Buffer,
            guide_b_buf: wgpu::Buffer,
            dummy_spec_param: wgpu::Buffer,
            wg_x: u32,
            wg_y: u32,
        }

        let mut gpu_ctx: Option<GpuActPassCtx> = if let Some(last_miss) = last_l1_miss {
            let spec_byte_size = px_count * 16 * 4;
            let src_vec4: Vec<[f32; 4]> = small_img
                .linear_rec2020
                .iter()
                .map(|p| [p[0], p[1], p[2], 1.0])
                .collect();
            let src_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("act_q_src_rgb"),
                contents: bytemuck::cast_slice(&src_vec4),
                usage: wgpu::BufferUsages::STORAGE,
            });
            let work_rgb_buf = make_rw_buffer(&self.device, "act_q_work_rgb", px_count * 16);
            let guide_a_buf = make_rw_buffer(&self.device, "act_q_guide_a", px_count * 8);
            let guide_b_buf = make_rw_buffer(&self.device, "act_q_guide_b", px_count * 8);
            let beam_buf = make_rw_buffer(&self.device, "act_q_beam", spec_byte_size);
            let aux_spec_buf = if has_filter_before_miss {
                Some(make_rw_buffer(&self.device, "act_q_aux_spec", spec_byte_size))
            } else {
                None
            };
            let dummy_latent_buf = if last_miss > 0 {
                Some(make_rw_buffer(&self.device, "act_q_dummy_latent", spec_byte_size))
            } else {
                None
            };
            let dummy_spec_param = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("act_q_dummy_spec_param"),
                contents: bytemuck::cast_slice(&[1.0_f32; NUM_BANDS * 3]),
                usage: wgpu::BufferUsages::STORAGE,
            });

            let act_scene_dr = compute_scene_dr_stats(small_img, doc, input_meter_gain);
            const ACT_LOG2_MID_GREY: f32 = -2.4422223;
            let luma_curve_data = photon_core::raw_engineer::bake_restore_combined_ev_lut(
                doc.input.highlights,
                doc.input.shadows,
                act_scene_dr.log_p005_base - ACT_LOG2_MID_GREY,
                act_scene_dr.log_p999_base - ACT_LOG2_MID_GREY,
                doc.input.exposure_ev,
                &doc.input.luma_curve,
            );
            let luma_curve_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("act_q_luma_curve"),
                contents: bytemuck::cast_slice(&luma_curve_data),
                usage: wgpu::BufferUsages::STORAGE,
            });

            let has_hi_sh = false;
            let skip_input_tone = false;
            let blur_rad = 0.0_f32;
            let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
            let input_u_buf = make_uniform_buf(
                &self.device,
                "act_q_input_u",
                &InputUniforms {
                    dims_exp_hi: [
                        w as f32,
                        h as f32,
                        input_meter_gain * doc.input.exposure_ev.exp2(),
                        0.0,
                    ],
                    sh_curve: [
                        0.0,
                        photon_core::raw_engineer::RESTORE_LUT_SAMPLES as f32,
                        photon_core::raw_engineer::RESTORE_LUT_X_MIN,
                        photon_core::raw_engineer::RESTORE_LUT_X_MAX,
                    ],
                    blur: [blur_rad, 0.06, 0.0, 0.0],
                    wb_row0: [wb_m[0][0], wb_m[0][1], wb_m[0][2], 0.0],
                    wb_row1: [wb_m[1][0], wb_m[1][1], wb_m[1][2], 0.0],
                    wb_row2: [wb_m[2][0], wb_m[2][1], wb_m[2][2], 0.0],
                },
            );
            let bg_input = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("act_q_bg_input"),
                layout: &self.bgl_input,
                entries: &[
                    entry_buf(0, &input_u_buf),
                    entry_buf(1, &src_buf),
                    entry_buf(2, &work_rgb_buf),
                    entry_buf(3, &guide_a_buf),
                    entry_buf(4, &guide_b_buf),
                    entry_buf(5, &luma_curve_buf),
                ],
            });
            let act_spec_norm_scale =
                compute_f16_spec_norm_scale(input_meter_gain, doc.input.exposure_ev, act_scene_dr.log_p995);
            let spec_u_buf = make_uniform_buf(
                &self.device,
                "act_q_spec_u",
                &SpectralUniforms {
                    dims_lut: [w as f32, h as f32, act_spec_norm_scale, 0.0],
                },
            );
            let bg_rgb2spec = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("act_q_bg_rgb2spec"),
                layout: &self.bgl_rgb2spec,
                entries: &[
                    entry_buf(0, &spec_u_buf),
                    entry_buf(1, &work_rgb_buf),
                    entry_buf(2, &self.hybrid_basis_buf),
                    entry_buf(3, &self.d65_buf),
                    entry_buf(4, &beam_buf),
                ],
            });

            let wg_x = w.div_ceil(8);
            let wg_y = h.div_ceil(8);
            let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("act_q_enc"),
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg_input, &[]);
                pass.set_pipeline(&self.pipe_exposure);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                if has_hi_sh {
                    pass.set_pipeline(&self.pipe_box_blur_h);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                    pass.set_pipeline(&self.pipe_box_blur_v);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                    pass.set_pipeline(&self.pipe_guide_ab);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                    pass.set_pipeline(&self.pipe_box_blur_h);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                    pass.set_pipeline(&self.pipe_box_blur_v);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
                if !skip_input_tone {
                    pass.set_pipeline(&self.pipe_input_tone);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
                pass.set_pipeline(&self.pipe_rgb2spec);
                pass.set_bind_group(0, &bg_rgb2spec, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            Some(GpuActPassCtx {
                enc,
                beam_buf,
                aux_spec_buf,
                dummy_latent_buf,
                guide_a_buf,
                guide_b_buf,
                dummy_spec_param,
                wg_x,
                wg_y,
            })
        } else {
            None
        };

        let mut new_layers: Vec<CachedActivationLayerState> = Vec::with_capacity(m_chromo);
        let mut tex_self_gpu_bufs: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(m_chromo);
        let mut tex_inter_gpu_bufs: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(m_chromo);
        let mut c_idx = 0usize;

        for layer in &doc.layers {
            if !layer.visible {
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    let b_key = layer_b_keys[c_idx];
                    let area_key = layer_area_keys[c_idx];
                    let self_key = layer_self_keys[c_idx];
                    let prev_layer = prev.and_then(|p| p.layers.get(c_idx));
                    let need_downstream_beam = last_l1_miss.map(|lm| c_idx < lm).unwrap_or(false);

                    let mut resp_buf_opt: Option<wgpu::Buffer> = None;
                    let mut ref_e = 1.0_f32;
                    if !layer_l1_hit[c_idx] || need_downstream_beam {
                        let base_resp = evaluate_sources_base_response(&ch.sources);
                        let resp = evaluate_sources_response(&ch.sources);
                        let stray_w = evaluate_stray_light_weights(
                            &ch.sources,
                            &base_resp,
                            ch.stray_light_tolerance,
                        );
                        let mut resp_vis = [0.0_f32; NUM_BANDS];
                        for b in 0..NUM_BANDS {
                            resp_vis[b] = base_resp[b] * band_visual_visibility(b);
                        }
                        ref_e = ((0..NUM_BANDS)
                            .map(|b| base_resp[b] * basis.d65[b])
                            .sum::<f32>()
                            * 0.5)
                            .max(1e-6);
                        let wl_probe = evaluate_single_wavelength_probe(&ch.sources);
                        let mut packed = [0.0_f32; NUM_BANDS * 4];
                        packed[..NUM_BANDS].copy_from_slice(&resp);
                        packed[NUM_BANDS..NUM_BANDS * 2].copy_from_slice(&stray_w);
                        packed[NUM_BANDS * 2..NUM_BANDS * 3].copy_from_slice(&resp_vis);
                        packed[NUM_BANDS * 3..].copy_from_slice(&wl_probe);
                        resp_buf_opt = Some(self.device.create_buffer_init(
                            &wgpu::util::BufferInitDescriptor {
                                label: Some("act_q_chromo_resp"),
                                contents: bytemuck::cast_slice(&packed),
                                usage: wgpu::BufferUsages::STORAGE,
                            },
                        ));
                    }

                    let act_scene_dr = compute_scene_dr_stats(&small_img, doc, input_meter_gain);
                    let act_spec_norm_scale =
                        compute_f16_spec_norm_scale(input_meter_gain, doc.input.exposure_ev, act_scene_dr.log_p995);
                    // L1: single_wl_b (illumination-invariant log-reflectance domain)
                    let single_wl_b = if layer_l1_hit[c_idx] {
                        prev_layer.unwrap().single_wl_b.clone()
                    } else {
                        let ctx = gpu_ctx.as_mut().unwrap();
                        self.compute_single_wl_b_readback(
                            &mut ctx.enc,
                            w,
                            h,
                            resp_buf_opt.as_ref().unwrap(),
                            &ctx.beam_buf,
                            &ctx.guide_a_buf,
                            act_scene_dr,
                            act_spec_norm_scale,
                        )
                    };

                    // L2: 6-band edge-aware spatial frequency spectrum (depends only on single_wl_b)
                    let freq_map = if let Some(pl) = prev_layer {
                        if pl.freq_key == area_key && pl.freq_map.bands.len() == px_count {
                            pl.freq_map.clone()
                        } else {
                            compute_freq_spectrum_map(w as usize, h as usize, &single_wl_b)
                        }
                    } else {
                        compute_freq_spectrum_map(w as usize, h as usize, &single_wl_b)
                    };

                    // L3: tex_maps (self_inhib for y < 1, inter_inhib for y > 1)
                    let tex_maps = if let Some(pl) = prev_layer {
                        if pl.self_key == self_key {
                            pl.tex_maps.clone()
                        } else {
                            compute_texture_activation_from_freq(
                                w as usize,
                                h as usize,
                                &single_wl_b,
                                &freq_map,
                                ch,
                            )
                        }
                    } else {
                        compute_texture_activation_from_freq(
                            w as usize,
                            h as usize,
                            &single_wl_b,
                            &freq_map,
                            ch,
                        )
                    };

                    let self_gpu = if tex_maps.has_self && tex_maps.self_inhib.len() == px_count {
                        Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("tex_act_self_gpu"),
                            contents: bytemuck::cast_slice(&tex_maps.self_inhib),
                            usage: wgpu::BufferUsages::STORAGE,
                        }))
                    } else {
                        None
                    };
                    let inter_gpu = if tex_maps.has_inter && tex_maps.inter_inhib.len() == px_count {
                        Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("tex_act_inter_gpu"),
                            contents: bytemuck::cast_slice(&tex_maps.inter_inhib),
                            usage: wgpu::BufferUsages::STORAGE,
                        }))
                    } else {
                        None
                    };

                    // Only attenuate beam_buf if a downstream chromogenic layer actually missed L1.
                    // Activation no longer modulates absorption (zero causal loop).
                    if need_downstream_beam {
                        let ctx = gpu_ctx.as_mut().unwrap();
                        self.dispatch_chromogenic_absorb(
                            &mut ctx.enc,
                            w,
                            h,
                            ch,
                            ref_e * act_spec_norm_scale,
                            resp_buf_opt.as_ref().unwrap(),
                            &ctx.dummy_spec_param,
                            &ctx.beam_buf,
                            ctx.dummy_latent_buf.as_ref().unwrap(),
                            &ctx.guide_a_buf,
                            &ctx.guide_b_buf,
                            None,
                            2,
                        );
                    }

                    new_layers.push(CachedActivationLayerState {
                        b_key,
                        single_wl_b,
                        freq_key: area_key,
                        freq_map,
                        self_key,
                        tex_maps,
                    });
                    tex_self_gpu_bufs.push(self_gpu);
                    tex_inter_gpu_bufs.push(inter_gpu);
                    c_idx += 1;
                }
                LayerKind::Filter(fl) => {
                    let need_filter = last_l1_miss.map(|lm| c_idx <= lm).unwrap_or(false);
                    if !need_filter {
                        continue;
                    }
                    let ctx = gpu_ctx.as_mut().unwrap();
                    let aux_buf = ctx.aux_spec_buf.as_ref().unwrap();
                    let trans = photon_core::curve::eval_filter_emphasis_transmission(&fl.filter_curve);
                    let f_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("act_q_filter_trans"),
                        contents: bytemuck::cast_slice(&trans),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    let u_filt = make_uniform_buf(
                        &self.device,
                        "act_q_filt_u",
                        &LayerOpUniforms {
                            params: [w as f32, h as f32, 0.0, 0.0],
                        },
                    );
                    let bg_filt = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("act_q_bg_filt"),
                        layout: &self.bgl_layer_op,
                        entries: &[
                            entry_buf(0, &u_filt),
                            entry_buf(1, &f_buf),
                            entry_buf(2, &ctx.beam_buf),
                            entry_buf(3, aux_buf),
                        ],
                    });
                    {
                        let mut pass = ctx.enc.begin_compute_pass(&Default::default());
                        pass.set_pipeline(&self.pipe_filter_absorb);
                        pass.set_bind_group(0, &bg_filt, &[]);
                        pass.dispatch_workgroups(ctx.wg_x, ctx.wg_y, 1);
                    }
                    if fl.scattering > 1e-4 {
                        let act_dr = compute_scene_dr_stats(small_img, doc, input_meter_gain);
                        self.dispatch_spectral_scattering(
                            &mut ctx.enc,
                            &ctx.beam_buf,
                            aux_buf,
                            &ctx.dummy_spec_param,
                            w,
                            h,
                            fl.scattering,
                            fl.scattering_threshold,
                            act_dr,
                            1.0,
                            short_side,
                            2,
                            None,
                            None,
                            None,
                        );
                    }
                }
            }
        }

        if let Some(ctx) = gpu_ctx {
            self.queue.submit(Some(ctx.enc.finish()));
        }

        CachedActivationMaps {
            key: cache_key,
            tex_curve_sig: compute_tex_curve_sig(ref_id, doc),
            act_w: w,
            act_h: h,
            layers: new_layers,
            tex_self_gpu_bufs,
            tex_inter_gpu_bufs,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_spectral_passes(
        &self,
        enc: &mut wgpu::CommandEncoder,
        src_buf: &wgpu::Buffer,
        work_rgb_buf: &wgpu::Buffer,
        guide_a_buf: &wgpu::Buffer,
        guide_b_buf: &wgpu::Buffer,
        beam_buf: &wgpu::Buffer,
        aux_spec_buf: &wgpu::Buffer,
        emitted_buf: &wgpu::Buffer,
        zero_scalar_buf: &wgpu::Buffer,
        dummy_spec_param: &wgpu::Buffer,
        dummy_curve_buf: &wgpu::Buffer,
        chromo_latent_bufs: &[wgpu::Buffer],
        raw_d_bufs: &[wgpu::Buffer],
        diffused_b_bufs: &[wgpu::Buffer],
        pending_up_bufs: &[wgpu::Buffer],
        pending_down_bufs: &[wgpu::Buffer],
        hue_lut_bufs: &[&wgpu::Buffer],
        w: u32,
        h: u32,
        doc: &EditDocument,
        short_side: f32,
        input_meter_gain: f32,
        scene_dr: SceneDynamicRangeStats,
        quality_level: u8,
        bypass_imaging: bool,
        precomputed_act: Option<(&CachedActivationMaps, [f32; 4])>,
        prebaked: Option<&PrebakedSpectralParams>,
        scatter_pool: Option<&ScatterScratchPool>,
        scatter_region: Option<ScatterRegionContext<'_>>,
        split_submits: bool,
    ) {
        let flush_chunk = |enc: &mut wgpu::CommandEncoder, label: &str| {
            if !split_submits {
                return;
            }
            let next_enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some(label),
                });
            let finished = std::mem::replace(enc, next_enc).finish();
            self.queue.submit(Some(finished));
            #[cfg(target_os = "android")]
            {
                // Drain this sub-chunk on the mobile GPU and give Android SurfaceFlinger
                // a brief 2ms scheduling window while actively pacing/yielding.
                self.device.poll(wgpu::Maintain::Wait);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            #[cfg(not(target_os = "android"))]
            {
                std::thread::yield_now();
            }
        };
        let px_count = (w as usize) * (h as usize);
        let spec_byte_size = px_count * 16 * 4;

        enc.clear_buffer(emitted_buf, 0, None);
        for lat in chromo_latent_bufs {
            enc.clear_buffer(lat, 0, None);
        }

        let owned_prebaked;
        let pb = match prebaked {
            Some(p) => p,
            None => {
                owned_prebaked = self.prebake_spectral_params(doc, bypass_imaging, scene_dr);
                &owned_prebaked
            }
        };
        let luma_curve_buf = &pb.luma_curve_buf;

        let _ = quality_level;
        let has_hi_sh = false;
        let blur_rad = 0.0_f32;

        let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
        let input_u_buf = make_uniform_buf(
            &self.device,
            "input_u",
            &InputUniforms {
                dims_exp_hi: [
                    w as f32,
                    h as f32,
                    input_meter_gain * doc.input.exposure_ev.exp2(),
                    0.0,
                ],
                sh_curve: [
                    0.0,
                    photon_core::raw_engineer::RESTORE_LUT_SAMPLES as f32,
                    photon_core::raw_engineer::RESTORE_LUT_X_MIN,
                    photon_core::raw_engineer::RESTORE_LUT_X_MAX,
                ],
                blur: [blur_rad, 0.06, 0.0, 0.0],
                wb_row0: [wb_m[0][0], wb_m[0][1], wb_m[0][2], 0.0],
                wb_row1: [wb_m[1][0], wb_m[1][1], wb_m[1][2], 0.0],
                wb_row2: [wb_m[2][0], wb_m[2][1], wb_m[2][2], 0.0],
            },
        );

        let bg_input = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_input"),
            layout: &self.bgl_input,
            entries: &[
                entry_buf(0, &input_u_buf),
                entry_buf(1, src_buf),
                entry_buf(2, work_rgb_buf),
                entry_buf(3, guide_a_buf),
                entry_buf(4, guide_b_buf),
                entry_buf(5, luma_curve_buf),
            ],
        });

        let use_fused_preview = !bypass_imaging && can_use_fused_chromo_absorb(doc, bypass_imaging);
        let spec_norm_scale: f32 = if bypass_imaging || use_fused_preview {
            1.0
        } else {
            compute_f16_spec_norm_scale(input_meter_gain, doc.input.exposure_ev, scene_dr.log_p995)
        };
        let spec_u_buf = make_uniform_buf(
            &self.device,
            "spec_u",
            &SpectralUniforms {
                dims_lut: [w as f32, h as f32, spec_norm_scale, 0.0],
            },
        );
        let bg_rgb2spec = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_rgb2spec"),
            layout: &self.bgl_rgb2spec,
            entries: &[
                entry_buf(0, &spec_u_buf),
                entry_buf(1, work_rgb_buf),
                entry_buf(2, &self.hybrid_basis_buf),
                entry_buf(3, &self.d65_buf),
                entry_buf(4, beam_buf),
            ],
        });

        let n_layers = doc.layers.len();
        let mut chromo_layers = Vec::new();
        let mut layer_to_chromo: Vec<Option<usize>> = vec![None; n_layers];
        let mut layer_to_reflect: Vec<Option<usize>> = vec![None; n_layers];
        let mut has_any_reflection = false;
        let mut reflect_cursor = 0_usize;

        for (idx, layer) in doc.layers.iter().enumerate() {
            if !layer.visible {
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    layer_to_chromo[idx] = Some(chromo_layers.len());
                    chromo_layers.push(ch);
                }
                LayerKind::Filter(fl) => {
                    if fl.reflection > 1e-4 {
                        has_any_reflection = true;
                        layer_to_reflect[idx] = Some(reflect_cursor);
                        reflect_cursor += 1;
                    }
                }
            }
        }

        let wg_x = w.div_ceil(8);
        let wg_y = h.div_ceil(8);
        let use_fast_guided = has_hi_sh && blur_rad >= 8.0 && w >= 16 && h >= 16;
        let skip_input_tone = !has_hi_sh && pb.luma_curve_is_identity;
        let use_fused_absorb = !bypass_imaging
            && can_use_fused_chromo_absorb(doc, bypass_imaging)
            && pb.fused_layer_resps_buf.is_some()
            && !chromo_layers.is_empty()
            && chromo_layers.len() <= 8;

        // Pass 1: Input adjust (with 4x Fast Guided Filter when blur_rad >= 8) + RGB->Spectrum
        if use_fast_guided {
            let sub_w = w.div_ceil(4);
            let sub_h = h.div_ceil(4);
            let sub_rad = (blur_rad * 0.25).round().clamp(1.0, 32.0);
            let sub_wg_x = sub_w.div_ceil(8);
            let sub_wg_y = sub_h.div_ceil(8);
            let sub_bytes = (sub_w as usize * sub_h as usize * 8) as u64;

            let input_ds_u = make_uniform_buf(
                &self.device,
                "input_ds_u",
                &InputUniforms {
                    dims_exp_hi: [
                        w as f32,
                        h as f32,
                        input_meter_gain * doc.input.exposure_ev.exp2(),
                        doc.input.highlights,
                    ],
                    sh_curve: [
                        doc.input.shadows,
                        CURVE_LUT_SAMPLES as f32,
                        CURVE_X_MIN,
                        CURVE_X_MAX,
                    ],
                    blur: [blur_rad, 0.06, sub_w as f32, sub_h as f32],
                    wb_row0: [wb_m[0][0], wb_m[0][1], wb_m[0][2], 0.0],
                    wb_row1: [wb_m[1][0], wb_m[1][1], wb_m[1][2], 0.0],
                    wb_row2: [wb_m[2][0], wb_m[2][1], wb_m[2][2], 0.0],
                },
            );
            let bg_input_ds = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_input_ds"),
                layout: &self.bgl_input,
                entries: &[
                    entry_buf(0, &input_ds_u),
                    entry_buf(1, src_buf),
                    entry_buf(2, work_rgb_buf),
                    entry_buf(3, guide_a_buf),
                    entry_buf(4, guide_b_buf),
                    entry_buf(5, luma_curve_buf),
                ],
            });
            let input_sub_u = make_uniform_buf(
                &self.device,
                "input_sub_u",
                &InputUniforms {
                    dims_exp_hi: [sub_w as f32, sub_h as f32, 1.0, doc.input.highlights],
                    sh_curve: [doc.input.shadows, CURVE_LUT_SAMPLES as f32, CURVE_X_MIN, CURVE_X_MAX],
                    blur: [sub_rad, 0.06, 0.0, 0.0],
                    wb_row0: [1.0, 0.0, 0.0, 0.0],
                    wb_row1: [0.0, 1.0, 0.0, 0.0],
                    wb_row2: [0.0, 0.0, 1.0, 0.0],
                },
            );
            let bg_input_sub = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_input_sub"),
                layout: &self.bgl_input,
                entries: &[
                    entry_buf(0, &input_sub_u),
                    entry_buf(1, src_buf),
                    entry_buf(2, work_rgb_buf),
                    entry_buf(3, guide_a_buf),
                    entry_buf(4, guide_b_buf),
                    entry_buf(5, luma_curve_buf),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg_input_ds, &[]);
                pass.set_pipeline(&self.pipe_exposure);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_guide_down4x);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);
            }
            enc.copy_buffer_to_buffer(guide_b_buf, 0, guide_a_buf, 0, sub_bytes);
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg_input_sub, &[]);
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);
                pass.set_pipeline(&self.pipe_guide_ab);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);

                pass.set_bind_group(0, &bg_input_ds, &[]);
                pass.set_pipeline(&self.pipe_input_tone);
                pass.dispatch_workgroups(wg_x, wg_y, 1);

                if !bypass_imaging && !use_fused_absorb {
                    pass.set_pipeline(&self.pipe_rgb2spec);
                    pass.set_bind_group(0, &bg_rgb2spec, &[]);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
            }
        } else {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_bind_group(0, &bg_input, &[]);
            pass.set_pipeline(&self.pipe_exposure);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
            if has_hi_sh {
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_guide_ab);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            if !skip_input_tone {
                pass.set_pipeline(&self.pipe_input_tone);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            if !bypass_imaging && !use_fused_absorb {
                pass.set_pipeline(&self.pipe_rgb2spec);
                pass.set_bind_group(0, &bg_rgb2spec, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
        }

        if bypass_imaging {
            enc.copy_buffer_to_buffer(
                work_rgb_buf,
                0,
                emitted_buf,
                0,
                (px_count * 16) as u64,
            );
            return;
        }
        flush_chunk(enc, "spectral_chunk_post_input");

        let layer_resps = &pb.layer_resps;
        let filter_trans_bufs = &pb.filter_trans_bufs;
        let chromo_ref_energies = &pb.chromo_ref_energies;

        // Per-chromogenic-layer Texture Activation inhibitor release buffers (`y < 1` self, `y > 1` inter).
        let mut tex_self_bufs: Vec<Option<wgpu::Buffer>> =
            (0..chromo_layers.len()).map(|_| None).collect();
        let mut tex_inter_bufs: Vec<Option<wgpu::Buffer>> =
            (0..chromo_layers.len()).map(|_| None).collect();
        let mut tex_computed = vec![false; chromo_layers.len()];

        if use_fused_absorb {
            let n_ch = chromo_layers.len();
            let packed_bytes = (n_ch * px_count * 4).max(16);
            let packed_latent_buf = make_rw_buffer(&self.device, "fused_latents_packed", packed_bytes);
            let u_fused = make_uniform_buf(
                &self.device,
                "fused_absorb_u",
                &SpectralUniforms {
                    dims_lut: [w as f32, h as f32, n_ch as f32, px_count as f32],
                },
            );
            let bg_fused = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_rgb2spec_fused"),
                layout: &self.bgl_rgb2spec_fused,
                entries: &[
                    entry_buf(0, &u_fused),
                    entry_buf(1, work_rgb_buf),
                    entry_buf(2, &self.hybrid_basis_buf),
                    entry_buf(3, &self.d65_buf),
                    entry_buf(4, pb.fused_layer_resps_buf.as_ref().unwrap()),
                    entry_buf(5, &packed_latent_buf),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_rgb2spec_fused);
                pass.set_bind_group(0, &bg_fused, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            let layer_bytes = (px_count * 4) as u64;
            for c in 0..n_ch {
                enc.copy_buffer_to_buffer(
                    &packed_latent_buf,
                    (c as u64) * layer_bytes,
                    &chromo_latent_bufs[c],
                    0,
                    layer_bytes,
                );
            }
        } else {
        // Pass 2: Exact per-interface wavefront traversal (up to 3 reflections).
        let max_bounces = if has_any_reflection { 3 } else { 0 };
        let mut going_down = true;
        let mut has_pending_up = vec![false; n_layers];
        let mut has_pending_down = vec![false; n_layers];
        let mut remaining_energy_bound = 1.0_f32;

        for bounce in 0..=max_bounces {
            if bounce > 0 && remaining_energy_bound < 0.002 {
                break;
            }
            let mut max_reflected_this_pass = 0.0_f32;

            if going_down {
                let mut beam_active = bounce == 0;
                if bounce > 0 {
                    enc.clear_buffer(beam_buf, 0, None);
                }
                let mut next_has_up = vec![false; n_layers];

                for idx in 0..n_layers {
                    if idx > 0 && has_pending_down[idx - 1] {
                        let r_slot = layer_to_reflect[idx - 1].unwrap();
                        let src_ref = &pending_down_bufs[r_slot];
                        if !beam_active {
                            enc.copy_buffer_to_buffer(
                                src_ref,
                                0,
                                beam_buf,
                                0,
                                spec_byte_size as u64,
                            );
                            beam_active = true;
                        } else {
                            let u_add = make_uniform_buf(
                                &self.device,
                                "add_u",
                                &LayerOpUniforms {
                                    params: [w as f32, h as f32, 0.0, 0.0],
                                },
                            );
                            let bg_add =
                                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                    label: Some("bg_add_down"),
                                    layout: &self.bgl_layer_op,
                                    entries: &[
                                        entry_buf(0, &u_add),
                                        entry_buf(1, dummy_spec_param),
                                        entry_buf(2, beam_buf),
                                        entry_buf(3, src_ref),
                                    ],
                                });
                            let mut pass = enc.begin_compute_pass(&Default::default());
                            pass.set_pipeline(&self.pipe_buffer_add);
                            pass.set_bind_group(0, &bg_add, &[]);
                            pass.dispatch_workgroups(wg_x, wg_y, 1);
                        }
                        has_pending_down[idx - 1] = false;
                    }

                    if !beam_active {
                        continue;
                    }
                    let layer = &doc.layers[idx];
                    if !layer.visible {
                        continue;
                    }

                    match &layer.kind {
                        LayerKind::Chromogenic(ch) => {
                            let c_idx = layer_to_chromo[idx].unwrap();
                            if bounce == 0 && !tex_computed[c_idx] && ch.has_active_texture_activation() {
                                tex_computed[c_idx] = true;
                                if let Some((act_maps, sub_rect)) = precomputed_act {
                                    let mut resample_opt = |src_opt: Option<&wgpu::Buffer>, label: &str| -> Option<wgpu::Buffer> {
                                        let src_gpu_buf = src_opt?;
                                        let dst_buf = make_rw_buffer(&self.device, label, px_count * 4);
                                        let u_up = make_uniform_buf(
                                            &self.device,
                                            "act_up_u",
                                            &LayerOpUniforms {
                                                params: [w as f32, h as f32, 0.0, 0.0],
                                            },
                                        );
                                        let rect_params = [
                                            act_maps.act_w as f32,
                                            act_maps.act_h as f32,
                                            sub_rect[0],
                                            sub_rect[1],
                                            sub_rect[2],
                                            sub_rect[3],
                                            0.0_f32,
                                            0.0_f32,
                                        ];
                                        let rect_buf = self.device.create_buffer_init(
                                            &wgpu::util::BufferInitDescriptor {
                                                label: Some("act_up_rect"),
                                                contents: bytemuck::cast_slice(&rect_params),
                                                usage: wgpu::BufferUsages::STORAGE,
                                            },
                                        );
                                        let bg_up = self.device.create_bind_group(
                                            &wgpu::BindGroupDescriptor {
                                                label: Some("bg_act_upsample"),
                                                layout: &self.bgl_layer_op,
                                                entries: &[
                                                    entry_buf(0, &u_up),
                                                    entry_buf(1, &rect_buf),
                                                    entry_buf(2, src_gpu_buf),
                                                    entry_buf(3, &dst_buf),
                                                ],
                                            },
                                        );
                                        let mut pass = enc.begin_compute_pass(&Default::default());
                                        pass.set_pipeline(&self.pipe_act_upsample_bilinear);
                                        pass.set_bind_group(0, &bg_up, &[]);
                                        pass.dispatch_workgroups(wg_x, wg_y, 1);
                                        Some(dst_buf)
                                    };
                                    tex_self_bufs[c_idx] = resample_opt(
                                        act_maps.tex_self_gpu_bufs.get(c_idx).and_then(|o| o.as_ref()),
                                        "tex_self_up",
                                    );
                                    tex_inter_bufs[c_idx] = resample_opt(
                                        act_maps.tex_inter_gpu_bufs.get(c_idx).and_then(|o| o.as_ref()),
                                        "tex_inter_up",
                                    );
                                } else {
                                    let single_wl_b = self.compute_single_wl_b_readback(
                                        enc,
                                        w,
                                        h,
                                        layer_resps[idx].as_ref().unwrap(),
                                        beam_buf,
                                        guide_a_buf,
                                        scene_dr,
                                        spec_norm_scale,
                                    );
                                    let tm = compute_texture_activation_maps(
                                        w as usize,
                                        h as usize,
                                        &single_wl_b,
                                        ch,
                                    );
                                    if tm.has_self && tm.self_inhib.len() == px_count {
                                        tex_self_bufs[c_idx] = Some(self.device.create_buffer_init(
                                            &wgpu::util::BufferInitDescriptor {
                                                label: Some("tex_self_direct"),
                                                contents: bytemuck::cast_slice(&tm.self_inhib),
                                                usage: wgpu::BufferUsages::STORAGE,
                                            },
                                        ));
                                    }
                                    if tm.has_inter && tm.inter_inhib.len() == px_count {
                                        tex_inter_bufs[c_idx] = Some(self.device.create_buffer_init(
                                            &wgpu::util::BufferInitDescriptor {
                                                label: Some("tex_inter_direct"),
                                                contents: bytemuck::cast_slice(&tm.inter_inhib),
                                                usage: wgpu::BufferUsages::STORAGE,
                                            },
                                        ));
                                    }
                                }
                            }
                            self.dispatch_chromogenic_absorb(
                                enc,
                                w,
                                h,
                                ch,
                                chromo_ref_energies[c_idx] * spec_norm_scale,
                                layer_resps[idx].as_ref().unwrap(),
                                dummy_spec_param,
                                beam_buf,
                                &chromo_latent_bufs[c_idx],
                                guide_a_buf,
                                guide_b_buf,
                                None,
                                quality_level,
                            );
                        }
                        LayerKind::Filter(fl) => {
                            let u_filt = make_uniform_buf(
                                &self.device,
                                "filt_abs_u",
                                &LayerOpUniforms {
                                    params: [w as f32, h as f32, 0.0, 0.0],
                                },
                            );
                            let bg_filt =
                                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                    label: Some("bg_filt_abs"),
                                    layout: &self.bgl_layer_op,
                                    entries: &[
                                        entry_buf(0, &u_filt),
                                        entry_buf(1, filter_trans_bufs[idx].as_ref().unwrap()),
                                        entry_buf(2, beam_buf),
                                        entry_buf(3, aux_spec_buf),
                                    ],
                                });
                            {
                                let mut pass = enc.begin_compute_pass(&Default::default());
                                pass.set_pipeline(&self.pipe_filter_absorb);
                                pass.set_bind_group(0, &bg_filt, &[]);
                                pass.dispatch_workgroups(wg_x, wg_y, 1);
                            }

                            if fl.scattering > 1e-4 {
                                let region_arg = if bounce == 0 {
                                    scatter_region.map(|ctx| (ctx, idx))
                                } else {
                                    None
                                };
                                self.dispatch_spectral_scattering(
                                    enc,
                                    beam_buf,
                                    aux_spec_buf,
                                    dummy_spec_param,
                                    w,
                                    h,
                                    fl.scattering,
                                    fl.scattering_threshold,
                                    scene_dr,
                                    spec_norm_scale,
                                    short_side,
                                    quality_level,
                                    scatter_pool,
                                    region_arg,
                                    None,
                                );
                                flush_chunk(enc, "spectral_chunk_scatter_down");
                            }

                            let refl = fl.reflection.clamp(0.0, 1.0);
                            if refl > 1e-4 {
                                max_reflected_this_pass = max_reflected_this_pass.max(refl);
                                let r_slot = layer_to_reflect[idx].unwrap();
                                let dst_up = &pending_up_bufs[r_slot];
                                enc.clear_buffer(dst_up, 0, None);
                                let u_refl = make_uniform_buf(
                                    &self.device,
                                    "filt_refl_u",
                                    &LayerOpUniforms {
                                        params: [w as f32, h as f32, refl, 0.0],
                                    },
                                );
                                let bg_refl =
                                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some("bg_filt_refl_up"),
                                        layout: &self.bgl_layer_op,
                                        entries: &[
                                            entry_buf(0, &u_refl),
                                            entry_buf(1, dummy_spec_param),
                                            entry_buf(2, beam_buf),
                                            entry_buf(3, dst_up),
                                        ],
                                    });
                                let mut pass = enc.begin_compute_pass(&Default::default());
                                pass.set_pipeline(&self.pipe_filter_reflect);
                                pass.set_bind_group(0, &bg_refl, &[]);
                                pass.dispatch_workgroups(wg_x, wg_y, 1);

                                next_has_up[idx] = true;
                                if refl >= 0.9999 {
                                    beam_active = false;
                                }
                            }
                        }
                    }
                }
                flush_chunk(enc, "spectral_chunk_bounce_down");
                has_pending_up = next_has_up;
                if !has_pending_up.iter().any(|&v| v) {
                    break;
                }
            } else {
                let mut beam_active = false;
                enc.clear_buffer(beam_buf, 0, None);
                let mut next_has_down = vec![false; n_layers];

                for idx in (0..n_layers).rev() {
                    if idx + 1 < n_layers && has_pending_up[idx + 1] {
                        let r_slot = layer_to_reflect[idx + 1].unwrap();
                        let src_ref = &pending_up_bufs[r_slot];
                        if !beam_active {
                            enc.copy_buffer_to_buffer(
                                src_ref,
                                0,
                                beam_buf,
                                0,
                                spec_byte_size as u64,
                            );
                            beam_active = true;
                        } else {
                            let u_add = make_uniform_buf(
                                &self.device,
                                "add_u",
                                &LayerOpUniforms {
                                    params: [w as f32, h as f32, 0.0, 0.0],
                                },
                            );
                            let bg_add =
                                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                    label: Some("bg_add_up"),
                                    layout: &self.bgl_layer_op,
                                    entries: &[
                                        entry_buf(0, &u_add),
                                        entry_buf(1, dummy_spec_param),
                                        entry_buf(2, beam_buf),
                                        entry_buf(3, src_ref),
                                    ],
                                });
                            let mut pass = enc.begin_compute_pass(&Default::default());
                            pass.set_pipeline(&self.pipe_buffer_add);
                            pass.set_bind_group(0, &bg_add, &[]);
                            pass.dispatch_workgroups(wg_x, wg_y, 1);
                        }
                        has_pending_up[idx + 1] = false;
                    }

                    if !beam_active {
                        continue;
                    }
                    let layer = &doc.layers[idx];
                    if !layer.visible {
                        continue;
                    }

                    match &layer.kind {
                        LayerKind::Chromogenic(ch) => {
                            let c_idx = layer_to_chromo[idx].unwrap();
                            self.dispatch_chromogenic_absorb(
                                enc,
                                w,
                                h,
                                ch,
                                chromo_ref_energies[c_idx] * spec_norm_scale,
                                layer_resps[idx].as_ref().unwrap(),
                                dummy_spec_param,
                                beam_buf,
                                &chromo_latent_bufs[c_idx],
                                guide_a_buf,
                                guide_b_buf,
                                None,
                                quality_level,
                            );
                        }
                        LayerKind::Filter(fl) => {
                            let u_filt = make_uniform_buf(
                                &self.device,
                                "filt_abs_u",
                                &LayerOpUniforms {
                                    params: [w as f32, h as f32, 0.0, 0.0],
                                },
                            );
                            let bg_filt =
                                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                    label: Some("bg_filt_abs_up"),
                                    layout: &self.bgl_layer_op,
                                    entries: &[
                                        entry_buf(0, &u_filt),
                                        entry_buf(1, filter_trans_bufs[idx].as_ref().unwrap()),
                                        entry_buf(2, beam_buf),
                                        entry_buf(3, aux_spec_buf),
                                    ],
                                });
                            {
                                let mut pass = enc.begin_compute_pass(&Default::default());
                                pass.set_pipeline(&self.pipe_filter_absorb);
                                pass.set_bind_group(0, &bg_filt, &[]);
                                pass.dispatch_workgroups(wg_x, wg_y, 1);
                            }

                            if fl.scattering > 1e-4 {
                                self.dispatch_spectral_scattering(
                                    enc,
                                    beam_buf,
                                    aux_spec_buf,
                                    dummy_spec_param,
                                    w,
                                    h,
                                    fl.scattering,
                                    fl.scattering_threshold,
                                    scene_dr,
                                    spec_norm_scale,
                                    short_side,
                                    quality_level,
                                    scatter_pool,
                                    None,
                                    None,
                                );
                                flush_chunk(enc, "spectral_chunk_scatter_up");
                            }

                            let refl = fl.reflection.clamp(0.0, 1.0);
                            if refl > 1e-4 {
                                max_reflected_this_pass = max_reflected_this_pass.max(refl);
                                let r_slot = layer_to_reflect[idx].unwrap();
                                let dst_down = &pending_down_bufs[r_slot];
                                enc.clear_buffer(dst_down, 0, None);
                                let u_refl = make_uniform_buf(
                                    &self.device,
                                    "filt_refl_down_u",
                                    &LayerOpUniforms {
                                        params: [w as f32, h as f32, refl, 0.0],
                                    },
                                );
                                let bg_refl =
                                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some("bg_filt_refl_down"),
                                        layout: &self.bgl_layer_op,
                                        entries: &[
                                            entry_buf(0, &u_refl),
                                            entry_buf(1, dummy_spec_param),
                                            entry_buf(2, beam_buf),
                                            entry_buf(3, dst_down),
                                        ],
                                    });
                                let mut pass = enc.begin_compute_pass(&Default::default());
                                pass.set_pipeline(&self.pipe_filter_reflect);
                                pass.set_bind_group(0, &bg_refl, &[]);
                                pass.dispatch_workgroups(wg_x, wg_y, 1);

                                next_has_down[idx] = true;
                                if refl >= 0.9999 {
                                    beam_active = false;
                                }
                            }
                        }
                    }
                }
                has_pending_down = next_has_down;
                if !has_pending_down.iter().any(|&v| v) {
                    break;
                }
            }

            remaining_energy_bound *= max_reflected_this_pass;
            going_down = !going_down;
        }
        } // end else (!use_fused_absorb)

        // Determine which chromogenic layers actually participate in DIR inhibition
        let nc = chromo_layers.len();
        let resolved_inhibs: Vec<Vec<f32>> = (0..nc)
            .map(|i| photon_core::schema::resolve_chromogenic_inhibition_weights(&chromo_layers, i))
            .collect();
        let vdir_unit_inhibs: Vec<Vec<f32>> = (0..nc)
            .map(|i| resolve_chromogenic_vdir_unit_weights(&chromo_layers, i))
            .collect();
        let mut need_diffused = vec![false; nc];
        let mut has_incoming_inhib = vec![false; nc];
        for i in 0..nc {
            let rel = chromo_layers[i];
            if rel.inhibition_tolerance.clamp(0.0, 1.0) > 1e-5 {
                for j in 0..nc {
                    let w_rel = if i == j {
                        rel.inhibition_self
                    } else {
                        resolved_inhibs[i][j]
                    }
                    .clamp(0.0, 1.0);
                    if w_rel > 1e-5 {
                        need_diffused[i] = true;
                        has_incoming_inhib[j] = true;
                    }
                }
            }
            if tex_self_bufs[i].is_some() && (1.0 - rel.inhibition_self.clamp(0.0, 1.0)) > 1e-5 {
                has_incoming_inhib[i] = true;
            }
            if tex_inter_bufs[i].is_some() {
                for j in 0..nc {
                    if i == j {
                        continue;
                    }
                    let tex_w = ((1.0 - resolved_inhibs[i][j].clamp(0.0, 1.0))
                        * vdir_unit_inhibs[i][j].clamp(0.0, 1.0))
                        .clamp(0.0, 1.0);
                    if tex_w > 1e-5 {
                        has_incoming_inhib[j] = true;
                    }
                }
            }
        }

        // Pass 3: Compute band-normalized raw D_i and spatially diffused B_i ONLY for active DIR layers.
        // Uses precomputed 1D Gaussian weights (zero exp() in shader loops) and 4x downsampled
        // diffusion when inhib_sigma >= 4.0 (~40x faster on 12MP-50MP exports, < 5e-4 error).
        // Round 121: Scale-invariant physical DIR diffusion (0.40% of short_side across all
        // preview/ROI/export scales) with implicit 4x resampling variance compensation.
        let inhib_sigma = (short_side * 0.004).max(0.5);
        let inhib_rad = (inhib_sigma * 2.0).round().clamp(1.0, 20.0);
        let use_dir_4x = inhib_sigma >= 4.0 && w >= 16 && h >= 16;
        let (dir_sub_w, dir_sub_h, dir_sub_sigma, dir_sub_rad) = if use_dir_4x {
            let sw = w.div_ceil(4);
            let sh = h.div_ceil(4);
            let raw_sub = inhib_sigma * 0.25;
            let s_sub = (raw_sub * raw_sub - 0.14).max(0.35 * 0.35).sqrt();
            let r_sub = (s_sub * 2.2).ceil().clamp(1.0, 24.0);
            (sw, sh, s_sub, r_sub)
        } else {
            (w, h, inhib_sigma, inhib_rad)
        };
        let gauss_weights = build_gaussian_weights_lut(dir_sub_sigma, dir_sub_rad as usize);
        let gauss_weights_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("dir_gauss_weights"),
                contents: bytemuck::cast_slice(&gauss_weights),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let dir_sub_scratch = if use_dir_4x {
            let sub_bytes = ((dir_sub_w as usize) * (dir_sub_h as usize) * 4).max(16);
            Some((
                make_rw_buffer(&self.device, "dir_sub_a", sub_bytes),
                make_rw_buffer(&self.device, "dir_sub_b", sub_bytes),
            ))
        } else {
            None
        };

        for (c_idx, latent_buf) in chromo_latent_bufs.iter().enumerate() {
            let need_raw = need_diffused[c_idx] || has_incoming_inhib[c_idx];
            if !need_raw {
                continue;
            }
            let u_inhib = make_uniform_buf(
                &self.device,
                "inhib_u",
                &DirUniforms {
                    dims_params: [w as f32, h as f32, inhib_rad, inhib_sigma],
                    curve_info: [
                        CURVE_LUT_SAMPLES as f32,
                        CURVE_X_MIN,
                        CURVE_X_MAX,
                        chromo_ref_energies[c_idx] * spec_norm_scale,
                    ],
                    extra: [
                        0.0,
                        0.0,
                        self.d65_sum,
                        chromo_layers[c_idx].gain.max(0.0),
                    ],
                },
            );
            let bg_raw = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_compute_inhib"),
                layout: &self.bgl_dir,
                entries: &[
                    entry_buf(0, &u_inhib),
                    entry_buf(1, latent_buf),
                    entry_buf(2, &raw_d_bufs[c_idx]),
                    entry_buf(3, guide_b_buf),
                    entry_buf(4, emitted_buf),
                    entry_buf(5, &gauss_weights_buf),
                    entry_buf(6, dummy_curve_buf),
                    entry_buf(7, &self.cie_basis_buf),
                    entry_buf(8, &self.hue_spec_lut_buf),
                ],
            });

            if need_diffused[c_idx] && use_dir_4x {
                let (ref sub_a, ref sub_b) = dir_sub_scratch.as_ref().unwrap();
                let sub_wg_x = dir_sub_w.div_ceil(8);
                let sub_wg_y = dir_sub_h.div_ceil(8);
                let u_ds = make_uniform_buf(
                    &self.device,
                    "dir_ds_u",
                    &DirUniforms {
                        dims_params: [w as f32, h as f32, dir_sub_w as f32, dir_sub_h as f32],
                        curve_info: [0.0; 4],
                        extra: [0.0; 4],
                    },
                );
                let bg_ds = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_dir_ds"),
                    layout: &self.bgl_dir,
                    entries: &[
                        entry_buf(0, &u_ds),
                        entry_buf(1, latent_buf),
                        entry_buf(2, &raw_d_bufs[c_idx]),
                        entry_buf(3, sub_a),
                        entry_buf(4, emitted_buf),
                        entry_buf(5, &gauss_weights_buf),
                        entry_buf(6, dummy_curve_buf),
                        entry_buf(7, &self.cie_basis_buf),
                        entry_buf(8, &self.hue_spec_lut_buf),
                    ],
                });
                let u_sub_blur = make_uniform_buf(
                    &self.device,
                    "dir_sub_blur_u",
                    &DirUniforms {
                        dims_params: [dir_sub_w as f32, dir_sub_h as f32, dir_sub_rad, dir_sub_sigma],
                        curve_info: [0.0; 4],
                        extra: [0.0; 4],
                    },
                );
                let bg_sub_blur = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_dir_sub_blur"),
                    layout: &self.bgl_dir,
                    entries: &[
                        entry_buf(0, &u_sub_blur),
                        entry_buf(1, latent_buf),
                        entry_buf(2, sub_a),
                        entry_buf(3, sub_b),
                        entry_buf(4, emitted_buf),
                        entry_buf(5, &gauss_weights_buf),
                        entry_buf(6, dummy_curve_buf),
                        entry_buf(7, &self.cie_basis_buf),
                        entry_buf(8, &self.hue_spec_lut_buf),
                    ],
                });
                let u_up = make_uniform_buf(
                    &self.device,
                    "dir_up_u",
                    &DirUniforms {
                        dims_params: [dir_sub_w as f32, dir_sub_h as f32, w as f32, h as f32],
                        curve_info: [0.0; 4],
                        extra: [0.0; 4],
                    },
                );
                let bg_up = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_dir_up"),
                    layout: &self.bgl_dir,
                    entries: &[
                        entry_buf(0, &u_up),
                        entry_buf(1, latent_buf),
                        entry_buf(2, &diffused_b_bufs[c_idx]),
                        entry_buf(3, sub_a),
                        entry_buf(4, emitted_buf),
                        entry_buf(5, &gauss_weights_buf),
                        entry_buf(6, dummy_curve_buf),
                        entry_buf(7, &self.cie_basis_buf),
                        entry_buf(8, &self.hue_spec_lut_buf),
                    ],
                });
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg_raw, &[]);
                pass.set_pipeline(&self.pipe_compute_inhib);
                pass.dispatch_workgroups(wg_x, wg_y, 1);

                pass.set_bind_group(0, &bg_ds, &[]);
                pass.set_pipeline(&self.pipe_scalar_down4x);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);

                pass.set_bind_group(0, &bg_sub_blur, &[]);
                pass.set_pipeline(&self.pipe_scalar_blur_h);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);
                pass.set_pipeline(&self.pipe_scalar_blur_v);
                pass.dispatch_workgroups(sub_wg_x, sub_wg_y, 1);

                pass.set_bind_group(0, &bg_up, &[]);
                pass.set_pipeline(&self.pipe_scalar_up4x);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            } else {
                let bg_blur_v = if need_diffused[c_idx] {
                    Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg_inhib_blur_v"),
                        layout: &self.bgl_dir,
                        entries: &[
                            entry_buf(0, &u_inhib),
                            entry_buf(1, latent_buf),
                            entry_buf(2, &diffused_b_bufs[c_idx]),
                            entry_buf(3, guide_b_buf),
                            entry_buf(4, emitted_buf),
                            entry_buf(5, &gauss_weights_buf),
                            entry_buf(6, dummy_curve_buf),
                            entry_buf(7, &self.cie_basis_buf),
                            entry_buf(8, &self.hue_spec_lut_buf),
                        ],
                    }))
                } else {
                    None
                };
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg_raw, &[]);
                pass.set_pipeline(&self.pipe_compute_inhib);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                if let Some(ref bg_v) = bg_blur_v {
                    pass.set_pipeline(&self.pipe_scalar_blur_h);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);

                    pass.set_bind_group(0, bg_v, &[]);
                    pass.set_pipeline(&self.pipe_scalar_blur_v);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
            }
            flush_chunk(enc, "spectral_chunk_dir_blur");
        }

        // Pass 4: Accumulate competitive DIR inhibition & self-emit (using pre-baked Rec.2020 hue LUT)
        for (j, ch) in chromo_layers.iter().enumerate() {
            if has_incoming_inhib[j] {
                enc.clear_buffer(guide_b_buf, 0, None);
                for (i, diffused_b_i) in diffused_b_bufs.iter().enumerate() {
                    let releaser = chromo_layers[i];
                    let tolerance = releaser.inhibition_tolerance.clamp(0.0, 1.0);
                    let dist = i.abs_diff(j);
                    let weight = if dist == 0 {
                        releaser.inhibition_self
                    } else {
                        resolved_inhibs[i][j]
                    }
                    .clamp(0.0, 1.0);
                    if weight <= 1e-5 || tolerance <= 1e-5 {
                        continue;
                    }
                    let u_merge = make_uniform_buf(
                        &self.device,
                        "inhib_merge_u",
                        &DirUniforms {
                            dims_params: [w as f32, h as f32, 0.0, 0.0],
                            curve_info: [CURVE_LUT_SAMPLES as f32, CURVE_X_MIN, CURVE_X_MAX, weight],
                            extra: [
                                if dist == 0 { 1.0 } else { 0.0 },
                                HUE_SPEC_LUT_SIZE as f32,
                                self.d65_sum,
                                tolerance,
                            ],
                        },
                    );
                    let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg_inhib_competitive"),
                        layout: &self.bgl_dir,
                        entries: &[
                            entry_buf(0, &u_merge),
                            entry_buf(1, &chromo_latent_bufs[j]),
                            entry_buf(2, diffused_b_i),
                            entry_buf(3, guide_b_buf),
                            entry_buf(4, emitted_buf),
                            entry_buf(5, &raw_d_bufs[j]),
                            entry_buf(6, dummy_curve_buf),
                            entry_buf(7, &self.cie_basis_buf),
                            entry_buf(8, &self.hue_spec_lut_buf),
                        ],
                    });
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_accum_competitive);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
                // Superpose unblurred Texture Activation inhibitor release (`y < 1` self, `y > 1` V-DIR inter)
                for i in 0..nc {
                    let releaser = chromo_layers[i];
                    let (tex_buf_opt, tex_weight) = if i == j {
                        (
                            tex_self_bufs[i].as_ref(),
                            (1.0 - releaser.inhibition_self.clamp(0.0, 1.0)).clamp(0.0, 1.0),
                        )
                    } else {
                        (
                            tex_inter_bufs[i].as_ref(),
                            ((1.0 - resolved_inhibs[i][j].clamp(0.0, 1.0))
                                * vdir_unit_inhibs[i][j].clamp(0.0, 1.0))
                                .clamp(0.0, 1.0),
                        )
                    };
                    let Some(tex_buf) = tex_buf_opt else {
                        continue;
                    };
                    if tex_weight <= 1e-5 {
                        continue;
                    }
                    let u_tex = make_uniform_buf(
                        &self.device,
                        "tex_inhib_merge_u",
                        &DirUniforms {
                            dims_params: [w as f32, h as f32, 0.0, 0.0],
                            curve_info: [CURVE_LUT_SAMPLES as f32, CURVE_X_MIN, CURVE_X_MAX, tex_weight],
                            extra: [
                                if i == j { 1.0 } else { 0.0 },
                                HUE_SPEC_LUT_SIZE as f32,
                                self.d65_sum,
                                1.0,
                            ],
                        },
                    );
                    let bg_tex = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg_tex_inhib_accum"),
                        layout: &self.bgl_dir,
                        entries: &[
                            entry_buf(0, &u_tex),
                            entry_buf(1, &chromo_latent_bufs[j]),
                            entry_buf(2, tex_buf),
                            entry_buf(3, guide_b_buf),
                            entry_buf(4, emitted_buf),
                            entry_buf(5, &raw_d_bufs[j]),
                            entry_buf(6, dummy_curve_buf),
                            entry_buf(7, &self.cie_basis_buf),
                            entry_buf(8, &self.hue_spec_lut_buf),
                        ],
                    });
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_accum_texture_inhib);
                    pass.set_bind_group(0, &bg_tex, &[]);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
            }

            let ca_buf = &pb.curve_a_bufs[j];
            let cb_buf = &pb.curve_b_bufs[j];
            let u_emit = make_uniform_buf(
                &self.device,
                "emit_u",
                &DirUniforms {
                    dims_params: [
                        w as f32,
                        h as f32,
                        ch.gain.clamp(0.0, 2.0),
                        ch.output_softness.clamp(0.0, 1.0),
                    ],
                    curve_info: [
                        CURVE_LUT_SAMPLES as f32,
                        CURVE_X_MIN,
                        CURVE_X_MAX,
                        chromo_ref_energies[j] * spec_norm_scale,
                    ],
                    extra: [0.0, HUE_SPEC_LUT_SIZE as f32, self.d65_sum, 0.0],
                },
            );
            let inhib_scalar_buf = if has_incoming_inhib[j] {
                guide_b_buf
            } else {
                zero_scalar_buf
            };
            let bg_emit = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_emit"),
                layout: &self.bgl_dir,
                entries: &[
                    entry_buf(0, &u_emit),
                    entry_buf(1, &chromo_latent_bufs[j]),
                    entry_buf(2, guide_a_buf),
                    entry_buf(3, inhib_scalar_buf),
                    entry_buf(4, emitted_buf),
                    entry_buf(5, ca_buf),
                    entry_buf(6, cb_buf),
                    entry_buf(7, &self.cie_basis_buf),
                    entry_buf(8, hue_lut_bufs[j]),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_chromo_emit);
                pass.set_bind_group(0, &bg_emit, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            flush_chunk(enc, "spectral_chunk_dir_emit");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_single_wl_b_readback(
        &self,
        enc: &mut wgpu::CommandEncoder,
        w: u32,
        h: u32,
        layer_resp_buf: &wgpu::Buffer,
        beam_buf: &wgpu::Buffer,
        guide_a_buf: &wgpu::Buffer,
        scene_dr: SceneDynamicRangeStats,
        spec_norm_scale: f32,
    ) -> Vec<f32> {
        let wg_x = w.div_ceil(8);
        let wg_y = h.div_ceil(8);
        let px_bytes = ((w as usize) * (h as usize) * 4).max(16) as u64;
        let log_p05_beam = scene_dr.log_p05 + spec_norm_scale.max(1e-6).log2();
        let log_span = (scene_dr.log_p995 - scene_dr.log_p05).max(6.0);
        let u_wl = make_uniform_buf(
            &self.device,
            "single_wl_u",
            &LayerOpUniforms {
                params: [w as f32, h as f32, log_p05_beam, log_span],
            },
        );
        let bg_wl = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_single_wl_b"),
            layout: &self.bgl_layer_op,
            entries: &[
                entry_buf(0, &u_wl),
                entry_buf(1, layer_resp_buf),
                entry_buf(2, beam_buf),
                entry_buf(3, guide_a_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_chromo_single_wl_b);
            pass.set_bind_group(0, &bg_wl, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("single_wl_b_staging"),
            size: px_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(guide_a_buf, 0, &staging, 0, px_bytes);
        let finished = std::mem::replace(
            enc,
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("optical_post_act_enc"),
                }),
        );
        self.queue.submit(Some(finished.finish()));
        readback_vec::<f32>(&self.device, &staging)
            .unwrap_or_else(|_| vec![1.0_f32; (w as usize) * (h as usize)])
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_chromogenic_absorb(
        &self,
        enc: &mut wgpu::CommandEncoder,
        w: u32,
        h: u32,
        ch: &photon_core::schema::ChromogenicLayer,
        ref_e: f32,
        layer_resp_buf: &wgpu::Buffer,
        dummy_spec_param: &wgpu::Buffer,
        beam_buf: &wgpu::Buffer,
        latent_buf: &wgpu::Buffer,
        guide_a_buf: &wgpu::Buffer,
        guide_b_buf: &wgpu::Buffer,
        act_buf: Option<&wgpu::Buffer>,
        quality_level: u8,
    ) {
        let wg_x = w.div_ceil(8);
        let wg_y = h.div_ceil(8);
        let perm = ch.stray_light_permeability.clamp(0.0, 1.0);
        let use_stray = ch.stray_light_tolerance > 1e-5 && perm > 1e-5;

        if use_stray {
            let u_energy = make_uniform_buf(
                &self.device,
                "stray_e_u",
                &LayerOpUniforms {
                    params: [w as f32, h as f32, 0.0, 0.0],
                },
            );
            let bg_energy = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_stray_energy"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_energy),
                    entry_buf(1, layer_resp_buf),
                    entry_buf(2, beam_buf),
                    entry_buf(3, guide_a_buf),
                ],
            });
            let _ = quality_level;
            let stray_ref = ref_e.max(1e-6);
            let u_purity = make_uniform_buf(
                &self.device,
                "stray_p_u",
                &LayerOpUniforms {
                    params: [w as f32, h as f32, perm, stray_ref],
                },
            );
            let bg_purity = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_stray_purity"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_purity),
                    entry_buf(1, dummy_spec_param),
                    entry_buf(2, guide_a_buf),
                    entry_buf(3, guide_b_buf),
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_chromo_stray_energy);
            pass.set_bind_group(0, &bg_energy, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
            pass.set_pipeline(&self.pipe_chromo_stray_purity);
            pass.set_bind_group(0, &bg_purity, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }

        let (use_factor, factor_buf): (bool, &wgpu::Buffer) = match (use_stray, act_buf) {
            (true, Some(ab)) => {
                let u_mul = make_uniform_buf(
                    &self.device,
                    "mul_act_u",
                    &LayerOpUniforms {
                        params: [w as f32, h as f32, 0.0, 0.0],
                    },
                );
                let bg_mul = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bg_mul_act"),
                    layout: &self.bgl_layer_op,
                    entries: &[
                        entry_buf(0, &u_mul),
                        entry_buf(1, dummy_spec_param),
                        entry_buf(2, ab),
                        entry_buf(3, guide_b_buf),
                    ],
                });
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_chromo_mul_factor);
                pass.set_bind_group(0, &bg_mul, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                (true, guide_b_buf)
            }
            (true, None) => (true, guide_b_buf),
            (false, Some(ab)) => (true, ab),
            (false, None) => (false, guide_b_buf),
        };

        let u_abs = make_uniform_buf(
            &self.device,
            "chromo_u",
            &LayerOpUniforms {
                params: [
                    w as f32,
                    h as f32,
                    ch.absorption.clamp(0.0, 1.0),
                    if use_factor { 1.0 } else { 0.0 },
                ],
            },
        );
        let bg_abs = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_chromo_absorb"),
            layout: &self.bgl_chromo_absorb,
            entries: &[
                entry_buf(0, &u_abs),
                entry_buf(1, layer_resp_buf),
                entry_buf(2, beam_buf),
                entry_buf(3, latent_buf),
                entry_buf(4, factor_buf),
            ],
        });
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(&self.pipe_chromo_absorb);
        pass.set_bind_group(0, &bg_abs, &[]);
        pass.dispatch_workgroups(wg_x, wg_y, 1);
    }

    /// Renders the optical incident light arriving at `target_layer_idx` after Restore + all
    /// visible chromogenic/filter layers above it (`0..target_layer_idx`), returning both an
    /// sRGB preview image oriented by `quarter_turns` and the unrotated Linear Rec.2020 image
    /// for eyedropper wavelength sampling.
    pub fn render_incident_before_layer(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        target_layer_idx: usize,
    ) -> Result<(RenderOutput, DecodedImage), GpuError> {
        self.render_incident_before_layer_with_gain(img, doc, target_layer_idx, None)
    }

    /// Quality- and ROI-aware incident light renderer matching the active viewport resolution
    /// and zoomed ROI (using `full_img` when zoomed or upgraded for fullscreen).
    /// Returns `(oriented_srgb_preview, unrotated_linear_incident, effective_oriented_roi)`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_incident_before_layer_viewport_roi(
        &self,
        base_preview: &DecodedImage,
        full_img: Option<&DecodedImage>,
        doc: &EditDocument,
        target_layer_idx: usize,
        spec: &ViewportRoiSpec,
        global_input_meter_gain: f32,
    ) -> Result<(RenderOutput, DecodedImage, (f32, f32, f32, f32)), GpuError> {
        let roi_l = spec.roi_left.clamp(0.0, 0.99);
        let roi_t = spec.roi_top.clamp(0.0, 0.99);
        let roi_w = spec.roi_w.clamp(0.01, 1.0 - roi_l);
        let roi_h = spec.roi_h.clamp(0.01, 1.0 - roi_t);
        let work_px_cap = if spec.max_work_px == 0 {
            1_500_000_usize
        } else {
            (spec.max_work_px as usize).clamp(80_000, 3_600_000)
        };
        let short_cap = if spec.viewport_short_px == 0 {
            base_preview.width.min(base_preview.height).clamp(240, 2400)
        } else {
            spec.viewport_short_px.clamp(240, 2400)
        };

        if !spec.is_zoomed || (roi_w >= 0.98 && roi_h >= 0.98) {
            let base_short = base_preview.width.min(base_preview.height);
            let base_px = (base_preview.width.max(1) as usize) * (base_preview.height.max(1) as usize);
            let use_full = full_img
                .map(|f| {
                    short_cap > base_short.saturating_add(16)
                        && work_px_cap > base_px
                        && f.width.min(f.height) > base_short
                })
                .unwrap_or(false);
            let src = if use_full {
                full_img.unwrap()
            } else {
                base_preview
            };
            let bw = src.width.max(1);
            let bh = src.height.max(1);
            let src_short = bw.min(bh);
            let mut scale = 1.0_f32;
            if src_short > short_cap {
                scale = scale.min(short_cap as f32 / src_short as f32);
            }
            let cur_px = ((bw as f32 * scale) * (bh as f32 * scale)) as usize;
            if cur_px > work_px_cap {
                scale *= (work_px_cap as f32 / cur_px.max(1) as f32).sqrt();
            }
            let (out, inc) = if scale < 0.995 {
                let work_w = ((bw as f32 * scale).round() as u32).clamp(64, bw);
                let work_h = ((bh as f32 * scale).round() as u32).clamp(64, bh);
                let scaled = resample_decoded_subrect(src, 0.0, 0.0, 1.0, 1.0, work_w, work_h);
                self.render_incident_before_layer_with_gain(
                    &scaled,
                    doc,
                    target_layer_idx,
                    Some(global_input_meter_gain),
                )?
            } else {
                self.render_incident_before_layer_with_gain(
                    src,
                    doc,
                    target_layer_idx,
                    Some(global_input_meter_gain),
                )?
            };
            return Ok((out, inc, (0.0, 0.0, 1.0, 1.0)));
        }

        let src = full_img.unwrap_or(base_preview);
        let q_turns = doc.print.quarter_turns.rem_euclid(4);
        let (min_sx, min_sy, sub_w_norm, sub_h_norm) = match q_turns {
            1 => (roi_t, (1.0 - roi_l - roi_w).clamp(0.0, 0.99), roi_h, roi_w),
            2 => (
                (1.0 - roi_l - roi_w).clamp(0.0, 0.99),
                (1.0 - roi_t - roi_h).clamp(0.0, 0.99),
                roi_w,
                roi_h,
            ),
            3 => ((1.0 - roi_t - roi_h).clamp(0.0, 0.99), roi_l, roi_h, roi_w),
            _ => (roi_l, roi_t, roi_w, roi_h),
        };
        let sub_w_norm = sub_w_norm.clamp(0.005, 1.0 - min_sx);
        let sub_h_norm = sub_h_norm.clamp(0.005, 1.0 - min_sy);

        let nat_w = (sub_w_norm * src.width.max(1) as f32).round().max(32.0);
        let nat_h = (sub_h_norm * src.height.max(1) as f32).round().max(32.0);
        let nat_short = nat_w.min(nat_h);
        let mut scale = 1.0_f32;
        if nat_short > short_cap as f32 {
            scale = scale.min(short_cap as f32 / nat_short);
        }
        let est_px = (nat_w * scale) * (nat_h * scale);
        if est_px > work_px_cap as f32 {
            scale *= (work_px_cap as f32 / est_px.max(1.0)).sqrt();
        }
        let work_w = (nat_w * scale).round().clamp(32.0, src.width.max(32) as f32) as u32;
        let work_h = (nat_h * scale).round().clamp(32.0, src.height.max(32) as f32) as u32;
        let cropped = resample_decoded_subrect(src, min_sx, min_sy, sub_w_norm, sub_h_norm, work_w, work_h);
        let (out, inc) = self.render_incident_before_layer_with_gain(
            &cropped,
            doc,
            target_layer_idx,
            Some(global_input_meter_gain),
        )?;
        Ok((out, inc, (roi_l, roi_t, roi_w, roi_h)))
    }

    fn render_incident_before_layer_with_gain(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        target_layer_idx: usize,
        input_meter_gain_override: Option<f32>,
    ) -> Result<(RenderOutput, DecodedImage), GpuError> {
        let w = img.width;
        let h = img.height;
        let px_count = (w as usize) * (h as usize);
        let prefix_len = target_layer_idx.min(doc.layers.len());
        let input_meter_gain = input_meter_gain_override.unwrap_or_else(|| compute_input_meter_gain(img, doc));
        let short_side = w.min(h) as f32;

        let src_vec4: Vec<[f32; 4]> = img
            .linear_rec2020
            .iter()
            .map(|p| [p[0], p[1], p[2], 1.0])
            .collect();
        let src_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("inc_src_rgb"),
            contents: bytemuck::cast_slice(&src_vec4),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let work_rgb_buf = make_rw_buffer(&self.device, "inc_work_rgb", px_count * 16);
        let guide_a_buf = make_rw_buffer(&self.device, "inc_guide_a", px_count * 8);
        let guide_b_buf = make_rw_buffer(&self.device, "inc_guide_b", px_count * 8);

        let inc_scene_dr = compute_scene_dr_stats(img, doc, input_meter_gain);
        const INC_LOG2_MID_GREY: f32 = -2.4422223;
        let luma_curve_data = photon_core::raw_engineer::bake_restore_combined_ev_lut(
            doc.input.highlights,
            doc.input.shadows,
            inc_scene_dr.log_p005_base - INC_LOG2_MID_GREY,
            inc_scene_dr.log_p999_base - INC_LOG2_MID_GREY,
            doc.input.exposure_ev,
            &doc.input.luma_curve,
        );
        let luma_curve_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("inc_luma_curve_lut"),
            contents: bytemuck::cast_slice(&luma_curve_data),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let has_hi_sh = false;
        let skip_input_tone = false;
        let blur_rad = 0.0_f32;
        let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
        let input_u_buf = make_uniform_buf(
            &self.device,
            "inc_input_u",
            &InputUniforms {
                dims_exp_hi: [
                    w as f32,
                    h as f32,
                    input_meter_gain * doc.input.exposure_ev.exp2(),
                    0.0,
                ],
                sh_curve: [
                    0.0,
                    photon_core::raw_engineer::RESTORE_LUT_SAMPLES as f32,
                    photon_core::raw_engineer::RESTORE_LUT_X_MIN,
                    photon_core::raw_engineer::RESTORE_LUT_X_MAX,
                ],
                blur: [blur_rad, 0.06, 0.0, 0.0],
                wb_row0: [wb_m[0][0], wb_m[0][1], wb_m[0][2], 0.0],
                wb_row1: [wb_m[1][0], wb_m[1][1], wb_m[1][2], 0.0],
                wb_row2: [wb_m[2][0], wb_m[2][1], wb_m[2][2], 0.0],
            },
        );
        let bg_input = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("inc_bg_input"),
            layout: &self.bgl_input,
            entries: &[
                entry_buf(0, &input_u_buf),
                entry_buf(1, &src_buf),
                entry_buf(2, &work_rgb_buf),
                entry_buf(3, &guide_a_buf),
                entry_buf(4, &guide_b_buf),
                entry_buf(5, &luma_curve_buf),
            ],
        });

        let spec_byte_size = px_count * 16 * 4;
        let beam_buf = make_rw_buffer(&self.device, "inc_beam_spec", spec_byte_size);
        let aux_spec_buf = make_rw_buffer(&self.device, "inc_aux_spec", spec_byte_size);
        let emitted_buf = make_rw_buffer(&self.device, "inc_rec2020", px_count * 16);

        let spec_u_buf = make_uniform_buf(
            &self.device,
            "inc_spec_u",
            &SpectralUniforms {
                dims_lut: [w as f32, h as f32, 0.0, 0.0],
            },
        );
        let bg_rgb2spec = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("inc_bg_rgb2spec"),
            layout: &self.bgl_rgb2spec,
            entries: &[
                entry_buf(0, &spec_u_buf),
                entry_buf(1, &work_rgb_buf),
                entry_buf(2, &self.hybrid_basis_buf),
                entry_buf(3, &self.d65_buf),
                entry_buf(4, &beam_buf),
            ],
        });

        let wg_x = w.div_ceil(8);
        let wg_y = h.div_ceil(8);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("incident_before_layer_enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_bind_group(0, &bg_input, &[]);
            pass.set_pipeline(&self.pipe_exposure);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
            if has_hi_sh {
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_guide_ab);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_h);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.pipe_box_blur_v);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            if !skip_input_tone {
                pass.set_pipeline(&self.pipe_input_tone);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            pass.set_pipeline(&self.pipe_rgb2spec);
            pass.set_bind_group(0, &bg_rgb2spec, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }

        let dummy_spec_param = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("inc_dummy_spec_param"),
                contents: bytemuck::cast_slice(&[1.0_f32; NUM_BANDS * 3]),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let basis = spectral_basis();
        let prefix_layers = &doc.layers[..prefix_len];
        let mut chromo_latent_bufs: Vec<wgpu::Buffer> = Vec::new();
        let mut chromo_ref_energies: Vec<f32> = Vec::new();
        let mut layer_to_chromo: Vec<Option<usize>> = vec![None; prefix_len];
        let mut layer_resps: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(prefix_len);
        let mut filter_trans_bufs: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(prefix_len);
        let mut pending_up_bufs: Vec<Option<wgpu::Buffer>> = (0..prefix_len).map(|_| None).collect();
        let mut pending_down_bufs: Vec<Option<wgpu::Buffer>> =
            (0..prefix_len).map(|_| None).collect();
        let mut has_any_reflection = false;

        for (idx, layer) in prefix_layers.iter().enumerate() {
            if !layer.visible {
                layer_resps.push(None);
                filter_trans_bufs.push(None);
                continue;
            }
            match &layer.kind {
                LayerKind::Chromogenic(ch) => {
                    layer_to_chromo[idx] = Some(chromo_latent_bufs.len());
                    chromo_latent_bufs.push(make_rw_buffer(
                        &self.device,
                        "inc_latent",
                        (px_count * 4).max(16),
                    ));
                    let base_resp = evaluate_sources_base_response(&ch.sources);
                    let resp = evaluate_sources_response(&ch.sources);
                    let stray_w =
                        evaluate_stray_light_weights(&ch.sources, &base_resp, ch.stray_light_tolerance);
                    let ref_e: f32 =
                        (0..NUM_BANDS).map(|b| base_resp[b] * basis.d65[b]).sum::<f32>() * 0.5;
                    chromo_ref_energies.push(ref_e.max(1e-6));
                    let mut resp_vis = [0.0_f32; NUM_BANDS];
                    for b in 0..NUM_BANDS {
                        resp_vis[b] = base_resp[b] * band_visual_visibility(b);
                    }
                    let wl_probe = evaluate_single_wavelength_probe(&ch.sources);
                    let mut packed = [0.0_f32; NUM_BANDS * 4];
                    packed[..NUM_BANDS].copy_from_slice(&resp);
                    packed[NUM_BANDS..NUM_BANDS * 2].copy_from_slice(&stray_w);
                    packed[NUM_BANDS * 2..NUM_BANDS * 3].copy_from_slice(&resp_vis);
                    packed[NUM_BANDS * 3..].copy_from_slice(&wl_probe);
                    let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("inc_chromo_resp"),
                        contents: bytemuck::cast_slice(&packed),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    layer_resps.push(Some(buf));
                    filter_trans_bufs.push(None);
                }
                LayerKind::Filter(fl) => {
                    let trans = photon_core::curve::eval_filter_emphasis_transmission(&fl.filter_curve);
                    let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("inc_filter_trans"),
                        contents: bytemuck::cast_slice(&trans),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    layer_resps.push(None);
                    filter_trans_bufs.push(Some(buf));
                    if fl.reflection > 1e-4 {
                        has_any_reflection = true;
                        pending_up_bufs[idx] =
                            Some(make_rw_buffer(&self.device, "inc_pending_up", spec_byte_size));
                        pending_down_bufs[idx] = Some(make_rw_buffer(
                            &self.device,
                            "inc_pending_down",
                            spec_byte_size,
                        ));
                    }
                }
            }
        }

        let exit_beam_buf = has_any_reflection
            .then(|| make_rw_buffer(&self.device, "inc_exit_beam", spec_byte_size));
        if let Some(ref ex) = exit_beam_buf {
            enc.clear_buffer(ex, 0, None);
        }

        if prefix_len > 0 {
            let max_bounces = if has_any_reflection { 3 } else { 0 };
            let mut going_down = true;
            let mut has_pending_up = vec![false; prefix_len];
            let mut has_pending_down = vec![false; prefix_len];
            let mut remaining_energy_bound = 1.0_f32;

            for bounce in 0..=max_bounces {
                if bounce > 0 && remaining_energy_bound < 0.002 {
                    break;
                }
                let mut max_reflected_this_pass = 0.0_f32;

                if going_down {
                    let mut beam_active = bounce == 0;
                    if bounce > 0 {
                        enc.clear_buffer(&beam_buf, 0, None);
                    }
                    let mut next_has_up = vec![false; prefix_len];

                    for idx in 0..prefix_len {
                        if idx > 0 && has_pending_down[idx - 1] {
                            let src_ref = pending_down_bufs[idx - 1].as_ref().unwrap();
                            if !beam_active {
                                enc.copy_buffer_to_buffer(
                                    src_ref,
                                    0,
                                    &beam_buf,
                                    0,
                                    spec_byte_size as u64,
                                );
                                beam_active = true;
                            } else {
                                let u_add = make_uniform_buf(
                                    &self.device,
                                    "inc_add_u",
                                    &LayerOpUniforms {
                                        params: [w as f32, h as f32, 0.0, 0.0],
                                    },
                                );
                                let bg_add =
                                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some("inc_bg_add_down"),
                                        layout: &self.bgl_layer_op,
                                        entries: &[
                                            entry_buf(0, &u_add),
                                            entry_buf(1, &dummy_spec_param),
                                            entry_buf(2, &beam_buf),
                                            entry_buf(3, src_ref),
                                        ],
                                    });
                                let mut pass = enc.begin_compute_pass(&Default::default());
                                pass.set_pipeline(&self.pipe_buffer_add);
                                pass.set_bind_group(0, &bg_add, &[]);
                                pass.dispatch_workgroups(wg_x, wg_y, 1);
                            }
                            has_pending_down[idx - 1] = false;
                        }

                        if !beam_active {
                            continue;
                        }
                        let layer = &prefix_layers[idx];
                        if !layer.visible {
                            continue;
                        }
                        match &layer.kind {
                            LayerKind::Chromogenic(ch) => {
                                let c_idx = layer_to_chromo[idx].unwrap();
                                self.dispatch_chromogenic_absorb(
                                    &mut enc,
                                    w,
                                    h,
                                    ch,
                                    chromo_ref_energies[c_idx],
                                    layer_resps[idx].as_ref().unwrap(),
                                    &dummy_spec_param,
                                    &beam_buf,
                                    &chromo_latent_bufs[c_idx],
                                    &guide_a_buf,
                                    &guide_b_buf,
                                    None,
                                    2,
                                );
                            }
                            LayerKind::Filter(fl) => {
                                let u_filt = make_uniform_buf(
                                    &self.device,
                                    "inc_filt_abs_u",
                                    &LayerOpUniforms {
                                        params: [w as f32, h as f32, 0.0, 0.0],
                                    },
                                );
                                let bg_filt =
                                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some("inc_bg_filt_abs"),
                                        layout: &self.bgl_layer_op,
                                        entries: &[
                                            entry_buf(0, &u_filt),
                                            entry_buf(1, filter_trans_bufs[idx].as_ref().unwrap()),
                                            entry_buf(2, &beam_buf),
                                            entry_buf(3, &aux_spec_buf),
                                        ],
                                    });
                                {
                                    let mut pass = enc.begin_compute_pass(&Default::default());
                                    pass.set_pipeline(&self.pipe_filter_absorb);
                                    pass.set_bind_group(0, &bg_filt, &[]);
                                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                                }
                                if fl.scattering > 1e-4 {
                                    let inc_dr = compute_scene_dr_stats(img, doc, input_meter_gain);
                                    self.dispatch_spectral_scattering(
                                        &mut enc,
                                        &beam_buf,
                                        &aux_spec_buf,
                                        &dummy_spec_param,
                                        w,
                                        h,
                                        fl.scattering,
                                        fl.scattering_threshold,
                                        inc_dr,
                                        1.0,
                                        short_side,
                                        2,
                                        None,
                                        None,
                                        None,
                                    );
                                }
                                let refl = fl.reflection.clamp(0.0, 1.0);
                                if refl > 1e-4 {
                                    max_reflected_this_pass = max_reflected_this_pass.max(refl);
                                    let dst_up = pending_up_bufs[idx].as_ref().unwrap();
                                    enc.clear_buffer(dst_up, 0, None);
                                    let u_refl = make_uniform_buf(
                                        &self.device,
                                        "inc_filt_refl_u",
                                        &LayerOpUniforms {
                                            params: [w as f32, h as f32, refl, 0.0],
                                        },
                                    );
                                    let bg_refl =
                                        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                            label: Some("inc_bg_filt_refl_up"),
                                            layout: &self.bgl_layer_op,
                                            entries: &[
                                                entry_buf(0, &u_refl),
                                                entry_buf(1, &dummy_spec_param),
                                                entry_buf(2, &beam_buf),
                                                entry_buf(3, dst_up),
                                            ],
                                        });
                                    let mut pass = enc.begin_compute_pass(&Default::default());
                                    pass.set_pipeline(&self.pipe_filter_reflect);
                                    pass.set_bind_group(0, &bg_refl, &[]);
                                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                                    next_has_up[idx] = true;
                                    if refl >= 0.9999 {
                                        beam_active = false;
                                    }
                                }
                            }
                        }
                    }

                    if let (Some(ref ex), true) = (&exit_beam_buf, beam_active) {
                        let u_add = make_uniform_buf(
                            &self.device,
                            "inc_exit_add_u",
                            &LayerOpUniforms {
                                params: [w as f32, h as f32, 0.0, 0.0],
                            },
                        );
                        let bg_add = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("inc_bg_exit_add"),
                            layout: &self.bgl_layer_op,
                            entries: &[
                                entry_buf(0, &u_add),
                                entry_buf(1, &dummy_spec_param),
                                entry_buf(2, ex),
                                entry_buf(3, &beam_buf),
                            ],
                        });
                        let mut pass = enc.begin_compute_pass(&Default::default());
                        pass.set_pipeline(&self.pipe_buffer_add);
                        pass.set_bind_group(0, &bg_add, &[]);
                        pass.dispatch_workgroups(wg_x, wg_y, 1);
                    }

                    has_pending_up = next_has_up;
                    if !has_pending_up.iter().any(|&v| v) {
                        break;
                    }
                } else {
                    let mut beam_active = false;
                    enc.clear_buffer(&beam_buf, 0, None);
                    let mut next_has_down = vec![false; prefix_len];

                    for idx in (0..prefix_len).rev() {
                        if idx + 1 < prefix_len && has_pending_up[idx + 1] {
                            let src_ref = pending_up_bufs[idx + 1].as_ref().unwrap();
                            if !beam_active {
                                enc.copy_buffer_to_buffer(
                                    src_ref,
                                    0,
                                    &beam_buf,
                                    0,
                                    spec_byte_size as u64,
                                );
                                beam_active = true;
                            } else {
                                let u_add = make_uniform_buf(
                                    &self.device,
                                    "inc_add_up_u",
                                    &LayerOpUniforms {
                                        params: [w as f32, h as f32, 0.0, 0.0],
                                    },
                                );
                                let bg_add =
                                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some("inc_bg_add_up"),
                                        layout: &self.bgl_layer_op,
                                        entries: &[
                                            entry_buf(0, &u_add),
                                            entry_buf(1, &dummy_spec_param),
                                            entry_buf(2, &beam_buf),
                                            entry_buf(3, src_ref),
                                        ],
                                    });
                                let mut pass = enc.begin_compute_pass(&Default::default());
                                pass.set_pipeline(&self.pipe_buffer_add);
                                pass.set_bind_group(0, &bg_add, &[]);
                                pass.dispatch_workgroups(wg_x, wg_y, 1);
                            }
                            has_pending_up[idx + 1] = false;
                        }
                        if !beam_active {
                            continue;
                        }
                        let layer = &prefix_layers[idx];
                        if !layer.visible {
                            continue;
                        }
                        match &layer.kind {
                            LayerKind::Chromogenic(ch) => {
                                let c_idx = layer_to_chromo[idx].unwrap();
                                self.dispatch_chromogenic_absorb(
                                    &mut enc,
                                    w,
                                    h,
                                    ch,
                                    chromo_ref_energies[c_idx],
                                    layer_resps[idx].as_ref().unwrap(),
                                    &dummy_spec_param,
                                    &beam_buf,
                                    &chromo_latent_bufs[c_idx],
                                    &guide_a_buf,
                                    &guide_b_buf,
                                    None,
                                    2,
                                );
                            }
                            LayerKind::Filter(fl) => {
                                let u_filt = make_uniform_buf(
                                    &self.device,
                                    "inc_filt_abs_up_u",
                                    &LayerOpUniforms {
                                        params: [w as f32, h as f32, 0.0, 0.0],
                                    },
                                );
                                let bg_filt =
                                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some("inc_bg_filt_abs_up"),
                                        layout: &self.bgl_layer_op,
                                        entries: &[
                                            entry_buf(0, &u_filt),
                                            entry_buf(1, filter_trans_bufs[idx].as_ref().unwrap()),
                                            entry_buf(2, &beam_buf),
                                            entry_buf(3, &aux_spec_buf),
                                        ],
                                    });
                                {
                                    let mut pass = enc.begin_compute_pass(&Default::default());
                                    pass.set_pipeline(&self.pipe_filter_absorb);
                                    pass.set_bind_group(0, &bg_filt, &[]);
                                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                                }
                                if fl.scattering > 1e-4 {
                                    let inc_dr = compute_scene_dr_stats(img, doc, input_meter_gain);
                                    self.dispatch_spectral_scattering(
                                        &mut enc,
                                        &beam_buf,
                                        &aux_spec_buf,
                                        &dummy_spec_param,
                                        w,
                                        h,
                                        fl.scattering,
                                        fl.scattering_threshold,
                                        inc_dr,
                                        1.0,
                                        short_side,
                                        2,
                                        None,
                                        None,
                                        None,
                                    );
                                }
                                let refl = fl.reflection.clamp(0.0, 1.0);
                                if refl > 1e-4 {
                                    max_reflected_this_pass = max_reflected_this_pass.max(refl);
                                    let dst_down = pending_down_bufs[idx].as_ref().unwrap();
                                    enc.clear_buffer(dst_down, 0, None);
                                    let u_refl = make_uniform_buf(
                                        &self.device,
                                        "inc_filt_refl_down_u",
                                        &LayerOpUniforms {
                                            params: [w as f32, h as f32, refl, 0.0],
                                        },
                                    );
                                    let bg_refl =
                                        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                            label: Some("inc_bg_filt_refl_down"),
                                            layout: &self.bgl_layer_op,
                                            entries: &[
                                                entry_buf(0, &u_refl),
                                                entry_buf(1, &dummy_spec_param),
                                                entry_buf(2, &beam_buf),
                                                entry_buf(3, dst_down),
                                            ],
                                        });
                                    let mut pass = enc.begin_compute_pass(&Default::default());
                                    pass.set_pipeline(&self.pipe_filter_reflect);
                                    pass.set_bind_group(0, &bg_refl, &[]);
                                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                                    next_has_down[idx] = true;
                                    if refl >= 0.9999 {
                                        beam_active = false;
                                    }
                                }
                            }
                        }
                    }
                    has_pending_down = next_has_down;
                    if !has_pending_down.iter().any(|&v| v) {
                        break;
                    }
                }

                remaining_energy_bound *= max_reflected_this_pass;
                going_down = !going_down;
            }
        }

        let final_beam = exit_beam_buf.as_ref().unwrap_or(&beam_buf);
        let u_to_rec = make_uniform_buf(
            &self.device,
            "inc_to_rec_u",
            &LayerOpUniforms {
                params: [w as f32, h as f32, 0.0, 0.0],
            },
        );
        let bg_to_rec = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("inc_bg_to_rec"),
            layout: &self.bgl_layer_op,
            entries: &[
                entry_buf(0, &u_to_rec),
                entry_buf(1, &self.cie_basis_buf),
                entry_buf(2, final_beam),
                entry_buf(3, &emitted_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_beam_to_rec2020);
            pass.set_bind_group(0, &bg_to_rec, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }

        let readback_len = (px_count * 16) as u64;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("inc_readback"),
            size: readback_len,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(&emitted_buf, 0, &readback, 0, readback_len);
        self.queue.submit(Some(enc.finish()));

        let rec4: Vec<[f32; 4]> = readback_vec(&self.device, &readback)?;
        let rec3: Vec<[f32; 3]> = rec4.into_iter().map(|p| [p[0], p[1], p[2]]).collect();
        let incident_decoded = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: rec3,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let preview = render_original_preview_oriented(&incident_decoded, doc.print.quarter_turns);
        Ok((preview, incident_decoded))
    }

    fn finalize_ideal_sensor(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        request_high_bit: bool,
    ) -> Result<RenderOutput, GpuError> {
        self.finalize_ideal_sensor_inner(
            img,
            doc,
            emitted_full,
            request_high_bit,
            request_high_bit,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_ideal_sensor_inner(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        need_rgba16: bool,
        need_hdr_linear: bool,
        need_gain_map_grid: bool,
        target_luma_override: Option<f32>,
    ) -> Result<RenderOutput, GpuError> {
        let sw = img.width;
        let sh = img.height;
        let (q_turns, _fine_deg) = doc.print.effective_rotation();
        let (rot_w, rot_h) = if q_turns & 1 == 1 { (sh, sw) } else { (sw, sh) };
        let res_scale = doc.print.resolution_scale.clamp(0.1, 2.0);
        let (_cl, _ct, crop_w, crop_h) = doc.print.effective_crop();
        let ow = ((rot_w as f32 * crop_w * res_scale).round() as u32).max(1);
        let oh = ((rot_h as f32 * crop_h * res_scale).round() as u32).max(1);

        let auto_gain = match doc.print.auto_exposure_mode {
            AutoExposureMode::FollowRestore => 1.0,
            AutoExposureMode::SceneAverage => {
                let target_y = target_luma_override.unwrap_or_else(|| compute_print_lock_restore_target_luma(img, doc));
                let mean_y = compute_winsorized_power_mean_luma_rec2020(emitted_full);
                if mean_y > 1e-9 && mean_y.is_finite() {
                    (target_y / mean_y).clamp(1e-6, 1e6)
                } else {
                    1.0
                }
            }
        };
        let total_gain = auto_gain * doc.print.exposure_ev.exp2();

        let max_buf_bytes = (emitted_full.len() * 16).max((ow as usize) * (oh as usize) * 16);
        let max_bind = self.device.limits().max_storage_buffer_binding_size as usize;
        // Fast single-pass GPU sensor for small non-gainmap images when not throttled;
        // for 12MP-50MP, UltraHDR GainMapGrid, portrait rotation, distortion, or background camera
        // auto-export, run tiled/striped GPU sensor with GPU GainMap reduction (avoids CPU 16-tap
        // bottleneck and avoids allocating 192-800 MB full-res HDR buffers).
        if !cfg!(target_os = "android")
            && !photon_core::is_background_throttled()
            && !need_gain_map_grid
            && max_buf_bytes <= 96 * 1024 * 1024
            && max_buf_bytes <= max_bind
        {
            let _gpu_slot = photon_core::acquire_export_gpu_slot();
            return self.run_sensor_gpu(
                img,
                doc,
                emitted_full,
                sw,
                sh,
                ow,
                oh,
                total_gain,
                need_rgba16,
                need_hdr_linear,
            );
        }

        if let Ok(res) = self.run_sensor_gpu_tiled(
            img,
            doc,
            emitted_full,
            sw,
            sh,
            ow,
            oh,
            total_gain,
            need_rgba16,
            need_hdr_linear,
            need_gain_map_grid,
        ) {
            return Ok(res);
        }

        Ok(run_sensor_cpu_parallel(
            img,
            doc,
            emitted_full,
            sw,
            sh,
            ow,
            oh,
            total_gain,
            need_rgba16,
            need_hdr_linear,
            need_gain_map_grid,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_sensor_gpu_tiled(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        sw: u32,
        sh: u32,
        ow: u32,
        oh: u32,
        total_gain: f32,
        need_rgba16: bool,
        need_hdr_linear: bool,
        need_gain_map_grid: bool,
    ) -> Result<RenderOutput, GpuError> {
        let max_bind = self.device.limits().max_storage_buffer_binding_size as usize;
        let throttled = photon_core::is_background_throttled();
        let ui_yield = photon_core::is_ui_yield_mode();
        let safe_src_bytes = max_bind.min(if throttled {
            48 * 1024 * 1024
        } else {
            64 * 1024 * 1024
        });
        let safe_src_px = (safe_src_bytes / 16).max(65_536);
        let max_out_tile_px = safe_src_px.min(if cfg!(target_os = "android") {
            if throttled || ui_yield {
                450_000
            } else {
                1_200_000
            }
        } else if throttled || ui_yield {
            750_000
        } else {
            3_200_000
        });

        let use_gpu_gm_reduce = need_gain_map_grid && !need_rgba16 && !need_hdr_linear;
        let eff_need_hdr = need_hdr_linear || (need_gain_map_grid && !use_gpu_gm_reduce);
        let (gw, gh) = if use_gpu_gm_reduce {
            photon_core::export::compute_gain_map_dims(ow, oh)
        } else {
            (0, 0)
        };

        let cs_id = match doc.print.output_color_space {
            OutputColorSpace::SRgb => 0.0,
            OutputColorSpace::DisplayP3 => 1.0,
            OutputColorSpace::Rec2020 => 2.0,
        };
        let (cl, ct, cw, ch_crop) = doc.print.effective_crop();
        let (q_turns, fine_deg) = doc.print.effective_rotation();
        let rot_rad = fine_deg.to_radians();
        let cs_r = rot_rad.cos();
        let sn_r = rot_rad.sin();
        let (rot_w, rot_h) = if q_turns & 1 == 1 { (sh, sw) } else { (sw, sh) };
        let aspect = rot_w as f32 / (rot_h as f32).max(1.0);
        let dist_strength = doc.print.distortion_strength.clamp(0.0, 1.5);
        let res_scale = doc.print.resolution_scale.clamp(0.1, 2.0);
        let dr_stops = doc.print.dynamic_range_stops.clamp(3.0, 32.0);
        let dist_zoom_in = img
            .distortion
            .as_ref()
            .map(|d| d.compute_inscribe_zoom(sw.max(1) as f32, sh.max(1) as f32, dist_strength))
            .unwrap_or(1.0);

        let compute_src_bbox = |ox0: u32, oy0: u32, ox1: u32, oy1: u32| -> (u32, u32, u32, u32) {
            let mut min_u = 1.0_f32;
            let mut min_v = 1.0_f32;
            let mut max_u = 0.0_f32;
            let mut max_v = 0.0_f32;
            let tw = (ox1 - ox0).max(1);
            let th = (oy1 - oy0).max(1);
            let steps = 8_u32;
            for gy_s in 0..=steps {
                let fy = if gy_s == steps {
                    (oy1 as f32 - 0.5) / (oh as f32)
                } else {
                    (oy0 as f32
                        + 0.5
                        + (gy_s as f32 / steps as f32) * (th as f32 - 1.0).max(0.0))
                        / (oh as f32)
                };
                let cv = ct + fy * ch_crop;
                for gx_s in 0..=steps {
                    let fx = if gx_s == steps {
                        (ox1 as f32 - 0.5) / (ow as f32)
                    } else {
                        (ox0 as f32
                            + 0.5
                            + (gx_s as f32 / steps as f32) * (tw as f32 - 1.0).max(0.0))
                            / (ow as f32)
                    };
                    let cu = cl + fx * cw;
                    let (ou, ov) = if rot_rad.abs() > 1e-6 {
                        let px = (cu - 0.5) * aspect;
                        let py = cv - 0.5;
                        let rpx = px * cs_r + py * sn_r;
                        let rpy = -px * sn_r + py * cs_r;
                        (rpx / aspect + 0.5, rpy + 0.5)
                    } else {
                        (cu, cv)
                    };
                    let (bu, bv) = match q_turns & 3 {
                        1 => (ov, 1.0 - ou),
                        2 => (1.0 - ou, 1.0 - ov),
                        3 => (1.0 - ov, ou),
                        _ => (ou, ov),
                    };
                    let (su, sv) = eval_distortion_uv_cpu_with_zoom(
                        [bu, bv],
                        sw,
                        sh,
                        img.distortion.as_ref(),
                        dist_strength,
                        dist_zoom_in,
                    );
                    min_u = min_u.min(su);
                    min_v = min_v.min(sv);
                    max_u = max_u.max(su);
                    max_v = max_v.max(sv);
                }
            }
            let sw_m1 = sw.saturating_sub(1) as f32;
            let sh_m1 = sh.saturating_sub(1) as f32;
            let min_x = (min_u.clamp(0.0, 1.0) * sw_m1).floor() as u32;
            let min_y = (min_v.clamp(0.0, 1.0) * sh_m1).floor() as u32;
            let max_x = (max_u.clamp(0.0, 1.0) * sw_m1).ceil() as u32;
            let max_y = (max_v.clamp(0.0, 1.0) * sh_m1).ceil() as u32;
            let margin = ((0.5 / res_scale).ceil() as u32 + 6).min(64);
            let mut sx0 = min_x.saturating_sub(margin).min(sw.saturating_sub(1));
            let mut sy0 = min_y.saturating_sub(margin).min(sh.saturating_sub(1));
            let mut sx1 = (max_x + 1 + margin).min(sw);
            let mut sy1 = (max_y + 1 + margin).min(sh);
            if sw >= 2 && sx1.saturating_sub(sx0) < 2 {
                if sx0 > 0 {
                    sx0 -= 1;
                } else {
                    sx1 = (sx0 + 2).min(sw);
                }
            }
            if sh >= 2 && sy1.saturating_sub(sy0) < 2 {
                if sy0 > 0 {
                    sy0 -= 1;
                } else {
                    sy1 = (sy0 + 2).min(sh);
                }
            }
            (sx0, sy0, sx1.max(sx0 + 1), sy1.max(sy0 + 1))
        };

        #[derive(Clone, Copy)]
        struct SensorTile {
            ox0: u32,
            oy0: u32,
            ox1: u32,
            oy1: u32,
            gx0: u32,
            gy0: u32,
            gx1: u32,
            gy1: u32,
            sx0: u32,
            sy0: u32,
            sx1: u32,
            sy1: u32,
        }

        let total_out_px = (ow as usize) * (oh as usize);
        let init_chunks = total_out_px.div_ceil(max_out_tile_px).max(1) as u32;
        let (mut nx, mut ny) = if fine_deg.abs() < 15.0 {
            if (q_turns & 1) == 0 {
                (1_u32, init_chunks)
            } else {
                // For 90°/270° portrait, vertical output stripes map to contiguous horizontal source rows!
                (init_chunks, 1_u32)
            }
        } else {
            let side = (init_chunks as f32).sqrt().ceil().max(1.0) as u32;
            (side, side)
        };
        if use_gpu_gm_reduce {
            nx = nx.min(gw.max(1));
            ny = ny.min(gh.max(1));
        } else {
            nx = nx.min(ow.max(1));
            ny = ny.min(oh.max(1));
        }

        let build_tiles = |nx: u32, ny: u32| -> (Vec<SensorTile>, usize, usize, usize) {
            let mut list = Vec::with_capacity((nx * ny) as usize);
            let mut max_src = 1_usize;
            let mut max_out = 1_usize;
            let mut max_gm = 1_usize;
            for ty in 0..ny {
                let (gy0, gy1, oy0, oy1) = if use_gpu_gm_reduce {
                    let g0 = ((ty as usize * gh as usize) / ny as usize) as u32;
                    let g1 = if ty + 1 == ny {
                        gh
                    } else {
                        (((ty + 1) as usize * gh as usize) / ny as usize) as u32
                    };
                    let y0 = ((g0 as usize * oh as usize) / gh as usize) as u32;
                    let y1 = if g1 == gh {
                        oh
                    } else {
                        ((g1 as usize * oh as usize) / gh as usize) as u32
                    };
                    (g0, g1, y0, y1)
                } else {
                    let y0 = ((ty as usize * oh as usize) / ny as usize) as u32;
                    let y1 = if ty + 1 == ny {
                        oh
                    } else {
                        (((ty + 1) as usize * oh as usize) / ny as usize) as u32
                    };
                    (0, 0, y0, y1)
                };
                if oy1 <= oy0 {
                    continue;
                }
                for tx in 0..nx {
                    let (gx0, gx1, ox0, ox1) = if use_gpu_gm_reduce {
                        let g0 = ((tx as usize * gw as usize) / nx as usize) as u32;
                        let g1 = if tx + 1 == nx {
                            gw
                        } else {
                            (((tx + 1) as usize * gw as usize) / nx as usize) as u32
                        };
                        let x0 = ((g0 as usize * ow as usize) / gw as usize) as u32;
                        let x1 = if g1 == gw {
                            ow
                        } else {
                            ((g1 as usize * ow as usize) / gw as usize) as u32
                        };
                        (g0, g1, x0, x1)
                    } else {
                        let x0 = ((tx as usize * ow as usize) / nx as usize) as u32;
                        let x1 = if tx + 1 == nx {
                            ow
                        } else {
                            (((tx + 1) as usize * ow as usize) / nx as usize) as u32
                        };
                        (0, 0, x0, x1)
                    };
                    if ox1 <= ox0 {
                        continue;
                    }
                    let (sx0, sy0, sx1, sy1) = compute_src_bbox(ox0, oy0, ox1, oy1);
                    let src_px = ((sx1 - sx0) as usize) * ((sy1 - sy0) as usize);
                    let out_px = ((ox1 - ox0) as usize) * ((oy1 - oy0) as usize);
                    let gm_cells = ((gx1 - gx0) as usize) * ((gy1 - gy0) as usize);
                    max_src = max_src.max(src_px);
                    max_out = max_out.max(out_px);
                    max_gm = max_gm.max(gm_cells);
                    list.push(SensorTile {
                        ox0,
                        oy0,
                        ox1,
                        oy1,
                        gx0,
                        gy0,
                        gx1,
                        gy1,
                        sx0,
                        sy0,
                        sx1,
                        sy1,
                    });
                }
            }
            (list, max_src, max_out, max_gm)
        };

        let (mut tiles, mut max_src_px, mut max_out_px, mut max_gm_cells) = build_tiles(nx, ny);
        for _ in 0..8 {
            if max_src_px <= safe_src_px && max_out_px <= max_out_tile_px {
                break;
            }
            let max_nx = if use_gpu_gm_reduce { gw.min(32) } else { ow.min(32) }.max(1);
            let max_ny = if use_gpu_gm_reduce { gh.min(32) } else { oh.min(32) }.max(1);
            if nx >= max_nx && ny >= max_ny {
                break;
            }
            if nx <= ny && nx < max_nx {
                nx = (nx * 2).min(max_nx);
            } else if ny < max_ny {
                ny = (ny * 2).min(max_ny);
            } else {
                nx = (nx * 2).min(max_nx);
            }
            let built = build_tiles(nx, ny);
            tiles = built.0;
            max_src_px = built.1;
            max_out_px = built.2;
            max_gm_cells = built.3;
        }
        if max_src_px * 16 > max_bind || max_out_px * 16 > max_bind || tiles.is_empty() {
            return Err(GpuError::DeviceError(
                "sensor tile exceeds storage binding limit".to_string(),
            ));
        }

        let (dist_lut_vec, dist_center, dist_tan) = if let Some(d) = &img.distortion {
            (d.radial_scale_lut.clone(), d.center, d.tangential)
        } else {
            (vec![1.0_f32; 64], [0.5, 0.5], [0.0, 0.0])
        };
        let dist_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tile_sensor_dist_lut"),
                contents: bytemuck::cast_slice(&dist_lut_vec),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let ws_emitted_in = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ws_sensor_emitted_in"),
            size: (max_src_px * 16).max(16) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ws_out_hdr = make_rw_buffer(
            &self.device,
            "ws_sensor_out_hdr",
            if eff_need_hdr || use_gpu_gm_reduce {
                max_out_px * 16
            } else {
                16
            },
        );
        let ws_out_rgba8 = make_rw_buffer(&self.device, "ws_sensor_out_rgba8", max_out_px * 4);
        let ws_out_rgba16 = make_rw_buffer(
            &self.device,
            "ws_sensor_out_rgba16",
            if need_rgba16 {
                max_out_px * 8
            } else if use_gpu_gm_reduce {
                max_gm_cells * 8
            } else {
                16
            },
        );
        let ws_sensor_u_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ws_sensor_u"),
            size: std::mem::size_of::<SensorUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg_sensor = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ws_bg_sensor"),
            layout: &self.bgl_sensor,
            entries: &[
                entry_buf(0, &ws_sensor_u_buf),
                entry_buf(1, &ws_emitted_in),
                entry_buf(2, &dist_buf),
                entry_buf(3, &ws_out_hdr),
                entry_buf(4, &ws_out_rgba8),
                entry_buf(5, &ws_out_rgba16),
            ],
        });
        let (ws_gm_u_buf, bg_gm) = if use_gpu_gm_reduce {
            let ub = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_sensor_gm_u"),
                size: std::mem::size_of::<SensorUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ws_bg_sensor_gm"),
                layout: &self.bgl_sensor,
                entries: &[
                    entry_buf(0, &ub),
                    entry_buf(1, &ws_emitted_in),
                    entry_buf(2, &dist_buf),
                    entry_buf(3, &ws_out_hdr),
                    entry_buf(4, &ws_out_rgba8),
                    entry_buf(5, &ws_out_rgba16),
                ],
            });
            (Some(ub), Some(bg))
        } else {
            (None, None)
        };

        let ws_rb8 = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ws_sensor_rb8"),
            size: (max_out_px * 4).max(16) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ws_rb16_or_gm = if need_rgba16 || use_gpu_gm_reduce {
            let sz = if need_rgba16 {
                max_out_px * 8
            } else {
                max_gm_cells * 8
            };
            Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_sensor_rb16_gm"),
                size: sz.max(16) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }))
        } else {
            None
        };
        let ws_rbhdr = eff_need_hdr.then(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_sensor_rbhdr"),
                size: (max_out_px * 16).max(16) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });

        let owu = ow as usize;
        let ohu = oh as usize;
        let swu = sw as usize;
        let mut rgba8 = vec![0_u8; owu * ohu * 4];
        let mut rgba16 = need_rgba16.then(|| vec![0_u16; owu * ohu * 4]);
        let mut hdr_linear_rec2020 = eff_need_hdr.then(|| vec![[0.0_f32; 4]; owu * ohu]);
        let mut gm_hdr = use_gpu_gm_reduce.then(|| vec![0.0_f32; (gw as usize) * (gh as usize)]);
        let mut gm_sdr = use_gpu_gm_reduce.then(|| vec![0.0_f32; (gw as usize) * (gh as usize)]);
        let mut src_scratch: Vec<[f32; 4]> = Vec::new();

        let high_bit_flags: u32 = (if need_rgba16 { 1 } else { 0 })
            | (if eff_need_hdr { 2 } else { 0 })
            | (if use_gpu_gm_reduce { 4 } else { 0 });
        let denom_x = sw.saturating_sub(1).max(1) as f32;
        let denom_y = sh.saturating_sub(1).max(1) as f32;

        for tile in tiles {
            let tw = tile.ox1 - tile.ox0;
            let th = tile.oy1 - tile.oy0;
            let twu = tw as usize;
            let thu = th as usize;
            let tile_out_px = twu * thu;
            let sub_w_px = tile.sx1 - tile.sx0;
            let sub_h_px = tile.sy1 - tile.sy0;

            let sub_org_x = (tile.sx0 as f32) / denom_x;
            let sub_org_y = (tile.sy0 as f32) / denom_y;
            let sub_sz_x = if sw <= 1 {
                1.0
            } else {
                (sub_w_px.saturating_sub(1).max(1) as f32) / denom_x
            };
            let sub_sz_y = if sh <= 1 {
                1.0
            } else {
                (sub_h_px.saturating_sub(1).max(1) as f32) / denom_y
            };

            let sensor_u = SensorUniforms {
                dims: [sub_w_px as f32, sub_h_px as f32, tw as f32, th as f32],
                exposure_dr: [total_gain, dr_stops, res_scale, rot_rad],
                crop_rect: [
                    cl + (tile.ox0 as f32 / ow as f32) * cw,
                    ct + (tile.oy0 as f32 / oh as f32) * ch_crop,
                    (tw as f32 / ow as f32) * cw,
                    (th as f32 / oh as f32) * ch_crop,
                ],
                geom_cs: [dist_strength, cs_id, q_turns as f32, high_bit_flags as f32],
                dist_info: [dist_center[0], dist_center[1], dist_tan[0], dist_tan[1]],
                roi_xform: [sub_org_x, sub_org_y, sub_sz_x, sub_sz_y],
                full_dims: [sw as f32, sh as f32, dist_zoom_in, 0.0],
            };

            let sub_gw = tile.gx1 - tile.gx0;
            let sub_gh = tile.gy1 - tile.gy0;
            let tile_gm_cells = (sub_gw as usize) * (sub_gh as usize);

            // Pack source sub-rect outside GPU lock when non-contiguous.
            let is_contig_src = tile.sx0 == 0 && tile.sx1 == sw;
            if !is_contig_src {
                src_scratch.clear();
                src_scratch.reserve((sub_w_px as usize) * (sub_h_px as usize));
                let sub_wu = sub_w_px as usize;
                let sx0u = tile.sx0 as usize;
                for sy in tile.sy0..tile.sy1 {
                    let row_start = (sy as usize) * swu + sx0u;
                    src_scratch.extend_from_slice(&emitted_full[row_start..row_start + sub_wu]);
                }
            }

            {
                let _gpu_slot = photon_core::acquire_export_gpu_slot();
                if is_contig_src {
                    let start = (tile.sy0 as usize) * swu;
                    let end = (tile.sy1 as usize) * swu;
                    self.queue
                        .write_buffer(&ws_emitted_in, 0, bytemuck::cast_slice(&emitted_full[start..end]));
                } else {
                    self.queue
                        .write_buffer(&ws_emitted_in, 0, bytemuck::cast_slice(&src_scratch));
                }
                self.queue
                    .write_buffer(&ws_sensor_u_buf, 0, bytemuck::bytes_of(&sensor_u));
                if let Some(ref gm_ub) = ws_gm_u_buf {
                    let gm_u = SensorUniforms {
                        dims: [tw as f32, th as f32, sub_gw as f32, sub_gh as f32],
                        exposure_dr: [0.0; 4],
                        crop_rect: [ow as f32, oh as f32, gw as f32, gh as f32],
                        geom_cs: [0.0; 4],
                        dist_info: [0.0; 4],
                        roi_xform: [
                            tile.ox0 as f32,
                            tile.oy0 as f32,
                            tile.gx0 as f32,
                            tile.gy0 as f32,
                        ],
                        full_dims: [0.0; 4],
                    };
                    self.queue
                        .write_buffer(gm_ub, 0, bytemuck::bytes_of(&gm_u));
                }

                let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("tile_sensor_enc"),
                });
                {
                    let mut pass = enc.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipe_sensor);
                    pass.set_bind_group(0, &bg_sensor, &[]);
                    pass.dispatch_workgroups(tw.div_ceil(8), th.div_ceil(8), 1);
                    if let Some(ref bg_g) = bg_gm {
                        if sub_gw > 0 && sub_gh > 0 {
                            pass.set_pipeline(&self.pipe_gain_map_reduce);
                            pass.set_bind_group(0, bg_g, &[]);
                            pass.dispatch_workgroups(sub_gw.div_ceil(8), sub_gh.div_ceil(8), 1);
                        }
                    }
                }
                let bytes8 = (tile_out_px * 4) as u64;
                enc.copy_buffer_to_buffer(&ws_out_rgba8, 0, &ws_rb8, 0, bytes8);
                let bytes16_or_gm = if need_rgba16 {
                    (tile_out_px * 8) as u64
                } else if use_gpu_gm_reduce {
                    (tile_gm_cells * 8) as u64
                } else {
                    0
                };
                if let Some(ref b16) = ws_rb16_or_gm {
                    if bytes16_or_gm > 0 {
                        enc.copy_buffer_to_buffer(&ws_out_rgba16, 0, b16, 0, bytes16_or_gm);
                    }
                }
                let bytes_hdr = (tile_out_px * 16) as u64;
                if let Some(ref bh) = ws_rbhdr {
                    enc.copy_buffer_to_buffer(&ws_out_hdr, 0, bh, 0, bytes_hdr);
                }
                self.queue.submit(Some(enc.finish()));

                let (tx8, rx8) = std::sync::mpsc::channel();
                ws_rb8
                    .slice(..bytes8)
                    .map_async(wgpu::MapMode::Read, move |r| {
                        let _ = tx8.send(r);
                    });
                let rx16 = ws_rb16_or_gm.as_ref().and_then(|b16| {
                    if bytes16_or_gm == 0 {
                        return None;
                    }
                    let (tx, rx) = std::sync::mpsc::channel();
                    b16.slice(..bytes16_or_gm)
                        .map_async(wgpu::MapMode::Read, move |r| {
                            let _ = tx.send(r);
                        });
                    Some(rx)
                });
                let rxhdr = ws_rbhdr.as_ref().map(|bh| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    bh.slice(..bytes_hdr)
                        .map_async(wgpu::MapMode::Read, move |r| {
                            let _ = tx.send(r);
                        });
                    rx
                });

                self.device.poll(wgpu::Maintain::Wait);
                if ui_yield {
                    std::thread::yield_now();
                }
                rx8.recv()
                    .ok()
                    .and_then(|r| r.ok())
                    .ok_or(GpuError::ReadbackFailed)?;
                if let Some(rx) = rx16 {
                    rx.recv()
                        .ok()
                        .and_then(|r| r.ok())
                        .ok_or(GpuError::ReadbackFailed)?;
                }
                if let Some(rx) = rxhdr {
                    rx.recv()
                        .ok()
                        .and_then(|r| r.ok())
                        .ok_or(GpuError::ReadbackFailed)?;
                }

                // Copy rgba8 directly from mapped staging buffer
                {
                    let data8 = ws_rb8.slice(..bytes8).get_mapped_range();
                    if tile.ox0 == 0 && tile.ox1 == ow {
                        let dst_off = (tile.oy0 as usize) * owu * 4;
                        rgba8[dst_off..dst_off + tile_out_px * 4].copy_from_slice(&data8);
                    } else {
                        let row_bytes = twu * 4;
                        for dy in 0..thu {
                            let src_off = dy * row_bytes;
                            let dst_off = ((tile.oy0 as usize + dy) * owu + tile.ox0 as usize) * 4;
                            rgba8[dst_off..dst_off + row_bytes]
                                .copy_from_slice(&data8[src_off..src_off + row_bytes]);
                        }
                    }
                }
                ws_rb8.unmap();

                if let Some(ref b16) = ws_rb16_or_gm {
                    if bytes16_or_gm > 0 {
                        {
                            let data16 = b16.slice(..bytes16_or_gm).get_mapped_range();
                            if let Some(ref mut dst16) = rgba16 {
                                let mapped16: &[u16] = bytemuck::cast_slice(&data16);
                                if tile.ox0 == 0 && tile.ox1 == ow {
                                    let dst_off = (tile.oy0 as usize) * owu * 4;
                                    dst16[dst_off..dst_off + tile_out_px * 4]
                                        .copy_from_slice(mapped16);
                                } else {
                                    let row_u16 = twu * 4;
                                    for dy in 0..thu {
                                        let src_off = dy * row_u16;
                                        let dst_off =
                                            ((tile.oy0 as usize + dy) * owu + tile.ox0 as usize) * 4;
                                        dst16[dst_off..dst_off + row_u16]
                                            .copy_from_slice(&mapped16[src_off..src_off + row_u16]);
                                    }
                                }
                            } else if let (Some(ref mut g_h), Some(ref mut g_s)) =
                                (gm_hdr.as_mut(), gm_sdr.as_mut())
                            {
                                let mapped_gm: &[[f32; 2]] = bytemuck::cast_slice(&data16);
                                let gwu = gw as usize;
                                let sub_gwu = sub_gw as usize;
                                for dy in 0..(sub_gh as usize) {
                                    let dst_row = (tile.gy0 as usize + dy) * gwu + tile.gx0 as usize;
                                    let src_row = dy * sub_gwu;
                                    for dx in 0..sub_gwu {
                                        let pair = mapped_gm[src_row + dx];
                                        g_h[dst_row + dx] = pair[0];
                                        g_s[dst_row + dx] = pair[1];
                                    }
                                }
                            }
                        }
                        b16.unmap();
                    }
                }

                if let (Some(ref bh), Some(ref mut dsth)) = (&ws_rbhdr, hdr_linear_rec2020.as_mut())
                {
                    {
                        let datah = bh.slice(..bytes_hdr).get_mapped_range();
                        let mappedh: &[[f32; 4]] = bytemuck::cast_slice(&datah);
                        if tile.ox0 == 0 && tile.ox1 == ow {
                            let dst_off = (tile.oy0 as usize) * owu;
                            dsth[dst_off..dst_off + tile_out_px].copy_from_slice(mappedh);
                        } else {
                            for dy in 0..thu {
                                let src_off = dy * twu;
                                let dst_off = (tile.oy0 as usize + dy) * owu + tile.ox0 as usize;
                                dsth[dst_off..dst_off + twu]
                                    .copy_from_slice(&mappedh[src_off..src_off + twu]);
                            }
                        }
                    }
                    bh.unmap();
                }
            }

            #[cfg(target_os = "android")]
            if throttled || ui_yield || photon_core::has_subpreview_waiter() {
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            #[cfg(not(target_os = "android"))]
            if photon_core::has_subpreview_waiter() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }

        let gain_map_grid = if use_gpu_gm_reduce {
            Some(photon_core::export::GainMapGrid {
                width: gw,
                height: gh,
                hdr_luma: gm_hdr.unwrap(),
                sdr_luma: gm_sdr.unwrap(),
            })
        } else if need_gain_map_grid {
            let grid = hdr_linear_rec2020.as_deref().map(|h| {
                build_gain_map_grid_from_hdr(ow, oh, &rgba8, h, doc.print.output_color_space)
            });
            if !need_hdr_linear {
                hdr_linear_rec2020 = None;
            }
            grid
        } else {
            None
        };

        Ok(RenderOutput {
            width: ow,
            height: oh,
            rgba8,
            rgba16,
            hdr_linear_rec2020,
            gain_map_grid,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_sensor_gpu(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        sw: u32,
        sh: u32,
        ow: u32,
        oh: u32,
        total_gain: f32,
        need_rgba16: bool,
        need_hdr_linear: bool,
    ) -> Result<RenderOutput, GpuError> {
        let out_px = (ow as usize) * (oh as usize);
        let emitted_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("sensor_in_emitted"),
                contents: bytemuck::cast_slice(emitted_full),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let (dist_lut_vec, dist_center, dist_tan) = if let Some(d) = &img.distortion {
            (d.radial_scale_lut.clone(), d.center, d.tangential)
        } else {
            (vec![1.0_f32; 64], [0.5, 0.5], [0.0, 0.0])
        };
        let dist_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("dist_lut"),
                contents: bytemuck::cast_slice(&dist_lut_vec),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let out_hdr_buf = make_rw_buffer(
            &self.device,
            "out_hdr",
            if need_hdr_linear { out_px * 16 } else { 16 },
        );
        let out_rgba8_buf = make_rw_buffer(&self.device, "out_rgba8", out_px * 4);
        let out_rgba16_buf = make_rw_buffer(
            &self.device,
            "out_rgba16",
            if need_rgba16 { out_px * 8 } else { 16 },
        );

        let cs_id = match doc.print.output_color_space {
            OutputColorSpace::SRgb => 0.0,
            OutputColorSpace::DisplayP3 => 1.0,
            OutputColorSpace::Rec2020 => 2.0,
        };
        let (cl, ct, cw, ch_crop) = doc.print.effective_crop();
        let (q_turns, fine_deg) = doc.print.effective_rotation();
        let rot_rad = fine_deg.to_radians();

        let sensor_u_buf = make_uniform_buf(
            &self.device,
            "sensor_u",
            &SensorUniforms {
                dims: [sw as f32, sh as f32, ow as f32, oh as f32],
                exposure_dr: [
                    total_gain,
                    doc.print.dynamic_range_stops.clamp(3.0, 32.0),
                    doc.print.resolution_scale.clamp(0.1, 2.0),
                    rot_rad,
                ],
                crop_rect: [cl, ct, cw, ch_crop],
                geom_cs: [
                    doc.print.distortion_strength.clamp(0.0, 1.5),
                    cs_id,
                    q_turns as f32,
                    ((if need_rgba16 { 1_u32 } else { 0_u32 })
                        | (if need_hdr_linear { 2_u32 } else { 0_u32 })) as f32,
                ],
                dist_info: [dist_center[0], dist_center[1], dist_tan[0], dist_tan[1]],
                roi_xform: [0.0, 0.0, 1.0, 1.0],
                full_dims: [
                    0.0,
                    0.0,
                    img.distortion
                        .as_ref()
                        .map(|d| d.compute_inscribe_zoom(sw as f32, sh as f32, doc.print.distortion_strength.clamp(0.0, 1.5)))
                        .unwrap_or(1.0),
                    0.0,
                ],
            },
        );

        let bg_sensor = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_sensor"),
            layout: &self.bgl_sensor,
            entries: &[
                entry_buf(0, &sensor_u_buf),
                entry_buf(1, &emitted_buf),
                entry_buf(2, &dist_buf),
                entry_buf(3, &out_hdr_buf),
                entry_buf(4, &out_rgba8_buf),
                entry_buf(5, &out_rgba16_buf),
            ],
        });

        let rb8 = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rb8"),
            size: (out_px * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let rb16 = need_rgba16.then(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rb16"),
                size: (out_px * 8) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let rbhdr = need_hdr_linear.then(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rbhdr"),
                size: (out_px * 16) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });

        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_sensor);
            pass.set_bind_group(0, &bg_sensor, &[]);
            pass.dispatch_workgroups(ow.div_ceil(8), oh.div_ceil(8), 1);
        }
        enc.copy_buffer_to_buffer(&out_rgba8_buf, 0, &rb8, 0, (out_px * 4) as u64);
        if let Some(b) = &rb16 {
            enc.copy_buffer_to_buffer(&out_rgba16_buf, 0, b, 0, (out_px * 8) as u64);
        }
        if let Some(b) = &rbhdr {
            enc.copy_buffer_to_buffer(&out_hdr_buf, 0, b, 0, (out_px * 16) as u64);
        }
        self.queue.submit(Some(enc.finish()));

        let rgba8: Vec<u8> = readback_vec(&self.device, &rb8)?;
        let rgba16 = match &rb16 {
            Some(b) => Some(readback_vec::<u16>(&self.device, b)?),
            None => None,
        };
        let hdr_linear_rec2020 = match &rbhdr {
            Some(b) => Some(readback_vec::<[f32; 4]>(&self.device, b)?),
            None => None,
        };

        Ok(RenderOutput {
            width: ow,
            height: oh,
            rgba8,
            rgba16,
            hdr_linear_rec2020,
            gain_map_grid: None,
        })
    }
}

fn eval_distortion_uv_cpu_with_zoom(
    uv: [f32; 2],
    sw: u32,
    sh: u32,
    distortion: Option<&photon_core::distortion::LensDistortionModel>,
    strength: f32,
    zoom_in: f32,
) -> (f32, f32) {
    let Some(d) = distortion else {
        return (uv[0], uv[1]);
    };
    if strength.abs() <= 1e-6 || d.radial_scale_lut.len() < 2 {
        return (uv[0], uv[1]);
    }
    let aspect_w = sw.max(1) as f32;
    let aspect_h = sh.max(1) as f32;
    let z = zoom_in.clamp(0.5, 1.0);
    let eff_uv = [
        d.center[0] + (uv[0] - d.center[0]) * z,
        d.center[1] + (uv[1] - d.center[1]) * z,
    ];
    let warped = d.eval_warped_uv_raw(eff_uv, aspect_w, aspect_h, strength);
    (warped[0], warped[1])
}

fn eval_distortion_uv_cpu(
    uv: [f32; 2],
    sw: u32,
    sh: u32,
    distortion: Option<&photon_core::distortion::LensDistortionModel>,
    strength: f32,
) -> (f32, f32) {
    let zoom_in = distortion
        .map(|d| d.compute_inscribe_zoom(sw.max(1) as f32, sh.max(1) as f32, strength))
        .unwrap_or(1.0);
    eval_distortion_uv_cpu_with_zoom(uv, sw, sh, distortion, strength, zoom_in)
}

fn crop_decoded_exact(
    src: &DecodedImage,
    x0: u32,
    y0: u32,
    cw: u32,
    ch: u32,
) -> DecodedImage {
    let sw = src.width as usize;
    let x0u = x0 as usize;
    let y0u = y0 as usize;
    let cwu = cw as usize;
    let chu = ch as usize;
    let mut pixels = Vec::with_capacity(cwu * chu);
    for dy in 0..chu {
        let row_start = (y0u + dy) * sw + x0u;
        pixels.extend_from_slice(&src.linear_rec2020[row_start..row_start + cwu]);
    }
    DecodedImage {
        width: cw,
        height: ch,
        linear_rec2020: pixels,
        distortion: src.distortion.clone(),
        detected_color_space: src.detected_color_space,
        camera_make: src.camera_make.clone(),
        camera_model: src.camera_model.clone(),
        is_raw: src.is_raw,
    }
}

fn resample_decoded_subrect(
    src: &DecodedImage,
    sub_x0: f32,
    sub_y0: f32,
    sub_w: f32,
    sub_h: f32,
    dst_w: u32,
    dst_h: u32,
) -> DecodedImage {
    let sw = src.width.max(1);
    let sh = src.height.max(1);
    let dw = dst_w.max(1);
    let dh = dst_h.max(1);
    let sw_us = sw as usize;
    let step_x = (sub_w * sw as f32) / dw as f32;
    let step_y = (sub_h * sh as f32) / dh as f32;
    let multi_tap = step_x > 1.8 || step_y > 1.8;

    let sample_bilinear = |fx: f32, fy: f32| -> [f32; 3] {
        let cx = fx.clamp(0.0, (sw - 1) as f32);
        let cy = fy.clamp(0.0, (sh - 1) as f32);
        let x0 = (cx.floor() as usize).min(sw_us.saturating_sub(2));
        let y0 = (cy.floor() as usize).min((sh as usize).saturating_sub(2));
        let x1 = (x0 + 1).min(sw_us - 1);
        let y1 = (y0 + 1).min(sh as usize - 1);
        let tx = cx - x0 as f32;
        let ty = cy - y0 as f32;
        let p00 = src.linear_rec2020[y0 * sw_us + x0];
        let p10 = src.linear_rec2020[y0 * sw_us + x1];
        let p01 = src.linear_rec2020[y1 * sw_us + x0];
        let p11 = src.linear_rec2020[y1 * sw_us + x1];
        [
            (p00[0] * (1.0 - tx) + p10[0] * tx) * (1.0 - ty)
                + (p01[0] * (1.0 - tx) + p11[0] * tx) * ty,
            (p00[1] * (1.0 - tx) + p10[1] * tx) * (1.0 - ty)
                + (p01[1] * (1.0 - tx) + p11[1] * tx) * ty,
            (p00[2] * (1.0 - tx) + p10[2] * tx) * (1.0 - ty)
                + (p01[2] * (1.0 - tx) + p11[2] * tx) * ty,
        ]
    };

    let pixels: Vec<[f32; 3]> = (0..dh)
        .into_par_iter()
        .flat_map_iter(|dy| {
            let v = sub_y0 + ((dy as f32 + 0.5) / dh as f32) * sub_h;
            let fy = v * (sh - 1) as f32;
            (0..dw).map(move |dx| {
                let u = sub_x0 + ((dx as f32 + 0.5) / dw as f32) * sub_w;
                let fx = u * (sw - 1) as f32;
                if multi_tap {
                    let mut acc = [0.0_f32; 3];
                    for oy in [-0.25_f32, 0.25] {
                        for ox in [-0.25_f32, 0.25] {
                            let s = sample_bilinear(fx + ox * step_x, fy + oy * step_y);
                            acc[0] += s[0];
                            acc[1] += s[1];
                            acc[2] += s[2];
                        }
                    }
                    [acc[0] * 0.25, acc[1] * 0.25, acc[2] * 0.25]
                } else {
                    sample_bilinear(fx, fy)
                }
            })
        })
        .collect();

    DecodedImage {
        width: dw,
        height: dh,
        linear_rec2020: pixels,
        is_raw: src.is_raw,
        camera_make: src.camera_make.clone(),
        camera_model: src.camera_model.clone(),
        distortion: src.distortion.clone(),
        detected_color_space: src.detected_color_space,
    }
}

/// Scale-invariant P98-Winsorized power-mean (p = 0.6) luminance estimator.
/// Matches GPU `luma_hist_reduce` + `luma_reduce` bit-for-bit in histogram geometry:
/// 256 bins over [-24, +24] EV with intra-bin linear interpolation for P98.
fn compute_winsorized_power_mean_luma_from_iter<F>(len: usize, luma_at: F) -> f32
where
    F: Fn(usize) -> f32 + Sync,
{
    if len == 0 {
        return 0.0;
    }
    // Round 183 (v1.3.3): For >2MP full-res exports, sample deterministically (~1M pixels)
    // to slash memory-bus pressure and CPU time while keeping exposure drift < 0.001 EV.
    let stride = if len > 2_000_000 {
        (len / 1_000_000).max(1)
    } else {
        1
    };
    let sample_count = len.div_ceil(stride);
    let hist = (0..sample_count)
        .into_par_iter()
        .fold(
            || [0u32; 256],
            |mut acc, s| {
                let i = s * stride;
                let y = luma_at(i).max(0.0);
                let ev = if y <= 5.9604645e-8 {
                    -24.0
                } else {
                    y.log2().clamp(-24.0, 23.9999)
                };
                let bin = (((ev + 24.0) * (256.0 / 48.0)).floor() as usize).min(255);
                acc[bin] = acc[bin].saturating_add(1);
                acc
            },
        )
        .reduce(
            || [0u32; 256],
            |mut a, b| {
                for k in 0..256 {
                    a[k] = a[k].saturating_add(b[k]);
                }
                a
            },
        );

    let target = (sample_count as f32 * 0.98).max(1.0);
    let mut cum = 0.0_f32;
    let mut cap_y = 1.0_f32;
    for (b, &cnt) in hist.iter().enumerate() {
        let c = cnt as f32;
        let next_cum = cum + c;
        if next_cum >= target || b == 255 {
            let frac = ((target - cum) / c.max(1.0)).clamp(0.0, 1.0);
            let ev_p98 = -24.0 + (b as f32 + frac) * (48.0 / 256.0);
            cap_y = ev_p98.exp2();
            break;
        }
        cum = next_cum;
    }
    let cap_y = cap_y.max(1e-9);

    let sum_p: f64 = (0..sample_count)
        .into_par_iter()
        .map(|s| {
            let i = s * stride;
            let y_c = luma_at(i).max(0.0).min(cap_y);
            if y_c > 0.0 {
                (y_c.powf(0.6)) as f64
            } else {
                0.0
            }
        })
        .sum();
    let mean_p = (sum_p / sample_count as f64) as f32;
    if mean_p > 0.0 && mean_p.is_finite() {
        mean_p.powf(1.0 / 0.6)
    } else {
        0.0
    }
}

fn compute_winsorized_power_mean_luma_rec2020(pixels: &[[f32; 4]]) -> f32 {
    compute_winsorized_power_mean_luma_from_iter(pixels.len(), |i| {
        let p = pixels[i];
        (0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2]).max(0.0)
    })
}

/// Computes the original (ungraded, pre-exposure_ev) scene's P98-Winsorized power-mean
/// Rec.2020 luminance. Used as the brightness anchor for Print "Lock Original"
/// (`AutoExposureMode::SceneAverage`) so adjusting Restore light intensity keeps final
/// projected brightness aligned to the original image rather than forcing scenes to 0.184.
pub fn compute_original_meter_luma(img: &DecodedImage) -> f32 {
    let mean_y = compute_winsorized_power_mean_luma_from_iter(img.linear_rec2020.len(), |i| {
        let p = img.linear_rec2020[i];
        (0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2]).max(0.0)
    });
    if mean_y > 1e-9 && mean_y.is_finite() {
        mean_y.clamp(1e-6, 1e6)
    } else {
        0.184
    }
}

/// Round 211: Computes the projection-stage exposure EV offset needed to compensate
/// Restore `SceneAverage` (normalized to 0.184) + Print `Lock Restore` (locked to 0.184)
/// back to the imported image's original P98-Winsorized power-mean luminance.
pub fn compute_original_brightness_ev(img: &DecodedImage) -> f32 {
    let orig_y = compute_original_meter_luma(img);
    if orig_y > 1e-9 && orig_y.is_finite() {
        (orig_y / 0.184_f32).log2().clamp(-5.0, 5.0)
    } else {
        0.0
    }
}

/// Target Rec.2020 luminance for Print "Lock Restore" (`AutoExposureMode::SceneAverage`):
/// - When Restore uses `InputMeteringMode::SceneAverage`, locks to Scene Average 0 EV (0.184).
/// - When Restore uses `InputMeteringMode::Manual`, locks to Original Exposure 0 EV.
pub fn compute_print_lock_restore_target_luma(img: &DecodedImage, doc: &EditDocument) -> f32 {
    if doc.input.auto_exposure_mode == InputMeteringMode::SceneAverage {
        0.184
    } else {
        compute_original_meter_luma(img)
    }
}

/// Round 204: Computes the projection-stage spot metering EV delta on an emitted lightplate
/// (`Rec.2020` linear `emitted` buffer) at normalized `(norm_x, norm_y)` with circular radius
/// `radius_frac` of `min(width, height)`, relative to `target_y` (0.184 under Lock Restore).
/// Positive EV means the tapped spot is darker than `target_y` and should be brightened.
pub fn compute_spot_meter_delta_ev(
    emitted: &[[f32; 4]],
    width: u32,
    height: u32,
    norm_x: f32,
    norm_y: f32,
    radius_frac: f32,
    target_y: f32,
) -> f32 {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || emitted.len() < w * h || !target_y.is_finite() || target_y <= 1e-9 {
        return 0.0;
    }
    let global_y = compute_winsorized_power_mean_luma_rec2020(emitted);
    let auto_gain = if global_y > 1e-9 && global_y.is_finite() {
        (target_y / global_y).clamp(1.0 / 1024.0, 1024.0)
    } else {
        1.0
    };
    let nx = if norm_x.is_finite() { norm_x.clamp(0.0, 1.0) } else { 0.5 };
    let ny = if norm_y.is_finite() { norm_y.clamp(0.0, 1.0) } else { 0.5 };
    let rf = if radius_frac.is_finite() { radius_frac.clamp(0.02, 0.5) } else { 0.15 };

    let cx = nx * (w.saturating_sub(1) as f32);
    let cy = ny * (h.saturating_sub(1) as f32);
    let r = (w.min(h) as f32 * rf).max(2.0);
    let r2 = r * r;

    let x0 = (cx - r).floor().max(0.0) as usize;
    let x1 = (cx + r).ceil().min((w - 1) as f32) as usize;
    let y0 = (cy - r).floor().max(0.0) as usize;
    let y1 = (cy + r).ceil().min((h - 1) as f32) as usize;

    let mut spot_lumas: Vec<f32> = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)).min(65536));
    for y in y0..=y1 {
        let dy = y as f32 - cy;
        let dy2 = dy * dy;
        let row = y * w;
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            if dx * dx + dy2 <= r2 {
                let p = emitted[row + x];
                let y_lin = (0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2]).max(0.0)
                    * auto_gain;
                spot_lumas.push(y_lin);
            }
        }
    }
    if spot_lumas.is_empty() {
        return 0.0;
    }
    let spot_y = compute_winsorized_power_mean_luma_from_iter(spot_lumas.len(), |i| spot_lumas[i]);
    if spot_y <= 1e-9 || !spot_y.is_finite() {
        return 0.0;
    }
    (target_y / spot_y.max(1e-6)).log2().clamp(-5.0, 5.0)
}

pub fn compute_input_meter_gain(img: &DecodedImage, doc: &EditDocument) -> f32 {
    if doc.input.auto_exposure_mode == InputMeteringMode::Manual {
        return 1.0;
    }
    let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
    let mean_y = compute_winsorized_power_mean_luma_from_iter(img.linear_rec2020.len(), |i| {
        let p = img.linear_rec2020[i];
        let r = (wb_m[0][0] * p[0] + wb_m[0][1] * p[1] + wb_m[0][2] * p[2]).max(0.0);
        let g = (wb_m[1][0] * p[0] + wb_m[1][1] * p[1] + wb_m[1][2] * p[2]).max(0.0);
        let b = (wb_m[2][0] * p[0] + wb_m[2][1] * p[1] + wb_m[2][2] * p[2]).max(0.0);
        (0.26270021 * r + 0.67799807 * g + 0.05930172 * b).max(0.0)
    });
    if mean_y > 1e-9 && mean_y.is_finite() {
        (0.184 / mean_y).clamp(1.0 / 1024.0, 1024.0)
    } else {
        1.0
    }
}

/// Renders an ungraded original preview (clean neutral DRT) oriented by `quarter_turns` (0..3).
pub fn render_original_preview_oriented(img: &DecodedImage, quarter_turns: i32) -> RenderOutput {
    let q = quarter_turns.rem_euclid(4) as usize;
    let sw = img.width as usize;
    let sh = img.height as usize;
    let (ow, oh) = if q & 1 == 1 {
        (img.height, img.width)
    } else {
        (img.width, img.height)
    };
    let owu = ow as usize;
    let ohu = oh as usize;

    let rgba8: Vec<u8> = (0..ohu)
        .into_par_iter()
        .flat_map_iter(|oy| {
            (0..owu).flat_map(move |ox| {
                let (sx, sy) = match q {
                    1 => (oy, sh.saturating_sub(1).saturating_sub(ox)),
                    2 => (
                        sw.saturating_sub(1).saturating_sub(ox),
                        sh.saturating_sub(1).saturating_sub(oy),
                    ),
                    3 => (sw.saturating_sub(1).saturating_sub(oy), ox),
                    _ => (ox, oy),
                };
                let rec = img.linear_rec2020[sy * sw + sx];
                let disp = map_rec2020_to_target_cs_cpu(agx_drt_rec2020_cpu(rec, 11.0), OutputColorSpace::SRgb);
                let r = (srgb_oetf(disp[0]) * 255.0).round().clamp(0.0, 255.0) as u8;
                let g = (srgb_oetf(disp[1]) * 255.0).round().clamp(0.0, 255.0) as u8;
                let b = (srgb_oetf(disp[2]) * 255.0).round().clamp(0.0, 255.0) as u8;
                [r, g, b, 255]
            })
        })
        .collect();
    RenderOutput {
        width: ow,
        height: oh,
        rgba8,
        rgba16: None,
        hdr_linear_rec2020: None,
        gain_map_grid: None,
    }
}

/// Renders an ungraded original preview (clean neutral DRT) for eyedropper and long-press comparison.
pub fn render_original_preview(img: &DecodedImage) -> RenderOutput {
    render_original_preview_oriented(img, 0)
}

fn srgb_oetf_lut() -> &'static [f32; 4097] {
    static LUT: std::sync::OnceLock<[f32; 4097]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0.0_f32; 4097];
        for (i, slot) in t.iter_mut().enumerate() {
            let v = i as f32 / 4096.0;
            *slot = if v <= 0.0031308 {
                12.92 * v
            } else {
                1.055 * v.powf(1.0 / 2.4) - 0.055
            };
        }
        t
    })
}

#[inline(always)]
fn srgb_oetf_fast(v: f32, lut: &[f32; 4097]) -> f32 {
    if v <= 0.0031308 {
        return 12.92 * v.max(0.0);
    }
    if v >= 1.0 {
        return 1.0;
    }
    let pos = v * 4096.0;
    let i0 = pos as usize;
    let t = pos - i0 as f32;
    let a = lut[i0];
    a + (lut[i0 + 1] - a) * t
}

fn srgb_u8_linear_lut_gpu() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0.0_f32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let x = i as f32 / 255.0;
            *slot = if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            };
        }
        t
    })
}

/// Fast 4097-entry log2-spaced lookup table for `neutral_drt_channel_cpu(x, dr_stops)` covering
/// `log2(x) in [-20.0, +10.0]` (`1e-6 .. 1024.0`), eliminating 150M+ scalar `powf` calls on 50MP exports.
struct DrtFastLut {
    table: Vec<f32>,
    inv_step: f32,
}

impl DrtFastLut {
    const LOG_MIN: f32 = -20.0;
    const LOG_MAX: f32 = 10.0;
    const SAMPLES: usize = 4096;

    fn new(dr_stops: f32) -> Self {
        let span = Self::LOG_MAX - Self::LOG_MIN;
        let inv_step = (Self::SAMPLES as f32) / span;
        let mut table = Vec::with_capacity(Self::SAMPLES + 1);
        for i in 0..=Self::SAMPLES {
            let lx = Self::LOG_MIN + (i as f32) / inv_step;
            table.push(neutral_drt_channel_cpu(lx.exp2(), dr_stops));
        }
        Self { table, inv_step }
    }

    #[inline(always)]
    fn eval(&self, x: f32) -> f32 {
        if x <= 1e-6 {
            return 0.0;
        }
        if x >= 1024.0 {
            return self.table[Self::SAMPLES];
        }
        let lx = fast_log2_pos(x);
        if lx <= Self::LOG_MIN {
            return 0.0;
        }
        let pos = ((lx - Self::LOG_MIN) * self.inv_step).min(Self::SAMPLES as f32);
        let i0 = (pos as usize).min(Self::SAMPLES - 1);
        let t = pos - i0 as f32;
        let a = self.table[i0];
        a + (self.table[i0 + 1] - a) * t
    }
}

#[inline(always)]
fn fast_log2_pos(x: f32) -> f32 {
    let bits = x.to_bits();
    let exp = ((bits >> 23) as i32) - 127;
    let m = f32::from_bits((bits & 0x007F_FFFF) | 0x3F80_0000);
    // Minimax polynomial for log2(m) on [1, 2), max error < 2e-4 (~0.0002 EV)
    let u = m - 1.0;
    let log2_m = u * (1.4425 - u * (0.7152 - u * (0.4320 - u * 0.1930)));
    (exp as f32) + log2_m
}

fn build_gain_map_grid_from_hdr(
    ow: u32,
    oh: u32,
    rgba8: &[u8],
    hdr_linear_rec2020: &[[f32; 4]],
    cs: OutputColorSpace,
) -> photon_core::export::GainMapGrid {
    let wu = ow as usize;
    let hu = oh as usize;
    let (gw, gh) = photon_core::export::compute_gain_map_dims(ow, oh);
    let gwu = gw as usize;
    let ghu = gh as usize;
    let srgb_lut = srgb_u8_linear_lut_gpu();
    let (ly_r, ly_g, ly_b) = match cs {
        OutputColorSpace::SRgb => (0.2126_f32, 0.7152, 0.0722),
        OutputColorSpace::DisplayP3 => (0.22897_f32, 0.69174, 0.07929),
        OutputColorSpace::Rec2020 => (0.26270_f32, 0.67800, 0.05930),
    };

    let rows: Vec<(Vec<f32>, Vec<f32>)> = (0..ghu)
        .into_par_iter()
        .map(|gy| {
            let y0 = (gy * hu) / ghu;
            let y1 = (((gy + 1) * hu) / ghu).max(y0 + 1).min(hu);
            let mut hdr_row = Vec::with_capacity(gwu);
            let mut sdr_row = Vec::with_capacity(gwu);
            for gx in 0..gwu {
                let x0 = (gx * wu) / gwu;
                let x1 = (((gx + 1) * wu) / gwu).max(x0 + 1).min(wu);
                let mut sum_h = 0.0_f32;
                let mut sum_s = 0.0_f32;
                let mut cnt = 0_usize;
                for sy in y0..y1 {
                    let row_off = sy * wu;
                    for sx in x0..x1 {
                        let idx = row_off + sx;
                        let h = hdr_linear_rec2020[idx];
                        sum_h += (0.26270021 * h[0] + 0.67799807 * h[1] + 0.05930172 * h[2]).max(0.0);
                        let p = idx * 4;
                        let sr = srgb_lut[rgba8[p] as usize];
                        let sg = srgb_lut[rgba8[p + 1] as usize];
                        let sb = srgb_lut[rgba8[p + 2] as usize];
                        sum_s += (ly_r * sr + ly_g * sg + ly_b * sb).max(0.0);
                        cnt += 1;
                    }
                }
                let inv = 1.0 / cnt.max(1) as f32;
                hdr_row.push(sum_h * inv);
                sdr_row.push(sum_s * inv);
            }
            (hdr_row, sdr_row)
        })
        .collect();

    let mut hdr_luma = Vec::with_capacity(gwu * ghu);
    let mut sdr_luma = Vec::with_capacity(gwu * ghu);
    for (hr, sr) in rows {
        hdr_luma.extend_from_slice(&hr);
        sdr_luma.extend_from_slice(&sr);
    }
    photon_core::export::GainMapGrid {
        width: gw,
        height: gh,
        hdr_luma,
        sdr_luma,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_sensor_cpu_parallel(
    img: &DecodedImage,
    doc: &EditDocument,
    emitted_full: &[[f32; 4]],
    sw: u32,
    sh: u32,
    ow: u32,
    oh: u32,
    total_gain: f32,
    need_rgba16: bool,
    need_hdr_linear: bool,
    need_gain_map_grid: bool,
) -> RenderOutput {
    let dr_stops = doc.print.dynamic_range_stops.clamp(3.0, 32.0);
    let res_scale = doc.print.resolution_scale.clamp(0.1, 2.0);
    let (cl, ct, cw, ch_crop) = doc.print.effective_crop();
    let (q_turns, fine_deg) = doc.print.effective_rotation();
    let (rot_w, rot_h) = if q_turns & 1 == 1 { (sh, sw) } else { (sw, sh) };
    let rot_rad = fine_deg.to_radians();
    let cs_r = rot_rad.cos();
    let sn_r = rot_rad.sin();
    let aspect = rot_w as f32 / (rot_h as f32).max(1.0);
    let dist_strength = doc.print.distortion_strength.clamp(0.0, 1.5);
    let dist_zoom_in = img
        .distortion
        .as_ref()
        .map(|d| d.compute_inscribe_zoom(sw.max(1) as f32, sh.max(1) as f32, dist_strength))
        .unwrap_or(1.0);
    let cs = doc.print.output_color_space;
    let is_pure_quarter_turn = fine_deg.abs() <= 1e-5
        && (res_scale - 1.0).abs() <= 1e-4
        && cl.abs() <= 1e-6
        && ct.abs() <= 1e-6
        && (cw - 1.0).abs() <= 1e-6
        && (ch_crop - 1.0).abs() <= 1e-6
        && (dist_strength <= 1e-5 || img.distortion.is_none())
        && ow == rot_w
        && oh == rot_h;

    let oetf_lut = srgb_oetf_lut();
    let drt_lut = DrtFastLut::new(dr_stops);
    let srgb_lin_lut = srgb_u8_linear_lut_gpu();
    let (ly_r, ly_g, ly_b) = match cs {
        OutputColorSpace::SRgb => (0.2126_f32, 0.7152, 0.0722),
        OutputColorSpace::DisplayP3 => (0.22897_f32, 0.69174, 0.07929),
        OutputColorSpace::Rec2020 => (0.26270_f32, 0.67800, 0.05930),
    };

    let sample_emitted = |u: f32, v: f32| -> [f32; 3] {
        let fx = u.clamp(0.0, 1.0) * (sw - 1) as f32;
        let fy = v.clamp(0.0, 1.0) * (sh - 1) as f32;
        let x0 = (fx.floor() as usize).min((sw as usize).saturating_sub(2));
        let y0 = (fy.floor() as usize).min((sh as usize).saturating_sub(2));
        let x1 = (x0 + 1).min(sw as usize - 1);
        let y1 = (y0 + 1).min(sh as usize - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let p00 = emitted_full[y0 * sw as usize + x0];
        let p10 = emitted_full[y0 * sw as usize + x1];
        let p01 = emitted_full[y1 * sw as usize + x0];
        let p11 = emitted_full[y1 * sw as usize + x1];
        let mut out = [0.0_f32; 3];
        for c in 0..3 {
            let top = p00[c] * (1.0 - tx) + p10[c] * tx;
            let bot = p01[c] * (1.0 - tx) + p11[c] * tx;
            out[c] = top * (1.0 - ty) + bot * ty;
        }
        out
    };

    let sample_emitted_catmull_rom = |u: f32, v: f32| -> [f32; 3] {
        let fx = u.clamp(0.0, 1.0) * (sw - 1) as f32;
        let fy = v.clamp(0.0, 1.0) * (sh - 1) as f32;
        let ix = fx.floor() as isize;
        let iy = fy.floor() as isize;
        let tx = fx - ix as f32;
        let ty = fy - iy as f32;
        let cr = |t: f32| -> [f32; 4] {
            let t2 = t * t;
            let t3 = t2 * t;
            [
                -0.5 * t + t2 - 0.5 * t3,
                1.0 - 2.5 * t2 + 1.5 * t3,
                0.5 * t + 2.0 * t2 - 1.5 * t3,
                -0.5 * t2 + 0.5 * t3,
            ]
        };
        let wx = cr(tx);
        let wy = cr(ty);
        let max_x = (sw as isize) - 1;
        let max_y = (sh as isize) - 1;
        let mut acc = [0.0_f32; 3];
        for j in -1_isize..=2 {
            let yy = (iy + j).clamp(0, max_y) as usize;
            let wj = wy[(j + 1) as usize];
            let mut row_acc = [0.0_f32; 3];
            for i in -1_isize..=2 {
                let xx = (ix + i).clamp(0, max_x) as usize;
                let wi = wx[(i + 1) as usize];
                let p = emitted_full[yy * sw as usize + xx];
                row_acc[0] += p[0] * wi;
                row_acc[1] += p[1] * wi;
                row_acc[2] += p[2] * wi;
            }
            acc[0] += row_acc[0] * wj;
            acc[1] += row_acc[1] * wj;
            acc[2] += row_acc[2] * wj;
        }
        [acc[0].max(0.0), acc[1].max(0.0), acc[2].max(0.0)]
    };

    #[inline(always)]
    fn agx_fast(rec: [f32; 3], drt_lut: &DrtFastLut) -> [f32; 3] {
        let s = [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)];
        let i0 = (0.92 * s[0] + 0.05 * s[1] + 0.03 * s[2]).max(0.0);
        let i1 = (0.04 * s[0] + 0.92 * s[1] + 0.04 * s[2]).max(0.0);
        let i2 = (0.02 * s[0] + 0.05 * s[1] + 0.93 * s[2]).max(0.0);
        let d0 = drt_lut.eval(i0);
        let d1 = drt_lut.eval(i1);
        let d2 = drt_lut.eval(i2);
        [
            (1.09016603 * d0 - 0.05747126 * d1 - 0.03269476 * d2).clamp(0.0, 1.0),
            (-0.04648787 * d0 + 1.09195402 * d1 - 0.04546616 * d2).clamp(0.0, 1.0),
            (-0.02094508 * d0 - 0.05747126 * d1 + 1.07841635 * d2).clamp(0.0, 1.0),
        ]
    }

    let sample_row_px = |oy: u32, ox: u32| -> [f32; 3] {
        if is_pure_quarter_turn {
            let swu = sw as usize;
            let shu = sh as usize;
            let (sx, sy) = match q_turns & 3 {
                1 => (oy as usize, shu.saturating_sub(1).saturating_sub(ox as usize)),
                2 => (
                    swu.saturating_sub(1).saturating_sub(ox as usize),
                    shu.saturating_sub(1).saturating_sub(oy as usize),
                ),
                3 => (swu.saturating_sub(1).saturating_sub(oy as usize), ox as usize),
                _ => (ox as usize, oy as usize),
            };
            let p = emitted_full[sy * swu + sx];
            return [p[0], p[1], p[2]];
        }
        let v = (oy as f32 + 0.5) / oh as f32;
        let u = (ox as f32 + 0.5) / ow as f32;
        let cu = cl + u * cw;
        let cv = ct + v * ch_crop;
        let (ou, ov) = if rot_rad.abs() > 1e-6 {
            let px = (cu - 0.5) * aspect;
            let py = cv - 0.5;
            let rpx = px * cs_r + py * sn_r;
            let rpy = -px * sn_r + py * cs_r;
            (rpx / aspect + 0.5, rpy + 0.5)
        } else {
            (cu, cv)
        };
        let (bu, bv) = match q_turns {
            1 => (ov, 1.0 - ou),
            2 => (1.0 - ou, 1.0 - ov),
            3 => (1.0 - ov, ou),
            _ => (ou, ov),
        };
        let (su, sv) = eval_distortion_uv_cpu_with_zoom(
            [bu, bv],
            sw,
            sh,
            img.distortion.as_ref(),
            dist_strength,
            dist_zoom_in,
        );
        if res_scale < 0.98 {
            let step_u = cw / (ow as f32).max(1.0);
            let step_v = ch_crop / (oh as f32).max(1.0);
            let mut acc = [0.0_f32; 3];
            for sy in -1..=1 {
                for sx in -1..=1 {
                    let s = sample_emitted(
                        su + sx as f32 * step_u * 0.35,
                        sv + sy as f32 * step_v * 0.35,
                    );
                    acc[0] += s[0];
                    acc[1] += s[1];
                    acc[2] += s[2];
                }
            }
            [acc[0] / 9.0, acc[1] / 9.0, acc[2] / 9.0]
        } else if dist_strength.abs() > 1e-6 || rot_rad.abs() > 1e-6 {
            sample_emitted_catmull_rom(su, sv)
        } else {
            sample_emitted(su, sv)
        }
    };

    let owu = ow as usize;
    let ohu = oh as usize;
    let out_px = owu * ohu;
    let mut rgba8 = vec![0u8; out_px * 4];
    let mut rgba16 = need_rgba16.then(|| vec![0u16; out_px * 4]);
    let mut hdr_linear_rec2020 = need_hdr_linear.then(|| vec![[0.0_f32; 4]; out_px]);

    let gain_map_grid = if need_gain_map_grid && !need_rgba16 && !need_hdr_linear {
        let (gw, gh) = photon_core::export::compute_gain_map_dims(ow, oh);
        let gwu = gw as usize;
        let ghu = gh as usize;

        // Partition `rgba8` disjointly by GainMap row groups [oy0..oy1) for lock-free parallel writes
        // + direct GainMap luma accumulation (zero 800 MB hdr_linear_rec2020 buffer).
        let mut bands: Vec<(usize, u32, u32, &mut [u8])> = Vec::with_capacity(ghu);
        let mut rest = rgba8.as_mut_slice();
        let mut cur_y = 0_usize;
        for gy in 0..ghu {
            let oy0 = cur_y;
            let oy1 = (((gy + 1) * ohu) / ghu).max(oy0).min(ohu);
            let rows_cnt = oy1 - oy0;
            let (head, tail) = rest.split_at_mut(rows_cnt * owu * 4);
            rest = tail;
            cur_y = oy1;
            bands.push((gy, oy0 as u32, oy1 as u32, head));
        }

        let mut gx_of_ox: Vec<usize> = Vec::with_capacity(owu);
        for ox in 0..owu {
            gx_of_ox.push(((ox * gwu) / owu).min(gwu - 1));
        }
        let gx_map = &gx_of_ox;

        let band_lumas: Vec<(Vec<f32>, Vec<f32>)> = bands
            .into_par_iter()
            .map(|(_gy, oy0, oy1, band8)| {
                let mut h_sum = vec![0.0_f32; gwu];
                let mut s_sum = vec![0.0_f32; gwu];
                let mut cnts = vec![0_u32; gwu];
                for oy in oy0..oy1 {
                    let row_idx = (oy - oy0) as usize;
                    let row8 = &mut band8[row_idx * owu * 4..(row_idx + 1) * owu * 4];
                    for ox in 0..owu {
                        let rec = sample_row_px(oy, ox as u32);
                        let hdr = [rec[0] * total_gain, rec[1] * total_gain, rec[2] * total_gain];
                        let disp = agx_fast(hdr, &drt_lut);
                        let out_lin = map_rec2020_to_target_cs_cpu(disp, cs);
                        let e0 = srgb_oetf_fast(out_lin[0], oetf_lut);
                        let e1 = srgb_oetf_fast(out_lin[1], oetf_lut);
                        let e2 = srgb_oetf_fast(out_lin[2], oetf_lut);

                        let n0 = (52.9829189_f32
                            * ((ox as f32 * 0.06711056 + oy as f32 * 0.00583715).fract()))
                        .fract();
                        let n1 = (52.9829189_f32
                            * (((ox as f32 + 1.7) * 0.06711056 + (oy as f32 + 3.1) * 0.00583715)
                                .fract()))
                        .fract();
                        let dither = (n0 - n1) / 255.0;

                        let r8 = ((e0 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                        let g8 = ((e1 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                        let b8 = ((e2 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                        let base = ox * 4;
                        row8[base] = r8;
                        row8[base + 1] = g8;
                        row8[base + 2] = b8;
                        row8[base + 3] = 255;

                        let gx = gx_map[ox];
                        h_sum[gx] +=
                            (0.26270021 * hdr[0] + 0.67799807 * hdr[1] + 0.05930172 * hdr[2]).max(0.0);
                        s_sum[gx] += (ly_r * srgb_lin_lut[r8 as usize]
                            + ly_g * srgb_lin_lut[g8 as usize]
                            + ly_b * srgb_lin_lut[b8 as usize])
                            .max(0.0);
                        cnts[gx] += 1;
                    }
                }
                for gx in 0..gwu {
                    let inv = 1.0 / cnts[gx].max(1) as f32;
                    h_sum[gx] *= inv;
                    s_sum[gx] *= inv;
                }
                (h_sum, s_sum)
            })
            .collect();

        let mut hdr_luma = Vec::with_capacity(gwu * ghu);
        let mut sdr_luma = Vec::with_capacity(gwu * ghu);
        for (hr, sr) in band_lumas {
            hdr_luma.extend_from_slice(&hr);
            sdr_luma.extend_from_slice(&sr);
        }
        Some(photon_core::export::GainMapGrid {
            width: gw,
            height: gh,
            hdr_luma,
            sdr_luma,
        })
    } else {
        let row8_iter = rgba8.par_chunks_mut(owu * 4).enumerate();
        match (rgba16.as_mut(), hdr_linear_rec2020.as_mut()) {
            (Some(dst16), Some(dsth)) => {
                row8_iter
                    .zip(dst16.par_chunks_mut(owu * 4))
                    .zip(dsth.par_chunks_mut(owu))
                    .for_each(|(((oy, r8), r16), rh)| {
                        let oyu = oy as u32;
                        for ox in 0..owu {
                            let rec = sample_row_px(oyu, ox as u32);
                            let hdr = [rec[0] * total_gain, rec[1] * total_gain, rec[2] * total_gain];
                            let disp = agx_drt_rec2020_cpu(hdr, dr_stops);
                            let out_lin = map_rec2020_to_target_cs_cpu(disp, cs);
                            let e0 = srgb_oetf(out_lin[0]);
                            let e1 = srgb_oetf(out_lin[1]);
                            let e2 = srgb_oetf(out_lin[2]);
                            let n0 = (52.9829189_f32
                                * ((ox as f32 * 0.06711056 + oy as f32 * 0.00583715).fract()))
                            .fract();
                            let n1 = (52.9829189_f32
                                * (((ox as f32 + 1.7) * 0.06711056 + (oy as f32 + 3.1) * 0.00583715)
                                    .fract()))
                            .fract();
                            let dither = (n0 - n1) / 255.0;
                            let b = ox * 4;
                            r8[b] = ((e0 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 1] = ((e1 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 2] = ((e2 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 3] = 255;
                            r16[b] = (e0.clamp(0.0, 1.0) * 65535.0).round() as u16;
                            r16[b + 1] = (e1.clamp(0.0, 1.0) * 65535.0).round() as u16;
                            r16[b + 2] = (e2.clamp(0.0, 1.0) * 65535.0).round() as u16;
                            r16[b + 3] = 65535;
                            rh[ox] = [hdr[0], hdr[1], hdr[2], 1.0];
                        }
                    });
            }
            (Some(dst16), None) => {
                row8_iter
                    .zip(dst16.par_chunks_mut(owu * 4))
                    .for_each(|((oy, r8), r16)| {
                        let oyu = oy as u32;
                        for ox in 0..owu {
                            let rec = sample_row_px(oyu, ox as u32);
                            let hdr = [rec[0] * total_gain, rec[1] * total_gain, rec[2] * total_gain];
                            let disp = agx_drt_rec2020_cpu(hdr, dr_stops);
                            let out_lin = map_rec2020_to_target_cs_cpu(disp, cs);
                            let e0 = srgb_oetf(out_lin[0]);
                            let e1 = srgb_oetf(out_lin[1]);
                            let e2 = srgb_oetf(out_lin[2]);
                            let n0 = (52.9829189_f32
                                * ((ox as f32 * 0.06711056 + oy as f32 * 0.00583715).fract()))
                            .fract();
                            let n1 = (52.9829189_f32
                                * (((ox as f32 + 1.7) * 0.06711056 + (oy as f32 + 3.1) * 0.00583715)
                                    .fract()))
                            .fract();
                            let dither = (n0 - n1) / 255.0;
                            let b = ox * 4;
                            r8[b] = ((e0 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 1] = ((e1 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 2] = ((e2 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 3] = 255;
                            r16[b] = (e0.clamp(0.0, 1.0) * 65535.0).round() as u16;
                            r16[b + 1] = (e1.clamp(0.0, 1.0) * 65535.0).round() as u16;
                            r16[b + 2] = (e2.clamp(0.0, 1.0) * 65535.0).round() as u16;
                            r16[b + 3] = 65535;
                        }
                    });
            }
            (None, Some(dsth)) => {
                row8_iter
                    .zip(dsth.par_chunks_mut(owu))
                    .for_each(|((oy, r8), rh)| {
                        let oyu = oy as u32;
                        for ox in 0..owu {
                            let rec = sample_row_px(oyu, ox as u32);
                            let hdr = [rec[0] * total_gain, rec[1] * total_gain, rec[2] * total_gain];
                            let disp = agx_fast(hdr, &drt_lut);
                            let out_lin = map_rec2020_to_target_cs_cpu(disp, cs);
                            let e0 = srgb_oetf_fast(out_lin[0], oetf_lut);
                            let e1 = srgb_oetf_fast(out_lin[1], oetf_lut);
                            let e2 = srgb_oetf_fast(out_lin[2], oetf_lut);
                            let n0 = (52.9829189_f32
                                * ((ox as f32 * 0.06711056 + oy as f32 * 0.00583715).fract()))
                            .fract();
                            let n1 = (52.9829189_f32
                                * (((ox as f32 + 1.7) * 0.06711056 + (oy as f32 + 3.1) * 0.00583715)
                                    .fract()))
                            .fract();
                            let dither = (n0 - n1) / 255.0;
                            let b = ox * 4;
                            r8[b] = ((e0 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 1] = ((e1 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 2] = ((e2 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                            r8[b + 3] = 255;
                            rh[ox] = [hdr[0], hdr[1], hdr[2], 1.0];
                        }
                    });
            }
            (None, None) => {
                row8_iter.for_each(|(oy, r8)| {
                    let oyu = oy as u32;
                    for ox in 0..owu {
                        let rec = sample_row_px(oyu, ox as u32);
                        let hdr = [rec[0] * total_gain, rec[1] * total_gain, rec[2] * total_gain];
                        let disp = agx_fast(hdr, &drt_lut);
                        let out_lin = map_rec2020_to_target_cs_cpu(disp, cs);
                        let e0 = srgb_oetf_fast(out_lin[0], oetf_lut);
                        let e1 = srgb_oetf_fast(out_lin[1], oetf_lut);
                        let e2 = srgb_oetf_fast(out_lin[2], oetf_lut);
                        let n0 = (52.9829189_f32
                            * ((ox as f32 * 0.06711056 + oy as f32 * 0.00583715).fract()))
                        .fract();
                        let n1 = (52.9829189_f32
                            * (((ox as f32 + 1.7) * 0.06711056 + (oy as f32 + 3.1) * 0.00583715)
                                .fract()))
                        .fract();
                        let dither = (n0 - n1) / 255.0;
                        let b = ox * 4;
                        r8[b] = ((e0 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                        r8[b + 1] = ((e1 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                        r8[b + 2] = ((e2 + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                        r8[b + 3] = 255;
                    }
                });
            }
        }
        None
    };

    let gain_map_grid = if need_gain_map_grid && gain_map_grid.is_none() {
        hdr_linear_rec2020
            .as_deref()
            .map(|h| build_gain_map_grid_from_hdr(ow, oh, &rgba8, h, cs))
    } else {
        gain_map_grid
    };

    RenderOutput {
        width: ow,
        height: oh,
        rgba8,
        rgba16,
        hdr_linear_rec2020,
        gain_map_grid,
    }
}

#[inline(always)]
fn compress_gamut_dist_c1(d: f32, t: f32) -> f32 {
    if d <= t {
        d
    } else {
        let span = 1.0 - t;
        let u = d - t;
        t + (span * u) / (span + u)
    }
}

#[inline(always)]
fn compress_display_gamut_c1_cpu(rgb: [f32; 3], t_r: f32, t_g: f32, t_b: f32) -> [f32; 3] {
    let ach = rgb[0].max(rgb[1]).max(rgb[2]);
    if ach <= 1e-7 {
        return [0.0, 0.0, 0.0];
    }
    let inv_ach = 1.0 / ach;
    let dr = compress_gamut_dist_c1((ach - rgb[0]) * inv_ach, t_r);
    let dg = compress_gamut_dist_c1((ach - rgb[1]) * inv_ach, t_g);
    let db = compress_gamut_dist_c1((ach - rgb[2]) * inv_ach, t_b);
    [
        (ach * (1.0 - dr)).clamp(0.0, 1.0),
        (ach * (1.0 - dg)).clamp(0.0, 1.0),
        (ach * (1.0 - db)).clamp(0.0, 1.0),
    ]
}

#[inline(always)]
fn map_rec2020_to_target_cs_cpu(disp_rec2020: [f32; 3], cs: OutputColorSpace) -> [f32; 3] {
    if cs == OutputColorSpace::Rec2020 {
        return [
            disp_rec2020[0].clamp(0.0, 1.0),
            disp_rec2020[1].clamp(0.0, 1.0),
            disp_rec2020[2].clamp(0.0, 1.0),
        ];
    }
    let y20 = (0.26270021 * disp_rec2020[0] + 0.67799807 * disp_rec2020[1] + 0.05930172 * disp_rec2020[2]).clamp(0.0, 1.0);
    let y2 = y20 * y20;
    let hl = y2 / (y2 + 0.06);
    if cs == OutputColorSpace::DisplayP3 {
        let p3 = photon_core::spectral::mul_mat3(&photon_core::spectral::REC2020_TO_P3, disp_rec2020);
        let t_r = 1.0 - (0.10 * hl);
        return compress_display_gamut_c1_cpu(p3, t_r, 0.985, 0.995);
    }
    let srgb = photon_core::spectral::mul_mat3(&photon_core::spectral::REC2020_TO_SRGB, disp_rec2020);
    let t_r = 1.0 - (0.20 * hl);
    compress_display_gamut_c1_cpu(srgb, t_r, 0.98, 0.99)
}

fn neutral_drt_channel_cpu(x_in: f32, dr_stops: f32) -> f32 {
    let x = x_in.max(0.0);
    if x <= 1e-9 {
        return 0.0;
    }
    let dr = dr_stops.clamp(3.0, 32.0);
    let mid = 0.184;
    let head = 1.0 - mid;
    let gamma = if dr <= 11.0 {
        1.04 + (11.0 - dr) * 0.095
    } else {
        (1.04 - (dr - 11.0) * 0.0065).clamp(0.90, 1.04)
    };
    if x <= mid {
        let w = (-(x / mid).ln()).max(0.0);
        let k_lo = (dr - 11.0).max(0.0) * 0.032;
        let w_eff = if k_lo > 1e-4 { (1.0 + k_lo * w).ln() / k_lo } else { w };
        return mid * (-gamma * w_eff).exp();
    }
    let p = (3.4 - (dr - 11.0) * 0.11).clamp(1.35, 8.0);
    let u_raw = (gamma * (x - mid)) / head;
    let k_hi = (dr - 11.0).max(0.0) * 0.24;
    let u_val = if k_hi > 1e-4 { (1.0 + k_hi * u_raw).ln() / k_hi } else { u_raw };
    let shoulder = u_val / (1.0 + u_val.powf(p)).powf(1.0 / p);
    mid + head * shoulder
}

fn agx_drt_rec2020_cpu(rec: [f32; 3], dr_stops: f32) -> [f32; 3] {
    let s = [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)];
    let inset = [
        (0.92 * s[0] + 0.05 * s[1] + 0.03 * s[2]).max(0.0),
        (0.04 * s[0] + 0.92 * s[1] + 0.04 * s[2]).max(0.0),
        (0.02 * s[0] + 0.05 * s[1] + 0.93 * s[2]).max(0.0),
    ];
    let dl = [
        neutral_drt_channel_cpu(inset[0], dr_stops),
        neutral_drt_channel_cpu(inset[1], dr_stops),
        neutral_drt_channel_cpu(inset[2], dr_stops),
    ];
    [
        (1.09016603 * dl[0] - 0.05747126 * dl[1] - 0.03269476 * dl[2]).clamp(0.0, 1.0),
        (-0.04648787 * dl[0] + 1.09195402 * dl[1] - 0.04546616 * dl[2]).clamp(0.0, 1.0),
        (-0.02094508 * dl[0] - 0.05747126 * dl[1] + 1.07841635 * dl[2]).clamp(0.0, 1.0),
    ]
}

fn srgb_oetf(v: f32) -> f32 {
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.max(0.0).powf(1.0 / 2.4) - 0.055
    }
}

enum BglKind {
    Uniform,
    StorageRo,
    StorageRw,
}

fn make_bgl(device: &wgpu::Device, label: &str, spec: &[(u32, BglKind)]) -> wgpu::BindGroupLayout {
    let entries: Vec<wgpu::BindGroupLayoutEntry> = spec
        .iter()
        .map(|(binding, kind)| wgpu::BindGroupLayoutEntry {
            binding: *binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: match kind {
                BglKind::Uniform => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                BglKind::StorageRo => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                BglKind::StorageRw => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            },
            count: None,
        })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &entries,
    })
}

fn compile_shader(device: &wgpu::Device, label: &str, src: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(src)),
    })
}

fn make_pipe(
    device: &wgpu::Device,
    label: &str,
    bgl: &wgpu::BindGroupLayout,
    module: &wgpu::ShaderModule,
    entry: &str,
) -> wgpu::ComputePipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[bgl],
        push_constant_ranges: &[],
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(&layout),
        module,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

fn make_rw_buffer(device: &wgpu::Device, label: &str, size_bytes: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size_bytes.max(16) as u64,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn make_uniform_buf<T: Pod>(device: &wgpu::Device, label: &str, val: &T) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::bytes_of(val),
        usage: wgpu::BufferUsages::UNIFORM,
    })
}

fn entry_buf(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

fn readback_vec<T: Pod>(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Result<Vec<T>, GpuError> {
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::Maintain::Wait);
    rx.recv()
        .ok()
        .and_then(|r| r.ok())
        .ok_or(GpuError::ReadbackFailed)?;
    let data = slice.get_mapped_range();
    let result = bytemuck::cast_slice(&data).to_vec();
    drop(data);
    buffer.unmap();
    Ok(result)
}

#[allow(dead_code)]
fn readback_vec_prefix<T: Pod>(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    count: usize,
) -> Result<Vec<T>, GpuError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let byte_len = (count * std::mem::size_of::<T>()) as u64;
    let slice = buffer.slice(..byte_len);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::Maintain::Wait);
    rx.recv()
        .ok()
        .and_then(|r| r.ok())
        .ok_or(GpuError::ReadbackFailed)?;
    let data = slice.get_mapped_range();
    let result = bytemuck::cast_slice(&data).to_vec();
    drop(data);
    buffer.unmap();
    Ok(result)
}

#[cfg(test)]
mod round183_export_perf_tests {
    use super::*;

    #[test]
    fn large_image_strided_metering_matches_full_pixel_within_two_milli_ev() {
        // Synthetic 3.2MP smooth + high-contrast scene (>2MP threshold triggers stride=3).
        let len = 3_200_000_usize;
        let luma_at = |i: usize| -> f32 {
            let x = (i % 2000) as f32 / 2000.0;
            let y = (i / 2000) as f32 / 1600.0;
            let base = 0.04 + 0.65 * (0.5 + 0.5 * (x * 6.28318).sin()) * (0.3 + 0.7 * y);
            // Sprinkle 1.5% specular highlights to exercise P98 winsorization
            if (i % 67) == 0 {
                base * 8.0
            } else {
                base
            }
        };

        let strided = compute_winsorized_power_mean_luma_from_iter(len, luma_at);

        // Compute exact full-pixel reference
        let mut hist = [0u32; 256];
        for i in 0..len {
            let y = luma_at(i).max(0.0);
            let ev = if y <= 5.9604645e-8 {
                -24.0
            } else {
                y.log2().clamp(-24.0, 23.9999)
            };
            let bin = (((ev + 24.0) * (256.0 / 48.0)).floor() as usize).min(255);
            hist[bin] = hist[bin].saturating_add(1);
        }
        let target = (len as f32 * 0.98).max(1.0);
        let mut cum = 0.0_f32;
        let mut cap_y = 1.0_f32;
        for (b, &cnt) in hist.iter().enumerate() {
            let c = cnt as f32;
            if cum + c >= target || b == 255 {
                let frac = ((target - cum) / c.max(1.0)).clamp(0.0, 1.0);
                cap_y = (-24.0 + (b as f32 + frac) * (48.0 / 256.0)).exp2();
                break;
            }
            cum += c;
        }
        let mut sum_p = 0.0_f64;
        for i in 0..len {
            let yc = luma_at(i).max(0.0).min(cap_y);
            if yc > 0.0 {
                sum_p += (yc.powf(0.6)) as f64;
            }
        }
        let exact = ((sum_p / len as f64) as f32).powf(1.0 / 0.6);

        let ev_diff = (strided / exact).log2().abs();
        assert!(
            ev_diff < 0.002,
            "strided={strided} exact={exact} ev_diff={ev_diff}"
        );
    }

    #[test]
    fn round204_compute_spot_meter_delta_ev_signs_and_clamping() {
        let w = 64_u32;
        let h = 64_u32;
        let uniform = vec![[0.184_f32, 0.184, 0.184, 1.0]; (w * h) as usize];
        let ev0 = compute_spot_meter_delta_ev(&uniform, w, h, 0.5, 0.5, 0.15, 0.184);
        assert!(ev0.abs() < 0.05, "expected ~0 EV on uniform plate, got {ev0}");

        let mut split = vec![[0.184_f32, 0.184, 0.184, 1.0]; (w * h) as usize];
        for y in 0..32 {
            for x in 0..32 {
                split[(y * w + x) as usize] = [0.046, 0.046, 0.046, 1.0];
            }
        }
        let ev_dark = compute_spot_meter_delta_ev(&split, w, h, 0.2, 0.2, 0.15, 0.184);
        assert!(ev_dark > 1.2 && ev_dark < 2.6, "dark spot should brighten (+EV), got {ev_dark}");

        let mut bright_spot = vec![[0.184_f32, 0.184, 0.184, 1.0]; (w * h) as usize];
        for y in 0..32 {
            for x in 0..32 {
                bright_spot[(y * w + x) as usize] = [0.736, 0.736, 0.736, 1.0];
            }
        }
        let ev_bright = compute_spot_meter_delta_ev(&bright_spot, w, h, 0.2, 0.2, 0.15, 0.184);
        assert!(ev_bright < -1.0 && ev_bright > -2.6, "bright spot should darken (-EV), got {ev_bright}");
    }

    #[test]
    fn round211_compute_original_brightness_ev_matches_original_luma() {
        let make_img = |v: f32| DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[v, v, v]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let ev_mid = compute_original_brightness_ev(&make_img(0.184));
        assert!(ev_mid.abs() < 1e-3, "mid-gray 0.184 should yield ~0 EV, got {ev_mid}");

        let ev_dark = compute_original_brightness_ev(&make_img(0.046));
        assert!((ev_dark + 2.0).abs() < 0.02, "0.046 (2 stops darker) should yield -2.0 EV, got {ev_dark}");

        let ev_bright = compute_original_brightness_ev(&make_img(0.368));
        assert!((ev_bright - 1.0).abs() < 0.02, "0.368 (1 stop brighter) should yield +1.0 EV, got {ev_bright}");

        let ev_extreme_dark = compute_original_brightness_ev(&make_img(0.0001));
        assert!((ev_extreme_dark - (-5.0)).abs() < 1e-5, "extreme dark should clamp to -5.0 EV, got {ev_extreme_dark}");

        let ev_extreme_bright = compute_original_brightness_ev(&make_img(100.0));
        assert!((ev_extreme_bright - 5.0).abs() < 1e-5, "extreme bright should clamp to +5.0 EV, got {ev_extreme_bright}");
    }
}

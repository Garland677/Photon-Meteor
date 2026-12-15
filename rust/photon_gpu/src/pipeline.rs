use std::collections::HashMap;
use std::borrow::Cow;
use std::sync::Mutex;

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
    bake_layer_hue_rec2020_lut, band_visual_visibility, band_wavelength, compute_wb_rec2020_matrix,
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
    for d in 0..=radius {
        w[d] = (-(d as f32 * d as f32) * inv_2sig).exp();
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

/// Reusable 4-octave Moffat scattering pyramid buffers sized for the largest padded export tile.
struct ScatterScratchPool {
    sharp_buf: wgpu::Buffer,
    tail_buf: wgpu::Buffer,
    pyr_down: Vec<wgpu::Buffer>,
    pyr_raw: Vec<wgpu::Buffer>,
    pyr_scratch: Vec<wgpu::Buffer>,
    pyr_up: Vec<wgpu::Buffer>,
}

impl ScatterScratchPool {
    fn new(device: &wgpu::Device, max_w: u32, max_h: u32) -> Self {
        let full_bytes = ((max_w as usize) * (max_h as usize) * 16 * 4).max(64);
        let sharp_buf = make_rw_buffer(device, "ws_scatter_sharp", full_bytes);
        let tail_buf = make_rw_buffer(device, "ws_scatter_tail", full_bytes);
        let mut pyr_down = Vec::with_capacity(4);
        let mut pyr_raw = Vec::with_capacity(4);
        let mut pyr_scratch = Vec::with_capacity(4);
        let mut pyr_up = Vec::with_capacity(4);
        let mut cw = max_w;
        let mut ch = max_h;
        for _ in 0..4 {
            let nw = cw.div_ceil(2).max(1);
            let nh = ch.div_ceil(2).max(1);
            let lvl_bytes = ((nw as usize) * (nh as usize) * 16 * 4).max(64);
            pyr_down.push(make_rw_buffer(device, "ws_scatter_down", lvl_bytes));
            pyr_raw.push(make_rw_buffer(device, "ws_scatter_raw", lvl_bytes));
            pyr_scratch.push(make_rw_buffer(device, "ws_scatter_scratch", lvl_bytes));
            pyr_up.push(make_rw_buffer(device, "ws_scatter_up", lvl_bytes));
            cw = nw;
            ch = nh;
        }
        Self {
            sharp_buf,
            tail_buf,
            pyr_down,
            pyr_raw,
            pyr_scratch,
            pyr_up,
        }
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

    scatter_cap_w: u32,
    scatter_cap_h: u32,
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
    luma_partial_buf: wgpu::Buffer,
    luma_rb_buf: wgpu::Buffer,

    hue_lut_cache: HashMap<u16, (u64, wgpu::Buffer)>,
    hue_lut_clock: u64,

    last_roi_key: u64,
    last_roi_img: Option<DecodedImage>,

    last_scaled_key: u64,
    last_scaled_img: Option<DecodedImage>,

    last_act_maps: Vec<std::sync::Arc<CachedActivationMaps>>,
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
            scatter_cap_w: 0,
            scatter_cap_h: 0,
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
            luma_partial_buf,
            luma_rb_buf,
            hue_lut_cache: HashMap::new(),
            hue_lut_clock: 0,
            last_roi_key: 0,
            last_roi_img: None,
            last_scaled_key: 0,
            last_scaled_img: None,
            last_act_maps: Vec::with_capacity(2),
        }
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
        if self.work_rgb_buf.is_none() || px_count > self.work_px_cap {
            let cap = px_count;
            let spec_byte_size = cap * 16 * 4;
            self.work_rgb_buf = Some(make_rw_buffer(device, "cache_work_rgb", cap * 16));
            self.guide_a_buf = Some(make_rw_buffer(device, "cache_guide_a", cap * 8));
            self.guide_b_buf = Some(make_rw_buffer(device, "cache_guide_b", cap * 8));
            self.beam_buf = Some(make_rw_buffer(device, "cache_beam_spec", spec_byte_size));
            self.aux_spec_buf = Some(make_rw_buffer(device, "cache_aux_spec", spec_byte_size));
            self.emitted_buf = Some(make_rw_buffer(device, "cache_emitted", cap * 16));
            self.zero_scalar_buf = Some(make_rw_buffer(device, "cache_zero_scalar", cap * 4));
            self.chromo_latent_bufs.clear();
            self.raw_d_bufs.clear();
            self.diffused_b_bufs.clear();
            self.pending_up_bufs.clear();
            self.pending_down_bufs.clear();
            self.reflect_cap = 0;
            self.work_px_cap = cap;
        }
        self.work_w = w;
        self.work_h = h;
        let cap = self.work_px_cap.max(1);
        let spec_byte_size = cap * 16 * 4;
        while self.chromo_latent_bufs.len() < chromo_count {
            self.chromo_latent_bufs.push(make_rw_buffer(
                device,
                "cache_chromo_latent",
                (cap * 4).max(16),
            ));
            self.raw_d_bufs
                .push(make_rw_buffer(device, "cache_raw_d", cap * 4));
            self.diffused_b_bufs
                .push(make_rw_buffer(device, "cache_diffused_b", cap * 4));
        }
        while self.pending_up_bufs.len() < reflect_count {
            self.pending_up_bufs
                .push(make_rw_buffer(device, "cache_pending_up", spec_byte_size));
            self.pending_down_bufs
                .push(make_rw_buffer(device, "cache_pending_down", spec_byte_size));
            self.reflect_cap = self.pending_up_bufs.len();
        }
    }

    fn ensure_scatter_pool(&mut self, device: &wgpu::Device, w: u32, h: u32) {
        if self.scatter_pool.is_none() || w > self.scatter_cap_w || h > self.scatter_cap_h {
            let nw = w.max(self.scatter_cap_w).max(1);
            let nh = h.max(self.scatter_cap_h).max(1);
            self.scatter_pool = Some(ScatterScratchPool::new(device, nw, nh));
            self.scatter_cap_w = nw;
            self.scatter_cap_h = nh;
        }
    }

    fn ensure_out_buffers(&mut self, device: &wgpu::Device, ow: u32, oh: u32) {
        let out_px = ((ow as usize) * (oh as usize)).max(1);
        if self.out_rgba8_buf.is_none() || out_px > self.out_px_cap {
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
    pipe_spec_blend: wgpu::ComputePipeline,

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
    pipe_luma_reduce: wgpu::ComputePipeline,
    pipe_gain_map_reduce: wgpu::ComputePipeline,

    preview_cache: Mutex<PreviewWorkspaceCache>,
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

        // Prevent uncaptured Vulkan OOM / DeviceLost errors from panicking across the FFI boundary.
        device.on_uncaptured_error(Box::new(|err| {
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
        for i in 0..NUM_BANDS {
            cie_packed.push(basis.cie_y[i] * (1.00000 / basis.d65_xyz[1]));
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
        let pipe_spec_blend = make_pipe(
            &device,
            "spec_blend_weighted",
            &bgl_layer_op,
            &mod_layer,
            "spec_blend_weighted",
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
            pipe_spec_blend,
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
            pipe_luma_reduce,
            pipe_gain_map_reduce,
            preview_cache,
        })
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
        let has_hi_sh =
            doc.input.highlights.abs() > 1e-4 || doc.input.shadows.abs() > 1e-4;
        let guide_halo = if has_hi_sh {
            let rad = (short_side * 0.015).round().clamp(4.0, 20.0);
            (rad * 2.0 + 4.0).ceil() as u32
        } else {
            0
        };
        let dynamic_halo = ((sigma_max * 2.0).ceil() as u32)
            .max(guide_halo)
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
        let has_hi_sh =
            doc.input.highlights.abs() > 1e-4 || doc.input.shadows.abs() > 1e-4;
        let guide_halo = if has_hi_sh {
            let rad = (short_side * 0.015).round().clamp(4.0, 20.0);
            (rad * 2.0 + 4.0).ceil() as u32
        } else {
            0
        };
        let dynamic_halo = ((sigma_max * 2.0).ceil() as u32)
            .max(guide_halo)
            .clamp(DEFAULT_TILE_HALO, 192);
        let throttled = photon_core::is_background_throttled();
        let use_fused_fast = can_use_fused_chromo_absorb(doc, false);
        let device_max_bind = self.device.limits().max_storage_buffer_binding_size as usize;
        // Keep peak spectral VRAM safe across low/mid/flagship GPUs.
        // Under the fused chromogenic fast path, 64 B/px beam_spec & aux_spec are not allocated,
        // so tile memory footprint drops ~70% and we can safely use 1536 tiles when binding limit permits.
        let safe_spec_bytes = if use_fused_fast {
            device_max_bind.min(if throttled { 180 * 1024 * 1024 } else { 240 * 1024 * 1024 })
        } else if max_scatter > 1e-4 {
            device_max_bind.min(if throttled { 116 * 1024 * 1024 } else { 148 * 1024 * 1024 })
        } else {
            device_max_bind.min(if throttled { 148 * 1024 * 1024 } else { 220 * 1024 * 1024 })
        };
        let bytes_per_px_budget = if use_fused_fast { 20 } else { 64 };
        let max_padded_side = (((safe_spec_bytes / bytes_per_px_budget) as f64).sqrt().floor() as u32).max(320);
        let max_tile_by_limit = max_padded_side.saturating_sub(dynamic_halo * 2).max(256);
        let target_tile = if throttled {
            if use_fused_fast && device_max_bind >= 64 * 1024 * 1024 {
                1536_u32
            } else {
                1280_u32
            }
        } else {
            1536_u32
        };
        let tile_size = target_tile.min(max_tile_by_limit);

        let total_px = (img.width as usize) * (img.height as usize);
        let visible_chromo_count = doc
            .layers
            .iter()
            .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
            .count();
        let input_meter_gain = compute_input_meter_gain(img, doc);

        if !throttled
            && total_px <= SINGLE_PASS_MAX_PIXELS
            && visible_chromo_count <= 6
            && (total_px * 64) <= safe_spec_bytes
        {
            let _gpu_slot = photon_core::acquire_export_gpu_slot();
            let act_maps: Option<std::sync::Arc<CachedActivationMaps>> = None;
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
            let act_maps: Option<std::sync::Arc<CachedActivationMaps>> = None;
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
        let act_maps: Option<std::sync::Arc<CachedActivationMaps>> = None;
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
            self.compute_or_get_activation_at_res(img, image_id, doc, input_meter_gain)
        };
        let has_scatter = !bypass_imaging
            && doc.layers.iter().any(|l| {
                l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.scattering > 1e-4)
            });
        let mut cache = self.preview_cache.lock().unwrap();
        cache.ensure_src_buf(&self.device, &self.queue, image_id, w, h, &img.linear_rec2020);
        cache.ensure_work_buffers(&self.device, w, h, visible_chromo_count, reflect_count);
        if has_scatter {
            cache.ensure_scatter_pool(&self.device, w, h);
        }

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
            2,
            bypass_imaging,
            act_maps.as_deref().map(|m| (m, [0.0, 0.0, 1.0, 1.0])),
            None,
            if has_scatter { c.scatter_pool.as_ref() } else { None },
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
                entry_buf(4, &c.dummy_hdr_buf),
                entry_buf(5, &c.dummy_rgba16_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_luma_reduce);
            pass.set_bind_group(0, &bg_reduce, &[]);
            pass.dispatch_workgroups(64, 1, 1);
        }
        enc.copy_buffer_to_buffer(&c.luma_partial_buf, 0, &c.luma_rb_buf, 0, 64 * 16);
        self.queue.submit(Some(enc.finish()));
        let partials: Vec<[f32; 4]> = readback_vec(&self.device, &c.luma_rb_buf)?;
        let sum_y: f64 = partials.iter().map(|v| v[0] as f64).sum();
        let mean_y = (sum_y / ((w as usize) * (h as usize)).max(1) as f64) as f32;
        if mean_y > 1e-5 {
            Ok((0.184 / mean_y).clamp(1e-3, 1e3))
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
    ) -> Result<RenderOutput, GpuError> {
        let w = img.width.max(1);
        let h = img.height.max(1);
        let input_meter_gain =
            global_input_meter_gain.unwrap_or_else(|| compute_input_meter_gain(img, doc));
        let full_short_side = full_short_side_override.unwrap_or_else(|| w.min(h) as f32);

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

        let resolved_act = if bypass_imaging {
            None
        } else if precomputed_act.is_some() {
            precomputed_act
        } else {
            self.compute_or_get_activation_at_res(img, image_id, doc, input_meter_gain)
                .map(|m| (m, [0.0, 0.0, 1.0, 1.0]))
        };

        let has_scatter = !bypass_imaging
            && doc.layers.iter().any(|l| {
                l.visible && matches!(&l.kind, LayerKind::Filter(fl) if fl.scattering > 1e-4)
            });
        let mut cache = self.preview_cache.lock().unwrap();
        cache.ensure_src_buf(&self.device, &self.queue, image_id, w, h, &img.linear_rec2020);
        cache.ensure_work_buffers(&self.device, w, h, visible_chromo_count, reflect_count);
        if has_scatter {
            cache.ensure_scatter_pool(&self.device, w, h);
        }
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

        let (dist_lut_vec, dist_center, dist_tan) = if let Some(d) = &img.distortion {
            (d.radial_scale_lut.clone(), d.center, d.tangential)
        } else {
            (vec![1.0_f32; 64], [0.5, 0.5], [0.0, 0.0])
        };
        let dist_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("preview_dist_lut"),
                contents: bytemuck::cast_slice(&dist_lut_vec),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let cs_id = match doc.print.output_color_space {
            OutputColorSpace::SRgb => 0.0,
            OutputColorSpace::DisplayP3 => 1.0,
            OutputColorSpace::Rec2020 => 2.0,
        };
        let (q_turns, fine_deg) = doc.print.effective_rotation();
        let rot_rad = fine_deg.to_radians();

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("fast_preview_enc"),
            });
        let c = &*cache;
        let hue_bufs: Vec<&wgpu::Buffer> =
            hue_keys.iter().map(|k| &c.hue_lut_cache[k].1).collect();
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
            quality_level,
            bypass_imaging,
            resolved_act.as_ref().map(|(m, rect)| (m.as_ref(), *rect)),
            None,
            if has_scatter { c.scatter_pool.as_ref() } else { None },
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
                            entry_buf(2, &dist_buf),
                            entry_buf(3, &c.luma_partial_buf),
                            entry_buf(4, &c.dummy_hdr_buf),
                            entry_buf(5, &c.dummy_rgba16_buf),
                        ],
                    });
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
            11.0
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
                        if use_gpu_scene_avg { 1.0 } else { 0.0 },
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
                entry_buf(2, &dist_buf),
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
        let work_px_cap = if spec.max_work_px == 0 {
            1_500_000_usize
        } else {
            (spec.max_work_px as usize).clamp(80_000, 3_600_000)
        };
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
                    None,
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
        let span_min = (max_sx - min_sx).min(max_sy - min_sy).max(0.01);
        let halo_norm = if max_scatter <= 1e-4 {
            0.012_f32
        } else {
            (0.018 + max_scatter * 0.075)
                .min((span_min * 0.65).max(0.024))
                .clamp(0.018, 0.12)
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
        };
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
            None,
        )
    }

    fn prebake_spectral_params(
        &self,
        doc: &EditDocument,
        bypass_imaging: bool,
    ) -> PrebakedSpectralParams {
        let identity_luma_curve = photon_core::schema::Curve1D::linear_exposure_identity();
        let luma_curve_ref = if bypass_imaging {
            &identity_luma_curve
        } else {
            &doc.input.luma_curve
        };
        let luma_curve_data = bake_curve_lut(
            luma_curve_ref,
            CURVE_X_MIN,
            CURVE_X_MAX,
            CURVE_LUT_SAMPLES,
            ExtrapolationMode::Tangent,
        );
        let step = (CURVE_X_MAX - CURVE_X_MIN) / (CURVE_LUT_SAMPLES - 1) as f32;
        let luma_curve_is_identity = luma_curve_data.iter().enumerate().all(|(i, &y)| {
            let x = CURVE_X_MIN + (i as f32) * step;
            (y - x).abs() < 1e-4
        });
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
                luma_curve_is_identity: true,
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
                    let mut trans = [1.0_f32; NUM_BANDS];
                    for (k, tr) in trans.iter_mut().enumerate() {
                        let abs = bake_curve_lut(
                            &fl.filter_curve,
                            band_wavelength(k),
                            band_wavelength(k),
                            2,
                            ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
                        )[0];
                        *tr = (1.0 - abs).clamp(0.0, 1.0);
                    }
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
            let long = w.max(h).max(1);
            let act_scale = if long > 1024 { 1024.0 / long as f32 } else { 1.0 };
            let act_w = ((w as f32 * act_scale).round() as u32).max(64).min(w);
            let act_h = ((h as f32 * act_scale).round() as u32).max(64).min(h);
            let small_img = if act_w == w && act_h == h {
                img.clone()
            } else {
                resample_decoded_subrect(img, 0.0, 0.0, 1.0, 1.0, act_w, act_h)
            };
            let _gpu_slot = photon_core::acquire_export_gpu_slot();
            self.compute_or_get_activation_at_res(&small_img, 0, doc, input_meter_gain)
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

        let ws_src_bufs = [
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_src_rgb_0"),
                size: max_vec4_bytes as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ws_src_rgb_1"),
                size: max_vec4_bytes as u64,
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
                size: max_vec4_bytes as u64,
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
        let prebaked = self.prebake_spectral_params(doc, false);
        let scatter_pool = has_any_scatter.then(|| ScatterScratchPool::new(&self.device, max_rw, max_rh));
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
                2,
                false,
                act_maps.as_deref().map(|m| (m, tile_sub)),
                Some(&prebaked),
                scatter_pool.as_ref(),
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
            }
            gpu_slot = photon_core::acquire_export_gpu_slot();
            pending = Some((next_slot, next_tile, submit_tile(next_slot, &next_tile)));
        }

        if let Some((last_slot, last_tile, last_rx)) = pending.take() {
            drain_tile(last_slot, &last_tile, last_rx, &mut full_emitted)?;
        }
        drop(gpu_slot);
        Ok(full_emitted)
    }

    /// Dispatches energy-conserving 4-octave Moffat heavy-tail optical scattering PSF.
    /// Keeps a crisp 18%+ unblurred center core blended with 4 geometric-octave halos so lights
    /// bloom with a long filmic tail instead of looking blurry / out-of-focus.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_spectral_scattering(
        &self,
        enc: &mut wgpu::CommandEncoder,
        beam_buf: &wgpu::Buffer,
        _aux_spec_buf: &wgpu::Buffer,
        dummy_spec_param: &wgpu::Buffer,
        w: u32,
        h: u32,
        scattering: f32,
        short_side: f32,
        quality_level: u8,
        scatter_pool: Option<&ScatterScratchPool>,
    ) {
        let s = scattering.clamp(0.0, 1.0);
        if s <= 1e-4 {
            return;
        }
        let owned_pool;
        let pool = match scatter_pool {
            Some(p) => p,
            None => {
                owned_pool = ScatterScratchPool::new(&self.device, w, h);
                &owned_pool
            }
        };

        let full_bytes = (w as usize) * (h as usize) * 16 * 4;
        enc.copy_buffer_to_buffer(beam_buf, 0, &pool.sharp_buf, 0, full_bytes as u64);

        // Build up to 4 octave pyramid levels normalized by resolution (independent of interactive tier)
        let _ = quality_level;
        let scale_factor = (short_side / 800.0).clamp(0.35, 3.0);
        let max_levels = 4_usize;
        let max_rad = 12.0;
        let mut level_dims: Vec<(u32, u32)> = vec![(w, h)];
        let mut cw = w;
        let mut ch = h;

        for lvl_idx in 0..max_levels {
            if cw <= 8 || ch <= 8 {
                break;
            }
            let nw = cw.div_ceil(2).max(1);
            let nh = ch.div_ceil(2).max(1);
            let lvl_bytes = (nw as usize) * (nh as usize) * 16 * 4;
            let dst = &pool.pyr_down[lvl_idx];
            let scratch = &pool.pyr_scratch[lvl_idx];
            let next_raw = &pool.pyr_raw[lvl_idx];
            let src_ref = if lvl_idx == 0 {
                beam_buf
            } else {
                &pool.pyr_raw[lvl_idx - 1]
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

            // Copy downsampled level before blurring so next level builds from crisp box pyramid
            enc.copy_buffer_to_buffer(dst, 0, next_raw, 0, lvl_bytes as u64);

            // Clear separable blur at this octave (covering 2px -> 8px -> 28px -> 96px tails)
            let sig = ((2.0 + 1.6 * s) * scale_factor.sqrt()).clamp(1.2, 5.5);
            let rad = (sig * 2.2).ceil().clamp(2.0, max_rad);
            let u_blur = make_uniform_buf(
                &self.device,
                "scatter_oct_blur_u",
                &LayerOpUniforms {
                    params: [nw as f32, nh as f32, rad, sig],
                },
            );
            let bg_blur = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_oct_blur"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_blur),
                    entry_buf(1, dummy_spec_param),
                    entry_buf(2, dst),
                    entry_buf(3, scratch),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg_blur, &[]);
                pass.set_pipeline(&self.pipe_spec_blur_h);
                pass.dispatch_workgroups(nw.div_ceil(8), nh.div_ceil(8), 1);
                pass.set_pipeline(&self.pipe_spec_blur_v);
                pass.dispatch_workgroups(nw.div_ceil(8), nh.div_ceil(8), 1);
            }

            level_dims.push((nw, nh));
            cw = nw;
            ch = nh;
        }

        let k = level_dims.len() - 1;
        if k == 0 {
            return;
        }

        // Progressive Moffat heavy-tail reconstruction from coarsest -> finest
        const MOFFAT_WEIGHTS: [f32; 4] = [0.38, 0.28, 0.20, 0.14];
        let w_slice = &MOFFAT_WEIGHTS[..k];
        let w_sum: f32 = w_slice.iter().sum();

        let mut cur_acc: &wgpu::Buffer = &pool.pyr_down[k - 1];
        let cur_weight = w_slice[k - 1] / w_sum;

        // Scale coarsest level by its Moffat weight
        let (c_w, c_h) = level_dims[k];
        {
            let u_scale = make_uniform_buf(
                &self.device,
                "scatter_scale_coarse",
                &LayerOpUniforms {
                    params: [c_w as f32, c_h as f32, cur_weight, 0.0],
                },
            );
            let bg_scale = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_scatter_scale_coarse"),
                layout: &self.bgl_layer_op,
                entries: &[
                    entry_buf(0, &u_scale),
                    entry_buf(1, dummy_spec_param),
                    entry_buf(2, cur_acc),
                    entry_buf(3, &pool.tail_buf),
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_spec_blend);
            pass.set_bind_group(0, &bg_scale, &[]);
            pass.dispatch_workgroups(c_w.div_ceil(8), c_h.div_ceil(8), 1);
        }

        // Step up from level k -> k-1 -> ... -> 1, blending each finer octave with Moffat weight
        for lvl in (1..=k - 1).rev() {
            let (sw_l, sh_l) = level_dims[lvl + 1];
            let (dw_l, dh_l) = level_dims[lvl];
            let dst_buf = &pool.pyr_down[lvl - 1];
            let upsampled = &pool.pyr_up[lvl - 1];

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

            let fine_w = w_slice[lvl - 1] / w_sum;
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

        // Upsample level 1 -> full resolution (pool.tail_buf)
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
                entry_buf(3, &pool.tail_buf),
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_spec_up);
            pass.set_bind_group(0, &bg_up_full, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }

        // Blend sharp center core with heavy-tail Moffat halo: alpha = 0.82 * s^0.85 (keeps 18% sharp core at s=1.0)
        let alpha = (0.82 * s.powf(0.85)).clamp(0.0, 0.82);
        enc.copy_buffer_to_buffer(&pool.sharp_buf, 0, beam_buf, 0, full_bytes as u64);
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
                entry_buf(3, &pool.tail_buf),
            ],
        });
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(&self.pipe_spec_blend);
        pass.set_bind_group(0, &bg_final, &[]);
        pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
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
            2,
            false,
            precomputed_act,
            None,
            None,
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
        let mut prev_cached: Option<std::sync::Arc<CachedActivationMaps>> = None;

        if ref_id != 0 {
            let mut cache = self.preview_cache.lock().unwrap();
            if let Some(pos) = cache.last_act_maps.iter().position(|c| c.key == key) {
                let hit = cache.last_act_maps.remove(pos);
                let out = std::sync::Arc::clone(&hit);
                cache.last_act_maps.push(hit);
                return Some(out);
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

            let luma_curve_data = bake_curve_lut(
                &doc.input.luma_curve,
                CURVE_X_MIN,
                CURVE_X_MAX,
                CURVE_LUT_SAMPLES,
                ExtrapolationMode::Tangent,
            );
            let luma_curve_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("act_q_luma_curve"),
                contents: bytemuck::cast_slice(&luma_curve_data),
                usage: wgpu::BufferUsages::STORAGE,
            });

            let has_hi_sh = doc.input.highlights.abs() > 1e-4 || doc.input.shadows.abs() > 1e-4;
            let blur_rad = if has_hi_sh {
                (short_side * 0.015).round().clamp(4.0, 20.0)
            } else {
                0.0
            };
            let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
            let input_u_buf = make_uniform_buf(
                &self.device,
                "act_q_input_u",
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
            let spec_u_buf = make_uniform_buf(
                &self.device,
                "act_q_spec_u",
                &SpectralUniforms {
                    dims_lut: [w as f32, h as f32, 0.0, 0.0],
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
                pass.set_pipeline(&self.pipe_input_tone);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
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

                    // L1: single_wl_b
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
                            ref_e,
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
                    let mut trans = [1.0_f32; NUM_BANDS];
                    for (k, tr) in trans.iter_mut().enumerate() {
                        let abs = bake_curve_lut(
                            &fl.filter_curve,
                            band_wavelength(k),
                            band_wavelength(k),
                            2,
                            ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
                        )[0];
                        *tr = (1.0 - abs).clamp(0.0, 1.0);
                    }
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
                        self.dispatch_spectral_scattering(
                            &mut ctx.enc,
                            &ctx.beam_buf,
                            aux_buf,
                            &ctx.dummy_spec_param,
                            w,
                            h,
                            fl.scattering,
                            short_side,
                            2,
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
        quality_level: u8,
        bypass_imaging: bool,
        precomputed_act: Option<(&CachedActivationMaps, [f32; 4])>,
        prebaked: Option<&PrebakedSpectralParams>,
        scatter_pool: Option<&ScatterScratchPool>,
    ) {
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
                owned_prebaked = self.prebake_spectral_params(doc, bypass_imaging);
                &owned_prebaked
            }
        };
        let luma_curve_buf = &pb.luma_curve_buf;

        let _ = quality_level;
        let has_hi_sh = doc.input.highlights.abs() > 1e-4 || doc.input.shadows.abs() > 1e-4;
        let blur_rad = if has_hi_sh {
            (short_side * 0.015).round().clamp(4.0, 20.0)
        } else {
            0.0
        };

        let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
        let input_u_buf = make_uniform_buf(
            &self.device,
            "input_u",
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

        let spec_u_buf = make_uniform_buf(
            &self.device,
            "spec_u",
            &SpectralUniforms {
                dims_lut: [w as f32, h as f32, 0.0, 0.0],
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
            let sub_rad = (blur_rad * 0.25).round().clamp(1.0, 12.0);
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
                                chromo_ref_energies[c_idx],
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
                                self.dispatch_spectral_scattering(
                                    enc,
                                    beam_buf,
                                    aux_spec_buf,
                                    dummy_spec_param,
                                    w,
                                    h,
                                    fl.scattering,
                                    short_side,
                                    quality_level,
                                    scatter_pool,
                                );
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
                                chromo_ref_energies[c_idx],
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
                                    short_side,
                                    quality_level,
                                    scatter_pool,
                                );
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
        let inhib_sigma = (short_side * 0.004).clamp(1.5, 12.0);
        let inhib_rad = (inhib_sigma * 2.0).round().clamp(2.0, 20.0);
        let use_dir_4x = inhib_sigma >= 4.0 && w >= 16 && h >= 16;
        let (dir_sub_w, dir_sub_h, dir_sub_sigma, dir_sub_rad) = if use_dir_4x {
            let sw = w.div_ceil(4);
            let sh = h.div_ceil(4);
            let s_sub = inhib_sigma * 0.25;
            let r_sub = (s_sub * 2.0).ceil().clamp(1.0, 20.0);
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
                        chromo_ref_energies[c_idx],
                    ],
                    extra: [
                        0.0,
                        HUE_SPEC_LUT_SIZE as f32,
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
                        chromo_ref_energies[j],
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
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipe_chromo_emit);
            pass.set_bind_group(0, &bg_emit, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
    }

    fn compute_single_wl_b_readback(
        &self,
        enc: &mut wgpu::CommandEncoder,
        w: u32,
        h: u32,
        layer_resp_buf: &wgpu::Buffer,
        beam_buf: &wgpu::Buffer,
        guide_a_buf: &wgpu::Buffer,
    ) -> Vec<f32> {
        let wg_x = w.div_ceil(8);
        let wg_y = h.div_ceil(8);
        let px_bytes = ((w as usize) * (h as usize) * 4).max(16) as u64;
        let u_wl = make_uniform_buf(
            &self.device,
            "single_wl_u",
            &LayerOpUniforms {
                params: [w as f32, h as f32, 0.0, 0.0],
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

        let luma_curve_data = bake_curve_lut(
            &doc.input.luma_curve,
            CURVE_X_MIN,
            CURVE_X_MAX,
            CURVE_LUT_SAMPLES,
            ExtrapolationMode::Tangent,
        );
        let luma_curve_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("inc_luma_curve_lut"),
            contents: bytemuck::cast_slice(&luma_curve_data),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let has_hi_sh = doc.input.highlights.abs() > 1e-4 || doc.input.shadows.abs() > 1e-4;
        let blur_rad = if has_hi_sh {
            (short_side * 0.015).round().clamp(4.0, 20.0)
        } else {
            0.0
        };
        let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
        let input_u_buf = make_uniform_buf(
            &self.device,
            "inc_input_u",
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
            pass.set_pipeline(&self.pipe_input_tone);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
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
                    let mut trans = [1.0_f32; NUM_BANDS];
                    for (k, tr) in trans.iter_mut().enumerate() {
                        let abs = bake_curve_lut(
                            &fl.filter_curve,
                            band_wavelength(k),
                            band_wavelength(k),
                            2,
                            ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
                        )[0];
                        *tr = (1.0 - abs).clamp(0.0, 1.0);
                    }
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
                                    self.dispatch_spectral_scattering(
                                        &mut enc,
                                        &beam_buf,
                                        &aux_spec_buf,
                                        &dummy_spec_param,
                                        w,
                                        h,
                                        fl.scattering,
                                        short_side,
                                        2,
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
                                    self.dispatch_spectral_scattering(
                                        &mut enc,
                                        &beam_buf,
                                        &aux_spec_buf,
                                        &dummy_spec_param,
                                        w,
                                        h,
                                        fl.scattering,
                                        short_side,
                                        2,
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
        )
    }

    fn finalize_ideal_sensor_inner(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        need_rgba16: bool,
        need_hdr_linear: bool,
        need_gain_map_grid: bool,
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
                let sum_y: f64 = emitted_full
                    .par_iter()
                    .map(|p| (0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2]) as f64)
                    .sum();
                let mean_y = (sum_y / emitted_full.len().max(1) as f64) as f32;
                if mean_y > 1e-5 {
                    (0.184 / mean_y).clamp(1e-3, 1e3)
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
        if !photon_core::is_background_throttled()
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
        let safe_src_bytes = max_bind.min(if throttled {
            48 * 1024 * 1024
        } else {
            64 * 1024 * 1024
        });
        let safe_src_px = (safe_src_bytes / 16).max(65_536);
        let max_out_tile_px = safe_src_px.min(if throttled {
            2_200_000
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

pub fn compute_input_meter_gain(img: &DecodedImage, doc: &EditDocument) -> f32 {
    if doc.input.auto_exposure_mode == InputMeteringMode::Manual {
        return 1.0;
    }
    let wb_m = compute_wb_rec2020_matrix(doc.input.temperature, doc.input.tint);
    let sum_y: f64 = img
        .linear_rec2020
        .par_iter()
        .map(|p| {
            let r = (wb_m[0][0] * p[0] + wb_m[0][1] * p[1] + wb_m[0][2] * p[2]).max(0.0);
            let g = (wb_m[1][0] * p[0] + wb_m[1][1] * p[1] + wb_m[1][2] * p[2]).max(0.0);
            let b = (wb_m[2][0] * p[0] + wb_m[2][1] * p[1] + wb_m[2][2] * p[2]).max(0.0);
            (0.26270021 * r + 0.67799807 * g + 0.05930172 * b) as f64
        })
        .sum();
    let avg_y = (sum_y / img.linear_rec2020.len().max(1) as f64) as f32;
    if avg_y > 1e-5 && avg_y.is_finite() {
        (0.184 / avg_y).clamp(1.0 / 64.0, 64.0)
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
                let disp = agx_rec2020_to_srgb_cpu(rec, 11.0);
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
        let s = rec2020_to_srgb_gamut_compressed(rec);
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
                        let out_lin = match cs {
                            OutputColorSpace::SRgb => disp,
                            OutputColorSpace::DisplayP3 => linear_srgb_to_p3_cpu(disp),
                            OutputColorSpace::Rec2020 => linear_srgb_to_rec2020_cpu(disp),
                        };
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
                            let disp = agx_rec2020_to_srgb_cpu(hdr, dr_stops);
                            let out_lin = match cs {
                                OutputColorSpace::SRgb => disp,
                                OutputColorSpace::DisplayP3 => linear_srgb_to_p3_cpu(disp),
                                OutputColorSpace::Rec2020 => linear_srgb_to_rec2020_cpu(disp),
                            };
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
                            let disp = agx_rec2020_to_srgb_cpu(hdr, dr_stops);
                            let out_lin = match cs {
                                OutputColorSpace::SRgb => disp,
                                OutputColorSpace::DisplayP3 => linear_srgb_to_p3_cpu(disp),
                                OutputColorSpace::Rec2020 => linear_srgb_to_rec2020_cpu(disp),
                            };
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
                            let out_lin = match cs {
                                OutputColorSpace::SRgb => disp,
                                OutputColorSpace::DisplayP3 => linear_srgb_to_p3_cpu(disp),
                                OutputColorSpace::Rec2020 => linear_srgb_to_rec2020_cpu(disp),
                            };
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
                        let out_lin = match cs {
                            OutputColorSpace::SRgb => disp,
                            OutputColorSpace::DisplayP3 => linear_srgb_to_p3_cpu(disp),
                            OutputColorSpace::Rec2020 => linear_srgb_to_rec2020_cpu(disp),
                        };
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
fn rec2020_to_srgb_gamut_compressed(c: [f32; 3]) -> [f32; 3] {
    let r = 1.6604910 * c[0] - 0.5876411 * c[1] - 0.0728499 * c[2];
    let g = -0.1245505 * c[0] + 1.1328999 * c[1] - 0.0083494 * c[2];
    let b = -0.0181508 * c[0] - 0.1005789 * c[1] + 1.1187297 * c[2];
    let ach = r.max(g).max(b);
    if ach <= 1e-7 {
        return [0.0, 0.0, 0.0];
    }
    let y20 = (0.2627 * c[0] + 0.6780 * c[1] + 0.0593 * c[2]).max(0.0);
    let y2 = y20 * y20;
    let hl = y2 / (y2 + 0.06);
    let t_r = 1.0 - (0.20 * hl);
    let t_g = 0.98;
    let t_b = 0.99;
    let inv_ach = 1.0 / ach;
    let dr = compress_gamut_dist_c1((ach - r) * inv_ach, t_r);
    let dg = compress_gamut_dist_c1((ach - g) * inv_ach, t_g);
    let db = compress_gamut_dist_c1((ach - b) * inv_ach, t_b);
    [
        (ach * (1.0 - dr)).max(0.0),
        (ach * (1.0 - dg)).max(0.0),
        (ach * (1.0 - db)).max(0.0),
    ]
}

fn neutral_drt_channel_cpu(x_in: f32, dr_stops: f32) -> f32 {
    let x = x_in.max(0.0);
    if x <= 1e-7 {
        return 0.0;
    }
    let dr = dr_stops.clamp(3.0, 32.0);
    let mid = 0.184;
    let head = 1.0 - mid;
    let gamma = if dr <= 11.0 {
        1.04 + (11.0 - dr) * 0.095
    } else {
        (1.04 - (dr - 11.0) * 0.029).clamp(0.42, 1.04)
    };
    if x <= mid {
        return mid * (x / mid).powf(gamma);
    }
    let p = (3.4 - (dr - 11.0) * 0.34).clamp(1.15, 8.0);
    let u_raw = (gamma * (x - mid)) / head;
    let k = (dr - 11.0).max(0.0) * 0.18;
    let u_val = if k > 1e-4 { (1.0 + k * u_raw).ln() / k } else { u_raw };
    let shoulder = u_val / (1.0 + u_val.powf(p)).powf(1.0 / p);
    mid + head * shoulder
}

fn agx_rec2020_to_srgb_cpu(rec: [f32; 3], dr_stops: f32) -> [f32; 3] {
    let s = rec2020_to_srgb_gamut_compressed(rec);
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

fn linear_srgb_to_p3_cpu(c: [f32; 3]) -> [f32; 3] {
    [
        (0.8224621 * c[0] + 0.1775380 * c[1]).clamp(0.0, 1.0),
        (0.0331941 * c[0] + 0.9668058 * c[1]).clamp(0.0, 1.0),
        (0.0170827 * c[0] + 0.0723974 * c[1] + 0.9105199 * c[2]).clamp(0.0, 1.0),
    ]
}

fn linear_srgb_to_rec2020_cpu(c: [f32; 3]) -> [f32; 3] {
    [
        (0.6274039 * c[0] + 0.3292830 * c[1] + 0.0433131 * c[2]).clamp(0.0, 1.0),
        (0.0690973 * c[0] + 0.9195404 * c[1] + 0.0113623 * c[2]).clamp(0.0, 1.0),
        (0.0163914 * c[0] + 0.0880133 * c[1] + 0.8955953 * c[2]).clamp(0.0, 1.0),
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

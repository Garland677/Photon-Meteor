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

use crate::virtual_card::compute_virtual_grey_card_gain;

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

struct PreviewWorkspaceCache {
    cached_src_id: u64,
    cached_src_w: u32,
    cached_src_h: u32,
    cached_src_buf: Option<wgpu::Buffer>,

    work_w: u32,
    work_h: u32,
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

    out_w: u32,
    out_h: u32,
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


    last_act_maps: Option<std::sync::Arc<CachedActivationMaps>>,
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
            cached_src_buf: None,
            work_w: 0,
            work_h: 0,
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
            out_w: 0,
            out_h: 0,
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
            last_act_maps: None,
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
        let need_recreate = self.cached_src_buf.is_none()
            || self.cached_src_w != w
            || self.cached_src_h != h;
        let need_upload = need_recreate || image_id == 0 || self.cached_src_id != image_id;
        if need_recreate {
            let byte_len = ((w as usize) * (h as usize) * 16).max(16) as u64;
            self.cached_src_buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cached_src_rgb"),
                size: byte_len,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.cached_src_w = w;
            self.cached_src_h = h;
        }
        if need_upload {
            let src_vec4: Vec<[f32; 4]> = pixels.iter().map(|p| [p[0], p[1], p[2], 1.0]).collect();
            queue.write_buffer(
                self.cached_src_buf.as_ref().unwrap(),
                0,
                bytemuck::cast_slice(&src_vec4),
            );
            self.cached_src_id = image_id;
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
        let px_count = (w as usize) * (h as usize);
        let spec_byte_size = px_count * 16 * 4;
        if self.work_w != w || self.work_h != h || self.work_rgb_buf.is_none() {
            self.work_rgb_buf = Some(make_rw_buffer(device, "cache_work_rgb", px_count * 16));
            self.guide_a_buf = Some(make_rw_buffer(device, "cache_guide_a", px_count * 8));
            self.guide_b_buf = Some(make_rw_buffer(device, "cache_guide_b", px_count * 8));
            self.beam_buf = Some(make_rw_buffer(device, "cache_beam_spec", spec_byte_size));
            self.aux_spec_buf = Some(make_rw_buffer(device, "cache_aux_spec", spec_byte_size));
            self.emitted_buf = Some(make_rw_buffer(device, "cache_emitted", px_count * 16));
            self.zero_scalar_buf = Some(make_rw_buffer(device, "cache_zero_scalar", px_count * 4));
            self.chromo_latent_bufs.clear();
            self.raw_d_bufs.clear();
            self.diffused_b_bufs.clear();
            self.pending_up_bufs.clear();
            self.pending_down_bufs.clear();
            self.reflect_cap = 0;
            self.work_w = w;
            self.work_h = h;
        }
        while self.chromo_latent_bufs.len() < chromo_count {
            self.chromo_latent_bufs.push(make_rw_buffer(
                device,
                "cache_chromo_latent",
                spec_byte_size,
            ));
            self.raw_d_bufs
                .push(make_rw_buffer(device, "cache_raw_d", px_count * 4));
            self.diffused_b_bufs
                .push(make_rw_buffer(device, "cache_diffused_b", px_count * 4));
        }
        while self.pending_up_bufs.len() < reflect_count {
            self.pending_up_bufs
                .push(make_rw_buffer(device, "cache_pending_up", spec_byte_size));
            self.pending_down_bufs
                .push(make_rw_buffer(device, "cache_pending_down", spec_byte_size));
            self.reflect_cap = self.pending_up_bufs.len();
        }
    }

    fn ensure_out_buffers(&mut self, device: &wgpu::Device, ow: u32, oh: u32) {
        if self.out_w != ow || self.out_h != oh || self.out_rgba8_buf.is_none() {
            let out_bytes = ((ow as usize) * (oh as usize) * 4).max(16);
            self.out_rgba8_buf = Some(make_rw_buffer(device, "cache_out_rgba8", out_bytes));
            self.rb_rgba8_buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cache_rb8"),
                size: out_bytes as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.out_w = ow;
            self.out_h = oh;
        }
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
    pipe_input_tone: wgpu::ComputePipeline,

    // RGB -> 32-band spectrum
    bgl_rgb2spec: wgpu::BindGroupLayout,
    pipe_rgb2spec: wgpu::ComputePipeline,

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
    pipe_accum_competitive: wgpu::ComputePipeline,
    pipe_accum_texture_inhib: wgpu::ComputePipeline,
    pipe_chromo_emit: wgpu::ComputePipeline,

    // Ideal sensor
    bgl_sensor: wgpu::BindGroupLayout,
    pipe_sensor: wgpu::ComputePipeline,
    pipe_luma_reduce: wgpu::ComputePipeline,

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
            pipe_input_tone,
            bgl_rgb2spec,
            pipe_rgb2spec,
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
            pipe_accum_competitive,
            pipe_accum_texture_inhib,
            pipe_chromo_emit,
            bgl_sensor,
            pipe_sensor,
            pipe_luma_reduce,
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
        let tile_size = if dynamic_halo > 64 {
            768
        } else {
            DEFAULT_TILE_SIZE
        };

        let total_px = (img.width as usize) * (img.height as usize);
        let visible_chromo_count = doc
            .layers
            .iter()
            .filter(|l| l.visible && matches!(l.kind, LayerKind::Chromogenic(_)))
            .count();
        let input_meter_gain = compute_input_meter_gain(img, doc);

        if !photon_core::is_background_throttled()
            && total_px <= SINGLE_PASS_MAX_PIXELS
            && visible_chromo_count <= 6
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
            let throttled_tile_size = if photon_core::is_background_throttled() {
                tile_size.min(512)
            } else {
                tile_size
            };
            self.render_emitted_tiled(
                img,
                doc,
                throttled_tile_size,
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
        self.finalize_ideal_sensor_inner(img, doc, emitted_full, need_rgba16, need_hdr_linear)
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
        let mut cache = self.preview_cache.lock().unwrap();
        cache.ensure_src_buf(&self.device, &self.queue, image_id, w, h, &img.linear_rec2020);
        cache.ensure_work_buffers(&self.device, w, h, visible_chromo_count, reflect_count);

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

        let mut cache = self.preview_cache.lock().unwrap();
        cache.ensure_src_buf(&self.device, &self.queue, image_id, w, h, &img.linear_rec2020);
        cache.ensure_work_buffers(&self.device, w, h, visible_chromo_count, reflect_count);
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
        );

        let auto_gain = if let Some(ov_gain) = sensor_auto_gain_override {
            ov_gain
        } else {
            match doc.print.auto_exposure_mode {
                AutoExposureMode::FollowRestore => 1.0,
                AutoExposureMode::VirtualGreyCard => {
                    if bypass_imaging {
                        1.0
                    } else {
                        compute_virtual_grey_card_gain(doc)
                    }
                }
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
                    enc.copy_buffer_to_buffer(&c.luma_partial_buf, 0, &c.luma_rb_buf, 0, 64 * 16);
                    self.queue.submit(Some(enc.finish()));
                    let partials: Vec<[f32; 4]> = readback_vec(&self.device, &c.luma_rb_buf)?;
                    let sum_y: f64 = partials.iter().map(|v| v[0] as f64).sum();
                    let mean_y = (sum_y / ((w as usize) * (h as usize)).max(1) as f64) as f32;
                    enc = self
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("fast_preview_sensor_enc"),
                        });
                    if mean_y > 1e-5 {
                        (0.184 / mean_y).clamp(1e-3, 1e3)
                    } else {
                        1.0
                    }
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
                    [full_dims[0], full_dims[1], zoom_in, full_dims[3]]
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
                entry_buf(3, &c.dummy_hdr_buf),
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

        let rgba8: Vec<u8> = readback_vec(&self.device, c.rb_rgba8_buf.as_ref().unwrap())?;
        Ok(RenderOutput {
            width: ow,
            height: oh,
            rgba8,
            rgba16: None,
            hdr_linear_rec2020: None,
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
        let halo_norm = (0.045 + max_scatter * 0.09).clamp(0.045, 0.16);
        let sub_x0 = (min_sx - halo_norm).clamp(0.0, 0.98);
        let sub_y0 = (min_sy - halo_norm).clamp(0.0, 0.98);
        let sub_x1 = (max_sx + halo_norm).clamp(sub_x0 + 0.02, 1.0);
        let sub_y1 = (max_sy + halo_norm).clamp(sub_y0 + 0.02, 1.0);
        let sub_w = (sub_x1 - sub_x0).max(0.02);
        let sub_h = (sub_y1 - sub_y0).max(0.02);

        let vis_aspect = ((rot_w * eff_crop[2]) / (rot_h * eff_crop[3]).max(1e-5)).max(0.05);
        let native_vis_w = ((max_sx - min_sx) * sw_full).max(16.0);
        let native_vis_h = ((max_sy - min_sy) * sh_full).max(16.0);
        let native_vis_short = native_vis_w.min(native_vis_h);
        let target_short = (spec.viewport_short_px.clamp(240, 2200) as f32)
            .min((native_vis_short * 1.15).max(240.0));
        let (mut ow, mut oh) = if vis_aspect >= 1.0 {
            ((target_short * vis_aspect).round() as u32, target_short.round() as u32)
        } else {
            (target_short.round() as u32, (target_short / vis_aspect).round() as u32)
        };
        ow = ow.max(64);
        oh = oh.max(64);
        let max_out_px = work_px_cap.min(2_400_000_usize);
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
        let max_work_px = work_px_cap;
        if (work_w as usize) * (work_h as usize) > max_work_px {
            let s = (max_work_px as f32 / ((work_w as f32) * (work_h as f32))).sqrt();
            work_w = ((work_w as f32 * s).floor() as u32).max(64);
            work_h = ((work_h as f32 * s).floor() as u32).max(64);
        }

        // Cache cropped ROI DecodedImage so slider drags while zoomed stay zero-resample!
        let mut roi_key: u64 = 0xcbf29ce484222325_u64;
        for v in [
            base_id,
            if full_img.is_some() { 1 } else { 0 },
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

        let cropped = {
            let mut cache = self.preview_cache.lock().unwrap();
            if cache.last_roi_key == roi_key {
                if let Some(cached) = &cache.last_roi_img {
                    cached.clone()
                } else {
                    let res = resample_decoded_subrect(src, sub_x0, sub_y0, sub_w, sub_h, work_w, work_h);
                    cache.last_roi_key = roi_key;
                    cache.last_roi_img = Some(res.clone());
                    res
                }
            } else {
                drop(cache);
                let res = resample_decoded_subrect(src, sub_x0, sub_y0, sub_w, sub_h, work_w, work_h);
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
        let act_maps: Option<std::sync::Arc<CachedActivationMaps>> = None;
        let mut full_emitted = vec![[0.0_f32, 0.0, 0.0, 1.0]; (w as usize) * (h as usize)];

        let mut ty = 0_u32;
        while ty < h {
            let tile_h = tile_size.min(h - ty);
            let mut tx = 0_u32;
            while tx < w {
                let tile_w = tile_size.min(w - tx);

                let rx0 = tx.saturating_sub(tile_halo);
                let ry0 = ty.saturating_sub(tile_halo);
                let rx1 = (tx + tile_w + tile_halo).min(w);
                let ry1 = (ty + tile_h + tile_halo).min(h);
                let rw = rx1 - rx0;
                let rh = ry1 - ry0;

                let mut region_pixels = Vec::with_capacity((rw * rh) as usize);
                for py in ry0..ry1 {
                    let row_start = (py as usize) * (w as usize) + (rx0 as usize);
                    region_pixels
                        .extend_from_slice(&img.linear_rec2020[row_start..row_start + rw as usize]);
                }

                let tile_sub = [
                    rx0 as f32 / (w.max(1) as f32),
                    ry0 as f32 / (h.max(1) as f32),
                    rw as f32 / (w.max(1) as f32),
                    rh as f32 / (h.max(1) as f32),
                ];
                let region_out = {
                    let _gpu_slot = photon_core::acquire_export_gpu_slot();
                    self.render_emitted_region(
                        &region_pixels,
                        rw,
                        rh,
                        doc,
                        w,
                        h,
                        input_meter_gain,
                        act_maps.as_deref().map(|m| (m, tile_sub)),
                    )?
                };

                let off_x = (tx - rx0) as usize;
                let off_y = (ty - ry0) as usize;
                for dy in 0..(tile_h as usize) {
                    let src_start = (off_y + dy) * (rw as usize) + off_x;
                    let dst_start = ((ty as usize) + dy) * (w as usize) + (tx as usize);
                    full_emitted[dst_start..dst_start + (tile_w as usize)]
                        .copy_from_slice(&region_out[src_start..src_start + (tile_w as usize)]);
                }

                if photon_core::is_background_throttled() {
                    // Yield GPU/SurfaceFlinger frame window so Camera2 main preview stays 60fps.
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }

                tx += tile_size;
            }
            ty += tile_size;
        }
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
    ) {
        let s = scattering.clamp(0.0, 1.0);
        if s <= 1e-4 {
            return;
        }
        let full_bytes = (w as usize) * (h as usize) * 16 * 4;
        let sharp_buf = make_rw_buffer(&self.device, "scatter_sharp_backup", full_bytes);
        enc.copy_buffer_to_buffer(beam_buf, 0, &sharp_buf, 0, full_bytes as u64);

        // Build up to 4 octave pyramid levels normalized by resolution (independent of interactive tier)
        let _ = quality_level;
        let scale_factor = (short_side / 800.0).clamp(0.35, 3.0);
        let max_levels = 4;
        let max_rad = 12.0;
        let mut level_dims: Vec<(u32, u32)> = vec![(w, h)];
        let mut raw_levels: Vec<wgpu::Buffer> = Vec::new();
        let mut blurred_levels: Vec<wgpu::Buffer> = Vec::new();
        let mut cw = w;
        let mut ch = h;

        for _ in 0..max_levels {
            if cw <= 8 || ch <= 8 {
                break;
            }
            let nw = cw.div_ceil(2).max(1);
            let nh = ch.div_ceil(2).max(1);
            let lvl_bytes = (nw as usize) * (nh as usize) * 16 * 4;
            let dst = make_rw_buffer(&self.device, "scatter_pyr_down", lvl_bytes);
            let scratch = make_rw_buffer(&self.device, "scatter_pyr_scratch", lvl_bytes);
            let src_ref = raw_levels.last().unwrap_or(beam_buf);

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
                    entry_buf(3, &dst),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_spec_down);
                pass.set_bind_group(0, &bg_down, &[]);
                pass.dispatch_workgroups(nw.div_ceil(8), nh.div_ceil(8), 1);
            }

            // Copy downsampled level before blurring so next level builds from crisp box pyramid
            let next_raw = make_rw_buffer(&self.device, "scatter_raw_copy", lvl_bytes);
            enc.copy_buffer_to_buffer(&dst, 0, &next_raw, 0, lvl_bytes as u64);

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
                    entry_buf(2, &dst),
                    entry_buf(3, &scratch),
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
            raw_levels.push(next_raw);
            blurred_levels.push(dst);
            cw = nw;
            ch = nh;
        }

        if blurred_levels.is_empty() {
            return;
        }

        // Progressive Moffat heavy-tail reconstruction from coarsest -> finest
        const MOFFAT_WEIGHTS: [f32; 4] = [0.38, 0.28, 0.20, 0.14];
        let k = blurred_levels.len();
        let w_slice = &MOFFAT_WEIGHTS[..k];
        let w_sum: f32 = w_slice.iter().sum();

        let tail_buf = make_rw_buffer(&self.device, "scatter_tail_full", full_bytes);
        let up_scratch = make_rw_buffer(&self.device, "scatter_up_scratch", full_bytes);

        let mut cur_acc = blurred_levels.pop().unwrap();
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
                    entry_buf(2, &cur_acc),
                    entry_buf(3, &up_scratch),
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
            let dst_buf = &blurred_levels[lvl - 1];
            let lvl_bytes = (dw_l as usize) * (dh_l as usize) * 16 * 4;
            let upsampled = make_rw_buffer(&self.device, "scatter_lvl_up", lvl_bytes);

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
                    entry_buf(2, &cur_acc),
                    entry_buf(3, &upsampled),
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
                    entry_buf(3, &upsampled),
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipe_spec_blend);
                pass.set_bind_group(0, &bg_mix, &[]);
                pass.dispatch_workgroups(dw_l.div_ceil(8), dh_l.div_ceil(8), 1);
            }
            cur_acc = dst_buf.clone();
        }

        // Upsample level 1 -> full resolution (tail_buf)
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
                entry_buf(2, &cur_acc),
                entry_buf(3, &tail_buf),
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
        enc.copy_buffer_to_buffer(&sharp_buf, 0, beam_buf, 0, full_bytes as u64);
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
                entry_buf(3, &tail_buf),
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
        let beam_buf = make_rw_buffer(&self.device, "beam_spec", spec_byte_size);
        let aux_spec_buf = make_rw_buffer(&self.device, "aux_spec", spec_byte_size);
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
                        spec_byte_size,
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
        let act_w = ref_img.width.max(1);
        let act_h = ref_img.height.max(1);

        let key = compute_activation_cache_key(
            ref_id,
            act_w,
            act_h,
            doc,
            input_meter_gain,
        );
        let mut prev_cached: Option<std::sync::Arc<CachedActivationMaps>> = None;

        if ref_id != 0 {
            let cache = self.preview_cache.lock().unwrap();
            if let Some(cached) = &cache.last_act_maps {
                if cached.key == key {
                    return Some(std::sync::Arc::clone(cached));
                }
                if cached.act_w == act_w && cached.act_h == act_h {
                    prev_cached = Some(std::sync::Arc::clone(cached));
                }
            }
        }

        let computed = self.compute_activation_incremental(
            ref_img,
            ref_id,
            doc,
            input_meter_gain,
            key,
            prev_cached.as_deref(),
        );
        let arc = std::sync::Arc::new(computed);
        if ref_id != 0 {
            let mut cache = self.preview_cache.lock().unwrap();
            cache.last_act_maps = Some(std::sync::Arc::clone(&arc));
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
    ) {
        let px_count = (w as usize) * (h as usize);
        let spec_byte_size = px_count * 16 * 4;
        let basis = spectral_basis();

        enc.clear_buffer(emitted_buf, 0, None);
        for lat in chromo_latent_bufs {
            enc.clear_buffer(lat, 0, None);
        }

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
        let luma_curve_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("luma_curve_lut"),
            contents: bytemuck::cast_slice(&luma_curve_data),
            usage: wgpu::BufferUsages::STORAGE,
        });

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
                entry_buf(5, &luma_curve_buf),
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
        let mut chromo_ref_energies: Vec<f32> = Vec::new();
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

        // Pass 1: Input adjust + RGB->Spectrum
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

            if !bypass_imaging {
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

        let mut layer_resps: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(n_layers);
        let mut filter_trans_bufs: Vec<Option<wgpu::Buffer>> = Vec::with_capacity(n_layers);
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
                    let stray_w =
                        evaluate_stray_light_weights(&ch.sources, &base_resp, ch.stray_light_tolerance);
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

        // Pass 2: Exact per-interface wavefront traversal (up to 3 reflections).
        let max_bounces = if has_any_reflection { 3 } else { 0 };
        let mut going_down = true;
        let mut has_pending_up = vec![false; n_layers];
        let mut has_pending_down = vec![false; n_layers];
        let mut remaining_energy_bound = 1.0_f32;

        // Per-chromogenic-layer Texture Activation inhibitor release buffers (`y < 1` self, `y > 1` inter).
        let mut tex_self_bufs: Vec<Option<wgpu::Buffer>> =
            (0..chromo_layers.len()).map(|_| None).collect();
        let mut tex_inter_bufs: Vec<Option<wgpu::Buffer>> =
            (0..chromo_layers.len()).map(|_| None).collect();
        let mut tex_computed = vec![false; chromo_layers.len()];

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

        // Pass 3: Compute band-normalized raw D_i and spatially diffused B_i ONLY for active DIR layers
        let inhib_sigma = (short_side * 0.004).clamp(1.5, 12.0);
        let inhib_rad = (inhib_sigma * 2.0).round().clamp(2.0, 20.0);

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
                    entry_buf(5, dummy_curve_buf),
                    entry_buf(6, dummy_curve_buf),
                    entry_buf(7, &self.cie_basis_buf),
                    entry_buf(8, &self.hue_spec_lut_buf),
                ],
            });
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
                        entry_buf(5, dummy_curve_buf),
                        entry_buf(6, dummy_curve_buf),
                        entry_buf(7, &self.cie_basis_buf),
                        entry_buf(8, &self.hue_spec_lut_buf),
                    ],
                }))
            } else {
                None
            };
            {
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
            let ca_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("curve_a_lut"),
                    contents: bytemuck::cast_slice(&ca_data),
                    usage: wgpu::BufferUsages::STORAGE,
                });
            let cb_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("curve_b_lut"),
                    contents: bytemuck::cast_slice(&cb_data),
                    usage: wgpu::BufferUsages::STORAGE,
                });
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
                    entry_buf(5, &ca_buf),
                    entry_buf(6, &cb_buf),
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
                        spec_byte_size,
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
        )
    }

    fn finalize_ideal_sensor_inner(
        &self,
        img: &DecodedImage,
        doc: &EditDocument,
        emitted_full: &[[f32; 4]],
        need_rgba16: bool,
        need_hdr_linear: bool,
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
            AutoExposureMode::VirtualGreyCard => compute_virtual_grey_card_gain(doc),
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
        // While Camera2 is live (background throttled), always finalize on CPU to avoid
        // allocating large full-res Vulkan storage/readback buffers alongside the camera pipeline.
        if !photon_core::is_background_throttled() && max_buf_bytes <= 96 * 1024 * 1024 {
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
        ))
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
    }
}

/// Renders an ungraded original preview (clean neutral DRT) for eyedropper and long-press comparison.
pub fn render_original_preview(img: &DecodedImage) -> RenderOutput {
    render_original_preview_oriented(img, 0)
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

    let rows: Vec<(Vec<u8>, Vec<u16>, Vec<[f32; 4]>)> = (0..oh)
        .into_par_iter()
        .map(|oy| {
            let mut r8 = Vec::with_capacity(ow as usize * 4);
            let mut r16 = if need_rgba16 {
                Vec::with_capacity(ow as usize * 4)
            } else {
                Vec::new()
            };
            let mut rhdr = if need_hdr_linear {
                Vec::with_capacity(ow as usize)
            } else {
                Vec::new()
            };

            let v = (oy as f32 + 0.5) / oh as f32;
            for ox in 0..ow {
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

                let rec = if res_scale < 0.98 {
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
                };

                let hdr = [rec[0] * total_gain, rec[1] * total_gain, rec[2] * total_gain];
                let disp = agx_rec2020_to_srgb_cpu(hdr, dr_stops);
                let out_lin = match cs {
                    OutputColorSpace::SRgb => disp,
                    OutputColorSpace::DisplayP3 => linear_srgb_to_p3_cpu(disp),
                    OutputColorSpace::Rec2020 => linear_srgb_to_rec2020_cpu(disp),
                };
                let enc = [
                    srgb_oetf(out_lin[0]),
                    srgb_oetf(out_lin[1]),
                    srgb_oetf(out_lin[2]),
                ];

                let n0 =
                    (52.9829189_f32 * ((ox as f32 * 0.06711056 + oy as f32 * 0.00583715).fract()))
                        .fract();
                let n1 = (52.9829189_f32
                    * (((ox as f32 + 1.7) * 0.06711056 + (oy as f32 + 3.1) * 0.00583715).fract()))
                .fract();
                let dither = (n0 - n1) / 255.0;

                r8.push(((enc[0] + dither).clamp(0.0, 1.0) * 255.0).round() as u8);
                r8.push(((enc[1] + dither).clamp(0.0, 1.0) * 255.0).round() as u8);
                r8.push(((enc[2] + dither).clamp(0.0, 1.0) * 255.0).round() as u8);
                r8.push(255);

                if need_rgba16 {
                    r16.push((enc[0].clamp(0.0, 1.0) * 65535.0).round() as u16);
                    r16.push((enc[1].clamp(0.0, 1.0) * 65535.0).round() as u16);
                    r16.push((enc[2].clamp(0.0, 1.0) * 65535.0).round() as u16);
                    r16.push(65535);
                }
                if need_hdr_linear {
                    rhdr.push([hdr[0], hdr[1], hdr[2], 1.0]);
                }
            }
            (r8, r16, rhdr)
        })
        .collect();

    let mut rgba8 = Vec::with_capacity(ow as usize * oh as usize * 4);
    let mut rgba16 = need_rgba16.then(|| Vec::with_capacity(ow as usize * oh as usize * 4));
    let mut hdr_linear_rec2020 =
        need_hdr_linear.then(|| Vec::with_capacity(ow as usize * oh as usize));
    for (r8, r16, rhdr) in rows {
        rgba8.extend_from_slice(&r8);
        if let Some(dst16) = &mut rgba16 {
            dst16.extend_from_slice(&r16);
        }
        if let Some(dsth) = &mut hdr_linear_rec2020 {
            dsth.extend_from_slice(&rhdr);
        }
    }
    RenderOutput {
        width: ow,
        height: oh,
        rgba8,
        rgba16,
        hdr_linear_rec2020,
    }
}

fn rec2020_to_linear_srgb(c: [f32; 3]) -> [f32; 3] {
    [
        (1.6604910 * c[0] - 0.5876411 * c[1] - 0.0728499 * c[2]).max(0.0),
        (-0.1245505 * c[0] + 1.1328999 * c[1] - 0.0083494 * c[2]).max(0.0),
        (-0.0181508 * c[0] - 0.1005789 * c[1] + 1.1187297 * c[2]).max(0.0),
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
    let s = rec2020_to_linear_srgb(rec);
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

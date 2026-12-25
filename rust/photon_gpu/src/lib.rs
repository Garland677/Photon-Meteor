//! Lossless 16-bit/32-bit floating-point wgpu compute pipeline for Photon Meteor.

pub mod pipeline;

use std::borrow::Cow;

pub use pipeline::{
    compute_input_meter_gain, render_original_preview, render_original_preview_oriented, GpuError,
    RenderOutput, SpectralGpuEngine, ViewportRoiSpec,
};

#[derive(Debug, Clone)]
pub struct GpuProbeResult {
    pub backend: String,
    pub adapter_name: String,
    pub device_type: String,
    pub compute_smoke_ok: bool,
    pub diagnostic: String,
}

impl GpuProbeResult {
    pub fn to_summary_string(&self) -> String {
        format!(
            "[{}] {} | {} ({}) | compute={}",
            photon_core::ENGINE_VERSION,
            self.backend,
            self.adapter_name,
            self.device_type,
            self.compute_smoke_ok
        )
    }
}

/// Probes the available wgpu backend/adapter and runs a minimal f32 compute shader smoke test.
pub fn probe_gpu() -> GpuProbeResult {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL,
        ..Default::default()
    });

    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    })) {
        Some(a) => a,
        None => {
            return GpuProbeResult {
                backend: "None".to_string(),
                adapter_name: "Unavailable".to_string(),
                device_type: "None".to_string(),
                compute_smoke_ok: false,
                diagnostic: "No compatible wgpu adapter found".to_string(),
            };
        }
    };

    let info = adapter.get_info();
    let backend = format!("{:?}", info.backend);
    let adapter_name = info.name.clone();
    let device_type = format!("{:?}", info.device_type);

    let (device, queue) = match pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("photon_probe_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            memory_hints: wgpu::MemoryHints::Performance,
        },
        None,
    )) {
        Ok(pair) => pair,
        Err(e) => {
            return GpuProbeResult {
                backend,
                adapter_name,
                device_type,
                compute_smoke_ok: false,
                diagnostic: format!("request_device failed: {e}"),
            };
        }
    };

    let compute_ok = run_compute_smoke(&device, &queue);
    GpuProbeResult {
        backend,
        adapter_name,
        device_type,
        compute_smoke_ok: compute_ok,
        diagnostic: if compute_ok {
            "OK".to_string()
        } else {
            "Compute readback mismatch".to_string()
        },
    }
}

fn run_compute_smoke(device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("smoke_compute"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(
            r#"
@group(0) @binding(0) var<storage, read_write> data: array<f32>;

@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    data[id.x] = data[id.x] * 2.0 + 0.184;
}
"#,
        )),
    });

    let input: [f32; 4] = [0.5, 1.0, 2.0, 4.0];
    let byte_len = std::mem::size_of_val(&input) as u64;

    let storage_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("smoke_storage"),
        size: byte_len,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&storage_buf, 0, bytemuck::cast_slice(&input));

    let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("smoke_readback"),
        size: byte_len,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("smoke_bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("smoke_bg"),
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: storage_buf.as_entire_binding(),
        }],
    });

    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("smoke_layout"),
        bind_group_layouts: &[&bgl],
        push_constant_ranges: &[],
    });

    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("smoke_pipeline"),
        layout: Some(&layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("smoke_encoder"),
    });
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("smoke_pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(4, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&storage_buf, 0, &readback_buf, 0, byte_len);
    queue.submit(Some(encoder.finish()));

    let slice = readback_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::Maintain::Wait);

    if rx.recv().ok().and_then(|r| r.ok()).is_none() {
        return false;
    }

    let data = slice.get_mapped_range();
    let result: &[f32] = bytemuck::cast_slice(&data);
    let ok = (result[0] - 1.184).abs() < 1e-4 && (result[1] - 2.184).abs() < 1e-4;
    drop(data);
    readback_buf.unmap();
    ok
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};

    use photon_core::decode::{decode_image_file, DecodedImage};
    use photon_core::schema::{ChromogenicLayer, EditDocument, FilterLayer, LayerItem, LayerKind, WavelengthSource};

    use super::*;

    fn test_engine() -> std::sync::MutexGuard<'static, SpectralGpuEngine> {
        static ENGINE: OnceLock<Mutex<SpectralGpuEngine>> = OnceLock::new();
        ENGINE
            .get_or_init(|| Mutex::new(SpectralGpuEngine::new().expect("init SpectralGpuEngine")))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn synthetic_gradient(w: u32, h: u32) -> DecodedImage {
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let u = x as f32 / (w - 1).max(1) as f32;
                let v = y as f32 / (h - 1).max(1) as f32;
                let r = 0.04 + 0.6 * u;
                let g = 0.184;
                let b = 0.04 + 0.6 * v;
                pixels.push([r, g, b]);
            }
        }
        DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        }
    }

    #[test]
    fn gpu_probe_runs_without_panic() {
        let _guard = test_engine();
        let res = probe_gpu();
        assert!(!res.backend.is_empty());
    }

    #[test]
    fn spectral_pipeline_neutral_and_exposure_monotonic() {
        let engine = test_engine();
        let img = DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[0.184, 0.184, 0.184]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        let out_mid = engine.render_frame(&img, &doc, false).expect("render neutral");

        doc.input.exposure_ev = 2.0;
        let out_bright = engine.render_frame(&img, &doc, false).expect("render +2EV");

        doc.input.exposure_ev = -2.0;
        let out_dark = engine.render_frame(&img, &doc, false).expect("render -2EV");

        let mid_c = out_mid.rgba8[(16 * 32 + 16) * 4];
        let bright_c = out_bright.rgba8[(16 * 32 + 16) * 4];
        let dark_c = out_dark.rgba8[(16 * 32 + 16) * 4];

        assert!(dark_c < mid_c && mid_c < bright_c, "dark={dark_c}, mid={mid_c}, bright={bright_c}");
    }

    #[test]
    fn chromogenic_absorption_one_blocks_lower_layer() {
        let engine = test_engine();
        let img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.184, 0.184, 0.184]; 16 * 16],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_doc = |top_abs: f32| {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            doc.layers = vec![
                LayerItem {
                    id: "top".into(),
                    name: "Top Blocker".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        sources: vec![WavelengthSource {
                            wavelength_nm: 545.0,
                            tolerance_nm: 120.0,
                            softness: 0.0, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                        }],
                        absorption: top_abs,
                        gain: 0.0, // Top absorbs light without emitting so only bottom output is observed
                        ..ChromogenicLayer::default()
                    }),
                },
                LayerItem {
                    id: "bottom".into(),
                    name: "Bottom Green".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        sources: vec![WavelengthSource {
                            wavelength_nm: 545.0,
                            tolerance_nm: 100.0,
                            softness: 0.0, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                        }],
                        absorption: 1.0,
                        gain: 1.0,
                        ..ChromogenicLayer::default()
                    }),
                },
            ];
            doc
        };

        // Use fixed SceneAverage disabled? No, test directly via exposure without virtual card compensating gain=0:
        // Since gain=0 on top makes virtual card compensate bottom, disable gain change by keeping top visible=false vs top abs=1.0
        let mut doc_half = make_doc(0.5);
        doc_half.layers[0].kind = LayerKind::Filter(FilterLayer {
            filter_curve: photon_core::schema::Curve1D {
                points: vec![
                    photon_core::schema::CurvePoint { x: 380.0, y: 0.5 },
                    photon_core::schema::CurvePoint { x: 780.0, y: 0.5 },
                ],
            },
            scattering: 0.0,
            scattering_threshold: 0.0,
            reflection: 0.25,
        });
        let out = engine.render_frame(&img, &doc_half, false).expect("filter reflection pass");
        assert!(out.rgba8.iter().any(|&v| v > 0));

        // Now verify absorption=1.0 vs absorption=0.5 directly with fixed manual gain=0 + print ev
        let mut doc_a = make_doc(1.0);
        doc_a.print.exposure_ev = 0.0;
        let mut doc_b = make_doc(0.5);
        doc_b.print.exposure_ev = 0.0;
        // Both have identical gain compensation if top layer absorbs 1.0 -> bottom receives 0 -> emitted == 0!
        let out_blocked = engine.render_frame(&img, &doc_a, true).expect("render blocked");
        let hdr = out_blocked.hdr_linear_rec2020.unwrap();
        let max_val = hdr[0][0].max(hdr[0][1]).max(hdr[0][2]);
        assert!(max_val < 1e-4, "expected bottom layer completely blocked when top absorption=1.0, got {max_val}");
    }

    #[test]
    fn tiled_rendering_matches_single_pass() {
        let engine = test_engine();
        let img = synthetic_gradient(128, 96);
        let doc = EditDocument::default();

        let single = engine
            .render_frame_with_threshold(&img, &doc, false, 1_000_000, 512, 32)
            .expect("single pass");
        let tiled = engine
            .render_frame_with_threshold(&img, &doc, false, 100, 64, 24)
            .expect("tiled pass");

        assert_eq!(single.rgba8.len(), tiled.rgba8.len());
        let max_diff = single
            .rgba8
            .iter()
            .zip(tiled.rgba8.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(max_diff <= 2, "tile seam diff too large: {max_diff}");
    }

    #[test]
    fn optional_raw_gpu_render_and_distortion() {
        let Some(arw_path) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        let engine = test_engine();
        let img = decode_image_file(&arw_path, Some(1000)).expect("decode RAW");

        let mut doc = EditDocument::default();
        doc.print.distortion_strength = 0.0;
        let out_no_dist = engine.render_frame(&img, &doc, false).expect("render without distortion");

        doc.print.distortion_strength = 1.0;
        let out_dist = engine.render_frame(&img, &doc, false).expect("render with distortion");

        assert_eq!(out_no_dist.width, img.width);
        assert_eq!(out_dist.width, img.width);

        // Verify image is non-black and corner pixels shifted if distortion metadata exists
        let mean_luma: f64 = out_no_dist
            .rgba8
            .chunks_exact(4)
            .map(|px| (px[0] as f64 + px[1] as f64 + px[2] as f64) / 3.0)
            .sum::<f64>()
            / (out_no_dist.width as f64 * out_no_dist.height as f64);
        assert!(mean_luma > 10.0 && mean_luma < 245.0, "unexpected mean luma: {mean_luma}");

        if img.distortion.is_some() {
            let corner_diff: u64 = (0..100)
                .map(|i| out_no_dist.rgba8[i].abs_diff(out_dist.rgba8[i]) as u64)
                .sum();
            assert!(corner_diff > 50, "expected distortion to displace corner pixels, diff={corner_diff}");
        }
    }

    fn save_debug_png_if_requested(name: &str, out: &RenderOutput) {
        if let Ok(dir) = std::env::var("PHOTON_SAVE_VERIFY_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let p = Path::new(&dir).join(name);
            let opts = photon_core::export::ExportOptions {
                format: photon_core::export::ExportFormat::Png,
                quality: 95,
                keep_metadata: false,
                keep_gps: false,
                color_space: Some(photon_core::schema::OutputColorSpace::SRgb),
                ..Default::default()
            };
            let _ = photon_core::export::export_rendered_image(
                None,
                &p,
                out.width,
                out.height,
                &out.rgba8,
                None,
                None,
                &opts,
            );
        }
    }

    /// Issue #2: Default look must be neutral (no yellow cast) and SOOC-like (true black, bright white, clean colors).
    #[test]
    fn issue2_default_neutral_grey_and_color_chart() {
        let engine = test_engine();
        let w = 240_u32;
        let h = 160_u32;
        // Row 0: 6-step neutral grey ramp (0.0, 0.04, 0.184, 0.45, 0.75, 1.0)
        // Row 1: 6 vivid colors (Red, Green, Blue, Cyan, Magenta, Yellow)
        let greys: [[f32; 3]; 6] = [
            [0.0, 0.0, 0.0],
            [0.04, 0.04, 0.04],
            [0.184, 0.184, 0.184],
            [0.45, 0.45, 0.45],
            [0.75, 0.75, 0.75],
            [1.0, 1.0, 1.0],
        ];
        let colors: [[f32; 3]; 6] = [
            [0.65, 0.06, 0.06], // Red
            [0.06, 0.55, 0.06], // Green
            [0.06, 0.08, 0.70], // Blue
            [0.06, 0.50, 0.55], // Cyan
            [0.55, 0.06, 0.55], // Magenta
            [0.65, 0.55, 0.06], // Yellow
        ];
        let mut pixels = vec![[0.0_f32; 3]; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let col = ((x * 6) / w).min(5) as usize;
                pixels[(y * w + x) as usize] = if y < h / 2 { greys[col] } else { colors[col] };
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        let out = engine.render_frame(&img, &doc, false).expect("render color chart");
        save_debug_png_if_requested("01_color_chart_default.png", &out);

        let sample_patch = |row: u32, col: u32| -> [u8; 3] {
            let sx = col * (w / 6) + (w / 12);
            let sy = row * (h / 2) + (h / 4);
            let idx = ((sy * w + sx) * 4) as usize;
            [out.rgba8[idx], out.rgba8[idx + 1], out.rgba8[idx + 2]]
        };

        // Check every neutral grey patch has near-zero R/G/B cast (no yellow!)
        for col in 0..6 {
            let p = sample_patch(0, col);
            let spread = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
            assert!(
                spread <= 8,
                "grey patch {col} has color cast: RGB={:?} (spread={spread})",
                p
            );
        }
        let black = sample_patch(0, 0);
        let mid = sample_patch(0, 2);
        let white = sample_patch(0, 5);
        assert!(black[0] <= 5, "black lifted: {:?}", black);
        assert!((mid[0] as i32 - 119).abs() <= 10, "midgrey off 0.184 anchor: {:?}", mid);
        assert!(white[0] >= 220, "white too grey/dark: {:?}", white);

        // Check vivid primaries preserve their dominant channels cleanly
        let red = sample_patch(1, 0);
        let green = sample_patch(1, 1);
        let blue = sample_patch(1, 2);
        let magenta = sample_patch(1, 4);
        assert!(red[0] > red[1] + 80 && red[0] > red[2] + 80, "red={:?}", red);
        assert!(green[1] > green[0] + 80 && green[1] > green[2] + 80, "green={:?}", green);
        assert!(blue[2] > blue[0] + 80 && blue[2] > blue[1] + 80, "blue={:?}", blue);
        assert!(magenta[0] > magenta[1] + 60 && magenta[2] > magenta[1] + 60, "magenta={:?}", magenta);
    }

    /// Issues #4 & #8: Single chromogenic layer (even with 2 W sources) + Curve B full visible color
    /// must respond on BOTH left (x < 0) and right (x > 0) halves, cover Magenta, and NEVER turn B&W.
    #[test]
    fn issue4_and_8_curve_b_absolute_visible_color_and_right_half() {
        let engine = test_engine();
        let w = 256_u32;
        let h = 64_u32;
        // Horizontal EV ramp from -4 EV to +3.5 EV around 0.184
        let mut pixels = vec![[0.0_f32; 3]; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let ev = -4.0 + 7.5 * (x as f32 / (w - 1) as f32);
                let val = 0.184 * ev.exp2();
                pixels[(y * w + x) as usize] = [val, val, val];
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // Single chromogenic layer with 2 distinct W ranges (blue 455nm + red 635nm)
        // Curve B maps shadows (x=-6) -> Blue (0.15), highlights (x=+6) -> Magenta (0.91)
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.layers = vec![LayerItem {
            id: "single".into(),
            name: "Single Multi-W".into(),
            visible: true,
            collapsed: false,
            kind: LayerKind::Chromogenic(ChromogenicLayer {
                sources: vec![
                    WavelengthSource { wavelength_nm: 455.0, tolerance_nm: 90.0, softness: 0.4 , tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None},
                    WavelengthSource { wavelength_nm: 635.0, tolerance_nm: 90.0, softness: 0.4 , tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None},
                ],
                curve_b: photon_core::schema::Curve1D {
                    points: vec![
                        photon_core::schema::CurvePoint { x: -6.0, y: 0.15 }, // Blue in shadows
                        photon_core::schema::CurvePoint { x: 0.0, y: 0.45 },  // Green at midgrey
                        photon_core::schema::CurvePoint { x: 2.5, y: 0.91 },  // Magenta in highlights
                        photon_core::schema::CurvePoint { x: 6.0, y: 0.91 },  // Magenta to top
                    ],
                },
                curve_b_version: photon_core::schema::CURVE_B_VERSION_ABSOLUTE_HUE,
                curve_b_enabled: true,
                output_softness: 0.1,
                ..ChromogenicLayer::default()
            }),
        }];

        let out_mag = engine.render_frame(&img, &doc, false).expect("render curve b gradient");
        save_debug_png_if_requested("02_curve_b_single_layer_gradient.png", &out_mag);

        // Now change ONLY the right half (x = +2.5..+6) from Magenta (0.91) to Green (0.45)
        let mut doc_right_changed = doc.clone();
        if let LayerKind::Chromogenic(ref mut ch) = doc_right_changed.layers[0].kind {
            ch.curve_b.points[2].y = 0.45;
            ch.curve_b.points[3].y = 0.45;
        }
        let out_green_hi = engine.render_frame(&img, &doc_right_changed, false).expect("render right changed");

        let px = |o: &RenderOutput, x: u32| -> [u8; 3] {
            let i = ((32 * w + x) * 4) as usize;
            [o.rgba8[i], o.rgba8[i + 1], o.rgba8[i + 2]]
        };

        // Highlight region (x=225, ~+2.6 EV) in out_mag must be vivid Magenta (R & B >> G, NOT B&W!)
        let hi_mag = px(&out_mag, 225);
        let hi_green = px(&out_green_hi, 225);
        assert!(
            hi_mag[0] > hi_mag[1] + 50 && hi_mag[2] > hi_mag[1] + 50,
            "Curve B highlight expected vivid Magenta, got RGB={:?}",
            hi_mag
        );
        // Changing right-half control point MUST visibly change highlight color
        let right_diff = hi_mag[0].abs_diff(hi_green[0]) as i32
            + hi_mag[1].abs_diff(hi_green[1]) as i32
            + hi_mag[2].abs_diff(hi_green[2]) as i32;
        assert!(
            right_diff > 40,
            "Curve B right half had no effect! mag={:?}, green={:?}",
            hi_mag,
            hi_green
        );
    }

    /// Issue #6: Increasing neighbor & cross inhibition on a dominant layer MUST increase its purity
    /// (suppress competing layers without lowering the dominant layer's own purity).
    #[test]
    fn issue6_inhibition_boosts_target_layer_purity() {
        let engine = test_engine();
        // Slightly impure red patch (strong Red, moderate Green contamination, slight Blue contamination)
        let img = DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[0.65, 0.24, 0.14]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let run_red_inhib = |tol: f32, adj: f32, cross: f32| -> [f32; 3] {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            // Zero out other layers' inter-layer inhibition to isolate Red layer's sliders cleanly
            for l in &mut doc.layers {
                if let LayerKind::Chromogenic(ref mut ch) = l.kind {
                    ch.v_dir_enabled = false;
                    ch.inhibition_self = 0.0;
                    ch.inhibition_adjacent = 0.0;
                    ch.inhibition_cross = 0.0;
                    ch.output_softness = 0.05;
                }
            }
            // Layer 2 is Red Chromogenic
            if let LayerKind::Chromogenic(ref mut red) = doc.layers[2].kind {
                red.v_dir_enabled = false;
                red.inhibition_tolerance = tol;
                red.inhibition_adjacent = adj;
                red.inhibition_cross = cross;
            }
            let out = engine.render_frame(&img, &doc, true).expect("render inhib");
            let hdr = out.hdr_linear_rec2020.unwrap();
            let p = hdr[16 * 32 + 16];
            [p[0], p[1], p[2]]
        };

        // Compare zero strength / low tolerance threshold vs strong adjacent/cross suppression
        let base = run_red_inhib(0.65, 0.0, 0.0);
        let with_adj = run_red_inhib(0.65, 1.0, 0.0);
        let with_cross = run_red_inhib(0.65, 0.0, 1.0);
        let with_subtle_thresh = run_red_inhib(0.10, 1.0, 0.0); // High threshold tau = 0.905 -> does not fire at moderate Red

        let purity = |c: [f32; 3]| c[0] / (c[0] + c[1] + c[2]).max(1e-6);
        assert!(
            (purity(with_subtle_thresh) - purity(base)).abs() < 1e-4,
            "low inhibition tolerance should not fire on moderate intensity: base={:?}, tol=0.10 -> {:?}",
            base,
            with_subtle_thresh
        );
        assert!(
            purity(with_adj) > purity(base) + 0.08 && with_adj[1] < base[1] * 0.65,
            "threshold DIR adjacent inhibition failed to purify Red strongly: base={:?} ({:.3}), adj={:?} ({:.3})",
            base,
            purity(base),
            with_adj,
            purity(with_adj)
        );
        assert!(
            purity(with_cross) > purity(base) + 0.05 && with_cross[2] < base[2] * 0.65,
            "threshold DIR cross inhibition failed to purify Red strongly: base={:?} ({:.3}), cross={:?} ({:.3})",
            base,
            purity(base),
            with_cross,
            purity(with_cross)
        );
    }

    /// Issue #9: Filter with reflection = 1.0 must block 100% of light from reaching lower layers,
    /// while bouncing light back up into upper layers.
    #[test]
    fn issue9_reflection_one_blocks_all_downward_leakage() {
        let engine = test_engine();
        let img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.25, 0.25, 0.25]; 16 * 16],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // Case A: [Filter (refl=1.0), Chromo Bottom] -> bottom MUST receive strictly 0.0!
        let mut doc_blocked = EditDocument::default();
        doc_blocked.layers = vec![
            LayerItem {
                id: "mirror".into(),
                name: "Mirror".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 0.0,
                    scattering_threshold: 0.0,
                    reflection: 1.0,
                }),
            },
            LayerItem {
                id: "bottom".into(),
                name: "Bottom".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Chromogenic(ChromogenicLayer::default()),
            },
        ];
        let out_blocked = engine.render_frame(&img, &doc_blocked, true).expect("render mirror block");
        let hdr_blocked = out_blocked.hdr_linear_rec2020.unwrap();
        let leaked = hdr_blocked[0][0].max(hdr_blocked[0][1]).max(hdr_blocked[0][2]);
        assert!(
            leaked < 1e-6,
            "reflection=1.0 leaked light into layer below! leaked={leaked}"
        );

        // Case B: [Chromo Top (abs=0.5), Filter (refl=1.0 vs 0.0)] -> refl=1.0 boosts Top absorption
        let make_top_doc = |refl: f32| {
            let mut d = EditDocument::default();
            d.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            d.layers = vec![
                LayerItem {
                    id: "top".into(),
                    name: "Top".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        absorption: 0.5,
                        ..ChromogenicLayer::default()
                    }),
                },
                LayerItem {
                    id: "mirror".into(),
                    name: "Mirror".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Filter(FilterLayer {
                        filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                        scattering: 0.0,
                    scattering_threshold: 0.0,
                        reflection: refl,
                    }),
                },
            ];
            d
        };
        let out_no_refl = engine.render_frame(&img, &make_top_doc(0.0), false).unwrap();
        let out_full_refl = engine.render_frame(&img, &make_top_doc(1.0), false).unwrap();
        let luma_no_refl = out_no_refl.rgba8[0] as f32;
        let luma_full_refl = out_full_refl.rgba8[0] as f32;
        assert!(
            luma_full_refl > luma_no_refl + 10.0,
            "expected reflection=1.0 to bounce light back into upper layer: luma_0={luma_no_refl}, luma_1={luma_full_refl}"
        );
    }

    /// Round-98 Fix1: Scattering preview must never panic across resolution, odd-dimension,
    /// aspect-ratio, SceneAverage metering, and high-zoom ROI transitions.
    #[test]
    fn round98_fix1_scattering_preview_resolutions_and_zoom_no_panic() {
        let engine = test_engine();
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;
        doc.layers.insert(
            0,
            LayerItem {
                id: "scatter_fix1".into(),
                name: "Scatter".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 0.55,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
        );

        let make_img = |w: u32, h: u32| -> DecodedImage {
            let mut pixels = vec![[0.05_f32, 0.06, 0.07]; (w as usize) * (h as usize)];
            let cx = w / 2;
            let cy = h / 2;
            for y in cy.saturating_sub(4)..(cy + 4).min(h) {
                for x in cx.saturating_sub(4)..(cx + 4).min(w) {
                    pixels[(y * w + x) as usize] = [1.8, 1.5, 1.2];
                }
            }
            DecodedImage {
                width: w,
                height: h,
                linear_rec2020: pixels,
                is_raw: false,
                camera_make: None,
                camera_model: None,
                distortion: None,
                detected_color_space: None,
            }
        };

        // Transition across small metering -> larger even -> odd dims -> wide aspect -> tall aspect
        let cases = [
            (128_u32, 96_u32, 9801_u64),
            (320, 214, 9802),
            (321, 213, 9803),
            (481, 143, 9804),
            (143, 481, 9805),
        ];
        for (w, h, id) in cases {
            let img = make_img(w, h);
            let gain = compute_input_meter_gain(&img, &doc);
            let avg_gain = engine
                .compute_scene_average_gain(&img, id, &doc, gain)
                .expect("scene average gain with scattering");
            assert!(avg_gain.is_finite() && avg_gain > 0.0);
            let out = engine
                .render_preview_cached(&img, id, &doc, Some(gain), None, None, None)
                .expect("cached preview with scattering");
            assert_eq!(out.rgba8.len(), (out.width as usize) * (out.height as usize) * 4);
            assert!(out.rgba8.iter().any(|&b| b > 10));
        }

        // High-zoom ROI transition on top of the same warmed PreviewWorkspaceCache
        let base = make_img(320, 214);
        let full = make_img(640, 428);
        let gain = compute_input_meter_gain(&base, &doc);
        let roi_out = engine
            .render_viewport_roi(
                &base,
                9806,
                Some(&full),
                &doc,
                &ViewportRoiSpec {
                    roi_left: 0.25,
                    roi_top: 0.25,
                    roi_w: 0.5,
                    roi_h: 0.5,
                    viewport_short_px: 1000,
                    is_zoomed: true,
                    quality_level: 2,
                    max_work_px: 3_600_000,
                },
                gain,
                None,
            )
            .expect("zoomed ROI preview with scattering");
        assert_eq!(
            roi_out.rgba8.len(),
            (roi_out.width as usize) * (roi_out.height as usize) * 4
        );
        assert!(roi_out.rgba8.iter().any(|&b| b > 10));
    }


    /// Round-98 Fix2: Gradual zoom-out from 16x -> 1x with scattering=1.0, SceneAverage,
    /// and interleaved bypass_imaging must never fault, must reuse pooled buffers without
    /// per-step reallocation thrashing, and must preserve high-zoom ROI detail.
    #[test]
    fn round98_fix2_scatter_gradual_zoom_out_16x_to_1x_stability() {
        let engine = SpectralGpuEngine::new().expect("fresh GPU engine");
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;
        doc.layers.insert(
            0,
            LayerItem {
                id: "scatter_fix2".into(),
                name: "ScatterMax".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 1.0,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
        );

        let make_pattern = |w: u32, h: u32| -> DecodedImage {
            let mut pixels = vec![[0.06_f32, 0.07, 0.08]; (w as usize) * (h as usize)];
            for y in 0..h {
                for x in 0..w {
                    // High-frequency checkerboard + bright central specular peak
                    let checker = if ((x / 8) + (y / 8)) % 2 == 0 { 0.22 } else { 0.05 };
                    let dx = (x as f32) - (w as f32) * 0.5;
                    let dy = (y as f32) - (h as f32) * 0.5;
                    let r2 = dx * dx + dy * dy;
                    let boost = if r2 < 36.0 { 2.4 } else { 0.0 };
                    pixels[(y * w + x) as usize] = [
                        checker + boost,
                        checker * 0.95 + boost * 0.9,
                        checker * 0.9 + boost * 0.8,
                    ];
                }
            }
            DecodedImage {
                width: w,
                height: h,
                linear_rec2020: pixels,
                is_raw: false,
                camera_make: None,
                camera_model: None,
                distortion: None,
                detected_color_space: None,
            }
        };

        let base = make_pattern(384, 256);
        let full = make_pattern(1200, 800);
        let in_gain = compute_input_meter_gain(&base, &doc);
        let avg_gain = engine
            .compute_scene_average_gain(&base, 9820, &doc, in_gain)
            .expect("scene average gain");
        assert!(avg_gain.is_finite() && avg_gain > 0.0);

        // Simulate 14 gradual pinch-out steps from 16x -> 1.0x with interleaved bypass renders
        let scales: [f32; 14] = [
            16.0, 13.5, 11.0, 9.0, 7.5, 6.0, 4.8, 3.8, 3.0, 2.4, 1.9, 1.5, 1.2, 1.0,
        ];
        for (step, &scale) in scales.iter().enumerate() {
            let zoomed = scale > 1.05;
            let roi_w = if zoomed { (1.0 / scale).clamp(0.05, 0.97) } else { 1.0 };
            let roi_h = if zoomed { (1.0 / scale).clamp(0.05, 0.97) } else { 1.0 };
            let roi_l = (0.5 - roi_w * 0.5).clamp(0.0, 1.0 - roi_w);
            let roi_t = (0.5 - roi_h * 0.5).clamp(0.0, 1.0 - roi_h);
            let spec = ViewportRoiSpec {
                roi_left: roi_l,
                roi_top: roi_t,
                roi_w,
                roi_h,
                viewport_short_px: if zoomed { 1080 } else { 680 },
                is_zoomed: zoomed,
                quality_level: 1,
                max_work_px: 520_000,
            };
            let out = engine
                .render_viewport_roi(&base, 9820, Some(&full), &doc, &spec, in_gain, Some(avg_gain))
                .unwrap_or_else(|e| panic!("graded zoom-out step {step} ({scale}x) failed: {e}"));
            assert_eq!(out.rgba8.len(), (out.width as usize) * (out.height as usize) * 4);
            assert!(out.rgba8.iter().any(|&b| b > 20), "blank output at step {step}");

            let bypass_out = engine
                .render_bypass_viewport_roi(&base, 9820, Some(&full), &doc, &spec, in_gain, Some(avg_gain))
                .unwrap_or_else(|e| panic!("bypass zoom-out step {step} ({scale}x) failed: {e}"));
            assert_eq!(
                bypass_out.rgba8.len(),
                (bypass_out.width as usize) * (bypass_out.height as usize) * 4
            );
            assert!(!engine.is_faulted(), "GPU faulted at zoom-out step {step}");
        }

        // High-water-mark capacity reuse: 28 alternating graded/bypass renders across 14 zoom levels
        // should only reallocate PreviewWorkspaceCache a small number of times (growing toward cap),
        // never thrashing on every zoom step or graded/bypass switch.
        let reallocs = engine.preview_work_realloc_count();
        assert!(
            reallocs <= 10,
            "expected bounded workspace reallocations during 14-step zoom-out, got {reallocs}"
        );
    }

    /// Round-99: Optical scattering must be strictly scale-invariant across low-res preview,
    /// high-res single-pass export, forced multi-tile export, and zoomed ROI preview (including
    /// off-screen light bleeding via the cached global low-res scatter field).
    #[test]
    fn round99_scattering_scale_invariance_preview_roi_and_tiled_export() {
        let engine = SpectralGpuEngine::new().expect("fresh GPU engine");
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.layers.insert(
            0,
            LayerItem {
                id: "scatter_r99".into(),
                name: "ScatterR99".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 1.0,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
        );

        // Synthetic normalized scene: dark background + bright sun/lamp at (0.38, 0.50)
        // with radius 2.5% of short side so it scales cleanly across all resolutions.
        let make_scene = |w: u32, h: u32| -> DecodedImage {
            let short = (w.min(h) as f32).max(1.0);
            let mut pixels = vec![[0.015_f32, 0.018, 0.022]; (w as usize) * (h as usize)];
            let cx = 0.38 * (w as f32);
            let cy = 0.50 * (h as f32);
            let r_lamp = 0.025 * short;
            for y in 0..h {
                for x in 0..w {
                    let dx = (x as f32 + 0.5) - cx;
                    let dy = (y as f32 + 0.5) - cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist <= r_lamp {
                        pixels[(y * w + x) as usize] = [3.2, 2.8, 2.2];
                    } else if dist <= r_lamp * 1.35 {
                        let t = 1.0 - (dist - r_lamp) / (r_lamp * 0.35);
                        pixels[(y * w + x) as usize] = [
                            0.015 + 3.185 * t,
                            0.018 + 2.782 * t,
                            0.022 + 2.178 * t,
                        ];
                    }
                }
            }
            DecodedImage {
                width: w,
                height: h,
                linear_rec2020: pixels,
                is_raw: false,
                camera_make: None,
                camera_model: None,
                distortion: None,
                detected_color_space: None,
            }
        };

        let sample_rgba = |out: &RenderOutput, u: f32, v: f32| -> [f32; 3] {
            let x = ((u * out.width as f32 - 0.5).clamp(0.0, (out.width - 1) as f32)).round() as usize;
            let y = ((v * out.height as f32 - 0.5).clamp(0.0, (out.height - 1) as f32)).round() as usize;
            let idx = (y * out.width as usize + x) * 4;
            [
                out.rgba8[idx] as f32,
                out.rgba8[idx + 1] as f32,
                out.rgba8[idx + 2] as f32,
            ]
        };

        let low_img = make_scene(480, 320);
        let high_img = make_scene(1440, 960);

        // 1) Low-res full preview (480x320)
        let prev_out = engine
            .render_preview_cached(&low_img, 9901, &doc, Some(1.0), Some(1.0), None, None)
            .expect("low-res scatter preview");

        // 2) High-res single-pass export (1440x960, 3x larger -> crosses dynamic k_base threshold)
        let export_single = engine
            .render_frame(&high_img, &doc, false)
            .expect("high-res single-pass scatter export");

        // 3) High-res forced multi-tile export (tile_size=480, halo=96 -> coarse octaves use global scatter field)
        let export_tiled = engine
            .render_frame_with_threshold(&high_img, &doc, false, 100_000, 480, 96)
            .expect("high-res tiled scatter export");

        // Compare low-res preview vs high-res export across the halo region (grid sampling)
        let mut mae_prev_vs_export = 0.0_f64;
        let mut mae_tiled_vs_single = 0.0_f64;
        let mut samples = 0_usize;
        for gy in 4..28 {
            let v = (gy as f32 + 0.5) / 32.0;
            for gx in 4..44 {
                let u = (gx as f32 + 0.5) / 48.0;
                let p_low = sample_rgba(&prev_out, u, v);
                let p_exp = sample_rgba(&export_single, u, v);
                let p_til = sample_rgba(&export_tiled, u, v);
                for c in 0..3 {
                    mae_prev_vs_export += (p_low[c] - p_exp[c]).abs() as f64;
                    mae_tiled_vs_single += (p_til[c] - p_exp[c]).abs() as f64;
                }
                samples += 3;
            }
        }
        mae_prev_vs_export /= samples as f64;
        mae_tiled_vs_single /= samples as f64;
        assert!(
            mae_prev_vs_export < 5.5,
            "preview (480x320) vs export (1440x960) scatter MAE too high: {mae_prev_vs_export:.2}"
        );
        assert!(
            mae_tiled_vs_single < 4.0,
            "tiled vs single-pass scatter export MAE too high: {mae_tiled_vs_single:.2}"
        );

        // 4) Zoomed 4x ROI positioned immediately to the RIGHT of the bright lamp (u in 0.43..0.68):
        // the lamp at u=0.38 is OUTSIDE the zoomed viewport, so off-screen scatter tail must bleed in!
        let roi_spec = ViewportRoiSpec {
            roi_left: 0.43,
            roi_top: 0.375,
            roi_w: 0.25,
            roi_h: 0.25,
            viewport_short_px: 360,
            is_zoomed: true,
            quality_level: 2,
            max_work_px: 600_000,
        };
        let roi_out = engine
            .render_viewport_roi(&low_img, 9901, Some(&high_img), &doc, &roi_spec, 1.0, Some(1.0))
            .expect("zoomed ROI scatter preview");

        let mut mae_roi_vs_export = 0.0_f64;
        let mut roi_samples = 0_usize;
        for gy in 2..14 {
            let lv = (gy as f32 + 0.5) / 16.0;
            let gv = roi_spec.roi_top + lv * roi_spec.roi_h;
            for gx in 2..14 {
                let lu = (gx as f32 + 0.5) / 16.0;
                let gu = roi_spec.roi_left + lu * roi_spec.roi_w;
                let p_roi = sample_rgba(&roi_out, lu, lv);
                let p_exp = sample_rgba(&export_single, gu, gv);
                for c in 0..3 {
                    mae_roi_vs_export += (p_roi[c] - p_exp[c]).abs() as f64;
                }
                roi_samples += 3;
            }
        }
        mae_roi_vs_export /= roi_samples as f64;
        // Left edge of ROI (near the off-screen lamp) must receive clear bloom > far right edge
        let near_lamp = sample_rgba(&roi_out, 0.08, 0.50)[0];
        let far_edge = sample_rgba(&roi_out, 0.92, 0.50)[0];
        let exp_near = sample_rgba(&export_single, roi_spec.roi_left + 0.08 * roi_spec.roi_w, 0.50)[0];
        let exp_far = sample_rgba(&export_single, roi_spec.roi_left + 0.92 * roi_spec.roi_w, 0.50)[0];
        eprintln!(
            "round99 metrics: mae_prev_vs_export={mae_prev_vs_export:.3}, mae_tiled_vs_single={mae_tiled_vs_single:.3}, mae_roi_vs_export={mae_roi_vs_export:.3}, roi_near={near_lamp:.1} (exp={exp_near:.1}), roi_far={far_edge:.1} (exp={exp_far:.1})"
        );
        assert!(
            near_lamp > far_edge + 6.0 && (near_lamp - exp_near).abs() < 8.0,
            "off-screen lamp scatter failed to match export in zoomed ROI: roi_near={near_lamp:.1} (exp={exp_near:.1}), roi_far={far_edge:.1} (exp={exp_far:.1})"
        );
        assert!(
            mae_roi_vs_export < 6.5,
            "zoomed ROI vs export crop scatter MAE too high: {mae_roi_vs_export:.2}"
        );
    }

    /// Issue #10: Scattering at 1.0 must produce a 5x wider halo smoothly and quickly via pyramid blur.
    #[test]
    fn issue10_scattering_five_x_strength() {
        let engine = test_engine();
        let w = 256_u32;
        let h = 256_u32;
        let mut pixels = vec![[0.01_f32, 0.01, 0.01]; (w * h) as usize];
        // Bright square dot in center (radius 6px)
        for y in 122..134 {
            for x in 122..134 {
                pixels[(y * w + x) as usize] = [2.5, 2.5, 2.5];
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.layers.insert(
            0,
            LayerItem {
                id: "scatter".into(),
                name: "Scatter".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 1.0,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
        );
        let out = engine.render_frame(&img, &doc, false).expect("render 5x scatter");
        save_debug_png_if_requested("03_scattering_5x_dot.png", &out);

        // Heavy-tail optical scattering keeps sharp core + produces long-tail outer halo (at 24px out)
        let center_px = out.rgba8[(128 * w + 128) as usize * 4];
        let bg = out.rgba8[(10 * w + 10) as usize * 4];
        let halo_20px = out.rgba8[(128 * w + 148) as usize * 4];
        assert!(
            center_px > 200 && halo_20px > bg + 12,
            "Moffat optical scatter expected crisp core + long tail: center={center_px}, bg={bg}, halo_20px={halo_20px}"
        );
    }

    /// Issue #11: Positive Highlights compensation recovers (darkens) bright highlights; negative lifts them.
    #[test]
    fn issue11_highlights_direction_reversed() {
        let engine = test_engine();
        let img = DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[0.9, 0.9, 0.9]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc_zero = EditDocument::default();
        doc_zero.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc_zero.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_zero.input.highlights = 0.0;
        let out0 = engine.render_frame(&img, &doc_zero, false).expect("hi 0");

        let mut doc_pos = EditDocument::default();
        doc_pos.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc_pos.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_pos.input.highlights = 1.0;
        let out_pos = engine.render_frame(&img, &doc_pos, false).expect("hi +1");

        let mut doc_neg = EditDocument::default();
        doc_neg.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc_neg.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_neg.input.highlights = -1.0;
        let out_neg = engine.render_frame(&img, &doc_neg, false).expect("hi -1");

        let v0 = out0.rgba8[(16 * 32 + 16) * 4];
        let vp = out_pos.rgba8[(16 * 32 + 16) * 4];
        let vn = out_neg.rgba8[(16 * 32 + 16) * 4];
        // Round 184 (v1.3.4): Brights slider lifts A (1:1) & B (2:1) upward at +1, lowers at -1.
        assert!(
            vp > v0 && vn < v0,
            "brights direction wrong: hi+1={vp}, hi0={v0}, hi-1={vn}"
        );
    }

    /// Issue #3: Crop + Rotation geometry produces exact dimensions & matches between GPU and CPU fallback.
    #[test]
    fn issue3_crop_and_rotation_geometry() {
        let engine = test_engine();
        let w = 160_u32;
        let h = 120_u32;
        let mut pixels = vec![[0.1_f32, 0.1, 0.1]; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                if (x / 16 + y / 16) % 2 == 0 {
                    pixels[(y * w + x) as usize] = [0.45, 0.35, 0.25];
                }
                if (x as i32 - 80).abs() < 4 || (y as i32 - 60).abs() < 4 {
                    pixels[(y * w + x) as usize] = [0.85, 0.15, 0.15];
                }
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.print.crop_left = 0.15;
        doc.print.crop_top = 0.15;
        doc.print.crop_width = 0.70;
        doc.print.crop_height = 0.70;
        doc.print.rotation_deg = 15.0;

        let out = engine.render_frame(&img, &doc, false).expect("render crop+rotate");
        save_debug_png_if_requested("04_crop_rotate_grid.png", &out);
        assert_eq!(out.width, (w as f32 * 0.70).round() as u32);
        assert_eq!(out.height, (h as f32 * 0.70).round() as u32);

        // Issue #1 & #2: Landscape 160x120 turned 90 deg CW -> full portrait 120x160 and full vertical crop allowed
        let mut doc_portrait = EditDocument::default();
        doc_portrait.print.quarter_turns = 1;
        doc_portrait.print.crop_left = 0.05;
        doc_portrait.print.crop_top = 0.05;
        doc_portrait.print.crop_width = 0.50;
        doc_portrait.print.crop_height = 0.90;
        let out_p = engine.render_frame(&img, &doc_portrait, false).expect("render 90-deg portrait crop");
        assert_eq!(out_p.width, (120.0_f32 * 0.50).round() as u32);
        assert_eq!(out_p.height, (160.0_f32 * 0.90).round() as u32);
    }

    /// Renders all RAW files in `PHOTON_TEST_RAW_DIR` with default config (+ optional grading demos)
    /// to verify neutral SOOC look, no yellow/grey cast, and save PNGs when `PHOTON_SAVE_VERIFY_DIR` is set.
    #[test]
    fn optional_raw_dir_default_and_grading_verification() {
        let Some(ref_dir) = std::env::var_os("PHOTON_TEST_RAW_DIR")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
        else {
            return;
        };

        let engine = test_engine();
        let mut arw_files: Vec<_> = std::fs::read_dir(&ref_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("arw") || s.eq_ignore_ascii_case("dng"))
                    .unwrap_or(false)
            })
            .collect();
        arw_files.sort();
        if arw_files.is_empty() {
            return;
        }

        for path in &arw_files {
            let stem = path.file_stem().unwrap().to_string_lossy();
            let img = decode_image_file(path, Some(1000))
                .unwrap_or_else(|e| panic!("failed to decode {}: {e}", path.display()));
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            let out_def = engine.render_frame(&img, &doc, false).expect("render default");
            let out_orig = render_original_preview(&img);

            save_debug_png_if_requested(&format!("ref_{stem}_default.png"), &out_def);
            save_debug_png_if_requested(&format!("ref_{stem}_original.png"), &out_orig);

            let npx = (out_def.width * out_def.height) as f64;
            let (mut sr, mut sg, mut sb) = (0.0_f64, 0.0_f64, 0.0_f64);
            let (mut or, mut og, mut ob) = (0.0_f64, 0.0_f64, 0.0_f64);
            for px in out_def.rgba8.chunks_exact(4) {
                sr += px[0] as f64;
                sg += px[1] as f64;
                sb += px[2] as f64;
            }
            for px in out_orig.rgba8.chunks_exact(4) {
                or += px[0] as f64;
                og += px[1] as f64;
                ob += px[2] as f64;
            }
            let (mr, mg, mb) = (sr / npx, sg / npx, sb / npx);
            let (mor, mog, mob) = (or / npx, og / npx, ob / npx);
            println!(
                "[RAW {stem}] default_mean=({mr:.1}, {mg:.1}, {mb:.1}) | orig_mean=({mor:.1}, {mog:.1}, {mob:.1})"
            );
            // Default look must track original SOOC brightness & color balance closely (no yellow/grey collapse)
            assert!(
                (mr - mor).abs() < 28.0 && (mg - mog).abs() < 28.0 && (mb - mob).abs() < 28.0,
                "RAW {stem} default drifted too far from original! def=({mr:.1},{mg:.1},{mb:.1}) orig=({mor:.1},{mog:.1},{mob:.1})"
            );
        }

        // Creative feature & portrait crop test on the first available RAW file
        if let Some(sample) = arw_files.first() {
            let img = decode_image_file(sample, Some(1000)).unwrap();
            let mut doc_hi = EditDocument::default();
            doc_hi.input.highlights = 0.8;
            doc_hi.input.shadows = 0.4;
            doc_hi.print.distortion_strength = 0.8;
            save_debug_png_if_requested(
                "ref_sample_graded_hi_sh_dist.png",
                &engine.render_frame(&img, &doc_hi, false).unwrap(),
            );

            let mut doc_scat = EditDocument::default();
            doc_scat.layers.insert(
                0,
                LayerItem {
                    id: "sc".into(),
                    name: "Scatter".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Filter(FilterLayer {
                        filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                        scattering: 0.7,
                    scattering_threshold: 0.0,
                        reflection: 0.0,
                    }),
                },
            );
            save_debug_png_if_requested(
                "ref_sample_scatter_07_moffat.png",
                &engine.render_frame(&img, &doc_scat, false).unwrap(),
            );

            let mut doc_wb = EditDocument::default();
            doc_wb.input.temperature = 45.0;
            doc_wb.input.tint = -15.0;
            save_debug_png_if_requested(
                "ref_sample_wb_warm.png",
                &engine.render_frame(&img, &doc_wb, false).unwrap(),
            );

            let mut doc_port = EditDocument::default();
            doc_port.print.quarter_turns = 1;
            doc_port.print.crop_left = 0.05;
            doc_port.print.crop_top = 0.05;
            doc_port.print.crop_width = 0.85;
            doc_port.print.crop_height = 0.90;
            let out_p = engine.render_frame(&img, &doc_port, false).unwrap();
            assert_ne!(out_p.width, out_p.height);
            save_debug_png_if_requested("ref_sample_rotated_crop.png", &out_p);
        }
    }

    #[test]
    fn round3_highlights_shadows_halo_free_on_sharp_edge() {
        let engine = test_engine();
        let w = 256_u32;
        let h = 256_u32;
        let mut pixels = vec![[0.90_f32, 0.90, 0.90]; (w * h) as usize];
        for y in 72..184 {
            for x in 72..184 {
                pixels[(y * w + x) as usize] = [0.03, 0.03, 0.03];
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc_hi = EditDocument::default();
        doc_hi.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc_hi.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_hi.input.highlights = 1.0;
        let out_hi = engine.render_frame(&img, &doc_hi, false).unwrap();

        let mut doc_sh = EditDocument::default();
        doc_sh.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc_sh.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_sh.input.shadows = 1.0;
        let out_sh = engine.render_frame(&img, &doc_sh, false).unwrap();

        let mut doc_both = EditDocument::default();
        doc_both.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc_both.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_both.input.highlights = 0.9;
        doc_both.input.shadows = 0.9;
        let out_both = engine.render_frame(&img, &doc_both, false).unwrap();
        save_debug_png_if_requested("09_sharp_edge_guided_both.png", &out_both);

        let luma_at = |out: &RenderOutput, x: u32, y: u32| -> f32 {
            let p = &out.rgba8[((y * out.width + x) * 4) as usize..];
            0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32
        };

        let mut doc_def = EditDocument::default();
        doc_def.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_def.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        let out_def = engine.render_frame(&img, &doc_def, false).unwrap();

        // Check flat interiors vs immediate outer border pixels (x=66..71, y=128)
        let bg_flat_def = luma_at(&out_def, 12, 12);
        let bg_flat_sh = luma_at(&out_sh, 12, 12);
        let bg_flat_hi = luma_at(&out_hi, 12, 12);
        let dark_flat_def = luma_at(&out_def, 128, 128);
        let dark_flat_sh = luma_at(&out_sh, 128, 128);

        // Round 184 (v1.3.4): Brights=+1 lifts A/B (brightens brights), Darks=+1 lifts D/C (lifts darks), zero halo.
        assert!(bg_flat_hi >= bg_flat_def, "brights=+1 must lift or preserve bright area: {bg_flat_hi} vs {bg_flat_def}");
        assert!(dark_flat_sh > dark_flat_def + 15.0, "darks=+1 must lift dark area: {dark_flat_sh} vs {dark_flat_def}");

        // Zero bright white halo right outside the sharp dark square under highlights=+1 / shadows=+1 / both
        // (baseline DIR edge softening is subtracted so only guided-filter edge halo is checked)
        let bg_flat_def = luma_at(&out_def, 12, 12);
        for dist in 1..=10_u32 {
            let edge_def = luma_at(&out_def, 72 - dist, 128);
            let dir_edge_delta = (edge_def - bg_flat_def).max(0.0);
            let edge_sh = luma_at(&out_sh, 72 - dist, 128);
            let edge_hi = luma_at(&out_hi, 72 - dist, 128);
            let edge_both = luma_at(&out_both, 72 - dist, 128);
            let bg_flat_both = luma_at(&out_both, 12, 12);
            assert!(
                edge_sh <= bg_flat_sh + dir_edge_delta + 3.0,
                "bright halo on shadows=+1 at dist={dist}: edge={edge_sh}, bg={bg_flat_sh}, base_delta={dir_edge_delta}"
            );
            assert!(
                edge_hi <= bg_flat_hi + dir_edge_delta + 3.0,
                "bright halo on highlights=+1 at dist={dist}: edge={edge_hi}, bg={bg_flat_hi}, base_delta={dir_edge_delta}"
            );
            assert!(
                edge_both <= bg_flat_both + dir_edge_delta + 3.0,
                "bright halo on combined hi+sh at dist={dist}: edge={edge_both}, bg={bg_flat_both}, base_delta={dir_edge_delta}"
            );
        }
    }

    #[test]
    fn round3_exposure_plus_minus_8ev() {
        let engine = test_engine();
        let w = 16_u32;
        let h = 16_u32;
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.184_f32, 0.184, 0.184]; (w * h) as usize],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut d_neg = EditDocument::default();
        d_neg.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        d_neg.input.exposure_ev = -8.0;
        let out_neg = engine.render_frame(&img, &d_neg, false).unwrap();

        let mut d_pos = EditDocument::default();
        d_pos.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        d_pos.input.exposure_ev = 8.0;
        let out_pos = engine.render_frame(&img, &d_pos, false).unwrap();

        let lum = |o: &RenderOutput| o.rgba8[0] as u32;
        assert!(lum(&out_neg) < 15, "expected very dark at -8 EV, got {}", lum(&out_neg));
        assert!(lum(&out_pos) > 235, "expected near-white at +8 EV, got {}", lum(&out_pos));
    }

    #[test]
    fn round4_curve_b_visual_color_matches_single_layer_render() {
        use photon_core::schema::Curve1D;
        let engine = test_engine();
        let img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.25_f32, 0.25, 0.25]; 16 * 16],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // Single 692nm red layer MUST output pure Red (NOT magenta!)
        let mut doc_692 = EditDocument::default();
        doc_692.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_692.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;
        doc_692.layers = vec![LayerItem {
            id: "r692".into(),
            name: "Red 692".into(),
            visible: true,
            collapsed: false,
            kind: LayerKind::Chromogenic(ChromogenicLayer {
                sources: vec![WavelengthSource {
                    wavelength_nm: 692.0,
                    tolerance_nm: 90.0,
                    softness: 0.62, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                }],
                stray_light_tolerance: 0.0,
                stray_light_permeability: 1.0,
                absorption: 0.5,
                inhibition_tolerance: 0.0,
                inhibition_self: 0.0,
                v_dir_enabled: false,
                v_dir_strength: 0.12,
                v_dir_tolerance: 0.35,
                inhibition_adjacent: 0.0,
                inhibition_cross: 0.0,
                curve_a: Curve1D::linear_exposure_identity(),
                curve_b: Curve1D::flat_hue_exposure(photon_core::spectral::wavelength_to_hue_norm(692.0)),
                curve_a_enabled: false,
                curve_b_enabled: true,
                curve_b_version: photon_core::schema::CURVE_B_VERSION_ABSOLUTE_HUE,
                output_softness: 0.0,
                gain: 1.0,
                ..ChromogenicLayer::default()
            }),
        }];
        let out_692 = engine.render_frame(&img, &doc_692, false).unwrap();
        let r = out_692.rgba8[0];
        let g = out_692.rgba8[1];
        let b = out_692.rgba8[2];
        assert!(
            r > 200 && g < 56 && b < 42,
            "692nm single layer must be pure red, got RGBA=[{r}, {g}, {b}]"
        );

        // Hue ring preview vs rendered pixel check across Violet/Blue/Cyan/Green/Yellow/Orange/Red/Magenta
        for &h in &[0.0_f32, 0.15, 0.30, 0.45, 0.60, 0.72, 0.82, 0.91] {
            let mut doc_h = doc_692.clone();
            doc_h.print.exposure_ev = -2.5; // Keep saturated Rec.2020 primaries inside linear DRT range without AgX shoulder desaturation
            if let LayerKind::Chromogenic(ref mut ch) = doc_h.layers[0].kind {
                ch.sources[0] = WavelengthSource {
                    wavelength_nm: 536.0,
                    tolerance_nm: 220.0,
                    softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                };
                ch.curve_b = Curve1D::flat_hue_exposure(h);
                ch.curve_b_enabled = true;
            }
            let out_h = engine.render_frame(&img, &doc_h, false).unwrap();
            let px = [
                out_h.rgba8[0] as f32 / 255.0,
                out_h.rgba8[1] as f32 / 255.0,
                out_h.rgba8[2] as f32 / 255.0,
            ];
            let max_px = px[0].max(px[1]).max(px[2]).max(1e-5);
            let px_norm = [px[0] / max_px, px[1] / max_px, px[2] / max_px];
            let expected = photon_core::spectral::hue_norm_to_display_srgb(h);
            let max_diff = (px_norm[0] - expected[0])
                .abs()
                .max((px_norm[1] - expected[1]).abs())
                .max((px_norm[2] - expected[2]).abs());
            assert!(
                max_diff < 0.12,
                "hue {h} visual mismatch: rendered={px_norm:?} vs preview={expected:?} (diff={max_diff})"
            );
        }
    }

    #[test]
    fn round4_presets_preserve_yellow_and_yellow_green_accuracy() {
        let engine = test_engine();
        // True Linear Rec.2020 equivalents for vivid Yellow (sRGB 235,220,30), Yellow-Green (sRGB 145,210,45), MidGrey (128,128,128)
        let cols: [[f32; 3]; 3] = [
            [0.74, 0.67, 0.08],
            [0.391, 0.612, 0.032],
            [0.184, 0.184, 0.184],
        ];
        let mut pixels = Vec::with_capacity(96 * 32);
        for _y in 0..32 {
            for x in 0..96 {
                pixels.push(cols[(x / 32).min(2)]);
            }
        }
        let img = DecodedImage {
            width: 96,
            height: 32,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        let out = engine.render_frame(&img, &doc, false).unwrap();
        let px = |col: usize| -> [u8; 3] {
            let i = (16 * 96 + col * 32 + 16) * 4;
            [out.rgba8[i], out.rgba8[i + 1], out.rgba8[i + 2]]
        };
        let yellow = px(0);
        let yel_green = px(1);
        let grey = px(2);
        assert!(
            yellow[0] > 190 && yellow[1] > 180 && yellow[2] < 85,
            "yellow shifted grey/desaturated: {:?}",
            yellow
        );
        assert!(
            yel_green[0] > 95 && yel_green[1] > 175 && yel_green[2] < yel_green[0],
            "yellow-green collapsed toward pure green: {:?}",
            yel_green
        );
        let spread = grey[0].max(grey[1]).max(grey[2]) - grey[0].min(grey[1]).min(grey[2]);
        assert!(spread <= 8, "midgrey cast: {:?}", grey);
    }

    #[test]
    fn round4_disabled_curves_force_default_behavior() {
        use photon_core::schema::{Curve1D, CurvePoint};
        let engine = test_engine();
        let img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.25_f32, 0.25, 0.25]; 16 * 16],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let doc_default = EditDocument::default();
        let out_def = engine.render_frame(&img, &doc_default, false).unwrap();

        let mut doc_wild = EditDocument::default();
        if let LayerKind::Chromogenic(ref mut ch) = doc_wild.layers[1].kind {
            ch.curve_a = Curve1D {
                points: vec![CurvePoint { x: -6.0, y: 2.0 }, CurvePoint { x: 6.0, y: -3.0 }],
            };
            ch.curve_b = Curve1D::flat_hue_exposure(0.91);
            ch.curve_a_enabled = false;
            ch.curve_b_enabled = false;
        }
        let out_wild = engine.render_frame(&img, &doc_wild, false).unwrap();
        assert_eq!(out_def.rgba8, out_wild.rgba8, "disabled A/B curves must render identically to defaults");
    }

    #[test]
    fn round4_gain_amplifies_inhibition_and_tolerance_strength_split() {
        use photon_core::schema::Curve1D;
        let engine = test_engine();
        // Bright highlight (+3 EV) yellow + blue mixture (lots of yellow light + lots of blue light)
        let img = DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[1.40_f32, 1.40, 1.30]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_two_layer = |abs_val: f32, rel_gain: f32, tol: f32, adj_strength: f32| -> [f32; 3] {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            doc.layers = vec![
                LayerItem {
                    id: "yellow_w".into(),
                    name: "Yellow Releaser".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        sources: vec![WavelengthSource {
                            wavelength_nm: 580.0,
                            tolerance_nm: 90.0,
                            softness: 0.45, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                        }],
                        absorption: abs_val,
                        inhibition_tolerance: tol,
                        inhibition_self: 0.0,
                        v_dir_enabled: false,
                        inhibition_adjacent: adj_strength,
                        inhibition_cross: 0.0,
                        curve_b: Curve1D::flat_hue_exposure(0.60),
                        gain: rel_gain,
                        output_softness: 0.05,
                        ..ChromogenicLayer::default()
                    }),
                },
                LayerItem {
                    id: "blue_recv".into(),
                    name: "Blue Receiver".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        sources: vec![WavelengthSource {
                            wavelength_nm: 442.0,
                            tolerance_nm: 64.0,
                            softness: 0.42, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                        }],
                        absorption: 0.50,
                        inhibition_tolerance: 0.0,
                        inhibition_self: 0.0,
                        inhibition_adjacent: 0.0,
                        inhibition_cross: 0.0,
                        curve_b: Curve1D::flat_hue_exposure(0.15),
                        gain: 1.0,
                        output_softness: 0.02,
                        ..ChromogenicLayer::default()
                    }),
                },
            ];
            let out = engine.render_frame(&img, &doc, true).unwrap();
            let hdr = out.hdr_linear_rec2020.unwrap();
            let p = hdr[16 * 32 + 16];
            [p[0], p[1], p[2]]
        };

        let uninhibited = make_two_layer(0.50, 1.0, 0.55, 0.0);
        let suppressed = make_two_layer(0.50, 1.0, 0.55, 1.0);
        assert!(
            suppressed[2] < uninhibited[2] * 0.20,
            "bright highlight yellow W with adj=1.0 must strongly suppress Blue layer: uninhib={uninhibited:?}, supp={suppressed:?}"
        );

        let low_gain = make_two_layer(0.20, 0.3, 0.55, 1.0);
        let high_gain = make_two_layer(0.20, 2.0, 0.55, 1.0);
        assert!(
            high_gain[2] < low_gain[2] * 0.45,
            "higher layer gain must amplify inhibition capacity on low-absorption releaser: low_gain={low_gain:?}, high_gain={high_gain:?}"
        );
    }

    #[test]
    fn round5_input_average_metering_normalizes_dark_and_bright_scenes() {
        use photon_core::schema::InputMeteringMode;
        let engine = test_engine();
        let w = 128_u32;
        let h = 96_u32;

        // Underexposed (-3 EV) and overexposed (+3 EV) mid-grey scenes
        let dark_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.023_f32, 0.023, 0.023]; (w * h) as usize],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let bright_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[1.472_f32, 1.472, 1.472]; (w * h) as usize],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc_def = EditDocument::default();
        assert_eq!(doc_def.input.auto_exposure_mode, InputMeteringMode::Manual);
        doc_def.input.auto_exposure_mode = InputMeteringMode::SceneAverage;
        doc_def.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        let out_dark = engine.render_frame(&dark_img, &doc_def, false).unwrap();
        let out_bright = engine.render_frame(&bright_img, &doc_def, false).unwrap();

        let center_dark = out_dark.rgba8[((48 * w + 64) * 4) as usize];
        let center_bright = out_bright.rgba8[((48 * w + 64) * 4) as usize];
        assert!(
            (center_dark as i32 - 119).abs() <= 10 && (center_bright as i32 - 119).abs() <= 10,
            "SceneAverage 0EV must normalize both -3EV and +3EV to ~119 midgrey: dark={center_dark}, bright={center_bright}"
        );
        assert!(
            center_dark.abs_diff(center_bright) <= 2,
            "normalized scenes must match closely: dark={center_dark}, bright={center_bright}"
        );

        // Input exposure_ev stacks multiplicatively on top of SceneAverage metering
        let mut doc_boost = doc_def.clone();
        doc_boost.input.exposure_ev = 1.0;
        let out_boost = engine.render_frame(&dark_img, &doc_boost, false).unwrap();
        let center_boost = out_boost.rgba8[((48 * w + 64) * 4) as usize];
        assert!(
            center_boost > center_dark + 25,
            "exposure_ev must stack on top of average metering: dark0={center_dark}, +1EV={center_boost}"
        );

        // Gradient image rendered tiled vs single-pass under SceneAverage must have zero tile seams
        let grad = synthetic_gradient(128, 96);
        let single = engine
            .render_frame_with_threshold(&grad, &doc_def, false, 1_000_000, 512, 32)
            .unwrap();
        let tiled = engine
            .render_frame_with_threshold(&grad, &doc_def, false, 100, 64, 24)
            .unwrap();
        let max_diff = single
            .rgba8
            .iter()
            .zip(tiled.rgba8.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(max_diff <= 2, "SceneAverage tiled seam diff too large: {max_diff}");
    }

    #[test]
    fn round5_stray_light_tolerance_and_permeability_controls_pure_light() {
        use photon_core::schema::{Curve1D, InputMeteringMode};
        use photon_core::spectral::{
            band_visual_visibility, evaluate_sources_response, evaluate_stray_light_weights,
            NUM_BANDS,
        };
        let engine = test_engine();

        // 1. Unit verification: softness ramp splits visible energy cleanly between W and stray weight
        let sources = vec![WavelengthSource {
            wavelength_nm: 620.0,
            tolerance_nm: 90.0,
            softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
        }];
        let resp = evaluate_sources_response(&sources);
        let stray_zero = evaluate_stray_light_weights(&sources, &resp, 0.0);
        assert!(stray_zero.iter().all(|&v| v == 0.0), "tol=0 must yield 0 stray weights");

        let stray_full = evaluate_stray_light_weights(&sources, &resp, 1.0);
        let mut saw_soft_ramp_band = false;
        for b in 0..NUM_BANDS {
            let vis = band_visual_visibility(b);
            assert!(
                (resp[b] * vis + stray_full[b] - vis).abs() < 1e-5,
                "at tol=1, band {b} must split (R+S)*vis == vis: R={}, S={}, vis={}",
                resp[b],
                stray_full[b],
                vis
            );
            if resp[b] > 0.05 && resp[b] < 0.95 {
                saw_soft_ramp_band = true;
                assert!(stray_full[b] > 0.05 && stray_full[b] < 0.95);
            }
        }
        assert!(saw_soft_ramp_band, "expected bands inside softness ramp");

        // 2. Render test: Top Red absorber (570..750nm, absorption=1.0, boxcar softness=0.0) over Bottom Cyan detector.
        // If Top absorbs W normally -> Bottom gets 0 red -> image is RED (B ~ 0).
        // If Top becomes transparent due to stray light -> W reaches Bottom -> Bottom emits CYAN (B > 0.1, R < 0.05)!
        let box_sources = vec![WavelengthSource {
            wavelength_nm: 660.0,
            tolerance_nm: 180.0,
            softness: 0.0, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
        }];
        let make_doc = |stray_tol: f32, stray_perm: f32| {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            doc.layers = vec![
                LayerItem {
                    id: "top_red".into(),
                    name: "Top Pure Red".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        sources: box_sources.clone(),
                        stray_light_tolerance: stray_tol,
                        stray_light_permeability: stray_perm,
                        absorption: 1.0,
                        inhibition_tolerance: 0.0,
                        inhibition_self: 0.0,
                        inhibition_adjacent: 0.0,
                        inhibition_cross: 0.0,
                        curve_b: Curve1D::flat_hue_exposure(0.82), // Emits Red
                        curve_b_enabled: true,
                        output_softness: 0.0,
                        gain: 1.0,
                        ..ChromogenicLayer::default()
                    }),
                },
                LayerItem {
                    id: "bot_detector".into(),
                    name: "Bottom Detector".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Chromogenic(ChromogenicLayer {
                        sources: box_sources.clone(),
                        stray_light_tolerance: 0.0,
                        stray_light_permeability: 1.0,
                        absorption: 1.0,
                        inhibition_tolerance: 0.0,
                        inhibition_self: 0.0,
                        inhibition_adjacent: 0.0,
                        inhibition_cross: 0.0,
                        curve_b: Curve1D::flat_hue_exposure(0.30), // Emits Cyan (strong B & high Y)
                        curve_b_enabled: true,
                        output_softness: 0.0,
                        gain: 1.0,
                        ..ChromogenicLayer::default()
                    }),
                },
            ];
            doc
        };

        let pure_red_img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.50_f32, 0.0, 0.0]; 16 * 16],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let white_img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.50_f32, 0.50, 0.50]; 16 * 16],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let sample_hdr = |img: &DecodedImage, tol: f32, perm: f32| -> [f32; 3] {
            let doc = make_doc(tol, perm);
            let out = engine.render_frame(img, &doc, true).unwrap();
            let hdr = out.hdr_linear_rec2020.unwrap();
            [hdr[0][0], hdr[0][1], hdr[0][2]]
        };

        // tol=0 blocks bottom layer strongly on white light (with sub-band anti-aliased window edge < 2% leak)
        let white_tol0 = sample_hdr(&white_img, 0.0, 1.0);
        assert!(
            white_tol0[0] > 0.1 && white_tol0[2] < 0.03 && white_tol0[0] > white_tol0[2] * 50.0,
            "tol=0 must block bottom: {white_tol0:?}"
        );

        // tol=1, perm=1: pure red still mostly absorbed by top (Red >> Blue)
        let red_tol1 = sample_hdr(&pure_red_img, 1.0, 1.0);
        assert!(
            red_tol1[0] > red_tol1[2] * 3.0 && red_tol1[0] > 0.1,
            "pure red should be absorbed strongly even at tol=1: {red_tol1:?}"
        );

        // tol=1, perm=1 on white light (E_stray > E_W): top becomes transparent -> W hits bottom -> Cyan emitted (B >> R)!
        let white_tol1_perm1 = sample_hdr(&white_img, 1.0, 1.0);
        assert!(
            white_tol1_perm1[2] > 0.1 && white_tol1_perm1[0] < white_tol1_perm1[2] * 0.06,
            "white light at tol=1, perm=1 must bypass top layer completely: {white_tol1_perm1:?}"
        );

        // tol=1, perm=0.5: partial bypass (both Red from top and Cyan from bottom emitted)
        let white_tol1_partial = sample_hdr(&white_img, 1.0, 0.5);
        assert!(
            white_tol1_partial[0] > 0.01 && white_tol1_partial[2] > 0.01,
            "partial permeability=0.5 must split absorption & bypass: {white_tol1_partial:?}"
        );
    }

    #[test]
    fn round6_inhibition_never_brightens_even_with_stray_light() {
        use photon_core::schema::{AutoExposureMode, InputMeteringMode};
        let engine = test_engine();
        let make_doc = |inh_strength: f32| {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
            for layer in &mut doc.layers {
                if let LayerKind::Chromogenic(ref mut ch) = layer.kind {
                    ch.stray_light_tolerance = 0.25;
                    ch.stray_light_permeability = 1.0;
                    ch.inhibition_tolerance = 0.70;
                    ch.inhibition_self = 0.0;
                    ch.v_dir_enabled = false;
                    ch.inhibition_adjacent = inh_strength;
                    ch.inhibition_cross = inh_strength;
                }
            }
            doc
        };

        let mut pixels = Vec::with_capacity(32 * 16);
        for _y in 0..16 {
            for x in 0..32 {
                if x < 16 {
                    pixels.push([0.85_f32, 0.72, 0.05]); // Yellow
                } else {
                    pixels.push([0.65_f32, 0.65, 0.65]); // White
                }
            }
        }
        let img = DecodedImage {
            width: 32,
            height: 16,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let out_zero = engine.render_frame(&img, &make_doc(0.0), true).unwrap();
        let out_high = engine.render_frame(&img, &make_doc(0.85), true).unwrap();
        let hdr_zero = out_zero.hdr_linear_rec2020.unwrap();
        let hdr_high = out_high.hdr_linear_rec2020.unwrap();
        let luma = |p: [f32; 4]| 0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2];

        let mut max_drop = 0.0_f32;
        for (idx, (&pz, &ph)) in hdr_zero.iter().zip(hdr_high.iter()).enumerate() {
            let yz = luma(pz);
            let yh = luma(ph);
            assert!(
                yh <= yz + 1e-4,
                "DIR inhibition + stray light brightened pixel {idx}: yz={yz}, yh={yh}"
            );
            max_drop = max_drop.max(yz - yh);
        }
        assert!(
            max_drop > 0.02,
            "expected noticeable DIR suppression without brightening, max_drop={max_drop}"
        );
    }

    #[test]
    fn round6_stray_light_smooth_on_noisy_yellow_and_no_global_jump() {
        use photon_core::schema::{AutoExposureMode, Curve1D, CurvePoint, InputMeteringMode};
        let engine = test_engine();
        let w = 48_u32;
        let h = 16_u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        // Columns 0..16: noisy bright yellow bottle (RAW chroma/shot noise)
        // Columns 16..32: pure blue/cyan patch unaffected by 575nm Layer 5 (tests global auto_gain stability!)
        // Columns 32..48: dark noisy shadow (0.015, 0.012, 0.014)
        for y in 0..h {
            for x in 0..w {
                let hash = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263))
                    .wrapping_mul(1274126177)
                    >> 16)
                    & 0xFF;
                let noise = (hash as f32 / 255.0 - 0.5) * 0.16;
                let col = if x < 16 {
                    [
                        (0.85 * (1.0 + noise)).max(0.01),
                        (0.72 * (1.0 - noise * 0.8)).max(0.01),
                        (0.04 + noise.abs() * 0.04).max(0.0),
                    ]
                } else if x < 32 {
                    [0.05, 0.18, 0.65]
                } else {
                    [
                        (0.015 * (1.0 + noise * 2.0)).max(0.001),
                        (0.012 * (1.0 - noise * 2.0)).max(0.001),
                        (0.014 * (1.0 + noise * 1.5)).max(0.001),
                    ]
                };
                pixels.push(col);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_doc = |stray_tol: f32| {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
            doc.layers.push(LayerItem {
                id: "layer_5".into(),
                name: "Yellow Special".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Chromogenic(ChromogenicLayer {
                    sources: vec![WavelengthSource {
                        wavelength_nm: 575.0,
                        tolerance_nm: 72.0,
                        softness: 0.42, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                    }],
                    stray_light_tolerance: stray_tol,
                    stray_light_permeability: 1.0,
                    absorption: 0.45,
                    inhibition_tolerance: 0.35,
                    inhibition_self: 0.0,
                    inhibition_adjacent: 0.12,
                    inhibition_cross: 0.12,
                    curve_a: Curve1D {
                        points: vec![
                            CurvePoint { x: -6.0, y: -6.0 },
                            CurvePoint { x: -1.2, y: -5.5 },
                            CurvePoint { x: -0.2, y: 4.8 },
                            CurvePoint { x: 6.0, y: 5.8 },
                        ],
                    },
                    curve_a_enabled: true,
                    ..ChromogenicLayer::default()
                }),
            });
            doc
        };

        let luma = |p: [f32; 4]| 0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2];
        let mut blue_lumas = Vec::new();
        for tol in [0.0_f32, 0.15, 0.38, 0.70, 1.0] {
            let doc = make_doc(tol);
            let out = engine.render_frame(&img, &doc, true).unwrap();
            let hdr = out.hdr_linear_rec2020.unwrap();

            // Interior statistics per region (avoiding 1px border between regions)
            let mut yellow_vals = Vec::new();
            let mut blue_vals = Vec::new();
            let mut dark_vals = Vec::new();
            for y in 2..(h - 2) {
                for x in 2..14 {
                    yellow_vals.push(luma(hdr[(y * w + x) as usize]));
                }
                for x in 18..30 {
                    blue_vals.push(luma(hdr[(y * w + x) as usize]));
                }
                for x in 34..46 {
                    dark_vals.push(luma(hdr[(y * w + x) as usize]));
                }
            }
            let blue_mean = blue_vals.iter().sum::<f32>() / blue_vals.len() as f32;
            blue_lumas.push(blue_mean);

            let yel_mean = yellow_vals.iter().sum::<f32>() / yellow_vals.len() as f32;
            let yel_var = yellow_vals
                .iter()
                .map(|&v| (v - yel_mean) * (v - yel_mean))
                .sum::<f32>()
                / yellow_vals.len() as f32;
            let yel_cv = yel_var.sqrt() / yel_mean.max(1e-4);
            assert!(
                yel_cv < 0.14,
                "noisy yellow region broke into high-variance speckles at tol={tol}: mean={yel_mean}, cv={yel_cv}"
            );

            let dark_max = dark_vals.iter().copied().fold(0.0_f32, f32::max);
            assert!(
                dark_max < 0.35,
                "dark noisy pixels exploded into bright speckles at tol={tol}: dark_max={dark_max}"
            );
        }

        let min_blue = blue_lumas.iter().copied().fold(f32::MAX, f32::min);
        let max_blue = blue_lumas.iter().copied().fold(0.0_f32, f32::max);
        let blue_rel_jump = (max_blue - min_blue) / min_blue.max(1e-5);
        assert!(
            blue_rel_jump < 0.05,
            "unaffected blue region suffered global brightness jump while dragging stray tolerance: {blue_lumas:?}"
        );
    }

    #[test]
    fn round6_full_spectrum_coverage_preserves_cyan_and_yellow() {
        use photon_core::schema::default_neutral_layers;
        use photon_core::spectral::{band_wavelength, evaluate_sources_response, tukey_window};

        let layers = default_neutral_layers();
        let all_sources: Vec<WavelengthSource> = layers
            .iter()
            .filter_map(|l| match &l.kind {
                LayerKind::Chromogenic(c) => Some(c.sources.clone()),
                LayerKind::Filter(_) => None,
            })
            .flatten()
            .collect();

        // Check combined coverage across visible bands including 488 nm Cyan (previously < 0.02!)
        let resp = evaluate_sources_response(&all_sources);
        for (b, &r) in resp.iter().enumerate() {
            let nm = band_wavelength(b);
            if (405.0..=690.0).contains(&nm) {
                assert!(
                    r >= 0.45,
                    "spectral coverage gap at {nm:.1} nm (band {b}): resp={r:.3}"
                );
            }
        }
        let mut cyan_pass = 1.0_f32;
        for src in &all_sources {
            cyan_pass *= 1.0 - tukey_window(488.0, src.wavelength_nm, src.tolerance_nm, src.softness);
        }
        let cyan_cov = 1.0 - cyan_pass;
        assert!(
            cyan_cov >= 0.72,
            "488 nm cyan coverage too low after full-band calibration: {cyan_cov:.3}"
        );

        // Render check on Cyan, Yellow, Yellow-Green, MidGrey
        let engine = test_engine();
        let cols: [[f32; 3]; 4] = [
            [0.06, 0.50, 0.55],  // Cyan
            [0.74, 0.67, 0.08],  // Yellow
            [0.391, 0.612, 0.032], // Yellow-Green
            [0.184, 0.184, 0.184], // MidGrey
        ];
        let mut pixels = Vec::with_capacity(64 * 16);
        for _y in 0..16 {
            for x in 0..64 {
                pixels.push(cols[(x / 16).min(3)]);
            }
        }
        let img = DecodedImage {
            width: 64,
            height: 16,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        let out = engine.render_frame(&img, &doc, false).unwrap();
        let px = |col: usize| -> [u8; 3] {
            let i = (8 * 64 + col * 16 + 8) * 4;
            [out.rgba8[i], out.rgba8[i + 1], out.rgba8[i + 2]]
        };
        let cyan = px(0);
        let yellow = px(1);
        let yg = px(2);
        let grey = px(3);
        assert!(cyan[1] > 140 && cyan[2] > 140 && cyan[0] < 95, "cyan shifted: {cyan:?}");
        assert!(yellow[0] > 190 && yellow[1] > 180 && yellow[2] < 85, "yellow shifted: {yellow:?}");
        assert!(yg[0] > 95 && yg[1] > 175 && yg[2] < yg[0], "yellow-green shifted: {yg:?}");
        let spread = grey[0].max(grey[1]).max(grey[2]) - grey[0].min(grey[1]).min(grey[2]);
        assert!(spread <= 8, "midgrey cast: {grey:?}");
    }

    #[test]
    fn round6_incident_preview_reflects_upper_layers_and_wb() {
        use photon_core::schema::{Curve1D, CurvePoint, FilterLayer, InputMeteringMode};
        use photon_core::spectral::dominant_wavelength_from_rec2020;

        let engine = test_engine();
        let img = DecodedImage {
            width: 16,
            height: 16,
            linear_rec2020: vec![[0.45_f32, 0.38, 0.35]; 16 * 16], // slightly warm white
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.layers = vec![
            LayerItem {
                id: "top_red_cut".into(),
                name: "Red Cut Filter".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: Curve1D {
                        points: vec![
                            CurvePoint { x: 380.0, y: 0.95 },
                            CurvePoint { x: 560.0, y: 0.95 },
                            CurvePoint { x: 600.0, y: 0.0 },
                            CurvePoint { x: 780.0, y: 0.0 },
                        ],
                    },
                    scattering: 0.0,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
            LayerItem {
                id: "target_layer".into(),
                name: "Target Layer".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Chromogenic(ChromogenicLayer::default()),
            },
        ];

        let (_p0, inc0) = engine.render_incident_before_layer(&img, &doc, 0).unwrap();
        let (_p1, inc1) = engine.render_incident_before_layer(&img, &doc, 1).unwrap();
        let (_p_after_all, _inc_after) = engine
            .render_incident_before_layer(&img, &doc, doc.layers.len())
            .unwrap();
        let nm0 = dominant_wavelength_from_rec2020(inc0.linear_rec2020[8 * 16 + 8]);
        let nm1 = dominant_wavelength_from_rec2020(inc1.linear_rec2020[8 * 16 + 8]);
        assert!(
            nm0 > 570.0,
            "layer 0 should see warm/orange unattenuated light: nm0={nm0}"
        );
        assert!(
            (470.0..=525.0).contains(&nm1),
            "layer 1 after Red-cut filter must receive cyan/green incident light: nm1={nm1}"
        );
    }

    #[test]
    fn round6_smooth_catmull_rom_curve_no_hard_elbow_and_symmetric() {
        use photon_core::curve::{evaluate_curve, ExtrapolationMode};
        use photon_core::schema::{Curve1D, CurvePoint};

        let curve = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.90 },
                CurvePoint { x: -1.0, y: 0.78 },
                CurvePoint { x: -0.5, y: 0.25 },
                CurvePoint { x: 4.0, y: 0.20 },
                CurvePoint { x: 6.0, y: 0.20 },
            ],
        };
        let mode = ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 };
        let eps = 0.02_f32;
        let p2_left = evaluate_curve(&curve, -0.5 - eps, mode);
        let p2_right = evaluate_curve(&curve, -0.5 + eps, mode);
        let slope_at_p2 = (p2_right - p2_left) / (2.0 * eps);
        assert!(
            slope_at_p2.abs() > 0.08,
            "Catmull-Rom tangent at unequal-slope elbow should be smooth, not clamped flat: slope={slope_at_p2}"
        );

        let bump = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.1 },
                CurvePoint { x: -1.5, y: 0.8 },
                CurvePoint { x: 1.5, y: 0.8 },
                CurvePoint { x: 6.0, y: 0.1 },
            ],
        };
        for step in 1..60 {
            let x = step as f32 * 0.1;
            let l = evaluate_curve(&bump, -x, ExtrapolationMode::Tangent);
            let r = evaluate_curve(&bump, x, ExtrapolationMode::Tangent);
            assert!((l - r).abs() < 1e-5, "Catmull-Rom symmetry failed at x={x}: {l} != {r}");
        }
    }

    #[test]
    fn round7_baked_hue_lut_matches_exact_spectral_emission() {
        use photon_core::spectral::{
            bake_layer_hue_rec2020_lut, mul_mat3, sample_visible_hue_spectrum,
            soften_emission_spectrum, spectral_basis, HUE_SPEC_LUT_SIZE, NUM_BANDS, XYZ_TO_REC2020,
        };

        let basis = spectral_basis();
        let sx = 0.95047 / basis.d65_xyz[0];
        let sy = 1.00000 / basis.d65_xyz[1];
        let sz = 1.08883 / basis.d65_xyz[2];

        for softness in [0.0_f32, 0.04, 0.25, 0.65, 1.0] {
            let baked = bake_layer_hue_rec2020_lut(softness);
            for h_idx in [0, 38, 77, 115, 153, 210, 232, HUE_SPEC_LUT_SIZE - 1] {
                let h = h_idx as f32 / (HUE_SPEC_LUT_SIZE - 1) as f32;
                let spec = sample_visible_hue_spectrum(h);
                let soft_spec = soften_emission_spectrum(&spec, softness);
                let mut xyz = [0.0_f32; 3];
                for b in 0..NUM_BANDS {
                    xyz[0] += soft_spec[b] * basis.cie_x[b] * sx;
                    xyz[1] += soft_spec[b] * basis.cie_y[b] * sy;
                    xyz[2] += soft_spec[b] * basis.cie_z[b] * sz;
                }
                let expected = mul_mat3(&XYZ_TO_REC2020, xyz);
                let got = baked[h_idx];
                for c in 0..3 {
                    assert!(
                        (got[c] - expected[c]).abs() < 1e-4,
                        "LUT mismatch softness={softness} h_idx={h_idx} ch={c}: got={} expected={}",
                        got[c],
                        expected[c]
                    );
                }
            }
        }
    }

    #[test]
    fn round7_fast_fused_preview_matches_reference_render() {
        use std::time::Instant;
        use photon_core::decode::decode_image_file;
        use photon_core::schema::{AutoExposureMode, EditDocument};

        let engine = test_engine();
        let w = 96_u32;
        let h = 64_u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                pixels.push([0.04 + 0.55 * fx, 0.05 + 0.45 * fy, 0.06 + 0.35 * (1.0 - fx)]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        for mode in [
            AutoExposureMode::FollowRestore,
            AutoExposureMode::SceneAverage,
        ] {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = mode;
            let ref_out = engine.render_frame_reference(&img, &doc, false).unwrap();
            let fast_out = engine
                .render_preview_cached(&img, 77, &doc, None, None, None, None)
                .unwrap();
            assert_eq!(ref_out.width, fast_out.width);
            assert_eq!(ref_out.height, fast_out.height);
            let mut diff_sum = 0_u64;
            for (a, b) in ref_out.rgba8.iter().zip(fast_out.rgba8.iter()) {
                diff_sum += (*a as i32 - *b as i32).unsigned_abs() as u64;
            }
            let mean_abs_diff = diff_sum as f64 / ref_out.rgba8.len().max(1) as f64;
            assert!(
                mean_abs_diff <= 1.0,
                "Fast preview drifted from reference for {:?}: mean_abs_diff={mean_abs_diff}",
                mode
            );
        }

        if let Some(arw_path) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        {
            let sample = decode_image_file(&arw_path, Some(1280)).unwrap();
            let doc = EditDocument::default();
            let g_in = compute_input_meter_gain(&sample, &doc);
            // Warmup upload frame
            let _ = engine
                .render_preview_cached(&sample, 1001, &doc, Some(g_in), None, None, None)
                .unwrap();
            let t0 = Instant::now();
            let out = engine
                .render_preview_cached(&sample, 1001, &doc, Some(g_in), None, None, None)
                .unwrap();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "[Round7 Benchmark RAW] cached preview ({}x{}) = {:.2} ms",
                out.width, out.height, ms
            );
        }
    }

    #[test]
    fn round7_stray_one_sided_soft_knee_no_discrete_speckles() {
        use photon_core::schema::{
            ChromogenicLayer, Curve1D, CurvePoint, EditDocument, LayerItem, LayerKind,
            WavelengthSource,
        };

        let engine = test_engine();
        let w = 64_u32;
        let h = 64_u32;
        // Left half: warm yellow-orange with fine shot noise (where hard cutoff previously exploded into speckles).
        // Right half: deep neutral/blue shadow with stray non-W tiny noise + pure cyan stray test band.
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let hash = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263)) & 255) as f32
                    / 255.0;
                let noise = (hash - 0.5) * 0.015;
                if x < 32 {
                    pixels.push([(0.42 + noise).max(0.0), (0.34 - noise).max(0.0), 0.01 + hash * 0.004]);
                } else if y < 32 {
                    pixels.push([0.002, 0.002, 0.002 + hash * 0.001]);
                } else {
                    // Strong stray blue/cyan light far from yellow layer W=580nm
                    pixels.push([0.02, 0.12, 0.45]);
                }
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let base_layer = ChromogenicLayer {
            sources: vec![WavelengthSource {
                wavelength_nm: 580.0,
                tolerance_nm: 70.0,
                softness: 0.45, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
            }],
            stray_light_tolerance: 0.35,
            stray_light_permeability: 1.0,
            absorption: 0.65,
            inhibition_self: 0.0,
            inhibition_adjacent: 0.0,
            inhibition_cross: 0.0,
            curve_a_enabled: true,
            curve_a: Curve1D {
                points: vec![
                    CurvePoint { x: -6.0, y: -3.0 },
                    CurvePoint { x: 6.0, y: 4.5 },
                ],
            },
            gain: 1.0,
            ..Default::default()
        };

        let mut doc = EditDocument::default();
        doc.layers = vec![
            LayerItem {
                id: "y".into(),
                name: "Yellow".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Chromogenic(base_layer.clone()),
            },
            LayerItem {
                id: "pass".into(),
                name: "GreenTrap".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Chromogenic(ChromogenicLayer {
                    sources: vec![WavelengthSource {
                        wavelength_nm: 460.0,
                        tolerance_nm: 90.0,
                        softness: 0.4, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                    }],
                    absorption: 0.85,
                    gain: 1.0,
                    ..Default::default()
                }),
            },
        ];

        let out = engine.render_preview_cached(&img, 88, &doc, None, None, None, None).unwrap();
        // Verify smooth left-half yellow-orange patch has zero wild localized bright/dark spikes
        let mut max_step = 0_i32;
        for y in 4..(h - 4) {
            for x in 4..28 {
                let idx0 = ((y * w + x) * 4) as usize;
                let idx1 = ((y * w + x + 1) * 4) as usize;
                let d = (out.rgba8[idx0] as i32 - out.rgba8[idx1] as i32)
                    .abs()
                    .max((out.rgba8[idx0 + 1] as i32 - out.rgba8[idx1 + 1] as i32).abs());
                max_step = max_step.max(d);
            }
        }
        assert!(
            max_step < 24,
            "Stray light should be smooth without discrete speckles on warm noisy patch: max_step={max_step}"
        );

        // Dark noisy quadrant should remain dark without random speckle explosions
        let mut dark_max = 0_u8;
        for y in 4..28 {
            for x in 36..(w - 4) {
                let idx = ((y * w + x) * 4) as usize;
                dark_max = dark_max.max(out.rgba8[idx]).max(out.rgba8[idx + 1]).max(out.rgba8[idx + 2]);
            }
        }
        assert!(
            dark_max < 90,
            "Shadow shot noise must be anchored without bright stray speckles: dark_max={dark_max}"
        );

        // Physical contract check: when tol=1.0, perm=1.0 and E_stray >= E_W on a non-W color, bypass reaches 1.0
        let mut doc_full_stray = doc.clone();
        if let LayerKind::Chromogenic(ref mut l0) = doc_full_stray.layers[0].kind {
            l0.stray_light_tolerance = 1.0;
            l0.stray_light_permeability = 1.0;
        }
        let mut doc_zero_stray = doc_full_stray.clone();
        if let LayerKind::Chromogenic(ref mut l0) = doc_zero_stray.layers[0].kind {
            l0.stray_light_tolerance = 0.0;
        }
        let out_full = engine.render_preview_cached(&img, 89, &doc_full_stray, None, None, None, None).unwrap();
        let out_zero = engine.render_preview_cached(&img, 90, &doc_zero_stray, None, None, None, None).unwrap();
        let px_idx = ((48 * w + 48) * 4) as usize;
        // Bottom-right (pure blue/cyan) has high E_stray relative to E_W(580nm), so full_stray transmits noticeably more blue than zero_stray!
        assert!(
            out_full.rgba8[px_idx + 2] >= out_zero.rgba8[px_idx + 2],
            "Full stray permeability must transmit >= blue light than 0 stray tolerance: full={} vs zero={}",
            out_full.rgba8[px_idx + 2],
            out_zero.rgba8[px_idx + 2]
        );
    }

    #[test]
    fn round7_viewport_roi_matches_full_render_and_preserves_detail() {
        use photon_core::schema::EditDocument;

        let engine = test_engine();
        // Full-res image (320x240) with high-frequency checkerboard detail inside center quadrant
        let fw = 320_u32;
        let fh = 240_u32;
        let mut full_px = Vec::with_capacity((fw * fh) as usize);
        for y in 0..fh {
            for x in 0..fw {
                let fine = if ((x / 2 + y / 2) & 1) == 0 { 0.08 } else { -0.08 };
                let base_r = 0.16 + 0.10 * (x as f32 / fw as f32);
                let base_g = 0.18 + 0.08 * (y as f32 / fh as f32);
                full_px.push([(base_r + fine).max(0.02), (base_g + fine).max(0.02), 0.14]);
            }
        }
        let full_img = DecodedImage {
            width: fw,
            height: fh,
            linear_rec2020: full_px,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        // Properly anti-aliased low-res base preview (80x60) where 2px checkerboard is blurred away
        let bw = 80_u32;
        let bh = 60_u32;
        let mut base_px = vec![[0.0_f32; 3]; (bw * bh) as usize];
        for by in 0..bh {
            for bx in 0..bw {
                let x0 = bx * 4;
                let y0 = by * 4;
                let mut acc = [0.0_f32; 3];
                for dy in 0..4 {
                    for dx in 0..4 {
                        let sx = (x0 + dx).min(fw - 1);
                        let sy = (y0 + dy).min(fh - 1);
                        let p = full_img.linear_rec2020[(sy * fw + sx) as usize];
                        acc[0] += p[0];
                        acc[1] += p[1];
                        acc[2] += p[2];
                    }
                }
                base_px[(by * bw + bx) as usize] = [acc[0] / 16.0, acc[1] / 16.0, acc[2] / 16.0];
            }
        }
        let base_img = DecodedImage {
            width: bw,
            height: bh,
            linear_rec2020: base_px,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.print.quarter_turns = 1;
        let global_in_gain = compute_input_meter_gain(&base_img, &doc);
        let full_out = engine
            .render_preview_cached(&full_img, 201, &doc, Some(global_in_gain), None, None, None)
            .unwrap();

        let roi_spec = ViewportRoiSpec {
            roi_left: 0.25,
            roi_top: 0.25,
            roi_w: 0.5,
            roi_h: 0.5,
            viewport_short_px: 120,
            is_zoomed: true,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let roi_from_full = engine
            .render_viewport_roi(
                &base_img,
                202,
                Some(&full_img),
                &doc,
                &roi_spec,
                global_in_gain,
                None,
            )
            .unwrap();
        let roi_from_base = engine
            .render_viewport_roi(
                &base_img,
                203,
                None,
                &doc,
                &roi_spec,
                global_in_gain,
                None,
            )
            .unwrap();

        // Compare mean RGB of the corresponding region inside `full_out`
        let x0 = (full_out.width as f32 * 0.25).round() as u32;
        let x1 = (full_out.width as f32 * 0.75).round() as u32;
        let y0 = (full_out.height as f32 * 0.25).round() as u32;
        let y1 = (full_out.height as f32 * 0.75).round() as u32;
        let mut full_sum = [0.0_f64; 3];
        let mut full_cnt = 0_u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = ((y * full_out.width + x) * 4) as usize;
                for c in 0..3 {
                    full_sum[c] += full_out.rgba8[p + c] as f64;
                }
                full_cnt += 1;
            }
        }
        let mut roi_sum = [0.0_f64; 3];
        let mut roi_cnt = 0_u64;
        for chunk in roi_from_full.rgba8.chunks_exact(4) {
            for c in 0..3 {
                roi_sum[c] += chunk[c] as f64;
            }
            roi_cnt += 1;
        }
        for c in 0..3 {
            let m_full = full_sum[c] / full_cnt.max(1) as f64;
            let m_roi = roi_sum[c] / roi_cnt.max(1) as f64;
            assert!(
                (m_full - m_roi).abs() < 4.5,
                "ROI mean luminance/color ch={c} diverged: full={m_full:.2} vs roi={m_roi:.2}"
            );
        }

        // Verify ROI rendered from full_img resolves sharper detail than base_img
        let hf_energy = |rgba: &[u8], rw: u32, rh: u32| -> f64 {
            let mut e = 0.0_f64;
            let mut n = 0_u64;
            for y in 2..rh.saturating_sub(2) {
                for x in 2..rw.saturating_sub(2) {
                    let p0 = ((y * rw + x) * 4) as usize;
                    let p1 = ((y * rw + x + 1) * 4) as usize;
                    e += (rgba[p0] as f64 - rgba[p1] as f64).abs();
                    n += 1;
                }
            }
            e / n.max(1) as f64
        };
        let roi_hf = hf_energy(&roi_from_full.rgba8, roi_from_full.width, roi_from_full.height);
        let base_hf = hf_energy(&roi_from_base.rgba8, roi_from_base.width, roi_from_base.height);
        assert!(
            roi_hf > base_hf * 1.5,
            "ROI from full_img should resolve sharper detail than low-res base preview: roi_hf={roi_hf:.2} vs base_hf={base_hf:.2}"
        );
    }

    #[test]
    fn round8_projection_follow_restore_preserves_imaging_energy_changes() {
        use photon_core::schema::{AutoExposureMode, EditDocument, InputMeteringMode, LayerKind};

        let engine = test_engine();
        let w = 24_u32;
        let h = 24_u32;
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.184, 0.184, 0.184]; (w * h) as usize],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mean_luma = |rgba: &[u8]| -> f64 {
            let mut sum = 0.0_f64;
            for px in rgba.chunks_exact(4) {
                sum += 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            }
            sum / (rgba.len() / 4).max(1) as f64
        };

        let mut base_doc = EditDocument::default();
        base_doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        assert_eq!(base_doc.print.auto_exposure_mode, AutoExposureMode::SceneAverage);
        base_doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;

        // Decrease absorption (0.45 -> 0.15) -> less light absorbed/emitted -> FollowRestore darkens!
        let mut attenuated_doc = base_doc.clone();
        for layer in &mut attenuated_doc.layers {
            if let LayerKind::Chromogenic(ch) = &mut layer.kind {
                ch.absorption = 0.15;
            }
        }

        // Increase gain (1.0 -> 2.0) -> stronger emission -> FollowRestore brightens!
        let mut boosted_doc = base_doc.clone();
        for layer in &mut boosted_doc.layers {
            if let LayerKind::Chromogenic(ch) = &mut layer.kind {
                ch.gain = 2.0;
            }
        }

        let base_out = engine.render_frame_reference(&img, &base_doc, false).unwrap();
        let atten_follow = engine.render_frame_reference(&img, &attenuated_doc, false).unwrap();
        let boost_follow = engine.render_frame_reference(&img, &boosted_doc, false).unwrap();

        let mut atten_scene_avg = attenuated_doc.clone();
        atten_scene_avg.print.auto_exposure_mode = AutoExposureMode::SceneAverage;
        let atten_sa = engine.render_frame_reference(&img, &atten_scene_avg, false).unwrap();

        let mut boost_scene_avg = boosted_doc.clone();
        boost_scene_avg.print.auto_exposure_mode = AutoExposureMode::SceneAverage;
        let boost_sa = engine.render_frame_reference(&img, &boost_scene_avg, false).unwrap();

        let luma_base = mean_luma(&base_out.rgba8);
        let luma_follow_atten = mean_luma(&atten_follow.rgba8);
        let luma_follow_boost = mean_luma(&boost_follow.rgba8);
        let luma_sa_atten = mean_luma(&atten_sa.rgba8);
        let luma_sa_boost = mean_luma(&boost_sa.rgba8);

        assert!(
            luma_follow_atten < luma_base - 25.0,
            "FollowRestore should preserve imaging energy attenuation: base={luma_base:.2} follow_atten={luma_follow_atten:.2}"
        );
        assert!(
            luma_follow_boost > luma_base + 25.0,
            "FollowRestore should preserve imaging energy boost: base={luma_base:.2} follow_boost={luma_follow_boost:.2}"
        );
        assert!(
            (luma_sa_atten - luma_sa_boost).abs() < 6.0,
            "SceneAverage cancels uniform attenuation/boost unlike FollowRestore: sa_atten={luma_sa_atten:.2} sa_boost={luma_sa_boost:.2}"
        );

        // Fast preview path must agree with reference render on FollowRestore under attenuation
        let g_in = compute_input_meter_gain(&img, &attenuated_doc);
        let fast_atten = engine
            .render_preview_cached(&img, 888, &attenuated_doc, Some(g_in), None, None, None)
            .unwrap();
        let luma_fast = mean_luma(&fast_atten.rgba8);
        assert!(
            (luma_fast - luma_follow_atten).abs() < 2.5,
            "Fast preview FollowRestore should match reference: ref={luma_follow_atten:.2} fast={luma_fast:.2}"
        );
    }

    #[test]
    fn round8_stray_tolerance_zero_to_0001_is_continuous_no_jump() {
        use photon_core::schema::{EditDocument, InputMeteringMode, LayerKind, WavelengthSource};
        use photon_core::spectral::{evaluate_sources_response, evaluate_stray_light_weights};

        let sources = vec![WavelengthSource {
            wavelength_nm: 580.0,
            tolerance_nm: 90.0,
            softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
        }];
        let resp = evaluate_sources_response(&sources);

        let w0 = evaluate_stray_light_weights(&sources, &resp, 0.0);
        let w001 = evaluate_stray_light_weights(&sources, &resp, 0.001);
        let w01 = evaluate_stray_light_weights(&sources, &resp, 0.01);
        let w05 = evaluate_stray_light_weights(&sources, &resp, 0.05);
        let w25 = evaluate_stray_light_weights(&sources, &resp, 0.25);
        let w1 = evaluate_stray_light_weights(&sources, &resp, 1.0);

        let max_w = |w: &[f32; 32]| w.iter().copied().fold(0.0_f32, f32::max);
        let sum_w = |w: &[f32; 32]| w.iter().copied().sum::<f32>();

        assert_eq!(max_w(&w0), 0.0);
        assert!(
            max_w(&w001) < 0.001,
            "tol=0.001 max stray weight must stay tiny (<0.001), got {}",
            max_w(&w001)
        );
        assert!(
            sum_w(&w0) <= sum_w(&w001)
                && sum_w(&w001) < sum_w(&w01)
                && sum_w(&w01) < sum_w(&w05)
                && sum_w(&w05) < sum_w(&w25)
                && sum_w(&w25) < sum_w(&w1),
            "Stray weight sum must grow monotonically without jumps"
        );

        let engine = test_engine();
        let w = 24_u32;
        let h = 24_u32;
        // Include pure blue/cyan & warm colors to stress distant non-W stray bands
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                if x < w / 2 {
                    pixels.push([0.02, 0.10, 0.55]);
                } else {
                    pixels.push([0.45, 0.38, 0.06]);
                }
            }
            let _ = y;
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_doc = |tol: f32| {
            let mut d = EditDocument::default();
            d.input.auto_exposure_mode = InputMeteringMode::Manual;
            if let Some(layer) = d.layers.first_mut() {
                if let LayerKind::Chromogenic(ch) = &mut layer.kind {
                    ch.sources = sources.clone();
                    ch.stray_light_tolerance = tol;
                    ch.stray_light_permeability = 1.0;
                }
            }
            d
        };

        let doc0 = make_doc(0.0);
        let doc001 = make_doc(0.001);
        let g0 = compute_input_meter_gain(&img, &doc0);
        let out0 = engine
            .render_preview_cached(&img, 901, &doc0, Some(g0), None, None, None)
            .unwrap();
        let out001 = engine
            .render_preview_cached(&img, 901, &doc001, Some(g0), None, None, None)
            .unwrap();

        let max_px_diff = out0
            .rgba8
            .iter()
            .zip(out001.rgba8.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_px_diff <= 1,
            "GPU render must not jump between tol=0.0 and tol=0.001: max_px_diff={max_px_diff}"
        );
    }

    #[test]
    fn round9_preview_quality_tiers_preserve_color_and_speed_up() {
        use photon_core::schema::{EditDocument, InputMeteringMode, LayerItem, LayerKind};

        let engine = test_engine();
        let w = 800_u32;
        let h = 600_u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                pixels.push([0.08 + 0.35 * fx, 0.10 + 0.30 * fy, 0.09 + 0.25 * (1.0 - fx)]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.input.highlights = -0.3;
        doc.input.shadows = 0.25;
        if let Some(LayerKind::Chromogenic(ref mut ch)) = doc.layers.first_mut().map(|l| &mut l.kind)
        {
            ch.stray_light_tolerance = 0.25;
            ch.stray_light_permeability = 0.8;
        }
        doc.layers.push(LayerItem {
            id: "f_q".into(),
            name: "Optical".into(),
            visible: true,
            collapsed: false,
            kind: LayerKind::Filter(photon_core::schema::FilterLayer {
                filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                scattering: 0.65,
                    scattering_threshold: 0.0,
                reflection: 0.35,
            }),
        });

        let g_in = compute_input_meter_gain(&img, &doc);
        let mean_rgb = |rgba: &[u8]| -> [f64; 3] {
            let mut s = [0.0_f64; 3];
            for px in rgba.chunks_exact(4) {
                for c in 0..3 {
                    s[c] += px[c] as f64;
                }
            }
            let n = (rgba.len() / 4).max(1) as f64;
            [s[0] / n, s[1] / n, s[2] / n]
        };

        let mut means = Vec::new();
        for (q_level, max_px, vp_short) in [
            (2_u8, 1_500_000_u32, 600_u32),
            (1_u8, 520_000_u32, 480_u32),
            (0_u8, 260_000_u32, 360_u32),
        ] {
            let spec = ViewportRoiSpec {
                roi_left: 0.0,
                roi_top: 0.0,
                roi_w: 1.0,
                roi_h: 1.0,
                viewport_short_px: vp_short,
                is_zoomed: false,
                quality_level: q_level,
                max_work_px: max_px,
            };
            let out = engine
                .render_viewport_roi(&img, 991, None, &doc, &spec, g_in, None)
                .unwrap();
            assert!(out.width.min(out.height) <= vp_short + 2);
            means.push(mean_rgb(&out.rgba8));
        }

        for c in 0..3 {
            let d1 = (means[1][c] - means[0][c]).abs();
            let d0 = (means[2][c] - means[0][c]).abs();
            assert!(
                d1 < 5.0 && d0 < 7.0,
                "Quality tiers must preserve color balance ch={c}: q2={:?} q1={:?} q0={:?}",
                means[0],
                means[1],
                means[2]
            );
        }
    }

    #[test]
    fn round11_gpu_blue_magenta_red_gradient_band_free_and_standard_presets_render() {
        use photon_core::schema::{Curve1D, CurvePoint, EditDocument, InputMeteringMode, LayerItem, LayerKind};
        use photon_core::spectral::{mul_mat3, SRGB_TO_REC2020};

        let engine = test_engine();
        let w = 256_u32;
        let h = 16_u32;
        let srgb_to_lin = |v: f32| -> f32 {
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let t = x as f32 / (w - 1) as f32;
                let srgb = if t <= 0.5 {
                    [t * 2.0, 0.0, 1.0]
                } else {
                    [1.0, 0.0, 1.0 - (t - 0.5) * 2.0]
                };
                let lin = [srgb_to_lin(srgb[0]), 0.0, srgb_to_lin(srgb[2])];
                pixels.push(mul_mat3(&SRGB_TO_REC2020, lin));
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        // Default flat y=1.0 texture_activation_curve releases zero extra inhibitor.
        let out = engine.render_frame_reference(&img, &doc, true).unwrap();
        let hdr = out.hdr_linear_rec2020.as_ref().expect("hdr rec2020 output");

        let row = (h / 2) as usize;
        for x in 1..(w as usize) {
            let p0 = hdr[row * w as usize + (x - 1)];
            let p1 = hdr[row * w as usize + x];
            for ch in 0..3 {
                let d_lin = (p1[ch] - p0[ch]).abs();
                assert!(
                    d_lin <= 0.025,
                    "HDR Rec.2020 discontinuity at x={x} ch={ch}: {} -> {} (d={d_lin})",
                    p0[ch],
                    p1[ch]
                );
            }
            if x > 40 {
                let i0 = (row * w as usize + (x - 1)) * 4;
                let i1 = (row * w as usize + x) * 4;
                for ch in 0..3 {
                    let diff = (out.rgba8[i1 + ch] as i32 - out.rgba8[i0 + ch] as i32).abs();
                    assert!(
                        diff <= 8,
                        "GPU step discontinuity in purple/magenta gradient at x={x} ch={ch}: {} -> {} (diff={diff})",
                        out.rgba8[i0 + ch],
                        out.rgba8[i1 + ch]
                    );
                }
            }
        }

        // Verify embedded standard.png renders cleanly across Natural / High Contrast / Kodak 400
        let std_candidates = [
            std::path::Path::new("app/assets/reference/standard.png"),
            std::path::Path::new("../app/assets/reference/standard.png"),
            std::path::Path::new("../../app/assets/reference/standard.png"),
        ];
        if let Some(std_path) = std_candidates.into_iter().find(|p| p.exists()) {
            let std_img = photon_core::decode::decode_image_file(std_path, Some(800)).unwrap();
            let mut doc_nat = EditDocument::default();
            for l in &mut doc_nat.layers {
                if let LayerKind::Chromogenic(ch) = &mut l.kind {
                    ch.gain = 1.0;
                }
            }
            let mut doc_hc = doc_nat.clone();
            doc_hc.layers[0] = LayerItem {
                id: "l_b".into(),
                name: "B".into(),
                visible: true,
                collapsed: true,
                kind: LayerKind::Chromogenic({
                    let mut c = match &doc_nat.layers[0].kind {
                        LayerKind::Chromogenic(x) => x.clone(),
                        _ => unreachable!(),
                    };
                    c.absorption = 0.48;
                    c.inhibition_tolerance = 0.35;
                    c.inhibition_self = 0.08;
                    c.inhibition_adjacent = 0.26;
                    c.inhibition_cross = 0.26;
                    c.curve_a_enabled = true;
                    c.curve_a = Curve1D {
                        points: vec![
                            CurvePoint { x: -6.0, y: -6.0 },
                            CurvePoint { x: -2.5, y: -3.10 },
                            CurvePoint { x: 0.0, y: 0.0 },
                            CurvePoint { x: 2.5, y: 3.00 },
                            CurvePoint { x: 6.0, y: 5.85 },
                        ],
                    };
                    c
                }),
            };
            let nat_out = engine.render_frame_reference(&std_img, &doc_nat, false).unwrap();
            let hc_out = engine.render_frame_reference(&std_img, &doc_hc, false).unwrap();
            assert!(!nat_out.rgba8.is_empty() && !hc_out.rgba8.is_empty());
        }
    }

    #[test]
    fn round12_v_dir_gpu_matches_resolved_manual_inhibition() {
        use photon_core::schema::{resolve_chromogenic_inhibitions, Curve1D, InputMeteringMode};
        let engine = test_engine();
        let img = DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[0.65_f32, 0.36, 0.22]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc_vdir = EditDocument::default();
        doc_vdir.input.auto_exposure_mode = InputMeteringMode::Manual;
        if let LayerKind::Chromogenic(ref mut red) = doc_vdir.layers[2].kind {
            red.curve_b_enabled = true;
            red.curve_b = Curve1D::flat_hue_exposure(0.72); // Orange
            red.inhibition_tolerance = 0.45;
            red.v_dir_enabled = true;
            red.v_dir_strength = 0.75;
            red.v_dir_tolerance = 0.35;
        }
        let chromo_refs: Vec<&ChromogenicLayer> = doc_vdir
            .layers
            .iter()
            .filter_map(|l| match &l.kind {
                LayerKind::Chromogenic(ch) => Some(ch),
                _ => None,
            })
            .collect();
        let resolved: Vec<(f32, f32)> = (0..chromo_refs.len())
            .map(|i| resolve_chromogenic_inhibitions(&chromo_refs, i))
            .collect();

        let mut doc_manual = doc_vdir.clone();
        for (idx, layer) in doc_manual.layers.iter_mut().enumerate() {
            if let LayerKind::Chromogenic(ref mut ch) = layer.kind {
                ch.v_dir_enabled = false;
                ch.inhibition_adjacent = resolved[idx].0;
                ch.inhibition_cross = resolved[idx].1;
            }
        }

        let out_vdir = engine.render_frame(&img, &doc_vdir, false).unwrap();
        let out_manual = engine.render_frame(&img, &doc_manual, false).unwrap();
        assert_eq!(out_vdir.rgba8.len(), out_manual.rgba8.len());
        let max_diff = out_vdir
            .rgba8
            .iter()
            .zip(out_manual.rgba8.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "v_dir GPU output diverged from resolved manual inhibition: max_diff={max_diff}"
        );
    }

    #[test]
    fn round13_highlights_shadows_double_strength_monotone() {
        use photon_core::schema::{AutoExposureMode, InputMeteringMode};
        let engine = test_engine();
        let w = 64_u32;
        let h = 16_u32;
        let mut ramp = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let t = (x as f32) / ((w - 1) as f32);
                // Smooth HDR ramp spanning deep shadows (0.005) to bright highlights (1.6)
                let v = 0.005 * (320.0_f32).powf(t);
                ramp.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: ramp,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut base = EditDocument::default();
        base.input.auto_exposure_mode = InputMeteringMode::Manual;
        base.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
        let spec = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: h,
            is_zoomed: false,
            quality_level: 2,
            max_work_px: 1_500_000,
        };

        for (hi, sh) in [(-1.0_f32, 0.0_f32), (1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            let mut d = base.clone();
            d.input.highlights = hi;
            d.input.shadows = sh;
            let out = engine
                .render_bypass_viewport_roi(&img, 1001, Some(&img), &d, &spec, 1.0, None)
                .unwrap();
            let row = (h / 2) as usize * (w as usize) * 4;
            for x in 1..(w as usize) {
                let prev = out.rgba8[row + (x - 1) * 4];
                let curr = out.rgba8[row + x * 4];
                assert!(
                    curr.saturating_add(1) >= prev,
                    "tone reversal at x={x} for (hi={hi}, sh={sh}): prev={prev} curr={curr}"
                );
            }
        }

        let mut d_mid = base.clone();
        d_mid.input.highlights = 0.5;
        let out_mid = engine
            .render_bypass_viewport_roi(&img, 1002, Some(&img), &d_mid, &spec, 1.0, None)
            .unwrap();
        let mut d_full = base.clone();
        d_full.input.highlights = 1.0;
        let out_full = engine
            .render_bypass_viewport_roi(&img, 1003, Some(&img), &d_full, &spec, 1.0, None)
            .unwrap();
        let hi_idx = ((h / 2) as usize * (w as usize) + 52) * 4;
        // Round 184 (v1.3.4): Brights=+1.0 lifts A/B further than +0.5 (monotonic upward).
        assert!(
            out_full.rgba8[hi_idx] > out_mid.rgba8[hi_idx],
            "expected stronger brights lift at +1.0 ({}) than +0.5 ({})",
            out_full.rgba8[hi_idx],
            out_mid.rgba8[hi_idx]
        );
    }

    #[test]
    fn round13_bypass_viewport_roi_skips_imaging_and_keeps_restore_print() {
        use photon_core::schema::{AutoExposureMode, FilterLayer, InputMeteringMode, LayerItem};
        let engine = test_engine();
        let img = DecodedImage {
            width: 32,
            height: 32,
            linear_rec2020: vec![[0.28_f32, 0.22, 0.16]; 32 * 32],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let spec = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: 32,
            is_zoomed: false,
            quality_level: 2,
            max_work_px: 1_500_000,
        };

        let mut doc_a = EditDocument::default();
        doc_a.input.auto_exposure_mode = InputMeteringMode::Manual;
        doc_a.print.auto_exposure_mode = AutoExposureMode::SceneAverage;

        let mut doc_b = doc_a.clone();
        // Energy curve & latitude belong to Imaging and must also be excluded from bypass original preview.
        doc_b.input.luma_curve = photon_core::schema::Curve1D {
            points: vec![
                photon_core::schema::CurvePoint { x: -6.0, y: -4.0 },
                photon_core::schema::CurvePoint { x: 0.0, y: 1.5 },
                photon_core::schema::CurvePoint { x: 6.0, y: 6.0 },
            ],
        };
        doc_b.print.dynamic_range_stops = 26.0;
        if let LayerKind::Chromogenic(ref mut r) = doc_b.layers[2].kind {
            r.gain = 2.6;
        }
        doc_b.layers.insert(
            0,
            LayerItem {
                id: "heavy_tint".into(),
                name: "HeavyTint".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D {
                        points: vec![
                            photon_core::schema::CurvePoint { x: 380.0, y: 0.9 },
                            photon_core::schema::CurvePoint { x: 780.0, y: 0.9 },
                        ],
                    },
                    scattering: 0.4,
                    scattering_threshold: 0.0,
                    reflection: 0.2,
                }),
            },
        );

        let out_a = engine
            .render_bypass_viewport_roi(&img, 2001, Some(&img), &doc_a, &spec, 1.0, None)
            .unwrap();
        let out_b = engine
            .render_bypass_viewport_roi(&img, 2001, Some(&img), &doc_b, &spec, 1.0, None)
            .unwrap();
        assert_eq!(out_a.rgba8, out_b.rgba8);

        let mut doc_graded = doc_a.clone();
        doc_graded.print.exposure_ev = 1.0;
        let out_ev = engine
            .render_bypass_viewport_roi(&img, 2001, Some(&img), &doc_graded, &spec, 1.0, None)
            .unwrap();
        assert_ne!(out_a.rgba8, out_ev.rgba8);
    }

    #[test]
    fn round15_low_res_interactive_preview_matches_full_preview() {
        use photon_core::schema::{FilterLayer, LayerItem};
        let engine = test_engine();
        let w = 1200_u32;
        let h = 800_u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let v = y as f32 / (h - 1) as f32;
            for x in 0..w {
                let u = x as f32 / (w - 1) as f32;
                let spot = if ((x as i32 - 600).pow(2) + (y as i32 - 400).pow(2)) < 90_i32.pow(2) {
                    1.2
                } else {
                    0.0
                };
                pixels.push([0.06 + 0.55 * u + spot, 0.08 + 0.35 * v + spot, 0.05 + 0.45 * (1.0 - u) + spot]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.highlights = 0.65;
        doc.input.shadows = 0.45;
        doc.layers.insert(
            0,
            LayerItem {
                id: "scatter".into(),
                name: "Scatter".into(),
                visible: true,
                collapsed: true,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 0.18,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
        );
        for layer in &mut doc.layers {
            if let LayerKind::Chromogenic(ref mut ch) = layer.kind {
                ch.stray_light_tolerance = 0.45;
                ch.stray_light_permeability = 0.85;
                ch.v_dir_enabled = true;
            }
        }

        let in_gain = compute_input_meter_gain(&img, &doc);
        let spec_full = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: 400,
            is_zoomed: false,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let spec_low = ViewportRoiSpec {
            quality_level: 2,
            max_work_px: 260_000,
            ..spec_full
        };

        let out_full = engine
            .render_viewport_roi(&img, 3001, None, &doc, &spec_full, in_gain, None)
            .unwrap();
        let out_low = engine
            .render_viewport_roi(&img, 3001, None, &doc, &spec_low, in_gain, None)
            .unwrap();
        assert_eq!(out_full.width, out_low.width);
        assert_eq!(out_full.height, out_low.height);

        let n = (out_full.width as usize * out_full.height as usize).max(1) as f64;
        let mut sum_rgb_diff = 0.0_f64;
        let mut sum_luma_a = 0.0_f64;
        let mut sum_luma_b = 0.0_f64;
        for (a, b) in out_full.rgba8.chunks_exact(4).zip(out_low.rgba8.chunks_exact(4)) {
            sum_rgb_diff += ((a[0] as f64 - b[0] as f64).abs()
                + (a[1] as f64 - b[1] as f64).abs()
                + (a[2] as f64 - b[2] as f64).abs())
                / 3.0;
            sum_luma_a += 0.2126 * a[0] as f64 + 0.7152 * a[1] as f64 + 0.0722 * a[2] as f64;
            sum_luma_b += 0.2126 * b[0] as f64 + 0.7152 * b[1] as f64 + 0.0722 * b[2] as f64;
        }
        let mean_rgb_diff = sum_rgb_diff / n;
        let mean_luma_diff = ((sum_luma_a - sum_luma_b) / n).abs();
        assert!(
            mean_rgb_diff < 3.5 && mean_luma_diff < 2.5,
            "low-res vs full preview diverged: mean_rgb_diff={mean_rgb_diff:.2}, mean_luma_diff={mean_luma_diff:.2}"
        );
    }

    #[test]
    fn round17_spectral_lut_smooth_across_yellow_green_srgb_boundary() {
        use photon_core::schema::InputMeteringMode;
        use photon_core::spectral::{mul_mat3, SRGB_TO_REC2020};

        let engine = test_engine();
        let w = 128_u32;
        let h = 16_u32;
        // Sweep yellow-green smoothly across the sRGB gamut boundary (c_srgb.b from +0.06 to -0.06),
        // where the old hybrid blend snapped into narrow Rec.2020 laser spikes and produced speckles.
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let t = x as f32 / (w - 1) as f32;
                let srgb_lin = [0.30, 0.58, 0.06 - 0.12 * t];
                let rec = mul_mat3(&SRGB_TO_REC2020, srgb_lin);
                pixels.push([rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        // Default flat y=1.0 texture_activation_curve releases zero extra inhibitor.
        let out = engine.render_frame(&img, &doc, false).unwrap();
        let row = (h / 2) as usize;
        for x in 1..(w as usize) {
            let i0 = (row * w as usize + (x - 1)) * 4;
            let i1 = (row * w as usize + x) * 4;
            for ch in 0..3 {
                let diff = (out.rgba8[i1 + ch] as i32 - out.rgba8[i0 + ch] as i32).abs();
                assert!(
                    diff <= 6,
                    "Yellow-green sRGB boundary discontinuity at x={x} ch={ch}: {} -> {} (diff={diff})",
                    out.rgba8[i0 + ch],
                    out.rgba8[i1 + ch]
                );
            }
        }
    }

    #[test]
    fn round17_curve_b_output_softness_cache_eviction_no_flicker() {
        use photon_core::schema::{InputMeteringMode, LayerKind};

        let engine = test_engine();
        let w = 32_u32;
        let h = 16_u32;
        // Neutral mid-grey + red + green + blue patches
        let cols = [
            [0.184_f32, 0.184, 0.184],
            [0.50, 0.05, 0.05],
            [0.05, 0.50, 0.05],
            [0.05, 0.05, 0.50],
        ];
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                pixels.push(cols[((x / 8) as usize).min(3)]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        // Sweep layer 2 output_softness across 72 distinct values (> old 32 cap and > new 64 LRU cap),
        // then re-render at softness=0.25 and verify bit-identical output (zero stale/shifted cache binding).
        let mut ref_at_025: Option<Vec<u8>> = None;
        for step in 0..72 {
            let soft = (step as f32) / 71.0;
            if let LayerKind::Chromogenic(ref mut red) = doc.layers[2].kind {
                red.output_softness = soft;
            }
            let _ = engine.render_frame(&img, &doc, false).unwrap();
            if step == 18 {
                if let LayerKind::Chromogenic(ref mut red) = doc.layers[2].kind {
                    red.output_softness = 0.25;
                }
                ref_at_025 = Some(engine.render_frame(&img, &doc, false).unwrap().rgba8);
            }
        }
        if let LayerKind::Chromogenic(ref mut red) = doc.layers[2].kind {
            red.output_softness = 0.25;
        }
        let after_eviction = engine.render_frame(&img, &doc, false).unwrap().rgba8;
        assert_eq!(
            ref_at_025.unwrap(),
            after_eviction,
            "Hue LUT cache eviction caused output_softness flicker/mismatch"
        );
    }

    #[test]
    fn round22_dynamic_range_3_to_32_ev_recovers_extreme_hdr() {
        use photon_core::schema::InputMeteringMode;
        let engine = test_engine();
        let w = 32_u32;
        let h = 8_u32;
        // Two extreme HDR highlight patches: +6 EV (12.0) and +10 EV (192.0)
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let v = if x < 16 { 12.0_f32 } else { 192.0_f32 };
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.print.dynamic_range_stops = 11.0;
        let out11 = engine.render_frame(&img, &doc, false).unwrap();

        doc.print.dynamic_range_stops = 24.0;
        let out24 = engine.render_frame(&img, &doc, false).unwrap();

        doc.print.dynamic_range_stops = 32.0;
        let out32 = engine.render_frame(&img, &doc, false).unwrap();

        let p_lo = |out: &RenderOutput| out.rgba8[(4 * w as usize + 8) * 4];
        let p_hi = |out: &RenderOutput| out.rgba8[(4 * w as usize + 24) * 4];
        // At 11 EV both +6/+10 EV highlights clip near 255; at 24 and 32 EV they are recovered & separated!
        assert!(p_lo(&out32) < p_lo(&out24) && p_lo(&out24) < p_lo(&out11),
            "DR 32 -> 24 -> 11 should monotonically pull down +6EV highlights: {} {} {}",
            p_lo(&out32), p_lo(&out24), p_lo(&out11));
        assert!(p_hi(&out32) > p_lo(&out32) + 2,
            "At 32 EV, +10EV and +6EV highlights must preserve tonal separation: lo={} hi={}",
            p_lo(&out32), p_hi(&out32));
    }

    #[test]
    fn round24_curve_b_circular_hue_wrap_no_rainbow_banding() {
        use photon_core::schema::{Curve1D, CurvePoint, InputMeteringMode};
        let engine = test_engine();
        // Horizontal luminance ramp across mid-grey (-1.5 EV .. +1.5 EV)
        let w = 64u32;
        let h = 4u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let t = x as f32 / (w - 1) as f32;
                let ev = -1.5 + 3.0 * t;
                let v = 0.184 * ev.exp2();
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // Single chromogenic layer whose Curve B wraps smoothly across the red 1.0/0.0 seam
        // from 0.92 (magenta-red) -> 0.00 (pure red) -> 0.08 (red-orange).
        // Without circular unwrapping + GPU shortest-arc LUT mix, pixels near 0 EV would sweep
        // backwards through 0.50 (green/cyan)!
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        let mut ch = ChromogenicLayer::default();
        ch.sources = vec![WavelengthSource {
            wavelength_nm: 580.0,
            tolerance_nm: 400.0,
            softness: 0.0, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
        }];
        ch.absorption = 0.85;
        ch.curve_b_enabled = true;
        ch.curve_b = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.92 },
                CurvePoint { x: -1.0, y: 0.92 },
                CurvePoint { x: -0.25, y: 0.96 },
                CurvePoint { x: 0.25, y: 0.04 },
                CurvePoint { x: 1.0, y: 0.08 },
                CurvePoint { x: 6.0, y: 0.08 },
            ],
        };
        doc.layers = vec![LayerItem {
            id: "wrap_test".to_string(),
            name: "Wrap Test".to_string(),
            visible: true,
            collapsed: true,
            kind: LayerKind::Chromogenic(ch),
        }];

        let out = engine.render_frame(&img, &doc, false).unwrap();
        // Hue 0.92 (magenta) -> 0.00 (violet) -> 0.08 (blue) crosses the 1.0/0.0 seam;
        // every pixel along the ramp must remain in magenta/violet/blue (B dominant, zero green spike).
        for x in 0..w {
            let off = ((2 * w + x) * 4) as usize;
            let r = out.rgba8[off] as i32;
            let g = out.rgba8[off + 1] as i32;
            let b = out.rgba8[off + 2] as i32;
            assert!(
                g <= 30 && b >= g + 20,
                "Rainbow wrap artifact detected at x={}: rgba=({}, {}, {})",
                x, r, g, b
            );
        }
    }

    #[test]
    fn round57_fullscreen_upgrade_uses_full_img_when_unzoomed() {
        let engine = test_engine();
        let make_img = |w: u32, h: u32| DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.2, 0.25, 0.3]; (w * h) as usize],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let base_preview = make_img(768, 512);
        let full_img = make_img(2400, 1600);
        let doc = EditDocument::default();

        // Normal preview: viewport_short_px = 512, max_work_px = 520_000 -> stays at base_preview (768x512)
        let normal_spec = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: 512,
            is_zoomed: false,
            quality_level: 1,
            max_work_px: 520_000,
        };
        let normal_out = engine
            .render_viewport_roi(&base_preview, 57, Some(&full_img), &doc, &normal_spec, 1.0, None)
            .unwrap();
        assert!(normal_out.width <= 768 && normal_out.height <= 512);

        // Unzoomed fullscreen upgrade: viewport_short_px = 1280, max_work_px = 1_500_000 -> upgrades from full_img
        let fs_spec = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: 1280,
            is_zoomed: false,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let fs_out = engine
            .render_viewport_roi(&base_preview, 57, Some(&full_img), &doc, &fs_spec, 1.0, None)
            .unwrap();
        assert!(
            fs_out.width > base_preview.width && fs_out.height > base_preview.height,
            "Fullscreen unzoomed render must upgrade above base_preview (768x512), got {}x{}",
            fs_out.width,
            fs_out.height
        );
    }

    #[test]
    fn eyedropper_incident_viewport_roi_uses_full_res_and_preserves_local_detail() {
        let engine = test_engine();
        let doc = EditDocument::default();

        // Low-res 64x64 uniform grey base preview vs high-res 256x256 full image with red/blue split in ROI
        let base_preview = DecodedImage {
            width: 64,
            height: 64,
            linear_rec2020: vec![[0.2, 0.2, 0.2]; 64 * 64],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut full_px = vec![[0.2, 0.2, 0.2]; 256 * 256];
        for y in 64..128 {
            for x in 64..96 {
                full_px[y * 256 + x] = [0.6, 0.05, 0.05]; // red left half of ROI
            }
            for x in 96..128 {
                full_px[y * 256 + x] = [0.05, 0.05, 0.6]; // blue right half of ROI
            }
        }
        let full_img = DecodedImage {
            width: 256,
            height: 256,
            linear_rec2020: full_px,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let spec = ViewportRoiSpec {
            roi_left: 0.25,
            roi_top: 0.25,
            roi_w: 0.25,
            roi_h: 0.25,
            viewport_short_px: 512,
            is_zoomed: true,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let global_gain = crate::compute_input_meter_gain(&base_preview, &doc);
        let (out, inc, eff_roi) = engine
            .render_incident_before_layer_viewport_roi(
                &base_preview,
                Some(&full_img),
                &doc,
                0,
                &spec,
                global_gain,
            )
            .expect("incident ROI render");

        // Must use full_img (64x64 native ROI pixels), not 16x16 from base_preview
        assert_eq!(out.width, 64);
        assert_eq!(out.height, 64);
        assert_eq!(inc.width, 64);
        assert_eq!(inc.height, 64);
        assert!((eff_roi.0 - 0.25).abs() < 1e-5);
        assert!((eff_roi.2 - 0.25).abs() < 1e-5);

        // Left side of incident ROI should be strongly red; right side strongly blue
        let left_px = inc.linear_rec2020[32 * 64 + 16];
        let right_px = inc.linear_rec2020[32 * 64 + 48];
        assert!(left_px[0] > left_px[2] * 3.0, "left should be red: {:?}", left_px);
        assert!(right_px[2] > right_px[0] * 3.0, "right should be blue: {:?}", right_px);
    }

    #[test]
    fn round85_tiled_gpu_sensor_with_rotation_distortion_and_gain_map_matches_cpu() {
        let engine = test_engine();
        let w = 256_u32;
        let h = 192_u32;
        let mut pixels = vec![[0.0_f32; 3]; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let u = x as f32 / (w - 1) as f32;
                let v = y as f32 / (h - 1) as f32;
                let is_hdr = (64..128).contains(&y) && (96..160).contains(&x);
                pixels[(y * w + x) as usize] = if is_hdr {
                    [3.5, 3.2, 2.8]
                } else {
                    [0.06 + 0.45 * u, 0.08 + 0.35 * v, 0.10 + 0.30 * (1.0 - u)]
                };
            }
        }
        let dist = photon_core::distortion::LensDistortionModel {
            source: "synthetic_test".to_string(),
            center: [0.5, 0.5],
            radial_scale_lut: (0..64)
                .map(|i| {
                    let r = i as f32 / 63.0;
                    1.0 + 0.08 * r * r
                })
                .collect(),
            tangential: [0.0, 0.0],
        };
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: Some(dist),
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.print.quarter_turns = 1; // Portrait 90 deg CW -> 192x256
        doc.print.distortion_strength = 0.85;
        doc.print.output_color_space = photon_core::schema::OutputColorSpace::DisplayP3;

        let emitted = engine.render_emitted_full(&img, &doc).expect("render_emitted_full");

        // GPU tiled sensor + GPU GainMapGrid reduction path
        let gpu_tiled = engine
            .finalize_ideal_sensor_for_export(&img, &doc, &emitted, false, false, true)
            .expect("tiled GPU sensor with GainMapGrid");
        assert_eq!((gpu_tiled.width, gpu_tiled.height), (h, w));
        assert!(gpu_tiled.hdr_linear_rec2020.is_none());
        let gm_gpu = gpu_tiled
            .gain_map_grid
            .as_ref()
            .expect("GPU tiled sensor must return GainMapGrid");
        let (exp_gw, exp_gh) = photon_core::export::compute_gain_map_dims(h, w);
        assert_eq!((gm_gpu.width, gm_gpu.height), (exp_gw, exp_gh));

        // Single-pass HDR reference path (`need_hdr_linear = true, need_gain_map_grid = true`)
        let ref_out = engine
            .finalize_ideal_sensor_for_export(&img, &doc, &emitted, false, true, true)
            .expect("reference HDR + GainMapGrid");
        assert_eq!(gpu_tiled.rgba8.len(), ref_out.rgba8.len());
        let max_rgb_diff = gpu_tiled
            .rgba8
            .iter()
            .zip(ref_out.rgba8.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_rgb_diff <= 3,
            "tiled GPU sensor rgba8 diverged from reference: max_rgb_diff={max_rgb_diff}"
        );

        let gm_ref = ref_out.gain_map_grid.as_ref().expect("ref gain map");
        let max_hdr_peak = gm_gpu.hdr_luma.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            max_hdr_peak > 1.2,
            "expected bright HDR peak in GPU GainMapGrid, got {max_hdr_peak}"
        );
        let mean_hdr_err: f32 = gm_gpu
            .hdr_luma
            .iter()
            .zip(gm_ref.hdr_luma.iter())
            .map(|(a, b)| (a - b).abs())
            .sum::<f32>()
            / gm_gpu.hdr_luma.len().max(1) as f32;
        let mean_sdr_err: f32 = gm_gpu
            .sdr_luma
            .iter()
            .zip(gm_ref.sdr_luma.iter())
            .map(|(a, b)| (a - b).abs())
            .sum::<f32>()
            / gm_gpu.sdr_luma.len().max(1) as f32;
        assert!(
            mean_hdr_err < 0.01 && mean_sdr_err < 0.01,
            "GPU GainMapGrid diverged from reference: mean_hdr_err={mean_hdr_err:.5}, mean_sdr_err={mean_sdr_err:.5}"
        );
    }

    #[test]
    fn round91_fused_fast_path_and_4x_dir_guided_tiled_seam_free() {
        let engine = test_engine();

        // 1. Compare register-fused fast path vs classic multi-pass beam_spec path
        //    (forced by prepending a transparent no-op FilterLayer).
        let w = 128u32;
        let h = 96u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / (w - 1) as f32;
                let fy = y as f32 / (h - 1) as f32;
                pixels.push([
                    0.04 + 1.4 * fx * (1.0 - 0.3 * fy),
                    0.05 + 1.1 * fy,
                    0.04 + 1.3 * (1.0 - fx) * fy + 0.25 * fx,
                ]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc_fast = EditDocument::default();
        doc_fast.input.highlights = -0.35;
        doc_fast.input.shadows = 0.25;
        assert!(
            crate::pipeline::can_use_fused_chromo_absorb(&doc_fast, false),
            "default 3-layer document must hit fused chromogenic fast path"
        );

        let mut doc_ref = doc_fast.clone();
        let mut noop_filter = photon_core::schema::FilterLayer::default();
        noop_filter.reflection = 0.0;
        noop_filter.scattering = 0.0;
        noop_filter.filter_curve = photon_core::schema::Curve1D::flat_zero_wavelength();
        doc_ref.layers.insert(
            0,
            photon_core::schema::LayerItem {
                id: "noop_filter".to_string(),
                name: "NoopFilter".to_string(),
                visible: true,
                collapsed: false,
                kind: photon_core::schema::LayerKind::Filter(noop_filter),
            },
        );
        assert!(
            !crate::pipeline::can_use_fused_chromo_absorb(&doc_ref, false),
            "document with FilterLayer must use multi-pass reference beam_spec path"
        );

        let out_fast = engine.render_frame(&img, &doc_fast, false).expect("fast render");
        let out_ref = engine.render_frame(&img, &doc_ref, false).expect("ref render");

        let mut max_diff = 0i32;
        let mut sq_err = 0.0f64;
        let mut cnt = 0usize;
        for (a, b) in out_fast.rgba8.chunks_exact(4).zip(out_ref.rgba8.chunks_exact(4)) {
            for c in 0..3 {
                let d = (a[c] as i32 - b[c] as i32).abs();
                max_diff = max_diff.max(d);
                sq_err += (d as f64) * (d as f64);
                cnt += 1;
            }
        }
        let rmse = (sq_err / cnt.max(1) as f64).sqrt();
        assert!(
            max_diff <= 2 && rmse < 0.5,
            "fused fast path diverged from multi-pass reference: max_diff={max_diff}, rmse={rmse:.4}"
        );

        // 2. Non-multiple-of-4 dimensions with large short_side triggering both
        //    4x downsampled DIR (inhib_sigma >= 4.0) and 4x Fast Guided Filter (blur_rad >= 8.0):
        //    verify tiled rendering matches single-pass cleanly across tile seams.
        let tw = 1013u32;
        let th = 1009u32;
        let mut t_pixels = Vec::with_capacity((tw * th) as usize);
        for y in 0..th {
            for x in 0..tw {
                let fx = x as f32 / (tw - 1) as f32;
                let fy = y as f32 / (th - 1) as f32;
                let edge = if x > tw / 2 { 0.75 } else { 0.12 };
                t_pixels.push([
                    edge + 0.35 * fx,
                    0.10 + 0.55 * fy,
                    0.08 + 0.40 * (1.0 - fx),
                ]);
            }
        }
        let t_img = DecodedImage {
            width: tw,
            height: th,
            linear_rec2020: t_pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let single = engine
            .render_frame_with_threshold(&t_img, &doc_fast, false, (tw * th) as usize + 1, 512, 48)
            .expect("single pass 1013x1009");
        let tiled = engine
            .render_frame_with_threshold(&t_img, &doc_fast, false, 1, 512, 48)
            .expect("tiled pass 1013x1009");
        let mut seam_max_diff = 0i32;
        for (a, b) in single.rgba8.chunks_exact(4).zip(tiled.rgba8.chunks_exact(4)) {
            for c in 0..3 {
                seam_max_diff = seam_max_diff.max((a[c] as i32 - b[c] as i32).abs());
            }
        }
        assert!(
            seam_max_diff <= 2,
            "4x DIR + 4x Fast Guided Filter tiled seam mismatch on non-4-multiple dims: max_diff={seam_max_diff}"
        );
    }

    #[test]
    fn round93_wide_gamut_lightplate_highlights_smooth_without_cyan_white_cliff() {
        let engine = test_engine();
        let w = 256u32;
        let h = 128u32;
        let mut pixels = vec![[0.184f32, 0.184, 0.184]; (w * h) as usize];
        for y in 0..32u32 {
            let lvl = match y / 8 {
                0 => 1.0,
                1 => 2.0,
                2 => 4.0,
                _ => 8.0,
            };
            for x in 0..w {
                let rg = 0.25 + 0.75 * (x as f32 / (w - 1) as f32);
                pixels[(y * w + x) as usize] = [lvl * rg, lvl, lvl];
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: Some(photon_core::schema::OutputColorSpace::Rec2020),
        };

        // Lightplate configuration combining stray-light purity + inter-layer DIR suppression
        // that naturally emits valid wide-gamut Rec.2020 cool highlights (R_2020 / G_2020 < 0.398).
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.print.dynamic_range_stops = 9.5;
        for layer in &mut doc.layers {
            if let LayerKind::Chromogenic(ref mut ch) = layer.kind {
                ch.stray_light_tolerance = 0.65;
                ch.stray_light_permeability = 0.85;
                ch.inhibition_tolerance = 0.55;
                ch.inhibition_adjacent = 0.45;
                ch.inhibition_cross = 0.45;
            }
        }

        let gpu_out = engine
            .render_frame_with_threshold(&img, &doc, false, (w * h) as usize + 1, 512, 48)
            .expect("gpu single pass render");
        let cpu_tiled_out = engine
            .render_frame_with_threshold(&img, &doc, false, 1, 128, 32)
            .expect("cpu-finalized tiled render");

        for (label, out) in [("gpu", &gpu_out), ("cpu_tiled", &cpu_tiled_out)] {
            for band in [4usize, 12, 20, 28] {
                let mut max_dr = 0i32;
                let mut non_mono = 0usize;
                let mut prev_r = 0i32;
                for x in 0..w as usize {
                    let off = (band * w as usize + x) * 4;
                    let r = out.rgba8[off] as i32;
                    if x > 0 {
                        max_dr = max_dr.max((r - prev_r).abs());
                        if r < prev_r - 1 {
                            non_mono += 1;
                        }
                    }
                    prev_r = r;
                }
                assert!(
                    max_dr <= 4 && non_mono == 0,
                    "{label} band {band} exhibited cyan-to-white cliff or inversion: max_dr={max_dr}, non_mono={non_mono}"
                );
            }
        }

        // Verify GPU and CPU-finalized tiled paths stay bit-consistent across wide-gamut highlights.
        let mut max_gpu_cpu_diff = 0i32;
        for y in 0..32usize {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * 4;
                for c in 0..3 {
                    let d = (gpu_out.rgba8[off + c] as i32 - cpu_tiled_out.rgba8[off + c] as i32).abs();
                    max_gpu_cpu_diff = max_gpu_cpu_diff.max(d);
                }
            }
        }
        assert!(
            max_gpu_cpu_diff <= 2,
            "GPU vs CPU-tiled wide-gamut DRT mismatch: max_diff={max_gpu_cpu_diff}"
        );
    }

    #[test]
    fn round97_softened_stray_tolerance_smooth_gradient_no_blotch_cliffs() {
        use photon_core::schema::{EditDocument, InputMeteringMode, LayerKind, WavelengthSource};

        let engine = test_engine();
        let w = 128_u32;
        let h = 16_u32;
        // Continuous ramp from pure target amber (~580nm) to mixed neutral gray (stray-heavy)
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let t = x as f32 / (w - 1) as f32;
                let r = 0.50;
                let g = 0.42;
                let b = 0.02 + 0.44 * t;
                pixels.push([r, g, b]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        if let Some(layer) = doc.layers.first_mut() {
            if let LayerKind::Chromogenic(ch) = &mut layer.kind {
                ch.sources = vec![WavelengthSource {
                    wavelength_nm: 580.0,
                    tolerance_nm: 75.0,
                    softness: 0.4,
                    tolerance_left_nm: None,
                    tolerance_right_nm: None,
                    sensitivity_curve: None,
                }];
                ch.stray_light_tolerance = 0.45;
                ch.stray_light_permeability = 0.0;
                ch.absorption = 1.6;
            }
        }

        let gain = compute_input_meter_gain(&img, &doc);
        let out = engine
            .render_preview_cached(&img, 997, &doc, Some(gain), None, None, None)
            .expect("render softened stray gradient");
        let mid_y = (h / 2) as usize;
        let mut max_step = 0i32;
        let mut prev_rgb = [0i32; 3];
        for x in 0..w as usize {
            let off = (mid_y * w as usize + x) * 4;
            let cur = [
                out.rgba8[off] as i32,
                out.rgba8[off + 1] as i32,
                out.rgba8[off + 2] as i32,
            ];
            if x > 0 {
                for c in 0..3 {
                    max_step = max_step.max((cur[c] - prev_rgb[c]).abs());
                }
            }
            prev_rgb = cur;
        }
        assert!(
            max_step <= 8,
            "Softened stray-light filter should produce a smooth gradient without sharp blotch cliffs (max_step={max_step})"
        );
    }

    #[test]
    fn round98_gpu_scene_average_single_submit_matches_reference() {
        let engine = test_engine();
        let w = 96u32;
        let h = 64u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let u = x as f32 / (w - 1) as f32;
                let v = y as f32 / (h - 1) as f32;
                pixels.push([0.04 + 0.30 * u, 0.05 + 0.22 * v, 0.06 + 0.18 * (1.0 - u)]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let doc = EditDocument::default();
        assert_eq!(doc.input.auto_exposure_mode, photon_core::schema::InputMeteringMode::Manual);
        assert_eq!(doc.print.auto_exposure_mode, photon_core::schema::AutoExposureMode::SceneAverage);

        let ref_out = engine.render_frame_reference(&img, &doc, false).unwrap();
        let fast_out = engine
            .render_preview_cached(&img, 9801, &doc, None, None, None, None)
            .unwrap();
        assert_eq!(fast_out.rgba8.len(), ref_out.rgba8.len());
        let max_diff = fast_out
            .rgba8
            .iter()
            .zip(ref_out.rgba8.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 2,
            "single-submit GPU SceneAverage preview diverged from reference: max_diff={max_diff}"
        );
    }

    #[test]
    fn round98_high_zoom_roi_zero_resample_preserves_native_sharpness() {
        let engine = test_engine();
        // 512x512 high-contrast 2px checkerboard inside the center ROI
        let w = 512u32;
        let h = 512u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let dark = ((x / 2) + (y / 2)) % 2 == 0;
                let v = if dark { 0.04 } else { 0.45 };
                pixels.push([v, v, v]);
            }
        }
        let full_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let preview_img = DecodedImage {
            width: 128,
            height: 128,
            linear_rec2020: vec![[0.245, 0.245, 0.245]; 128 * 128],
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        // Disable scattering & texture activation so checkerboard contrast is purely optical/sampling
        for l in &mut doc.layers {
            match &mut l.kind {
                LayerKind::Filter(fl) => fl.scattering = 0.0,
                LayerKind::Chromogenic(ch) => ch.texture_activation_enabled = false,
            }
        }

        // 8x zoom centered ROI (64x64 native pixels) with static high-res viewport_short_px=1024
        let spec = ViewportRoiSpec {
            roi_left: 0.4375,
            roi_top: 0.4375,
            roi_w: 0.125,
            roi_h: 0.125,
            viewport_short_px: 1024,
            is_zoomed: true,
            max_work_px: 520_000,
            quality_level: 2,
        };
        let roi_out = engine
            .render_viewport_roi(&preview_img, 9802, Some(&full_img), &doc, &spec, 1.0, None)
            .unwrap();
        let mut min_v = 255u8;
        let mut max_v = 0u8;
        for px in roi_out.rgba8.chunks_exact(4) {
            min_v = min_v.min(px[1]);
            max_v = max_v.max(px[1]);
        }
        assert!(
            max_v.saturating_sub(min_v) >= 95,
            "high-zoom ROI must preserve crisp 2px checkerboard contrast via zero-resample crop: min={min_v}, max={max_v}"
        );
    }

    #[test]
    fn round100_low_exposure_minus8ev_no_shadow_blocking_or_f16_underflow() {
        let engine = test_engine();
        let w = 128u32;
        let h = 32u32;
        let mut pixels = Vec::with_capacity((w * h) as usize);
        // 20-EV horizontal ramp from 1e-4 to 100.0
        for _y in 0..h {
            for x in 0..w {
                let t = x as f32 / (w - 1) as f32;
                let v = 1e-4_f32 * (2.0_f32).powf(t * 20.0);
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.input.exposure_ev = -8.0;
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        // Ensure a FilterLayer is active so the non-fused f16 beam_spec path is exercised
        doc.layers.insert(
            0,
            photon_core::schema::LayerItem {
                id: "r100_filter".into(),
                name: "Filter".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                    scattering: 0.0,
                    scattering_threshold: 0.0,
                    reflection: 0.0,
                }),
            },
        );
        for l in &mut doc.layers {
            if let LayerKind::Chromogenic(ch) = &mut l.kind {
                ch.texture_activation_enabled = false;
            }
        }

        let out = engine
            .render_preview_cached(&img, 10001, &doc, Some(1.0), None, None, None)
            .expect("render at -8 EV should succeed");
        let row = (out.height / 2) as usize;
        let mut non_mono = 0usize;
        let mut prev_luma = -1.0_f32;
        let mut distinct_levels = std::collections::BTreeSet::new();
        for x in 0..(out.width as usize) {
            let idx = (row * (out.width as usize) + x) * 4;
            let r = out.rgba8[idx] as f32;
            let g = out.rgba8[idx + 1] as f32;
            let b = out.rgba8[idx + 2] as f32;
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            if prev_luma >= 0.0 && y + 1.5 < prev_luma {
                non_mono += 1;
            }
            prev_luma = y;
            distinct_levels.insert(y.round() as i32);
        }
        assert_eq!(non_mono, 0, "-8 EV ramp must stay strictly monotonic without shadow cliffs");
        assert!(
            distinct_levels.len() >= 25,
            "-8 EV ramp must preserve smooth tonal gradation without f16 underflow blocking (distinct={})",
            distinct_levels.len()
        );
    }

    #[test]
    fn round100_scattering_relative_threshold_jpg_and_hdr_scale_invariance() {
        let engine = test_engine();
        let build_scene = |w: u32, h: u32, bg: f32, spot: f32, is_raw: bool| -> DecodedImage {
            let mut pixels = Vec::with_capacity((w * h) as usize);
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            let rad = (w.min(h) as f32) * 0.08;
            for y in 0..h {
                for x in 0..w {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    let v = if dx * dx + dy * dy <= rad * rad {
                        spot
                    } else if x < w / 4 {
                        bg * 0.25
                    } else {
                        bg
                    };
                    pixels.push([v, v, v]);
                }
            }
            DecodedImage {
                width: w,
                height: h,
                linear_rec2020: pixels,
                is_raw,
                camera_make: None,
                camera_model: None,
                distortion: None,
                detected_color_space: None,
            }
        };

        let make_doc = |thresh: f32| -> EditDocument {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            doc.layers.insert(
                0,
                photon_core::schema::LayerItem {
                    id: "r100_scat".into(),
                    name: "Scatter".into(),
                    visible: true,
                    collapsed: false,
                    kind: LayerKind::Filter(FilterLayer {
                        filter_curve: photon_core::schema::Curve1D::flat_zero_wavelength(),
                        scattering: 0.75,
                        scattering_threshold: thresh,
                        reflection: 0.0,
                    }),
                },
            );
            for l in &mut doc.layers {
                if let LayerKind::Chromogenic(ch) = &mut l.kind {
                    ch.texture_activation_enabled = false;
                }
            }
            doc
        };

        for (label, is_raw, bg, spot) in [
            ("SDR_JPG", false, 0.08_f32, 0.95_f32),
            ("HDR_RAW", true, 0.08_f32, 32.0_f32),
        ] {
            let full_img = build_scene(512, 512, bg, spot, is_raw);
            let prev_img = build_scene(256, 256, bg, spot, is_raw);

            // 1) High threshold (0.75) vs zero threshold (0.0): must NOT darken far-away dark background
            let out_zero = engine.render_preview_cached(&prev_img, 10002 + is_raw as u64, &make_doc(0.0), Some(1.0), None, None, None).unwrap();
            let out_high = engine.render_preview_cached(&prev_img, 10004 + is_raw as u64, &make_doc(0.75), Some(1.0), None, None, None).unwrap();
            let sample_luma = |buf: &[u8], w: usize, x: usize, y: usize| -> f32 {
                let i = (y * w + x) * 4;
                0.2126 * buf[i] as f32 + 0.7152 * buf[i + 1] as f32 + 0.0722 * buf[i + 2] as f32
            };
            let dark_zero = sample_luma(&out_zero.rgba8, 256, 12, 12);
            let dark_high = sample_luma(&out_high.rgba8, 256, 12, 12);
            assert!(
                dark_high + 2.0 >= dark_zero * 0.92,
                "{label}: thresholded scatter must not darken direct background: zero={dark_zero:.1}, high={dark_high:.1}"
            );

            // 2) Scale invariance at default threshold = 0.50: preview vs zoomed ROI vs full-res render
            let doc_mid = make_doc(0.50);
            let prev_out = engine.render_preview_cached(&prev_img, 10010 + is_raw as u64, &doc_mid, Some(1.0), None, None, None).unwrap();
            let full_out = engine.render_preview_cached(&full_img, 10012 + is_raw as u64, &doc_mid, Some(1.0), None, None, None).unwrap();
            let roi_spec = ViewportRoiSpec {
                roi_left: 0.25,
                roi_top: 0.25,
                roi_w: 0.5,
                roi_h: 0.5,
                viewport_short_px: 256,
                is_zoomed: true,
                max_work_px: 262_144,
                quality_level: 2,
            };
            let roi_out = engine
                .render_viewport_roi(&prev_img, 10010 + is_raw as u64, Some(&full_img), &doc_mid, &roi_spec, 1.0, None)
                .unwrap();

            // Sample halo in the smooth scattering wing (offset 18% of width from center; ROI covers [0.25..0.75] -> 0.86)
            let p_halo = sample_luma(&prev_out.rgba8, prev_out.width as usize, (prev_out.width as f32 * 0.68) as usize, (prev_out.height / 2) as usize);
            let f_halo = sample_luma(&full_out.rgba8, full_out.width as usize, (full_out.width as f32 * 0.68) as usize, (full_out.height / 2) as usize);
            let r_halo = sample_luma(&roi_out.rgba8, roi_out.width as usize, (roi_out.width as f32 * 0.86) as usize, (roi_out.height / 2) as usize);
            assert!(
                (p_halo - f_halo).abs() <= 18.0,
                "{label}: preview vs full export thresholded scatter halo diverged: prev={p_halo:.1}, full={f_halo:.1}"
            );
            assert!(
                (r_halo - f_halo).abs() <= 22.0,
                "{label}: zoomed ROI vs full export thresholded scatter halo diverged: roi={r_halo:.1}, full={f_halo:.1}"
            );
        }
    }

    #[test]
    fn round100_dir_and_scene_average_metering_hdr_robustness() {
        let base_doc = EditDocument::default();
        // 1) Default FilterLayer scattering threshold is 0.50 (soft-kneed highlight gate)
        assert!(
            (FilterLayer::default().scattering_threshold - 0.50).abs() < 1e-6,
            "FilterLayer::default().scattering_threshold must default to 0.50"
        );
        // 2) HDR 20-EV scene DR stats span > 15 EV cleanly
        let hdr_ramp_img = DecodedImage {
            width: 128,
            height: 32,
            linear_rec2020: (0..(128 * 32))
                .map(|i| {
                    let t = (i % 128) as f32 / 127.0;
                    let v = 1e-4_f32 * (2.0_f32).powf(t * 20.0);
                    [v, v, v]
                })
                .collect(),
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let hdr_stats = crate::pipeline::compute_scene_dr_stats(&hdr_ramp_img, &base_doc, 1.0);
        assert!(
            (hdr_stats.log_p995 - hdr_stats.log_p05) > 15.0,
            "20-EV HDR image stats should capture wide EV span: p05={}, p995={}",
            hdr_stats.log_p05,
            hdr_stats.log_p995
        );

        // 3) SceneAverage & input meter robustness against 0.5% Y=1024 sun pixels
        let clean_mid = DecodedImage {
            width: 64,
            height: 64,
            linear_rec2020: vec![[0.18, 0.18, 0.18]; 64 * 64],
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut sun_pixels = vec![[0.18, 0.18, 0.18]; 64 * 64];
        for p in sun_pixels.iter_mut().take(20) {
            *p = [1024.0, 1024.0, 1024.0]; // ~0.49% sun pixels
        }
        let sun_mid = DecodedImage {
            width: 64,
            height: 64,
            linear_rec2020: sun_pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;
        for l in &mut doc.layers {
            if let LayerKind::Chromogenic(ch) = &mut l.kind {
                ch.texture_activation_enabled = false;
            }
        }

        let g_clean = crate::pipeline::compute_input_meter_gain(&clean_mid, &doc);
        let g_sun = crate::pipeline::compute_input_meter_gain(&sun_mid, &doc);
        let ratio = (g_clean / g_sun).max(g_sun / g_clean);
        assert!(
            ratio < 1.35,
            "log-average input meter must resist 0.5% Y=1024 sun pixels: clean={g_clean:.3}, sun={g_sun:.3}"
        );

        let engine = test_engine();
        let out_clean = engine.render_preview_cached(&clean_mid, 10021, &doc, Some(1.0), None, None, None).unwrap();
        let out_sun = engine.render_preview_cached(&sun_mid, 10022, &doc, Some(1.0), None, None, None).unwrap();
        // Sample center mid-grey pixel (away from sun pixels at top-left)
        let ci = ((32 * 64) + 32) * 4;
        let l_clean = out_clean.rgba8[ci + 1] as i32;
        let l_sun = out_sun.rgba8[ci + 1] as i32;
        assert!(
            (l_clean - l_sun).abs() <= 16,
            "GPU SceneAverage log-mean must not crush midtones when 0.5% sun pixels are Y=1024: clean={l_clean}, sun={l_sun}"
        );
    }

    #[test]
    fn round101_ideal_sensor_high_dr_preserves_midtone_contrast_and_blacks() {
        let engine = test_engine();
        let w = 64u32;
        let h = 16u32;
        // Columns: [0..16]=shadow 0.03, [16..32]=mid 0.184, [32..48]=white 1.0, [48..64]=HDR 16.0
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let v = if x < 16 {
                    0.03
                } else if x < 32 {
                    0.184
                } else if x < 48 {
                    1.0
                } else {
                    16.0
                };
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_doc = |dr: f32| -> EditDocument {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            doc.print.dynamic_range_stops = dr;
            for l in &mut doc.layers {
                if let LayerKind::Chromogenic(ch) = &mut l.kind {
                    ch.texture_activation_enabled = false;
                }
            }
            doc
        };

        let out_11 = engine.render_preview_cached(&img, 10101, &make_doc(11.0), Some(1.0), None, None, None).unwrap();
        let out_24 = engine.render_preview_cached(&img, 10102, &make_doc(24.0), Some(1.0), None, None, None).unwrap();
        let sample = |buf: &[u8], x: usize| -> i32 {
            let idx = (8 * (w as usize) + x) * 4;
            buf[idx + 1] as i32
        };
        let sh_11 = sample(&out_11.rgba8, 8);
        let sh_24 = sample(&out_24.rgba8, 8);
        let mid_11 = sample(&out_11.rgba8, 24);
        let mid_24 = sample(&out_24.rgba8, 24);
        let wht_24 = sample(&out_24.rgba8, 40);
        let hdr_24 = sample(&out_24.rgba8, 56);

        // Symmetric C1 toe opens deep shadows smoothly (+6..+26) without washing out midtones or black point
        assert!(
            sh_24 > sh_11 + 6 && sh_24 < sh_11 + 26,
            "24-EV ideal sensor should open deep shadows symmetrically without washing to grey: sh_11={sh_11}, sh_24={sh_24}"
        );
        // Mid-grey must stay anchored
        assert!(
            (mid_24 - mid_11).abs() <= 4,
            "24-EV ideal sensor must preserve mid-grey anchor: mid_11={mid_11}, mid_24={mid_24}"
        );
        // Highlights must still separate cleanly between 1.0 and 16.0
        assert!(
            hdr_24 > wht_24 + 8,
            "24-EV ideal sensor must preserve smooth HDR highlight separation: wht_24={wht_24}, hdr_24={hdr_24}"
        );
    }

    #[test]
    fn round101_soft_capped_scene_average_no_overexposure_and_sun_robust() {
        // Realistic high-contrast scene: 50% dark shadow (0.01) + 50% bright sky/subject (0.36)
        // Linear mean = 0.185 (~0.184, gain ~1.0); old geometric mean was sqrt(0.01*0.36) = 0.06 (gain ~3.07 => +1.6 EV overexposure!)
        let mut pixels = Vec::with_capacity(64 * 64);
        for y in 0..64 {
            for _x in 0..64 {
                let v = if y < 32 { 0.01 } else { 0.36 };
                pixels.push([v, v, v]);
            }
        }
        let natural_scene = DecodedImage {
            width: 64,
            height: 64,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::SceneAverage;
        let g = crate::pipeline::compute_input_meter_gain(&natural_scene, &doc);
        assert!(
            g > 0.85 && g < 1.45,
            "highlight-capped linear metering must NOT overexpose natural shadowed scenes by +1.6 EV: gain={g:.3}"
        );
    }

    #[test]
    fn round101_log_domain_texture_activation_detects_hdr_highlight_and_shadow_texture() {
        let engine = test_engine();
        let w = 128u32;
        let h = 64u32;
        // Left half: deep shadow (~0.008) with 1-EV 2px stripe texture (0.006 vs 0.012)
        // Right half: bright HDR (~16.0) with identical 1-EV 2px stripe texture (12.0 vs 24.0)
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let stripe = ((x / 2) + (y / 2)) % 2 == 0;
                let v = if x < w / 2 {
                    if stripe { 0.006 } else { 0.012 }
                } else if stripe {
                    12.0
                } else {
                    24.0
                };
                pixels.push([v, v, v]);
            }
        }
        let hdr_tex_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_doc = |act_enabled: bool| -> EditDocument {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            doc.print.dynamic_range_stops = 24.0;
            for l in &mut doc.layers {
                if let LayerKind::Chromogenic(ch) = &mut l.kind {
                    ch.texture_activation_enabled = act_enabled;
                    // Strong self-inhibition on high-frequency textures (x=0 -> y=0.0, x=1 -> y=1.0)
                    ch.texture_activation_curve = photon_core::schema::Curve1D {
                        points: vec![
                            photon_core::schema::CurvePoint { x: 0.0, y: 0.0 },
                            photon_core::schema::CurvePoint { x: 0.4, y: 0.2 },
                            photon_core::schema::CurvePoint { x: 1.0, y: 1.0 },
                        ],
                    };
                }
            }
            doc
        };

        let off_out = engine.render_emitted_full(&hdr_tex_img, &make_doc(false)).unwrap();
        let on_out = engine.render_emitted_full(&hdr_tex_img, &make_doc(true)).unwrap();

        let mean_y_region = |buf: &[[f32; 4]], x0: usize, x1: usize| -> f32 {
            let mut sum = 0.0_f64;
            let mut cnt = 0usize;
            for y in 16..48 {
                for x in x0..x1 {
                    let p = buf[y * (w as usize) + x];
                    sum += (0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]) as f64;
                    cnt += 1;
                }
            }
            (sum / cnt.max(1) as f64) as f32
        };

        let sh_off = mean_y_region(&off_out, 16, 48);
        let sh_on = mean_y_region(&on_out, 16, 48);
        let hl_off = mean_y_region(&off_out, 80, 112);
        let hl_on = mean_y_region(&on_out, 80, 112);

        // Both deep-shadow AND +4 EV HDR highlight 1-EV textures must trigger visible self-inhibition
        assert!(
            sh_on < sh_off * 0.90,
            "log-domain texture activation must detect deep-shadow texture: off={sh_off:.5}, on={sh_on:.5}"
        );
        assert!(
            hl_on < hl_off * 0.90,
            "log-domain texture activation must detect +4 EV HDR highlight texture: off={hl_off:.3}, on={hl_on:.3}"
        );
    }

    #[test]
    fn round120_energy_curve_is_pure_pointwise_input_energy_without_guided_halo() {
        let engine = test_engine();
        let w = 128u32;
        let h = 64u32;
        // Left half: bright highlight checkerboard (1.8 vs 2.6), right half: deep shadow checkerboard (0.02 vs 0.03).
        // With pure pointwise input energy curve (no guided-filter detail reinjection), identical input values
        // across spatial positions must map identically regardless of neighboring pixels (zero spatial halo).
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let hi_tex = ((x / 2) + (y / 2)) % 2 == 0;
                let v = if x < w / 2 {
                    if hi_tex { 1.8 } else { 2.6 }
                } else if hi_tex {
                    0.02
                } else {
                    0.03
                };
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // Strong highlight-compressing & shadow-lifting curve (slope ~0.35 at both ends)
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
        doc.print.dynamic_range_stops = 16.0;
        for l in &mut doc.layers {
            if let LayerKind::Chromogenic(ch) = &mut l.kind {
                ch.texture_activation_enabled = false;
            }
        }
        doc.input.luma_curve = photon_core::schema::Curve1D {
            points: vec![
                photon_core::schema::CurvePoint { x: -8.0, y: -3.5 },
                photon_core::schema::CurvePoint { x: -3.0, y: -1.5 },
                photon_core::schema::CurvePoint { x: 0.0, y: 0.0 },
                photon_core::schema::CurvePoint { x: 3.0, y: 1.2 },
                photon_core::schema::CurvePoint { x: 8.0, y: 2.5 },
            ],
        };

        // Verify directly on Step 1 incident energy (before any film layer or projection stage)
        let (_, inc_img) = engine.render_incident_before_layer(&img, &doc, 0).unwrap();
        let out = &inc_img.linear_rec2020;
        let luma_at = |x: usize, y: usize| -> f32 {
            let p = out[y * (w as usize) + x];
            0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]
        };
        // Compare interior pixel vs boundary-adjacent pixel of the exact same input value (zero spatial halo)
        // x=16 & x=60 both have input 1.8; x=18 & x=62 both have input 2.6 (right beside the x=64 shadow cliff)
        let hl_interior = luma_at(16, 32);
        let hl_near_edge = luma_at(60, 32);
        let hl_hi = luma_at(18, 32);
        let hl_hi_edge = luma_at(62, 32);
        assert!(
            (hl_interior - hl_near_edge).abs() < 1e-4 && (hl_hi - hl_hi_edge).abs() < 1e-4,
            "energy curve must be strictly pointwise with zero guided halo: lo=({hl_interior:.6},{hl_near_edge:.6}) hi=({hl_hi:.6},{hl_hi_edge:.6})"
        );
        // Verify exact pointwise compression ratio (slope ~0.35 on 2.6/1.8 = 1.444 -> ~1.13-1.18, NOT 1.25+ detail reinjection)
        let hl_ratio = hl_hi / hl_interior.max(1e-6);
        assert!(
            hl_ratio > 1.05 && hl_ratio < 1.20,
            "pure pointwise energy curve must follow its exact slope without detail reinjection: hl_ratio={hl_ratio:.4}"
        );
    }

    #[test]
    fn round102_unified_sensor_dr_3_to_32_ev_moves_both_shadows_and_highlights_without_grey_wash() {
        let engine = test_engine();
        let w = 80u32;
        let h = 16u32;
        // 5 columns: [0]=pure black 0.0, [1]=deep shadow 0.008, [2]=mid 0.184, [3]=white 1.0, [4]=HDR 16.0
        let vals = [0.0_f32, 0.008, 0.184, 1.0, 16.0];
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for _y in 0..h {
            for x in 0..w {
                let v = vals[(x as usize) / 16];
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let render_at_dr = |dr: f32, key: u64| -> [i32; 5] {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::FollowRestore;
            doc.print.dynamic_range_stops = dr;
            for l in &mut doc.layers {
                if let LayerKind::Chromogenic(ch) = &mut l.kind {
                    ch.texture_activation_enabled = false;
                }
            }
            let out = engine.render_preview_cached(&img, key, &doc, Some(1.0), None, None, None).unwrap();
            let row = 8 * (w as usize);
            [0, 1, 2, 3, 4].map(|c| out.rgba8[(row + c * 16 + 8) * 4 + 1] as i32)
        };

        let s6 = render_at_dr(6.0, 10201);
        let s11 = render_at_dr(11.0, 10202);
        let s20 = render_at_dr(20.0, 10203);
        let s32 = render_at_dr(32.0, 10204);

        // Pure black stays 0 across ALL dynamic ranges (zero grey fog)
        assert!(s6[0] <= 1 && s11[0] <= 1 && s20[0] <= 1 && s32[0] <= 1, "pure black must stay 0: {s6:?} {s11:?} {s20:?} {s32:?}");
        // Mid-grey stays anchored across ALL dynamic ranges
        assert!((s11[2] - s20[2]).abs() <= 4 && (s11[2] - s32[2]).abs() <= 5, "mid-grey must stay anchored: {s11:?} {s20:?} {s32:?}");
        // Deep shadow (0.008) opens monotonically across 6 -> 11 -> 20 -> 32 EV!
        assert!(
            s6[1] < s11[1] && s11[1] + 8 < s20[1] && s20[1] + 5 < s32[1],
            "deep shadows must open smoothly across 6 -> 11 -> 20 -> 32 EV: 6={}, 11={}, 20={}, 32={}",
            s6[1], s11[1], s20[1], s32[1]
        );
        // Highlights compress monotonically across 11 -> 20 -> 32 EV (more headroom at 1.0 -> 16.0)
        assert!(
            s11[3] > s20[3] && s20[3] > s32[3],
            "highlights at 1.0 must roll down monotonically across 11 -> 20 -> 32 EV: 11={}, 20={}, 32={}",
            s11[3], s20[3], s32[3]
        );
        assert!(
            s32[4] > s32[3] + 15,
            "32-EV sensor must maintain rich highlight separation between 1.0 and 16.0: wht={}, hdr={}",
            s32[3], s32[4]
        );
    }

    #[test]
    fn round104_scene_average_scale_invariant_across_restore_exposure_and_paths() {
        let engine = test_engine();
        let w = 64u32;
        let h = 64u32;
        // Multi-tone scene: 25% shadow (0.025), 50% mid (0.184), 24.5% bright (0.85), 0.5% sun (512.0)
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let v = if idx < 20 {
                    512.0 // ~0.49% extreme HDR sun
                } else if x < 16 {
                    0.025
                } else if x < 48 {
                    0.184
                } else {
                    0.85
                };
                pixels.push([v, v, v]);
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // 1) Sweep Restore Light Intensity (input.exposure_ev) from -6 to +6 EV under Print SceneAverage
        //    on default Natural lightplate: overall output brightness must stay locked!
        let mut mid_vals = Vec::new();
        for (k, &ev) in [-6.0_f32, -3.0, 0.0, 3.0, 6.0].iter().enumerate() {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
            doc.input.exposure_ev = ev;
            doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;
            let out = engine
                .render_preview_cached(&img, 10400 + k as u64, &doc, Some(1.0), None, None, None)
                .unwrap();
            let ci = ((32 * w + 32) as usize) * 4;
            mid_vals.push(out.rgba8[ci + 1] as i32);
        }
        let min_m = *mid_vals.iter().min().unwrap();
        let max_m = *mid_vals.iter().max().unwrap();
        assert!(
            max_m - min_m <= 6,
            "Print SceneAverage must keep overall brightness invariant across -6..+6 EV restore light intensity: mid_vals={mid_vals:?}"
        );

        // 2) Verify GPU single-submit preview, GPU gain query, and CPU export parity at +4 EV
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc.input.exposure_ev = 4.0;
        doc.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;

        let out_preview = engine
            .render_preview_cached(&img, 10410, &doc, Some(1.0), None, None, None)
            .unwrap();
        let gpu_gain = engine
            .compute_scene_average_gain(&img, 10410, &doc, 1.0)
            .unwrap();
        let out_override = engine
            .render_preview_cached(&img, 10411, &doc, Some(1.0), Some(gpu_gain), None, None)
            .unwrap();
        let out_export = engine.render_frame(&img, &doc, false).unwrap();

        let max_diff_ov = out_preview
            .rgba8
            .iter()
            .zip(out_override.rgba8.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        let max_diff_exp = out_preview
            .rgba8
            .iter()
            .zip(out_export.rgba8.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_diff_ov <= 1 && max_diff_exp <= 2,
            "GPU single-submit, GPU gain override, and full export SceneAverage must match: diff_ov={max_diff_ov}, diff_exp={max_diff_exp}"
        );
    }

    #[test]
    fn round112_print_lock_original_aligns_to_source_luma_and_resists_input_ev() {
        let engine = test_engine();
        let w = 64u32;
        let h = 64u32;

        // 1) Dark night scene (orig luma ~ 0.025, ~2.9 EV darker than 0.184)
        let dark_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.025_f32, 0.025, 0.025]; (w * h) as usize],
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        // 2) Bright high-key scene (orig luma ~ 0.50, ~1.44 EV brighter than 0.184)
        let bright_img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.50_f32, 0.50, 0.50]; (w * h) as usize],
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let ci = ((32 * w + 32) as usize) * 4;

        // At input.exposure_ev = 0.0, Lock Original (SceneAverage) on dark & bright scenes
        // must stay aligned to their original brightness (dark stays dark, bright stays bright),
        // instead of forcing both toward 0.184 (~119 sRGB).
        let mut doc_lock = EditDocument::default();
        doc_lock.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        doc_lock.print.auto_exposure_mode = photon_core::schema::AutoExposureMode::SceneAverage;

        let out_dark_lock = engine
            .render_preview_cached(&dark_img, 11201, &doc_lock, Some(1.0), None, None, None)
            .unwrap();
        let out_bright_lock = engine
            .render_preview_cached(&bright_img, 11202, &doc_lock, Some(1.0), None, None, None)
            .unwrap();

        let l_dark = out_dark_lock.rgba8[ci + 1] as i32;
        let l_bright = out_bright_lock.rgba8[ci + 1] as i32;
        assert!(
            l_dark < 75,
            "Lock Original must keep dark night scene dark instead of boosting to 0.184 (~119): l_dark={l_dark}"
        );
        assert!(
            l_bright > 155,
            "Lock Original must keep bright high-key scene bright instead of darkening to 0.184 (~119): l_bright={l_bright}"
        );

        // Sweeping Restore light intensity (-4..+4 EV) on dark scene must keep brightness locked
        let mut dark_ev_vals = Vec::new();
        for (k, &ev) in [-4.0_f32, -2.0, 0.0, 2.0, 4.0].iter().enumerate() {
            let mut d = doc_lock.clone();
            d.input.exposure_ev = ev;
            let out = engine
                .render_preview_cached(&dark_img, 11210 + k as u64, &d, Some(1.0), None, None, None)
                .unwrap();
            dark_ev_vals.push(out.rgba8[ci + 1] as i32);
        }
        let d_min = *dark_ev_vals.iter().min().unwrap();
        let d_max = *dark_ev_vals.iter().max().unwrap();
        assert!(
            d_max - d_min <= 6,
            "Lock Original must keep dark scene brightness invariant across -4..+4 EV restore light intensity: vals={dark_ev_vals:?}"
        );

        // Parity between GPU single-submit, GPU gain override, and full export on dark scene at +3 EV
        let mut d3 = doc_lock.clone();
        d3.input.exposure_ev = 3.0;
        let out_prev = engine
            .render_preview_cached(&dark_img, 11220, &d3, Some(1.0), None, None, None)
            .unwrap();
        let g = engine
            .compute_scene_average_gain(&dark_img, 11220, &d3, 1.0)
            .unwrap();
        let out_ov = engine
            .render_preview_cached(&dark_img, 11221, &d3, Some(1.0), Some(g), None, None)
            .unwrap();
        let out_exp = engine.render_frame(&dark_img, &d3, false).unwrap();

        let diff_ov = out_prev
            .rgba8
            .iter()
            .zip(out_ov.rgba8.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        let diff_exp = out_prev
            .rgba8
            .iter()
            .zip(out_exp.rgba8.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            diff_ov <= 1 && diff_exp <= 2,
            "Lock Original GPU preview, override, and full export must match: diff_ov={diff_ov}, diff_exp={diff_exp}"
        );
    }

    #[test]
    fn round121_dir_texture_activation_and_guided_hish_are_scale_invariant_across_preview_roi_and_export() {
        use photon_core::schema::{AutoExposureMode, Curve1D, CurvePoint, LayerKind};
        let engine = test_engine();
        let make_scene = |w: u32, h: u32| -> DecodedImage {
            let mut px = Vec::with_capacity((w * h) as usize);
            for y in 0..h {
                let v = y as f32 / h as f32;
                for x in 0..w {
                    let u = x as f32 / w as f32;
                    // Bright red-orange left half + textured midtone right half + dark border
                    let tex = if (((u * 40.0).floor() as i32) + ((v * 30.0).floor() as i32)) % 2 == 0 {
                        1.35
                    } else {
                        0.65
                    };
                    let rgb = if u < 0.45 {
                        [1.8 * tex, 0.35 * tex, 0.12]
                    } else if v < 0.7 {
                        [0.30 * tex, 0.42 * tex, 0.25 * tex]
                    } else {
                        [0.03, 0.04, 0.06]
                    };
                    px.push(rgb);
                }
            }
            DecodedImage {
                width: w,
                height: h,
                linear_rec2020: px,
                is_raw: true,
                camera_make: None,
                camera_model: None,
                distortion: None,
                detected_color_space: None,
            }
        };

        let full_img = make_scene(640, 480);
        let base_preview = make_scene(640, 480);
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
        doc.input.highlights = -0.65;
        doc.input.shadows = 0.55;
        for l in &mut doc.layers {
            if let LayerKind::Chromogenic(ch) = &mut l.kind {
                ch.inhibition_tolerance = 0.72;
                ch.inhibition_self = 0.40;
                ch.texture_activation_enabled = true;
                ch.texture_activation_curve = Curve1D {
                    points: vec![
                        CurvePoint { x: 0.0, y: 0.25 },
                        CurvePoint { x: 0.45, y: 1.0 },
                        CurvePoint { x: 1.0, y: 1.75 },
                    ],
                };
            }
        }

        // 1. Full unzoomed preview vs 4x zoomed ROI over the exact center region [0.375..0.625]
        let spec_full = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: 480,
            is_zoomed: false,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let spec_roi = ViewportRoiSpec {
            roi_left: 0.375,
            roi_top: 0.375,
            roi_w: 0.25,
            roi_h: 0.25,
            viewport_short_px: 480,
            is_zoomed: true,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let out_full = engine
            .render_viewport_roi(&base_preview, 12101, Some(&full_img), &doc, &spec_full, 1.0, None)
            .unwrap();
        let out_roi = engine
            .render_viewport_roi(&base_preview, 12101, Some(&full_img), &doc, &spec_roi, 1.0, None)
            .unwrap();

        let mean_rgb_norm = |out: &RenderOutput, u0: f32, v0: f32, u1: f32, v1: f32| -> [f32; 3] {
            let x0 = ((out.width as f32 * u0).round() as u32).min(out.width - 1);
            let x1 = ((out.width as f32 * u1).round() as u32).clamp(x0 + 1, out.width);
            let y0 = ((out.height as f32 * v0).round() as u32).min(out.height - 1);
            let y1 = ((out.height as f32 * v1).round() as u32).clamp(y0 + 1, out.height);
            let mut sum = [0.0_f64; 3];
            let mut n = 0_u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = ((y * out.width + x) * 4) as usize;
                    for c in 0..3 {
                        sum[c] += out.rgba8[i + c] as f64;
                    }
                    n += 1;
                }
            }
            [(sum[0] / n as f64) as f32, (sum[1] / n as f64) as f32, (sum[2] / n as f64) as f32]
        };
        let m_full = mean_rgb_norm(&out_full, 0.40, 0.40, 0.60, 0.60);
        let m_roi = mean_rgb_norm(&out_roi, 0.10, 0.10, 0.90, 0.90);
        let max_roi_diff = (0..3).map(|c| (m_full[c] - m_roi[c]).abs()).fold(0.0_f32, f32::max);
        assert!(
            max_roi_diff < 5.0,
            "4x zoomed ROI must match unzoomed preview with DIR + texture activation + hi/sh: full={m_full:?}, roi={m_roi:?}, diff={max_roi_diff:.2}"
        );

        // 2. Single-pass export vs forced tiled export parity (zero seam & same activation reference)
        let out_single = engine
            .render_frame_with_threshold(&full_img, &doc, false, 1_000_000, 256, 48)
            .unwrap();
        let out_tiled = engine
            .render_frame_with_threshold(&full_img, &doc, false, 1, 256, 48)
            .unwrap();
        let mut max_tile_diff = 0i32;
        for (a, b) in out_single.rgba8.iter().zip(out_tiled.rgba8.iter()) {
            max_tile_diff = max_tile_diff.max((*a as i32 - *b as i32).abs());
        }
        assert!(
            max_tile_diff <= 3,
            "single-pass and tiled export must match seamlessly with unified DIR + texture activation + hi/sh: max_tile_diff={max_tile_diff}"
        );
    }

    #[test]
    fn round121_scattering_precomputed_blur_and_interactive_fast_mode() {
        use photon_core::schema::{AutoExposureMode, FilterLayer, LayerItem, LayerKind};
        let engine = test_engine();
        let w = 384u32;
        let h = 288u32;
        let mut px = vec![[0.02_f32, 0.02, 0.02]; (w * h) as usize];
        for y in 124..164 {
            for x in 172..212 {
                px[(y * w + x) as usize] = [6.0, 4.5, 2.5];
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: px,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
        doc.layers.insert(
            0,
            LayerItem {
                id: "scatter_121".into(),
                name: "Scatter".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    scattering: 0.85,
                    scattering_threshold: 0.25,
                    ..FilterLayer::default()
                }),
            },
        );

        let spec_hi = ViewportRoiSpec {
            roi_left: 0.0,
            roi_top: 0.0,
            roi_w: 1.0,
            roi_h: 1.0,
            viewport_short_px: 288,
            is_zoomed: false,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let mut spec_fast = spec_hi;
        spec_fast.quality_level = 0;

        let out_hi = engine
            .render_viewport_roi(&img, 12102, None, &doc, &spec_hi, 1.0, None)
            .unwrap();
        let out_fast = engine
            .render_viewport_roi(&img, 12102, None, &doc, &spec_fast, 1.0, None)
            .unwrap();

        // Measure halo glow ring around the bright square (x in 152..168, y in 134..154)
        let ring_mean = |out: &RenderOutput| -> f32 {
            let mut s = 0.0_f64;
            let mut n = 0_u64;
            for y in 134..154 {
                for x in 152..168 {
                    let i = ((y * out.width + x) * 4) as usize;
                    s += out.rgba8[i] as f64;
                    n += 1;
                }
            }
            (s / n as f64) as f32
        };
        let halo_hi = ring_mean(&out_hi);
        let halo_fast = ring_mean(&out_fast);
        assert!(
            halo_hi > 45.0 && halo_fast > 45.0,
            "both full and interactive scattering must emit visible glow halo: hi={halo_hi:.2}, fast={halo_fast:.2}"
        );
        let rel_diff = (halo_hi - halo_fast).abs() / halo_hi.max(1.0);
        assert!(
            rel_diff < 0.25,
            "interactive fast scattering glow must stay visually close to static full quality: hi={halo_hi:.2}, fast={halo_fast:.2}, rel_diff={rel_diff:.3}"
        );
    }

    #[test]
    fn round173_multi_layer_scattering_continuous_no_layering_full_and_zoomed() {
        use photon_core::schema::{AutoExposureMode, EditDocument, FilterLayer, LayerItem, LayerKind};

        let engine = test_engine();
        let w = 384_u32;
        let h = 288_u32;
        let mut px = vec![[0.01_f32, 0.01, 0.01]; (w * h) as usize];
        for y in 0..h {
            for x in 220..w {
                px[(y * w + x) as usize] = [12.0, 12.0, 12.0];
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: px,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        let make_doc = |num_scatter: usize| {
            let mut doc = EditDocument::default();
            doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
            for i in 0..num_scatter {
                doc.layers.insert(
                    (i * 2).min(doc.layers.len()),
                    LayerItem {
                        id: format!("scatter_173_{i}"),
                        name: format!("Scatter {i}"),
                        visible: true,
                        collapsed: false,
                        kind: LayerKind::Filter(FilterLayer {
                            scattering: 1.0,
                            scattering_threshold: 0.0,
                            ..FilterLayer::default()
                        }),
                    },
                );
            }
            doc
        };

        // Verify 1, 2, and 3 stacked scattering layers at full view:
        // - Visible halo outside bright edge
        // - Strictly monotonic outward decay (<= 1 LSB tolerance)
        // - Smooth outer gradient with no shelf/cliff (drop <= 8 LSB/px outside inner edge)
        // - More stacked layers spread energy further into the outer halo
        let mut outer_means = Vec::new();
        for n_layers in [1_usize, 2, 3] {
            let doc = make_doc(n_layers);
            let spec = ViewportRoiSpec {
                roi_left: 0.0,
                roi_top: 0.0,
                roi_w: 1.0,
                roi_h: 1.0,
                viewport_short_px: 288,
                is_zoomed: false,
                quality_level: 2,
                max_work_px: 1_500_000,
            };
            let out = engine
                .render_viewport_roi(&img, 17300 + n_layers as u64, None, &doc, &spec, 1.0, None)
                .unwrap();

            let y = out.height / 2;
            let sample_r = |x: u32| -> i32 {
                out.rgba8[((y * out.width + x) * 4) as usize] as i32
            };

            let near_edge = sample_r(212);
            let far_dark = sample_r(30);
            assert!(
                near_edge > far_dark + 35,
                "n={n_layers} scattering must produce visible glow outside bright edge: near={near_edge}, far={far_dark}"
            );

            for x in (31..=218).rev() {
                let cur = sample_r(x);
                let next = sample_r(x - 1);
                assert!(
                    next <= cur + 1,
                    "n={n_layers} scattering halo must decay monotonically outward without secondary ring rebound at x={x}: cur={cur}, next={next}"
                );
                if x <= 195 && x >= 60 {
                    let drop = cur - next;
                    assert!(
                        drop <= 8,
                        "n={n_layers} outer scattering halo must not exhibit a hard shelf/cliff at x={x}: cur={cur}, next={next}, drop={drop}"
                    );
                }
            }

            let outer_sum: i32 = (120..180).map(sample_r).sum();
            outer_means.push(outer_sum as f32 / 60.0);
        }
        assert!(
            outer_means[1] >= outer_means[0] - 2.0 && outer_means[2] >= outer_means[1] - 2.0,
            "stacked scattering layers should progressively spread light outward without collapsing: {:?}",
            outer_means
        );

        // Verify 332%-zoomed ROI on 2 stacked scattering layers (reproducing the zoomed layering case)
        let doc2 = make_doc(2);
        let zoom_spec = ViewportRoiSpec {
            roi_left: 0.35,
            roi_top: 0.25,
            roi_w: 0.30,
            roi_h: 0.30,
            viewport_short_px: 288,
            is_zoomed: true,
            quality_level: 2,
            max_work_px: 1_500_000,
        };
        let out_zoom = engine
            .render_viewport_roi(&img, 17310, None, &doc2, &zoom_spec, 1.0, None)
            .unwrap();
        let yz = out_zoom.height / 2;
        // Bright edge at x=220/384=0.5729 maps into roi [0.35, 0.65] at u = (0.5729-0.35)/0.30 = 0.743
        let edge_x = ((0.743_f32 * out_zoom.width as f32).round() as u32).min(out_zoom.width - 2);
        let sample_z = |x: u32| -> i32 {
            out_zoom.rgba8[((yz * out_zoom.width + x) * 4) as usize] as i32
        };
        let near_z = sample_z(edge_x.saturating_sub(6));
        let far_z = sample_z(12);
        assert!(
            near_z > far_z + 25,
            "332% zoomed dual scattering must preserve visible halo: near={near_z}, far={far_z}"
        );
        for x in (13..=edge_x.saturating_sub(2)).rev() {
            let cur = sample_z(x);
            let next = sample_z(x - 1);
            assert!(
                next <= cur + 1,
                "332% zoomed dual scattering must decay monotonically without local/global seam rebound at x={x}: cur={cur}, next={next}"
            );
            if x <= edge_x.saturating_sub(15) && x >= 20 {
                let drop = cur - next;
                assert!(
                    drop <= 6,
                    "332% zoomed dual scattering must not have a local/global handoff cliff at x={x}: cur={cur}, next={next}, drop={drop}"
                );
            }
        }
    }

    #[test]
    fn round174_mid_filter_scattering_halo_has_no_color_layering_banding() {
        use photon_core::schema::{
            AutoExposureMode, EditDocument, FilterLayer, InputMeteringMode, LayerItem, LayerKind,
            OutputColorSpace,
        };
        let engine = test_engine();
        let w = 256_u32;
        let h = 256_u32;
        let mut px = vec![[0.25_f32, 0.25, 0.25]; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - 128.0;
                let dy = y as f32 - 128.0;
                if dx * dx + dy * dy <= 42.0 * 42.0 {
                    px[(y * w + x) as usize] = [14.0, 14.0, 14.0];
                }
            }
        }
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: px,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = InputMeteringMode::Manual;
        doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
        doc.print.exposure_ev = 0.0;
        doc.print.output_color_space = OutputColorSpace::SRgb;
        // Default order is [Blue, Green, Red]; place Red + Green above mid-stack scattering Filter
        // and Red below it so only the lower Red layer sees the scattered halo.
        let red_top = doc.layers[2].clone();
        let green_top = doc.layers[1].clone();
        let mut red_bot = doc.layers[2].clone();
        red_bot.id = "r174_red_bot".into();
        red_bot.name = "Red Bot".into();
        doc.layers = vec![
            red_top,
            green_top,
            LayerItem {
                id: "r174_mid_flt".into(),
                name: "Mid Filter".into(),
                visible: true,
                collapsed: false,
                kind: LayerKind::Filter(FilterLayer {
                    scattering: 1.0,
                    scattering_threshold: 0.0,
                    ..FilterLayer::default()
                }),
            },
            red_bot,
        ];

        let out = engine
            .render_frame(&img, &doc, false)
            .expect("mid-filter render failed");
        let y = 128_usize;
        let far_g = out.rgba8[(y * w as usize + 245) * 4 + 1] as i32;
        let mut min_g_halo = 255_i32;
        let mut max_g_step = 0_i32;
        let mut prev_g = out.rgba8[(y * w as usize + 175) * 4 + 1] as i32;
        for x in 175..240 {
            let g = out.rgba8[(y * w as usize + x) * 4 + 1] as i32;
            if g < min_g_halo {
                min_g_halo = g;
            }
            max_g_step = max_g_step.max((g - prev_g).abs());
            prev_g = g;
        }
        // With Rec.2020-first AgX DRT, the red scattered halo transitions smoothly without
        // crushing green to zero or creating a sharp contour cliff.
        assert!(
            min_g_halo >= far_g - 24 && max_g_step <= 6,
            "Mid-stack scattering halo must not crush green into a contour band: min_g_halo={min_g_halo}, far_g={far_g}, max_g_step={max_g_step}"
        );
    }
    #[test]
    fn round174_wide_gamut_p3_and_rec2020_preserve_saturation_without_srgb_clip() {
        use photon_core::schema::{AutoExposureMode, EditDocument, InputMeteringMode, OutputColorSpace};
        let engine = test_engine();
        let w = 16_u32;
        let h = 16_u32;
        let img = DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![[0.0_f32, 0.45, 0.0]; (w * h) as usize],
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let srgb_to_lin = |u: u8| -> f32 {
            let x = u as f32 / 255.0;
            if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
        };
        let render_cs = |cs: OutputColorSpace| -> [f32; 3] {
            let mut doc = EditDocument::default();
            doc.input.auto_exposure_mode = InputMeteringMode::Manual;
            doc.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
            doc.print.exposure_ev = 0.0;
            doc.print.output_color_space = cs;
            let out = engine.render_frame(&img, &doc, false).unwrap();
            let idx = (8 * w as usize + 8) * 4;
            [
                srgb_to_lin(out.rgba8[idx]),
                srgb_to_lin(out.rgba8[idx + 1]),
                srgb_to_lin(out.rgba8[idx + 2]),
            ]
        };
        let lin_srgb = render_cs(OutputColorSpace::SRgb);
        let lin_p3 = render_cs(OutputColorSpace::DisplayP3);
        let lin_2020 = render_cs(OutputColorSpace::Rec2020);

        let r20_from_srgb = photon_core::spectral::mul_mat3(&photon_core::spectral::SRGB_TO_REC2020, lin_srgb);
        let r20_from_p3 = photon_core::spectral::mul_mat3(&photon_core::spectral::P3_TO_REC2020, lin_p3);
        let purity = |c: [f32; 3]| -> f32 { c[1] / (c[0] + c[1] + c[2]).max(1e-6) };
        let p_srgb = purity(r20_from_srgb);
        let p_p3 = purity(r20_from_p3);
        let p_2020 = purity(lin_2020);
        assert!(
            p_p3 > p_srgb + 0.05 && p_2020 > p_p3 + 0.05,
            "Wide-gamut exports must preserve wider chromaticity than sRGB: p_srgb={p_srgb:.4}, p_p3={p_p3:.4}, p_2020={p_2020:.4}"
        );

        let mut doc_srgb = EditDocument::default();
        doc_srgb.input.auto_exposure_mode = InputMeteringMode::Manual;
        doc_srgb.print.auto_exposure_mode = AutoExposureMode::FollowRestore;
        doc_srgb.print.output_color_space = OutputColorSpace::SRgb;
        let mut doc_2020 = doc_srgb.clone();
        doc_2020.print.output_color_space = OutputColorSpace::Rec2020;
        let prev_srgb = engine.render_preview_cached(&img, 17401, &doc_srgb, None, None, None, None).unwrap();
        let prev_2020 = engine.render_preview_cached(&img, 17402, &doc_2020, None, None, None, None).unwrap();
        assert_eq!(
            prev_srgb.rgba8, prev_2020.rgba8,
            "Preview RGBA8 must stay fixed in sRGB display gamut regardless of export color space"
        );
    }

    #[test]
    fn round176_scattering_odd_dimensions_symmetric_across_quality_levels() {
        let Ok(engine) = SpectralGpuEngine::new() else {
            return;
        };
        let w = 301_u32;
        let h = 203_u32;
        // Single bright lamp at (220, 145) on a dark background: with isotropic scattering,
        // the halo centroid must remain centered on (220, 145) at BOTH quality_level=0 and 2!
        let lx = 220_usize;
        let ly = 145_usize;
        let mut pixels = vec![[0.01_f32, 0.01, 0.01]; (w * h) as usize];
        for dy in -2_isize..=2 {
            for dx in -2_isize..=2 {
                let x = (lx as isize + dx) as usize;
                let y = (ly as isize + dy) as usize;
                pixels[y * w as usize + x] = [8.0, 8.0, 8.0];
            }
        }
        let img = photon_core::decode::DecodedImage {
            width: w,
            height: h,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut doc = photon_core::schema::EditDocument::default();
        doc.input.auto_exposure_mode = photon_core::schema::InputMeteringMode::Manual;
        let mut fl = photon_core::schema::FilterLayer::default();
        fl.scattering = 0.85;
        fl.scattering_threshold = 0.0;
        doc.layers.insert(
            0,
            photon_core::schema::LayerItem {
                id: "fl_scatter_sym".to_string(),
                name: "Scatter".to_string(),
                visible: true,
                collapsed: true,
                kind: photon_core::schema::LayerKind::Filter(fl),
            },
        );

        let mut centroids = Vec::new();
        for q in [0_u32, 2_u32] {
            let out = if q == 0 {
                engine.render_preview_cached_fast_stream(&img, 17600, &doc, None, None, None, None)
            } else {
                engine.render_preview_cached(&img, 17602, &doc, None, None, None, None)
            }
            .expect("render scatter symmetry");
            let mut sum_w = 0.0_f64;
            let mut sum_x = 0.0_f64;
            let mut sum_y = 0.0_f64;
            for y in (ly - 40)..=(ly + 40) {
                for x in (lx - 40)..=(lx + 40) {
                    let i = (y * w as usize + x) * 4;
                    let lum = (0.2126 * out.rgba8[i] as f64
                        + 0.7152 * out.rgba8[i + 1] as f64
                        + 0.0722 * out.rgba8[i + 2] as f64)
                        - 30.0;
                    if lum > 5.0 {
                        sum_w += lum;
                        sum_x += lum * x as f64;
                        sum_y += lum * y as f64;
                    }
                }
            }
            assert!(sum_w > 100.0, "q={q}: expected visible scatter halo");
            let cx = sum_x / sum_w;
            let cy = sum_y / sum_w;
            assert!(
                (cx - lx as f64).abs() < 4.0 && (cy - ly as f64).abs() < 4.0,
                "q={q}: scatter halo centroid drifted! got ({cx:.2}, {cy:.2}) vs ({lx}, {ly})"
            );
            centroids.push((cx, cy));
        }
        assert!(
            (centroids[0].0 - centroids[1].0).abs() < 1.5
                && (centroids[0].1 - centroids[1].1).abs() < 1.5,
            "q=0 and q=2 scatter centroids diverged: q0={:?} vs q2={:?}",
            centroids[0],
            centroids[1]
        );
    }

    #[test]
    fn round192_print_lock_restore_target_luma_follows_input_metering_mode() {
        use photon_core::schema::InputMeteringMode;
        use crate::pipeline::{compute_original_meter_luma, compute_print_lock_restore_target_luma};

        let img = DecodedImage {
            width: 4,
            height: 4,
            linear_rec2020: vec![[0.5, 0.5, 0.5]; 16],
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let orig_y = compute_original_meter_luma(&img);
        assert!((orig_y - 0.5).abs() < 1e-3, "expected orig_y ~0.5, got {orig_y}");

        let mut doc = EditDocument::default();
        doc.input.auto_exposure_mode = InputMeteringMode::Manual;
        let lock_manual = compute_print_lock_restore_target_luma(&img, &doc);
        assert!(
            (lock_manual - orig_y).abs() < 1e-6,
            "Manual restore should lock to original 0 EV ({orig_y}), got {lock_manual}"
        );

        doc.input.auto_exposure_mode = InputMeteringMode::SceneAverage;
        let lock_avg = compute_print_lock_restore_target_luma(&img, &doc);
        assert!(
            (lock_avg - 0.184).abs() < 1e-6,
            "SceneAverage restore should lock to 0.184 (average metering 0 EV), got {lock_avg}"
        );
    }

}

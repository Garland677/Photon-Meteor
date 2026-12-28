//! Core mathematical models, spectral LUTs, curve evaluation, distortion parsing, and image decoding for Photon Meteor.

pub mod activation;
pub mod color_meta;
pub mod curve;
pub mod decode;
pub mod distortion;
pub mod dng_ljpeg;
pub mod dng_opcodes;
pub mod double_exposure;
pub mod export;
pub mod hdr_merge;
pub mod history;
pub mod jpeg_enc;
pub mod jpeg_hdr_merge;
pub mod raw_engineer;
pub mod reference_chart;
pub mod schema;
pub mod slider_viz;
pub mod spectral;
pub mod spectral_lut;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ENGINE_NAME: &str = "Photon Meteor Spectral Engine";

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("invalid .pm preset: {0}")]
    InvalidPreset(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("decode error: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineInfo {
    pub name: String,
    pub version: String,
}

impl Default for EngineInfo {
    fn default() -> Self {
        Self {
            name: ENGINE_NAME.to_string(),
            version: ENGINE_VERSION.to_string(),
        }
    }
}


static BACKGROUND_THROTTLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static UI_YIELD_MODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static BG_RAYON_POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
#[cfg(target_os = "android")]
static EXPORT_RAYON_POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();

#[cfg(unix)]
extern "C" {
    fn setpriority(which: std::ffi::c_int, who: u32, prio: std::ffi::c_int) -> std::ffi::c_int;
}

/// Enables or disables low-priority background throttling (e.g. while Camera2 preview is active).
pub fn set_background_throttle(enabled: bool) {
    BACKGROUND_THROTTLE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether background CPU/GPU throttling is currently enabled.
#[inline]
pub fn is_background_throttled() -> bool {
    BACKGROUND_THROTTLE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Enables or disables fine-grained GPU command-buffer splitting so foreground Flutter UI
/// animations stay smooth while background exports run (zero extra CPU throttling or halo cost).
pub fn set_ui_yield_mode(enabled: bool) {
    UI_YIELD_MODE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether foreground UI GPU-yield command splitting is active.
#[inline]
pub fn is_ui_yield_mode() -> bool {
    UI_YIELD_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

fn background_pool() -> &'static rayon::ThreadPool {
    BG_RAYON_POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        // Adaptive across diverse mobile SoCs (4/6/8/10/12-core) and desktop CPUs:
        // reserve headroom for foreground UI, Camera2 HAL, and live preview while
        // keeping enough workers to engage mid/performance cores cleanly.
        let threads = match cores {
            0..=2 => 1,
            3..=4 => 2,
            5..=6 => 3,
            _ => cores.saturating_sub(3).clamp(4, 8),
        };
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|idx| format!("photon-bg-{idx}"))
            .start_handler(|_| {
                #[cfg(unix)]
                unsafe {
                    // PRIO_PROCESS = 0, nice +2 (strictly below foreground UI/Camera2 HAL
                    // while avoiding small-core-only pinning on heterogeneous mobile EAS/WALT schedulers)
                    let _ = setpriority(0, 0, 2);
                }
            })
            .build()
            .expect("build background rayon pool")
    })
}

/// Executes `f` inside a concurrency-bounded, background-priority rayon pool when throttling is enabled;
/// otherwise executes `f` directly at full speed.
pub fn run_throttled_if_enabled<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send,
    R: Send,
{
    if is_background_throttled() {
        background_pool().install(f)
    } else {
        f()
    }
}

#[cfg(target_os = "android")]
fn export_pool() -> &'static rayon::ThreadPool {
    EXPORT_RAYON_POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        // Round 183 (v1.3.3): Dedicated low-priority export pool on Android.
        // Cap at 2-3 threads (e.g. 2 on 6-8 core SoCs, 3 on 9+ core SoCs) and set
        // nice +10 (Android THREAD_PRIORITY_BACKGROUND) so SystemUI, SurfaceFlinger,
        // touch input, and other foreground apps keep ample big/mid-core headroom.
        let threads = (cores / 3).clamp(2, 3);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|idx| format!("photon-exp-{idx}"))
            .start_handler(|_| {
                #[cfg(unix)]
                unsafe {
                    // PRIO_PROCESS = 0, who = 0 sets the calling thread's nice value on Linux/Android.
                    // nice +10 aligns with Android Process.THREAD_PRIORITY_BACKGROUND.
                    let _ = setpriority(0, 0, 10);
                }
            })
            .build()
            .expect("build android export rayon pool")
    })
}

/// Runs heavy export work inside the dedicated low-priority (nice +10, 2-3 threads) export
/// Rayon pool on Android, or the throttled/full pool on desktop, preventing CPU & memory-bus
/// starvation of Android SystemUI/SurfaceFlinger during photo export.
pub fn run_export_pool<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send,
    R: Send,
{
    #[cfg(target_os = "android")]
    {
        // Round 204: Only pin to the 2-3 thread nice +10 export pool during active
        // interactive/camera throttling. When idle inside Photon Meteor or screen-off,
        // use background_pool (nice +2, 4-8 threads) so EAS engages mid/big cores.
        if is_background_throttled() {
            export_pool().install(f)
        } else {
            background_pool().install(f)
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        run_throttled_if_enabled(f)
    }
}

/// Returns true when camera sub-preview is currently waiting on the GPU turnstile.
#[inline]
pub fn has_subpreview_waiter() -> bool {
    let (lock, _) = gpu_turnstile();
    lock.try_lock()
        .map(|st| st.subpreview_waiters > 0)
        .unwrap_or(false)
}

/// Priority GPU dispatch turnstile coordinating camera sub-preview (`SUBPREVIEW_ENGINE`)
/// and background full-resolution exports (`SESSION.engine`).
///
/// Guarantees:
/// 1. Two Vulkan devices never submit heavy compute workloads concurrently (prevents mobile OOM / DeviceLost).
/// 2. Camera sub-preview ALWAYS has strict priority over background exports: exports release
///    the slot after every small tile and yield immediately whenever a sub-preview frame is waiting.
struct GpuTurnstileState {
    busy: bool,
    subpreview_waiters: usize,
}

static GPU_TURNSTILE: std::sync::OnceLock<(std::sync::Mutex<GpuTurnstileState>, std::sync::Condvar)> =
    std::sync::OnceLock::new();

fn gpu_turnstile() -> &'static (std::sync::Mutex<GpuTurnstileState>, std::sync::Condvar) {
    GPU_TURNSTILE.get_or_init(|| {
        (
            std::sync::Mutex::new(GpuTurnstileState {
                busy: false,
                subpreview_waiters: 0,
            }),
            std::sync::Condvar::new(),
        )
    })
}

pub struct GpuSlotGuard {
    _private: (),
}

impl Drop for GpuSlotGuard {
    fn drop(&mut self) {
        let (lock, cvar) = gpu_turnstile();
        if let Ok(mut st) = lock.lock() {
            st.busy = false;
            cvar.notify_all();
        }
    }
}

/// Acquires the GPU slot with highest priority for camera sub-preview rendering.
/// Preempts any waiting background export tiles as soon as the current single tile finishes.
pub fn acquire_subpreview_gpu_slot() -> GpuSlotGuard {
    let (lock, cvar) = gpu_turnstile();
    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
    st.subpreview_waiters += 1;
    while st.busy {
        st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
    }
    st.subpreview_waiters = st.subpreview_waiters.saturating_sub(1);
    st.busy = true;
    GpuSlotGuard { _private: () }
}

/// Acquires the GPU slot with highest priority for interactive UI rendering
/// (photo editor viewport/preview, layer incident preview, and foreground thumbnails).
/// Shares the same high-priority turnstile queue as camera sub-preview so background
/// export tiles always yield immediately after finishing their current tile.
#[inline]
pub fn acquire_interactive_gpu_slot() -> GpuSlotGuard {
    acquire_subpreview_gpu_slot()
}

/// Acquires the GPU slot for a single background export tile.
/// Yields immediately if any camera sub-preview frame is waiting.
pub fn acquire_export_gpu_slot() -> GpuSlotGuard {
    let (lock, cvar) = gpu_turnstile();
    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
    while st.busy || st.subpreview_waiters > 0 {
        st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
    }
    st.busy = true;
    GpuSlotGuard { _private: () }
}

#[cfg(test)]
mod tests {
    use super::*;
    use curve::{evaluate_curve, ExtrapolationMode};
    use decode::{decode_image_file, inspect_image_metadata};
    use history::UndoRedoStack;
    use schema::{
        apply_copied_sections, CopySections, Curve1D, CurvePoint, EditDocument, FilmPreset,
        WavelengthSource,
    };
    use spectral::{
        band_wavelength, rec2020_to_spectrum, spectrum_to_rec2020, tukey_window, NUM_BANDS,
    };

    #[test]
    fn round37_fix2_build_clean_exif_tiff_reads_ifd_beyond_1mb_and_unique_camera_model() {
        let tmp_dir = std::env::temp_dir().join("photon_meteor_r37f2_exif_test");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let dng_path = tmp_dir.join("appended_ifd.dng");

        let base_off = 1_500_000_usize;
        let mut buf = vec![0_u8; base_off + 256];
        buf[0..4].copy_from_slice(b"II*\0");
        buf[4..8].copy_from_slice(&(base_off as u32).to_le_bytes());

        // IFD0 at 1.5MB: UniqueCameraModel(0xC614) = "SM-F9460\0" -> fallback to Model(0x0110),
        // plus ExifIFD pointer(0x8769) at base_off + 64
        let val_off = base_off + 128;
        buf[val_off..val_off + 9].copy_from_slice(b"SM-F9460\0");

        buf[base_off..base_off + 2].copy_from_slice(&2_u16.to_le_bytes());
        // Entry 0: 0x8769 ExifIFD
        buf[base_off + 2..base_off + 4].copy_from_slice(&0x8769_u16.to_le_bytes());
        buf[base_off + 4..base_off + 6].copy_from_slice(&4_u16.to_le_bytes());
        buf[base_off + 6..base_off + 10].copy_from_slice(&1_u32.to_le_bytes());
        buf[base_off + 10..base_off + 14].copy_from_slice(&((base_off + 64) as u32).to_le_bytes());
        // Entry 1: 0xC614 UniqueCameraModel
        buf[base_off + 14..base_off + 16].copy_from_slice(&0xC614_u16.to_le_bytes());
        buf[base_off + 16..base_off + 18].copy_from_slice(&2_u16.to_le_bytes());
        buf[base_off + 18..base_off + 22].copy_from_slice(&9_u32.to_le_bytes());
        buf[base_off + 22..base_off + 26].copy_from_slice(&(val_off as u32).to_le_bytes());

        // ExifIFD at base_off + 64: ISOSpeedRatings(0x8827) = 800
        let exif_off = base_off + 64;
        buf[exif_off..exif_off + 2].copy_from_slice(&1_u16.to_le_bytes());
        buf[exif_off + 2..exif_off + 4].copy_from_slice(&0x8827_u16.to_le_bytes());
        buf[exif_off + 4..exif_off + 6].copy_from_slice(&3_u16.to_le_bytes());
        buf[exif_off + 6..exif_off + 10].copy_from_slice(&1_u32.to_le_bytes());
        buf[exif_off + 10..exif_off + 12].copy_from_slice(&800_u16.to_le_bytes());

        std::fs::write(&dng_path, &buf).unwrap();
        let exif = export::build_clean_exif_tiff(&dng_path, true).expect("should read IFD beyond 1MB");
        assert!(exif.windows(8).any(|w| w == b"SM-F9460"));
        assert!(exif.windows(2).any(|w| w == 800_u16.to_le_bytes()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn engine_metadata_roundtrip() {
        let info = EngineInfo::default();
        let json = serde_json::to_string(&info).expect("serialize EngineInfo");
        let parsed: EngineInfo = serde_json::from_str(&json).expect("deserialize EngineInfo");
        assert_eq!(parsed.name, ENGINE_NAME);
        assert_eq!(parsed.version, ENGINE_VERSION);
    }

    #[test]
    fn preset_and_copy_sections_work() {
        let mut doc = EditDocument::default();
        doc.input.exposure_ev = 1.25;
        doc.print.distortion_strength = 0.75;

        let preset = FilmPreset::new("p1", "Warm Sunset", 1700000000, doc.layers.clone());
        let pm_json = preset.to_pm_json().expect("serialize .pm preset");
        let parsed = FilmPreset::from_pm_json(&pm_json).expect("parse .pm preset");
        assert_eq!(parsed.layers.len(), 3);
        assert_eq!(parsed.name, "Warm Sunset");

        assert!(FilmPreset::from_pm_json(r#"{"format":"bad","version":1,"id":"x","name":"y","created_at_ms":0,"layers":[]}"#).is_err());

        let mut dst = EditDocument::default();
        apply_copied_sections(
            &doc,
            &mut dst,
            CopySections {
                input: true,
                layers: false,
                print: true,
            },
        );
        assert!((dst.input.exposure_ev - 1.25).abs() < 1e-6);
        assert!((dst.print.distortion_strength - 0.75).abs() < 1e-6);
    }

    #[test]
    fn undo_redo_stack_behaves_correctly() {
        let mut stack = UndoRedoStack::new(0_i32, 5);
        stack.push_snapshot(1);
        stack.push_snapshot(2);
        assert_eq!(*stack.undo().unwrap(), 1);
        assert_eq!(*stack.redo().unwrap(), 2);
        assert_eq!(*stack.undo().unwrap(), 1);
        stack.push_snapshot(9);
        assert!(!stack.can_redo());
        assert_eq!(*stack.current(), 9);
    }

    #[test]
    fn curve_extrapolation_and_clamping() {
        let linear = Curve1D::linear_exposure_identity();
        assert!((evaluate_curve(&linear, -10.0, ExtrapolationMode::Tangent) + 10.0).abs() < 1e-4);
        assert!((evaluate_curve(&linear, 8.5, ExtrapolationMode::Tangent) - 8.5).abs() < 1e-4);

        let filter = Curve1D {
            points: vec![
                CurvePoint { x: 400.0, y: 0.2 },
                CurvePoint { x: 600.0, y: 1.4 },
            ],
        };
        let mode = ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 };
        assert!((evaluate_curve(&filter, 380.0, mode) - 0.2).abs() < 1e-6);
        assert!((evaluate_curve(&filter, 780.0, mode) - 1.0).abs() < 1e-6);

        // Verify default curves have exact boundary vertices at [-6, 6] and [380, 780]
        assert_eq!(linear.points.first().unwrap().x, -6.0);
        assert_eq!(linear.points.last().unwrap().x, 6.0);
        let filt_def = Curve1D::flat_zero_wavelength();
        assert_eq!(filt_def.points.first().unwrap().x, 380.0);
        assert_eq!(filt_def.points.last().unwrap().x, 780.0);

        // Verify strict mirror symmetry left vs right AND zero-segment flat handling (no signum(0.0) bug)
        let bump = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.0 },
                CurvePoint { x: 0.0, y: 2.0 },
                CurvePoint { x: 6.0, y: 0.0 },
            ],
        };
        for step in 1..60 {
            let dx = step as f32 * 0.1;
            let yl = evaluate_curve(&bump, -dx, ExtrapolationMode::Tangent);
            let yr = evaluate_curve(&bump, dx, ExtrapolationMode::Tangent);
            assert!((yl - yr).abs() < 1e-5, "asymmetric bump at dx={dx}: yl={yl}, yr={yr}");
        }

        // Verify flat-left / rising-right vs rising-left / flat-right mirror symmetry
        let flat_left = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.0 },
                CurvePoint { x: 0.0, y: 0.0 },
                CurvePoint { x: 6.0, y: -2.0 },
            ],
        };
        let flat_right = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: -2.0 },
                CurvePoint { x: 0.0, y: 0.0 },
                CurvePoint { x: 6.0, y: 0.0 },
            ],
        };
        for step in 0..60 {
            let x = -6.0 + step as f32 * 0.2;
            let a = evaluate_curve(&flat_left, x, ExtrapolationMode::Tangent);
            let b = evaluate_curve(&flat_right, -x, ExtrapolationMode::Tangent);
            assert!((a - b).abs() < 1e-5, "flat-segment mirror mismatch at x={x}: a={a}, b={b}");
        }
        // Smooth Catmull-Rom transition around unequal-slope elbows with zero asymmetry
        let flat_mid = evaluate_curve(&flat_left, -3.0, ExtrapolationMode::Tangent).abs();
        assert!(
            flat_mid > 0.05 && flat_mid < 0.35,
            "expected smooth rounded transition near corner, got flat_mid={flat_mid}"
        );

        // Verify closed visible hue LUT synthesizes dual-peak physical magenta spectrum (Red + Blue > Green)
        let mag_spec = spectral::sample_visible_hue_spectrum(0.91);
        let mag_rgb = spectrum_to_rec2020(&mag_spec);
        assert!(
            mag_rgb[0] > 0.35 && mag_rgb[2] > 0.35 && mag_rgb[1] < 0.08,
            "expected vivid magenta spectrum, got {:?}",
            mag_rgb
        );

        // Issue #3: CIE spectral locus ray-intersection eyedropper wavelength
        let red_nm = spectral::dominant_wavelength_from_rec2020([0.75, 0.05, 0.03]);
        let yellow_nm = spectral::dominant_wavelength_from_rec2020([0.75, 0.65, 0.05]);
        let green_nm = spectral::dominant_wavelength_from_rec2020([0.08, 0.72, 0.12]);
        let cyan_nm = spectral::dominant_wavelength_from_rec2020([0.08, 0.60, 0.65]);
        let blue_nm = spectral::dominant_wavelength_from_rec2020([0.05, 0.08, 0.80]);
        assert!((610.0..=660.0).contains(&red_nm), "red_nm={red_nm}");
        assert!((570.0..=590.0).contains(&yellow_nm), "yellow_nm={yellow_nm}");
        assert!((520.0..=565.0).contains(&green_nm), "green_nm={green_nm}");
        assert!((480.0..=505.0).contains(&cyan_nm), "cyan_nm={cyan_nm}");
        assert!((445.0..=478.0).contains(&blue_nm), "blue_nm={blue_nm}");

        // Issue #10: Bradford WB matrix identity at (0,0) and monotonic Warm/Cool & Green/Magenta
        let wb_id = spectral::compute_wb_rec2020_matrix(0.0, 0.0);
        assert!((wb_id[0][0] - 1.0).abs() < 1e-6 && wb_id[0][1].abs() < 1e-6);
        let wb_warm = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(60.0, 0.0), [0.5, 0.5, 0.5]);
        let wb_cool = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(-60.0, 0.0), [0.5, 0.5, 0.5]);
        let wb_mag = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(0.0, 60.0), [0.5, 0.5, 0.5]);
        let wb_grn = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(0.0, -60.0), [0.5, 0.5, 0.5]);
        assert!(wb_warm[0] > wb_warm[2] + 0.05, "expected warmer: {:?}", wb_warm);
        assert!(wb_cool[2] > wb_cool[0] + 0.05, "expected cooler: {:?}", wb_cool);
        assert!(wb_mag[1] < wb_grn[1] - 0.05, "expected magenta < green on G: mag={:?}, grn={:?}", wb_mag, wb_grn);
    }

    #[test]
    fn tukey_window_zero_and_one_softness() {
        // Softness 0 -> crisp boxcar [450, 550]
        assert_eq!(tukey_window(500.0, 500.0, 100.0, 0.0), 1.0);
        assert_eq!(tukey_window(450.0, 500.0, 100.0, 0.0), 1.0);
        assert_eq!(tukey_window(449.0, 500.0, 100.0, 0.0), 0.0);

        // Softness 1 -> FWHM == tolerance (at center +/- tol/2, value == 0.5)
        let half = tukey_window(450.0, 500.0, 100.0, 1.0);
        assert!((half - 0.5).abs() < 1e-4);
        assert_eq!(tukey_window(400.0, 500.0, 100.0, 1.0), 0.0);

        let multi = spectral::evaluate_sources_response(&[
            WavelengthSource {
                wavelength_nm: 450.0,
                tolerance_nm: 60.0,
                softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
            },
            WavelengthSource {
                wavelength_nm: 650.0,
                tolerance_nm: 60.0,
                softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
            },
        ]);
        assert!(multi.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }

    #[test]
    fn spectral_roundtrip_and_hdr_linearity() {
        let samples = [
            [0.184, 0.184, 0.184],
            [1.0, 1.0, 1.0],
            [4.5, 4.5, 4.5],
            [0.65, 0.22, 0.12],
            [0.15, 0.68, 0.25],
            [0.18, 0.26, 0.78],
        ];
        for rgb in samples {
            let spec = rec2020_to_spectrum(rgb);
            assert!(spec.iter().all(|&v| v >= 0.0 && v.is_finite()));
            let back = spectrum_to_rec2020(&spec);
            let max_err = (back[0] - rgb[0])
                .abs()
                .max((back[1] - rgb[1]).abs())
                .max((back[2] - rgb[2]).abs());
            let tol = 0.025 * rgb[0].max(rgb[1]).max(rgb[2]).max(1.0);
            assert!(
                max_err < tol,
                "roundtrip mismatch for {:?}: got {:?} (err={})",
                rgb,
                back,
                max_err
            );
        }
        assert_eq!(band_wavelength(0), 380.0);
        assert!((band_wavelength(NUM_BANDS - 1) - 780.0).abs() < 1e-4);
    }

    #[test]
    fn optional_raw_decode_and_distortion() {
        let Some(arw_path) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        let meta = inspect_image_metadata(&arw_path).expect("inspect RAW metadata");
        assert!(meta.is_raw);

        let decoded = decode_image_file(&arw_path, Some(1200)).expect("decode RAW");
        assert!(decoded.width > 0 && decoded.height > 0);
        assert_eq!(
            decoded.linear_rec2020.len(),
            (decoded.width * decoded.height) as usize
        );

        if let Some(dist) = decoded.distortion.as_ref() {
            assert_eq!(dist.eval_radial_scale(0.5, 0.0), 1.0);
            let center_scale = dist.eval_radial_scale(0.0, 1.0);
            let corner_scale = dist.eval_radial_scale(1.0, 1.0);
            assert!(center_scale.is_finite() && corner_scale.is_finite());
        }

        let mean_y: f64 = decoded
            .linear_rec2020
            .iter()
            .map(|p| (0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]) as f64)
            .sum::<f64>()
            / decoded.linear_rec2020.len() as f64;
        assert!(mean_y > 0.001 && mean_y.is_finite(), "mean luminance was {mean_y}");
    }

    #[test]
    fn round16_slider_viz_correctness_and_speed() {
        let sw = 240_u32;
        let sh = 180_u32;
        let mut pixels = Vec::with_capacity((sw * sh) as usize);
        for y in 0..sh {
            for x in 0..sw {
                let u = x as f32 / (sw - 1) as f32;
                let v = y as f32 / (sh - 1) as f32;
                pixels.push([0.1 + 0.8 * u, 0.1 + 0.7 * v, 0.25 + 0.4 * (1.0 - u)]);
            }
        }
        let img = decode::DecodedImage {
            width: sw,
            height: sh,
            linear_rec2020: pixels,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };

        // 1. Standard 3-layer stack on colorful ramp -> fast & physically accurate gradients
        let mut doc = schema::EditDocument::default();
        doc.input.auto_exposure_mode = schema::InputMeteringMode::Manual;
        // Warm caches (proxy + optical stack)
        let _ = slider_viz::compute_layer_slider_viz(&img, 42, &doc, 2);
        // Simulate continuous inhibition slider drag hitting optical cache
        if let schema::LayerKind::Chromogenic(ref mut ch) = doc.layers[2].kind {
            ch.inhibition_tolerance = 0.62;
            ch.v_dir_strength = 0.55;
        }
        let t0 = std::time::Instant::now();
        let viz = slider_viz::compute_layer_slider_viz(&img, 42, &doc, 2);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!("[slider_viz] 3-layer cached optical time: {elapsed_ms:.3} ms");
        let max_ms = if cfg!(debug_assertions) { 60.0 } else { 5.0 };
        assert!(elapsed_ms < max_ms, "slider viz exceeded budget ({elapsed_ms:.2} ms >= {max_ms:.1} ms)");

        let abs = viz.absorption.as_ref().unwrap();
        assert_eq!(abs.len(), slider_viz::VIZ_STOPS);
        assert_eq!(abs[0], [0, 0, 0]);
        assert!(abs[16][0] > 100 && abs[16][0] > abs[16][2]);
        // CIE L* midpoint sits evenly at ~50% of right-end lightness (no early highlight saturation)
        assert!(abs[8][0] >= 100 && abs[8][0] <= 145, "expected CIE L* midpoint ~119, got {:?}", abs[8]);

        // Gain slider must be colored with this layer's output red hue (not neutral gray)
        let gain_stops = viz.gain.as_ref().unwrap();
        assert_eq!(gain_stops[0], [0, 0, 0]);
        assert!(
            gain_stops[16][0] > gain_stops[16][1] + 40 && gain_stops[16][0] > gain_stops[16][2] + 40,
            "gain slider should use self output red hue: {:?}",
            gain_stops
        );

        let inh_tol = viz.inhibition_tolerance.as_ref().unwrap();
        assert_eq!(inh_tol[0], [0, 0, 0]);
        assert!(inh_tol[16][0] > 200);
        for k in 1..inh_tol.len() {
            assert!(inh_tol[k][0] >= inh_tol[k - 1][0]);
        }

        // Self / Adjacent / Cross inhibition: left = black, right = complementary color of suppressed emission
        let inh_self = viz.inhibition_self.as_ref().unwrap();
        assert_eq!(inh_self[0], [0, 0, 0]);
        assert!(inh_self[16][1] > inh_self[16][0] + 40 && inh_self[16][2] > inh_self[16][0] + 40); // Red self -> Cyan

        let inh_adj = viz.inhibition_adjacent.as_ref().unwrap();
        assert_eq!(inh_adj[0], [0, 0, 0]);
        assert!(inh_adj[16][0] > inh_adj[16][1] + 40 && inh_adj[16][2] > inh_adj[16][1] + 40); // Green adj -> Magenta

        let inh_cross = viz.inhibition_cross.as_ref().unwrap();
        assert_eq!(inh_cross[0], [0, 0, 0]);
        assert!(inh_cross[16][0] > inh_cross[16][2] + 40 && inh_cross[16][1] > inh_cross[16][2] + 40); // Blue cross -> Yellow

        // 1b. Stray tolerance & permeability on 2-layer Cyan + Red stack:
        // reveals Cyan layer emission with luminance = discarded self energy / total raw self absorption.
        let mut mixed_px = Vec::with_capacity((sw * sh) as usize);
        for _y in 0..sh {
            for x in 0..sw {
                if x < sw / 2 {
                    mixed_px.push([0.9, 0.0, 0.0]);
                } else {
                    mixed_px.push([0.45, 0.45, 0.45]);
                }
            }
        }
        let mixed_img = decode::DecodedImage {
            width: sw,
            height: sh,
            linear_rec2020: mixed_px,
            is_raw: false,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: None,
        };
        let mut stray_doc = doc.clone();
        // Keep Cyan-ish (Blue + Green merged or 492nm Cyan) + Red layers
        let mut cyan_layer = doc.layers[1].clone();
        if let schema::LayerKind::Chromogenic(ref mut ch) = cyan_layer.kind {
            ch.sources = vec![schema::WavelengthSource {
                wavelength_nm: 492.0,
                tolerance_nm: 90.0,
                softness: 0.5, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
            }];
            ch.curve_b = schema::Curve1D::flat_hue_exposure(crate::spectral::wavelength_to_hue_norm(492.0));
        }
        let mut red_layer = doc.layers[2].clone();
        if let schema::LayerKind::Chromogenic(ref mut ch) = red_layer.kind {
            ch.stray_light_tolerance = 0.7;
            ch.stray_light_permeability = 0.85;
        }
        stray_doc.layers = vec![cyan_layer, red_layer.clone()];
        let stray_viz = slider_viz::compute_layer_slider_viz(&mixed_img, 44, &stray_doc, 1);
        let st_tol = stray_viz.stray_tolerance.as_ref().unwrap();
        let st_perm = stray_viz.stray_permeability.as_ref().unwrap();
        assert_eq!(st_tol[0], [0, 0, 0]);
        assert_eq!(st_perm[0], [0, 0, 0]);
        // Reveals Cyan emission from the other layer (G & B substantially stronger than R)
        assert!(
            st_tol[16][1] > st_tol[16][0] + 30 && st_tol[16][2] > st_tol[16][0] + 30,
            "stray tolerance must reveal Cyan layer color: {:?}",
            st_tol
        );
        assert!(
            st_perm[16][1] > st_perm[16][0] + 30 && st_perm[16][2] > st_perm[16][0] + 30,
            "stray permeability must reveal Cyan layer color: {:?}",
            st_perm
        );

        // Single red chromogenic layer shedding stray light -> highlights its Cyan complementary colour
        let mut single_doc = stray_doc.clone();
        single_doc.layers = vec![red_layer];
        let single_viz = slider_viz::compute_layer_slider_viz(&mixed_img, 45, &single_doc, 0);
        let single_st = single_viz.stray_tolerance.as_ref().unwrap();
        assert_eq!(single_st[0], [0, 0, 0]);
        assert!(
            single_st[16][1] > single_st[16][0] + 30 && single_st[16][2] > single_st[16][0] + 30,
            "single red layer shedding stray light should highlight Cyan complement: {:?}",
            single_st
        );

        // 2. 2-layer Green + Red: v_dir_tolerance starts pure black at tol=0 (off-color strictly forbidden) and lights up at right
        let mut two_doc = doc.clone();
        two_doc.layers = vec![doc.layers[1].clone(), doc.layers[2].clone()];
        let two_viz = slider_viz::compute_layer_slider_viz(&img, 43, &two_doc, 1);
        let vdt = two_viz.v_dir_tolerance.as_ref().unwrap();
        assert_eq!(vdt[0], [0, 0, 0], "2-layer G+R tol=0 must be black");
        assert!(vdt[16][0] >= 120, "2-layer G+R tol=1 must light up cleanly: {:?}", vdt);
        let two_vds = two_viz.v_dir_strength.as_ref().unwrap();
        assert_eq!(two_vds[0], [0, 0, 0]);
    }

    #[test]
    fn export_all_five_formats_and_gps_stripping() {
        let tmp_dir = std::env::temp_dir().join("photon_meteor_export_test");
        let _ = std::fs::create_dir_all(&tmp_dir);

        // Build synthetic TIFF source containing Make + GPSLatitudeRef ("N")
        let fake_src = tmp_dir.join("src_with_gps.tiff");
        let mut tiff_raw = vec![0_u8; 256];
        tiff_raw[0..4].copy_from_slice(b"II*\0");
        tiff_raw[4..8].copy_from_slice(&8_u32.to_le_bytes());
        // IFD0 at 8: 2 entries -> Make(0x010F), GPSInfoIFDPointer(0x8825)
        tiff_raw[8..10].copy_from_slice(&2_u16.to_le_bytes());
        // Entry 0: Make = "SONY"
        tiff_raw[10..12].copy_from_slice(&0x010F_u16.to_le_bytes());
        tiff_raw[12..14].copy_from_slice(&2_u16.to_le_bytes());
        tiff_raw[14..18].copy_from_slice(&4_u32.to_le_bytes());
        tiff_raw[18..22].copy_from_slice(b"SONY");
        // Entry 1: GPS IFD pointer -> 64
        tiff_raw[22..24].copy_from_slice(&0x8825_u16.to_le_bytes());
        tiff_raw[24..26].copy_from_slice(&4_u16.to_le_bytes());
        tiff_raw[26..30].copy_from_slice(&1_u32.to_le_bytes());
        tiff_raw[30..34].copy_from_slice(&64_u32.to_le_bytes());
        // GPS IFD at 64: 1 entry -> GPSLatitudeRef(0x0001), ASCII(2), count=2, "N\0\0\0"
        tiff_raw[64..66].copy_from_slice(&1_u16.to_le_bytes());
        tiff_raw[66..68].copy_from_slice(&0x0001_u16.to_le_bytes());
        tiff_raw[68..70].copy_from_slice(&2_u16.to_le_bytes());
        tiff_raw[70..74].copy_from_slice(&2_u32.to_le_bytes());
        tiff_raw[74..78].copy_from_slice(b"N\0\0\0");
        std::fs::write(&fake_src, &tiff_raw).unwrap();

        let exif_with_gps = export::build_clean_exif_tiff(&fake_src, true).expect("exif with gps");
        let exif_no_gps = export::build_clean_exif_tiff(&fake_src, false).expect("exif without gps");
        assert!(exif_with_gps.windows(4).any(|w| w == b"SONY"));
        assert!(exif_no_gps.windows(4).any(|w| w == b"SONY"));
        assert!(exif_with_gps.len() > exif_no_gps.len());

        let w = 16_u32;
        let h = 16_u32;
        let rgba8 = vec![180_u8; (w * h * 4) as usize];
        let rgba16 = vec![46000_u16; (w * h * 4) as usize];
        let hdr = vec![[1.8_f32, 1.8, 1.8, 1.0]; (w * h) as usize];

        for (fmt, ext) in [
            (export::ExportFormat::Tiff8, "tiff8.tif"),
            (export::ExportFormat::Tiff16, "tiff16.tif"),
            (export::ExportFormat::Png, "out.png"),
            (export::ExportFormat::Jpeg, "out.jpg"),
            (export::ExportFormat::UltraHdrJpeg, "out_uhdr.jpg"),
        ] {
            let out_path = tmp_dir.join(ext);
            let opts = export::ExportOptions {
                format: fmt,
                quality: 92,
                keep_metadata: true,
                keep_gps: false,
                ..Default::default()
            };
            let res = export::export_rendered_image(
                Some(&fake_src),
                &out_path,
                w,
                h,
                &rgba8,
                Some(&rgba16),
                Some(&hdr),
                &opts,
            )
            .expect("export succeeds");
            assert!(res.bytes > 100);
            if fmt == export::ExportFormat::UltraHdrJpeg {
                let data = std::fs::read(&out_path).unwrap();
                assert!(data.windows(6).any(|w| w == b"hdrgm:"));
                assert!(data.windows(4).any(|w| w == b"MPF\0"));
                // Ensure second SOI exists after primary stream
                let soi_count = data.windows(2).filter(|w| *w == [0xFF, 0xD8]).count();
                assert!(soi_count >= 2, "expected secondary GainMap JPEG in Ultra HDR");
            }
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn optional_dng_decode_and_sanity() {
        let Some(dng_path) = std::env::var_os("PHOTON_TEST_DNG_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        let decoded = decode_image_file(&dng_path, Some(1200)).expect("decode DNG");
        assert!(decoded.is_raw);
        assert!(decoded.width > 0 && decoded.height > 0);
        assert_eq!(
            decoded.linear_rec2020.len(),
            (decoded.width * decoded.height) as usize
        );
        assert!(decoded
            .linear_rec2020
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite()));

        // Verify luminance distribution is natural (not flat or corrupted)
        let mut sum_y = 0.0_f64;
        let mut min_y = f32::MAX;
        let mut max_y = 0.0_f32;
        for p in &decoded.linear_rec2020 {
            let y = 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2];
            sum_y += y as f64;
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let mean_y = sum_y / decoded.linear_rec2020.len() as f64;
        assert!(mean_y > 0.005 && max_y > min_y * 2.0, "unexpected DNG luminance: mean={mean_y}, min={min_y}, max={max_y}");
    }

    #[test]
    fn jif_format_and_icc_color_space_detection() {
        let tmp_dir = std::env::temp_dir().join("photon_meteor_jif_cs_test");
        let _ = std::fs::create_dir_all(&tmp_dir);

        let w = 64_u32;
        let h = 64_u32;
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = ((x * 4) as u8).saturating_add(16);
                rgba[i + 1] = ((y * 4) as u8).saturating_add(16);
                rgba[i + 2] = 180;
                rgba[i + 3] = 255;
            }
        }

        // Test .jif with Display P3 ICC and .png with Rec.2020 ICC
        let jif_path = tmp_dir.join("sample_p3.jif");
        let opts_p3 = export::ExportOptions {
            format: export::ExportFormat::Jpeg,
            quality: 90,
            keep_metadata: false,
            keep_gps: false,
            color_space: Some(schema::OutputColorSpace::DisplayP3),
            ..Default::default()
        };
        export::export_rendered_image(None, &jif_path, w, h, &rgba, None, None, &opts_p3)
            .expect("export jif");

        let jif_meta = inspect_image_metadata(&jif_path).expect("inspect .jif");
        assert_eq!(jif_meta.width, w);
        assert_eq!(jif_meta.height, h);
        assert_eq!(
            jif_meta.detected_color_space,
            Some(schema::OutputColorSpace::DisplayP3)
        );
        let jif_dec = decode_image_file(&jif_path, None).expect("decode .jif");
        assert_eq!(
            jif_dec.detected_color_space,
            Some(schema::OutputColorSpace::DisplayP3)
        );

        let png_path = tmp_dir.join("sample_2020.png");
        let opts_2020 = export::ExportOptions {
            format: export::ExportFormat::Png,
            quality: 90,
            keep_metadata: false,
            keep_gps: false,
            color_space: Some(schema::OutputColorSpace::Rec2020),
            ..Default::default()
        };
        export::export_rendered_image(None, &png_path, w, h, &rgba, None, None, &opts_2020)
            .expect("export png");
        let png_meta = inspect_image_metadata(&png_path).expect("inspect png");
        assert_eq!(
            png_meta.detected_color_space,
            Some(schema::OutputColorSpace::Rec2020)
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn multi_brand_distortion_and_xtrans_cfa_tests() {
        // 1. DNG WarpFisheye (Opcode 5) & WarpRectilinear2 (Opcode 14)
        let mut op5 = Vec::new();
        op5.extend_from_slice(&1_u32.to_be_bytes());
        op5.extend_from_slice(&5_u32.to_be_bytes());
        op5.extend_from_slice(&0x0103_0000_u32.to_be_bytes());
        op5.extend_from_slice(&0_u32.to_be_bytes());
        let p5_len = (4 + 32 + 16) as u32;
        op5.extend_from_slice(&p5_len.to_be_bytes());
        op5.extend_from_slice(&1_u32.to_be_bytes()); // planes=1
        op5.extend_from_slice(&1.02_f64.to_be_bytes());
        op5.extend_from_slice(&(-0.08_f64).to_be_bytes());
        op5.extend_from_slice(&0.02_f64.to_be_bytes());
        op5.extend_from_slice(&0.0_f64.to_be_bytes());
        op5.extend_from_slice(&0.5_f64.to_be_bytes());
        op5.extend_from_slice(&0.5_f64.to_be_bytes());
        let m5 = distortion::parse_dng_opcode3_distortion(&op5).expect("WarpFisheye");
        assert_eq!(m5.source, "DNG WarpFisheye");

        let mut op14 = Vec::new();
        op14.extend_from_slice(&1_u32.to_be_bytes());
        op14.extend_from_slice(&14_u32.to_be_bytes());
        op14.extend_from_slice(&0x0106_0000_u32.to_be_bytes());
        op14.extend_from_slice(&0_u32.to_be_bytes());
        let p14_len = (4 + 56 + 16) as u32;
        op14.extend_from_slice(&p14_len.to_be_bytes());
        op14.extend_from_slice(&1_u32.to_be_bytes());
        for v in [1.0_f64, 0.05, -0.02, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5] {
            op14.extend_from_slice(&v.to_be_bytes());
        }
        let m14 = distortion::parse_dng_opcode3_distortion(&op14).expect("WarpRectilinear2");
        assert_eq!(m14.source, "DNG WarpRectilinear2");

        // 2. Synthetic X-Trans 6x6 CFA demosaicing sanity
        let cfa = rawler::CFA::new("GGRGGBGGRGGBBRGGBRGGRGGBGGRGGBRBGGGR");
        let w = 24_usize;
        let h = 24_usize;
        let raw_f32 = vec![2048.0_f32; w * h];
        let black_at = |_: usize, _: usize, _: usize| 256.0_f32;
        let white_at = |_: usize| 4095.0_f32;
        let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (dw, dh, pix) = decode::demosaic_generic_cfa(
            &raw_f32,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            &black_at,
            &white_at,
            [1.0, 1.0, 1.0, 1.0],
            &id,
        );
        assert_eq!((dw, dh), (24, 24));
        assert!(pix.iter().all(|p| p[0] > 0.4 && p[1] > 0.4 && p[2] > 0.4));
    }

    #[test]
    fn round11_hybrid_spectral_upsampling_smooth_across_purple_and_wide_gamut() {
        use crate::spectral::{
            mul_mat3, rec2020_to_spectrum, spectrum_to_rec2020, SRGB_TO_REC2020,
        };

        // 1. Wide gamut (sRGB, Rec.2020, HDR) non-negative & accurate roundtrip
        let srgb_samples: &[[f32; 3]] = &[
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.5, 0.5, 0.5],
            [1.0, 1.0, 1.0],
        ];
        for &c_srgb in srgb_samples {
            let rec = mul_mat3(&SRGB_TO_REC2020, c_srgb);
            let spec = rec2020_to_spectrum(rec);
            assert!(spec.iter().all(|&v| v >= 0.0 && v.is_finite()));
            let back = spectrum_to_rec2020(&spec);
            for ch in 0..3 {
                assert!(
                    (back[ch] - rec[ch]).abs() < 0.015,
                    "sRGB sample {:?} ch={} err: got {} want {}",
                    c_srgb,
                    ch,
                    back[ch],
                    rec[ch]
                );
            }
        }
        for rec in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [3.2, 0.4, 2.8]] {
            let spec = rec2020_to_spectrum(rec);
            assert!(spec.iter().all(|&v| v >= 0.0 && v.is_finite()));
            let back = spectrum_to_rec2020(&spec);
            let max_err = (back[0] - rec[0])
                .abs()
                .max((back[1] - rec[1]).abs())
                .max((back[2] - rec[2]).abs());
            assert!(max_err < 0.04, "Rec.2020 {:?} max_err={max_err}", rec);
        }

        // 2. Blue (0,0,1) -> Magenta (1,0,1) -> Red (1,0,0) path must have zero discontinuity
        let srgb_to_lin = |v: f32| -> f32 {
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        let layers = schema::default_neutral_layers();
        let responses: Vec<[f32; spectral::NUM_BANDS]> = layers
            .iter()
            .filter_map(|l| match &l.kind {
                schema::LayerKind::Chromogenic(ch) => {
                    Some(spectral::evaluate_sources_response(&ch.sources))
                }
                _ => None,
            })
            .collect();
        assert_eq!(responses.len(), 3);

        let mut energies = Vec::new();
        for step in 0..=100 {
            let srgb = if step <= 50 {
                [step as f32 / 50.0, 0.0, 1.0]
            } else {
                [1.0, 0.0, 1.0 - (step - 50) as f32 / 50.0]
            };
            let lin = [srgb_to_lin(srgb[0]), 0.0, srgb_to_lin(srgb[2])];
            let rec = mul_mat3(&SRGB_TO_REC2020, lin);
            let mut beam = rec2020_to_spectrum(rec);
            let mut e = [0.0_f32; 3];
            for (li, resp) in responses.iter().enumerate() {
                for b in 0..spectral::NUM_BANDS {
                    let ab = beam[b] * resp[b] * 0.45;
                    beam[b] = (beam[b] - ab).max(0.0);
                    e[li] += ab;
                }
            }
            energies.push(e);
        }
        for i in 1..energies.len() {
            for ch in 0..3 {
                let d1 = (energies[i][ch] - energies[i - 1][ch]).abs();
                assert!(
                    d1 < 0.06,
                    "Discontinuity at step {i} ch={ch}: prev={} cur={} d1={d1}",
                    energies[i - 1][ch],
                    energies[i][ch]
                );
            }
        }

        // 3. Round 16: Continuous wavelength sweep (475..590nm) must be smooth without 3-brick grey dips
        // or 12.9nm band aliasing oscillations.
        let mut prev_e_w = -1.0_f32;
        let mut prev_g_cap = -1.0_f32;
        let white_spec = rec2020_to_spectrum(mul_mat3(&SRGB_TO_REC2020, [1.0, 1.0, 1.0]));
        let green_spec = rec2020_to_spectrum(mul_mat3(&SRGB_TO_REC2020, [0.0, 1.0, 0.0]));
        for step in 0..=44 {
            let nm = 475.0 + step as f32 * 2.5;
            let resp = spectral::evaluate_sources_response(&[WavelengthSource {
                wavelength_nm: nm,
                tolerance_nm: 25.0,
                softness: 0.25, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
            }]);
            let e_w: f32 = (0..spectral::NUM_BANDS).map(|b| white_spec[b] * resp[b]).sum();
            let e_g: f32 = (0..spectral::NUM_BANDS).map(|b| green_spec[b] * resp[b]).sum();
            if prev_e_w >= 0.0 {
                assert!(
                    (e_w - prev_e_w).abs() < 0.03,
                    "ref_energy oscillation at {nm}nm: {prev_e_w} -> {e_w}"
                );
                assert!(
                    (e_g - prev_g_cap).abs() < 0.035,
                    "green capture cliff at {nm}nm: {prev_g_cap} -> {e_g}"
                );
            }
            prev_e_w = e_w;
            prev_g_cap = e_g;
        }
    }

    #[test]
    fn round13_pixel_binning_denoises_raw_and_renders_visual_diag() {
        // 1. Synthetic noisy RAW linear Rec.2020 test -> bin 2x2, 3x3, 4x4 reduce variance strongly while keeping crisp step edge
        let sw = 96_u32;
        let sh = 96_u32;
        let mut noisy = Vec::with_capacity((sw * sh) as usize);
        for y in 0..sh {
            for x in 0..sw {
                let base = if x < sw / 2 { 0.12_f32 } else { 0.65_f32 };
                let h = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263))
                    .wrapping_mul(1274126177)
                    >> 16)
                    & 0xFF;
                let n = (h as f32 / 255.0 - 0.5) * 0.09;
                let v = (base + n).max(0.0);
                noisy.push([v, v, v]);
            }
        }
        let variance_left = |buf: &[[f32; 3]], bw: u32, bh: u32| -> f32 {
            let mut vals = Vec::new();
            let x_end = (bw / 2).saturating_sub(2).max(2);
            for y in 2..bh.saturating_sub(2) {
                for x in 2..x_end {
                    let p = buf[(y * bw + x) as usize];
                    vals.push(0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]);
                }
            }
            let mean = vals.iter().sum::<f32>() / vals.len().max(1) as f32;
            vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / vals.len().max(1) as f32
        };

        let v1 = variance_left(&noisy, sw, sh);
        let (w2, h2, b2) = decode::bin_linear_rec2020_robust(&noisy, sw, sh, 2);
        let (w3, h3, b3) = decode::bin_linear_rec2020_robust(&noisy, sw, sh, 3);
        let (w4, h4, b4) = decode::bin_linear_rec2020_robust(&noisy, sw, sh, 4);
        assert_eq!((w2, h2), (48, 48));
        assert_eq!((w3, h3), (32, 32));
        assert_eq!((w4, h4), (24, 24));
        let v2 = variance_left(&b2, w2, h2);
        let v3 = variance_left(&b3, w3, h3);
        let v4 = variance_left(&b4, w4, h4);
        assert!(v2 < v1 * 0.45, "2x2 variance didn't drop enough: v1={v1}, v2={v2}");
        assert!(v3 < v2 * 0.70, "3x3 variance didn't drop enough: v2={v2}, v3={v3}");
        assert!(v4 < v3 * 0.75, "4x4 variance didn't drop enough: v3={v3}, v4={v4}");
        // Sharp vertical edge at x = w4/2 preserved
        let left_e = b4[((h4 / 2) * w4 + (w4 / 2 - 2)) as usize][0];
        let right_e = b4[((h4 / 2) * w4 + (w4 / 2 + 1)) as usize][0];
        assert!(right_e - left_e > 0.45, "edge smeared across step: {left_e} -> {right_e}");

        // 2. Optional real RAW multi-point test across PHOTON_TEST_RAW_DIR (bin=1,2,3,4)
        let mut raw_samples: Vec<std::path::PathBuf> = std::env::var_os("PHOTON_TEST_RAW_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_dir())
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.extension()
                    .and_then(|s| s.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("arw") || ext.eq_ignore_ascii_case("dng"))
                    .unwrap_or(false)
            })
            .collect();
        raw_samples.sort();
        raw_samples.truncate(3);

        let rec_to_srgb_byte = |rec: [f32; 3], gain: f32| -> [u8; 3] {
            let s = [
                (1.660491 * rec[0] - 0.587641 * rec[1] - 0.072850 * rec[2]).max(0.0) * gain,
                (-0.124551 * rec[0] + 1.132900 * rec[1] - 0.008349 * rec[2]).max(0.0) * gain,
                (-0.018151 * rec[0] - 0.100579 * rec[1] + 1.118730 * rec[2]).max(0.0) * gain,
            ];
            let mut out = [0_u8; 3];
            for c in 0..3 {
                // Smooth filmic rolloff above 1.0 so deep shadows pushed +5.5 EV show noise clearly without hard clip
                let v = s[c] / (1.0 + 0.35 * s[c]);
                let vc = v.clamp(0.0, 1.0);
                let oetf = if vc <= 0.0031308 {
                    12.92 * vc
                } else {
                    1.055 * vc.powf(1.0 / 2.4) - 0.055
                };
                out[c] = (oetf * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            out
        };

        let patch_noise_stats =
            |img: &decode::DecodedImage, bin: u32, rx0: f32, ry0: f32, rx1: f32, ry1: f32| -> (f32, f32, f32) {
                let step = (4 / bin.max(1)).clamp(1, 4);
                let x0 = ((img.width as f32 * rx0) as u32).clamp(step, img.width.saturating_sub(step * 2));
                let x1 = ((img.width as f32 * rx1) as u32).clamp(x0 + step, img.width.saturating_sub(step));
                let y0 = ((img.height as f32 * ry0) as u32).clamp(step, img.height.saturating_sub(step * 2));
                let y1 = ((img.height as f32 * ry1) as u32).clamp(y0 + step, img.height.saturating_sub(step));
                let mut l2 = 0.0_f64;
                let mut rg2 = 0.0_f64;
                let mut bg2 = 0.0_f64;
                let mut n = 0_usize;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let c = img.linear_rec2020[(y * img.width + x) as usize];
                        let xp = img.linear_rec2020[(y * img.width + x + step) as usize];
                        let xm = img.linear_rec2020[(y * img.width + x - step) as usize];
                        let lc = 0.2627 * c[0] + 0.6780 * c[1] + 0.0593 * c[2];
                        let lxp = 0.2627 * xp[0] + 0.6780 * xp[1] + 0.0593 * xp[2];
                        let lxm = 0.2627 * xm[0] + 0.6780 * xm[1] + 0.0593 * xm[2];
                        let dl = (lxp - 2.0 * lc + lxm) as f64;
                        let drg = ((xp[0] - xp[1]) - 2.0 * (c[0] - c[1]) + (xm[0] - xm[1])) as f64;
                        let dbg = ((xp[2] - xp[1]) - 2.0 * (c[2] - c[1]) + (xm[2] - xm[1])) as f64;
                        l2 += dl * dl / 6.0;
                        rg2 += drg * drg / 6.0;
                        bg2 += dbg * dbg / 6.0;
                        n += 1;
                    }
                }
                let d = n.max(1) as f64;
                ((l2 / d) as f32, (rg2 / d) as f32, (bg2 / d) as f32)
            };

        // Helper: find darkest flat 8%x8% cell & highest-contrast 8%x8% edge cell on a DecodedImage
        let locate_darkest_flat_and_edge = |img: &decode::DecodedImage| -> ((f32, f32), (f32, f32)) {
            let mut best_dark = (f32::MAX, 0.1_f32, 0.1_f32);
            let mut best_edge = (0.0_f32, 0.5_f32, 0.5_f32);
            for gy in 1..10 {
                for gx in 1..10 {
                    let rx = gx as f32 * 0.09;
                    let ry = gy as f32 * 0.09;
                    let x0 = (img.width as f32 * rx) as u32;
                    let x1 = (img.width as f32 * (rx + 0.06)) as u32;
                    let y0 = (img.height as f32 * ry) as u32;
                    let y1 = (img.height as f32 * (ry + 0.06)) as u32;
                    let mut sum = 0.0_f32;
                    let mut sum2 = 0.0_f32;
                    let mut cnt = 0_usize;
                    for y in (y0..y1).step_by(2) {
                        for x in (x0..x1).step_by(2) {
                            let p = img.linear_rec2020[(y * img.width + x) as usize];
                            let l = 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2];
                            sum += l;
                            sum2 += l * l;
                            cnt += 1;
                        }
                    }
                    let mean = sum / cnt.max(1) as f32;
                    let var = (sum2 / cnt.max(1) as f32 - mean * mean).max(0.0);
                    let score_dark = mean + var.sqrt() * 2.0;
                    if score_dark < best_dark.0 {
                        best_dark = (score_dark, rx, ry);
                    }
                    if var > best_edge.0 && mean > 0.01 {
                        best_edge = (var, rx, ry);
                    }
                }
            }
            ((best_dark.1, best_dark.2), (best_edge.1, best_edge.2))
        };

        if let Some(first_raw) = raw_samples.first() {
            let s1 = decode::decode_image_file_with_binning(first_raw, None, 1).expect("s1");
            let s2 = decode::decode_image_file_with_binning(first_raw, None, 2).expect("s2");
            let s3 = decode::decode_image_file_with_binning(first_raw, None, 3).expect("s3");
            let s4 = decode::decode_image_file_with_binning(first_raw, None, 4).expect("s4");

            assert_eq!((s2.width, s2.height), (s1.width / 2, s1.height / 2));
            assert_eq!((s3.width, s3.height), (s1.width / 3, s1.height / 3));
            assert_eq!((s4.width, s4.height), (s1.width / 4, s1.height / 4));

            let ((dk_x, dk_y), (ed_x, ed_y)) = locate_darkest_flat_and_edge(&s1);
            let st1 = patch_noise_stats(&s1, 1, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            let st2 = patch_noise_stats(&s2, 2, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            let st3 = patch_noise_stats(&s3, 3, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            let st4 = patch_noise_stats(&s4, 4, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            println!(
                "[RAW #1 dark ({:.2},{:.2}) +5.5EV] luma: 1x={:.3e} 2x={:.3e} 3x={:.3e} 4x={:.3e} | rg: 1x={:.3e} 2x={:.3e} 3x={:.3e} 4x={:.3e} | bg: 1x={:.3e} 2x={:.3e} 3x={:.3e} 4x={:.3e}",
                dk_x, dk_y,
                st1.0, st2.0, st3.0, st4.0,
                st1.1, st2.1, st3.1, st4.1,
                st1.2, st2.2, st3.2, st4.2,
            );

            struct SampleSpec<'a> {
                imgs: [&'a decode::DecodedImage; 4],
                rx: f32,
                ry: f32,
                span: f32,
                gain: f32,
                label: &'static str,
            }

            let mut specs = vec![
                SampleSpec {
                    imgs: [&s1, &s2, &s3, &s4],
                    rx: dk_x,
                    ry: dk_y,
                    span: 0.08,
                    gain: 45.2,
                    label: "raw_dark_+5.5EV",
                },
                SampleSpec {
                    imgs: [&s1, &s2, &s3, &s4],
                    rx: ed_x,
                    ry: ed_y,
                    span: 0.09,
                    gain: 8.0,
                    label: "raw_edge_+3.0EV",
                },
            ];

            let extra_sets: Vec<[decode::DecodedImage; 4]> = raw_samples
                .iter()
                .skip(1)
                .map(|p| {
                    [
                        decode::decode_image_file_with_binning(p, None, 1).expect("ex1"),
                        decode::decode_image_file_with_binning(p, None, 2).expect("ex2"),
                        decode::decode_image_file_with_binning(p, None, 3).expect("ex3"),
                        decode::decode_image_file_with_binning(p, None, 4).expect("ex4"),
                    ]
                })
                .collect();
            for ex in &extra_sets {
                let (e_dk, _) = locate_darkest_flat_and_edge(&ex[0]);
                specs.push(SampleSpec {
                    imgs: [&ex[0], &ex[1], &ex[2], &ex[3]],
                    rx: 0.44,
                    ry: 0.44,
                    span: 0.11,
                    gain: 2.2,
                    label: "raw_detail",
                });
                specs.push(SampleSpec {
                    imgs: [&ex[0], &ex[1], &ex[2], &ex[3]],
                    rx: e_dk.0,
                    ry: e_dk.1,
                    span: 0.08,
                    gain: 22.6,
                    label: "raw_dark_+4.5EV",
                });
            }

            if let Some(diag_dir) = std::env::var_os("PHOTON_DIAG_DIR")
                .map(std::path::PathBuf::from)
                .filter(|p| p.exists())
            {
                let tile = 300_usize;
                let gap = 4_usize;
                let cols = 4_usize;
                let rows = specs.len();
                let cw = cols * tile + (cols - 1) * gap;
                let ch = rows * tile + (rows - 1) * gap;
                let mut canvas = vec![24_u8; cw * ch * 3];

                for (row, sp) in specs.iter().enumerate() {
                    let _ = sp.label;
                    for (col, img) in sp.imgs.iter().enumerate() {
                        let ox = col * (tile + gap);
                        let oy = row * (tile + gap);
                        for ty in 0..tile {
                            let sy = ((sp.ry + (ty as f32 / tile as f32) * sp.span) * img.height as f32)
                                .floor()
                                .clamp(0.0, (img.height - 1) as f32) as usize;
                            for tx in 0..tile {
                                let sx = ((sp.rx + (tx as f32 / tile as f32) * sp.span) * img.width as f32)
                                    .floor()
                                    .clamp(0.0, (img.width - 1) as f32) as usize;
                                let rgb = rec_to_srgb_byte(
                                    img.linear_rec2020[sy * img.width as usize + sx],
                                    sp.gain,
                                );
                                let dst = ((oy + ty) * cw + (ox + tx)) * 3;
                                canvas[dst] = rgb[0];
                                canvas[dst + 1] = rgb[1];
                                canvas[dst + 2] = rgb[2];
                            }
                        }
                    }
                }

                let _ = image::save_buffer(
                    diag_dir.join("diag_binning_multipoint.png"),
                    &canvas,
                    cw as u32,
                    ch as u32,
                    image::ColorType::Rgb8,
                );
            }

            // Quantitative assertions AFTER optional visual mosaic save:
            assert!(
                st2.1 < st1.1 * 0.75 && st2.2 < st1.2 * 0.75,
                "2x2 chroma noise reduction insufficient: rg {:.3e}->{:.3e}, bg {:.3e}->{:.3e}",
                st1.1, st2.1, st1.2, st2.2
            );
            assert!(
                st4.0 < st2.0 && st4.1 <= st2.1 && st4.2 <= st2.2,
                "4x4 noise should improve over 2x2: luma {:.3e}->{:.3e}, rg {:.3e}->{:.3e}, bg {:.3e}->{:.3e}",
                st2.0, st4.0, st2.1, st4.1, st2.2, st4.2
            );
        }
    }

    #[test]
    fn optional_inspect_raw_high_mp_dimensions() {
        let Some(raw_dir) = std::env::var_os("PHOTON_TEST_RAW_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_dir())
        else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(raw_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let is_raw_ext = p
                .extension()
                .and_then(|s| s.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("arw") || ext.eq_ignore_ascii_case("dng"))
                .unwrap_or(false);
            if !is_raw_ext {
                continue;
            }
            let t0 = std::time::Instant::now();
            let meta = inspect_image_metadata(&p)
                .unwrap_or_else(|e| panic!("inspect_image_metadata failed for {}: {e}", p.display()));
            let elapsed_ms = t0.elapsed().as_millis();
            let px = (meta.width as u64) * (meta.height as u64);
            println!(
                "[inspect] {}: {}x{} ({:.2} MP, raw={}) in {}ms",
                p.file_name().and_then(|n| n.to_str()).unwrap_or("raw"),
                meta.width,
                meta.height,
                px as f64 / 1_000_000.0,
                meta.is_raw,
                elapsed_ms
            );
            assert!(meta.is_raw);
            assert!(meta.width > 0 && meta.height > 0);
        }
    }

    #[test]
    fn sensitivity_curve_modulates_response_without_altering_base_ref() {
        let base_src = WavelengthSource {
            wavelength_nm: 540.0,
            tolerance_nm: 80.0,
            softness: 0.3,
            tolerance_left_nm: None,
            tolerance_right_nm: None,
            sensitivity_curve: None,
        };
        let flat_src = WavelengthSource {
            sensitivity_curve: Some(Curve1D {
                points: vec![
                    CurvePoint { x: 0.0, y: 1.0 },
                    CurvePoint { x: 1.0, y: 1.0 },
                ],
            }),
            ..base_src.clone()
        };
        let boost_src = WavelengthSource {
            sensitivity_curve: Some(Curve1D {
                points: vec![
                    CurvePoint { x: 0.0, y: 2.0 },
                    CurvePoint { x: 1.0, y: 2.0 },
                ],
            }),
            ..base_src.clone()
        };
        let zero_src = WavelengthSource {
            sensitivity_curve: Some(Curve1D {
                points: vec![
                    CurvePoint { x: 0.0, y: 0.0 },
                    CurvePoint { x: 1.0, y: 0.0 },
                ],
            }),
            ..base_src.clone()
        };

        let tilted_src = WavelengthSource {
            sensitivity_curve: Some(Curve1D {
                points: vec![
                    CurvePoint { x: 0.0, y: 0.4 },
                    CurvePoint { x: 1.0, y: 1.8 },
                ],
            }),
            ..base_src.clone()
        };

        let r_base = spectral::evaluate_sources_base_response(&[base_src.clone()]);
        let r_flat = spectral::evaluate_sources_response(&[flat_src]);
        let r_boost = spectral::evaluate_sources_response(&[boost_src.clone()]);
        let r_boost_base = spectral::evaluate_sources_base_response(&[boost_src]);
        let r_tilted = spectral::evaluate_sources_response(&[tilted_src]);
        let r_zero = spectral::evaluate_sources_response(&[zero_src]);

        let d65 = &spectral::spectral_basis().d65;
        let e_base: f32 = (0..NUM_BANDS).map(|b| d65[b] * r_base[b]).sum();
        let e_boost: f32 = (0..NUM_BANDS).map(|b| d65[b] * r_boost[b]).sum();
        let e_tilted: f32 = (0..NUM_BANDS).map(|b| d65[b] * r_tilted[b]).sum();

        // 1:1 D65 energy conservation: uniform boost & tilted curves both preserve neutral grey energy.
        assert!((e_boost - e_base).abs() < 1e-4, "e_boost={e_boost} e_base={e_base}");
        assert!((e_tilted - e_base).abs() < 1e-4, "e_tilted={e_tilted} e_base={e_base}");

        for b in 0..NUM_BANDS {
            assert!((r_flat[b] - r_base[b]).abs() < 1e-5);
            assert!((r_boost[b] - r_base[b]).abs() < 1e-4);
            assert!((r_boost_base[b] - r_base[b]).abs() < 1e-6);
            assert!(r_zero[b].abs() < 1e-6);
        }
        // Tilted curve redistributes energy toward longer wavelengths while conserving total energy.
        let mut short_ratio_sum = 0.0_f32;
        let mut long_ratio_sum = 0.0_f32;
        for b in 0..NUM_BANDS {
            let nm = spectral::band_wavelength(b);
            if r_base[b] > 0.2 {
                if nm < 540.0 {
                    short_ratio_sum += r_tilted[b] / r_base[b];
                } else if nm > 540.0 {
                    long_ratio_sum += r_tilted[b] / r_base[b];
                }
            }
        }
        assert!(long_ratio_sum > short_ratio_sum * 1.3);
    }

    #[test]
    fn round55_pixel_binning_eliminates_hv_grid_bayer_parity_and_preview_aliasing() {
        // 1. Bayer RGGB 2x2 / 3x3 / 4x4 flat-field parity & zero-bias shadow noise test
        let cfa = rawler::CFA::new("RGGB");
        let w = 96_usize;
        let h = 96_usize;
        let black = [512.0_f32; 4];
        let white = [4095.0_f32; 4];
        let wb = [2.1_f32, 1.0, 1.65, 1.0];
        let ident = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        // Flat neutral gray scene (camera RGB = [0.25, 0.25, 0.25] after WB)
        let mut flat_raw = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = cfa.color_at(y, x).min(2);
                let norm = 0.25 / wb[c];
                flat_raw[y * w + x] = black[0] + norm * (white[0] - black[0]);
            }
        }
        for bin in [2_usize, 3, 4] {
            let (ow, oh, out) = decode::demosaic_bayer_binned_robust(
                &flat_raw, w, h, 0, 0, w, h, &cfa, black, white, wb, &ident, bin,
            );
            assert_eq!((ow as usize, oh as usize), (w / bin, h / bin));
            let mut even_sum = 0.0_f32;
            let mut odd_sum = 0.0_f32;
            let mut even_cnt = 0_usize;
            let mut odd_cnt = 0_usize;
            for oy in 2..(oh as usize - 2) {
                for ox in 2..(ow as usize - 2) {
                    let px = out[oy * ow as usize + ox];
                    for ch in 0..3 {
                        assert!(
                            (px[ch] - 0.25).abs() < 1e-4,
                            "bin={bin} flat-field drift at ({ox},{oy}) ch={ch}: {}",
                            px[ch]
                        );
                    }
                    if (ox + oy) % 2 == 0 {
                        even_sum += px[0] + px[1] + px[2];
                        even_cnt += 1;
                    } else {
                        odd_sum += px[0] + px[1] + px[2];
                        odd_cnt += 1;
                    }
                }
            }
            let parity_diff = (even_sum / even_cnt as f32 - odd_sum / odd_cnt as f32).abs();
            assert!(
                parity_diff < 1e-5,
                "bin={bin} odd/even Bayer checkerboard parity diff too high: {parity_diff}"
            );
        }

        // 2. Dark shadow with bipolar zero-mean readout noise: no purple bias, strong denoising
        let mut dark_raw = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = cfa.color_at(y, x).min(2);
                let base_norm = 0.015 / wb[c];
                let hval = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263))
                    .wrapping_mul(1274126177)
                    >> 16)
                    & 0xFF;
                let signed_noise = (hval as f32 / 255.0 - 0.5) * 90.0; // +/- 45 ADU around black
                dark_raw[y * w + x] = black[0] + base_norm * (white[0] - black[0]) + signed_noise;
            }
        }
        let (ow3, oh3, dark_b3) = decode::demosaic_bayer_binned_robust(
            &dark_raw, w, h, 0, 0, w, h, &cfa, black, white, wb, &ident, 3,
        );
        let mut mean_rgb = [0.0_f32; 3];
        let mut cnt = 0.0_f32;
        for oy in 2..(oh3 as usize - 2) {
            for ox in 2..(ow3 as usize - 2) {
                let px = dark_b3[oy * ow3 as usize + ox];
                mean_rgb[0] += px[0];
                mean_rgb[1] += px[1];
                mean_rgb[2] += px[2];
                cnt += 1.0;
            }
        }
        for ch in 0..3 {
            mean_rgb[ch] /= cnt;
            assert!(
                (mean_rgb[ch] - 0.015).abs() < 0.004,
                "dark shadow bias on ch={ch}: got {} expected ~0.015",
                mean_rgb[ch]
            );
        }

        // 3. Linear binning diagonal edge: isotropic symmetry & smooth monotonic transition (no grid flips)
        let diag_n = 96_u32;
        let mut diag_img = Vec::with_capacity((diag_n * diag_n) as usize);
        for y in 0..diag_n {
            for x in 0..diag_n {
                let v = if x + y < diag_n { 0.15_f32 } else { 0.75_f32 };
                diag_img.push([v, v, v]);
            }
        }
        for bin in [2_u32, 3, 4] {
            let (bw, bh, binned) = decode::bin_linear_rec2020_robust(&diag_img, diag_n, diag_n, bin);
            assert_eq!((bw, bh), (diag_n / bin, diag_n / bin));
            // Exact transpose symmetry confirms zero H/V directional bias
            for y in 0..bh {
                for x in 0..bw {
                    let a = binned[(y * bw + x) as usize][1];
                    let b = binned[(x * bw + y) as usize][1];
                    assert!(
                        (a - b).abs() < 1e-5,
                        "bin={bin} broke H/V symmetry at ({x},{y}): {a} vs {b}"
                    );
                }
            }
        }

        // 4. Non-integer preview downscale (128 -> 73) on high-freq checkerboard: anti-aliased & energy-preserving
        let cw = 128_u32;
        let ch = 128_u32;
        let mut checker = Vec::with_capacity((cw * ch) as usize);
        for y in 0..ch {
            for x in 0..cw {
                let v = if (x + y) % 2 == 0 { 0.10_f32 } else { 0.90_f32 };
                checker.push([v, v, v]);
            }
        }
        let resized = decode::resize_linear_bilinear_pub(&checker, cw, ch, 73, 73);
        let mut r_sum = 0.0_f32;
        let mut r_max_dev = 0.0_f32;
        let mut r_cnt = 0_usize;
        for y in 4..69 {
            for x in 4..69 {
                let v = resized[y * 73 + x][1];
                r_sum += v;
                r_max_dev = r_max_dev.max((v - 0.50).abs());
                r_cnt += 1;
            }
        }
        let r_mean = r_sum / r_cnt as f32;
        assert!(
            (r_mean - 0.50).abs() < 0.01,
            "preview resampler energy drift: {r_mean}"
        );
        assert!(
            r_max_dev < 0.08,
            "preview resampler aliased checkerboard into H/V grid ripple: max_dev={r_max_dev}"
        );
    }

    #[test]
    fn round56_hdr_merge_aligns_recovers_highlights_denoises_shadows_and_drops_bad_frames() {
        use hdr_merge::{merge_bayer_burst_in_memory, RawBurstFrame};

        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let dyn_r = white[0] - black[0];

        // Synthetic HDR scene:
        // - Left dark region: 0.02 linear
        // - Mid textured pattern: 0.12..0.42 linear (provides rich alignment texture)
        // - Top-right bright highlight: 5.5 linear (+2.46 EV above 0-EV clipping!)
        let scene_at = |y: usize, x: usize| -> f32 {
            if y < 32 && x >= 96 {
                5.5_f32
            } else if x < 40 && y >= 40 {
                0.02_f32
            } else {
                let wave = (((x as f32 * 0.25).sin() * (y as f32 * 0.21).cos()) * 0.14 + 0.26)
                    .clamp(0.05, 0.50);
                wave
            }
        };

        let make_frame = |ev_mult: f32, shift_y: isize, shift_x: isize, noise_amp: f32, seed: usize| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sy = (y as isize - shift_y).clamp(0, (h - 1) as isize) as usize;
                    let sx = (x as isize - shift_x).clamp(0, (w - 1) as isize) as usize;
                    let hval = ((x.wrapping_mul(374761393)
                        ^ y.wrapping_mul(668265263)
                        ^ seed.wrapping_mul(2246822519))
                    .wrapping_mul(1274126177)
                        >> 16)
                        & 0xFF;
                    let n = (hval as f32 / 255.0 - 0.5) * noise_amp;
                    let sig = (scene_at(sy, sx) * ev_mult + n).clamp(-0.02, 1.0);
                    data[y * w + x] = (black[0] + sig * dyn_r).clamp(0.0, 1023.0);
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: ev_mult,
            }
        };

        // 4-frame burst: 2 ZSL 0-EV frames + 1 underexposed (-3 EV = 0.125x) + 1 overexposed (+3 EV = 8.0x)
        // Include small Bayer-even handheld shifts (±4 full px)
        let f0 = make_frame(1.0, 0, 0, 0.04, 1);
        let f1 = make_frame(1.0, 4, -2, 0.04, 2);
        let f_under = make_frame(0.125, -2, 4, 0.008, 3);
        let f_over = make_frame(8.0, 2, 2, 0.04, 4);

        let res = merge_bayer_burst_in_memory(&[f0.clone(), f1, f_under, f_over], 3.0);
        assert_eq!(res.merged_frames, 4, "all 4 aligned frames should merge");
        assert_eq!(res.dropped_frames, 0);
        assert!(res.headroom_stops >= 2.4 && res.headroom_stops <= 3.1, "expected tight headroom around +2.46 EV highlight peak, got {}", res.headroom_stops);

        // Verify highlight recovery in top-right (0-EV clipped at 1.0, merged recovers ~5.5!)
        let mut hi_sum = 0.0_f32;
        let mut hi_cnt = 0_usize;
        for y in 6..26 {
            for x in 102..122 {
                hi_sum += res.linear_bayer[y * w + x];
                hi_cnt += 1;
            }
        }
        let hi_mean = hi_sum / hi_cnt as f32;
        assert!(hi_mean > 4.5 && hi_mean < 6.5, "highlight not recovered: {hi_mean}");

        // Verify shadow denoising in bottom-left vs single reference frame
        let shadow_var = |buf: &[f32], is_raw_adu: bool| -> f32 {
            let mut vals = Vec::new();
            for y in 48..120 {
                for x in 8..34 {
                    let v = if is_raw_adu {
                        (buf[y * w + x] - black[0]) / dyn_r
                    } else {
                        buf[y * w + x]
                    };
                    vals.push(v);
                }
            }
            let mean = vals.iter().sum::<f32>() / vals.len() as f32;
            vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / vals.len() as f32
        };
        let v_ref = shadow_var(&f0.data, true);
        let v_merged = shadow_var(&res.linear_bayer, false);
        assert!(
            v_merged < v_ref * 0.25,
            "shadow variance should drop strongly with +3EV frame: ref={v_ref}, merged={v_merged}"
        );

        // Verify unalignable/garbage frame is dropped instead of corrupting the merge
        let mut garbage_data = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = if ((x / 7) + (y / 5)) % 2 == 0 { 0.88 } else { 0.02 };
                garbage_data[y * w + x] = black[0] + v * dyn_r;
            }
        }
        let bad_frame = RawBurstFrame {
            width: w,
            height: h,
            data: garbage_data,
            black,
            white,
            exposure_product: 1.0,
        };
        let res_drop = merge_bayer_burst_in_memory(&[f0, bad_frame], 3.0);
        assert_eq!(res_drop.merged_frames, 1, "unalignable frame must be dropped");
        assert_eq!(res_drop.dropped_frames, 1);
    }

    #[test]
    fn round57_hdr_merge_6ev_noisy_bracket_and_tiled_dng_patch() {
        use hdr_merge::{merge_bayer_burst_in_memory, RawBurstFrame};

        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = white[0] - black[0];

        // True linear scene: dark shadow (0.015), textured midtones (0.20..0.55), +5.5 EV highlight (45.0)
        let mut scene = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut v = 0.25 + 0.15 * ((x as f32 * 0.18).sin() * (y as f32 * 0.16).cos());
                if y < 32 && x < 48 {
                    v = 45.0; // +5.5 EV highlight
                } else if y >= 96 && x >= 80 {
                    v = 0.008; // deep shadow (-7 EV)
                }
                scene[y * w + x] = v;
            }
        }

        let make_frame = |exp_prod: f32, dy: isize, dx: isize, noise_adu: f32, seed: u32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            let mut rng = seed.wrapping_add(0x9e37_79b9);
            for y in 0..h {
                for x in 0..w {
                    let sy = (y as isize - dy).clamp(0, h as isize - 1) as usize;
                    let sx = (x as isize - dx).clamp(0, w as isize - 1) as usize;
                    rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                    let u = ((rng >> 8) as f32 / ((1u32 << 24) as f32)) - 0.5;
                    let lin = (scene[sy * w + sx] * exp_prod).clamp(0.0, 1.0);
                    let adu = (black[0] + lin * span + u * 2.0 * noise_adu).clamp(0.0, white[0]);
                    data[y * w + x] = adu;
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

        // 4-frame ±6 EV burst with realistic mobile sensor read noise + handheld shift
        let f_ref = make_frame(1.0, 0, 0, 14.0, 1);
        let f_zsl = make_frame(1.0, 2, -2, 14.0, 2);
        let f_under6 = make_frame(1.0 / 64.0, -2, 2, 6.0, 3); // -6 EV with noise
        let f_over6 = make_frame(64.0, 2, 2, 14.0, 4);        // +6 EV (midtones saturated!)

        let merged = merge_bayer_burst_in_memory(&[f_ref, f_zsl, f_under6, f_over6], 6.0);
        assert_eq!(merged.merged_frames, 4, "±6 EV noisy burst must align all 4 frames without false drops");
        assert_eq!(merged.dropped_frames, 0);
        assert!(merged.headroom_stops >= 5.5, "expected ~6 stops headroom, got {}", merged.headroom_stops);

        // Verify +5.5 EV highlight was recovered from -6 EV frame
        let mut hi_sum = 0.0_f32;
        let mut hi_cnt = 0_usize;
        for y in 4..28 {
            for x in 4..44 {
                hi_sum += merged.linear_bayer[y * w + x];
                hi_cnt += 1;
            }
        }
        let hi_mean = hi_sum / hi_cnt as f32;
        assert!(hi_mean > 35.0, "expected recovered +5.5 EV highlight ~45.0, got {hi_mean}");
    }

    #[test]
    fn round58_hdr_merge_preserves_fine_texture_under_1px_misalignment_while_denoising() {
        // Synthetic Bayer scene with two regions:
        // - Left half: flat midtone (0.25) with zero-mean random noise across 4 frames (should denoise cleanly)
        // - Right half: crisp high-frequency 1-Bayer-cell stripes (0.18 / 0.34) where alternative frames
        //   have a sub-tile 1-Bayer-cell (2 sensor px) opposite-phase local shift (simulating fine texture
        //   misalignment / foliage motion) — Wiener DCT shrinkage must preserve >=90% texture contrast!
        let w = 128_usize;
        let h = 96_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let denom = 1023.0 - 64.0;

        let make_frame = |seed: u64, stripe_phase: usize, ev_scale: f32| -> hdr_merge::RawBurstFrame {
            let mut rng = seed;
            let mut next_noise = || -> f32 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)).clamp(1e-6, 1.0);
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (rng >> 33) as f32 / (u32::MAX as f32 / 2.0);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * 0.014
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let base = if x < w / 2 {
                        0.25_f32
                    } else {
                        // Fine high-frequency vertical stripes inside each Bayer sub-channel
                        let bx = x / 2;
                        if (bx + stripe_phase) % 2 == 0 {
                            0.34_f32
                        } else {
                            0.18_f32
                        }
                    };
                    let n = next_noise();
                    let raw = (base * ev_scale + n).clamp(0.0, 1.0) * denom + black[0];
                    data[y * w + x] = raw;
                }
            }
            hdr_merge::RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: ev_scale,
            }
        };

        // Reference + 3 frames (one 0-EV, one +1EV, one -1EV) where right-half stripes are shifted by 1 Bayer cell
        let frames = vec![
            make_frame(101, 0, 1.0),
            make_frame(202, 1, 1.0),
            make_frame(303, 1, 2.0),
            make_frame(404, 1, 0.5),
        ];
        let merged = hdr_merge::merge_bayer_burst_in_memory(&frames, 3.0);
        assert!(merged.merged_frames >= 3, "expected >=3 frames merged, got {}", merged.merged_frames);

        // 1. Flat left half: noise variance must drop significantly vs single reference frame
        let mut ref_var = 0.0_f32;
        let mut out_var = 0.0_f32;
        let mut cnt = 0_usize;
        for y in 16..(h - 16) {
            for x in 16..(w / 2 - 16) {
                let rv = (frames[0].data[y * w + x] - black[0]) / denom;
                let ov = merged.linear_bayer[y * w + x];
                ref_var += (rv - 0.25).powi(2);
                out_var += (ov - 0.25).powi(2);
                cnt += 1;
            }
        }
        let ref_std = (ref_var / cnt as f32).sqrt();
        let out_std = (out_var / cnt as f32).sqrt();
        assert!(
            out_std < ref_std * 0.78,
            "expected flat-region noise reduction (out_std={out_std:.5} vs ref_std={ref_std:.5})"
        );

        // 2. Right half fine stripes (phase-inverted in alt frames!): contrast must be preserved >= 85%
        let mut ref_hi = 0.0_f32;
        let mut ref_lo = 0.0_f32;
        let mut out_hi = 0.0_f32;
        let mut out_lo = 0.0_f32;
        let mut hi_n = 0_usize;
        let mut lo_n = 0_usize;
        for y in 16..(h - 16) {
            for x in (w / 2 + 16)..(w - 16) {
                let rv = (frames[0].data[y * w + x] - black[0]) / denom;
                let ov = merged.linear_bayer[y * w + x];
                if (x / 2) % 2 == 0 {
                    ref_hi += rv;
                    out_hi += ov;
                    hi_n += 1;
                } else {
                    ref_lo += rv;
                    out_lo += ov;
                    lo_n += 1;
                }
            }
        }
        let ref_contrast = (ref_hi / hi_n as f32) - (ref_lo / lo_n as f32);
        let out_contrast = (out_hi / hi_n as f32) - (out_lo / lo_n as f32);
        assert!(
            out_contrast >= ref_contrast * 0.85,
            "fine texture was smeared! out_contrast={out_contrast:.4} vs ref_contrast={ref_contrast:.4}"
        );
    }

    #[test]
    fn round59_hdr_merge_night_high_iso_stationary_keeps_all_frames_and_zero_headroom_when_unclipped() {
        // Stationary high-ISO night scene (dark 0.05 mean, heavy noise std=0.035, no clipped highlights).
        // All 4 frames must align cleanly without dropping, noise must drop strongly, and headroom_stops
        // must stay 0.0 so the output DNG is never needlessly darkened.
        let w = 128_usize;
        let h = 96_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let denom = 1023.0 - 64.0;

        let make_night = |seed: u64, ev_scale: f32| -> hdr_merge::RawBurstFrame {
            let mut rng = seed;
            let mut next_g = || -> f32 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u1 = ((rng >> 33) as f32 / (u32::MAX as f32 / 2.0)).clamp(1e-6, 1.0);
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u2 = (rng >> 33) as f32 / (u32::MAX as f32 / 2.0);
                (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * 0.032
            };
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let scene = if x > 32 && x < 96 && y > 24 && y < 72 {
                        0.09_f32
                    } else {
                        0.04_f32
                    };
                    let val = (scene * ev_scale + next_g()).clamp(-0.02, 1.0);
                    data[y * w + x] = (black[0] + val * denom).clamp(0.0, 1023.0);
                }
            }
            hdr_merge::RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: ev_scale,
            }
        };

        let frames = vec![
            make_night(11, 1.0),
            make_night(22, 1.0),
            make_night(33, 0.25), // -2 EV
            make_night(44, 4.0),  // +2 EV
        ];
        let merged = hdr_merge::merge_bayer_burst_in_memory(&frames, 3.0);
        assert_eq!(merged.merged_frames, 4, "all 4 stationary night frames should merge: ratios={:?}", merged.frame_aligned_ratios);
        assert_eq!(merged.dropped_frames, 0);
        assert!(merged.headroom_stops < 0.05, "unclipped night scene should keep headroom_stops=0, got {}", merged.headroom_stops);
        assert!(
            merged.merged_noise_std < merged.ref_noise_std * 0.72,
            "night noise should drop strongly: merged={} vs ref={}",
            merged.merged_noise_std,
            merged.ref_noise_std
        );
    }

    #[test]
    fn round61_hdr_merge_prevents_magenta_highlights_and_outlier_headroom_inflation() {
        use hdr_merge::{merge_bayer_burst_in_memory, RawBurstFrame};

        let w = 128_usize;
        let h = 128_usize;
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = white[0] - black[0];

        // 1. Neutral super-bright lamp in top-right (true sensor G = 10.0, R = B = 5.0 for WB=[2,1,2]):
        //    In -3 EV (0.125x) frame: G = 1.25 -> SATURATES at 1.0, while R = B = 0.625 -> UNSATURATED!
        //    Without sat_floor fix, G fell back to 1.0 while R/B recovered to 5.0 -> PURE MAGENTA!
        let make_lamp_frame = |ev_mult: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sub = (y % 2) * 2 + (x % 2); // 0=R, 1=Gr, 2=Gb, 3=B
                    let is_green = sub == 1 || sub == 2;
                    let true_lin = if y < 32 && x >= 96 {
                        if is_green { 10.0 } else { 5.0 }
                    } else {
                        0.22 + 0.08 * ((x as f32 * 0.2).sin() * (y as f32 * 0.17).cos())
                    };
                    let v = (true_lin * ev_mult).clamp(0.0, 1.0);
                    data[y * w + x] = black[sub] + v * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: ev_mult,
            }
        };

        let merged = merge_bayer_burst_in_memory(
            &[make_lamp_frame(1.0), make_lamp_frame(1.0), make_lamp_frame(0.125), make_lamp_frame(2.0)],
            3.0,
        );
        let r_val = merged.linear_bayer[16 * w + 112];
        let gr_val = merged.linear_bayer[16 * w + 113];
        let gb_val = merged.linear_bayer[17 * w + 112];
        let b_val = merged.linear_bayer[17 * w + 113];
        assert!(
            gr_val >= r_val && gb_val >= b_val && gr_val >= 6.5,
            "Saturated -EV green channel must not fall back below recovered R/B (got R={r_val:.2}, Gr={gr_val:.2}, Gb={gb_val:.2}, B={b_val:.2})"
        );

        // 2. Dark/midtone scene with 2 isolated hot pixels must NOT inflate headroom_stops to +3 EV
        let make_outlier_frame = |ev_mult: f32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let sub = (y % 2) * 2 + (x % 2);
                    let true_lin = if (y == 10 && x == 10) || (y == 20 && x == 20) {
                        6.0
                    } else {
                        0.18 + 0.05 * ((x as f32 * 0.21).sin() * (y as f32 * 0.19).cos())
                    };
                    let v = (true_lin * ev_mult).clamp(0.0, 1.0);
                    data[y * w + x] = black[sub] + v * span;
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: ev_mult,
            }
        };
        let merged_clean = merge_bayer_burst_in_memory(
            &[make_outlier_frame(1.0), make_outlier_frame(1.0), make_outlier_frame(0.125)],
            3.0,
        );
        assert!(
            merged_clean.headroom_stops <= 0.01,
            "Isolated hot pixels must not inflate headroom_stops (got {:.2} EV)",
            merged_clean.headroom_stops
        );
    }

    #[test]
    fn round62_malvar_he_cutler_full_res_preserves_sharp_high_freq_detail() {
        let w = 64_usize;
        let h = 64_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = 1023.0 - 64.0;
        let wb = [1.0_f32; 4];
        let eye = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let cfa = rawler::CFA::new("RGGB");

        // Neutral vertical 1-pixel stripe pattern (high-frequency Nyquist luminance modulation)
        let mut raw_f32 = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let lum = if x % 2 == 0 { 0.25_f32 } else { 0.75_f32 };
                raw_f32[y * w + x] = black[0] + lum * span;
            }
        }

        let (_, _, rgb) = crate::decode::demosaic_bayer_malvar_he_cutler(
            &raw_f32, w, h, 0, 0, w, h, &cfa, black, white, wb, &eye,
        );
        // Measure luminance contrast in the interior: Malvar-He-Cutler must preserve strong 1px contrast
        let mut even_sum = 0.0_f32;
        let mut odd_sum = 0.0_f32;
        let mut cnt = 0_usize;
        for y in 8..(h - 8) {
            for x in 8..(w - 8) {
                let p = rgb[y * w + x];
                let luma = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                if x % 2 == 0 {
                    even_sum += luma;
                } else {
                    odd_sum += luma;
                }
                cnt += 1;
            }
        }
        let even_mean = even_sum / (cnt as f32 * 0.5);
        let odd_mean = odd_sum / (cnt as f32 * 0.5);
        assert!(
            (odd_mean - even_mean) > 0.20,
            "Malvar-He-Cutler must preserve crisp 1px contrast (even={even_mean:.3}, odd={odd_mean:.3})"
        );
    }

    #[test]
    fn round62_hdr_joint_highlight_and_empirical_gain_eliminates_cyan_magenta_rings() {
        use crate::hdr_merge::{merge_bayer_burst_in_memory, RawBurstFrame};

        let w = 128_usize;
        let h = 128_usize;
        let black = [256.0_f32; 4];
        let white = [4095.0_f32; 4];
        let span = 4095.0 - 256.0;
        // Samsung Z Fold 5-like asymmetric sensor sensitivity: G clips first, then R (0.76), then B (0.40)
        let chan_sens = [0.76_f32, 1.0_f32, 1.0_f32, 0.40_f32];

        let make_gradient_frame = |nominal_ev: f32, actual_ev: f32, seed: u32| -> RawBurstFrame {
            let mut data = vec![0.0_f32; w * h];
            let mut state = seed;
            for y in 0..h {
                for x in 0..w {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let u = ((state >> 8) as f32 / ((1u32 << 24) as f32)) - 0.5;
                    let sub = (y % 2) * 2 + (x % 2);
                    // Bottom half: dark shadow (0.0) with symmetric readout noise to verify zero-mean darks;
                    // Top half: smooth radial chandelier highlight gradient 0.25 -> 2.80 EV
                    let base_scene = if y >= 96 {
                        0.0_f32
                    } else {
                        let cx = (x / 2) * 2;
                        let cy = (y / 2) * 2;
                        let dx = (cx as f32 - 64.0) / 56.0;
                        let dy = (cy as f32 - 44.0) / 44.0;
                        let r2 = dx * dx + dy * dy;
                        // Crisp architectural wall/cabinet pattern outside the lamp center locks alignment to (0, 0)
                        let tex = if r2 > 0.25 && (((x / 6) + (y / 6)) % 2 == 0) { 0.32_f32 } else { 0.0_f32 };
                        (0.22 + tex + 2.6 * (-r2 * 4.0).exp()).max(0.20)
                    };
                    let noise = if y >= 96 { u * 0.012 } else { 0.0 };
                    let v = (base_scene * chan_sens[sub] * actual_ev + noise).clamp(-0.02, 1.0);
                    data[y * w + x] = (black[sub] + v * span).clamp(0.0, 4095.0);
                }
            }
            RawBurstFrame {
                width: w,
                height: h,
                data,
                black,
                white,
                exposure_product: nominal_ev,
            }
        };

        // -3 EV frame has a 12% actual-vs-nominal exposure mismatch (0.110 instead of 0.125)
        let f0 = make_gradient_frame(1.0, 1.0, 11);
        let f1 = make_gradient_frame(1.0, 1.0, 22);
        let f_under = make_gradient_frame(0.125, 0.110, 33);
        let merged = merge_bayer_burst_in_memory(&[f0, f1, f_under], 3.0);

        assert_eq!(merged.merged_frames, 3);
        // Check empirical gain calibration corrected the 12% mismatch (ratio ~ 1.136)
        assert!(
            merged.empirical_gain_ratios.len() == 2 && merged.empirical_gain_ratios[1] > 1.08,
            "expected empirical gain calibration > 1.08 for 12% darker -EV frame, got {:?}",
            merged.empirical_gain_ratios
        );

        // Scan the highlight transition ring (where G crosses 0.85..1.80) and verify neutral WB ratios stay flat!
        let mut max_rg_err = 0.0_f32;
        let mut max_bg_err = 0.0_f32;
        for cy in 8..44 {
            for cx in 8..56 {
                let y0 = cy * 2;
                let x0 = cx * 2;
                let r = merged.linear_bayer[y0 * w + x0] / chan_sens[0];
                let gr = merged.linear_bayer[y0 * w + x0 + 1] / chan_sens[1];
                let b = merged.linear_bayer[(y0 + 1) * w + x0 + 1] / chan_sens[3];
                if gr > 0.75 && gr < 2.2 {
                    max_rg_err = max_rg_err.max((r / gr - 1.0).abs());
                    max_bg_err = max_bg_err.max((b / gr - 1.0).abs());
                }
            }
        }
        assert!(
            max_rg_err < 0.04 && max_bg_err < 0.04,
            "Highlight transition must stay neutral without cyan/magenta rings (max_rg_err={max_rg_err:.4}, max_bg_err={max_bg_err:.4})"
        );

        // Verify dark shadow region stays near zero mean (no positive grey lift!)
        let mut dark_sum = 0.0_f32;
        let mut dark_cnt = 0_usize;
        for y in 102..122 {
            for x in 10..118 {
                dark_sum += merged.linear_bayer[y * w + x];
                dark_cnt += 1;
            }
        }
        let dark_mean = dark_sum / dark_cnt as f32;
        assert!(
            dark_mean.abs() < 0.002,
            "Dark shadow mean must remain zero-centered without grey lift (got {dark_mean:.5})"
        );
    }

    #[test]
    fn round64_hdr_merge_handles_edge_rotation_without_highlight_tile_shear() {
        let w = 256_usize;
        let h = 256_usize;
        let black = [64.0_f32; 4];
        let white = [1023.0_f32; 4];
        let span = white[0] - black[0];
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let theta = 0.8_f32.to_radians();
        let cos_t = theta.cos();
        let sin_t = theta.sin();

        let scene_val = |x: f32, y: f32| -> f32 {
            let bg = 0.25 + 0.12 * (x * 0.11).sin() * (y * 0.09).cos()
                + 0.08 * ((x + y) * 0.05).sin();
            let dx = x - 208.0;
            let dy = y - 56.0;
            let dist = (dx * dx + dy * dy).sqrt();
            let lamp = if dist < 24.0 {
                3.2 * (1.0 - (dist / 24.0).powi(4)).max(0.0)
            } else {
                0.0
            };
            (bg + lamp).max(0.02)
        };

        let mut d0 = vec![0.0_f32; w * h];
        let mut d_under = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let v0 = scene_val(x as f32, y as f32).min(1.0);
                d0[y * w + x] = black[0] + v0 * span;

                let rx = x as f32 - cx;
                let ry = y as f32 - cy;
                let sx = cx + rx * cos_t - ry * sin_t;
                let sy = cy + rx * sin_t + ry * cos_t;
                let vu = (scene_val(sx, sy) / 8.0).min(1.0);
                d_under[y * w + x] = black[0] + vu * span;
            }
        }

        let frames = vec![
            hdr_merge::RawBurstFrame {
                width: w,
                height: h,
                data: d0,
                black,
                white,
                exposure_product: 1.0,
            },
            hdr_merge::RawBurstFrame {
                width: w,
                height: h,
                data: d_under,
                black,
                white,
                exposure_product: 0.125,
            },
        ];

        let res = hdr_merge::merge_bayer_burst_in_memory(&frames, 3.0);
        assert_eq!(res.merged_frames, 2, "rotated -3 EV frame should align and merge");
        let center_v = res.linear_bayer[56 * w + 208];
        assert!(center_v.is_finite() && center_v > 2.0, "expected recovered lamp peak > 2.0, got {center_v}");
    }

    #[test]
    fn round79_subpreview_preempts_export_gpu_slots() {
        use std::sync::{Arc, Mutex};
        use std::thread;
        use std::time::Duration;

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        // Hold an initial export tile slot
        let tile0 = acquire_export_gpu_slot();

        let order_exp = Arc::clone(&order);
        let t_export = thread::spawn(move || {
            let _tile1 = acquire_export_gpu_slot();
            order_exp.lock().unwrap().push("export_tile_1");
        });

        let order_sub = Arc::clone(&order);
        let t_sub = thread::spawn(move || {
            // Slight delay so export_tile_1 is already queued first
            thread::sleep(Duration::from_millis(15));
            let _sub = acquire_subpreview_gpu_slot();
            order_sub.lock().unwrap().push("subpreview");
        });

        // Give both threads time to enter wait state while tile0 is held
        thread::sleep(Duration::from_millis(50));
        drop(tile0);

        t_sub.join().unwrap();
        t_export.join().unwrap();
        let seq = order.lock().unwrap().clone();
        assert_eq!(
            seq,
            vec!["subpreview", "export_tile_1"],
            "subpreview must preempt queued export tiles"
        );
    }

    #[test]
    fn interactive_gpu_slot_preempts_export_waiter() {
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        // Hold the slot initially (simulating an in-flight export tile).
        let initial_guard = acquire_export_gpu_slot();

        let order_exp = Arc::clone(&order);
        let t_exp = std::thread::spawn(move || {
            let _g = acquire_export_gpu_slot();
            order_exp.lock().unwrap().push("export");
        });

        // Give the export thread time to block on the turnstile.
        std::thread::sleep(Duration::from_millis(25));

        let order_int = Arc::clone(&order);
        let t_int = std::thread::spawn(move || {
            let _g = acquire_interactive_gpu_slot();
            order_int.lock().unwrap().push("interactive");
        });

        // Wait until interactive waiter is registered.
        for _ in 0..40 {
            if has_subpreview_waiter() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(has_subpreview_waiter());

        drop(initial_guard);
        t_int.join().unwrap();
        t_exp.join().unwrap();

        let seq = order.lock().unwrap().clone();
        assert_eq!(seq, vec!["interactive", "export"]);
    }
}

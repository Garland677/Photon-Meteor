//! C ABI bridge exposing Photon Meteor's Rust + wgpu engine to Flutter (Android & Windows).

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use half::f16;
use photon_core::decode::{
    decode_image_file, decode_image_file_with_binning, inspect_image_metadata, DecodedImage,
};
use photon_core::export::{
    export_rendered_image, export_rendered_image_ext, ExportFormat, ExportOptions,
};
use photon_core::schema::{AutoExposureMode, EditDocument, FilmPreset, OutputColorSpace};
use photon_core::spectral::dominant_wavelength_from_rec2020;
use photon_gpu::{
    compute_input_meter_gain, compute_original_brightness_ev, render_original_preview_oriented,
    SpectralGpuEngine, ViewportRoiSpec,
};
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

#[derive(Clone, PartialEq, Eq)]
struct FileFingerprint {
    path: String,
    len: u64,
    mtime_nanos: u128,
}

fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(FileFingerprint {
        path: path.to_string_lossy().into_owned(),
        len: meta.len(),
        mtime_nanos: mtime,
    })
}

struct CachedFullDecoded {
    fp: FileFingerprint,
    bin_factor: u32,
    decoded: Arc<DecodedImage>,
}

enum EmittedBacking {
    MemoryF16(Vec<u16>),
    DiskF16(PathBuf),
}

struct CachedEmittedFrame {
    fp: FileFingerprint,
    emitted_hash: u64,
    len_pixels: usize,
    backing: EmittedBacking,
}

impl Drop for CachedEmittedFrame {
    fn drop(&mut self) {
        if let EmittedBacking::DiskF16(ref p) = self.backing {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct SessionState {
    engine: Option<SpectralGpuEngine>,
    active_previews: HashMap<u32, DecodedImage>,
    active_preview_limit: Option<u32>,
    active_fulls: HashMap<u32, (Option<u32>, std::sync::Arc<DecodedImage>)>,
    active_layer_incident: Option<DecodedImage>,
    active_layer_incident_roi: (f32, f32, f32, f32),
    active_path: Option<String>,
    preview_gen_id: u64,
    cached_input_meter_gain: Option<(u64, u64, f32)>,
    cached_scene_avg_gain: Option<(u64, u64, f32)>,
    cached_bypass_scene_avg_gain: Option<(u64, u64, f32)>,
    export_decoded_cache: Option<CachedFullDecoded>,
    export_emitted_cache: Option<CachedEmittedFrame>,
}

static SESSION: OnceLock<Mutex<SessionState>> = OnceLock::new();

fn session() -> &'static Mutex<SessionState> {
    SESSION.get_or_init(|| {
        Mutex::new(SessionState {
            engine: None,
            active_previews: HashMap::new(),
            active_preview_limit: None,
            active_fulls: HashMap::new(),
            active_layer_incident: None,
            active_layer_incident_roi: (0.0, 0.0, 1.0, 1.0),
            active_path: None,
            preview_gen_id: 0,
            cached_input_meter_gain: None,
            cached_scene_avg_gain: None,
            cached_bypass_scene_avg_gain: None,
            export_decoded_cache: None,
            export_emitted_cache: None,
        })
    })
}

struct SliderVizProxyStore {
    gen_id: u64,
    proxies: HashMap<u32, (u64, Arc<DecodedImage>)>,
}

static SLIDER_VIZ_PROXY: OnceLock<RwLock<SliderVizProxyStore>> = OnceLock::new();

fn slider_viz_proxy_store() -> &'static RwLock<SliderVizProxyStore> {
    SLIDER_VIZ_PROXY.get_or_init(|| {
        RwLock::new(SliderVizProxyStore {
            gen_id: 0,
            proxies: HashMap::new(),
        })
    })
}

fn update_slider_viz_proxy(gen_id: u64, bin_factor: u32, decoded: &DecodedImage) {
    let proxy = Arc::new(photon_core::slider_viz::downsample_to_slider_proxy(decoded));
    let img_id = preview_image_id(gen_id, bin_factor);
    if let Ok(mut w) = slider_viz_proxy_store().write() {
        if w.gen_id != gen_id {
            w.gen_id = gen_id;
            w.proxies.clear();
        }
        w.proxies.insert(bin_factor, (img_id, proxy));
    }
}

fn preview_image_id(gen_id: u64, bin_factor: u32) -> u64 {
    (gen_id << 4) | (bin_factor as u64 & 0xF)
}

fn any_active_preview(state: &SessionState) -> Option<&DecodedImage> {
    state
        .active_previews
        .get(&1)
        .or_else(|| state.active_previews.values().next())
}

fn ensure_preview_for_bin(state: &mut SessionState, bin_factor: u32) -> Option<DecodedImage> {
    if let Some(img) = state.active_previews.get(&bin_factor) {
        return Some(img.clone());
    }
    let path_str = state.active_path.as_ref()?.clone();
    let limit = state.active_preview_limit;
    let gen_id = state.preview_gen_id.max(1);
    if let Ok(decoded) = decode_image_file_with_binning(Path::new(&path_str), limit, bin_factor) {
        update_slider_viz_proxy(gen_id, bin_factor, &decoded);
        state.active_previews.insert(bin_factor, decoded.clone());
        return Some(decoded);
    }
    any_active_preview(state).cloned()
}

fn hash_emitted_key(doc: &EditDocument) -> u64 {
    let mut h = DefaultHasher::new();
    if let Ok(s) = serde_json::to_string(&doc.input) {
        s.hash(&mut h);
    }
    if let Ok(s) = serde_json::to_string(&doc.layers) {
        s.hash(&mut h);
    }
    h.finish()
}

fn pack_emitted_f16(emitted: &[[f32; 4]]) -> Vec<u16> {
    let mut packed = Vec::with_capacity(emitted.len() * 3);
    for px in emitted {
        packed.push(f16::from_f32(px[0]).to_bits());
        packed.push(f16::from_f32(px[1]).to_bits());
        packed.push(f16::from_f32(px[2]).to_bits());
    }
    packed
}

fn unpack_emitted_f16(packed: &[u16]) -> Vec<[f32; 4]> {
    let mut out = Vec::with_capacity(packed.len() / 3);
    for ch in packed.chunks_exact(3) {
        out.push([
            f16::from_bits(ch[0]).to_f32(),
            f16::from_bits(ch[1]).to_f32(),
            f16::from_bits(ch[2]).to_f32(),
            1.0,
        ]);
    }
    out
}

fn save_emitted_cache_entry(
    fp: FileFingerprint,
    emitted_hash: u64,
    emitted: &[[f32; 4]],
) -> CachedEmittedFrame {
    let packed = pack_emitted_f16(emitted);
    // Never persist giant multi-hundred-MB emitted `.f16` files into temp storage.
    let use_disk = false;

    if use_disk {
        let dir = std::env::temp_dir().join("photon_export_cache");
        if std::fs::create_dir_all(&dir).is_ok() {
            let file_path = dir.join(format!("emitted_{emitted_hash:016x}.f16"));
            let byte_slice: &[u8] = unsafe {
                std::slice::from_raw_parts(packed.as_ptr() as *const u8, packed.len() * 2)
            };
            if std::fs::write(&file_path, byte_slice).is_ok() {
                return CachedEmittedFrame {
                    fp,
                    emitted_hash,
                    len_pixels: emitted.len(),
                    backing: EmittedBacking::DiskF16(file_path),
                };
            }
        }
    }

    CachedEmittedFrame {
        fp,
        emitted_hash,
        len_pixels: emitted.len(),
        backing: EmittedBacking::MemoryF16(packed),
    }
}

fn load_emitted_cache_entry(entry: &CachedEmittedFrame) -> Option<Vec<[f32; 4]>> {
    match &entry.backing {
        EmittedBacking::MemoryF16(packed) => {
            if packed.len() == entry.len_pixels * 3 {
                Some(unpack_emitted_f16(packed))
            } else {
                None
            }
        }
        EmittedBacking::DiskF16(path) => {
            let bytes = std::fs::read(path).ok()?;
            if bytes.len() != entry.len_pixels * 6 {
                return None;
            }
            let mut packed = Vec::with_capacity(entry.len_pixels * 3);
            for ch in bytes.chunks_exact(2) {
                packed.push(u16::from_le_bytes([ch[0], ch[1]]));
            }
            Some(unpack_emitted_f16(&packed))
        }
    }
}

fn hash_input_key(doc: &EditDocument) -> u64 {
    let mut h = DefaultHasher::new();
    std::mem::discriminant(&doc.input.auto_exposure_mode).hash(&mut h);
    doc.input.temperature.to_bits().hash(&mut h);
    doc.input.tint.to_bits().hash(&mut h);
    std::mem::discriminant(&doc.input.pixel_binning).hash(&mut h);
    h.finish()
}

fn hash_imaging_key(doc: &EditDocument) -> u64 {
    let mut h = DefaultHasher::new();
    if let Ok(s) = serde_json::to_string(&doc.input) {
        s.hash(&mut h);
    }
    if let Ok(s) = serde_json::to_string(&doc.layers) {
        s.hash(&mut h);
    }
    std::mem::discriminant(&doc.print.auto_exposure_mode).hash(&mut h);
    h.finish()
}

fn ensure_engine(state: &mut SessionState) -> Result<&SpectralGpuEngine, String> {
    if state.engine.as_ref().is_some_and(|e| e.is_faulted()) {
        state.engine = None;
    }
    if state.engine.is_none() {
        let eng = SpectralGpuEngine::new().map_err(|e| e.to_string())?;
        state.engine = Some(eng);
    }
    Ok(state.engine.as_ref().expect("engine initialized"))
}

static EXPORT_ENGINE: OnceLock<Mutex<Option<SpectralGpuEngine>>> = OnceLock::new();

fn export_engine_mutex() -> &'static Mutex<Option<SpectralGpuEngine>> {
    EXPORT_ENGINE.get_or_init(|| Mutex::new(None))
}

fn ensure_export_engine(slot: &mut Option<SpectralGpuEngine>) -> Result<&SpectralGpuEngine, String> {
    if slot.as_ref().is_some_and(|e| e.is_faulted()) {
        *slot = None;
    }
    if slot.is_none() {
        let eng = SpectralGpuEngine::new().map_err(|e| e.to_string())?;
        *slot = Some(eng);
    }
    Ok(slot.as_ref().expect("export engine initialized"))
}

/// Releases the dedicated background export GPU engine when the export queue drains empty
/// so mobile devices carry zero permanent VRAM overhead between export sessions.
#[no_mangle]
pub extern "C" fn photon_release_export_engine() {
    if let Ok(mut guard) = export_engine_mutex().lock() {
        *guard = None;
    }
}

fn into_raw_c_string(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(cstr) => cstr.into_raw(),
        Err(_) => CString::new("FFI string conversion error")
            .expect("static ASCII string cannot fail")
            .into_raw(),
    }
}

unsafe fn from_c_str(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(|s| s.to_owned())
}

fn vec_into_raw_bytes(mut bytes: Vec<u8>, out_len: *mut usize) -> *mut u8 {
    let len = bytes.len();
    bytes.shrink_to_fit();
    let ptr = bytes.as_mut_ptr();
    std::mem::forget(bytes);
    if !out_len.is_null() {
        unsafe { *out_len = len };
    }
    ptr
}

#[no_mangle]
pub extern "C" fn photon_set_background_throttle(enabled: bool) {
    photon_core::set_background_throttle(enabled);
}

#[no_mangle]
pub extern "C" fn photon_set_ui_yield_mode(enabled: bool) {
    photon_core::set_ui_yield_mode(enabled);
}

#[no_mangle]
pub extern "C" fn photon_engine_version() -> *mut c_char {
    into_raw_c_string(format!(
        "{} {}",
        photon_core::ENGINE_NAME,
        photon_core::ENGINE_VERSION
    ))
}

#[no_mangle]
pub extern "C" fn photon_probe_gpu() -> *mut c_char {
    let result = photon_gpu::probe_gpu();
    into_raw_c_string(result.to_summary_string())
}

#[no_mangle]
pub extern "C" fn photon_default_document_json() -> *mut c_char {
    let doc = EditDocument::default();
    let json = serde_json::to_string(&doc).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"));
    into_raw_c_string(json)
}

/// Inspects an image file (RAW/JPG/PNG/TIFF) and returns metadata + distortion presence as JSON.
///
/// # Safety
/// `path_utf8` must be a valid null-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn photon_inspect_image_json(path_utf8: *const c_char) -> *mut c_char {
    let Some(path_str) = (unsafe { from_c_str(path_utf8) }) else {
        return into_raw_c_string(r#"{"error":"invalid utf8 path"}"#.to_string());
    };
    match inspect_image_metadata(Path::new(&path_str)) {
        Ok(meta) => into_raw_c_string(
            serde_json::to_string(&meta).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}")),
        ),
        Err(e) => into_raw_c_string(format!(r#"{{"error":{}}}"#, serde_json::json!(e.to_string()))),
    }
}

/// Validates a `.pm` preset JSON string and returns normalized JSON or `{"error": ...}`.
///
/// # Safety
/// `pm_json` must be a valid null-terminated UTF-8 C string.
/// Round 204: Fast full-image linear Bayer SNR estimator for camera RAW captures.
///
/// # Safety
/// `path_utf8` must be a valid null-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn photon_estimate_raw_snr_json(path_utf8: *const c_char) -> *mut c_char {
    let Some(path_str) = (unsafe { from_c_str(path_utf8) }) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid utf8 path"}"#.to_string());
    };
    match photon_core::decode::estimate_raw_snr_from_file(Path::new(&path_str)) {
        Ok(est) => into_raw_c_string(
            serde_json::to_string(&est).unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":\"{e}\"}}")),
        ),
        Err(e) => into_raw_c_string(format!(
            r#"{{"ok":false,"error":{}}}"#,
            serde_json::json!(e.to_string())
        )),
    }
}

/// Round 204: Measures projection-stage spot metering EV delta on a fast low-resolution
/// lightplate decode (`max_long_edge = 640`), avoiding full-resolution export cost.
/// Returns `0.0` on any decode/render error so capture finalization never fails.
///
/// # Safety
/// `path_utf8` and `doc_json_utf8` must be valid null-terminated UTF-8 C strings.
#[no_mangle]
pub unsafe extern "C" fn photon_measure_projection_spot_meter_ev(
    path_utf8: *const c_char,
    doc_json_utf8: *const c_char,
    norm_x: f32,
    norm_y: f32,
    radius_frac: f32,
) -> f32 {
    let Some(path_str) = (unsafe { from_c_str(path_utf8) }) else {
        return 0.0;
    };
    let Some(doc_str) = (unsafe { from_c_str(doc_json_utf8) }) else {
        return 0.0;
    };
    let doc = match serde_json::from_str::<EditDocument>(&doc_str) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[PhotonFFI] spot_meter EditDocument parse failed: {e}");
            return 0.0;
        }
    };
    let low_res_img = match decode_image_file_with_binning(Path::new(&path_str), Some(640), 1) {
        Ok(img) => img,
        Err(e) => {
            eprintln!("[PhotonFFI] spot_meter low-res decode failed for '{path_str}': {e}");
            return 0.0;
        }
    };
    let mut guard = match export_engine_mutex().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let engine = match ensure_export_engine(&mut guard) {
        Ok(eng) => eng,
        Err(e) => {
            eprintln!("[PhotonFFI] spot_meter GPU engine unavailable: {e}");
            return 0.0;
        }
    };
    match engine.measure_projection_spot_meter_ev(&low_res_img, &doc, norm_x, norm_y, radius_frac) {
        Ok(ev) => ev,
        Err(e) => {
            eprintln!("[PhotonFFI] spot_meter render failed: {e}");
            0.0
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn photon_measure_original_brightness_ev(
    path_utf8: *const c_char,
) -> f32 {
    let Some(path_str) = (unsafe { from_c_str(path_utf8) }) else {
        return 0.0;
    };
    let low_res_img = match decode_image_file_with_binning(Path::new(&path_str), Some(640), 1) {
        Ok(img) => img,
        Err(e) => {
            eprintln!("[PhotonFFI] orig_brightness low-res decode failed for '{path_str}': {e}");
            return 0.0;
        }
    };
    compute_original_brightness_ev(&low_res_img)
}

#[no_mangle]
pub unsafe extern "C" fn photon_validate_preset_json(pm_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(pm_json) }) else {
        return into_raw_c_string(r#"{"error":"invalid utf8 preset"}"#.to_string());
    };
    match FilmPreset::from_pm_json(&raw) {
        Ok(preset) => into_raw_c_string(
            preset
                .to_pm_json()
                .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}")),
        ),
        Err(e) => into_raw_c_string(format!(r#"{{"error":{}}}"#, serde_json::json!(e.to_string()))),
    }
}

#[derive(Serialize)]
struct OpenPhotoResponse {
    ok: bool,
    width: u32,
    height: u32,
    orig_width: u32,
    orig_height: u32,
    is_raw: bool,
    has_distortion: bool,
    distortion_source: Option<String>,
    camera_make: Option<String>,
    camera_model: Option<String>,
    detected_color_space: Option<OutputColorSpace>,
    exposure_time_s: Option<f64>,
    f_number: Option<f64>,
    iso: Option<u32>,
    focal_length_mm: Option<f64>,
}

/// Decodes and caches a preview image into the active GPU session.
///
/// # Safety
/// `path_utf8` must be a valid null-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn photon_open_photo_json(
    path_utf8: *const c_char,
    max_preview_edge: u32,
) -> *mut c_char {
    let Some(path_str) = (unsafe { from_c_str(path_utf8) }) else {
        return into_raw_c_string(r#"{"error":"invalid utf8 path"}"#.to_string());
    };
    let path = Path::new(&path_str);
    let orig_meta = inspect_image_metadata(path);
    let limit = if max_preview_edge == 0 {
        Some(1600)
    } else {
        Some(max_preview_edge)
    };
    match decode_image_file(path, limit) {
        Ok(decoded) => {
            let (ow, oh) = orig_meta
                .as_ref()
                .map(|m| (m.width, m.height))
                .unwrap_or((decoded.width, decoded.height));
            let resp = OpenPhotoResponse {
                ok: true,
                width: decoded.width,
                height: decoded.height,
                orig_width: ow,
                orig_height: oh,
                is_raw: decoded.is_raw,
                has_distortion: decoded.distortion.is_some(),
                distortion_source: decoded.distortion.as_ref().map(|d| d.source.clone()),
                camera_make: decoded
                    .camera_make
                    .clone()
                    .or_else(|| orig_meta.as_ref().ok().and_then(|m| m.camera_make.clone())),
                camera_model: decoded
                    .camera_model
                    .clone()
                    .or_else(|| orig_meta.as_ref().ok().and_then(|m| m.camera_model.clone())),
                detected_color_space: orig_meta
                    .as_ref()
                    .ok()
                    .and_then(|m| m.detected_color_space)
                    .or(decoded.detected_color_space),
                exposure_time_s: orig_meta.as_ref().ok().and_then(|m| m.exposure_time_s),
                f_number: orig_meta.as_ref().ok().and_then(|m| m.f_number),
                iso: orig_meta.as_ref().ok().and_then(|m| m.iso),
                focal_length_mm: orig_meta.as_ref().ok().and_then(|m| m.focal_length_mm),
            };
            if let Ok(mut guard) = session().lock() {
                let _ = ensure_engine(&mut guard);
                guard.preview_gen_id = guard.preview_gen_id.wrapping_add(1).max(1);
                let gen_id = guard.preview_gen_id;
                update_slider_viz_proxy(gen_id, 1, &decoded);
                guard.active_previews.clear();
                guard.active_previews.insert(1, decoded);
                guard.active_preview_limit = limit;
                guard.active_fulls.clear();
                guard.active_layer_incident = None;
                guard.active_layer_incident_roi = (0.0, 0.0, 1.0, 1.0);
                guard.active_path = Some(path_str);
                guard.cached_input_meter_gain = None;
                guard.cached_scene_avg_gain = None;
                guard.cached_bypass_scene_avg_gain = None;
            }
            into_raw_c_string(
                serde_json::to_string(&resp).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}")),
            )
        }
        Err(e) => into_raw_c_string(format!(r#"{{"error":{}}}"#, serde_json::json!(e.to_string()))),
    }
}

/// Renders the cached preview photo through the full 32-band wgpu pipeline.
///
/// # Safety
/// `doc_json_utf8`, `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_preview_rgba(
    doc_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    unsafe {
        photon_render_viewport_rgba(
            doc_json_utf8,
            0.0,
            0.0,
            1.0,
            1.0,
            0,
            0,
            out_w,
            out_h,
            out_len,
        )
    }
}

/// Renders either the full preview fitted to `viewport_short_px`, or when `is_zoomed != 0`
/// decodes the full-res original lazily once and renders the cropped visible ROI at
/// `viewport_short_px` resolution with consistent global metering.
///
/// # Safety
/// `doc_json_utf8`, `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_viewport_rgba(
    doc_json_utf8: *const c_char,
    roi_left: f32,
    roi_top: f32,
    roi_w: f32,
    roi_h: f32,
    viewport_short_px: u32,
    is_zoomed: i32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    unsafe {
        photon_render_viewport_quality_rgba(
            doc_json_utf8,
            roi_left,
            roi_top,
            roi_w,
            roi_h,
            viewport_short_px,
            is_zoomed,
            2,
            1_500_000,
            0,
            out_w,
            out_h,
            out_len,
        )
    }
}

/// Quality-aware viewport / ROI preview renderer supporting preview quality tiers & mobile
/// interactive downsampling without ever affecting full-quality export outputs.
///
/// # Safety
/// `doc_json_utf8`, `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_viewport_quality_rgba(
    doc_json_utf8: *const c_char,
    roi_left: f32,
    roi_top: f32,
    roi_w: f32,
    roi_h: f32,
    viewport_short_px: u32,
    is_zoomed: i32,
    quality_level: i32,
    max_work_px: u32,
    full_decode_edge: u32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    unsafe {
        render_viewport_quality_impl(
            doc_json_utf8,
            roi_left,
            roi_top,
            roi_w,
            roi_h,
            viewport_short_px,
            is_zoomed,
            quality_level,
            max_work_px,
            full_decode_edge,
            false,
            out_w,
            out_h,
            out_len,
        )
    }
}

/// Imaging-bypass viewport / ROI renderer (Restore -> Print passthrough) matching the active
/// viewport resolution and quality tier for SBS & long-press comparison.
///
/// # Safety
/// `doc_json_utf8`, `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_bypass_viewport_quality_rgba(
    doc_json_utf8: *const c_char,
    roi_left: f32,
    roi_top: f32,
    roi_w: f32,
    roi_h: f32,
    viewport_short_px: u32,
    is_zoomed: i32,
    quality_level: i32,
    max_work_px: u32,
    full_decode_edge: u32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    unsafe {
        render_viewport_quality_impl(
            doc_json_utf8,
            roi_left,
            roi_top,
            roi_w,
            roi_h,
            viewport_short_px,
            is_zoomed,
            quality_level,
            max_work_px,
            full_decode_edge,
            true,
            out_w,
            out_h,
            out_len,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn render_viewport_quality_impl(
    doc_json_utf8: *const c_char,
    roi_left: f32,
    roi_top: f32,
    roi_w: f32,
    roi_h: f32,
    viewport_short_px: u32,
    is_zoomed: i32,
    quality_level: i32,
    max_work_px: u32,
    full_decode_edge: u32,
    bypass_imaging: bool,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let Some(doc_str) = (unsafe { from_c_str(doc_json_utf8) }) else {
        return std::ptr::null_mut();
    };
    let Ok(doc) = serde_json::from_str::<EditDocument>(&doc_str) else {
        return std::ptr::null_mut();
    };
    let Ok(mut guard) = session().lock() else {
        return std::ptr::null_mut();
    };
    let bin_factor = doc.input.pixel_binning.factor();
    let Some(base_img) = ensure_preview_for_bin(&mut guard, bin_factor) else {
        return std::ptr::null_mut();
    };
    let gen_id = guard.preview_gen_id.max(1);
    let img_id = preview_image_id(gen_id, bin_factor);

    let zoom_roi = is_zoomed != 0 && (roi_w < 0.98 || roi_h < 0.98);
    let q_level = quality_level.clamp(0, 2) as u8;
    let work_cap = if max_work_px == 0 {
        1_500_000
    } else {
        max_work_px
    };
    let base_short = base_img.width.min(base_img.height);
    let base_px = (base_img.width as usize) * (base_img.height as usize);
    let fullscreen_upgrade =
        !zoom_roi && viewport_short_px > base_short.saturating_add(16) && (work_cap as usize) > base_px;

    if zoom_roi || fullscreen_upgrade {
        let desired_limit = if full_decode_edge > 0 {
            Some(full_decode_edge)
        } else {
            #[cfg(target_os = "android")]
            {
                Some(4096_u32)
            }
            #[cfg(not(target_os = "android"))]
            {
                None
            }
        };
        let need_decode = match guard.active_fulls.get(&bin_factor) {
            None => true,
            Some((prev_limit, _)) => match (*prev_limit, desired_limit) {
                (Some(prev), Some(next)) => next > prev,
                (Some(_), None) => true,
                _ => false,
            },
        };
        if need_decode {
            if let Some(ref p) = guard.active_path {
                if let Ok(full_decoded) =
                    decode_image_file_with_binning(Path::new(p), desired_limit, bin_factor)
                {
                    guard
                        .active_fulls
                        .insert(bin_factor, (desired_limit, std::sync::Arc::new(full_decoded)));
                }
            }
        }
    }

    let in_key = hash_input_key(&doc);
    let global_in_gain = match guard.cached_input_meter_gain {
        Some((gid, k, g)) if gid == img_id && k == in_key => g,
        _ => {
            let g = compute_input_meter_gain(&base_img, &doc);
            guard.cached_input_meter_gain = Some((img_id, in_key, g));
            g
        }
    };

    let full_img_opt = guard.active_fulls.get(&bin_factor).map(|(_, img)| std::sync::Arc::clone(img));
    let img_hash = hash_imaging_key(&doc);
    let cached_scene_avg = if bypass_imaging {
        guard.cached_bypass_scene_avg_gain
    } else {
        guard.cached_scene_avg_gain
    };

    let Ok(engine) = ensure_engine(&mut guard) else {
        return std::ptr::null_mut();
    };

    let _interactive_gpu_slot = photon_core::acquire_interactive_gpu_slot();

    let scene_avg_override =
        if (zoom_roi || fullscreen_upgrade) && doc.print.auto_exposure_mode == AutoExposureMode::SceneAverage {
            match cached_scene_avg {
                Some((gid, ih, g)) if gid == img_id && ih == img_hash => Some(g),
                _ => {
                    if bypass_imaging {
                        engine
                            .compute_scene_average_gain_bypass(
                                &base_img,
                                img_id,
                                &doc,
                                global_in_gain,
                            )
                            .ok()
                    } else {
                        engine
                            .compute_scene_average_gain(&base_img, img_id, &doc, global_in_gain)
                            .ok()
                    }
                }
            }
        } else {
            None
        };

    let res = if !bypass_imaging
        && !zoom_roi
        && !fullscreen_upgrade
        && viewport_short_px == 0
        && q_level >= 2
        && work_cap >= 1_500_000
    {
        engine.render_preview_cached(&base_img, img_id, &doc, Some(global_in_gain), None, None, None)
    } else {
        let short_px = if viewport_short_px == 0 {
            base_img.width.min(base_img.height)
        } else {
            viewport_short_px
        };
        let spec = ViewportRoiSpec {
            roi_left,
            roi_top,
            roi_w,
            roi_h,
            viewport_short_px: short_px,
            is_zoomed: zoom_roi,
            quality_level: q_level,
            max_work_px: work_cap,
        };
        if bypass_imaging {
            engine.render_bypass_viewport_roi(
                &base_img,
                img_id,
                full_img_opt.as_deref(),
                &doc,
                &spec,
                global_in_gain,
                scene_avg_override,
            )
        } else {
            engine.render_viewport_roi(
                &base_img,
                img_id,
                full_img_opt.as_deref(),
                &doc,
                &spec,
                global_in_gain,
                scene_avg_override,
            )
        }
    };

    if let Some(g) = scene_avg_override {
        if bypass_imaging {
            guard.cached_bypass_scene_avg_gain = Some((img_id, img_hash, g));
        } else {
            guard.cached_scene_avg_gain = Some((img_id, img_hash, g));
        }
    }

    let final_res = match res {
        Ok(out) => Ok(out),
        Err(_) => {
            // Round-98 Fix2: On transient mobile Vulkan OOM/DeviceLost, tear down the faulted
            // GPU device, recreate a clean SpectralGpuEngine, and retry once at half working cap.
            guard.engine = None;
            if let Ok(recovered) = ensure_engine(&mut guard) {
                let short_px = if viewport_short_px == 0 {
                    base_img.width.min(base_img.height)
                } else {
                    viewport_short_px
                };
                let retry_spec = ViewportRoiSpec {
                    roi_left,
                    roi_top,
                    roi_w,
                    roi_h,
                    viewport_short_px: short_px,
                    is_zoomed: zoom_roi,
                    quality_level: q_level.min(1),
                    max_work_px: (work_cap / 2).max(120_000),
                };
                if bypass_imaging {
                    recovered.render_bypass_viewport_roi(
                        &base_img,
                        img_id,
                        full_img_opt.as_deref(),
                        &doc,
                        &retry_spec,
                        global_in_gain,
                        scene_avg_override,
                    )
                } else {
                    recovered.render_viewport_roi(
                        &base_img,
                        img_id,
                        full_img_opt.as_deref(),
                        &doc,
                        &retry_spec,
                        global_in_gain,
                        scene_avg_override,
                    )
                }
            } else {
                Err(photon_gpu::GpuError::ReadbackFailed)
            }
        }
    };

    match final_res {
        Ok(out) => {
            if !out_w.is_null() {
                unsafe { *out_w = out.width };
            }
            if !out_h.is_null() {
                unsafe { *out_h = out.height };
            }
            vec_into_raw_bytes(out.rgba8, out_len)
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Returns the ungraded original preview RGBA8 buffer for eyedropper / long-press comparison.
///
/// # Safety
/// `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_original_rgba(
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    unsafe { photon_render_original_oriented_rgba(0, out_w, out_h, out_len) }
}

/// Returns the ungraded original preview RGBA8 buffer oriented by `quarter_turns` (0..3).
///
/// # Safety
/// `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_original_oriented_rgba(
    quarter_turns: i32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let Ok(guard) = session().lock() else {
        return std::ptr::null_mut();
    };
    let Some(img) = any_active_preview(&guard) else {
        return std::ptr::null_mut();
    };
    let out = render_original_preview_oriented(img, quarter_turns);
    if !out_w.is_null() {
        unsafe { *out_w = out.width };
    }
    if !out_h.is_null() {
        unsafe { *out_h = out.height };
    }
    vec_into_raw_bytes(out.rgba8, out_len)
}

fn sample_patch_dominant_nm_with_radius(
    img: &DecodedImage,
    norm_x: f32,
    norm_y: f32,
    quarter_turns: i32,
    radius: isize,
) -> f32 {
    if img.width == 0 || img.height == 0 || img.linear_rec2020.is_empty() {
        return 545.0;
    }
    let ox = norm_x.clamp(0.0, 1.0);
    let oy = norm_y.clamp(0.0, 1.0);
    let (sx, sy) = match quarter_turns.rem_euclid(4) {
        1 => (oy, 1.0 - ox),
        2 => (1.0 - ox, 1.0 - oy),
        3 => (1.0 - oy, ox),
        _ => (ox, oy),
    };
    let cx = (sx * (img.width - 1) as f32).round() as isize;
    let cy = (sy * (img.height - 1) as f32).round() as isize;

    let mut sum = [0.0_f32; 3];
    let mut cnt = 0.0_f32;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let x = (cx + dx).clamp(0, img.width as isize - 1) as usize;
            let y = (cy + dy).clamp(0, img.height as isize - 1) as usize;
            let px = img.linear_rec2020[y * img.width as usize + x];
            sum[0] += px[0];
            sum[1] += px[1];
            sum[2] += px[2];
            cnt += 1.0;
        }
    }
    dominant_wavelength_from_rec2020([sum[0] / cnt, sum[1] / cnt, sum[2] / cnt])
}

fn sample_patch_dominant_nm(
    img: &DecodedImage,
    norm_x: f32,
    norm_y: f32,
    quarter_turns: i32,
) -> f32 {
    sample_patch_dominant_nm_with_radius(img, norm_x, norm_y, quarter_turns, 2)
}

/// Samples dominant wavelength (nm) from a 5x5 patch around normalized `(norm_x, norm_y)`
/// in the `quarter_turns`-oriented original image.
#[no_mangle]
pub extern "C" fn photon_sample_eyedropper_oriented_nm(
    norm_x: f32,
    norm_y: f32,
    quarter_turns: i32,
) -> f32 {
    let Ok(guard) = session().lock() else {
        return 545.0;
    };
    let Some(img) = any_active_preview(&guard) else {
        return 545.0;
    };
    sample_patch_dominant_nm(img, norm_x, norm_y, quarter_turns)
}

/// Computes real-time 17-stop physical slider track visualizations for `layer_idx` as JSON.
///
/// # Safety
/// `doc_json_utf8` must be a valid null-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn photon_compute_layer_slider_viz_json(
    doc_json_utf8: *const c_char,
    layer_idx: u32,
) -> *mut c_char {
    let Some(doc_str) = (unsafe { from_c_str(doc_json_utf8) }) else {
        return into_raw_c_string(r#"{"error":"invalid utf8 doc"}"#.to_string());
    };
    let Ok(doc) = serde_json::from_str::<EditDocument>(&doc_str) else {
        return into_raw_c_string(r#"{"error":"invalid EditDocument JSON"}"#.to_string());
    };
    let bin_factor = doc.input.pixel_binning.factor();
    // Read lock on SLIDER_VIZ_PROXY never blocks behind the heavy GPU session() mutex.
    let cached_proxy: Option<(u64, Arc<DecodedImage>)> = slider_viz_proxy_store()
        .read()
        .ok()
        .and_then(|r| {
            r.proxies
                .get(&bin_factor)
                .or_else(|| r.proxies.get(&1))
                .cloned()
        });
    let (img_id, proxy_arc) = match cached_proxy {
        Some(pair) => pair,
        None => {
            let Ok(mut guard) = session().lock() else {
                return into_raw_c_string("{}".to_string());
            };
            let Some(img) = ensure_preview_for_bin(&mut guard, bin_factor) else {
                return into_raw_c_string("{}".to_string());
            };
            let gen_id = guard.preview_gen_id.max(1);
            update_slider_viz_proxy(gen_id, bin_factor, &img);
            let proxy = Arc::new(photon_core::slider_viz::downsample_to_slider_proxy(&img));
            (preview_image_id(gen_id, bin_factor), proxy)
        }
    };
    let data = photon_core::slider_viz::compute_layer_slider_viz(
        &proxy_arc,
        img_id,
        &doc,
        layer_idx as usize,
    );
    into_raw_c_string(serde_json::to_string(&data).unwrap_or_else(|_| "{}".to_string()))
}

/// Renders the incident light preview arriving at `target_layer_idx` (after Restore + all visible
/// upper layers) and caches its unrotated Linear Rec.2020 buffer for eyedropper sampling.
///
/// # Safety
/// `doc_json_utf8`, `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn photon_render_layer_incident_rgba(
    doc_json_utf8: *const c_char,
    target_layer_idx: u32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let Some(doc_str) = (unsafe { from_c_str(doc_json_utf8) }) else {
        return std::ptr::null_mut();
    };
    let Ok(doc) = serde_json::from_str::<EditDocument>(&doc_str) else {
        return std::ptr::null_mut();
    };
    let Ok(mut guard) = session().lock() else {
        return std::ptr::null_mut();
    };
    let Some(img) = any_active_preview(&guard).cloned() else {
        return std::ptr::null_mut();
    };
    let Ok(engine) = ensure_engine(&mut guard) else {
        return std::ptr::null_mut();
    };
    let _interactive_gpu_slot = photon_core::acquire_interactive_gpu_slot();
    match engine.render_incident_before_layer(&img, &doc, target_layer_idx as usize) {
        Ok((preview, incident_decoded)) => {
            guard.active_layer_incident = Some(incident_decoded);
            guard.active_layer_incident_roi = (0.0, 0.0, 1.0, 1.0);
            if !out_w.is_null() {
                unsafe { *out_w = preview.width };
            }
            if !out_h.is_null() {
                unsafe { *out_h = preview.height };
            }
            vec_into_raw_bytes(preview.rgba8, out_len)
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Quality- and ROI-aware incident light renderer matching the active preview resolution and
/// zoomed ROI (decoding full resolution when zoomed or fullscreen-upgraded).
///
/// # Safety
/// `doc_json_utf8`, `out_w`, `out_h`, and `out_len` must be valid pointers.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn photon_render_layer_incident_viewport_rgba(
    doc_json_utf8: *const c_char,
    target_layer_idx: u32,
    roi_left: f32,
    roi_top: f32,
    roi_w: f32,
    roi_h: f32,
    viewport_short_px: u32,
    is_zoomed: i32,
    quality_level: i32,
    max_work_px: u32,
    full_decode_edge: u32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let Some(doc_str) = (unsafe { from_c_str(doc_json_utf8) }) else {
        return std::ptr::null_mut();
    };
    let Ok(doc) = serde_json::from_str::<EditDocument>(&doc_str) else {
        return std::ptr::null_mut();
    };
    let Ok(mut guard) = session().lock() else {
        return std::ptr::null_mut();
    };
    let bin_factor = doc.input.pixel_binning.factor();
    let Some(base_img) = ensure_preview_for_bin(&mut guard, bin_factor) else {
        return std::ptr::null_mut();
    };
    let gen_id = guard.preview_gen_id.max(1);
    let img_id = preview_image_id(gen_id, bin_factor);

    let zoom_roi = is_zoomed != 0 && (roi_w < 0.98 || roi_h < 0.98);
    let q_level = quality_level.clamp(0, 2) as u8;
    let work_cap = if max_work_px == 0 {
        1_500_000
    } else {
        max_work_px
    };
    let base_short = base_img.width.min(base_img.height);
    let base_px = (base_img.width as usize) * (base_img.height as usize);
    let fullscreen_upgrade =
        !zoom_roi && viewport_short_px > base_short.saturating_add(16) && (work_cap as usize) > base_px;

    if zoom_roi || fullscreen_upgrade {
        let desired_limit = if full_decode_edge > 0 {
            Some(full_decode_edge)
        } else {
            #[cfg(target_os = "android")]
            {
                Some(4096_u32)
            }
            #[cfg(not(target_os = "android"))]
            {
                None
            }
        };
        let need_decode = match guard.active_fulls.get(&bin_factor) {
            None => true,
            Some((prev_limit, _)) => match (*prev_limit, desired_limit) {
                (Some(prev), Some(next)) => next > prev,
                (Some(_), None) => true,
                _ => false,
            },
        };
        if need_decode {
            if let Some(ref p) = guard.active_path {
                if let Ok(full_decoded) =
                    decode_image_file_with_binning(Path::new(p), desired_limit, bin_factor)
                {
                    guard
                        .active_fulls
                        .insert(bin_factor, (desired_limit, std::sync::Arc::new(full_decoded)));
                }
            }
        }
    }

    let in_key = hash_input_key(&doc);
    let global_in_gain = match guard.cached_input_meter_gain {
        Some((gid, k, g)) if gid == img_id && k == in_key => g,
        _ => {
            let g = compute_input_meter_gain(&base_img, &doc);
            guard.cached_input_meter_gain = Some((img_id, in_key, g));
            g
        }
    };
    let full_img_opt = guard.active_fulls.get(&bin_factor).map(|(_, img)| std::sync::Arc::clone(img));
    let Ok(engine) = ensure_engine(&mut guard) else {
        return std::ptr::null_mut();
    };
    let _interactive_gpu_slot = photon_core::acquire_interactive_gpu_slot();
    let short_px = if viewport_short_px == 0 {
        base_img.width.min(base_img.height)
    } else {
        viewport_short_px
    };
    let spec = ViewportRoiSpec {
        roi_left,
        roi_top,
        roi_w,
        roi_h,
        viewport_short_px: short_px,
        is_zoomed: zoom_roi,
        quality_level: q_level,
        max_work_px: work_cap,
    };
    match engine.render_incident_before_layer_viewport_roi(
        &base_img,
        full_img_opt.as_deref(),
        &doc,
        target_layer_idx as usize,
        &spec,
        global_in_gain,
    ) {
        Ok((preview, incident_decoded, eff_roi)) => {
            guard.active_layer_incident = Some(incident_decoded);
            guard.active_layer_incident_roi = eff_roi;
            if !out_w.is_null() {
                unsafe { *out_w = preview.width };
            }
            if !out_h.is_null() {
                unsafe { *out_h = preview.height };
            }
            vec_into_raw_bytes(preview.rgba8, out_len)
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Samples dominant wavelength (nm) from the cached upper-layer incident light image (mapping
/// full-image coordinates into the active zoomed ROI buffer when present), falling back to
/// the original preview image if the incident buffer is not yet ready.
#[no_mangle]
pub extern "C" fn photon_sample_layer_incident_eyedropper_nm(
    norm_x: f32,
    norm_y: f32,
    quarter_turns: i32,
) -> f32 {
    let Ok(guard) = session().lock() else {
        return 545.0;
    };
    if let Some(img) = guard.active_layer_incident.as_ref() {
        let (rl, rt, rw, rh) = guard.active_layer_incident_roi;
        if rw < 0.999 || rh < 0.999 {
            let ox = norm_x.clamp(0.0, 1.0);
            let oy = norm_y.clamp(0.0, 1.0);
            if ox >= rl && ox <= rl + rw && oy >= rt && oy <= rt + rh {
                let lx = ((ox - rl) / rw.max(1e-5)).clamp(0.0, 1.0);
                let ly = ((oy - rt) / rh.max(1e-5)).clamp(0.0, 1.0);
                return sample_patch_dominant_nm_with_radius(img, lx, ly, quarter_turns, 1);
            }
        } else {
            return sample_patch_dominant_nm(img, norm_x, norm_y, quarter_turns);
        }
    }
    let Some(fallback) = any_active_preview(&guard) else {
        return 545.0;
    };
    sample_patch_dominant_nm(fallback, norm_x, norm_y, quarter_turns)
}

/// Samples dominant wavelength (nm) from a 5x5 patch around normalized `(norm_x, norm_y)` on the original image.
#[no_mangle]
pub extern "C" fn photon_sample_eyedropper_nm(norm_x: f32, norm_y: f32) -> f32 {
    photon_sample_eyedropper_oriented_nm(norm_x, norm_y, 0)
}

/// Frees any C string allocated by Photon Meteor FFI functions.
///
/// # Safety
/// `ptr` must be null or a pointer returned by this library that has not been freed yet.
#[no_mangle]
pub unsafe extern "C" fn photon_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

/// Frees a byte buffer returned by `photon_render_preview_rgba` or `photon_render_original_rgba`.
///
/// # Safety
/// `ptr` and `len` must match a buffer previously returned by this library and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn photon_free_bytes(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        unsafe {
            let _ = Vec::from_raw_parts(ptr, len, len);
        }
    }
}


fn is_ephemeral_camera_path(path: &str) -> bool {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    norm.contains("/camera_captures/")
        || norm.contains("/calib_")
        || norm.contains("/probe_")
        || norm.contains("hdr_probe")
        || norm.contains("calib_stage")
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Decodes at full resolution, runs the lossless 32-band GPU pipeline, and exports to disk.
///
/// # Safety
/// All C string pointers must be valid null-terminated UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn photon_export_photo_json(
    src_path_utf8: *const c_char,
    doc_json_utf8: *const c_char,
    export_opts_json_utf8: *const c_char,
    out_path_utf8: *const c_char,
) -> *mut c_char {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        photon_export_photo_json_inner(
            src_path_utf8,
            doc_json_utf8,
            export_opts_json_utf8,
            out_path_utf8,
        )
    }));
    match result {
        Ok(ptr) => ptr,
        Err(payload) => into_raw_c_string(format!(
            r#"{{"ok":false,"error":{}}}"#,
            serde_json::json!(format!("export panic: {}", panic_payload_message(payload)))
        )),
    }
}

unsafe fn photon_export_photo_json_inner(
    src_path_utf8: *const c_char,
    doc_json_utf8: *const c_char,
    export_opts_json_utf8: *const c_char,
    out_path_utf8: *const c_char,
) -> *mut c_char {
    let (Some(src), Some(doc_s), Some(opts_s), Some(out_s)) = (
        unsafe { from_c_str(src_path_utf8) },
        unsafe { from_c_str(doc_json_utf8) },
        unsafe { from_c_str(export_opts_json_utf8) },
        unsafe { from_c_str(out_path_utf8) },
    ) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid utf8 argument"}"#.to_string());
    };

    let Ok(mut doc) = serde_json::from_str::<EditDocument>(&doc_s) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid edit document json"}"#.to_string());
    };
    let Ok(mut opts) = serde_json::from_str::<ExportOptions>(&opts_s) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid export options json"}"#.to_string());
    };
    if let Some(cs) = opts.color_space {
        doc.print.output_color_space = cs;
    } else {
        opts.color_space = Some(doc.print.output_color_space);
    }

    let t_total = std::time::Instant::now();
    let src_path = Path::new(&src);
    let fp = file_fingerprint(src_path);
    let bin_factor = doc.input.pixel_binning.factor();

    // Round 182: On Android (and for ephemeral camera captures or throttled exports),
    // never retain duplicate full-res decoded/emitted caches in RAM or on disk, and purge
    // stale full-res session buffers before allocating export frames to prevent LMKD kills.
    #[cfg(target_os = "android")]
    let skip_export_caches = true;
    #[cfg(not(target_os = "android"))]
    let skip_export_caches =
        is_ephemeral_camera_path(&src) || photon_core::is_background_throttled();
    if skip_export_caches {
        if let Ok(mut guard) = session().lock() {
            guard.export_decoded_cache = None;
            guard.export_emitted_cache = None;
            #[cfg(target_os = "android")]
            {
                guard.active_fulls.clear();
            }
        }
    }

    // Level 1 cache lookup: share Arc<DecodedImage> zero-copy when caching is enabled.
    let cached_decoded: Option<Arc<DecodedImage>> = if skip_export_caches {
        None
    } else {
        let Ok(guard) = session().lock() else {
            return into_raw_c_string(r#"{"ok":false,"error":"session lock poisoned"}"#.to_string());
        };
        if let Some(ref cur_fp) = fp {
            if let Some(ref c) = guard.export_decoded_cache {
                if &c.fp == cur_fp && c.bin_factor == bin_factor {
                    Some(Arc::clone(&c.decoded))
                } else {
                    None
                }
            } else if guard.active_path.as_deref() == Some(src.as_str()) {
                guard
                    .active_fulls
                    .get(&bin_factor)
                    .and_then(|(lim, img)| if lim.is_none() { Some(Arc::clone(img)) } else { None })
            } else {
                None
            }
        } else {
            None
        }
    };

    let t_dec = std::time::Instant::now();
    let decoded: Arc<DecodedImage> = match cached_decoded {
        Some(d) => d,
        None => match photon_core::run_export_pool(|| {
            decode_image_file_with_binning(src_path, None, bin_factor)
        }) {
            Ok(d) => {
                let arc_d = Arc::new(d);
                if !skip_export_caches {
                    if let (Some(cur_fp), Ok(mut guard)) = (fp.clone(), session().lock()) {
                        guard.export_decoded_cache = Some(CachedFullDecoded {
                            fp: cur_fp,
                            bin_factor,
                            decoded: Arc::clone(&arc_d),
                        });
                        if guard.active_path.as_deref() == Some(src.as_str())
                            && !guard.active_fulls.contains_key(&bin_factor)
                        {
                            guard
                                .active_fulls
                                .insert(bin_factor, (None, Arc::clone(&arc_d)));
                        }
                    }
                }
                arc_d
            }
            Err(e) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(e.to_string())
                ))
            }
        },
    };
    let decode_ms = t_dec.elapsed().as_millis() as u64;

    let need_rgba16 = matches!(opts.format, ExportFormat::Tiff16 | ExportFormat::Png);
    let need_gain_map_grid = matches!(opts.format, ExportFormat::UltraHdrJpeg);
    let need_hdr_linear = false;

    let emitted_hash = hash_emitted_key(&doc);
    let cached_emitted = if skip_export_caches {
        None
    } else {
        let Ok(guard) = session().lock() else {
            return into_raw_c_string(r#"{"ok":false,"error":"session lock poisoned"}"#.to_string());
        };
        if let (Some(ref cur_fp), Some(ref c)) = (&fp, &guard.export_emitted_cache) {
            if &c.fp == cur_fp && c.emitted_hash == emitted_hash {
                load_emitted_cache_entry(c)
            } else {
                None
            }
        } else {
            None
        }
    };

    // Precompute lightweight metadata shell + optional SceneAverage meter luma so we can
    // drop the full-res `decoded` pixel buffer (up to 600MB) BEFORE allocating sensor output buffers.
    let target_luma_override = match doc.print.auto_exposure_mode {
        photon_core::schema::AutoExposureMode::SceneAverage => {
            Some(photon_core::run_export_pool(|| {
                photon_gpu::pipeline::compute_print_lock_restore_target_luma(&decoded, &doc)
            }))
        }
        photon_core::schema::AutoExposureMode::FollowRestore => None,
    };
    let decoded_meta = DecodedImage {
        width: decoded.width,
        height: decoded.height,
        linear_rec2020: Vec::new(),
        is_raw: decoded.is_raw,
        camera_make: decoded.camera_make.clone(),
        camera_model: decoded.camera_model.clone(),
        distortion: decoded.distortion.clone(),
        detected_color_space: decoded.detected_color_space,
    };

    let mut gpu_spectral_ms = 0_u64;
    let sensor_finalize_ms: u64;
    let rendered = if let Some(emitted_full) = cached_emitted {
        drop(decoded);
        let Ok(mut exp_guard) = export_engine_mutex().lock() else {
            return into_raw_c_string(r#"{"ok":false,"error":"export engine lock poisoned"}"#.to_string());
        };
        let engine = match ensure_export_engine(&mut exp_guard) {
            Ok(e) => e,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err)
                ))
            }
        };
        let t_sen = std::time::Instant::now();
        let r = match photon_core::run_export_pool(|| {
            engine.finalize_ideal_sensor_for_export_with_target_luma(
                &decoded_meta,
                &doc,
                &emitted_full,
                need_rgba16,
                need_hdr_linear,
                need_gain_map_grid,
                target_luma_override,
            )
        }) {
            Ok(r) => r,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err.to_string())
                ))
            }
        };
        sensor_finalize_ms = t_sen.elapsed().as_millis() as u64;
        r
    } else {
        let t_gpu = std::time::Instant::now();
        let emitted_full = {
            let Ok(mut exp_guard) = export_engine_mutex().lock() else {
                return into_raw_c_string(r#"{"ok":false,"error":"export engine lock poisoned"}"#.to_string());
            };
            let engine = match ensure_export_engine(&mut exp_guard) {
                Ok(e) => e,
                Err(err) => {
                    return into_raw_c_string(format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        serde_json::json!(err)
                    ))
                }
            };
            match photon_core::run_export_pool(|| engine.render_emitted_full(&decoded, &doc)) {
                Ok(v) => v,
                Err(err) => {
                    return into_raw_c_string(format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        serde_json::json!(err.to_string())
                    ))
                }
            }
        };
        gpu_spectral_ms = t_gpu.elapsed().as_millis() as u64;
        // Drop full-res decoded linear buffer IMMEDIATELY after spectral GPU pass
        // so `decoded` and `rgba8`/`rgba16` are NEVER simultaneously resident in RAM.
        drop(decoded);
        // Save emitted cache with a microsecond-scoped SESSION lock while NOT holding EXPORT_ENGINE.
        if !skip_export_caches {
            if let Some(cur_fp) = fp {
                let entry = save_emitted_cache_entry(cur_fp, emitted_hash, &emitted_full);
                if let Ok(mut guard) = session().lock() {
                    guard.export_emitted_cache = Some(entry);
                }
            }
        }
        if photon_core::has_subpreview_waiter() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let Ok(mut exp_guard) = export_engine_mutex().lock() else {
            return into_raw_c_string(r#"{"ok":false,"error":"export engine lock poisoned"}"#.to_string());
        };
        let engine = match ensure_export_engine(&mut exp_guard) {
            Ok(e) => e,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err)
                ))
            }
        };
        let t_sen = std::time::Instant::now();
        let r = match photon_core::run_export_pool(|| {
            engine.finalize_ideal_sensor_for_export_with_target_luma(
                &decoded_meta,
                &doc,
                &emitted_full,
                need_rgba16,
                need_hdr_linear,
                need_gain_map_grid,
                target_luma_override,
            )
        }) {
            Ok(r) => r,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err.to_string())
                ))
            }
        };
        sensor_finalize_ms = t_sen.elapsed().as_millis() as u64;
        r
    };

    match photon_core::run_export_pool(|| {
        export_rendered_image_ext(
            Some(Path::new(&src)),
            Path::new(&out_s),
            rendered.width,
            rendered.height,
            &rendered.rgba8,
            rendered.rgba16.as_deref(),
            rendered.hdr_linear_rec2020.as_deref(),
            rendered.gain_map_grid.as_ref(),
            &opts,
        )
    }) {
        Ok(mut res) => {
            res.decode_ms = decode_ms;
            res.gpu_spectral_ms = gpu_spectral_ms;
            res.sensor_finalize_ms = sensor_finalize_ms;
            res.total_ms = t_total.elapsed().as_millis() as u64;
            res.fast_dec = photon_core::hdr_merge::is_fast_uncompressed_dng_path(Path::new(&src));
            res.gpu_fast_path = photon_gpu::pipeline::can_use_fused_chromo_absorb(&doc, false);
            into_raw_c_string(
                serde_json::to_string(&res)
                    .unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#)),
            )
        }
        Err(e) => into_raw_c_string(format!(
            r#"{{"ok":false,"error":{}}}"#,
            serde_json::json!(e.to_string())
        )),
    }
}

/// Renders a graded thumbnail PNG for the home gallery without modifying or copying the original file.
///
/// # Safety
/// All C string pointers must be valid null-terminated UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn photon_render_thumbnail_png(
    src_path_utf8: *const c_char,
    doc_json_utf8: *const c_char,
    max_edge: u32,
    out_png_path_utf8: *const c_char,
) -> *mut c_char {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        photon_render_thumbnail_png_inner(
            src_path_utf8,
            doc_json_utf8,
            max_edge,
            out_png_path_utf8,
            false,
        )
    }));
    match result {
        Ok(ptr) => ptr,
        Err(payload) => into_raw_c_string(format!(
            r#"{{"ok":false,"error":{}}}"#,
            serde_json::json!(format!("thumbnail panic: {}", panic_payload_message(payload)))
        )),
    }
}

/// Renders a low-priority background thumbnail using `EXPORT_ENGINE` and `acquire_export_gpu_slot`
/// so export-queue thumbnail refreshes never contend with interactive `SESSION` locks.
///
/// # Safety
/// All C string pointers must be valid null-terminated UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn photon_render_export_thumbnail_png(
    src_path_utf8: *const c_char,
    doc_json_utf8: *const c_char,
    max_edge: u32,
    out_png_path_utf8: *const c_char,
) -> *mut c_char {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        photon_render_thumbnail_png_inner(
            src_path_utf8,
            doc_json_utf8,
            max_edge,
            out_png_path_utf8,
            true,
        )
    }));
    match result {
        Ok(ptr) => ptr,
        Err(payload) => into_raw_c_string(format!(
            r#"{{"ok":false,"error":{}}}"#,
            serde_json::json!(format!("thumbnail panic: {}", panic_payload_message(payload)))
        )),
    }
}

unsafe fn photon_render_thumbnail_png_inner(
    src_path_utf8: *const c_char,
    doc_json_utf8: *const c_char,
    max_edge: u32,
    out_png_path_utf8: *const c_char,
    use_export_engine: bool,
) -> *mut c_char {
    let (Some(src), Some(doc_s), Some(out_s)) = (
        unsafe { from_c_str(src_path_utf8) },
        unsafe { from_c_str(doc_json_utf8) },
        unsafe { from_c_str(out_png_path_utf8) },
    ) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid utf8 argument"}"#.to_string());
    };

    let Ok(doc) = serde_json::from_str::<EditDocument>(&doc_s) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid edit document json"}"#.to_string());
    };
    let bin_factor = doc.input.pixel_binning.factor();
    let decoded = match photon_core::run_throttled_if_enabled(|| {
        decode_image_file_with_binning(
            Path::new(&src),
            Some(max_edge.clamp(120, 600)),
            bin_factor,
        )
    }) {
        Ok(d) => d,
        Err(e) => {
            return into_raw_c_string(format!(
                r#"{{"ok":false,"error":{}}}"#,
                serde_json::json!(e.to_string())
            ))
        }
    };
    if decoded.width == 0 || decoded.height == 0 || decoded.linear_rec2020.is_empty() {
        return into_raw_c_string(r#"{"ok":false,"error":"decoded empty image"}"#.to_string());
    }

    let rendered = if use_export_engine {
        let Ok(mut exp_guard) = export_engine_mutex().lock() else {
            return into_raw_c_string(r#"{"ok":false,"error":"export engine lock poisoned"}"#.to_string());
        };
        let engine = match ensure_export_engine(&mut exp_guard) {
            Ok(e) => e,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err)
                ))
            }
        };
        let _gpu_slot = photon_core::acquire_export_gpu_slot();
        match engine.render_preview_cached(&decoded, 0, &doc, None, None, None, None) {
            Ok(r) => r,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err.to_string())
                ))
            }
        }
    } else {
        let Ok(mut guard) = session().lock() else {
            return into_raw_c_string(r#"{"ok":false,"error":"session lock poisoned"}"#.to_string());
        };
        let engine = match ensure_engine(&mut guard) {
            Ok(e) => e,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err)
                ))
            }
        };
        let _gpu_slot = photon_core::acquire_interactive_gpu_slot();
        match engine.render_preview_cached(&decoded, 0, &doc, None, None, None, None) {
            Ok(r) => r,
            Err(err) => {
                return into_raw_c_string(format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    serde_json::json!(err.to_string())
                ))
            }
        }
    };

    let opts = ExportOptions {
        format: ExportFormat::Png,
        quality: 90,
        keep_metadata: false,
        keep_gps: false,
        color_space: Some(doc.print.output_color_space),
        ..Default::default()
    };
    match export_rendered_image(
        None,
        Path::new(&out_s),
        rendered.width,
        rendered.height,
        &rendered.rgba8,
        None,
        None,
        &opts,
    ) {
        Ok(res) => into_raw_c_string(
            serde_json::to_string(&res)
                .unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#)),
        ),
        Err(e) => into_raw_c_string(format!(
            r#"{{"ok":false,"error":{}}}"#,
            serde_json::json!(e.to_string())
        )),
    }
}


/// Ultra-fast in-memory camera sub-preview render (~240px short side, 2fps) with a lightplate preset.
/// Converts raw RGBA8 camera frame directly into linear Rec.2020 and runs the GPU spectral pipeline
/// without touching the active editor photo session.
#[no_mangle]
pub extern "C" fn photon_render_camera_subpreview_rgba(
    rgba_ptr: *const u8,
    src_w: u32,
    src_h: u32,
    doc_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        photon_render_camera_subpreview_rgba_inner(
            rgba_ptr,
            src_w,
            src_h,
            doc_json_utf8,
            out_w,
            out_h,
            out_len,
        )
    }))
    .unwrap_or(std::ptr::null_mut())
}

fn photon_render_camera_subpreview_rgba_inner(
    rgba_ptr: *const u8,
    src_w: u32,
    src_h: u32,
    doc_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    if rgba_ptr.is_null() || src_w == 0 || src_h == 0 || src_w > 1024 || src_h > 1024 {
        return std::ptr::null_mut();
    }
    let Some(doc_str) = (unsafe { from_c_str(doc_json_utf8) }) else {
        return std::ptr::null_mut();
    };
    static SUBPREVIEW_DOC_CACHE: OnceLock<Mutex<Option<(String, EditDocument)>>> = OnceLock::new();
    let doc = {
        let cache = SUBPREVIEW_DOC_CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cache.lock() {
            if let Some((cached_json, cached_doc)) = guard.as_ref() {
                if cached_json == &doc_str {
                    cached_doc.clone()
                } else {
                    let Ok(parsed) = serde_json::from_str::<EditDocument>(&doc_str) else {
                        return std::ptr::null_mut();
                    };
                    *guard = Some((doc_str, parsed.clone()));
                    parsed
                }
            } else {
                let Ok(parsed) = serde_json::from_str::<EditDocument>(&doc_str) else {
                    return std::ptr::null_mut();
                };
                *guard = Some((doc_str, parsed.clone()));
                parsed
            }
        } else {
            let Ok(parsed) = serde_json::from_str::<EditDocument>(&doc_str) else {
                return std::ptr::null_mut();
            };
            parsed
        }
    };
    let px_count = (src_w as usize) * (src_h as usize);
    let rgba_slice = unsafe { std::slice::from_raw_parts(rgba_ptr, px_count * 4) };

    static SRGB_U8_LIN_LUT: OnceLock<[f32; 256]> = OnceLock::new();
    let srgb_lut = SRGB_U8_LIN_LUT.get_or_init(|| {
        let mut lut = [0.0_f32; 256];
        for i in 0..256 {
            let s = (i as f32) / 255.0;
            lut[i] = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
        }
        lut
    });

    // Exact sRGB EOTF via precomputed 256-entry LUT (zero per-pixel powf overhead).
    let mut linear_rec2020 = Vec::with_capacity(px_count);
    for px in rgba_slice.chunks_exact(4) {
        let r = srgb_lut[px[0] as usize];
        let g = srgb_lut[px[1] as usize];
        let b = srgb_lut[px[2] as usize];
        // Linear sRGB -> Linear Rec.2020 (D65)
        let r2020 = (0.6274039 * r + 0.3292830 * g + 0.0433131 * b).max(0.0);
        let g2020 = (0.0690973 * r + 0.9195404 * g + 0.0113623 * b).max(0.0);
        let b2020 = (0.0163914 * r + 0.0880133 * g + 0.8955953 * b).max(0.0);
        linear_rec2020.push([r2020, g2020, b2020]);
    }

    // Sub-preview input comes from an 8-bit SDR YUV frame whose ISP S-curve was removed
    // (`[0.0, 1.0]` linear), whereas SpectralGpuEngine's AgX DRT expects scene-referred
    // dynamic range (deep blacks < 0.002 and highlight headroom > 1.0). Restore natural
    // black-to-white contrast on the sub-preview while preserving mid-gray (0.184) & hue.
    if px_count >= 16 {
        let stride = (px_count / 2048).max(1);
        let mut lumas = Vec::with_capacity((px_count / stride) + 1);
        for p in linear_rec2020.iter().step_by(stride) {
            let y = 0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2];
            lumas.push(y);
        }
        lumas.sort_by(|a, b| a.total_cmp(b));
        let p02 = lumas[lumas.len() / 50];
        let black_floor = if p02 > 0.0025 {
            ((p02 - 0.0015) * 0.65).clamp(0.0, 0.022)
        } else {
            0.0
        };
        // Precomputed 1025-entry piecewise-linear contrast LUT over y_sub in [0.0, 1.0]
        // (replaces per-pixel powf(1.22/1.38) on the sub-preview hot path).
        static SUB_CONTRAST_LUT: OnceLock<[f32; 1025]> = OnceLock::new();
        let contrast_lut = SUB_CONTRAST_LUT.get_or_init(|| {
            let mut lut = [0.0_f32; 1025];
            for i in 0..=1024 {
                let y_sub = ((i as f32) / 1024.0).max(1e-6);
                let s = y_sub / 0.184;
                let s_out = if s <= 1.0 {
                    s.powf(1.22)
                } else {
                    s.powf(1.38)
                };
                lut[i] = s_out * 0.184;
            }
            lut
        });
        let inv_span = 1.0 / (1.0 - black_floor).max(0.5);
        for p in &mut linear_rec2020 {
            let y = 0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2];
            if y > 1e-6 {
                let y_sub = ((y - black_floor).max(0.0) * inv_span).clamp(0.0, 1.0);
                let pos = y_sub * 1024.0;
                let idx = (pos as usize).min(1023);
                let frac = pos - (idx as f32);
                let y_out = contrast_lut[idx] + (contrast_lut[idx + 1] - contrast_lut[idx]) * frac;
                let scale = (y_out / y).clamp(0.0, 4.0);
                p[0] *= scale;
                p[1] *= scale;
                p[2] *= scale;
            }
        }
    }

    let decoded = DecodedImage {
        width: src_w,
        height: src_h,
        linear_rec2020,
        is_raw: false,
        camera_make: None,
        camera_model: None,
        distortion: None,
        detected_color_space: None,
    };

    // Dedicated lightweight GPU engine for 2fps camera sub-preview so it NEVER contends
    // with `session().lock()` held by background full-resolution exports.
    static SUBPREVIEW_ENGINE: OnceLock<Mutex<Option<SpectralGpuEngine>>> = OnceLock::new();
    let engine_mutex = SUBPREVIEW_ENGINE.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = engine_mutex.lock() else {
        return std::ptr::null_mut();
    };
    if guard.is_none() {
        let Ok(eng) = SpectralGpuEngine::new() else {
            return std::ptr::null_mut();
        };
        *guard = Some(eng);
    }
    let Some(engine) = guard.as_ref() else {
        return std::ptr::null_mut();
    };
    // Use a monotonic unique image_id in high bit space so each sub-preview frame uploads fresh pixels
    // without colliding with editor preview_gen_id.
    static SUBPREVIEW_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SUBPREVIEW_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sub_img_id = 0xD000_0000_0000_0000_u64 | (seq & 0x0FFF_FFFF_FFFF_FFFF);

    let in_gain = compute_input_meter_gain(&decoded, &doc);
    // Preempt any waiting background export tiles so live camera sub-preview always stays
    // responsive while never overlapping two Vulkan compute submissions.
    let _sub_gpu_slot = photon_core::acquire_subpreview_gpu_slot();
    match engine.render_preview_cached_fast_stream(
        &decoded,
        sub_img_id,
        &doc,
        Some(in_gain),
        None,
        None,
        Some(src_w.min(src_h)),
    ) {
        Ok(out) => {
            if !out_w.is_null() {
                unsafe { *out_w = out.width };
            }
            if !out_h.is_null() {
                unsafe { *out_h = out.height };
            }
            vec_into_raw_bytes(out.rgba8, out_len)
        }
        Err(_) => std::ptr::null_mut(),
    }
}


/// Aligns and merges 1..=4 RAW DNG frames into a single denoised HDR DNG at `out_dng_path_utf8`.
/// `frame_paths_json_utf8` is a JSON array of file paths (index 0 = reference 0-EV ZSL frame).
/// Returns a JSON string matching `HdrMergeReport` (caller must free with `photon_free_string`).
#[no_mangle]
pub extern "C" fn photon_merge_hdr_dng_burst(
    frame_paths_json_utf8: *const c_char,
    out_dng_path_utf8: *const c_char,
    max_extend_stops: f32,
) -> *mut c_char {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        photon_merge_hdr_dng_burst_inner(frame_paths_json_utf8, out_dng_path_utf8, max_extend_stops)
    }));
    match result {
        Ok(ptr) => ptr,
        Err(payload) => into_raw_c_string(format!(
            r#"{{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":{}}}"#,
            serde_json::json!(format!("hdr merge panic: {}", panic_payload_message(payload)))
        )),
    }
}

fn photon_merge_hdr_dng_burst_inner(
    frame_paths_json_utf8: *const c_char,
    out_dng_path_utf8: *const c_char,
    max_extend_stops: f32,
) -> *mut c_char {
    let (Some(paths_json), Some(out_path_s)) = (
        unsafe { from_c_str(frame_paths_json_utf8) },
        unsafe { from_c_str(out_dng_path_utf8) },
    ) else {
        return into_raw_c_string(
            r#"{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":"invalid utf8 argument"}"#.to_string(),
        );
    };

    #[derive(serde::Deserialize)]
    struct HdrBurstPayload {
        paths: Vec<String>,
        #[serde(default)]
        exposure_products: Option<Vec<f32>>,
        #[serde(default)]
        dynamic_white_levels: Option<Vec<Option<u32>>>,
        #[serde(default)]
        noise_profiles: Option<Vec<Option<Vec<[f64; 2]>>>>,
        #[serde(default)]
        ois_shifts_px: Option<Vec<Option<[f32; 2]>>>,
        #[serde(default)]
        rolling_shutter_skew_ns: Option<Vec<Option<i64>>>,
    }
    let (path_strings, exp_products, extra_meta) = if let Ok(v) = serde_json::from_str::<Vec<String>>(&paths_json) {
        (v, None, None)
    } else if let Ok(p) = serde_json::from_str::<HdrBurstPayload>(&paths_json) {
        let has_extra = p.dynamic_white_levels.is_some()
            || p.noise_profiles.is_some()
            || p.ois_shifts_px.is_some()
            || p.rolling_shutter_skew_ns.is_some();
        let meta = if has_extra {
            Some(photon_core::hdr_merge::HdrBurstExtraMeta {
                dynamic_white_levels: p.dynamic_white_levels,
                noise_profiles: p.noise_profiles,
                ois_shifts_px: p.ois_shifts_px,
                rolling_shutter_skew_ns: p.rolling_shutter_skew_ns,
            })
        } else {
            None
        };
        (p.paths, p.exposure_products, meta)
    } else {
        return into_raw_c_string(
            r#"{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":"invalid frame_paths json"}"#.to_string(),
        );
    };

    let paths: Vec<&Path> = path_strings.iter().map(|s| Path::new(s.as_str())).collect();
    let report = photon_core::run_throttled_if_enabled(|| {
        photon_core::hdr_merge::merge_raw_dng_burst_with_meta(
            &paths,
            exp_products.as_deref(),
            extra_meta.as_ref(),
            Path::new(&out_path_s),
            max_extend_stops,
        )
    });
    let json = serde_json::to_string(&report).unwrap_or_else(|_| {
        r#"{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":"serialization error"}"#.to_string()
    });
    into_raw_c_string(json)
}

/// Round 149: Aligns and merges a multi-frame JPEG HDR burst (e.g. 4x 0EV + 1x +EV + 1..3x -EV)
/// into a standard single-channel 32-bit float RGGB Bayer `.pmdng` (`PMHDRv3`) at `out_dng_path_utf8`.
/// `frame_paths_json_utf8` is a JSON array or `{"paths":[...],"exposure_products":[...]}` payload.
/// Returns a JSON string matching `HdrMergeReport` (caller must free with `photon_free_string`).
#[no_mangle]
pub extern "C" fn photon_merge_hdr_jpeg_burst_to_pmdng(
    frame_paths_json_utf8: *const c_char,
    out_dng_path_utf8: *const c_char,
    max_extend_stops: f32,
) -> *mut c_char {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        photon_merge_hdr_jpeg_burst_to_pmdng_inner(
            frame_paths_json_utf8,
            out_dng_path_utf8,
            max_extend_stops,
        )
    }));
    match result {
        Ok(ptr) => ptr,
        Err(payload) => into_raw_c_string(format!(
            r#"{{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":{}}}"#,
            serde_json::json!(format!(
                "jpeg hdr merge panic: {}",
                panic_payload_message(payload)
            ))
        )),
    }
}

fn photon_merge_hdr_jpeg_burst_to_pmdng_inner(
    frame_paths_json_utf8: *const c_char,
    out_dng_path_utf8: *const c_char,
    max_extend_stops: f32,
) -> *mut c_char {
    let (Some(paths_json), Some(out_path_s)) = (
        unsafe { from_c_str(frame_paths_json_utf8) },
        unsafe { from_c_str(out_dng_path_utf8) },
    ) else {
        return into_raw_c_string(
            r#"{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":"invalid utf8 argument"}"#.to_string(),
        );
    };

    #[derive(serde::Deserialize)]
    struct HdrBurstPayload {
        paths: Vec<String>,
        #[serde(default)]
        exposure_products: Option<Vec<f32>>,
    }
    let (path_strings, exp_products) = if let Ok(v) = serde_json::from_str::<Vec<String>>(&paths_json) {
        (v, None)
    } else if let Ok(p) = serde_json::from_str::<HdrBurstPayload>(&paths_json) {
        (p.paths, p.exposure_products)
    } else {
        return into_raw_c_string(
            r#"{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":"invalid frame_paths json"}"#.to_string(),
        );
    };

    let paths: Vec<&Path> = path_strings.iter().map(|s| Path::new(s.as_str())).collect();
    let report = photon_core::run_throttled_if_enabled(|| {
        photon_core::jpeg_hdr_merge::merge_jpeg_burst_to_pmdng(
            &paths,
            exp_products.as_deref(),
            Path::new(&out_path_s),
            max_extend_stops,
        )
    });
    let json = serde_json::to_string(&report).unwrap_or_else(|_| {
        r#"{"ok":false,"input_frames":0,"merged_frames":0,"dropped_frames":0,"headroom_stops":0.0,"error":"serialization error"}"#.to_string()
    });
    into_raw_c_string(json)
}


static DOUBLE_EXPOSURE_SESSION: std::sync::OnceLock<
    std::sync::Mutex<Option<photon_core::double_exposure::DoubleExposureSession>>,
> = std::sync::OnceLock::new();

fn double_exposure_store(
) -> &'static std::sync::Mutex<Option<photon_core::double_exposure::DoubleExposureSession>> {
    DOUBLE_EXPOSURE_SESSION.get_or_init(|| std::sync::Mutex::new(None))
}

/// Opens an interactive Double Exposure preview session from two image files.
/// Returns JSON: {"ok": true, "primary_width": w, "primary_height": h, "secondary_width": sw, "secondary_height": sh}
/// Caller must free the returned string with `photon_free_string`.
#[no_mangle]
pub unsafe extern "C" fn photon_double_exposure_open_json(
    primary_path_utf8: *const c_char,
    secondary_path_utf8: *const c_char,
    preview_long_edge: u32,
    primary_quarter_turns: i32,
    secondary_quarter_turns: i32,
) -> *mut c_char {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(p_path), Some(s_path)) = (
            unsafe { from_c_str(primary_path_utf8) },
            unsafe { from_c_str(secondary_path_utf8) },
        ) else {
            return r#"{"ok":false,"error":"invalid utf8 path"}"#.to_string();
        };
        match photon_core::double_exposure::DoubleExposureSession::from_paths(
            Path::new(&p_path),
            Path::new(&s_path),
            preview_long_edge,
            primary_quarter_turns,
            secondary_quarter_turns,
        ) {
            Ok(session) => {
                let pw = session.primary_w;
                let ph = session.primary_h;
                let sw = session.secondary_w;
                let sh = session.secondary_h;
                if let Ok(mut guard) = double_exposure_store().lock() {
                    *guard = Some(session);
                }
                serde_json::json!({
                    "ok": true,
                    "primary_width": pw,
                    "primary_height": ph,
                    "secondary_width": sw,
                    "secondary_height": sh,
                })
                .to_string()
            }
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
        }
    }));
    match res {
        Ok(s) => into_raw_c_string(s),
        Err(payload) => into_raw_c_string(
            serde_json::json!({
                "ok": false,
                "error": format!("double exposure open panic: {}", panic_payload_message(payload))
            })
            .to_string(),
        ),
    }
}

/// Releases the active Double Exposure preview session from memory.
#[no_mangle]
pub extern "C" fn photon_double_exposure_close() {
    if let Ok(mut guard) = double_exposure_store().lock() {
        *guard = None;
    }
}

/// Renders preview RGBA8 for the active Double Exposure session (NO lightplate, Projection latitude applied).
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_double_exposure_render_preview_rgba(
    params_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let params: photon_core::double_exposure::DoubleExposureParams =
            match unsafe { from_c_str(params_json_utf8) } {
                Some(s) if !s.trim().is_empty() => serde_json::from_str(&s).unwrap_or_default(),
                _ => Default::default(),
            };
        let guard = match double_exposure_store().lock() {
            Ok(g) => g,
            Err(_) => return std::ptr::null_mut(),
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let (w, h, rgba) = session.render_preview_rgba(&params);
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() {
            unsafe { *out_w = w };
        }
        if !out_h.is_null() {
            unsafe { *out_h = h };
        }
        if !out_len.is_null() {
            unsafe { *out_len = len };
        }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Runs full-resolution Double Exposure merge and writes a 32-bit IEEE float `.pmdng` file.
/// Caller must free the returned string with `photon_free_string`.
#[no_mangle]
pub unsafe extern "C" fn photon_double_exposure_merge_to_pmdng_json(
    primary_path_utf8: *const c_char,
    secondary_path_utf8: *const c_char,
    output_path_utf8: *const c_char,
    params_json_utf8: *const c_char,
) -> *mut c_char {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(p_path), Some(s_path), Some(o_path)) = (
            unsafe { from_c_str(primary_path_utf8) },
            unsafe { from_c_str(secondary_path_utf8) },
            unsafe { from_c_str(output_path_utf8) },
        ) else {
            return r#"{"ok":false,"error":"invalid utf8 path"}"#.to_string();
        };
        let params: photon_core::double_exposure::DoubleExposureParams =
            match unsafe { from_c_str(params_json_utf8) } {
                Some(s) if !s.trim().is_empty() => serde_json::from_str(&s).unwrap_or_default(),
                _ => Default::default(),
            };
        match photon_core::double_exposure::merge_double_exposure_to_pmdng(
            Path::new(&p_path),
            Path::new(&s_path),
            Path::new(&o_path),
            &params,
        ) {
            Ok(report) => serde_json::to_string(&report)
                .unwrap_or_else(|e| serde_json::json!({ "ok": false, "error": e.to_string() }).to_string()),
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
        }
    }));
    match res {
        Ok(s) => into_raw_c_string(s),
        Err(payload) => into_raw_c_string(
            serde_json::json!({
                "ok": false,
                "error": format!("double exposure merge panic: {}", panic_payload_message(payload))
            })
            .to_string(),
        ),
    }
}


static RAW_ENGINEER_SESSION: std::sync::OnceLock<
    std::sync::Mutex<Option<photon_core::raw_engineer::RawEngineerSession>>,
> = std::sync::OnceLock::new();

fn raw_engineer_store(
) -> &'static std::sync::Mutex<Option<photon_core::raw_engineer::RawEngineerSession>> {
    RAW_ENGINEER_SESSION.get_or_init(|| std::sync::Mutex::new(None))
}

/// Opens an interactive Raw Engineer preview session from a project JSON spec.
/// Returns JSON: {"ok": true, "canvas_width": w, "canvas_height": h, "plate_count": n}
/// Caller must free the returned string with `photon_free_string`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_open_json(
    project_json_utf8: *const c_char,
    preview_long_edge: u32,
) -> *mut c_char {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(proj_str) = (unsafe { from_c_str(project_json_utf8) }) else {
            return r#"{"ok":false,"error":"invalid utf8 project json"}"#.to_string();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(e) => return serde_json::json!({ "ok": false, "error": format!("parse project json: {e}") }).to_string(),
        };
        match photon_core::raw_engineer::RawEngineerSession::open_from_project(&project, preview_long_edge) {
            Ok(session) => {
                let cw = session.canvas_w;
                let ch = session.canvas_h;
                let count = session.plate_count();
                if let Ok(mut guard) = raw_engineer_store().lock() {
                    *guard = Some(session);
                }
                serde_json::json!({
                    "ok": true,
                    "canvas_width": cw,
                    "canvas_height": ch,
                    "plate_count": count,
                })
                .to_string()
            }
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
        }
    }));
    match res {
        Ok(s) => into_raw_c_string(s),
        Err(payload) => into_raw_c_string(
            serde_json::json!({
                "ok": false,
                "error": format!("raw engineer open panic: {}", panic_payload_message(payload))
            })
            .to_string(),
        ),
    }
}

/// Releases the active Raw Engineer preview session from memory.
#[no_mangle]
pub extern "C" fn photon_re_close() {
    if let Ok(mut guard) = raw_engineer_store().lock() {
        *guard = None;
    }
}

/// Rebakes a single plate's 8-bit 12EV proxy inside the active Raw Engineer session after editing its energy curve.
/// Returns 1 on success, 0 otherwise.
#[no_mangle]
pub unsafe extern "C" fn photon_re_update_plate_curve_json(
    plate_id_utf8: *const c_char,
    curve_json_utf8: *const c_char,
) -> i32 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(plate_id), Some(curve_str)) = (
            unsafe { from_c_str(plate_id_utf8) },
            unsafe { from_c_str(curve_json_utf8) },
        ) else {
            return 0;
        };
        let curve: photon_core::schema::Curve1D = match serde_json::from_str(&curve_str) {
            Ok(c) => c,
            Err(_) => return 0,
        };
        let Ok(mut guard) = raw_engineer_store().lock() else {
            return 0;
        };
        let Some(session) = guard.as_mut() else {
            return 0;
        };
        if session.update_plate_curve(&plate_id, &curve) { 1 } else { 0 }
    }));
    res.unwrap_or(0)
}

/// Renders a filtered 8-bit 12EV preview for the active Raw Engineer session:
/// - `solo_plate_id_utf8`: optional plate ID to render solo (pass null or empty to disable).
/// - `stop_plate_id_utf8`: optional plate ID to preview up to (pass null or empty to disable).
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_render_filtered_preview_rgba(
    project_json_utf8: *const c_char,
    solo_plate_id_utf8: *const c_char,
    stop_plate_id_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(proj_str) = (unsafe { from_c_str(project_json_utf8) }) else {
            return std::ptr::null_mut();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(_) => return std::ptr::null_mut(),
        };
        let solo_opt = unsafe { from_c_str(solo_plate_id_utf8) }.filter(|s| !s.is_empty());
        let stop_opt = unsafe { from_c_str(stop_plate_id_utf8) }.filter(|s| !s.is_empty());
        let Ok(guard) = raw_engineer_store().lock() else {
            return std::ptr::null_mut();
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let (w, h, rgba) = session.render_filtered_preview_rgba(
            &project,
            solo_opt.as_deref(),
            stop_opt.as_deref(),
        );
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() { unsafe { *out_w = w }; }
        if !out_h.is_null() { unsafe { *out_h = h }; }
        if !out_len.is_null() { unsafe { *out_len = len }; }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Renders a square center-cropped RGBA8888 thumbnail for a single plate in the active Raw Engineer session.
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_render_plate_thumbnail_rgba(
    plate_id_utf8: *const c_char,
    size: u32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(plate_id) = (unsafe { from_c_str(plate_id_utf8) }) else {
            return std::ptr::null_mut();
        };
        let Ok(guard) = raw_engineer_store().lock() else {
            return std::ptr::null_mut();
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let Some((w, h, rgba)) = session.render_plate_thumbnail_rgba(&plate_id, size) else {
            return std::ptr::null_mut();
        };
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() { unsafe { *out_w = w }; }
        if !out_h.is_null() { unsafe { *out_h = h }; }
        if !out_len.is_null() { unsafe { *out_len = len }; }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Renders the fast 8-bit 12EV main preview for the active Raw Engineer session.
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_render_main_preview_rgba(
    project_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(proj_str) = (unsafe { from_c_str(project_json_utf8) }) else {
            return std::ptr::null_mut();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(_) => return std::ptr::null_mut(),
        };
        let Ok(guard) = raw_engineer_store().lock() else {
            return std::ptr::null_mut();
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let (w, h, rgba) = session.render_main_preview_rgba(&project);
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() { unsafe { *out_w = w }; }
        if !out_h.is_null() { unsafe { *out_h = h }; }
        if !out_len.is_null() { unsafe { *out_len = len }; }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Renders real float32 RAW preview for a single plate's Energy Curve editor (12 EV latitude).
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_render_plate_curve_raw_rgba(
    project_json_utf8: *const c_char,
    plate_id_utf8: *const c_char,
    curve_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(proj_str), Some(plate_id), Some(curve_str)) = (
            unsafe { from_c_str(project_json_utf8) },
            unsafe { from_c_str(plate_id_utf8) },
            unsafe { from_c_str(curve_json_utf8) },
        ) else {
            return std::ptr::null_mut();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(_) => return std::ptr::null_mut(),
        };
        let curve: photon_core::schema::Curve1D = match serde_json::from_str(&curve_str) {
            Ok(c) => c,
            Err(_) => return std::ptr::null_mut(),
        };
        let Ok(guard) = raw_engineer_store().lock() else {
            return std::ptr::null_mut();
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let Some((w, h, rgba)) = session.render_plate_curve_raw_preview(&project, &plate_id, &curve) else {
            return std::ptr::null_mut();
        };
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() { unsafe { *out_w = w }; }
        if !out_h.is_null() { unsafe { *out_h = h }; }
        if !out_len.is_null() { unsafe { *out_len = len }; }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Renders real float32 RAW preview for a Group's spectral absorption filter curve editor.
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_render_group_filter_raw_rgba(
    project_json_utf8: *const c_char,
    group_id_utf8: *const c_char,
    curve_json_utf8: *const c_char,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(proj_str), Some(group_id), Some(curve_str)) = (
            unsafe { from_c_str(project_json_utf8) },
            unsafe { from_c_str(group_id_utf8) },
            unsafe { from_c_str(curve_json_utf8) },
        ) else {
            return std::ptr::null_mut();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(_) => return std::ptr::null_mut(),
        };
        let curve: photon_core::schema::Curve1D = match serde_json::from_str(&curve_str) {
            Ok(c) => c,
            Err(_) => return std::ptr::null_mut(),
        };
        let Ok(guard) = raw_engineer_store().lock() else {
            return std::ptr::null_mut();
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let Some((w, h, rgba)) = session.render_group_filter_raw_preview(&project, &group_id, &curve) else {
            return std::ptr::null_mut();
        };
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() { unsafe { *out_w = w }; }
        if !out_h.is_null() { unsafe { *out_h = h }; }
        if !out_len.is_null() { unsafe { *out_len = len }; }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Renders an isolated preview containing ONLY the child plates of `group_id`
/// (with `apply_masks != 0` applying the group's cutout masks + mask_strength,
/// or `apply_masks == 0` rendering the unmasked group plates for MagicTouch segmentation).
/// Caller must free the returned buffer with `photon_free_bytes`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_render_group_isolated_rgba(
    project_json_utf8: *const c_char,
    group_id_utf8: *const c_char,
    apply_masks: u8,
    out_w: *mut u32,
    out_h: *mut u32,
    out_len: *mut usize,
) -> *mut u8 {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(proj_str), Some(group_id)) = (
            unsafe { from_c_str(project_json_utf8) },
            unsafe { from_c_str(group_id_utf8) },
        ) else {
            return std::ptr::null_mut();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(_) => return std::ptr::null_mut(),
        };
        let Ok(guard) = raw_engineer_store().lock() else {
            return std::ptr::null_mut();
        };
        let Some(session) = guard.as_ref() else {
            return std::ptr::null_mut();
        };
        let Some((w, h, rgba)) =
            session.render_group_isolated_preview(&project, &group_id, apply_masks != 0)
        else {
            return std::ptr::null_mut();
        };
        if rgba.is_empty() {
            return std::ptr::null_mut();
        }
        let mut boxed = rgba.into_boxed_slice();
        let len = boxed.len();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        if !out_w.is_null() { unsafe { *out_w = w }; }
        if !out_h.is_null() { unsafe { *out_h = h }; }
        if !out_len.is_null() { unsafe { *out_len = len }; }
        ptr
    }));
    res.unwrap_or(std::ptr::null_mut())
}

/// Runs strip-chunked full-resolution Raw Engineer export and writes a standard 1-ch 32-bit float Bayer `.pmdng`.
/// Caller must free the returned string with `photon_free_string`.
#[no_mangle]
pub unsafe extern "C" fn photon_re_export_to_pmdng_json(
    project_json_utf8: *const c_char,
    output_path_utf8: *const c_char,
) -> *mut c_char {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Some(proj_str), Some(out_path)) = (
            unsafe { from_c_str(project_json_utf8) },
            unsafe { from_c_str(output_path_utf8) },
        ) else {
            return r#"{"ok":false,"error":"invalid utf8 argument"}"#.to_string();
        };
        let project: photon_core::raw_engineer::ReProjectSpec = match serde_json::from_str(&proj_str) {
            Ok(p) => p,
            Err(e) => return serde_json::json!({ "ok": false, "error": format!("parse project json: {e}") }).to_string(),
        };
        match photon_core::raw_engineer::export_raw_engineer_to_pmdng(&project, Path::new(&out_path)) {
            Ok(report) => serde_json::to_string(&report)
                .unwrap_or_else(|e| serde_json::json!({ "ok": false, "error": e.to_string() }).to_string()),
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
        }
    }));
    match res {
        Ok(s) => into_raw_c_string(s),
        Err(payload) => into_raw_c_string(
            serde_json::json!({
                "ok": false,
                "error": format!("raw engineer export panic: {}", panic_payload_message(payload))
            })
            .to_string(),
        ),
    }
}


/// Generates the built-in 32-bit IEEE float Rec.2020 `.pmdng` reference chart at `output_path_utf8`.
///
/// # Safety
/// `output_path_utf8` must be a valid null-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn photon_generate_reference_pmdng(
    output_path_utf8: *const c_char,
) -> *mut c_char {
    let Some(out_str) = (unsafe { from_c_str(output_path_utf8) }) else {
        return into_raw_c_string(r#"{"ok":false,"error":"invalid utf8 path"}"#.to_string());
    };
    match photon_core::reference_chart::generate_reference_chart_pmdng(Path::new(&out_str)) {
        Ok((w, h)) => into_raw_c_string(format!(r#"{{"ok":true,"width":{w},"height":{h}}}"#)),
        Err(e) => {
            let msg = serde_json::to_string(&e.to_string()).unwrap_or_else(|_| "\"error\"".to_string());
            into_raw_c_string(format!(r#"{{"ok":false,"error":{msg}}}"#))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn optional_raw_ffi_preview_eyedropper_and_ultrahdr_export() {
        let Some(arw_path) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        let c_path = CString::new(arw_path.to_str().unwrap()).unwrap();
        let open_ptr = unsafe { photon_open_photo_json(c_path.as_ptr(), 1200) };
        let open_json = unsafe { CStr::from_ptr(open_ptr).to_str().unwrap().to_owned() };
        unsafe { photon_free_string(open_ptr) };
        let open_val: serde_json::Value = serde_json::from_str(&open_json).unwrap();
        assert_eq!(open_val["ok"], true);

        let mut doc = EditDocument::default();
        if open_val["has_distortion"] == true {
            doc.print.distortion_strength = 0.5;
        }
        let c_doc = CString::new(serde_json::to_string(&doc).unwrap()).unwrap();

        let t0 = Instant::now();
        let mut pw = 0_u32;
        let mut ph = 0_u32;
        let mut plen = 0_usize;
        let prev_ptr = unsafe { photon_render_preview_rgba(c_doc.as_ptr(), &mut pw, &mut ph, &mut plen) };
        assert!(!prev_ptr.is_null() && plen == (pw as usize) * (ph as usize) * 4);
        unsafe { photon_free_bytes(prev_ptr, plen) };
        let preview_ms = t0.elapsed().as_millis();

        let nm = photon_sample_eyedropper_nm(0.5, 0.5);
        assert!((380.0..=780.0).contains(&nm), "unexpected wavelength {nm}");

        let tmp_dir = std::env::temp_dir().join("photon_meteor_e2e_ffi");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let thumb_path = tmp_dir.join("thumb.png");
        let c_thumb = CString::new(thumb_path.to_str().unwrap()).unwrap();
        let thumb_ptr = unsafe {
            photon_render_thumbnail_png(c_path.as_ptr(), c_doc.as_ptr(), 360, c_thumb.as_ptr())
        };
        let thumb_json = unsafe { CStr::from_ptr(thumb_ptr).to_str().unwrap().to_owned() };
        unsafe { photon_free_string(thumb_ptr) };
        let thumb_val: serde_json::Value = serde_json::from_str(&thumb_json).unwrap();
        assert_eq!(thumb_val["ok"], true);
        assert!(thumb_path.exists());

        // Full-resolution tiled pipeline export to Ultra HDR JPEG with EXIF & stripped GPS
        let out_uhdr = tmp_dir.join("sample_full_uhdr.jpg");
        let c_out = CString::new(out_uhdr.to_str().unwrap()).unwrap();
        let opts = ExportOptions {
            format: ExportFormat::UltraHdrJpeg,
            quality: 92,
            keep_metadata: true,
            keep_gps: false,
            color_space: Some(photon_core::schema::OutputColorSpace::SRgb),
            ..Default::default()
        };
        let c_opts = CString::new(serde_json::to_string(&opts).unwrap()).unwrap();
        let t_exp = Instant::now();
        let exp_ptr = unsafe {
            photon_export_photo_json(c_path.as_ptr(), c_doc.as_ptr(), c_opts.as_ptr(), c_out.as_ptr())
        };
        let exp_json = unsafe { CStr::from_ptr(exp_ptr).to_str().unwrap().to_owned() };
        unsafe { photon_free_string(exp_ptr) };
        let exp_ms = t_exp.elapsed().as_millis();
        let exp_val: serde_json::Value = serde_json::from_str(&exp_json).unwrap();
        assert_eq!(exp_val["ok"], true, "export failed: {exp_json}");

        let bytes = std::fs::read(&out_uhdr).unwrap();
        assert!(bytes.windows(6).any(|w| w == b"hdrgm:"));
        assert!(bytes.windows(4).any(|w| w == b"MPF\0"));
        assert!(bytes.windows(2).filter(|w| *w == [0xFF, 0xD8]).count() >= 2);
        println!(
            "[E2E RAW] preview({pw}x{ph})={preview_ms}ms, full_export({}x{})={exp_ms}ms, uhdr_bytes={}",
            exp_val["width"], exp_val["height"], bytes.len()
        );

        // Verify GainMap length is strictly < 100 KB (< 0.1 MB)
        let second_soi = bytes
            .windows(2)
            .enumerate()
            .filter_map(|(i, w)| (i > 0 && w == [0xFF, 0xD8]).then_some(i))
            .next()
            .expect("second SOI");
        let gain_map_len = bytes.len() - second_soi;
        assert!(
            gain_map_len < 100_000,
            "Ultra HDR GainMap too large: {gain_map_len} bytes"
        );

        // Verify SDR JPEG Q90 and Q99 sizes are reasonable (4:2:0 + optimal Huffman)
        for (q, max_expected) in [(90_u8, 6_000_000_usize), (99_u8, 15_000_000_usize)] {
            let out_sdr = tmp_dir.join(format!("sample_q{q}.jpg"));
            let c_sdr = CString::new(out_sdr.to_str().unwrap()).unwrap();
            let sdr_opts = ExportOptions {
                format: ExportFormat::Jpeg,
                quality: q,
                keep_metadata: true,
                keep_gps: false,
                color_space: None,
                ..Default::default()
            };
            let c_sdr_opts = CString::new(serde_json::to_string(&sdr_opts).unwrap()).unwrap();
            let t_cached = Instant::now();
            let p_sdr = unsafe {
                photon_export_photo_json(
                    c_path.as_ptr(),
                    c_doc.as_ptr(),
                    c_sdr_opts.as_ptr(),
                    c_sdr.as_ptr(),
                )
            };
            let sdr_json = unsafe { CStr::from_ptr(p_sdr).to_str().unwrap().to_owned() };
            unsafe { photon_free_string(p_sdr) };
            let cached_ms = t_cached.elapsed().as_millis();
            let sdr_val: serde_json::Value = serde_json::from_str(&sdr_json).unwrap();
            assert_eq!(sdr_val["ok"], true, "SDR Q{q} failed: {sdr_json}");
            let sdr_bytes = std::fs::metadata(&out_sdr).unwrap().len() as usize;
            // Verify standard image crate can decode our optimized 4:2:0 JPEG cleanly
            let dec_back = decode_image_file(&out_sdr, None).expect("decode exported JPEG");
            assert_eq!(dec_back.width, exp_val["width"].as_u64().unwrap() as u32);
            println!(
                "[E2E RAW Q{q}] sdr_bytes={sdr_bytes} ({:.2} MB), gain_map_bytes={gain_map_len}, cached_export={cached_ms}ms",
                sdr_bytes as f64 / (1024.0 * 1024.0)
            );
            assert!(
                sdr_bytes < max_expected,
                "SDR Q{q} unexpectedly huge: {sdr_bytes} bytes"
            );
        }

        // Verify optional DNG preview & export through full GPU pipeline
        if let Some(dng_path) = std::env::var_os("PHOTON_TEST_DNG_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        {
            let c_dng = CString::new(dng_path.to_str().unwrap()).unwrap();
            let dng_thumb = tmp_dir.join("dng_preview.png");
            let c_dng_thumb = CString::new(dng_thumb.to_str().unwrap()).unwrap();
            let def_doc = EditDocument::default();
            let c_def_doc = CString::new(serde_json::to_string(&def_doc).unwrap()).unwrap();
            let p_dng = unsafe {
                photon_render_thumbnail_png(
                    c_dng.as_ptr(),
                    c_def_doc.as_ptr(),
                    600,
                    c_dng_thumb.as_ptr(),
                )
            };
            let j_dng = unsafe { CStr::from_ptr(p_dng).to_str().unwrap().to_owned() };
            unsafe { photon_free_string(p_dng) };
            let v_dng: serde_json::Value = serde_json::from_str(&j_dng).unwrap();
            assert_eq!(v_dng["ok"], true, "DNG thumb failed: {j_dng}");
            let img_dng = inspect_image_metadata(&dng_thumb).expect("inspect DNG thumb");
            assert!(img_dng.width > 0 && img_dng.height > 0);
            if let Some(diag_dir) = std::env::var_os("PHOTON_DIAG_DIR")
                .map(std::path::PathBuf::from)
                .filter(|p| p.is_dir())
            {
                let _ = std::fs::copy(&dng_thumb, diag_dir.join("dng_preview.png"));
            }
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn round14_ffi_pixel_binning_deserializes_and_changes_zoomed_preview() {
        let Some(raw_path) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };
        let c_path = CString::new(raw_path.to_str().unwrap()).unwrap();
        let open_ptr = unsafe { photon_open_photo_json(c_path.as_ptr(), 1200) };
        let open_json = unsafe { CStr::from_ptr(open_ptr).to_str().unwrap().to_owned() };
        unsafe { photon_free_string(open_ptr) };
        let open_val: serde_json::Value = serde_json::from_str(&open_json).unwrap();
        assert_eq!(open_val["ok"], true, "open failed: {open_json}");

        let base_doc = EditDocument::default();
        let mut base_val = serde_json::to_value(&base_doc).unwrap();
        base_val["input"]["exposure_ev"] = serde_json::json!(2.0);

        let render_mode = |wire: &str, zoomed: bool| -> Vec<u8> {
            let mut v = base_val.clone();
            v["input"]["pixel_binning"] = serde_json::json!(wire);
            let s = serde_json::to_string(&v).unwrap();
            let cs = CString::new(s).unwrap();
            let mut w = 0_u32;
            let mut h = 0_u32;
            let mut len = 0_usize;
            let ptr = unsafe {
                photon_render_viewport_quality_rgba(
                    cs.as_ptr(),
                    if zoomed { 0.42 } else { 0.0 },
                    if zoomed { 0.42 } else { 0.0 },
                    if zoomed { 0.12 } else { 1.0 },
                    if zoomed { 0.12 } else { 1.0 },
                    600,
                    if zoomed { 1 } else { 0 },
                    2,
                    1_500_000,
                    0,
                    &mut w,
                    &mut h,
                    &mut len,
                )
            };
            assert!(
                !ptr.is_null() && w > 0 && h > 0 && len == (w as usize) * (h as usize) * 4,
                "FFI returned null/empty for pixel_binning={wire} zoomed={zoomed}"
            );
            let out = unsafe { std::slice::from_raw_parts(ptr, len).to_vec() };
            unsafe { photon_free_bytes(ptr, len) };
            out
        };

        let zoom_orig = render_mode("original", true);
        let zoom_2x2 = render_mode("bin_2x2", true);
        let zoom_2x2_alias = render_mode("bin2x2", true);
        let zoom_3x3 = render_mode("bin_3x3", true);
        let zoom_4x4 = render_mode("bin_4x4", true);

        assert_eq!(
            zoom_2x2, zoom_2x2_alias,
            "canonical bin_2x2 and legacy alias bin2x2 must render identically"
        );
        let diff_px = |a: &[u8], b: &[u8]| -> usize {
            a.chunks_exact(4)
                .zip(b.chunks_exact(4))
                .filter(|(p, q)| {
                    (p[0] as i32 - q[0] as i32).abs()
                        + (p[1] as i32 - q[1] as i32).abs()
                        + (p[2] as i32 - q[2] as i32).abs()
                        > 2
                })
                .count()
        };
        assert!(
            diff_px(&zoom_orig, &zoom_2x2) > 500,
            "zoomed ROI must differ materially between original and bin_2x2"
        );
        assert!(
            diff_px(&zoom_2x2, &zoom_3x3) > 500,
            "zoomed ROI must differ materially between bin_2x2 and bin_3x3"
        );
        assert!(
            diff_px(&zoom_3x3, &zoom_4x4) > 500,
            "zoomed ROI must differ materially between bin_3x3 and bin_4x4"
        );
        // Full view must also accept bin_2x2 without null return
        let full_2x2 = render_mode("bin_2x2", false);
        assert!(!full_2x2.is_empty());
    }

    fn stamp_ascii_5x7(
        buf: &mut [u8],
        img_w: u32,
        img_h: u32,
        ox: i32,
        oy: i32,
        text: &str,
        color: [u8; 3],
    ) {
        fn glyph(ch: char) -> [u8; 7] {
            match ch {
                'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
                'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
                'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
                'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
                'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
                'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
                'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
                'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
                'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
                'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
                'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
                'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
                'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
                'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
                'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
                'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
                'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
                'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
                'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
                'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
                'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
                'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
                '0' => [0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110],
                '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
                '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
                '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
                '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
                '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
                '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
                '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
                '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
                '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
                '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
                ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
                '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
                '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
                ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00100, 0b01000],
                '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
                _ => [0; 7],
            }
        }
        let scale = 2_i32;
        for (ci, ch) in text.to_ascii_uppercase().chars().enumerate() {
            let g = glyph(ch);
            for (row, bits) in g.iter().enumerate() {
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 == 1 {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                let px = ox + (ci as i32) * 6 * scale + col * scale + sx;
                                let py = oy + (row as i32) * scale + sy;
                                if px >= 0 && py >= 0 && px < img_w as i32 && py < img_h as i32 {
                                    let idx = ((py as usize) * (img_w as usize) + (px as usize)) * 4;
                                    buf[idx] = color[0];
                                    buf[idx + 1] = color[1];
                                    buf[idx + 2] = color[2];
                                    buf[idx + 3] = 255;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn optional_spectral_init_visual_diag() {
        let Some(diag_dir) = std::env::var_os("PHOTON_DIAG_DIR")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
        else {
            return;
        };
        let cases_path = diag_dir.join("round14_synth_cases.json");
        if !cases_path.exists() {
            return;
        }
        let cases_raw = std::fs::read_to_string(cases_path).unwrap();
        let cases_val: Vec<serde_json::Value> = serde_json::from_str(&cases_raw).unwrap();
        let mut parsed_cases: Vec<(String, EditDocument)> = Vec::new();
        for c in &cases_val {
            let label = c["label"].as_str().unwrap_or("Case").to_string();
            let doc: EditDocument = serde_json::from_value(c["doc"].clone()).unwrap();
            parsed_cases.push((label, doc));
        }

        let engine = SpectralGpuEngine::new().unwrap();
        let find_ref = |rel: &str| -> Option<PathBuf> {
            [
                Path::new(rel).to_path_buf(),
                Path::new("..").join(rel),
                Path::new("../..").join(rel),
            ]
            .into_iter()
            .find(|p| p.exists())
        };

        let mut targets = vec![(
            "standard.png",
            find_ref("app/assets/reference/standard.png"),
            diag_dir.join("diag_standard.png"),
        )];
        if let Some(raw_p) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(PathBuf::from)
            .filter(|p| p.exists())
        {
            targets.push(("raw_sample", Some(raw_p), diag_dir.join("diag_raw.png")));
        }

        for (tag, opt_path, out_png) in targets {
            let Some(img_path) = opt_path else { continue; };
            let decoded = decode_image_file(&img_path, Some(480)).unwrap();
            let base_doc = parsed_cases
                .first()
                .map(|(_, d)| d.clone())
                .unwrap_or_default();
            let in_gain = compute_input_meter_gain(&decoded, &base_doc);
            let spec = ViewportRoiSpec {
                roi_left: 0.0,
                roi_top: 0.0,
                roi_w: 1.0,
                roi_h: 1.0,
                viewport_short_px: decoded.width.min(decoded.height),
                is_zoomed: false,
                quality_level: 2,
                max_work_px: 1_500_000,
            };

            let mut panels: Vec<(String, Vec<u8>, u32, u32)> = Vec::new();
            let bypass = engine
                .render_bypass_viewport_roi(&decoded, 9000, Some(&decoded), &base_doc, &spec, in_gain, None)
                .unwrap();
            panels.push(("Bypass Orig".to_string(), bypass.rgba8.clone(), bypass.width, bypass.height));

            let neutral_mask: Vec<usize> = bypass
                .rgba8
                .chunks_exact(4)
                .enumerate()
                .filter_map(|(i, px)| {
                    let mx = px[0].max(px[1]).max(px[2]);
                    let mn = px[0].min(px[1]).min(px[2]);
                    ((mx as i32 - mn as i32) <= 18 && mn >= 28 && mx <= 235).then_some(i)
                })
                .collect();
            let bypass_luma_mean = bypass
                .rgba8
                .chunks_exact(4)
                .map(|p| 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64)
                .sum::<f64>()
                / (bypass.width as usize * bypass.height as usize).max(1) as f64;

            for (idx, (label, doc)) in parsed_cases.iter().enumerate() {
                let d_gain = compute_input_meter_gain(&decoded, doc);
                let out = engine
                    .render_viewport_roi(&decoded, 9001 + idx as u64, Some(&decoded), doc, &spec, d_gain, None)
                    .unwrap();
                let luma_mean = out
                    .rgba8
                    .chunks_exact(4)
                    .map(|p| 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64)
                    .sum::<f64>()
                    / (out.width as usize * out.height as usize).max(1) as f64;
                let mean_err = out
                    .rgba8
                    .chunks_exact(4)
                    .zip(bypass.rgba8.chunks_exact(4))
                    .map(|(a, b)| {
                        ((a[0] as f64 - b[0] as f64).abs()
                            + (a[1] as f64 - b[1] as f64).abs()
                            + (a[2] as f64 - b[2] as f64).abs())
                            / 3.0
                    })
                    .sum::<f64>()
                    / (out.width as usize * out.height as usize).max(1) as f64;
                let grey_cast = if neutral_mask.is_empty() {
                    0.0
                } else {
                    neutral_mask
                        .iter()
                        .map(|&i| {
                            let p = &out.rgba8[i * 4..i * 4 + 4];
                            let mx = p[0].max(p[1]).max(p[2]) as f64;
                            let mn = p[0].min(p[1]).min(p[2]) as f64;
                            mx - mn
                        })
                        .sum::<f64>()
                        / neutral_mask.len() as f64
                };
                println!(
                    "[{tag}] {:28} | luma_ratio={:.3} | mean_rgb_err={:5.2}/255 | grey_cast={:5.2}/255",
                    label,
                    luma_mean / bypass_luma_mean.max(1e-3),
                    mean_err,
                    grey_cast
                );
                assert!(
                    out.width == bypass.width && out.height == bypass.height,
                    "dimension mismatch on {tag}"
                );
                panels.push((label.clone(), out.rgba8, out.width, out.height));
            }

            let cols = 4_u32;
            let rows = ((panels.len() as u32) + cols - 1) / cols;
            let cell_w = bypass.width;
            let cell_h = bypass.height;
            let header_h = 24_u32;
            let pad = 6_u32;
            let grid_w = cols * cell_w + (cols + 1) * pad;
            let grid_h = rows * (cell_h + header_h) + (rows + 1) * pad;
            let mut canvas = vec![24_u8; (grid_w as usize) * (grid_h as usize) * 4];
            for px in canvas.chunks_exact_mut(4) {
                px[0] = 28;
                px[1] = 30;
                px[2] = 34;
                px[3] = 255;
            }
            for (pi, (label, data, pw, ph)) in panels.iter().enumerate() {
                let r = (pi as u32) / cols;
                let c = (pi as u32) % cols;
                let gx = pad + c * (cell_w + pad);
                let gy = pad + r * (cell_h + header_h + pad);
                stamp_ascii_5x7(
                    &mut canvas,
                    grid_w,
                    grid_h,
                    (gx + 4) as i32,
                    (gy + 4) as i32,
                    label,
                    [235, 240, 248],
                );
                let py_off = gy + header_h;
                for y in 0..(*ph).min(cell_h) {
                    let src_start = (y * pw * 4) as usize;
                    let src_end = src_start + ((*pw).min(cell_w) * 4) as usize;
                    let dst_start = (((py_off + y) * grid_w + gx) * 4) as usize;
                    canvas[dst_start..dst_start + (src_end - src_start)]
                        .copy_from_slice(&data[src_start..src_end]);
                }
            }
            photon_core::export::save_rgba8_png(&out_png, grid_w, grid_h, &canvas).unwrap();
        }
    }

    #[test]
    fn round36_camera_subpreview_renders_in_memory_rgba_with_preset() {
        let w = 32_u32;
        let h = 24_u32;
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = 160;
            px[1] = 128;
            px[2] = 96;
            px[3] = 255;
        }
        let doc = EditDocument::default();
        let doc_json = CString::new(serde_json::to_string(&doc).unwrap()).unwrap();
        let mut ow = 0_u32;
        let mut oh = 0_u32;
        let mut olen = 0_usize;
        let ptr = photon_render_camera_subpreview_rgba(
            rgba.as_ptr(),
            w,
            h,
            doc_json.as_ptr(),
            &mut ow,
            &mut oh,
            &mut olen,
        );
        assert!(!ptr.is_null(), "subpreview render returned null");
        assert_eq!(ow, w);
        assert_eq!(oh, h);
        assert_eq!(olen, (w * h * 4) as usize);
        let out_bytes = unsafe { std::slice::from_raw_parts(ptr, olen) };
        assert!(out_bytes.iter().any(|&b| b > 20), "rendered pixels should not be all black");
        unsafe { photon_free_bytes(ptr, olen); }
    }

    #[test]
    fn round85_uncached_ultrahdr_export_with_fused_thumbnail_succeeds() {
        let dir = std::env::temp_dir().join(format!(
            "photon_r85_uncached_uhdr_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // Build a valid uncompressed 16-bit RGGB DNG 1.4 (128x96) with ColorMatrix1, AsShotNeutral & HDR highlight
        let w = 128_usize;
        let h = 96_usize;
        let dng_path = dir.join("cam_auto.dng");
        let out_jpg = dir.join("cam_auto_uhdr.jpg");
        let out_thumb = dir.join("cam_auto_thumb.png");
        {
            let ifd_off = 8_u32;
            let num_entries = 18_u16;
            let extra_off = ifd_off + 2 + (num_entries as u32) * 12 + 4;
            let cm1_off = extra_off; // 9 * SRATIONAL (72 bytes)
            let asn_off = cm1_off + 72; // 3 * RATIONAL (24 bytes)
            let be_off = asn_off + 24; // 1 * SRATIONAL (8 bytes)
            let pixel_off = (be_off + 8 + 3) & !3;
            let mut buf = Vec::with_capacity(pixel_off as usize + w * h * 2);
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
            // Tags sorted strictly ascending:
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
            push_entry(&mut buf, 0xC612, 1, 4, u32::from_le_bytes([1, 4, 0, 0])); // DNGVersion 1.4.0.0
            push_entry(&mut buf, 0xC61A, 4, 1, 64);
            push_entry(&mut buf, 0xC61D, 4, 1, 16383);
            push_entry(&mut buf, 0xC621, 10, 9, cm1_off); // ColorMatrix1 (XYZ->Cam)
            push_entry(&mut buf, 0xC628, 5, 3, asn_off); // AsShotNeutral
            push_entry(&mut buf, 0xC62A, 10, 1, be_off); // BaselineExposure
            push_entry(&mut buf, 0xC65A, 3, 1, 21); // CalibrationIlluminant1 = D65
            buf.extend_from_slice(&0_u32.to_le_bytes());
            // ColorMatrix1: identity 3x3 (scaled by 10000)
            for v in [10000_i32, 0, 0, 0, 10000, 0, 0, 0, 10000] {
                buf.extend_from_slice(&v.to_le_bytes());
                buf.extend_from_slice(&10000_i32.to_le_bytes());
            }
            // AsShotNeutral: [1, 1, 1]
            for _ in 0..3 {
                buf.extend_from_slice(&10000_u32.to_le_bytes());
                buf.extend_from_slice(&10000_u32.to_le_bytes());
            }
            // BaselineExposure = +2.0 EV (2000/1000) so highlights exceed 1.0 SDR white
            buf.extend_from_slice(&2000_i32.to_le_bytes());
            buf.extend_from_slice(&1000_i32.to_le_bytes());
            while buf.len() < pixel_off as usize {
                buf.push(0);
            }
            for y in 0..h {
                for x in 0..w {
                    let dn: u16 = if (24..72).contains(&y) && (32..96).contains(&x) {
                        14000
                    } else {
                        1800 + ((x * 20) as u16)
                    };
                    buf.extend_from_slice(&dn.to_le_bytes());
                }
            }
            std::fs::write(&dng_path, &buf).unwrap();
        }

        // Force background throttle (exact condition of live camera auto-export -> uncached `else` branch!)
        photon_core::set_background_throttle(true);
        let doc = EditDocument::default();
        let doc_json = CString::new(serde_json::to_string(&doc).unwrap()).unwrap();
        let opts_val = serde_json::json!({
            "format": "ultra_hdr_jpeg",
            "quality": 95,
            "keep_metadata": false,
            "keep_gps": false,
            "thumbnail_path": out_thumb.to_str().unwrap(),
            "thumbnail_max_edge": 64
        });
        let opts_json = CString::new(opts_val.to_string()).unwrap();
        let c_in = CString::new(dng_path.to_str().unwrap()).unwrap();
        let c_out = CString::new(out_jpg.to_str().unwrap()).unwrap();

        let res_ptr = unsafe {
            photon_export_photo_json(
                c_in.as_ptr(),
                doc_json.as_ptr(),
                opts_json.as_ptr(),
                c_out.as_ptr(),
            )
        };
        photon_core::set_background_throttle(false);

        let res_str = unsafe { CStr::from_ptr(res_ptr).to_str().unwrap().to_owned() };
        unsafe { photon_free_string(res_ptr) };

        let v: serde_json::Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(v["ok"], true, "uncached UltraHDR auto-export failed: {res_str}");
        assert!(v["total_ms"].is_u64(), "missing timing field total_ms: {res_str}");
        assert!(v["encode_ms"].is_u64(), "missing timing field encode_ms: {res_str}");
        assert!(out_jpg.exists(), "UltraHDR JPEG file was not written");
        assert!(out_thumb.exists(), "fused thumbnail PNG was not written");

        let jpg_bytes = std::fs::read(&out_jpg).unwrap();
        assert!(
            jpg_bytes.windows(6).any(|w| w == b"hdrgm:"),
            "UltraHDR JPEG missing hdrgm: XMP metadata"
        );
        assert!(
            jpg_bytes.windows(4).any(|w| w == b"MPF\0"),
            "UltraHDR JPEG missing MPF APP2 container"
        );
        let soi_cnt = jpg_bytes.windows(2).filter(|w| w == &[0xFF, 0xD8]).count();
        assert!(soi_cnt >= 2, "UltraHDR JPEG should contain >= 2 SOI markers (base + gainmap), got {soi_cnt}");

        let thumb_img = decode_image_file(&out_thumb, None).expect("fused thumbnail PNG must decode cleanly");
        assert!(thumb_img.width.max(thumb_img.height) <= 64);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod export_engine_tests {
    use super::*;

    #[test]
    fn release_export_engine_clears_slot_safely() {
        photon_release_export_engine();
        let guard = export_engine_mutex().lock().expect("lock export engine");
        assert!(guard.is_none());
    }
}

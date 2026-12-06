use std::io::Read;
use std::path::Path;

use image::{GenericImageView, ImageFormat, ImageReader};
use rawler::imgop::xyz::Illuminant;
use rawler::rawimage::RawPhotometricInterpretation;
use rawler::{Orientation, RawImage, RawImageData};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::color_meta::detect_image_color_space;
use crate::distortion::{parse_distortion_from_file, LensDistortionModel};
use crate::dng_ljpeg::{try_decode_dng_with_dri, try_inspect_dng_metadata};
use crate::schema::OutputColorSpace;
use crate::spectral::{mul_mat3, P3_TO_XYZ, SRGB_TO_XYZ, XYZ_TO_REC2020};
use crate::CoreError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageMetadata {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub is_raw: bool,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub has_distortion: bool,
    pub distortion_source: Option<String>,
    pub detected_color_space: Option<OutputColorSpace>,
}

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Linear Rec.2020 (D65) RGB pixels in row-major order. No highlight clipping applied.
    pub linear_rec2020: Vec<[f32; 3]>,
    pub is_raw: bool,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub distortion: Option<LensDistortionModel>,
    pub detected_color_space: Option<OutputColorSpace>,
}

fn is_raw_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "arw"
            | "dng"
            | "cr2"
            | "cr3"
            | "crw"
            | "nef"
            | "nrw"
            | "raf"
            | "orf"
            | "ori"
            | "rw2"
            | "pef"
            | "srw"
            | "3fr"
            | "fff"
            | "iiq"
            | "rwl"
            | "erf"
            | "mrw"
            | "x3f"
            | "mos"
            | "kdc"
            | "dcr"
            | "sr2"
            | "srf"
    )
}

fn is_jif_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "jif" | "jfif")
}

fn is_tiff_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "tif" | "tiff")
}

fn read_magic_header(path: &Path) -> [u8; 16] {
    let mut buf = [0_u8; 16];
    if let Ok(mut f) = std::fs::File::open(path) {
        let _ = f.read(&mut buf);
    }
    buf
}

fn sniff_prefer_raw(path: &Path) -> bool {
    if is_raw_extension(path) {
        return true;
    }
    if is_tiff_extension(path) || is_jif_extension(path) {
        return false;
    }
    let hdr = read_magic_header(path);
    if hdr.starts_with(b"FUJIFILMCCD-RAW")
        || &hdr[4..12] == b"ftypcrx "
        || hdr.starts_with(&[0x49, 0x49, 0x55, 0x00])
        || hdr.starts_with(&[0x49, 0x49, 0x52, 0x4F])
    {
        return true;
    }
    // Extensionless TIFF-based RAW container (ARW/DNG/NEF/CR2/ORF/SRW) vs standard TIFF:
    // try rawler first when extension is absent and magic is TIFF, with fallback to image decoder.
    path.extension().is_none()
        && (hdr.starts_with(&[0x49, 0x49, 0x2A, 0x00]) || hdr.starts_with(&[0x4D, 0x4D, 0x00, 0x2A]))
}

fn inspect_raw_metadata(
    path: &Path,
    distortion: Option<LensDistortionModel>,
    detected_color_space: Option<OutputColorSpace>,
) -> Result<ImageMetadata, CoreError> {
    if let Some(dng_meta) =
        try_inspect_dng_metadata(path, distortion.clone(), detected_color_space)
    {
        return Ok(dng_meta);
    }
    match rawler::decode_file(path) {
        Ok(raw) => {
            let (w, h) = oriented_dimensions(
                raw.crop_area
                    .or(raw.active_area)
                    .map(|r| (r.d.w as u32, r.d.h as u32))
                    .unwrap_or((raw.width as u32, raw.height as u32)),
                raw.orientation,
            );
            Ok(ImageMetadata {
                path: path.display().to_string(),
                width: w,
                height: h,
                is_raw: true,
                camera_make: (!raw.make.is_empty()).then_some(raw.make),
                camera_model: (!raw.model.is_empty()).then_some(raw.model),
                has_distortion: distortion.is_some(),
                distortion_source: distortion.map(|d| d.source),
                detected_color_space,
            })
        }
        Err(e) => Err(CoreError::Decode(e.to_string())),
    }
}

fn open_standard_reader(path: &Path) -> Result<ImageReader<std::io::BufReader<std::fs::File>>, CoreError> {
    let reader = ImageReader::open(path).map_err(|e| CoreError::Decode(e.to_string()))?;
    if is_jif_extension(path) {
        let guessed = reader
            .with_guessed_format()
            .map_err(|e| CoreError::Decode(e.to_string()))?;
        if guessed.format().is_some() {
            return Ok(guessed);
        }
        let mut fallback = ImageReader::open(path).map_err(|e| CoreError::Decode(e.to_string()))?;
        fallback.set_format(ImageFormat::Jpeg);
        return Ok(fallback);
    }
    reader
        .with_guessed_format()
        .map_err(|e| CoreError::Decode(e.to_string()))
}

fn decode_standard_to_dyn(path: &Path) -> Result<image::DynamicImage, CoreError> {
    let reader = open_standard_reader(path)?;
    reader.decode().map_err(|e| CoreError::Decode(e.to_string()))
}

#[inline]
fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Inspects metadata and embedded distortion parameters without running full demosaicing if possible.
pub fn inspect_image_metadata(path: &Path) -> Result<ImageMetadata, CoreError> {
    let meta = std::fs::metadata(path)
        .map_err(|_| CoreError::Io(format!("file not found: {}", path.display())))?;
    if meta.len() == 0 {
        return Err(CoreError::Decode(format!(
            "empty image file (0 bytes): {}",
            path.display()
        )));
    }
    let distortion = parse_distortion_from_file(path);
    let detected_color_space = detect_image_color_space(path);
    let mut raw_err: Option<CoreError> = None;
    if sniff_prefer_raw(path) {
        match inspect_raw_metadata(path, distortion.clone(), detected_color_space) {
            Ok(info) => return Ok(info),
            Err(e) => raw_err = Some(e),
        }
    }

    if let Ok(reader) = open_standard_reader(path) {
        if let Ok((w, h)) = reader.into_dimensions() {
            return Ok(ImageMetadata {
                path: path.display().to_string(),
                width: w,
                height: h,
                is_raw: false,
                camera_make: None,
                camera_model: None,
                has_distortion: distortion.is_some(),
                distortion_source: distortion.map(|d| d.source),
                detected_color_space,
            });
        }
    }

    if let Some(e) = raw_err {
        return Err(e);
    }
    inspect_raw_metadata(path, distortion, detected_color_space)
}

/// Decodes RAW/JPG/JIF/PNG/TIFF directly into lossless Linear Rec.2020 (D65) floating-point pixels.
pub fn decode_image_file(path: &Path, max_long_edge: Option<u32>) -> Result<DecodedImage, CoreError> {
    decode_image_file_with_binning(path, max_long_edge, 1)
}

/// Decodes RAW/JPG/JIF/PNG/TIFF with optional CFA/linear pixel binning (`bin_factor` in `1..=4`)
/// using Poisson-Gaussian variance-weighted robust superpixel denoising.
pub fn decode_image_file_with_binning(
    path: &Path,
    max_long_edge: Option<u32>,
    bin_factor: u32,
) -> Result<DecodedImage, CoreError> {
    let bin = bin_factor.clamp(1, 4);
    let meta = std::fs::metadata(path)
        .map_err(|_| CoreError::Io(format!("file not found: {}", path.display())))?;
    if meta.len() == 0 {
        return Err(CoreError::Decode(format!(
            "empty image file (0 bytes): {}",
            path.display()
        )));
    }
    let distortion = parse_distortion_from_file(path);
    let detected_color_space = detect_image_color_space(path);

    if sniff_prefer_raw(path) {
        match decode_raw_to_rec2020(
            path,
            max_long_edge,
            bin,
            distortion.clone(),
            detected_color_space,
        ) {
            Ok(decoded) => return Ok(decoded),
            Err(e) if is_raw_extension(path) => return Err(e),
            Err(_) => {}
        }
    }

    let dyn_img = match decode_standard_to_dyn(path) {
        Ok(img) => img,
        Err(std_err) => {
            if let Ok(decoded) = decode_raw_to_rec2020(
                path,
                max_long_edge,
                bin,
                distortion.clone(),
                detected_color_space,
            ) {
                return Ok(decoded);
            }
            return Err(std_err);
        }
    };
    let (orig_w, orig_h) = dyn_img.dimensions();
    // When bin == 1 and max_long_edge < orig, resize early with CatmullRom for speed;
    // when bin > 1, linearize at full resolution and apply variance-weighted pixel binning first.
    let img = if bin == 1 {
        if let Some(limit) = max_long_edge {
            let long = orig_w.max(orig_h);
            if long > limit && limit > 0 {
                let scale = limit as f32 / long as f32;
                let nw = (orig_w as f32 * scale).round().max(1.0) as u32;
                let nh = (orig_h as f32 * scale).round().max(1.0) as u32;
                dyn_img.resize_exact(nw, nh, image::imageops::FilterType::CatmullRom)
            } else {
                dyn_img
            }
        } else {
            dyn_img
        }
    } else {
        dyn_img
    };

    let (mut w, mut h) = img.dimensions();
    let rgb16 = img.to_rgb16();
    let src_to_rec2020 = match detected_color_space {
        Some(OutputColorSpace::DisplayP3) => combine_mat3(&XYZ_TO_REC2020, &P3_TO_XYZ),
        Some(OutputColorSpace::Rec2020) => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        _ => combine_mat3(&XYZ_TO_REC2020, &SRGB_TO_XYZ),
    };

    let mut pixels: Vec<[f32; 3]> = rgb16
        .as_raw()
        .par_chunks_exact(3)
        .map(|px| {
            let lin = [
                srgb_to_linear(px[0] as f32 / 65535.0),
                srgb_to_linear(px[1] as f32 / 65535.0),
                srgb_to_linear(px[2] as f32 / 65535.0),
            ];
            let rec = mul_mat3(&src_to_rec2020, lin);
            [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
        })
        .collect();

    if bin > 1 {
        (w, h, pixels) = bin_linear_rec2020_robust(&pixels, w, h, bin);
        if let Some(limit) = max_long_edge {
            let long = w.max(h);
            if long > limit && limit > 0 {
                let scale = limit as f32 / long as f32;
                let nw = (w as f32 * scale).round().max(1.0) as u32;
                let nh = (h as f32 * scale).round().max(1.0) as u32;
                pixels = resize_linear_bilinear_pub(&pixels, w, h, nw, nh);
                w = nw;
                h = nh;
            }
        }
    }

    Ok(DecodedImage {
        width: w,
        height: h,
        linear_rec2020: pixels,
        is_raw: false,
        camera_make: None,
        camera_model: None,
        distortion,
        detected_color_space,
    })
}

fn decode_raw_to_rec2020(
    path: &Path,
    max_long_edge: Option<u32>,
    bin_factor: u32,
    distortion: Option<LensDistortionModel>,
    detected_color_space: Option<OutputColorSpace>,
) -> Result<DecodedImage, CoreError> {
    let bin = bin_factor.clamp(1, 4);
    let dri_limit = if bin > 1 { None } else { max_long_edge };
    if let Some(mut dri_decoded) = try_decode_dng_with_dri(path, dri_limit, distortion.clone())? {
        dri_decoded.detected_color_space = detected_color_space;
        if bin > 1 {
            let (bw, bh, mut bpixels) = bin_linear_rec2020_robust(
                &dri_decoded.linear_rec2020,
                dri_decoded.width,
                dri_decoded.height,
                bin,
            );
            let mut fw = bw;
            let mut fh = bh;
            if let Some(limit) = max_long_edge {
                let long = fw.max(fh);
                if long > limit && limit > 0 {
                    let scale = limit as f32 / long as f32;
                    let nw = (fw as f32 * scale).round().max(1.0) as u32;
                    let nh = (fh as f32 * scale).round().max(1.0) as u32;
                    bpixels = resize_linear_bilinear_pub(&bpixels, fw, fh, nw, nh);
                    fw = nw;
                    fh = nh;
                }
            }
            dri_decoded.width = fw;
            dri_decoded.height = fh;
            dri_decoded.linear_rec2020 = bpixels;
        }
        return Ok(dri_decoded);
    }

    let raw = rawler::decode_file(path).map_err(|e| CoreError::Decode(e.to_string()))?;
    let wb = normalize_wb(&raw);
    let cam_to_rec2020 = compute_cam_to_rec2020(&raw);

    let crop = raw.crop_area.or(raw.active_area);
    let (crop_x, crop_y, crop_w, crop_h) = match crop {
        Some(r) => {
            let cx = r.p.x.min(raw.width.saturating_sub(1));
            let cy = r.p.y.min(raw.height.saturating_sub(1));
            let cw = r.d.w.min(raw.width - cx).max(1);
            let ch = r.d.h.min(raw.height - cy).max(1);
            (cx, cy, cw, ch)
        }
        None => (0, 0, raw.width, raw.height),
    };

    let bl_w = raw.blacklevel.width.max(1);
    let bl_h = raw.blacklevel.height.max(1);
    let bl_cpp = raw.blacklevel.cpp.max(1);
    let bl_vec = raw.blacklevel.as_vec();
    let wl_vec = raw.whitelevel.as_vec();

    let black_at = |y: usize, x: usize, ch: usize| -> f32 {
        let idx = ((y % bl_h) * bl_w + (x % bl_w)) * bl_cpp + (ch % bl_cpp);
        bl_vec.get(idx).or_else(|| bl_vec.first()).copied().unwrap_or(0.0)
    };
    let white_at = |ch: usize| -> f32 {
        wl_vec.get(ch).or_else(|| wl_vec.first()).copied().unwrap_or(65535.0)
    };

    let raw_f32: Vec<f32> = match &raw.data {
        RawImageData::Integer(v) => v.par_iter().map(|&x| x as f32).collect(),
        RawImageData::Float(v) => v.clone(),
    };

    let (dem_w, dem_h, mut rgb_pixels) = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(cfg) if raw.cpp == 1 => {
            let is_2x2 = cfg.cfa.width == 2 && cfg.cfa.height == 2;
            if bin >= 2 {
                let (noise_a, noise_b) = estimate_cfa_noise_model(
                    &raw_f32,
                    raw.width,
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    &cfg.cfa,
                    &black_at,
                    &white_at,
                    wb,
                );
                if is_2x2 {
                    let black = raw.blacklevel.as_bayer_array();
                    let white = raw.whitelevel.as_bayer_array();
                    demosaic_bayer_binned_robust(
                        &raw_f32,
                        raw.width,
                        raw.height,
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        &cfg.cfa,
                        black,
                        white,
                        wb,
                        &cam_to_rec2020,
                        bin as usize,
                        noise_a,
                        noise_b,
                    )
                } else {
                    demosaic_generic_cfa_binned_robust(
                        &raw_f32,
                        raw.width,
                        raw.height,
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        &cfg.cfa,
                        &black_at,
                        &white_at,
                        wb,
                        &cam_to_rec2020,
                        bin as usize,
                        noise_a,
                        noise_b,
                    )
                }
            } else {
                let use_half = is_2x2
                    && max_long_edge
                        .map(|m| crop_w.max(crop_h) > (m as usize * 2))
                        .unwrap_or(false);

                if use_half {
                    let black = raw.blacklevel.as_bayer_array();
                    let white = raw.whitelevel.as_bayer_array();
                    demosaic_bayer_half(
                        &raw_f32,
                        raw.width,
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        &cfg.cfa,
                        black,
                        white,
                        wb,
                        &cam_to_rec2020,
                    )
                } else if is_2x2 {
                    let black = raw.blacklevel.as_bayer_array();
                    let white = raw.whitelevel.as_bayer_array();
                    demosaic_bayer_bilinear(
                        &raw_f32,
                        raw.width,
                        raw.height,
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        &cfg.cfa,
                        black,
                        white,
                        wb,
                        &cam_to_rec2020,
                    )
                } else {
                    demosaic_generic_cfa(
                        &raw_f32,
                        raw.width,
                        raw.height,
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        &cfg.cfa,
                        &black_at,
                        &white_at,
                        wb,
                        &cam_to_rec2020,
                    )
                }
            }
        }
        _ if raw.cpp >= 3 => {
            let raw_slice = &raw_f32;
            let out: Vec<[f32; 3]> = (0..crop_h)
                .into_par_iter()
                .flat_map_iter(|row| {
                    let y = crop_y + row;
                    (0..crop_w).map(move |col| {
                        let x = crop_x + col;
                        let idx = (y * raw.width + x) * raw.cpp;
                        let b0 = black_at(y, x, 0);
                        let b1 = black_at(y, x, 1);
                        let b2 = black_at(y, x, 2);
                        let w0 = white_at(0);
                        let w1 = white_at(1);
                        let w2 = white_at(2);
                        let r = (((raw_slice[idx] - b0) / (w0 - b0).max(1.0)).max(0.0)) * wb[0];
                        let g =
                            (((raw_slice[idx + 1] - b1) / (w1 - b1).max(1.0)).max(0.0)) * wb[1];
                        let b =
                            (((raw_slice[idx + 2] - b2) / (w2 - b2).max(1.0)).max(0.0)) * wb[2];
                        let rec = mul_mat3(&cam_to_rec2020, [r, g, b]);
                        [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
                    })
                })
                .collect();
            if bin > 1 {
                bin_linear_rec2020_robust(&out, crop_w as u32, crop_h as u32, bin)
            } else {
                (crop_w as u32, crop_h as u32, out)
            }
        }
        _ => {
            // Monochrome fallback
            let mut out = Vec::with_capacity(crop_w * crop_h);
            for row in 0..crop_h {
                let y = crop_y + row;
                for col in 0..crop_w {
                    let x = crop_x + col;
                    let idx = y * raw.width + x;
                    let b0 = black_at(y, x, 0);
                    let w0 = white_at(0);
                    let lum = ((raw_f32[idx] - b0) / (w0 - b0).max(1.0)).max(0.0);
                    out.push([lum, lum, lum]);
                }
            }
            if bin > 1 {
                bin_linear_rec2020_robust(&out, crop_w as u32, crop_h as u32, bin)
            } else {
                (crop_w as u32, crop_h as u32, out)
            }
        }
    };

    // Apply orientation
    let (mut w, mut h) = (dem_w, dem_h);
    (w, h, rgb_pixels) = apply_orientation_pub(w, h, rgb_pixels, raw.orientation);

    // Optional final resize to fit max_long_edge cleanly
    if let Some(limit) = max_long_edge {
        let long = w.max(h);
        if long > limit && limit > 0 {
            let scale = limit as f32 / long as f32;
            let nw = (w as f32 * scale).round().max(1.0) as u32;
            let nh = (h as f32 * scale).round().max(1.0) as u32;
            rgb_pixels = resize_linear_bilinear_pub(&rgb_pixels, w, h, nw, nh);
            w = nw;
            h = nh;
        }
    }

    Ok(DecodedImage {
        width: w,
        height: h,
        linear_rec2020: rgb_pixels,
        is_raw: true,
        camera_make: (!raw.make.is_empty()).then_some(raw.make),
        camera_model: (!raw.model.is_empty()).then_some(raw.model),
        distortion,
        detected_color_space,
    })
}

fn normalize_wb(raw: &RawImage) -> [f32; 4] {
    let wb = if raw.wb_coeffs[0].is_finite()
        && raw.wb_coeffs[1].is_finite()
        && raw.wb_coeffs[2].is_finite()
        && raw.wb_coeffs[0] > 0.0
        && raw.wb_coeffs[1] > 0.0
        && raw.wb_coeffs[2] > 0.0
    {
        raw.wb_coeffs
    } else {
        let n = raw.neutralwb();
        if n[0].is_finite() && n[1].is_finite() && n[2].is_finite() && n[1] > 0.0 {
            n
        } else {
            [1.0, 1.0, 1.0, 1.0]
        }
    };
    let g = wb[1].max(1e-6);
    let r = (wb[0] / g).clamp(0.1, 16.0);
    let b = (wb[2] / g).clamp(0.1, 16.0);
    let e = if wb[3].is_finite() && wb[3] > 0.0 {
        (wb[3] / g).clamp(0.1, 16.0)
    } else {
        1.0
    };
    [r, 1.0, b, e]
}

fn compute_cam_to_rec2020(raw: &RawImage) -> [[f32; 3]; 3] {
    let xyz_to_cam = extract_xyz_to_cam(raw);
    let mut cam_to_xyz = invert_3x3(xyz_to_cam).unwrap_or([
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ]);

    const D65_XYZ: [f32; 3] = [0.95047, 1.00000, 1.08883];
    let cam_neutral_d65 = mul_mat3(&xyz_to_cam, D65_XYZ);
    if cam_neutral_d65.iter().all(|&v| v.is_finite() && v > 1e-4) {
        for row in &mut cam_to_xyz {
            for col in 0..3 {
                row[col] *= cam_neutral_d65[col];
            }
        }
    }

    let mut m = combine_mat3(&XYZ_TO_REC2020, &cam_to_xyz);

    let white_resp = mul_mat3(&m, [1.0, 1.0, 1.0]);
    for row in 0..3 {
        let scale = if white_resp[row].abs() > 1e-4 {
            1.0 / white_resp[row]
        } else {
            1.0
        };
        for col in 0..3 {
            m[row][col] *= scale;
        }
    }
    m
}

fn extract_xyz_to_cam(raw: &RawImage) -> [[f32; 3]; 3] {
    let flat = raw
        .color_matrix
        .get(&Illuminant::D65)
        .or_else(|| raw.color_matrix.values().next());

    if let Some(m) = flat {
        if m.len() >= 9 && m[0..9].iter().any(|&v| v.abs() > 1e-6) {
            return [
                [m[0], m[1], m[2]],
                [m[3], m[4], m[5]],
                [m[6], m[7], m[8]],
            ];
        }
    }

    let legacy = [raw.xyz_to_cam[0], raw.xyz_to_cam[1], raw.xyz_to_cam[2]];
    if legacy.iter().flatten().any(|&v| v.abs() > 1e-6) {
        return legacy;
    }

    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

fn invert_3x3(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let a = m[0][0] as f64;
    let b = m[0][1] as f64;
    let c = m[0][2] as f64;
    let d = m[1][0] as f64;
    let e = m[1][1] as f64;
    let f = m[1][2] as f64;
    let g = m[2][0] as f64;
    let h = m[2][1] as f64;
    let i = m[2][2] as f64;

    let c00 = e * i - f * h;
    let c01 = -(d * i - f * g);
    let c02 = d * h - e * g;
    let c10 = -(b * i - c * h);
    let c11 = a * i - c * g;
    let c12 = -(a * h - b * g);
    let c20 = b * f - c * e;
    let c21 = -(a * f - c * d);
    let c22 = a * e - b * d;

    let det = a * c00 + b * c01 + c * c02;
    if det.abs() < 1e-10 {
        return None;
    }
    let inv_det = 1.0 / det;
    Some([
        [(c00 * inv_det) as f32, (c10 * inv_det) as f32, (c20 * inv_det) as f32],
        [(c01 * inv_det) as f32, (c11 * inv_det) as f32, (c21 * inv_det) as f32],
        [(c02 * inv_det) as f32, (c12 * inv_det) as f32, (c22 * inv_det) as f32],
    ])
}

fn combine_mat3(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

#[inline]
fn fast_median_slice(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let n = vals.len();
    if n & 1 == 1 {
        vals[n / 2]
    } else {
        0.5 * (vals[n / 2 - 1] + vals[n / 2])
    }
}

/// Estimates signal-dependent Poisson-Gaussian noise parameters `(a, b)` where `sigma^2 = a*max(I,0) + b`
/// in linear normalized camera units from directional MAD differences on green CFA pixels.
#[allow(clippy::too_many_arguments)]
fn estimate_cfa_noise_model(
    raw_f32: &[f32],
    stride: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    cfa: &rawler::CFA,
    black_at: &(dyn Fn(usize, usize, usize) -> f32 + Sync),
    white_at: &(dyn Fn(usize) -> f32 + Sync),
    wb: [f32; 4],
) -> (f32, f32) {
    let px_step = cfa.width.max(2);
    let py_step = cfa.height.max(2);
    let sample_at = |y: usize, x: usize| -> (usize, f32) {
        let c = cfa.color_at(y, x).min(2);
        let b = black_at(y, x, c);
        let w = white_at(c);
        let denom = (w - b).max(1.0);
        let v = ((raw_f32[y * stride + x] - b) / denom) * wb[c];
        (c, v)
    };

    let mut shadows = Vec::with_capacity(4096);
    let mut mids_d = Vec::with_capacity(4096);
    let mut mids_l = Vec::with_capacity(4096);

    let y_start = crop_y + py_step;
    let y_end = crop_y + crop_h.saturating_sub(py_step);
    let x_start = crop_x + px_step;
    let x_end = crop_x + crop_w.saturating_sub(px_step);
    let step_y = ((y_end.saturating_sub(y_start)) / 48).max(2);
    let step_x = ((x_end.saturating_sub(x_start)) / 48).max(2);

    let mut y = y_start;
    while y < y_end {
        let mut x = x_start;
        while x < x_end {
            let (c, v0) = sample_at(y, x);
            if c == 1 {
                let (_, vxp) = sample_at(y, x + px_step);
                let (_, vxm) = sample_at(y, x - px_step);
                let (_, vyp) = sample_at(y + py_step, x);
                let (_, vym) = sample_at(y - py_step, x);
                let dx2 = (vxp - 2.0 * v0 + vxm).abs() / 6.0_f32.sqrt();
                let dy2 = (vyp - 2.0 * v0 + vym).abs() / 6.0_f32.sqrt();
                let diff = dx2.min(dy2);
                if v0 < 0.08 {
                    shadows.push(dx2);
                    shadows.push(dy2);
                } else if v0 < 0.55 {
                    mids_d.push(diff);
                    mids_l.push(v0);
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let sig_s = if shadows.len() >= 16 {
        (1.4826 * fast_median_slice(&mut shadows)).clamp(1e-4, 0.08)
    } else {
        0.0025
    };
    let b = (sig_s * sig_s).clamp(1e-8, 0.0064);

    let a = if mids_d.len() >= 16 {
        let sig_m = (1.4826 * fast_median_slice(&mut mids_d)).clamp(sig_s, 0.14);
        let l_med = fast_median_slice(&mut mids_l).max(0.08);
        ((sig_m * sig_m - b) / l_med).clamp(0.0, 0.10)
    } else {
        (b * 2.5).clamp(1e-6, 0.025)
    };
    (a, b)
}

/// CFA-aware Poisson-Gaussian variance-weighted robust pixel binning (`2x2`, `3x3`, `4x4`) on Bayer raw data.
/// - Applies per-channel white-balance noise variance scaling `(a_c, b_c)` for R/G/B so high-WB channels
///   receive true physical variance gating rather than mistaking dark readout noise for signal edges.
/// - For `bin == 2`, green takes strictly the in-cell 2-sample average (zero spatial smearing); R/B (1 physical
///   sample/cell) applies luminance-guided `±2px` color-difference Cauchy gating so flat shadows lose chroma
///   noise while high-contrast luminance or chroma boundaries stay razor sharp with zero color bleeding.
/// - For `bin == 3`, G and >=2-sample channels stay strictly inside the 3x3 block; only single-sample R/B
///   uses luminance-guided `±2px` color-difference merging.
/// - For `bin == 4`, all 4R/8G/4B samples lie inside the 4x4 block with strictly zero cross-block reads.
#[allow(clippy::too_many_arguments)]
fn demosaic_bayer_binned_robust(
    raw_f32: &[f32],
    stride: usize,
    full_h: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    cfa: &rawler::CFA,
    black: [f32; 4],
    white: [f32; 4],
    wb: [f32; 4],
    cam_to_rec2020: &[[f32; 3]; 3],
    bin: usize,
    noise_a: f32,
    noise_b: f32,
) -> (u32, u32, Vec<[f32; 3]>) {
    let ow = (crop_w / bin).max(1);
    let oh = (crop_h / bin).max(1);
    let wb_g = wb[1].max(1e-4);
    let mut chan_noise = [(noise_a, noise_b); 3];
    for c in 0..3 {
        let r = (wb[c] / wb_g).clamp(0.25, 8.0);
        chan_noise[c] = (noise_a * r, noise_b * r * r);
    }

    let sample_norm = |y: isize, x: isize| -> (usize, f32) {
        let cy = y.clamp(0, (full_h as isize) - 1) as usize;
        let cx = x.clamp(0, (stride as isize) - 1) as usize;
        let c = cfa.color_at(cy, cx).min(2);
        let sub_idx = (cy % 2) * 2 + (cx % 2);
        let denom = (white[sub_idx] - black[sub_idx]).max(1.0);
        // Keep signed black-subtracted signal during superpixel averaging so +/- readout noise
        // cancels physically without positive half-normal purple bias!
        let v = ((raw_f32[cy * stride + cx] - black[sub_idx]) / denom) * wb[c];
        (c, v)
    };

    let cell_green = |cy0: isize, cx0: isize| -> f32 {
        let mut g_sum = 0.0_f32;
        let mut g_cnt = 0.0_f32;
        for dy in 0..2_isize {
            for dx in 0..2_isize {
                let (c, v) = sample_norm(cy0 + dy, cx0 + dx);
                if c == 1 {
                    g_sum += v;
                    g_cnt += 1.0;
                }
            }
        }
        g_sum / g_cnt.max(1.0)
    };

    let merge_chroma_diff_2px = |py: isize, px: isize, c: usize, v0: f32, g0: f32| -> f32 {
        let (a_c, b_c) = chan_noise[c];
        let anchor_y = py - ((py - crop_y as isize).rem_euclid(2));
        let anchor_x = px - ((px - crop_x as isize).rem_euclid(2));
        let g_center = cell_green(anchor_y, anchor_x);
        let _ = g0;
        let mut vals = [0.0_f32; 5];
        let mut dcs = [0.0_f32; 5];
        let mut n_cnt = 0_usize;
        for &(ry, rx) in &[(0_isize, 0_isize), (0, -2), (0, 2), (-2, 0), (2, 0)] {
            let (nc, nv) = sample_norm(py + ry, px + rx);
            if nc == c && n_cnt < 5 {
                let gn = cell_green(anchor_y + ry, anchor_x + rx);
                vals[n_cnt] = nv;
                dcs[n_cnt] = nv - gn;
                n_cnt += 1;
            }
        }
        if n_cnt <= 1 {
            return v0;
        }
        let mut tmp_v = vals;
        let mut tmp_d = dcs;
        let med_c = fast_median_slice(&mut tmp_v[..n_cnt]);
        let med_dc = fast_median_slice(&mut tmp_d[..n_cnt]);
        let sig_g = ((noise_a * g_center.max(0.0) + noise_b) * 0.5).sqrt().max(1e-4);
        let sig_dc = (a_c * med_c.max(0.0) + b_c + sig_g * sig_g).sqrt().max(1e-4);
        let dc_center = dcs[0];
        let dc_ref = if (dc_center - med_dc).abs() > 4.2 * sig_dc {
            med_dc
        } else {
            dc_center
        };
        let mut w_sum = 1.0_f32;
        let mut dc_sum = if (dc_center - med_dc).abs() > 4.2 * sig_dc {
            med_dc
        } else {
            dc_center
        };
        for k in 1..n_cnt {
            let gn = vals[k] - dcs[k];
            let dd = dcs[k] - dc_ref;
            let dg = gn - g_center;
            let w = 0.55
                / ((1.0 + (dd / (2.2 * sig_dc)).powi(2)) * (1.0 + (dg / (2.4 * sig_g)).powi(2)));
            dc_sum += w * dcs[k];
            w_sum += w;
        }
        (g_center + dc_sum / w_sum).max(0.0)
    };

    let out: Vec<[f32; 3]> = (0..oh)
        .into_par_iter()
        .flat_map_iter(|oy| {
            let y0 = (crop_y + oy * bin) as isize;
            (0..ow).map(move |ox| {
                let x0 = (crop_x + ox * bin) as isize;
                let mut ch_vals: [[f32; 16]; 3] = [[0.0; 16]; 3];
                let mut ch_pos: [[(isize, isize); 16]; 3] = [[(0, 0); 16]; 3];
                let mut ch_sp: [[f32; 16]; 3] = [[0.0; 16]; 3];
                let mut ch_cnt = [0_usize; 3];

                if bin == 2 {
                    for dy in 0..2_isize {
                        for dx in 0..2_isize {
                            let py = y0 + dy;
                            let px = x0 + dx;
                            let (c, v) = sample_norm(py, px);
                            let idx = ch_cnt[c];
                            if idx < 16 {
                                ch_vals[c][idx] = v;
                                ch_pos[c][idx] = (py, px);
                                ch_cnt[c] += 1;
                            }
                        }
                    }
                    let mut rgb = [0.0_f32; 3];
                    // Strictly in-cell 2-sample green average (zero cross-cell smearing)
                    let g_center = if ch_cnt[1] >= 2 {
                        0.5 * (ch_vals[1][0] + ch_vals[1][1])
                    } else if ch_cnt[1] == 1 {
                        ch_vals[1][0]
                    } else {
                        0.0
                    };
                    rgb[1] = g_center;
                    for c in [0_usize, 2_usize] {
                        if ch_cnt[c] == 0 {
                            continue;
                        }
                        if ch_cnt[c] >= 2 {
                            rgb[c] = 0.5 * (ch_vals[c][0] + ch_vals[c][1]);
                        } else {
                            let (py, px) = ch_pos[c][0];
                            rgb[c] = merge_chroma_diff_2px(py, px, c, ch_vals[c][0], g_center);
                        }
                    }
                    let rec = mul_mat3(cam_to_rec2020, rgb);
                    return [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)];
                }

                // bin == 3 or bin == 4: strictly collect ONLY inside the B x B physical block
                let cx = x0 as f32 + 0.5 * (bin as f32 - 1.0);
                let cy = y0 as f32 + 0.5 * (bin as f32 - 1.0);
                let inv_2sig_sp = 1.0 / (2.0 * (0.95 * bin as f32).powi(2));

                for dy in 0..(bin as isize) {
                    for dx in 0..(bin as isize) {
                        let py = y0 + dy;
                        let px = x0 + dx;
                        let (c, v) = sample_norm(py, px);
                        let idx = ch_cnt[c];
                        if idx < 16 {
                            let d2 = (px as f32 - cx).powi(2) + (py as f32 - cy).powi(2);
                            ch_vals[c][idx] = v;
                            ch_pos[c][idx] = (py, px);
                            ch_sp[c][idx] = (-d2 * inv_2sig_sp).exp();
                            ch_cnt[c] += 1;
                        }
                    }
                }

                let mut rgb = [0.0_f32; 3];
                // Compute G strictly inside B x B first (also guides single-sample R/B in odd 3x3 alignment)
                if ch_cnt[1] > 0 {
                    let cnt = ch_cnt[1];
                    let mut tmp = [0.0_f32; 16];
                    tmp[..cnt].copy_from_slice(&ch_vals[1][..cnt]);
                    let med = fast_median_slice(&mut tmp[..cnt]);
                    let (a_g, b_g) = chan_noise[1];
                    let sigma = (a_g * med.max(0.0) + b_g).sqrt().max(1e-4);
                    let inv_scale2 = 1.0 / (2.5 * sigma).powi(2);
                    let mut w_sum = 0.0_f32;
                    let mut v_sum = 0.0_f32;
                    for k in 0..cnt {
                        let dv = ch_vals[1][k] - med;
                        let w = ch_sp[1][k] / (1.0 + dv * dv * inv_scale2);
                        v_sum += w * ch_vals[1][k];
                        w_sum += w;
                    }
                    rgb[1] = v_sum / w_sum.max(1e-6);
                }

                for c in [0_usize, 2_usize] {
                    let cnt = ch_cnt[c];
                    if cnt == 0 {
                        continue;
                    }
                    let mut tmp = [0.0_f32; 16];
                    tmp[..cnt].copy_from_slice(&ch_vals[c][..cnt]);
                    let med = fast_median_slice(&mut tmp[..cnt]);
                    let (a_c, b_c) = chan_noise[c];
                    let sigma = (a_c * med.max(0.0) + b_c).sqrt().max(1e-4);
                    let inv_scale2 = 1.0 / (2.5 * sigma).powi(2);

                    let mut w_sum = 0.0_f32;
                    let mut v_sum = 0.0_f32;
                    for k in 0..cnt {
                        let dv = ch_vals[c][k] - med;
                        let w = ch_sp[c][k] / (1.0 + dv * dv * inv_scale2);
                        v_sum += w * ch_vals[c][k];
                        w_sum += w;
                    }
                    let in_block_c = v_sum / w_sum.max(1e-6);

                    if (bin == 3 && cnt < 4) || bin == 4 {
                        // Odd 3x3 block parity (1-2 R/B samples) or 4x4 (4 R/B vs 8 G): merge immediate 1px
                        // outer-ring same-channel color-difference samples under joint luminance + chroma
                        // Cauchy edge gating while keeping G strictly inside the B x B block.
                        let dc0 = in_block_c - rgb[1];
                        let sig_g = ((noise_a * rgb[1].max(0.0) + noise_b) * 0.25).sqrt().max(1e-4);
                        let sig_dc = (a_c * med.max(0.0) + b_c + sig_g * sig_g).sqrt().max(1e-4);
                        let outer_w = if bin == 3 { 0.45_f32 } else { 0.28_f32 };
                        let mut c_w_sum = cnt as f32;
                        let mut c_dc_sum = (cnt as f32) * dc0;
                        let hi = bin as isize;
                        for dy in -1_isize..=hi {
                            for dx in -1_isize..=hi {
                                if dy >= 0 && dy < hi && dx >= 0 && dx < hi {
                                    continue;
                                }
                                let py = y0 + dy;
                                let px = x0 + dx;
                                let (nc, nv) = sample_norm(py, px);
                                if nc != c {
                                    continue;
                                }
                                let anchor_y = py - ((py - crop_y as isize).rem_euclid(2));
                                let anchor_x = px - ((px - crop_x as isize).rem_euclid(2));
                                let gn = cell_green(anchor_y, anchor_x);
                                let dcn = nv - gn;
                                let dd = dcn - dc0;
                                let dg = gn - rgb[1];
                                let w = outer_w
                                    / ((1.0 + (dd / (2.2 * sig_dc)).powi(2))
                                        * (1.0 + (dg / (2.4 * sig_g)).powi(2)));
                                c_dc_sum += w * dcn;
                                c_w_sum += w;
                            }
                        }
                        rgb[c] = (rgb[1] + c_dc_sum / c_w_sum).max(0.0);
                    } else {
                        rgb[c] = in_block_c;
                    }
                }

                let rec = mul_mat3(cam_to_rec2020, rgb);
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (ow as u32, oh as u32, out)
}

/// Generic CFA variance-weighted robust pixel binning supporting X-Trans 6x6 / Quad-Bayer 4x4.
#[allow(clippy::too_many_arguments)]
fn demosaic_generic_cfa_binned_robust(
    raw_f32: &[f32],
    stride: usize,
    full_h: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    cfa: &rawler::CFA,
    black_at: &(dyn Fn(usize, usize, usize) -> f32 + Sync),
    white_at: &(dyn Fn(usize) -> f32 + Sync),
    wb: [f32; 4],
    cam_to_rec2020: &[[f32; 3]; 3],
    bin: usize,
    noise_a: f32,
    noise_b: f32,
) -> (u32, u32, Vec<[f32; 3]>) {
    let ow = (crop_w / bin).max(1);
    let oh = (crop_h / bin).max(1);
    let wb_g = wb[1].max(1e-4);
    let mut chan_noise = [(noise_a, noise_b); 3];
    for c in 0..3 {
        let r = (wb[c] / wb_g).clamp(0.25, 8.0);
        chan_noise[c] = (noise_a * r, noise_b * r * r);
    }

    let sample_norm = |y: isize, x: isize| -> (usize, f32) {
        let cy = y.clamp(0, (full_h as isize) - 1) as usize;
        let cx = x.clamp(0, (stride as isize) - 1) as usize;
        let c = cfa.color_at(cy, cx).min(2);
        let b = black_at(cy, cx, c);
        let w = white_at(c);
        let denom = (w - b).max(1.0);
        let v = ((raw_f32[cy * stride + cx] - b) / denom) * wb[c];
        (c, v)
    };

    let out: Vec<[f32; 3]> = (0..oh)
        .into_par_iter()
        .flat_map_iter(|oy| {
            let y0 = (crop_y + oy * bin) as isize;
            (0..ow).map(move |ox| {
                let x0 = (crop_x + ox * bin) as isize;
                let cx = x0 as f32 + 0.5 * (bin as f32 - 1.0);
                let cy = y0 as f32 + 0.5 * (bin as f32 - 1.0);
                let inv_2sig_sp = 1.0 / (2.0 * (0.55 * bin as f32).powi(2));

                let mut ch_vals: [[f32; 32]; 3] = [[0.0; 32]; 3];
                let mut ch_sp: [[f32; 32]; 3] = [[0.0; 32]; 3];
                let mut ch_cnt = [0_usize; 3];

                for dy in 0..(bin as isize) {
                    for dx in 0..(bin as isize) {
                        let py = y0 + dy;
                        let px = x0 + dx;
                        let (c, v) = sample_norm(py, px);
                        let idx = ch_cnt[c];
                        if idx < 32 {
                            let d2 = (px as f32 - cx).powi(2) + (py as f32 - cy).powi(2);
                            ch_vals[c][idx] = v;
                            ch_sp[c][idx] = (-d2 * inv_2sig_sp).exp();
                            ch_cnt[c] += 1;
                        }
                    }
                }
                if ch_cnt[0] < 2 || ch_cnt[1] < 2 || ch_cnt[2] < 2 {
                    let missing = [ch_cnt[0] < 2, ch_cnt[1] < 2, ch_cnt[2] < 2];
                    for dy in -1_isize..=(bin as isize) {
                        for dx in -1_isize..=(bin as isize) {
                            if dy >= 0 && dy < bin as isize && dx >= 0 && dx < bin as isize {
                                continue;
                            }
                            let py = y0 + dy;
                            let px = x0 + dx;
                            let (c, v) = sample_norm(py, px);
                            if !missing[c] {
                                continue;
                            }
                            let idx = ch_cnt[c];
                            if idx < 32 {
                                let d2 = (px as f32 - cx).powi(2) + (py as f32 - cy).powi(2);
                                ch_vals[c][idx] = v;
                                ch_sp[c][idx] = 0.45 * (-d2 * inv_2sig_sp).exp();
                                ch_cnt[c] += 1;
                            }
                        }
                    }
                }

                let mut rgb = [0.0_f32; 3];
                for c in 0..3 {
                    let cnt = ch_cnt[c];
                    if cnt == 0 {
                        continue;
                    }
                    let mut tmp = [0.0_f32; 32];
                    tmp[..cnt].copy_from_slice(&ch_vals[c][..cnt]);
                    let med = fast_median_slice(&mut tmp[..cnt]);
                    let (a_c, b_c) = chan_noise[c];
                    let sigma = (a_c * med.max(0.0) + b_c).sqrt().max(1e-4);
                    let inv_scale2 = 1.0 / (2.5 * sigma).powi(2);

                    let mut w_sum = 0.0_f32;
                    let mut v_sum = 0.0_f32;
                    for k in 0..cnt {
                        let dv = ch_vals[c][k] - med;
                        let w = ch_sp[c][k] / (1.0 + dv * dv * inv_scale2);
                        v_sum += w * ch_vals[c][k];
                        w_sum += w;
                    }
                    rgb[c] = v_sum / w_sum.max(1e-6);
                }
                let rec = mul_mat3(cam_to_rec2020, rgb);
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (ow as u32, oh as u32, out)
}

/// Linear Rec.2020 Poisson-Gaussian variance-weighted robust pixel binning for non-RAW & DRI DNG images.
pub fn bin_linear_rec2020_robust(
    src: &[[f32; 3]],
    w: u32,
    h: u32,
    bin_factor: u32,
) -> (u32, u32, Vec<[f32; 3]>) {
    let bin = (bin_factor as usize).clamp(1, 4);
    let wu = w as usize;
    let hu = h as usize;
    if bin <= 1 || wu < bin || hu < bin {
        return (w, h, src.to_vec());
    }

    let luma = |p: [f32; 3]| -> f32 { 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2] };
    let mut shadows = Vec::with_capacity(2048);
    let mut mids_d = Vec::with_capacity(2048);
    let mut mids_l = Vec::with_capacity(2048);
    let step_y = (hu / 48).max(1);
    let step_x = (wu / 48).max(1);
    let mut y = 1_usize;
    while y + 1 < hu {
        let mut x = 1_usize;
        while x + 1 < wu {
            let v0 = luma(src[y * wu + x]);
            let vxp = luma(src[y * wu + (x + 1)]);
            let vxm = luma(src[y * wu + (x - 1)]);
            let vyp = luma(src[(y + 1) * wu + x]);
            let vym = luma(src[(y - 1) * wu + x]);
            let d = (vxp - 2.0 * v0 + vxm)
                .abs()
                .min((vyp - 2.0 * v0 + vym).abs())
                / 6.0_f32.sqrt();
            if v0 < 0.08 {
                shadows.push(d);
            } else if v0 < 0.65 {
                mids_d.push(d);
                mids_l.push(v0);
            }
            x += step_x;
        }
        y += step_y;
    }
    let sig_s = if shadows.len() >= 16 {
        (1.4826 * fast_median_slice(&mut shadows)).clamp(1e-4, 0.06)
    } else {
        0.0025
    };
    let noise_b = (sig_s * sig_s).clamp(1e-8, 0.004);
    let noise_a = if mids_d.len() >= 16 {
        let sig_m = (1.4826 * fast_median_slice(&mut mids_d)).clamp(sig_s, 0.10);
        let l_med = fast_median_slice(&mut mids_l).max(0.08);
        ((sig_m * sig_m - noise_b) / l_med).clamp(0.0, 0.06)
    } else {
        (noise_b * 2.0).clamp(1e-6, 0.015)
    };

    let ow = wu / bin;
    let oh = hu / bin;
    let out: Vec<[f32; 3]> = (0..oh)
        .into_par_iter()
        .flat_map_iter(|oy| {
            let y0 = oy * bin;
            (0..ow).map(move |ox| {
                let x0 = ox * bin;
                let mut lums = [0.0_f32; 16];
                let mut px_buf = [[0.0_f32; 3]; 16];
                let mut cnt = 0_usize;
                for dy in 0..bin {
                    for dx in 0..bin {
                        let p = src[(y0 + dy) * wu + (x0 + dx)];
                        px_buf[cnt] = p;
                        lums[cnt] = luma(p);
                        cnt += 1;
                    }
                }
                let mut sorted_l = [0.0_f32; 16];
                sorted_l[..cnt].copy_from_slice(&lums[..cnt]);
                let med_l = fast_median_slice(&mut sorted_l[..cnt]);
                let sigma = (noise_a * med_l.max(0.0) + noise_b).sqrt().max(1e-4);
                let inv_scale2 = 1.0 / (2.6 * sigma).powi(2);

                let mut acc = [0.0_f32; 3];
                let mut wsum = 0.0_f32;
                for k in 0..cnt {
                    let dl = lums[k] - med_l;
                    let w = 1.0 / (1.0 + dl * dl * inv_scale2);
                    acc[0] += w * px_buf[k][0];
                    acc[1] += w * px_buf[k][1];
                    acc[2] += w * px_buf[k][2];
                    wsum += w;
                }
                [
                    (acc[0] / wsum.max(1e-6)).max(0.0),
                    (acc[1] / wsum.max(1e-6)).max(0.0),
                    (acc[2] / wsum.max(1e-6)).max(0.0),
                ]
            })
        })
        .collect();
    (ow as u32, oh as u32, out)
}

#[allow(clippy::too_many_arguments)]
fn demosaic_bayer_half(
    raw_f32: &[f32],
    stride: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    cfa: &rawler::CFA,
    black: [f32; 4],
    white: [f32; 4],
    wb: [f32; 4],
    cam_to_rec2020: &[[f32; 3]; 3],
) -> (u32, u32, Vec<[f32; 3]>) {
    let hw = (crop_w / 2).max(1);
    let hh = (crop_h / 2).max(1);
    let out: Vec<[f32; 3]> = (0..hh)
        .into_par_iter()
        .flat_map_iter(|hy| {
            let y0 = crop_y + hy * 2;
            (0..hw).map(move |hx| {
                let x0 = crop_x + hx * 2;
                let mut sum = [0.0_f32; 3];
                let mut cnt = [0.0_f32; 3];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let y = y0 + dy;
                        let x = x0 + dx;
                        let c = cfa.color_at(y, x).min(2);
                        let sub_idx = (y % 2) * 2 + (x % 2);
                        let denom = (white[sub_idx] - black[sub_idx]).max(1.0);
                        let v = ((raw_f32[y * stride + x] - black[sub_idx]) / denom).max(0.0);
                        sum[c] += v * wb[c];
                        cnt[c] += 1.0;
                    }
                }
                let rgb = [
                    sum[0] / cnt[0].max(1.0),
                    sum[1] / cnt[1].max(1.0),
                    sum[2] / cnt[2].max(1.0),
                ];
                let rec = mul_mat3(cam_to_rec2020, rgb);
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (hw as u32, hh as u32, out)
}

#[allow(clippy::too_many_arguments)]
fn demosaic_bayer_bilinear(
    raw_f32: &[f32],
    stride: usize,
    full_h: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    cfa: &rawler::CFA,
    black: [f32; 4],
    white: [f32; 4],
    wb: [f32; 4],
    cam_to_rec2020: &[[f32; 3]; 3],
) -> (u32, u32, Vec<[f32; 3]>) {
    let sample_norm = |y: isize, x: isize| -> (usize, f32) {
        let cy = y.clamp(0, (full_h as isize) - 1) as usize;
        let cx = x.clamp(0, (stride as isize) - 1) as usize;
        let c = cfa.color_at(cy, cx).min(2);
        let sub_idx = (cy % 2) * 2 + (cx % 2);
        let denom = (white[sub_idx] - black[sub_idx]).max(1.0);
        // Keep signed black-subtracted signal during superpixel averaging so +/- readout noise
        // cancels physically without positive half-normal purple bias!
        let v = ((raw_f32[cy * stride + cx] - black[sub_idx]) / denom) * wb[c];
        (c, v)
    };

    let out: Vec<[f32; 3]> = (0..crop_h)
        .into_par_iter()
        .flat_map_iter(|row| {
            let y = (crop_y + row) as isize;
            (0..crop_w).map(move |col| {
                let x = (crop_x + col) as isize;
                let mut sum = [0.0_f32; 3];
                let mut cnt = [0.0_f32; 3];
                let (cc, cv) = sample_norm(y, x);
                sum[cc] = cv;
                cnt[cc] = 1.0;

                for dy in -1_isize..=1 {
                    for dx in -1_isize..=1 {
                        if dy == 0 && dx == 0 {
                            continue;
                        }
                        let (nc, nv) = sample_norm(y + dy, x + dx);
                        if nc != cc {
                            let weight = if dy == 0 || dx == 0 { 1.0 } else { 0.7071 };
                            sum[nc] += nv * weight;
                            cnt[nc] += weight;
                        }
                    }
                }
                let rgb = [
                    sum[0] / cnt[0].max(1.0),
                    sum[1] / cnt[1].max(1.0),
                    sum[2] / cnt[2].max(1.0),
                ];
                let rec = mul_mat3(cam_to_rec2020, rgb);
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (crop_w as u32, crop_h as u32, out)
}

/// Generic CFA demosaicing supporting non-2x2 periodic sensors (e.g., Fujifilm X-Trans 6x6, Quad-Bayer 4x4).
#[allow(clippy::too_many_arguments)]
pub fn demosaic_generic_cfa(
    raw_f32: &[f32],
    stride: usize,
    full_h: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    cfa: &rawler::CFA,
    black_at: &(dyn Fn(usize, usize, usize) -> f32 + Sync),
    white_at: &(dyn Fn(usize) -> f32 + Sync),
    wb: [f32; 4],
    cam_to_rec2020: &[[f32; 3]; 3],
) -> (u32, u32, Vec<[f32; 3]>) {
    let rad = ((cfa.width.max(cfa.height) / 2).clamp(2, 3)) as isize;
    let sample_norm = |y: isize, x: isize| -> (usize, f32) {
        let cy = y.clamp(0, (full_h as isize) - 1) as usize;
        let cx = x.clamp(0, (stride as isize) - 1) as usize;
        let c = cfa.color_at(cy, cx).min(2);
        let b = black_at(cy, cx, c);
        let w = white_at(c);
        let denom = (w - b).max(1.0);
        let v = ((raw_f32[cy * stride + cx] - b) / denom) * wb[c];
        (c, v)
    };

    let out: Vec<[f32; 3]> = (0..crop_h)
        .into_par_iter()
        .flat_map_iter(|row| {
            let y = (crop_y + row) as isize;
            (0..crop_w).map(move |col| {
                let x = (crop_x + col) as isize;
                let mut sum = [0.0_f32; 3];
                let mut cnt = [0.0_f32; 3];
                let (cc, cv) = sample_norm(y, x);
                sum[cc] = cv;
                cnt[cc] = 1.0;

                for dy in -rad..=rad {
                    for dx in -rad..=rad {
                        if dy == 0 && dx == 0 {
                            continue;
                        }
                        let (nc, nv) = sample_norm(y + dy, x + dx);
                        if nc != cc {
                            let d2 = (dy * dy + dx * dx) as f32;
                            let weight = 1.0 / d2.sqrt();
                            sum[nc] += nv * weight;
                            cnt[nc] += weight;
                        }
                    }
                }
                let rgb = [
                    sum[0] / cnt[0].max(1.0),
                    sum[1] / cnt[1].max(1.0),
                    sum[2] / cnt[2].max(1.0),
                ];
                let rec = mul_mat3(cam_to_rec2020, rgb);
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (crop_w as u32, crop_h as u32, out)
}

pub(crate) fn oriented_dimensions(dims: (u32, u32), ori: Orientation) -> (u32, u32) {
    match ori {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Transpose
        | Orientation::Transverse => (dims.1, dims.0),
        _ => dims,
    }
}

pub(crate) fn apply_orientation_pub(
    w: u32,
    h: u32,
    src: Vec<[f32; 3]>,
    ori: Orientation,
) -> (u32, u32, Vec<[f32; 3]>) {
    let wu = w as usize;
    let hu = h as usize;
    match ori {
        Orientation::Normal | Orientation::Unknown => (w, h, src),
        Orientation::Rotate180 => {
            let mut dst = src;
            dst.reverse();
            (w, h, dst)
        }
        Orientation::HorizontalFlip => {
            let mut dst = vec![[0.0; 3]; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    dst[y * wu + (wu - 1 - x)] = src[y * wu + x];
                }
            }
            (w, h, dst)
        }
        Orientation::VerticalFlip => {
            let mut dst = vec![[0.0; 3]; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    dst[(hu - 1 - y) * wu + x] = src[y * wu + x];
                }
            }
            (w, h, dst)
        }
        Orientation::Rotate90 => {
            let mut dst = vec![[0.0; 3]; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    dst[x * hu + (hu - 1 - y)] = src[y * wu + x];
                }
            }
            (h, w, dst)
        }
        Orientation::Rotate270 => {
            let mut dst = vec![[0.0; 3]; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    dst[(wu - 1 - x) * hu + y] = src[y * wu + x];
                }
            }
            (h, w, dst)
        }
        Orientation::Transpose => {
            let mut dst = vec![[0.0; 3]; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    dst[x * hu + y] = src[y * wu + x];
                }
            }
            (h, w, dst)
        }
        Orientation::Transverse => {
            let mut dst = vec![[0.0; 3]; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    dst[(wu - 1 - x) * hu + (hu - 1 - y)] = src[y * wu + x];
                }
            }
            (h, w, dst)
        }
    }
}

pub(crate) fn resize_linear_bilinear_pub(
    src: &[[f32; 3]],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
) -> Vec<[f32; 3]> {
    let swu = sw as usize;
    let shu = sh as usize;
    let dwu = dw as usize;
    let dhu = dh as usize;

    (0..dhu)
        .into_par_iter()
        .flat_map_iter(|dy| {
            let fy = if dhu > 1 {
                dy as f32 * (shu - 1) as f32 / (dhu - 1) as f32
            } else {
                0.0
            };
            let y0 = (fy.floor() as usize).min(shu.saturating_sub(2));
            let y1 = (y0 + 1).min(shu - 1);
            let wy = fy - y0 as f32;

            (0..dwu).map(move |dx| {
                let fx = if dwu > 1 {
                    dx as f32 * (swu - 1) as f32 / (dwu - 1) as f32
                } else {
                    0.0
                };
                let x0 = (fx.floor() as usize).min(swu.saturating_sub(2));
                let x1 = (x0 + 1).min(swu - 1);
                let wx = fx - x0 as f32;

                let p00 = src[y0 * swu + x0];
                let p10 = src[y0 * swu + x1];
                let p01 = src[y1 * swu + x0];
                let p11 = src[y1 * swu + x1];

                let mut out = [0.0_f32; 3];
                for c in 0..3 {
                    let top = p00[c] * (1.0 - wx) + p10[c] * wx;
                    let bot = p01[c] * (1.0 - wx) + p11[c] * wx;
                    out[c] = top * (1.0 - wy) + bot * wy;
                }
                out
            })
        })
        .collect()
}

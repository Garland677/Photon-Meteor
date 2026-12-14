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
use crate::dng_ljpeg::{try_compute_dng_spec_cam_to_rec2020, try_decode_dng_with_dri, try_inspect_dng_metadata};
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

fn is_heif_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "heic" | "heif" | "hif")
}

fn is_heif_magic(hdr: &[u8; 16]) -> bool {
    &hdr[4..8] == b"ftyp"
        && matches!(
            &hdr[8..12],
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
        )
}

fn sniff_prefer_raw(path: &Path) -> bool {
    if is_raw_extension(path) {
        return true;
    }
    if is_tiff_extension(path) || is_jif_extension(path) || is_heif_extension(path) {
        return false;
    }
    let hdr = read_magic_header(path);
    if is_heif_magic(&hdr) {
        return false;
    }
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

fn parse_tiff_exif_orientation(tiff: &[u8]) -> Option<u16> {
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0 = read_u32(4)? as usize;
    let count = read_u16(ifd0)? as usize;
    for i in 0..count.min(256) {
        let e = ifd0 + 2 + i * 12;
        if e + 12 > tiff.len() {
            break;
        }
        let tag = read_u16(e)?;
        if tag == 0x0112 {
            let val = read_u16(e + 8)?;
            if (1..=8).contains(&val) {
                return Some(val);
            }
        }
    }
    None
}

fn read_standard_exif_orientation(path: &Path) -> u16 {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return 1,
    };
    let mut buf = vec![0u8; 131_072];
    let n = match f.read(&mut buf) {
        Ok(n) if n >= 8 => n,
        _ => return 1,
    };
    let data = &buf[..n];
    // Standalone TIFF
    if &data[0..2] == b"II" || &data[0..2] == b"MM" {
        return parse_tiff_exif_orientation(data).unwrap_or(1);
    }
    // JPEG SOI (FF D8) -> scan APP1 (FF E1) for "Exif\0\0"
    if data[0] == 0xFF && data[1] == 0xD8 {
        let mut pos = 2usize;
        while pos + 4 <= data.len() {
            if data[pos] != 0xFF {
                break;
            }
            while pos < data.len() && data[pos] == 0xFF {
                pos += 1;
            }
            if pos >= data.len() {
                break;
            }
            let marker = data[pos];
            pos += 1;
            if marker == 0xDA || marker == 0xD9 {
                break;
            }
            if pos + 2 > data.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            if seg_len < 2 || pos + seg_len > data.len() {
                break;
            }
            let seg = &data[pos + 2..pos + seg_len];
            if marker == 0xE1 && seg.len() >= 14 && &seg[0..6] == b"Exif\0\0" {
                if let Some(ori) = parse_tiff_exif_orientation(&seg[6..]) {
                    return ori;
                }
            }
            pos += seg_len;
        }
    }
    1
}

fn apply_exif_orientation_dyn(img: image::DynamicImage, ori: u16) -> image::DynamicImage {
    match ori {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

fn decode_standard_to_dyn(path: &Path) -> Result<image::DynamicImage, CoreError> {
    let reader = open_standard_reader(path)?;
    let img = reader.decode().map_err(|e| CoreError::Decode(e.to_string()))?;
    let ori = read_standard_exif_orientation(path);
    Ok(apply_exif_orientation_dyn(img, ori))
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
        if let Ok((raw_w, raw_h)) = reader.into_dimensions() {
            let ori = read_standard_exif_orientation(path);
            let (w, h) = if matches!(ori, 5 | 6 | 7 | 8) { (raw_h, raw_w) } else { (raw_w, raw_h) };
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
    let cam_to_rec2020 = try_compute_dng_spec_cam_to_rec2020(path, wb)
        .unwrap_or_else(|| compute_cam_to_rec2020(&raw));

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

    let mut raw_f32: Vec<f32> = match &raw.data {
        RawImageData::Integer(v) => v.par_iter().map(|&x| x as f32).collect(),
        RawImageData::Float(v) => v.clone(),
    };

    let (dem_w, dem_h, mut rgb_pixels) = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(cfg) if raw.cpp == 1 => {
            let is_2x2 = cfg.cfa.width == 2 && cfg.cfa.height == 2;
            if is_2x2 {
                let black = raw.blacklevel.as_bayer_array();
                let white = raw.whitelevel.as_bayer_array();
                let blk_avg = (black[0] + black[1] + black[2] + black[3]) * 0.25;
                let wht_avg = (white[0] + white[1] + white[2] + white[3]) * 0.25;
                // Normalize hot-pixel threshold back to 0-EV reference dynamic range on HDR DNGs
                // whose WhiteLevel was stretched to hold +1..+10 EV highlight headroom.
                let hdr_stops = crate::hdr_merge::read_pm_hdr_headroom_stops(path).unwrap_or(0.0);
                let hdr_scale = if hdr_stops > 0.05 { 2.0_f32.powf(hdr_stops) } else { 1.0_f32 };
                let eff_wht_0ev = blk_avg + ((wht_avg - blk_avg).max(1.0) / hdr_scale);
                suppress_bayer_hot_pixels(
                    &mut raw_f32,
                    raw.width,
                    raw.height,
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    blk_avg,
                    eff_wht_0ev,
                );
            }
            if bin >= 2 {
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
                    demosaic_bayer_malvar_he_cutler(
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
                        let rec = mul_mat3(&cam_to_rec2020, clip_wb_highlights_cam_rgb([r, g, b], wb));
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

    // Restore physical HDR highlight headroom for Photon Meteor multi-frame merged DNGs.
    // Note: if any pixel was clipped at the base-frame ceiling (raw ~= 1.0 / gain) without -EV
    // recovery, clamp neutral highlights cleanly so WB multiplication cannot produce magenta.
    if let Some(hdr_stops) = crate::hdr_merge::read_pm_hdr_headroom_stops(path) {
        if hdr_stops > 1e-4 {
            let gain = 2.0_f32.powf(hdr_stops);
            rgb_pixels.par_iter_mut().for_each(|px| {
                px[0] *= gain;
                px[1] *= gain;
                px[2] *= gain;
            });
        }
    }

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

#[inline]
fn clip_wb_highlights_cam_rgb(rgb: [f32; 3], wb: [f32; 4]) -> [f32; 3] {
    let w0 = wb[0].max(1e-4);
    let w1 = wb[1].max(1e-4);
    let w2 = wb[2].max(1e-4);
    let raw_r = rgb[0] / w0;
    let raw_g = rgb[1] / w1;
    let raw_b = rgb[2] / w2;
    let max_raw = raw_r.max(raw_g).max(raw_b);
    if max_raw <= 0.94 {
        return rgb;
    }
    let t = ((max_raw - 0.94) / 0.06).clamp(0.0, 1.0);
    let ceil = w0.min(w1).min(w2);
    [
        rgb[0] + t * (rgb[0].min(ceil) - rgb[0]),
        rgb[1] + t * (rgb[1].min(ceil) - rgb[1]),
        rgb[2] + t * (rgb[2].min(ceil) - rgb[2]),
    ]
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

fn illuminant_cct_kelvin(ill: Illuminant) -> Option<f32> {
    match ill {
        Illuminant::A | Illuminant::Tungsten => Some(2856.0),
        Illuminant::IsoStudioTungsten => Some(3200.0),
        Illuminant::WhiteFluorescent => Some(3450.0),
        Illuminant::CoolWhiteFluorescent => Some(4150.0),
        Illuminant::Fluorescent => Some(4200.0),
        Illuminant::B => Some(4874.0),
        Illuminant::D50 | Illuminant::DaylightWhiteFluorescent => Some(5000.0),
        Illuminant::D55 | Illuminant::Daylight | Illuminant::FineWeather | Illuminant::Flash => {
            Some(5500.0)
        }
        Illuminant::D65 | Illuminant::CloudyWeather | Illuminant::DaylightFluorescent => {
            Some(6504.0)
        }
        Illuminant::C => Some(6774.0),
        Illuminant::D75 | Illuminant::Shade => Some(7500.0),
        Illuminant::Unknown => None,
    }
}

fn mccamy_cct_from_xyz(xyz: [f32; 3]) -> Option<f32> {
    let sum = xyz[0] + xyz[1] + xyz[2];
    if !sum.is_finite() || sum <= 1e-6 {
        return None;
    }
    let x = (xyz[0] / sum) as f64;
    let y = (xyz[1] / sum) as f64;
    let denom = 0.1858 - y;
    if denom.abs() < 1e-6 {
        return None;
    }
    let n = (x - 0.3320) / denom;
    let cct = 449.0 * n * n * n + 3525.0 * n * n + 6823.3 * n + 5520.33;
    if cct.is_finite() {
        Some((cct as f32).clamp(1800.0, 15000.0))
    } else {
        None
    }
}

/// DNG 1.4 dual-illuminant ColorMatrix interpolation (reciprocal-temperature / mired weighting)
/// driven by AsShotNeutral (`1 / wb_coeffs`), eliminating warm-indoor vs. daylight color shifts.
fn interpolate_dual_illuminant_xyz_to_cam(
    entries: &[(f32, [[f32; 3]; 3])],
    wb: [f32; 4],
) -> Option<[[f32; 3]; 3]> {
    if entries.len() < 2 {
        return entries.first().map(|(_, m)| *m);
    }
    let mut sorted: Vec<(f32, [[f32; 3]; 3])> = entries.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (t1, m1) = sorted[0];
    let (t2, m2) = *sorted.last().unwrap();
    if (t2 - t1).abs() < 50.0 {
        return Some(m2);
    }

    let as_shot_neutral = [
        1.0 / wb[0].max(1e-4),
        1.0 / wb[1].max(1e-4),
        1.0 / wb[2].max(1e-4),
    ];

    let inv_t1 = 1.0 / t1;
    let inv_t2 = 1.0 / t2;
    let inv_span = inv_t2 - inv_t1; // negative since t2 > t1
    if inv_span.abs() < 1e-9 {
        return Some(m2);
    }

    let mut weight = 0.5_f32; // 0.0 => m1 (warm), 1.0 => m2 (cool)
    let mut mat = m2;
    for _ in 0..5 {
        for r in 0..3 {
            for c in 0..3 {
                mat[r][c] = m1[r][c] * (1.0 - weight) + m2[r][c] * weight;
            }
        }
        let Some(cam_to_xyz) = invert_3x3(mat) else {
            break;
        };
        let xyz = mul_mat3(&cam_to_xyz, as_shot_neutral);
        let Some(cct) = mccamy_cct_from_xyz(xyz) else {
            break;
        };
        let next_w = ((1.0 / cct - inv_t1) / inv_span).clamp(0.0, 1.0);
        if (next_w - weight).abs() < 1e-4 {
            weight = next_w;
            break;
        }
        weight = next_w;
    }
    for r in 0..3 {
        for c in 0..3 {
            mat[r][c] = m1[r][c] * (1.0 - weight) + m2[r][c] * weight;
        }
    }
    Some(mat)
}

fn extract_xyz_to_cam(raw: &RawImage) -> [[f32; 3]; 3] {
    let mut calibrated: Vec<(f32, [[f32; 3]; 3])> = Vec::new();
    for (&ill, m) in &raw.color_matrix {
        if m.len() >= 9 && m[0..9].iter().any(|&v| v.abs() > 1e-6) {
            if let Some(cct) = illuminant_cct_kelvin(ill) {
                calibrated.push((
                    cct,
                    [
                        [m[0], m[1], m[2]],
                        [m[3], m[4], m[5]],
                        [m[6], m[7], m[8]],
                    ],
                ));
            }
        }
    }
    if calibrated.len() >= 2 {
        let wb = normalize_wb(raw);
        if let Some(interp) = interpolate_dual_illuminant_xyz_to_cam(&calibrated, wb) {
            return interp;
        }
    }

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
fn mitchell_netravali(x: f32) -> f32 {
    // Mitchell-Netravali cubic kernel (B = 1/3, C = 1/3, support radius = 2.0).
    // Provides isotropic anti-aliasing with minimal ringing on sharp linear HDR edges.
    let ax = x.abs();
    if ax < 1.0 {
        ((7.0 * ax - 12.0) * ax * ax + (16.0 / 3.0)) / 6.0
    } else if ax < 2.0 {
        ((((-7.0 / 3.0) * ax + 12.0) * ax - 20.0) * ax + (32.0 / 3.0)) / 6.0
    } else {
        0.0
    }
}

struct ResamplePlan1D {
    starts: Vec<usize>,
    lens: Vec<usize>,
    indices: Vec<usize>,
    weights: Vec<f32>,
}

fn build_mitchell_plan_1d(src_len: usize, dst_len: usize) -> ResamplePlan1D {
    let mut starts = Vec::with_capacity(dst_len);
    let mut lens = Vec::with_capacity(dst_len);
    let scale = src_len as f32 / dst_len.max(1) as f32;
    let filter_scale = scale.max(1.0);
    let support = 2.0 * filter_scale;
    let est_taps = ((2.0 * support).ceil() as usize + 2) * dst_len;
    let mut indices = Vec::with_capacity(est_taps);
    let mut weights = Vec::with_capacity(est_taps);
    let max_idx = src_len.saturating_sub(1);

    let mut local_idx: Vec<usize> = Vec::with_capacity(32);
    let mut local_w: Vec<f32> = Vec::with_capacity(32);

    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * scale - 0.5;
        let left = (center - support).floor() as isize;
        let right = (center + support).ceil() as isize;

        local_idx.clear();
        local_w.clear();
        let mut w_sum = 0.0_f32;

        for s in left..=right {
            let w = mitchell_netravali((s as f32 - center) / filter_scale);
            if w.abs() < 1e-7 {
                continue;
            }
            let ci = s.clamp(0, max_idx as isize) as usize;
            if let Some(pos) = local_idx.iter().position(|&idx| idx == ci) {
                local_w[pos] += w;
            } else {
                local_idx.push(ci);
                local_w.push(w);
            }
            w_sum += w;
        }

        let start = indices.len();
        if w_sum.abs() > 1e-6 && !local_idx.is_empty() {
            let inv_w = 1.0 / w_sum;
            for k in 0..local_idx.len() {
                indices.push(local_idx[k]);
                weights.push(local_w[k] * inv_w);
            }
        } else {
            let nearest = (center.round() as isize).clamp(0, max_idx as isize) as usize;
            indices.push(nearest);
            weights.push(1.0);
        }
        starts.push(start);
        lens.push(indices.len() - start);
    }

    ResamplePlan1D {
        starts,
        lens,
        indices,
        weights,
    }
}

/// Two-pass separable anti-aliased Mitchell-Netravali linear RGB resampler.
/// Preserves energy conservation and eliminates horizontal/vertical grid aliasing
/// across both integer pixel binning and arbitrary preview downscale ratios.
fn resample_linear_separable_mitchell(
    src: &[[f32; 3]],
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    clamp_non_neg: bool,
) -> Vec<[f32; 3]> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    if sw == dw && sh == dh {
        if clamp_non_neg {
            return src
                .iter()
                .map(|p| [p[0].max(0.0), p[1].max(0.0), p[2].max(0.0)])
                .collect();
        }
        return src.to_vec();
    }

    let plan_x = build_mitchell_plan_1d(sw, dw);
    let plan_y = build_mitchell_plan_1d(sh, dh);

    // Pass 1: Horizontal resample (sw -> dw) for each source row in parallel.
    let tmp: Vec<[f32; 3]> = (0..sh)
        .into_par_iter()
        .flat_map_iter(|sy| {
            let row = &src[sy * sw..(sy + 1) * sw];
            let plan_x = &plan_x;
            (0..dw).map(move |dx| {
                let start = plan_x.starts[dx];
                let end = start + plan_x.lens[dx];
                let mut r = 0.0_f32;
                let mut g = 0.0_f32;
                let mut b = 0.0_f32;
                for t in start..end {
                    let p = row[plan_x.indices[t]];
                    let w = plan_x.weights[t];
                    r += p[0] * w;
                    g += p[1] * w;
                    b += p[2] * w;
                }
                [r, g, b]
            })
        })
        .collect();

    // Pass 2: Vertical resample (sh -> dh) for each destination row in parallel.
    (0..dh)
        .into_par_iter()
        .flat_map_iter(|dy| {
            let start = plan_y.starts[dy];
            let end = start + plan_y.lens[dy];
            let tmp = &tmp;
            let plan_y = &plan_y;
            (0..dw).map(move |dx| {
                let mut r = 0.0_f32;
                let mut g = 0.0_f32;
                let mut b = 0.0_f32;
                for t in start..end {
                    let p = tmp[plan_y.indices[t] * dw + dx];
                    let w = plan_y.weights[t];
                    r += p[0] * w;
                    g += p[1] * w;
                    b += p[2] * w;
                }
                if clamp_non_neg {
                    [r.max(0.0), g.max(0.0), b.max(0.0)]
                } else {
                    [r, g, b]
                }
            })
        })
        .collect()
}

/// Phase-aligned linear pixel binning (`2x2`, `3x3`, `4x4`) on 2x2 Bayer raw data.
///
/// Pipeline:
/// 1. Streaming per-row 5x5 Malvar-He-Cutler gradient-corrected linear demosaicing in signed
///    white-balanced camera RGB space (co-locates R/G/B at every sensor photosite, eliminating
///    2x2 half-pixel chroma offset and 3x3 odd/even Bayer phase grids, while preserving negative
///    readout noise so dark regions average unbiased without purple shadow lift).
/// 2. Fused 1D horizontal + 1D vertical separable Mitchell-Netravali anti-aliased linear binning
///    directly to `(crop_w / bin, crop_h / bin)` without allocating a full-res RGB buffer.
/// 3. Highlight WB clipping + `cam_to_rec2020` matrix conversion at the binned resolution.
#[allow(clippy::too_many_arguments)]
/// Anti-ringing edge-bounded Malvar-He-Cutler 5x5 Bayer demosaic kernel at a single pixel.
/// Preserves full cross-channel sharpening on normal textures while bounding interpolated
/// channels to immediate same-color neighbor extrema on high-contrast HDR highlight edges,
/// eliminating negative overshoot (pure black spots) and cross-channel false color fringes.
#[inline(always)]
fn malvar_he_cutler_bounded_pixel<F>(
    cfa: &rawler::CFA,
    y: isize,
    x: isize,
    s: F,
) -> [f32; 3]
where
    F: Fn(isize, isize) -> f32,
{
    let c = cfa.color_at(y as usize, x as usize).min(2);
    let v0 = s(0, 0);
    let n_u = s(-1, 0);
    let n_d = s(1, 0);
    let n_l = s(0, -1);
    let n_r = s(0, 1);
    let d_ul = s(-1, -1);
    let d_ur = s(-1, 1);
    let d_dl = s(1, -1);
    let d_dr = s(1, 1);
    // Immediate 3x3 neighborhood bounds: preserves 100% of 1px Nyquist cross-channel sharpness
    // while strictly preventing 5x5 outer taps (s(+-2,0), s(0,+-2)) from ringing across 50:1..200:1
    // HDR highlight edges into negative values (pure black spots) or false pure-color halos.
    let p3_min = v0
        .min(n_u)
        .min(n_d)
        .min(n_l)
        .min(n_r)
        .min(d_ul)
        .min(d_ur)
        .min(d_dl)
        .min(d_dr)
        .max(0.0);
    let p3_max = v0
        .max(n_u)
        .max(n_d)
        .max(n_l)
        .max(n_r)
        .max(d_ul)
        .max(d_ur)
        .max(d_dl)
        .max(d_dr)
        .max(p3_min);

    let v0_pos = v0.max(0.0);
    if c == 0 || c == 2 {
        let c_u = s(-2, 0);
        let c_d = s(2, 0);
        let c_l = s(0, -2);
        let c_r = s(0, 2);
        let c_sum = c_u + c_d + c_l + c_r;
        // Edge-directed Hamilton-Adams green interpolation: follows curved/diagonal HDR
        // highlight rims along the edge tangent instead of isotropically averaging across
        // the edge, eliminating 1-2px zipper/sawtooth artifacts while preserving 1px detail.
        let dh = (n_l - n_r).abs() + (2.0 * v0 - c_l - c_r).abs();
        let dv = (n_u - n_d).abs() + (2.0 * v0 - c_u - c_d).abs();
        let gh = 0.5 * (n_l + n_r) + 0.25 * (2.0 * v0 - c_l - c_r);
        let gv = 0.5 * (n_u + n_d) + 0.25 * (2.0 * v0 - c_u - c_d);
        let eps = 1e-4_f32 + 0.01 * p3_max;
        let wh = 1.0 / (dh * dh + eps * eps);
        let wv = 1.0 / (dv * dv + eps * eps);
        let g_raw = (wh * gh + wv * gv) / (wh + wv);
        let opp_raw = (6.0 * v0 + 2.0 * (d_ul + d_ur + d_dl + d_dr) - 1.5 * c_sum) * 0.125;
        let g = g_raw.clamp(p3_min, p3_max);
        let opp = opp_raw.clamp(p3_min, p3_max);
        if c == 0 {
            [v0_pos, g, opp]
        } else {
            [opp, g, v0_pos]
        }
    } else {
        let h_color = cfa.color_at(y as usize, (x as usize) + 1).min(2);
        let diag = d_ul + d_ur + d_dl + d_dr;
        let h2 = s(0, -2) + s(0, 2);
        let v2 = s(-2, 0) + s(2, 0);
        let vh_raw = (5.0 * v0 + 4.0 * (n_l + n_r) - (h2 + diag) + 0.5 * v2) * 0.125;
        let vv_raw = (5.0 * v0 + 4.0 * (n_u + n_d) - (v2 + diag) + 0.5 * h2) * 0.125;
        let vh = vh_raw.clamp(p3_min, p3_max);
        let vv = vv_raw.clamp(p3_min, p3_max);
        if h_color == 0 {
            [vh, v0_pos, vv]
        } else {
            [vv, v0_pos, vh]
        }
    }
}

pub(crate) fn demosaic_bayer_binned_robust(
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
) -> (u32, u32, Vec<[f32; 3]>) {
    let bin = bin.clamp(1, 4);
    let ow = (crop_w / bin).max(1);
    let oh = (crop_h / bin).max(1);

    let y_min = crop_y as isize;
    let y_max = ((crop_y + crop_h).min(full_h)).saturating_sub(1) as isize;
    let x_min = crop_x as isize;
    let x_max = ((crop_x + crop_w).min(stride)).saturating_sub(1) as isize;

    // Parity-preserving reflection at crop borders so Bayer CFA color alignment never flips.
    let reflect_coord = |v: isize, center: isize, lo: isize, hi: isize| -> usize {
        if v < lo || v > hi {
            (2 * center - v).clamp(lo, hi) as usize
        } else {
            v as usize
        }
    };

    let sample_norm = |py: isize, px: isize, cy_center: isize, cx_center: isize| -> f32 {
        let cy = reflect_coord(py, cy_center, y_min, y_max);
        let cx = reflect_coord(px, cx_center, x_min, x_max);
        let c = cfa.color_at(cy, cx).min(2);
        let sub_idx = (cy % 2) * 2 + (cx % 2);
        let denom = (white[sub_idx] - black[sub_idx]).max(1.0);
        // Keep signed black-subtracted signal during linear demosaic + binning so +/- readout
        // noise cancels physically without positive half-normal purple shadow bias.
        ((raw_f32[cy * stride + cx] - black[sub_idx]) / denom) * wb[c]
    };

    let plan_x = build_mitchell_plan_1d(crop_w, ow);
    let plan_y = build_mitchell_plan_1d(crop_h, oh);

    // Pass 1 (Fused): Per-row 5x5 Malvar-He-Cutler signed demosaic + horizontal Mitchell resample.
    // Allocates only `ow * crop_h` intermediate buffer instead of full-resolution `crop_w * crop_h`.
    let horiz: Vec<[f32; 3]> = (0..crop_h)
        .into_par_iter()
        .flat_map_iter(|row| {
            let y = (crop_y + row) as isize;
            let mut row_rgb = vec![[0.0_f32; 3]; crop_w];
            for col in 0..crop_w {
                let x = (crop_x + col) as isize;
                let s = |dy: isize, dx: isize| sample_norm(y + dy, x + dx, y, x);
                row_rgb[col] = malvar_he_cutler_bounded_pixel(cfa, y, x, s);
            }

            let mut out_row = Vec::with_capacity(ow);
            for dx in 0..ow {
                let start = plan_x.starts[dx];
                let end = start + plan_x.lens[dx];
                let mut r = 0.0_f32;
                let mut g = 0.0_f32;
                let mut b = 0.0_f32;
                let mut min_r = f32::INFINITY;
                let mut max_r = f32::NEG_INFINITY;
                let mut min_g = f32::INFINITY;
                let mut max_g = f32::NEG_INFINITY;
                let mut min_b = f32::INFINITY;
                let mut max_b = f32::NEG_INFINITY;
                for t in start..end {
                    let p = row_rgb[plan_x.indices[t]];
                    let w = plan_x.weights[t];
                    r += p[0] * w;
                    g += p[1] * w;
                    b += p[2] * w;
                    min_r = min_r.min(p[0]);
                    max_r = max_r.max(p[0]);
                    min_g = min_g.min(p[1]);
                    max_g = max_g.max(p[1]);
                    min_b = min_b.min(p[2]);
                    max_b = max_b.max(p[2]);
                }
                // Anti-ringing clamp prevents Mitchell negative side-lobes from creating
                // black spots or chromatic halos around 100:1 HDR highlight edges.
                out_row.push([
                    r.clamp(min_r.max(0.0), max_r.max(0.0)),
                    g.clamp(min_g.max(0.0), max_g.max(0.0)),
                    b.clamp(min_b.max(0.0), max_b.max(0.0)),
                ]);
            }
            out_row
        })
        .collect();

    // Pass 2: Vertical Mitchell resample (anti-ringing clamped) + highlight WB clipping + Rec.2020.
    let out: Vec<[f32; 3]> = (0..oh)
        .into_par_iter()
        .flat_map_iter(|dy| {
            let start = plan_y.starts[dy];
            let end = start + plan_y.lens[dy];
            let horiz = &horiz;
            let plan_y = &plan_y;
            (0..ow).map(move |dx| {
                let mut r = 0.0_f32;
                let mut g = 0.0_f32;
                let mut b = 0.0_f32;
                let mut min_r = f32::INFINITY;
                let mut max_r = f32::NEG_INFINITY;
                let mut min_g = f32::INFINITY;
                let mut max_g = f32::NEG_INFINITY;
                let mut min_b = f32::INFINITY;
                let mut max_b = f32::NEG_INFINITY;
                for t in start..end {
                    let p = horiz[plan_y.indices[t] * ow + dx];
                    let w = plan_y.weights[t];
                    r += p[0] * w;
                    g += p[1] * w;
                    b += p[2] * w;
                    min_r = min_r.min(p[0]);
                    max_r = max_r.max(p[0]);
                    min_g = min_g.min(p[1]);
                    max_g = max_g.max(p[1]);
                    min_b = min_b.min(p[2]);
                    max_b = max_b.max(p[2]);
                }
                let rgb = [
                    r.clamp(min_r.max(0.0), max_r.max(0.0)),
                    g.clamp(min_g.max(0.0), max_g.max(0.0)),
                    b.clamp(min_b.max(0.0), max_b.max(0.0)),
                ];
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb(rgb, wb));
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();

    (ow as u32, oh as u32, out)
}

/// Phase-aligned linear pixel binning supporting generic CFA patterns (X-Trans 6x6 / Quad-Bayer 4x4).
/// Performs streaming signed linear demosaicing fused with separable Mitchell-Netravali downsampling.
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
) -> (u32, u32, Vec<[f32; 3]>) {
    let bin = bin.clamp(1, 4);
    let ow = (crop_w / bin).max(1);
    let oh = (crop_h / bin).max(1);

    let y_min = crop_y as isize;
    let y_max = ((crop_y + crop_h).min(full_h)).saturating_sub(1) as isize;
    let x_min = crop_x as isize;
    let x_max = ((crop_x + crop_w).min(stride)).saturating_sub(1) as isize;

    let sample_norm = |py: isize, px: isize| -> (usize, f32) {
        let cy = py.clamp(y_min, y_max) as usize;
        let cx = px.clamp(x_min, x_max) as usize;
        let c = cfa.color_at(cy, cx).min(2);
        let b = black_at(cy, cx, c);
        let w = white_at(c);
        let denom = (w - b).max(1.0);
        let v = ((raw_f32[cy * stride + cx] - b) / denom) * wb[c];
        (c, v)
    };

    let plan_x = build_mitchell_plan_1d(crop_w, ow);
    let plan_y = build_mitchell_plan_1d(crop_h, oh);

    // Pass 1 (Fused): Per-row signed linear neighborhood demosaic + horizontal Mitchell resample.
    let horiz: Vec<[f32; 3]> = (0..crop_h)
        .into_par_iter()
        .flat_map_iter(|row| {
            let y = (crop_y + row) as isize;
            let mut row_rgb = vec![[0.0_f32; 3]; crop_w];
            for col in 0..crop_w {
                let x = (crop_x + col) as isize;
                let mut sums = [0.0_f32; 3];
                let mut wts = [0.0_f32; 3];
                for dy in -1_isize..=1 {
                    for dx in -1_isize..=1 {
                        let (c, v) = sample_norm(y + dy, x + dx);
                        let w = match dy.abs() + dx.abs() {
                            0 => 4.0_f32,
                            1 => 2.0_f32,
                            _ => 1.0_f32,
                        };
                        sums[c] += v * w;
                        wts[c] += w;
                    }
                }
                if wts[0] == 0.0 || wts[1] == 0.0 || wts[2] == 0.0 {
                    for dy in -2_isize..=2 {
                        for dx in -2_isize..=2 {
                            if dy.abs() <= 1 && dx.abs() <= 1 {
                                continue;
                            }
                            let (c, v) = sample_norm(y + dy, x + dx);
                            if wts[c] == 0.0 {
                                let w = 1.0 / ((dy * dy + dx * dx) as f32);
                                sums[c] += v * w;
                                wts[c] += w;
                            }
                        }
                    }
                }
                row_rgb[col] = [
                    if wts[0] > 0.0 { sums[0] / wts[0] } else { 0.0 },
                    if wts[1] > 0.0 { sums[1] / wts[1] } else { 0.0 },
                    if wts[2] > 0.0 { sums[2] / wts[2] } else { 0.0 },
                ];
            }

            let mut out_row = Vec::with_capacity(ow);
            for dx in 0..ow {
                let start = plan_x.starts[dx];
                let end = start + plan_x.lens[dx];
                let mut r = 0.0_f32;
                let mut g = 0.0_f32;
                let mut b = 0.0_f32;
                for t in start..end {
                    let p = row_rgb[plan_x.indices[t]];
                    let w = plan_x.weights[t];
                    r += p[0] * w;
                    g += p[1] * w;
                    b += p[2] * w;
                }
                out_row.push([r, g, b]);
            }
            out_row
        })
        .collect();

    // Pass 2: Vertical Mitchell resample + highlight WB clipping + Rec.2020 conversion.
    let out: Vec<[f32; 3]> = (0..oh)
        .into_par_iter()
        .flat_map_iter(|dy| {
            let start = plan_y.starts[dy];
            let end = start + plan_y.lens[dy];
            let horiz = &horiz;
            let plan_y = &plan_y;
            (0..ow).map(move |dx| {
                let mut r = 0.0_f32;
                let mut g = 0.0_f32;
                let mut b = 0.0_f32;
                for t in start..end {
                    let p = horiz[plan_y.indices[t] * ow + dx];
                    let w = plan_y.weights[t];
                    r += p[0] * w;
                    g += p[1] * w;
                    b += p[2] * w;
                }
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb([r, g, b], wb));
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();

    (ow as u32, oh as u32, out)
}

/// Anti-aliased separable linear Rec.2020 pixel binning for non-RAW & DRI DNG images.
/// Eliminates hard non-overlapping block boundaries and nonlinear median phase-flipping
/// that caused horizontal/vertical grid distortion on edges and fine textures, while
/// achieving near-optimal `1/B^2` linear variance reduction.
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

    let ow = wu / bin;
    let oh = hu / bin;
    let out = resample_linear_separable_mitchell(src, wu, hu, ow, oh, true);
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
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb(rgb, wb));
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (hw as u32, hh as u32, out)
}

/// High-resolution 5x5 Malvar-He-Cutler gradient-corrected linear Bayer demosaicing.
/// Preserves full per-pixel Nyquist detail and crisp micro-contrast/grain without the
/// low-pass softening of 3x3 isotropic bilinear averaging, while keeping signed
/// black-subtracted signal before highlight WB clipping to avoid shadow purple bias.
#[allow(clippy::too_many_arguments)]
pub(crate) fn demosaic_bayer_malvar_he_cutler(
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
    let min_x = crop_x as isize;
    let max_x = (crop_x + crop_w).saturating_sub(1).min(stride.saturating_sub(1)) as isize;
    let min_y = crop_y as isize;
    let max_y = (crop_y + crop_h).saturating_sub(1).min(full_h.saturating_sub(1)) as isize;

    let sample_norm = |y: isize, x: isize, ref_y: isize, ref_x: isize| -> f32 {
        let mut cy = y;
        let mut cx = x;
        if cy < min_y {
            cy = min_y + ((y - min_y).rem_euclid(2));
        } else if cy > max_y {
            cy = max_y - ((max_y - y).rem_euclid(2));
        }
        if cx < min_x {
            cx = min_x + ((x - min_x).rem_euclid(2));
        } else if cx > max_x {
            cx = max_x - ((max_x - x).rem_euclid(2));
        }
        let cy = cy.clamp(0, (full_h as isize) - 1) as usize;
        let cx = cx.clamp(0, (stride as isize) - 1) as usize;
        let _ = (ref_y, ref_x);
        let c = cfa.color_at(cy, cx).min(2);
        let sub_idx = (cy % 2) * 2 + (cx % 2);
        let denom = (white[sub_idx] - black[sub_idx]).max(1.0);
        ((raw_f32[cy * stride + cx] - black[sub_idx]) / denom) * wb[c]
    };

    // Pass 1: Precompute normalized Bayer plane and Edge-Directed Hamilton-Adams Green plane.
    // Following the edge tangent for G + reconstructing R/B via smooth color-difference (R-G, B-G)
    // eliminates 1-2px zipper/sawtooth and false-color fringes on curved/diagonal HDR highlight rims.
    let mut bayer_norm = vec![0.0_f32; crop_w * crop_h];
    bayer_norm
        .par_chunks_mut(crop_w)
        .enumerate()
        .for_each(|(row, dst)| {
            let y = (crop_y + row) as isize;
            for col in 0..crop_w {
                let x = (crop_x + col) as isize;
                dst[col] = sample_norm(y, x, y, x);
            }
        });

    let b_at = |r: isize, c: isize| -> f32 {
        let rr = if r < 0 {
            r.rem_euclid(2) as usize
        } else if r >= crop_h as isize {
            let max_r = crop_h.saturating_sub(1) as isize;
            (max_r - (r - max_r).rem_euclid(2)).max(0) as usize
        } else {
            r as usize
        };
        let cc = if c < 0 {
            c.rem_euclid(2) as usize
        } else if c >= crop_w as isize {
            let max_c = crop_w.saturating_sub(1) as isize;
            (max_c - (c - max_c).rem_euclid(2)).max(0) as usize
        } else {
            c as usize
        };
        bayer_norm[rr * crop_w + cc]
    };

    let mut g_plane = vec![0.0_f32; crop_w * crop_h];
    g_plane
        .par_chunks_mut(crop_w)
        .enumerate()
        .for_each(|(row, g_row)| {
            let y = crop_y + row;
            let ri = row as isize;
            for col in 0..crop_w {
                let x = crop_x + col;
                let ci = col as isize;
                let ch = cfa.color_at(y, x).min(2);
                let v0 = bayer_norm[row * crop_w + col];
                if ch == 1 {
                    g_row[col] = v0.max(0.0);
                } else {
                    let n_u = b_at(ri - 1, ci);
                    let n_d = b_at(ri + 1, ci);
                    let n_l = b_at(ri, ci - 1);
                    let n_r = b_at(ri, ci + 1);
                    let c_u = b_at(ri - 2, ci);
                    let c_d = b_at(ri + 2, ci);
                    let c_l = b_at(ri, ci - 2);
                    let c_r = b_at(ri, ci + 2);
                    let g_min = n_u.min(n_d).min(n_l).min(n_r).max(0.0);
                    let g_max = n_u.max(n_d).max(n_l).max(n_r).max(g_min);
                    let dh = (n_l - n_r).abs() + (2.0 * v0 - c_l - c_r).abs();
                    let dv = (n_u - n_d).abs() + (2.0 * v0 - c_u - c_d).abs();
                    let gh = 0.5 * (n_l + n_r) + 0.25 * (2.0 * v0 - c_l - c_r);
                    let gv = 0.5 * (n_u + n_d) + 0.25 * (2.0 * v0 - c_u - c_d);
                    let eps = 1e-4_f32 + 0.01 * g_max;
                    let wh = 1.0 / (dh * dh + eps * eps);
                    let wv = 1.0 / (dv * dv + eps * eps);
                    let g_est = (wh * gh + wv * gv) / (wh + wv);
                    g_row[col] = g_est.clamp(g_min, g_max);
                }
            }
        });

    let g_at = |r: isize, c: isize| -> f32 {
        let rr = r.clamp(0, crop_h.saturating_sub(1) as isize) as usize;
        let cc = c.clamp(0, crop_w.saturating_sub(1) as isize) as usize;
        g_plane[rr * crop_w + cc]
    };

    // Pass 2: Reconstruct R & B using smooth color-difference (C - G) interpolation.
    let out: Vec<[f32; 3]> = (0..crop_h)
        .into_par_iter()
        .flat_map_iter(|row| {
            let y = crop_y + row;
            let ri = row as isize;
            let b_at_ref = &b_at;
            let g_at_ref = &g_at;
            let bayer_ref = &bayer_norm;
            let g_ref = &g_plane;
            (0..crop_w).map(move |col| {
                let x = crop_x + col;
                let ci = col as isize;
                let idx = row * crop_w + col;
                let ch = cfa.color_at(y, x).min(2);
                let v0 = bayer_ref[idx].max(0.0);
                let g = g_ref[idx];
                let rgb = if ch == 0 || ch == 2 {
                    let d_ul = b_at_ref(ri - 1, ci - 1) - g_at_ref(ri - 1, ci - 1);
                    let d_ur = b_at_ref(ri - 1, ci + 1) - g_at_ref(ri - 1, ci + 1);
                    let d_dl = b_at_ref(ri + 1, ci - 1) - g_at_ref(ri + 1, ci - 1);
                    let d_dr = b_at_ref(ri + 1, ci + 1) - g_at_ref(ri + 1, ci + 1);
                    let opp = (g + 0.25 * (d_ul + d_ur + d_dl + d_dr)).max(0.0);
                    if ch == 0 {
                        [v0, g, opp]
                    } else {
                        [opp, g, v0]
                    }
                } else {
                    let h_color = cfa.color_at(y, x + 1).min(2);
                    let dh_diff = 0.5
                        * ((b_at_ref(ri, ci - 1) - g_at_ref(ri, ci - 1))
                            + (b_at_ref(ri, ci + 1) - g_at_ref(ri, ci + 1)));
                    let dv_diff = 0.5
                        * ((b_at_ref(ri - 1, ci) - g_at_ref(ri - 1, ci))
                            + (b_at_ref(ri + 1, ci) - g_at_ref(ri + 1, ci)));
                    let ch_val = (g + dh_diff).max(0.0);
                    let cv_val = (g + dv_diff).max(0.0);
                    if h_color == 0 {
                        [ch_val, g, cv_val]
                    } else {
                        [cv_val, g, ch_val]
                    }
                };
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb(rgb, wb));
                [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
            })
        })
        .collect();
    (crop_w as u32, crop_h as u32, out)
}

#[allow(dead_code)]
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
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb(rgb, wb));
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
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb(rgb, wb));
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
    resample_linear_separable_mitchell(src, sw as usize, sh as usize, dw as usize, dh as usize, true)
}

/// Fast parallel pre-demosaic Bayer hot-pixel suppression.
/// Detects isolated single-photosite impulse spikes that exceed all 8 same-CFA-color neighbors
/// by a conservative ratio + noise floor, replacing them with the 4-neighbor orthogonal median.
pub(crate) fn suppress_bayer_hot_pixels(
    raw: &mut [f32],
    width: usize,
    height: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    black_level: f32,
    white_level: f32,
) -> usize {
    if width < 5 || height < 5 || crop_w < 5 || crop_h < 5 {
        return 0;
    }
    let dyn_range = (white_level - black_level).max(1.0);
    // Sensitive enough to clear ultrawide high-ISO shadow hotspots while staying above read noise.
    let min_spike_floor = dyn_range * 0.0045;
    let additive_margin = dyn_range * 0.0060;
    let ratio_thresh = 1.65_f32;

    let y_start = (crop_y + 2).min(height.saturating_sub(2));
    let y_end = (crop_y + crop_h).min(height).saturating_sub(2);
    let x_start = (crop_x + 2).min(width.saturating_sub(2));
    let x_end = (crop_x + crop_w).min(width).saturating_sub(2);
    if y_start >= y_end || x_start >= x_end {
        return 0;
    }

    let raw_ref: &[f32] = raw;
    let patches: Vec<(usize, f32)> = (y_start..y_end)
        .into_par_iter()
        .flat_map_iter(|y| {
            let row = y * width;
            let row_u = (y - 2) * width;
            let row_d = (y + 2) * width;
            let mut local = Vec::new();
            for x in x_start..x_end {
                let v = raw_ref[row + x];
                let v_rel = v - black_level;
                if v_rel <= min_spike_floor {
                    continue;
                }
                let mut nb = [
                    raw_ref[row_u + x - 2],
                    raw_ref[row_u + x],
                    raw_ref[row_u + x + 2],
                    raw_ref[row + x - 2],
                    raw_ref[row + x + 2],
                    raw_ref[row_d + x - 2],
                    raw_ref[row_d + x],
                    raw_ref[row_d + x + 2],
                ];
                nb.sort_by(|a, b| a.total_cmp(b));
                // Compare against 2nd-largest neighbor (nb[6]) + median so BOTH isolated 1-pixel
                // spikes and 2-pixel paired hot clusters are caught while real edges (>=2 bright
                // same-color neighbors) remain intact.
                let nb_max = nb[7];
                let nb_second_max = nb[6];
                let nb_med = 0.5 * (nb[3] + nb[4]);
                let max_rel = (nb_max - black_level).max(0.0);
                let second_rel = (nb_second_max - black_level).max(0.0);
                let med_rel = (nb_med - black_level).max(0.0);
                let robust_spread = (nb[6] - nb[1]).max(0.0);
                // Protect protruding bright staircase corners on shallow diagonal HDR/highlight edges:
                // real sensor hot pixels are dark-current leakage spikes in shadows/midtones, not
                // >=0.85 white-level highlight edges connected to a bright same-color neighbor.
                if v_rel >= dyn_range * 0.85 && max_rel >= v_rel * 0.55 {
                    continue;
                }
                if v_rel > second_rel * ratio_thresh + additive_margin
                    && v_rel > med_rel * 1.95 + robust_spread * 1.25 + min_spike_floor
                {
                    local.push((row + x, nb_med));
                }
            }
            local
        })
        .collect();

    let count = patches.len();
    for (idx, val) in patches {
        raw[idx] = val;
    }
    count
}

#[cfg(test)]
mod hot_pixel_tests {
    use super::*;

    #[test]
    fn round79_curved_hdr_lampshade_rim_demosaic_is_zipper_free() {
        let w = 64usize;
        let h = 64usize;
        let cfa = rawler::CFA::new("RGGB");
        let mut raw = vec![0.0_f32; w * h];
        // Bright curved HDR lampshade (4.5) against soft neutral wall (0.25) with 1.5px optical rolloff
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - 32.0;
                let dy = y as f32 - 36.0;
                let dist = (dx * dx + dy * dy).sqrt();
                let t = ((18.0 - dist + 0.75) / 1.5).clamp(0.0, 1.0);
                raw[y * w + x] = 0.25 + (4.5 - 0.25) * t;
            }
        }
        let identity = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (_fw, _fh, rgb) = demosaic_bayer_malvar_he_cutler(
            &raw, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], [1.0; 4], &identity,
        );
        // Check along the curved top rim: no negative values and minimal RGB channel divergence (no zipper/fringe)
        let mut max_chroma_ratio = 0.0_f32;
        for y in 14..24 {
            for x in 20..44 {
                let p = rgb[y * w + x];
                assert!(p[0] >= 0.0 && p[1] >= 0.0 && p[2] >= 0.0, "negative overshoot at ({x},{y}): {p:?}");
                let luma = (p[0] + p[1] + p[2]) / 3.0;
                if luma > 0.35 {
                    let spread = (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) / luma;
                    if spread > max_chroma_ratio {
                        max_chroma_ratio = spread;
                    }
                }
            }
        }
        assert!(
            max_chroma_ratio < 0.22,
            "curved HDR lampshade rim must have low zipper/chroma divergence, got {max_chroma_ratio}"
        );
    }

    #[test]
    fn round78_hot_pixel_suppression_preserves_diagonal_hdr_highlight_corners() {
        let w = 32usize;
        let h = 32usize;
        let mut raw = vec![0.10_f32; w * h];
        // Shallow ~22-degree bright HDR diagonal region (values 3.2 above 0-EV white=1.0).
        // Protruding Bayer staircase corners have 1 bright neighbor and 7 dark/edge neighbors.
        for y in 0..h {
            for x in 0..w {
                if (y as f32) > 10.0 + 0.42 * (x as f32) {
                    raw[y * w + x] = 3.2;
                } else if (y as f32) > 8.8 + 0.42 * (x as f32) {
                    raw[y * w + x] = 0.55;
                }
            }
        }
        // Also plant a real shadow hot pixel in the dark ceiling region.
        raw[4 * w + 6] = 0.45;

        let fixed = suppress_bayer_hot_pixels(&mut raw, w, h, 0, 0, w, h, 0.0, 1.0);
        assert!(fixed >= 1, "real shadow hot pixel should still be fixed");
        assert!(
            raw[4 * w + 6] < 0.15,
            "shadow hot pixel should be suppressed to dark median, got {}",
            raw[4 * w + 6]
        );
        // Every interior bright HDR diagonal pixel must remain bright (no punched black dots).
        for y in 2..(h - 2) {
            for x in 2..(w - 2) {
                if (y as f32) > 10.0 + 0.42 * (x as f32) {
                    assert!(
                        raw[y * w + x] >= 3.0,
                        "HDR diagonal corner at ({x},{y}) was punched dark: {}",
                        raw[y * w + x]
                    );
                }
            }
        }
    }

    #[test]
    fn round36_fix2_bayer_hot_pixel_suppression_removes_spikes_preserves_edges() {
        let w = 24usize;
        let h = 24usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let mut buf = vec![black + 200.0; w * h];

        // 1. Inject isolated single-pixel hot pixels (like smartphone ultra-wide sensor defects)
        buf[6 * w + 6] = 3900.0;
        buf[12 * w + 15] = 3500.0;

        // 2. Inject a real bright 6x6 highlight block (must NOT be altered)
        for y in 14..20 {
            for x in 4..10 {
                buf[y * w + x] = 3600.0;
            }
        }

        let fixed = suppress_bayer_hot_pixels(&mut buf, w, h, 0, 0, w, h, black, white);
        assert_eq!(fixed, 2, "Only the 2 isolated hot pixels should be suppressed");
        assert!((buf[6 * w + 6] - (black + 200.0)).abs() < 1e-3);
        assert!((buf[12 * w + 15] - (black + 200.0)).abs() < 1e-3);
        // Real bright highlight block remains untouched
        assert!((buf[16 * w + 6] - 3600.0).abs() < 1e-3);
        assert!((buf[14 * w + 4] - 3600.0).abs() < 1e-3);
    }

    #[test]
    fn round36_fix5_dual_illuminant_dng_matrix_interpolation() {
        // Synthetic mobile sensor dual-illuminant XYZ->Cam matrices (StandardA 2856K vs D65 6504K)
        let m_a: [[f32; 3]; 3] = [
            [1.15, -0.35, -0.05],
            [-0.40, 1.25, 0.10],
            [-0.08, 0.15, 0.72],
        ];
        let m_d65: [[f32; 3]; 3] = [
            [0.85, -0.22, -0.08],
            [-0.35, 1.18, 0.14],
            [-0.04, 0.12, 0.92],
        ];
        let entries = [(2856.0_f32, m_a), (6504.0_f32, m_d65)];

        // Illuminant A XYZ whitepoint ~ [1.0985, 1.0000, 0.3558]
        let cam_neutral_a = mul_mat3(&m_a, [1.0985, 1.0, 0.3558]);
        let wb_a = [
            cam_neutral_a[1] / cam_neutral_a[0],
            1.0,
            cam_neutral_a[1] / cam_neutral_a[2],
            1.0,
        ];
        let out_a = interpolate_dual_illuminant_xyz_to_cam(&entries, wb_a).unwrap();
        assert!(
            (out_a[0][0] - m_a[0][0]).abs() < 0.03,
            "Warm tungsten shot should select StandardA matrix, got {:?}",
            out_a[0]
        );

        // Illuminant D65 XYZ whitepoint ~ [0.9505, 1.0000, 1.0888]
        let cam_neutral_d65 = mul_mat3(&m_d65, [0.95047, 1.0, 1.08883]);
        let wb_d65 = [
            cam_neutral_d65[1] / cam_neutral_d65[0],
            1.0,
            cam_neutral_d65[1] / cam_neutral_d65[2],
            1.0,
        ];
        let out_d65 = interpolate_dual_illuminant_xyz_to_cam(&entries, wb_d65).unwrap();
        assert!(
            (out_d65[0][0] - m_d65[0][0]).abs() < 0.03,
            "Daylight shot should select D65 matrix, got {:?}",
            out_d65[0]
        );
    }

    #[test]
    fn dng_spec_forward_matrix_and_bradford_preserve_neutral_and_adapt_illuminants() {
        use crate::dng_ljpeg::{solve_dng_spec_wb_cam_to_rec2020, DngColorProfile};

        let cm_a = [
            [1.10, -0.35, -0.08],
            [-0.42, 1.25, 0.19],
            [-0.06, 0.22, 0.62],
        ];
        let cm_d65 = [
            [0.82, -0.24, -0.07],
            [-0.38, 1.18, 0.22],
            [-0.08, 0.16, 0.78],
        ];
        let fm_a = [
            [0.7163, 0.1301, 0.1179],
            [0.1926, 0.9543, -0.1469],
            [-0.0278, -0.3830, 1.2359],
        ];
        let fm_d65 = [
            [0.7239, 0.1838, 0.0566],
            [0.2467, 1.0246, -0.2713],
            [-0.0112, -0.1754, 1.0117],
        ];
        let cc = [
            [0.95, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 0.98],
        ];
        let profile_with_fm = DngColorProfile {
            cm1: cm_a,
            cm2: Some(cm_d65),
            cc1: cc,
            cc2: cc,
            analog_balance: [1.0, 1.0, 1.0],
            fm1: Some(fm_a),
            fm2: Some(fm_d65),
            ill1_kelvin: Some(2856.0),
            ill2_kelvin: Some(6504.0),
        };
        let profile_cm_only = DngColorProfile {
            fm1: None,
            fm2: None,
            ..profile_with_fm.clone()
        };

        let neutral_d65 = mul_mat3(&cm_d65, [0.95047, 1.0, 1.08883]);
        let m_fm = solve_dng_spec_wb_cam_to_rec2020(&profile_with_fm, neutral_d65).unwrap();
        let m_cm = solve_dng_spec_wb_cam_to_rec2020(&profile_cm_only, neutral_d65).unwrap();

        let w_fm = mul_mat3(&m_fm, [1.0, 1.0, 1.0]);
        let w_cm = mul_mat3(&m_cm, [1.0, 1.0, 1.0]);
        for c in 0..3 {
            assert!((w_fm[c] - 1.0).abs() < 1e-4, "FM neutral drift: {:?}", w_fm);
            assert!((w_cm[c] - 1.0).abs() < 1e-4, "CM Bradford neutral drift: {:?}", w_cm);
        }
    }

    #[test]
    fn round42_jpeg_exif_orientation_rotates_pixels_and_swaps_dims() {
        // Build a tiny 4x2 landscape RGB JPEG with an injected APP1 Exif Orientation=8 (270 deg CCW, front camera portrait)
        let mut img = image::RgbImage::new(4, 2);
        img.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        img.put_pixel(3, 1, image::Rgb([0, 0, 255]));
        let mut jpeg_raw = Vec::new();
        {
            let mut cur = std::io::Cursor::new(&mut jpeg_raw);
            image::DynamicImage::ImageRgb8(img)
                .write_to(&mut cur, ImageFormat::Jpeg)
                .expect("encode jpeg");
        }
        // Build minimal APP1 Exif header (little-endian TIFF, 1 IFD0 entry: tag 0x0112 = 8)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
        tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
        tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
        tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        tiff.extend_from_slice(&8u16.to_le_bytes()); // value = 8 (ROTATE_270)
        tiff.extend_from_slice(&0u16.to_le_bytes()); // pad
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD

        let mut app1 = Vec::new();
        app1.extend_from_slice(&[0xFF, 0xE1]);
        let seg_len = (2 + 6 + tiff.len()) as u16;
        app1.extend_from_slice(&seg_len.to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&tiff);

        let mut with_exif = Vec::new();
        with_exif.extend_from_slice(&jpeg_raw[0..2]); // FF D8
        with_exif.extend_from_slice(&app1);
        with_exif.extend_from_slice(&jpeg_raw[2..]);

        let tmp = std::env::temp_dir().join("pm_round42_exif_ori8_test.jpg");
        std::fs::write(&tmp, &with_exif).expect("write tmp jpeg");

        assert_eq!(read_standard_exif_orientation(&tmp), 8);
        let meta = inspect_image_metadata(&tmp).expect("inspect meta");
        assert_eq!((meta.width, meta.height), (2, 4), "Orientation 8 must swap 4x2 -> 2x4");
        let dyn_img = decode_standard_to_dyn(&tmp).expect("decode dyn");
        assert_eq!((dyn_img.width(), dyn_img.height()), (2, 4), "Decoded pixels must be rotated 270 deg");

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn clip_wb_highlights_prevents_magenta_and_preserves_unclipped() {
        let wb = [1.75_f32, 1.0, 1.88, 1.0];
        // Saturated white highlight: raw [1.0, 1.0, 1.0] -> WB [1.75, 1.0, 1.88] => must converge to [1.0, 1.0, 1.0]
        let sat = clip_wb_highlights_cam_rgb([1.75, 1.0, 1.88], wb);
        assert!((sat[0] - 1.0).abs() < 1e-5);
        assert!((sat[1] - 1.0).abs() < 1e-5);
        assert!((sat[2] - 1.0).abs() < 1e-5);

        // Unclipped vivid red/blue: raw [0.70, 0.50, 0.40] => untouched
        let vivid = [0.70 * 1.75, 0.50, 0.40 * 1.88];
        let out = clip_wb_highlights_cam_rgb(vivid, wb);
        assert_eq!(out, vivid);
    }

    #[test]
    fn round76_paired_hot_pixels_and_low_signal_spikes_suppressed_while_line_preserved() {
        let w = 28usize;
        let h = 28usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        // Dark ultrawide shadow background
        let mut buf = vec![black + 35.0; w * h];
        // Inject a 2-pixel paired same-CFA hot cluster at (8,8) and (8,10)
        buf[8 * w + 8] = black + 480.0;
        buf[8 * w + 10] = black + 460.0;
        // Inject a subtle shadow hot pixel (~0.8% dyn range) that old 1.2% floor missed
        buf[14 * w + 14] = black + 180.0;
        // Inject a real horizontal bright line on row 20 (same-CFA even columns)
        for x in (4..24).step_by(2) {
            buf[20 * w + x] = black + 1200.0;
        }
        let fixed = suppress_bayer_hot_pixels(&mut buf, w, h, 0, 0, w, h, black, white);
        assert!(fixed >= 3, "expected paired + subtle hot pixels suppressed, got {fixed}");
        assert!(buf[8 * w + 8] < black + 80.0, "pair px 1 should be suppressed: {}", buf[8 * w + 8]);
        assert!(buf[8 * w + 10] < black + 80.0, "pair px 2 should be suppressed: {}", buf[8 * w + 10]);
        assert!(buf[14 * w + 14] < black + 80.0, "subtle shadow hotspot should be suppressed: {}", buf[14 * w + 14]);
        // Interior of bright line must remain intact
        assert!(buf[20 * w + 12] > black + 1100.0, "real line edge must be preserved: {}", buf[20 * w + 12]);
    }

    #[test]
    fn round77_hdr_highlight_edge_demosaic_has_no_black_spots_or_color_fringe() {
        let w = 48usize;
        let h = 48usize;
        let cfa = rawler::CFA::new("RGGB");
        let black = [64.0_f32; 4];
        let white = [65535.0_f32; 4];
        let wb = [1.85_f32, 1.0, 1.75, 1.0];
        let cam_to_rec2020 = [
            [1.0_f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        // Neutral 100:1 HDR lamp box (center 16..32 at 0.90, background at 0.015)
        let mut raw_f32 = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = cfa.color_at(y, x).min(2);
                let in_lamp = (16..32).contains(&y) && (16..32).contains(&x);
                let target_neutral = if in_lamp { 0.90_f32 } else { 0.015_f32 };
                // Divide by wb[c] so after WB multiplication the scene is strictly neutral gray/white
                let raw_norm = (target_neutral / wb[c]).clamp(0.0, 1.0);
                raw_f32[y * w + x] = black[0] + raw_norm * (white[0] - black[0]);
            }
        }

        // Check full-res Malvar-He-Cutler demosaic
        let (fw, fh, full_rgb) = demosaic_bayer_malvar_he_cutler(
            &raw_f32, w, h, 0, 0, w, h, &cfa, black, white, wb, &cam_to_rec2020,
        );
        assert_eq!((fw, fh), (w as u32, h as u32));
        for y in 12..36 {
            for x in 12..36 {
                let p = full_rgb[y * w + x];
                let min_c = p[0].min(p[1]).min(p[2]);
                let max_c = p[0].max(p[1]).max(p[2]);
                // Must NEVER dip below background 0.015 into pure black spots (0.0)
                assert!(
                    min_c >= 0.014,
                    "full-res pixel ({x},{y}) dipped into black spot: {p:?}"
                );
                // Outside the immediate 1px boundary, pixels must remain neutral (no colored halo)
                let dist_out_y = if y < 16 { 16 - y } else if y >= 32 { y - 31 } else { 0 };
                let dist_out_x = if x < 16 { 16 - x } else if x >= 32 { x - 31 } else { 0 };
                if dist_out_y.max(dist_out_x) >= 2 {
                    assert!(
                        (max_c - min_c) < 1e-4,
                        "full-res outer rim ({x},{y}) must have zero color fringe: {p:?}"
                    );
                }
            }
        }

        // Check 2x2 binned robust demosaic (Malvar + Mitchell anti-ringing)
        let (bw, bh, bin_rgb) = demosaic_bayer_binned_robust(
            &raw_f32, w, h, 0, 0, w, h, &cfa, black, white, wb, &cam_to_rec2020, 2,
        );
        assert_eq!((bw, bh), ((w / 2) as u32, (h / 2) as u32));
        for y in 4..(bh as usize - 4) {
            for x in 4..(bw as usize - 4) {
                let p = bin_rgb[y * (bw as usize) + x];
                let min_c = p[0].min(p[1]).min(p[2]);
                assert!(
                    min_c >= 0.014,
                    "binned pixel ({x},{y}) dipped into black spot: {p:?}"
                );
            }
        }
    }
}

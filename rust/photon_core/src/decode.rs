use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use image::{GenericImageView, ImageFormat, ImageReader};
use rawler::imgop::xyz::Illuminant;
use rawler::rawimage::RawPhotometricInterpretation;
use rawler::{Orientation, RawImage, RawImageData};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::color_meta::{detect_image_color_space, detect_image_input_color_space, InputColorSpace};
use crate::distortion::{parse_distortion_from_file, LensDistortionModel};
use crate::dng_ljpeg::{try_compute_dng_spec_cam_to_rec2020, try_decode_dng_with_dri, try_inspect_dng_metadata};
use crate::schema::OutputColorSpace;
use crate::spectral::{mul_mat3, P3_TO_REC2020, SRGB_TO_REC2020, XYZ_TO_REC2020};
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
    pub exposure_time_s: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    pub focal_length_mm: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct ExifPhotoDetails {
    pub make: Option<String>,
    pub model: Option<String>,
    pub exposure_time_s: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    pub focal_length_mm: Option<f64>,
}

impl ExifPhotoDetails {
    fn merge_missing(&mut self, other: ExifPhotoDetails) {
        if self.make.is_none() { self.make = other.make; }
        if self.model.is_none() { self.model = other.model; }
        if self.exposure_time_s.is_none() { self.exposure_time_s = other.exposure_time_s; }
        if self.f_number.is_none() { self.f_number = other.f_number; }
        if self.iso.is_none() { self.iso = other.iso; }
        if self.focal_length_mm.is_none() { self.focal_length_mm = other.focal_length_mm; }
    }
}

fn parse_jpeg_exif_details_from_reader<R: std::io::Read + std::io::Seek>(
    r: &mut R,
    jpeg_start: u64,
) -> ExifPhotoDetails {
    if r.seek(SeekFrom::Start(jpeg_start + 2)).is_err() {
        return ExifPhotoDetails::default();
    }
    for _ in 0..64 {
        let mut hdr = [0_u8; 2];
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        while hdr[0] == 0xFF && hdr[1] == 0xFF {
            let mut next = [0_u8; 1];
            if r.read_exact(&mut next).is_err() {
                return ExifPhotoDetails::default();
            }
            hdr[1] = next[0];
        }
        if hdr[0] != 0xFF {
            break;
        }
        let marker = hdr[1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        let mut len_b = [0_u8; 2];
        if r.read_exact(&mut len_b).is_err() {
            break;
        }
        let seg_len = u16::from_be_bytes(len_b) as usize;
        if seg_len < 2 {
            break;
        }
        let payload_len = seg_len - 2;
        if marker == 0xE1 && (14..=1024 * 1024).contains(&payload_len) {
            let mut payload = vec![0_u8; payload_len];
            if r.read_exact(&mut payload).is_ok() && &payload[..6] == b"Exif\0\0" {
                return parse_tiff_exif_details_slice(&payload[6..]);
            }
        } else if r.seek(SeekFrom::Current(payload_len as i64)).is_err() {
            break;
        }
    }
    ExifPhotoDetails::default()
}

fn extract_png_exif_chunk<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<Vec<u8>> {
    r.seek(SeekFrom::Start(8)).ok()?;
    for _ in 0..256 {
        let mut hdr = [0_u8; 8];
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let kind = &hdr[4..8];
        if kind == b"eXIf" && (14..=1024 * 1024).contains(&len) {
            let mut payload = vec![0_u8; len];
            if r.read_exact(&mut payload).is_ok() {
                return Some(payload);
            }
            break;
        }
        if kind == b"IEND" {
            break;
        }
        let skip = (len as i64).checked_add(4)?;
        if r.seek(SeekFrom::Current(skip)).is_err() {
            break;
        }
    }
    None
}

fn extract_webp_exif_chunk<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<Vec<u8>> {
    r.seek(SeekFrom::Start(12)).ok()?;
    for _ in 0..256 {
        let mut hdr = [0_u8; 8];
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        let fourcc = &hdr[0..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if fourcc == b"EXIF" && (14..=1024 * 1024).contains(&size) {
            let mut payload = vec![0_u8; size];
            if r.read_exact(&mut payload).is_ok() {
                if payload.len() >= 6 && &payload[0..6] == b"Exif\0\0" {
                    return Some(payload[6..].to_vec());
                }
                return Some(payload);
            }
            break;
        }
        let padded = (size as i64).checked_add((size & 1) as i64)?;
        if r.seek(SeekFrom::Current(padded)).is_err() {
            break;
        }
    }
    None
}

/// Walks Canon CR3 ISOBMFF boxes (`moov` -> Canon UUID `85c0b687-820f-11e0-8111-f4ce462b6a48`)
/// to extract `CMT1` (IFD0: make/model) and `CMT2` (ExifIFD: shutter/aperture/ISO/focal length).
fn parse_cr3_exif_details_file(f: &mut File) -> ExifPhotoDetails {
    const CANON_UUID: [u8; 16] = [
        0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0,
        0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48,
    ];
    let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if file_len < 32 {
        return ExifPhotoDetails::default();
    }
    let read_box_hdr = |f: &mut File, pos: u64, end: u64| -> Option<(u64, [u8; 4], u64)> {
        if pos + 8 > end {
            return None;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0_u8; 8];
        f.read_exact(&mut h).ok()?;
        let sz32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let kind = [h[4], h[5], h[6], h[7]];
        if sz32 == 1 {
            if pos + 16 > end { return None; }
            let mut ext = [0_u8; 8];
            f.read_exact(&mut ext).ok()?;
            let sz64 = u64::from_be_bytes(ext);
            if sz64 < 16 || pos + sz64 > end { return None; }
            Some((sz64, kind, pos + 16))
        } else if sz32 == 0 {
            Some((end - pos, kind, pos + 8))
        } else if sz32 >= 8 && pos + sz32 <= end {
            Some((sz32, kind, pos + 8))
        } else {
            None
        }
    };

    let mut out = ExifPhotoDetails::default();
    let mut pos = 0_u64;
    for _ in 0..64 {
        let Some((sz, kind, body_start)) = read_box_hdr(f, pos, file_len) else {
            break;
        };
        let box_end = pos + sz;
        if &kind == b"moov" {
            let mut mpos = body_start;
            for _ in 0..64 {
                let Some((msz, mkind, mbody)) = read_box_hdr(f, mpos, box_end) else {
                    break;
                };
                let mend = mpos + msz;
                if &mkind == b"uuid" && mbody + 16 <= mend {
                    let mut uuid = [0_u8; 16];
                    if f.seek(SeekFrom::Start(mbody)).is_ok()
                        && f.read_exact(&mut uuid).is_ok()
                        && uuid == CANON_UUID
                    {
                        let mut cpos = mbody + 16;
                        for _ in 0..64 {
                            let Some((csz, ckind, cbody)) = read_box_hdr(f, cpos, mend) else {
                                break;
                            };
                            let cend = cpos + csz;
                            let clen = (cend - cbody) as usize;
                            if (&ckind == b"CMT1" || &ckind == b"CMT2") && (14..=1024 * 1024).contains(&clen) {
                                let mut buf = vec![0_u8; clen];
                                if f.seek(SeekFrom::Start(cbody)).is_ok() && f.read_exact(&mut buf).is_ok() {
                                    out.merge_missing(parse_tiff_exif_details_slice(&buf));
                                }
                            }
                            cpos = cend;
                        }
                        break;
                    }
                }
                mpos = mend;
            }
            break;
        }
        pos = box_end;
    }
    out
}

/// Fast header-only EXIF reader for JPEG, PNG (`eXIf`), WebP (`EXIF`), TIFF/DNG/ARW/NEF/CR2/PEF/SRW,
/// Panasonic RW2 (`IIU `), Olympus ORF (`IIRO`), Fujifilm RAF (`FUJIFILMCCD-RAW`), and Canon CR3 (`ftypcrx `).
pub fn read_exif_photo_details(path: &Path) -> ExifPhotoDetails {
    let Ok(mut f) = std::fs::File::open(path) else {
        return ExifPhotoDetails::default();
    };
    let mut head16 = [0_u8; 16];
    let n = f.read(&mut head16).unwrap_or(0);
    if n < 4 {
        return ExifPhotoDetails::default();
    }
    let head: [u8; 4] = [head16[0], head16[1], head16[2], head16[3]];
    // JPEG APP1 EXIF
    if head[0] == 0xFF && head[1] == 0xD8 {
        return parse_jpeg_exif_details_from_reader(&mut f, 0);
    }
    // PNG eXIf chunk
    if n >= 8 && &head16[0..8] == b"\x89PNG\r\n\x1a\n" {
        if let Some(exif_tiff) = extract_png_exif_chunk(&mut f) {
            return parse_tiff_exif_details_slice(&exif_tiff);
        }
        return ExifPhotoDetails::default();
    }
    // RIFF WebP EXIF chunk
    if n >= 12 && &head16[0..4] == b"RIFF" && &head16[8..12] == b"WEBP" {
        if let Some(exif_tiff) = extract_webp_exif_chunk(&mut f) {
            return parse_tiff_exif_details_slice(&exif_tiff);
        }
        return ExifPhotoDetails::default();
    }
    // Fujifilm RAF: header bytes 84..88 store BE u32 offset to embedded JPEG preview with full EXIF
    if n >= 15 && &head16[0..15] == b"FUJIFILMCCD-RAW" {
        let mut off_b = [0_u8; 4];
        if f.seek(SeekFrom::Start(84)).is_ok() && f.read_exact(&mut off_b).is_ok() {
            let jpeg_off = u32::from_be_bytes(off_b) as u64;
            let mut soi = [0_u8; 2];
            if jpeg_off >= 92
                && f.seek(SeekFrom::Start(jpeg_off)).is_ok()
                && f.read_exact(&mut soi).is_ok()
                && soi == [0xFF, 0xD8]
            {
                return parse_jpeg_exif_details_from_reader(&mut f, jpeg_off);
            }
        }
        return ExifPhotoDetails::default();
    }
    // Canon CR3 ISOBMFF container
    if n >= 12 && &head16[4..12] == b"ftypcrx " {
        return parse_cr3_exif_details_file(&mut f);
    }
    // TIFF / DNG / ARW / NEF / CR2 / Panasonic RW2 (IIU ) / Olympus ORF (IIRO / IIRS)
    if &head == b"II*\0" || &head == b"MM\0*" || &head == b"IIU\0" || &head == b"IIRO" || &head == b"IIRS" {
        return parse_tiff_exif_details_file(&mut f, &head);
    }
    ExifPhotoDetails::default()
}

fn parse_tiff_exif_details_slice(tiff: &[u8]) -> ExifPhotoDetails {
    let mut cur = std::io::Cursor::new(tiff);
    let mut head = [0_u8; 4];
    if std::io::Read::read_exact(&mut cur, &mut head).is_err() {
        return ExifPhotoDetails::default();
    }
    parse_tiff_exif_details_file(&mut cur, &head)
}

fn parse_tiff_exif_details_file<R: std::io::Read + std::io::Seek>(
    r: &mut R,
    head: &[u8; 4],
) -> ExifPhotoDetails {
    let le = if head == b"II*\0" || head == b"IIU\0" || head == b"IIRO" || head == b"IIRS" {
        true
    } else if head == b"MM\0*" {
        false
    } else {
        return ExifPhotoDetails::default();
    };
    let u16_at = |b: &[u8], i: usize| -> u16 {
        if le { u16::from_le_bytes([b[i], b[i + 1]]) } else { u16::from_be_bytes([b[i], b[i + 1]]) }
    };
    let u32_at = |b: &[u8], i: usize| -> u32 {
        if le { u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) }
        else { u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) }
    };
    let read_exact_at = |r: &mut R, off: u64, len: usize| -> Option<Vec<u8>> {
        if len > 65536 { return None; }
        r.seek(std::io::SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0_u8; len];
        r.read_exact(&mut buf).ok()?;
        Some(buf)
    };
    let read_ascii = |r: &mut R, entry: &[u8]| -> Option<String> {
        let typ = u16_at(entry, 2);
        let cnt = u32_at(entry, 4) as usize;
        if typ != 2 || cnt == 0 || cnt > 256 { return None; }
        let bytes = if cnt <= 4 {
            entry[8..8 + cnt].to_vec()
        } else {
            read_exact_at(r, u32_at(entry, 8) as u64, cnt)?
        };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let s = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    };
    let read_rational = |r: &mut R, entry: &[u8]| -> Option<f64> {
        let typ = u16_at(entry, 2);
        if typ != 5 && typ != 10 { return None; }
        let b = read_exact_at(r, u32_at(entry, 8) as u64, 8)?;
        if typ == 5 {
            let num = u32_at(&b, 0) as f64;
            let den = u32_at(&b, 4) as f64;
            if den > 0.0 { Some(num / den) } else { None }
        } else {
            let num = u32_at(&b, 0) as i32 as f64;
            let den = u32_at(&b, 4) as i32 as f64;
            if den != 0.0 { Some(num / den) } else { None }
        }
    };
    let read_u32_first = |r: &mut R, entry: &[u8]| -> Option<u32> {
        let typ = u16_at(entry, 2);
        let cnt = u32_at(entry, 4);
        if cnt == 0 { return None; }
        match typ {
            3 => {
                if cnt <= 2 {
                    Some(u16_at(entry, 8) as u32)
                } else {
                    let b = read_exact_at(r, u32_at(entry, 8) as u64, 2)?;
                    Some(u16_at(&b, 0) as u32)
                }
            }
            4 => {
                if cnt == 1 {
                    Some(u32_at(entry, 8))
                } else {
                    let b = read_exact_at(r, u32_at(entry, 8) as u64, 4)?;
                    Some(u32_at(&b, 0))
                }
            }
            _ => None,
        }
    };

    let Some(off_b) = read_exact_at(r, 4, 4) else {
        return ExifPhotoDetails::default();
    };
    let ifd0_off = u32_at(&off_b, 0) as u64;
    let Some(cnt_b) = read_exact_at(r, ifd0_off, 2) else {
        return ExifPhotoDetails::default();
    };
    let n0 = (u16_at(&cnt_b, 0) as usize).min(256);
    let Some(entries0) = read_exact_at(r, ifd0_off + 2, n0 * 12) else {
        return ExifPhotoDetails::default();
    };

    let parse_exif_block = |r: &mut R, entries: &[u8], n: usize, out: &mut ExifPhotoDetails| {
        let mut iso_rei: Option<u32> = None;
        let mut iso_speed: Option<u32> = None;
        let mut apex_shutter: Option<f64> = None;
        let mut apex_aperture: Option<f64> = None;
        for i in 0..n {
            let e = &entries[i * 12..(i + 1) * 12];
            match u16_at(e, 0) {
                0x829A => out.exposure_time_s = read_rational(r, e).filter(|v| v.is_finite() && *v > 0.0),
                0x829D => out.f_number = read_rational(r, e).filter(|v| v.is_finite() && *v > 0.0),
                0x8827 => {
                    if let Some(v) = read_u32_first(r, e).filter(|&v| v > 0) {
                        out.iso = Some(v);
                    }
                }
                0x8832 => {
                    if let Some(v) = read_u32_first(r, e).filter(|&v| v > 0) {
                        iso_rei = Some(v);
                    }
                }
                0x8833 => {
                    if let Some(v) = read_u32_first(r, e).filter(|&v| v > 0) {
                        iso_speed = Some(v);
                    }
                }
                0x9201 => {
                    if let Some(tv) = read_rational(r, e).filter(|v| v.is_finite() && (-16.0..=24.0).contains(v)) {
                        apex_shutter = Some(2.0_f64.powf(-tv));
                    }
                }
                0x9202 => {
                    if let Some(av) = read_rational(r, e).filter(|v| v.is_finite() && (0.0..=16.0).contains(v)) {
                        apex_aperture = Some(2.0_f64.powf(av * 0.5));
                    }
                }
                0x920A => out.focal_length_mm = read_rational(r, e).filter(|v| v.is_finite() && *v > 0.0),
                _ => {}
            }
        }
        if out.iso.is_none() {
            out.iso = iso_rei.or(iso_speed);
        }
        if out.exposure_time_s.is_none() {
            out.exposure_time_s = apex_shutter;
        }
        if out.f_number.is_none() {
            out.f_number = apex_aperture;
        }
    };

    let mut out = ExifPhotoDetails::default();
    let mut unique_model: Option<String> = None;
    let mut exif_off: Option<u64> = None;
    let mut rw2_jpg_off: Option<u64> = None;
    for i in 0..n0 {
        let e = &entries0[i * 12..(i + 1) * 12];
        match u16_at(e, 0) {
            0x010F => out.make = read_ascii(r, e),
            0x0110 => out.model = read_ascii(r, e),
            0xC614 => unique_model = read_ascii(r, e),
            0x8769 => {
                let ptr = u32_at(e, 8) as u64;
                if ptr > 0 { exif_off = Some(ptr); }
            }
            0x002E if head == b"IIU\0" => {
                // Panasonic RW2 embedded JPEG preview (`JpgFromRaw`) carries complete standard EXIF
                let ptr = u32_at(e, 8) as u64;
                if ptr > 0 { rw2_jpg_off = Some(ptr); }
            }
            _ => {}
        }
    }
    if out.model.is_none() {
        out.model = unique_model;
    }
    // Also scan IFD0 directly for EXIF shooting tags (handles Canon CR3 CMT2 where IFD0 IS the ExifIFD)
    parse_exif_block(r, &entries0, n0, &mut out);

    if let Some(eo) = exif_off {
        if let Some(ec_b) = read_exact_at(r, eo, 2) {
            let ne = (u16_at(&ec_b, 0) as usize).min(256);
            if let Some(entries_e) = read_exact_at(r, eo + 2, ne * 12) {
                parse_exif_block(r, &entries_e, ne, &mut out);
            }
        }
    }
    if let Some(joff) = rw2_jpg_off {
        if out.exposure_time_s.is_none() || out.iso.is_none() || out.make.is_none() {
            let mut soi = [0_u8; 2];
            if r.seek(SeekFrom::Start(joff)).is_ok()
                && r.read_exact(&mut soi).is_ok()
                && soi == [0xFF, 0xD8]
            {
                let embedded = parse_jpeg_exif_details_from_reader(r, joff);
                out.merge_missing(embedded);
            }
        }
    }
    out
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
            | "pmdng"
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
            | "gpr"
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
    matches!(ext.to_ascii_lowercase().as_str(), "heic" | "heif" | "hif" | "avif")
}

fn is_heif_magic(hdr: &[u8; 16]) -> bool {
    &hdr[4..8] == b"ftyp"
        && matches!(
            &hdr[8..12],
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"avif" | b"avis"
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
    let exif = read_exif_photo_details(path);
    if let Some(dng_meta) =
        try_inspect_dng_metadata(path, distortion.clone(), detected_color_space)
    {
        return Ok(dng_meta);
    }
    match rawler::decode_file(path) {
        Ok(raw) => {
            let eff_ori = resolve_raw_orientation(path, raw.orientation);
            let (w, h) = oriented_dimensions(
                raw.crop_area
                    .or(raw.active_area)
                    .map(|r| (r.d.w as u32, r.d.h as u32))
                    .unwrap_or((raw.width as u32, raw.height as u32)),
                eff_ori,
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
            exposure_time_s: exif.exposure_time_s,
            f_number: exif.f_number,
            iso: exif.iso,
            focal_length_mm: exif.focal_length_mm,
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

fn parse_tiff_ifd_orientation_slice(
    tiff: &[u8],
    ifd_off: usize,
    little: bool,
    depth: u8,
) -> Option<u16> {
    if depth > 2 || ifd_off + 2 > tiff.len() {
        return None;
    }
    let read_u16 = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let count = read_u16(ifd_off)? as usize;
    let mut found_ori: Option<u16> = None;
    let mut sub_ifds: Vec<usize> = Vec::new();
    for i in 0..count.min(256) {
        let e = ifd_off + 2 + i * 12;
        if e + 12 > tiff.len() {
            break;
        }
        let tag = read_u16(e)?;
        if tag == 0x0112 {
            let val = read_u16(e + 8)?;
            if (1..=8).contains(&val) {
                if val != 1 {
                    return Some(val);
                }
                found_ori = Some(val);
            }
        } else if tag == 0x014A && depth < 2 {
            let cnt = read_u32(e + 4).unwrap_or(0) as usize;
            if cnt == 1 {
                if let Some(sub) = read_u32(e + 8) {
                    sub_ifds.push(sub as usize);
                }
            } else if cnt > 1 && cnt <= 8 {
                if let Some(arr_off) = read_u32(e + 8) {
                    for k in 0..cnt {
                        if let Some(sub) = read_u32(arr_off as usize + k * 4) {
                            sub_ifds.push(sub as usize);
                        }
                    }
                }
            }
        }
    }
    for sub in sub_ifds {
        if let Some(val) = parse_tiff_ifd_orientation_slice(tiff, sub, little, depth + 1) {
            if val != 1 {
                return Some(val);
            }
            if found_ori.is_none() {
                found_ori = Some(val);
            }
        }
    }
    found_ori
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
    let magic = read_u16(2)?;
    // 42 = standard TIFF/DNG/ARW/CR2/NEF; 0x0055 = Panasonic RW2; 0x4F52/0x5352 = Olympus ORF
    if !matches!(magic, 42 | 0x0055 | 0x4F52 | 0x5352) {
        return None;
    }
    let ifd0 = read_u32(4)? as usize;
    parse_tiff_ifd_orientation_slice(tiff, ifd0, little, 0)
}

fn read_tiff_ifd_orientation_seekable(
    f: &mut File,
    base_off: u64,
    ifd_off: u64,
    little: bool,
    depth: u8,
) -> Option<u16> {
    if depth > 2 || ifd_off == 0 {
        return None;
    }
    let u16_from = |b: &[u8]| -> u16 {
        if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }
    };
    let u32_from = |b: &[u8]| -> u32 {
        if little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    f.seek(SeekFrom::Start(base_off.checked_add(ifd_off)?)).ok()?;
    let mut cnt_b = [0u8; 2];
    f.read_exact(&mut cnt_b).ok()?;
    let count = (u16_from(&cnt_b) as usize).min(256);
    let mut entries = vec![0u8; count * 12];
    f.read_exact(&mut entries).ok()?;

    let mut found_ori: Option<u16> = None;
    let mut sub_ifds: Vec<u64> = Vec::new();
    for i in 0..count {
        let e = &entries[i * 12..(i + 1) * 12];
        let tag = u16_from(&e[0..2]);
        if tag == 0x0112 {
            let val = u16_from(&e[8..10]);
            if (1..=8).contains(&val) {
                if val != 1 {
                    return Some(val);
                }
                found_ori = Some(val);
            }
        } else if tag == 0x014A && depth < 2 {
            let cnt = u32_from(&e[4..8]) as usize;
            if cnt == 1 {
                let sub = u32_from(&e[8..12]) as u64;
                if sub > 0 {
                    sub_ifds.push(sub);
                }
            } else if cnt > 1 && cnt <= 8 {
                let arr_off = u32_from(&e[8..12]) as u64;
                if let Some(abs_off) = base_off.checked_add(arr_off) {
                    if f.seek(SeekFrom::Start(abs_off)).is_ok() {
                        let mut arr = vec![0u8; cnt * 4];
                        if f.read_exact(&mut arr).is_ok() {
                            for k in 0..cnt {
                                let sub = u32_from(&arr[k * 4..k * 4 + 4]) as u64;
                                if sub > 0 {
                                    sub_ifds.push(sub);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for sub in sub_ifds {
        if let Some(val) = read_tiff_ifd_orientation_seekable(f, base_off, sub, little, depth + 1) {
            if val != 1 {
                return Some(val);
            }
            if found_ori.is_none() {
                found_ori = Some(val);
            }
        }
    }
    found_ori
}

fn read_tiff_exif_orientation_seekable(f: &mut File, base_off: u64) -> Option<u16> {
    f.seek(SeekFrom::Start(base_off)).ok()?;
    let mut hdr = [0u8; 8];
    f.read_exact(&mut hdr).ok()?;
    let little = match &hdr[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let magic = if little {
        u16::from_le_bytes([hdr[2], hdr[3]])
    } else {
        u16::from_be_bytes([hdr[2], hdr[3]])
    };
    if !matches!(magic, 42 | 0x0055 | 0x4F52 | 0x5352) {
        return None;
    }
    let ifd0 = if little {
        u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64
    } else {
        u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64
    };
    read_tiff_ifd_orientation_seekable(f, base_off, ifd0, little, 0)
}

fn read_jpeg_exif_orientation_seekable(f: &mut File) -> Option<u16> {
    f.seek(SeekFrom::Start(2)).ok()?;
    let mut b = [0u8; 1];
    for _ in 0..1024 {
        // Find 0xFF marker prefix
        loop {
            if f.read_exact(&mut b).is_err() {
                return None;
            }
            if b[0] == 0xFF {
                break;
            }
            return None;
        }
        // Skip fill 0xFF bytes
        let mut marker = 0xFFu8;
        while marker == 0xFF {
            if f.read_exact(&mut b).is_err() {
                return None;
            }
            marker = b[0];
        }
        if marker == 0xDA || marker == 0xD9 || marker == 0x00 {
            return None;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        let mut len_b = [0u8; 2];
        f.read_exact(&mut len_b).ok()?;
        let seg_len = u16::from_be_bytes(len_b) as usize;
        if seg_len < 2 {
            return None;
        }
        let payload_len = seg_len - 2;
        if marker == 0xE1 && payload_len >= 14 {
            let mut seg = vec![0u8; payload_len.min(262_144)];
            if f.read_exact(&mut seg).is_ok() {
                if &seg[0..6] == b"Exif\0\0" {
                    if let Some(ori) = parse_tiff_exif_orientation(&seg[6..]) {
                        return Some(ori);
                    }
                }
            }
            if payload_len > seg.len() {
                f.seek(SeekFrom::Current((payload_len - seg.len()) as i64)).ok()?;
            }
        } else {
            f.seek(SeekFrom::Current(payload_len as i64)).ok()?;
        }
    }
    None
}

/// Round 203: Resolves authoritative orientation for RAW files (ARW, CR2, CR3, NEF, RAF, ORF, RW2, PEF, SRW, DNG).
/// rawler 0.8 hardcodes `RawImage.orientation = Orientation::Normal` for all non-DNG/QTK decoders,
/// so we consult `decoder.raw_metadata().exif.orientation` first and fall back to seekable TIFF IFD0/SubIFD parsing.
fn resolve_raw_orientation(path: &Path, raw_ori: Orientation) -> Orientation {
    if !matches!(raw_ori, Orientation::Normal | Orientation::Unknown) {
        return raw_ori;
    }
    if let Ok(rawfile) = rawler::rawsource::RawSource::new(path) {
        if let Ok(decoder) = rawler::get_decoder(&rawfile) {
            if let Ok(meta) = decoder.raw_metadata(&rawfile, &rawler::decoders::RawDecodeParams::default()) {
                if let Some(v) = meta.exif.orientation {
                    if (1..=8).contains(&v) {
                        return Orientation::from_u16(v);
                    }
                }
            }
        }
    }
    if let Ok(mut f) = File::open(path) {
        if let Some(v) = read_tiff_exif_orientation_seekable(&mut f, 0) {
            return Orientation::from_u16(v);
        }
    }
    raw_ori
}

fn read_standard_exif_orientation(path: &Path) -> u16 {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return 1,
    };
    let mut hdr = [0u8; 12];
    let n = match f.read(&mut hdr) {
        Ok(n) if n >= 8 => n,
        _ => return 1,
    };
    let data = &hdr[..n];
    // Standalone TIFF (seekable so IFD0 at EOF > 128KB is never truncated)
    if &data[0..2] == b"II" || &data[0..2] == b"MM" {
        return read_tiff_exif_orientation_seekable(&mut f, 0).unwrap_or(1);
    }
    // PNG eXIf chunk (may appear after IDAT, so seek chunk-by-chunk)
    if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        let _ = f.seek(SeekFrom::Start(0));
        if let Some(exif_tiff) = extract_png_exif_chunk(&mut f) {
            return parse_tiff_exif_orientation(&exif_tiff).unwrap_or(1);
        }
        return 1;
    }
    // RIFF WebP EXIF chunk (often appears after VP8/VP8L, so seek chunk-by-chunk)
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        let _ = f.seek(SeekFrom::Start(0));
        if let Some(exif_tiff) = extract_webp_exif_chunk(&mut f) {
            return parse_tiff_exif_orientation(&exif_tiff).unwrap_or(1);
        }
        return 1;
    }
    // JPEG SOI (FF D8) -> seekable APP1 (FF E1) scan so large ICC/XMP > 128KB never hides Exif
    if data[0] == 0xFF && data[1] == 0xD8 {
        return read_jpeg_exif_orientation_seekable(&mut f).unwrap_or(1);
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

/// Linear AdobeRGB (1998, D65) -> Linear Rec.2020 (D65)
const ADOBE_RGB_TO_REC2020: [[f32; 3]; 3] = [
    [0.87742793, 0.07749200, 0.04516208],
    [0.09663301, 0.89150674, 0.01184739],
    [0.02292356, 0.04303567, 0.93382645],
];

/// Linear ProPhoto RGB (ROMM RGB, D50 -> D65 Bradford adapted) -> Linear Rec.2020 (D65)
const PROPHOTO_TO_REC2020: [[f32; 3]; 3] = [
    [1.20067655, -0.05746417, -0.14313051],
    [-0.06992397, 1.08059336, -0.01068236],
    [0.00553538, -0.04076767, 1.03501797],
];

#[inline]
fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn adobe_rgb_to_linear(v: f32) -> f32 {
    v.clamp(0.0, 1.0).powf(563.0 / 256.0)
}

#[inline]
fn prophoto_to_linear(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c < 16.0 / 512.0 {
        c / 16.0
    } else {
        c.powf(1.8)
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
            let exif = read_exif_photo_details(path);
            return Ok(ImageMetadata {
                path: path.display().to_string(),
                width: w,
                height: h,
                is_raw: false,
                camera_make: exif.make,
                camera_model: exif.model,
                has_distortion: distortion.is_some(),
                distortion_source: distortion.map(|d| d.source),
                detected_color_space,
                exposure_time_s: exif.exposure_time_s,
                f_number: exif.f_number,
                iso: exif.iso,
                focal_length_mm: exif.focal_length_mm,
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
    let input_color_space = detect_image_input_color_space(path);
    let detected_color_space = input_color_space.map(InputColorSpace::to_output_fallback);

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
    let src_to_rec2020 = match input_color_space {
        Some(InputColorSpace::DisplayP3) => P3_TO_REC2020,
        Some(InputColorSpace::Rec2020) => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        Some(InputColorSpace::AdobeRgb) => ADOBE_RGB_TO_REC2020,
        Some(InputColorSpace::ProPhotoRgb) => PROPHOTO_TO_REC2020,
        _ => SRGB_TO_REC2020,
    };

    let (mut w, mut h, mut pixels): (u32, u32, Vec<[f32; 3]>) = match &dyn_img {
        // 32-bit float TIFF / HDR images are already scene-linear; bypass to_rgb16() and EOTF
        // so >1.0 HDR highlights are preserved without clipping or double-gamma darkening.
        image::DynamicImage::ImageRgb32F(buf) => {
            let (fw, fh) = buf.dimensions();
            let mut lin_px: Vec<[f32; 3]> = buf
                .as_raw()
                .par_chunks_exact(3)
                .map(|px| {
                    let lin = [px[0].max(0.0), px[1].max(0.0), px[2].max(0.0)];
                    let rec = mul_mat3(&src_to_rec2020, lin);
                    [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
                })
                .collect();
            let (mut ow, mut oh) = (fw, fh);
            if bin == 1 {
                if let Some(limit) = max_long_edge {
                    let long = ow.max(oh);
                    if long > limit && limit > 0 {
                        let scale = limit as f32 / long as f32;
                        let nw = (ow as f32 * scale).round().max(1.0) as u32;
                        let nh = (oh as f32 * scale).round().max(1.0) as u32;
                        lin_px = resize_linear_bilinear_pub(&lin_px, ow, oh, nw, nh);
                        ow = nw;
                        oh = nh;
                    }
                }
            }
            (ow, oh, lin_px)
        }
        image::DynamicImage::ImageRgba32F(buf) => {
            let (fw, fh) = buf.dimensions();
            let mut lin_px: Vec<[f32; 3]> = buf
                .as_raw()
                .par_chunks_exact(4)
                .map(|px| {
                    let lin = [px[0].max(0.0), px[1].max(0.0), px[2].max(0.0)];
                    let rec = mul_mat3(&src_to_rec2020, lin);
                    [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
                })
                .collect();
            let (mut ow, mut oh) = (fw, fh);
            if bin == 1 {
                if let Some(limit) = max_long_edge {
                    let long = ow.max(oh);
                    if long > limit && limit > 0 {
                        let scale = limit as f32 / long as f32;
                        let nw = (ow as f32 * scale).round().max(1.0) as u32;
                        let nh = (oh as f32 * scale).round().max(1.0) as u32;
                        lin_px = resize_linear_bilinear_pub(&lin_px, ow, oh, nw, nh);
                        ow = nw;
                        oh = nh;
                    }
                }
            }
            (ow, oh, lin_px)
        }
        _ => {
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
            let (iw, ih) = img.dimensions();
            let rgb16 = img.to_rgb16();
            let eotf: fn(f32) -> f32 = match input_color_space {
                Some(InputColorSpace::AdobeRgb) => adobe_rgb_to_linear,
                Some(InputColorSpace::ProPhotoRgb) => prophoto_to_linear,
                _ => srgb_to_linear,
            };
            let px_vec: Vec<[f32; 3]> = rgb16
                .as_raw()
                .par_chunks_exact(3)
                .map(|px| {
                    let lin = [
                        eotf(px[0] as f32 / 65535.0),
                        eotf(px[1] as f32 / 65535.0),
                        eotf(px[2] as f32 / 65535.0),
                    ];
                    let rec = mul_mat3(&src_to_rec2020, lin);
                    [rec[0].max(0.0), rec[1].max(0.0), rec[2].max(0.0)]
                })
                .collect();
            (iw, ih, px_vec)
        }
    };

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

fn orientation_from_exif_u16(tag: u16) -> Orientation {
    match tag {
        1 => Orientation::Normal,
        2 => Orientation::HorizontalFlip,
        3 => Orientation::Rotate180,
        4 => Orientation::VerticalFlip,
        5 => Orientation::Transpose,
        6 => Orientation::Rotate90,
        7 => Orientation::Transverse,
        8 => Orientation::Rotate270,
        _ => Orientation::Normal,
    }
}

/// Fast zero-`rawler` decoder for uncompressed 16-bit 2x2 Bayer DNGs (Striped or Tiled).
/// - For small proxy requests (`max_long_edge <= 640`, e.g. `matchRawToPreview` & thumbnails) on
///   contiguous Strip DNGs, seeks and reads ONLY the sampled Bayer row pairs (< 10 ms, < 2 MB RAM).
/// - For full-resolution exports & pixel binning, reads 16-bit pixels directly without `rawler`
///   double-buffering and skips redundant hot-pixel scans on already-cleaned `PM_HDR` merged DNGs.
fn try_decode_uncompressed_dng_fast_to_rec2020(
    path: &Path,
    max_long_edge: Option<u32>,
    bin: u32,
    distortion: Option<LensDistortionModel>,
    detected_color_space: Option<OutputColorSpace>,
) -> Option<DecodedImage> {
    let meta = crate::hdr_merge::probe_uncompressed_dng_meta(path)?;
    let cfa_pat = meta.cfa_pattern?;
    let cfa_str = match cfa_pat {
        [0, 1, 1, 2] => "RGGB",
        [1, 0, 2, 1] => "GRBG",
        [1, 2, 0, 1] => "GBRG",
        [2, 1, 1, 0] => "BGGR",
        _ => return None,
    };
    let cfa = rawler::CFA::new(cfa_str);
    let neutral = meta.as_shot_neutral?;
    let r_inv = 1.0 / neutral[0].max(1e-6);
    let g_inv = 1.0 / neutral[1].max(1e-6);
    let b_inv = 1.0 / neutral[2].max(1e-6);
    let wb = [
        (r_inv / g_inv).clamp(0.25, 8.0),
        1.0_f32,
        (b_inv / g_inv).clamp(0.25, 8.0),
        1.0_f32,
    ];
    let cam_to_rec2020 = try_compute_dng_spec_cam_to_rec2020(path, wb)?;

    let (crop_x, crop_y, crop_w, crop_h) = meta.crop_rect;
    let black = meta.black;
    let white = meta.white;
    let w_full = meta.width;
    let h_full = meta.height;

    // Ultra-fast seek-only strided Bayer proxy for small thumbnails / preview matching (<= 640px)
    // on contiguous Strip DNGs: never allocates full raw buffer or reads unused sensor rows!
    // Round 117: Resolve HDR format & post-demosaic gain ONCE up front and fuse `post_hdr_gain`
    // directly into `cam_to_rec2020_hdr`, eliminating both redundant footer reads and the full-frame
    // post-demosaic 50MP multiply pass while preserving exact `clip_wb_highlights_cam_rgb` saturation
    // at `t = 1.0` (`true_clip_ceil`).
    let hdr_fmt_opt = crate::hdr_merge::read_pm_hdr_format(path);
    let is_f32_norm = meta.is_float32;
    let is_f16_legacy = !is_f32_norm
        && (meta.is_float16
            || matches!(hdr_fmt_opt, Some((_, crate::hdr_merge::PmHdrFormat::Float16Raw))));
    let is_merged_hdr = hdr_fmt_opt.is_some() || is_f32_norm || is_f16_legacy;
    let post_hdr_gain = if let Some((hdr_stops, _)) = hdr_fmt_opt {
        if hdr_stops > 1e-4 { 2.0_f32.powf(hdr_stops) } else { 1.0 }
    } else if is_f32_norm {
        meta.baseline_exposure
            .filter(|&ev| ev > 1e-4)
            .map(|ev| 2.0_f32.powf(ev))
            .unwrap_or(1.0)
    } else if is_f16_legacy && white[0] > 1.0 + 1e-4 {
        white[0]
    } else {
        1.0
    };
    let cam_to_rec2020_hdr = if (post_hdr_gain - 1.0).abs() > 1e-4 {
        [
            [
                cam_to_rec2020[0][0] * post_hdr_gain,
                cam_to_rec2020[0][1] * post_hdr_gain,
                cam_to_rec2020[0][2] * post_hdr_gain,
            ],
            [
                cam_to_rec2020[1][0] * post_hdr_gain,
                cam_to_rec2020[1][1] * post_hdr_gain,
                cam_to_rec2020[1][2] * post_hdr_gain,
            ],
            [
                cam_to_rec2020[2][0] * post_hdr_gain,
                cam_to_rec2020[2][1] * post_hdr_gain,
                cam_to_rec2020[2][2] * post_hdr_gain,
            ],
        ]
    } else {
        cam_to_rec2020
    };
    // For DNG 1.4 float32 normalized `[0, 1]` pixels, `1.0` IS already `true_clip_ceil`: zero pre-division!
    let eff_black = if is_f32_norm || is_f16_legacy { [0.0_f32; 4] } else { black };
    let eff_white = if is_f32_norm {
        [1.0_f32; 4]
    } else if is_f16_legacy {
        [post_hdr_gain; 4]
    } else {
        white
    };

    let seek_proxy_res = if let Some(limit) = max_long_edge {
        if limit > 0
            && limit <= 640
            && (crop_w / 2).max(crop_h / 2) >= (limit as usize) * 2
        {
            if let crate::hdr_merge::FastDngStorage::Strips {
                ref offsets,
                ref byte_counts,
            } = meta.storage
            {
                let bytes_per_px = if is_f32_norm { 4_usize } else { 2_usize };
                let row_bytes = w_full * bytes_per_px;
                let is_contiguous = offsets.len() == 1
                    || offsets
                        .windows(2)
                        .zip(byte_counts.iter())
                        .all(|(o, &len)| o[0] + len == o[1]);
                if is_contiguous && !offsets.is_empty() {
                    let base_off = offsets[0];
                    let long = crop_w.max(crop_h).max(1);
                    let inter_long = ((limit as usize) * 2).min(long / 2).max(16);
                    let scale = inter_long as f32 / long as f32;
                    let out_w = ((crop_w as f32 * scale).round() as usize).max(1);
                    let out_h = ((crop_h as f32 * scale).round() as usize).max(1);
                    let cell_w = (crop_w / 2).max(1);
                    let cell_h = (crop_h / 2).max(1);
                    let max_cy = ((crop_y + crop_h).min(h_full)).saturating_sub(2) / 2;
                    let max_cx = ((crop_x + crop_w).min(w_full)).saturating_sub(2) / 2;

                    if let Ok(mut file) = File::open(path) {
                        let c00 = cfa.color_at(0, 0).min(2);
                        let c01 = cfa.color_at(0, 1).min(2);
                        let c10 = cfa.color_at(1, 0).min(2);
                        let c11 = cfa.color_at(1, 1).min(2);
                        let s00 = wb[c00] / (eff_white[0] - eff_black[0]).max(1e-6);
                        let s01 = wb[c01] / (eff_white[1] - eff_black[1]).max(1e-6);
                        let s10 = wb[c10] / (eff_white[2] - eff_black[2]).max(1e-6);
                        let s11 = wb[c11] / (eff_white[3] - eff_black[3]).max(1e-6);

                        let mut row_pair = vec![0u8; row_bytes * 2];
                        let mut proxy = vec![[0.0_f32; 3]; out_w * out_h];
                        let mut io_ok = true;
                        let le = meta.little_endian;

                        for oy in 0..out_h {
                            let cy_mid = (((oy as f32 + 0.5) * cell_h as f32) / out_h as f32) as usize;
                            let y0 = ((crop_y / 2 + cy_mid.min(cell_h - 1)).min(max_cy)) * 2;
                            let byte_off = base_off + (y0 * row_bytes) as u64;
                            if file.seek(SeekFrom::Start(byte_off)).is_err()
                                || file.read_exact(&mut row_pair).is_err()
                            {
                                io_ok = false;
                                break;
                            }
                            let row_out = &mut proxy[oy * out_w..(oy + 1) * out_w];
                            for ox in 0..out_w {
                                let cx_start = (ox * cell_w) / out_w;
                                let cx_end = (((ox + 1) * cell_w) / out_w).max(cx_start + 1).min(cell_w);
                                let step_cx = ((cx_end - cx_start) / 2).max(1);
                                let mut sum = [0.0_f32; 3];
                                let mut cnt = 0.0_f32;
                                let mut cx_rel = cx_start;
                                while cx_rel < cx_end {
                                    let x0 = ((crop_x / 2 + cx_rel).min(max_cx)) * 2;
                                    let p0 = x0 * bytes_per_px;
                                    let p1 = row_bytes + x0 * bytes_per_px;
                                    let read_px = |off: usize| -> f32 {
                                        if is_f32_norm {
                                            if le {
                                                f32::from_le_bytes([
                                                    row_pair[off],
                                                    row_pair[off + 1],
                                                    row_pair[off + 2],
                                                    row_pair[off + 3],
                                                ])
                                            } else {
                                                f32::from_be_bytes([
                                                    row_pair[off],
                                                    row_pair[off + 1],
                                                    row_pair[off + 2],
                                                    row_pair[off + 3],
                                                ])
                                            }
                                        } else {
                                            let bits = if le {
                                                u16::from_le_bytes([row_pair[off], row_pair[off + 1]])
                                            } else {
                                                u16::from_be_bytes([row_pair[off], row_pair[off + 1]])
                                            };
                                            if is_f16_legacy {
                                                crate::hdr_merge::f16_bits_to_f32(bits)
                                            } else {
                                                bits as f32
                                            }
                                        }
                                    };
                                    sum[c00] += (read_px(p0) - eff_black[0]) * s00;
                                    sum[c01] += (read_px(p0 + bytes_per_px) - eff_black[1]) * s01;
                                    sum[c10] += (read_px(p1) - eff_black[2]) * s10;
                                    sum[c11] += (read_px(p1 + bytes_per_px) - eff_black[3]) * s11;
                                    cnt += 1.0;
                                    cx_rel += step_cx;
                                }
                                let inv_c = 1.0 / cnt.max(1.0);
                                let rgb = [sum[0] * inv_c, sum[1] * (0.5 * inv_c), sum[2] * inv_c];
                                let rec = mul_mat3(&cam_to_rec2020_hdr, clip_wb_highlights_cam_rgb(rgb, wb));
                                row_out[ox] = clamp_rec2020_preserve_neutral(rec);
                            }
                        }
                        if io_ok {
                            Some((out_w as u32, out_h as u32, proxy))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let dng_cam_meta = crate::dng_opcodes::parse_dng_camera_metadata_from_path(path);

    let (dem_w, dem_h, mut rgb_pixels) = if let Some(proxy) = seek_proxy_res {
        proxy
    } else if is_f32_norm {
        // Direct zero-conversion f32 path for Round 117 DNG 1.4 32-bit Float HDR DNGs
        let mut raw_f32 = crate::hdr_merge::read_uncompressed_dng_pixels_f32(path, &meta)?;
        if dng_cam_meta.has_active_gain_maps() {
            crate::dng_opcodes::apply_bayer_gain_maps_linear_hdr(
                &mut raw_f32,
                w_full,
                h_full,
                &dng_cam_meta,
                1.0,
            );
        }
        if let Some(limit) = max_long_edge {
            if limit > 0 && limit <= 640 && (crop_w / 2).max(crop_h / 2) >= (limit as usize) * 2 {
                let raw_data = RawImageData::Float(raw_f32);
                decode_bayer_strided_box_proxy(
                    &raw_data,
                    w_full,
                    h_full,
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    &cfa,
                    eff_black,
                    eff_white,
                    wb,
                    &cam_to_rec2020_hdr,
                    limit as usize,
                )
            } else if bin >= 2 {
                demosaic_bayer_binned_robust_hdr(
                    &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                    &cfa, eff_black, eff_white, wb, &cam_to_rec2020, bin as usize, post_hdr_gain,
                )
            } else if crop_w.max(crop_h) > (limit as usize) * 2 {
                demosaic_bayer_half(
                    &raw_f32, w_full, crop_x, crop_y, crop_w, crop_h,
                    &cfa, eff_black, eff_white, wb, &cam_to_rec2020_hdr,
                )
            } else {
                demosaic_bayer_malvar_he_cutler_hdr(
                    &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                    &cfa, eff_black, eff_white, wb, &cam_to_rec2020, post_hdr_gain,
                )
            }
        } else if bin >= 2 {
            demosaic_bayer_binned_robust_hdr(
                &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                &cfa, eff_black, eff_white, wb, &cam_to_rec2020, bin as usize, post_hdr_gain,
            )
        } else {
            demosaic_bayer_malvar_he_cutler_hdr(
                &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                &cfa, eff_black, eff_white, wb, &cam_to_rec2020, post_hdr_gain,
            )
        }
    } else {
        let pixels_u16 = crate::hdr_merge::read_uncompressed_dng_pixels(path, &meta)?;
        if let Some(limit) = max_long_edge {
            if limit > 0 && limit <= 640 && (crop_w / 2).max(crop_h / 2) >= (limit as usize) * 2 {
                let raw_data = if is_f16_legacy {
                    RawImageData::Float(pixels_u16.par_iter().map(|&b| crate::hdr_merge::f16_bits_to_f32(b)).collect())
                } else {
                    RawImageData::Integer(pixels_u16)
                };
                decode_bayer_strided_box_proxy_with_meta(
                    &raw_data,
                    w_full,
                    h_full,
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    &cfa,
                    eff_black,
                    eff_white,
                    wb,
                    &cam_to_rec2020_hdr,
                    limit as usize,
                    if !is_merged_hdr { Some(&dng_cam_meta) } else { None },
                )
            } else {
                let mut raw_f32: Vec<f32> = if is_f16_legacy {
                    pixels_u16.par_iter().map(|&b| crate::hdr_merge::f16_bits_to_f32(b)).collect()
                } else {
                    pixels_u16.par_iter().map(|&x| x as f32).collect()
                };
                drop(pixels_u16);
                if !is_merged_hdr {
                    let blk_avg = (black[0] + black[1] + black[2] + black[3]) * 0.25;
                    let wht_avg = (white[0] + white[1] + white[2] + white[3]) * 0.25;
                    crate::dng_opcodes::apply_dng_bad_pixel_opcodes(
                        &mut raw_f32,
                        w_full,
                        h_full,
                        &dng_cam_meta,
                    );
                    suppress_bayer_hot_pixels_with_hints(
                        &mut raw_f32,
                        w_full,
                        h_full,
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        blk_avg,
                        wht_avg,
                        f32::INFINITY,
                        dng_cam_meta.has_hw_bad_pixel_map(),
                        dng_cam_meta.max_read_noise_std(),
                    );
                }
                if dng_cam_meta.has_active_gain_maps() {
                    crate::dng_opcodes::apply_bayer_gain_maps(
                        &mut raw_f32,
                        w_full,
                        h_full,
                        eff_black,
                        eff_white,
                        &dng_cam_meta,
                    );
                }
                if bin >= 2 {
                    demosaic_bayer_binned_robust_hdr(
                        &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                        &cfa, eff_black, eff_white, wb, &cam_to_rec2020, bin as usize, post_hdr_gain,
                    )
                } else if crop_w.max(crop_h) > (limit as usize) * 2 {
                    demosaic_bayer_half(
                        &raw_f32, w_full, crop_x, crop_y, crop_w, crop_h,
                        &cfa, eff_black, eff_white, wb, &cam_to_rec2020_hdr,
                    )
                } else {
                    demosaic_bayer_malvar_he_cutler_hdr(
                        &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                        &cfa, eff_black, eff_white, wb, &cam_to_rec2020, post_hdr_gain,
                    )
                }
            }
        } else if hdr_fmt_opt.is_some() && !is_f16_legacy && bin < 2 {
            // Legacy PMHDRv1 u16 DNGs already ran hot-pixel cleanup during burst merge
            demosaic_bayer_malvar_he_cutler_u16_hdr(
                &pixels_u16, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                &cfa, black, white, wb, &cam_to_rec2020, post_hdr_gain,
            )
        } else {
            let mut raw_f32: Vec<f32> = if is_f16_legacy {
                pixels_u16.par_iter().map(|&b| crate::hdr_merge::f16_bits_to_f32(b)).collect()
            } else {
                pixels_u16.par_iter().map(|&x| x as f32).collect()
            };
            drop(pixels_u16);
            if !is_merged_hdr {
                let blk_avg = (black[0] + black[1] + black[2] + black[3]) * 0.25;
                let wht_avg = (white[0] + white[1] + white[2] + white[3]) * 0.25;
                crate::dng_opcodes::apply_dng_bad_pixel_opcodes(
                    &mut raw_f32,
                    w_full,
                    h_full,
                    &dng_cam_meta,
                );
                suppress_bayer_hot_pixels_with_hints(
                    &mut raw_f32,
                    w_full,
                    h_full,
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    blk_avg,
                    wht_avg,
                    f32::INFINITY,
                    dng_cam_meta.has_hw_bad_pixel_map(),
                    dng_cam_meta.max_read_noise_std(),
                );
            }
            if dng_cam_meta.has_active_gain_maps() {
                crate::dng_opcodes::apply_bayer_gain_maps(
                    &mut raw_f32,
                    w_full,
                    h_full,
                    eff_black,
                    eff_white,
                    &dng_cam_meta,
                );
            }
            if bin >= 2 {
                demosaic_bayer_binned_robust_hdr(
                    &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                    &cfa, eff_black, eff_white, wb, &cam_to_rec2020, bin as usize, post_hdr_gain,
                )
            } else {
                demosaic_bayer_malvar_he_cutler_hdr(
                    &raw_f32, w_full, h_full, crop_x, crop_y, crop_w, crop_h,
                    &cfa, eff_black, eff_white, wb, &cam_to_rec2020, post_hdr_gain,
                )
            }
        }
    };

    let (mut w, mut h) = (dem_w, dem_h);
    (w, h, rgb_pixels) = apply_orientation_pub(w, h, rgb_pixels, orientation_from_exif_u16(meta.orientation));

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

    Some(DecodedImage {
        width: w,
        height: h,
        linear_rec2020: rgb_pixels,
        is_raw: true,
        camera_make: meta.make,
        camera_model: meta.model,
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
    if let Some(pm_de) = crate::double_exposure::try_decode_pm_linear_float32_dng(path, max_long_edge, bin) {
        return Ok(pm_de);
    }
    if let Some(fast_decoded) = try_decode_uncompressed_dng_fast_to_rec2020(
        path,
        max_long_edge,
        bin,
        distortion.clone(),
        detected_color_space,
    ) {
        return Ok(fast_decoded);
    }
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

    let fast_proxy_res = match (&raw.photometric, max_long_edge) {
        (RawPhotometricInterpretation::Cfa(cfg), Some(limit))
            if raw.cpp == 1
                && cfg.cfa.width == 2
                && cfg.cfa.height == 2
                && limit > 0
                && limit <= 640
                && (crop_w / 2).max(crop_h / 2) >= (limit as usize) * 2 =>
        {
            let black = raw.blacklevel.as_bayer_array();
            let white = raw.whitelevel.as_bayer_array();
            Some(decode_bayer_strided_box_proxy(
                &raw.data,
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
                limit as usize,
            ))
        }
        _ => None,
    };

    let (dem_w, dem_h, mut rgb_pixels) = if let Some(proxy) = fast_proxy_res {
        proxy
    } else {
        let mut raw_f32: Vec<f32> = match &raw.data {
            RawImageData::Integer(v) => v.par_iter().map(|&x| x as f32).collect(),
            RawImageData::Float(v) => v.clone(),
        };

        let hdr_stops_opt = crate::hdr_merge::read_pm_hdr_headroom_stops(path);
        let post_hdr_gain = hdr_stops_opt
            .filter(|&stops| stops > 1e-4)
            .map(|stops| 2.0_f32.powf(stops))
            .unwrap_or(1.0);
        let cam_to_rec2020_hdr = if (post_hdr_gain - 1.0).abs() > 1e-4 {
            [
                [
                    cam_to_rec2020[0][0] * post_hdr_gain,
                    cam_to_rec2020[0][1] * post_hdr_gain,
                    cam_to_rec2020[0][2] * post_hdr_gain,
                ],
                [
                    cam_to_rec2020[1][0] * post_hdr_gain,
                    cam_to_rec2020[1][1] * post_hdr_gain,
                    cam_to_rec2020[1][2] * post_hdr_gain,
                ],
                [
                    cam_to_rec2020[2][0] * post_hdr_gain,
                    cam_to_rec2020[2][1] * post_hdr_gain,
                    cam_to_rec2020[2][2] * post_hdr_gain,
                ],
            ]
        } else {
            cam_to_rec2020
        };

        match &raw.photometric {
            RawPhotometricInterpretation::Cfa(cfg) if raw.cpp == 1 => {
                let is_2x2 = cfg.cfa.width == 2 && cfg.cfa.height == 2;
                if is_2x2 {
                    let dng_cam_meta = crate::dng_opcodes::parse_dng_camera_metadata_from_path(path);
                    let black = raw.blacklevel.as_bayer_array();
                    let white = raw.whitelevel.as_bayer_array();
                    if hdr_stops_opt.is_none() {
                        let blk_avg = (black[0] + black[1] + black[2] + black[3]) * 0.25;
                        let wht_avg = (white[0] + white[1] + white[2] + white[3]) * 0.25;
                        crate::dng_opcodes::apply_dng_bad_pixel_opcodes(
                            &mut raw_f32,
                            raw.width,
                            raw.height,
                            &dng_cam_meta,
                        );
                        suppress_bayer_hot_pixels_with_hints(
                            &mut raw_f32,
                            raw.width,
                            raw.height,
                            crop_x,
                            crop_y,
                            crop_w,
                            crop_h,
                            blk_avg,
                            wht_avg,
                            f32::INFINITY,
                            dng_cam_meta.has_hw_bad_pixel_map(),
                            dng_cam_meta.max_read_noise_std(),
                        );
                    }
                    if dng_cam_meta.has_active_gain_maps() {
                        crate::dng_opcodes::apply_bayer_gain_maps(
                            &mut raw_f32,
                            raw.width,
                            raw.height,
                            black,
                            white,
                            &dng_cam_meta,
                        );
                    }
                }
                if bin >= 2 {
                    if is_2x2 {
                        let black = raw.blacklevel.as_bayer_array();
                        let white = raw.whitelevel.as_bayer_array();
                        demosaic_bayer_binned_robust_hdr(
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
                            post_hdr_gain,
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
                            &cam_to_rec2020_hdr,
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
                            &cam_to_rec2020_hdr,
                        )
                    } else if is_2x2 {
                        let black = raw.blacklevel.as_bayer_array();
                        let white = raw.whitelevel.as_bayer_array();
                        demosaic_bayer_malvar_he_cutler_hdr(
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
                            post_hdr_gain,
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
                            &cam_to_rec2020_hdr,
                        )
                    }
                }
            }
            _ if raw.cpp >= 3 => {
                let min_denom = if matches!(raw.data, RawImageData::Float(_)) {
                    1e-6_f32
                } else {
                    1.0_f32
                };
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
                            let r = ((raw_slice[idx] - b0) / (w0 - b0).max(min_denom)) * wb[0];
                            let g = ((raw_slice[idx + 1] - b1) / (w1 - b1).max(min_denom)) * wb[1];
                            let b = ((raw_slice[idx + 2] - b2) / (w2 - b2).max(min_denom)) * wb[2];
                            let rec = mul_mat3(&cam_to_rec2020_hdr, clip_wb_highlights_cam_rgb([r, g, b], wb));
                            clamp_rec2020_preserve_neutral(rec)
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
                let min_denom = if matches!(raw.data, RawImageData::Float(_)) {
                    1e-6_f32
                } else {
                    1.0_f32
                };
                let mut out = Vec::with_capacity(crop_w * crop_h);
                for row in 0..crop_h {
                    let y = crop_y + row;
                    for col in 0..crop_w {
                        let x = crop_x + col;
                        let idx = y * raw.width + x;
                        let b0 = black_at(y, x, 0);
                        let w0 = white_at(0);
                        let lum = (((raw_f32[idx] - b0) / (w0 - b0).max(min_denom)) * post_hdr_gain).max(0.0);
                        out.push([lum, lum, lum]);
                    }
                }
                if bin > 1 {
                    bin_linear_rec2020_robust(&out, crop_w as u32, crop_h as u32, bin)
                } else {
                    (crop_w as u32, crop_h as u32, out)
                }
            }
        }
    };

    // Round 120: PMHDR physical headroom gain is now applied pre-demosaic (for 2x2 Bayer) or fused
    // into `cam_to_rec2020_hdr` (for half/generic CFA), ensuring 10-EV scale invariance on fallback too.

    // Apply orientation (Round 203: rawler 0.8 hardcodes Orientation::Normal for non-DNG RAWs like ARW/NEF/CR2/CR3/RAF)
    let eff_ori = resolve_raw_orientation(path, raw.orientation);
    let (mut w, mut h) = (dem_w, dem_h);
    (w, h, rgb_pixels) = apply_orientation_pub(w, h, rgb_pixels, eff_ori);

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
fn clip_wb_highlights_cam_rgb_hdr(rgb: [f32; 3], wb: [f32; 4], hdr_ceiling: f32) -> [f32; 3] {
    let ceil_scale = hdr_ceiling.max(1.0);
    let inv_ceil = 1.0 / ceil_scale;
    let w0 = wb[0].max(1e-4);
    let w1 = wb[1].max(1e-4);
    let w2 = wb[2].max(1e-4);
    let raw_r = (rgb[0] * inv_ceil) / w0;
    let raw_g = (rgb[1] * inv_ceil) / w1;
    let raw_b = (rgb[2] * inv_ceil) / w2;
    let max_raw = raw_r.max(raw_g).max(raw_b);
    if max_raw <= 0.86 {
        return rgb;
    }
    let u = ((max_raw - 0.86) / 0.08).clamp(0.0, 1.0);
    let t = u * u * (3.0 - 2.0 * u);
    let ceil = w0.min(w1).min(w2) * max_raw.min(1.0) * ceil_scale;
    [
        rgb[0] + t * (rgb[0].min(ceil) - rgb[0]),
        rgb[1] + t * (rgb[1].min(ceil) - rgb[1]),
        rgb[2] + t * (rgb[2].min(ceil) - rgb[2]),
    ]
}

#[inline]
fn clip_wb_highlights_cam_rgb(rgb: [f32; 3], wb: [f32; 4]) -> [f32; 3] {
    clip_wb_highlights_cam_rgb_hdr(rgb, wb, 1.0)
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

/// Neutral-preserving non-negative gamut projection in Linear Rec.2020.
/// Negative out-of-gamut excursions caused by zero-mean noise passing through cam_to_rec2020
/// are desaturated smoothly toward luminance `[y, y, y]` rather than clamping each channel
/// independently (which otherwise creates purple/magenta shadow casts).
#[inline]
pub(crate) fn clamp_rec2020_preserve_neutral(rec: [f32; 3]) -> [f32; 3] {
    let r = rec[0];
    let g = rec[1];
    let b = rec[2];
    if r >= 0.0 && g >= 0.0 && b >= 0.0 {
        return rec;
    }
    let y = (0.26270021 * r + 0.67799807 * g + 0.05930172 * b).max(0.0);
    if y <= 1e-7 {
        return [0.0, 0.0, 0.0];
    }
    let min_c = r.min(g).min(b);
    let denom = (y - min_c).max(1e-7);
    let t = (y / denom).clamp(0.0, 1.0);
    [
        (y + t * (r - y)).max(0.0),
        (y + t * (g - y)).max(0.0),
        (y + t * (b - y)).max(0.0),
    ]
}

/// Fast strided Bayer proxy decoder for small thumbnails / preview matching (`max_long_edge <= 640`).
/// Samples uniformly spaced signed 2x2 Bayer quads directly from `raw_data` without allocating
/// a full-resolution `f32` buffer or running 50MP hot-pixel suppression / demosaicing.
#[allow(clippy::too_many_arguments)]
fn decode_bayer_strided_box_proxy(
    raw_data: &RawImageData,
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
    target_long_edge: usize,
) -> (u32, u32, Vec<[f32; 3]>) {
    decode_bayer_strided_box_proxy_with_meta(
        raw_data, stride, full_h, crop_x, crop_y, crop_w, crop_h,
        cfa, black, white, wb, cam_to_rec2020, target_long_edge, None,
    )
}

fn decode_bayer_strided_box_proxy_with_meta(
    raw_data: &RawImageData,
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
    target_long_edge: usize,
    dng_cam_meta: Option<&crate::dng_opcodes::DngCameraMetadata>,
) -> (u32, u32, Vec<[f32; 3]>) {
    let active_gm = dng_cam_meta.filter(|m| m.has_active_gain_maps());
    let gm_cap = active_gm
        .map(|m| crate::dng_opcodes::compute_gain_map_soft_cap(&m.noise_profile))
        .unwrap_or(1.0);
    let long = crop_w.max(crop_h).max(1);
    let inter_long = (target_long_edge * 2).min(long / 2).max(16);
    let scale = inter_long as f32 / long as f32;
    let out_w = ((crop_w as f32 * scale).round() as usize).max(1);
    let out_h = ((crop_h as f32 * scale).round() as usize).max(1);
    let cell_w = (crop_w / 2).max(1);
    let cell_h = (crop_h / 2).max(1);
    let max_cy = ((crop_y + crop_h).min(full_h)).saturating_sub(2) / 2;
    let max_cx = ((crop_x + crop_w).min(stride)).saturating_sub(2) / 2;

    let sample_raw = |idx: usize| -> f32 {
        match raw_data {
            RawImageData::Integer(v) => v[idx] as f32,
            RawImageData::Float(v) => v[idx],
        }
    };

    let c00 = cfa.color_at(crop_y & !1, crop_x & !1).min(2);
    let c01 = cfa.color_at(crop_y & !1, (crop_x & !1) + 1).min(2);
    let c10 = cfa.color_at((crop_y & !1) + 1, crop_x & !1).min(2);
    let c11 = cfa.color_at((crop_y & !1) + 1, (crop_x & !1) + 1).min(2);
    let s00 = wb[c00] / (white[0] - black[0]).max(1e-6);
    let s01 = wb[c01] / (white[1] - black[1]).max(1e-6);
    let s10 = wb[c10] / (white[2] - black[2]).max(1e-6);
    let s11 = wb[c11] / (white[3] - black[3]).max(1e-6);

    let out: Vec<[f32; 3]> = (0..out_h)
        .into_par_iter()
        .flat_map_iter(|oy| {
            let cy_start = (oy * cell_h) / out_h;
            let cy_end = (((oy + 1) * cell_h) / out_h).max(cy_start + 1);
            let step_cy = ((cy_end - cy_start) / 3).max(1);
            (0..out_w).map(move |ox| {
                let cx_start = (ox * cell_w) / out_w;
                let cx_end = (((ox + 1) * cell_w) / out_w).max(cx_start + 1);
                let step_cx = ((cx_end - cx_start) / 3).max(1);
                let mut sum = [0.0_f32; 3];
                let mut cnt = 0.0_f32;
                let mut cy_rel = cy_start;
                while cy_rel < cy_end {
                    let y0 = ((crop_y / 2 + cy_rel).min(max_cy)) * 2;
                    let r0 = y0 * stride;
                    let r1 = (y0 + 1) * stride;
                    let mut cx_rel = cx_start;
                    while cx_rel < cx_end {
                        let x0 = ((crop_x / 2 + cx_rel).min(max_cx)) * 2;
                        let mut v00 = (sample_raw(r0 + x0) - black[0]) * s00;
                        let mut v01 = (sample_raw(r0 + x0 + 1) - black[1]) * s01;
                        let mut v10 = (sample_raw(r1 + x0) - black[2]) * s10;
                        let mut v11 = (sample_raw(r1 + x0 + 1) - black[3]) * s11;
                        if let Some(gm_meta) = active_gm {
                            if v00 > 0.0 { v00 *= crate::dng_opcodes::eval_bayer_pixel_gain_capped(gm_meta, y0, x0, gm_cap); }
                            if v01 > 0.0 { v01 *= crate::dng_opcodes::eval_bayer_pixel_gain_capped(gm_meta, y0, x0 + 1, gm_cap); }
                            if v10 > 0.0 { v10 *= crate::dng_opcodes::eval_bayer_pixel_gain_capped(gm_meta, y0 + 1, x0, gm_cap); }
                            if v11 > 0.0 { v11 *= crate::dng_opcodes::eval_bayer_pixel_gain_capped(gm_meta, y0 + 1, x0 + 1, gm_cap); }
                        }
                        sum[c00] += v00;
                        sum[c01] += v01;
                        sum[c10] += v10;
                        sum[c11] += v11;
                        cnt += 1.0;
                        cx_rel += step_cx;
                    }
                    cy_rel += step_cy;
                }
                let inv_c = 1.0 / cnt.max(1.0);
                // Green appears twice per Bayer quad vs once for R/B
                let rgb = [
                    sum[0] * inv_c,
                    sum[1] * (0.5 * inv_c),
                    sum[2] * inv_c,
                ];
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb(rgb, wb));
                clamp_rec2020_preserve_neutral(rec)
            })
        })
        .collect();

    (out_w as u32, out_h as u32, out)
}

#[inline(always)]
fn fast_exp_neg(x: f32) -> f32 {
    if x <= 0.0 {
        return 1.0;
    }
    if x >= 12.0 {
        return 0.0;
    }
    1.0 / (1.0 + x * (1.0 + x * (0.5 + x * (0.16666667 + x * 0.04166667))))
}

/// Estimates Poisson-Gaussian sensor noise `(sigma_read_sq, shot_slope)` directly from signed
/// normalized white-balanced Green samples using patch-wise smooth-block selection (bottom-25%
/// texture-to-noise ratio patches) so dense foliage/fabric textures never inflate noise estimates.
#[allow(clippy::too_many_arguments)]
fn estimate_cfa_pg_noise(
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
    hdr_scale: f32,
) -> (f32, f32) {
    if crop_w < 12 || crop_h < 12 {
        return (1e-6, 2e-4);
    }
    let mut g_oy = 0_usize;
    let mut g_ox = 0_usize;
    'find_g: for dy in 0..2 {
        for dx in 0..2 {
            if cfa.color_at(crop_y + dy, crop_x + dx).min(2) == 1 {
                g_oy = dy;
                g_ox = dx;
                break 'find_g;
            }
        }
    }
    let gy0 = crop_y + g_oy;
    let gx0 = crop_x + g_ox;
    let sub_idx = (gy0 % 2) * 2 + (gx0 % 2);
    let blk = black[sub_idx];
    let scale = (wb[1] * hdr_scale.max(1.0)) / (white[sub_idx] - blk).max(1.0);

    // Sample up to 16x16 = 256 local 8x8 sensor patches (4x4 same-subchannel Green grid each)
    let grid_y = ((crop_h.saturating_sub(8)) / 16).max(8) & !1;
    let grid_x = ((crop_w.saturating_sub(8)) / 16).max(8) & !1;
    let step_y = grid_y.max(8);
    let step_x = grid_x.max(8);

    // Each patch record: (texture_ratio, sigma_patch, mean_luma)
    let mut dark_patches: Vec<(f32, f32, f32)> = Vec::with_capacity(256);
    let mut mid_patches: Vec<(f32, f32, f32)> = Vec::with_capacity(256);

    let y_end = crop_y + crop_h - 8;
    let x_end = crop_x + crop_w - 8;
    let mut py = gy0;
    while py < y_end {
        let mut px = gx0;
        while px < x_end {
            let mut g_block = [0.0_f32; 16];
            let mut sum_m = 0.0_f32;
            for by in 0..4 {
                let row = (py + by * 2) * stride;
                for bx in 0..4 {
                    let v = (raw_f32[row + px + bx * 2] - blk) * scale;
                    g_block[by * 4 + bx] = v;
                    sum_m += v;
                }
            }
            let mean = sum_m * (1.0 / 16.0);
            if mean > -0.15 && mean < 0.78 {
                let mut hps = [0.0_f32; 9];
                let mut grad_sum = 0.0_f32;
                let mut k = 0_usize;
                for by in 0..3 {
                    for bx in 0..3 {
                        let a = g_block[by * 4 + bx];
                        let b = g_block[by * 4 + bx + 1];
                        let c = g_block[(by + 1) * 4 + bx];
                        let d = g_block[(by + 1) * 4 + bx + 1];
                        hps[k] = ((a + d) - (b + c)).abs() * 0.5;
                        grad_sum += (b - a).abs() + (c - a).abs();
                        k += 1;
                    }
                }
                hps.sort_by(|a, b| a.total_cmp(b));
                // Median of |N(0, sigma^2)| is 0.6745 * sigma
                let sigma_b = (hps[4] / 0.6745).clamp(1e-4, 0.25);
                let grad_mean = grad_sum * (1.0 / 9.0);
                // Smooth white-noise patches have grad_mean / sigma_b ~= 2.26; textured foliage is much larger
                let tex_ratio = grad_mean / (sigma_b + 1e-4);
                if mean < 0.10 {
                    dark_patches.push((tex_ratio, sigma_b, mean));
                } else {
                    mid_patches.push((tex_ratio, sigma_b, mean));
                }
            }
            px += step_x;
        }
        py += step_y;
    }

    fn smooth_patch_sigma(patches: &mut [(f32, f32, f32)]) -> Option<(f32, f32)> {
        if patches.len() < 4 {
            return None;
        }
        // Keep the smoothest 25% of patches (minimum 4) ranked by texture-to-noise ratio
        patches.sort_by(|a, b| a.0.total_cmp(&b.0));
        let keep = ((patches.len() + 3) / 4).clamp(4, patches.len());
        let mut sigs: Vec<f32> = patches[..keep].iter().map(|p| p.1).collect();
        sigs.sort_by(|a, b| a.total_cmp(b));
        let med_sig = sigs[sigs.len() / 2].clamp(1e-4, 0.22);
        let avg_m = patches[..keep].iter().map(|p| p.2).sum::<f32>() / (keep as f32);
        Some((med_sig, avg_m))
    }

    let s_dark = smooth_patch_sigma(&mut dark_patches);
    let s_mid = smooth_patch_sigma(&mut mid_patches);
    let read_var = match (s_dark, s_mid) {
        (Some((sd, _)), _) => (sd * sd).clamp(1e-8, 0.018),
        (None, Some((sm, _))) => (sm * sm * 0.45).clamp(1e-8, 0.018),
        (None, None) => 1e-6,
    };
    let shot_slope = if let Some((sm, avg_m)) = s_mid {
        ((sm * sm - read_var).max(0.0) / avg_m.max(0.08)).clamp(1e-6, 0.020)
    } else {
        (read_var * 2.0).clamp(1e-6, 0.012)
    };
    (read_var, shot_slope)
}

/// Superpixel-domain 5x5 local-mean-preserving Empirical Bayes isotropic chroma-difference denoiser.
///
/// Unlike zero-mean per-pixel Wiener shrinkage (which systematically desaturates dark colored
/// regions like foliage toward grey and twists hue when R/B shrink differently), this pass:
/// 1. Computes a luminance + isotropic-chroma bilateral regional mean `(mu_dr, mu_db)` over a 5x5
///    superpixel neighborhood (covering 100+ raw photosites in flat regions).
/// 2. Shrinks ONLY the zero-mean high-frequency residual `(dr - mu_dr, db - mu_db)` using a single
///    shared Mahalanobis scalar `alpha` so uniform dark colors preserve 100% saturation & exact hue,
///    while dark neutral shadow noise cancels cleanly to `(0, 0)`.
fn refine_superpixel_chroma_empirical_bayes(
    ow: usize,
    oh: usize,
    g_sp: &[f32],
    dr_sp: &[f32],
    db_sp: &[f32],
    var_g_sp: &[f32],
    var_dr_sp: &[f32],
    var_db_sp: &[f32],
) -> (Vec<f32>, Vec<f32>) {
    const SP_K: [[f32; 5]; 5] = [
        [0.1353, 0.2780, 0.3679, 0.2780, 0.1353],
        [0.2780, 0.6065, 0.7788, 0.6065, 0.2780],
        [0.3679, 0.7788, 1.0000, 0.7788, 0.3679],
        [0.2780, 0.6065, 0.7788, 0.6065, 0.2780],
        [0.1353, 0.2780, 0.3679, 0.2780, 0.1353],
    ];

    let total = ow * oh;
    let mut out_dr = vec![0.0_f32; total];
    let mut out_db = vec![0.0_f32; total];

    out_dr
        .par_chunks_mut(ow)
        .zip(out_db.par_chunks_mut(ow))
        .enumerate()
        .for_each(|(oy, (row_dr, row_db))| {
            let y0 = oy.saturating_sub(2);
            let y1 = (oy + 2).min(oh - 1);
            let row_off = oy * ow;
            for ox in 0..ow {
                let idx = row_off + ox;
                let gp = g_sp[idx];
                let drp = dr_sp[idx];
                let dbp = db_sp[idx];
                let inv_2vg = 0.5 / (2.5 * var_g_sp[idx].max(1e-8));
                let vdr = var_dr_sp[idx].max(1e-8);
                let vdb = var_db_sp[idx].max(1e-8);
                let inv_2vdr = 0.5 / (3.2 * vdr);
                let inv_2vdb = 0.5 / (3.2 * vdb);

                let x0 = ox.saturating_sub(2);
                let x1 = (ox + 2).min(ow - 1);
                let mut sum_dr = 0.0_f32;
                let mut sum_db = 0.0_f32;
                let mut sum_w = 0.0_f32;
                for sy in y0..=y1 {
                    let ky = (sy as isize - oy as isize + 2) as usize;
                    let s_off = sy * ow;
                    for sx in x0..=x1 {
                        let kx = (sx as isize - ox as isize + 2) as usize;
                        let q = s_off + sx;
                        let dg = g_sp[q] - gp;
                        let ddr = dr_sp[q] - drp;
                        let ddb = db_sp[q] - dbp;
                        let dist_e = dg * dg * inv_2vg + ddr * ddr * inv_2vdr + ddb * ddb * inv_2vdb;
                        let w = SP_K[ky][kx] * fast_exp_neg(dist_e);
                        sum_dr += dr_sp[q] * w;
                        sum_db += db_sp[q] * w;
                        sum_w += w;
                    }
                }
                let inv_w = 1.0 / sum_w.max(1e-8);
                let mu_dr = sum_dr * inv_w;
                let mu_db = sum_db * inv_w;
                let res_r = drp - mu_dr;
                let res_b = dbp - mu_db;
                // Isotropic Mahalanobis norm: single shared scalar preserves exact chroma hue angle.
                let mah2 = (res_r * res_r) / vdr + (res_b * res_b) / vdb;
                let alpha = (mah2 - 2.2).max(0.0) / (mah2 + 0.6);
                row_dr[ox] = mu_dr + alpha * res_r;
                row_db[ox] = mu_db + alpha * res_b;
            }
        });

    (out_dr, out_db)
}

/// Phase-aligned signed physical superpixel synthesis (`2x2`, `3x3`, `4x4`) on 2x2 Bayer raw data.
///
/// Pipeline:
/// 1. Preserves signed black-level subtraction end-to-end (zero pre-pooling `.max(0.0)` rectification)
///    so zero-mean readout noise cancels strictly without positive half-normal purple shadow bias.
/// 2. Reconstructs a full-res signed Green plane using strictly convex edge-directed directional
///    interpolation (zero negative Malvar high-pass taps that otherwise amplify shadow noise).
/// 3. Integrates superpixel luminance `G_bar` with a positive phase-centered anti-aliasing kernel
///    and pools compact co-sited signed `(R - G, B - G)` without diluting fine color saturation.
/// 4. Applies superpixel-domain 5x5 local-mean-preserving Empirical Bayes isotropic chroma shrinkage
///    (preserves 100% regional color purity & hue while canceling shadow color noise cleanly).
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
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
    demosaic_bayer_binned_robust_hdr(
        raw_f32, stride, full_h, crop_x, crop_y, crop_w, crop_h,
        cfa, black, white, wb, cam_to_rec2020, bin, 1.0,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn demosaic_bayer_binned_robust_hdr(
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
    hdr_ceiling: f32,
) -> (u32, u32, Vec<[f32; 3]>) {
    let hdr_scale = hdr_ceiling.max(1.0);
    let bin = bin.clamp(1, 4);
    let ow = (crop_w / bin).max(1);
    let oh = (crop_h / bin).max(1);
    let bin_f = bin as f32;

    let y_min = crop_y as isize;
    let y_max = ((crop_y + crop_h).min(full_h)).saturating_sub(1) as isize;
    let x_min = crop_x as isize;
    let x_max = ((crop_x + crop_w).min(stride)).saturating_sub(1) as isize;

    let reflect_coord = |v: isize, lo: isize, hi: isize| -> usize {
        if v < lo {
            let d = lo - v;
            (lo + d).min(hi) as usize
        } else if v > hi {
            let d = v - hi;
            (hi - d).max(lo) as usize
        } else {
            v as usize
        }
    };

    let mut sub_scales = [1.0_f32; 4];
    for sy in 0..2 {
        for sx in 0..2 {
            let s_idx = sy * 2 + sx;
            let c = cfa.color_at(sy, sx).min(2);
            sub_scales[s_idx] = (wb[c] * hdr_scale) / (white[s_idx] - black[s_idx]).max(1.0);
        }
    }

    let mut sub_inv_spans = [1.0_f32; 4];
    for s_idx in 0..4 {
        sub_inv_spans[s_idx] = 1.0 / (white[s_idx] - black[s_idx]).max(1.0);
    }
    let wb_ceil = wb[0].min(wb[1]).min(wb[2]).max(1e-4);
    let need_hl_guard =
        wb[0] > wb_ceil + 1e-4 || wb[1] > wb_ceil + 1e-4 || wb[2] > wb_ceil + 1e-4;

    let sample_signed = |cy: usize, cx: usize| -> f32 {
        let s_idx = (cy % 2) * 2 + (cx % 2);
        let v = (raw_f32[cy * stride + cx] - black[s_idx]) * sub_scales[s_idx];
        if need_hl_guard && v > wb_ceil * hdr_scale {
            let y0 = (cy & !1).clamp(y_min as usize, y_max as usize);
            let y1 = (y0 + 1).min(y_max as usize);
            let x0 = (cx & !1).clamp(x_min as usize, x_max as usize);
            let x1 = (x0 + 1).min(x_max as usize);
            let r00 = (raw_f32[y0 * stride + x0] - black[0]) * sub_inv_spans[0];
            let r01 = (raw_f32[y0 * stride + x1] - black[1]) * sub_inv_spans[1];
            let r10 = (raw_f32[y1 * stride + x0] - black[2]) * sub_inv_spans[2];
            let r11 = (raw_f32[y1 * stride + x1] - black[3]) * sub_inv_spans[3];
            let max_raw = r00.max(r01).max(r10).max(r11);
            if max_raw > 0.86 {
                let u = ((max_raw - 0.86) / 0.08).clamp(0.0, 1.0);
                let t = u * u * (3.0 - 2.0 * u);
                let cell_ceil = wb_ceil * max_raw.min(1.0) * hdr_scale;
                if v > cell_ceil {
                    return v + t * (cell_ceil - v);
                }
            }
        }
        v
    };

    let (sigma_read_sq, shot_slope) =
        estimate_cfa_pg_noise(raw_f32, stride, crop_x, crop_y, crop_w, crop_h, cfa, black, white, wb, hdr_scale);

    // Pass 1: Signed convex edge-directed Green reconstruction across crop ROI
    let mut green = vec![0.0_f32; crop_w * crop_h];
    green
        .par_chunks_mut(crop_w)
        .enumerate()
        .for_each(|(row, out_row)| {
            let gy = crop_y + row;
            let gy_i = gy as isize;
            let yu = reflect_coord(gy_i - 1, y_min, y_max);
            let yd = reflect_coord(gy_i + 1, y_min, y_max);
            for col in 0..crop_w {
                let gx = crop_x + col;
                let c = cfa.color_at(gy, gx).min(2);
                if c == 1 {
                    out_row[col] = sample_signed(gy, gx);
                } else {
                    let gx_i = gx as isize;
                    let xl = reflect_coord(gx_i - 1, x_min, x_max);
                    let xr = reflect_coord(gx_i + 1, x_min, x_max);
                    let g_l = sample_signed(gy, xl);
                    let g_r = sample_signed(gy, xr);
                    let g_u = sample_signed(yu, gx);
                    let g_d = sample_signed(yd, gx);
                    let dh = (g_l - g_r).abs();
                    let dv = (g_u - g_d).abs();
                    let local_mean = 0.25 * (g_l + g_r + g_u + g_d);
                    let var_g = (sigma_read_sq + shot_slope * local_mean.max(0.0)).max(1e-8);
                    let eps2 = (4.0 * var_g).max(1e-8);
                    let wh = 1.0 / (dh * dh + eps2);
                    let wv = 1.0 / (dv * dv + eps2);
                    out_row[col] = (wh * 0.5 * (g_l + g_r) + wv * 0.5 * (g_u + g_d)) / (wh + wv);
                }
            }
        });

    let rad_g = (0.70 * bin_f).ceil() as isize;
    let sigma_g_sp = 0.44 * bin_f;
    let inv_2sig_g = 0.5 / (sigma_g_sp * sigma_g_sp);
    // Compact raw-domain chroma pooling radius preserves fine foliage & pure color edges cleanly
    let rad_c = bin as isize;
    let rad_seed = ((0.70 * bin_f).ceil() as isize).max(1);

    let g_ref = &green;
    let wb_r_ratio = (wb[0] / wb[1].max(1e-4)).clamp(0.5, 6.0);
    let wb_b_ratio = (wb[2] / wb[1].max(1e-4)).clamp(0.5, 6.0);
    let sp_area_factor = (bin_f * bin_f * 0.72).max(1.0);

    let sp_total = ow * oh;
    let mut g_sp = vec![0.0_f32; sp_total];
    let mut dr_sp = vec![0.0_f32; sp_total];
    let mut db_sp = vec![0.0_f32; sp_total];
    let mut var_g_sp = vec![0.0_f32; sp_total];
    let mut var_dr_sp = vec![0.0_f32; sp_total];
    let mut var_db_sp = vec![0.0_f32; sp_total];

    // Pass 2: Phase-aligned compact superpixel luma + guided chroma-difference pooling
    g_sp.par_chunks_mut(ow)
        .zip(dr_sp.par_chunks_mut(ow))
        .zip(db_sp.par_chunks_mut(ow))
        .zip(var_g_sp.par_chunks_mut(ow))
        .zip(var_dr_sp.par_chunks_mut(ow))
        .zip(var_db_sp.par_chunks_mut(ow))
        .enumerate()
        .for_each(|(oy, (((((g_row, dr_row), db_row), vg_row), vdr_row), vdb_row))| {
            let yc = (oy as f32 + 0.5) * bin_f - 0.5;
            let yc_i = yc.round() as isize;
            let gy0 = (yc_i - rad_g).max(0) as usize;
            let gy1 = (yc_i + rad_g).min(crop_h as isize - 1) as usize;
            let sy0_seed = (yc_i - rad_seed).max(0) as usize;
            let sy1_seed = (yc_i + rad_seed).min(crop_h as isize - 1) as usize;
            let cy0 = (yc_i - rad_c).max(0) as usize;
            let cy1 = (yc_i + rad_c).min(crop_h as isize - 1) as usize;

            for ox in 0..ow {
                let xc = (ox as f32 + 0.5) * bin_f - 0.5;
                let xc_i = xc.round() as isize;

                let gx0 = (xc_i - rad_g).max(0) as usize;
                let gx1 = (xc_i + rad_g).min(crop_w as isize - 1) as usize;
                let mut g_sum = 0.0_f32;
                let mut g_sq_sum = 0.0_f32;
                let mut g_wsum = 0.0_f32;
                for sy in gy0..=gy1 {
                    let dy = sy as f32 - yc;
                    let row_off = sy * crop_w;
                    let dy2 = dy * dy;
                    for sx in gx0..=gx1 {
                        let dx = sx as f32 - xc;
                        let gv = g_ref[row_off + sx];
                        let wt = fast_exp_neg((dy2 + dx * dx) * inv_2sig_g);
                        g_sum += gv * wt;
                        g_sq_sum += gv * gv * wt;
                        g_wsum += wt;
                    }
                }
                let inv_gw = 1.0 / g_wsum.max(1e-8);
                let g_bar0 = g_sum * inv_gw;
                let local_g_var = (g_sq_sum * inv_gw - g_bar0 * g_bar0).max(0.0);
                let var_g_loc = (sigma_read_sq + shot_slope * g_bar0.max(0.0)).max(1e-8);
                let sigma_g_loc = var_g_loc.sqrt();

                // Include local signal variance in outlier threshold so periodic screen/moire
                // subpixel grids are integrated energy-conservingly instead of rejecting half
                // the stripe pattern into black holes.
                let g_bar = if sigma_g_loc > 1e-6 {
                    let out_thresh2 = (4.5 * sigma_g_loc) * (4.5 * sigma_g_loc);
                    let mut rg_sum = 0.0_f32;
                    let mut rg_wsum = 0.0_f32;
                    for sy in gy0..=gy1 {
                        let dy = sy as f32 - yc;
                        let row_off = sy * crop_w;
                        let dy2 = dy * dy;
                        for sx in gx0..=gx1 {
                            let dx = sx as f32 - xc;
                            let gv = g_ref[row_off + sx];
                            let diff = gv - g_bar0;
                            let diff2 = diff * diff;
                            let w_rob = if diff2 > out_thresh2 {
                                out_thresh2 / (diff2 * diff2 / out_thresh2).max(1.0)
                            } else {
                                1.0
                            };
                            let wt = fast_exp_neg((dy2 + dx * dx) * inv_2sig_g) * w_rob;
                            rg_sum += gv * wt;
                            rg_wsum += wt;
                        }
                    }
                    rg_sum / rg_wsum.max(1e-8)
                } else {
                    g_bar0
                };

                let snr_g = g_bar.max(0.0) / sigma_g_loc;
                let high_snr_blend = ((snr_g - 2.0) / 8.0).clamp(0.0, 1.0);
                let sigma_c_sp = bin_f * (0.62 - 0.14 * high_snr_blend);
                let inv_2sig_c = 0.5 / (sigma_c_sp * sigma_c_sp);
                let inv_2var_g = 0.5 / (2.5 * var_g_loc);

                // Immediate seed for iso-luminant chroma-edge gating
                let sx0_seed = (xc_i - rad_seed).max(0) as usize;
                let sx1_seed = (xc_i + rad_seed).min(crop_w as isize - 1) as usize;
                let mut seed_dr = 0.0_f32;
                let mut seed_wr = 0.0_f32;
                let mut seed_db = 0.0_f32;
                let mut seed_wb = 0.0_f32;
                for sy in sy0_seed..=sy1_seed {
                    let gy = crop_y + sy;
                    let row_off = sy * crop_w;
                    let dy = sy as f32 - yc;
                    let dy2 = dy * dy;
                    for sx in sx0_seed..=sx1_seed {
                        let gx = crop_x + sx;
                        let c = cfa.color_at(gy, gx).min(2);
                        if c == 1 {
                            continue;
                        }
                        let dx = sx as f32 - xc;
                        let dg = g_ref[row_off + sx] - g_bar;
                        let wt = fast_exp_neg((dy2 + dx * dx) * inv_2sig_g + dg * dg * inv_2var_g);
                        let dk = sample_signed(gy, gx) - g_ref[row_off + sx];
                        if c == 0 {
                            seed_dr += dk * wt;
                            seed_wr += wt;
                        } else {
                            seed_db += dk * wt;
                            seed_wb += wt;
                        }
                    }
                }
                let dr0 = if seed_wr > 1e-8 { seed_dr / seed_wr } else { 0.0 };
                let db0 = if seed_wb > 1e-8 { seed_db / seed_wb } else { 0.0 };
                let var_dr = (var_g_loc * (wb_r_ratio * wb_r_ratio + 1.0)).max(1e-8);
                let var_db = (var_g_loc * (wb_b_ratio * wb_b_ratio + 1.0)).max(1e-8);
                let inv_var_dr_gate = 0.5 / (3.5 * var_dr);
                let inv_var_db_gate = 0.5 / (3.5 * var_db);

                let cx0 = (xc_i - rad_c).max(0) as usize;
                let cx1 = (xc_i + rad_c).min(crop_w as isize - 1) as usize;
                let mut sum_dr = 0.0_f32;
                let mut sum_wr = 0.0_f32;
                let mut sum_wr2 = 0.0_f32;
                let mut sum_db = 0.0_f32;
                let mut sum_wb = 0.0_f32;
                let mut sum_wb2 = 0.0_f32;
                // Phase-centered pure spatial anti-aliasing direct channel pools & bounds
                // prevent phase-aliased negative chroma-differences (black holes & color blotches)
                // on high-frequency moire / screen RGB subpixel patterns.
                let mut sum_r_dir = 0.0_f32;
                let mut sum_wr_sp = 0.0_f32;
                let mut sum_dr_sp = 0.0_f32;
                let mut sum_dr2_sp = 0.0_f32;
                let mut r_min_win = f32::INFINITY;
                let mut r_max_win = f32::NEG_INFINITY;
                let mut dr_min_win = f32::INFINITY;
                let mut dr_max_win = f32::NEG_INFINITY;
                let mut sum_b_dir = 0.0_f32;
                let mut sum_wb_sp = 0.0_f32;
                let mut sum_db_sp = 0.0_f32;
                let mut sum_db2_sp = 0.0_f32;
                let mut b_min_win = f32::INFINITY;
                let mut b_max_win = f32::NEG_INFINITY;
                let mut db_min_win = f32::INFINITY;
                let mut db_max_win = f32::NEG_INFINITY;

                for sy in cy0..=cy1 {
                    let gy = crop_y + sy;
                    let row_off = sy * crop_w;
                    let dy = sy as f32 - yc;
                    let dy2 = dy * dy;
                    for sx in cx0..=cx1 {
                        let gx = crop_x + sx;
                        let c = cfa.color_at(gy, gx).min(2);
                        if c == 1 {
                            continue;
                        }
                        let dx = sx as f32 - xc;
                        let sp_dist = (dy2 + dx * dx) * inv_2sig_c;
                        let wt_sp = fast_exp_neg(sp_dist);
                        let dg = g_ref[row_off + sx] - g_bar;
                        let sp_lu = sp_dist + dg * dg * inv_2var_g;
                        let sv = sample_signed(gy, gx);
                        let dk = sv - g_ref[row_off + sx];
                        if c == 0 {
                            let dd = dk - dr0;
                            let wt = fast_exp_neg(sp_lu + dd * dd * inv_var_dr_gate);
                            sum_dr += dk * wt;
                            sum_wr += wt;
                            sum_wr2 += wt * wt;
                            sum_r_dir += sv * wt_sp;
                            sum_wr_sp += wt_sp;
                            sum_dr_sp += dk * wt_sp;
                            sum_dr2_sp += dk * dk * wt_sp;
                            r_min_win = r_min_win.min(sv);
                            r_max_win = r_max_win.max(sv);
                            dr_min_win = dr_min_win.min(dk);
                            dr_max_win = dr_max_win.max(dk);
                        } else {
                            let dd = dk - db0;
                            let wt = fast_exp_neg(sp_lu + dd * dd * inv_var_db_gate);
                            sum_db += dk * wt;
                            sum_wb += wt;
                            sum_wb2 += wt * wt;
                            sum_b_dir += sv * wt_sp;
                            sum_wb_sp += wt_sp;
                            sum_db_sp += dk * wt_sp;
                            sum_db2_sp += dk * dk * wt_sp;
                            b_min_win = b_min_win.min(sv);
                            b_max_win = b_max_win.max(sv);
                            db_min_win = db_min_win.min(dk);
                            db_max_win = db_max_win.max(dk);
                        }
                    }
                }

                let dr_guided = if sum_wr > 1e-8 { sum_dr / sum_wr } else { dr0 };
                let db_guided = if sum_wb > 1e-8 { sum_db / sum_wb } else { db0 };
                let r_dir = if sum_wr_sp > 1e-8 { sum_r_dir / sum_wr_sp } else { g_bar + dr_guided };
                let b_dir = if sum_wb_sp > 1e-8 { sum_b_dir / sum_wb_sp } else { g_bar + db_guided };
                let dr_dir = r_dir - g_bar;
                let db_dir = b_dir - g_bar;

                // Bipolar chroma-difference oscillation (R-G / B-G swinging strongly both positive
                // and negative inside the same superpixel) uniquely identifies CFA aliasing / screen
                // moire while staying strictly 0 on clean highlight rims and solid color edges.
                let mean_dr_sp = if sum_wr_sp > 1e-8 { sum_dr_sp / sum_wr_sp } else { dr_guided };
                let emp_var_dr = if sum_wr_sp > 1e-8 {
                    (sum_dr2_sp / sum_wr_sp - mean_dr_sp * mean_dr_sp).max(0.0)
                } else {
                    0.0
                };
                let mean_db_sp = if sum_wb_sp > 1e-8 { sum_db_sp / sum_wb_sp } else { db_guided };
                let emp_var_db = if sum_wb_sp > 1e-8 {
                    (sum_db2_sp / sum_wb_sp - mean_db_sp * mean_db_sp).max(0.0)
                } else {
                    0.0
                };
                let hf_luma = ((local_g_var / (var_g_loc * 8.0).max(1e-7)) - 1.0).clamp(0.0, 1.0);
                let bipolar_dr = (-dr_min_win).max(0.0).min(dr_max_win.max(0.0));
                let bipolar_db = (-db_min_win).max(0.0).min(db_max_win.max(0.0));
                let min_bipolar_r = (3.5 * var_dr.sqrt()).max(0.14 * g_bar0.max(0.0)).max(1e-4);
                let min_bipolar_b = (3.5 * var_db.sqrt()).max(0.14 * g_bar0.max(0.0)).max(1e-4);
                let alias_r = hf_luma * ((bipolar_dr / min_bipolar_r) - 1.0).clamp(0.0, 1.0);
                let alias_b = hf_luma * ((bipolar_db / min_bipolar_b) - 1.0).clamp(0.0, 1.0);

                let mut dr_final = dr_guided + alias_r * (dr_dir - dr_guided);
                let mut db_final = db_guided + alias_b * (db_dir - db_guided);
                // Physical window-range guard: prevent phase-aliased chroma-difference from
                // pushing R or B below the observed window minimum (eliminates black holes).
                if alias_r > 1e-3 && r_min_win.is_finite() && r_max_win.is_finite() && g_bar > 3.0 * sigma_g_loc {
                    let r_rec = (g_bar + dr_final).clamp(r_min_win.min(r_dir), r_max_win.max(r_dir));
                    dr_final = r_rec - g_bar;
                } else if g_bar > 3.0 * sigma_g_loc && (g_bar + dr_final) < 0.0 && r_min_win > 0.0 {
                    dr_final = r_min_win.min(r_dir).max(0.0) - g_bar;
                }
                if alias_b > 1e-3 && b_min_win.is_finite() && b_max_win.is_finite() && g_bar > 3.0 * sigma_g_loc {
                    let b_rec = (g_bar + db_final).clamp(b_min_win.min(b_dir), b_max_win.max(b_dir));
                    db_final = b_rec - g_bar;
                } else if g_bar > 3.0 * sigma_g_loc && (g_bar + db_final) < 0.0 && b_min_win > 0.0 {
                    db_final = b_min_win.min(b_dir).max(0.0) - g_bar;
                }

                let alias_max = alias_r.max(alias_b);
                let g_out = g_bar + alias_max * (g_bar0 - g_bar);
                let dr_out = if alias_max > 1e-3 {
                    let r_out = (g_bar + dr_final) + alias_max * (r_dir - (g_bar + dr_final));
                    r_out - g_out
                } else {
                    dr_final
                };
                let db_out = if alias_max > 1e-3 {
                    let b_out = (g_bar + db_final) + alias_max * (b_dir - (g_bar + db_final));
                    b_out - g_out
                } else {
                    db_final
                };
                let neff_r = ((sum_wr * sum_wr) / sum_wr2.max(1e-12)).max(1.0);
                let neff_b = ((sum_wb * sum_wb) / sum_wb2.max(1e-12)).max(1.0);
                g_row[ox] = g_out;
                dr_row[ox] = dr_out;
                db_row[ox] = db_out;
                vg_row[ox] = (var_g_loc / sp_area_factor).max(1e-8);
                // Slightly raise chroma uncertainty in high-aliasing zones so Pass 3 EB damps
                // residual moire color blotches across the 5x5 superpixel neighborhood.
                vdr_row[ox] = (var_dr / neff_r + 0.35 * alias_r * emp_var_dr).max(1e-8);
                vdb_row[ox] = (var_db / neff_b + 0.35 * alias_b * emp_var_db).max(1e-8);
            }
        });

    drop(green);

    // Pass 3: Local-mean-preserving Empirical Bayes isotropic chroma-difference denoising
    let (dr_clean, db_clean) = refine_superpixel_chroma_empirical_bayes(
        ow,
        oh,
        &g_sp,
        &dr_sp,
        &db_sp,
        &var_g_sp,
        &var_dr_sp,
        &var_db_sp,
    );

    let out: Vec<[f32; 3]> = (0..sp_total)
        .into_par_iter()
        .map(|i| {
            let g = g_sp[i];
            let rgb = [g + dr_clean[i], g, g + db_clean[i]];
            let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb_hdr(rgb, wb, hdr_scale));
            clamp_rec2020_preserve_neutral(rec)
        })
        .collect();

    (ow as u32, oh as u32, out)
}

/// Phase-aligned signed physical superpixel synthesis supporting generic CFA patterns (X-Trans / Quad-Bayer).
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
    let bin_f = bin as f32;

    let y_min = crop_y as isize;
    let y_max = ((crop_y + crop_h).min(full_h)).saturating_sub(1) as isize;
    let x_min = crop_x as isize;
    let x_max = ((crop_x + crop_w).min(stride)).saturating_sub(1) as isize;

    let sample_signed = |py: isize, px: isize| -> (usize, f32) {
        let cy = py.clamp(y_min, y_max) as usize;
        let cx = px.clamp(x_min, x_max) as usize;
        let c = cfa.color_at(cy, cx).min(2);
        let b = black_at(cy, cx, c);
        let w = white_at(c);
        let denom = (w - b).max(1.0);
        let v = ((raw_f32[cy * stride + cx] - b) / denom) * wb[c];
        (c, v)
    };

    // Pass 1: Signed convex local Green reconstruction
    let mut green = vec![0.0_f32; crop_w * crop_h];
    green
        .par_chunks_mut(crop_w)
        .enumerate()
        .for_each(|(row, out_row)| {
            let y = (crop_y + row) as isize;
            for col in 0..crop_w {
                let x = (crop_x + col) as isize;
                let (cc, cv) = sample_signed(y, x);
                if cc == 1 {
                    out_row[col] = cv;
                } else {
                    let mut sum_g = 0.0_f32;
                    let mut w_g = 0.0_f32;
                    for dy in -1_isize..=1 {
                        for dx in -1_isize..=1 {
                            let (nc, nv) = sample_signed(y + dy, x + dx);
                            if nc == 1 {
                                let w = if dy == 0 || dx == 0 { 2.0 } else { 1.0 };
                                sum_g += nv * w;
                                w_g += w;
                            }
                        }
                    }
                    if w_g == 0.0 {
                        for dy in -2_isize..=2 {
                            for dx in -2_isize..=2 {
                                let (nc, nv) = sample_signed(y + dy, x + dx);
                                if nc == 1 {
                                    let w = 1.0 / ((dy * dy + dx * dx).max(1) as f32);
                                    sum_g += nv * w;
                                    w_g += w;
                                }
                            }
                        }
                    }
                    out_row[col] = if w_g > 0.0 { sum_g / w_g } else { cv };
                }
            }
        });

    // Robust high-pass Green noise floor estimate
    let mut hp_vals: Vec<f32> = Vec::with_capacity(2048);
    let step_y = (crop_h / 48).max(2);
    let step_x = (crop_w / 48).max(2);
    let mut r = 2_usize;
    while r + 2 < crop_h {
        let mut c = 2_usize;
        while c + 2 < crop_w {
            let m = green[r * crop_w + c];
            if m > -0.1 && m < 0.25 {
                let hp = (green[r * crop_w + c] - 0.5 * (green[(r - 2) * crop_w + c] + green[r * crop_w + c + 2])).abs();
                hp_vals.push(hp);
            }
            c += step_x;
        }
        r += step_y;
    }
    let sigma_read = if hp_vals.len() >= 16 {
        hp_vals.sort_by(|a, b| a.total_cmp(b));
        (hp_vals[(hp_vals.len() as f32 * 0.45) as usize] / 0.72).clamp(1e-4, 0.20)
    } else {
        0.004
    };
    let sigma_read_sq = sigma_read * sigma_read;

    let rad_g = (0.70 * bin_f).ceil() as isize;
    let sigma_g_sp = 0.44 * bin_f;
    let inv_2sig_g = 0.5 / (sigma_g_sp * sigma_g_sp);
    let rad_c = bin as isize;
    let sigma_c_sp = 0.62 * bin_f;
    let inv_2sig_c = 0.5 / (sigma_c_sp * sigma_c_sp);
    let g_ref = &green;
    let wb_r_ratio = (wb[0] / wb[1].max(1e-4)).clamp(0.5, 6.0);
    let wb_b_ratio = (wb[2] / wb[1].max(1e-4)).clamp(0.5, 6.0);
    let sp_area_factor = (bin_f * bin_f * 0.72).max(1.0);

    let sp_total = ow * oh;
    let mut g_sp = vec![0.0_f32; sp_total];
    let mut dr_sp = vec![0.0_f32; sp_total];
    let mut db_sp = vec![0.0_f32; sp_total];
    let mut var_g_sp = vec![0.0_f32; sp_total];
    let mut var_dr_sp = vec![0.0_f32; sp_total];
    let mut var_db_sp = vec![0.0_f32; sp_total];

    g_sp.par_chunks_mut(ow)
        .zip(dr_sp.par_chunks_mut(ow))
        .zip(db_sp.par_chunks_mut(ow))
        .zip(var_g_sp.par_chunks_mut(ow))
        .zip(var_dr_sp.par_chunks_mut(ow))
        .zip(var_db_sp.par_chunks_mut(ow))
        .enumerate()
        .for_each(|(oy, (((((g_row, dr_row), db_row), vg_row), vdr_row), vdb_row))| {
            let yc = (oy as f32 + 0.5) * bin_f - 0.5;
            let yc_i = yc.round() as isize;
            let gy0 = (yc_i - rad_g).max(0) as usize;
            let gy1 = (yc_i + rad_g).min(crop_h as isize - 1) as usize;
            let cy0 = (yc_i - rad_c).max(0) as usize;
            let cy1 = (yc_i + rad_c).min(crop_h as isize - 1) as usize;

            for ox in 0..ow {
                let xc = (ox as f32 + 0.5) * bin_f - 0.5;
                let xc_i = xc.round() as isize;
                let gx0 = (xc_i - rad_g).max(0) as usize;
                let gx1 = (xc_i + rad_g).min(crop_w as isize - 1) as usize;
                let mut g_sum = 0.0_f32;
                let mut g_sq_sum = 0.0_f32;
                let mut g_wsum = 0.0_f32;
                for sy in gy0..=gy1 {
                    let dy = sy as f32 - yc;
                    let dy2 = dy * dy;
                    for sx in gx0..=gx1 {
                        let dx = sx as f32 - xc;
                        let gv = g_ref[sy * crop_w + sx];
                        let wt = fast_exp_neg((dy2 + dx * dx) * inv_2sig_g);
                        g_sum += gv * wt;
                        g_sq_sum += gv * gv * wt;
                        g_wsum += wt;
                    }
                }
                let inv_gw = 1.0 / g_wsum.max(1e-8);
                let g_bar = g_sum * inv_gw;
                let local_g_var = (g_sq_sum * inv_gw - g_bar * g_bar).max(0.0);
                let var_g = (sigma_read_sq + 0.002 * g_bar.max(0.0)).max(1e-8);
                let sigma_g = var_g.sqrt();
                let inv_2var_g = 0.5 / (2.5 * var_g);

                let cx0 = (xc_i - rad_c).max(0) as usize;
                let cx1 = (xc_i + rad_c).min(crop_w as isize - 1) as usize;
                let mut sum_dr = 0.0_f32;
                let mut sum_wr = 0.0_f32;
                let mut sum_wr2 = 0.0_f32;
                let mut sum_db = 0.0_f32;
                let mut sum_wb = 0.0_f32;
                let mut sum_wb2 = 0.0_f32;
                let mut sum_r_dir = 0.0_f32;
                let mut sum_wr_sp = 0.0_f32;
                let mut r_min_win = f32::INFINITY;
                let mut r_max_win = f32::NEG_INFINITY;
                let mut sum_b_dir = 0.0_f32;
                let mut sum_wb_sp = 0.0_f32;
                let mut b_min_win = f32::INFINITY;
                let mut b_max_win = f32::NEG_INFINITY;
                for sy in cy0..=cy1 {
                    let dy = sy as f32 - yc;
                    let dy2 = dy * dy;
                    for sx in cx0..=cx1 {
                        let (c, v) = sample_signed((crop_y + sy) as isize, (crop_x + sx) as isize);
                        if c == 1 {
                            continue;
                        }
                        let dx = sx as f32 - xc;
                        let sp_dist = (dy2 + dx * dx) * inv_2sig_c;
                        let wt_sp = fast_exp_neg(sp_dist);
                        let dg = g_ref[sy * crop_w + sx] - g_bar;
                        let wt = fast_exp_neg(sp_dist + dg * dg * inv_2var_g);
                        let dk = v - g_ref[sy * crop_w + sx];
                        if c == 0 {
                            sum_dr += dk * wt;
                            sum_wr += wt;
                            sum_wr2 += wt * wt;
                            sum_r_dir += v * wt_sp;
                            sum_wr_sp += wt_sp;
                            r_min_win = r_min_win.min(v);
                            r_max_win = r_max_win.max(v);
                        } else {
                            sum_db += dk * wt;
                            sum_wb += wt;
                            sum_wb2 += wt * wt;
                            sum_b_dir += v * wt_sp;
                            sum_wb_sp += wt_sp;
                            b_min_win = b_min_win.min(v);
                            b_max_win = b_max_win.max(v);
                        }
                    }
                }
                let var_dr = (var_g * (wb_r_ratio * wb_r_ratio + 1.0)).max(1e-8);
                let var_db = (var_g * (wb_b_ratio * wb_b_ratio + 1.0)).max(1e-8);
                let dr_guided = if sum_wr > 1e-8 { sum_dr / sum_wr } else { 0.0 };
                let db_guided = if sum_wb > 1e-8 { sum_db / sum_wb } else { 0.0 };
                let r_dir = if sum_wr_sp > 1e-8 { sum_r_dir / sum_wr_sp } else { g_bar + dr_guided };
                let b_dir = if sum_wb_sp > 1e-8 { sum_b_dir / sum_wb_sp } else { g_bar + db_guided };
                let hf_luma = ((local_g_var / (var_g * 8.0).max(1e-7)) - 1.0).clamp(0.0, 1.0);
                let alias_r = hf_luma * (1.0 - ((sum_wr / sum_wr_sp.max(1e-8)) / 0.45).clamp(0.0, 1.0));
                let alias_b = hf_luma * (1.0 - ((sum_wb / sum_wb_sp.max(1e-8)) / 0.45).clamp(0.0, 1.0));
                let mut dr_final = dr_guided + alias_r * ((r_dir - g_bar) - dr_guided);
                let mut db_final = db_guided + alias_b * ((b_dir - g_bar) - db_guided);
                if r_min_win.is_finite() && r_max_win.is_finite() && g_bar > 3.0 * sigma_g {
                    dr_final = (g_bar + dr_final).clamp(r_min_win.min(r_dir), r_max_win.max(r_dir)) - g_bar;
                }
                if b_min_win.is_finite() && b_max_win.is_finite() && g_bar > 3.0 * sigma_g {
                    db_final = (g_bar + db_final).clamp(b_min_win.min(b_dir), b_max_win.max(b_dir)) - g_bar;
                }
                let neff_r = ((sum_wr * sum_wr) / sum_wr2.max(1e-12)).max(1.0);
                let neff_b = ((sum_wb * sum_wb) / sum_wb2.max(1e-12)).max(1.0);
                g_row[ox] = g_bar;
                dr_row[ox] = dr_final;
                db_row[ox] = db_final;
                vg_row[ox] = (var_g / sp_area_factor).max(1e-8);
                vdr_row[ox] = (var_dr / neff_r + 0.35 * alias_r * local_g_var).max(1e-8);
                vdb_row[ox] = (var_db / neff_b + 0.35 * alias_b * local_g_var).max(1e-8);
            }
        });

    drop(green);

    let (dr_clean, db_clean) = refine_superpixel_chroma_empirical_bayes(
        ow,
        oh,
        &g_sp,
        &dr_sp,
        &db_sp,
        &var_g_sp,
        &var_dr_sp,
        &var_db_sp,
    );

    let out: Vec<[f32; 3]> = (0..sp_total)
        .into_par_iter()
        .map(|i| {
            let g = g_sp[i];
            let rec = mul_mat3(
                cam_to_rec2020,
                clip_wb_highlights_cam_rgb([g + dr_clean[i], g, g + db_clean[i]], wb),
            );
            clamp_rec2020_preserve_neutral(rec)
        })
        .collect();

    (ow as u32, oh as u32, out)
}

/// Linear Luma-Chroma Guided Superpixel Pooling for non-RAW (JPEG / PNG / TIFF) & RGB DNG images.
/// Integrates linear Rec.2020 luminance `Y` with an anti-aliased positive kernel while applying
/// luminance-guided multi-cell bilateral chroma-difference pooling on `(R - Y, B - Y)` so
/// pixel binning reduces shadow color blotches cleanly without softening bright color edges.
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
    let bin_f = bin as f32;

    let mut y_plane = Vec::with_capacity(wu * hu);
    for p in src {
        y_plane.push(0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2]);
    }

    // Blind local luma noise estimate from smooth mid/dark patches
    let mut hp_vals: Vec<f32> = Vec::with_capacity(2048);
    let sy_step = (hu / 48).max(2);
    let sx_step = (wu / 48).max(2);
    let mut yy = 2_usize;
    while yy + 2 < hu {
        let mut xx = 2_usize;
        while xx + 2 < wu {
            let yv = y_plane[yy * wu + xx];
            if yv < 0.35 {
                let lap = (yv - 0.25 * (y_plane[(yy - 1) * wu + xx] + y_plane[(yy + 1) * wu + xx] + y_plane[yy * wu + xx - 1] + y_plane[yy * wu + xx + 1])).abs();
                hp_vals.push(lap);
            }
            xx += sx_step;
        }
        yy += sy_step;
    }
    let sigma_y = if hp_vals.len() >= 16 {
        hp_vals.sort_by(|a, b| a.total_cmp(b));
        (hp_vals[(hp_vals.len() as f32 * 0.45) as usize] / 0.68).clamp(5e-4, 0.12)
    } else {
        0.003
    };
    let var_base = sigma_y * sigma_y;

    let rad_y = (0.70 * bin_f).ceil() as isize;
    let sigma_sp_y = 0.44 * bin_f;
    let inv_2sig_y = 0.5 / (sigma_sp_y * sigma_sp_y);
    let rad_c = bin as isize;
    let sigma_sp_c = 0.62 * bin_f;
    let inv_2sig_c = 0.5 / (sigma_sp_c * sigma_sp_c);
    let y_ref = &y_plane;
    let sp_area_factor = (bin_f * bin_f * 0.72).max(1.0);

    let sp_total = ow * oh;
    let mut y_sp = vec![0.0_f32; sp_total];
    let mut cr_sp = vec![0.0_f32; sp_total];
    let mut cb_sp = vec![0.0_f32; sp_total];
    let mut var_y_sp = vec![0.0_f32; sp_total];
    let mut var_c_sp = vec![0.0_f32; sp_total];

    y_sp.par_chunks_mut(ow)
        .zip(cr_sp.par_chunks_mut(ow))
        .zip(cb_sp.par_chunks_mut(ow))
        .zip(var_y_sp.par_chunks_mut(ow))
        .zip(var_c_sp.par_chunks_mut(ow))
        .enumerate()
        .for_each(|(oy, ((((y_row, cr_row), cb_row), vy_row), vc_row))| {
            let yc = (oy as f32 + 0.5) * bin_f - 0.5;
            let yc_i = yc.round() as isize;
            let yy0 = (yc_i - rad_y).max(0) as usize;
            let yy1 = (yc_i + rad_y).min(hu as isize - 1) as usize;
            let cy0 = (yc_i - rad_c).max(0) as usize;
            let cy1 = (yc_i + rad_c).min(hu as isize - 1) as usize;

            for ox in 0..ow {
                let xc = (ox as f32 + 0.5) * bin_f - 0.5;
                let xc_i = xc.round() as isize;
                let xx0 = (xc_i - rad_y).max(0) as usize;
                let xx1 = (xc_i + rad_y).min(wu as isize - 1) as usize;
                let mut y_sum = 0.0_f32;
                let mut y_sq_sum = 0.0_f32;
                let mut y_wsum = 0.0_f32;
                for sy in yy0..=yy1 {
                    let dy = sy as f32 - yc;
                    let dy2 = dy * dy;
                    for sx in xx0..=xx1 {
                        let dx = sx as f32 - xc;
                        let yv = y_ref[sy * wu + sx];
                        let wt = fast_exp_neg((dy2 + dx * dx) * inv_2sig_y);
                        y_sum += yv * wt;
                        y_sq_sum += yv * yv * wt;
                        y_wsum += wt;
                    }
                }
                let inv_yw = 1.0 / y_wsum.max(1e-8);
                let y_bar = y_sum * inv_yw;
                let local_y_var = (y_sq_sum * inv_yw - y_bar * y_bar).max(0.0);
                let var_loc = (var_base + 0.0015 * y_bar.max(0.0)).max(1e-8);
                let sigma_y_loc = var_loc.sqrt();
                let inv_2var_y = 0.5 / (2.5 * var_loc);

                let cx0 = (xc_i - rad_c).max(0) as usize;
                let cx1 = (xc_i + rad_c).min(wu as isize - 1) as usize;
                let mut sum_cr = 0.0_f32;
                let mut sum_cb = 0.0_f32;
                let mut sum_wc = 0.0_f32;
                let mut sum_wc2 = 0.0_f32;
                let mut sum_r_dir = 0.0_f32;
                let mut sum_b_dir = 0.0_f32;
                let mut sum_wc_sp = 0.0_f32;
                let mut r_min_win = f32::INFINITY;
                let mut r_max_win = f32::NEG_INFINITY;
                let mut b_min_win = f32::INFINITY;
                let mut b_max_win = f32::NEG_INFINITY;
                for sy in cy0..=cy1 {
                    let dy = sy as f32 - yc;
                    let dy2 = dy * dy;
                    for sx in cx0..=cx1 {
                        let dx = sx as f32 - xc;
                        let idx = sy * wu + sx;
                        let yk = y_ref[idx];
                        let dy_diff = yk - y_bar;
                        let sp_dist = (dy2 + dx * dx) * inv_2sig_c;
                        let wt_sp = fast_exp_neg(sp_dist);
                        let wt = fast_exp_neg(sp_dist + dy_diff * dy_diff * inv_2var_y);
                        let p = src[idx];
                        sum_cr += (p[0] - yk) * wt;
                        sum_cb += (p[2] - yk) * wt;
                        sum_wc += wt;
                        sum_wc2 += wt * wt;
                        sum_r_dir += p[0] * wt_sp;
                        sum_b_dir += p[2] * wt_sp;
                        sum_wc_sp += wt_sp;
                        r_min_win = r_min_win.min(p[0]);
                        r_max_win = r_max_win.max(p[0]);
                        b_min_win = b_min_win.min(p[2]);
                        b_max_win = b_max_win.max(p[2]);
                    }
                }
                let inv_wc = 1.0 / sum_wc.max(1e-8);
                let cr_guided = sum_cr * inv_wc;
                let cb_guided = sum_cb * inv_wc;
                let r_dir = if sum_wc_sp > 1e-8 { sum_r_dir / sum_wc_sp } else { y_bar + cr_guided };
                let b_dir = if sum_wc_sp > 1e-8 { sum_b_dir / sum_wc_sp } else { y_bar + cb_guided };
                let hf_luma = ((local_y_var / (var_loc * 8.0).max(1e-7)) - 1.0).clamp(0.0, 1.0);
                let alias_c = hf_luma * (1.0 - ((sum_wc / sum_wc_sp.max(1e-8)) / 0.45).clamp(0.0, 1.0));
                let mut cr_final = cr_guided + alias_c * ((r_dir - y_bar) - cr_guided);
                let mut cb_final = cb_guided + alias_c * ((b_dir - y_bar) - cb_guided);
                if r_min_win.is_finite() && r_max_win.is_finite() && y_bar > 3.0 * sigma_y_loc {
                    cr_final = (y_bar + cr_final).clamp(r_min_win.min(r_dir), r_max_win.max(r_dir)) - y_bar;
                }
                if b_min_win.is_finite() && b_max_win.is_finite() && y_bar > 3.0 * sigma_y_loc {
                    cb_final = (y_bar + cb_final).clamp(b_min_win.min(b_dir), b_max_win.max(b_dir)) - y_bar;
                }
                let neff = ((sum_wc * sum_wc) / sum_wc2.max(1e-12)).max(1.0);
                y_row[ox] = y_bar;
                cr_row[ox] = cr_final;
                cb_row[ox] = cb_final;
                vy_row[ox] = (var_loc / sp_area_factor).max(1e-8);
                vc_row[ox] = (var_loc * 2.2 / neff + 0.35 * alias_c * local_y_var).max(1e-8);
            }
        });

    drop(y_plane);

    let (cr_clean, cb_clean) = refine_superpixel_chroma_empirical_bayes(
        ow,
        oh,
        &y_sp,
        &cr_sp,
        &cb_sp,
        &var_y_sp,
        &var_c_sp,
        &var_c_sp,
    );

    let out: Vec<[f32; 3]> = (0..sp_total)
        .into_par_iter()
        .map(|i| {
            let y_bar = y_sp[i];
            let cr = cr_clean[i];
            let cb = cb_clean[i];
            let r = y_bar + cr;
            let b = y_bar + cb;
            let g = y_bar - (0.26270021 * cr + 0.05930172 * cb) / 0.67799807;
            clamp_rec2020_preserve_neutral([r, g, b])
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
                        let denom = (white[sub_idx] - black[sub_idx]).max(1e-6);
                        // Preserve signed black-subtracted value across 2x2 cell averaging
                        let v = (raw_f32[y * stride + x] - black[sub_idx]) / denom;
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
                clamp_rec2020_preserve_neutral(rec)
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
#[cfg(test)]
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
    demosaic_bayer_malvar_he_cutler_generic(
        raw_f32, |v| v, stride, full_h, crop_x, crop_y, crop_w, crop_h,
        cfa, black, white, wb, cam_to_rec2020, 1.0,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn demosaic_bayer_malvar_he_cutler_hdr(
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
    hdr_ceiling: f32,
) -> (u32, u32, Vec<[f32; 3]>) {
    demosaic_bayer_malvar_he_cutler_generic(
        raw_f32, |v| v, stride, full_h, crop_x, crop_y, crop_w, crop_h,
        cfa, black, white, wb, cam_to_rec2020, hdr_ceiling,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn demosaic_bayer_malvar_he_cutler_u16_hdr(
    raw_u16: &[u16],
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
    hdr_ceiling: f32,
) -> (u32, u32, Vec<[f32; 3]>) {
    demosaic_bayer_malvar_he_cutler_generic(
        raw_u16, |v| v as f32, stride, full_h, crop_x, crop_y, crop_w, crop_h,
        cfa, black, white, wb, cam_to_rec2020, hdr_ceiling,
    )
}

#[allow(clippy::too_many_arguments)]
fn demosaic_bayer_malvar_he_cutler_generic<T: Copy + Sync>(
    raw: &[T],
    to_f32: impl Fn(T) -> f32 + Sync,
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
    hdr_ceiling: f32,
) -> (u32, u32, Vec<[f32; 3]>) {
    // Round 119: Scale normalized HDR Bayer pixels into 0-EV physical exposure units BEFORE
    // demosaic (zero extra pass) so directional weights & false-color suppression behave
    // identically across 0 EV, 6 EV, 10 EV, and 20 EV headroom without 1/1024 epsilon collapse.
    let hdr_scale = hdr_ceiling.max(1.0);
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
        ((to_f32(raw[cy * stride + cx]) - black[sub_idx]) / denom) * (wb[c] * hdr_scale)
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

    // Round 109: Pre-demosaic 2x2 Bayer highlight saturation guard.
    // When a 2x2 Bayer cell enters sensor saturation (e.g. G clips at 1.0 while WB-multiplied
    // R/B reach 1.8-2.5), smoothly cap excess WB overshoot toward wb_ceil BEFORE R-G / B-G
    // color-difference interpolation so fake magenta never bleeds 1-3px outward around highlights.
    let wb_ceil = wb[0].min(wb[1]).min(wb[2]).max(1e-4);
    if wb[0] > wb_ceil + 1e-4 || wb[1] > wb_ceil + 1e-4 || wb[2] > wb_ceil + 1e-4 {
        let inv_wb = [
            1.0 / (wb[0].max(1e-4) * hdr_scale),
            1.0 / (wb[1].max(1e-4) * hdr_scale),
            1.0 / (wb[2].max(1e-4) * hdr_scale),
        ];
        bayer_norm
            .par_chunks_mut(crop_w * 2)
            .enumerate()
            .for_each(|(pair_idx, rows)| {
                let r0 = pair_idx * 2;
                let has_r1 = rows.len() >= crop_w * 2;
                let y0 = crop_y + r0;
                let y1 = y0 + 1;
                let mut c0 = 0_usize;
                while c0 < crop_w {
                    let c1 = (c0 + 1).min(crop_w - 1);
                    let x0 = crop_x + c0;
                    let x1 = crop_x + c1;
                    let ch00 = cfa.color_at(y0, x0).min(2);
                    let ch01 = cfa.color_at(y0, x1).min(2);
                    let mut max_raw = (rows[c0] * inv_wb[ch00]).max(rows[c1] * inv_wb[ch01]);
                    if has_r1 {
                        let ch10 = cfa.color_at(y1, x0).min(2);
                        let ch11 = cfa.color_at(y1, x1).min(2);
                        max_raw = max_raw
                            .max(rows[crop_w + c0] * inv_wb[ch10])
                            .max(rows[crop_w + c1] * inv_wb[ch11]);
                    }
                    if max_raw > 0.86 {
                        let u = ((max_raw - 0.86) / 0.08).clamp(0.0, 1.0);
                        let t = u * u * (3.0 - 2.0 * u);
                        let cell_ceil = wb_ceil * max_raw.min(1.0) * hdr_scale;
                        if rows[c0] > cell_ceil {
                            rows[c0] += t * (cell_ceil - rows[c0]);
                        }
                        if c1 != c0 && rows[c1] > cell_ceil {
                            rows[c1] += t * (cell_ceil - rows[c1]);
                        }
                        if has_r1 {
                            if rows[crop_w + c0] > cell_ceil {
                                rows[crop_w + c0] += t * (cell_ceil - rows[crop_w + c0]);
                            }
                            if c1 != c0 && rows[crop_w + c1] > cell_ceil {
                                rows[crop_w + c1] += t * (cell_ceil - rows[crop_w + c1]);
                            }
                        }
                    }
                    c0 += 2;
                }
            });
    }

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
                    let eps = 1e-6_f32 + 0.01 * g_max;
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

    // Pass 2 (Round 118 + Round 120): Single-pass edge-adaptive directional color-difference
    // (R - G, B - G) reconstruction streaming directly to Rec.2020 output (Pass 3 cross-median
    // removed in Round 120 after Round 119 fixed the 10-EV demosaic scale imbalance, saving ~400 MB
    // on 50MP frames and preserving crisp 1-2px colored micro-detail).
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
                    let g_ul = g_at_ref(ri - 1, ci - 1);
                    let g_ur = g_at_ref(ri - 1, ci + 1);
                    let g_dl = g_at_ref(ri + 1, ci - 1);
                    let g_dr = g_at_ref(ri + 1, ci + 1);
                    let d_ul = b_at_ref(ri - 1, ci - 1) - g_ul;
                    let d_ur = b_at_ref(ri - 1, ci + 1) - g_ur;
                    let d_dl = b_at_ref(ri + 1, ci - 1) - g_dl;
                    let d_dr = b_at_ref(ri + 1, ci + 1) - g_dr;
                    let grad_nw_se = (g_ul - g_dr).abs() + (d_ul - d_dr).abs();
                    let grad_ne_sw = (g_ur - g_dl).abs() + (d_ur - d_dl).abs();
                    let g_scale = g.max(g_ul).max(g_ur).max(g_dl).max(g_dr);
                    let eps_c = 1e-6_f32 + 0.02 * g_scale;
                    let e_ul = (g_ul - g).abs() + 0.5 * grad_nw_se + eps_c;
                    let e_dr = (g_dr - g).abs() + 0.5 * grad_nw_se + eps_c;
                    let e_ur = (g_ur - g).abs() + 0.5 * grad_ne_sw + eps_c;
                    let e_dl = (g_dl - g).abs() + 0.5 * grad_ne_sw + eps_c;
                    let w_ul = 1.0 / (e_ul * e_ul);
                    let w_dr = 1.0 / (e_dr * e_dr);
                    let w_ur = 1.0 / (e_ur * e_ur);
                    let w_dl = 1.0 / (e_dl * e_dl);
                    let d_opp = (w_ul * d_ul + w_ur * d_ur + w_dl * d_dl + w_dr * d_dr)
                        / (w_ul + w_ur + w_dl + w_dr);
                    let opp = (g + d_opp).max(0.0);
                    if ch == 0 {
                        [v0, g, opp]
                    } else {
                        [opp, g, v0]
                    }
                } else {
                    let h_color = cfa.color_at(y, x + 1).min(2);
                    let g_l = g_at_ref(ri, ci - 1);
                    let g_r = g_at_ref(ri, ci + 1);
                    let g_u = g_at_ref(ri - 1, ci);
                    let g_d = g_at_ref(ri + 1, ci);
                    let d_l = b_at_ref(ri, ci - 1) - g_l;
                    let d_r = b_at_ref(ri, ci + 1) - g_r;
                    let d_u = b_at_ref(ri - 1, ci) - g_u;
                    let d_d = b_at_ref(ri + 1, ci) - g_d;
                    let eps_h = 1e-6_f32 + 0.02 * g.max(g_l).max(g_r);
                    let eps_v = 1e-6_f32 + 0.02 * g.max(g_u).max(g_d);
                    let wl = 1.0 / ((g_l - g) * (g_l - g) + eps_h * eps_h);
                    let wr = 1.0 / ((g_r - g) * (g_r - g) + eps_h * eps_h);
                    let wu = 1.0 / ((g_u - g) * (g_u - g) + eps_v * eps_v);
                    let wd = 1.0 / ((g_d - g) * (g_d - g) + eps_v * eps_v);
                    let ch_val = (g + (wl * d_l + wr * d_r) / (wl + wr)).max(0.0);
                    let cv_val = (g + (wu * d_u + wd * d_d) / (wu + wd)).max(0.0);
                    if h_color == 0 {
                        [ch_val, g, cv_val]
                    } else {
                        [cv_val, g, ch_val]
                    }
                };
                let rec = mul_mat3(cam_to_rec2020, clip_wb_highlights_cam_rgb_hdr(rgb, wb, hdr_scale));
                clamp_rec2020_preserve_neutral(rec)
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
                clamp_rec2020_preserve_neutral(rec)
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
                clamp_rec2020_preserve_neutral(rec)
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
    if wu == 0 || hu == 0 || src.len() < wu * hu {
        return (w, h, src);
    }
    const BLOCK: usize = 32;
    match ori {
        Orientation::Normal | Orientation::Unknown => (w, h, src),
        Orientation::Rotate180 => {
            let mut dst = src;
            dst.reverse();
            (w, h, dst)
        }
        Orientation::HorizontalFlip => {
            let mut dst = vec![[0.0; 3]; src.len()];
            dst.par_chunks_mut(wu).enumerate().for_each(|(y, drow)| {
                let srow = &src[y * wu..(y + 1) * wu];
                for x in 0..wu {
                    drow[wu - 1 - x] = srow[x];
                }
            });
            (w, h, dst)
        }
        Orientation::VerticalFlip => {
            let mut dst = vec![[0.0; 3]; src.len()];
            dst.par_chunks_mut(wu).enumerate().for_each(|(y, drow)| {
                let srow = &src[(hu - 1 - y) * wu..(hu - y) * wu];
                drow.copy_from_slice(srow);
            });
            (w, h, dst)
        }
        Orientation::Rotate90 => {
            // dst dims: (hu, wu), dst[dx * hu + dy] where dx = src_x, dy = hu - 1 - src_y
            let mut dst = vec![[0.0; 3]; src.len()];
            dst.par_chunks_mut(BLOCK * hu).enumerate().for_each(|(bx, band)| {
                let x0 = bx * BLOCK;
                let x1 = (x0 + BLOCK).min(wu);
                let mut y0 = 0_usize;
                while y0 < hu {
                    let y1 = (y0 + BLOCK).min(hu);
                    for sy in y0..y1 {
                        let dy = hu - 1 - sy;
                        let srow = sy * wu;
                        for sx in x0..x1 {
                            band[(sx - x0) * hu + dy] = src[srow + sx];
                        }
                    }
                    y0 += BLOCK;
                }
            });
            (h, w, dst)
        }
        Orientation::Rotate270 => {
            // dst dims: (hu, wu), dst[(wu - 1 - src_x) * hu + src_y]
            let mut dst = vec![[0.0; 3]; src.len()];
            dst.par_chunks_mut(BLOCK * hu).enumerate().for_each(|(bx, band)| {
                let dx0 = bx * BLOCK;
                let dx1 = (dx0 + BLOCK).min(wu);
                let mut y0 = 0_usize;
                while y0 < hu {
                    let y1 = (y0 + BLOCK).min(hu);
                    for sy in y0..y1 {
                        let srow = sy * wu;
                        for dx in dx0..dx1 {
                            let sx = wu - 1 - dx;
                            band[(dx - dx0) * hu + sy] = src[srow + sx];
                        }
                    }
                    y0 += BLOCK;
                }
            });
            (h, w, dst)
        }
        Orientation::Transpose => {
            // dst dims: (hu, wu), dst[src_x * hu + src_y]
            let mut dst = vec![[0.0; 3]; src.len()];
            dst.par_chunks_mut(BLOCK * hu).enumerate().for_each(|(bx, band)| {
                let x0 = bx * BLOCK;
                let x1 = (x0 + BLOCK).min(wu);
                let mut y0 = 0_usize;
                while y0 < hu {
                    let y1 = (y0 + BLOCK).min(hu);
                    for sy in y0..y1 {
                        let srow = sy * wu;
                        for sx in x0..x1 {
                            band[(sx - x0) * hu + sy] = src[srow + sx];
                        }
                    }
                    y0 += BLOCK;
                }
            });
            (h, w, dst)
        }
        Orientation::Transverse => {
            // dst dims: (hu, wu), dst[(wu - 1 - src_x) * hu + (hu - 1 - src_y)]
            let mut dst = vec![[0.0; 3]; src.len()];
            dst.par_chunks_mut(BLOCK * hu).enumerate().for_each(|(bx, band)| {
                let dx0 = bx * BLOCK;
                let dx1 = (dx0 + BLOCK).min(wu);
                let mut y0 = 0_usize;
                while y0 < hu {
                    let y1 = (y0 + BLOCK).min(hu);
                    for sy in y0..y1 {
                        let dy = hu - 1 - sy;
                        let srow = sy * wu;
                        for dx in dx0..dx1 {
                            let sx = wu - 1 - dx;
                            band[(dx - dx0) * hu + dy] = src[srow + sx];
                        }
                    }
                    y0 += BLOCK;
                }
            });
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
#[allow(dead_code)]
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
    suppress_bayer_hot_pixels_capped(
        raw,
        width,
        height,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        black_level,
        white_level,
        f32::INFINITY,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn suppress_bayer_hot_pixels_capped(
    raw: &mut [f32],
    width: usize,
    height: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    black_level: f32,
    white_level: f32,
    max_v_rel: f32,
) -> usize {
    suppress_bayer_hot_pixels_with_hints(
        raw,
        width,
        height,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        black_level,
        white_level,
        max_v_rel,
        false,
        None,
    )
}

/// Round 189: Metadata-aware Bayer hot-pixel suppression.
/// - When hardware `OpcodeList1` bad-pixel map is present, relaxes heuristic thresholds to avoid
///   false positives on sharp 1-pixel highlights / stars.
/// - When `NoiseProfile` provides read-noise std `max_read_noise_std`, raises `min_spike_floor`
///   above `5.5 * sigma_read` so normal high-ISO read noise is never mistaken for hot pixels.
#[allow(clippy::too_many_arguments)]
pub(crate) fn suppress_bayer_hot_pixels_with_hints(
    raw: &mut [f32],
    width: usize,
    height: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    black_level: f32,
    white_level: f32,
    max_v_rel: f32,
    has_hw_bad_pixel_map: bool,
    max_read_noise_std: Option<f32>,
) -> usize {
    if width < 5 || height < 5 || crop_w < 5 || crop_h < 5 {
        return 0;
    }
    let dyn_range = (white_level - black_level).max(1.0);
    let base_floor = dyn_range * 0.0045;
    let min_spike_floor = match max_read_noise_std {
        Some(s) if s.is_finite() && s > 0.0 => base_floor.max(5.5 * s * dyn_range),
        _ => base_floor,
    };
    let additive_margin = dyn_range * if has_hw_bad_pixel_map { 0.0090 } else { 0.0060 };
    let ratio_thresh = if has_hw_bad_pixel_map { 2.20_f32 } else { 1.65_f32 };
    let inv_ratio = 1.0 / ratio_thresh;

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
                if v_rel <= additive_margin {
                    continue;
                }
                if v_rel >= max_v_rel {
                    // Optical point-light / filament peaks illuminate their immediate 1-px Bayer
                    // neighbors, whereas isolated 1-photosite hot pixels sit alone in a dark field.
                    let adj4_max = raw_ref[(y - 1) * width + x]
                        .max(raw_ref[(y + 1) * width + x])
                        .max(raw_ref[row + x - 1])
                        .max(raw_ref[row + x + 1]);
                    let adj4_rel = (adj4_max - black_level).max(0.0);
                    if adj4_rel >= dyn_range * 0.35 || adj4_rel >= v_rel * 0.12 {
                        continue;
                    }
                }
                let n0 = raw_ref[row_u + x - 2];
                let n1 = raw_ref[row_u + x];
                let n2 = raw_ref[row_u + x + 2];
                let n3 = raw_ref[row + x - 2];
                let n4 = raw_ref[row + x + 2];
                let n5 = raw_ref[row_d + x - 2];
                let n6 = raw_ref[row_d + x];
                let n7 = raw_ref[row_d + x + 2];
                // Exact short-circuit: if >= 2 same-CFA neighbors meet the lower bound req_nb,
                // then second_rel * ratio_thresh + additive_margin >= v_rel and sorting is skipped.
                let req_nb = black_level + (v_rel - additive_margin) * inv_ratio + 1e-6;
                let ge_cnt = (n0 >= req_nb) as u32
                    + (n1 >= req_nb) as u32
                    + (n2 >= req_nb) as u32
                    + (n3 >= req_nb) as u32
                    + (n4 >= req_nb) as u32
                    + (n5 >= req_nb) as u32
                    + (n6 >= req_nb) as u32
                    + (n7 >= req_nb) as u32;
                if ge_cnt >= 2 {
                    continue;
                }
                let mut nb = [n0, n1, n2, n3, n4, n5, n6, n7];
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
                if v_rel >= max_v_rel && max_rel >= dyn_range * 0.45 {
                    continue;
                }
                // Round 118: Optical-PSF continuity guard at ALL brightness levels (not just >= 0.85).
                // Real optical thin text strokes & diagonal edges illuminate >= 2 immediate 1-px
                // Bayer neighbors above the local background, whereas isolated 1-px or paired 2-px
                // sensor hot-pixel defects have <= 1 elevated immediate 1-px neighbor.
                let mut adj4 = [
                    raw_ref[(y - 1) * width + x],
                    raw_ref[(y + 1) * width + x],
                    raw_ref[row + x - 1],
                    raw_ref[row + x + 1],
                ];
                adj4.sort_by(|a, b| a.total_cmp(b));
                let adj4_second_rel = (adj4[2] - black_level).max(0.0);
                if adj4_second_rel >= v_rel * 0.22
                    && adj4_second_rel > med_rel * 1.55 + additive_margin
                {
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


/// Full-image linear Bayer SNR estimate used for Round 204 SNR-driven auto 1/4 (2x2) pixel binning.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RawSnrEstimate {
    pub ok: bool,
    pub is_raw: bool,
    pub width: u32,
    pub height: u32,
    /// Full-image linear SNR in dB (`20 * log10(signal_median / noise_std)`).
    pub snr_db: f32,
    pub signal_median: f32,
    pub noise_std: f32,
    pub used_noise_profile: bool,
    pub sample_count: usize,
}

impl RawSnrEstimate {
    pub fn not_raw() -> Self {
        Self {
            ok: false,
            is_raw: false,
            width: 0,
            height: 0,
            snr_db: 99.0,
            signal_median: 0.0,
            noise_std: 0.0,
            used_noise_profile: false,
            sample_count: 0,
        }
    }
}

/// Computes full-image linear SNR (dB) on a normalized Bayer buffer (`0.0 = black`, `1.0 = white`)
/// using same-channel 2x2 diagonal Laplacian residuals `|(a + d) - (b + c)| * 0.5` across a
/// 64x64 strided grid.
/// Round 205: Using a 2x2 same-channel quad cancels linear intensity gradients identically and
/// never mixes different color channels (e.g. R vs B) even if CFA phase varies.
/// When `noise_profile = Some((s_coeff, o_coeff))` is provided (DNG `0xC761`), guards empirical
/// noise against high-frequency texture leakage.
/// Returns `(snr_db, signal_median, noise_std, sample_count)`.
pub fn estimate_bayer_snr_from_linear_slice(
    bayer: &[f32],
    w: usize,
    h: usize,
    g_diag_00_11: bool,
    noise_profile: Option<(f64, f64)>,
) -> (f32, f32, f32, usize) {
    let sw = w / 2;
    let sh = h / 2;
    if sw < 6 || sh < 6 || bayer.len() < w * h {
        return (99.0, 0.0, 0.0, 0);
    }
    let step_y = ((sh - 1) / 64).max(1);
    let step_x = ((sw - 1) / 64).max(1);
    let mut signals: Vec<f32> = Vec::with_capacity(8192);
    let mut diffs: Vec<f32> = Vec::with_capacity(8192);

    let offsets: [(usize, usize); 2] = if g_diag_00_11 {
        [(0, 0), (1, 1)]
    } else {
        [(1, 0), (0, 1)]
    };

    let mut py = 0;
    while py + 1 < sh {
        let y0 = py * 2;
        let y1 = (py + 1) * 2;
        let mut px = 0;
        while px + 1 < sw {
            let x0 = px * 2;
            let x1 = (px + 1) * 2;
            for &(ox, oy) in &offsets {
                let a = bayer[(y0 + oy) * w + (x0 + ox)];
                let b = bayer[(y0 + oy) * w + (x1 + ox)];
                let c = bayer[(y1 + oy) * w + (x0 + ox)];
                let d = bayer[(y1 + oy) * w + (x1 + ox)];
                if a.is_finite()
                    && b.is_finite()
                    && c.is_finite()
                    && d.is_finite()
                    && a < 0.92
                    && b < 0.92
                    && c < 0.92
                    && d < 0.92
                {
                    let m = 0.25 * (a + b + c + d);
                    if m > -0.02 {
                        signals.push(m.max(0.0));
                        // For i.i.d. N(0, sigma^2), Var(0.5 * ((a + d) - (b + c))) = sigma^2.
                        diffs.push(((a + d) - (b + c)).abs() * 0.5);
                    }
                }
            }
            px += step_x;
        }
        py += step_y;
    }

    let sample_count = signals.len();
    if sample_count < 16 {
        return (99.0, 0.0, 0.0, sample_count);
    }
    signals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    diffs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let signal_median = signals[sample_count / 2].max(1e-4);
    let q45 = diffs[((sample_count as f32 * 0.45) as usize).min(sample_count - 1)];
    // For N(0, sigma^2), |X| 45th percentile is ~0.5978 * sigma.
    let sigma_emp = (q45 / 0.5978).clamp(1e-5, 0.5);

    let noise_std = if let Some((s_coeff, o_coeff)) = noise_profile {
        let var_np = (s_coeff as f32 * signal_median + o_coeff as f32).max(1e-10);
        let sigma_np = var_np.sqrt();
        sigma_emp.min(sigma_np * 1.35).max(sigma_np * 0.35)
    } else {
        sigma_emp
    };

    let ratio = (signal_median / noise_std.max(1e-6)).max(1e-6);
    let snr_db = 20.0 * ratio.log10();
    (snr_db, signal_median, noise_std, sample_count)
}

/// Estimates full-image linear Bayer SNR directly from a RAW/DNG file.
/// Uses an ultra-fast seek-only 64-row-pair path on contiguous uncompressed DNGs (all Android
/// Camera2 DNGs and merged HDR DNGs), falling back to `rawler::decode_file` for compressed RAWs.
pub fn estimate_raw_snr_from_file(path: &Path) -> Result<RawSnrEstimate, String> {
    if !is_raw_extension(path) {
        return Ok(RawSnrEstimate::not_raw());
    }
    let dng_cam_meta = crate::dng_opcodes::parse_dng_camera_metadata_from_path(path);
    let noise_profile = dng_cam_meta.mean_noise_profile();

    // Fast seek-only path for contiguous uncompressed strip DNGs (avoids loading 24-96MB into RAM).
    if let Some(meta) = crate::hdr_merge::probe_uncompressed_dng_meta(path) {
        if let Some(cfa_pat) = meta.cfa_pattern {
            let g_diag_00_11 = matches!(cfa_pat, [1, 0, 2, 1] | [1, 2, 0, 1]);
            let is_bayer = g_diag_00_11 || matches!(cfa_pat, [0, 1, 1, 2] | [2, 1, 1, 0]);
            if is_bayer {
                if let crate::hdr_merge::FastDngStorage::Strips {
                    ref offsets,
                    ref byte_counts,
                } = meta.storage
                {
                    let is_contiguous = offsets.len() == 1
                        || offsets
                            .windows(2)
                            .zip(byte_counts.iter())
                            .all(|(o, &len)| o[0] + len == o[1]);
                    if is_contiguous && !offsets.is_empty() {
                        let w_full = meta.width;
                        let h_full = meta.height;
                        let is_f32_norm = meta.is_float32;
                        let hdr_fmt_opt = crate::hdr_merge::read_pm_hdr_format(path);
                        let is_f16_legacy = !is_f32_norm
                            && (meta.is_float16
                                || matches!(
                                    hdr_fmt_opt,
                                    Some((_, crate::hdr_merge::PmHdrFormat::Float16Raw))
                                ));
                        let post_hdr_gain = if let Some((hdr_stops, _)) = hdr_fmt_opt {
                            if hdr_stops > 1e-4 {
                                2.0_f32.powf(hdr_stops)
                            } else {
                                1.0
                            }
                        } else {
                            1.0
                        };
                        let eff_black = if is_f32_norm || is_f16_legacy {
                            [0.0_f32; 4]
                        } else {
                            meta.black
                        };
                        let eff_white = if is_f32_norm {
                            [1.0_f32; 4]
                        } else if is_f16_legacy {
                            [post_hdr_gain; 4]
                        } else {
                            meta.white
                        };
                        let (g1_idx, g2_idx) = if g_diag_00_11 { (0, 3) } else { (1, 2) };
                        let inv1 = 1.0 / (eff_white[g1_idx] - eff_black[g1_idx]).max(1e-6);
                        let inv2 = 1.0 / (eff_white[g2_idx] - eff_black[g2_idx]).max(1e-6);
                        let b1 = eff_black[g1_idx];
                        let b2 = eff_black[g2_idx];

                        let bytes_per_px = if is_f32_norm { 4_usize } else { 2_usize };
                        let row_bytes = w_full * bytes_per_px;
                        let base_off = offsets[0];
                        let sw = w_full / 2;
                        let sh = h_full / 2;
                        if sw >= 6 && sh >= 6 {
                            if let Ok(mut file) = File::open(path) {
                                let step_y = ((sh - 1) / 64).max(1);
                                let step_x = ((sw - 1) / 64).max(1);
                                let mut row_quad = vec![0u8; row_bytes * 4];
                                let mut signals: Vec<f32> = Vec::with_capacity(8192);
                                let mut diffs: Vec<f32> = Vec::with_capacity(8192);
                                let le = meta.little_endian;
                                let mut io_ok = true;

                                let mut py = 0;
                                while py + 1 < sh {
                                    let y0 = py * 2;
                                    let byte_off = base_off + (y0 * row_bytes) as u64;
                                    if file.seek(SeekFrom::Start(byte_off)).is_err()
                                        || file.read_exact(&mut row_quad).is_err()
                                    {
                                        io_ok = false;
                                        break;
                                    }
                                    let read_px = |off: usize| -> f32 {
                                        if is_f32_norm {
                                            if le {
                                                f32::from_le_bytes([
                                                    row_quad[off],
                                                    row_quad[off + 1],
                                                    row_quad[off + 2],
                                                    row_quad[off + 3],
                                                ])
                                            } else {
                                                f32::from_be_bytes([
                                                    row_quad[off],
                                                    row_quad[off + 1],
                                                    row_quad[off + 2],
                                                    row_quad[off + 3],
                                                ])
                                            }
                                        } else {
                                            let bits = if le {
                                                u16::from_le_bytes([row_quad[off], row_quad[off + 1]])
                                            } else {
                                                u16::from_be_bytes([row_quad[off], row_quad[off + 1]])
                                            };
                                            if is_f16_legacy {
                                                crate::hdr_merge::f16_bits_to_f32(bits)
                                            } else {
                                                bits as f32
                                            }
                                        }
                                    };
                                    let (o1x, o1y, o2x, o2y) = if g_diag_00_11 {
                                        (0_usize, 0_usize, 1_usize, 1_usize)
                                    } else {
                                        (1_usize, 0_usize, 0_usize, 1_usize)
                                    };
                                    let mut px = 0;
                                    while px + 1 < sw {
                                        let x0 = px * 2;
                                        let x1 = (px + 1) * 2;
                                        for &(ox, oy, b_ch, inv_ch) in &[
                                            (o1x, o1y, b1, inv1),
                                            (o2x, o2y, b2, inv2),
                                        ] {
                                            let r0 = oy * row_bytes;
                                            let r2 = (oy + 2) * row_bytes;
                                            let c0 = (x0 + ox) * bytes_per_px;
                                            let c1 = (x1 + ox) * bytes_per_px;
                                            let a = (read_px(r0 + c0) - b_ch) * inv_ch;
                                            let b = (read_px(r0 + c1) - b_ch) * inv_ch;
                                            let c = (read_px(r2 + c0) - b_ch) * inv_ch;
                                            let d = (read_px(r2 + c1) - b_ch) * inv_ch;
                                            if a.is_finite()
                                                && b.is_finite()
                                                && c.is_finite()
                                                && d.is_finite()
                                                && a < 0.92
                                                && b < 0.92
                                                && c < 0.92
                                                && d < 0.92
                                            {
                                                let m = 0.25 * (a + b + c + d);
                                                if m > -0.02 {
                                                    signals.push(m.max(0.0));
                                                    diffs.push(((a + d) - (b + c)).abs() * 0.5);
                                                }
                                            }
                                        }
                                        px += step_x;
                                    }
                                    py += step_y;
                                }

                                if io_ok && signals.len() >= 16 {
                                    signals.sort_by(|a, b| {
                                        a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
                                    });
                                    diffs.sort_by(|a, b| {
                                        a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
                                    });
                                    let n = signals.len();
                                    let signal_median = signals[n / 2].max(1e-4);
                                    let q45 = diffs[((n as f32 * 0.45) as usize).min(n - 1)];
                                    let sigma_emp = (q45 / 0.5978).clamp(1e-5, 0.5);
                                    // For merged HDR DNGs, single-frame NoiseProfile overstates post-merge noise.
                                    let is_merged_hdr =
                                        hdr_fmt_opt.is_some() || is_f32_norm || is_f16_legacy;
                                    let eff_np = if is_merged_hdr { None } else { noise_profile };
                                    let noise_std = if let Some((s_coeff, o_coeff)) = eff_np {
                                        let var_np = (s_coeff as f32 * signal_median
                                            + o_coeff as f32)
                                            .max(1e-10);
                                        let sigma_np = var_np.sqrt();
                                        sigma_emp.min(sigma_np * 1.35).max(sigma_np * 0.35)
                                    } else {
                                        sigma_emp
                                    };
                                    let ratio = (signal_median / noise_std.max(1e-6)).max(1e-6);
                                    return Ok(RawSnrEstimate {
                                        ok: true,
                                        is_raw: true,
                                        width: w_full as u32,
                                        height: h_full as u32,
                                        snr_db: 20.0 * ratio.log10(),
                                        signal_median,
                                        noise_std,
                                        used_noise_profile: eff_np.is_some(),
                                        sample_count: n,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Fallback path: compressed DNG or non-DNG RAW via rawler
    let raw = rawler::decode_file(path).map_err(|e| e.to_string())?;
    let w = raw.width;
    let h = raw.height;
    let cfa = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(cfg) => &cfg.cfa,
        _ => {
            return Ok(RawSnrEstimate {
                ok: false,
                is_raw: true,
                width: w as u32,
                height: h as u32,
                snr_db: 99.0,
                signal_median: 0.0,
                noise_std: 0.0,
                used_noise_profile: false,
                sample_count: 0,
            });
        }
    };
    if cfa.width != 2 || cfa.height != 2 || raw.cpp != 1 {
        return Ok(RawSnrEstimate {
            ok: false,
            is_raw: true,
            width: w as u32,
            height: h as u32,
            snr_db: 99.0,
            signal_median: 0.0,
            noise_std: 0.0,
            used_noise_profile: false,
            sample_count: 0,
        });
    }
    let g_diag_00_11 = cfa.color_at(0, 0) == 1 && cfa.color_at(1, 1) == 1;
    let black_vals = raw.blacklevel.levels;
    let white_vals = raw.whitelevel.0;
    let b_at = |i: usize| -> f32 {
        if black_vals.is_empty() {
            0.0
        } else {
            black_vals[i % black_vals.len()].as_f32()
        }
    };
    let w_at = |i: usize| -> f32 {
        if white_vals.is_empty() {
            65535.0
        } else {
            white_vals[i % white_vals.len()] as f32
        }
    };
    let (g1_idx, g2_idx) = if g_diag_00_11 { (0, 3) } else { (1, 2) };
    let b1 = b_at(g1_idx);
    let b2 = b_at(g2_idx);
    let inv1 = 1.0 / (w_at(g1_idx) - b1).max(1.0);
    let inv2 = 1.0 / (w_at(g2_idx) - b2).max(1.0);

    let sw = w / 2;
    let sh = h / 2;
    let step_y = (sh / 64).max(1);
    let step_x = (sw / 64).max(1);
    let mut signals: Vec<f32> = Vec::with_capacity(4096);
    let mut diffs: Vec<f32> = Vec::with_capacity(4096);
    let mut py = 0;
    while py < sh {
        let y0 = py * 2;
        let y1 = y0 + 1;
        let mut px = 0;
        while px < sw {
            let x0 = px * 2;
            let x1 = x0 + 1;
            let (i1, i2) = if g_diag_00_11 {
                (y0 * w + x0, y1 * w + x1)
            } else {
                (y0 * w + x1, y1 * w + x0)
            };
            let (raw1, raw2) = match &raw.data {
                RawImageData::Integer(v) => (v[i1] as f32, v[i2] as f32),
                RawImageData::Float(v) => (v[i1], v[i2]),
            };
            let g1 = (raw1 - b1) * inv1;
            let g2 = (raw2 - b2) * inv2;
            if g1.is_finite() && g2.is_finite() && g1 < 0.92 && g2 < 0.92 {
                let m = 0.5 * (g1 + g2);
                if m > -0.02 {
                    signals.push(m.max(0.0));
                    diffs.push((g1 - g2).abs() * std::f32::consts::FRAC_1_SQRT_2);
                }
            }
            px += step_x;
        }
        py += step_y;
    }
    let n = signals.len();
    if n < 16 {
        return Ok(RawSnrEstimate {
            ok: false,
            is_raw: true,
            width: w as u32,
            height: h as u32,
            snr_db: 99.0,
            signal_median: 0.0,
            noise_std: 0.0,
            used_noise_profile: false,
            sample_count: n,
        });
    }
    signals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    diffs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let signal_median = signals[n / 2].max(1e-4);
    let q45 = diffs[((n as f32 * 0.45) as usize).min(n - 1)];
    let sigma_emp = (q45 / 0.5978).clamp(1e-5, 0.5);
    let noise_std = if let Some((s_coeff, o_coeff)) = noise_profile {
        let var_np = (s_coeff as f32 * signal_median + o_coeff as f32).max(1e-10);
        let sigma_np = var_np.sqrt();
        sigma_emp.min(sigma_np * 1.35).max(sigma_np * 0.35)
    } else {
        sigma_emp
    };
    let ratio = (signal_median / noise_std.max(1e-6)).max(1e-6);
    Ok(RawSnrEstimate {
        ok: true,
        is_raw: true,
        width: w as u32,
        height: h as u32,
        snr_db: 20.0 * ratio.log10(),
        signal_median,
        noise_std,
        used_noise_profile: noise_profile.is_some(),
        sample_count: n,
    })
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
    fn round109_single_frame_demosaic_has_no_pink_highlight_rim_and_preserves_vivid_red() {
        let w = 48usize;
        let h = 48usize;
        let cfa = rawler::CFA::new("RGGB");
        let wb = [2.20_f32, 1.0, 1.85, 1.0];
        let identity = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        // Test both exact 1.0 saturation and early 0.94 physical sensor saturation
        for &sensor_clip in &[1.0_f32, 0.94_f32] {
            let mut raw = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let dx = x as f32 - 24.0;
                    let dy = y as f32 - 24.0;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let ch = cfa.color_at(y, x).min(2);
                    // Neutral white specular spot (true brightness 2.2) over neutral 0.25 background
                    let luma = if dist < 8.0 {
                        2.2
                    } else if dist < 11.0 {
                        let t = (11.0 - dist) / 3.0;
                        0.25 + (2.2 - 0.25) * t
                    } else {
                        0.25
                    };
                    raw[y * w + x] = (luma / wb[ch]).min(sensor_clip);
                }
            }
            let (_mw, _mh, mhc_rgb) = demosaic_bayer_malvar_he_cutler(
                &raw, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity,
            );
            let mut max_magenta_mhc = 0.0_f32;
            for y in 6..(h - 6) {
                for x in 6..(w - 6) {
                    let p = mhc_rgb[y * w + x];
                    let mag = 0.5 * (p[0] + p[2]) - p[1];
                    if mag > max_magenta_mhc {
                        max_magenta_mhc = mag;
                    }
                }
            }
            assert!(
                max_magenta_mhc < 0.06,
                "Malvar-He-Cutler single-frame highlight rim must have no pink halo (clip={sensor_clip}), got max magenta excess={max_magenta_mhc:.4}"
            );

            let (bw, bh, bin_rgb) = demosaic_bayer_binned_robust(
                &raw, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity, 2,
            );
            let mut max_magenta_bin = 0.0_f32;
            for y in 2..(bh as usize - 2) {
                for x in 2..(bw as usize - 2) {
                    let p = bin_rgb[y * bw as usize + x];
                    let mag = 0.5 * (p[0] + p[2]) - p[1];
                    if mag > max_magenta_bin {
                        max_magenta_bin = mag;
                    }
                }
            }
            assert!(
                max_magenta_bin < 0.08,
                "Binned robust single-frame highlight rim must have no pink halo (clip={sensor_clip}), got max magenta excess={max_magenta_bin:.4}"
            );
        }

        // Verify unclipped vivid red taillight (raw_R = 0.78, raw_G = 0.06, raw_B = 0.02) stays untouched
        let mut raw_red = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let ch = cfa.color_at(y, x).min(2);
                raw_red[y * w + x] = match ch {
                    0 => 0.78,
                    1 => 0.06,
                    _ => 0.02,
                };
            }
        }
        let (_rw, _rh, red_rgb) = demosaic_bayer_malvar_he_cutler(
            &raw_red, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity,
        );
        let c = red_rgb[24 * w + 24];
        assert!(
            (c[0] - 0.78 * 2.20).abs() < 0.02 && c[1] < 0.08,
            "unclipped vivid red must stay untouched, got {c:?}"
        );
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

    #[test]
    fn round78_pixel_binning_dark_zero_mean_noise_no_purple_cast() {
        let w = 64_usize;
        let h = 64_usize;
        let cfa = rawler::CFA::new("RGGB");
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let wb = [2.10_f32, 1.0, 1.85, 1.0];
        let cam_to_rec2020 = [
            [1.0_f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        // Extremely dim neutral shadow background (~0.0005 linear) with symmetric bipolar Gaussian read noise.
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next_gauss = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u1 = ((seed >> 33) as f32 / (u32::MAX as f32)).clamp(1e-5, 0.9999);
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u2 = (seed >> 33) as f32 / (u32::MAX as f32);
            (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
        };

        let mut raw_f32 = vec![0.0_f32; w * h];
        let span = white[0] - black[0];
        for y in 0..h {
            for x in 0..w {
                let c = cfa.color_at(y, x).min(2);
                let neutral = 0.0005_f32;
                let base_dn = black[0] + (neutral / wb[c]) * span;
                // Unclamped bipolar DN noise crossing black level
                raw_f32[y * w + x] = base_dn + next_gauss() * 14.0;
            }
        }

        let (bw, bh, binned) = demosaic_bayer_binned_robust(
            &raw_f32, w, h, 0, 0, w, h, &cfa, black, white, wb, &cam_to_rec2020, 2,
        );
        assert_eq!((bw, bh), (32, 32));

        let mut sum_r = 0.0_f32;
        let mut sum_g = 0.0_f32;
        let mut sum_b = 0.0_f32;
        let mut sum_chroma_err_sq = 0.0_f32;
        let mut cnt = 0_usize;
        for y in 4..(bh as usize - 4) {
            for x in 4..(bw as usize - 4) {
                let p = binned[y * (bw as usize) + x];
                sum_r += p[0];
                sum_g += p[1];
                sum_b += p[2];
                let rg = p[0] - p[1];
                let bg = p[2] - p[1];
                sum_chroma_err_sq += rg * rg + bg * bg;
                cnt += 1;
            }
        }
        let inv = 1.0 / (cnt as f32);
        let mean_r = sum_r * inv;
        let mean_g = sum_g * inv;
        let mean_b = sum_b * inv;
        let rms_chroma = (sum_chroma_err_sq * inv).sqrt();

        // Must stay essentially neutral with zero purple/magenta shadow shift
        assert!(
            (mean_r - mean_g).abs() < 0.0025 && (mean_b - mean_g).abs() < 0.0025,
            "shadow mean chroma shifted (purple cast bug): mean RGB = [{mean_r:.5}, {mean_g:.5}, {mean_b:.5}]"
        );
        assert!(
            rms_chroma < 0.006,
            "binned shadow chroma noise not sufficiently suppressed: rms_chroma={rms_chroma:.5}"
        );
    }

    #[test]
    fn round79_pixel_binning_preserves_sharp_color_edge_and_nonraw_chroma() {
        let w = 64_usize;
        let h = 64_usize;
        // Left half bright red, right half bright blue
        let mut img = vec![[0.0_f32; 3]; w * h];
        for y in 0..h {
            for x in 0..w {
                img[y * w + x] = if x < 32 { [0.80, 0.02, 0.02] } else { [0.02, 0.02, 0.80] };
            }
        }
        let (ow, oh, binned) = bin_linear_rec2020_robust(&img, w as u32, h as u32, 2);
        assert_eq!((ow, oh), (32, 32));
        let left = binned[16 * 32 + 12];
        let right = binned[16 * 32 + 20];
        assert!(left[0] > 0.75 && left[2] < 0.05, "left red bleached or polluted: {left:?}");
        assert!(right[2] > 0.75 && right[0] < 0.05, "right blue bleached or polluted: {right:?}");

        // Strided proxy check on synthetic neutral raw block
        let raw_ints: Vec<u16> = (0..128 * 128).map(|idx| {
            let y = idx / 128;
            let x = idx % 128;
            let cfa = rawler::CFA::new("RGGB");
            let c = cfa.color_at(y, x).min(2);
            let wb = [2.0_f32, 1.0, 1.5, 1.0];
            (64.0 + (0.20 / wb[c]) * (4095.0 - 64.0)).round() as u16
        }).collect();
        let raw_data = RawImageData::Integer(raw_ints);
        let cfa = rawler::CFA::new("RGGB");
        let id_mat = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (pw, ph, proxy) = decode_bayer_strided_box_proxy(
            &raw_data, 128, 128, 0, 0, 128, 128, &cfa,
            [64.0; 4], [4095.0; 4], [2.0, 1.0, 1.5, 1.0], &id_mat, 32,
        );
        assert_eq!(pw.max(ph), 64); // inter_long clamps min 16, scale 0.5 -> 64
        let mid = proxy[(ph as usize / 2) * (pw as usize) + (pw as usize / 2)];
        assert!(
            (mid[0] - 0.20).abs() < 0.01 && (mid[1] - 0.20).abs() < 0.01 && (mid[2] - 0.20).abs() < 0.01,
            "strided proxy color inaccuracy: {mid:?}"
        );
    }

    #[test]
    fn round85_pixel_binning_preserves_dark_green_saturation_and_hue_while_denoising() {
        let w = 128_usize;
        let h = 128_usize;
        let cfa = rawler::CFA::new("RGGB");
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let wb = [2.15_f32, 1.0, 1.75, 1.0];
        let cam_to_rec2020 = [
            [1.0_f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let span = white[0] - black[0];

        let mut seed = 0x517C_C1B7_2722_0A95_u64;
        let mut next_gauss = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u1 = ((seed >> 33) as f32 / (u32::MAX as f32)).clamp(1e-5, 0.9999);
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u2 = (seed >> 33) as f32 / (u32::MAX as f32);
            (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
        };

        // Ground truth:
        // Left half: textured dark green foliage [0.015, 0.048, 0.011] with +/-30% leaf micro-luma
        // Right half: dark neutral shadow [0.002, 0.002, 0.002]
        let true_green = [0.015_f32, 0.048, 0.011];
        let mut raw_f32 = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = cfa.color_at(y, x).min(2);
                let rgb = if x < w / 2 {
                    let tex = 1.0
                        + 0.25 * ((x as f32 * 0.45).sin() * (y as f32 * 0.41).cos())
                        + 0.12 * (((x + y) as f32 * 0.72).sin());
                    [true_green[0] * tex, true_green[1] * tex, true_green[2] * tex]
                } else {
                    [0.002, 0.002, 0.002]
                };
                let base_dn = black[0] + (rgb[c] / wb[c]) * span;
                // Significant high-ISO shadow read + shot noise
                raw_f32[y * w + x] = base_dn + next_gauss() * 14.0;
            }
        }

        let (fw, fh, full_demosaic) = demosaic_bayer_malvar_he_cutler(
            &raw_f32, w, h, 0, 0, w, h, &cfa, black, white, wb, &cam_to_rec2020,
        );
        let (bw, bh, binned) = demosaic_bayer_binned_robust(
            &raw_f32, w, h, 0, 0, w, h, &cfa, black, white, wb, &cam_to_rec2020, 2,
        );
        assert_eq!((fw, fh), (w as u32, h as u32));
        assert_eq!((bw, bh), ((w / 2) as u32, (h / 2) as u32));

        // Measure dark-green mean color & chroma noise on interior of left half
        let mut sum_g = [0.0_f32; 3];
        let mut cnt_g = 0_usize;
        for y in 6..(bh as usize - 6) {
            for x in 6..(bw as usize / 2 - 4) {
                let p = binned[y * bw as usize + x];
                sum_g[0] += p[0];
                sum_g[1] += p[1];
                sum_g[2] += p[2];
                cnt_g += 1;
            }
        }
        let mg = [
            sum_g[0] / cnt_g as f32,
            sum_g[1] / cnt_g as f32,
            sum_g[2] / cnt_g as f32,
        ];
        // True chroma vector (r - g, b - g) normalized by luminance
        let true_y = 0.26270021 * true_green[0] + 0.67799807 * true_green[1] + 0.05930172 * true_green[2];
        let bin_y = 0.26270021 * mg[0] + 0.67799807 * mg[1] + 0.05930172 * mg[2];
        let t_cr = (true_green[0] - true_y) / true_y;
        let t_cb = (true_green[2] - true_y) / true_y;
        let b_cr = (mg[0] - bin_y) / bin_y.max(1e-6);
        let b_cb = (mg[2] - bin_y) / bin_y.max(1e-6);
        let true_sat = (t_cr * t_cr + t_cb * t_cb).sqrt();
        let bin_sat = (b_cr * b_cr + b_cb * b_cb).sqrt();
        let sat_ratio = bin_sat / true_sat.max(1e-6);
        let cos_hue = ((t_cr * b_cr + t_cb * b_cb) / (true_sat * bin_sat).max(1e-6)).clamp(-1.0, 1.0);
        let hue_err_deg = cos_hue.acos().to_degrees();

        assert!(
            sat_ratio >= 0.88 && sat_ratio <= 1.12,
            "dark green saturation collapsed or overshot (grey wash bug!): sat_ratio={sat_ratio:.3}, mg={mg:?}, true={true_green:?}"
        );
        assert!(
            hue_err_deg < 4.5,
            "dark green hue shifted excessively: hue_err={hue_err_deg:.2} deg, mg={mg:?}"
        );

        // Compare chroma noise std vs unbinned full demosaic on dark green region
        let chroma_var = |buf: &[[f32; 3]], width: usize, x0: usize, x1: usize, y0: usize, y1: usize| -> f32 {
            let mut m_rg = 0.0_f32;
            let mut m_bg = 0.0_f32;
            let mut n = 0_usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = buf[y * width + x];
                    m_rg += p[0] - p[1];
                    m_bg += p[2] - p[1];
                    n += 1;
                }
            }
            m_rg /= n as f32;
            m_bg /= n as f32;
            let mut acc = 0.0_f32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = buf[y * width + x];
                    let dr = (p[0] - p[1]) - m_rg;
                    let db = (p[2] - p[1]) - m_bg;
                    acc += dr * dr + db * db;
                }
            }
            (acc / n as f32).sqrt()
        };
        let full_c_std = chroma_var(&full_demosaic, w, 12, w / 2 - 8, 12, h - 12);
        let bin_c_std = chroma_var(&binned, bw as usize, 6, bw as usize / 2 - 4, 6, bh as usize - 6);
        assert!(
            bin_c_std < full_c_std * 0.55,
            "pixel binning did not suppress chroma noise effectively: full={full_c_std:.5}, binned={bin_c_std:.5}"
        );

        // Right half dark neutral must remain neutral (no purple cast)
        let mut sum_n = [0.0_f32; 3];
        let mut cnt_n = 0_usize;
        for y in 6..(bh as usize - 6) {
            for x in (bw as usize / 2 + 4)..(bw as usize - 6) {
                let p = binned[y * bw as usize + x];
                sum_n[0] += p[0];
                sum_n[1] += p[1];
                sum_n[2] += p[2];
                cnt_n += 1;
            }
        }
        let mn = [
            sum_n[0] / cnt_n as f32,
            sum_n[1] / cnt_n as f32,
            sum_n[2] / cnt_n as f32,
        ];
        assert!(
            (mn[0] - mn[1]).abs() < 0.0025 && (mn[2] - mn[1]).abs() < 0.0025,
            "dark neutral patch acquired color cast: {mn:?}"
        );
    }

    #[test]
    fn round85_fast_hot_pixel_suppression_matches_reference_bit_for_bit() {
        let w = 64_usize;
        let h = 64_usize;
        let black = 64.0_f32;
        let white = 4095.0_f32;
        let mut seed = 0xDEAD_BEEF_1234_5678_u64;
        let mut raw_fast = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u = (seed >> 33) as f32 / (u32::MAX as f32);
                let mut v = black + 120.0 + (x as f32 * 6.0) + (y as f32 * 4.0) + (u - 0.5) * 40.0;
                // Inject isolated hot pixels & a paired hot pixel
                if (x == 15 && y == 17) || (x == 41 && y == 29) || (x == 30 && y == 50) {
                    v = 3600.0;
                }
                if (x == 22 && y == 22) || (x == 24 && y == 22) {
                    v = 2800.0;
                }
                raw_fast[y * w + x] = v;
            }
        }
        let mut raw_ref = raw_fast.clone();

        // Exact pre-short-circuit reference implementation (full 8-neighbor sort on every pixel)
        let dyn_range = (white - black).max(1.0);
        let min_spike_floor = dyn_range * 0.0045;
        let additive_margin = dyn_range * 0.0060;
        let ratio_thresh = 1.65_f32;
        let mut ref_patches = Vec::new();
        for y in 2..(h - 2) {
            for x in 2..(w - 2) {
                let v = raw_ref[y * w + x];
                let v_rel = v - black;
                if v_rel <= additive_margin {
                    continue;
                }
                let mut nb = [
                    raw_ref[(y - 2) * w + x - 2],
                    raw_ref[(y - 2) * w + x],
                    raw_ref[(y - 2) * w + x + 2],
                    raw_ref[y * w + x - 2],
                    raw_ref[y * w + x + 2],
                    raw_ref[(y + 2) * w + x - 2],
                    raw_ref[(y + 2) * w + x],
                    raw_ref[(y + 2) * w + x + 2],
                ];
                nb.sort_by(|a, b| a.total_cmp(b));
                let nb_max = nb[7];
                let nb_second_max = nb[6];
                let nb_med = 0.5 * (nb[3] + nb[4]);
                let max_rel = (nb_max - black).max(0.0);
                let second_rel = (nb_second_max - black).max(0.0);
                let med_rel = (nb_med - black).max(0.0);
                let robust_spread = (nb[6] - nb[1]).max(0.0);
                if v_rel >= dyn_range * 0.85 && max_rel >= v_rel * 0.55 {
                    continue;
                }
                if v_rel > second_rel * ratio_thresh + additive_margin
                    && v_rel > med_rel * 1.95 + robust_spread * 1.25 + min_spike_floor
                {
                    ref_patches.push((y * w + x, nb_med));
                }
            }
        }
        for (idx, val) in &ref_patches {
            raw_ref[*idx] = *val;
        }

        let fixed_fast = suppress_bayer_hot_pixels(&mut raw_fast, w, h, 0, 0, w, h, black, white);
        assert_eq!(fixed_fast, ref_patches.len(), "hot-pixel count diverged from reference");
        assert!(fixed_fast >= 3, "expected injected isolated hot pixels to be caught");
        for i in 0..(w * h) {
            assert_eq!(
                raw_fast[i].to_bits(),
                raw_ref[i].to_bits(),
                "fast short-circuit diverged from reference at pixel {i}: fast={} ref={}",
                raw_fast[i],
                raw_ref[i]
            );
        }
    }

    #[test]
    fn round91_apply_orientation_pub_parallel_all_8_orientations() {
        let w = 73_u32;
        let h = 51_u32;
        let wu = w as usize;
        let hu = h as usize;
        let src: Vec<[f32; 3]> = (0..(wu * hu))
            .map(|i| {
                let x = (i % wu) as f32;
                let y = (i / wu) as f32;
                [x / 100.0, y / 100.0, (x * 3.0 + y) / 1000.0]
            })
            .collect();

        let ref_orient = |ori: Orientation| -> (u32, u32, Vec<[f32; 3]>) {
            match ori {
                Orientation::Normal | Orientation::Unknown => (w, h, src.clone()),
                Orientation::Rotate180 => {
                    let mut d = src.clone();
                    d.reverse();
                    (w, h, d)
                }
                Orientation::HorizontalFlip => {
                    let mut d = vec![[0.0; 3]; src.len()];
                    for y in 0..hu {
                        for x in 0..wu {
                            d[y * wu + (wu - 1 - x)] = src[y * wu + x];
                        }
                    }
                    (w, h, d)
                }
                Orientation::VerticalFlip => {
                    let mut d = vec![[0.0; 3]; src.len()];
                    for y in 0..hu {
                        for x in 0..wu {
                            d[(hu - 1 - y) * wu + x] = src[y * wu + x];
                        }
                    }
                    (w, h, d)
                }
                Orientation::Rotate90 => {
                    let mut d = vec![[0.0; 3]; src.len()];
                    for y in 0..hu {
                        for x in 0..wu {
                            d[x * hu + (hu - 1 - y)] = src[y * wu + x];
                        }
                    }
                    (h, w, d)
                }
                Orientation::Rotate270 => {
                    let mut d = vec![[0.0; 3]; src.len()];
                    for y in 0..hu {
                        for x in 0..wu {
                            d[(wu - 1 - x) * hu + y] = src[y * wu + x];
                        }
                    }
                    (h, w, d)
                }
                Orientation::Transpose => {
                    let mut d = vec![[0.0; 3]; src.len()];
                    for y in 0..hu {
                        for x in 0..wu {
                            d[x * hu + y] = src[y * wu + x];
                        }
                    }
                    (h, w, d)
                }
                Orientation::Transverse => {
                    let mut d = vec![[0.0; 3]; src.len()];
                    for y in 0..hu {
                        for x in 0..wu {
                            d[(wu - 1 - x) * hu + (hu - 1 - y)] = src[y * wu + x];
                        }
                    }
                    (h, w, d)
                }
            }
        };

        for ori in [
            Orientation::Normal,
            Orientation::Rotate180,
            Orientation::HorizontalFlip,
            Orientation::VerticalFlip,
            Orientation::Rotate90,
            Orientation::Rotate270,
            Orientation::Transpose,
            Orientation::Transverse,
        ] {
            let (rw, rh, rbuf) = ref_orient(ori);
            let (gw, gh, gbuf) = apply_orientation_pub(w, h, src.clone(), ori);
            assert_eq!((gw, gh), (rw, rh), "dims mismatch for {ori:?}");
            assert_eq!(gbuf.len(), rbuf.len());
            for i in 0..rbuf.len() {
                assert_eq!(gbuf[i], rbuf[i], "pixel mismatch at {i} for {ori:?}");
            }
        }
    }

    #[test]
    fn round119_10ev_and_6ev_hdr_dng_demosaic_are_scale_invariant_on_dark_mode_text() {
        let w = 64_usize;
        let h = 64_usize;
        let wb = [2.0_f32, 1.0, 1.85, 1.0];
        let inv_wb = [1.0 / wb[0], 1.0 / wb[1], 1.0 / wb[2]];
        let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let cfa = rawler::CFA::new("RGGB");

        let mut base_0ev = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32;
                let fy = y as f32;
                let t = -fx * 0.2588 + fy * 0.9659;
                let stroke = ((1.2 - (t - 24.0).abs()) / 0.6).clamp(0.0, 1.0);
                let luma = 0.005 + stroke * 0.25;
                let ch = match (y % 2, x % 2) {
                    (0, 0) => 0,
                    (0, 1) | (1, 0) => 1,
                    _ => 2,
                };
                base_0ev[y * w + x] = luma * inv_wb[ch];
            }
        }

        let norm_6ev: Vec<f32> = base_0ev.iter().map(|&v| v / 64.0).collect();
        let norm_10ev: Vec<f32> = base_0ev.iter().map(|&v| v / 1024.0).collect();

        let (_, _, rgb_0) = demosaic_bayer_malvar_he_cutler_hdr(
            &base_0ev, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity, 1.0,
        );
        let (_, _, rgb_6) = demosaic_bayer_malvar_he_cutler_hdr(
            &norm_6ev, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity, 64.0,
        );
        let (_, _, rgb_10) = demosaic_bayer_malvar_he_cutler_hdr(
            &norm_10ev, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity, 1024.0,
        );

        let mut max_diff_6 = 0.0_f32;
        let mut max_diff_10 = 0.0_f32;
        for i in 0..rgb_0.len() {
            for c in 0..3 {
                max_diff_6 = max_diff_6.max((rgb_6[i][c] - rgb_0[i][c]).abs());
                max_diff_10 = max_diff_10.max((rgb_10[i][c] - rgb_0[i][c]).abs());
            }
        }
        assert!(
            max_diff_6 < 1e-5 && max_diff_10 < 1e-5,
            "6-EV and 10-EV HDR demosaic must match 0-EV identically: diff6={max_diff_6:.7}, diff10={max_diff_10:.7}"
        );

        let (_, _, bin_0) = demosaic_bayer_binned_robust_hdr(
            &base_0ev, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity, 2, 1.0,
        );
        let (_, _, bin_10) = demosaic_bayer_binned_robust_hdr(
            &norm_10ev, w, h, 0, 0, w, h, &cfa, [0.0; 4], [1.0; 4], wb, &identity, 2, 1024.0,
        );
        let mut max_bin_diff = 0.0_f32;
        for i in 0..bin_0.len() {
            for c in 0..3 {
                max_bin_diff = max_bin_diff.max((bin_10[i][c] - bin_0[i][c]).abs());
            }
        }
        assert!(
            max_bin_diff < 1e-5,
            "10-EV binned robust demosaic must match 0-EV identically: diff={max_bin_diff:.7}"
        );
    }

    #[test]
    fn round124_pixel_binning_moire_screen_no_black_holes_or_color_blotches() {
        // Simulate a high-frequency LCD/OLED screen pattern with RGB subpixel stripes + black pixel gaps
        // photographed through an RGGB Bayer sensor (strong CFA aliasing / moire).
        let w = 96_usize;
        let h = 96_usize;
        let cfa = rawler::CFA::new("RGGB");
        let black = [64.0_f32; 4];
        let white = [4095.0_f32; 4];
        let wb = [1.8_f32, 1.0_f32, 1.5_f32, 1.0_f32];
        let cam_to_rec2020 = [
            [1.0_f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let mut raw = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                // Periodic screen grid: ~2.7px period horizontal + 3px vertical black-matrix gaps
                // creates intense beat frequency with 2x2 Bayer CFA.
                let phase_x = (x as f32) * 2.33;
                let gap_y = if y % 3 == 0 { 0.12_f32 } else { 1.0_f32 };
                let r_sig = (0.5 + 0.45 * phase_x.sin()) * gap_y;
                let g_sig = (0.5 + 0.45 * (phase_x + 2.094).sin()) * gap_y;
                let b_sig = (0.5 + 0.45 * (phase_x + 4.188).sin()) * gap_y;
                let c = cfa.color_at(y, x).min(2);
                let val = match c {
                    0 => r_sig / wb[0],
                    1 => g_sig / wb[1],
                    _ => b_sig / wb[2],
                };
                raw[y * w + x] = black[0] + val * (white[0] - black[0]) * 0.55;
            }
        }
        for bin in [2_usize, 3, 4] {
            let (ow, oh, out) = demosaic_bayer_binned_robust(
                &raw, w, h, 0, 0, w, h, &cfa, black, white, wb, &cam_to_rec2020, bin,
            );
            assert!(ow > 0 && oh > 0);
            let mut black_holes = 0_usize;
            let mut max_chroma_err = 0.0_f32;
            // Exclude 2-superpixel border
            for oy in 2..(oh as usize - 2) {
                for ox in 2..(ow as usize - 2) {
                    let p = out[oy * (ow as usize) + ox];
                    let min_c = p[0].min(p[1]).min(p[2]);
                    let max_c = p[0].max(p[1]).max(p[2]);
                    let luma = 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2];
                    if luma < 0.05 || min_c < 0.02 {
                        black_holes += 1;
                    }
                    let chroma_spread = (max_c - min_c) / luma.max(1e-4);
                    if chroma_spread > max_chroma_err {
                        max_chroma_err = chroma_spread;
                    }
                }
            }
            assert_eq!(
                black_holes, 0,
                "bin={bin} produced {black_holes} black holes on moire screen pattern"
            );
            assert!(
                max_chroma_err < 0.85,
                "bin={bin} produced severe color blotches on moire screen: max_chroma_err={max_chroma_err:.3}"
            );
        }
    }

    fn build_minimal_tiff_exif(
        magic: &[u8; 4],
        make: &str,
        model: &str,
        orientation: u16,
        shutter_num: u32,
        shutter_den: u32,
        fnum_num: u32,
        fnum_den: u32,
        iso: u16,
        focal_num: u32,
        focal_den: u32,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(magic);
        buf.extend_from_slice(&8_u32.to_le_bytes()); // IFD0 at 8
        // IFD0: 4 entries (0x010F Make, 0x0110 Model, 0x0112 Orientation, 0x8769 ExifIFD)
        let ifd0_entries = 4_u16;
        let ifd0_end = 8 + 2 + (ifd0_entries as usize) * 12 + 4;
        let mut make_b = make.as_bytes().to_vec();
        make_b.push(0);
        let mut model_b = model.as_bytes().to_vec();
        model_b.push(0);
        let make_off = ifd0_end as u32;
        let model_off = make_off + make_b.len() as u32;
        let exif_ifd_off = model_off + model_b.len() as u32;
        // ExifIFD: 4 entries (0x829A, 0x829D, 0x8827, 0x920A)
        let exif_entries = 4_u16;
        let exif_end = exif_ifd_off as usize + 2 + (exif_entries as usize) * 12 + 4;
        let shutter_off = exif_end as u32;
        let fnum_off = shutter_off + 8;
        let focal_off = fnum_off + 8;

        let push_entry = |b: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val: u32| {
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&typ.to_le_bytes());
            b.extend_from_slice(&cnt.to_le_bytes());
            b.extend_from_slice(&val.to_le_bytes());
        };
        buf.extend_from_slice(&ifd0_entries.to_le_bytes());
        let inline_or_off = |bytes: &[u8], off: u32| -> u32 {
            if bytes.len() <= 4 {
                let mut v = [0_u8; 4];
                v[..bytes.len()].copy_from_slice(bytes);
                u32::from_le_bytes(v)
            } else {
                off
            }
        };
        push_entry(&mut buf, 0x010F, 2, make_b.len() as u32, inline_or_off(&make_b, make_off));
        push_entry(&mut buf, 0x0110, 2, model_b.len() as u32, inline_or_off(&model_b, model_off));
        push_entry(&mut buf, 0x0112, 3, 1, orientation as u32);
        push_entry(&mut buf, 0x8769, 4, 1, exif_ifd_off);
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&make_b);
        buf.extend_from_slice(&model_b);

        assert_eq!(buf.len(), exif_ifd_off as usize);
        buf.extend_from_slice(&exif_entries.to_le_bytes());
        push_entry(&mut buf, 0x829A, 5, 1, shutter_off);
        push_entry(&mut buf, 0x829D, 5, 1, fnum_off);
        push_entry(&mut buf, 0x8827, 3, 1, iso as u32);
        push_entry(&mut buf, 0x920A, 5, 1, focal_off);
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&shutter_num.to_le_bytes());
        buf.extend_from_slice(&shutter_den.to_le_bytes());
        buf.extend_from_slice(&fnum_num.to_le_bytes());
        buf.extend_from_slice(&fnum_den.to_le_bytes());
        buf.extend_from_slice(&focal_num.to_le_bytes());
        buf.extend_from_slice(&focal_den.to_le_bytes());
        buf
    }

    fn build_minimal_jpeg_with_exif(exif_tiff: &[u8]) -> Vec<u8> {
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (2 + 6 + exif_tiff.len()) as u16;
        jpg.extend_from_slice(&seg_len.to_be_bytes());
        jpg.extend_from_slice(b"Exif\0\0");
        jpg.extend_from_slice(exif_tiff);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        jpg
    }

    fn build_synthetic_icc(rx: f32, ry: f32, gx: f32, gy: f32) -> Vec<u8> {
        let mut icc = vec![0_u8; 132 + 2 * 12 + 2 * 20];
        icc[36..40].copy_from_slice(b"acsp");
        icc[128..132].copy_from_slice(&2_u32.to_be_bytes());
        let r_off = (132 + 2 * 12) as u32;
        let g_off = r_off + 20;
        icc[132..136].copy_from_slice(b"rXYZ");
        icc[136..140].copy_from_slice(&r_off.to_be_bytes());
        icc[140..144].copy_from_slice(&20_u32.to_be_bytes());
        icc[144..148].copy_from_slice(b"gXYZ");
        icc[148..152].copy_from_slice(&g_off.to_be_bytes());
        icc[152..156].copy_from_slice(&20_u32.to_be_bytes());
        let write_xyz = |dst: &mut [u8], x: f32, y: f32| {
            dst[0..4].copy_from_slice(b"XYZ ");
            dst[8..12].copy_from_slice(&((x * 65536.0).round() as i32).to_be_bytes());
            dst[12..16].copy_from_slice(&((y * 65536.0).round() as i32).to_be_bytes());
        };
        write_xyz(&mut icc[r_off as usize..r_off as usize + 20], rx, ry);
        write_xyz(&mut icc[g_off as usize..g_off as usize + 20], gx, gy);
        icc
    }

    #[test]
    fn round181_bmp_gif_webp_decode_and_color_meta() {
        let dir = std::env::temp_dir().join("pm_r181_std_formats");
        let _ = std::fs::create_dir_all(&dir);

        // 1. BMP
        let bmp_path = dir.join("sample.bmp");
        let img = image::RgbImage::from_pixel(12, 8, image::Rgb([180, 120, 60]));
        img.save_with_format(&bmp_path, ImageFormat::Bmp).expect("save bmp");
        let dec_bmp = decode_image_file(&bmp_path, None).expect("decode bmp");
        assert_eq!((dec_bmp.width, dec_bmp.height), (12, 8));
        assert!(dec_bmp.linear_rec2020[0][0] > dec_bmp.linear_rec2020[0][2]);

        // 2. GIF
        let gif_path = dir.join("sample.gif");
        img.save_with_format(&gif_path, ImageFormat::Gif).expect("save gif");
        let dec_gif = decode_image_file(&gif_path, None).expect("decode gif");
        assert_eq!((dec_gif.width, dec_gif.height), (12, 8));

        // 3. WebP + ICCP (AdobeRGB) + EXIF (Orientation=6 + shooting details)
        let webp_path = dir.join("sample.webp");
        img.save_with_format(&webp_path, ImageFormat::WebP).expect("save webp");
        let dec_webp = decode_image_file(&webp_path, None).expect("decode webp");
        assert_eq!((dec_webp.width, dec_webp.height), (12, 8));

        // Synthetic RIFF WebP with ICCP (AdobeRGB) and EXIF chunk
        let adobe_icc = build_synthetic_icc(0.6097, 0.3111, 0.2053, 0.6257);
        let exif_tiff = build_minimal_tiff_exif(b"II*\0", "SONY", "ILCE-7M4", 6, 1, 250, 28, 10, 400, 50, 1);
        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&0_u32.to_le_bytes()); // placeholder size
        riff.extend_from_slice(b"WEBP");
        riff.extend_from_slice(b"ICCP");
        riff.extend_from_slice(&(adobe_icc.len() as u32).to_le_bytes());
        riff.extend_from_slice(&adobe_icc);
        if adobe_icc.len() % 2 == 1 { riff.push(0); }
        riff.extend_from_slice(b"EXIF");
        riff.extend_from_slice(&(exif_tiff.len() as u32).to_le_bytes());
        riff.extend_from_slice(&exif_tiff);
        if exif_tiff.len() % 2 == 1 { riff.push(0); }
        let riff_sz = (riff.len() - 8) as u32;
        riff[4..8].copy_from_slice(&riff_sz.to_le_bytes());
        let webp_meta_path = dir.join("meta_only.webp");
        std::fs::write(&webp_meta_path, &riff).expect("write webp meta");

        assert_eq!(
            detect_image_input_color_space(&webp_meta_path),
            Some(InputColorSpace::AdobeRgb)
        );
        assert_eq!(read_standard_exif_orientation(&webp_meta_path), 6);
        let d = read_exif_photo_details(&webp_meta_path);
        assert_eq!(d.make.as_deref(), Some("SONY"));
        assert_eq!(d.model.as_deref(), Some("ILCE-7M4"));
        assert_eq!(d.iso, Some(400));
        assert!((d.f_number.unwrap() - 2.8).abs() < 1e-4);
        assert!((d.focal_length_mm.unwrap() - 50.0).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round181_png_exif_after_idat_and_prophoto_icc() {
        let dir = std::env::temp_dir().join("pm_r181_png_exif");
        let _ = std::fs::create_dir_all(&dir);
        let png_path = dir.join("with_exif.png");
        let img = image::RgbImage::from_pixel(6, 4, image::Rgb([100, 150, 200]));
        img.save_with_format(&png_path, ImageFormat::Png).expect("save png");

        // Insert eXIf chunk right before IEND (after IDAT)
        let mut bytes = std::fs::read(&png_path).unwrap();
        let iend_pos = bytes.len() - 12;
        let iend = bytes.split_off(iend_pos);
        let exif_tiff = build_minimal_tiff_exif(b"II*\0", "NIKON", "Z 8", 6, 1, 500, 18, 10, 100, 85, 1);
        bytes.extend_from_slice(&(exif_tiff.len() as u32).to_be_bytes());
        bytes.extend_from_slice(b"eXIf");
        bytes.extend_from_slice(&exif_tiff);
        bytes.extend_from_slice(&0_u32.to_be_bytes()); // dummy CRC (reader ignores CRC)
        bytes.extend_from_slice(&iend);
        std::fs::write(&png_path, &bytes).unwrap();

        assert_eq!(read_standard_exif_orientation(&png_path), 6);
        let meta = inspect_image_metadata(&png_path).expect("inspect png");
        // Orientation=6 swaps 6x4 -> 4x6
        assert_eq!((meta.width, meta.height), (4, 6));
        assert_eq!(meta.camera_make.as_deref(), Some("NIKON"));
        assert_eq!(meta.camera_model.as_deref(), Some("Z 8"));
        assert_eq!(meta.iso, Some(100));

        // Verify ProPhoto ICC classification
        let prophoto_icc = build_synthetic_icc(0.7977, 0.2880, 0.1352, 0.7119);
        assert_eq!(
            crate::color_meta::classify_icc_profile_input(&prophoto_icc),
            Some(InputColorSpace::ProPhotoRgb)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round203_raw_arw_tiff_eof_ifd0_subifd_and_large_header_jpeg_orientation() {
        let dir = std::env::temp_dir().join(format!("pm_r203_ori_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        // 1. Simulated Sony .ARW (TIFF header + IFD0 Orientation=6) where rawler returns Normal
        let arw_path = dir.join("sony_portrait.arw");
        let arw_tiff = build_minimal_tiff_exif(b"II*\0", "SONY", "ILCE-7M4", 6, 1, 250, 28, 10, 400, 50, 1);
        std::fs::write(&arw_path, &arw_tiff).expect("write synthetic arw");
        assert_eq!(
            resolve_raw_orientation(&arw_path, Orientation::Normal),
            Orientation::Rotate90
        );

        // 2. TIFF with IFD0 placed at EOF (> 140 KB past header, beyond old 128 KB cap)
        let eof_tiff_path = dir.join("eof_ifd0.tif");
        let pad_len = 150_000usize;
        let ifd0_off = (8 + pad_len) as u32;
        let mut eof_tiff = Vec::with_capacity(8 + pad_len + 2 + 12 + 4);
        eof_tiff.extend_from_slice(b"II*\0");
        eof_tiff.extend_from_slice(&ifd0_off.to_le_bytes());
        eof_tiff.resize(8 + pad_len, 0u8);
        eof_tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
        eof_tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
        eof_tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        eof_tiff.extend_from_slice(&1u32.to_le_bytes()); // count=1
        eof_tiff.extend_from_slice(&8u32.to_le_bytes()); // value=8 (Rotate270)
        eof_tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        std::fs::write(&eof_tiff_path, &eof_tiff).expect("write eof tiff");
        assert_eq!(read_standard_exif_orientation(&eof_tiff_path), 8);
        assert_eq!(
            resolve_raw_orientation(&eof_tiff_path, Orientation::Normal),
            Orientation::Rotate270
        );

        // 3. TIFF where IFD0 has Orientation=1 but SubIFD (0x014A) carries Orientation=6
        let subifd_path = dir.join("subifd_ori.arw");
        let sub_off = 8u32 + 2 + 2 * 12 + 4;
        let mut sub_tiff = Vec::new();
        sub_tiff.extend_from_slice(b"II*\0");
        sub_tiff.extend_from_slice(&8u32.to_le_bytes());
        sub_tiff.extend_from_slice(&2u16.to_le_bytes()); // IFD0: Orientation=1 + SubIFD
        sub_tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        sub_tiff.extend_from_slice(&3u16.to_le_bytes());
        sub_tiff.extend_from_slice(&1u32.to_le_bytes());
        sub_tiff.extend_from_slice(&1u32.to_le_bytes());
        sub_tiff.extend_from_slice(&0x014Au16.to_le_bytes());
        sub_tiff.extend_from_slice(&4u16.to_le_bytes());
        sub_tiff.extend_from_slice(&1u32.to_le_bytes());
        sub_tiff.extend_from_slice(&sub_off.to_le_bytes());
        sub_tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(sub_tiff.len(), sub_off as usize);
        sub_tiff.extend_from_slice(&1u16.to_le_bytes()); // SubIFD: Orientation=6
        sub_tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        sub_tiff.extend_from_slice(&3u16.to_le_bytes());
        sub_tiff.extend_from_slice(&1u32.to_le_bytes());
        sub_tiff.extend_from_slice(&6u32.to_le_bytes());
        sub_tiff.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(&subifd_path, &sub_tiff).expect("write subifd tiff");
        assert_eq!(
            resolve_raw_orientation(&subifd_path, Orientation::Normal),
            Orientation::Rotate90
        );

        // 4. JPEG with >140 KB of APP2/ICC segments preceding APP1 Exif (Orientation=3)
        let jpg_path = dir.join("large_header.jpg");
        let mut jpg = vec![0xFF, 0xD8];
        for _ in 0..3 {
            // Three 50 KB APP2 segments = 150 KB before APP1
            let payload_len = 50_000usize;
            jpg.push(0xFF);
            jpg.push(0xE2);
            jpg.extend_from_slice(&((payload_len + 2) as u16).to_be_bytes());
            jpg.resize(jpg.len() + payload_len, 0xAA);
        }
        let exif3 = build_minimal_tiff_exif(b"II*\0", "SONY", "ILCE-7M4", 3, 1, 100, 28, 10, 100, 35, 1);
        jpg.push(0xFF);
        jpg.push(0xE1);
        jpg.extend_from_slice(&((6 + exif3.len() + 2) as u16).to_be_bytes());
        jpg.extend_from_slice(b"Exif\0\0");
        jpg.extend_from_slice(&exif3);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        std::fs::write(&jpg_path, &jpg).expect("write large-header jpg");
        assert_eq!(read_standard_exif_orientation(&jpg_path), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round181_float32_tiff_preserves_hdr_linear_without_clipping() {
        let dir = std::env::temp_dir().join("pm_r181_f32_tiff");
        let _ = std::fs::create_dir_all(&dir);
        let tiff_path = dir.join("hdr_linear.tif");
        let mut fimg = image::Rgb32FImage::new(4, 4);
        for p in fimg.pixels_mut() {
            *p = image::Rgb([2.5_f32, 0.5_f32, 0.5_f32]);
        }
        image::DynamicImage::ImageRgb32F(fimg)
            .save_with_format(&tiff_path, ImageFormat::Tiff)
            .expect("save float32 tiff");
        let dec = decode_image_file(&tiff_path, None).expect("decode float32 tiff");
        assert_eq!((dec.width, dec.height), (4, 4));
        // Red channel in Rec.2020 should remain well above 1.0 (HDR preserved, no to_rgb16 clipping)
        // and green/blue should remain near 0.5 (no double-gamma darkening via srgb_to_linear)
        let px = dec.linear_rec2020[0];
        assert!(px[0] > 1.5, "expected HDR R > 1.5, got {}", px[0]);
        assert!(px[1] > 0.45 && px[1] < 0.75, "expected linear G near 0.5, got {}", px[1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round181_multibrand_raw_exif_orf_rw2_raf_cr3() {
        let dir = std::env::temp_dir().join("pm_r181_raw_exif");
        let _ = std::fs::create_dir_all(&dir);

        // 1. Olympus ORF (IIRO)
        let orf_path = dir.join("test.orf");
        let orf_bytes = build_minimal_tiff_exif(b"IIRO", "OM Digital Solutions", "OM-1", 1, 1, 1000, 40, 10, 200, 12, 1);
        std::fs::write(&orf_path, &orf_bytes).unwrap();
        let d_orf = read_exif_photo_details(&orf_path);
        assert_eq!(d_orf.make.as_deref(), Some("OM Digital Solutions"));
        assert_eq!(d_orf.model.as_deref(), Some("OM-1"));
        assert_eq!(d_orf.iso, Some(200));

        // 2. Panasonic RW2 (IIU  with embedded 0x002E JPEG EXIF)
        let rw2_path = dir.join("test.rw2");
        let inner_exif = build_minimal_tiff_exif(b"II*\0", "Panasonic", "DC-S5M2", 1, 1, 125, 20, 10, 800, 35, 1);
        let inner_jpg = build_minimal_jpeg_with_exif(&inner_exif);
        let mut rw2 = Vec::new();
        rw2.extend_from_slice(b"IIU\0");
        rw2.extend_from_slice(&8_u32.to_le_bytes());
        rw2.extend_from_slice(&1_u16.to_le_bytes()); // 1 IFD entry: 0x002E JpgFromRaw
        let jpg_off = (8 + 2 + 12 + 4) as u32;
        rw2.extend_from_slice(&0x002E_u16.to_le_bytes());
        rw2.extend_from_slice(&7_u16.to_le_bytes());
        rw2.extend_from_slice(&(inner_jpg.len() as u32).to_le_bytes());
        rw2.extend_from_slice(&jpg_off.to_le_bytes());
        rw2.extend_from_slice(&0_u32.to_le_bytes());
        rw2.extend_from_slice(&inner_jpg);
        std::fs::write(&rw2_path, &rw2).unwrap();
        let d_rw2 = read_exif_photo_details(&rw2_path);
        assert_eq!(d_rw2.make.as_deref(), Some("Panasonic"));
        assert_eq!(d_rw2.model.as_deref(), Some("DC-S5M2"));
        assert_eq!(d_rw2.iso, Some(800));

        // 3. Fujifilm RAF (FUJIFILMCCD-RAW + offset at byte 84)
        let raf_path = dir.join("test.raf");
        let raf_exif = build_minimal_tiff_exif(b"II*\0", "FUJIFILM", "X-T5", 1, 1, 2000, 14, 10, 125, 23, 1);
        let raf_jpg = build_minimal_jpeg_with_exif(&raf_exif);
        let mut raf = vec![0_u8; 128];
        raf[..15].copy_from_slice(b"FUJIFILMCCD-RAW");
        raf[84..88].copy_from_slice(&128_u32.to_be_bytes());
        raf[88..92].copy_from_slice(&(raf_jpg.len() as u32).to_be_bytes());
        raf.extend_from_slice(&raf_jpg);
        std::fs::write(&raf_path, &raf).unwrap();
        let d_raf = read_exif_photo_details(&raf_path);
        assert_eq!(d_raf.make.as_deref(), Some("FUJIFILM"));
        assert_eq!(d_raf.model.as_deref(), Some("X-T5"));
        assert_eq!(d_raf.iso, Some(125));
        assert!((d_raf.focal_length_mm.unwrap() - 23.0).abs() < 1e-4);

        // 4. Canon CR3 (ftypcrx  -> moov -> Canon UUID -> CMT1 + CMT2)
        let cr3_path = dir.join("test.cr3");
        let cmt1 = build_minimal_tiff_exif(b"II*\0", "Canon", "Canon EOS R5", 1, 1, 60, 28, 10, 640, 70, 1);
        let mut cmt1_box = Vec::new();
        cmt1_box.extend_from_slice(&((8 + cmt1.len()) as u32).to_be_bytes());
        cmt1_box.extend_from_slice(b"CMT1");
        cmt1_box.extend_from_slice(&cmt1);
        const CANON_UUID: [u8; 16] = [
            0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0,
            0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48,
        ];
        let mut uuid_box = Vec::new();
        uuid_box.extend_from_slice(&((8 + 16 + cmt1_box.len()) as u32).to_be_bytes());
        uuid_box.extend_from_slice(b"uuid");
        uuid_box.extend_from_slice(&CANON_UUID);
        uuid_box.extend_from_slice(&cmt1_box);
        let mut moov_box = Vec::new();
        moov_box.extend_from_slice(&((8 + uuid_box.len()) as u32).to_be_bytes());
        moov_box.extend_from_slice(b"moov");
        moov_box.extend_from_slice(&uuid_box);
        let mut cr3 = Vec::new();
        cr3.extend_from_slice(&16_u32.to_be_bytes());
        cr3.extend_from_slice(b"ftypcrx ");
        cr3.extend_from_slice(&0_u32.to_be_bytes());
        cr3.extend_from_slice(&moov_box);
        std::fs::write(&cr3_path, &cr3).unwrap();
        let d_cr3 = read_exif_photo_details(&cr3_path);
        assert_eq!(d_cr3.make.as_deref(), Some("Canon"));
        assert_eq!(d_cr3.model.as_deref(), Some("Canon EOS R5"));
        assert_eq!(d_cr3.iso, Some(640));
        assert!((d_cr3.focal_length_mm.unwrap() - 70.0).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round204_bayer_snr_distinguishes_clean_vs_noisy_full_image() {
        let w = 128_usize;
        let h = 128_usize;
        // Clean midtone Bayer (RGGB: G at (0,1) and (1,0), signal ~0.20, tiny noise ~0.001 -> ~46 dB)
        let mut clean = vec![0.20_f32; w * h];
        let mut state: u32 = 0x12345678;
        let mut next_u = || -> f32 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) as f32) / ((1u32 << 24) as f32) - 0.5
        };
        for p in &mut clean {
            *p += next_u() * 0.002;
        }
        let (snr_clean, sig_clean, _, cnt_clean) =
            estimate_bayer_snr_from_linear_slice(&clean, w, h, false, None);
        assert!(cnt_clean >= 1000);
        assert!((sig_clean - 0.20).abs() < 0.02);
        assert!(snr_clean > 35.0, "clean SNR should be >35 dB, got {snr_clean}");

        // Noisy Bayer (signal ~0.12, heavy noise std ~0.045 -> ~8.5 dB < 9.0 dB threshold)
        let mut noisy = vec![0.12_f32; w * h];
        for p in &mut noisy {
            let n = (next_u() + next_u() + next_u()) * 0.095;
            *p += n;
        }
        let (snr_noisy, _, _, cnt_noisy) =
            estimate_bayer_snr_from_linear_slice(&noisy, w, h, false, None);
        assert!(cnt_noisy >= 1000);
        assert!(snr_noisy < 9.0, "noisy SNR should be <9.0 dB, got {snr_noisy}");
    }

    #[test]
    fn round205_bayer_snr_gradient_and_cfa_phase_invariant() {
        let w = 128_usize;
        let h = 128_usize;
        // Clean colorful GRBG Bayer with steep spatial gradient AND large R/B chroma contrast:
        // G at (0,0)/(1,1) = 0.20..0.45, R at (0,1) = 0.70, B at (1,0) = 0.08.
        let mut img = vec![0.0_f32; w * h];
        let mut state: u32 = 0x5A5A5A5A;
        let mut next_u = || -> f32 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) as f32) / ((1u32 << 24) as f32) - 0.5
        };
        for y in 0..h {
            for x in 0..w {
                let ramp = 0.20 + 0.25 * (x as f32 / w as f32) + 0.15 * (y as f32 / h as f32);
                let base = match (y & 1, x & 1) {
                    (0, 0) | (1, 1) => ramp,
                    (0, 1) => (ramp * 1.4).min(0.85),
                    _ => ramp * 0.35,
                };
                img[y * w + x] = base + next_u() * 0.002;
            }
        }
        // Under both g_diag_00_11 = true and false, same-channel 2x2 Laplacian never mixes R/B
        // and cancels the linear gradient, keeping clean SNR well above 30 dB.
        let (snr_true, _, _, _) = estimate_bayer_snr_from_linear_slice(&img, w, h, true, None);
        let (snr_false, _, _, _) = estimate_bayer_snr_from_linear_slice(&img, w, h, false, None);
        assert!(snr_true > 30.0, "GRBG gradient clean SNR (true) should be >30 dB, got {snr_true}");
        assert!(snr_false > 30.0, "GRBG gradient clean SNR (false) should be >30 dB, got {snr_false}");
    }
}

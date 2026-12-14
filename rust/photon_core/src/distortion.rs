use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const DISTORTION_LUT_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LensDistortionModel {
    pub source: String,
    pub center: [f32; 2],
    pub radial_scale_lut: Vec<f32>,
    pub tangential: [f32; 2],
}

impl LensDistortionModel {
    pub fn eval_radial_scale(&self, r_norm: f32, strength: f32) -> f32 {
        if strength.abs() <= 1e-6 || self.radial_scale_lut.is_empty() {
            return 1.0;
        }
        let r = r_norm.clamp(0.0, 1.0);
        let max_idx = (self.radial_scale_lut.len() - 1) as f32;
        let pos = r * max_idx;
        let i0 = (pos.floor() as usize).min(self.radial_scale_lut.len().saturating_sub(2));
        let t = pos - i0 as f32;
        let s0 = self.radial_scale_lut[i0];
        let s1 = self.radial_scale_lut.get(i0 + 1).copied().unwrap_or(s0);
        let raw_scale = s0 * (1.0 - t) + s1 * t;
        1.0 + strength.clamp(0.0, 1.5) * (raw_scale - 1.0)
    }

    /// Evaluates the raw (un-inscribed) warped source UV for an input UV in `[0, 1]^2`.
    pub fn eval_warped_uv_raw(
        &self,
        uv: [f32; 2],
        aspect_w: f32,
        aspect_h: f32,
        strength: f32,
    ) -> [f32; 2] {
        let aw = aspect_w.max(1.0);
        let ah = aspect_h.max(1.0);
        let max_dx = self.center[0].max(1.0 - self.center[0]) * aw;
        let max_dy = self.center[1].max(1.0 - self.center[1]) * ah;
        let max_r = (max_dx * max_dx + max_dy * max_dy).sqrt().max(1.0);

        let delta_u = uv[0] - self.center[0];
        let delta_v = uv[1] - self.center[1];
        let px = delta_u * aw;
        let py = delta_v * ah;
        let r_norm = ((px * px + py * py).sqrt() / max_r).clamp(0.0, 1.0);
        let scale = self.eval_radial_scale(r_norm, strength);

        let r2 = r_norm * r_norm;
        let kt0 = self.tangential[0];
        let kt1 = self.tangential[1];
        let dt_x = 2.0 * kt0 * delta_u * delta_v + kt1 * (r2 + 2.0 * delta_u * delta_u);
        let dt_y = kt0 * (r2 + 2.0 * delta_v * delta_v) + 2.0 * kt1 * delta_u * delta_v;

        [
            self.center[0] + delta_u * scale + dt_x * strength,
            self.center[1] + delta_v * scale + dt_y * strength,
        ]
    }

    /// Computes the largest uniform inward zoom factor `<= 1.0` around `self.center`
    /// so that 100% of perimeter & corner pixels of `[0, 1]^2` warp strictly inside
    /// `[0, 1]^2`, preventing clamp-to-edge stretched color bands at frame borders.
    pub fn compute_inscribe_zoom(&self, aspect_w: f32, aspect_h: f32, strength: f32) -> f32 {
        if strength.abs() <= 1e-6 || self.radial_scale_lut.len() < 2 {
            return 1.0;
        }
        const STEPS: usize = 48;
        let all_inside = |zoom: f32| -> bool {
            let check = |u: f32, v: f32| -> bool {
                let eff_u = self.center[0] + (u - self.center[0]) * zoom;
                let eff_v = self.center[1] + (v - self.center[1]) * zoom;
                let w = self.eval_warped_uv_raw([eff_u, eff_v], aspect_w, aspect_h, strength);
                w[0] >= 0.0 && w[0] <= 1.0 && w[1] >= 0.0 && w[1] <= 1.0
            };
            for i in 0..=STEPS {
                let t = i as f32 / STEPS as f32;
                if !check(t, 0.0) || !check(t, 1.0) || !check(0.0, t) || !check(1.0, t) {
                    return false;
                }
            }
            true
        };
        if all_inside(1.0) {
            return 1.0;
        }
        let mut lo = 0.5_f32;
        let mut hi = 1.0_f32;
        for _ in 0..18 {
            let mid = 0.5 * (lo + hi);
            if all_inside(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        // Tiny inward guard against f32 shader rounding at exact 0.0 / 1.0 edges
        (lo - 2e-4).clamp(0.5, 1.0)
    }
}

fn read_file_range(file: &mut File, off: u64, len: usize) -> Option<Vec<u8>> {
    if len == 0 || len > 32 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0_u8; len];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

/// Parses embedded lens distortion metadata from RAW/TIFF/DNG/CR3/RAF/RW2/ORF/NEF/JPEG files.
pub fn parse_distortion_from_file(path: &Path) -> Option<LensDistortionModel> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 16 {
        return None;
    }

    let head = read_file_range(&mut file, 0, (file_len as usize).min(64))?;

    // Canon CR3 (ISOBMFF)
    if head.len() >= 12 && &head[4..12] == b"ftypcrx " {
        return parse_cr3_distortion(&mut file, file_len);
    }

    // Fujifilm RAF
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        return parse_raf_distortion(&mut file, file_len);
    }

    // JPEG / JIF APP1 Exif container
    if head.len() >= 4 && head[0] == 0xFF && head[1] == 0xD8 {
        let read_len = (file_len as usize).min(4 * 1024 * 1024);
        let buf = read_file_range(&mut file, 0, read_len)?;
        if let Some(tiff_slice) = find_jpeg_exif_tiff_slice(&buf) {
            return parse_tiff_distortion(tiff_slice);
        }
        return None;
    }

    // Standard TIFF / DNG / ARW / NEF / CR2 / RW2 / ORF / PEF / SRW:
    // Read header first; if needed, read up to 16 MB or seek SubIFDs directly.
    let initial_len = (file_len as usize).min(8 * 1024 * 1024);
    let buf = read_file_range(&mut file, 0, initial_len)?;
    if let Some(model) = parse_tiff_distortion(&buf) {
        return Some(model);
    }

    // If file is larger than initial_len, check if any IFD/SubIFD pointers lie past initial_len
    if file_len as usize > initial_len {
        return scan_tiff_distortion_seek(&mut file, file_len);
    }
    None
}

fn scan_tiff_distortion_seek(file: &mut File, file_len: u64) -> Option<LensDistortionModel> {
    let hdr = read_file_range(file, 0, 16)?;
    let endian = match &hdr[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    let magic = endian.u16(&hdr, 2)?;
    if magic != 42 && magic != 0x0055 {
        return None;
    }
    let ifd0_off = endian.u32(&hdr, 4)? as u64;
    scan_ifd_seek(file, file_len, endian, ifd0_off, 0)
}

fn scan_ifd_seek(
    file: &mut File,
    file_len: u64,
    endian: Endian,
    ifd_off: u64,
    depth: usize,
) -> Option<LensDistortionModel> {
    if depth > 4 || ifd_off == 0 || ifd_off + 2 > file_len {
        return None;
    }
    let cnt_buf = read_file_range(file, ifd_off, 2)?;
    let cnt = endian.u16(&cnt_buf, 0)? as usize;
    if cnt == 0 || cnt > 512 {
        return None;
    }
    let entries = read_file_range(file, ifd_off + 2, cnt * 12)?;
    let mut sub_ifds = Vec::new();
    for i in 0..cnt {
        let e = i * 12;
        if e + 12 > entries.len() {
            break;
        }
        let tag = endian.u16(&entries, e)?;
        let c = endian.u32(&entries, e + 4)? as usize;
        let val_or_off = endian.u32(&entries, e + 8)? as u64;
        if tag == 0xC74E && c > 16 && val_or_off + (c as u64) <= file_len {
            if let Some(op_bytes) = read_file_range(file, val_or_off, c) {
                if let Some(m) = parse_dng_opcode3_distortion(&op_bytes) {
                    return Some(m);
                }
            }
        } else if (tag == 0x014A || tag == 0x8769) && c == 1 {
            sub_ifds.push(val_or_off);
        } else if (tag == 0x014A || tag == 0x8769) && c > 1 && c <= 16 {
            if let Some(offs) = read_file_range(file, val_or_off, c * 4) {
                for s in 0..c {
                    if let Some(o) = endian.u32(&offs, s * 4) {
                        sub_ifds.push(o as u64);
                    }
                }
            }
        }
    }
    for sub in sub_ifds {
        if let Some(m) = scan_ifd_seek(file, file_len, endian, sub, depth + 1) {
            return Some(m);
        }
    }
    None
}

/// Extracts EXIF TIFF blocks (`CMT1`, `CMT2`, `CMT3`) from Canon CR3 ISOBMFF containers.
/// Returns a synthesized little-endian TIFF combining `CMT1` (IFD0) + `CMT2` (ExifIFD) when available.
pub fn extract_cr3_cmt_tiff(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let cmts = find_cr3_cmt_blocks(&mut file, file_len)?;
    // Prefer CMT1 if it's already a complete TIFF block
    cmts.cmt1.or(cmts.cmt2)
}

struct Cr3Cmts {
    cmt1: Option<Vec<u8>>,
    cmt2: Option<Vec<u8>>,
    cmt3: Option<Vec<u8>>,
}

fn find_cr3_cmt_blocks(file: &mut File, file_len: u64) -> Option<Cr3Cmts> {
    const CANON_UUID: [u8; 16] = [
        0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A,
        0x48,
    ];
    let mut pos = 0_u64;
    let mut moov_range: Option<(u64, u64)> = None;
    while pos + 8 <= file_len {
        let hdr = read_file_range(file, pos, 16)?;
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = &hdr[4..8];
        let (box_size, hdr_len) = if size32 == 1 && hdr.len() >= 16 {
            (
                u64::from_be_bytes(hdr[8..16].try_into().ok()?),
                16_u64,
            )
        } else if size32 == 0 {
            (file_len - pos, 8_u64)
        } else {
            (size32, 8_u64)
        };
        if box_size < hdr_len {
            break;
        }
        if typ == b"moov" {
            moov_range = Some((pos + hdr_len, (pos + box_size).min(file_len)));
            break;
        }
        pos += box_size;
    }
    let (m_start, m_end) = moov_range?;
    let mut cur = m_start;
    let mut out = Cr3Cmts {
        cmt1: None,
        cmt2: None,
        cmt3: None,
    };

    while cur + 8 <= m_end {
        let hdr = read_file_range(file, cur, 24)?;
        let sz = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        if sz < 8 || cur + sz > m_end {
            break;
        }
        if &hdr[4..8] == b"uuid" && hdr.len() >= 24 && hdr[8..24] == CANON_UUID {
            let mut sub = cur + 24;
            let sub_end = cur + sz;
            while sub + 8 <= sub_end {
                let sh = read_file_range(file, sub, 8)?;
                let ssz = u32::from_be_bytes([sh[0], sh[1], sh[2], sh[3]]) as u64;
                if ssz < 8 || sub + ssz > sub_end {
                    break;
                }
                let stype = &sh[4..8];
                if stype == b"CMT1" {
                    out.cmt1 = read_file_range(file, sub + 8, (ssz - 8) as usize);
                } else if stype == b"CMT2" {
                    out.cmt2 = read_file_range(file, sub + 8, (ssz - 8) as usize);
                } else if stype == b"CMT3" {
                    out.cmt3 = read_file_range(file, sub + 8, (ssz - 8) as usize);
                }
                sub += ssz;
            }
            break;
        }
        cur += sz;
    }
    Some(out)
}

fn parse_cr3_distortion(file: &mut File, file_len: u64) -> Option<LensDistortionModel> {
    let cmts = find_cr3_cmt_blocks(file, file_len)?;
    for block in [&cmts.cmt3, &cmts.cmt1, &cmts.cmt2].into_iter().flatten() {
        if let Some(m) = parse_tiff_distortion(block) {
            return Some(m);
        }
    }
    None
}

fn parse_raf_distortion(file: &mut File, file_len: u64) -> Option<LensDistortionModel> {
    // Fujifilm RAF header: JPEG preview offset @ 0x54 (u32 BE), length @ 0x58 (u32 BE)
    let hdr = read_file_range(file, 0, 128)?;
    let jpg_off = u32::from_be_bytes([hdr[0x54], hdr[0x55], hdr[0x56], hdr[0x57]]) as u64;
    let jpg_len = u32::from_be_bytes([hdr[0x58], hdr[0x59], hdr[0x5A], hdr[0x5B]]) as usize;
    if jpg_off > 0 && jpg_off + 16 < file_len && jpg_len > 16 {
        let jpg_buf = read_file_range(file, jpg_off, jpg_len.min(2 * 1024 * 1024))?;
        if let Some(tiff) = find_jpeg_exif_tiff_slice(&jpg_buf) {
            if let Some(m) = parse_tiff_distortion(tiff) {
                return Some(m);
            }
        }
    }
    // Also inspect RAF CFA metadata table offset @ 0x5C (u32 BE), length @ 0x60 (u32 BE)
    let cfa_off = u32::from_be_bytes([hdr[0x5C], hdr[0x5D], hdr[0x5E], hdr[0x5F]]) as u64;
    let cfa_len = u32::from_be_bytes([hdr[0x60], hdr[0x61], hdr[0x62], hdr[0x63]]) as usize;
    if cfa_off > 0 && cfa_off + 16 < file_len && cfa_len > 16 {
        let meta_buf = read_file_range(file, cfa_off, cfa_len.min(512 * 1024))?;
        if let Some(m) = parse_fujifilm_raf_meta_distortion(&meta_buf) {
            return Some(m);
        }
    }
    None
}

fn parse_fujifilm_raf_meta_distortion(buf: &[u8]) -> Option<LensDistortionModel> {
    if buf.len() < 8 {
        return None;
    }
    let count = u32::from_be_bytes(buf[0..4].try_into().ok()?) as usize;
    let mut pos = 4_usize;
    for _ in 0..count.min(256) {
        if pos + 4 > buf.len() {
            break;
        }
        let tag = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        pos += 4;
        if pos + len > buf.len() {
            break;
        }
        let val = &buf[pos..pos + len];
        pos += len;
        // Fujifilm GeometricDistortionParams (0xF00D) / Chromatic/Distortion table
        if tag == 0xF00D && val.len() >= 16 {
            let mut knots = Vec::new();
            for ch in val.chunks_exact(4).take(16) {
                let raw = i32::from_be_bytes([ch[0], ch[1], ch[2], ch[3]]);
                knots.push(raw as f32);
            }
            if knots.len() >= 4 && knots.iter().any(|&v| v.abs() > 1e-3) {
                // Normalize Fuji distortion knots (often scaled around 100.0 %)
                let base = knots[0].abs();
                if (90.0..=110.0).contains(&base) {
                    return build_lut_from_percent_knots("Fujifilm RAF Distortion", &knots);
                }
            }
        }
    }
    None
}

fn find_jpeg_exif_tiff_slice(jpeg: &[u8]) -> Option<&[u8]> {
    let mut pos = 2_usize;
    while pos + 4 <= jpeg.len() {
        if jpeg[pos] != 0xFF {
            break;
        }
        let marker = jpeg[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let seg_len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > jpeg.len() {
            break;
        }
        if marker == 0xE1 && seg_len > 8 && &jpeg[pos + 4..pos + 10] == b"Exif\0\0" {
            return Some(&jpeg[pos + 10..pos + 2 + seg_len]);
        }
        pos += 2 + seg_len;
    }
    None
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, data: &[u8], off: usize) -> Option<u16> {
        let b = data.get(off..off + 2)?;
        Some(match self {
            Endian::Little => u16::from_le_bytes([b[0], b[1]]),
            Endian::Big => u16::from_be_bytes([b[0], b[1]]),
        })
    }

    fn i16(self, data: &[u8], off: usize) -> Option<i16> {
        Some(self.u16(data, off)? as i16)
    }

    fn u32(self, data: &[u8], off: usize) -> Option<u32> {
        let b = data.get(off..off + 4)?;
        Some(match self {
            Endian::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Endian::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }
}

pub fn parse_tiff_distortion(data: &[u8]) -> Option<LensDistortionModel> {
    if data.len() < 8 {
        return None;
    }
    let endian = match &data[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    let magic = endian.u16(data, 2)?;
    // 42 = standard TIFF/DNG/ARW/CR2/NEF; 0x0055 = Panasonic RW2; 0x4F52 = Olympus ORF
    if magic != 42 && magic != 0x0055 && magic != 0x4F52 {
        return None;
    }
    let ifd0_off = endian.u32(data, 4)? as usize;
    scan_ifd_for_distortion(data, endian, ifd0_off, 0)
}

fn scan_ifd_for_distortion(
    data: &[u8],
    endian: Endian,
    ifd_off: usize,
    depth: usize,
) -> Option<LensDistortionModel> {
    if depth > 4 || ifd_off == 0 || ifd_off + 2 > data.len() {
        return None;
    }
    let count = endian.u16(data, ifd_off)? as usize;
    if count > 512 {
        return None;
    }

    let mut sub_ifds: Vec<usize> = Vec::new();
    let mut sony_corr_params: Option<Vec<i16>> = None;
    let mut sony_corr_flag: Option<u16> = None;
    let mut dng_opcode3: Option<&[u8]> = None;
    let mut pana_distortion: Option<&[u8]> = None;
    let mut maker_note: Option<&[u8]> = None;

    for i in 0..count {
        let entry_off = ifd_off + 2 + i * 12;
        if entry_off + 12 > data.len() {
            break;
        }
        let tag = endian.u16(data, entry_off)?;
        let typ = endian.u16(data, entry_off + 2)?;
        let cnt = endian.u32(data, entry_off + 4)? as usize;
        let val_or_off = endian.u32(data, entry_off + 8)? as usize;

        match tag {
            // SubIFD (0x014A) or ExifIFD (0x8769)
            0x014A | 0x8769 => {
                if cnt == 1 {
                    sub_ifds.push(val_or_off);
                } else if cnt <= 16 && val_or_off + cnt * 4 <= data.len() {
                    for s in 0..cnt {
                        if let Some(off) = endian.u32(data, val_or_off + s * 4) {
                            sub_ifds.push(off as usize);
                        }
                    }
                }
            }
            // MakerNote (0x927C)
            0x927C if cnt >= 16 && val_or_off + cnt <= data.len() => {
                maker_note = Some(&data[val_or_off..val_or_off + cnt]);
            }
            // Panasonic RW2 DistortionInfo (0x0119)
            0x0119 if (16..=256).contains(&cnt) && val_or_off + cnt <= data.len() => {
                pana_distortion = Some(&data[val_or_off..val_or_off + cnt]);
            }
            // Sony DistortionCorrection flag (0x7036)
            0x7036 => {
                sony_corr_flag = Some(val_or_off as u16);
            }
            // Sony DistortionCorrParams (0x7037)
            0x7037 if (typ == 3 || typ == 8) && (2..=64).contains(&cnt) => {
                let byte_len = cnt * 2;
                let data_off = if byte_len <= 4 {
                    entry_off + 8
                } else {
                    val_or_off
                };
                if data_off + byte_len <= data.len() {
                    let mut arr = Vec::with_capacity(cnt);
                    for k in 0..cnt {
                        if let Some(v) = endian.i16(data, data_off + k * 2) {
                            arr.push(v);
                        }
                    }
                    sony_corr_params = Some(arr);
                }
            }
            // DNG OpcodeList3 (0xC74E)
            0xC74E if cnt > 16 => {
                if val_or_off + cnt <= data.len() {
                    dng_opcode3 = Some(&data[val_or_off..val_or_off + cnt]);
                }
            }
            _ => {}
        }
    }

    if let Some(params) = sony_corr_params {
        if sony_corr_flag.unwrap_or(1) != 0 {
            if let Some(model) = build_sony_distortion_model(&params) {
                return Some(model);
            }
        }
    }

    if let Some(opcode_bytes) = dng_opcode3 {
        if let Some(model) = parse_dng_opcode3_distortion(opcode_bytes) {
            return Some(model);
        }
    }

    if let Some(pana_bytes) = pana_distortion {
        if let Some(model) = parse_panasonic_distortion(pana_bytes, endian) {
            return Some(model);
        }
    }

    if let Some(mn) = maker_note {
        if let Some(model) = parse_makernote_distortion(mn, data, endian) {
            return Some(model);
        }
    }

    for sub in sub_ifds {
        if let Some(found) = scan_ifd_for_distortion(data, endian, sub, depth + 1) {
            return Some(found);
        }
    }

    None
}

fn parse_makernote_distortion(
    mn: &[u8],
    full_tiff: &[u8],
    parent_endian: Endian,
) -> Option<LensDistortionModel> {
    // 1. Olympus MakerNote: "OLYMPUS\0II" or "OLYMP\0"
    if mn.starts_with(b"OLYMPUS\0II") && mn.len() >= 16 {
        return parse_olympus_makernote_distortion(mn);
    }
    if mn.starts_with(b"OLYMP\0") && mn.len() >= 12 {
        return parse_olympus_makernote_distortion(mn);
    }

    // 2. Nikon MakerNote: "Nikon\0" + version(2) + pad(2) + TIFF header at offset 10
    if mn.starts_with(b"Nikon\0") && mn.len() >= 18 {
        return parse_nikon_makernote_distortion(&mn[10..]);
    }

    // 3. Sony / Canon / Fuji TIFF-style IFD MakerNote (relative to full_tiff or mn)
    if let Some(m) = scan_makernote_ifd(mn, full_tiff, parent_endian) {
        return Some(m);
    }
    None
}

fn scan_makernote_ifd(
    mn: &[u8],
    full_tiff: &[u8],
    endian: Endian,
) -> Option<LensDistortionModel> {
    let start_off = if mn.starts_with(b"SONY DSC \0\0\0") || mn.starts_with(b"SONY CAM \0\0\0") {
        12
    } else if mn.starts_with(b"FUJIFILM") && mn.len() >= 12 {
        u32::from_le_bytes([mn[8], mn[9], mn[10], mn[11]]) as usize
    } else {
        0
    };
    if start_off + 2 > mn.len() {
        return None;
    }
    let cnt = endian.u16(mn, start_off)? as usize;
    if cnt == 0 || cnt > 256 || start_off + 2 + cnt * 12 > mn.len() {
        return None;
    }
    for i in 0..cnt {
        let e = start_off + 2 + i * 12;
        let tag = endian.u16(mn, e)?;
        let typ = endian.u16(mn, e + 2)?;
        let c = endian.u32(mn, e + 4)? as usize;
        let val_or_off = endian.u32(mn, e + 8)? as usize;
        // Sony distortion tag in MakerNote or Fujifilm GeometricDistortionParams (0xF00D)
        if tag == 0x7037 && (typ == 3 || typ == 8) && (2..=64).contains(&c) {
            let slice = if val_or_off + c * 2 <= full_tiff.len() {
                &full_tiff[val_or_off..val_or_off + c * 2]
            } else if val_or_off + c * 2 <= mn.len() {
                &mn[val_or_off..val_or_off + c * 2]
            } else {
                continue;
            };
            let mut arr = Vec::with_capacity(c);
            for k in 0..c {
                if let Some(v) = endian.i16(slice, k * 2) {
                    arr.push(v);
                }
            }
            if let Some(m) = build_sony_distortion_model(&arr) {
                return Some(m);
            }
        }
    }
    None
}

fn parse_olympus_makernote_distortion(mn: &[u8]) -> Option<LensDistortionModel> {
    let base = if mn.starts_with(b"OLYMPUS\0II") {
        12_usize
    } else {
        8_usize
    };
    let endian = Endian::Little;
    let cnt = endian.u16(mn, base)? as usize;
    if cnt == 0 || cnt > 256 || base + 2 + cnt * 12 > mn.len() {
        return None;
    }
    for i in 0..cnt {
        let e = base + 2 + i * 12;
        let tag = endian.u16(mn, e)?;
        let val_off = endian.u32(mn, e + 8)? as usize;
        // 0x2040 = ImageProcessing SubIFD
        if tag == 0x2040 && val_off + 2 <= mn.len() {
            let scnt = endian.u16(mn, val_off)? as usize;
            if scnt > 256 || val_off + 2 + scnt * 12 > mn.len() {
                continue;
            }
            for j in 0..scnt {
                let se = val_off + 2 + j * 12;
                let stag = endian.u16(mn, se)?;
                let styp = endian.u16(mn, se + 2)?;
                let sc = endian.u32(mn, se + 4)? as usize;
                let soff = endian.u32(mn, se + 8)? as usize;
                // 0x0305 = DistortionCorrection2 (SRATIONAL or SSHORT coefficients)
                if stag == 0x0305 && sc >= 4 && soff + sc * 2 <= mn.len() {
                    if styp == 10 && soff + sc * 8 <= mn.len() {
                        let mut coeffs = Vec::with_capacity(sc);
                        for k in 0..sc {
                            let n = endian.u32(mn, soff + k * 8)? as i32 as f32;
                            let d = (endian.u32(mn, soff + k * 8 + 4)? as i32).max(1) as f32;
                            coeffs.push(n / d);
                        }
                        if coeffs.iter().any(|&v| v.abs() > 1e-4) {
                            return build_poly_distortion_model(
                                "Olympus DistortionCorrection2",
                                coeffs[0],
                                coeffs.get(1).copied().unwrap_or(0.0),
                                coeffs.get(2).copied().unwrap_or(0.0),
                            );
                        }
                    } else if (styp == 8 || styp == 3) && soff + sc * 2 <= mn.len() {
                        let mut vals = Vec::with_capacity(sc);
                        for k in 0..sc {
                            vals.push(endian.i16(mn, soff + k * 2)? as f32 / 1000.0);
                        }
                        if vals.iter().any(|&v| v.abs() > 1e-4) {
                            return build_poly_distortion_model(
                                "Olympus DistortionCorrection2",
                                vals[0],
                                vals.get(1).copied().unwrap_or(0.0),
                                vals.get(2).copied().unwrap_or(0.0),
                            );
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_nikon_makernote_distortion(tiff_slice: &[u8]) -> Option<LensDistortionModel> {
    if tiff_slice.len() < 8 {
        return None;
    }
    let endian = match &tiff_slice[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    let ifd_off = endian.u32(tiff_slice, 4)? as usize;
    let cnt = endian.u16(tiff_slice, ifd_off)? as usize;
    for i in 0..cnt.min(256) {
        let e = ifd_off + 2 + i * 12;
        if e + 12 > tiff_slice.len() {
            break;
        }
        let tag = endian.u16(tiff_slice, e)?;
        let c = endian.u32(tiff_slice, e + 4)? as usize;
        let off = endian.u32(tiff_slice, e + 8)? as usize;
        // 0x002B = DistortionInfo
        if tag == 0x002B && c >= 16 && off + c <= tiff_slice.len() {
            let block = &tiff_slice[off..off + c];
            // Check version & AutoDistortionControl flag
            if block.len() >= 16 && block[4] != 0 {
                // Nikon distortion params typically store radial k1/k2 as scaled i16/i32
                let k1 = endian.i16(block, 8).unwrap_or(0) as f32 / 32768.0;
                let k2 = endian.i16(block, 10).unwrap_or(0) as f32 / 32768.0;
                if k1.abs() > 1e-4 || k2.abs() > 1e-4 {
                    return build_poly_distortion_model("Nikon DistortionInfo", k1, k2, 0.0);
                }
            }
        }
    }
    None
}

fn parse_panasonic_distortion(bytes: &[u8], endian: Endian) -> Option<LensDistortionModel> {
    // Panasonic Tag 0x0119 stores 16-bit distortion coefficients (N=16 shorts).
    if bytes.len() < 16 {
        return None;
    }
    let active = endian.i16(bytes, 14).unwrap_or(0) != 0 || endian.i16(bytes, 4).unwrap_or(0) != 0;
    if !active {
        return None;
    }
    let scale = endian.i16(bytes, 4).unwrap_or(0) as f32 / 32768.0;
    let a = endian.i16(bytes, 8).unwrap_or(0) as f32 / 32768.0;
    let b = endian.i16(bytes, 10).unwrap_or(0) as f32 / 32768.0;
    let c = endian.i16(bytes, 12).unwrap_or(0) as f32 / 32768.0;
    if a.abs() < 1e-4 && b.abs() < 1e-4 && c.abs() < 1e-4 {
        return None;
    }
    let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
    for i in 0..DISTORTION_LUT_LEN {
        let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
        let r2 = r * r;
        let r4 = r2 * r2;
        let r6 = r4 * r2;
        let s = ((1.0 + scale) + a * r2 + b * r4 + c * r6).clamp(0.5, 1.5);
        lut.push(s);
    }
    Some(LensDistortionModel {
        source: "Panasonic DistortionInfo (0x0119)".to_string(),
        center: [0.5, 0.5],
        radial_scale_lut: lut,
        tangential: [0.0, 0.0],
    })
}

fn build_poly_distortion_model(
    source: &str,
    k1: f32,
    k2: f32,
    k3: f32,
) -> Option<LensDistortionModel> {
    let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
    for i in 0..DISTORTION_LUT_LEN {
        let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
        let r2 = r * r;
        let r4 = r2 * r2;
        let r6 = r4 * r2;
        lut.push((1.0 + k1 * r2 + k2 * r4 + k3 * r6).clamp(0.5, 1.5));
    }
    Some(LensDistortionModel {
        source: source.to_string(),
        center: [0.5, 0.5],
        radial_scale_lut: lut,
        tangential: [0.0, 0.0],
    })
}

fn build_lut_from_percent_knots(source: &str, knots: &[f32]) -> Option<LensDistortionModel> {
    let n = knots.len();
    if n < 2 {
        return None;
    }
    let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
    for i in 0..DISTORTION_LUT_LEN {
        let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
        let pos = r * (n - 1) as f32;
        let k0 = (pos.floor() as usize).min(n - 2);
        let t = pos - k0 as f32;
        let v = knots[k0] * (1.0 - t) + knots[k0 + 1] * t;
        lut.push((v / 100.0).clamp(0.5, 1.5));
    }
    Some(LensDistortionModel {
        source: source.to_string(),
        center: [0.5, 0.5],
        radial_scale_lut: lut,
        tangential: [0.0, 0.0],
    })
}

fn build_sony_distortion_model(raw_params: &[i16]) -> Option<LensDistortionModel> {
    let n = (*raw_params.first()? as usize).min(raw_params.len().saturating_sub(1));
    if n < 2 {
        return None;
    }
    let knots = &raw_params[1..=n];
    if knots.iter().all(|&v| v == 0) {
        return None;
    }

    let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
    for i in 0..DISTORTION_LUT_LEN {
        let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
        let pos = r * (n - 1) as f32;
        let k0 = (pos.floor() as usize).min(n - 2);
        let t = pos - k0 as f32;
        let v = knots[k0] as f32 * (1.0 - t) + knots[k0 + 1] as f32 * t;
        let scale = (1.0 + v / 16384.0).clamp(0.5, 1.5);
        lut.push(scale);
    }

    Some(LensDistortionModel {
        source: format!("Sony DistortionCorrParams ({n} knots)"),
        center: [0.5, 0.5],
        radial_scale_lut: lut,
        tangential: [0.0, 0.0],
    })
}

/// Parses Adobe DNG OpcodeList3 (always big-endian) for standard WarpRectilinear (ID=1),
/// WarpFisheye (ID=2), and WarpRectilinear2 (ID=14), with read-only backward compatibility
/// for legacy Photon Meteor DNGs written with ID=4 (param_size >= 68, distinct from 8-byte FixBadPixelsConstant).
pub fn parse_dng_opcode3_distortion(bytes: &[u8]) -> Option<LensDistortionModel> {
    if bytes.len() < 4 {
        return None;
    }
    let num_opcodes = u32::from_be_bytes(bytes[0..4].try_into().ok()?) as usize;
    let mut pos = 4_usize;

    for _ in 0..num_opcodes.min(64) {
        if pos + 16 > bytes.len() {
            break;
        }
        let opcode_id = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?);
        let _spec_ver = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().ok()?);
        let _flags = u32::from_be_bytes(bytes[pos + 8..pos + 12].try_into().ok()?);
        let param_size = u32::from_be_bytes(bytes[pos + 12..pos + 16].try_into().ok()?) as usize;
        pos += 16;
        if pos + param_size > bytes.len() {
            break;
        }
        let p = &bytes[pos..pos + param_size];
        pos += param_size;

        let read_f64 = |off: usize| -> Option<f64> {
            Some(f64::from_be_bytes(p.get(off..off + 8)?.try_into().ok()?))
        };

        // Opcode 1: standard DNG 1.3 WarpRectilinear (6*f64 per plane + cx, cy).
        // Also accept legacy ID=4 only when payload >= 68 bytes (real FixBadPixelsConstant is 8 bytes).
        if (opcode_id == 1 || opcode_id == 4) && p.len() >= 4 + 6 * 8 + 16 {
            let planes = u32::from_be_bytes(p[0..4].try_into().ok()?) as usize;
            if planes >= 1 && p.len() >= 4 + planes * 48 + 16 {
                let base = if planes >= 2 { 4 + 48 } else { 4 };
                let kr0 = read_f64(base)? as f32;
                let kr1 = read_f64(base + 8)? as f32;
                let kr2 = read_f64(base + 16)? as f32;
                let kr3 = read_f64(base + 24)? as f32;
                let kt0 = read_f64(base + 32)? as f32;
                let kt1 = read_f64(base + 40)? as f32;
                let tail = 4 + planes * 48;
                let cx = read_f64(tail)? as f32;
                let cy = read_f64(tail + 8)? as f32;

                let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
                for i in 0..DISTORTION_LUT_LEN {
                    let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
                    let r2 = r * r;
                    let r4 = r2 * r2;
                    let r6 = r4 * r2;
                    let scale = (kr0 + kr1 * r2 + kr2 * r4 + kr3 * r6).clamp(0.5, 1.5);
                    lut.push(scale);
                }
                return Some(LensDistortionModel {
                    source: "DNG WarpRectilinear".to_string(),
                    center: [cx.clamp(0.0, 1.0), cy.clamp(0.0, 1.0)],
                    radial_scale_lut: lut,
                    tangential: [kt0, kt1],
                });
            }
        }

        // Opcode 2: standard DNG 1.3 WarpFisheye (4*f64 kr0..kr3 per plane + cx, cy).
        // Also accept legacy ID=5 only when payload >= 52 bytes with valid plane count.
        if (opcode_id == 2 || opcode_id == 5) && p.len() >= 4 + 4 * 8 + 16 {
            let planes = u32::from_be_bytes(p[0..4].try_into().ok()?) as usize;
            if planes >= 1 && p.len() >= 4 + planes * 32 + 16 {
                let base = if planes >= 2 { 4 + 32 } else { 4 };
                let kr0 = read_f64(base)? as f32;
                let kr1 = read_f64(base + 8)? as f32;
                let kr2 = read_f64(base + 16)? as f32;
                let kr3 = read_f64(base + 24)? as f32;
                let tail = 4 + planes * 32;
                let cx = read_f64(tail)? as f32;
                let cy = read_f64(tail + 8)? as f32;

                let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
                for i in 0..DISTORTION_LUT_LEN {
                    let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
                    let r2 = r * r;
                    let r4 = r2 * r2;
                    let r6 = r4 * r2;
                    let scale = (kr0 + kr1 * r2 + kr2 * r4 + kr3 * r6).clamp(0.5, 1.5);
                    lut.push(scale);
                }
                return Some(LensDistortionModel {
                    source: "DNG WarpFisheye".to_string(),
                    center: [cx.clamp(0.0, 1.0), cy.clamp(0.0, 1.0)],
                    radial_scale_lut: lut,
                    tangential: [0.0, 0.0],
                });
            }
        }

        // Opcode 14: WarpRectilinear2 (DNG 1.6: numPlanes, [kr0..kr4, kt0..kt1](7*f64) per plane, cx, cy, fScale)
        if opcode_id == 14 && p.len() >= 4 + 7 * 8 + 16 {
            let planes = u32::from_be_bytes(p[0..4].try_into().ok()?) as usize;
            if planes >= 1 && p.len() >= 4 + planes * 56 + 16 {
                let base = if planes >= 2 { 4 + 56 } else { 4 };
                let kr0 = read_f64(base)? as f32;
                let kr1 = read_f64(base + 8)? as f32;
                let kr2 = read_f64(base + 16)? as f32;
                let kr3 = read_f64(base + 24)? as f32;
                let kr4 = read_f64(base + 32)? as f32;
                let kt0 = read_f64(base + 40)? as f32;
                let kt1 = read_f64(base + 48)? as f32;
                let tail = 4 + planes * 56;
                let cx = read_f64(tail)? as f32;
                let cy = read_f64(tail + 8)? as f32;

                let mut lut = Vec::with_capacity(DISTORTION_LUT_LEN);
                for i in 0..DISTORTION_LUT_LEN {
                    let r = i as f32 / (DISTORTION_LUT_LEN - 1) as f32;
                    let r2 = r * r;
                    let r4 = r2 * r2;
                    let r6 = r4 * r2;
                    let r8 = r4 * r4;
                    let scale = (kr0 + kr1 * r2 + kr2 * r4 + kr3 * r6 + kr4 * r8).clamp(0.5, 1.5);
                    lut.push(scale);
                }
                return Some(LensDistortionModel {
                    source: "DNG WarpRectilinear2".to_string(),
                    center: [cx.clamp(0.0, 1.0), cy.clamp(0.0, 1.0)],
                    radial_scale_lut: lut,
                    tangential: [kt0, kt1],
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod android_opcode3_tests {
    use super::*;

    #[test]
    fn round41_android_lens_distortion_opcode3_parses_cleanly() {
        // Simulates the exact 88-byte big-endian DNG 1.3 OpcodeList3 (WarpRectilinear ID=4)
        // generated by PhotonCameraController.buildDngWarpRectilinearOpcodeList3.
        let mut bytes = Vec::with_capacity(88);
        bytes.extend_from_slice(&1u32.to_be_bytes()); // numOpcodes
        bytes.extend_from_slice(&4u32.to_be_bytes()); // WarpRectilinear
        bytes.extend_from_slice(&0x01030000u32.to_be_bytes()); // DNG 1.3.0.0
        bytes.extend_from_slice(&0u32.to_be_bytes()); // flags
        bytes.extend_from_slice(&68u32.to_be_bytes()); // paramSize
        bytes.extend_from_slice(&1u32.to_be_bytes()); // planes = 1
        let kr0: f64 = 1.0;
        let kr1: f64 = -0.08;
        let kr2: f64 = 0.02;
        let kr3: f64 = 0.0;
        let kt0: f64 = 0.001;
        let kt1: f64 = -0.0005;
        let cx: f64 = 0.502;
        let cy: f64 = 0.498;
        for v in [kr0, kr1, kr2, kr3, kt0, kt1, cx, cy] {
            bytes.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(bytes.len(), 88);

        let model = parse_dng_opcode3_distortion(&bytes).expect("must parse Android WarpRectilinear");
        assert_eq!(model.source, "DNG WarpRectilinear");
        assert!((model.center[0] - 0.502).abs() < 1e-4);
        assert!((model.center[1] - 0.498).abs() < 1e-4);
        assert!((model.radial_scale_lut[0] - 1.0).abs() < 1e-5);
        // At r = 1.0: 1.0 - 0.08 + 0.02 = 0.94
        assert!((model.radial_scale_lut[DISTORTION_LUT_LEN - 1] - 0.94).abs() < 1e-4);
        assert!((model.tangential[0] - 0.001).abs() < 1e-5);
        assert!((model.tangential[1] - (-0.0005)).abs() < 1e-5);
    }

    #[test]
    fn round45_merged_opcode3_with_leading_gainmap_and_warp_rectilinear_parses() {
        // Simulates Android DngCreator writing a leading GainMap (ID=9) in OpcodeList3,
        // then PhotonCameraController.mergeOpcodeList3 incrementing numOpcodes to 2 and
        // appending our 84-byte WarpRectilinear (ID=4) opcode.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&2u32.to_be_bytes()); // numOpcodes = 2
        // Opcode #1: dummy GainMap (ID=9, paramSize=12)
        bytes.extend_from_slice(&9u32.to_be_bytes());
        bytes.extend_from_slice(&0x01030000u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&12u32.to_be_bytes());
        bytes.extend_from_slice(&[0u8; 12]);
        // Opcode #2: appended WarpRectilinear (ID=4, paramSize=68)
        bytes.extend_from_slice(&4u32.to_be_bytes());
        bytes.extend_from_slice(&0x01030000u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&68u32.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes()); // planes = 1
        for v in [1.0f64, -0.06, 0.01, 0.0, 0.0002, -0.0003, 0.5, 0.5] {
            bytes.extend_from_slice(&v.to_be_bytes());
        }

        let model = parse_dng_opcode3_distortion(&bytes)
            .expect("must skip leading GainMap and parse appended WarpRectilinear");
        assert_eq!(model.source, "DNG WarpRectilinear");
        assert!((model.radial_scale_lut[DISTORTION_LUT_LEN - 1] - 0.95).abs() < 1e-4);
    }

    #[test]
    fn round49_standard_dng_warp_rectilinear_id1_and_ignore_fix_bad_pixels_id4() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&2u32.to_be_bytes()); // numOpcodes = 2
        // Opcode #1: real FixBadPixelsConstant (ID=4, paramSize=8) -> must be skipped safely
        bytes.extend_from_slice(&4u32.to_be_bytes());
        bytes.extend_from_slice(&0x01030000u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&8u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        // Opcode #2: standard WarpRectilinear (ID=1, flags=1 Optional, paramSize=68)
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&0x01030000u32.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes()); // flags = Optional
        bytes.extend_from_slice(&68u32.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes()); // planes = 1
        for v in [1.0_f64, 0.06, 0.01, 0.0, 0.0, 0.0, 0.5, 0.5] {
            bytes.extend_from_slice(&v.to_be_bytes());
        }
        let model = parse_dng_opcode3_distortion(&bytes)
            .expect("must skip 8-byte FixBadPixelsConstant and parse standard ID=1 WarpRectilinear");
        assert_eq!(model.source, "DNG WarpRectilinear");
        let zoom = model.compute_inscribe_zoom(4000.0, 3000.0, 1.0);
        assert!(zoom < 0.99 && zoom > 0.85, "expected outward distortion to inscribe-zoom, got {zoom}");
        // Verify 100% of perimeter UVs map strictly inside [0, 1]^2 after inscribe zoom
        for i in 0..=64 {
            let t = i as f32 / 64.0;
            for (u, v) in [(t, 0.0), (t, 1.0), (0.0, t), (1.0, t)] {
                let eu = model.center[0] + (u - model.center[0]) * zoom;
                let ev = model.center[1] + (v - model.center[1]) * zoom;
                let w = model.eval_warped_uv_raw([eu, ev], 4000.0, 3000.0, 1.0);
                assert!(
                    w[0] >= 0.0 && w[0] <= 1.0 && w[1] >= 0.0 && w[1] <= 1.0,
                    "border ({u},{v}) escaped bounds: {w:?}"
                );
            }
        }
    }
}

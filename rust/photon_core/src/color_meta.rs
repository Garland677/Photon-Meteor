use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::ZlibDecoder;

use crate::schema::OutputColorSpace;

/// Detects embedded color space metadata from JPEG/JIF, PNG, or TIFF/DNG files.
pub fn detect_image_color_space(path: &Path) -> Option<OutputColorSpace> {
    let mut f = File::open(path).ok()?;
    let meta_len = std::fs::metadata(path).ok()?.len() as usize;
    let read_len = meta_len.min(2 * 1024 * 1024);
    let mut buf = vec![0_u8; read_len];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);

    if buf.len() >= 8 && &buf[0..8] == b"\x89PNG\r\n\x1a\n" {
        return detect_png_color_space(&buf);
    }
    if buf.len() >= 4 && buf[0] == 0xFF && buf[1] == 0xD8 {
        return detect_jpeg_color_space(&buf);
    }
    if buf.len() >= 8 && (buf.starts_with(b"II*\0") || buf.starts_with(b"MM\0*")) {
        if let Some(cs) = detect_tiff_color_space(&buf) {
            return Some(cs);
        }
        if meta_len > read_len {
            return detect_tiff_color_space_from_file(&mut f, &buf[..8], meta_len);
        }
        return None;
    }
    None
}

fn detect_png_color_space(data: &[u8]) -> Option<OutputColorSpace> {
    let mut pos = 8_usize;
    let mut icc_cs: Option<OutputColorSpace> = None;
    let mut srgb_present = false;
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(len)?;
        if payload_end + 4 > data.len() {
            break;
        }
        let payload = &data[payload_start..payload_end];
        match kind {
            b"cICP" if payload.len() >= 4 => {
                // ITU-T H.273 ColourPrimaries: 1 = BT.709/sRGB, 12 = Display P3, 9 = BT.2020
                return match payload[0] {
                    1 => Some(OutputColorSpace::SRgb),
                    12 => Some(OutputColorSpace::DisplayP3),
                    9 => Some(OutputColorSpace::Rec2020),
                    _ => icc_cs,
                };
            }
            b"iCCP" => {
                if let Some(nul) = payload.iter().position(|&b| b == 0) {
                    if nul + 2 <= payload.len() && payload[nul + 1] == 0 {
                        let mut dec = ZlibDecoder::new(&payload[nul + 2..]);
                        let mut icc = Vec::new();
                        if dec.read_to_end(&mut icc).is_ok() {
                            if let Some(cs) = classify_icc_profile(&icc) {
                                icc_cs = Some(cs);
                            }
                        }
                    }
                }
            }
            b"sRGB" => {
                srgb_present = true;
            }
            b"IDAT" | b"IEND" => break,
            _ => {}
        }
        pos = payload_end + 4;
    }
    icc_cs.or(if srgb_present { Some(OutputColorSpace::SRgb) } else { None })
}

fn detect_jpeg_color_space(data: &[u8]) -> Option<OutputColorSpace> {
    let mut pos = 2_usize;
    let mut icc_chunks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut icc_total = 0_u8;
    let mut exif_cs: Option<OutputColorSpace> = None;

    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            break;
        }
        let m = data[pos + 1];
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if m == 0x00 || (0xD0..=0xD7).contains(&m) {
            pos += 2;
            continue;
        }
        let seg_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > data.len() {
            break;
        }
        let seg = &data[pos + 4..pos + 2 + seg_len];
        if m == 0xE2 && seg.len() > 14 && &seg[0..12] == b"ICC_PROFILE\0" {
            let seq = seg[12];
            let tot = seg[13];
            icc_total = tot;
            icc_chunks.push((seq, seg[14..].to_vec()));
        } else if m == 0xE1 && seg.len() > 14 && &seg[0..6] == b"Exif\0\0" {
            if let Some(cs) = parse_exif_color_space_tag(&seg[6..]) {
                exif_cs = Some(cs);
            }
        }
        pos += 2 + seg_len;
    }

    if !icc_chunks.is_empty() {
        icc_chunks.sort_by_key(|(seq, _)| *seq);
        let mut full_icc = Vec::new();
        for (_, part) in icc_chunks {
            full_icc.extend_from_slice(&part);
        }
        let _ = icc_total;
        if let Some(cs) = classify_icc_profile(&full_icc) {
            return Some(cs);
        }
    }
    exif_cs
}

fn detect_tiff_color_space(data: &[u8]) -> Option<OutputColorSpace> {
    let little = match &data[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_rd = |off: usize| -> Option<u16> {
        let s = data.get(off..off + 2)?;
        Some(if little {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let u32_rd = |off: usize| -> Option<u32> {
        let s = data.get(off..off + 4)?;
        Some(if little {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    if u16_rd(2) != Some(42) {
        return None;
    }
    let ifd0 = u32_rd(4)? as usize;
    let cnt = u16_rd(ifd0)? as usize;
    for i in 0..cnt.min(256) {
        let e = ifd0 + 2 + i * 12;
        if e + 12 > data.len() {
            break;
        }
        let tag = u16_rd(e)?;
        let len = u32_rd(e + 4)? as usize;
        let off = u32_rd(e + 8)? as usize;
        if matches!(tag, 0x8773 | 0xC68F | 0xC691) && len >= 128 && off + len <= data.len() {
            if let Some(cs) = classify_icc_profile(&data[off..off + len]) {
                return Some(cs);
            }
        }
        if tag == 0x8769 {
            if let Some(cs) = scan_exif_ifd_for_color_space(data, off, little) {
                return Some(cs);
            }
        }
    }
    None
}

fn detect_tiff_color_space_from_file(
    f: &mut File,
    hdr: &[u8],
    file_len: usize,
) -> Option<OutputColorSpace> {
    let little = match &hdr[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd_u16 = |b: &[u8]| -> u16 {
        if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }
    };
    let rd_u32 = |b: &[u8]| -> u32 {
        if little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    let ifd0 = rd_u32(&hdr[4..8]) as usize;
    if ifd0 + 2 > file_len {
        return None;
    }
    f.seek(SeekFrom::Start(ifd0 as u64)).ok()?;
    let mut cnt_buf = [0u8; 2];
    f.read_exact(&mut cnt_buf).ok()?;
    let cnt = (rd_u16(&cnt_buf) as usize).min(256);
    let mut entries_buf = vec![0u8; cnt * 12];
    f.read_exact(&mut entries_buf).ok()?;
    for i in 0..cnt {
        let e = &entries_buf[i * 12..(i + 1) * 12];
        let tag = rd_u16(&e[0..2]);
        let len = rd_u32(&e[4..8]) as usize;
        let off = rd_u32(&e[8..12]) as usize;
        if matches!(tag, 0x8773 | 0xC68F | 0xC691) && (128..=4 * 1024 * 1024).contains(&len) && off + len <= file_len {
            f.seek(SeekFrom::Start(off as u64)).ok()?;
            let mut icc = vec![0u8; len];
            f.read_exact(&mut icc).ok()?;
            if let Some(cs) = classify_icc_profile(&icc) {
                return Some(cs);
            }
        }
    }
    None
}

fn parse_exif_color_space_tag(tiff: &[u8]) -> Option<OutputColorSpace> {
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_rd = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if little {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let u32_rd = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if little {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    let ifd0 = u32_rd(4)? as usize;
    let cnt = u16_rd(ifd0)? as usize;
    for i in 0..cnt.min(256) {
        let e = ifd0 + 2 + i * 12;
        if e + 12 > tiff.len() {
            break;
        }
        if u16_rd(e)? == 0x8769 {
            let exif_off = u32_rd(e + 8)? as usize;
            return scan_exif_ifd_for_color_space(tiff, exif_off, little);
        }
    }
    None
}

fn scan_exif_ifd_for_color_space(tiff: &[u8], off: usize, little: bool) -> Option<OutputColorSpace> {
    let u16_rd = |o: usize| -> Option<u16> {
        let s = tiff.get(o..o + 2)?;
        Some(if little {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let cnt = u16_rd(off)? as usize;
    for i in 0..cnt.min(256) {
        let e = off + 2 + i * 12;
        if e + 12 > tiff.len() {
            break;
        }
        if u16_rd(e)? == 0xA001 {
            let val = u16_rd(e + 8)?;
            if val == 1 {
                return Some(OutputColorSpace::SRgb);
            }
        }
    }
    None
}

/// Classifies an ICC v2/v4 profile into `OutputColorSpace` using D50 primary chromaticities (`rXYZ`/`gXYZ`/`bXYZ`)
/// and description tag fallback.
pub fn classify_icc_profile(icc: &[u8]) -> Option<OutputColorSpace> {
    if icc.len() < 132 || &icc[36..40] != b"acsp" {
        return None;
    }
    let tag_count = u32::from_be_bytes(icc[128..132].try_into().ok()?) as usize;
    let mut r_xyz: Option<[f32; 3]> = None;
    let mut g_xyz: Option<[f32; 3]> = None;
    let mut desc_text = String::new();

    for i in 0..tag_count.min(128) {
        let e = 132 + i * 12;
        if e + 12 > icc.len() {
            break;
        }
        let sig = &icc[e..e + 4];
        let off = u32::from_be_bytes(icc[e + 4..e + 8].try_into().ok()?) as usize;
        let size = u32::from_be_bytes(icc[e + 8..e + 12].try_into().ok()?) as usize;
        if off + size > icc.len() {
            continue;
        }
        let tag_data = &icc[off..off + size];
        if (sig == b"rXYZ" || sig == b"gXYZ") && size >= 20 && &tag_data[0..4] == b"XYZ " {
            let rd_s15 = |o: usize| -> f32 {
                i32::from_be_bytes(tag_data[o..o + 4].try_into().unwrap()) as f32 / 65536.0
            };
            let xyz = [rd_s15(8), rd_s15(12), rd_s15(16)];
            if sig == b"rXYZ" {
                r_xyz = Some(xyz);
            } else {
                g_xyz = Some(xyz);
            }
        } else if sig == b"desc" && size >= 12 {
            let ascii: String = tag_data[8..]
                .iter()
                .filter(|&&b| (32..=126).contains(&b))
                .map(|&b| b as char)
                .collect();
            desc_text = ascii.to_ascii_lowercase();
        }
    }

    if let (Some(r), Some(g)) = (r_xyz, g_xyz) {
        // D50-adapted primaries:
        // sRGB:       rX=0.4361, rY=0.2225, gX=0.3851, gY=0.7169
        // Display P3: rX=0.5151, rY=0.2412, gX=0.2920, gY=0.6922
        // Rec.2020:   rX=0.6735, rY=0.2790, gX=0.1657, gY=0.6753
        let d_srgb = (r[0] - 0.4361).powi(2) + (g[0] - 0.3851).powi(2);
        let d_p3 = (r[0] - 0.5151).powi(2) + (g[0] - 0.2920).powi(2);
        let d_2020 = (r[0] - 0.6735).powi(2) + (g[0] - 0.1657).powi(2);
        let min_d = d_srgb.min(d_p3).min(d_2020);
        if min_d < 0.012 {
            if (min_d - d_2020).abs() < 1e-7 {
                return Some(OutputColorSpace::Rec2020);
            }
            if (min_d - d_p3).abs() < 1e-7 {
                return Some(OutputColorSpace::DisplayP3);
            }
            return Some(OutputColorSpace::SRgb);
        }
    }

    if desc_text.contains("2020") {
        return Some(OutputColorSpace::Rec2020);
    }
    if desc_text.contains("display p3") || desc_text.contains("dci-p3") || desc_text.contains("p3") {
        return Some(OutputColorSpace::DisplayP3);
    }
    if desc_text.contains("srgb") {
        return Some(OutputColorSpace::SRgb);
    }
    None
}

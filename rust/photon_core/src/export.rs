use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use flate2::write::ZlibEncoder;
use flate2::Compression;
use image::codecs::tiff::TiffEncoder;
use image::{ExtendedColorType, ImageEncoder};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::distortion::extract_cr3_cmt_tiff;
use crate::jpeg_enc::{build_icc_profile, encode_luma8_optimized, encode_rgb8_420_optimized};
use crate::schema::OutputColorSpace;
use crate::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Tiff8,
    Tiff16,
    #[default]
    Jpeg,
    Png,
    UltraHdrJpeg,
}

fn default_thumb_edge() -> u32 {
    380
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub quality: u8,
    pub keep_metadata: bool,
    pub keep_gps: bool,
    pub color_space: Option<OutputColorSpace>,
    #[serde(default)]
    pub thumbnail_path: Option<String>,
    #[serde(default = "default_thumb_edge")]
    pub thumbnail_max_edge: u32,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            quality: 97,
            keep_metadata: true,
            keep_gps: false,
            color_space: None,
            thumbnail_path: None,
            thumbnail_max_edge: default_thumb_edge(),
        }
    }
}

/// Compact downsampled HDR & SDR luminance grid (`<= 1024px` long edge, ~6 MB) accumulated
/// directly during Ideal Sensor finalization, avoiding 800 MB full-res HDR + 200 MB log-gain buffers.
#[derive(Debug, Clone)]
pub struct GainMapGrid {
    pub width: u32,
    pub height: u32,
    pub hdr_luma: Vec<f32>,
    pub sdr_luma: Vec<f32>,
}

#[inline]
pub fn compute_gain_map_dims(width: u32, height: u32) -> (u32, u32) {
    let mut gw = (width / 4).max(1);
    let mut gh = (height / 4).max(1);
    let long = gw.max(gh);
    if long > 1024 {
        let s = 1024.0 / long as f32;
        gw = (gw as f32 * s).round().max(1.0) as u32;
        gh = (gh as f32 * s).round().max(1.0) as u32;
    }
    (gw, gh)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub ok: bool,
    pub output_path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    #[serde(default)]
    pub decode_ms: u64,
    #[serde(default)]
    pub gpu_spectral_ms: u64,
    #[serde(default)]
    pub sensor_finalize_ms: u64,
    #[serde(default)]
    pub encode_ms: u64,
    #[serde(default)]
    pub total_ms: u64,
    #[serde(default)]
    pub fast_dec: bool,
    #[serde(default)]
    pub gpu_fast_path: bool,
}

/// Exports rendered pixels to disk in 8/16-bit TIFF, PNG, JPEG, or Ultra HDR JPEG with
/// independent EXIF metadata and GPS preservation toggles.
#[allow(clippy::too_many_arguments)]
pub fn export_rendered_image(
    source_path: Option<&Path>,
    out_path: &Path,
    width: u32,
    height: u32,
    rgba8: &[u8],
    rgba16: Option<&[u16]>,
    hdr_linear_rec2020: Option<&[[f32; 4]]>,
    opts: &ExportOptions,
) -> Result<ExportResult, CoreError> {
    export_rendered_image_ext(
        source_path,
        out_path,
        width,
        height,
        rgba8,
        rgba16,
        hdr_linear_rec2020,
        None,
        opts,
    )
}

/// Extended export entry point supporting compact `GainMapGrid` for Ultra HDR JPEG and
/// optional in-memory PNG thumbnail emission (`opts.thumbnail_path`).
#[allow(clippy::too_many_arguments)]
pub fn export_rendered_image_ext(
    source_path: Option<&Path>,
    out_path: &Path,
    width: u32,
    height: u32,
    rgba8: &[u8],
    rgba16: Option<&[u16]>,
    hdr_linear_rec2020: Option<&[[f32; 4]]>,
    gain_map_grid: Option<&GainMapGrid>,
    opts: &ExportOptions,
) -> Result<ExportResult, CoreError> {
    let t_encode = std::time::Instant::now();
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }

    let exif_tiff = if opts.keep_metadata {
        source_path.and_then(|p| build_clean_exif_tiff(p, opts.keep_gps))
    } else {
        None
    };

    let eff_cs = opts.color_space.unwrap_or(OutputColorSpace::SRgb);
    let icc_profile = build_icc_profile(eff_cs);

    let bytes_written = match opts.format {
        ExportFormat::Tiff8 => write_tiff8(out_path, width, height, rgba8, Some(&icc_profile))?,
        ExportFormat::Tiff16 => write_tiff16(out_path, width, height, rgba8, rgba16, Some(&icc_profile))?,
        ExportFormat::Png => {
            write_png(out_path, width, height, rgba8, rgba16, exif_tiff.as_deref(), Some(&icc_profile))?
        }
        ExportFormat::Jpeg => {
            let quality = opts.quality.clamp(10, 100);
            let jpg = encode_rgb8_jpeg(width, height, rgba8, quality)?;
            let mut segs = Vec::new();
            if let Some(exif) = exif_tiff.as_deref() {
                segs.push(build_app1_exif(exif));
            }
            segs.push(build_app2_icc(&icc_profile));
            write_jpeg_with_segments(out_path, &jpg, &segs)?
        }
        ExportFormat::UltraHdrJpeg => {
            let quality = opts.quality.clamp(10, 100);
            let uhdr = if let Some(grid) = gain_map_grid {
                encode_ultra_hdr_jpeg_from_gain_grid(
                    width,
                    height,
                    rgba8,
                    grid,
                    quality,
                    exif_tiff.as_deref(),
                    Some(&icc_profile),
                )?
            } else {
                let hdr_slice = hdr_linear_rec2020.ok_or_else(|| {
                    CoreError::Io("HDR linear buffer or GainMapGrid required for Ultra HDR JPEG export".to_string())
                })?;
                encode_ultra_hdr_jpeg_with_cs(
                    width,
                    height,
                    rgba8,
                    hdr_slice,
                    quality,
                    exif_tiff.as_deref(),
                    eff_cs,
                    Some(&icc_profile),
                )?
            };
            std::fs::write(out_path, &uhdr).map_err(|e| CoreError::Io(e.to_string()))?;
            uhdr.len()
        }
    };

    if let Some(ref thumb_path_str) = opts.thumbnail_path {
        if !thumb_path_str.is_empty() {
            let _ = write_fast_thumbnail_png(
                Path::new(thumb_path_str),
                width,
                height,
                rgba8,
                opts.thumbnail_max_edge.clamp(64, 1024),
            );
        }
    }

    let encode_ms = t_encode.elapsed().as_millis() as u64;
    Ok(ExportResult {
        ok: true,
        output_path: out_path.display().to_string(),
        width,
        height,
        bytes: bytes_written,
        decode_ms: 0,
        gpu_spectral_ms: 0,
        sensor_finalize_ms: 0,
        encode_ms,
        total_ms: encode_ms,
        fast_dec: false,
        gpu_fast_path: false,
    })
}

fn write_fast_thumbnail_png(
    out_path: &Path,
    width: u32,
    height: u32,
    rgba8: &[u8],
    max_edge: u32,
) -> Result<(), CoreError> {
    let wu = width as usize;
    let hu = height as usize;
    if wu == 0 || hu == 0 || rgba8.len() < wu * hu * 4 {
        return Err(CoreError::Io("invalid thumbnail input buffer".to_string()));
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let long = width.max(height);
    let (tw, th) = if long > max_edge {
        let s = max_edge as f32 / long as f32;
        (
            ((width as f32 * s).round() as u32).max(1),
            ((height as f32 * s).round() as u32).max(1),
        )
    } else {
        (width, height)
    };
    let twu = tw as usize;
    let thu = th as usize;
    let mut rgb = vec![0u8; twu * thu * 3];

    rgb.par_chunks_mut(twu * 3)
        .enumerate()
        .for_each(|(ty, out_row)| {
            let sy0 = (ty * hu) / thu;
            let sy1 = (((ty + 1) * hu) / thu).max(sy0 + 1).min(hu);
            let step_y = ((sy1 - sy0) / 4).max(1);
            for tx in 0..twu {
                let sx0 = (tx * wu) / twu;
                let sx1 = (((tx + 1) * wu) / twu).max(sx0 + 1).min(wu);
                let step_x = ((sx1 - sx0) / 4).max(1);
                let mut sr = 0_u32;
                let mut sg = 0_u32;
                let mut sb = 0_u32;
                let mut cnt = 0_u32;
                let mut sy = sy0;
                while sy < sy1 {
                    let row_off = sy * wu;
                    let mut sx = sx0;
                    while sx < sx1 {
                        let p = (row_off + sx) * 4;
                        sr += rgba8[p] as u32;
                        sg += rgba8[p + 1] as u32;
                        sb += rgba8[p + 2] as u32;
                        cnt += 1;
                        sx += step_x;
                    }
                    sy += step_y;
                }
                let inv = cnt.max(1);
                out_row[tx * 3] = (sr / inv) as u8;
                out_row[tx * 3 + 1] = (sg / inv) as u8;
                out_row[tx * 3 + 2] = (sb / inv) as u8;
            }
        });

    let tmp_path = out_path.with_extension("png.tmp");
    {
        let file = File::create(&tmp_path).map_err(|e| CoreError::Io(e.to_string()))?;
        let mut encoder = png::Encoder::new(BufWriter::new(file), tw, th);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| CoreError::Io(e.to_string()))?;
        writer
            .write_image_data(&rgb)
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }
    std::fs::rename(&tmp_path, out_path).map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(())
}

fn rgba8_to_rgb8(rgba8: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba8.len() / 4) * 3);
    for px in rgba8.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    rgb
}

/// Injects a standard TIFF ICCProfile tag (Tag 34675 / 0x8773, Type 7 UNDEFINED) into IFD0
/// by appending the ICC payload and a tag-sorted copy of IFD0 at EOF, then repointing the
/// TIFF header's IFD0 offset. Leaves all existing strip/data offsets untouched.
fn inject_tiff_icc_profile(tiff: &[u8], icc: &[u8]) -> Result<Vec<u8>, CoreError> {
    if tiff.len() < 8 || icc.is_empty() {
        return Ok(tiff.to_vec());
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Ok(tiff.to_vec()),
    };
    let rd_u16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if little { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
    };
    let rd_u32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if little {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    let wr_u16 = |dst: &mut Vec<u8>, v: u16| {
        if little { dst.extend_from_slice(&v.to_le_bytes()); } else { dst.extend_from_slice(&v.to_be_bytes()); }
    };
    let wr_u32 = |dst: &mut Vec<u8>, v: u32| {
        if little { dst.extend_from_slice(&v.to_le_bytes()); } else { dst.extend_from_slice(&v.to_be_bytes()); }
    };
    if rd_u16(2) != Some(42) {
        return Ok(tiff.to_vec());
    }
    let Some(ifd0_off) = rd_u32(4).map(|v| v as usize) else { return Ok(tiff.to_vec()); };
    let Some(cnt) = rd_u16(ifd0_off).map(|v| v as usize) else { return Ok(tiff.to_vec()); };
    let entries_end = ifd0_off + 2 + cnt * 12;
    if entries_end + 4 > tiff.len() {
        return Ok(tiff.to_vec());
    }
    let next_ifd = rd_u32(entries_end).unwrap_or(0);
    let mut entries: Vec<(u16, [u8; 12])> = Vec::with_capacity(cnt + 1);
    for i in 0..cnt {
        let e = ifd0_off + 2 + i * 12;
        let tag = rd_u16(e).unwrap_or(0);
        if tag == 0x8773 {
            continue;
        }
        let mut raw = [0u8; 12];
        raw.copy_from_slice(&tiff[e..e + 12]);
        entries.push((tag, raw));
    }

    let mut out = Vec::with_capacity(tiff.len() + icc.len() + (entries.len() + 1) * 12 + 16);
    out.extend_from_slice(tiff);
    if out.len() % 2 == 1 {
        out.push(0);
    }
    let icc_off = out.len() as u32;
    out.extend_from_slice(icc);
    if out.len() % 2 == 1 {
        out.push(0);
    }

    let mut icc_entry = Vec::with_capacity(12);
    wr_u16(&mut icc_entry, 0x8773); // ICCProfile (34675)
    wr_u16(&mut icc_entry, 7);      // UNDEFINED
    wr_u32(&mut icc_entry, icc.len() as u32);
    wr_u32(&mut icc_entry, icc_off);
    let mut icc_raw = [0u8; 12];
    icc_raw.copy_from_slice(&icc_entry);
    entries.push((0x8773, icc_raw));
    entries.sort_by_key(|(tag, _)| *tag);

    let new_ifd_off = out.len() as u32;
    wr_u16(&mut out, entries.len() as u16);
    for (_, raw) in &entries {
        out.extend_from_slice(raw);
    }
    wr_u32(&mut out, next_ifd);

    let ptr_bytes = if little { new_ifd_off.to_le_bytes() } else { new_ifd_off.to_be_bytes() };
    out[4..8].copy_from_slice(&ptr_bytes);
    Ok(out)
}

fn write_tiff8(
    out_path: &Path,
    w: u32,
    h: u32,
    rgba8: &[u8],
    icc_profile: Option<&[u8]>,
) -> Result<usize, CoreError> {
    let rgb = rgba8_to_rgb8(rgba8);
    let mut tiff_buf = Vec::new();
    {
        let encoder = TiffEncoder::new(std::io::Cursor::new(&mut tiff_buf));
        encoder
            .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }
    if let Some(icc) = icc_profile {
        tiff_buf = inject_tiff_icc_profile(&tiff_buf, icc)?;
    }
    std::fs::write(out_path, &tiff_buf).map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(tiff_buf.len())
}

fn write_tiff16(
    out_path: &Path,
    w: u32,
    h: u32,
    rgba8: &[u8],
    rgba16: Option<&[u16]>,
    icc_profile: Option<&[u8]>,
) -> Result<usize, CoreError> {
    let mut rgb16: Vec<u16> = Vec::with_capacity((w as usize) * (h as usize) * 3);
    if let Some(src16) = rgba16 {
        for px in src16.chunks_exact(4) {
            rgb16.push(px[0]);
            rgb16.push(px[1]);
            rgb16.push(px[2]);
        }
    } else {
        for px in rgba8.chunks_exact(4) {
            rgb16.push((px[0] as u16) * 257);
            rgb16.push((px[1] as u16) * 257);
            rgb16.push((px[2] as u16) * 257);
        }
    }
    let mut byte_buf = Vec::with_capacity(rgb16.len() * 2);
    for v in &rgb16 {
        byte_buf.extend_from_slice(&v.to_ne_bytes());
    }
    let mut tiff_buf = Vec::new();
    {
        let encoder = TiffEncoder::new(std::io::Cursor::new(&mut tiff_buf));
        encoder
            .write_image(&byte_buf, w, h, ExtendedColorType::Rgb16)
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }
    if let Some(icc) = icc_profile {
        tiff_buf = inject_tiff_icc_profile(&tiff_buf, icc)?;
    }
    std::fs::write(out_path, &tiff_buf).map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(tiff_buf.len())
}

fn write_png(
    out_path: &Path,
    w: u32,
    h: u32,
    rgba8: &[u8],
    rgba16: Option<&[u16]>,
    exif_tiff: Option<&[u8]>,
    icc_profile: Option<&[u8]>,
) -> Result<usize, CoreError> {
    let mut buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buf, w, h);
        encoder.set_color(png::ColorType::Rgb);
        if let Some(src16) = rgba16 {
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().map_err(|e| CoreError::Io(e.to_string()))?;
            let mut bytes = Vec::with_capacity((w as usize) * (h as usize) * 6);
            for px in src16.chunks_exact(4) {
                bytes.extend_from_slice(&px[0].to_be_bytes());
                bytes.extend_from_slice(&px[1].to_be_bytes());
                bytes.extend_from_slice(&px[2].to_be_bytes());
            }
            writer
                .write_image_data(&bytes)
                .map_err(|e| CoreError::Io(e.to_string()))?;
        } else {
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|e| CoreError::Io(e.to_string()))?;
            let rgb = rgba8_to_rgb8(rgba8);
            writer
                .write_image_data(&rgb)
                .map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }

    if let Some(icc) = icc_profile {
        buf = inject_png_iccp_chunk(&buf, icc);
    }
    if let Some(exif) = exif_tiff {
        buf = inject_png_exif_chunk(&buf, exif);
    }

    std::fs::write(out_path, &buf).map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(buf.len())
}

fn inject_png_chunk(png_bytes: &[u8], tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    // PNG signature (8) + IHDR chunk (4 len + 4 type + 13 data + 4 crc = 25) = 33 bytes
    if png_bytes.len() < 33 || &png_bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return png_bytes.to_vec();
    }
    let mut out = Vec::with_capacity(png_bytes.len() + payload.len() + 12);
    out.extend_from_slice(&png_bytes[..33]);

    let len = (payload.len() as u32).to_be_bytes();
    out.extend_from_slice(&len);
    out.extend_from_slice(tag);
    out.extend_from_slice(payload);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(tag);
    hasher.update(payload);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());

    out.extend_from_slice(&png_bytes[33..]);
    out
}

fn inject_png_exif_chunk(png_bytes: &[u8], exif_tiff: &[u8]) -> Vec<u8> {
    inject_png_chunk(png_bytes, b"eXIf", exif_tiff)
}

fn inject_png_iccp_chunk(png_bytes: &[u8], icc_profile: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    if enc.write_all(icc_profile).is_err() {
        return png_bytes.to_vec();
    }
    let Ok(compressed) = enc.finish() else {
        return png_bytes.to_vec();
    };
    let mut payload = Vec::with_capacity(16 + compressed.len());
    payload.extend_from_slice(b"PhotonMeteor\0\0");
    payload.extend_from_slice(&compressed);
    inject_png_chunk(png_bytes, b"iCCP", &payload)
}

fn encode_rgb8_jpeg(w: u32, h: u32, rgba8: &[u8], quality: u8) -> Result<Vec<u8>, CoreError> {
    encode_rgb8_420_optimized(w, h, rgba8, quality)
}

fn encode_luma8_jpeg(w: u32, h: u32, gray: &[u8], quality: u8) -> Result<Vec<u8>, CoreError> {
    encode_luma8_optimized(w, h, gray, quality)
}

fn build_app2_icc(icc: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(14 + icc.len());
    payload.extend_from_slice(b"ICC_PROFILE\0");
    payload.push(1);
    payload.push(1);
    payload.extend_from_slice(icc);
    jpeg_segment(0xE2, &payload)
}

fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let total_len = (payload.len() + 2) as u16;
    let mut seg = Vec::with_capacity(payload.len() + 4);
    seg.push(0xFF);
    seg.push(marker);
    seg.extend_from_slice(&total_len.to_be_bytes());
    seg.extend_from_slice(payload);
    seg
}

fn build_app1_exif(tiff: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(6 + tiff.len());
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(tiff);
    jpeg_segment(0xE1, &payload)
}

fn build_app1_xmp(xml: &str) -> Vec<u8> {
    let ns = b"http://ns.adobe.com/xap/1.0/\0";
    let mut payload = Vec::with_capacity(ns.len() + xml.len());
    payload.extend_from_slice(ns);
    payload.extend_from_slice(xml.as_bytes());
    jpeg_segment(0xE1, &payload)
}

/// Returns the byte offset right after SOI + leading APP0 (JFIF) if present,
/// so injected APP1 (EXIF/XMP) and APP2 (ICC) segments strictly follow JFIF order.
fn jpeg_insert_offset_after_app0(jpeg: &[u8]) -> usize {
    if jpeg.len() >= 6 && jpeg[2] == 0xFF && jpeg[3] == 0xE0 {
        let seg_len = u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
        if seg_len >= 2 && 4 + seg_len <= jpeg.len() {
            return 4 + seg_len;
        }
    }
    2
}

fn write_jpeg_with_segments(
    out_path: &Path,
    jpeg: &[u8],
    segments: &[Vec<u8>],
) -> Result<usize, CoreError> {
    use std::io::Write;
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return Err(CoreError::Io("invalid JPEG stream".to_string()));
    }
    let split = jpeg_insert_offset_after_app0(jpeg);
    let file = File::create(out_path).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut writer = BufWriter::new(file);
    writer.write_all(&jpeg[..split]).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut total = split;
    for seg in segments {
        writer.write_all(seg).map_err(|e| CoreError::Io(e.to_string()))?;
        total += seg.len();
    }
    writer.write_all(&jpeg[split..]).map_err(|e| CoreError::Io(e.to_string()))?;
    total += jpeg.len() - split;
    writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(total)
}

fn inject_jpeg_segments(jpeg: &[u8], segments: &[Vec<u8>]) -> Result<Vec<u8>, CoreError> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return Err(CoreError::Io("invalid JPEG stream".to_string()));
    }
    let split = jpeg_insert_offset_after_app0(jpeg);
    let extra_len: usize = segments.iter().map(|s| s.len()).sum();
    let mut out = Vec::with_capacity(jpeg.len() + extra_len);
    out.extend_from_slice(&jpeg[..split]); // SOI (+ APP0 JFIF if present)
    for seg in segments {
        out.extend_from_slice(seg);
    }
    out.extend_from_slice(&jpeg[split..]);
    Ok(out)
}

fn srgb_u8_linear_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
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

/// Pure-Rust Ultra HDR JPEG encoder compliant with Google Ultra HDR v1 (XMP hdrgm + Container),
/// MPF APP2 multi-picture index, and ISO/IEC 21496-1 gain map metadata.
pub fn encode_ultra_hdr_jpeg(
    width: u32,
    height: u32,
    rgba8: &[u8],
    hdr_linear_rec2020: &[[f32; 4]],
    quality: u8,
    exif_tiff: Option<&[u8]>,
) -> Result<Vec<u8>, CoreError> {
    encode_ultra_hdr_jpeg_with_cs(
        width,
        height,
        rgba8,
        hdr_linear_rec2020,
        quality,
        exif_tiff,
        OutputColorSpace::SRgb,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn encode_ultra_hdr_jpeg_from_gain_grid(
    width: u32,
    height: u32,
    rgba8: &[u8],
    grid: &GainMapGrid,
    quality: u8,
    exif_tiff: Option<&[u8]>,
    icc_profile: Option<&[u8]>,
) -> Result<Vec<u8>, CoreError> {
    let wu = width as usize;
    let hu = height as usize;
    let px_count = wu * hu;
    let g_count = (grid.width as usize) * (grid.height as usize);
    if rgba8.len() < px_count * 4
        || grid.hdr_luma.len() < g_count
        || grid.sdr_luma.len() < g_count
    {
        return Err(CoreError::Io("Ultra HDR GainMapGrid buffer size mismatch".to_string()));
    }

    const OFFSET: f32 = 0.015625; // 1/64
    let mut down_gains = Vec::with_capacity(g_count);
    let mut min_g = 0.0_f32;
    let mut max_g = 0.5_f32;

    for i in 0..g_count {
        let y_hdr = grid.hdr_luma[i].max(0.0);
        let y_sdr = grid.sdr_luma[i].max(0.0);
        let g = ((y_hdr + OFFSET) / (y_sdr + OFFSET)).log2().clamp(-6.0, 8.0);
        if g < min_g {
            min_g = g;
        }
        if g > max_g {
            max_g = g;
        }
        down_gains.push(g);
    }

    assemble_ultra_hdr_jpeg_from_down_gains(
        width,
        height,
        rgba8,
        grid.width,
        grid.height,
        &down_gains,
        min_g,
        max_g,
        quality,
        exif_tiff,
        icc_profile,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn encode_ultra_hdr_jpeg_with_cs(
    width: u32,
    height: u32,
    rgba8: &[u8],
    hdr_linear_rec2020: &[[f32; 4]],
    quality: u8,
    exif_tiff: Option<&[u8]>,
    color_space: OutputColorSpace,
    icc_profile: Option<&[u8]>,
) -> Result<Vec<u8>, CoreError> {
    let wu = width as usize;
    let hu = height as usize;
    let px_count = wu * hu;
    if rgba8.len() < px_count * 4 || hdr_linear_rec2020.len() < px_count {
        return Err(CoreError::Io("Ultra HDR buffer size mismatch".to_string()));
    }

    let (ly_r, ly_g, ly_b) = match color_space {
        OutputColorSpace::SRgb => (0.2126_f32, 0.7152, 0.0722),
        OutputColorSpace::DisplayP3 => (0.22897_f32, 0.69174, 0.07929),
        OutputColorSpace::Rec2020 => (0.26270_f32, 0.67800, 0.05930),
    };
    let srgb_lut = srgb_u8_linear_lut();

    let (gw, gh) = compute_gain_map_dims(width, height);
    let gwu = gw as usize;
    let ghu = gh as usize;
    const OFFSET: f32 = 0.015625; // 1/64

    // Compute downsampled GainMap directly per target cell in parallel (zero 200MB `log_gains` vec,
    // zero per-pixel `powf`, 64x fewer `log2` calls).
    let down_gains: Vec<f32> = (0..ghu)
        .into_par_iter()
        .flat_map_iter(|gy| {
            let y0 = (gy * hu) / ghu;
            let y1 = (((gy + 1) * hu) / ghu).max(y0 + 1).min(hu);
            (0..gwu).map(move |gx| {
                let x0 = (gx * wu) / gwu;
                let x1 = (((gx + 1) * wu) / gwu).max(x0 + 1).min(wu);
                let mut sum_hdr = 0.0_f32;
                let mut sum_sdr = 0.0_f32;
                let mut cnt = 0_usize;
                for sy in y0..y1 {
                    let row_off = sy * wu;
                    for sx in x0..x1 {
                        let idx = row_off + sx;
                        let base = idx * 4;
                        let sr = srgb_lut[rgba8[base] as usize];
                        let sg = srgb_lut[rgba8[base + 1] as usize];
                        let sb = srgb_lut[rgba8[base + 2] as usize];
                        sum_sdr += (ly_r * sr + ly_g * sg + ly_b * sb).max(0.0);

                        let h = hdr_linear_rec2020[idx];
                        sum_hdr += (0.26270021 * h[0] + 0.67799807 * h[1] + 0.05930172 * h[2]).max(0.0);
                        cnt += 1;
                    }
                }
                let inv_c = 1.0 / (cnt.max(1) as f32);
                let y_hdr = sum_hdr * inv_c;
                let y_sdr = sum_sdr * inv_c;
                ((y_hdr + OFFSET) / (y_sdr + OFFSET)).log2().clamp(-6.0, 8.0)
            })
        })
        .collect();

    let mut min_g = 0.0_f32;
    let mut max_g = 0.5_f32;
    for &g in &down_gains {
        if g < min_g {
            min_g = g;
        }
        if g > max_g {
            max_g = g;
        }
    }

    assemble_ultra_hdr_jpeg_from_down_gains(
        width,
        height,
        rgba8,
        gw,
        gh,
        &down_gains,
        min_g,
        max_g,
        quality,
        exif_tiff,
        icc_profile,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble_ultra_hdr_jpeg_from_down_gains(
    width: u32,
    height: u32,
    rgba8: &[u8],
    gw: u32,
    gh: u32,
    down_gains: &[f32],
    min_g: f32,
    max_g: f32,
    quality: u8,
    exif_tiff: Option<&[u8]>,
    icc_profile: Option<&[u8]>,
) -> Result<Vec<u8>, CoreError> {

    let span = (max_g - min_g).max(0.25);
    let gain_gray: Vec<u8> = down_gains
        .iter()
        .map(|&g| (((g - min_g) / span).clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect();

    // 1. Encode secondary GainMap JPEG at fixed quality 80 with hdrgm XMP + ISO 21496-1 APP2
    let raw_gain_jpg = encode_luma8_jpeg(gw, gh, &gain_gray, 80)?;
    let gain_xmp = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" \
hdrgm:Version=\"1.0\" hdrgm:GainMapMin=\"{min_g:.6}\" hdrgm:GainMapMax=\"{max_g:.6}\" \
hdrgm:Gamma=\"1.0\" hdrgm:OffsetSDR=\"0.015625\" hdrgm:OffsetHDR=\"0.015625\" \
hdrgm:HDRCapacityMin=\"0.0\" hdrgm:HDRCapacityMax=\"{max_g:.6}\" hdrgm:BaseRenditionIsHDR=\"False\"/>\
</rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
    );
    let gain_iso_app2 = build_iso21496_payload(min_g, max_g);
    let gain_jpg = inject_jpeg_segments(
        &raw_gain_jpg,
        &[
            build_app1_xmp(&gain_xmp),
            jpeg_segment(0xE2, &gain_iso_app2),
        ],
    )?;

    // 2. Build primary XMP declaring Container:Directory with exact GainMap byte length
    let primary_xmp = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" \
xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" \
xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\" \
xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" \
hdrgm:Version=\"1.0\">\
<Container:Directory><rdf:Seq>\
<rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/></rdf:li>\
<rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" Item:Length=\"{}\"/></rdf:li>\
</rdf:Seq></Container:Directory>\
</rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>",
        gain_jpg.len()
    );

    let raw_primary_jpg = encode_rgb8_jpeg(width, height, rgba8, quality)?;
    let primary_iso_header = jpeg_segment(0xE2, b"urn:iso:std:iso:ts:21496:-1\0\x00\x00\x00\x00");

    // Pre-assemble prefix segments before MPF to compute exact byte offsets
    let mut prefix_segs = Vec::new();
    if let Some(exif) = exif_tiff {
        prefix_segs.push(build_app1_exif(exif));
    }
    if let Some(icc) = icc_profile {
        prefix_segs.push(build_app2_icc(icc));
    }
    prefix_segs.push(build_app1_xmp(&primary_xmp));
    prefix_segs.push(primary_iso_header);

    // Reserve fixed-size MPF APP2 (92 bytes total: 4 header + 4 "MPF\0" + 84 TIFF MPF payload)
    let mpf_placeholder = build_mpf_app2(0, 0, 0);
    let split = jpeg_insert_offset_after_app0(&raw_primary_jpg);
    let prefix_bytes_len: usize = split + prefix_segs.iter().map(|s| s.len()).sum::<usize>();
    // MPF TIFF header starts right after SOI(+APP0 JFIF) + prefix_segs + APP2_marker_len(4) + "MPF\0"(4)
    let mpf_tiff_start_in_file = prefix_bytes_len + 8;
    let total_primary_len = raw_primary_jpg.len()
        + prefix_segs.iter().map(|s| s.len()).sum::<usize>()
        + mpf_placeholder.len();
    let gain_offset_from_mpf = (total_primary_len - mpf_tiff_start_in_file) as u32;

    prefix_segs.push(build_mpf_app2(
        total_primary_len as u32,
        gain_jpg.len() as u32,
        gain_offset_from_mpf,
    ));

    let mut primary_final = inject_jpeg_segments(&raw_primary_jpg, &prefix_segs)?;
    primary_final.extend_from_slice(&gain_jpg);
    Ok(primary_final)
}

fn build_iso21496_payload(min_g: f32, max_g: f32) -> Vec<u8> {
    let mut p = Vec::with_capacity(128);
    p.extend_from_slice(b"urn:iso:std:iso:ts:21496:-1\0");
    p.extend_from_slice(&0_u16.to_be_bytes()); // min version
    p.extend_from_slice(&0_u16.to_be_bytes()); // writer version
    p.push(0x00); // flags: 1 channel, baseline is SDR
    p.extend_from_slice(&0_i32.to_be_bytes()); // base_hdr_headroom_num
    p.extend_from_slice(&1_u32.to_be_bytes()); // base_hdr_headroom_den
    p.extend_from_slice(&((max_g.max(0.5) * 1000.0).round() as i32).to_be_bytes()); // alt_hdr_headroom_num
    p.extend_from_slice(&1000_u32.to_be_bytes()); // alt_hdr_headroom_den
    // Channel 0 parameters (gain_min, gain_max, gamma, base_offset, alt_offset)
    p.extend_from_slice(&((min_g * 1000.0).round() as i32).to_be_bytes());
    p.extend_from_slice(&1000_u32.to_be_bytes());
    p.extend_from_slice(&((max_g * 1000.0).round() as i32).to_be_bytes());
    p.extend_from_slice(&1000_u32.to_be_bytes());
    p.extend_from_slice(&1000_u32.to_be_bytes()); // gamma num = 1.0
    p.extend_from_slice(&1000_u32.to_be_bytes()); // gamma den
    p.extend_from_slice(&1_i32.to_be_bytes()); // offset sdr = 1/64
    p.extend_from_slice(&64_u32.to_be_bytes());
    p.extend_from_slice(&1_i32.to_be_bytes()); // offset hdr = 1/64
    p.extend_from_slice(&64_u32.to_be_bytes());
    p
}

fn build_mpf_app2(primary_size: u32, gain_size: u32, gain_offset: u32) -> Vec<u8> {
    // Little-endian MPF payload (88 bytes: "MPF\0" + 84-byte TIFF MPF structure)
    let mut p = Vec::with_capacity(88);
    p.extend_from_slice(b"MPF\0");
    // MP Endian header (II*\0 + offset 8)
    p.extend_from_slice(b"II*\0");
    p.extend_from_slice(&8_u32.to_le_bytes());
    // MP Index IFD at offset 8: 3 entries
    p.extend_from_slice(&3_u16.to_le_bytes());
    // Entry 1: MPFVersion (0xB000, UNDEFINED=7, count=4, "0100")
    p.extend_from_slice(&0xB000_u16.to_le_bytes());
    p.extend_from_slice(&7_u16.to_le_bytes());
    p.extend_from_slice(&4_u32.to_le_bytes());
    p.extend_from_slice(b"0100");
    // Entry 2: NumberOfImages (0xB001, LONG=4, count=1, value=2)
    p.extend_from_slice(&0xB001_u16.to_le_bytes());
    p.extend_from_slice(&4_u16.to_le_bytes());
    p.extend_from_slice(&1_u32.to_le_bytes());
    p.extend_from_slice(&2_u32.to_le_bytes());
    // Entry 3: MPEntry (0xB002, UNDEFINED=7, count=32, offset=50)
    // Header(8) + count(2) + 3*12(36) + nextIFD(4) = 50
    p.extend_from_slice(&0xB002_u16.to_le_bytes());
    p.extend_from_slice(&7_u16.to_le_bytes());
    p.extend_from_slice(&32_u32.to_le_bytes());
    p.extend_from_slice(&50_u32.to_le_bytes());
    // Next IFD = 0
    p.extend_from_slice(&0_u32.to_le_bytes());

    // MPEntry 0: Primary (Baseline MP Primary = 0x030000, size=primary_size, offset=0)
    p.extend_from_slice(&0x0003_0000_u32.to_le_bytes());
    p.extend_from_slice(&primary_size.to_le_bytes());
    p.extend_from_slice(&0_u32.to_le_bytes());
    p.extend_from_slice(&0_u16.to_le_bytes());
    p.extend_from_slice(&0_u16.to_le_bytes());

    // MPEntry 1: GainMap (Undefined = 0x000000, size=gain_size, offset=gain_offset)
    p.extend_from_slice(&0_u32.to_le_bytes());
    p.extend_from_slice(&gain_size.to_le_bytes());
    p.extend_from_slice(&gain_offset.to_le_bytes());
    p.extend_from_slice(&0_u16.to_le_bytes());
    p.extend_from_slice(&0_u16.to_le_bytes());

    jpeg_segment(0xE2, &p)
}

#[derive(Clone)]
struct RawIfdEntry {
    tag: u16,
    typ: u16,
    cnt: u32,
    raw_bytes: Vec<u8>,
}

enum TiffDataSource<'a> {
    Slice(&'a [u8]),
    File { file: File, len: usize },
}

impl<'a> TiffDataSource<'a> {
    fn len(&self) -> usize {
        match self {
            TiffDataSource::Slice(s) => s.len(),
            TiffDataSource::File { len, .. } => *len,
        }
    }

    fn read_at(&mut self, off: usize, len: usize) -> Option<Vec<u8>> {
        if off.checked_add(len)? > self.len() {
            return None;
        }
        match self {
            TiffDataSource::Slice(s) => Some(s.get(off..off + len)?.to_vec()),
            TiffDataSource::File { file, .. } => {
                file.seek(SeekFrom::Start(off as u64)).ok()?;
                let mut out = vec![0_u8; len];
                file.read_exact(&mut out).ok()?;
                Some(out)
            }
        }
    }

    fn read_u16(&mut self, off: usize, little: bool) -> Option<u16> {
        let b = self.read_at(off, 2)?;
        Some(if little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    }

    fn iter_ifd(&mut self, off: usize, little: bool) -> Vec<(u16, u16, u32, usize, usize)> {
        let mut out = Vec::new();
        let Some(cnt) = self.read_u16(off, little) else {
            return out;
        };
        let n = (cnt as usize).min(512);
        let Some(table) = self.read_at(off + 2, n * 12) else {
            return out;
        };
        for i in 0..n {
            let e = i * 12;
            let tag = read_u16(&table, e, little).unwrap_or(0);
            let typ = read_u16(&table, e + 2, little).unwrap_or(0);
            let c = read_u32(&table, e + 4, little).unwrap_or(0);
            let val = read_u32(&table, e + 8, little).unwrap_or(0);
            out.push((tag, typ, c, val as usize, off + 2 + e + 8));
        }
        out
    }

    fn extract_tag_le_bytes(
        &mut self,
        typ: u16,
        cnt: u32,
        val_off: usize,
        inline_off: usize,
        little: bool,
    ) -> Option<Vec<u8>> {
        let unit = tiff_type_unit_size(typ);
        if unit == 0 || cnt == 0 || cnt > 4096 {
            return None;
        }
        let total = unit * cnt as usize;
        let src_off = if total <= 4 { inline_off } else { val_off };
        let slice = self.read_at(src_off, total)?;
        if little {
            return Some(slice);
        }
        let mut out = Vec::with_capacity(total);
        match typ {
            3 | 8 => {
                for ch in slice.chunks_exact(2) {
                    out.extend_from_slice(&u16::from_be_bytes([ch[0], ch[1]]).to_le_bytes());
                }
            }
            4 | 9 | 11 | 5 | 10 => {
                for ch in slice.chunks_exact(4) {
                    out.extend_from_slice(&u32::from_be_bytes([ch[0], ch[1], ch[2], ch[3]]).to_le_bytes());
                }
            }
            _ => out.extend_from_slice(&slice),
        }
        Some(out)
    }
}

/// Extracts standard camera & EXIF metadata from RAW/TIFF/JPEG and rebuilds a self-contained
/// little-endian TIFF EXIF block, stripping GPS IFD (0x8825) cleanly when `keep_gps == false`.
pub fn build_clean_exif_tiff(path: &Path, keep_gps: bool) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let meta_len = std::fs::metadata(path).ok()?.len() as usize;
    let probe_len = meta_len.min(1024 * 1024);
    let mut probe = vec![0_u8; probe_len];
    let n = file.read(&mut probe).ok()?;
    probe.truncate(n);

    let cr3_owned: Option<Vec<u8>> = if probe.len() >= 12 && &probe[4..12] == b"ftypcrx " {
        extract_cr3_cmt_tiff(path)
    } else {
        None
    };

    let mut source = if let Some(ref c) = cr3_owned {
        TiffDataSource::Slice(&c[..])
    } else if probe.len() >= 4 && probe[0] == 0xFF && probe[1] == 0xD8 {
        TiffDataSource::Slice(find_jpeg_exif_slice(&probe)?)
    } else {
        TiffDataSource::File { file, len: meta_len }
    };

    if source.len() < 8 {
        return None;
    }
    let hdr = source.read_at(0, 8)?;
    let little = match &hdr[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if read_u16(&hdr, 2, little)? != 42 {
        return None;
    }
    let ifd0_off = read_u32(&hdr, 4, little)? as usize;

    let ifd0_keep = [0x010F_u16, 0x0110, 0x0131, 0x0132, 0x013B, 0x8298];
    let exif_keep = [
        0x829A_u16, 0x829D, 0x8822, 0x8827, 0x9003, 0x9004, 0x9201, 0x9202, 0x9204, 0x9207, 0x9209,
        0x920A, 0xA405, 0xA431, 0xA433, 0xA434,
    ];

    let mut ifd0_entries = Vec::new();
    let mut unique_camera_model: Option<RawIfdEntry> = None;
    let mut exif_sub_off: Option<usize> = None;
    let mut gps_sub_off: Option<usize> = None;

    for (tag, typ, cnt, val_off, inline_off) in source.iter_ifd(ifd0_off, little) {
        if tag == 0x8769 {
            exif_sub_off = Some(val_off);
        } else if tag == 0x8825 {
            gps_sub_off = Some(val_off);
        } else if ifd0_keep.contains(&tag) {
            if let Some(bytes) = source.extract_tag_le_bytes(typ, cnt, val_off, inline_off, little) {
                ifd0_entries.push(RawIfdEntry {
                    tag,
                    typ,
                    cnt,
                    raw_bytes: bytes,
                });
            }
        } else if tag == 0xC614 {
            if let Some(bytes) = source.extract_tag_le_bytes(typ, cnt, val_off, inline_off, little) {
                unique_camera_model = Some(RawIfdEntry {
                    tag: 0x0110,
                    typ,
                    cnt,
                    raw_bytes: bytes,
                });
            }
        }
    }
    if ifd0_entries.iter().all(|e| e.tag != 0x0110) {
        if let Some(m) = unique_camera_model {
            ifd0_entries.push(m);
        }
    }

    let mut exif_entries = Vec::new();
    if let Some(off) = exif_sub_off {
        for (tag, typ, cnt, val_off, inline_off) in source.iter_ifd(off, little) {
            if exif_keep.contains(&tag) {
                if let Some(bytes) = source.extract_tag_le_bytes(typ, cnt, val_off, inline_off, little) {
                    exif_entries.push(RawIfdEntry {
                        tag,
                        typ,
                        cnt,
                        raw_bytes: bytes,
                    });
                }
            }
        }
    }

    let mut gps_entries = Vec::new();
    if keep_gps {
        if let Some(off) = gps_sub_off {
            for (tag, typ, cnt, val_off, inline_off) in source.iter_ifd(off, little) {
                if let Some(bytes) = source.extract_tag_le_bytes(typ, cnt, val_off, inline_off, little) {
                    gps_entries.push(RawIfdEntry {
                        tag,
                        typ,
                        cnt,
                        raw_bytes: bytes,
                    });
                }
            }
        }
    }

    if ifd0_entries.is_empty() && exif_entries.is_empty() && gps_entries.is_empty() {
        return None;
    }

    Some(serialize_clean_tiff_exif(ifd0_entries, exif_entries, gps_entries))
}

fn find_jpeg_exif_slice(jpeg: &[u8]) -> Option<&[u8]> {
    let mut pos = 2_usize;
    while pos + 4 <= jpeg.len() {
        if jpeg[pos] != 0xFF {
            break;
        }
        let m = jpeg[pos + 1];
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if m == 0x00 || (0xD0..=0xD7).contains(&m) {
            pos += 2;
            continue;
        }
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if len < 2 || pos + 2 + len > jpeg.len() {
            break;
        }
        if m == 0xE1 && len > 8 && &jpeg[pos + 4..pos + 10] == b"Exif\0\0" {
            return Some(&jpeg[pos + 10..pos + 2 + len]);
        }
        pos += 2 + len;
    }
    None
}

fn read_u16(data: &[u8], off: usize, little: bool) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(if little {
        u16::from_le_bytes([b[0], b[1]])
    } else {
        u16::from_be_bytes([b[0], b[1]])
    })
}

fn read_u32(data: &[u8], off: usize, little: bool) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(if little {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    } else {
        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
    })
}

fn tiff_type_unit_size(typ: u16) -> usize {
    match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => 0,
    }
}

fn serialize_clean_tiff_exif(
    mut ifd0: Vec<RawIfdEntry>,
    mut exif_ifd: Vec<RawIfdEntry>,
    mut gps_ifd: Vec<RawIfdEntry>,
) -> Vec<u8> {
    ifd0.sort_by_key(|e| e.tag);
    exif_ifd.sort_by_key(|e| e.tag);
    gps_ifd.sort_by_key(|e| e.tag);

    let has_exif = !exif_ifd.is_empty();
    let has_gps = !gps_ifd.is_empty();

    let ifd0_count = ifd0.len() + usize::from(has_exif) + usize::from(has_gps);
    let ifd0_off = 8_usize;
    let ifd0_size = 2 + ifd0_count * 12 + 4;
    let exif_off = ifd0_off + ifd0_size;
    let exif_size = if has_exif { 2 + exif_ifd.len() * 12 + 4 } else { 0 };
    let gps_off = exif_off + exif_size;
    let gps_size = if has_gps { 2 + gps_ifd.len() * 12 + 4 } else { 0 };
    let mut data_cursor = gps_off + gps_size;

    let mut out = vec![0_u8; data_cursor];
    // Header: II*\0 + IFD0=8
    out[0..4].copy_from_slice(b"II*\0");
    out[4..8].copy_from_slice(&(ifd0_off as u32).to_le_bytes());

    let mut data_pool = Vec::<u8>::new();

    if has_exif {
        ifd0.push(RawIfdEntry {
            tag: 0x8769,
            typ: 4,
            cnt: 1,
            raw_bytes: (exif_off as u32).to_le_bytes().to_vec(),
        });
    }
    if has_gps {
        ifd0.push(RawIfdEntry {
            tag: 0x8825,
            typ: 4,
            cnt: 1,
            raw_bytes: (gps_off as u32).to_le_bytes().to_vec(),
        });
    }
    ifd0.sort_by_key(|e| e.tag);

    write_ifd_block(&mut out, &mut data_pool, &mut data_cursor, ifd0_off, &ifd0);
    if has_exif {
        write_ifd_block(&mut out, &mut data_pool, &mut data_cursor, exif_off, &exif_ifd);
    }
    if has_gps {
        write_ifd_block(&mut out, &mut data_pool, &mut data_cursor, gps_off, &gps_ifd);
    }
    out.extend_from_slice(&data_pool);
    out
}

fn write_ifd_block(
    table: &mut [u8],
    data_pool: &mut Vec<u8>,
    data_cursor: &mut usize,
    ifd_off: usize,
    entries: &[RawIfdEntry],
) {
    table[ifd_off..ifd_off + 2].copy_from_slice(&(entries.len() as u16).to_le_bytes());
    for (idx, e) in entries.iter().enumerate() {
        let p = ifd_off + 2 + idx * 12;
        table[p..p + 2].copy_from_slice(&e.tag.to_le_bytes());
        table[p + 2..p + 4].copy_from_slice(&e.typ.to_le_bytes());
        table[p + 4..p + 8].copy_from_slice(&e.cnt.to_le_bytes());
        if e.raw_bytes.len() <= 4 {
            let mut inline = [0_u8; 4];
            inline[..e.raw_bytes.len()].copy_from_slice(&e.raw_bytes);
            table[p + 8..p + 12].copy_from_slice(&inline);
        } else {
            let val_off = *data_cursor;
            table[p + 8..p + 12].copy_from_slice(&(val_off as u32).to_le_bytes());
            data_pool.extend_from_slice(&e.raw_bytes);
            if e.raw_bytes.len() % 2 == 1 {
                data_pool.push(0);
                *data_cursor += e.raw_bytes.len() + 1;
            } else {
                *data_cursor += e.raw_bytes.len();
            }
        }
    }
    let end = ifd_off + 2 + entries.len() * 12;
    table[end..end + 4].copy_from_slice(&0_u32.to_le_bytes());
}

/// Saves a raw RGBA8 buffer directly as an 8-bit PNG file (used by visual diagnostics).
pub fn save_rgba8_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), CoreError> {
    let img: image::RgbaImage = image::ImageBuffer::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| CoreError::Io("invalid RGBA8 buffer size for PNG".to_string()))?;
    img.save(path).map_err(|e| CoreError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round82_ultra_hdr_gain_map_grid_and_fused_thumbnail_export() {
        let dir = std::env::temp_dir().join(format!(
            "photon_export_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let w = 256_u32;
        let h = 192_u32;
        let mut rgba8 = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba8.extend_from_slice(&[((x % 255) as u8), ((y % 255) as u8), 160, 255]);
            }
        }
        let (gw, gh) = compute_gain_map_dims(w, h);
        assert_eq!((gw, gh), (64, 48));
        let mut grid = GainMapGrid {
            width: gw,
            height: gh,
            hdr_luma: vec![0.4_f32; (gw * gh) as usize],
            sdr_luma: vec![0.25_f32; (gw * gh) as usize],
        };
        // Highlight region inside GainMapGrid
        for gy in 12..36 {
            for gx in 16..48 {
                grid.hdr_luma[(gy * gw + gx) as usize] = 3.2;
            }
        }

        let out_jpg = dir.join("out_uhdr.jpg");
        let thumb_png = dir.join("thumb.png");
        let opts = ExportOptions {
            format: ExportFormat::UltraHdrJpeg,
            quality: 92,
            keep_metadata: false,
            keep_gps: false,
            color_space: Some(OutputColorSpace::SRgb),
            thumbnail_path: Some(thumb_png.display().to_string()),
            thumbnail_max_edge: 96,
        };

        let res = export_rendered_image_ext(
            None,
            &out_jpg,
            w,
            h,
            &rgba8,
            None,
            None,
            Some(&grid),
            &opts,
        )
        .expect("Ultra HDR export with GainMapGrid failed");
        assert!(res.ok && res.bytes > 1024);

        let jpg_bytes = std::fs::read(&out_jpg).unwrap();
        assert!(
            jpg_bytes.windows(b"hdrgm".len()).any(|win| win == b"hdrgm"),
            "Ultra HDR JPEG missing hdrgm XMP"
        );
        let decoded_base = image::load_from_memory(&jpg_bytes).expect("base JPEG valid");
        assert_eq!((decoded_base.width(), decoded_base.height()), (w, h));

        let thumb_img = image::open(&thumb_png).expect("fused thumbnail PNG created");
        assert_eq!(thumb_img.width().max(thumb_img.height()), 96);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round174_tiff8_and_tiff16_embed_icc_profile_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "photon_tiff_icc_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let w = 16_u32;
        let h = 16_u32;
        let rgba8 = vec![128_u8; (w * h * 4) as usize];
        let rgba16 = vec![32768_u16; (w * h * 4) as usize];
        for (idx, cs) in [
            OutputColorSpace::SRgb,
            OutputColorSpace::DisplayP3,
            OutputColorSpace::Rec2020,
        ]
        .into_iter()
        .enumerate()
        {
            for (fmt, ext) in [(ExportFormat::Tiff8, "tif8"), (ExportFormat::Tiff16, "tif16")] {
                let path = dir.join(format!("out_{}_{}.tif", idx, ext));
                let opts = ExportOptions {
                    format: fmt,
                    quality: 95,
                    keep_metadata: false,
                    keep_gps: false,
                    color_space: Some(cs),
                    thumbnail_path: None,
                    thumbnail_max_edge: 128,
                };
                let res = export_rendered_image_ext(
                    None,
                    &path,
                    w,
                    h,
                    &rgba8,
                    Some(&rgba16),
                    None,
                    None,
                    &opts,
                )
                .expect("TIFF export failed");
                assert!(res.ok && res.bytes > 256);
                let img = image::open(&path).expect("exported TIFF must remain valid");
                assert_eq!((img.width(), img.height()), (w, h));
                let detected = crate::color_meta::detect_image_color_space(&path);
                assert_eq!(detected, Some(cs), "TIFF {:?} ICC mismatch for {:?}", fmt, cs);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round184_jpeg_inject_keeps_app0_jfif_immediately_after_soi() {
        // Minimal SOI + APP0 (JFIF) + EOI stream
        let mut fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        fake_jpeg.extend_from_slice(b"JFIF      ");
        fake_jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let app1 = jpeg_segment(0xE1, b"Exif  test");
        let app2 = jpeg_segment(0xE2, b"ICC_PROFILE test");
        let merged = inject_jpeg_segments(&fake_jpeg, &[app1, app2]).unwrap();
        // SOI (0..2), APP0 (2..20), then APP1 (20..), then APP2
        assert_eq!(&merged[0..2], &[0xFF, 0xD8]);
        assert_eq!(&merged[2..4], &[0xFF, 0xE0]);
        assert_eq!(&merged[20..22], &[0xFF, 0xE1]);
    }

    #[test]
    fn round185_ultra_hdr_mpf_gainmap_offset_points_exact_to_soi() {
        let (w, h) = (128_u32, 128_u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut hdr = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = ((x + y) & 255) as u8;
                rgba.extend_from_slice(&[v, v, v, 255]);
                let lin = (v as f32 / 255.0) * 4.0;
                hdr.push([lin, lin, lin, 1.0]);
            }
        }
        let uhdr = encode_ultra_hdr_jpeg(w, h, &rgba, &hdr, 92, None).unwrap();
        let mpf_sig = b"MPF\0";
        let mpf_pos = uhdr.windows(4).position(|w| w == mpf_sig).expect("MPF APP2 must exist");
        let mpf_tiff_start = mpf_pos + 4;
        let le = &uhdr[mpf_tiff_start..mpf_tiff_start + 2] == b"II";
        let rd16 = |o: usize| -> u16 {
            let b: [u8; 2] = uhdr[o..o + 2].try_into().unwrap();
            if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
        };
        let rd32 = |o: usize| -> u32 {
            let b: [u8; 4] = uhdr[o..o + 4].try_into().unwrap();
            if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
        };
        let ifd_off = rd32(mpf_tiff_start + 4) as usize;
        let cnt = rd16(mpf_tiff_start + ifd_off) as usize;
        let mut mp_entry_off = None;
        for i in 0..cnt {
            let e = mpf_tiff_start + ifd_off + 2 + i * 12;
            if rd16(e) == 0xB002 {
                mp_entry_off = Some(rd32(e + 8) as usize);
            }
        }
        let eoff = mpf_tiff_start + mp_entry_off.expect("MP Entry tag 0xB002 must exist");
        let gain_size = rd32(eoff + 20) as usize;
        let gain_rel_off = rd32(eoff + 24) as usize;
        let gain_abs = mpf_tiff_start + gain_rel_off;
        assert_eq!(&uhdr[gain_abs..gain_abs + 2], &[0xFF, 0xD8], "MPF GainMap offset must point exactly to SOI 0xFF 0xD8");
        assert_eq!(&uhdr[gain_abs + gain_size - 2..gain_abs + gain_size], &[0xFF, 0xD9], "MPF GainMap must end at EOI 0xFF 0xD9");
    }
}

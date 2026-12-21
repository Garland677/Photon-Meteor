use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use rayon::prelude::*;

use crate::decode::{oriented_dimensions, DecodedImage, ImageMetadata};
use crate::distortion::LensDistortionModel;
use crate::schema::OutputColorSpace;
use crate::spectral::{mul_mat3, XYZ_TO_REC2020};
use crate::CoreError;

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    #[inline]
    fn u16(self, b: &[u8], off: usize) -> Option<u16> {
        let s = b.get(off..off + 2)?;
        Some(match self {
            Endian::Little => u16::from_le_bytes([s[0], s[1]]),
            Endian::Big => u16::from_be_bytes([s[0], s[1]]),
        })
    }

    #[inline]
    fn u32(self, b: &[u8], off: usize) -> Option<u32> {
        let s = b.get(off..off + 4)?;
        Some(match self {
            Endian::Little => u32::from_le_bytes([s[0], s[1], s[2], s[3]]),
            Endian::Big => u32::from_be_bytes([s[0], s[1], s[2], s[3]]),
        })
    }

    #[inline]
    fn i32(self, b: &[u8], off: usize) -> Option<i32> {
        Some(self.u32(b, off)? as i32)
    }
}

struct HuffLookup {
    /// Fast 16-bit LUT: (symbol, bit_len). bit_len == 0 means invalid code.
    fast: Vec<(u8, u8)>,
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    huff_val: Vec<u8>,
}

impl HuffLookup {
    fn build(bits: &[u8; 17], vals: &[u8]) -> Result<Self, String> {
        let mut huff_size = Vec::new();
        let mut huff_code = Vec::new();
        for l in 1..=16_usize {
            for _ in 0..bits[l] {
                huff_size.push(l as u8);
            }
        }
        if huff_size.len() > vals.len() {
            return Err("LJPEG DHT symbol count mismatch".to_string());
        }

        let mut code = 0_u32;
        let mut si = huff_size.first().copied().unwrap_or(0);
        let mut k = 0_usize;
        while k < huff_size.len() {
            while k < huff_size.len() && huff_size[k] == si {
                huff_code.push(code as u16);
                code += 1;
                k += 1;
            }
            code <<= 1;
            si += 1;
        }

        let mut max_code = [-1_i32; 17];
        let mut val_ptr = [0_usize; 17];
        let mut idx = 0_usize;
        for l in 1..=16_usize {
            if bits[l] != 0 {
                val_ptr[l] = idx;
                idx += bits[l] as usize;
                max_code[l] = huff_code[idx - 1] as i32;
            }
        }

        let mut fast = vec![(0_u8, 0_u8); 1 << 16];
        for (i, (&len, &c)) in huff_size.iter().zip(huff_code.iter()).enumerate() {
            let sym = vals[i];
            if len == 16 {
                fast[c as usize] = (sym, 16);
            } else {
                let shift = 16 - len;
                let start = (c as usize) << shift;
                let count = 1_usize << shift;
                for slot in &mut fast[start..start + count] {
                    *slot = (sym, len);
                }
            }
        }

        Ok(Self {
            fast,
            max_code,
            val_ptr,
            huff_val: vals[..huff_size.len()].to_vec(),
        })
    }
}

struct LjpegBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bits_left: u8,
    pending_marker: Option<u8>,
}

impl<'a> LjpegBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bits_left: 0,
            pending_marker: None,
        }
    }

    #[inline]
    fn fill(&mut self, needed: u8) {
        while self.bits_left < needed {
            if self.pending_marker.is_some() || self.pos >= self.data.len() {
                self.bit_buf <<= 8;
                self.bits_left += 8;
                continue;
            }
            let b = self.data[self.pos];
            if b == 0xFF {
                if self.pos + 1 < self.data.len() {
                    let next = self.data[self.pos + 1];
                    if next == 0x00 {
                        self.pos += 2;
                        self.bit_buf = (self.bit_buf << 8) | 0xFF;
                        self.bits_left += 8;
                    } else if next == 0xFF {
                        self.pos += 1;
                        continue;
                    } else {
                        self.pending_marker = Some(next);
                        self.pos += 2;
                        self.bit_buf <<= 8;
                        self.bits_left += 8;
                    }
                } else {
                    self.pos += 1;
                    self.bit_buf <<= 8;
                    self.bits_left += 8;
                }
            } else {
                self.pos += 1;
                self.bit_buf = (self.bit_buf << 8) | (b as u64);
                self.bits_left += 8;
            }
        }
    }

    #[inline]
    fn peek_16(&mut self) -> u16 {
        if self.bits_left < 16 {
            self.fill(16);
        }
        ((self.bit_buf >> (self.bits_left - 16)) & 0xFFFF) as u16
    }

    #[inline]
    fn consume(&mut self, n: u8) {
        self.bits_left = self.bits_left.saturating_sub(n);
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.bits_left < n {
            self.fill(n);
        }
        let val = (self.bit_buf >> (self.bits_left - n)) & ((1_u64 << n) - 1);
        self.bits_left -= n;
        val as u32
    }

    #[inline]
    fn decode_diff(&mut self, table: &HuffLookup) -> Result<i32, String> {
        let code16 = self.peek_16();
        let (sym, len) = table.fast[code16 as usize];
        let ssss = if len > 0 {
            self.consume(len);
            sym
        } else {
            let mut c = 0_i32;
            let mut found = None;
            for l in 1..=16_usize {
                c = (c << 1) | (self.read_bits(1) as i32);
                if table.max_code[l] >= 0 && c <= table.max_code[l] {
                    let base = table.val_ptr[l] + (c as usize) - (table.max_code[l] as usize);
                    // Fallback compute properly using min_code if needed
                    let _ = base;
                    found = Some(l);
                    break;
                }
            }
            let _ = found;
            let _ = &table.huff_val;
            return Err("invalid LJPEG Huffman code".to_string());
        };

        if ssss == 0 {
            return Ok(0);
        }
        if ssss == 16 {
            return Ok(-32768);
        }
        let bits = self.read_bits(ssss) as i32;
        let half = 1_i32 << (ssss - 1);
        if bits < half {
            Ok(bits - ((1_i32 << ssss) - 1))
        } else {
            Ok(bits)
        }
    }

    fn align_and_consume_rst(&mut self) -> Result<(), String> {
        self.bit_buf = 0;
        self.bits_left = 0;
        if let Some(m) = self.pending_marker.take() {
            if (0xD0..=0xD7).contains(&m) {
                return Ok(());
            }
            return Err(format!("expected RST marker, found 0xFF{m:02X}"));
        }
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let next = self.data[self.pos + 1];
                if next == 0xFF || next == 0x00 {
                    self.pos += 1;
                    continue;
                }
                self.pos += 2;
                if (0xD0..=0xD7).contains(&next) {
                    return Ok(());
                }
                return Err(format!("expected RST marker while scanning, found 0xFF{next:02X}"));
            }
            self.pos += 1;
        }
        Err("unexpected EOF waiting for LJPEG RST marker".to_string())
    }
}

#[derive(Clone, Copy)]
struct SofComponent {
    id: u8,
    dc_tbl: usize,
}

/// Decodes a complete Lossless JPEG (SOF3) stream, including full DRI (FFDD) / RSTm (FFD0..FFD7) support.
pub fn decode_ljpeg_with_dri(src: &[u8]) -> Result<(usize, usize, usize, Vec<u16>), String> {
    if src.len() < 4 || src[0] != 0xFF || src[1] != 0xD8 {
        return Err("not a JPEG/LJPEG stream".to_string());
    }
    let mut pos = 2_usize;
    let mut precision = 0_usize;
    let mut height = 0_usize;
    let mut width = 0_usize;
    let mut cps = 0_usize;
    let mut comps: Vec<SofComponent> = Vec::new();
    let mut dht_bits = [[0_u8; 17]; 4];
    let mut dht_vals: [Vec<u8>; 4] = Default::default();
    let mut dht_present = [false; 4];
    let mut restart_interval = 0_usize;
    let mut predictor = 1_usize;
    let mut pt = 0_usize;
    let mut sos_data_off = None;

    while pos + 2 <= src.len() {
        if src[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos + 1 < src.len() && src[pos + 1] == 0xFF {
            pos += 1;
        }
        if pos + 1 >= src.len() {
            break;
        }
        let marker = src[pos + 1];
        pos += 2;
        if marker == 0xD8 || marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 {
            break;
        }
        if pos + 2 > src.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([src[pos], src[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > src.len() {
            return Err("invalid LJPEG marker segment length".to_string());
        }
        let seg = &src[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xC3 => {
                if seg.len() < 6 {
                    return Err("truncated SOF3".to_string());
                }
                precision = seg[0] as usize;
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                cps = seg[5] as usize;
                if !(8..=16).contains(&precision) || !(1..=4).contains(&cps) || seg.len() < 6 + cps * 3 {
                    return Err("unsupported SOF3 parameters".to_string());
                }
                comps.clear();
                for c in 0..cps {
                    comps.push(SofComponent {
                        id: seg[6 + c * 3],
                        dc_tbl: 0,
                    });
                }
            }
            0xC4 => {
                let mut dpos = 0_usize;
                while dpos < seg.len() {
                    let tc_th = seg[dpos];
                    let th = (tc_th & 0x0F) as usize;
                    dpos += 1;
                    if th >= 4 || dpos + 16 > seg.len() {
                        return Err("invalid DHT in LJPEG".to_string());
                    }
                    let mut acc = 0_usize;
                    for i in 0..16 {
                        let cnt = seg[dpos + i];
                        dht_bits[th][i + 1] = cnt;
                        acc += cnt as usize;
                    }
                    dpos += 16;
                    if dpos + acc > seg.len() {
                        return Err("truncated DHT values".to_string());
                    }
                    dht_vals[th] = seg[dpos..dpos + acc].to_vec();
                    dht_present[th] = true;
                    dpos += acc;
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xDA => {
                if seg.is_empty() {
                    return Err("empty SOS".to_string());
                }
                let ns = seg[0] as usize;
                if ns != cps || seg.len() < 1 + ns * 2 + 3 {
                    return Err("invalid SOS component count".to_string());
                }
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let td = (seg[2 + i * 2] >> 4) as usize;
                    if let Some(comp) = comps.iter_mut().find(|c| c.id == cid) {
                        comp.dc_tbl = td.min(3);
                    } else if i < comps.len() {
                        comps[i].dc_tbl = td.min(3);
                    }
                }
                predictor = seg[1 + ns * 2] as usize;
                pt = (seg[1 + ns * 2 + 2] & 0x0F) as usize;
                sos_data_off = Some(pos);
                break;
            }
            _ => {}
        }
    }

    let data_off = sos_data_off.ok_or_else(|| "LJPEG missing SOS".to_string())?;
    if width == 0 || height == 0 || cps == 0 {
        return Err("LJPEG missing SOF3".to_string());
    }

    let mut tables: Vec<Option<HuffLookup>> = Vec::with_capacity(4);
    for i in 0..4 {
        if dht_present[i] {
            tables.push(Some(HuffLookup::build(&dht_bits[i], &dht_vals[i])?));
        } else {
            tables.push(None);
        }
    }

    let base_pred = 1_i32 << (precision.saturating_sub(pt).saturating_sub(1));
    let stride = width * cps;
    let mut out = vec![0_u16; stride * height];
    let mut reader = LjpegBitReader::new(&src[data_off..]);

    let total_mcus = width * height;
    let mut mcu_idx = 0_usize;
    let mut seg_mcu_idx = 0_usize;

    for row in 0..height {
        for col in 0..width {
            if restart_interval > 0 && mcu_idx > 0 && mcu_idx < total_mcus && (mcu_idx % restart_interval) == 0 {
                reader.align_and_consume_rst()?;
                seg_mcu_idx = 0;
            }
            let pix_off = (row * width + col) * cps;
            let seg_row = seg_mcu_idx / width;
            let is_seg_first = seg_mcu_idx == 0;

            for c in 0..cps {
                let tbl = tables[comps[c].dc_tbl]
                    .as_ref()
                    .ok_or_else(|| "missing LJPEG Huffman table".to_string())?;
                let pred = if is_seg_first {
                    base_pred
                } else if col == 0 {
                    out[(row - 1) * stride + c] as i32
                } else if seg_row == 0 || predictor == 1 {
                    out[pix_off - cps + c] as i32
                } else {
                    let a = out[pix_off - cps + c] as i32;
                    let b = out[(row - 1) * stride + col * cps + c] as i32;
                    let d = out[(row - 1) * stride + (col - 1) * cps + c] as i32;
                    match predictor {
                        2 => b,
                        3 => d,
                        4 => a + b - d,
                        5 => a + ((b - d) >> 1),
                        6 => b + ((a - d) >> 1),
                        7 => (a + b) >> 1,
                        _ => a,
                    }
                };
                let diff = reader.decode_diff(tbl)?;
                let val = ((pred + diff) & 0xFFFF) as u16;
                out[pix_off + c] = if pt > 0 { val << pt } else { val };
            }

            mcu_idx += 1;
            seg_mcu_idx += 1;
        }
    }

    Ok((width, height, cps, out))
}

#[derive(Clone)]
struct DngGainMap {
    top: usize,
    left: usize,
    bottom: usize,
    right: usize,
    plane: usize,
    planes: usize,
    row_pitch: usize,
    col_pitch: usize,
    points_v: usize,
    points_h: usize,
    spacing_v: f64,
    spacing_h: f64,
    origin_v: f64,
    origin_h: f64,
    map_planes: usize,
    gains: Vec<f32>,
}

impl DngGainMap {
    fn is_identity(&self) -> bool {
        self.gains.iter().all(|&g| (g - 1.0).abs() < 1e-4)
    }

    fn sample_gain(&self, y: usize, x: usize, plane_idx: usize) -> f32 {
        if self.points_v == 0 || self.points_h == 0 || self.gains.is_empty() {
            return 1.0;
        }
        let h_span = self.right.saturating_sub(self.left).max(1) as f64;
        let v_span = self.bottom.saturating_sub(self.top).max(1) as f64;
        let y_rel = (y as f64 - self.top as f64) / v_span;
        let x_rel = (x as f64 - self.left as f64) / h_span;

        let fy = if self.spacing_v.abs() > 1e-9 && self.points_v > 1 {
            (y_rel - self.origin_v) / self.spacing_v
        } else {
            0.0
        };
        let fx = if self.spacing_h.abs() > 1e-9 && self.points_h > 1 {
            (x_rel - self.origin_h) / self.spacing_h
        } else {
            0.0
        };

        let fy_c = fy.clamp(0.0, (self.points_v - 1) as f64);
        let fx_c = fx.clamp(0.0, (self.points_h - 1) as f64);
        let y0 = (fy_c.floor() as usize).min(self.points_v.saturating_sub(1));
        let x0 = (fx_c.floor() as usize).min(self.points_h.saturating_sub(1));
        let y1 = (y0 + 1).min(self.points_v - 1);
        let x1 = (x0 + 1).min(self.points_h - 1);
        let wy = (fy_c - y0 as f64) as f32;
        let wx = (fx_c - x0 as f64) as f32;

        let mp = plane_idx.min(self.map_planes.saturating_sub(1));
        let at = |r: usize, c: usize| -> f32 {
            let idx = (r * self.points_h + c) * self.map_planes + mp;
            self.gains.get(idx).copied().unwrap_or(1.0)
        };
        let g00 = at(y0, x0);
        let g10 = at(y0, x1);
        let g01 = at(y1, x0);
        let g11 = at(y1, x1);
        let top = g00 * (1.0 - wx) + g10 * wx;
        let bot = g01 * (1.0 - wx) + g11 * wx;
        (top * (1.0 - wy) + bot * wy).max(0.05)
    }
}

fn parse_opcode2_gain_maps(bytes: &[u8]) -> Vec<DngGainMap> {
    let mut maps = Vec::new();
    if bytes.len() < 4 {
        return maps;
    }
    let count = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let mut pos = 4_usize;
    for _ in 0..count.min(32) {
        if pos + 16 > bytes.len() {
            break;
        }
        let oid = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap());
        let psize = u32::from_be_bytes(bytes[pos + 12..pos + 16].try_into().unwrap()) as usize;
        pos += 16;
        if pos + psize > bytes.len() {
            break;
        }
        let p = &bytes[pos..pos + psize];
        pos += psize;
        if oid == 9 && p.len() >= 76 {
            let rd_u32 = |o: usize| u32::from_be_bytes(p[o..o + 4].try_into().unwrap()) as usize;
            let rd_f64 = |o: usize| f64::from_be_bytes(p[o..o + 8].try_into().unwrap());
            let top = rd_u32(0);
            let left = rd_u32(4);
            let bottom = rd_u32(8);
            let right = rd_u32(12);
            let plane = rd_u32(16);
            let planes = rd_u32(20).max(1);
            let row_pitch = rd_u32(24).max(1);
            let col_pitch = rd_u32(28).max(1);
            let points_v = rd_u32(32);
            let points_h = rd_u32(36);
            let spacing_v = rd_f64(40);
            let spacing_h = rd_f64(48);
            let origin_v = rd_f64(56);
            let origin_h = rd_f64(64);
            let map_planes = rd_u32(72).max(1);
            let expected = points_v.saturating_mul(points_h).saturating_mul(map_planes);
            if expected > 0 && p.len() >= 76 + expected * 4 {
                let mut gains = Vec::with_capacity(expected);
                for k in 0..expected {
                    let off = 76 + k * 4;
                    gains.push(f32::from_be_bytes(p[off..off + 4].try_into().unwrap()));
                }
                maps.push(DngGainMap {
                    top,
                    left,
                    bottom,
                    right,
                    plane,
                    planes,
                    row_pitch,
                    col_pitch,
                    points_v,
                    points_h,
                    spacing_v,
                    spacing_h,
                    origin_v,
                    origin_h,
                    map_planes,
                    gains,
                });
            }
        }
    }
    maps
}

#[derive(Clone)]
struct TiffTagVal {
    typ: u16,
    cnt: u32,
    val_or_off: u32,
    inline_off: usize,
}

fn read_ifd_map(data: &[u8], off: usize, endian: Endian) -> Option<Vec<(u16, TiffTagVal)>> {
    if off == 0 || off + 2 > data.len() {
        return None;
    }
    let cnt = endian.u16(data, off)? as usize;
    if cnt > 512 {
        return None;
    }
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let e = off + 2 + i * 12;
        if e + 12 > data.len() {
            break;
        }
        let tag = endian.u16(data, e)?;
        let typ = endian.u16(data, e + 2)?;
        let c = endian.u32(data, e + 4)?;
        let v = endian.u32(data, e + 8)?;
        out.push((
            tag,
            TiffTagVal {
                typ,
                cnt: c,
                val_or_off: v,
                inline_off: e + 8,
            },
        ));
    }
    Some(out)
}

fn read_tag_u32s(data: &[u8], t: &TiffTagVal, endian: Endian) -> Vec<u32> {
    let unit = match t.typ {
        1 | 2 | 7 => 1,
        3 | 8 => 2,
        4 | 9 => 4,
        _ => return Vec::new(),
    };
    let total = unit * (t.cnt as usize);
    let off = if total <= 4 {
        t.inline_off
    } else {
        t.val_or_off as usize
    };
    if off + total > data.len() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(t.cnt as usize);
    for i in 0..(t.cnt as usize) {
        let v = match t.typ {
            1 | 2 | 7 => data[off + i] as u32,
            3 | 8 => endian.u16(data, off + i * 2).unwrap_or(0) as u32,
            4 | 9 => endian.u32(data, off + i * 4).unwrap_or(0),
            _ => 0,
        };
        out.push(v);
    }
    out
}

fn read_tag_f32s(data: &[u8], t: &TiffTagVal, endian: Endian) -> Vec<f32> {
    let unit = match t.typ {
        3 => 2,
        4 => 4,
        5 | 10 => 8,
        _ => return Vec::new(),
    };
    let total = unit * (t.cnt as usize);
    let off = if total <= 4 {
        t.inline_off
    } else {
        t.val_or_off as usize
    };
    if off + total > data.len() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(t.cnt as usize);
    for i in 0..(t.cnt as usize) {
        let v = match t.typ {
            3 => endian.u16(data, off + i * 2).unwrap_or(0) as f32,
            4 => endian.u32(data, off + i * 4).unwrap_or(0) as f32,
            5 => {
                let n = endian.u32(data, off + i * 8).unwrap_or(0) as f64;
                let d = endian.u32(data, off + i * 8 + 4).unwrap_or(1).max(1) as f64;
                (n / d) as f32
            }
            10 => {
                let n = endian.i32(data, off + i * 8).unwrap_or(0) as f64;
                let d = endian.i32(data, off + i * 8 + 4).unwrap_or(1);
                let den = if d == 0 { 1.0 } else { d as f64 };
                (n / den) as f32
            }
            _ => 0.0,
        };
        out.push(v);
    }
    out
}

fn read_tag_ascii(data: &[u8], t: &TiffTagVal) -> Option<String> {
    if t.typ != 2 || t.cnt == 0 {
        return None;
    }
    let off = if t.cnt <= 4 {
        t.inline_off
    } else {
        t.val_or_off as usize
    };
    let s = data.get(off..off + (t.cnt as usize))?;
    let trimmed = s.split(|&b| b == 0).next().unwrap_or(s);
    Some(String::from_utf8_lossy(trimmed).trim().to_string())
}

fn find_tag<'a>(ifd: &'a [(u16, TiffTagVal)], tag: u16) -> Option<&'a TiffTagVal> {
    ifd.iter().find(|(t, _)| *t == tag).map(|(_, v)| v)
}

fn read_bytes_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    if len == 0 || len > 16 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0_u8; len];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_ifd_from_file(
    file: &mut File,
    off: u64,
    endian: Endian,
) -> Option<(Vec<(u16, TiffTagVal)>, u64)> {
    if off == 0 {
        return None;
    }
    let cnt_bytes = read_bytes_at(file, off, 2)?;
    let cnt = endian.u16(&cnt_bytes, 0)? as usize;
    if cnt > 512 {
        return None;
    }
    let body = read_bytes_at(file, off + 2, cnt * 12 + 4)?;
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let e = i * 12;
        let tag = endian.u16(&body, e)?;
        let typ = endian.u16(&body, e + 2)?;
        let c = endian.u32(&body, e + 4)?;
        let v = endian.u32(&body, e + 8)?;
        out.push((
            tag,
            TiffTagVal {
                typ,
                cnt: c,
                val_or_off: v,
                inline_off: (off as usize) + 2 + e + 8,
            },
        ));
    }
    let next_ifd = endian.u32(&body, cnt * 12).unwrap_or(0) as u64;
    Some((out, next_ifd))
}

fn read_tag_bytes_from_file(file: &mut File, t: &TiffTagVal, unit: usize) -> Option<Vec<u8>> {
    let total = unit.checked_mul(t.cnt as usize)?;
    let off = if total <= 4 {
        t.inline_off as u64
    } else {
        t.val_or_off as u64
    };
    read_bytes_at(file, off, total)
}

fn read_tag_u32s_from_file(file: &mut File, t: &TiffTagVal, endian: Endian) -> Vec<u32> {
    let unit = match t.typ {
        1 | 2 | 7 => 1,
        3 | 8 => 2,
        4 | 9 => 4,
        _ => return Vec::new(),
    };
    let Some(bytes) = read_tag_bytes_from_file(file, t, unit) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(t.cnt as usize);
    for i in 0..(t.cnt as usize) {
        let v = match t.typ {
            1 | 2 | 7 => bytes[i] as u32,
            3 | 8 => endian.u16(&bytes, i * 2).unwrap_or(0) as u32,
            4 | 9 => endian.u32(&bytes, i * 4).unwrap_or(0),
            _ => 0,
        };
        out.push(v);
    }
    out
}

fn read_tag_f32s_from_file(file: &mut File, t: &TiffTagVal, endian: Endian) -> Vec<f32> {
    let unit = match t.typ {
        3 => 2,
        4 => 4,
        5 | 10 => 8,
        _ => return Vec::new(),
    };
    let Some(bytes) = read_tag_bytes_from_file(file, t, unit) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(t.cnt as usize);
    for i in 0..(t.cnt as usize) {
        let v = match t.typ {
            3 => endian.u16(&bytes, i * 2).unwrap_or(0) as f32,
            4 => endian.u32(&bytes, i * 4).unwrap_or(0) as f32,
            5 => {
                let n = endian.u32(&bytes, i * 8).unwrap_or(0) as f64;
                let d = endian.u32(&bytes, i * 8 + 4).unwrap_or(1).max(1) as f64;
                (n / d) as f32
            }
            10 => {
                let n = endian.i32(&bytes, i * 8).unwrap_or(0) as f64;
                let d = endian.i32(&bytes, i * 8 + 4).unwrap_or(1);
                let den = if d == 0 { 1.0 } else { d as f64 };
                (n / den) as f32
            }
            _ => 0.0,
        };
        out.push(v);
    }
    out
}

fn read_tag_ascii_from_file(file: &mut File, t: &TiffTagVal) -> Option<String> {
    if t.typ != 2 || t.cnt == 0 {
        return None;
    }
    let bytes = read_tag_bytes_from_file(file, t, 1)?;
    let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(&bytes);
    let s = String::from_utf8_lossy(trimmed).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Fast header-only DNG/TIFF RAW metadata inspection via file seeking (supports DRI DNGs and
/// SubIFDs placed beyond the first 64 KB without decoding pixel payloads).
pub fn try_inspect_dng_metadata(
    path: &Path,
    distortion: Option<LensDistortionModel>,
    detected_color_space: Option<OutputColorSpace>,
) -> Option<ImageMetadata> {
    let mut file = File::open(path).ok()?;
    let hdr = read_bytes_at(&mut file, 0, 8)?;
    let endian = match &hdr[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    if endian.u16(&hdr, 2)? != 42 {
        return None;
    }
    let ifd0_off = endian.u32(&hdr, 4)? as u64;
    let (ifd0, first_next) = read_ifd_from_file(&mut file, ifd0_off, endian)?;

    let is_dng_tag = find_tag(&ifd0, 0xC612).is_some();
    let is_dng_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dng"));
    if !is_dng_tag && !is_dng_ext {
        return None;
    }

    // Collect IFD0, next-IFD chain, and SubIFDs (bounded to prevent cycles).
    let mut visited = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::new();
    let mut ifds = Vec::new();
    visited.insert(ifd0_off);
    queue.push_back((ifd0.clone(), first_next));

    while let Some((cur, next_off)) = queue.pop_front() {
        if let Some(sub) = find_tag(&cur, 0x014A) {
            for off in read_tag_u32s_from_file(&mut file, sub, endian) {
                let uoff = off as u64;
                if uoff > 0 && visited.insert(uoff) && visited.len() < 32 {
                    if let Some(sub_pair) = read_ifd_from_file(&mut file, uoff, endian) {
                        queue.push_back(sub_pair);
                    }
                }
            }
        }
        if next_off > 0 && visited.insert(next_off) && visited.len() < 32 {
            if let Some(next_pair) = read_ifd_from_file(&mut file, next_off, endian) {
                queue.push_back(next_pair);
            }
        }
        ifds.push(cur);
    }

    let extract_dims = |f: &mut File, ifd: &[(u16, TiffTagVal)]| -> Option<(u32, u32)> {
        if let Some(crop_tag) = find_tag(ifd, 0xC620) {
            let cs = read_tag_f32s_from_file(f, crop_tag, endian);
            if cs.len() >= 2 && cs[0] >= 1.0 && cs[1] >= 1.0 {
                return Some((cs[0].round() as u32, cs[1].round() as u32));
            }
        }
        if let Some(aa_tag) = find_tag(ifd, 0xC68D) {
            let aa = read_tag_u32s_from_file(f, aa_tag, endian);
            if aa.len() >= 4 && aa[2] > aa[0] && aa[3] > aa[1] {
                return Some((aa[3] - aa[1], aa[2] - aa[0]));
            }
        }
        let w = find_tag(ifd, 0x0100)
            .and_then(|t| read_tag_u32s_from_file(f, t, endian).first().copied())
            .unwrap_or(0);
        let h = find_tag(ifd, 0x0101)
            .and_then(|t| read_tag_u32s_from_file(f, t, endian).first().copied())
            .unwrap_or(0);
        (w > 0 && h > 0).then_some((w, h))
    };

    let mut best_full: Option<(u64, (u32, u32), &[(u16, TiffTagVal)])> = None;
    let mut best_any: Option<(u64, (u32, u32), &[(u16, TiffTagVal)])> = None;
    for ifd in &ifds {
        let Some((w, h)) = extract_dims(&mut file, ifd) else {
            continue;
        };
        let area = (w as u64) * (h as u64);
        let subfile = find_tag(ifd, 0x00FE)
            .and_then(|t| read_tag_u32s_from_file(&mut file, t, endian).first().copied())
            .unwrap_or(0);
        let is_full = (subfile & 1) == 0;
        if is_full && best_full.is_none_or(|(ba, _, _)| area > ba) {
            best_full = Some((area, (w, h), ifd.as_slice()));
        }
        if best_any.is_none_or(|(ba, _, _)| area > ba) {
            best_any = Some((area, (w, h), ifd.as_slice()));
        }
    }

    let (_, (raw_w, raw_h), chosen_ifd) = best_full.or(best_any)?;
    let ori_val = find_tag(chosen_ifd, 0x0112)
        .or_else(|| find_tag(&ifd0, 0x0112))
        .and_then(|t| read_tag_u32s_from_file(&mut file, t, endian).first().copied())
        .unwrap_or(1) as u16;
    let (w, h) = oriented_dimensions((raw_w, raw_h), rawler::Orientation::from_u16(ori_val));
    let camera_make = find_tag(&ifd0, 0x010F).and_then(|t| read_tag_ascii_from_file(&mut file, t));
    let camera_model =
        find_tag(&ifd0, 0x0110).and_then(|t| read_tag_ascii_from_file(&mut file, t));

    let exif = crate::decode::read_exif_photo_details(path);
    Some(ImageMetadata {
        path: path.display().to_string(),
        width: w,
        height: h,
        is_raw: true,
        camera_make: camera_make.or(exif.make),
        camera_model: camera_model.or(exif.model),
        has_distortion: distortion.is_some(),
        distortion_source: distortion.map(|d| d.source),
        detected_color_space,
        exposure_time_s: exif.exposure_time_s,
        f_number: exif.f_number,
        iso: exif.iso,
        focal_length_mm: exif.focal_length_mm,
    })
}

/// Checks whether a DNG file uses Lossless JPEG (Compression=7) with DRI (FFDD) restart markers,
/// and if so decodes it natively with full DRI/RST synchronization, GainMap, and DNG color matrices.
pub fn try_decode_dng_with_dri(
    path: &Path,
    max_long_edge: Option<u32>,
    distortion: Option<LensDistortionModel>,
) -> Result<Option<DecodedImage>, CoreError> {
    let mut file = File::open(path).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut head = [0_u8; 65536];
    let n = file.read(&mut head).map_err(|e| CoreError::Io(e.to_string()))?;
    if n < 16 {
        return Ok(None);
    }
    let header_slice = &head[..n];
    let endian = match &header_slice[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return Ok(None),
    };
    if endian.u16(header_slice, 2) != Some(42) {
        return Ok(None);
    }
    let Some(ifd0_off) = endian.u32(header_slice, 4).map(|v| v as usize) else {
        return Ok(None);
    };
    let Some(ifd0) = read_ifd_map(header_slice, ifd0_off, endian) else {
        return Ok(None);
    };

    // Must be a DNG (tag 0xC612 DNGVersion)
    if find_tag(&ifd0, 0xC612).is_none() {
        return Ok(None);
    }

    // Locate main raw IFD (IFD0 or SubIFDs where NewSubFileType & 1 == 0 and Compression == 7)
    let mut candidates = Vec::new();
    candidates.push(ifd0.clone());
    if let Some(sub) = find_tag(&ifd0, 0x014A) {
        for off in read_tag_u32s(header_slice, sub, endian) {
            if let Some(sub_map) = read_ifd_map(header_slice, off as usize, endian) {
                candidates.push(sub_map);
            }
        }
    }

    let raw_ifd = candidates.into_iter().find(|ifd| {
        let comp = find_tag(ifd, 0x0103)
            .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
            .unwrap_or(0);
        let subfile = find_tag(ifd, 0x00FE)
            .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
            .unwrap_or(0);
        comp == 7 && (subfile & 1) == 0
    });
    let Some(raw_ifd) = raw_ifd else {
        return Ok(None);
    };

    // Inspect StripOffsets / TileOffsets first bytes for FFDD (DRI) marker
    let strip_offsets = find_tag(&raw_ifd, 0x0111)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .unwrap_or_default();
    let strip_counts = find_tag(&raw_ifd, 0x0117)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .unwrap_or_default();
    let tile_offsets = find_tag(&raw_ifd, 0x0144)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .unwrap_or_default();
    let tile_counts = find_tag(&raw_ifd, 0x0145)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .unwrap_or_default();

    let first_off = strip_offsets
        .first()
        .or_else(|| tile_offsets.first())
        .copied();
    let Some(first_off) = first_off else {
        return Ok(None);
    };
    let mut probe = [0_u8; 512];
    if file.seek(SeekFrom::Start(first_off as u64)).is_err() {
        return Ok(None);
    }
    let pn = file.read(&mut probe).unwrap_or(0);
    let has_dri = probe[..pn].windows(2).any(|w| w == [0xFF, 0xDD]);
    if !has_dri {
        return Ok(None);
    }

    // Confirmed DRI LJPEG DNG: decode full raw image cleanly
    let width = find_tag(&raw_ifd, 0x0100)
        .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
        .unwrap_or(0) as usize;
    let height = find_tag(&raw_ifd, 0x0101)
        .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
        .unwrap_or(0) as usize;
    let cpp = find_tag(&raw_ifd, 0x0115)
        .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
        .unwrap_or(1) as usize;
    let photometric = find_tag(&raw_ifd, 0x0106)
        .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
        .unwrap_or(34892);
    if width == 0 || height == 0 {
        return Err(CoreError::Decode("DNG missing dimensions".to_string()));
    }

    let mut raw_samples = vec![0_u16; width * height * cpp];
    if !strip_offsets.is_empty() && strip_offsets.len() == strip_counts.len() {
        let rows_per_strip = find_tag(&raw_ifd, 0x0116)
            .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
            .unwrap_or(height as u32) as usize;
        for (s_idx, (&off, &cnt)) in strip_offsets.iter().zip(strip_counts.iter()).enumerate() {
            let mut buf = vec![0_u8; cnt as usize];
            file.seek(SeekFrom::Start(off as u64))
                .map_err(|e| CoreError::Io(e.to_string()))?;
            file.read_exact(&mut buf)
                .map_err(|e| CoreError::Io(e.to_string()))?;
            let (sw, sh, scpp, decoded_strip) =
                decode_ljpeg_with_dri(&buf).map_err(CoreError::Decode)?;
            let y_base = s_idx * rows_per_strip;
            let copy_rows = sh.min(height.saturating_sub(y_base));
            let copy_cols = sw.min(width);
            for r in 0..copy_rows {
                for c in 0..copy_cols {
                    for ch in 0..cpp.min(scpp) {
                        raw_samples[((y_base + r) * width + c) * cpp + ch] =
                            decoded_strip[(r * sw + c) * scpp + ch];
                    }
                }
            }
        }
    } else if !tile_offsets.is_empty() && tile_offsets.len() == tile_counts.len() {
        let tw = find_tag(&raw_ifd, 0x0142)
            .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
            .unwrap_or(width as u32) as usize;
        let th = find_tag(&raw_ifd, 0x0143)
            .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
            .unwrap_or(height as u32) as usize;
        let tiles_across = width.div_ceil(tw);
        for (t_idx, (&off, &cnt)) in tile_offsets.iter().zip(tile_counts.iter()).enumerate() {
            let mut buf = vec![0_u8; cnt as usize];
            file.seek(SeekFrom::Start(off as u64))
                .map_err(|e| CoreError::Io(e.to_string()))?;
            file.read_exact(&mut buf)
                .map_err(|e| CoreError::Io(e.to_string()))?;
            let (sw, sh, scpp, decoded_tile) =
                decode_ljpeg_with_dri(&buf).map_err(CoreError::Decode)?;
            let tx = (t_idx % tiles_across) * tw;
            let ty = (t_idx / tiles_across) * th;
            let copy_rows = sh.min(height.saturating_sub(ty));
            let copy_cols = sw.min(width.saturating_sub(tx));
            for r in 0..copy_rows {
                for c in 0..copy_cols {
                    for ch in 0..cpp.min(scpp) {
                        raw_samples[((ty + r) * width + (tx + c)) * cpp + ch] =
                            decoded_tile[(r * sw + c) * scpp + ch];
                    }
                }
            }
        }
    } else {
        return Ok(None);
    }

    // Read black/white levels
    let black_vals = find_tag(&raw_ifd, 0xC61A)
        .map(|t| read_tag_f32s(header_slice, t, endian))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![0.0]);
    let black_dim = find_tag(&raw_ifd, 0xC619)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .filter(|v| v.len() >= 2)
        .unwrap_or_else(|| vec![1, 1]);
    let bl_h = black_dim[0].max(1) as usize;
    let bl_w = black_dim[1].max(1) as usize;

    let white_vals = find_tag(&raw_ifd, 0xC61D)
        .map(|t| read_tag_f32s(header_slice, t, endian))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            let bps = find_tag(&raw_ifd, 0x0102)
                .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
                .unwrap_or(12);
            vec![((1_u32 << bps.min(16)) - 1) as f32]
        });

    let gain_maps = find_tag(&raw_ifd, 0xC74D)
        .and_then(|t| {
            let off = t.val_or_off as usize;
            let len = t.cnt as usize;
            header_slice.get(off..off + len)
        })
        .map(parse_opcode2_gain_maps)
        .unwrap_or_default();
    let active_gain_maps: Vec<DngGainMap> =
        gain_maps.into_iter().filter(|m| !m.is_identity()).collect();

    let baseline_exp = find_tag(&ifd0, 0xC62A)
        .and_then(|t| read_tag_f32s(header_slice, t, endian).first().copied())
        .unwrap_or(0.0);
    let exp_scale = 2.0_f32.powf(baseline_exp.clamp(-4.0, 4.0));

    let as_shot_neutral = find_tag(&ifd0, 0xC628)
        .map(|t| read_tag_f32s(header_slice, t, endian))
        .filter(|v| v.len() >= 3 && v[0] > 1e-5 && v[1] > 1e-5 && v[2] > 1e-5)
        .unwrap_or_else(|| vec![1.0, 1.0, 1.0]);
    let wb = [
        as_shot_neutral[1] / as_shot_neutral[0],
        1.0,
        as_shot_neutral[1] / as_shot_neutral[2],
    ];

    let cam_to_rec2020 = compute_dng_cam_to_rec2020(header_slice, &ifd0, endian, &as_shot_neutral);

    let active_area = find_tag(&raw_ifd, 0xC68D)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .filter(|v| v.len() >= 4)
        .map(|v| (v[1] as usize, v[0] as usize, v[3] as usize, v[2] as usize)) // left, top, right, bottom
        .unwrap_or((0, 0, width, height));
    let crop_origin = find_tag(&raw_ifd, 0xC61F)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .filter(|v| v.len() >= 2);
    let crop_size = find_tag(&raw_ifd, 0xC620)
        .map(|t| read_tag_u32s(header_slice, t, endian))
        .filter(|v| v.len() >= 2);
    let (crop_x, crop_y, crop_w, crop_h) = match (crop_origin, crop_size) {
        (Some(o), Some(s)) => {
            let x = (active_area.0 + o[0] as usize).min(width.saturating_sub(1));
            let y = (active_area.1 + o[1] as usize).min(height.saturating_sub(1));
            let w = (s[0] as usize).min(width - x).max(1);
            let h = (s[1] as usize).min(height - y).max(1);
            (x, y, w, h)
        }
        _ => {
            let x = active_area.0.min(width.saturating_sub(1));
            let y = active_area.1.min(height.saturating_sub(1));
            let w = active_area.2.saturating_sub(x).min(width - x).max(1);
            let h = active_area.3.saturating_sub(y).min(height - y).max(1);
            (x, y, w, h)
        }
    };

    let raw_slice = &raw_samples;
    let mut rec_pixels: Vec<[f32; 3]> = if photometric == 34892 && cpp >= 3 {
        (0..crop_h)
            .into_par_iter()
            .flat_map_iter(|row| {
                let y = crop_y + row;
                let black_vals = &black_vals;
                let white_vals = &white_vals;
                let active_gain_maps = &active_gain_maps;
                (0..crop_w).map(move |col| {
                    let x = crop_x + col;
                    let base = (y * width + x) * cpp;
                    let mut rgb = [0.0_f32; 3];
                    for ch in 0..3 {
                        let b_idx = ((y % bl_h) * bl_w + (x % bl_w)) * cpp + ch;
                        let b = black_vals.get(b_idx).or_else(|| black_vals.get(ch)).copied().unwrap_or(0.0);
                        let w = white_vals.get(ch).or_else(|| white_vals.first()).copied().unwrap_or(4095.0);
                        let mut v = (raw_slice[base + ch] as f32 - b) / (w - b).max(1.0);
                        for gm in active_gain_maps {
                            if y >= gm.top
                                && y < gm.bottom
                                && x >= gm.left
                                && x < gm.right
                                && ch >= gm.plane
                                && ch < gm.plane + gm.planes
                                && ((y - gm.top) % gm.row_pitch == 0)
                                && ((x - gm.left) % gm.col_pitch == 0)
                            {
                                v *= gm.sample_gain(y, x, ch - gm.plane);
                            }
                        }
                        rgb[ch] = v * wb[ch] * exp_scale;
                    }
                    let rec = mul_mat3(&cam_to_rec2020, rgb);
                    crate::decode::clamp_rec2020_preserve_neutral(rec)
                })
            })
            .collect()
    } else {
        // CFA Bayer DNG with DRI
        let cfa_bytes = find_tag(&raw_ifd, 0x828E)
            .map(|t| read_tag_u32s(header_slice, t, endian))
            .unwrap_or_else(|| vec![0, 1, 1, 2]);
        let cfa_dim = find_tag(&raw_ifd, 0x828D)
            .map(|t| read_tag_u32s(header_slice, t, endian))
            .filter(|v| v.len() >= 2)
            .unwrap_or_else(|| vec![2, 2]);
        let ch_h = cfa_dim[0].max(1) as usize;
        let ch_w = cfa_dim[1].max(1) as usize;
        let sample_cfa = |y: isize, x: isize| -> (usize, f32) {
            let cy = y.clamp(0, height as isize - 1) as usize;
            let cx = x.clamp(0, width as isize - 1) as usize;
            let c = cfa_bytes
                .get((cy % ch_h) * ch_w + (cx % ch_w))
                .copied()
                .unwrap_or(1)
                .min(2) as usize;
            let b_idx = (cy % bl_h) * bl_w + (cx % bl_w);
            let b = black_vals.get(b_idx).or_else(|| black_vals.first()).copied().unwrap_or(0.0);
            let w = white_vals.get(c).or_else(|| white_vals.first()).copied().unwrap_or(4095.0);
            let mut v = (raw_samples[cy * width + cx] as f32 - b) / (w - b).max(1.0);
            for gm in &active_gain_maps {
                if cy >= gm.top
                    && cy < gm.bottom
                    && cx >= gm.left
                    && cx < gm.right
                    && ((cy - gm.top) % gm.row_pitch == 0)
                    && ((cx - gm.left) % gm.col_pitch == 0)
                {
                    v *= gm.sample_gain(cy, cx, 0);
                }
            }
            (c, v * wb[c] * exp_scale)
        };

        (0..crop_h)
            .into_par_iter()
            .flat_map_iter(|row| {
                let y = (crop_y + row) as isize;
                (0..crop_w).map(move |col| {
                    let x = (crop_x + col) as isize;
                    let mut sum = [0.0_f32; 3];
                    let mut cnt = [0.0_f32; 3];
                    let (cc, cv) = sample_cfa(y, x);
                    sum[cc] = cv;
                    cnt[cc] = 1.0;
                    for dy in -1_isize..=1 {
                        for dx in -1_isize..=1 {
                            if dy == 0 && dx == 0 {
                                continue;
                            }
                            let (nc, nv) = sample_cfa(y + dy, x + dx);
                            if nc != cc {
                                let w = if dy == 0 || dx == 0 { 1.0 } else { 0.7071 };
                                sum[nc] += nv * w;
                                cnt[nc] += w;
                            }
                        }
                    }
                    let rgb = [
                        sum[0] / cnt[0].max(1.0),
                        sum[1] / cnt[1].max(1.0),
                        sum[2] / cnt[2].max(1.0),
                    ];
                    let rec = mul_mat3(&cam_to_rec2020, rgb);
                    crate::decode::clamp_rec2020_preserve_neutral(rec)
                })
            })
            .collect()
    };

    let ori_val = find_tag(&ifd0, 0x0112)
        .and_then(|t| read_tag_u32s(header_slice, t, endian).first().copied())
        .unwrap_or(1) as u16;
    let ori = rawler::Orientation::from_u16(ori_val);
    let (mut w, mut h);
    (w, h, rec_pixels) =
        crate::decode::apply_orientation_pub(crop_w as u32, crop_h as u32, rec_pixels, ori);

    if let Some(limit) = max_long_edge {
        let long = w.max(h);
        if long > limit && limit > 0 {
            let scale = limit as f32 / long as f32;
            let nw = (w as f32 * scale).round().max(1.0) as u32;
            let nh = (h as f32 * scale).round().max(1.0) as u32;
            rec_pixels = crate::decode::resize_linear_bilinear_pub(&rec_pixels, w, h, nw, nh);
            w = nw;
            h = nh;
        }
    }

    let make = find_tag(&ifd0, 0x010F).and_then(|t| read_tag_ascii(header_slice, t));
    let model = find_tag(&ifd0, 0x0110).and_then(|t| read_tag_ascii(header_slice, t));

    Ok(Some(DecodedImage {
        width: w,
        height: h,
        linear_rec2020: rec_pixels,
        is_raw: true,
        camera_make: make,
        camera_model: model,
        distortion,
        detected_color_space: None,
    }))
}

fn mat3_from_slice(s: &[f32]) -> Option<[[f32; 3]; 3]> {
    if s.len() < 9 || s[..9].iter().all(|v| v.abs() < 1e-6) {
        return None;
    }
    Some([
        [s[0], s[1], s[2]],
        [s[3], s[4], s[5]],
        [s[6], s[7], s[8]],
    ])
}

/// DNG 1.4/1.6 camera color calibration profile parsed from TIFF IFD0.
#[derive(Debug, Clone)]
pub struct DngColorProfile {
    pub cm1: [[f32; 3]; 3],
    pub cm2: Option<[[f32; 3]; 3]>,
    pub cc1: [[f32; 3]; 3],
    pub cc2: [[f32; 3]; 3],
    pub analog_balance: [f32; 3],
    pub fm1: Option<[[f32; 3]; 3]>,
    pub fm2: Option<[[f32; 3]; 3]>,
    pub ill1_kelvin: Option<f32>,
    pub ill2_kelvin: Option<f32>,
}

fn exif_light_source_kelvin(code: u32) -> Option<f32> {
    match code {
        1 => Some(5500.0),  // Daylight
        2 => Some(4200.0),  // Fluorescent
        3 | 17 => Some(2856.0), // Tungsten / Standard light A
        4 => Some(5500.0),  // Flash
        9 => Some(5500.0),  // Fine weather
        10 => Some(6504.0), // Cloudy weather
        11 => Some(7500.0), // Shade
        12 => Some(6500.0), // Daylight fluorescent (D 5700 - 7100K)
        13 => Some(5000.0), // Day white fluorescent (N 4600 - 5400K)
        14 => Some(4150.0), // Cool white fluorescent (W 3900 - 4500K)
        15 => Some(3450.0), // White fluorescent (WW 3200 - 3700K)
        18 => Some(4874.0), // Standard light B
        19 => Some(6774.0), // Standard light C
        20 => Some(5500.0), // D55
        21 => Some(6504.0), // D65
        22 => Some(7500.0), // D75
        23 => Some(5000.0), // D50
        24 => Some(3200.0), // ISO studio tungsten
        _ => None,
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

/// Computes the exact Bradford chromatic adaptation matrix from source white XYZ to destination white XYZ.
fn bradford_cat(src_xyz: [f32; 3], dst_xyz: [f32; 3]) -> [[f32; 3]; 3] {
    const M_BFD: [[f32; 3]; 3] = [
        [0.8951000, 0.2664000, -0.1614000],
        [-0.7502000, 1.7135000, 0.0367000],
        [0.0389000, -0.0685000, 1.0296000],
    ];
    const M_BFD_INV: [[f32; 3]; 3] = [
        [0.9869929, -0.1470543, 0.1599627],
        [0.4323053, 0.5183603, 0.0492912],
        [-0.0085287, 0.0400428, 0.9684867],
    ];
    let src_cone = mul_mat3(&M_BFD, src_xyz);
    let dst_cone = mul_mat3(&M_BFD, dst_xyz);
    if src_cone.iter().any(|&v| !v.is_finite() || v.abs() < 1e-5)
        || dst_cone.iter().any(|&v| !v.is_finite() || v.abs() < 1e-5)
    {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let scale = [
        [dst_cone[0] / src_cone[0], 0.0, 0.0],
        [0.0, dst_cone[1] / src_cone[1], 0.0],
        [0.0, 0.0, dst_cone[2] / src_cone[2]],
    ];
    combine_mat3(&M_BFD_INV, &combine_mat3(&scale, &M_BFD))
}

fn diag_mat3(d: [f32; 3]) -> [[f32; 3]; 3] {
    [[d[0], 0.0, 0.0], [0.0, d[1], 0.0], [0.0, 0.0, d[2]]]
}

/// DNG 1.4/1.6 Chapter 6 canonical solver returning the 3x3 matrix mapping already-white-balanced
/// linear camera RGB (`cam_wb = diag(1 / as_shot_neutral) * cam_raw`) to Linear Rec.2020 (D65).
pub fn solve_dng_spec_wb_cam_to_rec2020(
    profile: &DngColorProfile,
    as_shot_neutral: [f32; 3],
) -> Option<[[f32; 3]; 3]> {
    if as_shot_neutral.iter().any(|&v| !v.is_finite() || v <= 1e-5) {
        return None;
    }
    let ab = diag_mat3(profile.analog_balance);

    // 1. Determine dual-illuminant interpolation weight `w` in [0, 1] (0 => ill1, 1 => ill2)
    // using reciprocal-temperature (mired) iteration per DNG 1.6 Chapter 6.
    let w_blend = if let Some(cm2) = profile.cm2 {
        match (profile.ill1_kelvin, profile.ill2_kelvin) {
            (Some(t1), Some(t2)) if (t2 - t1).abs() >= 50.0 => {
                let inv_t1 = 1.0 / t1;
                let inv_t2 = 1.0 / t2;
                let inv_span = inv_t2 - inv_t1;
                let mut w = 0.5_f32;
                for _ in 0..6 {
                    let cm = lerp_mat3(&profile.cm1, &cm2, w);
                    let cc = lerp_mat3(&profile.cc1, &profile.cc2, w);
                    let xyz_to_cam = combine_mat3(&ab, &combine_mat3(&cc, &cm));
                    let Some(cam_to_xyz) = invert_3x3(xyz_to_cam) else {
                        break;
                    };
                    let xyz = mul_mat3(&cam_to_xyz, as_shot_neutral);
                    let Some(cct) = mccamy_cct_from_xyz(xyz) else {
                        break;
                    };
                    let next_w = ((1.0 / cct - inv_t1) / inv_span).clamp(0.0, 1.0);
                    if (next_w - w).abs() < 1e-4 {
                        w = next_w;
                        break;
                    }
                    w = next_w;
                }
                w
            }
            _ => {
                // Fallback heuristic if CalibrationIlluminant tags are missing
                let rb_ratio = (as_shot_neutral[0] / as_shot_neutral[2]).clamp(0.3, 3.0);
                ((1.55 - rb_ratio) / 0.85).clamp(0.0, 1.0)
            }
        }
    } else {
        0.0
    };

    const D50_XYZ: [f32; 3] = [0.96422, 1.00000, 0.82521];
    const D65_XYZ: [f32; 3] = [0.95047, 1.00000, 1.08883];
    let bradford_d50_to_d65 = bradford_cat(D50_XYZ, D65_XYZ);

    let cc = lerp_mat3(&profile.cc1, &profile.cc2, w_blend);
    let ab_cc = combine_mat3(&ab, &cc);
    let diag_neutral = diag_mat3(as_shot_neutral);

    // 2. Path A: ForwardMatrix1/2 available (standard on Android Camera2 DNGs & Adobe profiles).
    // CameraToXYZ_D50 = FM * diag(1 / ReferenceNeutral) * inv(AB * CC),
    // where ReferenceNeutral = inv(AB * CC) * CameraNeutral.
    // Acting on white-balanced cam_wb (where cam_raw = diag(CameraNeutral) * cam_wb):
    // M_wb_to_XYZ_D50 = FM * diag(1 / ReferenceNeutral) * inv(AB * CC) * diag(CameraNeutral).
    if let Some(f1) = profile.fm1 {
        let fm = if let Some(f2) = profile.fm2 {
            lerp_mat3(&f1, &f2, w_blend)
        } else {
            f1
        };
        if let Some(inv_ab_cc) = invert_3x3(ab_cc) {
            let ref_neutral = mul_mat3(&inv_ab_cc, as_shot_neutral);
            if ref_neutral.iter().all(|&v| v.is_finite() && v > 1e-5) {
                let d_inv = diag_mat3([
                    1.0 / ref_neutral[0],
                    1.0 / ref_neutral[1],
                    1.0 / ref_neutral[2],
                ]);
                let wb_to_xyz_d50 = combine_mat3(
                    &fm,
                    &combine_mat3(&d_inv, &combine_mat3(&inv_ab_cc, &diag_neutral)),
                );
                let wb_to_xyz_d65 = combine_mat3(&bradford_d50_to_d65, &wb_to_xyz_d50);
                let mut m = combine_mat3(&XYZ_TO_REC2020, &wb_to_xyz_d65);
                let w_resp = mul_mat3(&m, [1.0, 1.0, 1.0]);
                for r in 0..3 {
                    let s = if w_resp[r].abs() > 1e-4 { 1.0 / w_resp[r] } else { 1.0 };
                    for c in 0..3 {
                        m[r][c] *= s;
                    }
                }
                return Some(m);
            }
        }
    }

    // 3. Path B: No ForwardMatrix -> invert (AB * CC * CM) and apply Bradford CAT
    // from the solved scene white point XYZ_white to D65_XYZ.
    let cm = if let Some(c2) = profile.cm2 {
        lerp_mat3(&profile.cm1, &c2, w_blend)
    } else {
        profile.cm1
    };
    let xyz_to_cam = combine_mat3(&ab_cc, &cm);
    let cam_to_xyz_scene = invert_3x3(xyz_to_cam)?;
    let raw_white_xyz = mul_mat3(&cam_to_xyz_scene, as_shot_neutral);
    let scene_white_xyz = if raw_white_xyz[1].is_finite() && raw_white_xyz[1] > 1e-5 {
        [
            raw_white_xyz[0] / raw_white_xyz[1],
            1.0,
            raw_white_xyz[2] / raw_white_xyz[1],
        ]
    } else {
        D50_XYZ
    };
    let cat = bradford_cat(scene_white_xyz, D65_XYZ);
    let wb_to_xyz_d65 = combine_mat3(&cat, &combine_mat3(&cam_to_xyz_scene, &diag_neutral));
    let mut m = combine_mat3(&XYZ_TO_REC2020, &wb_to_xyz_d65);
    let w_resp = mul_mat3(&m, [1.0, 1.0, 1.0]);
    for r in 0..3 {
        let s = if w_resp[r].abs() > 1e-4 { 1.0 / w_resp[r] } else { 1.0 };
        for c in 0..3 {
            m[r][c] *= s;
        }
    }
    Some(m)
}

/// Reads DNG IFD0 color tags directly from disk and computes the canonical DNG 1.4/1.6
/// white-balanced camera-to-Linear-Rec.2020 matrix for uncompressed/standard DNG files.
pub fn try_compute_dng_spec_cam_to_rec2020(path: &Path, wb: [f32; 4]) -> Option<[[f32; 3]; 3]> {
    let mut file = File::open(path).ok()?;
    let hdr = read_bytes_at(&mut file, 0, 8)?;
    let endian = match &hdr[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    if endian.u16(&hdr, 2)? != 42 {
        return None;
    }
    let ifd0_off = endian.u32(&hdr, 4)? as u64;
    let (ifd0, _) = read_ifd_from_file(&mut file, ifd0_off, endian)?;

    let is_dng_tag = find_tag(&ifd0, 0xC612).is_some();
    let is_dng_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dng"));
    if !is_dng_tag && !is_dng_ext {
        return None;
    }

    let cm1 = find_tag(&ifd0, 0xC621)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .and_then(|v| mat3_from_slice(&v))?;
    let cm2 = find_tag(&ifd0, 0xC622)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .and_then(|v| mat3_from_slice(&v));
    let fm1 = find_tag(&ifd0, 0xC714)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .and_then(|v| mat3_from_slice(&v));
    let fm2 = find_tag(&ifd0, 0xC715)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .and_then(|v| mat3_from_slice(&v));
    let id3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let cc1 = find_tag(&ifd0, 0xC623)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .and_then(|v| mat3_from_slice(&v))
        .unwrap_or(id3);
    let cc2 = find_tag(&ifd0, 0xC624)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .and_then(|v| mat3_from_slice(&v))
        .unwrap_or(cc1);
    let analog_balance = find_tag(&ifd0, 0xC627)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .filter(|v| v.len() >= 3 && v[0..3].iter().all(|&x| x.is_finite() && x > 1e-4))
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or([1.0, 1.0, 1.0]);
    let ill1_kelvin = find_tag(&ifd0, 0xC65A)
        .map(|t| read_tag_u32s_from_file(&mut file, t, endian))
        .and_then(|v| v.first().copied())
        .and_then(exif_light_source_kelvin);
    let ill2_kelvin = find_tag(&ifd0, 0xC65B)
        .map(|t| read_tag_u32s_from_file(&mut file, t, endian))
        .and_then(|v| v.first().copied())
        .and_then(exif_light_source_kelvin);

    let as_shot_neutral = find_tag(&ifd0, 0xC628)
        .map(|t| read_tag_f32s_from_file(&mut file, t, endian))
        .filter(|v| v.len() >= 3 && v[0..3].iter().all(|&x| x.is_finite() && x > 1e-4))
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or_else(|| {
            [
                1.0 / wb[0].max(1e-4),
                1.0 / wb[1].max(1e-4),
                1.0 / wb[2].max(1e-4),
            ]
        });

    let profile = DngColorProfile {
        cm1,
        cm2,
        cc1,
        cc2,
        analog_balance,
        fm1,
        fm2,
        ill1_kelvin,
        ill2_kelvin,
    };
    solve_dng_spec_wb_cam_to_rec2020(&profile, as_shot_neutral)
}

fn compute_dng_cam_to_rec2020(
    header: &[u8],
    ifd0: &[(u16, TiffTagVal)],
    endian: Endian,
    as_shot_neutral: &[f32],
) -> [[f32; 3]; 3] {
    let Some(cm1) = find_tag(ifd0, 0xC621)
        .map(|t| read_tag_f32s(header, t, endian))
        .and_then(|v| mat3_from_slice(&v))
    else {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    };
    let cm2 = find_tag(ifd0, 0xC622)
        .map(|t| read_tag_f32s(header, t, endian))
        .and_then(|v| mat3_from_slice(&v));
    let fm1 = find_tag(ifd0, 0xC714)
        .map(|t| read_tag_f32s(header, t, endian))
        .and_then(|v| mat3_from_slice(&v));
    let fm2 = find_tag(ifd0, 0xC715)
        .map(|t| read_tag_f32s(header, t, endian))
        .and_then(|v| mat3_from_slice(&v));
    let id3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let cc1 = find_tag(ifd0, 0xC623)
        .map(|t| read_tag_f32s(header, t, endian))
        .and_then(|v| mat3_from_slice(&v))
        .unwrap_or(id3);
    let cc2 = find_tag(ifd0, 0xC624)
        .map(|t| read_tag_f32s(header, t, endian))
        .and_then(|v| mat3_from_slice(&v))
        .unwrap_or(cc1);
    let analog_balance = find_tag(ifd0, 0xC627)
        .map(|t| read_tag_f32s(header, t, endian))
        .filter(|v| v.len() >= 3 && v[0..3].iter().all(|&x| x.is_finite() && x > 1e-4))
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or([1.0, 1.0, 1.0]);
    let ill1_kelvin = find_tag(ifd0, 0xC65A)
        .map(|t| read_tag_u32s(header, t, endian))
        .and_then(|v| v.first().copied())
        .and_then(exif_light_source_kelvin);
    let ill2_kelvin = find_tag(ifd0, 0xC65B)
        .map(|t| read_tag_u32s(header, t, endian))
        .and_then(|v| v.first().copied())
        .and_then(exif_light_source_kelvin);

    let neutral = [
        as_shot_neutral.first().copied().unwrap_or(1.0),
        as_shot_neutral.get(1).copied().unwrap_or(1.0),
        as_shot_neutral.get(2).copied().unwrap_or(1.0),
    ];
    let profile = DngColorProfile {
        cm1,
        cm2,
        cc1,
        cc2,
        analog_balance,
        fm1,
        fm2,
        ill1_kelvin,
        ill2_kelvin,
    };
    solve_dng_spec_wb_cam_to_rec2020(&profile, neutral)
        .unwrap_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
}

fn lerp_mat3(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3], t: f32) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][c] * (1.0 - t) + b[r][c] * t;
        }
    }
    out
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
    let inv = 1.0 / det;
    Some([
        [(c00 * inv) as f32, (c10 * inv) as f32, (c20 * inv) as f32],
        [(c01 * inv) as f32, (c11 * inv) as f32, (c21 * inv) as f32],
        [(c02 * inv) as f32, (c12 * inv) as f32, (c22 * inv) as f32],
    ])
}

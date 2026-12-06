use std::collections::BinaryHeap;
use std::cmp::Reverse;
use std::f32::consts::PI;
use std::sync::OnceLock;

use rayon::prelude::*;

use crate::schema::OutputColorSpace;
use crate::CoreError;

#[rustfmt::skip]
const STD_LUMA_QTABLE: [u8; 64] = [
    16, 11, 10, 16,  24,  40,  51,  61,
    12, 12, 14, 19,  26,  58,  60,  55,
    14, 13, 16, 24,  40,  57,  69,  56,
    14, 17, 22, 29,  51,  87,  80,  62,
    18, 22, 37, 56,  68, 109, 103,  77,
    24, 35, 55, 64,  81, 104, 113,  92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103,  99,
];

#[rustfmt::skip]
const STD_CHROMA_QTABLE: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

#[rustfmt::skip]
const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

fn dct_cos_table() -> &'static [[f32; 8]; 8] {
    static TABLE: OnceLock<[[f32; 8]; 8]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [[0.0_f32; 8]; 8];
        for u in 0..8 {
            let alpha = if u == 0 {
                (1.0_f32 / 8.0).sqrt()
            } else {
                (2.0_f32 / 8.0).sqrt()
            };
            for x in 0..8 {
                t[u][x] = alpha * (((2 * x + 1) as f32) * (u as f32) * PI / 16.0).cos();
            }
        }
        t
    })
}

fn scale_qtable(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [0_u8; 64];
    for i in 0..64 {
        let v = ((base[i] as u32 * scale + 50) / 100).clamp(1, 255) as u8;
        out[i] = v;
    }
    out
}

#[inline]
fn fdct_quant_zigzag(block: &[f32; 64], inv_q: &[f32; 64], cos_t: &[[f32; 8]; 8]) -> [i16; 64] {
    let mut tmp = [0.0_f32; 64];
    for r in 0..8 {
        let row = &block[r * 8..r * 8 + 8];
        for v in 0..8 {
            let cv = &cos_t[v];
            tmp[r * 8 + v] = row[0] * cv[0]
                + row[1] * cv[1]
                + row[2] * cv[2]
                + row[3] * cv[3]
                + row[4] * cv[4]
                + row[5] * cv[5]
                + row[6] * cv[6]
                + row[7] * cv[7];
        }
    }
    let mut coeff = [0.0_f32; 64];
    for u in 0..8 {
        let cu = &cos_t[u];
        for v in 0..8 {
            coeff[u * 8 + v] = tmp[v] * cu[0]
                + tmp[8 + v] * cu[1]
                + tmp[16 + v] * cu[2]
                + tmp[24 + v] * cu[3]
                + tmp[32 + v] * cu[4]
                + tmp[40 + v] * cu[5]
                + tmp[48 + v] * cu[6]
                + tmp[56 + v] * cu[7];
        }
    }
    let mut zz = [0_i16; 64];
    for k in 0..64 {
        let idx = ZIGZAG[k];
        zz[k] = (coeff[idx] * inv_q[idx]).round().clamp(-32767.0, 32767.0) as i16;
    }
    zz
}

#[inline]
fn coeff_size_bits(val: i32) -> (u8, u16) {
    if val == 0 {
        return (0, 0);
    }
    let abs_v = val.unsigned_abs();
    let s = (32 - abs_v.leading_zeros()) as u8;
    let bits = if val < 0 {
        (val + ((1_i32 << s) - 1)) as u16
    } else {
        val as u16
    };
    (s, bits)
}

fn count_block_symbols(zz: &[i16; 64], prev_dc: i32, dc_freq: &mut [u64; 257], ac_freq: &mut [u64; 257]) -> i32 {
    let dc = zz[0] as i32;
    let diff = dc - prev_dc;
    let (dc_s, _) = coeff_size_bits(diff);
    dc_freq[dc_s as usize] += 1;

    let mut last_nz = 0_usize;
    for k in (1..64).rev() {
        if zz[k] != 0 {
            last_nz = k;
            break;
        }
    }

    let mut zero_run = 0_u8;
    for &c in &zz[1..=last_nz] {
        if c == 0 {
            zero_run += 1;
            if zero_run == 16 {
                ac_freq[0xF0] += 1;
                zero_run = 0;
            }
        } else {
            let (s, _) = coeff_size_bits(c as i32);
            let sym = (zero_run << 4) | s;
            ac_freq[sym as usize] += 1;
            zero_run = 0;
        }
    }
    if last_nz < 63 {
        ac_freq[0x00] += 1;
    }
    dc
}

struct OptimalHuff {
    bits: [u8; 16],
    vals: Vec<u8>,
    codes: [(u16, u8); 256],
}

/// Builds a JPEG-compliant canonical Huffman table with max code length <= 16 bits
/// (ITU-T T.81 Annex K.2).
fn build_optimal_huffman(freq: &[u64; 257]) -> OptimalHuff {
    #[derive(Clone)]
    struct Node {
        sym: Option<usize>,
        left: Option<usize>,
        right: Option<usize>,
    }

    let mut nodes: Vec<Node> = Vec::with_capacity(515);
    let mut heap: BinaryHeap<(Reverse<u64>, usize)> = BinaryHeap::new();

    for (sym, &f) in freq.iter().enumerate() {
        if f > 0 || sym == 256 {
            let eff = if sym == 256 { 1 } else { f };
            let id = nodes.len();
            nodes.push(Node {
                sym: Some(sym),
                left: None,
                right: None,
            });
            heap.push((Reverse(eff), id));
        }
    }

    // Ensure at least two nodes exist
    if heap.len() == 1 {
        let id = nodes.len();
        nodes.push(Node {
            sym: Some(0),
            left: None,
            right: None,
        });
        heap.push((Reverse(1), id));
    }

    while heap.len() > 1 {
        let (Reverse(f1), n1) = heap.pop().unwrap();
        let (Reverse(f2), n2) = heap.pop().unwrap();
        let id = nodes.len();
        nodes.push(Node {
            sym: None,
            left: Some(n1),
            right: Some(n2),
        });
        heap.push((Reverse(f1 + f2), id));
    }

    let root = heap.pop().unwrap().1;
    let mut codesize = [0_u8; 257];
    let mut stack = vec![(root, 0_u8)];
    while let Some((nid, depth)) = stack.pop() {
        let n = &nodes[nid];
        if let Some(s) = n.sym {
            codesize[s] = depth.max(1);
        } else {
            if let Some(l) = n.left {
                stack.push((l, depth + 1));
            }
            if let Some(r) = n.right {
                stack.push((r, depth + 1));
            }
        }
    }

    let mut bits_raw = [0_i32; 33];
    for &sz in &codesize {
        if sz > 0 {
            let d = (sz as usize).min(32);
            bits_raw[d] += 1;
        }
    }

    // Annex K.2 Figure K.3: reduce code lengths > 16 down to <= 16
    for i in (17..=32).rev() {
        while bits_raw[i] > 0 {
            let mut j = i - 2;
            while j > 0 && bits_raw[j] == 0 {
                j -= 1;
            }
            if j == 0 {
                break;
            }
            bits_raw[i] -= 2;
            bits_raw[i - 1] += 1;
            bits_raw[j + 1] += 2;
            bits_raw[j] -= 1;
        }
    }

    // Remove sentinel symbol 256 from highest length
    let mut len_i = 16_usize;
    while len_i > 0 && bits_raw[len_i] == 0 {
        len_i -= 1;
    }
    if len_i > 0 {
        bits_raw[len_i] -= 1;
    }

    let mut bits = [0_u8; 16];
    for l in 1..=16 {
        bits[l - 1] = bits_raw[l].max(0) as u8;
    }

    let mut vals = Vec::new();
    for l in 1..=32_u8 {
        for sym in 0..256_usize {
            if codesize[sym] == l {
                vals.push(sym as u8);
            }
        }
    }

    // Assign canonical codes
    let mut codes = [(0_u16, 0_u8); 256];
    let mut code = 0_u16;
    let mut vi = 0_usize;
    for l in 1..=16_u8 {
        let cnt = bits[l as usize - 1] as usize;
        for _ in 0..cnt {
            if vi < vals.len() {
                codes[vals[vi] as usize] = (code, l);
                vi += 1;
            }
            code = code.wrapping_add(1);
        }
        code <<= 1;
    }

    OptimalHuff { bits, vals, codes }
}

struct JpegBitWriter {
    out: Vec<u8>,
    buf: u32,
    nbits: u8,
}

impl JpegBitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            buf: 0,
            nbits: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, bits: u16, size: u8) {
        if size == 0 {
            return;
        }
        self.nbits += size;
        self.buf |= (bits as u32) << (32 - self.nbits);
        while self.nbits >= 8 {
            let byte = (self.buf >> 24) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
            self.nbits -= 8;
            self.buf <<= 8;
        }
    }

    #[inline]
    fn write_block(&mut self, zz: &[i16; 64], prev_dc: i32, dc_h: &OptimalHuff, ac_h: &OptimalHuff) -> i32 {
        let dc = zz[0] as i32;
        let diff = dc - prev_dc;
        let (dc_s, dc_b) = coeff_size_bits(diff);
        let (hc, hl) = dc_h.codes[dc_s as usize];
        self.write_bits(hc, hl);
        self.write_bits(dc_b, dc_s);

        let mut last_nz = 0_usize;
        for k in (1..64).rev() {
            if zz[k] != 0 {
                last_nz = k;
                break;
            }
        }

        let mut zero_run = 0_u8;
        for &c in &zz[1..=last_nz] {
            if c == 0 {
                zero_run += 1;
                if zero_run == 16 {
                    let (zc, zl) = ac_h.codes[0xF0];
                    self.write_bits(zc, zl);
                    zero_run = 0;
                }
            } else {
                let (s, b) = coeff_size_bits(c as i32);
                let sym = (zero_run << 4) | s;
                let (ac_c, ac_l) = ac_h.codes[sym as usize];
                self.write_bits(ac_c, ac_l);
                self.write_bits(b, s);
                zero_run = 0;
            }
        }
        if last_nz < 63 {
            let (ec, el) = ac_h.codes[0x00];
            self.write_bits(ec, el);
        }
        dc
    }

    fn flush_pad(&mut self) {
        if self.nbits > 0 {
            let pad_bits = 8 - self.nbits;
            self.write_bits((1 << pad_bits) - 1, pad_bits);
        }
    }

    fn push_segment(&mut self, marker: u8, payload: &[u8]) {
        self.out.push(0xFF);
        self.out.push(marker);
        let len = (payload.len() + 2) as u16;
        self.out.extend_from_slice(&len.to_be_bytes());
        self.out.extend_from_slice(payload);
    }

    fn push_dht(&mut self, tc_th: u8, h: &OptimalHuff) {
        let mut p = Vec::with_capacity(17 + h.vals.len());
        p.push(tc_th);
        p.extend_from_slice(&h.bits);
        p.extend_from_slice(&h.vals);
        self.push_segment(0xC4, &p);
    }
}

/// Encodes an RGBA8 image into a compact baseline JPEG using standard 4:2:0 chroma subsampling
/// and two-pass optimal Huffman tables.
pub fn encode_rgb8_420_optimized(
    w: u32,
    h: u32,
    rgba8: &[u8],
    quality: u8,
) -> Result<Vec<u8>, CoreError> {
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err(CoreError::Io("invalid JPEG dimensions".to_string()));
    }
    let wu = w as usize;
    let hu = h as usize;
    if rgba8.len() < wu * hu * 4 {
        return Err(CoreError::Io("RGBA8 buffer too short".to_string()));
    }

    let q_y = scale_qtable(&STD_LUMA_QTABLE, quality);
    let q_c = scale_qtable(&STD_CHROMA_QTABLE, quality);
    let mut inv_qy = [0.0_f32; 64];
    let mut inv_qc = [0.0_f32; 64];
    for i in 0..64 {
        inv_qy[i] = 1.0 / (q_y[i] as f32);
        inv_qc[i] = 1.0 / (q_c[i] as f32);
    }

    let cos_t = dct_cos_table();
    let mcu_cols = wu.div_ceil(16);
    let mcu_rows = hu.div_ceil(16);

    // Pass 1 (Rayon parallel per MCU row): RGB -> YCbCr + 4:2:0 box downsample + FDCT + Quant + ZigZag
    let row_blocks: Vec<Vec<[[i16; 64]; 6]>> = (0..mcu_rows)
        .into_par_iter()
        .map(|mr| {
            let mut mcus = Vec::with_capacity(mcu_cols);
            let y_base = mr * 16;
            for mc in 0..mcu_cols {
                let x_base = mc * 16;
                let mut y_full = [0.0_f32; 256];
                let mut cb_full = [0.0_f32; 256];
                let mut cr_full = [0.0_f32; 256];

                for dy in 0..16 {
                    let py = (y_base + dy).min(hu - 1);
                    let row_off = py * wu;
                    for dx in 0..16 {
                        let px = (x_base + dx).min(wu - 1);
                        let p = (row_off + px) * 4;
                        let r = rgba8[p] as f32;
                        let g = rgba8[p + 1] as f32;
                        let b = rgba8[p + 2] as f32;
                        let idx = dy * 16 + dx;
                        y_full[idx] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                        cb_full[idx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                        cr_full[idx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
                    }
                }

                let mut y_blocks = [[0.0_f32; 64]; 4];
                for by in 0..2 {
                    for bx in 0..2 {
                        let b_idx = by * 2 + bx;
                        let mut blk = [0.0_f32; 64];
                        for r in 0..8 {
                            let sy = by * 8 + r;
                            for c in 0..8 {
                                let sx = bx * 8 + c;
                                blk[r * 8 + c] = y_full[sy * 16 + sx];
                            }
                        }
                        y_blocks[b_idx] = blk;
                    }
                }

                let mut cb_blk = [0.0_f32; 64];
                let mut cr_blk = [0.0_f32; 64];
                for r in 0..8 {
                    let sy = r * 2;
                    for c in 0..8 {
                        let sx = c * 2;
                        let i00 = sy * 16 + sx;
                        let i01 = i00 + 1;
                        let i10 = (sy + 1) * 16 + sx;
                        let i11 = i10 + 1;
                        cb_blk[r * 8 + c] =
                            0.25 * (cb_full[i00] + cb_full[i01] + cb_full[i10] + cb_full[i11]);
                        cr_blk[r * 8 + c] =
                            0.25 * (cr_full[i00] + cr_full[i01] + cr_full[i10] + cr_full[i11]);
                    }
                }

                mcus.push([
                    fdct_quant_zigzag(&y_blocks[0], &inv_qy, cos_t),
                    fdct_quant_zigzag(&y_blocks[1], &inv_qy, cos_t),
                    fdct_quant_zigzag(&y_blocks[2], &inv_qy, cos_t),
                    fdct_quant_zigzag(&y_blocks[3], &inv_qy, cos_t),
                    fdct_quant_zigzag(&cb_blk, &inv_qc, cos_t),
                    fdct_quant_zigzag(&cr_blk, &inv_qc, cos_t),
                ]);
            }
            mcus
        })
        .collect();

    // Count optimal Huffman frequencies
    let mut y_dc_freq = [0_u64; 257];
    let mut y_ac_freq = [0_u64; 257];
    let mut c_dc_freq = [0_u64; 257];
    let mut c_ac_freq = [0_u64; 257];
    let mut y_prev = 0_i32;
    let mut cb_prev = 0_i32;
    let mut cr_prev = 0_i32;

    for row in &row_blocks {
        for mcu in row {
            y_prev = count_block_symbols(&mcu[0], y_prev, &mut y_dc_freq, &mut y_ac_freq);
            y_prev = count_block_symbols(&mcu[1], y_prev, &mut y_dc_freq, &mut y_ac_freq);
            y_prev = count_block_symbols(&mcu[2], y_prev, &mut y_dc_freq, &mut y_ac_freq);
            y_prev = count_block_symbols(&mcu[3], y_prev, &mut y_dc_freq, &mut y_ac_freq);
            cb_prev = count_block_symbols(&mcu[4], cb_prev, &mut c_dc_freq, &mut c_ac_freq);
            cr_prev = count_block_symbols(&mcu[5], cr_prev, &mut c_dc_freq, &mut c_ac_freq);
        }
    }

    let y_dc_h = build_optimal_huffman(&y_dc_freq);
    let y_ac_h = build_optimal_huffman(&y_ac_freq);
    let c_dc_h = build_optimal_huffman(&c_dc_freq);
    let c_ac_h = build_optimal_huffman(&c_ac_freq);

    // Pass 2: assemble compact JPEG stream
    let mut jw = JpegBitWriter::with_capacity((wu * hu) / 2 + 4096);
    jw.out.extend_from_slice(&[0xFF, 0xD8]); // SOI
    jw.push_segment(0xE0, b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00");

    let mut dqt_y = Vec::with_capacity(65);
    dqt_y.push(0x00);
    for &idx in &ZIGZAG {
        dqt_y.push(q_y[idx]);
    }
    jw.push_segment(0xDB, &dqt_y);

    let mut dqt_c = Vec::with_capacity(65);
    dqt_c.push(0x01);
    for &idx in &ZIGZAG {
        dqt_c.push(q_c[idx]);
    }
    jw.push_segment(0xDB, &dqt_c);

    let mut sof0 = Vec::with_capacity(15);
    sof0.push(8);
    sof0.extend_from_slice(&(h as u16).to_be_bytes());
    sof0.extend_from_slice(&(w as u16).to_be_bytes());
    sof0.push(3);
    sof0.extend_from_slice(&[1, 0x22, 0]); // Y: 2x2, q=0
    sof0.extend_from_slice(&[2, 0x11, 1]); // Cb: 1x1, q=1
    sof0.extend_from_slice(&[3, 0x11, 1]); // Cr: 1x1, q=1
    jw.push_segment(0xC0, &sof0);

    jw.push_dht(0x00, &y_dc_h);
    jw.push_dht(0x10, &y_ac_h);
    jw.push_dht(0x01, &c_dc_h);
    jw.push_dht(0x11, &c_ac_h);

    jw.push_segment(0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let mut y_dc = 0_i32;
    let mut cb_dc = 0_i32;
    let mut cr_dc = 0_i32;
    for row in &row_blocks {
        for mcu in row {
            y_dc = jw.write_block(&mcu[0], y_dc, &y_dc_h, &y_ac_h);
            y_dc = jw.write_block(&mcu[1], y_dc, &y_dc_h, &y_ac_h);
            y_dc = jw.write_block(&mcu[2], y_dc, &y_dc_h, &y_ac_h);
            y_dc = jw.write_block(&mcu[3], y_dc, &y_dc_h, &y_ac_h);
            cb_dc = jw.write_block(&mcu[4], cb_dc, &c_dc_h, &c_ac_h);
            cr_dc = jw.write_block(&mcu[5], cr_dc, &c_dc_h, &c_ac_h);
        }
    }

    jw.flush_pad();
    jw.out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(jw.out)
}

/// Encodes a single-channel L8 grayscale buffer (e.g., Ultra HDR GainMap) with two-pass optimal Huffman tables.
pub fn encode_luma8_optimized(w: u32, h: u32, gray: &[u8], quality: u8) -> Result<Vec<u8>, CoreError> {
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err(CoreError::Io("invalid grayscale JPEG dimensions".to_string()));
    }
    let wu = w as usize;
    let hu = h as usize;
    if gray.len() < wu * hu {
        return Err(CoreError::Io("L8 buffer too short".to_string()));
    }

    let q_y = scale_qtable(&STD_LUMA_QTABLE, quality);
    let mut inv_qy = [0.0_f32; 64];
    for i in 0..64 {
        inv_qy[i] = 1.0 / (q_y[i] as f32);
    }

    let cos_t = dct_cos_table();
    let cols = wu.div_ceil(8);
    let rows = hu.div_ceil(8);

    let row_blocks: Vec<Vec<[i16; 64]>> = (0..rows)
        .into_par_iter()
        .map(|br| {
            let mut blks = Vec::with_capacity(cols);
            let y_base = br * 8;
            for bc in 0..cols {
                let x_base = bc * 8;
                let mut blk = [0.0_f32; 64];
                for r in 0..8 {
                    let py = (y_base + r).min(hu - 1);
                    for c in 0..8 {
                        let px = (x_base + c).min(wu - 1);
                        blk[r * 8 + c] = gray[py * wu + px] as f32 - 128.0;
                    }
                }
                blks.push(fdct_quant_zigzag(&blk, &inv_qy, cos_t));
            }
            blks
        })
        .collect();

    let mut dc_freq = [0_u64; 257];
    let mut ac_freq = [0_u64; 257];
    let mut prev = 0_i32;
    for row in &row_blocks {
        for blk in row {
            prev = count_block_symbols(blk, prev, &mut dc_freq, &mut ac_freq);
        }
    }
    let dc_h = build_optimal_huffman(&dc_freq);
    let ac_h = build_optimal_huffman(&ac_freq);

    let mut jw = JpegBitWriter::with_capacity((wu * hu) / 4 + 2048);
    jw.out.extend_from_slice(&[0xFF, 0xD8]);
    jw.push_segment(0xE0, b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00");

    let mut dqt = Vec::with_capacity(65);
    dqt.push(0x00);
    for &idx in &ZIGZAG {
        dqt.push(q_y[idx]);
    }
    jw.push_segment(0xDB, &dqt);

    let mut sof0 = Vec::with_capacity(9);
    sof0.push(8);
    sof0.extend_from_slice(&(h as u16).to_be_bytes());
    sof0.extend_from_slice(&(w as u16).to_be_bytes());
    sof0.push(1);
    sof0.extend_from_slice(&[1, 0x11, 0]);
    jw.push_segment(0xC0, &sof0);

    jw.push_dht(0x00, &dc_h);
    jw.push_dht(0x10, &ac_h);
    jw.push_segment(0xDA, &[1, 1, 0x00, 0, 63, 0]);

    let mut dc = 0_i32;
    for row in &row_blocks {
        for blk in row {
            dc = jw.write_block(blk, dc, &dc_h, &ac_h);
        }
    }

    jw.flush_pad();
    jw.out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(jw.out)
}

/// Builds a compact, standard ICC v2 RGB Matrix/TRC profile (~490 bytes) matching the sRGB transfer
/// curve used by `ideal_sensor.wgsl` and D50-adapted primaries of `OutputColorSpace`.
pub fn build_icc_profile(cs: OutputColorSpace) -> Vec<u8> {
    let (desc_str, r_xyz, g_xyz, b_xyz): (&str, [f32; 3], [f32; 3], [f32; 3]) = match cs {
        OutputColorSpace::SRgb => (
            "sRGB IEC61966-2.1",
            [0.436066, 0.222488, 0.013916],
            [0.385147, 0.716873, 0.097076],
            [0.143066, 0.060608, 0.714096],
        ),
        OutputColorSpace::DisplayP3 => (
            "Display P3",
            [0.515121, 0.241196, -0.001053],
            [0.291977, 0.692245, 0.041885],
            [0.157104, 0.066574, 0.784073],
        ),
        OutputColorSpace::Rec2020 => (
            "Rec.2020",
            [0.673462, 0.279037, -0.001938],
            [0.165665, 0.675339, 0.029984],
            [0.125046, 0.045609, 0.796860],
        ),
    };

    let to_s15 = |v: f32| -> [u8; 4] { ((v * 65536.0).round().clamp(-2e9, 2e9) as i32).to_be_bytes() };

    // Tag payloads:
    // 1. desc (type 'desc')
    let mut desc_tag = Vec::new();
    desc_tag.extend_from_slice(b"desc\0\0\0\0");
    let dbytes = desc_str.as_bytes();
    desc_tag.extend_from_slice(&((dbytes.len() + 1) as u32).to_be_bytes());
    desc_tag.extend_from_slice(dbytes);
    desc_tag.push(0);
    desc_tag.extend_from_slice(&[0_u8; 12]); // unicode + scriptcode

    // 2. wtpt (D50)
    let mut wtpt_tag = Vec::with_capacity(20);
    wtpt_tag.extend_from_slice(b"XYZ \0\0\0\0");
    wtpt_tag.extend_from_slice(&to_s15(0.9642));
    wtpt_tag.extend_from_slice(&to_s15(1.0000));
    wtpt_tag.extend_from_slice(&to_s15(0.8249));

    let make_xyz_tag = |xyz: [f32; 3]| -> Vec<u8> {
        let mut t = Vec::with_capacity(20);
        t.extend_from_slice(b"XYZ \0\0\0\0");
        t.extend_from_slice(&to_s15(xyz[0]));
        t.extend_from_slice(&to_s15(xyz[1]));
        t.extend_from_slice(&to_s15(xyz[2]));
        t
    };
    let r_tag = make_xyz_tag(r_xyz);
    let g_tag = make_xyz_tag(g_xyz);
    let b_tag = make_xyz_tag(b_xyz);

    // 3. sRGB parametric TRC ('para' function=3: g, a, b, c, d)
    let mut trc_tag = Vec::with_capacity(32);
    trc_tag.extend_from_slice(b"para\0\0\0\0");
    trc_tag.extend_from_slice(&3_u16.to_be_bytes());
    trc_tag.extend_from_slice(&0_u16.to_be_bytes());
    trc_tag.extend_from_slice(&to_s15(2.4));
    trc_tag.extend_from_slice(&to_s15(1.0 / 1.055));
    trc_tag.extend_from_slice(&to_s15(0.055 / 1.055));
    trc_tag.extend_from_slice(&to_s15(1.0 / 12.92));
    trc_tag.extend_from_slice(&to_s15(0.04045));

    // 4. cprt
    let mut cprt_tag = Vec::new();
    cprt_tag.extend_from_slice(b"text\0\0\0\0");
    cprt_tag.extend_from_slice(b"Photon Meteor\0");

    let tag_count = 9_usize;
    let table_end = 128 + 4 + tag_count * 12;
    let mut body = Vec::new();
    let mut entries: Vec<([u8; 4], u32, u32)> = Vec::new();

    let mut append_tag = |sig: &[u8; 4], data: &[u8], entries: &mut Vec<([u8; 4], u32, u32)>| -> u32 {
        while (table_end + body.len()) % 4 != 0 {
            body.push(0);
        }
        let off = (table_end + body.len()) as u32;
        body.extend_from_slice(data);
        entries.push((*sig, off, data.len() as u32));
        off
    };

    append_tag(b"desc", &desc_tag, &mut entries);
    append_tag(b"wtpt", &wtpt_tag, &mut entries);
    append_tag(b"rXYZ", &r_tag, &mut entries);
    append_tag(b"gXYZ", &g_tag, &mut entries);
    append_tag(b"bXYZ", &b_tag, &mut entries);
    let trc_off = append_tag(b"rTRC", &trc_tag, &mut entries);
    entries.push((*b"gTRC", trc_off, trc_tag.len() as u32));
    entries.push((*b"bTRC", trc_off, trc_tag.len() as u32));
    append_tag(b"cprt", &cprt_tag, &mut entries);

    let total_size = (table_end + body.len()) as u32;
    let mut icc = vec![0_u8; 128];
    icc[0..4].copy_from_slice(&total_size.to_be_bytes());
    icc[8..12].copy_from_slice(&0x0240_0000_u32.to_be_bytes()); // v2.4.0
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"RGB ");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    icc[40..44].copy_from_slice(b"APPL");
    icc[68..72].copy_from_slice(&to_s15(0.9642));
    icc[72..76].copy_from_slice(&to_s15(1.0000));
    icc[76..80].copy_from_slice(&to_s15(0.8249));

    icc.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (sig, off, sz) in entries {
        icc.extend_from_slice(&sig);
        icc.extend_from_slice(&off.to_be_bytes());
        icc.extend_from_slice(&sz.to_be_bytes());
    }
    icc.extend_from_slice(&body);
    icc
}

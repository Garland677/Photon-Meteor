use std::collections::BinaryHeap;
use std::cmp::Reverse;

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

#[inline(always)]
fn dct1d_8_cols_fwd(v: &mut [[f32; 8]; 8]) {
    const INV_SQRT8: f32 = std::f32::consts::FRAC_1_SQRT_2 * 0.5;
    const C1: f32 = 0.9807852804;
    const S1: f32 = 0.1950903220;
    const C2: f32 = 0.9238795325;
    const S2: f32 = 0.3826834324;
    const C3: f32 = 0.8314696123;
    const S3: f32 = 0.5555702330;

    for col in 0..8 {
        let x0 = v[0][col];
        let x1 = v[1][col];
        let x2 = v[2][col];
        let x3 = v[3][col];
        let x4 = v[4][col];
        let x5 = v[5][col];
        let x6 = v[6][col];
        let x7 = v[7][col];

        let e0 = x0 + x7;
        let e1 = x1 + x6;
        let e2 = x2 + x5;
        let e3 = x3 + x4;

        let o0 = x0 - x7;
        let o1 = x1 - x6;
        let o2 = x2 - x5;
        let o3 = x3 - x4;

        let p0 = e0 + e3;
        let p1 = e1 + e2;
        let p2 = e1 - e2;
        let p3 = e0 - e3;

        v[0][col] = (p0 + p1) * INV_SQRT8;
        v[4][col] = (p0 - p1) * INV_SQRT8;
        v[2][col] = (p3 * C2 + p2 * S2) * 0.5;
        v[6][col] = (p3 * S2 - p2 * C2) * 0.5;

        v[1][col] = (o0 * C1 + o1 * C3 + o2 * S3 + o3 * S1) * 0.5;
        v[3][col] = (o0 * C3 - o1 * S1 - o2 * C1 - o3 * S3) * 0.5;
        v[5][col] = (o0 * S3 - o1 * C1 + o2 * S1 + o3 * C3) * 0.5;
        v[7][col] = (o0 * S1 - o1 * S3 + o2 * C3 - o3 * C1) * 0.5;
    }
}

fn scale_qtable(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [0_u8; 64];
    for i in 0..64 {
        let row = i / 8;
        let col = i % 8;
        let freq = row + col;
        let base_scaled = (base[i] as f32 * scale as f32) / 100.0;
        // Psychovisual high-frequency weighting (MozJPEG-inspired): keep DC & structural
        // low/mid frequencies (u+v <= 3) untouched for razor-sharp edges, while gently
        // increasing high-frequency diagonal steps (u+v >= 4) so high-Q (e.g. Q=97) exports
        // do not waste 2-3x bitrate encoding invisible per-pixel RAW shot noise.
        let psy_boost = if freq <= 3 || q >= 100 {
            1.0_f32
        } else {
            let df = (freq - 3) as f32;
            1.0 + 0.10 * df.powf(1.45)
        };
        let v = (base_scaled * psy_boost).round().clamp(1.0, 255.0) as u8;
        out[i] = v;
    }
    out
}

#[inline]
fn fdct_quant_zigzag(block: &[f32; 64], inv_q: &[f32; 64]) -> [i16; 64] {
    let mut m = [[0.0_f32; 8]; 8];
    for r in 0..8 {
        let off = r * 8;
        m[0][r] = block[off];
        m[1][r] = block[off + 1];
        m[2][r] = block[off + 2];
        m[3][r] = block[off + 3];
        m[4][r] = block[off + 4];
        m[5][r] = block[off + 5];
        m[6][r] = block[off + 6];
        m[7][r] = block[off + 7];
    }
    dct1d_8_cols_fwd(&mut m);
    let mut t = [[0.0_f32; 8]; 8];
    for u in 0..8 {
        for r in 0..8 {
            t[r][u] = m[u][r];
        }
    }
    dct1d_8_cols_fwd(&mut t);

    let mut coeff = [0.0_f32; 64];
    for u in 0..8 {
        coeff[u * 8..u * 8 + 8].copy_from_slice(&t[u]);
    }
    let mut zz = [0_i16; 64];
    // ITU-T T.81 Baseline 8-bit (SOF0): DC in [-1024, 1023] => DC diff in [-2047, 2047] (category <= 11)
    zz[0] = (coeff[0] * inv_q[0]).round().clamp(-1024.0, 1023.0) as i16;
    for k in 1..64 {
        let idx = ZIGZAG[k];
        let v = coeff[idx] * inv_q[idx];
        // Gentle frequency-weighted dead-zone on mid/high AC coefficients (k > 5):
        // suppresses sub-threshold +/-1 random sensor noise while leaving real edges intact.
        let dz = if k <= 5 {
            0.0_f32
        } else {
            ((k - 5) as f32 / 58.0) * 0.28
        };
        let qv = if v.abs() < 0.5 + dz {
            0.0_f32
        } else {
            v.round()
        };
        // ITU-T T.81 Baseline 8-bit (SOF0): AC in [-1023, 1023] (size <= 10)
        zz[k] = qv.clamp(-1023.0, 1023.0) as i16;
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

    let mut bits_raw = [0_i32; 65];
    for &sz in &codesize {
        if sz > 0 {
            let d = (sz as usize).min(64);
            bits_raw[d] += 1;
        }
    }

    // Annex K.2 Figure K.3: reduce code lengths > 16 down to <= 16
    for i in (17..=64).rev() {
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
    for l in 1..=64_u8 {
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

#[inline]
fn encode_one_mcu_blocks(
    rgba8: &[u8],
    wu: usize,
    hu: usize,
    y_base: usize,
    x_base: usize,
    interior: bool,
    inv_qy: &[f32; 64],
    inv_qc: &[f32; 64],
) -> [[i16; 64]; 6] {
    let mut y_blocks = [[0.0_f32; 64]; 4];
    let mut cb_full = [0.0_f32; 256];
    let mut cr_full = [0.0_f32; 256];

    if interior {
        for dy in 0..16 {
            let py = y_base + dy;
            let row_slice = &rgba8[(py * wu + x_base) * 4..(py * wu + x_base + 16) * 4];
            let by = dy >> 3;
            let ry = (dy & 7) << 3;
            let cb_row = &mut cb_full[dy * 16..dy * 16 + 16];
            let cr_row = &mut cr_full[dy * 16..dy * 16 + 16];
            for dx in 0..16 {
                let p = dx * 4;
                let r = row_slice[p] as f32;
                let g = row_slice[p + 1] as f32;
                let b = row_slice[p + 2] as f32;
                let b_idx = by * 2 + (dx >> 3);
                y_blocks[b_idx][ry + (dx & 7)] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                cb_row[dx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                cr_row[dx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
            }
        }
    } else {
        for dy in 0..16 {
            let py = (y_base + dy).min(hu - 1);
            let row_off = py * wu;
            let by = dy >> 3;
            let ry = (dy & 7) << 3;
            for dx in 0..16 {
                let px = (x_base + dx).min(wu - 1);
                let p = (row_off + px) * 4;
                let r = rgba8[p] as f32;
                let g = rgba8[p + 1] as f32;
                let b = rgba8[p + 2] as f32;
                let b_idx = by * 2 + (dx >> 3);
                y_blocks[b_idx][ry + (dx & 7)] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                let idx = dy * 16 + dx;
                cb_full[idx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                cr_full[idx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
            }
        }
    }

    let mut cb_blk = [0.0_f32; 64];
    let mut cr_blk = [0.0_f32; 64];
    for r in 0..8 {
        let sy = r * 2;
        let r0 = sy * 16;
        let r1 = (sy + 1) * 16;
        for c in 0..8 {
            let sx = c * 2;
            cb_blk[r * 8 + c] = 0.25
                * (cb_full[r0 + sx] + cb_full[r0 + sx + 1] + cb_full[r1 + sx] + cb_full[r1 + sx + 1]);
            cr_blk[r * 8 + c] = 0.25
                * (cr_full[r0 + sx] + cr_full[r0 + sx + 1] + cr_full[r1 + sx] + cr_full[r1 + sx + 1]);
        }
    }

    [
        fdct_quant_zigzag(&y_blocks[0], inv_qy),
        fdct_quant_zigzag(&y_blocks[1], inv_qy),
        fdct_quant_zigzag(&y_blocks[2], inv_qy),
        fdct_quant_zigzag(&y_blocks[3], inv_qy),
        fdct_quant_zigzag(&cb_blk, inv_qc),
        fdct_quant_zigzag(&cr_blk, inv_qc),
    ]
}

fn seed_complete_huffman_freqs(dc_freq: &mut [u64; 257], ac_freq: &mut [u64; 257]) {
    // Guarantee every valid ITU-T T.81 8-bit Baseline (SOF0) DC (0..=11) & AC (EOB, ZRL,
    // run 0..=15 x size 1..=10) symbol has a non-zero code length when building tables from
    // a sampled subset of MCU rows. Never emit 12-bit extended symbols (DC 12..15 / AC size 11),
    // which strict parsers like Adobe Photoshop reject as malformed Baseline DHT tables.
    for s in 0..=11 {
        dc_freq[s] = dc_freq[s].max(1);
    }
    ac_freq[0x00] = ac_freq[0x00].max(1);
    ac_freq[0xF0] = ac_freq[0xF0].max(1);
    for run in 0..=15_usize {
        for s in 1..=10_usize {
            let sym = (run << 4) | s;
            ac_freq[sym] = ac_freq[sym].max(1);
        }
    }
}

/// Encodes an RGBA8 image into a compact baseline JPEG using standard 4:2:0 chroma subsampling.
/// For images >= 128px tall, uses fast sampled optimal Huffman tables + standard JPEG DRI
/// (`0xFF 0xDD` / `RST0..RST7`) multi-threaded single-pass stripe encoding, eliminating the
/// 144–600 MB `row_blocks` intermediate buffer and parallelizing bitstream generation across cores.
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

    let mcu_cols = wu.div_ceil(16);
    let mcu_rows = hu.div_ceil(16);

    // Choose multi-threaded DRI single-pass path whenever the image has enough MCU rows and
    // a row-aligned restart interval fits cleanly in 16-bit DRI (`<= 65535` MCUs).
    let max_strip_rows = (65535 / mcu_cols.max(1)).max(1);
    let strip_rows = (mcu_rows / 12).clamp(4, 16).min(max_strip_rows);
    let use_dri_parallel = mcu_rows >= 8 && strip_rows * mcu_cols <= 65535;

    if use_dri_parallel {
        // Step 1: Sample ~1/12 of MCU rows in parallel to build near-optimal Huffman tables (< 5 ms).
        let sample_step = (mcu_rows / 12).max(1);
        let sample_rows: Vec<usize> = (0..mcu_rows).step_by(sample_step).collect();
        let sampled_freqs: Vec<([u64; 257], [u64; 257], [u64; 257], [u64; 257])> = sample_rows
            .par_iter()
            .map(|&mr| {
                let mut y_dc = [0_u64; 257];
                let mut y_ac = [0_u64; 257];
                let mut c_dc = [0_u64; 257];
                let mut c_ac = [0_u64; 257];
                let mut y_prev = 0_i32;
                let mut cb_prev = 0_i32;
                let mut cr_prev = 0_i32;
                let y_base = mr * 16;
                let interior_y = y_base + 16 <= hu;
                for mc in 0..mcu_cols {
                    let x_base = mc * 16;
                    let mcu = encode_one_mcu_blocks(
                        rgba8,
                        wu,
                        hu,
                        y_base,
                        x_base,
                        interior_y && (x_base + 16 <= wu),
                        &inv_qy,
                        &inv_qc,
                    );
                    y_prev = count_block_symbols(&mcu[0], y_prev, &mut y_dc, &mut y_ac);
                    y_prev = count_block_symbols(&mcu[1], y_prev, &mut y_dc, &mut y_ac);
                    y_prev = count_block_symbols(&mcu[2], y_prev, &mut y_dc, &mut y_ac);
                    y_prev = count_block_symbols(&mcu[3], y_prev, &mut y_dc, &mut y_ac);
                    cb_prev = count_block_symbols(&mcu[4], cb_prev, &mut c_dc, &mut c_ac);
                    cr_prev = count_block_symbols(&mcu[5], cr_prev, &mut c_dc, &mut c_ac);
                }
                (y_dc, y_ac, c_dc, c_ac)
            })
            .collect();

        let mut y_dc_freq = [0_u64; 257];
        let mut y_ac_freq = [0_u64; 257];
        let mut c_dc_freq = [0_u64; 257];
        let mut c_ac_freq = [0_u64; 257];
        for (yd, ya, cd, ca) in sampled_freqs {
            for i in 0..257 {
                y_dc_freq[i] += yd[i] * 16;
                y_ac_freq[i] += ya[i] * 16;
                c_dc_freq[i] += cd[i] * 16;
                c_ac_freq[i] += ca[i] * 16;
            }
        }
        seed_complete_huffman_freqs(&mut y_dc_freq, &mut y_ac_freq);
        seed_complete_huffman_freqs(&mut c_dc_freq, &mut c_ac_freq);

        let y_dc_h = build_optimal_huffman(&y_dc_freq);
        let y_ac_h = build_optimal_huffman(&y_ac_freq);
        let c_dc_h = build_optimal_huffman(&c_dc_freq);
        let c_ac_h = build_optimal_huffman(&c_ac_freq);

        // Step 2: Encode each DRI stripe completely in parallel (zero `row_blocks` heap buffer!).
        let restart_interval = (strip_rows * mcu_cols) as u16;
        let num_stripes = mcu_rows.div_ceil(strip_rows);
        let stripe_bytes: Vec<Vec<u8>> = (0..num_stripes)
            .into_par_iter()
            .map(|s_idx| {
                let mr0 = s_idx * strip_rows;
                let mr1 = (mr0 + strip_rows).min(mcu_rows);
                let est_cap = ((mr1 - mr0) * mcu_cols * 96).max(4096);
                let mut sw = JpegBitWriter::with_capacity(est_cap);
                let mut y_dc = 0_i32;
                let mut cb_dc = 0_i32;
                let mut cr_dc = 0_i32;
                for mr in mr0..mr1 {
                    let y_base = mr * 16;
                    let interior_y = y_base + 16 <= hu;
                    for mc in 0..mcu_cols {
                        let x_base = mc * 16;
                        let mcu = encode_one_mcu_blocks(
                            rgba8,
                            wu,
                            hu,
                            y_base,
                            x_base,
                            interior_y && (x_base + 16 <= wu),
                            &inv_qy,
                            &inv_qc,
                        );
                        y_dc = sw.write_block(&mcu[0], y_dc, &y_dc_h, &y_ac_h);
                        y_dc = sw.write_block(&mcu[1], y_dc, &y_dc_h, &y_ac_h);
                        y_dc = sw.write_block(&mcu[2], y_dc, &y_dc_h, &y_ac_h);
                        y_dc = sw.write_block(&mcu[3], y_dc, &y_dc_h, &y_ac_h);
                        cb_dc = sw.write_block(&mcu[4], cb_dc, &c_dc_h, &c_ac_h);
                        cr_dc = sw.write_block(&mcu[5], cr_dc, &c_dc_h, &c_ac_h);
                    }
                }
                sw.flush_pad();
                sw.out
            })
            .collect();

        let total_scan: usize = stripe_bytes.iter().map(|v| v.len()).sum();
        let mut jw = JpegBitWriter::with_capacity(total_scan + num_stripes * 2 + 2048);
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
        sof0.extend_from_slice(&[1, 0x22, 0]);
        sof0.extend_from_slice(&[2, 0x11, 1]);
        sof0.extend_from_slice(&[3, 0x11, 1]);
        jw.push_segment(0xC0, &sof0);

        // DRI (Define Restart Interval): 0xFF 0xDD
        jw.push_segment(0xDD, &restart_interval.to_be_bytes());

        jw.push_dht(0x00, &y_dc_h);
        jw.push_dht(0x10, &y_ac_h);
        jw.push_dht(0x01, &c_dc_h);
        jw.push_dht(0x11, &c_ac_h);

        jw.push_segment(0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

        for (idx, seg) in stripe_bytes.iter().enumerate() {
            jw.out.extend_from_slice(seg);
            if idx + 1 < num_stripes {
                jw.out.push(0xFF);
                jw.out.push(0xD0 + ((idx & 7) as u8));
            }
        }
        jw.out.extend_from_slice(&[0xFF, 0xD9]);
        return Ok(jw.out);
    }

    // Small-image fallback: exact two-pass optimal Huffman without DRI overhead.
    let row_blocks: Vec<Vec<[[i16; 64]; 6]>> = (0..mcu_rows)
        .into_par_iter()
        .map(|mr| {
            let mut mcus = Vec::with_capacity(mcu_cols);
            let y_base = mr * 16;
            let interior_y = y_base + 16 <= hu;
            for mc in 0..mcu_cols {
                let x_base = mc * 16;
                mcus.push(encode_one_mcu_blocks(
                    rgba8,
                    wu,
                    hu,
                    y_base,
                    x_base,
                    interior_y && (x_base + 16 <= wu),
                    &inv_qy,
                    &inv_qc,
                ));
            }
            mcus
        })
        .collect();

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
    sof0.extend_from_slice(&[1, 0x22, 0]);
    sof0.extend_from_slice(&[2, 0x11, 1]);
    sof0.extend_from_slice(&[3, 0x11, 1]);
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
                blks.push(fdct_quant_zigzag(&blk, &inv_qy));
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

    // Tag payloads (strictly ICC v2.4.0 compliant for Adobe ACE / Photoshop):
    // 1. desc (type 'desc'): 8B header + 4B ascii count + NUL-terminated ASCII +
    //    4B unicode lang + 4B unicode count + 2B scriptcode + 1B scriptcode count + 67B scriptcode buf (78B trailer).
    let mut desc_tag = Vec::new();
    desc_tag.extend_from_slice(b"desc\0\0\0\0");
    let dbytes = desc_str.as_bytes();
    desc_tag.extend_from_slice(&((dbytes.len() + 1) as u32).to_be_bytes());
    desc_tag.extend_from_slice(dbytes);
    desc_tag.push(0);
    desc_tag.extend_from_slice(&[0_u8; 78]); // full ICC v2 unicode(8) + scriptcode(70)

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

    // 3. sRGB TRC using ICC v2 standard 'curv' (1024-entry u16 LUT; 'para' is ICC v4-only and rejected by Photoshop ACE)
    const TRC_N: usize = 1024;
    let mut trc_tag = Vec::with_capacity(12 + TRC_N * 2);
    trc_tag.extend_from_slice(b"curv\0\0\0\0");
    trc_tag.extend_from_slice(&(TRC_N as u32).to_be_bytes());
    for i in 0..TRC_N {
        let x = i as f64 / (TRC_N - 1) as f64;
        let y = if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        };
        let q = (y * 65535.0).round().clamp(0.0, 65535.0) as u16;
        trc_tag.extend_from_slice(&q.to_be_bytes());
    }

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

    // ICC spec requires profile total size to be a multiple of 4 bytes.
    while (table_end + body.len()) % 4 != 0 {
        body.push(0);
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round81_fast_butterfly_jpeg_encodes_valid_high_psnr_420_and_luma() {
        let w = 128_u32;
        let h = 96_u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut gray = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 2).min(255)) as u8;
                let g = ((y * 2 + 20).min(255)) as u8;
                let b = (((x + y) / 2 + 40).min(255)) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
                let lum = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32).round() as u8;
                gray.push(lum);
            }
        }

        let jpg = encode_rgb8_420_optimized(w, h, &rgba, 95).unwrap();
        let dec = image::load_from_memory(&jpg).expect("valid 4:2:0 JPEG").to_rgb8();
        assert_eq!((dec.width(), dec.height()), (w, h));
        let mut mse = 0.0_f64;
        for (px, orig) in dec.pixels().zip(rgba.chunks_exact(4)) {
            for c in 0..3 {
                let d = px.0[c] as f64 - orig[c] as f64;
                mse += d * d;
            }
        }
        mse /= (w * h * 3) as f64;
        let psnr = 10.0 * (255.0_f64 * 255.0 / mse.max(1e-6)).log10();
        assert!(psnr > 34.0, "RGB420 JPEG PSNR degraded unexpectedly: {psnr:.2} dB");

        let ljpg = encode_luma8_optimized(w, h, &gray, 90).unwrap();
        let ldec = image::load_from_memory(&ljpg).expect("valid L8 JPEG").to_luma8();
        assert_eq!((ldec.width(), ldec.height()), (w, h));
        let mut lmse = 0.0_f64;
        for (px, &orig) in ldec.pixels().zip(gray.iter()) {
            let d = px.0[0] as f64 - orig as f64;
            lmse += d * d;
        }
        lmse /= (w * h) as f64;
        let lpsnr = 10.0 * (255.0_f64 * 255.0 / lmse.max(1e-6)).log10();
        assert!(lpsnr > 38.0, "L8 JPEG PSNR degraded unexpectedly: {lpsnr:.2} dB");
    }

    #[test]
    fn round85_dri_parallel_jpeg_decodes_cleanly_with_high_psnr() {
        // Height 320 -> 20 MCU rows (>= 16), exercising the sampled-Huffman + DRI/RST multi-threaded encoder.
        let w = 384_u32;
        let h = 320_u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = (((x * 255) / w) as i32 + (((x / 8 + y / 8) % 2) as i32) * 18).clamp(0, 255) as u8;
                let g = (((y * 255) / h) as i32 + ((x * 3 + y * 5) % 19) as i32).clamp(0, 255) as u8;
                let b = (220_i32 - (((x + y) * 180) / (w + h)) as i32).clamp(0, 255) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let jpg = encode_rgb8_420_optimized(w, h, &rgba, 95).unwrap();
        assert!(
            jpg.windows(2).any(|m| m == [0xFF, 0xDD]),
            "parallel DRI JPEG must emit 0xFF 0xDD DRI marker"
        );
        assert!(
            jpg.windows(2).any(|m| m == [0xFF, 0xD0]),
            "parallel DRI JPEG must emit RST0 (0xFF 0xD0) restart markers"
        );
        let dec = image::load_from_memory(&jpg)
            .expect("standard JPEG decoder must decode DRI/RST parallel JPEG cleanly")
            .to_rgb8();
        assert_eq!((dec.width(), dec.height()), (w, h));
        let mut mse = 0.0_f64;
        for (px, orig) in dec.pixels().zip(rgba.chunks_exact(4)) {
            for c in 0..3 {
                let d = px.0[c] as f64 - orig[c] as f64;
                mse += d * d;
            }
        }
        mse /= (w * h * 3) as f64;
        let psnr = 10.0 * (255.0_f64 * 255.0 / mse.max(1e-6)).log10();
        assert!(psnr > 34.0, "DRI parallel JPEG PSNR degraded: {psnr:.2} dB");
    }

    #[test]
    fn round148_psychovisual_q97_tames_raw_shot_noise_while_keeping_high_psnr() {
        let w = 256_u32;
        let h = 256_u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut rng: u32 = 0x1234_5678;
        for y in 0..h {
            for x in 0..w {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((rng >> 24) as i32 % 7) - 3; // +/-3/255 realistic RAW shot noise
                let base_r = ((x * 220) / w) as i32 + 15;
                let base_g = ((y * 220) / h) as i32 + 15;
                let base_b = 140;
                rgba.push((base_r + n).clamp(0, 255) as u8);
                rgba.push((base_g + n).clamp(0, 255) as u8);
                rgba.push((base_b + n).clamp(0, 255) as u8);
                rgba.push(255);
            }
        }
        let jpg97 = encode_rgb8_420_optimized(w, h, &rgba, 97).unwrap();
        let bpp = (jpg97.len() as f64 * 8.0) / (w as f64 * h as f64);
        let dec = image::load_from_memory(&jpg97).expect("valid Q97 JPEG").to_rgb8();
        let mut mse = 0.0_f64;
        for (px, orig) in dec.pixels().zip(rgba.chunks_exact(4)) {
            for c in 0..3 {
                let d = px.0[c] as f64 - orig[c] as f64;
                mse += d * d;
            }
        }
        mse /= (w * h * 3) as f64;
        let psnr = 10.0 * (255.0_f64 * 255.0 / mse.max(1e-6)).log10();
        assert!(psnr > 40.0, "Q97 psychovisual PSNR must stay high (>40 dB), got {psnr:.2} dB");
        assert!(bpp < 3.6, "Q97 noisy photo bitrate should stay compact (<3.6 bpp), got {bpp:.2} bpp");
    }

    #[test]
    fn round184_icc_v24_profile_strict_photoshop_compliance() {
        for cs in [OutputColorSpace::SRgb, OutputColorSpace::DisplayP3, OutputColorSpace::Rec2020] {
            let icc = build_icc_profile(cs);
            let declared_len = u32::from_be_bytes([icc[0], icc[1], icc[2], icc[3]]) as usize;
            assert_eq!(declared_len, icc.len(), "ICC declared size must match byte length");
            assert_eq!(icc.len() % 4, 0, "ICC total size must be 4-byte aligned");
            assert_eq!(&icc[8..12], &0x0240_0000_u32.to_be_bytes(), "ICC version must be v2.4.0");
            assert_eq!(&icc[36..40], b"acsp");

            let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
            assert_eq!(tag_count, 9);
            for i in 0..tag_count {
                let base = 132 + i * 12;
                let sig = &icc[base..base + 4];
                let off = u32::from_be_bytes([icc[base + 4], icc[base + 5], icc[base + 6], icc[base + 7]]) as usize;
                let sz = u32::from_be_bytes([icc[base + 8], icc[base + 9], icc[base + 10], icc[base + 11]]) as usize;
                assert_eq!(off % 4, 0, "tag {:?} offset must be 4-byte aligned", sig);
                assert!(off + sz <= icc.len(), "tag {:?} out of bounds", sig);
                if sig == b"desc" {
                    assert_eq!(&icc[off..off + 4], b"desc");
                    let ascii_len = u32::from_be_bytes([icc[off + 8], icc[off + 9], icc[off + 10], icc[off + 11]]) as usize;
                    assert_eq!(sz, 12 + ascii_len + 78, "ICC v2 desc tag must include full 78B unicode+scriptcode trailer");
                }
                if sig == b"rTRC" || sig == b"gTRC" || sig == b"bTRC" {
                    assert_eq!(&icc[off..off + 4], b"curv", "ICC v2 TRC must use 'curv' (never v4-only 'para')");
                    let entries = u32::from_be_bytes([icc[off + 8], icc[off + 9], icc[off + 10], icc[off + 11]]) as usize;
                    assert_eq!(entries, 1024);
                    assert_eq!(sz, 12 + entries * 2);
                }
            }
        }
    }

    #[test]
    fn round185_parallel_dri_jpeg_dht_strictly_obeys_8bit_baseline_sof0_limits() {
        // 256x192 triggers parallel DRI single-pass path (mcu_rows = 12 >= 8)
        let (w, h) = (256_u32, 192_u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.push(((x * 255) / w) as u8);
                rgba.push(((y * 255) / h) as u8);
                rgba.push((((x ^ y) * 3) & 255) as u8);
                rgba.push(255);
            }
        }
        let jpg = encode_rgb8_420_optimized(w, h, &rgba, 95).unwrap();
        // Walk all JPEG markers before SOS and validate every DHT table
        let mut pos = 2_usize;
        let mut dht_count = 0_usize;
        while pos + 4 <= jpg.len() {
            assert_eq!(jpg[pos], 0xFF, "expected marker at {pos}");
            let m = jpg[pos + 1];
            if m == 0xDA || m == 0xD9 { break; }
            let seg_len = u16::from_be_bytes([jpg[pos + 2], jpg[pos + 3]]) as usize;
            let payload = &jpg[pos + 4..pos + 2 + seg_len];
            if m == 0xC4 {
                let mut off = 0_usize;
                while off < payload.len() {
                    let tc_th = payload[off];
                    let tc = tc_th >> 4;
                    let bits = &payload[off + 1..off + 17];
                    let total_vals: usize = bits.iter().map(|&b| b as usize).sum();
                    let vals = &payload[off + 17..off + 17 + total_vals];
                    if tc == 0 {
                        for &sym in vals {
                            assert!(sym <= 11, "Baseline 8-bit DC symbol {sym} > 11 rejected by Photoshop");
                        }
                    } else {
                        for &sym in vals {
                            let sz = sym & 0x0F;
                            assert!(sz <= 10, "Baseline 8-bit AC symbol 0x{sym:02X} has size {sz} > 10 rejected by Photoshop");
                        }
                    }
                    dht_count += 1;
                    off += 17 + total_vals;
                }
            }
            pos += 2 + seg_len;
        }
        assert_eq!(dht_count, 4, "expected 4 Baseline DHT tables");
    }
}

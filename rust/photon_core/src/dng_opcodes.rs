//! Unified Adobe DNG 1.3+ camera metadata and opcode parser & linear Bayer processor.
//!
//! Covers:
//! - `OpcodeList1` (`0xC74C`): `FixBadPixelsConstant` (ID=4) & `FixBadPixelsList` (ID=5)
//! - `OpcodeList2` (`0xC74D`) & `OpcodeList3` (`0xC74E`): `GainMap` (ID=9)
//! - `NoiseProfile` (`0xC761`): per-channel Poisson-Gaussian `(S_c, O_c)` in `[0, 1]` domain
//! - `WhiteLevel` (`0xC61D`): exact / dynamic white level(s)
//!
//! IMPORTANT: `NoiseProfile` is strictly used for noise estimation and vignetting gain soft-capping;
//! it is NEVER used to blur or denoise image pixels.

use rayon::prelude::*;

#[derive(Debug, Clone)]
pub struct DngGainMap {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
    pub plane: usize,
    pub planes: usize,
    pub row_pitch: usize,
    pub col_pitch: usize,
    pub points_v: usize,
    pub points_h: usize,
    pub spacing_v: f64,
    pub spacing_h: f64,
    pub origin_v: f64,
    pub origin_h: f64,
    pub map_planes: usize,
    pub gains: Vec<f32>,
}

impl DngGainMap {
    pub fn is_identity(&self) -> bool {
        self.gains.is_empty() || self.gains.iter().all(|&g| (g - 1.0).abs() < 1e-4)
    }

    #[inline]
    pub fn matches_pixel(&self, y: usize, x: usize, plane_idx: usize) -> bool {
        y >= self.top
            && y < self.bottom
            && x >= self.left
            && x < self.right
            && plane_idx >= self.plane
            && plane_idx < self.plane + self.planes
            && ((y - self.top) % self.row_pitch == 0)
            && ((x - self.left) % self.col_pitch == 0)
    }

    #[inline]
    pub fn sample_gain(&self, y: usize, x: usize, plane_idx: usize) -> f32 {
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

#[derive(Debug, Clone, Default)]
pub struct DngCameraMetadata {
    pub bad_pixel_constant: Option<u32>,
    pub bad_pixel_points: Vec<(u32, u32)>,
    pub bad_pixel_rects: Vec<(u32, u32, u32, u32)>,
    pub gain_maps: Vec<DngGainMap>,
    /// Per-channel `(S_c, O_c)` in normalized `[0, 1]` domain (`var(x) = S_c * x + O_c`).
    pub noise_profile: Vec<(f64, f64)>,
    pub white_levels: Vec<f32>,
    /// Optional DNG ActiveArea (`0xC68D`): `[top, left, bottom, right]`.
    pub active_area: Option<[u32; 4]>,
}

impl DngCameraMetadata {
    pub fn has_hw_bad_pixel_map(&self) -> bool {
        self.bad_pixel_constant.is_some()
            || !self.bad_pixel_points.is_empty()
            || !self.bad_pixel_rects.is_empty()
    }

    pub fn has_active_gain_maps(&self) -> bool {
        self.gain_maps.iter().any(|m| !m.is_identity())
    }

    pub fn max_raw_gain(&self) -> f32 {
        let mut mx = 1.0_f32;
        for gm in &self.gain_maps {
            for &g in &gm.gains {
                if g.is_finite() && g > mx {
                    mx = g;
                }
            }
        }
        mx
    }

    /// Maximum normalized read-noise std `sqrt(O_c)` across channels if `noise_profile` is present.
    pub fn max_read_noise_std(&self) -> Option<f32> {
        let mut max_o = 0.0_f64;
        let mut found = false;
        for &(_s, o) in &self.noise_profile {
            if o.is_finite() && o >= 0.0 {
                max_o = max_o.max(o);
                found = true;
            }
        }
        if found && max_o > 0.0 {
            Some(max_o.sqrt() as f32)
        } else {
            None
        }
    }

    /// Mean normalized `(S, O)` across channels if `noise_profile` is valid.
    pub fn mean_noise_profile(&self) -> Option<(f32, f32)> {
        let mut sum_s = 0.0_f64;
        let mut sum_o = 0.0_f64;
        let mut n = 0_usize;
        for &(s, o) in &self.noise_profile {
            if s.is_finite() && o.is_finite() && s >= 0.0 && o >= 0.0 {
                sum_s += s;
                sum_o += o;
                n += 1;
            }
        }
        if n > 0 && (sum_s > 0.0 || sum_o > 0.0) {
            Some(((sum_s / n as f64) as f32, (sum_o / n as f64) as f32))
        } else {
            None
        }
    }
}

/// Parses Opcode ID=9 (`GainMap`) entries from a big-endian Adobe DNG OpcodeList blob.
pub fn parse_opcode_list_gain_maps(bytes: &[u8]) -> Vec<DngGainMap> {
    let mut maps = Vec::new();
    if bytes.len() < 4 {
        return maps;
    }
    let count = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let mut pos = 4_usize;
    for _ in 0..count.min(64) {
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
            if expected > 0 && expected <= 262_144 && p.len() >= 76 + expected * 4 {
                let mut gains = Vec::with_capacity(expected);
                for k in 0..expected {
                    let off = 76 + k * 4;
                    let g = f32::from_be_bytes(p[off..off + 4].try_into().unwrap());
                    gains.push(if g.is_finite() { g } else { 1.0 });
                }
                let gm = DngGainMap {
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
                };
                if !gm.is_identity() {
                    maps.push(gm);
                }
            }
        }
    }
    maps
}

/// Parses Opcode ID=4 (`FixBadPixelsConstant`) and ID=5 (`FixBadPixelsList`) from `OpcodeList1`.
pub fn parse_opcode1_bad_pixels(
    bytes: &[u8],
    constant_out: &mut Option<u32>,
    points_out: &mut Vec<(u32, u32)>,
    rects_out: &mut Vec<(u32, u32, u32, u32)>,
) {
    if bytes.len() < 4 {
        return;
    }
    let count = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let mut pos = 4_usize;
    for _ in 0..count.min(64) {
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
        if oid == 4 && p.len() >= 8 {
            // FixBadPixelsConstant: constant (u32), bayerPhase (u32)
            let c = u32::from_be_bytes(p[0..4].try_into().unwrap());
            *constant_out = Some(c);
        } else if oid == 5 && p.len() >= 12 {
            // FixBadPixelsList: bayerPhase (u32), badPointCount (u32), badRectCount (u32),
            // followed by (row, col) pairs and (top, left, bottom, right) quads.
            let n_pts = u32::from_be_bytes(p[4..8].try_into().unwrap()) as usize;
            let n_rects = u32::from_be_bytes(p[8..12].try_into().unwrap()) as usize;
            let pts_bytes = n_pts.saturating_mul(8);
            let rects_bytes = n_rects.saturating_mul(16);
            if 12 + pts_bytes + rects_bytes <= p.len() && n_pts <= 200_000 && n_rects <= 10_000 {
                let mut cur = 12_usize;
                points_out.reserve(n_pts);
                for _ in 0..n_pts {
                    let r = u32::from_be_bytes(p[cur..cur + 4].try_into().unwrap());
                    let c = u32::from_be_bytes(p[cur + 4..cur + 8].try_into().unwrap());
                    points_out.push((r, c));
                    cur += 8;
                }
                rects_out.reserve(n_rects);
                for _ in 0..n_rects {
                    let top = u32::from_be_bytes(p[cur..cur + 4].try_into().unwrap());
                    let left = u32::from_be_bytes(p[cur + 4..cur + 8].try_into().unwrap());
                    let bottom = u32::from_be_bytes(p[cur + 8..cur + 12].try_into().unwrap());
                    let right = u32::from_be_bytes(p[cur + 12..cur + 16].try_into().unwrap());
                    rects_out.push((top, left, bottom, right));
                    cur += 16;
                }
            }
        }
    }
}

/// Removes all `GainMap` (Opcode ID=9) entries from an Adobe DNG OpcodeList blob while preserving
/// all other opcodes (such as `WarpRectilinear` ID=1/4).
/// Returns `None` if no opcodes remain after stripping; `Some(new_bytes)` otherwise.
pub fn strip_gain_maps_from_opcode_list(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 {
        return None;
    }
    let count = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let mut pos = 4_usize;
    let mut kept_entries: Vec<&[u8]> = Vec::new();
    for _ in 0..count.min(64) {
        if pos + 16 > bytes.len() {
            break;
        }
        let oid = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap());
        let psize = u32::from_be_bytes(bytes[pos + 12..pos + 16].try_into().unwrap()) as usize;
        let end = pos + 16 + psize;
        if end > bytes.len() {
            break;
        }
        if oid != 9 {
            kept_entries.push(&bytes[pos..end]);
        }
        pos = end;
    }
    if kept_entries.is_empty() {
        return None;
    }
    let total_len: usize = 4 + kept_entries.iter().map(|s| s.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&(kept_entries.len() as u32).to_be_bytes());
    for entry in kept_entries {
        out.extend_from_slice(entry);
    }
    Some(out)
}

#[inline]
fn rd_u16(b: &[u8], off: usize, le: bool) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(if le {
        u16::from_le_bytes([s[0], s[1]])
    } else {
        u16::from_be_bytes([s[0], s[1]])
    })
}

#[inline]
fn rd_u32(b: &[u8], off: usize, le: bool) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(if le {
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    } else {
        u32::from_be_bytes([s[0], s[1], s[2], s[3]])
    })
}

#[inline]
fn rd_f64(b: &[u8], off: usize, le: bool) -> Option<f64> {
    let s = b.get(off..off + 8)?;
    let arr: [u8; 8] = s.try_into().ok()?;
    Some(if le {
        f64::from_le_bytes(arr)
    } else {
        f64::from_be_bytes(arr)
    })
}

fn read_tag_u32_list(bytes: &[u8], typ: u16, count: usize, val_off: usize, raw_val: [u8; 4], le: bool) -> Vec<u32> {
    let mut out = Vec::new();
    match typ {
        3 => {
            // SHORT
            if count <= 2 {
                for i in 0..count {
                    if let Some(v) = rd_u16(&raw_val, i * 2, le) {
                        out.push(v as u32);
                    }
                }
            } else if val_off + count * 2 <= bytes.len() {
                for i in 0..count.min(16) {
                    if let Some(v) = rd_u16(bytes, val_off + i * 2, le) {
                        out.push(v as u32);
                    }
                }
            }
        }
        4 => {
            // LONG
            if count == 1 {
                out.push(if le {
                    u32::from_le_bytes(raw_val)
                } else {
                    u32::from_be_bytes(raw_val)
                });
            } else if val_off + count * 4 <= bytes.len() {
                for i in 0..count.min(16) {
                    if let Some(v) = rd_u32(bytes, val_off + i * 4, le) {
                        out.push(v);
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn scan_ifd_metadata(bytes: &[u8], ifd_off: usize, le: bool, meta: &mut DngCameraMetadata, sub_ifds: &mut Vec<usize>) -> Option<usize> {
    let n_entries = rd_u16(bytes, ifd_off, le)? as usize;
    let max_entries = n_entries.min(512);
    for i in 0..max_entries {
        let eoff = ifd_off + 2 + i * 12;
        if eoff + 12 > bytes.len() {
            break;
        }
        let tag = rd_u16(bytes, eoff, le).unwrap_or(0);
        let typ = rd_u16(bytes, eoff + 2, le).unwrap_or(0);
        let count = rd_u32(bytes, eoff + 4, le).unwrap_or(0) as usize;
        let raw_val: [u8; 4] = bytes[eoff + 8..eoff + 12].try_into().unwrap();
        let val_off = if le {
            u32::from_le_bytes(raw_val) as usize
        } else {
            u32::from_be_bytes(raw_val) as usize
        };

        match tag {
            0x014A => {
                // SubIFDs
                for off in read_tag_u32_list(bytes, typ, count, val_off, raw_val, le) {
                    if (off as usize) > 8 && (off as usize) < bytes.len() {
                        sub_ifds.push(off as usize);
                    }
                }
            }
            0xC74C if count >= 4 && val_off + count <= bytes.len() => {
                // OpcodeList1
                parse_opcode1_bad_pixels(
                    &bytes[val_off..val_off + count],
                    &mut meta.bad_pixel_constant,
                    &mut meta.bad_pixel_points,
                    &mut meta.bad_pixel_rects,
                );
            }
            0xC74D | 0xC74E if count >= 4 && val_off + count <= bytes.len() => {
                // OpcodeList2 (0xC74D) or OpcodeList3 (0xC74E)
                let parsed = parse_opcode_list_gain_maps(&bytes[val_off..val_off + count]);
                meta.gain_maps.extend(parsed);
            }
            0xC761 if typ == 12 && count >= 2 && count <= 16 && val_off + count * 8 <= bytes.len() => {
                // NoiseProfile: array of 2*N f64 pairs (S_c, O_c)
                if meta.noise_profile.is_empty() {
                    let pairs = count / 2;
                    for p in 0..pairs {
                        if let (Some(s), Some(o)) = (
                            rd_f64(bytes, val_off + (p * 2) * 8, le),
                            rd_f64(bytes, val_off + (p * 2 + 1) * 8, le),
                        ) {
                            if s.is_finite() && o.is_finite() && s >= 0.0 && o >= 0.0 {
                                meta.noise_profile.push((s, o));
                            }
                        }
                    }
                }
            }
            0xC61D if count >= 1 && count <= 8 => {
                // WhiteLevel
                let vals = read_tag_u32_list(bytes, typ, count, val_off, raw_val, le);
                if !vals.is_empty() && meta.white_levels.is_empty() {
                    meta.white_levels = vals.into_iter().map(|v| v as f32).collect();
                }
            }
            0xC68D if count == 4 && meta.active_area.is_none() => {
                // ActiveArea: [top, left, bottom, right]
                let vals = read_tag_u32_list(bytes, typ, count, val_off, raw_val, le);
                if vals.len() == 4 && vals[2] > vals[0] && vals[3] > vals[1] {
                    meta.active_area = Some([vals[0], vals[1], vals[2], vals[3]]);
                }
            }
            _ => {}
        }
    }
    let next_ptr_off = ifd_off + 2 + n_entries * 12;
    rd_u32(bytes, next_ptr_off, le)
        .map(|v| v as usize)
        .filter(|&off| off >= 8 && off < bytes.len())
}

/// Parses `OpcodeList1`, `OpcodeList2`, `OpcodeList3` (`GainMap`), `NoiseProfile`, and `WhiteLevel`
/// from a TIFF/DNG byte buffer (IFD0 + all SubIFDs).
pub fn parse_dng_camera_metadata(bytes: &[u8]) -> DngCameraMetadata {
    let mut meta = DngCameraMetadata::default();
    if bytes.len() < 16 {
        return meta;
    }
    let le = match &bytes[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return meta,
    };
    let magic = rd_u16(bytes, 2, le).unwrap_or(0);
    if magic != 42 {
        return meta;
    }
    let Some(ifd0_off) = rd_u32(bytes, 4, le).map(|v| v as usize) else {
        return meta;
    };
    if ifd0_off < 8 || ifd0_off >= bytes.len() {
        return meta;
    }
    let mut queue = vec![ifd0_off];
    let mut visited: Vec<usize> = Vec::with_capacity(16);
    while let Some(off) = queue.pop() {
        if visited.len() >= 16 || visited.contains(&off) {
            continue;
        }
        visited.push(off);
        let mut sub_ifds = Vec::new();
        if let Some(next_off) = scan_ifd_metadata(bytes, off, le, &mut meta, &mut sub_ifds) {
            if !visited.contains(&next_off) {
                queue.push(next_off);
            }
        }
        for sub in sub_ifds {
            if !visited.contains(&sub) {
                queue.push(sub);
            }
        }
    }
    meta
}

#[inline]
fn median4(mut a: [f32; 4]) -> f32 {
    if a[0] > a[1] { a.swap(0, 1); }
    if a[2] > a[3] { a.swap(2, 3); }
    if a[0] > a[2] { a.swap(0, 2); }
    if a[1] > a[3] { a.swap(1, 3); }
    (a[1] + a[2]) * 0.5
}

#[inline]
fn same_cfa_neighbor_median(raw: &[f32], w: usize, h: usize, y: usize, x: usize) -> f32 {
    let yu = y.saturating_sub(2);
    let yd = (y + 2).min(h - 1);
    let xl = x.saturating_sub(2);
    let xr = (x + 2).min(w - 1);
    median4([
        raw[yu * w + x],
        raw[yd * w + x],
        raw[y * w + xl],
        raw[y * w + xr],
    ])
}

/// Applies Adobe DNG `OpcodeList1` hardware bad-pixel opcodes (`FixBadPixelsList` & `FixBadPixelsConstant`)
/// in-place on a single-channel Bayer `f32` buffer using 4-neighbor same-CFA orthogonal median.
pub fn apply_dng_bad_pixel_opcodes(
    raw: &mut [f32],
    w: usize,
    h: usize,
    meta: &DngCameraMetadata,
) -> usize {
    if w < 5 || h < 5 || raw.len() < w * h || !meta.has_hw_bad_pixel_map() {
        return 0;
    }
    let mut fixed = 0_usize;
    let mut patches: Vec<(usize, f32)> = Vec::new();

    if let Some(c_val) = meta.bad_pixel_constant {
        let c_f = c_val as f32;
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                if raw[row + x] <= c_f {
                    patches.push((row + x, same_cfa_neighbor_median(raw, w, h, y, x)));
                }
            }
        }
    }
    for &(r, c) in &meta.bad_pixel_points {
        let y = r as usize;
        let x = c as usize;
        if y < h && x < w {
            patches.push((y * w + x, same_cfa_neighbor_median(raw, w, h, y, x)));
        }
    }
    for &(top, left, bottom, right) in &meta.bad_pixel_rects {
        let y0 = (top as usize).min(h);
        let y1 = (bottom as usize).min(h);
        let x0 = (left as usize).min(w);
        let x1 = (right as usize).min(w);
        for y in y0..y1 {
            for x in x0..x1 {
                patches.push((y * w + x, same_cfa_neighbor_median(raw, w, h, y, x)));
            }
        }
    }
    for (idx, val) in patches {
        raw[idx] = val;
        fixed += 1;
    }
    fixed
}

/// Computes the noise-estimated soft maximum vignetting gain cap `g_max` from DNG `NoiseProfile`.
/// Strictly used for limiting corner gain amplification at high ISO — NEVER denoises pixels.
///
/// - Low ISO (`sigma_0 <= 0.0015`): `g_max = 4.0` (+2.0 EV)
/// - High ISO (`sigma_0 >= 0.012`): smoothly tapers in log-space down to `2.2` (+1.14 EV)
/// - Missing `NoiseProfile`: conservative default `3.5`
pub fn compute_gain_map_soft_cap(noise_profile: &[(f64, f64)]) -> f32 {
    let mut sum_o = 0.0_f64;
    let mut n = 0_usize;
    for &(_s, o) in noise_profile {
        if o.is_finite() && o > 0.0 {
            sum_o += o;
            n += 1;
        }
    }
    if n == 0 {
        return 3.5;
    }
    let sigma0 = (sum_o / n as f64).sqrt();
    let lo = 0.0015_f64;
    let hi = 0.0120_f64;
    if sigma0 <= lo {
        4.0
    } else if sigma0 >= hi {
        2.2
    } else {
        let t = (sigma0.ln() - lo.ln()) / (hi.ln() - lo.ln());
        (4.0 - t * (4.0 - 2.2)) as f32
    }
}

/// $C^1$-smooth soft-knee gain limiter above `0.85 * g_max` (prevents harsh corner rings).
#[inline]
pub fn soft_cap_gain(g: f32, g_max: f32) -> f32 {
    if g <= 1.0 {
        return g.max(0.05);
    }
    let knee = g_max * 0.85;
    if g <= knee {
        g
    } else {
        let span = (g_max - knee).max(1e-4);
        knee + span * ((g - knee) / span).tanh()
    }
}

/// Evaluates the combined `GainMap` gain for Bayer pixel `(y, x)` (with `plane = 0` for single-channel CFA),
/// accounting for non-zero DNG `ActiveArea (0xC68D)` origin when a GainMap uses ActiveArea-relative coordinates.
#[inline]
fn eval_bayer_pixel_gain_with_aa(gain_maps: &[DngGainMap], active_area: Option<[u32; 4]>, y: usize, x: usize) -> f32 {
    let mut g = 1.0_f32;
    for gm in gain_maps {
        let (ey, ex) = if let Some([at, al, ab, ar]) = active_area {
            let at_u = at as usize;
            let al_u = al as usize;
            let aa_h = ab.saturating_sub(at) as usize;
            let aa_w = ar.saturating_sub(al) as usize;
            if (at_u > 0 || al_u > 0) && gm.bottom <= aa_h && gm.right <= aa_w {
                if y < at_u || x < al_u {
                    continue;
                }
                (y - at_u, x - al_u)
            } else {
                (y, x)
            }
        } else {
            (y, x)
        };
        if gm.matches_pixel(ey, ex, 0) {
            g *= gm.sample_gain(ey, ex, 0);
        }
    }
    g
}

/// Round 191: Precomputed O(1) 2x2 Bayer GainMap lookup table.
/// Eliminates per-pixel 4x loop, modulo checks, and ActiveArea offset recomputation on standard
/// 4-channel Bayer GainMaps (`row_pitch == 2, col_pitch == 2, planes == 1`), falling back cleanly
/// to `eval_bayer_pixel_gain_with_aa` for stacked or non-2x2 GainMap layouts.
struct BayerGainFastLut<'a> {
    fast_slots: Option<[Option<(&'a DngGainMap, usize, usize)>; 4]>,
    gain_maps: &'a [DngGainMap],
    active_area: Option<[u32; 4]>,
}

impl<'a> BayerGainFastLut<'a> {
    fn build(gain_maps: &'a [DngGainMap], active_area: Option<[u32; 4]>) -> Self {
        let mut slots: [Option<(&'a DngGainMap, usize, usize)>; 4] = [None; 4];
        let mut ok = !gain_maps.is_empty();
        for gm in gain_maps {
            if gm.is_identity() {
                continue;
            }
            if gm.row_pitch != 2 || gm.col_pitch != 2 || gm.plane != 0 || gm.planes == 0 {
                ok = false;
                break;
            }
            let (oy, ox) = if let Some([at, al, ab, ar]) = active_area {
                let at_u = at as usize;
                let al_u = al as usize;
                let aa_h = ab.saturating_sub(at) as usize;
                let aa_w = ar.saturating_sub(al) as usize;
                if (at_u > 0 || al_u > 0) && gm.bottom <= aa_h && gm.right <= aa_w {
                    (at_u, al_u)
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };
            let sy = (oy + gm.top) & 1;
            let sx = (ox + gm.left) & 1;
            let idx = sy * 2 + sx;
            if slots[idx].is_some() {
                // Multiple stacked GainMaps on the same Bayer subplane -> use generic evaluator.
                ok = false;
                break;
            }
            slots[idx] = Some((gm, oy, ox));
        }
        Self {
            fast_slots: if ok { Some(slots) } else { None },
            gain_maps,
            active_area,
        }
    }

    #[inline(always)]
    fn eval(&self, y: usize, x: usize) -> f32 {
        if let Some(ref slots) = self.fast_slots {
            let idx = (y & 1) * 2 + (x & 1);
            if let Some((gm, oy, ox)) = slots[idx] {
                if y >= oy && x >= ox {
                    let ey = y - oy;
                    let ex = x - ox;
                    if ey >= gm.top && ey < gm.bottom && ex >= gm.left && ex < gm.right {
                        return gm.sample_gain(ey, ex, 0);
                    }
                }
            }
            1.0
        } else {
            eval_bayer_pixel_gain_with_aa(self.gain_maps, self.active_area, y, x)
        }
    }
}

/// Evaluates the noise-capped combined `GainMap` gain for Bayer pixel `(y, x)`.
#[inline]
pub fn eval_bayer_pixel_gain_capped(meta: &DngCameraMetadata, y: usize, x: usize, g_max: f32) -> f32 {
    if !meta.has_active_gain_maps() {
        return 1.0;
    }
    let raw_g = eval_bayer_pixel_gain_with_aa(&meta.gain_maps, meta.active_area, y, x);
    soft_cap_gain(raw_g, g_max)
}

/// Round 190: Applies DNG `GainMap` once on a normalized linear HDR `f32` Bayer buffer
/// (`0.0 = black`, `1.0 = ref_white`, `> 1.0 = HDR highlight headroom up to true_clip_ceil`).
///
/// Unlike pre-merge `u16` application, post-merge Float32 application has full 24+ EV headroom
/// (zero u16 clipping), guarantees identical domain across Frame 0 `.dng` and `.pmraw` sidecars
/// regardless of Lucky Reference selection, and runs only once per burst.
///
/// Returns `(applied, max_raw_gain, soft_cap_limit)`.
pub fn apply_bayer_gain_maps_linear_hdr(
    raw: &mut [f32],
    w: usize,
    h: usize,
    meta: &DngCameraMetadata,
    true_clip_ceil: f32,
) -> (bool, f32, f32) {
    if w < 2 || h < 2 || raw.len() < w * h || !meta.has_active_gain_maps() {
        return (false, 1.0, 1.0);
    }
    let g_max = compute_gain_map_soft_cap(&meta.noise_profile);
    let max_raw = meta.max_raw_gain();
    let lut = BayerGainFastLut::build(&meta.gain_maps, meta.active_area);
    let clip_ceil = true_clip_ceil.max(1.0);

    raw.par_chunks_mut(w)
        .enumerate()
        .take(h)
        .for_each(|(y, row)| {
            let cy = y & !1;
            let cy1 = (cy + 1).min(h - 1);
            for x in 0..w {
                let v = row[x];
                if !v.is_finite() || v <= 0.0 {
                    continue;
                }
                let raw_g = lut.eval(y, x);
                let mut g = soft_cap_gain(raw_g, g_max);

                // Near true HDR saturation ceiling, blend toward local 2x2 min channel gain
                // to prevent unequal channel boost from tinting clipped highlights.
                let norm = v / clip_ceil;
                if norm > 0.94 {
                    let cx = x & !1;
                    let cx1 = (cx + 1).min(w - 1);
                    let g00 = soft_cap_gain(lut.eval(cy, cx), g_max);
                    let g01 = soft_cap_gain(lut.eval(cy, cx1), g_max);
                    let g10 = soft_cap_gain(lut.eval(cy1, cx), g_max);
                    let g11 = soft_cap_gain(lut.eval(cy1, cx1), g_max);
                    let g_min = g00.min(g01).min(g10).min(g11);
                    let t = ((norm - 0.94) / 0.05).clamp(0.0, 1.0);
                    g = g * (1.0 - t) + g_min * t;
                }
                row[x] = (v * g).min(clip_ceil);
            }
        });
    (true, max_raw, g_max)
}

/// Applies DNG `GainMap` (OpcodeList2/3) in-place on a linear single-channel Bayer `f32` buffer
/// (subtracting black level, multiplying by noise-limited gain, adding black level back).
///
/// Includes clipped-highlight protection: near white level (`>= 0.985`), blends per-channel gain
/// toward the minimum of the local 2x2 Bayer cell's 4 channel gains to prevent corner magenta/green
/// highlight fringes on saturated regions.
pub fn apply_bayer_gain_maps(
    raw: &mut [f32],
    w: usize,
    h: usize,
    black: [f32; 4],
    white: [f32; 4],
    meta: &DngCameraMetadata,
) -> bool {
    if w < 2 || h < 2 || raw.len() < w * h || !meta.has_active_gain_maps() {
        return false;
    }
    let g_max = compute_gain_map_soft_cap(&meta.noise_profile);
    let lut = BayerGainFastLut::build(&meta.gain_maps, meta.active_area);

    raw.par_chunks_mut(w)
        .enumerate()
        .take(h)
        .for_each(|(y, row)| {
            let cy = y & !1;
            let cy1 = (cy + 1).min(h - 1);
            for x in 0..w {
                let cfa_idx = (y & 1) * 2 + (x & 1);
                let blk = black[cfa_idx];
                let wht = white[cfa_idx];
                let dyn_r = (wht - blk).max(1.0);
                let v = row[x] - blk;
                if v <= 0.0 {
                    continue;
                }
                let raw_g = lut.eval(y, x);
                let mut g = soft_cap_gain(raw_g, g_max);

                // Clipped-highlight protection near white level: blend toward min channel gain
                // in the local 2x2 Bayer cell to avoid unequal boost on saturated highlights.
                let norm = v / dyn_r;
                if norm > 0.96 {
                    let cx = x & !1;
                    let cx1 = (cx + 1).min(w - 1);
                    let g00 = soft_cap_gain(lut.eval(cy, cx), g_max);
                    let g01 = soft_cap_gain(lut.eval(cy, cx1), g_max);
                    let g10 = soft_cap_gain(lut.eval(cy1, cx), g_max);
                    let g11 = soft_cap_gain(lut.eval(cy1, cx1), g_max);
                    let g_min = g00.min(g01).min(g10).min(g11);
                    let t = ((norm - 0.96) / 0.03).clamp(0.0, 1.0);
                    g = g * (1.0 - t) + g_min * t;
                }
                row[x] = blk + v * g;
            }
        });
    true
}

/// Applies DNG `GainMap` in-place on a `u16` Bayer buffer (used for `CompactRawData::U16` in `hdr_merge`),
/// clamping to `white` to avoid u16 wrap while preserving linear corner lift.
pub fn apply_bayer_gain_maps_u16(
    raw: &mut [u16],
    w: usize,
    h: usize,
    black: [f32; 4],
    white: [f32; 4],
    meta: &DngCameraMetadata,
) -> bool {
    if w < 2 || h < 2 || raw.len() < w * h || !meta.has_active_gain_maps() {
        return false;
    }
    let g_max = compute_gain_map_soft_cap(&meta.noise_profile);
    let lut = BayerGainFastLut::build(&meta.gain_maps, meta.active_area);

    raw.par_chunks_mut(w)
        .enumerate()
        .take(h)
        .for_each(|(y, row)| {
            let cy = y & !1;
            let cy1 = (cy + 1).min(h - 1);
            for x in 0..w {
                let cfa_idx = (y & 1) * 2 + (x & 1);
                let blk = black[cfa_idx];
                let wht = white[cfa_idx];
                let dyn_r = (wht - blk).max(1.0);
                let v = row[x] as f32 - blk;
                if v <= 0.0 {
                    continue;
                }
                let raw_g = lut.eval(y, x);
                let mut g = soft_cap_gain(raw_g, g_max);
                let norm = v / dyn_r;
                if norm > 0.96 {
                    let cx = x & !1;
                    let cx1 = (cx + 1).min(w - 1);
                    let g00 = soft_cap_gain(lut.eval(cy, cx), g_max);
                    let g01 = soft_cap_gain(lut.eval(cy, cx1), g_max);
                    let g10 = soft_cap_gain(lut.eval(cy1, cx), g_max);
                    let g11 = soft_cap_gain(lut.eval(cy1, cx1), g_max);
                    let g_min = g00.min(g01).min(g10).min(g11);
                    let t = ((norm - 0.96) / 0.03).clamp(0.0, 1.0);
                    g = g * (1.0 - t) + g_min * t;
                }
                let out = (blk + v * g).clamp(0.0, wht.min(65535.0));
                row[x] = out.round() as u16;
            }
        });
    true
}


/// Lightweight file-backed parser for `DngCameraMetadata` that seeks directly to IFD0 and SubIFDs
/// without reading multi-megabyte raw pixel strips into RAM.
pub fn parse_dng_camera_metadata_from_path(path: &std::path::Path) -> DngCameraMetadata {
    use std::io::{Read, Seek, SeekFrom};
    let mut meta = DngCameraMetadata::default();
    let Ok(mut f) = std::fs::File::open(path) else {
        return meta;
    };
    let Ok(file_len) = f.metadata().map(|m| m.len()) else {
        return meta;
    };
    if file_len < 16 {
        return meta;
    }
    let mut hdr = [0u8; 8];
    if f.read_exact(&mut hdr).is_err() {
        return meta;
    }
    let le = match &hdr[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return meta,
    };
    let magic = if le {
        u16::from_le_bytes([hdr[2], hdr[3]])
    } else {
        u16::from_be_bytes([hdr[2], hdr[3]])
    };
    if magic != 42 {
        return meta;
    }
    let ifd0_off = if le {
        u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64
    } else {
        u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64
    };
    if ifd0_off < 8 || ifd0_off >= file_len {
        return meta;
    }

    let read_exact_at = |file: &mut std::fs::File, off: u64, len: usize| -> Option<Vec<u8>> {
        if len == 0 || len > 16 * 1024 * 1024 || off.checked_add(len as u64)? > file_len {
            return None;
        }
        file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf).ok()?;
        Some(buf)
    };

    let mut queue = vec![ifd0_off];
    let mut visited: Vec<u64> = Vec::with_capacity(16);
    while let Some(ifd_off) = queue.pop() {
        if visited.len() >= 16 || visited.contains(&ifd_off) || ifd_off + 2 > file_len {
            continue;
        }
        visited.push(ifd_off);
        let Some(cnt_b) = read_exact_at(&mut f, ifd_off, 2) else {
            continue;
        };
        let count = (if le {
            u16::from_le_bytes([cnt_b[0], cnt_b[1]])
        } else {
            u16::from_be_bytes([cnt_b[0], cnt_b[1]])
        }) as usize;
        if count == 0 || count > 512 {
            continue;
        }
        let Some(entries_b) = read_exact_at(&mut f, ifd_off + 2, count * 12) else {
            continue;
        };
        for i in 0..count {
            let e = &entries_b[i * 12..(i + 1) * 12];
            let tag = rd_u16(e, 0, le).unwrap_or(0);
            let typ = rd_u16(e, 2, le).unwrap_or(0);
            let cnt = rd_u32(e, 4, le).unwrap_or(0) as usize;
            let val_off = rd_u32(e, 8, le).unwrap_or(0) as u64;
            let raw_val = &e[8..12];
            match tag {
                0x014A if cnt >= 1 && cnt <= 16 => {
                    if cnt == 1 {
                        if val_off >= 8 && val_off < file_len {
                            queue.push(val_off);
                        }
                    } else if let Some(b) = read_exact_at(&mut f, val_off, cnt * 4) {
                        for k in 0..cnt {
                            if let Some(sub) = rd_u32(&b, k * 4, le) {
                                let su = sub as u64;
                                if su >= 8 && su < file_len {
                                    queue.push(su);
                                }
                            }
                        }
                    }
                }
                0xC74C if cnt >= 4 => {
                    if let Some(blob) = read_exact_at(&mut f, val_off, cnt) {
                        parse_opcode1_bad_pixels(
                            &blob,
                            &mut meta.bad_pixel_constant,
                            &mut meta.bad_pixel_points,
                            &mut meta.bad_pixel_rects,
                        );
                    }
                }
                0xC74D | 0xC74E if cnt >= 4 => {
                    if let Some(blob) = read_exact_at(&mut f, val_off, cnt) {
                        let maps = parse_opcode_list_gain_maps(&blob);
                        meta.gain_maps.extend(maps);
                    }
                }
                0xC761 if typ == 12 && cnt >= 2 && cnt <= 16 && cnt % 2 == 0 => {
                    if let Some(blob) = read_exact_at(&mut f, val_off, cnt * 8) {
                        let mut parsed = Vec::with_capacity(cnt / 2);
                        for ch in 0..(cnt / 2) {
                            if let (Some(s), Some(o)) = (
                                rd_f64(&blob, (ch * 2) * 8, le),
                                rd_f64(&blob, (ch * 2 + 1) * 8, le),
                            ) {
                                if s.is_finite() && o.is_finite() && s >= 0.0 && o >= 0.0 {
                                    parsed.push((s, o));
                                }
                            }
                        }
                        if !parsed.is_empty() && meta.noise_profile.is_empty() {
                            meta.noise_profile = parsed;
                        }
                    }
                }
                0xC61D if cnt >= 1 && cnt <= 8 => {
                    if meta.white_levels.is_empty() {
                        let vals: Vec<f32> = match typ {
                            3 => {
                                if cnt <= 2 {
                                    (0..cnt)
                                        .filter_map(|k| rd_u16(raw_val, k * 2, le).map(|v| v as f32))
                                        .collect()
                                } else if let Some(b) = read_exact_at(&mut f, val_off, cnt * 2) {
                                    (0..cnt)
                                        .filter_map(|k| rd_u16(&b, k * 2, le).map(|v| v as f32))
                                        .collect()
                                } else {
                                    Vec::new()
                                }
                            }
                            4 => {
                                if cnt == 1 {
                                    vec![val_off as f32]
                                } else if let Some(b) = read_exact_at(&mut f, val_off, cnt * 4) {
                                    (0..cnt)
                                        .filter_map(|k| rd_u32(&b, k * 4, le).map(|v| v as f32))
                                        .collect()
                                } else {
                                    Vec::new()
                                }
                            }
                            _ => Vec::new(),
                        };
                        if !vals.is_empty() {
                            meta.white_levels = vals;
                        }
                    }
                }
                0xC68D if cnt == 4 && meta.active_area.is_none() => {
                    let aa_vals: Vec<u32> = match typ {
                        3 => read_exact_at(&mut f, val_off, 8)
                            .map(|b| (0..4).filter_map(|k| rd_u16(&b, k * 2, le).map(|v| v as u32)).collect())
                            .unwrap_or_default(),
                        4 => read_exact_at(&mut f, val_off, 16)
                            .map(|b| (0..4).filter_map(|k| rd_u32(&b, k * 4, le)).collect())
                            .unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    if aa_vals.len() == 4 && aa_vals[2] > aa_vals[0] && aa_vals[3] > aa_vals[1] {
                        meta.active_area = Some([aa_vals[0], aa_vals[1], aa_vals[2], aa_vals[3]]);
                    }
                }
                _ => {}
            }
        }
        // Follow next_ifd_off chain (e.g., IFD0 -> IFD1)
        let next_ptr_off = ifd_off + 2 + (count as u64) * 12;
        if let Some(nb) = read_exact_at(&mut f, next_ptr_off, 4) {
            if let Some(next_off) = rd_u32(&nb, 0, le) {
                let nu = next_off as u64;
                if nu >= 8 && nu < file_len && !visited.contains(&nu) {
                    queue.push(nu);
                }
            }
        }
    }
    meta
}

/// Applies Adobe DNG `OpcodeList1` hardware bad-pixel opcodes in-place on a `u16` Bayer buffer.
pub fn apply_dng_bad_pixel_opcodes_u16(
    raw: &mut [u16],
    w: usize,
    h: usize,
    meta: &DngCameraMetadata,
) -> usize {
    if w < 5 || h < 5 || raw.len() < w * h || !meta.has_hw_bad_pixel_map() {
        return 0;
    }
    let median_u16 = |y: usize, x: usize, buf: &[u16]| -> u16 {
        let yu = y.saturating_sub(2);
        let yd = (y + 2).min(h - 1);
        let xl = x.saturating_sub(2);
        let xr = (x + 2).min(w - 1);
        median4([
            buf[yu * w + x] as f32,
            buf[yd * w + x] as f32,
            buf[y * w + xl] as f32,
            buf[y * w + xr] as f32,
        ])
        .round()
        .clamp(0.0, 65535.0) as u16
    };
    let mut patches: Vec<(usize, u16)> = Vec::new();
    if let Some(c_val) = meta.bad_pixel_constant {
        let c_u = c_val.min(65535) as u16;
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                if raw[row + x] <= c_u {
                    patches.push((row + x, median_u16(y, x, raw)));
                }
            }
        }
    }
    for &(r, c) in &meta.bad_pixel_points {
        let y = r as usize;
        let x = c as usize;
        if y < h && x < w {
            patches.push((y * w + x, median_u16(y, x, raw)));
        }
    }
    for &(top, left, bottom, right) in &meta.bad_pixel_rects {
        let y0 = (top as usize).min(h);
        let y1 = (bottom as usize).min(h);
        let x0 = (left as usize).min(w);
        let x1 = (right as usize).min(w);
        for y in y0..y1 {
            for x in x0..x1 {
                patches.push((y * w + x, median_u16(y, x, raw)));
            }
        }
    }
    let fixed = patches.len();
    for (idx, val) in patches {
        raw[idx] = val;
    }
    fixed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_gain_map_opcode_blob(top: u32, left: u32, bottom: u32, right: u32, row_pitch: u32, col_pitch: u32, gains: &[f32]) -> Vec<u8> {
        // 2x2 grid GainMap
        let mut p = Vec::new();
        p.extend_from_slice(&top.to_be_bytes());
        p.extend_from_slice(&left.to_be_bytes());
        p.extend_from_slice(&bottom.to_be_bytes());
        p.extend_from_slice(&right.to_be_bytes());
        p.extend_from_slice(&0u32.to_be_bytes()); // plane
        p.extend_from_slice(&1u32.to_be_bytes()); // planes
        p.extend_from_slice(&row_pitch.to_be_bytes());
        p.extend_from_slice(&col_pitch.to_be_bytes());
        p.extend_from_slice(&2u32.to_be_bytes()); // points_v
        p.extend_from_slice(&2u32.to_be_bytes()); // points_h
        p.extend_from_slice(&1.0f64.to_be_bytes()); // spacing_v
        p.extend_from_slice(&1.0f64.to_be_bytes()); // spacing_h
        p.extend_from_slice(&0.0f64.to_be_bytes()); // origin_v
        p.extend_from_slice(&0.0f64.to_be_bytes()); // origin_h
        p.extend_from_slice(&1u32.to_be_bytes()); // map_planes
        for &g in gains {
            p.extend_from_slice(&g.to_be_bytes());
        }
        let mut out = Vec::new();
        out.extend_from_slice(&1u32.to_be_bytes()); // opcode count
        out.extend_from_slice(&9u32.to_be_bytes()); // GainMap ID
        out.extend_from_slice(&0x01030000u32.to_be_bytes()); // DNG 1.3
        out.extend_from_slice(&0u32.to_be_bytes()); // flags
        out.extend_from_slice(&(p.len() as u32).to_be_bytes());
        out.extend_from_slice(&p);
        out
    }

    #[test]
    fn round189_gain_map_noise_cap_and_highlight_protection() {
        // Low ISO -> soft cap 4.0; High ISO -> soft cap 2.2
        let low_iso_cap = compute_gain_map_soft_cap(&[(1e-5, 1e-6), (1e-5, 1e-6), (1e-5, 1e-6)]);
        let high_iso_cap = compute_gain_map_soft_cap(&[(1e-3, 4e-4), (1e-3, 4e-4), (1e-3, 4e-4)]);
        assert!((low_iso_cap - 4.0).abs() < 1e-4, "low ISO cap={low_iso_cap}");
        assert!((high_iso_cap - 2.2).abs() < 1e-4, "high ISO cap={high_iso_cap}");
        assert!(soft_cap_gain(6.0, high_iso_cap) <= high_iso_cap + 1e-5);
        assert!((soft_cap_gain(1.5, low_iso_cap) - 1.5).abs() < 1e-5);

        // Verify Bayer 4-channel gain map lifts dark corners while keeping center unchanged
        let gm_r = parse_opcode_list_gain_maps(&build_gain_map_opcode_blob(0, 0, 8, 8, 2, 2, &[2.0, 2.0, 2.0, 2.0]));
        let gm_b = parse_opcode_list_gain_maps(&build_gain_map_opcode_blob(1, 1, 8, 8, 2, 2, &[3.0, 3.0, 3.0, 3.0]));
        let mut meta = DngCameraMetadata::default();
        meta.gain_maps.extend(gm_r);
        meta.gain_maps.extend(gm_b);
        meta.noise_profile = vec![(1e-5, 1e-6); 3];

        let mut raw = vec![1064.0_f32; 64]; // black=64, signal=1000, white=4095
        assert!(apply_bayer_gain_maps(&mut raw, 8, 8, [64.0; 4], [4095.0; 4], &meta));
        // R at (0,0) gets 2.0x -> 64 + 2000 = 2064; B at (1,1) gets 3.0x -> 64 + 3000 = 3064; G at (0,1) stays 1064
        assert!((raw[0] - 2064.0).abs() < 1.0, "R={}", raw[0]);
        assert!((raw[1] - 1064.0).abs() < 1.0, "G={}", raw[1]);
        assert!((raw[9] - 3064.0).abs() < 1.0, "B={}", raw[9]);

        // Clipped highlight near white level blends toward min channel gain (1.0) to avoid magenta fringe
        let mut raw_hi = vec![4090.0_f32; 64];
        apply_bayer_gain_maps(&mut raw_hi, 8, 8, [64.0; 4], [4095.0; 4], &meta);
        assert!((raw_hi[9] - 4090.0).abs() < 10.0, "clipped B should stay near 1.0x min gain, got {}", raw_hi[9]);
    }

    #[test]
    fn round189_opcode1_bad_pixel_repair_and_strip_gain_maps() {
        // Build FixBadPixelsList (ID=5) targeting point (4, 4)
        let mut p = Vec::new();
        p.extend_from_slice(&0u32.to_be_bytes()); // bayerPhase
        p.extend_from_slice(&1u32.to_be_bytes()); // 1 bad point
        p.extend_from_slice(&0u32.to_be_bytes()); // 0 bad rects
        p.extend_from_slice(&4u32.to_be_bytes()); // row=4
        p.extend_from_slice(&4u32.to_be_bytes()); // col=4
        let mut op1 = Vec::new();
        op1.extend_from_slice(&1u32.to_be_bytes());
        op1.extend_from_slice(&5u32.to_be_bytes());
        op1.extend_from_slice(&0x01030000u32.to_be_bytes());
        op1.extend_from_slice(&0u32.to_be_bytes());
        op1.extend_from_slice(&(p.len() as u32).to_be_bytes());
        op1.extend_from_slice(&p);

        let mut meta = DngCameraMetadata::default();
        parse_opcode1_bad_pixels(&op1, &mut meta.bad_pixel_constant, &mut meta.bad_pixel_points, &mut meta.bad_pixel_rects);
        assert_eq!(meta.bad_pixel_points, vec![(4, 4)]);

        let mut raw = vec![500.0_f32; 9 * 9];
        raw[4 * 9 + 4] = 4095.0; // hot pixel at (4,4)
        let fixed = apply_dng_bad_pixel_opcodes(&mut raw, 9, 9, &meta);
        assert_eq!(fixed, 1);
        assert!((raw[4 * 9 + 4] - 500.0).abs() < 1e-3);

        // Verify strip_gain_maps_from_opcode_list removes GainMap (ID=9) and keeps WarpRectilinear (ID=1)
        let gm_blob = build_gain_map_opcode_blob(0, 0, 8, 8, 2, 2, &[1.5, 1.5, 1.5, 1.5]);
        let mut combined = Vec::new();
        combined.extend_from_slice(&2u32.to_be_bytes());
        combined.extend_from_slice(&gm_blob[4..]); // GainMap
        // Append dummy WarpRectilinear (ID=1, param size=4)
        combined.extend_from_slice(&1u32.to_be_bytes());
        combined.extend_from_slice(&0x01030000u32.to_be_bytes());
        combined.extend_from_slice(&0u32.to_be_bytes());
        combined.extend_from_slice(&4u32.to_be_bytes());
        combined.extend_from_slice(&[1, 2, 3, 4]);

        let stripped = strip_gain_maps_from_opcode_list(&combined).expect("should keep WarpRectilinear");
        assert_eq!(u32::from_be_bytes(stripped[0..4].try_into().unwrap()), 1);
        assert_eq!(u32::from_be_bytes(stripped[4..8].try_into().unwrap()), 1); // WarpRectilinear ID
        assert!(parse_opcode_list_gain_maps(&stripped).is_empty());
    }

    #[test]
    fn round189_hot_pixel_hints_and_noise_profile_zero_denoise() {
        // 1) Verify NoiseProfile read-noise floor raises threshold so normal high-ISO read noise
        //    is NOT smoothed/denoised by hot-pixel suppression.
        let w = 16;
        let h = 16;
        let mut raw = vec![100.0_f32; w * h];
        // A mild 2.2% spike (~90 DN on 4095 range): at low ISO (no NoiseProfile) it triggers,
        // but with high-ISO NoiseProfile (sigma_0 = 0.01 -> 5.5*sigma = 5.5%) it must NOT be touched.
        raw[8 * w + 8] = 190.0;
        let mut raw_hi_iso = raw.clone();
        let fixed_hi = crate::decode::suppress_bayer_hot_pixels_with_hints(
            &mut raw_hi_iso,
            w,
            h,
            0,
            0,
            w,
            h,
            0.0,
            4095.0,
            f32::INFINITY,
            false,
            Some(0.01),
        );
        assert_eq!(fixed_hi, 0, "high-ISO read noise spike must NOT be denoised/suppressed");
        assert!((raw_hi_iso[8 * w + 8] - 190.0).abs() < 1e-4);

        // 2) With hardware bad-pixel map present, ratio threshold relaxes from 1.65 to 2.20
        //    so a 1.9x sharp detail spike is preserved instead of falsely killed.
        let mut raw_detail = vec![20.0_f32; w * h];
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                raw_detail[y * w + x] = 100.0;
            }
        }
        raw_detail[8 * w + 8] = 230.0; // 2.3x same-CFA neighbors (100 -> 230)
        let mut raw_no_hw = raw_detail.clone();
        let fixed_with_hw = crate::decode::suppress_bayer_hot_pixels_with_hints(
            &mut raw_detail,
            w,
            h,
            0,
            0,
            w,
            h,
            0.0,
            4095.0,
            f32::INFINITY,
            true,
            None,
        );
        let fixed_no_hw = crate::decode::suppress_bayer_hot_pixels_with_hints(
            &mut raw_no_hw,
            w,
            h,
            0,
            0,
            w,
            h,
            0.0,
            4095.0,
            f32::INFINITY,
            false,
            None,
        );
        assert_eq!(fixed_with_hw, 0, "hardware bad-pixel map should relax heuristic and preserve 2.0x detail");
        assert_eq!(fixed_no_hw, 1, "without hardware map, fallback heuristic still catches 2.0x spike");
    }

    #[test]
    fn round190_linear_hdr_gain_map_preserves_headroom_and_active_area() {
        let w = 16;
        let h = 16;
        // GainMap in ActiveArea-relative coords (4x4 origin at (2, 2), size 12x12)
        // Corner gain = 3.0x, center gain = 1.0x
        let gains = vec![
            3.0, 2.0, 3.0,
            2.0, 1.0, 2.0,
            3.0, 2.0, 3.0,
        ];
        let mut gm = DngGainMap {
            top: 0,
            left: 0,
            bottom: 12,
            right: 12,
            plane: 0,
            planes: 1,
            row_pitch: 1,
            col_pitch: 1,
            points_v: 3,
            points_h: 3,
            spacing_v: 0.5,
            spacing_h: 0.5,
            origin_v: 0.0,
            origin_h: 0.0,
            map_planes: 1,
            gains,
        };
        let mut meta = DngCameraMetadata {
            gain_maps: vec![gm.clone()],
            noise_profile: vec![(1e-4, 1e-6); 4], // low noise -> cap ~ 4.0
            active_area: Some([2, 2, 14, 14]),
            ..Default::default()
        };
        // Linear HDR buffer: midtones (0.2) + HDR highlight (> 1.0, e.g. 2.0 with clip_ceil = 8.0)
        let mut buf = vec![0.2_f32; w * h];
        // Put an HDR highlight at active-area top-left (y=2, x=2)
        buf[2 * w + 2] = 2.0;
        let (applied, max_raw, cap) = apply_bayer_gain_maps_linear_hdr(&mut buf, w, h, &meta, 8.0);
        assert!(applied);
        assert!((max_raw - 3.0).abs() < 1e-3);
        assert!(cap >= 3.0);
        // Active-area top-left (y=2, x=2) had 2.0 * ~3.0 -> ~6.0 (NOT clipped at 1.0!)
        assert!(buf[2 * w + 2] > 5.0 && buf[2 * w + 2] <= 8.0, "HDR headroom preserved: {}", buf[2 * w + 2]);
        // Active-area center (y=8, x=8) had 0.2 * 1.0 -> ~0.2
        assert!((buf[8 * w + 8] - 0.2).abs() < 0.03, "center stays ~0.2: {}", buf[8 * w + 8]);
        // Active-area corner (y=2, x=13) lifted significantly above center
        assert!(buf[2 * w + 13] > 0.45, "corner lifted: {}", buf[2 * w + 13]);

        // High-noise profile soft-caps gain without blurring/denoising
        gm.gains = vec![4.0; 9];
        meta.gain_maps = vec![gm];
        meta.active_area = None;
        meta.noise_profile = vec![(0.05, 0.01); 4]; // high read noise -> soft cap <= 1.85
        let mut buf2 = vec![0.2_f32; w * h];
        let (applied2, _, cap2) = apply_bayer_gain_maps_linear_hdr(&mut buf2, w, h, &meta, 4.0);
        assert!(applied2);
        assert!(cap2 <= 2.25 && cap2 < cap, "high noise must cap gain: {cap2} vs {cap}");
        assert!(buf2[0] < 0.2 * 2.25, "pixel gain must respect soft cap: {}", buf2[0]);
    }

    #[test]
    fn round191_fast_bayer_gain_lut_matches_generic_bit_for_bit() {
        let mut maps = Vec::new();
        for (idx, (t, l)) in [(0usize, 0usize), (0, 1), (1, 0), (1, 1)].iter().enumerate() {
            let base = 1.2 + idx as f32 * 0.25;
            maps.push(DngGainMap {
                top: *t,
                left: *l,
                bottom: 12,
                right: 12,
                plane: 0,
                planes: 1,
                row_pitch: 2,
                col_pitch: 2,
                points_v: 3,
                points_h: 3,
                spacing_v: 0.5,
                spacing_h: 0.5,
                origin_v: 0.0,
                origin_h: 0.0,
                map_planes: 1,
                gains: vec![
                    base + 0.8, base + 0.3, base + 0.8,
                    base + 0.3, 1.0,        base + 0.3,
                    base + 0.8, base + 0.3, base + 0.8,
                ],
            });
        }
        let aa = Some([2u32, 2, 14, 14]);
        let lut = BayerGainFastLut::build(&maps, aa);
        assert!(lut.fast_slots.is_some(), "standard 4-map Bayer layout must use O(1) fast table");
        for y in 0..16 {
            for x in 0..16 {
                let fast = lut.eval(y, x);
                let generic = eval_bayer_pixel_gain_with_aa(&maps, aa, y, x);
                assert!((fast - generic).abs() < 1e-6, "mismatch at ({y},{x}): fast={fast} generic={generic}");
            }
        }
    }
}

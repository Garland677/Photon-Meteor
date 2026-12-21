use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::curve::{bake_curve_lut, ExtrapolationMode};
use crate::decode::{decode_image_file, resize_linear_bilinear_pub, DecodedImage};
use crate::schema::{Curve1D, OutputColorSpace};
use crate::CoreError;

const CURVE_X_MIN: f32 = -6.0;
const CURVE_X_MAX: f32 = 6.0;
const CURVE_LUT_SAMPLES: usize = 1024;
const MID_GREY: f32 = 0.184;

const PM_DOUBLE_EXPOSURE_MAKE: &str = "Photon Meteor";
const PM_DOUBLE_EXPOSURE_MODEL: &str = "Double Exposure";

fn default_scale() -> f32 {
    1.0
}

fn default_feather() -> f32 {
    0.06
}

fn default_dynamic_range_stops() -> f32 {
    12.0
}

/// Parameters controlling Double Exposure energy curve blending, secondary placement, and preview latitude.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoubleExposureParams {
    #[serde(default = "Curve1D::linear_exposure_identity")]
    pub curve_a: Curve1D,
    #[serde(default = "Curve1D::linear_exposure_identity")]
    pub curve_b: Curve1D,
    /// Horizontal offset of Secondary relative to Primary center, in Primary width units.
    /// Clamped to [-1.0, 1.0] (within 2x Primary canvas bounds).
    #[serde(default)]
    pub offset_x: f32,
    /// Vertical offset of Secondary relative to Primary center, in Primary height units.
    /// Clamped to [-1.0, 1.0] (within 2x Primary canvas bounds).
    #[serde(default)]
    pub offset_y: f32,
    /// Uniform scale of Secondary relative to fit-inside-Primary size.
    /// Clamped to [0.1, 2.0] (up to 2x Primary canvas range).
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// Soft edge feathering range on Secondary borders, in [0.0, 0.5] (default 0.06).
    #[serde(default = "default_feather")]
    pub feather: f32,
    /// Horizontal mirror flip of Secondary image.
    #[serde(default)]
    pub flip_x: bool,
    /// Clockwise rotation of Secondary image in degrees, in [-180.0, 180.0].
    #[serde(default)]
    pub rotation_deg: f32,
    /// Projection-tab latitude (dynamic range stops) for preview tone mapping (NO lightplate applied).
    #[serde(default = "default_dynamic_range_stops")]
    pub dynamic_range_stops: f32,
    /// Primary image Projection-tab 90-degree clockwise quarter turns (0..3).
    #[serde(default)]
    pub primary_quarter_turns: i32,
    /// Secondary image Projection-tab 90-degree clockwise quarter turns (0..3).
    #[serde(default)]
    pub secondary_quarter_turns: i32,
}

impl Default for DoubleExposureParams {
    fn default() -> Self {
        Self {
            curve_a: Curve1D::linear_exposure_identity(),
            curve_b: Curve1D::linear_exposure_identity(),
            offset_x: 0.0,
            offset_y: 0.0,
            scale: default_scale(),
            feather: default_feather(),
            flip_x: false,
            rotation_deg: 0.0,
            dynamic_range_stops: default_dynamic_range_stops(),
            primary_quarter_turns: 0,
            secondary_quarter_turns: 0,
        }
    }
}

impl DoubleExposureParams {
    pub fn sanitized(&self) -> Self {
        Self {
            curve_a: self.curve_a.clone(),
            curve_b: self.curve_b.clone(),
            offset_x: if self.offset_x.is_finite() {
                self.offset_x.clamp(-1.0, 1.0)
            } else {
                0.0
            },
            offset_y: if self.offset_y.is_finite() {
                self.offset_y.clamp(-1.0, 1.0)
            } else {
                0.0
            },
            scale: if self.scale.is_finite() {
                self.scale.clamp(0.1, 2.0)
            } else {
                1.0
            },
            feather: if self.feather.is_finite() {
                self.feather.clamp(0.0, 0.5)
            } else {
                default_feather()
            },
            flip_x: self.flip_x,
            rotation_deg: if self.rotation_deg.is_finite() {
                self.rotation_deg.clamp(-180.0, 180.0)
            } else {
                0.0
            },
            dynamic_range_stops: if self.dynamic_range_stops.is_finite() {
                self.dynamic_range_stops.clamp(3.0, 32.0)
            } else {
                default_dynamic_range_stops()
            },
            primary_quarter_turns: self.primary_quarter_turns.rem_euclid(4),
            secondary_quarter_turns: self.secondary_quarter_turns.rem_euclid(4),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoubleExposureMergeReport {
    pub ok: bool,
    pub width: u32,
    pub height: u32,
    pub baseline_exposure_ev: f32,
    pub peak_linear: f32,
    pub output_path: String,
}

/// Rotates a linear Rec.2020 buffer clockwise by `quarter_turns` (matching `ideal_sensor.wgsl`).
pub fn rotate_rec2020_quarter_turns(
    pixels: &[[f32; 3]],
    w: u32,
    h: u32,
    quarter_turns: i32,
) -> (u32, u32, Vec<[f32; 3]>) {
    let q = quarter_turns.rem_euclid(4);
    if q == 0 || w == 0 || h == 0 {
        return (w, h, pixels.to_vec());
    }
    let uw = w as usize;
    let uh = h as usize;
    match q {
        1 => {
            // 90 deg CW: dst(ox, oy) = src(oy, h - 1 - ox)
            let dw = uh;
            let dh = uw;
            let mut out = vec![[0.0_f32; 3]; dw * dh];
            out.par_chunks_mut(dw).enumerate().for_each(|(oy, row)| {
                for ox in 0..dw {
                    let sx = oy;
                    let sy = uh - 1 - ox;
                    row[ox] = pixels[sy * uw + sx];
                }
            });
            (dw as u32, dh as u32, out)
        }
        2 => {
            // 180 deg: dst(ox, oy) = src(w - 1 - ox, h - 1 - oy)
            let mut out = vec![[0.0_f32; 3]; uw * uh];
            out.par_chunks_mut(uw).enumerate().for_each(|(oy, row)| {
                let sy = uh - 1 - oy;
                let src_row = &pixels[sy * uw..(sy + 1) * uw];
                for ox in 0..uw {
                    row[ox] = src_row[uw - 1 - ox];
                }
            });
            (w, h, out)
        }
        _ => {
            // 270 deg CW: dst(ox, oy) = src(w - 1 - oy, ox)
            let dw = uh;
            let dh = uw;
            let mut out = vec![[0.0_f32; 3]; dw * dh];
            out.par_chunks_mut(dw).enumerate().for_each(|(oy, row)| {
                let sx = uw - 1 - oy;
                for ox in 0..dw {
                    let sy = ox;
                    row[ox] = pixels[sy * uw + sx];
                }
            });
            (dw as u32, dh as u32, out)
        }
    }
}

#[inline]
fn eval_lut_tangent(lut: &[f32], x: f32) -> f32 {
    let n = lut.len();
    if n < 2 {
        return x;
    }
    let span = CURVE_X_MAX - CURVE_X_MIN;
    let step = span / (n - 1) as f32;
    if x <= CURVE_X_MIN {
        let slope = (lut[1] - lut[0]) / step;
        return lut[0] + slope * (x - CURVE_X_MIN);
    }
    if x >= CURVE_X_MAX {
        let slope = (lut[n - 1] - lut[n - 2]) / step;
        return lut[n - 1] + slope * (x - CURVE_X_MAX);
    }
    let pos = ((x - CURVE_X_MIN) / span) * (n - 1) as f32;
    let i0 = (pos.floor() as usize).min(n - 2);
    let t = pos - i0 as f32;
    lut[i0] + (lut[i0 + 1] - lut[i0]) * t
}

/// Luminance-preserving log2 energy curve matching `input_adjust.wgsl`.
#[inline]
fn apply_energy_curve(rgb: [f32; 3], lut: &[f32]) -> [f32; 3] {
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);
    let y_in = 0.2627 * r + 0.6780 * g + 0.0593 * b;
    if y_in <= 1e-10 {
        return [0.0, 0.0, 0.0];
    }
    let log_y = (y_in / MID_GREY).log2();
    let curved_log = eval_lut_tangent(lut, log_y).clamp(-20.0, 20.0);
    let target_y = MID_GREY * curved_log.exp2();
    let scale = target_y / y_in;
    [(r * scale).max(0.0), (g * scale).max(0.0), (b * scale).max(0.0)]
}

#[inline]
fn smoothstep01(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x >= edge0 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn feather_alpha(u: f32, v: f32, feather: f32) -> f32 {
    if u < 0.0 || u > 1.0 || v < 0.0 || v > 1.0 {
        return 0.0;
    }
    if feather <= 1e-5 {
        return 1.0;
    }
    let dx = u.min(1.0 - u);
    let dy = v.min(1.0 - v);
    let fx = smoothstep01(0.0, feather, dx);
    let fy = smoothstep01(0.0, feather, dy);
    fx * fy
}

#[inline]
fn sample_bilinear(pixels: &[[f32; 3]], w: u32, h: u32, u: f32, v: f32) -> [f32; 3] {
    let fx = (u.clamp(0.0, 1.0) * (w.saturating_sub(1)) as f32).max(0.0);
    let fy = (v.clamp(0.0, 1.0) * (h.saturating_sub(1)) as f32).max(0.0);
    let x0 = (fx.floor() as u32).min(w.saturating_sub(1));
    let y0 = (fy.floor() as u32).min(h.saturating_sub(1));
    let x1 = (x0 + 1).min(w.saturating_sub(1));
    let y1 = (y0 + 1).min(h.saturating_sub(1));
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let uw = w as usize;
    let p00 = pixels[y0 as usize * uw + x0 as usize];
    let p10 = pixels[y0 as usize * uw + x1 as usize];
    let p01 = pixels[y1 as usize * uw + x0 as usize];
    let p11 = pixels[y1 as usize * uw + x1 as usize];
    let mut out = [0.0_f32; 3];
    for c in 0..3 {
        let top = p00[c] + (p10[c] - p00[c]) * tx;
        let bot = p01[c] + (p11[c] - p01[c]) * tx;
        out[c] = (top + (bot - top) * ty).max(0.0);
    }
    out
}

#[inline]
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

#[inline]
fn sample_catmull_rom(pixels: &[[f32; 3]], w: u32, h: u32, u: f32, v: f32) -> [f32; 3] {
    let fx = u.clamp(0.0, 1.0) * (w.saturating_sub(1)) as f32;
    let fy = v.clamp(0.0, 1.0) * (h.saturating_sub(1)) as f32;
    let ix = fx.floor() as i32;
    let iy = fy.floor() as i32;
    let wx = catmull_rom_weights(fx - ix as f32);
    let wy = catmull_rom_weights(fy - iy as f32);
    let max_x = (w as i32) - 1;
    let max_y = (h as i32) - 1;
    let uw = w as usize;

    let mut acc = [0.0_f32; 3];
    for j in -1..=2 {
        let yy = (iy + j).clamp(0, max_y) as usize;
        let wj = wy[(j + 1) as usize];
        let mut row_acc = [0.0_f32; 3];
        for i in -1..=2 {
            let xx = (ix + i).clamp(0, max_x) as usize;
            let p = pixels[yy * uw + xx];
            let wi = wx[(i + 1) as usize];
            row_acc[0] += p[0] * wi;
            row_acc[1] += p[1] * wi;
            row_acc[2] += p[2] * wi;
        }
        acc[0] += row_acc[0] * wj;
        acc[1] += row_acc[1] * wj;
        acc[2] += row_acc[2] * wj;
    }
    [acc[0].max(0.0), acc[1].max(0.0), acc[2].max(0.0)]
}

/// Neutral C1 display rendering transform matching `ideal_sensor.wgsl::neutral_drt_channel`.
#[inline]
fn neutral_drt_channel(x_in: f32, dr_stops: f32) -> f32 {
    let x = x_in.max(0.0);
    if x <= 1e-9 {
        return 0.0;
    }
    let dr = dr_stops.clamp(3.0, 32.0);
    let mid = MID_GREY;
    let head = 1.0 - mid;
    let gamma = if dr <= 11.0 {
        1.04 + (11.0 - dr) * 0.095
    } else {
        (1.04 - (dr - 11.0) * 0.0065).clamp(0.90, 1.04)
    };
    if x <= mid {
        let w = (-(x / mid).ln()).max(0.0);
        let k_lo = (dr - 11.0).max(0.0) * 0.032;
        let w_eff = if k_lo > 1e-4 {
            (1.0 + k_lo * w).ln() / k_lo
        } else {
            w
        };
        return mid * (-gamma * w_eff).exp();
    }
    let p = (3.4 - (dr - 11.0) * 0.11).clamp(1.35, 8.0);
    let u_raw = (gamma * (x - mid)) / head;
    let k_hi = (dr - 11.0).max(0.0) * 0.24;
    let u_val = if k_hi > 1e-4 {
        (1.0 + k_hi * u_raw).ln() / k_hi
    } else {
        u_raw
    };
    let shoulder = u_val / (1.0 + u_val.powf(p)).powf(1.0 / p);
    mid + head * shoulder
}

#[inline]
fn compress_gamut_dist_c1(d: f32, t: f32) -> f32 {
    if d <= t {
        return d;
    }
    let span = 1.0 - t;
    let u = (d - t).max(0.0);
    t + (span * u) / (span + u)
}

/// Exact port of `ideal_sensor.wgsl::agx_drt_rec2020_to_srgb`.
#[inline]
pub(crate) fn agx_drt_rec2020_to_srgb(rec2020_in: [f32; 3], dr_stops: f32) -> [f32; 3] {
    let r = 1.6604910 * rec2020_in[0] - 0.5876411 * rec2020_in[1] - 0.0728499 * rec2020_in[2];
    let g = -0.1245505 * rec2020_in[0] + 1.1328999 * rec2020_in[1] - 0.0083494 * rec2020_in[2];
    let b = -0.0181508 * rec2020_in[0] - 0.1005789 * rec2020_in[1] + 1.1187297 * rec2020_in[2];
    let ach = r.max(g.max(b));
    if ach <= 1e-7 {
        return [0.0, 0.0, 0.0];
    }
    let y20 = (0.2627 * rec2020_in[0] + 0.6780 * rec2020_in[1] + 0.0593 * rec2020_in[2]).max(0.0);
    let y2 = y20 * y20;
    let hl = y2 / (y2 + 0.06);
    let t_r = 1.0 - 0.20 * hl;
    let t_g = 0.98;
    let t_b = 0.99;
    let inv_ach = 1.0 / ach;
    let dr = compress_gamut_dist_c1((ach - r) * inv_ach, t_r);
    let dg = compress_gamut_dist_c1((ach - g) * inv_ach, t_g);
    let db = compress_gamut_dist_c1((ach - b) * inv_ach, t_b);
    let sr = (ach * (1.0 - dr)).max(0.0);
    let sg = (ach * (1.0 - dg)).max(0.0);
    let sb = (ach * (1.0 - db)).max(0.0);

    let ir = (0.92 * sr + 0.05 * sg + 0.03 * sb).max(0.0);
    let ig = (0.04 * sr + 0.92 * sg + 0.04 * sb).max(0.0);
    let ib = (0.02 * sr + 0.05 * sg + 0.93 * sb).max(0.0);

    let dr_r = neutral_drt_channel(ir, dr_stops);
    let dr_g = neutral_drt_channel(ig, dr_stops);
    let dr_b = neutral_drt_channel(ib, dr_stops);

    let or = (1.09016603 * dr_r - 0.05747126 * dr_g - 0.03269476 * dr_b).clamp(0.0, 1.0);
    let og = (-0.04648787 * dr_r + 1.09195402 * dr_g - 0.04546616 * dr_b).clamp(0.0, 1.0);
    let ob = (-0.02094508 * dr_r - 0.05747126 * dr_g + 1.07841635 * dr_b).clamp(0.0, 1.0);
    [or, og, ob]
}

#[inline]
pub(crate) fn srgb_oetf_u8(c: f32) -> u8 {
    let clamped = c.clamp(0.0, 1.0);
    let encoded = if clamped <= 0.0031308 {
        12.92 * clamped
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Computes Secondary placement geometry in Primary pixel coordinates.
#[inline]
fn secondary_placement(pw: u32, ph: u32, sw: u32, sh: u32, params: &DoubleExposureParams) -> (f32, f32, f32, f32) {
    let pfw = pw.max(1) as f32;
    let pfh = ph.max(1) as f32;
    let sfw = sw.max(1) as f32;
    let sfh = sh.max(1) as f32;
    let fit_scale = (pfw / sfw).min(pfh / sfh);
    let eff_w = (sfw * fit_scale * params.scale).max(1.0);
    let eff_h = (sfh * fit_scale * params.scale).max(1.0);
    let cx = pfw * (0.5 + params.offset_x);
    let cy = pfh * (0.5 + params.offset_y);
    (cx, cy, eff_w, eff_h)
}

/// Blends Primary and Secondary linear Rec.2020 buffers using their energy curves and Secondary transform.
fn blend_linear_rec2020(
    primary: &[[f32; 3]],
    pw: u32,
    ph: u32,
    secondary: &[[f32; 3]],
    sw: u32,
    sh: u32,
    params: &DoubleExposureParams,
    high_quality_resample: bool,
) -> Vec<[f32; 3]> {
    let p = params.sanitized();
    let lut_a = bake_curve_lut(
        &p.curve_a,
        CURVE_X_MIN,
        CURVE_X_MAX,
        CURVE_LUT_SAMPLES,
        ExtrapolationMode::Tangent,
    );
    let lut_b = bake_curve_lut(
        &p.curve_b,
        CURVE_X_MIN,
        CURVE_X_MAX,
        CURVE_LUT_SAMPLES,
        ExtrapolationMode::Tangent,
    );

    let (cx, cy, eff_w, eff_h) = secondary_placement(pw, ph, sw, sh, &p);
    let inv_w = 1.0 / eff_w;
    let inv_h = 1.0 / eff_h;
    let uw = pw as usize;
    let uh = ph as usize;

    let has_rotation = p.rotation_deg.abs() >= 1e-4;
    let (sin_t, cos_t) = if has_rotation {
        p.rotation_deg.to_radians().sin_cos()
    } else {
        (0.0_f32, 1.0_f32)
    };

    let mut out = vec![[0.0_f32; 3]; uw * uh];
    out.par_chunks_mut(uw).enumerate().for_each(|(y, row)| {
        let py = y as f32 + 0.5;
        let dy = py - cy;
        let p_row = &primary[y * uw..(y + 1) * uw];
        if !has_rotation {
            let v = dy * inv_h + 0.5;
            let v_in = (0.0..=1.0).contains(&v);
            for x in 0..uw {
                let mut acc = apply_energy_curve(p_row[x], &lut_a);
                if v_in {
                    let px = x as f32 + 0.5;
                    let mut u = (px - cx) * inv_w + 0.5;
                    if (0.0..=1.0).contains(&u) {
                        let alpha = feather_alpha(u, v, p.feather);
                        if alpha > 1e-6 {
                            if p.flip_x {
                                u = 1.0 - u;
                            }
                            let sec_rgb = if high_quality_resample {
                                sample_catmull_rom(secondary, sw, sh, u, v)
                            } else {
                                sample_bilinear(secondary, sw, sh, u, v)
                            };
                            let sec_curved = apply_energy_curve(sec_rgb, &lut_b);
                            acc[0] += alpha * sec_curved[0];
                            acc[1] += alpha * sec_curved[1];
                            acc[2] += alpha * sec_curved[2];
                        }
                    }
                }
                row[x] = acc;
            }
        } else {
            for x in 0..uw {
                let mut acc = apply_energy_curve(p_row[x], &lut_a);
                let dx = (x as f32 + 0.5) - cx;
                // Inverse clockwise rotation in screen coords (+X right, +Y down)
                let lx = dx * cos_t + dy * sin_t;
                let ly = -dx * sin_t + dy * cos_t;
                let mut u = lx * inv_w + 0.5;
                let v = ly * inv_h + 0.5;
                if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                    let alpha = feather_alpha(u, v, p.feather);
                    if alpha > 1e-6 {
                        if p.flip_x {
                            u = 1.0 - u;
                        }
                        let sec_rgb = if high_quality_resample {
                            sample_catmull_rom(secondary, sw, sh, u, v)
                        } else {
                            sample_bilinear(secondary, sw, sh, u, v)
                        };
                        let sec_curved = apply_energy_curve(sec_rgb, &lut_b);
                        acc[0] += alpha * sec_curved[0];
                        acc[1] += alpha * sec_curved[1];
                        acc[2] += alpha * sec_curved[2];
                    }
                }
                row[x] = acc;
            }
        }
    });
    out
}

/// Interactive Double Exposure preview session holding decoded preview-res linear Rec.2020 buffers.
pub struct DoubleExposureSession {
    pub primary_w: u32,
    pub primary_h: u32,
    primary_rec2020: Vec<[f32; 3]>,
    pub secondary_w: u32,
    pub secondary_h: u32,
    secondary_rec2020: Vec<[f32; 3]>,
}

impl DoubleExposureSession {
    pub fn from_decoded(
        primary: DecodedImage,
        secondary: DecodedImage,
        primary_quarter_turns: i32,
        secondary_quarter_turns: i32,
    ) -> Self {
        let (pw, ph, p_pix) = rotate_rec2020_quarter_turns(
            &primary.linear_rec2020,
            primary.width,
            primary.height,
            primary_quarter_turns,
        );
        let (sw, sh, s_pix) = rotate_rec2020_quarter_turns(
            &secondary.linear_rec2020,
            secondary.width,
            secondary.height,
            secondary_quarter_turns,
        );
        Self {
            primary_w: pw,
            primary_h: ph,
            primary_rec2020: p_pix,
            secondary_w: sw,
            secondary_h: sh,
            secondary_rec2020: s_pix,
        }
    }

    pub fn from_paths(
        primary_path: &Path,
        secondary_path: &Path,
        preview_long_edge: u32,
        primary_quarter_turns: i32,
        secondary_quarter_turns: i32,
    ) -> Result<Self, CoreError> {
        let edge = preview_long_edge.clamp(256, 2048);
        let (res_a, res_b) = rayon::join(
            || decode_image_file(primary_path, Some(edge)),
            || decode_image_file(secondary_path, Some(edge)),
        );
        let primary = res_a?;
        let secondary = res_b?;
        Ok(Self::from_decoded(
            primary,
            secondary,
            primary_quarter_turns,
            secondary_quarter_turns,
        ))
    }

    /// Renders preview RGBA8 with NO lightplate applied, using Projection-tab `dynamic_range_stops`.
    pub fn render_preview_rgba(&self, params: &DoubleExposureParams) -> (u32, u32, Vec<u8>) {
        let p = params.sanitized();
        let merged = blend_linear_rec2020(
            &self.primary_rec2020,
            self.primary_w,
            self.primary_h,
            &self.secondary_rec2020,
            self.secondary_w,
            self.secondary_h,
            &p,
            false,
        );
        let dr = p.dynamic_range_stops;
        let mut rgba = vec![0_u8; merged.len() * 4];
        rgba.par_chunks_mut(4)
            .zip(merged.par_iter())
            .for_each(|(dst, &rgb)| {
                let disp = agx_drt_rec2020_to_srgb(rgb, dr);
                dst[0] = srgb_oetf_u8(disp[0]);
                dst[1] = srgb_oetf_u8(disp[1]);
                dst[2] = srgb_oetf_u8(disp[2]);
                dst[3] = 255;
            });
        (self.primary_w, self.primary_h, rgba)
    }
}

/// Full-resolution Double Exposure merge writing a standard Adobe DNG 1.4 single-channel
/// 32-bit IEEE float Bayer CFA `.pmdng` (`PMHDRv3`, identical format & size to camera captures)
/// preserving >1.0 HDR summed linear Rec.2020 energy via `BaselineExposure` headroom.
pub fn merge_double_exposure_to_pmdng(
    primary_path: &Path,
    secondary_path: &Path,
    output_path: &Path,
    params: &DoubleExposureParams,
) -> Result<DoubleExposureMergeReport, CoreError> {
    let p = params.sanitized();
    let (res_a, res_b) = rayon::join(
        || decode_image_file(primary_path, None),
        || decode_image_file(secondary_path, None),
    );
    let primary = res_a?;
    let secondary = res_b?;

    let (pw, ph, p_pix) = rotate_rec2020_quarter_turns(
        &primary.linear_rec2020,
        primary.width,
        primary.height,
        p.primary_quarter_turns,
    );
    let (sw, sh, s_pix) = rotate_rec2020_quarter_turns(
        &secondary.linear_rec2020,
        secondary.width,
        secondary.height,
        p.secondary_quarter_turns,
    );

    let merged = blend_linear_rec2020(&p_pix, pw, ph, &s_pix, sw, sh, &p, true);
    let (out_w, out_h, baseline_ev, peak) =
        write_bayer_float32_rec2020_dng(output_path, pw, ph, &merged)?;

    Ok(DoubleExposureMergeReport {
        ok: true,
        width: out_w,
        height: out_h,
        baseline_exposure_ev: baseline_ev,
        peak_linear: peak,
        output_path: output_path.display().to_string(),
    })
}

/// Optional camera EXIF metadata to embed when writing a Bayer Float32 `.pmdng`.
#[derive(Debug, Clone, Default)]
pub struct PmdngExifMeta {
    pub make: Option<String>,
    pub model: Option<String>,
    pub software: Option<String>,
    pub date_time: Option<String>,
    pub exposure_time_s: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    pub focal_length_mm: Option<f64>,
    pub merged_frame_count: Option<u32>,
}

/// Writes a compliant Adobe DNG 1.4 single-channel 32-bit IEEE float Bayer CFA `.pmdng`
/// (`PhotometricInterpretation = 32803`, `SamplesPerPixel = 1`, `BitsPerSample = 32`,
/// `SampleFormat = 3`, RGGB pattern + 16-byte `PMHDRv3` footer).
/// Matches camera-captured `.pmdng` structure and file size (`W * H * 4` bytes, ~50 MB at 12.5MP).
pub fn write_bayer_float32_rec2020_dng(
    output_path: &Path,
    width: u32,
    height: u32,
    linear_rec2020: &[[f32; 3]],
) -> Result<(u32, u32, f32, f32), CoreError> {
    write_bayer_float32_rec2020_dng_with_meta(output_path, width, height, linear_rec2020, None)
}

/// Writes a compliant Adobe DNG 1.4 single-channel 32-bit IEEE float Bayer CFA `.pmdng`
/// with optional camera EXIF metadata (Make, Model, DateTime, ExposureTime, FNumber, ISO, FocalLength).

/// Converts linear Rec.2020 HDR pixels into a downscaled 8-bit sRGB preview image
/// (soft highlight rolloff so HDR peaks > 1.0 compress gracefully for OS/gallery viewers).
pub fn build_rgb8_preview_from_linear_rec2020(
    src: &[[f32; 3]],
    src_w: u32,
    src_h: u32,
    max_edge: u32,
) -> (u32, u32, Vec<u8>) {
    let max_e = max_edge.max(64);
    let (pw, ph) = if src_w.max(src_h) <= max_e {
        (src_w.max(1), src_h.max(1))
    } else if src_w >= src_h {
        let h = ((src_h as f64 * max_e as f64) / src_w as f64).round().max(1.0) as u32;
        (max_e, h)
    } else {
        let w = ((src_w as f64 * max_e as f64) / src_h as f64).round().max(1.0) as u32;
        (w, max_e)
    };

    let srgb_oetf = |x: f32| -> u8 {
        let c = x.clamp(0.0, 1.0);
        let enc = if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (enc * 255.0 + 0.5).clamp(0.0, 255.0) as u8
    };
    let soft_roll = |v: f32| -> f32 {
        let x = v.max(0.0);
        if x <= 0.65 {
            x
        } else {
            let ex = x - 0.65;
            0.65 + 0.35 * (ex / (0.35 + ex))
        }
    };

    let mut out = vec![0_u8; (pw as usize) * (ph as usize) * 3];
    let sw = src_w as usize;
    let sh = src_h as usize;
    for py in 0..ph as usize {
        let y0 = (py * sh) / ph as usize;
        let y1 = (((py + 1) * sh) / ph as usize).max(y0 + 1).min(sh);
        for px in 0..pw as usize {
            let x0 = (px * sw) / pw as usize;
            let x1 = (((px + 1) * sw) / pw as usize).max(x0 + 1).min(sw);
            let mut sum = [0.0_f32; 3];
            let mut cnt = 0.0_f32;
            // Sample at most a 4x4 grid inside the box for fast O(pw*ph) thumbnailing
            let sy_step = ((y1 - y0) / 4).max(1);
            let sx_step = ((x1 - x0) / 4).max(1);
            let mut y = y0;
            while y < y1 {
                let row = y * sw;
                let mut x = x0;
                while x < x1 {
                    let p = src[row + x];
                    if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
                        sum[0] += p[0].max(0.0);
                        sum[1] += p[1].max(0.0);
                        sum[2] += p[2].max(0.0);
                        cnt += 1.0;
                    }
                    x += sx_step;
                }
                y += sy_step;
            }
            let inv = if cnt > 0.0 { 1.0 / cnt } else { 0.0 };
            let r20 = sum[0] * inv;
            let g20 = sum[1] * inv;
            let b20 = sum[2] * inv;
            // Linear Rec.2020 (D65) -> Linear sRGB (D65)
            let rs = soft_roll(1.6604910 * r20 - 0.5876411 * g20 - 0.0728499 * b20);
            let gs = soft_roll(-0.1245505 * r20 + 1.1328999 * g20 - 0.0083494 * b20);
            let bs = soft_roll(-0.0181508 * r20 - 0.1005789 * g20 + 1.1187297 * b20);
            let dst = (py * pw as usize + px) * 3;
            out[dst] = srgb_oetf(rs);
            out[dst + 1] = srgb_oetf(gs);
            out[dst + 2] = srgb_oetf(bs);
        }
    }
    (pw, ph, out)
}

/// Builds a downscaled 8-bit sRGB preview directly from a linear 32-bit float Bayer CFA plane.
pub fn build_rgb8_preview_from_bayer_f32(
    bayer: &[f32],
    src_w: usize,
    src_h: usize,
    cfa_pattern: [u8; 4],
    wb_gains: [f32; 3],
    max_edge: u32,
) -> (u32, u32, Vec<u8>) {
    let bw = (src_w / 2).max(1);
    let bh = (src_h / 2).max(1);
    let max_e = max_edge.max(64) as usize;
    let (pw, ph) = if bw.max(bh) <= max_e {
        (bw, bh)
    } else if bw >= bh {
        (max_e, ((bh as f64 * max_e as f64) / bw as f64).round().max(1.0) as usize)
    } else {
        (((bw as f64 * max_e as f64) / bh as f64).round().max(1.0) as usize, max_e)
    };

    let srgb_oetf = |x: f32| -> u8 {
        let c = x.clamp(0.0, 1.0);
        let enc = if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (enc * 255.0 + 0.5).clamp(0.0, 255.0) as u8
    };
    let soft_roll = |v: f32| -> f32 {
        let x = v.max(0.0);
        if x <= 0.65 {
            x
        } else {
            let ex = x - 0.65;
            0.65 + 0.35 * (ex / (0.35 + ex))
        }
    };

    let mut out = vec![0_u8; pw * ph * 3];
    for py in 0..ph {
        let cy = ((py * bh) / ph).min(bh - 1) * 2;
        let cy1 = (cy + 1).min(src_h - 1);
        for px in 0..pw {
            let cx = ((px * bw) / pw).min(bw - 1) * 2;
            let cx1 = (cx + 1).min(src_w - 1);
            let samples = [
                bayer[cy * src_w + cx],
                bayer[cy * src_w + cx1],
                bayer[cy1 * src_w + cx],
                bayer[cy1 * src_w + cx1],
            ];
            let mut rgb = [0.0_f32; 3];
            let mut cnt = [0.0_f32; 3];
            for i in 0..4 {
                let ch = (cfa_pattern[i] as usize).min(2);
                let v = if samples[i].is_finite() { samples[i].max(0.0) } else { 0.0 };
                rgb[ch] += v;
                cnt[ch] += 1.0;
            }
            for c in 0..3 {
                if cnt[c] > 0.0 {
                    rgb[c] = (rgb[c] / cnt[c]) * wb_gains[c];
                }
            }
            let dst = (py * pw + px) * 3;
            out[dst] = srgb_oetf(soft_roll(rgb[0]));
            out[dst + 1] = srgb_oetf(soft_roll(rgb[1]));
            out[dst + 2] = srgb_oetf(soft_roll(rgb[2]));
        }
    }
    (pw as u32, ph as u32, out)
}

pub fn write_bayer_float32_rec2020_dng_with_meta(
    output_path: &Path,
    width: u32,
    height: u32,
    linear_rec2020: &[[f32; 3]],
    exif_meta: Option<&PmdngExifMeta>,
) -> Result<(u32, u32, f32, f32), CoreError> {
    if width < 2 || height < 2 || linear_rec2020.len() != (width as usize) * (height as usize) {
        return Err(CoreError::Io("invalid image dimensions for bayer float32 pmdng".into()));
    }
    // Standard 2x2 RGGB Bayer CFA requires even width & height (camera RAWs are always even).
    let out_w = width & !1;
    let out_h = height & !1;

    let peak = linear_rec2020
        .par_iter()
        .map(|p| {
            let r = if p[0].is_finite() { p[0].max(0.0) } else { 0.0 };
            let g = if p[1].is_finite() { p[1].max(0.0) } else { 0.0 };
            let b = if p[2].is_finite() { p[2].max(0.0) } else { 0.0 };
            r.max(g.max(b))
        })
        .reduce(|| 0.0_f32, f32::max);

    let baseline_ev = if peak > 1.0 {
        (peak.log2() * 4.0).ceil() * 0.25
    } else {
        0.0
    };
    let baseline_ev = baseline_ev.clamp(0.0, 14.0);
    let inv_norm = 1.0 / baseline_ev.exp2();

    // ColorMatrix1: XYZ(D50) -> Linear Rec.2020 (D65) via Bradford chromatic adaptation.
    const COLOR_MATRIX_1: [f64; 9] = [
        1.647338, -0.393567, -0.235996,
        -0.682603, 1.647589, 0.012819,
        0.029652, -0.062899, 1.253128,
    ];

    enum TagVal {
        InlineU16(u16),
        InlineU32(u32),
        InlineBytes4([u8; 4]),
        Extra { typ: u16, count: u32, data: Vec<u8> },
    }

    // Generate an 8-bit sRGB preview for IFD0 (NewSubfileType = 1) so Windows Explorer,
    // Android Gallery, and file managers display a crisp thumbnail for 32-bit float .pmdng files,
    // while the full-resolution 32-bit IEEE float RGGB CFA resides in SubIFD (tag 0x014A).
    let (prev_w, prev_h, prev_rgb8) =
        build_rgb8_preview_from_linear_rec2020(linear_rec2020, out_w, out_h, 512);
    let prev_byte_count = prev_rgb8.len() as u32;

    let mut tags: Vec<(u16, TagVal)> = Vec::with_capacity(32);
    let push_ascii = |tags: &mut Vec<(u16, TagVal)>, tag: u16, s: &str| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        tags.push((
            tag,
            TagVal::Extra {
                typ: 2,
                count: b.len() as u32,
                data: b,
            },
        ));
    };

    let pixel_bytes_u64 = (out_w as u64) * (out_h as u64) * 4;
    if pixel_bytes_u64 > u32::MAX as u64 - 4096 - (prev_byte_count as u64) {
        return Err(CoreError::Io("bayer float32 pmdng exceeds 4GB Classic TIFF limit".into()));
    }
    let pixel_byte_count = pixel_bytes_u64 as u32;

    let make_str = exif_meta
        .and_then(|m| m.make.as_deref())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(PM_DOUBLE_EXPOSURE_MAKE);
    let model_str = exif_meta
        .and_then(|m| m.model.as_deref())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(PM_DOUBLE_EXPOSURE_MODEL);
    let software_str = exif_meta
        .and_then(|m| m.software.as_deref())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("Photon Meteor Double Exposure");
    let unique_model_str = if exif_meta.is_some() {
        format!("{} {}", make_str.trim(), model_str.trim())
    } else {
        "Photon Meteor Double Exposure".to_string()
    };

    // IFD0: 8-bit RGB preview + DNG color/matrix/version + Orientation + ExifIFD + SubIFDs
    tags.push((0x00FE, TagVal::InlineU32(1))); // NewSubfileType = Reduced-resolution preview
    tags.push((0x0100, TagVal::InlineU32(prev_w)));
    tags.push((0x0101, TagVal::InlineU32(prev_h)));
    {
        let mut bps = Vec::with_capacity(6);
        for _ in 0..3 {
            bps.extend_from_slice(&8_u16.to_le_bytes());
        }
        tags.push((0x0102, TagVal::Extra { typ: 3, count: 3, data: bps })); // BitsPerSample = [8,8,8]
    }
    tags.push((0x0103, TagVal::InlineU16(1))); // Compression = Uncompressed
    tags.push((0x0106, TagVal::InlineU16(2))); // PhotometricInterpretation = RGB
    push_ascii(&mut tags, 0x010F, make_str);
    push_ascii(&mut tags, 0x0110, model_str);
    let prev_strip_offset_tag_idx = tags.len();
    tags.push((0x0111, TagVal::InlineU32(0))); // StripOffsets (patched below)
    tags.push((0x0112, TagVal::InlineU16(1))); // Orientation = Normal
    tags.push((0x0115, TagVal::InlineU16(3))); // SamplesPerPixel = 3
    tags.push((0x0116, TagVal::InlineU32(prev_h))); // RowsPerStrip = prev_h
    tags.push((0x0117, TagVal::InlineU32(prev_byte_count))); // StripByteCounts
    tags.push((0x011C, TagVal::InlineU16(1))); // PlanarConfiguration = Chunky
    push_ascii(&mut tags, 0x0131, software_str);
    if let Some(dt) = exif_meta.and_then(|m| m.date_time.as_deref()).filter(|v| !v.trim().is_empty()) {
        push_ascii(&mut tags, 0x0132, dt);
    }
    let sub_ifd_tag_idx = tags.len();
    tags.push((0x014A, TagVal::InlineU32(0))); // SubIFDs pointer to full-res float32 CFA (patched below)

    // Optional Exif Sub-IFD (tag 0x8769) carrying camera exposure/optics metadata
    let mut exif_tags: Vec<(u16, TagVal)> = Vec::new();
    if let Some(m) = exif_meta {
        if let Some(et) = m.exposure_time_s.filter(|v| v.is_finite() && *v > 0.0) {
            let (num, den): (u32, u32) = if et >= 1.0 {
                ((et * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32, 1000)
            } else {
                (1_000_000, ((1_000_000.0 / et).round().clamp(1.0, u32::MAX as f64)) as u32)
            };
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&num.to_le_bytes());
            b.extend_from_slice(&den.to_le_bytes());
            exif_tags.push((0x829A, TagVal::Extra { typ: 5, count: 1, data: b }));
        }
        if let Some(fn_val) = m.f_number.filter(|v| v.is_finite() && *v > 0.0) {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&((fn_val * 100.0).round().clamp(1.0, u32::MAX as f64) as u32).to_le_bytes());
            b.extend_from_slice(&100_u32.to_le_bytes());
            exif_tags.push((0x829D, TagVal::Extra { typ: 5, count: 1, data: b }));
        }
        if let Some(iso) = m.iso.filter(|&v| v > 0) {
            exif_tags.push((0x8827, TagVal::InlineU16(iso.min(u16::MAX as u32) as u16)));
        }
        if let Some(dt) = m.date_time.as_deref().filter(|v| !v.trim().is_empty()) {
            let mut b = dt.as_bytes().to_vec();
            b.push(0);
            exif_tags.push((0x9003, TagVal::Extra { typ: 2, count: b.len() as u32, data: b }));
        }
        if let Some(fl) = m.focal_length_mm.filter(|v| v.is_finite() && *v > 0.0) {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&((fl * 100.0).round().clamp(1.0, u32::MAX as f64) as u32).to_le_bytes());
            b.extend_from_slice(&100_u32.to_le_bytes());
            exif_tags.push((0x920A, TagVal::Extra { typ: 5, count: 1, data: b }));
        }
    }
    let exif_ifd_tag_idx = if !exif_tags.is_empty() {
        let idx = tags.len();
        tags.push((0x8769, TagVal::InlineU32(0))); // ExifIFDPointer (patched below)
        Some(idx)
    } else {
        None
    };

    tags.push((0xC612, TagVal::InlineBytes4([1, 4, 0, 0]))); // DNGVersion 1.4.0.0
    tags.push((0xC613, TagVal::InlineBytes4([1, 4, 0, 0]))); // DNGBackwardVersion 1.4.0.0
    push_ascii(&mut tags, 0xC614, &unique_model_str);
    {
        let mut cm = Vec::with_capacity(72);
        for &v in &COLOR_MATRIX_1 {
            let num = (v * 10000.0).round() as i32;
            cm.extend_from_slice(&num.to_le_bytes());
            cm.extend_from_slice(&10000_i32.to_le_bytes());
        }
        tags.push((0xC621, TagVal::Extra { typ: 10, count: 9, data: cm })); // ColorMatrix1
    }
    {
        let mut asn = Vec::with_capacity(24);
        for _ in 0..3 {
            asn.extend_from_slice(&10000_u32.to_le_bytes());
            asn.extend_from_slice(&10000_u32.to_le_bytes());
        }
        tags.push((0xC628, TagVal::Extra { typ: 5, count: 3, data: asn })); // AsShotNeutral = [1, 1, 1]
    }
    {
        let mut be = Vec::with_capacity(8);
        let num = (baseline_ev as f64 * 10000.0).round() as i32;
        be.extend_from_slice(&num.to_le_bytes());
        be.extend_from_slice(&10000_i32.to_le_bytes());
        tags.push((0xC62A, TagVal::Extra { typ: 10, count: 1, data: be })); // BaselineExposure
    }
    tags.push((0xC65A, TagVal::InlineU16(21))); // CalibrationIlluminant1 = D65
    debug_assert!(tags.windows(2).all(|w| w[0].0 < w[1].0));

    // SubIFD: Full-resolution 32-bit IEEE float RGGB Bayer CFA
    let mut sub_tags: Vec<(u16, TagVal)> = Vec::with_capacity(24);
    sub_tags.push((0x00FE, TagVal::InlineU32(0))); // NewSubfileType = Full resolution
    sub_tags.push((0x0100, TagVal::InlineU32(out_w)));
    sub_tags.push((0x0101, TagVal::InlineU32(out_h)));
    sub_tags.push((0x0102, TagVal::InlineU16(32))); // BitsPerSample = 32
    sub_tags.push((0x0103, TagVal::InlineU16(1))); // Compression = Uncompressed
    sub_tags.push((0x0106, TagVal::InlineU16(32803))); // PhotometricInterpretation = CFA
    let raw_strip_offset_tag_idx = sub_tags.len();
    sub_tags.push((0x0111, TagVal::InlineU32(0))); // StripOffsets (patched below)
    sub_tags.push((0x0115, TagVal::InlineU16(1))); // SamplesPerPixel = 1
    sub_tags.push((0x0116, TagVal::InlineU32(out_h))); // RowsPerStrip = out_h
    sub_tags.push((0x0117, TagVal::InlineU32(pixel_byte_count))); // StripByteCounts
    sub_tags.push((0x011C, TagVal::InlineU16(1))); // PlanarConfiguration = Chunky
    sub_tags.push((0x0153, TagVal::InlineU16(3))); // SampleFormat = IEEE Floating Point
    {
        let mut dim = Vec::with_capacity(4);
        dim.extend_from_slice(&2_u16.to_le_bytes());
        dim.extend_from_slice(&2_u16.to_le_bytes());
        sub_tags.push((0x828D, TagVal::Extra { typ: 3, count: 2, data: dim })); // CFARepeatPatternDim = [2, 2]
    }
    sub_tags.push((0x828E, TagVal::InlineBytes4([0, 1, 1, 2]))); // CFAPattern = RGGB
    sub_tags.push((0xC616, TagVal::Extra { typ: 1, count: 3, data: vec![0, 1, 2] })); // CFAPlaneColor = RGB
    sub_tags.push((0xC617, TagVal::InlineU16(1))); // CFALayout = Rectangular
    {
        let mut bl = Vec::with_capacity(8);
        bl.extend_from_slice(&0_u32.to_le_bytes());
        bl.extend_from_slice(&1_u32.to_le_bytes());
        sub_tags.push((0xC61A, TagVal::Extra { typ: 5, count: 1, data: bl })); // BlackLevel = 0
    }
    sub_tags.push((0xC61D, TagVal::InlineU32(1))); // WhiteLevel = 1
    {
        let mut ds = Vec::with_capacity(16);
        for _ in 0..2 {
            ds.extend_from_slice(&1_u32.to_le_bytes());
            ds.extend_from_slice(&1_u32.to_le_bytes());
        }
        sub_tags.push((0xC61E, TagVal::Extra { typ: 5, count: 2, data: ds })); // DefaultScale = [1, 1]
    }
    {
        let mut dco = Vec::with_capacity(16);
        for _ in 0..2 {
            dco.extend_from_slice(&0_u32.to_le_bytes());
            dco.extend_from_slice(&1_u32.to_le_bytes());
        }
        sub_tags.push((0xC61F, TagVal::Extra { typ: 5, count: 2, data: dco })); // DefaultCropOrigin = [0, 0]
    }
    {
        let mut dcs = Vec::with_capacity(16);
        dcs.extend_from_slice(&out_w.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        dcs.extend_from_slice(&out_h.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        sub_tags.push((0xC620, TagVal::Extra { typ: 5, count: 2, data: dcs })); // DefaultCropSize = [out_w, out_h]
    }
    {
        let mut aa = Vec::with_capacity(16);
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&out_h.to_le_bytes());
        aa.extend_from_slice(&out_w.to_le_bytes());
        sub_tags.push((0xC68D, TagVal::Extra { typ: 4, count: 4, data: aa })); // ActiveArea = [0, 0, out_h, out_w]
    }
    debug_assert!(sub_tags.windows(2).all(|w| w[0].0 < w[1].0));

    let write_ifd_entries = |buf: &mut Vec<u8>, items: &[(u16, TagVal)], offs: &[u32]| {
        buf.extend_from_slice(&(items.len() as u16).to_le_bytes());
        for (i, (tag_id, val)) in items.iter().enumerate() {
            buf.extend_from_slice(&tag_id.to_le_bytes());
            match val {
                TagVal::InlineU16(v) => {
                    buf.extend_from_slice(&3_u16.to_le_bytes());
                    buf.extend_from_slice(&1_u32.to_le_bytes());
                    buf.extend_from_slice(&v.to_le_bytes());
                    buf.extend_from_slice(&0_u16.to_le_bytes());
                }
                TagVal::InlineU32(v) => {
                    buf.extend_from_slice(&4_u16.to_le_bytes());
                    buf.extend_from_slice(&1_u32.to_le_bytes());
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                TagVal::InlineBytes4(b) => {
                    buf.extend_from_slice(&1_u16.to_le_bytes());
                    buf.extend_from_slice(&4_u32.to_le_bytes());
                    buf.extend_from_slice(b);
                }
                TagVal::Extra { typ, count, data } => {
                    buf.extend_from_slice(&typ.to_le_bytes());
                    buf.extend_from_slice(&count.to_le_bytes());
                    if data.len() <= 4 {
                        let mut inline = [0_u8; 4];
                        inline[..data.len()].copy_from_slice(data);
                        buf.extend_from_slice(&inline);
                    } else {
                        buf.extend_from_slice(&offs[i].to_le_bytes());
                    }
                }
            }
        }
        buf.extend_from_slice(&0_u32.to_le_bytes());
    };

    let ifd_offset: u32 = 8;
    let ifd_size: u32 = 2 + (tags.len() as u32) * 12 + 4;
    let mut extra_buf: Vec<u8> = Vec::new();
    let extra_base = ifd_offset + ifd_size;

    let mut entry_offsets: Vec<u32> = vec![0; tags.len()];
    for (idx, (_, val)) in tags.iter().enumerate() {
        if let TagVal::Extra { data, .. } = val {
            if data.len() > 4 {
                while (extra_base + extra_buf.len() as u32) % 4 != 0 {
                    extra_buf.push(0);
                }
                entry_offsets[idx] = extra_base + extra_buf.len() as u32;
                extra_buf.extend_from_slice(data);
            }
        }
    }

    // Serialize optional Exif Sub-IFD right after IFD0 extra data
    if let Some(eidx) = exif_ifd_tag_idx {
        while (extra_base + extra_buf.len() as u32) % 4 != 0 {
            extra_buf.push(0);
        }
        let exif_ifd_offset = extra_base + extra_buf.len() as u32;
        tags[eidx].1 = TagVal::InlineU32(exif_ifd_offset);

        let exif_ifd_size: u32 = 2 + (exif_tags.len() as u32) * 12 + 4;
        let exif_extra_base = exif_ifd_offset + exif_ifd_size;
        let mut exif_extra_buf: Vec<u8> = Vec::new();
        let mut exif_entry_offsets: Vec<u32> = vec![0; exif_tags.len()];
        for (i, (_, val)) in exif_tags.iter().enumerate() {
            if let TagVal::Extra { data, .. } = val {
                if data.len() > 4 {
                    while (exif_extra_base + exif_extra_buf.len() as u32) % 4 != 0 {
                        exif_extra_buf.push(0);
                    }
                    exif_entry_offsets[i] = exif_extra_base + exif_extra_buf.len() as u32;
                    exif_extra_buf.extend_from_slice(data);
                }
            }
        }
        write_ifd_entries(&mut extra_buf, &exif_tags, &exif_entry_offsets);
        extra_buf.extend_from_slice(&exif_extra_buf);
    }

    // Reserve space for SubIFD + SubIFD extra data, then compute preview & raw strip offsets
    while (extra_base + extra_buf.len() as u32) % 4 != 0 {
        extra_buf.push(0);
    }
    let sub_ifd_offset = extra_base + extra_buf.len() as u32;
    tags[sub_ifd_tag_idx].1 = TagVal::InlineU32(sub_ifd_offset);

    let sub_ifd_size: u32 = 2 + (sub_tags.len() as u32) * 12 + 4;
    let sub_extra_base = sub_ifd_offset + sub_ifd_size;
    let mut sub_extra_buf: Vec<u8> = Vec::new();
    let mut sub_entry_offsets: Vec<u32> = vec![0; sub_tags.len()];
    for (i, (_, val)) in sub_tags.iter().enumerate() {
        if let TagVal::Extra { data, .. } = val {
            if data.len() > 4 {
                while (sub_extra_base + sub_extra_buf.len() as u32) % 4 != 0 {
                    sub_extra_buf.push(0);
                }
                sub_entry_offsets[i] = sub_extra_base + sub_extra_buf.len() as u32;
                sub_extra_buf.extend_from_slice(data);
            }
        }
    }
    while (sub_extra_base + sub_extra_buf.len() as u32) % 4 != 0 {
        sub_extra_buf.push(0);
    }
    let prev_strip_offset = sub_extra_base + sub_extra_buf.len() as u32;
    tags[prev_strip_offset_tag_idx].1 = TagVal::InlineU32(prev_strip_offset);

    let mut raw_strip_offset = prev_strip_offset + prev_byte_count;
    let pad_before_raw = ((16 - (raw_strip_offset % 16)) % 16) as usize;
    raw_strip_offset += pad_before_raw as u32;
    sub_tags[raw_strip_offset_tag_idx].1 = TagVal::InlineU32(raw_strip_offset);

    write_ifd_entries(&mut extra_buf, &sub_tags, &sub_entry_offsets);
    extra_buf.extend_from_slice(&sub_extra_buf);

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Io(format!("create output dir failed: {e}")))?;
        }
    }
    let file = File::create(output_path)
        .map_err(|e| CoreError::Io(format!("create {} failed: {e}", output_path.display())))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);

    // TIFF Header + IFD0 + extra_buf (ExifIFD + SubIFD)
    let mut header_and_ifd0: Vec<u8> = Vec::with_capacity((ifd_offset + ifd_size) as usize);
    header_and_ifd0.extend_from_slice(b"II");
    header_and_ifd0.extend_from_slice(&42_u16.to_le_bytes());
    header_and_ifd0.extend_from_slice(&ifd_offset.to_le_bytes());
    write_ifd_entries(&mut header_and_ifd0, &tags, &entry_offsets);

    writer.write_all(&header_and_ifd0).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&extra_buf).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&prev_rgb8).map_err(|e| CoreError::Io(e.to_string()))?;
    if pad_before_raw > 0 {
        writer.write_all(&vec![0_u8; pad_before_raw]).map_err(|e| CoreError::Io(e.to_string()))?;
    }

    // Stream RGGB Bayer mosaic rows as single-channel f32 LE normalized by 2^baseline_ev.
    let src_stride = width as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;
    let mut row_bytes = vec![0_u8; ow * 4];
    for y in 0..oh {
        let row = &linear_rec2020[y * src_stride..y * src_stride + ow];
        let is_even_y = (y & 1) == 0;
        for x in 0..ow {
            let p = row[x];
            let c = match (is_even_y, (x & 1) == 0) {
                (true, true) => p[0],  // R
                (false, false) => p[2], // B
                _ => p[1],              // G
            };
            let v = if c.is_finite() { (c.max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let off = x * 4;
            row_bytes[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        writer.write_all(&row_bytes).map_err(|e| CoreError::Io(e.to_string()))?;
    }

    // Standard 16-byte PMHDRv3 footer matching camera-captured float32 .pmdng
    let frame_count = exif_meta.and_then(|m| m.merged_frame_count).unwrap_or(2);
    writer.write_all(b"PMHDRv3\0").map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&baseline_ev.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&frame_count.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;

    Ok((out_w, out_h, baseline_ev, peak))
}

/// Writes a compliant Adobe DNG 1.4 32-bit IEEE float 3-channel LinearRaw `.pmdng` storing
/// Linear Rec.2020 (D65) pixels normalized to [0, 1] with `BaselineExposure` headroom.
pub fn write_linear_float32_rec2020_dng(
    output_path: &Path,
    width: u32,
    height: u32,
    linear_rec2020: &[[f32; 3]],
) -> Result<(f32, f32), CoreError> {
    if width == 0 || height == 0 || linear_rec2020.len() != (width as usize) * (height as usize) {
        return Err(CoreError::Io("invalid image dimensions for float32 pmdng".into()));
    }

    let peak = linear_rec2020
        .par_iter()
        .map(|p| {
            let r = if p[0].is_finite() { p[0].max(0.0) } else { 0.0 };
            let g = if p[1].is_finite() { p[1].max(0.0) } else { 0.0 };
            let b = if p[2].is_finite() { p[2].max(0.0) } else { 0.0 };
            r.max(g.max(b))
        })
        .reduce(|| 0.0_f32, f32::max);

    // Choose integer/quarter-stop headroom >= peak so all stored floats fit cleanly in [0.0, 1.0].
    let baseline_ev = if peak > 1.0 {
        (peak.log2() * 4.0).ceil() * 0.25
    } else {
        0.0
    };
    let norm_div = baseline_ev.exp2();
    let inv_norm = 1.0 / norm_div;

    // ColorMatrix1: XYZ(D50) -> Linear Rec.2020 (D65) via Bradford chromatic adaptation
    // (CM1 * D50_white = [1.000, 1.000, 1.000] for exact Lightroom / ACR / Darktable compliance).
    const COLOR_MATRIX_1: [f64; 9] = [
        1.647338, -0.393567, -0.235996,
        -0.682603, 1.647589, 0.012819,
        0.029652, -0.062899, 1.253128,
    ];

    // Build TIFF/DNG IFD0 in strict ascending tag order.
    enum TagVal {
        InlineU16(u16),
        InlineU32(u32),
        InlineBytes4([u8; 4]),
        Extra { typ: u16, count: u32, data: Vec<u8> },
    }

    let mut tags: Vec<(u16, TagVal)> = Vec::with_capacity(26);
    let push_ascii = |tags: &mut Vec<(u16, TagVal)>, tag: u16, s: &str| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        tags.push((
            tag,
            TagVal::Extra {
                typ: 2, // ASCII
                count: b.len() as u32,
                data: b,
            },
        ));
    };

    let pixel_bytes_u64 = (width as u64) * (height as u64) * 3 * 4;
    if pixel_bytes_u64 > u32::MAX as u64 - 4096 {
        return Err(CoreError::Io("float32 pmdng exceeds 4GB Classic TIFF limit".into()));
    }
    let pixel_byte_count = pixel_bytes_u64 as u32;

    // Placeholder offset for StripOffsets (patched once extra data length is known).
    tags.push((0x00FE, TagVal::InlineU32(0))); // NewSubfileType = Full resolution
    tags.push((0x0100, TagVal::InlineU32(width)));
    tags.push((0x0101, TagVal::InlineU32(height)));
    {
        let mut bps = Vec::with_capacity(6);
        for _ in 0..3 {
            bps.extend_from_slice(&32_u16.to_le_bytes());
        }
        tags.push((0x0102, TagVal::Extra { typ: 3, count: 3, data: bps }));
    }
    tags.push((0x0103, TagVal::InlineU16(1))); // Compression = Uncompressed
    tags.push((0x0106, TagVal::InlineU16(34892))); // PhotometricInterpretation = LinearRaw
    push_ascii(&mut tags, 0x010F, PM_DOUBLE_EXPOSURE_MAKE);
    push_ascii(&mut tags, 0x0110, PM_DOUBLE_EXPOSURE_MODEL);
    let strip_offset_tag_idx = tags.len();
    tags.push((0x0111, TagVal::InlineU32(0))); // StripOffsets (patched below)
    tags.push((0x0112, TagVal::InlineU16(1))); // Orientation = Normal
    tags.push((0x0115, TagVal::InlineU16(3))); // SamplesPerPixel = 3
    tags.push((0x0116, TagVal::InlineU32(height))); // RowsPerStrip = height
    tags.push((0x0117, TagVal::InlineU32(pixel_byte_count))); // StripByteCounts
    tags.push((0x011C, TagVal::InlineU16(1))); // PlanarConfiguration = Chunky
    push_ascii(&mut tags, 0x0131, "Photon Meteor Double Exposure");
    {
        let mut sf = Vec::with_capacity(6);
        for _ in 0..3 {
            sf.extend_from_slice(&3_u16.to_le_bytes()); // IEEE Floating Point
        }
        tags.push((0x0153, TagVal::Extra { typ: 3, count: 3, data: sf }));
    }
    tags.push((0xC612, TagVal::InlineBytes4([1, 4, 0, 0]))); // DNGVersion 1.4.0.0
    tags.push((0xC613, TagVal::InlineBytes4([1, 4, 0, 0]))); // DNGBackwardVersion 1.4.0.0
    push_ascii(&mut tags, 0xC614, "Photon Meteor Double Exposure");
    {
        let mut bl = Vec::with_capacity(24);
        for _ in 0..3 {
            bl.extend_from_slice(&0_u32.to_le_bytes());
            bl.extend_from_slice(&1_u32.to_le_bytes());
        }
        tags.push((0xC61A, TagVal::Extra { typ: 5, count: 3, data: bl })); // BlackLevel = 0
    }
    {
        let mut wl = Vec::with_capacity(12);
        for _ in 0..3 {
            wl.extend_from_slice(&1_u32.to_le_bytes());
        }
        tags.push((0xC61D, TagVal::Extra { typ: 4, count: 3, data: wl })); // WhiteLevel = 1
    }
    {
        let mut ds = Vec::with_capacity(16);
        for _ in 0..2 {
            ds.extend_from_slice(&1_u32.to_le_bytes());
            ds.extend_from_slice(&1_u32.to_le_bytes());
        }
        tags.push((0xC61E, TagVal::Extra { typ: 5, count: 2, data: ds })); // DefaultScale = [1, 1]
    }
    {
        let mut dco = Vec::with_capacity(16);
        for _ in 0..2 {
            dco.extend_from_slice(&0_u32.to_le_bytes());
            dco.extend_from_slice(&1_u32.to_le_bytes());
        }
        tags.push((0xC61F, TagVal::Extra { typ: 5, count: 2, data: dco })); // DefaultCropOrigin = [0, 0]
    }
    {
        let mut dcs = Vec::with_capacity(16);
        dcs.extend_from_slice(&width.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        dcs.extend_from_slice(&height.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        tags.push((0xC620, TagVal::Extra { typ: 5, count: 2, data: dcs })); // DefaultCropSize = [w, h]
    }
    {
        let mut cm = Vec::with_capacity(72);
        for &v in &COLOR_MATRIX_1 {
            let num = (v * 10000.0).round() as i32;
            cm.extend_from_slice(&num.to_le_bytes());
            cm.extend_from_slice(&10000_i32.to_le_bytes());
        }
        tags.push((0xC621, TagVal::Extra { typ: 10, count: 9, data: cm })); // ColorMatrix1
    }
    {
        let mut asn = Vec::with_capacity(24);
        for _ in 0..3 {
            asn.extend_from_slice(&10000_u32.to_le_bytes());
            asn.extend_from_slice(&10000_u32.to_le_bytes());
        }
        tags.push((0xC628, TagVal::Extra { typ: 5, count: 3, data: asn })); // AsShotNeutral = [1,1,1]
    }
    {
        let mut be = Vec::with_capacity(8);
        let num = (baseline_ev as f64 * 10000.0).round() as i32;
        be.extend_from_slice(&num.to_le_bytes());
        be.extend_from_slice(&10000_i32.to_le_bytes());
        tags.push((0xC62A, TagVal::Extra { typ: 10, count: 1, data: be })); // BaselineExposure
    }
    tags.push((0xC65A, TagVal::InlineU16(21))); // CalibrationIlluminant1 = D65
    {
        let mut aa = Vec::with_capacity(16);
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&height.to_le_bytes());
        aa.extend_from_slice(&width.to_le_bytes());
        tags.push((0xC68D, TagVal::Extra { typ: 4, count: 4, data: aa })); // ActiveArea = [0, 0, h, w]
    }

    // Verify strictly ascending tag IDs
    debug_assert!(tags.windows(2).all(|w| w[0].0 < w[1].0));

    let ifd_offset: u32 = 8;
    let ifd_size: u32 = 2 + (tags.len() as u32) * 12 + 4;
    let mut extra_buf: Vec<u8> = Vec::new();
    let extra_base = ifd_offset + ifd_size;

    // Pre-compute extra data offsets so we know exact pixel_offset
    let mut entry_offsets: Vec<u32> = vec![0; tags.len()];
    for (idx, (_, val)) in tags.iter().enumerate() {
        if let TagVal::Extra { data, .. } = val {
            if data.len() > 4 {
                while (extra_base + extra_buf.len() as u32) % 4 != 0 {
                    extra_buf.push(0);
                }
                entry_offsets[idx] = extra_base + extra_buf.len() as u32;
                extra_buf.extend_from_slice(data);
            }
        }
    }
    // 16-byte align pixel payload for fast aligned reads
    while (extra_base + extra_buf.len() as u32) % 16 != 0 {
        extra_buf.push(0);
    }
    let pixel_offset = extra_base + extra_buf.len() as u32;
    tags[strip_offset_tag_idx].1 = TagVal::InlineU32(pixel_offset);

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Io(format!("create output dir failed: {e}")))?;
        }
    }
    let file = File::create(output_path)
        .map_err(|e| CoreError::Io(format!("create {} failed: {e}", output_path.display())))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);

    // TIFF Header
    writer.write_all(b"II").map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&42_u16.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&ifd_offset.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;

    // IFD0
    writer.write_all(&(tags.len() as u16).to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    for (idx, (tag_id, val)) in tags.iter().enumerate() {
        writer.write_all(&tag_id.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
        match val {
            TagVal::InlineU16(v) => {
                writer.write_all(&3_u16.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&1_u32.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&v.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&0_u16.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
            }
            TagVal::InlineU32(v) => {
                writer.write_all(&4_u16.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&1_u32.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&v.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
            }
            TagVal::InlineBytes4(b) => {
                writer.write_all(&1_u16.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&4_u32.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(b).map_err(|e| CoreError::Io(e.to_string()))?;
            }
            TagVal::Extra { typ, count, data } => {
                writer.write_all(&typ.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                writer.write_all(&count.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                if data.len() <= 4 {
                    let mut inline = [0_u8; 4];
                    inline[..data.len()].copy_from_slice(data);
                    writer.write_all(&inline).map_err(|e| CoreError::Io(e.to_string()))?;
                } else {
                    writer.write_all(&entry_offsets[idx].to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
                }
            }
        }
    }
    // Next IFD offset = 0
    writer.write_all(&0_u32.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    // Extra tag data + padding
    writer.write_all(&extra_buf).map_err(|e| CoreError::Io(e.to_string()))?;

    // Stream pixel rows as f32 LE normalized by 2^baseline_ev
    let row_bytes_len = (width as usize) * 12;
    let mut row_bytes = vec![0_u8; row_bytes_len];
    for row in linear_rec2020.chunks_exact(width as usize) {
        for (i, p) in row.iter().enumerate() {
            let r = if p[0].is_finite() { (p[0].max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let g = if p[1].is_finite() { (p[1].max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let b = if p[2].is_finite() { (p[2].max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let off = i * 12;
            row_bytes[off..off + 4].copy_from_slice(&r.to_le_bytes());
            row_bytes[off + 4..off + 8].copy_from_slice(&g.to_le_bytes());
            row_bytes[off + 8..off + 12].copy_from_slice(&b.to_le_bytes());
        }
        writer.write_all(&row_bytes).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
    Ok((baseline_ev, peak))
}

/// Writes a compliant Adobe DNG 1.4 32-bit IEEE float 3-channel LinearRaw `.pmdng` with an
/// embedded IFD0 8-bit sRGB preview thumbnail and optional EXIF metadata, storing the full-res
/// 3-channel Linear Rec.2020 float32 image in SubIFD (zero Bayer subsampling/zippering).
pub fn write_linear_float32_rec2020_dng_with_meta(
    output_path: &Path,
    width: u32,
    height: u32,
    linear_rec2020: &[[f32; 3]],
    exif_meta: Option<&PmdngExifMeta>,
) -> Result<(u32, u32, f32, f32), CoreError> {
    if width == 0 || height == 0 || linear_rec2020.len() != (width as usize) * (height as usize) {
        return Err(CoreError::Io("invalid image dimensions for float32 linear pmdng".into()));
    }

    let peak = linear_rec2020
        .par_iter()
        .map(|p| {
            let r = if p[0].is_finite() { p[0].max(0.0) } else { 0.0 };
            let g = if p[1].is_finite() { p[1].max(0.0) } else { 0.0 };
            let b = if p[2].is_finite() { p[2].max(0.0) } else { 0.0 };
            r.max(g.max(b))
        })
        .reduce(|| 0.0_f32, f32::max);

    let baseline_ev = if peak > 1.0 {
        (peak.log2() * 4.0).ceil() * 0.25
    } else {
        0.0
    };
    let norm_div = baseline_ev.exp2();
    let inv_norm = 1.0 / norm_div;

    const COLOR_MATRIX_1: [f64; 9] = [
        1.647338, -0.393567, -0.235996,
        -0.665645, 1.491071, 0.148966,
        0.044564, -0.078916, 0.903647,
    ];

    let pixel_byte_count: u32 = (width as u64)
        .checked_mul(height as u64)
        .and_then(|n| n.checked_mul(12))
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| CoreError::Io("linear pmdng image too large for 32-bit TIFF".into()))?;

    let (prev_w, prev_h, prev_rgb8) =
        build_rgb8_preview_from_linear_rec2020(linear_rec2020, width, height, 512);
    let prev_byte_count: u32 = prev_rgb8.len() as u32;

    enum TagVal {
        InlineU16(u16),
        InlineU32(u32),
        InlineBytes4([u8; 4]),
        Extra { typ: u16, count: u32, data: Vec<u8> },
    }

    let push_ascii = |tags: &mut Vec<(u16, TagVal)>, id: u16, s: &str| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        tags.push((id, TagVal::Extra { typ: 2, count: b.len() as u32, data: b }));
    };

    let make_str = exif_meta
        .and_then(|m| m.make.as_deref())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(PM_DOUBLE_EXPOSURE_MAKE);
    let model_str = exif_meta
        .and_then(|m| m.model.as_deref())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(PM_DOUBLE_EXPOSURE_MODEL);
    let software_str = exif_meta
        .and_then(|m| m.software.as_deref())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("Photon Meteor");
    let unique_model_str = if model_str.starts_with(make_str) {
        model_str.to_string()
    } else {
        format!("{make_str} {model_str}")
    };

    // IFD0: 8-bit sRGB preview + camera/DNG metadata + SubIFD pointer
    let mut tags: Vec<(u16, TagVal)> = Vec::with_capacity(28);
    tags.push((0x00FE, TagVal::InlineU32(1))); // NewSubfileType = Reduced-resolution preview
    tags.push((0x0100, TagVal::InlineU32(prev_w)));
    tags.push((0x0101, TagVal::InlineU32(prev_h)));
    {
        let mut bps = Vec::with_capacity(6);
        for _ in 0..3 {
            bps.extend_from_slice(&8_u16.to_le_bytes());
        }
        tags.push((0x0102, TagVal::Extra { typ: 3, count: 3, data: bps }));
    }
    tags.push((0x0103, TagVal::InlineU16(1))); // Compression = Uncompressed
    tags.push((0x0106, TagVal::InlineU16(2))); // PhotometricInterpretation = RGB
    push_ascii(&mut tags, 0x010F, make_str);
    push_ascii(&mut tags, 0x0110, model_str);
    let prev_strip_offset_tag_idx = tags.len();
    tags.push((0x0111, TagVal::InlineU32(0))); // StripOffsets (patched below)
    tags.push((0x0112, TagVal::InlineU16(1))); // Orientation = Normal
    tags.push((0x0115, TagVal::InlineU16(3))); // SamplesPerPixel = 3
    tags.push((0x0116, TagVal::InlineU32(prev_h)));
    tags.push((0x0117, TagVal::InlineU32(prev_byte_count)));
    tags.push((0x011C, TagVal::InlineU16(1))); // PlanarConfiguration = Chunky
    push_ascii(&mut tags, 0x0131, software_str);
    if let Some(dt) = exif_meta.and_then(|m| m.date_time.as_deref()).filter(|v| !v.trim().is_empty()) {
        push_ascii(&mut tags, 0x0132, dt);
    }
    let sub_ifd_tag_idx = tags.len();
    tags.push((0x014A, TagVal::InlineU32(0))); // SubIFDs pointer (patched below)

    let mut exif_tags: Vec<(u16, TagVal)> = Vec::new();
    if let Some(m) = exif_meta {
        if let Some(et) = m.exposure_time_s.filter(|v| v.is_finite() && *v > 0.0) {
            let (num, den): (u32, u32) = if et >= 1.0 {
                ((et * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32, 1000)
            } else {
                (1_000_000, ((1_000_000.0 / et).round().clamp(1.0, u32::MAX as f64)) as u32)
            };
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&num.to_le_bytes());
            b.extend_from_slice(&den.to_le_bytes());
            exif_tags.push((0x829A, TagVal::Extra { typ: 5, count: 1, data: b }));
        }
        if let Some(fn_val) = m.f_number.filter(|v| v.is_finite() && *v > 0.0) {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&((fn_val * 100.0).round().clamp(1.0, u32::MAX as f64) as u32).to_le_bytes());
            b.extend_from_slice(&100_u32.to_le_bytes());
            exif_tags.push((0x829D, TagVal::Extra { typ: 5, count: 1, data: b }));
        }
        if let Some(iso) = m.iso.filter(|&v| v > 0) {
            exif_tags.push((0x8827, TagVal::InlineU16(iso.min(u16::MAX as u32) as u16)));
        }
        if let Some(dt) = m.date_time.as_deref().filter(|v| !v.trim().is_empty()) {
            let mut b = dt.as_bytes().to_vec();
            b.push(0);
            exif_tags.push((0x9003, TagVal::Extra { typ: 2, count: b.len() as u32, data: b }));
        }
        if let Some(fl) = m.focal_length_mm.filter(|v| v.is_finite() && *v > 0.0) {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&((fl * 100.0).round().clamp(1.0, u32::MAX as f64) as u32).to_le_bytes());
            b.extend_from_slice(&100_u32.to_le_bytes());
            exif_tags.push((0x920A, TagVal::Extra { typ: 5, count: 1, data: b }));
        }
    }
    let exif_ifd_tag_idx = if !exif_tags.is_empty() {
        let idx = tags.len();
        tags.push((0x8769, TagVal::InlineU32(0)));
        Some(idx)
    } else {
        None
    };

    tags.push((0xC612, TagVal::InlineBytes4([1, 4, 0, 0])));
    tags.push((0xC613, TagVal::InlineBytes4([1, 4, 0, 0])));
    push_ascii(&mut tags, 0xC614, &unique_model_str);
    {
        let mut cm = Vec::with_capacity(72);
        for &v in &COLOR_MATRIX_1 {
            let num = (v * 10000.0).round() as i32;
            cm.extend_from_slice(&num.to_le_bytes());
            cm.extend_from_slice(&10000_i32.to_le_bytes());
        }
        tags.push((0xC621, TagVal::Extra { typ: 10, count: 9, data: cm }));
    }
    {
        let mut asn = Vec::with_capacity(24);
        for _ in 0..3 {
            asn.extend_from_slice(&10000_u32.to_le_bytes());
            asn.extend_from_slice(&10000_u32.to_le_bytes());
        }
        tags.push((0xC628, TagVal::Extra { typ: 5, count: 3, data: asn }));
    }
    {
        let mut be = Vec::with_capacity(8);
        let num = (baseline_ev as f64 * 10000.0).round() as i32;
        be.extend_from_slice(&num.to_le_bytes());
        be.extend_from_slice(&10000_i32.to_le_bytes());
        tags.push((0xC62A, TagVal::Extra { typ: 10, count: 1, data: be }));
    }
    tags.push((0xC65A, TagVal::InlineU16(21))); // D65
    debug_assert!(tags.windows(2).all(|w| w[0].0 < w[1].0));

    // SubIFD: Full-resolution 32-bit IEEE float 3-channel LinearRaw
    let mut sub_tags: Vec<(u16, TagVal)> = Vec::with_capacity(20);
    sub_tags.push((0x00FE, TagVal::InlineU32(0))); // Full resolution
    sub_tags.push((0x0100, TagVal::InlineU32(width)));
    sub_tags.push((0x0101, TagVal::InlineU32(height)));
    {
        let mut bps = Vec::with_capacity(6);
        for _ in 0..3 {
            bps.extend_from_slice(&32_u16.to_le_bytes());
        }
        sub_tags.push((0x0102, TagVal::Extra { typ: 3, count: 3, data: bps }));
    }
    sub_tags.push((0x0103, TagVal::InlineU16(1))); // Uncompressed
    sub_tags.push((0x0106, TagVal::InlineU16(34892))); // PhotometricInterpretation = LinearRaw
    let raw_strip_offset_tag_idx = sub_tags.len();
    sub_tags.push((0x0111, TagVal::InlineU32(0))); // StripOffsets (patched below)
    sub_tags.push((0x0115, TagVal::InlineU16(3))); // SamplesPerPixel = 3
    sub_tags.push((0x0116, TagVal::InlineU32(height)));
    sub_tags.push((0x0117, TagVal::InlineU32(pixel_byte_count)));
    sub_tags.push((0x011C, TagVal::InlineU16(1))); // Chunky
    {
        let mut sf = Vec::with_capacity(6);
        for _ in 0..3 {
            sf.extend_from_slice(&3_u16.to_le_bytes());
        }
        sub_tags.push((0x0153, TagVal::Extra { typ: 3, count: 3, data: sf })); // IEEE float
    }
    {
        let mut bl = Vec::with_capacity(24);
        for _ in 0..3 {
            bl.extend_from_slice(&0_u32.to_le_bytes());
            bl.extend_from_slice(&1_u32.to_le_bytes());
        }
        sub_tags.push((0xC61A, TagVal::Extra { typ: 5, count: 3, data: bl }));
    }
    {
        let mut wl = Vec::with_capacity(12);
        for _ in 0..3 {
            wl.extend_from_slice(&1_u32.to_le_bytes());
        }
        sub_tags.push((0xC61D, TagVal::Extra { typ: 4, count: 3, data: wl }));
    }
    {
        let mut ds = Vec::with_capacity(16);
        for _ in 0..2 {
            ds.extend_from_slice(&1_u32.to_le_bytes());
            ds.extend_from_slice(&1_u32.to_le_bytes());
        }
        sub_tags.push((0xC61E, TagVal::Extra { typ: 5, count: 2, data: ds }));
    }
    {
        let mut dco = Vec::with_capacity(16);
        for _ in 0..2 {
            dco.extend_from_slice(&0_u32.to_le_bytes());
            dco.extend_from_slice(&1_u32.to_le_bytes());
        }
        sub_tags.push((0xC61F, TagVal::Extra { typ: 5, count: 2, data: dco }));
    }
    {
        let mut dcs = Vec::with_capacity(16);
        dcs.extend_from_slice(&width.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        dcs.extend_from_slice(&height.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        sub_tags.push((0xC620, TagVal::Extra { typ: 5, count: 2, data: dcs }));
    }
    {
        let mut aa = Vec::with_capacity(16);
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&height.to_le_bytes());
        aa.extend_from_slice(&width.to_le_bytes());
        sub_tags.push((0xC68D, TagVal::Extra { typ: 4, count: 4, data: aa }));
    }
    debug_assert!(sub_tags.windows(2).all(|w| w[0].0 < w[1].0));

    let write_ifd_entries = |buf: &mut Vec<u8>, items: &[(u16, TagVal)], offs: &[u32]| {
        buf.extend_from_slice(&(items.len() as u16).to_le_bytes());
        for (i, (tag_id, val)) in items.iter().enumerate() {
            buf.extend_from_slice(&tag_id.to_le_bytes());
            match val {
                TagVal::InlineU16(v) => {
                    buf.extend_from_slice(&3_u16.to_le_bytes());
                    buf.extend_from_slice(&1_u32.to_le_bytes());
                    buf.extend_from_slice(&v.to_le_bytes());
                    buf.extend_from_slice(&0_u16.to_le_bytes());
                }
                TagVal::InlineU32(v) => {
                    buf.extend_from_slice(&4_u16.to_le_bytes());
                    buf.extend_from_slice(&1_u32.to_le_bytes());
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                TagVal::InlineBytes4(b) => {
                    buf.extend_from_slice(&1_u16.to_le_bytes());
                    buf.extend_from_slice(&4_u32.to_le_bytes());
                    buf.extend_from_slice(b);
                }
                TagVal::Extra { typ, count, data } => {
                    buf.extend_from_slice(&typ.to_le_bytes());
                    buf.extend_from_slice(&count.to_le_bytes());
                    if data.len() <= 4 {
                        let mut inline = [0_u8; 4];
                        inline[..data.len()].copy_from_slice(data);
                        buf.extend_from_slice(&inline);
                    } else {
                        buf.extend_from_slice(&offs[i].to_le_bytes());
                    }
                }
            }
        }
        buf.extend_from_slice(&0_u32.to_le_bytes());
    };

    let ifd_offset: u32 = 8;
    let ifd_size: u32 = 2 + (tags.len() as u32) * 12 + 4;
    let mut extra_buf: Vec<u8> = Vec::new();
    let extra_base = ifd_offset + ifd_size;

    let mut entry_offsets: Vec<u32> = vec![0; tags.len()];
    for (idx, (_, val)) in tags.iter().enumerate() {
        if let TagVal::Extra { data, .. } = val {
            if data.len() > 4 {
                while (extra_base + extra_buf.len() as u32) % 4 != 0 {
                    extra_buf.push(0);
                }
                entry_offsets[idx] = extra_base + extra_buf.len() as u32;
                extra_buf.extend_from_slice(data);
            }
        }
    }

    if let Some(eidx) = exif_ifd_tag_idx {
        while (extra_base + extra_buf.len() as u32) % 4 != 0 {
            extra_buf.push(0);
        }
        let exif_ifd_offset = extra_base + extra_buf.len() as u32;
        tags[eidx].1 = TagVal::InlineU32(exif_ifd_offset);

        let exif_ifd_size: u32 = 2 + (exif_tags.len() as u32) * 12 + 4;
        let exif_extra_base = exif_ifd_offset + exif_ifd_size;
        let mut exif_extra_buf: Vec<u8> = Vec::new();
        let mut exif_entry_offsets: Vec<u32> = vec![0; exif_tags.len()];
        for (i, (_, val)) in exif_tags.iter().enumerate() {
            if let TagVal::Extra { data, .. } = val {
                if data.len() > 4 {
                    while (exif_extra_base + exif_extra_buf.len() as u32) % 4 != 0 {
                        exif_extra_buf.push(0);
                    }
                    exif_entry_offsets[i] = exif_extra_base + exif_extra_buf.len() as u32;
                    exif_extra_buf.extend_from_slice(data);
                }
            }
        }
        write_ifd_entries(&mut extra_buf, &exif_tags, &exif_entry_offsets);
        extra_buf.extend_from_slice(&exif_extra_buf);
    }

    while (extra_base + extra_buf.len() as u32) % 4 != 0 {
        extra_buf.push(0);
    }
    let sub_ifd_offset = extra_base + extra_buf.len() as u32;
    tags[sub_ifd_tag_idx].1 = TagVal::InlineU32(sub_ifd_offset);

    let sub_ifd_size: u32 = 2 + (sub_tags.len() as u32) * 12 + 4;
    let sub_extra_base = sub_ifd_offset + sub_ifd_size;
    let mut sub_extra_buf: Vec<u8> = Vec::new();
    let mut sub_entry_offsets: Vec<u32> = vec![0; sub_tags.len()];
    for (i, (_, val)) in sub_tags.iter().enumerate() {
        if let TagVal::Extra { data, .. } = val {
            if data.len() > 4 {
                while (sub_extra_base + sub_extra_buf.len() as u32) % 4 != 0 {
                    sub_extra_buf.push(0);
                }
                sub_entry_offsets[i] = sub_extra_base + sub_extra_buf.len() as u32;
                sub_extra_buf.extend_from_slice(data);
            }
        }
    }
    while (sub_extra_base + sub_extra_buf.len() as u32) % 4 != 0 {
        sub_extra_buf.push(0);
    }
    let prev_strip_offset = sub_extra_base + sub_extra_buf.len() as u32;
    tags[prev_strip_offset_tag_idx].1 = TagVal::InlineU32(prev_strip_offset);

    let mut raw_strip_offset = prev_strip_offset + prev_byte_count;
    let pad_before_raw = ((16 - (raw_strip_offset % 16)) % 16) as usize;
    raw_strip_offset += pad_before_raw as u32;
    sub_tags[raw_strip_offset_tag_idx].1 = TagVal::InlineU32(raw_strip_offset);

    write_ifd_entries(&mut extra_buf, &sub_tags, &sub_entry_offsets);
    extra_buf.extend_from_slice(&sub_extra_buf);

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Io(format!("create output dir failed: {e}")))?;
        }
    }
    let file = File::create(output_path)
        .map_err(|e| CoreError::Io(format!("create {} failed: {e}", output_path.display())))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);

    let mut header_and_ifd0: Vec<u8> = Vec::with_capacity((ifd_offset + ifd_size) as usize);
    header_and_ifd0.extend_from_slice(b"II");
    header_and_ifd0.extend_from_slice(&42_u16.to_le_bytes());
    header_and_ifd0.extend_from_slice(&ifd_offset.to_le_bytes());
    write_ifd_entries(&mut header_and_ifd0, &tags, &entry_offsets);

    writer.write_all(&header_and_ifd0).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&extra_buf).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&prev_rgb8).map_err(|e| CoreError::Io(e.to_string()))?;
    if pad_before_raw > 0 {
        writer.write_all(&vec![0_u8; pad_before_raw]).map_err(|e| CoreError::Io(e.to_string()))?;
    }

    let row_bytes_len = (width as usize) * 12;
    let mut row_bytes = vec![0_u8; row_bytes_len];
    for row in linear_rec2020.chunks_exact(width as usize) {
        for (i, p) in row.iter().enumerate() {
            let r = if p[0].is_finite() { (p[0].max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let g = if p[1].is_finite() { (p[1].max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let b = if p[2].is_finite() { (p[2].max(0.0) * inv_norm).clamp(0.0, 1.0) } else { 0.0 };
            let off = i * 12;
            row_bytes[off..off + 4].copy_from_slice(&r.to_le_bytes());
            row_bytes[off + 4..off + 8].copy_from_slice(&g.to_le_bytes());
            row_bytes[off + 8..off + 12].copy_from_slice(&b.to_le_bytes());
        }
        writer.write_all(&row_bytes).map_err(|e| CoreError::Io(e.to_string()))?;
    }

    let frame_count = exif_meta.and_then(|m| m.merged_frame_count).unwrap_or(1);
    writer.write_all(b"PMHDRv3\0").map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&baseline_ev.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&frame_count.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
    Ok((width, height, baseline_ev, peak))
}

/// Fast lossless decoder for Photon Meteor 32-bit IEEE float 3-channel LinearRaw Rec.2020 `.pmdng`.
/// Restores `BaselineExposure` directly without any highlight clipping so >1.0 HDR energy survives
/// editing and repeated double-exposure merges.
pub(crate) fn try_decode_pm_linear_float32_dng(
    path: &Path,
    max_long_edge: Option<u32>,
    bin: u32,
) -> Option<DecodedImage> {
    let mut file = File::open(path).ok()?;
    let mut hdr = [0_u8; 8];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..2] != b"II" || u16::from_le_bytes([hdr[2], hdr[3]]) != 42 {
        return None;
    }
    let ifd0_off = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
    file.seek(SeekFrom::Start(ifd0_off)).ok()?;
    let mut cnt_buf = [0_u8; 2];
    file.read_exact(&mut cnt_buf).ok()?;
    let count = u16::from_le_bytes(cnt_buf) as usize;
    if count == 0 || count > 256 {
        return None;
    }
    let mut entries_raw = vec![0_u8; count * 12];
    file.read_exact(&mut entries_raw).ok()?;

    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut compression: u16 = 0;
    let mut photometric: u16 = 0;
    let mut samples_per_pixel: u16 = 0;
    let mut planar_config: u16 = 1;
    let mut strip_offset: u64 = 0;
    let mut strip_byte_count: u64 = 0;
    let mut bps_entry: Option<(u16, u32, [u8; 4])> = None;
    let mut sf_entry: Option<(u16, u32, [u8; 4])> = None;
    let mut make_entry: Option<(u32, [u8; 4])> = None;
    let mut model_entry: Option<(u32, [u8; 4])> = None;
    let mut baseline_ev_entry: Option<(u32, [u8; 4])> = None;
    let mut sub_ifd_off: Option<u64> = None;

    for chunk in entries_raw.chunks_exact(12) {
        let tag = u16::from_le_bytes([chunk[0], chunk[1]]);
        let typ = u16::from_le_bytes([chunk[2], chunk[3]]);
        let cnt = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let val_bytes = [chunk[8], chunk[9], chunk[10], chunk[11]];
        let val_u16 = u16::from_le_bytes([chunk[8], chunk[9]]);
        let val_u32 = u32::from_le_bytes(val_bytes);
        match tag {
            0x0100 => width = if typ == 3 { val_u16 as u32 } else { val_u32 },
            0x0101 => height = if typ == 3 { val_u16 as u32 } else { val_u32 },
            0x0102 => bps_entry = Some((typ, cnt, val_bytes)),
            0x0103 => compression = val_u16,
            0x0106 => photometric = val_u16,
            0x010F => make_entry = Some((cnt, val_bytes)),
            0x0110 => model_entry = Some((cnt, val_bytes)),
            0x0111 if cnt == 1 => strip_offset = val_u32 as u64,
            0x0115 => samples_per_pixel = val_u16,
            0x0117 if cnt == 1 => strip_byte_count = val_u32 as u64,
            0x011C => planar_config = val_u16,
            0x014A if cnt == 1 && val_u32 > 0 => sub_ifd_off = Some(val_u32 as u64),
            0x0153 => sf_entry = Some((typ, cnt, val_bytes)),
            0xC62A if typ == 10 && cnt == 1 => baseline_ev_entry = Some((cnt, val_bytes)),
            _ => {}
        }
    }

    // If IFD0 holds an 8-bit preview thumbnail, follow SubIFD for the full-res 3-ch LinearRaw image.
    if photometric != 34892 {
        if let Some(sub_off) = sub_ifd_off {
            file.seek(SeekFrom::Start(sub_off)).ok()?;
            let mut sub_cnt_buf = [0_u8; 2];
            file.read_exact(&mut sub_cnt_buf).ok()?;
            let sub_count = u16::from_le_bytes(sub_cnt_buf) as usize;
            if sub_count == 0 || sub_count > 256 {
                return None;
            }
            let mut sub_raw = vec![0_u8; sub_count * 12];
            file.read_exact(&mut sub_raw).ok()?;
            width = 0;
            height = 0;
            compression = 0;
            photometric = 0;
            samples_per_pixel = 0;
            planar_config = 1;
            strip_offset = 0;
            strip_byte_count = 0;
            bps_entry = None;
            sf_entry = None;
            for chunk in sub_raw.chunks_exact(12) {
                let tag = u16::from_le_bytes([chunk[0], chunk[1]]);
                let typ = u16::from_le_bytes([chunk[2], chunk[3]]);
                let cnt = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                let val_bytes = [chunk[8], chunk[9], chunk[10], chunk[11]];
                let val_u16 = u16::from_le_bytes([chunk[8], chunk[9]]);
                let val_u32 = u32::from_le_bytes(val_bytes);
                match tag {
                    0x0100 => width = if typ == 3 { val_u16 as u32 } else { val_u32 },
                    0x0101 => height = if typ == 3 { val_u16 as u32 } else { val_u32 },
                    0x0102 => bps_entry = Some((typ, cnt, val_bytes)),
                    0x0103 => compression = val_u16,
                    0x0106 => photometric = val_u16,
                    0x0111 if cnt == 1 => strip_offset = val_u32 as u64,
                    0x0115 => samples_per_pixel = val_u16,
                    0x0117 if cnt == 1 => strip_byte_count = val_u32 as u64,
                    0x011C => planar_config = val_u16,
                    0x0153 => sf_entry = Some((typ, cnt, val_bytes)),
                    _ => {}
                }
            }
        }
    }

    if width == 0
        || height == 0
        || compression != 1
        || photometric != 34892
        || samples_per_pixel != 3
        || planar_config != 1
        || strip_offset == 0
    {
        return None;
    }

    // Check BitsPerSample == [32, 32, 32] and SampleFormat == [3, 3, 3]
    let read_3_u16 = |file: &mut File, entry: Option<(u16, u32, [u8; 4])>| -> Option<[u16; 3]> {
        let (typ, cnt, val_bytes) = entry?;
        if typ != 3 || cnt != 3 {
            return None;
        }
        let off = u32::from_le_bytes(val_bytes) as u64;
        file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = [0_u8; 6];
        file.read_exact(&mut buf).ok()?;
        Some([
            u16::from_le_bytes([buf[0], buf[1]]),
            u16::from_le_bytes([buf[2], buf[3]]),
            u16::from_le_bytes([buf[4], buf[5]]),
        ])
    };
    if read_3_u16(&mut file, bps_entry)? != [32, 32, 32] {
        return None;
    }
    if read_3_u16(&mut file, sf_entry)? != [3, 3, 3] {
        return None;
    }

    let read_ascii = |file: &mut File, entry: Option<(u32, [u8; 4])>| -> Option<String> {
        let (cnt, val_bytes) = entry?;
        if cnt == 0 || cnt > 256 {
            return None;
        }
        let mut buf = vec![0_u8; cnt as usize];
        if cnt <= 4 {
            buf.copy_from_slice(&val_bytes[..cnt as usize]);
        } else {
            let off = u32::from_le_bytes(val_bytes) as u64;
            file.seek(SeekFrom::Start(off)).ok()?;
            file.read_exact(&mut buf).ok()?;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        String::from_utf8(buf).ok()
    };

    let make = read_ascii(&mut file, make_entry)?;
    if make != PM_DOUBLE_EXPOSURE_MAKE {
        return None;
    }
    let model = read_ascii(&mut file, model_entry).unwrap_or_else(|| PM_DOUBLE_EXPOSURE_MODEL.to_string());

    let baseline_ev = if let Some((_, val_bytes)) = baseline_ev_entry {
        let off = u32::from_le_bytes(val_bytes) as u64;
        if file.seek(SeekFrom::Start(off)).is_ok() {
            let mut b = [0_u8; 8];
            if file.read_exact(&mut b).is_ok() {
                let num = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let den = i32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                if den != 0 {
                    num as f32 / den as f32
                } else {
                    0.0
                }
            } else {
                0.0
            }
        } else {
            0.0
        }
    } else {
        0.0
    };
    let gain = baseline_ev.exp2();

    let expected_bytes = (width as u64) * (height as u64) * 12;
    if strip_byte_count < expected_bytes {
        return None;
    }

    let bin_u32 = bin.clamp(1, 4);
    let row_stride = (width as u64) * 12;

    // Fast strided row-seek path for ANY preview / thumbnail where target long edge < source long edge.
    // Works for both bin == 1 and bin > 1 without allocating full-resolution buffers (< 4 MB RAM, ~10-20 ms).
    if let Some(limit) = max_long_edge {
        let eff_w = if bin_u32 > 1 { (width / bin_u32).max(1) } else { width };
        let eff_h = if bin_u32 > 1 { (height / bin_u32).max(1) } else { height };
        let eff_long = eff_w.max(eff_h);
        if limit > 0 && eff_long > limit {
            let scale = limit as f32 / eff_long as f32;
            let nw = (eff_w as f32 * scale).round().max(1.0) as u32;
            let nh = (eff_h as f32 * scale).round().max(1.0) as u32;
            // Bilinear row-pair downsampling in linear Rec.2020: keeps RAM tiny (2 row buffers)
            // while preserving smooth anti-aliased diagonal edges at all preview sizes.
            let mut row_buf0 = vec![0_u8; row_stride as usize];
            let mut row_buf1 = vec![0_u8; row_stride as usize];
            let mut cached_y0: Option<u32> = None;
            let mut cached_y1: Option<u32> = None;
            let read_px = |buf: &[u8], sx: usize| -> [f32; 3] {
                let off = sx * 12;
                let r = f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
                let g = f32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
                let b = f32::from_le_bytes([buf[off + 8], buf[off + 9], buf[off + 10], buf[off + 11]]);
                [
                    if r.is_finite() { r.max(0.0) } else { 0.0 },
                    if g.is_finite() { g.max(0.0) } else { 0.0 },
                    if b.is_finite() { b.max(0.0) } else { 0.0 },
                ]
            };
            let mut out = vec![[0.0_f32; 3]; (nw as usize) * (nh as usize)];
            for oy in 0..nh {
                let fy = ((oy as f32 + 0.5) * height as f32 / nh as f32 - 0.5)
                    .clamp(0.0, (height - 1) as f32);
                let sy0 = fy.floor() as u32;
                let sy1 = (sy0 + 1).min(height - 1);
                let wy = fy - sy0 as f32;
                if cached_y0 != Some(sy0) {
                    if cached_y1 == Some(sy0) {
                        std::mem::swap(&mut row_buf0, &mut row_buf1);
                        std::mem::swap(&mut cached_y0, &mut cached_y1);
                    } else {
                        file.seek(SeekFrom::Start(strip_offset + sy0 as u64 * row_stride))
                            .ok()?;
                        file.read_exact(&mut row_buf0).ok()?;
                        cached_y0 = Some(sy0);
                    }
                }
                if sy1 != sy0 && cached_y1 != Some(sy1) {
                    file.seek(SeekFrom::Start(strip_offset + sy1 as u64 * row_stride))
                        .ok()?;
                    file.read_exact(&mut row_buf1).ok()?;
                    cached_y1 = Some(sy1);
                }
                let r1_slice: &[u8] = if sy1 == sy0 { &row_buf0 } else { &row_buf1 };
                let dst_row =
                    &mut out[(oy as usize) * (nw as usize)..(oy as usize + 1) * (nw as usize)];
                for ox in 0..nw {
                    let fx = ((ox as f32 + 0.5) * width as f32 / nw as f32 - 0.5)
                        .clamp(0.0, (width - 1) as f32);
                    let sx0 = fx.floor() as usize;
                    let sx1 = (sx0 + 1).min((width - 1) as usize);
                    let wx = fx - sx0 as f32;
                    let p00 = read_px(&row_buf0, sx0);
                    let p10 = read_px(&row_buf0, sx1);
                    let p01 = read_px(r1_slice, sx0);
                    let p11 = read_px(r1_slice, sx1);
                    let w00 = (1.0 - wx) * (1.0 - wy);
                    let w10 = wx * (1.0 - wy);
                    let w01 = (1.0 - wx) * wy;
                    let w11 = wx * wy;
                    dst_row[ox as usize] = [
                        (p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11) * gain,
                        (p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11) * gain,
                        (p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11) * gain,
                    ];
                }
            }
            return Some(DecodedImage {
                width: nw,
                height: nh,
                linear_rec2020: out,
                is_raw: true,
                camera_make: Some(make),
                camera_model: Some(model),
                distortion: None,
                detected_color_space: Some(OutputColorSpace::Rec2020),
            });
        }
    }

    // Chunked streaming read path (zero full-file raw_bytes double-allocation!).
    file.seek(SeekFrom::Start(strip_offset)).ok()?;
    let (mut fw, mut fh, mut pixels) = if bin_u32 > 1 {
        let b = bin_u32 as usize;
        let bw = (width / bin_u32).max(1);
        let bh = (height / bin_u32).max(1);
        let inv_area = 1.0 / (bin_u32 * bin_u32) as f32;
        let mut binned = vec![[0.0_f32; 3]; (bw as usize) * (bh as usize)];
        // Read `b` source rows per output binned row (or groups of 16 binned rows)
        let group_bins: usize = 16;
        let mut chunk_buf = vec![0_u8; group_bins * b * (row_stride as usize)];
        let mut by_start: usize = 0;
        while by_start < bh as usize {
            let cur_bins = (bh as usize - by_start).min(group_bins);
            let cur_src_rows = cur_bins * b;
            let cur_bytes = cur_src_rows * (row_stride as usize);
            file.read_exact(&mut chunk_buf[..cur_bytes]).ok()?;
            let dst_slice = &mut binned[by_start * (bw as usize)..(by_start + cur_bins) * (bw as usize)];
            dst_slice
                .par_chunks_mut(bw as usize)
                .enumerate()
                .for_each(|(local_by, out_row)| {
                    for bx in 0..bw as usize {
                        let mut acc = [0.0_f32; 3];
                        for dy in 0..b {
                            let row_base = (local_by * b + dy) * (row_stride as usize);
                            for dx in 0..b {
                                let off = row_base + (bx * b + dx) * 12;
                                let r = f32::from_le_bytes([
                                    chunk_buf[off],
                                    chunk_buf[off + 1],
                                    chunk_buf[off + 2],
                                    chunk_buf[off + 3],
                                ]);
                                let g = f32::from_le_bytes([
                                    chunk_buf[off + 4],
                                    chunk_buf[off + 5],
                                    chunk_buf[off + 6],
                                    chunk_buf[off + 7],
                                ]);
                                let bl = f32::from_le_bytes([
                                    chunk_buf[off + 8],
                                    chunk_buf[off + 9],
                                    chunk_buf[off + 10],
                                    chunk_buf[off + 11],
                                ]);
                                if r.is_finite() {
                                    acc[0] += r.max(0.0);
                                }
                                if g.is_finite() {
                                    acc[1] += g.max(0.0);
                                }
                                if bl.is_finite() {
                                    acc[2] += bl.max(0.0);
                                }
                            }
                        }
                        let s = inv_area * gain;
                        out_row[bx] = [acc[0] * s, acc[1] * s, acc[2] * s];
                    }
                });
            by_start += cur_bins;
        }
        (bw, bh, binned)
    } else {
        let mut full = vec![[0.0_f32; 3]; (width as usize) * (height as usize)];
        let chunk_rows: usize = 64;
        let mut chunk_buf = vec![0_u8; chunk_rows * (row_stride as usize)];
        let mut y_start: usize = 0;
        while y_start < height as usize {
            let cur_rows = (height as usize - y_start).min(chunk_rows);
            let cur_bytes = cur_rows * (row_stride as usize);
            file.read_exact(&mut chunk_buf[..cur_bytes]).ok()?;
            let dst_slice =
                &mut full[y_start * (width as usize)..(y_start + cur_rows) * (width as usize)];
            dst_slice
                .par_iter_mut()
                .zip(chunk_buf[..cur_bytes].par_chunks_exact(12))
                .for_each(|(dst, c)| {
                    let r = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    let g = f32::from_le_bytes([c[4], c[5], c[6], c[7]]);
                    let b = f32::from_le_bytes([c[8], c[9], c[10], c[11]]);
                    *dst = [
                        (if r.is_finite() { r.max(0.0) } else { 0.0 }) * gain,
                        (if g.is_finite() { g.max(0.0) } else { 0.0 }) * gain,
                        (if b.is_finite() { b.max(0.0) } else { 0.0 }) * gain,
                    ];
                });
            y_start += cur_rows;
        }
        (width, height, full)
    };

    if let Some(limit) = max_long_edge {
        let long = fw.max(fh);
        if limit > 0 && long > limit {
            let scale = limit as f32 / long as f32;
            let nw = (fw as f32 * scale).round().max(1.0) as u32;
            let nh = (fh as f32 * scale).round().max(1.0) as u32;
            pixels = resize_linear_bilinear_pub(&pixels, fw, fh, nw, nh);
            fw = nw;
            fh = nh;
        }
    }

    Some(DecodedImage {
        width: fw,
        height: fh,
        linear_rec2020: pixels,
        is_raw: true,
        camera_make: Some(make),
        camera_model: Some(model),
        distortion: None,
        detected_color_space: Some(OutputColorSpace::Rec2020),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::inspect_image_metadata;
    use crate::schema::CurvePoint;

    fn make_solid(w: u32, h: u32, rgb: [f32; 3]) -> DecodedImage {
        DecodedImage {
            width: w,
            height: h,
            linear_rec2020: vec![rgb; (w * h) as usize],
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: Some(OutputColorSpace::Rec2020),
        }
    }

    #[test]
    fn direct_energy_sum_no_pre_halving_and_float32_pmdng_roundtrip() {
        let dir = std::env::temp_dir().join("pm_de_test_roundtrip");
        let _ = std::fs::create_dir_all(&dir);
        let p_a = dir.join("primary.pmdng");
        let p_b = dir.join("secondary.pmdng");
        let p_out = dir.join("merged.pmdng");

        // Primary = 0.8 linear, Secondary = 0.7 linear => Direct sum = 1.5 (> 1.0 HDR!)
        write_linear_float32_rec2020_dng(&p_a, 32, 24, &vec![[0.8, 0.4, 0.2]; 32 * 24]).unwrap();
        write_linear_float32_rec2020_dng(&p_b, 32, 24, &vec![[0.7, 0.9, 0.5]; 32 * 24]).unwrap();

        let params = DoubleExposureParams {
            feather: 0.0,
            ..DoubleExposureParams::default()
        };
        let report = merge_double_exposure_to_pmdng(&p_a, &p_b, &p_out, &params).unwrap();
        assert!(report.ok);
        assert_eq!((report.width, report.height), (32, 24));
        assert!(report.baseline_exposure_ev > 0.0, "expected >0 EV headroom for 1.5 peak");

        // Verify output is single-channel Bayer CFA 32-bit float (1/3 size of 3-ch LinearRaw)
        let out_bytes = std::fs::metadata(&p_out).unwrap().len();
        let single_ch_payload = 32_u64 * 24 * 4;
        assert!(
            out_bytes > single_ch_payload && out_bytes < single_ch_payload + 4096,
            "expected ~1ch float32 CFA size (~{}B), got {}B",
            single_ch_payload,
            out_bytes
        );

        // Verify metadata inspection works on merged .pmdng
        let meta = inspect_image_metadata(&p_out).unwrap();
        assert_eq!((meta.width, meta.height), (32, 24));
        assert!(meta.is_raw);

        // Verify lossless decode restores >1.0 HDR values without clipping
        let decoded = decode_image_file(&p_out, None).unwrap();
        assert_eq!((decoded.width, decoded.height), (32, 24));
        let center = decoded.linear_rec2020[12 * 32 + 16];
        assert!((center[0] - 1.5).abs() < 1e-3, "R expected 1.5, got {}", center[0]);
        assert!((center[1] - 1.3).abs() < 1e-3, "G expected 1.3, got {}", center[1]);
        assert!((center[2] - 0.7).abs() < 1e-3, "B expected 0.7, got {}", center[2]);

        // Verify merged .pmdng can be reused in another double exposure merge!
        let p_out2 = dir.join("merged2.pmdng");
        let report2 = merge_double_exposure_to_pmdng(&p_out, &p_b, &p_out2, &params).unwrap();
        assert!(report2.ok);
        let decoded2 = decode_image_file(&p_out2, None).unwrap();
        let center2 = decoded2.linear_rec2020[12 * 32 + 16];
        assert!((center2[0] - 2.2).abs() < 2e-3, "R2 expected 2.2, got {}", center2[0]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn feather_flip_curve_and_quarter_turns_work() {
        // 4x2 asymmetric primary to test quarter_turns=1 => 2x4
        let mut p_pix = vec![[0.1, 0.1, 0.1]; 8];
        p_pix[0] = [0.5, 0.0, 0.0]; // top-left
        let (rw, rh, rot) = rotate_rec2020_quarter_turns(&p_pix, 4, 2, 1);
        assert_eq!((rw, rh), (2, 4));
        // 90 deg CW moves top-left (0,0) to top-right (1,0)
        assert!((rot[1][0] - 0.5).abs() < 1e-6);

        // Asymmetric secondary: left half bright, right half dark; flip_x swaps them
        let mut sec_pix = vec![[0.0, 0.0, 0.0]; 20 * 20];
        for y in 0..20 {
            for x in 0..10 {
                sec_pix[y * 20 + x] = [1.0, 1.0, 1.0];
            }
        }
        let primary = make_solid(20, 20, [0.0, 0.0, 0.0]);
        let secondary = DecodedImage {
            width: 20,
            height: 20,
            linear_rec2020: sec_pix,
            is_raw: true,
            camera_make: None,
            camera_model: None,
            distortion: None,
            detected_color_space: Some(OutputColorSpace::Rec2020),
        };
        let params_flipped = DoubleExposureParams {
            flip_x: true,
            feather: 0.1,
            // +1 EV shift on curve_b
            curve_b: Curve1D {
                points: vec![
                    CurvePoint { x: -6.0, y: -5.0 },
                    CurvePoint { x: 6.0, y: 7.0 },
                ],
            },
            ..DoubleExposureParams::default()
        };
        let blended = blend_linear_rec2020(
            &primary.linear_rec2020,
            20,
            20,
            &secondary.linear_rec2020,
            20,
            20,
            &params_flipped,
            false,
        );
        // After flip_x, right side (x=15, y=10) should be ~2.0, left side (x=4, y=10) ~0.0
        assert!(blended[10 * 20 + 15][0] > 1.8, "flipped bright side got {}", blended[10 * 20 + 15][0]);
        assert!(blended[10 * 20 + 4][0] < 0.05, "flipped dark side got {}", blended[10 * 20 + 4][0]);
        // Edge pixel (x=19, y=10) should be feathered lower than interior
        assert!(blended[10 * 20 + 19][0] < blended[10 * 20 + 15][0]);

        // Verify clockwise rotation_deg: +90 deg maps left-half bright secondary -> top-half bright
        let params_rot90 = DoubleExposureParams {
            rotation_deg: 90.0,
            feather: 0.0,
            ..DoubleExposureParams::default()
        };
        let rot90 = blend_linear_rec2020(
            &primary.linear_rec2020,
            20,
            20,
            &secondary.linear_rec2020,
            20,
            20,
            &params_rot90,
            false,
        );
        assert!(rot90[4 * 20 + 10][0] > 0.9, "top half should be bright after +90 deg, got {}", rot90[4 * 20 + 10][0]);
        assert!(rot90[15 * 20 + 10][0] < 0.05, "bottom half should be dark after +90 deg, got {}", rot90[15 * 20 + 10][0]);

        // Verify counter-clockwise rotation_deg: -90 deg maps left-half bright -> bottom-half bright
        let params_rot_m90 = DoubleExposureParams {
            rotation_deg: -90.0,
            feather: 0.0,
            ..DoubleExposureParams::default()
        };
        let rot_m90 = blend_linear_rec2020(
            &primary.linear_rec2020,
            20,
            20,
            &secondary.linear_rec2020,
            20,
            20,
            &params_rot_m90,
            false,
        );
        assert!(rot_m90[15 * 20 + 10][0] > 0.9, "bottom half should be bright after -90 deg, got {}", rot_m90[15 * 20 + 10][0]);
        assert!(rot_m90[4 * 20 + 10][0] < 0.05, "top half should be dark after -90 deg, got {}", rot_m90[4 * 20 + 10][0]);

        // Preview render produces valid RGBA8
        let session = DoubleExposureSession::from_decoded(primary, secondary, 0, 0);
        let (pw, ph, rgba) = session.render_preview_rgba(&params_flipped);
        assert_eq!((pw, ph), (20, 20));
        assert_eq!(rgba.len(), 20 * 20 * 4);
    }

    #[test]
    fn chained_3_gen_streaming_and_preview_decode() {
        use crate::decode::decode_image_file_with_binning;

        let dir = std::env::temp_dir().join("pm_de_test_chained3");
        let _ = std::fs::create_dir_all(&dir);
        let p_a = dir.join("a.pmdng");
        let p_b = dir.join("b.pmdng");
        let p_c = dir.join("c.pmdng");
        let de1 = dir.join("de1.pmdng");
        let de2 = dir.join("de2.pmdng");
        let de3 = dir.join("de3.pmdng");

        write_linear_float32_rec2020_dng(&p_a, 64, 48, &vec![[0.6, 0.3, 0.2]; 64 * 48]).unwrap();
        write_linear_float32_rec2020_dng(&p_b, 64, 48, &vec![[0.5, 0.7, 0.4]; 64 * 48]).unwrap();
        write_linear_float32_rec2020_dng(&p_c, 64, 48, &vec![[0.9, 0.2, 0.8]; 64 * 48]).unwrap();

        let params = DoubleExposureParams {
            feather: 0.0,
            ..DoubleExposureParams::default()
        };
        merge_double_exposure_to_pmdng(&p_a, &p_b, &de1, &params).unwrap();
        merge_double_exposure_to_pmdng(&de1, &p_c, &de2, &params).unwrap();
        merge_double_exposure_to_pmdng(&de2, &p_a, &de3, &params).unwrap();

        // Full streaming decode: A+B+C+A = [2.6, 1.5, 1.6]
        let full = decode_image_file_with_binning(&de3, None, 1).unwrap();
        assert_eq!((full.width, full.height), (64, 48));
        let px = full.linear_rec2020[24 * 64 + 32];
        assert!((px[0] - 2.6).abs() < 5e-3, "R expected 2.6, got {}", px[0]);
        assert!((px[1] - 1.5).abs() < 5e-3, "G expected 1.5, got {}", px[1]);
        assert!((px[2] - 1.6).abs() < 5e-3, "B expected 1.6, got {}", px[2]);

        // Streaming bin2x2 decode: 32x24 preserving exact values
        let binned = decode_image_file_with_binning(&de3, None, 2).unwrap();
        assert_eq!((binned.width, binned.height), (32, 24));
        let bpx = binned.linear_rec2020[12 * 32 + 16];
        assert!((bpx[0] - 2.6).abs() < 5e-3, "binned R expected 2.6, got {}", bpx[0]);

        // Strided preview decode with bin=2 and max_long_edge=20
        let prev = decode_image_file_with_binning(&de3, Some(20), 2).unwrap();
        assert_eq!(prev.width.max(prev.height), 20);
        let ppx = prev.linear_rec2020[(prev.height as usize / 2) * (prev.width as usize) + (prev.width as usize / 2)];
        assert!((ppx[0] - 2.6).abs() < 5e-3, "preview R expected 2.6, got {}", ppx[0]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::curve::{bake_curve_lut, ExtrapolationMode};
use crate::decode::decode_image_file;
use crate::double_exposure::rotate_rec2020_quarter_turns;
use crate::schema::{Curve1D, CurvePoint};
use crate::spectral::{rec2020_to_spectrum, spectrum_to_rec2020, NUM_BANDS};
use crate::CoreError;

pub const CURVE_X_MIN: f32 = -6.0;
pub const CURVE_X_MAX: f32 = 6.0;
pub const CURVE_LUT_SAMPLES: usize = 1025;
pub const RESTORE_LUT_X_MIN: f32 = -16.0;
pub const RESTORE_LUT_X_MAX: f32 = 16.0;
pub const RESTORE_LUT_SAMPLES: usize = CURVE_LUT_SAMPLES;
const PREVIEW_LATITUDE_STOPS: f32 = 12.0;
const EXPORT_STRIP_ROWS: u32 = 256;
pub const MAX_RE_PLATES: usize = 50;
pub const MAX_RE_GROUP_DEPTH: usize = 3;

fn default_scale() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}
fn default_strength() -> f32 {
    1.0
}
fn default_group_mask_strength() -> f32 {
    0.95
}
pub fn default_energy_curve() -> Curve1D {
    Curve1D {
        points: vec![
            CurvePoint { x: CURVE_X_MIN, y: CURVE_X_MIN },
            CurvePoint { x: 0.0, y: 0.0 },
            CurvePoint { x: CURVE_X_MAX, y: CURVE_X_MAX },
        ],
    }
}
fn default_absorption_curve() -> Curve1D {
    Curve1D {
        points: vec![
            CurvePoint { x: 380.0, y: 0.0 },
            CurvePoint { x: 580.0, y: 0.0 },
            CurvePoint { x: 780.0, y: 0.0 },
        ],
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RePolygonVertex {
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub smooth: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReMaskSpec {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Closed polygon/spline cutout vertices in normalized canvas coordinates (0..1).
    #[serde(default)]
    pub vertices: Vec<RePolygonVertex>,
    /// Mask opacity / strength in [0.0, 1.0].
    #[serde(default = "default_strength")]
    pub strength: f32,
    /// Normalized inward feather strength in [0.0, 1.0] (adaptive to cutout inscribed radius).
    #[serde(default)]
    pub feather_in: f32,
    /// Normalized outward feather strength in [0.0, 1.0] (adaptive to full canvas reach).
    #[serde(default)]
    pub feather_out: f32,
    /// Optional percentage feather strength in [0.0, 100.0] (legacy/UI fallback).
    #[serde(default)]
    pub feather_in_px: f32,
    /// Optional percentage feather strength in [0.0, 100.0] (legacy/UI fallback).
    #[serde(default)]
    pub feather_out_px: f32,
    /// Linear gradient attenuation strength across the mask's own bounding box, in [0.0, 1.0].
    #[serde(default)]
    pub gradient_strength: f32,
    /// Linear gradient direction in degrees [-180.0, 180.0].
    #[serde(default)]
    pub gradient_angle_deg: f32,
    /// When true, cuts out the exterior of the polygon rather than the interior.
    #[serde(default)]
    pub invert: bool,
}

impl ReMaskSpec {
    pub fn sanitized(&self) -> Self {
        let eff_feather_in = if self.feather_in.is_finite() && self.feather_in > 0.0 {
            self.feather_in.clamp(0.0, 1.0)
        } else if self.feather_in_px.is_finite() && self.feather_in_px > 0.0 {
            (self.feather_in_px / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let eff_feather_out = if self.feather_out.is_finite() && self.feather_out > 0.0 {
            self.feather_out.clamp(0.0, 1.0)
        } else if self.feather_out_px.is_finite() && self.feather_out_px > 0.0 {
            (self.feather_out_px / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let clean_vertices: Vec<RePolygonVertex> = self
            .vertices
            .iter()
            .filter(|v| v.x.is_finite() && v.y.is_finite())
            .map(|v| RePolygonVertex {
                x: v.x.clamp(-4.0, 5.0),
                y: v.y.clamp(-4.0, 5.0),
                smooth: v.smooth,
            })
            .collect();
        Self {
            id: self.id.clone(),
            name: self.name.clone(),
            vertices: clean_vertices,
            strength: if self.strength.is_finite() {
                self.strength.clamp(0.0, 1.0)
            } else {
                1.0
            },
            feather_in: eff_feather_in,
            feather_out: eff_feather_out,
            feather_in_px: 0.0,
            feather_out_px: 0.0,
            gradient_strength: if self.gradient_strength.is_finite() {
                self.gradient_strength.clamp(0.0, 1.0)
            } else {
                0.0
            },
            gradient_angle_deg: if self.gradient_angle_deg.is_finite() {
                self.gradient_angle_deg.clamp(-180.0, 180.0)
            } else {
                0.0
            },
            invert: self.invert,
        }
    }

    pub fn has_valid_polygon(&self) -> bool {
        self.vertices.len() >= 3
    }

    pub fn has_valid_mask(&self) -> bool {
        self.has_valid_polygon()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReNodeSpec {
    Plate {
        id: String,
        #[serde(default)]
        source_path: String,
        #[serde(default)]
        source_name: String,
        #[serde(default)]
        quarter_turns: i32,
        #[serde(default = "default_energy_curve")]
        energy_curve: Curve1D,
        #[serde(default)]
        offset_x: f32,
        #[serde(default)]
        offset_y: f32,
        #[serde(default = "default_scale")]
        scale: f32,
        #[serde(default)]
        rotation_deg: f32,
        #[serde(default)]
        flip_x: bool,
        #[serde(default = "default_true")]
        enabled: bool,
    },
    Group {
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        children: Vec<ReNodeSpec>,
        #[serde(default = "default_absorption_curve")]
        absorption_curve: Curve1D,
        #[serde(default)]
        masks: Vec<ReMaskSpec>,
        /// Shared physical mask blocking opacity in [0.0, 1.0]:
        /// transmission = (1 - mask_strength) + mask_strength * union(cutouts).
        #[serde(default = "default_group_mask_strength")]
        mask_strength: f32,
        #[serde(default)]
        offset_x: f32,
        #[serde(default)]
        offset_y: f32,
        #[serde(default = "default_scale")]
        scale: f32,
        #[serde(default)]
        rotation_deg: f32,
        #[serde(default)]
        flip_x: bool,
        #[serde(default = "default_true")]
        enabled: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReProjectSpec {
    /// Canvas width determined by the primary (first) plate; 0 means auto from first plate.
    #[serde(default)]
    pub canvas_width: u32,
    /// Canvas height determined by the primary (first) plate; 0 means auto from first plate.
    #[serde(default)]
    pub canvas_height: u32,
    #[serde(default)]
    pub nodes: Vec<ReNodeSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReExportReport {
    pub ok: bool,
    pub width: u32,
    pub height: u32,
    pub baseline_exposure_ev: f32,
    pub peak_linear: f32,
    pub output_path: String,
    pub plate_count: usize,
}

/// 2D inverse affine transform mapping output canvas pixels `(x, y)` into group-local pixels.
#[derive(Debug, Clone, Copy)]
struct ReAffine2D {
    a: f32,
    b: f32,
    tx: f32,
    c: f32,
    d: f32,
    ty: f32,
}

impl ReAffine2D {
    const fn identity() -> Self {
        Self { a: 1.0, b: 0.0, tx: 0.0, c: 0.0, d: 1.0, ty: 0.0 }
    }

    fn is_identity(&self) -> bool {
        (self.a - 1.0).abs() < 1e-6
            && self.b.abs() < 1e-6
            && self.tx.abs() < 1e-4
            && self.c.abs() < 1e-6
            && (self.d - 1.0).abs() < 1e-6
            && self.ty.abs() < 1e-4
    }

    fn inverse_from_transform(
        cw: f32,
        ch: f32,
        offset_x: f32,
        offset_y: f32,
        scale: f32,
        rotation_deg: f32,
        flip_x: bool,
    ) -> Self {
        let s = if scale.is_finite() { scale.clamp(0.05, 16.0) } else { 1.0 };
        let inv_s = 1.0 / s;
        let ox = if offset_x.is_finite() { offset_x } else { 0.0 };
        let oy = if offset_y.is_finite() { offset_y } else { 0.0 };
        let rot = if rotation_deg.is_finite() { rotation_deg } else { 0.0 };
        let theta = rot.to_radians();
        let cos_t = theta.cos();
        let sin_t = theta.sin();
        let cx = cw * (0.5 + ox);
        let cy = ch * (0.5 + oy);
        let fx = if flip_x { -1.0 } else { 1.0 };
        // lx = fx * ((x - cx)*cos + (y - cy)*sin) * inv_s + cw*0.5
        // ly = (-(x - cx)*sin + (y - cy)*cos) * inv_s + ch*0.5
        let a = fx * cos_t * inv_s;
        let b = fx * sin_t * inv_s;
        let tx = cw * 0.5 - (a * cx + b * cy);
        let c = -sin_t * inv_s;
        let d = cos_t * inv_s;
        let ty = ch * 0.5 - (c * cx + d * cy);
        Self { a, b, tx, c, d, ty }
    }

    /// Composes `inner(self(p))`.
    fn then(&self, inner: Self) -> Self {
        Self {
            a: inner.a * self.a + inner.b * self.c,
            b: inner.a * self.b + inner.b * self.d,
            tx: inner.a * self.tx + inner.b * self.ty + inner.tx,
            c: inner.c * self.a + inner.d * self.c,
            d: inner.c * self.b + inner.d * self.d,
            ty: inner.c * self.tx + inner.d * self.ty + inner.ty,
        }
    }

    #[inline]
    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.b * y + self.tx, self.c * x + self.d * y + self.ty)
    }
}


use crate::double_exposure::{agx_drt_rec2020_to_srgb, srgb_oetf_u8};

/// Wide-dynamic-range 8-bit Log2 proxy encoding for linear Rec.2020 light energy.
/// Covers 18 EV ([-11.0, +7.0] EV, i.e., 0.000488 .. 128.0) with code 0 = exact 0.0,
/// preserving exact linear additivity across plates without double tone-mapping.
const PROXY_LOG_MIN_EV: f32 = -18.5;
const PROXY_LOG_MAX_EV: f32 = 15.5;
const PROXY_LOG_SPAN_EV: f32 = PROXY_LOG_MAX_EV - PROXY_LOG_MIN_EV;

#[inline]
fn linear_to_proxy_log8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let ev = v.log2();
    if ev <= PROXY_LOG_MIN_EV {
        return 1;
    }
    let norm = ((ev - PROXY_LOG_MIN_EV) / PROXY_LOG_SPAN_EV).clamp(0.0, 1.0);
    (1.0 + norm * 254.0 + 0.5).clamp(1.0, 255.0) as u8
}

#[inline]
fn proxy_log8_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0.0_f32; 256];
        t[0] = 0.0;
        for c in 1..256 {
            let norm = (c as f32 - 1.0) / 254.0;
            t[c] = (PROXY_LOG_MIN_EV + norm * PROXY_LOG_SPAN_EV).exp2();
        }
        t
    })
}

#[inline]
fn eval_lut_range(lut: &[f32], x: f32, x_min: f32, x_max: f32) -> f32 {
    let n = lut.len();
    if n < 2 {
        return x;
    }
    let span = x_max - x_min;
    let t = (x - x_min) / span;
    if t <= 0.0 {
        let slope = (lut[1] - lut[0]) * (n - 1) as f32 / span;
        return lut[0] + slope * (x - x_min);
    }
    if t >= 1.0 {
        let slope = (lut[n - 1] - lut[n - 2]) * (n - 1) as f32 / span;
        return lut[n - 1] + slope * (x - x_max);
    }
    let f = t * (n - 1) as f32;
    let i0 = (f as usize).min(n - 2);
    let frac = f - i0 as f32;
    lut[i0] * (1.0 - frac) + lut[i0 + 1] * frac
}

#[inline]
fn eval_lut(lut: &[f32], x: f32) -> f32 {
    eval_lut_range(lut, x, CURVE_X_MIN, CURVE_X_MAX)
}

#[inline]
fn apply_energy_curve(rgb: [f32; 3], lut: &[f32]) -> [f32; 3] {
    let luma = (0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2]).max(0.0);
    if luma <= 1e-7 {
        return [0.0, 0.0, 0.0];
    }
    let ev_in = (luma / 0.18).log2();
    let ev_out = eval_lut(lut, ev_in).clamp(-24.0, 24.0);
    let target_luma = 0.18 * ev_out.exp2();
    let gain = (target_luma / luma).clamp(0.0, 16_777_216.0);
    [
        (rgb[0] * gain).max(0.0),
        (rgb[1] * gain).max(0.0),
        (rgb[2] * gain).max(0.0),
    ]
}

/// Builds the 3 stacked Raw-Engineer-style energy curves used by the Restore section
/// across the full 32-stop (`[-16, +16]` EV) 32-bit float processing space.
///
/// Normalized `[0, 1]` grid coordinates map linearly to `[-16, +16]` EV (1 grid cell = 0.25 = 8 EV):
/// - Layer 1 (Highlights): fixed `(0.5, 0.0)`, A `(0.75, y_a)`, fixed `(1.0, 1.0)`
/// - Layer 2 (Midtones):   fixed `(0.25, 0.0)`, C `(0.5, y_c)`, B `(0.75, y_b)`, fixed `(1.0, 0.75)`
/// - Layer 3 (Shadows):    fixed `(0.0, 0.0)`, D `(0.5, y_d)`, fixed `(1.0, 0.5)`
///
/// `highlights` (Brights, `[-1, +1]`) shifts A by `±0.25` (1:1) and B by `±0.0625` (4:1 / 0.25x).
/// `shadows`    (Darks,   `[-1, +1]`) shifts D by `±0.25` (1:1) and C by `±0.0625` (4:1 / 0.25x).
pub fn build_restore_three_layer_curves(highlights: f32, shadows: f32) -> [Curve1D; 3] {
    let hi = if highlights.is_finite() { highlights.clamp(-1.0, 1.0) } else { 0.0 };
    let sh = if shadows.is_finite() { shadows.clamp(-1.0, 1.0) } else { 0.0 };

    let y_a = (0.75 + 0.25 * hi).clamp(0.0, 1.0);
    let y_b = (0.63 + 0.0625 * hi).clamp(0.0, 1.0);
    let y_d = (0.37 + 0.25 * sh).clamp(0.0, 1.0);
    let y_c = (0.42 + 0.0625 * sh).clamp(0.0, 1.0);

    let to_ev = |u: f32| -> f32 { CURVE_X_MIN + (CURVE_X_MAX - CURVE_X_MIN) * u };

    let layer1 = Curve1D {
        points: vec![
            CurvePoint { x: to_ev(0.50), y: to_ev(0.00) },
            CurvePoint { x: to_ev(0.75), y: to_ev(y_a) },
            CurvePoint { x: to_ev(1.00), y: to_ev(1.00) },
        ],
    };
    let layer2 = Curve1D {
        points: vec![
            CurvePoint { x: to_ev(0.25), y: to_ev(0.00) },
            CurvePoint { x: to_ev(0.50), y: to_ev(y_c) },
            CurvePoint { x: to_ev(0.75), y: to_ev(y_b) },
            CurvePoint { x: to_ev(1.00), y: to_ev(0.75) },
        ],
    };
    let layer3 = Curve1D {
        points: vec![
            CurvePoint { x: to_ev(0.00), y: to_ev(0.00) },
            CurvePoint { x: to_ev(0.50), y: to_ev(y_d) },
            CurvePoint { x: to_ev(1.00), y: to_ev(0.50) },
        ],
    };
    [layer1, layer2, layer3]
}

/// Evaluates the exact 3-layer Raw Engineer preset directly in `[-6, +6]` EV curve space
/// (tangent-extrapolated across the full 32-stop `[-16, +16]` EV processing range),
/// summed additively in linear Rec.2020 energy and then passed through `user_luma_curve`.
///
/// Zero artificial remapping or contrast distortion: pixel-for-pixel equivalent to stacking
/// the 3 curves directly inside Raw Engineer.
pub fn bake_restore_combined_ev_lut(
    highlights: f32,
    shadows: f32,
    _ev_low_base: f32,
    _ev_high_base: f32,
    exposure_ev: f32,
    user_luma_curve: &Curve1D,
) -> Vec<f32> {
    let curves = build_restore_three_layer_curves(highlights, shadows);
    let lut1 = bake_curve_lut(&curves[0], CURVE_X_MIN, CURVE_X_MAX, CURVE_LUT_SAMPLES, ExtrapolationMode::Tangent);
    let lut2 = bake_curve_lut(&curves[1], CURVE_X_MIN, CURVE_X_MAX, CURVE_LUT_SAMPLES, ExtrapolationMode::Tangent);
    let lut3 = bake_curve_lut(&curves[2], CURVE_X_MIN, CURVE_X_MAX, CURVE_LUT_SAMPLES, ExtrapolationMode::Tangent);

    let exp_ev = if exposure_ev.is_finite() { exposure_ev } else { 0.0 };

    let mut out = Vec::with_capacity(RESTORE_LUT_SAMPLES);
    let step = (RESTORE_LUT_X_MAX - RESTORE_LUT_X_MIN) / (RESTORE_LUT_SAMPLES - 1) as f32;
    for i in 0..RESTORE_LUT_SAMPLES {
        let log_y = RESTORE_LUT_X_MIN + (i as f32) * step;
        let ev_raw = log_y - exp_ev;

        // Exact Raw Engineer 3-layer linear energy summation:
        // E_out = 2^c1(ev) + 2^c2(ev) + 2^c3(ev)
        let ev1 = eval_lut(&lut1, ev_raw).clamp(-24.0, 24.0);
        let ev2 = eval_lut(&lut2, ev_raw).clamp(-24.0, 24.0);
        let ev3 = eval_lut(&lut3, ev_raw).clamp(-24.0, 24.0);
        let e_sum = (ev1.exp2() + ev2.exp2() + ev3.exp2()).max(1e-12);
        let ev_expanded = e_sum.log2() + exp_ev;

        let final_ev = crate::curve::evaluate_curve(
            user_luma_curve,
            ev_expanded,
            ExtrapolationMode::Tangent,
        );
        out.push(final_ev.clamp(-24.0, 24.0));
    }
    out
}

/// Evaluates a baked Restore combined EV LUT at `log_y` over `[RESTORE_LUT_X_MIN, RESTORE_LUT_X_MAX]` (`[-16, +16]` EV).
#[inline]
pub fn eval_restore_ev_lut(lut: &[f32], log_y: f32) -> f32 {
    eval_lut_range(lut, log_y, RESTORE_LUT_X_MIN, RESTORE_LUT_X_MAX)
}

#[inline]
fn sample_bilinear_f32(pixels: &[[f32; 3]], w: u32, h: u32, u: f32, v: f32) -> [f32; 3] {
    let wf = w as f32;
    let hf = h as f32;
    let x = (u * wf - 0.5).clamp(0.0, (wf - 1.0).max(0.0));
    let y = (v * hf - 0.5).clamp(0.0, (hf - 1.0).max(0.0));
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min((w as usize).saturating_sub(1));
    let y1 = (y0 + 1).min((h as usize).saturating_sub(1));
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let uw = w as usize;

    let p00 = pixels[y0 * uw + x0];
    let p10 = pixels[y0 * uw + x1];
    let p01 = pixels[y1 * uw + x0];
    let p11 = pixels[y1 * uw + x1];

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    [
        p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11,
        p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11,
        p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11,
    ]
}

#[inline]
fn sample_bilinear_log8_to_lin(log_rgb: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 3] {
    let lut = proxy_log8_lut();
    let wf = w as f32;
    let hf = h as f32;
    let x = (u * wf - 0.5).clamp(0.0, (wf - 1.0).max(0.0));
    let y = (v * hf - 0.5).clamp(0.0, (hf - 1.0).max(0.0));
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min((w as usize).saturating_sub(1));
    let y1 = (y0 + 1).min((h as usize).saturating_sub(1));
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let uw = w as usize;

    let idx00 = (y0 * uw + x0) * 3;
    let idx10 = (y0 * uw + x1) * 3;
    let idx01 = (y1 * uw + x0) * 3;
    let idx11 = (y1 * uw + x1) * 3;

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let r = lut[log_rgb[idx00] as usize] * w00
        + lut[log_rgb[idx10] as usize] * w10
        + lut[log_rgb[idx01] as usize] * w01
        + lut[log_rgb[idx11] as usize] * w11;
    let g = lut[log_rgb[idx00 + 1] as usize] * w00
        + lut[log_rgb[idx10 + 1] as usize] * w10
        + lut[log_rgb[idx01 + 1] as usize] * w01
        + lut[log_rgb[idx11 + 1] as usize] * w11;
    let b = lut[log_rgb[idx00 + 2] as usize] * w00
        + lut[log_rgb[idx10 + 2] as usize] * w10
        + lut[log_rgb[idx01 + 2] as usize] * w01
        + lut[log_rgb[idx11 + 2] as usize] * w11;
    [r, g, b]
}

#[inline]
fn cubic_weight(t: f32) -> [f32; 4] {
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
fn sample_catmull_rom_f32(pixels: &[[f32; 3]], w: u32, h: u32, u: f32, v: f32) -> [f32; 3] {
    let wf = w as f32;
    let hf = h as f32;
    let x = (u * wf - 0.5).clamp(0.0, (wf - 1.0).max(0.0));
    let y = (v * hf - 0.5).clamp(0.0, (hf - 1.0).max(0.0));
    let ix = x.floor() as isize;
    let iy = y.floor() as isize;
    let wx = cubic_weight(x - ix as f32);
    let wy = cubic_weight(y - iy as f32);
    let max_x = (w as isize) - 1;
    let max_y = (h as isize) - 1;
    let uw = w as usize;

    let mut acc = [0.0_f32; 3];
    for j in 0..4 {
        let sy = (iy + j as isize - 1).clamp(0, max_y) as usize;
        let row_off = sy * uw;
        let wj = wy[j];
        for i in 0..4 {
            let sx = (ix + i as isize - 1).clamp(0, max_x) as usize;
            let p = pixels[row_off + sx];
            let wij = wx[i] * wj;
            acc[0] += p[0] * wij;
            acc[1] += p[1] * wij;
            acc[2] += p[2] * wij;
        }
    }
    [acc[0].max(0.0), acc[1].max(0.0), acc[2].max(0.0)]
}

#[inline]
fn plate_placement(
    canvas_w: u32,
    canvas_h: u32,
    plate_w: u32,
    plate_h: u32,
    offset_x: f32,
    offset_y: f32,
    scale: f32,
) -> (f32, f32, f32, f32) {
    let cw = canvas_w.max(1) as f32;
    let ch = canvas_h.max(1) as f32;
    let pw = plate_w.max(1) as f32;
    let ph = plate_h.max(1) as f32;
    let fit = (cw / pw).min(ch / ph);
    let s = if scale.is_finite() { scale.clamp(0.1, 8.0) } else { 1.0 };
    let ox = if offset_x.is_finite() { offset_x.clamp(-2.0, 2.0) } else { 0.0 };
    let oy = if offset_y.is_finite() { offset_y.clamp(-2.0, 2.0) } else { 0.0 };
    let eff_w = (pw * fit * s).max(1.0);
    let eff_h = (ph * fit * s).max(1.0);
    let cx = cw * (0.5 + ox);
    let cy = ch * (0.5 + oy);
    (cx, cy, eff_w, eff_h)
}

/// Evaluates spectral transmission factors [0..1] for each of NUM_BANDS (380..780nm)
/// using intuitive "emphasized color" filter semantics (`absorb(λ) = max_y - y(λ)`).
/// Returns `None` when the curve is effectively flat (no-op).
fn eval_group_transmission(curve: &Curve1D) -> Option<[f32; NUM_BANDS]> {
    crate::curve::eval_filter_emphasis_transmission_opt(curve)
}

/// Applies exact 380..780nm spectral absorption filter to a Linear Rec.2020 buffer in place.
fn apply_spectral_absorption_in_place(buf: &mut [[f32; 3]], trans: &[f32; NUM_BANDS]) {
    buf.par_iter_mut().for_each(|px| {
        let r = px[0].max(0.0);
        let g = px[1].max(0.0);
        let b = px[2].max(0.0);
        if r <= 1e-7 && g <= 1e-7 && b <= 1e-7 {
            *px = [0.0, 0.0, 0.0];
            return;
        }
        let mut spec = rec2020_to_spectrum([r, g, b]);
        for i in 0..NUM_BANDS {
            spec[i] *= trans[i];
        }
        let out = spectrum_to_rec2020(&spec);
        *px = [out[0].max(0.0), out[1].max(0.0), out[2].max(0.0)];
    });
}

/// Samples a closed polygon with optional C1 smooth vertices into a pixel-space polyline.
/// Matches Flutter's cubic Bezier rendering identically so preview overlay and Rust rasterization align.
fn sample_closed_polygon_contour(vertices: &[RePolygonVertex], w: u32, h: u32) -> Vec<(f32, f32)> {
    let n = vertices.len();
    if n < 3 {
        return Vec::new();
    }
    let wf = w as f32;
    let hf = h as f32;
    let pts: Vec<(f32, f32)> = vertices.iter().map(|v| (v.x * wf, v.y * hf)).collect();

    let mut h_in = vec![(0.0_f32, 0.0_f32); n];
    let mut h_out = vec![(0.0_f32, 0.0_f32); n];
    for i in 0..n {
        let p_curr = pts[i];
        if !vertices[i].smooth {
            h_in[i] = p_curr;
            h_out[i] = p_curr;
            continue;
        }
        let p_prev = pts[(i + n - 1) % n];
        let p_next = pts[(i + 1) % n];
        let tx = p_next.0 - p_prev.0;
        let ty = p_next.1 - p_prev.1;
        let tlen = tx.hypot(ty);
        if tlen > 1e-6 {
            let ux = tx / tlen;
            let uy = ty / tlen;
            let d_prev = (p_curr.0 - p_prev.0).hypot(p_curr.1 - p_prev.1);
            let d_next = (p_next.0 - p_curr.0).hypot(p_next.1 - p_curr.1);
            let len_in = (tlen / 6.0).min(0.4 * d_prev);
            let len_out = (tlen / 6.0).min(0.4 * d_next);
            h_in[i] = (p_curr.0 - ux * len_in, p_curr.1 - uy * len_in);
            h_out[i] = (p_curr.0 + ux * len_out, p_curr.1 + uy * len_out);
        } else {
            h_in[i] = p_curr;
            h_out[i] = p_curr;
        }
    }

    let mut poly = Vec::with_capacity(n * 8);
    const CURVE_STEPS: usize = 16;
    for i in 0..n {
        let j = (i + 1) % n;
        let p0 = pts[i];
        let p3 = pts[j];
        if !vertices[i].smooth && !vertices[j].smooth {
            poly.push(p0);
        } else {
            let p1 = h_out[i];
            let p2 = h_in[j];
            for step in 0..CURVE_STEPS {
                let t = step as f32 / CURVE_STEPS as f32;
                let mt = 1.0 - t;
                let mt2 = mt * mt;
                let t2 = t * t;
                let x = mt2 * mt * p0.0
                    + 3.0 * mt2 * t * p1.0
                    + 3.0 * mt * t2 * p2.0
                    + t2 * t * p3.0;
                let y = mt2 * mt * p0.1
                    + 3.0 * mt2 * t * p1.1
                    + 3.0 * mt * t2 * p2.1
                    + t2 * t * p3.1;
                poly.push((x, y));
            }
        }
    }
    poly
}

/// Evaluates an exact analytical closed polygon/spline cutout mask with strictly monotonic
/// inward/outward SDF feathering and local bounding-box gradient attenuation.
fn evaluate_polygon_mask_map(m: &ReMaskSpec, w: u32, h: u32) -> Vec<f32> {
    let uw = w as usize;
    let uh = h as usize;
    let n = uw * uh;
    if n == 0 {
        return Vec::new();
    }
    let poly = sample_closed_polygon_contour(&m.vertices, w, h);
    if poly.len() < 3 {
        return vec![m.strength; n];
    }

    let m_edges = poly.len();
    struct Edge {
        x0: f32,
        y0: f32,
        y1: f32,
        dx: f32,
        dy: f32,
        inv_len2: f32,
    }
    let mut edges = Vec::with_capacity(m_edges);
    for i in 0..m_edges {
        let (x0, y0) = poly[i];
        let (x1, y1) = poly[(i + 1) % m_edges];
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len2 = dx * dx + dy * dy;
        if len2 <= 1e-10 {
            continue;
        }
        edges.push(Edge {
            x0,
            y0,
            y1,
            dx,
            dy,
            inv_len2: 1.0 / len2,
        });
    }
    if edges.is_empty() {
        return vec![0.0; n];
    }

    let mut sd = vec![0.0_f32; n];
    sd.par_chunks_mut(uw).enumerate().for_each(|(y, row)| {
        let py = y as f32 + 0.5;
        for (x, slot) in row.iter_mut().enumerate() {
            let px = x as f32 + 0.5;
            let mut min_d2 = f32::MAX;
            let mut inside = false;
            for e in &edges {
                if (e.y0 > py) != (e.y1 > py) {
                    let x_int = e.x0 + (py - e.y0) * e.dx / e.dy;
                    if px < x_int {
                        inside = !inside;
                    }
                }
                let t = (((px - e.x0) * e.dx + (py - e.y0) * e.dy) * e.inv_len2).clamp(0.0, 1.0);
                let cx = e.x0 + t * e.dx;
                let cy = e.y0 + t * e.dy;
                let d2 = (px - cx) * (px - cx) + (py - cy) * (py - cy);
                if d2 < min_d2 {
                    min_d2 = d2;
                }
            }
            let d = min_d2.sqrt();
            *slot = if inside { d } else { -d };
        }
    });

    let v_in = m.feather_in.clamp(0.0, 1.0);
    let v_out = m.feather_out.clamp(0.0, 1.0);
    let mut base = vec![0.0_f32; n];

    if v_in <= 1e-5 && v_out <= 1e-5 {
        for i in 0..n {
            base[i] = (sd[i] + 0.5).clamp(0.0, 1.0);
        }
    } else {
        let mut max_in_dist = 1.0_f32;
        let mut max_out_dist = 0.5 * (w as f32).hypot(h as f32);
        for &d in &sd {
            if d > max_in_dist {
                max_in_dist = d;
            } else if -d > max_out_dist {
                max_out_dist = -d;
            }
        }
        let t_in = 0.55 * v_in + 0.45 * v_in * v_in;
        let t_out = 0.55 * v_out + 0.45 * v_out * v_out;
        let r_in = if v_in > 1e-5 { t_in * max_in_dist * 1.04 } else { 0.0 };
        let r_out = if v_out > 1e-5 { t_out * max_out_dist * 1.20 } else { 0.0 };
        let r_total = r_in + r_out;
        let denom = r_total + 1.0;
        let w_smooth = (r_total / 2.5).clamp(0.0, 1.0);

        for i in 0..n {
            let u = ((sd[i] + r_out + 0.5) / denom).clamp(0.0, 1.0);
            let s = u * u * u * (u * (6.0 * u - 15.0) + 10.0);
            base[i] = (u * (1.0 - w_smooth) + s * w_smooth).clamp(0.0, 1.0);
        }
    }

    if m.invert {
        for v in &mut base {
            *v = (1.0 - *v).clamp(0.0, 1.0);
        }
    }

    if m.gradient_strength > 1e-5 {
        let (sin_g, cos_g) = (m.gradient_angle_deg + 90.0).to_radians().sin_cos();
        let mut proj_min = f32::MAX;
        let mut proj_max = f32::MIN;
        let canvas_corners = [
            (0.0_f32, 0.0_f32),
            (w as f32, 0.0_f32),
            (w as f32, h as f32),
            (0.0_f32, h as f32),
        ];
        let bounds_pts: &[(f32, f32)] = if m.invert { &canvas_corners } else { &poly };
        for &(vx, vy) in bounds_pts {
            let p = vx * cos_g + vy * sin_g;
            if p < proj_min {
                proj_min = p;
            }
            if p > proj_max {
                proj_max = p;
            }
        }
        if proj_min.is_finite() && proj_max.is_finite() && proj_max > proj_min + 1e-3 {
            let span = (proj_max - proj_min).max(1.0);
            let g = m.gradient_strength.clamp(0.0, 1.0);
            for y in 0..uh {
                let yf = y as f32 + 0.5;
                for x in 0..uw {
                    let idx = y * uw + x;
                    if base[idx] > 1e-5 {
                        let proj = (x as f32 + 0.5) * cos_g + yf * sin_g;
                        let t = ((proj - proj_min) / span).clamp(0.0, 1.0);
                        let smooth_t = 0.4 * t + 0.6 * (t * t * (3.0 - 2.0 * t));
                        let lin_t = (1.0 - g * smooth_t).clamp(0.0, 1.0);
                        base[idx] *= lin_t * lin_t;
                    }
                }
            }
        }
    }

    base
}

/// Evaluates a single `ReMaskSpec` into a normalized `[0.0, 1.0]` alpha map at `(w, h)`.
/// Uses exact analytical polygon SDF feathering and local bounding-box linear gradient.
pub fn evaluate_single_mask_map(mask: &ReMaskSpec, w: u32, h: u32) -> Vec<f32> {
    let m = mask.sanitized();
    let n = (w as usize) * (h as usize);
    if n == 0 {
        return Vec::new();
    }
    if m.has_valid_polygon() {
        return evaluate_polygon_mask_map(&m, w, h);
    }
    vec![m.strength; n]
}

/// Evaluates combined group cutout transmission map at `(w, h)`.
/// Physical stencil model: cutouts transmit 100%, blocked area transmits `(1 - mask_strength)`.
/// Formula: `transmission = (1 - S) + S * max_i(cutout_i)`.
/// Returns `None` when the group has no painted cutouts.
fn evaluate_group_masks_map(
    masks: &[ReMaskSpec],
    mask_strength: f32,
    w: u32,
    h: u32,
) -> Option<Vec<f32>> {
    let active_masks: Vec<&ReMaskSpec> = masks.iter().filter(|m| m.has_valid_mask()).collect();
    if active_masks.is_empty() {
        return None;
    }
    let s = if mask_strength.is_finite() {
        mask_strength.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut combined = vec![0.0_f32; (w as usize) * (h as usize)];
    for mask in active_masks {
        let single = evaluate_single_mask_map(mask, w, h);
        for (dst, &src) in combined.iter_mut().zip(single.iter()) {
            if src > *dst {
                *dst = src;
            }
        }
    }
    let base_leak = 1.0 - s;
    for v in &mut combined {
        *v = (base_leak + s * (*v)).clamp(0.0, 1.0);
    }
    Some(combined)
}

/// Unified, format-agnostic mid-grey exposure normalizer for Raw Engineer plates.
///
/// Applies identical pure-exposure metering (P98-Winsorized power-mean `p = 0.6`, matching
/// Image Editor) to every decoded image format (camera `.pmdng`, RAW, JPG, PNG, HEIC):
/// - Shifts linear energy by a single uniform `gain = 0.184 / mean_y` (pure EV translation),
///   strictly preserving 1:1 relative EV contrast and chromaticity (never multiplies contrast
///   or blows out highlights / crushes shadows).
/// - Lifts sensor-referred camera `.pmdng` plates (typically mid-grey ~0.02..0.06) to proper
///   mid-grey `0.184` while keeping display-referred JPGs (`mean_y ~ 0.184`) virtually unchanged.
pub fn normalize_plate_midgrey(pixels: &mut [[f32; 3]]) {
    if pixels.is_empty() {
        return;
    }
    let step = (pixels.len() / 65536).max(1);
    let mut lumas: Vec<f32> = Vec::with_capacity((pixels.len() / step) + 1);
    let mut i = 0_usize;
    while i < pixels.len() {
        let p = pixels[i];
        let y = (0.26270021 * p[0] + 0.67799807 * p[1] + 0.05930172 * p[2]).max(0.0);
        if y.is_finite() {
            lumas.push(y);
        }
        i += step;
    }
    if lumas.is_empty() {
        return;
    }
    // P98-Winsorized power-mean (p = 0.6) metering — identical to Image Editor
    lumas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p01_y = lumas[((lumas.len() as f32 * 0.01) as usize).min(lumas.len() - 1)];
    let p99_y = lumas[((lumas.len() as f32 * 0.99) as usize).min(lumas.len() - 1)];
    if p99_y <= 1e-6 || (p01_y > 1e-6 && (p99_y / p01_y).log2() < 0.25) {
        return;
    }
    let cap_y = lumas[((lumas.len() as f32 * 0.98) as usize).min(lumas.len() - 1)].max(1e-9);
    let sum_p: f64 = lumas.iter().map(|&y| (y.min(cap_y) as f64).powf(0.6)).sum();
    let mean_p = (sum_p / lumas.len() as f64).max(0.0);
    let mean_y = if mean_p > 0.0 { mean_p.powf(1.0 / 0.6) as f32 } else { 0.0 };
    if !mean_y.is_finite() || mean_y <= 1e-6 {
        return;
    }
    // Never darken normal or bright-key photos; only lift genuinely underexposed
    // sensor-referred plates (e.g. camera `.pmdng` whose mid-grey sits below 0.08).
    if mean_y >= 0.08 {
        return;
    }
    let gain = (0.184 / mean_y).clamp(1.0, 256.0);
    pixels.par_iter_mut().for_each(|rgb| {
        rgb[0] = if rgb[0].is_finite() { (rgb[0] * gain).max(0.0) } else { 0.0 };
        rgb[1] = if rgb[1].is_finite() { (rgb[1] * gain).max(0.0) } else { 0.0 };
        rgb[2] = if rgb[2].is_finite() { (rgb[2] * gain).max(0.0) } else { 0.0 };
    });
}

/// Cached plate inside an active RawEngineerSession:
/// - `raw_rec2020`: preview-resolution real float32 RAW (used ONLY inside curve/filter editors).
/// - `proxy_rgba8`: lightweight 8-bit 12EV preview baked from the plate's energy curve (used on main canvas).
struct CachedRePlate {
    width: u32,
    height: u32,
    raw_rec2020: Arc<Vec<[f32; 3]>>,
    proxy_log8: Vec<u8>,
}

fn bake_plate_proxy_log8(raw: &[[f32; 3]], curve: &Curve1D) -> Vec<u8> {
    let lut = bake_curve_lut(
        curve,
        CURVE_X_MIN,
        CURVE_X_MAX,
        CURVE_LUT_SAMPLES,
        ExtrapolationMode::Tangent,
    );
    let mut log_rgb = vec![0_u8; raw.len() * 3];
    log_rgb
        .par_chunks_mut(3)
        .zip(raw.par_iter())
        .for_each(|(dst, &rgb)| {
            let curved = apply_energy_curve(rgb, &lut);
            dst[0] = linear_to_proxy_log8(curved[0]);
            dst[1] = linear_to_proxy_log8(curved[1]);
            dst[2] = linear_to_proxy_log8(curved[2]);
        });
    log_rgb
}

#[derive(Copy, Clone)]
enum HybridOverride<'a> {
    None,
    PlateRaw {
        plate_id: &'a str,
        curve: &'a Curve1D,
    },
    GroupFilterRaw {
        group_id: &'a str,
        absorption_curve: &'a Curve1D,
    },
}

fn linear_rec2020_to_preview_rgba(lin: &[[f32; 3]]) -> Vec<u8> {
    let mut rgba = vec![0_u8; lin.len() * 4];
    rgba.par_chunks_mut(4)
        .zip(lin.par_iter())
        .for_each(|(dst, &rgb)| {
            let disp = agx_drt_rec2020_to_srgb(rgb, PREVIEW_LATITUDE_STOPS);
            dst[0] = srgb_oetf_u8(disp[0]);
            dst[1] = srgb_oetf_u8(disp[1]);
            dst[2] = srgb_oetf_u8(disp[2]);
            dst[3] = 255;
        });
    rgba
}

/// Interactive Raw Engineer preview session holding up to `MAX_RE_PLATES` (50) plates.
/// Deduplicates RAW decodes across plates that share `(source_path, quarter_turns)`.
pub struct RawEngineerSession {
    pub canvas_w: u32,
    pub canvas_h: u32,
    plates: HashMap<String, CachedRePlate>,
}

impl RawEngineerSession {
    pub fn open_from_project(
        project: &ReProjectSpec,
        preview_long_edge: u32,
    ) -> Result<Self, CoreError> {
        let edge = preview_long_edge.clamp(256, 2048);
        let mut flat_plates: Vec<(String, PathBuf, i32, Curve1D)> = Vec::new();
        collect_plates_spec(&project.nodes, &mut flat_plates, 0);
        if flat_plates.is_empty() {
            return Err(CoreError::Io("Raw Engineer project has no plates".into()));
        }
        if flat_plates.len() > MAX_RE_PLATES {
            flat_plates.truncate(MAX_RE_PLATES);
        }

        // Deduplicate unique (path, quarter_turns) pairs before decoding in parallel
        let mut unique_keys: Vec<(PathBuf, i32)> = Vec::new();
        for (_, path, qt, _) in &flat_plates {
            let key = (path.clone(), qt.rem_euclid(4));
            if !unique_keys.contains(&key) {
                unique_keys.push(key);
            }
        }
        let unique_decoded: Result<Vec<((PathBuf, i32), (u32, u32, Arc<Vec<[f32; 3]>>))>, CoreError> =
            unique_keys
                .par_iter()
                .map(|(path, qt)| {
                    let img = decode_image_file(path, Some(edge))?;
                    let (rw, rh, mut pix) =
                        rotate_rec2020_quarter_turns(&img.linear_rec2020, img.width, img.height, *qt);
                    normalize_plate_midgrey(&mut pix);
                    Ok(((path.clone(), *qt), (rw, rh, Arc::new(pix))))
                })
                .collect();
        let unique_map: HashMap<(PathBuf, i32), (u32, u32, Arc<Vec<[f32; 3]>>)> =
            unique_decoded?.into_iter().collect();

        let decoded: Vec<(String, CachedRePlate)> = flat_plates
            .par_iter()
            .map(|(id, path, qt, curve)| {
                let key = (path.clone(), qt.rem_euclid(4));
                let (rw, rh, raw_arc) = unique_map.get(&key).expect("dedup key present");
                let proxy = bake_plate_proxy_log8(raw_arc.as_slice(), curve);
                (
                    id.clone(),
                    CachedRePlate {
                        width: *rw,
                        height: *rh,
                        raw_rec2020: Arc::clone(raw_arc),
                        proxy_log8: proxy,
                    },
                )
            })
            .collect();

        let (cw, ch) = if let Some((_, first)) = decoded.first() {
            (first.width, first.height)
        } else {
            (edge, edge)
        };
        let mut plates = HashMap::with_capacity(decoded.len());
        for (id, p) in decoded {
            plates.insert(id, p);
        }
        Ok(Self {
            canvas_w: cw,
            canvas_h: ch,
            plates,
        })
    }

    pub fn plate_count(&self) -> usize {
        self.plates.len()
    }

    /// Re-bakes a single plate's 8-bit Log2 linear proxy after its energy curve is edited.
    pub fn update_plate_curve(&mut self, plate_id: &str, curve: &Curve1D) -> bool {
        if let Some(p) = self.plates.get_mut(plate_id) {
            p.proxy_log8 = bake_plate_proxy_log8(p.raw_rec2020.as_slice(), curve);
            true
        } else {
            false
        }
    }

    /// Main RE workspace preview: composites 8-bit Log2 linear proxies and applies single-pass AgX.
    pub fn render_main_preview_rgba(&self, project: &ReProjectSpec) -> (u32, u32, Vec<u8>) {
        self.render_filtered_preview_rgba(project, None, None)
    }

    /// Filtered RE workspace preview:
    /// - `solo_plate_id`: renders ONLY that single plate (ignoring its `enabled` flag so users can locate it).
    /// - `stop_plate_id`: renders all enabled plates in tree order up to and including `stop_plate_id`.
    pub fn render_filtered_preview_rgba(
        &self,
        project: &ReProjectSpec,
        solo_plate_id: Option<&str>,
        stop_plate_id: Option<&str>,
    ) -> (u32, u32, Vec<u8>) {
        let cw = self.canvas_w.max(1);
        let ch = self.canvas_h.max(1);
        let mut lin = vec![[0.0_f32; 3]; (cw as usize) * (ch as usize)];
        let mut stopped = false;
        self.eval_nodes_hybrid_filtered(
            &project.nodes,
            &mut lin,
            cw,
            ch,
            0,
            HybridOverride::None,
            false,
            solo_plate_id,
            stop_plate_id,
            &mut stopped,
            ReAffine2D::identity(),
        );
        (cw, ch, linear_rec2020_to_preview_rgba(&lin))
    }

    /// Renders a fast square center-cropped (BoxFit.cover) RGBA8888 thumbnail for a single plate
    /// directly from its in-memory 8-bit Log2 linear proxy (zero disk I/O).
    pub fn render_plate_thumbnail_rgba(&self, plate_id: &str, size: u32) -> Option<(u32, u32, Vec<u8>)> {
        let plate = self.plates.get(plate_id)?;
        let s = size.clamp(16, 256);
        let us = s as usize;
        let pw = plate.width.max(1) as f32;
        let ph = plate.height.max(1) as f32;
        let min_dim = pw.min(ph);
        let crop_x0 = (pw - min_dim) * 0.5;
        let crop_y0 = (ph - min_dim) * 0.5;
        let mut lin = vec![[0.0_f32; 3]; us * us];
        for y in 0..us {
            let py = crop_y0 + ((y as f32 + 0.5) / s as f32) * min_dim;
            let v = (py / ph).clamp(0.0, 1.0);
            for x in 0..us {
                let px = crop_x0 + ((x as f32 + 0.5) / s as f32) * min_dim;
                let u = (px / pw).clamp(0.0, 1.0);
                lin[y * us + x] = sample_bilinear_log8_to_lin(&plate.proxy_log8, plate.width, plate.height, u, v);
            }
        }
        Some((s, s, linear_rec2020_to_preview_rgba(&lin)))
    }

    /// Full-project hybrid preview for editing a single plate's Energy Curve:
    /// the actively edited plate runs live in float32 RAW while all other plates use 8-bit Log2 proxies.
    pub fn render_plate_curve_raw_preview(
        &self,
        project: &ReProjectSpec,
        plate_id: &str,
        curve: &Curve1D,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if !self.plates.contains_key(plate_id) {
            return None;
        }
        let cw = self.canvas_w.max(1);
        let ch = self.canvas_h.max(1);
        let mut lin = vec![[0.0_f32; 3]; (cw as usize) * (ch as usize)];
        self.eval_nodes_hybrid(
            &project.nodes,
            &mut lin,
            cw,
            ch,
            0,
            HybridOverride::PlateRaw { plate_id, curve },
            false,
        );
        Some((cw, ch, linear_rec2020_to_preview_rgba(&lin)))
    }

    /// Isolated preview for a single Group (strictly its own child plates + spectral filter,
    /// excluding all outside plates). When `apply_masks == false`, returns the clean unmasked group
    /// image for MagicTouch cutout segmentation; when `apply_masks == true`, shows the live cutout result.
    pub fn render_group_isolated_preview(
        &self,
        project: &ReProjectSpec,
        group_id: &str,
        apply_masks: bool,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let group = find_group_node(&project.nodes, group_id)?;
        let cw = self.canvas_w.max(1);
        let ch = self.canvas_h.max(1);
        let uw = cw as usize;
        let uh = ch as usize;
        let mut group_buf = vec![[0.0_f32; 3]; uw * uh];
        if let ReNodeSpec::Group {
            children,
            absorption_curve,
            masks,
            mask_strength,
            ..
        } = group
        {
            self.eval_nodes_hybrid(
                children,
                &mut group_buf,
                cw,
                ch,
                0,
                HybridOverride::None,
                false,
            );
            if let Some(trans) = eval_group_transmission(absorption_curve) {
                apply_spectral_absorption_in_place(&mut group_buf, &trans);
            }
            if apply_masks {
                if let Some(mask_map) = evaluate_group_masks_map(masks, *mask_strength, cw, ch) {
                    group_buf
                        .par_iter_mut()
                        .zip(mask_map.par_iter())
                        .for_each(|(px, &m)| {
                            px[0] *= m;
                            px[1] *= m;
                            px[2] *= m;
                        });
                }
            }
        }
        Some((cw, ch, linear_rec2020_to_preview_rgba(&group_buf)))
    }

    /// Full-project hybrid preview for editing a Group's spectral absorption filter curve:
    /// the active group evaluates its children in live float32 RAW + spectral filter while all other nodes use 8-bit Log2 proxies.
    pub fn render_group_filter_raw_preview(
        &self,
        project: &ReProjectSpec,
        group_id: &str,
        absorption_curve: &Curve1D,
    ) -> Option<(u32, u32, Vec<u8>)> {
        find_group_node(&project.nodes, group_id)?;
        let cw = self.canvas_w.max(1);
        let ch = self.canvas_h.max(1);
        let mut lin = vec![[0.0_f32; 3]; (cw as usize) * (ch as usize)];
        self.eval_nodes_hybrid(
            &project.nodes,
            &mut lin,
            cw,
            ch,
            0,
            HybridOverride::GroupFilterRaw {
                group_id,
                absorption_curve,
            },
            false,
        );
        Some((cw, ch, linear_rec2020_to_preview_rgba(&lin)))
    }

    fn eval_nodes_hybrid(
        &self,
        nodes: &[ReNodeSpec],
        out: &mut [[f32; 3]],
        cw: u32,
        ch: u32,
        depth: usize,
        override_mode: HybridOverride<'_>,
        force_raw: bool,
    ) {
        let mut stopped = false;
        self.eval_nodes_hybrid_filtered(
            nodes,
            out,
            cw,
            ch,
            depth,
            override_mode,
            force_raw,
            None,
            None,
            &mut stopped,
            ReAffine2D::identity(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_nodes_hybrid_filtered(
        &self,
        nodes: &[ReNodeSpec],
        out: &mut [[f32; 3]],
        cw: u32,
        ch: u32,
        depth: usize,
        override_mode: HybridOverride<'_>,
        force_raw: bool,
        solo_plate_id: Option<&str>,
        stop_plate_id: Option<&str>,
        stopped: &mut bool,
        parent_inv: ReAffine2D,
    ) {
        if depth > MAX_RE_GROUP_DEPTH || *stopped {
            return;
        }
        let uw = cw as usize;
        let uh = ch as usize;
        for node in nodes {
            if *stopped {
                break;
            }
            match node {
                ReNodeSpec::Plate {
                    id,
                    energy_curve,
                    offset_x,
                    offset_y,
                    scale,
                    rotation_deg,
                    flip_x,
                    enabled,
                    ..
                } => {
                    if let Some(solo) = solo_plate_id {
                        if id.as_str() != solo {
                            continue;
                        }
                    } else if !*enabled {
                        if stop_plate_id == Some(id.as_str()) {
                            *stopped = true;
                        }
                        continue;
                    }
                    let Some(plate) = self.plates.get(id) else {
                        if stop_plate_id == Some(id.as_str()) {
                            *stopped = true;
                        }
                        continue;
                    };
                    let (use_raw, active_curve) = match override_mode {
                        HybridOverride::PlateRaw { plate_id, curve } if plate_id == id.as_str() => {
                            (true, curve)
                        }
                        _ => (force_raw, energy_curve),
                    };
                    let lut = if use_raw {
                        Some(bake_curve_lut(
                            active_curve,
                            CURVE_X_MIN,
                            CURVE_X_MAX,
                            CURVE_LUT_SAMPLES,
                            ExtrapolationMode::Tangent,
                        ))
                    } else {
                        None
                    };
                    let (cx, cy, eff_w, eff_h) = plate_placement(
                        cw,
                        ch,
                        plate.width,
                        plate.height,
                        *offset_x,
                        *offset_y,
                        *scale,
                    );
                    let inv_w = 1.0 / eff_w;
                    let inv_h = 1.0 / eff_h;
                    let rot = if rotation_deg.is_finite() {
                        rotation_deg.clamp(-180.0, 180.0)
                    } else {
                        0.0
                    };
                    let has_rot = rot.abs() >= 1e-4;
                    let (sin_t, cos_t) = if has_rot {
                        rot.to_radians().sin_cos()
                    } else {
                        (0.0, 1.0)
                    };
                    let flip = *flip_x;
                    let raw_slice = plate.raw_rec2020.as_slice();
                    let has_parent = !parent_inv.is_identity();
                    out.par_chunks_mut(uw).enumerate().for_each(|(y, row)| {
                        let py = y as f32 + 0.5;
                        if !has_rot && !has_parent {
                            let dy = py - cy;
                            let v = dy * inv_h + 0.5;
                            if !(0.0..=1.0).contains(&v) {
                                return;
                            }
                            for x in 0..uw {
                                let mut u = ((x as f32 + 0.5) - cx) * inv_w + 0.5;
                                if (0.0..=1.0).contains(&u) {
                                    if flip {
                                        u = 1.0 - u;
                                    }
                                    let s = if let Some(ref l) = lut {
                                        let raw_rgb = sample_bilinear_f32(
                                            raw_slice,
                                            plate.width,
                                            plate.height,
                                            u,
                                            v,
                                        );
                                        apply_energy_curve(raw_rgb, l)
                                    } else {
                                        sample_bilinear_log8_to_lin(
                                            &plate.proxy_log8,
                                            plate.width,
                                            plate.height,
                                            u,
                                            v,
                                        )
                                    };
                                    row[x][0] += s[0];
                                    row[x][1] += s[1];
                                    row[x][2] += s[2];
                                }
                            }
                        } else {
                            for x in 0..uw {
                                let px = x as f32 + 0.5;
                                let (gx, gy) = if has_parent {
                                    parent_inv.apply(px, py)
                                } else {
                                    (px, py)
                                };
                                let dx = gx - cx;
                                let dy = gy - cy;
                                let (lx, ly) = if has_rot {
                                    (dx * cos_t + dy * sin_t, -dx * sin_t + dy * cos_t)
                                } else {
                                    (dx, dy)
                                };
                                let mut u = lx * inv_w + 0.5;
                                let v = ly * inv_h + 0.5;
                                if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                                    if flip {
                                        u = 1.0 - u;
                                    }
                                    let s = if let Some(ref l) = lut {
                                        let raw_rgb = sample_bilinear_f32(
                                            raw_slice,
                                            plate.width,
                                            plate.height,
                                            u,
                                            v,
                                        );
                                        apply_energy_curve(raw_rgb, l)
                                    } else {
                                        sample_bilinear_log8_to_lin(
                                            &plate.proxy_log8,
                                            plate.width,
                                            plate.height,
                                            u,
                                            v,
                                        )
                                    };
                                    row[x][0] += s[0];
                                    row[x][1] += s[1];
                                    row[x][2] += s[2];
                                }
                            }
                        }
                    });
                    if stop_plate_id == Some(id.as_str()) {
                        *stopped = true;
                    }
                }
                ReNodeSpec::Group {
                    id,
                    children,
                    absorption_curve,
                    masks,
                    mask_strength,
                    offset_x,
                    offset_y,
                    scale,
                    rotation_deg,
                    flip_x,
                    enabled,
                    ..
                } => {
                    let is_solo_group = solo_plate_id == Some(id.as_str());
                    if !*enabled && solo_plate_id.is_none() {
                        if stop_plate_id == Some(id.as_str()) {
                            *stopped = true;
                        }
                        continue;
                    }
                    let is_active_group = matches!(
                        override_mode,
                        HybridOverride::GroupFilterRaw { group_id, .. } if group_id == id.as_str()
                    );
                    let eff_curve = match override_mode {
                        HybridOverride::GroupFilterRaw {
                            group_id,
                            absorption_curve: override_curve,
                        } if group_id == id.as_str() => override_curve,
                        _ => absorption_curve,
                    };
                    let group_inv = ReAffine2D::inverse_from_transform(
                        cw as f32,
                        ch as f32,
                        *offset_x,
                        *offset_y,
                        *scale,
                        *rotation_deg,
                        *flip_x,
                    );
                    let total_inv = parent_inv.then(group_inv);
                    let child_solo = if is_solo_group { None } else { solo_plate_id };
                    let mut group_buf = vec![[0.0_f32; 3]; uw * uh];
                    self.eval_nodes_hybrid_filtered(
                        children,
                        &mut group_buf,
                        cw,
                        ch,
                        depth + 1,
                        override_mode,
                        force_raw || is_active_group,
                        child_solo,
                        stop_plate_id,
                        stopped,
                        total_inv,
                    );
                    if solo_plate_id.is_none() || is_solo_group {
                        if let Some(trans) = eval_group_transmission(eff_curve) {
                            apply_spectral_absorption_in_place(&mut group_buf, &trans);
                        }
                    }
                    let eff_masks = if solo_plate_id.is_none() || is_solo_group {
                        evaluate_group_masks_map(masks, *mask_strength, cw, ch)
                    } else {
                        None
                    };
                    if let Some(mask_map) = eff_masks {
                        if total_inv.is_identity() {
                            out.par_iter_mut()
                                .zip(group_buf.par_iter())
                                .zip(mask_map.par_iter())
                                .for_each(|((dst, &src), &m)| {
                                    dst[0] += src[0] * m;
                                    dst[1] += src[1] * m;
                                    dst[2] += src[2] * m;
                                });
                        } else {
                            let mw_f = cw as f32;
                            let mh_f = ch as f32;
                            let outside_m = 1.0 - mask_strength.clamp(0.0, 1.0);
                            out.par_chunks_mut(uw)
                                .zip(group_buf.par_chunks(uw))
                                .enumerate()
                                .for_each(|(y, (dst_row, src_row))| {
                                    let py = y as f32 + 0.5;
                                    for x in 0..uw {
                                        let (lx, ly) = total_inv.apply(x as f32 + 0.5, py);
                                        let m = if lx >= 0.0 && lx <= mw_f && ly >= 0.0 && ly <= mh_f {
                                            let mx = (lx - 0.5).clamp(0.0, (mw_f - 1.0).max(0.0));
                                            let my = (ly - 0.5).clamp(0.0, (mh_f - 1.0).max(0.0));
                                            let x0 = mx.floor() as usize;
                                            let y0 = my.floor() as usize;
                                            let x1 = (x0 + 1).min(uw.saturating_sub(1));
                                            let y1 = (y0 + 1).min(uh.saturating_sub(1));
                                            let fx = mx - x0 as f32;
                                            let fy = my - y0 as f32;
                                            let m00 = mask_map[y0 * uw + x0];
                                            let m10 = mask_map[y0 * uw + x1];
                                            let m01 = mask_map[y1 * uw + x0];
                                            let m11 = mask_map[y1 * uw + x1];
                                            (m00 * (1.0 - fx) + m10 * fx) * (1.0 - fy)
                                                + (m01 * (1.0 - fx) + m11 * fx) * fy
                                        } else {
                                            outside_m
                                        };
                                        dst_row[x][0] += src_row[x][0] * m;
                                        dst_row[x][1] += src_row[x][1] * m;
                                        dst_row[x][2] += src_row[x][2] * m;
                                    }
                                });
                        }
                    } else {
                        out.par_iter_mut()
                            .zip(group_buf.par_iter())
                            .for_each(|(dst, &src)| {
                                dst[0] += src[0];
                                dst[1] += src[1];
                                dst[2] += src[2];
                            });
                    }
                    if stop_plate_id == Some(id.as_str()) {
                        *stopped = true;
                    }
                }
            }
        }
    }
}

fn collect_plates_spec(
    nodes: &[ReNodeSpec],
    out: &mut Vec<(String, PathBuf, i32, Curve1D)>,
    depth: usize,
) {
    if depth > MAX_RE_GROUP_DEPTH {
        return;
    }
    for n in nodes {
        match n {
            ReNodeSpec::Plate {
                id,
                source_path,
                quarter_turns,
                energy_curve,
                ..
            } => {
                out.push((
                    id.clone(),
                    PathBuf::from(source_path),
                    *quarter_turns,
                    energy_curve.clone(),
                ));
            }
            ReNodeSpec::Group { children, .. } => {
                collect_plates_spec(children, out, depth + 1);
            }
        }
    }
}

fn find_group_node<'a>(nodes: &'a [ReNodeSpec], group_id: &str) -> Option<&'a ReNodeSpec> {
    for n in nodes {
        if let ReNodeSpec::Group { id, children, .. } = n {
            if id == group_id {
                return Some(n);
            }
            if let Some(found) = find_group_node(children, group_id) {
                return Some(found);
            }
        }
    }
    None
}

struct FullResPlate {
    width: u32,
    height: u32,
    pixels: Arc<Vec<[f32; 3]>>,
}

/// Evaluates a horizontal strip `[y_start .. y_start + strip_h)` of the Raw Engineer tree
/// at full resolution, keeping peak working memory bounded to ~12MB per nesting level.
#[allow(clippy::too_many_arguments)]
fn eval_nodes_strip(
    nodes: &[ReNodeSpec],
    plates: &HashMap<String, FullResPlate>,
    group_masks_cache: &HashMap<String, Vec<f32>>,
    mask_cache_w: u32,
    mask_cache_h: u32,
    out: &mut [[f32; 3]],
    canvas_w: u32,
    canvas_h: u32,
    y_start: u32,
    strip_h: u32,
    depth: usize,
    parent_inv: ReAffine2D,
) {
    if depth > MAX_RE_GROUP_DEPTH {
        return;
    }
    let uw = canvas_w as usize;
    let sh = strip_h as usize;
    for node in nodes {
        match node {
            ReNodeSpec::Plate {
                id,
                energy_curve,
                offset_x,
                offset_y,
                scale,
                rotation_deg,
                flip_x,
                enabled,
                ..
            } => {
                if !*enabled {
                    continue;
                }
                let Some(plate) = plates.get(id) else {
                    continue;
                };
                let lut = bake_curve_lut(
                    energy_curve,
                    CURVE_X_MIN,
                    CURVE_X_MAX,
                    CURVE_LUT_SAMPLES,
                    ExtrapolationMode::Tangent,
                );
                let (cx, cy, eff_w, eff_h) = plate_placement(
                    canvas_w,
                    canvas_h,
                    plate.width,
                    plate.height,
                    *offset_x,
                    *offset_y,
                    *scale,
                );
                let inv_w = 1.0 / eff_w;
                let inv_h = 1.0 / eff_h;
                let rot = if rotation_deg.is_finite() {
                    rotation_deg.clamp(-180.0, 180.0)
                } else {
                    0.0
                };
                let has_rot = rot.abs() >= 1e-4;
                let (sin_t, cos_t) = if has_rot {
                    rot.to_radians().sin_cos()
                } else {
                    (0.0, 1.0)
                };
                let flip = *flip_x;
                let has_parent = !parent_inv.is_identity();

                out.par_chunks_mut(uw).enumerate().for_each(|(sy, row)| {
                    let y = y_start + sy as u32;
                    let py = y as f32 + 0.5;
                    if !has_rot && !has_parent {
                        let dy = py - cy;
                        let v = dy * inv_h + 0.5;
                        if !(0.0..=1.0).contains(&v) {
                            return;
                        }
                        for x in 0..uw {
                            let mut u = ((x as f32 + 0.5) - cx) * inv_w + 0.5;
                            if (0.0..=1.0).contains(&u) {
                                if flip {
                                    u = 1.0 - u;
                                }
                                let s = sample_catmull_rom_f32(
                                    &plate.pixels,
                                    plate.width,
                                    plate.height,
                                    u,
                                    v,
                                );
                                let c = apply_energy_curve(s, &lut);
                                row[x][0] += c[0];
                                row[x][1] += c[1];
                                row[x][2] += c[2];
                            }
                        }
                    } else {
                        for x in 0..uw {
                            let px = x as f32 + 0.5;
                            let (gx, gy) = if has_parent {
                                parent_inv.apply(px, py)
                            } else {
                                (px, py)
                            };
                            let dx = gx - cx;
                            let dy = gy - cy;
                            let (lx, ly) = if has_rot {
                                (dx * cos_t + dy * sin_t, -dx * sin_t + dy * cos_t)
                            } else {
                                (dx, dy)
                            };
                            let mut u = lx * inv_w + 0.5;
                            let v = ly * inv_h + 0.5;
                            if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                                if flip {
                                    u = 1.0 - u;
                                }
                                let s = sample_catmull_rom_f32(
                                    &plate.pixels,
                                    plate.width,
                                    plate.height,
                                    u,
                                    v,
                                );
                                let c = apply_energy_curve(s, &lut);
                                row[x][0] += c[0];
                                row[x][1] += c[1];
                                row[x][2] += c[2];
                            }
                        }
                    }
                });
            }
            ReNodeSpec::Group {
                id,
                children,
                absorption_curve,
                mask_strength,
                offset_x,
                offset_y,
                scale,
                rotation_deg,
                flip_x,
                enabled,
                ..
            } => {
                if !*enabled {
                    continue;
                }
                let group_inv = ReAffine2D::inverse_from_transform(
                    canvas_w as f32,
                    canvas_h as f32,
                    *offset_x,
                    *offset_y,
                    *scale,
                    *rotation_deg,
                    *flip_x,
                );
                let total_inv = parent_inv.then(group_inv);
                let mut group_strip = vec![[0.0_f32; 3]; uw * sh];
                eval_nodes_strip(
                    children,
                    plates,
                    group_masks_cache,
                    mask_cache_w,
                    mask_cache_h,
                    &mut group_strip,
                    canvas_w,
                    canvas_h,
                    y_start,
                    strip_h,
                    depth + 1,
                    total_inv,
                );
                if let Some(trans) = eval_group_transmission(absorption_curve) {
                    apply_spectral_absorption_in_place(&mut group_strip, &trans);
                }
                if let Some(mask_map) = group_masks_cache.get(id) {
                    let mw = mask_cache_w as f32;
                    let mh = mask_cache_h as f32;
                    let muw = mask_cache_w as usize;
                    let has_xform = !total_inv.is_identity();
                    let outside_m = 1.0 - mask_strength.clamp(0.0, 1.0);
                    out.par_chunks_mut(uw)
                        .zip(group_strip.par_chunks(uw))
                        .enumerate()
                        .for_each(|(sy, (dst_row, src_row))| {
                            let y = y_start + sy as u32;
                            let py = y as f32 + 0.5;
                            for x in 0..uw {
                                let (gx, gy) = if has_xform {
                                    total_inv.apply(x as f32 + 0.5, py)
                                } else {
                                    (x as f32 + 0.5, py)
                                };
                                let u = gx / canvas_w as f32;
                                let v = gy / canvas_h as f32;
                                let m = if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                                    let mx = (u * mw - 0.5).clamp(0.0, (mw - 1.0).max(0.0));
                                    let my = (v * mh - 0.5).clamp(0.0, (mh - 1.0).max(0.0));
                                    let x0 = mx.floor() as usize;
                                    let y0 = my.floor() as usize;
                                    let x1 = (x0 + 1).min((mask_cache_w as usize).saturating_sub(1));
                                    let y1 = (y0 + 1).min((mask_cache_h as usize).saturating_sub(1));
                                    let fx = mx - x0 as f32;
                                    let fy = my - y0 as f32;
                                    let m00 = mask_map[y0 * muw + x0];
                                    let m10 = mask_map[y0 * muw + x1];
                                    let m01 = mask_map[y1 * muw + x0];
                                    let m11 = mask_map[y1 * muw + x1];
                                    (m00 * (1.0 - fx) + m10 * fx) * (1.0 - fy)
                                        + (m01 * (1.0 - fx) + m11 * fx) * fy
                                } else {
                                    outside_m
                                };
                                dst_row[x][0] += src_row[x][0] * m;
                                dst_row[x][1] += src_row[x][1] * m;
                                dst_row[x][2] += src_row[x][2] * m;
                            }
                        });
                } else {
                    out.par_iter_mut()
                        .zip(group_strip.par_iter())
                        .for_each(|(dst, &src)| {
                            dst[0] += src[0];
                            dst[1] += src[1];
                            dst[2] += src[2];
                        });
                }
            }
        }
    }
}

fn precompute_group_masks(
    nodes: &[ReNodeSpec],
    mask_w: u32,
    mask_h: u32,
    out: &mut HashMap<String, Vec<f32>>,
    depth: usize,
) {
    if depth > MAX_RE_GROUP_DEPTH {
        return;
    }
    for n in nodes {
        if let ReNodeSpec::Group {
            id,
            children,
            masks,
            mask_strength,
            ..
        } = n
        {
            if let Some(m) = evaluate_group_masks_map(masks, *mask_strength, mask_w, mask_h) {
                out.insert(id.clone(), m);
            }
            precompute_group_masks(children, mask_w, mask_h, out, depth + 1);
        }
    }
}

/// Chunked / strip-tiled full-resolution export of a Raw Engineer project into a standard
/// single-channel 32-bit IEEE float Bayer CFA `.pmdng` (`PMHDRv3`, ~50 MB at 12.5MP).
pub fn export_raw_engineer_to_pmdng(
    project: &ReProjectSpec,
    output_path: &Path,
) -> Result<ReExportReport, CoreError> {
    let mut flat_plates: Vec<(String, PathBuf, i32, Curve1D)> = Vec::new();
    collect_plates_spec(&project.nodes, &mut flat_plates, 0);
    if flat_plates.is_empty() {
        return Err(CoreError::Io("Raw Engineer project has no plates".into()));
    }
    if flat_plates.len() > MAX_RE_PLATES {
        flat_plates.truncate(MAX_RE_PLATES);
    }

    // Decode full-res plates sequentially, deduplicating shared (source_path, quarter_turns)
    let mut decoded_sources: HashMap<(PathBuf, i32), (u32, u32, Arc<Vec<[f32; 3]>>)> = HashMap::new();
    let mut plates_map: HashMap<String, FullResPlate> = HashMap::with_capacity(flat_plates.len());
    let mut canvas_w = 0_u32;
    let mut canvas_h = 0_u32;
    for (idx, (id, path, qt, _)) in flat_plates.iter().enumerate() {
        let key = (path.clone(), qt.rem_euclid(4));
        let (rw, rh, pix_arc) = if let Some(cached) = decoded_sources.get(&key) {
            (cached.0, cached.1, Arc::clone(&cached.2))
        } else {
            let img = decode_image_file(path, None)?;
            let (rw, rh, mut pix) =
                rotate_rec2020_quarter_turns(&img.linear_rec2020, img.width, img.height, *qt);
            normalize_plate_midgrey(&mut pix);
            let arc = Arc::new(pix);
            decoded_sources.insert(key, (rw, rh, Arc::clone(&arc)));
            (rw, rh, arc)
        };
        if idx == 0 {
            canvas_w = (rw & !1).max(2);
            canvas_h = (rh & !1).max(2);
        }
        plates_map.insert(
            id.clone(),
            FullResPlate {
                width: rw,
                height: rh,
                pixels: pix_arc,
            },
        );
    }
    let plate_count = plates_map.len();
    if canvas_w < 2 || canvas_h < 2 {
        return Err(CoreError::Io("invalid Raw Engineer canvas dimensions".into()));
    }

    // Precompute group masks at bounded resolution (up to 1024px long edge) for fast smooth SDF + gradient
    let mask_scale = (1024.0 / canvas_w.max(canvas_h) as f32).min(1.0);
    let mask_w = ((canvas_w as f32 * mask_scale).round() as u32).max(2);
    let mask_h = ((canvas_h as f32 * mask_scale).round() as u32).max(2);
    let mut group_masks_cache: HashMap<String, Vec<f32>> = HashMap::new();
    precompute_group_masks(&project.nodes, mask_w, mask_h, &mut group_masks_cache, 0);

    // Pass 1: Strip-chunked evaluation streaming unnormalized RGGB f32 to temporary scratch file
    let tmp_path = output_path.with_extension("pmdng.tmp_bayer");
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Io(format!("create output dir failed: {e}")))?;
        }
    }
    let mut global_peak = 0.0_f32;
    {
        let tmp_file = File::create(&tmp_path)
            .map_err(|e| CoreError::Io(format!("create temp bayer strip failed: {e}")))?;
        let mut tmp_writer = BufWriter::with_capacity(1024 * 1024, tmp_file);
        let ow = canvas_w as usize;
        let mut row_bytes = vec![0_u8; ow * 4];

        let mut y_start = 0_u32;
        while y_start < canvas_h {
            let strip_h = EXPORT_STRIP_ROWS.min(canvas_h - y_start);
            let mut strip_buf = vec![[0.0_f32; 3]; ow * (strip_h as usize)];
            eval_nodes_strip(
                &project.nodes,
                &plates_map,
                &group_masks_cache,
                mask_w,
                mask_h,
                &mut strip_buf,
                canvas_w,
                canvas_h,
                y_start,
                strip_h,
                0,
                ReAffine2D::identity(),
            );
            for sy in 0..strip_h as usize {
                let abs_y = (y_start as usize) + sy;
                let is_even_y = (abs_y & 1) == 0;
                let row = &strip_buf[sy * ow..(sy + 1) * ow];
                for x in 0..ow {
                    let p = row[x];
                    let c = match (is_even_y, (x & 1) == 0) {
                        (true, true) => p[0],
                        (false, false) => p[2],
                        _ => p[1],
                    };
                    let v = if c.is_finite() { c.max(0.0) } else { 0.0 };
                    if v > global_peak {
                        global_peak = v;
                    }
                    let off = x * 4;
                    row_bytes[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
                tmp_writer
                    .write_all(&row_bytes)
                    .map_err(|e| CoreError::Io(e.to_string()))?;
            }
            y_start += strip_h;
        }
        tmp_writer
            .flush()
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }

    // Free full-res plates before streaming final DNG write
    drop(plates_map);
    drop(group_masks_cache);

    // Pass 2: Stream normalized 32-bit IEEE float Bayer CFA DNG 1.4 (`PMHDRv3`)
    let baseline_ev = if global_peak > 1.0 {
        ((global_peak.log2() * 4.0).ceil() * 0.25).clamp(0.0, 20.0)
    } else {
        0.0
    };
    let inv_norm = 1.0 / baseline_ev.exp2();

    let res = stream_temp_bayer_to_pmdng(
        &tmp_path,
        output_path,
        canvas_w,
        canvas_h,
        baseline_ev,
        inv_norm,
        plate_count as u32,
    );
    let _ = std::fs::remove_file(&tmp_path);
    res?;

    Ok(ReExportReport {
        ok: true,
        width: canvas_w,
        height: canvas_h,
        baseline_exposure_ev: baseline_ev,
        peak_linear: global_peak,
        output_path: output_path.display().to_string(),
        plate_count,
    })
}

fn stream_temp_bayer_to_pmdng(
    tmp_bayer_path: &Path,
    output_path: &Path,
    out_w: u32,
    out_h: u32,
    baseline_ev: f32,
    inv_norm: f32,
    plate_count: u32,
) -> Result<(), CoreError> {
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
    if pixel_bytes_u64 > u32::MAX as u64 - 4096 {
        return Err(CoreError::Io("bayer float32 pmdng exceeds 4GB Classic TIFF limit".into()));
    }
    let pixel_byte_count = pixel_bytes_u64 as u32;

    tags.push((0x00FE, TagVal::InlineU32(0)));
    tags.push((0x0100, TagVal::InlineU32(out_w)));
    tags.push((0x0101, TagVal::InlineU32(out_h)));
    tags.push((0x0102, TagVal::InlineU16(32)));
    tags.push((0x0103, TagVal::InlineU16(1)));
    tags.push((0x0106, TagVal::InlineU16(32803))); // CFA
    push_ascii(&mut tags, 0x010F, "Photon Meteor");
    push_ascii(&mut tags, 0x0110, "Photon Meteor Raw Engineer");
    let strip_offset_tag_idx = tags.len();
    tags.push((0x0111, TagVal::InlineU32(0)));
    tags.push((0x0112, TagVal::InlineU16(1)));
    tags.push((0x0115, TagVal::InlineU16(1)));
    tags.push((0x0116, TagVal::InlineU32(out_h)));
    tags.push((0x0117, TagVal::InlineU32(pixel_byte_count)));
    tags.push((0x011C, TagVal::InlineU16(1)));
    push_ascii(&mut tags, 0x0131, "Photon Meteor Raw Engineer");
    tags.push((0x0153, TagVal::InlineU16(3))); // IEEE Floating Point
    {
        let mut dim = Vec::with_capacity(4);
        dim.extend_from_slice(&2_u16.to_le_bytes());
        dim.extend_from_slice(&2_u16.to_le_bytes());
        tags.push((0x828D, TagVal::Extra { typ: 3, count: 2, data: dim }));
    }
    tags.push((0x828E, TagVal::InlineBytes4([0, 1, 1, 2]))); // RGGB
    tags.push((0xC612, TagVal::InlineBytes4([1, 4, 0, 0])));
    tags.push((0xC613, TagVal::InlineBytes4([1, 4, 0, 0])));
    push_ascii(&mut tags, 0xC614, "Photon Meteor Raw Engineer");
    tags.push((0xC616, TagVal::Extra { typ: 1, count: 3, data: vec![0, 1, 2] }));
    tags.push((0xC617, TagVal::InlineU16(1)));
    {
        let mut bl = Vec::with_capacity(8);
        bl.extend_from_slice(&0_u32.to_le_bytes());
        bl.extend_from_slice(&1_u32.to_le_bytes());
        tags.push((0xC61A, TagVal::Extra { typ: 5, count: 1, data: bl }));
    }
    tags.push((0xC61D, TagVal::InlineU32(1)));
    {
        let mut ds = Vec::with_capacity(16);
        for _ in 0..2 {
            ds.extend_from_slice(&1_u32.to_le_bytes());
            ds.extend_from_slice(&1_u32.to_le_bytes());
        }
        tags.push((0xC61E, TagVal::Extra { typ: 5, count: 2, data: ds }));
    }
    {
        let mut dco = Vec::with_capacity(16);
        for _ in 0..2 {
            dco.extend_from_slice(&0_u32.to_le_bytes());
            dco.extend_from_slice(&1_u32.to_le_bytes());
        }
        tags.push((0xC61F, TagVal::Extra { typ: 5, count: 2, data: dco }));
    }
    {
        let mut dcs = Vec::with_capacity(16);
        dcs.extend_from_slice(&out_w.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        dcs.extend_from_slice(&out_h.to_le_bytes());
        dcs.extend_from_slice(&1_u32.to_le_bytes());
        tags.push((0xC620, TagVal::Extra { typ: 5, count: 2, data: dcs }));
    }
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
    tags.push((0xC65A, TagVal::InlineU16(21)));
    {
        let mut aa = Vec::with_capacity(16);
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&0_u32.to_le_bytes());
        aa.extend_from_slice(&out_h.to_le_bytes());
        aa.extend_from_slice(&out_w.to_le_bytes());
        tags.push((0xC68D, TagVal::Extra { typ: 4, count: 4, data: aa }));
    }

    debug_assert!(tags.windows(2).all(|w| w[0].0 < w[1].0));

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
    while (extra_base + extra_buf.len() as u32) % 16 != 0 {
        extra_buf.push(0);
    }
    let pixel_offset = extra_base + extra_buf.len() as u32;
    tags[strip_offset_tag_idx].1 = TagVal::InlineU32(pixel_offset);

    let file = File::create(output_path)
        .map_err(|e| CoreError::Io(format!("create {} failed: {e}", output_path.display())))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);

    writer.write_all(b"II").map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&42_u16.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&ifd_offset.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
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
    writer.write_all(&0_u32.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&extra_buf).map_err(|e| CoreError::Io(e.to_string()))?;

    // Stream normalized f32 samples in 1 MB chunks from temp file
    let tmp_in = File::open(tmp_bayer_path)
        .map_err(|e| CoreError::Io(format!("open temp bayer strip failed: {e}")))?;
    let mut reader = BufReader::with_capacity(1024 * 1024, tmp_in);
    let mut chunk = vec![0_u8; 1024 * 1024];
    let mut remaining = pixel_bytes_u64 as usize;
    while remaining > 0 {
        let to_read = remaining.min(chunk.len()) & !3;
        if to_read == 0 {
            break;
        }
        reader
            .read_exact(&mut chunk[..to_read])
            .map_err(|e| CoreError::Io(e.to_string()))?;
        if (inv_norm - 1.0).abs() > 1e-7 {
            for b in chunk[..to_read].chunks_exact_mut(4) {
                let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let nv = (v * inv_norm).clamp(0.0, 1.0);
                b.copy_from_slice(&nv.to_le_bytes());
            }
        }
        writer
            .write_all(&chunk[..to_read])
            .map_err(|e| CoreError::Io(e.to_string()))?;
        remaining -= to_read;
    }

    writer.write_all(b"PMHDRv3\0").map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&baseline_ev.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.write_all(&plate_count.to_le_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_image_file;
    use crate::double_exposure::write_bayer_float32_rec2020_dng;

    #[test]
    fn nested_groups_spectral_filter_sdf_mask_and_chunked_export() {
        let dir = std::env::temp_dir().join("pm_re_test_nested");
        let _ = std::fs::create_dir_all(&dir);
        let p1 = dir.join("p1.pmdng");
        let p2 = dir.join("p2.pmdng");
        let out = dir.join("out_re.pmdng");

        // p1 = neutral 0.4, p2 = neutral 0.8 (both 64x48)
        write_bayer_float32_rec2020_dng(&p1, 64, 48, &vec![[0.4, 0.4, 0.4]; 64 * 48]).unwrap();
        write_bayer_float32_rec2020_dng(&p2, 64, 48, &vec![[0.8, 0.8, 0.8]; 64 * 48]).unwrap();

        // Right-half polygon cutout (x in [0.5..1.0], y in [0.0..1.0])
        let right_half_poly = vec![
            RePolygonVertex { x: 0.5, y: 0.0, smooth: false },
            RePolygonVertex { x: 1.0, y: 0.0, smooth: false },
            RePolygonVertex { x: 1.0, y: 1.0, smooth: false },
            RePolygonVertex { x: 0.5, y: 1.0, smooth: false },
        ];
        // Group emphasizes blue/green (380-560nm), filtering red wavelengths (620-780nm) heavily
        let red_absorb = Curve1D {
            points: vec![
                CurvePoint { x: 380.0, y: 0.9 },
                CurvePoint { x: 560.0, y: 0.9 },
                CurvePoint { x: 620.0, y: 0.0 },
                CurvePoint { x: 780.0, y: 0.0 },
            ],
        };

        let project = ReProjectSpec {
            canvas_width: 64,
            canvas_height: 48,
            nodes: vec![
                ReNodeSpec::Plate {
                    id: "plate_1".into(),
                    source_path: p1.display().to_string(),
                    source_name: "p1.pmdng".into(),
                    quarter_turns: 0,
                    energy_curve: Curve1D::linear_exposure_identity(),
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                },
                ReNodeSpec::Group {
                    id: "grp_1".into(),
                    name: "RedCut Masked".into(),
                    absorption_curve: red_absorb,
                    mask_strength: 1.0,
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                    masks: vec![ReMaskSpec {
                        id: "m1".into(),
                        name: "RightHalf".into(),
                        vertices: right_half_poly,
                        strength: 1.0,
                        feather_in: 0.0,
                        feather_out: 0.0,
                        feather_in_px: 0.0,
                        feather_out_px: 0.0,
                        gradient_strength: 0.0,
                        gradient_angle_deg: 0.0,
                        invert: false,
                    }],
                    children: vec![ReNodeSpec::Plate {
                        id: "plate_2".into(),
                        source_path: p2.display().to_string(),
                        source_name: "p2.pmdng".into(),
                        quarter_turns: 0,
                        energy_curve: Curve1D::linear_exposure_identity(),
                        offset_x: 0.0,
                        offset_y: 0.0,
                        scale: 1.0,
                        rotation_deg: 0.0,
                        flip_x: false,
                    enabled: true,
                    }],
                },
            ],
        };

        // Preview session works with 8-bit proxies + real RAW curve/group previews
        let session = RawEngineerSession::open_from_project(&project, 256).unwrap();
        let (pw, ph, rgba) = session.render_main_preview_rgba(&project);
        assert_eq!((pw, ph), (64, 48));
        assert_eq!(rgba.len(), 64 * 48 * 4);
        let (_, _, grp_rgba) = session
            .render_group_filter_raw_preview(&project, "grp_1", &default_absorption_curve())
            .unwrap();
        assert_eq!(grp_rgba.len(), 64 * 48 * 4);

        // Full-res chunked export produces 1-channel 32-bit float Bayer CFA .pmdng
        let report = export_raw_engineer_to_pmdng(&project, &out).unwrap();
        assert!(report.ok);
        assert_eq!((report.width, report.height), (64, 48));
        let bytes = std::fs::metadata(&out).unwrap().len();
        assert!(bytes > 64 * 48 * 4 && bytes < 64 * 48 * 4 + 4096);

        let dec = decode_image_file(&out, None).unwrap();
        // Left side (x=12): mask=0 -> only plate_1 (~0.4, 0.4, 0.4)
        let left = dec.linear_rec2020[24 * 64 + 12];
        assert!((left[0] - 0.4).abs() < 0.03, "left R got {}", left[0]);
        assert!((left[2] - 0.4).abs() < 0.03, "left B got {}", left[2]);
        // Right side (x=50): plate_1 + red-absorbed plate_2 -> B (~1.2) >> R (~0.5)
        let right = dec.linear_rec2020[24 * 64 + 50];
        assert!(right[2] > 1.0, "right B should be >1.0 (unabsorbed sum), got {}", right[2]);
        assert!(right[0] < right[2] - 0.35, "right R should be strongly absorbed vs B: R={} B={}", right[0], right[2]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mask_sdf_feather_and_local_bbox_gradient_work() {
        // 40x40 canvas with a 20x20 square polygon cutout in [0.25..0.75, 0.25..0.75]
        let mask = ReMaskSpec {
            id: "m".into(),
            name: "box".into(),
            vertices: vec![
                RePolygonVertex { x: 0.25, y: 0.25, smooth: false },
                RePolygonVertex { x: 0.75, y: 0.25, smooth: false },
                RePolygonVertex { x: 0.75, y: 0.75, smooth: false },
                RePolygonVertex { x: 0.25, y: 0.75, smooth: false },
            ],
            strength: 1.0,
            feather_in: 0.25,
            feather_out: 0.25,
            feather_in_px: 0.0,
            feather_out_px: 0.0,
            gradient_strength: 0.8,
            gradient_angle_deg: 0.0, // Default 0 deg = +Y direction: top edge solid, bottom edge faded
            invert: false,
        };
        let map = evaluate_single_mask_map(&mask, 40, 40);
        // Outward feathering creates non-zero alpha just outside left border (x=8, y=20)
        assert!(map[20 * 40 + 8] > 0.05 && map[20 * 40 + 8] < 0.95);
        // Local gradient: inside-top (x=20, y=15) should be significantly higher than inside-bottom (x=20, y=25)
        assert!(
            map[15 * 40 + 20] > map[25 * 40 + 20] + 0.15,
            "expected top={} > bottom={}",
            map[15 * 40 + 20],
            map[25 * 40 + 20]
        );
    }

    #[test]
    fn polygon_cutout_sdf_is_razor_sharp_at_zero_and_strictly_monotonic_inward() {
        let make = |fi: f32, fo: f32, smooth: bool| ReMaskSpec {
            id: "poly".into(),
            name: "Poly".into(),
            vertices: vec![
                RePolygonVertex { x: 0.25, y: 0.25, smooth },
                RePolygonVertex { x: 0.75, y: 0.25, smooth },
                RePolygonVertex { x: 0.75, y: 0.75, smooth },
                RePolygonVertex { x: 0.25, y: 0.75, smooth },
            ],
            strength: 1.0,
            feather_in: fi,
            feather_out: fo,
            feather_in_px: 0.0,
            feather_out_px: 0.0,
            gradient_strength: 0.0,
            gradient_angle_deg: 0.0,
            invert: false,
        };
        let m0 = evaluate_single_mask_map(&make(0.0, 0.0, false), 80, 80);
        let m_low = evaluate_single_mask_map(&make(0.08, 0.0, false), 80, 80);
        let m_mid = evaluate_single_mask_map(&make(0.35, 0.0, false), 80, 80);
        assert!((m0[40 * 80 + 40] - 1.0).abs() < 1e-4);
        assert!(m0[5 * 80 + 5] < 1e-4);
        let idx_edge = 40 * 80 + 20;
        assert!(
            m0[idx_edge] > m_low[idx_edge] && m_low[idx_edge] > m_mid[idx_edge],
            "expected monotonic inward softening: m0={} > m_low={} > m_mid={}",
            m0[idx_edge],
            m_low[idx_edge],
            m_mid[idx_edge]
        );
        let m_smooth = evaluate_single_mask_map(&make(0.0, 0.0, true), 80, 80);
        assert!((m_smooth[40 * 80 + 40] - 1.0).abs() < 1e-4);
        assert!(m_smooth[20 * 80 + 20] < m0[20 * 80 + 20] + 1e-3);
    }

    #[test]
    fn default_curves_have_three_points_and_group_mask_strength_defaults_to_95_pct() {
        assert_eq!(default_energy_curve().points.len(), 3);
        assert_eq!(default_absorption_curve().points.len(), 3);
        assert!((default_absorption_curve().points[1].x - 580.0).abs() < 1e-4);
        let grp_json = r#"{"kind":"group","id":"g1","name":"Group 1","children":[]}"#;
        let node: ReNodeSpec = serde_json::from_str(grp_json).unwrap();
        match node {
            ReNodeSpec::Group { mask_strength, absorption_curve, .. } => {
                assert!((mask_strength - 0.95).abs() < 1e-4);
                assert_eq!(absorption_curve.points.len(), 3);
            }
            _ => panic!("expected group"),
        }
    }

    #[test]
    fn solo_preview_of_group_id_renders_group_stacked_plates_only() {
        let dir = std::env::temp_dir().join(format!(
            "photon_re_group_solo_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("p1.png");
        let p2 = dir.join("p2.png");
        let write_solid = |path: &std::path::Path, rgb: [u8; 3]| {
            let mut img = image::RgbImage::new(16, 16);
            for px in img.pixels_mut() {
                *px = image::Rgb(rgb);
            }
            img.save(path).unwrap();
        };
        write_solid(&p1, [200, 10, 10]);
        write_solid(&p2, [10, 10, 200]);
        let project = ReProjectSpec {
            canvas_width: 16,
            canvas_height: 16,
            nodes: vec![
                ReNodeSpec::Plate {
                    id: "p_out".into(),
                    source_path: p1.to_string_lossy().to_string(),
                    source_name: "p1".into(),
                    quarter_turns: 0,
                    energy_curve: default_energy_curve(),
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                },
                ReNodeSpec::Group {
                    id: "g_solo".into(),
                    name: "G".into(),
                    children: vec![ReNodeSpec::Plate {
                        id: "p_in".into(),
                        source_path: p2.to_string_lossy().to_string(),
                        source_name: "p2".into(),
                        quarter_turns: 0,
                        energy_curve: default_energy_curve(),
                        offset_x: 0.0,
                        offset_y: 0.0,
                        scale: 1.0,
                        rotation_deg: 0.0,
                        flip_x: false,
                        enabled: true,
                    }],
                    absorption_curve: default_absorption_curve(),
                    masks: Vec::new(),
                    mask_strength: 0.95,
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                },
            ],
        };
        let session = RawEngineerSession::open_from_project(&project, 64).unwrap();
        let (w, h, rgba) = session.render_filtered_preview_rgba(&project, Some("g_solo"), None);
        assert_eq!((w, h), (16, 16));
        let idx = (8 * 16 + 8) * 4;
        assert!(rgba[idx + 2] > rgba[idx] + 40, "group solo must render blue child only, got {:?}", &rgba[idx..idx+3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proxy_log8_and_single_pass_agx_match_double_exposure_brightness() {
        // Mid-grey 0.18 linear Rec.2020 must survive Log2 8-bit proxy round-trip accurately
        let code = linear_to_proxy_log8(0.18);
        let decoded = proxy_log8_lut()[code as usize];
        assert!((decoded - 0.18).abs() < 0.01, "expected ~0.18, got {decoded}");
        // Single-pass AgX output must match double_exposure::agx_drt_rec2020_to_srgb directly
        let disp = agx_drt_rec2020_to_srgb([decoded, decoded, decoded], PREVIEW_LATITUDE_STOPS);
        let ref_disp = crate::double_exposure::agx_drt_rec2020_to_srgb([0.18, 0.18, 0.18], 12.0);
        assert!((disp[0] - ref_disp[0]).abs() < 0.02);
        assert_eq!(MAX_RE_PLATES, 50);
    }

    #[test]
    fn round184_raw_engineer_32ev_and_restore_three_layer_curves() {
        // Curve editor grid unified back to [-6, +6] EV while internal LUT keeps full 32-stop [-16, +16] EV headroom
        assert_eq!(CURVE_X_MIN, -6.0);
        assert_eq!(CURVE_X_MAX, 6.0);
        assert_eq!(RESTORE_LUT_X_MIN, -16.0);
        assert_eq!(RESTORE_LUT_X_MAX, 16.0);
        let def = default_energy_curve();
        assert_eq!(def.points.first().unwrap().x, -6.0);
        assert_eq!(def.points.last().unwrap().x, 6.0);

        // Default 3-layer Restore curves: exact normalized control points mapped to [-6, +6] EV
        let c0 = build_restore_three_layer_curves(0.0, 0.0);
        assert!((c0[0].points[1].y - 3.0).abs() < 1e-4, "A default y=+3 EV (0.75)");
        assert!((c0[1].points[1].y - (-6.0 + 12.0 * 0.42)).abs() < 1e-4, "C default y=0.42");
        assert!((c0[1].points[2].y - (-6.0 + 12.0 * 0.63)).abs() < 1e-4, "B default y=0.63");
        assert!((c0[2].points[1].y - (-6.0 + 12.0 * 0.37)).abs() < 1e-4, "D default y=0.37");

        // Brights +1.0 -> A +0.25 (+3 EV -> +6 EV), B +0.0625 (0.63 -> 0.6925, 0.25x)
        let c_hi = build_restore_three_layer_curves(1.0, 0.0);
        assert!((c_hi[0].points[1].y - 6.0).abs() < 1e-4);
        assert!((c_hi[1].points[2].y - (-6.0 + 12.0 * 0.6925)).abs() < 1e-4);

        // Darks -1.0 -> D -0.25 (0.37 -> 0.12), C -0.0625 (0.42 -> 0.3575, 0.25x)
        let c_sh = build_restore_three_layer_curves(0.0, -1.0);
        assert!((c_sh[2].points[1].y - (-6.0 + 12.0 * 0.12)).abs() < 1e-4);
        assert!((c_sh[1].points[1].y - (-6.0 + 12.0 * 0.3575)).abs() < 1e-4);

        // Direct Raw Engineer 3-layer energy sum matches stacking the 3 curves directly
        let id = Curve1D::linear_exposure_identity();
        let lut_neu = bake_restore_combined_ev_lut(0.0, 0.0, -6.0, 2.4, 0.0, &id);
        let lut_hi = bake_restore_combined_ev_lut(1.0, 0.0, -6.0, 2.4, 0.0, &id);
        let lut_sh = bake_restore_combined_ev_lut(0.0, 1.0, -6.0, 2.4, 0.0, &id);
        assert!(eval_restore_ev_lut(&lut_neu, 0.0).abs() < 0.35, "neutral 3-layer stays near original brightness");
        assert!(eval_restore_ev_lut(&lut_hi, 2.44) > eval_restore_ev_lut(&lut_neu, 2.44) + 1.2);
        assert!(eval_restore_ev_lut(&lut_sh, -2.0) > eval_restore_ev_lut(&lut_neu, -2.0) + 1.0);
    }

    #[test]
    fn group_mask_strength_controls_physical_blocking_outside_cutout() {
        // Left-half polygon cutout: x in [0.0..0.5] open, x in [0.5..1.0] blocked
        let mask = ReMaskSpec {
            id: "m_phys".into(),
            name: "Cutout 1".into(),
            vertices: vec![
                RePolygonVertex { x: 0.0, y: 0.0, smooth: false },
                RePolygonVertex { x: 0.5, y: 0.0, smooth: false },
                RePolygonVertex { x: 0.5, y: 1.0, smooth: false },
                RePolygonVertex { x: 0.0, y: 1.0, smooth: false },
            ],
            strength: 1.0,
            feather_in: 0.0,
            feather_out: 0.0,
            feather_in_px: 0.0,
            feather_out_px: 0.0,
            gradient_strength: 0.0,
            gradient_angle_deg: 0.0,
            invert: false,
        };
        let full_block = evaluate_group_masks_map(&[mask.clone()], 1.0, 4, 1).unwrap();
        assert!((full_block[0] - 1.0).abs() < 1e-4 && full_block[3] < 1e-4);

        // Half-strength physical mask: cutout stays 1.0, outside transmits 0.5
        let half_block = evaluate_group_masks_map(&[mask], 0.5, 4, 1).unwrap();
        assert!((half_block[0] - 1.0).abs() < 1e-4, "inside cutout must remain 1.0");
        assert!((half_block[3] - 0.5).abs() < 1e-4, "outside cutout must transmit 1-S = 0.5");
    }

    #[test]
    fn gradient_strength_one_completely_blocks_far_edge_even_with_outward_feather() {
        let mask = ReMaskSpec {
            id: "m_grad".into(),
            name: "box".into(),
            vertices: vec![
                RePolygonVertex { x: 0.25, y: 0.25, smooth: false },
                RePolygonVertex { x: 0.75, y: 0.25, smooth: false },
                RePolygonVertex { x: 0.75, y: 0.75, smooth: false },
                RePolygonVertex { x: 0.25, y: 0.75, smooth: false },
            ],
            strength: 1.0,
            feather_in: 0.0,
            feather_out: 0.15,
            feather_in_px: 0.0,
            feather_out_px: 0.0,
            gradient_strength: 1.0,
            gradient_angle_deg: 0.0,
            invert: false,
        };
        let map = evaluate_single_mask_map(&mask, 40, 40);
        // Far bottom edge of core (y=29) and outward feather past it (y=31) must be completely blocked (0.0)
        assert!(map[29 * 40 + 20] < 0.02, "far edge should be ~0, got {}", map[29 * 40 + 20]);
        assert!(map[31 * 40 + 20] < 0.01, "outward feather past far edge should be 0, got {}", map[31 * 40 + 20]);
        // Top edge of core (y=10) stays fully open (~1.0)
        assert!(map[10 * 40 + 20] > 0.95, "open edge should stay ~1.0, got {}", map[10 * 40 + 20]);
    }

    #[test]
    fn round140_plate_enabled_solo_stop_and_thumbnail() {
        let mut plates = HashMap::new();
        let red = vec![[1.0_f32, 0.0, 0.0]; 16 * 16];
        let blue = vec![[0.0_f32, 0.0, 1.0]; 16 * 16];
        let curve = default_energy_curve();
        plates.insert(
            "p1".to_string(),
            CachedRePlate {
                width: 16,
                height: 16,
                raw_rec2020: Arc::new(red.clone()),
                proxy_log8: bake_plate_proxy_log8(&red, &curve),
            },
        );
        plates.insert(
            "p2".to_string(),
            CachedRePlate {
                width: 16,
                height: 16,
                raw_rec2020: Arc::new(blue.clone()),
                proxy_log8: bake_plate_proxy_log8(&blue, &curve),
            },
        );
        let session = RawEngineerSession {
            canvas_w: 16,
            canvas_h: 16,
            plates,
        };
        let proj = ReProjectSpec {
            canvas_width: 16,
            canvas_height: 16,
            nodes: vec![
                ReNodeSpec::Plate {
                    id: "p1".into(),
                    source_path: String::new(),
                    source_name: "p1".into(),
                    quarter_turns: 0,
                    energy_curve: default_energy_curve(),
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                },
                ReNodeSpec::Plate {
                    id: "p2".into(),
                    source_path: String::new(),
                    source_name: "p2".into(),
                    quarter_turns: 0,
                    energy_curve: default_energy_curve(),
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: false,
                },
            ],
        };
        let (_, _, rgba_main) = session.render_main_preview_rgba(&proj);
        assert!(rgba_main[0] > rgba_main[2] + 50, "main={:?}", &rgba_main[..4]);
        let (_, _, rgba_solo) = session.render_filtered_preview_rgba(&proj, Some("p2"), None);
        assert!(rgba_solo[2] > rgba_solo[0] + 50, "solo={:?}", &rgba_solo[..4]);
        let mut proj_both = proj.clone();
        if let ReNodeSpec::Plate { enabled, .. } = &mut proj_both.nodes[1] {
            *enabled = true;
        }
        let (_, _, rgba_stop) = session.render_filtered_preview_rgba(&proj_both, None, Some("p1"));
        assert!(rgba_stop[0] > rgba_stop[2] + 50, "stop={:?}", &rgba_stop[..4]);
        let (tw, th, thumb) = session.render_plate_thumbnail_rgba("p2", 32).unwrap();
        assert_eq!((tw, th), (32, 32));
        assert_eq!(thumb.len(), 32 * 32 * 4);
        assert!(thumb[2] > thumb[0] + 50, "thumb={:?}", &thumb[..4]);
        let (_, _, eff_w, _) = plate_placement(100, 100, 100, 100, 0.0, 0.0, 4.0);
        assert!((eff_w - 400.0).abs() < 1e-3);
    }

    #[test]
    fn round142_group_transform_moves_children_and_cutout_together() {
        let dir = std::env::temp_dir().join("pm_re_r142_group_xform");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("plate_bright.pmdng");
        let out = dir.join("out_xform.pmdng");
        write_bayer_float32_rec2020_dng(&p1, 64, 48, &vec![[0.8, 0.8, 0.8]; 64 * 48]).unwrap();

        // Cutout covers left quarter [0..0.25] in group-local normalized coords
        let left_quarter_poly = vec![
            RePolygonVertex { x: 0.0, y: 0.0, smooth: false },
            RePolygonVertex { x: 0.25, y: 0.0, smooth: false },
            RePolygonVertex { x: 0.25, y: 1.0, smooth: false },
            RePolygonVertex { x: 0.0, y: 1.0, smooth: false },
        ];
        // Shift entire group right by +0.5 (32px), so cutout should land on [32..48]
        let project = ReProjectSpec {
            canvas_width: 64,
            canvas_height: 48,
            nodes: vec![ReNodeSpec::Group {
                id: "grp_move".into(),
                name: "Moved Group".into(),
                absorption_curve: default_absorption_curve(),
                mask_strength: 1.0,
                offset_x: 0.5,
                offset_y: 0.0,
                scale: 1.0,
                rotation_deg: 0.0,
                flip_x: false,
                enabled: true,
                masks: vec![ReMaskSpec {
                    id: "m_left".into(),
                    name: "LeftQ".into(),
                    vertices: left_quarter_poly,
                    strength: 1.0,
                    feather_in: 0.0,
                    feather_out: 0.0,
                    feather_in_px: 0.0,
                    feather_out_px: 0.0,
                    gradient_strength: 0.0,
                    gradient_angle_deg: 0.0,
                    invert: false,
                }],
                children: vec![ReNodeSpec::Plate {
                    id: "plate_1".into(),
                    source_path: p1.display().to_string(),
                    source_name: "plate_bright.pmdng".into(),
                    quarter_turns: 0,
                    energy_curve: Curve1D::linear_exposure_identity(),
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                }],
            }],
        };

        let report = export_raw_engineer_to_pmdng(&project, &out).unwrap();
        assert!(report.ok);
        let dec = decode_image_file(&out, None).unwrap();
        // Original left spot (x=8) is now outside the shifted group -> dark (~0)
        let old_spot = dec.linear_rec2020[24 * 64 + 8];
        assert!(old_spot[1] < 0.05, "x=8 should be dark after +0.5 shift, got {}", old_spot[1]);
        // Shifted spot (x=40) is inside the shifted cutout + plate -> bright (~0.8)
        let new_spot = dec.linear_rec2020[24 * 64 + 40];
        assert!(new_spot[1] > 0.65, "x=40 should be bright after +0.5 shift, got {}", new_spot[1]);
        // Far right (x=58) is outside cutout [32..48] -> blocked (~0)
        let blocked_spot = dec.linear_rec2020[24 * 64 + 58];
        assert!(blocked_spot[1] < 0.05, "x=58 should be blocked, got {}", blocked_spot[1]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round172_invert_cutout_mask_opens_outside_and_blocks_inside_with_smooth_feather() {
        let base_mask = ReMaskSpec {
            id: "m_inv".into(),
            name: "CenterBox".into(),
            vertices: vec![
                RePolygonVertex { x: 0.30, y: 0.30, smooth: false },
                RePolygonVertex { x: 0.70, y: 0.30, smooth: false },
                RePolygonVertex { x: 0.70, y: 0.70, smooth: false },
                RePolygonVertex { x: 0.30, y: 0.70, smooth: false },
            ],
            strength: 1.0,
            feather_in: 0.20,
            feather_out: 0.15,
            feather_in_px: 0.0,
            feather_out_px: 0.0,
            gradient_strength: 0.0,
            gradient_angle_deg: 0.0,
            invert: false,
        };
        let mut inv_mask = base_mask.clone();
        inv_mask.invert = true;

        let w = 80_u32;
        let h = 80_u32;
        let normal = evaluate_single_mask_map(&base_mask, w, h);
        let inverted = evaluate_single_mask_map(&inv_mask, w, h);

        // Exact complement pixel-by-pixel when gradient_strength == 0
        for (a, b) in normal.iter().zip(inverted.iter()) {
            assert!(
                ((a + b) - 1.0).abs() < 1e-5,
                "inverted mask should complement normal mask: a={a}, b={b}"
            );
        }
        // Center (inside polygon) is blocked (~0), outer corner is open (~1)
        assert!(inverted[40 * 80 + 40] < 0.02, "inside center should be blocked");
        assert!(inverted[2 * 80 + 2] > 0.98, "outside corner should be open");

        // Monotonic smooth transition from center (x=40) outward to left border (x=0)
        for x in (1..=40).rev() {
            let cur = inverted[40 * 80 + x];
            let next = inverted[40 * 80 + (x - 1)];
            assert!(
                next + 1e-5 >= cur,
                "inverted feather should be monotonically non-decreasing outward at x={x}: cur={cur}, next={next}"
            );
        }

        // With gradient_strength > 0 on inverted mask, exterior top (y=4) > exterior bottom (y=76)
        let mut inv_grad = inv_mask.clone();
        inv_grad.gradient_strength = 0.85;
        inv_grad.gradient_angle_deg = 0.0;
        let grad_map = evaluate_single_mask_map(&inv_grad, w, h);
        assert!(
            grad_map[4 * 80 + 40] > grad_map[76 * 80 + 40] + 0.35,
            "inverted mask gradient should span full canvas exterior: top={}, bottom={}",
            grad_map[4 * 80 + 40],
            grad_map[76 * 80 + 40]
        );
    }


    #[test]
    fn round186_midgrey_normalizer_preserves_contrast_and_restore_highlights_never_flatten() {
        // 1. Sensor-referred dark camera .pmdng (mid-grey ~0.025, 10 EV span):
        //    must lift to normal mid-grey (~0.184) while preserving EXACT 1:1 EV contrast (no blowout/crush).
        let mut dark_pix = Vec::with_capacity(1024);
        for i in 0..1024 {
            let t = i as f32 / 1023.0;
            let y = 0.025 * (-6.0 + 10.0 * t).exp2();
            dark_pix.push([y, y, y]);
        }
        let orig_span = (dark_pix[1023][1] / dark_pix[0][1]).log2();
        normalize_plate_midgrey(&mut dark_pix);
        let new_span = (dark_pix[1023][1] / dark_pix[0][1]).log2();
        assert!((new_span - orig_span).abs() < 1e-3, "1:1 EV contrast must be preserved: {orig_span} vs {new_span}");
        let lifted_mid = dark_pix[620][1];
        assert!(lifted_mid > 0.08 && lifted_mid < 0.6, "dark .pmdng must lift to normal mid-grey, got {lifted_mid}");

        // 2. Normal/bright-key sRGB/JPG photo (mean_y >= 0.08):
        //    must NEVER be darkened (exact 1.0 gain).
        let mut srgb_pix = Vec::with_capacity(1024);
        for i in 0..1024 {
            let t = i as f32 / 1023.0;
            let y = 0.25 * (-4.0 + 6.44 * t).exp2();
            srgb_pix.push([y, y, y]);
        }
        let orig_white = srgb_pix[1023][1];
        normalize_plate_midgrey(&mut srgb_pix);
        assert!((srgb_pix[1023][1] - orig_white).abs() < 1e-6, "normal/bright photo must never be darkened");

        // 3. Direct Raw Engineer 3-layer LUT parity check:
        //    evaluating bake_restore_combined_ev_lut matches direct energy sum of the 3 curves.
        let id = Curve1D::linear_exposure_identity();
        let curves = build_restore_three_layer_curves(1.0, 0.0);
        let lut_hi100 = bake_restore_combined_ev_lut(1.0, 0.0, -6.0, 2.44, 0.0, &id);
        for x in [-4.0_f32, -2.0, 0.0, 1.0, 2.44, 4.0] {
            let e = (0..3).map(|k| crate::curve::evaluate_curve(&curves[k], x, ExtrapolationMode::Tangent).exp2()).sum::<f32>();
            let expected = e.log2();
            let got = eval_restore_ev_lut(&lut_hi100, x);
            assert!((got - expected).abs() < 0.08, "Restore LUT must match direct 3-layer sum at x={x}: {got} vs {expected}");
        }

        // Group enabled=false deserialization & skip check
        let dir = std::env::temp_dir().join("pm_re_test_grp_enabled");
        let _ = std::fs::create_dir_all(&dir);
        let p1 = dir.join("p1.pmdng");
        write_bayer_float32_rec2020_dng(&p1, 16, 16, &vec![[0.6, 0.2, 0.2]; 16 * 16]).unwrap();
        let project = ReProjectSpec {
            canvas_width: 16,
            canvas_height: 16,
            nodes: vec![ReNodeSpec::Group {
                id: "g_off".into(),
                name: "Disabled Group".into(),
                children: vec![ReNodeSpec::Plate {
                    id: "p1".into(),
                    source_path: p1.display().to_string(),
                    source_name: "p1".into(),
                    quarter_turns: 0,
                    energy_curve: default_energy_curve(),
                    offset_x: 0.0,
                    offset_y: 0.0,
                    scale: 1.0,
                    rotation_deg: 0.0,
                    flip_x: false,
                    enabled: true,
                }],
                absorption_curve: default_absorption_curve(),
                masks: Vec::new(),
                mask_strength: 0.95,
                offset_x: 0.0,
                offset_y: 0.0,
                scale: 1.0,
                rotation_deg: 0.0,
                flip_x: false,
                enabled: false,
            }],
        };
        let session = RawEngineerSession::open_from_project(&project, 64).unwrap();
        let (_, _, rgba) = session.render_main_preview_rgba(&project);
        let idx = (8 * 16 + 8) * 4;
        assert_eq!((rgba[idx], rgba[idx + 1], rgba[idx + 2]), (0, 0, 0), "disabled group must render black");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

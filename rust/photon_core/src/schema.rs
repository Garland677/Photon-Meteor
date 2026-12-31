use std::f32::consts::{FRAC_PI_2, PI};

use serde::{Deserialize, Serialize};

use crate::curve::{evaluate_curve, ExtrapolationMode};
use crate::spectral::{hue_to_rec2020_pure, wavelength_to_hue_norm};
use crate::CoreError;

pub const EDIT_SCHEMA_VERSION: u32 = 2;
pub const CURVE_B_VERSION_ABSOLUTE_HUE: u32 = 2;
pub const PM_PRESET_FORMAT: &str = "photon_meteor_preset";
pub const PM_PRESET_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Curve1D {
    pub points: Vec<CurvePoint>,
}

impl Curve1D {
    /// Default linear identity curve y = x with boundary vertices at [-6.0, 6.0].
    pub fn linear_exposure_identity() -> Self {
        Self {
            points: vec![
                CurvePoint { x: -6.0, y: -6.0 },
                CurvePoint { x: 0.0, y: 0.0 },
                CurvePoint { x: 6.0, y: 6.0 },
            ],
        }
    }

    /// Default flat horizontal Curve B locked to an absolute visible hue `h in [0, 1]`.
    pub fn flat_hue_exposure(hue_norm: f32) -> Self {
        let h = hue_norm.clamp(0.0, 1.0);
        Self {
            points: vec![
                CurvePoint { x: -6.0, y: h },
                CurvePoint { x: 0.0, y: h },
                CurvePoint { x: 6.0, y: h },
            ],
        }
    }

    /// Legacy flat y = 0 curve on log-exposure axis [-6.0, 6.0].
    pub fn flat_zero_exposure() -> Self {
        Self {
            points: vec![
                CurvePoint { x: -6.0, y: 0.0 },
                CurvePoint { x: 0.0, y: 0.0 },
                CurvePoint { x: 6.0, y: 0.0 },
            ],
        }
    }

    /// Default flat y = 0 curve with boundary vertices at [380, 780] nm (Filter absorption).
    pub fn flat_zero_wavelength() -> Self {
        Self {
            points: vec![
                CurvePoint { x: 380.0, y: 0.0 },
                CurvePoint { x: 580.0, y: 0.0 },
                CurvePoint { x: 780.0, y: 0.0 },
            ],
        }
    }

    /// Default flat y = 1.0 identity curve on normalized frequency axis [0.0, 1.0] (Texture Activation).
    pub fn flat_texture_activation() -> Self {
        Self {
            points: vec![
                CurvePoint { x: 0.0, y: 1.0 },
                CurvePoint { x: 0.5, y: 1.0 },
                CurvePoint { x: 1.0, y: 1.0 },
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InputMeteringMode {
    #[default]
    SceneAverage,
    Manual,
}

impl<'de> serde::Deserialize<'de> for InputMeteringMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let opt = Option::<String>::deserialize(deserializer)?;
        Ok(match opt.as_deref() {
            Some("scene_average") => Self::SceneAverage,
            Some("manual") => Self::Manual,
            _ => Self::default(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PixelBinningMode {
    #[default]
    Original,
    #[serde(rename = "bin_2x2", alias = "bin2x2")]
    Bin2x2,
    #[serde(rename = "bin_3x3", alias = "bin3x3")]
    Bin3x3,
    #[serde(rename = "bin_4x4", alias = "bin4x4")]
    Bin4x4,
}

impl PixelBinningMode {
    pub fn factor(self) -> u32 {
        match self {
            PixelBinningMode::Original => 1,
            PixelBinningMode::Bin2x2 => 2,
            PixelBinningMode::Bin3x3 => 3,
            PixelBinningMode::Bin4x4 => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputParams {
    #[serde(default)]
    pub auto_exposure_mode: InputMeteringMode,
    #[serde(default)]
    pub pixel_binning: PixelBinningMode,
    pub exposure_ev: f32,
    /// Relative white-balance temperature shift in [-100, +100] (0 = original WB, + = warmer, - = cooler).
    pub temperature: f32,
    /// Relative white-balance tint shift in [-100, +100] (0 = original WB, + = magenta, - = green).
    pub tint: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub luma_curve: Curve1D,
}

impl Default for InputParams {
    fn default() -> Self {
        Self {
            auto_exposure_mode: InputMeteringMode::SceneAverage,
            pixel_binning: PixelBinningMode::Original,
            exposure_ev: 0.0,
            temperature: 0.0,
            tint: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            luma_curve: Curve1D::linear_exposure_identity(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WavelengthSource {
    pub wavelength_nm: f32,
    pub tolerance_nm: f32,
    pub softness: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_left_nm: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_right_nm: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitivity_curve: Option<Curve1D>,
}

impl WavelengthSource {
    #[inline]
    pub fn effective_left_half_nm(&self) -> f32 {
        self.tolerance_left_nm
            .unwrap_or(self.tolerance_nm * 0.5)
            .max(0.5)
    }

    #[inline]
    pub fn effective_right_half_nm(&self) -> f32 {
        self.tolerance_right_nm
            .unwrap_or(self.tolerance_nm * 0.5)
            .max(0.5)
    }

    /// Full physical spectral coverage `[lo, hi]` in nm including softness feathering,
    /// clamped to visible `[380, 780] nm`. Normalized x in `[0, 1]` of `sensitivity_curve`
    /// maps linearly across `[lo, hi]`.
    #[inline]
    pub fn effective_cover_bounds_nm(&self) -> (f32, f32) {
        let s = self.softness.clamp(0.0, 1.0);
        let lo = (self.wavelength_nm - self.effective_left_half_nm() * (1.0 + s)).clamp(380.0, 780.0);
        let hi = (self.wavelength_nm + self.effective_right_half_nm() * (1.0 + s)).clamp(380.0, 780.0);
        if hi <= lo + 1e-3 {
            let c = self.wavelength_nm.clamp(380.0, 780.0);
            ((c - 1.0).max(380.0), (c + 1.0).min(780.0))
        } else {
            (lo, hi)
        }
    }
}

pub const DEFAULT_V_DIR_STRENGTH: f32 = 0.12;
pub const DEFAULT_V_DIR_TOLERANCE: f32 = 0.35;

fn default_texture_activation_curve() -> Curve1D {
    Curve1D::flat_texture_activation()
}

fn default_texture_activation_enabled() -> bool {
    true
}

fn default_stray_light_permeability() -> f32 {
    1.0
}

fn default_v_dir_enabled() -> bool {
    true
}

fn default_v_dir_strength() -> f32 {
    DEFAULT_V_DIR_STRENGTH
}

fn default_v_dir_tolerance() -> f32 {
    DEFAULT_V_DIR_TOLERANCE
}

/// Computes the effective per-layer inhibition weights for chromogenic layer `idx`
/// within an ordered slice of visible chromogenic layers.
///
/// The returned vector has length `layers.len()`, where entry `j` is the inhibition
/// weight applied by releaser `idx` onto receiver `j` (`0.0` at `j == idx`, since self
/// inhibition is controlled separately by `inhibition_self`).
///
/// When `v_dir_enabled` is false, returns the layer's manual `inhibition_adjacent`
/// (for `|j - idx| == 1`) and `inhibition_cross` (for `|j - idx| >= 2`) sliders.
/// When `v_dir_enabled` is true:
/// 1. Derives each layer's pure output chromaticity `c` from its effective Curve B @ 0 EV
///    (falling back to W[0] output color when Curve B is disabled).
/// 2. Solves regularized per-layer NNLS aligning `sum_{j != idx} w_j * c_j` with
///    `target = max(c_self)*1 - c_self` and normalizes to `w_nnls[j] in [0, 1]`.
///    Solving per-layer prevents non-adjacent / 4th+ layers from polluting group sums.
/// 3. Computes normalized angular mismatch `err = acos(cos_theta) / (PI/2) in [0, 1]`,
///    gates pure matching by a C1 raised-cosine soft gate `G(err, tol)` (strict 0 at `tol = 0` when `err > 0`),
///    and smoothly relaxes via `beta = tol^2` toward uniform full suppression of all other layers
///    so `tol = 1` inhibits all other layers at full `v_dir_strength` regardless of hue.
pub fn resolve_chromogenic_inhibition_weights(
    layers: &[&ChromogenicLayer],
    idx: usize,
) -> Vec<f32> {
    let n = layers.len();
    if idx >= n {
        return vec![0.0; n];
    }
    let cur = layers[idx];
    if !cur.v_dir_enabled {
        let adj = cur.inhibition_adjacent.clamp(0.0, 1.0);
        let cross = cur.inhibition_cross.clamp(0.0, 1.0);
        return (0..n)
            .map(|j| match j.abs_diff(idx) {
                0 => 0.0,
                1 => adj,
                _ => cross,
            })
            .collect();
    }

    let strength = cur.v_dir_strength.clamp(0.0, 1.0);
    if strength <= 1e-6 || n < 2 {
        return vec![0.0; n];
    }

    let layer_output_vec = |layer: &ChromogenicLayer| -> [f32; 3] {
        let cb = layer.effective_curve_b();
        let hue = evaluate_curve(
            &cb,
            0.0,
            ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
        )
        .clamp(0.0, 1.0);
        hue_to_rec2020_pure(hue)
    };

    let dot3 = |a: [f32; 3], b: [f32; 3]| -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] };

    let other_indices: Vec<usize> = (0..n).filter(|&j| j != idx).collect();
    let other_vecs: Vec<[f32; 3]> = other_indices
        .iter()
        .map(|&j| layer_output_vec(layers[j]))
        .collect();
    let m_vars = other_indices.len();

    let c_self = layer_output_vec(cur);
    let c_max = c_self[0].max(c_self[1]).max(c_self[2]);
    let target = [
        (c_max - c_self[0]).max(0.0),
        (c_max - c_self[1]).max(0.0),
        (c_max - c_self[2]).max(0.0),
    ];
    let tt = dot3(target, target);

    let mut w_nnls = vec![0.0_f32; m_vars];
    let mut err = 1.0_f32;

    if tt > 1e-10 {
        // Solve regularized NNLS: min_{w >= 0} || sum_k w_k c_k - target ||^2 + lambda ||w||^2
        // Tiny Tikhonov regularization guarantees uniqueness and equal sharing among identical-hue layers.
        let lambda = 1e-5_f32 * tt;
        let mut h_mat = vec![0.0_f32; m_vars * m_vars];
        let mut g_vec = vec![0.0_f32; m_vars];
        for a in 0..m_vars {
            g_vec[a] = dot3(other_vecs[a], target);
            for b in 0..m_vars {
                let mut val = dot3(other_vecs[a], other_vecs[b]);
                if a == b {
                    val += lambda;
                }
                h_mat[a * m_vars + b] = val;
            }
        }

        let mut w = vec![0.0_f32; m_vars];
        for _iter in 0..64 {
            let mut max_delta = 0.0_f32;
            for a in 0..m_vars {
                let diag = h_mat[a * m_vars + a];
                if diag <= 1e-12 {
                    continue;
                }
                let mut off = 0.0_f32;
                for b in 0..m_vars {
                    if b != a {
                        off += h_mat[a * m_vars + b] * w[b];
                    }
                }
                let new_w = ((g_vec[a] - off) / diag).max(0.0);
                let delta = (new_w - w[a]).abs();
                if delta > max_delta {
                    max_delta = delta;
                }
                w[a] = new_w;
            }
            if max_delta < 1e-6 {
                break;
            }
        }

        let max_w = w.iter().copied().fold(0.0_f32, f32::max);
        if max_w > 1e-6 {
            let mut s_star = [0.0_f32; 3];
            for (k, &wk) in w.iter().enumerate() {
                s_star[0] += wk * other_vecs[k][0];
                s_star[1] += wk * other_vecs[k][1];
                s_star[2] += wk * other_vecs[k][2];
            }
            let s_norm = dot3(s_star, s_star).sqrt();
            let t_norm = tt.sqrt();
            if s_norm > 1e-6 && t_norm > 1e-6 {
                let cos_theta = (dot3(s_star, target) / (s_norm * t_norm)).clamp(0.0, 1.0);
                err = (cos_theta.acos() / FRAC_PI_2).clamp(0.0, 1.0);
                for k in 0..m_vars {
                    w_nnls[k] = (w[k] / max_w).clamp(0.0, 1.0);
                }
            }
        }
    }

    let tol = cur.v_dir_tolerance.clamp(0.0, 1.0);
    let gate = if err <= 1e-4 {
        1.0
    } else if tol <= 1e-5 {
        0.0
    } else {
        let u = ((tol - 0.5 * err) / (0.75 * err).max(0.05)).clamp(0.0, 1.0);
        0.5 - 0.5 * (PI * u).cos()
    };

    let beta = tol * tol;
    let mut out = vec![0.0_f32; n];
    for (k, &orig_j) in other_indices.iter().enumerate() {
        let w_pure = gate * w_nnls[k];
        out[orig_j] = (strength * (w_pure + (1.0 - w_pure) * beta)).clamp(0.0, 1.0);
    }
    out
}

/// Computes the effective `(inhibition_adjacent, inhibition_cross)` summary weights for
/// chromogenic layer `idx` by averaging the per-layer weights from
/// [`resolve_chromogenic_inhibition_weights`] within each distance group.
pub fn resolve_chromogenic_inhibitions(layers: &[&ChromogenicLayer], idx: usize) -> (f32, f32) {
    let weights = resolve_chromogenic_inhibition_weights(layers, idx);
    let mut adj_sum = 0.0_f32;
    let mut adj_cnt = 0_u32;
    let mut cross_sum = 0.0_f32;
    let mut cross_cnt = 0_u32;
    for (j, &w) in weights.iter().enumerate() {
        match j.abs_diff(idx) {
            0 => {}
            1 => {
                adj_sum += w;
                adj_cnt += 1;
            }
            _ => {
                cross_sum += w;
                cross_cnt += 1;
            }
        }
    }
    (
        if adj_cnt > 0 { adj_sum / adj_cnt as f32 } else { 0.0 },
        if cross_cnt > 0 { cross_sum / cross_cnt as f32 } else { 0.0 },
    )
}

/// Computes the unit-strength (`strength = 1.0`) V-DIR complementary channel distribution
/// weights for chromogenic layer `idx`, regardless of whether `v_dir_enabled` is currently
/// toggled on. Used by Texture Activation (`y > 1`) so inter-layer inhibitor release always
/// follows V-DIR complementary proportions toward `1.0` on top of existing DIR inhibition.
pub fn resolve_chromogenic_vdir_unit_weights(
    layers: &[&ChromogenicLayer],
    idx: usize,
) -> Vec<f32> {
    let n = layers.len();
    if idx >= n || n < 2 {
        return vec![0.0; n];
    }
    let mut forced = layers[idx].clone();
    forced.v_dir_enabled = true;
    forced.v_dir_strength = 1.0;
    let mut temp: Vec<&ChromogenicLayer> = layers.to_vec();
    temp[idx] = &forced;
    resolve_chromogenic_inhibition_weights(&temp, idx)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromogenicLayer {
    pub sources: Vec<WavelengthSource>,
    #[serde(default)]
    pub stray_light_tolerance: f32,
    #[serde(default = "default_stray_light_permeability")]
    pub stray_light_permeability: f32,
    pub absorption: f32,
    pub inhibition_tolerance: f32,
    pub inhibition_self: f32,
    #[serde(default = "default_v_dir_enabled")]
    pub v_dir_enabled: bool,
    #[serde(default = "default_v_dir_strength")]
    pub v_dir_strength: f32,
    #[serde(default = "default_v_dir_tolerance")]
    pub v_dir_tolerance: f32,
    pub inhibition_adjacent: f32,
    pub inhibition_cross: f32,
    #[serde(default = "default_texture_activation_curve")]
    pub texture_activation_curve: Curve1D,
    #[serde(default = "default_texture_activation_enabled")]
    pub texture_activation_enabled: bool,
    pub curve_a: Curve1D,
    pub curve_b: Curve1D,
    pub curve_a_enabled: bool,
    pub curve_b_enabled: bool,
    /// 2 = absolute visible-color Curve B [0, 1]; 0/1 = legacy wavelength-shift Curve B.
    pub curve_b_version: u32,
    pub output_softness: f32,
    pub gain: f32,
}

impl ChromogenicLayer {
    /// Default hue norm derived from the first source wavelength W[0].
    pub fn primary_hue_norm(&self) -> f32 {
        let nm = self
            .sources
            .first()
            .map(|s| s.wavelength_nm)
            .unwrap_or(536.0);
        wavelength_to_hue_norm(nm)
    }

    /// Returns Curve B in absolute hue [0, 1] form, cleanly migrating legacy wavelength-shift curves.
    pub fn resolved_curve_b(&self) -> Curve1D {
        if self.curve_b_version >= CURVE_B_VERSION_ABSOLUTE_HUE
            && !self.curve_b.points.is_empty()
            && self
                .curve_b
                .points
                .iter()
                .all(|p| (-0.001..=1.001).contains(&p.y))
        {
            return self.curve_b.clone();
        }
        Curve1D::flat_hue_exposure(self.primary_hue_norm())
    }

    /// Returns active Curve A, falling back to linear identity when toggled off.
    pub fn effective_curve_a(&self) -> Curve1D {
        if self.curve_a_enabled {
            self.curve_a.clone()
        } else {
            Curve1D::linear_exposure_identity()
        }
    }

    /// Returns active Curve B, falling back to flat W[0] hue line when toggled off.
    pub fn effective_curve_b(&self) -> Curve1D {
        if self.curve_b_enabled {
            self.resolved_curve_b()
        } else {
            Curve1D::flat_hue_exposure(self.primary_hue_norm())
        }
    }

    /// Returns active Texture Activation curve (`x in [0, 1]`, `y in [0, 2]`),
    /// falling back to flat `y = 1.0` identity when toggled off or empty.
    pub fn effective_texture_activation_curve(&self) -> Curve1D {
        if self.texture_activation_enabled && !self.texture_activation_curve.points.is_empty() {
            self.texture_activation_curve.clone()
        } else {
            Curve1D::flat_texture_activation()
        }
    }

    /// Returns true iff Texture Activation is enabled and deviates from flat `y = 1.0`.
    pub fn has_active_texture_activation(&self) -> bool {
        if !self.texture_activation_enabled || self.texture_activation_curve.points.is_empty() {
            return false;
        }
        self.texture_activation_curve
            .points
            .iter()
            .any(|p| (p.y - 1.0).abs() > 1e-4)
    }
}

impl Default for ChromogenicLayer {
    fn default() -> Self {
        let default_nm = 536.0;
        Self {
            sources: vec![WavelengthSource {
                wavelength_nm: default_nm,
                tolerance_nm: 72.0,
                softness: 0.42, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
            }],
            stray_light_tolerance: 0.0,
            stray_light_permeability: 1.0,
            absorption: 0.45,
            inhibition_tolerance: 0.5,
            inhibition_self: 0.0,
            v_dir_enabled: true,
            v_dir_strength: DEFAULT_V_DIR_STRENGTH,
            v_dir_tolerance: DEFAULT_V_DIR_TOLERANCE,
            inhibition_adjacent: 0.12,
            inhibition_cross: 0.12,
            texture_activation_curve: Curve1D::flat_texture_activation(),
            texture_activation_enabled: true,
            curve_a: Curve1D::linear_exposure_identity(),
            curve_b: Curve1D::flat_hue_exposure(wavelength_to_hue_norm(default_nm)),
            curve_a_enabled: false,
            curve_b_enabled: false,
            curve_b_version: CURVE_B_VERSION_ABSOLUTE_HUE,
            output_softness: 0.04,
            gain: 1.0,
        }
    }
}

fn default_scattering_threshold() -> f32 {
    0.50
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterLayer {
    pub filter_curve: Curve1D,
    pub scattering: f32,
    /// Relative luminance threshold in `[0.0, 1.0]` mapped across the image's effective log-EV span.
    /// Defaults to `0.50` so optical scattering naturally targets bright highlights with a soft knee.
    #[serde(default = "default_scattering_threshold")]
    pub scattering_threshold: f32,
    pub reflection: f32,
}

impl Default for FilterLayer {
    fn default() -> Self {
        Self {
            filter_curve: Curve1D::flat_zero_wavelength(),
            scattering: 0.0,
            scattering_threshold: default_scattering_threshold(),
            reflection: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayerKind {
    Chromogenic(ChromogenicLayer),
    Filter(FilterLayer),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerItem {
    pub id: String,
    pub name: String,
    pub visible: bool,
    pub collapsed: bool,
    pub kind: LayerKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoExposureMode {
    FollowRestore,
    #[default]
    SceneAverage,
}

impl<'de> serde::Deserialize<'de> for AutoExposureMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let opt = Option::<String>::deserialize(deserializer)?;
        Ok(match opt.as_deref() {
            Some("follow_restore") => Self::FollowRestore,
            Some("scene_average") => Self::SceneAverage,
            _ => Self::default(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputColorSpace {
    #[default]
    SRgb,
    DisplayP3,
    Rec2020,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrintParams {
    #[serde(default)]
    pub auto_exposure_mode: AutoExposureMode,
    pub exposure_ev: f32,
    pub dynamic_range_stops: f32,
    pub resolution_scale: f32,
    pub sensor_size: f32,
    pub sensor_offset_x: f32,
    pub sensor_offset_y: f32,
    pub crop_left: f32,
    pub crop_top: f32,
    pub crop_width: f32,
    pub crop_height: f32,
    /// Orthogonal 90-degree clockwise turns (0, 1, 2, 3), swapping canvas width/height on odd turns.
    pub quarter_turns: i32,
    /// Fine straighten rotation in degrees within [-45, +45] applied inside the 90-deg oriented frame.
    pub rotation_deg: f32,
    pub distortion_strength: f32,
    pub output_color_space: OutputColorSpace,
}

impl PrintParams {
    /// Returns `(quarter_turns_mod_4, fine_rotation_deg)` cleanly, migrating any legacy `|rotation_deg| > 45`.
    pub fn effective_rotation(&self) -> (u32, f32) {
        if self.quarter_turns != 0 || self.rotation_deg.abs() <= 45.001 {
            return (
                self.quarter_turns.rem_euclid(4) as u32,
                self.rotation_deg.clamp(-45.0, 45.0),
            );
        }
        let extra_q = (self.rotation_deg / 90.0).round() as i32;
        let fine = (self.rotation_deg - extra_q as f32 * 90.0).clamp(-45.0, 45.0);
        (extra_q.rem_euclid(4) as u32, fine)
    }

    /// Returns sanitized `(left, top, width, height)` in normalized `[0, 1]` oriented-frame coordinates,
    /// preserving backward compatibility with legacy `sensor_size`/`sensor_offset_*` documents.
    pub fn effective_crop(&self) -> (f32, f32, f32, f32) {
        let is_default_crop = self.crop_left.abs() < 1e-4
            && self.crop_top.abs() < 1e-4
            && (self.crop_width - 1.0).abs() < 1e-4
            && (self.crop_height - 1.0).abs() < 1e-4;
        if is_default_crop && self.sensor_size < 0.999 {
            let s = self.sensor_size.clamp(0.1, 1.0);
            let cx = 0.5 + self.sensor_offset_x.clamp(-1.0, 1.0) * (1.0 - s) * 0.5;
            let cy = 0.5 + self.sensor_offset_y.clamp(-1.0, 1.0) * (1.0 - s) * 0.5;
            let left = (cx - s * 0.5).clamp(0.0, 1.0 - s);
            let top = (cy - s * 0.5).clamp(0.0, 1.0 - s);
            return (left, top, s, s);
        }
        let w = self.crop_width.clamp(0.1, 1.0);
        let h = self.crop_height.clamp(0.1, 1.0);
        let l = self.crop_left.clamp(0.0, 1.0 - w);
        let t = self.crop_top.clamp(0.0, 1.0 - h);
        (l, t, w, h)
    }
}

impl Default for PrintParams {
    fn default() -> Self {
        Self {
            auto_exposure_mode: AutoExposureMode::SceneAverage,
            exposure_ev: 0.0,
            dynamic_range_stops: 12.0,
            resolution_scale: 1.0,
            sensor_size: 1.0,
            sensor_offset_x: 0.0,
            sensor_offset_y: 0.0,
            crop_left: 0.0,
            crop_top: 0.0,
            crop_width: 1.0,
            crop_height: 1.0,
            quarter_turns: 0,
            rotation_deg: 0.0,
            distortion_strength: 1.0,
            output_color_space: OutputColorSpace::SRgb,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditDocument {
    pub schema_version: u32,
    pub input: InputParams,
    pub layers: Vec<LayerItem>,
    pub print: PrintParams,
}

impl Default for EditDocument {
    fn default() -> Self {
        Self {
            schema_version: EDIT_SCHEMA_VERSION,
            input: InputParams::default(),
            layers: default_neutral_layers(),
            print: PrintParams::default(),
        }
    }
}

/// Default 3-layer LMS-aligned broadband chromogenic stack (light enters from top -> bottom).
pub fn default_neutral_layers() -> Vec<LayerItem> {
    vec![
        LayerItem {
            id: "layer_blue".to_string(),
            name: "Blue Chromogenic".to_string(),
            visible: true,
            collapsed: false,
            kind: LayerKind::Chromogenic(ChromogenicLayer {
                sources: vec![WavelengthSource {
                    wavelength_nm: 442.0,
                    tolerance_nm: 104.0,
                    softness: 0.32, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                }],
                absorption: 0.500,
                inhibition_tolerance: 0.50,
                inhibition_self: 0.0,
                inhibition_adjacent: 0.12,
                inhibition_cross: 0.12,
                curve_b: Curve1D::flat_hue_exposure(wavelength_to_hue_norm(442.0)),
                curve_a_enabled: false,
                curve_b_enabled: false,
                curve_b_version: CURVE_B_VERSION_ABSOLUTE_HUE,
                output_softness: 0.04,
                gain: 1.00,
                ..ChromogenicLayer::default()
            }),
        },
        LayerItem {
            id: "layer_green".to_string(),
            name: "Green Chromogenic".to_string(),
            visible: true,
            collapsed: false,
            kind: LayerKind::Chromogenic(ChromogenicLayer {
                sources: vec![WavelengthSource {
                    wavelength_nm: 536.0,
                    tolerance_nm: 86.0,
                    softness: 0.34, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                }],
                absorption: 0.514,
                inhibition_tolerance: 0.50,
                inhibition_self: 0.0,
                inhibition_adjacent: 0.12,
                inhibition_cross: 0.12,
                curve_b: Curve1D::flat_hue_exposure(wavelength_to_hue_norm(536.0)),
                curve_a_enabled: false,
                curve_b_enabled: false,
                curve_b_version: CURVE_B_VERSION_ABSOLUTE_HUE,
                output_softness: 0.04,
                gain: 1.00,
                ..ChromogenicLayer::default()
            }),
        },
        LayerItem {
            id: "layer_red".to_string(),
            name: "Red Chromogenic".to_string(),
            visible: true,
            collapsed: false,
            kind: LayerKind::Chromogenic(ChromogenicLayer {
                sources: vec![WavelengthSource {
                    wavelength_nm: 620.0,
                    tolerance_nm: 158.0,
                    softness: 0.36, tolerance_left_nm: None, tolerance_right_nm: None, sensitivity_curve: None
                }],
                absorption: 0.583,
                inhibition_tolerance: 0.50,
                inhibition_self: 0.0,
                inhibition_adjacent: 0.12,
                inhibition_cross: 0.12,
                curve_b: Curve1D::flat_hue_exposure(wavelength_to_hue_norm(620.0)),
                curve_a_enabled: false,
                curve_b_enabled: false,
                curve_b_version: CURVE_B_VERSION_ABSOLUTE_HUE,
                output_softness: 0.04,
                gain: 1.00,
                ..ChromogenicLayer::default()
            }),
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilmPreset {
    pub format: String,
    pub version: u32,
    pub id: String,
    pub name: String,
    pub created_at_ms: u64,
    pub layers: Vec<LayerItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectral_init_config: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_luma_curve: Option<Curve1D>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_range_stops: Option<f32>,
}

impl FilmPreset {
    pub fn new(id: impl Into<String>, name: impl Into<String>, created_at_ms: u64, layers: Vec<LayerItem>) -> Self {
        Self {
            format: PM_PRESET_FORMAT.to_string(),
            version: PM_PRESET_VERSION,
            id: id.into(),
            name: name.into(),
            created_at_ms,
            layers,
            preset_kind: None,
            spectral_init_config: None,
            input_luma_curve: None,
            dynamic_range_stops: None,
        }
    }

    pub fn to_pm_json(&self) -> Result<String, CoreError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_pm_json(json: &str) -> Result<Self, CoreError> {
        let preset: FilmPreset = serde_json::from_str(json)?;
        if preset.format != PM_PRESET_FORMAT {
            return Err(CoreError::InvalidPreset(format!(
                "unsupported preset format '{}', expected '{}'",
                preset.format, PM_PRESET_FORMAT
            )));
        }
        if preset.version != PM_PRESET_VERSION {
            return Err(CoreError::InvalidPreset(format!(
                "unsupported preset version {}, expected {}",
                preset.version, PM_PRESET_VERSION
            )));
        }
        if preset.name.trim().is_empty() {
            return Err(CoreError::InvalidPreset("preset name cannot be empty".to_string()));
        }
        Ok(preset)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopySections {
    pub input: bool,
    pub layers: bool,
    pub print: bool,
}

pub fn apply_copied_sections(src: &EditDocument, dst: &mut EditDocument, sections: CopySections) {
    let prev_luma_curve = dst.input.luma_curve.clone();
    let prev_dynamic_range = dst.print.dynamic_range_stops;
    if sections.input {
        dst.input = src.input.clone();
        if !sections.layers {
            dst.input.luma_curve = prev_luma_curve;
        }
    }
    if sections.print {
        dst.print = src.print.clone();
        if !sections.layers {
            dst.print.dynamic_range_stops = prev_dynamic_range;
        }
    }
    if sections.layers {
        dst.layers = src.layers.clone();
        dst.input.luma_curve = src.input.luma_curve.clone();
        dst.print.dynamic_range_stops = src.print.dynamic_range_stops;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round98_input_metering_defaults_to_scene_average_and_preserves_explicit_manual() {
        let new_doc = EditDocument::default();
        assert_eq!(new_doc.input.auto_exposure_mode, InputMeteringMode::SceneAverage);
        assert_eq!(new_doc.input.exposure_ev, 0.0);
        assert_eq!(InputParams::default().auto_exposure_mode, InputMeteringMode::SceneAverage);

        let legacy_json = r#"{"schema_version":1,"input":{"exposure_ev":0.5,"temperature":0.0,"tint":0.0,"highlights":0.0,"shadows":0.0,"luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":6.0,"y":6.0}]}},"layers":[],"print":{}}"#;
        let legacy_doc: EditDocument = serde_json::from_str(legacy_json).expect("legacy parse");
        assert_eq!(legacy_doc.input.auto_exposure_mode, InputMeteringMode::SceneAverage);

        let explicit_manual_json = r#"{"schema_version":1,"input":{"auto_exposure_mode":"manual"},"layers":[],"print":{}}"#;
        let explicit_manual_doc: EditDocument = serde_json::from_str(explicit_manual_json).expect("explicit manual parse");
        assert_eq!(explicit_manual_doc.input.auto_exposure_mode, InputMeteringMode::Manual);

        let unknown_json = r#"{"schema_version":1,"input":{"auto_exposure_mode":"nonexistent_mode"},"layers":[],"print":{}}"#;
        let unknown_doc: EditDocument = serde_json::from_str(unknown_json).expect("unknown input mode parse");
        assert_eq!(unknown_doc.input.auto_exposure_mode, InputMeteringMode::SceneAverage);
    }

    #[test]
    fn round98_print_auto_exposure_defaults_to_scene_average_and_unknown_falls_back_to_default() {
        let new_doc = EditDocument::default();
        assert_eq!(new_doc.print.auto_exposure_mode, AutoExposureMode::SceneAverage);
        assert_eq!(PrintParams::default().auto_exposure_mode, AutoExposureMode::SceneAverage);

        let legacy_json = r#"{"schema_version":1,"input":{},"layers":[],"print":{"exposure_ev":0.25}}"#;
        let legacy_doc: EditDocument = serde_json::from_str(legacy_json).expect("legacy parse");
        assert_eq!(legacy_doc.print.auto_exposure_mode, AutoExposureMode::SceneAverage);

        let unknown_json = r#"{"schema_version":1,"input":{},"layers":[],"print":{"auto_exposure_mode":"virtual_grey_card"}}"#;
        let unknown_doc: EditDocument = serde_json::from_str(unknown_json).expect("unknown print mode parse");
        assert_eq!(unknown_doc.print.auto_exposure_mode, AutoExposureMode::SceneAverage);

        let random_unknown_json = r#"{"schema_version":1,"input":{},"layers":[],"print":{"auto_exposure_mode":"some_future_mode"}}"#;
        let random_doc: EditDocument = serde_json::from_str(random_unknown_json).expect("random unknown parse");
        assert_eq!(random_doc.print.auto_exposure_mode, AutoExposureMode::SceneAverage);
    }

    #[test]
    fn round12_v_dir_solver_and_defaults_work_correctly() {
        let doc = EditDocument::default();
        let chromo_refs: Vec<&ChromogenicLayer> = doc
            .layers
            .iter()
            .filter_map(|l| match &l.kind {
                LayerKind::Chromogenic(ch) => Some(ch),
                _ => None,
            })
            .collect();
        assert_eq!(chromo_refs.len(), 3);
        assert!(chromo_refs.iter().all(|c| c.v_dir_enabled));

        // Missing v_dir_* fields in deserialized JSON default to true / 0.12 / 0.35
        let json_missing_vdir = r#"{"sources":[{"wavelength_nm":536,"tolerance_nm":86,"softness":0.34}],"absorption":0.5,"inhibition_tolerance":0.2,"inhibition_self":0.0,"inhibition_adjacent":0.25,"inhibition_cross":0.25,"curve_a":{"points":[{"x":-6,"y":-6},{"x":6,"y":6}]},"curve_b":{"points":[{"x":-6,"y":0.45},{"x":6,"y":0.45}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.0}"#;
        let parsed: ChromogenicLayer = serde_json::from_str(json_missing_vdir).expect("parse v_dir defaults");
        assert!(parsed.v_dir_enabled);
        assert!((parsed.v_dir_strength - 0.12).abs() < 1e-6);
        assert!((parsed.v_dir_tolerance - 0.35).abs() < 1e-6);

        // Standard Blue (0) - Green (1) - Red (2) stack at default strength 0.12
        let (b_adj, b_cross) = resolve_chromogenic_inhibitions(&chromo_refs, 0);
        let (g_adj, g_cross) = resolve_chromogenic_inhibitions(&chromo_refs, 1);
        let (r_adj, r_cross) = resolve_chromogenic_inhibitions(&chromo_refs, 2);
        assert!((b_adj - 0.12).abs() < 1e-3 && (b_cross - 0.12).abs() < 1e-3);
        assert!((g_adj - 0.12).abs() < 1e-3 && g_cross.abs() < 1e-5);
        assert!((r_adj - 0.12).abs() < 1e-3 && (r_cross - 0.12).abs() < 1e-3);

        // Max normalization rule: when strength = 1.0, max(adj, cross) == 1.0; Red -> Orange suppresses Blue more than Green
        let mut orange_red = chromo_refs[2].clone();
        orange_red.curve_b_enabled = true;
        orange_red.curve_b = Curve1D::flat_hue_exposure(0.72); // Orange
        orange_red.v_dir_strength = 1.0;
        let mod_stack = [chromo_refs[0], chromo_refs[1], &orange_red];
        let (o_adj, o_cross) = resolve_chromogenic_inhibitions(&mod_stack, 2);
        assert!((o_cross - 1.0).abs() < 1e-3, "cross (Blue) should be 1.0, got {o_cross}");
        assert!(o_adj > 0.30 && o_adj < 0.85, "adj (Green) should be partial ~0.55-0.65, got {o_adj}");

        // Yellow Curve B on layer 2 suppresses Blue (cross=1.0) and spares Green at tol=0; at tol=0.35 gives tol^2 = 0.1225
        orange_red.curve_b = Curve1D::flat_hue_exposure(0.60); // Yellow
        orange_red.v_dir_tolerance = 0.0;
        let (y_adj0, y_cross0) = resolve_chromogenic_inhibitions(&[chromo_refs[0], chromo_refs[1], &orange_red], 2);
        assert!((y_cross0 - 1.0).abs() < 1e-3);
        assert!(y_adj0 < 1e-3, "Yellow at tol=0 should spare adjacent Green, got {y_adj0}");
        orange_red.v_dir_tolerance = 0.35;
        let (y_adj, y_cross) = resolve_chromogenic_inhibitions(&[chromo_refs[0], chromo_refs[1], &orange_red], 2);
        assert!((y_cross - 1.0).abs() < 1e-3);
        assert!((y_adj - 0.1225).abs() < 1e-3, "Yellow at tol=0.35 should relax to tol^2=0.1225, got {y_adj}");

        // Soft tolerance smoothness across 2-layer partial mismatch (Red + Green only -> 45 deg = 0.50 err)
        let mut red_only_g = chromo_refs[2].clone();
        red_only_g.v_dir_strength = 1.0;
        let mut prev = -1.0_f32;
        for step in 0..=20 {
            red_only_g.v_dir_tolerance = step as f32 * 0.05;
            let two_stack = [chromo_refs[1], &red_only_g];
            let (adj_s, cross_s) = resolve_chromogenic_inhibitions(&two_stack, 1);
            assert_eq!(cross_s, 0.0, "2-layer stack should have zero cross weight");
            assert!(adj_s >= prev - 1e-5, "non-monotonic gate at step {step}: {adj_s} < {prev}");
            if prev >= 0.0 {
                assert!((adj_s - prev).abs() < 0.35, "hard cutoff jump at step {step}: {prev} -> {adj_s}");
            }
            if step == 0 {
                assert!(adj_s.abs() < 1e-5, "tol=0 should strictly forbid off-color 2-layer inhibition, got {adj_s}");
            }
            if step == 20 {
                assert!((adj_s - 1.0).abs() < 1e-4, "tol=1 should fully inhibit existing layer, got {adj_s}");
            }
            prev = adj_s;
        }
        assert!(prev > 0.99, "high tolerance should allow full adjacent suppression, got {prev}");

        // Round 16 V-DIR: 2-layer same-hue stack (Red + Red -> err = 1.0): tol=0->0, tol=0.5->0.25, tol=1->1.0
        let mut red_same = red_only_g.clone();
        red_same.v_dir_tolerance = 0.0;
        let same0 = resolve_chromogenic_inhibitions(&[&red_only_g, &red_same], 1);
        assert!(same0.0.abs() < 1e-5 && same0.1 == 0.0);
        red_same.v_dir_tolerance = 0.5;
        let same5 = resolve_chromogenic_inhibitions(&[&red_only_g, &red_same], 1);
        assert!((same5.0 - 0.25).abs() < 1e-3, "expected ~0.25 at tol=0.5, got {}", same5.0);
        red_same.v_dir_tolerance = 1.0;
        let same1 = resolve_chromogenic_inhibitions(&[&red_only_g], 0);
        assert_eq!(same1, (0.0, 0.0));
        let same_full = resolve_chromogenic_inhibitions(&[&red_only_g, &red_same], 1);
        assert!((same_full.0 - 1.0).abs() < 1e-4);

        // Round 16 V-DIR: 3-layer Blue + Green + Orange at tol=1.0 converges uniformly to (1.0, 1.0)
        orange_red.curve_b = Curve1D::flat_hue_exposure(0.72);
        orange_red.v_dir_tolerance = 1.0;
        let full_tol_stack = [chromo_refs[0], chromo_refs[1], &orange_red];
        let (f_adj, f_cross) = resolve_chromogenic_inhibitions(&full_tol_stack, 2);
        assert!((f_adj - 1.0).abs() < 1e-4 && (f_cross - 1.0).abs() < 1e-4);

        // 4-layer stack: Blue (0) - Green (1) - Red (2) - Blue (3)
        // Per-layer V-DIR for Blue (0) must suppress Green (1) and Red (2) at 1.0 while sparing Blue (3) at tol=0!
        let mut blue_main = chromo_refs[0].clone();
        blue_main.v_dir_strength = 1.0;
        blue_main.v_dir_tolerance = 0.0;
        let mut blue_4th = chromo_refs[0].clone();
        blue_4th.v_dir_strength = 1.0;
        blue_4th.v_dir_tolerance = 0.0;
        let four_stack = [&blue_main, chromo_refs[1], chromo_refs[2], &blue_4th];
        let w_b0 = resolve_chromogenic_inhibition_weights(&four_stack, 0);
        assert!(w_b0[0].abs() < 1e-6);
        assert!((w_b0[1] - 1.0).abs() < 1e-3, "Green should be 1.0, got {}", w_b0[1]);
        assert!((w_b0[2] - 1.0).abs() < 1e-3, "Red should be 1.0, got {}", w_b0[2]);
        assert!(w_b0[3] < 1e-3, "4th same-hue Blue layer must be spared, got {}", w_b0[3]);

        // 4-layer stack with Yellow 4th layer: Blue (0) - Green (1) - Red (2) - Yellow (3)
        // Red (2) has adjacent layers Green (1) and Yellow (3): Green must be suppressed at 1.0 while Yellow is spared!
        let mut red_main = chromo_refs[2].clone();
        red_main.v_dir_strength = 1.0;
        red_main.v_dir_tolerance = 0.0;
        let mut yellow_4th = chromo_refs[2].clone();
        yellow_4th.curve_b_enabled = true;
        yellow_4th.curve_b = Curve1D::flat_hue_exposure(0.60); // Yellow
        let four_stack_y = [chromo_refs[0], chromo_refs[1], &red_main, &yellow_4th];
        let w_r2 = resolve_chromogenic_inhibition_weights(&four_stack_y, 2);
        assert!((w_r2[0] - 1.0).abs() < 1e-3, "Blue should be 1.0, got {}", w_r2[0]);
        assert!((w_r2[1] - 1.0).abs() < 1e-3, "Green should be 1.0, got {}", w_r2[1]);
        assert!(w_r2[2].abs() < 1e-6);
        assert!(w_r2[3] < 1e-3, "4th Yellow layer containing Red must be spared, got {}", w_r2[3]);
    }

    #[test]
    fn round34_dynamic_range_belongs_to_imaging_copy_and_film_preset() {
        let mut src = EditDocument::default();
        src.print.exposure_ev = 1.5;
        src.print.dynamic_range_stops = 16.5;

        // Copying Projection alone preserves destination dynamic_range_stops
        let mut dst_proj = EditDocument::default();
        dst_proj.print.dynamic_range_stops = 8.0;
        apply_copied_sections(&src, &mut dst_proj, CopySections { input: false, layers: false, print: true });
        assert!((dst_proj.print.exposure_ev - 1.5).abs() < 1e-5);
        assert!((dst_proj.print.dynamic_range_stops - 8.0).abs() < 1e-5);

        // Copying Imaging (layers) copies dynamic_range_stops without altering destination print.exposure_ev
        let mut dst_img = EditDocument::default();
        dst_img.print.exposure_ev = -0.75;
        dst_img.print.dynamic_range_stops = 8.0;
        apply_copied_sections(&src, &mut dst_img, CopySections { input: false, layers: true, print: false });
        assert!((dst_img.print.exposure_ev - (-0.75)).abs() < 1e-5);
        assert!((dst_img.print.dynamic_range_stops - 16.5).abs() < 1e-5);

        // FilmPreset round-trip with dynamic_range_stops + backward compat when omitted
        let mut preset = FilmPreset::new("r34_p", "R34 Preset", 12345, EditDocument::default().layers);
        preset.dynamic_range_stops = Some(14.2);
        let json = preset.to_pm_json().expect("serialize");
        let parsed = FilmPreset::from_pm_json(&json).expect("deserialize");
        assert!((parsed.dynamic_range_stops.unwrap() - 14.2).abs() < 1e-4);

        let mut val: serde_json::Value = serde_json::from_str(&json).expect("json value");
        val.as_object_mut().unwrap().remove("dynamic_range_stops");
        let legacy_json = serde_json::to_string(&val).expect("legacy json");
        let legacy_parsed = FilmPreset::from_pm_json(&legacy_json).expect("legacy deserialize");
        assert!(legacy_parsed.dynamic_range_stops.is_none());
    }
}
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
                CurvePoint { x: 6.0, y: h },
            ],
        }
    }

    /// Legacy flat y = 0 curve on log-exposure axis [-6.0, 6.0].
    pub fn flat_zero_exposure() -> Self {
        Self {
            points: vec![
                CurvePoint { x: -6.0, y: 0.0 },
                CurvePoint { x: 6.0, y: 0.0 },
            ],
        }
    }

    /// Default flat y = 0 curve with boundary vertices at [380, 780] nm (Filter absorption).
    pub fn flat_zero_wavelength() -> Self {
        Self {
            points: vec![
                CurvePoint { x: 380.0, y: 0.0 },
                CurvePoint { x: 780.0, y: 0.0 },
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InputMeteringMode {
    #[default]
    SceneAverage,
    Manual,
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

fn default_deserialized_input_metering_mode() -> InputMeteringMode {
    InputMeteringMode::Manual
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputParams {
    #[serde(default = "default_deserialized_input_metering_mode")]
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
}

pub const DEFAULT_V_DIR_STRENGTH: f32 = 0.12;
pub const DEFAULT_V_DIR_TOLERANCE: f32 = 0.35;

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

/// Computes the effective `(inhibition_adjacent, inhibition_cross)` weights for chromogenic
/// layer `idx` within an ordered slice of visible chromogenic layers.
///
/// When `v_dir_enabled` is false, returns the layer's manual `inhibition_adjacent` and
/// `inhibition_cross` sliders verbatim. When `v_dir_enabled` is true, solves a closed-form
/// 2-variable non-negative least squares (NNLS) problem aligning the combined adjacent + cross
/// emitted light removal with the complement of layer `idx`'s output hue (`W` or `Curve B`),
/// normalizes so `max(adj, cross) == 1.0` at `v_dir_strength == 1.0`, and applies a C1 raised-cosine
/// angular tolerance gate controlled by `v_dir_tolerance`.
pub fn resolve_chromogenic_inhibitions(layers: &[&ChromogenicLayer], idx: usize) -> (f32, f32) {
    if idx >= layers.len() {
        return (0.0, 0.0);
    }
    let cur = layers[idx];
    if !cur.v_dir_enabled {
        return (
            cur.inhibition_adjacent.clamp(0.0, 1.0),
            cur.inhibition_cross.clamp(0.0, 1.0),
        );
    }

    let strength = cur.v_dir_strength.clamp(0.0, 1.0);
    if strength <= 1e-6 || layers.len() < 2 {
        return (0.0, 0.0);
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

    let c_self = layer_output_vec(cur);
    let c_max = c_self[0].max(c_self[1]).max(c_self[2]);
    let target = [
        (c_max - c_self[0]).max(0.0),
        (c_max - c_self[1]).max(0.0),
        (c_max - c_self[2]).max(0.0),
    ];
    let tt = dot3(target, target);
    if tt <= 1e-10 {
        return (0.0, 0.0);
    }

    let mut a_adj = [0.0_f32; 3];
    let mut a_cross = [0.0_f32; 3];
    for (j, other) in layers.iter().enumerate() {
        if j == idx {
            continue;
        }
        let cj = layer_output_vec(other);
        if j.abs_diff(idx) == 1 {
            a_adj[0] += cj[0];
            a_adj[1] += cj[1];
            a_adj[2] += cj[2];
        } else {
            a_cross[0] += cj[0];
            a_cross[1] += cj[1];
            a_cross[2] += cj[2];
        }
    }

    let aa = dot3(a_adj, a_adj);
    let cc = dot3(a_cross, a_cross);
    let ac = dot3(a_adj, a_cross);
    let at = dot3(a_adj, target);
    let ct = dot3(a_cross, target);

    let mut candidates: [(f32, f32); 4] = [(0.0, 0.0); 4];
    let mut n_cand = 1;
    if aa > 1e-10 {
        candidates[n_cand] = ((at / aa).max(0.0), 0.0);
        n_cand += 1;
    }
    if cc > 1e-10 {
        candidates[n_cand] = (0.0, (ct / cc).max(0.0));
        n_cand += 1;
    }
    let det = aa * cc - ac * ac;
    if det > 1e-10 {
        let wa = (cc * at - ac * ct) / det;
        let wc = (aa * ct - ac * at) / det;
        if wa >= 0.0 && wc >= 0.0 {
            candidates[n_cand] = (wa, wc);
            n_cand += 1;
        }
    }

    let mut best = (0.0_f32, 0.0_f32);
    let mut best_err2 = f32::INFINITY;
    for &(wa, wc) in &candidates[..n_cand] {
        let rx = wa * a_adj[0] + wc * a_cross[0] - target[0];
        let ry = wa * a_adj[1] + wc * a_cross[1] - target[1];
        let rz = wa * a_adj[2] + wc * a_cross[2] - target[2];
        let err2 = rx * rx + ry * ry + rz * rz;
        if err2 < best_err2 {
            best_err2 = err2;
            best = (wa, wc);
        }
    }

    let m = best.0.max(best.1);
    if m <= 1e-6 {
        return (0.0, 0.0);
    }

    let s_star = [
        best.0 * a_adj[0] + best.1 * a_cross[0],
        best.0 * a_adj[1] + best.1 * a_cross[1],
        best.0 * a_adj[2] + best.1 * a_cross[2],
    ];
    let s_norm = dot3(s_star, s_star).sqrt();
    let t_norm = tt.sqrt();
    if s_norm <= 1e-6 || t_norm <= 1e-6 {
        return (0.0, 0.0);
    }

    let cos_theta = (dot3(s_star, target) / (s_norm * t_norm)).clamp(0.0, 1.0);
    let err = (cos_theta.acos() / FRAC_PI_2).clamp(0.0, 1.0);

    let tol = cur.v_dir_tolerance.clamp(0.0, 1.0);
    let r_in = 0.45 * tol;
    let r_out = (1.35 * tol).max(0.04);
    let gate = if err <= r_in {
        1.0
    } else if err >= r_out {
        0.0
    } else {
        let u = (err - r_in) / (r_out - r_in);
        0.5 * (1.0 + (PI * u).cos())
    };

    let scale = strength * gate;
    (
        (scale * (best.0 / m)).clamp(0.0, 1.0),
        (scale * (best.1 / m)).clamp(0.0, 1.0),
    )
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
}

impl Default for ChromogenicLayer {
    fn default() -> Self {
        let default_nm = 536.0;
        Self {
            sources: vec![WavelengthSource {
                wavelength_nm: default_nm,
                tolerance_nm: 72.0,
                softness: 0.42,
            }],
            stray_light_tolerance: 0.0,
            stray_light_permeability: 1.0,
            absorption: 0.45,
            inhibition_tolerance: 0.35,
            inhibition_self: 0.0,
            v_dir_enabled: true,
            v_dir_strength: DEFAULT_V_DIR_STRENGTH,
            v_dir_tolerance: DEFAULT_V_DIR_TOLERANCE,
            inhibition_adjacent: 0.12,
            inhibition_cross: 0.12,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterLayer {
    pub filter_curve: Curve1D,
    pub scattering: f32,
    pub reflection: f32,
}

impl Default for FilterLayer {
    fn default() -> Self {
        Self {
            filter_curve: Curve1D::flat_zero_wavelength(),
            scattering: 0.0,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoExposureMode {
    #[default]
    FollowRestore,
    VirtualGreyCard,
    SceneAverage,
}

fn default_deserialized_print_auto_exposure_mode() -> AutoExposureMode {
    AutoExposureMode::VirtualGreyCard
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
    #[serde(default = "default_deserialized_print_auto_exposure_mode")]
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
            auto_exposure_mode: AutoExposureMode::FollowRestore,
            exposure_ev: 0.0,
            dynamic_range_stops: 11.0,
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
            distortion_strength: 0.0,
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
                    softness: 0.32,
                }],
                absorption: 0.500,
                inhibition_tolerance: 0.20,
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
                    softness: 0.34,
                }],
                absorption: 0.514,
                inhibition_tolerance: 0.20,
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
                    softness: 0.36,
                }],
                absorption: 0.583,
                inhibition_tolerance: 0.20,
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
    if sections.input {
        dst.input = src.input.clone();
    }
    if sections.layers {
        dst.layers = src.layers.clone();
    }
    if sections.print {
        dst.print = src.print.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round5_legacy_json_defaults_to_manual_input_metering_and_new_doc_to_scene_average() {
        let new_doc = EditDocument::default();
        assert_eq!(new_doc.input.auto_exposure_mode, InputMeteringMode::SceneAverage);
        assert_eq!(InputParams::default().auto_exposure_mode, InputMeteringMode::SceneAverage);

        let legacy_json = r#"{"schema_version":1,"input":{"exposure_ev":0.5,"temperature":0.0,"tint":0.0,"highlights":0.0,"shadows":0.0,"luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":6.0,"y":6.0}]}},"layers":[],"print":{}}"#;
        let legacy_doc: EditDocument = serde_json::from_str(legacy_json).expect("legacy parse");
        assert_eq!(legacy_doc.input.auto_exposure_mode, InputMeteringMode::Manual);
    }

    #[test]
    fn round8_print_auto_exposure_defaults_to_follow_restore_and_legacy_deserializes_to_virtual_grey_card() {
        let new_doc = EditDocument::default();
        assert_eq!(new_doc.print.auto_exposure_mode, AutoExposureMode::FollowRestore);
        assert_eq!(PrintParams::default().auto_exposure_mode, AutoExposureMode::FollowRestore);

        let legacy_json = r#"{"schema_version":1,"input":{},"layers":[],"print":{"exposure_ev":0.25}}"#;
        let legacy_doc: EditDocument = serde_json::from_str(legacy_json).expect("legacy parse");
        assert_eq!(legacy_doc.print.auto_exposure_mode, AutoExposureMode::VirtualGreyCard);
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

        // Yellow Curve B on layer 2 suppresses Blue (cross=1.0) and spares Green (adj~0)
        orange_red.curve_b = Curve1D::flat_hue_exposure(0.60); // Yellow
        let yel_stack = [chromo_refs[0], chromo_refs[1], &orange_red];
        let (y_adj, y_cross) = resolve_chromogenic_inhibitions(&yel_stack, 2);
        assert!((y_cross - 1.0).abs() < 1e-3);
        assert!(y_adj < 1e-3, "Yellow should spare adjacent Green, got {y_adj}");

        // Soft tolerance smoothness across 2-layer partial mismatch (Red + Green only -> 45 deg = 0.50 err)
        let mut red_only_g = chromo_refs[2].clone();
        red_only_g.v_dir_strength = 1.0;
        let mut prev = -1.0_f32;
        for step in 0..=20 {
            red_only_g.v_dir_tolerance = step as f32 * 0.05;
            let two_stack = [chromo_refs[1], &red_only_g];
            let (adj_s, _) = resolve_chromogenic_inhibitions(&two_stack, 1);
            assert!(adj_s >= prev - 1e-5, "non-monotonic gate at step {step}: {adj_s} < {prev}");
            if prev >= 0.0 {
                assert!((adj_s - prev).abs() < 0.35, "hard cutoff jump at step {step}: {prev} -> {adj_s}");
            }
            prev = adj_s;
        }
        assert!(prev > 0.85, "high tolerance should allow partial adjacent suppression, got {prev}");
    }
}

//! Procedural 32-bit IEEE float Linear Rec.2020 `.pmdng` reference chart generator.
//!
//! Synthesizes the entire reference chart mathematically in 32-bit linear Rec.2020 (no 8-bit
//! raster mapping), following the 4-zone calibration layout (`1600x1070`, 18% neutral gray canvas):
//! 1. Top-left upper (3x6): 18 ColorChecker Classic patches from published CIE 1931 xyY (D65).
//! 2. Top-left lower (4x6): 24 analytical skin-tone lightness ramps in CIE LCh (D65).
//! 3. Top-right: Regular hue hexagon transitioning smoothly from lightness 0 at center to 1 at
//!    the outer boundary, rasterized with 8x8 linear supersampling anti-aliasing (SSAA).
//! 4. Bottom (6x24): Wide-DR HDR neutral grayscale ramp (including >1.0 highlight headroom) plus
//!    5 complementary multi-hue ramps transitioning smoothly into 18% neutral middle gray.
//!
//! Encoded as 3-channel 32-bit IEEE float LinearRaw `.pmdng` (with embedded IFD0 8-bit preview)
//! to completely eliminate Bayer CFA diagonal zippering and color fringing.

use std::path::Path;

use crate::double_exposure::{write_linear_float32_rec2020_dng_with_meta, PmdngExifMeta};
use crate::CoreError;

pub const REF_CHART_WIDTH: u32 = 1600;
pub const REF_CHART_HEIGHT: u32 = 1070;

/// 18% neutral middle gray in linear Rec.2020.
const MID_GRAY: f32 = 0.18;

/// ITU-R BT.2020 XYZ (D65) -> Linear Rec.2020 RGB matrix.
const XYZ_TO_REC2020: [[f64; 3]; 3] = [
    [1.716651188, -0.355670784, -0.253366281],
    [-0.666684352, 1.616481237, 0.015768546],
    [0.017639857, -0.042770613, 0.942103121],
];

/// D65 reference white tristimulus.
const D65_X: f64 = 0.95047;
const D65_Y: f64 = 1.00000;
const D65_Z: f64 = 1.08883;

#[inline]
fn xyz_to_linear_rec2020(x: f64, y: f64, z: f64) -> [f32; 3] {
    let r = XYZ_TO_REC2020[0][0] * x + XYZ_TO_REC2020[0][1] * y + XYZ_TO_REC2020[0][2] * z;
    let g = XYZ_TO_REC2020[1][0] * x + XYZ_TO_REC2020[1][1] * y + XYZ_TO_REC2020[1][2] * z;
    let b = XYZ_TO_REC2020[2][0] * x + XYZ_TO_REC2020[2][1] * y + XYZ_TO_REC2020[2][2] * z;
    [r.max(0.0) as f32, g.max(0.0) as f32, b.max(0.0) as f32]
}

#[inline]
fn xyy_to_linear_rec2020(cx: f64, cy: f64, big_y: f64) -> [f32; 3] {
    if cy <= 1e-6 || big_y <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let big_x = (cx / cy) * big_y;
    let big_z = ((1.0 - cx - cy) / cy) * big_y;
    xyz_to_linear_rec2020(big_x, big_y, big_z)
}

#[inline]
fn lch_d65_to_linear_rec2020(l_star: f64, chroma: f64, hue_deg: f64) -> [f32; 3] {
    let h_rad = hue_deg.to_radians();
    let a = chroma * h_rad.cos();
    let b = chroma * h_rad.sin();

    let fy = (l_star + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;

    let inv_f = |t: f64| -> f64 {
        let delta = 6.0 / 29.0;
        if t > delta {
            t * t * t
        } else {
            3.0 * delta * delta * (t - 4.0 / 29.0)
        }
    };

    let x = D65_X * inv_f(fx);
    let y = D65_Y * inv_f(fy);
    let z = D65_Z * inv_f(fz);
    xyz_to_linear_rec2020(x, y, z)
}

/// IEC 61966-2-1 sRGB EOTF (display sRGB -> linear sRGB).
#[inline]
fn srgb_to_linear(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts display sRGB `[0, 1]` to 32-bit Linear Rec.2020 (D65) without gamut clipping.
#[inline]
fn srgb_to_linear_rec2020(r_srgb: f32, g_srgb: f32, b_srgb: f32) -> [f32; 3] {
    let r = srgb_to_linear(r_srgb as f64);
    let g = srgb_to_linear(g_srgb as f64);
    let b = srgb_to_linear(b_srgb as f64);
    let r2020 = 0.6274039 * r + 0.3292830 * g + 0.0433131 * b;
    let g2020 = 0.0690973 * r + 0.9195404 * g + 0.0113623 * b;
    let b2020 = 0.0163914 * r + 0.0880133 * g + 0.8955953 * b;
    [
        r2020.max(0.0) as f32,
        g2020.max(0.0) as f32,
        b2020.max(0.0) as f32,
    ]
}

/// Normalized pointy-top regular hexagon distance: `0.0` at center, `1.0` on all 6 outer edges.
#[inline]
fn hex_normalized_radius(px: f32, py: f32, circumradius: f32) -> f32 {
    let inradius = circumradius * 0.8660254_f32; // R * sqrt(3)/2
    // Pointy-top hexagon outward edge normals: 0°, 60°, 120°
    let d0 = px.abs();
    let d1 = (0.5 * px + 0.8660254_f32 * py).abs();
    let d2 = (0.5 * px - 0.8660254_f32 * py).abs();
    d0.max(d1.max(d2)) / inradius
}

/// Evaluates the hue hexagon color at offset `(px, py)` from center, or returns `None` if outside.
/// Uses the exact orthographic isometric projection of the 3 visible faces of the `[0, 1]^3` sRGB
/// color cube viewed from `(0, 0, 0)` (matching the original reference chart's smooth transitions):
/// Bottom=Red, Lower-Left=Yellow, Upper-Left=Green, Top=Cyan, Upper-Right=Blue, Lower-Right=Magenta.
#[inline]
fn sample_hue_hexagon(px: f32, py: f32, circumradius: f32) -> Option<[f32; 3]> {
    let r_hex = hex_normalized_radius(px, py, circumradius);
    if r_hex > 1.0 {
        return None;
    }
    let inv_s3 = 0.577350269_f32; // 1 / sqrt(3)
    let x = px / circumradius;
    let y = py / circumradius;

    // Face 1 (R-G, b=0): e_R=(0, +1), e_G=(-sqrt(3)/2, -1/2)
    let g1 = -2.0 * inv_s3 * x;
    let r1 = y - inv_s3 * x;
    let (rs, gs, bs) = if r1 >= -1e-6 && g1 >= -1e-6 {
        (r1.clamp(0.0, 1.0), g1.clamp(0.0, 1.0), 0.0)
    } else {
        // Face 2 (G-B, r=0): e_G=(-sqrt(3)/2, -1/2), e_B=(+sqrt(3)/2, -1/2)
        let g2 = -y - inv_s3 * x;
        let b2 = -y + inv_s3 * x;
        if g2 >= -1e-6 && b2 >= -1e-6 {
            (0.0, g2.clamp(0.0, 1.0), b2.clamp(0.0, 1.0))
        } else {
            // Face 3 (B-R, g=0): e_B=(+sqrt(3)/2, -1/2), e_R=(0, +1)
            let b3 = 2.0 * inv_s3 * x;
            let r3 = y + inv_s3 * x;
            (r3.clamp(0.0, 1.0), 0.0, b3.clamp(0.0, 1.0))
        }
    };
    Some(srgb_to_linear_rec2020(rs, gs, bs))
}

/// Perceptually uniform blend between two linear Rec.2020 colors via gamma-2.2 encoding.
#[inline]
fn blend_perceptual_linear(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    let inv_g = 1.0 / 2.2_f32;
    let mix_ch = |ca: f32, cb: f32| -> f32 {
        let pa = ca.max(0.0).powf(inv_g);
        let pb = cb.max(0.0).powf(inv_g);
        (pa * (1.0 - t) + pb * t).powf(2.2)
    };
    [mix_ch(a[0], b[0]), mix_ch(a[1], b[1]), mix_ch(a[2], b[2])]
}

fn fill_rect(
    buf: &mut [[f32; 3]],
    w: usize,
    x0: usize,
    y0: usize,
    rw: usize,
    rh: usize,
    color: [f32; 3],
) {
    for y in y0..(y0 + rh) {
        let row = y * w;
        for x in x0..(x0 + rw) {
            buf[row + x] = color;
        }
    }
}

/// Generates the 1600x1070 procedural Linear Rec.2020 float32 pixel buffer for the reference chart.
pub fn build_reference_chart_linear_rec2020() -> Vec<[f32; 3]> {
    let w = REF_CHART_WIDTH as usize;
    let h = REF_CHART_HEIGHT as usize;
    let bg = [MID_GRAY, MID_GRAY, MID_GRAY];
    let mut pixels = vec![bg; w * h];

    // 1. Top-left upper (3x6): Standard 18 ColorChecker Classic patches in CIE 1931 xyY (D65)
    const COLORCHECKER_XYY: [[(f64, f64, f64); 6]; 3] = [
        [
            (0.4002, 0.3504, 0.1005), // Dark Skin
            (0.3773, 0.3585, 0.3582), // Light Skin
            (0.2470, 0.2512, 0.1933), // Blue Sky
            (0.3372, 0.4220, 0.1329), // Foliage
            (0.2651, 0.2400, 0.2427), // Blue Flower
            (0.2608, 0.3430, 0.4306), // Bluish Green
        ],
        [
            (0.5060, 0.4070, 0.3005), // Orange
            (0.2110, 0.1750, 0.1200), // Purplish Blue
            (0.4533, 0.3058, 0.1977), // Moderate Red
            (0.2845, 0.2020, 0.0656), // Purple
            (0.3800, 0.4887, 0.4429), // Yellow Green
            (0.4729, 0.4375, 0.4306), // Orange Yellow
        ],
        [
            (0.1866, 0.1285, 0.0611), // Blue
            (0.3046, 0.4782, 0.2339), // Green
            (0.5385, 0.3129, 0.1200), // Red
            (0.4480, 0.4703, 0.5910), // Yellow
            (0.3635, 0.2325, 0.1977), // Magenta
            (0.1958, 0.2519, 0.1977), // Cyan
        ],
    ];
    for (row_i, row) in COLORCHECKER_XYY.iter().enumerate() {
        let y0 = 40 + row_i * (84 + 10);
        for (col_i, &(cx, cy, big_y)) in row.iter().enumerate() {
            let x0 = 40 + col_i * (115 + 11);
            fill_rect(&mut pixels, w, x0, y0, 115, 84, xyy_to_linear_rec2020(cx, cy, big_y));
        }
    }

    // 2. Top-left lower (4x6): 24 procedural skin-tone swatches across 4 hue families & 6 L* steps
    const SKIN_FAMILIES: [(f64, f64); 4] = [
        (42.0, 14.5), // Rosy-neutral
        (49.0, 20.0), // Neutral-warm
        (57.0, 26.0), // Golden / honey
        (36.0, 25.0), // Warm terracotta / deep
    ];
    const SKIN_L_STEPS: [f64; 6] = [85.0, 75.0, 64.5, 53.5, 41.5, 29.0];
    for (fam_i, &(hue_deg, base_chroma)) in SKIN_FAMILIES.iter().enumerate() {
        let row_i = 3 + fam_i;
        let y0 = 40 + row_i * (84 + 10);
        for (col_i, &l_star) in SKIN_L_STEPS.iter().enumerate() {
            let norm = (l_star - 57.0) / 34.0;
            let chroma = base_chroma * (1.0 - 0.48 * norm * norm).clamp(0.42, 1.0);
            let x0 = 40 + col_i * (115 + 11);
            fill_rect(
                &mut pixels,
                w,
                x0,
                y0,
                115,
                84,
                lch_d65_to_linear_rec2020(l_star, chroma, hue_deg),
            );
        }
    }

    // 3. Top-right: Procedural hue hexagon (center lightness 0 -> outer edge lightness 1)
    //    with 8x8 linear supersampling anti-aliasing (SSAA) for razor-smooth diagonal edges.
    let cx = 1185.0_f32;
    let cy = 365.0_f32;
    let radius = 326.0_f32;
    const SS: usize = 8;
    const INV_SS: f32 = 1.0 / (SS as f32);
    const INV_SS2: f32 = 1.0 / ((SS * SS) as f32);

    for y in 34..=696 {
        let row = y * w;
        for x in 896..=1474 {
            let px0 = x as f32 - cx;
            let py0 = y as f32 - cy;
            let r_center = hex_normalized_radius(px0, py0, radius);

            // Fast path strictly outside or strictly inside (away from boundary & center singularity)
            if r_center > 1.012 {
                continue;
            }
            if r_center < 0.985 && r_center > 0.02 {
                if let Some(c) = sample_hue_hexagon(px0, py0, radius) {
                    pixels[row + x] = c;
                }
                continue;
            }

            // 8x8 stratified subpixel supersampling in linear Rec.2020
            let mut acc = [0.0_f32; 3];
            for sy in 0..SS {
                let py = py0 + (sy as f32 + 0.5) * INV_SS - 0.5;
                for sx in 0..SS {
                    let px = px0 + (sx as f32 + 0.5) * INV_SS - 0.5;
                    let sample = sample_hue_hexagon(px, py, radius).unwrap_or(bg);
                    acc[0] += sample[0];
                    acc[1] += sample[1];
                    acc[2] += sample[2];
                }
            }
            pixels[row + x] = [acc[0] * INV_SS2, acc[1] * INV_SS2, acc[2] * INV_SS2];
        }
    }

    // 4. Bottom (6 rows x 24 patches: 12 left + 12 right)
    // Row 0: Wide-DR HDR neutral grayscale ramp anchored around 18% middle gray with >1.0 HDR headroom
    {
        let y0 = 724;
        // 24 steps: col 0 = 0.0 (black), cols 1..23 span -5.5 EV to +2.0 EV (0.022 to 4.0 linear)
        for idx in 0..24 {
            let luma = if idx == 0 {
                0.0_f32
            } else {
                let frac = (idx - 1) as f32 / 22.0; // 0.0 .. 1.0
                let ev = -5.5 + frac * 7.5; // -5.5 EV .. +2.0 EV (mid-gray ~0.18 at idx=10..11, 1.0 at idx=17, 4.0 at idx=23)
                2.0_f32.powf(ev)
            };
            let x0 = if idx < 12 {
                40 + idx * (56 + 6)
            } else {
                833 + (idx - 12) * (56 + 6)
            };
            fill_rect(&mut pixels, w, x0, y0, 56, 42, [luma, luma, luma]);
        }
    }

    // Rows 1..5: 5 complementary multi-hue ramps transitioning smoothly into 18% neutral middle gray
    const HUE_PAIRS: [([f32; 3], [f32; 3]); 5] = [
        ([0.92, 0.02, 0.02], [0.02, 0.88, 0.92]), // Red <-> Mid Gray <-> Cyan
        ([0.02, 0.88, 0.04], [0.90, 0.04, 0.88]), // Green <-> Mid Gray <-> Magenta
        ([0.04, 0.06, 0.95], [0.95, 0.90, 0.02]), // Blue <-> Mid Gray <-> Yellow
        ([0.95, 0.30, 0.02], [0.02, 0.36, 0.95]), // Orange <-> Mid Gray <-> Azure
        ([0.42, 0.04, 0.95], [0.46, 0.92, 0.02]), // Violet <-> Mid Gray <-> Chartreuse
    ];
    for (pair_i, &(left_hue, right_hue)) in HUE_PAIRS.iter().enumerate() {
        let y0 = 724 + (pair_i + 1) * (42 + 10);
        // Left 12 steps: outer saturated hue (col=0) converging into 18% neutral gray center
        for col in 0..12 {
            let t = col as f32 / 12.0;
            let c = blend_perceptual_linear(left_hue, bg, t);
            let x0 = 40 + col * (56 + 6);
            fill_rect(&mut pixels, w, x0, y0, 56, 42, c);
        }
        // Right 12 steps: diverging from 18% neutral gray center to outer saturated hue (col=11)
        for col in 0..12 {
            let t = (col + 1) as f32 / 12.0;
            let c = blend_perceptual_linear(bg, right_hue, t);
            let x0 = 833 + col * (56 + 6);
            fill_rect(&mut pixels, w, x0, y0, 56, 42, c);
        }
    }

    pixels
}

/// Generates and writes the 32-bit IEEE float 3-channel LinearRaw Rec.2020 `.pmdng` reference chart.
pub fn generate_reference_chart_pmdng(output_path: &Path) -> Result<(u32, u32), CoreError> {
    let pixels = build_reference_chart_linear_rec2020();
    let meta = PmdngExifMeta {
        make: Some("Photon Meteor".to_string()),
        model: Some("Reference Chart 32-bit".to_string()),
        software: Some(format!("Photon Meteor {}", crate::ENGINE_VERSION)),
        date_time: None,
        exposure_time_s: None,
        f_number: None,
        iso: Some(100),
        focal_length_mm: None,
        merged_frame_count: Some(1),
    };
    write_linear_float32_rec2020_dng_with_meta(
        output_path,
        REF_CHART_WIDTH,
        REF_CHART_HEIGHT,
        &pixels,
        Some(&meta),
    )?;
    Ok((REF_CHART_WIDTH, REF_CHART_HEIGHT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode_image_file, inspect_image_metadata};

    #[test]
    fn reference_chart_hexagon_has_zero_center_unit_edge_and_smooth_aa() {
        let pixels = build_reference_chart_linear_rec2020();
        let w = REF_CHART_WIDTH as usize;

        // Center of hexagon (1185, 365) should have ~0 lightness (black)
        let c = pixels[365 * w + 1185];
        assert!(
            c[0] < 0.002 && c[1] < 0.002 && c[2] < 0.002,
            "hexagon center should be near 0.0, got {c:?}"
        );

        // Just inside the top vertex (1185, 365 - 323 = 42) should have max channel near 1.0
        let edge_in = pixels[42 * w + 1185];
        let max_ch = edge_in[0].max(edge_in[1]).max(edge_in[2]);
        assert!(
            max_ch > 0.95 && max_ch <= 1.001,
            "hexagon outer boundary should reach lightness ~1.0, got {edge_in:?}"
        );

        // Verify 8x8 SSAA produces intermediate blended pixels along the 30-degree slanted edge
        let mut blended_count = 0usize;
        for x in 1190..1460 {
            for y in 40..210 {
                let p = pixels[y * w + x];
                let d_bg = (p[0] - MID_GRAY).abs() + (p[1] - MID_GRAY).abs() + (p[2] - MID_GRAY).abs();
                let r_hex = hex_normalized_radius(x as f32 - 1185.0, y as f32 - 365.0, 326.0);
                if (r_hex - 1.0).abs() < 0.005 && d_bg > 0.01 {
                    blended_count += 1;
                }
            }
        }
        assert!(blended_count > 100, "expected smooth AA coverage along slanted hexagon edge");

        // Verify HDR highlight headroom > 1.0 in the neutral grayscale ramp (last patch of row 0)
        let hdr_white = pixels[(724 + 20) * w + (833 + 11 * 62 + 20)];
        assert!(
            hdr_white[0] > 3.5 && (hdr_white[0] - hdr_white[1]).abs() < 1e-4,
            "expected HDR highlight > 3.5 in grayscale ramp, got {hdr_white:?}"
        );
    }

    #[test]
    fn reference_chart_pmdng_generates_linear_raw_with_preview_and_decodes_cleanly() {
        let tmp = std::env::temp_dir().join("photon_meteor_ref_chart_linear_test.pmdng");
        let _ = std::fs::remove_file(&tmp);
        let (w, h) = generate_reference_chart_pmdng(&tmp).expect("generate reference pmdng");
        assert_eq!((w, h), (1600, 1070));

        // Verify metadata inspection picks the full-res SubIFD (1600x1070) rather than the IFD0 preview
        let meta = inspect_image_metadata(&tmp).expect("inspect reference pmdng");
        assert_eq!((meta.width, meta.height), (1600, 1070));
        assert!(meta.is_raw);
        assert_eq!(meta.camera_model.as_deref(), Some("Reference Chart 32-bit"));

        // Verify full-res lossless decode preserves >1.0 HDR headroom and zero Bayer zippering
        let dec = decode_image_file(&tmp, None).expect("decode reference pmdng full-res");
        assert!(dec.is_raw);
        assert_eq!((dec.width, dec.height), (1600, 1070));
        assert!(dec.linear_rec2020.iter().all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite()));
        let hdr_white = dec.linear_rec2020[(724 + 20) * 1600 + (833 + 11 * 62 + 20)];
        assert!(hdr_white[0] > 3.5, "HDR headroom must survive LinearRaw roundtrip, got {hdr_white:?}");

        // Verify IFD0 contains an 8-bit RGB preview (NewSubfileType=1, PhotometricInterpretation=2)
        // and SubIFD contains 3-channel LinearRaw (PhotometricInterpretation=34892, SamplesPerPixel=3)
        let bytes = std::fs::read(&tmp).unwrap();
        let ifd0_off = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let count = u16::from_le_bytes(bytes[ifd0_off..ifd0_off + 2].try_into().unwrap()) as usize;
        let mut found_preview_subfile = false;
        let mut found_rgb_photo = false;
        let mut sub_ifd_off = 0usize;
        for i in 0..count {
            let e = ifd0_off + 2 + i * 12;
            let tag = u16::from_le_bytes(bytes[e..e + 2].try_into().unwrap());
            let val = u32::from_le_bytes(bytes[e + 8..e + 12].try_into().unwrap());
            if tag == 0x00FE && val == 1 { found_preview_subfile = true; }
            if tag == 0x0106 && (val & 0xFFFF) == 2 { found_rgb_photo = true; }
            if tag == 0x014A && val > 0 { sub_ifd_off = val as usize; }
        }
        assert!(found_preview_subfile && found_rgb_photo && sub_ifd_off > 0);

        let sub_count = u16::from_le_bytes(bytes[sub_ifd_off..sub_ifd_off + 2].try_into().unwrap()) as usize;
        let mut sub_photo = 0u16;
        let mut sub_spp = 0u16;
        for i in 0..sub_count {
            let e = sub_ifd_off + 2 + i * 12;
            let tag = u16::from_le_bytes(bytes[e..e + 2].try_into().unwrap());
            let val = u16::from_le_bytes(bytes[e + 8..e + 10].try_into().unwrap());
            if tag == 0x0106 { sub_photo = val; }
            if tag == 0x0115 { sub_spp = val; }
        }
        assert_eq!(sub_photo, 34892, "SubIFD must be LinearRaw (34892)");
        assert_eq!(sub_spp, 3, "SubIFD must be 3-channel RGB");
        let _ = std::fs::remove_file(&tmp);
    }
}

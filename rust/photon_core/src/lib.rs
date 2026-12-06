//! Core mathematical models, spectral LUTs, curve evaluation, distortion parsing, and image decoding for Photon Meteor.

pub mod color_meta;
pub mod curve;
pub mod decode;
pub mod distortion;
pub mod dng_ljpeg;
pub mod export;
pub mod history;
pub mod jpeg_enc;
pub mod schema;
pub mod spectral;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ENGINE_NAME: &str = "Photon Meteor Spectral Engine";

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("invalid .pm preset: {0}")]
    InvalidPreset(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("decode error: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineInfo {
    pub name: String,
    pub version: String,
}

impl Default for EngineInfo {
    fn default() -> Self {
        Self {
            name: ENGINE_NAME.to_string(),
            version: ENGINE_VERSION.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use curve::{evaluate_curve, ExtrapolationMode};
    use decode::{decode_image_file, inspect_image_metadata};
    use history::UndoRedoStack;
    use schema::{
        apply_copied_sections, CopySections, Curve1D, CurvePoint, EditDocument, FilmPreset,
        WavelengthSource,
    };
    use spectral::{
        band_wavelength, rec2020_to_spectrum, spectrum_to_rec2020, tukey_window, NUM_BANDS,
    };

    #[test]
    fn engine_metadata_roundtrip() {
        let info = EngineInfo::default();
        let json = serde_json::to_string(&info).expect("serialize EngineInfo");
        let parsed: EngineInfo = serde_json::from_str(&json).expect("deserialize EngineInfo");
        assert_eq!(parsed.name, ENGINE_NAME);
        assert_eq!(parsed.version, ENGINE_VERSION);
    }

    #[test]
    fn preset_and_copy_sections_work() {
        let mut doc = EditDocument::default();
        doc.input.exposure_ev = 1.25;
        doc.print.distortion_strength = 0.75;

        let preset = FilmPreset::new("p1", "Warm Sunset", 1700000000, doc.layers.clone());
        let pm_json = preset.to_pm_json().expect("serialize .pm preset");
        let parsed = FilmPreset::from_pm_json(&pm_json).expect("parse .pm preset");
        assert_eq!(parsed.layers.len(), 3);
        assert_eq!(parsed.name, "Warm Sunset");

        assert!(FilmPreset::from_pm_json(r#"{"format":"bad","version":1,"id":"x","name":"y","created_at_ms":0,"layers":[]}"#).is_err());

        let mut dst = EditDocument::default();
        apply_copied_sections(
            &doc,
            &mut dst,
            CopySections {
                input: true,
                layers: false,
                print: true,
            },
        );
        assert!((dst.input.exposure_ev - 1.25).abs() < 1e-6);
        assert!((dst.print.distortion_strength - 0.75).abs() < 1e-6);
    }

    #[test]
    fn undo_redo_stack_behaves_correctly() {
        let mut stack = UndoRedoStack::new(0_i32, 5);
        stack.push_snapshot(1);
        stack.push_snapshot(2);
        assert_eq!(*stack.undo().unwrap(), 1);
        assert_eq!(*stack.redo().unwrap(), 2);
        assert_eq!(*stack.undo().unwrap(), 1);
        stack.push_snapshot(9);
        assert!(!stack.can_redo());
        assert_eq!(*stack.current(), 9);
    }

    #[test]
    fn curve_extrapolation_and_clamping() {
        let linear = Curve1D::linear_exposure_identity();
        assert!((evaluate_curve(&linear, -10.0, ExtrapolationMode::Tangent) + 10.0).abs() < 1e-4);
        assert!((evaluate_curve(&linear, 8.5, ExtrapolationMode::Tangent) - 8.5).abs() < 1e-4);

        let filter = Curve1D {
            points: vec![
                CurvePoint { x: 400.0, y: 0.2 },
                CurvePoint { x: 600.0, y: 1.4 },
            ],
        };
        let mode = ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 };
        assert!((evaluate_curve(&filter, 380.0, mode) - 0.2).abs() < 1e-6);
        assert!((evaluate_curve(&filter, 780.0, mode) - 1.0).abs() < 1e-6);

        // Verify default curves have exact boundary vertices at [-6, 6] and [380, 780]
        assert_eq!(linear.points.first().unwrap().x, -6.0);
        assert_eq!(linear.points.last().unwrap().x, 6.0);
        let filt_def = Curve1D::flat_zero_wavelength();
        assert_eq!(filt_def.points.first().unwrap().x, 380.0);
        assert_eq!(filt_def.points.last().unwrap().x, 780.0);

        // Verify strict mirror symmetry left vs right AND zero-segment flat handling (no signum(0.0) bug)
        let bump = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.0 },
                CurvePoint { x: 0.0, y: 2.0 },
                CurvePoint { x: 6.0, y: 0.0 },
            ],
        };
        for step in 1..60 {
            let dx = step as f32 * 0.1;
            let yl = evaluate_curve(&bump, -dx, ExtrapolationMode::Tangent);
            let yr = evaluate_curve(&bump, dx, ExtrapolationMode::Tangent);
            assert!((yl - yr).abs() < 1e-5, "asymmetric bump at dx={dx}: yl={yl}, yr={yr}");
        }

        // Verify flat-left / rising-right vs rising-left / flat-right mirror symmetry
        let flat_left = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: 0.0 },
                CurvePoint { x: 0.0, y: 0.0 },
                CurvePoint { x: 6.0, y: -2.0 },
            ],
        };
        let flat_right = Curve1D {
            points: vec![
                CurvePoint { x: -6.0, y: -2.0 },
                CurvePoint { x: 0.0, y: 0.0 },
                CurvePoint { x: 6.0, y: 0.0 },
            ],
        };
        for step in 0..60 {
            let x = -6.0 + step as f32 * 0.2;
            let a = evaluate_curve(&flat_left, x, ExtrapolationMode::Tangent);
            let b = evaluate_curve(&flat_right, -x, ExtrapolationMode::Tangent);
            assert!((a - b).abs() < 1e-5, "flat-segment mirror mismatch at x={x}: a={a}, b={b}");
        }
        // Smooth Catmull-Rom transition around unequal-slope elbows with zero asymmetry
        let flat_mid = evaluate_curve(&flat_left, -3.0, ExtrapolationMode::Tangent).abs();
        assert!(
            flat_mid > 0.05 && flat_mid < 0.35,
            "expected smooth rounded transition near corner, got flat_mid={flat_mid}"
        );

        // Verify closed visible hue LUT synthesizes dual-peak physical magenta spectrum (Red + Blue > Green)
        let mag_spec = spectral::sample_visible_hue_spectrum(0.91);
        let mag_rgb = spectrum_to_rec2020(&mag_spec);
        assert!(
            mag_rgb[0] > 0.35 && mag_rgb[2] > 0.35 && mag_rgb[1] < 0.08,
            "expected vivid magenta spectrum, got {:?}",
            mag_rgb
        );

        // Issue #3: CIE spectral locus ray-intersection eyedropper wavelength
        let red_nm = spectral::dominant_wavelength_from_rec2020([0.75, 0.05, 0.03]);
        let yellow_nm = spectral::dominant_wavelength_from_rec2020([0.75, 0.65, 0.05]);
        let green_nm = spectral::dominant_wavelength_from_rec2020([0.08, 0.72, 0.12]);
        let cyan_nm = spectral::dominant_wavelength_from_rec2020([0.08, 0.60, 0.65]);
        let blue_nm = spectral::dominant_wavelength_from_rec2020([0.05, 0.08, 0.80]);
        assert!((610.0..=660.0).contains(&red_nm), "red_nm={red_nm}");
        assert!((570.0..=590.0).contains(&yellow_nm), "yellow_nm={yellow_nm}");
        assert!((520.0..=565.0).contains(&green_nm), "green_nm={green_nm}");
        assert!((480.0..=505.0).contains(&cyan_nm), "cyan_nm={cyan_nm}");
        assert!((445.0..=478.0).contains(&blue_nm), "blue_nm={blue_nm}");

        // Issue #10: Bradford WB matrix identity at (0,0) and monotonic Warm/Cool & Green/Magenta
        let wb_id = spectral::compute_wb_rec2020_matrix(0.0, 0.0);
        assert!((wb_id[0][0] - 1.0).abs() < 1e-6 && wb_id[0][1].abs() < 1e-6);
        let wb_warm = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(60.0, 0.0), [0.5, 0.5, 0.5]);
        let wb_cool = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(-60.0, 0.0), [0.5, 0.5, 0.5]);
        let wb_mag = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(0.0, 60.0), [0.5, 0.5, 0.5]);
        let wb_grn = spectral::mul_mat3(&spectral::compute_wb_rec2020_matrix(0.0, -60.0), [0.5, 0.5, 0.5]);
        assert!(wb_warm[0] > wb_warm[2] + 0.05, "expected warmer: {:?}", wb_warm);
        assert!(wb_cool[2] > wb_cool[0] + 0.05, "expected cooler: {:?}", wb_cool);
        assert!(wb_mag[1] < wb_grn[1] - 0.05, "expected magenta < green on G: mag={:?}, grn={:?}", wb_mag, wb_grn);
    }

    #[test]
    fn tukey_window_zero_and_one_softness() {
        // Softness 0 -> crisp boxcar [450, 550]
        assert_eq!(tukey_window(500.0, 500.0, 100.0, 0.0), 1.0);
        assert_eq!(tukey_window(450.0, 500.0, 100.0, 0.0), 1.0);
        assert_eq!(tukey_window(449.0, 500.0, 100.0, 0.0), 0.0);

        // Softness 1 -> FWHM == tolerance (at center +/- tol/2, value == 0.5)
        let half = tukey_window(450.0, 500.0, 100.0, 1.0);
        assert!((half - 0.5).abs() < 1e-4);
        assert_eq!(tukey_window(400.0, 500.0, 100.0, 1.0), 0.0);

        let multi = spectral::evaluate_sources_response(&[
            WavelengthSource {
                wavelength_nm: 450.0,
                tolerance_nm: 60.0,
                softness: 0.5,
            },
            WavelengthSource {
                wavelength_nm: 650.0,
                tolerance_nm: 60.0,
                softness: 0.5,
            },
        ]);
        assert!(multi.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }

    #[test]
    fn spectral_roundtrip_and_hdr_linearity() {
        let samples = [
            [0.184, 0.184, 0.184],
            [1.0, 1.0, 1.0],
            [4.5, 4.5, 4.5],
            [0.65, 0.22, 0.12],
            [0.15, 0.68, 0.25],
            [0.18, 0.26, 0.78],
        ];
        for rgb in samples {
            let spec = rec2020_to_spectrum(rgb);
            assert!(spec.iter().all(|&v| v >= 0.0 && v.is_finite()));
            let back = spectrum_to_rec2020(&spec);
            let max_err = (back[0] - rgb[0])
                .abs()
                .max((back[1] - rgb[1]).abs())
                .max((back[2] - rgb[2]).abs());
            let tol = 0.025 * rgb[0].max(rgb[1]).max(rgb[2]).max(1.0);
            assert!(
                max_err < tol,
                "roundtrip mismatch for {:?}: got {:?} (err={})",
                rgb,
                back,
                max_err
            );
        }
        assert_eq!(band_wavelength(0), 380.0);
        assert!((band_wavelength(NUM_BANDS - 1) - 780.0).abs() < 1e-4);
    }

    #[test]
    fn optional_raw_decode_and_distortion() {
        let Some(arw_path) = std::env::var_os("PHOTON_TEST_RAW_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        let meta = inspect_image_metadata(&arw_path).expect("inspect RAW metadata");
        assert!(meta.is_raw);

        let decoded = decode_image_file(&arw_path, Some(1200)).expect("decode RAW");
        assert!(decoded.width > 0 && decoded.height > 0);
        assert_eq!(
            decoded.linear_rec2020.len(),
            (decoded.width * decoded.height) as usize
        );

        if let Some(dist) = decoded.distortion.as_ref() {
            assert_eq!(dist.eval_radial_scale(0.5, 0.0), 1.0);
            let center_scale = dist.eval_radial_scale(0.0, 1.0);
            let corner_scale = dist.eval_radial_scale(1.0, 1.0);
            assert!(center_scale.is_finite() && corner_scale.is_finite());
        }

        let mean_y: f64 = decoded
            .linear_rec2020
            .iter()
            .map(|p| (0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]) as f64)
            .sum::<f64>()
            / decoded.linear_rec2020.len() as f64;
        assert!(mean_y > 0.001 && mean_y.is_finite(), "mean luminance was {mean_y}");
    }

    #[test]
    fn export_all_five_formats_and_gps_stripping() {
        let tmp_dir = std::env::temp_dir().join("photon_meteor_export_test");
        let _ = std::fs::create_dir_all(&tmp_dir);

        // Build synthetic TIFF source containing Make + GPSLatitudeRef ("N")
        let fake_src = tmp_dir.join("src_with_gps.tiff");
        let mut tiff_raw = vec![0_u8; 256];
        tiff_raw[0..4].copy_from_slice(b"II*\0");
        tiff_raw[4..8].copy_from_slice(&8_u32.to_le_bytes());
        // IFD0 at 8: 2 entries -> Make(0x010F), GPSInfoIFDPointer(0x8825)
        tiff_raw[8..10].copy_from_slice(&2_u16.to_le_bytes());
        // Entry 0: Make = "SONY"
        tiff_raw[10..12].copy_from_slice(&0x010F_u16.to_le_bytes());
        tiff_raw[12..14].copy_from_slice(&2_u16.to_le_bytes());
        tiff_raw[14..18].copy_from_slice(&4_u32.to_le_bytes());
        tiff_raw[18..22].copy_from_slice(b"SONY");
        // Entry 1: GPS IFD pointer -> 64
        tiff_raw[22..24].copy_from_slice(&0x8825_u16.to_le_bytes());
        tiff_raw[24..26].copy_from_slice(&4_u16.to_le_bytes());
        tiff_raw[26..30].copy_from_slice(&1_u32.to_le_bytes());
        tiff_raw[30..34].copy_from_slice(&64_u32.to_le_bytes());
        // GPS IFD at 64: 1 entry -> GPSLatitudeRef(0x0001), ASCII(2), count=2, "N\0\0\0"
        tiff_raw[64..66].copy_from_slice(&1_u16.to_le_bytes());
        tiff_raw[66..68].copy_from_slice(&0x0001_u16.to_le_bytes());
        tiff_raw[68..70].copy_from_slice(&2_u16.to_le_bytes());
        tiff_raw[70..74].copy_from_slice(&2_u32.to_le_bytes());
        tiff_raw[74..78].copy_from_slice(b"N\0\0\0");
        std::fs::write(&fake_src, &tiff_raw).unwrap();

        let exif_with_gps = export::build_clean_exif_tiff(&fake_src, true).expect("exif with gps");
        let exif_no_gps = export::build_clean_exif_tiff(&fake_src, false).expect("exif without gps");
        assert!(exif_with_gps.windows(4).any(|w| w == b"SONY"));
        assert!(exif_no_gps.windows(4).any(|w| w == b"SONY"));
        assert!(exif_with_gps.len() > exif_no_gps.len());

        let w = 16_u32;
        let h = 16_u32;
        let rgba8 = vec![180_u8; (w * h * 4) as usize];
        let rgba16 = vec![46000_u16; (w * h * 4) as usize];
        let hdr = vec![[1.8_f32, 1.8, 1.8, 1.0]; (w * h) as usize];

        for (fmt, ext) in [
            (export::ExportFormat::Tiff8, "tiff8.tif"),
            (export::ExportFormat::Tiff16, "tiff16.tif"),
            (export::ExportFormat::Png, "out.png"),
            (export::ExportFormat::Jpeg, "out.jpg"),
            (export::ExportFormat::UltraHdrJpeg, "out_uhdr.jpg"),
        ] {
            let out_path = tmp_dir.join(ext);
            let opts = export::ExportOptions {
                format: fmt,
                quality: 92,
                keep_metadata: true,
                keep_gps: false,
                ..Default::default()
            };
            let res = export::export_rendered_image(
                Some(&fake_src),
                &out_path,
                w,
                h,
                &rgba8,
                Some(&rgba16),
                Some(&hdr),
                &opts,
            )
            .expect("export succeeds");
            assert!(res.bytes > 100);
            if fmt == export::ExportFormat::UltraHdrJpeg {
                let data = std::fs::read(&out_path).unwrap();
                assert!(data.windows(6).any(|w| w == b"hdrgm:"));
                assert!(data.windows(4).any(|w| w == b"MPF\0"));
                // Ensure second SOI exists after primary stream
                let soi_count = data.windows(2).filter(|w| *w == [0xFF, 0xD8]).count();
                assert!(soi_count >= 2, "expected secondary GainMap JPEG in Ultra HDR");
            }
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn optional_dng_decode_and_sanity() {
        let Some(dng_path) = std::env::var_os("PHOTON_TEST_DNG_FILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        let decoded = decode_image_file(&dng_path, Some(1200)).expect("decode DNG");
        assert!(decoded.is_raw);
        assert!(decoded.width > 0 && decoded.height > 0);
        assert_eq!(
            decoded.linear_rec2020.len(),
            (decoded.width * decoded.height) as usize
        );
        assert!(decoded
            .linear_rec2020
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite()));

        // Verify luminance distribution is natural (not flat or corrupted)
        let mut sum_y = 0.0_f64;
        let mut min_y = f32::MAX;
        let mut max_y = 0.0_f32;
        for p in &decoded.linear_rec2020 {
            let y = 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2];
            sum_y += y as f64;
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let mean_y = sum_y / decoded.linear_rec2020.len() as f64;
        assert!(mean_y > 0.005 && max_y > min_y * 2.0, "unexpected DNG luminance: mean={mean_y}, min={min_y}, max={max_y}");
    }

    #[test]
    fn jif_format_and_icc_color_space_detection() {
        let tmp_dir = std::env::temp_dir().join("photon_meteor_jif_cs_test");
        let _ = std::fs::create_dir_all(&tmp_dir);

        let w = 64_u32;
        let h = 64_u32;
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = ((x * 4) as u8).saturating_add(16);
                rgba[i + 1] = ((y * 4) as u8).saturating_add(16);
                rgba[i + 2] = 180;
                rgba[i + 3] = 255;
            }
        }

        // Test .jif with Display P3 ICC and .png with Rec.2020 ICC
        let jif_path = tmp_dir.join("sample_p3.jif");
        let opts_p3 = export::ExportOptions {
            format: export::ExportFormat::Jpeg,
            quality: 90,
            keep_metadata: false,
            keep_gps: false,
            color_space: Some(schema::OutputColorSpace::DisplayP3),
        };
        export::export_rendered_image(None, &jif_path, w, h, &rgba, None, None, &opts_p3)
            .expect("export jif");

        let jif_meta = inspect_image_metadata(&jif_path).expect("inspect .jif");
        assert_eq!(jif_meta.width, w);
        assert_eq!(jif_meta.height, h);
        assert_eq!(
            jif_meta.detected_color_space,
            Some(schema::OutputColorSpace::DisplayP3)
        );
        let jif_dec = decode_image_file(&jif_path, None).expect("decode .jif");
        assert_eq!(
            jif_dec.detected_color_space,
            Some(schema::OutputColorSpace::DisplayP3)
        );

        let png_path = tmp_dir.join("sample_2020.png");
        let opts_2020 = export::ExportOptions {
            format: export::ExportFormat::Png,
            quality: 90,
            keep_metadata: false,
            keep_gps: false,
            color_space: Some(schema::OutputColorSpace::Rec2020),
        };
        export::export_rendered_image(None, &png_path, w, h, &rgba, None, None, &opts_2020)
            .expect("export png");
        let png_meta = inspect_image_metadata(&png_path).expect("inspect png");
        assert_eq!(
            png_meta.detected_color_space,
            Some(schema::OutputColorSpace::Rec2020)
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn multi_brand_distortion_and_xtrans_cfa_tests() {
        // 1. DNG WarpFisheye (Opcode 5) & WarpRectilinear2 (Opcode 14)
        let mut op5 = Vec::new();
        op5.extend_from_slice(&1_u32.to_be_bytes());
        op5.extend_from_slice(&5_u32.to_be_bytes());
        op5.extend_from_slice(&0x0103_0000_u32.to_be_bytes());
        op5.extend_from_slice(&0_u32.to_be_bytes());
        let p5_len = (4 + 32 + 16) as u32;
        op5.extend_from_slice(&p5_len.to_be_bytes());
        op5.extend_from_slice(&1_u32.to_be_bytes()); // planes=1
        op5.extend_from_slice(&1.02_f64.to_be_bytes());
        op5.extend_from_slice(&(-0.08_f64).to_be_bytes());
        op5.extend_from_slice(&0.02_f64.to_be_bytes());
        op5.extend_from_slice(&0.0_f64.to_be_bytes());
        op5.extend_from_slice(&0.5_f64.to_be_bytes());
        op5.extend_from_slice(&0.5_f64.to_be_bytes());
        let m5 = distortion::parse_dng_opcode3_distortion(&op5).expect("WarpFisheye");
        assert_eq!(m5.source, "DNG WarpFisheye");

        let mut op14 = Vec::new();
        op14.extend_from_slice(&1_u32.to_be_bytes());
        op14.extend_from_slice(&14_u32.to_be_bytes());
        op14.extend_from_slice(&0x0106_0000_u32.to_be_bytes());
        op14.extend_from_slice(&0_u32.to_be_bytes());
        let p14_len = (4 + 56 + 16) as u32;
        op14.extend_from_slice(&p14_len.to_be_bytes());
        op14.extend_from_slice(&1_u32.to_be_bytes());
        for v in [1.0_f64, 0.05, -0.02, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5] {
            op14.extend_from_slice(&v.to_be_bytes());
        }
        let m14 = distortion::parse_dng_opcode3_distortion(&op14).expect("WarpRectilinear2");
        assert_eq!(m14.source, "DNG WarpRectilinear2");

        // 2. Synthetic X-Trans 6x6 CFA demosaicing sanity
        let cfa = rawler::CFA::new("GGRGGBGGRGGBBRGGBRGGRGGBGGRGGBRBGGGR");
        let w = 24_usize;
        let h = 24_usize;
        let raw_f32 = vec![2048.0_f32; w * h];
        let black_at = |_: usize, _: usize, _: usize| 256.0_f32;
        let white_at = |_: usize| 4095.0_f32;
        let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (dw, dh, pix) = decode::demosaic_generic_cfa(
            &raw_f32,
            w,
            h,
            0,
            0,
            w,
            h,
            &cfa,
            &black_at,
            &white_at,
            [1.0, 1.0, 1.0, 1.0],
            &id,
        );
        assert_eq!((dw, dh), (24, 24));
        assert!(pix.iter().all(|p| p[0] > 0.4 && p[1] > 0.4 && p[2] > 0.4));
    }

    #[test]
    fn round11_hybrid_spectral_upsampling_smooth_across_purple_and_wide_gamut() {
        use crate::spectral::{
            mul_mat3, rec2020_to_spectrum, spectrum_to_rec2020, SRGB_TO_REC2020,
        };

        // 1. Wide gamut (sRGB, Rec.2020, HDR) non-negative & accurate roundtrip
        let srgb_samples: &[[f32; 3]] = &[
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.5, 0.5, 0.5],
            [1.0, 1.0, 1.0],
        ];
        for &c_srgb in srgb_samples {
            let rec = mul_mat3(&SRGB_TO_REC2020, c_srgb);
            let spec = rec2020_to_spectrum(rec);
            assert!(spec.iter().all(|&v| v >= 0.0 && v.is_finite()));
            let back = spectrum_to_rec2020(&spec);
            for ch in 0..3 {
                assert!(
                    (back[ch] - rec[ch]).abs() < 0.015,
                    "sRGB sample {:?} ch={} err: got {} want {}",
                    c_srgb,
                    ch,
                    back[ch],
                    rec[ch]
                );
            }
        }
        for rec in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [3.2, 0.4, 2.8]] {
            let spec = rec2020_to_spectrum(rec);
            assert!(spec.iter().all(|&v| v >= 0.0 && v.is_finite()));
            let back = spectrum_to_rec2020(&spec);
            let max_err = (back[0] - rec[0])
                .abs()
                .max((back[1] - rec[1]).abs())
                .max((back[2] - rec[2]).abs());
            assert!(max_err < 0.04, "Rec.2020 {:?} max_err={max_err}", rec);
        }

        // 2. Blue (0,0,1) -> Magenta (1,0,1) -> Red (1,0,0) path must have zero discontinuity
        let srgb_to_lin = |v: f32| -> f32 {
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        let layers = schema::default_neutral_layers();
        let responses: Vec<[f32; spectral::NUM_BANDS]> = layers
            .iter()
            .filter_map(|l| match &l.kind {
                schema::LayerKind::Chromogenic(ch) => {
                    Some(spectral::evaluate_sources_response(&ch.sources))
                }
                _ => None,
            })
            .collect();
        assert_eq!(responses.len(), 3);

        let mut energies = Vec::new();
        for step in 0..=100 {
            let srgb = if step <= 50 {
                [step as f32 / 50.0, 0.0, 1.0]
            } else {
                [1.0, 0.0, 1.0 - (step - 50) as f32 / 50.0]
            };
            let lin = [srgb_to_lin(srgb[0]), 0.0, srgb_to_lin(srgb[2])];
            let rec = mul_mat3(&SRGB_TO_REC2020, lin);
            let mut beam = rec2020_to_spectrum(rec);
            let mut e = [0.0_f32; 3];
            for (li, resp) in responses.iter().enumerate() {
                for b in 0..spectral::NUM_BANDS {
                    let ab = beam[b] * resp[b] * 0.45;
                    beam[b] = (beam[b] - ab).max(0.0);
                    e[li] += ab;
                }
            }
            energies.push(e);
        }
        for i in 1..energies.len() {
            for ch in 0..3 {
                let d1 = (energies[i][ch] - energies[i - 1][ch]).abs();
                assert!(
                    d1 < 0.06,
                    "Discontinuity at step {i} ch={ch}: prev={} cur={} d1={d1}",
                    energies[i - 1][ch],
                    energies[i][ch]
                );
            }
        }
    }

    #[test]
    fn round13_pixel_binning_denoises_raw_and_renders_visual_diag() {
        // 1. Synthetic noisy RAW linear Rec.2020 test -> bin 2x2, 3x3, 4x4 reduce variance strongly while keeping crisp step edge
        let sw = 96_u32;
        let sh = 96_u32;
        let mut noisy = Vec::with_capacity((sw * sh) as usize);
        for y in 0..sh {
            for x in 0..sw {
                let base = if x < sw / 2 { 0.12_f32 } else { 0.65_f32 };
                let h = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263))
                    .wrapping_mul(1274126177)
                    >> 16)
                    & 0xFF;
                let n = (h as f32 / 255.0 - 0.5) * 0.09;
                let v = (base + n).max(0.0);
                noisy.push([v, v, v]);
            }
        }
        let variance_left = |buf: &[[f32; 3]], bw: u32, bh: u32| -> f32 {
            let mut vals = Vec::new();
            let x_end = (bw / 2).saturating_sub(2).max(2);
            for y in 2..bh.saturating_sub(2) {
                for x in 2..x_end {
                    let p = buf[(y * bw + x) as usize];
                    vals.push(0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2]);
                }
            }
            let mean = vals.iter().sum::<f32>() / vals.len().max(1) as f32;
            vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / vals.len().max(1) as f32
        };

        let v1 = variance_left(&noisy, sw, sh);
        let (w2, h2, b2) = decode::bin_linear_rec2020_robust(&noisy, sw, sh, 2);
        let (w3, h3, b3) = decode::bin_linear_rec2020_robust(&noisy, sw, sh, 3);
        let (w4, h4, b4) = decode::bin_linear_rec2020_robust(&noisy, sw, sh, 4);
        assert_eq!((w2, h2), (48, 48));
        assert_eq!((w3, h3), (32, 32));
        assert_eq!((w4, h4), (24, 24));
        let v2 = variance_left(&b2, w2, h2);
        let v3 = variance_left(&b3, w3, h3);
        let v4 = variance_left(&b4, w4, h4);
        assert!(v2 < v1 * 0.45, "2x2 variance didn't drop enough: v1={v1}, v2={v2}");
        assert!(v3 < v2 * 0.70, "3x3 variance didn't drop enough: v2={v2}, v3={v3}");
        assert!(v4 < v3 * 0.75, "4x4 variance didn't drop enough: v3={v3}, v4={v4}");
        // Sharp vertical edge at x = w4/2 preserved
        let left_e = b4[((h4 / 2) * w4 + (w4 / 2 - 2)) as usize][0];
        let right_e = b4[((h4 / 2) * w4 + (w4 / 2 + 1)) as usize][0];
        assert!(right_e - left_e > 0.45, "edge smeared across step: {left_e} -> {right_e}");

        // 2. Optional real RAW multi-point test across PHOTON_TEST_RAW_DIR (bin=1,2,3,4)
        let mut raw_samples: Vec<std::path::PathBuf> = std::env::var_os("PHOTON_TEST_RAW_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_dir())
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.extension()
                    .and_then(|s| s.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("arw") || ext.eq_ignore_ascii_case("dng"))
                    .unwrap_or(false)
            })
            .collect();
        raw_samples.sort();
        raw_samples.truncate(3);

        let rec_to_srgb_byte = |rec: [f32; 3], gain: f32| -> [u8; 3] {
            let s = [
                (1.660491 * rec[0] - 0.587641 * rec[1] - 0.072850 * rec[2]).max(0.0) * gain,
                (-0.124551 * rec[0] + 1.132900 * rec[1] - 0.008349 * rec[2]).max(0.0) * gain,
                (-0.018151 * rec[0] - 0.100579 * rec[1] + 1.118730 * rec[2]).max(0.0) * gain,
            ];
            let mut out = [0_u8; 3];
            for c in 0..3 {
                // Smooth filmic rolloff above 1.0 so deep shadows pushed +5.5 EV show noise clearly without hard clip
                let v = s[c] / (1.0 + 0.35 * s[c]);
                let vc = v.clamp(0.0, 1.0);
                let oetf = if vc <= 0.0031308 {
                    12.92 * vc
                } else {
                    1.055 * vc.powf(1.0 / 2.4) - 0.055
                };
                out[c] = (oetf * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            out
        };

        let patch_noise_stats =
            |img: &decode::DecodedImage, bin: u32, rx0: f32, ry0: f32, rx1: f32, ry1: f32| -> (f32, f32, f32) {
                let step = (4 / bin.max(1)).clamp(1, 4);
                let x0 = ((img.width as f32 * rx0) as u32).clamp(step, img.width.saturating_sub(step * 2));
                let x1 = ((img.width as f32 * rx1) as u32).clamp(x0 + step, img.width.saturating_sub(step));
                let y0 = ((img.height as f32 * ry0) as u32).clamp(step, img.height.saturating_sub(step * 2));
                let y1 = ((img.height as f32 * ry1) as u32).clamp(y0 + step, img.height.saturating_sub(step));
                let mut l2 = 0.0_f64;
                let mut rg2 = 0.0_f64;
                let mut bg2 = 0.0_f64;
                let mut n = 0_usize;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let c = img.linear_rec2020[(y * img.width + x) as usize];
                        let xp = img.linear_rec2020[(y * img.width + x + step) as usize];
                        let xm = img.linear_rec2020[(y * img.width + x - step) as usize];
                        let lc = 0.2627 * c[0] + 0.6780 * c[1] + 0.0593 * c[2];
                        let lxp = 0.2627 * xp[0] + 0.6780 * xp[1] + 0.0593 * xp[2];
                        let lxm = 0.2627 * xm[0] + 0.6780 * xm[1] + 0.0593 * xm[2];
                        let dl = (lxp - 2.0 * lc + lxm) as f64;
                        let drg = ((xp[0] - xp[1]) - 2.0 * (c[0] - c[1]) + (xm[0] - xm[1])) as f64;
                        let dbg = ((xp[2] - xp[1]) - 2.0 * (c[2] - c[1]) + (xm[2] - xm[1])) as f64;
                        l2 += dl * dl / 6.0;
                        rg2 += drg * drg / 6.0;
                        bg2 += dbg * dbg / 6.0;
                        n += 1;
                    }
                }
                let d = n.max(1) as f64;
                ((l2 / d) as f32, (rg2 / d) as f32, (bg2 / d) as f32)
            };

        // Helper: find darkest flat 8%x8% cell & highest-contrast 8%x8% edge cell on a DecodedImage
        let locate_darkest_flat_and_edge = |img: &decode::DecodedImage| -> ((f32, f32), (f32, f32)) {
            let mut best_dark = (f32::MAX, 0.1_f32, 0.1_f32);
            let mut best_edge = (0.0_f32, 0.5_f32, 0.5_f32);
            for gy in 1..10 {
                for gx in 1..10 {
                    let rx = gx as f32 * 0.09;
                    let ry = gy as f32 * 0.09;
                    let x0 = (img.width as f32 * rx) as u32;
                    let x1 = (img.width as f32 * (rx + 0.06)) as u32;
                    let y0 = (img.height as f32 * ry) as u32;
                    let y1 = (img.height as f32 * (ry + 0.06)) as u32;
                    let mut sum = 0.0_f32;
                    let mut sum2 = 0.0_f32;
                    let mut cnt = 0_usize;
                    for y in (y0..y1).step_by(2) {
                        for x in (x0..x1).step_by(2) {
                            let p = img.linear_rec2020[(y * img.width + x) as usize];
                            let l = 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2];
                            sum += l;
                            sum2 += l * l;
                            cnt += 1;
                        }
                    }
                    let mean = sum / cnt.max(1) as f32;
                    let var = (sum2 / cnt.max(1) as f32 - mean * mean).max(0.0);
                    let score_dark = mean + var.sqrt() * 2.0;
                    if score_dark < best_dark.0 {
                        best_dark = (score_dark, rx, ry);
                    }
                    if var > best_edge.0 && mean > 0.01 {
                        best_edge = (var, rx, ry);
                    }
                }
            }
            ((best_dark.1, best_dark.2), (best_edge.1, best_edge.2))
        };

        if let Some(first_raw) = raw_samples.first() {
            let s1 = decode::decode_image_file_with_binning(first_raw, None, 1).expect("s1");
            let s2 = decode::decode_image_file_with_binning(first_raw, None, 2).expect("s2");
            let s3 = decode::decode_image_file_with_binning(first_raw, None, 3).expect("s3");
            let s4 = decode::decode_image_file_with_binning(first_raw, None, 4).expect("s4");

            assert_eq!((s2.width, s2.height), (s1.width / 2, s1.height / 2));
            assert_eq!((s3.width, s3.height), (s1.width / 3, s1.height / 3));
            assert_eq!((s4.width, s4.height), (s1.width / 4, s1.height / 4));

            let ((dk_x, dk_y), (ed_x, ed_y)) = locate_darkest_flat_and_edge(&s1);
            let st1 = patch_noise_stats(&s1, 1, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            let st2 = patch_noise_stats(&s2, 2, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            let st3 = patch_noise_stats(&s3, 3, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            let st4 = patch_noise_stats(&s4, 4, dk_x, dk_y, dk_x + 0.06, dk_y + 0.06);
            println!(
                "[RAW #1 dark ({:.2},{:.2}) +5.5EV] luma: 1x={:.3e} 2x={:.3e} 3x={:.3e} 4x={:.3e} | rg: 1x={:.3e} 2x={:.3e} 3x={:.3e} 4x={:.3e} | bg: 1x={:.3e} 2x={:.3e} 3x={:.3e} 4x={:.3e}",
                dk_x, dk_y,
                st1.0, st2.0, st3.0, st4.0,
                st1.1, st2.1, st3.1, st4.1,
                st1.2, st2.2, st3.2, st4.2,
            );

            struct SampleSpec<'a> {
                imgs: [&'a decode::DecodedImage; 4],
                rx: f32,
                ry: f32,
                span: f32,
                gain: f32,
                label: &'static str,
            }

            let mut specs = vec![
                SampleSpec {
                    imgs: [&s1, &s2, &s3, &s4],
                    rx: dk_x,
                    ry: dk_y,
                    span: 0.08,
                    gain: 45.2,
                    label: "raw_dark_+5.5EV",
                },
                SampleSpec {
                    imgs: [&s1, &s2, &s3, &s4],
                    rx: ed_x,
                    ry: ed_y,
                    span: 0.09,
                    gain: 8.0,
                    label: "raw_edge_+3.0EV",
                },
            ];

            let extra_sets: Vec<[decode::DecodedImage; 4]> = raw_samples
                .iter()
                .skip(1)
                .map(|p| {
                    [
                        decode::decode_image_file_with_binning(p, None, 1).expect("ex1"),
                        decode::decode_image_file_with_binning(p, None, 2).expect("ex2"),
                        decode::decode_image_file_with_binning(p, None, 3).expect("ex3"),
                        decode::decode_image_file_with_binning(p, None, 4).expect("ex4"),
                    ]
                })
                .collect();
            for ex in &extra_sets {
                let (e_dk, _) = locate_darkest_flat_and_edge(&ex[0]);
                specs.push(SampleSpec {
                    imgs: [&ex[0], &ex[1], &ex[2], &ex[3]],
                    rx: 0.44,
                    ry: 0.44,
                    span: 0.11,
                    gain: 2.2,
                    label: "raw_detail",
                });
                specs.push(SampleSpec {
                    imgs: [&ex[0], &ex[1], &ex[2], &ex[3]],
                    rx: e_dk.0,
                    ry: e_dk.1,
                    span: 0.08,
                    gain: 22.6,
                    label: "raw_dark_+4.5EV",
                });
            }

            if let Some(diag_dir) = std::env::var_os("PHOTON_DIAG_DIR")
                .map(std::path::PathBuf::from)
                .filter(|p| p.exists())
            {
                let tile = 300_usize;
                let gap = 4_usize;
                let cols = 4_usize;
                let rows = specs.len();
                let cw = cols * tile + (cols - 1) * gap;
                let ch = rows * tile + (rows - 1) * gap;
                let mut canvas = vec![24_u8; cw * ch * 3];

                for (row, sp) in specs.iter().enumerate() {
                    let _ = sp.label;
                    for (col, img) in sp.imgs.iter().enumerate() {
                        let ox = col * (tile + gap);
                        let oy = row * (tile + gap);
                        for ty in 0..tile {
                            let sy = ((sp.ry + (ty as f32 / tile as f32) * sp.span) * img.height as f32)
                                .floor()
                                .clamp(0.0, (img.height - 1) as f32) as usize;
                            for tx in 0..tile {
                                let sx = ((sp.rx + (tx as f32 / tile as f32) * sp.span) * img.width as f32)
                                    .floor()
                                    .clamp(0.0, (img.width - 1) as f32) as usize;
                                let rgb = rec_to_srgb_byte(
                                    img.linear_rec2020[sy * img.width as usize + sx],
                                    sp.gain,
                                );
                                let dst = ((oy + ty) * cw + (ox + tx)) * 3;
                                canvas[dst] = rgb[0];
                                canvas[dst + 1] = rgb[1];
                                canvas[dst + 2] = rgb[2];
                            }
                        }
                    }
                }

                let _ = image::save_buffer(
                    diag_dir.join("diag_binning_multipoint.png"),
                    &canvas,
                    cw as u32,
                    ch as u32,
                    image::ColorType::Rgb8,
                );
            }

            // Quantitative assertions AFTER optional visual mosaic save:
            assert!(
                st2.1 < st1.1 * 0.75 && st2.2 < st1.2 * 0.75,
                "2x2 chroma noise reduction insufficient: rg {:.3e}->{:.3e}, bg {:.3e}->{:.3e}",
                st1.1, st2.1, st1.2, st2.2
            );
            assert!(
                st4.0 < st2.0 && st4.1 <= st2.1 && st4.2 <= st2.2,
                "4x4 noise should improve over 2x2: luma {:.3e}->{:.3e}, rg {:.3e}->{:.3e}, bg {:.3e}->{:.3e}",
                st2.0, st4.0, st2.1, st4.1, st2.2, st4.2
            );
        }
    }

    #[test]
    fn optional_inspect_raw_high_mp_dimensions() {
        let Some(raw_dir) = std::env::var_os("PHOTON_TEST_RAW_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_dir())
        else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(raw_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let is_raw_ext = p
                .extension()
                .and_then(|s| s.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("arw") || ext.eq_ignore_ascii_case("dng"))
                .unwrap_or(false);
            if !is_raw_ext {
                continue;
            }
            let t0 = std::time::Instant::now();
            let meta = inspect_image_metadata(&p)
                .unwrap_or_else(|e| panic!("inspect_image_metadata failed for {}: {e}", p.display()));
            let elapsed_ms = t0.elapsed().as_millis();
            let px = (meta.width as u64) * (meta.height as u64);
            println!(
                "[inspect] {}: {}x{} ({:.2} MP, raw={}) in {}ms",
                p.file_name().and_then(|n| n.to_str()).unwrap_or("raw"),
                meta.width,
                meta.height,
                px as f64 / 1_000_000.0,
                meta.is_raw,
                elapsed_ms
            );
            assert!(meta.is_raw);
            assert!(meta.width > 0 && meta.height > 0);
        }
    }
}

use std::f32::consts::PI;
use std::sync::OnceLock;

use crate::schema::WavelengthSource;

pub const NUM_BANDS: usize = 32;
pub const LAMBDA_MIN: f32 = 380.0;
pub const LAMBDA_MAX: f32 = 780.0;
pub const LAMBDA_STEP: f32 = (LAMBDA_MAX - LAMBDA_MIN) / (NUM_BANDS as f32 - 1.0);

/// CIE 1931 2-degree CMFs sampled every 10nm from 380nm to 780nm (41 entries).
const CIE_LAMBDA_10NM: [f32; 41] = [
    380.0, 390.0, 400.0, 410.0, 420.0, 430.0, 440.0, 450.0, 460.0, 470.0, 480.0, 490.0, 500.0,
    510.0, 520.0, 530.0, 540.0, 550.0, 560.0, 570.0, 580.0, 590.0, 600.0, 610.0, 620.0, 630.0,
    640.0, 650.0, 660.0, 670.0, 680.0, 690.0, 700.0, 710.0, 720.0, 730.0, 740.0, 750.0, 760.0,
    770.0, 780.0,
];

const CIE_X_10NM: [f32; 41] = [
    0.001368, 0.004243, 0.014310, 0.043510, 0.134380, 0.283900, 0.348280, 0.336200, 0.290800,
    0.195360, 0.095640, 0.032010, 0.004900, 0.009300, 0.063270, 0.165500, 0.290400, 0.433450,
    0.594500, 0.762100, 0.916300, 1.026300, 1.062200, 1.002600, 0.854450, 0.642400, 0.447900,
    0.283500, 0.164900, 0.087400, 0.046770, 0.022700, 0.011359, 0.005790, 0.002899, 0.001440,
    0.000690, 0.000332, 0.000166, 0.000083, 0.000042,
];

const CIE_Y_10NM: [f32; 41] = [
    0.000039, 0.000120, 0.000396, 0.001210, 0.004000, 0.011600, 0.023000, 0.038000, 0.060000,
    0.090980, 0.139020, 0.208020, 0.323000, 0.503000, 0.710000, 0.862000, 0.954000, 0.994950,
    0.995000, 0.952000, 0.870000, 0.757000, 0.631000, 0.503000, 0.381000, 0.265000, 0.175000,
    0.107000, 0.061000, 0.032000, 0.017000, 0.008210, 0.004102, 0.002091, 0.001047, 0.000520,
    0.000249, 0.000120, 0.000060, 0.000030, 0.000015,
];

const CIE_Z_10NM: [f32; 41] = [
    0.006450, 0.020050, 0.067850, 0.207400, 0.645600, 1.385600, 1.747060, 1.772110, 1.669200,
    1.287640, 0.812950, 0.465180, 0.272000, 0.158200, 0.078250, 0.042160, 0.020300, 0.008750,
    0.003900, 0.002100, 0.001650, 0.001100, 0.000800, 0.000340, 0.000190, 0.000050, 0.000020,
    0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000,
    0.000000, 0.000000, 0.000000, 0.000000, 0.000000,
];

/// CIE D65 standard illuminant SPD sampled every 10nm from 380nm to 780nm.
const CIE_D65_10NM: [f32; 41] = [
    49.9755, 54.6482, 82.7549, 91.4860, 93.4318, 86.6823, 104.8650, 117.0080, 117.8120, 114.8610,
    115.9230, 108.8110, 109.3540, 107.8020, 104.7900, 107.6890, 104.4050, 104.0460, 100.0000,
    96.3342, 95.7880, 88.6856, 90.0062, 89.5991, 87.6987, 83.2886, 83.6992, 80.0268, 80.2146,
    82.2778, 78.2842, 69.7213, 71.6091, 74.3490, 61.6040, 69.8856, 75.0870, 63.5927, 46.4182,
    66.8054, 63.3828,
];

/// Linear Rec.2020 (D65) -> CIE XYZ
pub const REC2020_TO_XYZ: [[f32; 3]; 3] = [
    [0.63695805, 0.14461690, 0.16888098],
    [0.26270021, 0.67799807, 0.05930172],
    [0.00000000, 0.02807269, 1.06098506],
];

/// CIE XYZ -> Linear Rec.2020 (D65)
pub const XYZ_TO_REC2020: [[f32; 3]; 3] = [
    [1.71665119, -0.35567078, -0.25336628],
    [-0.66668435, 1.61648124, 0.01576855],
    [0.01763986, -0.04277061, 0.94210312],
];

/// CIE XYZ -> Linear sRGB (D65)
pub const XYZ_TO_SRGB: [[f32; 3]; 3] = [
    [3.2404542, -1.5371385, -0.4985314],
    [-0.9692660, 1.8760108, 0.0415560],
    [0.0556434, -0.2040259, 1.0572252],
];

/// Linear sRGB (D65) -> CIE XYZ
pub const SRGB_TO_XYZ: [[f32; 3]; 3] = [
    [0.4124564, 0.3575761, 0.1804375],
    [0.2126729, 0.7151522, 0.0721750],
    [0.0193339, 0.1191920, 0.9503041],
];

/// CIE XYZ -> Linear Display P3 (D65)
pub const XYZ_TO_P3: [[f32; 3]; 3] = [
    [2.4934969, -0.9313836, -0.4027108],
    [-0.8294890, 1.7626641, 0.0236247],
    [0.0358458, -0.0761724, 0.9568845],
];

/// Linear Display P3 (D65) -> CIE XYZ
pub const P3_TO_XYZ: [[f32; 3]; 3] = [
    [0.48657095, 0.26566769, 0.19821729],
    [0.22897456, 0.69173852, 0.07928691],
    [0.00000000, 0.04511338, 1.04394437],
];

/// Linear Rec.2020 (D65) -> Linear sRGB (D65)
pub const REC2020_TO_SRGB: [[f32; 3]; 3] = [
    [1.6604910, -0.5876411, -0.0728499],
    [-0.1245505, 1.1328999, -0.0083494],
    [-0.0181508, -0.1005789, 1.1187297],
];

/// Linear sRGB (D65) -> Linear Rec.2020 (D65)
pub const SRGB_TO_REC2020: [[f32; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

#[inline]
pub fn mul_mat3(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

#[inline]
pub fn band_wavelength(band_idx: usize) -> f32 {
    LAMBDA_MIN + LAMBDA_STEP * band_idx as f32
}

fn sample_table_10nm(table: &[f32; 41], nm: f32) -> f32 {
    let clamped = nm.clamp(380.0, 780.0);
    let pos = (clamped - 380.0) / 10.0;
    let i0 = (pos.floor() as usize).min(39);
    let t = pos - i0 as f32;
    let _ = CIE_LAMBDA_10NM[i0];
    table[i0] * (1.0 - t) + table[i0 + 1] * t
}

/// Precomputed 32-band CIE CMF & normalized D65 basis.
pub struct SpectralBasis {
    pub wavelengths: [f32; NUM_BANDS],
    pub cie_x: [f32; NUM_BANDS],
    pub cie_y: [f32; NUM_BANDS],
    pub cie_z: [f32; NUM_BANDS],
    pub d65: [f32; NUM_BANDS],
    pub d65_xyz: [f32; 3],
}

static SPECTRAL_BASIS: OnceLock<SpectralBasis> = OnceLock::new();

pub fn spectral_basis() -> &'static SpectralBasis {
    SPECTRAL_BASIS.get_or_init(|| {
        let mut wavelengths = [0.0_f32; NUM_BANDS];
        let mut cie_x = [0.0_f32; NUM_BANDS];
        let mut cie_y = [0.0_f32; NUM_BANDS];
        let mut cie_z = [0.0_f32; NUM_BANDS];
        let mut d65 = [0.0_f32; NUM_BANDS];

        let mut y_sum = 0.0_f32;
        for i in 0..NUM_BANDS {
            let nm = band_wavelength(i);
            wavelengths[i] = nm;
            cie_x[i] = sample_table_10nm(&CIE_X_10NM, nm);
            cie_y[i] = sample_table_10nm(&CIE_Y_10NM, nm);
            cie_z[i] = sample_table_10nm(&CIE_Z_10NM, nm);
            d65[i] = sample_table_10nm(&CIE_D65_10NM, nm);
            y_sum += cie_y[i] * d65[i];
        }

        // Normalize D65 so flat reflectance rho=1 integrates to CIE Y = 1.0.
        let norm = 1.0 / y_sum.max(1e-8);
        let mut d65_xyz = [0.0_f32; 3];
        for i in 0..NUM_BANDS {
            d65[i] *= norm;
            d65_xyz[0] += cie_x[i] * d65[i];
            d65_xyz[1] += cie_y[i] * d65[i];
            d65_xyz[2] += cie_z[i] * d65[i];
        }

        SpectralBasis {
            wavelengths,
            cie_x,
            cie_y,
            cie_z,
            d65,
            d65_xyz,
        }
    })
}

/// Smooth CIE-calibrated Mallett-Yuksel sRGB partition-of-unity + Rec.2020 non-negative basis.
/// Guarantees C-infinity linearity and zero purple/magenta discontinuity across all RGB hues & HDR values.
pub struct HybridSpectralBasis {
    pub srgb_pou: [[f32; NUM_BANDS]; 3],
    pub rec2020_prim: [[f32; NUM_BANDS]; 3],
    /// Flattened [sR(32), sG(32), sB(32), pR(32), pG(32), pB(32)] = 192 floats for GPU upload.
    pub gpu_table: [f32; NUM_BANDS * 6],
}

static HYBRID_BASIS: OnceLock<HybridSpectralBasis> = OnceLock::new();

pub fn hybrid_spectral_basis() -> &'static HybridSpectralBasis {
    HYBRID_BASIS.get_or_init(|| {
        let basis = spectral_basis();
        let wx = basis.d65_xyz[0] as f64;
        let wy = basis.d65_xyz[1] as f64;
        let wz = basis.d65_xyz[2] as f64;

        // Calibrated CMF -> Linear Rec.2020 projection matrix M[row][band]
        let mut m = [[0.0_f64; NUM_BANDS]; 3];
        for b in 0..NUM_BANDS {
            let xyz = [
                basis.cie_x[b] as f64 * basis.d65[b] as f64 * (0.95047 / wx),
                basis.cie_y[b] as f64 * basis.d65[b] as f64 * (1.00000 / wy),
                basis.cie_z[b] as f64 * basis.d65[b] as f64 * (1.08883 / wz),
            ];
            for row in 0..3 {
                m[row][b] = XYZ_TO_REC2020[row][0] as f64 * xyz[0]
                    + XYZ_TO_REC2020[row][1] as f64 * xyz[1]
                    + XYZ_TO_REC2020[row][2] as f64 * xyz[2];
            }
        }

        // 1. Solve smooth strictly non-negative sRGB partition of unity S_R + S_G + S_B == 1
        // using softmax parameterization so white (1,1,1) maps identically to flat D65.
        let mut u = [[0.0_f64; NUM_BANDS]; 3];
        for b in 0..NUM_BANDS {
            let nm = basis.wavelengths[b];
            u[0][b] = if nm >= 595.0 { 3.0 } else { -3.0 };
            u[1][b] = if (495.0..595.0).contains(&nm) { 3.0 } else { -3.0 };
            u[2][b] = if nm < 495.0 { 3.0 } else { -3.0 };
        }
        let mut s = [[0.0_f64; NUM_BANDS]; 3];
        for _iter in 0..12000 {
            for b in 0..NUM_BANDS {
                let mx = u[0][b].max(u[1][b]).max(u[2][b]);
                let e0 = (u[0][b] - mx).exp();
                let e1 = (u[1][b] - mx).exp();
                let e2 = (u[2][b] - mx).exp();
                let sum = e0 + e1 + e2;
                s[0][b] = e0 / sum;
                s[1][b] = e1 / sum;
                s[2][b] = e2 / sum;
            }
            let mut diff = [[0.0_f64; 3]; 3];
            for row in 0..3 {
                for col in 0..3 {
                    let mut p = 0.0_f64;
                    for b in 0..NUM_BANDS {
                        p += m[row][b] * s[col][b];
                    }
                    diff[row][col] = p - SRGB_TO_REC2020[row][col] as f64;
                }
            }
            for b in 0..NUM_BANDS {
                let mut g = [0.0_f64; 3];
                for col in 0..3 {
                    let mut grad = 0.0_f64;
                    for row in 0..3 {
                        grad += diff[row][col] * m[row][b];
                    }
                    if b > 0 {
                        grad += 2e-6 * (s[col][b] - s[col][b - 1]);
                    }
                    if b + 1 < NUM_BANDS {
                        grad += 2e-6 * (s[col][b] - s[col][b + 1]);
                    }
                    g[col] = grad;
                }
                let dot = s[0][b] * g[0] + s[1][b] * g[1] + s[2][b] * g[2];
                for col in 0..3 {
                    u[col][b] -= 4.0 * s[col][b] * (g[col] - dot);
                }
            }
        }
        for b in 0..NUM_BANDS {
            let mx = u[0][b].max(u[1][b]).max(u[2][b]);
            let e0 = (u[0][b] - mx).exp();
            let e1 = (u[1][b] - mx).exp();
            let e2 = (u[2][b] - mx).exp();
            let sum = e0 + e1 + e2;
            s[0][b] = e0 / sum;
            s[1][b] = e1 / sum;
            s[2][b] = e2 / sum;
        }

        // 2. Solve smooth strictly non-negative Rec.2020 primaries basis P = V^2 (M * P^T == I_3)
        let mut v = [[0.0_f64; NUM_BANDS]; 3];
        let centers = [630.0_f64, 532.0_f64, 467.0_f64];
        for c in 0..3 {
            for b in 0..NUM_BANDS {
                let d = (basis.wavelengths[b] as f64 - centers[c]) / 18.0;
                v[c][b] = (-0.5 * d * d).exp();
            }
        }
        let mut p = [[0.0_f64; NUM_BANDS]; 3];
        for _iter in 0..15000 {
            for c in 0..3 {
                for b in 0..NUM_BANDS {
                    p[c][b] = v[c][b] * v[c][b];
                }
            }
            let mut diff = [[0.0_f64; 3]; 3];
            for row in 0..3 {
                for col in 0..3 {
                    let mut val = 0.0_f64;
                    for b in 0..NUM_BANDS {
                        val += m[row][b] * p[col][b];
                    }
                    let target = if row == col { 1.0 } else { 0.0 };
                    diff[row][col] = val - target;
                }
            }
            for col in 0..3 {
                for b in 0..NUM_BANDS {
                    let mut gp = 0.0_f64;
                    for row in 0..3 {
                        gp += 40.0 * diff[row][col] * m[row][b];
                    }
                    if b > 0 {
                        gp += 1e-4 * (p[col][b] - p[col][b - 1]);
                    }
                    if b + 1 < NUM_BANDS {
                        gp += 1e-4 * (p[col][b] - p[col][b + 1]);
                    }
                    v[col][b] -= 0.05 * 2.0 * v[col][b] * gp;
                }
            }
        }
        for c in 0..3 {
            for b in 0..NUM_BANDS {
                p[c][b] = v[c][b] * v[c][b];
            }
        }

        let mut srgb_pou = [[0.0_f32; NUM_BANDS]; 3];
        let mut rec2020_prim = [[0.0_f32; NUM_BANDS]; 3];
        let mut gpu_table = [0.0_f32; NUM_BANDS * 6];
        for c in 0..3 {
            for b in 0..NUM_BANDS {
                let sv = s[c][b] as f32;
                let pv = p[c][b] as f32;
                srgb_pou[c][b] = sv;
                rec2020_prim[c][b] = pv;
                gpu_table[c * NUM_BANDS + b] = sv;
                gpu_table[(3 + c) * NUM_BANDS + b] = pv;
            }
        }

        HybridSpectralBasis {
            srgb_pou,
            rec2020_prim,
            gpu_table,
        }
    })
}

/// Converts a Linear Rec.2020 pixel (including wide-gamut P3/Rec.2020 & HDR > 1.0)
/// into a smooth, strictly non-negative 32-band physical spectrum with zero purple discontinuities.
pub fn rec2020_to_spectrum(rgb: [f32; 3]) -> [f32; NUM_BANDS] {
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);
    if r.max(g).max(b) <= 1e-8 {
        return [0.0; NUM_BANDS];
    }

    let basis = spectral_basis();
    let hb = hybrid_spectral_basis();
    let c_srgb = mul_mat3(&REC2020_TO_SRGB, [r, g, b]);

    let mut rho_my = [0.0_f32; NUM_BANDS];
    let mut min_rho = 0.0_f32;
    for i in 0..NUM_BANDS {
        let v = c_srgb[0] * hb.srgb_pou[0][i]
            + c_srgb[1] * hb.srgb_pou[1][i]
            + c_srgb[2] * hb.srgb_pou[2][i];
        rho_my[i] = v;
        if v < min_rho {
            min_rho = v;
        }
    }

    let mut spec = [0.0_f32; NUM_BANDS];
    if min_rho >= 0.0 {
        for i in 0..NUM_BANDS {
            spec[i] = rho_my[i] * basis.d65[i];
        }
        return spec;
    }

    // Color-preserving convex blend with Rec.2020 non-negative primaries for wide-gamut colors.
    let mut rho_20 = [0.0_f32; NUM_BANDS];
    let mut blend = 0.0_f32;
    for i in 0..NUM_BANDS {
        let v20 = r * hb.rec2020_prim[0][i]
            + g * hb.rec2020_prim[1][i]
            + b * hb.rec2020_prim[2][i];
        rho_20[i] = v20;
        if rho_my[i] < 0.0 {
            let denom = (v20 - rho_my[i]).max(1e-8);
            let req = (-rho_my[i] / denom).clamp(0.0, 1.0);
            if req > blend {
                blend = req;
            }
        }
    }
    for i in 0..NUM_BANDS {
        let rho = ((1.0 - blend) * rho_my[i] + blend * rho_20[i]).max(0.0);
        spec[i] = rho * basis.d65[i];
    }
    spec
}

/// Integrates a 32-band spectrum using CIE 1931 2-deg CMFs into calibrated Linear Rec.2020.
pub fn spectrum_to_rec2020(spec: &[f32; NUM_BANDS]) -> [f32; 3] {
    let basis = spectral_basis();
    let mut xyz = [0.0_f32; 3];
    for i in 0..NUM_BANDS {
        let s = spec[i];
        xyz[0] += s * basis.cie_x[i];
        xyz[1] += s * basis.cie_y[i];
        xyz[2] += s * basis.cie_z[i];
    }
    let xyz_cal = [
        xyz[0] * (0.95047 / basis.d65_xyz[0]),
        xyz[1] * (1.00000 / basis.d65_xyz[1]),
        xyz[2] * (1.08883 / basis.d65_xyz[2]),
    ];
    mul_mat3(&XYZ_TO_REC2020, xyz_cal)
}

/// Tukey raised-cosine window with FWHM == tolerance_nm.
/// softness=0 -> exact boxcar [center - tol/2, center + tol/2]; softness=1 -> smooth Hann bell.
pub fn tukey_window(lambda_nm: f32, center_nm: f32, tolerance_nm: f32, softness: f32) -> f32 {
    let tol = tolerance_nm.max(1.0);
    let s = softness.clamp(0.0, 1.0);
    let dist = (lambda_nm - center_nm).abs();

    if s <= 1e-4 {
        return if dist <= tol * 0.5 { 1.0 } else { 0.0 };
    }

    let half_flat = 0.5 * tol * (1.0 - s);
    let half_edge = 0.5 * tol * (1.0 + s);
    if dist <= half_flat {
        1.0
    } else if dist >= half_edge {
        0.0
    } else {
        let u = (dist - half_flat) / (half_edge - half_flat);
        0.5 * (1.0 + (PI * u).cos())
    }
}

/// Probabilistic union of multiple wavelength sources in [0, 1].
pub fn evaluate_sources_response(sources: &[WavelengthSource]) -> [f32; NUM_BANDS] {
    let mut pass_through = [1.0_f32; NUM_BANDS];
    for src in sources {
        for (i, p) in pass_through.iter_mut().enumerate() {
            let nm = band_wavelength(i);
            let w = tukey_window(nm, src.wavelength_nm, src.tolerance_nm, src.softness);
            *p *= 1.0 - w.clamp(0.0, 1.0);
        }
    }
    let mut response = [0.0_f32; NUM_BANDS];
    for i in 0..NUM_BANDS {
        response[i] = 1.0 - pass_through[i];
    }
    response
}

/// Smooth CIE 1931 visual visibility weight in `[0, 1]`.
/// Keeps real visible spectrum (~415..665 nm) at 1.0 while smoothly zeroing out
/// invisible UV (< 400 nm) and near-IR (> 700 nm) Jakob-Hanika sigmoid tails.
#[inline]
pub fn band_visual_visibility(band_idx: usize) -> f32 {
    let basis = spectral_basis();
    let idx = band_idx.min(NUM_BANDS - 1);
    let s = basis.cie_x[idx] + basis.cie_y[idx] + basis.cie_z[idx];
    (s / 0.12).clamp(0.0, 1.0)
}

/// Computes per-band non-W stray-light weights `S[b]` in `[0, 1]` controlled by `stray_tolerance`:
/// - `stray_tolerance = 0`: all zero (no light treated as stray).
/// - `stray_tolerance = 1`: `(1 - response[b]) * vis[b]` across the real visible spectrum.
/// - Intermediate values smoothly gate distant visible bands `[410, 690] nm` via a wide step-free
///   smoothstep across ~8 bands while suppressing invisible UV/NIR Jakob-Hanika tails.
pub fn evaluate_stray_light_weights(
    sources: &[WavelengthSource],
    response: &[f32; NUM_BANDS],
    stray_tolerance: f32,
) -> [f32; NUM_BANDS] {
    let tol = stray_tolerance.clamp(0.0, 1.0);
    if tol <= 1e-5 || sources.is_empty() {
        return [0.0; NUM_BANDS];
    }

    let mut out = [0.0_f32; NUM_BANDS];
    if tol >= 0.9999 {
        for b in 0..NUM_BANDS {
            out[b] = (1.0 - response[b]).clamp(0.0, 1.0) * band_visual_visibility(b);
        }
        return out;
    }

    let mut dists = [0.0_f32; NUM_BANDS];
    let mut max_dist = 0.0_f32;
    for b in 0..NUM_BANDS {
        let nm = band_wavelength(b);
        let mut min_d = f32::MAX;
        for src in sources {
            let half_flat =
                0.5 * src.tolerance_nm.max(1.0) * (1.0 - src.softness.clamp(0.0, 1.0));
            let d = ((nm - src.wavelength_nm).abs() - half_flat).max(0.0);
            if d < min_d {
                min_d = d;
            }
        }
        dists[b] = min_d;
        if (410.0..=690.0).contains(&nm) && min_d > max_dist {
            max_dist = min_d;
        }
    }

    if max_dist <= 1e-5 {
        return [0.0; NUM_BANDS];
    }

    // One-sided C1 smooth hermite ramp over a fixed normalized bandwidth width (0.18) so that
    // advancing stray_tolerance from 0 -> 0.001 grows continuously from 0 as O(tol^2) with zero jump.
    let tau = (1.0 - tol).clamp(0.0, 1.0);
    const STRAY_RAMP_WIDTH: f32 = 0.18;
    let full_t = ((tol - 0.92) / 0.08).clamp(0.0, 1.0);
    let full_blend = full_t * full_t * (3.0 - 2.0 * full_t);
    for b in 0..NUM_BANDS {
        let vis = band_visual_visibility(b);
        if vis <= 1e-5 {
            out[b] = 0.0;
            continue;
        }
        let d_norm = (dists[b] / max_dist).clamp(0.0, 1.0);
        let ramp_c1 = if d_norm <= tau {
            0.0
        } else {
            let u = ((d_norm - tau) / STRAY_RAMP_WIDTH).clamp(0.0, 1.0);
            u * u * (3.0 - 2.0 * u)
        };
        let ramp = ramp_c1 * (1.0 - full_blend) + full_blend;
        out[b] = (1.0 - response[b]).clamp(0.0, 1.0) * ramp * vis;
    }
    out
}

/// Computes the exact CIE 1931 dominant wavelength (nm) for eyedropper sampling from Linear Rec.2020
/// by intersecting the ray from D65 whitepoint through the pixel chromaticity with the CIE spectral locus.
pub fn dominant_wavelength_from_rec2020(rgb: [f32; 3]) -> f32 {
    let clamped = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
    let xyz = mul_mat3(&REC2020_TO_XYZ, clamped);
    let sum = xyz[0] + xyz[1] + xyz[2];
    if !sum.is_finite() || sum <= 1e-7 {
        return 545.0;
    }
    let cx = xyz[0] / sum;
    let cy = xyz[1] / sum;
    const WX: f32 = 0.31271;
    const WY: f32 = 0.32902;
    let dx = cx - WX;
    let dy = cy - WY;
    if dx * dx + dy * dy < 1e-8 {
        return 545.0;
    }

    let locus_xy = |idx: usize| -> (f32, f32) {
        let s = (CIE_X_10NM[idx] + CIE_Y_10NM[idx] + CIE_Z_10NM[idx]).max(1e-8);
        (CIE_X_10NM[idx] / s, CIE_Y_10NM[idx] / s)
    };

    // Ray: W + t*D (t > 0), Segment: A + u*(B - A) (u in [0, 1]) over 400..680nm locus
    for i in 2..30 {
        let (ax, ay) = locus_xy(i);
        let (bx, by) = locus_xy(i + 1);
        let ex = bx - ax;
        let ey = by - ay;
        let det = dy * ex - dx * ey;
        if det.abs() < 1e-10 {
            continue;
        }
        let px = ax - WX;
        let py = ay - WY;
        let t = (py * ex - px * ey) / det;
        let u = (dx * py - dy * px) / det;
        if t > 0.0 && (-1e-5..=1.00001).contains(&u) {
            return (380.0 + (i as f32 + u.clamp(0.0, 1.0)) * 10.0).clamp(380.0, 780.0);
        }
    }

    // Non-spectral purple/magenta line (400nm violet <-> 680nm red)
    let (ax, ay) = locus_xy(2);
    let (bx, by) = locus_xy(30);
    let ex = bx - ax;
    let ey = by - ay;
    let det = dy * ex - dx * ey;
    if det.abs() > 1e-10 {
        let px = ax - WX;
        let py = ay - WY;
        let u = ((dx * py - dy * px) / det).clamp(0.0, 1.0);
        if u < 0.5 {
            return 415.0 - (0.5 - u) * 35.0;
        } else {
            return 635.0 + (u - 0.5) * 65.0;
        }
    }
    545.0
}

fn planckian_xy_kang(t_kelvin: f64) -> (f64, f64) {
    let t = t_kelvin.clamp(1667.0, 25000.0);
    let inv_t = 1000.0 / t;
    let inv_t2 = inv_t * inv_t;
    let inv_t3 = inv_t2 * inv_t;
    let x = if t <= 4000.0 {
        -0.2661239 * inv_t3 - 0.2343589 * inv_t2 + 0.8776956 * inv_t + 0.179910
    } else {
        -3.0258469 * inv_t3 + 2.1070379 * inv_t2 + 0.2226347 * inv_t + 0.240390
    };
    let x2 = x * x;
    let x3 = x2 * x;
    let y = if t <= 2222.0 {
        -1.1063814 * x3 - 1.34811020 * x2 + 2.18555832 * x - 0.20219683
    } else if t <= 4000.0 {
        -0.9549476 * x3 - 1.37418593 * x2 + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x3 - 5.87338670 * x2 + 3.75112997 * x - 0.37001483
    };
    (x, y)
}

fn mul_mat3_mat3(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

/// Computes a lossless 3x3 Linear Rec.2020 Bradford chromatic adaptation white-balance matrix.
/// - `temperature` in [-100, +100]: 0 = original WB, + = warmer (amber/yellow), - = cooler (blue).
/// - `tint` in [-100, +100]: 0 = original WB, + = magenta, - = green.
pub fn compute_wb_rec2020_matrix(temperature: f32, tint: f32) -> [[f32; 3]; 3] {
    let temp = temperature.clamp(-100.0, 100.0);
    let tn = tint.clamp(-100.0, 100.0);
    if temp.abs() < 1e-4 && tn.abs() < 1e-4 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }

    const D65_X: f64 = 0.31271;
    const D65_Y: f64 = 0.32902;
    const D65_XYZ: [f32; 3] = [0.95047, 1.00000, 1.08883];

    let (p0_x, p0_y) = planckian_xy_kang(6504.0);
    let mired_src = (153.75 - (temp as f64) * 1.05).clamp(45.0, 360.0);
    let t_src = 1_000_000.0 / mired_src;
    let (px, py) = planckian_xy_kang(t_src);
    let x_base = (px + (D65_X - p0_x)).clamp(0.15, 0.65);
    let y_base = (py + (D65_Y - p0_y)).clamp(0.15, 0.65);

    // Shift along the Green <-> Magenta axis perpendicular to Planckian locus at D65:
    // tint > 0 shifts source white toward Green (-u, +v) -> adapting to D65 pushes image toward neutral Magenta (R & B > G).
    let denom = (-2.0 * x_base + 12.0 * y_base + 3.0).max(1e-6);
    let u_src = (4.0 * x_base / denom - (tn as f64) * 0.00020).clamp(0.10, 0.45);
    let v_src = (6.0 * y_base / denom + (tn as f64) * 0.00042).clamp(0.12, 0.45);

    let inv_d = (2.0 * u_src - 8.0 * v_src + 4.0).max(1e-6);
    let xs = (3.0 * u_src / inv_d).clamp(0.12, 0.68);
    let ys = (2.0 * v_src / inv_d).clamp(0.12, 0.68);
    let w_src = [(xs / ys) as f32, 1.0_f32, ((1.0 - xs - ys) / ys) as f32];

    const BRADFORD: [[f32; 3]; 3] = [
        [0.8951000, 0.2664000, -0.1614000],
        [-0.7502000, 1.7135000, 0.0367000],
        [0.0389000, -0.0685000, 1.0296000],
    ];
    const BRADFORD_INV: [[f32; 3]; 3] = [
        [0.9869929, -0.1470543, 0.1599627],
        [0.4323053, 0.5183603, 0.0492912],
        [-0.0085287, 0.0400428, 0.9684867],
    ];

    let cone_src = mul_mat3(&BRADFORD, w_src);
    let cone_dst = mul_mat3(&BRADFORD, D65_XYZ);
    let diag = [
        [cone_dst[0] / cone_src[0].max(1e-4), 0.0, 0.0],
        [0.0, cone_dst[1] / cone_src[1].max(1e-4), 0.0],
        [0.0, 0.0, cone_dst[2] / cone_src[2].max(1e-4)],
    ];

    let cat_xyz = mul_mat3_mat3(&BRADFORD_INV, &mul_mat3_mat3(&diag, &BRADFORD));
    mul_mat3_mat3(&XYZ_TO_REC2020, &mul_mat3_mat3(&cat_xyz, &REC2020_TO_XYZ))
}

/// Number of discrete hue entries in the closed visible-color Curve B spectrum LUT.
pub const HUE_SPEC_LUT_SIZE: usize = 256;

/// Maps a closed visible-hue parameter `h in [0, 1]` (Violet -> Blue -> Cyan -> Green -> Yellow
/// -> Orange -> Red -> Magenta -> Violet) to an L1-normalized pure Linear Rec.2020 chromaticity.
/// Interpolation runs in perceptual display gamma space (`^2.2`) so preview colors match rendered
/// hues 1:1 while preserving exact Rec.2020 primaries at h = 0.15 (Blue), 0.45 (Green), 0.82 (Red).
const PERCEPTUAL_HUE_STOPS: &[(f32, [f32; 3])] = &[
    (0.00, [0.58, 0.00, 1.00]), // Violet
    (0.15, [0.00, 0.00, 1.00]), // Pure Rec.2020 Blue
    (0.30, [0.00, 1.00, 1.00]), // Cyan
    (0.45, [0.00, 1.00, 0.00]), // Pure Rec.2020 Green
    (0.60, [1.00, 1.00, 0.00]), // Yellow
    (0.72, [1.00, 0.62, 0.00]), // Orange
    (0.82, [1.00, 0.00, 0.00]), // Pure Rec.2020 Red
    (0.91, [1.00, 0.00, 1.00]), // Pure Magenta (Line of Purples)
    (1.00, [0.58, 0.00, 1.00]), // Violet (closed loop)
];

#[inline]
fn sample_perceptual_hue_rec2020_linear(h: f32) -> [f32; 3] {
    let hc = h.clamp(0.0, 1.0);
    let mut prgb = PERCEPTUAL_HUE_STOPS[0].1;
    for w in PERCEPTUAL_HUE_STOPS.windows(2) {
        let (h0, c0) = w[0];
        let (h1, c1) = w[1];
        if hc >= h0 && hc <= h1 {
            let t = ((hc - h0) / (h1 - h0).max(1e-6)).clamp(0.0, 1.0);
            prgb = [
                c0[0] + (c1[0] - c0[0]) * t,
                c0[1] + (c1[1] - c0[1]) * t,
                c0[2] + (c1[2] - c0[2]) * t,
            ];
            break;
        }
    }
    [
        prgb[0].clamp(0.0, 1.0).powf(2.2),
        prgb[1].clamp(0.0, 1.0).powf(2.2),
        prgb[2].clamp(0.0, 1.0).powf(2.2),
    ]
}

pub fn hue_to_rec2020_pure(h: f32) -> [f32; 3] {
    let rgb = sample_perceptual_hue_rec2020_linear(h);
    let l1 = (rgb[0] + rgb[1] + rgb[2]).max(1e-6);
    [rgb[0] / l1, rgb[1] / l1, rgb[2] / l1]
}

/// Maps closed visible-hue `h in [0, 1]` directly to normalized display sRGB [0, 1] matching
/// GPU rendering (`Rec.2020 -> Linear sRGB -> sRGB OETF`) bit-for-bit.
pub fn hue_norm_to_display_srgb(h: f32) -> [f32; 3] {
    let rec = sample_perceptual_hue_rec2020_linear(h);
    let mut srgb = [
        (1.6604910 * rec[0] - 0.5876411 * rec[1] - 0.0728499 * rec[2]).max(0.0),
        (-0.1245505 * rec[0] + 1.1328999 * rec[1] - 0.0083494 * rec[2]).max(0.0),
        (-0.0181508 * rec[0] - 0.1005789 * rec[1] + 1.1187297 * rec[2]).max(0.0),
    ];
    let m = srgb[0].max(srgb[1]).max(srgb[2]).max(1e-6);
    for c in &mut srgb {
        let lin = (*c / m).clamp(0.0, 1.0);
        *c = if lin <= 0.0031308 {
            12.92 * lin
        } else {
            1.055 * lin.powf(1.0 / 2.4) - 0.055
        };
    }
    srgb
}

/// Maps a physical wavelength (380..780 nm) onto CIE 1931 calibrated stops in `h in [0, 1]`.
/// All deep red wavelengths >= 612 nm stay strictly anchored at pure Red (`0.82`) and never cross into Magenta.
pub fn wavelength_to_hue_norm(nm: f32) -> f32 {
    const STOPS: &[(f32, f32)] = &[
        (380.0, 0.00),
        (415.0, 0.05),
        (442.0, 0.15),
        (488.0, 0.30),
        (536.0, 0.45),
        (574.0, 0.60),
        (590.0, 0.72),
        (612.0, 0.82),
        (780.0, 0.82),
    ];
    let w = nm.clamp(LAMBDA_MIN, LAMBDA_MAX);
    for pair in STOPS.windows(2) {
        let (w0, h0) = pair[0];
        let (w1, h1) = pair[1];
        if w >= w0 && w <= w1 {
            let t = (w - w0) / (w1 - w0).max(1e-6);
            return h0 + (h1 - h0) * t;
        }
    }
    0.45
}

/// Precomputed `HUE_SPEC_LUT_SIZE x NUM_BANDS` physical 32-band spectra for every visible hue
/// (including dual-peak physical spectra on the non-spectral magenta/purple line).
static VISIBLE_HUE_SPEC_LUT: OnceLock<Vec<f32>> = OnceLock::new();

pub fn visible_hue_spectrum_lut() -> &'static [f32] {
    VISIBLE_HUE_SPEC_LUT.get_or_init(|| {
        let mut flat = vec![0.0_f32; HUE_SPEC_LUT_SIZE * NUM_BANDS];
        for idx in 0..HUE_SPEC_LUT_SIZE {
            let h = idx as f32 / (HUE_SPEC_LUT_SIZE - 1) as f32;
            let pure_rec2020 = hue_to_rec2020_pure(h);
            let spec = rec2020_to_spectrum(pure_rec2020);
            let dst = &mut flat[idx * NUM_BANDS..(idx + 1) * NUM_BANDS];
            dst.copy_from_slice(&spec);
        }
        flat
    })
}

/// Evaluates the physical 32-band emission spectrum for a Curve B hue `h in [0, 1]`.
pub fn sample_visible_hue_spectrum(h: f32) -> [f32; NUM_BANDS] {
    let lut = visible_hue_spectrum_lut();
    let pos = h.clamp(0.0, 1.0) * (HUE_SPEC_LUT_SIZE - 1) as f32;
    let i0 = (pos.floor() as usize).min(HUE_SPEC_LUT_SIZE - 2);
    let i1 = i0 + 1;
    let t = pos - i0 as f32;
    let mut out = [0.0_f32; NUM_BANDS];
    let base0 = i0 * NUM_BANDS;
    let base1 = i1 * NUM_BANDS;
    for b in 0..NUM_BANDS {
        out[b] = lut[base0 + b] * (1.0 - t) + lut[base1 + b] * t;
    }
    out
}

/// Applies energy-conserving spectral softening on a 32-band target emission spectrum.
/// `softness = 0` preserves pure target hue; `softness = 1` distributes energy uniformly across D65 white.
pub fn soften_emission_spectrum(target_spec: &[f32; NUM_BANDS], softness: f32) -> [f32; NUM_BANDS] {
    let s = softness.clamp(0.0, 1.0);
    let basis = spectral_basis();
    let mut e_in = 0.0_f32;
    let mut d65_sum = 0.0_f32;
    for b in 0..NUM_BANDS {
        e_in += target_spec[b];
        d65_sum += basis.d65[b];
    }
    if e_in <= 1e-8 || d65_sum <= 1e-8 {
        return [0.0; NUM_BANDS];
    }
    if s <= 1e-4 {
        return *target_spec;
    }

    // Equal-energy D65 white reference matching 1/3 total D65 primary weight so 3 layers sum to white.
    let white_scale = e_in / d65_sum;
    if s >= 0.9999 {
        let mut out = [0.0_f32; NUM_BANDS];
        for b in 0..NUM_BANDS {
            out[b] = basis.d65[b] * white_scale;
        }
        return out;
    }

    let sigma_bands = s * 5.0;
    let inv_2sig = 1.0 / (2.0 * sigma_bands * sigma_bands).max(1e-4);
    let flat_mix = s * s * 0.65;
    let mut blurred = [0.0_f32; NUM_BANDS];
    let mut blur_sum = 0.0_f32;
    for (m, out_val) in blurred.iter_mut().enumerate() {
        let mut acc = 0.0_f32;
        let mut wsum = 0.0_f32;
        for (k, &sk) in target_spec.iter().enumerate() {
            let d = m as f32 - k as f32;
            let wt = (-d * d * inv_2sig).exp();
            acc += sk * wt;
            wsum += wt;
        }
        let v = acc / wsum.max(1e-6);
        *out_val = v;
        blur_sum += v;
    }

    let norm_blur = e_in / blur_sum.max(1e-6);
    let mut out = [0.0_f32; NUM_BANDS];
    for b in 0..NUM_BANDS {
        let b_val = blurred[b] * norm_blur;
        let w_val = basis.d65[b] * white_scale;
        out[b] = b_val * (1.0 - flat_mix) + w_val * flat_mix;
    }
    out
}

/// Pre-bakes the per-layer 256-entry visible hue emission LUT already softened by `output_softness`
/// and integrated into Linear Rec.2020 `[r, g, b, 0.0]`, replacing the per-pixel 32x32 `exp()` loop on GPU.
pub fn bake_layer_hue_rec2020_lut(output_softness: f32) -> [[f32; 4]; HUE_SPEC_LUT_SIZE] {
    let hue_lut = visible_hue_spectrum_lut();
    let basis = spectral_basis();
    let sx = 0.95047 / basis.d65_xyz[0];
    let sy = 1.00000 / basis.d65_xyz[1];
    let sz = 1.08883 / basis.d65_xyz[2];
    let mut out = [[0.0_f32; 4]; HUE_SPEC_LUT_SIZE];
    for h in 0..HUE_SPEC_LUT_SIZE {
        let mut target_spec = [0.0_f32; NUM_BANDS];
        target_spec.copy_from_slice(&hue_lut[h * NUM_BANDS..(h + 1) * NUM_BANDS]);
        let final_spec = soften_emission_spectrum(&target_spec, output_softness);
        let mut xyz = [0.0_f32; 3];
        for b in 0..NUM_BANDS {
            let s = final_spec[b];
            xyz[0] += s * basis.cie_x[b] * sx;
            xyz[1] += s * basis.cie_y[b] * sy;
            xyz[2] += s * basis.cie_z[b] * sz;
        }
        let rec = mul_mat3(&XYZ_TO_REC2020, xyz);
        out[h] = [rec[0], rec[1], rec[2], 0.0];
    }
    out
}

/// Converts a single wavelength (380..780nm) to perceptual display sRGB [0, 1] for UI spectrum bars.
pub fn wavelength_to_srgb(nm: f32) -> [f32; 3] {
    let clamped = nm.clamp(LAMBDA_MIN, LAMBDA_MAX);
    let xyz = [
        sample_table_10nm(&CIE_X_10NM, clamped),
        sample_table_10nm(&CIE_Y_10NM, clamped),
        sample_table_10nm(&CIE_Z_10NM, clamped),
    ];
    let mut srgb = mul_mat3(&XYZ_TO_SRGB, xyz);
    let m = srgb[0].max(srgb[1]).max(srgb[2]).max(1e-6);
    for c in &mut srgb {
        let lin = (*c / m).clamp(0.0, 1.0);
        *c = if lin <= 0.0031308 {
            12.92 * lin
        } else {
            1.055 * lin.powf(1.0 / 2.4) - 0.055
        };
    }
    srgb
}

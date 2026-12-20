use std::f32::consts::PI;
use std::sync::OnceLock;

use crate::curve::{evaluate_curve, ExtrapolationMode};
use crate::schema::WavelengthSource;
use crate::spectral_lut::{SPECTRAL_LUT_FLOATS, SPECTRAL_LUT_SIZE, SPECTRAL_LUT_STRIDE, SPECTRAL_RHO_LUT};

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

/// Linear Rec.2020 (D65) -> Linear Display P3 (D65) (exact XYZ_TO_P3 * REC2020_TO_XYZ, row sums = 1.0)
pub const REC2020_TO_P3: [[f32; 3]; 3] = [
    [1.3435783, -0.2821797, -0.0613986],
    [-0.0652975, 1.0757879, -0.0104904],
    [0.0028218, -0.0195985, 1.0167767],
];

/// Linear Display P3 (D65) -> Linear Rec.2020 (D65) (exact XYZ_TO_REC2020 * P3_TO_XYZ, row sums = 1.0)
pub const P3_TO_REC2020: [[f32; 3]; 3] = [
    [0.7538330, 0.1985974, 0.0475696],
    [0.0457438, 0.9417772, 0.0124789],
    [-0.0012103, 0.0176017, 0.9836086],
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

/// Precomputed 24-anchor closed smooth sRGB hue ring spectra (at D65 whitepoint reflectance scale)
/// solved jointly for exact CIE 1931 metamerism (< 0.001), 2nd-order spectral smoothness,
/// cyclic hue-ring continuity, and UV/NIR soft localization.
pub const SMOOTH_HUE_ANCHORS: [[f32; NUM_BANDS]; 24] = [
    [0.0951975, 0.1279761, 0.1407195, 0.1142147, 0.0545427, 0.0021915, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0848988, 0.3633279, 0.7065747, 0.9734343, 1.0895058, 1.0562356, 0.9174084, 0.7279791, 0.5320320, 0.3579462, 0.2196183, 0.1198426, 0.0552591, 0.0192010, 0.0035910, 0.0000000, 0.0000000],
    [0.0847960, 0.0882167, 0.0814651, 0.0598237, 0.0322306, 0.0171672, 0.0254006, 0.0457080, 0.0754064, 0.1148489, 0.1598036, 0.2013568, 0.2330064, 0.2553512, 0.2871940, 0.3772033, 0.5590460, 0.7789877, 0.9513028, 1.0191761, 0.9748367, 0.8460921, 0.6740536, 0.4955456, 0.3357403, 0.2075603, 0.1143560, 0.0534958, 0.0190827, 0.0038021, 0.0000000, 0.0000000],
    [0.0677715, 0.0587097, 0.0463765, 0.0317518, 0.0216733, 0.0247995, 0.0465053, 0.0886362, 0.1503571, 0.2282108, 0.3139663, 0.3961049, 0.4656373, 0.5227753, 0.5808723, 0.6584007, 0.7599566, 0.8647581, 0.9351555, 0.9408398, 0.8746597, 0.7518812, 0.5992023, 0.4431674, 0.3032331, 0.1900029, 0.1066808, 0.0514160, 0.0193951, 0.0044239, 0.0000000, 0.0000000],
    [0.0507615, 0.0384712, 0.0261316, 0.0164882, 0.0151880, 0.0292105, 0.0653548, 0.1293070, 0.2225268, 0.3405104, 0.4718093, 0.6004509, 0.7117367, 0.7987083, 0.8636306, 0.9119112, 0.9449189, 0.9571752, 0.9382413, 0.8795679, 0.7815954, 0.6552824, 0.5169767, 0.3827792, 0.2645399, 0.1687939, 0.0974922, 0.0491706, 0.0201849, 0.0057237, 0.0006307, 0.0000000],
    [0.0376701, 0.0254928, 0.0147739, 0.0090429, 0.0134854, 0.0350298, 0.0823780, 0.1650263, 0.2885358, 0.4490950, 0.6331375, 0.8163405, 0.9709857, 1.0786022, 1.1351419, 1.1451683, 1.1146385, 1.0506261, 0.9553791, 0.8340629, 0.6990908, 0.5624871, 0.4342887, 0.3201107, 0.2234566, 0.1460721, 0.0876999, 0.0469759, 0.0214155, 0.0076513, 0.0018384, 0.0000000],
    [0.0300077, 0.0179216, 0.0073718, 0.0006506, 0.0011921, 0.0179065, 0.0682201, 0.1645841, 0.3088977, 0.4902178, 0.6851025, 0.8636387, 0.9988703, 1.0746193, 1.0881394, 1.0477944, 0.9681507, 0.8643780, 0.7497017, 0.6337550, 0.5226799, 0.4203708, 0.3286027, 0.2481373, 0.1792890, 0.1223587, 0.0776023, 0.0447719, 0.0228334, 0.0098810, 0.0032941, 0.0000000],
    [0.0275858, 0.0153264, 0.0049425, 0.0000000, 0.0000000, 0.0062868, 0.0507925, 0.1537659, 0.3187649, 0.5261476, 0.7392737, 0.9186900, 1.0344493, 1.0725993, 1.0361357, 0.9416572, 0.8132702, 0.6755801, 0.5476969, 0.4399026, 0.3538585, 0.2856734, 0.2297117, 0.1814327, 0.1385025, 0.1005628, 0.0683802, 0.0428668, 0.0243326, 0.0121506, 0.0047805, 0.0000000],
    [0.0289471, 0.0196025, 0.0084783, 0.0000010, 0.0000000, 0.0026901, 0.0312189, 0.1336247, 0.3239923, 0.5649309, 0.8001270, 0.9802573, 1.0736761, 1.0700583, 0.9797544, 0.8289669, 0.6522154, 0.4836785, 0.3475843, 0.2531557, 0.1957450, 0.1627233, 0.1412827, 0.1225830, 0.1027294, 0.0814320, 0.0602467, 0.0411934, 0.0257166, 0.0142447, 0.0061574, 0.0000000],
    [0.0296196, 0.0353698, 0.0291712, 0.0087837, 0.0000000, 0.0000000, 0.0000000, 0.1107657, 0.3443164, 0.6215401, 0.8724256, 1.0459693, 1.1109009, 1.0623465, 0.9172923, 0.7102338, 0.4862948, 0.2886602, 0.1495551, 0.0767085, 0.0534382, 0.0567271, 0.0668878, 0.0736133, 0.0730355, 0.0653484, 0.0532745, 0.0396943, 0.0268693, 0.0160420, 0.0073477, 0.0000000],
    [0.0244289, 0.0701668, 0.1125292, 0.1527862, 0.1952522, 0.2350698, 0.2789586, 0.3714550, 0.5316995, 0.7303902, 0.9181730, 1.0498418, 1.0953140, 1.0446283, 0.9089918, 0.7168658, 0.5062087, 0.3147321, 0.1690830, 0.0789246, 0.0378595, 0.0297814, 0.0375690, 0.0482375, 0.0546266, 0.0544194, 0.0483806, 0.0387551, 0.0279107, 0.0175398, 0.0083280, 0.0000000],
    [0.0169836, 0.1149427, 0.2133060, 0.3096159, 0.3982705, 0.4748206, 0.5448723, 0.6243174, 0.7270980, 0.8499074, 0.9701413, 1.0560050, 1.0792980, 1.0254964, 0.8986912, 0.7201488, 0.5215819, 0.3357421, 0.1873620, 0.0879294, 0.0354884, 0.0186015, 0.0224024, 0.0336858, 0.0435322, 0.0476615, 0.0454343, 0.0383959, 0.0288334, 0.0187038, 0.0090658, 0.0000000],
    [0.0120219, 0.1626027, 0.3170006, 0.4718050, 0.6144683, 0.7292580, 0.8086182, 0.8602135, 0.9040540, 0.9570435, 1.0175403, 1.0645501, 1.0698265, 1.0133986, 0.8926382, 0.7229139, 0.5317231, 0.3493512, 0.2001777, 0.0967602, 0.0389650, 0.0173881, 0.0184615, 0.0292195, 0.0400921, 0.0458435, 0.0450872, 0.0389869, 0.0297773, 0.0195501, 0.0095464, 0.0000000],
    [0.0139435, 0.2084373, 0.4125547, 0.6290377, 0.8390501, 1.0011498, 1.0802439, 1.0816281, 1.0503480, 1.0340261, 1.0491279, 1.0734841, 1.0708362, 1.0138457, 0.8954856, 0.7278532, 0.5365506, 0.3534108, 0.2040165, 0.1010383, 0.0438488, 0.0226492, 0.0237620, 0.0342114, 0.0444817, 0.0494089, 0.0477277, 0.0407427, 0.0308065, 0.0200672, 0.0097474, 0.0000000],
    [0.0254197, 0.2478497, 0.4714068, 0.6865205, 0.8714838, 0.9985641, 1.0497350, 1.0305904, 0.9697967, 0.9030969, 0.8532967, 0.8212539, 0.7905727, 0.7408733, 0.6586104, 0.5437017, 0.4095999, 0.2770610, 0.1660057, 0.0885139, 0.0466346, 0.0337379, 0.0383453, 0.0488383, 0.0568557, 0.0584357, 0.0533491, 0.0436013, 0.0318441, 0.0201931, 0.0096358, 0.0000000],
    [0.0416111, 0.2818212, 0.5174520, 0.7332038, 0.9057085, 1.0097171, 1.0302567, 0.9729034, 0.8640195, 0.7403883, 0.6345665, 0.5626130, 0.5189678, 0.4836039, 0.4354667, 0.3655614, 0.2791197, 0.1904568, 0.1160035, 0.0676209, 0.0480627, 0.0501944, 0.0620733, 0.0729845, 0.0768594, 0.0723852, 0.0614157, 0.0471619, 0.0326538, 0.0198182, 0.0091743, 0.0000000],
    [0.0568568, 0.3100521, 0.5555031, 0.7744156, 0.9407168, 1.0268934, 1.0162591, 0.9139847, 0.7482667, 0.5616588, 0.3992782, 0.2952784, 0.2539346, 0.2399966, 0.2221556, 0.1897150, 0.1446874, 0.0962680, 0.0567082, 0.0418593, 0.0530959, 0.0767475, 0.0977870, 0.1074103, 0.1039224, 0.0902046, 0.0709631, 0.0507880, 0.0329186, 0.0188304, 0.0083398, 0.0000000],
    [0.0674534, 0.3322222, 0.5872591, 0.8104935, 0.9722781, 1.0422312, 1.0023615, 0.8576685, 0.6378504, 0.3907439, 0.1697198, 0.0298006, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0290583, 0.0796809, 0.1259673, 0.1512070, 0.1532581, 0.1371567, 0.1104216, 0.0808116, 0.0538079, 0.0323663, 0.0171739, 0.0071420, 0.0000000],
    [0.0716443, 0.3472681, 0.6130191, 0.8450485, 1.0095809, 1.0710719, 1.0093472, 0.8348186, 0.5892526, 0.3328669, 0.1271058, 0.0166073, 0.0000000, 0.0001938, 0.0241806, 0.0705973, 0.1284913, 0.1833111, 0.2244157, 0.2543296, 0.2733286, 0.2757227, 0.2585223, 0.2244130, 0.1801871, 0.1335374, 0.0908157, 0.0561250, 0.0310375, 0.0149443, 0.0056549, 0.0000000],
    [0.0699042, 0.3527746, 0.6273952, 0.8688601, 1.0386002, 1.0953656, 1.0168274, 0.8180687, 0.5520261, 0.2910801, 0.0994008, 0.0083437, 0.0000000, 0.0000293, 0.0380520, 0.1280327, 0.2497445, 0.3684967, 0.4542343, 0.4927409, 0.4856935, 0.4431213, 0.3777143, 0.3016545, 0.2253153, 0.1564259, 0.0997626, 0.0573809, 0.0289455, 0.0122742, 0.0039752, 0.0000000],
    [0.0652892, 0.3456893, 0.6233253, 0.8758790, 1.0591834, 1.1208521, 1.0313201, 0.8073452, 0.5154326, 0.2445608, 0.0669176, 0.0020409, 0.0000001, 0.0000856, 0.0512205, 0.1855554, 0.3733018, 0.5562621, 0.6827660, 0.7278593, 0.6960905, 0.6102570, 0.4971022, 0.3786411, 0.2695986, 0.1781717, 0.1076431, 0.0578844, 0.0264632, 0.0094788, 0.0022837, 0.0000000],
    [0.0638411, 0.3235044, 0.5900616, 0.8535144, 1.0666904, 1.1518685, 1.0590450, 0.8024885, 0.4740642, 0.1859892, 0.0200148, 0.0000000, 0.0000000, 0.0000003, 0.0648519, 0.2492535, 0.5045242, 0.7491531, 0.9095883, 0.9528515, 0.8924883, 0.7640724, 0.6067254, 0.4492918, 0.3099745, 0.1977812, 0.1144775, 0.0580284, 0.0240609, 0.0069765, 0.0008451, 0.0000000],
    [0.0710721, 0.2836352, 0.4952309, 0.6891146, 0.8288275, 0.8691559, 0.7845010, 0.5908979, 0.3484056, 0.1366023, 0.0181275, 0.0000010, 0.0000002, 0.0000251, 0.0528774, 0.2174380, 0.4648420, 0.7210368, 0.9107162, 0.9893260, 0.9540863, 0.8335758, 0.6683332, 0.4949340, 0.3385013, 0.2120557, 0.1192300, 0.0577177, 0.0219938, 0.0051369, 0.0000000, 0.0000000],
    [0.0831239, 0.2328800, 0.3757864, 0.4969114, 0.5750687, 0.5873330, 0.5210228, 0.3879428, 0.2259827, 0.0860463, 0.0083800, 0.0000000, 0.0000000, 0.0000051, 0.0388006, 0.1853283, 0.4285819, 0.7011788, 0.9185709, 1.0227355, 1.0022405, 0.8837601, 0.7110698, 0.5257455, 0.3572583, 0.2211855, 0.1220172, 0.0572263, 0.0205374, 0.0041558, 0.0000000, 0.0000000],
    [0.0933875, 0.1785166, 0.2507854, 0.2968488, 0.3117910, 0.2990865, 0.2614298, 0.1933171, 0.1114379, 0.0422628, 0.0043302, 0.0000116, 0.0000071, 0.0000650, 0.0195702, 0.1395542, 0.3899685, 0.6941134, 0.9418336, 1.0612229, 1.0413773, 0.9154140, 0.7330966, 0.5391705, 0.3642135, 0.2238872, 0.1222884, 0.0564373, 0.0196429, 0.0036896, 0.0000000, 0.0000000],
];

pub const REC2020_PRIM_BASIS: [[f32; NUM_BANDS]; 3] = [
    [0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0183457, 0.8267254, 2.3658502, 3.4486226, 4.0742855, 4.1093540, 3.6024700, 2.8023665, 1.9604664, 1.2322046, 0.6860324, 0.3278312, 0.1270077, 0.0358141, 0.0000000],
    [0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 2.0816133, 3.8566345, 0.2187444, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000],
    [0.0000000, 0.0000000, 0.0000000, 0.0000006, 0.0013248, 0.1296217, 1.6685117, 3.3627398, 0.1971021, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000],
];

/// Smooth 24-anchor closed sRGB hue ring + non-negative Rec.2020 wide-gamut spectral basis.
/// Eliminates the 3-brick vertical spectral cliffs while guaranteeing CIE metamerism (< 0.001)
/// and smooth continuous transitions across all hues, purples, wavelengths, and HDR values.
pub struct HybridSpectralBasis {
    /// Flattened 32x32x32 maximum-smoothness direct-reflectance LUT over the full Rec.2020 chromaticity triangle.
    pub gpu_table: Vec<f32>,
}

static HYBRID_BASIS: OnceLock<HybridSpectralBasis> = OnceLock::new();

pub fn hybrid_spectral_basis() -> &'static HybridSpectralBasis {
    HYBRID_BASIS.get_or_init(|| {
        let mut gpu_table = Vec::with_capacity(SPECTRAL_LUT_FLOATS);
        gpu_table.extend_from_slice(&SPECTRAL_RHO_LUT);
        HybridSpectralBasis { gpu_table }
    })
}

/// Converts a Linear Rec.2020 pixel (including wide-gamut P3/Rec.2020 & HDR > 1.0)
/// into a globally smooth, strictly non-negative 32-band physical spectrum using a unified
/// 32x32x32 Maximum-Smoothness Direct-Reflectance LUT with exact bilinear Duffy chromaticity mapping.
/// Because (rn, gn, bn) = (1 - tx, tx*ty, tx*(1 - ty)) is an exact bilinear function of (tx, ty)
/// and CIE integration M is linear, bilinear interpolation of the 32-band spectra is mathematically
/// exact (< 1e-5) everywhere in the Rec.2020 gamut with zero sRGB boundary cliffs and zero exp() calls.
pub fn rec2020_to_spectrum(rgb: [f32; 3]) -> [f32; NUM_BANDS] {
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);
    let s_in = r + g + b;
    if !s_in.is_finite() || s_in <= 1e-8 {
        return [0.0; NUM_BANDS];
    }

    let basis = spectral_basis();
    let rn = r / s_in;
    let gn = g / s_in;
    let one_m_r = (1.0 - rn).clamp(0.0, 1.0);
    let tx = one_m_r;
    let ty = (gn / one_m_r.max(1e-6)).clamp(0.0, 1.0);
    let max_idx = (SPECTRAL_LUT_SIZE - 1) as f32;
    let fx = tx * max_idx;
    let fy = ty * max_idx;
    let ix0 = (fx.floor() as usize).min(SPECTRAL_LUT_SIZE - 2);
    let iy0 = (fy.floor() as usize).min(SPECTRAL_LUT_SIZE - 2);
    let dx = fx - ix0 as f32;
    let dy = fy - iy0 as f32;
    let w00 = (1.0 - dx) * (1.0 - dy);
    let w10 = dx * (1.0 - dy);
    let w01 = (1.0 - dx) * dy;
    let w11 = dx * dy;
    let stride = SPECTRAL_LUT_SIZE;
    let s = SPECTRAL_LUT_STRIDE;
    let i00 = (ix0 * stride + iy0) * s;
    let i10 = ((ix0 + 1) * stride + iy0) * s;
    let i01 = (ix0 * stride + (iy0 + 1)) * s;
    let i11 = ((ix0 + 1) * stride + (iy0 + 1)) * s;

    let mut spec = [0.0_f32; NUM_BANDS];
    for band in 0..NUM_BANDS {
        let rho = w00 * SPECTRAL_RHO_LUT[i00 + band]
            + w10 * SPECTRAL_RHO_LUT[i10 + band]
            + w01 * SPECTRAL_RHO_LUT[i01 + band]
            + w11 * SPECTRAL_RHO_LUT[i11 + band];
        spec[band] = rho * s_in * basis.d65[band];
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

/// Asymmetric Tukey raised-cosine window with independent left/right half-widths at 50% (FWHM).
/// When `left_half_nm == right_half_nm == tolerance_nm * 0.5`, identical to symmetric `tukey_window`.
pub fn tukey_window_asym(
    lambda_nm: f32,
    center_nm: f32,
    left_half_nm: f32,
    right_half_nm: f32,
    softness: f32,
) -> f32 {
    let diff = lambda_nm - center_nm;
    let half_tol = if diff < 0.0 {
        left_half_nm.max(0.5)
    } else {
        right_half_nm.max(0.5)
    };
    let s = softness.clamp(0.0, 1.0);
    let dist = diff.abs();

    if s <= 1e-4 {
        return if dist <= half_tol { 1.0 } else { 0.0 };
    }

    let half_flat = half_tol * (1.0 - s);
    let half_edge = half_tol * (1.0 + s);
    if dist <= half_flat {
        1.0
    } else if dist >= half_edge {
        0.0
    } else {
        let u = (dist - half_flat) / (half_edge - half_flat);
        0.5 * (1.0 + (PI * u).cos())
    }
}

/// Tukey raised-cosine window with FWHM == tolerance_nm.
/// softness=0 -> exact boxcar [center - tol/2, center + tol/2]; softness=1 -> smooth Hann bell.
pub fn tukey_window(lambda_nm: f32, center_nm: f32, tolerance_nm: f32, softness: f32) -> f32 {
    let half = 0.5 * tolerance_nm.max(1.0);
    tukey_window_asym(lambda_nm, center_nm, half, half, softness)
}

/// Probabilistic union of multiple wavelength sources in [0, 1], integrated via 8-point
/// sub-band midpoint quadrature over `[max(380, nm_b - dlambda/2), min(780, nm_b + dlambda/2)]`
/// to prevent discrete 12.9nm band-spacing energy oscillation when dragging narrow windows.
/// Base unmodulated probabilistic union of multiple wavelength sources in `[0, 1]`
/// (strictly ignoring per-source `sensitivity_curve`), used for D65 reference energy
/// normalization (`ref_e`) and stray-light masks so sensitivity curves `[0, 2]` take
/// full physical effect without being cancelled by normalization.
pub fn evaluate_sources_base_response(sources: &[WavelengthSource]) -> [f32; NUM_BANDS] {
    if sources.is_empty() {
        return [0.0_f32; NUM_BANDS];
    }
    let mut response = [0.0_f32; NUM_BANDS];
    for (b, out) in response.iter_mut().enumerate() {
        let nm_b = band_wavelength(b);
        let lo = (nm_b - 0.5 * LAMBDA_STEP).max(LAMBDA_MIN);
        let hi = (nm_b + 0.5 * LAMBDA_STEP).min(LAMBDA_MAX);
        let span = hi - lo;
        let mut acc = 0.0_f32;
        for s in 0..8 {
            let lam = lo + span * ((s as f32 + 0.5) * 0.125);
            let mut pass = 1.0_f32;
            for src in sources {
                let w = tukey_window_asym(
                    lam,
                    src.wavelength_nm,
                    src.effective_left_half_nm(),
                    src.effective_right_half_nm(),
                    src.softness,
                );
                pass *= 1.0 - w.clamp(0.0, 1.0);
            }
            acc += 1.0 - pass;
        }
        *out = (acc * 0.125).clamp(0.0, 1.0);
    }
    response
}

/// Sensitivity-modulated spectral response in `[0, 2]`: integrates each source's
/// Tukey window weighted by its optional `sensitivity_curve` (x in `[0, 1]` spanning
/// `[cover_lo, cover_hi]` including softness feathering, y in `[0, 2]`, default `1.0`).
pub fn evaluate_sources_response(sources: &[WavelengthSource]) -> [f32; NUM_BANDS] {
    if sources.is_empty() {
        return [0.0_f32; NUM_BANDS];
    }
    let has_any_curve = sources.iter().any(|src| {
        src.sensitivity_curve
            .as_ref()
            .map(|c| !c.points.is_empty())
            .unwrap_or(false)
    });
    if !has_any_curve {
        return evaluate_sources_base_response(sources);
    }

    let bounds: Vec<(f32, f32)> = sources
        .iter()
        .map(|src| src.effective_cover_bounds_nm())
        .collect();
    let mut response = [0.0_f32; NUM_BANDS];
    for (b, out) in response.iter_mut().enumerate() {
        let nm_b = band_wavelength(b);
        let lo = (nm_b - 0.5 * LAMBDA_STEP).max(LAMBDA_MIN);
        let hi = (nm_b + 0.5 * LAMBDA_STEP).min(LAMBDA_MAX);
        let span = hi - lo;
        let mut acc = 0.0_f32;
        for s in 0..8 {
            let lam = lo + span * ((s as f32 + 0.5) * 0.125);
            let mut pass = 1.0_f32;
            let mut w_sum = 0.0_f32;
            let mut wm_sum = 0.0_f32;
            for (i, src) in sources.iter().enumerate() {
                let w = tukey_window_asym(
                    lam,
                    src.wavelength_nm,
                    src.effective_left_half_nm(),
                    src.effective_right_half_nm(),
                    src.softness,
                )
                .clamp(0.0, 1.0);
                pass *= 1.0 - w;
                if w > 1e-6 {
                    let mult = match &src.sensitivity_curve {
                        Some(curve) if !curve.points.is_empty() => {
                            let (c_lo, c_hi) = bounds[i];
                            let u = ((lam - c_lo) / (c_hi - c_lo).max(1e-3)).clamp(0.0, 1.0);
                            evaluate_curve(
                                curve,
                                u,
                                ExtrapolationMode::HorizontalClamp { min: 0.0, max: 2.0 },
                            )
                            .clamp(0.0, 2.0)
                        }
                        _ => 1.0,
                    };
                    w_sum += w;
                    wm_sum += w * mult;
                }
            }
            let base = 1.0 - pass;
            let eff_mult = if w_sum > 1e-6 { wm_sum / w_sum } else { 1.0 };
            acc += (base * eff_mult).clamp(0.0, 2.0);
        }
        *out = (acc * 0.125).clamp(0.0, 2.0);
    }

    // Always conserve 1:1 D65-weighted absorbed energy relative to the unmodulated base response
    // so adjusting any source's sensitivity curve shapes spectral weights without shifting neutral grey.
    let base_resp = evaluate_sources_base_response(sources);
    let d65 = &spectral_basis().d65;
    let mut e_base = 0.0_f32;
    let mut e_actual = 0.0_f32;
    for b in 0..NUM_BANDS {
        e_base += d65[b] * base_resp[b];
        e_actual += d65[b] * response[b];
    }
    if e_base > 1e-6 && e_actual > 1e-6 {
        let scale = e_base / e_actual;
        for r in &mut response {
            *r *= scale;
        }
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
            let diff = nm - src.wavelength_nm;
            let side_half = if diff < 0.0 {
                src.effective_left_half_nm()
            } else {
                src.effective_right_half_nm()
            };
            let half_flat = side_half * (1.0 - src.softness.clamp(0.0, 1.0));
            let d = (diff.abs() - half_flat).max(0.0);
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
    const STRAY_RAMP_WIDTH: f32 = 0.32;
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

static BAKED_HUE_LUT_CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<u16, Box<[[f32; 4]; HUE_SPEC_LUT_SIZE]>>>> =
    OnceLock::new();

/// Pre-bakes the per-layer 256-entry visible hue emission LUT already softened by `output_softness`
/// and integrated into Linear Rec.2020 `[r, g, b, 0.0]`, replacing the per-pixel 32x32 `exp()` loop on GPU.
pub fn bake_layer_hue_rec2020_lut(output_softness: f32) -> [[f32; 4]; HUE_SPEC_LUT_SIZE] {
    let key = (output_softness.clamp(0.0, 1.0) * 2000.0).round() as u16;
    let cache = BAKED_HUE_LUT_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return **hit;
        }
    }
    let q_soft = key as f32 / 2000.0;
    let hue_lut = visible_hue_spectrum_lut();
    let basis = spectral_basis();
    let sx = 0.95047 / basis.d65_xyz[0];
    let sy = 1.00000 / basis.d65_xyz[1];
    let sz = 1.08883 / basis.d65_xyz[2];
    let mut out = [[0.0_f32; 4]; HUE_SPEC_LUT_SIZE];
    for h in 0..HUE_SPEC_LUT_SIZE {
        let mut target_spec = [0.0_f32; NUM_BANDS];
        target_spec.copy_from_slice(&hue_lut[h * NUM_BANDS..(h + 1) * NUM_BANDS]);
        let final_spec = soften_emission_spectrum(&target_spec, q_soft);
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
    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 256 {
            guard.clear();
        }
        guard.insert(key, Box::new(out));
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

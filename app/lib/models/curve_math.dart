import 'dart:math' as math;
import 'dart:ui';

import 'edit_document.dart';

enum CurveExtrapolation {
  tangent,
  horizontalClamp,
}

List<CurvePoint> _cleanPoints(Curve1D curve) {
  final pts = curve.points.where((p) => p.x.isFinite && p.y.isFinite).toList()
    ..sort((a, b) => a.x.compareTo(b.x));
  final out = <CurvePoint>[];
  for (final pt in pts) {
    if (out.isNotEmpty && (pt.x - out.last.x).abs() < 1e-6) {
      out[out.length - 1] = pt;
    } else {
      out.add(pt);
    }
  }
  return out;
}

double _clampNaturalEndpoint(double delta, double neighborD) {
  if (delta.abs() <= 1e-8) {
    return 0.0;
  }
  final raw = 0.5 * (3.0 * delta - neighborD);
  if (delta > 0.0) {
    return raw.clamp(0.0, 2.5 * delta);
  }
  return raw.clamp(2.5 * delta, 0.0);
}

/// Strictly symmetric chord-length Catmull-Rom cubic Hermite tangents with natural clamped
/// boundary conditions, matching `rust/photon_core/src/curve.rs` bit-for-bit.
List<double> _computeSymmetricTangents(List<CurvePoint> pts) {
  final n = pts.length;
  if (n == 0) return const [];
  if (n == 1) return const [0.0];
  if (n == 2) {
    final s = (pts[1].y - pts[0].y) / math.max(pts[1].x - pts[0].x, 1e-6);
    return [s, s];
  }
  final d = List<double>.filled(n, 0.0);
  for (var k = 1; k < n - 1; k++) {
    final span = math.max(pts[k + 1].x - pts[k - 1].x, 1e-6);
    d[k] = (pts[k + 1].y - pts[k - 1].y) / span;
  }
  final deltaFirst = (pts[1].y - pts[0].y) / math.max(pts[1].x - pts[0].x, 1e-6);
  final deltaLast = (pts[n - 1].y - pts[n - 2].y) / math.max(pts[n - 1].x - pts[n - 2].x, 1e-6);
  d[0] = _clampNaturalEndpoint(deltaFirst, d[1]);
  d[n - 1] = _clampNaturalEndpoint(deltaLast, d[n - 2]);
  return d;
}

double evaluateCurvePchip(
  Curve1D curve,
  double x,
  CurveExtrapolation mode, {
  double minY = -double.infinity,
  double maxY = double.infinity,
}) {
  final pts = _cleanPoints(curve);
  double raw;
  if (pts.isEmpty) {
    raw = 0.0;
  } else if (pts.length == 1) {
    raw = pts[0].y;
  } else {
    final tangents = _computeSymmetricTangents(pts);
    final first = pts.first;
    final last = pts.last;
    if (x <= first.x) {
      raw = mode == CurveExtrapolation.tangent
          ? first.y + tangents.first * (x - first.x)
          : first.y;
    } else if (x >= last.x) {
      raw = mode == CurveExtrapolation.tangent
          ? last.y + tangents.last * (x - last.x)
          : last.y;
    } else {
      var idx = 0;
      for (var i = 0; i < pts.length - 1; i++) {
        if (x <= pts[i + 1].x) {
          idx = i;
          break;
        }
      }
      final p0 = pts[idx];
      final p1 = pts[idx + 1];
      final h = math.max(p1.x - p0.x, 1e-6);
      final t = ((x - p0.x) / h).clamp(0.0, 1.0);
      final t2 = t * t;
      final t3 = t2 * t;
      final h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
      final h10 = t3 - 2.0 * t2 + t;
      final h01 = -2.0 * t3 + 3.0 * t2;
      final h11 = t3 - t2;
      raw = h00 * p0.y + h10 * h * tangents[idx] + h01 * p1.y + h11 * h * tangents[idx + 1];
    }
  }
  if (mode == CurveExtrapolation.horizontalClamp) {
    return raw.clamp(minY, maxY);
  }
  return raw;
}

const List<double> _cieX10nm = [
  0.001368, 0.004243, 0.014310, 0.043510, 0.134380, 0.283900, 0.348280, 0.336200, 0.290800,
  0.195360, 0.095640, 0.032010, 0.004900, 0.009300, 0.063270, 0.165500, 0.290400, 0.433450,
  0.594500, 0.762100, 0.916300, 1.026300, 1.062200, 1.002600, 0.854450, 0.642400, 0.447900,
  0.283500, 0.164900, 0.087400, 0.046770, 0.022700, 0.011359, 0.005790, 0.002899, 0.001440,
  0.000690, 0.000332, 0.000166, 0.000083, 0.000042,
];

const List<double> _cieY10nm = [
  0.000039, 0.000120, 0.000396, 0.001210, 0.004000, 0.011600, 0.023000, 0.038000, 0.060000,
  0.090980, 0.139020, 0.208020, 0.323000, 0.503000, 0.710000, 0.862000, 0.954000, 0.994950,
  0.995000, 0.952000, 0.870000, 0.757000, 0.631000, 0.503000, 0.381000, 0.265000, 0.175000,
  0.107000, 0.061000, 0.032000, 0.017000, 0.008210, 0.004102, 0.002091, 0.001047, 0.000520,
  0.000249, 0.000120, 0.000060, 0.000030, 0.000015,
];

const List<double> _cieZ10nm = [
  0.006450, 0.020050, 0.067850, 0.207400, 0.645600, 1.385600, 1.747060, 1.772110, 1.669200,
  1.287640, 0.812950, 0.465180, 0.272000, 0.158200, 0.078250, 0.042160, 0.020300, 0.008750,
  0.003900, 0.002100, 0.001650, 0.001100, 0.000800, 0.000340, 0.000190, 0.000050, 0.000020,
  0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000,
  0.000000, 0.000000, 0.000000, 0.000000, 0.000000,
];

const List<double> _cieD65_10nm = [
  49.9755, 54.6482, 82.7549, 91.4860, 93.4318, 86.6823, 104.8650, 117.0080, 117.8120, 114.8610,
  115.9230, 108.8110, 109.3540, 107.8020, 104.7900, 107.6890, 104.4050, 104.0460, 100.0000,
  96.3342, 95.7880, 88.6856, 90.0062, 89.5991, 87.6987, 83.2886, 83.6992, 80.0268, 80.2146,
  82.2778, 78.2842, 69.7213, 71.6091, 74.3490, 61.6040, 69.8856, 75.0870, 63.5927, 46.4182,
  66.8054, 63.3828,
];

double _sample10nm(List<double> table, double nm) {
  final w = nm.clamp(380.0, 780.0);
  final pos = (w - 380.0) / 10.0;
  final i0 = pos.floor().clamp(0, 39);
  final t = pos - i0;
  return table[i0] * (1.0 - t) + table[i0 + 1] * t;
}

/// Tukey raised-cosine window matching `photon_core::spectral::tukey_window`.
double tukeyWindowAsym(
  double lambdaNm,
  double centerNm,
  double leftHalfNm,
  double rightHalfNm,
  double softness,
) {
  final diff = lambdaNm - centerNm;
  final halfTol = math.max(diff < 0.0 ? leftHalfNm : rightHalfNm, 0.5);
  final s = softness.clamp(0.0, 1.0);
  final dist = diff.abs();
  if (s <= 1e-4) {
    return dist <= halfTol ? 1.0 : 0.0;
  }
  final halfFlat = halfTol * (1.0 - s);
  final halfEdge = halfTol * (1.0 + s);
  if (dist <= halfFlat) return 1.0;
  if (dist >= halfEdge) return 0.0;
  final u = (dist - halfFlat) / (halfEdge - halfFlat);
  return 0.5 * (1.0 + math.cos(math.pi * u));
}

double tukeyWindow(double lambdaNm, double centerNm, double toleranceNm, double softness) {
  final half = 0.5 * math.max(toleranceNm, 1.0);
  return tukeyWindowAsym(lambdaNm, centerNm, half, half, softness);
}

/// Smooth CIE 1931 visual visibility weight in [0, 1], matching `band_visual_visibility`.
double visualVisibilityAtNm(double nm) {
  final s = _sample10nm(_cieX10nm, nm) + _sample10nm(_cieY10nm, nm) + _sample10nm(_cieZ10nm, nm);
  return (s / 0.12).clamp(0.0, 1.0);
}

/// Computes stray-light weight in [0, 1] at `nm` for the given layer sources and `strayTolerance`,
/// matching `photon_core::spectral::evaluate_stray_light_weights`.
double evaluateStrayWeightAtNm(
  List<WavelengthSource> sources,
  double nm,
  double strayTolerance,
) {
  final tol = strayTolerance.clamp(0.0, 1.0);
  if (tol <= 1e-5 || sources.isEmpty) return 0.0;

  var pass = 1.0;
  var minDistNm = double.infinity;
  for (final src in sources) {
    final w = tukeyWindowAsym(nm, src.wavelengthNm, src.effectiveLeftHalfNm, src.effectiveRightHalfNm, src.softness).clamp(0.0, 1.0);
    pass *= (1.0 - w);
    final halfFlat = 0.5 * math.max(src.toleranceNm, 1.0) * (1.0 - src.softness.clamp(0.0, 1.0));
    final d = math.max((nm - src.wavelengthNm).abs() - halfFlat, 0.0);
    if (d < minDistNm) minDistNm = d;
  }
  final resp = (1.0 - pass).clamp(0.0, 1.0);
  final vis = visualVisibilityAtNm(nm);
  if (vis <= 1e-5) return 0.0;
  if (tol >= 0.9999) {
    return (1.0 - resp).clamp(0.0, 1.0) * vis;
  }

  const numBands = 32;
  const stepNm = 400.0 / (numBands - 1);
  var maxDist = 0.0;
  for (var b = 0; b < numBands; b++) {
    final bNm = 380.0 + b * stepNm;
    if (bNm < 410.0 || bNm > 690.0) continue;
    var bMinD = double.infinity;
    for (final src in sources) {
      final halfFlat = 0.5 * math.max(src.toleranceNm, 1.0) * (1.0 - src.softness.clamp(0.0, 1.0));
      final d = math.max((bNm - src.wavelengthNm).abs() - halfFlat, 0.0);
      if (d < bMinD) bMinD = d;
    }
    if (bMinD > maxDist) maxDist = bMinD;
  }
  if (maxDist <= 1e-5) return 0.0;

  final tau = (1.0 - tol).clamp(0.0, 1.0);
  const strayRampWidth = 0.18;
  final fullT = ((tol - 0.92) / 0.08).clamp(0.0, 1.0);
  final fullBlend = fullT * fullT * (3.0 - 2.0 * fullT);
  final dNorm = (minDistNm / maxDist).clamp(0.0, 1.0);
  final rampC1 = dNorm <= tau
      ? 0.0
      : () {
          final u = ((dNorm - tau) / strayRampWidth).clamp(0.0, 1.0);
          return u * u * (3.0 - 2.0 * u);
        }();
  final ramp = rampC1 * (1.0 - fullBlend) + fullBlend;
  return (1.0 - resp).clamp(0.0, 1.0) * ramp * vis;
}

/// Integrates all source wavelengths W of a chromogenic layer against CIE 1931 CMF + D65
/// to compute its physical spectral border color.
Color chromogenicSourcesBorderColor(List<WavelengthSource> sources, Color fallback) {
  if (sources.isEmpty) return fallback;
  const numBands = 32;
  const stepNm = 400.0 / (numBands - 1);
  double x = 0.0, y = 0.0, z = 0.0;
  double wx = 0.0, wy = 0.0, wz = 0.0;
  double respSum = 0.0;

  for (var i = 0; i < numBands; i++) {
    final nm = 380.0 + i * stepNm;
    var pass = 1.0;
    for (final src in sources) {
      final w = tukeyWindowAsym(nm, src.wavelengthNm, src.effectiveLeftHalfNm, src.effectiveRightHalfNm, src.softness).clamp(0.0, 1.0);
      pass *= (1.0 - w);
    }
    final resp = 1.0 - pass;
    respSum += resp;

    final d65 = _sample10nm(_cieD65_10nm, nm);
    final cx = _sample10nm(_cieX10nm, nm);
    final cy = _sample10nm(_cieY10nm, nm);
    final cz = _sample10nm(_cieZ10nm, nm);

    wx += d65 * cx;
    wy += d65 * cy;
    wz += d65 * cz;
    x += resp * d65 * cx;
    y += resp * d65 * cy;
    z += resp * d65 * cz;
  }
  if (respSum <= 1e-6 || wx <= 1e-6 || wy <= 1e-6 || wz <= 1e-6) return fallback;

  final xc = x * (0.95047 / wx);
  final yc = y * (1.00000 / wy);
  final zc = z * (1.08883 / wz);

  final sr = 3.2404542 * xc - 1.5371385 * yc - 0.4985314 * zc;
  final sg = -0.9692660 * xc + 1.8760108 * yc + 0.0415560 * zc;
  final sb = 0.0556434 * xc - 0.2040259 * yc + 1.0572252 * zc;
  if (math.max(sr, math.max(sg, sb)) <= 1e-6) return fallback;
  return _normalizeLinearSrgbToColor(sr, sg, sb);
}

/// Evaluates 32-band spectral transmission `[0..1]` from an intuitive "emphasized color" filter curve
/// (`y in [0, 1]`, default flat `0.0`). Raising a wavelength passes it (`trans = 1.0`) while
/// physically filtering lower wavelengths (`absorb(λ) = maxY - y(λ)`).
List<double> evalFilterEmphasisTransmission32(Curve1D filterCurve) {
  const numBands = 32;
  const stepNm = 400.0 / (numBands - 1);
  final vals = List<double>.filled(numBands, 0.0);
  var maxY = 0.0;
  for (var i = 0; i < numBands; i++) {
    final nm = 380.0 + i * stepNm;
    final v = evaluateCurvePchip(
      filterCurve,
      nm,
      CurveExtrapolation.horizontalClamp,
      minY: 0.0,
      maxY: 1.0,
    ).clamp(0.0, 1.0);
    vals[i] = v;
    if (v > maxY) maxY = v;
  }
  return List<double>.generate(
    numBands,
    (i) => (1.0 - (maxY - vals[i]).clamp(0.0, 1.0)).clamp(0.0, 1.0),
  );
}

/// Integrates D65 illuminant transmitted through an emphasized-color filter curve against CIE 1931 CMF
/// to compute a filter layer's physical transmitted white-light color (clear/flat filter -> bright white).
Color filterTransmittedBorderColor(Curve1D filterCurve) {
  const numBands = 32;
  const stepNm = 400.0 / (numBands - 1);
  final transBands = evalFilterEmphasisTransmission32(filterCurve);
  double x = 0.0, y = 0.0, z = 0.0;
  double wx = 0.0, wy = 0.0, wz = 0.0;

  for (var i = 0; i < numBands; i++) {
    final nm = 380.0 + i * stepNm;
    final trans = transBands[i];

    final d65 = _sample10nm(_cieD65_10nm, nm);
    final cx = _sample10nm(_cieX10nm, nm);
    final cy = _sample10nm(_cieY10nm, nm);
    final cz = _sample10nm(_cieZ10nm, nm);

    wx += d65 * cx;
    wy += d65 * cy;
    wz += d65 * cz;
    x += trans * d65 * cx;
    y += trans * d65 * cy;
    z += trans * d65 * cz;
  }

  final xc = x * (0.95047 / math.max(wx, 1e-6));
  final yc = y * (1.00000 / math.max(wy, 1e-6));
  final zc = z * (1.08883 / math.max(wz, 1e-6));

  final sr = (3.2404542 * xc - 1.5371385 * yc - 0.4985314 * zc).clamp(0.0, 1.0);
  final sg = (-0.9692660 * xc + 1.8760108 * yc + 0.0415560 * zc).clamp(0.0, 1.0);
  final sb = (0.0556434 * xc - 0.2040259 * yc + 1.0572252 * zc).clamp(0.0, 1.0);
  int toByte(double lin) => (_srgbOetf(lin) * 255.0).round().clamp(0, 255);
  return Color.fromARGB(255, toByte(sr), toByte(sg), toByte(sb));
}

double _srgbOetf(double lin) {
  final c = lin.clamp(0.0, 1.0);
  if (c <= 0.0031308) return 12.92 * c;
  return 1.055 * math.pow(c, 1.0 / 2.4).toDouble() - 0.055;
}

Color _normalizeLinearSrgbToColor(double lr, double lg, double lb) {
  final r = math.max(lr, 0.0);
  final g = math.max(lg, 0.0);
  final b = math.max(lb, 0.0);
  final m = math.max(r, math.max(g, b));
  final scale = m > 1e-6 ? 1.0 / m : 0.0;
  int toByte(double lin) => (_srgbOetf(lin) * 255.0).round().clamp(0, 255);
  return Color.fromARGB(255, toByte(r * scale), toByte(g * scale), toByte(b * scale));
}

/// Maps physical wavelength (380..780 nm) to CIE 1931 calibrated stops in `h in [0, 1]`.
/// Matches `photon_core::spectral::wavelength_to_hue_norm` bit-for-bit.
double wavelengthToHueNorm(double nm) {
  const stops = <(double, double)>[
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
  final w = nm.clamp(380.0, 780.0);
  for (var i = 0; i < stops.length - 1; i++) {
    final (w0, h0) = stops[i];
    final (w1, h1) = stops[i + 1];
    if (w >= w0 && w <= w1) {
      final t = (w - w0) / math.max(w1 - w0, 1e-6);
      return h0 + (h1 - h0) * t;
    }
  }
  return 0.45;
}

/// Maps closed visible-hue parameter `h in [0, 1]` to L1-normalized Linear Rec.2020
/// matching `photon_core::spectral::hue_to_rec2020_pure` bit-for-bit.
List<double> hueToRec2020Pure(double h) {
  const stops = <(double, List<double>)>[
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
  final hc = h.clamp(0.0, 1.0);
  var prgb = stops.first.$2;
  for (var i = 0; i < stops.length - 1; i++) {
    final (h0, c0) = stops[i];
    final (h1, c1) = stops[i + 1];
    if (hc >= h0 && hc <= h1) {
      final t = ((hc - h0) / math.max(h1 - h0, 1e-6)).clamp(0.0, 1.0);
      prgb = [
        c0[0] + (c1[0] - c0[0]) * t,
        c0[1] + (c1[1] - c0[1]) * t,
        c0[2] + (c1[2] - c0[2]) * t,
      ];
      break;
    }
  }
  final recR = math.pow(prgb[0].clamp(0.0, 1.0), 2.2).toDouble();
  final recG = math.pow(prgb[1].clamp(0.0, 1.0), 2.2).toDouble();
  final recB = math.pow(prgb[2].clamp(0.0, 1.0), 2.2).toDouble();
  final l1 = math.max(recR + recG + recB, 1e-6);
  return [recR / l1, recG / l1, recB / l1];
}

/// Maps closed visible-hue parameter `h in [0, 1]` to exact display sRGB Color matching
/// GPU rendering (`photon_core::spectral::hue_norm_to_display_srgb`) 1:1 visually.
Color hueNormToColor(double h) {
  final rec = hueToRec2020Pure(h);
  final recR = rec[0];
  final recG = rec[1];
  final recB = rec[2];

  final sr = 1.6604910 * recR - 0.5876411 * recG - 0.0728499 * recB;
  final sg = -0.1245505 * recR + 1.1328999 * recG - 0.0083494 * recB;
  final sb = -0.0181508 * recR - 0.1005789 * recG + 1.1187297 * recB;
  return _normalizeLinearSrgbToColor(sr, sg, sb);
}

/// Resolves effective `(inhibitionAdjacent, inhibitionCross)` weights for the layer at
/// `layerIndex`, matching `photon_core::schema::resolve_chromogenic_inhibitions`.
(double adj, double cross) resolveChromogenicInhibitions(
  List<LayerItem> layers,
  int layerIndex,
) {
  if (layerIndex < 0 || layerIndex >= layers.length) {
    return (0.0, 0.0);
  }
  final targetLayer = layers[layerIndex];
  final targetCh = targetLayer.chromogenic;
  if (targetCh == null) {
    return (0.0, 0.0);
  }
  if (!targetCh.vDirEnabled) {
    return (
      targetCh.inhibitionAdjacent.clamp(0.0, 1.0),
      targetCh.inhibitionCross.clamp(0.0, 1.0),
    );
  }

  final stack = <ChromogenicLayer>[];
  var targetPos = -1;
  for (var i = 0; i < layers.length; i++) {
    final l = layers[i];
    if (!l.isChromogenic) continue;
    if (i == layerIndex) {
      targetPos = stack.length;
      stack.add(l.chromogenic!);
    } else if (l.visible) {
      stack.add(l.chromogenic!);
    }
  }

  final strength = targetCh.vDirStrength.clamp(0.0, 1.0);
  if (targetPos < 0 || strength <= 1e-6 || stack.length < 2) {
    return (0.0, 0.0);
  }

  List<double> layerOutputVec(ChromogenicLayer ch) {
    final hue = evaluateCurvePchip(
      ch.effectiveCurveB,
      0.0,
      CurveExtrapolation.horizontalClamp,
      minY: 0.0,
      maxY: 1.0,
    ).clamp(0.0, 1.0);
    return hueToRec2020Pure(hue);
  }

  double dot3(List<double> a, List<double> b) =>
      a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

  final aAdj = [0.0, 0.0, 0.0];
  final aCross = [0.0, 0.0, 0.0];
  var hasAdj = false;
  var hasCross = false;
  for (var j = 0; j < stack.length; j++) {
    if (j == targetPos) continue;
    final cj = layerOutputVec(stack[j]);
    if ((j - targetPos).abs() == 1) {
      hasAdj = true;
      aAdj[0] += cj[0];
      aAdj[1] += cj[1];
      aAdj[2] += cj[2];
    } else {
      hasCross = true;
      aCross[0] += cj[0];
      aCross[1] += cj[1];
      aCross[2] += cj[2];
    }
  }
  if (!hasAdj && !hasCross) {
    return (0.0, 0.0);
  }

  final cSelf = layerOutputVec(stack[targetPos]);
  final cMax = math.max(cSelf[0], math.max(cSelf[1], cSelf[2]));
  final target = [
    math.max(cMax - cSelf[0], 0.0),
    math.max(cMax - cSelf[1], 0.0),
    math.max(cMax - cSelf[2], 0.0),
  ];
  final tt = dot3(target, target);

  var wNnlsAdj = 0.0;
  var wNnlsCross = 0.0;
  var err = 1.0;

  if (tt > 1e-10) {
    final aa = dot3(aAdj, aAdj);
    final cc = dot3(aCross, aCross);
    final ac = dot3(aAdj, aCross);
    final at = dot3(aAdj, target);
    final ct = dot3(aCross, target);

    final candidates = <(double, double)>[(0.0, 0.0)];
    if (aa > 1e-10) {
      candidates.add((math.max(at / aa, 0.0), 0.0));
    }
    if (cc > 1e-10) {
      candidates.add((0.0, math.max(ct / cc, 0.0)));
    }
    final det = aa * cc - ac * ac;
    if (det > 1e-10) {
      final wa = (cc * at - ac * ct) / det;
      final wc = (aa * ct - ac * at) / det;
      if (wa >= 0.0 && wc >= 0.0) {
        candidates.add((wa, wc));
      }
    }

    var best = (0.0, 0.0);
    var bestErr2 = double.infinity;
    for (final (wa, wc) in candidates) {
      final rx = wa * aAdj[0] + wc * aCross[0] - target[0];
      final ry = wa * aAdj[1] + wc * aCross[1] - target[1];
      final rz = wa * aAdj[2] + wc * aCross[2] - target[2];
      final err2 = rx * rx + ry * ry + rz * rz;
      if (err2 < bestErr2) {
        bestErr2 = err2;
        best = (wa, wc);
      }
    }

    final m = math.max(best.$1, best.$2);
    if (m > 1e-6) {
      final sStar = [
        best.$1 * aAdj[0] + best.$2 * aCross[0],
        best.$1 * aAdj[1] + best.$2 * aCross[1],
        best.$1 * aAdj[2] + best.$2 * aCross[2],
      ];
      final sNorm = math.sqrt(dot3(sStar, sStar));
      final tNorm = math.sqrt(tt);
      if (sNorm > 1e-6 && tNorm > 1e-6) {
        final cosTheta = (dot3(sStar, target) / (sNorm * tNorm)).clamp(0.0, 1.0);
        err = (math.acos(cosTheta) / (math.pi * 0.5)).clamp(0.0, 1.0);
        wNnlsAdj = (best.$1 / m).clamp(0.0, 1.0);
        wNnlsCross = (best.$2 / m).clamp(0.0, 1.0);
      }
    }
  }

  final tol = targetCh.vDirTolerance.clamp(0.0, 1.0);
  final double gate;
  if (err <= 1e-4) {
    gate = 1.0;
  } else if (tol <= 1e-5) {
    gate = 0.0;
  } else {
    final u = ((tol - 0.5 * err) / math.max(0.75 * err, 0.05)).clamp(0.0, 1.0);
    gate = 0.5 - 0.5 * math.cos(math.pi * u);
  }

  final beta = tol * tol;
  final outAdj = hasAdj
      ? strength * (gate * wNnlsAdj + (1.0 - gate * wNnlsAdj) * beta)
      : 0.0;
  final outCross = hasCross
      ? strength * (gate * wNnlsCross + (1.0 - gate * wNnlsCross) * beta)
      : 0.0;

  return (outAdj.clamp(0.0, 1.0), outCross.clamp(0.0, 1.0));
}

/// Computes a chromogenic layer's output-spectrum border & glow color from its effective
/// Curve B hue at `0.0 EV` softened by `outputSoftness` (instead of input wavelength W).
Color chromogenicOutputBorderColor(ChromogenicLayer ch, Color fallback) {
  final hue = evaluateCurvePchip(
    ch.effectiveCurveB,
    0.0,
    CurveExtrapolation.horizontalClamp,
    minY: 0.0,
    maxY: 1.0,
  ).clamp(0.0, 1.0);
  final rec = hueToRec2020Pure(hue);
  final sr = math.max(1.6604910 * rec[0] - 0.5876411 * rec[1] - 0.0728499 * rec[2], 0.0);
  final sg = math.max(-0.1245505 * rec[0] + 1.1328999 * rec[1] - 0.0083494 * rec[2], 0.0);
  final sb = math.max(-0.0181508 * rec[0] - 0.1005789 * rec[1] + 1.1187297 * rec[2], 0.0);
  final m = math.max(sr, math.max(sg, sb));
  if (m <= 1e-6) return fallback;
  final nr = sr / m;
  final ng = sg / m;
  final nb = sb / m;
  // Reflect outputSoftness smoothly toward neutral D65 white luminescence
  final soft = ch.outputSoftness.clamp(0.0, 1.0);
  final mixW = soft * soft * 0.72;
  final r = nr * (1.0 - mixW) + mixW;
  final g = ng * (1.0 - mixW) + mixW;
  final b = nb * (1.0 - mixW) + mixW;
  return _normalizeLinearSrgbToColor(r, g, b);
}

/// Converts wavelength (380..780nm) to perceptual display sRGB using exact CIE 1931 2-deg CMFs
/// matching `photon_core::spectral::wavelength_to_srgb` bit-for-bit.
Color wavelengthToColor(double nm) {
  final w = nm.clamp(380.0, 780.0);
  final pos = (w - 380.0) / 10.0;
  final i0 = pos.floor().clamp(0, 39);
  final t = pos - i0;
  final x = _cieX10nm[i0] * (1.0 - t) + _cieX10nm[i0 + 1] * t;
  final y = _cieY10nm[i0] * (1.0 - t) + _cieY10nm[i0 + 1] * t;
  final z = _cieZ10nm[i0] * (1.0 - t) + _cieZ10nm[i0 + 1] * t;

  final sr = 3.2404542 * x - 1.5371385 * y - 0.4985314 * z;
  final sg = -0.9692660 * x + 1.8760108 * y + 0.0415560 * z;
  final sb = 0.0556434 * x - 0.2040259 * y + 1.0572252 * z;
  return _normalizeLinearSrgbToColor(sr, sg, sb);
}

/// Complete 380–780 nm CIE 1931 visible spectrum gradient reference (matches the top imaging bar).
final List<Color> visibleSpectrumGradientStops = List<Color>.unmodifiable(
  List<Color>.generate(65, (i) => wavelengthToColor(380.0 + (i / 64.0) * 400.0)),
);

/// Integrates a single `WavelengthSource`'s Tukey window against CIE 1931 CMF + D65 (4 nm step)
/// and returns the normalized perceptual sRGB mixed color (`max == 1.0`).
Color wavelengthSourceMixedColor(WavelengthSource src, Color fallback) {
  const numSamples = 101;
  const stepNm = 400.0 / (numSamples - 1);
  double x = 0.0, y = 0.0, z = 0.0;
  double wx = 0.0, wy = 0.0, wz = 0.0;
  double respSum = 0.0;

  for (var i = 0; i < numSamples; i++) {
    final nm = 380.0 + i * stepNm;
    final w = tukeyWindowAsym(nm, src.wavelengthNm, src.effectiveLeftHalfNm, src.effectiveRightHalfNm, src.softness).clamp(0.0, 1.0);
    respSum += w;

    final d65 = _sample10nm(_cieD65_10nm, nm);
    final cx = _sample10nm(_cieX10nm, nm);
    final cy = _sample10nm(_cieY10nm, nm);
    final cz = _sample10nm(_cieZ10nm, nm);

    wx += d65 * cx;
    wy += d65 * cy;
    wz += d65 * cz;
    x += w * d65 * cx;
    y += w * d65 * cy;
    z += w * d65 * cz;
  }
  if (respSum <= 1e-6 || wx <= 1e-6 || wy <= 1e-6 || wz <= 1e-6) {
    return fallback;
  }

  final xc = x * (0.95047 / wx);
  final yc = y * (1.00000 / wy);
  final zc = z * (1.08883 / wz);

  final sr = 3.2404542 * xc - 1.5371385 * yc - 0.4985314 * zc;
  final sg = -0.9692660 * xc + 1.8760108 * yc + 0.0415560 * zc;
  final sb = 0.0556434 * xc - 0.2040259 * yc + 1.0572252 * zc;
  if (math.max(sr, math.max(sg, sb)) <= 1e-6) return fallback;
  return _normalizeLinearSrgbToColor(sr, sg, sb);
}

/// 17-stop gradient for `toleranceNm` (10..300 nm) using current `wavelengthNm` & `softness`.
List<Color> wavelengthToleranceGradientStops(WavelengthSource src) {
  final fb = wavelengthToColor(src.wavelengthNm);
  return List<Color>.generate(17, (k) {
    final tol = 10.0 + (k / 16.0) * 290.0;
    return wavelengthSourceMixedColor(src.copyWith(toleranceNm: tol), fb);
  });
}

/// 17-stop gradient for `softness` (0.0..1.0) using current `wavelengthNm` & `toleranceNm`.
List<Color> wavelengthSoftnessGradientStops(WavelengthSource src) {
  final fb = wavelengthToColor(src.wavelengthNm);
  return List<Color>.generate(17, (k) {
    final soft = k / 16.0;
    return wavelengthSourceMixedColor(src.copyWith(softness: soft), fb);
  });
}


/// Returns true if [curve] is null or effectively a flat `y == 1.0` sensitivity identity curve.
bool isFlatSensitivityCurve(Curve1D? curve) {
  if (curve == null || curve.points.isEmpty) return true;
  for (final p in curve.points) {
    if ((p.y - 1.0).abs() > 1e-3) return false;
  }
  return true;
}

/// Computes the Tukey-weighted average physical wavelength color across a source's full
/// spectral coverage (including softness feathering) for the sensitivity curve preview button.
Color averageWavelengthColorForCoverage({
  required double centerNm,
  required double leftHalfNm,
  required double rightHalfNm,
  required double softness,
}) {
  final s = softness.clamp(0.0, 1.0);
  final lo = (centerNm - leftHalfNm * (1.0 + s)).clamp(380.0, 780.0).toDouble();
  final hi = (centerNm + rightHalfNm * (1.0 + s)).clamp(380.0, 780.0).toDouble();
  if (hi <= lo + 1e-3) {
    return wavelengthToColor(centerNm);
  }
  const samples = 24;
  var wSum = 0.0;
  var wlSum = 0.0;
  for (var i = 0; i < samples; i++) {
    final nm = lo + (hi - lo) * ((i + 0.5) / samples);
    final w = tukeyWindowAsym(nm, centerNm, leftHalfNm, rightHalfNm, s);
    wSum += w;
    wlSum += w * nm;
  }
  final avgNm = wSum > 1e-6 ? (wlSum / wSum) : 0.5 * (lo + hi);
  return wavelengthToColor(avgNm);
}

/// Computes exact per-layer inhibition weights applied by visible chromogenic layer at
/// [idx] onto every visible chromogenic layer `j`, matching Rust
/// `photon_core::schema::resolve_chromogenic_inhibition_weights` 1:1.
List<double> resolveChromogenicInhibitionWeights(
  List<ChromogenicLayer> chromoLayers,
  int idx,
) {
  final n = chromoLayers.length;
  if (idx < 0 || idx >= n) return List<double>.filled(n, 0.0);
  final cur = chromoLayers[idx];
  if (!cur.vDirEnabled) {
    final adj = cur.inhibitionAdjacent.clamp(0.0, 1.0).toDouble();
    final cross = cur.inhibitionCross.clamp(0.0, 1.0).toDouble();
    return List<double>.generate(n, (j) {
      final d = (j - idx).abs();
      if (d == 0) return 0.0;
      return d == 1 ? adj : cross;
    });
  }

  final strength = cur.vDirStrength.clamp(0.0, 1.0).toDouble();
  if (strength <= 1e-6 || n < 2) return List<double>.filled(n, 0.0);

  List<double> layerOutputVec(ChromogenicLayer layer) {
    final cb = layer.curveBEnabled
        ? layer.resolvedCurveB
        : Curve1D.flatHueExposure(layer.primaryHueNorm);
    final hue = evaluateCurvePchip(
      cb,
      0.0,
      CurveExtrapolation.horizontalClamp,
      minY: 0.0,
      maxY: 1.0,
    ).clamp(0.0, 1.0).toDouble();
    return hueToRec2020Pure(hue);
  }

  double dot3(List<double> a, List<double> b) =>
      a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

  final otherIndices = <int>[for (var j = 0; j < n; j++) if (j != idx) j];
  final otherVecs = <List<double>>[for (final j in otherIndices) layerOutputVec(chromoLayers[j])];
  final mVars = otherIndices.length;

  final cSelf = layerOutputVec(cur);
  final cMax = math.max(cSelf[0], math.max(cSelf[1], cSelf[2]));
  final target = [
    math.max(cMax - cSelf[0], 0.0),
    math.max(cMax - cSelf[1], 0.0),
    math.max(cMax - cSelf[2], 0.0),
  ];
  final tt = dot3(target, target);

  final wNnls = List<double>.filled(mVars, 0.0);
  var err = 1.0;

  if (tt > 1e-10) {
    final lambda = 1e-5 * tt;
    final hMat = List<double>.filled(mVars * mVars, 0.0);
    final gVec = List<double>.filled(mVars, 0.0);
    for (var a = 0; a < mVars; a++) {
      gVec[a] = dot3(otherVecs[a], target);
      for (var b = 0; b < mVars; b++) {
        hMat[a * mVars + b] = dot3(otherVecs[a], otherVecs[b]) + (a == b ? lambda : 0.0);
      }
    }

    final w = List<double>.filled(mVars, 0.0);
    for (var iter = 0; iter < 64; iter++) {
      var maxDelta = 0.0;
      for (var a = 0; a < mVars; a++) {
        final diag = hMat[a * mVars + a];
        if (diag <= 1e-12) continue;
        var off = 0.0;
        for (var b = 0; b < mVars; b++) {
          if (b != a) off += hMat[a * mVars + b] * w[b];
        }
        final newW = math.max((gVec[a] - off) / diag, 0.0);
        final delta = (newW - w[a]).abs();
        if (delta > maxDelta) maxDelta = delta;
        w[a] = newW;
      }
      if (maxDelta < 1e-6) break;
    }

    var maxW = 0.0;
    for (final wk in w) {
      if (wk > maxW) maxW = wk;
    }
    if (maxW > 1e-6) {
      final sStar = [0.0, 0.0, 0.0];
      for (var k = 0; k < mVars; k++) {
        sStar[0] += w[k] * otherVecs[k][0];
        sStar[1] += w[k] * otherVecs[k][1];
        sStar[2] += w[k] * otherVecs[k][2];
      }
      final sNorm = math.sqrt(dot3(sStar, sStar));
      final tNorm = math.sqrt(tt);
      if (sNorm > 1e-6 && tNorm > 1e-6) {
        final cosTheta = (dot3(sStar, target) / (sNorm * tNorm)).clamp(0.0, 1.0).toDouble();
        err = (math.acos(cosTheta) / (math.pi * 0.5)).clamp(0.0, 1.0).toDouble();
        for (var k = 0; k < mVars; k++) {
          wNnls[k] = (w[k] / maxW).clamp(0.0, 1.0).toDouble();
        }
      }
    }
  }

  final tol = cur.vDirTolerance.clamp(0.0, 1.0).toDouble();
  double gate;
  if (err <= 1e-4) {
    gate = 1.0;
  } else if (tol <= 1e-5) {
    gate = 0.0;
  } else {
    final u = ((tol - 0.5 * err) / math.max(0.75 * err, 0.05)).clamp(0.0, 1.0).toDouble();
    gate = 0.5 - 0.5 * math.cos(math.pi * u);
  }

  final beta = tol * tol;
  final out = List<double>.filled(n, 0.0);
  for (var k = 0; k < mVars; k++) {
    final origJ = otherIndices[k];
    final wPure = gate * wNnls[k];
    out[origJ] = (strength * (wPure + (1.0 - wPure) * beta)).clamp(0.0, 1.0).toDouble();
  }
  return out;
}


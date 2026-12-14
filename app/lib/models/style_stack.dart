import 'dart:math' as math;
import 'dart:ui' show Color;

import 'curve_math.dart';
import 'edit_document.dart';
import 'spectral_init.dart';

/// Immutable configuration for a single unified Style card in the Style stack.
/// Combines wavelength & luminance selection (with asymmetric tolerance & softness)
/// together with Color Purify, Lightplate Texture (Vividness / Fade), Color Enhance, and Color Warp.
class StyleCardItem {
  const StyleCardItem({
    required this.id,
    this.orderIndex = 0,
    this.collapsed = false,
    this.enabled = true,
    this.wavelengthNm = 495.0,
    this.wavelengthTolLeft = 32.0,
    this.wavelengthTolRight = 32.0,
    this.wavelengthAsym = false,
    this.wavelengthSoftness = 0.72,
    this.lumaEv = 0.8,
    this.lumaRangeLeft = 0.8,
    this.lumaRangeRight = 0.8,
    this.lumaAsym = false,
    this.lumaSoftness = 0.78,
    this.purifyStrength = 0.0,
    this.vividness = 0.0,
    this.vividnessColorBias = 0.35,
    this.fade = 0.0,
    this.fadeColorBias = 0.35,
    this.enhance = 0.0,
    this.hueShift = 0.0,
    this.textureControlCurve = kDefaultTextureActivationCurve,
    this.textureControlEnabled = true,
  });

  final String id;

  /// Creation order index used for default display name (`风格0`, `风格1`, ... / `Style 0`, `Style 1`, ...).
  final int orderIndex;
  final bool collapsed;
  final bool enabled;

  /// Selected center wavelength in nm (`[380.0, 780.0]`).
  final double wavelengthNm;

  /// Left half-width wavelength tolerance in nm (`>= 8.0`).
  final double wavelengthTolLeft;

  /// Right half-width wavelength tolerance in nm (`>= 8.0`).
  final double wavelengthTolRight;

  /// Whether left/right wavelength tolerances are decoupled (asymmetric mode).
  final bool wavelengthAsym;

  /// Wavelength selection window softness (`[0.0, 1.0]`).
  final double wavelengthSoftness;

  /// Luminance center in log2 EV relative to mid-grey.
  final double lumaEv;

  /// Left (darker) half-width luminance tolerance in EV (`>= 0.15`).
  final double lumaRangeLeft;

  /// Right (brighter) half-width luminance tolerance in EV (`>= 0.15`).
  final double lumaRangeRight;

  /// Whether left/right luminance tolerances are decoupled (asymmetric mode).
  final bool lumaAsym;

  /// Luminance selection window softness (`[0.0, 1.0]`).
  final double lumaSoftness;

  /// Color Purify strength (`[0.0, 1.0]`, default `0.0`); also scales max WB deviation for texture controls.
  final double purifyStrength;

  /// Lightplate Texture vividness / color development control (`[0.0, 1.0]`, default `0.0`).
  final double vividness;

  /// Vividness color-bias degree toward selected wavelength (`[0.0, 1.0]`, default `0.35`).
  final double vividnessColorBias;

  /// Lightplate Texture fade / desaturation control (`[0.0, 1.0]`, default `0.0`).
  final double fade;

  /// Fade color-bias degree toward selected wavelength (`[0.0, 1.0]`, default `0.35`).
  final double fadeColorBias;

  /// Color Enhance signed energy (`[-1.0, +1.0]`, default `0.0`).
  final double enhance;

  /// Color Warp circular hue shift (`[-0.5, +0.5]`, default `0.0`; `±0.5` warps to complementary/opposite color).
  final double hueShift;

  /// Texture Control curve (`x in [0, 1]` fine->solid, `y in [0, 2]`, default flat `y = 1.0`).
  final Curve1D textureControlCurve;

  /// Fluorescent toggle enabling/bypassing the Texture Control curve.
  final bool textureControlEnabled;

  bool get hasActiveTextureControl =>
      textureControlEnabled &&
      textureControlCurve.points.any((p) => (p.y - 1.0).abs() > 1e-4);

  /// Effective full-width wavelength tolerance FWHM in nm.
  double get wavelengthTol => (wavelengthTolLeft + wavelengthTolRight).clamp(16.0, 400.0).toDouble();

  /// Effective full-width luminance window span in EV.
  double get lumaRange => (lumaRangeLeft + lumaRangeRight).clamp(0.3, 24.0).toDouble();

  StyleCardItem copyWith({
    String? id,
    int? orderIndex,
    bool? collapsed,
    bool? enabled,
    double? wavelengthNm,
    double? wavelengthTolLeft,
    double? wavelengthTolRight,
    bool? wavelengthAsym,
    double? wavelengthSoftness,
    double? lumaEv,
    double? lumaRangeLeft,
    double? lumaRangeRight,
    bool? lumaAsym,
    double? lumaSoftness,
    double? purifyStrength,
    double? vividness,
    double? vividnessColorBias,
    double? fade,
    double? fadeColorBias,
    double? enhance,
    double? hueShift,
    Curve1D? textureControlCurve,
    bool? textureControlEnabled,
  }) =>
      StyleCardItem(
        id: id ?? this.id,
        orderIndex: orderIndex ?? this.orderIndex,
        collapsed: collapsed ?? this.collapsed,
        enabled: enabled ?? this.enabled,
        wavelengthNm: wavelengthNm ?? this.wavelengthNm,
        wavelengthTolLeft: wavelengthTolLeft ?? this.wavelengthTolLeft,
        wavelengthTolRight: wavelengthTolRight ?? this.wavelengthTolRight,
        wavelengthAsym: wavelengthAsym ?? this.wavelengthAsym,
        wavelengthSoftness: wavelengthSoftness ?? this.wavelengthSoftness,
        lumaEv: lumaEv ?? this.lumaEv,
        lumaRangeLeft: lumaRangeLeft ?? this.lumaRangeLeft,
        lumaRangeRight: lumaRangeRight ?? this.lumaRangeRight,
        lumaAsym: lumaAsym ?? this.lumaAsym,
        lumaSoftness: lumaSoftness ?? this.lumaSoftness,
        purifyStrength: purifyStrength ?? this.purifyStrength,
        vividness: vividness ?? this.vividness,
        vividnessColorBias: vividnessColorBias ?? this.vividnessColorBias,
        fade: fade ?? this.fade,
        fadeColorBias: fadeColorBias ?? this.fadeColorBias,
        enhance: enhance ?? this.enhance,
        hueShift: hueShift ?? this.hueShift,
        textureControlCurve: textureControlCurve ?? this.textureControlCurve,
        textureControlEnabled: textureControlEnabled ?? this.textureControlEnabled,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'order_index': orderIndex,
        'collapsed': collapsed,
        'enabled': enabled,
        'wavelength_nm': wavelengthNm,
        'wavelength_tol_left': wavelengthTolLeft,
        'wavelength_tol_right': wavelengthTolRight,
        'wavelength_asym': wavelengthAsym,
        'wavelength_softness': wavelengthSoftness,
        'luma_ev': lumaEv,
        'luma_range_left': lumaRangeLeft,
        'luma_range_right': lumaRangeRight,
        'luma_asym': lumaAsym,
        'luma_softness': lumaSoftness,
        'purify_strength': purifyStrength,
        'vividness': vividness,
        'vividness_color_bias': vividnessColorBias,
        'fade': fade,
        'fade_color_bias': fadeColorBias,
        'enhance': enhance,
        'hue_shift': hueShift,
        'texture_control_curve': textureControlCurve.toJson(),
        'texture_control_enabled': textureControlEnabled,
      };

  factory StyleCardItem.fromJson(Map<String, dynamic> json) => StyleCardItem(
        id: json['id'] as String? ?? 'style_${DateTime.now().microsecondsSinceEpoch}',
        orderIndex: (json['order_index'] as num?)?.toInt() ?? 0,
        collapsed: json['collapsed'] as bool? ?? false,
        enabled: json['enabled'] as bool? ?? true,
        wavelengthNm: ((json['wavelength_nm'] as num?)?.toDouble() ?? 495.0).clamp(380.0, 780.0),
        wavelengthTolLeft:
            ((json['wavelength_tol_left'] as num?)?.toDouble() ?? 32.0).clamp(8.0, 400.0),
        wavelengthTolRight:
            ((json['wavelength_tol_right'] as num?)?.toDouble() ?? 32.0).clamp(8.0, 400.0),
        wavelengthAsym: json['wavelength_asym'] as bool? ?? false,
        wavelengthSoftness:
            ((json['wavelength_softness'] as num?)?.toDouble() ?? 0.72).clamp(0.0, 1.0),
        lumaEv: ((json['luma_ev'] as num?)?.toDouble() ?? 0.8).clamp(-6.0, 6.0),
        lumaRangeLeft:
            ((json['luma_range_left'] as num?)?.toDouble() ?? 0.8).clamp(0.15, 12.0),
        lumaRangeRight:
            ((json['luma_range_right'] as num?)?.toDouble() ?? 0.8).clamp(0.15, 12.0),
        lumaAsym: json['luma_asym'] as bool? ?? false,
        lumaSoftness:
            ((json['luma_softness'] as num?)?.toDouble() ?? 0.78).clamp(0.0, 1.0),
        purifyStrength: ((json['purify_strength'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 1.0),
        vividness: ((json['vividness'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 1.0),
        vividnessColorBias:
            ((json['vividness_color_bias'] as num?)?.toDouble() ?? 0.35).clamp(0.0, 1.0),
        fade: ((json['fade'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 1.0),
        fadeColorBias: ((json['fade_color_bias'] as num?)?.toDouble() ?? 0.35).clamp(0.0, 1.0),
        enhance: ((json['enhance'] as num?)?.toDouble() ?? 0.0).clamp(-1.0, 1.0),
        hueShift: ((json['hue_shift'] as num?)?.toDouble() ?? 0.0).clamp(-0.5, 0.5),
        textureControlCurve: json['texture_control_curve'] != null
            ? Curve1D.fromJson(json['texture_control_curve'] as Map<String, dynamic>).sanitized(
                xMin: 0.0,
                xMax: 1.0,
                minY: 0.0,
                maxY: 2.0,
              )
            : kDefaultTextureActivationCurve,
        textureControlEnabled: (json['texture_control_enabled'] as bool?) ?? true,
      );
}

/// Lightweight downsampled proxy of the base "Sensory (感光)" render result.
/// All Style cards read colors & luminance strictly from this immutable reference image so
/// upstream style modifications never shift downstream color selections.
class StyleBaseProxy {
  const StyleBaseProxy({
    required this.pixelsLinRgb,
    this.width = 0,
    this.height = 0,
  });

  /// Flattened `[r0, g0, b0, r1, g1, b1, ...]` in linear sRGB `[0, 1+]`, typically ~256-576 pixels.
  final List<double> pixelsLinRgb;
  final int width;
  final int height;

  int get pixelCount => pixelsLinRgb.length ~/ 3;

  int get effectiveWidth {
    final n = pixelCount;
    if (n <= 0) return 0;
    if (width > 0 && height > 0 && width * height <= n) return width;
    return math.max(1, math.sqrt(n).floor());
  }

  int get effectiveHeight {
    final n = pixelCount;
    if (n <= 0) return 0;
    if (width > 0 && height > 0 && width * height <= n) return height;
    final w = effectiveWidth;
    return math.max(1, n ~/ w);
  }

  /// Dynamically computes the full image's real luminance EV range `[minEv, maxEv]`
  /// from all sampled pixels (0.5%..99.5% bounds with ±0.25 EV safety margin, clamped to [-6, +6]).
  ({double minEv, double maxEv, double fullSpanEv}) get lumaBoundsEv {
    final n = pixelCount;
    if (n <= 0) {
      return (minEv: -3.5, maxEv: 3.5, fullSpanEv: 7.0);
    }
    final evs = <double>[];
    for (var i = 0; i < n; i++) {
      final r = math.max(pixelsLinRgb[i * 3], 0.0);
      final g = math.max(pixelsLinRgb[i * 3 + 1], 0.0);
      final b = math.max(pixelsLinRgb[i * 3 + 2], 0.0);
      final y = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(1e-4, 64.0);
      evs.add((math.log(y / 0.184) / math.ln2).clamp(-6.0, 6.0));
    }
    evs.sort();
    final loIdx = (evs.length * 0.005).floor().clamp(0, evs.length - 1);
    final hiIdx = (evs.length * 0.995).ceil().clamp(0, evs.length - 1);
    var minEv = (evs[loIdx] - 0.25).clamp(-6.0, 5.0);
    var maxEv = (evs[hiIdx] + 0.25).clamp(-5.0, 6.0);
    if (maxEv - minEv < 1.0) {
      final mid = 0.5 * (minEv + maxEv);
      minEv = (mid - 0.5).clamp(-6.0, 5.0);
      maxEv = (mid + 0.5).clamp(-5.0, 6.0);
    }
    return (
      minEv: double.parse(minEv.toStringAsFixed(2)),
      maxEv: double.parse(maxEv.toStringAsFixed(2)),
      fullSpanEv: math.max(maxEv - minEv, 1.0),
    );
  }

  /// Synthetic neutral + color-checker proxy used before an image proxy is extracted.
  static StyleBaseProxy syntheticFallback() {
    final out = <double>[];
    const lumaLevels = [0.04, 0.12, 0.184, 0.38, 0.72];
    const hues = <List<double>>[
      [1.0, 1.0, 1.0],
      [1.0, 0.18, 0.18],
      [1.0, 0.72, 0.18],
      [0.25, 0.92, 0.22],
      [0.18, 0.86, 0.92],
      [0.22, 0.34, 1.0],
      [0.88, 0.24, 0.92],
    ];
    for (final lv in lumaLevels) {
      for (final h in hues) {
        out.add(h[0] * lv);
        out.add(h[1] * lv);
        out.add(h[2] * lv);
      }
    }
    return StyleBaseProxy(pixelsLinRgb: out);
  }
}

double _linToSrgbChannel(double c) {
  final v = c.clamp(0.0, 1.0).toDouble();
  return v <= 0.0031308 ? 12.92 * v : (1.055 * math.pow(v, 1.0 / 2.4).toDouble() - 0.055);
}

// Precomputed pure-chromaticity sRGB table of wavelengthToColor(380..700 nm, 2 nm step)
// so style eyedropper wavelength picking is the exact perceptual inverse of wavelengthToColor().
final List<List<double>> _kSpectralChromaLut = List<List<double>>.unmodifiable(
  List<List<double>>.generate(161, (i) {
    final nm = 380.0 + i * 2.0;
    final c = wavelengthToColor(nm);
    final minC = math.min(c.r, math.min(c.g, c.b));
    final pr = math.max(0.0, c.r - minC);
    final pg = math.max(0.0, c.g - minC);
    final pb = math.max(0.0, c.b - minC);
    final norm = math.sqrt(pr * pr + pg * pg + pb * pb);
    if (norm <= 1e-6) return const [1.0, 0.0, 0.0];
    return [pr / norm, pg / norm, pb / norm];
  }),
);

/// Converts a linear sRGB triplet into `(dominantWavelengthNm, chroma, lumaEv)` for Style picking.
/// Uses perceptual sRGB chromaticity matched directly against the CIE 1931 `wavelengthToColor`
/// spectrum so sampled colors (e.g. yellow banana) match the exact displayed wavelength color.
(double nm, double chroma, double lumaEv) linearRgbToStylePick(double r, double g, double b) {
  final rr = math.max(r, 0.0);
  final gg = math.max(g, 0.0);
  final bb = math.max(b, 0.0);
  final luma = (0.2126 * rr + 0.7152 * gg + 0.0722 * bb).clamp(1e-4, 16.0);
  final lumaEv = (math.log(luma / 0.184) / math.ln2).clamp(-6.0, 6.0);

  // Normalize exposure before perceptual sRGB conversion so bright/dark pixels of the same hue
  // always map to the identical perceptual chromaticity.
  final peakLin = math.max(rr, math.max(gg, bb));
  final scale = peakLin > 1.0 ? (1.0 / peakLin) : 1.0;
  final sr = _linToSrgbChannel(rr * scale);
  final sg = _linToSrgbChannel(gg * scale);
  final sb = _linToSrgbChannel(bb * scale);

  final maxS = math.max(sr, math.max(sg, sb));
  final minS = math.min(sr, math.min(sg, sb));
  final delta = maxS - minS;
  final chroma = maxS > 1e-6 ? (delta / maxS).clamp(0.0, 1.0).toDouble() : 0.0;
  if (delta <= 1e-5) {
    return (560.0, 0.0, lumaEv);
  }

  final pr = sr - minS;
  final pg = sg - minS;
  final pb = sb - minS;
  final pNorm = math.sqrt(pr * pr + pg * pg + pb * pb);
  final ur = pr / pNorm;
  final ug = pg / pNorm;
  final ub = pb / pNorm;

  var bestIdx = 0;
  var bestDot = -2.0;
  for (var i = 0; i < _kSpectralChromaLut.length; i++) {
    final v = _kSpectralChromaLut[i];
    final d = ur * v[0] + ug * v[1] + ub * v[2];
    if (d > bestDot) {
      bestDot = d;
      bestIdx = i;
    }
  }
  double bestNm = 380.0 + bestIdx * 2.0;
  if (bestIdx > 0 && bestIdx < _kSpectralChromaLut.length - 1) {
    final vL = _kSpectralChromaLut[bestIdx - 1];
    final vR = _kSpectralChromaLut[bestIdx + 1];
    final dL = ur * vL[0] + ug * vL[1] + ub * vL[2];
    final dR = ur * vR[0] + ug * vR[1] + ub * vR[2];
    final denom = 2.0 * (dL - 2.0 * bestDot + dR);
    if (denom.abs() > 1e-7) {
      final frac = ((dL - dR) / denom).clamp(-0.5, 0.5).toDouble();
      bestNm += frac * 2.0;
    }
  }
  return (bestNm.clamp(380.0, 780.0), chroma, lumaEv);
}

// ============================================================================
// Bounded LRU Caches for Real-Time Style Slider Dragging & Track Visualization
// ============================================================================

T? _lruGet<T>(Map<String, T> cache, String key) {
  final v = cache.remove(key);
  if (v != null) {
    cache[key] = v;
  }
  return v;
}

void _lruPut<T>(Map<String, T> cache, String key, T value, int maxEntries) {
  cache.remove(key);
  if (cache.length >= maxEntries) {
    cache.remove(cache.keys.first);
  }
  cache[key] = value;
}

String _proxySignature(StyleBaseProxy proxy) =>
    '${identityHashCode(proxy)}:${proxy.pixelsLinRgb.length}';

String _layersFullSignature(List<LayerItem> layers) {
  final sb = StringBuffer();
  for (final l in layers) {
    if (!l.visible) continue;
    if (l.filter != null) {
      sb.write('F:');
      for (final p in l.filter!.filterCurve.points) {
        sb..write(p.x.toStringAsFixed(1))..write(',')..write(p.y.toStringAsFixed(3))..write(';');
      }
      sb.write('|');
    } else if (l.chromogenic != null) {
      final c = l.chromogenic!;
      sb
        ..write('C:')
        ..write(c.absorption.toStringAsFixed(4))
        ..write(',')
        ..write(c.strayLightTolerance.toStringAsFixed(4))
        ..write(',')
        ..write(c.strayLightPermeability.toStringAsFixed(4))
        ..write(',')
        ..write(c.gain.toStringAsFixed(4))
        ..write(',')
        ..write(c.outputSoftness.toStringAsFixed(4))
        ..write(',')
        ..write(c.vDirEnabled ? '1' : '0')
        ..write(',')
        ..write(c.vDirStrength.toStringAsFixed(4))
        ..write(',')
        ..write(c.vDirTolerance.toStringAsFixed(4))
        ..write(',')
        ..write(c.inhibitionSelf.toStringAsFixed(4))
        ..write(',')
        ..write(c.inhibitionAdjacent.toStringAsFixed(4))
        ..write(',')
        ..write(c.inhibitionCross.toStringAsFixed(4))
        ..write(',')
        ..write(c.inhibitionTolerance.toStringAsFixed(4))
        ..write(',')
        ..write(c.curveAEnabled ? '1' : '0')
        ..write(',')
        ..write(c.curveBEnabled ? '1' : '0')
        ..write(';');
      for (final s in c.sources) {
        sb
          ..write(s.wavelengthNm.toStringAsFixed(2))
          ..write(',')
          ..write(s.effectiveLeftHalfNm.toStringAsFixed(2))
          ..write(',')
          ..write(s.effectiveRightHalfNm.toStringAsFixed(2))
          ..write(',')
          ..write(s.softness.toStringAsFixed(3))
          ..write(';');
      }
      if (c.curveAEnabled) {
        final pts = c.curveA.points;
        sb.write('A${pts.length}:');
        final step = pts.length > 16 ? (pts.length ~/ 12) : 1;
        for (var i = 0; i < pts.length; i += step) {
          sb..write(pts[i].x.toStringAsFixed(2))..write(',')..write(pts[i].y.toStringAsFixed(3))..write(';');
        }
        if (pts.isNotEmpty) {
          sb..write(pts.last.x.toStringAsFixed(2))..write(',')..write(pts.last.y.toStringAsFixed(3))..write(';');
        }
      }
      if (c.curveBEnabled) {
        final pts = c.curveB.points;
        sb.write('B${pts.length}:');
        final step = pts.length > 16 ? (pts.length ~/ 12) : 1;
        for (var i = 0; i < pts.length; i += step) {
          sb..write(pts[i].x.toStringAsFixed(2))..write(',')..write(pts[i].y.toStringAsFixed(3))..write(';');
        }
        if (pts.isNotEmpty) {
          sb..write(pts.last.x.toStringAsFixed(2))..write(',')..write(pts.last.y.toStringAsFixed(3))..write(';');
        }
      }
      sb.write('|');
    }
  }
  return sb.toString();
}

final Map<String, double> _proxyMatchCache = <String, double>{};
final Map<String, ({List<double> posW, List<double> compW, double coverage})> _hueWeightsAsymCache =
    <String, ({List<double> posW, List<double> compW, double coverage})>{};
final Map<String, _PurifyEndpointSolution?> _purifyEndpointCache = <String, _PurifyEndpointSolution?>{};
final Map<String, ({List<double> adjStar, List<double> crossStar})> _textureVivEndpointCache =
    <String, ({List<double> adjStar, List<double> crossStar})>{};
final Map<String, List<double>> _textureFadeEndpointCache = <String, List<double>>{};
final Map<String, List<Color>> _purifyTrackCache = <String, List<Color>>{};
final Map<String, List<Color>> _enhanceTrackCache = <String, List<Color>>{};
final Map<String, List<Color>> _warpTrackCache = <String, List<Color>>{};

/// Computes the exact pixel selection weight `[0, 1]` on the immutable base proxy for a Color Enhance card.
double _colorEnhanceProxyMatchStrength(StyleCardItem card, StyleBaseProxy proxy) {
  final n = proxy.pixelCount;
  if (n <= 0) return 0.5;
  final key = '${_proxySignature(proxy)}|'
      '${card.wavelengthNm.toStringAsFixed(2)}:${card.wavelengthTolLeft.toStringAsFixed(2)}:'
      '${card.wavelengthTolRight.toStringAsFixed(2)}:${card.wavelengthSoftness.toStringAsFixed(3)}|'
      '${card.lumaEv.toStringAsFixed(3)}:${card.lumaRangeLeft.toStringAsFixed(3)}:'
      '${card.lumaRangeRight.toStringAsFixed(3)}:${card.lumaSoftness.toStringAsFixed(3)}';
  final cached = _lruGet(_proxyMatchCache, key);
  if (cached != null) return cached;
  var weightSum = 0.0;
  for (var i = 0; i < n; i++) {
    final r = proxy.pixelsLinRgb[i * 3];
    final g = proxy.pixelsLinRgb[i * 3 + 1];
    final b = proxy.pixelsLinRgb[i * 3 + 2];
    final (nm, chroma, ev) = linearRgbToStylePick(r, g, b);
    if (chroma < 0.06) continue;
    final wlW = tukeyWindowAsym(
      nm,
      card.wavelengthNm,
      card.wavelengthTolLeft,
      card.wavelengthTolRight,
      card.wavelengthSoftness,
    );
    if (wlW <= 1e-4) continue;
    final lumaW = tukeyWindowAsym(
      ev,
      card.lumaEv,
      card.lumaRangeLeft,
      card.lumaRangeRight,
      card.lumaSoftness,
    );
    weightSum += wlW * lumaW * chroma;
  }
  final res = (weightSum / math.max(n * 0.08, 1.0)).clamp(0.0, 1.0).toDouble();
  _lruPut(_proxyMatchCache, key, res, 48);
  return res;
}

/// Evaluates how strongly each chromogenic layer aligns with `targetNm ± targetTol`
/// vs its complementary opposite, strictly using the immutable `baseLayers` spectral geometry.
({List<double> posW, List<double> compW, double coverage}) _computeLayerHueWeightsAsym(
  List<LayerItem> baseLayers,
  double targetNm,
  double leftHalfNm,
  double rightHalfNm,
  double softness,
) {
  final cacheKey = '${_layersFullSignature(baseLayers)}|'
      '${targetNm.toStringAsFixed(2)}:${leftHalfNm.toStringAsFixed(2)}:'
      '${rightHalfNm.toStringAsFixed(2)}:${softness.toStringAsFixed(3)}';
  final cached = _lruGet(_hueWeightsAsymCache, cacheKey);
  if (cached != null) return cached;
  final result = _computeLayerHueWeightsAsymUncached(
    baseLayers,
    targetNm,
    leftHalfNm,
    rightHalfNm,
    softness,
  );
  _lruPut(_hueWeightsAsymCache, cacheKey, result, 64);
  return result;
}

({List<double> posW, List<double> compW, double coverage}) _computeLayerHueWeightsAsymUncached(
  List<LayerItem> baseLayers,
  double targetNm,
  double leftHalfNm,
  double rightHalfNm,
  double softness,
) {
  final chromoLayers = baseLayers.where((l) => l.chromogenic != null).toList();
  final k = chromoLayers.length;
  if (k == 0) return (posW: const [], compW: const [], coverage: 0.0);

  const nBands = 81;
  final posW = List<double>.filled(k, 0.0);
  final compW = List<double>.filled(k, 0.0);
  final selTarget = List<double>.generate(nBands, (b) {
    final nm = 380.0 + (400.0 * b) / (nBands - 1);
    return tukeyWindowAsym(nm, targetNm, leftHalfNm, rightHalfNm, softness) *
        visualVisibilityAtNm(nm);
  });
  final targetSum = selTarget.fold<double>(0.0, (a, b) => a + b);
  if (targetSum <= 1e-5) {
    return (posW: posW, compW: compW, coverage: 0.0);
  }

  final targetHue = wavelengthToHueNorm(targetNm);
  final targetRec = hueToRec2020Pure(targetHue);
  var totalCovered = 0.0;
  for (var i = 0; i < k; i++) {
    final ch = chromoLayers[i].chromogenic!;
    var inBand = 0.0;
    for (var b = 0; b < nBands; b++) {
      final nm = 380.0 + (400.0 * b) / (nBands - 1);
      var miss = 1.0;
      for (final src in ch.sources) {
        miss *= (1.0 -
            tukeyWindowAsym(
              nm,
              src.wavelengthNm,
              src.effectiveLeftHalfNm,
              src.effectiveRightHalfNm,
              src.softness,
            ));
      }
      inBand += selTarget[b] * (1.0 - miss).clamp(0.0, 1.0);
    }
    final cov = (inBand / targetSum).clamp(0.0, 1.0).toDouble();
    posW[i] = cov;
    totalCovered += cov;

    final emitHue = ch.curveBEnabled
        ? evaluateCurvePchip(ch.curveB, 0.0, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
        : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
    final rec = hueToRec2020Pure(emitHue);
    final dot = targetRec[0] * rec[0] + targetRec[1] * rec[1] + targetRec[2] * rec[2];
    final tN = math.sqrt(targetRec[0] * targetRec[0] + targetRec[1] * targetRec[1] + targetRec[2] * targetRec[2]);
    final rN = math.sqrt(rec[0] * rec[0] + rec[1] * rec[1] + rec[2] * rec[2]);
    final cosA = (tN > 1e-6 && rN > 1e-6) ? (dot / (tN * rN)).clamp(0.0, 1.0).toDouble() : 0.0;
    compW[i] = ((1.0 - cosA) * (1.0 - cov)).clamp(0.0, 1.0).toDouble();
  }
  return (posW: posW, compW: compW, coverage: totalCovered.clamp(0.0, 1.0).toDouble());
}

({List<double> posW, List<double> compW, double coverage}) _computeLayerHueWeights(
  List<LayerItem> baseLayers,
  double targetNm,
  double targetTol,
) {
  final chromoLayers = baseLayers.where((l) => l.chromogenic != null).toList();
  final k = chromoLayers.length;
  if (k == 0) {
    return (posW: const [], compW: const [], coverage: 0.0);
  }
  final targetRec = hueToRec2020Pure(wavelengthToHueNorm(targetNm));
  final tNorm = math.sqrt(
    targetRec[0] * targetRec[0] + targetRec[1] * targetRec[1] + targetRec[2] * targetRec[2],
  );
  final tUnit = [
    targetRec[0] / math.max(tNorm, 1e-6),
    targetRec[1] / math.max(tNorm, 1e-6),
    targetRec[2] / math.max(tNorm, 1e-6),
  ];

  final posW = List<double>.filled(k, 0.0);
  final compW = List<double>.filled(k, 0.0);
  var maxOverlap = 0.0;

  for (var i = 0; i < k; i++) {
    final ch = chromoLayers[i].chromogenic!;
    var overlap = 0.0;
    var winArea = 0.0;
    for (var s = 0; s < 40; s++) {
      final nm = 380.0 + (400.0 * (s + 0.5)) / 40.0;
      final selW = tukeyWindow(nm, targetNm, targetTol, 0.72);
      if (selW <= 1e-4) continue;
      winArea += selW;
      var miss = 1.0;
      for (final src in ch.sources) {
        miss *= (1.0 - tukeyWindow(nm, src.wavelengthNm, src.toleranceNm, src.softness));
      }
      overlap += selW * (1.0 - miss);
    }
    final specMatch = winArea > 1e-5 ? (overlap / winArea).clamp(0.0, 1.0) : 0.0;

    final emitHue = ch.curveBEnabled
        ? evaluateCurvePchip(
            ch.curveB,
            0.0,
            CurveExtrapolation.horizontalClamp,
            minY: 0.0,
            maxY: 1.0,
          )
        : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
    final emitRec = hueToRec2020Pure(emitHue);
    final eNorm = math.sqrt(
      emitRec[0] * emitRec[0] + emitRec[1] * emitRec[1] + emitRec[2] * emitRec[2],
    );
    final dot = (tUnit[0] * emitRec[0] + tUnit[1] * emitRec[1] + tUnit[2] * emitRec[2]) /
        math.max(eNorm, 1e-6);

    final p = (specMatch * math.max(dot, 0.0)).clamp(0.0, 1.0);
    posW[i] = p;
    if (p > maxOverlap) maxOverlap = p;

    final c = ((1.0 - specMatch) * math.max(0.75 - dot, 0.0) / 0.75).clamp(0.0, 1.0);
    compW[i] = c;
  }

  final maxP = posW.fold<double>(0.0, math.max);
  final maxC = compW.fold<double>(0.0, math.max);
  if (maxP > 1e-4) {
    for (var i = 0; i < k; i++) {
      posW[i] = (posW[i] / maxP).clamp(0.0, 1.0);
    }
  }
  if (maxC > 1e-4) {
    for (var i = 0; i < k; i++) {
      compW[i] = (compW[i] / maxC).clamp(0.0, 1.0);
    }
  }
  return (posW: posW, compW: compW, coverage: maxOverlap);
}

/// Smoothly evaluates how strictly a chromogenic layer's visible spectral sources fall
/// inside `[targetNm ± targetTol/2]`, returning a continuous C1 weight in `[0.0, 1.0]`.
/// Layers whose primary visible band lies outside the selection stay strictly `0.0`,
/// while qualifying layers ramp smoothly as tolerance increases (eliminating binary cliffs).
double _layerStrictWavelengthWeight(
  ChromogenicLayer ch,
  double targetNm,
  double targetTol,
) {
  if (ch.sources.isEmpty) return 0.0;
  var inEnergy = 0.0;
  var totEnergy = 0.0;
  for (var b = 0; b < 40; b++) {
    final nm = 380.0 + (400.0 * (b + 0.5)) / 40.0;
    final vis = visualVisibilityAtNm(nm);
    if (vis <= 1e-4) continue;
    var miss = 1.0;
    for (final src in ch.sources) {
      miss *= (1.0 - tukeyWindow(nm, src.wavelengthNm, src.toleranceNm, src.softness));
    }
    final e = (1.0 - miss).clamp(0.0, 1.0) * vis;
    if (e <= 1e-5) continue;
    totEnergy += e;
    final selW = tukeyWindow(nm, targetNm, math.max(targetTol, 16.0), 0.72);
    inEnergy += e * selW;
  }
  if (totEnergy <= 1e-5 || inEnergy <= 1e-5) return 0.0;
  final inFrac = (inEnergy / totEnergy).clamp(0.0, 1.0);
  // Gentle out-of-range guard: layers with <= 22% of their visible band inside selection stay untouched.
  // Above 22%, ramp C1-smoothly to full weight as coverage reaches 92% for soft progressive transitions.
  if (inFrac <= 0.22) return 0.0;
  final u = ((inFrac - 0.22) / 0.70).clamp(0.0, 1.0);
  return u * u * (3.0 - 2.0 * u);
}

// ============================================================================
// High-Precision Analytical Curve Stacking & Editable Control-Point Fitting
// ============================================================================

const int _kDenseCurveSamples = 129;
const int _kPreviewCurveSamples = 65;

List<double> _sampleDenseCurveA(ChromogenicLayer ch) {
  final base = ch.curveAEnabled ? ch.curveA : Curve1D.linearExposureIdentity();
  return List<double>.generate(_kDenseCurveSamples, (i) {
    final x = -6.0 + (12.0 * i) / (_kDenseCurveSamples - 1);
    return evaluateCurvePchip(base, x, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0);
  });
}

List<double> _sampleDenseUnwrappedCurveB(ChromogenicLayer ch) {
  final fallbackHue = wavelengthToHueNorm(
    ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0,
  );
  final base = ch.curveBEnabled ? ch.curveB : Curve1D.flatHueExposure(fallbackHue);
  // Unwrap control points before sampling so existing wrapped curves stay continuous
  final sorted = List<CurvePoint>.from(base.points)..sort((a, b) => a.x.compareTo(b.x));
  final unwrappedPts = <CurvePoint>[];
  for (var i = 0; i < sorted.length; i++) {
    var y = ((sorted[i].y % 1.0) + 1.0) % 1.0;
    if (i > 0) {
      final prev = unwrappedPts[i - 1].y;
      while (y - prev > 0.5) {
        y -= 1.0;
      }
      while (y - prev < -0.5) {
        y += 1.0;
      }
    }
    unwrappedPts.add(CurvePoint(x: sorted[i].x, y: y));
  }
  final unwrappedCurve = Curve1D(points: unwrappedPts);
  return List<double>.generate(_kDenseCurveSamples, (i) {
    final x = -6.0 + (12.0 * i) / (_kDenseCurveSamples - 1);
    return evaluateCurvePchip(
      unwrappedCurve,
      x,
      CurveExtrapolation.horizontalClamp,
      minY: -8.0,
      maxY: 9.0,
    );
  });
}

Curve1D _denseTableToCurveA(List<double> dense) {
  final pts = <CurvePoint>[];
  for (var i = 0; i < _kPreviewCurveSamples; i++) {
    final idx = ((i * (_kDenseCurveSamples - 1)) / (_kPreviewCurveSamples - 1)).round();
    final x = -6.0 + (12.0 * i) / (_kPreviewCurveSamples - 1);
    pts.add(CurvePoint(x: x, y: dense[idx].clamp(-6.0, 6.0)));
  }
  return Curve1D(points: pts);
}

Curve1D _denseTableToCurveB(List<double> denseUnwrapped) {
  final pts = <CurvePoint>[];
  for (var i = 0; i < _kPreviewCurveSamples; i++) {
    final idx = ((i * (_kDenseCurveSamples - 1)) / (_kPreviewCurveSamples - 1)).round();
    final x = -6.0 + (12.0 * i) / (_kPreviewCurveSamples - 1);
    final wrapped = (((denseUnwrapped[idx] % 1.0) + 1.0) % 1.0).clamp(0.0, 1.0);
    pts.add(CurvePoint(x: x, y: wrapped));
  }
  return Curve1D(points: pts);
}

/// Ramer-Douglas-Peucker simplification returning minimal editable control points within [epsilon].
List<CurvePoint> _rdpSimplifyPoints(List<CurvePoint> pts, double epsilon, {int maxPoints = 11}) {
  if (pts.length <= 3) return pts;
  final keep = List<bool>.filled(pts.length, false);
  keep[0] = true;
  keep[pts.length - 1] = true;

  void recurse(int a, int b) {
    if (b <= a + 1) return;
    final ax = pts[a].x;
    final ay = pts[a].y;
    final bx = pts[b].x;
    final by = pts[b].y;
    final dx = bx - ax;
    final dy = by - ay;
    var maxErr = -1.0;
    var maxIdx = -1;
    for (var i = a + 1; i < b; i++) {
      final t = dx.abs() > 1e-6 ? ((pts[i].x - ax) / dx) : 0.0;
      final interpY = ay + dy * t;
      final err = (pts[i].y - interpY).abs();
      if (err > maxErr) {
        maxErr = err;
        maxIdx = i;
      }
    }
    if (maxErr > epsilon && maxIdx > a && maxIdx < b) {
      keep[maxIdx] = true;
      recurse(a, maxIdx);
      recurse(maxIdx, b);
    }
  }

  recurse(0, pts.length - 1);
  var out = <CurvePoint>[
    for (var i = 0; i < pts.length; i++)
      if (keep[i]) pts[i],
  ];
  // If curve has too many points for comfortable manual dragging, greedily drop least-impact interior points
  while (out.length > maxPoints) {
    var minErr = double.infinity;
    var dropIdx = 1;
    for (var i = 1; i < out.length - 1; i++) {
      final ax = out[i - 1].x;
      final ay = out[i - 1].y;
      final bx = out[i + 1].x;
      final by = out[i + 1].y;
      final t = (bx - ax).abs() > 1e-6 ? ((out[i].x - ax) / (bx - ax)) : 0.5;
      final err = (out[i].y - (ay + (by - ay) * t)).abs();
      if (err < minErr) {
        minErr = err;
        dropIdx = i;
      }
    }
    out.removeAt(dropIdx);
  }
  return out;
}

/// Fits high-precision style-stacked curves into minimal clean editable control points
/// when the user clicks "Assemble (拼装)" to enter manual layer editing.
List<LayerItem> fitStyleCurvesToEditableControlPoints(List<LayerItem> layers) {
  return layers.map((layer) {
    final ch = layer.chromogenic;
    if (ch == null) return layer;
    var nextCh = ch;

    if (ch.curveAEnabled && ch.curveA.points.length > 9) {
      final denseA = _sampleDenseCurveA(ch);
      final ptsA = List<CurvePoint>.generate(_kDenseCurveSamples, (i) {
        final x = -6.0 + (12.0 * i) / (_kDenseCurveSamples - 1);
        return CurvePoint(x: x, y: denseA[i]);
      });
      final fittedA = _rdpSimplifyPoints(ptsA, 0.003, maxPoints: 17);
      nextCh = nextCh.copyWith(
        curveA: Curve1D(points: fittedA).normalizedWithBounds(
          xMin: -6.0,
          xMax: 6.0,
          mode: CurveExtrapolation.tangent,
          minY: -6.0,
          maxY: 6.0,
        ),
      );
    }

    if (ch.curveBEnabled && ch.curveB.points.length > 9) {
      final denseB = _sampleDenseUnwrappedCurveB(ch);
      final ptsB = List<CurvePoint>.generate(_kDenseCurveSamples, (i) {
        final x = -6.0 + (12.0 * i) / (_kDenseCurveSamples - 1);
        return CurvePoint(x: x, y: denseB[i]);
      });
      final fittedUnwrapped = _rdpSimplifyPoints(ptsB, 0.001, maxPoints: 17);
      final fittedWrapped = fittedUnwrapped
          .map((pt) => CurvePoint(x: pt.x, y: (((pt.y % 1.0) + 1.0) % 1.0).clamp(0.0, 1.0)))
          .toList();
      nextCh = nextCh.copyWith(
        curveB: Curve1D(points: fittedWrapped),
        curveBVersion: kCurveBVersionAbsoluteHue,
      );
    }
    return layer.copyWith(chromogenic: nextCh);
  }).toList();
}

double _smoothCoverageScale(double coverage) {
  final u = (coverage / 0.16).clamp(0.0, 1.0).toDouble();
  return u * u * (3.0 - 2.0 * u);
}

double _smoothWeightGate(double w) {
  if (w <= 1e-4) return 0.0;
  final u = (w / 0.08).clamp(0.0, 1.0).toDouble();
  return w * u * u * (3.0 - 2.0 * u);
}

/// Computes remaining Curve A headroom (`+` and `-`) at `lumaEv` across matched layers,
/// determining the exact per-image / per-stack hard switch point between gain & complementary deduction.
({double gainHeadroom, double deductHeadroom}) _computeEnhanceHeadroom(
  List<LayerItem> curLayers,
  List<double> posW,
  List<double> compW,
  double lumaEv,
  bool isPositive,
) {
  final chromoLayers = curLayers.where((l) => l.chromogenic != null).toList();
  const maxLayerShiftEv = 2.4;
  var gainCap = 0.0;
  var deductCap = 0.0;
  for (var i = 0; i < chromoLayers.length; i++) {
    final ch = chromoLayers[i].chromogenic!;
    final curY = ch.curveAEnabled
        ? evaluateCurvePchip(ch.curveA, lumaEv, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0)
        : lumaEv;
    final curOffset = curY - lumaEv;
    final pw = _smoothWeightGate(posW[i]);
    final cw = _smoothWeightGate(compW[i]);
    if (isPositive) {
      if (pw > 1e-4) {
        gainCap = math.max(gainCap, math.max(0.0, maxLayerShiftEv - curOffset) * pw);
      }
      if (cw > 1e-4) {
        deductCap = math.max(deductCap, math.max(0.0, maxLayerShiftEv + curOffset) * cw);
      }
    } else {
      if (pw > 1e-4) {
        gainCap = math.max(gainCap, math.max(0.0, maxLayerShiftEv + curOffset) * pw);
      }
      if (cw > 1e-4) {
        deductCap = math.max(deductCap, math.max(0.0, maxLayerShiftEv - curOffset) * cw);
      }
    }
  }
  return (gainHeadroom: gainCap, deductHeadroom: deductCap);
}

List<LayerItem> applyStyleStackToLayers(
  List<LayerItem> baseLayers,
  List<StyleCardItem> cards, {
  StyleBaseProxy? proxy,
}) {
  if (cards.isEmpty) return baseLayers;
  final activeProxy = proxy ?? StyleBaseProxy.syntheticFallback();
  var layers = List<LayerItem>.from(baseLayers);

  // Maintain exact 129-sample analytical curve tables across stacked Style cards so
  // multiple Color Enhance / Color Warp cards compose with zero intermediate PCHIP loss.
  final chromoLayersInit = baseLayers.where((l) => l.chromogenic != null).toList();
  final denseA = <List<double>>[
    for (final l in chromoLayersInit) _sampleDenseCurveA(l.chromogenic!),
  ];
  final denseB = <List<double>>[
    for (final l in chromoLayersInit) _sampleDenseUnwrappedCurveB(l.chromogenic!),
  ];
  final dirtyA = List<bool>.filled(chromoLayersInit.length, false);
  final dirtyB = List<bool>.filled(chromoLayersInit.length, false);

  void syncDenseToLayers() {
    var cIdx = 0;
    layers = layers.map((layer) {
      final ch = layer.chromogenic;
      if (ch == null) return layer;
      final i = cIdx++;
      var nextCh = ch;
      if (dirtyA[i]) {
        nextCh = nextCh.copyWith(
          curveA: _denseTableToCurveA(denseA[i]),
          curveAEnabled: true,
        );
      }
      if (dirtyB[i]) {
        nextCh = nextCh.copyWith(
          curveB: _denseTableToCurveB(denseB[i]),
          curveBEnabled: true,
          curveBVersion: kCurveBVersionAbsoluteHue,
        );
      }
      return layer.copyWith(chromogenic: nextCh);
    }).toList();
  }

  for (final card in cards) {
    if (!card.enabled) continue;
    final prePurifyLayers = layers;
    if (card.purifyStrength > 1e-4) {
      layers = _applyColorPurify(baseLayers, layers, card);
    }
    if (card.vividness > 1e-4 || card.fade > 1e-4) {
      layers = _applyLightplateTexture(prePurifyLayers, layers, card);
    }
    if (card.enhance.abs() >= 1e-4) {
      _applyColorEnhanceDense(baseLayers, layers, card, activeProxy, denseA, dirtyA);
      syncDenseToLayers();
    }
    if (card.hueShift.abs() >= 1e-4) {
      _applyColorWarpDense(baseLayers, card, denseB, dirtyB);
      syncDenseToLayers();
    }
    if (card.hasActiveTextureControl) {
      layers = _applyStyleTextureControl(layers, card);
    }
  }
  return layers;
}

List<double> _computeColorEnhanceLayerDeltas(
  List<LayerItem> curLayers,
  ({List<double> posW, List<double> compW, double coverage}) hueWeights,
  double lumaEv,
  double enhanceVal,
  double proxyMatch,
) {
  final chromoLayers = curLayers.where((l) => l.chromogenic != null).toList();
  final deltas = List<double>.filled(chromoLayers.length, 0.0);
  if (enhanceVal.abs() < 1e-4) return deltas;
  final covScale = _smoothCoverageScale(hueWeights.coverage);
  if (covScale <= 1e-4) return deltas;

  final isPos = enhanceVal > 0.0;
  final mag = enhanceVal.abs().clamp(0.0, 1.0).toDouble();
  final hr = _computeEnhanceHeadroom(
    curLayers,
    hueWeights.posW,
    hueWeights.compW,
    lumaEv,
    isPos,
  );
  final totalBudget = hr.gainHeadroom + hr.deductHeadroom;
  if (totalBudget < 1e-4) return deltas;

  var yPos = 0.0;
  var yComp = 0.0;
  for (var i = 0; i < chromoLayers.length; i++) {
    final ch = chromoLayers[i].chromogenic!;
    final emitHue = ch.curveBEnabled
        ? evaluateCurvePchip(ch.curveB, 0.0, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
        : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
    final rec = hueToRec2020Pure(emitHue);
    final lum = (0.2627 * rec[0] + 0.6780 * rec[1] + 0.0593 * rec[2]).clamp(0.05, 1.0);
    final pw = _smoothWeightGate(hueWeights.posW[i]);
    final cw = _smoothWeightGate(hueWeights.compW[i]);
    yPos += pw * lum;
    yComp += cw * lum;
  }
  final ySum = yPos + yComp;
  final ratioPos = ySum > 1e-5 ? (yComp / ySum).clamp(0.25, 0.75) : 0.5;
  final ratioComp = 1.0 - ratioPos;

  final reqEnergy = mag * covScale * totalBudget * (0.65 + 0.35 * proxyMatch);
  final double pairedBudget = (hr.gainHeadroom > 1e-4 && hr.deductHeadroom > 1e-4)
      ? math.min(hr.gainHeadroom / ratioPos, hr.deductHeadroom / ratioComp)
      : 0.0;
  final pairUsed = math.min(reqEnergy, pairedBudget);
  var primaryEv = pairUsed * ratioPos;
  var secondaryEv = pairUsed * ratioComp;

  final overflow = math.max(0.0, reqEnergy - pairedBudget);
  if (overflow > 1e-4) {
    final remPos = math.max(0.0, hr.gainHeadroom - primaryEv);
    final remComp = math.max(0.0, hr.deductHeadroom - secondaryEv);
    if (remPos >= remComp) {
      primaryEv += math.min(overflow, remPos);
    } else {
      secondaryEv += math.min(overflow, remComp);
    }
  }

  for (var i = 0; i < chromoLayers.length; i++) {
    final pW = _smoothWeightGate(hueWeights.posW[i]);
    final cW = _smoothWeightGate(hueWeights.compW[i]);
    double deltaEv = 0.0;
    if (isPos) {
      if (pW > 1e-4 && primaryEv > 1e-4) deltaEv += primaryEv * pW;
      if (cW > 1e-4 && secondaryEv > 1e-4) deltaEv -= secondaryEv * cW;
    } else {
      if (pW > 1e-4 && primaryEv > 1e-4) deltaEv -= primaryEv * pW;
      if (cW > 1e-4 && secondaryEv > 1e-4) deltaEv += secondaryEv * cW;
    }
    deltas[i] = deltaEv;
  }
  return deltas;
}

void _applyColorEnhanceDense(
  List<LayerItem> baseLayers,
  List<LayerItem> curLayers,
  StyleCardItem card,
  StyleBaseProxy proxy,
  List<List<double>> denseA,
  List<bool> dirtyA,
) {
  if (card.enhance.abs() < 1e-4) return;
  final hueWeights = _computeLayerHueWeightsAsym(
    baseLayers,
    card.wavelengthNm,
    card.wavelengthTolLeft,
    card.wavelengthTolRight,
    card.wavelengthSoftness,
  );
  final proxyMatch = _colorEnhanceProxyMatchStrength(card, proxy);
  final deltas = _computeColorEnhanceLayerDeltas(
    curLayers,
    hueWeights,
    card.lumaEv,
    card.enhance,
    proxyMatch,
  );
  for (var i = 0; i < deltas.length; i++) {
    final deltaEv = deltas[i];
    if (deltaEv.abs() < 1e-4) continue;
    final table = denseA[i];
    for (var sIdx = 0; sIdx < _kDenseCurveSamples; sIdx++) {
      final x = -6.0 + (12.0 * sIdx) / (_kDenseCurveSamples - 1);
      final w = tukeyWindowAsym(
        x,
        card.lumaEv,
        card.lumaRangeLeft,
        card.lumaRangeRight,
        card.lumaSoftness,
      );
      if (w > 1e-5) {
        table[sIdx] = (table[sIdx] + deltaEv * w).clamp(-6.0, 6.0);
      }
    }
    dirtyA[i] = true;
  }
}

void _applyColorWarpDense(
  List<LayerItem> baseLayers,
  StyleCardItem card,
  List<List<double>> denseB,
  List<bool> dirtyB,
) {
  if (card.hueShift.abs() < 1e-4) return;
  final hueWeights = _computeLayerHueWeightsAsym(
    baseLayers,
    card.wavelengthNm,
    card.wavelengthTolLeft,
    card.wavelengthTolRight,
    card.wavelengthSoftness,
  );
  final covScale = _smoothCoverageScale(hueWeights.coverage);
  if (covScale <= 1e-4) return;

  final baseChromos = baseLayers.where((l) => l.chromogenic != null).toList();
  final rawShift = card.hueShift.clamp(-0.5, 0.5).toDouble();
  for (var i = 0; i < baseChromos.length; i++) {
    final pW = _smoothWeightGate(hueWeights.posW[i]);
    final cW = _smoothWeightGate(hueWeights.compW[i]);
    // Match Color Enhance's exact active layer set (both positive & complementary layers)
    // with smooth coverage rolloff so narrow/edge selections never cliff to zero.
    final warpW = ((pW + cW) * covScale).clamp(0.0, 1.0).toDouble();
    if (warpW <= 1e-4) continue;
    final effShift = rawShift * warpW;
    final table = denseB[i];
    for (var sIdx = 0; sIdx < _kDenseCurveSamples; sIdx++) {
      final x = -6.0 + (12.0 * sIdx) / (_kDenseCurveSamples - 1);
      final w = tukeyWindowAsym(
        x,
        card.lumaEv,
        card.lumaRangeLeft,
        card.lumaRangeRight,
        card.lumaSoftness,
      );
      if (w > 1e-5) {
        table[sIdx] = table[sIdx] + effShift * w;
      }
    }
    dirtyB[i] = true;
  }
}

/// Evaluates the exact Rust-matched D65 stray-light bypass gain `g in [0, 1]` for [sources]
/// at [tol] (`strayLightTolerance`), matching `evaluate_stray_light_weights` in `spectral.rs`
/// and `chromogenic_stray_purity` in `layer_ops.wgsl` with C1 continuity from `tol = 0`.
double computeStrayGainG(List<WavelengthSource> sources, double tol) {
  final t = tol.clamp(0.0, 1.0).toDouble();
  if (t <= 1e-5 || sources.isEmpty) return 0.0;
  const nBands = 81;
  final resp = List<double>.filled(nBands, 0.0);
  final dists = List<double>.filled(nBands, 0.0);
  var maxDist = 0.0;
  for (var b = 0; b < nBands; b++) {
    final nm = 380.0 + (400.0 * b) / (nBands - 1);
    var miss = 1.0;
    var minD = 1e9;
    for (final src in sources) {
      final w = tukeyWindowAsym(
        nm,
        src.wavelengthNm,
        src.effectiveLeftHalfNm,
        src.effectiveRightHalfNm,
        src.softness,
      );
      miss *= (1.0 - w);
      final diff = nm - src.wavelengthNm;
      final sideHalf = diff < 0.0 ? src.effectiveLeftHalfNm : src.effectiveRightHalfNm;
      final halfFlat = sideHalf * (1.0 - src.softness.clamp(0.0, 1.0));
      final d = math.max(0.0, diff.abs() - halfFlat);
      if (d < minD) minD = d;
    }
    resp[b] = (1.0 - miss).clamp(0.0, 1.0);
    dists[b] = minD;
    if (nm >= 410.0 && nm <= 690.0 && minD > maxDist) {
      maxDist = minD;
    }
  }
  if (maxDist <= 1e-5) return 0.0;

  final tau = (1.0 - t).clamp(0.0, 1.0);
  const strayRampWidth = 0.18;
  final fullT = ((t - 0.92) / 0.08).clamp(0.0, 1.0);
  final fullBlend = fullT * fullT * (3.0 - 2.0 * fullT);
  var sumW = 0.0;
  var sumS = 0.0;
  for (var b = 0; b < nBands; b++) {
    final nm = 380.0 + (400.0 * b) / (nBands - 1);
    final vis = visualVisibilityAtNm(nm);
    sumW += resp[b] * vis;
    if (vis <= 1e-5) continue;
    final double sW;
    if (t >= 0.9999) {
      sW = (1.0 - resp[b]).clamp(0.0, 1.0) * vis;
    } else {
      final dNorm = (dists[b] / maxDist).clamp(0.0, 1.0);
      final double rampC1;
      if (dNorm <= tau) {
        rampC1 = 0.0;
      } else {
        final u = ((dNorm - tau) / strayRampWidth).clamp(0.0, 1.0);
        rampC1 = u * u * (3.0 - 2.0 * u);
      }
      final ramp = rampC1 * (1.0 - fullBlend) + fullBlend;
      sW = (1.0 - resp[b]).clamp(0.0, 1.0) * ramp * vis;
    }
    sumS += sW;
  }
  if (sumS <= 1e-7) return 0.0;
  final r = sumS / (sumS + sumW + 1e-6);
  final uK = (2.0 * r).clamp(0.0, 1.0);
  return ((uK * uK) / (uK * uK + (1.0 - uK) * (1.0 - uK) * 0.55 + 1e-6)).clamp(0.0, 1.0);
}

double _solveTolForStrayGainG(
  List<WavelengthSource> sources,
  double targetG,
  double loTol,
  double hiTol,
) {
  final lo = loTol.clamp(0.0, 1.0).toDouble();
  final hi = math.max(lo, hiTol.clamp(0.0, 1.0).toDouble());
  if (hi - lo <= 1e-4) return lo;
  final gLo = computeStrayGainG(sources, lo);
  if (targetG <= gLo + 1e-5) return lo;
  final gHi = computeStrayGainG(sources, hi);
  if (targetG >= gHi - 1e-5) return hi;
  var a = lo;
  var b = hi;
  for (var iter = 0; iter < 16; iter++) {
    final mid = 0.5 * (a + b);
    if (computeStrayGainG(sources, mid) < targetG) {
      a = mid;
    } else {
      b = mid;
    }
  }
  return 0.5 * (a + b);
}

class _PurifyEndpointSolution {
  const _PurifyEndpointSolution({
    required this.chromoLayerIndices,
    required this.sourcesList,
    required this.baseAbs,
    required this.baseTol,
    required this.basePerm,
    required this.baseBypass,
    required this.aimedTol,
    required this.strayGainG,
    required this.targetRole,
    required this.unitEmit,
    required this.epPreciseAbs,
    required this.epPreciseBypass,
    required this.epMaxAbs,
    required this.epMaxBypass,
    required this.coverageScale,
  });

  final List<int> chromoLayerIndices;
  final List<List<WavelengthSource>> sourcesList;
  final List<double> baseAbs;
  final List<double> baseTol;
  final List<double> basePerm;
  final List<double> baseBypass;
  final List<double> aimedTol;
  final List<double> strayGainG;
  final List<double> targetRole;
  final List<List<double>> unitEmit;
  final List<double> epPreciseAbs;
  final List<double> epPreciseBypass;
  final List<double> epMaxAbs;
  final List<double> epMaxBypass;
  final double coverageScale;

  /// Evaluates smooth `(abs, tol, perm, bypass)` for any `strength in [0, 1]`.
  /// Stage 1 (`0..0.65`): strictly hue-locked purification (zero non-target cast).
  /// Stage 2 (`0.65..1.0`): controlled hue relaxation while maintaining non-target <= target energy.
  ({List<double> abs, List<double> tol, List<double> perm, List<double> bypass}) sampleAt(
    double strength,
  ) {
    final s = strength.clamp(0.0, 1.0).toDouble();
    final k = chromoLayerIndices.length;
    const split = 0.65;
    final absOut = List<double>.filled(k, 0.0);
    final tolOut = List<double>.filled(k, 0.0);
    final permOut = List<double>.filled(k, 0.0);
    final bypassOut = List<double>.filled(k, 0.0);
    for (var i = 0; i < k; i++) {
      if (s <= split) {
        final t = (s / split).clamp(0.0, 1.0).toDouble();
        absOut[i] = baseAbs[i] + (epPreciseAbs[i] - baseAbs[i]) * t;
        bypassOut[i] = baseBypass[i] + (epPreciseBypass[i] - baseBypass[i]) * t;
      } else {
        final t = ((s - split) / (1.0 - split)).clamp(0.0, 1.0).toDouble();
        absOut[i] = epPreciseAbs[i] + (epMaxAbs[i] - epPreciseAbs[i]) * t;
        bypassOut[i] = epPreciseBypass[i] + (epMaxBypass[i] - epPreciseBypass[i]) * t;
      }
      // Color Purify keeps strayLightPermeability strictly unchanged and modulates
      // strayLightTolerance exclusively (alongside absorption).
      permOut[i] = basePerm[i];
      if (bypassOut[i] > baseBypass[i] + 1e-5) {
        final needG = (bypassOut[i] / math.max(basePerm[i], 1e-4)).clamp(0.0, 1.0);
        tolOut[i] = _solveTolForStrayGainG(
          sourcesList[i],
          needG,
          baseTol[i],
          math.max(baseTol[i], aimedTol[i]),
        );
      } else if (targetRole[i] > 0.5) {
        // Target layer: smoothly suppress strayLightTolerance while keeping permeability untouched.
        tolOut[i] = (baseTol[i] + (aimedTol[i] - baseTol[i]) * s).clamp(0.0, 1.0);
      } else {
        tolOut[i] = baseTol[i];
      }
    }
    return (abs: absOut, tol: tolOut, perm: permOut, bypass: bypassOut);
  }

  /// Lightweight `(abs, bypass)` interpolation without running `_solveTolForStrayGainG`
  /// binary searches — used by slider track visualizers for ~50x speedup.
  ({List<double> abs, List<double> bypass}) sampleAbsBypassAt(double strength) {
    final s = strength.clamp(0.0, 1.0).toDouble();
    final k = chromoLayerIndices.length;
    const split = 0.65;
    final absOut = List<double>.filled(k, 0.0);
    final bypassOut = List<double>.filled(k, 0.0);
    for (var i = 0; i < k; i++) {
      if (s <= split) {
        final t = (s / split).clamp(0.0, 1.0).toDouble();
        absOut[i] = baseAbs[i] + (epPreciseAbs[i] - baseAbs[i]) * t;
        bypassOut[i] = baseBypass[i] + (epPreciseBypass[i] - baseBypass[i]) * t;
      } else {
        final t = ((s - split) / (1.0 - split)).clamp(0.0, 1.0).toDouble();
        absOut[i] = epPreciseAbs[i] + (epMaxAbs[i] - epPreciseAbs[i]) * t;
        bypassOut[i] = epPreciseBypass[i] + (epMaxBypass[i] - epPreciseBypass[i]) * t;
      }
    }
    return (abs: absOut, bypass: bypassOut);
  }

  /// Fast forward D65 RGB output at a given `(abs, bypass)` for track visualization & optimization.
  List<double> evalRgb(List<double> absV, List<double> bypassV) {
    var tr = 0.0, tg = 0.0, tb = 0.0;
    for (var i = 0; i < chromoLayerIndices.length; i++) {
      final absRatio = (absV[i] / math.max(baseAbs[i], 0.08)).clamp(0.25, 2.5).toDouble();
      final pf = (1.0 - bypassV[i].clamp(0.0, 0.85)).clamp(0.15, 1.0).toDouble();
      final eff = absRatio * pf;
      tr += unitEmit[i][0] * eff;
      tg += unitEmit[i][1] * eff;
      tb += unitEmit[i][2] * eff;
    }
    return [tr, tg, tb];
  }
}

/// Solves two-stage continuous, hue-locked Color Purify endpoints (`epPrecise` and `epMax`)
/// on the 81-band (5 nm) spectral grid with zero `maxOverlap` flipping cliffs and a strict
/// non-target energy <= target energy invariant across the entire `[0, 1]` slider.
_PurifyEndpointSolution? _solveColorPurifyEndpoints(
  List<LayerItem> baseLayers,
  List<LayerItem> curLayers,
  StyleCardItem card,
) {
  final cacheKey = '${_layersFullSignature(baseLayers)}|${_layersFullSignature(curLayers)}|'
      '${card.wavelengthNm.toStringAsFixed(2)}:${card.wavelengthTolLeft.toStringAsFixed(2)}:'
      '${card.wavelengthTolRight.toStringAsFixed(2)}:${card.wavelengthSoftness.toStringAsFixed(3)}';
  if (_purifyEndpointCache.containsKey(cacheKey)) {
    final v = _purifyEndpointCache.remove(cacheKey);
    _purifyEndpointCache[cacheKey] = v;
    return v;
  }
  final sol = _solveColorPurifyEndpointsUncached(baseLayers, curLayers, card);
  _lruPut(_purifyEndpointCache, cacheKey, sol, 32);
  return sol;
}

_PurifyEndpointSolution? _solveColorPurifyEndpointsUncached(
  List<LayerItem> baseLayers,
  List<LayerItem> curLayers,
  StyleCardItem card,
) {
  const nBands = 81;
  final targetSpec = List<double>.generate(nBands, (b) {
    final nm = 380.0 + (400.0 * b) / (nBands - 1);
    final selW = tukeyWindowAsym(
      nm,
      card.wavelengthNm,
      card.wavelengthTolLeft,
      card.wavelengthTolRight,
      card.wavelengthSoftness,
    );
    return selW * visualVisibilityAtNm(nm);
  });
  final totalBudget = targetSpec.fold<double>(0.0, (a, b) => a + b);
  if (totalBudget <= 1e-5) return null;

  // Target Rec.2020 chromaticity integrated smoothly across the selected wavelength window.
  var tR = 0.0, tG = 0.0, tB = 0.0;
  for (var b = 0; b < nBands; b++) {
    if (targetSpec[b] <= 1e-5) continue;
    final nm = 380.0 + (400.0 * b) / (nBands - 1);
    final rec = hueToRec2020Pure(wavelengthToHueNorm(nm));
    tR += targetSpec[b] * rec[0];
    tG += targetSpec[b] * rec[1];
    tB += targetSpec[b] * rec[2];
  }
  final tSum = math.max(tR + tG + tB, 1e-6);
  final targetChrom = [tR / tSum, tG / tSum, tB / tSum];
  final dtx = targetChrom[0] - 1.0 / 3.0;
  final dty = targetChrom[1] - 1.0 / 3.0;
  final dtz = targetChrom[2] - 1.0 / 3.0;
  final dtNorm = math.sqrt(dtx * dtx + dty * dty + dtz * dtz);
  if (dtNorm <= 1e-5) return null;
  final uTarget = [dtx / dtNorm, dty / dtNorm, dtz / dtNorm];

  final simCur = simulateD65StackBase(curLayers);
  final kCount = simCur.chromoIdx.length;
  if (kCount == 0) return null;

  final baseChromos = <ChromogenicLayer>[];
  for (final l in baseLayers) {
    if (l.chromogenic != null) baseChromos.add(l.chromogenic!);
  }

  final chromoLayerIndices = simCur.chromoIdx;
  final sourcesList = List<List<WavelengthSource>>.generate(
    kCount,
    (k) => curLayers[chromoLayerIndices[k]].chromogenic!.sources,
  );
  final unitEmit = List<List<double>>.generate(kCount, (k) {
    return [
      0.65 * simCur.unitEmitMid[k][0] + 0.35 * simCur.unitEmitHi[k][0],
      0.65 * simCur.unitEmitMid[k][1] + 0.35 * simCur.unitEmitHi[k][1],
      0.65 * simCur.unitEmitMid[k][2] + 0.35 * simCur.unitEmitHi[k][2],
    ];
  });

  final baseAbs = List<double>.filled(kCount, 0.5);
  final baseTol = List<double>.filled(kCount, 0.0);
  final basePerm = List<double>.filled(kCount, 0.0);
  final baseBypass = List<double>.filled(kCount, 0.0);
  final aimedTol = List<double>.filled(kCount, 0.0);
  final strayGainG = List<double>.filled(kCount, 0.0);
  final overlaps = List<double>.filled(kCount, 0.0);

  double solveAimedStrayTol(ChromogenicLayer ch) {
    var bestTol = 0.45;
    var bestScore = -1e9;
    for (var step = 1; step <= 20; step++) {
      final candTol = step / 20.0;
      var inScore = 0.0;
      var outScore = 0.0;
      var outCount = 0.0;
      for (var b = 0; b < nBands; b++) {
        final nm = 380.0 + (400.0 * b) / (nBands - 1);
        var miss = 1.0;
        for (final src in ch.sources) {
          miss *= (1.0 -
              tukeyWindowAsym(
                nm,
                src.wavelengthNm,
                src.effectiveLeftHalfNm,
                src.effectiveRightHalfNm,
                src.softness,
              ));
        }
        final wBand = (1.0 - miss).clamp(0.0, 1.0);
        if (wBand > 1e-4) continue;
        var bestStray = 0.0;
        for (final src in ch.sources) {
          final diff = nm - src.wavelengthNm;
          final halfSpan = diff < 0.0 ? src.effectiveLeftHalfNm : src.effectiveRightHalfNm;
          final spread = 14.0 + 360.0 * candTol;
          final beyond = math.max(0.0, diff.abs() - halfSpan);
          final w = math.exp(-0.5 * math.pow(beyond / spread, 2.0)).toDouble();
          if (w > bestStray) bestStray = w;
        }
        final sel = targetSpec[b];
        if (sel > 1e-4) {
          inScore += sel * bestStray;
        } else {
          outScore += bestStray;
          outCount += 1.0;
        }
      }
      final meanIn = inScore / totalBudget;
      final meanOut = outCount > 0.0 ? outScore / outCount : 0.0;
      final score = meanIn - 0.52 * meanOut;
      if (score > bestScore) {
        bestScore = score;
        bestTol = candTol;
      }
    }
    return bestTol.clamp(0.12, 0.92);
  }

  var totalCov = 0.0;
  final targetRole = List<double>.filled(kCount, 0.0);
  for (var k = 0; k < kCount; k++) {
    final idx = chromoLayerIndices[k];
    final ch = curLayers[idx].chromogenic!;
    final baseCh = k < baseChromos.length ? baseChromos[k] : ch;
    baseAbs[k] = ch.absorption.clamp(0.05, 0.96).toDouble();
    baseTol[k] = ch.strayLightTolerance.clamp(0.0, 1.0).toDouble();
    basePerm[k] = ch.strayLightPermeability.clamp(0.0, 1.0).toDouble();
    final baseG = computeStrayGainG(ch.sources, baseTol[k]);
    baseBypass[k] = (basePerm[k] * baseG).clamp(0.0, 0.85).toDouble();

    var cov = 0.0;
    for (var b = 0; b < nBands; b++) {
      final nm = 380.0 + (400.0 * b) / (nBands - 1);
      var miss = 1.0;
      for (final src in baseCh.sources) {
        miss *= (1.0 -
            tukeyWindowAsym(
              nm,
              src.wavelengthNm,
              src.effectiveLeftHalfNm,
              src.effectiveRightHalfNm,
              src.softness,
            ));
      }
      cov += targetSpec[b] * (1.0 - miss).clamp(0.0, 1.0);
    }
    overlaps[k] = (cov / totalBudget).clamp(0.0, 1.0).toDouble();
    totalCov += overlaps[k];

    // Continuous emission alignment with targetChrom (no maxOverlap normalization cliff).
    final eSum = math.max(unitEmit[k][0] + unitEmit[k][1] + unitEmit[k][2], 1e-6);
    final ec = [unitEmit[k][0] / eSum, unitEmit[k][1] / eSum, unitEmit[k][2] / eSum];
    final dex = ec[0] - 1.0 / 3.0;
    final dey = ec[1] - 1.0 / 3.0;
    final dez = ec[2] - 1.0 / 3.0;
    final deNorm = math.sqrt(dex * dex + dey * dey + dez * dez);
    final cosAlign = deNorm > 1e-5
        ? ((dex * uTarget[0] + dey * uTarget[1] + dez * uTarget[2]) / deNorm).clamp(-1.0, 1.0)
        : 0.0;

    // Combine spectral overlap + emission hue alignment smoothly into targetRole in [0, 1]
    final ovRole = ((overlaps[k] - 0.10) / 0.55).clamp(0.0, 1.0).toDouble();
    final hueRole = ((cosAlign - 0.05) / 0.70).clamp(0.0, 1.0).toDouble();
    final rRaw = (0.55 * ovRole + 0.45 * hueRole).clamp(0.0, 1.0).toDouble();
    targetRole[k] = rRaw * rRaw * (3.0 - 2.0 * rRaw);

    final compTol = math.max(baseTol[k], solveAimedStrayTol(baseCh));
    final targTol = baseTol[k] * 0.25;
    aimedTol[k] = (targetRole[k] * targTol + (1.0 - targetRole[k]) * compTol).clamp(0.0, 1.0);
    strayGainG[k] = computeStrayGainG(ch.sources, aimedTol[k]);
  }

  final covScale = _smoothCoverageScale(totalCov.clamp(0.0, 1.0).toDouble());
  if (covScale <= 1e-4) return null;

  // Baseline D65 chromaticity before purify (using exact baseBypass)
  var bR = 0.0, bG = 0.0, bB = 0.0;
  for (var k = 0; k < kCount; k++) {
    final pf0 = (1.0 - baseBypass[k]).clamp(0.15, 1.0).toDouble();
    bR += unitEmit[k][0] * pf0;
    bG += unitEmit[k][1] * pf0;
    bB += unitEmit[k][2] * pf0;
  }
  final bSum = math.max(bR + bG + bB, 1e-6);
  final baseChrom = [bR / bSum, bG / bSum, bB / bSum];

  // Bounds per layer determined smoothly by targetRole[k]
  final absLo = List<double>.generate(kCount, (k) {
    final compMin = math.max(0.18, baseAbs[k] * 0.78);
    final hi = math.max(0.05, baseAbs[k]);
    return (targetRole[k] * baseAbs[k] + (1.0 - targetRole[k]) * compMin).clamp(0.05, hi);
  });
  final absHi = List<double>.generate(kCount, (k) {
    final hi = math.max(baseAbs[k], 0.96);
    final targMax = math.min(hi, baseAbs[k] + 0.42 * covScale);
    return (targetRole[k] * targMax + (1.0 - targetRole[k]) * baseAbs[k]).clamp(baseAbs[k], hi);
  });
  final bypassLo = List<double>.generate(kCount, (k) {
    final targMin = baseBypass[k] * 0.15;
    final hi = math.max(0.0, baseBypass[k]);
    return (targetRole[k] * targMin + (1.0 - targetRole[k]) * baseBypass[k]).clamp(0.0, hi);
  });
  final bypassHi = List<double>.generate(kCount, (k) {
    final hiCap = math.max(baseBypass[k], 0.85);
    final compMax = math.max(baseBypass[k], (basePerm[k] * strayGainG[k] * covScale).clamp(0.0, hiCap));
    return (targetRole[k] * baseBypass[k] + (1.0 - targetRole[k]) * compMax).clamp(baseBypass[k], hiCap);
  });

  // Coordinate-ascent solver on continuous chromaticity objective:
  // maximizes projection along uTarget while strictly penalizing orthogonal (non-target) cast.
  ({List<double> abs, List<double> bypass}) solveStage({
    required double lambdaPerp,
    required double maxPerpRatio,
    required List<double> initAbs,
    required List<double> initBypass,
  }) {
    final a = List<double>.from(initAbs);
    final b = List<double>.from(initBypass);

    double evalObj() {
      var tr = 0.0, tg = 0.0, tb = 0.0;
      for (var k = 0; k < kCount; k++) {
        final absRatio = (a[k] / math.max(baseAbs[k], 0.08)).clamp(0.25, 2.5).toDouble();
        final pf = (1.0 - b[k].clamp(0.0, 0.85)).clamp(0.15, 1.0).toDouble();
        final eff = absRatio * pf;
        tr += unitEmit[k][0] * eff;
        tg += unitEmit[k][1] * eff;
        tb += unitEmit[k][2] * eff;
      }
      final s = math.max(tr + tg + tb, 1e-6);
      final dx = tr / s - baseChrom[0];
      final dy = tg / s - baseChrom[1];
      final dz = tb / s - baseChrom[2];
      final proj = dx * uTarget[0] + dy * uTarget[1] + dz * uTarget[2];
      final ox = dx - proj * uTarget[0];
      final oy = dy - proj * uTarget[1];
      final oz = dz - proj * uTarget[2];
      final perp = math.sqrt(ox * ox + oy * oy + oz * oz);

      // Hard non-target energy barrier: non-target orthogonal shift MUST NEVER exceed target shift
      final allowedPerp = math.max(0.0, proj) * maxPerpRatio;
      final excessPerp = math.max(0.0, perp - allowedPerp);
      final negPenalty = proj < 0.0 ? 80.0 * proj * proj : 0.0;

      // Tiny smooth regularization prevents redundant flat plateaus and ensures unique smooth solutions
      var reg = 0.0;
      for (var k = 0; k < kCount; k++) {
        final da = a[k] - baseAbs[k];
        final db = b[k] - baseBypass[k];
        reg += 0.004 * (da * da + db * db);
      }
      return proj - lambdaPerp * perp * perp - 160.0 * excessPerp * excessPerp - negPenalty - reg;
    }

    for (var sweep = 0; sweep < 10; sweep++) {
      // Joint step moves all competing layers together so near/far layers stay co-balanced
      var bestJ = evalObj();
      for (final d in const [-0.14, -0.05, 0.05, 0.14]) {
        final ta = List<double>.generate(kCount, (k) {
          final dir = targetRole[k] >= 0.5 ? 1.0 : -1.0;
          return (a[k] + dir * d).clamp(absLo[k], absHi[k]).toDouble();
        });
        final tb = List<double>.generate(kCount, (k) {
          final dir = targetRole[k] >= 0.5 ? -1.0 : 1.0;
          return (b[k] + dir * d).clamp(bypassLo[k], bypassHi[k]).toDouble();
        });
        final oldA = List<double>.from(a);
        final oldB = List<double>.from(b);
        for (var k = 0; k < kCount; k++) {
          a[k] = ta[k];
          b[k] = tb[k];
        }
        final j = evalObj();
        if (j > bestJ + 1e-7) {
          bestJ = j;
        } else {
          for (var k = 0; k < kCount; k++) {
            a[k] = oldA[k];
            b[k] = oldB[k];
          }
        }
      }

      // Per-layer coordinate search over absorption & effective stray bypass
      for (var k = 0; k < kCount; k++) {
        if (absHi[k] - absLo[k] > 1e-4) {
          var bestX = a[k];
          var bestCJ = evalObj();
          for (var s = 0; s <= 10; s++) {
            final x = absLo[k] + (absHi[k] - absLo[k]) * (s / 10.0);
            a[k] = x;
            final j = evalObj();
            if (j > bestCJ + 1e-7) {
              bestCJ = j;
              bestX = x;
            }
          }
          var step = (absHi[k] - absLo[k]) / 12.0;
          for (var r = 0; r < 5; r++) {
            for (final dir in const [-1.0, 1.0]) {
              final x = (bestX + dir * step).clamp(absLo[k], absHi[k]).toDouble();
              a[k] = x;
              final j = evalObj();
              if (j > bestCJ + 1e-7) {
                bestCJ = j;
                bestX = x;
              }
            }
            step *= 0.5;
          }
          a[k] = bestX;
        }

        if (bypassHi[k] - bypassLo[k] > 1e-4) {
          var bestX = b[k];
          var bestCJ = evalObj();
          for (var s = 0; s <= 10; s++) {
            final x = bypassLo[k] + (bypassHi[k] - bypassLo[k]) * (s / 10.0);
            b[k] = x;
            final j = evalObj();
            if (j > bestCJ + 1e-7) {
              bestCJ = j;
              bestX = x;
            }
          }
          var step = (bypassHi[k] - bypassLo[k]) / 12.0;
          for (var r = 0; r < 5; r++) {
            for (final dir in const [-1.0, 1.0]) {
              final x = (bestX + dir * step).clamp(bypassLo[k], bypassHi[k]).toDouble();
              b[k] = x;
              final j = evalObj();
              if (j > bestCJ + 1e-7) {
                bestCJ = j;
                bestX = x;
              }
            }
            step *= 0.5;
          }
          b[k] = bestX;
        }
      }
    }
    return (abs: a, bypass: b);
  }

  // Stage 1 (strength 0..0.65): strictly hue-locked purification (orthogonal cast <= 14% of target shift)
  // Stage 2 (strength 0.65..1.0): controlled relaxation for extra purity (orthogonal cast ALWAYS < 72% of target shift)
  final epPrecise = solveStage(
    lambdaPerp: 48.0,
    maxPerpRatio: 0.14,
    initAbs: baseAbs,
    initBypass: baseBypass,
  );
  final epMax = solveStage(
    lambdaPerp: 4.5,
    maxPerpRatio: 0.72,
    initAbs: epPrecise.abs,
    initBypass: epPrecise.bypass,
  );

  return _PurifyEndpointSolution(
    chromoLayerIndices: chromoLayerIndices,
    sourcesList: sourcesList,
    baseAbs: baseAbs,
    baseTol: baseTol,
    basePerm: basePerm,
    baseBypass: baseBypass,
    aimedTol: aimedTol,
    strayGainG: strayGainG,
    targetRole: targetRole,
    unitEmit: unitEmit,
    epPreciseAbs: epPrecise.abs,
    epPreciseBypass: epPrecise.bypass,
    epMaxAbs: epMax.abs,
    epMaxBypass: epMax.bypass,
    coverageScale: covScale,
  );
}

List<LayerItem> _applyColorPurify(
  List<LayerItem> baseLayers,
  List<LayerItem> curLayers,
  StyleCardItem card,
) {
  final strength = card.purifyStrength.clamp(0.0, 1.0).toDouble();
  if (strength <= 1e-4) return curLayers;

  final sol = _solveColorPurifyEndpoints(baseLayers, curLayers, card);
  if (sol == null) return curLayers;

  final sampled = sol.sampleAt(strength);
  final out = List<LayerItem>.from(curLayers);
  for (var k = 0; k < sol.chromoLayerIndices.length; k++) {
    final layerIdx = sol.chromoLayerIndices[k];
    final layer = out[layerIdx];
    final ch = layer.chromogenic!;
    out[layerIdx] = layer.copyWith(
      chromogenic: ch.copyWith(
        absorption: double.parse(sampled.abs[k].clamp(0.05, 0.96).toStringAsFixed(3)),
        strayLightTolerance: double.parse(sampled.tol[k].clamp(0.0, 1.0).toStringAsFixed(3)),
      ),
    );
  }

  // Color Purify strictly operates via absorption + strayLightTolerance, never modifying
  // strayLightPermeability or chromogenic gain.
  return out;
}

/// Top-down lexicographic WB-locked Lightplate Texture (光片质感) solver:
/// - Color Development (`vividness`):
///   Phase 1: Keeping overall D65 WB neutral, maximize `inhibitionAdjacent` prioritizing
///            top layer (0) first, then layer 1, then layer 2, ...
///   Phase 2: Locking `adj*`, run the same top-down priority maximization for `inhibitionCross`.
/// - Fade Control (`fade`):
///   Keeping overall D65 WB neutral, maximize `inhibitionSelf` prioritizing top layer (0) first,
///   then layer 1, then layer 2, ...
List<LayerItem> _applyLightplateTexture(
  List<LayerItem> prePurifyLayers,
  List<LayerItem> curLayers,
  StyleCardItem card,
) {
  final viv = card.vividness.clamp(0.0, 1.0).toDouble();
  final fad = card.fade.clamp(0.0, 1.0).toDouble();
  if (viv <= 1e-4 && fad <= 1e-4) return curLayers;

  final simCur = simulateD65StackBase(curLayers);
  final simNeutral = simulateD65StackBase(prePurifyLayers);
  final chromoIdx = simCur.chromoIdx;
  final kCount = chromoIdx.length;
  if (kCount == 0 || simNeutral.chromoIdx.length != kCount) return curLayers;

  List<double> computeGates(List<double> eNorms, List<double> tolV) {
    return List<double>.generate(kCount, (i) {
      final bRel = (eNorms[i] / (eNorms[i] + 0.184)).clamp(0.0, 1.0).toDouble();
      final tau = 1.0 - 0.95 * tolV[i].clamp(0.0, 1.0).toDouble();
      final excess = math.max(bRel - tau, 0.0);
      if (excess <= 1e-6) return 0.0;
      final u = (excess / math.max(1.0 - tau, 0.05)).clamp(0.0, 1.0).toDouble();
      return (u * u) / (u * u + (1.0 - u) * 0.28 + 1e-6);
    });
  }

  // Independent color-bias controls for Vividness and Fade (decoupled from purifyStrength):
  // bias == 0 -> pure D65 neutral [1/3, 1/3, 1/3]; bias == 1 -> selected color's Rec.2020 chromaticity.
  final vivBias = card.vividnessColorBias.clamp(0.0, 1.0).toDouble();
  final fadBias = card.fadeColorBias.clamp(0.0, 1.0).toDouble();
  final selRec = (() {
    var rSum = 0.0;
    var gSum = 0.0;
    var bSum = 0.0;
    var wSum = 0.0;
    for (var b = 0; b < 32; b++) {
      final nm = 380.0 + (400.0 * b) / 31.0;
      final w = tukeyWindowAsym(
            nm,
            card.wavelengthNm,
            card.wavelengthTolLeft,
            card.wavelengthTolRight,
            card.wavelengthSoftness,
          ) *
          visualVisibilityAtNm(nm);
      if (w <= 1e-5) continue;
      final rec = hueToRec2020Pure(wavelengthToHueNorm(nm));
      rSum += w * rec[0];
      gSum += w * rec[1];
      bSum += w * rec[2];
      wSum += w;
    }
    if (wSum <= 1e-5) {
      final rec = hueToRec2020Pure(wavelengthToHueNorm(card.wavelengthNm));
      final l1 = math.max(rec[0] + rec[1] + rec[2], 1e-6);
      return [rec[0] / l1, rec[1] / l1, rec[2] / l1];
    }
    final l1 = math.max(rSum + gSum + bSum, 1e-6);
    return [rSum / l1, gSum / l1, bSum / l1];
  })();
  const neutralTarget = <double>[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0];

  // Pre-allocated scratch buffer for zero-GC WB evaluation during coordinate search.
  final suppScratch = List<double>.filled(kCount, 0.0);

  // Unified C-infinity smooth L2 chromaticity error metric (no branch switch at 0.00 -> 0.01).
  double evalWbErr(
    List<double> selfV,
    List<double> adjV,
    List<double> crossV,
    List<double> gMid,
    List<double> gHi,
    D65StackSimulation sim,
    List<double> targetChrom,
  ) {
    double errFor(List<double> g, List<List<double>> unitEmit) {
      for (var j = 0; j < kCount; j++) {
        suppScratch[j] = 0.0;
      }
      for (var i = 0; i < kCount; i++) {
        final gi = g[i];
        if (gi <= 1e-6) continue;
        final sS = selfV[i];
        final sA = adjV[i];
        final sC = crossV[i];
        for (var j = 0; j < kCount; j++) {
          final dist = (i - j).abs();
          final st = dist == 0 ? sS : (dist == 1 ? sA : sC);
          if (st <= 1e-5) continue;
          final rawAdd = st * gi;
          final addS = rawAdd > 1.0 ? 1.0 : rawAdd;
          final cur = suppScratch[j];
          final next = cur + addS - cur * addS;
          suppScratch[j] = next > 1.0 ? 1.0 : next;
        }
      }
      var tr = 0.0;
      var tg = 0.0;
      var tb = 0.0;
      for (var k = 0; k < kCount; k++) {
        final remRaw = 1.0 - suppScratch[k];
        final rem = remRaw < 0.05 ? 0.05 : (remRaw > 1.0 ? 1.0 : remRaw);
        final ue = unitEmit[k];
        tr += ue[0] * rem;
        tg += ue[1] * rem;
        tb += ue[2] * rem;
      }
      final sum = tr + tg + tb;
      if (sum <= 1e-6) return 2.0;
      final invSum = 1.0 / sum;
      final dR = tr * invSum - targetChrom[0];
      final dG = tg * invSum - targetChrom[1];
      final dB = tb * invSum - targetChrom[2];
      return math.sqrt(dR * dR + dG * dG + dB * dB);
    }

    return 0.65 * errFor(gMid, sim.unitEmitMid) + 0.35 * errFor(gHi, sim.unitEmitHi);
  }

  // Mirror Rust `resolve_chromogenic_inhibition_weights` so 0 -> 0.01 starts seamlessly.
  final chromoLayers = List<ChromogenicLayer>.generate(
    kCount,
    (i) => curLayers[chromoIdx[i]].chromogenic!,
  );
  List<double> resolveVDirRow(int idx) {
    final cur = chromoLayers[idx];
    if (!cur.vDirEnabled) {
      final a = cur.inhibitionAdjacent.clamp(0.0, 1.0).toDouble();
      final c = cur.inhibitionCross.clamp(0.0, 1.0).toDouble();
      return List<double>.generate(kCount, (j) {
        final d = (j - idx).abs();
        return d == 0 ? 0.0 : (d == 1 ? a : c);
      });
    }
    final strength = cur.vDirStrength.clamp(0.0, 1.0).toDouble();
    if (strength <= 1e-6 || kCount < 2) {
      return List<double>.filled(kCount, 0.0);
    }
    List<double> layerVec(ChromogenicLayer layer) {
      final hue = layer.curveBEnabled
          ? evaluateCurvePchip(layer.curveB, 0.0, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
          : wavelengthToHueNorm(layer.sources.isNotEmpty ? layer.sources.first.wavelengthNm : 550.0);
      return hueToRec2020Pure(hue);
    }
    double dot3(List<double> a, List<double> b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    final otherIndices = <int>[for (var j = 0; j < kCount; j++) if (j != idx) j];
    final otherVecs = [for (final j in otherIndices) layerVec(chromoLayers[j])];
    final m = otherIndices.length;
    final cSelf = layerVec(cur);
    final cMax = math.max(cSelf[0], math.max(cSelf[1], cSelf[2]));
    final target = [
      math.max(cMax - cSelf[0], 0.0),
      math.max(cMax - cSelf[1], 0.0),
      math.max(cMax - cSelf[2], 0.0),
    ];
    final tt = dot3(target, target);
    final wNnls = List<double>.filled(m, 0.0);
    var err = 1.0;
    if (tt > 1e-10) {
      final lambda = 1e-5 * tt;
      final hMat = List<double>.filled(m * m, 0.0);
      final gVec = List<double>.filled(m, 0.0);
      for (var a = 0; a < m; a++) {
        gVec[a] = dot3(otherVecs[a], target);
        for (var b = 0; b < m; b++) {
          hMat[a * m + b] = dot3(otherVecs[a], otherVecs[b]) + (a == b ? lambda : 0.0);
        }
      }
      final w = List<double>.filled(m, 0.0);
      for (var iter = 0; iter < 64; iter++) {
        var maxDelta = 0.0;
        for (var a = 0; a < m; a++) {
          final diag = hMat[a * m + a];
          if (diag <= 1e-12) continue;
          var off = 0.0;
          for (var b = 0; b < m; b++) {
            if (b != a) off += hMat[a * m + b] * w[b];
          }
          final nw = math.max((gVec[a] - off) / diag, 0.0);
          final d = (nw - w[a]).abs();
          if (d > maxDelta) maxDelta = d;
          w[a] = nw;
        }
        if (maxDelta < 1e-6) break;
      }
      final maxW = w.fold<double>(0.0, math.max);
      if (maxW > 1e-6) {
        final sStar = [0.0, 0.0, 0.0];
        for (var k = 0; k < m; k++) {
          sStar[0] += w[k] * otherVecs[k][0];
          sStar[1] += w[k] * otherVecs[k][1];
          sStar[2] += w[k] * otherVecs[k][2];
        }
        final sNorm = math.sqrt(dot3(sStar, sStar));
        final tNorm = math.sqrt(tt);
        if (sNorm > 1e-6 && tNorm > 1e-6) {
          final cosT = (dot3(sStar, target) / (sNorm * tNorm)).clamp(0.0, 1.0).toDouble();
          err = (math.acos(cosT) / (math.pi * 0.5)).clamp(0.0, 1.0).toDouble();
          for (var k = 0; k < m; k++) {
            wNnls[k] = (w[k] / maxW).clamp(0.0, 1.0).toDouble();
          }
        }
      }
    }
    final vTol = cur.vDirTolerance.clamp(0.0, 1.0).toDouble();
    final double gate;
    if (err <= 1e-4) {
      gate = 1.0;
    } else if (vTol <= 1e-5) {
      gate = 0.0;
    } else {
      final u = ((vTol - 0.5 * err) / math.max(0.75 * err, 0.05)).clamp(0.0, 1.0).toDouble();
      gate = 0.5 - 0.5 * math.cos(math.pi * u);
    }
    final beta = vTol * vTol;
    final outRow = List<double>.filled(kCount, 0.0);
    for (var k = 0; k < m; k++) {
      final wPure = gate * wNnls[k];
      outRow[otherIndices[k]] = (strength * (wPure + (1.0 - wPure) * beta)).clamp(0.0, 1.0).toDouble();
    }
    return outRow;
  }

  final baseSelf = <double>[];
  final baseAdj = <double>[];
  final baseCross = <double>[];
  final baseTol = <double>[];
  for (var i = 0; i < kCount; i++) {
    final ch = chromoLayers[i];
    final row = resolveVDirRow(i);
    var adjSum = 0.0;
    var adjCnt = 0;
    var crossSum = 0.0;
    var crossCnt = 0;
    for (var j = 0; j < kCount; j++) {
      final d = (i - j).abs();
      if (d == 1) {
        adjSum += row[j];
        adjCnt++;
      } else if (d >= 2) {
        crossSum += row[j];
        crossCnt++;
      }
    }
    baseSelf.add(ch.inhibitionSelf.clamp(0.0, 1.0).toDouble());
    baseAdj.add(adjCnt > 0 ? (adjSum / adjCnt).clamp(0.0, 1.0).toDouble() : 0.0);
    baseCross.add(crossCnt > 0 ? (crossSum / crossCnt).clamp(0.0, 1.0).toDouble() : 0.0);
    baseTol.add(ch.inhibitionTolerance.clamp(0.0, 1.0).toDouble());
  }

  final workTol = List<double>.generate(kCount, (i) => math.max(baseTol[i], 0.70));
  final gMidNeutral = computeGates(simNeutral.eNormMid, workTol);
  final gHiNeutral = computeGates(simNeutral.eNormHi, workTol);

  /// Smooth penalized top-down solver: replaces hard `err <= wbTol` cliffs with a continuous
  /// penalized objective + diagonal valley steps, then blends neutral & color-biased endpoints
  /// linearly by `wbBiasStrength` for guaranteed smooth, jump-free behavior across `[0.00, 1.00]`.
  List<double> solveSmoothEndpoint({
    required int kind,
    required List<double> curSelf,
    required List<double> curAdj,
    required List<double> curCross,
    required List<double> gMid,
    required List<double> gHi,
    required D65StackSimulation sim,
    required List<double> targetChrom,
  }) {
    final initVec = kind == 0
        ? List<double>.from(curAdj)
        : (kind == 1 ? List<double>.from(curCross) : List<double>.from(curSelf));
    final cand = List<double>.generate(
      kCount,
      (i) => (initVec[i] + 0.5 * (1.0 - initVec[i])).clamp(initVec[i], 1.0).toDouble(),
    );
    final weights = List<double>.generate(
      kCount,
      (i) => 1.0 - 0.16 * (i / math.max(kCount - 1, 1)),
    );
    const double wbLambda = 60.0;

    bool hasTarget(int i) {
      if (kind != 1) return true;
      for (var j = 0; j < kCount; j++) {
        if ((i - j).abs() >= 2) return true;
      }
      return false;
    }

    double evalObj(List<double> v) {
      final err = evalWbErr(
        kind == 2 ? v : curSelf,
        kind == 0 ? v : curAdj,
        kind == 1 ? v : curCross,
        gMid,
        gHi,
        sim,
        targetChrom,
      );
      var score = 0.0;
      for (var i = 0; i < kCount; i++) {
        if (!hasTarget(i)) continue;
        score += weights[i] * v[i] - 0.12 * v[i] * v[i];
      }
      return score - wbLambda * err * err;
    }

    final trialScratch = List<double>.filled(kCount, 0.0);
    for (var sweep = 0; sweep < 14; sweep++) {
      final sweepStartJ = evalObj(cand);
      var bestJ = sweepStartJ;
      for (final delta in const [-0.12, -0.04, 0.04, 0.12]) {
        for (var i = 0; i < kCount; i++) {
          trialScratch[i] = hasTarget(i)
              ? (cand[i] + delta).clamp(initVec[i], 1.0).toDouble()
              : initVec[i];
        }
        final j = evalObj(trialScratch);
        if (j > bestJ + 1e-7) {
          bestJ = j;
          for (var i = 0; i < kCount; i++) {
            cand[i] = trialScratch[i];
          }
        }
      }
      for (var i = 0; i < kCount; i++) {
        if (!hasTarget(i)) {
          cand[i] = initVec[i];
          continue;
        }
        final lo = initVec[i];
        if (1.0 - lo <= 1e-5) continue;
        var bestX = cand[i];
        var bestCoordJ = evalObj(cand);
        for (var s = 0; s <= 12; s++) {
          final x = lo + (1.0 - lo) * (s / 12.0);
          cand[i] = x;
          final j = evalObj(cand);
          if (j > bestCoordJ + 1e-7) {
            bestCoordJ = j;
            bestX = x;
          }
        }
        var step = (1.0 - lo) / 16.0;
        for (var r = 0; r < 6; r++) {
          for (final dir in const [-1.0, 1.0]) {
            final x = (bestX + dir * step).clamp(lo, 1.0).toDouble();
            cand[i] = x;
            final j = evalObj(cand);
            if (j > bestCoordJ + 1e-7) {
              bestCoordJ = j;
              bestX = x;
            }
          }
          step *= 0.5;
        }
        cand[i] = bestX;
        if (bestCoordJ > bestJ) bestJ = bestCoordJ;
      }
      if (bestJ - sweepStartJ < 1e-6) {
        break;
      }
    }
    return cand;
  }

  List<double> blendVec(List<double> a, List<double> b, double t) => List<double>.generate(
        kCount,
        (i) => ((1.0 - t) * a[i] + t * b[i]).clamp(0.0, 1.0).toDouble(),
      );

  // Build cache key prefix for pre-purify invariant stack & base inhibition state.
  final prePurifySig = _layersFullSignature(prePurifyLayers);
  final baseInhibSig = StringBuffer();
  for (var i = 0; i < kCount; i++) {
    baseInhibSig
      ..write(baseSelf[i].toStringAsFixed(3))
      ..write(',')
      ..write(baseAdj[i].toStringAsFixed(3))
      ..write(',')
      ..write(baseCross[i].toStringAsFixed(3))
      ..write(',')
      ..write(workTol[i].toStringAsFixed(3))
      ..write(';');
  }
  final texKeyPrefix = '$prePurifySig|$baseInhibSig';

  String chromKey(List<double> c) =>
      '${c[0].toStringAsFixed(4)},${c[1].toStringAsFixed(4)},${c[2].toStringAsFixed(4)}';

  ({List<double> adjStar, List<double> crossStar}) getVivEndpoints(List<double> targetChrom) {
    final key = '$texKeyPrefix|V|${chromKey(targetChrom)}';
    final cached = _lruGet(_textureVivEndpointCache, key);
    if (cached != null) return cached;
    final adjStar = solveSmoothEndpoint(
      kind: 0,
      curSelf: baseSelf,
      curAdj: baseAdj,
      curCross: baseCross,
      gMid: gMidNeutral,
      gHi: gHiNeutral,
      sim: simNeutral,
      targetChrom: targetChrom,
    );
    final crossStar = kCount >= 3
        ? solveSmoothEndpoint(
            kind: 1,
            curSelf: baseSelf,
            curAdj: adjStar,
            curCross: baseCross,
            gMid: gMidNeutral,
            gHi: gHiNeutral,
            sim: simNeutral,
            targetChrom: targetChrom,
          )
        : List<double>.from(baseCross);
    final ep = (
      adjStar: List<double>.unmodifiable(adjStar),
      crossStar: List<double>.unmodifiable(crossStar),
    );
    _lruPut(_textureVivEndpointCache, key, ep, 48);
    return ep;
  }

  List<double> getFadeEndpoint(
    List<double> epAdj,
    List<double> epCross,
    List<double> targetChrom,
  ) {
    final acKey = StringBuffer();
    for (var i = 0; i < kCount; i++) {
      acKey
        ..write(epAdj[i].toStringAsFixed(3))
        ..write(',')
        ..write(epCross[i].toStringAsFixed(3))
        ..write(';');
    }
    final key = '$texKeyPrefix|F|$acKey|${chromKey(targetChrom)}';
    final cached = _lruGet(_textureFadeEndpointCache, key);
    if (cached != null) return cached;
    final selfStar = List<double>.unmodifiable(
      solveSmoothEndpoint(
        kind: 2,
        curSelf: baseSelf,
        curAdj: epAdj,
        curCross: epCross,
        gMid: gMidNeutral,
        gHi: gHiNeutral,
        sim: simNeutral,
        targetChrom: targetChrom,
      ),
    );
    _lruPut(_textureFadeEndpointCache, key, selfStar, 64);
    return selfStar;
  }

  ({List<double> adj, List<double> cross, List<double> self}) solveFullEndpoint(
    List<double> targetChrom, {
    required bool solveViv,
    required bool solveFad,
  }) {
    var epAdj = List<double>.from(baseAdj);
    var epCross = List<double>.from(baseCross);
    var epSelf = List<double>.from(baseSelf);

    if (solveViv && viv > 1e-4 && kCount >= 2) {
      final vivEp = getVivEndpoints(targetChrom);
      for (var i = 0; i < kCount; i++) {
        epAdj[i] = (baseAdj[i] + (vivEp.adjStar[i] - baseAdj[i]) * viv).clamp(0.0, 1.0).toDouble();
        epCross[i] =
            (baseCross[i] + (vivEp.crossStar[i] - baseCross[i]) * viv).clamp(0.0, 1.0).toDouble();
      }
    }

    if (solveFad && fad > 1e-4) {
      final selfStar = getFadeEndpoint(epAdj, epCross, targetChrom);
      for (var i = 0; i < kCount; i++) {
        epSelf[i] = (baseSelf[i] + (selfStar[i] - baseSelf[i]) * fad).clamp(0.0, 1.0).toDouble();
      }
    }

    return (adj: epAdj, cross: epCross, self: epSelf);
  }

  final needVivBias = viv > 1e-4 && vivBias > 1e-4;
  final needFadBias = fad > 1e-4 && fadBias > 1e-4;
  final neutralEp = solveFullEndpoint(
    neutralTarget,
    solveViv: viv > 1e-4,
    solveFad: fad > 1e-4,
  );
  final biasedEp = (needVivBias || needFadBias)
      ? solveFullEndpoint(
          selRec,
          solveViv: needVivBias || (needFadBias && viv > 1e-4),
          solveFad: needFadBias,
        )
      : neutralEp;

  final nextAdj = needVivBias ? blendVec(neutralEp.adj, biasedEp.adj, vivBias) : neutralEp.adj;
  final nextCross =
      needVivBias ? blendVec(neutralEp.cross, biasedEp.cross, vivBias) : neutralEp.cross;
  final nextSelf = needFadBias ? blendVec(neutralEp.self, biasedEp.self, fadBias) : neutralEp.self;
  final nextTol = List<double>.from(baseTol);
  for (var i = 0; i < kCount; i++) {
    if (viv > 1e-4 && kCount >= 2) {
      nextTol[i] = math.max(nextTol[i], baseTol[i] + (workTol[i] - baseTol[i]) * viv);
    }
    if (fad > 1e-4) {
      nextTol[i] = math.max(nextTol[i], baseTol[i] + (workTol[i] - baseTol[i]) * fad);
    }
  }

  // Adaptive WB-locked brightness compensation: uniformly scale all chromogenic layers' gain
  // (up to 4.0) so overall D65 luminance remains constant while preserving chromaticity.
  final baseGain = List<double>.generate(kCount, (i) => chromoLayers[i].gain.clamp(0.01, 4.0).toDouble());
  double evalTotalD65Luma(
    List<double> sV,
    List<double> aV,
    List<double> cV,
    List<double> tV,
    List<double> gV,
  ) {
    double lumaFor(List<double> eNorms, List<List<double>> unitEmit) {
      final gates = List<double>.generate(kCount, (i) {
        final scaledE = eNorms[i] * (gV[i] / baseGain[i]);
        final bRel = (scaledE / (scaledE + 0.184)).clamp(0.0, 1.0).toDouble();
        final tau = 1.0 - 0.95 * tV[i].clamp(0.0, 1.0).toDouble();
        final excess = math.max(bRel - tau, 0.0);
        if (excess <= 1e-6) return 0.0;
        final u = (excess / math.max(1.0 - tau, 0.05)).clamp(0.0, 1.0).toDouble();
        return (u * u) / (u * u + (1.0 - u) * 0.28 + 1e-6);
      });
      final supp = List<double>.filled(kCount, 0.0);
      for (var i = 0; i < kCount; i++) {
        final gi = gates[i];
        if (gi <= 1e-6) continue;
        for (var j = 0; j < kCount; j++) {
          final dist = (i - j).abs();
          final st = dist == 0 ? sV[i] : (dist == 1 ? aV[i] : cV[i]);
          if (st <= 1e-5) continue;
          final addS = (st * gi).clamp(0.0, 1.0).toDouble();
          supp[j] = (supp[j] + addS - supp[j] * addS).clamp(0.0, 1.0).toDouble();
        }
      }
      var tr = 0.0, tg = 0.0, tb = 0.0;
      for (var k = 0; k < kCount; k++) {
        final rem = (1.0 - supp[k]).clamp(0.05, 1.0).toDouble();
        final gRatio = gV[k] / baseGain[k];
        tr += unitEmit[k][0] * rem * gRatio;
        tg += unitEmit[k][1] * rem * gRatio;
        tb += unitEmit[k][2] * rem * gRatio;
      }
      return 0.2627 * tr + 0.6780 * tg + 0.0593 * tb;
    }

    return 0.65 * lumaFor(simCur.eNormMid, simCur.unitEmitMid) +
        0.35 * lumaFor(simCur.eNormHi, simCur.unitEmitHi);
  }

  final yBefore = evalTotalD65Luma(baseSelf, baseAdj, baseCross, baseTol, baseGain);
  final maxBaseG = baseGain.fold<double>(0.01, math.max);
  final maxScale = (4.0 / maxBaseG).clamp(1.0, 4.0).toDouble();
  var gainScale = 1.0;
  for (var iter = 0; iter < 3; iter++) {
    final candG = List<double>.generate(kCount, (i) => (baseGain[i] * gainScale).clamp(0.01, 4.0).toDouble());
    final yCur = evalTotalD65Luma(nextSelf, nextAdj, nextCross, nextTol, candG);
    if (yCur > 1e-5 && yBefore > 1e-5) {
      gainScale = (gainScale * (yBefore / yCur)).clamp(1.0, maxScale).toDouble();
    }
  }

  final out = List<LayerItem>.from(curLayers);
  for (var i = 0; i < kCount; i++) {
    final idx = chromoIdx[i];
    final ch = out[idx].chromogenic!;
    final nextGain = (ch.gain * gainScale).clamp(0.0, 4.0).toDouble();
    out[idx] = out[idx].copyWith(
      chromogenic: ch.copyWith(
        vDirEnabled: viv > 1e-4 ? false : ch.vDirEnabled,
        inhibitionSelf: double.parse(nextSelf[i].toStringAsFixed(3)),
        inhibitionAdjacent: viv > 1e-4 ? double.parse(nextAdj[i].toStringAsFixed(3)) : ch.inhibitionAdjacent,
        inhibitionCross: viv > 1e-4 ? double.parse(nextCross[i].toStringAsFixed(3)) : ch.inhibitionCross,
        inhibitionTolerance: double.parse(nextTol[i].toStringAsFixed(3)),
        gain: double.parse(nextGain.toStringAsFixed(3)),
      ),
    );
  }
  return out;
}

// ============================================================================
// Style Card Slider Track Visualizers (Color Enhance + Color Warp + Color Purify)
// ============================================================================

/// Luma center slider gradient over dynamic full-image `[minEv, maxEv]`: smooth perceptual
/// dark-to-bright greyscale with subtle highlight over the active luma window.
List<Color> buildColorEnhanceLumaTrack(
  StyleCardItem card, {
  double minEv = -3.5,
  double maxEv = 3.5,
}) {
  const steps = 17;
  final span = math.max(maxEv - minEv, 1.0);
  return List<Color>.generate(steps, (i) {
    final t = i / (steps - 1);
    final ev = minEv + span * t;
    final w = tukeyWindow(ev, card.lumaEv, math.max(card.lumaRange, 0.4), 0.78);
    final baseG = (0.08 + 0.86 * math.pow(t, 0.85).toDouble()).clamp(0.0, 1.0);
    final tint = (baseG * (0.45 + 0.55 * w)).clamp(0.04, 1.0);
    return Color.from(alpha: 1.0, red: tint, green: tint, blue: tint);
  });
}

/// Luma range slider gradient: shows selected luminance band width expanding across dark-to-bright.
List<Color> buildColorEnhanceLumaRangeTrack(
  StyleCardItem card, {
  double minEv = -3.5,
  double maxEv = 3.5,
}) {
  const steps = 17;
  final span = math.max(maxEv - minEv, 1.0);
  final centerNorm = ((card.lumaEv - minEv) / span).clamp(0.0, 1.0);
  final baseG = (0.14 + 0.78 * centerNorm).clamp(0.0, 1.0);
  return List<Color>.generate(steps, (i) {
    final t = i / (steps - 1);
    final v = (baseG * (0.35 + 0.65 * t)).clamp(0.05, 1.0);
    return Color.from(alpha: 1.0, red: v, green: v, blue: v);
  });
}

/// Wavelength selector gradient (`380..780 nm`).
List<Color> buildWavelengthSelectorTrack(double centerNm, double tolNm) {
  const steps = 25;
  return List<Color>.generate(steps, (i) {
    final nm = 380.0 + (400.0 * i) / (steps - 1);
    final c = wavelengthToColor(nm);
    final w = tukeyWindow(nm, centerNm, math.max(tolNm, 16.0), 0.72);
    final gain = (0.28 + 0.72 * w).clamp(0.0, 1.0);
    return Color.from(
      alpha: 1.0,
      red: (c.r * gain).clamp(0.0, 1.0),
      green: (c.g * gain).clamp(0.0, 1.0),
      blue: (c.b * gain).clamp(0.0, 1.0),
    );
  });
}

/// Wavelength tolerance slider gradient: previews the selected hue expanding into neighboring wavelengths.
List<Color> buildWavelengthToleranceTrack(double centerNm) {
  const steps = 17;
  return List<Color>.generate(steps, (i) {
    final t = i / (steps - 1);
    final span = 16.0 + 204.0 * t;
    final nmL = (centerNm - span * 0.35).clamp(380.0, 780.0);
    final nmR = (centerNm + span * 0.35).clamp(380.0, 780.0);
    final cC = wavelengthToColor(centerNm);
    final cL = wavelengthToColor(nmL);
    final cR = wavelengthToColor(nmR);
    final r = (0.50 * cC.r + 0.25 * cL.r + 0.25 * cR.r).clamp(0.0, 1.0);
    final g = (0.50 * cC.g + 0.25 * cL.g + 0.25 * cR.g).clamp(0.0, 1.0);
    final b = (0.50 * cC.b + 0.25 * cL.b + 0.25 * cR.b).clamp(0.0, 1.0);
    return Color.from(alpha: 1.0, red: r, green: g, blue: b);
  });
}

/// Color Warp wavelength tolerance track with perceptual brightness showing the exact threshold
/// and total visible spectral energy of layers that strictly qualify for hue warping.
List<Color> buildColorWarpToleranceTrack(
  List<LayerItem> baseLayers,
  StyleCardItem card,
) {
  final chromos = baseLayers.where((l) => l.chromogenic != null).map((l) => l.chromogenic!).toList();
  // Precompute visible spectral energy per chromogenic layer
  final layerVisE = List<double>.filled(chromos.length, 0.0);
  var totalVisE = 0.0;
  for (var k = 0; k < chromos.length; k++) {
    final ch = chromos[k];
    var e = 0.0;
    for (var b = 0; b < 32; b++) {
      final nm = 380.0 + (400.0 * (b + 0.5)) / 32.0;
      final vis = visualVisibilityAtNm(nm);
      if (vis <= 1e-4) continue;
      var miss = 1.0;
      for (final src in ch.sources) {
        miss *= (1.0 - tukeyWindow(nm, src.wavelengthNm, src.toleranceNm, src.softness));
      }
      e += (1.0 - miss).clamp(0.0, 1.0) * vis;
    }
    layerVisE[k] = e;
    totalVisE += e;
  }

  const steps = 25;
  final centerNm = card.wavelengthNm;
  final cC = wavelengthToColor(centerNm);
  return List<Color>.generate(steps, (i) {
    final t = i / (steps - 1);
    final candTol = 16.0 + 204.0 * t;
    var qualE = 0.0;
    for (var k = 0; k < chromos.length; k++) {
      final w = _layerStrictWavelengthWeight(chromos[k], centerNm, candTol);
      if (w > 1e-4) {
        qualE += layerVisE[k] * w;
      }
    }
    final ratio = totalVisE > 1e-5 ? (qualE / totalVisE).clamp(0.0, 1.0) : 0.0;
    final lum = ratio <= 1e-4 ? 0.14 : (0.34 + 0.66 * math.pow(ratio, 0.50).toDouble()).clamp(0.14, 1.0);
    final nmL = (centerNm - candTol * 0.35).clamp(380.0, 780.0);
    final nmR = (centerNm + candTol * 0.35).clamp(380.0, 780.0);
    final cL = wavelengthToColor(nmL);
    final cR = wavelengthToColor(nmR);
    final r = ((0.50 * cC.r + 0.25 * cL.r + 0.25 * cR.r) * lum).clamp(0.0, 1.0);
    final g = ((0.50 * cC.g + 0.25 * cL.g + 0.25 * cR.g) * lum).clamp(0.0, 1.0);
    final b = ((0.50 * cC.b + 0.25 * cL.b + 0.25 * cR.b) * lum).clamp(0.0, 1.0);
    return Color.from(alpha: 1.0, red: r, green: g, blue: b);
  });
}

/// Color Enhance wavelength tolerance track with perceptual brightness showing how much
/// actual enhancement energy is available at each tolerance setting.
List<Color> buildColorEnhanceToleranceTrack(
  List<LayerItem> baseLayers,
  List<LayerItem> upstreamLayers,
  StyleCardItem card,
  StyleBaseProxy proxy,
) {
  const steps = 21;
  final centerNm = card.wavelengthNm;
  final cC = wavelengthToColor(centerNm);
  final isPos = card.enhance >= 0.0;
  return List<Color>.generate(steps, (i) {
    final t = i / (steps - 1);
    final candTol = 16.0 + 204.0 * t;
    final hw = _computeLayerHueWeights(baseLayers, centerNm, candTol);
    final match = _colorEnhanceProxyMatchStrength(card.copyWith(wavelengthTolLeft: candTol * 0.5, wavelengthTolRight: candTol * 0.5), proxy);
    var availRatio = 0.0;
    if (hw.coverage >= 0.08) {
      final hr = _computeEnhanceHeadroom(upstreamLayers, hw.posW, hw.compW, card.lumaEv, isPos);
      final budget = hr.gainHeadroom + hr.deductHeadroom;
      availRatio = ((budget * (0.65 + 0.35 * match) * hw.coverage) / 4.2).clamp(0.0, 1.0);
    }
    final lum = availRatio <= 1e-4 ? 0.14 : (0.28 + 0.72 * math.pow(availRatio, 0.55).toDouble()).clamp(0.14, 1.0);
    final nmL = (centerNm - candTol * 0.35).clamp(380.0, 780.0);
    final nmR = (centerNm + candTol * 0.35).clamp(380.0, 780.0);
    final cL = wavelengthToColor(nmL);
    final cR = wavelengthToColor(nmR);
    final r = ((0.50 * cC.r + 0.25 * cL.r + 0.25 * cR.r) * lum).clamp(0.0, 1.0);
    final g = ((0.50 * cC.g + 0.25 * cL.g + 0.25 * cR.g) * lum).clamp(0.0, 1.0);
    final b = ((0.50 * cC.b + 0.25 * cL.b + 0.25 * cR.b) * lum).clamp(0.0, 1.0);
    return Color.from(alpha: 1.0, red: r, green: g, blue: b);
  });
}

/// Converts a real simulated Rec.2020/linear RGB output `(r, g, b)` relative to baseline `(r0, g0, b0)`
/// into a track color whose hue is the exact highlighted chromaticity and whose brightness reflects
/// the real highlighting strength.
Color _simulatedShiftToTrackColor(
  List<double> rgb,
  List<double> baseRgb, {
  required double strengthGain,
  double floorLum = 0.08,
}) {
  final s = math.max(rgb[0] + rgb[1] + rgb[2], 1e-6);
  final s0 = math.max(baseRgb[0] + baseRgb[1] + baseRgb[2], 1e-6);
  final dr = rgb[0] / s - baseRgb[0] / s0;
  final dg = rgb[1] / s - baseRgb[1] / s0;
  final db = rgb[2] / s - baseRgb[2] / s0;
  final mag = math.sqrt(dr * dr + dg * dg + db * db);
  if (mag <= 1e-5) {
    return Color.from(alpha: 1.0, red: floorLum, green: floorLum, blue: floorLum);
  }
  final minD = math.min(dr, math.min(dg, db));
  final hr = math.max(0.0, dr - minD);
  final hg = math.max(0.0, dg - minD);
  final hb = math.max(0.0, db - minD);
  final maxH = math.max(hr, math.max(hg, hb));
  if (maxH <= 1e-6) {
    return Color.from(alpha: 1.0, red: floorLum, green: floorLum, blue: floorLum);
  }
  final nr = _linToSrgbChannel(hr / maxH);
  final ng = _linToSrgbChannel(hg / maxH);
  final nb = _linToSrgbChannel(hb / maxH);
  final intensity = math.pow((mag * strengthGain).clamp(0.0, 1.0).toDouble(), 0.65).toDouble();
  final lum = (floorLum + (1.0 - floorLum) * intensity).clamp(0.0, 1.0).toDouble();
  return Color.from(
    alpha: 1.0,
    red: (floorLum * (1.0 - intensity) + nr * lum).clamp(0.0, 1.0),
    green: (floorLum * (1.0 - intensity) + ng * lum).clamp(0.0, 1.0),
    blue: (floorLum * (1.0 - intensity) + nb * lum).clamp(0.0, 1.0),
  );
}

/// Shared helper: computes per-layer relative purify multiplier `(absRatio * pf) / basePf`
/// at a given `purifyStrength` using the cached fast endpoint solution.
List<double>? _evalPurifyLayerMultipliers(
  List<LayerItem> baseLayers,
  List<LayerItem> upstreamLayers,
  StyleCardItem card,
) {
  if (card.purifyStrength <= 1e-4) return null;
  final sol = _solveColorPurifyEndpoints(baseLayers, upstreamLayers, card);
  if (sol == null) return null;
  final st = sol.sampleAbsBypassAt(card.purifyStrength);
  final kCount = sol.chromoLayerIndices.length;
  return List<double>.generate(kCount, (k) {
    final absRatio = (st.abs[k] / math.max(sol.baseAbs[k], 0.08)).clamp(0.25, 2.5).toDouble();
    final pf = (1.0 - st.bypass[k].clamp(0.0, 0.85)).clamp(0.15, 1.0).toDouble();
    final pf0 = (1.0 - sol.baseBypass[k].clamp(0.0, 0.85)).clamp(0.15, 1.0).toDouble();
    return (absRatio * pf) / pf0;
  });
}

/// Color Enhance strength track (`-1 .. 0 .. +1`):
/// Simulates the actual per-layer Curve A deltaEv & Rec.2020 emission shift at every slider
/// position, coupled with the current card's `purifyStrength` and `hueShift`.
List<Color> buildColorEnhanceStrengthTrack(
  List<LayerItem> baseLayers,
  List<LayerItem> upstreamLayers,
  StyleCardItem card,
  StyleBaseProxy proxy,
) {
  final cacheKey = '${_layersFullSignature(baseLayers)}|${_layersFullSignature(upstreamLayers)}|'
      '${card.wavelengthNm.toStringAsFixed(2)}:${card.wavelengthTolLeft.toStringAsFixed(2)}:'
      '${card.wavelengthTolRight.toStringAsFixed(2)}:${card.wavelengthSoftness.toStringAsFixed(3)}|'
      '${card.lumaEv.toStringAsFixed(3)}:${card.lumaRangeLeft.toStringAsFixed(3)}:'
      '${card.lumaRangeRight.toStringAsFixed(3)}:${card.lumaSoftness.toStringAsFixed(3)}|'
      'P:${card.purifyStrength.toStringAsFixed(3)}|H:${card.hueShift.toStringAsFixed(3)}|'
      '${_proxySignature(proxy)}';
  final cached = _lruGet(_enhanceTrackCache, cacheKey);
  if (cached != null) return cached;

  final hw = _computeLayerHueWeightsAsym(
    baseLayers,
    card.wavelengthNm,
    card.wavelengthTolLeft,
    card.wavelengthTolRight,
    card.wavelengthSoftness,
  );
  final covScale = _smoothCoverageScale(hw.coverage);
  final proxyMatch = _colorEnhanceProxyMatchStrength(card, proxy);
  final upChromos = upstreamLayers.where((l) => l.chromogenic != null).toList();
  final purifyMul = _evalPurifyLayerMultipliers(baseLayers, upstreamLayers, card);
  final rawHueShift = card.hueShift.clamp(-0.5, 0.5).toDouble();

  final unitEmits = List<List<double>>.generate(upChromos.length, (i) {
    final ch = upChromos[i].chromogenic!;
    var emitHue = ch.curveBEnabled
        ? evaluateCurvePchip(ch.curveB, card.lumaEv, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
        : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
    // Couple with current card's Color Warp hue shift at lumaEv
    if (rawHueShift.abs() >= 1e-4 && i < hw.posW.length) {
      final pw = _smoothWeightGate(hw.posW[i]);
      final cw = _smoothWeightGate(hw.compW[i]);
      final warpW = ((pw + cw) * covScale).clamp(0.0, 1.0).toDouble();
      emitHue = (((emitHue + rawHueShift * warpW) % 1.0) + 1.0) % 1.0;
    }
    final rec = hueToRec2020Pure(emitHue);
    var g = ch.gain.clamp(0.05, 4.0).toDouble();
    // Couple with current card's Color Purify layer attenuation / boost
    if (purifyMul != null && i < purifyMul.length) {
      g *= purifyMul[i];
    }
    return [rec[0] * g, rec[1] * g, rec[2] * g];
  });
  var bR = 0.0, bG = 0.0, bB = 0.0;
  for (final e in unitEmits) {
    bR += e[0];
    bG += e[1];
    bB += e[2];
  }
  final baseRgb = [bR, bG, bB];

  const steps = 17;
  final result = List<Color>.unmodifiable(List<Color>.generate(steps, (i) {
    final v = -1.0 + 2.0 * (i / (steps - 1));
    if (v.abs() < 1e-4) {
      return const Color.from(alpha: 1.0, red: 0.14, green: 0.14, blue: 0.14);
    }
    final deltas = _computeColorEnhanceLayerDeltas(
      upstreamLayers,
      hw,
      card.lumaEv,
      v,
      proxyMatch,
    );
    var r = 0.0, g = 0.0, b = 0.0;
    for (var k = 0; k < unitEmits.length && k < deltas.length; k++) {
      final mul = math.pow(2.0, deltas[k].clamp(-3.0, 3.0)).toDouble();
      r += unitEmits[k][0] * mul;
      g += unitEmits[k][1] * mul;
      b += unitEmits[k][2] * mul;
    }
    return _simulatedShiftToTrackColor(
      [r, g, b],
      baseRgb,
      strengthGain: 2.8,
      floorLum: 0.12,
    );
  }));
  _lruPut(_enhanceTrackCache, cacheKey, result, 48);
  return result;
}

/// Color Warp hue shift track (`-180° .. 0° .. +180°`):
/// Simulates the actual weighted warped emission color of active layers at each shift position,
/// coupled with `upstreamLayers`, current card's `purifyStrength`, and current card's `enhance`.
List<Color> buildColorWarpShiftTrack(
  List<LayerItem> baseLayers,
  StyleCardItem card, {
  List<LayerItem>? upstreamLayers,
  StyleBaseProxy? proxy,
}) {
  final effLayers = upstreamLayers ?? baseLayers;
  final activeProxy = proxy ?? StyleBaseProxy.syntheticFallback();
  final cacheKey = '${_layersFullSignature(baseLayers)}|${_layersFullSignature(effLayers)}|'
      '${card.wavelengthNm.toStringAsFixed(2)}:${card.wavelengthTolLeft.toStringAsFixed(2)}:'
      '${card.wavelengthTolRight.toStringAsFixed(2)}:${card.wavelengthSoftness.toStringAsFixed(3)}|'
      '${card.lumaEv.toStringAsFixed(3)}:${card.lumaRangeLeft.toStringAsFixed(3)}:'
      '${card.lumaRangeRight.toStringAsFixed(3)}:${card.lumaSoftness.toStringAsFixed(3)}|'
      'P:${card.purifyStrength.toStringAsFixed(3)}|E:${card.enhance.toStringAsFixed(3)}|'
      '${card.enhance.abs() >= 1e-4 ? _proxySignature(activeProxy) : "0"}';
  final cached = _lruGet(_warpTrackCache, cacheKey);
  if (cached != null) return cached;

  final hw = _computeLayerHueWeightsAsym(
    baseLayers,
    card.wavelengthNm,
    card.wavelengthTolLeft,
    card.wavelengthTolRight,
    card.wavelengthSoftness,
  );
  final covScale = _smoothCoverageScale(hw.coverage);
  final effChromos = effLayers.where((l) => l.chromogenic != null).toList();
  final purifyMul = _evalPurifyLayerMultipliers(baseLayers, effLayers, card);
  final enhanceDeltas = card.enhance.abs() >= 1e-4
      ? _computeColorEnhanceLayerDeltas(
          effLayers,
          hw,
          card.lumaEv,
          card.enhance,
          _colorEnhanceProxyMatchStrength(card, activeProxy),
        )
      : null;

  final emitHues = <double>[];
  final warpWeights = <double>[];
  final layerScale = <double>[];
  var maxW = 0.0;
  var baseTargetEnergy = 0.0;
  var effTargetEnergy = 0.0;
  for (var i = 0; i < effChromos.length; i++) {
    final ch = effChromos[i].chromogenic!;
    final h = ch.curveBEnabled
        ? evaluateCurvePchip(ch.curveB, card.lumaEv, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
        : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
    emitHues.add(h);
    final pw = i < hw.posW.length ? _smoothWeightGate(hw.posW[i]) : 0.0;
    final cw = i < hw.compW.length ? _smoothWeightGate(hw.compW[i]) : 0.0;
    final w = ((pw + cw) * covScale).clamp(0.0, 1.0).toDouble();
    warpWeights.add(w);
    if (w > maxW) maxW = w;

    var relMul = 1.0;
    if (purifyMul != null && i < purifyMul.length) {
      relMul *= purifyMul[i];
    }
    if (enhanceDeltas != null && i < enhanceDeltas.length) {
      relMul *= math.pow(2.0, enhanceDeltas[i].clamp(-3.0, 3.0)).toDouble();
    }
    layerScale.add(relMul);
    final netTargetW = (pw - cw).clamp(0.0, 1.0).toDouble();
    if (netTargetW > 1e-4) {
      baseTargetEnergy += netTargetW;
      effTargetEnergy += netTargetW * relMul;
    }
  }
  final targetEnergyRatio = baseTargetEnergy > 1e-5
      ? (effTargetEnergy / baseTargetEnergy).clamp(0.12, 2.5).toDouble()
      : 1.0;
  // Smooth brightness modulation: dimming when target layers are suppressed (enhance < 0),
  // boosting gently when purified or enhanced positively, identity (1.0) at neutral.
  final energyLumMod = math.pow(targetEnergyRatio, 0.35).clamp(0.38, 1.25).toDouble();

  final fallbackHue = wavelengthToHueNorm(card.wavelengthNm);
  const steps = 25;
  final result = List<Color>.unmodifiable(List<Color>.generate(steps, (i) {
    final shift = -0.5 + (i / (steps - 1));
    if (covScale <= 1e-4 || maxW <= 1e-4) {
      final c = hueNormToColor((((fallbackHue + shift) % 1.0) + 1.0) % 1.0);
      return Color.from(
        alpha: 1.0,
        red: (0.08 + 0.08 * c.r).clamp(0.0, 1.0),
        green: (0.08 + 0.08 * c.g).clamp(0.0, 1.0),
        blue: (0.08 + 0.08 * c.b).clamp(0.0, 1.0),
      );
    }
    var tr = 0.0, tg = 0.0, tb = 0.0;
    var wSum = 0.0;
    for (var k = 0; k < effChromos.length; k++) {
      final pw = k < hw.posW.length ? _smoothWeightGate(hw.posW[k]) : 0.0;
      final ww = warpWeights[k];
      // Weight color display primarily by target layers' warped output, scaled by real purify+enhance energy
      final baseDispW = pw > 1e-4 ? pw : ww * 0.25;
      final dispW = baseDispW * layerScale[k];
      if (dispW <= 1e-4) continue;
      final shiftedHue = (((emitHues[k] + shift * ww) % 1.0) + 1.0) % 1.0;
      final rec = hueToRec2020Pure(shiftedHue);
      tr += rec[0] * dispW;
      tg += rec[1] * dispW;
      tb += rec[2] * dispW;
      wSum += dispW;
    }
    if (wSum <= 1e-5) {
      return const Color.from(alpha: 1.0, red: 0.10, green: 0.10, blue: 0.10);
    }
    final peak = math.max(tr, math.max(tg, tb));
    final nr = peak > 1e-6 ? _linToSrgbChannel(tr / peak) : 0.12;
    final ng = peak > 1e-6 ? _linToSrgbChannel(tg / peak) : 0.12;
    final nb = peak > 1e-6 ? _linToSrgbChannel(tb / peak) : 0.12;
    final energy = (covScale * math.pow(maxW, 0.55).toDouble() * energyLumMod).clamp(0.0, 1.0).toDouble();
    final lum = (0.12 + 0.88 * energy).clamp(0.0, 1.0).toDouble();
    return Color.from(
      alpha: 1.0,
      red: (nr * lum).clamp(0.0, 1.0),
      green: (ng * lum).clamp(0.0, 1.0),
      blue: (nb * lum).clamp(0.0, 1.0),
    );
  }));
  _lruPut(_warpTrackCache, cacheKey, result, 48);
  return result;
}

/// Color Purify strength track (`0 .. 1`):
/// Runs the exact two-stage Color Purify forward simulation at every slider position
/// using the fast `(abs, bypass)` path, coupled with current card's `enhance` and `hueShift`.
List<Color> buildColorPurifyStrengthTrack(
  List<LayerItem> baseLayers,
  List<LayerItem> upstreamLayers,
  StyleCardItem card, {
  StyleBaseProxy? proxy,
}) {
  final activeProxy = proxy ?? StyleBaseProxy.syntheticFallback();
  final hasEnh = card.enhance.abs() >= 1e-4;
  final hasHue = card.hueShift.abs() >= 1e-4;
  final cacheKey = '${_layersFullSignature(baseLayers)}|${_layersFullSignature(upstreamLayers)}|'
      '${card.wavelengthNm.toStringAsFixed(2)}:${card.wavelengthTolLeft.toStringAsFixed(2)}:'
      '${card.wavelengthTolRight.toStringAsFixed(2)}:${card.wavelengthSoftness.toStringAsFixed(3)}|'
      '${(hasEnh || hasHue) ? "${card.lumaEv.toStringAsFixed(3)}:${card.lumaRangeLeft.toStringAsFixed(3)}:${card.lumaRangeRight.toStringAsFixed(3)}:${card.lumaSoftness.toStringAsFixed(3)}" : "0"}|'
      'E:${card.enhance.toStringAsFixed(3)}|H:${card.hueShift.toStringAsFixed(3)}|'
      '${hasEnh ? _proxySignature(activeProxy) : "0"}';
  final cached = _lruGet(_purifyTrackCache, cacheKey);
  if (cached != null) return cached;

  final sol = _solveColorPurifyEndpoints(baseLayers, upstreamLayers, card);
  const steps = 17;
  if (sol == null) {
    final dark = List<Color>.unmodifiable(
      List<Color>.filled(
        steps,
        const Color.from(alpha: 1.0, red: 0.08, green: 0.08, blue: 0.08),
      ),
    );
    _lruPut(_purifyTrackCache, cacheKey, dark, 48);
    return dark;
  }

  final kCount = sol.chromoLayerIndices.length;
  var effEmit = sol.unitEmit;
  if (hasEnh || hasHue) {
    final hw = _computeLayerHueWeightsAsym(
      baseLayers,
      card.wavelengthNm,
      card.wavelengthTolLeft,
      card.wavelengthTolRight,
      card.wavelengthSoftness,
    );
    final covScale = _smoothCoverageScale(hw.coverage);
    final enhanceDeltas = hasEnh
        ? _computeColorEnhanceLayerDeltas(
            upstreamLayers,
            hw,
            card.lumaEv,
            card.enhance,
            _colorEnhanceProxyMatchStrength(card, activeProxy),
          )
        : null;
    final rawHueShift = card.hueShift.clamp(-0.5, 0.5).toDouble();
    final upChromos = upstreamLayers.where((l) => l.chromogenic != null).toList();
    effEmit = List<List<double>>.generate(kCount, (k) {
      var vec = sol.unitEmit[k];
      if (hasHue && k < upChromos.length && k < hw.posW.length) {
        final pw = _smoothWeightGate(hw.posW[k]);
        final cw = _smoothWeightGate(hw.compW[k]);
        final warpW = ((pw + cw) * covScale).clamp(0.0, 1.0).toDouble();
        if (warpW > 1e-4) {
          final ch = upChromos[k].chromogenic!;
          final baseHue = ch.curveBEnabled
              ? evaluateCurvePchip(ch.curveB, card.lumaEv, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
              : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
          final shiftedHue = (((baseHue + rawHueShift * warpW) % 1.0) + 1.0) % 1.0;
          final shiftedRec = hueToRec2020Pure(shiftedHue);
          final origSum = math.max(vec[0] + vec[1] + vec[2], 1e-6);
          final recSum = math.max(shiftedRec[0] + shiftedRec[1] + shiftedRec[2], 1e-6);
          final scale = origSum / recSum;
          vec = [shiftedRec[0] * scale, shiftedRec[1] * scale, shiftedRec[2] * scale];
        }
      }
      if (enhanceDeltas != null && k < enhanceDeltas.length) {
        final mul = math.pow(2.0, enhanceDeltas[k].clamp(-3.0, 3.0)).toDouble();
        vec = [vec[0] * mul, vec[1] * mul, vec[2] * mul];
      }
      return vec;
    });
  }

  List<double> evalCoupledRgb(List<double> absV, List<double> bypassV) {
    var tr = 0.0, tg = 0.0, tb = 0.0;
    for (var k = 0; k < kCount; k++) {
      final absRatio = (absV[k] / math.max(sol.baseAbs[k], 0.08)).clamp(0.25, 2.5).toDouble();
      final pf = (1.0 - bypassV[k].clamp(0.0, 0.85)).clamp(0.15, 1.0).toDouble();
      final eff = absRatio * pf;
      tr += effEmit[k][0] * eff;
      tg += effEmit[k][1] * eff;
      tb += effEmit[k][2] * eff;
    }
    return [tr, tg, tb];
  }

  final baseRgb = evalCoupledRgb(sol.baseAbs, sol.baseBypass);
  final result = List<Color>.unmodifiable(List<Color>.generate(steps, (i) {
    final s = i / (steps - 1);
    if (s <= 1e-4) {
      return const Color.from(alpha: 1.0, red: 0.08, green: 0.08, blue: 0.08);
    }
    final st = sol.sampleAbsBypassAt(s);
    final rgb = evalCoupledRgb(st.abs, st.bypass);
    return _simulatedShiftToTrackColor(
      rgb,
      baseRgb,
      strengthGain: 3.4,
      floorLum: 0.08,
    );
  }));
  _lruPut(_purifyTrackCache, cacheKey, result, 48);
  return result;
}

/// Color Purify wavelength tolerance track (retained for backward compatibility).
List<Color> buildColorPurifyToleranceTrack(
  List<LayerItem> baseLayers,
  List<LayerItem> upstreamLayers,
  StyleCardItem card,
) {
  const steps = 21;
  final centerNm = card.wavelengthNm;
  final cC = wavelengthToColor(centerNm);
  return List<Color>.generate(steps, (i) {
    final t = i / (steps - 1);
    final candTol = 16.0 + 204.0 * t;
    final candCard = card.copyWith(wavelengthTolLeft: candTol * 0.5, wavelengthTolRight: candTol * 0.5);
    final sol = _solveColorPurifyEndpoints(baseLayers, upstreamLayers, candCard);
    final ratio = sol?.coverageScale ?? 0.0;
    final lum = ratio <= 1e-4 ? 0.14 : (0.28 + 0.72 * math.pow(ratio, 0.55).toDouble()).clamp(0.14, 1.0);
    final nmL = (centerNm - candTol * 0.35).clamp(380.0, 780.0);
    final nmR = (centerNm + candTol * 0.35).clamp(380.0, 780.0);
    final cL = wavelengthToColor(nmL);
    final cR = wavelengthToColor(nmR);
    final r = ((0.50 * cC.r + 0.25 * cL.r + 0.25 * cR.r) * lum).clamp(0.0, 1.0);
    final g = ((0.50 * cC.g + 0.25 * cL.g + 0.25 * cR.g) * lum).clamp(0.0, 1.0);
    final b = ((0.50 * cC.b + 0.25 * cL.b + 0.25 * cR.b) * lum).clamp(0.0, 1.0);
    return Color.from(alpha: 1.0, red: r, green: g, blue: b);
  });
}


/// Style-card Texture Control compiler:
/// Maps the card's `textureControlCurve` (`x in [0, 1]` high-freq -> low-freq, `y in [0, 2]`)
/// onto all spectrally matching chromogenic layers' `textureActivationCurve` parameters,
/// composing smoothly across multiple stacked style cards.
List<LayerItem> _applyStyleTextureControl(
  List<LayerItem> curLayers,
  StyleCardItem card,
) {
  if (!card.hasActiveTextureControl) return curLayers;

  final chromoIndices = <int>[];
  final chromoLayers = <ChromogenicLayer>[];
  for (var i = 0; i < curLayers.length; i++) {
    final ch = curLayers[i].chromogenic;
    if (curLayers[i].visible && ch != null) {
      chromoIndices.add(i);
      chromoLayers.add(ch);
    }
  }
  final kCount = chromoLayers.length;
  if (kCount == 0) return curLayers;

  final cardHalfL = card.wavelengthTolLeft.clamp(8.0, 400.0).toDouble();
  final cardHalfR = card.wavelengthTolRight.clamp(8.0, 400.0).toDouble();
  final cardSoft = card.wavelengthSoftness.clamp(0.0, 1.0).toDouble();
  final layerRel = List<double>.filled(kCount, 0.0);

  for (var i = 0; i < kCount; i++) {
    final ch = chromoLayers[i];
    var maxW = 0.0;
    for (final src in ch.sources) {
      final d = src.wavelengthNm - card.wavelengthNm;
      final hw = d < 0 ? cardHalfL : cardHalfR;
      final w = tukeyWindow(src.wavelengthNm, card.wavelengthNm, hw * 2.0, cardSoft).clamp(0.0, 1.0);
      if (w > maxW) maxW = w;
    }
    for (final src in ch.sources) {
      final d = card.wavelengthNm - src.wavelengthNm;
      final hw = d < 0 ? src.effectiveLeftHalfNm : src.effectiveRightHalfNm;
      final w = tukeyWindow(card.wavelengthNm, src.wavelengthNm, hw * 2.0, src.softness).clamp(0.0, 1.0);
      if (w > maxW) maxW = w;
    }
    layerRel[i] = maxW;
  }

  var maxRel = 0.0;
  var bestRelIdx = 0;
  for (var i = 0; i < kCount; i++) {
    if (layerRel[i] > maxRel) {
      maxRel = layerRel[i];
      bestRelIdx = i;
    }
  }
  if (maxRel < 0.08) {
    var bestDist = double.infinity;
    for (var i = 0; i < kCount; i++) {
      final ch = chromoLayers[i];
      final nm = ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0;
      final d = (nm - card.wavelengthNm).abs();
      if (d < bestDist) {
        bestDist = d;
        bestRelIdx = i;
      }
    }
    layerRel[bestRelIdx] = 1.0;
    maxRel = 1.0;
  }

  final out = List<LayerItem>.from(curLayers);
  final cardCurve = card.textureControlCurve.sanitized(xMin: 0.0, xMax: 1.0, minY: 0.0, maxY: 2.0);

  for (var i = 0; i < kCount; i++) {
    final rawW = layerRel[i];
    if (rawW < 0.05) continue;
    final effW = (rawW / math.max(maxRel, 0.15)).clamp(0.0, 1.0).toDouble();
    final layerIdx = chromoIndices[i];
    final ch = chromoLayers[i];

    final Curve1D nextCurve;
    if (!ch.hasActiveTextureActivation) {
      // Clean single-card pass: preserve exact control points scaled around y = 1.0
      nextCurve = Curve1D(
        points: cardCurve.points
            .map((pt) => CurvePoint(
                  x: pt.x,
                  y: (1.0 + effW * (pt.y - 1.0)).clamp(0.0, 2.0).toDouble(),
                ))
            .toList(),
      );
    } else {
      // Multi-card composition: blend additively around neutral y = 1.0 on a 13-point grid
      const samples = 13;
      final existing = ch.effectiveTextureActivationCurve;
      final pts = <CurvePoint>[];
      for (var k = 0; k < samples; k++) {
        final x = k / (samples - 1);
        final yCur = evaluateCurvePchip(
          existing,
          x,
          CurveExtrapolation.horizontalClamp,
          minY: 0.0,
          maxY: 2.0,
        );
        final yCard = evaluateCurvePchip(
          cardCurve,
          x,
          CurveExtrapolation.horizontalClamp,
          minY: 0.0,
          maxY: 2.0,
        );
        final yMerged = (yCur + effW * (yCard - 1.0)).clamp(0.0, 2.0).toDouble();
        pts.add(CurvePoint(x: x, y: double.parse(yMerged.toStringAsFixed(4))));
      }
      nextCurve = Curve1D(points: pts);
    }

    out[layerIdx] = out[layerIdx].copyWith(
      chromogenic: ch.copyWith(
        textureActivationCurve: nextCurve,
        textureActivationEnabled: true,
      ),
    );
  }
  return out;
}

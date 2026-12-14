import 'dart:math' as math;

import 'curve_math.dart';
import 'edit_document.dart';
import 'style_stack.dart';

enum SpectralPointKind {
  sense('sense'),
  exclude('exclude');

  const SpectralPointKind(this.wire);
  final String wire;

  static SpectralPointKind fromWire(String? w) =>
      values.firstWhere((e) => e.wire == w, orElse: () => sense);
}

enum SpectralInitStyle {
  film('film'),
  natural('natural');

  const SpectralInitStyle(this.wire);
  final String wire;

  static SpectralInitStyle fromWire(String? w) =>
      values.firstWhere((e) => e.wire == w, orElse: () => film);
}

class SpectralKeypoint {
  const SpectralKeypoint({
    required this.id,
    required this.wavelengthNm,
    required this.tolerance,
    this.kind = SpectralPointKind.sense,
    this.sensitivityCurve,
    this.scatterAbove = false,
  });

  final String id;
  final double wavelengthNm;
  final double tolerance;
  final SpectralPointKind kind;
  final Curve1D? sensitivityCurve;
  final bool scatterAbove;

  Curve1D get effectiveSensitivityCurve =>
      (sensitivityCurve != null && sensitivityCurve!.points.length >= 2)
          ? sensitivityCurve!
          : Curve1D.flatSensitivityIdentity();

  SpectralKeypoint copyWith({
    String? id,
    double? wavelengthNm,
    double? tolerance,
    SpectralPointKind? kind,
    Curve1D? sensitivityCurve,
    bool? scatterAbove,
    bool clearSensitivityCurve = false,
  }) {
    final resolvedKind = kind ?? this.kind;
    return SpectralKeypoint(
      id: id ?? this.id,
      wavelengthNm: (wavelengthNm ?? this.wavelengthNm).clamp(380.0, 780.0),
      tolerance: (tolerance ?? this.tolerance).clamp(0.05, 3.0),
      kind: resolvedKind,
      sensitivityCurve: clearSensitivityCurve ? null : (sensitivityCurve ?? this.sensitivityCurve),
      scatterAbove: resolvedKind == SpectralPointKind.sense
          ? (scatterAbove ?? this.scatterAbove)
          : false,
    );
  }

  Map<String, dynamic> toJson() => {
        'id': id,
        'wavelength_nm': wavelengthNm,
        'tolerance': tolerance,
        'kind': kind.wire,
        if (sensitivityCurve != null && !isFlatSensitivityCurve(sensitivityCurve))
          'sensitivity_curve': sensitivityCurve!.toJson(),
        if (kind == SpectralPointKind.sense && scatterAbove) 'scatter_above': true,
      };

  factory SpectralKeypoint.fromJson(Map<String, dynamic> json) {
    final parsedKind = SpectralPointKind.fromWire(json['kind'] as String?);
    return SpectralKeypoint(
      id: json['id'] as String? ?? 'kp',
      wavelengthNm: ((json['wavelength_nm'] as num?)?.toDouble() ?? 536.0).clamp(380.0, 780.0),
      tolerance: ((json['tolerance'] as num?)?.toDouble() ?? 1.0).clamp(0.05, 3.0),
      kind: parsedKind,
      sensitivityCurve: json['sensitivity_curve'] != null
          ? Curve1D.fromJson(json['sensitivity_curve'] as Map<String, dynamic>).sanitized(
              xMin: 0.0,
              xMax: 1.0,
              minY: 0.0,
              maxY: 2.0,
            )
          : null,
      scatterAbove: parsedKind == SpectralPointKind.sense && (json['scatter_above'] as bool? ?? false),
    );
  }

  static bool _curvesEqual(Curve1D? a, Curve1D? b) {
    final flatA = isFlatSensitivityCurve(a);
    final flatB = isFlatSensitivityCurve(b);
    if (flatA && flatB) return true;
    if (flatA != flatB) return false;
    final pa = a!.points;
    final pb = b!.points;
    if (pa.length != pb.length) return false;
    for (var i = 0; i < pa.length; i++) {
      if ((pa[i].x - pb[i].x).abs() > 1e-5 || (pa[i].y - pb[i].y).abs() > 1e-5) {
        return false;
      }
    }
    return true;
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is SpectralKeypoint &&
          id == other.id &&
          (wavelengthNm - other.wavelengthNm).abs() < 1e-6 &&
          (tolerance - other.tolerance).abs() < 1e-6 &&
          kind == other.kind &&
          scatterAbove == other.scatterAbove &&
          _curvesEqual(sensitivityCurve, other.sensitivityCurve);

  @override
  int get hashCode => Object.hash(
        id,
        wavelengthNm,
        tolerance,
        kind,
        scatterAbove,
        isFlatSensitivityCurve(sensitivityCurve) ? 0 : sensitivityCurve!.points.length,
      );
}

const Curve1D _filmBlueSensitivityCurve = Curve1D(
  points: [
    CurvePoint(x: 0.00, y: 0.854),
    CurvePoint(x: 0.25, y: 0.945),
    CurvePoint(x: 0.50, y: 1.055),
    CurvePoint(x: 0.78, y: 1.025),
    CurvePoint(x: 1.00, y: 0.925),
  ],
);

const Curve1D _filmGreenSensitivityCurve = Curve1D(
  points: [
    CurvePoint(x: 0.00, y: 0.920),
    CurvePoint(x: 0.25, y: 0.985),
    CurvePoint(x: 0.52, y: 1.045),
    CurvePoint(x: 0.78, y: 1.055),
    CurvePoint(x: 1.00, y: 0.965),
  ],
);

const Curve1D _filmRedSensitivityCurve = Curve1D(
  points: [
    CurvePoint(x: 0.00, y: 0.918),
    CurvePoint(x: 0.25, y: 1.063),
    CurvePoint(x: 0.55, y: 1.005),
    CurvePoint(x: 0.82, y: 0.909),
    CurvePoint(x: 1.00, y: 0.870),
  ],
);

class SpectralInitConfig {
  const SpectralInitConfig({
    this.style = SpectralInitStyle.natural,
    this.scattering = 0.0,
    required this.keypoints,
    this.styleCards = const [],
  });

  final SpectralInitStyle style;
  final double scattering;
  final List<SpectralKeypoint> keypoints;
  final List<StyleCardItem> styleCards;

  factory SpectralInitConfig.defaults() => const SpectralInitConfig(
        style: SpectralInitStyle.natural,
        scattering: 0.0,
        keypoints: [
          SpectralKeypoint(
            id: 'kp_blue',
            wavelengthNm: 442.0,
            tolerance: 1.20,
            kind: SpectralPointKind.sense,
          ),
          SpectralKeypoint(
            id: 'kp_green',
            wavelengthNm: 536.0,
            tolerance: 1.20,
            kind: SpectralPointKind.sense,
          ),
          SpectralKeypoint(
            id: 'kp_red',
            wavelengthNm: 620.0,
            tolerance: 1.20,
            kind: SpectralPointKind.sense,
          ),
        ],
      );

  /// Built-in Film preset config with classic Kodak Portra / Vision3-inspired
  /// per-band spectral sensitivity curves and focused narrow bands for higher color separation.
  factory SpectralInitConfig.filmDefaults() => const SpectralInitConfig(
        style: SpectralInitStyle.film,
        scattering: 0.1,
        keypoints: [
          SpectralKeypoint(
            id: 'kp_blue',
            wavelengthNm: 442.0,
            tolerance: 0.72,
            kind: SpectralPointKind.sense,
            sensitivityCurve: _filmBlueSensitivityCurve,
          ),
          SpectralKeypoint(
            id: 'kp_green',
            wavelengthNm: 546.0,
            tolerance: 0.78,
            kind: SpectralPointKind.sense,
            sensitivityCurve: _filmGreenSensitivityCurve,
          ),
          SpectralKeypoint(
            id: 'kp_red',
            wavelengthNm: 620.0,
            tolerance: 0.72,
            kind: SpectralPointKind.sense,
            sensitivityCurve: _filmRedSensitivityCurve,
            scatterAbove: true,
          ),
        ],
      );

  List<SpectralKeypoint> get sensePoints =>
      keypoints.where((k) => k.kind == SpectralPointKind.sense).toList();

  List<SpectralKeypoint> get excludePoints =>
      keypoints.where((k) => k.kind == SpectralPointKind.exclude).toList();

  SpectralInitConfig copyWith({
    SpectralInitStyle? style,
    double? scattering,
    List<SpectralKeypoint>? keypoints,
    List<StyleCardItem>? styleCards,
  }) =>
      SpectralInitConfig(
        style: style ?? this.style,
        scattering: (scattering ?? this.scattering).clamp(0.0, 1.0).toDouble(),
        keypoints: keypoints ?? List<SpectralKeypoint>.from(this.keypoints),
        styleCards: styleCards ?? List<StyleCardItem>.from(this.styleCards),
      );

  Map<String, dynamic> toJson() => {
        'style': style.wire,
        'scattering': scattering,
        'keypoints': keypoints.map((k) => k.toJson()).toList(),
        if (styleCards.isNotEmpty)
          'style_cards': styleCards.map((c) => c.toJson()).toList(),
      };

  factory SpectralInitConfig.fromJson(Map<String, dynamic> json) {
    final parsed = (json['keypoints'] as List<dynamic>? ?? const [])
        .map((e) => SpectralKeypoint.fromJson(e as Map<String, dynamic>))
        .toList();
    final hasSense = parsed.any((k) => k.kind == SpectralPointKind.sense);
    final parsedCards = (json['style_cards'] as List<dynamic>? ?? const [])
        .map((e) => StyleCardItem.fromJson(e as Map<String, dynamic>))
        .toList();
    final parsedStyle = json.containsKey('style')
        ? SpectralInitStyle.fromWire(json['style'] as String?)
        : SpectralInitStyle.natural;
    final parsedScatter = json['scattering'] is num
        ? (json['scattering'] as num).toDouble().clamp(0.0, 1.0).toDouble()
        : (parsedStyle == SpectralInitStyle.film ? 0.08 : 0.0);
    return SpectralInitConfig(
      style: parsedStyle,
      scattering: parsedScatter,
      keypoints: hasSense ? parsed : SpectralInitConfig.defaults().keypoints,
      styleCards: parsedCards,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    if (other is! SpectralInitConfig ||
        style != other.style ||
        (scattering - other.scattering).abs() > 1e-6) return false;
    if (keypoints.length != other.keypoints.length) return false;
    if (styleCards.length != other.styleCards.length) return false;
    for (var i = 0; i < keypoints.length; i++) {
      if (keypoints[i] != other.keypoints[i]) return false;
    }
    for (var i = 0; i < styleCards.length; i++) {
      final a = styleCards[i];
      final b = other.styleCards[i];
      if (a.id != b.id ||
          a.orderIndex != b.orderIndex ||
          a.enabled != b.enabled ||
          a.enhance != b.enhance ||
          a.hueShift != b.hueShift ||
          a.purifyStrength != b.purifyStrength ||
          a.vividness != b.vividness ||
          a.fade != b.fade ||
          a.wavelengthNm != b.wavelengthNm ||
          a.wavelengthTolLeft != b.wavelengthTolLeft ||
          a.wavelengthTolRight != b.wavelengthTolRight ||
          a.wavelengthAsym != b.wavelengthAsym ||
          a.wavelengthSoftness != b.wavelengthSoftness ||
          a.lumaEv != b.lumaEv ||
          a.lumaRangeLeft != b.lumaRangeLeft ||
          a.lumaRangeRight != b.lumaRangeRight ||
          a.lumaAsym != b.lumaAsym ||
          a.lumaSoftness != b.lumaSoftness ||
          a.textureControlEnabled != b.textureControlEnabled ||
          a.textureControlCurve.points.length != b.textureControlCurve.points.length ||
          !List.generate(
            a.textureControlCurve.points.length,
            (k) =>
                a.textureControlCurve.points[k].x == b.textureControlCurve.points[k].x &&
                a.textureControlCurve.points[k].y == b.textureControlCurve.points[k].y,
          ).every((eq) => eq)) {
        return false;
      }
    }
    return true;
  }

  @override
  int get hashCode => Object.hash(style, scattering.toStringAsFixed(4), Object.hashAll(keypoints), styleCards.length);
}

/// Strictly linear normalized coordinate `[0.0, 1.0]` mapping physical wavelengths `[380, 780] nm`
/// onto the horizontal full-spectrum ribbon (Violet -> Blue -> Cyan -> Green -> Yellow -> Orange -> Red, no magenta).
double wavelengthToRibbonFraction(double nm) =>
    ((nm.clamp(380.0, 780.0) - 380.0) / 400.0).clamp(0.0, 1.0);

double ribbonFractionToWavelength(double fraction) =>
    (380.0 + fraction.clamp(0.0, 1.0) * 400.0).clamp(380.0, 780.0);

class VoronoiSenseBand {
  const VoronoiSenseBand({
    required this.keypoint,
    required this.leftNm,
    required this.rightNm,
    required this.toleranceNm,
    required this.normalizedShare,
  });

  final SpectralKeypoint keypoint;
  final double leftNm;
  final double rightNm;
  final double toleranceNm;
  final double normalizedShare;
}

/// Maps a sense keypoint's tolerance `[0.05, 3.0]` symmetrically to a full spectral width in nm.
double senseToleranceNm(double tolerance) =>
    (16.0 + 104.0 * tolerance.clamp(0.05, 3.0)).clamp(16.0, 328.0).toDouble();

/// Stage 1: Compute independent, symmetric sense bands directly from each keypoint's
/// wavelength and tolerance without forcing full-spectrum Voronoi stretching.
/// Bands are allowed to overlap freely and leave unabsorbed gaps.
Map<String, VoronoiSenseBand> computeNormalizedVoronoiBands(
  List<SpectralKeypoint> keypoints,
) {
  final sense = keypoints.where((k) => k.kind == SpectralPointKind.sense).toList();
  if (sense.isEmpty) return const {};

  final totalTol = sense.fold<double>(0.0, (acc, k) => acc + math.max(k.tolerance, 0.05));
  final out = <String, VoronoiSenseBand>{};
  for (final kp in sense) {
    final tolNm = senseToleranceNm(kp.tolerance);
    final halfW = tolNm * 0.5;
    final l = (kp.wavelengthNm - halfW).clamp(380.0, 780.0).toDouble();
    final r = (kp.wavelengthNm + halfW).clamp(380.0, 780.0).toDouble();
    final share = math.max(kp.tolerance, 0.05) / math.max(totalTol, 1e-6);
    out[kp.id] = VoronoiSenseBand(
      keypoint: kp,
      leftNm: l,
      rightNm: r,
      toleranceNm: tolNm,
      normalizedShare: share,
    );
  }
  return out;
}

double excludeHalfWidthNm(double tolerance) => 8.0 + 72.0 * tolerance.clamp(0.05, 3.0);

/// Subtracts all exclusion intervals `[ex.nm - halfW, ex.nm + halfW]` from a sense band's
/// `[leftNm, rightNm]` span. When no exclusion cuts the band, preserves exact symmetric
/// tolerance (`toleranceLeftNm = null, toleranceRightNm = null`) with no near-IR/UV caps.
List<WavelengthSource> computeBandSourcesWithExcludes(
  VoronoiSenseBand band,
  List<SpectralKeypoint> excludes,
) {
  final kp = band.keypoint;
  final sensCurve = isFlatSensitivityCurve(kp.sensitivityCurve) ? null : kp.sensitivityCurve;
  final center = kp.wavelengthNm.clamp(380.0, 780.0).toDouble();
  final bandLo = band.leftNm.clamp(380.0, 780.0).toDouble();
  final bandHi = band.rightNm.clamp(380.0, 780.0).toDouble();
  const double defaultSoft = 0.36;

  if (excludes.isEmpty) {
    return [
      WavelengthSource(
        wavelengthNm: double.parse(center.toStringAsFixed(1)),
        toleranceNm: double.parse(band.toleranceNm.toStringAsFixed(1)),
        toleranceLeftNm: null,
        toleranceRightNm: null,
        softness: defaultSoft,
        sensitivityCurve: sensCurve,
      ),
    ];
  }

  var intervals = <(double, double)>[(bandLo, bandHi)];
  for (final ex in excludes) {
    final halfW = excludeHalfWidthNm(ex.tolerance);
    final exLo = (ex.wavelengthNm - halfW).clamp(380.0, 780.0);
    final exHi = (ex.wavelengthNm + halfW).clamp(380.0, 780.0);
    if (exHi <= exLo) continue;

    final next = <(double, double)>[];
    for (final iv in intervals) {
      final lo = iv.$1;
      final hi = iv.$2;
      if (exHi <= lo + 0.5 || exLo >= hi - 0.5) {
        next.add(iv);
      } else {
        if (exLo > lo) next.add((lo, exLo));
        if (exHi < hi) next.add((exHi, hi));
      }
    }
    intervals = next;
  }

  // If the band was completely untouched by exclusions, keep symmetric tolerance mode.
  if (intervals.length == 1 &&
      (intervals.first.$1 - bandLo).abs() <= 0.5 &&
      (intervals.first.$2 - bandHi).abs() <= 0.5) {
    return [
      WavelengthSource(
        wavelengthNm: double.parse(center.toStringAsFixed(1)),
        toleranceNm: double.parse(band.toleranceNm.toStringAsFixed(1)),
        toleranceLeftNm: null,
        toleranceRightNm: null,
        softness: defaultSoft,
        sensitivityCurve: sensCurve,
      ),
    ];
  }

  // Filter out microscopic slivers (< 8nm) that would add noise without meaningful spectral area
  final surviving = intervals.where((iv) => (iv.$2 - iv.$1) >= 8.0).toList();
  if (surviving.isEmpty) {
    if (intervals.isNotEmpty) {
      intervals.sort((a, b) => (b.$2 - b.$1).compareTo(a.$2 - a.$1));
      final best = intervals.first;
      if ((best.$2 - best.$1) >= 2.0) {
        surviving.add(best);
      }
    }
    if (surviving.isEmpty) {
      return [
        WavelengthSource(
          wavelengthNm: double.parse(center.toStringAsFixed(1)),
          toleranceNm: 16.0,
          softness: defaultSoft,
          sensitivityCurve: sensCurve,
        ),
      ];
    }
  }

  // Sort so the interval containing (or closest to) kp.wavelengthNm is first,
  // preserving natural emission hue when Curve B is disabled.
  surviving.sort((a, b) {
    double distTo(double lo, double hi) {
      if (center >= lo && center <= hi) return 0.0;
      return math.min((center - lo).abs(), (center - hi).abs());
    }
    return distTo(a.$1, a.$2).compareTo(distTo(b.$1, b.$2));
  });

  return surviving.map((iv) {
    final lo = iv.$1;
    final hi = iv.$2;
    if (center >= lo + 2.0 && center <= hi - 2.0) {
      final leftHalf = math.max(center - lo, 5.0).clamp(5.0, 400.0).toDouble();
      final rightHalf = math.max(hi - center, 5.0).clamp(5.0, 400.0).toDouble();
      if ((leftHalf - rightHalf).abs() < 1.0) {
        return WavelengthSource(
          wavelengthNm: double.parse(center.toStringAsFixed(1)),
          toleranceNm: double.parse((leftHalf + rightHalf).toStringAsFixed(1)),
          toleranceLeftNm: null,
          toleranceRightNm: null,
          softness: defaultSoft,
          sensitivityCurve: sensCurve,
        );
      }
      return WavelengthSource(
        wavelengthNm: double.parse(center.toStringAsFixed(1)),
        toleranceNm: double.parse((leftHalf + rightHalf).toStringAsFixed(1)),
        toleranceLeftNm: double.parse(leftHalf.toStringAsFixed(1)),
        toleranceRightNm: double.parse(rightHalf.toStringAsFixed(1)),
        softness: defaultSoft,
        sensitivityCurve: sensCurve,
      );
    }
    final subCenter = (0.5 * (lo + hi)).clamp(380.0, 780.0);
    final tol = (hi - lo).clamp(14.0, 420.0);
    return WavelengthSource(
      wavelengthNm: double.parse(subCenter.toStringAsFixed(1)),
      toleranceNm: double.parse(tol.toStringAsFixed(1)),
      softness: defaultSoft,
      sensitivityCurve: sensCurve,
    );
  }).toList();
}

const int _nBands = 32;

const List<double> _cieX32 = [
  0.0014, 0.007132, 0.031255, 0.122671, 0.294287, 0.342835, 0.302516, 0.192181,
  0.075084, 0.01539, 0.008874, 0.083081, 0.225935, 0.40111, 0.605313, 0.816816,
  0.987268, 1.059884, 0.969135, 0.744981, 0.485545, 0.272023, 0.1349, 0.059897,
  0.023477, 0.009955, 0.00421, 0.001642, 0.000648, 0.000258, 0.000129, 0.0,
];
const List<double> _cieY32 = [
  0.0, 0.000187, 0.000865, 0.003639, 0.013439, 0.029774, 0.054323, 0.092548,
  0.161258, 0.278484, 0.485581, 0.739419, 0.906516, 0.985742, 0.992226, 0.922903,
  0.797097, 0.639129, 0.475452, 0.321129, 0.192419, 0.102548, 0.049774, 0.021839,
  0.008484, 0.003584, 0.001497, 0.000581, 0.000187, 0.0001, 2.9e-05, 0.0,
];
const List<double> _cieZ32 = [
  0.0065, 0.033977, 0.1489, 0.589058, 1.443906, 1.75839, 1.695755, 1.27229,
  0.700806, 0.346787, 0.169213, 0.071232, 0.031603, 0.011319, 0.003784, 0.001958,
  0.001313, 0.000819, 0.000277, 9.7e-05, 0.0, 0.0, 0.0, 0.0,
  0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
];
const List<double> _d65_32 = [
  0.499755, 0.628082, 0.878246, 0.931807, 0.89615, 1.103489, 1.176045, 1.148953,
  1.136288, 1.091438, 1.079522, 1.053511, 1.061, 1.041271, 0.997635, 0.961404,
  0.912058, 0.89921, 0.8917, 0.854225, 0.836197, 0.80045, 0.810133, 0.795725,
  0.699975, 0.723162, 0.673598, 0.685499, 0.736039, 0.563905, 0.608865, 0.633828,
];
const double _d65XyzX = 7.774386;
const double _d65XyzY = 8.185971;
const double _d65XyzZ = 8.880422;

// Precomputed 24-anchor closed smooth sRGB hue ring spectra & Rec.2020 primaries matching Rust `spectral.rs` 1:1.
const List<List<double>> _smoothHueAnchors = [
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

const List<List<double>> _rec2020Prim = [
  [0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0183457, 0.8267254, 2.3658502, 3.4486226, 4.0742855, 4.1093540, 3.6024700, 2.8023665, 1.9604664, 1.2322046, 0.6860324, 0.3278312, 0.1270077, 0.0358141, 0.0000000],
  [0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 2.0816133, 3.8566345, 0.2187444, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000],
  [0.0000000, 0.0000000, 0.0000000, 0.0000006, 0.0013248, 0.1296217, 1.6685117, 3.3627398, 0.1971021, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000, 0.0000000],
];

const List<List<double>> _rec2020ToSrgb = [
  [1.6604910, -0.5876411, -0.0728499],
  [-0.1245505, 1.1328999, -0.0083494],
  [-0.0181508, -0.1005789, 1.1187297],
];

const List<List<double>> _xyzToRec2020 = [
  [1.71665119, -0.35567078, -0.25336628],
  [-0.66668435, 1.61648124, 0.01576855],
  [0.01763986, -0.04277061, 0.94210312],
];

List<double> _mulMat3(List<List<double>> m, List<double> v) => [
      m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
      m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
      m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ];

List<double> _hueRhoFromNonnegSrgb(double sr, double sg, double sb) {
  final w = math.min(sr, math.min(sg, sb));
  final dr = sr - w;
  final dg = sg - w;
  final db = sb - w;
  final c = math.max(dr, math.max(dg, db));
  final rho = List<double>.filled(_nBands, w);
  if (c > 1e-7) {
    final nr = dr / c;
    final ng = dg / c;
    final nb = db / c;
    double h;
    if (nb <= nr && nb <= ng) {
      h = nr >= ng ? 4.0 * ng : 8.0 - 4.0 * nr;
    } else if (nr <= ng && nr <= nb) {
      h = ng >= nb ? 8.0 + 4.0 * nb : 16.0 - 4.0 * ng;
    } else {
      h = nb >= nr ? 16.0 + 4.0 * nr : 24.0 - 4.0 * nb;
    }
    var hMod = h % 24.0;
    if (hMod < 0) hMod += 24.0;
    final i0 = hMod.floor() % 24;
    final i1 = (i0 + 1) % 24;
    final frac = hMod - hMod.floor();
    final invF = 1.0 - frac;
    final a0 = _smoothHueAnchors[i0];
    final a1 = _smoothHueAnchors[i1];
    for (var b = 0; b < _nBands; b++) {
      rho[b] += c * (invF * a0[b] + frac * a1[b]);
    }
  }
  return rho;
}

List<double> _rec2020ToSpectrum(List<double> rgb) {
  final r = math.max(0.0, rgb[0]);
  final g = math.max(0.0, rgb[1]);
  final b = math.max(0.0, rgb[2]);
  if (math.max(r, math.max(g, b)) <= 1e-8) {
    return List<double>.filled(_nBands, 0.0);
  }
  final cSrgb = _mulMat3(_rec2020ToSrgb, [r, g, b]);
  final minC = math.min(cSrgb[0], math.min(cSrgb[1], cSrgb[2]));
  if (minC >= 0.0) {
    final rho = _hueRhoFromNonnegSrgb(cSrgb[0], cSrgb[1], cSrgb[2]);
    return List<double>.generate(_nBands, (i) => rho[i] * _d65_32[i]);
  }
  final cMax = math.max(cSrgb[0], math.max(cSrgb[1], cSrgb[2]));
  final blend = ((-minC) / math.max(0.04 * cMax, 1e-6)).clamp(0.0, 1.0);
  final invBlend = 1.0 - blend;
  final rhoIn = _hueRhoFromNonnegSrgb(
    math.max(cSrgb[0], 0.0),
    math.max(cSrgb[1], 0.0),
    math.max(cSrgb[2], 0.0),
  );
  return List<double>.generate(_nBands, (i) {
    final v20 = r * _rec2020Prim[0][i] + g * _rec2020Prim[1][i] + b * _rec2020Prim[2][i];
    return math.max(0.0, invBlend * rhoIn[i] + blend * v20) * _d65_32[i];
  });
}

List<double> _computeSoftEmitRec2020(double hue, double softness) {
  final targetSpec = _rec2020ToSpectrum(hueToRec2020Pure(hue));
  var eIn = 0.0;
  var d65Sum = 0.0;
  for (var b = 0; b < _nBands; b++) {
    eIn += targetSpec[b];
    d65Sum += _d65_32[b];
  }
  final s = softness.clamp(0.0, 1.0);
  List<double> finalSpec;
  if (s <= 1e-4) {
    finalSpec = targetSpec;
  } else if (s >= 0.9999) {
    final ws = eIn / math.max(d65Sum, 1e-8);
    finalSpec = List<double>.generate(_nBands, (b) => _d65_32[b] * ws);
  } else {
    final sigma = s * 5.0;
    final inv2Sig = 1.0 / math.max(2.0 * sigma * sigma, 1e-4);
    final flatMix = s * s * 0.65;
    final blurred = List<double>.filled(_nBands, 0.0);
    var blurSum = 0.0;
    for (var m = 0; m < _nBands; m++) {
      var acc = 0.0;
      var wSum = 0.0;
      for (var k = 0; k < _nBands; k++) {
        final d = (m - k).toDouble();
        final wt = math.exp(-d * d * inv2Sig);
        acc += targetSpec[k] * wt;
        wSum += wt;
      }
      final v = acc / math.max(wSum, 1e-6);
      blurred[m] = v;
      blurSum += v;
    }
    final normBlur = eIn / math.max(blurSum, 1e-6);
    final ws = eIn / math.max(d65Sum, 1e-8);
    finalSpec = List<double>.generate(
      _nBands,
      (b) => blurred[b] * normBlur * (1.0 - flatMix) + _d65_32[b] * ws * flatMix,
    );
  }
  var x = 0.0;
  var y = 0.0;
  var z = 0.0;
  for (var b = 0; b < _nBands; b++) {
    final f = finalSpec[b];
    x += f * _cieX32[b];
    y += f * _cieY32[b];
    z += f * _cieZ32[b];
  }
  return _mulMat3(_xyzToRec2020, [
    x * (0.95047 / _d65XyzX),
    y * (1.00000 / _d65XyzY),
    z * (1.08883 / _d65XyzZ),
  ]);
}

const Curve1D _filmContrastCurveA = Curve1D(
  points: [
    CurvePoint(x: -6.0, y: -6.0),
    CurvePoint(x: -2.5, y: -2.50),
    CurvePoint(x: 0.0, y: 0.0),
    CurvePoint(x: 2.5, y: 3.00),
    CurvePoint(x: 6.0, y: 5.85),
  ],
);

Curve1D _buildExclusionFilterCurve(List<SpectralKeypoint> excludes) {
  if (excludes.isEmpty) {
    return Curve1D.flatZeroWavelength();
  }
  const sampleCount = 33;
  final pts = <CurvePoint>[];
  for (var i = 0; i < sampleCount; i++) {
    final nm = 380.0 + (400.0 * i) / (sampleCount - 1);
    var pass = 1.0;
    for (final ex in excludes) {
      final width = excludeHalfWidthNm(ex.tolerance) * 2.0;
      final notch = tukeyWindow(nm, ex.wavelengthNm, width, 0.35).clamp(0.0, 1.0);
      pass *= (1.0 - notch);
    }
    pts.add(CurvePoint(x: nm, y: (1.0 - pass).clamp(0.0, 1.0)));
  }
  return Curve1D(points: pts);
}

Curve1D _interpolateFilmCurveB(double baseHueNorm, {double chromaScale = 1.0}) {
  const anchors = <(double hue, double loDelta, double hiDelta)>[
    (0.15, -0.006, 0.004),
    (0.45, -0.006, 0.005),
    (0.82, 0.000, -0.008),
  ];
  final h = baseHueNorm.clamp(0.0, 1.0);
  double loD;
  double hiD;
  if (h <= anchors.first.$1) {
    loD = anchors.first.$2;
    hiD = anchors.first.$3;
  } else if (h >= anchors.last.$1) {
    loD = anchors.last.$2;
    hiD = anchors.last.$3;
  } else {
    loD = 0.0;
    hiD = 0.0;
    for (var i = 0; i < anchors.length - 1; i++) {
      final (h0, l0, r0) = anchors[i];
      final (h1, l1, r1) = anchors[i + 1];
      if (h >= h0 && h <= h1) {
        final t = (h - h0) / math.max(h1 - h0, 1e-6);
        loD = l0 + (l1 - l0) * t;
        hiD = r0 + (r1 - r0) * t;
        break;
      }
    }
  }
  final sc = chromaScale.clamp(0.0, 1.0);
  return Curve1D(
    points: [
      CurvePoint(x: -6.0, y: (h + loD * sc).clamp(0.0, 1.0)),
      CurvePoint(x: 0.0, y: h),
      CurvePoint(x: 6.0, y: (h + hiD * sc).clamp(0.0, 1.0)),
    ],
  );
}

/// Precomputed 32-band Beer-Lambert D65 absorption and un-inhibited Rec.2020 emission vectors
/// for all visible chromogenic layers in a stack (strictly ignoring per-source sensitivity curves).
class D65StackSimulation {
  const D65StackSimulation({
    required this.chromoIdx,
    required this.eNormMid,
    required this.eNormHi,
    required this.unitEmitMid,
    required this.unitEmitHi,
  });

  final List<int> chromoIdx;
  final List<double> eNormMid;
  final List<double> eNormHi;
  final List<List<double>> unitEmitMid;
  final List<List<double>> unitEmitHi;
}

final Map<String, D65StackSimulation> _d65StackSimCache = <String, D65StackSimulation>{};
const int _kD65StackSimCacheMax = 48;

String _d65StackSimKey(List<LayerItem> layers) {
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
        ..write(c.gain.toStringAsFixed(4))
        ..write(',')
        ..write(c.outputSoftness.toStringAsFixed(4))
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
        if (s.sensitivityCurve != null && !isFlatSensitivityCurve(s.sensitivityCurve)) {
          sb.write('S:');
          for (final p in s.sensitivityCurve!.points) {
            sb..write(p.x.toStringAsFixed(2))..write(',')..write(p.y.toStringAsFixed(3))..write(';');
          }
        }
      }
      if (c.curveAEnabled) {
        sb.write('A:');
        for (final p in c.curveA.points) {
          sb..write(p.x.toStringAsFixed(2))..write(',')..write(p.y.toStringAsFixed(3))..write(';');
        }
      }
      if (c.curveBEnabled) {
        sb.write('B:');
        for (final p in c.curveB.points) {
          sb..write(p.x.toStringAsFixed(2))..write(',')..write(p.y.toStringAsFixed(3))..write(';');
        }
      }
      sb.write('|');
    }
  }
  return sb.toString();
}

/// Evaluates the base unmodulated 32-band Tukey union response of [sources] in `[0, 1]`
/// (strictly ignoring `sensitivityCurve`, matching Rust `evaluate_sources_base_response`).
List<double> _evalSourcesBaseResp32(List<WavelengthSource> sources) {
  const stepNm = 400.0 / (_nBands - 1);
  return List<double>.generate(_nBands, (b) {
    final nmB = 380.0 + b * stepNm;
    final lo = math.max(380.0, nmB - 0.5 * stepNm);
    final hi = math.min(780.0, nmB + 0.5 * stepNm);
    final span = hi - lo;
    var acc = 0.0;
    for (var s = 0; s < 8; s++) {
      final lam = lo + span * ((s + 0.5) * 0.125);
      var miss = 1.0;
      for (final src in sources) {
        final w = tukeyWindowAsym(
          lam,
          src.wavelengthNm,
          src.effectiveLeftHalfNm,
          src.effectiveRightHalfNm,
          src.softness,
        ).clamp(0.0, 1.0);
        miss *= (1.0 - w);
      }
      acc += (1.0 - miss);
    }
    return (acc * 0.125).clamp(0.0, 1.0).toDouble();
  });
}

/// Sensitivity-modulated 32-band spectral response in `[0, 2]` with D65 energy conservation,
/// matching Rust `evaluate_sources_response` (`rust/photon_core/src/spectral.rs`).
List<double> _evalSourcesResp32(List<WavelengthSource> sources) {
  if (sources.isEmpty) return List<double>.filled(_nBands, 0.0);
  final hasAnyCurve = sources.any(
    (src) =>
        src.sensitivityCurve != null &&
        src.sensitivityCurve!.points.isNotEmpty &&
        !isFlatSensitivityCurve(src.sensitivityCurve),
  );
  if (!hasAnyCurve) {
    return _evalSourcesBaseResp32(sources);
  }

  final bounds = [for (final src in sources) src.effectiveCoverBoundsNm];
  const stepNm = 400.0 / (_nBands - 1);
  final response = List<double>.generate(_nBands, (b) {
    final nmB = 380.0 + b * stepNm;
    final lo = math.max(380.0, nmB - 0.5 * stepNm);
    final hi = math.min(780.0, nmB + 0.5 * stepNm);
    final span = hi - lo;
    var acc = 0.0;
    for (var s = 0; s < 8; s++) {
      final lam = lo + span * ((s + 0.5) * 0.125);
      var pass = 1.0;
      var wSum = 0.0;
      var wmSum = 0.0;
      for (var i = 0; i < sources.length; i++) {
        final src = sources[i];
        final w = tukeyWindowAsym(
          lam,
          src.wavelengthNm,
          src.effectiveLeftHalfNm,
          src.effectiveRightHalfNm,
          src.softness,
        ).clamp(0.0, 1.0);
        pass *= (1.0 - w);
        if (w > 1e-6) {
          final curve = src.sensitivityCurve;
          final mult = (curve != null && curve.points.isNotEmpty)
              ? (() {
                  final (cLo, cHi) = bounds[i];
                  final u = ((lam - cLo) / math.max(cHi - cLo, 1e-3)).clamp(0.0, 1.0);
                  return evaluateCurvePchip(
                    curve,
                    u,
                    CurveExtrapolation.horizontalClamp,
                    minY: 0.0,
                    maxY: 2.0,
                  ).clamp(0.0, 2.0).toDouble();
                })()
              : 1.0;
          wSum += w;
          wmSum += w * mult;
        }
      }
      final base = 1.0 - pass;
      final effMult = wSum > 1e-6 ? wmSum / wSum : 1.0;
      acc += (base * effMult).clamp(0.0, 2.0);
    }
    return (acc * 0.125).clamp(0.0, 2.0).toDouble();
  });

  final baseResp = _evalSourcesBaseResp32(sources);
  var eBase = 0.0;
  var eActual = 0.0;
  for (var b = 0; b < _nBands; b++) {
    eBase += _d65_32[b] * baseResp[b];
    eActual += _d65_32[b] * response[b];
  }
  if (eBase > 1e-6 && eActual > 1e-6) {
    final scale = eBase / eActual;
    for (var b = 0; b < _nBands; b++) {
      response[b] *= scale;
    }
  }
  return response;
}

D65StackSimulation simulateD65StackBase(List<LayerItem> layers) {
  final cacheKey = _d65StackSimKey(layers);
  final cached = _d65StackSimCache.remove(cacheKey);
  if (cached != null) {
    _d65StackSimCache[cacheKey] = cached;
    return cached;
  }
  final result = _simulateD65StackBaseUncached(layers);
  if (_d65StackSimCache.length >= _kD65StackSimCacheMax) {
    _d65StackSimCache.remove(_d65StackSimCache.keys.first);
  }
  _d65StackSimCache[cacheKey] = result;
  return result;
}

D65StackSimulation _simulateD65StackBaseUncached(List<LayerItem> layers) {
  final chromoIdx = <int>[];
  for (var i = 0; i < layers.length; i++) {
    if (layers[i].visible && layers[i].chromogenic != null) {
      chromoIdx.add(i);
    }
  }
  final kCount = chromoIdx.length;
  if (kCount == 0) {
    return const D65StackSimulation(
      chromoIdx: [],
      eNormMid: [],
      eNormHi: [],
      unitEmitMid: [],
      unitEmitHi: [],
    );
  }

  const stepNm = 400.0 / (_nBands - 1);
  final beamMid = List<double>.generate(_nBands, (b) => _d65_32[b] * 0.184);
  final beamHi = List<double>.generate(_nBands, (b) => _d65_32[b] * 0.65);

  final eNormMid = List<double>.filled(kCount, 0.0);
  final eNormHi = List<double>.filled(kCount, 0.0);

  var cPtr = 0;
  for (final layer in layers) {
    if (!layer.visible) continue;
    if (layer.filter != null) {
      final fc = layer.filter!.filterCurve;
      for (var b = 0; b < _nBands; b++) {
        final nm = 380.0 + b * stepNm;
        final abs = evaluateCurvePchip(fc, nm, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
            .clamp(0.0, 1.0);
        final tr = 1.0 - abs;
        beamMid[b] *= tr;
        beamHi[b] *= tr;
      }
    } else if (layer.chromogenic != null) {
      final ch = layer.chromogenic!;
      final baseResp = _evalSourcesBaseResp32(ch.sources);
      final resp = _evalSourcesResp32(ch.sources);
      var refSum = 0.0;
      for (var b = 0; b < _nBands; b++) {
        refSum += baseResp[b] * _d65_32[b];
      }
      final refE = math.max(0.5 * refSum, 1e-6);

      var sumM = 0.0;
      var sumH = 0.0;
      for (var b = 0; b < _nBands; b++) {
        final abM = beamMid[b] * ch.absorption * resp[b];
        final abH = beamHi[b] * ch.absorption * resp[b];
        sumM += abM;
        sumH += abH;
        beamMid[b] = math.max(beamMid[b] - abM, 0.0);
        beamHi[b] = math.max(beamHi[b] - abH, 0.0);
      }
      eNormMid[cPtr] = sumM / refE;
      eNormHi[cPtr] = sumH / refE;
      cPtr++;
    }
  }

  const hScale = 0.184 / 0.65;
  final unitEmitMid = <List<double>>[];
  final unitEmitHi = <List<double>>[];
  for (var k = 0; k < kCount; k++) {
    final ch = layers[chromoIdx[k]].chromogenic!;
    List<double> evalUninhibited(double eN) {
      final logE = (math.log(math.max(eN, 1e-6) / 0.184) / math.ln2).clamp(-6.0, 6.0);
      final logEmit = ch.curveAEnabled
          ? evaluateCurvePchip(ch.curveA, logE, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0)
          : logE;
      final hue = ch.curveBEnabled
          ? evaluateCurvePchip(ch.curveB, logE, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
          : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
      final unit = _computeSoftEmitRec2020(hue, ch.outputSoftness);
      final scale = 0.184 * math.pow(2.0, logEmit.clamp(-12.0, 12.0)).toDouble() * ch.gain;
      return [unit[0] * scale, unit[1] * scale, unit[2] * scale];
    }

    unitEmitMid.add(evalUninhibited(eNormMid[k]));
    final hiRaw = evalUninhibited(eNormHi[k]);
    unitEmitHi.add([hiRaw[0] * hScale, hiRaw[1] * hScale, hiRaw[2] * hScale]);
  }

  return D65StackSimulation(
    chromoIdx: chromoIdx,
    eNormMid: eNormMid,
    eNormHi: eNormHi,
    unitEmitMid: unitEmitMid,
    unitEmitHi: unitEmitHi,
  );
}

/// Pure absorption-only coupled iterative D65 neutral white-balance & mid-grey exposure calibration.
///
/// Strictly optimizes ONLY `absorption` in `[0.05, 0.98]` at 0 EV D65 neutral grey (`0.184`) —
/// never touches `curveA`, `gain`, `curveB`, `outputSoftness`, inhibition, or activation.
/// Because layers can overlap freely, coupled outer iterations account for top-down Beer-Lambert
/// shadowing and exact Rust-matched V-DIR inhibition weights (`resolveChromogenicInhibitionWeights`).
List<LayerItem> calibrateLayersNeutralWhiteBalance(List<LayerItem> layers) {
  final chromoIdx = <int>[];
  final chromoLayers = <ChromogenicLayer>[];
  for (var i = 0; i < layers.length; i++) {
    if (layers[i].visible && layers[i].chromogenic != null) {
      chromoIdx.add(i);
      chromoLayers.add(layers[i].chromogenic!);
    }
  }
  final kCount = chromoIdx.length;
  if (kCount < 2) return layers;

  const stepNm = 400.0 / (_nBands - 1);

  // Precompute per-layer sensitivity-modulated response (for absorption) & base response (for refE),
  // matching Rust pipeline.rs 1:1.
  final baseResps = List<List<double>>.generate(
    kCount,
    (k) => _evalSourcesBaseResp32(chromoLayers[k].sources),
  );
  final resps = List<List<double>>.generate(
    kCount,
    (k) => _evalSourcesResp32(chromoLayers[k].sources),
  );
  final refEs = List<double>.generate(kCount, (k) {
    var refSum = 0.0;
    for (var b = 0; b < _nBands; b++) {
      refSum += baseResps[k][b] * _d65_32[b];
    }
    return math.max(0.5 * refSum, 1e-6);
  });

  // Precompute filter transmittance curves by layer index
  final filterTrans = <int, List<double>>{};
  for (var i = 0; i < layers.length; i++) {
    final layer = layers[i];
    if (layer.visible && layer.filter != null) {
      final fc = layer.filter!.filterCurve;
      filterTrans[i] = List<double>.generate(_nBands, (b) {
        final nm = 380.0 + b * stepNm;
        final abs = evaluateCurvePchip(fc, nm, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
            .clamp(0.0, 1.0);
        return 1.0 - abs;
      });
    }
  }

  // Exact V-DIR / manual inhibition weight matrix matching Rust `schema.rs`
  final inhibWeights = List<List<double>>.generate(
    kCount,
    (i) => resolveChromogenicInhibitionWeights(chromoLayers, i),
  );

  final absorptions = List<double>.generate(
    kCount,
    (k) => chromoLayers[k].absorption.clamp(0.05, 0.98).toDouble(),
  );

  const double midGrey = 0.184;

  // Coupled outer iterations: forward Beer-Lambert + DIR -> solve emission scale -> update absorption
  for (var outer = 0; outer < 18; outer++) {
    final unitBeam = List<double>.generate(_nBands, (b) => _d65_32[b]);
    final eNorms = List<double>.filled(kCount, 0.0);

    var cPtr = 0;
    for (var i = 0; i < layers.length; i++) {
      final layer = layers[i];
      if (!layer.visible) continue;
      if (layer.filter != null) {
        final ft = filterTrans[i]!;
        for (var b = 0; b < _nBands; b++) {
          unitBeam[b] *= ft[b];
        }
      } else if (layer.chromogenic != null) {
        final a = absorptions[cPtr];
        final resp = resps[cPtr];
        var sum = 0.0;
        for (var b = 0; b < _nBands; b++) {
          final ab = unitBeam[b] * a * resp[b];
          sum += ab;
          unitBeam[b] = math.max(unitBeam[b] - ab, 0.0);
        }
        eNorms[cPtr] = math.max(sum / refEs[cPtr], 1e-6) * midGrey;
        cPtr++;
      }
    }

    // Exact DIR competitive suppression remain_k matching dir_inhibit.wgsl
    final supp = List<double>.filled(kCount, 0.0);
    for (var i = 0; i < kCount; i++) {
      final ch = chromoLayers[i];
      final eScaled = eNorms[i] * ch.gain;
      final bRel = (eScaled / (eScaled + midGrey)).clamp(0.0, 1.0).toDouble();
      final tol = ch.inhibitionTolerance;
      final tau = 1.0 - 0.95 * tol.clamp(0.0, 1.0);
      final excess = math.max(bRel - tau, 0.0);
      if (excess <= 1e-6) continue;
      final u = (excess / math.max(1.0 - tau, 0.05)).clamp(0.0, 1.0).toDouble();
      final g = (u * u) / (u * u + (1.0 - u) * 0.28 + 1e-6);

      final sSelf = ch.inhibitionSelf.clamp(0.0, 1.0).toDouble();
      final wRow = inhibWeights[i];
      for (var j = 0; j < kCount; j++) {
        final st = (i == j) ? sSelf : wRow[j];
        if (st <= 1e-5) continue;
        final addS = (st * g).clamp(0.0, 1.0).toDouble();
        supp[j] = (supp[j] + addS - supp[j] * addS).clamp(0.0, 1.0).toDouble();
      }
    }

    final emitCols = List<List<double>>.generate(kCount, (_) => [0.0, 0.0, 0.0]);
    final slopes = List<double>.filled(kCount, 1.0);
    for (var k = 0; k < kCount; k++) {
      final ch = chromoLayers[k];
      final rem = (1.0 - supp[k]).clamp(0.05, 1.0).toDouble();
      final logE = (math.log(math.max(eNorms[k], 1e-6) / midGrey) / math.ln2).clamp(-6.0, 6.0).toDouble();
      final logEmit = ch.curveAEnabled
          ? evaluateCurvePchip(ch.curveA, logE, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0)
          : logE;
      if (ch.curveAEnabled) {
        final yHi = evaluateCurvePchip(ch.curveA, (logE + 0.25).clamp(-6.0, 6.0), CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0);
        final yLo = evaluateCurvePchip(ch.curveA, (logE - 0.25).clamp(-6.0, 6.0), CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0);
        slopes[k] = ((yHi - yLo) / 0.5).clamp(0.45, 2.2).toDouble();
      }
      final hue = ch.curveBEnabled
          ? evaluateCurvePchip(ch.curveB, logE, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
          : wavelengthToHueNorm(ch.sources.isNotEmpty ? ch.sources.first.wavelengthNm : 550.0);
      final unit = _computeSoftEmitRec2020(hue, ch.outputSoftness);
      final scale = midGrey * math.pow(2.0, logEmit.clamp(-12.0, 12.0)).toDouble() * ch.gain * rem;
      emitCols[k] = [unit[0] * scale, unit[1] * scale, unit[2] * scale];
    }

    // Solve nonnegative scale factors gScale[k] targeting neutral (midGrey, midGrey, midGrey)
    const double yT = midGrey;
    const double regPrior = 0.0015 * yT * yT;
    final gScale = List<double>.filled(kCount, 1.0);
    for (var iter = 0; iter < 36; iter++) {
      for (var k = 0; k < kCount; k++) {
        var num = regPrior * 1.0;
        var den = regPrior;
        for (var c = 0; c < 3; c++) {
          var other = 0.0;
          for (var j = 0; j < kCount; j++) {
            if (j == k) continue;
            other += gScale[j] * emitCols[j][c];
          }
          final ek = emitCols[k][c];
          num += ek * (yT - other);
          den += ek * ek;
        }
        gScale[k] = (num / math.max(den, 1e-12)).clamp(0.12, 8.0).toDouble();
      }
    }

    var maxDelta = 0.0;
    for (var k = 0; k < kCount; k++) {
      final stepRatio = math.pow(gScale[k], 0.65 / slopes[k]).toDouble();
      final nextA = (absorptions[k] * stepRatio).clamp(0.05, 0.98).toDouble();
      final d = (nextA - absorptions[k]).abs();
      if (d > maxDelta) maxDelta = d;
      absorptions[k] = nextA;
    }
    if (maxDelta < 1e-4) break;
  }

  final out = List<LayerItem>.from(layers);
  for (var k = 0; k < kCount; k++) {
    final idx = chromoIdx[k];
    final ch = out[idx].chromogenic!;
    out[idx] = out[idx].copyWith(
      chromogenic: ch.copyWith(
        absorption: double.parse(absorptions[k].toStringAsFixed(3)),
      ),
    );
  }
  return out;
}

final Map<String, List<LayerItem>> _baseSynthLayerCache = <String, List<LayerItem>>{};
const int _kBaseSynthLayerCacheMax = 16;

String _baseSynthCacheKey(SpectralInitConfig config, bool collapsed) {
  final sb = StringBuffer()
    ..write(collapsed ? '1' : '0')
    ..write('|')
    ..write(config.style.index)
    ..write('|')
    ..write(config.scattering.toStringAsFixed(4))
    ..write('|');
  for (final kp in config.keypoints) {
    sb
      ..write(kp.id)
      ..write(':')
      ..write(kp.kind.index)
      ..write(':')
      ..write(kp.wavelengthNm.toStringAsFixed(2))
      ..write(':')
      ..write(kp.tolerance.toStringAsFixed(3))
      ..write(':')
      ..write(kp.scatterAbove ? '1' : '0');
    if (kp.sensitivityCurve != null && !isFlatSensitivityCurve(kp.sensitivityCurve)) {
      sb.write(':S[');
      for (final pt in kp.sensitivityCurve!.points) {
        sb..write(pt.x.toStringAsFixed(3))..write(',')..write(pt.y.toStringAsFixed(3))..write('/');
      }
      sb.write(']');
    }
    sb.write(';');
  }
  return sb.toString();
}

List<LayerItem> synthesizeLayersFromConfig(
  SpectralInitConfig config, {
  bool collapsed = true,
  StyleBaseProxy? styleProxy,
}) {
  final key = _baseSynthCacheKey(config, collapsed);
  var baseLayers = _baseSynthLayerCache.remove(key);
  if (baseLayers != null) {
    _baseSynthLayerCache[key] = baseLayers;
  } else {
    baseLayers = List<LayerItem>.unmodifiable(
      _synthesizeBaseLayersUncached(config, collapsed: collapsed),
    );
    if (_baseSynthLayerCache.length >= _kBaseSynthLayerCacheMax) {
      _baseSynthLayerCache.remove(_baseSynthLayerCache.keys.first);
    }
    _baseSynthLayerCache[key] = baseLayers;
  }
  if (config.styleCards.isEmpty) {
    return List<LayerItem>.from(baseLayers);
  }
  return applyStyleStackToLayers(baseLayers, config.styleCards, proxy: styleProxy);
}

/// Unified, C1-continuous Full-Spectrum Adaptive Layer Stack Synthesizer (no special-case triad
/// branch, no discrete NNLS/Curve B/outputSoftness inversion, strictly gain == 1.00).
/// Balances D65 neutral grey across 7 exposure levels using ONLY `absorption` + `curveA`.
List<LayerItem> _synthesizeBaseLayersUncached(
  SpectralInitConfig config, {
  bool collapsed = true,
}) {
  final senseOrdered = config.sensePoints;
  if (senseOrdered.isEmpty) {
    return EditDocument.defaultNeutralLayers(collapsed: collapsed);
  }
  final excludes = config.excludePoints;
  final isFilm = config.style == SpectralInitStyle.film;
  final effScatter = config.scattering.clamp(0.0, 1.0).toDouble();

  // Stage 1: Normalized Voronoi coverage over 380..780nm
  final voronoi = computeNormalizedVoronoiBands(config.keypoints);

  // Stage 2: Exclusion Tukey notch filter (scattering layers are placed directly above
  // each sense point that explicitly enables `scatterAbove`; if none enable it, no scatter is added).
  final notchCurve = _buildExclusionFilterCurve(excludes);
  final outLayers = <LayerItem>[];
  if (excludes.isNotEmpty) {
    outLayers.add(
      LayerItem(
        id: 'spec_excl_filter',
        name: 'Exclusion Notch Filter',
        collapsed: collapsed,
        filter: FilterLayer(
          filterCurve: notchCurve,
          scattering: 0.0,
          reflection: 0.0,
        ),
      ),
    );
  }

  // Stage 3A: Mid-grey aligned top-down Beer-Lambert absorptions (strictly ignoring sensitivityCurve)
  final kCount = senseOrdered.length;
  const stepNm = 400.0 / (_nBands - 1);

  final notchTrans = List<double>.generate(_nBands, (b) {
    if (excludes.isEmpty) return 1.0;
    final nmB = 380.0 + b * stepNm;
    final lo = math.max(380.0, nmB - 0.5 * stepNm);
    final hi = math.min(780.0, nmB + 0.5 * stepNm);
    final span = hi - lo;
    var acc = 0.0;
    for (var s = 0; s < 8; s++) {
      final lam = lo + span * ((s + 0.5) * 0.125);
      var pass = 1.0;
      for (final ex in excludes) {
        final width = excludeHalfWidthNm(ex.tolerance) * 2.0;
        final notch = tukeyWindow(lam, ex.wavelengthNm, width, 0.35).clamp(0.0, 1.0);
        pass *= (1.0 - notch);
      }
      acc += pass;
    }
    return (acc * 0.125).clamp(0.0, 1.0);
  });

  final layerSources = <List<WavelengthSource>>[];
  final bandResps = <List<double>>[];
  for (var k = 0; k < kCount; k++) {
    final kp = senseOrdered[k];
    final band = voronoi[kp.id]!;
    final sources = computeBandSourcesWithExcludes(band, excludes);
    layerSources.add(sources);
    bandResps.add(_evalSourcesBaseResp32(sources));
  }

  final targetMidAbs = kCount == 1 ? 0.78 : (kCount == 2 ? 0.62 : 0.50);
  final d65Beam = List<double>.generate(_nBands, (b) => _d65_32[b] * notchTrans[b]);
  final absorptions = List<double>.filled(kCount, 0.5);
  for (var k = 0; k < kCount; k++) {
    final resp = bandResps[k];
    var incE = 0.0;
    var refFull = 0.0;
    for (var b = 0; b < _nBands; b++) {
      incE += d65Beam[b] * resp[b];
      refFull += _d65_32[b] * resp[b];
    }
    final tau = incE / math.max(refFull, 1e-6);
    final a = (targetMidAbs / math.max(tau, 0.20)).clamp(0.30, 0.85);
    absorptions[k] = a;
    for (var b = 0; b < _nBands; b++) {
      d65Beam[b] = math.max(d65Beam[b] * (1.0 - a * resp[b]), 0.02 * _d65_32[b] * notchTrans[b]);
    }
  }

  // Stage 3B: Assemble layers with physical emission hues (no Curve B / outputSoftness WB distortion, gain == 1.00)
  final enableVDir = kCount >= 2;
  final vDirTol = kCount == 2 ? 0.20 : kDefaultVDirTolerance;
  final vDirStr = enableVDir ? (isFilm ? (kCount == 2 ? 0.22 : 0.26) : kDefaultVDirStrength) : 0.0;
  final baseSoftness = isFilm ? 0.03 : 0.04;

  for (var k = 0; k < kCount; k++) {
    final kp = senseOrdered[k];
    final wlHue = wavelengthToHueNorm(kp.wavelengthNm);
    final Curve1D curveA = isFilm ? _filmContrastCurveA : Curve1D.linearExposureIdentity();
    final bool curveAEnabled = isFilm;
    final Curve1D curveB = isFilm
        ? _interpolateFilmCurveB(wlHue, chromaScale: 1.0)
        : Curve1D.flatHueExposure(wlHue);
    final bool curveBEnabled = isFilm;

    final String layerId = switch (kp.id) {
      'kp_blue' => 'layer_blue',
      'kp_green' => 'layer_green',
      'kp_red' => 'layer_red',
      _ => 'spec_layer_${k}_${kp.id}',
    };
    final String layerName = switch (kp.id) {
      'kp_blue' => 'Blue Chromogenic',
      'kp_green' => 'Green Chromogenic',
      'kp_red' => 'Red Chromogenic',
      _ => '${kp.wavelengthNm.round()} nm Chromogenic',
    };
    if (kp.scatterAbove && effScatter > 1e-4) {
      outLayers.add(
        LayerItem(
          id: 'spec_scatter_${kp.id}',
          name: 'Optical Scatter Veil',
          collapsed: collapsed,
          filter: FilterLayer(
            filterCurve: Curve1D.flatZeroWavelength(),
            scattering: effScatter,
            reflection: 0.0,
          ),
        ),
      );
    }
    outLayers.add(
      LayerItem(
        id: layerId,
        name: layerName,
        collapsed: collapsed,
        chromogenic: ChromogenicLayer(
          sources: layerSources[k],
          absorption: double.parse(absorptions[k].toStringAsFixed(3)),
          inhibitionTolerance: 0.50,
          inhibitionSelf: isFilm ? 0.08 : 0.0,
          vDirEnabled: enableVDir,
          vDirStrength: vDirStr,
          vDirTolerance: vDirTol,
          inhibitionAdjacent: enableVDir ? (isFilm ? 0.26 : 0.12) : 0.0,
          inhibitionCross: enableVDir ? (isFilm ? 0.26 : 0.0) : 0.0,
          curveA: curveA,
          curveB: curveB,
          curveAEnabled: curveAEnabled,
          curveBEnabled: curveBEnabled,
          curveBVersion: kCurveBVersionAbsoluteHue,
          outputSoftness: baseSoftness,
          gain: 1.00,
        ),
      ),
    );
  }

  // Stage 4: Multi-grey closed-loop D65 neutral white-balance calibration (Curve A only)
  return calibrateLayersNeutralWhiteBalance(outLayers);
}

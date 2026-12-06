import 'dart:math' as math;

import 'curve_math.dart';
import 'edit_document.dart';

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
  });

  final String id;
  final double wavelengthNm;
  final double tolerance;
  final SpectralPointKind kind;

  SpectralKeypoint copyWith({
    String? id,
    double? wavelengthNm,
    double? tolerance,
    SpectralPointKind? kind,
  }) =>
      SpectralKeypoint(
        id: id ?? this.id,
        wavelengthNm: (wavelengthNm ?? this.wavelengthNm).clamp(380.0, 780.0),
        tolerance: (tolerance ?? this.tolerance).clamp(0.05, 3.0),
        kind: kind ?? this.kind,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'wavelength_nm': wavelengthNm,
        'tolerance': tolerance,
        'kind': kind.wire,
      };

  factory SpectralKeypoint.fromJson(Map<String, dynamic> json) => SpectralKeypoint(
        id: json['id'] as String? ?? 'kp',
        wavelengthNm: ((json['wavelength_nm'] as num?)?.toDouble() ?? 536.0).clamp(380.0, 780.0),
        tolerance: ((json['tolerance'] as num?)?.toDouble() ?? 1.0).clamp(0.05, 3.0),
        kind: SpectralPointKind.fromWire(json['kind'] as String?),
      );

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is SpectralKeypoint &&
          id == other.id &&
          (wavelengthNm - other.wavelengthNm).abs() < 1e-6 &&
          (tolerance - other.tolerance).abs() < 1e-6 &&
          kind == other.kind;

  @override
  int get hashCode => Object.hash(id, wavelengthNm, tolerance, kind);
}

class SpectralInitConfig {
  const SpectralInitConfig({
    this.style = SpectralInitStyle.film,
    required this.keypoints,
  });

  final SpectralInitStyle style;
  final List<SpectralKeypoint> keypoints;

  factory SpectralInitConfig.defaults() => const SpectralInitConfig(
        style: SpectralInitStyle.film,
        keypoints: [
          SpectralKeypoint(
            id: 'kp_blue',
            wavelengthNm: 442.0,
            tolerance: 1.0,
            kind: SpectralPointKind.sense,
          ),
          SpectralKeypoint(
            id: 'kp_green',
            wavelengthNm: 536.0,
            tolerance: 0.85,
            kind: SpectralPointKind.sense,
          ),
          SpectralKeypoint(
            id: 'kp_red',
            wavelengthNm: 620.0,
            tolerance: 1.45,
            kind: SpectralPointKind.sense,
          ),
        ],
      );

  List<SpectralKeypoint> get sensePoints =>
      keypoints.where((k) => k.kind == SpectralPointKind.sense).toList();

  List<SpectralKeypoint> get excludePoints =>
      keypoints.where((k) => k.kind == SpectralPointKind.exclude).toList();

  SpectralInitConfig copyWith({
    SpectralInitStyle? style,
    List<SpectralKeypoint>? keypoints,
  }) =>
      SpectralInitConfig(
        style: style ?? this.style,
        keypoints: keypoints ?? List<SpectralKeypoint>.from(this.keypoints),
      );

  Map<String, dynamic> toJson() => {
        'style': style.wire,
        'keypoints': keypoints.map((k) => k.toJson()).toList(),
      };

  factory SpectralInitConfig.fromJson(Map<String, dynamic> json) {
    final parsed = (json['keypoints'] as List<dynamic>? ?? const [])
        .map((e) => SpectralKeypoint.fromJson(e as Map<String, dynamic>))
        .toList();
    final hasSense = parsed.any((k) => k.kind == SpectralPointKind.sense);
    return SpectralInitConfig(
      style: SpectralInitStyle.fromWire(json['style'] as String?),
      keypoints: hasSense ? parsed : SpectralInitConfig.defaults().keypoints,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    if (other is! SpectralInitConfig || style != other.style) return false;
    if (keypoints.length != other.keypoints.length) return false;
    for (var i = 0; i < keypoints.length; i++) {
      if (keypoints[i] != other.keypoints[i]) return false;
    }
    return true;
  }

  @override
  int get hashCode => Object.hash(style, Object.hashAll(keypoints));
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

/// Stage 1: Partition the full `[380, 780] nm` visible spectrum across all sense keypoints
/// weighted by their normalized tolerances with anti-crosstalk inner boundary caps.
Map<String, VoronoiSenseBand> computeNormalizedVoronoiBands(
  List<SpectralKeypoint> keypoints,
) {
  final sense = keypoints.where((k) => k.kind == SpectralPointKind.sense).toList();
  if (sense.isEmpty) return const {};

  final sorted = List<SpectralKeypoint>.from(sense)
    ..sort((a, b) => a.wavelengthNm.compareTo(b.wavelengthNm));
  final totalTol = sorted.fold<double>(0.0, (acc, k) => acc + math.max(k.tolerance, 0.05));

  final bounds = <double>[380.0];
  for (var i = 0; i < sorted.length - 1; i++) {
    final a = sorted[i];
    final b = sorted[i + 1];
    final ra = math.max(a.tolerance, 0.05);
    final rb = math.max(b.tolerance, 0.05);
    final split = a.wavelengthNm + (b.wavelengthNm - a.wavelengthNm) * (ra / (ra + rb));
    bounds.add(split.clamp(380.0, 780.0));
  }
  bounds.add(780.0);

  final out = <String, VoronoiSenseBand>{};
  for (var i = 0; i < sorted.length; i++) {
    final kp = sorted[i];
    final l = bounds[i];
    final r = bounds[i + 1];
    final span = math.max(r - l, 20.0);
    var tol = span * 1.08;
    if (i > 0) {
      tol = math.min(tol, math.max(2.0 * (kp.wavelengthNm - l) * 1.25, 28.0));
    }
    if (i < sorted.length - 1) {
      tol = math.min(tol, math.max(2.0 * (r - kp.wavelengthNm) * 1.25, 28.0));
    }
    final share = math.max(kp.tolerance, 0.05) / math.max(totalTol, 1e-6);
    out[kp.id] = VoronoiSenseBand(
      keypoint: kp,
      leftNm: l,
      rightNm: r,
      toleranceNm: tol.clamp(28.0, 420.0),
      normalizedShare: share,
    );
  }
  return out;
}

double excludeHalfWidthNm(double tolerance) => 8.0 + 72.0 * tolerance.clamp(0.05, 3.0);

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

const List<List<double>> _srgbPou = [
  [
    0.00247, 0.002492, 0.002629, 0.003334, 0.006426, 0.03279, 0.0335, 0.006661,
    0.003369, 0.002811, 0.003942, 0.006975, 0.016406, 0.045099, 0.05465, 0.028119,
    0.012864, 0.996508, 0.996369, 0.996079, 0.995757, 0.99546, 0.995272, 0.995158,
    0.995099, 0.995081, 0.995072, 0.995069, 0.995068, 0.995067, 0.995067, 0.995067,
  ],
  [
    0.002471, 0.002495, 0.002649, 0.003464, 0.007414, 0.064386, 0.070192, 0.007693,
    0.003412, 0.994431, 0.99195, 0.985053, 0.961672, 0.882875, 0.882729, 0.945985,
    0.975634, 0.0016, 0.001699, 0.001874, 0.002064, 0.002237, 0.002347, 0.002413,
    0.002448, 0.002458, 0.002463, 0.002465, 0.002466, 0.002466, 0.002466, 0.002467,
  ],
  [
    0.995059, 0.995014, 0.994722, 0.993201, 0.986159, 0.902824, 0.896308, 0.985646,
    0.993219, 0.002758, 0.004108, 0.007972, 0.021922, 0.072026, 0.062621, 0.025895,
    0.011502, 0.001892, 0.001933, 0.002047, 0.00218, 0.002303, 0.002381, 0.002429,
    0.002453, 0.002461, 0.002464, 0.002466, 0.002466, 0.002466, 0.002466, 0.002467,
  ],
];

const List<List<double>> _rec2020Prim = [
  [
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.206733, 3.893481, 4.798149, 2.715429, 0.137905, 0.001953,
    2e-05, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
  ],
  [
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 5e-06, 2.164671, 3.727152, 0.277054, 1.4e-05, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
  ],
  [
    0.0, 0.0, 8e-06, 0.000376, 0.006152, 0.126198, 1.823182, 3.081164,
    0.326971, 3.4e-05, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
  ],
];

const List<List<double>> _srgbToRec2020 = [
  [0.6274040, 0.3292820, 0.0433136],
  [0.0690970, 0.9195400, 0.0113612],
  [0.0163916, 0.0880132, 0.8955950],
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

List<double> _rec2020ToSpectrum(List<double> rgb) {
  final r = math.max(0.0, rgb[0]);
  final g = math.max(0.0, rgb[1]);
  final b = math.max(0.0, rgb[2]);
  if (math.max(r, math.max(g, b)) <= 1e-8) {
    return List<double>.filled(_nBands, 0.0);
  }
  final cSrgb = _mulMat3(_rec2020ToSrgb, [r, g, b]);
  final rhoMy = List<double>.filled(_nBands, 0.0);
  var minRho = 0.0;
  for (var i = 0; i < _nBands; i++) {
    final v = cSrgb[0] * _srgbPou[0][i] + cSrgb[1] * _srgbPou[1][i] + cSrgb[2] * _srgbPou[2][i];
    rhoMy[i] = v;
    if (v < minRho) minRho = v;
  }
  if (minRho >= 0.0) {
    return List<double>.generate(_nBands, (i) => rhoMy[i] * _d65_32[i]);
  }
  final rho20 = List<double>.filled(_nBands, 0.0);
  var blend = 0.0;
  for (var i = 0; i < _nBands; i++) {
    final v20 = r * _rec2020Prim[0][i] + g * _rec2020Prim[1][i] + b * _rec2020Prim[2][i];
    rho20[i] = v20;
    if (rhoMy[i] < 0.0) {
      final denom = math.max(v20 - rhoMy[i], 1e-8);
      final req = (-rhoMy[i] / denom).clamp(0.0, 1.0);
      if (req > blend) blend = req;
    }
  }
  return List<double>.generate(
    _nBands,
    (i) => math.max(0.0, (1.0 - blend) * rhoMy[i] + blend * rho20[i]) * _d65_32[i],
  );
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

const int _emitGridH = 64;
const int _emitGridS = 21;
List<List<List<double>>>? _cachedEmitGrid;

List<List<List<double>>> _getEmitGrid() {
  if (_cachedEmitGrid != null) return _cachedEmitGrid!;
  final baseSpecs = List<List<double>>.generate(
    _emitGridH,
    (hi) => _rec2020ToSpectrum(hueToRec2020Pure(hi / _emitGridH)),
  );
  var d65Sum = 0.0;
  for (var b = 0; b < _nBands; b++) {
    d65Sum += _d65_32[b];
  }
  final grid = List.generate(_emitGridH, (hi) {
    final targetSpec = baseSpecs[hi];
    var eIn = 0.0;
    for (var b = 0; b < _nBands; b++) {
      eIn += targetSpec[b];
    }
    final ws = eIn / math.max(d65Sum, 1e-8);
    return List.generate(_emitGridS, (si) {
      final s = si / (_emitGridS - 1);
      if (s <= 1e-4) {
        return hueToRec2020Pure(hi / _emitGridH);
      }
      List<double> finalSpec;
      if (s >= 0.9999) {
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
    });
  });
  _cachedEmitGrid = grid;
  return grid;
}

const Curve1D _filmContrastCurveA = Curve1D(
  points: [
    CurvePoint(x: -6.0, y: -6.0),
    CurvePoint(x: -2.5, y: -3.10),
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

bool _isDefaultTriad(List<SpectralKeypoint> senseOrdered) {
  if (senseOrdered.length != 3) return false;
  return (senseOrdered[0].wavelengthNm - 442.0).abs() < 0.5 &&
      (senseOrdered[0].tolerance - 1.0).abs() < 0.02 &&
      (senseOrdered[1].wavelengthNm - 536.0).abs() < 0.5 &&
      (senseOrdered[1].tolerance - 0.85).abs() < 0.02 &&
      (senseOrdered[2].wavelengthNm - 620.0).abs() < 0.5 &&
      (senseOrdered[2].tolerance - 1.45).abs() < 0.02;
}

(double hue, double softness, double deltaEv) _invertRec2020ToEmissionControls(
  List<double> wk,
  double fallbackHue,
) {
  final l1 = wk[0] + wk[1] + wk[2];
  if (l1 <= 1e-6) {
    return (fallbackHue, 0.04, -4.5);
  }
  final tc = [wk[0] / l1, wk[1] / l1, wk[2] / l1];
  final maxC = math.max(tc[0], math.max(tc[1], tc[2]));
  final minC = math.min(tc[0], math.min(tc[1], tc[2]));

  double bestH;
  double bestSoft;
  if (maxC - minC < 0.02) {
    bestH = fallbackHue;
    bestSoft = 1.0;
  } else {
    final grid = _getEmitGrid();
    final pureDir = [wk[0] - math.min(wk[0], math.min(wk[1], wk[2])),
                     wk[1] - math.min(wk[0], math.min(wk[1], wk[2])),
                     wk[2] - math.min(wk[0], math.min(wk[1], wk[2]))];
    final pdL1 = math.max(pureDir[0] + pureDir[1] + pureDir[2], 1e-6);
    pureDir[0] /= pdL1;
    pureDir[1] /= pdL1;
    pureDir[2] /= pdL1;

    var coarseHi = 0;
    var coarseErr = 1e9;
    // Stay within physical spectral hues [0.00, 0.83] (Violet..Red) avoiding artificial magenta bands
    final maxHi = (_emitGridH * 0.835).round().clamp(1, _emitGridH - 1);
    for (var hi = 0; hi <= maxHi; hi++) {
      final u = grid[hi][0];
      final d0 = u[0] - pureDir[0];
      final d1 = u[1] - pureDir[1];
      final d2 = u[2] - pureDir[2];
      final err = d0 * d0 + d1 * d1 + d2 * d2;
      if (err < coarseErr) {
        coarseErr = err;
        coarseHi = hi;
      }
    }

    bestH = coarseHi / _emitGridH;
    bestSoft = 0.0;
    var bestErr = 1e9;
    for (var dh = -2; dh <= 2; dh++) {
      final hi = (coarseHi + dh).clamp(0, maxHi);
      for (var si = 0; si < _emitGridS; si++) {
        final ev = grid[hi][si];
        final el1 = math.max(ev[0] + ev[1] + ev[2], 1e-6);
        final d0 = ev[0] / el1 - tc[0];
        final d1 = ev[1] / el1 - tc[1];
        final d2 = ev[2] / el1 - tc[2];
        final err = d0 * d0 + d1 * d1 + d2 * d2;
        if (err < bestErr) {
          bestErr = err;
          bestH = hi / _emitGridH;
          bestSoft = si / (_emitGridS - 1);
        }
      }
    }

    // Fine exact 2D polish aligned to Rust softmax + soft emission physics
    final bh = bestH;
    final bs = bestSoft;
    for (final dh in const [-0.008, -0.004, 0.0, 0.004, 0.008]) {
      final h = (bh + dh).clamp(0.0, 0.83);
      for (final ds in const [-0.04, -0.02, 0.0, 0.02, 0.04]) {
        final sf = (bs + ds).clamp(0.0, 1.0);
        final ev = _computeSoftEmitRec2020(h, sf);
        final el1 = math.max(ev[0] + ev[1] + ev[2], 1e-6);
        final d0 = ev[0] / el1 - tc[0];
        final d1 = ev[1] / el1 - tc[1];
        final d2 = ev[2] / el1 - tc[2];
        final err = d0 * d0 + d1 * d1 + d2 * d2;
        if (err < bestErr) {
          bestErr = err;
          bestH = h;
          bestSoft = sf;
        }
      }
    }
  }

  final finalEv = _computeSoftEmitRec2020(bestH, bestSoft);
  final evL1 = math.max(finalEv[0] + finalEv[1] + finalEv[2], 1e-6);
  final deltaEv = (math.log(math.max(l1 / evL1, 1e-4)) / math.ln2).clamp(-4.5, 4.5);
  return (bestH, bestSoft, deltaEv);
}

/// Four-stage Full-Spectrum Adaptive Layer Stack Synthesizer.
/// Models true 32-band top-down absorption sensing + NNLS Rec.2020 emission matrix, inverting
/// directly into concise Curve A / Curve B / outputSoftness with gains strictly == 1.00.
List<LayerItem> synthesizeLayersFromConfig(
  SpectralInitConfig config, {
  bool collapsed = true,
}) {
  final senseOrdered = config.sensePoints;
  if (senseOrdered.isEmpty) {
    return EditDocument.defaultFilmLayers(collapsed: collapsed);
  }
  final excludes = config.excludePoints;
  final isFilm = config.style == SpectralInitStyle.film;

  // Preserve exact historical calibration at the untouched default triad (Blue/Green/Red)
  if (_isDefaultTriad(senseOrdered)) {
    final baseLayers = isFilm
        ? EditDocument.defaultFilmLayers(collapsed: collapsed)
        : EditDocument.defaultNeutralLayers(collapsed: collapsed);
    if (excludes.isEmpty) {
      return baseLayers;
    }
    final notchCurve = _buildExclusionFilterCurve(excludes);
    if (isFilm) {
      final first = baseLayers.first;
      return [
        first.copyWith(
          filter: first.filter?.copyWith(filterCurve: notchCurve),
        ),
        ...baseLayers.skip(1),
      ];
    } else {
      return [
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
        ...baseLayers,
      ];
    }
  }

  // Stage 1: Anti-crosstalk normalized Voronoi coverage over 380..780nm
  final voronoi = computeNormalizedVoronoiBands(config.keypoints);

  // Stage 2: Exclusion Tukey notch filter (physically attenuates rejected bands without WB compensation)
  final notchCurve = _buildExclusionFilterCurve(excludes);
  final outLayers = <LayerItem>[];
  if (isFilm) {
    outLayers.add(
      LayerItem(
        id: 'preset_hc_glow',
        name: 'Optical Scatter Veil',
        collapsed: collapsed,
        filter: FilterLayer(
          filterCurve: notchCurve,
          scattering: 0.08,
          reflection: 0.0,
        ),
      ),
    );
  } else if (excludes.isNotEmpty) {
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

  // Stage 3A: Mid-grey aligned top-down Beer-Lambert absorptions (gains remain 1.00)
  final kCount = senseOrdered.length;
  const stepNm = 400.0 / (_nBands - 1);
  final bandResps = <List<double>>[];
  final refEnergies = <double>[];
  for (var k = 0; k < kCount; k++) {
    final kp = senseOrdered[k];
    final band = voronoi[kp.id]!;
    final resp = List<double>.generate(
      _nBands,
      (b) => tukeyWindow(380.0 + b * stepNm, kp.wavelengthNm, band.toleranceNm, 0.34)
          .clamp(0.0, 1.0),
    );
    bandResps.add(resp);
    var refSum = 0.0;
    for (var b = 0; b < _nBands; b++) {
      refSum += resp[b] * _d65_32[b];
    }
    refEnergies.add(math.max(0.5 * refSum, 1e-6));
  }

  final targetMidAbs = kCount == 1 ? 0.78 : (kCount == 2 ? 0.62 : 0.50);
  final d65Beam = List<double>.from(_d65_32);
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
    final a = (targetMidAbs / math.max(tau, 0.25)).clamp(0.32, 0.85);
    absorptions[k] = a;
    for (var b = 0; b < _nBands; b++) {
      d65Beam[b] = math.max(d65Beam[b] * (1.0 - a * resp[b]), 0.02 * _d65_32[b]);
    }
  }

  // Stage 3B: Exact 32-band top-down sensing matrix A[k][c] for linear sRGB primaries
  final senseMat = List.generate(kCount, (_) => List<double>.filled(3, 0.0));
  for (var c = 0; c < 3; c++) {
    final beam = List<double>.generate(_nBands, (b) => _srgbPou[c][b] * _d65_32[b]);
    for (var k = 0; k < kCount; k++) {
      var sAbs = 0.0;
      final resp = bandResps[k];
      final a = absorptions[k];
      for (var b = 0; b < _nBands; b++) {
        final ab = beam[b] * a * resp[b];
        sAbs += ab;
        beam[b] = math.max(beam[b] - ab, 0.0);
      }
      senseMat[k][c] = sAbs / refEnergies[k];
    }
  }

  // Stage 3C: Prior-regularized NNLS solve for 3xK emission matrix W + exact D65 neutrality
  final priorVecs = List<List<double>>.generate(
    kCount,
    (k) => hueToRec2020Pure(wavelengthToHueNorm(senseOrdered[k].wavelengthNm)),
  );
  final priorScale = 1.0 / math.max(kCount / 3.0, 1.0);
  final wMat = List<List<double>>.generate(
    3,
    (r) => List<double>.generate(kCount, (k) => priorVecs[k][r] * priorScale),
  );

  const sampleSpecs = <(List<double> srgb, double weight)>[
    ([1.0, 1.0, 1.0], 8.0),
    ([1.0, 0.0, 0.0], 1.5),
    ([0.0, 1.0, 0.0], 1.5),
    ([0.0, 0.0, 1.0], 1.5),
    ([0.0, 1.0, 1.0], 1.0),
    ([1.0, 0.0, 1.0], 1.0),
    ([1.0, 1.0, 0.0], 1.0),
  ];
  final aSamples = sampleSpecs.map((s) {
    return List<double>.generate(kCount, (k) {
      return senseMat[k][0] * s.$1[0] + senseMat[k][1] * s.$1[1] + senseMat[k][2] * s.$1[2];
    });
  }).toList();
  final yTargets = sampleSpecs.map((s) => _mulMat3(_srgbToRec2020, s.$1)).toList();

  final reg = kCount >= 4 ? 0.14 : 0.005;
  for (var iter = 0; iter < 180; iter++) {
    for (var r = 0; r < 3; r++) {
      for (var k = 0; k < kCount; k++) {
        var num = reg * priorVecs[k][r] * priorScale;
        var den = reg;
        for (var pIdx = 0; pIdx < sampleSpecs.length; pIdx++) {
          final ak = aSamples[pIdx][k];
          final wt = sampleSpecs[pIdx].$2;
          var predOther = 0.0;
          for (var j = 0; j < kCount; j++) {
            if (j == k) continue;
            predOther += wMat[r][j] * aSamples[pIdx][j];
          }
          num += wt * ak * (yTargets[pIdx][r] - predOther);
          den += wt * ak * ak;
        }
        wMat[r][k] = math.max(0.0, num / math.max(den, 1e-8));
      }
    }
  }

  // Exact D65 neutral white-point lock: (W * A * [1,1,1]) == [1,1,1]
  final whiteA = List<double>.generate(
    kCount,
    (k) => senseMat[k][0] + senseMat[k][1] + senseMat[k][2],
  );
  for (var r = 0; r < 3; r++) {
    var curWhite = 0.0;
    for (var k = 0; k < kCount; k++) {
      curWhite += wMat[r][k] * whiteA[k];
    }
    if (curWhite > 1e-5) {
      final scale = 1.0 / curWhite;
      for (var k = 0; k < kCount; k++) {
        wMat[r][k] *= scale;
      }
    }
  }

  // Stage 4: Invert each W[:, k] -> concise (Curve B hue, outputSoftness, Curve A offset)
  final enableVDir = kCount >= 3;
  for (var k = 0; k < kCount; k++) {
    final kp = senseOrdered[k];
    final band = voronoi[kp.id]!;
    final wlHue = wavelengthToHueNorm(kp.wavelengthNm);
    final (hueNorm, softness, deltaEv) = _invertRec2020ToEmissionControls(
      [wMat[0][k], wMat[1][k], wMat[2][k]],
      wlHue,
    );
    final greyLogOffset = (math.log(math.max(whiteA[k], 1e-4)) / math.ln2).clamp(-2.5, 2.5);

    late final Curve1D curveA;
    late final bool curveAEnabled;
    late final Curve1D curveB;
    late final bool curveBEnabled;

    if (isFilm) {
      curveAEnabled = true;
      curveA = Curve1D(
        points: _filmContrastCurveA.points
            .map(
              (pt) => CurvePoint(
                x: (pt.x + greyLogOffset).clamp(-6.0, 6.0),
                y: (pt.y + greyLogOffset + deltaEv).clamp(-6.0, 6.0),
              ),
            )
            .toList(),
      ).normalizedWithBounds(
        xMin: -6.0,
        xMax: 6.0,
        mode: CurveExtrapolation.tangent,
        minY: -6.0,
        maxY: 6.0,
      );
      curveB = _interpolateFilmCurveB(hueNorm, chromaScale: 1.0 - softness);
      curveBEnabled = true;
    } else {
      curveAEnabled = deltaEv.abs() >= 0.015;
      curveA = curveAEnabled
          ? Curve1D(
              points: [
                CurvePoint(x: -6.0, y: (-6.0 + deltaEv).clamp(-6.0, 6.0)),
                CurvePoint(x: -2.0, y: (-2.0 + deltaEv).clamp(-6.0, 6.0)),
                CurvePoint(x: 0.0, y: deltaEv.clamp(-5.9, 5.9)),
                CurvePoint(x: 2.0, y: (2.0 + deltaEv).clamp(-6.0, 6.0)),
                CurvePoint(x: 6.0, y: (6.0 + deltaEv).clamp(-6.0, 6.0)),
              ],
            )
          : Curve1D.linearExposureIdentity();
      curveBEnabled = (hueNorm - wlHue).abs() >= 0.005;
      curveB = Curve1D.flatHueExposure(curveBEnabled ? hueNorm : wlHue);
    }

    outLayers.add(
      LayerItem(
        id: 'spec_layer_${k}_${kp.id}',
        name: '${kp.wavelengthNm.round()} nm Chromogenic',
        collapsed: collapsed,
        chromogenic: ChromogenicLayer(
          sources: [
            WavelengthSource(
              wavelengthNm: kp.wavelengthNm,
              toleranceNm: band.toleranceNm,
              softness: 0.34,
            ),
          ],
          absorption: double.parse(absorptions[k].toStringAsFixed(3)),
          inhibitionTolerance: isFilm ? 0.35 : 0.20,
          inhibitionSelf: isFilm ? 0.08 : 0.0,
          vDirEnabled: enableVDir,
          vDirStrength: enableVDir ? (isFilm ? 0.26 : 0.12) : 0.0,
          vDirTolerance: kDefaultVDirTolerance,
          inhibitionAdjacent: enableVDir ? (isFilm ? 0.26 : 0.12) : 0.0,
          inhibitionCross: enableVDir ? (isFilm ? 0.26 : 0.0) : 0.0,
          curveA: curveA,
          curveB: curveB,
          curveAEnabled: curveAEnabled,
          curveBEnabled: curveBEnabled,
          curveBVersion: kCurveBVersionAbsoluteHue,
          outputSoftness: double.parse(softness.toStringAsFixed(3)),
          gain: 1.00,
        ),
      ),
    );
  }

  return outLayers;
}

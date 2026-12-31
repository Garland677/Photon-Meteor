import 'dart:convert';

import 'package:flutter/foundation.dart';

import 'curve_math.dart';
import 'spectral_init.dart';

const int kCurveBVersionAbsoluteHue = 2;
const double kDefaultVDirStrength = 0.12;
const double kDefaultVDirTolerance = 0.35;
const Curve1D kDefaultTextureActivationCurve = Curve1D(
  points: [
    CurvePoint(x: 0.0, y: 1.0),
    CurvePoint(x: 0.5, y: 1.0),
    CurvePoint(x: 1.0, y: 1.0),
  ],
);

enum PixelBinningMode {
  original('original', 1),
  bin2x2('bin_2x2', 2),
  bin3x3('bin_3x3', 3),
  bin4x4('bin_4x4', 4);

  const PixelBinningMode(this.wire, this.factor);
  final String wire;
  final int factor;

  static PixelBinningMode fromWire(String? w) {
    switch (w) {
      case 'bin_2x2':
      case 'bin2x2':
        return bin2x2;
      case 'bin_3x3':
      case 'bin3x3':
        return bin3x3;
      case 'bin_4x4':
      case 'bin4x4':
        return bin4x4;
      default:
        return original;
    }
  }
}

class CurvePoint {
  const CurvePoint({required this.x, required this.y});

  final double x;
  final double y;

  Map<String, dynamic> toJson() => {'x': x, 'y': y};

  factory CurvePoint.fromJson(Map<String, dynamic> json) => CurvePoint(
        x: (json['x'] as num).toDouble(),
        y: (json['y'] as num).toDouble(),
      );
}

class Curve1D {
  const Curve1D({required this.points});

  final List<CurvePoint> points;

  factory Curve1D.linearExposureIdentity() => const Curve1D(
        points: [
          CurvePoint(x: -6.0, y: -6.0),
          CurvePoint(x: 0.0, y: 0.0),
          CurvePoint(x: 6.0, y: 6.0),
        ],
      );

  factory Curve1D.flatHueExposure(double hueNorm) {
    final h = hueNorm.clamp(0.0, 1.0);
    return Curve1D(
      points: [
        CurvePoint(x: -6.0, y: h),
        CurvePoint(x: 0.0, y: h),
        CurvePoint(x: 6.0, y: h),
      ],
    );
  }

  factory Curve1D.flatZeroExposure() => const Curve1D(
        points: [
          CurvePoint(x: -6.0, y: 0.0),
          CurvePoint(x: 0.0, y: 0.0),
          CurvePoint(x: 6.0, y: 0.0),
        ],
      );

  factory Curve1D.flatZeroWavelength() => const Curve1D(
        points: [
          CurvePoint(x: 380.0, y: 0.0),
          CurvePoint(x: 580.0, y: 0.0),
          CurvePoint(x: 780.0, y: 0.0),
        ],
      );

  factory Curve1D.flatSensitivityIdentity() => const Curve1D(
        points: [
          CurvePoint(x: 0.0, y: 1.0),
          CurvePoint(x: 0.5, y: 1.0),
          CurvePoint(x: 1.0, y: 1.0),
        ],
      );

  factory Curve1D.flatTextureActivation() => kDefaultTextureActivationCurve;

  Curve1D copyWith({List<CurvePoint>? points}) =>
      Curve1D(points: points ?? List<CurvePoint>.from(this.points));

  /// Sanitizes, sorts, and deduplicates control points within bounds WITHOUT forcing boundary
  /// endpoints at `xMin` / `xMax`, allowing leftmost and rightmost handles to move inward freely.
  Curve1D sanitized({
    required double xMin,
    required double xMax,
    double minY = -double.infinity,
    double maxY = double.infinity,
  }) {
    final cleaned = points
        .where((p) => p.x.isFinite && p.y.isFinite)
        .map((p) => CurvePoint(x: p.x.clamp(xMin, xMax), y: p.y.clamp(minY, maxY)))
        .toList()
      ..sort((a, b) => a.x.compareTo(b.x));
    final deduped = <CurvePoint>[];
    for (final pt in cleaned) {
      if (deduped.isNotEmpty && (pt.x - deduped.last.x).abs() < 1e-4) {
        deduped[deduped.length - 1] = pt;
      } else {
        deduped.add(pt);
      }
    }
    if (deduped.isEmpty) {
      final yL = minY.isFinite && minY >= 0 ? minY : xMin.clamp(minY, maxY);
      final yR = maxY.isFinite && maxY <= 1.0 && minY >= 0 ? maxY : xMax.clamp(minY, maxY);
      return Curve1D(points: [
        CurvePoint(x: xMin, y: yL),
        CurvePoint(x: (xMin + xMax) * 0.5, y: (yL + yR) * 0.5),
        CurvePoint(x: xMax, y: yR),
      ]);
    }
    return Curve1D(points: deduped);
  }

  /// Ensures control points are sorted within `[xMin, xMax]` and always include
  /// explicit boundary endpoints at `xMin` and `xMax`.
  Curve1D normalizedWithBounds({
    required double xMin,
    required double xMax,
    required CurveExtrapolation mode,
    double minY = -double.infinity,
    double maxY = double.infinity,
  }) {
    final cleaned = points
        .where((p) => p.x.isFinite && p.y.isFinite)
        .map((p) => CurvePoint(x: p.x.clamp(xMin, xMax), y: p.y.clamp(minY, maxY)))
        .toList()
      ..sort((a, b) => a.x.compareTo(b.x));
    final deduped = <CurvePoint>[];
    for (final pt in cleaned) {
      if (deduped.isNotEmpty && (pt.x - deduped.last.x).abs() < 1e-4) {
        deduped[deduped.length - 1] = pt;
      } else {
        deduped.add(pt);
      }
    }
    if (deduped.isEmpty) {
      final yL = minY.isFinite && minY >= 0 ? minY : xMin.clamp(minY, maxY);
      final yR = maxY.isFinite && maxY <= 1.0 && minY >= 0 ? maxY : xMax.clamp(minY, maxY);
      return Curve1D(points: [
        CurvePoint(x: xMin, y: yL),
        CurvePoint(x: (xMin + xMax) * 0.5, y: (yL + yR) * 0.5),
        CurvePoint(x: xMax, y: yR),
      ]);
    }
    final baseCurve = Curve1D(points: deduped);
    if (deduped.first.x > xMin + 1e-3) {
      final yL = evaluateCurvePchip(baseCurve, xMin, mode, minY: minY, maxY: maxY)
          .clamp(minY, maxY);
      deduped.insert(0, CurvePoint(x: xMin, y: yL));
    } else {
      deduped[0] = CurvePoint(x: xMin, y: deduped.first.y);
    }
    if (deduped.last.x < xMax - 1e-3) {
      final yR = evaluateCurvePchip(baseCurve, xMax, mode, minY: minY, maxY: maxY)
          .clamp(minY, maxY);
      deduped.add(CurvePoint(x: xMax, y: yR));
    } else {
      deduped[deduped.length - 1] = CurvePoint(x: xMax, y: deduped.last.y);
    }
    return Curve1D(points: deduped);
  }

  Map<String, dynamic> toJson() => {
        'points': points.map((p) => p.toJson()).toList(),
      };

  factory Curve1D.fromJson(Map<String, dynamic> json) => Curve1D(
        points: (json['points'] as List<dynamic>)
            .map((e) => CurvePoint.fromJson(e as Map<String, dynamic>))
            .toList(),
      );
}

enum InputMeteringMode {
  sceneAverage('scene_average'),
  manual('manual');

  const InputMeteringMode(this.wire);
  final String wire;

  static InputMeteringMode fromWire(String? w) =>
      values.firstWhere((e) => e.wire == w, orElse: () => sceneAverage);
}

class InputParams {
  const InputParams({
    this.autoExposureMode = InputMeteringMode.sceneAverage,
    this.exposureEv = 0.0,
    this.temperature = 0.0,
    this.tint = 0.0,
    this.highlights = 0.0,
    this.shadows = 0.0,
    this.pixelBinning = PixelBinningMode.original,
    required this.lumaCurve,
  });

  final InputMeteringMode autoExposureMode;
  final double exposureEv;
  final double temperature;
  final double tint;
  final double highlights;
  final double shadows;
  final PixelBinningMode pixelBinning;
  final Curve1D lumaCurve;

  factory InputParams.defaults({
    PixelBinningMode pixelBinning = PixelBinningMode.original,
  }) =>
      InputParams(
        pixelBinning: pixelBinning,
        lumaCurve: Curve1D.linearExposureIdentity(),
      );

  InputParams copyWith({
    InputMeteringMode? autoExposureMode,
    double? exposureEv,
    double? temperature,
    double? tint,
    double? highlights,
    double? shadows,
    PixelBinningMode? pixelBinning,
    Curve1D? lumaCurve,
  }) =>
      InputParams(
        autoExposureMode: autoExposureMode ?? this.autoExposureMode,
        exposureEv: exposureEv ?? this.exposureEv,
        temperature: temperature ?? this.temperature,
        tint: tint ?? this.tint,
        highlights: highlights ?? this.highlights,
        shadows: shadows ?? this.shadows,
        pixelBinning: pixelBinning ?? this.pixelBinning,
        lumaCurve: lumaCurve ?? this.lumaCurve,
      );

  Map<String, dynamic> toJson() => {
        'auto_exposure_mode': autoExposureMode.wire,
        'exposure_ev': exposureEv,
        'temperature': temperature,
        'tint': tint,
        'highlights': highlights,
        'shadows': shadows,
        'pixel_binning': pixelBinning.wire,
        'luma_curve': lumaCurve.toJson(),
      };

  factory InputParams.fromJson(Map<String, dynamic> json) => InputParams(
        autoExposureMode: InputMeteringMode.fromWire(json['auto_exposure_mode'] as String?),
        exposureEv: (json['exposure_ev'] as num?)?.toDouble() ?? 0.0,
        temperature: (json['temperature'] as num?)?.toDouble() ?? 0.0,
        tint: (json['tint'] as num?)?.toDouble() ?? 0.0,
        highlights: (json['highlights'] as num?)?.toDouble() ?? 0.0,
        shadows: (json['shadows'] as num?)?.toDouble() ?? 0.0,
        pixelBinning: PixelBinningMode.fromWire(json['pixel_binning'] as String?),
        lumaCurve: (json['luma_curve'] != null
                ? Curve1D.fromJson(json['luma_curve'] as Map<String, dynamic>)
                : Curve1D.linearExposureIdentity())
            .sanitized(
          xMin: -6.0,
          xMax: 6.0,
          minY: -6.0,
          maxY: 6.0,
        ),
      );
}

class WavelengthSource {
  const WavelengthSource({
    required this.wavelengthNm,
    required this.toleranceNm,
    required this.softness,
    this.toleranceLeftNm,
    this.toleranceRightNm,
    this.sensitivityCurve,
  });

  final double wavelengthNm;
  final double toleranceNm;
  final double softness;
  final double? toleranceLeftNm;
  final double? toleranceRightNm;
  final Curve1D? sensitivityCurve;

  double get effectiveLeftHalfNm => (toleranceLeftNm ?? toleranceNm * 0.5).clamp(1.0, 400.0).toDouble();
  double get effectiveRightHalfNm => (toleranceRightNm ?? toleranceNm * 0.5).clamp(1.0, 400.0).toDouble();
  bool get isAsymmetric =>
      toleranceLeftNm != null &&
      toleranceRightNm != null;

  /// Full physical spectral coverage bounds `[lo, hi]` in nm including softness feathering.
  (double lo, double hi) get effectiveCoverBoundsNm {
    final s = softness.clamp(0.0, 1.0);
    final lo = (wavelengthNm - effectiveLeftHalfNm * (1.0 + s)).clamp(380.0, 780.0).toDouble();
    final hi = (wavelengthNm + effectiveRightHalfNm * (1.0 + s)).clamp(380.0, 780.0).toDouble();
    if (hi <= lo + 1e-3) {
      final c = wavelengthNm.clamp(380.0, 780.0).toDouble();
      return (c - 1.0 < 380.0 ? 380.0 : c - 1.0, c + 1.0 > 780.0 ? 780.0 : c + 1.0);
    }
    return (lo, hi);
  }

  Curve1D get effectiveSensitivityCurve =>
      (sensitivityCurve != null && sensitivityCurve!.points.length >= 2)
          ? sensitivityCurve!
          : Curve1D.flatSensitivityIdentity();

  WavelengthSource copyWith({
    double? wavelengthNm,
    double? toleranceNm,
    double? softness,
    double? toleranceLeftNm,
    double? toleranceRightNm,
    Curve1D? sensitivityCurve,
    bool clearAsymmetric = false,
    bool clearSensitivityCurve = false,
  }) =>
      WavelengthSource(
        wavelengthNm: wavelengthNm ?? this.wavelengthNm,
        toleranceNm: toleranceNm ?? this.toleranceNm,
        softness: softness ?? this.softness,
        toleranceLeftNm: clearAsymmetric ? null : (toleranceLeftNm ?? this.toleranceLeftNm),
        toleranceRightNm: clearAsymmetric ? null : (toleranceRightNm ?? this.toleranceRightNm),
        sensitivityCurve: clearSensitivityCurve ? null : (sensitivityCurve ?? this.sensitivityCurve),
      );

  Map<String, dynamic> toJson() => {
        'wavelength_nm': wavelengthNm,
        'tolerance_nm': toleranceNm,
        'softness': softness,
        if (toleranceLeftNm != null) 'tolerance_left_nm': toleranceLeftNm,
        if (toleranceRightNm != null) 'tolerance_right_nm': toleranceRightNm,
        if (sensitivityCurve != null && !isFlatSensitivityCurve(sensitivityCurve))
          'sensitivity_curve': sensitivityCurve!.toJson(),
      };

  factory WavelengthSource.fromJson(Map<String, dynamic> json) => WavelengthSource(
        wavelengthNm: (json['wavelength_nm'] as num).toDouble(),
        toleranceNm: (json['tolerance_nm'] as num).toDouble(),
        softness: (json['softness'] as num).toDouble(),
        toleranceLeftNm: (json['tolerance_left_nm'] as num?)?.toDouble(),
        toleranceRightNm: (json['tolerance_right_nm'] as num?)?.toDouble(),
        sensitivityCurve: json['sensitivity_curve'] != null
            ? Curve1D.fromJson(json['sensitivity_curve'] as Map<String, dynamic>).sanitized(
                xMin: 0.0,
                xMax: 1.0,
                minY: 0.0,
                maxY: 2.0,
              )
            : null,
      );
}

class ChromogenicLayer {
  const ChromogenicLayer({
    required this.sources,
    this.strayLightTolerance = 0.0,
    this.strayLightPermeability = 1.0,
    this.absorption = 0.45,
    this.inhibitionTolerance = 0.5,
    this.inhibitionSelf = 0.0,
    this.vDirEnabled = true,
    this.vDirStrength = kDefaultVDirStrength,
    this.vDirTolerance = kDefaultVDirTolerance,
    this.inhibitionAdjacent = 0.12,
    this.inhibitionCross = 0.12,
    this.textureActivationCurve = kDefaultTextureActivationCurve,
    this.textureActivationEnabled = true,
    required this.curveA,
    required this.curveB,
    this.curveAEnabled = false,
    this.curveBEnabled = false,
    this.curveBVersion = kCurveBVersionAbsoluteHue,
    this.outputSoftness = 0.04,
    this.gain = 1.0,
  });

  final List<WavelengthSource> sources;
  final double strayLightTolerance;
  final double strayLightPermeability;
  final double absorption;
  final double inhibitionTolerance;
  final double inhibitionSelf;
  final bool vDirEnabled;
  final double vDirStrength;
  final double vDirTolerance;
  final double inhibitionAdjacent;
  final double inhibitionCross;
  final Curve1D textureActivationCurve;
  final bool textureActivationEnabled;
  final Curve1D curveA;
  final Curve1D curveB;
  final bool curveAEnabled;
  final bool curveBEnabled;
  final int curveBVersion;
  final double outputSoftness;
  final double gain;

  double get primaryHueNorm =>
      wavelengthToHueNorm(sources.isNotEmpty ? sources.first.wavelengthNm : 536.0);

  Curve1D get effectiveTextureActivationCurve =>
      textureActivationEnabled ? textureActivationCurve : kDefaultTextureActivationCurve;

  bool get hasActiveTextureActivation =>
      textureActivationEnabled &&
      textureActivationCurve.points.any((p) => (p.y - 1.0).abs() > 1e-4);

  Curve1D get resolvedCurveB {
    if (curveBVersion >= kCurveBVersionAbsoluteHue &&
        curveB.points.isNotEmpty &&
        curveB.points.every((p) => p.y >= -0.001 && p.y <= 1.001)) {
      return curveB;
    }
    return Curve1D.flatHueExposure(primaryHueNorm);
  }

  Curve1D get effectiveCurveA =>
      curveAEnabled ? curveA : Curve1D.linearExposureIdentity();

  Curve1D get effectiveCurveB =>
      curveBEnabled ? resolvedCurveB : Curve1D.flatHueExposure(primaryHueNorm);

  factory ChromogenicLayer.defaults({
    double wavelengthNm = 536.0,
    double toleranceNm = 72.0,
    double softness = 0.42,
  }) =>
      ChromogenicLayer(
        sources: [
          WavelengthSource(
            wavelengthNm: wavelengthNm,
            toleranceNm: toleranceNm,
            softness: softness,
          ),
        ],
        curveA: Curve1D.linearExposureIdentity(),
        curveB: Curve1D.flatHueExposure(wavelengthToHueNorm(wavelengthNm)),
        curveAEnabled: false,
        curveBEnabled: false,
        curveBVersion: kCurveBVersionAbsoluteHue,
      );

  ChromogenicLayer copyWith({
    List<WavelengthSource>? sources,
    double? strayLightTolerance,
    double? strayLightPermeability,
    double? absorption,
    double? inhibitionTolerance,
    double? inhibitionSelf,
    bool? vDirEnabled,
    double? vDirStrength,
    double? vDirTolerance,
    double? inhibitionAdjacent,
    double? inhibitionCross,
    Curve1D? textureActivationCurve,
    bool? textureActivationEnabled,
    Curve1D? curveA,
    Curve1D? curveB,
    bool? curveAEnabled,
    bool? curveBEnabled,
    int? curveBVersion,
    double? outputSoftness,
    double? gain,
  }) =>
      ChromogenicLayer(
        sources: sources ?? List<WavelengthSource>.from(this.sources),
        strayLightTolerance: strayLightTolerance ?? this.strayLightTolerance,
        strayLightPermeability: strayLightPermeability ?? this.strayLightPermeability,
        absorption: absorption ?? this.absorption,
        inhibitionTolerance: inhibitionTolerance ?? this.inhibitionTolerance,
        inhibitionSelf: inhibitionSelf ?? this.inhibitionSelf,
        vDirEnabled: vDirEnabled ?? this.vDirEnabled,
        vDirStrength: vDirStrength ?? this.vDirStrength,
        vDirTolerance: vDirTolerance ?? this.vDirTolerance,
        inhibitionAdjacent: inhibitionAdjacent ?? this.inhibitionAdjacent,
        inhibitionCross: inhibitionCross ?? this.inhibitionCross,
        textureActivationCurve: textureActivationCurve ?? this.textureActivationCurve,
        textureActivationEnabled: textureActivationEnabled ?? this.textureActivationEnabled,
        curveA: curveA ?? this.curveA,
        curveB: curveB ?? this.curveB,
        curveAEnabled: curveAEnabled ?? this.curveAEnabled,
        curveBEnabled: curveBEnabled ?? this.curveBEnabled,
        curveBVersion: curveBVersion ?? this.curveBVersion,
        outputSoftness: outputSoftness ?? this.outputSoftness,
        gain: gain ?? this.gain,
      );

  Map<String, dynamic> toJson() => {
        'type': 'chromogenic',
        'sources': sources.map((s) => s.toJson()).toList(),
        'stray_light_tolerance': strayLightTolerance,
        'stray_light_permeability': strayLightPermeability,
        'absorption': absorption,
        'inhibition_tolerance': inhibitionTolerance,
        'inhibition_self': inhibitionSelf,
        'v_dir_enabled': vDirEnabled,
        'v_dir_strength': vDirStrength,
        'v_dir_tolerance': vDirTolerance,
        'inhibition_adjacent': inhibitionAdjacent,
        'inhibition_cross': inhibitionCross,
        'texture_activation_curve': textureActivationCurve.toJson(),
        'texture_activation_enabled': textureActivationEnabled,
        'curve_a': curveA.toJson(),
        'curve_b': curveB.toJson(),
        'curve_a_enabled': curveAEnabled,
        'curve_b_enabled': curveBEnabled,
        'curve_b_version': curveBVersion,
        'output_softness': outputSoftness,
        'gain': gain,
      };

  static bool _isCurveANonIdentity(Curve1D curve) =>
      curve.points.any((p) => (p.y - p.x).abs() > 0.05);

  static bool _isCurveBNonFlat(Curve1D curve, double primaryHue) =>
      curve.points.any((p) => (p.y - primaryHue).abs() > 0.015);

  factory ChromogenicLayer.fromJson(Map<String, dynamic> json) {
    final sources = (json['sources'] as List<dynamic>? ?? const [])
        .map((e) => WavelengthSource.fromJson(e as Map<String, dynamic>))
        .toList();
    final primaryHue = wavelengthToHueNorm(sources.isNotEmpty ? sources.first.wavelengthNm : 536.0);
    final version = (json['curve_b_version'] as num?)?.toInt() ?? 0;
    final rawCurveB = json['curve_b'] != null
        ? Curve1D.fromJson(json['curve_b'] as Map<String, dynamic>)
        : Curve1D.flatHueExposure(primaryHue);
    final migratedCurveB = ((version >= kCurveBVersionAbsoluteHue &&
                rawCurveB.points.isNotEmpty &&
                rawCurveB.points.every((p) => p.y >= -0.001 && p.y <= 1.001))
            ? rawCurveB
            : Curve1D.flatHueExposure(primaryHue))
        .sanitized(
      xMin: -6.0,
      xMax: 6.0,
      minY: 0.0,
      maxY: 1.0,
    );
    final rawCurveA = json['curve_a'] != null
        ? Curve1D.fromJson(json['curve_a'] as Map<String, dynamic>)
        : Curve1D.linearExposureIdentity();
    final normCurveA = rawCurveA.sanitized(
      xMin: -6.0,
      xMax: 6.0,
      minY: -6.0,
      maxY: 6.0,
    );
    return ChromogenicLayer(
      sources: sources,
      strayLightTolerance: (json['stray_light_tolerance'] as num?)?.toDouble() ?? 0.0,
      strayLightPermeability: (json['stray_light_permeability'] as num?)?.toDouble() ?? 1.0,
      absorption: (json['absorption'] as num?)?.toDouble() ?? 0.45,
      inhibitionTolerance: (json['inhibition_tolerance'] as num?)?.toDouble() ?? 0.5,
      inhibitionSelf: (json['inhibition_self'] as num?)?.toDouble() ?? 0.0,
      vDirEnabled: (json['v_dir_enabled'] as bool?) ?? true,
      vDirStrength: (json['v_dir_strength'] as num?)?.toDouble() ?? kDefaultVDirStrength,
      vDirTolerance: (json['v_dir_tolerance'] as num?)?.toDouble() ?? kDefaultVDirTolerance,
      inhibitionAdjacent: (json['inhibition_adjacent'] as num?)?.toDouble() ?? 0.12,
      inhibitionCross: (json['inhibition_cross'] as num?)?.toDouble() ?? 0.12,
      textureActivationCurve: json['texture_activation_curve'] != null
          ? Curve1D.fromJson(json['texture_activation_curve'] as Map<String, dynamic>).sanitized(
              xMin: 0.0,
              xMax: 1.0,
              minY: 0.0,
              maxY: 2.0,
            )
          : kDefaultTextureActivationCurve,
      textureActivationEnabled: (json['texture_activation_enabled'] as bool?) ?? true,
      curveA: normCurveA,
      curveB: migratedCurveB,
      curveAEnabled: (json['curve_a_enabled'] as bool?) ?? _isCurveANonIdentity(normCurveA),
      curveBEnabled: (json['curve_b_enabled'] as bool?) ?? _isCurveBNonFlat(migratedCurveB, primaryHue),
      curveBVersion: kCurveBVersionAbsoluteHue,
      outputSoftness: (json['output_softness'] as num?)?.toDouble() ?? 0.04,
      gain: (json['gain'] as num?)?.toDouble() ?? 1.0,
    );
  }
}

class FilterLayer {
  const FilterLayer({
    required this.filterCurve,
    this.scattering = 0.0,
    this.scatteringThreshold = 0.50,
    this.reflection = 0.0,
  });

  final Curve1D filterCurve;
  final double scattering;
  /// Relative-luminance threshold in `[0.0, 1.0]` spanning `[log_p05, log_p995]`.
  /// Defaults to `0.50` so optical scattering naturally targets bright highlights with a soft knee.
  final double scatteringThreshold;
  final double reflection;

  factory FilterLayer.defaults() => FilterLayer(
        filterCurve: Curve1D.flatZeroWavelength(),
        scatteringThreshold: 0.50,
      );

  FilterLayer copyWith({
    Curve1D? filterCurve,
    double? scattering,
    double? scatteringThreshold,
    double? reflection,
  }) =>
      FilterLayer(
        filterCurve: filterCurve ?? this.filterCurve,
        scattering: scattering ?? this.scattering,
        scatteringThreshold: scatteringThreshold ?? this.scatteringThreshold,
        reflection: reflection ?? this.reflection,
      );

  Map<String, dynamic> toJson() => {
        'type': 'filter',
        'filter_curve': filterCurve.toJson(),
        'scattering': scattering,
        'scattering_threshold': scatteringThreshold,
        'reflection': reflection,
      };

  factory FilterLayer.fromJson(Map<String, dynamic> json) => FilterLayer(
        filterCurve: (json['filter_curve'] != null
                ? Curve1D.fromJson(json['filter_curve'] as Map<String, dynamic>)
                : Curve1D.flatZeroWavelength())
            .sanitized(
          xMin: 380.0,
          xMax: 780.0,
          minY: 0.0,
          maxY: 1.0,
        ),
        scattering: (json['scattering'] as num?)?.toDouble() ?? 0.0,
        scatteringThreshold:
            ((json['scattering_threshold'] as num?)?.toDouble() ?? 0.50).clamp(0.0, 1.0).toDouble(),
        reflection: (json['reflection'] as num?)?.toDouble() ?? 0.0,
      );
}

class LayerItem {
  const LayerItem({
    required this.id,
    required this.name,
    this.visible = true,
    this.collapsed = false,
    this.chromogenic,
    this.filter,
  });

  final String id;
  final String name;
  final bool visible;
  final bool collapsed;
  final ChromogenicLayer? chromogenic;
  final FilterLayer? filter;

  bool get isChromogenic => chromogenic != null;
  bool get isFilter => filter != null;

  LayerItem copyWith({
    String? id,
    String? name,
    bool? visible,
    bool? collapsed,
    ChromogenicLayer? chromogenic,
    FilterLayer? filter,
  }) =>
      LayerItem(
        id: id ?? this.id,
        name: name ?? this.name,
        visible: visible ?? this.visible,
        collapsed: collapsed ?? this.collapsed,
        chromogenic: chromogenic ?? this.chromogenic,
        filter: filter ?? this.filter,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'name': name,
        'visible': visible,
        'collapsed': collapsed,
        'kind': isChromogenic ? chromogenic!.toJson() : filter!.toJson(),
      };

  factory LayerItem.fromJson(Map<String, dynamic> json) {
    final kind = json['kind'] as Map<String, dynamic>;
    final type = kind['type'] as String;
    return LayerItem(
      id: json['id'] as String,
      name: json['name'] as String,
      visible: json['visible'] as bool? ?? true,
      collapsed: json['collapsed'] as bool? ?? false,
      chromogenic: type == 'chromogenic' ? ChromogenicLayer.fromJson(kind) : null,
      filter: type == 'filter' ? FilterLayer.fromJson(kind) : null,
    );
  }
}

enum AutoExposureMode {
  followRestore('follow_restore'),
  sceneAverage('scene_average');

  const AutoExposureMode(this.wire);
  final String wire;

  static AutoExposureMode fromWire(String? w) =>
      values.firstWhere((e) => e.wire == w, orElse: () => sceneAverage);
}

enum OutputColorSpace {
  sRgb('s_rgb'),
  displayP3('display_p3'),
  rec2020('rec2020');

  const OutputColorSpace(this.wire);
  final String wire;

  static OutputColorSpace fromWire(String? w) =>
      values.firstWhere((e) => e.wire == w, orElse: () => sRgb);
}

class PrintParams {
  const PrintParams({
    this.autoExposureMode = AutoExposureMode.sceneAverage,
    this.exposureEv = 0.0,
    this.dynamicRangeStops = 12.0,
    this.resolutionScale = 1.0,
    this.sensorSize = 1.0,
    this.sensorOffsetX = 0.0,
    this.sensorOffsetY = 0.0,
    this.cropLeft = 0.0,
    this.cropTop = 0.0,
    this.cropWidth = 1.0,
    this.cropHeight = 1.0,
    this.quarterTurns = 0,
    this.rotationDeg = 0.0,
    this.distortionStrength = 1.0,
    this.outputColorSpace = OutputColorSpace.sRgb,
  });

  final AutoExposureMode autoExposureMode;
  final double exposureEv;
  final double dynamicRangeStops;
  final double resolutionScale;
  final double sensorSize;
  final double sensorOffsetX;
  final double sensorOffsetY;
  final double cropLeft;
  final double cropTop;
  final double cropWidth;
  final double cropHeight;
  final int quarterTurns;
  final double rotationDeg;
  final double distortionStrength;
  final OutputColorSpace outputColorSpace;

  bool get hasCropOrRotation =>
      cropLeft.abs() > 1e-3 ||
      cropTop.abs() > 1e-3 ||
      (cropWidth - 1.0).abs() > 1e-3 ||
      (cropHeight - 1.0).abs() > 1e-3 ||
      (quarterTurns % 4) != 0 ||
      rotationDeg.abs() > 1e-2;

  /// Rotates both `quarterTurns` and the oriented crop rectangle by +1 (90° CW) or -1 (90° CCW).
  PrintParams rotateQuarterTurns(int delta) {
    final step = delta >= 0 ? 1 : -1;
    final nextQ = (quarterTurns + step) % 4;
    final normalizedQ = nextQ < 0 ? nextQ + 4 : nextQ;
    // Transform normalized crop box in step-by-step orientation
    final double nl;
    final double nt;
    if (step > 0) {
      // 90 deg CW: (l, t, w, h) -> (1 - t - h, l, h, w)
      nl = (1.0 - cropTop - cropHeight).clamp(0.0, 1.0);
      nt = cropLeft.clamp(0.0, 1.0);
    } else {
      // 90 deg CCW: (l, t, w, h) -> (t, 1 - l - w, h, w)
      nl = cropTop.clamp(0.0, 1.0);
      nt = (1.0 - cropLeft - cropWidth).clamp(0.0, 1.0);
    }
    final nw = cropHeight.clamp(0.1, 1.0 - nl);
    final nh = cropWidth.clamp(0.1, 1.0 - nt);
    return copyWith(
      quarterTurns: normalizedQ,
      cropLeft: nl,
      cropTop: nt,
      cropWidth: nw,
      cropHeight: nh,
    );
  }

  PrintParams copyWith({
    AutoExposureMode? autoExposureMode,
    double? exposureEv,
    double? dynamicRangeStops,
    double? resolutionScale,
    double? sensorSize,
    double? sensorOffsetX,
    double? sensorOffsetY,
    double? cropLeft,
    double? cropTop,
    double? cropWidth,
    double? cropHeight,
    int? quarterTurns,
    double? rotationDeg,
    double? distortionStrength,
    OutputColorSpace? outputColorSpace,
  }) =>
      PrintParams(
        autoExposureMode: autoExposureMode ?? this.autoExposureMode,
        exposureEv: exposureEv ?? this.exposureEv,
        dynamicRangeStops: dynamicRangeStops ?? this.dynamicRangeStops,
        resolutionScale: resolutionScale ?? this.resolutionScale,
        sensorSize: sensorSize ?? this.sensorSize,
        sensorOffsetX: sensorOffsetX ?? this.sensorOffsetX,
        sensorOffsetY: sensorOffsetY ?? this.sensorOffsetY,
        cropLeft: cropLeft ?? this.cropLeft,
        cropTop: cropTop ?? this.cropTop,
        cropWidth: cropWidth ?? this.cropWidth,
        cropHeight: cropHeight ?? this.cropHeight,
        quarterTurns: quarterTurns ?? this.quarterTurns,
        rotationDeg: rotationDeg ?? this.rotationDeg,
        distortionStrength: distortionStrength ?? this.distortionStrength,
        outputColorSpace: outputColorSpace ?? this.outputColorSpace,
      );

  Map<String, dynamic> toJson() => {
        'auto_exposure_mode': autoExposureMode.wire,
        'exposure_ev': exposureEv,
        'dynamic_range_stops': dynamicRangeStops,
        'resolution_scale': resolutionScale,
        'sensor_size': sensorSize,
        'sensor_offset_x': sensorOffsetX,
        'sensor_offset_y': sensorOffsetY,
        'crop_left': cropLeft,
        'crop_top': cropTop,
        'crop_width': cropWidth,
        'crop_height': cropHeight,
        'quarter_turns': quarterTurns,
        'rotation_deg': rotationDeg,
        'distortion_strength': distortionStrength,
        'output_color_space': outputColorSpace.wire,
      };

  factory PrintParams.fromJson(Map<String, dynamic> json) {
    final sSize = (json['sensor_size'] as num?)?.toDouble() ?? 1.0;
    final offX = (json['sensor_offset_x'] as num?)?.toDouble() ?? 0.0;
    final offY = (json['sensor_offset_y'] as num?)?.toDouble() ?? 0.0;
    double cL = (json['crop_left'] as num?)?.toDouble() ?? 0.0;
    double cT = (json['crop_top'] as num?)?.toDouble() ?? 0.0;
    double cW = (json['crop_width'] as num?)?.toDouble() ?? 1.0;
    double cH = (json['crop_height'] as num?)?.toDouble() ?? 1.0;
    if (json['crop_width'] == null && sSize < 0.999) {
      final s = sSize.clamp(0.1, 1.0);
      final cx = 0.5 + offX.clamp(-1.0, 1.0) * (1.0 - s) * 0.5;
      final cy = 0.5 + offY.clamp(-1.0, 1.0) * (1.0 - s) * 0.5;
      cL = (cx - s * 0.5).clamp(0.0, 1.0 - s);
      cT = (cy - s * 0.5).clamp(0.0, 1.0 - s);
      cW = s;
      cH = s;
    }
    int qTurns = (json['quarter_turns'] as num?)?.toInt() ?? 0;
    double rotDeg = (json['rotation_deg'] as num?)?.toDouble() ?? 0.0;
    if (json['quarter_turns'] == null && rotDeg.abs() > 45.001) {
      final extra = (rotDeg / 90.0).round();
      qTurns = ((extra % 4) + 4) % 4;
      rotDeg = (rotDeg - extra * 90.0).clamp(-45.0, 45.0);
    }
    return PrintParams(
      autoExposureMode: AutoExposureMode.fromWire(json['auto_exposure_mode'] as String?),
      exposureEv: (json['exposure_ev'] as num?)?.toDouble() ?? 0.0,
      dynamicRangeStops: (json['dynamic_range_stops'] as num?)?.toDouble() ?? 12.0,
      resolutionScale: (json['resolution_scale'] as num?)?.toDouble() ?? 1.0,
      sensorSize: sSize,
      sensorOffsetX: offX,
      sensorOffsetY: offY,
      cropLeft: cL,
      cropTop: cT,
      cropWidth: cW,
      cropHeight: cH,
      quarterTurns: ((qTurns % 4) + 4) % 4,
      rotationDeg: rotDeg.clamp(-45.0, 45.0),
      distortionStrength: (json['distortion_strength'] as num?)?.toDouble() ?? 1.0,
      outputColorSpace: OutputColorSpace.fromWire(json['output_color_space'] as String?),
    );
  }
}

class EditDocument {
  const EditDocument({
    this.schemaVersion = 1,
    required this.input,
    required this.layers,
    required this.print,
    this.imagingInitialized = false,
    this.spectralInit,
  });

  final int schemaVersion;
  final InputParams input;
  final List<LayerItem> layers;
  final PrintParams print;
  final bool imagingInitialized;
  final SpectralInitConfig? spectralInit;

  SpectralInitConfig get effectiveSpectralInit =>
      spectralInit ?? SpectralInitConfig.defaults();

  factory EditDocument.defaults({
    PixelBinningMode pixelBinning = PixelBinningMode.original,
  }) {
    final initCfg = SpectralInitConfig.defaults();
    return EditDocument(
      schemaVersion: 1,
      input: InputParams.defaults(pixelBinning: pixelBinning),
      layers: synthesizeLayersFromConfig(initCfg, collapsed: true),
      print: const PrintParams(),
      imagingInitialized: false,
      spectralInit: initCfg,
    );
  }

  static List<LayerItem> defaultFilmLayers({bool collapsed = true}) =>
      synthesizeLayersFromConfig(
        SpectralInitConfig.filmDefaults(),
        collapsed: collapsed,
      );

  static List<LayerItem> defaultNeutralLayers({bool collapsed = true}) => [
        LayerItem(
          id: 'layer_blue',
          name: 'Blue Chromogenic',
          collapsed: collapsed,
          chromogenic: ChromogenicLayer(
            sources: const [WavelengthSource(wavelengthNm: 442.0, toleranceNm: 104.0, softness: 0.32)],
            absorption: 0.500,
            inhibitionTolerance: 0.50,
            inhibitionSelf: 0.0,
            vDirEnabled: true,
            vDirStrength: kDefaultVDirStrength,
            vDirTolerance: kDefaultVDirTolerance,
            inhibitionAdjacent: 0.12,
            inhibitionCross: 0.12,
            curveA: Curve1D.linearExposureIdentity(),
            curveB: Curve1D.flatHueExposure(wavelengthToHueNorm(442.0)),
            curveAEnabled: false,
            curveBEnabled: false,
            curveBVersion: kCurveBVersionAbsoluteHue,
            outputSoftness: 0.04,
            gain: 1.00,
          ),
        ),
        LayerItem(
          id: 'layer_green',
          name: 'Green Chromogenic',
          collapsed: collapsed,
          chromogenic: ChromogenicLayer(
            sources: const [WavelengthSource(wavelengthNm: 536.0, toleranceNm: 86.0, softness: 0.34)],
            absorption: 0.514,
            inhibitionTolerance: 0.50,
            inhibitionSelf: 0.0,
            vDirEnabled: true,
            vDirStrength: kDefaultVDirStrength,
            vDirTolerance: kDefaultVDirTolerance,
            inhibitionAdjacent: 0.12,
            inhibitionCross: 0.0,
            curveA: Curve1D.linearExposureIdentity(),
            curveB: Curve1D.flatHueExposure(wavelengthToHueNorm(536.0)),
            curveAEnabled: false,
            curveBEnabled: false,
            curveBVersion: kCurveBVersionAbsoluteHue,
            outputSoftness: 0.04,
            gain: 1.00,
          ),
        ),
        LayerItem(
          id: 'layer_red',
          name: 'Red Chromogenic',
          collapsed: collapsed,
          chromogenic: ChromogenicLayer(
            sources: const [WavelengthSource(wavelengthNm: 620.0, toleranceNm: 158.0, softness: 0.36)],
            absorption: 0.583,
            inhibitionTolerance: 0.50,
            inhibitionSelf: 0.0,
            vDirEnabled: true,
            vDirStrength: kDefaultVDirStrength,
            vDirTolerance: kDefaultVDirTolerance,
            inhibitionAdjacent: 0.12,
            inhibitionCross: 0.12,
            curveA: Curve1D.linearExposureIdentity(),
            curveB: Curve1D.flatHueExposure(wavelengthToHueNorm(620.0)),
            curveAEnabled: false,
            curveBEnabled: false,
            curveBVersion: kCurveBVersionAbsoluteHue,
            outputSoftness: 0.04,
            gain: 1.00,
          ),
        ),
      ];

  EditDocument copyWith({
    InputParams? input,
    List<LayerItem>? layers,
    PrintParams? print,
    bool? imagingInitialized,
    SpectralInitConfig? spectralInit,
  }) =>
      EditDocument(
        schemaVersion: schemaVersion,
        input: input ?? this.input,
        layers: layers ?? List<LayerItem>.from(this.layers),
        print: print ?? this.print,
        imagingInitialized: imagingInitialized ?? this.imagingInitialized,
        spectralInit: spectralInit ?? this.spectralInit,
      );

  Map<String, dynamic> toJson() => {
        'schema_version': schemaVersion,
        'input': input.toJson(),
        'layers': layers.map((l) => l.toJson()).toList(),
        'print': print.toJson(),
        'imaging_initialized': imagingInitialized,
        if (spectralInit != null) 'spectral_init': spectralInit!.toJson(),
      };

  String toJsonString() => jsonEncode(toJson());

  factory EditDocument.fromJson(Map<String, dynamic> json) => EditDocument(
        schemaVersion: json['schema_version'] as int? ?? 1,
        input: json['input'] != null
            ? InputParams.fromJson(json['input'] as Map<String, dynamic>)
            : InputParams.defaults(),
        layers: (json['layers'] as List<dynamic>?)
                ?.map((e) => LayerItem.fromJson(e as Map<String, dynamic>))
                .toList() ??
            defaultFilmLayers(),
        print: json['print'] != null
            ? PrintParams.fromJson(json['print'] as Map<String, dynamic>)
            : const PrintParams(),
        imagingInitialized: json['imaging_initialized'] as bool? ?? true,
        spectralInit: json['spectral_init'] != null
            ? SpectralInitConfig.fromJson(json['spectral_init'] as Map<String, dynamic>)
            : null,
      );

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is EditDocument && toJsonString() == other.toJsonString();

  @override
  int get hashCode => toJsonString().hashCode;
}

enum FilmPresetKind {
  imaging,
  style;

  String get wire => name;

  static FilmPresetKind fromWire(String? v) =>
      v == 'style' ? FilmPresetKind.style : FilmPresetKind.imaging;
}

class FilmPreset {
  const FilmPreset({
    this.format = 'photon_meteor_preset',
    this.version = 1,
    required this.id,
    required this.name,
    required this.createdAtMs,
    required this.layers,
    this.presetKind = FilmPresetKind.imaging,
    this.spectralInitConfig,
    this.inputLumaCurve,
    this.dynamicRangeStops,
  });

  final String format;
  final int version;
  final String id;
  final String name;
  final int createdAtMs;
  final List<LayerItem> layers;
  final FilmPresetKind presetKind;
  final SpectralInitConfig? spectralInitConfig;
  final Curve1D? inputLumaCurve;
  final double? dynamicRangeStops;

  Map<String, dynamic> toJson() => {
        'format': format,
        'version': version,
        'id': id,
        'name': name,
        'created_at_ms': createdAtMs,
        'preset_kind': presetKind.wire,
        if (spectralInitConfig != null)
          'spectral_init_config': spectralInitConfig!.toJson(),
        if (inputLumaCurve != null) 'input_luma_curve': inputLumaCurve!.toJson(),
        if (dynamicRangeStops != null) 'dynamic_range_stops': dynamicRangeStops,
        'layers': layers.map((l) => l.toJson()).toList(),
      };

  String toPrettyJson() => const JsonEncoder.withIndent('  ').convert(toJson());

  factory FilmPreset.fromJson(Map<String, dynamic> json) {
    final rawCfg = json['spectral_init_config'];
    final parsedCfg = rawCfg is Map<String, dynamic>
        ? SpectralInitConfig.fromJson(rawCfg)
        : null;
    final rawCurve = json['input_luma_curve'];
    final parsedCurve = rawCurve is Map<String, dynamic>
        ? Curve1D.fromJson(rawCurve)
        : null;
    final rawDr = json['dynamic_range_stops'];
    final parsedDr =
        rawDr is num ? rawDr.toDouble().clamp(3.0, 32.0).toDouble() : null;
    final kind = json['preset_kind'] != null
        ? FilmPresetKind.fromWire(json['preset_kind'] as String?)
        : (parsedCfg != null ? FilmPresetKind.style : FilmPresetKind.imaging);
    return FilmPreset(
      format: json['format'] as String? ?? '',
      version: json['version'] as int? ?? 0,
      id: json['id'] as String? ?? 'preset',
      name: json['name'] as String? ?? 'Unnamed',
      createdAtMs: json['created_at_ms'] as int? ?? 0,
      layers: (json['layers'] as List<dynamic>? ?? const [])
          .map((e) => LayerItem.fromJson(e as Map<String, dynamic>))
          .toList(),
      presetKind: kind,
      spectralInitConfig: parsedCfg,
      inputLumaCurve: parsedCurve,
      dynamicRangeStops: parsedDr,
    );
  }
}

class EditHistoryController extends ChangeNotifier {
  EditHistoryController(EditDocument initial, {this.maxDepth = 100})
      : _stack = [initial],
        _cursor = 0,
        _previewDoc = initial;

  final int maxDepth;
  final List<EditDocument> _stack;
  int _cursor;
  EditDocument _previewDoc;
  bool _lastUpdateWasInteractive = false;

  EditDocument get document => _previewDoc;
  bool get canUndo => _cursor > 0;
  bool get canRedo => _cursor + 1 < _stack.length;
  int get historyLength => _stack.length;
  bool get isInteractivePreview => _lastUpdateWasInteractive;

  /// Updates live preview during continuous drag without creating an Undo entry.
  void updatePreviewOnly(EditDocument next) {
    _lastUpdateWasInteractive = true;
    _previewDoc = next;
    notifyListeners();
  }

  /// Replaces the active document with a full-quality virtual edit without creating an Undo entry.
  void replaceCurrentWithoutHistory(EditDocument next) {
    _lastUpdateWasInteractive = false;
    _previewDoc = next;
    notifyListeners();
  }

  /// Commits a finished interaction (slider release, curve confirm, button tap) as 1 Undo step.
  void commitSnapshot(EditDocument next) {
    _lastUpdateWasInteractive = false;
    if (_cursor + 1 < _stack.length) {
      _stack.removeRange(_cursor + 1, _stack.length);
    }
    _stack.add(next);
    if (_stack.length > maxDepth) {
      _stack.removeAt(0);
    }
    _cursor = _stack.length - 1;
    _previewDoc = _stack[_cursor];
    notifyListeners();
  }

  void undo() {
    if (!canUndo) return;
    _lastUpdateWasInteractive = false;
    _cursor -= 1;
    _previewDoc = _stack[_cursor];
    notifyListeners();
  }

  void redo() {
    if (!canRedo) return;
    _lastUpdateWasInteractive = false;
    _cursor += 1;
    _previewDoc = _stack[_cursor];
    notifyListeners();
  }
}

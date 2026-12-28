import 'dart:convert';
import 'dart:io';

import 'storage_service.dart';

class RawCameraCandidate {
  const RawCameraCandidate({
    required this.candidateId,
    required this.openCameraId,
    this.physicalCameraId,
    this.zoomRatioOverride,
    required this.focal35mm,
    required this.zoomRatio,
    required this.maxPixels,
    required this.supportsRaw,
    required this.isLogical,
    required this.isPhysicalSub,
    this.isHiddenId = false,
    this.isZoomFallback = false,
    required this.label,
    this.facing = 'back',
  });

  final String candidateId;
  final String openCameraId;
  final String? physicalCameraId;
  final double? zoomRatioOverride;
  final double focal35mm;
  final double zoomRatio;
  final int maxPixels;
  final bool supportsRaw;
  final bool isLogical;
  final bool isPhysicalSub;
  final bool isHiddenId;
  final bool isZoomFallback;
  final String label;
  final String facing;

  bool get isFront => facing == 'front';

  String get subtitle {
    final parts = <String>[];
    if (isFront) parts.add('前置');
    if (isZoomFallback) {
      parts.add('逻辑变焦 $openCameraId');
    } else if (isHiddenId) {
      parts.add('隐藏独立 $openCameraId');
    } else if (isPhysicalSub && physicalCameraId != null) {
      parts.add('逻辑 $openCameraId→物理 $physicalCameraId');
    } else if (isLogical) {
      parts.add('逻辑 $openCameraId');
    } else {
      parts.add('独立 $openCameraId');
    }
    if (zoomRatioOverride != null) {
      parts.add('${zoomRatioOverride!.toStringAsFixed(2)}x');
    }
    parts.add('${focal35mm.round()}mm');
    if (maxPixels >= 1000000) {
      parts.add('${(maxPixels / 1000000.0).toStringAsFixed(1)}MP');
    }
    parts.add(supportsRaw ? 'RAW' : 'JPG');
    return parts.join(' · ');
  }

  Map<String, dynamic> toMap() => {
        'candidateId': candidateId,
        'openCameraId': openCameraId,
        'physicalCameraId': physicalCameraId,
        'zoomRatioOverride': zoomRatioOverride,
        'focal35mm': focal35mm,
        'zoomRatio': zoomRatio,
        'maxPixels': maxPixels,
        'supportsRaw': supportsRaw,
        'isLogical': isLogical,
        'isPhysicalSub': isPhysicalSub,
        'isHiddenId': isHiddenId,
        'isZoomFallback': isZoomFallback,
        'label': label,
        'facing': facing,
      };

  factory RawCameraCandidate.fromMap(Map<dynamic, dynamic> m) => RawCameraCandidate(
        candidateId: m['candidateId']?.toString() ?? m['openCameraId']?.toString() ?? '0',
        openCameraId: m['openCameraId']?.toString() ?? '0',
        physicalCameraId: m['physicalCameraId']?.toString(),
        zoomRatioOverride: (m['zoomRatioOverride'] as num?)?.toDouble(),
        focal35mm: (m['focal35mm'] as num?)?.toDouble() ?? 24.0,
        zoomRatio: (m['zoomRatio'] as num?)?.toDouble() ?? 1.0,
        maxPixels: (m['maxPixels'] as num?)?.toInt() ?? 12000000,
        supportsRaw: m['supportsRaw'] as bool? ?? false,
        isLogical: m['isLogical'] as bool? ?? false,
        isPhysicalSub: m['isPhysicalSub'] as bool? ?? false,
        isHiddenId: m['isHiddenId'] as bool? ?? false,
        isZoomFallback: m['isZoomFallback'] as bool? ?? false,
        label: m['label']?.toString() ?? '1x',
        facing: m['facing']?.toString() == 'front' ? 'front' : 'back',
      );
}

class CustomLensSlot {
  const CustomLensSlot({
    required this.id,
    required this.label,
    required this.candidateId,
    required this.openCameraId,
    this.physicalCameraId,
    this.zoomRatioOverride,
    required this.focal35mm,
    required this.zoomRatio,
    required this.maxPixels,
    required this.supportsRaw,
    this.wbGainR = 1.0,
    this.wbGainB = 1.0,
    this.exposureBiasEv = 0.0,
    this.highlightsBias = 0.0,
    this.shadowsBias = 0.0,
    this.effectiveWhiteRatio = 1.0,
    this.readNoiseFloor = 0.0,
    this.oisSupported = true,
    this.halMaxExpMs = 0.0,
    this.facing = 'back',
    this.orientationFix = 'auto',
  });

  final String id;
  final String label;
  final String candidateId;
  final String openCameraId;
  final String? physicalCameraId;
  final double? zoomRatioOverride;
  final double focal35mm;
  final double zoomRatio;
  final int maxPixels;
  final bool supportsRaw;
  final double wbGainR;
  final double wbGainB;
  final double exposureBiasEv;
  final double highlightsBias;
  final double shadowsBias;
  final double effectiveWhiteRatio;
  final double readNoiseFloor;
  final bool oisSupported;
  final double halMaxExpMs;
  final String facing;
  /// Per-lens orientation override: 'auto' | 'flipV' | 'rotate180' | 'flipH'
  final String orientationFix;

  bool get isFront => facing == 'front';

  bool get hasCalibrationOverrides =>
      (wbGainR - 1.0).abs() > 0.005 ||
      (wbGainB - 1.0).abs() > 0.005 ||
      exposureBiasEv.abs() > 0.01 ||
      highlightsBias.abs() > 0.01 ||
      shadowsBias.abs() > 0.01;

  CustomLensSlot clearCalibration() => copyWith(
        wbGainR: 1.0,
        wbGainB: 1.0,
        exposureBiasEv: 0.0,
        highlightsBias: 0.0,
        shadowsBias: 0.0,
      );

  CustomLensSlot copyWith({
    String? id,
    String? label,
    String? candidateId,
    String? openCameraId,
    String? physicalCameraId,
    bool clearPhysicalCameraId = false,
    double? zoomRatioOverride,
    bool clearZoomRatioOverride = false,
    double? focal35mm,
    double? zoomRatio,
    int? maxPixels,
    bool? supportsRaw,
    double? wbGainR,
    double? wbGainB,
    double? exposureBiasEv,
    double? highlightsBias,
    double? shadowsBias,
    double? effectiveWhiteRatio,
    double? readNoiseFloor,
    bool? oisSupported,
    double? halMaxExpMs,
    String? facing,
    String? orientationFix,
  }) =>
      CustomLensSlot(
        id: id ?? this.id,
        label: label ?? this.label,
        candidateId: candidateId ?? this.candidateId,
        openCameraId: openCameraId ?? this.openCameraId,
        physicalCameraId:
            clearPhysicalCameraId ? null : (physicalCameraId ?? this.physicalCameraId),
        zoomRatioOverride:
            clearZoomRatioOverride ? null : (zoomRatioOverride ?? this.zoomRatioOverride),
        focal35mm: focal35mm ?? this.focal35mm,
        zoomRatio: zoomRatio ?? this.zoomRatio,
        maxPixels: maxPixels ?? this.maxPixels,
        supportsRaw: supportsRaw ?? this.supportsRaw,
        wbGainR: wbGainR ?? this.wbGainR,
        wbGainB: wbGainB ?? this.wbGainB,
        exposureBiasEv: exposureBiasEv ?? this.exposureBiasEv,
        highlightsBias: highlightsBias ?? this.highlightsBias,
        shadowsBias: shadowsBias ?? this.shadowsBias,
        effectiveWhiteRatio: effectiveWhiteRatio ?? this.effectiveWhiteRatio,
        readNoiseFloor: readNoiseFloor ?? this.readNoiseFloor,
        oisSupported: oisSupported ?? this.oisSupported,
        halMaxExpMs: halMaxExpMs ?? this.halMaxExpMs,
        facing: facing ?? this.facing,
        orientationFix: orientationFix ?? this.orientationFix,
      );

  CustomLensSlot bindCandidate(RawCameraCandidate cand) => CustomLensSlot(
        id: id,
        label: label,
        candidateId: cand.candidateId,
        openCameraId: cand.openCameraId,
        physicalCameraId: cand.physicalCameraId,
        zoomRatioOverride: cand.zoomRatioOverride,
        focal35mm: cand.focal35mm,
        zoomRatio: cand.zoomRatio,
        maxPixels: cand.maxPixels,
        supportsRaw: cand.supportsRaw,
        facing: cand.facing,
      );

  factory CustomLensSlot.fromCandidate(RawCameraCandidate cand, {String? id, String? label}) =>
      CustomLensSlot(
        id: id ?? 'slot_${DateTime.now().microsecondsSinceEpoch}',
        label: label ?? cand.label,
        candidateId: cand.candidateId,
        openCameraId: cand.openCameraId,
        physicalCameraId: cand.physicalCameraId,
        zoomRatioOverride: cand.zoomRatioOverride,
        focal35mm: cand.focal35mm,
        zoomRatio: cand.zoomRatio,
        maxPixels: cand.maxPixels,
        supportsRaw: cand.supportsRaw,
        facing: cand.facing,
      );

  Map<String, dynamic> toMap() => {
        'id': id,
        'label': label,
        'candidateId': candidateId,
        'openCameraId': openCameraId,
        'physicalCameraId': physicalCameraId,
        'zoomRatioOverride': zoomRatioOverride,
        'focal35mm': focal35mm,
        'zoomRatio': zoomRatio,
        'maxPixels': maxPixels,
        'supportsRaw': supportsRaw,
        'wbGainR': wbGainR,
        'wbGainB': wbGainB,
        'exposureBiasEv': exposureBiasEv,
        'highlightsBias': highlightsBias,
        'shadowsBias': shadowsBias,
        'effectiveWhiteRatio': effectiveWhiteRatio,
        'readNoiseFloor': readNoiseFloor,
        'oisSupported': oisSupported,
        'halMaxExpMs': halMaxExpMs,
        'facing': facing,
        'orientationFix': orientationFix,
      };

  factory CustomLensSlot.fromMap(Map<dynamic, dynamic> m) => CustomLensSlot(
        id: m['id']?.toString() ?? 'slot_0',
        label: m['label']?.toString() ?? '1x',
        candidateId: m['candidateId']?.toString() ?? m['openCameraId']?.toString() ?? '0',
        openCameraId: m['openCameraId']?.toString() ?? '0',
        physicalCameraId: m['physicalCameraId']?.toString(),
        zoomRatioOverride: (m['zoomRatioOverride'] as num?)?.toDouble(),
        focal35mm: (m['focal35mm'] as num?)?.toDouble() ?? 24.0,
        zoomRatio: (m['zoomRatio'] as num?)?.toDouble() ?? 1.0,
        maxPixels: (m['maxPixels'] as num?)?.toInt() ?? 12000000,
        supportsRaw: m['supportsRaw'] as bool? ?? false,
        wbGainR: ((m['wbGainR'] as num?)?.toDouble() ?? 1.0).clamp(0.75, 1.35),
        wbGainB: ((m['wbGainB'] as num?)?.toDouble() ?? 1.0).clamp(0.75, 1.35),
        exposureBiasEv: ((m['exposureBiasEv'] as num?)?.toDouble() ?? 0.0).clamp(-1.5, 1.5),
        highlightsBias: ((m['highlightsBias'] as num?)?.toDouble() ?? 0.0).clamp(-0.6, 0.7),
        shadowsBias: ((m['shadowsBias'] as num?)?.toDouble() ?? 0.0).clamp(-0.7, 0.6),
        effectiveWhiteRatio: ((m['effectiveWhiteRatio'] as num?)?.toDouble() ?? 1.0).clamp(0.85, 1.0),
        readNoiseFloor: ((m['readNoiseFloor'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 0.1),
        oisSupported: m['oisSupported'] as bool? ?? true,
        halMaxExpMs: ((m['halMaxExpMs'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 2000.0),
        facing: m['facing']?.toString() == 'front' ? 'front' : 'back',
        orientationFix: const {'auto', 'flipV', 'rotate180', 'flipH'}.contains(m['orientationFix']?.toString())
            ? m['orientationFix'].toString()
            : 'auto',
      );
}

class CameraLensCalibrationStore {
  CameraLensCalibrationStore._();
  static final CameraLensCalibrationStore instance = CameraLensCalibrationStore._();

  List<CustomLensSlot>? _cached;

  Future<File> _file() async {
    final folder = await StorageService.instance.appDataDir();
    return File('${folder.path}${Platform.pathSeparator}camera_lens_calibration.json');
  }

  Future<List<CustomLensSlot>?> load({File? overrideFile}) async {
    if (overrideFile == null && _cached != null) return _cached;
    try {
      final f = overrideFile ?? await _file();
      if (!f.existsSync()) return null;
      final decoded = jsonDecode(f.readAsStringSync());
      if (decoded is! List) return null;
      final list = decoded
          .whereType<Map<dynamic, dynamic>>()
          .map(CustomLensSlot.fromMap)
          .toList();
      if (list.isEmpty) return null;
      if (overrideFile == null) _cached = list;
      return list;
    } catch (_) {
      return null;
    }
  }

  Future<void> save(List<CustomLensSlot>? slots, {File? overrideFile}) async {
    if (overrideFile == null) {
      _cached = (slots == null || slots.isEmpty) ? null : List<CustomLensSlot>.from(slots);
    }
    try {
      final f = overrideFile ?? await _file();
      if (slots == null || slots.isEmpty) {
        if (f.existsSync()) f.deleteSync();
        return;
      }
      if (!f.parent.existsSync()) f.parent.createSync(recursive: true);
      final tmp = File('${f.path}.tmp');
      tmp.writeAsStringSync(jsonEncode(slots.map((e) => e.toMap()).toList()), flush: true);
      try {
        tmp.renameSync(f.path);
      } catch (_) {
        if (f.existsSync()) f.deleteSync();
        tmp.renameSync(f.path);
      }
    } catch (_) {}
  }

  Future<void> reset({File? overrideFile}) => save(null, overrideFile: overrideFile);
}

import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';

import 'camera_lens_calibration_store.dart';

class CameraLensInfo {
  const CameraLensInfo({
    required this.id,
    required this.label,
    required this.zoomRatio,
    required this.supportsRaw,
    this.facing = 'back',
  });

  final String id;
  final String label;
  final double zoomRatio;
  final bool supportsRaw;
  final String facing;

  bool get isFront => facing == 'front';

  factory CameraLensInfo.fromMap(Map<dynamic, dynamic> map) => CameraLensInfo(
        id: map['id']?.toString() ?? '0',
        label: map['label']?.toString() ?? '1x',
        zoomRatio: (map['zoomRatio'] as num?)?.toDouble() ?? 1.0,
        supportsRaw: map['supportsRaw'] as bool? ?? false,
        facing: map['facing']?.toString() == 'front' ? 'front' : 'back',
      );
}

class CameraSessionInfo {
  const CameraSessionInfo({
    this.sessionGeneration = 0,
    required this.textureId,
    required this.previewWidth,
    required this.previewHeight,
    required this.sensorOrientation,
    this.orientationFix = 'auto',
    this.deviceOrientation = 0,
    required this.activeLensId,
    this.activeLensFacing = 'back',
    required this.supportsRaw,
    this.hasFlash = false,
    this.flashSource = 'none',
    required this.minEvSteps,
    required this.maxEvSteps,
    required this.evStep,
    required this.minExposureNs,
    required this.maxExposureNs,
    this.minIso = 50,
    this.maxTotalIso = 6400,
    this.hwMaxAnalogIso,
    required this.lenses,
  });

  final int sessionGeneration;
  final int textureId;
  final int previewWidth;
  final int previewHeight;
  final int sensorOrientation;
  final String orientationFix;
  final int deviceOrientation;
  final String activeLensId;
  final String activeLensFacing;
  final bool supportsRaw;
  final bool hasFlash;
  final String flashSource;

  bool get isFront => activeLensFacing == 'front';
  final int minEvSteps;
  final int maxEvSteps;
  final double evStep;
  final int minExposureNs;
  final int maxExposureNs;
  final int minIso;
  final int maxTotalIso;
  final int? hwMaxAnalogIso;
  final List<CameraLensInfo> lenses;

  factory CameraSessionInfo.fromMap(Map<dynamic, dynamic> map) {
    final rawLenses = (map['lenses'] as List<dynamic>? ?? const <dynamic>[])
        .whereType<Map<dynamic, dynamic>>()
        .map(CameraLensInfo.fromMap)
        .toList();
    return CameraSessionInfo(
      sessionGeneration: (map['sessionGeneration'] as num?)?.toInt() ?? 0,
      textureId: (map['textureId'] as num?)?.toInt() ?? -1,
      previewWidth: (map['previewWidth'] as num?)?.toInt() ?? 1080,
      previewHeight: (map['previewHeight'] as num?)?.toInt() ?? 1440,
      sensorOrientation: (map['sensorOrientation'] as num?)?.toInt() ?? 90,
      orientationFix: const {'auto', 'flipV', 'rotate180', 'flipH'}.contains(map['orientationFix']?.toString())
          ? map['orientationFix'].toString()
          : 'auto',
      deviceOrientation: (map['deviceOrientation'] as num?)?.toInt() ?? 0,
      activeLensId: map['activeLensId']?.toString() ?? '0',
      activeLensFacing: map['activeLensFacing']?.toString() == 'front' ? 'front' : 'back',
      supportsRaw: map['supportsRaw'] as bool? ?? false,
      hasFlash: map['hasFlash'] as bool? ?? false,
      flashSource: map['flashSource']?.toString() ??
          ((map['hasFlash'] as bool? ?? false) ? 'native' : 'none'),
      minEvSteps: (map['minEvSteps'] as num?)?.toInt() ?? -12,
      maxEvSteps: (map['maxEvSteps'] as num?)?.toInt() ?? 12,
      evStep: (map['evStep'] as num?)?.toDouble() ?? (1.0 / 3.0),
      minExposureNs: (map['minExposureNs'] as num?)?.toInt() ?? 100000,
      maxExposureNs: (map['maxExposureNs'] as num?)?.toInt() ?? 1000000000,
      minIso: (map['minIso'] as num?)?.toInt() ?? 50,
      maxTotalIso: (map['maxTotalIso'] as num?)?.toInt() ?? 6400,
      hwMaxAnalogIso: (map['hwMaxAnalogIso'] as num?)?.toInt(),
      lenses: rawLenses,
    );
  }
}

class CameraCaptureResult {
  const CameraCaptureResult({
    required this.uri,
    required this.readablePath,
    required this.displayName,
    required this.isRaw,
    this.isJpegHdrToRaw = false,
    required this.width,
    required this.height,
    this.deviceOrientation = 0,
    this.previewAvgLinY,
    this.previewRgba,
    this.previewFrameWidth = 0,
    this.previewFrameHeight = 0,
    this.hdrFramePaths = const [],
    this.hdrFrameExposureProducts = const [],
    this.hdrDynamicWhiteLevels = const [],
    this.hdrNoiseProfiles = const [],
    this.hdrOisShiftsPx = const [],
    this.hdrRollingShutterSkewNs = const [],
    this.hdrExtendStops = 0,
    this.capturedAtMs,
  });

  final String uri;
  final String readablePath;
  final String displayName;
  final bool isRaw;
  final bool isJpegHdrToRaw;
  final int width;
  final int height;
  final int deviceOrientation;
  final double? previewAvgLinY;
  final Uint8List? previewRgba;
  final int previewFrameWidth;
  final int previewFrameHeight;
  final List<String> hdrFramePaths;
  final List<double> hdrFrameExposureProducts;
  final List<int?> hdrDynamicWhiteLevels;
  final List<List<List<double>>?> hdrNoiseProfiles;
  final List<List<double>?> hdrOisShiftsPx;
  final List<int?> hdrRollingShutterSkewNs;
  final int hdrExtendStops;
  final int? capturedAtMs;

  factory CameraCaptureResult.fromMap(Map<dynamic, dynamic> map) => CameraCaptureResult(
        uri: map['uri']?.toString() ?? '',
        readablePath: map['readablePath']?.toString() ?? '',
        displayName: map['displayName']?.toString() ?? '',
        isRaw: map['isRaw'] as bool? ?? false,
        isJpegHdrToRaw: map['isJpegHdrToRaw'] as bool? ?? false,
        width: (map['width'] as num?)?.toInt() ?? 0,
        height: (map['height'] as num?)?.toInt() ?? 0,
        deviceOrientation: (map['deviceOrientation'] as num?)?.toInt() ?? 0,
        previewAvgLinY: (map['previewAvgLinY'] as num?)?.toDouble(),
        previewRgba: map['previewRgba'] as Uint8List?,
        previewFrameWidth: (map['previewFrameWidth'] as num?)?.toInt() ?? 0,
        previewFrameHeight: (map['previewFrameHeight'] as num?)?.toInt() ?? 0,
        hdrFramePaths: (map['hdrFramePaths'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .where((e) => e.isNotEmpty)
                .toList() ??
            const [],
        hdrFrameExposureProducts: (map['hdrFrameExposureProducts'] as List<dynamic>?)
                ?.whereType<num>()
                .map((e) => e.toDouble())
                .toList() ??
            const [],
        hdrDynamicWhiteLevels: (map['hdrDynamicWhiteLevels'] as List<dynamic>?)
                ?.map((e) => (e as num?)?.toInt())
                .toList() ??
            const [],
        hdrNoiseProfiles: (map['hdrNoiseProfiles'] as List<dynamic>?)
                ?.map((frameNp) {
                  if (frameNp is! List<dynamic>) return null;
                  return frameNp
                      .whereType<List<dynamic>>()
                      .where((p) => p.length >= 2 && p[0] is num && p[1] is num)
                      .map((p) => [(p[0] as num).toDouble(), (p[1] as num).toDouble()])
                      .toList();
                })
                .toList() ??
            const [],
        hdrOisShiftsPx: (map['hdrOisShiftsPx'] as List<dynamic>?)
                ?.map((shift) {
                  if (shift is List<dynamic> && shift.length >= 2 && shift[0] is num && shift[1] is num) {
                    return [(shift[0] as num).toDouble(), (shift[1] as num).toDouble()];
                  }
                  return null;
                })
                .toList() ??
            const [],
        hdrRollingShutterSkewNs: (map['hdrRollingShutterSkewNs'] as List<dynamic>?)
                ?.map((e) => (e as num?)?.toInt())
                .toList() ??
            const [],
        hdrExtendStops: (map['hdrExtendStops'] as num?)?.toInt() ?? 0,
        capturedAtMs: (map['capturedAtMs'] as num?)?.toInt(),
      );
}

class CameraSubpreviewRawFrame {
  const CameraSubpreviewRawFrame({
    required this.width,
    required this.height,
    required this.rgba,
    this.previewAvgLinY,
    this.exposureNs,
  });

  final int width;
  final int height;
  final Uint8List rgba;
  final double? previewAvgLinY;
  final int? exposureNs;
}

enum CameraFlashState {
  off('off'),
  preparing('preparing'),
  ready('ready');

  const CameraFlashState(this.wire);
  final String wire;

  static CameraFlashState fromWire(String? w) => values.firstWhere(
        (e) => e.wire == w,
        orElse: () => CameraFlashState.off,
      );
}

class CameraBridge {
  CameraBridge._() {
    _channel.setMethodCallHandler(_handleNativeCall);
  }

  static final CameraBridge instance = CameraBridge._();
  static const MethodChannel _channel = MethodChannel('com.photonmeteor/camera');

  /// Test-only hook allowing unit tests on desktop hosts to exercise Android MethodChannel calls.
  bool? debugIsAndroidOverride;
  bool get _isAndroid => debugIsAndroidOverride ?? Platform.isAndroid;

  VoidCallback? onAfAeUnlocked;
  VoidCallback? onCaptureExposed;
  VoidCallback? onVolumeShutterRelease;
  ValueChanged<int>? onOrientationChanged;
  void Function(double gx, double gy, double gz)? onGravityChanged;
  ValueChanged<int>? onPreviewFirstFrame;
  void Function(int exposureNs, int iso)? onExposureTelemetry;
  void Function(int exposureNs, int iso, String meterStatus, double meterDeltaEv)? onExposureMeterTelemetry;
  ValueChanged<CameraFlashState>? onFlashStateChanged;

  Future<dynamic> _handleNativeCall(MethodCall call) async {
    if (call.method == 'onAfAeUnlocked') {
      onAfAeUnlocked?.call();
    } else if (call.method == 'onCaptureExposed') {
      onCaptureExposed?.call();
    } else if (call.method == 'onVolumeShutterRelease') {
      onVolumeShutterRelease?.call();
    } else if (call.method == 'onOrientationChanged') {
      final args = call.arguments as Map<dynamic, dynamic>?;
      final deg = (args?['degrees'] as num?)?.toInt() ?? 0;
      onOrientationChanged?.call(deg);
    } else if (call.method == 'onGravityChanged') {
      final args = call.arguments as Map<dynamic, dynamic>?;
      final gx = (args?['gx'] as num?)?.toDouble() ?? 0.0;
      final gy = (args?['gy'] as num?)?.toDouble() ?? 0.0;
      final gz = (args?['gz'] as num?)?.toDouble() ?? 0.0;
      onGravityChanged?.call(gx, gy, gz);
    } else if (call.method == 'onPreviewFirstFrame') {
      final args = call.arguments as Map<dynamic, dynamic>?;
      final gen = (args?['generation'] as num?)?.toInt() ?? 0;
      onPreviewFirstFrame?.call(gen);
    } else if (call.method == 'onExposureTelemetry') {
      final args = call.arguments as Map<dynamic, dynamic>?;
      final expNs = (args?['exposureNs'] as num?)?.toInt() ?? 0;
      final iso = (args?['iso'] as num?)?.toInt() ?? 0;
      final meterStatus = args?['meterStatus']?.toString() ?? 'ok';
      final meterDeltaEv = (args?['meterDeltaEv'] as num?)?.toDouble() ?? 0.0;
      if (expNs > 0) {
        onExposureTelemetry?.call(expNs, iso);
        onExposureMeterTelemetry?.call(expNs, iso, meterStatus, meterDeltaEv);
      }
    } else if (call.method == 'onFlashStateChanged') {
      final args = call.arguments as Map<dynamic, dynamic>?;
      final st = CameraFlashState.fromWire(args?['state']?.toString());
      onFlashStateChanged?.call(st);
    }
    return null;
  }

  Future<bool> requestPermissions({bool includeLocation = false}) async {
    if (!Platform.isAndroid) return false;
    try {
      final ok = await _channel.invokeMethod<bool>('requestPermissions', {
        'includeLocation': includeLocation,
      });
      return ok ?? false;
    } catch (_) {
      return false;
    }
  }

  Future<CameraSessionInfo> openCamera({String? lensId}) async {
    final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('openCamera', {
      if (lensId != null) 'lensId': lensId,
    });
    if (raw == null) {
      throw StateError('Camera open returned null');
    }
    return CameraSessionInfo.fromMap(raw);
  }

  Future<CameraSessionInfo> switchLens(String lensId) async {
    final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('switchLens', {
      'lensId': lensId,
    });
    if (raw == null) {
      throw StateError('Switch lens returned null');
    }
    return CameraSessionInfo.fromMap(raw);
  }

  Future<void> setVolumeShutterEnabled(bool enabled) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setVolumeShutterEnabled', {'enabled': enabled});
    } catch (_) {}
  }

  Future<void> closeCamera({int? expectedGeneration}) async {
    if (!Platform.isAndroid) return;
    try {
      if (expectedGeneration != null && expectedGeneration > 0) {
        await _channel.invokeMethod('closeCamera', {
          'expectedGeneration': expectedGeneration,
        });
      } else {
        await _channel.invokeMethod('closeCamera');
      }
    } catch (_) {}
  }

  Future<void> setExposureCompensation(int steps) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setExposureCompensation', {'steps': steps});
    } catch (_) {}
  }

  Future<void> setManualShutter(int? exposureNs) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setManualShutter', {'exposureNs': exposureNs});
    } catch (_) {}
  }

  Future<void> setManualIso(int? iso) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setManualIso', {'iso': iso});
    } catch (_) {}
  }

  Future<void> tapFocusMeter(double nx, double ny) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('tapFocusMeter', {
        'nx': nx.clamp(0.0, 1.0),
        'ny': ny.clamp(0.0, 1.0),
      });
    } catch (_) {}
  }

  Future<void> longPressLockAfAe(double nx, double ny) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('longPressLockAfAe', {
        'nx': nx.clamp(0.0, 1.0),
        'ny': ny.clamp(0.0, 1.0),
      });
    } catch (_) {}
  }

  Future<void> setSplitAeRegion(double nx, double ny, {bool dragging = false}) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setSplitAeRegion', {
        'nx': nx.clamp(0.0, 1.0),
        'ny': ny.clamp(0.0, 1.0),
        'dragging': dragging,
      });
    } catch (_) {}
  }

  Future<void> setSplitAfRegion(double nx, double ny) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setSplitAfRegion', {
        'nx': nx.clamp(0.0, 1.0),
        'ny': ny.clamp(0.0, 1.0),
      });
    } catch (_) {}
  }


  Future<bool> startFlashPrepare({
    double? afNx,
    double? afNy,
    double? aeNx,
    double? aeNy,
    bool triggerAf = true,
  }) async {
    if (!_isAndroid) return false;
    try {
      final ok = await _channel.invokeMethod<bool>('startFlashPrepare', {
        if (afNx != null) 'afNx': afNx.clamp(0.0, 1.0),
        if (afNy != null) 'afNy': afNy.clamp(0.0, 1.0),
        if (aeNx != null) 'aeNx': aeNx.clamp(0.0, 1.0),
        if (aeNy != null) 'aeNy': aeNy.clamp(0.0, 1.0),
        'triggerAf': triggerAf,
      });
      return ok ?? false;
    } catch (_) {
      return false;
    }
  }

  Future<void> cancelFlashMode() async {
    if (!_isAndroid) return;
    try {
      await _channel.invokeMethod('cancelFlashMode');
    } catch (_) {}
  }

  Future<bool> canWriteSystemSettings() async {
    if (!_isAndroid) return true;
    try {
      final ok = await _channel.invokeMethod<bool>('canWriteSystemSettings');
      return ok ?? false;
    } catch (_) {
      return false;
    }
  }

  Future<bool> requestWriteSystemSettingsPermission() async {
    if (!_isAndroid) return true;
    try {
      final ok = await _channel.invokeMethod<bool>('requestWriteSystemSettingsPermission');
      return ok ?? false;
    } catch (_) {
      return false;
    }
  }

  Future<void> setScreenFillLightBrightness({
    double? level,
    bool restore = false,
  }) async {
    if (!_isAndroid) return;
    try {
      await _channel.invokeMethod('setScreenFillLightBrightness', {
        'restore': restore,
        if (level != null) 'level': level.clamp(0.0, 1.0),
      });
    } catch (_) {}
  }

  Future<void> unlockAfAe() async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('unlockAfAe');
    } catch (_) {}
  }

  Future<CameraCaptureResult> capturePhoto({
    bool includeGps = true,
    bool hdrEnabled = true,
    int hdrExtendStops = 6,
  }) async {
    final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('capturePhoto', {
      'includeGps': includeGps,
      'hdrEnabled': hdrEnabled,
      'hdrExtendStops': hdrExtendStops.clamp(1, 10),
    });
    if (raw == null) {
      throw StateError('Capture returned null');
    }
    return CameraCaptureResult.fromMap(raw);
  }

  Future<bool> syncMergedDngToMediaStore({
    required String uri,
    required String srcPath,
    int? captureTimestampMs,
  }) async {
    if (!_isAndroid || uri.isEmpty || srcPath.isEmpty) return false;
    try {
      final ok = await _channel.invokeMethod<bool>('syncMergedDngToMediaStore', {
        'uri': uri,
        'localPath': srcPath,
        if (captureTimestampMs != null && captureTimestampMs > 0)
          'captureTimestampMs': captureTimestampMs,
      });
      return ok ?? false;
    } catch (_) {
      return false;
    }
  }

  /// Round 149: Commit a newly synthesized `.pmdng` (from a non-RAW JPEG HDR burst)
  /// to `Documents/PMCamera/` via MediaStore and return its `content://` URI.
  Future<String> commitMergedPmdngToMediaStore({
    required String srcPath,
    required String displayName,
    int? captureTimestampMs,
  }) async {
    if (!_isAndroid || srcPath.isEmpty || displayName.isEmpty) return '';
    try {
      final uri = await _channel.invokeMethod<String>('commitMergedPmdngToMediaStore', {
        'localPath': srcPath,
        'fileName': displayName,
        if (captureTimestampMs != null && captureTimestampMs > 0)
          'captureTimestampMs': captureTimestampMs,
      });
      return uri ?? '';
    } catch (_) {
      return '';
    }
  }

  /// Round 151: Commit the cached 0EV fallback `.jpg` to `Pictures/PMCamera/` via MediaStore
  /// ONLY when multi-frame JPEG HDR -> `.pmdng` synthesis fails.
  Future<String> commitFallbackJpegToMediaStore({
    required String srcPath,
    required String displayName,
    int? captureTimestampMs,
  }) async {
    if (!_isAndroid || srcPath.isEmpty || displayName.isEmpty) return '';
    try {
      final uri = await _channel.invokeMethod<String>('commitFallbackJpegToMediaStore', {
        'localPath': srcPath,
        'fileName': displayName,
        if (captureTimestampMs != null && captureTimestampMs > 0)
          'captureTimestampMs': captureTimestampMs,
      });
      return uri ?? '';
    } catch (_) {
      return '';
    }
  }

  Future<CameraSubpreviewRawFrame?> grabSubpreviewFrame() async {
    if (!Platform.isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('grabSubpreviewFrame');
      if (raw == null) return null;
      final w = (raw['width'] as num?)?.toInt() ?? 0;
      final h = (raw['height'] as num?)?.toInt() ?? 0;
      final bytes = raw['rgba'] as Uint8List?;
      if (w <= 0 || h <= 0 || bytes == null || bytes.length < w * h * 4) return null;
      return CameraSubpreviewRawFrame(
        width: w,
        height: h,
        rgba: bytes,
        previewAvgLinY: (raw['previewAvgLinY'] as num?)?.toDouble(),
        exposureNs: (raw['exposureNs'] as num?)?.toInt(),
      );
    } catch (_) {
      return null;
    }
  }

  Future<List<RawCameraCandidate>> listAllCameraCandidates() async {
    if (!_isAndroid) return const [];
    try {
      final raw = await _channel.invokeMethod<List<dynamic>>('listAllCameraCandidates');
      if (raw == null) return const [];
      return raw
          .whereType<Map<dynamic, dynamic>>()
          .map(RawCameraCandidate.fromMap)
          .toList();
    } catch (_) {
      return const [];
    }
  }

  /// Last error string returned by [testOpenCandidate] for Stage 1/2 diagnostics (Round 201).
  String? lastTestOpenError;

  Future<CameraSessionInfo?> testOpenCandidate(CustomLensSlot slot) async {
    lastTestOpenError = null;
    if (!_isAndroid) {
      lastTestOpenError = 'Non-Android host';
      return null;
    }
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>(
        'testOpenCandidate',
        slot.toMap(),
      );
      if (raw == null) {
        lastTestOpenError = 'null response';
        return null;
      }
      if (raw['ok'] != true) {
        lastTestOpenError = raw['error']?.toString() ?? 'ok=false';
        return null;
      }
      final info = CameraSessionInfo.fromMap(raw);
      if (info.textureId < 0) {
        lastTestOpenError = 'invalid textureId=${info.textureId}';
        return null;
      }
      return info;
    } catch (e) {
      lastTestOpenError = e.toString();
      return null;
    }
  }

  Future<void> setCustomLenses(List<CustomLensSlot>? slots) async {
    if (!_isAndroid) return;
    try {
      await _channel.invokeMethod('setCustomLenses', {
        'slots': slots?.map((s) => s.toMap()).toList(),
      });
    } catch (_) {}
  }

  Future<void> setSubpreviewFps(int fps, {int? targetShortSide}) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod('setSubpreviewFps', {
        'fps': fps.clamp(5, 15),
        if (targetShortSide != null) 'targetShortSide': targetShortSide,
      });
    } catch (_) {}
  }

  Future<void> setAntibandingMode(String mode) async {
    if (!_isAndroid) return;
    try {
      await _channel.invokeMethod('setAntibandingMode', {'mode': mode});
    } catch (_) {}
  }

  Future<Map<String, dynamic>?> probeHdrBurstCapture({int hdrExtendStops = 6}) async {
    if (!_isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('probeHdrBurstCapture', {
        'hdrExtendStops': hdrExtendStops.clamp(1, 10),
      });
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (_) {
      return null;
    }
  }

  Future<Map<String, dynamic>?> runCameraDiagnostics({
    String? slotLabel,
    bool skipSave = false,
  }) async {
    if (!Platform.isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('runCameraDiagnostics', {
        if (slotLabel != null) 'slotLabel': slotLabel,
        'skipSave': skipSave,
      });
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    }
  }

  Future<Map<String, dynamic>?> calibrateCurrentLens() async {
    if (!Platform.isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('calibrateCurrentLens');
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    }
  }

  Future<Map<String, dynamic>?> getCameraEnvironmentReport() async {
    if (!_isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('getCameraEnvironmentReport');
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'error': e.toString()};
    }
  }

  Future<Map<String, dynamic>?> probeActivePreviewHealth() async {
    if (!_isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('probeActivePreviewHealth');
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'opened': false, 'blackScreen': true, 'error': e.toString()};
    }
  }

  Future<Map<String, dynamic>?> probeAndCalibrateActiveLens({
    String? slotLabel,
    bool testManualShutter = true,
  }) async {
    if (!_isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>(
        'probeAndCalibrateActiveLens',
        {
          if (slotLabel != null) 'slotLabel': slotLabel,
          'testManualShutter': testManualShutter,
        },
      );
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'ok': false, 'opened': false, 'error': e.toString()};
    }
  }

  Future<Map<String, dynamic>?> saveDiagnosticsReport({
    required String report,
    String? fileName,
  }) async {
    if (!_isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('saveDiagnosticsReport', {
        'report': report,
        if (fileName != null) 'fileName': fileName,
      });
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    }
  }

  Future<Map<String, dynamic>?> saveDebugBundleZip({
    required List<String> filePaths,
    required String reportText,
    required String diagJson,
    String? fileName,
  }) async {
    if (!Platform.isAndroid) return null;
    try {
      final raw = await _channel.invokeMethod<Map<dynamic, dynamic>>('saveDebugBundleZip', {
        'filePaths': filePaths,
        'reportText': reportText,
        'diagJson': diagJson,
        if (fileName != null) 'fileName': fileName,
      });
      if (raw == null) return null;
      return raw.map((k, v) => MapEntry(k.toString(), v));
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    }
  }
}

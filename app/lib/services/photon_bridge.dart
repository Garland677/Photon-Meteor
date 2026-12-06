import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:ffi/ffi.dart';

import '../models/edit_document.dart';

typedef _PhotonStringNoArgNative = Pointer<Utf8> Function();
typedef _PhotonStringNoArgDart = Pointer<Utf8> Function();

typedef _PhotonStringOneArgNative = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _PhotonStringOneArgDart = Pointer<Utf8> Function(Pointer<Utf8>);

typedef _PhotonOpenPhotoNative = Pointer<Utf8> Function(Pointer<Utf8>, Uint32);
typedef _PhotonOpenPhotoDart = Pointer<Utf8> Function(Pointer<Utf8>, int);

typedef _PhotonFreeStringNative = Void Function(Pointer<Utf8>);
typedef _PhotonFreeStringDart = void Function(Pointer<Utf8>);

typedef _PhotonFreeBytesNative = Void Function(Pointer<Uint8>, Size);
typedef _PhotonFreeBytesDart = void Function(Pointer<Uint8>, int);

typedef _PhotonRenderPreviewNative = Pointer<Uint8> Function(
    Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonRenderPreviewDart = Pointer<Uint8> Function(
    Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);

typedef _PhotonRenderViewportNative = Pointer<Uint8> Function(Pointer<Utf8>, Float, Float, Float,
    Float, Uint32, Int32, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonRenderViewportDart = Pointer<Uint8> Function(Pointer<Utf8>, double, double, double,
    double, int, int, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);

typedef _PhotonRenderViewportQualityNative = Pointer<Uint8> Function(
    Pointer<Utf8>,
    Float,
    Float,
    Float,
    Float,
    Uint32,
    Int32,
    Int32,
    Uint32,
    Uint32,
    Pointer<Uint32>,
    Pointer<Uint32>,
    Pointer<Size>);
typedef _PhotonRenderViewportQualityDart = Pointer<Uint8> Function(
    Pointer<Utf8>,
    double,
    double,
    double,
    double,
    int,
    int,
    int,
    int,
    int,
    Pointer<Uint32>,
    Pointer<Uint32>,
    Pointer<Size>);

typedef _PhotonRenderOrigNative = Pointer<Uint8> Function(
    Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonRenderOrigDart = Pointer<Uint8> Function(
    Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);

typedef _PhotonRenderOrigOrientedNative = Pointer<Uint8> Function(
    Int32, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonRenderOrigOrientedDart = Pointer<Uint8> Function(
    int, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);

typedef _PhotonRenderLayerIncidentNative = Pointer<Uint8> Function(
    Pointer<Utf8>, Uint32, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonRenderLayerIncidentDart = Pointer<Uint8> Function(
    Pointer<Utf8>, int, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);

typedef _PhotonSampleEyedropperNative = Float Function(Float, Float);
typedef _PhotonSampleEyedropperDart = double Function(double, double);

typedef _PhotonSampleEyedropperOrientedNative = Float Function(Float, Float, Int32);
typedef _PhotonSampleEyedropperOrientedDart = double Function(double, double, int);

typedef _PhotonExportNative = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _PhotonExportDart = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);

typedef _PhotonThumbNative = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Uint32, Pointer<Utf8>);
typedef _PhotonThumbDart = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, int, Pointer<Utf8>);

class RgbaFrame {
  const RgbaFrame({required this.width, required this.height, required this.bytes});
  final int width;
  final int height;
  final Uint8List bytes;
}

class OpenedPhotoInfo {
  const OpenedPhotoInfo({
    required this.ok,
    required this.width,
    required this.height,
    required this.origWidth,
    required this.origHeight,
    required this.isRaw,
    required this.hasDistortion,
    this.distortionSource,
    this.cameraMake,
    this.cameraModel,
    this.detectedColorSpace,
    this.error,
  });

  final bool ok;
  final int width;
  final int height;
  final int origWidth;
  final int origHeight;
  final bool isRaw;
  final bool hasDistortion;
  final String? distortionSource;
  final String? cameraMake;
  final String? cameraModel;
  final OutputColorSpace? detectedColorSpace;
  final String? error;

  factory OpenedPhotoInfo.fromJson(Map<String, dynamic> json) {
    final csRaw = json['detected_color_space'] as String?;
    return OpenedPhotoInfo(
      ok: json['ok'] as bool? ?? false,
      width: json['width'] as int? ?? 0,
      height: json['height'] as int? ?? 0,
      origWidth: json['orig_width'] as int? ?? 0,
      origHeight: json['orig_height'] as int? ?? 0,
      isRaw: json['is_raw'] as bool? ?? false,
      hasDistortion: json['has_distortion'] as bool? ?? false,
      distortionSource: json['distortion_source'] as String?,
      cameraMake: json['camera_make'] as String?,
      cameraModel: json['camera_model'] as String?,
      detectedColorSpace: csRaw != null ? OutputColorSpace.fromWire(csRaw) : null,
      error: json['error'] as String?,
    );
  }
}

class PhotonBridge {
  PhotonBridge._();
  static final PhotonBridge instance = PhotonBridge._();

  /// Top-level-backed helpers safe to call inside `Isolate.run` without
  /// capturing Flutter `State` / `BuildContext` references.
  static Future<RgbaFrame?> renderOriginalInIsolate(int quarterTurns) =>
      PhotonWorker.instance.renderOriginalRgba(quarterTurns: quarterTurns);

  static Future<RgbaFrame?> renderPreviewInIsolate(String docJson) =>
      PhotonWorker.instance.renderPreviewRgba(docJson);

  static Future<RgbaFrame?> renderLayerIncidentInIsolate(String docJson, int targetLayerIdx) =>
      PhotonWorker.instance.renderLayerIncidentRgba(docJson, targetLayerIdx);

  DynamicLibrary? _lib;
  _PhotonStringNoArgDart? _engineVersionFn;
  _PhotonStringNoArgDart? _probeGpuFn;
  _PhotonStringNoArgDart? _defaultDocFn;
  _PhotonStringOneArgDart? _validatePresetFn;
  _PhotonStringOneArgDart? _inspectImageFn;
  _PhotonOpenPhotoDart? _openPhotoFn;
  _PhotonRenderPreviewDart? _renderPreviewFn;
  _PhotonRenderViewportDart? _renderViewportFn;
  _PhotonRenderViewportQualityDart? _renderViewportQualityFn;
  _PhotonRenderViewportQualityDart? _renderBypassViewportQualityFn;
  _PhotonRenderOrigDart? _renderOriginalFn;
  _PhotonRenderOrigOrientedDart? _renderOriginalOrientedFn;
  _PhotonRenderLayerIncidentDart? _renderLayerIncidentFn;
  _PhotonSampleEyedropperDart? _sampleEyedropperFn;
  _PhotonSampleEyedropperOrientedDart? _sampleEyedropperOrientedFn;
  _PhotonSampleEyedropperOrientedDart? _sampleLayerIncidentEyedropperFn;
  _PhotonExportDart? _exportPhotoFn;
  _PhotonThumbDart? _renderThumbFn;
  _PhotonFreeStringDart? _freeStringFn;
  _PhotonFreeBytesDart? _freeBytesFn;

  bool _initialized = false;
  String? _loadError;

  void _ensureLoaded() {
    if (_initialized) return;
    _initialized = true;
    try {
      if (Platform.isAndroid) {
        _lib = DynamicLibrary.open('libphoton_ffi.so');
      } else if (Platform.isWindows) {
        _lib = DynamicLibrary.open('photon_ffi.dll');
      } else {
        _loadError = 'Unsupported platform: ${Platform.operatingSystem}';
        return;
      }

      _engineVersionFn = _lib!
          .lookup<NativeFunction<_PhotonStringNoArgNative>>('photon_engine_version')
          .asFunction();
      _probeGpuFn = _lib!
          .lookup<NativeFunction<_PhotonStringNoArgNative>>('photon_probe_gpu')
          .asFunction();
      _defaultDocFn = _lib!
          .lookup<NativeFunction<_PhotonStringNoArgNative>>('photon_default_document_json')
          .asFunction();
      _validatePresetFn = _lib!
          .lookup<NativeFunction<_PhotonStringOneArgNative>>('photon_validate_preset_json')
          .asFunction();
      try {
        _inspectImageFn = _lib!
            .lookup<NativeFunction<_PhotonStringOneArgNative>>('photon_inspect_image_json')
            .asFunction();
      } catch (_) {}
      _openPhotoFn = _lib!
          .lookup<NativeFunction<_PhotonOpenPhotoNative>>('photon_open_photo_json')
          .asFunction();
      _renderPreviewFn = _lib!
          .lookup<NativeFunction<_PhotonRenderPreviewNative>>('photon_render_preview_rgba')
          .asFunction();
      _renderViewportFn = _lib!
          .lookup<NativeFunction<_PhotonRenderViewportNative>>('photon_render_viewport_rgba')
          .asFunction();
      try {
        _renderViewportQualityFn = _lib!
            .lookup<NativeFunction<_PhotonRenderViewportQualityNative>>(
                'photon_render_viewport_quality_rgba')
            .asFunction();
      } catch (_) {}
      try {
        _renderBypassViewportQualityFn = _lib!
            .lookup<NativeFunction<_PhotonRenderViewportQualityNative>>(
                'photon_render_bypass_viewport_quality_rgba')
            .asFunction();
      } catch (_) {}
      _renderOriginalFn = _lib!
          .lookup<NativeFunction<_PhotonRenderOrigNative>>('photon_render_original_rgba')
          .asFunction();
      _renderOriginalOrientedFn = _lib!
          .lookup<NativeFunction<_PhotonRenderOrigOrientedNative>>(
              'photon_render_original_oriented_rgba')
          .asFunction();
      _renderLayerIncidentFn = _lib!
          .lookup<NativeFunction<_PhotonRenderLayerIncidentNative>>(
              'photon_render_layer_incident_rgba')
          .asFunction();
      _sampleEyedropperFn = _lib!
          .lookup<NativeFunction<_PhotonSampleEyedropperNative>>('photon_sample_eyedropper_nm')
          .asFunction();
      _sampleEyedropperOrientedFn = _lib!
          .lookup<NativeFunction<_PhotonSampleEyedropperOrientedNative>>(
              'photon_sample_eyedropper_oriented_nm')
          .asFunction();
      _sampleLayerIncidentEyedropperFn = _lib!
          .lookup<NativeFunction<_PhotonSampleEyedropperOrientedNative>>(
              'photon_sample_layer_incident_eyedropper_nm')
          .asFunction();
      _exportPhotoFn = _lib!
          .lookup<NativeFunction<_PhotonExportNative>>('photon_export_photo_json')
          .asFunction();
      _renderThumbFn = _lib!
          .lookup<NativeFunction<_PhotonThumbNative>>('photon_render_thumbnail_png')
          .asFunction();
      _freeStringFn = _lib!
          .lookup<NativeFunction<_PhotonFreeStringNative>>('photon_free_string')
          .asFunction();
      _freeBytesFn = _lib!
          .lookup<NativeFunction<_PhotonFreeBytesNative>>('photon_free_bytes')
          .asFunction();
    } catch (e) {
      _loadError = e.toString();
    }
  }

  String _takeCString(Pointer<Utf8> ptr) {
    if (ptr == nullptr) return '';
    try {
      return ptr.toDartString();
    } finally {
      _freeStringFn?.call(ptr);
    }
  }

  String engineVersion() {
    _ensureLoaded();
    final fn = _engineVersionFn;
    if (fn == null) return 'Fallback (${_loadError ?? "not loaded"})';
    return _takeCString(fn());
  }

  String probeGpu() {
    _ensureLoaded();
    final fn = _probeGpuFn;
    if (fn == null) return 'Unavailable (${_loadError ?? "not loaded"})';
    return _takeCString(fn());
  }

  String? defaultDocumentJson() {
    _ensureLoaded();
    final fn = _defaultDocFn;
    if (fn == null) return null;
    return _takeCString(fn());
  }

  String validatePresetJson(String json) {
    _ensureLoaded();
    final fn = _validatePresetFn;
    if (fn == null) return json;
    final ptr = json.toNativeUtf8();
    try {
      return _takeCString(fn(ptr));
    } finally {
      calloc.free(ptr);
    }
  }

  Map<String, dynamic> inspectImage(String path) {
    _ensureLoaded();
    final fn = _inspectImageFn;
    if (fn == null) return {'error': _loadError ?? 'native library unavailable'};
    final ptr = path.toNativeUtf8();
    try {
      final res = _takeCString(fn(ptr));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'error': e.toString()};
    } finally {
      calloc.free(ptr);
    }
  }

  OpenedPhotoInfo openPhoto(String path, {int maxPreviewEdge = 1280}) {
    _ensureLoaded();
    final fn = _openPhotoFn;
    if (fn == null) {
      return OpenedPhotoInfo(
        ok: false,
        width: 0,
        height: 0,
        origWidth: 0,
        origHeight: 0,
        isRaw: false,
        hasDistortion: false,
        error: _loadError ?? 'native library unavailable',
      );
    }
    final pathPtr = path.toNativeUtf8();
    try {
      final resJson = _takeCString(fn(pathPtr, maxPreviewEdge));
      return OpenedPhotoInfo.fromJson(jsonDecode(resJson) as Map<String, dynamic>);
    } catch (e) {
      return OpenedPhotoInfo(
        ok: false,
        width: 0,
        height: 0,
        origWidth: 0,
        origHeight: 0,
        isRaw: false,
        hasDistortion: false,
        error: e.toString(),
      );
    } finally {
      calloc.free(pathPtr);
    }
  }

  RgbaFrame? renderPreviewRgba(String docJson) {
    _ensureLoaded();
    final fn = _renderPreviewFn;
    if (fn == null) return null;

    final docPtr = docJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final bytesPtr = fn(docPtr, outW, outH, outLen);
      if (bytesPtr == nullptr) return null;
      final len = outLen.value;
      try {
        final copy = Uint8List.fromList(bytesPtr.asTypedList(len));
        return RgbaFrame(width: outW.value, height: outH.value, bytes: copy);
      } finally {
        _freeBytesFn?.call(bytesPtr, len);
      }
    } finally {
      calloc.free(docPtr);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? renderViewportRgba({
    required String docJson,
    required double roiLeft,
    required double roiTop,
    required double roiW,
    required double roiH,
    required int viewportShortPx,
    required bool isZoomed,
    int qualityLevel = 2,
    int maxWorkPx = 1500000,
    int fullDecodeEdge = 0,
  }) {
    _ensureLoaded();
    final qFn = _renderViewportQualityFn;
    final fn = _renderViewportFn;
    if (qFn == null && fn == null) return renderPreviewRgba(docJson);

    final docPtr = docJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final bytesPtr = qFn != null
          ? qFn(
              docPtr,
              roiLeft,
              roiTop,
              roiW,
              roiH,
              viewportShortPx.clamp(0, 4096),
              isZoomed ? 1 : 0,
              qualityLevel.clamp(0, 2),
              maxWorkPx.clamp(80000, 3600000),
              fullDecodeEdge < 0 ? 0 : fullDecodeEdge,
              outW,
              outH,
              outLen,
            )
          : fn!(
              docPtr,
              roiLeft,
              roiTop,
              roiW,
              roiH,
              viewportShortPx.clamp(0, 4096),
              isZoomed ? 1 : 0,
              outW,
              outH,
              outLen,
            );
      if (bytesPtr == nullptr) return null;
      final len = outLen.value;
      try {
        final copy = Uint8List.fromList(bytesPtr.asTypedList(len));
        return RgbaFrame(width: outW.value, height: outH.value, bytes: copy);
      } finally {
        _freeBytesFn?.call(bytesPtr, len);
      }
    } finally {
      calloc.free(docPtr);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? renderBypassViewportRgba({
    required String docJson,
    required double roiLeft,
    required double roiTop,
    required double roiW,
    required double roiH,
    required int viewportShortPx,
    required bool isZoomed,
    int qualityLevel = 2,
    int maxWorkPx = 1500000,
    int fullDecodeEdge = 0,
  }) {
    _ensureLoaded();
    final bFn = _renderBypassViewportQualityFn;
    if (bFn == null) return renderOriginalRgba(quarterTurns: 0);

    final docPtr = docJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final bytesPtr = bFn(
        docPtr,
        roiLeft,
        roiTop,
        roiW,
        roiH,
        viewportShortPx.clamp(0, 4096),
        isZoomed ? 1 : 0,
        qualityLevel.clamp(0, 2),
        maxWorkPx.clamp(80000, 3600000),
        fullDecodeEdge < 0 ? 0 : fullDecodeEdge,
        outW,
        outH,
        outLen,
      );
      if (bytesPtr == nullptr) return null;
      final len = outLen.value;
      try {
        final copy = Uint8List.fromList(bytesPtr.asTypedList(len));
        return RgbaFrame(width: outW.value, height: outH.value, bytes: copy);
      } finally {
        _freeBytesFn?.call(bytesPtr, len);
      }
    } finally {
      calloc.free(docPtr);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? renderOriginalRgba({int quarterTurns = 0}) {
    _ensureLoaded();
    final orientedFn = _renderOriginalOrientedFn;
    final fn = _renderOriginalFn;
    if (orientedFn == null && fn == null) return null;
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final bytesPtr = orientedFn != null
          ? orientedFn(quarterTurns, outW, outH, outLen)
          : fn!(outW, outH, outLen);
      if (bytesPtr == nullptr) return null;
      final len = outLen.value;
      try {
        final copy = Uint8List.fromList(bytesPtr.asTypedList(len));
        return RgbaFrame(width: outW.value, height: outH.value, bytes: copy);
      } finally {
        _freeBytesFn?.call(bytesPtr, len);
      }
    } finally {
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  double sampleEyedropperNm(double normX, double normY, {int quarterTurns = 0}) {
    _ensureLoaded();
    final orientedFn = _sampleEyedropperOrientedFn;
    if (orientedFn != null) return orientedFn(normX, normY, quarterTurns);
    final fn = _sampleEyedropperFn;
    if (fn == null) return 545.0;
    return fn(normX, normY);
  }

  RgbaFrame? renderLayerIncidentRgba(String docJson, int targetLayerIdx) {
    _ensureLoaded();
    final fn = _renderLayerIncidentFn;
    if (fn == null) return null;

    final docPtr = docJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final bytesPtr = fn(docPtr, targetLayerIdx, outW, outH, outLen);
      if (bytesPtr == nullptr) return null;
      final len = outLen.value;
      try {
        final copy = Uint8List.fromList(bytesPtr.asTypedList(len));
        return RgbaFrame(width: outW.value, height: outH.value, bytes: copy);
      } finally {
        _freeBytesFn?.call(bytesPtr, len);
      }
    } finally {
      calloc.free(docPtr);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  double sampleLayerIncidentEyedropperNm(double normX, double normY, {int quarterTurns = 0}) {
    _ensureLoaded();
    final fn = _sampleLayerIncidentEyedropperFn;
    if (fn != null) return fn(normX, normY, quarterTurns);
    return sampleEyedropperNm(normX, normY, quarterTurns: quarterTurns);
  }

  Map<String, dynamic> exportPhoto({
    required String srcPath,
    required String docJson,
    required String exportOptionsJson,
    required String outPath,
  }) {
    _ensureLoaded();
    final fn = _exportPhotoFn;
    if (fn == null) {
      return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    }
    final srcPtr = srcPath.toNativeUtf8();
    final docPtr = docJson.toNativeUtf8();
    final optPtr = exportOptionsJson.toNativeUtf8();
    final outPtr = outPath.toNativeUtf8();
    try {
      final res = _takeCString(fn(srcPtr, docPtr, optPtr, outPtr));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(srcPtr);
      calloc.free(docPtr);
      calloc.free(optPtr);
      calloc.free(outPtr);
    }
  }

  Map<String, dynamic> renderThumbnailPng({
    required String srcPath,
    required String docJson,
    required int maxEdge,
    required String outPngPath,
  }) {
    _ensureLoaded();
    final fn = _renderThumbFn;
    if (fn == null) {
      return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    }
    final srcPtr = srcPath.toNativeUtf8();
    final docPtr = docJson.toNativeUtf8();
    final outPtr = outPngPath.toNativeUtf8();
    try {
      final res = _takeCString(fn(srcPtr, docPtr, maxEdge, outPtr));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(srcPtr);
      calloc.free(docPtr);
      calloc.free(outPtr);
    }
  }
}

/// Persistent single-thread GPU worker Isolate.
/// Eliminates per-frame Isolate spawn latency and guarantees all wgpu / FFI calls execute
/// serially on a single OS thread across preview, ROI zoom, thumbnails, and export.
class PhotonWorker {
  PhotonWorker._();
  static final PhotonWorker instance = PhotonWorker._();

  SendPort? _workerPort;
  Future<SendPort>? _starting;
  int _nextId = 1;
  final Map<int, Completer<Object?>> _inflight = {};
  ReceivePort? _rxPort;

  Future<SendPort> _ensureStarted() {
    final existing = _workerPort;
    if (existing != null) return Future.value(existing);
    final inflightStart = _starting;
    if (inflightStart != null) return inflightStart;

    final startCompleter = Completer<SendPort>();
    _starting = startCompleter.future;

    final rx = ReceivePort();
    _rxPort = rx;
    rx.listen((msg) {
      if (msg is SendPort) {
        _workerPort = msg;
        if (!startCompleter.isCompleted) startCompleter.complete(msg);
        return;
      }
      if (msg is Map<Object?, Object?>) {
        final id = msg['id'] as int?;
        if (id == null) return;
        final c = _inflight.remove(id);
        if (c == null) return;
        if (msg.containsKey('error')) {
          c.completeError(StateError(msg['error'].toString()));
        } else {
          c.complete(msg['result']);
        }
      }
    });

    Isolate.spawn(_photonWorkerEntry, rx.sendPort, debugName: 'photon_gpu_worker');
    return startCompleter.future;
  }

  Future<T> _call<T>(String op, Map<String, Object?> args) async {
    final port = await _ensureStarted();
    final id = _nextId++;
    final completer = Completer<Object?>();
    _inflight[id] = completer;
    port.send({'id': id, 'op': op, 'args': args});
    final raw = await completer.future;
    return raw as T;
  }

  RgbaFrame? _unpackFrame(Object? raw) {
    if (raw is! Map<Object?, Object?>) return null;
    final w = raw['w'] as int? ?? 0;
    final h = raw['h'] as int? ?? 0;
    final xfer = raw['bytes'] as TransferableTypedData?;
    if (w <= 0 || h <= 0 || xfer == null) return null;
    return RgbaFrame(width: w, height: h, bytes: xfer.materialize().asUint8List());
  }

  Future<Map<String, dynamic>> inspectImage(String path) async {
    final res = await _call<Map<Object?, Object?>>('inspect', {'path': path});
    return Map<String, dynamic>.from(res);
  }

  Future<OpenedPhotoInfo> openPhoto(String path, {int maxPreviewEdge = 1280}) async {
    final raw = await _call<Map<Object?, Object?>>('open', {
      'path': path,
      'maxPreviewEdge': maxPreviewEdge,
    });
    final csRaw = raw['detected_color_space'] as String?;
    return OpenedPhotoInfo(
      ok: raw['ok'] as bool? ?? false,
      width: raw['width'] as int? ?? 0,
      height: raw['height'] as int? ?? 0,
      origWidth: raw['orig_width'] as int? ?? 0,
      origHeight: raw['orig_height'] as int? ?? 0,
      isRaw: raw['is_raw'] as bool? ?? false,
      hasDistortion: raw['has_distortion'] as bool? ?? false,
      distortionSource: raw['distortion_source'] as String?,
      cameraMake: raw['camera_make'] as String?,
      cameraModel: raw['camera_model'] as String?,
      detectedColorSpace: csRaw != null ? OutputColorSpace.fromWire(csRaw) : null,
      error: raw['error'] as String?,
    );
  }

  Future<RgbaFrame?> renderPreviewRgba(String docJson) async =>
      _unpackFrame(await _call<Object?>('render_preview', {'docJson': docJson}));

  Future<RgbaFrame?> renderViewportRgba({
    required String docJson,
    required double roiLeft,
    required double roiTop,
    required double roiW,
    required double roiH,
    required int viewportShortPx,
    required bool isZoomed,
    int qualityLevel = 2,
    int maxWorkPx = 1500000,
    int fullDecodeEdge = 0,
  }) async =>
      _unpackFrame(await _call<Object?>('render_viewport', {
        'docJson': docJson,
        'roiLeft': roiLeft,
        'roiTop': roiTop,
        'roiW': roiW,
        'roiH': roiH,
        'viewportShortPx': viewportShortPx,
        'isZoomed': isZoomed,
        'qualityLevel': qualityLevel,
        'maxWorkPx': maxWorkPx,
        'fullDecodeEdge': fullDecodeEdge,
      }));

  Future<RgbaFrame?> renderBypassViewportRgba({
    required String docJson,
    required double roiLeft,
    required double roiTop,
    required double roiW,
    required double roiH,
    required int viewportShortPx,
    required bool isZoomed,
    int qualityLevel = 2,
    int maxWorkPx = 1500000,
    int fullDecodeEdge = 0,
  }) async =>
      _unpackFrame(await _call<Object?>('render_bypass_viewport', {
        'docJson': docJson,
        'roiLeft': roiLeft,
        'roiTop': roiTop,
        'roiW': roiW,
        'roiH': roiH,
        'viewportShortPx': viewportShortPx,
        'isZoomed': isZoomed,
        'qualityLevel': qualityLevel,
        'maxWorkPx': maxWorkPx,
        'fullDecodeEdge': fullDecodeEdge,
      }));

  Future<RgbaFrame?> renderOriginalRgba({int quarterTurns = 0}) async =>
      _unpackFrame(await _call<Object?>('render_original', {'quarterTurns': quarterTurns}));

  Future<RgbaFrame?> renderLayerIncidentRgba(String docJson, int targetLayerIdx) async =>
      _unpackFrame(await _call<Object?>('render_incident', {
        'docJson': docJson,
        'targetLayerIdx': targetLayerIdx,
      }));

  Future<Map<String, dynamic>> renderThumbnailPng({
    required String srcPath,
    required String docJson,
    required int maxEdge,
    required String outPngPath,
  }) async {
    final res = await _call<Map<Object?, Object?>>('render_thumb', {
      'srcPath': srcPath,
      'docJson': docJson,
      'maxEdge': maxEdge,
      'outPngPath': outPngPath,
    });
    return Map<String, dynamic>.from(res);
  }

  Future<Map<String, dynamic>> exportPhoto({
    required String srcPath,
    required String docJson,
    required String exportOptionsJson,
    required String outPath,
  }) async {
    final res = await _call<Map<Object?, Object?>>('export', {
      'srcPath': srcPath,
      'docJson': docJson,
      'exportOptionsJson': exportOptionsJson,
      'outPath': outPath,
    });
    return Map<String, dynamic>.from(res);
  }

  void debugUnused() {
    _rxPort;
  }
}

void _photonWorkerEntry(SendPort mainPort) {
  final rx = ReceivePort();
  mainPort.send(rx.sendPort);

  Map<String, Object?> packFrame(RgbaFrame? frame) {
    if (frame == null || frame.width <= 0 || frame.height <= 0) {
      return {'w': 0, 'h': 0};
    }
    return {
      'w': frame.width,
      'h': frame.height,
      'bytes': TransferableTypedData.fromList([frame.bytes]),
    };
  }

  rx.listen((msg) {
    if (msg is! Map<Object?, Object?>) return;
    final id = msg['id'] as int?;
    final op = msg['op'] as String?;
    final args = msg['args'] as Map<Object?, Object?>? ?? const {};
    if (id == null || op == null) return;
    try {
      Object? result;
      switch (op) {
        case 'inspect':
          result = PhotonBridge.instance.inspectImage(args['path'] as String);
          break;
        case 'open':
          final info = PhotonBridge.instance.openPhoto(
            args['path'] as String,
            maxPreviewEdge: args['maxPreviewEdge'] as int? ?? 1280,
          );
          result = {
            'ok': info.ok,
            'width': info.width,
            'height': info.height,
            'orig_width': info.origWidth,
            'orig_height': info.origHeight,
            'is_raw': info.isRaw,
            'has_distortion': info.hasDistortion,
            'distortion_source': info.distortionSource,
            'camera_make': info.cameraMake,
            'camera_model': info.cameraModel,
            'detected_color_space': info.detectedColorSpace?.wire,
            'error': info.error,
          };
          break;
        case 'render_preview':
          result = packFrame(
            PhotonBridge.instance.renderPreviewRgba(args['docJson'] as String),
          );
          break;
        case 'render_viewport':
          result = packFrame(
            PhotonBridge.instance.renderViewportRgba(
              docJson: args['docJson'] as String,
              roiLeft: (args['roiLeft'] as num).toDouble(),
              roiTop: (args['roiTop'] as num).toDouble(),
              roiW: (args['roiW'] as num).toDouble(),
              roiH: (args['roiH'] as num).toDouble(),
              viewportShortPx: args['viewportShortPx'] as int,
              isZoomed: args['isZoomed'] as bool,
              qualityLevel: args['qualityLevel'] as int? ?? 2,
              maxWorkPx: args['maxWorkPx'] as int? ?? 1500000,
              fullDecodeEdge: args['fullDecodeEdge'] as int? ?? 0,
            ),
          );
          break;
        case 'render_bypass_viewport':
          result = packFrame(
            PhotonBridge.instance.renderBypassViewportRgba(
              docJson: args['docJson'] as String,
              roiLeft: (args['roiLeft'] as num).toDouble(),
              roiTop: (args['roiTop'] as num).toDouble(),
              roiW: (args['roiW'] as num).toDouble(),
              roiH: (args['roiH'] as num).toDouble(),
              viewportShortPx: args['viewportShortPx'] as int,
              isZoomed: args['isZoomed'] as bool,
              qualityLevel: args['qualityLevel'] as int? ?? 2,
              maxWorkPx: args['maxWorkPx'] as int? ?? 1500000,
              fullDecodeEdge: args['fullDecodeEdge'] as int? ?? 0,
            ),
          );
          break;
        case 'render_original':
          result = packFrame(
            PhotonBridge.instance.renderOriginalRgba(
              quarterTurns: args['quarterTurns'] as int? ?? 0,
            ),
          );
          break;
        case 'render_incident':
          result = packFrame(
            PhotonBridge.instance.renderLayerIncidentRgba(
              args['docJson'] as String,
              args['targetLayerIdx'] as int,
            ),
          );
          break;
        case 'render_thumb':
          result = PhotonBridge.instance.renderThumbnailPng(
            srcPath: args['srcPath'] as String,
            docJson: args['docJson'] as String,
            maxEdge: args['maxEdge'] as int,
            outPngPath: args['outPngPath'] as String,
          );
          break;
        case 'export':
          result = PhotonBridge.instance.exportPhoto(
            srcPath: args['srcPath'] as String,
            docJson: args['docJson'] as String,
            exportOptionsJson: args['exportOptionsJson'] as String,
            outPath: args['outPath'] as String,
          );
          break;
      }
      mainPort.send({'id': id, 'result': result});
    } catch (e) {
      mainPort.send({'id': id, 'error': e.toString()});
    }
  });
}

class ViewportRenderSpec {
  const ViewportRenderSpec({
    required this.viewportShortPx,
    required this.roiLeft,
    required this.roiTop,
    required this.roiW,
    required this.roiH,
    required this.isZoomed,
    this.qualityLevel = 2,
    this.maxWorkPx = 1500000,
    this.fullDecodeEdge = 0,
  });

  final int viewportShortPx;
  final double roiLeft;
  final double roiTop;
  final double roiW;
  final double roiH;
  final bool isZoomed;
  final int qualityLevel;
  final int maxWorkPx;
  final int fullDecodeEdge;

  ViewportRenderSpec copyWith({
    int? viewportShortPx,
    double? roiLeft,
    double? roiTop,
    double? roiW,
    double? roiH,
    bool? isZoomed,
    int? qualityLevel,
    int? maxWorkPx,
    int? fullDecodeEdge,
  }) =>
      ViewportRenderSpec(
        viewportShortPx: viewportShortPx ?? this.viewportShortPx,
        roiLeft: roiLeft ?? this.roiLeft,
        roiTop: roiTop ?? this.roiTop,
        roiW: roiW ?? this.roiW,
        roiH: roiH ?? this.roiH,
        isZoomed: isZoomed ?? this.isZoomed,
        qualityLevel: qualityLevel ?? this.qualityLevel,
        maxWorkPx: maxWorkPx ?? this.maxWorkPx,
        fullDecodeEdge: fullDecodeEdge ?? this.fullDecodeEdge,
      );

  ui.Rect? get roiRectOrNull => isZoomed ? ui.Rect.fromLTWH(roiLeft, roiTop, roiW, roiH) : null;
}

class _PendingRenderJob {
  const _PendingRenderJob({
    required this.docJson,
    required this.showOriginal,
    this.viewport,
    this.onFrameReady,
  });

  final String docJson;
  final bool showOriginal;
  final ViewportRenderSpec? viewport;
  final void Function(ui.Image image, ui.Rect? roiRect)? onFrameReady;
}

/// Streaming frame scheduler: delivers EVERY completed frame immediately while continuously
/// coalescing queued unstarted edits, so dragging sliders updates the preview in real time.
class RenderScheduler {
  bool _rendering = false;
  bool _disposed = false;
  _PendingRenderJob? _pending;

  void dispose() {
    _disposed = true;
    _pending = null;
  }

  void enqueueRender({
    required String docJson,
    ViewportRenderSpec? viewport,
    required void Function(ui.Image image, ui.Rect? roiRect) onFrameReady,
    Future<RgbaFrame?> Function(String docJson, bool showOriginal, ViewportRenderSpec? viewport)?
        customRenderer,
  }) {
    scheduleRender(
      docJson: docJson,
      viewport: viewport,
      onFrameReady: onFrameReady,
      customRenderer: customRenderer,
    );
  }

  Future<ui.Image?> scheduleRender({
    required String docJson,
    bool showOriginal = false,
    ViewportRenderSpec? viewport,
    void Function(ui.Image image, ui.Rect? roiRect)? onFrameReady,
    Future<RgbaFrame?> Function(String docJson, bool showOriginal, ViewportRenderSpec? viewport)?
        customRenderer,
  }) async {
    if (_disposed) return null;
    _pending = _PendingRenderJob(
      docJson: docJson,
      showOriginal: showOriginal,
      viewport: viewport,
      onFrameReady: onFrameReady,
    );
    if (_rendering) return null;

    _rendering = true;
    ui.Image? lastImage;
    try {
      while (_pending != null && !_disposed) {
        final job = _pending!;
        _pending = null;

        final RgbaFrame? frame;
        if (customRenderer != null) {
          frame = await customRenderer(job.docJson, job.showOriginal, job.viewport);
        } else if (job.showOriginal) {
          frame = await PhotonWorker.instance.renderOriginalRgba(quarterTurns: 0);
        } else if (job.viewport != null) {
          final vp = job.viewport!;
          frame = await PhotonWorker.instance.renderViewportRgba(
            docJson: job.docJson,
            roiLeft: vp.roiLeft,
            roiTop: vp.roiTop,
            roiW: vp.roiW,
            roiH: vp.roiH,
            viewportShortPx: vp.viewportShortPx,
            isZoomed: vp.isZoomed,
            qualityLevel: vp.qualityLevel,
            maxWorkPx: vp.maxWorkPx,
            fullDecodeEdge: vp.fullDecodeEdge,
          );
        } else {
          frame = await PhotonWorker.instance.renderPreviewRgba(job.docJson);
        }

        if (_disposed) break;
        if (frame != null && frame.width > 0 && frame.height > 0) {
          final completer = Completer<ui.Image>();
          ui.decodeImageFromPixels(
            frame.bytes,
            frame.width,
            frame.height,
            ui.PixelFormat.rgba8888,
            completer.complete,
          );
          final img = await completer.future;
          if (_disposed) {
            img.dispose();
            break;
          }
          if (job.onFrameReady != null) {
            job.onFrameReady!(img, job.viewport?.roiRectOrNull);
            lastImage = null; // Ownership transferred to callback consumer
          } else {
            lastImage?.dispose();
            lastImage = img;
          }
        }
      }
    } finally {
      _rendering = false;
    }
    return lastImage;
  }
}

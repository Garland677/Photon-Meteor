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

typedef _PhotonMeasureSpotMeterEvNative = Float Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Float,
  Float,
  Float,
);
typedef _PhotonMeasureSpotMeterEvDart = double Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  double,
  double,
  double,
);

typedef _PhotonMeasureOrigBrightnessEvNative = Float Function(Pointer<Utf8>);
typedef _PhotonMeasureOrigBrightnessEvDart = double Function(Pointer<Utf8>);

typedef _PhotonOpenPhotoNative = Pointer<Utf8> Function(Pointer<Utf8>, Uint32);
typedef _PhotonOpenPhotoDart = Pointer<Utf8> Function(Pointer<Utf8>, int);

typedef _PhotonFreeStringNative = Void Function(Pointer<Utf8>);
typedef _PhotonFreeStringDart = void Function(Pointer<Utf8>);

typedef _PhotonFreeBytesNative = Void Function(Pointer<Uint8>, Size);
typedef _PhotonFreeBytesDart = void Function(Pointer<Uint8>, int);

typedef _PhotonSetBgThrottleNative = Void Function(Bool);
typedef _PhotonSetBgThrottleDart = void Function(bool);

typedef _PhotonDoubleExposureOpenNative = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Uint32, Int32, Int32);
typedef _PhotonDoubleExposureOpenDart = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, int, int, int);
typedef _PhotonDoubleExposureCloseNative = Void Function();
typedef _PhotonDoubleExposureCloseDart = void Function();
typedef _PhotonDoubleExposureMergeNative = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _PhotonDoubleExposureMergeDart = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _PhotonReOpenNative = Pointer<Utf8> Function(Pointer<Utf8>, Uint32);
typedef _PhotonReOpenDart = Pointer<Utf8> Function(Pointer<Utf8>, int);
typedef _PhotonReUpdateCurveNative = Int32 Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _PhotonReUpdateCurveDart = int Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _PhotonReRenderPlateCurveNative = Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonReRenderPlateCurveDart = Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonReRenderGroupFilterNative = Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonReRenderGroupFilterDart = Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonReRenderGroupIsolatedNative = Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, Uint8, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonReRenderGroupIsolatedDart = Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, int, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonReExportNative = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _PhotonReExportDart = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>);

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

typedef _PhotonRenderCameraSubNative = Pointer<Uint8> Function(
    Pointer<Uint8>, Uint32, Uint32, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);
typedef _PhotonRenderCameraSubDart = Pointer<Uint8> Function(
    Pointer<Uint8>, int, int, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>);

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
typedef _PhotonRenderLayerIncidentViewportNative = Pointer<Uint8> Function(
    Pointer<Utf8>,
    Uint32,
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
typedef _PhotonRenderLayerIncidentViewportDart = Pointer<Uint8> Function(
    Pointer<Utf8>,
    int,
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

typedef _PhotonSliderVizNative = Pointer<Utf8> Function(Pointer<Utf8>, Uint32);
typedef _PhotonSliderVizDart = Pointer<Utf8> Function(Pointer<Utf8>, int);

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

typedef _PhotonMergeHdrDngBurstNative = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Float);
typedef _PhotonMergeHdrDngBurstDart = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, double);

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
    this.exposureTimeSec,
    this.fNumber,
    this.iso,
    this.focalLengthMm,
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
  final double? exposureTimeSec;
  final double? fNumber;
  final int? iso;
  final double? focalLengthMm;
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
      exposureTimeSec: (json['exposure_time_s'] as num?)?.toDouble(),
      fNumber: (json['f_number'] as num?)?.toDouble(),
      iso: (json['iso'] as num?)?.toInt(),
      focalLengthMm: (json['focal_length_mm'] as num?)?.toDouble(),
      error: json['error'] as String?,
    );
  }
}

class LayerSliderViz {
  const LayerSliderViz({
    this.absorption,
    this.strayTolerance,
    this.strayPermeability,
    this.inhibitionTolerance,
    this.inhibitionSelf,
    this.inhibitionAdjacent,
    this.inhibitionCross,
    this.vDirStrength,
    this.vDirTolerance,
    this.textureActivationY,
    this.gain,
    this.reflection,
  });

  final List<ui.Color>? absorption;
  final List<ui.Color>? strayTolerance;
  final List<ui.Color>? strayPermeability;
  final List<ui.Color>? inhibitionTolerance;
  final List<ui.Color>? inhibitionSelf;
  final List<ui.Color>? inhibitionAdjacent;
  final List<ui.Color>? inhibitionCross;
  final List<ui.Color>? vDirStrength;
  final List<ui.Color>? vDirTolerance;
  final List<ui.Color>? textureActivationY;
  final List<ui.Color>? gain;
  final List<ui.Color>? reflection;

  static List<ui.Color>? _parseStops(Object? raw) {
    if (raw is! List) return null;
    if (raw.length < 2) return null;
    final out = <ui.Color>[];
    for (final item in raw) {
      if (item is List && item.length >= 3) {
        final r = (item[0] as num).toInt().clamp(0, 255);
        final g = (item[1] as num).toInt().clamp(0, 255);
        final b = (item[2] as num).toInt().clamp(0, 255);
        out.add(ui.Color.fromARGB(255, r, g, b));
      }
    }
    return out.length >= 2 ? out : null;
  }

  factory LayerSliderViz.fromJson(Map<String, dynamic> json) {
    return LayerSliderViz(
      absorption: _parseStops(json['absorption']),
      strayTolerance: _parseStops(json['stray_tolerance']),
      strayPermeability: _parseStops(json['stray_permeability']),
      inhibitionTolerance: _parseStops(json['inhibition_tolerance']),
      inhibitionSelf: _parseStops(json['inhibition_self']),
      inhibitionAdjacent: _parseStops(json['inhibition_adjacent']),
      inhibitionCross: _parseStops(json['inhibition_cross']),
      vDirStrength: _parseStops(json['v_dir_strength']),
      vDirTolerance: _parseStops(json['v_dir_tolerance']),
      textureActivationY: _parseStops(json['texture_activation_y']),
      gain: _parseStops(json['gain']),
      reflection: _parseStops(json['reflection']),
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

  static Future<RgbaFrame?> renderLayerIncidentViewportInIsolate({
    required String docJson,
    required int targetLayerIdx,
    required double roiLeft,
    required double roiTop,
    required double roiW,
    required double roiH,
    required int viewportShortPx,
    required bool isZoomed,
    int qualityLevel = 2,
    int maxWorkPx = 1500000,
    int fullDecodeEdge = 0,
  }) =>
      PhotonWorker.instance.renderLayerIncidentViewportRgba(
        docJson: docJson,
        targetLayerIdx: targetLayerIdx,
        roiLeft: roiLeft,
        roiTop: roiTop,
        roiW: roiW,
        roiH: roiH,
        viewportShortPx: viewportShortPx,
        isZoomed: isZoomed,
        qualityLevel: qualityLevel,
        maxWorkPx: maxWorkPx,
        fullDecodeEdge: fullDecodeEdge,
      );

  DynamicLibrary? _lib;
  _PhotonStringNoArgDart? _engineVersionFn;
  _PhotonStringNoArgDart? _probeGpuFn;
  _PhotonStringNoArgDart? _defaultDocFn;
  _PhotonStringOneArgDart? _validatePresetFn;
  _PhotonStringOneArgDart? _inspectImageFn;
  _PhotonStringOneArgDart? _estimateRawSnrFn;
  _PhotonMeasureSpotMeterEvDart? _measureSpotMeterEvFn;
  _PhotonMeasureOrigBrightnessEvDart? _measureOrigBrightnessEvFn;
  _PhotonStringOneArgDart? _generateReferencePmdngFn;
  _PhotonOpenPhotoDart? _openPhotoFn;
  _PhotonRenderPreviewDart? _renderPreviewFn;
  _PhotonRenderViewportDart? _renderViewportFn;
  _PhotonRenderViewportQualityDart? _renderViewportQualityFn;
  _PhotonRenderViewportQualityDart? _renderBypassViewportQualityFn;
  _PhotonRenderCameraSubDart? _renderCameraSubFn;
  _PhotonRenderOrigDart? _renderOriginalFn;
  _PhotonRenderOrigOrientedDart? _renderOriginalOrientedFn;
  _PhotonRenderLayerIncidentDart? _renderLayerIncidentFn;
  _PhotonRenderLayerIncidentViewportDart? _renderLayerIncidentViewportFn;
  _PhotonSliderVizDart? _computeLayerSliderVizFn;
  _PhotonSampleEyedropperDart? _sampleEyedropperFn;
  _PhotonSampleEyedropperOrientedDart? _sampleEyedropperOrientedFn;
  _PhotonSampleEyedropperOrientedDart? _sampleLayerIncidentEyedropperFn;
  _PhotonExportDart? _exportPhotoFn;
  _PhotonThumbDart? _renderThumbFn;
  _PhotonThumbDart? _renderExportThumbFn;
  void Function()? _releaseExportEngineFn;
  _PhotonMergeHdrDngBurstDart? _mergeHdrDngBurstFn;
  _PhotonMergeHdrDngBurstDart? _mergeHdrJpegBurstFn;
  _PhotonDoubleExposureOpenDart? _doubleExposureOpenFn;
  _PhotonDoubleExposureCloseDart? _doubleExposureCloseFn;
  _PhotonRenderPreviewDart? _doubleExposureRenderPreviewFn;
  _PhotonDoubleExposureMergeDart? _doubleExposureMergeFn;
  _PhotonReOpenDart? _reOpenFn;
  _PhotonDoubleExposureCloseDart? _reCloseFn;
  _PhotonReUpdateCurveDart? _reUpdatePlateCurveFn;
  _PhotonRenderPreviewDart? _reRenderMainPreviewFn;
  Pointer<Uint8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>)?
      _reRenderFilteredPreviewFn;
  Pointer<Uint8> Function(Pointer<Utf8>, int, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>)?
      _reRenderPlateThumbnailFn;
  _PhotonReRenderPlateCurveDart? _reRenderPlateCurveRawFn;
  _PhotonReRenderGroupFilterDart? _reRenderGroupFilterRawFn;
  _PhotonReRenderGroupIsolatedDart? _reRenderGroupIsolatedFn;
  _PhotonReExportDart? _reExportToPmdngFn;
  _PhotonFreeStringDart? _freeStringFn;
  _PhotonFreeBytesDart? _freeBytesFn;
  _PhotonSetBgThrottleDart? _setBgThrottleFn;
  _PhotonSetBgThrottleDart? _setUiYieldModeFn;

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

      try {
        _setBgThrottleFn = _lib!
            .lookup<NativeFunction<_PhotonSetBgThrottleNative>>('photon_set_background_throttle')
            .asFunction();
      } catch (_) {}
      try {
        _setUiYieldModeFn = _lib!
            .lookup<NativeFunction<_PhotonSetBgThrottleNative>>('photon_set_ui_yield_mode')
            .asFunction();
      } catch (_) {}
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
      try {
        _estimateRawSnrFn = _lib!
            .lookup<NativeFunction<_PhotonStringOneArgNative>>('photon_estimate_raw_snr_json')
            .asFunction();
      } catch (_) {}
      try {
        _measureSpotMeterEvFn = _lib!
            .lookup<NativeFunction<_PhotonMeasureSpotMeterEvNative>>(
                'photon_measure_projection_spot_meter_ev')
            .asFunction();
      } catch (_) {}
      try {
        _measureOrigBrightnessEvFn = _lib!
            .lookup<NativeFunction<_PhotonMeasureOrigBrightnessEvNative>>(
                'photon_measure_original_brightness_ev')
            .asFunction();
      } catch (_) {}
      try {
        _generateReferencePmdngFn = _lib!
            .lookup<NativeFunction<_PhotonStringOneArgNative>>('photon_generate_reference_pmdng')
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
      try {
        _renderCameraSubFn = _lib!
            .lookup<NativeFunction<_PhotonRenderCameraSubNative>>('photon_render_camera_subpreview_rgba')
            .asFunction();
      } catch (_) {}
      try {
        _mergeHdrDngBurstFn = _lib!
            .lookup<NativeFunction<_PhotonMergeHdrDngBurstNative>>('photon_merge_hdr_dng_burst')
            .asFunction();
        _mergeHdrJpegBurstFn = _lib!
            .lookup<NativeFunction<_PhotonMergeHdrDngBurstNative>>('photon_merge_hdr_jpeg_burst_to_pmdng')
            .asFunction();
      } catch (_) {}
      try {
        _doubleExposureOpenFn = _lib!
            .lookup<NativeFunction<_PhotonDoubleExposureOpenNative>>('photon_double_exposure_open_json')
            .asFunction();
        _doubleExposureCloseFn = _lib!
            .lookup<NativeFunction<_PhotonDoubleExposureCloseNative>>('photon_double_exposure_close')
            .asFunction();
        _doubleExposureRenderPreviewFn = _lib!
            .lookup<NativeFunction<_PhotonRenderPreviewNative>>('photon_double_exposure_render_preview_rgba')
            .asFunction();
        _doubleExposureMergeFn = _lib!
            .lookup<NativeFunction<_PhotonDoubleExposureMergeNative>>('photon_double_exposure_merge_to_pmdng_json')
            .asFunction();
        _reOpenFn = _lib!
            .lookup<NativeFunction<_PhotonReOpenNative>>('photon_re_open_json')
            .asFunction();
        _reCloseFn = _lib!
            .lookup<NativeFunction<_PhotonDoubleExposureCloseNative>>('photon_re_close')
            .asFunction();
        _reUpdatePlateCurveFn = _lib!
            .lookup<NativeFunction<_PhotonReUpdateCurveNative>>('photon_re_update_plate_curve_json')
            .asFunction();
        _reRenderMainPreviewFn = _lib!
            .lookup<NativeFunction<_PhotonRenderPreviewNative>>('photon_re_render_main_preview_rgba')
            .asFunction();
        _reRenderFilteredPreviewFn = _lib!
            .lookup<
                NativeFunction<
                    Pointer<Uint8> Function(
                        Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>)>>(
                'photon_re_render_filtered_preview_rgba')
            .asFunction();
        _reRenderPlateThumbnailFn = _lib!
            .lookup<
                NativeFunction<
                    Pointer<Uint8> Function(
                        Pointer<Utf8>, Uint32, Pointer<Uint32>, Pointer<Uint32>, Pointer<Size>)>>(
                'photon_re_render_plate_thumbnail_rgba')
            .asFunction();
        _reRenderPlateCurveRawFn = _lib!
            .lookup<NativeFunction<_PhotonReRenderPlateCurveNative>>('photon_re_render_plate_curve_raw_rgba')
            .asFunction();
        _reRenderGroupFilterRawFn = _lib!
            .lookup<NativeFunction<_PhotonReRenderGroupFilterNative>>('photon_re_render_group_filter_raw_rgba')
            .asFunction();
        _reRenderGroupIsolatedFn = _lib!
            .lookup<NativeFunction<_PhotonReRenderGroupIsolatedNative>>('photon_re_render_group_isolated_rgba')
            .asFunction();
        _reExportToPmdngFn = _lib!
            .lookup<NativeFunction<_PhotonReExportNative>>('photon_re_export_to_pmdng_json')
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
      try {
        _renderLayerIncidentViewportFn = _lib!
            .lookup<NativeFunction<_PhotonRenderLayerIncidentViewportNative>>(
                'photon_render_layer_incident_viewport_rgba')
            .asFunction();
      } catch (_) {
        _renderLayerIncidentViewportFn = null;
      }
      try {
        _computeLayerSliderVizFn = _lib!
            .lookup<NativeFunction<_PhotonSliderVizNative>>(
                'photon_compute_layer_slider_viz_json')
            .asFunction();
      } catch (_) {}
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
      try {
        _renderExportThumbFn = _lib!
            .lookup<NativeFunction<_PhotonThumbNative>>('photon_render_export_thumbnail_png')
            .asFunction();
      } catch (_) {
        _renderExportThumbFn = null;
      }
      try {
        _releaseExportEngineFn = _lib!
            .lookup<NativeFunction<Void Function()>>('photon_release_export_engine')
            .asFunction();
      } catch (_) {
        _releaseExportEngineFn = null;
      }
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

  void setBackgroundThrottle(bool enabled) {
    _ensureLoaded();
    try {
      _setBgThrottleFn?.call(enabled);
    } catch (_) {}
  }

  void setUiYieldMode(bool enabled) {
    _ensureLoaded();
    try {
      _setUiYieldModeFn?.call(enabled);
    } catch (_) {}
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

  Map<String, dynamic> estimateRawSnr(String path) {
    _ensureLoaded();
    final fn = _estimateRawSnrFn;
    if (fn == null) return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    final ptr = path.toNativeUtf8();
    try {
      final res = _takeCString(fn(ptr));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(ptr);
    }
  }

  double measureProjectionSpotMeterEv({
    required String path,
    required String docJson,
    required double normX,
    required double normY,
    double radiusFrac = 0.150,
  }) {
    _ensureLoaded();
    final fn = _measureSpotMeterEvFn;
    if (fn == null) return 0.0;
    final pPath = path.toNativeUtf8();
    final pDoc = docJson.toNativeUtf8();
    try {
      final ev = fn(pPath, pDoc, normX, normY, radiusFrac);
      return ev.isFinite ? ev.clamp(-5.0, 5.0) : 0.0;
    } catch (_) {
      return 0.0;
    } finally {
      calloc.free(pPath);
      calloc.free(pDoc);
    }
  }

  double measureOriginalBrightnessEv(String path) {
    _ensureLoaded();
    final fn = _measureOrigBrightnessEvFn;
    if (fn == null) return 0.0;
    final pPath = path.toNativeUtf8();
    try {
      final ev = fn(pPath);
      return ev.isFinite ? ev.clamp(-5.0, 5.0) : 0.0;
    } catch (_) {
      return 0.0;
    } finally {
      calloc.free(pPath);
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

  RgbaFrame? renderCameraSubpreviewRgba({
    required Uint8List rgba,
    required int width,
    required int height,
    required String docJson,
  }) {
    _ensureLoaded();
    final fn = _renderCameraSubFn;
    if (fn == null || width <= 0 || height <= 0 || rgba.length < width * height * 4) return null;
    final inPtr = calloc<Uint8>(width * height * 4);
    inPtr.asTypedList(width * height * 4).setAll(0, rgba.sublist(0, width * height * 4));
    final docPtr = docJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(inPtr, width, height, docPtr, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final len = outLen.value;
      final w = outW.value;
      final h = outH.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(inPtr);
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

  RgbaFrame? renderLayerIncidentViewportRgba({
    required String docJson,
    required int targetLayerIdx,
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
    final fn = _renderLayerIncidentViewportFn;
    if (fn == null) {
      return renderLayerIncidentRgba(docJson, targetLayerIdx);
    }
    final docPtr = docJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final bytesPtr = fn(
        docPtr,
        targetLayerIdx,
        roiLeft,
        roiTop,
        roiW,
        roiH,
        viewportShortPx,
        isZoomed ? 1 : 0,
        qualityLevel,
        maxWorkPx,
        fullDecodeEdge,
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

  double sampleLayerIncidentEyedropperNm(double normX, double normY, {int quarterTurns = 0}) {
    _ensureLoaded();
    final fn = _sampleLayerIncidentEyedropperFn;
    if (fn != null) return fn(normX, normY, quarterTurns);
    return sampleEyedropperNm(normX, normY, quarterTurns: quarterTurns);
  }

  Map<String, dynamic>? computeLayerSliderVizJson(String docJson, int layerIdx) {
    _ensureLoaded();
    final fn = _computeLayerSliderVizFn;
    if (fn == null) return null;
    final docPtr = docJson.toNativeUtf8();
    try {
      final raw = _takeCString(fn(docPtr, layerIdx < 0 ? 0 : layerIdx));
      if (raw.isEmpty) return null;
      final decoded = jsonDecode(raw);
      if (decoded is Map<String, dynamic> && !decoded.containsKey('error')) {
        return decoded;
      }
      return null;
    } catch (_) {
      return null;
    } finally {
      calloc.free(docPtr);
    }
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

  Map<String, dynamic> mergeHdrDngBurst({
    required List<String> framePaths,
    required String outDngPath,
    double maxExtendStops = 3.0,
    List<double>? exposureProducts,
    List<int?>? dynamicWhiteLevels,
    List<List<List<double>>?>? noiseProfiles,
    List<List<double>?>? oisShiftsPx,
    List<int?>? rollingShutterSkewNs,
  }) {
    _ensureLoaded();
    final fn = _mergeHdrDngBurstFn;
    if (fn == null) {
      return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    }
    final hasExp = exposureProducts != null && exposureProducts.length == framePaths.length;
    final hasDynWl = dynamicWhiteLevels != null && dynamicWhiteLevels.length == framePaths.length;
    final hasNp = noiseProfiles != null && noiseProfiles.length == framePaths.length;
    final hasOis = oisShiftsPx != null && oisShiftsPx.length == framePaths.length;
    final hasSkew = rollingShutterSkewNs != null && rollingShutterSkewNs.length == framePaths.length;
    final payload = (hasExp || hasDynWl || hasNp || hasOis || hasSkew)
        ? jsonEncode({
            'paths': framePaths,
            if (hasExp) 'exposure_products': exposureProducts,
            if (hasDynWl) 'dynamic_white_levels': dynamicWhiteLevels,
            if (hasNp) 'noise_profiles': noiseProfiles,
            if (hasOis) 'ois_shifts_px': oisShiftsPx,
            if (hasSkew) 'rolling_shutter_skew_ns': rollingShutterSkewNs,
          })
        : jsonEncode(framePaths);
    final pathsPtr = payload.toNativeUtf8();
    final outPtr = outDngPath.toNativeUtf8();
    try {
      final res = _takeCString(fn(pathsPtr, outPtr, maxExtendStops.clamp(1.0, 10.0)));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(pathsPtr);
      calloc.free(outPtr);
    }
  }

  /// Round 149: Merge a non-RAW multi-frame JPEG HDR burst into a standard
  /// Bayer Float32 `.pmdng` file.
  Map<String, dynamic> mergeHdrJpegBurstToPmdng({
    required List<String> framePaths,
    required String outDngPath,
    double maxExtendStops = 3.0,
    List<double>? exposureProducts,
  }) {
    _ensureLoaded();
    final fn = _mergeHdrJpegBurstFn;
    if (fn == null) {
      return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    }
    final payload = (exposureProducts != null && exposureProducts.length == framePaths.length)
        ? jsonEncode({'paths': framePaths, 'exposure_products': exposureProducts})
        : jsonEncode(framePaths);
    final pathsPtr = payload.toNativeUtf8();
    final outPtr = outDngPath.toNativeUtf8();
    try {
      final res = _takeCString(fn(pathsPtr, outPtr, maxExtendStops.clamp(1.0, 10.0)));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(pathsPtr);
      calloc.free(outPtr);
    }
  }

  Map<String, dynamic> doubleExposureOpen({
    required String primaryPath,
    required String secondaryPath,
    int previewLongEdge = 1280,
    int primaryQuarterTurns = 0,
    int secondaryQuarterTurns = 0,
  }) {
    _ensureLoaded();
    final fn = _doubleExposureOpenFn;
    if (fn == null) {
      return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    }
    final pPtr = primaryPath.toNativeUtf8();
    final sPtr = secondaryPath.toNativeUtf8();
    try {
      final res = _takeCString(fn(
        pPtr,
        sPtr,
        previewLongEdge.clamp(256, 2048),
        primaryQuarterTurns,
        secondaryQuarterTurns,
      ));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(pPtr);
      calloc.free(sPtr);
    }
  }

  void doubleExposureClose() {
    _ensureLoaded();
    _doubleExposureCloseFn?.call();
  }

  RgbaFrame? doubleExposureRenderPreview(String paramsJson) {
    _ensureLoaded();
    final fn = _doubleExposureRenderPreviewFn;
    final freeFn = _freeBytesFn;
    if (fn == null || freeFn == null) return null;
    final paramsPtr = paramsJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    Pointer<Uint8> ptr = nullptr;
    try {
      ptr = fn(paramsPtr, outW, outH, outLen);
      final len = outLen.value;
      final w = outW.value;
      final h = outH.value;
      if (ptr == nullptr || len == 0 || w == 0 || h == 0) return null;
      final copy = Uint8List.fromList(ptr.asTypedList(len));
      freeFn(ptr, len);
      ptr = nullptr;
      return RgbaFrame(width: w, height: h, bytes: copy);
    } finally {
      if (ptr != nullptr) {
        freeFn(ptr, outLen.value);
      }
      calloc.free(paramsPtr);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  Map<String, dynamic> doubleExposureMergeToPmdng({
    required String primaryPath,
    required String secondaryPath,
    required String outputPath,
    required String paramsJson,
  }) {
    _ensureLoaded();
    final fn = _doubleExposureMergeFn;
    if (fn == null) {
      return {'ok': false, 'error': _loadError ?? 'native library unavailable'};
    }
    final pPtr = primaryPath.toNativeUtf8();
    final sPtr = secondaryPath.toNativeUtf8();
    final oPtr = outputPath.toNativeUtf8();
    final paramsPtr = paramsJson.toNativeUtf8();
    try {
      final res = _takeCString(fn(pPtr, sPtr, oPtr, paramsPtr));
      return jsonDecode(res) as Map<String, dynamic>;
    } catch (e) {
      return {'ok': false, 'error': e.toString()};
    } finally {
      calloc.free(pPtr);
      calloc.free(sPtr);
      calloc.free(oPtr);
      calloc.free(paramsPtr);
    }
  }

  Map<String, dynamic> reOpen({
    required String projectJson,
    int previewLongEdge = 1280,
  }) {
    _ensureLoaded();
    final fn = _reOpenFn;
    if (fn == null) return {'ok': false, 'error': 'photon_re_open_json missing'};
    final pProj = projectJson.toNativeUtf8();
    try {
      final resPtr = fn(pProj, previewLongEdge);
      final str = _takeCString(resPtr);
      return Map<String, dynamic>.from(jsonDecode(str) as Map);
    } finally {
      calloc.free(pProj);
    }
  }

  void reClose() {
    _ensureLoaded();
    _reCloseFn?.call();
  }

  bool reUpdatePlateCurve({
    required String plateId,
    required String curveJson,
  }) {
    _ensureLoaded();
    final fn = _reUpdatePlateCurveFn;
    if (fn == null) return false;
    final pId = plateId.toNativeUtf8();
    final pCurve = curveJson.toNativeUtf8();
    try {
      return fn(pId, pCurve) != 0;
    } finally {
      calloc.free(pId);
      calloc.free(pCurve);
    }
  }

  RgbaFrame? reRenderFilteredPreview({
    required String projectJson,
    String? soloPlateId,
    String? stopPlateId,
  }) {
    _ensureLoaded();
    final fn = _reRenderFilteredPreviewFn;
    if (fn == null) return reRenderMainPreview(projectJson);
    final pProj = projectJson.toNativeUtf8();
    final pSolo = (soloPlateId ?? '').toNativeUtf8();
    final pStop = (stopPlateId ?? '').toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(pProj, pSolo, pStop, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final w = outW.value;
      final h = outH.value;
      final len = outLen.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(pProj);
      calloc.free(pSolo);
      calloc.free(pStop);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? reRenderPlateThumbnail({
    required String plateId,
    int size = 72,
  }) {
    _ensureLoaded();
    final fn = _reRenderPlateThumbnailFn;
    if (fn == null) return null;
    final pId = plateId.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(pId, size, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final w = outW.value;
      final h = outH.value;
      final len = outLen.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(pId);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? reRenderMainPreview(String projectJson) {
    _ensureLoaded();
    final fn = _reRenderMainPreviewFn;
    if (fn == null) return null;
    final pProj = projectJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(pProj, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final w = outW.value;
      final h = outH.value;
      final len = outLen.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(pProj);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? reRenderPlateCurveRaw({
    required String projectJson,
    required String plateId,
    required String curveJson,
  }) {
    _ensureLoaded();
    final fn = _reRenderPlateCurveRawFn;
    if (fn == null) return null;
    final pProj = projectJson.toNativeUtf8();
    final pId = plateId.toNativeUtf8();
    final pCurve = curveJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(pProj, pId, pCurve, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final w = outW.value;
      final h = outH.value;
      final len = outLen.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(pProj);
      calloc.free(pId);
      calloc.free(pCurve);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? reRenderGroupIsolated({
    required String projectJson,
    required String groupId,
    bool applyMasks = true,
  }) {
    _ensureLoaded();
    final fn = _reRenderGroupIsolatedFn;
    if (fn == null) return null;
    final pProj = projectJson.toNativeUtf8();
    final pGroup = groupId.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(pProj, pGroup, applyMasks ? 1 : 0, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final w = outW.value;
      final h = outH.value;
      final len = outLen.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(pProj);
      calloc.free(pGroup);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  RgbaFrame? reRenderGroupFilterRaw({
    required String projectJson,
    required String groupId,
    required String curveJson,
  }) {
    _ensureLoaded();
    final fn = _reRenderGroupFilterRawFn;
    if (fn == null) return null;
    final pProj = projectJson.toNativeUtf8();
    final pGroup = groupId.toNativeUtf8();
    final pCurve = curveJson.toNativeUtf8();
    final outW = calloc<Uint32>();
    final outH = calloc<Uint32>();
    final outLen = calloc<Size>();
    try {
      final ptr = fn(pProj, pGroup, pCurve, outW, outH, outLen);
      if (ptr == nullptr) return null;
      final w = outW.value;
      final h = outH.value;
      final len = outLen.value;
      final bytes = Uint8List.fromList(ptr.asTypedList(len));
      _freeBytesFn!(ptr, len);
      return RgbaFrame(width: w, height: h, bytes: bytes);
    } finally {
      calloc.free(pProj);
      calloc.free(pGroup);
      calloc.free(pCurve);
      calloc.free(outW);
      calloc.free(outH);
      calloc.free(outLen);
    }
  }

  Map<String, dynamic> reExportToPmdng({
    required String projectJson,
    required String outputPath,
  }) {
    _ensureLoaded();
    final fn = _reExportToPmdngFn;
    if (fn == null) return {'ok': false, 'error': 'photon_re_export_to_pmdng_json missing'};
    final pProj = projectJson.toNativeUtf8();
    final pOut = outputPath.toNativeUtf8();
    try {
      final resPtr = fn(pProj, pOut);
      final str = _takeCString(resPtr);
      return Map<String, dynamic>.from(jsonDecode(str) as Map);
    } finally {
      calloc.free(pProj);
      calloc.free(pOut);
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

  Map<String, dynamic> renderExportThumbnailPng({
    required String srcPath,
    required String docJson,
    required int maxEdge,
    required String outPngPath,
  }) {
    _ensureLoaded();
    final fn = _renderExportThumbFn ?? _renderThumbFn;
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

  void releaseExportEngine() {
    _ensureLoaded();
    try {
      _releaseExportEngineFn?.call();
    } catch (_) {}
  }

  /// Generates the 32-bit IEEE float Rec.2020 `.pmdng` reference chart at [outputPath].
  bool generateReferencePmdng(String outputPath) {
    _ensureLoaded();
    final fn = _generateReferencePmdngFn;
    if (fn == null || _freeStringFn == null) return false;
    final ptr = outputPath.toNativeUtf8();
    try {
      final outPtr = fn(ptr);
      final raw = _takeCString(outPtr);
      final map = jsonDecode(raw) as Map<String, dynamic>;
      return map['ok'] == true;
    } catch (_) {
      return false;
    } finally {
      calloc.free(ptr);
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

  Future<Map<String, dynamic>> estimateRawSnr(String path) async {
    final res = await _call<Map<Object?, Object?>>('estimateRawSnr', {'path': path});
    return Map<String, dynamic>.from(res);
  }

  Future<double> measureProjectionSpotMeterEv({
    required String path,
    required EditDocument doc,
    required double normX,
    required double normY,
    double radiusFrac = 0.150,
  }) async {
    final res = await _call<Object?>('measureProjectionSpotMeterEv', {
      'path': path,
      'docJson': jsonEncode(doc.toJson()),
      'normX': normX,
      'normY': normY,
      'radiusFrac': radiusFrac,
    });
    return (res as num?)?.toDouble() ?? 0.0;
  }

  Future<double> measureOriginalBrightnessEv(String path) async {
    final res = await _call<Object?>('measureOriginalBrightnessEv', {'path': path});
    return (res as num?)?.toDouble() ?? 0.0;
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
      exposureTimeSec: (raw['exposure_time_s'] as num?)?.toDouble(),
      fNumber: (raw['f_number'] as num?)?.toDouble(),
      iso: (raw['iso'] as num?)?.toInt(),
      focalLengthMm: (raw['focal_length_mm'] as num?)?.toDouble(),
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

  Future<RgbaFrame?> renderCameraSubpreviewRgba({
    required Uint8List rgba,
    required int width,
    required int height,
    required String docJson,
  }) async =>
      _unpackFrame(await _call<Object?>('render_camera_subpreview', {
        'rgba': TransferableTypedData.fromList([rgba]),
        'width': width,
        'height': height,
        'docJson': docJson,
      }));

  Future<RgbaFrame?> renderOriginalRgba({int quarterTurns = 0}) async =>
      _unpackFrame(await _call<Object?>('render_original', {'quarterTurns': quarterTurns}));

  Future<RgbaFrame?> renderLayerIncidentRgba(String docJson, int targetLayerIdx) async =>
      _unpackFrame(await _call<Object?>('render_incident', {
        'docJson': docJson,
        'targetLayerIdx': targetLayerIdx,
      }));

  Future<RgbaFrame?> renderLayerIncidentViewportRgba({
    required String docJson,
    required int targetLayerIdx,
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
      _unpackFrame(await _call<Object?>('render_incident_viewport', {
        'docJson': docJson,
        'targetLayerIdx': targetLayerIdx,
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

  Future<LayerSliderViz?> computeLayerSliderViz(String docJson, int layerIdx) async {
    final res = await _call<Object?>('compute_layer_slider_viz', {
      'docJson': docJson,
      'layerIdx': layerIdx,
    });
    if (res is Map<Object?, Object?> && res.isNotEmpty) {
      return LayerSliderViz.fromJson(Map<String, dynamic>.from(res));
    }
    return null;
  }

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

  Future<Map<String, dynamic>> mergeHdrDngBurst({
    required List<String> framePaths,
    required String outDngPath,
    double maxExtendStops = 3.0,
    List<double>? exposureProducts,
    List<int?>? dynamicWhiteLevels,
    List<List<List<double>>?>? noiseProfiles,
    List<List<double>?>? oisShiftsPx,
    List<int?>? rollingShutterSkewNs,
  }) async {
    final res = await _call<Map<Object?, Object?>>('merge_hdr_dng_burst', {
      'framePaths': framePaths,
      'outDngPath': outDngPath,
      'maxExtendStops': maxExtendStops,
      if (exposureProducts != null) 'exposureProducts': exposureProducts,
      if (dynamicWhiteLevels != null) 'dynamicWhiteLevels': dynamicWhiteLevels,
      if (noiseProfiles != null) 'noiseProfiles': noiseProfiles,
      if (oisShiftsPx != null) 'oisShiftsPx': oisShiftsPx,
      if (rollingShutterSkewNs != null) 'rollingShutterSkewNs': rollingShutterSkewNs,
    });
    return Map<String, dynamic>.from(res);
  }

  Future<Map<String, dynamic>> mergeHdrJpegBurstToPmdng({
    required List<String> framePaths,
    required String outDngPath,
    double maxExtendStops = 3.0,
    List<double>? exposureProducts,
  }) async {
    final res = await _call<Map<Object?, Object?>>('merge_hdr_jpeg_burst_to_pmdng', {
      'framePaths': framePaths,
      'outDngPath': outDngPath,
      'maxExtendStops': maxExtendStops,
      if (exposureProducts != null) 'exposureProducts': exposureProducts,
    });
    return Map<String, dynamic>.from(res);
  }

  Future<Map<String, dynamic>> doubleExposureOpen({
    required String primaryPath,
    required String secondaryPath,
    int previewLongEdge = 1280,
    int primaryQuarterTurns = 0,
    int secondaryQuarterTurns = 0,
  }) async {
    final res = await _call<Map<Object?, Object?>>('de_open', {
      'primaryPath': primaryPath,
      'secondaryPath': secondaryPath,
      'previewLongEdge': previewLongEdge,
      'primaryQuarterTurns': primaryQuarterTurns,
      'secondaryQuarterTurns': secondaryQuarterTurns,
    });
    return Map<String, dynamic>.from(res);
  }

  Future<void> doubleExposureClose() async {
    await _call<Object?>('de_close', const {});
  }

  Future<RgbaFrame?> doubleExposureRenderPreview(String paramsJson) async {
    final res = await _call<Map<Object?, Object?>?>('de_render_preview', {
      'paramsJson': paramsJson,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<Map<String, dynamic>> doubleExposureMergeToPmdng({
    required String primaryPath,
    required String secondaryPath,
    required String outputPath,
    required String paramsJson,
  }) async {
    final res = await _call<Map<Object?, Object?>>('de_merge_pmdng', {
      'primaryPath': primaryPath,
      'secondaryPath': secondaryPath,
      'outputPath': outputPath,
      'paramsJson': paramsJson,
    });
    return Map<String, dynamic>.from(res);
  }

  Future<Map<String, dynamic>> reOpen({
    required String projectJson,
    int previewLongEdge = 1280,
  }) async {
    final res = await _call<Map<Object?, Object?>>('re_open', {
      'projectJson': projectJson,
      'previewLongEdge': previewLongEdge,
    });
    return Map<String, dynamic>.from(res);
  }

  Future<void> reClose() async {
    await _call<Object?>('re_close', const {});
  }

  Future<bool> reUpdatePlateCurve({
    required String plateId,
    required String curveJson,
  }) async {
    final res = await _call<Object?>('re_update_plate_curve', {
      'plateId': plateId,
      'curveJson': curveJson,
    });
    return res == true;
  }

  Future<RgbaFrame?> reRenderFilteredPreview({
    required String projectJson,
    String? soloPlateId,
    String? stopPlateId,
  }) async {
    final res = await _call<Map<Object?, Object?>?>('re_render_filtered_preview', {
      'projectJson': projectJson,
      'soloPlateId': soloPlateId,
      'stopPlateId': stopPlateId,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<RgbaFrame?> reRenderPlateThumbnail({
    required String plateId,
    int size = 72,
  }) async {
    final res = await _call<Map<Object?, Object?>?>('re_render_plate_thumbnail', {
      'plateId': plateId,
      'size': size,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<RgbaFrame?> reRenderMainPreview(String projectJson) async {
    final res = await _call<Map<Object?, Object?>?>('re_render_main_preview', {
      'projectJson': projectJson,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<RgbaFrame?> reRenderPlateCurveRaw({
    required String projectJson,
    required String plateId,
    required String curveJson,
  }) async {
    final res = await _call<Map<Object?, Object?>?>('re_render_plate_curve_raw', {
      'projectJson': projectJson,
      'plateId': plateId,
      'curveJson': curveJson,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<RgbaFrame?> reRenderGroupIsolated({
    required String projectJson,
    required String groupId,
    bool applyMasks = true,
  }) async {
    final res = await _call<Map<Object?, Object?>?>('re_render_group_isolated', {
      'projectJson': projectJson,
      'groupId': groupId,
      'applyMasks': applyMasks,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<RgbaFrame?> reRenderGroupFilterRaw({
    required String projectJson,
    required String groupId,
    required String curveJson,
  }) async {
    final res = await _call<Map<Object?, Object?>?>('re_render_group_filter_raw', {
      'projectJson': projectJson,
      'groupId': groupId,
      'curveJson': curveJson,
    });
    if (res == null) return null;
    final ttd = res['rgba'] as TransferableTypedData?;
    if (ttd == null) return null;
    return RgbaFrame(
      width: res['w'] as int,
      height: res['h'] as int,
      bytes: ttd.materialize().asUint8List(),
    );
  }

  Future<Map<String, dynamic>> reExportToPmdng({
    required String projectJson,
    required String outputPath,
  }) async {
    final res = await _call<Map<Object?, Object?>>('re_export_pmdng', {
      'projectJson': projectJson,
      'outputPath': outputPath,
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
        case 'estimateRawSnr':
          result = PhotonBridge.instance.estimateRawSnr(args['path'] as String);
          break;
        case 'measureProjectionSpotMeterEv':
          result = PhotonBridge.instance.measureProjectionSpotMeterEv(
            path: args['path'] as String,
            docJson: args['docJson'] as String,
            normX: (args['normX'] as num).toDouble(),
            normY: (args['normY'] as num).toDouble(),
            radiusFrac: (args['radiusFrac'] as num?)?.toDouble() ?? 0.150,
          );
          break;
        case 'measureOriginalBrightnessEv':
          result = PhotonBridge.instance.measureOriginalBrightnessEv(
            args['path'] as String,
          );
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
            'exposure_time_s': info.exposureTimeSec,
            'f_number': info.fNumber,
            'iso': info.iso,
            'focal_length_mm': info.focalLengthMm,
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
        case 'render_camera_subpreview':
          final ttd = args['rgba'] as TransferableTypedData;
          result = packFrame(
            PhotonBridge.instance.renderCameraSubpreviewRgba(
              rgba: ttd.materialize().asUint8List(),
              width: args['width'] as int,
              height: args['height'] as int,
              docJson: args['docJson'] as String,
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
        case 'render_incident_viewport':
          result = packFrame(
            PhotonBridge.instance.renderLayerIncidentViewportRgba(
              docJson: args['docJson'] as String,
              targetLayerIdx: args['targetLayerIdx'] as int,
              roiLeft: (args['roiLeft'] as num).toDouble(),
              roiTop: (args['roiTop'] as num).toDouble(),
              roiW: (args['roiW'] as num).toDouble(),
              roiH: (args['roiH'] as num).toDouble(),
              viewportShortPx: args['viewportShortPx'] as int,
              isZoomed: args['isZoomed'] as bool,
              qualityLevel: (args['qualityLevel'] as int?) ?? 2,
              maxWorkPx: (args['maxWorkPx'] as int?) ?? 1500000,
              fullDecodeEdge: (args['fullDecodeEdge'] as int?) ?? 0,
            ),
          );
          break;
        case 'compute_layer_slider_viz':
          result = PhotonBridge.instance.computeLayerSliderVizJson(
            args['docJson'] as String,
            args['layerIdx'] as int,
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
        case 'merge_hdr_dng_burst':
          result = PhotonBridge.instance.mergeHdrDngBurst(
            framePaths: (args['framePaths'] as List<dynamic>).map((e) => e.toString()).toList(),
            outDngPath: args['outDngPath'] as String,
            maxExtendStops: (args['maxExtendStops'] as num?)?.toDouble() ?? 3.0,
            exposureProducts: (args['exposureProducts'] as List<dynamic>?)
                ?.whereType<num>()
                .map((e) => e.toDouble())
                .toList(),
            dynamicWhiteLevels: (args['dynamicWhiteLevels'] as List<dynamic>?)
                ?.map((e) => (e as num?)?.toInt())
                .toList(),
            noiseProfiles: (args['noiseProfiles'] as List<dynamic>?)
                ?.map((f) => f is List<dynamic>
                    ? f.whereType<List<dynamic>>().map((p) => p.whereType<num>().map((v) => v.toDouble()).toList()).toList()
                    : null)
                .toList(),
            oisShiftsPx: (args['oisShiftsPx'] as List<dynamic>?)
                ?.map((s) => s is List<dynamic> ? s.whereType<num>().map((v) => v.toDouble()).toList() : null)
                .toList(),
            rollingShutterSkewNs: (args['rollingShutterSkewNs'] as List<dynamic>?)
                ?.map((e) => (e as num?)?.toInt())
                .toList(),
          );
          break;
        case 'merge_hdr_jpeg_burst_to_pmdng':
          result = PhotonBridge.instance.mergeHdrJpegBurstToPmdng(
            framePaths: (args['framePaths'] as List<dynamic>).map((e) => e.toString()).toList(),
            outDngPath: args['outDngPath'] as String,
            maxExtendStops: (args['maxExtendStops'] as num?)?.toDouble() ?? 3.0,
            exposureProducts: (args['exposureProducts'] as List<dynamic>?)
                ?.whereType<num>()
                .map((e) => e.toDouble())
                .toList(),
          );
          break;
        case 'de_open':
          result = PhotonBridge.instance.doubleExposureOpen(
            primaryPath: args['primaryPath'] as String,
            secondaryPath: args['secondaryPath'] as String,
            previewLongEdge: args['previewLongEdge'] as int? ?? 1280,
            primaryQuarterTurns: args['primaryQuarterTurns'] as int? ?? 0,
            secondaryQuarterTurns: args['secondaryQuarterTurns'] as int? ?? 0,
          );
          break;
        case 'de_close':
          PhotonBridge.instance.doubleExposureClose();
          result = true;
          break;
        case 'de_render_preview':
          final deFrame = PhotonBridge.instance.doubleExposureRenderPreview(
            args['paramsJson'] as String,
          );
          result = deFrame == null
              ? null
              : {
                  'w': deFrame.width,
                  'h': deFrame.height,
                  'rgba': TransferableTypedData.fromList([deFrame.bytes]),
                };
          break;
        case 'de_merge_pmdng':
          result = PhotonBridge.instance.doubleExposureMergeToPmdng(
            primaryPath: args['primaryPath'] as String,
            secondaryPath: args['secondaryPath'] as String,
            outputPath: args['outputPath'] as String,
            paramsJson: args['paramsJson'] as String,
          );
          break;
        case 're_open':
          result = PhotonBridge.instance.reOpen(
            projectJson: args['projectJson'] as String,
            previewLongEdge: args['previewLongEdge'] as int? ?? 1280,
          );
          break;
        case 're_close':
          PhotonBridge.instance.reClose();
          result = true;
          break;
        case 're_update_plate_curve':
          result = PhotonBridge.instance.reUpdatePlateCurve(
            plateId: args['plateId'] as String,
            curveJson: args['curveJson'] as String,
          );
          break;
        case 're_render_filtered_preview':
          final reFiltFrame = PhotonBridge.instance.reRenderFilteredPreview(
            projectJson: args['projectJson'] as String,
            soloPlateId: args['soloPlateId'] as String?,
            stopPlateId: args['stopPlateId'] as String?,
          );
          result = reFiltFrame == null
              ? null
              : {
                  'w': reFiltFrame.width,
                  'h': reFiltFrame.height,
                  'rgba': TransferableTypedData.fromList([reFiltFrame.bytes]),
                };
          break;
        case 're_render_plate_thumbnail':
          final reThumbFrame = PhotonBridge.instance.reRenderPlateThumbnail(
            plateId: args['plateId'] as String,
            size: (args['size'] as int?) ?? 72,
          );
          result = reThumbFrame == null
              ? null
              : {
                  'w': reThumbFrame.width,
                  'h': reThumbFrame.height,
                  'rgba': TransferableTypedData.fromList([reThumbFrame.bytes]),
                };
          break;
        case 're_render_main_preview':
          final reMainFrame = PhotonBridge.instance.reRenderMainPreview(
            args['projectJson'] as String,
          );
          result = reMainFrame == null
              ? null
              : {
                  'w': reMainFrame.width,
                  'h': reMainFrame.height,
                  'rgba': TransferableTypedData.fromList([reMainFrame.bytes]),
                };
          break;
        case 're_render_plate_curve_raw':
          final rePlateFrame = PhotonBridge.instance.reRenderPlateCurveRaw(
            projectJson: args['projectJson'] as String,
            plateId: args['plateId'] as String,
            curveJson: args['curveJson'] as String,
          );
          result = rePlateFrame == null
              ? null
              : {
                  'w': rePlateFrame.width,
                  'h': rePlateFrame.height,
                  'rgba': TransferableTypedData.fromList([rePlateFrame.bytes]),
                };
          break;
        case 're_render_group_isolated':
          final reIsoFrame = PhotonBridge.instance.reRenderGroupIsolated(
            projectJson: args['projectJson'] as String,
            groupId: args['groupId'] as String,
            applyMasks: args['applyMasks'] as bool? ?? true,
          );
          result = reIsoFrame == null
              ? null
              : {
                  'w': reIsoFrame.width,
                  'h': reIsoFrame.height,
                  'rgba': TransferableTypedData.fromList([reIsoFrame.bytes]),
                };
          break;
        case 're_render_group_filter_raw':
          final reGroupFrame = PhotonBridge.instance.reRenderGroupFilterRaw(
            projectJson: args['projectJson'] as String,
            groupId: args['groupId'] as String,
            curveJson: args['curveJson'] as String,
          );
          result = reGroupFrame == null
              ? null
              : {
                  'w': reGroupFrame.width,
                  'h': reGroupFrame.height,
                  'rgba': TransferableTypedData.fromList([reGroupFrame.bytes]),
                };
          break;
        case 're_export_pmdng':
          result = PhotonBridge.instance.reExportToPmdng(
            projectJson: args['projectJson'] as String,
            outputPath: args['outputPath'] as String,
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

/// Dedicated background isolate solely for real-time slider track visualizations.
/// Never shares a queue or FFI session mutex with `PhotonWorker` GPU preview rendering,
/// preventing slider drag stutter on both desktop and mobile.
class SliderVizWorker {
  SliderVizWorker._();
  static final SliderVizWorker instance = SliderVizWorker._();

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

    Isolate.spawn(
      _sliderVizWorkerEntry,
      rx.sendPort,
      debugName: 'photon_slider_viz_worker',
    );
    return startCompleter.future;
  }

  Future<LayerSliderViz?> computeLayerSliderViz(String docJson, int layerIdx) async {
    final port = await _ensureStarted();
    final id = _nextId++;
    final completer = Completer<Object?>();
    _inflight[id] = completer;
    port.send({'id': id, 'docJson': docJson, 'layerIdx': layerIdx});
    final res = await completer.future;
    if (res is Map<Object?, Object?> && res.isNotEmpty) {
      return LayerSliderViz.fromJson(Map<String, dynamic>.from(res));
    }
    return null;
  }

  void debugUnused() {
    _rxPort;
  }
}

/// Dedicated lightweight worker Isolate for 2fps camera sub-preview rendering.
/// Runs completely independently of [PhotonWorker] so long-running background full-resolution
/// exports never block or freeze the live camera lightplate sub-preview.
class CameraSubpreviewWorker {
  CameraSubpreviewWorker._();
  static final CameraSubpreviewWorker instance = CameraSubpreviewWorker._();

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

    Isolate.spawn(
      _cameraSubpreviewWorkerEntry,
      rx.sendPort,
      debugName: 'photon_camera_subpreview_worker',
    );
    return startCompleter.future;
  }

  Future<RgbaFrame?> renderCameraSubpreviewRgba({
    required Uint8List rgba,
    required int width,
    required int height,
    required String docJson,
  }) async {
    final port = await _ensureStarted();
    final id = _nextId++;
    final completer = Completer<Object?>();
    _inflight[id] = completer;
    port.send({
      'id': id,
      'rgba': TransferableTypedData.fromList([rgba]),
      'width': width,
      'height': height,
      'docJson': docJson,
    });
    final raw = await completer.future;
    if (raw is! Map<Object?, Object?>) return null;
    final w = raw['w'] as int? ?? 0;
    final h = raw['h'] as int? ?? 0;
    final xfer = raw['bytes'] as TransferableTypedData?;
    if (w <= 0 || h <= 0 || xfer == null) return null;
    return RgbaFrame(width: w, height: h, bytes: xfer.materialize().asUint8List());
  }

  void debugUnused() {
    _rxPort;
  }
}

void _cameraSubpreviewWorkerEntry(SendPort mainPort) {
  final rx = ReceivePort();
  mainPort.send(rx.sendPort);

  rx.listen((msg) {
    if (msg is! Map<Object?, Object?>) return;
    final id = msg['id'] as int?;
    if (id == null) return;
    try {
      final xfer = msg['rgba'] as TransferableTypedData;
      final frame = PhotonBridge.instance.renderCameraSubpreviewRgba(
        rgba: xfer.materialize().asUint8List(),
        width: msg['width'] as int,
        height: msg['height'] as int,
        docJson: msg['docJson'] as String,
      );
      if (frame == null) {
        mainPort.send({'id': id, 'result': null});
      } else {
        mainPort.send({
          'id': id,
          'result': {
            'w': frame.width,
            'h': frame.height,
            'bytes': TransferableTypedData.fromList([frame.bytes]),
          },
        });
      }
    } catch (e) {
      mainPort.send({'id': id, 'error': e.toString()});
    }
  });
}

void _sliderVizWorkerEntry(SendPort mainPort) {
  final rx = ReceivePort();
  mainPort.send(rx.sendPort);

  rx.listen((msg) {
    if (msg is! Map<Object?, Object?>) return;
    final id = msg['id'] as int?;
    if (id == null) return;
    try {
      final result = PhotonBridge.instance.computeLayerSliderVizJson(
        msg['docJson'] as String,
        msg['layerIdx'] as int,
      );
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
  int _generation = 0;
  _PendingRenderJob? _pending;

  bool get isBusy => _rendering || _pending != null;

  /// Immediately abandons any queued or in-flight render so its result is dropped
  /// without pixel decoding or invoking [onFrameReady].
  void discardPendingAndInFlight() {
    _generation++;
    _pending = null;
  }

  void dispose() {
    _disposed = true;
    _generation++;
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
        final jobGen = _generation;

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
        if (jobGen != _generation) continue;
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
          if (_disposed || jobGen != _generation) {
            img.dispose();
            if (_disposed) break;
            continue;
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


/// Dedicated background isolate for full-resolution photo exports and export-queue
/// thumbnail refreshes so [PhotonWorker] remains 100% responsive for opening photos,
/// interactive preview rendering, zoom ROI, and editing controls.
class PhotonExportWorker {
  PhotonExportWorker._();
  static final PhotonExportWorker instance = PhotonExportWorker._();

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

    Isolate.spawn(
      _photonExportWorkerEntry,
      rx.sendPort,
      debugName: 'photon_export_worker',
    );
    return startCompleter.future;
  }

  Future<Object?> _call(String op, Map<String, Object?> args) async {
    final port = await _ensureStarted();
    final id = _nextId++;
    final completer = Completer<Object?>();
    _inflight[id] = completer;
    port.send({'id': id, 'op': op, 'args': args});
    return completer.future;
  }

  Future<Map<String, dynamic>> exportPhoto({
    required String srcPath,
    required String docJson,
    required String exportOptionsJson,
    required String outPath,
  }) async {
    final raw = await _call('exportPhoto', {
      'srcPath': srcPath,
      'docJson': docJson,
      'exportOptionsJson': exportOptionsJson,
      'outPath': outPath,
    });
    return (raw as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> renderExportThumbnailPng({
    required String srcPath,
    required String docJson,
    required int maxEdge,
    required String outPngPath,
  }) async {
    final raw = await _call('renderExportThumbnailPng', {
      'srcPath': srcPath,
      'docJson': docJson,
      'maxEdge': maxEdge,
      'outPngPath': outPngPath,
    });
    return (raw as Map).cast<String, dynamic>();
  }

  Future<void> releaseExportEngine() async {
    if (_workerPort == null && _starting == null) return;
    try {
      await _call('releaseExportEngine', const <String, Object?>{});
    } catch (_) {}
  }

  void debugUnused() {
    _rxPort;
  }
}

void _photonExportWorkerEntry(SendPort mainPort) {
  final rx = ReceivePort();
  mainPort.send(rx.sendPort);

  rx.listen((msg) {
    if (msg is! Map<Object?, Object?>) return;
    final id = msg['id'] as int?;
    final op = msg['op'] as String?;
    final args = (msg['args'] as Map<Object?, Object?>?) ?? const {};
    if (id == null || op == null) return;
    try {
      Object? result;
      switch (op) {
        case 'exportPhoto':
          result = PhotonBridge.instance.exportPhoto(
            srcPath: args['srcPath'] as String,
            docJson: args['docJson'] as String,
            exportOptionsJson: args['exportOptionsJson'] as String,
            outPath: args['outPath'] as String,
          );
          break;
        case 'renderExportThumbnailPng':
          result = PhotonBridge.instance.renderExportThumbnailPng(
            srcPath: args['srcPath'] as String,
            docJson: args['docJson'] as String,
            maxEdge: args['maxEdge'] as int,
            outPngPath: args['outPngPath'] as String,
          );
          break;
        case 'releaseExportEngine':
          PhotonBridge.instance.releaseExportEngine();
          result = true;
          break;
        default:
          throw StateError('Unknown export worker op: $op');
      }
      mainPort.send({'id': id, 'result': result});
    } catch (e) {
      mainPort.send({'id': id, 'error': e.toString()});
    }
  });
}

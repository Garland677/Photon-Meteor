import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../services/app_settings_store.dart';
import '../services/camera_bridge.dart';
import '../services/camera_auto_calibrator.dart';
import '../services/camera_lens_calibration_store.dart';
import '../services/export_queue_service.dart';
import '../services/export_service.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/storage_service.dart';
import '../utils/camera_level_controller.dart';
import '../widgets/camera_spectral_ribbon.dart';
import '../widgets/glow_assets.dart';
import '../widgets/lightplate_preview_card.dart';
import '../widgets/section_reset_button.dart';
import '../widgets/tactile_ruler_slider.dart';
import 'lens_calibration_page.dart';

enum CameraAspectOption {
  r3x4('3:4', '4:3', 3.0 / 4.0),
  r1x1('1:1', '1:1', 1.0),
  r2x3('2:3', '3:2', 2.0 / 3.0),
  r9x16('9:16', '16:9', 9.0 / 16.0);

  const CameraAspectOption(this.portraitLabel, this.landscapeLabel, this.ratio);
  final String portraitLabel;
  final String landscapeLabel;
  final double ratio;

  String get label => portraitLabel;

  String labelForOrientation(int deviceDeg) {
    final isLand = deviceDeg == 90 || deviceDeg == 270;
    return isLand ? landscapeLabel : portraitLabel;
  }

  double effectiveRatioForOrientation(int deviceDeg) {
    final isLand = deviceDeg == 90 || deviceDeg == 270;
    return isLand ? (1.0 / ratio) : ratio;
  }
}

enum _ActiveParamPanel {
  none,
  aspect,
  shutter,
  iso,
  ev,
}

enum _AfAeLockState {
  auto,
  tapTemporary,
  permanent,
}

class CameraPage extends StatefulWidget {
  @visibleForTesting
  static bool shouldShowPreviewBlackGate({
    required bool enableNativeCamera,
    required bool opening,
    required int readyGeneration,
    required int sessionGeneration,
  }) =>
      _CameraPageState.shouldShowPreviewBlackGate(
        enableNativeCamera: enableNativeCamera,
        opening: opening,
        readyGeneration: readyGeneration,
        sessionGeneration: sessionGeneration,
      );

  @visibleForTesting
  static bool shouldAllowTelemetryFallback({
    required bool opening,
    required int readyGeneration,
    required int sessionGeneration,
  }) =>
      _CameraPageState.shouldAllowTelemetryFallback(
        opening: opening,
        readyGeneration: readyGeneration,
        sessionGeneration: sessionGeneration,
      );

  const CameraPage({
    super.key,
    required this.latestItem,
    required this.onPhotoCaptured,
    this.enableNativeCamera = true,
    this.presetStoreOverrideFile,
    this.cameraExportSettingsOverrideFile,
    this.appSettingsOverrideFile,
    this.initialDeviceOrientationDeg = 0,
    this.subpreviewFps,
    this.swapPreviews,
    this.onSubpreviewFpsChanged,
    this.onSwapPreviewsChanged,
    this.doubleExposureOverlayImage,
    this.initialSessionForTest,
  });

  final PhotoLibraryItem? latestItem;
  final ValueChanged<PhotoLibraryItem> onPhotoCaptured;
  final bool enableNativeCamera;
  final File? presetStoreOverrideFile;
  final File? cameraExportSettingsOverrideFile;
  final File? appSettingsOverrideFile;
  final int initialDeviceOrientationDeg;
  final int? subpreviewFps;
  final bool? swapPreviews;
  final ValueChanged<int>? onSubpreviewFpsChanged;
  final ValueChanged<bool>? onSwapPreviewsChanged;
  /// Optional preview-resolution reference image overlaid at 50% opacity on main preview
  /// for Double Exposure assist shooting. Ownership is transferred to CameraPage (disposed on exit).
  final ui.Image? doubleExposureOverlayImage;
  @visibleForTesting
  final CameraSessionInfo? initialSessionForTest;

  /// Resolves RotatedBox quarterTurns for Double Exposure assist overlay:
  /// - Portrait photo stays portrait (0° upright when deg==0, 180° inverted when deg==180).
  /// - Landscape photo stays landscape (270° CW when deg==90 right-edge-down, 90° CW when deg==270 left-edge-down).
  @visibleForTesting
  static int resolveDoubleExposureQuarterTurns({
    required bool isLandscapePhoto,
    required int deviceOrientationDeg,
    required int lastQuarterTurns,
  }) {
    if (isLandscapePhoto) {
      if (deviceOrientationDeg == 90) return 3;
      if (deviceOrientationDeg == 270) return 1;
      return lastQuarterTurns == 3 ? 3 : 1;
    }
    if (deviceOrientationDeg == 180) return 2;
    if (deviceOrientationDeg == 0) return 0;
    return lastQuarterTurns == 2 ? 2 : 0;
  }

  /// Computes the Restore-stage exposure compensation (in EV) so that under
  /// `InputMeteringMode.sceneAverage` (which normalizes linear mean luminance to 0.184),
  /// the resulting input energy average tracks the live preview's geometric mean luminance
  /// without over-pushing RAW files into shadow noise or highlight clipping.
  /// Resolves the fluorescent groove LED color around the shutter/flash group.
  /// While [capturing] is true, the groove always glows red (matching flash-preparing)
  /// so the user clearly sees the shutter cannot be triggered again yet.
  @visibleForTesting
  static Color? resolveShutterGrooveGlowColor({
    required bool capturing,
    required CameraFlashState flashState,
  }) {
    if (capturing) return const Color(0xFFFF2A3B);
    return switch (flashState) {
      CameraFlashState.preparing => const Color(0xFFFF2A3B),
      CameraFlashState.ready => const Color(0xFF00E676),
      CameraFlashState.off => null,
    };
  }

  /// Close the hardware camera ONLY when the app actually leaves the foreground
  /// (`paused` / `hidden`), never on `inactive` (split-screen, floating windows,
  /// notification shade, or system overlays where the camera stays visible).
  /// Applies per-lens preview orientation override ('auto' | 'flipV' | 'rotate180' | 'flipH')
  /// to handle folded-prism periscope telephoto sensors whose HAL omits prism un-flip.
  static Widget wrapPreviewWithOrientationFix({
    required Widget child,
    required String orientationFix,
  }) {
    switch (orientationFix) {
      case 'flipV':
        return Transform.flip(flipY: true, child: child);
      case 'flipH':
        return Transform.flip(flipX: true, child: child);
      case 'rotate180':
        return RotatedBox(quarterTurns: 2, child: child);
      default:
        return child;
    }
  }

  static bool shouldCloseCameraForLifecycle(AppLifecycleState state) {
    return state == AppLifecycleState.paused || state == AppLifecycleState.hidden;
  }

  /// Resolves Restore-stage input metering mode for a camera-captured photo.
  /// Defaults to `InputMeteringMode.sceneAverage`, except when flash is enabled
  /// while point/spot metering is active (tap/lock/split-AE), in which case it
  /// preserves `InputMeteringMode.manual` (original exposure intensity).
  /// Short-edge radius fraction for tap/lock AE metering (matches native `0.150`).
  static const double kSpotAeRadiusFrac = 0.150;

  /// Fixed logical-pixel radius for the AF focus indicator ring (unchanged).
  static const double kAfRingRadius = 26.0;

  /// Computes the UI metering range ring radius matching the native 0.150 short-edge radius.
  @visibleForTesting
  static double computeSpotAeRingRadius(Size previewSize) {
    final shortSide = math.min(previewSize.width, previewSize.height);
    return (shortSide * kSpotAeRadiusFrac).clamp(32.0, 120.0);
  }

  /// Round 208: Whether the outer AE spot-metering ring should be shown and draggable.
  /// Active in P (auto), Tv (shutter-priority), and Av (ISO-priority) modes;
  /// hidden only in full Manual (M) mode when both shutter and ISO are locked.
  @visibleForTesting
  static bool shouldShowAeRing({
    required int? manualShutterNs,
    required int? manualIso,
  }) =>
      !(manualShutterNs != null && manualIso != null);

  /// Round 204: All camera captures unconditionally use `InputMeteringMode.sceneAverage`
  /// for Restore (and Lock Restore for Projection). Tap-to-meter and EV adjustments are
  /// applied onto Projection exposure post-capture.
  @visibleForTesting
  static InputMeteringMode resolveCameraCaptureInputMeteringMode({
    required bool capturedWithFlash,
    required bool pointMeteringActive,
  }) {
    return InputMeteringMode.sceneAverage;
  }

  /// Round 205: Maps a normalized point in the portrait preview texture (`[0..1, 0..1]`) to the
  /// corresponding normalized point in the EXIF-oriented captured photo, accounting for front
  /// camera preview mirroring and physical device orientation (`0`/`90`/`180`/`270` deg CW).
  @visibleForTesting
  static Offset mapPreviewTextureNormToPhotoNorm(
    Offset texNorm, {
    required int deviceOrientationDeg,
    required bool isFrontCamera,
  }) {
    final x0 = (isFrontCamera ? (1.0 - texNorm.dx) : texNorm.dx).clamp(0.01, 0.99);
    final y0 = texNorm.dy.clamp(0.01, 0.99);
    final deg = ((deviceOrientationDeg % 360) + 360) % 360;
    switch (deg) {
      case 90:
        // Phone rotated 90 deg CW: portrait bottom-left (0,1) -> upright photo top-left (0,0).
        return Offset((1.0 - y0).clamp(0.01, 0.99), x0);
      case 180:
        return Offset((1.0 - x0).clamp(0.01, 0.99), (1.0 - y0).clamp(0.01, 0.99));
      case 270:
        // Phone rotated 90 deg CCW: portrait top-right (1,0) -> upright photo top-left (0,0).
        return Offset(y0, (1.0 - x0).clamp(0.01, 0.99));
      default:
        return Offset(x0, y0);
    }
  }

  /// Round 205: Picks a real local filesystem path (never a `content://` URI) for Rust FFI
  /// analysis (`estimateRawSnr`, `measureProjectionSpotMeterEv`). Returns `null` when callers
  /// must lease a readable copy via `StorageService.instance.acquireReadablePath`.
  @visibleForTesting
  static String? resolveLocalReadablePathForAnalysis({
    required String? preferredLocalPath,
    required String sourcePath,
  }) {
    if (preferredLocalPath != null &&
        preferredLocalPath.isNotEmpty &&
        !preferredLocalPath.startsWith('content://')) {
      return preferredLocalPath;
    }
    if (sourcePath.isNotEmpty && !sourcePath.startsWith('content://')) {
      return sourcePath;
    }
    return null;
  }

  /// Round 204: Combines post-capture projection spot-metering EV delta and capture-time EV
  /// adjustment onto the base projection exposure, clamped to the editor slider range `[-5, 5]`.
  @visibleForTesting
  static double computePostCaptureProjectionEv({
    required double baseProjectionEv,
    required double spotMeterDeltaEv,
    required double cameraEvOffset,
  }) {
    final sum = baseProjectionEv + spotMeterDeltaEv + cameraEvOffset;
    return sum.isFinite ? sum.clamp(-5.0, 5.0) : 0.0;
  }

  /// Round 204: Unified full-image SNR auto 1/4 (2x2) pixel binning resolver for camera RAWs.
  /// Resolution-agnostic and shadow-fraction-agnostic: whenever `defaultBinning` is Auto,
  /// `autoBinLowSnr` is enabled, the shot is RAW, and full-image `snrDb < 18.0 dB`, upgrades
  /// `original` to `bin2x2`.
  @visibleForTesting
  /// Round 207: Reference log-EV damped step solver mirroring Kotlin's continuous
  /// Tv (Shutter-Priority) / Av (ISO-Priority) closed-loop metering controller.
  /// Returns `(stepEv, newLastDir, enterHoldWindow)`.
  static ({double stepEv, int nextDir, bool enterHold}) computePriorityAeStep({
    required double targetLinY,
    required double measuredLinY,
    required double clippedFrac,
    required bool isSpotMode,
    required int lastDir,
    required int msSinceLastDir,
  }) {
    double errEv;
    if (measuredLinY >= 0.90 || clippedFrac > 0.10) {
      errEv = clippedFrac > 0.18 ? -1.5 : -1.0;
    } else if (measuredLinY <= 0.005) {
      errEv = 1.2;
    } else {
      errEv = math.log(targetLinY.clamp(0.015, 0.65) / measuredLinY) / math.ln2;
    }
    if (!isSpotMode && errEv > 0.0 && clippedFrac > 0.06) {
      return (stepEv: 0.0, nextDir: lastDir, enterHold: false);
    }
    final absErr = errEv.abs();
    if (absErr <= 0.12) {
      return (stepEv: 0.0, nextDir: lastDir, enterHold: false);
    }
    double stepEv;
    if (absErr > 1.2) {
      stepEv = (errEv * 0.80).clamp(-2.0, 2.0).toDouble();
    } else if (absErr > 0.5) {
      stepEv = (errEv * 0.68).clamp(-1.2, 1.2).toDouble();
    } else {
      stepEv = (errEv * 0.52).clamp(-0.45, 0.45).toDouble();
    }
    final dir = stepEv > 0 ? 1 : -1;
    final reversed = lastDir != 0 && dir != lastDir && msSinceLastDir < 2000;
    if (reversed) {
      stepEv *= 0.5;
      return (stepEv: stepEv, nextDir: dir, enterHold: true);
    }
    return (stepEv: stepEv, nextDir: dir, enterHold: false);
  }

  static PixelBinningMode resolveCameraCaptureBinning({
    required DefaultBinningPreference defaultBinning,
    required int width,
    required int height,
    required bool isRaw,
    required bool autoBinLowSnr,
    required double? snrDb,
  }) {
    final base = defaultBinning.resolveForImageSize(width, height);
    if (base == PixelBinningMode.original &&
        isRaw &&
        autoBinLowSnr &&
        snrDb != null &&
        snrDb.isFinite &&
        snrDb < AppSettings.kAutoBinLowSnrThresholdDb) {
      return PixelBinningMode.bin2x2;
    }
    return base;
  }

  @override
  State<CameraPage> createState() => _CameraPageState();
}

class _CameraPageState extends State<CameraPage> with WidgetsBindingObserver, TickerProviderStateMixin {
  CameraSessionInfo? _session;
  String? _cameraError;
  bool _opening = false;
  int _openSeq = 0;
  bool _capturing = false;
  bool _shutterFlash = false;

  static const double _paramBarHeight = 38.0;

  CameraAspectOption _aspect = CameraAspectOption.r3x4;
  bool _hasUserSelectedAspect = false;

  static CameraAspectOption _parseAspectOption(String raw) {
    return CameraAspectOption.values.firstWhere(
      (e) => e.name == raw,
      orElse: () => CameraAspectOption.r3x4,
    );
  }
  _ActiveParamPanel _activeParamPanel = _ActiveParamPanel.none;
  int _deviceOrientationDeg = 0;
  ui.Image? _deOverlayImage;
  int _deOverlayQuarterTurns = 0;
  int? _manualShutterNs;
  int? _shutterAnchorNs;
  double _shutterOffsetStops = 0.0;
  int _liveExposureNs = 10000000; // 1/100s default until first frame telemetry
  int? _manualIso;
  int? _isoAnchor;
  double _isoOffsetStops = 0.0;
  int _liveIso = 200; // default until first frame telemetry
  double? _manualLinkProduct; // optimistic local exposure product during slider drag
  String _meterStatus = 'ok'; // 'ok' | 'over_clamped' | 'under_clamped'
  double _meterDeltaEv = 0.0;
  int _lastShutterDragMs = 0;
  int _lastIsoDragMs = 0;
  CustomLensSlot? _activeCalibSlot;
  DefaultBinningPreference _defaultBinning = DefaultBinningPreference.auto12Mp;
  bool _cameraAutoBinLowSnr = true;
  int _evSteps = 0;
  ExportSettings _exportSettings = ExportService.defaultCameraSettings;

  List<FilmPreset> _presets = const [];
  FilmPreset? _selectedPreset;
  String? _defaultPresetId;
  bool _hasUserSelectedPreset = false;
  final ScrollController _lightplateScrollCtrl = ScrollController();
  double _lastLightplateCardWidth = 54.0;
  SpectralInitConfig? _workingSpectralConfig;
  List<LayerItem>? _workingLayers;
  PhotoLibraryItem? _latestItem;

  // AF/AE lock & split metering state
  _AfAeLockState _afAeState = _AfAeLockState.auto;
  Offset? _afNorm; // normalized [0..1, 0..1] inside preview
  Offset? _aeNorm; // normalized [0..1, 0..1] when split from AF
  bool _draggingAeRing = false;
  bool _draggingAfRing = false;
  final CameraLevelController _levelController = CameraLevelController();
  final ValueNotifier<CameraLevelSnapshot> _levelNotifier =
      ValueNotifier<CameraLevelSnapshot>(CameraLevelSnapshot.initial);
  DateTime? _lastRecordAngleTapAt;
  int _readyPreviewGeneration = -1;
  DateTime _lastSplitAeSend = DateTime.fromMillisecondsSinceEpoch(0);

  // Configurable sub-preview state (5-15 fps)
  Timer? _subPreviewTimer;
  int _subPreviewLoopToken = 0;
  bool _subPreviewBusy = false;
  ui.Image? _subPreviewImage;
  String? _cachedSubDocJson;
  FilmPreset? _cachedSubDocPreset;
  SpectralInitConfig? _cachedSubDocSpectral;
  List<LayerItem>? _cachedSubDocLayers;
  CameraAspectOption? _cachedSubDocAspect;
  int? _cachedSubDocDeg;
  CustomLensSlot? _cachedSubDocCalib;
  Size? _lastPreviewBoxSize;
  bool _captureExposedHapticFired = false;
  late int _subpreviewFps = (widget.subpreviewFps ?? 10).clamp(5, 15);
  late bool _swapPreviews = widget.swapPreviews ?? false;
  bool _hdrEnabled = true;
  int _hdrExtendStops = 6;
  String _antibandingMode = 'auto';
  CameraExportPixels _cameraExportPixels = CameraExportPixels.full;
  CameraFlashState _flashState = CameraFlashState.off;

  bool _pausedByLifecycle = false;
  bool _isLeftHanded = false;
  late final AnimationController _handedAnim;
  late final AnimationController _screenFillAnim;
  bool _screenFillLightActive = false;
  int _screenFillOpSeq = 0;
  int _lastScreenFillBrightnessSyncMs = 0;
  static bool _firstCalibPromptShownThisSession = false;
  static bool _askedWriteSettingsThisSession = false;

  bool get _isFrontCamera => _session?.isFront ?? false;
  bool get _useScreenFillLight => _isFrontCamera || (_session?.flashSource == 'screen');

  int get _subpreviewTargetShortSide => _swapPreviews ? 240 : 180;

  void _stopSubPreviewTimer() {
    _subPreviewLoopToken++;
    _subPreviewTimer?.cancel();
    _subPreviewTimer = null;
  }

  /// Maps normalized coordinates in the rendered preview box (`[0..1, 0..1]`) to exact
  /// normalized coordinates in the underlying preview texture, inverting `BoxFit.cover` cropping.
  Offset _boxNormToTextureNorm(Offset boxNorm, Size? boxSize) {
    final session = _session;
    final tw = session?.previewWidth.toDouble() ?? 0.0;
    final th = session?.previewHeight.toDouble() ?? 0.0;
    final bw = boxSize?.width ?? 0.0;
    final bh = boxSize?.height ?? 0.0;
    if (tw <= 0.0 || th <= 0.0 || bw <= 0.0 || bh <= 0.0) {
      return Offset(boxNorm.dx.clamp(0.01, 0.99), boxNorm.dy.clamp(0.01, 0.99));
    }
    final scale = math.max(bw / tw, bh / th);
    final scaledW = tw * scale;
    final scaledH = th * scale;
    final cropX = (scaledW - bw) * 0.5;
    final cropY = (scaledH - bh) * 0.5;
    final tx = ((cropX + boxNorm.dx * bw) / scaledW).clamp(0.01, 0.99);
    final ty = ((cropY + boxNorm.dy * bh) / scaledH).clamp(0.01, 0.99);
    return Offset(tx, ty);
  }

  Offset _boxNormToNativePoint(Offset boxNorm, Size? boxSize) {
    final tex = _boxNormToTextureNorm(boxNorm, boxSize);
    return Offset(_isFrontCamera ? (1.0 - tex.dx) : tex.dx, tex.dy);
  }

  @override
  void initState() {
    super.initState();
    _handedAnim = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 280),
    );
    _screenFillAnim = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 1000),
      reverseDuration: const Duration(milliseconds: 1000),
    )..addListener(_onScreenFillAnimTick);
    WidgetsBinding.instance.addObserver(this);
    _latestItem = widget.latestItem;
    if (!widget.enableNativeCamera && widget.initialSessionForTest != null) {
      _session = widget.initialSessionForTest;
    }
    _deviceOrientationDeg = widget.initialDeviceOrientationDeg;
    _deOverlayImage = widget.doubleExposureOverlayImage;
    if (_deOverlayImage != null) {
      final isLand = _deOverlayImage!.width > _deOverlayImage!.height;
      _deOverlayQuarterTurns = CameraPage.resolveDoubleExposureQuarterTurns(
        isLandscapePhoto: isLand,
        deviceOrientationDeg: _deviceOrientationDeg,
        lastQuarterTurns: isLand ? 1 : 0,
      );
    }
    ExportQueueService.instance.setCameraActive(true);
    CameraBridge.instance.onAfAeUnlocked = _handleNativeAfAeUnlocked;
    CameraBridge.instance.onCaptureExposed = _handleNativeCaptureExposed;
    CameraBridge.instance.onOrientationChanged = _handleNativeOrientationChanged;
    CameraBridge.instance.onGravityChanged = _handleNativeGravityChanged;
    CameraBridge.instance.onPreviewFirstFrame = _handleNativePreviewFirstFrame;
    CameraBridge.instance.onExposureMeterTelemetry = _handleNativeExposureMeterTelemetry;
    CameraBridge.instance.onVolumeShutterRelease = _handleVolumeShutterRelease;
    CameraBridge.instance.onFlashStateChanged = _handleFlashStateChanged;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(CameraBridge.instance.setVolumeShutterEnabled(true));
    }
    _initDataAndCamera();
  }

  @override
  void didUpdateWidget(covariant CameraPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.subpreviewFps != null) {
      final nextFps = widget.subpreviewFps!.clamp(5, 15);
      if (nextFps != _subpreviewFps) {
        _subpreviewFps = nextFps;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(
            CameraBridge.instance.setSubpreviewFps(
              _subpreviewFps,
              targetShortSide: _subpreviewTargetShortSide,
            ),
          );
          if (_subPreviewTimer != null) {
            _startSubPreviewTimer();
          }
        }
      }
    }
    if (widget.swapPreviews != null && widget.swapPreviews != _swapPreviews) {
      _swapPreviews = widget.swapPreviews!;
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(
          CameraBridge.instance.setSubpreviewFps(
            _subpreviewFps,
            targetShortSide: _subpreviewTargetShortSide,
          ),
        );
      }
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    if (CameraPage.shouldCloseCameraForLifecycle(state)) {
      if (!_pausedByLifecycle) {
        _pausedByLifecycle = true;
        _stopSubPreviewTimer();
        _subPreviewBusy = false;
        unawaited(_endScreenFillLightIllumination(immediate: true));
        ExportQueueService.instance.setCameraActive(false, deferUnthrottle: widget.enableNativeCamera && Platform.isAndroid);
        unawaited(CameraBridge.instance.setVolumeShutterEnabled(false));
        unawaited(CameraBridge.instance.closeCamera());
      }
    } else if (state == AppLifecycleState.resumed && _pausedByLifecycle) {
      _pausedByLifecycle = false;
      ExportQueueService.instance.setCameraActive(true);
      unawaited(_reopenCameraAfterResume());
    }
  }

  Future<void> _reopenCameraAfterResume({bool force = false}) async {
    if (!mounted || !widget.enableNativeCamera || !Platform.isAndroid) return;
    if (_opening && !force) return;
    final mySeq = ++_openSeq;
    CameraBridge.instance.onExposureMeterTelemetry = _handleNativeExposureMeterTelemetry;
    final prevLensId = _session?.activeLensId;
    _subPreviewImage?.dispose();
    setState(() {
      _opening = true;
      _readyPreviewGeneration = -1;
      _subPreviewImage = null;
    });
    try {
      final customLenses = await CameraLensCalibrationStore.instance.load();
      await CameraBridge.instance.setCustomLenses(customLenses);
      await CameraBridge.instance.setSubpreviewFps(
        _subpreviewFps,
        targetShortSide: _subpreviewTargetShortSide,
      );
      await CameraBridge.instance.setAntibandingMode(_antibandingMode);
      // If calibrated lenses changed and the previous lens ID is no longer present,
      // pass null so native opens the fresh primary 1x lens cleanly.
      final hasPrevLens = prevLensId != null &&
          (customLenses == null ||
              customLenses.isEmpty ||
              customLenses.any((s) => s.id == prevLensId || s.candidateId == prevLensId));
      final info = await CameraBridge.instance.openCamera(
        lensId: hasPrevLens ? prevLensId : null,
      );
      if (!mounted || mySeq != _openSeq) return;
      setState(() {
        _session = info;
        _opening = false;
        _cameraError = null;
        _manualShutterNs = null;
        _shutterAnchorNs = null;
        _shutterOffsetStops = 0.0;
        _manualIso = null;
        _isoAnchor = null;
        _isoOffsetStops = 0.0;
        _manualLinkProduct = null;
        _evSteps = 0;
        _meterStatus = 'ok';
        _meterDeltaEv = 0.0;
        _activeParamPanel = _ActiveParamPanel.none;
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _draggingAeRing = false;
        _draggingAfRing = false;
        _flashState = CameraFlashState.off;
      });
      unawaited(CameraBridge.instance.setVolumeShutterEnabled(true));
      unawaited(_refreshActiveCalibSlot());
      _startSubPreviewTimer();
    } catch (e) {
      if (!mounted || mySeq != _openSeq) return;
      if (e is PlatformException && e.code == 'CANCELLED') {
        setState(() => _opening = false);
        return;
      }
      setState(() {
        _opening = false;
        _cameraError = e.toString();
      });
    }
  }

  @override
  void dispose() {
    _screenFillOpSeq++;
    _screenFillLightActive = false;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(CameraBridge.instance.setScreenFillLightBrightness(restore: true));
    }
    _lightplateScrollCtrl.dispose();
    _handedAnim.dispose();
    _levelNotifier.dispose();
    _screenFillAnim.removeListener(_onScreenFillAnimTick);
    _screenFillAnim.dispose();
    WidgetsBinding.instance.removeObserver(this);
    _stopSubPreviewTimer();
    _subPreviewImage?.dispose();
    if (CameraBridge.instance.onAfAeUnlocked == _handleNativeAfAeUnlocked) {
      CameraBridge.instance.onAfAeUnlocked = null;
    }
    if (CameraBridge.instance.onCaptureExposed == _handleNativeCaptureExposed) {
      CameraBridge.instance.onCaptureExposed = null;
    }
    if (CameraBridge.instance.onOrientationChanged == _handleNativeOrientationChanged) {
      CameraBridge.instance.onOrientationChanged = null;
    }
    if (CameraBridge.instance.onGravityChanged == _handleNativeGravityChanged) {
      CameraBridge.instance.onGravityChanged = null;
    }
    if (CameraBridge.instance.onPreviewFirstFrame == _handleNativePreviewFirstFrame) {
      CameraBridge.instance.onPreviewFirstFrame = null;
    }
    if (CameraBridge.instance.onExposureMeterTelemetry == _handleNativeExposureMeterTelemetry) {
      CameraBridge.instance.onExposureMeterTelemetry = null;
    }
    if (CameraBridge.instance.onVolumeShutterRelease == _handleVolumeShutterRelease) {
      CameraBridge.instance.onVolumeShutterRelease = null;
    }
    if (CameraBridge.instance.onFlashStateChanged == _handleFlashStateChanged) {
      CameraBridge.instance.onFlashStateChanged = null;
    }
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(CameraBridge.instance.setVolumeShutterEnabled(false));
    }
    ExportQueueService.instance.setCaptureInProgress(false);
    ExportQueueService.instance.setCameraActive(false, deferUnthrottle: widget.enableNativeCamera && Platform.isAndroid);
    if (widget.enableNativeCamera && Platform.isAndroid) {
      final gen = _session?.sessionGeneration;
      if (gen != null && gen > 0) {
        unawaited(CameraBridge.instance.closeCamera(expectedGeneration: gen));
      } else {
        unawaited(CameraBridge.instance.closeCamera());
      }
    }
    _deOverlayImage?.dispose();
    _deOverlayImage = null;
    _deOverlayQuarterTurns = 0;
    super.dispose();
  }

  void _handleNativeOrientationChanged(int deg) {
    if (!mounted || deg == _deviceOrientationDeg) return;
    setState(() {
      _deviceOrientationDeg = deg;
      if (_deOverlayImage != null) {
        _deOverlayQuarterTurns = CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: _deOverlayImage!.width > _deOverlayImage!.height,
          deviceOrientationDeg: deg,
          lastQuarterTurns: _deOverlayQuarterTurns,
        );
      }
    });
  }

  /// Pure gate helper: keep black veil active whenever a camera open/lens-switch
  /// transition is in progress OR the new session generation has not produced its first frame.
  static bool shouldShowPreviewBlackGate({
    required bool enableNativeCamera,
    required bool opening,
    required int readyGeneration,
    required int sessionGeneration,
  }) {
    if (!enableNativeCamera) return false;
    return opening || readyGeneration < sessionGeneration;
  }

  /// Pure helper: telemetry fallback must NEVER lift the black gate while `_opening` is true,
  /// otherwise in-flight telemetry from the outgoing lens flashes the old frame during lens switch.
  static bool shouldAllowTelemetryFallback({
    required bool opening,
    required int readyGeneration,
    required int sessionGeneration,
  }) {
    return !opening && sessionGeneration > 0 && readyGeneration < sessionGeneration;
  }

  void _handleNativeExposureMeterTelemetry(
    int exposureNs,
    int iso,
    String meterStatus,
    double meterDeltaEv,
  ) {
    if (!mounted) return;
    final sessGen = _session?.sessionGeneration ?? 0;
    if (shouldAllowTelemetryFallback(
      opening: _opening,
      readyGeneration: _readyPreviewGeneration,
      sessionGeneration: sessGen,
    )) {
      setState(() => _readyPreviewGeneration = sessGen);
    }
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    final shutterLocked = _manualShutterNs != null;
    final isoLocked = _manualIso != null;
    var nextExp = _liveExposureNs;
    var nextIso = _liveIso;
    var nextStatus = 'ok';
    var nextDeltaEv = 0.0;
    if (!shutterLocked && !isoLocked) {
      // Auto (P): update both live exposure & ISO.
      if (exposureNs > 0) nextExp = exposureNs;
      if (iso > 0) nextIso = iso;
    } else if (shutterLocked && !isoLocked) {
      // Shutter-Priority (Tv): never overwrite locked shutter; update free ISO from closed-loop meter.
      if (iso > 0 && (nowMs - _lastShutterDragMs) >= 250) {
        nextIso = iso;
      }
      nextStatus = meterStatus;
      nextDeltaEv = meterDeltaEv;
    } else if (!shutterLocked && isoLocked) {
      // ISO-Priority (Av): never overwrite locked ISO; update free shutter from closed-loop meter.
      if (exposureNs > 0 && (nowMs - _lastIsoDragMs) >= 250) {
        nextExp = exposureNs;
      }
      nextStatus = meterStatus;
      nextDeltaEv = meterDeltaEv;
    } else {
      // Full Manual (M): keep both locked values; only update live meter deviation.
      nextStatus = meterStatus;
      nextDeltaEv = meterDeltaEv;
    }
    if (nextExp == _liveExposureNs &&
        nextIso == _liveIso &&
        nextStatus == _meterStatus &&
        (nextDeltaEv - _meterDeltaEv).abs() < 0.05) {
      return;
    }
    setState(() {
      _liveExposureNs = nextExp;
      _liveIso = nextIso;
      _meterStatus = nextStatus;
      _meterDeltaEv = nextDeltaEv;
    });
  }

  void _fireCaptureCompleteHaptic() {
    if (_captureExposedHapticFired) return;
    _captureExposedHapticFired = true;
    // Distinct capture-complete haptic cue for blind shooting, synchronized with shutter release.
    HapticFeedback.mediumImpact();
    Future<void>.delayed(const Duration(milliseconds: 65), () {
      HapticFeedback.selectionClick();
    });
  }

  void _handleNativeCaptureExposed() {
    ExportQueueService.instance.setCaptureInProgress(false);
    if (!mounted) return;
    if (_screenFillLightActive && _capturing) {
      unawaited(_endScreenFillLightIllumination());
    }
    if (_capturing) {
      _fireCaptureCompleteHaptic();
      setState(() => _capturing = false);
    }
  }

  void _handleNativeAfAeUnlocked() {
    if (!mounted) return;
    if (_afAeState == _AfAeLockState.tapTemporary) {
      setState(() {
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _flashState = CameraFlashState.off;
      });
    }
  }

  Future<void> _initDataAndCamera() async {
    final settingsFuture = ExportService.instance.loadCameraSettings(
      overrideFile: widget.cameraExportSettingsOverrideFile,
    );
    final presetsFuture = PresetStore.instance.loadPresets(
      overrideFile: widget.presetStoreOverrideFile,
    );
    final customLensesFuture = (widget.enableNativeCamera && Platform.isAndroid)
        ? CameraLensCalibrationStore.instance.load()
        : Future<List<CustomLensSlot>?>.value(null);
    final appSettingsFuture = AppSettingsStore.instance
        .load(overrideFile: widget.appSettingsOverrideFile)
        .catchError((_) => AppSettings.defaults());
    final loadedSettings = await settingsFuture;
    final loadedPresets = await presetsFuture;
    final appSettings = await appSettingsFuture;
    if (!mounted) return;

    final nextFps = (widget.subpreviewFps ?? appSettings.cameraSubpreviewFps).clamp(5, 15);
    final nextSwap = widget.swapPreviews ?? appSettings.swapCameraPreviews;
    final fpsChanged = nextFps != _subpreviewFps;
    final initialPreset = _resolveDefaultPreset(appSettings.cameraDefaultPresetId, loadedPresets);
    setState(() {
      _defaultBinning = appSettings.defaultBinning;
      _cameraAutoBinLowSnr = appSettings.cameraAutoBinLowSnr;
      _subpreviewFps = nextFps;
      _swapPreviews = nextSwap;
      _hdrEnabled = appSettings.cameraHdrEnabled;
      _hdrExtendStops = appSettings.cameraHdrStops.clamp(1, 10);
      _antibandingMode = appSettings.cameraAntibandingMode;
      _cameraExportPixels = appSettings.cameraExportPixels;
      if (!_hasUserSelectedAspect) {
        _aspect = _parseAspectOption(appSettings.cameraAspectRatio);
      }
      _exportSettings = loadedSettings;
      _presets = loadedPresets;
      _defaultPresetId = initialPreset.id;
      if (!_hasUserSelectedPreset) {
        _selectedPreset = initialPreset;
        _workingSpectralConfig = initialPreset.presetKind == FilmPresetKind.style
            ? initialPreset.spectralInitConfig
            : null;
        _workingLayers = null;
      }
    });
    _scheduleCenterSelectedLightplate();
    if (fpsChanged && widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(
        CameraBridge.instance.setSubpreviewFps(
          _subpreviewFps,
          targetShortSide: _subpreviewTargetShortSide,
        ),
      );
      if (_subPreviewTimer != null) {
        _startSubPreviewTimer();
      }
    }

    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    final mySeq = ++_openSeq;
    setState(() => _opening = true);
    final ok = await CameraBridge.instance.requestPermissions(
      includeLocation: _exportSettings.keepGps,
    );
    if (!mounted) return;
    if (!ok) {
      final l10n = AppLocalizations.of(context);
      setState(() {
        _opening = false;
        _cameraError = l10n?.cameraPermissionDenied ?? 'Camera permission required';
      });
      return;
    }
    try {
      final customLenses = await customLensesFuture;
      await CameraBridge.instance.setCustomLenses(customLenses);
      await CameraBridge.instance.setSubpreviewFps(
        _subpreviewFps,
        targetShortSide: _subpreviewTargetShortSide,
      );
      await CameraBridge.instance.setAntibandingMode(_antibandingMode);
      final info = await CameraBridge.instance.openCamera();
      if (!mounted) return;
      setState(() {
        _session = info;
        _opening = false;
        _cameraError = null;
      });
      _startSubPreviewTimer();
      if (customLenses == null && !_firstCalibPromptShownThisSession) {
        _firstCalibPromptShownThisSession = true;
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            unawaited(_promptAndRunInPlaceCalibration());
          }
        });
      }
    } catch (e) {
      if (!mounted || mySeq != _openSeq) return;
      if (e is PlatformException && e.code == 'CANCELLED') {
        setState(() => _opening = false);
        return;
      }
      setState(() {
        _opening = false;
        _cameraError = e.toString();
      });
    }
  }

  Future<void> _promptAndRunInPlaceCalibration() async {
    if (!mounted || !widget.enableNativeCamera || !Platform.isAndroid) return;
    final isZh = Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');
    unawaited(CameraBridge.instance.setVolumeShutterEnabled(false));
    final confirmed = await showDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (ctx) => AlertDialog(
        title: Text(isZh ? '建议进行首次镜头校准' : 'First-Time Lens Calibration'),
        content: Text(
          isZh
              ? '未检测到本机镜头校准记录。请将相机对准明亮、清晰、色彩自然丰富的区域并保持手机不动，点击确定后将自动完成所有镜头（含前置）的识别与校准，完成后会自动重新打开相机。'
              : 'No lens calibration record was found for this device. Please aim the camera at a bright, sharp, naturally colorful scene and hold steady. Tap Confirm to auto-calibrate all lenses (including front) in place and reopen the camera automatically.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(isZh ? '稍后再说' : 'Later'),
          ),
          FilledButton(
            key: const ValueKey<String>('camera_first_calib_confirm_btn'),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: Text(isZh ? '确定' : 'Confirm'),
          ),
        ],
      ),
    );
    if (!mounted) return;
    if (confirmed != true) {
      unawaited(CameraBridge.instance.setVolumeShutterEnabled(true));
      return;
    }

    // Pause live sub-preview timer during in-place calibration
    _stopSubPreviewTimer();
    _subPreviewBusy = false;

    var cancelRequested = false;
    double progress = 0.02;
    String statusText = isZh ? '正在准备自动校准，请保持手机稳定...' : 'Preparing auto-calibration, please hold steady...';
    void Function(void Function())? dialogSetState;

    // Show non-dismissible progress modal in place (no page switch)
    final dialogFuture = showDialog<void>(
      context: context,
      barrierDismissible: false,
      builder: (ctx) => PopScope(
        canPop: false,
        child: StatefulBuilder(
          builder: (ctx, setModalState) {
            dialogSetState = setModalState;
            return AlertDialog(
              title: Text(isZh ? '正在自动校准镜头' : 'Auto-Calibrating Lenses'),
              content: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  LinearProgressIndicator(value: progress.clamp(0.0, 1.0)),
                  const SizedBox(height: 12),
                  Text(
                    statusText,
                    style: const TextStyle(fontSize: 13),
                  ),
                  const SizedBox(height: 6),
                  Text(
                    isZh
                        ? '请保持对准明亮、色彩自然的区域，全过程约需数十秒。'
                        : 'Please keep aiming at a bright, colorful scene. This takes a few dozen seconds.',
                    style: TextStyle(
                      fontSize: 11.5,
                      color: Theme.of(ctx).colorScheme.onSurfaceVariant,
                    ),
                  ),
                ],
              ),
              actions: [
                TextButton(
                  onPressed: () {
                    cancelRequested = true;
                    setModalState(() {
                      statusText = isZh ? '正在取消...' : 'Cancelling...';
                    });
                  },
                  child: Text(isZh ? '取消' : 'Cancel'),
                ),
              ],
            );
          },
        ),
      ),
    );

    CameraAutoCalibrationResult? calibRes;
    try {
      calibRes = await CameraAutoCalibrator.run(
        isZh: isZh,
        isCancelled: () => cancelRequested || !mounted,
        onProgress: (p, msg) {
          progress = p;
          statusText = msg;
          dialogSetState?.call(() {});
        },
      );
    } catch (_) {
      // Ignore and safely reopen camera below
    } finally {
      if (mounted && Navigator.of(context, rootNavigator: false).canPop()) {
        Navigator.of(context, rootNavigator: false).pop();
      }
      await dialogFuture.catchError((_) {});
    }
    if (!mounted) return;

    // Automatically reopen camera once so the newly calibrated lenses take effect immediately
    await _reopenCameraAfterResume();
    if (!mounted) return;
    if (calibRes != null && !calibRes.cancelled && calibRes.recommendedSlots.isNotEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            isZh
                ? '镜头校准完成，已自动应用 ${calibRes.recommendedSlots.length} 个镜头'
                : 'Calibration complete: applied ${calibRes.recommendedSlots.length} lenses',
          ),
        ),
      );
    }
  }

  void _startSubPreviewTimer() {
    _stopSubPreviewTimer();
    final token = _subPreviewLoopToken;
    _scheduleNextSubPreview(token, Duration.zero);
  }

  void _scheduleNextSubPreview(int token, Duration delay) {
    if (!mounted || token != _subPreviewLoopToken) return;
    _subPreviewTimer?.cancel();
    _subPreviewTimer = Timer(delay, () {
      if (!mounted || token != _subPreviewLoopToken) return;
      unawaited(_runSubPreviewIteration(token));
    });
  }

  Future<void> _runSubPreviewIteration(int token) async {
    final targetMs = (1000 / _subpreviewFps.clamp(5, 15)).round().clamp(50, 1000);
    final sw = Stopwatch()..start();
    await _tickSubPreview();
    sw.stop();
    if (!mounted || token != _subPreviewLoopToken) return;
    final remainMs = (targetMs - sw.elapsedMilliseconds).clamp(4, targetMs);
    _scheduleNextSubPreview(token, Duration(milliseconds: remainMs));
  }

  String _getCachedSubPreviewDocJson() {
    final calibSlot = _activeCalibSlot;
    if (_cachedSubDocJson != null &&
        identical(_cachedSubDocPreset, _selectedPreset) &&
        identical(_cachedSubDocSpectral, _workingSpectralConfig) &&
        identical(_cachedSubDocLayers, _workingLayers) &&
        _cachedSubDocAspect == _aspect &&
        _cachedSubDocDeg == _deviceOrientationDeg &&
        identical(_cachedSubDocCalib, calibSlot)) {
      return _cachedSubDocJson!;
    }
    var doc = _buildDocumentForCurrentSelection();
    if (calibSlot != null && calibSlot.hasCalibrationOverrides) {
      doc = doc.copyWith(
        input: doc.input.copyWith(
          exposureEv: (doc.input.exposureEv + calibSlot.exposureBiasEv).clamp(-3.0, 3.0),
          highlights: (doc.input.highlights + calibSlot.highlightsBias).clamp(-1.0, 1.0),
          shadows: (doc.input.shadows + calibSlot.shadowsBias).clamp(-1.0, 1.0),
        ),
      );
    }
    final json = doc.toJsonString();
    _cachedSubDocJson = json;
    _cachedSubDocPreset = _selectedPreset;
    _cachedSubDocSpectral = _workingSpectralConfig;
    _cachedSubDocLayers = _workingLayers;
    _cachedSubDocAspect = _aspect;
    _cachedSubDocDeg = _deviceOrientationDeg;
    _cachedSubDocCalib = calibSlot;
    return json;
  }

  Future<void> _tickSubPreview() async {
    if (!mounted || !widget.enableNativeCamera || !Platform.isAndroid) return;
    if (_subPreviewBusy || _capturing || _session == null || _pausedByLifecycle) return;
    _subPreviewBusy = true;
    try {
      final raw = await CameraBridge.instance
          .grabSubpreviewFrame()
          .timeout(const Duration(seconds: 2), onTimeout: () => null);
      if (raw == null || !mounted || _capturing) return;
      if (_manualShutterNs == null &&
          _manualIso == null &&
          raw.exposureNs != null &&
          raw.exposureNs! > 0 &&
          raw.exposureNs != _liveExposureNs) {
        setState(() => _liveExposureNs = raw.exposureNs!);
      }
      final docJson = _getCachedSubPreviewDocJson();
      final rendered = await CameraSubpreviewWorker.instance
          .renderCameraSubpreviewRgba(
            rgba: raw.rgba,
            width: raw.width,
            height: raw.height,
            docJson: docJson,
          )
          .timeout(const Duration(seconds: 4), onTimeout: () => null);
      if (rendered == null || !mounted) return;
      final completer = Completer<ui.Image>();
      ui.decodeImageFromPixels(
        rendered.bytes,
        rendered.width,
        rendered.height,
        ui.PixelFormat.rgba8888,
        (img) {
          if (!completer.isCompleted) completer.complete(img);
        },
      );
      final img = await completer.future.timeout(const Duration(seconds: 2));
      if (!mounted) {
        img.dispose();
        return;
      }
      setState(() {
        _subPreviewImage?.dispose();
        _subPreviewImage = img;
      });
    } catch (_) {
    } finally {
      _subPreviewBusy = false;
    }
  }

  FilmPreset _resolveDefaultPreset(String? savedDefaultId, List<FilmPreset> presets) {
    if (savedDefaultId != null && savedDefaultId.isNotEmpty) {
      for (final p in presets) {
        if (p.id == savedDefaultId) return p;
      }
    }
    for (final p in presets) {
      if (p.id == PresetStore.builtinHighContrastFilmId) return p;
    }
    if (presets.isNotEmpty) return presets.first;
    final defaultFilmCfg = SpectralInitConfig.filmDefaults();
    return FilmPreset(
      id: PresetStore.builtinHighContrastFilmId,
      name: 'Film',
      createdAtMs: 0,
      presetKind: FilmPresetKind.style,
      spectralInitConfig: defaultFilmCfg,
      layers: synthesizeLayersFromConfig(defaultFilmCfg, collapsed: true),
    );
  }

  void _scheduleCenterSelectedLightplate({int retries = 2}) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final selectedId = _selectedPreset?.id;
      if (selectedId == null || _presets.isEmpty) return;
      if (!_lightplateScrollCtrl.hasClients ||
          !_lightplateScrollCtrl.position.hasContentDimensions) {
        if (retries > 0) {
          _scheduleCenterSelectedLightplate(retries: retries - 1);
        }
        return;
      }
      final idx = _presets.indexWhere((p) => p.id == selectedId);
      if (idx < 0) return;
      final pos = _lightplateScrollCtrl.position;
      const startPadding = 12.0;
      const separatorWidth = 8.0;
      final itemW = _lastLightplateCardWidth;
      final itemCenter = startPadding + idx * (itemW + separatorWidth) + itemW * 0.5;
      final target = (itemCenter - pos.viewportDimension * 0.5)
          .clamp(pos.minScrollExtent, pos.maxScrollExtent);
      _lightplateScrollCtrl.jumpTo(target);
    });
  }

  void _selectPreset(FilmPreset preset) {
    HapticFeedback.selectionClick();
    final defaultCfg =
        preset.presetKind == FilmPresetKind.style ? preset.spectralInitConfig : null;
    setState(() {
      _hasUserSelectedPreset = true;
      _selectedPreset = preset;
      _workingSpectralConfig = defaultCfg;
      _workingLayers = null;
    });
  }

  void _setDefaultPreset(FilmPreset preset) {
    HapticFeedback.mediumImpact();
    setState(() {
      _defaultPresetId = preset.id;
    });
    unawaited(
      AppSettingsStore.instance
          .update(
            (s) => s.copyWith(cameraDefaultPresetId: preset.id),
            overrideFile: widget.appSettingsOverrideFile,
          )
          .then<void>((_) {}, onError: (_) {}),
    );
  }

  void _onRibbonKeypointMoved(String keypointId, double wavelengthNm) {
    final preset = _selectedPreset;
    final cur = _workingSpectralConfig;
    if (preset == null || preset.presetKind != FilmPresetKind.style || cur == null) {
      return;
    }
    var changed = false;
    final nextKps = cur.keypoints.map((kp) {
      if (kp.id == keypointId && kp.kind == SpectralPointKind.sense) {
        final clamped = wavelengthNm.clamp(380.0, 780.0).toDouble();
        if ((clamped - kp.wavelengthNm).abs() > 1e-4) {
          changed = true;
          return kp.copyWith(wavelengthNm: clamped);
        }
      }
      return kp;
    }).toList();
    if (!changed) return;
    final nextCfg = cur.copyWith(keypoints: nextKps);
    final synthesized = synthesizeLayersFromConfig(nextCfg);
    setState(() {
      _workingSpectralConfig = nextCfg;
      _workingLayers = synthesized;
    });
  }

  void _onRibbonKeypointReset(String keypointId) {
    final preset = _selectedPreset;
    final baseCfg = preset?.spectralInitConfig;
    final cur = _workingSpectralConfig;
    if (preset == null ||
        preset.presetKind != FilmPresetKind.style ||
        baseCfg == null ||
        cur == null) {
      return;
    }
    SpectralKeypoint? defaultKp;
    for (final kp in baseCfg.keypoints) {
      if (kp.id == keypointId && kp.kind == SpectralPointKind.sense) {
        defaultKp = kp;
        break;
      }
    }
    if (defaultKp == null) return;
    final nextKps = cur.keypoints.map((kp) {
      if (kp.id == keypointId && kp.kind == SpectralPointKind.sense) {
        return kp.copyWith(wavelengthNm: defaultKp!.wavelengthNm);
      }
      return kp;
    }).toList();
    final nextCfg = cur.copyWith(keypoints: nextKps);
    final isBackToDefault = nextCfg == baseCfg;
    setState(() {
      _workingSpectralConfig = nextCfg;
      _workingLayers = isBackToDefault ? null : synthesizeLayersFromConfig(nextCfg);
    });
  }

  EditDocument _buildDocumentForCurrentSelection({
    int? deviceOrientationDeg,
    PixelBinningMode? pixelBinning,
    OutputColorSpace? outputColorSpace,
    InputMeteringMode? inputMeteringMode,
  }) {
    var doc = EditDocument.defaults(
      pixelBinning: pixelBinning ?? PixelBinningMode.original,
    );
    final preset = _selectedPreset;
    if (preset != null) {
      final effectiveSpectral = preset.presetKind == FilmPresetKind.style
          ? (_workingSpectralConfig ?? preset.spectralInitConfig)
          : null;
      final isStylePreset = effectiveSpectral != null;
      doc = doc.copyWith(
        layers: _workingLayers ?? preset.layers,
        imagingInitialized: !isStylePreset,
        spectralInit: isStylePreset ? effectiveSpectral : doc.spectralInit,
        input: preset.inputLumaCurve != null
            ? doc.input.copyWith(lumaCurve: preset.inputLumaCurve)
            : doc.input,
        print: preset.dynamicRangeStops != null
            ? doc.print.copyWith(dynamicRangeStops: preset.dynamicRangeStops)
            : doc.print,
      );
    }
    if (inputMeteringMode != null) {
      doc = doc.copyWith(
        input: doc.input.copyWith(autoExposureMode: inputMeteringMode),
      );
    }
    // Apply aspect ratio crop relative to sensor orientation + physical device orientation
    final deg = deviceOrientationDeg ?? _deviceOrientationDeg;
    final (cl, ct, cw, ch) = _cropForAspect(_aspect, deg);
    doc = doc.copyWith(
      print: doc.print.copyWith(
        cropLeft: cl,
        cropTop: ct,
        cropWidth: cw,
        cropHeight: ch,
        outputColorSpace: outputColorSpace ?? doc.print.outputColorSpace,
      ),
    );
    return doc;
  }

  (double, double, double, double) _cropForAspect(CameraAspectOption opt, int deviceDeg) {
    final isLand = deviceDeg == 90 || deviceDeg == 270;
    final nativeAspect = isLand ? (4.0 / 3.0) : (3.0 / 4.0);
    final target = opt.effectiveRatioForOrientation(deviceDeg);
    if ((target - nativeAspect).abs() < 0.01) {
      return (0.0, 0.0, 1.0, 1.0);
    }
    if (target > nativeAspect) {
      final h = (nativeAspect / target).clamp(0.1, 1.0);
      return (0.0, (1.0 - h) * 0.5, 1.0, h);
    } else {
      final w = (target / nativeAspect).clamp(0.1, 1.0);
      return ((1.0 - w) * 0.5, 0.0, w, 1.0);
    }
  }

  void _handleVolumeShutterRelease() {
    if (!mounted || _pausedByLifecycle || _opening) return;
    final route = ModalRoute.of(context);
    if (route != null && !route.isCurrent) return;
    unawaited(_capturePhoto());
  }

  Future<void> _switchLens(CameraLensInfo lens) async {
    if (_session?.activeLensId == lens.id || _opening) return;
    if (_screenFillLightActive || _screenFillAnim.value > 0.0) {
      unawaited(_endScreenFillLightIllumination(immediate: true));
    }
    _subPreviewImage?.dispose();
    setState(() {
      _opening = true;
      _readyPreviewGeneration = -1;
      _subPreviewImage = null;
    });
    try {
      final info = await CameraBridge.instance.switchLens(lens.id);
      if (!mounted) return;
      setState(() {
        _session = info;
        _opening = false;
        // Round 205: Reset all per-lens manual capture parameters to defaults on lens switch.
        _manualShutterNs = null;
        _shutterAnchorNs = null;
        _shutterOffsetStops = 0.0;
        _manualIso = null;
        _isoAnchor = null;
        _isoOffsetStops = 0.0;
        _manualLinkProduct = null;
        _evSteps = 0;
        _activeParamPanel = _ActiveParamPanel.none;
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _draggingAeRing = false;
        _draggingAfRing = false;
        _flashState = CameraFlashState.off;
      });
      _syncLevelContext();
      unawaited(_refreshActiveCalibSlot());
    } catch (_) {
      if (mounted) setState(() => _opening = false);
    }
  }

  void _onScreenFillAnimTick() {
    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    final val = Curves.easeInOutCubic.transform(_screenFillAnim.value);
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    if (val <= 0.001 && _screenFillAnim.status == AnimationStatus.dismissed) {
      _lastScreenFillBrightnessSyncMs = nowMs;
      unawaited(CameraBridge.instance.setScreenFillLightBrightness(restore: true));
      return;
    }
    if (val >= 0.999 && _screenFillAnim.status == AnimationStatus.completed) {
      _lastScreenFillBrightnessSyncMs = nowMs;
      unawaited(CameraBridge.instance.setScreenFillLightBrightness(level: 1.0));
      return;
    }
    if (nowMs - _lastScreenFillBrightnessSyncMs >= 36) {
      _lastScreenFillBrightnessSyncMs = nowMs;
      unawaited(CameraBridge.instance.setScreenFillLightBrightness(level: val));
    }
  }

  Future<void> _ensureScreenFillBrightnessPermission() async {
    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    if (_askedWriteSettingsThisSession) return;
    final canWrite = await CameraBridge.instance.canWriteSystemSettings();
    if (canWrite || !mounted) return;
    _askedWriteSettingsThisSession = true;
    final l10n = AppLocalizations.of(context);
    final title = l10n?.cameraScreenFillPermTitle ?? 'System Brightness Permission';
    final body = l10n?.cameraScreenFillPermBody ??
        'Front screen fill-light uses the Modify System Settings permission to boost display brightness to maximum while illuminating and restore it automatically afterward.';
    final grantLabel = l10n?.cameraScreenFillPermGrant ?? 'Grant';
    final skipLabel = l10n?.cameraScreenFillPermSkip ?? 'Skip';
    final wantGrant = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: Text(body),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(skipLabel),
          ),
          FilledButton(
            onPressed: () => Navigator.of(ctx).pop(true),
            child: Text(grantLabel),
          ),
        ],
      ),
    );
    if (wantGrant == true && mounted) {
      await CameraBridge.instance.requestWriteSystemSettingsPermission();
    }
  }

  Future<bool> _beginScreenFillLightIllumination() async {
    final seq = ++_screenFillOpSeq;
    _screenFillLightActive = true;
    try {
      await _screenFillAnim.forward().orCancel;
    } on TickerCanceled {
      return false;
    }
    if (!mounted || seq != _screenFillOpSeq || !_screenFillLightActive) {
      return false;
    }
    if (widget.enableNativeCamera && Platform.isAndroid) {
      await CameraBridge.instance.setScreenFillLightBrightness(level: 1.0);
    }
    return mounted && seq == _screenFillOpSeq && _screenFillLightActive;
  }

  Future<void> _endScreenFillLightIllumination({bool immediate = false}) async {
    if (!immediate && _screenFillAnim.status == AnimationStatus.reverse) {
      return;
    }
    final seq = ++_screenFillOpSeq;
    if (immediate) {
      _screenFillAnim.stop();
      _screenFillAnim.value = 0.0;
      _screenFillLightActive = false;
      if (widget.enableNativeCamera && Platform.isAndroid) {
        await CameraBridge.instance.setScreenFillLightBrightness(restore: true);
      }
      return;
    }
    if (_screenFillAnim.value <= 0.001) {
      _screenFillLightActive = false;
      if (widget.enableNativeCamera && Platform.isAndroid) {
        await CameraBridge.instance.setScreenFillLightBrightness(restore: true);
      }
      return;
    }
    try {
      await _screenFillAnim.reverse().orCancel;
    } on TickerCanceled {
      return;
    }
    if (!mounted || seq != _screenFillOpSeq) return;
    _screenFillLightActive = false;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      await CameraBridge.instance.setScreenFillLightBrightness(restore: true);
    }
  }

  Future<void> _startScreenFillPrepare({
    double? afNx,
    double? afNy,
    double? aeNx,
    double? aeNy,
    bool triggerAf = true,
    bool checkPermission = false,
  }) async {
    if (checkPermission) {
      await _ensureScreenFillBrightnessPermission();
      if (!mounted) return;
    }
    setState(() {
      _flashState = CameraFlashState.preparing;
    });
    final litOk = await _beginScreenFillLightIllumination();
    if (!litOk || !mounted || _flashState != CameraFlashState.preparing) return;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      final started = await CameraBridge.instance.startFlashPrepare(
        afNx: afNx,
        afNy: afNy,
        aeNx: aeNx,
        aeNy: aeNy,
        triggerAf: triggerAf,
      );
      if (!mounted || started) return;
      setState(() => _flashState = CameraFlashState.off);
      unawaited(_endScreenFillLightIllumination());
      final l10n = AppLocalizations.of(context);
      if (l10n != null) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.cameraFlashNoHardware)),
        );
      }
    }
  }

  void _handleFlashStateChanged(CameraFlashState state) {
    if (!mounted) return;
    setState(() {
      _flashState = state;
      if (state == CameraFlashState.off) {
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _draggingAeRing = false;
        _draggingAfRing = false;
      }
    });
    if ((state == CameraFlashState.ready || state == CameraFlashState.off) &&
        !_capturing &&
        (_screenFillLightActive || _screenFillAnim.value > 0.001)) {
      unawaited(_endScreenFillLightIllumination());
    }
  }

  void _toggleFlashMode() {
    HapticFeedback.selectionClick();
    if (_flashState != CameraFlashState.off) {
      setState(() {
        _flashState = CameraFlashState.off;
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _draggingAeRing = false;
        _draggingAfRing = false;
      });
      if (_screenFillLightActive || _screenFillAnim.value > 0.001) {
        unawaited(_endScreenFillLightIllumination());
      }
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(CameraBridge.instance.cancelFlashMode());
      }
      return;
    }

    if (widget.enableNativeCamera &&
        Platform.isAndroid &&
        !_useScreenFillLight &&
        (_session != null && !_session!.hasFlash)) {
      final l10n = AppLocalizations.of(context);
      if (l10n != null) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.cameraFlashNoHardware)),
        );
      }
      return;
    }

    final af = _afNorm;
    final ae = _aeNorm ?? af;
    final mappedAf = af != null ? _boxNormToNativePoint(af, _lastPreviewBoxSize) : null;
    final mappedAe = ae != null ? _boxNormToNativePoint(ae, _lastPreviewBoxSize) : null;

    if (_useScreenFillLight) {
      unawaited(
        _startScreenFillPrepare(
          afNx: mappedAf?.dx,
          afNy: mappedAf?.dy,
          aeNx: mappedAe?.dx,
          aeNy: mappedAe?.dy,
          triggerAf: true,
          checkPermission: true,
        ),
      );
      return;
    }

    setState(() {
      _flashState = CameraFlashState.preparing;
    });
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(
        CameraBridge.instance
            .startFlashPrepare(
              afNx: mappedAf?.dx,
              afNy: mappedAf?.dy,
              aeNx: mappedAe?.dx,
              aeNy: mappedAe?.dy,
              triggerAf: true,
            )
            .then((started) {
          if (!mounted || started) return;
          setState(() => _flashState = CameraFlashState.off);
          final l10n = AppLocalizations.of(context);
          if (l10n != null) {
            ScaffoldMessenger.of(context).showSnackBar(
              SnackBar(content: Text(l10n.cameraFlashNoHardware)),
            );
          }
        }),
      );
    }
  }

  void _triggerFlashPointRemeter(double nx, double ny, Size boxSize) {
    _lastPreviewBoxSize = boxSize;
    final mapped = _boxNormToNativePoint(Offset(nx, ny), boxSize);
    setState(() {
      _flashState = CameraFlashState.preparing;
      _afAeState = _AfAeLockState.permanent;
      _afNorm = Offset(nx, ny);
      _aeNorm = null;
      _draggingAeRing = false;
      _draggingAfRing = false;
    });
    if (_useScreenFillLight) {
      unawaited(
        _startScreenFillPrepare(
          afNx: mapped.dx,
          afNy: mapped.dy,
          aeNx: mapped.dx,
          aeNy: mapped.dy,
          triggerAf: true,
        ),
      );
      return;
    }
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(
        CameraBridge.instance.startFlashPrepare(
          afNx: mapped.dx,
          afNy: mapped.dy,
          aeNx: mapped.dx,
          aeNy: mapped.dy,
          triggerAf: true,
        ),
      );
    }
  }

  void _onPreviewTapUp(TapUpDetails details, Size boxSize) {
    _lastPreviewBoxSize = boxSize;
    final nx = (details.localPosition.dx / boxSize.width).clamp(0.02, 0.98);
    final ny = (details.localPosition.dy / boxSize.height).clamp(0.02, 0.98);
    HapticFeedback.selectionClick();
    if (_flashState != CameraFlashState.off) {
      // In flash-ready mode, tapping preview immediately switches to auto metering and
      // re-runs flash AF/AE measurement at the tapped point, then re-locks.
      _triggerFlashPointRemeter(nx, ny, boxSize);
      return;
    }
    if (_afAeState == _AfAeLockState.permanent) {
      // Single tap while permanently locked unlocks AF/AE
      setState(() {
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _draggingAeRing = false;
        _draggingAfRing = false;
      });
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(CameraBridge.instance.unlockAfAe());
      }
      return;
    }
    setState(() {
      _afAeState = _AfAeLockState.tapTemporary;
      _afNorm = Offset(nx, ny);
      _aeNorm = null;
    });
    if (widget.enableNativeCamera && Platform.isAndroid) {
      final mapped = _boxNormToNativePoint(Offset(nx, ny), boxSize);
      unawaited(CameraBridge.instance.tapFocusMeter(mapped.dx, mapped.dy));
    }
  }

  void _onPreviewLongPressStart(LongPressStartDetails details, Size boxSize) {
    _lastPreviewBoxSize = boxSize;
    final nx = (details.localPosition.dx / boxSize.width).clamp(0.02, 0.98);
    final ny = (details.localPosition.dy / boxSize.height).clamp(0.02, 0.98);
    HapticFeedback.mediumImpact();
    if (_flashState != CameraFlashState.off) {
      // In flash mode, plain long-press behaves identically to tap (measuring + locking at point),
      // while allowing subsequent dragging of the AE ring for AF/AE-split flash metering.
      _triggerFlashPointRemeter(nx, ny, boxSize);
      return;
    }
    setState(() {
      _afAeState = _AfAeLockState.permanent;
      _afNorm = Offset(nx, ny);
      _aeNorm = null;
      _draggingAeRing = false;
      _draggingAfRing = false;
    });
    if (widget.enableNativeCamera && Platform.isAndroid) {
      final mapped = _boxNormToNativePoint(Offset(nx, ny), boxSize);
      unawaited(CameraBridge.instance.longPressLockAfAe(mapped.dx, mapped.dy));
    }
  }

  void _syncLevelContext() {
    final next = _levelController.updateContext(
      isFrontCamera: _isFrontCamera,
      previewAspect: _aspect.ratio,
    );
    _levelNotifier.value = next;
  }

  void _handleNativePreviewFirstFrame(int generation) {
    if (!mounted) return;
    if (generation > _readyPreviewGeneration) {
      setState(() => _readyPreviewGeneration = generation);
    }
  }

  void _handleNativeGravityChanged(double gx, double gy, double gz) {
    if (!mounted) return;
    _levelController.updateContext(
      isFrontCamera: _isFrontCamera,
      previewAspect: _aspect.ratio,
    );
    final next = _levelController.updateGravity(gx, gy, gz);
    _levelNotifier.value = next;
    if (next.shouldVibrate) {
      HapticFeedback.selectionClick();
    }
  }

  void _handleRecordAngleTap() {
    final now = DateTime.now();
    final isDoubleTap = _lastRecordAngleTapAt != null &&
        now.difference(_lastRecordAngleTapAt!).inMilliseconds <= 320;
    if (isDoubleTap && _levelController.hasRecordedAngle) {
      _lastRecordAngleTapAt = null;
      HapticFeedback.selectionClick();
      _levelNotifier.value = _levelController.clearRecordedAngle();
      return;
    }
    _lastRecordAngleTapAt = now;
    _levelController.updateContext(
      isFrontCamera: _isFrontCamera,
      previewAspect: _aspect.ratio,
    );
    HapticFeedback.selectionClick();
    _levelNotifier.value = _levelController.recordCurrentAngle();
  }

  void _onPreviewPanStart(DragStartDetails details, Size boxSize) {
    if (_afAeState != _AfAeLockState.permanent || _afNorm == null) return;
    final hasAeRing = CameraPage.shouldShowAeRing(
      manualShutterNs: _manualShutterNs,
      manualIso: _manualIso,
    );
    // Prioritize AE ring when AF and AE overlap at the tapped point.
    if (hasAeRing) {
      final aeAnchor = _aeNorm ?? _afNorm!;
      final aeAnchorPx = Offset(aeAnchor.dx * boxSize.width, aeAnchor.dy * boxSize.height);
      final aeDist = (details.localPosition - aeAnchorPx).distance;
      final aeRangeRadius = CameraPage.computeSpotAeRingRadius(boxSize);
      if (aeDist <= 44.0 || (aeDist - aeRangeRadius).abs() <= 20.0) {
        HapticFeedback.selectionClick();
        setState(() {
          _draggingAeRing = true;
          _draggingAfRing = false;
          _aeNorm = aeAnchor;
        });
        return;
      }
    }
    // Otherwise allow dragging the locked AF ring.
    final afAnchor = _afNorm!;
    final afAnchorPx = Offset(afAnchor.dx * boxSize.width, afAnchor.dy * boxSize.height);
    final afDist = (details.localPosition - afAnchorPx).distance;
    if (afDist <= 44.0) {
      HapticFeedback.selectionClick();
      setState(() {
        _draggingAfRing = true;
        _draggingAeRing = false;
      });
    }
  }

  void _onPreviewPanUpdate(DragUpdateDetails details, Size boxSize) {
    if (_afAeState != _AfAeLockState.permanent) return;
    final nx = (details.localPosition.dx / boxSize.width).clamp(0.02, 0.98);
    final ny = (details.localPosition.dy / boxSize.height).clamp(0.02, 0.98);
    if (_draggingAfRing) {
      setState(() => _afNorm = Offset(nx, ny));
      return;
    }
    if (!_draggingAeRing) return;
    setState(() => _aeNorm = Offset(nx, ny));
    if (_flashState != CameraFlashState.off) {
      // Defer split AF/AE flash measurement until drag finishes so torch doesn't strobe continuously.
      return;
    }
    final now = DateTime.now();
    if (now.difference(_lastSplitAeSend).inMilliseconds >= 80) {
      _lastSplitAeSend = now;
      if (widget.enableNativeCamera && Platform.isAndroid) {
        final mapped = _boxNormToNativePoint(Offset(nx, ny), boxSize);
        unawaited(CameraBridge.instance.setSplitAeRegion(mapped.dx, mapped.dy, dragging: true));
      }
    }
  }

  void _onPreviewPanEnd(DragEndDetails details, Size boxSize) {
    _finishPreviewPan(boxSize);
  }

  void _finishPreviewPan(Size boxSize) {
    if (!_draggingAeRing && !_draggingAfRing) return;
    _lastPreviewBoxSize = boxSize;
    final wasDraggingAf = _draggingAfRing;
    final ae = _aeNorm;
    final af = _afNorm;
    setState(() {
      _draggingAeRing = false;
      _draggingAfRing = false;
    });
    if (wasDraggingAf) {
      if (af == null) return;
      final mappedAf = _boxNormToNativePoint(af, boxSize);
      if (_flashState != CameraFlashState.off) {
        final mappedAe = ae != null ? _boxNormToNativePoint(ae, boxSize) : mappedAf;
        if (_useScreenFillLight) {
          unawaited(
            _startScreenFillPrepare(
              afNx: mappedAf.dx,
              afNy: mappedAf.dy,
              aeNx: mappedAe.dx,
              aeNy: mappedAe.dy,
              triggerAf: true,
            ),
          );
          return;
        }
        setState(() => _flashState = CameraFlashState.preparing);
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(
            CameraBridge.instance.startFlashPrepare(
              afNx: mappedAf.dx,
              afNy: mappedAf.dy,
              aeNx: mappedAe.dx,
              aeNy: mappedAe.dy,
              triggerAf: true,
            ),
          );
        }
        return;
      }
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(CameraBridge.instance.setSplitAfRegion(mappedAf.dx, mappedAf.dy));
      }
      return;
    }
    if (_flashState != CameraFlashState.off && ae != null) {
      final mappedAe = _boxNormToNativePoint(ae, boxSize);
      final mappedAf = af != null ? _boxNormToNativePoint(af, boxSize) : null;
      if (_useScreenFillLight) {
        unawaited(
          _startScreenFillPrepare(
            afNx: mappedAf?.dx,
            afNy: mappedAf?.dy,
            aeNx: mappedAe.dx,
            aeNy: mappedAe.dy,
            triggerAf: false,
          ),
        );
        return;
      }
      setState(() => _flashState = CameraFlashState.preparing);
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(
          CameraBridge.instance.startFlashPrepare(
            afNx: mappedAf?.dx,
            afNy: mappedAf?.dy,
            aeNx: mappedAe.dx,
            aeNy: mappedAe.dy,
            triggerAf: false,
          ),
        );
      }
      return;
    }
    if (ae != null && widget.enableNativeCamera && Platform.isAndroid) {
      final mappedAe = _boxNormToNativePoint(ae, boxSize);
      unawaited(CameraBridge.instance.setSplitAeRegion(mappedAe.dx, mappedAe.dy, dragging: false));
    }
  }

  Future<void> _capturePhoto() async {
    if (_capturing) return;
    _captureExposedHapticFired = false;
    final useScreenFill = _useScreenFillLight && _flashState != CameraFlashState.off;
    HapticFeedback.heavyImpact();
    setState(() {
      _capturing = true;
      _shutterFlash = !useScreenFill;
    });
    if (!useScreenFill) {
      Future<void>.delayed(const Duration(milliseconds: 110), () {
        if (mounted) setState(() => _shutterFlash = false);
      });
    }

    if (useScreenFill) {
      final litOk = await _beginScreenFillLightIllumination();
      if (!litOk || !mounted) {
        if (mounted) setState(() => _capturing = false);
        return;
      }
    }

    if (!widget.enableNativeCamera || !Platform.isAndroid) {
      if (useScreenFill) {
        unawaited(_endScreenFillLightIllumination());
      }
      if (mounted) setState(() => _capturing = false);
      return;
    }

    ExportQueueService.instance.setCaptureInProgress(true);
    try {
      final l10n = AppLocalizations.of(context);
      if (l10n != null) {
        ExportQueueService.instance.configureNotificationLabels(
          title: l10n.exportQueueNotificationTitle,
          bodyBuilder: (n) => l10n.exportQueueNotificationBody(n),
        );
      }
      final snapBinning = _defaultBinning;
      final snapLensId = _session?.activeLensId;
      final snapExportSettings = _exportSettings;
      final snapExportPixels = _cameraExportPixels;
      final snapCalibSlot = _activeCalibSlot;
      final snapHdrEnabled = _hdrEnabled;
      final snapHdrStops = _hdrExtendStops.clamp(1, 10);
      final snapCapturedWithFlash = _flashState != CameraFlashState.off;
      final snapPointMeteringActive = _afAeState != _AfAeLockState.auto;
      final snapAutoBinLowSnr = _cameraAutoBinLowSnr;
      final snapCameraEv = _evSteps * (_session?.evStep ?? (1.0 / 3.0));
      final Offset? snapSpotNorm = (snapPointMeteringActive && (_aeNorm ?? _afNorm) != null)
          ? CameraPage.mapPreviewTextureNormToPhotoNorm(
              _boxNormToTextureNorm((_aeNorm ?? _afNorm)!, _lastPreviewBoxSize),
              deviceOrientationDeg: _deviceOrientationDeg,
              isFrontCamera: _isFrontCamera,
            )
          : null;

      final cap = await CameraBridge.instance.capturePhoto(
        includeGps: snapExportSettings.keepGps,
        hdrEnabled: snapHdrEnabled,
        hdrExtendStops: snapHdrStops,
      );
      // Fallback haptic if onCaptureExposed callback was not delivered for this shot.
      _fireCaptureCompleteHaptic();
      unawaited(ExportQueueService.instance.requestNotificationPermission());
      ExportQueueService.instance.setCaptureInProgress(false);
      if (mounted) setState(() => _capturing = false);

      final snapInputMeteringMode = CameraPage.resolveCameraCaptureInputMeteringMode(
        capturedWithFlash: snapCapturedWithFlash,
        pointMeteringActive: snapPointMeteringActive,
      );
      final snapBaseDoc = _buildDocumentForCurrentSelection(
        deviceOrientationDeg: cap.deviceOrientation,
        inputMeteringMode: snapInputMeteringMode,
      );

      // Finalize RAW inspection, preview-matching calibration, library save, and export asynchronously
      // so the shutter unlocks immediately after capturePhoto returns.
      unawaited(_finalizeCapturedPhoto(
        cap: cap,
        defaultBinning: snapBinning,
        autoBinLowSnr: snapAutoBinLowSnr,
        activeLensId: snapLensId,
        cachedCalibSlot: snapCalibSlot,
        exportSettings: snapExportSettings,
        exportPixels: snapExportPixels,
        initialDoc: snapBaseDoc,
        capturedWithFlash: snapCapturedWithFlash,
        spotMeterNorm: snapSpotNorm,
        cameraEvOffset: snapCameraEv,
      ));
    } catch (e) {
      ExportQueueService.instance.setCaptureInProgress(false);
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(e.toString())),
        );
      }
    } finally {
      if (useScreenFill && _screenFillLightActive) {
        unawaited(_endScreenFillLightIllumination());
      }
      if (mounted) setState(() => _capturing = false);
    }
  }

  Future<void> _finalizeCapturedPhoto({
    required CameraCaptureResult cap,
    required DefaultBinningPreference defaultBinning,
    bool autoBinLowSnr = true,
    required String? activeLensId,
    required CustomLensSlot? cachedCalibSlot,
    required ExportSettings exportSettings,
    required CameraExportPixels exportPixels,
    required EditDocument initialDoc,
    bool capturedWithFlash = false,
    Offset? spotMeterNorm,
    double cameraEvOffset = 0.0,
  }) async {
    final canCleanTempCapture = cap.readablePath.isNotEmpty &&
        cap.uri.isNotEmpty &&
        cap.uri != cap.readablePath &&
        StorageService.isCameraCaptureCachePath(cap.readablePath);
    var enqueuedExport = false;
    try {
      final nowMs = (cap.capturedAtMs != null && cap.capturedAtMs! > 0)
          ? cap.capturedAtMs!
          : DateTime.now().millisecondsSinceEpoch;
      final hasPendingMultiFrame = (cap.isRaw || cap.isJpegHdrToRaw) &&
          cap.hdrFramePaths.length > 1 &&
          cap.readablePath.isNotEmpty;
      var item = PhotoLibraryItem(
        id: 'cam_${nowMs}_${cap.displayName.hashCode.abs()}',
        // While multi-frame merge is pending, point sourcePath to the local base DNG so
        // immediately opening the photo in the editor never reads a 0-byte IS_PENDING URI.
        sourcePath: (hasPendingMultiFrame || cap.uri.isEmpty) ? cap.readablePath : cap.uri,
        displayName: cap.displayName,
        importedAtMs: nowMs,
        lastEditedAtMs: nowMs,
        document: initialDoc,
        isRaw: cap.isRaw,
        capturedByCamera: true,
        rawMediaUri: cap.uri.isNotEmpty ? cap.uri : cap.readablePath,
      );

      // Write an instant lightweight thumbnail from the in-memory preview RGBA (<10ms, zero RAW/GPU work)
      // and persist immediately so photos are never lost even if the app is killed mid-queue.
      if (cap.previewRgba != null &&
          cap.previewFrameWidth > 0 &&
          cap.previewFrameHeight > 0) {
        item = await LibraryStore.instance.writeQuickPreviewThumbnail(
          item,
          cap.previewRgba!,
          cap.previewFrameWidth,
          cap.previewFrameHeight,
        );
      }

      await LibraryStore.instance.upsertItem(item);

      if (mounted) {
        setState(() => _latestItem = item);
      }
      widget.onPhotoCaptured(item);

      Future<PhotoLibraryItem> prepareItemInQueue(PhotoLibraryItem queuedItem) async {
        double? mergedRawSnrDb;
        String? localAnalysisPath =
            (cap.readablePath.isNotEmpty && !cap.readablePath.startsWith('content://'))
                ? cap.readablePath
                : null;
        if (cap.isRaw && cap.hdrFramePaths.length > 1 && cap.readablePath.isNotEmpty) {
          bool mergedMultiFrameOk = false;
          try {
            final mergeRes = await PhotonWorker.instance.mergeHdrDngBurst(
              framePaths: cap.hdrFramePaths,
              outDngPath: cap.readablePath,
              maxExtendStops: (cap.hdrExtendStops > 0 ? cap.hdrExtendStops : 3).toDouble(),
              exposureProducts: cap.hdrFrameExposureProducts.length == cap.hdrFramePaths.length
                  ? cap.hdrFrameExposureProducts
                  : null,
              dynamicWhiteLevels: cap.hdrDynamicWhiteLevels.length == cap.hdrFramePaths.length
                  ? cap.hdrDynamicWhiteLevels
                  : null,
              noiseProfiles: cap.hdrNoiseProfiles.length == cap.hdrFramePaths.length
                  ? cap.hdrNoiseProfiles
                  : null,
              oisShiftsPx: cap.hdrOisShiftsPx.length == cap.hdrFramePaths.length
                  ? cap.hdrOisShiftsPx
                  : null,
              rollingShutterSkewNs: cap.hdrRollingShutterSkewNs.length == cap.hdrFramePaths.length
                  ? cap.hdrRollingShutterSkewNs
                  : null,
            );
            final mergedFrames = (mergeRes['merged_frames'] as num?)?.toInt() ?? 0;
            mergedMultiFrameOk = mergeRes['ok'] == true && mergedFrames > 1;
            if (mergedMultiFrameOk) {
              mergedRawSnrDb = (mergeRes['post_merge_snr_db'] as num?)?.toDouble();
            }
            debugPrint(
              '[PhotonHDR] lens=$activeLensId ${mergeRes['width']}x${mergeRes['height']} '
              'ok=${mergeRes['ok']} merged=$mergedFrames/${mergeRes['input_frames']} '
              'dropped=${mergeRes['dropped_frames']} headroom=${mergeRes['headroom_stops']} '
              'gm=${mergeRes['gain_map_applied']}(max=${mergeRes['gain_map_max']},cap=${mergeRes['gain_map_cap']},${mergeRes['gain_map_ms']}ms) '
              'timing=${mergeRes['elapsed_ms']}ms(dec=${mergeRes['decode_ms']},lky=${mergeRes['lucky_ref_ms']},aln=${mergeRes['align_ms']},fus=${mergeRes['fusion_ms']},roi=${mergeRes['hl_roi_count']}/${mergeRes['hl_roi_ms']}ms,enc=${mergeRes['encode_ms']}) '
              'tile=${mergeRes['tile_size']} smooth=${mergeRes['use_smooth']} stream=${mergeRes['stream_mode']} '
              'err=${mergeRes['error']}',
            );
          } catch (e) {
            debugPrint('[PhotonHDR] merge threw; preserving single-frame MediaStore DNG: $e');
          } finally {
            // Round 113: MediaStore already holds the committed single-frame DNG from shutter time.
            // Upgrade MediaStore ONLY when multi-frame merge genuinely succeeded (>1 frame).
            if (cap.uri.isNotEmpty && cap.uri != cap.readablePath) {
              if (mergedMultiFrameOk) {
                final syncSw = Stopwatch()..start();
                final synced = await CameraBridge.instance.syncMergedDngToMediaStore(
                  uri: cap.uri,
                  srcPath: cap.readablePath,
                  captureTimestampMs: nowMs,
                );
                syncSw.stop();
                debugPrint('[PhotonHDR] lens=$activeLensId mediaSync=$synced sync_ms=${syncSw.elapsedMilliseconds}');
                if (synced) {
                  await StorageService.instance.invalidateCachedUri(cap.uri);
                  queuedItem = queuedItem.copyWith(sourcePath: cap.uri);
                } else {
                  debugPrint('[PhotonHDR] mediaSync=false; keeping local merged readablePath for ${cap.displayName}');
                }
              } else {
                // Keep the intact single-frame DNG already committed at cap.uri.
                queuedItem = queuedItem.copyWith(sourcePath: cap.uri);
              }
            }
            for (final p in cap.hdrFramePaths) {
              if (p.isNotEmpty && p != cap.readablePath) {
                StorageService.deleteCameraCaptureCacheFile(p);
              }
            }
          }
        } else if (cap.isJpegHdrToRaw &&
            cap.hdrFramePaths.length > 1 &&
            cap.readablePath.isNotEmpty) {
          // Round 149: Synthesize standard Bayer Float32 `.pmdng` from non-RAW multi-frame JPEG burst.
          final basePath = cap.readablePath;
          final outPmdngPath = basePath.toLowerCase().endsWith('.jpg')
              ? '${basePath.substring(0, basePath.length - 4)}.pmdng'
              : '$basePath.pmdng';
          final outDisplayName = cap.displayName.toLowerCase().endsWith('.jpg')
              ? '${cap.displayName.substring(0, cap.displayName.length - 4)}.pmdng'
              : '${cap.displayName}.pmdng';
          bool mergedJpegHdrOk = false;
          try {
            final mergeRes = await PhotonWorker.instance.mergeHdrJpegBurstToPmdng(
              framePaths: cap.hdrFramePaths,
              outDngPath: outPmdngPath,
              maxExtendStops: (cap.hdrExtendStops > 0 ? cap.hdrExtendStops : 3).toDouble(),
              exposureProducts: cap.hdrFrameExposureProducts.length == cap.hdrFramePaths.length
                  ? cap.hdrFrameExposureProducts
                  : null,
            );
            final mergedFrames = (mergeRes['merged_frames'] as num?)?.toInt() ?? 0;
            mergedJpegHdrOk = mergeRes['ok'] == true && mergedFrames > 1;
            debugPrint(
              '[PhotonHDR-JPEG] lens=$activeLensId ${mergeRes['width']}x${mergeRes['height']} '
              'ok=${mergeRes['ok']} merged=$mergedFrames/${mergeRes['input_frames']} '
              'dropped=${mergeRes['dropped_frames']} headroom=${mergeRes['headroom_stops']} '
              'timing=${mergeRes['elapsed_ms']}ms(dec=${mergeRes['decode_ms']},aln=${mergeRes['align_ms']},fus=${mergeRes['fusion_ms']},enc=${mergeRes['encode_ms']}) '
              'err=${mergeRes['error']}',
            );
          } catch (e) {
            debugPrint('[PhotonHDR-JPEG] merge threw; preserving 0EV JPEG fallback: $e');
          } finally {
            if (mergedJpegHdrOk && File(outPmdngPath).existsSync()) {
              final committedUri = await CameraBridge.instance.commitMergedPmdngToMediaStore(
                srcPath: outPmdngPath,
                displayName: outDisplayName,
                captureTimestampMs: nowMs,
              );
              final resolvedSrc = committedUri.isNotEmpty ? committedUri : outPmdngPath;
              if (committedUri.isNotEmpty) {
                await StorageService.instance.invalidateCachedUri(committedUri);
              }
              localAnalysisPath = outPmdngPath;
              queuedItem = queuedItem.copyWith(
                isRaw: true,
                displayName: outDisplayName,
                sourcePath: resolvedSrc,
                rawMediaUri: resolvedSrc,
              );
              // PMDNG succeeded: delete ALL cached JPEG burst frames (including 0EV base)
              // so no stray .jpg remains anywhere.
              for (final p in cap.hdrFramePaths) {
                if (p.isNotEmpty) {
                  StorageService.deleteCameraCaptureCacheFile(p);
                }
              }
            } else {
              // Merge failed or produced <2 frames: NOW commit the intact 0EV JPEG fallback
              // to Pictures/PMCamera so the user never loses the shot.
              final fallbackUri = cap.uri.isNotEmpty
                  ? cap.uri
                  : await CameraBridge.instance.commitFallbackJpegToMediaStore(
                      srcPath: basePath,
                      displayName: cap.displayName,
                      captureTimestampMs: nowMs,
                    );
              if (fallbackUri.isNotEmpty) {
                await StorageService.instance.invalidateCachedUri(fallbackUri);
                queuedItem = queuedItem.copyWith(sourcePath: fallbackUri);
              }
              StorageService.deleteCameraCaptureCacheFile(outPmdngPath);
              for (final p in cap.hdrFramePaths) {
                if (p.isNotEmpty && p != cap.readablePath) {
                  StorageService.deleteCameraCaptureCacheFile(p);
                }
              }
            }
          }
        }
        var imgW = cap.width;
        var imgH = cap.height;
        OutputColorSpace? detectedCs;
        if (cap.readablePath.isNotEmpty && (imgW <= 0 || imgH <= 0)) {
          try {
            final meta = await PhotonWorker.instance.inspectImage(cap.readablePath);
            imgW = (meta['width'] as num?)?.toInt() ?? imgW;
            imgH = (meta['height'] as num?)?.toInt() ?? imgH;
            final csWire = meta['detected_color_space'] as String?;
            if (csWire != null && csWire.isNotEmpty) {
              detectedCs = OutputColorSpace.fromWire(csWire);
            }
          } catch (_) {}
        }
        // Round 205: Resolve a real local filesystem path (never pass `content://` URIs to Rust FFI).
        String? leasedReadablePath;
        String? resolvedLocalPath = CameraPage.resolveLocalReadablePathForAnalysis(
          preferredLocalPath: localAnalysisPath,
          sourcePath: queuedItem.sourcePath,
        );
        if (resolvedLocalPath != null && !File(resolvedLocalPath).existsSync()) {
          resolvedLocalPath = null;
        }
        final needSingleFrameSnr = mergedRawSnrDb == null &&
            cap.isRaw &&
            autoBinLowSnr &&
            defaultBinning.resolveForImageSize(imgW, imgH) == PixelBinningMode.original;
        final needLocalAnalysis = needSingleFrameSnr || spotMeterNorm != null;
        if (resolvedLocalPath == null &&
            needLocalAnalysis &&
            queuedItem.sourcePath.isNotEmpty) {
          try {
            leasedReadablePath =
                await StorageService.instance.acquireReadablePath(queuedItem.sourcePath);
            if (leasedReadablePath.isNotEmpty && File(leasedReadablePath).existsSync()) {
              resolvedLocalPath = leasedReadablePath;
            }
          } catch (e) {
            debugPrint('[CameraAnalysis] acquireReadablePath failed: $e');
          }
        }
        try {
          double? rawSnrDb = mergedRawSnrDb;
          if (needSingleFrameSnr && resolvedLocalPath != null) {
            try {
              final snrRes = await PhotonWorker.instance.estimateRawSnr(resolvedLocalPath);
              if (snrRes['ok'] == true) {
                rawSnrDb = (snrRes['snr_db'] as num?)?.toDouble();
              }
            } catch (e) {
              debugPrint('[CameraAutoBin] estimateRawSnr failed: $e');
            }
          }
          final resolvedBinning = CameraPage.resolveCameraCaptureBinning(
            defaultBinning: defaultBinning,
            width: imgW,
            height: imgH,
            isRaw: cap.isRaw,
            autoBinLowSnr: autoBinLowSnr,
            snrDb: rawSnrDb,
          );
          if (rawSnrDb != null) {
            debugPrint(
              '[CameraAutoBin] snrDb=${rawSnrDb.toStringAsFixed(2)} '
              'threshold=${AppSettings.kAutoBinLowSnrThresholdDb} '
              'decision=${resolvedBinning.wire}',
            );
          }
          var doc = queuedItem.document.copyWith(
            input: queuedItem.document.input.copyWith(
              pixelBinning: resolvedBinning,
            ),
            print: queuedItem.document.print.copyWith(
              outputColorSpace: detectedCs ?? queuedItem.document.print.outputColorSpace,
            ),
          );

          CustomLensSlot? activeCalibSlot = cachedCalibSlot;
          try {
            final savedSlots = await CameraLensCalibrationStore.instance.load();
            if (savedSlots != null && activeLensId != null) {
              for (final s in savedSlots) {
                if (s.id == activeLensId || s.candidateId == activeLensId) {
                  activeCalibSlot = s;
                  break;
                }
              }
            }
          } catch (_) {}

          if (!capturedWithFlash &&
              activeCalibSlot != null &&
              activeCalibSlot.hasCalibrationOverrides) {
            doc = doc.copyWith(
              input: doc.input.copyWith(
                exposureEv: (doc.input.exposureEv + activeCalibSlot.exposureBiasEv).clamp(-3.0, 3.0),
                highlights: (doc.input.highlights + activeCalibSlot.highlightsBias).clamp(-1.0, 1.0),
                shadows: (doc.input.shadows + activeCalibSlot.shadowsBias).clamp(-1.0, 1.0),
              ),
            );
          }

          // Round 204/205: Unified post-capture projection spot metering (on fast low-res 640px
          // lightplate using a verified local path) + capture-time EV overlay onto Print exposure.
          if (spotMeterNorm != null || cameraEvOffset.abs() > 1e-4) {
            double spotDeltaEv = 0.0;
            if (spotMeterNorm != null) {
              if (resolvedLocalPath != null) {
                try {
                  spotDeltaEv = await PhotonWorker.instance.measureProjectionSpotMeterEv(
                    path: resolvedLocalPath,
                    doc: doc,
                    normX: spotMeterNorm.dx,
                    normY: spotMeterNorm.dy,
                    radiusFrac: CameraPage.kSpotAeRadiusFrac,
                  );
                } catch (e) {
                  debugPrint('[CameraMetering] measureProjectionSpotMeterEv failed: $e');
                }
              } else {
                debugPrint(
                  '[CameraMetering] skipped spot meter: no local readable path '
                  '(source=${queuedItem.sourcePath})',
                );
              }
            }
            final nextPrintEv = CameraPage.computePostCaptureProjectionEv(
              baseProjectionEv: doc.print.exposureEv,
              spotMeterDeltaEv: spotDeltaEv,
              cameraEvOffset: cameraEvOffset,
            );
            doc = doc.copyWith(
              print: doc.print.copyWith(exposureEv: nextPrintEv),
            );
            debugPrint(
              '[CameraMetering] spotNorm=$spotMeterNorm path=$resolvedLocalPath '
              'spotDeltaEv=${spotDeltaEv.toStringAsFixed(2)} '
              'cameraEv=${cameraEvOffset.toStringAsFixed(2)} '
              '-> printEv=${nextPrintEv.toStringAsFixed(2)}',
            );
          }

          return queuedItem.copyWith(document: doc);
        } finally {
          if (leasedReadablePath != null && leasedReadablePath.isNotEmpty) {
            StorageService.instance.releaseReadablePath(leasedReadablePath);
          }
        }
      }

      ExportQueueService.instance.enqueue(
        ExportQueueTask(
          item: item,
          settings: exportSettings,
          readableSourceOverride: cap.readablePath,
          protectedCachePaths: cap.hdrFramePaths,
          isFromCamera: true,
          deleteOverrideAfterExport: canCleanTempCapture,
          prepareItem: prepareItemInQueue,
          refreshThumbnailAfter: true,
          skipExport: _deOverlayImage != null || exportPixels == CameraExportPixels.none,
          exportBinningOverride: exportPixels == CameraExportPixels.half ? PixelBinningMode.bin2x2 : null,
          onItemUpdated: (updated) {
            PhotoLibraryItem effective = updated;
            final prevThumb = _latestItem?.thumbnailPath;
            final nextThumb = updated.thumbnailPath;
            final nextValid = nextThumb != null &&
                nextThumb.isNotEmpty &&
                File(nextThumb).existsSync() &&
                File(nextThumb).lengthSync() > 0;
            if (!nextValid &&
                prevThumb != null &&
                prevThumb.isNotEmpty &&
                File(prevThumb).existsSync()) {
              effective = updated.copyWith(thumbnailPath: prevThumb);
            } else if (nextValid && prevThumb != null && prevThumb != nextThumb) {
              FileImage(File(prevThumb)).evict();
            }
            if (mounted && _latestItem?.id == effective.id) {
              setState(() => _latestItem = effective);
            }
            widget.onPhotoCaptured(effective);
          },
        ),
      );
      enqueuedExport = true;
    } catch (_) {
    } finally {
      if (!enqueuedExport) {
        if (canCleanTempCapture) {
          StorageService.deleteCameraCaptureCacheFile(cap.readablePath);
        }
        for (final p in cap.hdrFramePaths) {
          if (p.isNotEmpty && p != cap.readablePath) {
            StorageService.deleteCameraCaptureCacheFile(p);
          }
        }
      }
    }
  }

  String _formatShutter(int? ns) {
    final effective = (ns != null && ns > 0) ? ns : _liveExposureNs;
    if (effective >= 1000000000) {
      return '${(effective / 1000000000.0).toStringAsFixed(effective % 1000000000 == 0 ? 0 : 1)}s';
    }
    if (effective >= 300000000) {
      return '${(effective / 1000000000.0).toStringAsFixed(1)}s';
    }
    final denom = math.max(1, (1000000000.0 / effective).round());
    return '1/$denom';
  }

  String _formatIso(int? iso) {
    final effective = (iso != null && iso > 0) ? iso : _liveIso;
    return 'ISO $effective';
  }

  String _formatEv() {
    final step = _session?.evStep ?? (1.0 / 3.0);
    final ev = _evSteps * step;
    if (ev.abs() < 0.05) return '0.0';
    return '${ev > 0 ? '+' : ''}${ev.toStringAsFixed(1)}';
  }

  Future<void> _refreshActiveCalibSlot() async {
    final activeId = _session?.activeLensId;
    if (activeId == null) return;
    try {
      final savedSlots = await CameraLensCalibrationStore.instance.load();
      CustomLensSlot? matched;
      if (savedSlots != null) {
        for (final s in savedSlots) {
          if (s.id == activeId || s.candidateId == activeId) {
            matched = s;
            break;
          }
        }
      }
      if (mounted) {
        setState(() => _activeCalibSlot = matched);
      }
    } catch (_) {}
  }

  void _toggleParamPanel(_ActiveParamPanel panel) {
    HapticFeedback.selectionClick();
    final nextPanel = _activeParamPanel == panel ? _ActiveParamPanel.none : panel;
    setState(() {
      _activeParamPanel = nextPanel;
    });
  }

  Widget _buildInlineParamBar(ThemeData theme) {
    final isDark = theme.brightness == Brightness.dark;
    switch (_activeParamPanel) {
      case _ActiveParamPanel.none:
        return const SizedBox.shrink();
      case _ActiveParamPanel.aspect:
        return SizedBox(
          key: const ValueKey<String>('camera_inline_param_bar'),
          height: _paramBarHeight,
          child: Row(
            children: CameraAspectOption.values.map((opt) {
              final sel = opt == _aspect;
              return Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 3),
                  child: Material(
                    color: Colors.transparent,
                    child: InkWell(
                      key: ValueKey<String>('camera_aspect_opt_${opt.name}'),
                      onTap: () {
                        HapticFeedback.selectionClick();
                        setState(() {
                          _hasUserSelectedAspect = true;
                          _aspect = opt;
                        });
                        unawaited(
                          AppSettingsStore.instance
                              .update(
                                (s) => s.copyWith(cameraAspectRatio: opt.name),
                                overrideFile: widget.appSettingsOverrideFile,
                              )
                              .then<void>((_) {}, onError: (_) {}),
                        );
                      },
                      borderRadius: BorderRadius.circular(6),
                      child: Container(
                        height: _paramBarHeight,
                        alignment: Alignment.center,
                        decoration: BoxDecoration(
                          color: sel
                              ? theme.colorScheme.primary.withValues(alpha: isDark ? 0.22 : 0.14)
                              : theme.colorScheme.surfaceContainerHighest.withValues(alpha: 0.45),
                          borderRadius: BorderRadius.circular(6),
                          border: Border.all(
                            color: sel ? theme.colorScheme.primary : theme.dividerColor,
                            width: 1.0,
                          ),
                        ),
                        child: Text(
                          opt.labelForOrientation(_deviceOrientationDeg),
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: sel ? FontWeight.w700 : FontWeight.w500,
                            color: sel ? theme.colorScheme.primary : theme.colorScheme.onSurface,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              );
            }).toList(),
          ),
        );
      case _ActiveParamPanel.shutter:
        final minNs = _session?.minExposureNs ?? 100000;
        final maxNs = _session?.maxExposureNs ?? 1000000000;
        void applyShutterStops(double stops) {
          final clampedStops = stops.clamp(-8.0, 8.0).toDouble();
          final anchorNs = (_shutterAnchorNs ?? _liveExposureNs).clamp(minNs, maxNs);
          final rawNs = (anchorNs * math.pow(2.0, clampedStops)).round();
          final nextManualNs = rawNs.clamp(minNs, maxNs);
          final minIso = _session?.minIso ?? 50;
          final maxIso = _session?.maxTotalIso ?? 6400;
          final product = _manualLinkProduct ?? (_liveExposureNs.toDouble() * _liveIso.toDouble());
          final linkedIso = _manualIso ??
              (product / nextManualNs.toDouble()).round().clamp(minIso, maxIso);
          _lastShutterDragMs = DateTime.now().millisecondsSinceEpoch;
          setState(() {
            _shutterAnchorNs ??= anchorNs;
            _manualLinkProduct ??= product;
            _shutterOffsetStops = clampedStops;
            _manualShutterNs = nextManualNs;
            _liveExposureNs = nextManualNs;
            if (_manualIso == null) {
              _liveIso = linkedIso;
            }
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualShutter(nextManualNs));
          }
        }
        void resetShutterToAuto() {
          setState(() {
            _manualShutterNs = null;
            _shutterAnchorNs = null;
            _shutterOffsetStops = 0.0;
            if (_manualIso == null) {
              _manualLinkProduct = null;
              _meterStatus = 'ok';
              _meterDeltaEv = 0.0;
            }
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualShutter(null));
          }
        }
        return SizedBox(
          key: const ValueKey<String>('camera_inline_param_bar'),
          height: _paramBarHeight + 16.0,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 3),
            child: TactileRulerSlider(
              key: const ValueKey<String>('camera_inline_shutter_slider'),
              label: 'S',
              value: _shutterOffsetStops,
              min: -8.0,
              max: 8.0,
              defaultValue: 0.0,
              precision: 1,
              divisions: 48,
              showHeader: false,
              showCenterMarker: true,
              trackGradientColors: null,
              horizontalPadding: 10.0,
              trackHeight: _paramBarHeight,
              extraBottomHitPadding: 16.0,
              onChanged: applyShutterStops,
              onChangeEnd: applyShutterStops,
              onReset: resetShutterToAuto,
            ),
          ),
        );
      case _ActiveParamPanel.iso:
        final minIso = _session?.minIso ?? 50;
        final maxIso = _session?.maxTotalIso ?? 6400;
        void applyIsoStops(double stops) {
          final clampedStops = stops.clamp(-8.0, 8.0).toDouble();
          final anchorIso = (_isoAnchor ?? _liveIso).clamp(minIso, maxIso);
          final rawIso = (anchorIso * math.pow(2.0, clampedStops)).round();
          final nextManualIso = rawIso.clamp(minIso, maxIso);
          final minNs = _session?.minExposureNs ?? 100000;
          final maxNs = _session?.maxExposureNs ?? 1000000000;
          final product = _manualLinkProduct ?? (_liveExposureNs.toDouble() * _liveIso.toDouble());
          final linkedNs = _manualShutterNs ??
              (product / nextManualIso.toDouble()).round().clamp(minNs, maxNs);
          _lastIsoDragMs = DateTime.now().millisecondsSinceEpoch;
          setState(() {
            _isoAnchor ??= anchorIso;
            _manualLinkProduct ??= product;
            _isoOffsetStops = clampedStops;
            _manualIso = nextManualIso;
            _liveIso = nextManualIso;
            if (_manualShutterNs == null) {
              _liveExposureNs = linkedNs;
            }
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualIso(nextManualIso));
          }
        }
        void resetIsoToAuto() {
          setState(() {
            _manualIso = null;
            _isoAnchor = null;
            _isoOffsetStops = 0.0;
            if (_manualShutterNs == null) {
              _manualLinkProduct = null;
              _meterStatus = 'ok';
              _meterDeltaEv = 0.0;
            }
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualIso(null));
          }
        }
        return SizedBox(
          key: const ValueKey<String>('camera_inline_param_bar'),
          height: _paramBarHeight + 16.0,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 3),
            child: TactileRulerSlider(
              key: const ValueKey<String>('camera_inline_iso_slider'),
              label: 'ISO',
              value: _isoOffsetStops,
              min: -8.0,
              max: 8.0,
              defaultValue: 0.0,
              precision: 1,
              divisions: 48,
              showHeader: false,
              showCenterMarker: true,
              trackGradientColors: null,
              horizontalPadding: 10.0,
              trackHeight: _paramBarHeight,
              extraBottomHitPadding: 16.0,
              onChanged: applyIsoStops,
              onChangeEnd: applyIsoStops,
              onReset: resetIsoToAuto,
            ),
          ),
        );
      case _ActiveParamPanel.ev:
        final minSteps = _session?.minEvSteps ?? -12;
        final maxSteps = _session?.maxEvSteps ?? 12;
        final step = _session?.evStep ?? (1.0 / 3.0);
        void applyEvValue(double ev) {
          final nextSteps = (ev / step).round().clamp(minSteps, maxSteps);
          if (nextSteps != _evSteps) {
            setState(() => _evSteps = nextSteps);
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setExposureCompensation(nextSteps));
            }
          }
        }
        return SizedBox(
          key: const ValueKey<String>('camera_inline_param_bar'),
          height: _paramBarHeight + 16.0,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 3),
            child: TactileRulerSlider(
              key: const ValueKey<String>('camera_inline_ev_slider'),
              label: 'EV',
              value: _evSteps * step,
              min: minSteps * step,
              max: maxSteps * step,
              defaultValue: 0.0,
              precision: 1,
              divisions: math.max(1, maxSteps - minSteps),
              showHeader: false,
              showCenterMarker: true,
              trackGradientColors: null,
              horizontalPadding: 10.0,
              trackHeight: _paramBarHeight,
              extraBottomHitPadding: 16.0,
              onChanged: applyEvValue,
              onChangeEnd: applyEvValue,
            ),
          ),
        );
    }
  }

  Future<void> _openLensCalibrationFromCamera() async {
    _stopSubPreviewTimer();
    _subPreviewBusy = false;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(CameraBridge.instance.setVolumeShutterEnabled(false));
      try {
        await CameraBridge.instance.closeCamera();
      } catch (_) {}
    }
    if (!mounted) return;
    await Navigator.of(context).push<void>(
      MaterialPageRoute<void>(
        builder: (_) => LensCalibrationPage(
          enableNativeCamera: widget.enableNativeCamera,
        ),
      ),
    );
    if (!mounted) return;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      await _reopenCameraAfterResume(force: true);
    }
  }

  Future<void> _showCameraExportSettingsSheet() async {
    final l10n = AppLocalizations.of(context)!;
    final isZh = Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setSheetState) {
          final sheetTheme = Theme.of(ctx);
          void update(ExportSettings next) {
            setState(() => _exportSettings = next);
            setSheetState(() {});
            unawaited(
              ExportService.instance.saveCameraSettings(
                next,
                overrideFile: widget.cameraExportSettingsOverrideFile,
              ),
            );
          }

          void updateSubpreviewFps(int fps) {
            final clamped = fps.clamp(5, 15);
            setState(() => _subpreviewFps = clamped);
            setSheetState(() {});
            widget.onSubpreviewFpsChanged?.call(clamped);
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(cameraSubpreviewFps: clamped),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(
                CameraBridge.instance.setSubpreviewFps(
                  clamped,
                  targetShortSide: _subpreviewTargetShortSide,
                ),
              );
              if (_subPreviewTimer != null) {
                _startSubPreviewTimer();
              }
            }
          }

          void updateSwapPreviews(bool swap) {
            setState(() => _swapPreviews = swap);
            setSheetState(() {});
            widget.onSwapPreviewsChanged?.call(swap);
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(
                CameraBridge.instance.setSubpreviewFps(
                  _subpreviewFps,
                  targetShortSide: swap ? 240 : 180,
                ),
              );
            }
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(swapCameraPreviews: swap),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
          }

          void updateHdrEnabled(bool enabled) {
            setState(() => _hdrEnabled = enabled);
            setSheetState(() {});
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(cameraHdrEnabled: enabled),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
          }

          void updateHdrStops(int stops) {
            final clamped = stops.clamp(1, 10);
            setState(() => _hdrExtendStops = clamped);
            setSheetState(() {});
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(cameraHdrStops: clamped),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
          }

          void updateAntibandingMode(String mode) {
            setState(() => _antibandingMode = mode);
            setSheetState(() {});
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setAntibandingMode(mode));
            }
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(cameraAntibandingMode: mode),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
          }

          void updateExportPixels(CameraExportPixels mode) {
            setState(() => _cameraExportPixels = mode);
            setSheetState(() {});
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(cameraExportPixels: mode),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
          }

          void resetCameraSettings() {
            const defExp = ExportService.defaultCameraSettings;
            setState(() {
              _exportSettings = defExp;
              _cameraExportPixels = CameraExportPixels.full;
              _hdrEnabled = true;
              _hdrExtendStops = 6;
              _antibandingMode = 'auto';
              _subpreviewFps = 10;
              _swapPreviews = false;
              _aspect = CameraAspectOption.r3x4;
              _hasUserSelectedAspect = false;
              _defaultPresetId = _resolveDefaultPreset(null, _presets).id;
            });
            setSheetState(() {});
            widget.onSubpreviewFpsChanged?.call(10);
            widget.onSwapPreviewsChanged?.call(false);
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setAntibandingMode('auto'));
              unawaited(CameraBridge.instance.setSubpreviewFps(10, targetShortSide: 180));
              if (!_opening && _session != null) {
                _startSubPreviewTimer();
              }
            }
            unawaited(
              ExportService.instance.saveCameraSettings(
                defExp,
                overrideFile: widget.cameraExportSettingsOverrideFile,
              ),
            );
            unawaited(
              AppSettingsStore.instance
                  .update(
                    (s) => s.copyWith(
                      cameraExportPixels: CameraExportPixels.full,
                      cameraHdrEnabled: true,
                      cameraHdrStops: 6,
                      cameraAntibandingMode: 'auto',
                      cameraSubpreviewFps: 10,
                      swapCameraPreviews: false,
                      cameraAspectRatio: CameraAspectOption.r3x4.name,
                      clearCameraDefaultPresetId: true,
                    ),
                    overrideFile: widget.appSettingsOverrideFile,
                  )
                  .then<void>((_) {}, onError: (_) {}),
            );
          }

          return SafeArea(
            child: SingleChildScrollView(
              padding: const EdgeInsets.fromLTRB(18, 16, 18, 20),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          l10n.cameraExportSettingsTitle,
                          style: sheetTheme.textTheme.titleMedium,
                        ),
                      ),
                      SectionResetButton(
                        key: const ValueKey<String>('camera_settings_reset_btn'),
                        label: l10n.cameraSettingsResetLabel,
                        confirmLabel: l10n.resetConfirmHint,
                        iconOnly: true,
                        onConfirmed: resetCameraSettings,
                      ),
                    ],
                  ),
                  const SizedBox(height: 12),
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: ExportFormat.values.map((f) {
                      return ChoiceChip(
                        label: Text(f.label),
                        selected: _exportSettings.format == f,
                        onSelected: (_) => update(_exportSettings.copyWith(format: f)),
                      );
                    }).toList(),
                  ),
                  if (_exportSettings.format == ExportFormat.jpeg ||
                      _exportSettings.format == ExportFormat.ultraHdrJpeg) ...[
                    const SizedBox(height: 12),
                    TactileRulerSlider(
                      label: l10n.exportQualityLabel,
                      value: _exportSettings.quality.toDouble(),
                      min: 50,
                      max: 100,
                      defaultValue: 97,
                      precision: 0,
                      suffix: '%',
                      onChanged: (v) => update(_exportSettings.copyWith(quality: v.round())),
                      onChangeEnd: (_) {},
                    ),
                  ],
                  const SizedBox(height: 12),
                  TactileRulerSlider(
                    key: const ValueKey<String>('settings_camera_export_pixels_slider'),
                    label: l10n.cameraExportPixelsLabel,
                    value: _cameraExportPixels.index.toDouble(),
                    min: 0,
                    max: 2,
                    defaultValue: 2,
                    divisions: 2,
                    precision: 0,
                    valueFormatter: (v) {
                      final idx = v.round().clamp(0, 2);
                      return switch (idx) {
                        0 => l10n.cameraExportPixelsNone,
                        1 => l10n.cameraExportPixelsHalf,
                        _ => l10n.cameraExportPixelsFull,
                      };
                    },
                    onChanged: (v) {
                      final next = CameraExportPixels.values[v.round().clamp(0, 2)];
                      if (next != _cameraExportPixels) {
                        updateExportPixels(next);
                      }
                    },
                    onChangeEnd: (v) {
                      final next = CameraExportPixels.values[v.round().clamp(0, 2)];
                      updateExportPixels(next);
                    },
                  ),
                  const SizedBox(height: 8),
                  SwitchListTile(
                    contentPadding: EdgeInsets.zero,
                    title: Text(l10n.exportKeepMetadata),
                    value: _exportSettings.keepMetadata,
                    onChanged: (v) => update(_exportSettings.copyWith(keepMetadata: v)),
                  ),
                  SwitchListTile(
                    contentPadding: EdgeInsets.zero,
                    title: Text(l10n.exportKeepGps),
                    value: _exportSettings.keepGps,
                    onChanged: _exportSettings.keepMetadata
                        ? (v) {
                            update(_exportSettings.copyWith(keepGps: v));
                            if (v && widget.enableNativeCamera && Platform.isAndroid) {
                              unawaited(CameraBridge.instance.requestPermissions(includeLocation: true));
                            }
                          }
                        : null,
                  ),
                  const Divider(height: 22),
                  SwitchListTile(
                    key: const ValueKey<String>('settings_camera_hdr_switch'),
                    contentPadding: EdgeInsets.zero,
                    title: Text(isZh ? '多帧合成' : 'Multi-frame Merge'),
                    value: _hdrEnabled,
                    onChanged: updateHdrEnabled,
                  ),
                  const SizedBox(height: 6),
                  TactileRulerSlider(
                    key: const ValueKey<String>('settings_camera_hdr_stops_slider'),
                    label: isZh ? 'HDR 动态范围扩展档位' : 'HDR Dynamic Range Extension',
                    value: _hdrExtendStops.toDouble(),
                    min: 1.0,
                    max: 10.0,
                    defaultValue: 6.0,
                    divisions: 9,
                    precision: 0,
                    suffix: isZh ? ' 档' : ' EV',
                    enabled: _hdrEnabled,
                    onChanged: (v) {
                      final next = v.round().clamp(1, 10);
                      if (next != _hdrExtendStops) {
                        setState(() => _hdrExtendStops = next);
                        setSheetState(() {});
                      }
                    },
                    onChangeEnd: (v) => updateHdrStops(v.round()),
                  ),
                  const SizedBox(height: 12),
                  Text(
                    isZh ? '防灯光频闪' : 'Anti-Banding (Flicker Reduction)',
                    style: sheetTheme.textTheme.bodyMedium?.copyWith(fontWeight: FontWeight.w500),
                  ),
                  const SizedBox(height: 8),
                  DropdownButtonFormField<String>(
                    key: const ValueKey<String>('settings_camera_antibanding_dropdown'),
                    isExpanded: true,
                    initialValue: _antibandingMode,
                    items: [
                      DropdownMenuItem(value: 'auto', child: Text(isZh ? '自动' : 'Auto')),
                      DropdownMenuItem(value: '50hz', child: Text(isZh ? '50 Hz（中国/欧洲/东日本）' : '50 Hz')),
                      DropdownMenuItem(value: '60hz', child: Text(isZh ? '60 Hz（北美/台湾/西日本）' : '60 Hz')),
                      DropdownMenuItem(value: 'off', child: Text(isZh ? '关闭' : 'Off')),
                    ],
                    onChanged: (v) {
                      if (v == null) return;
                      updateAntibandingMode(v);
                    },
                  ),
                  const Divider(height: 22),
                  Text(
                    isZh ? '相机预览帧数' : 'Camera Sub-preview FPS',
                    style: sheetTheme.textTheme.bodyMedium?.copyWith(fontWeight: FontWeight.w500),
                  ),
                  const SizedBox(height: 8),
                  DropdownButtonFormField<int>(
                    key: const ValueKey<String>('settings_camera_subpreview_fps_dropdown'),
                    isExpanded: true,
                    initialValue: _subpreviewFps,
                    items: [
                      for (int fps = 5; fps <= 15; fps++)
                        DropdownMenuItem(
                          value: fps,
                          child: Text('$fps fps'),
                        ),
                    ],
                    onChanged: (v) {
                      if (v == null) return;
                      updateSubpreviewFps(v);
                    },
                  ),
                  const SizedBox(height: 8),
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    dense: true,
                    title: Text(isZh ? '预览交换' : 'Swap Previews'),
                    subtitle: Text(
                      isZh
                          ? '交换主副预览的位置与大小，保持各自原始分辨率'
                          : 'Swap main and sub-preview position and size without changing resolution',
                      style: sheetTheme.textTheme.bodySmall?.copyWith(
                        fontSize: 11,
                        color: sheetTheme.textTheme.bodySmall?.color?.withValues(alpha: 0.72),
                      ),
                    ),
                    trailing: Switch(
                      key: const ValueKey<String>('settings_swap_camera_previews_switch'),
                      value: _swapPreviews,
                      onChanged: updateSwapPreviews,
                      // Both sides represent active valid layout modes (not enabled/disabled),
                      // so avoid the muted grey "disabled-looking" off state.
                      thumbColor: WidgetStateProperty.all(Colors.white),
                      trackColor: WidgetStateProperty.resolveWith((states) {
                        if (states.contains(WidgetState.selected)) {
                          return sheetTheme.colorScheme.primary;
                        }
                        return sheetTheme.colorScheme.primary.withValues(alpha: 0.45);
                      }),
                      trackOutlineColor: WidgetStateProperty.all(Colors.transparent),
                    ),
                    onTap: () => updateSwapPreviews(!_swapPreviews),
                  ),
                  const SizedBox(height: 10),
                  OutlinedButton.icon(
                    key: const ValueKey<String>('settings_lens_calibration_btn'),
                    icon: const Icon(Icons.camera_outlined, size: 18),
                    label: Text(isZh ? '镜头矫正' : 'Lens Calibration'),
                    onPressed: () {
                      Navigator.of(ctx).pop();
                      unawaited(_openLensCalibrationFromCamera());
                    },
                  ),
                ],
              ),
            ),
          );
        },
      ),
    );
  }

  Widget _buildParamButton({
    required Key key,
    required Widget child,
    required VoidCallback onTap,
    bool active = false,
  }) {
    final theme = Theme.of(context);
    return Expanded(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 3),
        child: Material(
          color: active
              ? theme.colorScheme.primary.withValues(alpha: 0.22)
              : theme.colorScheme.surfaceContainerHigh.withValues(alpha: 0.72),
          borderRadius: BorderRadius.circular(6),
          child: InkWell(
            key: key,
            onTap: onTap,
            borderRadius: BorderRadius.circular(6),
            child: Container(
              height: _paramBarHeight,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(6),
                border: Border.all(
                  color: active ? theme.colorScheme.primary : theme.dividerColor,
                  width: 1.0,
                ),
              ),
              child: FittedBox(
                fit: BoxFit.scaleDown,
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 2),
                  child: child,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildPreviewBox(ThemeData theme, double boxW, double boxH) {
    final lenses = _session?.lenses ?? const <CameraLensInfo>[];
    final boxSize = Size(boxW, boxH);
    _lastPreviewBoxSize = boxSize;
    return Center(
      child: SizedBox(
        key: const ValueKey<String>('camera_main_preview_box'),
        width: boxW,
        height: boxH,
        child: ClipRRect(
          borderRadius: BorderRadius.circular(10),
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: Colors.black,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: theme.dividerColor.withValues(alpha: 0.55)),
            ),
            child: Stack(
              fit: StackFit.expand,
              children: [
                // Main preview stream (hardware texture by default, or spectral sub-preview when swapped)
                KeyedSubtree(
                  key: ValueKey<String>(
                    _swapPreviews
                        ? 'camera_main_preview_stream_spectral'
                        : 'camera_main_preview_stream_hardware',
                  ),
                  child: _swapPreviews
                      ? (_subPreviewImage != null
                          ? (_isFrontCamera
                              ? Transform(
                                  alignment: Alignment.center,
                                  transform: Matrix4.diagonal3Values(-1.0, 1.0, 1.0),
                                  child: RawImage(
                                    image: _subPreviewImage,
                                    fit: BoxFit.cover,
                                  ),
                                )
                              : RawImage(
                                  image: _subPreviewImage,
                                  fit: BoxFit.cover,
                                ))
                          : (_cameraError != null
                              ? Center(
                                  child: Padding(
                                    padding: const EdgeInsets.all(16),
                                    child: Text(
                                      _cameraError!,
                                      textAlign: TextAlign.center,
                                      style: const TextStyle(color: Colors.white70, fontSize: 13),
                                    ),
                                  ),
                                )
                              : const ColoredBox(color: Colors.black)))
                      : (_session != null && _session!.textureId >= 0
                          ? Stack(
                              fit: StackFit.expand,
                              children: [
                                FittedBox(
                                  fit: BoxFit.cover,
                                  clipBehavior: Clip.hardEdge,
                                  child: SizedBox(
                                    width: _session!.previewWidth.toDouble(),
                                    height: _session!.previewHeight.toDouble(),
                                    // Android Camera2 HAL SurfaceTexture already mirrors LENS_FACING_FRONT natively;
                                    // apply optional per-lens orientationFix for folded-prism periscope lenses.
                                    child: CameraPage.wrapPreviewWithOrientationFix(
                                      orientationFix: _session!.orientationFix,
                                      child: Texture(textureId: _session!.textureId),
                                    ),
                                  ),
                                ),
                                if (shouldShowPreviewBlackGate(
                                  enableNativeCamera: widget.enableNativeCamera,
                                  opening: _opening,
                                  readyGeneration: _readyPreviewGeneration,
                                  sessionGeneration: _session!.sessionGeneration,
                                ))
                                  const ColoredBox(
                                    key: ValueKey<String>('camera_preview_black_gate'),
                                    color: Colors.black,
                                  ),
                              ],
                            )
                          : (_cameraError != null
                              ? Center(
                                  child: Padding(
                                    padding: const EdgeInsets.all(16),
                                    child: Text(
                                      _cameraError!,
                                      textAlign: TextAlign.center,
                                      style: const TextStyle(color: Colors.white70, fontSize: 13),
                                    ),
                                  ),
                                )
                              : const ColoredBox(color: Colors.black))),
                ),

                // AF/AE gesture overlay (tap / long-press / drag split AE ring)
                if (_deOverlayImage != null)
                  IgnorePointer(
                    child: _AdditiveBlendLayer(
                      key: const ValueKey<String>('camera_double_exposure_overlay'),
                      opacity: 0.5,
                      child: RotatedBox(
                        quarterTurns: _deOverlayQuarterTurns,
                        child: RawImage(
                          image: _deOverlayImage,
                          fit: BoxFit.contain,
                        ),
                      ),
                    ),
                  ),
                // Horizon level line (clipped to outer 20% left/right strips outside central 60% rectangle)
                IgnorePointer(
                  child: ValueListenableBuilder<CameraLevelSnapshot>(
                    valueListenable: _levelNotifier,
                    builder: (context, levelSnap, _) => CustomPaint(
                      key: const ValueKey<String>('camera_horizon_level_overlay'),
                      painter: _CameraHorizonLevelPainter(
                        snapshot: levelSnap,
                        defaultLineColor: theme.scaffoldBackgroundColor,
                        isDark: theme.brightness == Brightness.dark,
                      ),
                    ),
                  ),
                ),

                GestureDetector(
                  key: const ValueKey<String>('camera_preview_gesture_layer'),
                  behavior: HitTestBehavior.translucent,
                  onTapUp: (d) => _onPreviewTapUp(d, boxSize),
                  onLongPressStart: (d) => _onPreviewLongPressStart(d, boxSize),
                  onPanStart: (d) => _onPreviewPanStart(d, boxSize),
                  onPanUpdate: (d) => _onPreviewPanUpdate(d, boxSize),
                  onPanEnd: (d) => _onPreviewPanEnd(d, boxSize),
                  onPanCancel: () => _finishPreviewPan(boxSize),
                  child: CustomPaint(
                    key: ValueKey<String>(
                      'camera_af_ae_${_afAeState.name}_${_aeNorm != null ? "split" : "merged"}',
                    ),
                    painter: _AfAeOverlayPainter(
                      state: _afAeState,
                      afNorm: _afNorm,
                      aeNorm: _aeNorm,
                      draggingAe: _draggingAeRing,
                      draggingAf: _draggingAfRing,
                      showAeRing: CameraPage.shouldShowAeRing(
                        manualShutterNs: _manualShutterNs,
                        manualIso: _manualIso,
                      ),
                    ),
                  ),
                ),

                // Brief shutter flash feedback
                if (_shutterFlash)
                  IgnorePointer(
                    child: ColoredBox(color: Colors.black.withValues(alpha: 0.45)),
                  ),

                // Bottom-left & bottom-right Record Angle (+) tabs strictly underneath lens dock
                // (front camera tab occludes one side when present; both show if no front camera).
                ValueListenableBuilder<CameraLevelSnapshot>(
                  valueListenable: _levelNotifier,
                  builder: (context, levelSnap, _) => CameraRecordAngleDockOverlay(
                    lenses: lenses,
                    previewWidth: boxW,
                    active: levelSnap.hasRecordedAngle,
                    onTap: _handleRecordAngleTap,
                  ),
                ),

                // Edge-docked solid lens zoom tabs along bottom preview edge
                // (rear lenses centered; front lens/group slides between bottom-right & bottom-left with handedness)
                if (lenses.isNotEmpty)
                  AnimatedBuilder(
                    animation: _handedAnim,
                    builder: (context, _) => CameraLensDockOverlay(
                      lenses: lenses,
                      activeLensId: _session?.activeLensId,
                      previewWidth: boxW,
                      handedProgress: Curves.easeInOutCubic.transform(_handedAnim.value),
                      onSelectLens: (lens) {
                        HapticFeedback.selectionClick();
                        unawaited(_switchLens(lens));
                      },
                    ),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final latestThumb = _latestItem?.thumbnailPath;
    final hasLatestThumb = latestThumb != null &&
        latestThumb.isNotEmpty &&
        File(latestThumb).existsSync() &&
        File(latestThumb).lengthSync() > 0;
    final hasInlineBar = _activeParamPanel != _ActiveParamPanel.none;

    return Scaffold(
      backgroundColor: theme.scaffoldBackgroundColor,
      body: Stack(
        fit: StackFit.expand,
        children: [
          SafeArea(
            child: LayoutBuilder(
          builder: (context, constraints) {
            final totalW = constraints.maxWidth;
            final totalH = constraints.maxHeight;

            // #1 Main preview pinned to top with FIXED 3:4 height container so switching aspect ratio
            // never shifts the parameter bar, lightplate strip, or bottom controls.
            const hPad = 8.0;
            final availPreviewW = math.max(120.0, totalW - hPad * 2);
            final compactScreen = totalH < 760;
            // Enlarged ~50% bottom lightplate strip (lifting the sub-preview bar bottom edge)
            final lightplateStripH = compactScreen ? 102.0 : 114.0;
            final minMiddleAreaH = compactScreen ? 142.0 : 162.0;
            // Reserve constant height independent of inline bar toggle (inline bar overlays ribbon)
            // Includes: param row + spectral ribbon + lifted middle workspace + bottom lightplate strip.
            final reservedBelow =
                (_paramBarHeight * 2) + 5.0 + lightplateStripH + minMiddleAreaH + 18.0;
            final maxPreviewH = math.max(150.0, math.min(totalH * 0.52, totalH - reservedBelow));
            // Always lock the outer slot height to the 3:4 reference height!
            final fixed3x4Height = math.min(availPreviewW / (3.0 / 4.0), maxPreviewH);
            // Fit selected aspect inside (availPreviewW x fixed3x4Height)
            double previewW = availPreviewW;
            double previewH = previewW / _aspect.ratio;
            if (previewH > fixed3x4Height) {
              previewH = fixed3x4Height;
              previewW = previewH * _aspect.ratio;
            }

            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                // 1. Main preview pinned near top edge inside fixed 3:4 height slot,
                // with left/right screen-edge horizon LED grooves aligned to the preview edges.
                Padding(
                  padding: const EdgeInsets.fromLTRB(0, 4, 0, 6),
                  child: SizedBox(
                    key: const ValueKey<String>('camera_main_preview_slot'),
                    height: fixed3x4Height,
                    child: Stack(
                      clipBehavior: Clip.none,
                      children: [
                        Padding(
                          padding: const EdgeInsets.symmetric(horizontal: hPad),
                          child: _buildPreviewBox(theme, previewW, previewH),
                        ),
                        ValueListenableBuilder<CameraLevelSnapshot>(
                          valueListenable: _levelNotifier,
                          builder: (context, levelSnap, _) {
                            const dotSize = 5.4;
                            final previewLeft = (totalW - previewW) * 0.5;
                            final previewTop = (fixed3x4Height - previewH) * 0.5;
                            final leftCenterX = (previewLeft - hPad * 0.5).clamp(dotSize * 0.5, totalW - dotSize * 0.5);
                            final rightCenterX = (previewLeft + previewW + hPad * 0.5).clamp(dotSize * 0.5, totalW - dotSize * 0.5);
                            final leftCenterY = previewTop + previewH * levelSnap.leftLedNormY;
                            final rightCenterY = previewTop + previewH * levelSnap.rightLedNormY;
                            final offLedColor = isDark
                                ? Colors.black.withValues(alpha: 0.50)
                                : Colors.black.withValues(alpha: 0.22);
                            Widget buildEdgeLed(Key key, CameraLevelLedColor color) {
                              final active = color != CameraLevelLedColor.off;
                              final isRed = color == CameraLevelLedColor.red;
                              return _RadiantLedDot(
                                key: key,
                                active: active,
                                glowColor: isRed ? const Color(0xFFFF3B30) : const Color(0xFF00E676),
                                coreColor: isRed ? const Color(0xFFFFD4D0) : const Color(0xFFB4FFD8),
                                offColor: offLedColor,
                                isDark: isDark,
                              );
                            }

                            return IgnorePointer(
                              child: Stack(
                                clipBehavior: Clip.none,
                                children: [
                                  Positioned(
                                    left: leftCenterX - dotSize * 0.5,
                                    top: leftCenterY - dotSize * 0.5,
                                    child: buildEdgeLed(
                                      ValueKey<String>('camera_level_led_left_${levelSnap.leftLed.name}'),
                                      levelSnap.leftLed,
                                    ),
                                  ),
                                  Positioned(
                                    left: rightCenterX - dotSize * 0.5,
                                    top: rightCenterY - dotSize * 0.5,
                                    child: buildEdgeLed(
                                      ValueKey<String>('camera_level_led_right_${levelSnap.rightLed.name}'),
                                      levelSnap.rightLed,
                                    ),
                                  ),
                                ],
                              ),
                            );
                          },
                        ),
                      ],
                    ),
                  ),
                ),

                // 2. Concise parameter buttons row immediately below main preview
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 7),
                  child: Row(
                    children: [
                      _buildParamButton(
                        key: const ValueKey<String>('camera_param_aspect'),
                        onTap: () => _toggleParamPanel(_ActiveParamPanel.aspect),
                        active: _activeParamPanel == _ActiveParamPanel.aspect ||
                            _aspect != CameraAspectOption.r3x4,
                        child: Text(
                          _aspect.labelForOrientation(_deviceOrientationDeg),
                          style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
                        ),
                      ),
                      _buildParamButton(
                        key: const ValueKey<String>('camera_param_shutter'),
                        onTap: () => _toggleParamPanel(_ActiveParamPanel.shutter),
                        active: _activeParamPanel == _ActiveParamPanel.shutter ||
                            _manualShutterNs != null,
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            _manualShutterNs == null
                                ? const GlowDotAsset.red(
                                    key: ValueKey<String>('camera_shutter_auto_dot_on'),
                                    coreSize: 6.5,
                                    glowSize: 19.0,
                                  )
                                : Container(
                                    key: const ValueKey<String>('camera_shutter_auto_dot_off'),
                                    width: 6.5,
                                    height: 6.5,
                                    decoration: BoxDecoration(
                                      shape: BoxShape.circle,
                                      color: theme.dividerColor.withValues(alpha: 0.45),
                                    ),
                                  ),
                            const SizedBox(width: 5),
                            Text(
                              _formatShutter(_manualShutterNs),
                              style: TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w600,
                                color: (_manualShutterNs == null &&
                                        _manualIso != null &&
                                        _meterStatus != 'ok')
                                    ? const Color(0xFFFFA726)
                                    : null,
                                fontFeatures: const [FontFeature.tabularFigures()],
                              ),
                            ),
                          ],
                        ),
                      ),
                      _buildParamButton(
                        key: const ValueKey<String>('camera_param_iso'),
                        onTap: () => _toggleParamPanel(_ActiveParamPanel.iso),
                        active: _activeParamPanel == _ActiveParamPanel.iso ||
                            _manualIso != null,
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            _manualIso == null
                                ? const GlowDotAsset.red(
                                    key: ValueKey<String>('camera_iso_auto_dot_on'),
                                    coreSize: 6.5,
                                    glowSize: 19.0,
                                  )
                                : Container(
                                    key: const ValueKey<String>('camera_iso_auto_dot_off'),
                                    width: 6.5,
                                    height: 6.5,
                                    decoration: BoxDecoration(
                                      shape: BoxShape.circle,
                                      color: theme.dividerColor.withValues(alpha: 0.45),
                                    ),
                                  ),
                            const SizedBox(width: 5),
                            Text(
                              _formatIso(_manualIso),
                              style: TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w600,
                                color: (_manualShutterNs != null &&
                                        _manualIso == null &&
                                        _meterStatus != 'ok')
                                    ? const Color(0xFFFFA726)
                                    : null,
                                fontFeatures: const [FontFeature.tabularFigures()],
                              ),
                            ),
                          ],
                        ),
                      ),
                      _buildParamButton(
                        key: const ValueKey<String>('camera_param_ev'),
                        onTap: () => _toggleParamPanel(_ActiveParamPanel.ev),
                        active: _activeParamPanel == _ActiveParamPanel.ev || _evSteps != 0,
                        child: Text(
                          (_manualShutterNs != null &&
                                  _manualIso != null &&
                                  _meterDeltaEv.abs() >= 0.25)
                              ? 'EV ${_meterDeltaEv >= 0 ? '+' : ''}${_meterDeltaEv.toStringAsFixed(1)}'
                              : 'EV ${_formatEv()}',
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: (_manualShutterNs != null &&
                                    _manualIso != null &&
                                    _meterDeltaEv.abs() >= 0.5)
                                ? const Color(0xFFFFA726)
                                : null,
                          ),
                        ),
                      ),
                      _buildParamButton(
                        key: const ValueKey<String>('camera_param_export'),
                        onTap: () {
                          if (_activeParamPanel != _ActiveParamPanel.none) {
                            final wasShutter = _activeParamPanel == _ActiveParamPanel.shutter;
                            final wasIso = _activeParamPanel == _ActiveParamPanel.iso;
                            setState(() {
                              _activeParamPanel = _ActiveParamPanel.none;
                              if (wasShutter) {
                                _manualShutterNs = null;
                                _shutterAnchorNs = null;
                                _shutterOffsetStops = 0.0;
                                if (widget.enableNativeCamera && Platform.isAndroid) {
                                  unawaited(CameraBridge.instance.setManualShutter(null));
                                }
                              }
                              if (wasIso) {
                                _manualIso = null;
                                _isoAnchor = null;
                                _isoOffsetStops = 0.0;
                                if (widget.enableNativeCamera && Platform.isAndroid) {
                                  unawaited(CameraBridge.instance.setManualIso(null));
                                }
                              }
                              _manualLinkProduct = null;
                            });
                          }
                          _showCameraExportSettingsSheet();
                        },
                        child: const Icon(Icons.tune, size: 17),
                      ),
                    ],
                  ),
                ),

                // 3. Middle workspace: Left = 1:1 transparent sub-preview,
                //    Right = Full-vertical-height equal rounded squares: Gallery (TOP) & Shutter (BOTTOM)
                Expanded(
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(10, 6, 10, 6),
                    child: LayoutBuilder(
                      builder: (ctx, middleBox) {
                        final availH = middleBox.maxHeight;
                        final availW = middleBox.maxWidth;
                        const colGap = 10.0;
                        const minRightW = 54.0;
                        // Left sub-preview fills the FULL available vertical height first!
                        final subSide = math.max(
                          64.0,
                          math.min(availH, availW - minRightW - colGap),
                        );
                        // Right column splits the remaining space into upper Gallery & lower Shutter squares,
                        // tightly centered around the vertical midline of the sub-preview square.
                        final rightAvailW = math.max(44.0, availW - subSide - colGap);
                        final rightGap = 6.0;
                        final squareSide = math.max(
                          40.0,
                          math.min((availH - rightGap) / 2.0, rightAvailW),
                        );
                        final cornerRadius = (squareSide * 0.16).clamp(8.0, 16.0);

                        Widget buildActionButtonsColumn({required bool activeSide, required bool isLeftSide}) {
                          return SizedBox(
                            width: squareSide,
                            height: availH,
                            child: Column(
                              mainAxisAlignment: MainAxisAlignment.center,
                              crossAxisAlignment: CrossAxisAlignment.center,
                              children: [
                                GestureDetector(
                                  key: activeSide
                                      ? const ValueKey<String>('camera_gallery_back_btn')
                                      : null,
                                  onTap: () => Navigator.of(context).pop(),
                                  child: Container(
                                    width: squareSide,
                                    height: squareSide,
                                    padding: const EdgeInsets.all(4),
                                    decoration: BoxDecoration(
                                      color: isDark
                                          ? const Color(0xFF141619)
                                          : theme.colorScheme.surfaceContainerHighest,
                                      borderRadius: BorderRadius.circular(cornerRadius),
                                      border: Border.all(
                                        color: isDark
                                            ? const Color(0xFF3A3A3A)
                                            : const Color(0xFF8A8A8A),
                                        width: 1.0,
                                      ),
                                    ),
                                    child: hasLatestThumb
                                        ? Center(
                                            child: ClipRRect(
                                              borderRadius: BorderRadius.circular(
                                                math.max(4.0, cornerRadius - 4.0),
                                              ),
                                              child: Image.file(
                                                File(latestThumb),
                                                key: activeSide
                                                    ? const ValueKey<String>('camera_gallery_thumb_img')
                                                    : null,
                                                fit: BoxFit.contain,
                                                gaplessPlayback: true,
                                                errorBuilder: (_, _, _) => const Center(
                                                  child: Icon(Icons.photo_library_outlined, size: 24),
                                                ),
                                              ),
                                            ),
                                          )
                                        : const Center(
                                            child: Icon(Icons.photo_library_outlined, size: 24),
                                          ),
                                  ),
                                ),
                                SizedBox(height: rightGap),
                                SizedBox(
                                  key: activeSide
                                      ? const ValueKey<String>('camera_shutter_group')
                                      : null,
                                  width: squareSide,
                                  height: squareSide,
                                  child: Stack(
                                    fit: StackFit.expand,
                                    children: [
                                      CustomPaint(
                                        painter: _TactileShutterPainter(
                                          isDark: isDark,
                                          capturing: _capturing,
                                          cornerRadius: cornerRadius,
                                          flashState: _flashState,
                                          flashOnLeft: isLeftSide,
                                        ),
                                      ),
                                      Row(
                                        children: isLeftSide
                                            ? [
                                                Expanded(
                                                  flex: 1,
                                                  child: GestureDetector(
                                                    key: activeSide
                                                        ? const ValueKey<String>('camera_flash_btn')
                                                        : null,
                                                    behavior: HitTestBehavior.opaque,
                                                    onTap: _toggleFlashMode,
                                                    child: const SizedBox.expand(),
                                                  ),
                                                ),
                                                Expanded(
                                                  flex: 2,
                                                  child: GestureDetector(
                                                    key: activeSide
                                                        ? const ValueKey<String>('camera_shutter_btn')
                                                        : null,
                                                    behavior: HitTestBehavior.opaque,
                                                    onTapDown: (_) => _capturePhoto(),
                                                    child: const SizedBox.expand(),
                                                  ),
                                                ),
                                              ]
                                            : [
                                                Expanded(
                                                  flex: 2,
                                                  child: GestureDetector(
                                                    key: activeSide
                                                        ? const ValueKey<String>('camera_shutter_btn')
                                                        : null,
                                                    behavior: HitTestBehavior.opaque,
                                                    onTapDown: (_) => _capturePhoto(),
                                                    child: const SizedBox.expand(),
                                                  ),
                                                ),
                                                Expanded(
                                                  flex: 1,
                                                  child: GestureDetector(
                                                    key: activeSide
                                                        ? const ValueKey<String>('camera_flash_btn')
                                                        : null,
                                                    behavior: HitTestBehavior.opaque,
                                                    onTap: _toggleFlashMode,
                                                    child: const SizedBox.expand(),
                                                  ),
                                                ),
                                              ],
                                      ),
                                    ],
                                  ),
                                ),
                              ],
                            ),
                          );
                        }

                        final subTop = math.max(0.0, (availH - subSide) / 2.0);
                        final subPreviewWidget = GestureDetector(
                          behavior: HitTestBehavior.opaque,
                          onTap: () {
                            HapticFeedback.selectionClick();
                            setState(() => _isLeftHanded = !_isLeftHanded);
                            if (_isLeftHanded) {
                              _handedAnim.forward();
                            } else {
                              _handedAnim.reverse();
                            }
                          },
                          child: SizedBox(
                            key: const ValueKey<String>('camera_subpreview_box'),
                            width: subSide,
                            height: subSide,
                            child: ColoredBox(
                              color: Colors.transparent,
                              child: Center(
                                key: const ValueKey<String>('camera_subpreview_center'),
                                child: KeyedSubtree(
                                  key: ValueKey<String>(
                                    _swapPreviews
                                        ? 'camera_subpreview_stream_hardware'
                                        : 'camera_subpreview_stream_spectral',
                                  ),
                                  child: _swapPreviews
                                      ? (_session != null && _session!.textureId >= 0
                                          ? AspectRatio(
                                              aspectRatio: _aspect.effectiveRatioForOrientation(
                                                _deviceOrientationDeg,
                                              ),
                                              child: ClipRRect(
                                                borderRadius: BorderRadius.circular(8),
                                                child: Stack(
                                                  fit: StackFit.expand,
                                                  children: [
                                                    FittedBox(
                                                      fit: BoxFit.cover,
                                                      clipBehavior: Clip.hardEdge,
                                                      child: SizedBox(
                                                        width: _session!.previewWidth.toDouble(),
                                                        height: _session!.previewHeight.toDouble(),
                                                        // Android Camera2 HAL SurfaceTexture already mirrors front camera natively.
                                                        child: CameraPage.wrapPreviewWithOrientationFix(
                                                          orientationFix: _session!.orientationFix,
                                                          child: Texture(textureId: _session!.textureId),
                                                        ),
                                                      ),
                                                    ),
                                                    if (shouldShowPreviewBlackGate(
                                                      enableNativeCamera: widget.enableNativeCamera,
                                                      opening: _opening,
                                                      readyGeneration: _readyPreviewGeneration,
                                                      sessionGeneration: _session!.sessionGeneration,
                                                    ))
                                                      const ColoredBox(color: Colors.black),
                                                  ],
                                                ),
                                              ),
                                            )
                                          : const SizedBox.shrink())
                                      : (_subPreviewImage != null
                                          ? ClipRRect(
                                              borderRadius: BorderRadius.circular(8),
                                              child: _isFrontCamera
                                                  ? Transform(
                                                      alignment: Alignment.center,
                                                      transform: Matrix4.diagonal3Values(-1.0, 1.0, 1.0),
                                                      child: RawImage(
                                                        image: _subPreviewImage,
                                                        fit: BoxFit.contain,
                                                      ),
                                                    )
                                                  : RawImage(
                                                      image: _subPreviewImage,
                                                      fit: BoxFit.contain,
                                                    ),
                                            )
                                          : const SizedBox.shrink()),
                                ),
                              ),
                            ),
                          ),
                        );

                        return ClipRect(
                          child: AnimatedBuilder(
                            animation: _handedAnim,
                            builder: (ctx, _) {
                              final t = Curves.easeInOutCubic.transform(_handedAnim.value);
                              final subLeft = (availW - subSide) * t;
                              final rightColLeft = (availW - squareSide) + (squareSide + 12.0) * t;
                              final leftColLeft = -(squareSide + 12.0) * (1.0 - t);
                              return SizedBox(
                                width: availW,
                                height: availH,
                                child: Stack(
                                  clipBehavior: Clip.hardEdge,
                                  children: [
                                    // Sub-preview slides between left-aligned (right-handed) and right-aligned (left-handed)
                                    Positioned(
                                      left: subLeft,
                                      top: subTop,
                                      width: subSide,
                                      height: subSide,
                                      child: subPreviewWidget,
                                    ),
                                    // Right-handed Gallery & Shutter column (slides out to the right)
                                    Positioned(
                                      left: rightColLeft,
                                      top: 0,
                                      width: squareSide,
                                      height: availH,
                                      child: IgnorePointer(
                                        ignoring: _isLeftHanded,
                                        child: buildActionButtonsColumn(activeSide: !_isLeftHanded, isLeftSide: false),
                                      ),
                                    ),
                                    // Left-handed Gallery & Shutter column (slides in from the left)
                                    Positioned(
                                      left: leftColLeft,
                                      top: 0,
                                      width: squareSide,
                                      height: availH,
                                      child: IgnorePointer(
                                        ignoring: !_isLeftHanded,
                                        child: buildActionButtonsColumn(activeSide: _isLeftHanded, isLeftSide: true),
                                      ),
                                    ),
                                  ],
                                ),
                              );
                            },
                          ),
                        );
                      },
                    ),
                  ),
                ),

                // 4 & 5. Spectral ribbon / inline parameter bar stacked above bottom lightplate strip
                // so the slider's downward touch buffer always wins hit-testing over the lightplate list.
                SizedBox(
                  height: _paramBarHeight + 5.0 + lightplateStripH,
                  child: Stack(
                    clipBehavior: Clip.none,
                    children: [
                      // 5. Compact bottom lightplate strip (90° CCW cards, ordered right-to-left)
                      Positioned(
                        left: 0,
                        right: 0,
                        bottom: 0,
                        height: lightplateStripH,
                        child: ListView.separated(
                          key: const ValueKey<String>('camera_lightplate_strip'),
                          controller: _lightplateScrollCtrl,
                          scrollDirection: Axis.horizontal,
                          reverse: true,
                          padding: const EdgeInsets.fromLTRB(12, 4, 12, 2),
                          itemCount: _presets.length,
                          separatorBuilder: (_, _) => const SizedBox(width: 8),
                          itemBuilder: (ctx, i) {
                            final p = _presets[i];
                            const dotSlotH = 12.0;
                            final cardLongSide = lightplateStripH - 6.0 - dotSlotH;
                            final cardShortSide = cardLongSide * 9.0 / 16.0;
                            _lastLightplateCardWidth = cardShortSide;
                            final isDefault = _defaultPresetId == p.id;
                            return Column(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                LightplatePreviewCard(
                                  key: ValueKey<String>('camera_lp_card_${p.id}'),
                                  preset: p,
                                  selected: _selectedPreset?.id == p.id,
                                  rotatedCounterClockwise: true,
                                  flipLabel: true,
                                  height: cardShortSide,
                                  width: cardLongSide,
                                  labelFontSize: 10.0,
                                  labelPadding: const EdgeInsets.symmetric(horizontal: 5, vertical: 3),
                                  onTap: () => _selectPreset(p),
                                  onLongPress: () => _setDefaultPreset(p),
                                ),
                                SizedBox(
                                  width: cardShortSide,
                                  height: dotSlotH,
                                  child: Center(
                                    child: isDefault
                                        ? GlowDotAsset.green(
                                            key: ValueKey<String>('camera_lp_default_dot_${p.id}'),
                                            coreSize: 5.5,
                                            glowSize: 13.0,
                                          )
                                        : const SizedBox.shrink(),
                                  ),
                                ),
                              ],
                            );
                          },
                        ),
                      ),
                      // 4. Real-time spectral sensory ribbon (directly above lightplate strip)
                      Positioned(
                        left: 7,
                        right: 7,
                        top: 0,
                        height: _paramBarHeight,
                        child: CameraSpectralRibbon(
                          height: _paramBarHeight,
                          isImagingPreset: _selectedPreset == null ||
                              _selectedPreset!.presetKind == FilmPresetKind.imaging ||
                              _selectedPreset!.spectralInitConfig == null,
                          layers: _workingLayers ?? _selectedPreset?.layers ?? const [],
                          spectralConfig: _workingSpectralConfig,
                          onSenseKeypointMoved: _onRibbonKeypointMoved,
                          onSenseKeypointReset: _onRibbonKeypointReset,
                        ),
                      ),
                      // Inline parameter bar overlaid on top with downward touch priority over lightplate strip
                      if (hasInlineBar) ...[
                        Positioned(
                          left: 7,
                          right: 7,
                          top: -2,
                          height: _paramBarHeight + 6.0,
                          child: IgnorePointer(
                            child: DecoratedBox(
                              decoration: BoxDecoration(
                                color: theme.scaffoldBackgroundColor,
                                borderRadius: BorderRadius.circular(8),
                              ),
                            ),
                          ),
                        ),
                        Positioned(
                          left: 7,
                          right: 7,
                          top: 0,
                          height: (_activeParamPanel == _ActiveParamPanel.shutter ||
                                  _activeParamPanel == _ActiveParamPanel.iso ||
                                  _activeParamPanel == _ActiveParamPanel.ev)
                              ? _paramBarHeight + 16.0
                              : _paramBarHeight,
                          child: _buildInlineParamBar(theme),
                        ),
                      ],
                    ],
                  ),
                ),
              ],
            );
          },
        ),
      ),
          AnimatedBuilder(
            animation: _screenFillAnim,
            builder: (context, _) {
              final raw = _screenFillAnim.value;
              if (raw <= 0.001) return const SizedBox.shrink();
              final opacity = Curves.easeInOutCubic.transform(raw).clamp(0.0, 1.0);
              final topInset = MediaQuery.paddingOf(context).top;
              return Positioned.fill(
                child: AbsorbPointer(
                  absorbing: true,
                  child: Opacity(
                    key: const ValueKey<String>('camera_screen_fill_overlay'),
                    opacity: opacity,
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        const ColoredBox(color: Colors.white),
                        Positioned(
                          top: topInset + 28,
                          left: 0,
                          right: 0,
                          child: Center(
                            child: SizedBox(
                              key: const ValueKey<String>('camera_screen_fill_gaze_dot'),
                              width: 76,
                              height: 76,
                              child: Stack(
                                alignment: Alignment.center,
                                children: [
                                  Container(
                                    width: 76,
                                    height: 76,
                                    decoration: const BoxDecoration(
                                      shape: BoxShape.circle,
                                      gradient: RadialGradient(
                                        colors: [
                                          Color(0x99FF1744),
                                          Color(0x44FF1744),
                                          Color(0x00FF1744),
                                        ],
                                        stops: [0.22, 0.58, 1.0],
                                      ),
                                    ),
                                  ),
                                  Container(
                                    width: 34,
                                    height: 34,
                                    decoration: const BoxDecoration(
                                      shape: BoxShape.circle,
                                      gradient: RadialGradient(
                                        colors: [
                                          Color(0xFFFF6E7A),
                                          Color(0xFFFF1744),
                                          Color(0xFFE5002B),
                                        ],
                                        stops: [0.0, 0.55, 1.0],
                                      ),
                                      boxShadow: [
                                        BoxShadow(
                                          color: Color(0xBBFF1744),
                                          blurRadius: 18,
                                          spreadRadius: 4,
                                        ),
                                      ],
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              );
            },
          ),
        ],
      ),
    );
  }
}

class _AfAeOverlayPainter extends CustomPainter {
  const _AfAeOverlayPainter({
    required this.state,
    required this.afNorm,
    required this.aeNorm,
    required this.draggingAe,
    this.draggingAf = false,
    this.showAeRing = true,
  });

  final _AfAeLockState state;
  final Offset? afNorm;
  final Offset? aeNorm;
  final bool draggingAe;
  final bool draggingAf;
  final bool showAeRing;

  void _drawDashedCircle(Canvas canvas, Offset center, double radius, Paint paint) {
    const segments = 32;
    const step = (math.pi * 2.0) / segments;
    const sweep = step * 0.56;
    final rect = Rect.fromCircle(center: center, radius: radius);
    for (var i = 0; i < segments; i++) {
      canvas.drawArc(rect, i * step, sweep, false, paint);
    }
  }

  @override
  void paint(Canvas canvas, Size size) {
    if (state == _AfAeLockState.auto || afNorm == null) return;
    canvas.save();
    canvas.clipRect(Offset.zero & size);

    final afPt = Offset(afNorm!.dx * size.width, afNorm!.dy * size.height);
    final isPermanent = state == _AfAeLockState.permanent;
    final isSplitAe = isPermanent && aeNorm != null;
    final aeRangeRadius = CameraPage.computeSpotAeRingRadius(size);

    // Draw connecting line when AE is split from AF
    if (showAeRing && isSplitAe) {
      final aePt = Offset(aeNorm!.dx * size.width, aeNorm!.dy * size.height);
      if ((aePt - afPt).distance > 18) {
        final linePaint = Paint()
          ..color = const Color(0xAAFFFFFF)
          ..strokeWidth = 1.2
          ..style = PaintingStyle.stroke;
        canvas.drawLine(afPt, aePt, linePaint);
      }
    }

    // AF focus ring (unchanged 26dp size; represents focus point only)
    final afColor = draggingAf
        ? const Color(0xFF40E0D0)
        : (isPermanent ? const Color(0xFFFFC107) : const Color(0xF0FFFFFF));
    final afOutline = Paint()
      ..color = const Color(0x99000000)
      ..strokeWidth = 3.2
      ..style = PaintingStyle.stroke;
    final afStroke = Paint()
      ..color = afColor
      ..strokeWidth = 1.8
      ..style = PaintingStyle.stroke;

    const afRadius = CameraPage.kAfRingRadius;
    canvas.drawCircle(afPt, afRadius, afOutline);
    canvas.drawCircle(afPt, afRadius, afStroke);
    if (isPermanent) {
      // Inner lock ring indicating permanent AF lock
      canvas.drawCircle(afPt, afRadius - 6.0, afStroke..strokeWidth = 1.1);
    }

    // AE metering range ring (shown both in merged tap/lock mode and split-AE mode)
    if (showAeRing) {
      final aePt = isSplitAe
          ? Offset(aeNorm!.dx * size.width, aeNorm!.dy * size.height)
          : afPt;
      final aeColor = draggingAe
          ? const Color(0xFF40E0D0)
          : (isPermanent ? const Color(0xE6FFD54F) : const Color(0xD8FFFFFF));
      final aeOutline = Paint()
        ..color = const Color(0x77000000)
        ..strokeWidth = isSplitAe ? 3.0 : 2.6
        ..style = PaintingStyle.stroke;
      final aeStroke = Paint()
        ..color = aeColor
        ..strokeWidth = isSplitAe ? 1.6 : 1.3
        ..style = PaintingStyle.stroke;

      if (isSplitAe) {
        // Split AE ring: full metering-range circle + center sun anchor
        canvas.drawCircle(aePt, aeRangeRadius, aeOutline);
        canvas.drawCircle(aePt, aeRangeRadius, aeStroke);
        final tickPaint = Paint()
          ..color = aeColor
          ..strokeWidth = 1.5
          ..strokeCap = StrokeCap.round;
        for (var i = 0; i < 8; i++) {
          final ang = i * (math.pi / 4.0);
          final p1 = aePt + Offset(math.cos(ang) * 7.5, math.sin(ang) * 7.5);
          final p2 = aePt + Offset(math.cos(ang) * 11.5, math.sin(ang) * 11.5);
          canvas.drawLine(p1, p2, tickPaint);
        }
        canvas.drawCircle(aePt, 4.0, Paint()..color = aeColor);
      } else {
        // Merged tap / long-press lock: outer dashed metering-range ring concentric with AF ring
        _drawDashedCircle(canvas, aePt, aeRangeRadius, aeOutline);
        _drawDashedCircle(canvas, aePt, aeRangeRadius, aeStroke);
      }
    }

    canvas.restore();
  }

  @override
  bool shouldRepaint(covariant _AfAeOverlayPainter oldDelegate) =>
      oldDelegate.state != state ||
      oldDelegate.afNorm != afNorm ||
      oldDelegate.aeNorm != aeNorm ||
      oldDelegate.draggingAe != draggingAe ||
      oldDelegate.draggingAf != draggingAf ||
      oldDelegate.showAeRing != showAeRing;
}

/// Industrial tactile rounded-square shutter button modeled after `TactileRulerSlider`:
/// recessed dark machined bezel + brushed-alloy rounded-square keycap + precision etched grip lines.
class _TactileShutterPainter extends CustomPainter {
  const _TactileShutterPainter({
    required this.isDark,
    required this.capturing,
    required this.cornerRadius,
    this.flashState = CameraFlashState.off,
    this.flashOnLeft = false,
  });

  final bool isDark;
  final bool capturing;
  final double cornerRadius;
  final CameraFlashState flashState;
  final bool flashOnLeft;

  @override
  void paint(Canvas canvas, Size size) {
    final outerRect = Offset.zero & size;
    final outerRRect = RRect.fromRectAndRadius(outerRect, Radius.circular(cornerRadius));

    // 1. Subtle bottom chamfer reflection under outer machined housing (matching slider groove)
    canvas.drawLine(
      Offset(cornerRadius * 0.6, size.height - 0.4),
      Offset(size.width - cornerRadius * 0.6, size.height - 0.4),
      Paint()
        ..color = Colors.white.withValues(alpha: isDark ? 0.12 : 0.72)
        ..strokeWidth = 0.9,
    );

    // 2. Recessed machined groove housing
    canvas.drawRRect(
      outerRRect,
      Paint()..color = isDark ? const Color(0xFF070707) : const Color(0xFFCFD3D8),
    );
    canvas.save();
    canvas.clipRRect(outerRRect);
    canvas.drawRect(
      outerRect,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          stops: const [0.0, 0.30, 1.0],
          colors: isDark
              ? [
                  Colors.black.withValues(alpha: 0.65),
                  Colors.transparent,
                  Colors.black.withValues(alpha: 0.22),
                ]
              : [
                  Colors.black.withValues(alpha: 0.16),
                  Colors.transparent,
                  Colors.white.withValues(alpha: 0.38),
                ],
        ).createShader(outerRect),
    );
    canvas.restore();

    // Fluorescent groove glow: red while capturing (blocks re-trigger) or flash preparing, green when flash ready
    final Color? grooveGlowColor = CameraPage.resolveShutterGrooveGlowColor(
      capturing: capturing,
      flashState: flashState,
    );
    if (grooveGlowColor != null) {
      canvas.drawRRect(
        outerRRect.deflate(1.2),
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 4.2
          ..color = grooveGlowColor.withValues(alpha: 0.55)
          ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 4.0),
      );
      canvas.drawRRect(
        outerRRect.deflate(1.4),
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2.0
          ..color = grooveGlowColor.withValues(alpha: 0.95),
      );
    }

    // Machined housing rim
    canvas.drawRRect(
      outerRRect.deflate(0.5),
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.0
        ..color = grooveGlowColor != null
            ? grooveGlowColor.withValues(alpha: 0.85)
            : (isDark ? const Color(0xFF343434) : const Color(0xFF9EA4AC)),
    );

    // 3. Split inner area into Shutter (2/3 inner) + Flash (1/3 outer edge), mirrored for left-handed mode
    final inset = 4.2;
    final innerTotal = outerRect.deflate(inset);
    final innerRadius = math.max(4.0, cornerRadius - inset * 0.65);
    const splitGap = 2.6;
    final usableW = math.max(8.0, innerTotal.width - splitGap);
    final flashW = usableW / 3.0;
    final shutterW = usableW - flashW;

    final Rect shutterBaseRect;
    final Rect flashBaseRect;
    if (flashOnLeft) {
      flashBaseRect = Rect.fromLTWH(innerTotal.left, innerTotal.top, flashW, innerTotal.height);
      shutterBaseRect = Rect.fromLTWH(
        flashBaseRect.right + splitGap,
        innerTotal.top,
        shutterW,
        innerTotal.height,
      );
    } else {
      shutterBaseRect = Rect.fromLTWH(innerTotal.left, innerTotal.top, shutterW, innerTotal.height);
      flashBaseRect = Rect.fromLTWH(
        shutterBaseRect.right + splitGap,
        innerTotal.top,
        flashW,
        innerTotal.height,
      );
    }

    final shutterRect = capturing ? shutterBaseRect.deflate(1.2) : shutterBaseRect;
    final flashRect = flashBaseRect;
    final innerCorner = Radius.circular(innerRadius);
    const seamCorner = Radius.circular(3.0);

    final RRect shutterRRect = flashOnLeft
        ? RRect.fromRectAndCorners(
            shutterRect,
            topLeft: seamCorner,
            bottomLeft: seamCorner,
            topRight: innerCorner,
            bottomRight: innerCorner,
          )
        : RRect.fromRectAndCorners(
            shutterRect,
            topLeft: innerCorner,
            bottomLeft: innerCorner,
            topRight: seamCorner,
            bottomRight: seamCorner,
          );

    final RRect flashRRect = flashOnLeft
        ? RRect.fromRectAndCorners(
            flashRect,
            topLeft: innerCorner,
            bottomLeft: innerCorner,
            topRight: seamCorner,
            bottomRight: seamCorner,
          )
        : RRect.fromRectAndCorners(
            flashRect,
            topLeft: seamCorner,
            bottomLeft: seamCorner,
            topRight: innerCorner,
            bottomRight: innerCorner,
          );

    void paintAlloyCap(RRect rrect, Rect rect, {required bool pressed}) {
      if (!isDark) {
        canvas.drawRRect(
          rrect.shift(const Offset(0, 1.2)),
          Paint()
            ..color = Colors.black.withValues(alpha: pressed ? 0.10 : 0.18)
            ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 2.0),
        );
      }
      final alloyColors = isDark
          ? (pressed
              ? const [
                  Color(0xFF383838),
                  Color(0xFF2B2B2B),
                  Color(0xFF222222),
                  Color(0xFF191919),
                  Color(0xFF141414),
                ]
              : const [
                  Color(0xFF5C5C5C),
                  Color(0xFF424242),
                  Color(0xFF323232),
                  Color(0xFF242424),
                  Color(0xFF1B1B1B),
                ])
          : (pressed
              ? const [
                  Color(0xFFDCDFE4),
                  Color(0xFFD0D4DA),
                  Color(0xFFC7CBD2),
                  Color(0xFFBEC3CB),
                  Color(0xFFB5BBC3),
                ]
              : const [
                  Color(0xFFFAFAFA),
                  Color(0xFFEEF0F3),
                  Color(0xFFE2E5E9),
                  Color(0xFFD8DCE1),
                  Color(0xFFCDD2D8),
                ]);
      canvas.drawRRect(
        rrect,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            stops: const [0.0, 0.18, 0.52, 0.86, 1.0],
            colors: alloyColors,
          ).createShader(rect),
      );
      canvas.drawRRect(
        rrect.deflate(0.5),
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 0.9
          ..color = Colors.white.withValues(alpha: isDark ? 0.18 : 0.65),
      );
    }

    paintAlloyCap(shutterRRect, shutterRect, pressed: capturing);
    paintAlloyCap(flashRRect, flashRect, pressed: flashState != CameraFlashState.off);

    // 4. Precision etched tactile grip lines on shutter cap
    final cx = shutterRect.center.dx;
    final cy = shutterRect.center.dy;
    final lineHalfW = shutterRect.width * 0.28;
    final spacing = (shutterRect.height * 0.11).clamp(4.5, 8.0);
    final grooveShadow = Paint()
      ..color = Colors.black.withValues(alpha: isDark ? 0.62 : 0.30)
      ..strokeWidth = 1.2
      ..strokeCap = StrokeCap.round;
    final grooveHighlight = Paint()
      ..color = Colors.white.withValues(alpha: isDark ? 0.18 : 0.55)
      ..strokeWidth = 0.85
      ..strokeCap = StrokeCap.round;

    for (final offset in [-spacing, 0.0, spacing]) {
      final hw = offset == 0.0 ? lineHalfW * 1.15 : lineHalfW * 0.80;
      final y = cy + offset;
      canvas.drawLine(Offset(cx - hw, y), Offset(cx + hw, y), grooveShadow);
      canvas.drawLine(Offset(cx - hw, y + 1.0), Offset(cx + hw, y + 1.0), grooveHighlight);
    }

    // 5. Flash button symbol + fluorescent white indicator LED when active
    final fx = flashRect.center.dx;
    final fy = flashRect.center.dy;
    final boltH = (flashRect.height * 0.24).clamp(10.0, 18.0);
    final boltW = (flashRect.width * 0.38).clamp(5.0, 10.0);
    final boltPath = Path()
      ..moveTo(fx + boltW * 0.15, fy - boltH * 0.5)
      ..lineTo(fx - boltW * 0.45, fy + boltH * 0.04)
      ..lineTo(fx + boltW * 0.05, fy + boltH * 0.04)
      ..lineTo(fx - boltW * 0.15, fy + boltH * 0.5)
      ..lineTo(fx + boltW * 0.45, fy - boltH * 0.04)
      ..lineTo(fx - boltW * 0.05, fy - boltH * 0.04)
      ..close();

    final flashActive = flashState != CameraFlashState.off;
    canvas.drawPath(
      boltPath,
      Paint()
        ..color = flashActive
            ? Colors.white.withValues(alpha: 0.95)
            : (isDark ? Colors.white.withValues(alpha: 0.45) : Colors.black.withValues(alpha: 0.45))
        ..style = PaintingStyle.fill,
    );

    // Fluorescent white indicator light on the flash button when flash mode is active
    final ledCenter = Offset(fx, flashRect.top + math.max(8.5, flashRect.height * 0.16));
    paintRadiantIndicatorLed(
      canvas,
      ledCenter,
      active: flashActive,
      glowColor: const Color(0xFFFFFFFF),
      coreColor: const Color(0xFFFFFFFF),
      offColor: isDark
          ? Colors.black.withValues(alpha: 0.55)
          : Colors.black.withValues(alpha: 0.22),
      haloRadius: 6.2,
      haloBlur: 4.5,
      haloAlpha: 0.72,
      coreRadius: 2.7,
      offRadius: 2.2,
    );
  }

  @override
  bool shouldRepaint(covariant _TactileShutterPainter oldDelegate) =>
      oldDelegate.isDark != isDark ||
      oldDelegate.capturing != capturing ||
      oldDelegate.cornerRadius != cornerRadius ||
      oldDelegate.flashState != flashState ||
      oldDelegate.flashOnLeft != flashOnLeft;
}

class _AdditiveBlendLayer extends SingleChildRenderObjectWidget {
  const _AdditiveBlendLayer({
    super.key,
    required this.opacity,
    super.child,
  });

  final double opacity;

  @override
  RenderObject createRenderObject(BuildContext context) {
    return _RenderAdditiveBlendLayer(opacity: opacity);
  }

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderAdditiveBlendLayer renderObject,
  ) {
    renderObject.opacity = opacity;
  }
}

class _RenderAdditiveBlendLayer extends RenderProxyBox {
  _RenderAdditiveBlendLayer({required double opacity}) {
    _opacity = opacity;
  }

  late double _opacity;
  double get opacity => _opacity;
  set opacity(double value) {
    if (_opacity == value) return;
    _opacity = value;
    markNeedsPaint();
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (child == null) return;
    final alpha = (_opacity.clamp(0.0, 1.0) * 255).round();
    final paint = Paint()
      ..blendMode = BlendMode.plus
      ..color = Color.fromARGB(alpha, 255, 255, 255);
    context.canvas.saveLayer(offset & size, paint);
    context.paintChild(child!, offset);
    context.canvas.restore();
  }
}

/// Formats a camera lens zoom label as a pure number (no `x` or text prefixes).
/// A single front camera always displays as `'1'`.
String formatCameraLensZoomNumber(
  CameraLensInfo lens, {
  required bool isSingleFront,
}) {
  if (isSingleFront) return '1';
  double? val;
  final match = RegExp(r'(\d+(?:\.\d+)?)').firstMatch(lens.label);
  if (match != null) {
    val = double.tryParse(match.group(1)!);
  }
  val ??= lens.zoomRatio;
  if (!val.isFinite || val <= 0.0) {
    val = 1.0;
  }
  final rounded = (val * 10.0).round() / 10.0;
  if ((rounded - rounded.roundToDouble()).abs() < 1e-4) {
    return rounded.round().toString();
  }
  return rounded.toStringAsFixed(1);
}

/// Solid, opaque edge-docked lens selector tabs seamlessly extending from the
/// bottom preview bezel with concave outer fillets.
///
/// - Rear lenses sit inside a bottom-center horizontal rounded tab.
/// - Front lens(es) sit inside a matching bottom-right horizontal rounded tab
///   (never stacked vertically even on multi-front-camera devices).
/// - Each lens is a rounded square button with a fluorescent green LED at
///   top-center when active and a pure-number zoom label slightly below center.
/// Shared radiant LED renderer used by both the flash indicator white LED
/// and the camera lens zoom button fluorescent green LED.
void paintRadiantIndicatorLed(
  Canvas canvas,
  Offset center, {
  required bool active,
  required Color glowColor,
  required Color coreColor,
  required Color offColor,
  double haloRadius = 6.2,
  double haloBlur = 4.5,
  double haloAlpha = 0.72,
  double outerBloomRadius = 0.0,
  double outerBloomBlur = 0.0,
  double outerBloomAlpha = 0.0,
  double coreRadius = 2.7,
  double offRadius = 2.2,
}) {
  if (active) {
    if (outerBloomRadius > 0.0 && outerBloomAlpha > 0.0) {
      canvas.drawCircle(
        center,
        outerBloomRadius,
        Paint()
          ..color = glowColor.withValues(alpha: outerBloomAlpha)
          ..maskFilter = MaskFilter.blur(BlurStyle.normal, outerBloomBlur),
      );
    }
    canvas.drawCircle(
      center,
      haloRadius,
      Paint()
        ..color = glowColor.withValues(alpha: haloAlpha)
        ..maskFilter = MaskFilter.blur(BlurStyle.normal, haloBlur),
    );
    canvas.drawCircle(
      center,
      coreRadius,
      Paint()..color = coreColor,
    );
  } else {
    canvas.drawCircle(
      center,
      offRadius,
      Paint()..color = offColor,
    );
  }
}

class _RadiantLedDot extends StatelessWidget {
  const _RadiantLedDot({
    super.key,
    required this.active,
    required this.glowColor,
    required this.coreColor,
    required this.offColor,
    required this.isDark,
  });

  final bool active;
  final Color glowColor;
  final Color coreColor;
  final Color offColor;
  final bool isDark;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: 5.4,
      height: 5.4,
      child: CustomPaint(
        painter: _RadiantLedDotPainter(
          active: active,
          glowColor: glowColor,
          coreColor: coreColor,
          offColor: offColor,
          isDark: isDark,
        ),
      ),
    );
  }
}

class _RadiantLedDotPainter extends CustomPainter {
  const _RadiantLedDotPainter({
    required this.active,
    required this.glowColor,
    required this.coreColor,
    required this.offColor,
    required this.isDark,
  });

  final bool active;
  final Color glowColor;
  final Color coreColor;
  final Color offColor;
  final bool isDark;

  @override
  void paint(Canvas canvas, Size size) {
    paintRadiantIndicatorLed(
      canvas,
      Offset(size.width * 0.5, size.height * 0.5),
      active: active,
      glowColor: glowColor,
      coreColor: coreColor,
      offColor: offColor,
      haloRadius: 6.2,
      haloBlur: 4.5,
      haloAlpha: isDark ? 0.80 : 0.72,
      outerBloomRadius: 9.2,
      outerBloomBlur: 6.8,
      outerBloomAlpha: isDark ? 0.34 : 0.26,
      coreRadius: 2.3,
      offRadius: 2.0,
    );
  }

  @override
  bool shouldRepaint(covariant _RadiantLedDotPainter oldDelegate) =>
      oldDelegate.active != active ||
      oldDelegate.glowColor != glowColor ||
      oldDelegate.coreColor != coreColor ||
      oldDelegate.offColor != offColor ||
      oldDelegate.isDark != isDark;
}

class CameraLensDockOverlay extends StatelessWidget {
  const CameraLensDockOverlay({
    super.key,
    required this.lenses,
    required this.activeLensId,
    required this.previewWidth,
    required this.onSelectLens,
    this.handedProgress = 0.0,
  });

  final List<CameraLensInfo> lenses;
  final String? activeLensId;
  final double previewWidth;
  final ValueChanged<CameraLensInfo> onSelectLens;

  /// `0.0` = right-handed (front dock at bottom-right),
  /// `1.0` = left-handed (front dock at bottom-left).
  final double handedProgress;

  @override
  Widget build(BuildContext context) {
    final backLenses = lenses.where((l) => !l.isFront).toList();
    final frontLenses = lenses.where((l) => l.isFront).toList();
    final showBack =
        backLenses.length > 1 || (backLenses.isNotEmpty && frontLenses.isNotEmpty);
    final showFront = frontLenses.isNotEmpty;
    if (!showBack && !showFront) {
      return const SizedBox.shrink();
    }

    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final shellColor = theme.scaffoldBackgroundColor;
    final bezelBorderColor = theme.dividerColor.withValues(alpha: isDark ? 0.65 : 0.78);
    // Solid opaque fill matching `_buildParamButton`'s visual surface color
    // (`surfaceContainerHigh` @ 0.72 over `scaffoldBackgroundColor`).
    final paramMatchedFill = Color.alphaBlend(
      theme.colorScheme.surfaceContainerHigh.withValues(alpha: 0.72),
      theme.scaffoldBackgroundColor,
    );
    final paramMatchedBorder = theme.dividerColor;

    const double targetBtn = 38.0;
    const double minBtn = 28.0;
    const double gap = 4.0;
    const double padH = 5.0;
    const double padTop = 5.0;
    const double padBot = 4.0;
    const double rFillet = 9.0;
    const double rTop = 9.0;
    const double minGroupGap = 6.0;

    double tabBodyW(int count, double btn) {
      if (count <= 0) return 0.0;
      return padH * 2 + count * btn + math.max(0, count - 1) * gap;
    }

    double btnSize = targetBtn;
    if (showBack && showFront) {
      final totalCount = backLenses.length + frontLenses.length;
      final fixedOverhead = (padH * 4) +
          math.max(0, backLenses.length - 1) * gap +
          math.max(0, frontLenses.length - 1) * gap +
          rFillet * 3 +
          minGroupGap +
          6.0;
      final maxFitBtn = (previewWidth - fixedOverhead) / totalCount;
      if (maxFitBtn < btnSize) {
        btnSize = maxFitBtn.clamp(minBtn, targetBtn);
      }
    } else {
      final count = showBack ? backLenses.length : frontLenses.length;
      final fixedOverhead =
          padH * 2 + math.max(0, count - 1) * gap + rFillet * 2 + 8.0;
      final maxFitBtn = (previewWidth - fixedOverhead) / math.max(1, count);
      if (maxFitBtn < btnSize) {
        btnSize = maxFitBtn.clamp(minBtn, targetBtn);
      }
    }

    final double tabH = padTop + btnSize + padBot;
    final double backBodyW = showBack ? tabBodyW(backLenses.length, btnSize) : 0.0;
    final double frontBodyW = showFront ? tabBodyW(frontLenses.length, btnSize) : 0.0;
    final double backTotalW = showBack ? backBodyW + rFillet * 2 : 0.0;
    final double frontTotalW = showFront ? frontBodyW + rFillet : 0.0;

    final t = handedProgress.clamp(0.0, 1.0);
    final centeredBackLeft = (previewWidth - backTotalW) * 0.5;
    double backLeftRight = centeredBackLeft;
    double backLeftLeft = centeredBackLeft;
    if (showBack && showFront) {
      final frontLeftWhenRight = previewWidth - frontTotalW;
      if (backLeftRight + backTotalW + minGroupGap > frontLeftWhenRight) {
        backLeftRight = math.max(2.0, frontLeftWhenRight - minGroupGap - backTotalW);
      }
      final frontRightWhenLeft = frontTotalW;
      if (backLeftLeft < frontRightWhenLeft + minGroupGap) {
        backLeftLeft = math.min(
          math.max(2.0, previewWidth - backTotalW - 2.0),
          frontRightWhenLeft + minGroupGap,
        );
      }
    }
    final double backLeft = backLeftRight + (backLeftLeft - backLeftRight) * t;

    Widget buildLensButton(
      CameraLensInfo lens, {
      required bool isSingleFront,
      required bool assignKeys,
    }) {
      final sel = lens.id == activeLensId;
      final label = formatCameraLensZoomNumber(lens, isSingleFront: isSingleFront);
      final textColor = sel
          ? theme.colorScheme.onSurface
          : theme.colorScheme.onSurface.withValues(alpha: 0.78);
      final offLedColor = isDark
          ? Colors.black.withValues(alpha: 0.50)
          : Colors.black.withValues(alpha: 0.22);

      return GestureDetector(
        key: assignKeys
            ? ValueKey<String>(
                lens.isFront
                    ? 'camera_lens_front_btn_${lens.id}'
                    : 'camera_lens_back_btn_${lens.id}',
              )
            : null,
        behavior: HitTestBehavior.opaque,
        onTap: () => onSelectLens(lens),
        child: Container(
          width: btnSize,
          height: btnSize,
          decoration: BoxDecoration(
            color: paramMatchedFill,
            borderRadius: BorderRadius.circular(6),
            border: Border.all(color: paramMatchedBorder, width: 1.0),
          ),
          child: Stack(
            clipBehavior: Clip.none,
            children: [
              Positioned(
                top: (btnSize * 0.14).clamp(4.0, 6.0),
                left: 0,
                right: 0,
                child: Center(
                  child: _RadiantLedDot(
                    key: assignKeys
                        ? ValueKey<String>(
                            sel
                                ? 'camera_lens_led_on_${lens.id}'
                                : 'camera_lens_led_off_${lens.id}',
                          )
                        : null,
                    active: sel,
                    glowColor: const Color(0xFF00E676),
                    coreColor: const Color(0xFFB4FFD8),
                    offColor: offLedColor,
                    isDark: isDark,
                  ),
                ),
              ),
              Positioned(
                top: btnSize * 0.34,
                left: 2,
                right: 2,
                bottom: 2,
                child: Center(
                  child: FittedBox(
                    fit: BoxFit.scaleDown,
                    child: Text(
                      label,
                      style: TextStyle(
                        fontSize: 12.0,
                        height: 1.0,
                        fontWeight: FontWeight.w600,
                        color: textColor,
                        fontFeatures: const [FontFeature.tabularFigures()],
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
      );
    }

    Widget buildLensRow(
      List<CameraLensInfo> group, {
      required bool isSingleFront,
      required bool assignKeys,
    }) {
      return Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          for (int i = 0; i < group.length; i++) ...[
            if (i > 0) const SizedBox(width: gap),
            buildLensButton(
              group[i],
              isSingleFront: isSingleFront,
              assignKeys: assignKeys,
            ),
          ],
        ],
      );
    }

    final rightFrontActive = t < 0.5;
    final showRightFront = showFront && t < 0.999;
    final showLeftFront = showFront && t > 0.001;

    return ClipRect(
      child: Stack(
        fit: StackFit.expand,
        children: [
          if (showBack)
            Positioned(
              key: const ValueKey<String>('camera_lens_back_dock'),
              left: backLeft,
              bottom: 0,
              width: backTotalW,
              height: tabH,
              child: CustomPaint(
                painter: _EdgeDockedLensTabPainter(
                  fillColor: shellColor,
                  borderColor: bezelBorderColor,
                  filletRadius: rFillet,
                  cornerRadius: rTop,
                  dockMode: _EdgeDockedTabMode.center,
                ),
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(
                    rFillet + padH,
                    padTop,
                    rFillet + padH,
                    padBot,
                  ),
                  child: GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onTap: () {},
                    child: buildLensRow(
                      backLenses,
                      isSingleFront: false,
                      assignKeys: true,
                    ),
                  ),
                ),
              ),
            ),
          if (showRightFront)
            Positioned(
              key: rightFrontActive
                  ? const ValueKey<String>('camera_lens_front_dock')
                  : null,
              right: -(frontTotalW + 12.0) * t,
              bottom: 0,
              width: frontTotalW,
              height: tabH + rFillet,
              child: IgnorePointer(
                ignoring: !rightFrontActive,
                child: CustomPaint(
                  painter: _EdgeDockedLensTabPainter(
                    fillColor: shellColor,
                    borderColor: bezelBorderColor,
                    filletRadius: rFillet,
                    cornerRadius: rTop,
                    dockMode: _EdgeDockedTabMode.rightCorner,
                  ),
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(
                      rFillet + padH,
                      rFillet + padTop,
                      padH,
                      padBot,
                    ),
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: () {},
                      child: buildLensRow(
                        frontLenses,
                        isSingleFront: frontLenses.length == 1,
                        assignKeys: rightFrontActive,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          if (showLeftFront)
            Positioned(
              key: !rightFrontActive
                  ? const ValueKey<String>('camera_lens_front_dock')
                  : null,
              left: -(frontTotalW + 12.0) * (1.0 - t),
              bottom: 0,
              width: frontTotalW,
              height: tabH + rFillet,
              child: IgnorePointer(
                ignoring: rightFrontActive,
                child: CustomPaint(
                  painter: _EdgeDockedLensTabPainter(
                    fillColor: shellColor,
                    borderColor: bezelBorderColor,
                    filletRadius: rFillet,
                    cornerRadius: rTop,
                    dockMode: _EdgeDockedTabMode.leftCorner,
                  ),
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(
                      padH,
                      rFillet + padTop,
                      rFillet + padH,
                      padBot,
                    ),
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: () {},
                      child: buildLensRow(
                        frontLenses,
                        isSingleFront: frontLenses.length == 1,
                        assignKeys: !rightFrontActive,
                      ),
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

enum _EdgeDockedTabMode {
  center,
  rightCorner,
  leftCorner,
}

class _EdgeDockedLensTabPainter extends CustomPainter {
  const _EdgeDockedLensTabPainter({
    required this.fillColor,
    required this.borderColor,
    required this.filletRadius,
    required this.cornerRadius,
    required this.dockMode,
  });

  final Color fillColor;
  final Color borderColor;
  final double filletRadius;
  final double cornerRadius;
  final _EdgeDockedTabMode dockMode;

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width;
    final h = size.height;
    final rf = filletRadius;
    final rt = cornerRadius;

    final fillPath = Path();
    final strokePath = Path();

    switch (dockMode) {
      case _EdgeDockedTabMode.center:
        // Bottom-center tab with concave outer fillets on both bottom-left and bottom-right
        strokePath
          ..moveTo(0, h)
          ..arcToPoint(
            Offset(rf, h - rf),
            radius: Radius.circular(rf),
            clockwise: false,
          )
          ..lineTo(rf, rt)
          ..arcToPoint(
            Offset(rf + rt, 0),
            radius: Radius.circular(rt),
            clockwise: true,
          )
          ..lineTo(w - rf - rt, 0)
          ..arcToPoint(
            Offset(w - rf, rt),
            radius: Radius.circular(rt),
            clockwise: true,
          )
          ..lineTo(w - rf, h - rf)
          ..arcToPoint(
            Offset(w, h),
            radius: Radius.circular(rf),
            clockwise: false,
          );

        fillPath
          ..addPath(strokePath, Offset.zero)
          ..lineTo(w, h + 1.5)
          ..lineTo(0, h + 1.5)
          ..close();

      case _EdgeDockedTabMode.rightCorner:
        // Bottom-right corner tab: concave fillet on bottom-left & top-right edge transition
        strokePath
          ..moveTo(0, h)
          ..arcToPoint(
            Offset(rf, h - rf),
            radius: Radius.circular(rf),
            clockwise: false,
          )
          ..lineTo(rf, rf + rt)
          ..arcToPoint(
            Offset(rf + rt, rf),
            radius: Radius.circular(rt),
            clockwise: true,
          )
          ..lineTo(w - rf, rf)
          ..arcToPoint(
            Offset(w, 0),
            radius: Radius.circular(rf),
            clockwise: false,
          );

        fillPath
          ..addPath(strokePath, Offset.zero)
          ..lineTo(w + 1.5, 0)
          ..lineTo(w + 1.5, h + 1.5)
          ..lineTo(0, h + 1.5)
          ..close();

      case _EdgeDockedTabMode.leftCorner:
        // Bottom-left corner tab: mirrored concave fillet on top-left & bottom-right edge transition
        strokePath
          ..moveTo(0, 0)
          ..arcToPoint(
            Offset(rf, rf),
            radius: Radius.circular(rf),
            clockwise: false,
          )
          ..lineTo(w - rf - rt, rf)
          ..arcToPoint(
            Offset(w - rf, rf + rt),
            radius: Radius.circular(rt),
            clockwise: true,
          )
          ..lineTo(w - rf, h - rf)
          ..arcToPoint(
            Offset(w, h),
            radius: Radius.circular(rf),
            clockwise: false,
          );

        fillPath
          ..addPath(strokePath, Offset.zero)
          ..lineTo(w, h + 1.5)
          ..lineTo(-1.5, h + 1.5)
          ..lineTo(-1.5, 0)
          ..close();
    }

    canvas.drawPath(
      fillPath,
      Paint()
        ..color = fillColor
        ..style = PaintingStyle.fill,
    );
    canvas.drawPath(
      strokePath,
      Paint()
        ..color = borderColor
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.0,
    );
  }

  @override
  bool shouldRepaint(covariant _EdgeDockedLensTabPainter oldDelegate) =>
      oldDelegate.fillColor != fillColor ||
      oldDelegate.borderColor != borderColor ||
      oldDelegate.filletRadius != filletRadius ||
      oldDelegate.cornerRadius != cornerRadius ||
      oldDelegate.dockMode != dockMode;
}


/// Paints the camera horizon level line strictly in the outer 20% left/right
/// margins by clipping out a central aspect-matched rectangle (60% side length).
class _CameraHorizonLevelPainter extends CustomPainter {
  const _CameraHorizonLevelPainter({
    required this.snapshot,
    required this.defaultLineColor,
    required this.isDark,
  });

  final CameraLevelSnapshot snapshot;
  final Color defaultLineColor;
  final bool isDark;

  @override
  void paint(Canvas canvas, Size size) {
    if (!snapshot.showHorizonLine || size.width <= 0 || size.height <= 0) return;

    canvas.save();
    // Occlude central 60% aspect-matched rectangle so the line is visible
    // only in the outer 20% strips on each side.
    final fullRect = Offset.zero & size;
    final centerRect = Rect.fromCenter(
      center: Offset(size.width * 0.5, size.height * 0.5),
      width: size.width * 0.6,
      height: size.height * 0.6,
    );
    final maskPath = Path()
      ..fillType = PathFillType.evenOdd
      ..addRect(fullRect)
      ..addRect(centerRect);
    canvas.clipPath(maskPath);

    final centerY = size.height * CameraLevelController.pitchToNormY(snapshot.pitchDeg);
    final center = Offset(size.width * 0.5, centerY);
    final rad = snapshot.rollDeg * (math.pi / 180.0);
    final dir = Offset(math.cos(rad), math.sin(rad));
    final halfSpan = math.sqrt(size.width * size.width + size.height * size.height);
    final p1 = center - dir * halfSpan;
    final p2 = center + dir * halfSpan;

    final outlineColor = snapshot.horizonLineGreen
        ? Colors.black.withValues(alpha: 0.45)
        : (isDark
            ? Colors.white.withValues(alpha: 0.22)
            : Colors.black.withValues(alpha: 0.24));
    final shadowPaint = Paint()
      ..color = outlineColor
      ..strokeWidth = 3.0
      ..strokeCap = StrokeCap.round
      ..style = PaintingStyle.stroke;
    final linePaint = Paint()
      ..color = snapshot.horizonLineGreen
          ? const Color(0xFF00E676)
          : defaultLineColor
      ..strokeWidth = 1.6
      ..strokeCap = StrokeCap.round
      ..style = PaintingStyle.stroke;

    canvas.drawLine(p1, p2, shadowPaint);
    canvas.drawLine(p1, p2, linePaint);
    canvas.restore();
  }

  @override
  bool shouldRepaint(covariant _CameraHorizonLevelPainter oldDelegate) =>
      oldDelegate.snapshot.showHorizonLine != snapshot.showHorizonLine ||
      oldDelegate.snapshot.horizonLineGreen != snapshot.horizonLineGreen ||
      oldDelegate.defaultLineColor != defaultLineColor ||
      oldDelegate.isDark != isDark ||
      (oldDelegate.snapshot.pitchDeg - snapshot.pitchDeg).abs() > 1e-3 ||
      (oldDelegate.snapshot.rollDeg - snapshot.rollDeg).abs() > 1e-3;
}

/// Bottom-left and bottom-right "Record Angle" (+) corner tabs styled identically
/// to the lens zoom dock and rendered strictly underneath `CameraLensDockOverlay`.
class CameraRecordAngleDockOverlay extends StatelessWidget {
  const CameraRecordAngleDockOverlay({
    super.key,
    required this.lenses,
    required this.previewWidth,
    required this.active,
    required this.onTap,
  });

  final List<CameraLensInfo> lenses;
  final double previewWidth;
  final bool active;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final shellColor = theme.scaffoldBackgroundColor;
    final bezelBorderColor = theme.dividerColor.withValues(alpha: isDark ? 0.65 : 0.78);
    final paramMatchedFill = Color.alphaBlend(
      theme.colorScheme.surfaceContainerHigh.withValues(alpha: 0.72),
      theme.scaffoldBackgroundColor,
    );
    final paramMatchedBorder = theme.dividerColor;
    final iconColor = active
        ? theme.colorScheme.onSurface
        : theme.colorScheme.onSurface.withValues(alpha: 0.78);
    final offLedColor = isDark
        ? Colors.black.withValues(alpha: 0.50)
        : Colors.black.withValues(alpha: 0.22);

    // Match exact button sizing formula from CameraLensDockOverlay.
    const double targetBtn = 38.0;
    const double minBtn = 28.0;
    const double gap = 4.0;
    const double padH = 5.0;
    const double padTop = 5.0;
    const double padBot = 4.0;
    const double rFillet = 9.0;
    const double rTop = 9.0;
    const double minGroupGap = 6.0;

    final backLenses = lenses.where((l) => !l.isFront).toList();
    final frontLenses = lenses.where((l) => l.isFront).toList();
    final showBack =
        backLenses.length > 1 || (backLenses.isNotEmpty && frontLenses.isNotEmpty);
    final showFront = frontLenses.isNotEmpty;

    double btnSize = targetBtn;
    if (showBack && showFront) {
      final totalCount = backLenses.length + frontLenses.length;
      final fixedOverhead = (padH * 4) +
          math.max(0, backLenses.length - 1) * gap +
          math.max(0, frontLenses.length - 1) * gap +
          rFillet * 3 +
          minGroupGap +
          6.0;
      final maxFitBtn = (previewWidth - fixedOverhead) / totalCount;
      if (maxFitBtn < btnSize) {
        btnSize = maxFitBtn.clamp(minBtn, targetBtn);
      }
    } else if (showBack || showFront) {
      final count = showBack ? backLenses.length : frontLenses.length;
      final fixedOverhead =
          padH * 2 + math.max(0, count - 1) * gap + rFillet * 2 + 8.0;
      final maxFitBtn = (previewWidth - fixedOverhead) / math.max(1, count);
      if (maxFitBtn < btnSize) {
        btnSize = maxFitBtn.clamp(minBtn, targetBtn);
      }
    }

    final double tabH = padTop + btnSize + padBot;
    final double bodyW = padH * 2 + btnSize;
    final double totalW = bodyW + rFillet;

    Widget buildButton(String side) {
      return GestureDetector(
        key: ValueKey<String>('camera_record_angle_btn_$side'),
        behavior: HitTestBehavior.opaque,
        onTap: onTap,
        child: Container(
          width: btnSize,
          height: btnSize,
          decoration: BoxDecoration(
            color: paramMatchedFill,
            borderRadius: BorderRadius.circular(6),
            border: Border.all(color: paramMatchedBorder, width: 1.0),
          ),
          child: Stack(
            clipBehavior: Clip.none,
            children: [
              Positioned(
                top: (btnSize * 0.14).clamp(4.0, 6.0),
                left: 0,
                right: 0,
                child: Center(
                  child: _RadiantLedDot(
                    key: ValueKey<String>(
                      active
                          ? 'camera_record_angle_led_on_$side'
                          : 'camera_record_angle_led_off_$side',
                    ),
                    active: active,
                    glowColor: const Color(0xFF00E676),
                    coreColor: const Color(0xFFB4FFD8),
                    offColor: offLedColor,
                    isDark: isDark,
                  ),
                ),
              ),
              Positioned(
                top: btnSize * 0.34,
                left: 2,
                right: 2,
                bottom: 2,
                child: Center(
                  child: Icon(
                    Icons.add,
                    size: 16.0,
                    color: iconColor,
                  ),
                ),
              ),
            ],
          ),
        ),
      );
    }

    return ClipRect(
      child: Stack(
        fit: StackFit.expand,
        children: [
          Positioned(
            key: const ValueKey<String>('camera_record_angle_dock_left'),
            left: 0,
            bottom: 0,
            width: totalW,
            height: tabH + rFillet,
            child: CustomPaint(
              painter: _EdgeDockedLensTabPainter(
                fillColor: shellColor,
                borderColor: bezelBorderColor,
                filletRadius: rFillet,
                cornerRadius: rTop,
                dockMode: _EdgeDockedTabMode.leftCorner,
              ),
              child: Padding(
                padding: const EdgeInsets.fromLTRB(
                  padH,
                  rFillet + padTop,
                  rFillet + padH,
                  padBot,
                ),
                child: buildButton('left'),
              ),
            ),
          ),
          Positioned(
            key: const ValueKey<String>('camera_record_angle_dock_right'),
            right: 0,
            bottom: 0,
            width: totalW,
            height: tabH + rFillet,
            child: CustomPaint(
              painter: _EdgeDockedLensTabPainter(
                fillColor: shellColor,
                borderColor: bezelBorderColor,
                filletRadius: rFillet,
                cornerRadius: rTop,
                dockMode: _EdgeDockedTabMode.rightCorner,
              ),
              child: Padding(
                padding: const EdgeInsets.fromLTRB(
                  rFillet + padH,
                  rFillet + padTop,
                  padH,
                  padBot,
                ),
                child: buildButton('right'),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

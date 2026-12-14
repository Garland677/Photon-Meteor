import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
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

  /// Computes the Restore-stage exposure compensation (in EV) so that under
  /// `InputMeteringMode.sceneAverage` (which normalizes linear mean luminance to 0.184),
  /// the resulting input energy average tracks the live preview's geometric mean luminance
  /// without over-pushing RAW files into shadow noise or highlight clipping.
  static double computePreviewMatchedExposureEv(
    double? previewAvgLinY, {
    double userCameraEv = 0.0,
    bool isSubpreview = false,
  }) {
    if (previewAvgLinY == null || !previewAvgLinY.isFinite || previewAvgLinY <= 1e-4) {
      return 0.0;
    }
    final ev = math.log(previewAvgLinY / 0.184) / math.ln2;
    if (isSubpreview) {
      return ev.clamp(-3.0, 3.0).toDouble();
    }
    final bias = userCameraEv.isFinite ? userCameraEv.clamp(-1.0, 1.0) : 0.0;
    final minEv = (bias.abs() < 1e-3 ? -0.75 : (-1.5 + bias)).clamp(-2.0, -0.5);
    final maxEv = (1.5 + bias).clamp(0.5, 2.0);
    return ev.clamp(minEv, maxEv).toDouble();
  }

  /// Close the hardware camera ONLY when the app actually leaves the foreground
  /// (`paused` / `hidden`), never on `inactive` (split-screen, floating windows,
  /// notification shade, or system overlays where the camera stays visible).
  static bool shouldCloseCameraForLifecycle(AppLifecycleState state) {
    return state == AppLifecycleState.paused || state == AppLifecycleState.hidden;
  }

  @override
  State<CameraPage> createState() => _CameraPageState();
}

class _CameraPageState extends State<CameraPage> with WidgetsBindingObserver, SingleTickerProviderStateMixin {
  CameraSessionInfo? _session;
  String? _cameraError;
  bool _opening = false;
  int _openSeq = 0;
  bool _capturing = false;
  bool _shutterFlash = false;

  static const double _paramBarHeight = 36.0;

  CameraAspectOption _aspect = CameraAspectOption.r3x4;
  _ActiveParamPanel _activeParamPanel = _ActiveParamPanel.none;
  int _deviceOrientationDeg = 0;
  int? _manualShutterNs;
  int? _shutterAnchorNs;
  double _shutterOffsetStops = 0.0;
  int _liveExposureNs = 10000000; // 1/100s default until first frame telemetry
  int? _manualIso;
  int? _isoAnchor;
  double _isoOffsetStops = 0.0;
  int _liveIso = 200; // default until first frame telemetry
  double? _manualLinkProduct; // liveExposureNs * liveIso snapshot at manual entry
  CustomLensSlot? _activeCalibSlot;
  double? _lastPreviewAvgLinY;
  DefaultBinningPreference _defaultBinning = DefaultBinningPreference.auto12Mp;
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
  DateTime _lastSplitAeSend = DateTime.fromMillisecondsSinceEpoch(0);

  // Configurable sub-preview state (5-15 fps)
  Timer? _subPreviewTimer;
  bool _subPreviewBusy = false;
  ui.Image? _subPreviewImage;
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
  String? _lastBackLensId;
  static bool _firstCalibPromptShownThisSession = false;

  bool get _isFrontCamera => _session?.isFront ?? false;

  @override
  void initState() {
    super.initState();
    _handedAnim = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 280),
    );
    WidgetsBinding.instance.addObserver(this);
    _latestItem = widget.latestItem;
    _deviceOrientationDeg = widget.initialDeviceOrientationDeg;
    ExportQueueService.instance.setCameraActive(true);
    CameraBridge.instance.onAfAeUnlocked = _handleNativeAfAeUnlocked;
    CameraBridge.instance.onCaptureExposed = _handleNativeCaptureExposed;
    CameraBridge.instance.onOrientationChanged = _handleNativeOrientationChanged;
    CameraBridge.instance.onExposureTelemetry = _handleNativeExposureTelemetry;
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
          unawaited(CameraBridge.instance.setSubpreviewFps(_subpreviewFps));
          if (_subPreviewTimer != null) {
            _startSubPreviewTimer();
          }
        }
      }
    }
    if (widget.swapPreviews != null && widget.swapPreviews != _swapPreviews) {
      _swapPreviews = widget.swapPreviews!;
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    if (CameraPage.shouldCloseCameraForLifecycle(state)) {
      if (!_pausedByLifecycle) {
        _pausedByLifecycle = true;
        _subPreviewTimer?.cancel();
        _subPreviewTimer = null;
        _subPreviewBusy = false;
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
    CameraBridge.instance.onExposureTelemetry = _handleNativeExposureTelemetry;
    final prevLensId = _session?.activeLensId;
    setState(() => _opening = true);
    try {
      final customLenses = await CameraLensCalibrationStore.instance.load();
      await CameraBridge.instance.setCustomLenses(customLenses);
      await CameraBridge.instance.setSubpreviewFps(_subpreviewFps);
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
      if (_manualIso != null) {
        final clamped = _manualIso!.clamp(info.minIso, info.maxTotalIso);
        if (clamped != _manualIso) {
          _manualIso = clamped;
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualIso(clamped));
          }
        }
      }
      setState(() {
        _session = info;
        _opening = false;
        _cameraError = null;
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
    _lightplateScrollCtrl.dispose();
    _handedAnim.dispose();
    WidgetsBinding.instance.removeObserver(this);
    _subPreviewTimer?.cancel();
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
    if (CameraBridge.instance.onExposureTelemetry == _handleNativeExposureTelemetry) {
      CameraBridge.instance.onExposureTelemetry = null;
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
    super.dispose();
  }

  void _handleNativeOrientationChanged(int deg) {
    if (!mounted || deg == _deviceOrientationDeg) return;
    setState(() => _deviceOrientationDeg = deg);
  }

  void _handleNativeExposureTelemetry(int exposureNs, int iso) {
    if (!mounted) return;
    // In single-manual mode, Shutter <-> ISO are mathematically locked from entry anchor;
    // ignore delayed in-flight native AE telemetry so UI updates at 0ms without jitter.
    if (_manualShutterNs != null || _manualIso != null) return;
    final nextExp = exposureNs > 0 ? exposureNs : _liveExposureNs;
    final nextIso = iso > 0 ? iso : _liveIso;
    if (nextExp == _liveExposureNs && nextIso == _liveIso) return;
    setState(() {
      _liveExposureNs = nextExp;
      _liveIso = nextIso;
    });
  }

  void _handleNativeCaptureExposed() {
    ExportQueueService.instance.setCaptureInProgress(false);
    if (!mounted) return;
    if (_capturing) {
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
      _subpreviewFps = nextFps;
      _swapPreviews = nextSwap;
      _hdrEnabled = appSettings.cameraHdrEnabled;
      _hdrExtendStops = appSettings.cameraHdrStops.clamp(1, 10);
      _antibandingMode = appSettings.cameraAntibandingMode;
      _cameraExportPixels = appSettings.cameraExportPixels;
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
      unawaited(CameraBridge.instance.setSubpreviewFps(_subpreviewFps));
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
      await CameraBridge.instance.setSubpreviewFps(_subpreviewFps);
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
    _subPreviewTimer?.cancel();
    _subPreviewTimer = null;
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
    _subPreviewTimer?.cancel();
    final intervalMs = (1000 / _subpreviewFps.clamp(5, 15)).round().clamp(50, 1000);
    _subPreviewTimer = Timer.periodic(Duration(milliseconds: intervalMs), (_) {
      unawaited(_tickSubPreview());
    });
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
      if (raw.previewAvgLinY != null) {
        _lastPreviewAvgLinY = raw.previewAvgLinY;
      }
      if (raw.exposureNs != null && raw.exposureNs! > 0 && raw.exposureNs != _liveExposureNs) {
        setState(() => _liveExposureNs = raw.exposureNs!);
      }
      final userCameraEv = _evSteps * (_session?.evStep ?? (1.0 / 3.0));
      var doc = _buildDocumentForCurrentSelection(
        previewMatchedExposureEv: CameraPage.computePreviewMatchedExposureEv(
          raw.previewAvgLinY ?? _lastPreviewAvgLinY,
          userCameraEv: userCameraEv,
          isSubpreview: true,
        ),
      );
      final calibSlot = _activeCalibSlot;
      if (calibSlot != null && calibSlot.hasCalibrationOverrides) {
        doc = doc.copyWith(
          input: doc.input.copyWith(
            exposureEv: (doc.input.exposureEv + calibSlot.exposureBiasEv).clamp(-3.0, 3.0),
            highlights: (doc.input.highlights + calibSlot.highlightsBias).clamp(-1.0, 1.0),
            shadows: (doc.input.shadows + calibSlot.shadowsBias).clamp(-1.0, 1.0),
          ),
        );
      }
      final rendered = await CameraSubpreviewWorker.instance
          .renderCameraSubpreviewRgba(
            rgba: raw.rgba,
            width: raw.width,
            height: raw.height,
            docJson: doc.toJsonString(),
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
          .load(overrideFile: widget.appSettingsOverrideFile)
          .then((s) => AppSettingsStore.instance.save(
                s.copyWith(cameraDefaultPresetId: preset.id),
                overrideFile: widget.appSettingsOverrideFile,
              ))
          .catchError((_) {}),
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
    double? previewMatchedExposureEv,
    OutputColorSpace? outputColorSpace,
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
    if (previewMatchedExposureEv != null && previewMatchedExposureEv.isFinite) {
      doc = doc.copyWith(
        input: doc.input.copyWith(exposureEv: previewMatchedExposureEv),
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

  Future<void> _toggleFrontBackCamera() async {
    final lenses = _session?.lenses ?? const <CameraLensInfo>[];
    final backLenses = lenses.where((l) => !l.isFront).toList();
    final frontLenses = lenses.where((l) => l.isFront).toList();
    if (backLenses.isEmpty || frontLenses.isEmpty) return;
    if (_isFrontCamera) {
      final target = backLenses.firstWhere(
        (l) => l.id == _lastBackLensId,
        orElse: () => backLenses.firstWhere(
          (l) => l.label == '1x',
          orElse: () => backLenses.first,
        ),
      );
      await _switchLens(target);
    } else {
      _lastBackLensId = _session?.activeLensId;
      await _switchLens(frontLenses.first);
    }
  }

  Future<void> _switchLens(CameraLensInfo lens) async {
    if (_session?.activeLensId == lens.id || _opening) return;
    setState(() => _opening = true);
    try {
      final info = await CameraBridge.instance.switchLens(lens.id);
      if (!mounted) return;
      setState(() {
        _session = info;
        _opening = false;
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _flashState = CameraFlashState.off;
      });
      unawaited(_refreshActiveCalibSlot());
    } catch (_) {
      if (mounted) setState(() => _opening = false);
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
      }
    });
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
      });
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(CameraBridge.instance.cancelFlashMode());
      }
      return;
    }

    if (widget.enableNativeCamera &&
        Platform.isAndroid &&
        (_isFrontCamera || (_session != null && !_session!.hasFlash))) {
      final l10n = AppLocalizations.of(context);
      if (l10n != null) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.cameraFlashNoHardware)),
        );
      }
      return;
    }

    setState(() {
      _flashState = CameraFlashState.preparing;
    });
    if (widget.enableNativeCamera && Platform.isAndroid) {
      final af = _afNorm;
      final ae = _aeNorm ?? af;
      unawaited(
        CameraBridge.instance.startFlashPrepare(
          afNx: af != null ? (_isFrontCamera ? (1.0 - af.dx) : af.dx) : null,
          afNy: af?.dy,
          aeNx: ae != null ? (_isFrontCamera ? (1.0 - ae.dx) : ae.dx) : null,
          aeNy: ae?.dy,
          triggerAf: true,
        ),
      );
    }
  }

  void _triggerFlashPointRemeter(double nx, double ny) {
    final mappedX = _isFrontCamera ? (1.0 - nx) : nx;
    setState(() {
      _flashState = CameraFlashState.preparing;
      _afAeState = _AfAeLockState.permanent;
      _afNorm = Offset(nx, ny);
      _aeNorm = null;
      _draggingAeRing = false;
    });
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(
        CameraBridge.instance.startFlashPrepare(
          afNx: mappedX,
          afNy: ny,
          aeNx: mappedX,
          aeNy: ny,
          triggerAf: true,
        ),
      );
    }
  }

  void _onPreviewTapUp(TapUpDetails details, Size boxSize) {
    final nx = (details.localPosition.dx / boxSize.width).clamp(0.02, 0.98);
    final ny = (details.localPosition.dy / boxSize.height).clamp(0.02, 0.98);
    HapticFeedback.selectionClick();
    if (_flashState != CameraFlashState.off) {
      // In flash-ready mode, tapping preview immediately switches to auto metering and
      // re-runs flash AF/AE measurement at the tapped point, then re-locks.
      _triggerFlashPointRemeter(nx, ny);
      return;
    }
    if (_afAeState == _AfAeLockState.permanent) {
      // Single tap while permanently locked unlocks AF/AE
      setState(() {
        _afAeState = _AfAeLockState.auto;
        _afNorm = null;
        _aeNorm = null;
        _draggingAeRing = false;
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
      unawaited(CameraBridge.instance.tapFocusMeter(_isFrontCamera ? (1.0 - nx) : nx, ny));
    }
  }

  void _onPreviewLongPressStart(LongPressStartDetails details, Size boxSize) {
    final nx = (details.localPosition.dx / boxSize.width).clamp(0.02, 0.98);
    final ny = (details.localPosition.dy / boxSize.height).clamp(0.02, 0.98);
    HapticFeedback.mediumImpact();
    if (_flashState != CameraFlashState.off) {
      // In flash mode, plain long-press behaves identically to tap (measuring + locking at point),
      // while allowing subsequent dragging of the AE ring for AF/AE-split flash metering.
      _triggerFlashPointRemeter(nx, ny);
      return;
    }
    setState(() {
      _afAeState = _AfAeLockState.permanent;
      _afNorm = Offset(nx, ny);
      _aeNorm = null;
      _draggingAeRing = false;
    });
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(CameraBridge.instance.longPressLockAfAe(_isFrontCamera ? (1.0 - nx) : nx, ny));
    }
  }

  void _onPreviewPanStart(DragStartDetails details, Size boxSize) {
    if (_manualShutterNs != null || _manualIso != null) return;
    if (_afAeState != _AfAeLockState.permanent || _afNorm == null) return;
    final anchor = _aeNorm ?? _afNorm!;
    final anchorPx = Offset(anchor.dx * boxSize.width, anchor.dy * boxSize.height);
    if ((details.localPosition - anchorPx).distance <= 44.0) {
      HapticFeedback.selectionClick();
      setState(() {
        _draggingAeRing = true;
        _aeNorm = anchor;
      });
    }
  }

  void _onPreviewPanUpdate(DragUpdateDetails details, Size boxSize) {
    if (!_draggingAeRing || _afAeState != _AfAeLockState.permanent) return;
    final nx = (details.localPosition.dx / boxSize.width).clamp(0.02, 0.98);
    final ny = (details.localPosition.dy / boxSize.height).clamp(0.02, 0.98);
    setState(() => _aeNorm = Offset(nx, ny));
    if (_flashState != CameraFlashState.off) {
      // Defer split AF/AE flash measurement until drag finishes so torch doesn't strobe continuously.
      return;
    }
    final now = DateTime.now();
    if (now.difference(_lastSplitAeSend).inMilliseconds >= 160) {
      _lastSplitAeSend = now;
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(CameraBridge.instance.setSplitAeRegion(_isFrontCamera ? (1.0 - nx) : nx, ny));
      }
    }
  }

  void _onPreviewPanEnd(DragEndDetails details) {
    if (!_draggingAeRing) return;
    final ae = _aeNorm;
    final af = _afNorm;
    setState(() => _draggingAeRing = false);
    if (_flashState != CameraFlashState.off && ae != null) {
      final mappedAeX = _isFrontCamera ? (1.0 - ae.dx) : ae.dx;
      final mappedAfX = af != null ? (_isFrontCamera ? (1.0 - af.dx) : af.dx) : null;
      setState(() => _flashState = CameraFlashState.preparing);
      if (widget.enableNativeCamera && Platform.isAndroid) {
        unawaited(
          CameraBridge.instance.startFlashPrepare(
            afNx: mappedAfX,
            afNy: af?.dy,
            aeNx: mappedAeX,
            aeNy: ae.dy,
            triggerAf: false,
          ),
        );
      }
      return;
    }
    if (ae != null && widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(CameraBridge.instance.setSplitAeRegion(_isFrontCamera ? (1.0 - ae.dx) : ae.dx, ae.dy));
    }
  }

  Future<void> _capturePhoto() async {
    if (_capturing) return;
    HapticFeedback.heavyImpact();
    setState(() {
      _capturing = true;
      _shutterFlash = true;
    });
    Future<void>.delayed(const Duration(milliseconds: 110), () {
      if (mounted) setState(() => _shutterFlash = false);
    });

    if (!widget.enableNativeCamera || !Platform.isAndroid) {
      setState(() => _capturing = false);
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
      final snapUserCameraEv = _evSteps * (_session?.evStep ?? (1.0 / 3.0));
      final snapAvgLinY = _lastPreviewAvgLinY;
      final snapLensId = _session?.activeLensId;
      final snapExportSettings = _exportSettings;
      final snapExportPixels = _cameraExportPixels;
      final snapCalibSlot = _activeCalibSlot;
      final snapHdrEnabled = _hdrEnabled;
      final snapHdrStops = _hdrExtendStops.clamp(1, 10);
      final snapCapturedWithFlash = _flashState != CameraFlashState.off;

      final cap = await CameraBridge.instance.capturePhoto(
        includeGps: snapExportSettings.keepGps,
        hdrEnabled: snapHdrEnabled,
        hdrExtendStops: snapHdrStops,
      );
      unawaited(ExportQueueService.instance.requestNotificationPermission());
      ExportQueueService.instance.setCaptureInProgress(false);
      if (mounted) setState(() => _capturing = false);

      var snapBaseDoc = _buildDocumentForCurrentSelection(
        deviceOrientationDeg: cap.deviceOrientation,
        previewMatchedExposureEv: snapCapturedWithFlash
            ? 0.0
            : CameraPage.computePreviewMatchedExposureEv(
                cap.previewAvgLinY ?? snapAvgLinY,
                userCameraEv: snapUserCameraEv,
              ),
      );
      if (snapCapturedWithFlash) {
        snapBaseDoc = snapBaseDoc.copyWith(
          input: snapBaseDoc.input.copyWith(
            autoExposureMode: InputMeteringMode.sceneAverage,
            exposureEv: 0.0,
          ),
        );
      }

      // Finalize RAW inspection, preview-matching calibration, library save, and export asynchronously
      // so the shutter unlocks immediately after capturePhoto returns.
      unawaited(_finalizeCapturedPhoto(
        cap: cap,
        defaultBinning: snapBinning,
        activeLensId: snapLensId,
        cachedCalibSlot: snapCalibSlot,
        exportSettings: snapExportSettings,
        exportPixels: snapExportPixels,
        initialDoc: snapBaseDoc,
        capturedWithFlash: snapCapturedWithFlash,
      ));
    } catch (e) {
      ExportQueueService.instance.setCaptureInProgress(false);
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(e.toString())),
        );
      }
    } finally {
      if (mounted) setState(() => _capturing = false);
    }
  }

  Future<void> _finalizeCapturedPhoto({
    required CameraCaptureResult cap,
    required DefaultBinningPreference defaultBinning,
    required String? activeLensId,
    required CustomLensSlot? cachedCalibSlot,
    required ExportSettings exportSettings,
    required CameraExportPixels exportPixels,
    required EditDocument initialDoc,
    bool capturedWithFlash = false,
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
      var item = PhotoLibraryItem(
        id: 'cam_${nowMs}_${cap.displayName.hashCode.abs()}',
        sourcePath: cap.uri.isNotEmpty ? cap.uri : cap.readablePath,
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

      final existing = await LibraryStore.instance.loadAll();
      final merged = LibraryStore.sortByRecent([item, ...existing]);
      await LibraryStore.instance.saveAll(merged);

      if (mounted) {
        setState(() => _latestItem = item);
      }
      widget.onPhotoCaptured(item);

      Uint8List? pendingPreviewRgba = cap.previewRgba;
      Future<PhotoLibraryItem> prepareItemInQueue(PhotoLibraryItem queuedItem) async {
        if (cap.isRaw && cap.hdrFramePaths.length > 1 && cap.readablePath.isNotEmpty) {
          try {
            final mergeRes = await PhotonWorker.instance.mergeHdrDngBurst(
              framePaths: cap.hdrFramePaths,
              outDngPath: cap.readablePath,
              maxExtendStops: (cap.hdrExtendStops > 0 ? cap.hdrExtendStops : 3).toDouble(),
              exposureProducts: cap.hdrFrameExposureProducts.length == cap.hdrFramePaths.length
                  ? cap.hdrFrameExposureProducts
                  : null,
            );
            debugPrint(
              '[PhotonHDR] merge ok=${mergeRes['ok']} merged=${mergeRes['merged_frames']}/${mergeRes['input_frames']} '
              'dropped=${mergeRes['dropped_frames']} headroom=${mergeRes['headroom_stops']} err=${mergeRes['error']}',
            );
            if (mergeRes['ok'] == true &&
                cap.uri.isNotEmpty &&
                cap.uri != cap.readablePath) {
              final synced = await CameraBridge.instance.syncMergedDngToMediaStore(
                uri: cap.uri,
                srcPath: cap.readablePath,
                captureTimestampMs: nowMs,
              );
              if (synced) {
                await StorageService.instance.invalidateCachedUri(cap.uri);
              }
            }
          } catch (_) {
          } finally {
            for (final p in cap.hdrFramePaths) {
              if (p.isNotEmpty && p != cap.readablePath) {
                StorageService.deleteCameraCaptureCacheFile(p);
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
        final resolvedBinning = defaultBinning.resolveForImageSize(imgW, imgH);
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

        final previewBytes = pendingPreviewRgba;
        pendingPreviewRgba = null;
        if (capturedWithFlash) {
          // Flash captures always use default sceneAverage metering and 0.0 EV without preview matching.
          doc = doc.copyWith(
            input: doc.input.copyWith(
              autoExposureMode: InputMeteringMode.sceneAverage,
              exposureEv: 0.0,
            ),
          );
        } else if (cap.readablePath.isNotEmpty &&
            previewBytes != null &&
            cap.previewFrameWidth > 0 &&
            cap.previewFrameHeight > 0) {
          try {
            final baseDoc = doc.copyWith(
              input: doc.input.copyWith(
                exposureEv: 0.0,
                highlights: 0.0,
                shadows: 0.0,
                temperature: 0.0,
                tint: 0.0,
              ),
            );
            final calib = await PhotonWorker.instance.matchRawToPreview(
              rawPath: cap.readablePath,
              previewRgba: previewBytes,
              previewWidth: cap.previewFrameWidth,
              previewHeight: cap.previewFrameHeight,
              docJson: baseDoc.toJsonString(),
            );
            if (calib['ok'] == true) {
              final solvedEv = (calib['exposure_ev'] as num?)?.toDouble();
              final solvedHi = (calib['highlights'] as num?)?.toDouble();
              final solvedSh = (calib['shadows'] as num?)?.toDouble();
              final biasEv = activeCalibSlot?.exposureBiasEv ?? 0.0;
              final biasHi = activeCalibSlot?.highlightsBias ?? 0.0;
              final biasSh = activeCalibSlot?.shadowsBias ?? 0.0;
              doc = doc.copyWith(
                input: doc.input.copyWith(
                  exposureEv: (((solvedEv != null && solvedEv.isFinite) ? solvedEv : doc.input.exposureEv) + biasEv)
                      .clamp(-3.0, 3.0),
                  highlights: (((solvedHi != null && solvedHi.isFinite) ? solvedHi : doc.input.highlights) + biasHi)
                      .clamp(-1.0, 1.0),
                  shadows: (((solvedSh != null && solvedSh.isFinite) ? solvedSh : doc.input.shadows) + biasSh)
                      .clamp(-1.0, 1.0),
                ),
              );
            }
          } catch (_) {}
        } else if (activeCalibSlot != null && activeCalibSlot.hasCalibrationOverrides) {
          doc = doc.copyWith(
            input: doc.input.copyWith(
              exposureEv: (doc.input.exposureEv + activeCalibSlot.exposureBiasEv).clamp(-3.0, 3.0),
              highlights: (doc.input.highlights + activeCalibSlot.highlightsBias).clamp(-1.0, 1.0),
              shadows: (doc.input.shadows + activeCalibSlot.shadowsBias).clamp(-1.0, 1.0),
            ),
          );
        }

        return queuedItem.copyWith(document: doc);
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
          skipExport: exportPixels == CameraExportPixels.none,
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
    final wasShutter = _activeParamPanel == _ActiveParamPanel.shutter;
    final willBeShutter = nextPanel == _ActiveParamPanel.shutter;
    final wasIso = _activeParamPanel == _ActiveParamPanel.iso;
    final willBeIso = nextPanel == _ActiveParamPanel.iso;

    setState(() {
      _activeParamPanel = nextPanel;
      final enteringManualFromAuto =
          !wasShutter && !wasIso && (willBeShutter || willBeIso);
      if (enteringManualFromAuto) {
        _manualLinkProduct = _liveExposureNs.toDouble() * _liveIso.toDouble();
      }
      if (!willBeShutter && !willBeIso) {
        _manualLinkProduct = null;
      }

      if (willBeShutter) {
        final minNs = _session?.minExposureNs ?? 100000;
        final maxNs = _session?.maxExposureNs ?? 1000000000;
        final baseNs = (_manualShutterNs != null && _manualShutterNs! > 0)
            ? _manualShutterNs!
            : _liveExposureNs;
        final clampedAnchor = baseNs.clamp(minNs, maxNs);
        _shutterAnchorNs = clampedAnchor;
        _shutterOffsetStops = 0.0;
        _manualShutterNs = clampedAnchor;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(CameraBridge.instance.setManualShutter(clampedAnchor));
        }
      } else if (wasShutter) {
        _manualShutterNs = null;
        _shutterAnchorNs = null;
        _shutterOffsetStops = 0.0;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(CameraBridge.instance.setManualShutter(null));
        }
      }

      if (willBeIso) {
        final minIso = _session?.minIso ?? 50;
        final maxIso = _session?.maxTotalIso ?? 6400;
        final baseIso = (_manualIso != null && _manualIso! > 0)
            ? _manualIso!
            : _liveIso;
        final clampedAnchor = baseIso.clamp(minIso, maxIso);
        _isoAnchor = clampedAnchor;
        _isoOffsetStops = 0.0;
        _manualIso = clampedAnchor;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(CameraBridge.instance.setManualIso(clampedAnchor));
        }
      } else if (wasIso) {
        _manualIso = null;
        _isoAnchor = null;
        _isoOffsetStops = 0.0;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(CameraBridge.instance.setManualIso(null));
        }
      }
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
                        setState(() => _aspect = opt);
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
        final anchorNs = (_shutterAnchorNs ?? _liveExposureNs).clamp(minNs, maxNs);
        void applyShutterStops(double stops) {
          final clampedStops = stops.clamp(-8.0, 8.0).toDouble();
          final rawNs = (anchorNs * math.pow(2.0, clampedStops)).round();
          final nextManualNs = rawNs.clamp(minNs, maxNs);
          final minIso = _session?.minIso ?? 50;
          final maxIso = _session?.maxTotalIso ?? 6400;
          final product = _manualLinkProduct ?? (_liveExposureNs.toDouble() * _liveIso.toDouble());
          final linkedIso = (product / nextManualNs.toDouble()).round().clamp(minIso, maxIso);
          setState(() {
            _shutterOffsetStops = clampedStops;
            _manualShutterNs = nextManualNs;
            _liveExposureNs = nextManualNs;
            _liveIso = linkedIso;
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualShutter(nextManualNs));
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
            ),
          ),
        );
      case _ActiveParamPanel.iso:
        final minIso = _session?.minIso ?? 50;
        final maxIso = _session?.maxTotalIso ?? 6400;
        final anchorIso = (_isoAnchor ?? _liveIso).clamp(minIso, maxIso);
        void applyIsoStops(double stops) {
          final clampedStops = stops.clamp(-8.0, 8.0).toDouble();
          final rawIso = (anchorIso * math.pow(2.0, clampedStops)).round();
          final nextManualIso = rawIso.clamp(minIso, maxIso);
          final minNs = _session?.minExposureNs ?? 100000;
          final maxNs = _session?.maxExposureNs ?? 1000000000;
          final product = _manualLinkProduct ?? (_liveExposureNs.toDouble() * _liveIso.toDouble());
          final linkedNs = (product / nextManualIso.toDouble()).round().clamp(minNs, maxNs);
          setState(() {
            _isoOffsetStops = clampedStops;
            _manualIso = nextManualIso;
            _liveIso = nextManualIso;
            _liveExposureNs = linkedNs;
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualIso(nextManualIso));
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
    _subPreviewTimer?.cancel();
    _subPreviewTimer = null;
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
              AppSettingsStore.instance.load().then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(cameraSubpreviewFps: clamped),
                );
              }).catchError((_) {}),
            );
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setSubpreviewFps(clamped));
              if (_subPreviewTimer != null) {
                _startSubPreviewTimer();
              }
            }
          }

          void updateSwapPreviews(bool swap) {
            setState(() => _swapPreviews = swap);
            setSheetState(() {});
            widget.onSwapPreviewsChanged?.call(swap);
            unawaited(
              AppSettingsStore.instance.load().then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(swapCameraPreviews: swap),
                );
              }).catchError((_) {}),
            );
          }

          void updateHdrEnabled(bool enabled) {
            setState(() => _hdrEnabled = enabled);
            setSheetState(() {});
            unawaited(
              AppSettingsStore.instance.load().then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(cameraHdrEnabled: enabled),
                );
              }).catchError((_) {}),
            );
          }

          void updateHdrStops(int stops) {
            final clamped = stops.clamp(1, 10);
            setState(() => _hdrExtendStops = clamped);
            setSheetState(() {});
            unawaited(
              AppSettingsStore.instance.load().then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(cameraHdrStops: clamped),
                );
              }).catchError((_) {}),
            );
          }

          void updateAntibandingMode(String mode) {
            setState(() => _antibandingMode = mode);
            setSheetState(() {});
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setAntibandingMode(mode));
            }
            unawaited(
              AppSettingsStore.instance.load().then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(cameraAntibandingMode: mode),
                );
              }).catchError((_) {}),
            );
          }

          void updateExportPixels(CameraExportPixels mode) {
            setState(() => _cameraExportPixels = mode);
            setSheetState(() {});
            unawaited(
              AppSettingsStore.instance.load().then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(cameraExportPixels: mode),
                );
              }).catchError((_) {}),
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
              _defaultPresetId = _resolveDefaultPreset(null, _presets).id;
            });
            setSheetState(() {});
            widget.onSubpreviewFpsChanged?.call(10);
            widget.onSwapPreviewsChanged?.call(false);
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setAntibandingMode('auto'));
              unawaited(CameraBridge.instance.setSubpreviewFps(10));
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
                  .load(overrideFile: widget.appSettingsOverrideFile)
                  .then((s) {
                return AppSettingsStore.instance.save(
                  s.copyWith(
                    cameraExportPixels: CameraExportPixels.full,
                    cameraHdrEnabled: true,
                    cameraHdrStops: 6,
                    cameraAntibandingMode: 'auto',
                    cameraSubpreviewFps: 10,
                    swapCameraPreviews: false,
                    clearCameraDefaultPresetId: true,
                  ),
                  overrideFile: widget.appSettingsOverrideFile,
                );
              }).catchError((_) {}),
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
                          ? FittedBox(
                              fit: BoxFit.cover,
                              clipBehavior: Clip.hardEdge,
                              child: SizedBox(
                                width: _session!.previewWidth.toDouble(),
                                height: _session!.previewHeight.toDouble(),
                                // Android Camera2 HAL SurfaceTexture already mirrors LENS_FACING_FRONT natively;
                                // do not double-flip Texture in Flutter.
                                child: Texture(textureId: _session!.textureId),
                              ),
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
                GestureDetector(
                  key: const ValueKey<String>('camera_preview_gesture_layer'),
                  behavior: HitTestBehavior.translucent,
                  onTapUp: (d) => _onPreviewTapUp(d, boxSize),
                  onLongPressStart: (d) => _onPreviewLongPressStart(d, boxSize),
                  onPanStart: (d) => _onPreviewPanStart(d, boxSize),
                  onPanUpdate: (d) => _onPreviewPanUpdate(d, boxSize),
                  onPanEnd: _onPreviewPanEnd,
                  child: CustomPaint(
                    key: ValueKey<String>(
                      'camera_af_ae_${_afAeState.name}_${_aeNorm != null ? "split" : "merged"}',
                    ),
                    painter: _AfAeOverlayPainter(
                      state: _afAeState,
                      afNorm: _afNorm,
                      aeNorm: _aeNorm,
                      draggingAe: _draggingAeRing,
                    ),
                  ),
                ),

                // Brief shutter flash feedback
                if (_shutterFlash)
                  IgnorePointer(
                    child: ColoredBox(color: Colors.black.withValues(alpha: 0.45)),
                  ),

                // Translucent lens switch buttons at bottom edge of preview (rear focal pills)
                if (!_isFrontCamera && lenses.where((l) => !l.isFront).length > 1)
                  Positioned(
                    left: 0,
                    right: 0,
                    bottom: 8,
                    child: Center(
                      child: Container(
                        padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 3),
                        decoration: BoxDecoration(
                          color: Colors.black.withValues(alpha: 0.42),
                          borderRadius: BorderRadius.circular(18),
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: lenses.where((l) => !l.isFront).map((lens) {
                            final sel = lens.id == _session?.activeLensId;
                            return GestureDetector(
                              onTap: () => _switchLens(lens),
                              child: Container(
                                margin: const EdgeInsets.symmetric(horizontal: 2),
                                padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
                                decoration: BoxDecoration(
                                  color: sel
                                      ? Colors.white.withValues(alpha: 0.28)
                                      : Colors.transparent,
                                  borderRadius: BorderRadius.circular(14),
                                ),
                                child: Text(
                                  lens.label,
                                  style: TextStyle(
                                    fontSize: 11.5,
                                    fontWeight: sel ? FontWeight.w700 : FontWeight.w500,
                                    color: sel ? Colors.white : Colors.white70,
                                  ),
                                ),
                              ),
                            );
                          }).toList(),
                        ),
                      ),
                    ),
                  ),

                // Front / Back camera toggle button (bottom-right of preview)
                if (lenses.any((l) => l.isFront) && lenses.any((l) => !l.isFront))
                  Positioned(
                    right: 10,
                    bottom: 8,
                    child: GestureDetector(
                      key: const ValueKey<String>('camera_flip_front_back_btn'),
                      onTap: _toggleFrontBackCamera,
                      child: Container(
                        padding: const EdgeInsets.all(7),
                        decoration: BoxDecoration(
                          color: Colors.black.withValues(alpha: 0.46),
                          shape: BoxShape.circle,
                        ),
                        child: Icon(
                          Icons.cameraswitch_rounded,
                          size: 18,
                          color: _isFrontCamera ? const Color(0xFFFFD54F) : Colors.white,
                        ),
                      ),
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
      body: SafeArea(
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
                // 1. Main preview pinned near top edge inside fixed 3:4 height slot
                Padding(
                  padding: const EdgeInsets.fromLTRB(hPad, 4, hPad, 6),
                  child: SizedBox(
                    key: const ValueKey<String>('camera_main_preview_slot'),
                    height: fixed3x4Height,
                    child: _buildPreviewBox(theme, previewW, previewH),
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
                              style: const TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w600,
                                fontFeatures: [FontFeature.tabularFigures()],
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
                              style: const TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w600,
                                fontFeatures: [FontFeature.tabularFigures()],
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
                          'EV ${_formatEv()}',
                          style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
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
                                                child: FittedBox(
                                                  fit: BoxFit.cover,
                                                  clipBehavior: Clip.hardEdge,
                                                  child: SizedBox(
                                                    width: _session!.previewWidth.toDouble(),
                                                    height: _session!.previewHeight.toDouble(),
                                                    // Android Camera2 HAL SurfaceTexture already mirrors front camera natively.
                                                    child: Texture(textureId: _session!.textureId),
                                                  ),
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
    );
  }
}

class _AfAeOverlayPainter extends CustomPainter {
  const _AfAeOverlayPainter({
    required this.state,
    required this.afNorm,
    required this.aeNorm,
    required this.draggingAe,
  });

  final _AfAeLockState state;
  final Offset? afNorm;
  final Offset? aeNorm;
  final bool draggingAe;

  @override
  void paint(Canvas canvas, Size size) {
    if (state == _AfAeLockState.auto || afNorm == null) return;
    final afPt = Offset(afNorm!.dx * size.width, afNorm!.dy * size.height);
    final isPermanent = state == _AfAeLockState.permanent;

    // Draw connecting dashed line when AE is split from AF
    if (isPermanent && aeNorm != null) {
      final aePt = Offset(aeNorm!.dx * size.width, aeNorm!.dy * size.height);
      if ((aePt - afPt).distance > 18) {
        final linePaint = Paint()
          ..color = const Color(0xAAFFFFFF)
          ..strokeWidth = 1.2
          ..style = PaintingStyle.stroke;
        canvas.drawLine(afPt, aePt, linePaint);
      }
    }

    // AF lock ring (amber/gold when permanently locked, crisp white when temporary tap lock)
    final afColor = isPermanent ? const Color(0xFFFFC107) : const Color(0xF0FFFFFF);
    final afOutline = Paint()
      ..color = const Color(0x99000000)
      ..strokeWidth = 3.2
      ..style = PaintingStyle.stroke;
    final afStroke = Paint()
      ..color = afColor
      ..strokeWidth = 1.8
      ..style = PaintingStyle.stroke;

    const afRadius = 26.0;
    canvas.drawCircle(afPt, afRadius, afOutline);
    canvas.drawCircle(afPt, afRadius, afStroke);
    if (isPermanent) {
      // Inner lock ring indicating permanent lock
      canvas.drawCircle(afPt, afRadius - 6.0, afStroke..strokeWidth = 1.1);
    }

    // Separate AE metering circle when dragged away from AF lock circle
    if (isPermanent && aeNorm != null) {
      final aePt = Offset(aeNorm!.dx * size.width, aeNorm!.dy * size.height);
      final aeColor = draggingAe ? const Color(0xFF40E0D0) : const Color(0xFFFFD54F);
      const aeRadius = 20.0;
      canvas.drawCircle(aePt, aeRadius, afOutline);
      canvas.drawCircle(
        aePt,
        aeRadius,
        Paint()
          ..color = aeColor
          ..strokeWidth = 1.8
          ..style = PaintingStyle.stroke,
      );
      // Small sun ticks around AE ring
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
    }
  }

  @override
  bool shouldRepaint(covariant _AfAeOverlayPainter oldDelegate) =>
      oldDelegate.state != state ||
      oldDelegate.afNorm != afNorm ||
      oldDelegate.aeNorm != aeNorm ||
      oldDelegate.draggingAe != draggingAe;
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

    // Fluorescent groove glow when flash mode is preparing (red) or ready (green)
    final Color? grooveGlowColor = switch (flashState) {
      CameraFlashState.preparing => const Color(0xFFFF2A3B),
      CameraFlashState.ready => const Color(0xFF00E676),
      CameraFlashState.off => null,
    };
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
    if (flashActive) {
      canvas.drawCircle(
        ledCenter,
        6.2,
        Paint()
          ..color = const Color(0xFFFFFFFF).withValues(alpha: 0.72)
          ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 4.5),
      );
      canvas.drawCircle(
        ledCenter,
        2.7,
        Paint()..color = const Color(0xFFFFFFFF),
      );
    } else {
      canvas.drawCircle(
        ledCenter,
        2.2,
        Paint()
          ..color = isDark
              ? Colors.black.withValues(alpha: 0.55)
              : Colors.black.withValues(alpha: 0.22),
      );
    }
  }

  @override
  bool shouldRepaint(covariant _TactileShutterPainter oldDelegate) =>
      oldDelegate.isDark != isDark ||
      oldDelegate.capturing != capturing ||
      oldDelegate.cornerRadius != cornerRadius ||
      oldDelegate.flashState != flashState ||
      oldDelegate.flashOnLeft != flashOnLeft;
}

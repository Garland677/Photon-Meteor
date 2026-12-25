import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/curve_math.dart';
import '../models/edit_document.dart';
import '../models/raw_engineer_project.dart';
import '../models/spectral_init.dart';
import '../models/style_stack.dart';
import '../services/app_settings_store.dart';
import '../services/export_queue_service.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/storage_service.dart';
import '../widgets/app_long_press.dart';
import '../widgets/brushed_metal_surface.dart';
import '../widgets/crop_rotate_overlay.dart';
import '../widgets/glow_assets.dart';
import '../widgets/curve_preview_button.dart';
import '../widgets/export_dialog.dart';
import '../widgets/floating_curve_overlay.dart';
import '../widgets/layer_reorder_list.dart';
import '../widgets/lightfilm_preset_panel.dart';
import '../widgets/preview_viewport.dart';
import '../widgets/section_reset_button.dart';
import '../widgets/spectral_wheel_initializer.dart';
import '../widgets/spectrum_bar.dart';
import '../widgets/tactile_ruler_slider.dart';

class _ActiveCurveSession {
  const _ActiveCurveSession({
    required this.title,
    required this.axisKind,
    required this.initialCurve,
    required this.defaultCurve,
    this.outputSoftness = 0.0,
    this.defaultOutputSoftness = 0.04,
    this.onApplyOutputSoftness,
    this.dynamicRangeStops,
    this.defaultDynamicRangeStops = 12.0,
    this.onApplyDynamicRangeStops,
    required this.applyCurve,
    this.isDualABMode = false,
    this.dualLayerId,
    this.initialCurveA,
    this.defaultCurveA,
    this.applyDualCurves,
    this.spectrumCenterNm,
    this.spectrumLeftHalfNm,
    this.spectrumRightHalfNm,
    this.spectrumSoftness,
    this.accentColor,
    this.textureVizLayerId,
    this.textureYGradientColors,
  });

  final String title;
  final CurveAxisKind axisKind;
  final Curve1D initialCurve;
  final Curve1D defaultCurve;
  final double outputSoftness;
  final double defaultOutputSoftness;
  final EditDocument Function(EditDocument doc, double softness)? onApplyOutputSoftness;
  final double? dynamicRangeStops;
  final double defaultDynamicRangeStops;
  final EditDocument Function(EditDocument doc, double stops)? onApplyDynamicRangeStops;
  final EditDocument Function(EditDocument doc, Curve1D curve) applyCurve;
  final bool isDualABMode;
  final String? dualLayerId;
  final Curve1D? initialCurveA;
  final Curve1D? defaultCurveA;
  final EditDocument Function(EditDocument doc, Curve1D curveA, Curve1D curveB)?
      applyDualCurves;
  final double? spectrumCenterNm;
  final double? spectrumLeftHalfNm;
  final double? spectrumRightHalfNm;
  final double? spectrumSoftness;
  final Color? accentColor;
  final String? textureVizLayerId;
  final List<Color>? textureYGradientColors;
}

class _EyedropperTarget {
  const _EyedropperTarget({required this.layerIndex, required this.sourceIndex});
  final int layerIndex;
  final int sourceIndex;
}

class EditorPage extends StatefulWidget {
  static int _activeEditorCount = 0;

  /// True while any [EditorPage] instance is mounted and has not yet exited.
  static bool get isAnyEditorActive => _activeEditorCount > 0;

  @visibleForTesting
  static void resetActiveEditorCountForTest() {
    _activeEditorCount = 0;
  }
  const EditorPage({
    super.key,
    this.photoId,
    required this.photoPath,
    required this.photoTitle,
    required this.initialDocument,
    this.themeMode,
    this.overrideLocale,
    this.onThemeChanged,
    this.onLocaleChanged,
    this.previewQuality,
    this.onPreviewQualityChanged,
    this.defaultBinning = DefaultBinningPreference.auto12Mp,
    this.windowsLightplateDir,
    this.enableNativeBridge = true,
    this.onDocumentChanged,
    this.onExportRequested,
  });

  final String? photoId;
  final String photoPath;
  final String photoTitle;
  final EditDocument initialDocument;
  final ThemeMode? themeMode;
  final Locale? overrideLocale;
  final ValueChanged<ThemeMode>? onThemeChanged;
  final ValueChanged<Locale?>? onLocaleChanged;
  final PreviewQuality? previewQuality;
  final ValueChanged<PreviewQuality>? onPreviewQualityChanged;
  final DefaultBinningPreference defaultBinning;
  final String? windowsLightplateDir;
  final bool enableNativeBridge;
  final ValueChanged<EditDocument>? onDocumentChanged;
  final ValueChanged<EditDocument>? onExportRequested;

  @override
  State<EditorPage> createState() => _EditorPageState();
}

class _EditorPageState extends State<EditorPage>
    with SingleTickerProviderStateMixin {
  late final EditHistoryController _history;
  late EditDocument _savedSnapshotDoc;
  final RenderScheduler _scheduler = RenderScheduler();
  final RenderScheduler _bypassScheduler = RenderScheduler();
  String? _lastBypassRenderKey;

  int _selectedSection = 1; // 0 = Input, 1 = Layers, 2 = Print
  OpenedPhotoInfo? _photoInfo;
  ui.Image? _previewImage;
  ui.Image? _dragPreviewImage;
  int _dragPreviewGen = 0;
  ui.Image? _roiImage;
  ui.Image? _dragRoiImage;
  int _dragRoiGen = 0;
  Rect? _roiNormRect;
  ui.Image? _dragOriginalPreviewImage;
  int _dragOrigGen = 0;
  bool _isViewportDragging = false;
  bool _needsPostDragRender = false;
  ViewportRenderSpec? _viewportSpec;
  bool _basePreviewStale = false;
  late PreviewQuality _previewQuality =
      widget.previewQuality ?? PreviewQuality.platformDefault;
  Timer? _interactiveRefineTimer;
  String? _resolvedPhotoPath;
  ui.Image? _originalPreviewImage;
  ui.Image? _originalRoiImage;
  Rect? _originalRoiNormRect;
  bool _isSbsPreviewActive = false;
  ui.Image? _cropBaseImage;
  _ActiveCurveSession? _curveSession;
  EditDocument? _preCurveDoc;
  _EyedropperTarget? _eyedropperTarget;
  double? _eyedropperNm;
  final ValueNotifier<double?> _eyedropperNmNotifier = ValueNotifier<double?>(null);
  double? _wavelengthBeforeEyedropper;
  ui.Image? _eyedropperIncidentImage;
  ui.Image? _eyedropperRoiImage;
  Rect? _eyedropperRoiNormRect;
  int _eyedropperReqId = 0;
  Timer? _eyedropperViewportDebounce;
  String? _styleEyedropperCardId;
  bool _styleEyedropperPickLuma = false;
  int _styleEyedropperReqId = 0;
  ui.Image? _styleEyedropperImage;
  ui.Image? _styleEyedropperRoiImage;
  Rect? _styleEyedropperRoiNormRect;
  Rect _styleSampleRoiNormRect = const Rect.fromLTWH(0.0, 0.0, 1.0, 1.0);
  StyleBaseProxy? _styleBaseProxy;
  ByteData? _styleSampleRgba;
  int _styleSampleW = 0;
  int _styleSampleH = 0;
  int _imagingResetNonce = 0;

  ui.Image? _residualLightImage;
  String? _residualLightBadge;
  int _residualLightReqId = 0;

  LayerSliderViz? _activeSliderViz;
  String? _sliderVizLayerId;
  Timer? _sliderVizTimer;
  int _sliderVizReqId = 0;
  bool _sliderVizInFlight = false;
  String? _pendingVizDocJson;
  int? _pendingVizLayerIdx;
  String? _pendingVizLayerId;
  DateTime? _lastSliderVizDispatch;

  bool _isCropMode = false;
  bool _isFullscreenPreview = false;
  bool _showPresetPanel = false;
  late final AnimationController _presetPanelAnimCtrl;
  late final CurvedAnimation _presetPanelCurve;
  final GlobalKey _presetPanelKey = GlobalKey();
  EditDocument? _docBeforePresetPanel;
  String? _selectedPresetId;
  final List<FilmPreset> _temporaryPresets = [];

  // Issue #4: Single expanded layer (accordion mode) + inline rename button
  String? _expandedLayerId;
  bool _isDraggingLayers = false;
  String? _renamingLayerId;
  final TextEditingController _renameCtrl = TextEditingController();
  final FocusNode _renameFocusNode = FocusNode();

  // Issue #8: Persistent scroll controllers across tabs and overlay opens
  final ScrollController _inputScrollCtrl = ScrollController();
  final ScrollController _layersScrollCtrl = ScrollController();
  final ScrollController _printScrollCtrl = ScrollController();

  @override
  void initState() {
    super.initState();
    EditorPage._activeEditorCount += 1;
    if (widget.enableNativeBridge) {
      ExportQueueService.instance.enterInteractiveSession();
    }
    _presetPanelAnimCtrl = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 240),
    );
    _presetPanelCurve = CurvedAnimation(
      parent: _presetPanelAnimCtrl,
      curve: Curves.easeOutCubic,
      reverseCurve: Curves.easeInCubic,
    );
    _presetPanelAnimCtrl.addStatusListener((status) {
      if (status == AnimationStatus.dismissed && mounted) {
        setState(() {});
      }
    });
    _savedSnapshotDoc = widget.initialDocument;
    _history = EditHistoryController(widget.initialDocument);
    final layers = widget.initialDocument.layers;
    if (layers.isNotEmpty) {
      final firstUncollapsed = layers.where((l) => !l.collapsed).firstOrNull;
      _expandedLayerId = firstUncollapsed?.id;
    }
    _renameFocusNode.addListener(() {
      if (!_renameFocusNode.hasFocus && _renamingLayerId != null) {
        _commitLayerRenameById(_renamingLayerId!);
      }
    });
    HardwareKeyboard.instance.addHandler(_handleEditorKeyEvent);
    _history.addListener(_onHistoryChanged);
    if (widget.enableNativeBridge) {
      _openAndRender();
    }
  }

  @override
  void didUpdateWidget(covariant EditorPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.previewQuality != null && widget.previewQuality != _previewQuality) {
      final prev = _previewQuality;
      _previewQuality = widget.previewQuality!;
      _onPreviewQualityUpdated(prev, _previewQuality);
    }
  }

  @override
  void dispose() {
    if (widget.enableNativeBridge) {
      ExportQueueService.instance.leaveInteractiveSession();
    }
    if (EditorPage._activeEditorCount > 0) {
      EditorPage._activeEditorCount -= 1;
    }
    _interactiveRefineTimer?.cancel();
    _sliderVizTimer?.cancel();
    HardwareKeyboard.instance.removeHandler(_handleEditorKeyEvent);
    _history.removeListener(_onHistoryChanged);
    _history.dispose();
    _renameCtrl.dispose();
    _renameFocusNode.dispose();
    _inputScrollCtrl.dispose();
    _layersScrollCtrl.dispose();
    _printScrollCtrl.dispose();
    _presetPanelCurve.dispose();
    _presetPanelAnimCtrl.dispose();
    _scheduler.dispose();
    _bypassScheduler.dispose();
    _previewImage?.dispose();
    _dragPreviewImage?.dispose();
    _roiImage?.dispose();
    _dragRoiImage?.dispose();
    _originalPreviewImage?.dispose();
    _dragOriginalPreviewImage?.dispose();
    _originalRoiImage?.dispose();
    _eyedropperViewportDebounce?.cancel();
    _eyedropperIncidentImage?.dispose();
    _eyedropperRoiImage?.dispose();
    _styleEyedropperRoiImage?.dispose();
    _eyedropperNmNotifier.dispose();
    _styleEyedropperImage?.dispose();
    _residualLightImage?.dispose();
    _cropBaseImage?.dispose();
    final leased = _resolvedPhotoPath;
    _resolvedPhotoPath = null;
    if (leased != null) {
      unawaited(StorageService.instance.releaseReadablePath(leased));
    }
    super.dispose();
  }

  void _onHistoryChanged() {
    if (widget.enableNativeBridge && !_isCropMode) {
      _schedulePreviewRender(interactive: _history.isInteractivePreview);
      _scheduleSliderVizUpdate();
    }
    setState(() {});
  }

  void _scheduleSliderVizUpdate({bool immediate = false}) {
    if (!widget.enableNativeBridge ||
        _selectedSection != 1 ||
        _showPresetPanel ||
        _expandedLayerId == null) {
      _sliderVizTimer?.cancel();
      _pendingVizDocJson = null;
      return;
    }
    final targetId = _expandedLayerId!;
    final doc = _history.document;
    final idx = doc.layers.indexWhere((l) => l.id == targetId);
    if (idx < 0) return;

    _pendingVizDocJson = doc.toJsonString();
    _pendingVizLayerIdx = idx;
    _pendingVizLayerId = targetId;

    if (_sliderVizInFlight) return;
    _sliderVizTimer?.cancel();
    final now = DateTime.now();
    final sinceLast = _lastSliderVizDispatch == null
        ? const Duration(seconds: 1)
        : now.difference(_lastSliderVizDispatch!);
    const minInterval = Duration(milliseconds: 32);
    if (immediate || sinceLast >= minInterval) {
      unawaited(_drainSliderVizQueue());
    } else {
      _sliderVizTimer = Timer(minInterval - sinceLast, () {
        if (mounted) unawaited(_drainSliderVizQueue());
      });
    }
  }

  Future<void> _drainSliderVizQueue() async {
    if (_sliderVizInFlight) return;
    _sliderVizInFlight = true;
    try {
      while (mounted && _pendingVizDocJson != null) {
        final docJson = _pendingVizDocJson!;
        final idx = _pendingVizLayerIdx!;
        final targetId = _pendingVizLayerId!;
        _pendingVizDocJson = null;
        _lastSliderVizDispatch = DateTime.now();
        if (_selectedSection != 1 ||
            _showPresetPanel ||
            _expandedLayerId != targetId) {
          continue;
        }
        final reqId = ++_sliderVizReqId;
        try {
          final viz = await SliderVizWorker.instance.computeLayerSliderViz(
            docJson,
            idx,
          );
          if (!mounted ||
              reqId != _sliderVizReqId ||
              _expandedLayerId != targetId) {
            continue;
          }
          if (viz != null) {
            setState(() {
              _activeSliderViz = viz;
              _sliderVizLayerId = targetId;
            });
          }
        } catch (_) {}
      }
    } finally {
      _sliderVizInFlight = false;
    }
  }

  void _persistCurrentDocument() {
    _savedSnapshotDoc = _history.document;
    widget.onDocumentChanged?.call(_history.document);
  }

  bool get _hasUnsavedChanges => _history.document != _savedSnapshotDoc;

  Future<void> _handleFinishPressed() async {
    if (!_hasUnsavedChanges) {
      if (mounted) Navigator.of(context).pop();
      return;
    }
    final l10n = AppLocalizations.of(context)!;
    final choice = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(l10n.finishEditingTitle),
        content: Text(l10n.finishEditingPrompt),
        actions: [
          TextButton(
            key: const ValueKey<String>('finish_dialog_cancel'),
            onPressed: () => Navigator.of(ctx).pop('cancel'),
            child: Text(l10n.finishCancel),
          ),
          TextButton(
            key: const ValueKey<String>('finish_dialog_no'),
            onPressed: () => Navigator.of(ctx).pop('no'),
            child: Text(l10n.finishDiscardNo),
          ),
          FilledButton(
            key: const ValueKey<String>('finish_dialog_yes'),
            onPressed: () => Navigator.of(ctx).pop('yes'),
            child: Text(l10n.finishSaveYes),
          ),
        ],
      ),
    );
    if (!mounted) return;
    if (choice == 'yes') {
      _persistCurrentDocument();
      Navigator.of(context).pop();
    } else if (choice == 'no') {
      Navigator.of(context).pop();
    }
  }

  double? get _referenceAspectRatio {
    final info = _photoInfo;
    if (info == null || !info.ok || info.origWidth <= 0 || info.origHeight <= 0) {
      return null;
    }
    final p = _history.document.print;
    final isOddTurn = (p.quarterTurns % 4).isOdd;
    final rw = isOddTurn ? info.origHeight.toDouble() : info.origWidth.toDouble();
    final rh = isOddTurn ? info.origWidth.toDouble() : info.origHeight.toDouble();
    final cw = p.cropWidth.clamp(0.1, 1.0);
    final ch = p.cropHeight.clamp(0.1, 1.0);
    return (rw * cw) / (rh * ch);
  }

  Future<ui.Image?> _decodeRgbaFrame(RgbaFrame? frame) async {
    if (frame == null || frame.width <= 0 || frame.height <= 0) return null;
    final completer = Completer<ui.Image>();
    ui.decodeImageFromPixels(
      frame.bytes,
      frame.width,
      frame.height,
      ui.PixelFormat.rgba8888,
      completer.complete,
    );
    return completer.future;
  }

  Future<void> _openAndRender() async {
    try {
      if (widget.photoPath.toLowerCase().endsWith('standard_ref_32bit.pmdng')) {
        await StorageService.instance.ensureEmbeddedReferencePmdngPath();
      }
      final readable = await StorageService.instance.acquireReadablePath(widget.photoPath);
      if (!mounted) {
        await StorageService.instance.releaseReadablePath(readable);
        return;
      }
      final prevLeased = _resolvedPhotoPath;
      _resolvedPhotoPath = readable;
      if (prevLeased != null && prevLeased != readable) {
        unawaited(StorageService.instance.releaseReadablePath(prevLeased));
      }
      final info = await PhotonWorker.instance.openPhoto(
        readable,
        maxPreviewEdge: _previewQuality.maxPreviewEdge,
      );
      if (!mounted) return;
      setState(() => _photoInfo = info);
      if (info.ok) {
        _schedulePreviewRender(interactive: false);
      }
    } catch (e) {
      if (!mounted) return;
      setState(
        () => _photoInfo = OpenedPhotoInfo(
          ok: false,
          width: 0,
          height: 0,
          origWidth: 0,
          origHeight: 0,
          isRaw: false,
          hasDistortion: false,
          error: e.toString(),
        ),
      );
    }
  }

  Future<void> _onPreviewQualityUpdated(
    PreviewQuality prev,
    PreviewQuality next,
  ) async {
    if (!widget.enableNativeBridge || _photoInfo?.ok != true) return;
    if (prev.maxPreviewEdge != next.maxPreviewEdge) {
      try {
        String readable;
        if (_resolvedPhotoPath != null) {
          readable = _resolvedPhotoPath!;
        } else {
          readable = await StorageService.instance.acquireReadablePath(widget.photoPath);
          if (!mounted) {
            await StorageService.instance.releaseReadablePath(readable);
            return;
          }
          _resolvedPhotoPath = readable;
        }
        final info = await PhotonWorker.instance.openPhoto(
          readable,
          maxPreviewEdge: next.maxPreviewEdge,
        );
        if (!mounted) return;
        setState(() => _photoInfo = info);
        if (info.ok) {
          _schedulePreviewRender(interactive: false);
        }
      } catch (_) {}
    } else {
      _schedulePreviewRender(interactive: false);
    }
  }

  Future<ui.Image?> _buildDownscaledDragImage(ui.Image src, int targetShortCap) async {
    final w = src.width;
    final h = src.height;
    final shortEdge = math.min(w, h);
    if (shortEdge <= targetShortCap || w <= 0 || h <= 0) return null;
    final scale = targetShortCap / shortEdge;
    final dstW = math.max(1, (w * scale).round());
    final dstH = math.max(1, (h * scale).round());
    final recorder = ui.PictureRecorder();
    final canvas = ui.Canvas(recorder);
    canvas.drawImageRect(
      src,
      ui.Rect.fromLTWH(0, 0, w.toDouble(), h.toDouble()),
      ui.Rect.fromLTWH(0, 0, dstW.toDouble(), dstH.toDouble()),
      ui.Paint()..filterQuality = ui.FilterQuality.medium,
    );
    final picture = recorder.endRecording();
    try {
      return await picture.toImage(dstW, dstH);
    } finally {
      picture.dispose();
    }
  }

  void _refreshDragProxyForPreview(ui.Image img) {
    _dragPreviewImage?.dispose();
    _dragPreviewImage = null;
    final gen = ++_dragPreviewGen;
    final dragCap = _previewQuality.interactiveDowngraded.viewportShortCap;
    if (math.min(img.width, img.height) <= dragCap) return;
    unawaited(_buildDownscaledDragImage(img, dragCap).then((scaled) {
      if (scaled == null) return;
      if (!mounted || gen != _dragPreviewGen) {
        scaled.dispose();
        return;
      }
      _dragPreviewImage?.dispose();
      _dragPreviewImage = scaled;
      if (_isViewportDragging) setState(() {});
    }));
  }

  void _refreshDragProxyForOriginal(ui.Image img) {
    _dragOriginalPreviewImage?.dispose();
    _dragOriginalPreviewImage = null;
    final gen = ++_dragOrigGen;
    final dragCap = _previewQuality.interactiveDowngraded.viewportShortCap;
    if (math.min(img.width, img.height) <= dragCap) return;
    unawaited(_buildDownscaledDragImage(img, dragCap).then((scaled) {
      if (scaled == null) return;
      if (!mounted || gen != _dragOrigGen) {
        scaled.dispose();
        return;
      }
      _dragOriginalPreviewImage?.dispose();
      _dragOriginalPreviewImage = scaled;
      if (_isViewportDragging) setState(() {});
    }));
  }

  void _refreshDragProxyForRoi(ui.Image img) {
    _dragRoiImage?.dispose();
    _dragRoiImage = null;
    final gen = ++_dragRoiGen;
    final dragCap = _previewQuality.interactiveDowngraded.viewportShortCap;
    if (math.min(img.width, img.height) <= dragCap) return;
    unawaited(_buildDownscaledDragImage(img, dragCap).then((scaled) {
      if (scaled == null) return;
      if (!mounted || gen != _dragRoiGen) {
        scaled.dispose();
        return;
      }
      _dragRoiImage?.dispose();
      _dragRoiImage = scaled;
      if (_isViewportDragging && _basePreviewStale) setState(() {});
    }));
  }

  void _handleViewportDraggingChanged(bool dragging) {
    if (_isViewportDragging == dragging) return;
    if (dragging) {
      _interactiveRefineTimer?.cancel();
      if (_scheduler.isBusy || _bypassScheduler.isBusy) {
        _needsPostDragRender = true;
      }
      _scheduler.discardPendingAndInFlight();
      _bypassScheduler.discardPendingAndInFlight();
      setState(() => _isViewportDragging = true);
    } else {
      setState(() => _isViewportDragging = false);
      if (_needsPostDragRender) {
        _needsPostDragRender = false;
        _schedulePreviewRender(interactive: false);
        _scheduleEyedropperViewportRefresh();
      }
    }
  }

  void _schedulePreviewRender({bool interactive = false}) {
    if (!widget.enableNativeBridge || _photoInfo?.ok != true) return;
    ExportQueueService.instance.notifyInteractiveActivity();
    if (_isViewportDragging) {
      _needsPostDragRender = true;
      return;
    }
    _needsPostDragRender = false;
    final useFastInteractive = interactive;
    if (useFastInteractive) {
      _interactiveRefineTimer?.cancel();
      _interactiveRefineTimer = Timer(const Duration(milliseconds: 320), () {
        if (mounted) _schedulePreviewRender(interactive: false);
      });
    } else {
      _interactiveRefineTimer?.cancel();
    }

    final baseQuality =
        _isFullscreenPreview ? _previewQuality.fullscreenUpgraded : _previewQuality;
    // Interactive dragging (sliders or viewport) always downgrades one tier below system setting,
    // regardless of fullscreen mode.
    final eff = useFastInteractive ? _previewQuality.interactiveDowngraded : baseQuality;
    final baseSpec = _viewportSpec ??
        const ViewportRenderSpec(
          viewportShortPx: 900,
          roiLeft: 0.0,
          roiTop: 0.0,
          roiW: 1.0,
          roiH: 1.0,
          isZoomed: false,
        );
    final isStaticZoom = baseSpec.isZoomed && !useFastInteractive;
    final cappedShort = isStaticZoom
        ? baseSpec.viewportShortPx.clamp(240, 2200)
        : baseSpec.viewportShortPx.clamp(240, eff.viewportShortCap);
    final androidDecodeEdge =
        isStaticZoom ? eff.androidZoomDecodeEdge : eff.androidFullDecodeEdge;
    final spec = baseSpec.copyWith(
      viewportShortPx: cappedShort,
      qualityLevel: useFastInteractive ? 0 : baseQuality.gpuQualityLevel,
      maxWorkPx: eff.roiMaxWorkPx,
      fullDecodeEdge: Platform.isAndroid ? androidDecodeEdge : 0,
    );
    if (spec.isZoomed) {
      _basePreviewStale = true;
    }
    final curDoc = _history.document;
    final docJson = curDoc.toJsonString();
    final bypassKey = _computeBypassRenderKey(curDoc, spec);
    final bypassDirty = bypassKey != _lastBypassRenderKey ||
        (spec.isZoomed ? _originalRoiImage == null : _originalPreviewImage == null);

    void enqueueBypass() {
      _lastBypassRenderKey = bypassKey;
      _bypassScheduler.enqueueRender(
        docJson: docJson,
        viewport: spec,
        customRenderer: (j, _, vp) {
          final s = vp ?? spec;
          return PhotonWorker.instance.renderBypassViewportRgba(
            docJson: j,
            roiLeft: s.roiLeft,
            roiTop: s.roiTop,
            roiW: s.roiW,
            roiH: s.roiH,
            viewportShortPx: s.viewportShortPx,
            isZoomed: s.isZoomed,
            qualityLevel: s.qualityLevel,
            maxWorkPx: s.maxWorkPx,
            fullDecodeEdge: s.fullDecodeEdge,
          );
        },
        onFrameReady: (img, roiRect) {
          if (!mounted) {
            img.dispose();
            return;
          }
          setState(() {
            if (roiRect != null) {
              _originalRoiImage?.dispose();
              _originalRoiImage = img;
              _originalRoiNormRect = roiRect;
            } else {
              _originalPreviewImage?.dispose();
              _originalPreviewImage = img;
              if (!useFastInteractive) {
                _refreshDragProxyForOriginal(img);
              }
              if (!(_viewportSpec?.isZoomed ?? false)) {
                _originalRoiImage?.dispose();
                _originalRoiImage = null;
                _originalRoiNormRect = null;
              }
            }
          });
        },
      );
    }

    _scheduler.enqueueRender(
      docJson: docJson,
      viewport: spec,
      onFrameReady: (img, roiRect) {
        if (!mounted) {
          img.dispose();
          return;
        }
        setState(() {
          if (roiRect != null) {
            _roiImage?.dispose();
            _roiImage = img;
            _roiNormRect = roiRect;
            if (!useFastInteractive) {
              _refreshDragProxyForRoi(img);
            }
          } else {
            _previewImage?.dispose();
            _previewImage = img;
            if (!useFastInteractive) {
              _refreshDragProxyForPreview(img);
            }
            if (!(_viewportSpec?.isZoomed ?? false)) {
              _roiImage?.dispose();
              _roiImage = null;
              _dragRoiImage?.dispose();
              _dragRoiImage = null;
              _dragRoiGen++;
              _roiNormRect = null;
              _basePreviewStale = false;
            }
          }
        });
        if (!useFastInteractive && !_isSbsPreviewActive && bypassDirty) {
          enqueueBypass();
        }
      },
    );
    if (_isSbsPreviewActive && bypassDirty) {
      enqueueBypass();
    }
  }

  String _computeBypassRenderKey(EditDocument doc, ViewportRenderSpec spec) {
    final inp = doc.input;
    final pr = doc.print;
    return [
      inp.autoExposureMode.wire,
      inp.pixelBinning.wire,
      inp.exposureEv.toStringAsFixed(4),
      inp.temperature.toStringAsFixed(3),
      inp.tint.toStringAsFixed(3),
      inp.highlights.toStringAsFixed(4),
      inp.shadows.toStringAsFixed(4),
      pr.autoExposureMode.wire,
      pr.exposureEv.toStringAsFixed(4),
      pr.resolutionScale.toStringAsFixed(4),
      pr.cropLeft.toStringAsFixed(5),
      pr.cropTop.toStringAsFixed(5),
      pr.cropWidth.toStringAsFixed(5),
      pr.cropHeight.toStringAsFixed(5),
      pr.quarterTurns,
      pr.rotationDeg.toStringAsFixed(3),
      pr.distortionStrength.toStringAsFixed(4),
      pr.outputColorSpace.wire,
      spec.isZoomed,
      spec.viewportShortPx,
      spec.roiLeft.toStringAsFixed(5),
      spec.roiTop.toStringAsFixed(5),
      spec.roiW.toStringAsFixed(5),
      spec.roiH.toStringAsFixed(5),
      spec.maxWorkPx,
      spec.fullDecodeEdge,
    ].join('|');
  }

  Future<void> _enterCropMode() async {
    setState(() {
      _isCropMode = true;
      _curveSession = null;
      _eyedropperTarget = null;
      _eyedropperReqId += 1;
      _eyedropperIncidentImage?.dispose();
      _eyedropperIncidentImage = null;
      _eyedropperRoiImage?.dispose();
      _eyedropperRoiImage = null;
      _eyedropperRoiNormRect = null;
    });
    if (!widget.enableNativeBridge) return;
    // Render full uncropped, unrotated graded image for interactive crop/rotate canvas.
    final doc = _history.document;
    final uncroppedDoc = doc.copyWith(
      print: doc.print.copyWith(
        sensorSize: 1.0,
        sensorOffsetX: 0.0,
        sensorOffsetY: 0.0,
        cropLeft: 0.0,
        cropTop: 0.0,
        cropWidth: 1.0,
        cropHeight: 1.0,
        rotationDeg: 0.0,
      ),
    );
    final frame = await PhotonBridge.renderPreviewInIsolate(uncroppedDoc.toJsonString());
    final img = await _decodeRgbaFrame(frame);
    if (!mounted) {
      img?.dispose();
      return;
    }
    setState(() {
      _cropBaseImage?.dispose();
      _cropBaseImage = img;
    });
  }

  void _openCurveEditor(_ActiveCurveSession session) {
    setState(() {
      _preCurveDoc = _history.document;
      _curveSession = session;
      _eyedropperTarget = null;
      _eyedropperReqId += 1;
      _eyedropperIncidentImage?.dispose();
      _eyedropperIncidentImage = null;
      _eyedropperRoiImage?.dispose();
      _eyedropperRoiImage = null;
      _eyedropperRoiNormRect = null;
      _isCropMode = false;
    });
  }

  Future<void> _startEyedropper(int layerIndex, int sourceIndex) async {
    final existing = _eyedropperTarget;
    if (existing != null &&
        existing.layerIndex == layerIndex &&
        existing.sourceIndex == sourceIndex) {
      _exitEyedropper(restore: true);
      return;
    }
    if (existing != null) {
      _cancelEyedropperDrag();
    }
    _exitStyleEyedropper();
    final reqId = ++_eyedropperReqId;
    double? initialNm;
    final layers = _history.document.layers;
    if (layerIndex >= 0 && layerIndex < layers.length) {
      final ch = layers[layerIndex].chromogenic;
      if (ch != null && sourceIndex >= 0 && sourceIndex < ch.sources.length) {
        initialNm = ch.sources[sourceIndex].wavelengthNm;
      }
    }
    setState(() {
      _eyedropperTarget = _EyedropperTarget(layerIndex: layerIndex, sourceIndex: sourceIndex);
      _eyedropperNm = null;
      _wavelengthBeforeEyedropper = initialNm;
      _eyedropperIncidentImage?.dispose();
      _eyedropperIncidentImage = null;
      _eyedropperRoiImage?.dispose();
      _eyedropperRoiImage = null;
      _eyedropperRoiNormRect = null;
    });
    if (!widget.enableNativeBridge) return;
    await _refreshLayerEyedropperImage(layerIndex: layerIndex, reqId: reqId);
  }

  Future<void> _refreshLayerEyedropperImage({
    required int layerIndex,
    required int reqId,
  }) async {
    if (!widget.enableNativeBridge) return;
    try {
      final baseQuality =
          _isFullscreenPreview ? _previewQuality.fullscreenUpgraded : _previewQuality;
      final baseSpec = _viewportSpec ??
          const ViewportRenderSpec(
            viewportShortPx: 900,
            roiLeft: 0.0,
            roiTop: 0.0,
            roiW: 1.0,
            roiH: 1.0,
            isZoomed: false,
          );
      final isZoomed = baseSpec.isZoomed && (baseSpec.roiW < 0.98 || baseSpec.roiH < 0.98);
      final cappedShort =
          baseSpec.viewportShortPx.clamp(240, baseQuality.viewportShortCap).toInt();
      final frame = await PhotonBridge.renderLayerIncidentViewportInIsolate(
        docJson: _history.document.toJsonString(),
        targetLayerIdx: layerIndex,
        roiLeft: isZoomed ? baseSpec.roiLeft : 0.0,
        roiTop: isZoomed ? baseSpec.roiTop : 0.0,
        roiW: isZoomed ? baseSpec.roiW : 1.0,
        roiH: isZoomed ? baseSpec.roiH : 1.0,
        viewportShortPx: cappedShort,
        isZoomed: isZoomed,
        qualityLevel: baseQuality.gpuQualityLevel,
        maxWorkPx: baseQuality.roiMaxWorkPx,
        fullDecodeEdge: Platform.isAndroid ? baseQuality.androidFullDecodeEdge : 0,
      );
      final img = await _decodeRgbaFrame(frame);
      if (!mounted || reqId != _eyedropperReqId || _eyedropperTarget == null) {
        img?.dispose();
        return;
      }
      setState(() {
        if (isZoomed) {
          _eyedropperRoiImage?.dispose();
          _eyedropperRoiImage = img;
          _eyedropperRoiNormRect = Rect.fromLTWH(
            baseSpec.roiLeft,
            baseSpec.roiTop,
            baseSpec.roiW,
            baseSpec.roiH,
          );
        } else {
          _eyedropperIncidentImage?.dispose();
          _eyedropperIncidentImage = img;
          _eyedropperRoiImage?.dispose();
          _eyedropperRoiImage = null;
          _eyedropperRoiNormRect = null;
        }
      });
    } catch (_) {}
  }

  Future<void> _maybeRefreshStyleBaseProxy(ui.Image img) async {
    final doc = _history.document;
    if (doc.imagingInitialized) return;
    if (doc.effectiveSpectralInit.styleCards.any((c) => c.enabled)) return;
    final w = img.width;
    final h = img.height;
    if (w <= 0 || h <= 0) return;
    try {
      final bd = await img.toByteData(format: ui.ImageByteFormat.rawRgba);
      if (bd == null || !mounted) return;
      _styleSampleRgba = bd;
      _styleSampleW = w;
      _styleSampleH = h;
      const grid = 20;
      final pix = <double>[];
      double srgbToLin(int c) {
        final v = c / 255.0;
        return v <= 0.04045 ? v / 12.92 : math.pow((v + 0.055) / 1.055, 2.4).toDouble();
      }
      for (var gy = 0; gy < grid; gy++) {
        final py = ((gy + 0.5) * h / grid).floor().clamp(0, h - 1);
        for (var gx = 0; gx < grid; gx++) {
          final px = ((gx + 0.5) * w / grid).floor().clamp(0, w - 1);
          final off = (py * w + px) * 4;
          pix.add(srgbToLin(bd.getUint8(off)));
          pix.add(srgbToLin(bd.getUint8(off + 1)));
          pix.add(srgbToLin(bd.getUint8(off + 2)));
        }
      }
      if (mounted) {
        setState(() => _styleBaseProxy = StyleBaseProxy(pixelsLinRgb: pix, width: grid, height: grid));
      }
    } catch (_) {}
  }

  void _exitStyleEyedropper() {
    if (_styleEyedropperCardId == null &&
        _styleEyedropperImage == null &&
        _styleEyedropperRoiImage == null) {
      return;
    }
    _styleEyedropperReqId += 1;
    _eyedropperNmNotifier.value = null;
    setState(() {
      _styleEyedropperCardId = null;
      _eyedropperNm = null;
      _styleEyedropperImage?.dispose();
      _styleEyedropperImage = null;
      _styleEyedropperRoiImage?.dispose();
      _styleEyedropperRoiImage = null;
      _styleEyedropperRoiNormRect = null;
      _styleSampleRoiNormRect = const Rect.fromLTWH(0.0, 0.0, 1.0, 1.0);
    });
  }

  Future<void> _startStyleEyedropper(String cardId, {required bool pickLuma}) async {
    if (_styleEyedropperCardId == cardId) {
      _exitStyleEyedropper();
      return;
    }
    _exitEyedropper(restore: false);
    final reqId = ++_styleEyedropperReqId;
    _eyedropperNmNotifier.value = null;
    setState(() {
      _styleEyedropperCardId = cardId;
      _styleEyedropperPickLuma = pickLuma;
      _eyedropperNm = null;
    });
    if (!widget.enableNativeBridge) return;
    await _refreshStyleEyedropperImage(cardId: cardId, reqId: reqId);
  }

  Future<void> _refreshStyleEyedropperImage({
    required String cardId,
    required int reqId,
  }) async {
    if (!widget.enableNativeBridge) return;
    try {
      // Strictly render the style-free Sensory (感光) lightplate image at the user's active
      // preview resolution and zoomed ROI so style eyedropper never drops to low-res.
      final doc = _history.document;
      final sensoryCfg = doc.effectiveSpectralInit.copyWith(styleCards: const []);
      final sensoryDoc = doc.copyWith(
        imagingInitialized: false,
        spectralInit: sensoryCfg,
        layers: synthesizeLayersFromConfig(sensoryCfg, collapsed: true),
      );
      final baseQuality =
          _isFullscreenPreview ? _previewQuality.fullscreenUpgraded : _previewQuality;
      final baseSpec = _viewportSpec ??
          const ViewportRenderSpec(
            viewportShortPx: 900,
            roiLeft: 0.0,
            roiTop: 0.0,
            roiW: 1.0,
            roiH: 1.0,
            isZoomed: false,
          );
      final isZoomed = baseSpec.isZoomed && (baseSpec.roiW < 0.98 || baseSpec.roiH < 0.98);
      final cappedShort =
          baseSpec.viewportShortPx.clamp(240, baseQuality.viewportShortCap).toInt();
      final frame = await PhotonWorker.instance.renderViewportRgba(
        docJson: sensoryDoc.toJsonString(),
        roiLeft: isZoomed ? baseSpec.roiLeft : 0.0,
        roiTop: isZoomed ? baseSpec.roiTop : 0.0,
        roiW: isZoomed ? baseSpec.roiW : 1.0,
        roiH: isZoomed ? baseSpec.roiH : 1.0,
        viewportShortPx: cappedShort,
        isZoomed: isZoomed,
        qualityLevel: baseQuality.gpuQualityLevel,
        maxWorkPx: baseQuality.roiMaxWorkPx,
        fullDecodeEdge: Platform.isAndroid ? baseQuality.androidFullDecodeEdge : 0,
      );
      if (frame == null || !mounted || reqId != _styleEyedropperReqId || _styleEyedropperCardId != cardId) {
        return;
      }
      final bd = ByteData.sublistView(frame.bytes);
      _styleSampleRgba = bd;
      _styleSampleW = frame.width;
      _styleSampleH = frame.height;
      final roiRect = isZoomed
          ? Rect.fromLTWH(baseSpec.roiLeft, baseSpec.roiTop, baseSpec.roiW, baseSpec.roiH)
          : const Rect.fromLTWH(0.0, 0.0, 1.0, 1.0);
      _styleSampleRoiNormRect = roiRect;

      // Refresh whole-image StyleBaseProxy only when rendering full frame
      StyleBaseProxy? nextProxy;
      if (!isZoomed) {
        const grid = 20;
        final pix = <double>[];
        double srgbToLin(int c) {
          final v = c / 255.0;
          return v <= 0.04045 ? v / 12.92 : math.pow((v + 0.055) / 1.055, 2.4).toDouble();
        }
        for (var gy = 0; gy < grid; gy++) {
          final py = ((gy + 0.5) * frame.height / grid).floor().clamp(0, frame.height - 1);
          for (var gx = 0; gx < grid; gx++) {
            final px = ((gx + 0.5) * frame.width / grid).floor().clamp(0, frame.width - 1);
            final off = (py * frame.width + px) * 4;
            pix.add(srgbToLin(bd.getUint8(off)));
            pix.add(srgbToLin(bd.getUint8(off + 1)));
            pix.add(srgbToLin(bd.getUint8(off + 2)));
          }
        }
        nextProxy = StyleBaseProxy(pixelsLinRgb: pix, width: grid, height: grid);
      }

      final img = await _decodeRgbaFrame(frame);
      if (!mounted || reqId != _styleEyedropperReqId || _styleEyedropperCardId != cardId) {
        img?.dispose();
        return;
      }
      setState(() {
        if (nextProxy != null) {
          _styleBaseProxy = nextProxy;
        }
        if (isZoomed) {
          _styleEyedropperRoiImage?.dispose();
          _styleEyedropperRoiImage = img;
          _styleEyedropperRoiNormRect = roiRect;
        } else {
          _styleEyedropperImage?.dispose();
          _styleEyedropperImage = img;
          _styleEyedropperRoiImage?.dispose();
          _styleEyedropperRoiImage = null;
          _styleEyedropperRoiNormRect = null;
        }
      });
    } catch (_) {}
  }

  void _scheduleEyedropperViewportRefresh() {
    if (!widget.enableNativeBridge) return;
    if (_eyedropperTarget == null && _styleEyedropperCardId == null) return;
    _eyedropperViewportDebounce?.cancel();
    _eyedropperViewportDebounce = Timer(const Duration(milliseconds: 60), () {
      if (!mounted) return;
      final target = _eyedropperTarget;
      if (target != null) {
        _refreshLayerEyedropperImage(
          layerIndex: target.layerIndex,
          reqId: ++_eyedropperReqId,
        );
        return;
      }
      final cardId = _styleEyedropperCardId;
      if (cardId != null) {
        _refreshStyleEyedropperImage(
          cardId: cardId,
          reqId: ++_styleEyedropperReqId,
        );
      }
    });
  }

  void _sampleEyedropperNormalized(double normX, double normY, {required bool commit}) {
    if (_styleEyedropperCardId != null) {
      final cardId = _styleEyedropperCardId!;
      final doc = _history.document;
      final cfg = doc.effectiveSpectralInit;
      final idx = cfg.styleCards.indexWhere((c) => c.id == cardId);
      double nm = 560.0;
      double lumaEv = 0.0;
      final bd = _styleSampleRgba;
      if (bd != null && _styleSampleW > 0 && _styleSampleH > 0) {
        final roi = _styleSampleRoiNormRect;
        final localX = ((normX.clamp(0.0, 1.0) - roi.left) / math.max(roi.width, 1e-5)).clamp(0.0, 1.0);
        final localY = ((normY.clamp(0.0, 1.0) - roi.top) / math.max(roi.height, 1e-5)).clamp(0.0, 1.0);
        final cx = (localX * (_styleSampleW - 1)).round().clamp(0, _styleSampleW - 1);
        final cy = (localY * (_styleSampleH - 1)).round().clamp(0, _styleSampleH - 1);
        double srgbToLin(int c) {
          final v = c / 255.0;
          return v <= 0.04045 ? v / 12.92 : math.pow((v + 0.055) / 1.055, 2.4).toDouble();
        }
        var sumR = 0.0, sumG = 0.0, sumB = 0.0;
        var cnt = 0;
        for (var dy = -1; dy <= 1; dy++) {
          final py = (cy + dy).clamp(0, _styleSampleH - 1);
          for (var dx = -1; dx <= 1; dx++) {
            final px = (cx + dx).clamp(0, _styleSampleW - 1);
            final off = (py * _styleSampleW + px) * 4;
            sumR += srgbToLin(bd.getUint8(off));
            sumG += srgbToLin(bd.getUint8(off + 1));
            sumB += srgbToLin(bd.getUint8(off + 2));
            cnt++;
          }
        }
        final inv = cnt > 0 ? (1.0 / cnt) : 1.0;
        final picked = linearRgbToStylePick(sumR * inv, sumG * inv, sumB * inv);
        nm = picked.$1;
        lumaEv = picked.$3;
      }
      _eyedropperNmNotifier.value = nm;
      if (!commit) return;
      _eyedropperNm = nm;
      if (idx >= 0) {
        final nextCards = List<StyleCardItem>.from(cfg.styleCards);
        final cur = nextCards[idx];
        final bounds = (_styleBaseProxy ?? StyleBaseProxy.syntheticFallback()).lumaBoundsEv;
        final clampedWl = nm.clamp(380.0, 780.0).toDouble();
        final clampedEv = lumaEv.clamp(bounds.minEv, bounds.maxEv).toDouble();
        final wlL = cur.wavelengthTolLeft.clamp(8.0, math.max(8.0, clampedWl - 380.0)).toDouble();
        final wlR = cur.wavelengthTolRight.clamp(8.0, math.max(8.0, 780.0 - clampedWl)).toDouble();
        final evL = cur.lumaRangeLeft.clamp(0.15, math.max(0.15, clampedEv - bounds.minEv)).toDouble();
        final evR = cur.lumaRangeRight.clamp(0.15, math.max(0.15, bounds.maxEv - clampedEv)).toDouble();
        nextCards[idx] = _styleEyedropperPickLuma
            ? cur.copyWith(
                wavelengthNm: clampedWl,
                wavelengthTolLeft: cur.wavelengthAsym ? wlL : math.min(wlL, wlR),
                wavelengthTolRight: cur.wavelengthAsym ? wlR : math.min(wlL, wlR),
                lumaEv: clampedEv,
                lumaRangeLeft: cur.lumaAsym ? evL : math.min(evL, evR),
                lumaRangeRight: cur.lumaAsym ? evR : math.min(evL, evR),
              )
            : cur.copyWith(
                wavelengthNm: clampedWl,
                wavelengthTolLeft: cur.wavelengthAsym ? wlL : math.min(wlL, wlR),
                wavelengthTolRight: cur.wavelengthAsym ? wlR : math.min(wlL, wlR),
              );
        final nextCfg = cfg.copyWith(styleCards: nextCards);
        final nextDoc = doc.copyWith(
          imagingInitialized: false,
          spectralInit: nextCfg,
          layers: synthesizeLayersFromConfig(nextCfg, collapsed: true, styleProxy: _styleBaseProxy),
        );
        _exitStyleEyedropper();
        _history.commitSnapshot(nextDoc);
      } else {
        _exitStyleEyedropper();
      }
      return;
    }
    final target = _eyedropperTarget;
    if (target == null) return;
    final doc = _history.document;
    final nm = widget.enableNativeBridge
        ? PhotonBridge.instance.sampleLayerIncidentEyedropperNm(
            normX,
            normY,
            quarterTurns: doc.print.quarterTurns,
          )
        : 545.0;

    _eyedropperNmNotifier.value = nm;
    if (!commit) return;
    _eyedropperNm = nm;

    if (target.layerIndex < doc.layers.length) {
      final layer = doc.layers[target.layerIndex];
      final ch = layer.chromogenic;
      if (ch != null && target.sourceIndex < ch.sources.length) {
        final nextSources = List<WavelengthSource>.from(ch.sources);
        final curSrc = nextSources[target.sourceIndex];
        final clampedWl = nm.clamp(380.0, 780.0).toDouble();
        final maxL = math.max(5.0, clampedWl - 380.0);
        final maxR = math.max(5.0, 780.0 - clampedWl);
        final nextL = curSrc.effectiveLeftHalfNm.clamp(5.0, maxL).toDouble();
        final nextR = curSrc.effectiveRightHalfNm.clamp(5.0, maxR).toDouble();
        nextSources[target.sourceIndex] = curSrc.isAsymmetric
            ? curSrc.copyWith(
                wavelengthNm: clampedWl,
                toleranceLeftNm: nextL,
                toleranceRightNm: nextR,
                toleranceNm: nextL + nextR,
              )
            : curSrc.copyWith(
                wavelengthNm: clampedWl,
                toleranceNm: math.min(nextL, nextR) * 2.0,
                clearAsymmetric: true,
              );
        final nextLayers = List<LayerItem>.from(doc.layers);
        // Editing W does NOT reset Curve B per specification.
        nextLayers[target.layerIndex] =
            layer.copyWith(chromogenic: ch.copyWith(sources: nextSources));
        final nextDoc = doc.copyWith(layers: nextLayers);
        _eyedropperNmNotifier.value = null;
        setState(() {
          _eyedropperTarget = null;
          _eyedropperNm = null;
          _wavelengthBeforeEyedropper = null;
          _eyedropperReqId += 1;
          _eyedropperIncidentImage?.dispose();
          _eyedropperIncidentImage = null;
          _eyedropperRoiImage?.dispose();
          _eyedropperRoiImage = null;
          _eyedropperRoiNormRect = null;
        });
        _history.commitSnapshot(nextDoc);
      }
    }
  }

  void _exitEyedropper({bool restore = true}) {
    if (_eyedropperTarget == null) return;
    if (restore) {
      _cancelEyedropperDrag();
    }
    _eyedropperNmNotifier.value = null;
    setState(() {
      _eyedropperTarget = null;
      _eyedropperNm = null;
      _wavelengthBeforeEyedropper = null;
      _eyedropperReqId += 1;
      _eyedropperIncidentImage?.dispose();
      _eyedropperIncidentImage = null;
      _eyedropperRoiImage?.dispose();
      _eyedropperRoiImage = null;
      _eyedropperRoiNormRect = null;
    });
  }

  Future<void> _startResidualLightPreview(
    int layerIndex,
    LayerItem layer,
    AppLocalizations l10n,
  ) async {
    final reqId = ++_residualLightReqId;
    setState(() {
      _residualLightBadge = l10n.residualLightBadge(layer.name);
      _residualLightImage?.dispose();
      _residualLightImage = null;
    });
    if (!widget.enableNativeBridge) return;
    try {
      final frame = await PhotonBridge.renderLayerIncidentInIsolate(
        _history.document.toJsonString(),
        layerIndex + 1,
      );
      final img = await _decodeRgbaFrame(frame);
      if (!mounted || reqId != _residualLightReqId) {
        img?.dispose();
        return;
      }
      setState(() {
        _residualLightImage?.dispose();
        _residualLightImage = img;
      });
    } catch (_) {}
  }

  void _stopResidualLightPreview() {
    if (_residualLightBadge == null && _residualLightImage == null) return;
    setState(() {
      _residualLightReqId += 1;
      _residualLightImage?.dispose();
      _residualLightImage = null;
      _residualLightBadge = null;
    });
  }

  /// Long-pressing a Style card's eye icon previews the stack up to & including that card
  /// (temporarily ignoring all Style cards below it).
  Future<void> _startStyleLayerPreview(
    int cardIndex,
    StyleCardItem card,
    String displayName,
  ) async {
    final reqId = ++_residualLightReqId;
    setState(() {
      _residualLightBadge = displayName;
    });
    if (!widget.enableNativeBridge) return;
    try {
      final doc = _history.document;
      final cfg = doc.effectiveSpectralInit;
      final subCards = cfg.styleCards.sublist(0, math.min(cardIndex + 1, cfg.styleCards.length));
      final subCfg = cfg.copyWith(styleCards: subCards);
      final subDoc = doc.copyWith(
        imagingInitialized: false,
        spectralInit: subCfg,
        layers: synthesizeLayersFromConfig(subCfg, collapsed: true, styleProxy: _styleBaseProxy),
      );
      final baseQuality =
          _isFullscreenPreview ? _previewQuality.fullscreenUpgraded : _previewQuality;
      final baseSpec = _viewportSpec ??
          const ViewportRenderSpec(
            viewportShortPx: 900,
            roiLeft: 0.0,
            roiTop: 0.0,
            roiW: 1.0,
            roiH: 1.0,
            isZoomed: false,
          );
      final cappedShort =
          baseSpec.viewportShortPx.clamp(240, baseQuality.viewportShortCap).toInt();
      final frame = await PhotonWorker.instance.renderViewportRgba(
        docJson: subDoc.toJsonString(),
        roiLeft: 0.0,
        roiTop: 0.0,
        roiW: 1.0,
        roiH: 1.0,
        viewportShortPx: cappedShort,
        isZoomed: false,
        qualityLevel: baseQuality.gpuQualityLevel,
        maxWorkPx: baseQuality.roiMaxWorkPx,
        fullDecodeEdge: Platform.isAndroid ? baseQuality.androidFullDecodeEdge : 0,
      );
      final img = await _decodeRgbaFrame(frame);
      if (!mounted || reqId != _residualLightReqId) {
        img?.dispose();
        return;
      }
      setState(() {
        _residualLightImage?.dispose();
        _residualLightImage = img;
      });
    } catch (_) {}
  }

  void _cancelEyedropperDrag() {
    final target = _eyedropperTarget;
    final prevNm = _wavelengthBeforeEyedropper;
    if (target == null || prevNm == null) return;
    final doc = _history.document;
    if (target.layerIndex < doc.layers.length) {
      final layer = doc.layers[target.layerIndex];
      final ch = layer.chromogenic;
      if (ch != null && target.sourceIndex < ch.sources.length) {
        final nextSources = List<WavelengthSource>.from(ch.sources);
        nextSources[target.sourceIndex] =
            nextSources[target.sourceIndex].copyWith(wavelengthNm: prevNm);
        final nextLayers = List<LayerItem>.from(doc.layers);
        nextLayers[target.layerIndex] =
            layer.copyWith(chromogenic: ch.copyWith(sources: nextSources));
        setState(() => _eyedropperNm = null);
        _history.updatePreviewOnly(doc.copyWith(layers: nextLayers));
      }
    }
  }

  void _performUndo() {
    if (!_history.canUndo || _showPresetPanel) return;
    _history.undo();
  }

  void _performRedo() {
    if (!_history.canRedo || _showPresetPanel) return;
    _history.redo();
  }

  EditDocument _buildDocumentWithPreset(EditDocument baseline, FilmPreset preset) {
    final isStylePreset = preset.presetKind == FilmPresetKind.style &&
        preset.spectralInitConfig != null;
    final nextLayers = isStylePreset
        ? synthesizeLayersFromConfig(
            preset.spectralInitConfig!,
            collapsed: true,
            styleProxy: _styleBaseProxy,
          )
        : preset.layers.map((l) => l.copyWith(collapsed: true)).toList();
    final nextInput = preset.inputLumaCurve != null
        ? baseline.input.copyWith(lumaCurve: preset.inputLumaCurve)
        : baseline.input;
    final nextPrint = preset.dynamicRangeStops != null
        ? baseline.print.copyWith(dynamicRangeStops: preset.dynamicRangeStops)
        : baseline.print;
    return baseline.copyWith(
      input: nextInput,
      print: nextPrint,
      layers: nextLayers,
      imagingInitialized: !isStylePreset,
      spectralInit: isStylePreset ? preset.spectralInitConfig : baseline.spectralInit,
    );
  }

  Future<void> _openDoubleExposureCamera() async {
    final preview = _previewImage;
    if (preview == null || !mounted) return;
    if (_hasUnsavedChanges) {
      final l10n = AppLocalizations.of(context)!;
      final choice = await showDialog<String>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: Text(l10n.finishEditingTitle),
          content: Text(l10n.finishEditingPrompt),
          actions: [
            TextButton(
              key: const ValueKey<String>('finish_dialog_cancel'),
              onPressed: () => Navigator.of(ctx).pop('cancel'),
              child: Text(l10n.finishCancel),
            ),
            TextButton(
              key: const ValueKey<String>('finish_dialog_no'),
              onPressed: () => Navigator.of(ctx).pop('no'),
              child: Text(l10n.finishDiscardNo),
            ),
            FilledButton(
              key: const ValueKey<String>('finish_dialog_yes'),
              onPressed: () => Navigator.of(ctx).pop('yes'),
              child: Text(l10n.finishSaveYes),
            ),
          ],
        ),
      );
      if (!mounted || (choice != 'yes' && choice != 'no')) return;
      if (choice == 'yes') {
        _persistCurrentDocument();
      }
    }
    final currentPreview = _previewImage;
    if (currentPreview == null || !mounted) return;
    final ui.Image overlayClone = currentPreview.clone();
    Navigator.of(context).pop<ui.Image>(overlayClone);
  }

  void _togglePresetPanel() {
    if (_showPresetPanel) {
      _closePresetPanel(restoreOriginal: true);
    } else {
      setState(() {
        _docBeforePresetPanel = _history.document;
        _selectedPresetId = null;
        _showPresetPanel = true;
      });
      _presetPanelAnimCtrl.forward();
    }
  }

  void _cancelPresetPreview() {
    final baseline = _docBeforePresetPanel;
    setState(() {
      _selectedPresetId = null;
    });
    if (baseline != null) {
      _history.replaceCurrentWithoutHistory(baseline);
    }
  }

  void _closePresetPanel({required bool restoreOriginal}) {
    final baseline = _docBeforePresetPanel;
    setState(() {
      _docBeforePresetPanel = null;
      _selectedPresetId = null;
      _showPresetPanel = false;
    });
    _presetPanelAnimCtrl.reverse();
    if (restoreOriginal && baseline != null) {
      _history.replaceCurrentWithoutHistory(baseline);
    }
  }

  bool _canTriggerGlobalHistoryShortcut() {
    if (!mounted) return false;
    final route = ModalRoute.of(context);
    if (route != null && !route.isCurrent) return false;
    if (_curveSession != null || _isCropMode || _showPresetPanel || _renamingLayerId != null) {
      return false;
    }
    final focusedWidget = FocusManager.instance.primaryFocus?.context?.widget;
    if (focusedWidget is EditableText) return false;
    return true;
  }

  void _handleEditorPointerDown(PointerDownEvent event) {
    if (!_canTriggerGlobalHistoryShortcut()) return;
    if ((event.buttons & kBackMouseButton) != 0) {
      _performUndo();
    } else if ((event.buttons & kForwardMouseButton) != 0) {
      _performRedo();
    }
  }

  bool _handleEditorKeyEvent(KeyEvent event) {
    if (event is! KeyDownEvent) return false;
    final key = event.logicalKey;
    if (key == LogicalKeyboardKey.escape && _eyedropperTarget != null) {
      final route = ModalRoute.of(context);
      final focusedWidget = FocusManager.instance.primaryFocus?.context?.widget;
      if ((route == null || route.isCurrent) && focusedWidget is! EditableText) {
        _exitEyedropper(restore: true);
        return true;
      }
    }
    if (!_canTriggerGlobalHistoryShortcut()) return false;

    if (!Platform.isAndroid &&
        (key == LogicalKeyboardKey.browserBack || key == LogicalKeyboardKey.goBack)) {
      _performUndo();
      return true;
    }
    if (key == LogicalKeyboardKey.browserForward) {
      _performRedo();
      return true;
    }

    final ctrl = HardwareKeyboard.instance.isControlPressed ||
        HardwareKeyboard.instance.isMetaPressed;
    if (ctrl) {
      final shift = HardwareKeyboard.instance.isShiftPressed;
      if (key == LogicalKeyboardKey.keyZ) {
        if (shift) {
          _performRedo();
        } else {
          _performUndo();
        }
        return true;
      }
      if (key == LogicalKeyboardKey.keyY) {
        _performRedo();
        return true;
      }
    }
    return false;
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final isCurveOpen = _curveSession != null;
    final hideSidePanel = isCurveOpen || _isCropMode || _isFullscreenPreview;
    final hasSubModeOpen = isCurveOpen || _isCropMode || _isFullscreenPreview || _showPresetPanel;

    final hideBottomUndoRedo = _isFullscreenPreview ||
        _isCropMode ||
        isCurveOpen ||
        _showPresetPanel ||
        _eyedropperTarget != null;

    return PopScope(
      canPop: !hasSubModeOpen && !_hasUnsavedChanges,
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) return;
        if (isCurveOpen) {
          final restored = _preCurveDoc ??
              _curveSession!.applyCurve(
                _history.document,
                _curveSession!.initialCurve,
              );
          setState(() {
            _curveSession = null;
            _preCurveDoc = null;
          });
          _history.updatePreviewOnly(restored);
        } else if (_isCropMode) {
          setState(() => _isCropMode = false);
        } else if (_showPresetPanel) {
          _closePresetPanel(restoreOriginal: true);
        } else if (_isFullscreenPreview) {
          setState(() => _isFullscreenPreview = false);
          _schedulePreviewRender();
        } else if (_hasUnsavedChanges) {
          _handleFinishPressed();
        }
      },
      child: Scaffold(
      resizeToAvoidBottomInset: false,
      body: Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: _handleEditorPointerDown,
        child: SafeArea(
            child: BrushedMetalSurface(
              child: LayoutBuilder(
                builder: (context, constraints) {
                  final isPortrait = constraints.maxWidth <= constraints.maxHeight;
                  final isWidePortraitTwoCol = isPortrait &&
                      (constraints.maxWidth / math.max(1.0, constraints.maxHeight) >=
                          9.0 / 16.0 - 1e-4);
                  final isDark = theme.brightness == Brightness.dark;
                  final undoFg = isDark ? Colors.white : const Color(0xFF262626);
                  final undoShadows = isDark
                      ? const [
                          Shadow(
                            color: Colors.black87,
                            blurRadius: 6,
                            offset: Offset(0, 1),
                          ),
                        ]
                      : const [
                          Shadow(
                            color: Color(0xAAFFFFFF),
                            blurRadius: 5,
                            offset: Offset(0, 1),
                          ),
                        ];

                  final previewArea = Expanded(
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        _isCropMode
                            ? CropRotateOverlay(
                                uncroppedImage: _cropBaseImage ?? _previewImage,
                                initialCropLeft: _history.document.print.cropLeft,
                                initialCropTop: _history.document.print.cropTop,
                                initialCropWidth: _history.document.print.cropWidth,
                                initialCropHeight: _history.document.print.cropHeight,
                                initialRotationDeg: _history.document.print.rotationDeg,
                                onApply: (res) {
                                  final doc = _history.document;
                                  final next = doc.copyWith(
                                    print: doc.print.copyWith(
                                      sensorSize: 1.0,
                                      sensorOffsetX: 0.0,
                                      sensorOffsetY: 0.0,
                                      cropLeft: res.cropLeft,
                                      cropTop: res.cropTop,
                                      cropWidth: res.cropWidth,
                                      cropHeight: res.cropHeight,
                                      rotationDeg: res.rotationDeg,
                                    ),
                                  );
                                  setState(() => _isCropMode = false);
                                  _history.commitSnapshot(next);
                                },
                                onCancel: () {
                                  setState(() => _isCropMode = false);
                                },
                              )
                            : _buildPreviewPane(l10n, theme, isPortrait: isPortrait),
                        if (!hideBottomUndoRedo)
                          Positioned(
                            right: 12,
                            top: isPortrait ? null : 12,
                            bottom: isPortrait ? 12 : null,
                            child: Row(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                IconButton(
                                  key: const ValueKey<String>('editor_undo_btn'),
                                  tooltip: l10n.undo,
                                  visualDensity: VisualDensity.compact,
                                  style: const ButtonStyle(
                                    backgroundColor: WidgetStatePropertyAll(Colors.transparent),
                                    surfaceTintColor: WidgetStatePropertyAll(Colors.transparent),
                                    shadowColor: WidgetStatePropertyAll(Colors.transparent),
                                  ),
                                  icon: Icon(
                                    Icons.undo,
                                    size: 21,
                                    color: _history.canUndo
                                        ? undoFg
                                        : undoFg.withValues(alpha: 0.32),
                                    shadows: undoShadows,
                                  ),
                                  onPressed: _history.canUndo ? _performUndo : null,
                                ),
                                const SizedBox(width: 2),
                                IconButton(
                                  key: const ValueKey<String>('editor_redo_btn'),
                                  tooltip: l10n.redo,
                                  visualDensity: VisualDensity.compact,
                                  style: const ButtonStyle(
                                    backgroundColor: WidgetStatePropertyAll(Colors.transparent),
                                    surfaceTintColor: WidgetStatePropertyAll(Colors.transparent),
                                    shadowColor: WidgetStatePropertyAll(Colors.transparent),
                                  ),
                                  icon: Icon(
                                    Icons.redo,
                                    size: 21,
                                    color: _history.canRedo
                                        ? undoFg
                                        : undoFg.withValues(alpha: 0.32),
                                    shadows: undoShadows,
                                  ),
                                  onPressed: _history.canRedo ? _performRedo : null,
                                ),
                              ],
                            ),
                          ),
                        if (_isFullscreenPreview)
                          Positioned(
                            left: 14,
                            right: 14,
                            top: isPortrait ? null : 14,
                            bottom: isPortrait ? 14 : null,
                            child: IgnorePointer(
                              child: Align(
                                alignment: Alignment.centerRight,
                                child: Column(
                                  key: const ValueKey<String>('editor_fullscreen_photo_info'),
                                  mainAxisSize: MainAxisSize.min,
                                  crossAxisAlignment: CrossAxisAlignment.end,
                                  children: [
                                    for (final line in _buildFullscreenPhotoInfoLines())
                                      Text(
                                        line,
                                        maxLines: 1,
                                        softWrap: false,
                                        overflow: TextOverflow.ellipsis,
                                        textAlign: TextAlign.right,
                                        style: TextStyle(
                                          fontSize: 11.5,
                                          height: 1.35,
                                          fontWeight: FontWeight.w500,
                                          letterSpacing: 0.15,
                                          color: undoFg.withValues(alpha: 0.9),
                                          shadows: undoShadows,
                                        ),
                                      ),
                                  ],
                                ),
                              ),
                            ),
                          ),
                      ],
                    ),
                  );

                  final thumbBaseDoc = _docBeforePresetPanel ?? _history.document;

                  final presetPanelWidget = LightfilmPresetPanel(
                    key: _presetPanelKey,
                    photoPath: widget.photoPath,
                    currentDocument: _history.document,
                    thumbnailBaseDocument: thumbBaseDoc,
                    selectedPresetId: _selectedPresetId,
                    useControlledSelection: true,
                    styleBaseProxy: _styleBaseProxy,
                    enableNativeBridge: widget.enableNativeBridge,
                    windowsLightplateDir: widget.windowsLightplateDir,
                    temporaryPresets: List<FilmPreset>.unmodifiable(_temporaryPresets),
                    onAddTemporaryPreset: () {
                      final name = PresetStore.nextTemporaryName(_temporaryPresets);
                      final now = DateTime.now().microsecondsSinceEpoch;
                      final curDoc = _history.document;
                      final isStyle = !curDoc.imagingInitialized;
                      setState(() {
                        _temporaryPresets.insert(
                          0,
                          FilmPreset(
                            id: 'temp_$now',
                            name: name,
                            createdAtMs: now,
                            layers: curDoc.layers
                                .map((l) => l.copyWith(collapsed: true))
                                .toList(),
                            presetKind: isStyle ? FilmPresetKind.style : FilmPresetKind.imaging,
                            spectralInitConfig: isStyle ? curDoc.effectiveSpectralInit : null,
                            inputLumaCurve: Curve1D(
                              points: List<CurvePoint>.from(curDoc.input.lumaCurve.points),
                            ),
                            dynamicRangeStops: curDoc.print.dynamicRangeStops,
                          ),
                        );
                      });
                    },
                    onClearTemporaryPresets: () {
                      setState(() {
                        _temporaryPresets.clear();
                      });
                    },
                    onCancelPreview: _cancelPresetPreview,
                    onRenameTemporaryPreset: (id, newName) {
                      setState(() {
                        for (var i = 0; i < _temporaryPresets.length; i++) {
                          if (_temporaryPresets[i].id == id) {
                            final old = _temporaryPresets[i];
                            _temporaryPresets[i] = FilmPreset(
                              format: old.format,
                              version: old.version,
                              id: old.id,
                              name: newName,
                              createdAtMs: old.createdAtMs,
                              layers: old.layers,
                              presetKind: old.presetKind,
                              spectralInitConfig: old.spectralInitConfig,
                              inputLumaCurve: old.inputLumaCurve,
                              dynamicRangeStops: old.dynamicRangeStops,
                            );
                            break;
                          }
                        }
                      });
                    },
                    onDeleteTemporaryPreset: (id) {
                      setState(() {
                        _temporaryPresets.removeWhere((p) => p.id == id);
                      });
                    },
                    onPreviewLayers: (previewLayers) {
                      final baseline = _docBeforePresetPanel ?? _history.document;
                      _docBeforePresetPanel ??= baseline;
                      _history.replaceCurrentWithoutHistory(
                        baseline.copyWith(
                          layers: previewLayers,
                          imagingInitialized: true,
                        ),
                      );
                    },
                    onPreviewPreset: (preset) {
                      final baseline = _docBeforePresetPanel ?? _history.document;
                      setState(() {
                        _docBeforePresetPanel ??= baseline;
                        _selectedPresetId = preset.id;
                      });
                      _history.replaceCurrentWithoutHistory(
                        _buildDocumentWithPreset(baseline, preset),
                      );
                    },
                    onApplyPreset: (preset) {
                      final baseline = _docBeforePresetPanel ?? _history.document;
                      final committedDoc = _selectedPresetId == preset.id
                          ? _history.document
                          : _buildDocumentWithPreset(baseline, preset);
                      setState(() {
                        _showPresetPanel = false;
                        _docBeforePresetPanel = null;
                        _selectedPresetId = null;
                        _expandedLayerId = null;
                      });
                      _presetPanelAnimCtrl.reverse();
                      _history.commitSnapshot(committedDoc);
                    },
                    onApplyLayers: (layers) {
                      final collapsed =
                          layers.map((l) => l.copyWith(collapsed: true)).toList();
                      final baseline = _docBeforePresetPanel ?? _history.document;
                      setState(() {
                        _expandedLayerId = null;
                        _docBeforePresetPanel = null;
                        _selectedPresetId = null;
                        _showPresetPanel = false;
                      });
                      _presetPanelAnimCtrl.reverse();
                      _history.commitSnapshot(
                        baseline.copyWith(
                          layers: collapsed,
                          imagingInitialized: true,
                        ),
                      );
                    },
                  );

                  final Widget editingPanel = Offstage(
                    offstage: hideSidePanel,
                    child: isPortrait
                        ? SizedBox(
                            height: math.min(360.0, constraints.maxHeight * 0.62),
                            child: DecoratedBox(
                              decoration: BoxDecoration(
                                border: Border(top: BorderSide(color: theme.dividerColor)),
                              ),
                              child: Row(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  Expanded(
                                    child: _buildSectionWithPresetOverlay(
                                      l10n: l10n,
                                      theme: theme,
                                      presetPanelWidget: presetPanelWidget,
                                      isPortrait: true,
                                      twoColumnChromo: isWidePortraitTwoCol,
                                    ),
                                  ),
                                  VerticalDivider(width: 1, color: theme.dividerColor),
                                  _buildVerticalMenuBar(l10n, theme),
                                ],
                              ),
                            ),
                          )
                        : SizedBox(
                            width: 360,
                            child: DecoratedBox(
                              decoration: BoxDecoration(
                                border: Border(left: BorderSide(color: theme.dividerColor)),
                              ),
                              child: Column(
                                children: [
                                  _buildTopMenuBar(l10n, theme),
                                  Divider(height: 1, color: theme.dividerColor),
                                  Expanded(
                                    child: _buildSectionWithPresetOverlay(
                                      l10n: l10n,
                                      theme: theme,
                                      presetPanelWidget: presetPanelWidget,
                                      isPortrait: false,
                                      twoColumnChromo: false,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                  );

                  return Stack(
                    children: [
                      if (isPortrait)
                        Column(children: [previewArea, editingPanel])
                      else
                        Row(children: [previewArea, editingPanel]),

                // Bottom-right transparent floating curve editor
                if (isCurveOpen)
                  Positioned(
                    right: 16,
                    bottom: 16,
                    child: Builder(
                      builder: (context) {
                        final session = _curveSession!;
                        final dualLayer = session.dualLayerId != null
                            ? _history.document.layers
                                .where((l) => l.id == session.dualLayerId)
                                .firstOrNull
                            : null;
                        final dualCh = dualLayer?.chromogenic;
                        return FloatingCurveOverlay(
                          key: ValueKey<String>(
                            'floating_curve_${session.dualLayerId ?? session.title}',
                          ),
                          title: session.title,
                          initialCurve: session.initialCurve,
                          defaultCurve: session.defaultCurve,
                          axisKind: session.axisKind,
                          outputSoftness: session.outputSoftness,
                          defaultOutputSoftness: session.defaultOutputSoftness,
                          dynamicRangeStops: session.dynamicRangeStops,
                          defaultDynamicRangeStops: session.defaultDynamicRangeStops,
                          isDualABMode: session.isDualABMode,
                          initialCurveA: session.initialCurveA,
                          defaultCurveA: session.defaultCurveA,
                          spectrumCenterNm: session.spectrumCenterNm,
                          spectrumLeftHalfNm: session.spectrumLeftHalfNm,
                          spectrumRightHalfNm: session.spectrumRightHalfNm,
                          spectrumSoftness: session.spectrumSoftness,
                          accentColor: session.accentColor,
                          textureYGradientColors: (session.textureVizLayerId != null
                                  ? _activeSliderViz?.textureActivationY
                                  : null) ??
                              session.textureYGradientColors,
                          curveAEnabled: dualCh?.curveAEnabled ?? true,
                          curveBEnabled: dualCh?.curveBEnabled ?? true,
                          onToggleCurveA: session.dualLayerId == null
                              ? null
                              : () {
                                  final doc = _history.document;
                                  final idx = doc.layers.indexWhere(
                                      (l) => l.id == session.dualLayerId);
                                  if (idx < 0) return;
                                  final l = doc.layers[idx];
                                  final ch = l.chromogenic;
                                  if (ch == null) return;
                                  _updateLayerAt(
                                    idx,
                                    l.copyWith(
                                      chromogenic: ch.copyWith(
                                        curveAEnabled: !ch.curveAEnabled,
                                      ),
                                    ),
                                    commit: false,
                                  );
                                },
                          onToggleCurveB: session.dualLayerId == null
                              ? null
                              : () {
                                  final doc = _history.document;
                                  final idx = doc.layers.indexWhere(
                                      (l) => l.id == session.dualLayerId);
                                  if (idx < 0) return;
                                  final l = doc.layers[idx];
                                  final ch = l.chromogenic;
                                  if (ch == null) return;
                                  _updateLayerAt(
                                    idx,
                                    l.copyWith(
                                      chromogenic: ch.copyWith(
                                        curveBEnabled: !ch.curveBEnabled,
                                      ),
                                    ),
                                    commit: false,
                                  );
                                },
                          onOutputSoftnessChanged: session.onApplyOutputSoftness != null
                              ? (softness) {
                                  _history.updatePreviewOnly(
                                    session.onApplyOutputSoftness!(
                                        _history.document, softness),
                                  );
                                }
                              : null,
                          onDynamicRangeStopsChanged: session.onApplyDynamicRangeStops != null
                              ? (stops) {
                                  _history.updatePreviewOnly(
                                    session.onApplyDynamicRangeStops!(
                                        _history.document, stops),
                                  );
                                }
                              : null,
                          onLiveChanged: (curve) {
                            _history.updatePreviewOnly(
                                session.applyCurve(_history.document, curve));
                          },
                          onDualLiveChanged: (curveA, curveB) {
                            if (session.applyDualCurves != null) {
                              _history.updatePreviewOnly(
                                session.applyDualCurves!(
                                    _history.document, curveA, curveB),
                              );
                            }
                          },
                          onConfirm: (curve) {
                            final next =
                                session.applyCurve(_history.document, curve);
                            setState(() {
                              _curveSession = null;
                              _preCurveDoc = null;
                            });
                            _history.commitSnapshot(next);
                          },
                          onDualConfirm: (curveA, curveB) {
                            final next = session.applyDualCurves != null
                                ? session.applyDualCurves!(
                                    _history.document, curveA, curveB)
                                : session.applyCurve(_history.document, curveB);
                            setState(() {
                              _curveSession = null;
                              _preCurveDoc = null;
                            });
                            _history.commitSnapshot(next);
                          },
                          onCancel: () {
                            final restored = _preCurveDoc ??
                                session.applyCurve(
                                  _history.document,
                                  session.initialCurve,
                                );
                            setState(() {
                              _curveSession = null;
                              _preCurveDoc = null;
                            });
                            _history.updatePreviewOnly(restored);
                          },
                        );
                      },
                    ),
                  ),
                    ],
                  );
                },
              ),
            ),
        ),
      ),
    ),
    );
  }

  String _formatShutterSpeed(double sec) {
    if (sec >= 0.995) {
      final s = sec >= 10.0 ? sec.toStringAsFixed(0) : sec.toStringAsFixed(1);
      return '${s.endsWith('.0') ? s.substring(0, s.length - 2) : s}s';
    }
    final denom = (1.0 / sec).round().clamp(1, 1000000);
    return '1/${denom}s';
  }

  List<String> _buildFullscreenPhotoInfoLines() {
    final lines = <String>[];
    final name = widget.photoTitle.trim();
    if (name.isNotEmpty) {
      lines.add(name);
    }
    final info = _photoInfo;
    if (info != null) {
      final make = info.cameraMake?.trim() ?? '';
      final model = info.cameraModel?.trim() ?? '';
      if (model.isNotEmpty) {
        if (make.isNotEmpty && !model.toLowerCase().startsWith(make.toLowerCase())) {
          lines.add('$make $model');
        } else {
          lines.add(model);
        }
      } else if (make.isNotEmpty) {
        lines.add(make);
      }

      final exposureParts = <String>[];
      if (info.exposureTimeSec != null && info.exposureTimeSec! > 0) {
        exposureParts.add(_formatShutterSpeed(info.exposureTimeSec!));
      }
      if (info.iso != null && info.iso! > 0) {
        exposureParts.add('ISO ${info.iso}');
      }
      if (info.fNumber != null && info.fNumber! > 0) {
        final f = info.fNumber!;
        final fStr = (f * 10).round() % 10 == 0 ? f.toStringAsFixed(0) : f.toStringAsFixed(1);
        exposureParts.add('f/$fStr');
      }
      if (info.focalLengthMm != null && info.focalLengthMm! > 0) {
        final fl = info.focalLengthMm!;
        final flStr = (fl * 10).round() % 10 == 0 ? fl.toStringAsFixed(0) : fl.toStringAsFixed(1);
        exposureParts.add('${flStr}mm');
      }
      if (exposureParts.isNotEmpty) {
        lines.add(exposureParts.join(' · '));
      }

      final w = info.origWidth > 0 ? info.origWidth : info.width;
      final h = info.origHeight > 0 ? info.origHeight : info.height;
      if (w > 0 && h > 0) {
        lines.add('$w×$h');
      }
    }
    return lines;
  }

  Widget _buildPreviewPane(
    AppLocalizations l10n,
    ThemeData theme, {
    bool isPortrait = false,
  }) {
    final activeGraded = _isViewportDragging ? (_dragPreviewImage ?? _previewImage) : _previewImage;
    final activeOriginal =
        _isViewportDragging ? (_dragOriginalPreviewImage ?? _originalPreviewImage) : _originalPreviewImage;
    final activeRoi = _isViewportDragging
        ? (_basePreviewStale ? (_dragRoiImage ?? _roiImage) : null)
        : _roiImage;
    final activeRoiNorm = (_isViewportDragging && !_basePreviewStale) ? null : _roiNormRect;
    final activeOrigRoi = _isViewportDragging ? null : _originalRoiImage;
    final activeOrigRoiNorm = _isViewportDragging ? null : _originalRoiNormRect;

    final viewport = PreviewViewport(
      gradedImage: activeGraded,
      originalImage: activeOriginal,
      originalRoiImage: activeOrigRoi,
      originalRoiNormRect: activeOrigRoiNorm,
      eyedropperImage: _styleEyedropperCardId != null ? _styleEyedropperImage : _eyedropperIncidentImage,
      eyedropperRoiImage: _styleEyedropperCardId != null ? _styleEyedropperRoiImage : _eyedropperRoiImage,
      eyedropperRoiNormRect: _styleEyedropperCardId != null ? _styleEyedropperRoiNormRect : _eyedropperRoiNormRect,
      residualLightImage: _residualLightImage,
      residualLightBadge: _residualLightBadge,
      roiImage: activeRoi,
      roiNormRect: activeRoiNorm,
      referenceAspectRatio: _referenceAspectRatio,
      placeholderTitle: widget.photoTitle,
      errorText: _photoInfo?.error,
      isEyedropper: _eyedropperTarget != null || _styleEyedropperCardId != null,
      originalBadgeLabel: l10n.originalPreviewBadge,
      eyedropperHintLabel: l10n.eyedropperHint,
      sbsCompareLabel: l10n.sbsCompare,
      sbsOriginalLabel: l10n.sbsOriginalLabel,
      sbsPreviewLabel: l10n.sbsPreviewLabel,
      eyedropperNm: _eyedropperNm,
      eyedropperNmListenable: _eyedropperNmNotifier,
      isPortrait: isPortrait,
      onSampleEyedropper: _sampleEyedropperNormalized,
      onCancelEyedropperDrag: _cancelEyedropperDrag,
      onCancelEyedropper: () {
        _exitStyleEyedropper();
        _exitEyedropper(restore: true);
      },
      onSbsChanged: (sbs) {
        if (_isSbsPreviewActive != sbs) {
          setState(() => _isSbsPreviewActive = sbs);
          if (sbs) {
            _schedulePreviewRender(interactive: false);
          }
        }
      },
      onViewportDraggingChanged: _handleViewportDraggingChanged,
      onViewportChanged: (spec) {
        final wasZoomed = _viewportSpec?.isZoomed ?? false;
        _viewportSpec = spec;
        if (_isViewportDragging) {
          _needsPostDragRender = true;
          return;
        }
        if (!spec.isZoomed &&
            wasZoomed &&
            !_basePreviewStale &&
            (_roiImage != null || _originalRoiImage != null)) {
          setState(() {
            _roiImage?.dispose();
            _roiImage = null;
            _dragRoiImage?.dispose();
            _dragRoiImage = null;
            _dragRoiGen++;
            _originalRoiImage?.dispose();
            _originalRoiImage = null;
            _roiNormRect = null;
            _originalRoiNormRect = null;
          });
          _scheduleEyedropperViewportRefresh();
          return;
        }
        _schedulePreviewRender();
        _scheduleEyedropperViewportRefresh();
      },
      onSingleTap: () {
        if (_curveSession != null ||
            _isCropMode ||
            _eyedropperTarget != null ||
            _styleEyedropperCardId != null) {
          return;
        }
        setState(() => _isFullscreenPreview = !_isFullscreenPreview);
        _schedulePreviewRender();
      },
    );
    return viewport;
  }

  Widget _buildTopMenuBar(AppLocalizations l10n, ThemeData theme) {
    final tabKeys = const [
      ValueKey<String>('editor_tab_input'),
      ValueKey<String>('editor_tab_layers'),
      ValueKey<String>('editor_tab_print'),
    ];
    final tabLabels = [l10n.tabInput, l10n.tabLayers, l10n.tabPrint];

    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
      child: Row(
        children: [
          Expanded(
            child: Visibility(
              visible: !_showPresetPanel,
              maintainSize: true,
              maintainAnimation: true,
              maintainState: true,
              child: Row(
                children: List.generate(3, (idx) {
                  final selected = _selectedSection == idx;
                  return Expanded(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 2),
                      child: InkWell(
                        key: tabKeys[idx],
                        borderRadius: BorderRadius.circular(8),
                        onTap: () {
                          setState(() => _selectedSection = idx);
                          if (idx == 1) {
                            _scheduleSliderVizUpdate(immediate: true);
                          }
                        },
                        child: Container(
                          padding: const EdgeInsets.symmetric(vertical: 6),
                          alignment: Alignment.center,
                          decoration: BoxDecoration(
                            color: selected
                                ? theme.colorScheme.primary.withValues(alpha: 0.16)
                                : Colors.transparent,
                            borderRadius: BorderRadius.circular(8),
                            border: Border.all(
                              color: selected ? theme.colorScheme.primary : Colors.transparent,
                            ),
                          ),
                          child: Text(
                            tabLabels[idx],
                            style: theme.textTheme.bodyMedium?.copyWith(
                              fontSize: 12.5,
                              fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                            ),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                      ),
                    ),
                  );
                }),
              ),
            ),
          ),
          const SizedBox(width: 4),
          if (!Platform.isWindows)
            Visibility(
              visible: !_showPresetPanel,
              maintainSize: true,
              maintainAnimation: true,
              maintainState: true,
              child: IconButton(
                key: const ValueKey<String>('editor_double_exposure_camera_btn'),
                tooltip: l10n.doubleExposureAssistCamera,
                visualDensity: VisualDensity.compact,
                icon: const Icon(Icons.photo_camera_outlined, size: 19),
                onPressed: _previewImage != null ? _openDoubleExposureCamera : null,
              ),
            ),
          IconButton(
            key: const ValueKey<String>('editor_preset_toggle_btn'),
            tooltip: l10n.filmPresets,
            visualDensity: VisualDensity.compact,
            color: _showPresetPanel ? theme.colorScheme.primary : null,
            icon: const Icon(Icons.photo_filter_outlined, size: 19),
            onPressed: _togglePresetPanel,
          ),
          Visibility(
            visible: !_showPresetPanel,
            maintainSize: true,
            maintainAnimation: true,
            maintainState: true,
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                IconButton(
                  key: const ValueKey<String>('editor_export_btn'),
                  tooltip: l10n.exportBtn,
                  visualDensity: VisualDensity.compact,
                  icon: const Icon(Icons.ios_share_outlined, size: 19),
                  onPressed: () async {
                    if (widget.onExportRequested != null) {
                      _persistCurrentDocument();
                      widget.onExportRequested!(_history.document);
                    } else {
                      final item = PhotoLibraryItem(
                        id: (widget.photoId != null && widget.photoId!.isNotEmpty) ? widget.photoId! : 'active',
                        sourcePath: widget.photoPath,
                        displayName: widget.photoTitle,
                        importedAtMs: DateTime.now().millisecondsSinceEpoch,
                        document: _history.document,
                      );
                      final exported = await showDialog<bool>(
                        context: context,
                        builder: (_) => ExportDialog(
                          items: [item],
                          defaultColorSpace: _history.document.print.outputColorSpace,
                        ),
                      );
                      if (exported == true && mounted) {
                        _persistCurrentDocument();
                      }
                    }
                  },
                ),
                IconButton(
                  key: const ValueKey<String>('editor_finish_btn'),
                  tooltip: l10n.finishEditingTitle,
                  visualDensity: VisualDensity.compact,
                  icon: const Icon(Icons.radio_button_unchecked, size: 20),
                  onPressed: _handleFinishPressed,
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildVerticalMenuBar(AppLocalizations l10n, ThemeData theme) {
    final tabKeys = const [
      ValueKey<String>('editor_tab_input'),
      ValueKey<String>('editor_tab_layers'),
      ValueKey<String>('editor_tab_print'),
    ];
    final tabLabels = [l10n.tabInput, l10n.tabLayers, l10n.tabPrint];

    return Container(
      width: 48,
      padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 6),
      child: Column(
        children: [
          Expanded(
            child: Visibility(
              visible: !_showPresetPanel,
              maintainSize: true,
              maintainAnimation: true,
              maintainState: true,
              child: Column(
                children: List.generate(3, (idx) {
                  final selected = _selectedSection == idx;
                  return Expanded(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(vertical: 2),
                      child: InkWell(
                        key: tabKeys[idx],
                        borderRadius: BorderRadius.circular(8),
                        onTap: () {
                          setState(() => _selectedSection = idx);
                          if (idx == 1) {
                            _scheduleSliderVizUpdate(immediate: true);
                          }
                        },
                        child: Container(
                          width: double.infinity,
                          padding: const EdgeInsets.symmetric(vertical: 4, horizontal: 2),
                          alignment: Alignment.center,
                          decoration: BoxDecoration(
                            color: selected
                                ? theme.colorScheme.primary.withValues(alpha: 0.16)
                                : Colors.transparent,
                            borderRadius: BorderRadius.circular(8),
                            border: Border.all(
                              color: selected ? theme.colorScheme.primary : Colors.transparent,
                            ),
                          ),
                          child: _AdaptiveStripLabel(
                            text: tabLabels[idx],
                            style: theme.textTheme.bodyMedium?.copyWith(
                              fontSize: 12,
                              fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                            ),
                          ),
                        ),
                      ),
                    ),
                  );
                }),
              ),
            ),
          ),
          const SizedBox(height: 4),
          if (!Platform.isWindows)
            Visibility(
              visible: !_showPresetPanel,
              maintainSize: true,
              maintainAnimation: true,
              maintainState: true,
              child: IconButton(
                key: const ValueKey<String>('editor_double_exposure_camera_btn'),
                tooltip: l10n.doubleExposureAssistCamera,
                visualDensity: VisualDensity.compact,
                icon: const Icon(Icons.photo_camera_outlined, size: 19),
                onPressed: _previewImage != null ? _openDoubleExposureCamera : null,
              ),
            ),
          IconButton(
            key: const ValueKey<String>('editor_preset_toggle_btn'),
            tooltip: l10n.filmPresets,
            visualDensity: VisualDensity.compact,
            color: _showPresetPanel ? theme.colorScheme.primary : null,
            icon: const Icon(Icons.photo_filter_outlined, size: 19),
            onPressed: _togglePresetPanel,
          ),
          Visibility(
            visible: !_showPresetPanel,
            maintainSize: true,
            maintainAnimation: true,
            maintainState: true,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                IconButton(
                  key: const ValueKey<String>('editor_export_btn'),
                  tooltip: l10n.exportBtn,
                  visualDensity: VisualDensity.compact,
                  icon: const Icon(Icons.ios_share_outlined, size: 19),
                  onPressed: () async {
                    if (widget.onExportRequested != null) {
                      _persistCurrentDocument();
                      widget.onExportRequested!(_history.document);
                    } else {
                      final item = PhotoLibraryItem(
                        id: (widget.photoId != null && widget.photoId!.isNotEmpty) ? widget.photoId! : 'active',
                        sourcePath: widget.photoPath,
                        displayName: widget.photoTitle,
                        importedAtMs: DateTime.now().millisecondsSinceEpoch,
                        document: _history.document,
                      );
                      final exported = await showDialog<bool>(
                        context: context,
                        builder: (_) => ExportDialog(
                          items: [item],
                          defaultColorSpace: _history.document.print.outputColorSpace,
                        ),
                      );
                      if (exported == true && mounted) {
                        _persistCurrentDocument();
                      }
                    }
                  },
                ),
                IconButton(
                  key: const ValueKey<String>('editor_finish_btn'),
                  tooltip: l10n.finishEditingTitle,
                  visualDensity: VisualDensity.compact,
                  icon: const Icon(Icons.radio_button_unchecked, size: 20),
                  onPressed: _handleFinishPressed,
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildSectionWithPresetOverlay({
    required AppLocalizations l10n,
    required ThemeData theme,
    required Widget presetPanelWidget,
    required bool isPortrait,
    required bool twoColumnChromo,
  }) {
    final showPresetOverlay =
        _showPresetPanel || !_presetPanelAnimCtrl.isDismissed;
    final slideBegin =
        isPortrait ? const Offset(1.0, 0.0) : const Offset(0.0, -1.0);
    return ClipRect(
      child: Stack(
        fit: StackFit.expand,
        children: [
          IgnorePointer(
            ignoring: _showPresetPanel,
            child: _buildActiveSectionBody(
              l10n,
              theme,
              isPortrait: isPortrait,
              twoColumnChromo: twoColumnChromo,
            ),
          ),
          if (showPresetOverlay)
            Positioned.fill(
              child: SlideTransition(
                key: ValueKey<String>(
                  isPortrait
                      ? 'preset_panel_slide_portrait'
                      : 'preset_panel_slide_landscape',
                ),
                position: Tween<Offset>(
                  begin: slideBegin,
                  end: Offset.zero,
                ).animate(_presetPanelCurve),
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: theme.scaffoldBackgroundColor,
                    boxShadow: [
                      BoxShadow(
                        color: Colors.black.withValues(alpha: 0.28),
                        blurRadius: 12,
                        offset: isPortrait
                            ? const Offset(-2, 0)
                            : const Offset(0, 2),
                      ),
                    ],
                  ),
                  child: presetPanelWidget,
                ),
              ),
            ),
        ],
      ),
    );
  }

  Widget _buildActiveSectionBody(
    AppLocalizations l10n,
    ThemeData theme, {
    bool isPortrait = false,
    bool twoColumnChromo = false,
  }) {
    return IndexedStack(
      index: _selectedSection,
      children: [
        _buildInputSection(l10n, theme),
        _buildLayersSection(
          l10n,
          theme,
          isPortrait: isPortrait,
          twoColumnChromo: twoColumnChromo,
        ),
        _buildPrintSection(l10n, theme),
      ],
    );
  }

  Widget _buildInputSection(AppLocalizations l10n, ThemeData theme) {
    final doc = _history.document;
    final input = doc.input;
    return ListView(
      key: const PageStorageKey<String>('input_section_list'),
      controller: _inputScrollCtrl,
      padding: const EdgeInsets.all(14),
      children: [
        Row(
          children: [
            Expanded(
              child: Text(l10n.inputMeteringMode, style: theme.textTheme.bodySmall),
            ),
            SectionResetButton(
              key: const ValueKey<String>('section_reset_input_btn'),
              label: l10n.resetSectionRestore,
              confirmLabel: l10n.resetConfirmHint,
              resetToken: _selectedSection,
              iconOnly: true,
              onConfirmed: () {
                final info = _photoInfo;
                final resetBin = (info != null && info.ok && info.origWidth > 0 && info.origHeight > 0)
                    ? widget.defaultBinning.resolveForImageSize(info.origWidth, info.origHeight)
                    : (widget.defaultBinning == DefaultBinningPreference.auto12Mp
                        ? PixelBinningMode.original
                        : widget.defaultBinning.resolveForImageSize(0, 0));
                _history.commitSnapshot(
                  doc.copyWith(
                    input: InputParams.defaults(pixelBinning: resetBin)
                        .copyWith(lumaCurve: doc.input.lumaCurve),
                  ),
                );
              },
            ),
          ],
        ),
        const SizedBox(height: 6),
        SegmentedButton<InputMeteringMode>(
          segments: [
            ButtonSegment(
              value: InputMeteringMode.sceneAverage,
              label: Text(l10n.modeSceneAverage, style: const TextStyle(fontSize: 12)),
            ),
            ButtonSegment(
              value: InputMeteringMode.manual,
              label: Text(l10n.modeInputManual, style: const TextStyle(fontSize: 12)),
            ),
          ],
          selected: {input.autoExposureMode},
          onSelectionChanged: (sel) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(autoExposureMode: sel.first)),
          ),
        ),
        const SizedBox(height: 10),
        TactileRulerSlider(
          label: l10n.exposureEv,
          value: input.exposureEv,
          min: -8.0,
          max: 8.0,
          defaultValue: 0.0,
          suffix: ' EV',
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(input: input.copyWith(exposureEv: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(exposureEv: v)),
          ),
        ),
        Row(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: [
            CurvePreviewSquare(
              key: const ValueKey<String>('restore_composite_curve_preview'),
              curve: buildRestoreCompositeCurve(input.highlights, input.shadows),
              axisKind: CurveAxisKind.exposureToExposure,
              size: 46,
              onTap: null,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: TactileDualRulerSlider(
                key: const ValueKey<String>('restore_brights_darks_dual_slider'),
                label: '${l10n.shadows} / ${l10n.highlights}',
                value: input.shadows,
                topValue: input.highlights,
                min: -1.0,
                max: 1.0,
                defaultValue: 0.0,
                topMin: -1.0,
                topMax: 1.0,
                defaultTopValue: 0.0,
                showCenterMarker: true,
                onChanged: (pair) => _history.updatePreviewOnly(
                  doc.copyWith(
                    input: input.copyWith(
                      shadows: pair.value,
                      highlights: pair.topValue,
                    ),
                  ),
                ),
                onChangeEnd: (pair) => _history.commitSnapshot(
                  doc.copyWith(
                    input: input.copyWith(
                      shadows: pair.value,
                      highlights: pair.topValue,
                    ),
                  ),
                ),
              ),
            ),
          ],
        ),
        TactileRulerSlider(
          label: l10n.wbTemperature,
          value: input.temperature,
          min: -100.0,
          max: 100.0,
          defaultValue: 0.0,
          precision: 0,
          trackGradientColors: const [
            Color(0xFF4A90E2),
            Color(0xFF8E8E8E),
            Color(0xFFE6A23C),
          ],
          showCenterMarker: true,
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(input: input.copyWith(temperature: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(temperature: v)),
          ),
        ),
        TactileRulerSlider(
          label: l10n.wbTint,
          value: input.tint,
          min: -100.0,
          max: 100.0,
          defaultValue: 0.0,
          precision: 0,
          trackGradientColors: const [
            Color(0xFF3DB86E),
            Color(0xFF8E8E8E),
            Color(0xFFD94BA0),
          ],
          showCenterMarker: true,
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(input: input.copyWith(tint: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(tint: v)),
          ),
        ),
        const SizedBox(height: 8),
        Text(l10n.pixelBinningLabel, style: theme.textTheme.bodySmall),
        const SizedBox(height: 6),
        SegmentedButton<PixelBinningMode>(
          key: const ValueKey<String>('pixel_binning_segmented'),
          showSelectedIcon: false,
          style: ButtonStyle(
            padding: WidgetStateProperty.all(
              const EdgeInsets.symmetric(horizontal: 6, vertical: 8),
            ),
            visualDensity: VisualDensity.compact,
          ),
          segments: [
            ButtonSegment(
              value: PixelBinningMode.original,
              label: Text(l10n.pixelBinningOriginal, style: const TextStyle(fontSize: 11.5)),
            ),
            ButtonSegment(
              value: PixelBinningMode.bin2x2,
              label: Text(l10n.pixelBinning2x2, style: const TextStyle(fontSize: 11.5)),
            ),
            ButtonSegment(
              value: PixelBinningMode.bin3x3,
              label: Text(l10n.pixelBinning3x3, style: const TextStyle(fontSize: 11.5)),
            ),
            ButtonSegment(
              value: PixelBinningMode.bin4x4,
              label: Text(l10n.pixelBinning4x4, style: const TextStyle(fontSize: 11.5)),
            ),
          ],
          selected: {input.pixelBinning},
          onSelectionChanged: (sel) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(pixelBinning: sel.first)),
          ),
        ),
      ],
    );
  }

  int _layerInsertionIndex(List<LayerItem> layers) {
    if (_expandedLayerId == null) return layers.length;
    final expIdx = layers.indexWhere((l) => l.id == _expandedLayerId);
    return expIdx >= 0 ? expIdx + 1 : layers.length;
  }

  Widget _buildLayersSection(
    AppLocalizations l10n,
    ThemeData theme, {
    bool isPortrait = false,
    bool twoColumnChromo = false,
  }) {
    final doc = _history.document;
    void openEnergyCurve() {
      _openCurveEditor(
        _ActiveCurveSession(
          title: l10n.lumaCurve,
          axisKind: CurveAxisKind.exposureToExposure,
          initialCurve: doc.input.lumaCurve,
          defaultCurve: Curve1D.linearExposureIdentity(),
          dynamicRangeStops: doc.print.dynamicRangeStops,
          defaultDynamicRangeStops: 12.0,
          onApplyDynamicRangeStops: (d, stops) =>
              d.copyWith(print: d.print.copyWith(dynamicRangeStops: stops)),
          applyCurve: (d, c) => d.copyWith(input: d.input.copyWith(lumaCurve: c)),
        ),
      );
    }

    void resetImagingToWheel() {
      final defCfg = SpectralInitConfig.defaults();
      _exitStyleEyedropper();
      setState(() {
        _expandedLayerId = null;
        _imagingResetNonce += 1;
      });
      _history.commitSnapshot(
        doc.copyWith(
          input: doc.input.copyWith(lumaCurve: Curve1D.linearExposureIdentity()),
          print: doc.print.copyWith(dynamicRangeStops: 12.0),
          imagingInitialized: false,
          spectralInit: defCfg,
          layers: synthesizeLayersFromConfig(defCfg, collapsed: true),
        ),
      );
    }

    if (!doc.imagingInitialized) {
      final cfg = doc.effectiveSpectralInit;
      return SpectralWheelInitializer(
        config: cfg,
        resetToken: _selectedSection,
        imagingResetToken: _imagingResetNonce,
        isPortrait: isPortrait,
        twoColumnStyle: twoColumnChromo,
        baseProxy: _styleBaseProxy,
        activeStyleEyedropperCardId: _styleEyedropperCardId,
        onStartStyleEyedropper: _startStyleEyedropper,
        onLongPressStyleEyeStart: _startStyleLayerPreview,
        onLongPressStyleEyeEnd: _stopResidualLightPreview,
        inputLumaCurve: doc.input.lumaCurve,
        onOpenEnergyCurve: openEnergyCurve,
        onOpenSensitivityCurve: (kp, band) {
          final leftH = math.max(kp.wavelengthNm - band.leftNm, 5.0).toDouble();
          final rightH = math.max(band.rightNm - kp.wavelengthNm, 5.0).toDouble();
          final avgColor = averageWavelengthColorForCoverage(
            centerNm: kp.wavelengthNm,
            leftHalfNm: leftH,
            rightHalfNm: rightH,
            softness: 0.30,
          );
          _openCurveEditor(
            _ActiveCurveSession(
              title: '${l10n.sensitivityCurve} (${kp.wavelengthNm.round()} nm)',
              axisKind: CurveAxisKind.spectralSensitivity,
              initialCurve: kp.effectiveSensitivityCurve,
              defaultCurve: Curve1D.flatSensitivityIdentity(),
              spectrumCenterNm: kp.wavelengthNm,
              spectrumLeftHalfNm: leftH,
              spectrumRightHalfNm: rightH,
              spectrumSoftness: 0.30,
              accentColor: avgColor,
              applyCurve: (curDoc, curve) {
                final curCfg = curDoc.effectiveSpectralInit;
                final nextPts = curCfg.keypoints.map((p) {
                  if (p.id != kp.id) return p;
                  return isFlatSensitivityCurve(curve)
                      ? p.copyWith(clearSensitivityCurve: true)
                      : p.copyWith(sensitivityCurve: curve);
                }).toList();
                final nextCfg = curCfg.copyWith(keypoints: nextPts);
                return curDoc.copyWith(
                  imagingInitialized: false,
                  spectralInit: nextCfg,
                  layers: synthesizeLayersFromConfig(
                    nextCfg,
                    collapsed: true,
                    styleProxy: _styleBaseProxy,
                  ),
                );
              },
            ),
          );
        },
        onOpenStyleTextureCurve: (card) {
          final cardAccent = hueNormToColor(wavelengthToHueNorm(card.wavelengthNm));
          _openCurveEditor(
            _ActiveCurveSession(
              title: l10n.textureControl,
              axisKind: CurveAxisKind.textureActivation,
              initialCurve: card.textureControlCurve,
              defaultCurve: Curve1D.flatTextureActivation(),
              accentColor: cardAccent,
              applyCurve: (curDoc, curve) {
                final curCfg = curDoc.effectiveSpectralInit;
                final nextCards = curCfg.styleCards.map((c) {
                  if (c.id != card.id) return c;
                  return c.copyWith(
                    textureControlCurve: curve,
                    textureControlEnabled: true,
                  );
                }).toList();
                final nextCfg = curCfg.copyWith(styleCards: nextCards);
                return curDoc.copyWith(
                  imagingInitialized: false,
                  spectralInit: nextCfg,
                  layers: synthesizeLayersFromConfig(
                    nextCfg,
                    collapsed: true,
                    styleProxy: _styleBaseProxy,
                  ),
                );
              },
            ),
          );
        },
        onPreviewConfigChanged: (nextCfg) {
          _history.updatePreviewOnly(
            doc.copyWith(
              imagingInitialized: false,
              spectralInit: nextCfg,
              layers: synthesizeLayersFromConfig(
                nextCfg,
                collapsed: true,
                styleProxy: _styleBaseProxy,
              ),
            ),
          );
        },
        onCommitConfigChanged: (nextCfg) {
          _history.commitSnapshot(
            doc.copyWith(
              imagingInitialized: false,
              spectralInit: nextCfg,
              layers: synthesizeLayersFromConfig(
                nextCfg,
                collapsed: true,
                styleProxy: _styleBaseProxy,
              ),
            ),
          );
        },
        onGenerateLightplate: () {
          final generated = fitStyleCurvesToEditableControlPoints(
            synthesizeLayersFromConfig(
              cfg,
              collapsed: true,
              styleProxy: _styleBaseProxy,
            ),
          );
          setState(() => _expandedLayerId = null);
          _history.commitSnapshot(
            doc.copyWith(
              imagingInitialized: true,
              spectralInit: cfg,
              layers: generated,
            ),
          );
        },
        onResetImaging: resetImagingToWheel,
      );
    }

    void addChromogenicLayer() {
      final newLayer = LayerItem(
        id: 'ch_${DateTime.now().microsecondsSinceEpoch}',
        name: '${l10n.chromogenicLayer} ${doc.layers.length + 1}',
        chromogenic: ChromogenicLayer.defaults(),
      );
      final insertAt = _layerInsertionIndex(doc.layers);
      final nextLayers = List<LayerItem>.from(doc.layers)..insert(insertAt, newLayer);
      _expandedLayerId = newLayer.id;
      _history.commitSnapshot(doc.copyWith(layers: nextLayers));
    }

    void addFilterLayer() {
      final newLayer = LayerItem(
        id: 'fl_${DateTime.now().microsecondsSinceEpoch}',
        name: '${l10n.filterLayer} ${doc.layers.length + 1}',
        filter: FilterLayer.defaults(),
      );
      final insertAt = _layerInsertionIndex(doc.layers);
      final nextLayers = List<LayerItem>.from(doc.layers)..insert(insertAt, newLayer);
      _expandedLayerId = newLayer.id;
      _history.commitSnapshot(doc.copyWith(layers: nextLayers));
    }

    final layerList = LayerReorderList<LayerItem>(
      key: const PageStorageKey<String>('layers_section_list'),
      items: doc.layers,
      scrollController: _layersScrollCtrl,
      itemId: (l) => l.id,
      expandedItemId: _expandedLayerId,
      isDashedBorderBuilder: (layer) => layer.isFilter,
      glowEnabledBuilder: (layer) => layer.visible && layer.isChromogenic,
      borderColorBuilder: (layer) {
        final baseColor = layer.isChromogenic
            ? chromogenicOutputBorderColor(layer.chromogenic!, theme.dividerColor)
            : filterTransmittedBorderColor(layer.filter!.filterCurve);
        return layer.visible ? baseColor : baseColor.withValues(alpha: 0.38);
      },
      onDragStateChanged: (dragging) {
        if (_isDraggingLayers != dragging) {
          setState(() => _isDraggingLayers = dragging);
        }
      },
      headerBuilder: (headerCtx, layer, idx, dragHandle) =>
          _buildLayerHeader(headerCtx, layer, idx, l10n, dragHandle: dragHandle),
      bodyBuilder: (context, layer, idx) => _expandedLayerId == layer.id
          ? _buildExpandedLayerBody(
              layer,
              idx,
              l10n,
              theme,
              twoColumnChromo: twoColumnChromo,
            )
          : null,
      overlayHeaderBuilder: (headerCtx, layer) => _buildLayerHeader(
        headerCtx,
        layer,
        0,
        l10n,
        dragHandle: const Padding(
          padding: EdgeInsets.all(6),
          child: Icon(Icons.drag_handle, size: 19),
        ),
        isOverlay: true,
      ),
      onReorderCommit: (next) => _history.commitSnapshot(doc.copyWith(layers: next)),
    );

    if (isPortrait) {
      return Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            width: 44,
            decoration: BoxDecoration(
              border: Border(
                right: BorderSide(color: theme.dividerColor.withValues(alpha: 0.7)),
              ),
            ),
            padding: const EdgeInsets.fromLTRB(4, 10, 4, 10),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Expanded(
                  child: InkWell(
                    key: const ValueKey<String>('add_chromogenic_layer_btn'),
                    borderRadius: BorderRadius.circular(8),
                    onTap: addChromogenicLayer,
                    child: Container(
                      padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 6),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                        color: theme.colorScheme.primary.withValues(alpha: 0.08),
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(
                          color: theme.colorScheme.outlineVariant.withValues(alpha: 0.75),
                        ),
                      ),
                      child: _AdaptiveStripLabel(
                        text: l10n.addChromogenicLayer,
                        style: theme.textTheme.bodyMedium?.copyWith(
                          fontSize: 12.0,
                          fontWeight: FontWeight.w500,
                        ),
                      ),
                    ),
                  ),
                ),
                const SizedBox(height: 6),
                Expanded(
                  child: InkWell(
                    key: const ValueKey<String>('add_filter_layer_btn'),
                    borderRadius: BorderRadius.circular(8),
                    onTap: addFilterLayer,
                    child: Container(
                      padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 6),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                        color: theme.colorScheme.primary.withValues(alpha: 0.08),
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(
                          color: theme.colorScheme.outlineVariant.withValues(alpha: 0.75),
                        ),
                      ),
                      child: _AdaptiveStripLabel(
                        text: l10n.addFilterLayer,
                        style: theme.textTheme.bodyMedium?.copyWith(
                          fontSize: 12.0,
                          fontWeight: FontWeight.w500,
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(10, 6, 10, 6),
                  child: Row(
                    children: [
                      EnergyCurveIconButton(
                        key: const ValueKey<String>('energy_curve_icon_btn'),
                        curve: doc.input.lumaCurve,
                        tooltip: l10n.lumaCurve,
                        onPressed: openEnergyCurve,
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: SpectrumBar(
                          key: const ValueKey<String>('total_source_coverage_bar'),
                          axis: Axis.horizontal,
                          stackLayers: doc.layers,
                          height: 11,
                        ),
                      ),
                      const SizedBox(width: 10),
                      SectionResetButton(
                        key: const ValueKey<String>('section_reset_layers_btn'),
                        label: l10n.resetSectionImaging,
                        confirmLabel: l10n.resetConfirmHint,
                        resetToken: _selectedSection,
                        iconOnly: true,
                        onConfirmed: resetImagingToWheel,
                      ),
                    ],
                  ),
                ),
                Expanded(child: layerList),
              ],
            ),
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        // Unified top bar: Energy Curve (left) + centered SpectrumBar + Reset (right)
        Padding(
          padding: const EdgeInsets.fromLTRB(10, 6, 10, 6),
          child: Row(
            children: [
              EnergyCurveIconButton(
                key: const ValueKey<String>('energy_curve_icon_btn'),
                curve: doc.input.lumaCurve,
                tooltip: l10n.lumaCurve,
                onPressed: openEnergyCurve,
              ),
              const SizedBox(width: 10),
              Expanded(
                child: SpectrumBar(
                  key: const ValueKey<String>('total_source_coverage_bar'),
                  axis: Axis.horizontal,
                  stackLayers: doc.layers,
                  height: 11,
                ),
              ),
              const SizedBox(width: 10),
              SectionResetButton(
                key: const ValueKey<String>('section_reset_layers_btn'),
                label: l10n.resetSectionImaging,
                confirmLabel: l10n.resetConfirmHint,
                resetToken: _selectedSection,
                iconOnly: true,
                onConfirmed: resetImagingToWheel,
              ),
            ],
          ),
        ),
        Expanded(child: layerList),
        Container(
          decoration: BoxDecoration(
            border: Border(
              top: BorderSide(color: theme.dividerColor.withValues(alpha: 0.7)),
            ),
          ),
          padding: const EdgeInsets.fromLTRB(12, 6, 12, 8),
          child: Row(
            children: [
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 2),
                  child: InkWell(
                    key: const ValueKey<String>('add_chromogenic_layer_btn'),
                    borderRadius: BorderRadius.circular(8),
                    onTap: addChromogenicLayer,
                    child: Container(
                      padding: const EdgeInsets.symmetric(vertical: 6),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                        color: theme.colorScheme.primary.withValues(alpha: 0.08),
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(
                          color: theme.colorScheme.outlineVariant.withValues(alpha: 0.75),
                        ),
                      ),
                      child: Text(
                        l10n.addChromogenicLayer,
                        style: theme.textTheme.bodyMedium?.copyWith(
                          fontSize: 12.5,
                          fontWeight: FontWeight.w500,
                        ),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ),
                ),
              ),
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 2),
                  child: InkWell(
                    key: const ValueKey<String>('add_filter_layer_btn'),
                    borderRadius: BorderRadius.circular(8),
                    onTap: addFilterLayer,
                    child: Container(
                      padding: const EdgeInsets.symmetric(vertical: 6),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                        color: theme.colorScheme.primary.withValues(alpha: 0.08),
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(
                          color: theme.colorScheme.outlineVariant.withValues(alpha: 0.75),
                        ),
                      ),
                      child: Text(
                        l10n.addFilterLayer,
                        style: theme.textTheme.bodyMedium?.copyWith(
                          fontSize: 12.5,
                          fontWeight: FontWeight.w500,
                        ),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
      ],
    );
  }

  void _updateLayerAt(int idx, LayerItem updated, {required bool commit}) {
    final doc = _history.document;
    if (idx < 0 || idx >= doc.layers.length) return;
    final next = List<LayerItem>.from(doc.layers);
    next[idx] = updated;
    if (commit) {
      _history.commitSnapshot(doc.copyWith(layers: next));
    } else {
      _history.updatePreviewOnly(doc.copyWith(layers: next));
    }
  }

  void _startLayerRename(LayerItem layer) {
    setState(() {
      _renamingLayerId = layer.id;
      _renameCtrl.text = layer.name;
      _renameCtrl.selection = TextSelection(baseOffset: 0, extentOffset: layer.name.length);
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _renamingLayerId == layer.id) {
        _renameFocusNode.requestFocus();
      }
    });
  }

  void _commitLayerRenameById(String layerId) {
    final doc = _history.document;
    final idx = doc.layers.indexWhere((l) => l.id == layerId);
    final trimmed = _renameCtrl.text.trim();
    setState(() => _renamingLayerId = null);
    if (idx >= 0 && trimmed.isNotEmpty && trimmed != doc.layers[idx].name) {
      _updateLayerAt(idx, doc.layers[idx].copyWith(name: trimmed), commit: true);
    }
  }

  void _cancelLayerRename() {
    if (_renamingLayerId != null) {
      setState(() => _renamingLayerId = null);
    }
  }

  Widget _buildLayerHeader(
    BuildContext headerContext,
    LayerItem layer,
    int idx,
    AppLocalizations l10n, {
    required Widget dragHandle,
    bool isOverlay = false,
  }) {
    final theme = Theme.of(headerContext);
    final doc = _history.document;
    final isExpanded = !isOverlay && !_isDraggingLayers && _expandedLayerId == layer.id;
    final isRenaming = !isOverlay && _renamingLayerId == layer.id;
    final isDark = theme.brightness == Brightness.dark;

    void toggleExpand() {
      setState(() {
        _expandedLayerId = isExpanded ? null : layer.id;
      });
      _scheduleSliderVizUpdate(immediate: true);
    }

    final eyeHeight = layer.isFilter ? 24.0 : 48.0;
    final eyeIconSize = layer.isFilter ? 17.0 : 21.0;

    return Row(
      crossAxisAlignment: CrossAxisAlignment.center,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(6, 5, 4, 5),
          child: Tooltip(
            message: l10n.layerVisible,
            triggerMode: TooltipTriggerMode.manual,
            child: AppLongPressDetector(
              enabled: !isOverlay,
              onLongPressStart: (_) => _startResidualLightPreview(idx, layer, l10n),
              onLongPressEnd: _stopResidualLightPreview,
              onLongPressCancel: _stopResidualLightPreview,
              child: Material(
                key: ValueKey<String>('layer_vis_${layer.id}'),
                color: layer.visible
                    ? (isDark ? const Color(0xFF2E2E2E) : const Color(0xFFE5E5E5))
                    : (isDark ? const Color(0xFF1A1A1A) : const Color(0xFFD5D5D5)),
                borderRadius: BorderRadius.circular(8),
                child: InkWell(
                  borderRadius: BorderRadius.circular(8),
                  onTap: isOverlay
                      ? null
                      : () => _updateLayerAt(idx, layer.copyWith(visible: !layer.visible), commit: true),
                  child: Container(
                    width: 48,
                    height: eyeHeight,
                    alignment: Alignment.center,
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(8),
                      border: Border.all(
                        color: layer.visible
                            ? theme.colorScheme.primary.withValues(alpha: 0.45)
                            : theme.dividerColor.withValues(alpha: 0.55),
                      ),
                    ),
                    child: Icon(
                      layer.visible ? Icons.visibility_outlined : Icons.visibility_off_outlined,
                      size: eyeIconSize,
                      color: layer.visible
                          ? theme.colorScheme.primary
                          : theme.textTheme.bodySmall?.color?.withValues(alpha: 0.55),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
        Expanded(
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: (isOverlay || isRenaming) ? null : toggleExpand,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(2, 4, 4, 2),
                  child: Row(
                    children: [
                      AnimatedRotation(
                        turns: isExpanded ? 0.25 : 0.0,
                        duration: const Duration(milliseconds: 200),
                        curve: Curves.easeInOutCubic,
                        child: const Icon(Icons.chevron_right, size: 17),
                      ),
                      const SizedBox(width: 2),
                      Expanded(
                        child: isRenaming
                            ? CallbackShortcuts(
                                bindings: {
                                  const SingleActivator(LogicalKeyboardKey.escape):
                                      _cancelLayerRename,
                                },
                                child: TextField(
                                  key: ValueKey<String>('layer_rename_field_${layer.id}'),
                                  controller: _renameCtrl,
                                  focusNode: _renameFocusNode,
                                  autofocus: true,
                                  style: theme.textTheme.bodyMedium?.copyWith(fontSize: 12),
                                  decoration: InputDecoration(
                                    isDense: true,
                                    hintText: l10n.renameLayerHint,
                                    contentPadding: const EdgeInsets.symmetric(
                                      horizontal: 6,
                                      vertical: 5,
                                    ),
                                    border: OutlineInputBorder(
                                      borderRadius: BorderRadius.circular(6),
                                    ),
                                  ),
                                  onSubmitted: (_) => _commitLayerRenameById(layer.id),
                                ),
                              )
                            : Text(
                                layer.name,
                                style: theme.textTheme.bodyMedium?.copyWith(fontSize: 12),
                                overflow: TextOverflow.ellipsis,
                              ),
                      ),
                      if (!isOverlay)
                        if (isRenaming)
                          SizedBox(
                            width: 28,
                            height: 28,
                            child: IconButton(
                              padding: EdgeInsets.zero,
                              iconSize: 16,
                              icon: const Icon(Icons.check),
                              onPressed: () => _commitLayerRenameById(layer.id),
                            ),
                          )
                        else
                          SizedBox(
                            width: 28,
                            height: 28,
                            child: IconButton(
                              key: ValueKey<String>('layer_rename_${layer.id}'),
                              tooltip: l10n.layerRename,
                              padding: EdgeInsets.zero,
                              iconSize: 14,
                              icon: const Icon(Icons.edit_outlined),
                              onPressed: () => _startLayerRename(layer),
                            ),
                          ),
                      SizedBox(
                        width: 28,
                        height: 28,
                        child: IconButton(
                          tooltip: l10n.layerDuplicate,
                          padding: EdgeInsets.zero,
                          iconSize: 15,
                          icon: const Icon(Icons.copy_outlined),
                          onPressed: isOverlay
                              ? null
                              : () {
                                  final copyLayer = layer.copyWith(
                                    id: '${layer.id}_copy_${DateTime.now().microsecondsSinceEpoch}',
                                    name: '${layer.name} *',
                                  );
                                  final next = List<LayerItem>.from(doc.layers);
                                  next.insert(idx + 1, copyLayer);
                                  _expandedLayerId = copyLayer.id;
                                  _history.commitSnapshot(doc.copyWith(layers: next));
                                },
                        ),
                      ),
                      SizedBox(
                        width: 28,
                        height: 28,
                        child: IconButton(
                          tooltip: l10n.layerDelete,
                          padding: EdgeInsets.zero,
                          iconSize: 16,
                          icon: const Icon(Icons.delete_outline),
                          onPressed: isOverlay
                              ? null
                              : () {
                                  final next = List<LayerItem>.from(doc.layers)..removeAt(idx);
                                  if (_expandedLayerId == layer.id) {
                                    _expandedLayerId = null;
                                    _activeSliderViz = null;
                                    _sliderVizLayerId = null;
                                  }
                                  _history.commitSnapshot(doc.copyWith(layers: next));
                                },
                        ),
                      ),
                    ],
                  ),
                ),
                if (layer.isChromogenic)
                  Padding(
                    padding: const EdgeInsets.fromLTRB(2, 2, 4, 6),
                    child: Tooltip(
                      message: l10n.strayRangeHint,
                      child: SpectrumBar(
                        axis: Axis.horizontal,
                        sources: layer.chromogenic!.sources,
                        strayLightTolerance: layer.chromogenic!.strayLightTolerance,
                        layerAbsorption: layer.chromogenic!.absorption,
                        upperLayers: idx > 0 ? _history.document.layers.sublist(0, idx) : const [],
                        height: 9,
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
        Padding(
          padding: const EdgeInsets.only(right: 4),
          child: dragHandle,
        ),
      ],
    );
  }

  Widget _buildExpandedLayerBody(
    LayerItem layer,
    int idx,
    AppLocalizations l10n,
    ThemeData theme, {
    bool twoColumnChromo = false,
  }) {
    void updateLayer(LayerItem updated, {required bool commit}) =>
        _updateLayerAt(idx, updated, commit: commit);

    return Column(
      children: [
        Divider(height: 1, color: theme.dividerColor),
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
          child: layer.isChromogenic
              ? _buildChromogenicBody(
                  layer,
                  idx,
                  updateLayer,
                  l10n,
                  theme,
                  twoColumn: twoColumnChromo,
                )
              : _buildFilterBody(layer, idx, updateLayer, l10n),
        ),
      ],
    );
  }

  Widget _buildChromogenicBody(
    LayerItem layer,
    int layerIdx,
    void Function(LayerItem, {required bool commit}) updateLayer,
    AppLocalizations l10n,
    ThemeData theme, {
    bool twoColumn = false,
  }) {
    final ch = layer.chromogenic!;
    final viz = _sliderVizLayerId == layer.id ? _activeSliderViz : null;

    final leftWidgets = <Widget>[
      Row(
        children: [
          Expanded(
            child: Text(
              l10n.sourceWavelengths,
              style: theme.textTheme.bodySmall?.copyWith(fontWeight: FontWeight.w600),
            ),
          ),
          IconButton(
            key: ValueKey<String>('add_wavelength_btn_${layer.id}'),
            tooltip: l10n.addWavelength,
            visualDensity: VisualDensity.compact,
            constraints: const BoxConstraints.tightFor(width: 32, height: 32),
            padding: EdgeInsets.zero,
            icon: const Icon(Icons.add, size: 20),
            onPressed: () {
              final nextSources = List<WavelengthSource>.from(ch.sources)
                ..add(const WavelengthSource(wavelengthNm: 545, toleranceNm: 80, softness: 0.5));
              updateLayer(layer.copyWith(chromogenic: ch.copyWith(sources: nextSources)), commit: true);
            },
          ),
        ],
      ),
      const SizedBox(height: 6),
      ...List.generate(ch.sources.length, (sIdx) {
        final src = ch.sources[sIdx];
        void updateSource(WavelengthSource nextSrc, {required bool commit}) {
          final list = List<WavelengthSource>.from(ch.sources);
          list[sIdx] = nextSrc;
          updateLayer(layer.copyWith(chromogenic: ch.copyWith(sources: list)), commit: commit);
        }

        return Container(
          margin: const EdgeInsets.only(bottom: 6),
          padding: const EdgeInsets.all(8),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: theme.dividerColor.withValues(alpha: 0.7)),
          ),
          child: Column(
            children: [
              Row(
                children: [
                  Container(
                    width: 12,
                    height: 12,
                    decoration: BoxDecoration(
                      color: wavelengthToColor(src.wavelengthNm),
                      shape: BoxShape.circle,
                    ),
                  ),
                  const SizedBox(width: 6),
                  Expanded(
                    child: Text(
                      '#${sIdx + 1} (${src.wavelengthNm.round()} nm)',
                      style: theme.textTheme.bodySmall,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  IconButton(
                    key: ValueKey<String>('source_eyedropper_${layer.id}_$sIdx'),
                    tooltip: l10n.eyedropper,
                    visualDensity: VisualDensity.compact,
                    constraints: const BoxConstraints.tightFor(width: 36, height: 36),
                    padding: EdgeInsets.zero,
                    icon: Icon(
                      Icons.colorize,
                      size: 22,
                      color: (_eyedropperTarget?.layerIndex == layerIdx &&
                              _eyedropperTarget?.sourceIndex == sIdx)
                          ? Colors.white
                          : null,
                    ),
                    onPressed: () => _startEyedropper(layerIdx, sIdx),
                  ),
                  if (ch.sources.length > 1)
                    IconButton(
                      visualDensity: VisualDensity.compact,
                      icon: const Icon(Icons.close, size: 16),
                      onPressed: () {
                        final list = List<WavelengthSource>.from(ch.sources)..removeAt(sIdx);
                        // Per user spec: deleting the first W resets Curve B to new W[0]'s hue;
                        // deleting non-first W or editing W does NOT reset Curve B.
                        final nextCurveB = sIdx == 0 && list.isNotEmpty
                            ? Curve1D.flatHueExposure(wavelengthToHueNorm(list.first.wavelengthNm))
                            : ch.resolvedCurveB;
                        updateLayer(
                          layer.copyWith(
                            chromogenic: ch.copyWith(
                              sources: list,
                              curveB: nextCurveB,
                              curveBVersion: kCurveBVersionAbsoluteHue,
                            ),
                          ),
                          commit: true,
                        );
                      },
                    ),
                ],
              ),
              Row(
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  Builder(
                    builder: (_) {
                      final avgColor = averageWavelengthColorForCoverage(
                        centerNm: src.wavelengthNm,
                        leftHalfNm: src.effectiveLeftHalfNm,
                        rightHalfNm: src.effectiveRightHalfNm,
                        softness: src.softness,
                      );
                      return SensitivityCurveIconButton(
                        key: ValueKey('layer_${layer.id}_src_${sIdx}_sens_curve'),
                        curve: src.effectiveSensitivityCurve,
                        curveColor: avgColor,
                        tooltip: l10n.sensitivityCurve,
                        size: 32.0,
                        onPressed: () {
                          final capturedLayerId = layer.id;
                          final capturedSourceIdx = sIdx;
                          _openCurveEditor(
                            _ActiveCurveSession(
                              title: '${l10n.sensitivityCurve} (${src.wavelengthNm.round()} nm)',
                              axisKind: CurveAxisKind.spectralSensitivity,
                              initialCurve: src.effectiveSensitivityCurve,
                              defaultCurve: Curve1D.flatSensitivityIdentity(),
                              spectrumCenterNm: src.wavelengthNm,
                              spectrumLeftHalfNm: src.effectiveLeftHalfNm,
                              spectrumRightHalfNm: src.effectiveRightHalfNm,
                              spectrumSoftness: src.softness,
                              accentColor: avgColor,
                              applyCurve: (curDoc, curve) {
                                final lIdx = curDoc.layers.indexWhere((l) => l.id == capturedLayerId);
                                if (lIdx < 0) return curDoc;
                                final curLayer = curDoc.layers[lIdx];
                                final curCh = curLayer.chromogenic;
                                if (curCh == null || capturedSourceIdx >= curCh.sources.length) {
                                  return curDoc;
                                }
                                final nextSources = List<WavelengthSource>.from(curCh.sources);
                                final oldSrc = nextSources[capturedSourceIdx];
                                nextSources[capturedSourceIdx] = isFlatSensitivityCurve(curve)
                                    ? oldSrc.copyWith(clearSensitivityCurve: true)
                                    : oldSrc.copyWith(sensitivityCurve: curve);
                                final nextLayers = List<LayerItem>.from(curDoc.layers);
                                nextLayers[lIdx] = curLayer.copyWith(
                                  chromogenic: curCh.copyWith(sources: nextSources),
                                );
                                return curDoc.copyWith(layers: nextLayers);
                              },
                            ),
                          );
                        },
                      );
                    },
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: TactileRangeRulerSlider(
                      label: l10n.wavelengthNm,
                      value: src.wavelengthNm.clamp(380.0, 780.0).toDouble(),
                      leftTolerance: src.effectiveLeftHalfNm.clamp(5.0, 400.0).toDouble(),
                      rightTolerance: src.effectiveRightHalfNm.clamp(5.0, 400.0).toDouble(),
                      softness: src.softness.clamp(0.0, 1.0).toDouble(),
                      asymmetric: src.isAsymmetric,
                      min: 380.0,
                      max: 780.0,
                      defaultValue: 545.0,
                      defaultTolerance: 45.0,
                      defaultSoftness: 0.5,
                      minTolerance: 5.0,
                      precision: 0,
                      suffix: ' nm',
                      trackGradientColors: visibleSpectrumGradientStops,
                      onChanged: (r) => updateSource(
                        r.asymmetric
                            ? src.copyWith(
                                wavelengthNm: r.value,
                                toleranceNm: r.leftTolerance + r.rightTolerance,
                                toleranceLeftNm: r.leftTolerance,
                                toleranceRightNm: r.rightTolerance,
                                softness: r.softness,
                              )
                            : src.copyWith(
                                wavelengthNm: r.value,
                                toleranceNm: r.leftTolerance * 2.0,
                                softness: r.softness,
                                clearAsymmetric: true,
                              ),
                        commit: false,
                      ),
                      onChangeEnd: (r) => updateSource(
                        r.asymmetric
                            ? src.copyWith(
                                wavelengthNm: r.value,
                                toleranceNm: r.leftTolerance + r.rightTolerance,
                                toleranceLeftNm: r.leftTolerance,
                                toleranceRightNm: r.rightTolerance,
                                softness: r.softness,
                              )
                            : src.copyWith(
                                wavelengthNm: r.value,
                                toleranceNm: r.leftTolerance * 2.0,
                                softness: r.softness,
                                clearAsymmetric: true,
                              ),
                        commit: true,
                      ),
                    ),
                  ),
                ],
              ),
            ],
          ),
        );
      }),
      Container(
        key: ValueKey<String>('absorption_stray_box_${layer.id}'),
        margin: EdgeInsets.symmetric(vertical: twoColumn ? 0 : 6),
        padding: const EdgeInsets.all(8),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: theme.dividerColor.withValues(alpha: 0.7)),
        ),
        child: Column(
          children: [
            TactileRulerSlider(
              label: l10n.absorption,
              value: ch.absorption,
              min: 0,
              max: 1,
              defaultValue: 0.45,
              trackGradientColors: viz?.absorption,
              onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(absorption: v)), commit: false),
              onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(absorption: v)), commit: true),
            ),
            TactileRulerSlider(
              label: l10n.strayLightTolerance,
              value: ch.strayLightTolerance,
              min: 0,
              max: 1,
              defaultValue: 0.0,
              precision: 3,
              logarithmicScale: true,
              logStrength: 2.45,
              trackGradientColors: viz?.strayTolerance,
              onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightTolerance: v)), commit: false),
              onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightTolerance: v)), commit: true),
            ),
            TactileRulerSlider(
              label: l10n.strayLightPermeability,
              value: ch.strayLightPermeability,
              min: 0,
              max: 1,
              defaultValue: 1.0,
              trackGradientColors: viz?.strayPermeability,
              onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightPermeability: v)), commit: false),
              onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightPermeability: v)), commit: true),
            ),
          ],
        ),
      ),
      // Merged Curves A & B preview card: A/B switches on left, wide dual-curve plot on right
      DualCurvePreviewCard(
        toggleAKey: ValueKey<String>('curve_a_toggle_${layer.id}'),
        toggleBKey: ValueKey<String>('curve_b_toggle_${layer.id}'),
        curveA: ch.effectiveCurveA,
        curveB: ch.effectiveCurveB,
        curveAEnabled: ch.curveAEnabled,
        curveBEnabled: ch.curveBEnabled,
        onToggleCurveA: () => updateLayer(
          layer.copyWith(chromogenic: ch.copyWith(curveAEnabled: !ch.curveAEnabled)),
          commit: true,
        ),
        onToggleCurveB: () => updateLayer(
          layer.copyWith(chromogenic: ch.copyWith(curveBEnabled: !ch.curveBEnabled)),
          commit: true,
        ),
        onOpenEditor: () => _openCurveEditor(
          _ActiveCurveSession(
            title: '${layer.name} · ${l10n.curveAShort} / ${l10n.curveBShort}',
            axisKind: CurveAxisKind.exposureToVisibleColor,
            isDualABMode: true,
            dualLayerId: layer.id,
            initialCurveA: ch.curveA,
            defaultCurveA: Curve1D.linearExposureIdentity(),
            initialCurve: ch.resolvedCurveB,
            defaultCurve: Curve1D.flatHueExposure(ch.primaryHueNorm),
            outputSoftness: ch.outputSoftness,
            defaultOutputSoftness: 0.04,
            onApplyOutputSoftness: (d, softness) {
              final list = List<LayerItem>.from(d.layers);
              final cur = list[layerIdx];
              list[layerIdx] = cur.copyWith(
                chromogenic: cur.chromogenic!.copyWith(
                  outputSoftness: softness,
                ),
              );
              return d.copyWith(layers: list);
            },
            applyCurve: (d, c) {
              final list = List<LayerItem>.from(d.layers);
              final cur = list[layerIdx];
              list[layerIdx] = cur.copyWith(
                chromogenic: cur.chromogenic!.copyWith(
                  curveB: c,
                  curveBVersion: kCurveBVersionAbsoluteHue,
                ),
              );
              return d.copyWith(layers: list);
            },
            applyDualCurves: (d, curveA, curveB) {
              final list = List<LayerItem>.from(d.layers);
              final cur = list[layerIdx];
              list[layerIdx] = cur.copyWith(
                chromogenic: cur.chromogenic!.copyWith(
                  curveA: curveA,
                  curveB: curveB,
                  curveBVersion: kCurveBVersionAbsoluteHue,
                ),
              );
              return d.copyWith(layers: list);
            },
          ),
        ),
      ),
    ];

    final rightWidgets = <Widget>[
      Container(
        key: ValueKey<String>('inhibition_vdir_box_${layer.id}'),
        margin: EdgeInsets.only(top: twoColumn ? 0 : 6, bottom: 6),
        padding: const EdgeInsets.all(8),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: theme.dividerColor.withValues(alpha: 0.7)),
        ),
        child: Column(
          children: [
            TactileRulerSlider(
              label: l10n.inhibitionTolerance,
              value: ch.inhibitionTolerance,
              min: 0,
              max: 1,
              defaultValue: 0.5,
              trackGradientColors: viz?.inhibitionTolerance,
              onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(inhibitionTolerance: v)), commit: false),
              onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(inhibitionTolerance: v)), commit: true),
            ),
            TextureActivationCurveCard(
              label: l10n.textureActivation,
              curve: ch.textureActivationCurve,
              enabled: ch.textureActivationEnabled,
              yGradientColors: viz?.textureActivationY,
              fallbackAccent: hueNormToColor(ch.primaryHueNorm),
              toggleKey: ValueKey<String>('texture_activation_toggle_${layer.id}'),
              previewKey: ValueKey<String>('texture_activation_preview_${layer.id}'),
              onToggleEnabled: () => updateLayer(
                layer.copyWith(
                  chromogenic: ch.copyWith(
                    textureActivationEnabled: !ch.textureActivationEnabled,
                  ),
                ),
                commit: true,
              ),
              onOpenEditor: () => _openCurveEditor(
                _ActiveCurveSession(
                  title: l10n.textureActivation,
                  axisKind: CurveAxisKind.textureActivation,
                  initialCurve: ch.textureActivationCurve,
                  defaultCurve: Curve1D.flatTextureActivation(),
                  accentColor: hueNormToColor(ch.primaryHueNorm),
                  textureVizLayerId: layer.id,
                  textureYGradientColors: viz?.textureActivationY,
                  applyCurve: (curDoc, curve) {
                    final idx = curDoc.layers.indexWhere((l) => l.id == layer.id);
                    if (idx < 0) return curDoc;
                    final curL = curDoc.layers[idx];
                    final curCh = curL.chromogenic;
                    if (curCh == null) return curDoc;
                    final nextLayers = List<LayerItem>.from(curDoc.layers);
                    nextLayers[idx] = curL.copyWith(
                      chromogenic: curCh.copyWith(
                        textureActivationCurve: curve,
                        textureActivationEnabled: true,
                      ),
                    );
                    return curDoc.copyWith(layers: nextLayers);
                  },
                ),
              ),
            ),
            TactileRulerSlider(
              label: l10n.inhibitionSelf,
              value: ch.inhibitionSelf,
              min: 0,
              max: 1,
              defaultValue: 0.0,
              trackGradientColors: viz?.inhibitionSelf,
              onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(inhibitionSelf: v)), commit: false),
              onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(inhibitionSelf: v)), commit: true),
            ),
            const SizedBox(height: 4),
            Stack(
              children: [
                Padding(
                  padding: const EdgeInsets.only(left: 42),
                  child: ch.vDirEnabled
                      ? Column(
                          children: [
                            TactileRulerSlider(
                              label: l10n.vDirStrength,
                              value: ch.vDirStrength,
                              min: 0,
                              max: 1,
                              defaultValue: kDefaultVDirStrength,
                              trackGradientColors: viz?.vDirStrength,
                              onChanged: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(vDirStrength: v)),
                                commit: false,
                              ),
                              onChangeEnd: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(vDirStrength: v)),
                                commit: true,
                              ),
                            ),
                            TactileRulerSlider(
                              label: l10n.vDirTolerance,
                              value: ch.vDirTolerance,
                              min: 0,
                              max: 1,
                              defaultValue: kDefaultVDirTolerance,
                              trackGradientColors: viz?.vDirTolerance,
                              onChanged: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(vDirTolerance: v)),
                                commit: false,
                              ),
                              onChangeEnd: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(vDirTolerance: v)),
                                commit: true,
                              ),
                            ),
                          ],
                        )
                      : Column(
                          children: [
                            TactileRulerSlider(
                              label: l10n.inhibitionAdjacent,
                              value: ch.inhibitionAdjacent,
                              min: 0,
                              max: 1,
                              defaultValue: 0.12,
                              trackGradientColors: viz?.inhibitionAdjacent,
                              onChanged: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(inhibitionAdjacent: v)),
                                commit: false,
                              ),
                              onChangeEnd: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(inhibitionAdjacent: v)),
                                commit: true,
                              ),
                            ),
                            TactileRulerSlider(
                              label: l10n.inhibitionCross,
                              value: ch.inhibitionCross,
                              min: 0,
                              max: 1,
                              defaultValue: 0.12,
                              trackGradientColors: viz?.inhibitionCross,
                              onChanged: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(inhibitionCross: v)),
                                commit: false,
                              ),
                              onChangeEnd: (v) => updateLayer(
                                layer.copyWith(chromogenic: ch.copyWith(inhibitionCross: v)),
                                commit: true,
                              ),
                            ),
                          ],
                        ),
                ),
                Positioned(
                  left: 0,
                  top: 2,
                  bottom: 2,
                  width: 34,
                  child: _buildVDirVerticalToggle(
                    key: ValueKey<String>('v_dir_toggle_${layer.id}'),
                    enabled: ch.vDirEnabled,
                    theme: theme,
                    onTap: () {
                      if (ch.vDirEnabled) {
                        final (adj, cross) = resolveChromogenicInhibitions(
                          _history.document.layers,
                          layerIdx,
                        );
                        updateLayer(
                          layer.copyWith(
                            chromogenic: ch.copyWith(
                              vDirEnabled: false,
                              inhibitionAdjacent: adj,
                              inhibitionCross: cross,
                            ),
                          ),
                          commit: true,
                        );
                      } else {
                        updateLayer(
                          layer.copyWith(
                            chromogenic: ch.copyWith(
                              vDirEnabled: true,
                              vDirStrength: kDefaultVDirStrength,
                              vDirTolerance: kDefaultVDirTolerance,
                            ),
                          ),
                          commit: true,
                        );
                      }
                    },
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
      TactileRulerSlider(
        label: l10n.gain,
        value: ch.gain,
        min: 0,
        max: 4,
        defaultValue: 1.0,
        trackGradientColors: viz?.gain,
        onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(gain: v)), commit: false),
        onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(gain: v)), commit: true),
      ),
    ];

    if (twoColumn) {
      return Row(
        key: ValueKey<String>('chromo_two_col_${layer.id}'),
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: leftWidgets,
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: rightWidgets,
            ),
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [...leftWidgets, ...rightWidgets],
    );
  }

  Widget _buildVDirVerticalToggle({
    required Key key,
    required bool enabled,
    required ThemeData theme,
    required VoidCallback onTap,
    String label = 'V-DIR',
  }) {
    final isDark = theme.brightness == Brightness.dark;
    const green = CurvePreviewButton.fluorescentGreen;
    return InkWell(
      key: key,
      borderRadius: BorderRadius.circular(8),
      onTap: onTap,
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          if (enabled)
            Positioned(
              left: -8,
              top: -8,
              right: -8,
              bottom: -8,
              child: GlowPillAsset(color: green.withValues(alpha: 0.55)),
            ),
          AnimatedContainer(
            duration: const Duration(milliseconds: 160),
            width: 34,
            padding: const EdgeInsets.symmetric(vertical: 8),
            decoration: BoxDecoration(
              color: enabled
                  ? green.withValues(alpha: 0.16)
                  : (isDark ? const Color(0xFF262626) : const Color(0xFFE6E6E6)),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: enabled ? green : theme.dividerColor,
                width: enabled ? 1.3 : 1.0,
              ),
            ),
            child: Column(
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                enabled
                    ? const GlowDotAsset.green(coreSize: 6.0, glowSize: 18.0)
                    : Container(
                        width: 6,
                        height: 6,
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: (theme.textTheme.bodySmall?.color ?? Colors.grey)
                              .withValues(alpha: 0.5),
                        ),
                      ),
            const SizedBox(height: 6),
            RotatedBox(
              quarterTurns: 3,
              child: Text(
                label,
                style: theme.textTheme.bodyMedium?.copyWith(
                  fontSize: 12,
                  fontWeight: FontWeight.w700,
                  letterSpacing: 0.5,
                  color: enabled
                      ? green
                      : (theme.textTheme.bodySmall?.color ?? Colors.grey),
                ),
              ),
            ),
          ],
        ),
      ),
        ],
      ),
    );
  }

  Widget _buildFilterBody(
    LayerItem layer,
    int layerIdx,
    void Function(LayerItem, {required bool commit}) updateLayer,
    AppLocalizations l10n,
  ) {
    final fl = layer.filter!;
    final viz = _sliderVizLayerId == layer.id ? _activeSliderViz : null;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        CurvePreviewButton(
          label: l10n.filterCurve,
          curve: fl.filterCurve,
          axisKind: CurveAxisKind.wavelengthAbsorb,
          onPressed: () => _openCurveEditor(
            _ActiveCurveSession(
              title: '${layer.name} · ${l10n.filterCurve}',
              axisKind: CurveAxisKind.wavelengthAbsorb,
              initialCurve: fl.filterCurve,
              defaultCurve: Curve1D.flatZeroWavelength(),
              applyCurve: (d, c) {
                final list = List<LayerItem>.from(d.layers);
                final cur = list[layerIdx];
                list[layerIdx] = cur.copyWith(filter: cur.filter!.copyWith(filterCurve: c));
                return d.copyWith(layers: list);
              },
            ),
          ),
        ),
        TactileDualRulerSlider(
          label: l10n.scattering,
          value: fl.scattering,
          topValue: fl.scatteringThreshold,
          min: 0.0,
          max: 1.0,
          defaultValue: 0.0,
          topMin: 0.0,
          topMax: 1.0,
          defaultTopValue: 0.50,
          precision: 2,
          onChanged: (r) => updateLayer(
            layer.copyWith(
              filter: fl.copyWith(
                scattering: r.value,
                scatteringThreshold: r.topValue,
              ),
            ),
            commit: false,
          ),
          onChangeEnd: (r) => updateLayer(
            layer.copyWith(
              filter: fl.copyWith(
                scattering: r.value,
                scatteringThreshold: r.topValue,
              ),
            ),
            commit: true,
          ),
        ),
        TactileRulerSlider(
          label: l10n.reflection,
          value: fl.reflection,
          min: 0,
          max: 1,
          defaultValue: 0.0,
          trackGradientColors: viz?.reflection,
          onChanged: (v) => updateLayer(layer.copyWith(filter: fl.copyWith(reflection: v)), commit: false),
          onChangeEnd: (v) => updateLayer(layer.copyWith(filter: fl.copyWith(reflection: v)), commit: true),
        ),
      ],
    );
  }

  Widget _buildPrintSection(AppLocalizations l10n, ThemeData theme) {
    final doc = _history.document;
    final p = doc.print;
    final hasDistortion = _photoInfo?.hasDistortion ?? false;
    final rotDegTotal = ((p.quarterTurns % 4) * 90 + p.rotationDeg);

    return ListView(
      key: const PageStorageKey<String>('print_section_list'),
      controller: _printScrollCtrl,
      padding: const EdgeInsets.all(14),
      children: [
        Row(
          children: [
            Expanded(
              child: Text(l10n.autoExposureMode, style: theme.textTheme.bodySmall),
            ),
            SectionResetButton(
              key: const ValueKey<String>('section_reset_print_btn'),
              label: l10n.resetSectionProjection,
              confirmLabel: l10n.resetConfirmHint,
              resetToken: _selectedSection,
              iconOnly: true,
              onConfirmed: () => _history.commitSnapshot(
                doc.copyWith(
                  print: const PrintParams().copyWith(
                    dynamicRangeStops: p.dynamicRangeStops,
                  ),
                ),
              ),
            ),
          ],
        ),
        const SizedBox(height: 6),
        SegmentedButton<AutoExposureMode>(
          style: ButtonStyle(
            padding: WidgetStateProperty.all(
              const EdgeInsets.symmetric(horizontal: 6, vertical: 8),
            ),
            visualDensity: VisualDensity.compact,
          ),
          segments: [
            ButtonSegment(
              value: AutoExposureMode.followRestore,
              label: Text(
                l10n.modeFollowRestore,
                style: const TextStyle(fontSize: 11.5),
                overflow: TextOverflow.ellipsis,
                maxLines: 1,
              ),
            ),
            ButtonSegment(
              value: AutoExposureMode.sceneAverage,
              label: Text(
                l10n.modeLockOriginal,
                style: const TextStyle(fontSize: 11.5),
                overflow: TextOverflow.ellipsis,
                maxLines: 1,
              ),
            ),
          ],
          selected: {p.autoExposureMode},
          onSelectionChanged: (sel) => _history.commitSnapshot(
            doc.copyWith(print: p.copyWith(autoExposureMode: sel.first)),
          ),
        ),
        const SizedBox(height: 10),
        TactileRulerSlider(
          label: l10n.printExposureEv,
          value: p.exposureEv,
          min: -5.0,
          max: 5.0,
          defaultValue: 0.0,
          suffix: ' EV',
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(print: p.copyWith(exposureEv: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(print: p.copyWith(exposureEv: v)),
          ),
        ),
        Padding(
          padding: const EdgeInsets.symmetric(vertical: 6),
          child: Row(
            children: [
              Expanded(
                child: OutlinedButton(
                  key: const ValueKey<String>('crop_btn'),
                  onPressed: _enterCropMode,
                  style: OutlinedButton.styleFrom(
                    minimumSize: const Size(0, 38),
                    padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
                    side: BorderSide(
                      color: p.hasCropOrRotation ? theme.colorScheme.primary : theme.dividerColor,
                    ),
                    shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                  ),
                  child: Row(
                    children: [
                      const Icon(Icons.crop_rotate, size: 17),
                      const SizedBox(width: 6),
                      Text(
                        l10n.cropAndSensor,
                        style: theme.textTheme.bodyMedium?.copyWith(fontSize: 13),
                      ),
                      const Spacer(),
                      Text(
                        '${(p.cropWidth * 100).round()}% · ${rotDegTotal.toStringAsFixed(0)}°',
                        style: theme.textTheme.bodySmall?.copyWith(fontSize: 11),
                      ),
                    ],
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Tooltip(
                message: l10n.rotateLeft90,
                child: OutlinedButton(
                  key: const ValueKey<String>('rotate_left_btn'),
                  onPressed: () => _history.commitSnapshot(
                    doc.copyWith(print: p.rotateQuarterTurns(-1)),
                  ),
                  style: OutlinedButton.styleFrom(
                    minimumSize: const Size(38, 38),
                    padding: EdgeInsets.zero,
                    shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                  ),
                  child: const Icon(Icons.rotate_left, size: 18),
                ),
              ),
              const SizedBox(width: 6),
              Tooltip(
                message: l10n.rotateRight90,
                child: OutlinedButton(
                  key: const ValueKey<String>('rotate_right_btn'),
                  onPressed: () => _history.commitSnapshot(
                    doc.copyWith(print: p.rotateQuarterTurns(1)),
                  ),
                  style: OutlinedButton.styleFrom(
                    minimumSize: const Size(38, 38),
                    padding: EdgeInsets.zero,
                    shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                  ),
                  child: const Icon(Icons.rotate_right, size: 18),
                ),
              ),
            ],
          ),
        ),
        TactileRulerSlider(
          key: const ValueKey<String>('distortion_strength_slider'),
          label: l10n.distortionStrength,
          value: p.distortionStrength,
          min: 0.0,
          max: 1.0,
          defaultValue: 1.0,
          enabled: hasDistortion,
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(print: p.copyWith(distortionStrength: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(print: p.copyWith(distortionStrength: v)),
          ),
        ),
        Padding(
          padding: const EdgeInsets.only(bottom: 10),
          child: Text(
            hasDistortion
                ? '${l10n.distortionDetected}: ${_photoInfo?.distortionSource ?? ""}'
                : l10n.distortionNone,
            style: theme.textTheme.bodySmall?.copyWith(fontSize: 11),
          ),
        ),
        Text(l10n.outputColorSpace, style: theme.textTheme.bodySmall),
        const SizedBox(height: 6),
        SegmentedButton<OutputColorSpace>(
          segments: const [
            ButtonSegment(value: OutputColorSpace.sRgb, label: Text('sRGB')),
            ButtonSegment(value: OutputColorSpace.displayP3, label: Text('P3')),
            ButtonSegment(value: OutputColorSpace.rec2020, label: Text('Rec.2020')),
          ],
          selected: {p.outputColorSpace},
          onSelectionChanged: (sel) => _history.commitSnapshot(
            doc.copyWith(print: p.copyWith(outputColorSpace: sel.first)),
          ),
        ),
      ],
    );
  }
}

/// Renders Chinese/CJK labels upright one character per line along portrait vertical strips,
/// while keeping English/Latin words rotated cleanly in one line without breaking characters.
class _AdaptiveStripLabel extends StatelessWidget {
  const _AdaptiveStripLabel({
    required this.text,
    this.style,
  });

  final String text;
  final TextStyle? style;

  static final RegExp _cjkRe = RegExp(r'[\u4e00-\u9fff]');

  @override
  Widget build(BuildContext context) {
    final trimmed = text.trim();
    if (_cjkRe.hasMatch(trimmed)) {
      final compact = trimmed.replaceAll(RegExp(r'\s+'), '');
      final stacked = compact.split('').join('\n');
      return FittedBox(
        fit: BoxFit.scaleDown,
        child: Text(
          stacked,
          textAlign: TextAlign.center,
          style: (style ?? const TextStyle()).copyWith(height: 1.08),
        ),
      );
    }
    return RotatedBox(
      quarterTurns: 1,
      child: FittedBox(
        fit: BoxFit.scaleDown,
        child: Text(
          trimmed,
          maxLines: 1,
          softWrap: false,
          textAlign: TextAlign.center,
          style: style,
        ),
      ),
    );
  }
}

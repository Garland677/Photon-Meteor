import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/curve_math.dart';
import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../services/app_settings_store.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/storage_service.dart';
import '../widgets/brushed_metal_surface.dart';
import '../widgets/crop_rotate_overlay.dart';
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
    required this.applyCurve,
  });

  final String title;
  final CurveAxisKind axisKind;
  final Curve1D initialCurve;
  final Curve1D defaultCurve;
  final double outputSoftness;
  final double defaultOutputSoftness;
  final EditDocument Function(EditDocument doc, double softness)? onApplyOutputSoftness;
  final EditDocument Function(EditDocument doc, Curve1D curve) applyCurve;
}

class _EyedropperTarget {
  const _EyedropperTarget({required this.layerIndex, required this.sourceIndex});
  final int layerIndex;
  final int sourceIndex;
}

class EditorPage extends StatefulWidget {
  const EditorPage({
    super.key,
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

class _EditorPageState extends State<EditorPage> {
  late final EditHistoryController _history;
  late EditDocument _savedSnapshotDoc;
  final RenderScheduler _scheduler = RenderScheduler();
  final RenderScheduler _bypassScheduler = RenderScheduler();

  int _selectedSection = 0; // 0 = Input, 1 = Layers, 2 = Print
  OpenedPhotoInfo? _photoInfo;
  ui.Image? _previewImage;
  ui.Image? _roiImage;
  Rect? _roiNormRect;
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
  double? _wavelengthBeforeEyedropper;
  ui.Image? _eyedropperIncidentImage;
  int _eyedropperReqId = 0;
  bool _isCropMode = false;
  bool _isFullscreenPreview = false;
  bool _showPresetPanel = false;
  List<LayerItem>? _layersBeforePresetPanel;
  bool? _imagingInitBeforePresetPanel;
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
    _interactiveRefineTimer?.cancel();
    HardwareKeyboard.instance.removeHandler(_handleEditorKeyEvent);
    _history.removeListener(_onHistoryChanged);
    _history.dispose();
    _renameCtrl.dispose();
    _renameFocusNode.dispose();
    _inputScrollCtrl.dispose();
    _layersScrollCtrl.dispose();
    _printScrollCtrl.dispose();
    _scheduler.dispose();
    _bypassScheduler.dispose();
    _previewImage?.dispose();
    _roiImage?.dispose();
    _originalPreviewImage?.dispose();
    _originalRoiImage?.dispose();
    _eyedropperIncidentImage?.dispose();
    _cropBaseImage?.dispose();
    super.dispose();
  }

  void _onHistoryChanged() {
    if (widget.enableNativeBridge && !_isCropMode) {
      _schedulePreviewRender(interactive: _history.isInteractivePreview);
    }
    setState(() {});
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
      final readable = await StorageService.instance.resolveReadablePath(widget.photoPath);
      _resolvedPhotoPath = readable;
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
        final readable = _resolvedPhotoPath ??
            await StorageService.instance.resolveReadablePath(widget.photoPath);
        _resolvedPhotoPath = readable;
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

  void _schedulePreviewRender({bool interactive = false}) {
    if (!widget.enableNativeBridge || _photoInfo?.ok != true) return;
    final useFastInteractive = interactive;
    if (useFastInteractive) {
      _interactiveRefineTimer?.cancel();
      _interactiveRefineTimer = Timer(const Duration(milliseconds: 320), () {
        if (mounted) _schedulePreviewRender(interactive: false);
      });
    } else {
      _interactiveRefineTimer?.cancel();
    }

    final eff = useFastInteractive ? _previewQuality.interactiveDowngraded : _previewQuality;
    final baseSpec = _viewportSpec ??
        const ViewportRenderSpec(
          viewportShortPx: 900,
          roiLeft: 0.0,
          roiTop: 0.0,
          roiW: 1.0,
          roiH: 1.0,
          isZoomed: false,
        );
    final cappedShort = baseSpec.viewportShortPx.clamp(240, eff.viewportShortCap);
    final spec = baseSpec.copyWith(
      viewportShortPx: cappedShort,
      qualityLevel: _previewQuality.gpuQualityLevel,
      maxWorkPx: eff.roiMaxWorkPx,
      fullDecodeEdge: Platform.isAndroid ? eff.androidFullDecodeEdge : 0,
    );
    if (spec.isZoomed) {
      _basePreviewStale = true;
    }
    final docJson = _history.document.toJsonString();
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
          } else {
            _previewImage?.dispose();
            _previewImage = img;
            if (!(_viewportSpec?.isZoomed ?? false)) {
              _roiImage?.dispose();
              _roiImage = null;
              _roiNormRect = null;
              _basePreviewStale = false;
            }
          }
        });
      },
    );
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

  Future<void> _enterCropMode() async {
    setState(() {
      _isCropMode = true;
      _curveSession = null;
      _eyedropperTarget = null;
      _eyedropperReqId += 1;
      _eyedropperIncidentImage?.dispose();
      _eyedropperIncidentImage = null;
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
      _isCropMode = false;
    });
  }

  Future<void> _startEyedropper(int layerIndex, int sourceIndex) async {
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
    });
    if (!widget.enableNativeBridge) return;
    try {
      final frame = await PhotonBridge.renderLayerIncidentInIsolate(
        _history.document.toJsonString(),
        layerIndex,
      );
      final img = await _decodeRgbaFrame(frame);
      if (!mounted || reqId != _eyedropperReqId || _eyedropperTarget == null) {
        img?.dispose();
        return;
      }
      setState(() {
        _eyedropperIncidentImage?.dispose();
        _eyedropperIncidentImage = img;
      });
    } catch (_) {}
  }

  void _sampleEyedropperNormalized(double normX, double normY, {required bool commit}) {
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

    setState(() => _eyedropperNm = nm);

    if (target.layerIndex < doc.layers.length) {
      final layer = doc.layers[target.layerIndex];
      final ch = layer.chromogenic;
      if (ch != null && target.sourceIndex < ch.sources.length) {
        final nextSources = List<WavelengthSource>.from(ch.sources);
        nextSources[target.sourceIndex] =
            nextSources[target.sourceIndex].copyWith(wavelengthNm: nm);
        final nextLayers = List<LayerItem>.from(doc.layers);
        // Editing W does NOT reset Curve B per specification.
        nextLayers[target.layerIndex] =
            layer.copyWith(chromogenic: ch.copyWith(sources: nextSources));
        final nextDoc = doc.copyWith(layers: nextLayers);
        if (commit) {
          setState(() {
            _eyedropperTarget = null;
            _wavelengthBeforeEyedropper = null;
            _eyedropperReqId += 1;
            _eyedropperIncidentImage?.dispose();
            _eyedropperIncidentImage = null;
          });
          _history.commitSnapshot(nextDoc);
        } else {
          _history.updatePreviewOnly(nextDoc);
        }
      }
    }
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

  void _togglePresetPanel() {
    if (_showPresetPanel) {
      _closePresetPanel(restoreOriginal: true);
    } else {
      setState(() {
        _layersBeforePresetPanel = List<LayerItem>.from(_history.document.layers);
        _imagingInitBeforePresetPanel = _history.document.imagingInitialized;
        _showPresetPanel = true;
      });
    }
  }

  void _closePresetPanel({required bool restoreOriginal}) {
    final saved = _layersBeforePresetPanel;
    final savedInit = _imagingInitBeforePresetPanel;
    setState(() {
      _layersBeforePresetPanel = null;
      _imagingInitBeforePresetPanel = null;
      _showPresetPanel = false;
    });
    if (restoreOriginal && saved != null) {
      _history.updatePreviewOnly(
        _history.document.copyWith(
          layers: saved,
          imagingInitialized: savedInit ?? _history.document.imagingInitialized,
        ),
      );
    }
  }

  bool _canTriggerGlobalHistoryShortcut() {
    if (!mounted) return false;
    final route = ModalRoute.of(context);
    if (route != null && !route.isCurrent) return false;
    if (_curveSession != null || _isCropMode || _renamingLayerId != null) return false;
    final focusedWidget = FocusManager.instance.primaryFocus?.context?.widget;
    if (focusedWidget is EditableText) return false;
    return true;
  }

  void _handleEditorPointerDown(PointerDownEvent event) {
    if (!_canTriggerGlobalHistoryShortcut()) return;
    if ((event.buttons & kBackMouseButton) != 0) {
      if (_history.canUndo) _history.undo();
    } else if ((event.buttons & kForwardMouseButton) != 0) {
      if (_history.canRedo) _history.redo();
    }
  }

  bool _handleEditorKeyEvent(KeyEvent event) {
    if (event is! KeyDownEvent) return false;
    if (!_canTriggerGlobalHistoryShortcut()) return false;

    final key = event.logicalKey;
    if (!Platform.isAndroid &&
        (key == LogicalKeyboardKey.browserBack || key == LogicalKeyboardKey.goBack)) {
      if (_history.canUndo) _history.undo();
      return true;
    }
    if (key == LogicalKeyboardKey.browserForward) {
      if (_history.canRedo) _history.redo();
      return true;
    }

    final ctrl = HardwareKeyboard.instance.isControlPressed ||
        HardwareKeyboard.instance.isMetaPressed;
    if (ctrl) {
      final shift = HardwareKeyboard.instance.isShiftPressed;
      if (key == LogicalKeyboardKey.keyZ) {
        if (shift) {
          if (_history.canRedo) _history.redo();
        } else {
          if (_history.canUndo) _history.undo();
        }
        return true;
      }
      if (key == LogicalKeyboardKey.keyY) {
        if (_history.canRedo) _history.redo();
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
        } else if (_hasUnsavedChanges) {
          _handleFinishPressed();
        }
      },
      child: Scaffold(
      body: Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: _handleEditorPointerDown,
        child: SafeArea(
            child: Stack(
              children: [
                Row(
                  children: [
                    // Left large preview area (expands to full screen when curve editor or crop mode is open)
                    Expanded(
                      child: Container(
                        color: theme.brightness == Brightness.dark
                            ? const Color(0xFF121317)
                            : const Color(0xFFE7EAEE),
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
                                : _buildPreviewPane(l10n, theme),
                            if (!hideBottomUndoRedo)
                              Positioned(
                                right: 12,
                                bottom: _isSbsPreviewActive ? 40 : 12,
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
                                            ? Colors.white
                                            : Colors.white.withValues(alpha: 0.32),
                                        shadows: const [
                                          Shadow(
                                            color: Colors.black87,
                                            blurRadius: 6,
                                            offset: Offset(0, 1),
                                          ),
                                        ],
                                      ),
                                      onPressed: _history.canUndo ? _history.undo : null,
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
                                            ? Colors.white
                                            : Colors.white.withValues(alpha: 0.32),
                                        shadows: const [
                                          Shadow(
                                            color: Colors.black87,
                                            blurRadius: 6,
                                            offset: Offset(0, 1),
                                          ),
                                        ],
                                      ),
                                      onPressed: _history.canRedo ? _history.redo : null,
                                    ),
                                  ],
                                ),
                              ),
                          ],
                        ),
                      ),
                    ),

                    // Right fixed logical-width brushed metal editing panel kept alive via Offstage
                    Offstage(
                      offstage: hideSidePanel,
                      child: SizedBox(
                        width: 360,
                        child: BrushedMetalSurface(
                          border: Border(left: BorderSide(color: theme.dividerColor)),
                          child: Column(
                            children: [
                              _buildTopMenuBar(l10n, theme),
                              Divider(height: 1, color: theme.dividerColor),
                              if (_showPresetPanel)
                                Expanded(
                                  child: LightfilmPresetPanel(
                                    currentDocument: _history.document.copyWith(
                                      layers: _layersBeforePresetPanel ?? _history.document.layers,
                                    ),
                                    enableNativeBridge: widget.enableNativeBridge,
                                    windowsLightplateDir: widget.windowsLightplateDir,
                                    temporaryPresets: List<FilmPreset>.unmodifiable(_temporaryPresets),
                                    onAddTemporaryPreset: () {
                                      final name = PresetStore.nextTemporaryName(_temporaryPresets);
                                      final now = DateTime.now().microsecondsSinceEpoch;
                                      final baseLayers =
                                          _layersBeforePresetPanel ?? _history.document.layers;
                                      setState(() {
                                        _temporaryPresets.insert(
                                          0,
                                          FilmPreset(
                                            id: 'temp_$now',
                                            name: name,
                                            createdAtMs: now,
                                            layers: baseLayers
                                                .map((l) => l.copyWith(collapsed: true))
                                                .toList(),
                                          ),
                                        );
                                      });
                                    },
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
                                      _history.updatePreviewOnly(
                                        _history.document.copyWith(layers: previewLayers),
                                      );
                                    },
                                    onApplyLayers: (layers) {
                                      final collapsed =
                                          layers.map((l) => l.copyWith(collapsed: true)).toList();
                                      setState(() {
                                        _expandedLayerId = null;
                                        _layersBeforePresetPanel = null;
                                        _imagingInitBeforePresetPanel = null;
                                        _showPresetPanel = false;
                                      });
                                      _history.commitSnapshot(
                                        _history.document.copyWith(
                                          layers: collapsed,
                                          imagingInitialized: true,
                                        ),
                                      );
                                    },
                                  ),
                                )
                              else
                                Expanded(
                                  child: _buildActiveSectionBody(l10n, theme),
                                ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  ],
                ),

                // Bottom-right transparent floating curve editor
                if (isCurveOpen)
                  Positioned(
                    right: 16,
                    bottom: 16,
                    child: FloatingCurveOverlay(
                      title: _curveSession!.title,
                      initialCurve: _curveSession!.initialCurve,
                      defaultCurve: _curveSession!.defaultCurve,
                      axisKind: _curveSession!.axisKind,
                      outputSoftness: _curveSession!.outputSoftness,
                      defaultOutputSoftness: _curveSession!.defaultOutputSoftness,
                      onOutputSoftnessChanged: _curveSession!.onApplyOutputSoftness != null
                          ? (softness) {
                              _history.updatePreviewOnly(
                                _curveSession!.onApplyOutputSoftness!(_history.document, softness),
                              );
                            }
                          : null,
                      onLiveChanged: (curve) {
                        _history.updatePreviewOnly(_curveSession!.applyCurve(_history.document, curve));
                      },
                      onConfirm: (curve) {
                        final next = _curveSession!.applyCurve(_history.document, curve);
                        setState(() {
                          _curveSession = null;
                          _preCurveDoc = null;
                        });
                        _history.commitSnapshot(next);
                      },
                      onCancel: () {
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

  Widget _buildPreviewPane(AppLocalizations l10n, ThemeData theme) {
    return PreviewViewport(
      gradedImage: _previewImage,
      originalImage: _originalPreviewImage,
      originalRoiImage: _originalRoiImage,
      originalRoiNormRect: _originalRoiNormRect,
      eyedropperImage: _eyedropperIncidentImage,
      roiImage: _roiImage,
      roiNormRect: _roiNormRect,
      referenceAspectRatio: _referenceAspectRatio,
      placeholderTitle: widget.photoTitle,
      errorText: _photoInfo?.error,
      isEyedropper: _eyedropperTarget != null,
      originalBadgeLabel: l10n.originalPreviewBadge,
      eyedropperHintLabel: l10n.eyedropperHint,
      sbsCompareLabel: l10n.sbsCompare,
      sbsOriginalLabel: l10n.sbsOriginalLabel,
      sbsPreviewLabel: l10n.sbsPreviewLabel,
      eyedropperNm: _eyedropperNm,
      onSampleEyedropper: _sampleEyedropperNormalized,
      onCancelEyedropperDrag: _cancelEyedropperDrag,
      onSbsChanged: (sbs) {
        if (_isSbsPreviewActive != sbs) {
          setState(() => _isSbsPreviewActive = sbs);
        }
      },
      onViewportChanged: (spec) {
        final wasZoomed = _viewportSpec?.isZoomed ?? false;
        _viewportSpec = spec;
        if (!spec.isZoomed &&
            wasZoomed &&
            !_basePreviewStale &&
            (_roiImage != null || _originalRoiImage != null)) {
          setState(() {
            _roiImage?.dispose();
            _roiImage = null;
            _originalRoiImage?.dispose();
            _originalRoiImage = null;
            _roiNormRect = null;
            _originalRoiNormRect = null;
          });
          return;
        }
        _schedulePreviewRender();
      },
      onSingleTap: () {
        if (_curveSession != null || _isCropMode || _eyedropperTarget != null) return;
        setState(() => _isFullscreenPreview = !_isFullscreenPreview);
      },
    );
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
          IconButton(
            key: const ValueKey<String>('editor_preset_toggle_btn'),
            tooltip: l10n.filmPresets,
            visualDensity: VisualDensity.compact,
            color: _showPresetPanel ? theme.colorScheme.primary : null,
            icon: const Icon(Icons.photo_filter_outlined, size: 19),
            onPressed: _togglePresetPanel,
          ),
          Expanded(
            child: Visibility(
              visible: !_showPresetPanel,
              maintainSize: true,
              maintainAnimation: true,
              maintainState: true,
              child: Row(
                children: [
                  ...List.generate(3, (idx) {
                    final selected = _selectedSection == idx;
                    return Expanded(
                      child: Padding(
                        padding: const EdgeInsets.symmetric(horizontal: 2),
                        child: InkWell(
                          key: tabKeys[idx],
                          borderRadius: BorderRadius.circular(8),
                          onTap: () => setState(() => _selectedSection = idx),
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
                  const SizedBox(width: 4),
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
                          id: 'active',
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
          ),
        ],
      ),
    );
  }

  Widget _buildActiveSectionBody(AppLocalizations l10n, ThemeData theme) {
    return IndexedStack(
      index: _selectedSection,
      children: [
        _buildInputSection(l10n, theme),
        _buildLayersSection(l10n, theme),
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
                  doc.copyWith(input: InputParams.defaults(pixelBinning: resetBin)),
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
        TactileRulerSlider(
          label: l10n.wbTemperature,
          value: input.temperature,
          min: -100.0,
          max: 100.0,
          defaultValue: 0.0,
          precision: 0,
          trackGradientColors: const [
            Color(0xFF4A90E2),
            Color(0xFF8A919E),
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
            Color(0xFF8A919E),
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
        TactileRulerSlider(
          label: l10n.highlights,
          value: input.highlights,
          min: -1.0,
          max: 1.0,
          defaultValue: 0.0,
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(input: input.copyWith(highlights: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(highlights: v)),
          ),
        ),
        TactileRulerSlider(
          label: l10n.shadows,
          value: input.shadows,
          min: -1.0,
          max: 1.0,
          defaultValue: 0.0,
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(input: input.copyWith(shadows: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(input: input.copyWith(shadows: v)),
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
        const SizedBox(height: 10),
        CurvePreviewButton(
          label: l10n.lumaCurve,
          curve: input.lumaCurve,
          axisKind: CurveAxisKind.exposureToExposure,
          onPressed: () => _openCurveEditor(
            _ActiveCurveSession(
              title: l10n.lumaCurve,
              axisKind: CurveAxisKind.exposureToExposure,
              initialCurve: input.lumaCurve,
              defaultCurve: Curve1D.linearExposureIdentity(),
              applyCurve: (d, c) => d.copyWith(input: d.input.copyWith(lumaCurve: c)),
            ),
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

  Widget _buildLayersSection(AppLocalizations l10n, ThemeData theme) {
    final doc = _history.document;
    void resetImagingToWheel() {
      final defCfg = SpectralInitConfig.defaults();
      setState(() => _expandedLayerId = null);
      _history.commitSnapshot(
        doc.copyWith(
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
        onPreviewConfigChanged: (nextCfg) {
          _history.updatePreviewOnly(
            doc.copyWith(
              imagingInitialized: false,
              spectralInit: nextCfg,
              layers: synthesizeLayersFromConfig(nextCfg, collapsed: true),
            ),
          );
        },
        onCommitConfigChanged: (nextCfg) {
          _history.commitSnapshot(
            doc.copyWith(
              imagingInitialized: false,
              spectralInit: nextCfg,
              layers: synthesizeLayersFromConfig(nextCfg, collapsed: true),
            ),
          );
        },
        onGenerateLightplate: () {
          final generated = synthesizeLayersFromConfig(cfg, collapsed: true);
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

    final allVisibleSources = <WavelengthSource>[];
    for (final l in doc.layers) {
      if (l.visible && l.chromogenic != null) {
        allVisibleSources.addAll(l.chromogenic!.sources);
      }
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        // Fixed total source coverage bar + inline reset button
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 8, 10, 6),
          child: Row(
            children: [
              Expanded(
                child: SpectrumBar(
                  key: const ValueKey<String>('total_source_coverage_bar'),
                  axis: Axis.horizontal,
                  sources: allVisibleSources,
                  height: 11,
                ),
              ),
              const SizedBox(width: 6),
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
        Expanded(
          child: LayerReorderList<LayerItem>(
            key: const PageStorageKey<String>('layers_section_list'),
            items: doc.layers,
            scrollController: _layersScrollCtrl,
            itemId: (l) => l.id,
            expandedItemId: _expandedLayerId,
            isDashedBorderBuilder: (layer) => layer.isFilter,
            borderColorBuilder: (layer) {
              final baseColor = layer.isChromogenic
                  ? chromogenicSourcesBorderColor(layer.chromogenic!.sources, theme.dividerColor)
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
            bodyBuilder: (context, layer, idx) =>
                _expandedLayerId == layer.id ? _buildExpandedLayerBody(layer, idx, l10n, theme) : null,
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
          ),
        ),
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
                child: OutlinedButton(
                  key: const ValueKey<String>('add_chromogenic_layer_btn'),
                  onPressed: () {
                    final newLayer = LayerItem(
                      id: 'ch_${DateTime.now().microsecondsSinceEpoch}',
                      name: '${l10n.chromogenicLayer} ${doc.layers.length + 1}',
                      chromogenic: ChromogenicLayer.defaults(),
                    );
                    final insertAt = _layerInsertionIndex(doc.layers);
                    final nextLayers = List<LayerItem>.from(doc.layers)
                      ..insert(insertAt, newLayer);
                    _expandedLayerId = newLayer.id;
                    _history.commitSnapshot(doc.copyWith(layers: nextLayers));
                  },
                  child: Text(l10n.addChromogenicLayer, style: const TextStyle(fontSize: 12)),
                ),
              ),
              const SizedBox(width: 8),
              Expanded(
                child: OutlinedButton(
                  key: const ValueKey<String>('add_filter_layer_btn'),
                  onPressed: () {
                    final newLayer = LayerItem(
                      id: 'fl_${DateTime.now().microsecondsSinceEpoch}',
                      name: '${l10n.filterLayer} ${doc.layers.length + 1}',
                      filter: FilterLayer.defaults(),
                    );
                    final insertAt = _layerInsertionIndex(doc.layers);
                    final nextLayers = List<LayerItem>.from(doc.layers)
                      ..insert(insertAt, newLayer);
                    _expandedLayerId = newLayer.id;
                    _history.commitSnapshot(doc.copyWith(layers: nextLayers));
                  },
                  child: Text(l10n.addFilterLayer, style: const TextStyle(fontSize: 12)),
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
            child: Material(
              key: ValueKey<String>('layer_vis_${layer.id}'),
              color: layer.visible
                  ? (isDark ? const Color(0xFF2D323D) : const Color(0xFFE3E7EE))
                  : (isDark ? const Color(0xFF191C22) : const Color(0xFFD2D7DF)),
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
                                    _expandedLayerId = next.isNotEmpty
                                        ? next[idx.clamp(0, next.length - 1)].id
                                        : null;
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
                    child: SpectrumBar(
                      axis: Axis.horizontal,
                      sources: layer.chromogenic!.sources,
                      height: 9,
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
    ThemeData theme,
  ) {
    void updateLayer(LayerItem updated, {required bool commit}) =>
        _updateLayerAt(idx, updated, commit: commit);

    return Column(
      children: [
        Divider(height: 1, color: theme.dividerColor),
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
          child: layer.isChromogenic
              ? _buildChromogenicBody(layer, idx, updateLayer, l10n, theme)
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
    ThemeData theme,
  ) {
    final ch = layer.chromogenic!;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            Expanded(
              child: Text(
                l10n.sourceWavelengths,
                style: theme.textTheme.bodySmall?.copyWith(fontWeight: FontWeight.w600),
              ),
            ),
            TextButton(
              onPressed: () {
                final nextSources = List<WavelengthSource>.from(ch.sources)
                  ..add(const WavelengthSource(wavelengthNm: 545, toleranceNm: 80, softness: 0.5));
                updateLayer(layer.copyWith(chromogenic: ch.copyWith(sources: nextSources)), commit: true);
              },
              child: Text(l10n.addWavelength, style: const TextStyle(fontSize: 12)),
            ),
          ],
        ),
        Tooltip(
          message: l10n.strayRangeHint,
          child: SpectrumBar(
            axis: Axis.horizontal,
            sources: ch.sources,
            strayLightTolerance: ch.strayLightTolerance,
            height: 14,
          ),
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
                    Text('#${sIdx + 1} (${src.wavelengthNm.round()} nm)',
                        style: theme.textTheme.bodySmall),
                    const Spacer(),
                    IconButton(
                      tooltip: l10n.eyedropper,
                      visualDensity: VisualDensity.compact,
                      icon: const Icon(Icons.colorize, size: 17),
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
                TactileRulerSlider(
                  label: l10n.wavelengthNm,
                  value: src.wavelengthNm,
                  min: 380,
                  max: 780,
                  defaultValue: 545,
                  precision: 0,
                  suffix: ' nm',
                  onChanged: (v) => updateSource(src.copyWith(wavelengthNm: v), commit: false),
                  onChangeEnd: (v) => updateSource(src.copyWith(wavelengthNm: v), commit: true),
                ),
                TactileRulerSlider(
                  label: l10n.toleranceNm,
                  value: src.toleranceNm,
                  min: 10,
                  max: 300,
                  defaultValue: 90,
                  precision: 0,
                  suffix: ' nm',
                  onChanged: (v) => updateSource(src.copyWith(toleranceNm: v), commit: false),
                  onChangeEnd: (v) => updateSource(src.copyWith(toleranceNm: v), commit: true),
                ),
                TactileRulerSlider(
                  label: l10n.softness,
                  value: src.softness,
                  min: 0,
                  max: 1,
                  defaultValue: 0.5,
                  onChanged: (v) => updateSource(src.copyWith(softness: v), commit: false),
                  onChangeEnd: (v) => updateSource(src.copyWith(softness: v), commit: true),
                ),
              ],
            ),
          );
        }),
        Container(
          key: ValueKey<String>('absorption_stray_box_${layer.id}'),
          margin: const EdgeInsets.symmetric(vertical: 6),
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
                onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightTolerance: v)), commit: false),
                onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightTolerance: v)), commit: true),
              ),
              TactileRulerSlider(
                label: l10n.strayLightPermeability,
                value: ch.strayLightPermeability,
                min: 0,
                max: 1,
                defaultValue: 1.0,
                onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightPermeability: v)), commit: false),
                onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(strayLightPermeability: v)), commit: true),
              ),
            ],
          ),
        ),
        Container(
          key: ValueKey<String>('inhibition_vdir_box_${layer.id}'),
          margin: const EdgeInsets.symmetric(vertical: 6),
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
                defaultValue: 0.35,
                onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(inhibitionTolerance: v)), commit: false),
                onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(inhibitionTolerance: v)), commit: true),
              ),
              TactileRulerSlider(
                label: l10n.inhibitionSelf,
                value: ch.inhibitionSelf,
                min: 0,
                max: 1,
                defaultValue: 0.0,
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
        // Curves A and B side-by-side with fluorescent green toggles (default OFF)
        Row(
          children: [
            Expanded(
              child: CurvePreviewButton(
                label: l10n.curveAShort,
                toggleKey: ValueKey<String>('curve_a_toggle_${layer.id}'),
                curve: ch.effectiveCurveA,
                axisKind: CurveAxisKind.exposureToExposure,
                enabled: ch.curveAEnabled,
                onToggleEnabled: () => updateLayer(
                  layer.copyWith(chromogenic: ch.copyWith(curveAEnabled: !ch.curveAEnabled)),
                  commit: true,
                ),
                onPressed: () => _openCurveEditor(
                  _ActiveCurveSession(
                    title: '${layer.name} · ${l10n.curveA}',
                    axisKind: CurveAxisKind.exposureToExposure,
                    initialCurve: ch.effectiveCurveA,
                    defaultCurve: Curve1D.linearExposureIdentity(),
                    applyCurve: (d, c) {
                      final list = List<LayerItem>.from(d.layers);
                      final cur = list[layerIdx];
                      list[layerIdx] = cur.copyWith(
                        chromogenic: cur.chromogenic!.copyWith(
                          curveA: c,
                          curveAEnabled: true,
                        ),
                      );
                      return d.copyWith(layers: list);
                    },
                  ),
                ),
              ),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: CurvePreviewButton(
                label: l10n.curveBShort,
                toggleKey: ValueKey<String>('curve_b_toggle_${layer.id}'),
                curve: ch.effectiveCurveB,
                axisKind: CurveAxisKind.exposureToVisibleColor,
                enabled: ch.curveBEnabled,
                onToggleEnabled: () => updateLayer(
                  layer.copyWith(chromogenic: ch.copyWith(curveBEnabled: !ch.curveBEnabled)),
                  commit: true,
                ),
                onPressed: () => _openCurveEditor(
                  _ActiveCurveSession(
                    title: '${layer.name} · ${l10n.curveB}',
                    axisKind: CurveAxisKind.exposureToVisibleColor,
                    initialCurve: ch.effectiveCurveB,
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
                          curveBEnabled: true,
                          curveBVersion: kCurveBVersionAbsoluteHue,
                        ),
                      );
                      return d.copyWith(layers: list);
                    },
                  ),
                ),
              ),
            ),
          ],
        ),
        TactileRulerSlider(
          label: l10n.gain,
          value: ch.gain,
          min: 0,
          max: 2,
          defaultValue: 1.0,
          onChanged: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(gain: v)), commit: false),
          onChangeEnd: (v) => updateLayer(layer.copyWith(chromogenic: ch.copyWith(gain: v)), commit: true),
        ),
      ],
    );
  }

  Widget _buildVDirVerticalToggle({
    required Key key,
    required bool enabled,
    required ThemeData theme,
    required VoidCallback onTap,
  }) {
    final isDark = theme.brightness == Brightness.dark;
    const green = CurvePreviewButton.fluorescentGreen;
    return InkWell(
      key: key,
      borderRadius: BorderRadius.circular(8),
      onTap: onTap,
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 160),
        width: 34,
        padding: const EdgeInsets.symmetric(vertical: 8),
        decoration: BoxDecoration(
          color: enabled
              ? green.withValues(alpha: 0.16)
              : (isDark ? const Color(0xFF232730) : const Color(0xFFE4E7EE)),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: enabled ? green : theme.dividerColor,
            width: enabled ? 1.3 : 1.0,
          ),
          boxShadow: enabled
              ? [
                  BoxShadow(
                    color: green.withValues(alpha: 0.42),
                    blurRadius: 10,
                    spreadRadius: 0.5,
                  ),
                ]
              : null,
        ),
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Container(
              width: 6,
              height: 6,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: enabled
                    ? green
                    : (theme.textTheme.bodySmall?.color ?? Colors.grey)
                        .withValues(alpha: 0.5),
                boxShadow: enabled
                    ? [
                        BoxShadow(
                          color: green.withValues(alpha: 0.75),
                          blurRadius: 6,
                        ),
                      ]
                    : null,
              ),
            ),
            const SizedBox(height: 6),
            RotatedBox(
              quarterTurns: 3,
              child: Text(
                'V-DIR',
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
    );
  }

  Widget _buildFilterBody(
    LayerItem layer,
    int layerIdx,
    void Function(LayerItem, {required bool commit}) updateLayer,
    AppLocalizations l10n,
  ) {
    final fl = layer.filter!;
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
        TactileRulerSlider(
          label: l10n.scattering,
          value: fl.scattering,
          min: 0,
          max: 1,
          defaultValue: 0.0,
          onChanged: (v) => updateLayer(layer.copyWith(filter: fl.copyWith(scattering: v)), commit: false),
          onChangeEnd: (v) => updateLayer(layer.copyWith(filter: fl.copyWith(scattering: v)), commit: true),
        ),
        TactileRulerSlider(
          label: l10n.reflection,
          value: fl.reflection,
          min: 0,
          max: 1,
          defaultValue: 0.0,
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
                doc.copyWith(print: const PrintParams()),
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
              value: AutoExposureMode.virtualGreyCard,
              label: Text(
                l10n.modeVirtualGreyCard,
                style: const TextStyle(fontSize: 11.5),
                overflow: TextOverflow.ellipsis,
                maxLines: 1,
              ),
            ),
            ButtonSegment(
              value: AutoExposureMode.sceneAverage,
              label: Text(
                l10n.modeSceneAverage,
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
        TactileRulerSlider(
          label: l10n.dynamicRangeStops,
          value: p.dynamicRangeStops,
          min: 6.0,
          max: 16.0,
          defaultValue: 11.0,
          precision: 1,
          suffix: ' EV',
          onChanged: (v) => _history.updatePreviewOnly(
            doc.copyWith(print: p.copyWith(dynamicRangeStops: v)),
          ),
          onChangeEnd: (v) => _history.commitSnapshot(
            doc.copyWith(print: p.copyWith(dynamicRangeStops: v)),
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
          defaultValue: 0.0,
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

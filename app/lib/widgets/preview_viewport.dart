import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../models/curve_math.dart';
import '../services/photon_bridge.dart';
import 'app_long_press.dart';
import 'desktop_drag_cancel_guard.dart';

/// Interactive photo preview viewport supporting:
/// - Double-click / double-tap zoom (fit-to-screen 1x <-> 200% centered at pointer)
/// - Mouse wheel zoom (0.1x .. 16x anchored at cursor)
/// - Drag / pan when zoomed & Android two-finger pinch-to-zoom (0.1x .. 16x)
/// - Long-press hold to instantly show ungraded original image (disabled during SBS mode)
/// - Side-by-Side (SBS) dual-pane synchronized comparison mode
/// - Zoom-aware eyedropper sampling on original image
class PreviewViewport extends StatefulWidget {
  const PreviewViewport({
    super.key,
    required this.gradedImage,
    required this.originalImage,
    this.originalRoiImage,
    this.originalRoiNormRect,
    this.eyedropperImage,
    this.eyedropperRoiImage,
    this.eyedropperRoiNormRect,
    this.residualLightImage,
    this.residualLightBadge,
    this.roiImage,
    this.roiNormRect,
    this.referenceAspectRatio,
    required this.placeholderTitle,
    this.errorText,
    required this.isEyedropper,
    required this.originalBadgeLabel,
    required this.eyedropperHintLabel,
    this.sbsCompareLabel = 'Side by Side',
    this.sbsOriginalLabel = 'Original',
    this.sbsPreviewLabel = 'Preview',
    this.eyedropperNm,
    this.eyedropperNmListenable,
    this.isPortrait = false,
    this.onSampleEyedropper,
    this.onCancelEyedropperDrag,
    this.onCancelEyedropper,
    this.onCompareOriginalChanged,
    this.onSbsChanged,
    this.onSingleTap,
    this.onViewportChanged,
    this.onViewportDraggingChanged,
  });

  final ui.Image? gradedImage;
  final ui.Image? originalImage;
  final ui.Image? originalRoiImage;
  final Rect? originalRoiNormRect;
  final ui.Image? eyedropperImage;
  final ui.Image? eyedropperRoiImage;
  final Rect? eyedropperRoiNormRect;
  final ui.Image? residualLightImage;
  final String? residualLightBadge;
  final ui.Image? roiImage;
  final Rect? roiNormRect;
  final double? referenceAspectRatio;
  final String placeholderTitle;
  final String? errorText;
  final bool isEyedropper;
  final String originalBadgeLabel;
  final String eyedropperHintLabel;
  final String sbsCompareLabel;
  final String sbsOriginalLabel;
  final String sbsPreviewLabel;
  final double? eyedropperNm;
  final ValueListenable<double?>? eyedropperNmListenable;
  final bool isPortrait;
  final void Function(double normX, double normY, {required bool commit})? onSampleEyedropper;
  final VoidCallback? onCancelEyedropperDrag;
  final VoidCallback? onCancelEyedropper;
  final ValueChanged<bool>? onCompareOriginalChanged;
  final ValueChanged<bool>? onSbsChanged;
  final VoidCallback? onSingleTap;
  final ValueChanged<ViewportRenderSpec>? onViewportChanged;
  final ValueChanged<bool>? onViewportDraggingChanged;

  @override
  State<PreviewViewport> createState() => PreviewViewportState();
}

class PreviewViewportState extends State<PreviewViewport> {
  double _scale = 1.0;
  Offset _offset = Offset.zero;
  double _startScale = 1.0;
  Offset _startFocal = Offset.zero;
  Offset _startOffset = Offset.zero;
  Offset _doubleTapPos = Offset.zero;
  bool _holdingOriginal = false;
  bool _isSbsCompare = false;
  final ValueNotifier<({Offset localPos, double normX, double normY})?> _eyedropperLoupeNotifier =
      ValueNotifier<({Offset localPos, double normX, double normY})?>(null);
  Timer? _viewportDebounce;
  String? _lastViewportKey;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();
  bool _scaleDragCancelled = false;
  bool _eyedropperDragCancelled = false;
  final Set<int> _activeScalePointers = <int>{};
  int? _secondaryOriginalPointer;
  double? _sessionOriginScale;
  Offset? _sessionOriginOffset;
  bool _sessionScaleCancelled = false;
  bool _isViewportDragging = false;
  Size? _lastLayoutPaneSize;
  Rect? _lastLayoutBaseRect;

  void _setViewportDragging(bool dragging) {
    if (_isViewportDragging == dragging) return;
    _isViewportDragging = dragging;
    if (dragging) {
      _viewportDebounce?.cancel();
    }
    widget.onViewportDraggingChanged?.call(dragging);
  }

  void _finishViewportDragging(Size boxSize, double dpr) {
    if (!_isViewportDragging) return;
    _isViewportDragging = false;
    _viewportDebounce?.cancel();
    // Emit the latest viewport spec synchronously BEFORE notifying drag-end,
    // so EditorPage updates _viewportSpec first and triggers exactly one post-drag render.
    _notifyViewportSpec(boxSize, dpr, immediate: true, sync: true);
    widget.onViewportDraggingChanged?.call(false);
  }

  void _cancelScaleSession() {
    if (_sessionScaleCancelled) return;
    _sessionScaleCancelled = true;
    _scaleDragCancelled = true;
    _dragCancelGuard.disarm();
    final origScale = _sessionOriginScale ?? _startScale;
    final origOffset = _sessionOriginOffset ?? _startOffset;
    HapticFeedback.lightImpact();
    if (mounted) {
      setState(() {
        _scale = origScale;
        _offset = origOffset;
      });
    }
    if (_isViewportDragging) {
      _setViewportDragging(false);
    }
  }

  double get currentScale => _scale;
  Offset get currentOffset => _offset;
  bool get isShowingOriginal => _holdingOriginal;
  bool get isSbsCompare => _isSbsCompare;
  bool get isViewportDragging => _isViewportDragging;

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    _viewportDebounce?.cancel();
    _eyedropperLoupeNotifier.dispose();
    super.dispose();
  }

  bool get _effectiveSbs =>
      _isSbsCompare &&
      !widget.isEyedropper &&
      widget.originalImage != null &&
      (widget.gradedImage != null || widget.residualLightImage != null);

  bool _useVerticalSbs(BuildContext context) {
    final screen = MediaQuery.sizeOf(context);
    if (screen.height <= 0 || screen.width > screen.height) return false;
    return (screen.width / screen.height) <= (9.0 / 16.0) + 1e-4;
  }

  Size _paneSizeFor(Size boxSize, {required bool sbs, required bool verticalSbs}) {
    if (!sbs) return boxSize;
    if (verticalSbs) {
      return Size(boxSize.width, math.max(1.0, (boxSize.height - 1.5) * 0.5));
    }
    return Size(math.max(1.0, (boxSize.width - 1.5) * 0.5), boxSize.height);
  }

  Size _activePaneSize(Size boxSize, {bool? verticalSbs}) =>
      _paneSizeFor(boxSize, sbs: _effectiveSbs, verticalSbs: verticalSbs ?? _useVerticalSbs(context));

  Offset _toPaneLocal(Offset rawLocal, Size boxSize, {bool? verticalSbs}) {
    if (!_effectiveSbs) return rawLocal;
    final vert = verticalSbs ?? _useVerticalSbs(context);
    if (vert) {
      final halfH = math.max(1.0, (boxSize.height - 1.5) * 0.5);
      if (rawLocal.dy > halfH + 1.5) {
        return Offset(rawLocal.dx, rawLocal.dy - (halfH + 1.5));
      }
      return Offset(rawLocal.dx, rawLocal.dy.clamp(0.0, halfH));
    }
    final halfW = math.max(1.0, (boxSize.width - 1.5) * 0.5);
    if (rawLocal.dx > halfW + 1.5) {
      return Offset(rawLocal.dx - (halfW + 1.5), rawLocal.dy);
    }
    return Offset(rawLocal.dx.clamp(0.0, halfW), rawLocal.dy);
  }

  void _notifyViewportSpec(
    Size boxSize,
    double dpr, {
    bool immediate = false,
    bool sync = false,
  }) {
    final cb = widget.onViewportChanged;
    if (cb == null || boxSize.width <= 1 || boxSize.height <= 1) return;
    if (_isViewportDragging) {
      _viewportDebounce?.cancel();
      return;
    }
    final paneSize = _activePaneSize(boxSize);
    final img = widget.gradedImage ?? widget.originalImage;
    final shortPx = (math.min(paneSize.width, paneSize.height) * dpr).round().clamp(320, 2200);

    double roiL = 0.0;
    double roiT = 0.0;
    double roiW = 1.0;
    double roiH = 1.0;
    bool zoomed = false;
    if (img != null && _scale > 1.05 && img.width > 0 && img.height > 0) {
      final baseRect = _fittedImageRect(paneSize, img);
      final center = Offset(paneSize.width * 0.5, paneSize.height * 0.5);
      final effOff = _clampOffset(_offset, _scale, paneSize);
      final uL = (0.0 - center.dx - effOff.dx) / _scale + center.dx;
      final uT = (0.0 - center.dy - effOff.dy) / _scale + center.dy;
      final uR = (paneSize.width - center.dx - effOff.dx) / _scale + center.dx;
      final uB = (paneSize.height - center.dy - effOff.dy) / _scale + center.dy;
      final l = ((uL - baseRect.left) / math.max(baseRect.width, 1.0)).clamp(0.0, 0.99);
      final t = ((uT - baseRect.top) / math.max(baseRect.height, 1.0)).clamp(0.0, 0.99);
      final r = ((uR - baseRect.left) / math.max(baseRect.width, 1.0)).clamp(l + 0.01, 1.0);
      final b = ((uB - baseRect.top) / math.max(baseRect.height, 1.0)).clamp(t + 0.01, 1.0);
      final w = (r - l).clamp(0.01, 1.0);
      final h = (b - t).clamp(0.01, 1.0);
      if (w < 0.98 || h < 0.98) {
        roiL = l;
        roiT = t;
        roiW = w;
        roiH = h;
        zoomed = true;
      }
    }

    final key =
        '$shortPx:${zoomed ? 1 : 0}:${(roiL * 500).round()}:${(roiT * 500).round()}:${(roiW * 500).round()}:${(roiH * 500).round()}';
    if (key == _lastViewportKey) return;
    final spec = ViewportRenderSpec(
      viewportShortPx: shortPx,
      roiLeft: roiL,
      roiTop: roiT,
      roiW: roiW,
      roiH: roiH,
      isZoomed: zoomed,
    );
    _viewportDebounce?.cancel();
    if (immediate) {
      _lastViewportKey = key;
      if (sync) {
        cb(spec);
      } else {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) cb(spec);
        });
      }
    } else {
      _viewportDebounce = Timer(const Duration(milliseconds: 90), () {
        if (!mounted) return;
        _lastViewportKey = key;
        cb(spec);
      });
    }
  }

  void resetZoom() {
    setState(() {
      _scale = 1.0;
      _offset = Offset.zero;
    });
    final box = context.findRenderObject() as RenderBox?;
    if (box != null && box.hasSize) {
      _notifyViewportSpec(box.size, MediaQuery.devicePixelRatioOf(context), immediate: true);
    }
  }

  Rect _fittedImageRect(Size boxSize, ui.Image img) {
    final boxRatio = boxSize.width / math.max(boxSize.height, 1.0);
    final refRatio = widget.referenceAspectRatio;
    final imgRatio = (refRatio != null && refRatio.isFinite && refRatio > 0.05)
        ? refRatio
        : img.width / math.max(img.height.toDouble(), 1.0);
    double drawW, drawH, offX, offY;
    if (imgRatio > boxRatio) {
      drawW = boxSize.width;
      drawH = boxSize.width / imgRatio;
      offX = 0.0;
      offY = (boxSize.height - drawH) * 0.5;
    } else {
      drawH = boxSize.height;
      drawW = boxSize.height * imgRatio;
      offX = (boxSize.width - drawW) * 0.5;
      offY = 0.0;
    }
    return Rect.fromLTWH(offX, offY, drawW, drawH);
  }

  Offset _clampOffsetForRect(Offset candidate, double scale, Size paneSize, Rect baseRect) {
    if (scale <= 1.001) return Offset.zero;
    final scaledW = baseRect.width * scale;
    final scaledH = baseRect.height * scale;
    final maxX = math.max(0.0, (scaledW - paneSize.width) * 0.5);
    final maxY = math.max(0.0, (scaledH - paneSize.height) * 0.5);
    return Offset(
      candidate.dx.clamp(-maxX, maxX),
      candidate.dy.clamp(-maxY, maxY),
    );
  }

  Offset _clampOffset(Offset candidate, double scale, Size paneSize, {ui.Image? overrideImg}) {
    if (scale <= 1.001) return Offset.zero;
    final activeImg = overrideImg ?? _activeImage;
    final baseRect = activeImg != null
        ? _fittedImageRect(paneSize, activeImg)
        : Offset.zero & paneSize;
    return _clampOffsetForRect(candidate, scale, paneSize, baseRect);
  }

  /// Round 118: Remap zoom scale & pixel offset synchronously whenever viewport layout
  /// changes (e.g. toggling fullscreen preview <-> editor, opening/closing panels, or
  /// rotating screen) so the exact image UV point at the viewport center stays locked
  /// without jumping or 1-frame flicker, even at 800%-1600% magnification.
  bool _syncZoomForLayoutChange(Size paneSize, ui.Image? img) {
    if (img == null || paneSize.width <= 1.0 || paneSize.height <= 1.0) {
      return false;
    }
    final newBase = _fittedImageRect(paneSize, img);
    if (newBase.width <= 1.0 || newBase.height <= 1.0) {
      return false;
    }
    final oldPane = _lastLayoutPaneSize;
    final oldBase = _lastLayoutBaseRect;
    _lastLayoutPaneSize = paneSize;
    _lastLayoutBaseRect = newBase;
    if (oldPane == null || oldBase == null || oldBase.width <= 1.0 || oldBase.height <= 1.0) {
      return false;
    }
    final layoutChanged = (oldBase.width - newBase.width).abs() > 0.5 ||
        (oldBase.height - newBase.height).abs() > 0.5 ||
        (oldPane.width - paneSize.width).abs() > 0.5 ||
        (oldPane.height - paneSize.height).abs() > 0.5;
    if (!layoutChanged || _scale <= 1.001 || _isViewportDragging) {
      return false;
    }
    final effOldOffset = _clampOffsetForRect(_offset, _scale, oldPane, oldBase);
    final centerU = 0.5 - effOldOffset.dx / (oldBase.width * _scale);
    final centerV = 0.5 - effOldOffset.dy / (oldBase.height * _scale);
    final nextScale = (_scale * (oldBase.width / newBase.width)).clamp(1.0, 16.0);
    final rawNextOffset = Offset(
      (0.5 - centerU) * newBase.width * nextScale,
      (0.5 - centerV) * newBase.height * nextScale,
    );
    _scale = nextScale;
    _offset = _clampOffsetForRect(rawNextOffset, nextScale, paneSize, newBase);
    return true;
  }

  void _zoomAround(Offset focalLocal, double targetScale, Size boxSize) {
    final paneSize = _activePaneSize(boxSize);
    final paneFocal = _toPaneLocal(focalLocal, boxSize);
    final nextScale = targetScale.clamp(0.1, 16.0);
    if ((nextScale - _scale).abs() < 1e-4) return;
    final center = Offset(paneSize.width * 0.5, paneSize.height * 0.5);
    final rel = paneFocal - center;
    final ratio = nextScale / _scale;
    final nextOffset = rel - (rel - _offset) * ratio;
    setState(() {
      _scale = nextScale;
      _offset = _clampOffset(nextOffset, nextScale, paneSize);
    });
  }

  void _handleDoubleTap(Size boxSize) {
    if ((_scale - 1.0).abs() > 0.05) {
      setState(() {
        _scale = 1.0;
        _offset = Offset.zero;
      });
    } else {
      _zoomAround(_doubleTapPos, 2.0, boxSize);
    }
  }

  void _handlePointerSignal(PointerSignalEvent event, Size boxSize) {
    if (event is PointerScrollEvent) {
      final dy = event.scrollDelta.dy;
      if (dy.abs() < 1e-3) return;
      final factor = math.exp(-dy * 0.0018);
      _zoomAround(event.localPosition, _scale * factor, boxSize);
    }
  }

  void _setHoldingOriginal(bool value) {
    if (_effectiveSbs && value) return;
    if (_holdingOriginal == value) return;
    setState(() => _holdingOriginal = value);
    widget.onCompareOriginalChanged?.call(value);
  }

  ui.Image? get _activeImage {
    if (widget.residualLightImage != null) {
      return widget.residualLightImage;
    }
    if (_holdingOriginal) {
      return widget.originalImage ?? widget.gradedImage;
    }
    if (widget.isEyedropper) {
      return widget.eyedropperImage ?? widget.gradedImage ?? widget.originalImage;
    }
    return widget.gradedImage;
  }

  double _distanceOutsideBox(Offset pos, Size boxSize) {
    final dx = pos.dx < 0.0 ? -pos.dx : (pos.dx > boxSize.width ? pos.dx - boxSize.width : 0.0);
    final dy = pos.dy < 0.0 ? -pos.dy : (pos.dy > boxSize.height ? pos.dy - boxSize.height : 0.0);
    return math.sqrt(dx * dx + dy * dy);
  }

  void _triggerEyedropperDragCancel() {
    if (_eyedropperDragCancelled) return;
    _dragCancelGuard.disarm();
    _eyedropperDragCancelled = true;
    _eyedropperLoupeNotifier.value = null;
    HapticFeedback.lightImpact();
    widget.onCancelEyedropperDrag?.call();
  }

  void _sampleEyedropper(Offset localPos, Size boxSize, {required bool commit}) {
    final img = _activeImage;
    final center = Offset(boxSize.width * 0.5, boxSize.height * 0.5);
    final effOff = _clampOffset(_offset, _scale, boxSize, overrideImg: img);
    final unzoomedLocal = (localPos - center - effOff) / _scale + center;

    double normX = (unzoomedLocal.dx / math.max(boxSize.width, 1.0)).clamp(0.0, 1.0);
    double normY = (unzoomedLocal.dy / math.max(boxSize.height, 1.0)).clamp(0.0, 1.0);
    if (img != null && img.width > 0 && img.height > 0) {
      final r = _fittedImageRect(boxSize, img);
      normX = ((unzoomedLocal.dx - r.left) / math.max(r.width, 1.0)).clamp(0.0, 1.0);
      normY = ((unzoomedLocal.dy - r.top) / math.max(r.height, 1.0)).clamp(0.0, 1.0);
    }

    _eyedropperLoupeNotifier.value =
        commit ? null : (localPos: localPos, normX: normX, normY: normY);
    widget.onSampleEyedropper?.call(normX, normY, commit: commit);
  }

  Widget _buildSinglePaneContent(
    Size paneSize,
    ui.Image img, {
    ui.Image? roiImg,
    Rect? roiNorm,
  }) {
    final effectiveOffset = _clampOffset(_offset, _scale, paneSize, overrideImg: img);
    final baseRect = _fittedImageRect(paneSize, img);
    return ClipRect(
      child: Transform(
        alignment: Alignment.center,
        transform: Matrix4.identity()
          ..translateByDouble(effectiveOffset.dx, effectiveOffset.dy, 0.0, 1.0)
          ..scaleByDouble(_scale, _scale, 1.0, 1.0),
        child: SizedBox.expand(
          child: Stack(
            fit: StackFit.expand,
            children: [
              if (!baseRect.isEmpty)
                Positioned.fromRect(
                  rect: baseRect,
                  child: RawImage(
                    image: img,
                    fit: BoxFit.fill,
                    filterQuality: _isViewportDragging ? FilterQuality.low : FilterQuality.medium,
                  ),
                )
              else
                RawImage(
                  image: img,
                  fit: BoxFit.contain,
                  filterQuality: _isViewportDragging ? FilterQuality.low : FilterQuality.medium,
                ),
              if (roiImg != null && roiNorm != null && !baseRect.isEmpty)
                Positioned(
                  left: baseRect.left + roiNorm.left * baseRect.width,
                  top: baseRect.top + roiNorm.top * baseRect.height,
                  width: roiNorm.width * baseRect.width,
                  height: roiNorm.height * baseRect.height,
                  child: RawImage(
                    image: roiImg,
                    fit: BoxFit.fill,
                    filterQuality: FilterQuality.medium,
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final img = _activeImage;

    return LayoutBuilder(
      builder: (context, constraints) {
        final boxSize = Size(constraints.maxWidth, constraints.maxHeight);
        final verticalSbs = _useVerticalSbs(context);
        final paneSize = _activePaneSize(boxSize, verticalSbs: verticalSbs);
        final layoutRemapped = _syncZoomForLayoutChange(paneSize, img);
        final dpr = MediaQuery.devicePixelRatioOf(context);
        _notifyViewportSpec(boxSize, dpr, immediate: _lastViewportKey == null || layoutRemapped);
        final center = Offset(paneSize.width * 0.5, paneSize.height * 0.5);
        final isShowingResidual =
            widget.residualLightImage != null || widget.residualLightBadge != null;
        final gradRoiNorm =
            (!widget.isEyedropper && !isShowingResidual) ? widget.roiNormRect : null;
        final origRoiNorm =
            (!widget.isEyedropper && !isShowingResidual) ? widget.originalRoiNormRect : null;
        final gradRoiImg = (!_holdingOriginal && !widget.isEyedropper && !isShowingResidual)
            ? widget.roiImage
            : null;
        final origRoiImg =
            (!widget.isEyedropper && !isShowingResidual) ? widget.originalRoiImage : null;
        final singleRoiImg = _holdingOriginal
            ? origRoiImg
            : (widget.isEyedropper && !isShowingResidual
                ? widget.eyedropperRoiImage
                : gradRoiImg);
        final singleRoiNorm = _holdingOriginal
            ? origRoiNorm
            : (widget.isEyedropper && !isShowingResidual
                ? widget.eyedropperRoiNormRect
                : gradRoiNorm);

        final Widget content;
        if (_effectiveSbs) {
          final origImg = widget.originalImage!;
          final rightImg = widget.residualLightImage ?? widget.gradedImage!;
          final String? rightTagLabel =
              (isShowingResidual && widget.residualLightBadge != null)
                  ? widget.residualLightBadge!
                  : null;
          final origPane = Expanded(
            child: Stack(
              fit: StackFit.expand,
              children: [
                _buildSinglePaneContent(
                  paneSize,
                  origImg,
                  roiImg: origRoiImg,
                  roiNorm: origRoiNorm,
                ),
              ],
            ),
          );
          final previewPane = Expanded(
            child: Stack(
              fit: StackFit.expand,
              children: [
                _buildSinglePaneContent(
                  paneSize,
                  rightImg,
                  roiImg: gradRoiImg,
                  roiNorm: gradRoiNorm,
                ),
                if (rightTagLabel != null)
                  Positioned(
                    bottom: 10,
                    right: 10,
                    child: _MiniCornerTag(label: rightTagLabel),
                  ),
              ],
            ),
          );
          content = verticalSbs
              ? Column(
                  key: const ValueKey<String>('sbs_split_column'),
                  children: [
                    origPane,
                    Container(
                      height: 1.5,
                      color: theme.dividerColor.withValues(alpha: 0.9),
                    ),
                    previewPane,
                  ],
                )
              : Row(
                  key: const ValueKey<String>('sbs_split_row'),
                  children: [
                    origPane,
                    Container(
                      width: 1.5,
                      color: theme.dividerColor.withValues(alpha: 0.9),
                    ),
                    previewPane,
                  ],
                );
        } else if (img != null) {
          content = _buildSinglePaneContent(
            boxSize,
            img,
            roiImg: singleRoiImg,
            roiNorm: singleRoiNorm,
          );
        } else {
          content = Center(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Icon(Icons.photo_outlined, size: 48),
                const SizedBox(height: 8),
                Text(widget.placeholderTitle, style: theme.textTheme.bodyMedium),
                if (widget.errorText != null) ...[
                  const SizedBox(height: 6),
                  Text(widget.errorText!, style: theme.textTheme.bodySmall),
                ],
              ],
            ),
          );
        }

        return Listener(
          behavior: HitTestBehavior.opaque,
          onPointerSignal: (event) => _handlePointerSignal(event, boxSize),
          child: Stack(
            fit: StackFit.expand,
            children: [
              if (widget.isEyedropper)
                Listener(
                  behavior: HitTestBehavior.translucent,
                  onPointerDown: (e) {
                    // Right-click anywhere in preview cancels active eyedropper
                    if ((e.buttons & kSecondaryMouseButton) != 0) {
                      _dragCancelGuard.disarm();
                      _eyedropperLoupeNotifier.value = null;
                      _eyedropperDragCancelled = true;
                      widget.onCancelEyedropper?.call();
                    }
                  },
                  onPointerMove: (e) {
                    if (!_eyedropperDragCancelled &&
                        _eyedropperLoupeNotifier.value != null &&
                        _distanceOutsideBox(e.localPosition, boxSize) > 110.0) {
                      _triggerEyedropperDragCancel();
                    }
                  },
                  child: GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onPanStart: (d) {
                      _eyedropperDragCancelled = false;
                      _dragCancelGuard.arm(_triggerEyedropperDragCancel);
                      _sampleEyedropper(d.localPosition, boxSize, commit: false);
                    },
                    onPanUpdate: (d) {
                      if (_eyedropperDragCancelled) return;
                      if (_distanceOutsideBox(d.localPosition, boxSize) > 110.0) {
                        _triggerEyedropperDragCancel();
                        return;
                      }
                      _sampleEyedropper(d.localPosition, boxSize, commit: false);
                    },
                    onPanEnd: (_) {
                      _dragCancelGuard.disarm();
                      if (_eyedropperDragCancelled) {
                        _eyedropperDragCancelled = false;
                        return;
                      }
                      final pos = _eyedropperLoupeNotifier.value?.localPos ?? center;
                      _sampleEyedropper(pos, boxSize, commit: true);
                    },
                    onPanCancel: () {
                      _dragCancelGuard.disarm();
                      if (!_eyedropperDragCancelled) {
                        _eyedropperLoupeNotifier.value = null;
                        widget.onCancelEyedropperDrag?.call();
                      }
                      _eyedropperDragCancelled = false;
                    },
                    onTapUp: (d) => _sampleEyedropper(d.localPosition, boxSize, commit: true),
                    child: content,
                  ),
                )
              else
                Listener(
                  behavior: HitTestBehavior.translucent,
                  onPointerDown: (e) {
                    if ((e.buttons & kSecondaryMouseButton) != 0) {
                      if (_activeScalePointers.isNotEmpty) {
                        _cancelScaleSession();
                        _activeScalePointers.add(e.pointer);
                      } else if (!_effectiveSbs &&
                          (e.buttons & kPrimaryMouseButton) == 0 &&
                          _secondaryOriginalPointer == null) {
                        _secondaryOriginalPointer = e.pointer;
                        _setHoldingOriginal(true);
                      }
                      return;
                    }
                    if (_activeScalePointers.isEmpty) {
                      _sessionOriginScale = _scale;
                      _sessionOriginOffset = _offset;
                      _sessionScaleCancelled = false;
                    }
                    _activeScalePointers.add(e.pointer);
                  },
                  onPointerMove: (e) {
                    if (_activeScalePointers.isNotEmpty &&
                        !_sessionScaleCancelled &&
                        (e.buttons & kSecondaryMouseButton) != 0) {
                      _cancelScaleSession();
                    }
                  },
                  onPointerUp: (e) {
                    if (e.pointer == _secondaryOriginalPointer) {
                      _secondaryOriginalPointer = null;
                      if (!_effectiveSbs) _setHoldingOriginal(false);
                      return;
                    }
                    _activeScalePointers.remove(e.pointer);
                    if (_activeScalePointers.isEmpty) {
                      _sessionOriginScale = null;
                      _sessionOriginOffset = null;
                      _sessionScaleCancelled = false;
                      _scaleDragCancelled = false;
                      _dragCancelGuard.disarm();
                      _finishViewportDragging(boxSize, dpr);
                    }
                  },
                  onPointerCancel: (e) {
                    if (e.pointer == _secondaryOriginalPointer) {
                      _secondaryOriginalPointer = null;
                      if (!_effectiveSbs) _setHoldingOriginal(false);
                      return;
                    }
                    _activeScalePointers.remove(e.pointer);
                    if (_activeScalePointers.isEmpty) {
                      _sessionOriginScale = null;
                      _sessionOriginOffset = null;
                      _sessionScaleCancelled = false;
                      _scaleDragCancelled = false;
                      _dragCancelGuard.disarm();
                      _finishViewportDragging(boxSize, dpr);
                    }
                  },
                  child: RawGestureDetector(
                    behavior: HitTestBehavior.opaque,
                    gestures: <Type, GestureRecognizerFactory>{
                      TapGestureRecognizer:
                          GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
                        () => TapGestureRecognizer(debugOwner: this),
                        (r) => r.onTap = widget.onSingleTap,
                      ),
                      DoubleTapGestureRecognizer:
                          GestureRecognizerFactoryWithHandlers<DoubleTapGestureRecognizer>(
                        () => DoubleTapGestureRecognizer(debugOwner: this),
                        (r) {
                          r.onDoubleTapDown = (d) => _doubleTapPos = d.localPosition;
                          r.onDoubleTap = () => _handleDoubleTap(boxSize);
                        },
                      ),
                      LongPressGestureRecognizer:
                          GestureRecognizerFactoryWithHandlers<LongPressGestureRecognizer>(
                        () => LongPressGestureRecognizer(
                          duration: kAppLongPressDuration,
                          debugOwner: this,
                        ),
                        (r) {
                          r.onLongPressStart = (_) {
                            if (!_effectiveSbs) _setHoldingOriginal(true);
                          };
                          r.onLongPressEnd = (_) {
                            if (!_effectiveSbs) _setHoldingOriginal(false);
                          };
                          r.onLongPressUp = () {
                            if (!_effectiveSbs) _setHoldingOriginal(false);
                          };
                          r.onLongPressCancel = () {
                            if (!_effectiveSbs) _setHoldingOriginal(false);
                          };
                        },
                      ),
                      ScaleGestureRecognizer:
                          GestureRecognizerFactoryWithHandlers<ScaleGestureRecognizer>(
                        () => ScaleGestureRecognizer(debugOwner: this),
                        (r) {
                          r.onStart = (d) {
                            if (_sessionScaleCancelled || _secondaryOriginalPointer != null) {
                              return;
                            }
                            _scaleDragCancelled = false;
                            _startScale = _scale;
                            _startFocal = d.localFocalPoint;
                            _startOffset = _offset;
                            _dragCancelGuard.arm(_cancelScaleSession);
                            _setViewportDragging(true);
                          };
                          r.onUpdate = (d) {
                            if (_holdingOriginal ||
                                _scaleDragCancelled ||
                                _sessionScaleCancelled ||
                                _secondaryOriginalPointer != null) {
                              return;
                            }
                            final nextScale = (_startScale * d.scale).clamp(0.1, 16.0);
                            final focalDelta = d.localFocalPoint - _startFocal;
                            final boxCenter =
                                Offset(boxSize.width * 0.5, boxSize.height * 0.5);
                            final relStart = _effectiveSbs
                                ? (verticalSbs
                                    ? Offset(
                                        _startFocal.dx - boxCenter.dx,
                                        (_startFocal.dy - boxCenter.dy) * 0.5,
                                      )
                                    : Offset(
                                        (_startFocal.dx - boxCenter.dx) * 0.5,
                                        _startFocal.dy - boxCenter.dy,
                                      ))
                                : (_startFocal - boxCenter);
                            final ratio = nextScale / _startScale;
                            final candidate =
                                relStart - (relStart - _startOffset) * ratio + focalDelta;
                            setState(() {
                              _scale = nextScale;
                              _offset = _clampOffset(candidate, nextScale, paneSize);
                            });
                          };
                          r.onEnd = (_) {
                            if (_activeScalePointers.isEmpty) {
                              _dragCancelGuard.disarm();
                              _scaleDragCancelled = false;
                              _finishViewportDragging(boxSize, dpr);
                            }
                          };
                        },
                      ),
                    },
                    child: content,
                  ),
                ),

              // High-FPS enlarged 2x magnified eyedropper loupe with 1px center crosshair.
              // Desktop/landscape: bottom-left; Portrait: top-left.
              if (widget.isEyedropper && img != null)
                Positioned(
                  left: 14,
                  top: widget.isPortrait ? 14 : null,
                  bottom: widget.isPortrait ? null : 14,
                  child: IgnorePointer(
                    child: RepaintBoundary(
                      child: ValueListenableBuilder<({Offset localPos, double normX, double normY})?>(
                        valueListenable: _eyedropperLoupeNotifier,
                        builder: (context, sample, _) {
                          if (sample == null) return const SizedBox.shrink();
                          final baseRect = _fittedImageRect(boxSize, img);
                          final displayPxPerImgPx = baseRect.width > 0 && img.width > 0
                              ? (baseRect.width * _scale) / img.width
                              : _scale;
                          final loupeScale = displayPxPerImgPx * 2.0;
                          Widget buildLoupe(double? liveNm) {
                            final ringColor = liveNm != null
                                ? wavelengthToColor(liveNm)
                                : theme.colorScheme.primary;
                            return Container(
                              width: 112,
                              height: 112,
                              decoration: BoxDecoration(
                                shape: BoxShape.circle,
                                boxShadow: [
                                  BoxShadow(
                                    color: Colors.black.withValues(alpha: 0.45),
                                    blurRadius: 10,
                                    offset: const Offset(0, 3),
                                  ),
                                ],
                              ),
                              child: CustomPaint(
                                painter: _EyedropperLoupePainter(
                                  image: img,
                                  normX: sample.normX,
                                  normY: sample.normY,
                                  loupeScale: loupeScale,
                                  dpr: dpr,
                                  ringColor: ringColor,
                                ),
                              ),
                            );
                          }
                          final nmListenable = widget.eyedropperNmListenable;
                          if (nmListenable != null) {
                            return ValueListenableBuilder<double?>(
                              valueListenable: nmListenable,
                              builder: (_, liveNm, __) => buildLoupe(liveNm ?? widget.eyedropperNm),
                            );
                          }
                          return buildLoupe(widget.eyedropperNm);
                        },
                      ),
                    ),
                  ),
                ),

              // Corner controls & status badges (top-left in landscape; bottom-left in portrait)
              Positioned(
                top: widget.isPortrait ? null : 12,
                bottom: widget.isPortrait ? 12 : null,
                left: 12,
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    if (isShowingResidual && widget.residualLightBadge != null)
                      _BadgeChip(
                        icon: Icons.visibility_outlined,
                        label: widget.residualLightBadge!,
                      )
                    else if (widget.isEyedropper)
                      widget.eyedropperNmListenable != null
                          ? ValueListenableBuilder<double?>(
                              valueListenable: widget.eyedropperNmListenable!,
                              builder: (_, liveNm, __) {
                                final nm = liveNm ?? widget.eyedropperNm;
                                return _BadgeChip(
                                  icon: Icons.colorize,
                                  label: nm != null
                                      ? '${nm.round()} nm'
                                      : widget.eyedropperHintLabel,
                                );
                              },
                            )
                          : _BadgeChip(
                              icon: Icons.colorize,
                              label: widget.eyedropperNm != null
                                  ? '${widget.eyedropperNm!.round()} nm'
                                  : widget.eyedropperHintLabel,
                            )
                    else ...[
                      Tooltip(
                        message: widget.sbsCompareLabel,
                        child: Material(
                          color: Colors.transparent,
                          child: InkWell(
                            key: const ValueKey<String>('sbs_compare_btn'),
                            borderRadius: BorderRadius.circular(8),
                            onTap: (widget.originalImage != null && widget.gradedImage != null)
                                ? () {
                                    final nextSbs = !_isSbsCompare;
                                    final oldPane = _paneSizeFor(
                                      boxSize,
                                      sbs: _effectiveSbs,
                                      verticalSbs: verticalSbs,
                                    );
                                    final nextEffectiveSbs = nextSbs &&
                                        !widget.isEyedropper &&
                                        widget.originalImage != null &&
                                        (widget.gradedImage != null ||
                                            widget.residualLightImage != null);
                                    final newPane = _paneSizeFor(
                                      boxSize,
                                      sbs: nextEffectiveSbs,
                                      verticalSbs: verticalSbs,
                                    );
                                    double nextScale = _scale;
                                    Offset nextOffset = _offset;
                                    final activeImg = widget.residualLightImage ??
                                        widget.gradedImage ??
                                        widget.originalImage;
                                    Rect? nextLayoutBase;
                                    if (activeImg != null &&
                                        oldPane.width > 1.0 &&
                                        oldPane.height > 1.0 &&
                                        newPane.width > 1.0 &&
                                        newPane.height > 1.0) {
                                      final oldBase = _fittedImageRect(oldPane, activeImg);
                                      final newBase = _fittedImageRect(newPane, activeImg);
                                      nextLayoutBase = newBase;
                                      final oldEffOffset = _clampOffset(
                                        _offset,
                                        _scale,
                                        oldPane,
                                        overrideImg: activeImg,
                                      );
                                      final oldDisplayW = oldBase.width * _scale;
                                      final oldDisplayH = oldBase.height * _scale;
                                      if (oldDisplayW > 1e-3 &&
                                          oldDisplayH > 1e-3 &&
                                          newBase.width > 1e-3 &&
                                          newBase.height > 1e-3) {
                                        nextScale = (oldDisplayW / newBase.width)
                                            .clamp(0.1, 16.0)
                                            .toDouble();
                                        final ratioX =
                                            (newBase.width * nextScale) / oldDisplayW;
                                        final ratioY =
                                            (newBase.height * nextScale) / oldDisplayH;
                                        nextOffset = _clampOffset(
                                          Offset(
                                            oldEffOffset.dx * ratioX,
                                            oldEffOffset.dy * ratioY,
                                          ),
                                          nextScale,
                                          newPane,
                                          overrideImg: activeImg,
                                        );
                                      }
                                    }
                                    setState(() {
                                      _isSbsCompare = nextSbs;
                                      _scale = nextScale;
                                      _offset = nextOffset;
                                      if (nextLayoutBase != null) {
                                        _lastLayoutPaneSize = newPane;
                                        _lastLayoutBaseRect = nextLayoutBase;
                                      }
                                      if (_isSbsCompare && _holdingOriginal) {
                                        _holdingOriginal = false;
                                        widget.onCompareOriginalChanged?.call(false);
                                      }
                                    });
                                    widget.onSbsChanged?.call(nextSbs);
                                    _notifyViewportSpec(boxSize, dpr, immediate: true);
                                  }
                                : null,
                            child: Container(
                              padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
                              decoration: BoxDecoration(
                                color: _isSbsCompare
                                    ? theme.colorScheme.primary.withValues(alpha: 0.24)
                                    : theme.cardColor.withValues(alpha: 0.86),
                                borderRadius: BorderRadius.circular(8),
                                border: Border.all(
                                  color: _isSbsCompare
                                      ? theme.colorScheme.primary
                                      : theme.dividerColor,
                                ),
                              ),
                              child: Icon(
                                verticalSbs
                                    ? Icons.horizontal_split_outlined
                                    : Icons.vertical_split_outlined,
                                size: 16,
                                color: _isSbsCompare ? theme.colorScheme.primary : null,
                              ),
                            ),
                          ),
                        ),
                      ),
                      if (!_holdingOriginal && !_effectiveSbs && (_scale - 1.0).abs() > 0.02) ...[
                        const SizedBox(width: 8),
                        GestureDetector(
                          onTap: resetZoom,
                          child: _BadgeChip(
                            icon: _scale < 1.0 ? Icons.zoom_out : Icons.zoom_in,
                            label: '${(_scale * 100).round()}%',
                          ),
                        ),
                      ],
                    ],
                  ],
                ),
              ),
            ],
          ),
        );
      },
    );
  }
}

class _MiniCornerTag extends StatelessWidget {
  const _MiniCornerTag({required this.label});
  final String label;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return IgnorePointer(
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 3),
        decoration: BoxDecoration(
          color: theme.cardColor.withValues(alpha: 0.78),
          borderRadius: BorderRadius.circular(5),
          border: Border.all(color: theme.dividerColor.withValues(alpha: 0.7)),
        ),
        child: Text(label, style: theme.textTheme.bodySmall?.copyWith(fontSize: 10.5)),
      ),
    );
  }
}

class _BadgeChip extends StatelessWidget {
  const _BadgeChip({required this.icon, required this.label});

  final IconData icon;
  final String label;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      decoration: BoxDecoration(
        color: theme.cardColor.withValues(alpha: 0.86),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: theme.dividerColor),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(icon, size: 15),
          const SizedBox(width: 6),
          Text(label, style: theme.textTheme.bodySmall),
        ],
      ),
    );
  }
}

class _EyedropperLoupePainter extends CustomPainter {
  const _EyedropperLoupePainter({
    required this.image,
    required this.normX,
    required this.normY,
    required this.loupeScale,
    required this.dpr,
    required this.ringColor,
  });

  final ui.Image image;
  final double normX;
  final double normY;
  final double loupeScale;
  final double dpr;
  final Color ringColor;

  @override
  void paint(Canvas canvas, Size size) {
    final radius = math.min(size.width, size.height) * 0.5;
    final center = Offset(size.width * 0.5, size.height * 0.5);
    final clipPath = Path()..addOval(Rect.fromCircle(center: center, radius: radius - 1.5));

    canvas.save();
    canvas.clipPath(clipPath);
    canvas.drawRect(Offset.zero & size, Paint()..color = const Color(0xFF101010));

    final effScale = math.max(loupeScale, 0.25);
    final imgCenterX = normX.clamp(0.0, 1.0) * image.width;
    final imgCenterY = normY.clamp(0.0, 1.0) * image.height;
    final halfSrcW = (size.width * 0.5) / effScale;
    final halfSrcH = (size.height * 0.5) / effScale;

    final srcRect = Rect.fromLTRB(
      imgCenterX - halfSrcW,
      imgCenterY - halfSrcH,
      imgCenterX + halfSrcW,
      imgCenterY + halfSrcH,
    );
    final dstRect = Offset.zero & size;
    canvas.drawImageRect(
      image,
      srcRect,
      dstRect,
      Paint()..filterQuality = FilterQuality.none,
    );

    // 1-pixel-wide precision center crosshair (dark subtle outline + crisp 1px bright center)
    final px1 = 1.0 / math.max(dpr, 1.0);
    final darkCross = Paint()
      ..color = Colors.black.withValues(alpha: 0.65)
      ..strokeWidth = px1 * 3.0;
    final lightCross = Paint()
      ..color = Colors.white.withValues(alpha: 0.92)
      ..strokeWidth = px1;

    canvas.drawLine(Offset(0, center.dy), Offset(size.width, center.dy), darkCross);
    canvas.drawLine(Offset(center.dx, 0), Offset(center.dx, size.height), darkCross);
    canvas.drawLine(Offset(0, center.dy), Offset(size.width, center.dy), lightCross);
    canvas.drawLine(Offset(center.dx, 0), Offset(center.dx, size.height), lightCross);
    canvas.restore();

    // Crisp outer ring colored by sampled wavelength
    canvas.drawCircle(
      center,
      radius - 1.8,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3.2
        ..color = ringColor,
    );
  }

  @override
  bool shouldRepaint(covariant _EyedropperLoupePainter oldDelegate) =>
      oldDelegate.image != image ||
      oldDelegate.normX != normX ||
      oldDelegate.normY != normY ||
      oldDelegate.loupeScale != loupeScale ||
      oldDelegate.ringColor != ringColor ||
      oldDelegate.dpr != dpr;
}

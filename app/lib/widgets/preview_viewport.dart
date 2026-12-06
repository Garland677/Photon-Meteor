import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../models/curve_math.dart';
import '../services/photon_bridge.dart';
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
    this.onSampleEyedropper,
    this.onCancelEyedropperDrag,
    this.onCompareOriginalChanged,
    this.onSbsChanged,
    this.onSingleTap,
    this.onViewportChanged,
  });

  final ui.Image? gradedImage;
  final ui.Image? originalImage;
  final ui.Image? originalRoiImage;
  final Rect? originalRoiNormRect;
  final ui.Image? eyedropperImage;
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
  final void Function(double normX, double normY, {required bool commit})? onSampleEyedropper;
  final VoidCallback? onCancelEyedropperDrag;
  final ValueChanged<bool>? onCompareOriginalChanged;
  final ValueChanged<bool>? onSbsChanged;
  final VoidCallback? onSingleTap;
  final ValueChanged<ViewportRenderSpec>? onViewportChanged;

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
  Offset? _eyedropperLocalPos;
  Timer? _viewportDebounce;
  String? _lastViewportKey;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();
  bool _scaleDragCancelled = false;
  bool _eyedropperDragCancelled = false;
  final Set<int> _activeScalePointers = <int>{};
  double? _sessionOriginScale;
  Offset? _sessionOriginOffset;
  bool _sessionScaleCancelled = false;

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
  }

  double get currentScale => _scale;
  Offset get currentOffset => _offset;
  bool get isShowingOriginal => _holdingOriginal;
  bool get isSbsCompare => _isSbsCompare;

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    _viewportDebounce?.cancel();
    super.dispose();
  }

  bool get _effectiveSbs =>
      _isSbsCompare &&
      !widget.isEyedropper &&
      widget.originalImage != null &&
      widget.gradedImage != null;

  Size _activePaneSize(Size boxSize) =>
      _effectiveSbs ? Size(math.max(1.0, (boxSize.width - 1.5) * 0.5), boxSize.height) : boxSize;

  Offset _toPaneLocal(Offset rawLocal, Size boxSize) {
    if (!_effectiveSbs) return rawLocal;
    final halfW = math.max(1.0, (boxSize.width - 1.5) * 0.5);
    if (rawLocal.dx > halfW + 1.5) {
      return Offset(rawLocal.dx - (halfW + 1.5), rawLocal.dy);
    }
    return Offset(rawLocal.dx.clamp(0.0, halfW), rawLocal.dy);
  }

  void _notifyViewportSpec(Size boxSize, double dpr, {bool immediate = false}) {
    final cb = widget.onViewportChanged;
    if (cb == null || boxSize.width <= 1 || boxSize.height <= 1) return;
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
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) cb(spec);
      });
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

  Offset _clampOffset(Offset candidate, double scale, Size paneSize, {ui.Image? overrideImg}) {
    if (scale <= 1.001) return Offset.zero;
    final activeImg = overrideImg ?? _activeImage;
    final baseRect = activeImg != null
        ? _fittedImageRect(paneSize, activeImg)
        : Offset.zero & paneSize;
    final scaledW = baseRect.width * scale;
    final scaledH = baseRect.height * scale;
    final maxX = math.max(0.0, (scaledW - paneSize.width) * 0.5);
    final maxY = math.max(0.0, (scaledH - paneSize.height) * 0.5);
    return Offset(
      candidate.dx.clamp(-maxX, maxX),
      candidate.dy.clamp(-maxY, maxY),
    );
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
    if (_holdingOriginal) {
      return widget.originalImage ?? widget.gradedImage;
    }
    if (widget.isEyedropper) {
      return widget.eyedropperImage ?? widget.originalImage ?? widget.gradedImage;
    }
    return widget.gradedImage;
  }

  void _sampleEyedropper(Offset localPos, Size boxSize, {required bool commit}) {
    final img = _activeImage;
    final center = Offset(boxSize.width * 0.5, boxSize.height * 0.5);
    final unzoomedLocal = (localPos - center - _offset) / _scale + center;

    double normX = (unzoomedLocal.dx / math.max(boxSize.width, 1.0)).clamp(0.0, 1.0);
    double normY = (unzoomedLocal.dy / math.max(boxSize.height, 1.0)).clamp(0.0, 1.0);
    if (img != null && img.width > 0 && img.height > 0) {
      final r = _fittedImageRect(boxSize, img);
      normX = ((unzoomedLocal.dx - r.left) / math.max(r.width, 1.0)).clamp(0.0, 1.0);
      normY = ((unzoomedLocal.dy - r.top) / math.max(r.height, 1.0)).clamp(0.0, 1.0);
    }

    setState(() => _eyedropperLocalPos = commit ? null : localPos);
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
                    filterQuality: FilterQuality.medium,
                  ),
                )
              else
                RawImage(
                  image: img,
                  fit: BoxFit.contain,
                  filterQuality: FilterQuality.medium,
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
        final paneSize = _activePaneSize(boxSize);
        final dpr = MediaQuery.devicePixelRatioOf(context);
        _notifyViewportSpec(boxSize, dpr, immediate: _lastViewportKey == null);
        final center = Offset(paneSize.width * 0.5, paneSize.height * 0.5);
        final gradRoiNorm = !widget.isEyedropper ? widget.roiNormRect : null;
        final origRoiNorm = !widget.isEyedropper ? widget.originalRoiNormRect : null;
        final gradRoiImg = (!_holdingOriginal && !widget.isEyedropper) ? widget.roiImage : null;
        final origRoiImg = !widget.isEyedropper ? widget.originalRoiImage : null;
        final singleRoiImg = _holdingOriginal ? origRoiImg : gradRoiImg;
        final singleRoiNorm = _holdingOriginal ? origRoiNorm : gradRoiNorm;

        final Widget content;
        if (_effectiveSbs) {
          final origImg = widget.originalImage!;
          final gradImg = widget.gradedImage!;
          content = Row(
            children: [
              Expanded(
                child: Stack(
                  fit: StackFit.expand,
                  children: [
                    _buildSinglePaneContent(
                      paneSize,
                      origImg,
                      roiImg: origRoiImg,
                      roiNorm: origRoiNorm,
                    ),
                    Positioned(
                      bottom: 10,
                      left: 10,
                      child: _MiniCornerTag(label: widget.sbsOriginalLabel),
                    ),
                  ],
                ),
              ),
              Container(
                width: 1.5,
                color: theme.dividerColor.withValues(alpha: 0.9),
              ),
              Expanded(
                child: Stack(
                  fit: StackFit.expand,
                  children: [
                    _buildSinglePaneContent(
                      paneSize,
                      gradImg,
                      roiImg: gradRoiImg,
                      roiNorm: gradRoiNorm,
                    ),
                    Positioned(
                      bottom: 10,
                      right: 10,
                      child: _MiniCornerTag(label: widget.sbsPreviewLabel),
                    ),
                  ],
                ),
              ),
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
                GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onPanStart: (d) {
                    _eyedropperDragCancelled = false;
                    _dragCancelGuard.arm(() {
                      if (_eyedropperDragCancelled) return;
                      _eyedropperDragCancelled = true;
                      setState(() => _eyedropperLocalPos = null);
                      HapticFeedback.lightImpact();
                      widget.onCancelEyedropperDrag?.call();
                    });
                    _sampleEyedropper(d.localPosition, boxSize, commit: false);
                  },
                  onPanUpdate: (d) {
                    if (_eyedropperDragCancelled) return;
                    _sampleEyedropper(d.localPosition, boxSize, commit: false);
                  },
                  onPanEnd: (_) {
                    _dragCancelGuard.disarm();
                    if (_eyedropperDragCancelled) {
                      _eyedropperDragCancelled = false;
                      return;
                    }
                    final pos = _eyedropperLocalPos ?? center;
                    _sampleEyedropper(pos, boxSize, commit: true);
                  },
                  onPanCancel: () {
                    _dragCancelGuard.disarm();
                    if (!_eyedropperDragCancelled) {
                      setState(() => _eyedropperLocalPos = null);
                      widget.onCancelEyedropperDrag?.call();
                    }
                    _eyedropperDragCancelled = false;
                  },
                  onTapUp: (d) => _sampleEyedropper(d.localPosition, boxSize, commit: true),
                  child: content,
                )
              else
                GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: widget.onSingleTap,
                  onDoubleTapDown: (d) => _doubleTapPos = d.localPosition,
                  onDoubleTap: () => _handleDoubleTap(boxSize),
                  onLongPressStart: (_) {
                    if (!_effectiveSbs) _setHoldingOriginal(true);
                  },
                  onLongPressEnd: (_) {
                    if (!_effectiveSbs) _setHoldingOriginal(false);
                  },
                  onLongPressUp: () {
                    if (!_effectiveSbs) _setHoldingOriginal(false);
                  },
                  onLongPressCancel: () {
                    if (!_effectiveSbs) _setHoldingOriginal(false);
                  },
                  onScaleStart: (d) {
                    if (_sessionScaleCancelled) return;
                    _scaleDragCancelled = false;
                    _startScale = _scale;
                    _startFocal = _toPaneLocal(d.localFocalPoint, boxSize);
                    _startOffset = _offset;
                    _dragCancelGuard.arm(_cancelScaleSession);
                  },
                  onScaleUpdate: (d) {
                    if (_holdingOriginal || _scaleDragCancelled || _sessionScaleCancelled) return;
                    final nextScale = (_startScale * d.scale).clamp(0.1, 16.0);
                    final paneFocal = _toPaneLocal(d.localFocalPoint, boxSize);
                    final focalDelta = paneFocal - _startFocal;
                    final relStart = _startFocal - center;
                    final ratio = nextScale / _startScale;
                    final candidate = relStart - (relStart - _startOffset) * ratio + focalDelta;
                    setState(() {
                      _scale = nextScale;
                      _offset = _clampOffset(candidate, nextScale, paneSize);
                    });
                  },
                  onScaleEnd: (_) {
                    if (_activeScalePointers.isEmpty) {
                      _dragCancelGuard.disarm();
                      _scaleDragCancelled = false;
                    }
                  },
                  child: Listener(
                    behavior: HitTestBehavior.translucent,
                    onPointerDown: (e) {
                      if ((e.buttons & kSecondaryMouseButton) != 0) {
                        if (_activeScalePointers.isNotEmpty) {
                          _cancelScaleSession();
                        }
                        _activeScalePointers.add(e.pointer);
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
                      _activeScalePointers.remove(e.pointer);
                      if (_activeScalePointers.isEmpty) {
                        _sessionOriginScale = null;
                        _sessionOriginOffset = null;
                        _sessionScaleCancelled = false;
                        _scaleDragCancelled = false;
                        _dragCancelGuard.disarm();
                      }
                    },
                    onPointerCancel: (e) {
                      _activeScalePointers.remove(e.pointer);
                      if (_activeScalePointers.isEmpty) {
                        _sessionOriginScale = null;
                        _sessionOriginOffset = null;
                        _sessionScaleCancelled = false;
                        _scaleDragCancelled = false;
                        _dragCancelGuard.disarm();
                      }
                    },
                    child: content,
                  ),
                ),

              // Eyedropper crosshair ring
              if (widget.isEyedropper && _eyedropperLocalPos != null)
                Positioned(
                  left: _eyedropperLocalPos!.dx - 22,
                  top: _eyedropperLocalPos!.dy - 22,
                  child: IgnorePointer(
                    child: Container(
                      width: 44,
                      height: 44,
                      decoration: BoxDecoration(
                        shape: BoxShape.circle,
                        border: Border.all(
                          color: widget.eyedropperNm != null
                              ? wavelengthToColor(widget.eyedropperNm!)
                              : theme.colorScheme.primary,
                          width: 3,
                        ),
                      ),
                    ),
                  ),
                ),

              // Top-left controls & status badges
              Positioned(
                top: 12,
                left: 12,
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    if (widget.isEyedropper)
                      _BadgeChip(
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
                                    setState(() {
                                      _isSbsCompare = nextSbs;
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
                                Icons.vertical_split_outlined,
                                size: 16,
                                color: _isSbsCompare ? theme.colorScheme.primary : null,
                              ),
                            ),
                          ),
                        ),
                      ),
                      if (_holdingOriginal) ...[
                        const SizedBox(width: 8),
                        _BadgeChip(
                          icon: Icons.compare,
                          label: widget.originalBadgeLabel,
                        ),
                      ] else if ((_scale - 1.0).abs() > 0.02) ...[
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

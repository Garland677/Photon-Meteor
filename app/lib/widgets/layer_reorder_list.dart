import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../theme/app_theme.dart';
import 'desktop_drag_cancel_guard.dart';

/// Vertical layer list that reorders items strictly by **header bar screen position**
/// rather than the center of expanded cards, supports dashed borders for filter layers,
/// inverts only the expanded layer's header theme (including its sticky overlay), and keeps
/// the expanded layer's header sticky at the top until the layer card scrolls out of view.
class LayerReorderList<T> extends StatefulWidget {
  const LayerReorderList({
    super.key,
    required this.items,
    required this.scrollController,
    required this.itemId,
    required this.headerBuilder,
    required this.bodyBuilder,
    required this.overlayHeaderBuilder,
    required this.onReorderCommit,
    this.borderColorBuilder,
    this.isDashedBorderBuilder,
    this.expandedItemId,
    this.onDragStateChanged,
    this.padding = const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
  });

  final List<T> items;
  final ScrollController scrollController;
  final String Function(T item) itemId;
  final Widget Function(BuildContext context, T item, int index, Widget dragHandle) headerBuilder;
  final Widget? Function(BuildContext context, T item, int index) bodyBuilder;
  final Widget Function(BuildContext context, T item) overlayHeaderBuilder;
  final ValueChanged<List<T>> onReorderCommit;
  final Color? Function(T item)? borderColorBuilder;
  final bool Function(T item)? isDashedBorderBuilder;
  final String? expandedItemId;
  final ValueChanged<bool>? onDragStateChanged;
  final EdgeInsets padding;

  @override
  State<LayerReorderList<T>> createState() => _LayerReorderListState<T>();
}

class _LayerReorderListState<T> extends State<LayerReorderList<T>> {
  final GlobalKey _listViewportKey = GlobalKey();
  final Map<String, GlobalKey> _headerKeys = {};
  final Map<String, GlobalKey> _cardKeys = {};
  late List<T> _workingItems;

  String? _draggingId;
  OverlayEntry? _overlayEntry;
  Timer? _autoScrollTimer;
  double _dragGlobalY = 0.0;
  double _dragGrabOffsetY = 0.0;
  double _dragLeft = 0.0;
  double _dragWidth = 300.0;
  double _dragHeight = 48.0;
  double _dragStartPointerY = 0.0;
  bool _layoutPendingAfterSwap = false;
  String? _lastDisplacedId;
  double _lastDisplacedOffsetY = 0.0;
  int _swapAnimSerial = 0;
  bool _stickySyncScheduled = false;
  bool _lastStickyVisible = false;
  double _lastStickyTop = 0.0;
  double _lastStickyHeaderHeight = 0.0;
  String? _lastStickyId;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();
  bool _dragCancelled = false;

  @override
  void initState() {
    super.initState();
    _workingItems = List<T>.from(widget.items);
    widget.scrollController.addListener(_onScrollChanged);
  }

  @override
  void didUpdateWidget(covariant LayerReorderList<T> oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.scrollController != widget.scrollController) {
      oldWidget.scrollController.removeListener(_onScrollChanged);
      widget.scrollController.addListener(_onScrollChanged);
    }
    if (_draggingId == null) {
      _workingItems = List<T>.from(widget.items);
      final validIds = _workingItems.map(widget.itemId).toSet();
      _headerKeys.removeWhere((k, _) => !validIds.contains(k));
      _cardKeys.removeWhere((k, _) => !validIds.contains(k));
    }
    if (widget.expandedItemId != oldWidget.expandedItemId) {
      _onScrollChanged();
    }
  }

  @override
  void dispose() {
    widget.scrollController.removeListener(_onScrollChanged);
    _dragCancelGuard.dispose();
    _cleanupDrag();
    super.dispose();
  }

  void _onScrollChanged() {
    if (_stickySyncScheduled || !mounted) return;
    _stickySyncScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _stickySyncScheduled = false;
      if (!mounted) return;
      final m = _computeStickyMetrics();
      if (m.visible != _lastStickyVisible ||
          m.expId != _lastStickyId ||
          (m.top - _lastStickyTop).abs() > 0.5 ||
          (m.headerHeight - _lastStickyHeaderHeight).abs() > 0.5) {
        setState(() {});
      }
    });
  }

  GlobalKey _headerKeyFor(String id) => _headerKeys.putIfAbsent(id, () => GlobalKey());
  GlobalKey _cardKeyFor(String id) => _cardKeys.putIfAbsent(id, () => GlobalKey());

  Rect? _globalRectOf(GlobalKey key) {
    final ctx = key.currentContext;
    if (ctx == null) return null;
    final box = ctx.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize || !box.attached) return null;
    final topLeft = box.localToGlobal(Offset.zero);
    return topLeft & box.size;
  }

  void _startDrag(T item, Offset globalPosition) {
    final id = widget.itemId(item);
    final headerRect = _globalRectOf(_headerKeyFor(id));
    if (headerRect == null) return;

    HapticFeedback.selectionClick();
    _dragCancelled = false;
    _workingItems = List<T>.from(widget.items);
    _draggingId = id;
    _dragStartPointerY = globalPosition.dy;
    _dragGlobalY = globalPosition.dy;
    _dragGrabOffsetY = (globalPosition.dy - headerRect.top).clamp(0.0, headerRect.height);
    _dragLeft = headerRect.left;
    _dragWidth = headerRect.width;
    _dragHeight = headerRect.height;
    _layoutPendingAfterSwap = false;

    _overlayEntry?.remove();
    _overlayEntry = OverlayEntry(
      builder: (overlayCtx) {
        final draggingItem = _workingItems.where((e) => widget.itemId(e) == _draggingId).firstOrNull;
        if (draggingItem == null) return const SizedBox.shrink();
        final topY = _dragGlobalY - _dragGrabOffsetY;
        final theme = Theme.of(overlayCtx);
        final overlayBorder =
            widget.borderColorBuilder?.call(draggingItem) ?? theme.colorScheme.primary;
        final isDashed = widget.isDashedBorderBuilder?.call(draggingItem) ?? false;
        return Positioned(
          left: _dragLeft,
          top: topY,
          width: _dragWidth,
          child: IgnorePointer(
            child: Material(
              elevation: 8,
              borderRadius: BorderRadius.circular(10),
              color: theme.cardColor.withValues(alpha: 0.96),
              child: CustomPaint(
                foregroundPainter: isDashed
                    ? _DashedRRectBorderPainter(
                        color: overlayBorder,
                        strokeWidth: 1.5,
                        radius: 10,
                      )
                    : null,
                child: Container(
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(10),
                    border: isDashed ? null : Border.all(color: overlayBorder, width: 1.5),
                  ),
                  child: widget.overlayHeaderBuilder(overlayCtx, draggingItem),
                ),
              ),
            ),
          ),
        );
      },
    );
    Overlay.of(context, rootOverlay: true).insert(_overlayEntry!);

    _autoScrollTimer?.cancel();
    _autoScrollTimer = Timer.periodic(const Duration(milliseconds: 16), (_) => _tickAutoScroll());
    _dragCancelGuard.arm(() {
      if (_dragCancelled) return;
      _dragCancelled = true;
      HapticFeedback.lightImpact();
      _endDrag(cancelled: true);
    });
    widget.onDragStateChanged?.call(true);
    setState(() {});
  }

  void _updateDrag(Offset globalPosition) {
    if (_dragCancelled || _draggingId == null) return;
    _dragGlobalY = globalPosition.dy;
    _overlayEntry?.markNeedsBuild();
    _checkSwapByHeaderPosition();
  }

  void _tickAutoScroll() {
    if (_draggingId == null || !widget.scrollController.hasClients) return;
    final listRect = _globalRectOf(_listViewportKey);
    if (listRect == null) return;

    const edgeZone = 46.0;
    double delta = 0.0;
    if (_dragGlobalY < listRect.top + edgeZone) {
      final ratio = ((listRect.top + edgeZone) - _dragGlobalY) / edgeZone;
      delta = -7.0 * ratio.clamp(0.15, 1.5);
    } else if (_dragGlobalY > listRect.bottom - edgeZone) {
      final ratio = (_dragGlobalY - (listRect.bottom - edgeZone)) / edgeZone;
      delta = 7.0 * ratio.clamp(0.15, 1.5);
    }
    if (delta.abs() > 0.01) {
      final pos = widget.scrollController.position;
      final next = (pos.pixels + delta).clamp(pos.minScrollExtent, pos.maxScrollExtent);
      if ((next - pos.pixels).abs() > 0.1) {
        widget.scrollController.jumpTo(next);
        _checkSwapByHeaderPosition();
      }
    }
  }

  void _checkSwapByHeaderPosition() {
    if (_draggingId == null || _layoutPendingAfterSwap) return;
    final idx = _workingItems.indexWhere((e) => widget.itemId(e) == _draggingId);
    if (idx < 0) return;

    final dragCenterY = (_dragGlobalY - _dragGrabOffsetY) + _dragHeight * 0.5;
    final movingUp = _dragGlobalY <= _dragStartPointerY;
    final movingDown = _dragGlobalY >= _dragStartPointerY;

    int? swapWith;
    if (idx > 0 && movingUp) {
      final prevId = widget.itemId(_workingItems[idx - 1]);
      final prevRect = _globalRectOf(_headerKeyFor(prevId));
      if (prevRect != null && dragCenterY < prevRect.center.dy) {
        swapWith = idx - 1;
      }
    }
    if (swapWith == null && idx + 1 < _workingItems.length && movingDown) {
      final nextId = widget.itemId(_workingItems[idx + 1]);
      final nextRect = _globalRectOf(_headerKeyFor(nextId));
      if (nextRect != null && dragCenterY > nextRect.center.dy) {
        swapWith = idx + 1;
      }
    }

    if (swapWith != null) {
      final displacedId = widget.itemId(_workingItems[swapWith]);
      _lastDisplacedId = displacedId;
      _lastDisplacedOffsetY = (swapWith < idx ? -1.0 : 1.0) * (_dragHeight + 8.0);
      _swapAnimSerial += 1;

      final moved = _workingItems.removeAt(idx);
      _workingItems.insert(swapWith, moved);
      _dragStartPointerY = _dragGlobalY;
      _layoutPendingAfterSwap = true;
      HapticFeedback.selectionClick();
      setState(() {});
      WidgetsBinding.instance.addPostFrameCallback((_) {
        _layoutPendingAfterSwap = false;
        _overlayEntry?.markNeedsBuild();
      });
    }
  }

  void _endDrag({required bool cancelled}) {
    if (_draggingId == null) return;
    final reordered = cancelled ? List<T>.from(widget.items) : List<T>.from(_workingItems);
    final changed = !cancelled && !_sameOrder(widget.items, reordered);
    _cleanupDrag();
    widget.onDragStateChanged?.call(false);
    if (changed) {
      widget.onReorderCommit(reordered);
    } else {
      _workingItems = List<T>.from(widget.items);
    }
    if (mounted) {
      setState(() {});
    }
  }

  bool _sameOrder(List<T> a, List<T> b) {
    if (a.length != b.length) return false;
    for (var i = 0; i < a.length; i++) {
      if (widget.itemId(a[i]) != widget.itemId(b[i])) return false;
    }
    return true;
  }

  void _cleanupDrag() {
    _dragCancelGuard.disarm();
    _draggingId = null;
    _layoutPendingAfterSwap = false;
    _lastDisplacedId = null;
    _lastDisplacedOffsetY = 0.0;
    _autoScrollTimer?.cancel();
    _autoScrollTimer = null;
    _overlayEntry?.remove();
    _overlayEntry = null;
  }

  Widget _buildDragHandle(T item) => Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: (e) {
          if (_draggingId != null && !_dragCancelled && (e.buttons & kSecondaryMouseButton) != 0) {
            _dragCancelled = true;
            HapticFeedback.lightImpact();
            _endDrag(cancelled: true);
          }
        },
        onPointerMove: (e) {
          if (_draggingId != null && !_dragCancelled && (e.buttons & kSecondaryMouseButton) != 0) {
            _dragCancelled = true;
            HapticFeedback.lightImpact();
            _endDrag(cancelled: true);
          }
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onVerticalDragStart: (d) => _startDrag(item, d.globalPosition),
          onVerticalDragUpdate: (d) => _updateDrag(d.globalPosition),
          onVerticalDragEnd: (_) {
            if (_dragCancelled) {
              _dragCancelled = false;
              return;
            }
            _endDrag(cancelled: false);
          },
          onVerticalDragCancel: () {
            if (_draggingId != null && !_dragCancelled) {
              _dragCancelled = true;
              _endDrag(cancelled: true);
            } else {
              _dragCancelled = false;
            }
          },
          child: const Padding(
            padding: EdgeInsets.all(6),
            child: Icon(Icons.drag_handle, size: 19),
          ),
        ),
      );

  ({bool visible, double top, double headerHeight, String? expId, int idx}) _computeStickyMetrics() {
    if (_draggingId != null || widget.expandedItemId == null || !widget.scrollController.hasClients) {
      return (visible: false, top: 0.0, headerHeight: 0.0, expId: null, idx: -1);
    }
    final expId = widget.expandedItemId!;
    final idx = _workingItems.indexWhere((e) => widget.itemId(e) == expId);
    if (idx < 0) {
      return (visible: false, top: 0.0, headerHeight: 0.0, expId: null, idx: -1);
    }

    final listRect = _globalRectOf(_listViewportKey);
    final cardRect = _globalRectOf(_cardKeyFor(expId));
    final headerRect = _globalRectOf(_headerKeyFor(expId));
    if (listRect == null || cardRect == null || headerRect == null) {
      return (visible: false, top: 0.0, headerHeight: 0.0, expId: null, idx: -1);
    }

    // Only stick when the top of the expanded card has scrolled past the container top,
    // while the card body is still partially inside the viewport.
    if (cardRect.top >= listRect.top || cardRect.bottom <= listRect.top) {
      return (visible: false, top: 0.0, headerHeight: 0.0, expId: null, idx: -1);
    }

    final stickyTop = math.min(0.0, (cardRect.bottom - listRect.top) - headerRect.height);
    return (
      visible: true,
      top: stickyTop,
      headerHeight: headerRect.height,
      expId: expId,
      idx: idx,
    );
  }

  Widget _buildStickyHeaderOverlay(BuildContext context, ThemeData theme) {
    final m = _computeStickyMetrics();
    _lastStickyVisible = m.visible;
    _lastStickyTop = m.top;
    _lastStickyHeaderHeight = m.headerHeight;
    _lastStickyId = m.expId;
    if (!m.visible || m.expId == null || m.idx < 0) {
      return const SizedBox.shrink();
    }
    final expId = m.expId!;
    final idx = m.idx;
    final stickyTop = m.top;
    final item = _workingItems[idx];
    final itemBorderColor = widget.borderColorBuilder?.call(item);
    final isDashed = widget.isDashedBorderBuilder?.call(item) ?? false;
    final isDark = theme.brightness == Brightness.dark;
    final invertedTheme = isDark ? AppTheme.light() : AppTheme.dark();
    final borderColor = itemBorderColor ?? theme.dividerColor;
    final borderWidth = itemBorderColor != null ? 1.45 : 1.0;
    final stickyHeaderBg = isDark ? const Color(0xFFF3F5F8) : const Color(0xFF21242C);

    return ClipRect(
      child: Stack(
        children: [
          Positioned(
            top: stickyTop,
            left: widget.padding.left,
            right: widget.padding.right,
            child: Theme(
              data: invertedTheme,
              child: Builder(
                builder: (hCtx) => CustomPaint(
                  foregroundPainter: isDashed
                      ? _DashedRRectBorderPainter(
                          color: borderColor,
                          strokeWidth: borderWidth,
                          radius: 10,
                        )
                      : null,
                  child: Material(
                    key: ValueKey<String>('sticky_header_$expId'),
                    elevation: 3,
                    color: stickyHeaderBg,
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(10),
                      side: isDashed
                          ? BorderSide.none
                          : BorderSide(color: borderColor, width: borderWidth),
                    ),
                    clipBehavior: Clip.antiAlias,
                    child: widget.headerBuilder(hCtx, item, idx, _buildDragHandle(item)),
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final listView = ListView.builder(
      key: _listViewportKey,
      controller: widget.scrollController,
      padding: widget.padding,
      itemCount: _workingItems.length,
      itemBuilder: (context, idx) {
        final item = _workingItems[idx];
        final id = widget.itemId(item);
        final isDraggingThis = id == _draggingId;
        final dragHandle = _buildDragHandle(item);
        final body = widget.bodyBuilder(context, item, idx);
        final itemBorderColor = widget.borderColorBuilder?.call(item);
        final isDashed = widget.isDashedBorderBuilder?.call(item) ?? false;
        final isDark = theme.brightness == Brightness.dark;
        final showBody = _draggingId == null && body != null;
        final isExpandedHeader = id == widget.expandedItemId && _draggingId == null;
        final invertedTheme = isDark ? AppTheme.light() : AppTheme.dark();
        final expandedHeaderBg =
            isDark ? const Color(0xFFF3F5F8) : const Color(0xFF21242C);
        final effectiveBorderColor = isDraggingThis
            ? theme.colorScheme.primary
            : (itemBorderColor ?? theme.dividerColor);
        final borderWidth = itemBorderColor != null ? 1.45 : 1.0;

        final headerWidget = Theme(
          data: isExpandedHeader ? invertedTheme : theme,
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: isExpandedHeader ? expandedHeaderBg : Colors.transparent,
              borderRadius: isExpandedHeader
                  ? BorderRadius.circular(9.0)
                  : BorderRadius.zero,
            ),
            child: Builder(
              builder: (hCtx) => widget.headerBuilder(hCtx, item, idx, dragHandle),
            ),
          ),
        );

        final card = Opacity(
          opacity: isDraggingThis ? 0.25 : 1.0,
          child: Padding(
            padding: const EdgeInsets.symmetric(vertical: 4),
            child: CustomPaint(
              key: _cardKeyFor(id),
              foregroundPainter: isDashed
                  ? _DashedRRectBorderPainter(
                      color: effectiveBorderColor,
                      strokeWidth: borderWidth,
                      radius: 10,
                    )
                  : null,
              child: Material(
                elevation: 0,
                color: isDark
                    ? const Color(0xFF21242C).withValues(alpha: 0.90)
                    : const Color(0xFFF3F5F8).withValues(alpha: 0.92),
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(10),
                  side: isDashed
                      ? BorderSide.none
                      : BorderSide(color: effectiveBorderColor, width: borderWidth),
                ),
                clipBehavior: Clip.antiAlias,
                child: Column(
                  children: [
                    KeyedSubtree(
                      key: _headerKeyFor(id),
                      child: headerWidget,
                    ),
                    AnimatedSize(
                      duration: const Duration(milliseconds: 220),
                      curve: Curves.easeInOutCubic,
                      alignment: Alignment.topCenter,
                      child: showBody
                          ? ClipRect(child: body)
                          : const SizedBox(width: double.infinity, height: 0),
                    ),
                  ],
                ),
              ),
            ),
          ),
        );

        final slideStartY = (_lastDisplacedId == id) ? _lastDisplacedOffsetY : 0.0;
        return TweenAnimationBuilder<double>(
          key: ValueKey('layer_card_${id}_$_swapAnimSerial'),
          tween: Tween<double>(begin: slideStartY, end: 0.0),
          duration: const Duration(milliseconds: 180),
          curve: Curves.easeOutCubic,
          builder: (context, dy, child) =>
              dy.abs() > 0.2 ? Transform.translate(offset: Offset(0, dy), child: child) : child!,
          child: card,
        );
      },
    );

    return Stack(
      children: [
        AnimatedBuilder(
          animation: widget.scrollController,
          builder: (ctx, child) {
            final m = _computeStickyMetrics();
            final clipTop = m.visible ? math.max(0.0, m.top + m.headerHeight) : 0.0;
            if (clipTop <= 0.5) {
              return child!;
            }
            return ClipRect(
              clipper: _StickyListTopClipper(clipTop),
              child: child,
            );
          },
          child: listView,
        ),
        Positioned.fill(
          child: AnimatedBuilder(
            animation: widget.scrollController,
            builder: (ctx, _) => _buildStickyHeaderOverlay(ctx, theme),
          ),
        ),
      ],
    );
  }
}

class _StickyListTopClipper extends CustomClipper<Rect> {
  const _StickyListTopClipper(this.clipTop);

  final double clipTop;

  @override
  Rect getClip(Size size) {
    final top = clipTop.clamp(0.0, size.height);
    return Rect.fromLTRB(0.0, top, size.width, size.height);
  }

  @override
  bool shouldReclip(covariant _StickyListTopClipper oldClipper) =>
      (oldClipper.clipTop - clipTop).abs() > 0.25;
}

class _DashedRRectBorderPainter extends CustomPainter {
  const _DashedRRectBorderPainter({
    required this.color,
    required this.strokeWidth,
    required this.radius,
  });

  final Color color;
  final double strokeWidth;
  final double radius;

  @override
  void paint(Canvas canvas, Size size) {
    final inset = strokeWidth * 0.5;
    final rect = Rect.fromLTWH(
      inset,
      inset,
      math.max(0.0, size.width - strokeWidth),
      math.max(0.0, size.height - strokeWidth),
    );
    final rrect = RRect.fromRectAndRadius(rect, Radius.circular(math.max(0.0, radius - inset)));
    final path = Path()..addRRect(rrect);
    final paint = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = strokeWidth;

    const dashLen = 6.0;
    const gapLen = 4.0;
    for (final metric in path.computeMetrics()) {
      var dist = 0.0;
      while (dist < metric.length) {
        final next = math.min(dist + dashLen, metric.length);
        canvas.drawPath(metric.extractPath(dist, next), paint);
        dist += dashLen + gapLen;
      }
    }
  }

  @override
  bool shouldRepaint(covariant _DashedRRectBorderPainter oldDelegate) =>
      oldDelegate.color != color ||
      oldDelegate.strokeWidth != strokeWidth ||
      oldDelegate.radius != radius;
}

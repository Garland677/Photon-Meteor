import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'desktop_drag_cancel_guard.dart';
import 'glow_assets.dart';

/// Custom immediate-accept drag recognizer for slider thumbs.
/// When [hitTestThumb] returns true on pointer down, it resolves immediately as accepted
/// (no tap/vertical-scroll disambiguation delay) so thumb dragging is always instant and responsive.
/// When [hitTestThumb] returns false (empty groove), it rejects immediately so track taps do not jump
/// and parent scroll views can scroll naturally.
class _ImmediateThumbDragRecognizer extends OneSequenceGestureRecognizer {
  _ImmediateThumbDragRecognizer({super.debugOwner});

  bool Function(Offset localPos, PointerDeviceKind kind)? hitTestThumb;
  void Function(Offset localPos, PointerDeviceKind kind, Duration timeStamp)? onThumbDown;
  void Function(Offset localPos, Offset globalPos, int buttons)? onThumbMove;
  void Function(Offset localPos, Duration timeStamp)? onThumbUp;
  VoidCallback? onThumbCancel;

  int? _activePointer;

  @override
  String get debugDescription => 'immediateThumbDrag';

  @override
  bool isPointerAllowed(PointerDownEvent event) {
    // Only primary mouse button or touch/stylus
    if (event.kind == PointerDeviceKind.mouse &&
        (event.buttons & kPrimaryMouseButton) == 0) {
      return false;
    }
    return super.isPointerAllowed(event);
  }

  @override
  void addAllowedPointer(PointerDownEvent event) {
    if (_activePointer != null) return;
    final hit = hitTestThumb?.call(event.localPosition, event.kind) ?? false;
    if (!hit) {
      // Do not compete in gesture arena when pressing empty track
      return;
    }
    _activePointer = event.pointer;
    startTrackingPointer(event.pointer, event.transform);
    resolve(GestureDisposition.accepted);
    onThumbDown?.call(event.localPosition, event.kind, event.timeStamp);
  }

  @override
  void handleEvent(PointerEvent event) {
    if (event.pointer != _activePointer) return;
    if (event is PointerMoveEvent) {
      onThumbMove?.call(event.localPosition, event.position, event.buttons);
    } else if (event is PointerUpEvent) {
      final pos = event.localPosition;
      final stamp = event.timeStamp;
      stopTrackingPointer(event.pointer);
      _activePointer = null;
      onThumbUp?.call(pos, stamp);
    } else if (event is PointerCancelEvent) {
      stopTrackingPointer(event.pointer);
      _activePointer = null;
      onThumbCancel?.call();
    }
  }

  @override
  void didStopTrackingLastPointer(int pointer) {}

  @override
  void dispose() {
    _activePointer = null;
    super.dispose();
  }
}

/// Shared brushed-alloy thumb & groove painting helpers for consistent industrial look.
class _TactilePaintHelpers {
  static const LinearGradient thumbAlloyGrad = LinearGradient(
    begin: Alignment.topCenter,
    end: Alignment.bottomCenter,
    stops: [0.0, 0.18, 0.52, 0.86, 1.0],
    colors: [
      Color(0xFF585858),
      Color(0xFF3E3E3E),
      Color(0xFF303030),
      Color(0xFF222222),
      Color(0xFF1A1A1A),
    ],
  );

  static void paintGroove({
    required Canvas canvas,
    required double pad,
    required double trackW,
    required double grooveCy,
    required double grooveHalfH,
    required bool isDark,
    required List<Color>? trackGradientColors,
    required bool showCenterMarker,
    double? selectionLeftNorm,
    double? selectionRightNorm,
    double selectionSoftness = 0.0,
  }) {
    final hasGradient = trackGradientColors != null && trackGradientColors.length >= 2;
    final grooveTop = grooveCy - grooveHalfH;
    final grooveBot = grooveCy + grooveHalfH;
    final grooveH = grooveHalfH * 2.0;

    final grooveOuter = Rect.fromLTWH(pad, grooveTop, trackW, grooveH);
    final topRadius = Radius.circular(grooveHalfH);
    final grooveRect = RRect.fromRectAndCorners(
      grooveOuter,
      topLeft: topRadius,
      topRight: topRadius,
      bottomLeft: Radius.zero,
      bottomRight: Radius.zero,
    );

    // Subtle bottom chamfer reflection flush under flat groove bottom
    canvas.drawLine(
      Offset(pad, grooveBot + 0.6),
      Offset(pad + trackW, grooveBot + 0.6),
      Paint()
        ..color = Colors.white.withValues(alpha: isDark ? 0.10 : 0.72)
        ..strokeWidth = 0.8,
    );

    if (hasGradient) {
      canvas.drawRRect(
        grooveRect,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.centerLeft,
            end: Alignment.centerRight,
            colors: trackGradientColors,
          ).createShader(grooveOuter),
      );
    } else {
      canvas.drawRRect(
        grooveRect,
        Paint()..color = const Color(0xFF000000),
      );
    }

    canvas.save();
    canvas.clipRRect(grooveRect);

    // Optional dim mask outside [selectionLeftNorm, selectionRightNorm] for merged range sliders.
    // Supports unclamped raw norms (< 0 or > 1) when tolerance thumbs are pushed past track edges.
    if (selectionLeftNorm != null && selectionRightNorm != null) {
      final rawL = selectionLeftNorm;
      final rawR = math.max(rawL, selectionRightNorm);
      final rawSpan = (rawR - rawL).clamp(0.0, 2.0).toDouble();
      final feather = (rawSpan * 0.35 * selectionSoftness.clamp(0.0, 1.0)).clamp(0.002, 0.25).toDouble();
      final mid = ((rawL + rawR) * 0.5).clamp(0.0, 1.0).toDouble();
      final lOuter = (rawL - feather).clamp(0.0, mid).toDouble();
      final lInner = (rawL + feather * 0.45).clamp(lOuter, mid).toDouble();
      final rInner = (rawR - feather * 0.45).clamp(mid, 1.0).toDouble();
      final rOuter = (rawR + feather).clamp(rInner, 1.0).toDouble();
      const dim = Color(0xA6000000);
      const clear = Color(0x00000000);
      final leftEdgeColor = rawL + feather * 0.45 <= 0.0
          ? clear
          : (rawL - feather < 0.0
              ? Color.lerp(dim, clear, ((0.0 - (rawL - feather)) / math.max(feather * 1.45, 1e-4)).clamp(0.0, 1.0))!
              : dim);
      final rightEdgeColor = rawR - feather * 0.45 >= 1.0
          ? clear
          : (rawR + feather > 1.0
              ? Color.lerp(clear, dim, ((1.0 - (rawR - feather * 0.45)) / math.max(feather * 1.45, 1e-4)).clamp(0.0, 1.0))!
              : dim);
      canvas.drawRect(
        grooveOuter,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.centerLeft,
            end: Alignment.centerRight,
            stops: [0.0, lOuter, lInner, rInner, rOuter, 1.0],
            colors: [leftEdgeColor, leftEdgeColor, clear, clear, rightEdgeColor, rightEdgeColor],
          ).createShader(grooveOuter),
      );
    }

    // Internal recessed shadow
    final shadowFrac = (2.6 / grooveH).clamp(0.18, 0.45);
    canvas.drawRect(
      grooveOuter,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          stops: [0.0, shadowFrac, 1.0],
          colors: [
            Colors.black.withValues(alpha: hasGradient ? 0.44 : 0.60),
            Colors.transparent,
            Colors.black.withValues(alpha: hasGradient ? 0.12 : 0.18),
          ],
        ).createShader(grooveOuter),
    );
    final sideFrac = (2.4 / trackW).clamp(0.0, 0.08);
    if (sideFrac > 0.002) {
      canvas.drawRect(
        grooveOuter,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.centerLeft,
            end: Alignment.centerRight,
            stops: [0.0, sideFrac, 1.0 - sideFrac, 1.0],
            colors: [
              Colors.black.withValues(alpha: 0.34),
              Colors.transparent,
              Colors.transparent,
              Colors.black.withValues(alpha: 0.34),
            ],
          ).createShader(grooveOuter),
      );
    }
    canvas.restore();

    // Machined bezel rim around groove
    canvas.drawRRect(
      grooveRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 0.85
        ..color = isDark ? const Color(0xFF2E2E2E) : const Color(0xFF6B6B6B),
    );

    if (hasGradient && showCenterMarker) {
      final midX = pad + trackW * 0.5;
      canvas.drawLine(
        Offset(midX, grooveTop - 1.2),
        Offset(midX, grooveBot + 1.2),
        Paint()
          ..color = (isDark ? const Color(0xFFE0E0E0) : const Color(0xFF3A3A3A))
              .withValues(alpha: 0.78)
          ..strokeWidth = 1.3,
      );
    }
  }

  static void paintTicks({
    required Canvas canvas,
    required double pad,
    required double trackW,
    required double tickTop,
    required int divisions,
    required bool isDark,
  }) {
    final tickShadow = Paint()
      ..color = Colors.black.withValues(alpha: isDark ? 0.50 : 0.14)
      ..strokeWidth = 0.9;
    final tickPaintMajor = Paint()
      ..color = isDark ? const Color(0xFF8A8A8A) : const Color(0xFF5A5A5A)
      ..strokeWidth = 1.0;
    final tickPaintMinor = Paint()
      ..color = isDark ? const Color(0xFF525252) : const Color(0xFF9A9A9A)
      ..strokeWidth = 0.8;

    for (var i = 0; i <= divisions; i++) {
      final x = pad + (i / divisions) * trackW;
      final isMajor = i % 5 == 0;
      final tickBot = tickTop + (isMajor ? 6.2 : 3.6);
      canvas.drawLine(Offset(x + 0.5, tickTop + 0.3), Offset(x + 0.5, tickBot), tickShadow);
      canvas.drawLine(
        Offset(x, tickTop),
        Offset(x, tickBot),
        isMajor ? tickPaintMajor : tickPaintMinor,
      );
    }
  }

  /// Paints the main center thumb (normal below-groove or inverted above-groove).
  static void paintMainThumb({
    required Canvas canvas,
    required double thumbX,
    required double thumbCy,
    required double grooveTop,
    required double grooveBot,
    required bool isDark,
    required bool isDragging,
    bool inverted = false,
  }) {
    final thumbOuter = Rect.fromCenter(
      center: Offset(thumbX, thumbCy),
      width: 16.5,
      height: 22.0,
    );
    final thumbRect = RRect.fromRectAndRadius(thumbOuter, const Radius.circular(3.5));

    // Soft cast shadow (always upright: light from top, shadow below)
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        thumbOuter.shift(const Offset(0.0, 2.0)),
        const Radius.circular(4.0),
      ),
      Paint()
        ..color = Colors.black.withValues(alpha: isDark ? 0.65 : 0.36)
        ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 3.6),
    );

    canvas.drawRRect(
      thumbRect,
      Paint()..shader = thumbAlloyGrad.createShader(thumbOuter),
    );

    canvas.save();
    canvas.clipRRect(thumbRect);
    final bevelY = thumbOuter.top + 1.0;
    canvas.drawLine(
      Offset(thumbOuter.left + 1.5, bevelY),
      Offset(thumbOuter.right - 1.5, bevelY),
      Paint()
        ..color = Colors.white.withValues(alpha: 0.32)
        ..strokeWidth = 1.0,
    );
    final knurlPaint = Paint()
      ..color = Colors.black.withValues(alpha: 0.38)
      ..strokeWidth = 0.8;
    canvas.drawLine(
      Offset(thumbX - 4.4, thumbCy - 5.2),
      Offset(thumbX - 4.4, thumbCy + 5.2),
      knurlPaint,
    );
    canvas.drawLine(
      Offset(thumbX + 4.4, thumbCy - 5.2),
      Offset(thumbX + 4.4, thumbCy + 5.2),
      knurlPaint,
    );

    final bloomCenter = Offset(thumbX, thumbCy + (inverted ? -1.2 : 1.2));
    _paintPrebakedBloom(
      canvas,
      Rect.fromCenter(center: bloomCenter, width: 22.0, height: 22.0),
      isDragging ? 0.78 : 0.52,
    );
    canvas.drawCircle(
      bloomCenter,
      1.6,
      Paint()..color = Colors.white.withValues(alpha: isDragging ? 0.98 : 0.90),
    );
    canvas.restore();

    canvas.drawRRect(
      thumbRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = isDragging ? 1.2 : 0.95
        ..color = isDragging
            ? const Color(0xFFE0E0E0).withValues(alpha: 0.90)
            : const Color(0xFF757575),
    );

    // Bright neutral needle extending from thumb body into groove
    final double needleStart;
    final double needleTip;
    final double backStart;
    if (inverted) {
      needleStart = thumbCy + 2.2;
      needleTip = grooveBot - 1.4;
      backStart = grooveTop - 0.5;
    } else {
      needleStart = thumbCy - 2.2;
      needleTip = grooveTop + 1.4;
      backStart = grooveBot + 0.5;
    }
    canvas.drawLine(
      Offset(thumbX, backStart),
      Offset(thumbX, needleTip),
      Paint()
        ..color = Colors.black.withValues(alpha: 0.55)
        ..strokeWidth = 2.8
        ..strokeCap = StrokeCap.round,
    );
    if (isDragging) {
      final topY = math.min(needleStart, needleTip) - 2.0;
      final botY = math.max(needleStart, needleTip) + 2.0;
      _paintPrebakedBloom(
        canvas,
        Rect.fromLTRB(thumbX - 4.5, topY, thumbX + 4.5, botY),
        0.55,
      );
    }
    canvas.drawLine(
      Offset(thumbX, needleStart),
      Offset(thumbX, needleTip),
      Paint()
        ..color = const Color(0xFFE0E0E0)
        ..strokeWidth = 1.65
        ..strokeCap = StrokeCap.round,
    );
  }

  /// Paints a left or right half-thumb for tolerance control.
  /// Visually matches the dark-slotted half-sides of the main thumb; when [glowSlot] is true
  /// (asymmetric independent mode), the vertical slot illuminates with white fluorescence.
  /// [edgeX] is the exact groove coordinate being controlled (right inner edge for left half-thumb,
  /// left inner edge for right half-thumb).
  static void _paintPrebakedBloom(Canvas canvas, Rect dst, double alpha) {
    final img = GlowAssets.radialWhiteImage;
    if (img != null) {
      final src = Rect.fromLTWH(0, 0, img.width.toDouble(), img.height.toDouble());
      canvas.drawImageRect(
        img,
        src,
        dst,
        Paint()
          ..color = Color.fromRGBO(255, 255, 255, alpha.clamp(0.0, 1.0))
          ..filterQuality = FilterQuality.low,
      );
    } else {
      GlowAssets.ensureRadialWhiteLoaded();
      canvas.drawOval(
        dst,
        Paint()
          ..shader = RadialGradient(
            colors: [
              Colors.white.withValues(alpha: alpha * 0.75),
              Colors.white.withValues(alpha: 0.0),
            ],
          ).createShader(dst),
      );
    }
  }

  static void paintToleranceHalfThumb({
    required Canvas canvas,
    required double edgeX,
    required bool isLeft,
    required double thumbCy,
    required double grooveTop,
    required double grooveBot,
    required bool isDark,
    required bool isDragging,
    required bool glowSlot,
    double opacity = 1.0,
  }) {
    const double halfW = 9.5;
    const double halfH = 19.5;
    final left = isLeft ? (edgeX - halfW) : edgeX;
    final rect = Rect.fromLTWH(left, thumbCy - halfH * 0.5, halfW, halfH);
    final useLayer = opacity < 0.999;
    if (useLayer) {
      final layerBounds = Rect.fromLTRB(
        rect.left - 8.0,
        math.min(rect.top, grooveTop) - 8.0,
        rect.right + 8.0,
        math.max(rect.bottom, grooveBot) + 8.0,
      );
      canvas.saveLayer(
        layerBounds,
        Paint()..color = Color.fromRGBO(255, 255, 255, opacity.clamp(0.0, 1.0)),
      );
    }
    final rrect = RRect.fromRectAndCorners(
      rect,
      topLeft: Radius.circular(isLeft ? 3.2 : 1.0),
      bottomLeft: Radius.circular(isLeft ? 3.2 : 1.0),
      topRight: Radius.circular(isLeft ? 1.0 : 3.2),
      bottomRight: Radius.circular(isLeft ? 1.0 : 3.2),
    );

    // Cast shadow
    canvas.drawRRect(
      RRect.fromRectAndRadius(rect.shift(const Offset(0.0, 1.8)), const Radius.circular(3.0)),
      Paint()
        ..color = Colors.black.withValues(alpha: isDark ? 0.58 : 0.30)
        ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 3.0),
    );

    // Brushed alloy body
    canvas.drawRRect(
      rrect,
      Paint()..shader = thumbAlloyGrad.createShader(rect),
    );

    canvas.save();
    canvas.clipRRect(rrect);
    // Top specular bevel
    canvas.drawLine(
      Offset(rect.left + 1.0, rect.top + 1.0),
      Offset(rect.right - 1.0, rect.top + 1.0),
      Paint()
        ..color = Colors.white.withValues(alpha: 0.28)
        ..strokeWidth = 0.9,
    );

    // Center vertical slot (dark recessed in symmetric mode; white fluorescent in asymmetric mode)
    final slotX = rect.center.dx;
    final slotTop = thumbCy - 5.2;
    final slotBot = thumbCy + 5.2;
    if (glowSlot) {
      _paintPrebakedBloom(
        canvas,
        Rect.fromLTRB(slotX - 6.5, slotTop - 4.0, slotX + 6.5, slotBot + 4.0),
        isDragging ? 0.85 : 0.65,
      );
      canvas.drawLine(
        Offset(slotX, slotTop),
        Offset(slotX, slotBot),
        Paint()
          ..color = Colors.white.withValues(alpha: 0.98)
          ..strokeWidth = 1.25
          ..strokeCap = StrokeCap.round,
      );
    } else {
      canvas.drawLine(
        Offset(slotX, slotTop),
        Offset(slotX, slotBot),
        Paint()
          ..color = Colors.black.withValues(alpha: 0.62)
          ..strokeWidth = 1.5
          ..strokeCap = StrokeCap.round,
      );
      canvas.drawLine(
        Offset(slotX + 0.8, slotTop),
        Offset(slotX + 0.8, slotBot),
        Paint()
          ..color = Colors.white.withValues(alpha: 0.14)
          ..strokeWidth = 0.6,
      );
    }
    canvas.restore();

    // Chamfered rim
    canvas.drawRRect(
      rrect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = isDragging ? 1.15 : 0.85
        ..color = isDragging
            ? const Color(0xFFE0E0E0).withValues(alpha: 0.90)
            : (glowSlot ? const Color(0xFFBDBDBD) : const Color(0xFF6A6A6A)),
    );

    // Exact alignment pointer needle at edgeX extending into groove
    final needleBottom = rect.top + 1.0;
    final needleTop = grooveTop + 1.5;
    canvas.drawLine(
      Offset(edgeX, grooveBot + 0.5),
      Offset(edgeX, needleTop),
      Paint()
        ..color = Colors.black.withValues(alpha: 0.50)
        ..strokeWidth = 2.3
        ..strokeCap = StrokeCap.round,
    );
    canvas.drawLine(
      Offset(edgeX, needleBottom),
      Offset(edgeX, needleTop),
      Paint()
        ..color = glowSlot || isDragging
            ? const Color(0xFFF2F2F2)
            : const Color(0xFFC8C8C8)
        ..strokeWidth = 1.35
        ..strokeCap = StrokeCap.round,
    );
    if (useLayer) {
      canvas.restore();
    }
  }
}

/// Machined frosted anodized metal horizontal ruler slider with tactile haptic feedback,
/// optional logarithmic scale, drag-only immediate thumb grabbing (relative delta),
/// right-click cancel, and off-track drag-away cancel (`cancelDragDistance`).
class TactileRulerSlider extends StatefulWidget {
  const TactileRulerSlider({
    super.key,
    required this.label,
    required this.value,
    required this.min,
    required this.max,
    required this.defaultValue,
    required this.onChanged,
    required this.onChangeEnd,
    this.onReset,
    this.precision = 2,
    this.suffix = '',
    this.divisions = 20,
    this.trackGradientColors,
    this.showCenterMarker = false,
    this.logarithmicScale = false,
    this.logStrength = 99.0,
    this.enabled = true,
    this.horizontalPadding = 10.0,
    this.showHeader = true,
    this.trackHeight = _trackHeight,
    this.extraBottomHitPadding = 0.0,
    this.valueFormatter,
  });

  static const double cancelDragDistance = 110.0;
  static const double _trackHeight = 40.0;

  static double normalizeValue(
    double value, {
    required double min,
    required double max,
    bool logarithmicScale = false,
    double logStrength = 99.0,
  }) {
    final span = max - min;
    if (span <= 1e-9) return 0.0;
    final u = ((value - min) / span).clamp(0.0, 1.0).toDouble();
    if (!logarithmicScale || logStrength <= 1e-4) return u;
    return (math.log(1.0 + u * logStrength) / math.log(1.0 + logStrength)).clamp(0.0, 1.0).toDouble();
  }

  static double denormalizeValue(
    double t, {
    required double min,
    required double max,
    bool logarithmicScale = false,
    double logStrength = 99.0,
  }) {
    final tc = t.clamp(0.0, 1.0).toDouble();
    final u = (!logarithmicScale || logStrength <= 1e-4)
        ? tc
        : ((math.pow(1.0 + logStrength, tc).toDouble() - 1.0) / logStrength).clamp(0.0, 1.0);
    return (min + u * (max - min)).clamp(min, max).toDouble();
  }

  final String label;
  final double value;
  final double min;
  final double max;
  final double defaultValue;
  final ValueChanged<double> onChanged;
  final ValueChanged<double> onChangeEnd;
  final VoidCallback? onReset;
  final int precision;
  final String suffix;
  final int divisions;
  final List<Color>? trackGradientColors;
  final bool showCenterMarker;
  final bool logarithmicScale;
  final double logStrength;
  final bool enabled;
  final double horizontalPadding;
  final bool showHeader;
  final double trackHeight;
  final double extraBottomHitPadding;
  final String Function(double value)? valueFormatter;

  @override
  State<TactileRulerSlider> createState() => _TactileRulerSliderState();
}

class _TactileRulerSliderState extends State<TactileRulerSlider> {
  static const Duration _doubleTapTimeout = Duration(milliseconds: 380);

  int _lastTick = -1;
  bool _dragging = false;
  bool _dragCancelled = false;
  bool _movedDuringDrag = false;
  Duration? _lastTapStamp;
  double _valueBeforeDrag = 0.0;
  double _dragStartPointerX = 0.0;
  double _dragStartNorm = 0.0;
  late double _dragValue = widget.value;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  double _normalize(double v) => TactileRulerSlider.normalizeValue(
        v,
        min: widget.min,
        max: widget.max,
        logarithmicScale: widget.logarithmicScale,
        logStrength: widget.logStrength,
      );

  double _denormalize(double t) => TactileRulerSlider.denormalizeValue(
        t,
        min: widget.min,
        max: widget.max,
        logarithmicScale: widget.logarithmicScale,
        logStrength: widget.logStrength,
      );

  double _distanceOutsideTrack(Offset pos, double width, double height) {
    final dx = pos.dx < 0.0 ? -pos.dx : (pos.dx > width ? pos.dx - width : 0.0);
    final dy = pos.dy < 0.0 ? -pos.dy : (pos.dy > height ? pos.dy - height : 0.0);
    return math.sqrt(dx * dx + dy * dy);
  }

  void _cancelActiveDrag() {
    if (!_dragging || _dragCancelled) return;
    _dragCancelGuard.disarm();
    setState(() {
      _dragCancelled = true;
      _dragging = false;
      _dragValue = _valueBeforeDrag;
    });
    HapticFeedback.lightImpact();
    widget.onChanged(_valueBeforeDrag);
  }

  bool _hitTestThumb(Offset localPos, PointerDeviceKind kind, double width) {
    final pad = widget.horizontalPadding;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final thumbX = pad + _normalize(widget.value) * trackW;
    final isTouch = kind == PointerDeviceKind.touch || kind == PointerDeviceKind.stylus;
    final halfHitX = isTouch ? 34.0 : 14.0;
    final hitH = math.max(widget.trackHeight, TactileRulerSlider._trackHeight);
    return (localPos.dx - thumbX).abs() <= halfHitX &&
        localPos.dy >= (isTouch ? -6.0 : 0.0) &&
        localPos.dy <= hitH + widget.extraBottomHitPadding + (isTouch ? 8.0 : 0.0);
  }

  void _onThumbDown(Offset localPos, double width, Duration timeStamp) {
    _valueBeforeDrag = widget.value;
    _dragValue = widget.value;
    _dragStartPointerX = localPos.dx;
    _dragStartNorm = _normalize(widget.value);
    _dragCancelled = false;
    _movedDuringDrag = false;
    _lastTick = (_dragStartNorm * widget.divisions).round();
    HapticFeedback.selectionClick();
    _dragCancelGuard.arm(_cancelActiveDrag);
    setState(() => _dragging = true);
  }

  void _onThumbMove(Offset localPos, double width, int buttons) {
    if (!_dragging || _dragCancelled) return;
    if ((buttons & kSecondaryMouseButton) != 0) {
      _cancelActiveDrag();
      return;
    }
    if (_distanceOutsideTrack(localPos, width, TactileRulerSlider._trackHeight) >
        TactileRulerSlider.cancelDragDistance) {
      _cancelActiveDrag();
      return;
    }
    final deltaPx = localPos.dx - _dragStartPointerX;
    if (!_movedDuringDrag) {
      if (deltaPx.abs() < 3.5) return;
      _movedDuringDrag = true;
      _lastTapStamp = null;
    }
    final pad = widget.horizontalPadding;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final deltaNorm = deltaPx / trackW;
    final nextNorm = (_dragStartNorm + deltaNorm).clamp(0.0, 1.0).toDouble();
    final nextVal = _denormalize(nextNorm);
    _dragValue = nextVal;
    final tick = (nextNorm * widget.divisions).round();
    if (tick != _lastTick) {
      _lastTick = tick;
      HapticFeedback.selectionClick();
    }
    widget.onChanged(nextVal);
  }

  void _onThumbUp(Duration timeStamp) {
    _dragCancelGuard.disarm();
    if (_dragging && !_dragCancelled) {
      if (!_movedDuringDrag) {
        final isDoubleTap = _lastTapStamp != null &&
            (timeStamp - _lastTapStamp!).abs() <= _doubleTapTimeout;
        setState(() => _dragging = false);
        if (isDoubleTap) {
          _lastTapStamp = null;
          HapticFeedback.selectionClick();
          if (widget.onReset != null) {
            widget.onReset!();
          } else {
            final resetVal = widget.defaultValue.clamp(widget.min, widget.max).toDouble();
            widget.onChanged(resetVal);
            widget.onChangeEnd(resetVal);
          }
        } else {
          _lastTapStamp = timeStamp;
        }
        return;
      }
      _lastTapStamp = null;
      setState(() => _dragging = false);
      widget.onChangeEnd(_dragValue);
    } else {
      _lastTapStamp = null;
      setState(() {
        _dragging = false;
        _dragCancelled = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final norm = _normalize(widget.value);
    final valueText = widget.valueFormatter != null ? widget.valueFormatter!(widget.value) : '${widget.value.toStringAsFixed(widget.precision)}${widget.suffix}';

    return Opacity(
      opacity: widget.enabled ? 1.0 : 0.42,
      child: IgnorePointer(
        ignoring: !widget.enabled,
        child: Padding(
          padding: EdgeInsets.symmetric(vertical: widget.showHeader ? 4 : 0),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (widget.showHeader) ...[
                GestureDetector(
                  onDoubleTap: () {
                    HapticFeedback.selectionClick();
                    if (widget.onReset != null) {
                      widget.onReset!();
                    } else {
                      widget.onChanged(widget.defaultValue);
                      widget.onChangeEnd(widget.defaultValue);
                    }
                  },
                  child: Row(
                    children: [
                      Expanded(
                        child: Text(
                          widget.label,
                          style: theme.textTheme.bodySmall?.copyWith(fontSize: 12),
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      Text(
                        valueText,
                        style: theme.textTheme.bodySmall?.copyWith(
                          fontSize: 12,
                          fontFeatures: const [FontFeature.tabularFigures()],
                          color: theme.textTheme.bodyMedium?.color,
                        ),
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 4),
              ],
              LayoutBuilder(
                builder: (context, constraints) {
                  final width = constraints.maxWidth;
                  return Listener(
                    behavior: HitTestBehavior.translucent,
                    onPointerDown: (e) {
                      if (_dragging && (e.buttons & kSecondaryMouseButton) != 0) {
                        _cancelActiveDrag();
                      }
                    },
                    child: RawGestureDetector(
                      behavior: widget.extraBottomHitPadding > 0.0
                          ? HitTestBehavior.translucent
                          : HitTestBehavior.opaque,
                      gestures: <Type, GestureRecognizerFactory>{
                        _ImmediateThumbDragRecognizer:
                            GestureRecognizerFactoryWithHandlers<
                                _ImmediateThumbDragRecognizer>(
                          () => _ImmediateThumbDragRecognizer(debugOwner: this),
                          (r) {
                            r.hitTestThumb = (pos, kind) => _hitTestThumb(pos, kind, width);
                            r.onThumbDown = (pos, _, stamp) => _onThumbDown(pos, width, stamp);
                            r.onThumbMove = (pos, _, btns) => _onThumbMove(pos, width, btns);
                            r.onThumbUp = (_, stamp) => _onThumbUp(stamp);
                            r.onThumbCancel = _cancelActiveDrag;
                          },
                        ),
                      },
                      child: Padding(
                        padding: EdgeInsets.only(bottom: widget.extraBottomHitPadding),
                        child: SizedBox(
                          height: widget.trackHeight,
                          width: width,
                          child: CustomPaint(
                            painter: _TactileRulerPainter(
                              norm: norm,
                              divisions: widget.divisions,
                              isDark: isDark,
                              isDragging: _dragging,
                              trackGradientColors: widget.trackGradientColors,
                              showCenterMarker: widget.showCenterMarker,
                              horizontalPadding: widget.horizontalPadding,
                            ),
                          ),
                        ),
                      ),
                    ),
                  );
                },
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _TactileRulerPainter extends CustomPainter {
  const _TactileRulerPainter({
    required this.norm,
    required this.divisions,
    required this.isDark,
    required this.isDragging,
    this.trackGradientColors,
    this.showCenterMarker = false,
    this.horizontalPadding = 10.0,
  });

  final double norm;
  final int divisions;
  final bool isDark;
  final bool isDragging;
  final List<Color>? trackGradientColors;
  final bool showCenterMarker;
  final double horizontalPadding;

  @override
  void paint(Canvas canvas, Size size) {
    final pad = horizontalPadding;
    final trackW = (size.width - pad * 2).clamp(1.0, double.infinity);
    final hasGradient = trackGradientColors != null && trackGradientColors!.length >= 2;
    final grooveHalfH = hasGradient ? 5.2 : 4.2;
    const grooveCy = 8.0;
    final grooveTop = grooveCy - grooveHalfH;
    final grooveBot = grooveCy + grooveHalfH;

    _TactilePaintHelpers.paintGroove(
      canvas: canvas,
      pad: pad,
      trackW: trackW,
      grooveCy: grooveCy,
      grooveHalfH: grooveHalfH,
      isDark: isDark,
      trackGradientColors: trackGradientColors,
      showCenterMarker: showCenterMarker,
    );

    _TactilePaintHelpers.paintTicks(
      canvas: canvas,
      pad: pad,
      trackW: trackW,
      tickTop: grooveBot + 0.2,
      divisions: divisions,
      isDark: isDark,
    );

    final thumbX = pad + norm * trackW;
    _TactilePaintHelpers.paintMainThumb(
      canvas: canvas,
      thumbX: thumbX,
      thumbCy: 27.0,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: isDragging,
      inverted: false,
    );
  }

  @override
  bool shouldRepaint(covariant _TactileRulerPainter oldDelegate) =>
      oldDelegate.norm != norm ||
      oldDelegate.isDark != isDark ||
      oldDelegate.isDragging != isDragging ||
      oldDelegate.divisions != divisions ||
      oldDelegate.trackGradientColors != trackGradientColors ||
      oldDelegate.showCenterMarker != showCenterMarker ||
      oldDelegate.horizontalPadding != horizontalPadding;
}

/// Callback payload for [TactileRangeRulerSlider].
typedef RangeSliderValue = ({
  double value,
  double leftTolerance,
  double rightTolerance,
  double softness,
  bool asymmetric,
});

enum _RangeDragPart { main, leftTol, rightTol, softness }

/// Unified single-track selector combining:
/// - Main center thumb below groove (`value`)
/// - Left & right half-thumbs below groove (`leftTolerance` / `rightTolerance`) with
///   single-click toggle between symmetric (dark slot) and asymmetric (white fluorescent slot) modes
/// - Inverted top pointer thumb above groove (`softness`), sharing the title row to stay compact
/// - Immediate drag-only relative-delta interaction with strict `[min, max]` boundary clamping.
class TactileRangeRulerSlider extends StatefulWidget {
  const TactileRangeRulerSlider({
    super.key,
    required this.label,
    required this.value,
    required this.leftTolerance,
    required this.rightTolerance,
    required this.softness,
    required this.min,
    required this.max,
    required this.defaultValue,
    required this.defaultTolerance,
    required this.defaultSoftness,
    required this.onChanged,
    required this.onChangeEnd,
    this.asymmetric = false,
    this.minTolerance = 5.0,
    this.precision = 0,
    this.suffix = '',
    this.divisions = 20,
    this.trackGradientColors,
    this.noiseDensityTrack = false,
    this.showCenterMarker = false,
    this.enabled = true,
    this.horizontalPadding = 10.0,
  });

  static const double _totalHeight = 64.0;
  static const double _grooveCy = 32.0;
  static const double _topThumbCy = 13.0;
  static const double _botThumbCy = 51.0;

  final String label;
  final double value;
  final double leftTolerance;
  final double rightTolerance;
  final double softness;
  final bool asymmetric;
  final double min;
  final double max;
  final double defaultValue;
  final double defaultTolerance;
  final double defaultSoftness;
  final double minTolerance;
  final int precision;
  final String suffix;
  final int divisions;
  final List<Color>? trackGradientColors;
  final bool noiseDensityTrack;
  final bool showCenterMarker;
  final bool enabled;
  final double horizontalPadding;
  final ValueChanged<RangeSliderValue> onChanged;
  final ValueChanged<RangeSliderValue> onChangeEnd;

  @override
  State<TactileRangeRulerSlider> createState() => _TactileRangeRulerSliderState();
}

class _TactileRangeRulerSliderState extends State<TactileRangeRulerSlider> {
  static const Duration _doubleTapTimeout = Duration(milliseconds: 380);

  _RangeDragPart? _activePart;
  _RangeDragPart? _lastTapPart;
  Duration? _lastTapStamp;
  bool _dragCancelled = false;
  bool _movedDuringDrag = false;
  Offset _dragStartPos = Offset.zero;
  int _lastTick = -1;

  late RangeSliderValue _beforeDrag = _currentPayload();
  late RangeSliderValue _currentDrag = _currentPayload();

  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();

  RangeSliderValue _currentPayload() => (
        value: widget.value,
        leftTolerance: widget.leftTolerance,
        rightTolerance: widget.rightTolerance,
        softness: widget.softness,
        asymmetric: widget.asymmetric,
      );

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  double get _span => math.max(widget.max - widget.min, 1e-6);

  double _rawNorm(double v) => (v - widget.min) / _span;

  double _norm(double v) => _rawNorm(v).clamp(0.0, 1.0).toDouble();

  bool get _isLeftTolOutOfBounds => (widget.value - widget.leftTolerance) < widget.min - 1e-6;

  bool get _isRightTolOutOfBounds => (widget.value + widget.rightTolerance) > widget.max + 1e-6;

  double _distanceOutsideBox(Offset pos, double width, double height) {
    final dx = pos.dx < 0.0 ? -pos.dx : (pos.dx > width ? pos.dx - width : 0.0);
    final dy = pos.dy < 0.0 ? -pos.dy : (pos.dy > height ? pos.dy - height : 0.0);
    return math.sqrt(dx * dx + dy * dy);
  }

  _RangeDragPart? _hitTestPart(Offset localPos, PointerDeviceKind kind, double width) {
    final pad = widget.horizontalPadding;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final isTouch = kind == PointerDeviceKind.touch || kind == PointerDeviceKind.stylus;
    final mainRadius = isTouch ? 18.0 : 10.5;
    final halfRadius = isTouch ? 18.0 : 10.5;

    final mainX = pad + _norm(widget.value) * trackW;
    final leftEdgeX = pad + _norm(widget.value - widget.leftTolerance) * trackW;
    final rightEdgeX = pad + _norm(widget.value + widget.rightTolerance) * trackW;
    final softX = pad + widget.softness.clamp(0.0, 1.0) * trackW;

    // Top band: softness thumb
    if (localPos.dy < TactileRangeRulerSlider._grooveCy - 4.0) {
      if ((localPos.dx - softX).abs() <= mainRadius + 2.0 &&
          localPos.dy >= (isTouch ? -6.0 : -2.0)) {
        return _RangeDragPart.softness;
      }
      return null;
    }

    // Bottom band: choose closest among main and in-bounds tolerance half-thumbs
    if (localPos.dy > TactileRangeRulerSlider._totalHeight + (isTouch ? 6.0 : 2.0)) {
      return null;
    }

    final leftCenterX = leftEdgeX - 4.75;
    final rightCenterX = rightEdgeX + 4.75;

    final dMain = (localPos.dx - mainX).abs();
    final dLeft = (localPos.dx - leftCenterX).abs();
    final dRight = (localPos.dx - rightCenterX).abs();

    // Out-of-bounds tolerance half-thumbs are translucent and non-interactive until back in range
    final candidates = <(_RangeDragPart, double)>[
      if (dMain <= mainRadius) (_RangeDragPart.main, dMain),
      if (!_isLeftTolOutOfBounds && dLeft <= halfRadius) (_RangeDragPart.leftTol, dLeft),
      if (!_isRightTolOutOfBounds && dRight <= halfRadius) (_RangeDragPart.rightTol, dRight),
    ];
    if (candidates.isEmpty) return null;
    candidates.sort((a, b) => a.$2.compareTo(b.$2));
    return candidates.first.$1;
  }

  void _cancelActiveDrag() {
    if (_activePart == null || _dragCancelled) return;
    _dragCancelGuard.disarm();
    setState(() {
      _dragCancelled = true;
      _activePart = null;
      _currentDrag = _beforeDrag;
    });
    HapticFeedback.lightImpact();
    widget.onChanged(_beforeDrag);
  }

  void _onThumbDown(Offset localPos, PointerDeviceKind kind, double width, Duration timeStamp) {
    final part = _hitTestPart(localPos, kind, width);
    if (part == null) return;
    _beforeDrag = _currentPayload();
    _currentDrag = _beforeDrag;
    _dragStartPos = localPos;
    _movedDuringDrag = false;
    _dragCancelled = false;
    if (part == _RangeDragPart.main) {
      _lastTick = (_norm(_beforeDrag.value) * widget.divisions).round();
    } else if (part == _RangeDragPart.softness) {
      _lastTick = (_beforeDrag.softness.clamp(0.0, 1.0) * widget.divisions).round();
    } else if (part == _RangeDragPart.leftTol) {
      _lastTick = (_norm(_beforeDrag.value - _beforeDrag.leftTolerance) * widget.divisions).round();
    } else {
      _lastTick = (_norm(_beforeDrag.value + _beforeDrag.rightTolerance) * widget.divisions).round();
    }
    HapticFeedback.selectionClick();
    _dragCancelGuard.arm(_cancelActiveDrag);
    setState(() => _activePart = part);
  }

  void _onThumbMove(Offset localPos, double width, int buttons) {
    final part = _activePart;
    if (part == null || _dragCancelled) return;
    if ((buttons & kSecondaryMouseButton) != 0) {
      _cancelActiveDrag();
      return;
    }
    if (_distanceOutsideBox(localPos, width, TactileRangeRulerSlider._totalHeight) >
        TactileRulerSlider.cancelDragDistance) {
      _cancelActiveDrag();
      return;
    }

    final deltaPx = localPos.dx - _dragStartPos.dx;
    if (!_movedDuringDrag) {
      if (deltaPx.abs() < 3.5) return;
      _movedDuringDrag = true;
      _lastTapPart = null;
      _lastTapStamp = null;
    }

    final pad = widget.horizontalPadding;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final deltaNorm = deltaPx / trackW;
    final deltaVal = deltaNorm * _span;

    var nextVal = _beforeDrag.value;
    var nextLeft = _beforeDrag.leftTolerance;
    var nextRight = _beforeDrag.rightTolerance;
    var nextSoft = _beforeDrag.softness;
    final asym = _beforeDrag.asymmetric;
    final minTol = widget.minTolerance;

    switch (part) {
      case _RangeDragPart.main:
        // Main thumb can reach both ends [min, max]; out-of-bounds tolerance thumbs clamp visually
        // at the track edge as translucent/non-interactive while retaining their real values.
        nextVal = (_beforeDrag.value + deltaVal).clamp(widget.min, widget.max).toDouble();
        break;
      case _RangeDragPart.leftTol:
        final startEdge = _beforeDrag.value - _beforeDrag.leftTolerance;
        final maxSideLeft = math.max(minTol, math.min(_span, _beforeDrag.value - widget.min));
        final desiredLeft = (_beforeDrag.value - (startEdge + deltaVal));
        nextLeft = desiredLeft.clamp(minTol, maxSideLeft).toDouble();
        if (!asym) {
          nextRight = nextLeft;
        }
        break;
      case _RangeDragPart.rightTol:
        final startEdge = _beforeDrag.value + _beforeDrag.rightTolerance;
        final maxSideRight = math.max(minTol, math.min(_span, widget.max - _beforeDrag.value));
        final desiredRight = (startEdge + deltaVal) - _beforeDrag.value;
        nextRight = desiredRight.clamp(minTol, maxSideRight).toDouble();
        if (!asym) {
          nextLeft = nextRight;
        }
        break;
      case _RangeDragPart.softness:
        nextSoft = (_beforeDrag.softness + deltaNorm).clamp(0.0, 1.0).toDouble();
        break;
    }

    final payload = (
      value: nextVal,
      leftTolerance: nextLeft,
      rightTolerance: nextRight,
      softness: nextSoft,
      asymmetric: asym,
    );
    _currentDrag = payload;

    final trackNorm = switch (part) {
      _RangeDragPart.main => _norm(nextVal),
      _RangeDragPart.leftTol => _norm(nextVal - nextLeft),
      _RangeDragPart.rightTol => _norm(nextVal + nextRight),
      _RangeDragPart.softness => nextSoft,
    };
    final tick = (trackNorm * widget.divisions).round();
    if (tick != _lastTick) {
      _lastTick = tick;
      HapticFeedback.selectionClick();
    }
    widget.onChanged(payload);
  }

  void _onThumbUp(Duration timeStamp) {
    final part = _activePart;
    _dragCancelGuard.disarm();
    if (part == null || _dragCancelled) {
      _lastTapPart = null;
      _lastTapStamp = null;
      setState(() {
        _activePart = null;
        _dragCancelled = false;
      });
      return;
    }

    // Single-click on either tolerance half-thumb toggles symmetric <-> asymmetric mode (no double-tap reset)
    if (!_movedDuringDrag &&
        (part == _RangeDragPart.leftTol || part == _RangeDragPart.rightTol)) {
      _lastTapPart = null;
      _lastTapStamp = null;
      final wasAsym = _beforeDrag.asymmetric;
      var nextLeft = _beforeDrag.leftTolerance;
      var nextRight = _beforeDrag.rightTolerance;
      final nextAsym = !wasAsym;
      if (!nextAsym) {
        // Snap the clicked half-thumb to mirror the OTHER half-thumb (capped to full track span)
        final maxTol = math.max(widget.minTolerance, _span);
        if (part == _RangeDragPart.leftTol) {
          final target = _beforeDrag.rightTolerance.clamp(widget.minTolerance, maxTol).toDouble();
          nextLeft = target;
          nextRight = target;
        } else {
          final target = _beforeDrag.leftTolerance.clamp(widget.minTolerance, maxTol).toDouble();
          nextLeft = target;
          nextRight = target;
        }
      }
      final toggled = (
        value: _beforeDrag.value,
        leftTolerance: nextLeft,
        rightTolerance: nextRight,
        softness: _beforeDrag.softness,
        asymmetric: nextAsym,
      );
      HapticFeedback.selectionClick();
      setState(() => _activePart = null);
      widget.onChanged(toggled);
      widget.onChangeEnd(toggled);
      return;
    }

    // Double-tap on main thumb resets value + both tolerances (symmetric);
    // double-tap on softness thumb resets softness independently.
    if (!_movedDuringDrag &&
        (part == _RangeDragPart.main || part == _RangeDragPart.softness)) {
      final isDoubleTap = _lastTapPart == part &&
          _lastTapStamp != null &&
          (timeStamp - _lastTapStamp!).abs() <= _doubleTapTimeout;
      setState(() => _activePart = null);
      if (isDoubleTap) {
        _lastTapPart = null;
        _lastTapStamp = null;
        HapticFeedback.selectionClick();
        if (part == _RangeDragPart.main) {
          final resetVal = widget.defaultValue.clamp(widget.min, widget.max).toDouble();
          final resetTol = widget.defaultTolerance
              .clamp(widget.minTolerance, math.max(widget.minTolerance, _span))
              .toDouble();
          final reset = (
            value: resetVal,
            leftTolerance: resetTol,
            rightTolerance: resetTol,
            softness: _beforeDrag.softness,
            asymmetric: false,
          );
          widget.onChanged(reset);
          widget.onChangeEnd(reset);
        } else {
          final reset = (
            value: _beforeDrag.value,
            leftTolerance: _beforeDrag.leftTolerance,
            rightTolerance: _beforeDrag.rightTolerance,
            softness: widget.defaultSoftness.clamp(0.0, 1.0).toDouble(),
            asymmetric: _beforeDrag.asymmetric,
          );
          widget.onChanged(reset);
          widget.onChangeEnd(reset);
        }
      } else {
        _lastTapPart = part;
        _lastTapStamp = timeStamp;
      }
      return;
    }

    _lastTapPart = null;
    _lastTapStamp = null;
    setState(() => _activePart = null);
    widget.onChangeEnd(_currentDrag);
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final valStr = '${widget.value.toStringAsFixed(widget.precision)}${widget.suffix}';
    final tolStr = widget.asymmetric
        ? '-${widget.leftTolerance.toStringAsFixed(widget.precision)}/+${widget.rightTolerance.toStringAsFixed(widget.precision)}'
        : '±${widget.leftTolerance.toStringAsFixed(widget.precision)}';

    return Opacity(
      opacity: widget.enabled ? 1.0 : 0.42,
      child: IgnorePointer(
        ignoring: !widget.enabled,
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 3),
          child: LayoutBuilder(
            builder: (context, constraints) {
              final width = constraints.maxWidth;
              return Listener(
                behavior: HitTestBehavior.translucent,
                onPointerDown: (e) {
                  if (_activePart != null && (e.buttons & kSecondaryMouseButton) != 0) {
                    _cancelActiveDrag();
                  }
                },
                child: SizedBox(
                  height: TactileRangeRulerSlider._totalHeight,
                  width: width,
                  child: Stack(
                    clipBehavior: Clip.none,
                    children: [
                      // Title & numeric readout on the same row as the inverted top softness thumb
                      Positioned(
                        left: 0,
                        right: 0,
                        top: 3,
                        child: GestureDetector(
                          behavior: HitTestBehavior.translucent,
                          onDoubleTap: () {
                            HapticFeedback.selectionClick();
                            final reset = (
                              value: widget.defaultValue.clamp(widget.min, widget.max).toDouble(),
                              leftTolerance: widget.defaultTolerance,
                              rightTolerance: widget.defaultTolerance,
                              softness: widget.defaultSoftness,
                              asymmetric: false,
                            );
                            widget.onChanged(reset);
                            widget.onChangeEnd(reset);
                          },
                          child: Row(
                            children: [
                              Expanded(
                                child: Text(
                                  widget.label,
                                  style: theme.textTheme.bodySmall?.copyWith(fontSize: 12),
                                  overflow: TextOverflow.ellipsis,
                                ),
                              ),
                              Text(
                                '$valStr  $tolStr',
                                style: theme.textTheme.bodySmall?.copyWith(
                                  fontSize: 11.5,
                                  fontFeatures: const [FontFeature.tabularFigures()],
                                  color: theme.textTheme.bodyMedium?.color,
                                ),
                              ),
                            ],
                          ),
                        ),
                      ),
                      // Interactive groove + 4 thumbs painted ON TOP of the label row so top softness thumb overlaps cleanly
                      Positioned.fill(
                        child: RawGestureDetector(
                          behavior: HitTestBehavior.translucent,
                          gestures: <Type, GestureRecognizerFactory>{
                            _ImmediateThumbDragRecognizer:
                                GestureRecognizerFactoryWithHandlers<
                                    _ImmediateThumbDragRecognizer>(
                              () => _ImmediateThumbDragRecognizer(debugOwner: this),
                              (r) {
                                r.hitTestThumb =
                                    (pos, kind) => _hitTestPart(pos, kind, width) != null;
                                r.onThumbDown =
                                    (pos, kind, stamp) => _onThumbDown(pos, kind, width, stamp);
                                r.onThumbMove =
                                    (pos, _, btns) => _onThumbMove(pos, width, btns);
                                r.onThumbUp = (_, stamp) => _onThumbUp(stamp);
                                r.onThumbCancel = _cancelActiveDrag;
                              },
                            ),
                          },
                          child: CustomPaint(
                            painter: _TactileRangeRulerPainter(
                              mainNorm: _norm(widget.value),
                              leftNorm: _rawNorm(widget.value - widget.leftTolerance),
                              rightNorm: _rawNorm(widget.value + widget.rightTolerance),
                              softness: widget.softness.clamp(0.0, 1.0).toDouble(),
                              asymmetric: widget.asymmetric,
                              activePart: _activePart,
                              divisions: widget.divisions,
                              isDark: isDark,
                              trackGradientColors: widget.trackGradientColors,
                              noiseDensityTrack: widget.noiseDensityTrack,
                              showCenterMarker: widget.showCenterMarker,
                              horizontalPadding: widget.horizontalPadding,
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              );
            },
          ),
        ),
      ),
    );
  }
}

class _TactileRangeRulerPainter extends CustomPainter {
  const _TactileRangeRulerPainter({
    required this.mainNorm,
    required this.leftNorm,
    required this.rightNorm,
    required this.softness,
    required this.asymmetric,
    required this.activePart,
    required this.divisions,
    required this.isDark,
    this.trackGradientColors,
    this.noiseDensityTrack = false,
    this.showCenterMarker = false,
    this.horizontalPadding = 10.0,
  });

  final double mainNorm;
  final double leftNorm;
  final double rightNorm;
  final double softness;
  final bool asymmetric;
  final _RangeDragPart? activePart;
  final int divisions;
  final bool isDark;
  final List<Color>? trackGradientColors;
  final bool noiseDensityTrack;
  final bool showCenterMarker;
  final double horizontalPadding;

  @override
  void paint(Canvas canvas, Size size) {
    final pad = horizontalPadding;
    final trackW = (size.width - pad * 2).clamp(1.0, double.infinity);
    final hasGradient = (trackGradientColors != null && trackGradientColors!.length >= 2) || noiseDensityTrack;
    final grooveHalfH = hasGradient ? 5.2 : 4.2;
    const grooveCy = TactileRangeRulerSlider._grooveCy;
    final grooveTop = grooveCy - grooveHalfH;
    final grooveBot = grooveCy + grooveHalfH;

    _TactilePaintHelpers.paintGroove(
      canvas: canvas,
      pad: pad,
      trackW: trackW,
      grooveCy: grooveCy,
      grooveHalfH: grooveHalfH,
      isDark: isDark,
      trackGradientColors: noiseDensityTrack ? null : trackGradientColors,
      showCenterMarker: showCenterMarker,
      selectionLeftNorm: leftNorm,
      selectionRightNorm: rightNorm,
      selectionSoftness: softness,
    );

    if (noiseDensityTrack) {
      final grooveRect = Rect.fromLTRB(pad, grooveTop, pad + trackW, grooveBot);
      final grooveRRect = RRect.fromRectAndRadius(grooveRect, Radius.circular(grooveHalfH));
      canvas.save();
      canvas.clipRRect(grooveRRect);
      canvas.drawRect(grooveRect, Paint()..color = const Color(0xFF141414));
      final cols = trackW.floor().clamp(1, 512);
      final rows = (grooveHalfH * 2.0).floor().clamp(2, 16);
      final cellW = trackW / cols;
      final cellH = (grooveHalfH * 2.0) / rows;
      final dotPaint = Paint()..style = PaintingStyle.fill;
      for (var cx = 0; cx < cols; cx++) {
        final u = (cx + 0.5) / cols;
        final density = u >= 0.88 ? 1.0 : (0.06 + 0.94 * math.pow(u / 0.88, 1.45)).clamp(0.0, 1.0).toDouble();
        if (density >= 0.995) {
          dotPaint.color = const Color(0xFFFFFFFF);
          canvas.drawRect(Rect.fromLTWH(pad + cx * cellW, grooveTop, cellW + 0.5, grooveHalfH * 2.0), dotPaint);
        } else {
          for (var ry = 0; ry < rows; ry++) {
            final h = ((cx * 73856093) ^ (ry * 19349663) ^ 0x5A17) & 0xFFFF;
            final rnd = h / 65535.0;
            if (rnd < density) {
              final alpha = (0.72 + 0.28 * u).clamp(0.0, 1.0).toDouble();
              dotPaint.color = Color.fromRGBO(255, 255, 255, alpha);
              canvas.drawRect(
                Rect.fromLTWH(pad + cx * cellW, grooveTop + ry * cellH, math.max(cellW, 1.0), math.max(cellH, 1.0)),
                dotPaint,
              );
            }
          }
        }
      }
      final lX = pad + leftNorm.clamp(0.0, 1.0) * trackW;
      final rX = pad + rightNorm.clamp(0.0, 1.0) * trackW;
      final dimPaint = Paint()..color = const Color(0x99000000);
      if (lX > pad) {
        canvas.drawRect(Rect.fromLTRB(pad, grooveTop, lX, grooveBot), dimPaint);
      }
      if (rX < pad + trackW) {
        canvas.drawRect(Rect.fromLTRB(rX, grooveTop, pad + trackW, grooveBot), dimPaint);
      }
      canvas.restore();
    }

    _TactilePaintHelpers.paintTicks(
      canvas: canvas,
      pad: pad,
      trackW: trackW,
      tickTop: grooveBot + 0.2,
      divisions: divisions,
      isDark: isDark,
    );

    final mainX = pad + mainNorm.clamp(0.0, 1.0) * trackW;
    final leftOutOfBounds = leftNorm < -1e-6;
    final rightOutOfBounds = rightNorm > 1.0 + 1e-6;
    final leftX = pad + leftNorm.clamp(0.0, 1.0) * trackW;
    final rightX = pad + rightNorm.clamp(0.0, 1.0) * trackW;
    final softX = pad + softness * trackW;

    // Tolerance half-thumbs behind main thumb; translucent when pushed past track edge
    _TactilePaintHelpers.paintToleranceHalfThumb(
      canvas: canvas,
      edgeX: leftX,
      isLeft: true,
      thumbCy: TactileRangeRulerSlider._botThumbCy,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: !leftOutOfBounds && activePart == _RangeDragPart.leftTol,
      glowSlot: asymmetric,
      opacity: leftOutOfBounds ? 0.35 : 1.0,
    );
    _TactilePaintHelpers.paintToleranceHalfThumb(
      canvas: canvas,
      edgeX: rightX,
      isLeft: false,
      thumbCy: TactileRangeRulerSlider._botThumbCy,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: !rightOutOfBounds && activePart == _RangeDragPart.rightTol,
      glowSlot: asymmetric,
      opacity: rightOutOfBounds ? 0.35 : 1.0,
    );

    // Main center thumb below groove
    _TactilePaintHelpers.paintMainThumb(
      canvas: canvas,
      thumbX: mainX,
      thumbCy: TactileRangeRulerSlider._botThumbCy,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: activePart == _RangeDragPart.main,
      inverted: false,
    );

    // Inverted softness thumb above groove
    _TactilePaintHelpers.paintMainThumb(
      canvas: canvas,
      thumbX: softX,
      thumbCy: TactileRangeRulerSlider._topThumbCy,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: activePart == _RangeDragPart.softness,
      inverted: true,
    );
  }

  @override
  bool shouldRepaint(covariant _TactileRangeRulerPainter oldDelegate) =>
      oldDelegate.mainNorm != mainNorm ||
      oldDelegate.leftNorm != leftNorm ||
      oldDelegate.rightNorm != rightNorm ||
      oldDelegate.softness != softness ||
      oldDelegate.asymmetric != asymmetric ||
      oldDelegate.activePart != activePart ||
      oldDelegate.isDark != isDark ||
      oldDelegate.divisions != divisions ||
      oldDelegate.trackGradientColors != trackGradientColors ||
      oldDelegate.noiseDensityTrack != noiseDensityTrack ||
      oldDelegate.showCenterMarker != showCenterMarker ||
      oldDelegate.horizontalPadding != horizontalPadding;
}


/// Callback payload for [TactileDualRulerSlider].
typedef DualSliderValue = ({
  double value,
  double topValue,
});

enum _DualDragPart { main, top }

/// Compact dual-thumb ruler slider combining:
/// - Bottom main thumb below groove (`value`, e.g. Vividness / Fade strength)
/// - Inverted top thumb above groove (`topValue`, e.g. Color Bias degree, default 0.35),
///   sharing the title row with no tolerance half-thumbs.
/// Supports immediate press haptics, division ticks, off-track/RMB drag cancel, and
/// independent double-tap reset on bottom thumb, top thumb, and header.
class TactileDualRulerSlider extends StatefulWidget {
  const TactileDualRulerSlider({
    super.key,
    required this.label,
    required this.value,
    required this.topValue,
    required this.min,
    required this.max,
    required this.defaultValue,
    this.topMin = 0.0,
    this.topMax = 1.0,
    this.defaultTopValue = 0.35,
    required this.onChanged,
    required this.onChangeEnd,
    this.precision = 2,
    this.suffix = '',
    this.divisions = 20,
    this.trackGradientColors,
    this.showCenterMarker = false,
    this.enabled = true,
    this.horizontalPadding = 10.0,
  });

  static const double _totalHeight = 64.0;
  static const double _grooveCy = 32.0;
  static const double _topThumbCy = 13.0;
  static const double _botThumbCy = 51.0;

  final String label;
  final double value;
  final double topValue;
  final double min;
  final double max;
  final double defaultValue;
  final double topMin;
  final double topMax;
  final double defaultTopValue;
  final ValueChanged<DualSliderValue> onChanged;
  final ValueChanged<DualSliderValue> onChangeEnd;
  final int precision;
  final String suffix;
  final int divisions;
  final List<Color>? trackGradientColors;
  final bool showCenterMarker;
  final bool enabled;
  final double horizontalPadding;

  @override
  State<TactileDualRulerSlider> createState() => _TactileDualRulerSliderState();
}

class _TactileDualRulerSliderState extends State<TactileDualRulerSlider> {
  static const Duration _doubleTapTimeout = Duration(milliseconds: 380);

  _DualDragPart? _activePart;
  _DualDragPart? _lastTapPart;
  Duration? _lastTapStamp;
  bool _dragCancelled = false;
  bool _movedDuringDrag = false;
  Offset _dragStartPos = Offset.zero;
  int _lastTick = -1;

  late DualSliderValue _beforeDrag = _currentPayload();
  late DualSliderValue _currentDrag = _currentPayload();

  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();

  DualSliderValue _currentPayload() => (
        value: widget.value,
        topValue: widget.topValue,
      );

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  double get _mainSpan => math.max(widget.max - widget.min, 1e-6);
  double get _topSpan => math.max(widget.topMax - widget.topMin, 1e-6);

  double _normMain(double v) => ((v - widget.min) / _mainSpan).clamp(0.0, 1.0).toDouble();
  double _normTop(double v) => ((v - widget.topMin) / _topSpan).clamp(0.0, 1.0).toDouble();

  double _distanceOutsideBox(Offset pos, double width, double height) {
    final dx = pos.dx < 0.0 ? -pos.dx : (pos.dx > width ? pos.dx - width : 0.0);
    final dy = pos.dy < 0.0 ? -pos.dy : (pos.dy > height ? pos.dy - height : 0.0);
    return math.sqrt(dx * dx + dy * dy);
  }

  _DualDragPart? _hitTestPart(Offset localPos, PointerDeviceKind kind, double width) {
    final pad = widget.horizontalPadding;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final isTouch = kind == PointerDeviceKind.touch || kind == PointerDeviceKind.stylus;
    final radius = isTouch ? 20.0 : 12.5;

    final mainX = pad + _normMain(widget.value) * trackW;
    final topX = pad + _normTop(widget.topValue) * trackW;

    if (localPos.dy < TactileDualRulerSlider._grooveCy - 4.0) {
      if ((localPos.dx - topX).abs() <= radius && localPos.dy >= (isTouch ? -6.0 : -2.0)) {
        return _DualDragPart.top;
      }
      return null;
    }
    if (localPos.dy <= TactileDualRulerSlider._totalHeight + (isTouch ? 6.0 : 2.0) &&
        (localPos.dx - mainX).abs() <= radius) {
      return _DualDragPart.main;
    }
    return null;
  }

  void _cancelActiveDrag() {
    if (_activePart == null || _dragCancelled) return;
    _dragCancelGuard.disarm();
    setState(() {
      _dragCancelled = true;
      _activePart = null;
      _currentDrag = _beforeDrag;
    });
    HapticFeedback.lightImpact();
    widget.onChanged(_beforeDrag);
  }

  void _onThumbDown(Offset localPos, PointerDeviceKind kind, double width, Duration timeStamp) {
    final part = _hitTestPart(localPos, kind, width);
    if (part == null) return;
    _beforeDrag = _currentPayload();
    _currentDrag = _beforeDrag;
    _dragStartPos = localPos;
    _movedDuringDrag = false;
    _dragCancelled = false;
    _lastTick = part == _DualDragPart.main
        ? (_normMain(_beforeDrag.value) * widget.divisions).round()
        : (_normTop(_beforeDrag.topValue) * widget.divisions).round();
    HapticFeedback.selectionClick();
    _dragCancelGuard.arm(_cancelActiveDrag);
    setState(() => _activePart = part);
  }

  void _onThumbMove(Offset localPos, double width, int buttons) {
    final part = _activePart;
    if (part == null || _dragCancelled) return;
    if ((buttons & kSecondaryMouseButton) != 0) {
      _cancelActiveDrag();
      return;
    }
    if (_distanceOutsideBox(localPos, width, TactileDualRulerSlider._totalHeight) >
        TactileRulerSlider.cancelDragDistance) {
      _cancelActiveDrag();
      return;
    }
    final deltaPx = localPos.dx - _dragStartPos.dx;
    if (!_movedDuringDrag) {
      if (deltaPx.abs() < 3.5) return;
      _movedDuringDrag = true;
      _lastTapPart = null;
      _lastTapStamp = null;
    }
    final pad = widget.horizontalPadding;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final deltaNorm = deltaPx / trackW;

    var nextMain = _beforeDrag.value;
    var nextTop = _beforeDrag.topValue;
    final double trackNorm;
    if (part == _DualDragPart.main) {
      nextMain = (_beforeDrag.value + deltaNorm * _mainSpan)
          .clamp(widget.min, widget.max)
          .toDouble();
      trackNorm = _normMain(nextMain);
    } else {
      nextTop = (_beforeDrag.topValue + deltaNorm * _topSpan)
          .clamp(widget.topMin, widget.topMax)
          .toDouble();
      trackNorm = _normTop(nextTop);
    }

    final payload = (value: nextMain, topValue: nextTop);
    _currentDrag = payload;
    final tick = (trackNorm * widget.divisions).round();
    if (tick != _lastTick) {
      _lastTick = tick;
      HapticFeedback.selectionClick();
    }
    widget.onChanged(payload);
  }

  void _onThumbUp(Duration timeStamp) {
    final part = _activePart;
    _dragCancelGuard.disarm();
    if (part == null || _dragCancelled) {
      _lastTapPart = null;
      _lastTapStamp = null;
      setState(() {
        _activePart = null;
        _dragCancelled = false;
      });
      return;
    }
    if (!_movedDuringDrag) {
      final isDoubleTap = _lastTapPart == part &&
          _lastTapStamp != null &&
          (timeStamp - _lastTapStamp!).abs() <= _doubleTapTimeout;
      setState(() => _activePart = null);
      if (isDoubleTap) {
        _lastTapPart = null;
        _lastTapStamp = null;
        HapticFeedback.selectionClick();
        final reset = part == _DualDragPart.main
            ? (
                value: widget.defaultValue.clamp(widget.min, widget.max).toDouble(),
                topValue: _beforeDrag.topValue,
              )
            : (
                value: _beforeDrag.value,
                topValue: widget.defaultTopValue.clamp(widget.topMin, widget.topMax).toDouble(),
              );
        widget.onChanged(reset);
        widget.onChangeEnd(reset);
      } else {
        _lastTapPart = part;
        _lastTapStamp = timeStamp;
      }
      return;
    }
    _lastTapPart = null;
    _lastTapStamp = null;
    setState(() => _activePart = null);
    widget.onChangeEnd(_currentDrag);
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final valStr = '${widget.value.toStringAsFixed(widget.precision)}${widget.suffix}';
    final topStr = widget.topValue.toStringAsFixed(widget.precision);

    return Opacity(
      opacity: widget.enabled ? 1.0 : 0.42,
      child: IgnorePointer(
        ignoring: !widget.enabled,
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 3),
          child: LayoutBuilder(
            builder: (context, constraints) {
              final width = constraints.maxWidth;
              return Listener(
                behavior: HitTestBehavior.translucent,
                onPointerDown: (e) {
                  if (_activePart != null && (e.buttons & kSecondaryMouseButton) != 0) {
                    _cancelActiveDrag();
                  }
                },
                child: SizedBox(
                  height: TactileDualRulerSlider._totalHeight,
                  width: width,
                  child: Stack(
                    clipBehavior: Clip.none,
                    children: [
                      Positioned(
                        left: 0,
                        right: 0,
                        top: 3,
                        child: GestureDetector(
                          behavior: HitTestBehavior.translucent,
                          onDoubleTap: () {
                            HapticFeedback.selectionClick();
                            final reset = (
                              value: widget.defaultValue.clamp(widget.min, widget.max).toDouble(),
                              topValue: widget.defaultTopValue
                                  .clamp(widget.topMin, widget.topMax)
                                  .toDouble(),
                            );
                            widget.onChanged(reset);
                            widget.onChangeEnd(reset);
                          },
                          child: Row(
                            children: [
                              Expanded(
                                child: Text(
                                  widget.label,
                                  style: theme.textTheme.bodySmall?.copyWith(fontSize: 12),
                                  overflow: TextOverflow.ellipsis,
                                ),
                              ),
                              Text(
                                '$valStr  /$topStr',
                                style: theme.textTheme.bodySmall?.copyWith(
                                  fontSize: 11.5,
                                  fontFeatures: const [FontFeature.tabularFigures()],
                                  color: theme.textTheme.bodyMedium?.color,
                                ),
                              ),
                            ],
                          ),
                        ),
                      ),
                      Positioned.fill(
                        child: RawGestureDetector(
                          behavior: HitTestBehavior.translucent,
                          gestures: <Type, GestureRecognizerFactory>{
                            _ImmediateThumbDragRecognizer:
                                GestureRecognizerFactoryWithHandlers<
                                    _ImmediateThumbDragRecognizer>(
                              () => _ImmediateThumbDragRecognizer(debugOwner: this),
                              (r) {
                                r.hitTestThumb =
                                    (pos, kind) => _hitTestPart(pos, kind, width) != null;
                                r.onThumbDown =
                                    (pos, kind, stamp) => _onThumbDown(pos, kind, width, stamp);
                                r.onThumbMove =
                                    (pos, _, btns) => _onThumbMove(pos, width, btns);
                                r.onThumbUp = (_, stamp) => _onThumbUp(stamp);
                                r.onThumbCancel = _cancelActiveDrag;
                              },
                            ),
                          },
                          child: CustomPaint(
                            painter: _TactileDualRulerPainter(
                              mainNorm: _normMain(widget.value),
                              topNorm: _normTop(widget.topValue),
                              activePart: _activePart,
                              divisions: widget.divisions,
                              isDark: isDark,
                              trackGradientColors: widget.trackGradientColors,
                              showCenterMarker: widget.showCenterMarker,
                              horizontalPadding: widget.horizontalPadding,
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              );
            },
          ),
        ),
      ),
    );
  }
}

class _TactileDualRulerPainter extends CustomPainter {
  const _TactileDualRulerPainter({
    required this.mainNorm,
    required this.topNorm,
    required this.activePart,
    required this.divisions,
    required this.isDark,
    this.trackGradientColors,
    this.showCenterMarker = false,
    this.horizontalPadding = 10.0,
  });

  final double mainNorm;
  final double topNorm;
  final _DualDragPart? activePart;
  final int divisions;
  final bool isDark;
  final List<Color>? trackGradientColors;
  final bool showCenterMarker;
  final double horizontalPadding;

  @override
  void paint(Canvas canvas, Size size) {
    final pad = horizontalPadding;
    final trackW = (size.width - pad * 2).clamp(1.0, double.infinity);
    final hasGradient = trackGradientColors != null && trackGradientColors!.length >= 2;
    final grooveHalfH = hasGradient ? 5.2 : 4.2;
    const grooveCy = TactileDualRulerSlider._grooveCy;
    final grooveTop = grooveCy - grooveHalfH;
    final grooveBot = grooveCy + grooveHalfH;

    _TactilePaintHelpers.paintGroove(
      canvas: canvas,
      pad: pad,
      trackW: trackW,
      grooveCy: grooveCy,
      grooveHalfH: grooveHalfH,
      isDark: isDark,
      trackGradientColors: trackGradientColors,
      showCenterMarker: showCenterMarker,
    );

    _TactilePaintHelpers.paintTicks(
      canvas: canvas,
      pad: pad,
      trackW: trackW,
      tickTop: grooveBot + 0.2,
      divisions: divisions,
      isDark: isDark,
    );

    final topX = pad + topNorm.clamp(0.0, 1.0) * trackW;
    _TactilePaintHelpers.paintMainThumb(
      canvas: canvas,
      thumbX: topX,
      thumbCy: TactileDualRulerSlider._topThumbCy,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: activePart == _DualDragPart.top,
      inverted: true,
    );

    final mainX = pad + mainNorm.clamp(0.0, 1.0) * trackW;
    _TactilePaintHelpers.paintMainThumb(
      canvas: canvas,
      thumbX: mainX,
      thumbCy: TactileDualRulerSlider._botThumbCy,
      grooveTop: grooveTop,
      grooveBot: grooveBot,
      isDark: isDark,
      isDragging: activePart == _DualDragPart.main,
      inverted: false,
    );
  }

  @override
  bool shouldRepaint(covariant _TactileDualRulerPainter oldDelegate) =>
      oldDelegate.mainNorm != mainNorm ||
      oldDelegate.topNorm != topNorm ||
      oldDelegate.activePart != activePart ||
      oldDelegate.divisions != divisions ||
      oldDelegate.isDark != isDark ||
      oldDelegate.trackGradientColors != trackGradientColors ||
      oldDelegate.showCenterMarker != showCenterMarker ||
      oldDelegate.horizontalPadding != horizontalPadding;
}

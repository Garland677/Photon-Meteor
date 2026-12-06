import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'desktop_drag_cancel_guard.dart';

/// Machined frosted anodized metal horizontal ruler slider with tactile haptic feedback,
/// optional logarithmic scale, right-click cancel, and off-track drag-away cancel (`cancelDragDistance`).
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
    this.precision = 2,
    this.suffix = '',
    this.divisions = 20,
    this.trackGradientColors,
    this.showCenterMarker = false,
    this.logarithmicScale = false,
    this.logStrength = 99.0,
    this.enabled = true,
  });

  static const double cancelDragDistance = 110.0;
  static const double _trackHeight = 32.0;

  static double normalizeValue(
    double value, {
    required double min,
    required double max,
    bool logarithmicScale = false,
    double logStrength = 99.0,
  }) {
    final span = max - min;
    if (span <= 1e-9) return 0.0;
    final u = ((value - min) / span).clamp(0.0, 1.0);
    if (!logarithmicScale || logStrength <= 1e-4) return u;
    return (math.log(1.0 + u * logStrength) / math.log(1.0 + logStrength)).clamp(0.0, 1.0);
  }

  static double denormalizeValue(
    double t, {
    required double min,
    required double max,
    bool logarithmicScale = false,
    double logStrength = 99.0,
  }) {
    final tc = t.clamp(0.0, 1.0);
    final u = (!logarithmicScale || logStrength <= 1e-4)
        ? tc
        : ((math.pow(1.0 + logStrength, tc).toDouble() - 1.0) / logStrength).clamp(0.0, 1.0);
    return (min + u * (max - min)).clamp(min, max);
  }

  final String label;
  final double value;
  final double min;
  final double max;
  final double defaultValue;
  final ValueChanged<double> onChanged;
  final ValueChanged<double> onChangeEnd;
  final int precision;
  final String suffix;
  final int divisions;
  final List<Color>? trackGradientColors;
  final bool showCenterMarker;
  final bool logarithmicScale;
  final double logStrength;
  final bool enabled;

  @override
  State<TactileRulerSlider> createState() => _TactileRulerSliderState();
}

class _TactileRulerSliderState extends State<TactileRulerSlider> {
  int _lastTick = -1;
  bool _dragging = false;
  bool _dragCancelled = false;
  double _valueBeforeDrag = 0.0;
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

  void _handleLocalX(double dx, double width, {required bool isStart}) {
    const pad = 10.0;
    final trackW = (width - pad * 2).clamp(1.0, double.infinity);
    final t = ((dx - pad) / trackW).clamp(0.0, 1.0);
    final nextVal = _denormalize(t);
    _dragValue = nextVal;
    final tick = (t * widget.divisions).round();
    if (isStart) {
      _lastTick = tick;
      setState(() => _dragging = true);
    } else if (tick != _lastTick) {
      _lastTick = tick;
      HapticFeedback.selectionClick();
    }
    widget.onChanged(nextVal);
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final norm = _normalize(widget.value);
    final valueText = '${widget.value.toStringAsFixed(widget.precision)}${widget.suffix}';

    return Opacity(
      opacity: widget.enabled ? 1.0 : 0.42,
      child: IgnorePointer(
        ignoring: !widget.enabled,
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 4),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              GestureDetector(
                onDoubleTap: () {
                  HapticFeedback.selectionClick();
                  widget.onChanged(widget.defaultValue);
                  widget.onChangeEnd(widget.defaultValue);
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
                    onPointerMove: (e) {
                      if (!_dragging || _dragCancelled) return;
                      if ((e.buttons & kSecondaryMouseButton) != 0) {
                        _cancelActiveDrag();
                        return;
                      }
                      if (_distanceOutsideTrack(
                              e.localPosition, width, TactileRulerSlider._trackHeight) >
                          TactileRulerSlider.cancelDragDistance) {
                        _cancelActiveDrag();
                      }
                    },
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onHorizontalDragStart: (d) {
                        _valueBeforeDrag = widget.value;
                        _dragCancelled = false;
                        _dragCancelGuard.arm(_cancelActiveDrag);
                        _handleLocalX(d.localPosition.dx, width, isStart: true);
                      },
                      onHorizontalDragUpdate: (d) {
                        if (_dragCancelled || !_dragging) return;
                        if (_distanceOutsideTrack(
                                d.localPosition, width, TactileRulerSlider._trackHeight) >
                            TactileRulerSlider.cancelDragDistance) {
                          _cancelActiveDrag();
                          return;
                        }
                        _handleLocalX(d.localPosition.dx, width, isStart: false);
                      },
                      onHorizontalDragEnd: (_) {
                        _dragCancelGuard.disarm();
                        if (_dragging && !_dragCancelled) {
                          setState(() => _dragging = false);
                          widget.onChangeEnd(_dragValue);
                        } else {
                          setState(() {
                            _dragging = false;
                            _dragCancelled = false;
                          });
                        }
                      },
                      onHorizontalDragCancel: _cancelActiveDrag,
                      onTapUp: (d) {
                        _handleLocalX(d.localPosition.dx, width, isStart: false);
                        setState(() {
                          _dragging = false;
                          _dragCancelled = false;
                        });
                        widget.onChangeEnd(_dragValue);
                      },
                      onDoubleTap: () {
                        HapticFeedback.selectionClick();
                        widget.onChanged(widget.defaultValue);
                        widget.onChangeEnd(widget.defaultValue);
                      },
                      child: SizedBox(
                        height: TactileRulerSlider._trackHeight,
                        width: width,
                        child: CustomPaint(
                          painter: _TactileRulerPainter(
                            norm: norm,
                            divisions: widget.divisions,
                            isDark: isDark,
                            isDragging: _dragging,
                            accentColor: widget.enabled
                                ? theme.colorScheme.primary
                                : theme.disabledColor,
                            borderColor: theme.dividerColor,
                            trackGradientColors: widget.trackGradientColors,
                            showCenterMarker: widget.showCenterMarker,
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
    required this.accentColor,
    required this.borderColor,
    this.trackGradientColors,
    this.showCenterMarker = false,
  });

  final double norm;
  final int divisions;
  final bool isDark;
  final bool isDragging;
  final Color accentColor;
  final Color borderColor;
  final List<Color>? trackGradientColors;
  final bool showCenterMarker;

  @override
  void paint(Canvas canvas, Size size) {
    const pad = 10.0;
    final trackW = (size.width - pad * 2).clamp(1.0, double.infinity);
    final cy = size.height * 0.56;
    final hasGradient = trackGradientColors != null && trackGradientColors!.length >= 2;
    final grooveHalfH = hasGradient ? 4.6 : 3.8;

    // CNC-milled recessed metallic slot
    final grooveOuter = Rect.fromLTWH(pad, cy - grooveHalfH, trackW, grooveHalfH * 2.0);
    final grooveRect = RRect.fromRectAndRadius(grooveOuter, Radius.circular(grooveHalfH));

    // Bottom bright anodized chamfer reflection under groove
    canvas.drawLine(
      Offset(pad + 2, cy + grooveHalfH + 0.8),
      Offset(pad + trackW - 2, cy + grooveHalfH + 0.8),
      Paint()
        ..color = Colors.white.withValues(alpha: isDark ? 0.08 : 0.72)
        ..strokeWidth = 1.0,
    );

    if (hasGradient) {
      canvas.drawRRect(
        grooveRect,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.centerLeft,
            end: Alignment.centerRight,
            colors: trackGradientColors!,
          ).createShader(grooveOuter),
      );
      // Recessed top shadow tint inside color gradient groove
      canvas.drawRRect(
        grooveRect,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [
              Colors.black.withValues(alpha: 0.32),
              Colors.transparent,
            ],
          ).createShader(grooveOuter),
      );
    } else {
      canvas.drawRRect(
        grooveRect,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: isDark
                ? const [Color(0xFF0B0C10), Color(0xFF171A21)]
                : const [Color(0xFFB5BCC7), Color(0xFFD5DAE3)],
          ).createShader(grooveOuter),
      );
    }

    // Machined bezel stroke around groove
    canvas.drawRRect(
      grooveRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 0.9
        ..color = isDark
            ? Colors.black.withValues(alpha: 0.65)
            : const Color(0xFF8F97A4).withValues(alpha: 0.85),
    );

    // Anodized inlaid active indicator bar
    final thumbX = pad + norm * trackW;
    if (!hasGradient && thumbX > pad + 1.5) {
      final fillOuter = Rect.fromLTRB(pad + 1.5, cy - 1.8, thumbX, cy + 1.8);
      canvas.drawRRect(
        RRect.fromRectAndRadius(fillOuter, const Radius.circular(1.8)),
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [
              accentColor.withValues(alpha: 0.85),
              accentColor.withValues(alpha: 0.42),
            ],
          ).createShader(fillOuter),
      );
    } else if (hasGradient && showCenterMarker) {
      final midX = pad + trackW * 0.5;
      canvas.drawLine(
        Offset(midX, cy - grooveHalfH - 1.5),
        Offset(midX, cy + grooveHalfH + 1.5),
        Paint()
          ..color = (isDark ? const Color(0xFFE0E5EE) : const Color(0xFF3E4652))
              .withValues(alpha: 0.80)
          ..strokeWidth = 1.4,
      );
    }

    // Laser-etched 20-division ruler tick marks with engraved relief
    final tickShadow = Paint()
      ..color = Colors.black.withValues(alpha: isDark ? 0.55 : 0.16)
      ..strokeWidth = 1.0;
    final tickPaintMajor = Paint()
      ..color = isDark ? const Color(0xFF8C94A4) : const Color(0xFF5D6573)
      ..strokeWidth = 1.05;
    final tickPaintMinor = Paint()
      ..color = isDark ? const Color(0xFF545B68) : const Color(0xFF98A0AE)
      ..strokeWidth = 0.85;

    for (var i = 0; i <= divisions; i++) {
      final x = pad + (i / divisions) * trackW;
      final isMajor = i % 5 == 0;
      final top = isMajor ? cy - 12.2 : cy - 9.2;
      final bot = cy - 4.6;
      canvas.drawLine(Offset(x + 0.6, top + 0.4), Offset(x + 0.6, bot), tickShadow);
      canvas.drawLine(
        Offset(x, top),
        Offset(x, bot),
        isMajor ? tickPaintMajor : tickPaintMinor,
      );
    }

    // Frosted brushed metal thumb cap with realistic cast shadow & chamfered bevel
    final thumbOuter = Rect.fromCenter(center: Offset(thumbX, cy), width: 17.5, height: 22.0);
    final thumbRect = RRect.fromRectAndRadius(thumbOuter, const Radius.circular(3.5));

    // Soft cast shadow onto panel
    canvas.drawRRect(
      RRect.fromRectAndRadius(thumbOuter.shift(const Offset(0.0, 2.2)), const Radius.circular(4.0)),
      Paint()
        ..color = Colors.black.withValues(alpha: isDark ? 0.62 : 0.24)
        ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 3.8),
    );

    // Anodized vertical brushed alloy body
    final thumbGrad = LinearGradient(
      begin: Alignment.topCenter,
      end: Alignment.bottomCenter,
      stops: const [0.0, 0.18, 0.52, 0.86, 1.0],
      colors: isDark
          ? const [
              Color(0xFF636A7B),
              Color(0xFF474D5B),
              Color(0xFF393E4A),
              Color(0xFF282C35),
              Color(0xFF20232B),
            ]
          : const [
              Color(0xFFFFFFFF),
              Color(0xFFF0F3F7),
              Color(0xFFE0E5EC),
              Color(0xFFC8CFD9),
              Color(0xFFB7BFCC),
            ],
    );
    canvas.drawRRect(
      thumbRect,
      Paint()..shader = thumbGrad.createShader(thumbOuter),
    );

    // Crisp top specular bevel and knurl micro-grooves inside thumb
    canvas.save();
    canvas.clipRRect(thumbRect);
    // Crisp top specular bevel inside thumb
    canvas.drawLine(
      Offset(thumbOuter.left + 1.5, thumbOuter.top + 1.0),
      Offset(thumbOuter.right - 1.5, thumbOuter.top + 1.0),
      Paint()
        ..color = Colors.white.withValues(alpha: isDark ? 0.28 : 0.90)
        ..strokeWidth = 1.0,
    );
    // Flanking machined knurl micro-grooves
    final knurlPaint = Paint()
      ..color = Colors.black.withValues(alpha: isDark ? 0.34 : 0.14)
      ..strokeWidth = 0.8;
    canvas.drawLine(Offset(thumbX - 4.2, cy - 5.0), Offset(thumbX - 4.2, cy + 5.0), knurlPaint);
    canvas.drawLine(Offset(thumbX + 4.2, cy - 5.0), Offset(thumbX + 4.2, cy + 5.0), knurlPaint);
    canvas.restore();

    // Chamfered rim border (highlights subtly when dragging)
    canvas.drawRRect(
      thumbRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = isDragging ? 1.25 : 0.95
        ..color = isDragging
            ? accentColor.withValues(alpha: 0.85)
            : (isDark ? const Color(0xFF777F93) : const Color(0xFF9EA6B3)),
    );

    // Precision inlaid center indicator notch
    if (isDragging) {
      canvas.drawLine(
        Offset(thumbX, cy - 6.0),
        Offset(thumbX, cy + 6.0),
        Paint()
          ..color = accentColor.withValues(alpha: 0.45)
          ..strokeWidth = 3.2
          ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 2.0),
      );
    }
    canvas.drawLine(
      Offset(thumbX, cy - 5.5),
      Offset(thumbX, cy + 5.5),
      Paint()
        ..color = accentColor
        ..strokeWidth = 1.7
        ..strokeCap = StrokeCap.round,
    );
  }

  @override
  bool shouldRepaint(covariant _TactileRulerPainter oldDelegate) =>
      oldDelegate.norm != norm ||
      oldDelegate.isDark != isDark ||
      oldDelegate.isDragging != isDragging ||
      oldDelegate.divisions != divisions ||
      oldDelegate.accentColor != accentColor ||
      oldDelegate.trackGradientColors != trackGradientColors ||
      oldDelegate.showCenterMarker != showCenterMarker;
}


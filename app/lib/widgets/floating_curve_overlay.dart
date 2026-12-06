import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/curve_math.dart';
import '../models/edit_document.dart';
import 'desktop_drag_cancel_guard.dart';
import 'spectrum_bar.dart';
import 'tactile_ruler_slider.dart';

enum CurveAxisKind {
  /// Input luma or Curve A: log exposure [-6, 6] -> log exposure [-6, 6], tangent extrapolated
  exposureToExposure,

  /// Curve B: log exposure [-6, 6] -> absolute visible color hue [0, 1] (closed loop incl. magenta)
  exposureToVisibleColor,

  /// Filter absorption: wavelength [380, 780] nm -> absorption [0, 1], horizontal clamped
  wavelengthAbsorb,
}

/// Transparent fixed-square curve editor overlay placed at the bottom-right while preview expands.
/// Includes an outer 18 dp touch-margin ring around the square plot so edge points are effortless
/// to grab, plus tap-to-snap point insertion without disturbing the curve until dragged.
class FloatingCurveOverlay extends StatefulWidget {
  const FloatingCurveOverlay({
    super.key,
    required this.title,
    required this.initialCurve,
    required this.defaultCurve,
    required this.axisKind,
    this.outputSoftness = 0.0,
    this.defaultOutputSoftness = 0.04,
    this.onOutputSoftnessChanged,
    required this.onLiveChanged,
    required this.onConfirm,
    required this.onCancel,
  });

  final String title;
  final Curve1D initialCurve;
  final Curve1D defaultCurve;
  final CurveAxisKind axisKind;
  final double outputSoftness;
  final double defaultOutputSoftness;
  final ValueChanged<double>? onOutputSoftnessChanged;
  final ValueChanged<Curve1D> onLiveChanged;
  final ValueChanged<Curve1D> onConfirm;
  final VoidCallback onCancel;

  static const Key containerKey = ValueKey<String>('floating_curve_container');
  static const Key plotCanvasKey = ValueKey<String>('floating_curve_plot_canvas');
  static const Key outerHitAreaKey = ValueKey<String>('floating_curve_outer_hit_area');
  static const Key outputSoftnessSliderKey = ValueKey<String>('curve_b_output_softness_slider');
  static const double outerHitPadding = 18.0;

  @override
  State<FloatingCurveOverlay> createState() => _FloatingCurveOverlayState();
}

class _FloatingCurveOverlayState extends State<FloatingCurveOverlay> {
  late List<CurvePoint> _points;
  late double _outputSoftness;
  int? _activeIdx;
  DateTime? _lastPointTapTime;
  int? _lastPointTapIdx;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();
  List<CurvePoint>? _pointsBeforeDrag;
  bool _dragCancelled = false;

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  double get _xMin => widget.axisKind == CurveAxisKind.wavelengthAbsorb ? 380.0 : -6.0;
  double get _xMax => widget.axisKind == CurveAxisKind.wavelengthAbsorb ? 780.0 : 6.0;
  double get _yMin => widget.axisKind == CurveAxisKind.exposureToExposure ? -6.0 : 0.0;
  double get _yMax => widget.axisKind == CurveAxisKind.exposureToExposure ? 6.0 : 1.0;

  CurveExtrapolation get _mode =>
      widget.axisKind == CurveAxisKind.exposureToExposure
          ? CurveExtrapolation.tangent
          : CurveExtrapolation.horizontalClamp;

  @override
  void initState() {
    super.initState();
    _points = _normalizeBoundaryPoints(widget.initialCurve.points);
    _outputSoftness = widget.outputSoftness;
  }

  List<CurvePoint> _normalizeBoundaryPoints(List<CurvePoint> raw) {
    if (raw.isEmpty) {
      return List<CurvePoint>.from(widget.defaultCurve.points);
    }
    return Curve1D(points: raw)
        .normalizedWithBounds(
          xMin: _xMin,
          xMax: _xMax,
          mode: _mode,
          minY: _yMin,
          maxY: _yMax,
        )
        .points;
  }

  Curve1D get _currentCurve => Curve1D(points: _points);

  Offset _toCanvas(CurvePoint pt, Size plotSize) {
    final nx = ((pt.x - _xMin) / (_xMax - _xMin)).clamp(0.0, 1.0);
    final ny = ((pt.y - _yMin) / (_yMax - _yMin)).clamp(0.0, 1.0);
    return Offset(nx * plotSize.width, (1.0 - ny) * plotSize.height);
  }

  Offset _toPlotLocal(Offset outerLocal) {
    return outerLocal -
        const Offset(FloatingCurveOverlay.outerHitPadding, FloatingCurveOverlay.outerHitPadding);
  }

  CurvePoint _fromPlotLocal(Offset plotLocal, Size plotSize) {
    final nx = (plotLocal.dx / plotSize.width).clamp(0.0, 1.0);
    final ny = (1.0 - (plotLocal.dy / plotSize.height)).clamp(0.0, 1.0);
    return CurvePoint(
      x: _xMin + nx * (_xMax - _xMin),
      y: _yMin + ny * (_yMax - _yMin),
    );
  }

  int _insertPointSnappedToCurve(double rawX) {
    final minGap = (_xMax - _xMin) * 0.015;
    final clampedX = rawX.clamp(_xMin + minGap, _xMax - minGap);
    final snappedY = evaluateCurvePchip(
      _currentCurve,
      clampedX,
      _mode,
      minY: _yMin,
      maxY: _yMax,
    ).clamp(_yMin, _yMax);
    final inserted = CurvePoint(x: clampedX, y: snappedY);
    _points.add(inserted);
    _points.sort((a, b) => a.x.compareTo(b.x));
    return _points.indexOf(inserted);
  }

  void _onTapUp(TapUpDetails details, Size plotSize) {
    final plotLocal = _toPlotLocal(details.localPosition);
    final hitIdx = _findNearestPoint(plotLocal, plotSize, radius: 24.0);
    if (hitIdx != null) {
      final now = DateTime.now();
      final isDoubleTap = _lastPointTapIdx == hitIdx &&
          _lastPointTapTime != null &&
          now.difference(_lastPointTapTime!) < const Duration(milliseconds: 380);
      if (isDoubleTap && hitIdx > 0 && hitIdx < _points.length - 1 && _points.length > 2) {
        setState(() {
          _points.removeAt(hitIdx);
          _activeIdx = null;
          _lastPointTapIdx = null;
          _lastPointTapTime = null;
        });
        widget.onLiveChanged(_currentCurve);
        return;
      }
      _lastPointTapIdx = hitIdx;
      _lastPointTapTime = now;
      setState(() => _activeIdx = hitIdx);
      return;
    }
    _lastPointTapIdx = null;
    _lastPointTapTime = null;
    final pt = _fromPlotLocal(plotLocal, plotSize);
    final idx = _insertPointSnappedToCurve(pt.x);
    setState(() => _activeIdx = idx);
    widget.onLiveChanged(_currentCurve);
  }

  void _cancelActiveDrag() {
    if (_pointsBeforeDrag == null || _dragCancelled) return;
    _dragCancelGuard.disarm();
    final restored = List<CurvePoint>.from(_pointsBeforeDrag!);
    setState(() {
      _points = restored;
      _activeIdx = null;
      _dragCancelled = true;
      _pointsBeforeDrag = null;
    });
    HapticFeedback.lightImpact();
    widget.onLiveChanged(_currentCurve);
  }

  void _onPanStart(DragStartDetails details, Size plotSize) {
    _dragCancelled = false;
    _pointsBeforeDrag = List<CurvePoint>.from(_points);
    final plotLocal = _toPlotLocal(details.localPosition);
    final hitIdx = _findNearestPoint(plotLocal, plotSize, radius: 24.0);
    if (hitIdx != null) {
      setState(() => _activeIdx = hitIdx);
      _dragCancelGuard.arm(_cancelActiveDrag);
      return;
    }
    // Snap onto existing curve first, then update only when the user actually drags.
    final pt = _fromPlotLocal(plotLocal, plotSize);
    final idx = _insertPointSnappedToCurve(pt.x);
    setState(() => _activeIdx = idx);
    _dragCancelGuard.arm(_cancelActiveDrag);
    widget.onLiveChanged(_currentCurve);
  }

  void _onPanUpdate(DragUpdateDetails details, Size plotSize) {
    if (_dragCancelled) return;
    final idx = _activeIdx;
    if (idx == null || idx < 0 || idx >= _points.length) return;
    final plotLocal = _toPlotLocal(details.localPosition);
    final pt = _fromPlotLocal(plotLocal, plotSize);
    final minGap = (_xMax - _xMin) * 0.015;

    final double nextX;
    if (idx == 0 && (_points.first.x - _xMin).abs() <= minGap) {
      nextX = _xMin;
    } else if (idx == _points.length - 1 && (_points.last.x - _xMax).abs() <= minGap) {
      nextX = _xMax;
    } else {
      final minAllowedX = idx == 0 ? _xMin : _points[idx - 1].x + minGap;
      final maxAllowedX = idx == _points.length - 1 ? _xMax : _points[idx + 1].x - minGap;
      nextX = pt.x.clamp(minAllowedX, maxAllowedX);
    }

    final clamped = CurvePoint(
      x: nextX,
      y: pt.y.clamp(_yMin, _yMax),
    );
    setState(() {
      _points[idx] = clamped;
    });
    widget.onLiveChanged(_currentCurve);
  }

  int? _findNearestPoint(Offset plotLocal, Size plotSize, {required double radius}) {
    var bestDist = radius;
    int? bestIdx;
    for (var i = 0; i < _points.length; i++) {
      final d = (_toCanvas(_points[i], plotSize) - plotLocal).distance;
      if (d <= bestDist) {
        bestDist = d;
        bestIdx = i;
      }
    }
    return bestIdx;
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final mqSize = MediaQuery.of(context).size;

    const pad = FloatingCurveOverlay.outerHitPadding;
    final hasLeftBar = widget.axisKind == CurveAxisKind.exposureToVisibleColor;
    final hasBottomBar = widget.axisKind == CurveAxisKind.wavelengthAbsorb;
    final chromeH = (hasBottomBar ? 174.0 : (hasLeftBar ? 222.0 : 150.0)) + pad * 2;
    final chromeW = (hasLeftBar ? 82.0 : 58.0) + pad * 2;
    final maxSideByScreen = math.min(mqSize.width - chromeW, mqSize.height - chromeH);
    final plotSide = math.min(420.0, maxSideByScreen).clamp(170.0, 420.0);
    final hitSide = plotSide + pad * 2;
    final cardWidth = hitSide + (hasLeftBar ? 20.0 : 0.0) + 30.0;

    const haloShadows = <Shadow>[
      Shadow(color: Color(0xD9000000), blurRadius: 4, offset: Offset(0, 1)),
    ];

    return Material(
      color: Colors.transparent,
      child: SizedBox(
        width: cardWidth,
        child: Container(
          key: FloatingCurveOverlay.containerKey,
          padding: const EdgeInsets.all(14),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      widget.title,
                      style: theme.textTheme.titleMedium?.copyWith(
                        fontSize: 14,
                        color: Colors.white,
                        fontWeight: FontWeight.w600,
                        shadows: haloShadows,
                      ),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  TextButton(
                    style: TextButton.styleFrom(
                      foregroundColor: Colors.white,
                    ),
                    onPressed: () {
                      setState(() {
                        _points = List<CurvePoint>.from(widget.defaultCurve.points);
                        _outputSoftness = widget.defaultOutputSoftness;
                        _activeIdx = null;
                      });
                      widget.onLiveChanged(_currentCurve);
                      if (hasLeftBar) {
                        widget.onOutputSoftnessChanged?.call(_outputSoftness);
                      }
                    },
                    child: Text(
                      l10n.curveReset,
                      style: const TextStyle(shadows: haloShadows),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 2),
              Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (hasLeftBar) ...[
                    Padding(
                      padding: const EdgeInsets.only(top: pad, bottom: pad),
                      child: Container(
                        height: plotSide,
                        width: 16,
                        decoration: BoxDecoration(
                          borderRadius: BorderRadius.circular(5),
                          border: Border.all(
                            color: Colors.black.withValues(alpha: 0.72),
                            width: 1.0,
                          ),
                        ),
                        child: SpectrumBar(
                          axis: Axis.vertical,
                          isFullHueWheel: true,
                          curveB: _currentCurve,
                          outputSoftness: _outputSoftness,
                          width: 16,
                        ),
                      ),
                    ),
                    const SizedBox(width: 4),
                  ],
                  SizedBox(
                    key: FloatingCurveOverlay.outerHitAreaKey,
                    width: hitSide,
                    height: hitSide,
                    child: Listener(
                      behavior: HitTestBehavior.translucent,
                      onPointerDown: (e) {
                        if (_pointsBeforeDrag != null && (e.buttons & kSecondaryMouseButton) != 0) {
                          _cancelActiveDrag();
                        }
                      },
                      onPointerMove: (e) {
                        if (_pointsBeforeDrag != null && (e.buttons & kSecondaryMouseButton) != 0) {
                          _cancelActiveDrag();
                        }
                      },
                      child: GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTapUp: (d) => _onTapUp(d, Size(plotSide, plotSide)),
                        onPanStart: (d) => _onPanStart(d, Size(plotSide, plotSide)),
                        onPanUpdate: (d) => _onPanUpdate(d, Size(plotSide, plotSide)),
                        onPanEnd: (_) {
                          _dragCancelGuard.disarm();
                          setState(() {
                            _activeIdx = null;
                            _pointsBeforeDrag = null;
                            _dragCancelled = false;
                          });
                        },
                        onPanCancel: () {
                          if (_pointsBeforeDrag != null && !_dragCancelled) {
                            _cancelActiveDrag();
                          } else {
                            _dragCancelGuard.disarm();
                            setState(() {
                              _activeIdx = null;
                              _pointsBeforeDrag = null;
                              _dragCancelled = false;
                            });
                          }
                        },
                        child: Padding(
                        padding: const EdgeInsets.all(pad),
                        child: SizedBox(
                          key: FloatingCurveOverlay.plotCanvasKey,
                          width: plotSide,
                          height: plotSide,
                          child: CustomPaint(
                            size: Size(plotSide, plotSide),
                            painter: _CurveCanvasPainter(
                              curve: _currentCurve,
                              axisKind: widget.axisKind,
                              xMin: _xMin,
                              xMax: _xMax,
                              yMin: _yMin,
                              yMax: _yMax,
                              mode: _mode,
                              activeIdx: _activeIdx,
                              accent: theme.colorScheme.primary,
                            ),
                          ),
                        ),
                      ),
                    ),
                    ),
                  ),
                ],
              ),
              if (hasBottomBar) ...[
                Padding(
                  padding: EdgeInsets.only(left: hasLeftBar ? pad + 20 : pad, right: pad),
                  child: Container(
                    width: plotSide,
                    height: 16,
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(5),
                      border: Border.all(
                        color: Colors.black.withValues(alpha: 0.72),
                        width: 1.0,
                      ),
                    ),
                    child: SpectrumBar(
                      axis: Axis.horizontal,
                      filterCurve: _currentCurve,
                      height: 16,
                    ),
                  ),
                ),
              ],
              if (hasLeftBar) ...[
                TactileRulerSlider(
                  key: FloatingCurveOverlay.outputSoftnessSliderKey,
                  label: l10n.outputSoftness,
                  value: _outputSoftness,
                  min: 0.0,
                  max: 1.0,
                  defaultValue: widget.defaultOutputSoftness,
                  onChanged: (v) {
                    setState(() => _outputSoftness = v);
                    widget.onOutputSoftnessChanged?.call(v);
                  },
                  onChangeEnd: (v) {
                    setState(() => _outputSoftness = v);
                    widget.onOutputSoftnessChanged?.call(v);
                  },
                ),
              ],
              const SizedBox(height: 8),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  OutlinedButton(
                    style: OutlinedButton.styleFrom(
                      foregroundColor: Colors.white,
                      side: BorderSide(
                        color: Colors.white.withValues(alpha: 0.80),
                        width: 1.2,
                      ),
                    ),
                    onPressed: widget.onCancel,
                    child: Text(
                      l10n.curveCancel,
                      style: const TextStyle(shadows: haloShadows),
                    ),
                  ),
                  const SizedBox(width: 10),
                  FilledButton(
                    onPressed: () => widget.onConfirm(_currentCurve),
                    child: Text(l10n.curveConfirm),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _CurveCanvasPainter extends CustomPainter {
  const _CurveCanvasPainter({
    required this.curve,
    required this.axisKind,
    required this.xMin,
    required this.xMax,
    required this.yMin,
    required this.yMax,
    required this.mode,
    required this.activeIdx,
    required this.accent,
  });

  final Curve1D curve;
  final CurveAxisKind axisKind;
  final double xMin;
  final double xMax;
  final double yMin;
  final double yMax;
  final CurveExtrapolation mode;
  final int? activeIdx;
  final Color accent;

  @override
  void paint(Canvas canvas, Size size) {
    final gridShadowPaint = Paint()
      ..color = Colors.black.withValues(alpha: 0.48)
      ..strokeWidth = 2.2;
    final gridPaint = Paint()
      ..color = Colors.white.withValues(alpha: 0.62)
      ..strokeWidth = 0.85;

    // 4x4 grid with dark halo + crisp light stroke for visibility over any photo
    for (var i = 0; i <= 4; i++) {
      final x = size.width * (i / 4.0);
      final y = size.height * (i / 4.0);
      canvas.drawLine(Offset(x, 0), Offset(x, size.height), gridShadowPaint);
      canvas.drawLine(Offset(0, y), Offset(size.width, y), gridShadowPaint);
      canvas.drawLine(Offset(x, 0), Offset(x, size.height), gridPaint);
      canvas.drawLine(Offset(0, y), Offset(size.width, y), gridPaint);
    }

    // Diagonal identity reference for exposure-to-exposure curves
    if (axisKind == CurveAxisKind.exposureToExposure) {
      canvas.drawLine(
        Offset(0, size.height),
        Offset(size.width, 0),
        Paint()
          ..color = Colors.black.withValues(alpha: 0.52)
          ..strokeWidth = 2.4,
      );
      canvas.drawLine(
        Offset(0, size.height),
        Offset(size.width, 0),
        Paint()
          ..color = Colors.white.withValues(alpha: 0.82)
          ..strokeWidth = 1.0,
      );
    }

    // Evaluate symmetric monotone Hermite curve across canvas
    const samples = 140;
    if (axisKind == CurveAxisKind.exposureToVisibleColor) {
      Offset? prev;
      final shadowPaint = Paint()
        ..color = Colors.black.withValues(alpha: 0.60)
        ..strokeWidth = 4.6
        ..strokeCap = StrokeCap.round;
      for (var i = 0; i <= samples; i++) {
        final nx = i / samples;
        final x = xMin + nx * (xMax - xMin);
        final y = evaluateCurvePchip(curve, x, mode, minY: yMin, maxY: yMax);
        final ny = ((y - yMin) / (yMax - yMin)).clamp(0.0, 1.0);
        final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
        if (prev != null) {
          canvas.drawLine(prev, pt, shadowPaint);
          canvas.drawLine(
            prev,
            pt,
            Paint()
              ..color = hueNormToColor(y)
              ..strokeWidth = 2.6
              ..strokeCap = StrokeCap.round,
          );
        }
        prev = pt;
      }
    } else {
      final path = Path();
      for (var i = 0; i <= samples; i++) {
        final nx = i / samples;
        final x = xMin + nx * (xMax - xMin);
        final y = evaluateCurvePchip(curve, x, mode, minY: yMin, maxY: yMax);
        final ny = ((y - yMin) / (yMax - yMin)).clamp(0.0, 1.0);
        final px = nx * size.width;
        final py = (1.0 - ny) * size.height;
        if (i == 0) {
          path.moveTo(px, py);
        } else {
          path.lineTo(px, py);
        }
      }
      canvas.drawPath(
        path,
        Paint()
          ..color = Colors.black.withValues(alpha: 0.60)
          ..style = PaintingStyle.stroke
          ..strokeWidth = 4.4
          ..strokeCap = StrokeCap.round,
      );
      canvas.drawPath(
        path,
        Paint()
          ..color = Color.lerp(accent, Colors.white, 0.35)!
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2.2
          ..strokeCap = StrokeCap.round,
      );
    }

    // Control points with dark outer halo + colored ring + crisp light core
    for (var i = 0; i < curve.points.length; i++) {
      final pt = curve.points[i];
      final nx = ((pt.x - xMin) / (xMax - xMin)).clamp(0.0, 1.0);
      final ny = ((pt.y - yMin) / (yMax - yMin)).clamp(0.0, 1.0);
      final center = Offset(nx * size.width, (1.0 - ny) * size.height);
      final isSel = i == activeIdx;
      final dotColor = axisKind == CurveAxisKind.exposureToVisibleColor
          ? hueNormToColor(pt.y)
          : Color.lerp(accent, Colors.white, 0.25)!;

      canvas.drawCircle(
        center,
        isSel ? 9.5 : 7.8,
        Paint()..color = Colors.black.withValues(alpha: 0.78),
      );
      canvas.drawCircle(
        center,
        isSel ? 7.2 : 5.8,
        Paint()..color = isSel ? Colors.white : dotColor,
      );
      canvas.drawCircle(
        center,
        isSel ? 4.2 : 3.0,
        Paint()..color = isSel ? dotColor : Colors.white,
      );
    }
  }

  @override
  bool shouldRepaint(covariant _CurveCanvasPainter oldDelegate) => true;
}

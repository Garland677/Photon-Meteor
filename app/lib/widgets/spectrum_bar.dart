import 'dart:math' as math;

import 'package:flutter/material.dart';

import '../models/curve_math.dart';
import '../models/edit_document.dart';

/// Displays a CIE 380-780 nm spectral bar, a transmitted filter output bar, or a full closed
/// visible-hue bar for Curve B. Uncovered regions render as pure black (`#000000`).
class SpectrumBar extends StatelessWidget {
  const SpectrumBar({
    super.key,
    this.axis = Axis.horizontal,
    this.sources,
    this.strayLightTolerance = 0.0,
    this.isFullHueWheel = false,
    this.curveB,
    this.outputSoftness = 0.0,
    this.filterCurve,
    this.height = 14,
    this.width = 14,
  });

  final Axis axis;
  final List<WavelengthSource>? sources;
  final double strayLightTolerance;
  final bool isFullHueWheel;
  final Curve1D? curveB;
  final double outputSoftness;
  final Curve1D? filterCurve;
  final double height;
  final double width;

  @override
  Widget build(BuildContext context) {
    return ClipRRect(
      borderRadius: BorderRadius.circular(4),
      child: SizedBox(
        height: axis == Axis.horizontal ? height : double.infinity,
        width: axis == Axis.vertical ? width : double.infinity,
        child: CustomPaint(
          painter: _SpectrumBarPainter(
            axis: axis,
            sources: sources,
            strayLightTolerance: strayLightTolerance,
            isFullHueWheel: isFullHueWheel,
            curveB: curveB,
            outputSoftness: outputSoftness,
            filterCurve: filterCurve,
          ),
        ),
      ),
    );
  }
}

class _SpectrumBarPainter extends CustomPainter {
  const _SpectrumBarPainter({
    required this.axis,
    this.sources,
    this.strayLightTolerance = 0.0,
    this.isFullHueWheel = false,
    this.curveB,
    this.outputSoftness = 0.0,
    this.filterCurve,
  });

  final Axis axis;
  final List<WavelengthSource>? sources;
  final double strayLightTolerance;
  final bool isFullHueWheel;
  final Curve1D? curveB;
  final double outputSoftness;
  final Curve1D? filterCurve;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    if (!isFullHueWheel && sources != null && axis == Axis.horizontal) {
      // Uncovered wavelengths render strictly black (#000000); active stray-light bands show subtle tint + amber bottom bar
      final srcList = sources!;
      const stepPx = 2.0;
      final wPx = math.max(size.width, 1.0);
      final showStray = strayLightTolerance > 1e-5;
      for (var px = 0.0; px < size.width; px += stepPx) {
        final nm = 380.0 + ((px + 1.0) / wPx).clamp(0.0, 1.0) * 400.0;
        var pass = 1.0;
        for (final s in srcList) {
          final wt = _tukey(nm, s.wavelengthNm, s.toleranceNm, s.softness);
          pass *= (1.0 - wt);
        }
        final resp = (1.0 - pass).clamp(0.0, 1.0);
        final stray = showStray ? evaluateStrayWeightAtNm(srcList, nm, strayLightTolerance) : 0.0;
        final pure = wavelengthToColor(nm);
        final visGain = math.max(resp, stray * 0.30).clamp(0.0, 1.0);
        canvas.drawRect(
          Rect.fromLTWH(px, 0, stepPx + 0.6, size.height),
          Paint()
            ..color = Color.from(
              alpha: 1.0,
              red: (pure.r * visGain).clamp(0.0, 1.0),
              green: (pure.g * visGain).clamp(0.0, 1.0),
              blue: (pure.b * visGain).clamp(0.0, 1.0),
            ),
        );
        if (stray > 0.015) {
          canvas.drawRect(
            Rect.fromLTWH(px, math.max(0.0, size.height - 2.5), stepPx + 0.6, 2.5),
            Paint()
              ..color = const Color(0xFFFF7A45).withValues(alpha: (0.90 * stray).clamp(0.0, 0.90)),
          );
        }
      }
      return;
    }

    if (!isFullHueWheel && filterCurve != null && axis == Axis.horizontal) {
      // Display transmitted / output wavelengths (1 - absorption); absorbed regions turn black.
      final fCurve = filterCurve!;
      const stepPx = 2.0;
      final wPx = math.max(size.width, 1.0);
      for (var px = 0.0; px < size.width; px += stepPx) {
        final nm = 380.0 + ((px + 1.0) / wPx).clamp(0.0, 1.0) * 400.0;
        final abs = evaluateCurvePchip(
          fCurve,
          nm,
          CurveExtrapolation.horizontalClamp,
          minY: 0.0,
          maxY: 1.0,
        ).clamp(0.0, 1.0);
        final trans = (1.0 - abs).clamp(0.0, 1.0);
        final pure = wavelengthToColor(nm);
        canvas.drawRect(
          Rect.fromLTWH(px, 0, stepPx + 0.6, size.height),
          Paint()
            ..color = Color.from(
              alpha: 1.0,
              red: (pure.r * trans).clamp(0.0, 1.0),
              green: (pure.g * trans).clamp(0.0, 1.0),
              blue: (pure.b * trans).clamp(0.0, 1.0),
            ),
        );
      }
      return;
    }

    if (isFullHueWheel && curveB != null && axis == Axis.vertical) {
      // Sample full Curve B range [-6, +6] combined with circular Gaussian spread from outputSoftness
      const numSamples = 64;
      final hues = List<double>.generate(numSamples + 1, (i) {
        final x = -6.0 + 12.0 * (i / numSamples);
        return evaluateCurvePchip(
          curveB!,
          x,
          CurveExtrapolation.horizontalClamp,
          minY: 0.0,
          maxY: 1.0,
        ).clamp(0.0, 1.0);
      });
      final soft = outputSoftness.clamp(0.0, 1.0);
      final sigma = 0.015 + soft * 0.25;
      final inv2Sig2 = 1.0 / (2.0 * sigma * sigma);
      final whiteMix = soft * soft;
      const stepPx = 2.0;
      final hPxTotal = math.max(size.height, 1.0);
      for (var py = 0.0; py < size.height; py += stepPx) {
        final hPx = (1.0 - (py + 1.0) / hPxTotal).clamp(0.0, 1.0);
        var minDist = 1.0;
        for (final hk in hues) {
          final d = (hPx - hk).abs();
          final circ = math.min(d, 1.0 - d);
          if (circ < minDist) minDist = circ;
        }
        final gauss = math.exp(-(minDist * minDist) * inv2Sig2);
        final resp = (gauss + whiteMix * (1.0 - gauss)).clamp(0.0, 1.0);
        final pure = hueNormToColor(hPx);
        canvas.drawRect(
          Rect.fromLTWH(0, py, size.width, stepPx + 0.6),
          Paint()
            ..color = Color.from(
              alpha: 1.0,
              red: (pure.r * resp).clamp(0.0, 1.0),
              green: (pure.g * resp).clamp(0.0, 1.0),
              blue: (pure.b * resp).clamp(0.0, 1.0),
            ),
        );
      }
      return;
    }

    const steps = 48;
    final colors = List<Color>.generate(
      steps + 1,
      (i) => isFullHueWheel
          ? hueNormToColor(i / steps)
          : wavelengthToColor(380.0 + (400.0 * i / steps)),
    );
    final grad = LinearGradient(
      begin: axis == Axis.horizontal ? Alignment.centerLeft : Alignment.bottomCenter,
      end: axis == Axis.horizontal ? Alignment.centerRight : Alignment.topCenter,
      colors: colors,
    );
    canvas.drawRect(rect, Paint()..shader = grad.createShader(rect));
  }

  double _tukey(double nm, double center, double tol, double soft) {
    final t = math.max(tol, 1.0);
    final s = soft.clamp(0.0, 1.0);
    final d = (nm - center).abs();
    if (s <= 1e-4) return d <= t * 0.5 ? 1.0 : 0.0;
    final flat = 0.5 * t * (1.0 - s);
    final edge = 0.5 * t * (1.0 + s);
    if (d <= flat) return 1.0;
    if (d >= edge) return 0.0;
    return 0.5 * (1.0 + math.cos(math.pi * (d - flat) / (edge - flat)));
  }

  @override
  bool shouldRepaint(covariant _SpectrumBarPainter oldDelegate) =>
      oldDelegate.axis != axis ||
      oldDelegate.sources != sources ||
      oldDelegate.strayLightTolerance != strayLightTolerance ||
      oldDelegate.isFullHueWheel != isFullHueWheel ||
      oldDelegate.curveB != curveB ||
      oldDelegate.outputSoftness != outputSoftness ||
      oldDelegate.filterCurve != filterCurve;
}

/// Compact horizontal strip preview of a filter layer's 380-780 nm absorption curve
/// displayed on the second line of the layer card header.
class FilterCurveMiniBar extends StatelessWidget {
  const FilterCurveMiniBar({
    super.key,
    required this.curve,
    this.height = 12,
  });

  final Curve1D curve;
  final double height;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return ClipRRect(
      borderRadius: BorderRadius.circular(4),
      child: SizedBox(
        height: height,
        child: CustomPaint(
          painter: _FilterCurveMiniPainter(
            curve: curve,
            lineColor: theme.colorScheme.primary,
            borderColor: theme.dividerColor,
          ),
        ),
      ),
    );
  }
}

class _FilterCurveMiniPainter extends CustomPainter {
  const _FilterCurveMiniPainter({
    required this.curve,
    required this.lineColor,
    required this.borderColor,
  });

  final Curve1D curve;
  final Color lineColor;
  final Color borderColor;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    const steps = 40;
    final colors = List<Color>.generate(
      steps + 1,
      (i) => wavelengthToColor(380.0 + (400.0 * i / steps)).withValues(alpha: 0.36),
    );
    canvas.drawRect(
      rect,
      Paint()
        ..shader = LinearGradient(
          colors: colors,
          begin: Alignment.centerLeft,
          end: Alignment.centerRight,
        ).createShader(rect),
    );

    const n = 48;
    final linePath = Path();
    final areaPath = Path();
    for (var i = 0; i <= n; i++) {
      final nx = i / n;
      final nm = 380.0 + nx * 400.0;
      final y = evaluateCurvePchip(
        curve,
        nm,
        CurveExtrapolation.horizontalClamp,
        minY: 0.0,
        maxY: 1.0,
      ).clamp(0.0, 1.0);
      final x = nx * size.width;
      final py = (1.0 - y) * (size.height - 2.0) + 1.0;
      if (i == 0) {
        linePath.moveTo(x, py);
        areaPath.moveTo(x, size.height);
        areaPath.lineTo(x, py);
      } else {
        linePath.lineTo(x, py);
        areaPath.lineTo(x, py);
      }
    }
    areaPath.lineTo(size.width, size.height);
    areaPath.close();

    canvas.drawPath(
      areaPath,
      Paint()..color = Colors.black.withValues(alpha: 0.48),
    );
    canvas.drawPath(
      linePath,
      Paint()
        ..color = lineColor
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.4,
    );
    canvas.drawRect(
      rect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 0.8
        ..color = borderColor.withValues(alpha: 0.65),
    );
  }

  @override
  bool shouldRepaint(covariant _FilterCurveMiniPainter oldDelegate) =>
      oldDelegate.curve != curve || oldDelegate.lineColor != lineColor;
}

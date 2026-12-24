import 'dart:math' as math;

import 'package:flutter/material.dart';

import '../models/curve_math.dart';
import '../models/edit_document.dart';
import 'floating_curve_overlay.dart';
import 'glow_assets.dart';

/// Compact square curve thumbnail reusing the exact smooth PCHIP + spectrum painter
/// of [CurvePreviewButton], suitable for inline rows (e.g. Raw Engineer plate/group list).
class CurvePreviewSquare extends StatelessWidget {
  const CurvePreviewSquare({
    super.key,
    required this.curve,
    required this.axisKind,
    this.onTap,
    this.size = 36,
    this.tooltip,
    this.color,
  });

  final Curve1D curve;
  final CurveAxisKind axisKind;
  final VoidCallback? onTap;
  final double size;
  final String? tooltip;
  final Color? color;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final lineColor = color ??
        (axisKind == CurveAxisKind.exposureToVisibleColor
            ? hueNormToColor(
                evaluateCurvePchip(curve, 0.0, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0),
              )
            : theme.colorScheme.primary);

    final inner = Container(
        width: size,
        height: size,
        padding: const EdgeInsets.all(2),
        decoration: BoxDecoration(
          color: isDark ? const Color(0xFF161616) : const Color(0xFFEEEEEE),
          borderRadius: BorderRadius.circular(6),
          border: Border.all(
            color: theme.dividerColor.withValues(alpha: 0.9),
          ),
        ),
        child: CustomPaint(
          painter: _MiniCurvePainter(
            curve: curve,
            axisKind: axisKind,
            color: lineColor,
            borderColor: theme.dividerColor,
            dimmed: false,
          ),
        ),
      );
    final box = onTap != null
        ? InkWell(
            onTap: onTap,
            borderRadius: BorderRadius.circular(6),
            child: inner,
          )
        : inner;
    if (tooltip != null && tooltip!.isNotEmpty) {
      return Tooltip(message: tooltip!, child: box);
    }
    return box;
  }
}

class CurvePreviewButton extends StatelessWidget {
  const CurvePreviewButton({
    super.key,
    required this.label,
    required this.curve,
    required this.axisKind,
    required this.onPressed,
    this.enabled = true,
    this.onToggleEnabled,
    this.toggleKey,
  });

  static const Key curvePreviewSquareKey = ValueKey<String>('curve_preview_square_box');
  static const Color fluorescentGreen = Color(0xFF22E58B);

  final String label;
  final Curve1D curve;
  final CurveAxisKind axisKind;
  final VoidCallback onPressed;
  final bool enabled;
  final VoidCallback? onToggleEnabled;
  final Key? toggleKey;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final hasToggle = onToggleEnabled != null;
    final activeColor = axisKind == CurveAxisKind.exposureToVisibleColor
        ? hueNormToColor(evaluateCurvePchip(curve, 0.0, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0))
        : (hasToggle && enabled ? fluorescentGreen : theme.colorScheme.primary);

    final previewBox = Container(
      key: curvePreviewSquareKey,
      width: 40,
      height: 40,
      padding: const EdgeInsets.all(2),
      decoration: BoxDecoration(
        color: isDark ? const Color(0xFF161616) : const Color(0xFFEEEEEE),
        borderRadius: BorderRadius.circular(6),
        border: Border.all(
          color: (hasToggle && !enabled)
              ? theme.dividerColor.withValues(alpha: 0.55)
              : theme.dividerColor.withValues(alpha: 0.9),
        ),
      ),
      child: CustomPaint(
        painter: _MiniCurvePainter(
          curve: curve,
          axisKind: axisKind,
          color: activeColor,
          borderColor: theme.dividerColor,
          dimmed: hasToggle && !enabled,
        ),
      ),
    );

    if (!hasToggle) {
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: 6),
        child: OutlinedButton(
          onPressed: onPressed,
          style: OutlinedButton.styleFrom(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            side: BorderSide(color: theme.dividerColor),
            shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
          ),
          child: Row(
            children: [
              Expanded(
                child: Text(
                  label,
                  style: theme.textTheme.bodyMedium?.copyWith(fontSize: 13),
                ),
              ),
              previewBox,
            ],
          ),
        ),
      );
    }

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 5),
        decoration: BoxDecoration(
          color: isDark
              ? const Color(0xFF1E1E1E).withValues(alpha: 0.85)
              : const Color(0xFFF6F6F6),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: enabled
                ? fluorescentGreen.withValues(alpha: 0.55)
                : theme.dividerColor.withValues(alpha: 0.75),
          ),
        ),
        child: Row(
          children: [
            FluorescentBranchTogglePill(
              toggleKey: toggleKey,
              label: label,
              enabled: enabled,
              onTap: onToggleEnabled!,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: InkWell(
                borderRadius: BorderRadius.circular(8),
                onTap: onPressed,
                child: Align(
                  alignment: Alignment.centerRight,
                  child: previewBox,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Compact 34x34 square icon button showing a live mini preview of the input energy curve,
/// styled symmetrically with `SectionResetButton(iconOnly: true)`.
class EnergyCurveIconButton extends StatelessWidget {
  const EnergyCurveIconButton({
    super.key,
    required this.curve,
    required this.tooltip,
    required this.onPressed,
  });

  final Curve1D curve;
  final String tooltip;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onPressed,
          child: Container(
            width: 34,
            height: 34,
            padding: const EdgeInsets.all(4),
            decoration: BoxDecoration(
              color: isDark ? const Color(0xFF161616) : const Color(0xFFEEEEEE),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: theme.dividerColor.withValues(alpha: 0.75),
                width: 1.0,
              ),
            ),
            child: CustomPaint(
              painter: _MiniCurvePainter(
                curve: curve,
                axisKind: CurveAxisKind.exposureToExposure,
                color: theme.colorScheme.primary,
                borderColor: theme.dividerColor,
              ),
            ),
          ),
        ),
      ),
    );
  }
}


/// Compact square icon button showing a live mini preview of a spectral sensitivity curve
/// (`x in [0, 1]`, `y in [0, 2]`, default `y = 1.0`), matching `EnergyCurveIconButton` style
/// with the curve stroke colored by the covered band's average physical wavelength.
class SensitivityCurveIconButton extends StatelessWidget {
  const SensitivityCurveIconButton({
    super.key,
    required this.curve,
    required this.curveColor,
    required this.tooltip,
    required this.onPressed,
    this.size = 30.0,
  });

  final Curve1D curve;
  final Color curveColor;
  final String tooltip;
  final VoidCallback? onPressed;
  final double size;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onPressed,
          child: Container(
            width: size,
            height: size,
            padding: const EdgeInsets.all(4),
            decoration: BoxDecoration(
              color: isDark ? const Color(0xFF161616) : const Color(0xFFEEEEEE),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: theme.dividerColor.withValues(alpha: 0.75),
                width: 1.0,
              ),
            ),
            child: CustomPaint(
              painter: _MiniCurvePainter(
                curve: curve,
                axisKind: CurveAxisKind.spectralSensitivity,
                color: curveColor,
                borderColor: theme.dividerColor,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Shared fluorescent branch toggle pill (used in layer cards and compactly in curve overlay).
class FluorescentBranchTogglePill extends StatelessWidget {
  const FluorescentBranchTogglePill({
    super.key,
    required this.label,
    required this.enabled,
    required this.onTap,
    this.toggleKey,
    this.compact = false,
    this.square = false,
    this.squareSize = 36.0,
  });

  final Key? toggleKey;
  final String label;
  final bool enabled;
  final VoidCallback onTap;
  final bool compact;
  final bool square;
  final double squareSize;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    const fg = CurvePreviewButton.fluorescentGreen;
    final radius = square ? 9.0 : (compact ? 7.0 : 8.0);
    return InkWell(
      key: toggleKey,
      borderRadius: BorderRadius.circular(radius),
      onTap: onTap,
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          if (enabled)
            Positioned(
              left: compact ? -6 : -8,
              top: compact ? -6 : -8,
              right: compact ? -6 : -8,
              bottom: compact ? -6 : -8,
              child: GlowPillAsset(color: fg.withValues(alpha: 0.52)),
            ),
          AnimatedContainer(
            duration: const Duration(milliseconds: 160),
            width: square ? squareSize : null,
            height: square ? squareSize : null,
            padding: square
                ? EdgeInsets.zero
                : EdgeInsets.symmetric(
                    horizontal: compact ? 7 : 10,
                    vertical: compact ? 5 : 9,
                  ),
            alignment: square ? Alignment.center : null,
            decoration: BoxDecoration(
              color: enabled
                  ? fg.withValues(alpha: 0.16)
                  : (isDark ? const Color(0xFF262626) : const Color(0xFFE6E6E6)),
              borderRadius: BorderRadius.circular(radius),
              border: Border.all(
                color: enabled ? fg : theme.dividerColor,
                width: enabled ? 1.3 : 1.0,
              ),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                Stack(
                  alignment: Alignment.center,
                  clipBehavior: Clip.none,
                  children: [
                    if (enabled)
                      GlowRadialAsset(
                        size: compact ? 14 : 18,
                        color: fg.withValues(alpha: 0.75),
                      ),
                    Container(
                      width: square ? 6 : (compact ? 5 : 6),
                      height: square ? 6 : (compact ? 5 : 6),
                      decoration: BoxDecoration(
                        shape: BoxShape.circle,
                        color: enabled
                            ? fg
                            : (theme.textTheme.bodySmall?.color ?? Colors.grey)
                                .withValues(alpha: 0.5),
                      ),
                    ),
                  ],
                ),
            SizedBox(width: square ? 4 : (compact ? 4 : 5)),
            Text(
              label,
              style: theme.textTheme.bodyMedium?.copyWith(
                fontSize: square ? 13 : (compact ? 11.5 : 13),
                fontWeight: FontWeight.w700,
                color: enabled
                    ? fg
                    : (theme.textTheme.bodySmall?.color ?? Colors.grey),
              ),
            ),
          ],
        ),
      ),
        ],
      ),
    );
  }
}

/// Merged layer card row with A & B fluorescent toggles on the left and a wide
/// 40dp-tall dual-curve preview box on the right.
class DualCurvePreviewCard extends StatelessWidget {
  const DualCurvePreviewCard({
    super.key,
    required this.curveA,
    required this.curveB,
    required this.curveAEnabled,
    required this.curveBEnabled,
    required this.onToggleCurveA,
    required this.onToggleCurveB,
    required this.onOpenEditor,
    this.toggleAKey,
    this.toggleBKey,
    this.previewKey,
  });

  static const Key dualPreviewBoxKey = ValueKey<String>('dual_curve_preview_box');

  final Curve1D curveA;
  final Curve1D curveB;
  final bool curveAEnabled;
  final bool curveBEnabled;
  final VoidCallback onToggleCurveA;
  final VoidCallback onToggleCurveB;
  final VoidCallback onOpenEditor;
  final Key? toggleAKey;
  final Key? toggleBKey;
  final Key? previewKey;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final anyEnabled = curveAEnabled || curveBEnabled;

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 5),
        decoration: BoxDecoration(
          color: isDark
              ? const Color(0xFF1E1E1E).withValues(alpha: 0.85)
              : const Color(0xFFF6F6F6),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: anyEnabled
                ? CurvePreviewButton.fluorescentGreen.withValues(alpha: 0.42)
                : theme.dividerColor.withValues(alpha: 0.75),
          ),
        ),
        child: Row(
          children: [
            FluorescentBranchTogglePill(
              toggleKey: toggleAKey,
              label: 'A',
              enabled: curveAEnabled,
              onTap: onToggleCurveA,
              compact: true,
            ),
            const SizedBox(width: 5),
            FluorescentBranchTogglePill(
              toggleKey: toggleBKey,
              label: 'B',
              enabled: curveBEnabled,
              onTap: onToggleCurveB,
              compact: true,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: InkWell(
                key: previewKey ?? dualPreviewBoxKey,
                borderRadius: BorderRadius.circular(6),
                onTap: onOpenEditor,
                child: Container(
                  height: 40,
                  padding: const EdgeInsets.all(2),
                  decoration: BoxDecoration(
                    // Dark achromatic canvas keeps white Curve A readable in both themes.
                    color: isDark ? const Color(0xFF141414) : const Color(0xFF222222),
                    borderRadius: BorderRadius.circular(6),
                    border: Border.all(
                      color: theme.dividerColor.withValues(alpha: 0.85),
                    ),
                  ),
                  child: CustomPaint(
                    painter: _DualMiniCurvePainter(
                      curveA: curveA,
                      curveB: curveB,
                      curveAEnabled: curveAEnabled,
                      curveBEnabled: curveBEnabled,
                      borderColor: const Color(0xFF555555),
                    ),
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _DualMiniCurvePainter extends CustomPainter {
  const _DualMiniCurvePainter({
    required this.curveA,
    required this.curveB,
    required this.curveAEnabled,
    required this.curveBEnabled,
    required this.borderColor,
  });

  final Curve1D curveA;
  final Curve1D curveB;
  final bool curveAEnabled;
  final bool curveBEnabled;
  final Color borderColor;

  @override
  void paint(Canvas canvas, Size size) {
    final gridPaint = Paint()
      ..color = borderColor.withValues(alpha: 0.40)
      ..strokeWidth = 0.6;
    canvas.drawLine(Offset(size.width * 0.5, 0), Offset(size.width * 0.5, size.height), gridPaint);
    canvas.drawLine(Offset(0, size.height * 0.5), Offset(size.width, size.height * 0.5), gridPaint);
    canvas.drawLine(Offset(0, size.height), Offset(size.width, 0), gridPaint);

    const xMin = -6.0;
    const xMax = 6.0;
    const samples = 44;

    // Draw Curve B (output spectrum color gradient)
    Offset? prevB;
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final x = xMin + nx * (xMax - xMin);
      final ny = evaluateCurvePchip(
        curveB,
        x,
        CurveExtrapolation.horizontalClamp,
        minY: 0.0,
        maxY: 1.0,
      ).clamp(0.0, 1.0);
      final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
      if (prevB != null) {
        final midNy = (1.0 - (prevB.dy + pt.dy) * 0.5 / size.height).clamp(0.0, 1.0);
        final segColor = hueNormToColor(midNy);
        canvas.drawLine(
          prevB,
          pt,
          Paint()
            ..color = curveBEnabled ? segColor : segColor.withValues(alpha: 0.42)
            ..strokeWidth = curveBEnabled ? 1.8 : 1.3
            ..strokeCap = StrokeCap.round,
        );
      }
      prevB = pt;
    }

    // Draw Curve A (pure white)
    final pathA = Path();
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final x = xMin + nx * (xMax - xMin);
      final y = evaluateCurvePchip(
        curveA,
        x,
        CurveExtrapolation.tangent,
        minY: -6.0,
        maxY: 6.0,
      );
      final ny = ((y + 6.0) / 12.0).clamp(0.0, 1.0);
      final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
      if (i == 0) {
        pathA.moveTo(pt.dx, pt.dy);
      } else {
        pathA.lineTo(pt.dx, pt.dy);
      }
    }
    canvas.drawPath(
      pathA,
      Paint()
        ..color = curveAEnabled ? Colors.white : Colors.white.withValues(alpha: 0.42)
        ..style = PaintingStyle.stroke
        ..strokeWidth = curveAEnabled ? 1.7 : 1.25
        ..strokeCap = StrokeCap.round,
    );
  }

  @override
  bool shouldRepaint(covariant _DualMiniCurvePainter oldDelegate) =>
      oldDelegate.curveA != curveA ||
      oldDelegate.curveB != curveB ||
      oldDelegate.curveAEnabled != curveAEnabled ||
      oldDelegate.curveBEnabled != curveBEnabled;
}

class _MiniCurvePainter extends CustomPainter {
  const _MiniCurvePainter({
    required this.curve,
    required this.axisKind,
    required this.color,
    required this.borderColor,
    this.dimmed = false,
  });

  final Curve1D curve;
  final CurveAxisKind axisKind;
  final Color color;
  final Color borderColor;
  final bool dimmed;

  @override
  void paint(Canvas canvas, Size size) {
    final gridPaint = Paint()
      ..color = borderColor.withValues(alpha: 0.35)
      ..strokeWidth = 0.6;
    canvas.drawLine(Offset(size.width * 0.5, 0), Offset(size.width * 0.5, size.height), gridPaint);
    canvas.drawLine(Offset(0, size.height * 0.5), Offset(size.width, size.height * 0.5), gridPaint);
    final isRe32 = axisKind == CurveAxisKind.rawEngineerEnergy32;
    if (axisKind == CurveAxisKind.exposureToExposure || isRe32) {
      canvas.drawLine(Offset(0, size.height), Offset(size.width, 0), gridPaint);
    }

    final isUnitX = axisKind == CurveAxisKind.spectralSensitivity ||
        axisKind == CurveAxisKind.textureActivation;
    final xMin = axisKind == CurveAxisKind.wavelengthAbsorb
        ? 380.0
        : (isUnitX ? 0.0 : (-6.0));
    final xMax = axisKind == CurveAxisKind.wavelengthAbsorb
        ? 780.0
        : (isUnitX ? 1.0 : (6.0));
    final yMin = (axisKind == CurveAxisKind.exposureToExposure || isRe32) ? -6.0 : 0.0;
    final yMax = (axisKind == CurveAxisKind.exposureToExposure || isRe32)
        ? 6.0
        : (isUnitX ? 2.0 : 1.0);
    final mode = (axisKind == CurveAxisKind.exposureToExposure || isRe32)
        ? CurveExtrapolation.tangent
        : CurveExtrapolation.horizontalClamp;

    final path = Path();
    const n = 28;
    for (var i = 0; i <= n; i++) {
      final nx = i / n;
      final x = xMin + nx * (xMax - xMin);
      final y = evaluateCurvePchip(curve, x, mode, minY: yMin, maxY: yMax);
      final ny = ((y - yMin) / (yMax - yMin)).clamp(0.0, 1.0);
      final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
      if (i == 0) {
        path.moveTo(pt.dx, pt.dy);
      } else {
        path.lineTo(pt.dx, pt.dy);
      }
    }
    canvas.drawPath(
      path,
      Paint()
        ..color = dimmed ? color.withValues(alpha: 0.42) : color
        ..style = PaintingStyle.stroke
        ..strokeWidth = dimmed ? 1.3 : 1.7
        ..strokeCap = StrokeCap.round,
    );
  }

  @override
  bool shouldRepaint(covariant _MiniCurvePainter oldDelegate) =>
      oldDelegate.curve != curve ||
      oldDelegate.axisKind != axisKind ||
      oldDelegate.color != color ||
      oldDelegate.dimmed != dimmed;
}


/// Samples the Y-axis highlight color bar at normalized `yNorm in [0, 1]`
/// (`0.0` = bottom `y=0` self-layer suppressed / complementary,
///  `0.5` = neutral `y=1`,
///  `1.0` = top `y=2` inter-layer V-DIR suppressed / layer highlighted).
Color sampleTextureYColor(
  List<Color>? stops,
  double yNorm, {
  Color? fallbackAccent,
}) {
  final t = yNorm.clamp(0.0, 1.0);
  if (stops != null && stops.length >= 2) {
    final pos = t * (stops.length - 1);
    final i0 = pos.floor().clamp(0, stops.length - 1);
    final i1 = (i0 + 1).clamp(0, stops.length - 1);
    final f = (pos - i0).clamp(0.0, 1.0);
    return Color.lerp(stops[i0], stops[i1], f) ?? stops[i0];
  }
  final accent = fallbackAccent ?? const Color(0xFF22E58B);
  final hsl = HSLColor.fromColor(accent);
  final comp = hsl.withHue((hsl.hue + 180.0) % 360.0).withSaturation(math.max(hsl.saturation, 0.55)).toColor();
  final hi = hsl.withSaturation(math.max(hsl.saturation, 0.65)).withLightness(hsl.lightness.clamp(0.45, 0.62)).toColor();
  const neutral = Color(0xFF424242);
  if (t >= 0.5) {
    return Color.lerp(neutral, hi, (t - 0.5) * 2.0) ?? hi;
  }
  return Color.lerp(comp, neutral, t * 2.0) ?? comp;
}

/// Redesigned spatial-frequency axis visualization bar:
/// progresses smoothly from fine high-frequency grain dots on the left (`x = 0`)
/// through medium mottled texture and coarse patches into uniform solid flat color (`x = 1`).
class TextureFrequencyBarPainter extends CustomPainter {
  const TextureFrequencyBarPainter({
    this.dimmed = false,
  });

  final bool dimmed;

  static int _hash2(int x, int y, int seed) {
    var h = (x * 374761393) ^ (y * 668265263) ^ (seed * 1442695041);
    h = (h ^ (h >> 13)) * 1274126177;
    return (h ^ (h >> 16)) & 0x7FFFFFFF;
  }

  static double _hashF(int x, int y, int seed) =>
      (_hash2(x, y, seed) % 10000) / 10000.0;

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width;
    final h = size.height;
    if (w <= 1.0 || h <= 1.0) return;

    final alphaScale = dimmed ? 0.45 : 1.0;
    final clipRect = RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(3.5));
    canvas.save();
    canvas.clipRRect(clipRect);

    // Base dark backdrop
    canvas.drawRect(
      Offset.zero & size,
      Paint()..color = const Color(0xFF141414),
    );

    // Smooth right-side solid fill ramp (starts gently at u=0.52, reaches solid #EAEAEA by u=0.84)
    final solidRect = Rect.fromLTWH(w * 0.46, 0, w * 0.54, h);
    canvas.drawRect(
      solidRect,
      Paint()
        ..shader = LinearGradient(
          colors: [
            const Color(0xFFEAEAEA).withValues(alpha: 0.0),
            const Color(0xFFEAEAEA).withValues(alpha: 0.28 * alphaScale),
            const Color(0xFFEAEAEA).withValues(alpha: 0.88 * alphaScale),
            const Color(0xFFF2F2F2).withValues(alpha: 0.96 * alphaScale),
          ],
          stops: const [0.0, 0.30, 0.68, 1.0],
        ).createShader(solidRect),
    );

    final dotPaint = Paint()..style = PaintingStyle.fill;

    // Layer 1 (left 0.00..0.38): crisp 1.6px fine grain / micro-noise stipple dots
    final fineStep = h <= 8.0 ? 2.0 : 2.4;
    final fineMaxX = (w * 0.40).ceilToDouble();
    var gy = 0;
    for (var py = fineStep * 0.5; py < h; py += fineStep, gy++) {
      var gx = 0;
      for (var px = fineStep * 0.5; px < fineMaxX; px += fineStep, gx++) {
        final u = (px / w).clamp(0.0, 1.0);
        final env = (1.0 - ((u - 0.14) / 0.26).clamp(0.0, 1.0));
        if (env <= 0.02) continue;
        final rnd = _hashF(gx, gy, 11);
        if (rnd > 0.56) {
          final jitterX = (_hashF(gx, gy, 17) - 0.5) * fineStep * 0.55;
          final jitterY = (_hashF(gx, gy, 23) - 0.5) * fineStep * 0.55;
          final bright = (0.45 + 0.55 * ((rnd - 0.56) / 0.44)) * env * alphaScale;
          dotPaint.color = Color.fromRGBO(236, 236, 236, bright.clamp(0.0, 0.95));
          canvas.drawCircle(
            Offset(px + jitterX, py + jitterY),
            h <= 8.0 ? 0.78 : 0.92,
            dotPaint,
          );
        }
      }
    }

    // Layer 2 (mid-left 0.22..0.64): medium 3-4.5px organic mottled grain pebbles
    final medStep = h <= 8.0 ? 3.4 : 4.6;
    final medMinX = (w * 0.18).floorToDouble();
    final medMaxX = (w * 0.68).ceilToDouble();
    gy = 0;
    for (var py = medStep * 0.5; py < h + medStep * 0.2; py += medStep, gy++) {
      var gx = 0;
      for (var px = medMinX; px < medMaxX; px += medStep, gx++) {
        final u = (px / w).clamp(0.0, 1.0);
        final fadeIn = ((u - 0.18) / 0.14).clamp(0.0, 1.0);
        final fadeOut = (1.0 - ((u - 0.48) / 0.20).clamp(0.0, 1.0));
        final env = fadeIn * fadeOut;
        if (env <= 0.02) continue;
        final rnd = _hashF(gx, gy, 41);
        if (rnd > 0.42) {
          final jx = (_hashF(gx, gy, 47) - 0.5) * medStep * 0.45;
          final jy = (_hashF(gx, gy, 53) - 0.5) * medStep * 0.45;
          final rad = (h <= 8.0 ? 1.25 : 1.75) * (0.75 + 0.55 * u);
          final alpha = (0.42 + 0.48 * ((rnd - 0.42) / 0.58)) * env * alphaScale;
          dotPaint.color = Color.fromRGBO(232, 232, 232, alpha.clamp(0.0, 0.92));
          canvas.drawCircle(Offset(px + jx, py + jy), rad, dotPaint);
        }
      }
    }

    // Layer 3 (mid-right 0.48..0.82): coarse 6-9px soft blotches merging into solid tone
    final coarseStep = h <= 8.0 ? 5.6 : 7.8;
    final coarseMinX = (w * 0.46).floorToDouble();
    final coarseMaxX = (w * 0.84).ceilToDouble();
    gy = 0;
    for (var py = coarseStep * 0.45; py < h + coarseStep * 0.3; py += coarseStep, gy++) {
      var gx = 0;
      for (var px = coarseMinX; px < coarseMaxX; px += coarseStep, gx++) {
        final u = (px / w).clamp(0.0, 1.0);
        final fadeIn = ((u - 0.46) / 0.14).clamp(0.0, 1.0);
        final fadeOut = (1.0 - ((u - 0.70) / 0.14).clamp(0.0, 1.0));
        final env = fadeIn * fadeOut;
        if (env <= 0.02) continue;
        final rnd = _hashF(gx, gy, 83);
        if (rnd > 0.30) {
          final jx = (_hashF(gx, gy, 89) - 0.5) * coarseStep * 0.35;
          final jy = (_hashF(gx, gy, 97) - 0.5) * coarseStep * 0.35;
          final rad = h <= 8.0 ? 2.5 : 3.6;
          final alpha = (0.48 + 0.42 * rnd) * env * alphaScale;
          dotPaint.color = Color.fromRGBO(238, 238, 238, alpha.clamp(0.0, 0.92));
          canvas.drawCircle(Offset(px + jx, py + jy), rad, dotPaint);
        }
      }
    }

    canvas.restore();
  }

  @override
  bool shouldRepaint(covariant TextureFrequencyBarPainter oldDelegate) =>
      oldDelegate.dimmed != dimmed;
}

/// Vertical Y-axis highlight color bar for Texture Activation (`y = 2.0` top -> `y = 1.0` center -> `y = 0.0` bottom).
class TextureHighlightColorBarPainter extends CustomPainter {
  const TextureHighlightColorBarPainter({
    this.stops,
    this.fallbackAccent,
    this.dimmed = false,
  });

  final List<Color>? stops;
  final Color? fallbackAccent;
  final bool dimmed;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.width <= 0.5 || size.height <= 0.5) return;
    final clipRect = RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(3.5));
    canvas.save();
    canvas.clipRRect(clipRect);

    const n = 17;
    final colors = List<Color>.generate(n, (i) {
      // Top of bar = yNorm 1.0 (y=2.0), bottom of bar = yNorm 0.0 (y=0.0)
      final yNorm = 1.0 - i / (n - 1);
      final c = sampleTextureYColor(stops, yNorm, fallbackAccent: fallbackAccent);
      return dimmed ? c.withValues(alpha: 0.42) : c;
    });

    canvas.drawRect(
      Offset.zero & size,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: colors,
        ).createShader(Offset.zero & size),
    );

    // Crisp neutral midline tick at y = 1.0
    final midY = size.height * 0.5;
    canvas.drawLine(
      Offset(0, midY),
      Offset(size.width, midY),
      Paint()
        ..color = Colors.white.withValues(alpha: dimmed ? 0.30 : 0.72)
        ..strokeWidth = 1.0,
    );
    canvas.restore();
  }

  @override
  bool shouldRepaint(covariant TextureHighlightColorBarPainter oldDelegate) =>
      oldDelegate.stops != stops ||
      oldDelegate.fallbackAccent != fallbackAccent ||
      oldDelegate.dimmed != dimmed;
}

/// Wide AB-style curve preview card for Chromogenic 「纹理激活」 (`Texture Activation`)
/// and Style Card 「纹理控制」 (`Texture Control`), featuring a fluorescent green toggle pill,
/// Y-axis highlight color bar, live mini curve preview, and redesigned X-axis frequency bar.
class TextureActivationCurveCard extends StatelessWidget {
  const TextureActivationCurveCard({
    super.key,
    required this.label,
    required this.curve,
    required this.enabled,
    required this.onToggleEnabled,
    required this.onOpenEditor,
    this.yGradientColors,
    this.fallbackAccent,
    this.toggleKey,
    this.previewKey,
  });

  final String label;
  final Curve1D curve;
  final bool enabled;
  final VoidCallback onToggleEnabled;
  final VoidCallback onOpenEditor;
  final List<Color>? yGradientColors;
  final Color? fallbackAccent;
  final Key? toggleKey;
  final Key? previewKey;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 5),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 5),
        decoration: BoxDecoration(
          color: isDark
              ? const Color(0xFF1E1E1E).withValues(alpha: 0.85)
              : const Color(0xFFF6F6F6),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: enabled
                ? CurvePreviewButton.fluorescentGreen.withValues(alpha: 0.42)
                : theme.dividerColor.withValues(alpha: 0.75),
          ),
        ),
        child: Row(
          children: [
            FluorescentBranchTogglePill(
              toggleKey: toggleKey,
              label: label,
              enabled: enabled,
              onTap: onToggleEnabled,
              compact: true,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: InkWell(
                key: previewKey,
                borderRadius: BorderRadius.circular(6),
                onTap: onOpenEditor,
                child: Container(
                  height: 44,
                  padding: const EdgeInsets.all(2.5),
                  decoration: BoxDecoration(
                    color: isDark ? const Color(0xFF141414) : const Color(0xFF222222),
                    borderRadius: BorderRadius.circular(6),
                    border: Border.all(
                      color: theme.dividerColor.withValues(alpha: 0.85),
                    ),
                  ),
                  child: Column(
                    children: [
                      Expanded(
                        child: Row(
                          children: [
                            SizedBox(
                              width: 5,
                              height: double.infinity,
                              child: CustomPaint(
                                painter: TextureHighlightColorBarPainter(
                                  stops: yGradientColors,
                                  fallbackAccent: fallbackAccent,
                                  dimmed: !enabled,
                                ),
                              ),
                            ),
                            const SizedBox(width: 2.5),
                            Expanded(
                              child: CustomPaint(
                                size: Size.infinite,
                                painter: _MiniTextureCurvePainter(
                                  curve: curve,
                                  yGradientColors: yGradientColors,
                                  fallbackAccent: fallbackAccent,
                                  dimmed: !enabled,
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                      const SizedBox(height: 2),
                      Padding(
                        padding: const EdgeInsets.only(left: 7.5),
                        child: SizedBox(
                          height: 6,
                          width: double.infinity,
                          child: CustomPaint(
                            painter: TextureFrequencyBarPainter(dimmed: !enabled),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _MiniTextureCurvePainter extends CustomPainter {
  const _MiniTextureCurvePainter({
    required this.curve,
    this.yGradientColors,
    this.fallbackAccent,
    this.dimmed = false,
  });

  final Curve1D curve;
  final List<Color>? yGradientColors;
  final Color? fallbackAccent;
  final bool dimmed;

  @override
  void paint(Canvas canvas, Size size) {
    final gridPaint = Paint()
      ..color = const Color(0xFF555555).withValues(alpha: 0.42)
      ..strokeWidth = 0.6;
    canvas.drawLine(Offset(size.width * 0.5, 0), Offset(size.width * 0.5, size.height), gridPaint);
    // Neutral y = 1.0 midline
    canvas.drawLine(
      Offset(0, size.height * 0.5),
      Offset(size.width, size.height * 0.5),
      Paint()
        ..color = Colors.white.withValues(alpha: 0.34)
        ..strokeWidth = 0.75,
    );

    const samples = 44;
    Offset? prev;
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final y = evaluateCurvePchip(
        curve,
        nx,
        CurveExtrapolation.horizontalClamp,
        minY: 0.0,
        maxY: 2.0,
      ).clamp(0.0, 2.0);
      final ny = (y / 2.0).clamp(0.0, 1.0);
      final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
      if (prev != null) {
        final midNy = (1.0 - (prev.dy + pt.dy) * 0.5 / size.height).clamp(0.0, 1.0);
        final rawColor = (midNy - 0.5).abs() < 0.04
            ? Colors.white
            : Color.lerp(
                Colors.white,
                sampleTextureYColor(yGradientColors, midNy, fallbackAccent: fallbackAccent),
                0.78,
              )!;
        canvas.drawLine(
          prev,
          pt,
          Paint()
            ..color = dimmed ? rawColor.withValues(alpha: 0.40) : rawColor
            ..strokeWidth = dimmed ? 1.3 : 1.85
            ..strokeCap = StrokeCap.round,
        );
      }
      prev = pt;
    }
  }

  @override
  bool shouldRepaint(covariant _MiniTextureCurvePainter oldDelegate) =>
      oldDelegate.curve != curve ||
      oldDelegate.yGradientColors != yGradientColors ||
      oldDelegate.fallbackAccent != fallbackAccent ||
      oldDelegate.dimmed != dimmed;
}

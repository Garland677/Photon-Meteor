import 'package:flutter/material.dart';

import '../models/curve_math.dart';
import '../models/edit_document.dart';
import 'floating_curve_overlay.dart';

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
        color: isDark ? const Color(0xFF14161B) : const Color(0xFFECEFF4),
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
              ? const Color(0xFF1B1E25).withValues(alpha: 0.85)
              : const Color(0xFFF6F7FB),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: enabled
                ? fluorescentGreen.withValues(alpha: 0.55)
                : theme.dividerColor.withValues(alpha: 0.75),
          ),
        ),
        child: Row(
          children: [
            InkWell(
              key: toggleKey,
              borderRadius: BorderRadius.circular(8),
              onTap: onToggleEnabled,
              child: AnimatedContainer(
                duration: const Duration(milliseconds: 160),
                padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 9),
                decoration: BoxDecoration(
                  color: enabled
                      ? fluorescentGreen.withValues(alpha: 0.16)
                      : (isDark ? const Color(0xFF232730) : const Color(0xFFE4E7EE)),
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(
                    color: enabled ? fluorescentGreen : theme.dividerColor,
                    width: enabled ? 1.3 : 1.0,
                  ),
                  boxShadow: enabled
                      ? [
                          BoxShadow(
                            color: fluorescentGreen.withValues(alpha: 0.42),
                            blurRadius: 10,
                            spreadRadius: 0.5,
                          ),
                        ]
                      : null,
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Container(
                      width: 6,
                      height: 6,
                      decoration: BoxDecoration(
                        shape: BoxShape.circle,
                        color: enabled
                            ? fluorescentGreen
                            : (theme.textTheme.bodySmall?.color ?? Colors.grey)
                                .withValues(alpha: 0.5),
                        boxShadow: enabled
                            ? [
                                BoxShadow(
                                  color: fluorescentGreen.withValues(alpha: 0.75),
                                  blurRadius: 6,
                                ),
                              ]
                            : null,
                      ),
                    ),
                    const SizedBox(width: 5),
                    Text(
                      label,
                      style: theme.textTheme.bodyMedium?.copyWith(
                        fontSize: 13,
                        fontWeight: FontWeight.w700,
                        color: enabled
                            ? fluorescentGreen
                            : (theme.textTheme.bodySmall?.color ?? Colors.grey),
                      ),
                    ),
                  ],
                ),
              ),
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
    if (axisKind == CurveAxisKind.exposureToExposure) {
      canvas.drawLine(Offset(0, size.height), Offset(size.width, 0), gridPaint);
    }

    final xMin = axisKind == CurveAxisKind.wavelengthAbsorb ? 380.0 : -6.0;
    final xMax = axisKind == CurveAxisKind.wavelengthAbsorb ? 780.0 : 6.0;
    final yMin = axisKind == CurveAxisKind.exposureToExposure ? -6.0 : 0.0;
    final yMax = axisKind == CurveAxisKind.exposureToExposure ? 6.0 : 1.0;
    final mode = axisKind == CurveAxisKind.exposureToExposure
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

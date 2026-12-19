import 'package:flutter/material.dart';

import 'app_long_press.dart';

/// Shared layer/plate visibility eye button used by both StyleStackPanel and ReNodeList.
/// Supports tap to toggle visibility and touch long-press / desktop right-click hold
/// (via [AppLongPressDetector]) to preview up to this layer.
class LayerVisibilityEyeButton extends StatelessWidget {
  const LayerVisibilityEyeButton({
    super.key,
    required this.visible,
    required this.tooltip,
    this.highlighted = false,
    this.enabled = true,
    this.width = 48.0,
    this.height = 24.0,
    this.matchCurveBox = false,
    this.onTap,
    this.onLongPressStart,
    this.onLongPressEnd,
    this.onLongPressCancel,
  });

  final bool visible;
  final String tooltip;
  final bool highlighted;
  final bool enabled;
  final double width;
  final double height;
  /// When true, renders with the exact square dark/light box, 6px radius, and subtle
  /// border of [CurvePreviewSquare] so eye & curve buttons sit symmetrically side by side.
  final bool matchCurveBox;
  final VoidCallback? onTap;
  final VoidCallback? onLongPressStart;
  final VoidCallback? onLongPressEnd;
  final VoidCallback? onLongPressCancel;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final radius = matchCurveBox ? 6.0 : 8.0;
    final bgColor = matchCurveBox
        ? (isDark ? const Color(0xFF161616) : const Color(0xFFEEEEEE))
        : (visible
            ? (isDark ? const Color(0xFF2E2E2E) : const Color(0xFFE5E5E5))
            : (isDark ? const Color(0xFF1A1A1A) : const Color(0xFFD5D5D5)));
    final activeBorder = matchCurveBox
        ? (highlighted
            ? theme.colorScheme.primary
            : theme.dividerColor.withValues(alpha: visible ? 0.9 : 0.55))
        : (highlighted
            ? theme.colorScheme.primary
            : (visible
                ? theme.colorScheme.primary.withValues(alpha: 0.45)
                : theme.dividerColor.withValues(alpha: 0.55)));
    final activeIconColor = matchCurveBox
        ? (highlighted
            ? theme.colorScheme.primary
            : (visible
                ? (isDark ? Colors.white : const Color(0xFF222222))
                : (isDark
                    ? Colors.white.withValues(alpha: 0.36)
                    : const Color(0xFF222222).withValues(alpha: 0.36))))
        : (highlighted || visible
            ? theme.colorScheme.primary
            : theme.textTheme.bodySmall?.color?.withValues(alpha: 0.55));

    return Tooltip(
      message: tooltip,
      triggerMode: TooltipTriggerMode.manual,
      child: AppLongPressDetector(
        enabled: enabled && onLongPressStart != null,
        onLongPressStart: onLongPressStart != null ? (_) => onLongPressStart!() : null,
        onLongPressEnd: onLongPressEnd,
        onLongPressCancel: onLongPressCancel ?? onLongPressEnd,
        child: Material(
          color: bgColor,
          borderRadius: BorderRadius.circular(radius),
          child: InkWell(
            borderRadius: BorderRadius.circular(radius),
            onTap: enabled ? onTap : null,
            child: Container(
              width: width,
              height: height,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(radius),
                border: Border.all(
                  color: activeBorder,
                  width: highlighted ? 1.4 : 1.0,
                ),
              ),
              child: Icon(
                visible ? Icons.visibility_outlined : Icons.visibility_off_outlined,
                size: matchCurveBox ? 18 : 17,
                color: activeIconColor,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

import 'package:flutter/material.dart';

/// Achromatic solid-color panel surface shared seamlessly across both
/// preview viewport and editing panels in dark & light themes.
/// (类名沿用以保持引用兼容；已移除拉丝纹理与渐变，仅为纯色。)
class BrushedMetalSurface extends StatelessWidget {
  const BrushedMetalSurface({
    super.key,
    required this.child,
    this.border,
    this.borderRadius,
  });

  final Widget child;
  final BoxBorder? border;
  final BorderRadius? borderRadius;

  static const Color darkColor = Color(0xFF1B1B1B);
  static const Color lightColor = Color(0xFFD0D0D0);

  @override
  Widget build(BuildContext context) {
    final isDark = Theme.of(context).brightness == Brightness.dark;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: isDark ? darkColor : lightColor,
        border: border,
        borderRadius: borderRadius,
      ),
      child: ClipRRect(
        borderRadius: borderRadius ?? BorderRadius.zero,
        child: child,
      ),
    );
  }
}

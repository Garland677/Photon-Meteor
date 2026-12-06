import 'package:flutter/material.dart';

/// Clean flat panel container using the active theme's surface color.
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

  @override
  Widget build(BuildContext context) {
    return DecoratedBox(
      decoration: BoxDecoration(
        color: Theme.of(context).colorScheme.surface,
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

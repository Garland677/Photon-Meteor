import 'dart:async';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

/// Pre-baked transparent PNG glow assets eliminating real-time Gaussian blur
/// (`BoxShadow` / `MaskFilter.blur`) overhead across the app.
class GlowAssets {
  GlowAssets._();

  static const String greenDotPath = 'assets/ui/glow_dot_green.png';
  static const String redDotPath = 'assets/ui/glow_dot_red.png';
  static const String radialWhitePath = 'assets/ui/glow_radial_white.png';
  static const String pillWhitePath = 'assets/ui/glow_pill_white.png';

  static ui.Image? _radialWhiteImage;
  static Future<ui.Image>? _radialWhiteLoading;

  static ui.Image? get radialWhiteImage => _radialWhiteImage;

  static Future<ui.Image> ensureRadialWhiteLoaded([VoidCallback? onLoaded]) {
    final existing = _radialWhiteImage;
    if (existing != null) return Future<ui.Image>.value(existing);
    final inflight = _radialWhiteLoading;
    if (inflight != null) {
      if (onLoaded != null) {
        inflight.then((_) => onLoaded());
      }
      return inflight;
    }
    final completer = Completer<ui.Image>();
    _radialWhiteLoading = completer.future;
    rootBundle.load(radialWhitePath).then((data) {
      ui.decodeImageFromList(data.buffer.asUint8List(), (img) {
        _radialWhiteImage = img;
        completer.complete(img);
        onLoaded?.call();
      });
    }).catchError((Object e, StackTrace st) {
      _radialWhiteLoading = null;
      if (!completer.isCompleted) {
        completer.completeError(e, st);
      }
    });
    return completer.future;
  }
}

/// Pre-baked fluorescent indicator dot (core + soft outer glow) occupying the
/// exact layout footprint of [coreSize] while overflowing smoothly for the glow.
class GlowDotAsset extends StatelessWidget {
  const GlowDotAsset.green({
    super.key,
    this.coreSize = 8.0,
    this.glowSize = 28.0,
  }) : assetPath = GlowAssets.greenDotPath;

  const GlowDotAsset.red({
    super.key,
    this.coreSize = 8.0,
    this.glowSize = 28.0,
  }) : assetPath = GlowAssets.redDotPath;

  final String assetPath;
  final double coreSize;
  final double glowSize;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: coreSize,
      height: coreSize,
      child: OverflowBox(
        maxWidth: glowSize,
        maxHeight: glowSize,
        child: IgnorePointer(
          child: Image.asset(
            assetPath,
            width: glowSize,
            height: glowSize,
            fit: BoxFit.contain,
            filterQuality: FilterQuality.low,
            isAntiAlias: true,
          ),
        ),
      ),
    );
  }
}

/// Pre-baked white radial glow asset tinted with [color] via `BlendMode.modulate`.
class GlowRadialAsset extends StatelessWidget {
  const GlowRadialAsset({
    super.key,
    required this.size,
    required this.color,
  });

  final double size;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return IgnorePointer(
      child: Image.asset(
        GlowAssets.radialWhitePath,
        width: size,
        height: size,
        color: color,
        colorBlendMode: BlendMode.modulate,
        fit: BoxFit.contain,
        filterQuality: FilterQuality.low,
        isAntiAlias: true,
      ),
    );
  }
}

/// Pre-baked 9-patch rounded pill outer glow tinted with [color].
class GlowPillAsset extends StatelessWidget {
  const GlowPillAsset({
    super.key,
    required this.color,
  });

  final Color color;

  @override
  Widget build(BuildContext context) {
    return IgnorePointer(
      child: Image.asset(
        GlowAssets.pillWhitePath,
        color: color,
        colorBlendMode: BlendMode.modulate,
        centerSlice: const Rect.fromLTWH(32, 24, 64, 16),
        fit: BoxFit.fill,
        filterQuality: FilterQuality.low,
        isAntiAlias: true,
      ),
    );
  }
}


/// 2Hz breathing fluorescent indicator dot (250ms up + 250ms down = 500ms period)
/// displayed on HomePage camera photo cards while background RAW merge / export is in progress.
class BreathingGlowDot extends StatefulWidget {
  const BreathingGlowDot.red({
    super.key,
    this.coreSize = 8.0,
    this.glowSize = 28.0,
  });

  final double coreSize;
  final double glowSize;

  @override
  State<BreathingGlowDot> createState() => _BreathingGlowDotState();
}

class _BreathingGlowDotState extends State<BreathingGlowDot>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 250),
  )..repeat(reverse: true);

  late final Animation<double> _curve = CurvedAnimation(
    parent: _controller,
    curve: Curves.easeInOutSine,
  );

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: _curve,
      builder: (context, child) {
        final t = _curve.value;
        final opacity = 0.22 + 0.78 * t;
        final scale = 0.88 + 0.20 * t;
        return Opacity(
          opacity: opacity,
          child: Transform.scale(
            scale: scale,
            child: child,
          ),
        );
      },
      child: GlowDotAsset.red(
        coreSize: widget.coreSize,
        glowSize: widget.glowSize,
      ),
    );
  }
}

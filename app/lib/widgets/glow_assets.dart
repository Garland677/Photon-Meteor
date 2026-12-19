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
  })  : assetPath = GlowAssets.greenDotPath,
        tintColor = null,
        colorMatrix = null;

  const GlowDotAsset.red({
    super.key,
    this.coreSize = 8.0,
    this.glowSize = 28.0,
  })  : assetPath = GlowAssets.redDotPath,
        tintColor = null,
        colorMatrix = null;

  const GlowDotAsset.yellow({
    super.key,
    this.coreSize = 8.0,
    this.glowSize = 28.0,
  })  : assetPath = GlowAssets.greenDotPath,
        tintColor = null,
        colorMatrix = _yellowFromGreenMatrix;

  const GlowDotAsset.white({
    super.key,
    this.coreSize = 8.0,
    this.glowSize = 28.0,
  })  : assetPath = GlowAssets.radialWhitePath,
        tintColor = const Color(0xFFFFFFFF),
        colorMatrix = null;

  /// Remaps `glow_dot_green.png` RGB channels to fluorescent yellow while keeping
  /// the exact same core diameter, halo radius, and alpha falloff as green & red dots.
  static const List<double> _yellowFromGreenMatrix = <double>[
    0.0, 1.0, 0.0, 0.0, 0.0,
    0.0, 0.90, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.85, 0.0, 0.0,
    0.0, 0.0, 0.0, 1.0, 0.0,
  ];

  final String assetPath;
  final Color? tintColor;
  final List<double>? colorMatrix;
  final double coreSize;
  final double glowSize;

  @override
  Widget build(BuildContext context) {
    final tint = tintColor;
    if (tint != null) {
      return SizedBox(
        width: coreSize,
        height: coreSize,
        child: OverflowBox(
          maxWidth: glowSize,
          maxHeight: glowSize,
          child: IgnorePointer(
            child: Stack(
              alignment: Alignment.center,
              children: [
                Image.asset(
                  assetPath,
                  width: glowSize,
                  height: glowSize,
                  color: tint,
                  colorBlendMode: BlendMode.modulate,
                  fit: BoxFit.contain,
                  filterQuality: FilterQuality.low,
                  isAntiAlias: true,
                ),
                Container(
                  width: coreSize,
                  height: coreSize,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: tint,
                  ),
                ),
              ],
            ),
          ),
        ),
      );
    }
    return SizedBox(
      width: coreSize,
      height: coreSize,
      child: OverflowBox(
        maxWidth: glowSize,
        maxHeight: glowSize,
        child: IgnorePointer(
          child: colorMatrix != null
              ? ColorFiltered(
                  colorFilter: ColorFilter.matrix(colorMatrix!),
                  child: Image.asset(
                    assetPath,
                    width: glowSize,
                    height: glowSize,
                    fit: BoxFit.contain,
                    filterQuality: FilterQuality.low,
                    isAntiAlias: true,
                  ),
                )
              : Image.asset(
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

  late final Animation<double> _opacityAnim =
      Tween<double>(begin: 0.22, end: 1.0).animate(_curve);
  late final Animation<double> _scaleAnim =
      Tween<double>(begin: 0.88, end: 1.08).animate(_curve);

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return FadeTransition(
      opacity: _opacityAnim,
      child: ScaleTransition(
        scale: _scaleAnim,
        child: GlowDotAsset.red(
          coreSize: widget.coreSize,
          glowSize: widget.glowSize,
        ),
      ),
    );
  }
}

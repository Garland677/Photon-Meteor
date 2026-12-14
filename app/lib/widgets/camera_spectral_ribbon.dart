import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../models/curve_math.dart';

/// Compact horizontal spectral ribbon for `CameraPage` (same height as the parameter bar).
///
/// - **Style/Sensory lightplate** (`spectralConfig != null` and `isImagingPreset == false`):
///   Shows the full 380..780 nm spectrum, locked black exclusion zones, and numbered sensory
///   keypoints (`1, 2, 3...`). Supports dragging sensory keypoints horizontally to shift their
///   wavelength in real time, and double-tapping a keypoint to reset it to the lightplate default.
///   Exclusion points are non-interactive; adding/deleting points or editing tolerance is disabled.
/// - **Imaging lightplate** (`isImagingPreset == true` or `spectralConfig == null`):
///   Shows NO sensory keypoints and is non-interactive; only the spectrum intervals utilized by
///   the lightplate's visible chromogenic layers remain illuminated while unused regions are masked
///   in black.
class CameraSpectralRibbon extends StatefulWidget {
  const CameraSpectralRibbon({
    super.key,
    required this.isImagingPreset,
    required this.layers,
    this.spectralConfig,
    this.height = 38.0,
    this.onSenseKeypointMoved,
    this.onSenseKeypointReset,
  });

  final bool isImagingPreset;
  final List<LayerItem> layers;
  final SpectralInitConfig? spectralConfig;
  final double height;
  final void Function(String keypointId, double wavelengthNm)? onSenseKeypointMoved;
  final void Function(String keypointId)? onSenseKeypointReset;

  /// Computes merged, sorted `[leftNm, rightNm]` spectrum intervals utilized by visible
  /// chromogenic layers within `[380.0, 780.0] nm`.
  static List<(double, double)> computeUtilizedIntervals(List<LayerItem> layers) {
    final raw = <(double, double)>[];
    for (final layer in layers) {
      if (!layer.visible || !layer.isChromogenic) continue;
      final ch = layer.chromogenic!;
      for (final src in ch.sources) {
        final l = (src.wavelengthNm - src.effectiveLeftHalfNm).clamp(380.0, 780.0).toDouble();
        final r = (src.wavelengthNm + src.effectiveRightHalfNm).clamp(380.0, 780.0).toDouble();
        if (r > l + 0.25) {
          raw.add((l, r));
        }
      }
    }
    if (raw.isEmpty) return const [];
    raw.sort((a, b) => a.$1.compareTo(b.$1));
    final merged = <(double, double)>[raw.first];
    for (var i = 1; i < raw.length; i++) {
      final cur = raw[i];
      final last = merged.last;
      if (cur.$1 <= last.$2 + 0.5) {
        merged[merged.length - 1] = (last.$1, math.max(last.$2, cur.$2));
      } else {
        merged.add(cur);
      }
    }
    return merged;
  }

  @override
  State<CameraSpectralRibbon> createState() => _CameraSpectralRibbonState();
}

class _CameraSpectralRibbonState extends State<CameraSpectralRibbon> {
  static const double _padH = 12.0;
  static const double _handleDiameter = 22.0;

  static const double _cancelDragDistance = 96.0;

  String? _draggingId;
  double? _dragStartFrac;
  double _dragAccumDx = 0.0;
  double? _wavelengthBeforeDrag;
  bool _dragCancelled = false;

  void _cancelActiveDrag(String kpId) {
    if (_draggingId != kpId || _dragCancelled) return;
    final prevNm = _wavelengthBeforeDrag;
    setState(() {
      _dragCancelled = true;
      _draggingId = null;
      _dragStartFrac = null;
      _dragAccumDx = 0.0;
      _wavelengthBeforeDrag = null;
    });
    HapticFeedback.lightImpact();
    if (prevNm != null) {
      widget.onSenseKeypointMoved?.call(kpId, prevNm);
    }
  }

  bool get _isInteractiveStyle =>
      !widget.isImagingPreset && widget.spectralConfig != null;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final outlineColor = isDark ? Colors.white24 : Colors.black26;

    return SizedBox(
      key: const ValueKey<String>('camera_spectral_ribbon'),
      height: widget.height,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final totalW = constraints.maxWidth;
          final trackW = math.max(1.0, totalW - _padH * 2.0);
          final sensePoints = _isInteractiveStyle
              ? widget.spectralConfig!.sensePoints
              : const <SpectralKeypoint>[];
          final excludePoints = _isInteractiveStyle
              ? widget.spectralConfig!.excludePoints
              : const <SpectralKeypoint>[];
          final utilizedIntervals = _isInteractiveStyle
              ? const <(double, double)>[]
              : CameraSpectralRibbon.computeUtilizedIntervals(widget.layers);

          return Stack(
            clipBehavior: Clip.none,
            children: [
              // Base spectrum bar (clipped rounded rectangle + exclusion or unused black masks)
              Positioned.fill(
                child: CustomPaint(
                  key: ValueKey<String>(
                    _isInteractiveStyle
                        ? 'camera_spectral_ribbon_style_canvas'
                        : 'camera_spectral_ribbon_imaging_canvas',
                  ),
                  painter: _CameraSpectralRibbonPainter(
                    padH: _padH,
                    isStyleMode: _isInteractiveStyle,
                    excludePoints: excludePoints,
                    utilizedIntervals: utilizedIntervals,
                    outlineColor: outlineColor,
                  ),
                ),
              ),
              // Numbered sensory keypoint handles ONLY in style mode
              if (_isInteractiveStyle)
                for (var i = 0; i < sensePoints.length; i++)
                  _buildSenseHandle(
                    kp: sensePoints[i],
                    displayNumber: i + 1,
                    trackLeft: _padH,
                    trackW: trackW,
                    totalH: widget.height,
                  ),
            ],
          );
        },
      ),
    );
  }

  Widget _buildSenseHandle({
    required SpectralKeypoint kp,
    required int displayNumber,
    required double trackLeft,
    required double trackW,
    required double totalH,
  }) {
    final frac = wavelengthToRibbonFraction(kp.wavelengthNm);
    final cx = trackLeft + frac * trackW;
    final isDragging = _draggingId == kp.id;
    final size = isDragging ? _handleDiameter + 3.0 : _handleDiameter;
    final fillColor = wavelengthToColor(kp.wavelengthNm);
    final luminance = fillColor.computeLuminance();
    final textColor = luminance > 0.52 ? Colors.black : Colors.white;
    const hitW = 34.0;

    return Positioned(
      left: cx - hitW * 0.5,
      top: 0,
      width: hitW,
      height: totalH,
      child: Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: (e) {
          if (_draggingId == kp.id && (e.buttons & kSecondaryMouseButton) != 0) {
            _cancelActiveDrag(kp.id);
          }
        },
        onPointerMove: (e) {
          if (_draggingId == kp.id && !_dragCancelled) {
            final dyOut = e.localPosition.dy < 0.0
                ? -e.localPosition.dy
                : (e.localPosition.dy > totalH ? e.localPosition.dy - totalH : 0.0);
            if ((e.buttons & kSecondaryMouseButton) != 0 || dyOut > _cancelDragDistance) {
              _cancelActiveDrag(kp.id);
            }
          }
        },
        child: GestureDetector(
          key: ValueKey<String>('camera_ribbon_kp_${kp.id}'),
          behavior: HitTestBehavior.opaque,
          onDoubleTap: () {
            HapticFeedback.mediumImpact();
            widget.onSenseKeypointReset?.call(kp.id);
          },
          onHorizontalDragStart: (_) {
            HapticFeedback.selectionClick();
            setState(() {
              _draggingId = kp.id;
              _dragStartFrac = wavelengthToRibbonFraction(kp.wavelengthNm);
              _dragAccumDx = 0.0;
              _wavelengthBeforeDrag = kp.wavelengthNm;
              _dragCancelled = false;
            });
          },
          onHorizontalDragUpdate: (details) {
            if (_dragCancelled || _draggingId != kp.id) return;
            final dyOut = details.localPosition.dy < 0.0
                ? -details.localPosition.dy
                : (details.localPosition.dy > totalH ? details.localPosition.dy - totalH : 0.0);
            if (dyOut > _cancelDragDistance) {
              _cancelActiveDrag(kp.id);
              return;
            }
            final startFrac = _dragStartFrac ?? wavelengthToRibbonFraction(kp.wavelengthNm);
            _dragAccumDx += details.delta.dx;
            final nextFrac = ((startFrac * trackW + _dragAccumDx) / trackW).clamp(0.0, 1.0);
            final nextNm = ribbonFractionToWavelength(nextFrac);
            widget.onSenseKeypointMoved?.call(kp.id, nextNm);
          },
          onHorizontalDragEnd: (_) {
            if (_draggingId == kp.id) {
              setState(() {
                _draggingId = null;
                _dragStartFrac = null;
                _dragAccumDx = 0.0;
                _wavelengthBeforeDrag = null;
                _dragCancelled = false;
              });
            }
          },
          onHorizontalDragCancel: () => _cancelActiveDrag(kp.id),
        child: Center(
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 90),
            width: size,
            height: size,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: fillColor,
              border: Border.all(
                color: isDragging ? Colors.white : Colors.white.withValues(alpha: 0.92),
                width: isDragging ? 2.2 : 1.7,
              ),
              boxShadow: [
                BoxShadow(
                  color: Colors.black.withValues(alpha: isDragging ? 0.65 : 0.48),
                  blurRadius: isDragging ? 5.0 : 3.0,
                  offset: const Offset(0, 1),
                ),
              ],
            ),
            child: Text(
              '$displayNumber',
              style: TextStyle(
                color: textColor,
                fontSize: 10.5,
                fontWeight: FontWeight.w800,
                height: 1.0,
                fontFeatures: const [FontFeature.tabularFigures()],
              ),
            ),
          ),
        ),
      ),
      ),
    );
  }
}

class _CameraSpectralRibbonPainter extends CustomPainter {
  const _CameraSpectralRibbonPainter({
    required this.padH,
    required this.isStyleMode,
    required this.excludePoints,
    required this.utilizedIntervals,
    required this.outlineColor,
  });

  final double padH;
  final bool isStyleMode;
  final List<SpectralKeypoint> excludePoints;
  final List<(double, double)> utilizedIntervals;
  final Color outlineColor;

  @override
  void paint(Canvas canvas, Size size) {
    const barVPad = 5.0;
    final barH = math.max(12.0, size.height - barVPad * 2.0);
    final trackRect = Rect.fromLTWH(
      padH,
      (size.height - barH) * 0.5,
      math.max(1.0, size.width - padH * 2.0),
      barH,
    );
    final barRRect = RRect.fromRectAndRadius(trackRect, const Radius.circular(6));

    // 1. Continuous 380..780 nm physical spectrum gradient
    const steps = 40;
    final colors = <Color>[];
    final stops = <double>[];
    for (var i = 0; i <= steps; i++) {
      final frac = i / steps;
      colors.add(wavelengthToColor(ribbonFractionToWavelength(frac)));
      stops.add(frac);
    }

    canvas.save();
    canvas.clipRRect(barRRect);
    canvas.drawRect(
      trackRect,
      Paint()
        ..shader = LinearGradient(
          colors: colors,
          stops: stops,
        ).createShader(trackRect),
    );

    final blackMaskPaint = Paint()..color = Colors.black.withValues(alpha: 0.92);

    if (isStyleMode) {
      // 2a. Style lightplate: black out locked exclusion notch bands
      for (final kp in excludePoints) {
        final hw = excludeHalfWidthNm(kp.tolerance);
        final leftNm = (kp.wavelengthNm - hw).clamp(380.0, 780.0);
        final rightNm = (kp.wavelengthNm + hw).clamp(380.0, 780.0);
        final x0 = trackRect.left + wavelengthToRibbonFraction(leftNm) * trackRect.width;
        final x1 = trackRect.left + wavelengthToRibbonFraction(rightNm) * trackRect.width;
        canvas.drawRect(
          Rect.fromLTRB(x0, trackRect.top, math.max(x1, x0 + 3.0), trackRect.bottom),
          blackMaskPaint,
        );
      }
    } else {
      // 2b. Imaging lightplate: black out everything OUTSIDE utilized layer spectrum bands
      if (utilizedIntervals.isEmpty) {
        canvas.drawRect(trackRect, blackMaskPaint);
      } else {
        double cursorNm = 380.0;
        for (final interval in utilizedIntervals) {
          final l = interval.$1.clamp(380.0, 780.0);
          final r = interval.$2.clamp(380.0, 780.0);
          if (l > cursorNm + 0.25) {
            final x0 = trackRect.left + wavelengthToRibbonFraction(cursorNm) * trackRect.width;
            final x1 = trackRect.left + wavelengthToRibbonFraction(l) * trackRect.width;
            canvas.drawRect(
              Rect.fromLTRB(x0, trackRect.top, x1, trackRect.bottom),
              blackMaskPaint,
            );
          }
          if (r > cursorNm) {
            cursorNm = r;
          }
        }
        if (cursorNm < 780.0 - 0.25) {
          final x0 = trackRect.left + wavelengthToRibbonFraction(cursorNm) * trackRect.width;
          canvas.drawRect(
            Rect.fromLTRB(x0, trackRect.top, trackRect.right, trackRect.bottom),
            blackMaskPaint,
          );
        }
      }
    }
    canvas.restore();

    // 3. Subtle border around spectrum bar
    canvas.drawRRect(
      barRRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.0
        ..color = outlineColor,
    );
  }

  @override
  bool shouldRepaint(covariant _CameraSpectralRibbonPainter oldDelegate) =>
      oldDelegate.padH != padH ||
      oldDelegate.isStyleMode != isStyleMode ||
      oldDelegate.outlineColor != outlineColor ||
      oldDelegate.excludePoints != excludePoints ||
      oldDelegate.utilizedIntervals != utilizedIntervals;
}

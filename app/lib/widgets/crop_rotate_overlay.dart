import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import 'desktop_drag_cancel_guard.dart';
import 'tactile_ruler_slider.dart';

class CropResult {
  const CropResult({
    required this.cropLeft,
    required this.cropTop,
    required this.cropWidth,
    required this.cropHeight,
    required this.rotationDeg,
  });

  final double cropLeft;
  final double cropTop;
  final double cropWidth;
  final double cropHeight;
  final double rotationDeg;
}

enum _DragHandle {
  none,
  move,
  topLeft,
  topRight,
  bottomLeft,
  bottomRight,
  top,
  bottom,
  left,
  right,
}

/// Interactive sensor-size crop & fine-straighten editor operating directly on the
/// 90-degree oriented image frame so portrait/landscape rotations allow full-frame cropping
/// without overflow or square aspect locking.
class CropRotateOverlay extends StatefulWidget {
  const CropRotateOverlay({
    super.key,
    required this.uncroppedImage,
    required this.initialCropLeft,
    required this.initialCropTop,
    required this.initialCropWidth,
    required this.initialCropHeight,
    required this.initialRotationDeg,
    required this.onApply,
    required this.onCancel,
  });

  /// Must already be oriented by `quarterTurns` (e.g. portrait after 90-deg turn).
  final ui.Image? uncroppedImage;
  final double initialCropLeft;
  final double initialCropTop;
  final double initialCropWidth;
  final double initialCropHeight;
  final double initialRotationDeg;
  final ValueChanged<CropResult> onApply;
  final VoidCallback onCancel;

  @override
  State<CropRotateOverlay> createState() => _CropRotateOverlayState();
}

class _CropRotateOverlayState extends State<CropRotateOverlay> {
  static const double _minCropSize = 0.12;

  late double _left;
  late double _top;
  late double _width;
  late double _height;
  late double _fineDeg; // [-45, +45]
  double? _lockedAspect; // null = Free, else width/height in pixels

  _DragHandle _dragHandle = _DragHandle.none;
  Offset _dragStartLocal = Offset.zero;
  double _startL = 0, _startT = 0, _startW = 1, _startH = 1;
  bool _dragCancelled = false;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  double get _imgAspect {
    final img = widget.uncroppedImage;
    if (img == null || img.height == 0) return 1.5;
    return img.width / img.height;
  }

  @override
  void initState() {
    super.initState();
    _left = widget.initialCropLeft.clamp(0.0, 1.0 - _minCropSize);
    _top = widget.initialCropTop.clamp(0.0, 1.0 - _minCropSize);
    _width = widget.initialCropWidth.clamp(_minCropSize, 1.0 - _left);
    _height = widget.initialCropHeight.clamp(_minCropSize, 1.0 - _top);
    _fineDeg = widget.initialRotationDeg.clamp(-45.0, 45.0);
  }

  /// Checks whether all 4 corners of `(l, t, w, h)` stay inside the oriented image `[0, 1]^2`
  /// under the fine straighten rotation `_fineDeg` used in `ideal_sensor.wgsl`.
  bool _fitsInsideRotatedImage(double l, double t, double w, double h, double rotDeg) {
    final aspect = _imgAspect;
    final rad = rotDeg * math.pi / 180.0;
    final cs = math.cos(rad);
    final sn = math.sin(rad);
    final corners = [
      (l, t),
      (l + w, t),
      (l, t + h),
      (l + w, t + h),
    ];
    for (final (u, v) in corners) {
      final px = (u - 0.5) * aspect;
      final py = v - 0.5;
      final rpx = px * cs + py * sn;
      final rpy = -px * sn + py * cs;
      final bu = rpx / aspect + 0.5;
      final bv = rpy + 0.5;
      if (bu < -1e-4 || bu > 1.0001 || bv < -1e-4 || bv > 1.0001) {
        return false;
      }
    }
    return true;
  }

  void _constrainToRotatedBounds() {
    if (_fitsInsideRotatedImage(_left, _top, _width, _height, _fineDeg)) {
      return;
    }
    double lo = 0.1;
    double hi = 1.0;
    for (var i = 0; i < 18; i++) {
      final mid = (lo + hi) * 0.5;
      final nl = 0.5 + (_left - 0.5) * mid;
      final nt = 0.5 + (_top - 0.5) * mid;
      final nw = _width * mid;
      final nh = _height * mid;
      if (_fitsInsideRotatedImage(nl, nt, nw, nh, _fineDeg)) {
        lo = mid;
      } else {
        hi = mid;
      }
    }
    _left = (0.5 + (_left - 0.5) * lo).clamp(0.0, 1.0 - _minCropSize);
    _top = (0.5 + (_top - 0.5) * lo).clamp(0.0, 1.0 - _minCropSize);
    _width = (_width * lo).clamp(_minCropSize, 1.0 - _left);
    _height = (_height * lo).clamp(_minCropSize, 1.0 - _top);
  }

  void _applyAspectPreset(double? targetPixelAspect) {
    setState(() {
      _lockedAspect = targetPixelAspect;
      if (targetPixelAspect == null) return;
      final imgAsp = _imgAspect;
      final cx = _left + _width * 0.5;
      final cy = _top + _height * 0.5;
      final normRatio = targetPixelAspect / imgAsp;
      var nw = _width;
      var nh = nw / normRatio;
      if (nh > 1.0) {
        nh = 1.0;
        nw = nh * normRatio;
      }
      if (nw > 1.0) {
        nw = 1.0;
        nh = nw / normRatio;
      }
      _width = nw.clamp(_minCropSize, 1.0);
      _height = nh.clamp(_minCropSize, 1.0);
      _left = (cx - _width * 0.5).clamp(0.0, 1.0 - _width);
      _top = (cy - _height * 0.5).clamp(0.0, 1.0 - _height);
      _constrainToRotatedBounds();
    });
  }

  /// Fits the oriented image strictly inside `boxSize` even when rotated by `_fineDeg` (no overflow).
  Rect _fittedImageRect(Size boxSize) {
    const pad = 20.0;
    final availW = math.max(boxSize.width - pad * 2, 1.0);
    final availH = math.max(boxSize.height - pad * 2, 1.0);
    final aspect = _imgAspect;

    // Bounding-box inflation factor for fine rotation so corners never clip outside viewport
    final rad = _fineDeg.abs() * math.pi / 180.0;
    final cs = math.cos(rad);
    final sn = math.sin(rad);
    final boxAspW = cs * aspect + sn;
    final boxAspH = sn * aspect + cs;
    final k = math.min(availW / math.max(boxAspW, 1e-4), availH / math.max(boxAspH, 1e-4));
    final drawW = aspect * k;
    final drawH = k;

    return Rect.fromCenter(
      center: Offset(boxSize.width * 0.5, boxSize.height * 0.5),
      width: drawW,
      height: drawH,
    );
  }

  _DragHandle _hitTestHandle(Offset pos, Rect cropRect) {
    const cornerR = 24.0;
    const edgeBand = 18.0;
    if ((pos - cropRect.topLeft).distance <= cornerR) return _DragHandle.topLeft;
    if ((pos - cropRect.topRight).distance <= cornerR) return _DragHandle.topRight;
    if ((pos - cropRect.bottomLeft).distance <= cornerR) return _DragHandle.bottomLeft;
    if ((pos - cropRect.bottomRight).distance <= cornerR) return _DragHandle.bottomRight;

    if ((pos.dy - cropRect.top).abs() <= edgeBand &&
        pos.dx >= cropRect.left &&
        pos.dx <= cropRect.right) {
      return _DragHandle.top;
    }
    if ((pos.dy - cropRect.bottom).abs() <= edgeBand &&
        pos.dx >= cropRect.left &&
        pos.dx <= cropRect.right) {
      return _DragHandle.bottom;
    }
    if ((pos.dx - cropRect.left).abs() <= edgeBand &&
        pos.dy >= cropRect.top &&
        pos.dy <= cropRect.bottom) {
      return _DragHandle.left;
    }
    if ((pos.dx - cropRect.right).abs() <= edgeBand &&
        pos.dy >= cropRect.top &&
        pos.dy <= cropRect.bottom) {
      return _DragHandle.right;
    }
    if (cropRect.contains(pos)) return _DragHandle.move;
    return _DragHandle.none;
  }

  void _cancelActiveDrag() {
    if (_dragHandle == _DragHandle.none || _dragCancelled) return;
    _dragCancelGuard.disarm();
    setState(() {
      _left = _startL;
      _top = _startT;
      _width = _startW;
      _height = _startH;
      _dragHandle = _DragHandle.none;
      _dragCancelled = true;
    });
    HapticFeedback.lightImpact();
  }

  void _onPanStart(DragStartDetails details, Rect imgRect) {
    final cropRect = Rect.fromLTWH(
      imgRect.left + _left * imgRect.width,
      imgRect.top + _top * imgRect.height,
      _width * imgRect.width,
      _height * imgRect.height,
    );
    _dragCancelled = false;
    _dragHandle = _hitTestHandle(details.localPosition, cropRect);
    _dragStartLocal = details.localPosition;
    _startL = _left;
    _startT = _top;
    _startW = _width;
    _startH = _height;
    if (_dragHandle != _DragHandle.none) {
      _dragCancelGuard.arm(_cancelActiveDrag);
    }
  }

  double _distanceOutsideRect(Offset pos, Rect rect) {
    final dx = pos.dx < rect.left ? rect.left - pos.dx : (pos.dx > rect.right ? pos.dx - rect.right : 0.0);
    final dy = pos.dy < rect.top ? rect.top - pos.dy : (pos.dy > rect.bottom ? pos.dy - rect.bottom : 0.0);
    return math.sqrt(dx * dx + dy * dy);
  }

  void _onPanUpdate(DragUpdateDetails details, Rect imgRect) {
    if (_dragCancelled || _dragHandle == _DragHandle.none) return;
    if (_distanceOutsideRect(details.localPosition, imgRect) > 130.0) {
      _cancelActiveDrag();
      return;
    }
    final dx = (details.localPosition.dx - _dragStartLocal.dx) / math.max(imgRect.width, 1.0);
    final dy = (details.localPosition.dy - _dragStartLocal.dy) / math.max(imgRect.height, 1.0);

    var nl = _startL;
    var nt = _startT;
    var nw = _startW;
    var nh = _startH;

    switch (_dragHandle) {
      case _DragHandle.move:
        nl = (_startL + dx).clamp(0.0, 1.0 - _startW);
        nt = (_startT + dy).clamp(0.0, 1.0 - _startH);
        break;
      case _DragHandle.left:
        nl = (_startL + dx).clamp(0.0, _startL + _startW - _minCropSize);
        nw = _startL + _startW - nl;
        break;
      case _DragHandle.right:
        nw = (_startW + dx).clamp(_minCropSize, 1.0 - _startL);
        break;
      case _DragHandle.top:
        nt = (_startT + dy).clamp(0.0, _startT + _startH - _minCropSize);
        nh = _startT + _startH - nt;
        break;
      case _DragHandle.bottom:
        nh = (_startH + dy).clamp(_minCropSize, 1.0 - _startT);
        break;
      case _DragHandle.topLeft:
        nl = (_startL + dx).clamp(0.0, _startL + _startW - _minCropSize);
        nt = (_startT + dy).clamp(0.0, _startT + _startH - _minCropSize);
        nw = _startL + _startW - nl;
        nh = _startT + _startH - nt;
        break;
      case _DragHandle.topRight:
        nt = (_startT + dy).clamp(0.0, _startT + _startH - _minCropSize);
        nw = (_startW + dx).clamp(_minCropSize, 1.0 - _startL);
        nh = _startT + _startH - nt;
        break;
      case _DragHandle.bottomLeft:
        nl = (_startL + dx).clamp(0.0, _startL + _startW - _minCropSize);
        nw = _startL + _startW - nl;
        nh = (_startH + dy).clamp(_minCropSize, 1.0 - _startT);
        break;
      case _DragHandle.bottomRight:
        nw = (_startW + dx).clamp(_minCropSize, 1.0 - _startL);
        nh = (_startH + dy).clamp(_minCropSize, 1.0 - _startT);
        break;
      case _DragHandle.none:
        return;
    }

    if (_lockedAspect != null && _dragHandle != _DragHandle.move) {
      final normRatio = _lockedAspect! / _imgAspect;
      if (_dragHandle == _DragHandle.top || _dragHandle == _DragHandle.bottom) {
        nw = (nh * normRatio).clamp(_minCropSize, 1.0);
        nl = (_startL + (_startW - nw) * 0.5).clamp(0.0, 1.0 - nw);
      } else {
        nh = (nw / normRatio).clamp(_minCropSize, 1.0);
        if (_dragHandle == _DragHandle.topLeft || _dragHandle == _DragHandle.topRight) {
          nt = (_startT + _startH - nh).clamp(0.0, 1.0 - nh);
        } else {
          nt = nt.clamp(0.0, 1.0 - nh);
        }
      }
    }

    if (_fitsInsideRotatedImage(nl, nt, nw, nh, _fineDeg)) {
      setState(() {
        _left = nl;
        _top = nt;
        _width = nw;
        _height = nh;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final rotRad = _fineDeg * math.pi / 180.0;

    return Column(
      children: [
        // Top aspect ratio bar
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
          color: theme.cardColor.withValues(alpha: 0.9),
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                _AspectChip(
                  label: l10n.cropFree,
                  selected: _lockedAspect == null,
                  onTap: () => _applyAspectPreset(null),
                ),
                _AspectChip(
                  label: l10n.cropOriginal,
                  selected: _lockedAspect != null && (_lockedAspect! - _imgAspect).abs() < 1e-3,
                  onTap: () => _applyAspectPreset(_imgAspect),
                ),
                _AspectChip(
                  label: '1:1',
                  selected: _lockedAspect != null && (_lockedAspect! - 1.0).abs() < 1e-3,
                  onTap: () => _applyAspectPreset(1.0),
                ),
                _AspectChip(
                  label: '4:3',
                  selected: _lockedAspect != null && (_lockedAspect! - 4 / 3).abs() < 1e-3,
                  onTap: () => _applyAspectPreset(4 / 3),
                ),
                _AspectChip(
                  label: '3:2',
                  selected: _lockedAspect != null && (_lockedAspect! - 3 / 2).abs() < 1e-3,
                  onTap: () => _applyAspectPreset(3 / 2),
                ),
                _AspectChip(
                  label: '16:9',
                  selected: _lockedAspect != null && (_lockedAspect! - 16 / 9).abs() < 1e-3,
                  onTap: () => _applyAspectPreset(16 / 9),
                ),
              ],
            ),
          ),
        ),

        // Interactive crop canvas (always contained cleanly within preview pane)
        Expanded(
          child: LayoutBuilder(
            builder: (context, constraints) {
              final boxSize = Size(constraints.maxWidth, constraints.maxHeight);
              final imgRect = _fittedImageRect(boxSize);
              final cropRect = Rect.fromLTWH(
                imgRect.left + _left * imgRect.width,
                imgRect.top + _top * imgRect.height,
                _width * imgRect.width,
                _height * imgRect.height,
              );

              return Listener(
                behavior: HitTestBehavior.translucent,
                onPointerDown: (e) {
                  if (_dragHandle != _DragHandle.none && (e.buttons & kSecondaryMouseButton) != 0) {
                    _cancelActiveDrag();
                  }
                },
                onPointerMove: (e) {
                  if (_dragHandle != _DragHandle.none && !_dragCancelled) {
                    if ((e.buttons & kSecondaryMouseButton) != 0 ||
                        _distanceOutsideRect(e.localPosition, imgRect) > 130.0) {
                      _cancelActiveDrag();
                    }
                  }
                },
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onPanStart: (d) => _onPanStart(d, imgRect),
                  onPanUpdate: (d) => _onPanUpdate(d, imgRect),
                  onPanEnd: (_) {
                    _dragCancelGuard.disarm();
                    _dragHandle = _DragHandle.none;
                    _dragCancelled = false;
                  },
                  onPanCancel: () {
                    if (_dragHandle != _DragHandle.none && !_dragCancelled) {
                      _cancelActiveDrag();
                    } else {
                      _dragCancelGuard.disarm();
                      _dragHandle = _DragHandle.none;
                      _dragCancelled = false;
                    }
                  },
                  child: ClipRect(
                  child: Stack(
                    fit: StackFit.expand,
                    children: [
                      if (widget.uncroppedImage != null)
                        Positioned.fromRect(
                          rect: imgRect,
                          child: Transform.rotate(
                            angle: rotRad,
                            child: RawImage(
                              image: widget.uncroppedImage,
                              fit: BoxFit.fill,
                            ),
                          ),
                        ),
                      CustomPaint(
                        size: boxSize,
                        painter: _CropMaskPainter(
                          cropRect: cropRect,
                          accent: theme.colorScheme.primary,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              );
            },
          ),
        ),

        // Bottom fine-rotation slider & confirm/cancel controls (90-deg buttons moved to Print panel)
        Container(
          padding: const EdgeInsets.fromLTRB(16, 8, 16, 12),
          decoration: BoxDecoration(
            color: theme.cardColor,
            border: Border(top: BorderSide(color: theme.dividerColor)),
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              TactileRulerSlider(
                label: l10n.cropRotation,
                value: _fineDeg,
                min: -45.0,
                max: 45.0,
                defaultValue: 0.0,
                precision: 1,
                suffix: '°',
                divisions: 30,
                onChanged: (v) {
                  setState(() {
                    _fineDeg = v;
                    _constrainToRotatedBounds();
                  });
                },
                onChangeEnd: (v) {
                  setState(() {
                    _fineDeg = v;
                    _constrainToRotatedBounds();
                  });
                },
              ),
              const SizedBox(height: 6),
              Row(
                children: [
                  TextButton(
                    onPressed: () {
                      setState(() {
                        _left = 0.0;
                        _top = 0.0;
                        _width = 1.0;
                        _height = 1.0;
                        _fineDeg = 0.0;
                        _lockedAspect = null;
                      });
                    },
                    child: Text(l10n.cropReset),
                  ),
                  const Spacer(),
                  OutlinedButton(
                    onPressed: widget.onCancel,
                    child: Text(l10n.cropCancel),
                  ),
                  const SizedBox(width: 10),
                  FilledButton(
                    onPressed: () => widget.onApply(
                      CropResult(
                        cropLeft: _left,
                        cropTop: _top,
                        cropWidth: _width,
                        cropHeight: _height,
                        rotationDeg: _fineDeg,
                      ),
                    ),
                    child: Text(l10n.cropApply),
                  ),
                ],
              ),
            ],
          ),
        ),
      ],
    );
  }
}

class _AspectChip extends StatelessWidget {
  const _AspectChip({
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 4),
      child: ChoiceChip(
        label: Text(label, style: const TextStyle(fontSize: 12)),
        selected: selected,
        visualDensity: VisualDensity.compact,
        selectedColor: theme.colorScheme.primary.withValues(alpha: 0.25),
        onSelected: (_) => onTap(),
      ),
    );
  }
}

class _CropMaskPainter extends CustomPainter {
  const _CropMaskPainter({required this.cropRect, required this.accent});

  final Rect cropRect;
  final Color accent;

  @override
  void paint(Canvas canvas, Size size) {
    final maskPath = Path()
      ..addRect(Offset.zero & size)
      ..addRect(cropRect)
      ..fillType = PathFillType.evenOdd;
    canvas.drawPath(maskPath, Paint()..color = Colors.black.withValues(alpha: 0.58));

    final gridPaint = Paint()
      ..color = Colors.white.withValues(alpha: 0.42)
      ..strokeWidth = 0.9;
    for (var i = 1; i <= 2; i++) {
      final x = cropRect.left + cropRect.width * (i / 3.0);
      final y = cropRect.top + cropRect.height * (i / 3.0);
      canvas.drawLine(Offset(x, cropRect.top), Offset(x, cropRect.bottom), gridPaint);
      canvas.drawLine(Offset(cropRect.left, y), Offset(cropRect.right, y), gridPaint);
    }

    canvas.drawRect(
      cropRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..color = Colors.white
        ..strokeWidth = 1.6,
    );

    final handlePaint = Paint()
      ..color = Colors.white
      ..strokeWidth = 3.6
      ..strokeCap = StrokeCap.square;
    const len = 18.0;

    canvas.drawLine(cropRect.topLeft, cropRect.topLeft + const Offset(len, 0), handlePaint);
    canvas.drawLine(cropRect.topLeft, cropRect.topLeft + const Offset(0, len), handlePaint);
    canvas.drawLine(cropRect.topRight, cropRect.topRight + const Offset(-len, 0), handlePaint);
    canvas.drawLine(cropRect.topRight, cropRect.topRight + const Offset(0, len), handlePaint);
    canvas.drawLine(cropRect.bottomLeft, cropRect.bottomLeft + const Offset(len, 0), handlePaint);
    canvas.drawLine(cropRect.bottomLeft, cropRect.bottomLeft + const Offset(0, -len), handlePaint);
    canvas.drawLine(cropRect.bottomRight, cropRect.bottomRight + const Offset(-len, 0), handlePaint);
    canvas.drawLine(cropRect.bottomRight, cropRect.bottomRight + const Offset(0, -len), handlePaint);

    final edgePaint = Paint()
      ..color = accent
      ..strokeWidth = 3.2
      ..strokeCap = StrokeCap.round;
    const bar = 14.0;
    final cx = cropRect.center.dx;
    final cy = cropRect.center.dy;
    canvas.drawLine(Offset(cx - bar, cropRect.top), Offset(cx + bar, cropRect.top), edgePaint);
    canvas.drawLine(Offset(cx - bar, cropRect.bottom), Offset(cx + bar, cropRect.bottom), edgePaint);
    canvas.drawLine(Offset(cropRect.left, cy - bar), Offset(cropRect.left, cy + bar), edgePaint);
    canvas.drawLine(Offset(cropRect.right, cy - bar), Offset(cropRect.right, cy + bar), edgePaint);
  }

  @override
  bool shouldRepaint(covariant _CropMaskPainter oldDelegate) =>
      oldDelegate.cropRect != cropRect || oldDelegate.accent != accent;
}

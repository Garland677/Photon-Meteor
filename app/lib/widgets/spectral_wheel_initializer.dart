import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/curve_math.dart';
import '../models/spectral_init.dart';
import 'desktop_drag_cancel_guard.dart';
import 'section_reset_button.dart';
import 'tactile_ruler_slider.dart';

/// Adaptive Full-Spectrum Spectral Wheel Initializer shown when an image's Imaging section
/// is not yet committed into an editable layer stack (`!doc.imagingInitialized`).
class SpectralWheelInitializer extends StatefulWidget {
  const SpectralWheelInitializer({
    super.key,
    required this.config,
    required this.onPreviewConfigChanged,
    required this.onCommitConfigChanged,
    required this.onGenerateLightplate,
    required this.onResetImaging,
    required this.resetToken,
  });

  final SpectralInitConfig config;
  final ValueChanged<SpectralInitConfig> onPreviewConfigChanged;
  final ValueChanged<SpectralInitConfig> onCommitConfigChanged;
  final VoidCallback onGenerateLightplate;
  final VoidCallback onResetImaging;
  final int resetToken;

  @override
  State<SpectralWheelInitializer> createState() => _SpectralWheelInitializerState();
}

class _SpectralWheelInitializerState extends State<SpectralWheelInitializer> {
  String? _selectedId;
  final SecondaryClickDragCancelGuard _reorderCancelGuard = SecondaryClickDragCancelGuard();
  bool _reorderCancelled = false;

  @override
  void dispose() {
    _reorderCancelGuard.dispose();
    super.dispose();
  }

  SpectralKeypoint? get _selectedPoint {
    final pts = widget.config.keypoints;
    if (pts.isEmpty) return null;
    if (_selectedId != null) {
      for (final p in pts) {
        if (p.id == _selectedId) return p;
      }
    }
    return pts.first;
  }

  void _updatePoint(
    String id, {
    double? wavelengthNm,
    double? tolerance,
    SpectralPointKind? kind,
    required bool commit,
  }) {
    final nextPts = widget.config.keypoints.map((kp) {
      if (kp.id != id) return kp;
      return kp.copyWith(
        wavelengthNm: wavelengthNm,
        tolerance: tolerance,
        kind: kind,
      );
    }).toList();
    // Guard: ensure at least 1 sense point remains.
    if (!nextPts.any((kp) => kp.kind == SpectralPointKind.sense)) {
      return;
    }
    final nextCfg = widget.config.copyWith(keypoints: nextPts);
    if (commit) {
      widget.onCommitConfigChanged(nextCfg);
    } else {
      widget.onPreviewConfigChanged(nextCfg);
    }
  }

  void _addPointAtWavelength(double nm) {
    final now = DateTime.now().microsecondsSinceEpoch;
    final id = 'kp_$now';
    final nextPts = [
      ...widget.config.keypoints,
      SpectralKeypoint(
        id: id,
        wavelengthNm: nm.clamp(380.0, 780.0),
        tolerance: 0.90,
        kind: SpectralPointKind.sense,
      ),
    ];
    HapticFeedback.selectionClick();
    setState(() => _selectedId = id);
    widget.onCommitConfigChanged(widget.config.copyWith(keypoints: nextPts));
  }

  void _deletePoint(SpectralKeypoint kp) {
    if (kp.kind == SpectralPointKind.sense && widget.config.sensePoints.length <= 1) {
      return;
    }
    final nextPts = widget.config.keypoints.where((p) => p.id != kp.id).toList();
    if (_selectedId == kp.id) {
      _selectedId = nextPts.isNotEmpty ? nextPts.first.id : null;
    }
    HapticFeedback.lightImpact();
    widget.onCommitConfigChanged(widget.config.copyWith(keypoints: nextPts));
  }

  void _reorderSensePoints(int oldIdx, int newIdx) {
    if (_reorderCancelled) {
      _reorderCancelled = false;
      return;
    }
    final excludes = widget.config.excludePoints;
    final senses = widget.config.sensePoints;
    if (oldIdx < 0 || oldIdx >= senses.length) return;
    var target = newIdx;
    if (target > oldIdx) target -= 1;
    if (target < 0 || target >= senses.length || target == oldIdx) return;
    final moved = senses.removeAt(oldIdx);
    senses.insert(target, moved);
    HapticFeedback.selectionClick();
    widget.onCommitConfigChanged(
      widget.config.copyWith(keypoints: [...excludes, ...senses]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final excludes = widget.config.excludePoints;
    final senses = widget.config.sensePoints;
    final voronoi = computeNormalizedVoronoiBands(widget.config.keypoints);
    final isFilm = widget.config.style == SpectralInitStyle.film;

    return ListView(
      padding: const EdgeInsets.fromLTRB(10, 6, 10, 16),
      children: [
        // Top row: Target style (Film / Natural) + Generate Lightplate CTA + Reset icon
        Row(
          children: [
            SegmentedButton<SpectralInitStyle>(
              showSelectedIcon: false,
              style: ButtonStyle(
                visualDensity: VisualDensity.compact,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                padding: const WidgetStatePropertyAll(
                  EdgeInsets.symmetric(horizontal: 10, vertical: 4),
                ),
                textStyle: WidgetStatePropertyAll(
                  theme.textTheme.labelSmall?.copyWith(fontWeight: FontWeight.w600),
                ),
              ),
              segments: [
                ButtonSegment(
                  value: SpectralInitStyle.film,
                  label: Text(l10n.presetHighContrastFilmName),
                ),
                ButtonSegment(
                  value: SpectralInitStyle.natural,
                  label: Text(l10n.presetNaturalName),
                ),
              ],
              selected: {widget.config.style},
              onSelectionChanged: (sel) {
                widget.onCommitConfigChanged(
                  widget.config.copyWith(style: sel.first),
                );
              },
            ),
            const Spacer(),
            FilledButton(
              key: const ValueKey('spectral_generate_btn'),
              onPressed: widget.onGenerateLightplate,
              style: FilledButton.styleFrom(
                visualDensity: VisualDensity.compact,
                backgroundColor: isFilm ? const Color(0xFFD99A3B) : scheme.primary,
                foregroundColor: isFilm ? Colors.black : scheme.onPrimary,
                padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 6),
              ),
              child: Text(
                l10n.generateLightplateBtn,
                style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w700),
              ),
            ),
            const SizedBox(width: 4),
            SectionResetButton(
              key: const ValueKey('section_reset_spectral_init'),
              label: l10n.resetSectionImaging,
              confirmLabel: l10n.resetConfirmHint,
              onConfirmed: widget.onResetImaging,
              resetToken: widget.resetToken,
              iconOnly: true,
            ),
          ],
        ),
        const SizedBox(height: 8),

        // Linear 380–780 nm Full-Spectrum Ribbon (strictly linear physical spectrum, no magenta)
        SizedBox(
          height: 84,
          child: _SpectralRibbonCanvas(
            key: const ValueKey('spectral_ribbon_canvas'),
            keypoints: widget.config.keypoints,
            selectedId: _selectedPoint?.id,
            voronoi: voronoi,
            onSelectPoint: (id) => setState(() => _selectedId = id),
            onDragPointPreview: (id, nm) =>
                _updatePoint(id, wavelengthNm: nm, commit: false),
            onDragPointCommit: (id, nm) =>
                _updatePoint(id, wavelengthNm: nm, commit: true),
            onTapAddWavelength: _addPointAtWavelength,
          ),
        ),
        const SizedBox(height: 4),
        Center(
          child: Text(
            l10n.spectralAddHint,
            style: theme.textTheme.labelSmall?.copyWith(
              color: theme.colorScheme.onSurfaceVariant,
              fontSize: 10.5,
            ),
          ),
        ),
        const SizedBox(height: 8),

        // Exclusion keypoints section at TOP
        if (excludes.isNotEmpty) ...[
          Padding(
            padding: const EdgeInsets.only(left: 2, bottom: 4),
            child: Text(
              l10n.spectralExcludeSectionTitle,
              style: theme.textTheme.labelSmall?.copyWith(
                fontWeight: FontWeight.w700,
                color: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          ),
          for (final kp in excludes)
            _KeypointRowCard(
              key: ValueKey('kp_card_${kp.id}'),
              keypoint: kp,
              l10n: l10n,
              isSelected: _selectedPoint?.id == kp.id,
              canDelete: true,
              canToggleKind: true,
              onTapSelect: () => setState(() => _selectedId = kp.id),
              onPreviewTolerance: (v) =>
                  _updatePoint(kp.id, tolerance: v, commit: false),
              onCommitTolerance: (v) =>
                  _updatePoint(kp.id, tolerance: v, commit: true),
              onToggleKind: () => _updatePoint(
                kp.id,
                kind: SpectralPointKind.sense,
                commit: true,
              ),
              onDelete: () => _deletePoint(kp),
            ),
          const SizedBox(height: 8),
        ],

        // Bordered Reorderable Sub-Box for Sense Keypoints
        Container(
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(12),
            border: Border.all(
              color: scheme.outlineVariant.withValues(alpha: 0.72),
            ),
            color: scheme.surfaceContainerLow.withValues(alpha: 0.55),
          ),
          padding: const EdgeInsets.fromLTRB(6, 6, 6, 4),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(4, 2, 4, 6),
                child: Row(
                  children: [
                    Icon(
                      Icons.layers_outlined,
                      size: 14,
                      color: scheme.onSurfaceVariant,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        l10n.spectralSenseSectionTitle,
                        style: theme.textTheme.labelSmall?.copyWith(
                          fontWeight: FontWeight.w700,
                          color: scheme.onSurfaceVariant,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
              ReorderableListView.builder(
                shrinkWrap: true,
                physics: const NeverScrollableScrollPhysics(),
                buildDefaultDragHandles: false,
                itemCount: senses.length,
                onReorderStart: (_) {
                  _reorderCancelled = false;
                  _reorderCancelGuard.arm(() {
                    _reorderCancelled = true;
                    HapticFeedback.lightImpact();
                  });
                },
                onReorderEnd: (_) => _reorderCancelGuard.disarm(),
                onReorder: _reorderSensePoints,
                proxyDecorator: (child, index, animation) => Material(
                  color: Colors.transparent,
                  elevation: 4,
                  borderRadius: BorderRadius.circular(10),
                  child: child,
                ),
                itemBuilder: (context, idx) {
                  final kp = senses[idx];
                  final canDemoteOrDelete = senses.length > 1;
                  final share = voronoi[kp.id]?.normalizedShare;
                  return _KeypointRowCard(
                    key: ValueKey('kp_sense_${kp.id}'),
                    keypoint: kp,
                    l10n: l10n,
                    isSelected: _selectedPoint?.id == kp.id,
                    canDelete: canDemoteOrDelete,
                    canToggleKind: canDemoteOrDelete,
                    reorderIndex: idx,
                    normalizedShare: share,
                    onTapSelect: () => setState(() => _selectedId = kp.id),
                    onPreviewTolerance: (v) =>
                        _updatePoint(kp.id, tolerance: v, commit: false),
                    onCommitTolerance: (v) =>
                        _updatePoint(kp.id, tolerance: v, commit: true),
                    onToggleKind: () => _updatePoint(
                      kp.id,
                      kind: SpectralPointKind.exclude,
                      commit: true,
                    ),
                    onDelete: () => _deletePoint(kp),
                  );
                },
              ),
            ],
          ),
        ),
      ],
    );
  }
}

class _SpectralRibbonCanvas extends StatefulWidget {
  const _SpectralRibbonCanvas({
    super.key,
    required this.keypoints,
    required this.selectedId,
    required this.voronoi,
    required this.onSelectPoint,
    required this.onDragPointPreview,
    required this.onDragPointCommit,
    required this.onTapAddWavelength,
  });

  final List<SpectralKeypoint> keypoints;
  final String? selectedId;
  final Map<String, VoronoiSenseBand> voronoi;
  final ValueChanged<String> onSelectPoint;
  final void Function(String id, double nm) onDragPointPreview;
  final void Function(String id, double nm) onDragPointCommit;
  final ValueChanged<double> onTapAddWavelength;

  @override
  State<_SpectralRibbonCanvas> createState() => _SpectralRibbonCanvasState();
}

class _SpectralRibbonCanvasState extends State<_SpectralRibbonCanvas> {
  static const double _padH = 14.0;
  static const double _barTop = 22.0;
  static const double _barH = 28.0;

  String? _draggingId;
  String? _pendingDragId;
  bool _movedDuringGesture = false;
  double? _wavelengthBeforeDrag;
  bool _dragCancelled = false;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  void _cancelActiveDrag() {
    final id = _draggingId;
    if (id == null || _dragCancelled) return;
    final prevNm = _wavelengthBeforeDrag;
    _dragCancelGuard.disarm();
    setState(() {
      _draggingId = null;
      _pendingDragId = null;
      _movedDuringGesture = false;
      _wavelengthBeforeDrag = null;
      _dragCancelled = true;
    });
    HapticFeedback.lightImpact();
    if (prevNm != null) {
      widget.onDragPointPreview(id, prevNm);
    }
  }

  Rect _trackRect(Size size) {
    final w = math.max(size.width - 2.0 * _padH, 1.0);
    return Rect.fromLTWH(_padH, _barTop, w, _barH);
  }

  Offset _markerPos(Size size, double nm) {
    final rect = _trackRect(size);
    final x = rect.left + wavelengthToRibbonFraction(nm) * rect.width;
    return Offset(x, rect.center.dy);
  }

  double _posToWavelength(Size size, Offset local) {
    final rect = _trackRect(size);
    final frac = ((local.dx - rect.left) / math.max(rect.width, 1.0)).clamp(0.0, 1.0);
    return ribbonFractionToWavelength(frac);
  }

  String? _hitTestMarker(Size size, Offset local) {
    String? bestId;
    var bestDx = 20.0;
    for (final kp in widget.keypoints) {
      final pos = _markerPos(size, kp.wavelengthNm);
      final dx = (pos.dx - local.dx).abs();
      final dy = (pos.dy - local.dy).abs();
      if (dy <= 30.0 && dx <= bestDx) {
        bestDx = dx;
        bestId = kp.id;
      }
    }
    return bestId;
  }

  bool _hitTestTrack(Size size, Offset local) {
    final rect = _trackRect(size);
    return local.dx >= rect.left - 8.0 &&
        local.dx <= rect.right + 8.0 &&
        local.dy >= rect.top - 10.0 &&
        local.dy <= rect.bottom + 14.0;
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = Size(constraints.maxWidth, constraints.maxHeight);
        return Listener(
          behavior: HitTestBehavior.translucent,
          onPointerDown: (e) {
            if (_draggingId != null && (e.buttons & kSecondaryMouseButton) != 0) {
              _cancelActiveDrag();
            }
          },
          onPointerMove: (e) {
            if (_draggingId != null && (e.buttons & kSecondaryMouseButton) != 0) {
              _cancelActiveDrag();
            }
          },
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            dragStartBehavior: DragStartBehavior.down,
            onTapUp: (details) {
              _pendingDragId = null;
              final hit = _hitTestMarker(size, details.localPosition);
              if (hit != null) {
                widget.onSelectPoint(hit);
                return;
              }
              if (_hitTestTrack(size, details.localPosition)) {
                widget.onTapAddWavelength(_posToWavelength(size, details.localPosition));
              }
            },
            onHorizontalDragDown: (details) {
              _pendingDragId = _hitTestMarker(size, details.localPosition);
            },
            onHorizontalDragStart: (details) {
              final hit = _pendingDragId ?? _hitTestMarker(size, details.localPosition);
              _pendingDragId = null;
              _movedDuringGesture = false;
              _dragCancelled = false;
              if (hit != null) {
                final kp = widget.keypoints.where((k) => k.id == hit).firstOrNull;
                _wavelengthBeforeDrag = kp?.wavelengthNm;
                setState(() => _draggingId = hit);
                _dragCancelGuard.arm(_cancelActiveDrag);
                widget.onSelectPoint(hit);
              } else {
                _wavelengthBeforeDrag = null;
                _draggingId = null;
              }
            },
            onHorizontalDragUpdate: (details) {
              if (_dragCancelled) return;
              final id = _draggingId;
              if (id == null) return;
              _movedDuringGesture = true;
              widget.onDragPointPreview(id, _posToWavelength(size, details.localPosition));
            },
            onHorizontalDragEnd: (details) {
              _dragCancelGuard.disarm();
              _pendingDragId = null;
              final id = _draggingId;
              if (!_dragCancelled && id != null && _movedDuringGesture) {
                final kp = widget.keypoints.where((k) => k.id == id).firstOrNull;
                if (kp != null) {
                  widget.onDragPointCommit(id, kp.wavelengthNm);
                }
              }
              setState(() {
                _draggingId = null;
                _wavelengthBeforeDrag = null;
                _movedDuringGesture = false;
                _dragCancelled = false;
              });
            },
            onHorizontalDragCancel: _cancelActiveDrag,
            child: CustomPaint(
              size: size,
              painter: _SpectralRibbonPainter(
                keypoints: widget.keypoints,
                selectedId: _draggingId ?? widget.selectedId,
                voronoi: widget.voronoi,
                outlineColor: theme.colorScheme.outlineVariant,
                textColor: theme.colorScheme.onSurface,
                mutedTextColor: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          ),
        );
      },
    );
  }
}

class _SpectralRibbonPainter extends CustomPainter {
  const _SpectralRibbonPainter({
    required this.keypoints,
    required this.selectedId,
    required this.voronoi,
    required this.outlineColor,
    required this.textColor,
    required this.mutedTextColor,
  });

  final List<SpectralKeypoint> keypoints;
  final String? selectedId;
  final Map<String, VoronoiSenseBand> voronoi;
  final Color outlineColor;
  final Color textColor;
  final Color mutedTextColor;

  @override
  void paint(Canvas canvas, Size size) {
    final trackRect = Rect.fromLTWH(
      _SpectralRibbonCanvasState._padH,
      _SpectralRibbonCanvasState._barTop,
      math.max(size.width - 2.0 * _SpectralRibbonCanvasState._padH, 1.0),
      _SpectralRibbonCanvasState._barH,
    );
    final barRRect = RRect.fromRectAndRadius(trackRect, const Radius.circular(6));

    // 1. Continuous linear 380..780 nm physical spectrum gradient (strictly no magenta)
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

    // 2. Exclusion notch bands rendered strictly in BLACK over the ribbon
    for (final kp in keypoints.where((k) => k.kind == SpectralPointKind.exclude)) {
      final hw = excludeHalfWidthNm(kp.tolerance);
      final leftNm = (kp.wavelengthNm - hw).clamp(380.0, 780.0);
      final rightNm = (kp.wavelengthNm + hw).clamp(380.0, 780.0);
      final x0 = trackRect.left + wavelengthToRibbonFraction(leftNm) * trackRect.width;
      final x1 = trackRect.left + wavelengthToRibbonFraction(rightNm) * trackRect.width;
      canvas.drawRect(
        Rect.fromLTRB(x0, trackRect.top, math.max(x1, x0 + 3.0), trackRect.bottom),
        Paint()..color = Colors.black.withValues(alpha: 0.92),
      );
    }
    canvas.restore();

    // Ribbon border polish
    canvas.drawRRect(
      barRRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.0
        ..color = outlineColor.withValues(alpha: 0.65),
    );

    // 3. Normalized Voronoi sense coverage bar right below the spectrum ribbon
    final vorTop = trackRect.bottom + 4.0;
    const vorH = 5.0;
    for (final band in voronoi.values) {
      final f0 = wavelengthToRibbonFraction(band.leftNm);
      final f1 = wavelengthToRibbonFraction(band.rightNm);
      final x0 = trackRect.left + f0 * trackRect.width + 0.75;
      final x1 = trackRect.left + f1 * trackRect.width - 0.75;
      if (x1 <= x0) continue;
      final col = wavelengthToColor(band.keypoint.wavelengthNm);
      final isSel = band.keypoint.id == selectedId;
      canvas.drawRRect(
        RRect.fromRectAndRadius(Rect.fromLTRB(x0, vorTop, x1, vorTop + vorH), const Radius.circular(2.5)),
        Paint()..color = col.withValues(alpha: isSel ? 0.98 : 0.72),
      );
    }

    // 4. Bottom physical wavelength ticks (nm)
    const tickNms = [400, 480, 560, 640, 740];
    final tickY = vorTop + vorH + 3.0;
    for (final nm in tickNms) {
      final tx = trackRect.left + wavelengthToRibbonFraction(nm.toDouble()) * trackRect.width;
      final tp = TextPainter(
        text: TextSpan(
          text: '$nm',
          style: TextStyle(
            color: mutedTextColor.withValues(alpha: 0.78),
            fontSize: 9.5,
            fontWeight: FontWeight.w500,
          ),
        ),
        textDirection: TextDirection.ltr,
      )..layout();
      tp.paint(canvas, Offset((tx - tp.width * 0.5).clamp(0.0, size.width - tp.width), tickY));
    }

    // 5. Active wavelength badge above ribbon
    SpectralKeypoint? active;
    for (final kp in keypoints) {
      if (kp.id == selectedId) {
        active = kp;
        break;
      }
    }
    active ??= keypoints.firstOrNull;
    if (active != null) {
      final ax = trackRect.left + wavelengthToRibbonFraction(active.wavelengthNm) * trackRect.width;
      final tp = TextPainter(
        text: TextSpan(
          text: '${active.wavelengthNm.round()} nm',
          style: TextStyle(
            color: textColor,
            fontSize: 10.5,
            fontWeight: FontWeight.w700,
          ),
        ),
        textDirection: TextDirection.ltr,
      )..layout();
      tp.paint(
        canvas,
        Offset(
          (ax - tp.width * 0.5).clamp(2.0, math.max(2.0, size.width - tp.width - 2.0)),
          math.max(0.0, trackRect.top - tp.height - 4.0),
        ),
      );
    }

    // 6. Draggable keypoint markers along ribbon center
    for (final kp in keypoints) {
      final x = trackRect.left + wavelengthToRibbonFraction(kp.wavelengthNm) * trackRect.width;
      final pos = Offset(x, trackRect.center.dy);
      final isSel = kp.id == selectedId;
      final isExcl = kp.kind == SpectralPointKind.exclude;
      final r = isSel ? 9.5 : 7.5;

      canvas.drawCircle(
        pos,
        r + 2.0,
        Paint()..color = isSel ? Colors.white : Colors.black54,
      );
      canvas.drawCircle(
        pos,
        r,
        Paint()..color = isExcl ? Colors.black : wavelengthToColor(kp.wavelengthNm),
      );
      if (isExcl) {
        canvas.drawCircle(
          pos,
          r,
          Paint()
            ..style = PaintingStyle.stroke
            ..strokeWidth = 1.5
            ..color = Colors.white,
        );
      }
    }
  }

  @override
  bool shouldRepaint(covariant _SpectralRibbonPainter oldDelegate) =>
      oldDelegate.keypoints != keypoints ||
      oldDelegate.selectedId != selectedId ||
      oldDelegate.voronoi != voronoi ||
      oldDelegate.textColor != textColor;
}

class _KeypointRowCard extends StatelessWidget {
  const _KeypointRowCard({
    super.key,
    required this.keypoint,
    required this.l10n,
    required this.isSelected,
    required this.canDelete,
    required this.canToggleKind,
    required this.onTapSelect,
    required this.onPreviewTolerance,
    required this.onCommitTolerance,
    required this.onToggleKind,
    required this.onDelete,
    this.reorderIndex,
    this.normalizedShare,
  });

  final SpectralKeypoint keypoint;
  final AppLocalizations l10n;
  final bool isSelected;
  final bool canDelete;
  final bool canToggleKind;
  final VoidCallback onTapSelect;
  final ValueChanged<double> onPreviewTolerance;
  final ValueChanged<double> onCommitTolerance;
  final VoidCallback onToggleKind;
  final VoidCallback onDelete;
  final int? reorderIndex;
  final double? normalizedShare;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final isExcl = keypoint.kind == SpectralPointKind.exclude;
    final dotColor = isExcl ? Colors.black : wavelengthToColor(keypoint.wavelengthNm);

    return GestureDetector(
      onTap: onTapSelect,
      child: Container(
        margin: const EdgeInsets.only(bottom: 6),
        padding: const EdgeInsets.fromLTRB(8, 6, 6, 6),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(10),
          color: isExcl
              ? scheme.surfaceContainerHighest.withValues(alpha: 0.72)
              : scheme.surfaceContainerHigh.withValues(alpha: 0.75),
          border: Border.all(
            color: isSelected
                ? (isExcl ? Colors.white70 : dotColor)
                : scheme.outlineVariant.withValues(alpha: 0.55),
            width: isSelected ? 1.4 : 0.9,
          ),
        ),
        child: Column(
          children: [
            Row(
              children: [
                if (reorderIndex != null) ...[
                  ReorderableDragStartListener(
                    index: reorderIndex!,
                    child: Padding(
                      padding: const EdgeInsets.only(right: 4),
                      child: Icon(
                        Icons.drag_indicator,
                        size: 16,
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ),
                ],
                Container(
                  width: 12,
                  height: 12,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: dotColor,
                    border: Border.all(
                      color: isExcl ? Colors.white : Colors.black26,
                      width: 1.0,
                    ),
                  ),
                ),
                const SizedBox(width: 6),
                Text(
                  '${keypoint.wavelengthNm.round()} nm',
                  style: theme.textTheme.labelMedium?.copyWith(fontWeight: FontWeight.w700),
                ),
                if (normalizedShare != null) ...[
                  const SizedBox(width: 6),
                  Text(
                    '${(normalizedShare! * 100).round()}%',
                    style: theme.textTheme.labelSmall?.copyWith(
                      color: scheme.onSurfaceVariant,
                      fontSize: 10.5,
                    ),
                  ),
                ],
                const Spacer(),
                InkWell(
                  onTap: canToggleKind ? onToggleKind : null,
                  borderRadius: BorderRadius.circular(6),
                  child: Container(
                    padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 3),
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(6),
                      color: isExcl
                          ? Colors.black
                          : scheme.primaryContainer.withValues(alpha: 0.65),
                      border: isExcl
                          ? Border.all(color: Colors.white38, width: 0.8)
                          : null,
                    ),
                    child: Text(
                      isExcl ? l10n.spectralPointExclude : l10n.spectralPointSense,
                      style: theme.textTheme.labelSmall?.copyWith(
                        fontSize: 10.5,
                        fontWeight: FontWeight.w700,
                        color: isExcl ? Colors.white : scheme.onPrimaryContainer,
                      ),
                    ),
                  ),
                ),
                if (canDelete) ...[
                  const SizedBox(width: 4),
                  IconButton(
                    icon: const Icon(Icons.close, size: 15),
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints.tightFor(width: 24, height: 24),
                    onPressed: onDelete,
                  ),
                ],
              ],
            ),
            const SizedBox(height: 2),
            TactileRulerSlider(
              label: l10n.spectralPointTolerance,
              value: keypoint.tolerance,
              min: 0.05,
              max: 3.0,
              defaultValue: 1.0,
              precision: 2,
              onChanged: onPreviewTolerance,
              onChangeEnd: onCommitTolerance,
            ),
          ],
        ),
      ),
    );
  }
}

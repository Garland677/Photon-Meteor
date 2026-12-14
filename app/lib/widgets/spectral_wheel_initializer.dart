import 'dart:math' as math;
import 'dart:ui' show FontFeature;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/curve_math.dart';
import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../models/style_stack.dart';
import 'curve_preview_button.dart';
import 'style_stack_panel.dart';
import 'desktop_drag_cancel_guard.dart';
import 'section_reset_button.dart';
import 'glow_assets.dart';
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
    this.imagingResetToken = 0,
    this.isPortrait = false,
    this.twoColumnStyle = false,
    this.baseProxy,
    this.activeStyleEyedropperCardId,
    this.onStartStyleEyedropper,
    this.onLongPressStyleEyeStart,
    this.onLongPressStyleEyeEnd,
    this.inputLumaCurve,
    this.onOpenEnergyCurve,
    this.onOpenSensitivityCurve,
    this.onOpenStyleTextureCurve,
  });

  final SpectralInitConfig config;
  final ValueChanged<SpectralInitConfig> onPreviewConfigChanged;
  final ValueChanged<SpectralInitConfig> onCommitConfigChanged;
  final VoidCallback onGenerateLightplate;
  final VoidCallback onResetImaging;
  final int resetToken;
  final int imagingResetToken;
  final bool isPortrait;
  final bool twoColumnStyle;
  final StyleBaseProxy? baseProxy;
  final String? activeStyleEyedropperCardId;
  final void Function(String cardId, {required bool pickLuma})? onStartStyleEyedropper;
  final void Function(int cardIndex, StyleCardItem card, String displayName)?
      onLongPressStyleEyeStart;
  final VoidCallback? onLongPressStyleEyeEnd;
  final Curve1D? inputLumaCurve;
  final VoidCallback? onOpenEnergyCurve;
  final void Function(SpectralKeypoint keypoint, VoronoiSenseBand band)? onOpenSensitivityCurve;
  final ValueChanged<StyleCardItem>? onOpenStyleTextureCurve;

  @override
  State<SpectralWheelInitializer> createState() => _SpectralWheelInitializerState();
}

class _SpectralWheelInitializerState extends State<SpectralWheelInitializer> {
  String? _selectedId;
  int _subTab = 0; // 0 = Sensory (感光), 1 = Style (风格)
  final SecondaryClickDragCancelGuard _reorderCancelGuard = SecondaryClickDragCancelGuard();
  bool _reorderCancelled = false;

  @override
  void didUpdateWidget(covariant SpectralWheelInitializer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.imagingResetToken != oldWidget.imagingResetToken && _subTab != 0) {
      setState(() => _subTab = 0);
    }
  }

  Future<void> _handleAssemblePressed() async {
    final l10n = AppLocalizations.of(context)!;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        key: const ValueKey('spectral_assemble_confirm_dialog'),
        title: Text(l10n.assembleLightplateTitle),
        content: Text(l10n.assembleLightplatePrompt),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(l10n.finishCancel),
          ),
          FilledButton(
            key: const ValueKey('spectral_assemble_confirm_btn'),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: Text(l10n.assembleLightplateTitle),
          ),
        ],
      ),
    );
    if (confirmed == true && mounted) {
      widget.onGenerateLightplate();
    }
  }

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
    bool? scatterAbove,
    required bool commit,
  }) {
    final nextPts = widget.config.keypoints.map((kp) {
      if (kp.id != id) return kp;
      return kp.copyWith(
        wavelengthNm: wavelengthNm,
        tolerance: tolerance,
        kind: kind,
        scatterAbove: scatterAbove,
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
    final zh = Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');
    final sensoryLabel = zh ? '感光' : 'Sensory';
    final styleLabel = zh ? '风格' : 'Style';

    // Top row: Energy Curve (left) + Soft-Focus Scattering slider (center) + Reset (right)
    final topHeader = Padding(
      padding: const EdgeInsets.fromLTRB(10, 6, 10, 6),
      child: Row(
        children: [
          EnergyCurveIconButton(
            key: const ValueKey<String>('energy_curve_icon_btn'),
            curve: widget.inputLumaCurve ?? Curve1D.linearExposureIdentity(),
            tooltip: l10n.lumaCurve,
            onPressed: widget.onOpenEnergyCurve,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Row(
              children: [
                Text(
                  l10n.scattering,
                  style: theme.textTheme.labelSmall?.copyWith(
                    fontSize: 11,
                    color: scheme.onSurfaceVariant,
                  ),
                ),
                const SizedBox(width: 4),
                Expanded(
                  child: TactileRulerSlider(
                    key: const ValueKey<String>('spectral_scattering_slider'),
                    label: l10n.scattering,
                    value: widget.config.scattering,
                    min: 0.0,
                    max: 1.0,
                    defaultValue: 0.0,
                    precision: 2,
                    showHeader: false,
                    horizontalPadding: 6.0,
                    onChanged: (v) => widget.onPreviewConfigChanged(
                      widget.config.copyWith(scattering: v),
                    ),
                    onChangeEnd: (v) => widget.onCommitConfigChanged(
                      widget.config.copyWith(scattering: v),
                    ),
                  ),
                ),
                SizedBox(
                  width: 30,
                  child: Text(
                    widget.config.scattering.toStringAsFixed(2),
                    textAlign: TextAlign.right,
                    style: theme.textTheme.labelSmall?.copyWith(
                      fontSize: 10.5,
                      fontWeight: FontWeight.w600,
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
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
    );

    // Sensory sub-page: compressed fixed top ribbon + scrollable list (Sense ABOVE, Exclude BELOW)
    final sensoryPage = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(10, 0, 10, 4),
          child: SizedBox(
            height: 64,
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
        ),
        Expanded(
          child: ListView(
            padding: const EdgeInsets.fromLTRB(10, 2, 10, 14),
            children: [
              // Sense keypoints section FIRST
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
                        final band = voronoi[kp.id];
                        final share = band?.normalizedShare;
                        return _KeypointRowCard(
                          key: ValueKey('kp_sense_${kp.id}'),
                          keypoint: kp,
                          l10n: l10n,
                          isSelected: _selectedPoint?.id == kp.id,
                          canDelete: canDemoteOrDelete,
                          canToggleKind: canDemoteOrDelete,
                          reorderIndex: idx,
                          stackPosition: idx + 1,
                          normalizedShare: share,
                          voronoiBand: band,
                          onOpenSensitivityCurve: (band != null && widget.onOpenSensitivityCurve != null)
                              ? () => widget.onOpenSensitivityCurve!(kp, band)
                              : null,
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
                          onToggleScatterAbove: () => _updatePoint(
                            kp.id,
                            scatterAbove: !kp.scatterAbove,
                            commit: true,
                          ),
                          onDelete: () => _deletePoint(kp),
                        );
                      },
                    ),
                  ],
                ),
              ),
              // Exclusion keypoints section BELOW sense keypoints
              if (excludes.isNotEmpty) ...[
                const SizedBox(height: 8),
                Padding(
                  padding: const EdgeInsets.only(left: 2, bottom: 4),
                  child: Text(
                    l10n.spectralExcludeSectionTitle,
                    style: theme.textTheme.labelSmall?.copyWith(
                      fontWeight: FontWeight.w700,
                      color: scheme.onSurfaceVariant,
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
              ],
            ],
          ),
        ),
      ],
    );

    // Style sub-page: immutable base layers from Sensory config (with empty styleCards)
    final baseLayers = synthesizeLayersFromConfig(
      widget.config.copyWith(styleCards: const []),
      collapsed: true,
    );
    final stylePage = StyleStackPanel(
      config: widget.config,
      baseLayers: baseLayers,
      baseProxy: widget.baseProxy ?? StyleBaseProxy.syntheticFallback(),
      onPreviewConfigChanged: widget.onPreviewConfigChanged,
      onCommitConfigChanged: widget.onCommitConfigChanged,
      isPortrait: widget.isPortrait,
      twoColumn: widget.twoColumnStyle,
      activeEyedropperCardId: widget.activeStyleEyedropperCardId,
      onStartStyleEyedropper: widget.onStartStyleEyedropper,
      onLongPressStyleEyeStart: widget.onLongPressStyleEyeStart,
      onLongPressStyleEyeEnd: widget.onLongPressStyleEyeEnd,
      onOpenTextureControlCurve: widget.onOpenStyleTextureCurve,
    );

    // Unified sub-tab switcher styled identically to top 还原/成像/投影 bar
    Widget buildUnifiedTabButton({
      required Key key,
      required String label,
      required bool selected,
      required VoidCallback onTap,
      required bool vertical,
    }) {
      return InkWell(
        key: key,
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: Container(
          padding: vertical
              ? const EdgeInsets.symmetric(horizontal: 4, vertical: 10)
              : const EdgeInsets.symmetric(vertical: 6),
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: selected
                ? theme.colorScheme.primary.withValues(alpha: 0.16)
                : Colors.transparent,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(
              color: selected ? theme.colorScheme.primary : Colors.transparent,
            ),
          ),
          child: vertical
              ? (RegExp(r'[\u4e00-\u9fff]').hasMatch(label.trim())
                  ? FittedBox(
                      fit: BoxFit.scaleDown,
                      child: Text(
                        label.trim().replaceAll(RegExp(r'\s+'), '').split('').join('\n'),
                        textAlign: TextAlign.center,
                        style: theme.textTheme.bodyMedium?.copyWith(
                          fontSize: 12.0,
                          height: 1.08,
                          fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                        ),
                      ),
                    )
                  : RotatedBox(
                      quarterTurns: 1,
                      child: FittedBox(
                        fit: BoxFit.scaleDown,
                        child: Text(
                          label.trim(),
                          maxLines: 1,
                          softWrap: false,
                          textAlign: TextAlign.center,
                          style: theme.textTheme.bodyMedium?.copyWith(
                            fontSize: 12.0,
                            fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                          ),
                        ),
                      ),
                    ))
              : Text(
                  label,
                  style: theme.textTheme.bodyMedium?.copyWith(
                    fontSize: 12.5,
                    fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                  ),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
        ),
      );
    }

    final subContent = _subTab == 0 ? sensoryPage : stylePage;

    final assembleButton = IconButton(
      key: const ValueKey('spectral_generate_btn'),
      icon: const Icon(Icons.crop_square_rounded, size: 20),
      tooltip: l10n.assembleLightplateTitle,
      visualDensity: VisualDensity.compact,
      padding: EdgeInsets.zero,
      constraints: const BoxConstraints(minWidth: 34, minHeight: 34),
      onPressed: _handleAssemblePressed,
    );

    if (widget.isPortrait) {
      return Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            width: 48,
            padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 6),
            child: Column(
              children: [
                Expanded(
                  child: buildUnifiedTabButton(
                    key: const ValueKey<String>('spectral_subtab_sensory'),
                    label: sensoryLabel,
                    selected: _subTab == 0,
                    onTap: () => setState(() => _subTab = 0),
                    vertical: true,
                  ),
                ),
                const SizedBox(height: 6),
                Expanded(
                  child: buildUnifiedTabButton(
                    key: const ValueKey<String>('spectral_subtab_style'),
                    label: styleLabel,
                    selected: _subTab == 1,
                    onTap: () => setState(() => _subTab = 1),
                    vertical: true,
                  ),
                ),
                const SizedBox(height: 6),
                Center(child: assembleButton),
              ],
            ),
          ),
          VerticalDivider(width: 1, color: theme.dividerColor.withValues(alpha: 0.7)),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                topHeader,
                Expanded(child: subContent),
              ],
            ),
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        topHeader,
        Expanded(child: subContent),
        Container(
          decoration: BoxDecoration(
            border: Border(
              top: BorderSide(color: theme.dividerColor.withValues(alpha: 0.7)),
            ),
          ),
          padding: const EdgeInsets.fromLTRB(10, 6, 10, 6),
          child: Row(
            children: [
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 2),
                  child: buildUnifiedTabButton(
                    key: const ValueKey<String>('spectral_subtab_sensory'),
                    label: sensoryLabel,
                    selected: _subTab == 0,
                    onTap: () => setState(() => _subTab = 0),
                    vertical: false,
                  ),
                ),
              ),
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 2),
                  child: buildUnifiedTabButton(
                    key: const ValueKey<String>('spectral_subtab_style'),
                    label: styleLabel,
                    selected: _subTab == 1,
                    onTap: () => setState(() => _subTab = 1),
                    vertical: false,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              assembleButton,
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
  static const double _barTop = 16.0;
  static const double _barH = 22.0;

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

  double _distanceOutsideTrack(Size size, Offset local) {
    final rect = _trackRect(size);
    final dx = local.dx < rect.left ? rect.left - local.dx : (local.dx > rect.right ? local.dx - rect.right : 0.0);
    final dy = local.dy < rect.top ? rect.top - local.dy : (local.dy > rect.bottom ? local.dy - rect.bottom : 0.0);
    return math.sqrt(dx * dx + dy * dy);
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
            if (_draggingId != null && !_dragCancelled) {
              if ((e.buttons & kSecondaryMouseButton) != 0 ||
                  _distanceOutsideTrack(size, e.localPosition) > 110.0) {
                _cancelActiveDrag();
              }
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
              if (_distanceOutsideTrack(size, details.localPosition) > 110.0) {
                _cancelActiveDrag();
                return;
              }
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

    // 3. Independent symmetric sense coverage bars right below the spectrum ribbon
    //    (bands may overlap freely; selected band renders on top with crisp highlight)
    final vorTop = trackRect.bottom + 4.0;
    const vorH = 5.0;
    final excludes = keypoints.where((k) => k.kind == SpectralPointKind.exclude).toList();
    final orderedBands = voronoi.values.toList()
      ..sort((a, b) {
        final aSel = a.keypoint.id == selectedId ? 1 : 0;
        final bSel = b.keypoint.id == selectedId ? 1 : 0;
        return aSel.compareTo(bSel);
      });
    for (final band in orderedBands) {
      final col = wavelengthToColor(band.keypoint.wavelengthNm);
      final isSel = band.keypoint.id == selectedId;
      final paint = Paint()..color = col.withValues(alpha: isSel ? 0.94 : 0.48);
      final sources = computeBandSourcesWithExcludes(band, excludes);
      for (final src in sources) {
        final segL = (src.wavelengthNm - src.effectiveLeftHalfNm).clamp(380.0, 780.0);
        final segR = (src.wavelengthNm + src.effectiveRightHalfNm).clamp(380.0, 780.0);
        final f0 = wavelengthToRibbonFraction(segL);
        final f1 = wavelengthToRibbonFraction(segR);
        final x0 = trackRect.left + f0 * trackRect.width + 0.75;
        final x1 = trackRect.left + f1 * trackRect.width - 0.75;
        if (x1 <= x0) continue;
        final rrect = RRect.fromRectAndRadius(
          Rect.fromLTRB(x0, vorTop, x1, vorTop + vorH),
          const Radius.circular(2.5),
        );
        canvas.drawRRect(rrect, paint);
        if (isSel) {
          canvas.drawRRect(
            rrect,
            Paint()
              ..style = PaintingStyle.stroke
              ..strokeWidth = 0.85
              ..color = Colors.white.withValues(alpha: 0.75),
          );
        }
      }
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

    // 5. Persistent wavelength labels above ribbon for EVERY keypoint (with overlap avoidance)
    final sortedLabels = List<SpectralKeypoint>.from(keypoints)
      ..sort((a, b) => a.wavelengthNm.compareTo(b.wavelengthNm));
    var lastLabelRight = -1e9;
    for (final kp in sortedLabels) {
      final ax = trackRect.left + wavelengthToRibbonFraction(kp.wavelengthNm) * trackRect.width;
      final isSel = kp.id == selectedId;
      final tp = TextPainter(
        text: TextSpan(
          text: '${kp.wavelengthNm.round()}',
          style: TextStyle(
            color: isSel ? textColor : mutedTextColor,
            fontSize: isSel ? 10.0 : 9.0,
            fontWeight: isSel ? FontWeight.w800 : FontWeight.w600,
          ),
        ),
        textDirection: TextDirection.ltr,
      )..layout();
      var lx = (ax - tp.width * 0.5).clamp(1.0, math.max(1.0, size.width - tp.width - 1.0)).toDouble();
      if (lx < lastLabelRight + 3.0) {
        lx = math.min(lastLabelRight + 3.0, math.max(1.0, size.width - tp.width - 1.0));
      }
      lastLabelRight = lx + tp.width;
      tp.paint(canvas, Offset(lx, math.max(0.0, trackRect.top - tp.height - 2.0)));
    }

    // 6. Draggable keypoint markers along ribbon center with stack position numbers (1..N)
    final senseOrderMap = <String, int>{};
    var sOrd = 1;
    for (final kp in keypoints) {
      if (kp.kind == SpectralPointKind.sense) {
        senseOrderMap[kp.id] = sOrd++;
      }
    }
    for (final kp in keypoints) {
      final x = trackRect.left + wavelengthToRibbonFraction(kp.wavelengthNm) * trackRect.width;
      final pos = Offset(x, trackRect.center.dy);
      final isSel = kp.id == selectedId;
      final isExcl = kp.kind == SpectralPointKind.exclude;
      final r = isSel ? 9.0 : 7.8;

      canvas.drawCircle(
        pos,
        r + 1.8,
        Paint()..color = isSel ? Colors.white : Colors.black54,
      );
      final fillColor = isExcl ? Colors.black : wavelengthToColor(kp.wavelengthNm);
      canvas.drawCircle(pos, r, Paint()..color = fillColor);
      if (isExcl) {
        canvas.drawCircle(
          pos,
          r,
          Paint()
            ..style = PaintingStyle.stroke
            ..strokeWidth = 1.5
            ..color = Colors.white,
        );
      } else {
        final numIdx = senseOrderMap[kp.id];
        if (numIdx != null) {
          final luma = 0.299 * fillColor.r + 0.587 * fillColor.g + 0.114 * fillColor.b;
          final numTp = TextPainter(
            text: TextSpan(
              text: '$numIdx',
              style: TextStyle(
                color: luma > 0.55 ? Colors.black : Colors.white,
                fontSize: 9.5,
                fontWeight: FontWeight.w900,
              ),
            ),
            textDirection: TextDirection.ltr,
          )..layout();
          numTp.paint(
            canvas,
            Offset(pos.dx - numTp.width * 0.5, pos.dy - numTp.height * 0.5),
          );
        }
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
    this.onToggleScatterAbove,
    required this.onDelete,
    this.reorderIndex,
    this.stackPosition,
    this.normalizedShare,
    this.voronoiBand,
    this.onOpenSensitivityCurve,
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
  final VoidCallback? onToggleScatterAbove;
  final VoidCallback onDelete;
  final int? reorderIndex;
  final int? stackPosition;
  final double? normalizedShare;
  final VoronoiSenseBand? voronoiBand;
  final VoidCallback? onOpenSensitivityCurve;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final isDark = theme.brightness == Brightness.dark;
    final isExcl = keypoint.kind == SpectralPointKind.exclude;
    final dotColor = isExcl ? Colors.black : wavelengthToColor(keypoint.wavelengthNm);
    // Match LayerReorderList glowing border style — always visible whether selected or not
    final borderColor = isExcl
        ? (isDark ? Colors.white54 : Colors.black45)
        : dotColor.withValues(alpha: isSelected ? 0.96 : 0.78);

    return GestureDetector(
      onTap: onTapSelect,
      child: Container(
        margin: const EdgeInsets.only(bottom: 6),
        padding: const EdgeInsets.fromLTRB(8, 5, 4, 5),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(10),
          color: isExcl
              ? scheme.surfaceContainerHighest.withValues(alpha: 0.72)
              : (isDark ? const Color(0xFF0A0A0A) : const Color(0xFFFAFAFA)),
          border: Border.all(
            color: borderColor,
            width: isSelected ? 1.5 : 1.15,
          ),
        ),
        child: Column(
          children: [
            Row(
              children: [
                SizedBox(
                  width: 18,
                  height: 18,
                  child: Stack(
                    alignment: Alignment.center,
                    clipBehavior: Clip.none,
                    children: [
                      if (!isExcl)
                        Positioned(
                          left: -6,
                          top: -6,
                          right: -6,
                          bottom: -6,
                          child: GlowRadialAsset(
                            size: 30,
                            color: dotColor.withValues(
                              alpha: isSelected
                                  ? (isDark ? 0.52 : 0.40)
                                  : (isDark ? 0.34 : 0.24),
                            ),
                          ),
                        ),
                      Container(
                        width: 16,
                        height: 16,
                        alignment: Alignment.center,
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: dotColor,
                          border: Border.all(
                            color: isExcl ? Colors.white : Colors.black26,
                            width: 1.0,
                          ),
                        ),
                        child: (!isExcl && stackPosition != null)
                            ? Text(
                                '$stackPosition',
                                style: TextStyle(
                                  fontSize: 9.5,
                                  fontWeight: FontWeight.w900,
                                  color: (0.299 * dotColor.r + 0.587 * dotColor.g + 0.114 * dotColor.b) > 0.55
                                      ? Colors.black
                                      : Colors.white,
                                ),
                              )
                            : null,
                      ),
                    ],
                  ),
                ),
                const SizedBox(width: 5),
                Text(
                  '${keypoint.wavelengthNm.round()} nm',
                  style: theme.textTheme.labelMedium?.copyWith(fontWeight: FontWeight.w700),
                ),
                if (normalizedShare != null) ...[
                  const SizedBox(width: 4),
                  Text(
                    '${(normalizedShare! * 100).round()}%',
                    style: theme.textTheme.labelSmall?.copyWith(
                      color: scheme.onSurfaceVariant,
                      fontSize: 10.5,
                    ),
                  ),
                ],
                const SizedBox(width: 4),
                Expanded(
                  child: Align(
                    alignment: Alignment.centerRight,
                    child: FittedBox(
                      fit: BoxFit.scaleDown,
                      alignment: Alignment.centerRight,
                      child: Builder(
                        builder: (context) {
                          final zh = Localizations.localeOf(context)
                              .languageCode
                              .toLowerCase()
                              .startsWith('zh');
                          final scatterLabel = zh ? '散射' : 'Scatter';
                          final senseLabel = zh ? '感色' : 'Sense';
                          return Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Opacity(
                                opacity: isExcl ? 0.35 : 1.0,
                                child: IgnorePointer(
                                  ignoring: isExcl || onToggleScatterAbove == null,
                                  child: FluorescentBranchTogglePill(
                                    toggleKey: ValueKey<String>('kp_scatter_toggle_${keypoint.id}'),
                                    label: scatterLabel,
                                    enabled: !isExcl && keypoint.scatterAbove,
                                    onTap: onToggleScatterAbove ?? () {},
                                    compact: true,
                                  ),
                                ),
                              ),
                              const SizedBox(width: 4),
                              IgnorePointer(
                                ignoring: !canToggleKind,
                                child: FluorescentBranchTogglePill(
                                  toggleKey: ValueKey<String>('kp_sense_toggle_${keypoint.id}'),
                                  label: senseLabel,
                                  enabled: !isExcl,
                                  onTap: onToggleKind,
                                  compact: true,
                                ),
                              ),
                            ],
                          );
                        },
                      ),
                    ),
                  ),
                ),
                if (canDelete) ...[
                  const SizedBox(width: 2),
                  IconButton(
                    icon: const Icon(Icons.close, size: 15),
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints.tightFor(width: 24, height: 24),
                    style: IconButton.styleFrom(
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      minimumSize: const Size(24, 24),
                      padding: EdgeInsets.zero,
                    ),
                    onPressed: onDelete,
                  ),
                ],
                // Drag handle moved to RIGHT matching LayerReorderList appearance & feel
                if (reorderIndex != null)
                  ReorderableDragStartListener(
                    index: reorderIndex!,
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
                      child: Icon(
                        Icons.drag_handle,
                        size: 19,
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ),
              ],
            ),
            const SizedBox(height: 2),
            // Compact slider with sensitivity curve button (left) + tolerance label & slider
            Row(
              children: [
                if (!isExcl) ...[
                  Builder(
                    builder: (_) {
                      final leftH = voronoiBand != null
                          ? math.max(keypoint.wavelengthNm - voronoiBand!.leftNm, 5.0).toDouble()
                          : 45.0;
                      final rightH = voronoiBand != null
                          ? math.max(voronoiBand!.rightNm - keypoint.wavelengthNm, 5.0).toDouble()
                          : 45.0;
                      final avgColor = averageWavelengthColorForCoverage(
                        centerNm: keypoint.wavelengthNm,
                        leftHalfNm: leftH,
                        rightHalfNm: rightH,
                        softness: 0.30,
                      );
                      return SensitivityCurveIconButton(
                        key: ValueKey('kp_sens_curve_${keypoint.id}'),
                        curve: keypoint.effectiveSensitivityCurve,
                        curveColor: avgColor,
                        tooltip: l10n.sensitivityCurve,
                        size: 28.0,
                        onPressed: onOpenSensitivityCurve,
                      );
                    },
                  ),
                  const SizedBox(width: 6),
                ],
                Text(
                  l10n.spectralPointTolerance,
                  style: theme.textTheme.labelSmall?.copyWith(
                    fontSize: 10.5,
                    color: scheme.onSurfaceVariant,
                  ),
                ),
                const SizedBox(width: 4),
                Expanded(
                  child: TactileRulerSlider(
                    label: l10n.spectralPointTolerance,
                    value: keypoint.tolerance,
                    min: 0.05,
                    max: 3.0,
                    defaultValue: 1.0,
                    precision: 2,
                    showHeader: false,
                    horizontalPadding: 4.0,
                    onChanged: onPreviewTolerance,
                    onChangeEnd: onCommitTolerance,
                  ),
                ),
                const SizedBox(width: 4),
                SizedBox(
                  width: 32,
                  child: Text(
                    keypoint.tolerance.toStringAsFixed(2),
                    textAlign: TextAlign.right,
                    style: theme.textTheme.labelSmall?.copyWith(
                      fontSize: 10.5,
                      fontWeight: FontWeight.w600,
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

import 'dart:math' as math;

import 'package:flutter/material.dart';

import '../models/curve_math.dart';
import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../models/style_stack.dart';
import 'app_long_press.dart';
import 'layer_reorder_list.dart';
import 'curve_preview_button.dart';
import 'tactile_ruler_slider.dart';

/// Unified Style sub-tab panel under the Spectral Initializer.
/// - Single unified Style card (`风格0`, `风格1`, ... / `Style 0`, `Style 1`, ...)
/// - Header matches Filter Layer header appearance identically (while keeping colored glowing border)
/// - Long-pressing the eye icon previews the image up to & including that Style card
/// - Inside each card: 2 boxed groups `[波长选择, 纯化强度, 显色控制, 褪色控制]` and
///   `[吸管工具, 明度选择, 色彩增强, 色彩扭曲]`, displayed side-by-side on wide portrait screens.
class StyleStackPanel extends StatefulWidget {
  const StyleStackPanel({
    super.key,
    required this.config,
    required this.baseLayers,
    required this.baseProxy,
    required this.onPreviewConfigChanged,
    required this.onCommitConfigChanged,
    this.isPortrait = false,
    this.twoColumn = false,
    this.activeEyedropperCardId,
    this.onStartStyleEyedropper,
    this.onLongPressStyleEyeStart,
    this.onLongPressStyleEyeEnd,
    this.onOpenTextureControlCurve,
  });

  final SpectralInitConfig config;
  final List<LayerItem> baseLayers;
  final StyleBaseProxy baseProxy;
  final ValueChanged<SpectralInitConfig> onPreviewConfigChanged;
  final ValueChanged<SpectralInitConfig> onCommitConfigChanged;
  final bool isPortrait;
  final bool twoColumn;
  final String? activeEyedropperCardId;
  final void Function(String cardId, {required bool pickLuma})? onStartStyleEyedropper;
  final void Function(int cardIndex, StyleCardItem card, String displayName)?
      onLongPressStyleEyeStart;
  final VoidCallback? onLongPressStyleEyeEnd;
  final ValueChanged<StyleCardItem>? onOpenTextureControlCurve;

  @override
  State<StyleStackPanel> createState() => _StyleStackPanelState();
}

class _StyleStackPanelState extends State<StyleStackPanel> {
  final ScrollController _scrollCtrl = ScrollController();
  String? _expandedCardId;
  String? _cachedUpstreamKey;
  List<LayerItem>? _cachedUpstreamLayers;

  List<LayerItem> _resolveExpandedUpstream(List<StyleCardItem> cards, int expandedIdx) {
    final sb = StringBuffer()
      ..write(identityHashCode(widget.baseLayers))
      ..write(':')
      ..write(widget.baseLayers.length)
      ..write('|')
      ..write(identityHashCode(widget.baseProxy))
      ..write('|');
    for (var i = 0; i < expandedIdx; i++) {
      final c = cards[i];
      sb
        ..write(c.id)
        ..write(':')
        ..write(c.enabled ? '1' : '0')
        ..write(':')
        ..write(c.wavelengthNm.toStringAsFixed(2))
        ..write(',')
        ..write(c.wavelengthTolLeft.toStringAsFixed(2))
        ..write(',')
        ..write(c.wavelengthTolRight.toStringAsFixed(2))
        ..write(',')
        ..write(c.wavelengthSoftness.toStringAsFixed(3))
        ..write(',')
        ..write(c.lumaEv.toStringAsFixed(3))
        ..write(',')
        ..write(c.lumaRangeLeft.toStringAsFixed(3))
        ..write(',')
        ..write(c.lumaRangeRight.toStringAsFixed(3))
        ..write(',')
        ..write(c.lumaSoftness.toStringAsFixed(3))
        ..write(',')
        ..write(c.purifyStrength.toStringAsFixed(3))
        ..write(',')
        ..write(c.vividness.toStringAsFixed(3))
        ..write(',')
        ..write(c.vividnessColorBias.toStringAsFixed(3))
        ..write(',')
        ..write(c.fade.toStringAsFixed(3))
        ..write(',')
        ..write(c.fadeColorBias.toStringAsFixed(3))
        ..write(',')
        ..write(c.enhance.toStringAsFixed(3))
        ..write(',')
        ..write(c.hueShift.toStringAsFixed(3))
        ..write(';');
    }
    final key = sb.toString();
    if (_cachedUpstreamKey == key && _cachedUpstreamLayers != null) {
      return _cachedUpstreamLayers!;
    }
    final computed = applyStyleStackToLayers(
      widget.baseLayers,
      cards.sublist(0, expandedIdx),
      proxy: widget.baseProxy,
    );
    _cachedUpstreamKey = key;
    _cachedUpstreamLayers = computed;
    return computed;
  }

  @override
  void initState() {
    super.initState();
    for (final c in widget.config.styleCards) {
      if (!c.collapsed) {
        _expandedCardId = c.id;
        break;
      }
    }
  }

  @override
  void didUpdateWidget(covariant StyleStackPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (_expandedCardId != null &&
        !widget.config.styleCards.any((c) => c.id == _expandedCardId)) {
      _expandedCardId = null;
    }
  }

  @override
  void dispose() {
    _scrollCtrl.dispose();
    super.dispose();
  }

  bool _isZh(BuildContext context) =>
      Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');

  String _cardTitle(bool zh, StyleCardItem card) =>
      zh ? '风格${card.orderIndex}' : 'Style ${card.orderIndex}';

  Color _cardAccent(StyleCardItem card) => wavelengthToColor(card.wavelengthNm);

  int _nextOrderIndex() {
    var maxIdx = -1;
    for (final c in widget.config.styleCards) {
      if (c.orderIndex > maxIdx) maxIdx = c.orderIndex;
    }
    return maxIdx + 1;
  }

  void _addStyleCard() {
    final orderIdx = _nextOrderIndex();
    final id = 'style_${orderIdx}_${DateTime.now().microsecondsSinceEpoch}';
    final bounds = widget.baseProxy.lumaBoundsEv;
    final defaultEv = 0.8.clamp(bounds.minEv, bounds.maxEv);
    final defaultHalfLuma = math.min(
      0.8,
      math.max(0.15, math.min(defaultEv - bounds.minEv, bounds.maxEv - defaultEv)),
    );
    final next = widget.config.styleCards
        .map((c) => c.copyWith(collapsed: true))
        .toList()
      ..add(
        StyleCardItem(
          id: id,
          orderIndex: orderIdx,
          collapsed: false,
          lumaEv: defaultEv,
          lumaRangeLeft: defaultHalfLuma,
          lumaRangeRight: defaultHalfLuma,
        ),
      );
    setState(() => _expandedCardId = id);
    widget.onCommitConfigChanged(widget.config.copyWith(styleCards: next));
  }

  void _duplicateCard(int idx) {
    final src = widget.config.styleCards[idx];
    final orderIdx = _nextOrderIndex();
    final id = 'style_${orderIdx}_${DateTime.now().microsecondsSinceEpoch}';
    final copy = src.copyWith(
      id: id,
      orderIndex: orderIdx,
      collapsed: false,
    );
    final next = widget.config.styleCards
        .map((c) => c.copyWith(collapsed: true))
        .toList()
      ..insert(idx + 1, copy);
    setState(() => _expandedCardId = id);
    widget.onCommitConfigChanged(widget.config.copyWith(styleCards: next));
  }

  void _toggleExpand(String cardId) {
    setState(() {
      _expandedCardId = _expandedCardId == cardId ? null : cardId;
    });
  }

  void _updateCard(int idx, StyleCardItem updated, {required bool commit}) {
    final next = List<StyleCardItem>.from(widget.config.styleCards);
    next[idx] = updated;
    final nextCfg = widget.config.copyWith(styleCards: next);
    if (commit) {
      widget.onCommitConfigChanged(nextCfg);
    } else {
      widget.onPreviewConfigChanged(nextCfg);
    }
  }

  void _removeCard(int idx) {
    final removedId = widget.config.styleCards[idx].id;
    final next = List<StyleCardItem>.from(widget.config.styleCards)..removeAt(idx);
    if (_expandedCardId == removedId) {
      setState(() => _expandedCardId = null);
    }
    widget.onCommitConfigChanged(widget.config.copyWith(styleCards: next));
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final zh = _isZh(context);
    final cards = widget.config.styleCards;
    final lumaBounds = widget.baseProxy.lumaBoundsEv;

    // Compute upstream layers ONLY up to the currently expanded card (O(k) instead of O(N^2)),
    // cached across slider drags inside the expanded card.
    final expandedIdx = _expandedCardId == null
        ? -1
        : cards.indexWhere((c) => c.id == _expandedCardId);
    final List<LayerItem> expandedUpstream = expandedIdx <= 0
        ? widget.baseLayers
        : _resolveExpandedUpstream(cards, expandedIdx);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Expanded(
          child: LayerReorderList<StyleCardItem>(
            key: const PageStorageKey<String>('style_cards_reorder_list'),
            items: cards,
            scrollController: _scrollCtrl,
            itemId: (c) => c.id,
            expandedItemId: _expandedCardId,
            padding: const EdgeInsets.fromLTRB(10, 6, 10, 8),
            isDashedBorderBuilder: (_) => false,
            glowEnabledBuilder: (c) => c.enabled,
            borderColorBuilder: (c) {
              final accent = _cardAccent(c);
              return c.enabled ? accent : accent.withValues(alpha: 0.36);
            },
            headerBuilder: (headerCtx, card, idx, dragHandle) => _buildCardHeader(
              headerCtx,
              card,
              idx,
              zh,
              dragHandle: dragHandle,
            ),
            bodyBuilder: (bodyCtx, card, idx) {
              if (_expandedCardId != card.id) return null;
              final upstream = expandedUpstream;
              return Padding(
                padding: const EdgeInsets.fromLTRB(8, 6, 8, 8),
                child: _buildUnifiedCardBody(
                  bodyCtx,
                  zh,
                  idx,
                  card,
                  upstream,
                  lumaBounds,
                ),
              );
            },
            overlayHeaderBuilder: (headerCtx, card) => _buildCardHeader(
              headerCtx,
              card,
              cards.indexWhere((c) => c.id == card.id).clamp(0, math.max(cards.length - 1, 0)),
              zh,
              dragHandle: const Padding(
                padding: EdgeInsets.all(6),
                child: Icon(Icons.drag_handle, size: 19),
              ),
              isOverlay: true,
            ),
            onReorderCommit: (nextCards) {
              widget.onCommitConfigChanged(widget.config.copyWith(styleCards: nextCards));
            },
          ),
        ),
        // Bottom '+' button directly adds a unified Style card (`风格0`, `风格1`, ...)
        Padding(
          padding: const EdgeInsets.fromLTRB(10, 2, 10, 10),
          child: Material(
            color: Colors.transparent,
            child: InkWell(
              key: const ValueKey<String>('style_add_tool_btn'),
              borderRadius: BorderRadius.circular(10),
              onTap: _addStyleCard,
              child: Container(
                width: double.infinity,
                height: 36,
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(
                    color: scheme.outlineVariant.withValues(alpha: 0.75),
                  ),
                  color: scheme.surfaceContainerLow.withValues(alpha: 0.55),
                ),
                child: Row(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Icon(Icons.add, size: 18, color: scheme.primary),
                    const SizedBox(width: 4),
                    Text(
                      zh ? '添加风格' : 'Add Style',
                      style: theme.textTheme.labelMedium?.copyWith(
                        fontWeight: FontWeight.w600,
                        color: scheme.primary,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ],
    );
  }

  /// Header unified pixel-for-pixel with Filter Layer header (`layer.isFilter` in `EditorPage._buildLayerHeader`),
  /// while preserving the card's colored glowing border from `LayerReorderList`.
  Widget _buildCardHeader(
    BuildContext context,
    StyleCardItem card,
    int index,
    bool zh, {
    required Widget dragHandle,
    bool isOverlay = false,
  }) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final isExpanded = !isOverlay && _expandedCardId == card.id;
    final title = _cardTitle(zh, card);

    return Row(
      crossAxisAlignment: CrossAxisAlignment.center,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(6, 5, 4, 5),
          child: Tooltip(
            message: zh ? '可见性（长按预览至本层）' : 'Visibility (hold to preview up to here)',
            triggerMode: TooltipTriggerMode.manual,
            child: AppLongPressDetector(
              enabled: !isOverlay && widget.onLongPressStyleEyeStart != null,
              onLongPressStart: (_) => widget.onLongPressStyleEyeStart?.call(index, card, title),
              onLongPressEnd: () => widget.onLongPressStyleEyeEnd?.call(),
              onLongPressCancel: () => widget.onLongPressStyleEyeEnd?.call(),
              child: Material(
                key: ValueKey<String>('style_vis_${card.id}'),
                color: card.enabled
                    ? (isDark ? const Color(0xFF2E2E2E) : const Color(0xFFE5E5E5))
                    : (isDark ? const Color(0xFF1A1A1A) : const Color(0xFFD5D5D5)),
                borderRadius: BorderRadius.circular(8),
                child: InkWell(
                  borderRadius: BorderRadius.circular(8),
                  onTap: isOverlay
                      ? null
                      : () => _updateCard(index, card.copyWith(enabled: !card.enabled), commit: true),
                  child: Container(
                    width: 48,
                    height: 24,
                    alignment: Alignment.center,
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(8),
                      border: Border.all(
                        color: card.enabled
                            ? theme.colorScheme.primary.withValues(alpha: 0.45)
                            : theme.dividerColor.withValues(alpha: 0.55),
                      ),
                    ),
                    child: Icon(
                      card.enabled ? Icons.visibility_outlined : Icons.visibility_off_outlined,
                      size: 17,
                      color: card.enabled
                          ? theme.colorScheme.primary
                          : theme.textTheme.bodySmall?.color?.withValues(alpha: 0.55),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
        Expanded(
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: isOverlay ? null : () => _toggleExpand(card.id),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(2, 4, 4, 4),
              child: Row(
                children: [
                  AnimatedRotation(
                    turns: isExpanded ? 0.25 : 0.0,
                    duration: const Duration(milliseconds: 200),
                    curve: Curves.easeInOutCubic,
                    child: const Icon(Icons.chevron_right, size: 17),
                  ),
                  const SizedBox(width: 2),
                  Expanded(
                    child: Text(
                      title,
                      style: theme.textTheme.bodyMedium?.copyWith(fontSize: 12),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  SizedBox(
                    width: 28,
                    height: 28,
                    child: IconButton(
                      tooltip: zh ? '复制' : 'Duplicate',
                      padding: EdgeInsets.zero,
                      iconSize: 15,
                      icon: const Icon(Icons.copy_outlined),
                      onPressed: isOverlay ? null : () => _duplicateCard(index),
                    ),
                  ),
                  SizedBox(
                    width: 28,
                    height: 28,
                    child: IconButton(
                      tooltip: zh ? '删除' : 'Delete',
                      padding: EdgeInsets.zero,
                      iconSize: 16,
                      icon: const Icon(Icons.delete_outline),
                      onPressed: isOverlay ? null : () => _removeCard(index),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
        dragHandle,
      ],
    );
  }

  Widget _buildUnifiedCardBody(
    BuildContext context,
    bool zh,
    int idx,
    StyleCardItem card,
    List<LayerItem> upstream,
    ({double minEv, double maxEv, double fullSpanEv}) lumaBounds,
  ) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final isPickingThis = widget.activeEyedropperCardId == card.id;
    final accent = _cardAccent(card);

    // Clamp main values to track bounds; cap single-side tolerances to full track span
    // so main thumb can reach track edges while tolerances preserve real selection widths.
    final clampedEv = card.lumaEv.clamp(lumaBounds.minEv, lumaBounds.maxEv).toDouble();
    final lumaSpan = math.max(0.15, lumaBounds.maxEv - lumaBounds.minEv);
    final effLumaLeft = card.lumaRangeLeft.clamp(0.15, lumaSpan).toDouble();
    final effLumaRight = card.lumaRangeRight.clamp(0.15, lumaSpan).toDouble();

    final clampedWl = card.wavelengthNm.clamp(380.0, 780.0).toDouble();
    final effWlLeft = card.wavelengthTolLeft.clamp(8.0, 400.0).toDouble();
    final effWlRight = card.wavelengthTolRight.clamp(8.0, 400.0).toDouble();

    final boxDecoration = BoxDecoration(
      borderRadius: BorderRadius.circular(8),
      border: Border.all(color: theme.dividerColor.withValues(alpha: 0.7)),
    );

    // Box 1: [波长选择, 纯化强度, 显色控制, 褪色控制]
    final group1 = Container(
      key: ValueKey<String>('style_group1_${card.id}'),
      padding: const EdgeInsets.all(8),
      decoration: boxDecoration,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          TactileRangeRulerSlider(
            label: zh ? '波长选择' : 'Wavelength',
            value: clampedWl,
            leftTolerance: effWlLeft,
            rightTolerance: effWlRight,
            softness: card.wavelengthSoftness,
            asymmetric: card.wavelengthAsym,
            min: 380.0,
            max: 780.0,
            defaultValue: 495.0,
            defaultTolerance: 32.0,
            defaultSoftness: 0.72,
            minTolerance: 8.0,
            precision: 0,
            suffix: ' nm',
            trackGradientColors: visibleSpectrumGradientStops,
            onChanged: (r) => _updateCard(
              idx,
              card.copyWith(
                wavelengthNm: r.value,
                wavelengthTolLeft: r.leftTolerance,
                wavelengthTolRight: r.rightTolerance,
                wavelengthSoftness: r.softness,
                wavelengthAsym: r.asymmetric,
              ),
              commit: false,
            ),
            onChangeEnd: (r) => _updateCard(
              idx,
              card.copyWith(
                wavelengthNm: r.value,
                wavelengthTolLeft: r.leftTolerance,
                wavelengthTolRight: r.rightTolerance,
                wavelengthSoftness: r.softness,
                wavelengthAsym: r.asymmetric,
              ),
              commit: true,
            ),
          ),
          TactileRulerSlider(
            label: zh ? '纯化强度' : 'Purify Strength',
            value: card.purifyStrength,
            min: 0.0,
            max: 1.0,
            defaultValue: 0.0,
            precision: 2,
            trackGradientColors: buildColorPurifyStrengthTrack(widget.baseLayers, upstream, card, proxy: widget.baseProxy),
            onChanged: (v) => _updateCard(idx, card.copyWith(purifyStrength: v), commit: false),
            onChangeEnd: (v) => _updateCard(idx, card.copyWith(purifyStrength: v), commit: true),
          ),
          TactileDualRulerSlider(
            label: zh ? '显色控制' : 'Vividness Control',
            value: card.vividness,
            topValue: card.vividnessColorBias,
            min: 0.0,
            max: 1.0,
            defaultValue: 0.0,
            topMin: 0.0,
            topMax: 1.0,
            defaultTopValue: 0.35,
            precision: 2,
            onChanged: (r) => _updateCard(
              idx,
              card.copyWith(vividness: r.value, vividnessColorBias: r.topValue),
              commit: false,
            ),
            onChangeEnd: (r) => _updateCard(
              idx,
              card.copyWith(vividness: r.value, vividnessColorBias: r.topValue),
              commit: true,
            ),
          ),
          TactileDualRulerSlider(
            label: zh ? '褪色控制' : 'Fade Control',
            value: card.fade,
            topValue: card.fadeColorBias,
            min: 0.0,
            max: 1.0,
            defaultValue: 0.0,
            topMin: 0.0,
            topMax: 1.0,
            defaultTopValue: 0.35,
            precision: 2,
            onChanged: (r) => _updateCard(
              idx,
              card.copyWith(fade: r.value, fadeColorBias: r.topValue),
              commit: false,
            ),
            onChangeEnd: (r) => _updateCard(
              idx,
              card.copyWith(fade: r.value, fadeColorBias: r.topValue),
              commit: true,
            ),
          ),
          TextureActivationCurveCard(
            label: zh ? '纹理控制' : 'Texture Control',
            curve: card.textureControlCurve,
            enabled: card.textureControlEnabled,
            fallbackAccent: accent,
            toggleKey: ValueKey<String>('style_texture_control_toggle_${card.id}'),
            previewKey: ValueKey<String>('style_texture_control_preview_${card.id}'),
            onToggleEnabled: () => _updateCard(
              idx,
              card.copyWith(textureControlEnabled: !card.textureControlEnabled),
              commit: true,
            ),
            onOpenEditor: () => widget.onOpenTextureControlCurve?.call(card),
          ),
        ],
      ),
    );

    // Standalone Eyedropper button (placed outside group boxes):
    // - Landscape: above Group 1 (wavelength selection group)
    // - Portrait: above Group 2 (luminance selection group)
    final Widget? eyedropperBtn = widget.onStartStyleEyedropper == null
        ? null
        : Material(
            color: isPickingThis
                ? accent.withValues(alpha: 0.18)
                : scheme.surfaceContainerLow.withValues(alpha: 0.5),
            borderRadius: BorderRadius.circular(7),
            child: InkWell(
              key: ValueKey<String>('style_eyedropper_${card.id}'),
              borderRadius: BorderRadius.circular(7),
              onTap: () => widget.onStartStyleEyedropper!(card.id, pickLuma: true),
              child: Container(
                height: 30,
                padding: const EdgeInsets.symmetric(horizontal: 10),
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(7),
                  border: Border.all(
                    color: isPickingThis
                        ? accent
                        : theme.dividerColor.withValues(alpha: 0.75),
                  ),
                ),
                child: Row(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Icon(
                      Icons.colorize,
                      size: 15,
                      color: isPickingThis ? accent : scheme.onSurfaceVariant,
                    ),
                    const SizedBox(width: 6),
                    Text(
                      zh ? '吸管工具' : 'Eyedropper',
                      style: theme.textTheme.bodySmall?.copyWith(
                        fontSize: 12,
                        fontWeight: isPickingThis ? FontWeight.w600 : FontWeight.w500,
                        color: isPickingThis ? accent : null,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          );

    // Box 2: [明度选择, 色彩增强, 色彩扭曲]
    final group2 = Container(
      key: ValueKey<String>('style_group2_${card.id}'),
      padding: const EdgeInsets.all(8),
      decoration: boxDecoration,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          TactileRangeRulerSlider(
            label: zh ? '明度选择' : 'Luminance',
            value: clampedEv,
            leftTolerance: effLumaLeft,
            rightTolerance: effLumaRight,
            softness: card.lumaSoftness,
            asymmetric: card.lumaAsym,
            min: lumaBounds.minEv,
            max: lumaBounds.maxEv,
            defaultValue: 0.8.clamp(lumaBounds.minEv, lumaBounds.maxEv).toDouble(),
            defaultTolerance: 0.8,
            defaultSoftness: 0.78,
            minTolerance: 0.15,
            precision: 2,
            suffix: ' EV',
            trackGradientColors: buildColorEnhanceLumaTrack(
              card,
              minEv: lumaBounds.minEv,
              maxEv: lumaBounds.maxEv,
            ),
            onChanged: (r) => _updateCard(
              idx,
              card.copyWith(
                lumaEv: r.value,
                lumaRangeLeft: r.leftTolerance,
                lumaRangeRight: r.rightTolerance,
                lumaSoftness: r.softness,
                lumaAsym: r.asymmetric,
              ),
              commit: false,
            ),
            onChangeEnd: (r) => _updateCard(
              idx,
              card.copyWith(
                lumaEv: r.value,
                lumaRangeLeft: r.leftTolerance,
                lumaRangeRight: r.rightTolerance,
                lumaSoftness: r.softness,
                lumaAsym: r.asymmetric,
              ),
              commit: true,
            ),
          ),
          TactileRulerSlider(
            label: zh ? '色彩增强' : 'Color Enhance',
            value: card.enhance,
            min: -1.0,
            max: 1.0,
            defaultValue: 0.0,
            precision: 2,
            showCenterMarker: true,
            trackGradientColors: buildColorEnhanceStrengthTrack(widget.baseLayers, upstream, card, widget.baseProxy),
            onChanged: (v) => _updateCard(idx, card.copyWith(enhance: v), commit: false),
            onChangeEnd: (v) => _updateCard(idx, card.copyWith(enhance: v), commit: true),
          ),
          TactileRulerSlider(
            label: zh ? '色彩扭曲' : 'Color Warp',
            value: card.hueShift,
            min: -0.5,
            max: 0.5,
            defaultValue: 0.0,
            precision: 2,
            showCenterMarker: true,
            trackGradientColors: buildColorWarpShiftTrack(widget.baseLayers, card, upstreamLayers: upstream, proxy: widget.baseProxy),
            onChanged: (v) => _updateCard(idx, card.copyWith(hueShift: v), commit: false),
            onChangeEnd: (v) => _updateCard(idx, card.copyWith(hueShift: v), commit: true),
          ),
        ],
      ),
    );

    if (widget.twoColumn) {
      return Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Expanded(
            child: !widget.isPortrait && eyedropperBtn != null
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      eyedropperBtn,
                      const SizedBox(height: 6),
                      group1,
                    ],
                  )
                : group1,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: widget.isPortrait && eyedropperBtn != null
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      eyedropperBtn,
                      const SizedBox(height: 6),
                      group2,
                    ],
                  )
                : group2,
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (eyedropperBtn != null) ...[
          eyedropperBtn,
          const SizedBox(height: 6),
        ],
        group1,
        const SizedBox(height: 6),
        group2,
      ],
    );
  }
}

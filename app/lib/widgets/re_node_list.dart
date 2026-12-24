import 'dart:ui' as ui;

import 'package:flutter/material.dart';

import '../l10n/app_localizations.dart';
import '../models/raw_engineer_project.dart';
import 'curve_preview_button.dart';
import 'floating_curve_overlay.dart';
import 'layer_visibility_eye_button.dart';
import 'tactile_ruler_slider.dart';
import 'two_tap_confirm_icon_button.dart';

const double _kIndentStep = 14.0;

class _DropSlotSpec {
  const _DropSlotSpec({
    required this.keyId,
    required this.parentGroupId,
    required this.index,
    required this.depth,
  });

  final String keyId;
  final String? parentGroupId;
  final int index;
  final int depth;

  @override
  bool operator ==(Object other) => other is _DropSlotSpec && other.keyId == keyId;

  @override
  int get hashCode => keyId.hashCode;

  bool sameDestination(_DropSlotSpec other) =>
      parentGroupId == other.parentGroupId && index == other.index;
}

class _TreeLineSegment {
  const _TreeLineSegment({
    required this.depth,
    required this.color,
    required this.strokeWidth,
    this.fromTop = true,
    this.toBottom = true,
    this.horizontalToNextIndent = false,
    this.centerYOffset,
  });

  final int depth;
  final Color color;
  final double strokeWidth;
  final bool fromTop;
  final bool toBottom;
  final bool horizontalToNextIndent;
  final double? centerYOffset;
}

class _RenderedRowItem {
  const _RenderedRowItem({
    required this.entry,
    required this.parentGroupId,
    required this.siblingIndex,
    required this.topSlot,
    required this.bottomSlot,
    required this.isFirstRowInParentGroup,
  });

  final ReDisplayEntry entry;
  final String? parentGroupId;
  final int siblingIndex;
  final _DropSlotSpec topSlot;
  final _DropSlotSpec bottomSlot;
  final bool isFirstRowInParentGroup;
}

/// Top-to-bottom stacking list for Raw Engineer plates, nested groups (up to 3 levels),
/// and inline polygon cutouts placed directly beneath their owning Group header.
class ReNodeList extends StatefulWidget {
  const ReNodeList({
    super.key,
    required this.project,
    required this.activePlateId,
    required this.selectedNodeIds,
    required this.onSelectActivePlate,
    required this.onToggleLedMultiSelect,
    required this.onOpenPlateEnergyCurve,
    required this.onOpenGroupFilterCurve,
    required this.onAddGroupMask,
    required this.onDuplicatePlate,
    required this.onDeletePlate,
    required this.onUngroup,
    required this.onMoveToSlot,
    this.activeGroupId,
    this.activeMaskId,
    this.onSelectActiveGroup,
    this.onResetGroupTransform,
    this.onDuplicateGroup,
    this.onResetPlateTransform,
    this.onTogglePlateEnabled,
    this.onLongPressPlateEyeStart,
    this.onLongPressPlateEyeEnd,
    this.onToggleGroupEnabled,
    this.onLongPressGroupEyeStart,
    this.onLongPressGroupEyeEnd,
    this.onSelectMask,
    this.onToggleInvertMask,
    this.onResetMask,
    this.onUpdateMask,
    this.onDeleteMask,
    this.onUpdateGroupMaskStrength,
    this.previewUpToPlateId,
    this.plateThumbnails = const <String, ui.Image>{},
  });

  final RawEngineerProject project;
  final String? activePlateId;
  final Set<String> selectedNodeIds;
  final ValueChanged<String> onSelectActivePlate;
  final ValueChanged<String> onToggleLedMultiSelect;
  final ValueChanged<RePlateNode> onOpenPlateEnergyCurve;
  final ValueChanged<ReGroupNode> onOpenGroupFilterCurve;
  final ValueChanged<String> onAddGroupMask;
  final ValueChanged<String> onDuplicatePlate;
  final ValueChanged<String> onDeletePlate;
  final ValueChanged<String> onUngroup;
  final void Function(Set<String> draggedIds, String? targetParentGroupId, int targetIndex) onMoveToSlot;
  final String? activeGroupId;
  final String? activeMaskId;
  final ValueChanged<String>? onSelectActiveGroup;
  final ValueChanged<String>? onResetGroupTransform;
  final ValueChanged<String>? onDuplicateGroup;
  final ValueChanged<String>? onResetPlateTransform;
  final ValueChanged<String>? onTogglePlateEnabled;
  final ValueChanged<String>? onLongPressPlateEyeStart;
  final VoidCallback? onLongPressPlateEyeEnd;
  final ValueChanged<String>? onToggleGroupEnabled;
  final ValueChanged<String>? onLongPressGroupEyeStart;
  final VoidCallback? onLongPressGroupEyeEnd;
  final void Function(String groupId, String maskId)? onSelectMask;
  final void Function(String groupId, String maskId)? onToggleInvertMask;
  final void Function(String groupId, String maskId)? onResetMask;
  final void Function(String groupId, ReMaskSpec updated, {bool commit})? onUpdateMask;
  final void Function(String groupId, String maskId)? onDeleteMask;
  final void Function(String groupId, double strength, {bool commit})? onUpdateGroupMaskStrength;
  final String? previewUpToPlateId;
  final Map<String, ui.Image> plateThumbnails;

  static const Color fluorescentGreen = Color(0xFF22E58B);
  static const Color fluorescentWhite = Color(0xFFFFFFFF);
  static const Color connectorWhite = Color(0xA6FFFFFF);

  @override
  State<ReNodeList> createState() => _ReNodeListState();
}

class _ReNodeListState extends State<ReNodeList> {
  String? _draggingAnchorId;
  String? _lastTappedPlateId;
  DateTime? _lastTappedPlateTime;
  String? _lastTappedGroupId;
  DateTime? _lastTappedGroupTime;
  Set<String> _draggingIds = const <String>{};
  _DropSlotSpec? _activeDropSlot;

  static Color _actionBoxFill(bool isDark) =>
      isDark ? const Color(0xFF13161B) : const Color(0xFFEBECEF);

  static Color _actionBoxBorder(bool isDark) =>
      isDark ? const Color(0xFF3B414B) : const Color(0xFFC2C7D0);

  static Color _actionIconFg(bool isDark) =>
      isDark ? const Color(0xFFB6BFC9) : const Color(0xFF333942);

  static int _countPlatesInNode(ReNode node) {
    if (node is RePlateNode) return 1;
    if (node is ReGroupNode) {
      var n = 0;
      for (final c in node.children) {
        n += _countPlatesInNode(c);
      }
      return n;
    }
    return 0;
  }

  Set<String> _computeDragPayload(ReDisplayEntry entry) {
    if (entry.isGroup) {
      return <String>{entry.node.id};
    }
    if (widget.selectedNodeIds.isNotEmpty &&
        (widget.selectedNodeIds.contains(entry.node.id) || entry.node.id == widget.activePlateId)) {
      final combined = <String>{...widget.selectedNodeIds};
      if (widget.activePlateId != null) {
        combined.add(widget.activePlateId!);
      }
      return combined;
    }
    return <String>{entry.node.id};
  }

  bool _isCollapsedUnderDrag(ReDisplayEntry entry) {
    final anchor = _draggingAnchorId;
    if (anchor == null) return false;
    if (entry.node.id == anchor) return false;
    if (_draggingIds.contains(entry.node.id)) return true;
    if (entry.ancestorGroupIds.any(_draggingIds.contains)) return true;
    return false;
  }

  void _startDrag(ReDisplayEntry entry) {
    final payload = _computeDragPayload(entry);
    setState(() {
      _draggingAnchorId = entry.node.id;
      _draggingIds = payload;
      _activeDropSlot = null;
    });
  }

  void _endDrag() {
    if (!mounted) return;
    setState(() {
      _draggingAnchorId = null;
      _draggingIds = const <String>{};
      _activeDropSlot = null;
    });
  }

  void _setActiveSlot(_DropSlotSpec? slot) {
    if (_activeDropSlot != slot) {
      setState(() => _activeDropSlot = slot);
    }
  }

  bool _canDropIntoSlot(Set<String> draggedIds, _DropSlotSpec slot) {
    if (draggedIds.isEmpty) return false;
    if (slot.parentGroupId != null && draggedIds.contains(slot.parentGroupId)) {
      return false;
    }
    if (slot.parentGroupId != null) {
      String? cur = slot.parentGroupId;
      while (cur != null) {
        if (draggedIds.contains(cur)) return false;
        cur = widget.project.findEntry(cur)?.parentGroupId;
      }
    }
    return true;
  }

  void _commitDrop(Set<String> draggedIds, _DropSlotSpec slot) {
    _endDrag();
    widget.onMoveToSlot(draggedIds, slot.parentGroupId, slot.index);
  }

  /// Builds flattened visual rows together with exact top/bottom drop slots so every boundary
  /// (including above index 0, inside groups, and exiting groups) is directly reachable.
  List<_RenderedRowItem> _buildRenderedRows() {
    final out = <_RenderedRowItem>[];

    void walk(
      List<ReNode> nodes,
      String? parentGroupId,
      int depth,
      List<String> ancestors,
    ) {
      for (var i = 0; i < nodes.length; i++) {
        final node = nodes[i];
        if (node is ReGroupNode) {
          final nextAncestors = <String>[...ancestors, node.id];
          // Group children sit ABOVE their group header
          walk(node.children, node.id, depth + 1, nextAncestors);
          final intoGroupSlot = _DropSlotSpec(
            keyId: 'into_${node.id}_${node.children.length}',
            parentGroupId: node.id,
            index: node.children.length,
            depth: depth + 1,
          );
          final afterGroupSlot = _DropSlotSpec(
            keyId: 'after_${parentGroupId ?? 'root'}_${i + 1}',
            parentGroupId: parentGroupId,
            index: i + 1,
            depth: depth,
          );
          out.add(
            _RenderedRowItem(
              entry: ReDisplayEntry(
                node: node,
                depth: depth,
                parentGroupId: parentGroupId,
                ancestorGroupIds: ancestors,
                indexInParent: i,
              ),
              parentGroupId: parentGroupId,
              siblingIndex: i,
              topSlot: intoGroupSlot,
              bottomSlot: afterGroupSlot,
              isFirstRowInParentGroup: parentGroupId != null && i == 0 && node.children.isEmpty,
            ),
          );
        } else {
          final beforeSlot = _DropSlotSpec(
            keyId: 'before_${parentGroupId ?? 'root'}_$i',
            parentGroupId: parentGroupId,
            index: i,
            depth: depth,
          );
          final afterSlot = _DropSlotSpec(
            keyId: 'after_${parentGroupId ?? 'root'}_${i + 1}',
            parentGroupId: parentGroupId,
            index: i + 1,
            depth: depth,
          );
          out.add(
            _RenderedRowItem(
              entry: ReDisplayEntry(
                node: node,
                depth: depth,
                parentGroupId: parentGroupId,
                ancestorGroupIds: ancestors,
                indexInParent: i,
              ),
              parentGroupId: parentGroupId,
              siblingIndex: i,
              topSlot: beforeSlot,
              bottomSlot: afterSlot,
              isFirstRowInParentGroup: parentGroupId != null && i == 0,
            ),
          );
        }
      }
    }

    walk(widget.project.nodes, null, 0, const <String>[]);
    return out;
  }

  Color _connectorColorForGroup(String groupId, {bool isDark = true}) =>
      widget.activeGroupId == groupId
          ? ReNodeList.fluorescentGreen
          : (isDark ? ReNodeList.connectorWhite : const Color(0x9930363D));

  double _connectorWidthForGroup(String groupId) => widget.activeGroupId == groupId ? 1.6 : 1.25;

  /// Computes vertical & horizontal tree connector segments for a plate or group row.
  List<_TreeLineSegment> _segmentsForRow(_RenderedRowItem item, List<_RenderedRowItem> allRows, int rowIdx, bool isDark) {
    final entry = item.entry;
    final segs = <_TreeLineSegment>[];

    // 1. Ancestor group trunks (from outer ancestors down to direct parent)
    for (int a = 0; a < entry.ancestorGroupIds.length; a++) {
      final ancId = entry.ancestorGroupIds[a];
      final ancDepth = a; // ancestor at index `a` has depth `a`
      final isDirectParent = (a == entry.ancestorGroupIds.length - 1);
      // Determine whether this row is the very first visual row inside `ancId`
      bool isFirstVisualInAnc = true;
      for (int prev = rowIdx - 1; prev >= 0; prev--) {
        if (allRows[prev].entry.ancestorGroupIds.contains(ancId)) {
          isFirstVisualInAnc = false;
          break;
        }
      }
      segs.add(
        _TreeLineSegment(
          depth: ancDepth,
          color: _connectorColorForGroup(ancId, isDark: isDark),
          strokeWidth: _connectorWidthForGroup(ancId),
          fromTop: !isFirstVisualInAnc,
          toBottom: true,
          horizontalToNextIndent: isDirectParent,
          centerYOffset: entry.isGroup ? 24.0 : null,
        ),
      );
    }

    // 2. If this row is itself a Group header, connect its own trunk from children above
    //    (and continue downward into expanded cutouts if active & has cutouts).
    if (entry.node is ReGroupNode) {
      final grp = entry.node as ReGroupNode;
      final isActive = widget.activeGroupId == grp.id;
      final hasChildrenAbove = grp.children.isNotEmpty;
      final hasExpandedCutoutsBelow = isActive && grp.masks.isNotEmpty;
      if (hasChildrenAbove || hasExpandedCutoutsBelow) {
        segs.add(
          _TreeLineSegment(
            depth: entry.depth,
            color: _connectorColorForGroup(grp.id, isDark: isDark),
            strokeWidth: _connectorWidthForGroup(grp.id),
            fromTop: hasChildrenAbove,
            toBottom: hasExpandedCutoutsBelow,
            horizontalToNextIndent: false,
            centerYOffset: 24.0,
          ),
        );
      }
    }

    return segs;
  }

  /// Ancestor trunk lines bridging a drop-gap slot so vertical lines stay unbroken.
  List<_TreeLineSegment> _segmentsForGap(List<String> activeAncestors, bool isDark) {
    return <_TreeLineSegment>[
      for (int a = 0; a < activeAncestors.length; a++)
        _TreeLineSegment(
          depth: a,
          color: _connectorColorForGroup(activeAncestors[a], isDark: isDark),
          strokeWidth: _connectorWidthForGroup(activeAncestors[a]),
          fromTop: true,
          toBottom: true,
          horizontalToNextIndent: false,
        ),
    ];
  }

  @override
  Widget build(BuildContext context) {
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final rows = _buildRenderedRows();
    final isDragging = _draggingAnchorId != null;

    const rootTopSlot = _DropSlotSpec(
      keyId: 'root_top_0',
      parentGroupId: null,
      index: 0,
      depth: 0,
    );
    final rootBottomSlot = _DropSlotSpec(
      keyId: 'root_bottom_${widget.project.nodes.length}',
      parentGroupId: null,
      index: widget.project.nodes.length,
      depth: 0,
    );

    final children = <Widget>[];
    final emittedDestKeys = <String>{};
    String destKey(_DropSlotSpec s) => '${s.parentGroupId ?? '__root__'}::${s.index}';
    void addUniqueSlot(
      _DropSlotSpec slot, {
      required double minHeight,
      List<String> bridgeAncestors = const <String>[],
    }) {
      final k = destKey(slot);
      if (emittedDestKeys.add(k)) {
        final w = _buildDropGapSlot(slot, minHeight: minHeight);
        if (bridgeAncestors.isEmpty) {
          children.add(w);
        } else {
          children.add(
            CustomPaint(
              painter: _TreeConnectorPainter(segments: _segmentsForGap(bridgeAncestors, isDark)),
              child: w,
            ),
          );
        }
      }
    }

    addUniqueSlot(rootTopSlot, minHeight: isDragging ? 22 : 4);

    for (var i = 0; i < rows.length; i++) {
      final item = rows[i];
      final entry = item.entry;
      final collapsed = _isCollapsedUnderDrag(entry);

      if (i > 0 && item.siblingIndex == 0 && item.parentGroupId != null) {
        final parentEntry = widget.project.findEntry(item.parentGroupId!);
        if (parentEntry != null) {
          final parentList = parentEntry.parentGroupId == null
              ? widget.project.nodes
              : (widget.project.findEntry(parentEntry.parentGroupId!)?.node as ReGroupNode?)?.children ??
                  const <ReNode>[];
          final grpIdx = parentList.indexWhere((n) => n.id == item.parentGroupId);
          if (grpIdx >= 0) {
            final aboveGroupSlot = _DropSlotSpec(
              keyId: 'above_grp_${item.parentGroupId}',
              parentGroupId: parentEntry.parentGroupId,
              index: grpIdx,
              depth: parentEntry.depth,
            );
            addUniqueSlot(
              aboveGroupSlot,
              minHeight: isDragging ? 10 : 0,
              bridgeAncestors: parentEntry.ancestorGroupIds,
            );
          }
        }
      }

      final segs = _segmentsForRow(item, rows, i, isDark);

      children.add(
        AnimatedSize(
          key: ValueKey<String>('re_node_${entry.node.id}'),
          duration: const Duration(milliseconds: 180),
          curve: Curves.easeOutCubic,
          child: collapsed
              ? const SizedBox.shrink()
              : AnimatedOpacity(
                  duration: const Duration(milliseconds: 150),
                  opacity: _draggingAnchorId == entry.node.id ? 0.32 : 1.0,
                  child: CustomPaint(
                    painter: _TreeConnectorPainter(segments: segs),
                    child: _buildRowWithDropTarget(context, item),
                  ),
                ),
        ),
      );

      // Inline Cutout accordion directly BELOW each Group header row (same indent as group's child plates)
      if (!collapsed && entry.node is ReGroupNode) {
        final group = entry.node as ReGroupNode;
        final isActiveGroup = widget.activeGroupId == group.id;
        children.add(
          _buildGroupCutoutsAccordion(
            context,
            group: group,
            groupDepth: entry.depth,
            outerAncestors: entry.ancestorGroupIds,
            expanded: isActiveGroup && group.masks.isNotEmpty,
          ),
        );
      }

      if (!collapsed && !item.bottomSlot.sameDestination(rootBottomSlot)) {
        // Compute ancestors that remain open between row `i` and row `i + 1`
        final bridge = <String>[];
        if (i + 1 < rows.length) {
          final nextAnc = rows[i + 1].entry.ancestorGroupIds;
          final curAnc = entry.ancestorGroupIds;
          final sharedLen = curAnc.length < nextAnc.length ? curAnc.length : nextAnc.length;
          for (int k = 0; k < sharedLen; k++) {
            if (curAnc[k] == nextAnc[k]) {
              bridge.add(curAnc[k]);
            } else {
              break;
            }
          }
        }
        addUniqueSlot(
          item.bottomSlot,
          minHeight: isDragging ? 10 : 2,
          bridgeAncestors: bridge,
        );
      }
    }

    addUniqueSlot(rootBottomSlot, minHeight: isDragging ? 28 : 12);

    return ListView(
      padding: const EdgeInsets.fromLTRB(6, 4, 6, 18),
      children: children,
    );
  }

  Widget _buildGroupCutoutsAccordion(
    BuildContext context, {
    required ReGroupNode group,
    required int groupDepth,
    required List<String> outerAncestors,
    required bool expanded,
  }) {
    final l10n = AppLocalizations.of(context)!;
    final zh = Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');
    final cutoutLabel = zh ? '镂空' : 'Cutout';
    final leftIndent = (groupDepth + 1) * _kIndentStep;

    return ClipRect(
      child: AnimatedSize(
        duration: const Duration(milliseconds: 220),
        curve: Curves.easeOutCubic,
        alignment: Alignment.topCenter,
        child: AnimatedOpacity(
          duration: const Duration(milliseconds: 180),
          curve: Curves.easeOutCubic,
          opacity: expanded ? 1.0 : 0.0,
          child: expanded
              ? Column(
                  key: ValueKey<String>('re_group_cutouts_${group.id}'),
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    for (int idx = 0; idx < group.masks.length; idx++)
                      _buildInlineCutoutRow(
                        context,
                        l10n: l10n,
                        zh: zh,
                        cutoutLabel: cutoutLabel,
                        group: group,
                        mask: group.masks[idx],
                        idx: idx,
                        isLastMask: idx == group.masks.length - 1,
                        groupDepth: groupDepth,
                        outerAncestors: outerAncestors,
                        leftIndent: leftIndent,
                      ),
                  ],
                )
              : const SizedBox(width: double.infinity, height: 0),
        ),
      ),
    );
  }

  Widget _buildInlineCutoutRow(
    BuildContext context, {
    required AppLocalizations l10n,
    required bool zh,
    required String cutoutLabel,
    required ReGroupNode group,
    required ReMaskSpec mask,
    required int idx,
    required bool isLastMask,
    required int groupDepth,
    required List<String> outerAncestors,
    required double leftIndent,
  }) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final isActive = widget.activeMaskId == mask.id;
    final slidersExpanded = isActive;
    final displayName = mask.name.isEmpty
        ? '$cutoutLabel ${idx + 1}'
        : (zh ? mask.name.replaceAll('蒙版', '镂空') : mask.name.replaceAll('Mask', 'Cutout'));

    final segs = <_TreeLineSegment>[
      for (int a = 0; a < outerAncestors.length; a++)
        _TreeLineSegment(
          depth: a,
          color: _connectorColorForGroup(outerAncestors[a], isDark: isDark),
          strokeWidth: _connectorWidthForGroup(outerAncestors[a]),
          fromTop: true,
          toBottom: true,
          horizontalToNextIndent: false,
        ),
      _TreeLineSegment(
        depth: groupDepth,
        color: ReNodeList.fluorescentGreen,
        strokeWidth: 1.6,
        fromTop: true,
        toBottom: !isLastMask,
        horizontalToNextIndent: true,
        centerYOffset: 19.0,
      ),
    ];

    return CustomPaint(
      painter: _TreeConnectorPainter(segments: segs),
      child: Container(
        key: ValueKey<String>('re_mask_card_${mask.id}'),
        margin: EdgeInsets.only(left: leftIndent, top: 2, bottom: 2),
        decoration: BoxDecoration(
          color: isActive
              ? (isDark ? const Color(0xFF172722) : const Color(0xFFE6F6EE))
              : (isDark ? const Color(0xFF14171C) : const Color(0xFFF3F4F6)),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: isActive
                ? ReNodeList.fluorescentGreen
                : (isDark ? const Color(0xFF2B3038) : const Color(0xFFD0D5DD)),
            width: isActive ? 1.3 : 1.0,
          ),
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            InkWell(
              borderRadius: BorderRadius.circular(8),
              onTap: () => widget.onSelectMask?.call(group.id, mask.id),
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 5),
                child: Row(
                  children: [
                    CustomPaint(
                      size: const Size(14, 14),
                      painter: _CutoutMaskIconPainter(
                        color: isActive
                            ? ReNodeList.fluorescentGreen
                            : (isDark ? const Color(0xFF9AA3AF) : const Color(0xFF5A6270)),
                      ),
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        displayName,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: isActive
                              ? (isDark ? Colors.white : const Color(0xFF101828))
                              : (isDark ? const Color(0xFFD0D6DE) : const Color(0xFF344054)),
                          fontSize: 12.0,
                          fontWeight: isActive ? FontWeight.w600 : FontWeight.w500,
                        ),
                      ),
                    ),
                    Tooltip(
                      message: zh
                          ? (mask.invert ? '反向选区（已开启：镂空外部）' : '反向选区')
                          : (mask.invert ? 'Invert Selection (On: Cutout Outside)' : 'Invert Selection'),
                      child: GestureDetector(
                        key: ValueKey<String>('re_mask_invert_btn_${mask.id}'),
                        behavior: HitTestBehavior.opaque,
                        onTap: () => widget.onToggleInvertMask?.call(group.id, mask.id),
                        child: AnimatedContainer(
                          duration: const Duration(milliseconds: 160),
                          curve: Curves.easeOutCubic,
                          width: 24,
                          height: 24,
                          alignment: Alignment.center,
                          decoration: BoxDecoration(
                            color: mask.invert
                                ? ReNodeList.fluorescentGreen.withValues(alpha: isDark ? 0.22 : 0.16)
                                : _actionBoxFill(isDark),
                            borderRadius: BorderRadius.circular(6),
                            border: Border.all(
                              color: mask.invert
                                  ? ReNodeList.fluorescentGreen
                                  : _actionBoxBorder(isDark),
                              width: mask.invert ? 1.2 : 0.9,
                            ),
                            boxShadow: mask.invert
                                ? <BoxShadow>[
                                    BoxShadow(
                                      color: ReNodeList.fluorescentGreen.withValues(alpha: 0.72),
                                      blurRadius: 7,
                                      spreadRadius: 0.6,
                                    ),
                                  ]
                                : null,
                          ),
                          child: CustomPaint(
                            size: const Size(14, 14),
                            painter: _InvertCutoutIconPainter(
                              color: mask.invert
                                  ? ReNodeList.fluorescentGreen
                                  : _actionIconFg(isDark),
                            ),
                          ),
                        ),
                      ),
                    ),
                    const SizedBox(width: 4),
                    _ReActionIconButton(
                      key: ValueKey<String>('re_mask_reset_btn_${mask.id}'),
                      icon: Icons.refresh_rounded,
                      tooltip: zh ? '重置选区' : 'Reset Cutout',
                      size: 24,
                      iconSize: 14,
                      onTap: () => widget.onResetMask?.call(group.id, mask.id),
                    ),
                    const SizedBox(width: 4),
                    TwoTapConfirmIconButton(
                      key: ValueKey<String>('re_mask_delete_${mask.id}'),
                      icon: Icons.delete_outline,
                      tooltip: l10n.layerDelete,
                      armedTooltip: l10n.deleteConfirmHint,
                      size: 24,
                      iconSize: 14,
                      borderRadius: 6,
                      backgroundColor: _actionBoxFill(isDark),
                      borderColor: _actionBoxBorder(isDark),
                      iconColor: _actionIconFg(isDark),
                      onConfirmed: () => widget.onDeleteMask?.call(group.id, mask.id),
                    ),
                  ],
                ),
              ),
            ),
            ClipRect(
              child: AnimatedSize(
                duration: const Duration(milliseconds: 200),
                curve: Curves.easeOutCubic,
                alignment: Alignment.topCenter,
                child: AnimatedOpacity(
                  duration: const Duration(milliseconds: 170),
                  curve: Curves.easeOutCubic,
                  opacity: slidersExpanded ? 1.0 : 0.0,
                  child: slidersExpanded
                      ? Column(
                          children: [
                            const Divider(height: 1, color: Color(0xFF2B3037)),
                            Padding(
                              padding: const EdgeInsets.fromLTRB(4, 6, 4, 8),
                              child: Column(
                                children: [
                                  TactileDualRulerSlider(
                                    label: l10n.rawEngineerMaskFeather,
                                    value: mask.featherInPx.clamp(0.0, 100.0),
                                    topValue: mask.featherOutPx.clamp(0.0, 100.0),
                                    min: 0.0,
                                    max: 100.0,
                                    defaultValue: 0.0,
                                    topMin: 0.0,
                                    topMax: 100.0,
                                    defaultTopValue: 0.0,
                                    precision: 0,
                                    suffix: '%',
                                    onChanged: (v) => widget.onUpdateMask?.call(
                                      group.id,
                                      mask.copyWith(featherInPx: v.value, featherOutPx: v.topValue),
                                      commit: false,
                                    ),
                                    onChangeEnd: (v) => widget.onUpdateMask?.call(
                                      group.id,
                                      mask.copyWith(featherInPx: v.value, featherOutPx: v.topValue),
                                      commit: true,
                                    ),
                                  ),
                                  const SizedBox(height: 4),
                                  TactileDualRulerSlider(
                                    label: l10n.rawEngineerMaskGradient,
                                    value: mask.gradientStrength,
                                    topValue: mask.gradientAngleDeg,
                                    min: 0.0,
                                    max: 1.0,
                                    defaultValue: 0.0,
                                    topMin: -180.0,
                                    topMax: 180.0,
                                    defaultTopValue: 0.0,
                                    precision: 2,
                                    showCenterMarker: true,
                                    onChanged: (v) => widget.onUpdateMask?.call(
                                      group.id,
                                      mask.copyWith(
                                        gradientStrength: v.value,
                                        gradientAngleDeg: v.topValue,
                                      ),
                                      commit: false,
                                    ),
                                    onChangeEnd: (v) => widget.onUpdateMask?.call(
                                      group.id,
                                      mask.copyWith(
                                        gradientStrength: v.value,
                                        gradientAngleDeg: v.topValue,
                                      ),
                                      commit: true,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ],
                        )
                      : const SizedBox(width: double.infinity, height: 0),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildDropGapSlot(_DropSlotSpec slot, {required double minHeight}) {
    final isActive = _activeDropSlot != null && _activeDropSlot!.sameDestination(slot);
    final leftIndent = (slot.depth.clamp(0, 3) * _kIndentStep) + 6.0;
    return DragTarget<Set<String>>(
      onWillAcceptWithDetails: (details) => _canDropIntoSlot(details.data, slot),
      onMove: (details) {
        if (_canDropIntoSlot(details.data, slot)) {
          _setActiveSlot(slot);
        }
      },
      onLeave: (_) {
        if (_activeDropSlot != null && _activeDropSlot!.sameDestination(slot)) {
          _setActiveSlot(null);
        }
      },
      onAcceptWithDetails: (details) => _commitDrop(details.data, slot),
      builder: (context, candidate, rejected) {
        final active = isActive;
        return AnimatedContainer(
          duration: const Duration(milliseconds: 150),
          curve: Curves.easeOutCubic,
          height: active ? 26.0 : minHeight,
          alignment: Alignment.center,
          padding: EdgeInsets.only(left: leftIndent, right: 8),
          child: active
              ? Row(
                  children: [
                    Container(
                      width: 7,
                      height: 7,
                      decoration: BoxDecoration(
                        shape: BoxShape.circle,
                        color: ReNodeList.fluorescentGreen,
                        boxShadow: [
                          BoxShadow(
                            color: ReNodeList.fluorescentGreen.withValues(alpha: 0.85),
                            blurRadius: 6,
                          ),
                        ],
                      ),
                    ),
                    Expanded(
                      child: Container(
                        height: 2.5,
                        decoration: BoxDecoration(
                          color: ReNodeList.fluorescentGreen,
                          borderRadius: BorderRadius.circular(2),
                          boxShadow: [
                            BoxShadow(
                              color: ReNodeList.fluorescentGreen.withValues(alpha: 0.7),
                              blurRadius: 6,
                            ),
                          ],
                        ),
                      ),
                    ),
                  ],
                )
              : const SizedBox.shrink(),
        );
      },
    );
  }

  Widget _buildRowWithDropTarget(BuildContext context, _RenderedRowItem item) {
    final entry = item.entry;
    return DragTarget<Set<String>>(
      onWillAcceptWithDetails: (details) {
        if (details.data.contains(entry.node.id)) return false;
        return _canDropIntoSlot(details.data, item.topSlot) ||
            _canDropIntoSlot(details.data, item.bottomSlot);
      },
      onMove: (details) {
        final renderBox = context.findRenderObject() as RenderBox?;
        if (renderBox == null) return;
        final localY = renderBox.globalToLocal(details.offset).dy;
        final useBottom = localY >= renderBox.size.height * 0.5;
        final chosen = useBottom ? item.bottomSlot : item.topSlot;
        if (_canDropIntoSlot(details.data, chosen)) {
          _setActiveSlot(chosen);
        }
      },
      onLeave: (_) {
        if (_activeDropSlot != null &&
            (_activeDropSlot!.sameDestination(item.topSlot) ||
                _activeDropSlot!.sameDestination(item.bottomSlot))) {
          _setActiveSlot(null);
        }
      },
      onAcceptWithDetails: (details) {
        final slot = (_activeDropSlot != null &&
                (_activeDropSlot!.sameDestination(item.topSlot) ||
                    _activeDropSlot!.sameDestination(item.bottomSlot)))
            ? _activeDropSlot!
            : item.bottomSlot;
        if (_canDropIntoSlot(details.data, slot)) {
          _commitDrop(details.data, slot);
        } else {
          _endDrag();
        }
      },
      builder: (context, candidate, rejected) {
        if (entry.node is RePlateNode) {
          return _buildPlateRow(context, entry, entry.node as RePlateNode);
        }
        return _buildGroupHeaderRow(context, entry, entry.node as ReGroupNode);
      },
    );
  }

  Widget _buildPlateRow(BuildContext context, ReDisplayEntry entry, RePlateNode plate) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final l10n = AppLocalizations.of(context)!;
    final isActive = widget.activePlateId == plate.id;
    final isSelected = widget.selectedNodeIds.contains(plate.id);
    final canDelete = widget.project.plateCount > 1;
    final canDuplicate = widget.project.plateCount < kRawEngineerMaxPlates;
    final leftIndent = entry.depth * _kIndentStep;
    final payload = _computeDragPayload(entry);

    final Color? ledColor = isActive
        ? ReNodeList.fluorescentGreen
        : (isSelected ? (isDark ? ReNodeList.fluorescentWhite : const Color(0xFF1D2939)) : null);

    return Container(
      margin: EdgeInsets.only(left: leftIndent, top: 2, bottom: 2),
      decoration: BoxDecoration(
        color: isActive
            ? (isDark ? const Color(0xFF172420) : const Color(0xFFE6F6EE))
            : (isSelected
                ? (isDark ? const Color(0xFF1E2228) : const Color(0xFFE8ECF2))
                : (isDark ? const Color(0xFF15171A) : const Color(0xFFF6F7F9))),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(
          color: isActive
              ? ReNodeList.fluorescentGreen.withValues(alpha: 0.75)
              : (isSelected
                  ? (isDark ? Colors.white.withValues(alpha: 0.55) : const Color(0xFF475467))
                  : (isDark ? const Color(0xFF2B2E33) : const Color(0xFFD0D5DD))),
          width: isActive ? 1.2 : 0.9,
        ),
      ),
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: () {
            final now = DateTime.now();
            final isDoubleTap = widget.onResetPlateTransform != null &&
                _lastTappedPlateId == plate.id &&
                _lastTappedPlateTime != null &&
                now.difference(_lastTappedPlateTime!) < const Duration(milliseconds: 280);
            if (isDoubleTap) {
              _lastTappedPlateId = null;
              _lastTappedPlateTime = null;
              widget.onResetPlateTransform!(plate.id);
              return;
            }
            _lastTappedPlateId = plate.id;
            _lastTappedPlateTime = now;
            widget.onSelectActivePlate(plate.id);
          },
          child: Opacity(
            opacity: plate.enabled ? 1.0 : 0.48,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
              child: Row(
                children: [
                  GestureDetector(
                    key: ValueKey<String>('re_plate_led_${plate.id}'),
                    behavior: HitTestBehavior.opaque,
                    onTap: () => widget.onToggleLedMultiSelect(plate.id),
                    child: SizedBox(
                      width: 22,
                      height: 36,
                      child: Center(child: _RecessedLedDot(color: ledColor)),
                    ),
                  ),
                  LayerVisibilityEyeButton(
                    key: ValueKey<String>('re_plate_eye_${plate.id}'),
                    visible: plate.enabled,
                    highlighted: widget.previewUpToPlateId == plate.id,
                    tooltip: l10n.layerVisible,
                    width: 36,
                    height: 36,
                    matchCurveBox: true,
                    onTap: widget.onTogglePlateEnabled != null
                        ? () => widget.onTogglePlateEnabled!(plate.id)
                        : null,
                    onLongPressStart: widget.onLongPressPlateEyeStart != null
                        ? () => widget.onLongPressPlateEyeStart!(plate.id)
                        : null,
                    onLongPressEnd: widget.onLongPressPlateEyeEnd,
                    onLongPressCancel: widget.onLongPressPlateEyeEnd,
                  ),
                  const SizedBox(width: 5),
                  CurvePreviewSquare(
                    key: ValueKey<String>('re_plate_curve_${plate.id}'),
                    curve: plate.energyCurve,
                    axisKind: CurveAxisKind.rawEngineerEnergy32,
                    size: 36,
                    color: isDark ? Colors.white : const Color(0xFF1D2939),
                    tooltip: l10n.rawEngineerEnergyCurve,
                    onTap: () => widget.onOpenPlateEnergyCurve(plate),
                  ),
                  const SizedBox(width: 6),
                  _PlateThumbnailSquare(
                    key: ValueKey<String>('re_plate_thumb_${plate.id}'),
                    image: widget.plateThumbnails[plate.id],
                    size: 36,
                    isActive: isActive,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Text(
                          plate.name.isNotEmpty ? plate.name : plate.sourceFileName,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            color: isActive
                                ? (isDark ? Colors.white : const Color(0xFF101828))
                                : (isDark ? const Color(0xFFDCE1E7) : const Color(0xFF344054)),
                            fontSize: 12.5,
                            fontWeight: isActive ? FontWeight.w600 : FontWeight.w500,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          '${(plate.scale * 100).round()}% · ${plate.rotationDeg.toStringAsFixed(0)}°${plate.flipX ? ' · Flip' : ''}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            color: isDark ? const Color(0xFF7D8590) : const Color(0xFF667085),
                            fontSize: 10.5,
                          ),
                        ),
                      ],
                    ),
                  ),
                  _ReActionIconButton(
                    key: ValueKey<String>('re_plate_duplicate_${plate.id}'),
                    icon: Icons.content_copy_outlined,
                    tooltip: Localizations.localeOf(context).languageCode.startsWith('zh')
                        ? '复制底片'
                        : 'Duplicate Plate',
                    size: 30,
                    iconSize: 16,
                    enabled: canDuplicate,
                    onTap: () => widget.onDuplicatePlate(plate.id),
                  ),
                  const SizedBox(width: 4),
                  TwoTapConfirmIconButton(
                    key: ValueKey<String>('re_plate_delete_${plate.id}'),
                    icon: Icons.delete_outline,
                    tooltip: l10n.layerDelete,
                    armedTooltip: l10n.deleteConfirmHint,
                    enabled: canDelete,
                    size: 30,
                    iconSize: 16,
                    borderRadius: 6,
                    backgroundColor: _actionBoxFill(isDark),
                    borderColor: _actionBoxBorder(isDark),
                    iconColor: _actionIconFg(isDark),
                    onConfirmed: () => widget.onDeletePlate(plate.id),
                  ),
                  const SizedBox(width: 2),
                  Draggable<Set<String>>(
                    data: payload,
                    onDragStarted: () => _startDrag(entry),
                    onDragEnd: (_) => _endDrag(),
                    onDraggableCanceled: (_, _) => _endDrag(),
                    feedback: Material(
                      color: Colors.transparent,
                      child: _buildDragFeedback(
                        title: plate.name.isNotEmpty ? plate.name : plate.sourceFileName,
                        count: payload.length,
                        isGroup: false,
                      ),
                    ),
                    child: const Padding(
                      padding: EdgeInsets.symmetric(horizontal: 4, vertical: 8),
                      child: Icon(Icons.drag_handle, size: 18, color: Color(0xFF8C949E)),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildGroupHeaderRow(BuildContext context, ReDisplayEntry entry, ReGroupNode group) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final l10n = AppLocalizations.of(context)!;
    final isActive = widget.activeGroupId == group.id;
    final leftIndent = entry.depth * _kIndentStep;
    final payload = _computeDragPayload(entry);
    final maskCount = group.masks.length;
    final groupPlateCount = _countPlatesInNode(group);
    final canDuplicateGroup = widget.onDuplicateGroup != null &&
        widget.project.plateCount + groupPlateCount <= kRawEngineerMaxPlates;
    final isZh = Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');
    final blockingStrengthLabel = isZh ? '遮光强度' : 'Blocking Strength';
    final xformSuffix = group.hasNonIdentityTransform
        ? ' · ${(group.scale * 100).round()}% · ${group.rotationDeg.toStringAsFixed(0)}°${group.flipX ? ' · Flip' : ''}'
        : '';

    return Container(
      key: ValueKey<String>('re_group_row_${group.id}'),
      margin: EdgeInsets.only(left: leftIndent, top: 2, bottom: 2),
      decoration: BoxDecoration(
        color: isActive
            ? (isDark ? const Color(0xFF172420) : const Color(0xFFE6F6EE))
            : (isDark ? const Color(0xFF1B1F27) : const Color(0xFFF0F2F5)),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(
          color: isActive
              ? ReNodeList.fluorescentGreen.withValues(alpha: 0.78)
              : (isDark ? const Color(0xFF3A4150) : const Color(0xFFC5CCD6)),
          width: isActive ? 1.3 : 1.0,
        ),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Material(
            color: Colors.transparent,
            child: InkWell(
              borderRadius: BorderRadius.circular(8),
              onTap: () {
                final now = DateTime.now();
                final isDoubleTap = widget.onResetGroupTransform != null &&
                    _lastTappedGroupId == group.id &&
                    _lastTappedGroupTime != null &&
                    now.difference(_lastTappedGroupTime!) < const Duration(milliseconds: 280);
                if (isDoubleTap) {
                  _lastTappedGroupId = null;
                  _lastTappedGroupTime = null;
                  widget.onResetGroupTransform!(group.id);
                  return;
                }
                _lastTappedGroupId = group.id;
                _lastTappedGroupTime = now;
                widget.onSelectActiveGroup?.call(group.id);
              },
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
                child: Row(
                  children: [
                    SizedBox(
                      width: 18,
                      height: 36,
                      child: Center(
                        child: _RecessedLedDot(color: isActive ? ReNodeList.fluorescentGreen : null),
                      ),
                    ),
                    const SizedBox(width: 2),
                    LayerVisibilityEyeButton(
                      key: ValueKey<String>('re_group_eye_${group.id}'),
                      visible: group.enabled,
                      highlighted: widget.previewUpToPlateId == group.id,
                      tooltip: l10n.layerVisible,
                      width: 36,
                      height: 36,
                      matchCurveBox: true,
                      onTap: widget.onToggleGroupEnabled != null
                          ? () => widget.onToggleGroupEnabled!(group.id)
                          : null,
                      onLongPressStart: widget.onLongPressGroupEyeStart != null
                          ? () => widget.onLongPressGroupEyeStart!(group.id)
                          : null,
                      onLongPressEnd: widget.onLongPressGroupEyeEnd,
                      onLongPressCancel: widget.onLongPressGroupEyeEnd,
                    ),
                    const SizedBox(width: 5),
                    Opacity(
                      opacity: group.enabled ? 1.0 : 0.48,
                      child: CurvePreviewSquare(
                        key: ValueKey<String>('re_group_filter_${group.id}'),
                        curve: group.absorptionCurve,
                        axisKind: CurveAxisKind.wavelengthAbsorb,
                        size: 36,
                        tooltip: l10n.rawEngineerGroupFilter,
                        onTap: () => widget.onOpenGroupFilterCurve(group),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Row(
                            children: [
                              const Icon(Icons.layers_outlined,
                                  size: 13, color: ReNodeList.fluorescentGreen),
                              const SizedBox(width: 4),
                              Expanded(
                                child: Text(
                                  group.name,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    color: isDark ? Colors.white : const Color(0xFF101828),
                                    fontSize: 12.5,
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 2),
                          Text(
                            '${group.children.length} · ${maskCount > 0 ? '${isZh ? '镂空' : 'Cutout'} ($maskCount)' : l10n.rawEngineerGroupFilter}$xformSuffix',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              color: isDark ? const Color(0xFF8C949E) : const Color(0xFF667085),
                              fontSize: 10.5,
                            ),
                          ),
                        ],
                      ),
                    ),
                    // Direct Add Cutout button (no thumbnail, no secondary page)
                    _AddCutoutButton(
                      key: ValueKey<String>('re_group_mask_${group.id}'),
                      hasCutouts: maskCount > 0,
                      tooltip: isZh ? '新增镂空' : 'Add Cutout',
                      onTap: () => widget.onAddGroupMask(group.id),
                    ),
                    const SizedBox(width: 4),
                    _ReActionIconButton(
                      key: ValueKey<String>('re_group_duplicate_${group.id}'),
                      icon: Icons.content_copy_outlined,
                      tooltip: isZh ? '复制编组' : 'Duplicate Group',
                      size: 30,
                      iconSize: 16,
                      enabled: canDuplicateGroup,
                      onTap: () => widget.onDuplicateGroup?.call(group.id),
                    ),
                    const SizedBox(width: 4),
                    TwoTapConfirmIconButton(
                      key: ValueKey<String>('re_group_ungroup_${group.id}'),
                      icon: Icons.close,
                      tooltip: l10n.rawEngineerUngroup,
                      armedTooltip: l10n.rawEngineerUngroup,
                      size: 30,
                      iconSize: 16,
                      borderRadius: 6,
                      backgroundColor: _actionBoxFill(isDark),
                      borderColor: _actionBoxBorder(isDark),
                      iconColor: _actionIconFg(isDark),
                      onConfirmed: () => widget.onUngroup(group.id),
                    ),
                    const SizedBox(width: 2),
                    Draggable<Set<String>>(
                      data: payload,
                      onDragStarted: () => _startDrag(entry),
                      onDragEnd: (_) => _endDrag(),
                      onDraggableCanceled: (_, _) => _endDrag(),
                      feedback: Material(
                        color: Colors.transparent,
                        child: _buildDragFeedback(
                          title: group.name,
                          count: group.children.length,
                          isGroup: true,
                        ),
                      ),
                      child: const Padding(
                        padding: EdgeInsets.symmetric(horizontal: 4, vertical: 8),
                        child: Icon(Icons.drag_handle, size: 18, color: Color(0xFF8C949E)),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
          // Selected group expands its shared Mask Blocking Strength slider inline
          ClipRect(
            child: AnimatedSize(
              duration: const Duration(milliseconds: 220),
              curve: Curves.easeOutCubic,
              alignment: Alignment.topCenter,
              child: AnimatedOpacity(
                duration: const Duration(milliseconds: 180),
                curve: Curves.easeOutCubic,
                opacity: isActive ? 1.0 : 0.0,
                child: isActive
                    ? Column(
                        children: [
                          const Divider(height: 1, color: Color(0xFF283630)),
                          Padding(
                            padding: const EdgeInsets.fromLTRB(6, 4, 6, 6),
                            child: TactileRulerSlider(
                              key: ValueKey<String>('re_group_mask_strength_slider_${group.id}'),
                              label: blockingStrengthLabel,
                              value: group.maskStrength,
                              min: 0.0,
                              max: 1.0,
                              defaultValue: 0.95,
                              precision: 2,
                              onChanged: (v) => widget.onUpdateGroupMaskStrength?.call(
                                group.id,
                                v,
                                commit: false,
                              ),
                              onChangeEnd: (v) => widget.onUpdateGroupMaskStrength?.call(
                                group.id,
                                v,
                                commit: true,
                              ),
                            ),
                          ),
                        ],
                      )
                    : const SizedBox(width: double.infinity, height: 0),
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildDragFeedback({
    required String title,
    required int count,
    required bool isGroup,
  }) {
    return Container(
      width: 240,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
      decoration: BoxDecoration(
        color: const Color(0xFF1F262E).withValues(alpha: 0.94),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: ReNodeList.fluorescentGreen, width: 1.4),
        boxShadow: [
          BoxShadow(
            color: ReNodeList.fluorescentGreen.withValues(alpha: 0.25),
            blurRadius: 14,
          ),
        ],
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(
            isGroup ? Icons.layers_outlined : Icons.photo_outlined,
            size: 16,
            color: ReNodeList.fluorescentGreen,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              title,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                color: Colors.white,
                fontSize: 12.5,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
          if (count > 1)
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
              decoration: BoxDecoration(
                color: ReNodeList.fluorescentGreen.withValues(alpha: 0.2),
                borderRadius: BorderRadius.circular(10),
              ),
              child: Text(
                '×$count',
                style: const TextStyle(
                  color: ReNodeList.fluorescentGreen,
                  fontSize: 11,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
        ],
      ),
    );
  }
}

class _TreeConnectorPainter extends CustomPainter {
  const _TreeConnectorPainter({required this.segments});

  final List<_TreeLineSegment> segments;

  @override
  void paint(Canvas canvas, Size size) {
    if (segments.isEmpty) return;
    for (final s in segments) {
      final trunkX = s.depth * _kIndentStep + 5.5;
      final rawCy = s.centerYOffset ?? (size.height * 0.5);
      final cy = size.height <= 8.0
          ? (size.height * 0.5)
          : rawCy.clamp(4.0, size.height - 4.0);
      final paint = Paint()
        ..color = s.color
        ..strokeWidth = s.strokeWidth
        ..strokeCap = StrokeCap.round
        ..style = PaintingStyle.stroke;

      if (s.fromTop && s.toBottom) {
        canvas.drawLine(Offset(trunkX, -2.0), Offset(trunkX, size.height + 2.0), paint);
      } else if (s.fromTop) {
        canvas.drawLine(Offset(trunkX, -2.0), Offset(trunkX, cy), paint);
      } else if (s.toBottom) {
        canvas.drawLine(Offset(trunkX, cy), Offset(trunkX, size.height + 2.0), paint);
      }

      if (s.horizontalToNextIndent) {
        final targetX = (s.depth + 1) * _kIndentStep;
        canvas.drawLine(Offset(trunkX, cy), Offset(targetX, cy), paint);
      }
    }
  }

  @override
  bool shouldRepaint(covariant _TreeConnectorPainter oldDelegate) => true;
}

/// Unified square action button matching [_AddCutoutButton] geometry & palette
/// (`30x30` on plate/group rows, `24x24` on cutout rows).
class _ReActionIconButton extends StatelessWidget {
  const _ReActionIconButton({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.onTap,
    this.size = 30,
    this.iconSize = 16,
    this.enabled = true,
  });

  final IconData icon;
  final String tooltip;
  final VoidCallback onTap;
  final double size;
  final double iconSize;
  final bool enabled;

  @override
  Widget build(BuildContext context) {
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final fill = _ReNodeListState._actionBoxFill(isDark);
    final border = _ReNodeListState._actionBoxBorder(isDark);
    final fg = enabled
        ? _ReNodeListState._actionIconFg(isDark)
        : (isDark ? const Color(0xFF4B5159) : const Color(0xFF9AA0A8));
    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          onTap: enabled ? onTap : null,
          borderRadius: BorderRadius.circular(6),
          child: Container(
            width: size,
            height: size,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: fill,
              borderRadius: BorderRadius.circular(6),
              border: Border.all(
                color: enabled ? border : border.withValues(alpha: 0.45),
                width: 1.0,
              ),
            ),
            child: Icon(
              icon,
              size: iconSize,
              color: fg,
            ),
          ),
        ),
      ),
    );
  }
}

class _AddCutoutButton extends StatelessWidget {
  const _AddCutoutButton({
    super.key,
    required this.hasCutouts,
    required this.tooltip,
    required this.onTap,
  });

  final bool hasCutouts;
  final String tooltip;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final isDark = Theme.of(context).brightness == Brightness.dark;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          onTap: onTap,
          borderRadius: BorderRadius.circular(6),
          child: Container(
            width: 30,
            height: 30,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: _ReNodeListState._actionBoxFill(isDark),
              borderRadius: BorderRadius.circular(6),
              border: Border.all(
                color: hasCutouts
                    ? ReNodeList.fluorescentGreen.withValues(alpha: 0.72)
                    : _ReNodeListState._actionBoxBorder(isDark),
                width: 1.0,
              ),
            ),
            child: CustomPaint(
              size: const Size(15, 15),
              painter: _CutoutMaskIconPainter(
                color: hasCutouts
                    ? ReNodeList.fluorescentGreen
                    : _ReNodeListState._actionIconFg(isDark),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _RecessedLedDot extends StatelessWidget {
  const _RecessedLedDot({required this.color});

  final Color? color;

  @override
  Widget build(BuildContext context) {
    final active = color != null;
    final c = color ?? const Color(0xFF2C3036);
    return Container(
      width: 11,
      height: 11,
      decoration: BoxDecoration(
        shape: BoxShape.circle,
        color: active ? c : const Color(0xFF121417),
        border: Border.all(
          color: active ? c.withValues(alpha: 0.9) : const Color(0xFF3E444D),
          width: 1.0,
        ),
        boxShadow: active
            ? [
                BoxShadow(
                  color: c.withValues(alpha: 0.75),
                  blurRadius: 7,
                  spreadRadius: 1.0,
                ),
              ]
            : null,
      ),
      child: active
          ? null
          : Center(
              child: Container(
                width: 4,
                height: 4,
                decoration: const BoxDecoration(
                  shape: BoxShape.circle,
                  color: Color(0xFF2A2E34),
                ),
              ),
            ),
    );
  }
}

class _PlateThumbnailSquare extends StatelessWidget {
  const _PlateThumbnailSquare({
    super.key,
    required this.image,
    required this.size,
    required this.isActive,
  });

  final ui.Image? image;
  final double size;
  final bool isActive;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        color: const Color(0xFF0E1013),
        borderRadius: BorderRadius.circular(6),
        border: Border.all(
          color: isActive
              ? ReNodeList.fluorescentGreen.withValues(alpha: 0.45)
              : const Color(0xFF2B2E33),
          width: 0.9,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: image != null
          ? RawImage(
              image: image,
              fit: BoxFit.cover,
              width: size,
              height: size,
              filterQuality: FilterQuality.medium,
            )
          : const Center(
              child: Icon(
                Icons.photo_outlined,
                size: 16,
                color: Color(0xFF4B5159),
              ),
            ),
    );
  }
}

/// Solid rounded square with a circular cutout hole in the center (represents physical cutout mask).
class _CutoutMaskIconPainter extends CustomPainter {
  const _CutoutMaskIconPainter({required this.color});

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Rect.fromLTWH(1.0, 1.0, size.width - 2.0, size.height - 2.0);
    final path = Path()
      ..fillType = PathFillType.evenOdd
      ..addRRect(RRect.fromRectAndRadius(rect, const Radius.circular(3.0)))
      ..addOval(Rect.fromCircle(center: size.center(Offset.zero), radius: size.shortestSide * 0.27));
    canvas.drawPath(
      path,
      Paint()
        ..color = color
        ..style = PaintingStyle.fill
        ..isAntiAlias = true,
    );
  }

  @override
  bool shouldRepaint(covariant _CutoutMaskIconPainter oldDelegate) => oldDelegate.color != color;
}

/// Half-solid, half-hollow circle icon representing invert-selection toggle.
class _InvertCutoutIconPainter extends CustomPainter {
  const _InvertCutoutIconPainter({required this.color});

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    const double halfPi = 1.5707963267948966;
    const double pi = 3.141592653589793;
    final center = size.center(Offset.zero);
    final radius = size.shortestSide * 0.39;
    final circleRect = Rect.fromCircle(center: center, radius: radius);

    final leftHalf = Path()
      ..addArc(circleRect, halfPi, pi)
      ..close();
    canvas.drawPath(
      leftHalf,
      Paint()
        ..color = color
        ..style = PaintingStyle.fill
        ..isAntiAlias = true,
    );
    canvas.drawCircle(
      center,
      radius,
      Paint()
        ..color = color
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.35
        ..isAntiAlias = true,
    );
  }

  @override
  bool shouldRepaint(covariant _InvertCutoutIconPainter oldDelegate) => oldDelegate.color != color;
}

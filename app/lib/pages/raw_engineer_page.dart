import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../models/raw_engineer_project.dart';
import '../services/app_settings_store.dart';
import '../services/export_queue_service.dart';
import '../services/export_service.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/storage_service.dart';
import '../widgets/brushed_metal_surface.dart';
import '../widgets/floating_curve_overlay.dart';
import '../widgets/re_node_list.dart';

/// Result returned when exiting [RawEngineerPage] back to [HomePage].
class RawEngineerPageResult {
  const RawEngineerPageResult({
    this.savedItem,
    this.assistPreviewImage,
    this.queuedExport = false,
  });

  final PhotoLibraryItem? savedItem;
  final ui.Image? assistPreviewImage;
  final bool queuedExport;
}

/// Photon Meteor's second editor workspace: 「底片工程」 (Raw Engineer / `.pmre`).
class RawEngineerPage extends StatefulWidget {
  const RawEngineerPage({
    super.key,
    required this.initialProject,
    required this.resolvedPathsByPlateId,
    this.existingLibraryItemId,
    this.baselineProject,
    this.onOpenForTest = false,
  });

  final RawEngineerProject initialProject;
  final Map<String, String> resolvedPathsByPlateId;
  final String? existingLibraryItemId;
  /// The persisted library snapshot to compare against for unsaved-change detection.
  /// Null when creating a brand-new project that does not exist in the library yet.
  final RawEngineerProject? baselineProject;

  /// When true (widget tests without native Rust DLL), skips FFI session open and renders UI directly.
  final bool onOpenForTest;

  @override
  State<RawEngineerPage> createState() => _RawEngineerPageState();
}

enum _CurveOverlayMode { none, plateEnergy, groupFilter }

class _RawEngineerPageState extends State<RawEngineerPage> with SingleTickerProviderStateMixin {
  late RawEngineerProject _project;
  late Map<String, String> _resolvedPaths;
  String? _activePlateId;
  String? _activeGroupId;
  final Set<String> _selectedNodeIds = <String>{};

  String? _savedLibraryItemId;
  String? _baselineCanonicalJson;

  String _canonicalProjectJson(RawEngineerProject p) {
    final map = p.toJson();
    map.remove('updatedAtMs');
    return jsonEncode(map);
  }

  bool get _hasUnsavedChanges {
    if (_baselineCanonicalJson == null) return true;
    return _canonicalProjectJson(_project) != _baselineCanonicalJson;
  }
  bool _loading = true;
  bool _isQueuingExport = false;
  bool _fullscreenPreview = false;
  String? _errorMsg;

  // Main 8-bit 12EV preview frame & ui.Image
  ui.Image? _previewImage;
  Uint8List? _lastPreviewRgba;
  int _lastPreviewW = 0;
  int _lastPreviewH = 0;
  bool _renderInFlight = false;
  bool _renderPending = false;

  // Fullscreen curve editor state (real float32 RAW)
  _CurveOverlayMode _curveMode = _CurveOverlayMode.none;
  String? _curveTargetId;
  ui.Image? _curveRawPreviewImage;
  bool _curveRenderInFlight = false;
  bool _curveRenderPending = false;
  Curve1D? _curveLivePending;

  // Inline Polygon Cutout state (selecting any cutout row auto-enters polygon editing)
  String? _activeMaskId;
  ({RawEngineerProject project, String? activePlateId, String? activeGroupId})? _pendingSliderUndoSnapshot;
  int? _draggingPolyVertexIdx;
  Offset? _polyDragStartLocal;
  bool _polyVertexDragged = false;
  ({int edgeAfterIdx, double nx, double ny})? _pendingPolyEdgeInsert;
  int? _lastTappedVertexIdx;
  DateTime? _lastTappedVertexTime;
  ({RawEngineerProject project, String? activePlateId, String? activeGroupId})? _vertexFirstTapUndoSnap;
  final ValueNotifier<({double normX, double normY})?> _vertexLoupeNotifier =
      ValueNotifier<({double normX, double normY})?>(null);

  // Fullscreen preview viewport zoom & pan state (matches EditorPage PreviewViewport; no resolution bump)
  double _fsScale = 1.0;
  Offset _fsOffset = Offset.zero;
  Offset? _prevTouchMidpoint;

  // Raw multi-pointer & mouse gesture tracking (no viewport zoom!)
  final Map<int, Offset> _touchPointers = <int, Offset>{};
  double? _prevTouchDist;
  double? _prevTouchAngle;
  DateTime? _lastTapTime;
  Offset? _lastTapPos;

  // Mouse drag state
  Offset? _lastMousePos;
  double? _prevMouseAngle;
  double? _prevMouseDist;
  int _lastMouseButtons = 0;

  Size _previewWidgetSize = Size.zero;

  // Undo / Redo stacks (cutout stroke edits commit once when the Edit switch turns OFF)
  static const int _maxHistory = 40;
  final List<({RawEngineerProject project, String? activePlateId, String? activeGroupId})> _undoStack =
      <({RawEngineerProject project, String? activePlateId, String? activeGroupId})>[];
  final List<({RawEngineerProject project, String? activePlateId, String? activeGroupId})> _redoStack =
      <({RawEngineerProject project, String? activePlateId, String? activeGroupId})>[];
  ({RawEngineerProject project, String? activePlateId, String? activeGroupId})? _pendingGestureUndoSnapshot;

  // Eye button long-press "preview up to plate" state
  String? _previewUpToPlateId;

  // 500ms solo plate highlight fade animation (fades out other layers leaving clicked plate solo, then fades back)
  late final AnimationController _soloFadeController;
  ui.Image? _soloPreviewImage;
  Timer? _soloHoldTimer;
  int _soloRequestSeq = 0;

  // Cached square plate thumbnails rendered from in-memory Rust proxies
  final Map<String, ui.Image> _plateThumbnails = <String, ui.Image>{};

  static const Color _fluorescentGreen = Color(0xFF22E58B);

  @override
  void initState() {
    super.initState();
    if (!widget.onOpenForTest) {
      ExportQueueService.instance.enterInteractiveSession();
    }
    _soloFadeController = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 180),
      reverseDuration: const Duration(milliseconds: 240),
    );
    _project = widget.initialProject;
    _savedLibraryItemId = widget.existingLibraryItemId;
    final baseline = widget.baselineProject ??
        (widget.existingLibraryItemId != null ? widget.initialProject : null);
    _baselineCanonicalJson = baseline != null ? _canonicalProjectJson(baseline) : null;
    _resolvedPaths = Map<String, String>.from(widget.resolvedPathsByPlateId);
    final plates = _project.allPlates;
    if (plates.isNotEmpty) {
      _activePlateId = plates.first.id;
    }
    if (widget.onOpenForTest) {
      _loading = false;
    } else {
      unawaited(_openSession());
    }
  }

  @override
  void dispose() {
    if (!widget.onOpenForTest) {
      ExportQueueService.instance.leaveInteractiveSession();
    }
    _soloHoldTimer?.cancel();
    _soloFadeController.dispose();
    _soloPreviewImage?.dispose();
    for (final img in _plateThumbnails.values) {
      img.dispose();
    }
    _plateThumbnails.clear();
    if (!widget.onOpenForTest) {
      unawaited(PhotonWorker.instance.reClose());
    }
    _curveRawPreviewImage?.dispose();
    _vertexLoupeNotifier.dispose();
    for (final p in _leasedPlatePaths) {
      unawaited(StorageService.instance.releaseReadablePath(p));
    }
    _leasedPlatePaths.clear();
    super.dispose();
  }

  final List<String> _leasedPlatePaths = <String>[];

  Future<void> _ensureReadablePlatePaths() async {
    for (final plate in _project.allPlates) {
      final raw = _resolvedPaths[plate.id] ?? plate.sourcePath;
      if (raw.isEmpty) continue;
      if (raw.startsWith('content://') || !await File(raw).exists()) {
        final readable = await StorageService.instance.acquireReadablePath(raw);
        if (readable.isNotEmpty) {
          _leasedPlatePaths.add(readable);
          _resolvedPaths[plate.id] = readable;
        }
      }
    }
  }

  Future<void> _openSession() async {
    try {
      await _ensureReadablePlatePaths();
      final settings = await AppSettingsStore.instance.load();
      final edge = settings.previewQuality.maxPreviewEdge.clamp(512, 2048);
      final projJson = _project.toRustProjectJson(_resolvedPaths);
      final res = await PhotonWorker.instance.reOpen(
        projectJson: projJson,
        previewLongEdge: edge,
      );
      if (!mounted) return;
      if (res['ok'] != true) {
        setState(() {
          _loading = false;
          _errorMsg = res['error']?.toString() ?? 'Failed to open Raw Engineer session';
        });
        return;
      }
      setState(() {
        _loading = false;
        _errorMsg = null;
      });
      _scheduleMainPreviewRender();
      unawaited(_loadPlateThumbnails());
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _errorMsg = e.toString();
      });
    }
  }

  void _scheduleMainPreviewRender() {
    if (widget.onOpenForTest) return;
    if (_renderInFlight) {
      _renderPending = true;
      return;
    }
    unawaited(_runMainPreviewRender());
  }

  Future<void> _runMainPreviewRender() async {
    _renderInFlight = true;
    try {
      do {
        _renderPending = false;
        final projJson = _project.toRustProjectJson(_resolvedPaths);
        final stopId = _previewUpToPlateId;
        final frame = stopId != null
            ? await PhotonWorker.instance.reRenderFilteredPreview(
                projectJson: projJson,
                stopPlateId: stopId,
              )
            : await PhotonWorker.instance.reRenderMainPreview(projJson);
        if (!mounted) return;
        if (frame != null && frame.width > 0 && frame.height > 0) {
          final img = await _decodeRgbaFrame(frame);
          if (!mounted) {
            img.dispose();
            return;
          }
          final old = _previewImage;
          setState(() {
            _previewImage = img;
            _lastPreviewRgba = frame.bytes;
            _lastPreviewW = frame.width;
            _lastPreviewH = frame.height;
          });
          old?.dispose();
        }
      } while (_renderPending && mounted);
    } finally {
      _renderInFlight = false;
    }
  }

  Future<ui.Image> _decodeRgbaFrame(RgbaFrame frame) {
    final completer = Completer<ui.Image>();
    ui.decodeImageFromPixels(
      frame.bytes,
      frame.width,
      frame.height,
      ui.PixelFormat.rgba8888,
      completer.complete,
    );
    return completer.future;
  }

  // ── Tree / Node Mutations ──

  bool get _canUndo => _undoStack.isNotEmpty;
  bool get _canRedo => _redoStack.isNotEmpty;

  void _pushUndoSnapshot([({RawEngineerProject project, String? activePlateId, String? activeGroupId})? explicit]) {
    final snap = explicit ?? (project: _project, activePlateId: _activePlateId, activeGroupId: _activeGroupId);
    _undoStack.add(snap);
    if (_undoStack.length > _maxHistory) {
      _undoStack.removeAt(0);
    }
    _redoStack.clear();
  }

  Future<void> _handleUndo() async {
    if (_undoStack.isEmpty || _curveMode != _CurveOverlayMode.none) return;
    final prev = _undoStack.removeLast();
    _redoStack.add((project: _project, activePlateId: _activePlateId, activeGroupId: _activeGroupId));
    final prevPlateCount = _project.plateCount;
    setState(() {
      _project = prev.project;
      _activePlateId = prev.activePlateId;
      _activeGroupId = prev.activeGroupId;
      _selectedNodeIds.clear();
    });
    if (_activeMaskId != null) {
      final g = _activeGroupId != null ? _project.findGroup(_activeGroupId!) : null;
      if (g == null || !g.masks.any((m) => m.id == _activeMaskId)) {
        setState(() => _activeMaskId = null);
      }
    }
    if (!widget.onOpenForTest) {
      if (_project.plateCount != prevPlateCount) {
        await _openSession();
        return;
      }
      for (final p in _project.allPlates) {
        await PhotonWorker.instance.reUpdatePlateCurve(
          plateId: p.id,
          curveJson: jsonEncode(p.energyCurve.toJson()),
        );
      }
      _scheduleMainPreviewRender();
      unawaited(_loadPlateThumbnails());
    }
  }

  Future<void> _handleRedo() async {
    if (_redoStack.isEmpty || _curveMode != _CurveOverlayMode.none) return;
    final next = _redoStack.removeLast();
    _undoStack.add((project: _project, activePlateId: _activePlateId, activeGroupId: _activeGroupId));
    final prevPlateCount = _project.plateCount;
    setState(() {
      _project = next.project;
      _activePlateId = next.activePlateId;
      _activeGroupId = next.activeGroupId;
      _selectedNodeIds.clear();
    });
    if (_activeMaskId != null) {
      final g = _activeGroupId != null ? _project.findGroup(_activeGroupId!) : null;
      if (g == null || !g.masks.any((m) => m.id == _activeMaskId)) {
        setState(() => _activeMaskId = null);
      }
    }
    if (!widget.onOpenForTest) {
      if (_project.plateCount != prevPlateCount) {
        await _openSession();
        return;
      }
      for (final p in _project.allPlates) {
        await PhotonWorker.instance.reUpdatePlateCurve(
          plateId: p.id,
          curveJson: jsonEncode(p.energyCurve.toJson()),
        );
      }
      _scheduleMainPreviewRender();
      unawaited(_loadPlateThumbnails());
    }
  }

  Future<void> _loadPlateThumbnails({String? onlyPlateId}) async {
    if (widget.onOpenForTest) return;
    final plates = onlyPlateId != null
        ? _project.allPlates.where((p) => p.id == onlyPlateId).toList()
        : _project.allPlates;
    for (final p in plates) {
      if (!mounted) return;
      final frame = await PhotonWorker.instance.reRenderPlateThumbnail(
        plateId: p.id,
        size: 72,
      );
      if (!mounted || frame == null || frame.width <= 0 || frame.height <= 0) continue;
      final img = await _decodeRgbaFrame(frame);
      if (!mounted) {
        img.dispose();
        return;
      }
      final old = _plateThumbnails[p.id];
      setState(() {
        _plateThumbnails[p.id] = img;
      });
      old?.dispose();
    }
  }

  void _triggerSoloHighlight(String targetId, {String? onlyMaskId}) {
    if (widget.onOpenForTest || _curveMode != _CurveOverlayMode.none) {
      return;
    }
    _soloHoldTimer?.cancel();
    final seq = ++_soloRequestSeq;
    unawaited(_runSoloHighlight(targetId, seq, onlyMaskId: onlyMaskId));
  }

  Future<void> _runSoloHighlight(String targetId, int seq, {String? onlyMaskId}) async {
    final projForSolo = onlyMaskId == null
        ? _project
        : _project.updateGroup(
            targetId,
            (g) => g.copyWith(
              masks: g.masks.where((m) => m.id == onlyMaskId).toList(),
            ),
          );
    final projJson = projForSolo.toRustProjectJson(_resolvedPaths);
    final frame = await PhotonWorker.instance.reRenderFilteredPreview(
      projectJson: projJson,
      soloPlateId: targetId,
    );
    if (!mounted || seq != _soloRequestSeq) return;
    if (frame == null || frame.width <= 0 || frame.height <= 0) return;
    final img = await _decodeRgbaFrame(frame);
    if (!mounted || seq != _soloRequestSeq) {
      img.dispose();
      return;
    }
    final old = _soloPreviewImage;
    setState(() {
      _soloPreviewImage = img;
    });
    old?.dispose();

    // Fade out other layers leaving only the clicked plate visible
    await _soloFadeController.forward();
    if (!mounted || seq != _soloRequestSeq) return;

    // Hold solo view for 500ms, then smoothly fade other layers back in
    _soloHoldTimer?.cancel();
    _soloHoldTimer = Timer(const Duration(milliseconds: 500), () {
      if (!mounted || seq != _soloRequestSeq) return;
      unawaited(_soloFadeController.reverse().then((_) {
        if (!mounted || seq != _soloRequestSeq) return;
        final prev = _soloPreviewImage;
        setState(() => _soloPreviewImage = null);
        prev?.dispose();
      }));
    });
  }

  void _selectActivePlate(String plateId) {
    setState(() {
      _activePlateId = plateId;
      _activeGroupId = null;
      _activeMaskId = null;
      // Changing active editing plate clears multi-select (spec requirement)
      _selectedNodeIds.clear();
    });
    _triggerSoloHighlight(plateId);
  }

  void _selectActiveGroup(String groupId) {
    setState(() {
      _activeGroupId = groupId;
      _activePlateId = null;
      _activeMaskId = null;
      _selectedNodeIds.clear();
    });
    _triggerSoloHighlight(groupId);
  }

  void _handleTogglePlateEnabled(String plateId) {
    _pushUndoSnapshot();
    setState(() {
      _project = _project.updatePlate(plateId, (p) => p.copyWith(enabled: !p.enabled));
    });
    _scheduleMainPreviewRender();
  }

  void _handleLongPressPlateEyeStart(String plateId) {
    if (_previewUpToPlateId == plateId) return;
    setState(() => _previewUpToPlateId = plateId);
    _scheduleMainPreviewRender();
  }

  void _handleLongPressPlateEyeEnd() {
    if (_previewUpToPlateId == null) return;
    setState(() => _previewUpToPlateId = null);
    _scheduleMainPreviewRender();
  }

  void _handleToggleGroupEnabled(String groupId) {
    _pushUndoSnapshot();
    setState(() {
      _project = _project.updateGroup(groupId, (g) => g.copyWith(enabled: !g.enabled));
    });
    _scheduleMainPreviewRender();
  }

  void _handleLongPressGroupEyeStart(String groupId) {
    if (_previewUpToPlateId == groupId) return;
    setState(() => _previewUpToPlateId = groupId);
    _scheduleMainPreviewRender();
  }

  void _handleLongPressGroupEyeEnd() {
    if (_previewUpToPlateId == null) return;
    setState(() => _previewUpToPlateId = null);
    _scheduleMainPreviewRender();
  }

  void _toggleLedMultiSelect(String plateId) {
    setState(() {
      if (plateId == _activePlateId) {
        // Tapping active green LED clears other white multi-selections if any
        _selectedNodeIds.clear();
        return;
      }
      if (_selectedNodeIds.contains(plateId)) {
        _selectedNodeIds.remove(plateId);
      } else {
        _selectedNodeIds.add(plateId);
      }
    });
  }

  void _updateActivePlate(RePlateNode Function(RePlateNode) transform, {bool render = true}) {
    final id = _activePlateId;
    if (id == null) return;
    setState(() {
      _project = _project.updatePlate(id, transform);
    });
    if (render) _scheduleMainPreviewRender();
  }

  void _updateActiveGroup(ReGroupNode Function(ReGroupNode) transform, {bool render = true}) {
    final id = _activeGroupId;
    if (id == null) return;
    setState(() {
      _project = _project.updateGroup(id, transform);
    });
    if (render) _scheduleMainPreviewRender();
  }

  void _handleResetPlateTransform(String plateId) {
    _pushUndoSnapshot();
    setState(() {
      _activePlateId = plateId;
      _activeGroupId = null;
      _activeMaskId = null;
      _selectedNodeIds.clear();
      _project = _project.updatePlate(
        plateId,
        (p) => p.copyWith(
          offsetX: 0.0,
          offsetY: 0.0,
          scale: 1.0,
          rotationDeg: 0.0,
          flipX: false,
          flipY: false,
        ),
      );
    });
    _scheduleMainPreviewRender();
  }

  void _handleResetGroupTransform(String groupId) {
    _pushUndoSnapshot();
    setState(() {
      _activeGroupId = groupId;
      _activePlateId = null;
      _activeMaskId = null;
      _selectedNodeIds.clear();
      _project = _project.updateGroup(
        groupId,
        (g) => g.copyWith(
          offsetX: 0.0,
          offsetY: 0.0,
          scale: 1.0,
          rotationDeg: 0.0,
          flipX: false,
        ),
      );
    });
    _scheduleMainPreviewRender();
  }

  void _handleGroupAction() {
    final l10n = AppLocalizations.of(context)!;
    final ids = <String>{..._selectedNodeIds};
    if (_activePlateId != null) {
      ids.add(_activePlateId!);
    } else if (_activeGroupId != null) {
      ids.add(_activeGroupId!);
    }
    if (ids.isEmpty) return;

    final nextIdx = _project.allGroups.length + 1;
    final grouped = _project.groupNodes(
      ids,
      newGroupId: 'grp_${DateTime.now().microsecondsSinceEpoch}',
      newGroupName: '${l10n.rawEngineerGroupPrefix} $nextIdx',
    );
    if (grouped == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(l10n.rawEngineerMaxDepthReached)),
      );
      return;
    }
    _pushUndoSnapshot();
    setState(() {
      _project = grouped;
      _selectedNodeIds.clear();
    });
    _scheduleMainPreviewRender();
  }

  Future<void> _handleDuplicatePlate(String plateId) async {
    final l10n = AppLocalizations.of(context)!;
    final res = _project.duplicatePlate(plateId);
    if (res == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(l10n.rawEngineerMaxPlatesReached.replaceAll('10', '$kRawEngineerMaxPlates'))),
      );
      return;
    }
    final srcPath = _resolvedPaths[plateId];
    if (srcPath != null && srcPath.isNotEmpty) {
      _resolvedPaths[res.newPlateId] = srcPath;
    }
    _pushUndoSnapshot();
    setState(() {
      _project = res.project;
      _activePlateId = res.newPlateId;
      _activeGroupId = null;
      _activeMaskId = null;
      _selectedNodeIds.clear();
    });
    if (!widget.onOpenForTest) {
      await _openSession();
    }
  }

  Future<void> _handleDuplicateGroup(String groupId) async {
    final l10n = AppLocalizations.of(context)!;
    final res = _project.duplicateGroup(groupId);
    if (res == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(l10n.rawEngineerMaxPlatesReached.replaceAll('10', '$kRawEngineerMaxPlates'))),
      );
      return;
    }
    for (final entry in res.clonedPlateIdToSourceId.entries) {
      final srcPath = _resolvedPaths[entry.value];
      if (srcPath != null && srcPath.isNotEmpty) {
        _resolvedPaths[entry.key] = srcPath;
      }
    }
    _pushUndoSnapshot();
    setState(() {
      _project = res.project;
      _activeGroupId = res.newGroupId;
      _activePlateId = null;
      _activeMaskId = null;
      _selectedNodeIds.clear();
    });
    if (!widget.onOpenForTest) {
      await _openSession();
    }
  }

  void _handleMoveToSlot(Set<String> draggedIds, String? targetParentGroupId, int targetIndex) {
    final next = _project.moveNodesToSlot(
      draggedIds: draggedIds,
      targetParentGroupId: targetParentGroupId,
      targetIndex: targetIndex,
    );
    if (next == null) return;
    _pushUndoSnapshot();
    setState(() {
      _project = next;
    });
    _scheduleMainPreviewRender();
  }

  void _handleDeletePlate(String plateId) {
    if (_project.plateCount <= 1) return;
    final next = _project.deletePlate(plateId);
    final remaining = next.allPlates;
    _pushUndoSnapshot();
    setState(() {
      _project = next;
      _selectedNodeIds.remove(plateId);
      if (_activePlateId == plateId) {
        _activePlateId = remaining.isNotEmpty ? remaining.first.id : null;
      }
    });
    _scheduleMainPreviewRender();
  }

  void _handleUngroup(String groupId) {
    _pushUndoSnapshot();
    setState(() {
      _project = _project.ungroup(groupId);
      _selectedNodeIds.remove(groupId);
      if (_activeGroupId == groupId) {
        _activeGroupId = null;
        _activeMaskId = null;
      }
    });
    _scheduleMainPreviewRender();
  }



  // ── Fullscreen Curve Editors (Real float32 RAW) ──

  void _openPlateEnergyCurve(RePlateNode plate) {
    setState(() {
      _curveMode = _CurveOverlayMode.plateEnergy;
      _curveTargetId = plate.id;
      _curveRawPreviewImage?.dispose();
      _curveRawPreviewImage = null;
    });
    _scheduleCurveRawRender(plate.energyCurve);
  }

  void _openGroupFilterCurve(ReGroupNode group) {
    setState(() {
      _curveMode = _CurveOverlayMode.groupFilter;
      _curveTargetId = group.id;
      _curveRawPreviewImage?.dispose();
      _curveRawPreviewImage = null;
    });
    _scheduleCurveRawRender(group.absorptionCurve);
  }

  void _scheduleCurveRawRender(Curve1D curve) {
    if (widget.onOpenForTest) return;
    _curveLivePending = curve;
    if (_curveRenderInFlight) {
      _curveRenderPending = true;
      return;
    }
    unawaited(_runCurveRawRender());
  }

  Future<void> _runCurveRawRender() async {
    _curveRenderInFlight = true;
    try {
      do {
        _curveRenderPending = false;
        final curve = _curveLivePending;
        final targetId = _curveTargetId;
        final mode = _curveMode;
        if (curve == null || targetId == null || mode == _CurveOverlayMode.none) break;

        final curveJson = jsonEncode(curve.toJson());
        RgbaFrame? frame;
        if (mode == _CurveOverlayMode.plateEnergy) {
          frame = await PhotonWorker.instance.reRenderPlateCurveRaw(
            projectJson: _project.toRustProjectJson(_resolvedPaths),
            plateId: targetId,
            curveJson: curveJson,
          );
        } else if (mode == _CurveOverlayMode.groupFilter) {
          frame = await PhotonWorker.instance.reRenderGroupFilterRaw(
            projectJson: _project.toRustProjectJson(_resolvedPaths),
            groupId: targetId,
            curveJson: curveJson,
          );
        }
        if (!mounted || _curveMode != mode || _curveTargetId != targetId) break;
        if (frame != null && frame.width > 0 && frame.height > 0) {
          final img = await _decodeRgbaFrame(frame);
          if (!mounted) {
            img.dispose();
            break;
          }
          final old = _curveRawPreviewImage;
          setState(() => _curveRawPreviewImage = img);
          old?.dispose();
        }
      } while (_curveRenderPending && mounted);
    } finally {
      _curveRenderInFlight = false;
    }
  }

  Future<void> _confirmCurveEdit(Curve1D finalCurve) async {
    final mode = _curveMode;
    final targetId = _curveTargetId;
    setState(() {
      _curveMode = _CurveOverlayMode.none;
      _curveTargetId = null;
      _curveRawPreviewImage?.dispose();
      _curveRawPreviewImage = null;
    });
    if (targetId == null) return;

    if (mode == _CurveOverlayMode.plateEnergy) {
      _pushUndoSnapshot();
      setState(() {
        _project = _project.updatePlate(targetId, (p) => p.copyWith(energyCurve: finalCurve));
        _activePlateId = targetId;
        _activeGroupId = null;
        _activeMaskId = null;
        _selectedNodeIds.clear();
      });
      if (!widget.onOpenForTest) {
        await PhotonWorker.instance.reUpdatePlateCurve(
          plateId: targetId,
          curveJson: jsonEncode(finalCurve.toJson()),
        );
        unawaited(_loadPlateThumbnails(onlyPlateId: targetId));
      }
      _scheduleMainPreviewRender();
    } else if (mode == _CurveOverlayMode.groupFilter) {
      _pushUndoSnapshot();
      setState(() {
        _project = _project.updateGroup(targetId, (g) => g.copyWith(absorptionCurve: finalCurve));
        _activeGroupId = targetId;
        _activePlateId = null;
        _activeMaskId = null;
        _selectedNodeIds.clear();
      });
      _scheduleMainPreviewRender();
    }
  }

  void _cancelCurveEdit() {
    setState(() {
      _curveMode = _CurveOverlayMode.none;
      _curveTargetId = null;
      _curveRawPreviewImage?.dispose();
      _curveRawPreviewImage = null;
    });
  }

  // ── Inline Polygon Cutout Management ──

  String _cutoutPrefix() =>
      Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh') ? '镂空' : 'Cutout';

  ({ReGroupNode group, ReMaskSpec mask})? _activePolygonCutout() {
    if (_curveMode != _CurveOverlayMode.none || _fullscreenPreview) return null;
    final gid = _activeGroupId;
    final mid = _activeMaskId;
    if (gid == null || mid == null) return null;
    final g = _project.findGroup(gid);
    if (g == null) return null;
    final m = g.masks.where((e) => e.id == mid).firstOrNull;
    if (m == null) return null;
    return (group: g, mask: m);
  }

  void _selectMask(String groupId, String maskId) {
    final g = _project.findGroup(groupId);
    final m = g?.masks.where((e) => e.id == maskId).firstOrNull;
    setState(() {
      _activeGroupId = groupId;
      _activePlateId = null;
      _selectedNodeIds.clear();
      _activeMaskId = maskId;
      if (m != null && !m.hasPolygon) {
        _project = _project.updateGroup(
          groupId,
          (grp) => grp.copyWith(
            masks: grp.masks
                .map((e) => e.id == maskId ? e.copyWith(vertices: defaultRePolygonVertices()) : e)
                .toList(),
          ),
        );
      }
    });
    _triggerSoloHighlight(groupId, onlyMaskId: maskId);
  }

  void _addMaskToGroup(String groupId) {
    final g = _project.findGroup(groupId);
    if (g == null) return;
    final prefix = _cutoutPrefix();
    final created = ReMaskSpec(
      id: 'mask_${DateTime.now().microsecondsSinceEpoch}',
      name: '$prefix ${g.masks.length + 1}',
      vertices: defaultRePolygonVertices(),
    );
    _pushUndoSnapshot();
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(masks: <ReMaskSpec>[...grp.masks, created]),
      );
      _activeGroupId = groupId;
      _activePlateId = null;
      _selectedNodeIds.clear();
      _activeMaskId = created.id;
    });
    _scheduleMainPreviewRender();
  }

  void _updateGroupMaskStrength(String groupId, double strength, {bool commit = true}) {
    if (!commit && _pendingSliderUndoSnapshot == null) {
      _pendingSliderUndoSnapshot = (
        project: _project,
        activePlateId: _activePlateId,
        activeGroupId: _activeGroupId,
      );
    }
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(maskStrength: strength.clamp(0.0, 1.0)),
      );
    });
    if (commit) {
      final snap = _pendingSliderUndoSnapshot;
      _pendingSliderUndoSnapshot = null;
      if (snap != null && _canonicalProjectJson(snap.project) != _canonicalProjectJson(_project)) {
        _pushUndoSnapshot(snap);
      }
    }
    _scheduleMainPreviewRender();
  }

  void _deleteMaskFromGroup(String groupId, String maskId) {
    _pushUndoSnapshot();
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(masks: grp.masks.where((m) => m.id != maskId).toList()),
      );
      final updatedGroup = _project.findGroup(groupId);
      if (_activeMaskId == maskId) {
        _activeMaskId =
            (updatedGroup != null && updatedGroup.masks.isNotEmpty) ? updatedGroup.masks.first.id : null;
      }
    });
    _scheduleMainPreviewRender();
  }

  void _updateMaskInGroup(String groupId, ReMaskSpec updated, {bool commit = true}) {
    if (!commit && _pendingSliderUndoSnapshot == null) {
      _pendingSliderUndoSnapshot = (
        project: _project,
        activePlateId: _activePlateId,
        activeGroupId: _activeGroupId,
      );
    }
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(
          masks: grp.masks.map((m) => m.id == updated.id ? updated : m).toList(),
        ),
      );
    });
    if (commit) {
      final snap = _pendingSliderUndoSnapshot;
      _pendingSliderUndoSnapshot = null;
      if (snap != null && _canonicalProjectJson(snap.project) != _canonicalProjectJson(_project)) {
        _pushUndoSnapshot(snap);
      }
    }
    _scheduleMainPreviewRender();
  }

  void _toggleInvertMask(String groupId, String maskId) {
    final g = _project.findGroup(groupId);
    final m = g?.masks.where((e) => e.id == maskId).firstOrNull;
    if (m == null) return;
    _pushUndoSnapshot();
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(
          masks: grp.masks
              .map((e) => e.id == maskId ? e.copyWith(invert: !e.invert) : e)
              .toList(),
        ),
      );
    });
    _scheduleMainPreviewRender();
  }

  void _resetMask(String groupId, String maskId) {
    final g = _project.findGroup(groupId);
    final m = g?.masks.where((e) => e.id == maskId).firstOrNull;
    if (m == null) return;
    _pushUndoSnapshot();
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(
          masks: grp.masks
              .map(
                (e) => e.id == maskId
                    ? e.copyWith(
                        vertices: defaultRePolygonVertices(),
                        featherInPx: 0.0,
                        featherOutPx: 0.0,
                        gradientStrength: 0.0,
                        gradientAngleDeg: 0.0,
                        invert: false,
                      )
                    : e,
              )
              .toList(),
        ),
      );
    });
    _scheduleMainPreviewRender();
  }

  // ── Save / Export / Assist Camera / Exit Flows ──

  Future<PhotoLibraryItem> _saveProjectToLibrary() async {
    final saved = await LibraryStore.instance.saveRawEngineerProject(
      project: _project,
      previewRgba: _lastPreviewRgba,
      previewW: _lastPreviewW,
      previewH: _lastPreviewH,
      existingItemId: _savedLibraryItemId,
    );
    _savedLibraryItemId = saved.id;
    _baselineCanonicalJson = _canonicalProjectJson(_project);
    return saved;
  }

  Future<bool?> _showUnsavedChangesDialog() {
    final l10n = AppLocalizations.of(context)!;
    return showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(l10n.finishEditingTitle),
        content: Text(l10n.finishEditingPrompt),
        actions: [
          TextButton(
            key: const ValueKey<String>('re_finish_dialog_cancel'),
            onPressed: () => Navigator.of(ctx).pop(null),
            child: Text(l10n.finishCancel),
          ),
          TextButton(
            key: const ValueKey<String>('re_finish_dialog_no'),
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(l10n.finishDiscardNo),
          ),
          FilledButton(
            key: const ValueKey<String>('re_finish_dialog_yes'),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: Text(l10n.finishSaveYes),
          ),
        ],
      ),
    );
  }

  Future<void> _handleFinishEditing() async {
    if (_isQueuingExport) return;
    if (_curveMode != _CurveOverlayMode.none) {
      _cancelCurveEdit();
      return;
    }
    if (!_hasUnsavedChanges) {
      if (mounted) Navigator.of(context).pop(const RawEngineerPageResult());
      return;
    }
    final choice = await _showUnsavedChangesDialog();
    if (choice == null || !mounted) return;
    PhotoLibraryItem? saved;
    if (choice == true) {
      saved = await _saveProjectToLibrary();
    }
    if (!mounted) return;
    Navigator.of(context).pop(RawEngineerPageResult(savedItem: saved));
  }

  Future<void> _handleAssistCamera() async {
    PhotoLibraryItem? saved;
    if (_hasUnsavedChanges) {
      final choice = await _showUnsavedChangesDialog();
      if (choice == null || !mounted) return;
      if (choice == true) {
        saved = await _saveProjectToLibrary();
      }
    }
    if (!mounted) return;
    // Clone or hand over the current preview ui.Image so HomePage can open Assist Camera
    final preview = _previewImage;
    _previewImage = null; // transfer ownership so dispose() doesn't double-dispose
    Navigator.of(context).pop(
      RawEngineerPageResult(savedItem: saved, assistPreviewImage: preview),
    );
  }

  Future<void> _handleExportPmdng() async {
    if (_isQueuingExport) return;
    final l10n = AppLocalizations.of(context)!;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(l10n.rawEngineerExportConfirmTitle),
        content: Text(l10n.rawEngineerExportConfirmBody),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(l10n.finishCancel),
          ),
          FilledButton(
            onPressed: () => Navigator.of(ctx).pop(true),
            child: Text(l10n.exportBtn),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;

    setState(() => _isQueuingExport = true);
    try {
      await _ensureReadablePlatePaths();
      await _saveProjectToLibrary();
    final projJson = _project.toRustProjectJson(_resolvedPaths);
    final now = DateTime.now();
    final stamp =
        '${now.year}${now.month.toString().padLeft(2, '0')}${now.day.toString().padLeft(2, '0')}_'
        '${now.hour.toString().padLeft(2, '0')}${now.minute.toString().padLeft(2, '0')}${now.second.toString().padLeft(2, '0')}';
    final displayName = 'PM_RE_$stamp.pmdng';
    final newId = 're_out_${now.millisecondsSinceEpoch}';

    // Immediately write current RE preview as placeholder thumbnail (same UX as camera capture)
    String? placeholderThumbPath;
    if (_previewImage != null) {
      try {
        final byteData = await _previewImage!.toByteData(format: ui.ImageByteFormat.png);
        if (byteData != null) {
          final thumbPath = await LibraryStore.instance.allocateThumbnailPath(newId);
          await File(thumbPath).writeAsBytes(byteData.buffer.asUint8List(), flush: true);
          placeholderThumbPath = thumbPath;
        }
      } catch (_) {}
    }

    final tmpDir = await getTemporaryDirectory();
    final tmpOut = '${tmpDir.path}${Platform.pathSeparator}$displayName';
    final filmDoc = PresetStore.instance.applyBuiltinFilmPreset(EditDocument.defaults());
    final placeholderItem = PhotoLibraryItem(
      id: newId,
      sourcePath: tmpOut,
      displayName: displayName,
      importedAtMs: now.millisecondsSinceEpoch,
      thumbnailPath: placeholderThumbPath,
      document: filmDoc,
      isRaw: true,
      capturedByCamera: true,
    );

    // Insert placeholder card immediately so HomePage displays it with the breathing red LED
    final existingItems = await LibraryStore.instance.loadAll();
    existingItems.insert(0, placeholderItem);
    await LibraryStore.instance.saveAll(existingItems);

    ExportQueueService.instance.enqueue(
      ExportQueueTask(
        item: placeholderItem,
        settings: const ExportSettings(),
        customRunner: () async {
          final res = await PhotonWorker.instance.reExportToPmdng(
            projectJson: projJson,
            outputPath: tmpOut,
          );
          if (res['ok'] != true) {
            throw StateError(res['error']?.toString() ?? 'Raw Engineer export failed');
          }
          final savedUriOrPath = await StorageService.instance.savePmdngToPmCamera(
            srcPath: tmpOut,
            displayName: displayName,
          );
          final localSrcPath = Platform.isAndroid ? tmpOut : savedUriOrPath;
          var updatedItem = placeholderItem.copyWith(
            sourcePath: localSrcPath,
            rawMediaUri: savedUriOrPath,
          );
          await LibraryStore.instance.updateItem(newId, (_) => updatedItem);

          // Render proper preview thumbnail using the Natural Lightplate
          final refreshed = await LibraryStore.instance.refreshThumbnail(
            updatedItem,
            readableSourceOverride: localSrcPath,
            deleteOldImmediately: false,
          );
          if (refreshed.thumbnailPath != null &&
              refreshed.thumbnailPath != placeholderThumbPath) {
            updatedItem = refreshed;
            await LibraryStore.instance.updateItem(
              newId,
              (cur) => cur.copyWith(
                sourcePath: localSrcPath,
                rawMediaUri: savedUriOrPath,
                thumbnailPath: refreshed.thumbnailPath,
              ),
            );
            if (placeholderThumbPath != null && placeholderThumbPath.isNotEmpty) {
              Future<void>.delayed(const Duration(seconds: 2), () async {
                try {
                  final f = File(placeholderThumbPath!);
                  if (await f.exists()) await f.delete();
                } catch (_) {}
              });
            }
          }
        },
      ),
    );

      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(l10n.rawEngineerExportQueued)),
      );
    } finally {
      if (mounted) {
        setState(() => _isQueuingExport = false);
      }
    }
  }

  // ── Preview Geometry & Direct Manipulation (Touch + Mouse LMB/RMB/LMB+RMB) ──

  Rect _fittedImageRect(Size boxSize) {
    final iw = _lastPreviewW > 0 ? _lastPreviewW.toDouble() : 4.0;
    final ih = _lastPreviewH > 0 ? _lastPreviewH.toDouble() : 3.0;
    if (boxSize.width <= 0 || boxSize.height <= 0) return Rect.zero;
    final scale = math.min(boxSize.width / iw, boxSize.height / ih);
    final dw = iw * scale;
    final dh = ih * scale;
    return Rect.fromLTWH(
      (boxSize.width - dw) * 0.5,
      (boxSize.height - dh) * 0.5,
      dw,
      dh,
    );
  }

  _ReMat2D _ancestorInvMatrixForNode(String nodeId, Size canvasSize) {
    final entry = _project.findEntry(nodeId);
    if (entry == null || entry.ancestorGroupIds.isEmpty) return _ReMat2D.identity;
    var inv = _ReMat2D.identity;
    for (final gid in entry.ancestorGroupIds) {
      final g = _project.findGroup(gid);
      if (g == null) continue;
      inv = inv.then(
        _ReMat2D.inverseFromTransform(
          canvasSize.width,
          canvasSize.height,
          g.offsetX,
          g.offsetY,
          g.scale,
          g.rotationDeg,
          g.flipX,
        ),
      );
    }
    return inv;
  }

  _ReMat2D _groupTotalInvMatrix(String groupId, Size canvasSize) {
    final g = _project.findGroup(groupId);
    if (g == null) return _ReMat2D.identity;
    final anc = _ancestorInvMatrixForNode(groupId, canvasSize);
    return anc.then(
      _ReMat2D.inverseFromTransform(
        canvasSize.width,
        canvasSize.height,
        g.offsetX,
        g.offsetY,
        g.scale,
        g.rotationDeg,
        g.flipX,
      ),
    );
  }

  String? _activeTransformNodeId() => _activeGroupId ?? _activePlateId;

  List<Offset> _polygonScreenPoints(ReGroupNode group, ReMaskSpec mask, Rect fitted) {
    final inv = _groupTotalInvMatrix(group.id, fitted.size);
    final fwd = inv.invert();
    return <Offset>[
      for (final v in mask.vertices)
        fitted.topLeft + fwd.apply(Offset(v.x * fitted.width, v.y * fitted.height)),
    ];
  }

  Offset _screenToPolygonLocalNorm(ReGroupNode group, Offset screenPos, Rect fitted) {
    final inv = _groupTotalInvMatrix(group.id, fitted.size);
    final localPx = inv.apply(screenPos - fitted.topLeft);
    return Offset(
      (localPx.dx / math.max(fitted.width, 1.0)).clamp(-1.0, 2.0),
      (localPx.dy / math.max(fitted.height, 1.0)).clamp(-1.0, 2.0),
    );
  }

  int? _hitTestPolygonVertex(List<Offset> screenPts, Offset localPos, double radius) {
    int? bestIdx;
    double bestDist = radius;
    for (int i = 0; i < screenPts.length; i++) {
      final d = (screenPts[i] - localPos).distance;
      if (d <= bestDist) {
        bestDist = d;
        bestIdx = i;
      }
    }
    return bestIdx;
  }

  ({int edgeAfterIdx, Offset closestScreen})? _hitTestPolygonEdge(
    List<RePolygonVertex> verts,
    List<Offset> screenPts,
    Offset localPos,
    double maxDist,
  ) {
    final n = screenPts.length;
    if (n < 3) return null;
    final handles = _computePolygonHandles(verts, screenPts);
    int? bestEdge;
    Offset? bestPt;
    double bestDist = maxDist;

    for (int i = 0; i < n; i++) {
      final j = (i + 1) % n;
      final p0 = screenPts[i];
      final p3 = screenPts[j];
      final isCurved = verts[i].smooth || verts[j].smooth;
      final steps = isCurved ? 16 : 1;
      Offset prev = p0;
      for (int step = 1; step <= steps; step++) {
        Offset cur;
        if (!isCurved) {
          cur = p3;
        } else {
          final t = step / steps;
          final mt = 1.0 - t;
          final p1 = handles.hOut[i];
          final p2 = handles.hIn[j];
          cur = Offset(
            mt * mt * mt * p0.dx +
                3 * mt * mt * t * p1.dx +
                3 * mt * t * t * p2.dx +
                t * t * t * p3.dx,
            mt * mt * mt * p0.dy +
                3 * mt * mt * t * p1.dy +
                3 * mt * t * t * p2.dy +
                t * t * t * p3.dy,
          );
        }
        final ab = cur - prev;
        final len2 = ab.dx * ab.dx + ab.dy * ab.dy;
        final tProj = len2 > 1e-8
            ? (((localPos.dx - prev.dx) * ab.dx + (localPos.dy - prev.dy) * ab.dy) / len2)
                .clamp(0.0, 1.0)
            : 0.0;
        final closest = Offset(prev.dx + ab.dx * tProj, prev.dy + ab.dy * tProj);
        final d = (localPos - closest).distance;
        if (d < bestDist) {
          bestDist = d;
          bestEdge = i;
          bestPt = closest;
        }
        prev = cur;
      }
    }
    if (bestEdge == null || bestPt == null) return null;
    return (edgeAfterIdx: bestEdge, closestScreen: bestPt);
  }

  void _applyPolygonVerticesUpdate(
    String groupId,
    String maskId,
    List<RePolygonVertex> nextVerts, {
    bool pushUndo = false,
  }) {
    if (pushUndo) {
      _pushUndoSnapshot();
    }
    setState(() {
      _project = _project.updateGroup(
        groupId,
        (grp) => grp.copyWith(
          masks: grp.masks
              .map((m) => m.id == maskId ? m.copyWith(vertices: nextVerts) : m)
              .toList(),
        ),
      );
    });
    _scheduleMainPreviewRender();
  }

  void _transformActivePolygonScreen({
    required ReGroupNode group,
    required ReMaskSpec mask,
    required Rect fitted,
    Offset Function(Offset screenPt)? mapScreenPoint,
  }) {
    if (mapScreenPoint == null || mask.vertices.length < 3) return;
    final screenPts = _polygonScreenPoints(group, mask, fitted);
    final inv = _groupTotalInvMatrix(group.id, fitted.size);
    final nextVerts = <RePolygonVertex>[];
    for (int i = 0; i < mask.vertices.length; i++) {
      final mapped = mapScreenPoint(screenPts[i]);
      final localPx = inv.apply(mapped - fitted.topLeft);
      nextVerts.add(
        mask.vertices[i].copyWith(
          x: (localPx.dx / math.max(fitted.width, 1.0)).clamp(-4.0, 5.0),
          y: (localPx.dy / math.max(fitted.height, 1.0)).clamp(-4.0, 5.0),
        ),
      );
    }
    _applyPolygonVerticesUpdate(group.id, mask.id, nextVerts);
  }

  Offset _polygonCentroid(List<Offset> pts) {
    if (pts.isEmpty) return Offset.zero;
    double sx = 0.0, sy = 0.0;
    for (final p in pts) {
      sx += p.dx;
      sy += p.dy;
    }
    return Offset(sx / pts.length, sy / pts.length);
  }

  ({double offsetX, double offsetY, double scale, double rotationDeg, bool flipX})? _activeTransformState() {
    if (_activeGroupId != null) {
      final g = _project.findGroup(_activeGroupId!);
      if (g != null) {
        return (
          offsetX: g.offsetX,
          offsetY: g.offsetY,
          scale: g.scale,
          rotationDeg: g.rotationDeg,
          flipX: g.flipX,
        );
      }
    }
    if (_activePlateId != null) {
      final p = _project.findPlate(_activePlateId!);
      if (p != null) {
        return (
          offsetX: p.offsetX,
          offsetY: p.offsetY,
          scale: p.scale,
          rotationDeg: p.rotationDeg,
          flipX: p.flipX,
        );
      }
    }
    return null;
  }

  void _applyActiveTransform({
    double? offsetX,
    double? offsetY,
    double? scale,
    double? rotationDeg,
    bool? flipX,
  }) {
    if (_activeGroupId != null) {
      _updateActiveGroup((g) => g.copyWith(
            offsetX: offsetX ?? g.offsetX,
            offsetY: offsetY ?? g.offsetY,
            scale: scale ?? g.scale,
            rotationDeg: rotationDeg ?? g.rotationDeg,
            flipX: flipX ?? g.flipX,
          ));
    } else if (_activePlateId != null) {
      _updateActivePlate((p) => p.copyWith(
            offsetX: offsetX ?? p.offsetX,
            offsetY: offsetY ?? p.offsetY,
            scale: scale ?? p.scale,
            rotationDeg: rotationDeg ?? p.rotationDeg,
            flipX: flipX ?? p.flipX,
          ));
    }
  }

  Offset _clampFsOffset(Offset offset, double scale) {
    if (scale <= 1.001 || _previewWidgetSize.isEmpty) return Offset.zero;
    final fitted = _fittedImageRect(_previewWidgetSize);
    final maxDx = math.max(0.0, (fitted.width * scale - _previewWidgetSize.width) * 0.5);
    final maxDy = math.max(0.0, (fitted.height * scale - _previewWidgetSize.height) * 0.5);
    return Offset(
      offset.dx.clamp(-maxDx, maxDx),
      offset.dy.clamp(-maxDy, maxDy),
    );
  }

  void _zoomFullscreenAt(Offset focalLocal, double targetScale) {
    final nextScale = targetScale.clamp(1.0, 12.0);
    if (nextScale <= 1.001) {
      setState(() {
        _fsScale = 1.0;
        _fsOffset = Offset.zero;
      });
      return;
    }
    final center = Offset(_previewWidgetSize.width * 0.5, _previewWidgetSize.height * 0.5);
    final rel = focalLocal - center;
    final ratio = nextScale / _fsScale;
    final nextOffset = _clampFsOffset(rel - (rel - _fsOffset) * ratio, nextScale);
    setState(() {
      _fsScale = nextScale;
      _fsOffset = nextOffset;
    });
  }

  void _toggleFullscreenPreview() {
    setState(() {
      _fullscreenPreview = !_fullscreenPreview;
      _fsScale = 1.0;
      _fsOffset = Offset.zero;
      _touchPointers.clear();
      _prevTouchDist = null;
      _prevTouchMidpoint = null;
    });
  }

  void _onPreviewPointerSignal(PointerSignalEvent e) {
    if (!_fullscreenPreview || _curveMode != _CurveOverlayMode.none) return;
    if (e is PointerScrollEvent) {
      final dy = e.scrollDelta.dy;
      if (dy.abs() < 0.01) return;
      final factor = dy < 0 ? 1.15 : (1.0 / 1.15);
      _zoomFullscreenAt(e.localPosition, _fsScale * factor);
    }
  }

  void _onPreviewPointerDown(PointerDownEvent e) {
    if (_fullscreenPreview && _curveMode == _CurveOverlayMode.none) {
      if (e.kind == PointerDeviceKind.mouse) {
        _lastMousePos = e.localPosition;
        _lastMouseButtons = e.buttons;
        final lmbOnly = (e.buttons & kPrimaryMouseButton) != 0 &&
            (e.buttons & kSecondaryMouseButton) == 0;
        if (lmbOnly) {
          final now = DateTime.now();
          if (_lastTapTime != null &&
              _lastTapPos != null &&
              now.difference(_lastTapTime!).inMilliseconds < 320 &&
              (e.localPosition - _lastTapPos!).distance < 36) {
            _lastTapTime = null;
            _lastTapPos = null;
            _zoomFullscreenAt(e.localPosition, _fsScale > 1.05 ? 1.0 : 2.5);
            return;
          }
          _lastTapTime = now;
          _lastTapPos = e.localPosition;
        }
        return;
      }
      _touchPointers[e.pointer] = e.localPosition;
      if (_touchPointers.length == 1) {
        final now = DateTime.now();
        if (_lastTapTime != null &&
            _lastTapPos != null &&
            now.difference(_lastTapTime!).inMilliseconds < 320 &&
            (e.localPosition - _lastTapPos!).distance < 36) {
          _lastTapTime = null;
          _lastTapPos = null;
          _zoomFullscreenAt(e.localPosition, _fsScale > 1.05 ? 1.0 : 2.5);
        } else {
          _lastTapTime = now;
          _lastTapPos = e.localPosition;
        }
      } else if (_touchPointers.length == 2) {
        final pts = _touchPointers.values.toList();
        _prevTouchDist = (pts[1] - pts[0]).distance;
        _prevTouchMidpoint = Offset((pts[0].dx + pts[1].dx) * 0.5, (pts[0].dy + pts[1].dy) * 0.5);
      }
      return;
    }

    final rect = _fittedImageRect(_previewWidgetSize);
    final activePoly = _activePolygonCutout();

    // Polygon cutout editing (auto-active whenever a cutout row is selected)
    if (activePoly != null && !rect.isEmpty) {
      final group = activePoly.group;
      final mask = activePoly.mask;
      final screenPts = _polygonScreenPoints(group, mask, rect);
      final isMouse = e.kind == PointerDeviceKind.mouse;
      final lmbOnly = !isMouse ||
          ((e.buttons & kPrimaryMouseButton) != 0 && (e.buttons & kSecondaryMouseButton) == 0);

      if (_pendingGestureUndoSnapshot == null) {
        _pendingGestureUndoSnapshot = (
          project: _project,
          activePlateId: _activePlateId,
          activeGroupId: _activeGroupId,
        );
      }

      if (!isMouse) {
        _touchPointers[e.pointer] = e.localPosition;
      } else {
        _lastMousePos = e.localPosition;
        _lastMouseButtons = e.buttons;
      }

      final singlePointer = isMouse ? lmbOnly : (_touchPointers.length == 1);
      if (singlePointer) {
        final hitRadius = isMouse ? 14.0 : 22.0;
        final vIdx = _hitTestPolygonVertex(screenPts, e.localPosition, hitRadius);
        if (vIdx != null) {
          _draggingPolyVertexIdx = vIdx;
          _polyDragStartLocal = e.localPosition;
          _polyVertexDragged = false;
          _pendingPolyEdgeInsert = null;
          return;
        }
        final edgeHit = _hitTestPolygonEdge(mask.vertices, screenPts, e.localPosition, isMouse ? 10.0 : 15.0);
        if (edgeHit != null) {
          final norm = _screenToPolygonLocalNorm(group, edgeHit.closestScreen, rect);
          _pendingPolyEdgeInsert = (edgeAfterIdx: edgeHit.edgeAfterIdx, nx: norm.dx, ny: norm.dy);
          _polyDragStartLocal = e.localPosition;
          _draggingPolyVertexIdx = null;
          _polyVertexDragged = false;
          return;
        }
      }

      // Non-vertex / non-edge area: pan/scale/rotate/double-tap horizontal-flip the polygon
      _draggingPolyVertexIdx = null;
      _pendingPolyEdgeInsert = null;
      _polyDragStartLocal = null;
      _polyVertexDragged = false;

      if (isMouse) {
        if (lmbOnly) {
          final now = DateTime.now();
          if (_lastTapTime != null &&
              _lastTapPos != null &&
              now.difference(_lastTapTime!).inMilliseconds < 320 &&
              (e.localPosition - _lastTapPos!).distance < 36) {
            _lastTapTime = null;
            _lastTapPos = null;
            final c = _polygonCentroid(screenPts);
            _transformActivePolygonScreen(
              group: group,
              mask: mask,
              fitted: rect,
              mapScreenPoint: (pt) => Offset(2 * c.dx - pt.dx, pt.dy),
            );
            return;
          }
          _lastTapTime = now;
          _lastTapPos = e.localPosition;
        }
        final c = _polygonCentroid(screenPts);
        final rel = e.localPosition - c;
        _prevMouseAngle = math.atan2(rel.dy, rel.dx);
        _prevMouseDist = rel.distance;
        return;
      }

      if (_touchPointers.length == 1) {
        final now = DateTime.now();
        if (_lastTapTime != null &&
            _lastTapPos != null &&
            now.difference(_lastTapTime!).inMilliseconds < 320 &&
            (e.localPosition - _lastTapPos!).distance < 36) {
          _lastTapTime = null;
          _lastTapPos = null;
          final c = _polygonCentroid(screenPts);
          _transformActivePolygonScreen(
            group: group,
            mask: mask,
            fitted: rect,
            mapScreenPoint: (pt) => Offset(2 * c.dx - pt.dx, pt.dy),
          );
        } else {
          _lastTapTime = now;
          _lastTapPos = e.localPosition;
        }
      } else if (_touchPointers.length == 2) {
        final pts = _touchPointers.values.toList();
        final delta = pts[1] - pts[0];
        _prevTouchDist = delta.distance;
        _prevTouchAngle = math.atan2(delta.dy, delta.dx);
        _prevTouchMidpoint = Offset((pts[0].dx + pts[1].dx) * 0.5, (pts[0].dy + pts[1].dy) * 0.5);
      }
      return;
    }

    if (_pendingGestureUndoSnapshot == null) {
      _pendingGestureUndoSnapshot = (
        project: _project,
        activePlateId: _activePlateId,
        activeGroupId: _activeGroupId,
      );
    }
    final activeXf = _activeTransformState();
    final activeNodeId = _activeTransformNodeId();
    if (e.kind == PointerDeviceKind.mouse) {
      _lastMousePos = e.localPosition;
      _lastMouseButtons = e.buttons;
      final lmbOnly = (e.buttons & kPrimaryMouseButton) != 0 &&
          (e.buttons & kSecondaryMouseButton) == 0;
      if (lmbOnly && _curveMode == _CurveOverlayMode.none && activeXf != null) {
        final now = DateTime.now();
        if (_lastTapTime != null &&
            _lastTapPos != null &&
            now.difference(_lastTapTime!).inMilliseconds < 320 &&
            (e.localPosition - _lastTapPos!).distance < 36) {
          _lastTapTime = null;
          _lastTapPos = null;
          _applyActiveTransform(flipX: !activeXf.flipX);
          return;
        } else {
          _lastTapTime = now;
          _lastTapPos = e.localPosition;
        }
      }
      if (activeXf != null && activeNodeId != null && !rect.isEmpty) {
        final parentFwd = _ancestorInvMatrixForNode(activeNodeId, rect.size).invert();
        final localCenter = Offset(
          rect.width * (0.5 + activeXf.offsetX),
          rect.height * (0.5 + activeXf.offsetY),
        );
        final center = rect.topLeft + parentFwd.apply(localCenter);
        final rel = e.localPosition - center;
        _prevMouseAngle = math.atan2(rel.dy, rel.dx);
        _prevMouseDist = rel.distance;
      }
      return;
    }

    // Touch / stylus
    _touchPointers[e.pointer] = e.localPosition;
    if (_touchPointers.length == 1 && _curveMode == _CurveOverlayMode.none && activeXf != null) {
      final now = DateTime.now();
      if (_lastTapTime != null &&
          _lastTapPos != null &&
          now.difference(_lastTapTime!).inMilliseconds < 320 &&
          (e.localPosition - _lastTapPos!).distance < 36) {
        _lastTapTime = null;
        _lastTapPos = null;
        _applyActiveTransform(flipX: !activeXf.flipX);
      } else {
        _lastTapTime = now;
        _lastTapPos = e.localPosition;
      }
    } else if (_touchPointers.length == 2) {
      final pts = _touchPointers.values.toList();
      final delta = pts[1] - pts[0];
      _prevTouchDist = delta.distance;
      _prevTouchAngle = math.atan2(delta.dy, delta.dx);
      _prevTouchMidpoint = Offset((pts[0].dx + pts[1].dx) * 0.5, (pts[0].dy + pts[1].dy) * 0.5);
    }
  }

  void _onPreviewPointerMove(PointerMoveEvent e) {
    if (_fullscreenPreview && _curveMode == _CurveOverlayMode.none) {
      if (e.kind == PointerDeviceKind.mouse) {
        final lmb = (e.buttons & kPrimaryMouseButton) != 0;
        if (lmb && _fsScale > 1.001) {
          final prev = _lastMousePos ?? e.localPosition;
          final delta = e.localPosition - prev;
          _lastMousePos = e.localPosition;
          setState(() => _fsOffset = _clampFsOffset(_fsOffset + delta, _fsScale));
        } else {
          _lastMousePos = e.localPosition;
        }
        return;
      }
      final prevPos = _touchPointers[e.pointer];
      _touchPointers[e.pointer] = e.localPosition;
      if (_touchPointers.length == 1 && prevPos != null && _fsScale > 1.001) {
        final delta = e.localPosition - prevPos;
        setState(() => _fsOffset = _clampFsOffset(_fsOffset + delta, _fsScale));
      } else if (_touchPointers.length >= 2) {
        final pts = _touchPointers.values.take(2).toList();
        final curDist = (pts[1] - pts[0]).distance;
        final curMid = Offset((pts[0].dx + pts[1].dx) * 0.5, (pts[0].dy + pts[1].dy) * 0.5);
        double nextScale = _fsScale;
        if (_prevTouchDist != null && _prevTouchDist! > 1.0 && curDist > 1.0) {
          nextScale = (_fsScale * (curDist / _prevTouchDist!)).clamp(1.0, 12.0);
        }
        final midDelta = _prevTouchMidpoint != null ? (curMid - _prevTouchMidpoint!) : Offset.zero;
        final center = Offset(_previewWidgetSize.width * 0.5, _previewWidgetSize.height * 0.5);
        final rel = curMid - center;
        final ratio = nextScale / _fsScale;
        final zoomedOffset = rel - (rel - _fsOffset) * ratio + midDelta;
        _prevTouchDist = curDist;
        _prevTouchMidpoint = curMid;
        setState(() {
          _fsScale = nextScale;
          _fsOffset = _clampFsOffset(zoomedOffset, nextScale);
        });
      }
      return;
    }

    final rect = _fittedImageRect(_previewWidgetSize);
    if (rect.isEmpty) return;

    final activePoly = _activePolygonCutout();
    if (activePoly != null) {
      final group = activePoly.group;
      final mask = activePoly.mask;

      // Cancel pending edge tap if user drags far enough
      if (_pendingPolyEdgeInsert != null && _polyDragStartLocal != null) {
        if ((e.localPosition - _polyDragStartLocal!).distance > 6.0) {
          _pendingPolyEdgeInsert = null;
        } else {
          return;
        }
      }

      // Dragging an individual polygon vertex (shows crosshair loupe)
      if (_draggingPolyVertexIdx != null) {
        final idx = _draggingPolyVertexIdx!;
        if (idx >= 0 && idx < mask.vertices.length) {
          if (!_polyVertexDragged &&
              _polyDragStartLocal != null &&
              (e.localPosition - _polyDragStartLocal!).distance < 4.5) {
            return;
          }
          _polyVertexDragged = true;
          final norm = _screenToPolygonLocalNorm(group, e.localPosition, rect);
          final nextVerts = List<RePolygonVertex>.from(mask.vertices);
          nextVerts[idx] = nextVerts[idx].copyWith(x: norm.dx, y: norm.dy);
          final screenNormX = ((e.localPosition.dx - rect.left) / rect.width).clamp(0.0, 1.0);
          final screenNormY = ((e.localPosition.dy - rect.top) / rect.height).clamp(0.0, 1.0);
          _vertexLoupeNotifier.value = (normX: screenNormX, normY: screenNormY);
          _applyPolygonVerticesUpdate(group.id, mask.id, nextVerts);
        }
        return;
      }

      // Transforming whole polygon (pan / scale / rotate)
      final screenPts = _polygonScreenPoints(group, mask, rect);
      if (e.kind == PointerDeviceKind.mouse) {
        final c = _polygonCentroid(screenPts);
        final buttons = e.buttons;
        final bool lmb = (buttons & kPrimaryMouseButton) != 0;
        final bool rmb = (buttons & kSecondaryMouseButton) != 0;
        if (buttons != _lastMouseButtons) {
          _lastMouseButtons = buttons;
          _lastMousePos = e.localPosition;
          final rel = e.localPosition - c;
          _prevMouseAngle = math.atan2(rel.dy, rel.dx);
          _prevMouseDist = rel.distance;
          return;
        }
        if (lmb && rmb) {
          final rel = e.localPosition - c;
          final curAngle = math.atan2(rel.dy, rel.dx);
          final prevAngle = _prevMouseAngle ?? curAngle;
          double dRad = curAngle - prevAngle;
          while (dRad > math.pi) { dRad -= 2 * math.pi; }
          while (dRad < -math.pi) { dRad += 2 * math.pi; }
          _prevMouseAngle = curAngle;
          _lastMousePos = e.localPosition;
          final cosR = math.cos(dRad);
          final sinR = math.sin(dRad);
          _transformActivePolygonScreen(
            group: group,
            mask: mask,
            fitted: rect,
            mapScreenPoint: (pt) {
              final d = pt - c;
              return Offset(c.dx + d.dx * cosR - d.dy * sinR, c.dy + d.dx * sinR + d.dy * cosR);
            },
          );
        } else if (rmb) {
          final curDist = (e.localPosition - c).distance;
          final prevDist = _prevMouseDist ?? curDist;
          double ratio = 1.0;
          if (prevDist > 12.0 && curDist > 4.0) {
            ratio = (curDist / prevDist).clamp(0.85, 1.18);
          } else if (_lastMousePos != null) {
            final dx = e.localPosition.dx - _lastMousePos!.dx;
            ratio = (1.0 + dx / 220.0).clamp(0.85, 1.18);
          }
          _prevMouseDist = curDist;
          _lastMousePos = e.localPosition;
          _transformActivePolygonScreen(
            group: group,
            mask: mask,
            fitted: rect,
            mapScreenPoint: (pt) => c + (pt - c) * ratio,
          );
        } else if (lmb) {
          final prev = _lastMousePos ?? e.localPosition;
          final delta = e.localPosition - prev;
          _lastMousePos = e.localPosition;
          _transformActivePolygonScreen(
            group: group,
            mask: mask,
            fitted: rect,
            mapScreenPoint: (pt) => pt + delta,
          );
        }
        return;
      }

      // Touch / stylus on non-vertex / non-edge area
      final prevPos = _touchPointers[e.pointer];
      _touchPointers[e.pointer] = e.localPosition;
      if (_touchPointers.length == 1 && prevPos != null) {
        final delta = e.localPosition - prevPos;
        if (_lastTapPos != null && (e.localPosition - _lastTapPos!).distance > 12) {
          _lastTapTime = null;
          _lastTapPos = null;
        }
        _transformActivePolygonScreen(
          group: group,
          mask: mask,
          fitted: rect,
          mapScreenPoint: (pt) => pt + delta,
        );
      } else if (_touchPointers.length >= 2) {
        final pts = _touchPointers.values.take(2).toList();
        final vec = pts[1] - pts[0];
        final curDist = vec.distance;
        final curAngle = math.atan2(vec.dy, vec.dx);
        final curMid = Offset((pts[0].dx + pts[1].dx) * 0.5, (pts[0].dy + pts[1].dy) * 0.5);
        final prevMid = _prevTouchMidpoint ?? curMid;
        double scaleRatio = 1.0;
        if (_prevTouchDist != null && _prevTouchDist! > 1.0 && curDist > 1.0) {
          scaleRatio = (curDist / _prevTouchDist!).clamp(0.85, 1.18);
        }
        double dRad = 0.0;
        if (_prevTouchAngle != null) {
          dRad = curAngle - _prevTouchAngle!;
          while (dRad > math.pi) { dRad -= 2 * math.pi; }
          while (dRad < -math.pi) { dRad += 2 * math.pi; }
        }
        _prevTouchDist = curDist;
        _prevTouchAngle = curAngle;
        _prevTouchMidpoint = curMid;
        final cosR = math.cos(dRad);
        final sinR = math.sin(dRad);
        _transformActivePolygonScreen(
          group: group,
          mask: mask,
          fitted: rect,
          mapScreenPoint: (pt) {
            final d = (pt - prevMid) * scaleRatio;
            return Offset(
              curMid.dx + d.dx * cosR - d.dy * sinR,
              curMid.dy + d.dx * sinR + d.dy * cosR,
            );
          },
        );
      }
      return;
    }

    // Plate or Group transform
    final activeXf = _activeTransformState();
    final activeNodeId = _activeTransformNodeId();
    if (activeXf == null || activeNodeId == null) return;
    final parentInv = _ancestorInvMatrixForNode(activeNodeId, rect.size);
    final parentFwd = parentInv.invert();
    final bool parentMirrored = parentInv.det < 0;

    if (e.kind == PointerDeviceKind.mouse) {
      final localCenter = Offset(
        rect.width * (0.5 + activeXf.offsetX),
        rect.height * (0.5 + activeXf.offsetY),
      );
      final center = rect.topLeft + parentFwd.apply(localCenter);
      final buttons = e.buttons;
      final bool lmb = (buttons & kPrimaryMouseButton) != 0;
      final bool rmb = (buttons & kSecondaryMouseButton) != 0;

      if (buttons != _lastMouseButtons) {
        _lastMouseButtons = buttons;
        _lastMousePos = e.localPosition;
        final rel = e.localPosition - center;
        _prevMouseAngle = math.atan2(rel.dy, rel.dx);
        _prevMouseDist = rel.distance;
        return;
      }

      if (lmb && rmb) {
        final rel = e.localPosition - center;
        final curAngle = math.atan2(rel.dy, rel.dx);
        final prevAngle = _prevMouseAngle ?? curAngle;
        double dRad = curAngle - prevAngle;
        while (dRad > math.pi) { dRad -= 2 * math.pi; }
        while (dRad < -math.pi) { dRad += 2 * math.pi; }
        _prevMouseAngle = curAngle;
        _lastMousePos = e.localPosition;
        final dDeg = (dRad * 180.0 / math.pi) * (parentMirrored ? -1.0 : 1.0);
        double nextDeg = activeXf.rotationDeg + dDeg;
        while (nextDeg > 180.0) { nextDeg -= 360.0; }
        while (nextDeg < -180.0) { nextDeg += 360.0; }
        _applyActiveTransform(rotationDeg: nextDeg);
      } else if (rmb) {
        final curDist = (e.localPosition - center).distance;
        final prevDist = _prevMouseDist ?? curDist;
        double ratio = 1.0;
        if (prevDist > 12.0 && curDist > 4.0) {
          ratio = (curDist / prevDist).clamp(0.85, 1.18);
        } else if (_lastMousePos != null) {
          final dx = e.localPosition.dx - _lastMousePos!.dx;
          ratio = (1.0 + dx / 220.0).clamp(0.85, 1.18);
        }
        _prevMouseDist = curDist;
        _lastMousePos = e.localPosition;
        _applyActiveTransform(scale: (activeXf.scale * ratio).clamp(0.1, 8.0));
      } else if (lmb) {
        final prev = _lastMousePos ?? e.localPosition;
        final screenDelta = e.localPosition - prev;
        _lastMousePos = e.localPosition;
        final localDelta = parentInv.applyDelta(screenDelta);
        _applyActiveTransform(
          offsetX: (activeXf.offsetX + localDelta.dx / rect.width).clamp(-2.0, 2.0),
          offsetY: (activeXf.offsetY + localDelta.dy / rect.height).clamp(-2.0, 2.0),
        );
      }
      return;
    }

    // Touch / stylus: 1-finger pan (through ancestor inverse), 2-finger pinch/rotate around finger midpoint
    final prevPos = _touchPointers[e.pointer];
    _touchPointers[e.pointer] = e.localPosition;
    if (_touchPointers.length == 1 && prevPos != null) {
      final screenDelta = e.localPosition - prevPos;
      if (_lastTapPos != null && (e.localPosition - _lastTapPos!).distance > 12) {
        _lastTapTime = null;
        _lastTapPos = null;
      }
      final localDelta = parentInv.applyDelta(screenDelta);
      _applyActiveTransform(
        offsetX: (activeXf.offsetX + localDelta.dx / rect.width).clamp(-2.0, 2.0),
        offsetY: (activeXf.offsetY + localDelta.dy / rect.height).clamp(-2.0, 2.0),
      );
    } else if (_touchPointers.length >= 2) {
      final pts = _touchPointers.values.take(2).toList();
      final vec = pts[1] - pts[0];
      final curDist = vec.distance;
      final curAngle = math.atan2(vec.dy, vec.dx);
      final curMid = Offset((pts[0].dx + pts[1].dx) * 0.5, (pts[0].dy + pts[1].dy) * 0.5);
      final prevMid = _prevTouchMidpoint ?? curMid;

      double scaleRatio = 1.0;
      if (_prevTouchDist != null && _prevTouchDist! > 1.0 && curDist > 1.0) {
        scaleRatio = (curDist / _prevTouchDist!).clamp(0.85, 1.18);
      }
      double dRad = 0.0;
      if (_prevTouchAngle != null) {
        dRad = curAngle - _prevTouchAngle!;
        while (dRad > math.pi) { dRad -= 2 * math.pi; }
        while (dRad < -math.pi) { dRad += 2 * math.pi; }
      }
      _prevTouchDist = curDist;
      _prevTouchAngle = curAngle;
      _prevTouchMidpoint = curMid;

      final nextScale = (activeXf.scale * scaleRatio).clamp(0.1, 8.0);
      final effRatio = activeXf.scale > 1e-5 ? (nextScale / activeXf.scale) : 1.0;
      final dDeg = (dRad * 180.0 / math.pi) * (parentMirrored ? -1.0 : 1.0);
      double nextDeg = activeXf.rotationDeg + dDeg;
      while (nextDeg > 180.0) { nextDeg -= 360.0; }
      while (nextDeg < -180.0) { nextDeg += 360.0; }

      // Rotate & scale plate/group center around the two-finger midpoint
      final localCenter = Offset(
        rect.width * (0.5 + activeXf.offsetX),
        rect.height * (0.5 + activeXf.offsetY),
      );
      final screenCenter = rect.topLeft + parentFwd.apply(localCenter);
      final rel = (screenCenter - prevMid) * effRatio;
      final cosR = math.cos(dRad);
      final sinR = math.sin(dRad);
      final newScreenCenter = Offset(
        curMid.dx + rel.dx * cosR - rel.dy * sinR,
        curMid.dy + rel.dx * sinR + rel.dy * cosR,
      );
      final newLocalCenter = parentInv.apply(newScreenCenter - rect.topLeft);

      _applyActiveTransform(
        offsetX: (newLocalCenter.dx / rect.width - 0.5).clamp(-2.0, 2.0),
        offsetY: (newLocalCenter.dy / rect.height - 0.5).clamp(-2.0, 2.0),
        scale: nextScale,
        rotationDeg: nextDeg,
      );
    }
  }

  void _onPreviewPointerUpOrCancel(PointerEvent e) {
    if (_fullscreenPreview && _curveMode == _CurveOverlayMode.none) {
      if (e.kind == PointerDeviceKind.mouse) {
        _lastMousePos = null;
        _lastMouseButtons = 0;
        return;
      }
      _touchPointers.remove(e.pointer);
      if (_touchPointers.length < 2) {
        _prevTouchDist = null;
        _prevTouchMidpoint = null;
      }
      return;
    }

    // Handle polygon vertex tap / double-tap delete / drag end & edge tap insert
    final activePoly = _activePolygonCutout();
    if (activePoly != null) {
      _vertexLoupeNotifier.value = null;
      if (_draggingPolyVertexIdx != null) {
        final vIdx = _draggingPolyVertexIdx!;
        final wasDragged = _polyVertexDragged;
        _draggingPolyVertexIdx = null;
        _polyDragStartLocal = null;
        _polyVertexDragged = false;
        if (!wasDragged && e is PointerUpEvent) {
          final group = activePoly.group;
          final mask = activePoly.mask;
          if (vIdx >= 0 && vIdx < mask.vertices.length) {
            final now = DateTime.now();
            final isDoubleTap = _lastTappedVertexIdx == vIdx &&
                _lastTappedVertexTime != null &&
                now.difference(_lastTappedVertexTime!).inMilliseconds < 320;
            if (isDoubleTap) {
              _lastTappedVertexIdx = null;
              _lastTappedVertexTime = null;
              _pendingGestureUndoSnapshot = null;
              if (mask.vertices.length > 3) {
                // Pop the first tap's smooth-toggle snapshot so Undo restores the original vertex state
                final origSnap = _vertexFirstTapUndoSnap;
                _vertexFirstTapUndoSnap = null;
                if (origSnap != null && _undoStack.isNotEmpty) {
                  _undoStack.removeLast();
                }
                final nextVerts = List<RePolygonVertex>.from(mask.vertices)..removeAt(vIdx);
                _pushUndoSnapshot(origSnap);
                _applyPolygonVerticesUpdate(group.id, mask.id, nextVerts);
              } else {
                _vertexFirstTapUndoSnap = null;
              }
            } else {
              _lastTappedVertexIdx = vIdx;
              _lastTappedVertexTime = now;
              _vertexFirstTapUndoSnap = _pendingGestureUndoSnapshot ??
                  (project: _project, activePlateId: _activePlateId, activeGroupId: _activeGroupId);
              _pendingGestureUndoSnapshot = null;
              final nextVerts = List<RePolygonVertex>.from(mask.vertices);
              nextVerts[vIdx] = nextVerts[vIdx].copyWith(smooth: !nextVerts[vIdx].smooth);
              _applyPolygonVerticesUpdate(group.id, mask.id, nextVerts, pushUndo: true);
            }
          }
        } else {
          // Vertex drag ended: commit to undo stack
          final snap = _pendingGestureUndoSnapshot;
          _pendingGestureUndoSnapshot = null;
          if (snap != null && !identical(snap.project, _project)) {
            _pushUndoSnapshot(snap);
          }
        }
        if (e.kind == PointerDeviceKind.mouse) {
          _lastMousePos = null;
          _lastMouseButtons = 0;
        } else {
          _touchPointers.remove(e.pointer);
        }
        return;
      }

      if (_pendingPolyEdgeInsert != null) {
        final ins = _pendingPolyEdgeInsert!;
        _pendingPolyEdgeInsert = null;
        _polyDragStartLocal = null;
        _pendingGestureUndoSnapshot = null;
        if (e is PointerUpEvent) {
          final group = activePoly.group;
          final mask = activePoly.mask;
          final nextVerts = List<RePolygonVertex>.from(mask.vertices);
          final insertIdx = (ins.edgeAfterIdx + 1).clamp(0, nextVerts.length);
          nextVerts.insert(insertIdx, RePolygonVertex(x: ins.nx, y: ins.ny));
          _applyPolygonVerticesUpdate(group.id, mask.id, nextVerts, pushUndo: true);
        }
        if (e.kind == PointerDeviceKind.mouse) {
          _lastMousePos = null;
          _lastMouseButtons = 0;
        } else {
          _touchPointers.remove(e.pointer);
        }
        return;
      }
    }

    if (e.kind == PointerDeviceKind.mouse) {
      _lastMousePos = null;
      _prevMouseAngle = null;
      _prevMouseDist = null;
      _lastMouseButtons = 0;
      if (_pendingGestureUndoSnapshot != null && e.buttons == 0) {
        final snap = _pendingGestureUndoSnapshot!;
        _pendingGestureUndoSnapshot = null;
        if (!identical(snap.project, _project)) {
          _pushUndoSnapshot(snap);
        }
      }
      return;
    }
    _touchPointers.remove(e.pointer);
    if (_touchPointers.length < 2) {
      _prevTouchDist = null;
      _prevTouchAngle = null;
      _prevTouchMidpoint = null;
    }
    if (_pendingGestureUndoSnapshot != null && _touchPointers.isEmpty && (e.buttons == 0)) {
      final snap = _pendingGestureUndoSnapshot!;
      _pendingGestureUndoSnapshot = null;
      if (!identical(snap.project, _project)) {
        _pushUndoSnapshot(snap);
      }
    }
  }

  // ── UI Build ──

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final mq = MediaQuery.of(context);
    final isPortrait = mq.size.height > mq.size.width;
    final isCurveOpen = _curveMode != _CurveOverlayMode.none;
    final hideSidePanel = _fullscreenPreview || isCurveOpen;

    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) {
          if (isCurveOpen) {
            _cancelCurveEdit();
          } else {
            unawaited(_handleFinishEditing());
          }
        }
      },
      child: CallbackShortcuts(
        bindings: <ShortcutActivator, VoidCallback>{
          const SingleActivator(LogicalKeyboardKey.keyZ, control: true): () => unawaited(_handleUndo()),
          const SingleActivator(LogicalKeyboardKey.keyY, control: true): () => unawaited(_handleRedo()),
          const SingleActivator(LogicalKeyboardKey.keyZ, control: true, shift: true): () => unawaited(_handleRedo()),
        },
        child: Focus(
          autofocus: true,
          child: Scaffold(
        body: SafeArea(
          child: BrushedMetalSurface(
            child: LayoutBuilder(
            builder: (context, constraints) {
              final previewArea = Expanded(child: _buildPreviewArea(l10n));
              final editingPanel = Offstage(
                offstage: hideSidePanel,
                child: isPortrait
                    ? SizedBox(
                        height: math.min(360.0, constraints.maxHeight * 0.62),
                        child: DecoratedBox(
                          decoration: BoxDecoration(
                            border: Border(top: BorderSide(color: theme.dividerColor)),
                          ),
                          child: Row(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: [
                              Expanded(child: _buildControlPanel(l10n)),
                              VerticalDivider(width: 1, color: theme.dividerColor),
                              _buildVerticalMenuBar(l10n, theme),
                            ],
                          ),
                        ),
                      )
                    : SizedBox(
                        width: 360,
                        child: DecoratedBox(
                          decoration: BoxDecoration(
                            border: Border(left: BorderSide(color: theme.dividerColor)),
                          ),
                          child: Column(
                            children: [
                              _buildTopMenuBar(l10n, theme),
                              Divider(height: 1, color: theme.dividerColor),
                              Expanded(child: _buildControlPanel(l10n)),
                            ],
                          ),
                        ),
                      ),
              );

              return Stack(
                children: [
                  if (isPortrait)
                    Column(children: [previewArea, editingPanel])
                  else
                    Row(children: [previewArea, editingPanel]),
                  if (isCurveOpen) _buildCurveOverlay(l10n),
                ],
              );
            },
          ),
          ),
        ),
      ),
        ),
      ),
    );
  }

  /// Landscape top bar inside the right-hand editing panel (exact mirror of EditorPage._buildTopMenuBar).
  Widget _buildTopMenuBar(AppLocalizations l10n, ThemeData theme) {
    return Container(
      height: 46,
      padding: const EdgeInsets.symmetric(horizontal: 8),
      child: Row(
        children: [
          Expanded(
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 6),
              child: Text(
                _project.name,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: theme.textTheme.bodyMedium?.copyWith(
                  fontSize: 12.5,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
          ),
          const SizedBox(width: 2),
          if (!Platform.isWindows)
            IconButton(
              key: const ValueKey<String>('re_assist_camera_btn'),
              tooltip: l10n.doubleExposureAssistCamera,
              visualDensity: VisualDensity.compact,
              icon: const Icon(Icons.photo_camera_outlined, size: 19),
              onPressed: _handleAssistCamera,
            ),
          IconButton(
            key: const ValueKey<String>('re_group_btn'),
            tooltip: l10n.rawEngineerGroup,
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.crop_square_rounded, size: 20),
            onPressed: (_activePlateId == null && _activeGroupId == null && _selectedNodeIds.isEmpty) ? null : _handleGroupAction,
          ),
          IconButton(
            key: const ValueKey<String>('re_export_btn'),
            tooltip: l10n.exportBtn,
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.ios_share_outlined, size: 19),
            onPressed: _isQueuingExport ? null : _handleExportPmdng,
          ),
          IconButton(
            key: const ValueKey<String>('re_finish_btn'),
            tooltip: l10n.finishEditingTitle,
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.radio_button_unchecked, size: 20),
            onPressed: _isQueuingExport ? null : _handleFinishEditing,
          ),
        ],
      ),
    );
  }

  /// Portrait vertical menu strip on the right edge of the bottom editing panel
  /// (exact mirror of EditorPage._buildVerticalMenuBar).
  Widget _buildVerticalMenuBar(AppLocalizations l10n, ThemeData theme) {
    return Container(
      width: 48,
      padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 2),
      child: Column(
        children: [
          Expanded(
            child: Center(
              child: RotatedBox(
                quarterTurns: 1,
                child: Text(
                  _project.name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: theme.textTheme.bodyMedium?.copyWith(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ),
          ),
          const SizedBox(height: 2),
          if (!Platform.isWindows)
            IconButton(
              key: const ValueKey<String>('re_assist_camera_btn'),
              tooltip: l10n.doubleExposureAssistCamera,
              visualDensity: VisualDensity.compact,
              icon: const Icon(Icons.photo_camera_outlined, size: 19),
              onPressed: _handleAssistCamera,
            ),
          IconButton(
            key: const ValueKey<String>('re_group_btn'),
            tooltip: l10n.rawEngineerGroup,
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.crop_square_rounded, size: 20),
            onPressed: (_activePlateId == null && _activeGroupId == null && _selectedNodeIds.isEmpty) ? null : _handleGroupAction,
          ),
          IconButton(
            key: const ValueKey<String>('re_export_btn'),
            tooltip: l10n.exportBtn,
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.ios_share_outlined, size: 19),
            onPressed: _isQueuingExport ? null : _handleExportPmdng,
          ),
          IconButton(
            key: const ValueKey<String>('re_finish_btn'),
            tooltip: l10n.finishEditingTitle,
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.radio_button_unchecked, size: 20),
            onPressed: _isQueuingExport ? null : _handleFinishEditing,
          ),
        ],
      ),
    );
  }

  Widget _buildPreviewArea(AppLocalizations l10n) {
    final activePoly = _activePolygonCutout();
    final displayImage = (_curveMode != _CurveOverlayMode.none && _curveRawPreviewImage != null)
        ? _curveRawPreviewImage
        : _previewImage;
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final undoFg = isDark ? Colors.white : const Color(0xFF262626);
    final undoShadows = isDark
        ? const [
            Shadow(
              color: Colors.black87,
              blurRadius: 6,
              offset: Offset(0, 1),
            ),
          ]
        : const [
            Shadow(
              color: Color(0xAAFFFFFF),
              blurRadius: 5,
              offset: Offset(0, 1),
            ),
          ];
    final mq = MediaQuery.of(context);
    final isPortrait = mq.size.height > mq.size.width;
    final dpr = mq.devicePixelRatio;

    return LayoutBuilder(
        builder: (context, constraints) {
          _previewWidgetSize = constraints.biggest;
          final fitted = _fittedImageRect(_previewWidgetSize);
          final paintCanvas = displayImage != null
              ? AnimatedBuilder(
                  animation: _soloFadeController,
                  builder: (context, _) => CustomPaint(
                    painter: _RePreviewPainter(
                      image: displayImage,
                      soloImage: _soloPreviewImage,
                      soloBlend: _soloFadeController.value,
                      fittedRect: fitted,
                      polygonVertices: activePoly != null
                          ? activePoly.mask.vertices
                          : const <RePolygonVertex>[],
                      polygonScreenPoints: activePoly != null && !fitted.isEmpty
                          ? _polygonScreenPoints(activePoly.group, activePoly.mask, fitted)
                          : const <Offset>[],
                    ),
                  ),
                )
              : Center(
                  child: Text(
                    l10n.rawEngineer,
                    style: const TextStyle(color: Color(0xFF555E6A), fontSize: 13),
                  ),
                );

          final previewChild = _fullscreenPreview
              ? ClipRect(
                  child: Transform(
                    alignment: Alignment.center,
                    transform: Matrix4.identity()
                      ..translateByDouble(_fsOffset.dx, _fsOffset.dy, 0.0, 1.0)
                      ..scaleByDouble(_fsScale, _fsScale, 1.0, 1.0),
                    child: paintCanvas,
                  ),
                )
              : paintCanvas;

          return Stack(
            fit: StackFit.expand,
            children: [
              Listener(
                behavior: HitTestBehavior.opaque,
                onPointerSignal: _onPreviewPointerSignal,
                onPointerDown: _onPreviewPointerDown,
                onPointerMove: _onPreviewPointerMove,
                onPointerUp: _onPreviewPointerUpOrCancel,
                onPointerCancel: _onPreviewPointerUpOrCancel,
                child: _loading
                    ? const Center(
                        child: CircularProgressIndicator(strokeWidth: 2, color: _fluorescentGreen),
                      )
                    : _errorMsg != null
                        ? Center(
                            child: Padding(
                              padding: const EdgeInsets.all(20),
                              child: Text(
                                _errorMsg!,
                                textAlign: TextAlign.center,
                                style: const TextStyle(color: Color(0xFFE5534B), fontSize: 13),
                              ),
                            ),
                          )
                        : previewChild,
              ),
              // 2x crosshair magnifier when dragging a polygon vertex (same position/style as Eyedropper loupe)
              if (activePoly != null && displayImage != null && !fitted.isEmpty)
                Positioned(
                  left: 14,
                  top: isPortrait ? 14 : null,
                  bottom: isPortrait ? null : 14,
                  child: IgnorePointer(
                    child: RepaintBoundary(
                      child: ValueListenableBuilder<({double normX, double normY})?>(
                        valueListenable: _vertexLoupeNotifier,
                        builder: (context, sample, _) {
                          if (sample == null) return const SizedBox.shrink();
                          final displayPxPerImgPx = fitted.width > 0 && displayImage.width > 0
                              ? fitted.width / displayImage.width
                              : 1.0;
                          final loupeScale = displayPxPerImgPx * 2.0;
                          return Container(
                            width: 112,
                            height: 112,
                            decoration: BoxDecoration(
                              shape: BoxShape.circle,
                              boxShadow: [
                                BoxShadow(
                                  color: Colors.black.withValues(alpha: 0.45),
                                  blurRadius: 10,
                                  offset: const Offset(0, 3),
                                ),
                              ],
                            ),
                            child: CustomPaint(
                              painter: _VertexLoupePainter(
                                image: displayImage,
                                normX: sample.normX,
                                normY: sample.normY,
                                loupeScale: loupeScale,
                                dpr: dpr,
                                ringColor: _fluorescentGreen,
                              ),
                            ),
                          );
                        },
                      ),
                    ),
                  ),
                ),
              // Fullscreen preview button placed at EditorPage's SBS button position (top-left landscape / bottom-left portrait)
              if (_curveMode == _CurveOverlayMode.none)
                Positioned(
                  left: 12,
                  top: isPortrait ? null : 12,
                  bottom: isPortrait ? 12 : null,
                  child: Tooltip(
                    message: _fullscreenPreview
                        ? (Localizations.localeOf(context).languageCode.startsWith('zh') ? '退出全屏' : 'Exit Fullscreen')
                        : (Localizations.localeOf(context).languageCode.startsWith('zh') ? '全屏预览' : 'Fullscreen Preview'),
                    child: InkWell(
                      key: const ValueKey<String>('re_fullscreen_btn'),
                      onTap: _toggleFullscreenPreview,
                      borderRadius: BorderRadius.circular(8),
                      child: Container(
                        padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
                        decoration: BoxDecoration(
                          color: _fullscreenPreview
                              ? const Color(0xDD1A2D24)
                              : Colors.black.withValues(alpha: 0.55),
                          borderRadius: BorderRadius.circular(8),
                          border: Border.all(
                            color: _fullscreenPreview
                                ? _fluorescentGreen.withValues(alpha: 0.8)
                                : Colors.white24,
                          ),
                        ),
                        child: Icon(
                          _fullscreenPreview ? Icons.fullscreen_exit : Icons.fullscreen,
                          size: 18,
                          color: _fullscreenPreview ? _fluorescentGreen : Colors.white.withValues(alpha: 0.9),
                        ),
                      ),
                    ),
                  ),
                ),
              // Undo / Redo buttons on preview matching EditorPage (top-right landscape / bottom-right portrait)
              if (_curveMode == _CurveOverlayMode.none && !_fullscreenPreview)
                Positioned(
                  right: 12,
                  top: isPortrait ? null : 12,
                  bottom: isPortrait ? 12 : null,
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      IconButton(
                        key: const ValueKey<String>('re_undo_btn'),
                        tooltip: l10n.undo,
                        visualDensity: VisualDensity.compact,
                        style: const ButtonStyle(
                          backgroundColor: WidgetStatePropertyAll(Colors.transparent),
                          surfaceTintColor: WidgetStatePropertyAll(Colors.transparent),
                          shadowColor: WidgetStatePropertyAll(Colors.transparent),
                        ),
                        icon: Icon(
                          Icons.undo,
                          size: 21,
                          color: _canUndo ? undoFg : undoFg.withValues(alpha: 0.32),
                          shadows: undoShadows,
                        ),
                        onPressed: _canUndo ? () => unawaited(_handleUndo()) : null,
                      ),
                      const SizedBox(width: 2),
                      IconButton(
                        key: const ValueKey<String>('re_redo_btn'),
                        tooltip: l10n.redo,
                        visualDensity: VisualDensity.compact,
                        style: const ButtonStyle(
                          backgroundColor: WidgetStatePropertyAll(Colors.transparent),
                          surfaceTintColor: WidgetStatePropertyAll(Colors.transparent),
                          shadowColor: WidgetStatePropertyAll(Colors.transparent),
                        ),
                        icon: Icon(
                          Icons.redo,
                          size: 21,
                          color: _canRedo ? undoFg : undoFg.withValues(alpha: 0.32),
                          shadows: undoShadows,
                        ),
                        onPressed: _canRedo ? () => unawaited(_handleRedo()) : null,
                      ),
                    ],
                  ),
                ),
            ],
          );
        },
    );
  }

  Widget _buildControlPanel(AppLocalizations l10n) {
    return ReNodeList(
        project: _project,
        activePlateId: _activePlateId,
        activeGroupId: _activeGroupId,
        activeMaskId: _activeMaskId,
        selectedNodeIds: _selectedNodeIds,
        onSelectActivePlate: _selectActivePlate,
        onSelectActiveGroup: _selectActiveGroup,
        onResetGroupTransform: _handleResetGroupTransform,
        onToggleLedMultiSelect: _toggleLedMultiSelect,
        onOpenPlateEnergyCurve: _openPlateEnergyCurve,
        onOpenGroupFilterCurve: _openGroupFilterCurve,
        onAddGroupMask: _addMaskToGroup,
        onSelectMask: _selectMask,
        onToggleInvertMask: _toggleInvertMask,
        onResetMask: _resetMask,
        onUpdateMask: _updateMaskInGroup,
        onDeleteMask: _deleteMaskFromGroup,
        onUpdateGroupMaskStrength: _updateGroupMaskStrength,
        onDuplicatePlate: (id) => unawaited(_handleDuplicatePlate(id)),
        onDuplicateGroup: (id) => unawaited(_handleDuplicateGroup(id)),
        onDeletePlate: _handleDeletePlate,
        onUngroup: _handleUngroup,
        onMoveToSlot: _handleMoveToSlot,
        onResetPlateTransform: _handleResetPlateTransform,
        onTogglePlateEnabled: _handleTogglePlateEnabled,
        onLongPressPlateEyeStart: _handleLongPressPlateEyeStart,
        onLongPressPlateEyeEnd: _handleLongPressPlateEyeEnd,
        onToggleGroupEnabled: _handleToggleGroupEnabled,
        onLongPressGroupEyeStart: _handleLongPressGroupEyeStart,
        onLongPressGroupEyeEnd: _handleLongPressGroupEyeEnd,
        previewUpToPlateId: _previewUpToPlateId,
        plateThumbnails: _plateThumbnails,
      );
  }

  /// Bottom-right transparent floating curve editor (exact mirror of EditorPage's FloatingCurveOverlay).
  Widget _buildCurveOverlay(AppLocalizations l10n) {
    final isPlate = _curveMode == _CurveOverlayMode.plateEnergy;
    final plate = isPlate && _curveTargetId != null ? _project.findPlate(_curveTargetId!) : null;
    final group = !isPlate && _curveTargetId != null ? _project.findGroup(_curveTargetId!) : null;
    final initialCurve = isPlate
        ? (plate?.energyCurve ?? defaultReEnergyCurve())
        : (group?.absorptionCurve ?? defaultReAbsorptionCurve());
    final defaultCurve = isPlate ? defaultReEnergyCurve() : defaultReAbsorptionCurve();
    final title = isPlate
        ? '${plate?.name ?? ''} · ${l10n.rawEngineerEnergyCurve}'
        : '${group?.name ?? ''} · ${l10n.rawEngineerGroupFilter}';

    return Positioned(
      right: 16,
      bottom: 16,
      child: FloatingCurveOverlay(
        key: ValueKey<String>('re_floating_curve_${_curveMode.name}_${_curveTargetId ?? ''}'),
        title: title,
        initialCurve: initialCurve,
        defaultCurve: defaultCurve,
        axisKind: isPlate ? CurveAxisKind.rawEngineerEnergy32 : CurveAxisKind.wavelengthAbsorb,
        onDynamicRangeStopsChanged: null,
        onLiveChanged: _scheduleCurveRawRender,
        onConfirm: (c) => unawaited(_confirmCurveEdit(c)),
        onCancel: _cancelCurveEdit,
      ),
    );
  }
}

class _ReMat2D {
  const _ReMat2D(this.a, this.b, this.tx, this.c, this.d, this.ty);

  static const _ReMat2D identity = _ReMat2D(1, 0, 0, 0, 1, 0);

  final double a, b, tx, c, d, ty;

  double get det => a * d - b * c;

  Offset apply(Offset p) => Offset(a * p.dx + b * p.dy + tx, c * p.dx + d * p.dy + ty);

  Offset applyDelta(Offset dlt) => Offset(a * dlt.dx + b * dlt.dy, c * dlt.dx + d * dlt.dy);

  _ReMat2D then(_ReMat2D inner) => _ReMat2D(
        inner.a * a + inner.b * c,
        inner.a * b + inner.b * d,
        inner.a * tx + inner.b * ty + inner.tx,
        inner.c * a + inner.d * c,
        inner.c * b + inner.d * d,
        inner.c * tx + inner.d * ty + inner.ty,
      );

  _ReMat2D invert() {
    final dt = det;
    if (dt.abs() < 1e-10) return identity;
    final inv = 1.0 / dt;
    final na = d * inv;
    final nb = -b * inv;
    final nc = -c * inv;
    final nd = a * inv;
    return _ReMat2D(na, nb, -(na * tx + nb * ty), nc, nd, -(nc * tx + nd * ty));
  }

  static _ReMat2D inverseFromTransform(
    double cw,
    double ch,
    double offsetX,
    double offsetY,
    double scale,
    double rotationDeg,
    bool flipX,
  ) {
    final s = scale.isFinite ? scale.clamp(0.05, 16.0) : 1.0;
    final invS = 1.0 / s;
    final ox = offsetX.isFinite ? offsetX : 0.0;
    final oy = offsetY.isFinite ? offsetY : 0.0;
    final rad = (rotationDeg.isFinite ? rotationDeg : 0.0) * math.pi / 180.0;
    final cosT = math.cos(rad);
    final sinT = math.sin(rad);
    final cx = cw * (0.5 + ox);
    final cy = ch * (0.5 + oy);
    final fx = flipX ? -1.0 : 1.0;
    final a = fx * cosT * invS;
    final b = fx * sinT * invS;
    final tx = cw * 0.5 - (a * cx + b * cy);
    final c = -sinT * invS;
    final d = cosT * invS;
    final ty = ch * 0.5 - (c * cx + d * cy);
    return _ReMat2D(a, b, tx, c, d, ty);
  }
}

({List<Offset> hIn, List<Offset> hOut}) _computePolygonHandles(
  List<RePolygonVertex> verts,
  List<Offset> screenPts,
) {
  final n = screenPts.length;
  final hIn = List<Offset>.filled(n, Offset.zero);
  final hOut = List<Offset>.filled(n, Offset.zero);
  for (int i = 0; i < n; i++) {
    final pCurr = screenPts[i];
    if (!verts[i].smooth) {
      hIn[i] = pCurr;
      hOut[i] = pCurr;
      continue;
    }
    final pPrev = screenPts[(i + n - 1) % n];
    final pNext = screenPts[(i + 1) % n];
    final tx = pNext.dx - pPrev.dx;
    final ty = pNext.dy - pPrev.dy;
    final tlen = math.sqrt(tx * tx + ty * ty);
    if (tlen > 1e-6) {
      final ux = tx / tlen;
      final uy = ty / tlen;
      final dPrev = (pCurr - pPrev).distance;
      final dNext = (pNext - pCurr).distance;
      final lenIn = math.min(tlen / 6.0, 0.4 * dPrev);
      final lenOut = math.min(tlen / 6.0, 0.4 * dNext);
      hIn[i] = Offset(pCurr.dx - ux * lenIn, pCurr.dy - uy * lenIn);
      hOut[i] = Offset(pCurr.dx + ux * lenOut, pCurr.dy + uy * lenOut);
    } else {
      hIn[i] = pCurr;
      hOut[i] = pCurr;
    }
  }
  return (hIn: hIn, hOut: hOut);
}

class _RePreviewPainter extends CustomPainter {
  const _RePreviewPainter({
    required this.image,
    this.soloImage,
    this.soloBlend = 0.0,
    required this.fittedRect,
    required this.polygonVertices,
    required this.polygonScreenPoints,
  });

  final ui.Image image;
  final ui.Image? soloImage;
  final double soloBlend;
  final Rect fittedRect;
  final List<RePolygonVertex> polygonVertices;
  final List<Offset> polygonScreenPoints;

  @override
  void paint(Canvas canvas, Size size) {
    if (fittedRect.isEmpty) return;
    // Pure black canvas strictly inside fittedRect (zero glow); surrounding workspace shows BrushedMetalSurface
    canvas.drawRect(fittedRect, Paint()..color = Colors.black);
    final src = Rect.fromLTWH(0, 0, image.width.toDouble(), image.height.toDouble());
    final blend = (soloImage != null) ? soloBlend.clamp(0.0, 1.0) : 0.0;
    if (blend <= 0.001) {
      canvas.drawImageRect(
        image,
        src,
        fittedRect,
        Paint()..filterQuality = FilterQuality.medium,
      );
    } else {
      if (blend < 0.999) {
        canvas.drawImageRect(
          image,
          src,
          fittedRect,
          Paint()
            ..filterQuality = FilterQuality.medium
            ..color = Color.fromRGBO(255, 255, 255, 1.0 - blend),
        );
      }
      final sSrc = Rect.fromLTWH(0, 0, soloImage!.width.toDouble(), soloImage!.height.toDouble());
      canvas.drawImageRect(
        soloImage!,
        sSrc,
        fittedRect,
        Paint()
          ..filterQuality = FilterQuality.medium
          ..color = Color.fromRGBO(255, 255, 255, blend),
      );
    }

    // Draw clean polygon path & uniform vertex handles when a cutout row is selected
    if (polygonVertices.length >= 3 && polygonScreenPoints.length == polygonVertices.length) {
      final n = polygonScreenPoints.length;
      final handles = _computePolygonHandles(polygonVertices, polygonScreenPoints);
      final path = Path()..moveTo(polygonScreenPoints[0].dx, polygonScreenPoints[0].dy);
      for (int i = 0; i < n; i++) {
        final j = (i + 1) % n;
        if (!polygonVertices[i].smooth && !polygonVertices[j].smooth) {
          path.lineTo(polygonScreenPoints[j].dx, polygonScreenPoints[j].dy);
        } else {
          final p1 = handles.hOut[i];
          final p2 = handles.hIn[j];
          final p3 = polygonScreenPoints[j];
          path.cubicTo(p1.dx, p1.dy, p2.dx, p2.dy, p3.dx, p3.dy);
        }
      }
      path.close();

      // Subtle dark casing + crisp white contour line (matches curve tool look, no green/red tint)
      canvas.drawPath(
        path,
        Paint()
          ..color = Colors.black.withValues(alpha: 0.65)
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2.6,
      );
      canvas.drawPath(
        path,
        Paint()
          ..color = Colors.white.withValues(alpha: 0.92)
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.25,
      );

      // Uniform circular vertex handles (identical appearance for corner & smooth vertices)
      final dotFill = Paint()
        ..color = Colors.white
        ..style = PaintingStyle.fill;
      final dotStroke = Paint()
        ..color = Colors.black.withValues(alpha: 0.85)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.6;
      for (final pt in polygonScreenPoints) {
        canvas.drawCircle(pt, 5.2, dotFill);
        canvas.drawCircle(pt, 5.2, dotStroke);
      }
    }
  }

  @override
  bool shouldRepaint(covariant _RePreviewPainter oldDelegate) =>
      oldDelegate.image != image ||
      oldDelegate.soloImage != soloImage ||
      oldDelegate.soloBlend != soloBlend ||
      oldDelegate.fittedRect != fittedRect ||
      oldDelegate.polygonVertices != polygonVertices ||
      oldDelegate.polygonScreenPoints != polygonScreenPoints;
}

class _VertexLoupePainter extends CustomPainter {
  const _VertexLoupePainter({
    required this.image,
    required this.normX,
    required this.normY,
    required this.loupeScale,
    required this.dpr,
    required this.ringColor,
  });

  final ui.Image image;
  final double normX;
  final double normY;
  final double loupeScale;
  final double dpr;
  final Color ringColor;

  @override
  void paint(Canvas canvas, Size size) {
    final radius = math.min(size.width, size.height) * 0.5;
    final center = Offset(size.width * 0.5, size.height * 0.5);
    final clipPath = Path()..addOval(Rect.fromCircle(center: center, radius: radius - 1.5));

    canvas.save();
    canvas.clipPath(clipPath);
    canvas.drawRect(Offset.zero & size, Paint()..color = const Color(0xFF101010));

    final effScale = math.max(loupeScale, 0.25);
    final imgCenterX = normX.clamp(0.0, 1.0) * image.width;
    final imgCenterY = normY.clamp(0.0, 1.0) * image.height;
    final halfSrcW = (size.width * 0.5) / effScale;
    final halfSrcH = (size.height * 0.5) / effScale;

    final srcRect = Rect.fromLTRB(
      imgCenterX - halfSrcW,
      imgCenterY - halfSrcH,
      imgCenterX + halfSrcW,
      imgCenterY + halfSrcH,
    );
    canvas.drawImageRect(
      image,
      srcRect,
      Offset.zero & size,
      Paint()..filterQuality = FilterQuality.none,
    );

    final px1 = 1.0 / math.max(dpr, 1.0);
    final darkCross = Paint()
      ..color = Colors.black.withValues(alpha: 0.65)
      ..strokeWidth = px1 * 3.0;
    final lightCross = Paint()
      ..color = Colors.white.withValues(alpha: 0.92)
      ..strokeWidth = px1;

    canvas.drawLine(Offset(0, center.dy), Offset(size.width, center.dy), darkCross);
    canvas.drawLine(Offset(center.dx, 0), Offset(center.dx, size.height), darkCross);
    canvas.drawLine(Offset(0, center.dy), Offset(size.width, center.dy), lightCross);
    canvas.drawLine(Offset(center.dx, 0), Offset(center.dx, size.height), lightCross);
    canvas.restore();

    canvas.drawCircle(
      center,
      radius - 1.8,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3.2
        ..color = ringColor,
    );
  }

  @override
  bool shouldRepaint(covariant _VertexLoupePainter oldDelegate) =>
      oldDelegate.image != image ||
      oldDelegate.normX != normX ||
      oldDelegate.normY != normY ||
      oldDelegate.loupeScale != loupeScale ||
      oldDelegate.ringColor != ringColor ||
      oldDelegate.dpr != dpr;
}

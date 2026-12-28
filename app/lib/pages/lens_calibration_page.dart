import 'dart:async';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../services/camera_auto_calibrator.dart';
import '../services/camera_bridge.dart';
import '../services/camera_lens_calibration_store.dart';
import '../services/storage_service.dart';
import '../widgets/brushed_metal_surface.dart';
import '../widgets/glow_assets.dart';
import '../widgets/tactile_ruler_slider.dart';
import 'camera_page.dart';

enum _CalibParamPanel {
  none,
  aspect,
  shutter,
  ev,
}

class LensCalibrationPage extends StatefulWidget {
  const LensCalibrationPage({
    super.key,
    this.enableNativeCamera = true,
    this.initialCandidates,
    this.initialSlots,
    this.storeOverrideFile,
  });

  final bool enableNativeCamera;
  final List<RawCameraCandidate>? initialCandidates;
  final List<CustomLensSlot>? initialSlots;
  final File? storeOverrideFile;

  /// Strips synthetic candidate suffixes (`:phys`, `@phys_4_raw`, `@zoom_tele`, `_jpg`)
  /// so CameraManager.getCameraCharacteristics() only ever receives a real device ID.
  static String sanitizeOpenCameraId(String rawId) {
    var clean = rawId.trim().split(':').first.split('@').first;
    if (clean.endsWith('_jpg')) {
      clean = clean.substring(0, clean.length - 4);
    } else if (clean.endsWith('_raw')) {
      clean = clean.substring(0, clean.length - 4);
    }
    return clean;
  }

  @override
  State<LensCalibrationPage> createState() => _LensCalibrationPageState();
}

class _LensCalibrationPageState extends State<LensCalibrationPage> with WidgetsBindingObserver {
  static const double _paramBarHeight = 36.0;

  CameraSessionInfo? _session;
  bool _testing = false;
  bool _runningAutoFix = false;
  bool _autoCancelRequested = false;
  double _autoProgress = 0.0;
  String? _debugStatusText;
  bool _loading = true;
  bool _pausedByLifecycle = false;
  bool _closedBeforePop = false;
  bool _exiting = false;

  CameraAspectOption _aspect = CameraAspectOption.r3x4;
  _CalibParamPanel _activeParamPanel = _CalibParamPanel.none;
  int? _manualShutterNs;
  int? _shutterAnchorNs;
  double _shutterOffsetStops = 0.0;
  int _liveExposureNs = 10000000;
  int _evSteps = 0;

  List<RawCameraCandidate> _candidates = const [];
  List<CustomLensSlot> _slots = [];
  int _selectedSlotIndex = 0;
  int _testGeneration = 0;

  bool get _isZh => Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    CameraBridge.instance.onExposureTelemetry = _handleExposureTelemetry;
    _initCalibration();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    if (CameraPage.shouldCloseCameraForLifecycle(state)) {
      if (!_pausedByLifecycle) {
        _pausedByLifecycle = true;
        unawaited(CameraBridge.instance.closeCamera());
      }
    } else if (state == AppLifecycleState.resumed && _pausedByLifecycle) {
      _pausedByLifecycle = false;
      final slot = _selectedSlot;
      if (slot != null) {
        unawaited(_testSlotSafely(slot));
      }
    }
  }

  Future<void> _closeAndPop() async {
    if (_exiting) return;
    _exiting = true;
    _autoCancelRequested = true;
    _testGeneration++;
    if (widget.enableNativeCamera && Platform.isAndroid && !_closedBeforePop) {
      _closedBeforePop = true;
      try {
        await CameraBridge.instance.closeCamera();
      } catch (_) {}
    }
    if (mounted) {
      Navigator.of(context).pop();
    }
  }

  @override
  void dispose() {
    _autoCancelRequested = true;
    _testGeneration++;
    WidgetsBinding.instance.removeObserver(this);
    if (CameraBridge.instance.onExposureTelemetry == _handleExposureTelemetry) {
      CameraBridge.instance.onExposureTelemetry = null;
    }
    if (widget.enableNativeCamera && Platform.isAndroid && !_closedBeforePop) {
      // Only close if our own calibration session is still the active native generation,
      // preventing route exit transition dispose() from killing CameraPage's reopened session.
      final gen = _session?.sessionGeneration;
      if (gen != null && gen > 0) {
        unawaited(CameraBridge.instance.closeCamera(expectedGeneration: gen));
      }
    }
    super.dispose();
  }

  void _handleExposureTelemetry(int exposureNs, int iso) {
    if (!mounted || exposureNs <= 0 || exposureNs == _liveExposureNs) return;
    setState(() => _liveExposureNs = exposureNs);
  }

  CustomLensSlot? get _selectedSlot {
    if (_slots.isEmpty) return null;
    final idx = _selectedSlotIndex.clamp(0, _slots.length - 1);
    return _slots[idx];
  }

  List<CustomLensSlot> _buildDefaultSlotsFromCandidates(List<RawCameraCandidate> cands) {
    if (cands.isEmpty) return [];
    final picked = <RawCameraCandidate>[];
    final usedBuckets = <String>{};
    for (final c in cands) {
      final bucket = c.zoomRatio < 0.85
          ? 'uw'
          : (c.zoomRatio <= 1.45 ? 'main' : 'tele_${c.zoomRatio.round()}');
      if (usedBuckets.add(bucket)) {
        picked.add(c);
      }
      if (picked.length >= 4) break;
    }
    if (picked.isEmpty) picked.add(cands.first);
    return [
      for (var i = 0; i < picked.length; i++)
        CustomLensSlot.fromCandidate(
          picked[i],
          id: 'auto_$i',
          label: picked[i].label,
        ),
    ];
  }

  Future<void> _initCalibration() async {
    List<RawCameraCandidate> candidates;
    if (widget.initialCandidates != null) {
      candidates = List<RawCameraCandidate>.from(widget.initialCandidates!);
    } else if (widget.enableNativeCamera && Platform.isAndroid) {
      await CameraBridge.instance.requestPermissions(includeLocation: false);
      candidates = await CameraBridge.instance.listAllCameraCandidates();
    } else {
      candidates = const [];
    }

    List<CustomLensSlot>? saved = widget.initialSlots != null
        ? List<CustomLensSlot>.from(widget.initialSlots!)
        : await CameraLensCalibrationStore.instance.load(
            overrideFile: widget.storeOverrideFile,
          );

    if ((saved == null || saved.isEmpty) && widget.enableNativeCamera && Platform.isAndroid) {
      try {
        await CameraBridge.instance.setCustomLenses(null);
        final info = await CameraBridge.instance.openCamera();
        if (info.lenses.isNotEmpty) {
          saved = info.lenses.map((l) {
            final match = candidates.where((c) => c.candidateId == l.id || c.openCameraId == l.id).firstOrNull;
            if (match != null) {
              return CustomLensSlot.fromCandidate(match, id: l.id, label: l.label);
            }
            final cleanOpenId = LensCalibrationPage.sanitizeOpenCameraId(l.id);
            return CustomLensSlot(
              id: l.id,
              label: l.label,
              candidateId: l.id,
              openCameraId: cleanOpenId,
              focal35mm: 24.0 * l.zoomRatio,
              zoomRatio: l.zoomRatio,
              maxPixels: 12000000,
              supportsRaw: l.supportsRaw,
            );
          }).toList();
          if (mounted) {
            setState(() => _session = info);
          }
        }
      } catch (_) {}
    }

    final initialSlots = (saved != null && saved.isNotEmpty)
        ? saved
        : _buildDefaultSlotsFromCandidates(candidates);

    if (!mounted) return;
    setState(() {
      _candidates = candidates;
      _slots = initialSlots;
      _selectedSlotIndex = 0;
      _loading = false;
    });

    if (_session == null && _slots.isNotEmpty && widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(_testSlotSafely(_slots.first));
    }
  }

  Future<void> _persistSlots() async {
    await CameraLensCalibrationStore.instance.save(
      _slots,
      overrideFile: widget.storeOverrideFile,
    );
    if (widget.enableNativeCamera && Platform.isAndroid) {
      await CameraBridge.instance.setCustomLenses(_slots);
    }
  }

  Future<void> _testSlotSafely(CustomLensSlot slot) async {
    if (!widget.enableNativeCamera || !Platform.isAndroid) return;
    final gen = ++_testGeneration;
    if (mounted) {
      setState(() => _testing = true);
    }
    try {
      final info = await CameraBridge.instance.testOpenCandidate(slot);
      if (!mounted || gen != _testGeneration) return;
      setState(() {
        _session = info; // null => stays black screen safely
        _testing = false;
      });
    } catch (_) {
      if (!mounted || gen != _testGeneration) return;
      setState(() {
        _session = null;
        _testing = false;
      });
    }
  }

  Future<void> _selectSlot(int index) async {
    if (index < 0 || index >= _slots.length) return;
    HapticFeedback.selectionClick();
    setState(() => _selectedSlotIndex = index);
    await _testSlotSafely(_slots[index]);
  }

  Future<void> _bindCandidateToSelected(RawCameraCandidate cand) async {
    HapticFeedback.selectionClick();
    if (_slots.isEmpty) {
      final slot = CustomLensSlot.fromCandidate(cand);
      setState(() {
        _slots = [slot];
        _selectedSlotIndex = 0;
      });
      await _persistSlots();
      await _testSlotSafely(slot);
      return;
    }
    final idx = _selectedSlotIndex.clamp(0, _slots.length - 1);
    final updated = _slots[idx].bindCandidate(cand);
    setState(() {
      _slots[idx] = updated;
    });
    await _persistSlots();
    await _testSlotSafely(updated);
  }

  Future<void> _addSlot() async {
    HapticFeedback.selectionClick();
    final cand = _candidates.isNotEmpty
        ? _candidates.first
        : const RawCameraCandidate(
            candidateId: '0',
            openCameraId: '0',
            focal35mm: 24.0,
            zoomRatio: 1.0,
            maxPixels: 12000000,
            supportsRaw: true,
            isLogical: false,
            isPhysicalSub: false,
            label: '1x',
          );
    final newSlot = CustomLensSlot.fromCandidate(
      cand,
      id: 'slot_${DateTime.now().microsecondsSinceEpoch}',
      label: '${cand.label} (${_slots.length + 1})',
    );
    setState(() {
      _slots.add(newSlot);
      _selectedSlotIndex = _slots.length - 1;
    });
    await _persistSlots();
    await _testSlotSafely(newSlot);
  }

  Future<void> _deleteSelectedSlot() async {
    if (_slots.length <= 1) return;
    HapticFeedback.selectionClick();
    final idx = _selectedSlotIndex.clamp(0, _slots.length - 1);
    setState(() {
      _slots.removeAt(idx);
      _selectedSlotIndex = idx.clamp(0, _slots.length - 1);
    });
    await _persistSlots();
    final next = _selectedSlot;
    if (next != null) {
      await _testSlotSafely(next);
    }
  }

  Future<void> _moveSelectedSlot(int delta) async {
    final idx = _selectedSlotIndex;
    final nextIdx = idx + delta;
    if (nextIdx < 0 || nextIdx >= _slots.length) return;
    HapticFeedback.selectionClick();
    setState(() {
      final item = _slots.removeAt(idx);
      _slots.insert(nextIdx, item);
      _selectedSlotIndex = nextIdx;
    });
    await _persistSlots();
  }

  Future<void> _renameSelectedSlot() async {
    final slot = _selectedSlot;
    if (slot == null) return;
    final ctrl = TextEditingController(text: slot.label);
    final renamed = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(_isZh ? '重命名镜头' : 'Rename Lens'),
        content: TextField(
          key: const ValueKey<String>('lens_calib_rename_input'),
          controller: ctrl,
          autofocus: true,
          maxLength: 16,
          decoration: InputDecoration(
            hintText: _isZh ? '例如 0.6x / 1x / 3x / 5x' : 'e.g. 0.6x / 1x / 3x',
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: Text(_isZh ? '取消' : 'Cancel'),
          ),
          FilledButton(
            key: const ValueKey<String>('lens_calib_rename_confirm'),
            onPressed: () => Navigator.of(ctx).pop(ctrl.text.trim()),
            child: Text(_isZh ? '确定' : 'Save'),
          ),
        ],
      ),
    );
    if (renamed == null || renamed.isEmpty || !mounted) return;
    setState(() {
      _slots[_selectedSlotIndex] = slot.copyWith(label: renamed);
    });
    await _persistSlots();
  }

  Future<void> _runFullAutoOptimization() async {
    if (_runningAutoFix) return;
    HapticFeedback.mediumImpact();
    setState(() {
      _runningAutoFix = true;
      _autoCancelRequested = false;
      _autoProgress = 0.04;
      _debugStatusText = _isZh ? '阶段 1/3：正在体检本机环境...' : 'Stage 1/3: Auditing environment...';
    });

    final originalIndex = _selectedSlotIndex;
    final reportBuf = StringBuffer();
    final recommendedSlots = <CustomLensSlot>[];
    final summaryRows = <Map<String, dynamic>>[];
    final debugBundlePaths = <String>[];
    var debugDiagJson = '';

    try {
      if (widget.enableNativeCamera && Platform.isAndroid) {
        final candidates = _candidates.isNotEmpty
            ? List<RawCameraCandidate>.from(_candidates)
            : await CameraBridge.instance.listAllCameraCandidates();
        if (mounted && _candidates.isEmpty && candidates.isNotEmpty) {
          setState(() => _candidates = candidates);
        }

        final calibRes = await CameraAutoCalibrator.run(
          isZh: _isZh,
          isCancelled: () => _autoCancelRequested || !mounted,
          onProgress: (p, msg) {
            if (!mounted) return;
            setState(() {
              _autoProgress = p.clamp(0.04, 0.99);
              _debugStatusText = msg;
            });
          },
          initialCandidates: candidates.isNotEmpty ? candidates : null,
          existingSlots: _slots,
          autoApply: false,
          keepDebugBundle: false,
          settleDelay: const Duration(milliseconds: 550),
        );
        recommendedSlots.addAll(calibRes.recommendedSlots);
        summaryRows.addAll(calibRes.summaryRows);
        reportBuf.write(calibRes.report);
        debugBundlePaths.addAll(calibRes.debugBundlePaths);
        debugDiagJson = calibRes.debugDiagJson;
      } else {
        // Non-native / widget-test path
        reportBuf.writeln('=== Photon Meteor Full Auto-Optimization & Diagnostics ===');
        reportBuf.writeln('GeneratedAt: ${DateTime.now().toIso8601String()}');
        reportBuf.writeln();
        final baseSlots = _slots.isNotEmpty
            ? _slots
            : _buildDefaultSlotsFromCandidates(_candidates);
        for (final s in baseSlots) {
          final calibrated = s.copyWith(
            wbGainR: 1.0,
            wbGainB: 1.0,
            exposureBiasEv: 0.0,
            highlightsBias: 0.0,
            shadowsBias: 0.0,
          );
          recommendedSlots.add(calibrated);
          summaryRows.add({
            'label': calibrated.label,
            'candidateId': calibrated.candidateId,
            'ok': true,
            'score': 98,
            'warnings': const <String>[],
            'slot': calibrated,
          });
        }
        reportBuf.writeln('Non-native preview mode: generated ${recommendedSlots.length} simulated calibration slots.');
      }
    } catch (e) {
      reportBuf.writeln('AUTO_OPTIMIZATION_EXCEPTION: $e');
    }

    if (_autoCancelRequested) {
      reportBuf.writeln();
      reportBuf.writeln('STATUS: Cancelled by user during optimization.');
    }

    var fullReport = reportBuf.toString();
    if (debugDiagJson.isNotEmpty) {
      fullReport = '${fullReport.trimRight()}\n\n--- Structured Diagnostics JSON ---\n$debugDiagJson\n';
    }
    if (widget.enableNativeCamera && Platform.isAndroid) {
      final ts = DateTime.now().toIso8601String().replaceAll(RegExp(r'[:.T-]'), '').substring(0, 14);
      final savedNotes = <String>[];
      try {
        // Round 201: Export all diagnostics into a single unified TXT file (no ZIP bundle).
        final saveRes = await CameraBridge.instance.saveDiagnosticsReport(
          report: fullReport,
          fileName: 'pm_camera_debug_$ts.txt',
        );
        if (saveRes?['ok'] == true) {
          final loc = saveRes?['location']?.toString() ??
              'Downloads/PhotonMeteor/${saveRes?['fileName'] ?? 'pm_camera_debug_$ts.txt'}';
          final kb = (((saveRes?['bytes'] as num?)?.toDouble() ?? fullReport.length.toDouble()) / 1024.0)
              .toStringAsFixed(1);
          savedNotes.add('Saved Debug TXT (${kb}KB): $loc');
        } else if (saveRes?['error'] != null) {
          savedNotes.add('Debug TXT export failed: ${saveRes?['error']}');
        }
      } catch (e) {
        savedNotes.add('Debug TXT export exception: $e');
      } finally {
        for (final bp in debugBundlePaths) {
          StorageService.deleteCameraCaptureCacheFile(bp);
        }
      }
      if (savedNotes.isNotEmpty) {
        fullReport = '${savedNotes.join('\n')}\n\n$fullReport';
      }
      if (mounted && originalIndex >= 0 && originalIndex < _slots.length) {
        unawaited(_testSlotSafely(_slots[originalIndex]));
      }
    }

    if (mounted) {
      setState(() {
        _runningAutoFix = false;
        _autoProgress = 0.0;
        _debugStatusText = null;
      });
    }
    if (!mounted || _autoCancelRequested) return;

    final apply = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(_isZh ? '自动优化与诊断结果' : 'Auto-Optimization & Diagnostics'),
        content: SizedBox(
          width: double.maxFinite,
          height: 430,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                _isZh
                    ? '已完成多镜头筛查、实拍比对与环境检测（共 ${recommendedSlots.length} 组）：'
                    : 'Completed lens probing & calibration (${recommendedSlots.length} lenses):',
                style: const TextStyle(fontSize: 12.5, fontWeight: FontWeight.w600),
              ),
              const SizedBox(height: 8),
              ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 155),
                child: ListView.separated(
                  shrinkWrap: true,
                  itemCount: summaryRows.length,
                  separatorBuilder: (_, _) => const SizedBox(height: 6),
                  itemBuilder: (_, idx) {
                    final row = summaryRows[idx];
                    final ok = row['ok'] == true;
                    final score = row['score'] as int? ?? 0;
                    final warns = (row['warnings'] as List<dynamic>).cast<String>();
                    final slot = row['slot'] as CustomLensSlot;
                    final statusColor = !ok
                        ? Colors.redAccent
                        : (warns.isNotEmpty ? Colors.amberAccent : Colors.greenAccent);
                    return Container(
                      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                      decoration: BoxDecoration(
                        color: const Color(0xFF1A1D22),
                        borderRadius: BorderRadius.circular(6),
                        border: Border.all(color: statusColor.withValues(alpha: 0.45), width: 0.8),
                      ),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Row(
                            children: [
                              Expanded(
                                child: Text(
                                  '${slot.label}  (${slot.candidateId})',
                                  style: const TextStyle(
                                    color: Colors.white,
                                    fontSize: 12,
                                    fontWeight: FontWeight.w600,
                                  ),
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                ),
                              ),
                              const SizedBox(width: 6),
                              Flexible(
                                child: Text(
                                  '$score分${warns.isEmpty ? "" : " · ${warns.first}"}',
                                  style: TextStyle(color: statusColor, fontSize: 11),
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  textAlign: TextAlign.right,
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 2),
                          Text(
                            'WB R×${slot.wbGainR.toStringAsFixed(2)} B×${slot.wbGainB.toStringAsFixed(2)} · '
                            'EV ${slot.exposureBiasEv >= 0 ? "+" : ""}${slot.exposureBiasEv.toStringAsFixed(2)} · '
                            'Hi ${slot.highlightsBias >= 0 ? "+" : ""}${slot.highlightsBias.toStringAsFixed(2)} · '
                            'Sh ${slot.shadowsBias >= 0 ? "+" : ""}${slot.shadowsBias.toStringAsFixed(2)}',
                            style: const TextStyle(color: Colors.white70, fontSize: 10.5),
                          ),
                          if (CameraAutoCalibrator.formatCamera2ApiBadges(row, isZh: _isZh).isNotEmpty) ...[
                            const SizedBox(height: 2),
                            Text(
                              CameraAutoCalibrator.formatCamera2ApiBadges(row, isZh: _isZh),
                              style: const TextStyle(color: Color(0xFF93C5FD), fontSize: 10),
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ],
                        ],
                      ),
                    );
                  },
                ),
              ),
              const SizedBox(height: 10),
              Text(
                _isZh ? '完整 Debug 诊断数据：' : 'Full Debug Telemetry:',
                style: const TextStyle(fontSize: 11.5, color: Colors.white70),
              ),
              const SizedBox(height: 4),
              Expanded(
                child: Container(
                  padding: const EdgeInsets.all(8),
                  decoration: BoxDecoration(
                    color: const Color(0xFF101215),
                    borderRadius: BorderRadius.circular(6),
                    border: Border.all(color: Colors.white12),
                  ),
                  child: SingleChildScrollView(
                    child: SelectableText(
                      fullReport,
                      style: const TextStyle(fontFamily: 'monospace', fontSize: 10.5, color: Colors.white70),
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
            key: const ValueKey<String>('lens_calib_debug_copy_btn'),
            onPressed: () async {
              await Clipboard.setData(ClipboardData(text: fullReport));
              if (!mounted) return;
              ScaffoldMessenger.of(context).showSnackBar(
                SnackBar(content: Text(_isZh ? '诊断报告已复制 (${fullReport.length} 字符)' : 'Report copied')),
              );
            },
            child: Text(_isZh ? '复制报告' : 'Copy Debug'),
          ),
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(_isZh ? '仅关闭' : 'Close'),
          ),
          FilledButton(
            key: const ValueKey<String>('lens_calib_apply_fix_btn'),
            onPressed: recommendedSlots.isNotEmpty ? () => Navigator.of(ctx).pop(true) : null,
            child: Text(_isZh ? '应用推荐镜组' : 'Apply & Save'),
          ),
        ],
      ),
    );

    if (apply != true || recommendedSlots.isEmpty || !mounted) return;
    setState(() {
      _slots = recommendedSlots;
      _selectedSlotIndex = 0;
    });
    await _persistSlots();
    if (widget.enableNativeCamera && Platform.isAndroid && _slots.isNotEmpty) {
      unawaited(_testSlotSafely(_slots.first));
    }
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          _isZh
              ? '已应用 ${recommendedSlots.length} 组自动优化镜组与校准参数'
              : 'Applied ${recommendedSlots.length} calibrated lens slots',
        ),
      ),
    );
  }

  Future<void> _clearSelectedCalibration() async {
    final slot = _selectedSlot;
    if (slot == null || !slot.hasCalibrationOverrides) return;
    HapticFeedback.selectionClick();
    setState(() {
      _slots[_selectedSlotIndex] = slot.clearCalibration();
    });
    await _persistSlots();
  }

  String _orientationFixLabel(String mode) {
    switch (mode) {
      case 'flipV':
        return _isZh ? '方向: 上下翻转' : 'Orient: Flip V';
      case 'rotate180':
        return _isZh ? '方向: 旋转180°' : 'Orient: 180°';
      case 'flipH':
        return _isZh ? '方向: 左右翻转' : 'Orient: Flip H';
      default:
        return _isZh ? '方向: 自动' : 'Orient: Auto';
    }
  }

  Future<void> _cycleSelectedOrientationFix() async {
    final slot = _selectedSlot;
    if (slot == null) return;
    const order = ['auto', 'flipV', 'rotate180', 'flipH'];
    final nextIdx = (order.indexOf(slot.orientationFix) + 1) % order.length;
    final updated = slot.copyWith(orientationFix: order[nextIdx]);
    HapticFeedback.selectionClick();
    setState(() {
      _slots[_selectedSlotIndex] = updated;
    });
    await _persistSlots();
    if (widget.enableNativeCamera && Platform.isAndroid) {
      unawaited(_testSlotSafely(updated));
    }
  }

  Future<void> _resetToAutoDefaults() async {
    HapticFeedback.mediumImpact();
    await CameraLensCalibrationStore.instance.reset(
      overrideFile: widget.storeOverrideFile,
    );
    if (widget.enableNativeCamera && Platform.isAndroid) {
      await CameraBridge.instance.setCustomLenses(null);
      try {
        final info = await CameraBridge.instance.openCamera();
        final autoSlots = info.lenses.map((l) {
          final match =
              _candidates.where((c) => c.candidateId == l.id || c.openCameraId == l.id).firstOrNull;
          if (match != null) {
            return CustomLensSlot.fromCandidate(match, id: l.id, label: l.label);
          }
          return CustomLensSlot(
            id: l.id,
            label: l.label,
            candidateId: l.id,
            openCameraId: LensCalibrationPage.sanitizeOpenCameraId(l.id),
            focal35mm: 24.0 * l.zoomRatio,
            zoomRatio: l.zoomRatio,
            maxPixels: 12000000,
            supportsRaw: l.supportsRaw,
          );
        }).toList();
        if (!mounted) return;
        setState(() {
          _session = info;
          _slots = autoSlots.isNotEmpty
              ? autoSlots
              : _buildDefaultSlotsFromCandidates(_candidates);
          _selectedSlotIndex = 0;
        });
        return;
      } catch (_) {}
    }
    if (!mounted) return;
    setState(() {
      _slots = _buildDefaultSlotsFromCandidates(_candidates);
      _selectedSlotIndex = 0;
    });
  }

  String _formatShutter(int? ns) {
    if (ns == null) return 'A';
    final sec = ns / 1e9;
    if (sec >= 0.99) return '${sec.toStringAsFixed(sec >= 10 ? 0 : 1)}s';
    final denom = (1.0 / sec).round().clamp(1, 16000);
    return '1/$denom';
  }

  void _toggleParamPanel(_CalibParamPanel panel) {
    HapticFeedback.selectionClick();
    final nextPanel = _activeParamPanel == panel ? _CalibParamPanel.none : panel;
    final wasShutter = _activeParamPanel == _CalibParamPanel.shutter;
    final willBeShutter = nextPanel == _CalibParamPanel.shutter;

    setState(() {
      _activeParamPanel = nextPanel;
      if (willBeShutter) {
        final minNs = _session?.minExposureNs ?? 100000;
        final maxNs = _session?.maxExposureNs ?? 1000000000;
        final baseNs = (_manualShutterNs != null && _manualShutterNs! > 0)
            ? _manualShutterNs!
            : _liveExposureNs;
        final clampedAnchor = baseNs.clamp(minNs, maxNs);
        _shutterAnchorNs = clampedAnchor;
        _shutterOffsetStops = 0.0;
        _manualShutterNs = clampedAnchor;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(CameraBridge.instance.setManualShutter(clampedAnchor));
        }
      } else if (wasShutter) {
        _manualShutterNs = null;
        _shutterAnchorNs = null;
        _shutterOffsetStops = 0.0;
        if (widget.enableNativeCamera && Platform.isAndroid) {
          unawaited(CameraBridge.instance.setManualShutter(null));
        }
      }
    });
  }

  Widget _buildMainPreview(double previewW, double previewH, double slotH) {
    final session = _session;
    final hasTexture = session != null && session.textureId >= 0;
    return SizedBox(
      key: const ValueKey<String>('lens_calib_main_preview_slot'),
      height: slotH,
      child: Center(
        child: SizedBox(
          key: const ValueKey<String>('lens_calib_main_preview_box'),
          width: previewW,
          height: previewH,
          child: ClipRRect(
            borderRadius: BorderRadius.circular(10),
            child: ColoredBox(
              color: Colors.black,
              child: Stack(
                fit: StackFit.expand,
                children: [
              if (hasTexture)
                FittedBox(
                  fit: BoxFit.cover,
                  child: SizedBox(
                    width: session.previewWidth > session.previewHeight
                        ? session.previewHeight.toDouble()
                        : session.previewWidth.toDouble(),
                    height: session.previewWidth > session.previewHeight
                        ? session.previewWidth.toDouble()
                        : session.previewHeight.toDouble(),
                    child: CameraPage.wrapPreviewWithOrientationFix(
                      orientationFix: _selectedSlot?.orientationFix ?? session.orientationFix,
                      child: Texture(textureId: session.textureId),
                    ),
                  ),
                ),
              if (_testing || _debugStatusText != null)
                Center(
                  child: Container(
                    padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                    decoration: BoxDecoration(
                      color: Colors.black54,
                      borderRadius: BorderRadius.circular(12),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        const SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(strokeWidth: 2, color: Colors.amberAccent),
                        ),
                        if (_debugStatusText != null) ...[
                          const SizedBox(width: 8),
                          Text(
                            _debugStatusText!,
                            style: const TextStyle(color: Colors.white, fontSize: 12),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
              Positioned(
                top: 8,
                left: 8,
                child: Container(
                  padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
                  decoration: BoxDecoration(
                    color: Colors.black54,
                    borderRadius: BorderRadius.circular(12),
                  ),
                  child: Text(
                    _isZh ? '镜头矫正' : 'Lens Calibration',
                    style: const TextStyle(color: Colors.white, fontSize: 11, fontWeight: FontWeight.w600),
                  ),
                ),
              ),
              if (_selectedSlot != null)
                Positioned(
                  bottom: 8,
                  left: 8,
                  right: 8,
                  child: Row(
                    mainAxisAlignment: MainAxisAlignment.center,
                    children: [
                      Flexible(
                        child: Container(
                          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
                          decoration: BoxDecoration(
                            color: Colors.black54,
                            borderRadius: BorderRadius.circular(14),
                          ),
                          child: Text(
                            '${_selectedSlot!.label}  ·  ID ${_selectedSlot!.candidateId}',
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(color: Colors.white, fontSize: 11),
                          ),
                        ),
                      ),
                      const SizedBox(width: 6),
                      InkWell(
                        key: const ValueKey<String>('lens_calib_orientation_fix_btn'),
                        onTap: _cycleSelectedOrientationFix,
                        borderRadius: BorderRadius.circular(14),
                        child: Container(
                          padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
                          decoration: BoxDecoration(
                            color: _selectedSlot!.orientationFix == 'auto'
                                ? Colors.black54
                                : const Color(0xCC1E5E38),
                            borderRadius: BorderRadius.circular(14),
                            border: Border.all(
                              color: _selectedSlot!.orientationFix == 'auto'
                                  ? Colors.white24
                                  : const Color(0xFF4ADE80),
                              width: 0.8,
                            ),
                          ),
                          child: Text(
                            _orientationFixLabel(_selectedSlot!.orientationFix),
                            style: const TextStyle(color: Colors.white, fontSize: 11),
                          ),
                        ),
                      ),
                    ],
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

  Widget _buildParamBar() {
    final evStep = _session?.evStep ?? (1.0 / 3.0);
    final evVal = _evSteps * evStep;
    final evLabel = 'EV ${evVal >= 0 ? '+' : ''}${evVal.toStringAsFixed(1)}';
    final isAutoShutter = _manualShutterNs == null;
    final shutterText = _formatShutter(isAutoShutter ? _liveExposureNs : _manualShutterNs);

    Widget btn({
      required bool active,
      required VoidCallback onTap,
      required Widget child,
    }) {
      return Expanded(
        child: SizedBox(
          height: _paramBarHeight,
          child: InkWell(
            onTap: onTap,
            borderRadius: BorderRadius.circular(6),
            child: Container(
              alignment: Alignment.center,
              decoration: BoxDecoration(
                color: active ? const Color(0xFF2E3238) : const Color(0xFF1A1C20),
                borderRadius: BorderRadius.circular(6),
                border: Border.all(
                  color: active ? Colors.white54 : Colors.white12,
                  width: 0.8,
                ),
              ),
              child: child,
            ),
          ),
        ),
      );
    }

    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Row(
          children: [
            btn(
              active: _activeParamPanel == _CalibParamPanel.aspect,
              onTap: () => _toggleParamPanel(_CalibParamPanel.aspect),
              child: Text(
                _aspect.label,
                style: const TextStyle(color: Colors.white, fontSize: 12),
              ),
            ),
            const SizedBox(width: 6),
            btn(
              active: _activeParamPanel == _CalibParamPanel.shutter,
              onTap: () => _toggleParamPanel(_CalibParamPanel.shutter),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (isAutoShutter) ...[
                    const GlowDotAsset.red(coreSize: 6.0, glowSize: 18.0),
                    const SizedBox(width: 5),
                  ],
                  Text(
                    shutterText,
                    style: const TextStyle(color: Colors.white, fontSize: 12),
                  ),
                ],
              ),
            ),
            const SizedBox(width: 6),
            btn(
              active: _activeParamPanel == _CalibParamPanel.ev,
              onTap: () => _toggleParamPanel(_CalibParamPanel.ev),
              child: Text(
                evLabel,
                style: const TextStyle(color: Colors.white, fontSize: 12),
              ),
            ),
            const SizedBox(width: 6),
            btn(
              active: false,
              onTap: () => unawaited(_closeAndPop()),
              child: const Icon(Icons.close, color: Colors.white70, size: 18),
            ),
          ],
        ),
        if (_activeParamPanel != _CalibParamPanel.none) ...[
          const SizedBox(height: 6),
          _buildExpandedParamPanel(),
        ],
      ],
    );
  }

  Widget _buildExpandedParamPanel() {
    switch (_activeParamPanel) {
      case _CalibParamPanel.aspect:
        return SizedBox(
          height: 36,
          child: Row(
            children: [
              for (final opt in CameraAspectOption.values)
                Expanded(
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 2),
                    child: InkWell(
                      onTap: () => setState(() => _aspect = opt),
                      borderRadius: BorderRadius.circular(6),
                      child: Container(
                        alignment: Alignment.center,
                        decoration: BoxDecoration(
                          color: _aspect == opt ? Colors.white24 : const Color(0xFF1A1C20),
                          borderRadius: BorderRadius.circular(6),
                        ),
                        child: Text(
                          opt.label,
                          style: const TextStyle(color: Colors.white, fontSize: 12),
                        ),
                      ),
                    ),
                  ),
                ),
            ],
          ),
        );
      case _CalibParamPanel.shutter:
        final minNs = _session?.minExposureNs ?? 100000;
        final maxNs = _session?.maxExposureNs ?? 1000000000;
        final anchorNs = (_shutterAnchorNs ?? _liveExposureNs).clamp(minNs, maxNs);
        void applyShutterStops(double stops) {
          final clampedStops = stops.clamp(-8.0, 8.0).toDouble();
          final rawNs = (anchorNs * math.pow(2.0, clampedStops)).round();
          final nextManualNs = rawNs.clamp(minNs, maxNs);
          setState(() {
            _shutterOffsetStops = clampedStops;
            _manualShutterNs = nextManualNs;
          });
          if (widget.enableNativeCamera && Platform.isAndroid) {
            unawaited(CameraBridge.instance.setManualShutter(nextManualNs));
          }
        }
        return SizedBox(
          height: _paramBarHeight,
          child: TactileRulerSlider(
            key: const ValueKey<String>('lens_calib_shutter_slider'),
            label: 'S',
            value: _shutterOffsetStops,
            min: -8.0,
            max: 8.0,
            defaultValue: 0.0,
            precision: 1,
            divisions: 48,
            showHeader: false,
            showCenterMarker: true,
            horizontalPadding: 10.0,
            trackHeight: _paramBarHeight,
            onChanged: applyShutterStops,
            onChangeEnd: applyShutterStops,
          ),
        );
      case _CalibParamPanel.ev:
        final minSteps = _session?.minEvSteps ?? -12;
        final maxSteps = _session?.maxEvSteps ?? 12;
        final evStep = _session?.evStep ?? (1.0 / 3.0);
        void applyEv(double val) {
          final next = (val / evStep).round().clamp(minSteps, maxSteps);
          if (next != _evSteps) {
            setState(() => _evSteps = next);
            if (widget.enableNativeCamera && Platform.isAndroid) {
              unawaited(CameraBridge.instance.setExposureCompensation(next));
            }
          }
        }
        return SizedBox(
          height: _paramBarHeight,
          child: TactileRulerSlider(
            label: 'EV',
            value: _evSteps * evStep,
            min: minSteps * evStep,
            max: maxSteps * evStep,
            defaultValue: 0.0,
            precision: 1,
            divisions: (maxSteps - minSteps) > 0 ? (maxSteps - minSteps) : 1,
            showHeader: false,
            showCenterMarker: true,
            trackGradientColors: null,
            horizontalPadding: 10.0,
            trackHeight: _paramBarHeight - 4.0,
            onChanged: applyEv,
            onChangeEnd: applyEv,
          ),
        );
      case _CalibParamPanel.none:
        return const SizedBox.shrink();
    }
  }

  Widget _buildBottomCalibrationSplit() {
    final selectedSlot = _selectedSlot;
    return Row(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        // Left: Current lens slots list (add, delete, reorder, rename, reset)
        Expanded(
          flex: 5,
          child: Container(
            decoration: BoxDecoration(
              color: const Color(0xFF141619),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: Colors.white12, width: 0.8),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                  child: Row(
                    children: [
                      Expanded(
                        child: Text(
                          _isZh ? '当前镜头' : 'Active Lenses',
                          style: const TextStyle(
                            color: Colors.white,
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                          ),
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      IconButton(
                        key: const ValueKey<String>('lens_calib_add_btn'),
                        icon: const Icon(Icons.add, size: 18, color: Colors.white70),
                        style: IconButton.styleFrom(
                          padding: EdgeInsets.zero,
                          minimumSize: const Size(28, 28),
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        ),
                        tooltip: _isZh ? '添加镜头' : 'Add Lens',
                        onPressed: _addSlot,
                      ),

                      const SizedBox(width: 2),
                      IconButton(
                        key: const ValueKey<String>('lens_calib_reset_btn'),
                        icon: const Icon(Icons.restart_alt, size: 18, color: Colors.white70),
                        style: IconButton.styleFrom(
                          padding: EdgeInsets.zero,
                          minimumSize: const Size(28, 28),
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        ),
                        tooltip: _isZh ? '重置为自动检测' : 'Reset to Auto',
                        onPressed: _resetToAutoDefaults,
                      ),
                    ],
                  ),
                ),
                const Divider(height: 1, color: Colors.white12),
                Expanded(
                  child: _slots.isEmpty
                      ? Center(
                          child: Text(
                            _isZh ? '暂无镜头' : 'No lenses',
                            style: const TextStyle(color: Colors.white38, fontSize: 12),
                          ),
                        )
                      : ListView.separated(
                          padding: const EdgeInsets.all(6),
                          itemCount: _slots.length,
                          separatorBuilder: (_, _) => const SizedBox(height: 4),
                          itemBuilder: (_, idx) {
                            final slot = _slots[idx];
                            final sel = idx == _selectedSlotIndex;
                            return InkWell(
                              key: ValueKey<String>('lens_calib_slot_$idx'),
                              onTap: () => _selectSlot(idx),
                              borderRadius: BorderRadius.circular(6),
                              child: Container(
                                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                                decoration: BoxDecoration(
                                  color: sel ? const Color(0xFF293240) : const Color(0xFF1B1E23),
                                  borderRadius: BorderRadius.circular(6),
                                  border: Border.all(
                                    color: sel ? Colors.lightBlueAccent : Colors.white10,
                                    width: sel ? 1.2 : 0.8,
                                  ),
                                ),
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    Text(
                                      slot.label,
                                      style: const TextStyle(
                                        color: Colors.white,
                                        fontSize: 12.5,
                                        fontWeight: FontWeight.w600,
                                      ),
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                    ),
                                    const SizedBox(height: 2),
                                    Text(
                                      'ID ${slot.candidateId} · ${slot.supportsRaw ? "RAW" : "JPG"}${slot.hasCalibrationOverrides ? (_isZh ? " · 已修正" : " · Calib") : ""}',
                                      style: TextStyle(
                                        color: slot.hasCalibrationOverrides ? Colors.lightBlueAccent : Colors.white54,
                                        fontSize: 10,
                                      ),
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                    ),
                                  ],
                                ),
                              ),
                            );
                          },
                        ),
                ),
                if (selectedSlot != null) ...[
                  const Divider(height: 1, color: Colors.white12),
                  Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 4),
                    child: Row(
                      children: [
                        Expanded(
                          child: IconButton(
                            key: const ValueKey<String>('lens_calib_rename_btn'),
                            icon: const Icon(Icons.edit, size: 16, color: Colors.white70),
                            style: IconButton.styleFrom(
                              padding: EdgeInsets.zero,
                              minimumSize: const Size(28, 30),
                              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            ),
                            tooltip: _isZh ? '重命名' : 'Rename',
                            onPressed: _renameSelectedSlot,
                          ),
                        ),
                        Expanded(
                          child: IconButton(
                            key: const ValueKey<String>('lens_calib_up_btn'),
                            icon: const Icon(Icons.arrow_upward, size: 16, color: Colors.white70),
                            style: IconButton.styleFrom(
                              padding: EdgeInsets.zero,
                              minimumSize: const Size(28, 30),
                              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            ),
                            tooltip: _isZh ? '上移' : 'Move Up',
                            onPressed: _selectedSlotIndex > 0 ? () => _moveSelectedSlot(-1) : null,
                          ),
                        ),
                        Expanded(
                          child: IconButton(
                            key: const ValueKey<String>('lens_calib_down_btn'),
                            icon: const Icon(Icons.arrow_downward, size: 16, color: Colors.white70),
                            style: IconButton.styleFrom(
                              padding: EdgeInsets.zero,
                              minimumSize: const Size(28, 30),
                              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            ),
                            tooltip: _isZh ? '下移' : 'Move Down',
                            onPressed: _selectedSlotIndex < _slots.length - 1
                                ? () => _moveSelectedSlot(1)
                                : null,
                          ),
                        ),
                        if (selectedSlot.hasCalibrationOverrides)
                          Expanded(
                            child: IconButton(
                              key: const ValueKey<String>('lens_calib_clear_fix_btn'),
                              icon: const Icon(Icons.layers_clear_outlined, size: 16, color: Colors.lightBlueAccent),
                              style: IconButton.styleFrom(
                                padding: EdgeInsets.zero,
                                minimumSize: const Size(28, 30),
                                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                              ),
                              tooltip: _isZh ? '清除自动修正' : 'Clear Calibration',
                              onPressed: _clearSelectedCalibration,
                            ),
                          ),
                        Expanded(
                          child: IconButton(
                            key: const ValueKey<String>('lens_calib_delete_btn'),
                            icon: const Icon(Icons.delete_outline, size: 16, color: Colors.redAccent),
                            style: IconButton.styleFrom(
                              padding: EdgeInsets.zero,
                              minimumSize: const Size(28, 30),
                              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            ),
                            tooltip: _isZh ? '删除' : 'Delete',
                            onPressed: _slots.length > 1 ? _deleteSelectedSlot : null,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
        const SizedBox(width: 8),
        // Right: All detected camera candidates
        Expanded(
          flex: 6,
          child: Container(
            decoration: BoxDecoration(
              color: const Color(0xFF141619),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: Colors.white12, width: 0.8),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 8),
                  child: Text(
                    _isZh
                        ? '检测到的全部镜头 (${_candidates.length})'
                        : 'Detected Cameras (${_candidates.length})',
                    style: const TextStyle(
                      color: Colors.white,
                      fontSize: 12,
                      fontWeight: FontWeight.w600,
                    ),
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                const Divider(height: 1, color: Colors.white12),
                Expanded(
                  child: _loading
                      ? const Center(child: CircularProgressIndicator(strokeWidth: 2))
                      : _candidates.isEmpty
                          ? Center(
                              child: Text(
                                _isZh ? '未检测到后置镜头' : 'No rear cameras detected',
                                style: const TextStyle(color: Colors.white38, fontSize: 12),
                              ),
                            )
                          : ListView.separated(
                              padding: const EdgeInsets.all(6),
                              itemCount: _candidates.length,
                              separatorBuilder: (_, _) => const SizedBox(height: 4),
                              itemBuilder: (_, idx) {
                                final cand = _candidates[idx];
                                final isBound = selectedSlot?.candidateId == cand.candidateId;
                                return InkWell(
                                  key: ValueKey<String>('lens_calib_cand_${cand.candidateId}'),
                                  onTap: () => _bindCandidateToSelected(cand),
                                  borderRadius: BorderRadius.circular(6),
                                  child: Container(
                                    padding:
                                        const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                                    decoration: BoxDecoration(
                                      color: isBound
                                          ? const Color(0xFF1F352B)
                                          : const Color(0xFF1B1E23),
                                      borderRadius: BorderRadius.circular(6),
                                      border: Border.all(
                                        color: isBound ? Colors.greenAccent : Colors.white10,
                                        width: isBound ? 1.2 : 0.8,
                                      ),
                                    ),
                                    child: Column(
                                      crossAxisAlignment: CrossAxisAlignment.start,
                                      children: [
                                        Row(
                                          children: [
                                            Expanded(
                                              child: Text(
                                                '${cand.label}  (${cand.candidateId})',
                                                style: const TextStyle(
                                                  color: Colors.white,
                                                  fontSize: 12,
                                                  fontWeight: FontWeight.w600,
                                                ),
                                                maxLines: 1,
                                                overflow: TextOverflow.ellipsis,
                                              ),
                                            ),
                                            if (isBound)
                                              const Icon(
                                                Icons.check_circle,
                                                size: 14,
                                                color: Colors.greenAccent,
                                              ),
                                          ],
                                        ),
                                        const SizedBox(height: 2),
                                        Text(
                                          cand.subtitle,
                                          style: const TextStyle(
                                            color: Colors.white60,
                                            fontSize: 10,
                                          ),
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ],
                                    ),
                                  ),
                                );
                              },
                            ),
                ),
              ],
            ),
          ),
        ),
      ],
    );
  }

  Widget _buildBottomAutoOptimizeBar() {
    return Container(
      key: const ValueKey<String>('lens_calib_auto_optimize_bar'),
      height: 48,
      decoration: BoxDecoration(
        color: const Color(0xFF141619),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(
          color: _runningAutoFix
              ? Colors.lightBlueAccent.withValues(alpha: 0.6)
              : Colors.white12,
          width: 0.9,
        ),
      ),
      child: _runningAutoFix
          ? Padding(
              padding: const EdgeInsets.symmetric(horizontal: 10),
              child: Row(
                children: [
                  const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(
                      strokeWidth: 2,
                      color: Colors.lightBlueAccent,
                    ),
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          _debugStatusText ?? (_isZh ? '正在执行全自动优化...' : 'Optimizing lenses...'),
                          style: const TextStyle(color: Colors.white, fontSize: 11.5),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                        const SizedBox(height: 4),
                        ClipRRect(
                          borderRadius: BorderRadius.circular(2),
                          child: LinearProgressIndicator(
                            value: _autoProgress > 0 ? _autoProgress : null,
                            minHeight: 3,
                            backgroundColor: Colors.white12,
                            color: Colors.lightBlueAccent,
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 8),
                  TextButton(
                    key: const ValueKey<String>('lens_calib_auto_cancel_btn'),
                    onPressed: () {
                      setState(() {
                        _autoCancelRequested = true;
                        _debugStatusText = _isZh ? '正在安全取消...' : 'Cancelling...';
                      });
                    },
                    style: TextButton.styleFrom(
                      padding: const EdgeInsets.symmetric(horizontal: 8),
                      minimumSize: const Size(44, 32),
                    ),
                    child: Text(
                      _isZh ? '取消' : 'Cancel',
                      style: const TextStyle(color: Colors.redAccent, fontSize: 12),
                    ),
                  ),
                ],
              ),
            )
          : InkWell(
              key: const ValueKey<String>('lens_calib_auto_fix_btn'),
              onTap: _runFullAutoOptimization,
              borderRadius: BorderRadius.circular(8),
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 14),
                child: Row(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    const Icon(Icons.auto_fix_high, size: 18, color: Colors.lightBlueAccent),
                    const SizedBox(width: 8),
                    Flexible(
                      child: Text(
                        _isZh ? '一键自动优化与校准' : 'Auto-Optimize & Calibrate All Lenses',
                        style: const TextStyle(
                          color: Colors.white,
                          fontSize: 13,
                          fontWeight: FontWeight.w600,
                        ),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Flexible(
                      child: Text(
                        _isZh ? '选组 · 实拍 · 诊断' : 'Probe · Calib · Debug',
                        style: const TextStyle(
                          color: Colors.white54,
                          fontSize: 11,
                        ),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ],
                ),
              ),
            ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) {
          unawaited(_closeAndPop());
        }
      },
      child: Scaffold(
      backgroundColor: const Color(0xFF0E1013),
      body: BrushedMetalSurface(
        child: SafeArea(
          child: LayoutBuilder(
            builder: (context, constraints) {
              // Keep main preview height & vertical cadence strictly aligned with CameraPage
              // so wide portrait / foldable screens never push calibration controls off-screen.
              final totalW = constraints.maxWidth;
              final totalH = constraints.maxHeight;
              const hPad = 8.0;
              final availPreviewW = math.max(120.0, totalW - hPad * 2);
              final compactScreen = totalH < 760;
              final lightplateStripH = compactScreen ? 102.0 : 114.0;
              final minMiddleAreaH = compactScreen ? 142.0 : 162.0;
              final reservedBelow =
                  (_paramBarHeight * 2) + 5.0 + lightplateStripH + minMiddleAreaH + 18.0;
              final maxPreviewH = math.max(150.0, math.min(totalH * 0.52, totalH - reservedBelow));
              final fixed3x4Height = math.min(availPreviewW / (3.0 / 4.0), maxPreviewH);
              final previewH = fixed3x4Height;
              final previewW = math.min(availPreviewW, previewH * (3.0 / 4.0));

              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Padding(
                    padding: const EdgeInsets.fromLTRB(hPad, 4, hPad, 6),
                    child: _buildMainPreview(previewW, previewH, fixed3x4Height),
                  ),
                  Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 7),
                    child: _buildParamBar(),
                  ),
                  const SizedBox(height: 6),
                  Expanded(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                      child: _buildBottomCalibrationSplit(),
                    ),
                  ),
                  const SizedBox(height: 8),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(10, 0, 10, 10),
                    child: _buildBottomAutoOptimizeBar(),
                  ),
                ],
              );
            },
          ),
        ),
      ),
      ),
    );
  }
}

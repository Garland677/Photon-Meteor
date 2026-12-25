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
import '../services/app_settings_store.dart';
import '../services/export_queue_service.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/storage_service.dart';
import '../widgets/floating_curve_overlay.dart';
import '../widgets/tactile_ruler_slider.dart';

/// Interactive Double Exposure merge tool modeled directly after the AB FloatingCurveOverlay:
/// - Full-screen interactive preview canvas (drag pans Secondary, pinch/wheel zooms Secondary,
///   double-tap horizontally flips Secondary).
/// - Adaptive bottom-right `FloatingCurveOverlay` always overlaid directly on the image with
///   Primary (A) & Secondary (B) linear energy curves (both defaulting to x = y), plus
///   Projection latitude, XY Offset compound slider (bottom X, top Y), and Scale/Feather
///   compound slider (bottom Scale, top Feather).
/// - While dragging/zooming the canvas, the overlay softly fades so framing is unobstructed.
/// - Confirm merges at full resolution into a compliant Adobe DNG 1.4 32-bit IEEE float
///   LinearRaw `.pmdng` saved into `PMCamera`, applies `defaultBinning`, and returns the
///   created `PhotoLibraryItem` so the caller opens it directly in `EditorPage`.
class DoubleExposureMergePage extends StatefulWidget {
  const DoubleExposureMergePage({
    super.key,
    required this.primaryItem,
    required this.secondaryItem,
    this.defaultBinning = DefaultBinningPreference.auto12Mp,
    this.enableNativeBridge = true,
  });

  final PhotoLibraryItem primaryItem;
  final PhotoLibraryItem secondaryItem;
  final DefaultBinningPreference defaultBinning;
  final bool enableNativeBridge;

  @override
  State<DoubleExposureMergePage> createState() => _DoubleExposureMergePageState();
}

class _DoubleExposureMergePageState extends State<DoubleExposureMergePage> {
  static const double _defaultFeather = 0.06;
  static const double _defaultLatitudeStops = 12.0;

  Curve1D _curveA = Curve1D.linearExposureIdentity();
  Curve1D _curveB = Curve1D.linearExposureIdentity();
  bool _curveAEnabled = true;
  bool _curveBEnabled = true;
  double _offsetX = 0.0;
  double _offsetY = 0.0;
  double _scale = 1.0;
  double _feather = _defaultFeather;
  double _rotationDeg = 0.0;
  bool _flipX = false;
  double _dynamicRangeStops = _defaultLatitudeStops;

  bool _loading = true;
  bool _merging = false;
  bool _isDraggingCanvas = false;
  String? _error;

  String? _primaryReadablePath;
  String? _secondaryReadablePath;
  ui.Image? _previewImage;

  bool _renderInFlight = false;
  bool _renderDirty = false;
  Size _canvasDisplaySize = const Size(360, 480);

  // Direct multi-pointer tracking: zero minimum finger-span threshold for simultaneous
  // two-finger zoom + rotation + pan, plus 3px single-finger deadzone for double-tap flip.
  final Map<int, Offset> _activePointers = <int, Offset>{};
  double _gestureStartScale = 1.0;
  double _gestureStartRotationDeg = 0.0;
  double _gestureStartOffsetX = 0.0;
  double _gestureStartOffsetY = 0.0;
  Offset _gestureStartFocal = Offset.zero;
  double _gestureStartSpan = 1.0;
  double _gestureStartAngle = 0.0;
  bool _gestureMoved = false;

  void _resetGestureAnchor() {
    if (_activePointers.isEmpty) return;
    _gestureStartScale = _scale;
    _gestureStartRotationDeg = _rotationDeg;
    _gestureStartOffsetX = _offsetX;
    _gestureStartOffsetY = _offsetY;
    if (_activePointers.length == 1) {
      _gestureStartFocal = _activePointers.values.first;
      _gestureStartSpan = 1.0;
      _gestureStartAngle = 0.0;
    } else {
      final it = _activePointers.values.iterator;
      it.moveNext();
      final p0 = it.current;
      it.moveNext();
      final p1 = it.current;
      _gestureStartFocal = Offset((p0.dx + p1.dx) * 0.5, (p0.dy + p1.dy) * 0.5);
      final diff = p1 - p0;
      _gestureStartSpan = math.max(diff.distance, 1.0);
      _gestureStartAngle = math.atan2(diff.dy, diff.dx);
    }
  }

  void _handlePointerDown(PointerDownEvent event) {
    if (_merging) return;
    _activePointers[event.pointer] = event.localPosition;
    _resetGestureAnchor();
    if (_activePointers.length == 1) {
      _gestureMoved = false;
    } else {
      // As soon as 2+ fingers are down, immediately track zoom & rotation with no span threshold.
      _gestureMoved = true;
    }
  }

  void _handlePointerMove(PointerMoveEvent event) {
    if (_merging || !_activePointers.containsKey(event.pointer)) return;
    _activePointers[event.pointer] = event.localPosition;
    final w = _canvasDisplaySize.width;
    final h = _canvasDisplaySize.height;
    if (_activePointers.length >= 2) {
      final it = _activePointers.values.iterator;
      it.moveNext();
      final p0 = it.current;
      it.moveNext();
      final p1 = it.current;
      final focal = Offset((p0.dx + p1.dx) * 0.5, (p0.dy + p1.dy) * 0.5);
      final delta = focal - _gestureStartFocal;
      final diff = p1 - p0;
      final curSpan = math.max(diff.distance, 1.0);
      final curAngle = math.atan2(diff.dy, diff.dx);
      final scaleRatio = curSpan / _gestureStartSpan;
      final angleDeltaDeg = (curAngle - _gestureStartAngle) * (180.0 / math.pi);
      var nextRot = _gestureStartRotationDeg + angleDeltaDeg;
      nextRot = ((nextRot + 180.0) % 360.0 + 360.0) % 360.0 - 180.0;
      setState(() {
        _isDraggingCanvas = true;
        _scale = (_gestureStartScale * scaleRatio).clamp(0.1, 2.0);
        _rotationDeg = nextRot;
        _offsetX = (_gestureStartOffsetX + delta.dx / w).clamp(-1.0, 1.0);
        _offsetY = (_gestureStartOffsetY + delta.dy / h).clamp(-1.0, 1.0);
      });
      _schedulePreviewRender();
    } else {
      final delta = event.localPosition - _gestureStartFocal;
      if (!_gestureMoved && delta.distance < 3.0) {
        return;
      }
      _gestureMoved = true;
      setState(() {
        _isDraggingCanvas = true;
        _offsetX = (_gestureStartOffsetX + delta.dx / w).clamp(-1.0, 1.0);
        _offsetY = (_gestureStartOffsetY + delta.dy / h).clamp(-1.0, 1.0);
      });
      _schedulePreviewRender();
    }
  }

  void _handlePointerEnd(int pointer) {
    _activePointers.remove(pointer);
    if (_activePointers.isNotEmpty) {
      _resetGestureAnchor();
    } else if (_isDraggingCanvas) {
      setState(() => _isDraggingCanvas = false);
    }
  }

  int get _primaryQuarterTurns => widget.primaryItem.document.print.quarterTurns % 4;
  int get _secondaryQuarterTurns => widget.secondaryItem.document.print.quarterTurns % 4;

  @override
  void initState() {
    super.initState();
    if (widget.enableNativeBridge) {
      ExportQueueService.instance.enterInteractiveSession();
      unawaited(_initSession());
    } else {
      _loading = false;
    }
  }

  @override
  void dispose() {
    if (widget.enableNativeBridge) {
      ExportQueueService.instance.leaveInteractiveSession();
    }
    _previewImage?.dispose();
    _previewImage = null;
    if (widget.enableNativeBridge) {
      unawaited(PhotonWorker.instance.doubleExposureClose());
    }
    final pLeased = _primaryReadablePath;
    final sLeased = _secondaryReadablePath;
    _primaryReadablePath = null;
    _secondaryReadablePath = null;
    if (pLeased != null) {
      unawaited(StorageService.instance.releaseReadablePath(pLeased));
    }
    if (sLeased != null) {
      unawaited(StorageService.instance.releaseReadablePath(sLeased));
    }
    super.dispose();
  }

  Map<String, dynamic> _buildParamsMap() {
    final effCurveA = _curveAEnabled ? _curveA : Curve1D.linearExposureIdentity();
    final effCurveB = _curveBEnabled ? _curveB : Curve1D.linearExposureIdentity();
    return {
      'curve_a': effCurveA.toJson(),
      'curve_b': effCurveB.toJson(),
      'offset_x': _offsetX.clamp(-1.0, 1.0),
      'offset_y': _offsetY.clamp(-1.0, 1.0),
      'scale': _scale.clamp(0.1, 2.0),
      'feather': _feather.clamp(0.0, 0.5),
      'rotation_deg': _rotationDeg.clamp(-180.0, 180.0),
      'flip_x': _flipX,
      'dynamic_range_stops': _dynamicRangeStops.clamp(3.0, 32.0),
      'primary_quarter_turns': _primaryQuarterTurns,
      'secondary_quarter_turns': _secondaryQuarterTurns,
    };
  }

  Future<void> _initSession() async {
    try {
      final pPath = await StorageService.instance.acquireReadablePath(
        widget.primaryItem.sourcePath,
      );
      final sPath = await StorageService.instance.acquireReadablePath(
        widget.secondaryItem.sourcePath,
      );
      if (!mounted) {
        await StorageService.instance.releaseReadablePath(pPath);
        await StorageService.instance.releaseReadablePath(sPath);
        return;
      }
      _primaryReadablePath = pPath;
      _secondaryReadablePath = sPath;

      final res = await PhotonWorker.instance.doubleExposureOpen(
        primaryPath: pPath,
        secondaryPath: sPath,
        previewLongEdge: 1280,
        primaryQuarterTurns: _primaryQuarterTurns,
        secondaryQuarterTurns: _secondaryQuarterTurns,
      );
      if (!mounted) return;
      if (res['ok'] != true) {
        setState(() {
          _loading = false;
          _error = res['error']?.toString() ?? 'Failed to open double exposure session';
        });
        return;
      }
      setState(() {
        _loading = false;
        _error = null;
      });
      _schedulePreviewRender();
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = e.toString();
      });
    }
  }

  void _schedulePreviewRender() {
    if (!widget.enableNativeBridge || _loading || _error != null) return;
    if (_renderInFlight) {
      _renderDirty = true;
      return;
    }
    unawaited(_runPreviewRenderLoop());
  }

  Future<void> _runPreviewRenderLoop() async {
    _renderInFlight = true;
    try {
      do {
        _renderDirty = false;
        final paramsJson = jsonEncode(_buildParamsMap());
        final frame = await PhotonWorker.instance.doubleExposureRenderPreview(paramsJson);
        if (!mounted) return;
        if (frame != null && frame.width > 0 && frame.height > 0) {
          final completer = Completer<ui.Image>();
          ui.decodeImageFromPixels(
            frame.bytes,
            frame.width,
            frame.height,
            ui.PixelFormat.rgba8888,
            completer.complete,
          );
          final img = await completer.future;
          if (!mounted) {
            img.dispose();
            return;
          }
          final old = _previewImage;
          setState(() {
            _previewImage = img;
          });
          old?.dispose();
        }
      } while (_renderDirty && mounted);
    } finally {
      _renderInFlight = false;
    }
  }

  void _toggleFlipX() {
    HapticFeedback.selectionClick();
    setState(() {
      _flipX = !_flipX;
    });
    _schedulePreviewRender();
  }

  void _handlePointerSignal(PointerSignalEvent event) {
    if (event is PointerScrollEvent) {
      final dy = event.scrollDelta.dy;
      if (dy.abs() < 0.01) return;
      final factor = dy < 0 ? 1.06 : (1.0 / 1.06);
      setState(() {
        _scale = (_scale * factor).clamp(0.1, 2.0);
      });
      _schedulePreviewRender();
    }
  }

  Future<void> _confirmMerge({Curve1D? finalCurveA, Curve1D? finalCurveB}) async {
    if (_merging || _loading) return;
    if (finalCurveA != null) _curveA = finalCurveA;
    if (finalCurveB != null) _curveB = finalCurveB;
    final l10n = AppLocalizations.of(context)!;
    final pPath = _primaryReadablePath;
    final sPath = _secondaryReadablePath;
    if (!widget.enableNativeBridge || pPath == null || sPath == null) {
      return;
    }

    setState(() => _merging = true);
    try {
      final tmpDir = await getTemporaryDirectory();
      final now = DateTime.now();
      final stamp =
          '${now.year.toString().padLeft(4, '0')}${now.month.toString().padLeft(2, '0')}${now.day.toString().padLeft(2, '0')}_${now.hour.toString().padLeft(2, '0')}${now.minute.toString().padLeft(2, '0')}${now.second.toString().padLeft(2, '0')}_${now.millisecond.toString().padLeft(3, '0')}';
      final displayName = 'PM_DE_$stamp.pmdng';
      final tempOut = '${tmpDir.path}${Platform.pathSeparator}$displayName';
      final paramsJson = jsonEncode(_buildParamsMap());

      final report = await PhotonWorker.instance.doubleExposureMergeToPmdng(
        primaryPath: pPath,
        secondaryPath: sPath,
        outputPath: tempOut,
        paramsJson: paramsJson,
      );
      if (report['ok'] != true) {
        throw StateError(report['error']?.toString() ?? l10n.doubleExposureMergeFailed);
      }

      final mergedW = (report['width'] as num?)?.toInt() ?? 0;
      final mergedH = (report['height'] as num?)?.toInt() ?? 0;
      final persistedPath = await StorageService.instance.savePmdngToPmCamera(
        srcPath: tempOut,
        displayName: displayName,
      );

      // Apply user's defaultBinning matching normal camera capture pipeline so
      // editing and exporting merged 32-bit float .pmdng runs at identical speed.
      final resolvedBinning = widget.defaultBinning.resolveForImageSize(mergedW, mergedH);
      final baseDoc = EditDocument.defaults();
      final doc = baseDoc.copyWith(
        input: baseDoc.input.copyWith(pixelBinning: resolvedBinning),
      );
      var newItem = PhotoLibraryItem(
        id: 'de_${now.millisecondsSinceEpoch}',
        sourcePath: persistedPath,
        displayName: displayName,
        importedAtMs: now.millisecondsSinceEpoch,
        document: doc,
        isRaw: true,
        capturedByCamera: true,
        rawMediaUri: persistedPath,
      );
      newItem = await LibraryStore.instance.refreshThumbnail(
        newItem,
        readableSourceOverride: tempOut,
      );

      if (persistedPath != tempOut) {
        try {
          final f = File(tempOut);
          if (await f.exists()) await f.delete();
        } catch (_) {}
      }

      await LibraryStore.instance.upsertItem(newItem);
      if (!mounted) return;
      Navigator.of(context).pop<PhotoLibraryItem>(newItem);
    } catch (e) {
      if (!mounted) return;
      setState(() => _merging = false);
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('${l10n.doubleExposureMergeFailed}: $e')),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final l10n = AppLocalizations.of(context)!;

    return Scaffold(
      backgroundColor: Colors.black,
      body: SafeArea(
        child: Stack(
          fit: StackFit.expand,
          children: [
            // Full-screen interactive preview canvas
            Positioned.fill(
              child: LayoutBuilder(
                builder: (context, constraints) {
                  _canvasDisplaySize = Size(
                    constraints.maxWidth.clamp(1.0, 4096.0),
                    constraints.maxHeight.clamp(1.0, 4096.0),
                  );
                  return Listener(
                    key: const ValueKey<String>('de_preview_pointer_listener'),
                    behavior: HitTestBehavior.opaque,
                    onPointerSignal: _handlePointerSignal,
                    onPointerDown: _handlePointerDown,
                    onPointerMove: _handlePointerMove,
                    onPointerUp: (e) => _handlePointerEnd(e.pointer),
                    onPointerCancel: (e) => _handlePointerEnd(e.pointer),
                    child: GestureDetector(
                      key: const ValueKey<String>('de_preview_gesture_area'),
                      behavior: HitTestBehavior.opaque,
                      onDoubleTap: _merging ? null : _toggleFlipX,
                      child: Center(
                        child: _loading
                            ? const CircularProgressIndicator(strokeWidth: 2)
                            : _error != null
                                ? Padding(
                                    padding: const EdgeInsets.all(20),
                                    child: Text(
                                      _error!,
                                      style: theme.textTheme.bodyMedium
                                          ?.copyWith(color: theme.colorScheme.error),
                                      textAlign: TextAlign.center,
                                    ),
                                  )
                                : _previewImage != null
                                    ? RawImage(
                                        key: const ValueKey<String>('de_preview_image'),
                                        image: _previewImage,
                                        fit: BoxFit.contain,
                                      )
                                    : const SizedBox.shrink(),
                      ),
                    ),
                  );
                },
              ),
            ),
            // Always-visible adaptive bottom-right FloatingCurveOverlay (matching AB curve UI)
            // Softly fades while dragging/zooming the canvas so framing is never obstructed.
            Positioned(
              right: 16,
              bottom: 16,
              child: IgnorePointer(
                ignoring: _isDraggingCanvas || _merging,
                child: AnimatedOpacity(
                  duration: const Duration(milliseconds: 140),
                  opacity: _isDraggingCanvas ? 0.22 : 1.0,
                  child: FloatingCurveOverlay(
                    key: const ValueKey<String>('de_floating_curve_overlay'),
                    title: '${l10n.doubleExposurePrimaryCurve} / ${l10n.doubleExposureSecondaryCurve}',
                    axisKind: CurveAxisKind.exposureToExposure,
                    isDualABMode: true,
                    dualBothExposureCurves: true,
                    initialCurveA: _curveA,
                    defaultCurveA: Curve1D.linearExposureIdentity(),
                    initialCurve: _curveB,
                    defaultCurve: Curve1D.linearExposureIdentity(),
                    curveAEnabled: _curveAEnabled,
                    curveBEnabled: _curveBEnabled,
                    onToggleCurveA: () {
                      setState(() => _curveAEnabled = !_curveAEnabled);
                      _schedulePreviewRender();
                    },
                    onToggleCurveB: () {
                      setState(() => _curveBEnabled = !_curveBEnabled);
                      _schedulePreviewRender();
                    },
                    extraBottomHeight: 220.0,
                    extraBottomControls: (ctx) => Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        TactileRulerSlider(
                          key: const ValueKey<String>('de_latitude_slider'),
                          label: l10n.dynamicRangeStops,
                          value: _dynamicRangeStops,
                          min: 3.0,
                          max: 32.0,
                          defaultValue: _defaultLatitudeStops,
                          precision: 1,
                          suffix: ' EV',
                          onChanged: (v) {
                            setState(() => _dynamicRangeStops = v);
                            _schedulePreviewRender();
                          },
                          onChangeEnd: (v) {
                            setState(() => _dynamicRangeStops = v);
                            _schedulePreviewRender();
                          },
                        ),
                        TactileDualRulerSlider(
                          key: const ValueKey<String>('de_xy_offset_slider'),
                          label: l10n.doubleExposureOffsetXY,
                          value: _offsetX,
                          topValue: _offsetY,
                          min: -1.0,
                          max: 1.0,
                          defaultValue: 0.0,
                          topMin: -1.0,
                          topMax: 1.0,
                          defaultTopValue: 0.0,
                          showCenterMarker: true,
                          precision: 2,
                          onChanged: (dv) {
                            setState(() {
                              _offsetX = dv.value.clamp(-1.0, 1.0);
                              _offsetY = dv.topValue.clamp(-1.0, 1.0);
                            });
                            _schedulePreviewRender();
                          },
                          onChangeEnd: (dv) {
                            setState(() {
                              _offsetX = dv.value.clamp(-1.0, 1.0);
                              _offsetY = dv.topValue.clamp(-1.0, 1.0);
                            });
                            _schedulePreviewRender();
                          },
                        ),
                        TactileDualRulerSlider(
                          key: const ValueKey<String>('de_scale_feather_slider'),
                          label: l10n.doubleExposureScaleFeather,
                          value: _scale,
                          topValue: _feather,
                          min: 0.1,
                          max: 2.0,
                          defaultValue: 1.0,
                          topMin: 0.0,
                          topMax: 0.5,
                          defaultTopValue: _defaultFeather,
                          precision: 2,
                          onChanged: (dv) {
                            setState(() {
                              _scale = dv.value.clamp(0.1, 2.0);
                              _feather = dv.topValue.clamp(0.0, 0.5);
                            });
                            _schedulePreviewRender();
                          },
                          onChangeEnd: (dv) {
                            setState(() {
                              _scale = dv.value.clamp(0.1, 2.0);
                              _feather = dv.topValue.clamp(0.0, 0.5);
                            });
                            _schedulePreviewRender();
                          },
                        ),
                        TactileRulerSlider(
                          key: const ValueKey<String>('de_rotation_slider'),
                          label: l10n.doubleExposureRotation,
                          value: _rotationDeg,
                          min: -180.0,
                          max: 180.0,
                          defaultValue: 0.0,
                          showCenterMarker: true,
                          precision: 1,
                          suffix: '°',
                          onChanged: (v) {
                            setState(() => _rotationDeg = v.clamp(-180.0, 180.0));
                            _schedulePreviewRender();
                          },
                          onChangeEnd: (v) {
                            setState(() => _rotationDeg = v.clamp(-180.0, 180.0));
                            _schedulePreviewRender();
                          },
                        ),
                      ],
                    ),
                    onLiveChanged: (c) {
                      setState(() => _curveB = c);
                      _schedulePreviewRender();
                    },
                    onConfirm: (c) {
                      unawaited(_confirmMerge(finalCurveB: c));
                    },
                    onDualLiveChanged: (ca, cb) {
                      setState(() {
                        _curveA = ca;
                        _curveB = cb;
                      });
                      _schedulePreviewRender();
                    },
                    onDualConfirm: (ca, cb) {
                      unawaited(_confirmMerge(finalCurveA: ca, finalCurveB: cb));
                    },
                    onCancel: () {
                      if (!_merging) Navigator.of(context).pop();
                    },
                  ),
                ),
              ),
            ),
            // Merging modal overlay
            if (_merging)
              Positioned.fill(
                child: ColoredBox(
                  color: Colors.black54,
                  child: Center(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        const CircularProgressIndicator(strokeWidth: 2.5),
                        const SizedBox(height: 12),
                        Text(
                          l10n.doubleExposureMerging,
                          style: theme.textTheme.bodyMedium?.copyWith(color: Colors.white),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

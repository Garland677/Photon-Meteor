import 'dart:async';
import 'dart:collection';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../models/edit_document.dart';
import 'export_service.dart';
import 'library_store.dart';
import 'photon_bridge.dart';
import 'storage_service.dart';

class ExportQueueTask {
  const ExportQueueTask({
    required this.item,
    required this.settings,
    this.readableSourceOverride,
    this.protectedCachePaths = const <String>[],
    this.isFromCamera = false,
    this.deleteOverrideAfterExport = false,
    this.prepareItem,
    this.refreshThumbnailAfter = false,
    this.onItemUpdated,
    this.skipExport = false,
    this.customRunner,
    this.exportBinningOverride,
  });

  final PhotoLibraryItem item;
  final ExportSettings settings;
  final String? readableSourceOverride;
  final List<String> protectedCachePaths;
  final bool isFromCamera;
  final bool deleteOverrideAfterExport;
  final Future<PhotoLibraryItem> Function(PhotoLibraryItem item)? prepareItem;
  final bool refreshThumbnailAfter;
  final void Function(PhotoLibraryItem updated)? onItemUpdated;
  final bool skipExport;
  final Future<void> Function()? customRunner;
  final PixelBinningMode? exportBinningOverride;
}

typedef ExportTaskRunner = Future<String> Function(ExportQueueTask task);

/// Unified background export queue for both camera auto-exports and batch/multi-select exports.
///
/// Priority contract:
/// 1. Camera preview & RAW capture have highest priority (while [cameraActive] or [captureInProgress]
///    is true, the queue yields generously and pauses dispatching new exports during active captures).
/// 2. Sub-preview runs at 2fps independently.
/// 3. Background export runs serially at lowest priority and drives Android Foreground Service
///    notifications displaying remaining count so the app stays alive until all exports finish.
class ExportQueueService {
  ExportQueueService._();
  static final ExportQueueService instance = ExportQueueService._();

  static const MethodChannel _serviceChannel = MethodChannel('com.photonmeteor/export_service');

  final Queue<ExportQueueTask> _queue = Queue<ExportQueueTask>();
  final Map<String, Completer<void>> _prepareCompleters = <String, Completer<void>>{};
  final Map<String, ExportQueueTask> _queuedPrepareTasks = <String, ExportQueueTask>{};
  final Map<String, Future<_PreparedTaskResult>> _prepareFutures =
      <String, Future<_PreparedTaskResult>>{};
  final ValueNotifier<int> pendingCount = ValueNotifier<int>(0);
  /// Item IDs currently queued or actively exporting (used by HomePage for 2Hz breathing red LED).
  final ValueNotifier<Set<String>> pendingItemIds = ValueNotifier<Set<String>>(const <String>{});

  bool isItemExporting(String itemId) => pendingItemIds.value.contains(itemId);

  void _syncPendingState() {
    final ids = <String>{};
    final active = _activeTask;
    if (active != null) {
      ids.add(active.item.id);
    }
    for (final t in _queue) {
      ids.add(t.item.id);
    }
    pendingCount.value = _queue.length + (active != null ? 1 : 0);
    final prev = pendingItemIds.value;
    if (prev.length != ids.length || !prev.containsAll(ids)) {
      pendingItemIds.value = Set<String>.unmodifiable(ids);
    }
  }

  /// Ensures [task.prepareItem] runs at most once per item ID, returning the cached
  /// prepared item and upgraded readable source override (e.g. `.pmdng` from JPEG HDR burst).
  Future<_PreparedTaskResult> _ensureTaskPrepared(
    ExportQueueTask task, {
    required bool isTestRunner,
  }) {
    final prep = task.prepareItem;
    if (prep == null) {
      return Future<_PreparedTaskResult>.value(
        _PreparedTaskResult(task.item, task.readableSourceOverride),
      );
    }
    final existing = _prepareFutures[task.item.id];
    if (existing != null) return existing;

    final future = () async {
      var activeItem = task.item;
      var effectiveReadableOverride = task.readableSourceOverride;
      try {
        activeItem = await prep(activeItem);
        if (!isTestRunner) {
          // Round 149: When a non-RAW multi-frame JPEG HDR burst upgrades into a
          // Bayer Float32 `.pmdng`, switch export & thumbnail source to the `.pmdng`.
          if (activeItem.isRaw &&
              !task.item.isRaw &&
              effectiveReadableOverride != null &&
              effectiveReadableOverride.toLowerCase().endsWith('.jpg')) {
            final pmdngPath =
                '${effectiveReadableOverride.substring(0, effectiveReadableOverride.length - 4)}.pmdng';
            if (File(pmdngPath).existsSync()) {
              effectiveReadableOverride = pmdngPath;
            } else {
              effectiveReadableOverride = null;
            }
          }
          await LibraryStore.instance.updateItem(activeItem.id, (_) => activeItem);
          task.onItemUpdated?.call(activeItem);
        }
        return _PreparedTaskResult(activeItem, effectiveReadableOverride);
      } finally {
        _queuedPrepareTasks.remove(task.item.id);
        final c = _prepareCompleters.remove(task.item.id);
        if (c != null && !c.isCompleted) {
          c.complete();
        }
      }
    }();
    _prepareFutures[task.item.id] = future;
    return future;
  }

  /// Waits for an in-flight/queued `prepareItem` step (such as multi-frame HDR DNG merge
  /// and MediaStore sync) to finish for [itemId] before opening the RAW in EditorPage.
  /// If the task is still waiting behind earlier exports in `_queue`, immediately promotes
  /// and executes its `prepareItem` ahead of the queue (deduplicated so `_drainLoop` reuses
  /// the prepared result without running `prepareItem` twice).
  Future<void> waitForItemPrepared(
    String itemId, {
    Duration timeout = const Duration(seconds: 20),
  }) async {
    final inflight = _prepareFutures[itemId];
    if (inflight != null) {
      try {
        await inflight.timeout(timeout);
      } catch (_) {}
      return;
    }
    final queued = _queuedPrepareTasks[itemId];
    if (queued != null && queued.prepareItem != null) {
      try {
        await _ensureTaskPrepared(queued, isTestRunner: _runnerOverride != null)
            .timeout(timeout);
      } catch (_) {}
      return;
    }
    final c = _prepareCompleters[itemId];
    if (c == null || c.isCompleted) return;
    try {
      await c.future.timeout(timeout);
    } catch (_) {}
  }

  bool _running = false;
  bool _cameraActive = false;
  int _interactiveSessionCount = 0;
  DateTime? _interactiveHoldUntil;
  bool _captureInProgress = false;
  ExportQueueTask? _activeTask;
  String _notifTitle = 'Photon Meteor';
  String Function(int remaining) _notifBodyBuilder = (n) => 'Remaining: $n';
  ExportTaskRunner? _runnerOverride;
  void Function(bool throttled)? _throttleObserverForTest;

  bool get isCameraActive => _cameraActive;
  bool get isCaptureInProgress => _captureInProgress;
  int get interactiveSessionCount => _interactiveSessionCount;
  bool get isEditorActive => _interactiveSessionCount > 0;
  bool get isInteractiveActivityHolding {
    final until = _interactiveHoldUntil;
    return until != null && DateTime.now().isBefore(until);
  }

  /// Returns temporary `readableSourceOverride` paths currently referenced by an active
  /// or queued export task so cache cleanup never deletes an in-flight capture file.
  Set<String> get activeSourceOverrides {
    final out = <String>{};
    void collectTask(ExportQueueTask? task) {
      if (task == null) return;
      final p = task.readableSourceOverride;
      if (p != null && p.isNotEmpty) {
        out.add(p);
      }
      for (final extra in task.protectedCachePaths) {
        if (extra.isNotEmpty) {
          out.add(extra);
        }
      }
    }

    collectTask(_activeTask);
    for (final t in _queue) {
      collectTask(t);
    }
    return out;
  }

  @visibleForTesting
  void configureForTest({
    ExportTaskRunner? runner,
    void Function(bool throttled)? throttleObserver,
  }) {
    _unthrottleTimer?.cancel();
    _unthrottleTimer = null;
    _runnerOverride = runner;
    _throttleObserverForTest = throttleObserver;
    _queue.clear();
    _prepareCompleters.clear();
    _queuedPrepareTasks.clear();
    _prepareFutures.clear();
    _activeTask = null;
    _running = false;
    _cameraActive = false;
    _interactiveSessionCount = 0;
    _interactiveHoldUntil = null;
    _captureInProgress = false;
    _syncPendingState();
  }

  void configureNotificationLabels({
    required String title,
    required String Function(int remaining) bodyBuilder,
  }) {
    _notifTitle = title;
    _notifBodyBuilder = bodyBuilder;
  }

  Timer? _unthrottleTimer;
  bool _appForeground = true;

  /// Pure helper for determining whether GPU yield mode should be active.
  /// On Android, keep GPU yield enabled whenever an export is running — even in background —
  /// so system SurfaceFlinger / launcher / other apps never stall during background export.
  @visibleForTesting
  static bool shouldEnableUiYieldMode({
    required bool isAndroid,
    required bool appForeground,
    required bool running,
  }) {
    if (!running) return false;
    return isAndroid ? true : appForeground;
  }

  void _syncUiYieldMode() {
    if (_runnerOverride != null) return;
    PhotonBridge.instance.setUiYieldMode(
      shouldEnableUiYieldMode(
        isAndroid: Platform.isAndroid,
        appForeground: _appForeground,
        running: _running,
      ),
    );
  }

  void setAppForeground(bool foreground) {
    _appForeground = foreground;
    _syncUiYieldMode();
  }

  void _applyBackgroundThrottle(bool throttled) {
    final observer = _throttleObserverForTest;
    if (observer != null) {
      observer(throttled);
    }
    if (_runnerOverride != null) return;
    PhotonBridge.instance.setBackgroundThrottle(throttled);
  }

  void _syncBackgroundThrottle({bool deferUnthrottle = false}) {
    _unthrottleTimer?.cancel();
    _unthrottleTimer = null;
    final shouldThrottle = _cameraActive || _interactiveSessionCount > 0;
    if (shouldThrottle) {
      _applyBackgroundThrottle(true);
    } else if (deferUnthrottle) {
      // Keep brief CPU/GPU throttle for 4s after leaving Camera/Editor so return transition is smooth.
      _unthrottleTimer = Timer(const Duration(seconds: 4), () {
        if (!_cameraActive && _interactiveSessionCount == 0) {
          _applyBackgroundThrottle(false);
        }
      });
    } else {
      _applyBackgroundThrottle(false);
    }
  }

  void setCameraActive(bool active, {bool deferUnthrottle = false}) {
    _cameraActive = active;
    _syncBackgroundThrottle(deferUnthrottle: deferUnthrottle);
  }

  /// Registers an active interactive viewing/editing page (EditorPage, RawEngineerPage,
  /// DoubleExposureMergePage). Reference-counted so nested pushes/pops never clobber throttle.
  void enterInteractiveSession() {
    _interactiveSessionCount += 1;
    _syncBackgroundThrottle();
  }

  /// Unregisters an active interactive viewing/editing page.
  void leaveInteractiveSession({bool deferUnthrottle = true}) {
    if (_interactiveSessionCount > 0) {
      _interactiveSessionCount -= 1;
    }
    _syncBackgroundThrottle(deferUnthrottle: deferUnthrottle);
  }

  /// Signals active user interaction (slider drag, zoom, viewport pan) so `_drainLoop`
  /// holds dispatching the next queued export for [hold] without cancelling the queue.
  void notifyInteractiveActivity({Duration hold = const Duration(milliseconds: 1200)}) {
    final target = DateTime.now().add(hold);
    final cur = _interactiveHoldUntil;
    if (cur == null || target.isAfter(cur)) {
      _interactiveHoldUntil = target;
    }
  }

  void setCaptureInProgress(bool capturing) {
    _captureInProgress = capturing;
  }

  Future<void> requestNotificationPermission() async {
    if (!Platform.isAndroid || _runnerOverride != null) return;
    try {
      await _serviceChannel.invokeMethod('requestNotificationPermission');
    } catch (_) {}
  }

  void enqueue(ExportQueueTask task) {
    if (task.prepareItem != null) {
      _prepareCompleters[task.item.id] = Completer<void>();
      _queuedPrepareTasks[task.item.id] = task;
    }
    _queue.addLast(task);
    _syncPendingState();
    unawaited(_syncNotification(pendingCount.value));
    if (!_running) {
      unawaited(_drainLoop());
    }
  }

  void enqueueBatch(Iterable<ExportQueueTask> tasks) {
    final list = tasks.toList();
    if (list.isEmpty) return;
    for (final t in list) {
      _queue.addLast(t);
    }
    _syncPendingState();
    unawaited(_syncNotification(pendingCount.value));
    if (!_running) {
      unawaited(_drainLoop());
    }
  }

  Future<void> _drainLoop() async {
    if (_running) return;
    _running = true;
    _syncUiYieldMode();
    try {
      while (_queue.isNotEmpty) {
        // Yield during hardware capture exposure or active interactive editing bursts
        // so camera captures and slider/zoom preview renders always take strict priority.
        while (_captureInProgress || isInteractiveActivityHolding) {
          await Future<void>.delayed(const Duration(milliseconds: 60));
        }
        // Keep queue running continuously (never suspend) with a 1-frame breather while camera/editor is active.
        if (_cameraActive || _interactiveSessionCount > 0) {
          await Future<void>.delayed(const Duration(milliseconds: 16));
          while (_captureInProgress || isInteractiveActivityHolding) {
            await Future<void>.delayed(const Duration(milliseconds: 60));
          }
        }
        if (_queue.isEmpty) break;
        final current = _queue.removeFirst();
        _activeTask = current;
        _syncPendingState();
        await _syncNotification(pendingCount.value);

        var activeItem = current.item;
        var effectiveReadableOverride = current.readableSourceOverride;
        try {
          if (current.customRunner != null) {
            await current.customRunner!();
          } else if (_runnerOverride != null) {
            if (current.prepareItem != null) {
              final prepared = await _ensureTaskPrepared(current, isTestRunner: true);
              activeItem = prepared.item;
              effectiveReadableOverride = prepared.readableOverride;
            }
            if (!current.skipExport) {
              final effectiveTask = identical(activeItem, current.item) &&
                      effectiveReadableOverride == current.readableSourceOverride
                  ? current
                  : ExportQueueTask(
                      item: activeItem,
                      settings: current.settings,
                      readableSourceOverride: effectiveReadableOverride,
                      protectedCachePaths: current.protectedCachePaths,
                      isFromCamera: current.isFromCamera,
                      deleteOverrideAfterExport: current.deleteOverrideAfterExport,
                      prepareItem: current.prepareItem,
                      refreshThumbnailAfter: current.refreshThumbnailAfter,
                      onItemUpdated: current.onItemUpdated,
                      skipExport: current.skipExport,
                      customRunner: current.customRunner,
                      exportBinningOverride: current.exportBinningOverride,
                    );
              await _runnerOverride!(effectiveTask);
            }
          } else {
            if (current.prepareItem != null) {
              final prepared = await _ensureTaskPrepared(current, isTestRunner: false);
              activeItem = prepared.item;
              effectiveReadableOverride = prepared.readableOverride;
            }
            String? fusedThumbPath;
            if (!current.skipExport && current.refreshThumbnailAfter) {
              fusedThumbPath = await LibraryStore.instance.allocateThumbnailPath(activeItem.id);
            }
            if (!current.skipExport) {
              final exportItem = current.exportBinningOverride != null
                  ? activeItem.copyWith(
                      document: activeItem.document.copyWith(
                        input: activeItem.document.input.copyWith(
                          pixelBinning: current.exportBinningOverride,
                        ),
                      ),
                    )
                  : activeItem;
              await ExportService.instance.exportSingle(
                item: exportItem,
                settings: current.settings,
                readableSourceOverride: effectiveReadableOverride,
                thumbnailPath: fusedThumbPath,
                thumbnailMaxEdge: fusedThumbPath != null ? 380 : null,
              );
            }
            if (current.refreshThumbnailAfter) {
              final oldThumb = activeItem.thumbnailPath;
              PhotoLibraryItem refreshed = activeItem;
              if (fusedThumbPath != null) {
                final fusedFile = File(fusedThumbPath);
                if (await fusedFile.exists() && await fusedFile.length() > 0) {
                  refreshed = activeItem.copyWith(thumbnailPath: fusedThumbPath);
                } else {
                  if (await fusedFile.exists()) {
                    try { await fusedFile.delete(); } catch (_) {}
                  }
                  refreshed = await LibraryStore.instance.refreshThumbnail(
                    activeItem,
                    readableSourceOverride: effectiveReadableOverride,
                    deleteOldImmediately: false,
                    background: true,
                  );
                }
              } else {
                refreshed = await LibraryStore.instance.refreshThumbnail(
                  activeItem,
                  readableSourceOverride: effectiveReadableOverride,
                  deleteOldImmediately: false,
                  background: true,
                );
              }
              if (refreshed.thumbnailPath != null &&
                  refreshed.thumbnailPath != oldThumb) {
                await LibraryStore.instance.updateItem(
                  refreshed.id,
                  (cur) => cur.copyWith(thumbnailPath: refreshed.thumbnailPath),
                );
                current.onItemUpdated?.call(refreshed);
                // Defer deletion of the previous quick-preview PNG until after UI widgets
                // have swapped to the newly rendered thumbnail, preventing blank flicker.
                if (oldThumb != null && oldThumb.isNotEmpty) {
                  Future<void>.delayed(const Duration(seconds: 2), () async {
                    try {
                      final oldFile = File(oldThumb);
                      if (await oldFile.exists()) {
                        await oldFile.delete();
                      }
                    } catch (_) {}
                  });
                }
              }
            }
          }
        } catch (e, st) {
          debugPrint('[ExportQueueService] export failed for ${current.item.displayName}: $e\n$st');
        } finally {
          _queuedPrepareTasks.remove(current.item.id);
          _prepareFutures.remove(current.item.id);
          final c = _prepareCompleters.remove(current.item.id);
          if (c != null && !c.isCompleted) {
            c.complete();
          }
          _activeTask = null;
          final overridePath = current.readableSourceOverride;
          if (current.deleteOverrideAfterExport &&
              overridePath != null &&
              overridePath.isNotEmpty) {
            final stillQueued = _queue.any((t) => t.readableSourceOverride == overridePath);
            // Round 113: Never delete the local capture cache if the library item still
            // relies on it (e.g. when MediaStore sync failed), preventing loss of the backup DNG.
            final itemStillReliesOnOverride =
                activeItem.sourcePath == overridePath || activeItem.rawMediaUri == overridePath;
            if (!stillQueued && !itemStillReliesOnOverride) {
              StorageService.deleteCameraCaptureCacheFile(overridePath);
            }
            if (effectiveReadableOverride != null &&
                effectiveReadableOverride.isNotEmpty &&
                effectiveReadableOverride != overridePath) {
              final effRelies = activeItem.sourcePath == effectiveReadableOverride ||
                  activeItem.rawMediaUri == effectiveReadableOverride;
              if (!effRelies) {
                StorageService.deleteCameraCaptureCacheFile(effectiveReadableOverride);
              }
            }
          }
        }

        _syncPendingState();
        await _syncNotification(pendingCount.value);
        // Round 183 (v1.3.3): On Android batch exports, insert a brief 100ms breather
        // between consecutive photos so Android GC, GPU memory reclamation, and system UI
        // remain responsive across multi-photo queues.
        if (Platform.isAndroid && _queue.isNotEmpty && _runnerOverride == null) {
          await Future<void>.delayed(const Duration(milliseconds: 100));
        }
      }
    } finally {
      _running = false;
      _syncUiYieldMode();
      _syncPendingState();
      if (_queue.isEmpty) {
        if (_runnerOverride == null) {
          unawaited(PhotonExportWorker.instance.releaseExportEngine());
        }
        await _stopNotification();
      }
    }
  }

  Future<void> _syncNotification(int remaining) async {
    if (!Platform.isAndroid || _runnerOverride != null) return;
    try {
      if (remaining <= 0) {
        await _serviceChannel.invokeMethod('stopNotification');
      } else {
        await _serviceChannel.invokeMethod('updateNotification', {
          'remaining': remaining,
          'title': _notifTitle,
          'body': _notifBodyBuilder(remaining),
        });
      }
    } catch (_) {}
  }

  Future<void> _stopNotification() async {
    if (!Platform.isAndroid || _runnerOverride != null) return;
    try {
      await _serviceChannel.invokeMethod('stopNotification');
    } catch (_) {}
  }
}

class _PreparedTaskResult {
  const _PreparedTaskResult(this.item, this.readableOverride);
  final PhotoLibraryItem item;
  final String? readableOverride;
}

import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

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

  int _batchTotal = 0;
  int _batchCompleted = 0;
  Directory? _persistenceDirOverrideForTest;
  bool _restoredPendingOnce = false;
  Future<void> _persistChain = Future<void>.value();

  int get batchTotal => _batchTotal;
  int get batchCompleted => _batchCompleted;

  @visibleForTesting
  void configureForTest({
    ExportTaskRunner? runner,
    void Function(bool throttled)? throttleObserver,
    Directory? persistenceDirOverride,
  }) {
    _unthrottleTimer?.cancel();
    _unthrottleTimer = null;
    _interactiveYieldTimer?.cancel();
    _interactiveYieldTimer = null;
    _releaseEngineTimer?.cancel();
    _releaseEngineTimer = null;
    _runnerOverride = runner;
    _throttleObserverForTest = throttleObserver;
    _persistenceDirOverrideForTest = persistenceDirOverride;
    _restoredPendingOnce = false;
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
    _batchTotal = 0;
    _batchCompleted = 0;
    _appForeground = true;
    _syncPendingState();
  }

  @visibleForTesting
  Future<void> flushPendingPersistenceForTest() => _persistChain;

  void configureNotificationLabels({
    required String title,
    required String Function(int remaining) bodyBuilder,
  }) {
    _notifTitle = title;
    _notifBodyBuilder = bodyBuilder;
  }

  Timer? _unthrottleTimer;
  Timer? _interactiveYieldTimer;
  Timer? _releaseEngineTimer;
  bool _appForeground = true;

  bool get _hasActiveInteraction =>
      _cameraActive ||
      (_interactiveHoldUntil != null && DateTime.now().isBefore(_interactiveHoldUntil!));

  /// Pure helper for determining whether GPU yield mode should be active.
  /// Round 204: On Android, only yield GPU when actively interacting (camera preview /
  /// touch-slider burst) or when the app is backgrounded (protecting launcher / other apps).
  /// Staying idle inside Photon Meteor runs at full speed (~3-4s on 12MP).
  @visibleForTesting
  static bool shouldEnableUiYieldMode({
    required bool isAndroid,
    required bool appForeground,
    required bool running,
    bool activeInteraction = false,
  }) {
    if (!running) return false;
    if (isAndroid) {
      return activeInteraction || !appForeground;
    }
    return appForeground;
  }

  void _syncUiYieldMode() {
    if (_runnerOverride != null) return;
    PhotonBridge.instance.setUiYieldMode(
      shouldEnableUiYieldMode(
        isAndroid: Platform.isAndroid,
        appForeground: _appForeground,
        running: _running,
        activeInteraction: _hasActiveInteraction,
      ),
    );
  }

  void _cancelPendingEngineRelease() {
    _releaseEngineTimer?.cancel();
    _releaseEngineTimer = null;
  }

  void _scheduleEngineRelease() {
    _releaseEngineTimer?.cancel();
    if (_runnerOverride != null) return;
    // Round 204: Keep EXPORT_ENGINE warm for 45s after queue drains so consecutive
    // single-photo exports avoid Vulkan device & 38-pipeline cold-start recompilation.
    _releaseEngineTimer = Timer(const Duration(seconds: 45), () {
      _releaseEngineTimer = null;
      if (!_running && _queue.isEmpty && _runnerOverride == null) {
        unawaited(PhotonExportWorker.instance.releaseExportEngine());
      }
    });
  }

  /// Immediately releases the idle export GPU engine (e.g. on OS memory pressure).
  void releaseExportEngineIfIdle() {
    _cancelPendingEngineRelease();
    if (!_running && _queue.isEmpty && _runnerOverride == null) {
      unawaited(PhotonExportWorker.instance.releaseExportEngine());
    }
  }

  void setAppForeground(bool foreground) {
    _appForeground = foreground;
    if (!foreground) {
      // Round 199: Clear any interactive editing hold immediately on screen-off /
      // backgrounding so the export drain loop never stalls waiting for a UI gesture.
      _interactiveHoldUntil = null;
      _interactiveYieldTimer?.cancel();
      _interactiveYieldTimer = null;
      // Release idle export GPU engine promptly when backgrounded with empty queue.
      if (!_running && _queue.isEmpty && _runnerOverride == null) {
        releaseExportEngineIfIdle();
      }
    }
    _syncUiYieldMode();
  }

  Future<bool> isIgnoringBatteryOptimizations() async {
    if (!Platform.isAndroid || _runnerOverride != null) return true;
    try {
      final res = await _serviceChannel.invokeMethod<bool>('isIgnoringBatteryOptimizations');
      return res ?? true;
    } catch (_) {
      return true;
    }
  }

  Future<void> requestIgnoreBatteryOptimizations() async {
    if (!Platform.isAndroid || _runnerOverride != null) return;
    try {
      await _serviceChannel.invokeMethod('requestIgnoreBatteryOptimizations');
    } catch (_) {}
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
      // Round 204: Keep brief CPU/GPU throttle for 1.2s after leaving Camera/Editor for smooth pop transition.
      _unthrottleTimer = Timer(const Duration(milliseconds: 1200), () {
        if (!_cameraActive && _interactiveSessionCount == 0) {
          _applyBackgroundThrottle(false);
          _syncUiYieldMode();
        }
      });
    } else {
      _applyBackgroundThrottle(false);
    }
  }

  void setCameraActive(bool active, {bool deferUnthrottle = false}) {
    _cameraActive = active;
    _syncBackgroundThrottle(deferUnthrottle: deferUnthrottle);
    _syncUiYieldMode();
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
    _syncUiYieldMode();
    _interactiveYieldTimer?.cancel();
    _interactiveYieldTimer = Timer(hold + const Duration(milliseconds: 50), () {
      _interactiveYieldTimer = null;
      _syncUiYieldMode();
    });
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
    _cancelPendingEngineRelease();
    if (task.prepareItem != null) {
      _prepareCompleters[task.item.id] = Completer<void>();
      _queuedPrepareTasks[task.item.id] = task;
    }
    _queue.addLast(task);
    _batchTotal += 1;
    _syncPendingState();
    unawaited(_persistPendingQueue());
    unawaited(_syncNotification(pendingCount.value));
    if (!_running) {
      unawaited(_drainLoop());
    }
  }

  void enqueueBatch(Iterable<ExportQueueTask> tasks) {
    final list = tasks.toList();
    if (list.isEmpty) return;
    _cancelPendingEngineRelease();
    for (final t in list) {
      _queue.addLast(t);
    }
    _batchTotal += list.length;
    _syncPendingState();
    unawaited(_persistPendingQueue());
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

        _batchCompleted += 1;
        _syncPendingState();
        unawaited(_persistPendingQueue());
        await _syncNotification(pendingCount.value);
        // Round 183 (v1.3.3): On Android foreground batch exports, insert a brief 100ms breather
        // between consecutive photos so Android GC, GPU memory reclamation, and system UI
        // remain responsive. Round 199: Skip the breather while screen-off/backgrounded so
        // lock-screen exports finish faster with minimal wake-lock duration.
        if (Platform.isAndroid &&
            _appForeground &&
            _hasActiveInteraction &&
            _queue.isNotEmpty &&
            _runnerOverride == null) {
          await Future<void>.delayed(const Duration(milliseconds: 100));
        }
      }
    } finally {
      _running = false;
      _syncUiYieldMode();
      _syncPendingState();
      if (_queue.isEmpty) {
        _batchTotal = 0;
        _batchCompleted = 0;
        unawaited(_persistPendingQueue());
        if (_runnerOverride == null) {
          if (_appForeground) {
            _scheduleEngineRelease();
          } else {
            unawaited(PhotonExportWorker.instance.releaseExportEngine());
          }
        }
        await _stopNotification();
      }
    }
  }

  Future<File?> _pendingQueueFile() async {
    try {
      final override = _persistenceDirOverrideForTest;
      if (override != null) {
        return File('${override.path}${Platform.pathSeparator}export_queue_pending.json');
      }
      if (_runnerOverride != null) return null;
      final dir = await getApplicationSupportDirectory();
      return File('${dir.path}${Platform.pathSeparator}export_queue_pending.json');
    } catch (_) {
      return null;
    }
  }

  Future<void> _persistPendingQueue() {
    // Capture queue snapshot synchronously before chaining async file I/O so rapid
    // enqueue/complete transitions never race on the temp file or delete out-of-order.
    final entries = <Map<String, dynamic>>[];
    void addTask(ExportQueueTask? t) {
      if (t == null) return;
      // Only persist standard library-item exports (skip ephemeral camera prepare / custom runners).
      if (t.customRunner != null || t.skipExport || t.prepareItem != null) return;
      entries.add(<String, dynamic>{
        'item_id': t.item.id,
        'settings': t.settings.toJson(),
        if (t.exportBinningOverride != null) 'binning': t.exportBinningOverride!.wire,
      });
    }

    addTask(_activeTask);
    for (final t in _queue) {
      addTask(t);
    }
    final next = _persistChain.then((_) async {
      final file = await _pendingQueueFile();
      if (file == null) return;
      try {
        if (entries.isEmpty) {
          if (await file.exists()) {
            await file.delete();
          }
        } else {
          await file.parent.create(recursive: true);
          final tmp = File('${file.path}.tmp');
          await tmp.writeAsString(jsonEncode(entries), flush: true);
          await tmp.rename(file.path);
        }
      } catch (e) {
        debugPrint('[ExportQueueService] persist pending queue failed: $e');
      }
    });
    _persistChain = next.catchError((_) {});
    return next;
  }

  /// Round 199: Restores unfinished standard library exports if Android LMK terminated
  /// the process while the screen was locked, and automatically resumes draining them.
  Future<int> restorePendingExports(List<PhotoLibraryItem> libraryItems) async {
    if (_restoredPendingOnce) return 0;
    _restoredPendingOnce = true;
    final file = await _pendingQueueFile();
    if (file == null || !await file.exists()) return 0;
    try {
      final raw = await file.readAsString();
      final decoded = jsonDecode(raw);
      if (decoded is! List) {
        await file.delete();
        return 0;
      }
      final byId = <String, PhotoLibraryItem>{for (final it in libraryItems) it.id: it};
      final existingIds = <String>{
        if (_activeTask != null) _activeTask!.item.id,
        for (final t in _queue) t.item.id,
      };
      final restored = <ExportQueueTask>[];
      for (final entry in decoded) {
        if (entry is! Map) continue;
        final itemId = entry['item_id'] as String?;
        final settingsMap = entry['settings'];
        if (itemId == null || settingsMap is! Map) continue;
        if (existingIds.contains(itemId)) continue;
        final item = byId[itemId];
        if (item == null) continue;
        final settings = ExportSettings.fromJson(Map<String, dynamic>.from(settingsMap));
        final binningWire = entry['binning'] as String?;
        final binning = binningWire != null ? PixelBinningMode.fromWire(binningWire) : null;
        restored.add(ExportQueueTask(
          item: item,
          settings: settings,
          exportBinningOverride: binning,
        ));
        existingIds.add(itemId);
      }
      if (restored.isEmpty) {
        await file.delete();
        return 0;
      }
      enqueueBatch(restored);
      return restored.length;
    } catch (e) {
      debugPrint('[ExportQueueService] restore pending queue failed: $e');
      return 0;
    }
  }

  Future<void> _syncNotification(int remaining) async {
    if (!Platform.isAndroid || _runnerOverride != null) return;
    try {
      if (remaining <= 0) {
        await _serviceChannel.invokeMethod('stopNotification');
      } else {
        final total = _batchTotal >= remaining ? _batchTotal : remaining;
        final completed = (total - remaining).clamp(0, total);
        await _serviceChannel.invokeMethod('updateNotification', {
          'remaining': remaining,
          'total': total,
          'completed': completed,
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

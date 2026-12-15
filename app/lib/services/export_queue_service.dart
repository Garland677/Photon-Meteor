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

  /// Waits for an in-flight/queued `prepareItem` step (such as multi-frame HDR DNG merge
  /// and MediaStore sync) to finish for [itemId] before opening the RAW in EditorPage.
  Future<void> waitForItemPrepared(
    String itemId, {
    Duration timeout = const Duration(seconds: 20),
  }) async {
    final c = _prepareCompleters[itemId];
    if (c == null || c.isCompleted) return;
    try {
      await c.future.timeout(timeout);
    } catch (_) {}
  }

  bool _running = false;
  bool _cameraActive = false;
  bool _captureInProgress = false;
  ExportQueueTask? _activeTask;
  String _notifTitle = 'Photon Meteor';
  String Function(int remaining) _notifBodyBuilder = (n) => 'Remaining: $n';
  ExportTaskRunner? _runnerOverride;

  bool get isCameraActive => _cameraActive;
  bool get isCaptureInProgress => _captureInProgress;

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
  void configureForTest({ExportTaskRunner? runner}) {
    _unthrottleTimer?.cancel();
    _unthrottleTimer = null;
    _runnerOverride = runner;
    _queue.clear();
    _activeTask = null;
    _running = false;
    _cameraActive = false;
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

  void setCameraActive(bool active, {bool deferUnthrottle = false}) {
    _cameraActive = active;
    _unthrottleTimer?.cancel();
    _unthrottleTimer = null;
    if (active) {
      PhotonBridge.instance.setBackgroundThrottle(true);
    } else {
      // Lift background throttling immediately once camera is no longer active so
      // queued exports & merges run at full speed without artificial 600ms lag.
      PhotonBridge.instance.setBackgroundThrottle(false);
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
    try {
      while (_queue.isNotEmpty) {
        // Yield only during the brief hardware exposure window so capture never stalls.
        while (_captureInProgress) {
          await Future<void>.delayed(const Duration(milliseconds: 120));
        }
        // Keep queue running continuously (never suspend) with a 1-frame breather while camera is active.
        if (_cameraActive) {
          await Future<void>.delayed(const Duration(milliseconds: 16));
          while (_captureInProgress) {
            await Future<void>.delayed(const Duration(milliseconds: 60));
          }
        }
        if (_queue.isEmpty) break;
        final current = _queue.removeFirst();
        _activeTask = current;
        _syncPendingState();
        await _syncNotification(pendingCount.value);

        try {
          if (_runnerOverride != null) {
            if (current.prepareItem != null) {
              try {
                await current.prepareItem!(current.item);
              } finally {
                final c = _prepareCompleters.remove(current.item.id);
                if (c != null && !c.isCompleted) {
                  c.complete();
                }
              }
            }
            if (!current.skipExport) {
              await _runnerOverride!(current);
            }
          } else {
            var activeItem = current.item;
            if (current.prepareItem != null) {
              try {
                activeItem = await current.prepareItem!(activeItem);
                await LibraryStore.instance.updateItem(activeItem.id, (_) => activeItem);
                current.onItemUpdated?.call(activeItem);
              } finally {
                final c = _prepareCompleters.remove(current.item.id);
                if (c != null && !c.isCompleted) {
                  c.complete();
                }
              }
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
                readableSourceOverride: current.readableSourceOverride,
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
                    readableSourceOverride: current.readableSourceOverride,
                    deleteOldImmediately: false,
                  );
                }
              } else {
                refreshed = await LibraryStore.instance.refreshThumbnail(
                  activeItem,
                  readableSourceOverride: current.readableSourceOverride,
                  deleteOldImmediately: false,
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
            if (!stillQueued) {
              StorageService.deleteCameraCaptureCacheFile(overridePath);
            }
          }
        }

        _syncPendingState();
        await _syncNotification(pendingCount.value);
      }
    } finally {
      _running = false;
      _syncPendingState();
      if (_queue.isEmpty) {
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

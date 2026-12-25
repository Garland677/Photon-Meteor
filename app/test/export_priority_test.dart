import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/services/export_queue_service.dart';
import 'package:photon_meteor/services/export_service.dart';
import 'package:photon_meteor/services/library_store.dart';

PhotoLibraryItem _makeItem(String id, {String displayName = 'IMG'}) {
  return PhotoLibraryItem(
    id: id,
    sourcePath: '/tmp/$id.jpg',
    displayName: displayName,
    isRaw: false,
    document: EditDocument.defaults(),
    importedAtMs: 1000,
  );
}

void main() {
  group('Round 198 ExportQueueService editor priority & non-blocking prepare', () {
    test('nested interactive sessions & camera state share unified throttle without clobbering', () {
      final throttleEvents = <bool>[];
      final queue = ExportQueueService.instance;
      queue.configureForTest(
        runner: (_) async => '/tmp/out.jpg',
        throttleObserver: throttleEvents.add,
      );

      // Camera active -> throttled
      queue.setCameraActive(true);
      expect(throttleEvents.last, isTrue);

      // Enter EditorPage -> still throttled; leaving CameraPage must NOT unthrottle
      queue.enterInteractiveSession();
      expect(queue.interactiveSessionCount, 1);
      queue.setCameraActive(false, deferUnthrottle: false);
      expect(throttleEvents.last, isTrue);

      // Nested push into RawEngineerPage -> count 2
      queue.enterInteractiveSession();
      expect(queue.interactiveSessionCount, 2);

      // Pop RawEngineerPage -> count 1, still throttled
      queue.leaveInteractiveSession(deferUnthrottle: false);
      expect(queue.interactiveSessionCount, 1);
      expect(throttleEvents.last, isTrue);

      // Pop EditorPage -> count 0, now unthrottled cleanly
      queue.leaveInteractiveSession(deferUnthrottle: false);
      expect(queue.interactiveSessionCount, 0);
      expect(throttleEvents.last, isFalse);
    });

    test('waitForItemPrepared promotes tail item ahead of active export without duplicate prepare', () async {
      final queue = ExportQueueService.instance;
      final firstExportGate = Completer<void>();
      final exportedItems = <PhotoLibraryItem>[];
      var tailPrepareCalls = 0;

      queue.configureForTest(
        runner: (task) async {
          if (task.item.id == 'p1') {
            await firstExportGate.future;
          }
          exportedItems.add(task.item);
          return '/tmp/${task.item.id}.jpg';
        },
      );

      queue.enqueue(
        ExportQueueTask(
          item: _makeItem('p1', displayName: 'first'),
          settings: const ExportSettings(),
        ),
      );
      queue.enqueue(
        ExportQueueTask(
          item: _makeItem('p2', displayName: 'tail_raw'),
          settings: const ExportSettings(),
          prepareItem: (item) async {
            tailPrepareCalls += 1;
            return item.copyWith(displayName: 'tail_prepared', isRaw: true);
          },
        ),
      );

      // Wait briefly so p1 is actively exporting and blocked on firstExportGate.
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(exportedItems, isEmpty);

      // User taps p2 on HomePage while p1 is still exporting: p2 must prepare immediately!
      await queue.waitForItemPrepared('p2', timeout: const Duration(seconds: 2));
      expect(tailPrepareCalls, 1);
      expect(exportedItems, isEmpty); // p1 is still running!

      // Release p1 and wait for queue to drain.
      firstExportGate.complete();
      for (var i = 0; i < 50 && queue.pendingCount.value > 0; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 20));
      }

      expect(queue.pendingCount.value, 0);
      // p2 must NOT run prepareItem a second time, and export must receive the prepared item.
      expect(tailPrepareCalls, 1);
      expect(exportedItems.map((e) => e.displayName).toList(), ['first', 'tail_prepared']);
      expect(exportedItems.last.isRaw, isTrue);
    });

    test('notifyInteractiveActivity holds dispatching next export until interaction settles', () async {
      final queue = ExportQueueService.instance;
      final firstGate = Completer<void>();
      final started = <String>[];

      queue.configureForTest(
        runner: (task) async {
          started.add(task.item.id);
          if (task.item.id == 'a') {
            await firstGate.future;
          }
          return '/tmp/${task.item.id}.jpg';
        },
      );

      queue.enqueue(ExportQueueTask(item: _makeItem('a'), settings: const ExportSettings()));
      queue.enqueue(ExportQueueTask(item: _makeItem('b'), settings: const ExportSettings()));

      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(started, ['a']);

      // User drags slider -> hold next export dispatch for 250ms.
      queue.notifyInteractiveActivity(hold: const Duration(milliseconds: 250));
      firstGate.complete();

      await Future<void>.delayed(const Duration(milliseconds: 100));
      // Task 'b' must still be held during interactive window.
      expect(started, ['a']);

      // After hold expires, task 'b' dispatches automatically.
      for (var i = 0; i < 40 && queue.pendingCount.value > 0; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 25));
      }
      expect(started, ['a', 'b']);
      expect(queue.pendingCount.value, 0);
    });
  });
}

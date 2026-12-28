import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/export_queue_service.dart';
import 'package:photon_meteor/services/storage_service.dart';

void main() {
  group('Round 182: Transient cache leases & external thumbnail-clear detection', () {
    test('isManagedTransientCachePath matches only uri_read and heic_cache', () {
      expect(
        StorageService.isManagedTransientCachePath('/data/user/0/app/cache/uri_read/src_abc.dng'),
        isTrue,
      );
      expect(
        StorageService.isManagedTransientCachePath(r'C:\Users\me\AppData\Local\Temp\heic_cache\heic_123.png'),
        isTrue,
      );
      expect(
        StorageService.isManagedTransientCachePath('/storage/emulated/0/DCIM/Camera/IMG_001.dng'),
        isFalse,
      );
      expect(
        StorageService.isManagedTransientCachePath('/data/user/0/app/cache/photon_thumbs/p1.png'),
        isFalse,
      );
      expect(
        StorageService.isManagedTransientCachePath('content://media/external/images/media/42'),
        isFalse,
      );
    });

    test('acquireReadablePath/releaseReadablePath ref-counts transient files and never deletes external files', () async {
      final root = await Directory.systemTemp.createTemp('pm_r182_lease_');
      try {
        final uriReadDir = Directory('${root.path}${Platform.pathSeparator}uri_read');
        await uriReadDir.create(recursive: true);
        final cachedRaw = File('${uriReadDir.path}${Platform.pathSeparator}src_test.dng');
        await cachedRaw.writeAsBytes([1, 2, 3, 4], flush: true);

        final externalRaw = File('${root.path}${Platform.pathSeparator}external_photo.dng');
        await externalRaw.writeAsBytes([9, 8, 7, 6], flush: true);

        // Acquiring an external file never deletes it on release
        final extPath = await StorageService.instance.acquireReadablePath(externalRaw.path);
        expect(extPath, externalRaw.path);
        await StorageService.instance.releaseReadablePath(extPath);
        expect(externalRaw.existsSync(), isTrue);

        // Ref-counting a managed uri_read/ file keeps it until last lease releases
        final p1 = await StorageService.instance.acquireReadablePath(cachedRaw.path);
        final p2 = await StorageService.instance.acquireReadablePath(cachedRaw.path);
        expect(p1, cachedRaw.path);
        expect(p2, cachedRaw.path);

        await StorageService.instance.releaseReadablePath(p1);
        expect(cachedRaw.existsSync(), isTrue, reason: 'second lease still active');

        await StorageService.instance.releaseReadablePath(p2);
        expect(cachedRaw.existsSync(), isFalse, reason: 'last lease released -> deleted immediately');
      } finally {
        if (await root.exists()) {
          await root.delete(recursive: true);
        }
      }
    });

    test('areAllThumbnailsExternallyCleared accurately detects full external thumbnail wipe', () async {
      final root = await Directory.systemTemp.createTemp('pm_r182_thumbs_');
      try {
        final thumb1 = File('${root.path}${Platform.pathSeparator}t1.png');
        final thumb2 = File('${root.path}${Platform.pathSeparator}t2.png');
        await thumb1.writeAsBytes([0x89, 0x50, 0x4E, 0x47], flush: true);
        await thumb2.writeAsBytes([0x89, 0x50, 0x4E, 0x47], flush: true);

        final items = [
          PhotoLibraryItem(
            id: 'p1',
            sourcePath: '/external/a.dng',
            displayName: 'a.dng',
            importedAtMs: 1,
            document: EditDocument.defaults(),
            thumbnailPath: thumb1.path,
          ),
          PhotoLibraryItem(
            id: 'p2',
            sourcePath: '/external/b.dng',
            displayName: 'b.dng',
            importedAtMs: 2,
            document: EditDocument.defaults(),
            thumbnailPath: thumb2.path,
          ),
        ];

        // Both exist -> false
        expect(HomePage.areAllThumbnailsExternallyCleared(items, const {}), isFalse);

        // Delete only one -> false (not all cleared)
        await thumb1.delete();
        expect(HomePage.areAllThumbnailsExternallyCleared(items, const {}), isFalse);

        // Delete all -> true
        await thumb2.delete();
        expect(HomePage.areAllThumbnailsExternallyCleared(items, const {}), isTrue);

        // If all originals are also missing -> false (nothing rebuildable)
        expect(HomePage.areAllThumbnailsExternallyCleared(items, const {'p1', 'p2'}), isFalse);

        // Items with no recorded thumbnailPath yet -> false
        final uninitialized = <PhotoLibraryItem>[
          PhotoLibraryItem(
            id: 'p3',
            sourcePath: '/external/c.dng',
            displayName: 'c.dng',
            importedAtMs: 3,
            document: EditDocument.defaults(),
          ),
        ];
        expect(HomePage.areAllThumbnailsExternallyCleared(uninitialized, const {}), isFalse);
      } finally {
        if (await root.exists()) {
          await root.delete(recursive: true);
        }
      }
    });

    test('Round 204: Android export yields GPU only during active interaction or background, running full speed when idle foreground', () {
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: true,
          running: true,
          activeInteraction: false,
        ),
        isFalse,
      );
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: true,
          running: true,
          activeInteraction: true,
        ),
        isTrue,
      );
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: false,
          running: true,
        ),
        isTrue,
      );
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: true,
          running: false,
        ),
        isFalse,
      );
      // Desktop only enables UI yield when foreground + running
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: false,
          appForeground: false,
          running: true,
        ),
        isFalse,
      );
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: false,
          appForeground: true,
          running: true,
        ),
        isTrue,
      );
    });
  });
}

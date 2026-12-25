import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/app_update_service.dart';
import 'package:photon_meteor/services/camera_auto_calibrator.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/storage_service.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('Round 189 (v1.3.5): Camera2 API metadata, calibration badges & Windows import', () {
    test('AppUpdateService default version is 1.3.5', () {
      expect(AppUpdateService.instance.currentVersion, '1.3.5');
    });

    test('CameraCaptureResult.fromMap parses HDR Camera2 API metadata', () {
      final cap = CameraCaptureResult.fromMap({
        'uri': 'content://media/1',
        'readablePath': '/tmp/base.dng',
        'displayName': 'PM_TEST.dng',
        'isRaw': true,
        'width': 4000,
        'height': 3000,
        'hdrFramePaths': ['/tmp/base.dng', '/tmp/hdr1.pmraw'],
        'hdrFrameExposureProducts': [1.0, 0.25],
        'hdrDynamicWhiteLevels': [4095, 4080],
        'hdrNoiseProfiles': [
          [
            [1.2e-4, 2.5e-6],
            [1.1e-4, 2.3e-6],
          ],
          null,
        ],
        'hdrOisShiftsPx': [
          [0.0, 0.0],
          [1.5, -2.25],
        ],
        'hdrRollingShutterSkewNs': [18500000, 18500000],
        'hdrExtendStops': 3,
      });

      expect(cap.hdrDynamicWhiteLevels, [4095, 4080]);
      expect(cap.hdrNoiseProfiles.length, 2);
      expect(cap.hdrNoiseProfiles[0]!.first, [1.2e-4, 2.5e-6]);
      expect(cap.hdrNoiseProfiles[1], isNull);
      expect(cap.hdrOisShiftsPx[1], [1.5, -2.25]);
      expect(cap.hdrRollingShutterSkewNs, [18500000, 18500000]);
    });

    test('CameraAutoCalibrator.formatCamera2ApiBadges formats active & empty LSC cleanly', () {
      final activeStr = CameraAutoCalibrator.formatCamera2ApiBadges({
        'supportsRaw': true,
        'lscAvailable': true,
        'lscIsIdentity': false,
        'lscMaxGain': 2.45,
        'noiseProfileAvailable': true,
        'dynWhiteLevel': 4092,
        'hotPixelMapCount': 14,
        'oisModeActive': true,
        'oisSampleCount': 8,
        'rollingShutterMs': 17.4,
      }, isZh: true);
      expect(activeStr, contains('LSC 2.45x'));
      expect(activeStr, contains('NoiseProfile'));
      expect(activeStr, contains('DynWL 4092'));
      expect(activeStr, contains('BadPx 14'));
      expect(activeStr, contains('OIS(8)'));
      expect(activeStr, contains('RS 17.4ms'));

      final emptyLscStr = CameraAutoCalibrator.formatCamera2ApiBadges({
        'supportsRaw': true,
        'lscAvailable': true,
        'lscIsIdentity': true,
        'lscMaxGain': 1.0,
      }, isZh: true);
      expect(emptyLscStr, 'LSC=空(1.0x)');
    });

    test('HomePage.filterSupportedExternalImportPaths filters extensions and directories', () {
      final tmpDir = Directory.systemTemp.createTempSync('pm_r189_filter_');
      try {
        final subDir = Directory('${tmpDir.path}${Platform.pathSeparator}folder.jpg')
          ..createSync();
        final filtered = HomePage.filterSupportedExternalImportPaths([
          'C:\\Photos\\a.JPG',
          'C:\\Photos\\b.dng',
          'C:\\Photos\\c.pmre',
          'C:\\Photos\\d.txt',
          'C:\\Photos\\a.jpg', // duplicate case-insensitive
          subDir.path, // directory with .jpg name must be excluded
          '',
        ]);
        expect(filtered, [
          'C:\\Photos\\a.JPG',
          'C:\\Photos\\b.dng',
          'C:\\Photos\\c.pmre',
        ]);
      } finally {
        tmpDir.deleteSync(recursive: true);
      }
    });

    testWidgets('HomePage imports dropped files and Ctrl+V clipboard copy marked as PMCamera', (tester) async {
      final tmpDir = Directory.systemTemp.createTempSync('pm_r189_home_');
      final store = LibraryStore.instance;
      store.setTestStorageDir(tmpDir);

      final droppedFile = File('${tmpDir.path}${Platform.pathSeparator}drop_test.jpg')
        ..writeAsBytesSync([0xFF, 0xD8, 0xFF, 0xD9]);
      final pmCamDir = Directory('${tmpDir.path}${Platform.pathSeparator}PMCamera')
        ..createSync();
      final clipCopyFile = File('${pmCamDir.path}${Platform.pathSeparator}PM_CLIP_20261224.png')
        ..writeAsBytesSync([0x89, 0x50, 0x4E, 0x47]);

      const storageChannel = MethodChannel('com.photonmeteor/storage');
      const pathProviderChannel = MethodChannel('plugins.flutter.io/path_provider');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        pathProviderChannel,
        (MethodCall call) async => tmpDir.path,
      );
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        storageChannel,
        (MethodCall call) async {
          if (call.method == 'readClipboardImage') {
            return {
              'kind': 'clipboard_copy',
              'paths': [clipCopyFile.path],
            };
          }
          return null;
        },
      );

      addTearDown(() async {
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(storageChannel, null);
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(pathProviderChannel, null);
        store.setTestStorageDir(null);
        if (tmpDir.existsSync()) {
          tmpDir.deleteSync(recursive: true);
        }
      });

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
            initialItems: const [],
          ),
        ),
      );
      await tester.pumpAndSettle();

      // 1) Simulate Windows WM_DROPFILES -> onFilesDropped
      final dropCall = const StandardMethodCodec().encodeMethodCall(
        MethodCall('onFilesDropped', [droppedFile.path, '${tmpDir.path}/ignored.txt']),
      );
      await tester.runAsync(() async {
        await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
          'com.photonmeteor/window',
          dropCall,
          (_) {},
        );
        await Future<void>.delayed(const Duration(milliseconds: 150));
      });
      await tester.pumpAndSettle();

      final itemsAfterDrop = await tester.runAsync(() => store.loadAll());
      expect(
        itemsAfterDrop!.any((it) => it.sourcePath == droppedFile.path && !it.capturedByCamera),
        isTrue,
      );

      // 2) Verify StorageService.readWindowsClipboardImageToPmCamera + Ctrl+V import marks PMCamera
      final clipDirect = await tester.runAsync(
        () => StorageService.instance.readWindowsClipboardImageToPmCamera(
          overridePmCameraDir: pmCamDir.path,
        ),
      );
      expect(clipDirect, isNotNull);
      expect(clipDirect!.kind, 'clipboard_copy');
      expect(clipDirect.paths, [clipCopyFile.path]);

      await tester.runAsync(() async {
        await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
        await tester.sendKeyDownEvent(LogicalKeyboardKey.keyV);
        await tester.sendKeyUpEvent(LogicalKeyboardKey.keyV);
        await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
        await Future<void>.delayed(const Duration(milliseconds: 150));
      });
      await tester.pumpAndSettle();

      final itemsAfterPaste = await tester.runAsync(() => store.loadAll());
      final pasted = itemsAfterPaste!.where((it) => it.sourcePath == clipCopyFile.path).toList();
      expect(pasted.length, 1);
      expect(pasted.first.capturedByCamera, isTrue);
    });
  });
}

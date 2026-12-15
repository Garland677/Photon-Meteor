import 'dart:convert';
import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/models/spectral_init.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/pages/editor_page.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/app_update_service.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/services/camera_lens_calibration_store.dart';
import 'package:photon_meteor/services/export_queue_service.dart';
import 'package:photon_meteor/services/export_service.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/preset_store.dart';
import 'package:photon_meteor/theme/app_theme.dart';
import 'package:photon_meteor/widgets/glow_assets.dart';
import 'package:photon_meteor/widgets/tactile_ruler_slider.dart';

void main() {
  group('Round-85: Core Version Update Service & HomePage UI', () {
    test('AppUpdateService parses 3-part semver, fixed asset names, and check states', () async {
      expect(AppUpdateService.parseThreePartVersion('1.2.2'), [1, 2, 2]);
      expect(AppUpdateService.parseThreePartVersion('v1.10.0'), [1, 10, 0]);
      expect(AppUpdateService.parseThreePartVersion('1.2'), isNull);
      expect(AppUpdateService.parseThreePartVersion('1.2.2-beta'), isNull);

      expect(AppUpdateService.compareSemver('1.2.3', '1.2.2'), greaterThan(0));
      expect(AppUpdateService.compareSemver('1.10.0', '1.2.9'), greaterThan(0));
      expect(AppUpdateService.compareSemver('1.2.2', '1.2.2'), 0);
      expect(AppUpdateService.compareSemver('1.2.1', '1.2.2'), lessThan(0));

      final androidSvc = AppUpdateService(isAndroidOverride: true, isWindowsOverride: false);
      expect(androidSvc.expectedAssetName('1.2.2'), 'Photon-Meteor-v1.2.2-android-arm64.apk');

      final winSvc = AppUpdateService(isAndroidOverride: false, isWindowsOverride: true);
      expect(winSvc.expectedAssetName('1.2.2'), 'Photon-Meteor-v1.2.2-windows-x64.zip');
      expect(winSvc.currentVersion, '1.2.3');

      // 1. Newer release available -> updateAvailable + hasNewerVersion
      final svcUpdate = AppUpdateService(
        isAndroidOverride: true,
        isWindowsOverride: false,
        releasesFetcher: () async => [
          {
            'tag_name': '1.2.1',
            'draft': false,
            'prerelease': false,
            'assets': [
              {
                'name': 'Photon-Meteor-v1.2.1-android-arm64.apk',
                'browser_download_url':
                    'https://github.com/Garland677/Photon-Meteor/releases/download/1.2.1/Photon-Meteor-v1.2.1-android-arm64.apk',
                'size': 1024,
              },
            ],
          },
          {
            'tag_name': '1.3.0',
            'draft': false,
            'prerelease': false,
            'assets': [
              {
                'name': 'Photon-Meteor-v1.3.0-android-arm64.apk',
                'browser_download_url':
                    'https://github.com/Garland677/Photon-Meteor/releases/download/1.3.0/Photon-Meteor-v1.3.0-android-arm64.apk',
                'size': 2048,
              },
            ],
          },
          {
            'tag_name': '1.2.2',
            'draft': false,
            'prerelease': false,
            'assets': [],
          },
        ],
      );
      final st1 = await svcUpdate.checkForUpdates(currentVersion: '1.2.2', force: true);
      expect(st1, UpdateCheckStatus.updateAvailable);
      expect(svcUpdate.hasNewerVersion, isTrue);
      // Versions below 1.2.2 are filtered out because they lack in-app networking/update support
      expect(svcUpdate.releases.map((r) => r.version).toList(), ['1.3.0', '1.2.2']);
      expect(svcUpdate.isVersionNewer('1.3.0'), isTrue);
      expect(svcUpdate.isVersionNewer('1.2.2'), isFalse);
      expect(svcUpdate.isVersionNewer('1.2.1'), isFalse);
      // Fallback canonical URL for release without explicit assets list
      expect(
        svcUpdate.releases[1].downloadUrl,
        'https://github.com/Garland677/Photon-Meteor/releases/download/1.2.2/Photon-Meteor-v1.2.2-android-arm64.apk',
      );

      // 2. Same or older releases -> upToDate
      final st2 = await svcUpdate.checkForUpdates(currentVersion: '1.3.0', force: true);
      expect(st2, UpdateCheckStatus.upToDate);
      expect(svcUpdate.hasNewerVersion, isFalse);

      // 3. Network failure -> connectionFailed
      final svcFail = AppUpdateService(
        releasesFetcher: () async => throw const SocketException('No route to host'),
      );
      final st3 = await svcFail.checkForUpdates(currentVersion: '1.2.2', force: true);
      expect(st3, UpdateCheckStatus.connectionFailed);
      expect(svcFail.hasNewerVersion, isFalse);
    });

    test('AppUpdateService enforces single concurrent download, allows re-downloading current version, and cleans cache', () async {
      final tmpDir = Directory.systemTemp.createTempSync('photon_r85_upd_cache_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });

      final downloadGate = Completer<void>();
      File? capturedFile;
      String? installedVersion;

      final svc = AppUpdateService(
        isAndroidOverride: false,
        isWindowsOverride: true,
        releasesFetcher: () async => [
          {'tag_name': '1.2.3', 'draft': false, 'prerelease': false, 'assets': []},
          {'tag_name': '1.2.2', 'draft': false, 'prerelease': false, 'assets': []},
          {'tag_name': '1.2.1', 'draft': false, 'prerelease': false, 'assets': []},
        ],
        assetDownloader: (release, onProgress) async {
          onProgress(0.25);
          await downloadGate.future;
          final f = File('${tmpDir.path}/${release.assetName}');
          f.writeAsBytesSync([1, 2, 3, 4]);
          capturedFile = f;
          onProgress(1.0);
          return f;
        },
        packageInstaller: (release, file) async {
          expect(file.existsSync(), isTrue);
          installedVersion = release.version;
          return true;
        },
      );

      await svc.checkForUpdates(currentVersion: '1.2.2', force: true);
      expect(svc.releases.any((r) => r.version == '1.2.1'), isFalse);
      final currentRel = svc.releases.firstWhere((r) => r.version == '1.2.2');
      final otherRel = svc.releases.firstWhere((r) => r.version == '1.2.3');

      // Re-downloading current version is allowed
      final firstFuture = svc.downloadAndInstall(currentRel);
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(svc.isDownloading, isTrue);
      expect(svc.downloadingVersion, '1.2.2');
      expect(svc.downloadProgress, closeTo(0.25, 0.01));

      // Concurrent second download is rejected while first is active
      final secondAccepted = await svc.downloadAndInstall(otherRel);
      expect(secondAccepted, isFalse);
      expect(svc.downloadingVersion, '1.2.2');

      downloadGate.complete();
      final firstResult = await firstFuture;
      expect(firstResult, isTrue);
      expect(installedVersion, '1.2.2');
      expect(svc.isDownloading, isFalse);
      // Cache must be cleaned up after update completes
      expect(capturedFile, isNotNull);
      expect(capturedFile!.existsSync(), isFalse);
    });

    testWidgets('HomePage shows green dot on Settings gear center, status text, and version selector dialog', (WidgetTester tester) async {
      tester.view.physicalSize = const Size(420, 880);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final tmpDir = Directory.systemTemp.createTempSync('photon_r85_home_upd_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });

      final dlGate = Completer<void>();
      final updateSvc = AppUpdateService(
        isAndroidOverride: true,
        isWindowsOverride: false,
        resultDirOverride: tmpDir,
        releasesFetcher: () async => [
          {
            'tag_name': '1.3.0',
            'name': 'Photon Meteor 1.3.0',
            'body': '- 修复安卓端联网检查\n- 优化闪光预备对焦',
            'draft': false,
            'prerelease': false,
            'assets': [],
          },
          {
            'tag_name': '1.2.2',
            'name': '1.2.2',
            'body': '',
            'draft': false,
            'prerelease': false,
            'assets': [],
          },
        ],
        assetDownloader: (release, onProgress) async {
          onProgress(0.6);
          await dlGate.future;
          final f = File('${tmpDir.path}/${release.assetName}');
          f.writeAsBytesSync([0x50, 0x4b]);
          onProgress(1.0);
          return f;
        },
        packageInstaller: (release, file) async => true,
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.dark,
            onThemeChanged: (_) {},
            overrideLocale: const Locale('zh'),
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
            initialItems: const [],
            updateService: updateSvc,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // 1. Settings gear icon center shows fluorescent green dot when update available
      expect(find.byKey(const ValueKey<String>('home_settings_update_dot')), findsOneWidget);

      // 2. Open Settings dialog -> Core Version shows "可以更新" and version selector button
      await tester.tap(find.byKey(const ValueKey<String>('home_settings_btn')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('settings_version_status_text')), findsOneWidget);
      expect(find.text('可以更新'), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('settings_version_select_btn')), findsOneWidget);

      // 3. Open version selector dialog -> newer version has left green dot, current version does not
      await tester.tap(find.byKey(const ValueKey<String>('settings_version_select_btn')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('version_newer_dot_1.3.0')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('version_newer_dot_1.2.2')), findsNothing);
      expect(find.byKey(const ValueKey<String>('version_item_1.3.0')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('version_item_1.2.2')), findsOneWidget);

      // 4. Tap version row 1.3.0 -> opens Release detail dialog with notes, download button & X cancel button
      await tester.tap(find.byKey(const ValueKey<String>('version_item_1.3.0')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('version_detail_dialog_1.3.0')), findsOneWidget);
      expect(find.textContaining('优化闪光预备对焦'), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('version_download_btn_1.3.0')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('version_detail_cancel_btn')), findsOneWidget);

      // 5. Tap download inside detail dialog -> bottom-to-top progress fill appears at 60%
      await tester.tap(find.byKey(const ValueKey<String>('version_download_btn_1.3.0')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));

      final fillFinder = find.byKey(const ValueKey<String>('version_download_progress_fill'));
      expect(fillFinder, findsOneWidget);
      final fillBox = tester.widget<FractionallySizedBox>(fillFinder);
      expect(fillBox.heightFactor, closeTo(0.6, 0.05));

      dlGate.complete();
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('version_download_progress_fill')), findsNothing);

      // 6. Tap X cancel button -> closes detail dialog, returning to version list
      await tester.tap(find.byKey(const ValueKey<String>('version_detail_cancel_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('version_detail_dialog_1.3.0')), findsNothing);
      expect(find.byKey(const ValueKey<String>('version_item_1.2.2')), findsOneWidget);
    });

    test('Windows updater script & pending update result marker lifecycle', () async {
      final tmpDir = Directory.systemTemp.createTempSync('photon_r86_win_res_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });

      final script = AppUpdateService.buildWindowsUpdateScript(
        targetPid: 4321,
        zipPath: r'C:\Temp\update.zip',
        extractDir: r'C:\Temp\extracted',
        installDir: r'C:\Program Files\PhotonMeteor',
        exeName: 'photon_meteor.exe',
        cacheDir: r'C:\Temp\photon_meteor_update',
        resultFilePath: '${tmpDir.path}${Platform.pathSeparator}${AppUpdateService.pendingUpdateResultFileName}',
        targetVersion: '1.2.3',
      );
      expect(script, contains('try {'));
      expect(script, contains('catch {'));
      expect(script, contains('finally {'));
      expect(script, contains('Start-Process -FilePath \$exePath'));
      expect(script, contains('ConvertTo-Json -Compress'));
      expect(script, contains('rmdir /s /q'));

      final svc = AppUpdateService(
        isAndroidOverride: false,
        isWindowsOverride: true,
        resultDirOverride: tmpDir,
      );
      final marker = await svc.resolvePendingUpdateResultFile();
      await marker.writeAsString('{"status":"success","targetVersion":"1.2.3","error":""}');

      final firstRead = await svc.consumePendingUpdateResult();
      expect(firstRead, isNotNull);
      expect(firstRead!.success, isTrue);
      expect(firstRead.targetVersion, '1.2.3');
      // Marker must be deleted after consumption
      expect(marker.existsSync(), isFalse);
      expect(await svc.consumePendingUpdateResult(), isNull);
    });

    testWidgets('HomePage displays update success and failure dialogs after Windows restart', (WidgetTester tester) async {
      final tmpDir = Directory.systemTemp.createTempSync('photon_r86_home_res_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });

      final marker = File('${tmpDir.path}${Platform.pathSeparator}${AppUpdateService.pendingUpdateResultFileName}');
      marker.writeAsStringSync('{"status":"failed","targetVersion":"1.3.0","error":"Access denied"}');

      final svc = AppUpdateService(
        isAndroidOverride: false,
        isWindowsOverride: true,
        resultDirOverride: tmpDir,
        releasesFetcher: () async => [],
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.dark,
            onThemeChanged: (_) {},
            overrideLocale: const Locale('zh'),
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
            initialItems: const [],
            updateService: svc,
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('update_result_dialog')), findsOneWidget);
      expect(find.text('更新失败'), findsOneWidget);
      expect(find.textContaining('Access denied'), findsOneWidget);

      await tester.tap(find.byKey(const ValueKey<String>('update_result_ok_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('update_result_dialog')), findsNothing);
    });
  });

  group('Round-85: Camera Flash Split Button, Settings Export Pixels & Reset', () {
    testWidgets('CameraPage splits outer 1/3 flash button symmetrically in right/left-handed modes and toggles flash state', (WidgetTester tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Right-handed mode: shutter is inner 2/3 (left), flash is outer 1/3 (right, closer to phone edge)
      final groupRight = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      final shutterRight = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_btn')));
      final flashRight = tester.getRect(find.byKey(const ValueKey<String>('camera_flash_btn')));

      expect(shutterRight.width / groupRight.width, closeTo(2.0 / 3.0, 0.03));
      expect(flashRight.width / groupRight.width, closeTo(1.0 / 3.0, 0.03));
      expect(shutterRight.right, closeTo(flashRight.left, 1.0));
      expect(flashRight.right, closeTo(groupRight.right, 1.0));

      // Toggle to left-handed mode by tapping sub-preview -> flash mirrors to outer left 1/3
      await tester.tap(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 350));

      final groupLeft = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      final shutterLeft = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_btn')));
      final flashLeft = tester.getRect(find.byKey(const ValueKey<String>('camera_flash_btn')));

      expect(shutterLeft.width / groupLeft.width, closeTo(2.0 / 3.0, 0.03));
      expect(flashLeft.width / groupLeft.width, closeTo(1.0 / 3.0, 0.03));
      expect(flashLeft.left, closeTo(groupLeft.left, 1.0));
      expect(flashLeft.right, closeTo(shutterLeft.left, 1.0));

      // Tapping flash button in non-native test mode transitions off -> ready -> off cleanly
      await tester.tap(find.byKey(const ValueKey<String>('camera_flash_btn')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('camera_flash_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('camera_flash_btn')), findsOneWidget);
    });

    test('CameraExportPixels persists in AppSettingsStore and ExportQueueTask supports skipExport & 4-in-1 override without mutating document', () async {
      final tmpDir = Directory.systemTemp.createTempSync('photon_r85_export_pixels_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final store = AppSettingsStore(directoryProvider: () async => tmpDir);

      // Default is full
      final def = await store.load();
      expect(def.cameraExportPixels, CameraExportPixels.full);

      // Persist none & half
      await store.save(def.copyWith(cameraExportPixels: CameraExportPixels.none));
      expect((await store.load()).cameraExportPixels, CameraExportPixels.none);

      await store.save(def.copyWith(cameraExportPixels: CameraExportPixels.half));
      expect((await store.load()).cameraExportPixels, CameraExportPixels.half);

      // ExportQueueService: skipExport=true skips runner completely while still calling prepareItem
      final queue = ExportQueueService.instance;
      bool runnerCalled = false;
      bool prepareCalled = false;
      final item = PhotoLibraryItem(
        id: 'p_r85_1',
        displayName: 'test.dng',
        sourcePath: '${tmpDir.path}/test.dng',
        thumbnailPath: '',
        importedAtMs: 1,
        document: EditDocument.defaults(),
      );
      queue.configureForTest(
        runner: (task) async {
          runnerCalled = true;
          return '${tmpDir.path}/out.jpg';
        },
      );
      addTearDown(() => queue.configureForTest(runner: null));

      queue.enqueue(
        ExportQueueTask(
          item: item,
          settings: ExportService.defaultCameraSettings,
          skipExport: true,
          prepareItem: (it) async {
            prepareCalled = true;
            return it;
          },
        ),
      );
      await queue.waitForItemPrepared('p_r85_1');
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(prepareCalled, isTrue);
      expect(runnerCalled, isFalse);

      // ExportQueueTask with exportBinningOverride: bin2x2 does not mutate original item.document.input.pixelBinning
      final halfTask = ExportQueueTask(
        item: item,
        settings: ExportService.defaultCameraSettings,
        exportBinningOverride: PixelBinningMode.bin2x2,
      );
      expect(halfTask.exportBinningOverride, PixelBinningMode.bin2x2);
      expect(item.document.input.pixelBinning, PixelBinningMode.original);
    });

    testWidgets('CameraSettings exposes Export Pixels slider (无/半/全) and 2-tap Reset restores camera settings without clearing lens calibration', (WidgetTester tester) async {
      tester.view.physicalSize = const Size(420, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final tmpDir = Directory.systemTemp.createTempSync('photon_r85_cam_settings_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final camExportFile = File('${tmpDir.path}/cam_export.json');
      final calFile = File('${tmpDir.path}/lens_cal.json');
      await CameraLensCalibrationStore.instance.save(
        const [
          CustomLensSlot(
            id: 'cal_custom_1',
            label: 'My Calibrated Main',
            candidateId: '0',
            openCameraId: '0',
            focal35mm: 24.0,
            zoomRatio: 1.0,
            maxPixels: 12000000,
            supportsRaw: true,
          ),
        ],
        overrideFile: calFile,
      );

      // Save non-default export settings
      await ExportService.instance.saveCameraSettings(
        ExportService.defaultCameraSettings.copyWith(
          format: ExportFormat.png,
          quality: 80,
          keepMetadata: false,
          keepGps: false,
        ),
        overrideFile: camExportFile,
      );

      int? lastFps;
      bool? lastSwap;

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            cameraExportSettingsOverrideFile: camExportFile,
            subpreviewFps: 15,
            onSubpreviewFpsChanged: (v) => lastFps = v,
            swapPreviews: true,
            onSwapPreviewsChanged: (v) => lastSwap = v,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      for (var i = 0; i < 4; i++) {
        await tester.pump();
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 20)));
      }
      await tester.pumpAndSettle();

      // Open Camera Settings sheet
      await tester.tap(find.byKey(const ValueKey<String>('camera_param_export')));
      await tester.pumpAndSettle();

      // Verify Export Pixels slider exists with formatter producing 无 / 半 / 全
      final pixelsSliderFinder = find.byKey(const ValueKey<String>('settings_camera_export_pixels_slider'));
      expect(pixelsSliderFinder, findsOneWidget);
      final pixelsSlider = tester.widget<TactileRulerSlider>(pixelsSliderFinder);
      expect(pixelsSlider.label, '导出像素');
      expect(pixelsSlider.valueFormatter?.call(0), '无');
      expect(pixelsSlider.valueFormatter?.call(1), '半');
      expect(pixelsSlider.valueFormatter?.call(2), '全');

      // Verify top-right reset button exists and requires 2 taps
      final resetBtnFinder = find.byKey(const ValueKey<String>('camera_settings_reset_btn'));
      expect(resetBtnFinder, findsOneWidget);

      // 1st tap arms confirmation, does NOT reset yet
      await tester.tap(resetBtnFinder);
      await tester.pump(const Duration(milliseconds: 100));
      expect(lastFps, isNull);
      expect(lastSwap, isNull);

      // 2nd tap confirms reset -> restores camera settings to defaults
      await tester.tap(resetBtnFinder);
      await tester.pumpAndSettle();
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));

      expect(lastFps, 10);
      expect(lastSwap, isFalse);

      final reloadedExport = await ExportService.instance.loadCameraSettings(
        overrideFile: camExportFile,
      );
      expect(reloadedExport.format, ExportService.defaultCameraSettings.format);
      expect(reloadedExport.quality, ExportService.defaultCameraSettings.quality);
      expect(reloadedExport.keepMetadata, isTrue);
      expect(reloadedExport.keepGps, isTrue);

      // Lens calibration store is untouched!
      final reloadedCal = await CameraLensCalibrationStore.instance.load(overrideFile: calFile);
      expect(reloadedCal, isNotNull);
      expect(reloadedCal!.length, 1);
      expect(reloadedCal.first.label, 'My Calibrated Main');
      expect(reloadedCal.first.openCameraId, '0');
    });
  });

  group('Round-90: Camera Lightplate Auto-Center & Long-Press Default Green Dot', () {
    testWidgets('centers selected middle lightplate on entry, clamps both edges without blank fill, and long-press sets default with green dot', (WidgetTester tester) async {
      tester.view.physicalSize = const Size(420, 880);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final tmpDir = Directory.systemTemp.createTempSync('photon_r90_lp_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
      final appSettingsFile = File('${tmpDir.path}${Platform.pathSeparator}app_settings.json');
      final camExpFile = File('${tmpDir.path}${Platform.pathSeparator}cam_export.json');

      final presets = List<FilmPreset>.generate(
        12,
        (i) => FilmPreset(
          id: 'lp_$i',
          name: 'LP $i',
          createdAtMs: 1000 + i,
          presetKind: FilmPresetKind.style,
          spectralInitConfig: SpectralInitConfig.filmDefaults(),
          layers: const [],
        ),
      );
      await tester.runAsync(() async {
        final allPresets = [...PresetStore.instance.builtinPresets(), ...presets];
        presetFile.writeAsStringSync(jsonEncode(allPresets.map((p) => p.toJson()).toList()));
        await AppSettingsStore.instance.save(
          AppSettings.defaults().copyWith(cameraDefaultPresetId: 'lp_3'),
          overrideFile: appSettingsFile,
        );
      });

      Future<void> pumpCamera() async {
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            locale: const Locale('zh'),
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            home: CameraPage(
              latestItem: null,
              onPhotoCaptured: (_) {},
              enableNativeCamera: false,
              presetStoreOverrideFile: presetFile,
              cameraExportSettingsOverrideFile: camExpFile,
              appSettingsOverrideFile: appSettingsFile,
            ),
          ),
        );
        // Pump multiple real-I/O + FakeAsync microtask hops so PresetStore.loadPresets finishes
        for (var i = 0; i < 6; i++) {
          await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
          await tester.pump();
        }
        await tester.pumpAndSettle();
      }

      await pumpCamera();

      // 1. Default middle lightplate lp_3 has fluorescent green dot below it and is centered horizontally
      final stripFinder = find.byKey(const ValueKey<String>('camera_lightplate_strip'));
      final card3Finder = find.byKey(const ValueKey<String>('camera_lp_card_lp_3'));
      final dot3Finder = find.byKey(const ValueKey<String>('camera_lp_default_dot_lp_3'));
      expect(card3Finder, findsOneWidget);
      expect(dot3Finder, findsOneWidget);

      final stripRect = tester.getRect(stripFinder);
      final card3Rect = tester.getRect(card3Finder);
      final dot3Rect = tester.getRect(dot3Finder);
      expect((card3Rect.center.dx - stripRect.center.dx).abs(), lessThan(8.0));
      expect(dot3Rect.top, greaterThanOrEqualTo(card3Rect.bottom - 2.0));

      // 2. Long-press lp_2 to make it the new default lightplate -> green dot moves to lp_2 & persists
      final card2Finder = find.byKey(const ValueKey<String>('camera_lp_card_lp_2'));
      expect(card2Finder, findsOneWidget);
      await tester.longPress(card2Finder);
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('camera_lp_default_dot_lp_2')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_lp_default_dot_lp_3')), findsNothing);

      final persisted = await tester.runAsync(
        () => AppSettingsStore.instance.load(overrideFile: appSettingsFile),
      );
      expect(persisted?.cameraDefaultPresetId, 'lp_2');

      // 3. Right-edge default (builtin_natural, index 0) clamps cleanly to offset 0.0 without blank fill
      await tester.runAsync(() async {
        await AppSettingsStore.instance.save(
          AppSettings.defaults().copyWith(cameraDefaultPresetId: PresetStore.builtinNaturalId),
          overrideFile: appSettingsFile,
        );
      });
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pumpAndSettle();
      await pumpCamera();

      final rightEdgeList = tester.widget<ListView>(stripFinder);
      expect(rightEdgeList.controller!.offset, closeTo(0.0, 0.5));
      expect(
        find.byKey(const ValueKey<String>('camera_lp_default_dot_${PresetStore.builtinNaturalId}')),
        findsOneWidget,
      );

      // 4. Left-edge default (lp_11, last index) clamps cleanly to maxScrollExtent without blank fill
      await tester.runAsync(() async {
        await AppSettingsStore.instance.save(
          AppSettings.defaults().copyWith(cameraDefaultPresetId: 'lp_11'),
          overrideFile: appSettingsFile,
        );
      });
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pumpAndSettle();
      await pumpCamera();

      final leftEdgeList = tester.widget<ListView>(stripFinder);
      final leftEdgePos = leftEdgeList.controller!.position;
      expect(leftEdgePos.pixels, closeTo(leftEdgePos.maxScrollExtent, 1.0));
      expect(find.byKey(const ValueKey<String>('camera_lp_default_dot_lp_11')), findsOneWidget);
    });
  });

  group('Round-90: HomePage Blinking Red Dot for Any Queued/Exporting Item', () {
    testWidgets('blinks red dot on HomePage for imported & camera photos while any task is in ExportQueueService, and EditorPage enqueues real photoId', (WidgetTester tester) async {
      tester.view.physicalSize = const Size(420, 880);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final tmpDir = Directory.systemTemp.createTempSync('photon_r90_red_dot_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final imgFile = File('${tmpDir.path}${Platform.pathSeparator}sample.jpg')
        ..writeAsBytesSync(const [0xFF, 0xD8, 0xFF, 0xD9]);
      final dngFile = File('${tmpDir.path}${Platform.pathSeparator}cam.dng')
        ..writeAsBytesSync(const [0x49, 0x49, 0x2A, 0x00]);

      final importedItem = PhotoLibraryItem(
        id: 'imported_photo_1',
        sourcePath: imgFile.path,
        displayName: 'sample.jpg',
        importedAtMs: 2000,
        capturedByCamera: false,
        document: EditDocument.defaults(),
      );
      final cameraItem = PhotoLibraryItem(
        id: 'camera_photo_1',
        sourcePath: dngFile.path,
        displayName: 'cam.dng',
        importedAtMs: 1000,
        isRaw: true,
        capturedByCamera: true,
        document: EditDocument.defaults(),
      );

      final queue = ExportQueueService.instance;
      final taskCompleters = <Completer<String>>[];
      final enqueuedIds = <String>[];
      queue.configureForTest(
        runner: (task) {
          enqueuedIds.add(task.item.id);
          final c = Completer<String>();
          taskCompleters.add(c);
          return c.future;
        },
      );
      addTearDown(() => queue.configureForTest(runner: null));

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            initialItems: [importedItem, cameraItem],
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // 1. Idle state: imported photo has no red dot; camera photo has steady red dot (not breathing)
      final importedDot = find.byKey(const ValueKey<String>('home_camera_dot_imported_photo_1'));
      final cameraDot = find.byKey(const ValueKey<String>('home_camera_dot_camera_photo_1'));
      expect(importedDot, findsNothing);
      expect(cameraDot, findsOneWidget);
      expect(find.descendant(of: cameraDot, matching: find.byType(BreathingGlowDot)), findsNothing);
      expect(find.descendant(of: cameraDot, matching: find.byType(GlowDotAsset)), findsOneWidget);

      // 2. Enqueue 2 tasks for imported photo -> blinks red immediately, stays blinking after 1st finishes, disappears only after 2nd finishes
      queue.enqueue(ExportQueueTask(item: importedItem, settings: const ExportSettings()));
      queue.enqueue(ExportQueueTask(item: importedItem, settings: const ExportSettings()));
      await tester.pump();
      expect(importedDot, findsOneWidget);
      expect(find.descendant(of: importedDot, matching: find.byType(BreathingGlowDot)), findsOneWidget);

      taskCompleters[0].complete('${tmpDir.path}/out1.jpg');
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      // Still 1 task in queue -> must still blink red
      expect(importedDot, findsOneWidget);
      expect(find.descendant(of: importedDot, matching: find.byType(BreathingGlowDot)), findsOneWidget);

      taskCompleters[1].complete('${tmpDir.path}/out2.jpg');
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      // No tasks left for imported photo -> red dot disappears
      expect(importedDot, findsNothing);

      // 3. Camera RAW prepare task (skipExport: true) -> camera dot blinks red until prepare finishes, then returns to steady red
      final prepareCompleter = Completer<PhotoLibraryItem>();
      queue.enqueue(
        ExportQueueTask(
          item: cameraItem,
          settings: ExportService.defaultCameraSettings,
          skipExport: true,
          prepareItem: (_) => prepareCompleter.future,
        ),
      );
      await tester.pump();
      expect(find.descendant(of: cameraDot, matching: find.byType(BreathingGlowDot)), findsOneWidget);

      prepareCompleter.complete(cameraItem);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(find.descendant(of: cameraDot, matching: find.byType(BreathingGlowDot)), findsNothing);
      expect(find.descendant(of: cameraDot, matching: find.byType(GlowDotAsset)), findsOneWidget);

      // 4. Open EditorPage with real photoId -> tap Export -> confirm ExportDialog -> enqueues real item.id (not 'active')
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: EditorPage(
            photoId: importedItem.id,
            photoPath: importedItem.sourcePath,
            photoTitle: importedItem.displayName,
            initialDocument: importedItem.document,
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pumpAndSettle();

      final beforeEditorCount = enqueuedIds.length;
      await tester.tap(find.byIcon(Icons.ios_share_outlined).first);
      await tester.pumpAndSettle();
      // Tap the FilledButton ("导出") inside ExportDialog
      await tester.tap(find.byType(FilledButton).last);
      for (var i = 0; i < 4; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }

      expect(enqueuedIds.length, beforeEditorCount + 1);
      expect(enqueuedIds.last, importedItem.id);
      expect(queue.isItemExporting(importedItem.id), isTrue);

      // Finish the in-flight task cleanly before teardown
      taskCompleters.last.complete('${tmpDir.path}/out3.jpg');
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(queue.isItemExporting(importedItem.id), isFalse);
    });
  });

  group('Round-91: Windows UTF-8 BOM + JSON Config Updater & Preflight Marker', () {
    test('generates pure-ASCII BOM script, UTF-8 JSON config for Chinese/space paths, raw exeName, and preflight failure fallback', () async {
      final tmpDir = Directory.systemTemp.createTempSync('photon_r91_win_upd_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });

      final script = AppUpdateService.buildWindowsConfigDrivenUpdateScript();
      // Must be pure ASCII so Windows PowerShell 5.1 never hits GBK/CP936 parse errors
      expect(script.codeUnits.every((c) => c < 128), isTrue);
      expect(script, contains('FromBase64String'));
      expect(script, contains('ZipFile]::ExtractToDirectory'));
      expect(script, contains('Copy-Item -LiteralPath'));
      expect(script, contains('Write-UpdateLog'));
      expect(script, contains(r'Start-Process -FilePath $exePath -WorkingDirectory $installDir'));

      final bomBytes = AppUpdateService.encodeUtf8WithBom(script);
      expect(bomBytes.sublist(0, 3), equals([0xEF, 0xBB, 0xBF]));

      expect(
        AppUpdateService.extractExecutableName(r'D:\软件\光子流星 1.2\photon meteor.exe'),
        'photon meteor.exe',
      );
      expect(
        AppUpdateService.resolveWindowsPowerShellPath(systemRoot: r'C:\Windows'),
        r'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe',
      );

      final cfg = AppUpdateService.buildWindowsUpdateConfig(
        targetPid: 9876,
        zipPath: r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\Photon-Meteor-v1.2.2-windows-x64.zip',
        extractDir: r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\extracted',
        installDir: r'D:\软件\光子流星 [正式版]',
        exeName: 'photon_meteor.exe',
        cacheDir: r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update',
        resultFilePath: '${tmpDir.path}${Platform.pathSeparator}${AppUpdateService.pendingUpdateResultFileName}',
        logFilePath: '${tmpDir.path}${Platform.pathSeparator}${AppUpdateService.updateLogFileName}',
        targetVersion: '1.2.2',
      );
      final decoded = jsonDecode(jsonEncode(cfg)) as Map<String, dynamic>;
      expect(decoded['installDir'], r'D:\软件\光子流星 [正式版]');
      expect(decoded['targetPid'], 9876);

      // Preflight marker guarantees next launch shows error dialog even if PowerShell never ran
      final svc = AppUpdateService(
        isAndroidOverride: false,
        isWindowsOverride: true,
        resultDirOverride: tmpDir,
      );
      final resFile = await svc.resolvePendingUpdateResultFile();
      final logFile = await svc.resolveUpdateLogFile();
      await svc.writePreflightUpdateResult(
        targetVersion: '1.2.2',
        resultFile: resFile,
        logFile: logFile,
      );
      final consumed = await svc.consumePendingUpdateResult();
      expect(consumed, isNotNull);
      expect(consumed!.success, isFalse);
      expect(consumed.targetVersion, '1.2.2');
      expect(consumed.errorMessage, contains(AppUpdateService.updateLogFileName));
    });
  });

  group('Round-92: GitHub Atom Feed Fallback & Windows Registry Proxy Parsing', () {
    test('parseReleasesAtomXml extracts tags, notes, and canonical download URLs without REST API rate limit', () {
      const sampleAtom = '''<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <updated>2026-12-14T06:39:18Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/Garland677/Photon-Meteor/releases/tag/1.2.2"/>
    <title>1.2.2</title>
    <content type="html">&lt;h1&gt;新功能&lt;/h1&gt;&lt;ul&gt;&lt;li&gt;支持闪光灯&lt;/li&gt;&lt;/ul&gt;</content>
  </entry>
  <entry>
    <updated>2026-12-13T16:38:37Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/Garland677/Photon-Meteor/releases/tag/1.2.1"/>
    <title>1.2.1</title>
    <content type="html">&lt;p&gt;纹理激活&lt;/p&gt;</content>
  </entry>
</feed>''';

      final raw = AppUpdateService.parseReleasesAtomXml(sampleAtom);
      expect(raw.length, 2);
      expect(raw.first['tag_name'], '1.2.2');
      expect(raw.first['body'], contains('新功能'));
      expect(raw.first['body'], contains('支持闪光灯'));

      final androidSvc = AppUpdateService(isAndroidOverride: true, isWindowsOverride: false);
      final parsedAndroid = androidSvc.parseReleasesJson(raw);
      // 1.2.1 is filtered out (< minSupportedReleaseVersion 1.2.2)
      expect(parsedAndroid.length, 1);
      expect(parsedAndroid.first.version, '1.2.2');
      expect(
        parsedAndroid.first.downloadUrl,
        'https://github.com/Garland677/Photon-Meteor/releases/download/1.2.2/Photon-Meteor-v1.2.2-android-arm64.apk',
      );

      final winSvc = AppUpdateService(isAndroidOverride: false, isWindowsOverride: true);
      final parsedWin = winSvc.parseReleasesJson(raw);
      expect(
        parsedWin.first.downloadUrl,
        'https://github.com/Garland677/Photon-Meteor/releases/download/1.2.2/Photon-Meteor-v1.2.2-windows-x64.zip',
      );
    });

    test('parseWindowsRegistryProxyOutput handles enabled host:port, protocol map, and disabled state', () {
      const enabledSimple = '''
HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    127.0.0.1:7890
''';
      expect(AppUpdateService.parseWindowsRegistryProxyOutput(enabledSimple), '127.0.0.1:7890');

      const enabledPerProto = '''
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    http=127.0.0.1:7890;https=127.0.0.1:7891
''';
      expect(AppUpdateService.parseWindowsRegistryProxyOutput(enabledPerProto), '127.0.0.1:7891');

      const disabled = '''
    ProxyEnable    REG_DWORD    0x0
    ProxyServer    REG_SZ    127.0.0.1:7890
''';
      expect(AppUpdateService.parseWindowsRegistryProxyOutput(disabled), isNull);
    });
  });

  group('Round-93: Atom Default + Multi-Mirror Fallback + EncodedCommand Handshake', () {
    test('buildCandidateUrls orders direct URL first then verified mirrors, and isValidZipOrApkHeader rejects fake-200 HTML', () {
      const atom = AppUpdateService.releasesAtomUrl;
      final atomUrls = AppUpdateService.buildCandidateUrls(atom, AppUpdateService.atomMirrorPrefixes);
      expect(atomUrls.first, atom);
      expect(atomUrls, contains('https://gh-proxy.com/$atom'));
      expect(atomUrls, contains('https://gh-proxy.org/$atom'));
      expect(atomUrls, contains('https://hk.gh-proxy.com/$atom'));
      expect(atomUrls, contains('https://cdn.gh-proxy.com/$atom'));

      const zip = 'https://github.com/Garland677/Photon-Meteor/releases/download/1.2.2/Photon-Meteor-v1.2.2-windows-x64.zip';
      final dlUrls = AppUpdateService.buildCandidateUrls(zip, AppUpdateService.downloadMirrorPrefixes);
      expect(dlUrls.first, zip);
      expect(dlUrls, contains('https://gh-proxy.com/$zip'));
      expect(dlUrls, contains('https://ghfast.top/$zip'));

      expect(AppUpdateService.isValidZipOrApkHeader(const [0x50, 0x4B, 0x03, 0x04]), isTrue);
      expect(AppUpdateService.isValidZipOrApkHeader(utf8.encode('<!DOCTYPE html><html>blocked</html>')), isFalse);
      expect(AppUpdateService.isValidZipOrApkHeader(const [0x50]), isFalse);
    });

    test('encodePowerShellEncodedCommand produces valid UTF-16LE Base64 and embeds Chinese log/config paths losslessly', () {
      const cfgPath = r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\update_config.json';
      const logPath = r'D:\图片\光子流星\photon_meteor_update.log';
      const flagPath = r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\updater_alive.flag';

      final script = AppUpdateService.buildWindowsEncodedUpdateScript(
        configPath: cfgPath,
        logFilePath: logPath,
        aliveFlagPath: flagPath,
      );
      expect(script.codeUnits.every((c) => c < 128), isTrue);
      expect(script, contains(base64Encode(utf8.encode(cfgPath))));
      expect(script, contains(base64Encode(utf8.encode(logPath))));
      expect(script, contains(base64Encode(utf8.encode(flagPath))));
      expect(script, contains('Updater process alive'));

      final encoded = AppUpdateService.encodePowerShellEncodedCommand(script);
      final rawBytes = base64Decode(encoded);
      expect(rawBytes.length, script.codeUnits.length * 2);
      final decodedUnits = <int>[];
      for (int i = 0; i < rawBytes.length; i += 2) {
        decodedUnits.add(rawBytes[i] | (rawBytes[i + 1] << 8));
      }
      expect(String.fromCharCodes(decodedUnits), script);
    });
  });

  group('Round-94: Windows Hidden WScript + Short Batch Launcher', () {
    test('buildWindowsBatchLauncher, buildWindowsVbsLauncher, and encodeUtf16LeWithBom handle Unicode paths and stdio isolation', () {
      const psExe = r'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe';
      const psPath = r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\apply_update.ps1';
      const logPath = r'D:\图片\光子流星 100%\photon_meteor_update.log';
      const stdioPath = r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\ps_stdio.log';

      final bat = AppUpdateService.buildWindowsBatchLauncher(
        powershellExe: psExe,
        psScriptPath: psPath,
        logFilePath: logPath,
        stdioLogPath: stdioPath,
      );
      expect(bat, startsWith('@echo off\r\nchcp 65001 >nul\r\n'));
      expect(bat, contains('-ExecutionPolicy Bypass -File "$psPath" < NUL > "$stdioPath" 2>&1'));
      // `%` in path must be escaped as `%%` for cmd.exe batch files
      expect(bat, contains(r'D:\图片\光子流星 100%%\photon_meteor_update.log'));
      expect(bat, contains('type "$stdioPath" >>'));

      const batPath = r'C:\Users\张三\AppData\Local\Temp\photon_meteor_update\run_updater.bat';
      final vbs = AppUpdateService.buildWindowsVbsLauncher(batPath);
      expect(vbs, contains('CreateObject("WScript.Shell")'));
      expect(vbs, contains('sh.Run """$batPath""", 0, False'));

      final utf16Bytes = AppUpdateService.encodeUtf16LeWithBom(vbs);
      expect(utf16Bytes.sublist(0, 2), equals([0xFF, 0xFE]));
      expect(utf16Bytes.length, 2 + vbs.codeUnits.length * 2);
      final decoded = <int>[];
      for (int i = 2; i < utf16Bytes.length; i += 2) {
        decoded.add(utf16Bytes[i] | (utf16Bytes[i + 1] << 8));
      }
      expect(String.fromCharCodes(decoded), vbs);
    });
  });

  group('Round-94: Min Version Filter (>= 1.2.2) & Aux Flash Source Parsing', () {
    test('parseReleasesJson filters all versions below 1.2.2 while keeping 1.2.2 and newer', () {
      final svc = AppUpdateService(isAndroidOverride: true, isWindowsOverride: false);
      final parsed = svc.parseReleasesJson([
        {'tag_name': 'v1.0.0', 'draft': false, 'prerelease': false, 'assets': []},
        {'tag_name': '1.1.9', 'draft': false, 'prerelease': false, 'assets': []},
        {'tag_name': '1.2.0', 'draft': false, 'prerelease': false, 'assets': []},
        {'tag_name': '1.2.1', 'draft': false, 'prerelease': false, 'assets': []},
        {'tag_name': '1.2.2', 'draft': false, 'prerelease': false, 'assets': []},
        {'tag_name': 'v1.2.3', 'draft': false, 'prerelease': false, 'assets': []},
        {'tag_name': '1.2.4', 'draft': false, 'prerelease': false, 'assets': []},
      ]);
      expect(parsed.map((r) => r.version).toList(), ['1.2.4', '1.2.3', '1.2.2']);
    });

    test('CameraSessionInfo parses flashSource with backwards-compatible fallback', () {
      final aux = CameraSessionInfo.fromMap({
        'textureId': 1,
        'previewWidth': 1080,
        'previewHeight': 1440,
        'sensorOrientation': 90,
        'deviceOrientation': 180,
        'activeLensId': 'uw',
        'activeLensFacing': 'back',
        'supportsRaw': true,
        'hasFlash': true,
        'flashSource': 'aux_torch',
        'minEvSteps': -12,
        'maxEvSteps': 12,
        'evStep': 0.333,
        'minExposureNs': 100000,
        'maxExposureNs': 1000000000,
        'lenses': [],
      });
      expect(aux.hasFlash, isTrue);
      expect(aux.flashSource, 'aux_torch');
      expect(aux.deviceOrientation, 180);

      final legacy = CameraSessionInfo.fromMap({
        'textureId': 2,
        'previewWidth': 1080,
        'previewHeight': 1440,
        'sensorOrientation': 90,
        'activeLensId': '0',
        'supportsRaw': true,
        'hasFlash': true,
        'minEvSteps': -12,
        'maxEvSteps': 12,
        'evStep': 0.333,
        'minExposureNs': 100000,
        'maxExposureNs': 1000000000,
        'lenses': [],
      });
      expect(legacy.flashSource, 'native');
    });
  });
}

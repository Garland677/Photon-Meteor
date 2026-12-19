import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/main.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/services/export_service.dart';

void main() {
  group('Round 149: Non-RAW JPEG multi-frame HDR to Bayer PMDNG', () {
    test('CameraCaptureResult.fromMap parses isJpegHdrToRaw and standard 4x 0EV + +EV + -EV burst', () {
      final result = CameraCaptureResult.fromMap({
        'uri': 'content://media/external/images/media/149',
        'readablePath': '/cache/camera_captures/PM_20261218_120000_000.jpg',
        'displayName': 'PM_20261218_120000_000.jpg',
        'isRaw': false,
        'isJpegHdrToRaw': true,
        'width': 4000,
        'height': 3000,
        'hdrExtendStops': 6,
        'hdrFramePaths': [
          '/cache/camera_captures/PM_20261218_120000_000.jpg',
          '/cache/camera_captures/PM_20261218_120000_000_hdr1.jpg',
          '/cache/camera_captures/PM_20261218_120000_000_hdr2.jpg',
          '/cache/camera_captures/PM_20261218_120000_000_hdr3.jpg',
          '/cache/camera_captures/PM_20261218_120000_000_hdr4.jpg',
          '/cache/camera_captures/PM_20261218_120000_000_hdr5.jpg',
          '/cache/camera_captures/PM_20261218_120000_000_hdr6.jpg',
        ],
        'hdrFrameExposureProducts': [
          1.0,
          1.0,
          1.0,
          1.0,
          16.0,
          0.125,
          0.015625,
        ],
      });

      expect(result.isRaw, isFalse);
      expect(result.isJpegHdrToRaw, isTrue);
      expect(result.hdrFramePaths.length, 7);
      expect(result.hdrFrameExposureProducts.length, 7);
      expect(result.hdrExtendStops, 6);
    });

    test('CameraCaptureResult.fromMap defaults isJpegHdrToRaw to false for normal captures', () {
      final result = CameraCaptureResult.fromMap({
        'uri': 'content://media/external/file/99',
        'readablePath': '/cache/camera_captures/PM_20261218_120001_000.pmdng',
        'displayName': 'PM_20261218_120001_000.pmdng',
        'isRaw': true,
        'width': 4000,
        'height': 3000,
      });

      expect(result.isRaw, isTrue);
      expect(result.isJpegHdrToRaw, isFalse);
      expect(result.hdrFramePaths, isEmpty);
    });
  });

  group('Round 154: Front camera screen fill-light & JPEG HDR speed/shutter cap', () {
    test('CameraSessionInfo.fromMap parses front screen flashSource', () {
      final info = CameraSessionInfo.fromMap({
        'textureId': 1,
        'previewWidth': 1080,
        'previewHeight': 1440,
        'sensorOrientation': 270,
        'activeLensId': '1',
        'activeLensFacing': 'front',
        'supportsRaw': false,
        'hasFlash': true,
        'flashSource': 'screen',
        'minEvSteps': -12,
        'maxEvSteps': 12,
        'evStep': 0.3333333333,
        'minExposureNs': 100000,
        'maxExposureNs': 500000000,
        'lenses': [
          {'id': '1', 'label': '1x', 'zoomRatio': 1.0, 'supportsRaw': false, 'facing': 'front'},
        ],
      });

      expect(info.isFront, isTrue);
      expect(info.hasFlash, isTrue);
      expect(info.flashSource, 'screen');
    });

    test('CameraBridge invokes screen fill-light brightness and WRITE_SETTINGS methods', () async {
      TestWidgetsFlutterBinding.ensureInitialized();
      const channel = MethodChannel('com.photonmeteor/camera');
      final calls = <MethodCall>[];
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
        calls.add(call);
        if (call.method == 'canWriteSystemSettings') return false;
        if (call.method == 'requestWriteSystemSettingsPermission') return true;
        if (call.method == 'setScreenFillLightBrightness') return true;
        return null;
      });
      CameraBridge.instance.debugIsAndroidOverride = true;
      try {
        expect(await CameraBridge.instance.canWriteSystemSettings(), isFalse);
        expect(await CameraBridge.instance.requestWriteSystemSettingsPermission(), isTrue);
        await CameraBridge.instance.setScreenFillLightBrightness(level: 0.75);
        await CameraBridge.instance.setScreenFillLightBrightness(restore: true);

        expect(calls.map((c) => c.method).toList(), [
          'canWriteSystemSettings',
          'requestWriteSystemSettingsPermission',
          'setScreenFillLightBrightness',
          'setScreenFillLightBrightness',
        ]);
        expect((calls[2].arguments as Map)['level'], closeTo(0.75, 1e-6));
        expect((calls[2].arguments as Map)['restore'], isFalse);
        expect((calls[3].arguments as Map)['restore'], isTrue);
      } finally {
        CameraBridge.instance.debugIsAndroidOverride = null;
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null);
      }
    });
  });

  group('Round 157: Edge-docked solid lens zoom tabs & pure number labels', () {
    test('formatCameraLensZoomNumber strips suffixes and forces single front lens to 1', () {
      const uw = CameraLensInfo(id: 'b0', label: '0.5x', zoomRatio: 0.5, supportsRaw: true);
      const main = CameraLensInfo(id: 'b1', label: '1x', zoomRatio: 1.0, supportsRaw: true);
      const tele = CameraLensInfo(id: 'b2', label: '3.0x', zoomRatio: 3.0, supportsRaw: true);
      const tele25 = CameraLensInfo(id: 'b3', label: 'Tele 2.5x', zoomRatio: 2.5, supportsRaw: true);
      const frontSingle = CameraLensInfo(
        id: 'f0',
        label: 'Front 0.8x',
        zoomRatio: 0.8,
        supportsRaw: false,
        facing: 'front',
      );
      const frontWide = CameraLensInfo(
        id: 'f1',
        label: '0.8x',
        zoomRatio: 0.8,
        supportsRaw: false,
        facing: 'front',
      );

      expect(formatCameraLensZoomNumber(uw, isSingleFront: false), '0.5');
      expect(formatCameraLensZoomNumber(main, isSingleFront: false), '1');
      expect(formatCameraLensZoomNumber(tele, isSingleFront: false), '3');
      expect(formatCameraLensZoomNumber(tele25, isSingleFront: false), '2.5');
      expect(formatCameraLensZoomNumber(frontSingle, isSingleFront: true), '1');
      expect(formatCameraLensZoomNumber(frontWide, isSingleFront: false), '0.8');
    });

    testWidgets('renders solid rounded-square edge tabs with green LED in dark & light themes',
        (tester) async {
      const lenses = <CameraLensInfo>[
        CameraLensInfo(id: 'b0', label: '0.5x', zoomRatio: 0.5, supportsRaw: true),
        CameraLensInfo(id: 'b1', label: '1x', zoomRatio: 1.0, supportsRaw: true),
        CameraLensInfo(id: 'b2', label: '3x', zoomRatio: 3.0, supportsRaw: true),
        CameraLensInfo(
          id: 'f0',
          label: 'Front',
          zoomRatio: 1.0,
          supportsRaw: false,
          facing: 'front',
        ),
      ];

      for (final brightness in [Brightness.dark, Brightness.light]) {
        String activeId = 'b1';
        await tester.pumpWidget(
          MaterialApp(
            theme: ThemeData(brightness: brightness),
            home: Scaffold(
              body: StatefulBuilder(
                builder: (context, setState) {
                  return Center(
                    child: SizedBox(
                      width: 380,
                      height: 500,
                      child: CameraLensDockOverlay(
                        lenses: lenses,
                        activeLensId: activeId,
                        previewWidth: 380,
                        onSelectLens: (lens) => setState(() => activeId = lens.id),
                      ),
                    ),
                  );
                },
              ),
            ),
          ),
        );

        // Pure numeric labels only (no 'x' or 'Front')
        expect(find.text('0.5'), findsOneWidget);
        expect(find.text('1'), findsNWidgets(2)); // rear 1 + single front 1
        expect(find.text('3'), findsOneWidget);
        expect(find.text('0.5x'), findsNothing);
        expect(find.text('1x'), findsNothing);
        expect(find.text('Front'), findsNothing);

        // Button size is square and comfortably tappable (>= 36dp)
        final mainBtnRect = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_back_btn_b1')));
        expect(mainBtnRect.width, closeTo(mainBtnRect.height, 0.5));
        expect(mainBtnRect.width, greaterThanOrEqualTo(36.0));

        // Opaque solid container background
        final btnContainer = tester.widget<Container>(
          find.descendant(
            of: find.byKey(const ValueKey<String>('camera_lens_back_btn_b1')),
            matching: find.byType(Container),
          ).first,
        );
        final dec = btnContainer.decoration as BoxDecoration;
        expect(dec.color!.a, closeTo(1.0, 1e-6));

        // Active lens has radiant fluorescent green LED on; others off
        expect(find.byKey(const ValueKey<String>('camera_lens_led_on_b1')), findsOneWidget);
        expect(
          find.descendant(
            of: find.byKey(const ValueKey<String>('camera_lens_led_on_b1')),
            matching: find.byType(CustomPaint),
          ),
          findsOneWidget,
        );
        expect(find.byKey(const ValueKey<String>('camera_lens_led_off_f0')), findsOneWidget);

        // Lens zoom button matches parameter button fill & 12pt font size
        final theme = Theme.of(tester.element(find.byType(CameraLensDockOverlay)));
        final expectedFill = Color.alphaBlend(
          theme.colorScheme.surfaceContainerHigh.withValues(alpha: 0.72),
          theme.scaffoldBackgroundColor,
        );
        expect(dec.color, expectedFill);
        final zoomText = tester.widget<Text>(
          find.descendant(
            of: find.byKey(const ValueKey<String>('camera_lens_back_btn_b1')),
            matching: find.text('1'),
          ),
        );
        expect(zoomText.style?.fontSize, closeTo(12.0, 1e-6));

        // Tap front lens tab -> selects front lens and keeps rear dock visible
        await tester.tap(find.byKey(const ValueKey<String>('camera_lens_front_btn_f0')));
        await tester.pump();
        expect(activeId, 'f0');
        expect(find.byKey(const ValueKey<String>('camera_lens_led_on_f0')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_lens_back_dock')), findsOneWidget);
      }
    });

    testWidgets('multi-front camera group lays out horizontally at bottom-right without overlapping rear dock',
        (tester) async {
      const lenses = <CameraLensInfo>[
        CameraLensInfo(id: 'b0', label: '0.5x', zoomRatio: 0.5, supportsRaw: true),
        CameraLensInfo(id: 'b1', label: '1x', zoomRatio: 1.0, supportsRaw: true),
        CameraLensInfo(id: 'b2', label: '3x', zoomRatio: 3.0, supportsRaw: true),
        CameraLensInfo(
          id: 'f0',
          label: '0.8x',
          zoomRatio: 0.8,
          supportsRaw: false,
          facing: 'front',
        ),
        CameraLensInfo(
          id: 'f1',
          label: '1x',
          zoomRatio: 1.0,
          supportsRaw: false,
          facing: 'front',
        ),
      ];

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: Center(
              child: SizedBox(
                width: 360,
                height: 480,
                child: CameraLensDockOverlay(
                  lenses: lenses,
                  activeLensId: 'b1',
                  previewWidth: 360,
                  onSelectLens: (_) {},
                ),
              ),
            ),
          ),
        ),
      );

      final f0Rect = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_front_btn_f0')));
      final f1Rect = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_front_btn_f1')));
      // Strictly horizontal row (same Y, f1 to the right of f0)
      expect(f0Rect.center.dy, closeTo(f1Rect.center.dy, 0.5));
      expect(f1Rect.left, greaterThan(f0Rect.right));

      // Rear dock and front dock never overlap
      final backDock = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_back_dock')));
      final frontDock = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_front_dock')));
      expect(backDock.right, lessThanOrEqualTo(frontDock.left));
    });

    testWidgets('front camera dock slides out right and enters from left on handedness switch',
        (tester) async {
      const lenses = <CameraLensInfo>[
        CameraLensInfo(id: 'b0', label: '0.5x', zoomRatio: 0.5, supportsRaw: true),
        CameraLensInfo(id: 'b1', label: '1x', zoomRatio: 1.0, supportsRaw: true),
        CameraLensInfo(id: 'f0', label: '前置', zoomRatio: 1.0, supportsRaw: false, facing: 'front'),
      ];
      double progress = 0.0;
      late StateSetter setHostState;

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: Center(
              child: SizedBox(
                width: 360,
                height: 480,
                child: StatefulBuilder(
                  builder: (ctx, setState) {
                    setHostState = setState;
                    return CameraLensDockOverlay(
                      lenses: lenses,
                      activeLensId: 'b1',
                      previewWidth: 360,
                      handedProgress: progress,
                      onSelectLens: (_) {},
                    );
                  },
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pump();

      final boxRect = tester.getRect(find.byType(CameraLensDockOverlay));
      final rightDockRect = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_front_dock')));
      expect(rightDockRect.right, closeTo(boxRect.right, 1.0));

      // Mid-transition (t = 0.3): right front dock sliding out to the right
      setHostState(() => progress = 0.3);
      await tester.pump();
      final midRightRect = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_front_dock')));
      expect(midRightRect.left, greaterThan(rightDockRect.left));

      // Left-handed settled (t = 1.0): front dock aligned flush with bottom-left edge
      setHostState(() => progress = 1.0);
      await tester.pump();
      final leftDockRect = tester.getRect(find.byKey(const ValueKey<String>('camera_lens_front_dock')));
      expect(leftDockRect.left, closeTo(boxRect.left, 1.0));
      expect(leftDockRect.bottom, closeTo(boxRect.bottom, 1.0));
    });
  });

  group('Round 159: Camera settings persistence & anti-clobber protection', () {
    test('AppSettingsStore.update serializes concurrent camera & global writes without clobbering', () async {
      final tmpDir = await Directory.systemTemp.createTemp('pm_r159_settings_');
      addTearDown(() => tmpDir.delete(recursive: true));
      final settingsFile = File('${tmpDir.path}${Platform.pathSeparator}settings.json');

      await Future.wait([
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraHdrEnabled: false),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraHdrStops: 9),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraAntibandingMode: '50hz'),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraExportPixels: CameraExportPixels.half),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraDefaultPresetId: 'builtin_cold_water'),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraSubpreviewFps: 15),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(swapCameraPreviews: true),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(cameraAspectRatio: 'r9x16'),
          overrideFile: settingsFile,
        ),
        AppSettingsStore.instance.update(
          (s) => s.copyWith(themeMode: ThemeMode.dark),
          overrideFile: settingsFile,
        ),
      ]);

      final loaded = await AppSettingsStore.instance.load(overrideFile: settingsFile);
      expect(loaded.cameraHdrEnabled, isFalse);
      expect(loaded.cameraHdrStops, 9);
      expect(loaded.cameraAntibandingMode, '50hz');
      expect(loaded.cameraExportPixels, CameraExportPixels.half);
      expect(loaded.cameraDefaultPresetId, 'builtin_cold_water');
      expect(loaded.cameraSubpreviewFps, 15);
      expect(loaded.swapCameraPreviews, isTrue);
      expect(loaded.cameraAspectRatio, 'r9x16');
      expect(loaded.themeMode, ThemeMode.dark);
    });

    testWidgets('PhotonMeteorApp global setting change preserves all camera settings on disk', (tester) async {
      final tmpDir = Directory.systemTemp.createTempSync('pm_r159_main_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final settingsFile = File('${tmpDir.path}${Platform.pathSeparator}settings.json');

      final seeded = AppSettings.defaults().copyWith(
        themeMode: ThemeMode.light,
        cameraHdrEnabled: false,
        cameraHdrStops: 8,
        cameraAntibandingMode: '60hz',
        cameraExportPixels: CameraExportPixels.none,
        cameraDefaultPresetId: 'builtin_gold_leaf',
        cameraSubpreviewFps: 12,
        swapCameraPreviews: true,
        cameraAspectRatio: 'r2x3',
      );
      await tester.runAsync(() => AppSettingsStore.instance.save(seeded, overrideFile: settingsFile));

      await tester.pumpWidget(
        PhotonMeteorApp(
          enableNativeProbe: false,
          initialSettings: seeded,
          settingsOverrideFile: settingsFile,
        ),
      );
      await tester.pump();

      final home = tester.widget<HomePage>(find.byType(HomePage));
      home.onThemeChanged(ThemeMode.dark);
      home.onCameraSubpreviewFpsChanged?.call(15);
      home.onSwapCameraPreviewsChanged?.call(false);
      await tester.pump();

      final after = await tester.runAsync(
        () => AppSettingsStore.instance.load(overrideFile: settingsFile),
      );
      expect(after!.themeMode, ThemeMode.dark);
      // Camera-only fields must NOT be wiped by global settings persistence
      expect(after.cameraHdrEnabled, isFalse);
      expect(after.cameraHdrStops, 8);
      expect(after.cameraAntibandingMode, '60hz');
      expect(after.cameraExportPixels, CameraExportPixels.none);
      expect(after.cameraDefaultPresetId, 'builtin_gold_leaf');
      expect(after.cameraAspectRatio, 'r2x3');
      // Home global persist must also not overwrite cameraSubpreviewFps/swapCameraPreviews
      expect(after.cameraSubpreviewFps, 12);
      expect(after.swapCameraPreviews, isTrue);
    });

    testWidgets('CameraPage persists aspect ratio across restarts, resets it on reset, and does NOT persist left-handed mode', (tester) async {
      tester.view.physicalSize = const Size(412, 915);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final tmpDir = Directory.systemTemp.createTempSync('pm_r159_cam_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final settingsFile = File('${tmpDir.path}${Platform.pathSeparator}settings.json');
      final exportFile = File('${tmpDir.path}${Platform.pathSeparator}camera_export_settings.json');
      final presetsFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');

      Widget buildCam(Key key) => MaterialApp(
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            locale: const Locale('zh'),
            home: CameraPage(
              key: key,
              latestItem: null,
              onPhotoCaptured: (_) {},
              enableNativeCamera: false,
              appSettingsOverrideFile: settingsFile,
              cameraExportSettingsOverrideFile: exportFile,
              presetStoreOverrideFile: presetsFile,
            ),
          );

      await tester.pumpWidget(buildCam(const ValueKey('cam_run_1')));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));
      await tester.pump();

      // Switch aspect ratio to 9:16
      await tester.tap(find.byKey(const ValueKey<String>('camera_param_aspect')));
      await tester.pump(const Duration(milliseconds: 250));
      await tester.tap(find.byKey(const ValueKey<String>('camera_aspect_opt_r9x16')));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));
      await tester.pump();

      // Verify disk stored r9x16
      final persisted = await tester.runAsync(
        () => AppSettingsStore.instance.load(overrideFile: settingsFile),
      );
      expect(persisted!.cameraAspectRatio, 'r9x16');

      // Simulate app restart / update by mounting a brand-new CameraPage
      await tester.pumpWidget(buildCam(const ValueKey('cam_run_2')));
      for (var i = 0; i < 10; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 40)));
        await tester.pump();
        if (find
            .descendant(
              of: find.byKey(const ValueKey<String>('camera_param_aspect')),
              matching: find.text('9:16'),
            )
            .evaluate()
            .isNotEmpty) {
          break;
        }
      }

      // Aspect ratio button should restore 9:16
      expect(
        find.descendant(
          of: find.byKey(const ValueKey<String>('camera_param_aspect')),
          matching: find.text('9:16'),
        ),
        findsOneWidget,
      );

      // Left-handed mode must NOT be persisted (shutter group stays on right side)
      final shutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      final aspectRect = tester.getRect(find.byKey(const ValueKey<String>('camera_param_aspect')));
      expect(shutterRect.center.dx, greaterThan(aspectRect.center.dx));

      // Reset camera settings restores aspect ratio back to 3:4
      await tester.tap(find.byIcon(Icons.tune));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      await tester.ensureVisible(find.byKey(const ValueKey<String>('camera_settings_reset_btn')));
      await tester.pump();
      await tester.tap(find.byKey(const ValueKey<String>('camera_settings_reset_btn')));
      await tester.pump(const Duration(milliseconds: 100));
      await tester.tap(find.byKey(const ValueKey<String>('camera_settings_reset_btn')));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));
      await tester.pump();

      final afterReset = await tester.runAsync(
        () => AppSettingsStore.instance.load(overrideFile: settingsFile),
      );
      expect(afterReset!.cameraAspectRatio, 'r3x4');
    });

    test('ExportService.saveCameraSettings atomically writes and reloads settings', () async {
      final tmpDir = Directory.systemTemp.createTempSync('pm_r159_exp_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final exportFile = File('${tmpDir.path}${Platform.pathSeparator}camera_export_settings.json');

      const custom = ExportSettings(
        format: ExportFormat.ultraHdrJpeg,
        quality: 96,
        keepMetadata: true,
        keepGps: true,
      );
      await ExportService.instance.saveCameraSettings(custom, overrideFile: exportFile);
      final loaded = await ExportService.instance.loadCameraSettings(overrideFile: exportFile);
      expect(loaded.format, ExportFormat.ultraHdrJpeg);
      expect(loaded.quality, 96);
      expect(loaded.keepMetadata, isTrue);
      expect(loaded.keepGps, isTrue);
    });
  });
}

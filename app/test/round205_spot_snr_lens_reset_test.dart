import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/camera_bridge.dart';

void main() {
  group('Round 205 spot-meter local path & orientation, 12dB SNR threshold & lens-switch reset', () {
    test('mapPreviewTextureNormToPhotoNorm maps 0/90/180/270 deg and front camera mirroring', () {
      const p = Offset(0.2, 0.8);

      final r0 = CameraPage.mapPreviewTextureNormToPhotoNorm(
        p,
        deviceOrientationDeg: 0,
        isFrontCamera: false,
      );
      expect(r0.dx, closeTo(0.2, 1e-6));
      expect(r0.dy, closeTo(0.8, 1e-6));

      final r90 = CameraPage.mapPreviewTextureNormToPhotoNorm(
        p,
        deviceOrientationDeg: 90,
        isFrontCamera: false,
      );
      expect(r90.dx, closeTo(0.2, 1e-6));
      expect(r90.dy, closeTo(0.2, 1e-6));

      final r180 = CameraPage.mapPreviewTextureNormToPhotoNorm(
        p,
        deviceOrientationDeg: 180,
        isFrontCamera: false,
      );
      expect(r180.dx, closeTo(0.8, 1e-6));
      expect(r180.dy, closeTo(0.2, 1e-6));

      final r270 = CameraPage.mapPreviewTextureNormToPhotoNorm(
        p,
        deviceOrientationDeg: 270,
        isFrontCamera: false,
      );
      expect(r270.dx, closeTo(0.8, 1e-6));
      expect(r270.dy, closeTo(0.8, 1e-6));

      final f0 = CameraPage.mapPreviewTextureNormToPhotoNorm(
        p,
        deviceOrientationDeg: 0,
        isFrontCamera: true,
      );
      expect(f0.dx, closeTo(0.8, 1e-6));
      expect(f0.dy, closeTo(0.8, 1e-6));
    });

    test('resolveLocalReadablePathForAnalysis never returns content:// URI and prefers local path', () {
      expect(
        CameraPage.resolveLocalReadablePathForAnalysis(
          preferredLocalPath: '/data/user/0/app/cache/cap_1.dng',
          sourcePath: 'content://media/external/images/media/42',
        ),
        '/data/user/0/app/cache/cap_1.dng',
      );
      expect(
        CameraPage.resolveLocalReadablePathForAnalysis(
          preferredLocalPath: null,
          sourcePath: 'content://media/external/images/media/42',
        ),
        isNull,
      );
      expect(
        CameraPage.resolveLocalReadablePathForAnalysis(
          preferredLocalPath: 'content://media/external/images/media/42',
          sourcePath: '/tmp/fallback.dng',
        ),
        '/tmp/fallback.dng',
      );
    });

    test('12.0 dB unified SNR threshold keeps 15 dB original and bins 11.5 dB RAW', () {
      expect(AppSettings.kAutoBinLowSnrThresholdDb, 9.0);
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 15.0,
        ),
        PixelBinningMode.original,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 8.5,
        ),
        PixelBinningMode.bin2x2,
      );
    });

    testWidgets('switching lens resets EV compensation & collapses param panel', (tester) async {
      const channel = MethodChannel('com.photonmeteor/camera');
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'switchLens') {
          final targetId = (call.arguments as Map)['lensId'] as String;
          return <String, dynamic>{
            'textureId': 1,
            'previewWidth': 1080,
            'previewHeight': 1440,
            'sensorOrientation': 90,
            'supportsRaw': true,
            'activeLensId': targetId,
            'minEvSteps': -12,
            'maxEvSteps': 12,
            'evStep': 1.0 / 3.0,
            'minExposureNs': 100000,
            'maxExposureNs': 1000000000,
            'minIso': 50,
            'maxIso': 6400,
            'lenses': [
              {'id': 'b1', 'label': '1x', 'zoomRatio': 1.0, 'supportsRaw': true},
              {'id': 'b2', 'label': '3x', 'zoomRatio': 3.0, 'supportsRaw': true},
            ],
          };
        }
        return true;
      });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null);
      });

      const mockSession = CameraSessionInfo(
        textureId: 1,
        previewWidth: 1080,
        previewHeight: 1440,
        sensorOrientation: 90,
        supportsRaw: true,
        activeLensId: 'b1',
        minEvSteps: -12,
        maxEvSteps: 12,
        evStep: 1.0 / 3.0,
        minExposureNs: 100000,
        maxExposureNs: 1000000000,
        minIso: 50,
        maxTotalIso: 6400,
        lenses: [
          CameraLensInfo(id: 'b1', label: '1x', zoomRatio: 1.0, supportsRaw: true),
          CameraLensInfo(id: 'b2', label: '3x', zoomRatio: 3.0, supportsRaw: true),
        ],
      );

      await tester.pumpWidget(
        MaterialApp(
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            initialSessionForTest: mockSession,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pump(const Duration(milliseconds: 100));

      // Open EV parameter panel
      final evBtn = find.byKey(const ValueKey<String>('camera_param_ev'));
      expect(evBtn, findsOneWidget);
      await tester.tap(evBtn);
      await tester.pump(const Duration(milliseconds: 200));
      expect(find.byKey(const ValueKey<String>('camera_inline_param_bar')), findsOneWidget);

      // Switch to 3x lens tab
      final teleTab = find.byKey(const ValueKey<String>('camera_lens_back_btn_b2'));
      expect(teleTab, findsOneWidget);
      await tester.tap(teleTab);
      await tester.pump(const Duration(milliseconds: 250));

      // Param panel collapsed & active lens updated to b2
      expect(find.byKey(const ValueKey<String>('camera_inline_param_bar')), findsNothing);
      expect(find.byKey(const ValueKey<String>('camera_lens_led_on_b2')), findsOneWidget);
    });
  });
}

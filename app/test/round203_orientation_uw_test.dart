import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/camera_auto_calibrator.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/services/camera_lens_calibration_store.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const cameraChannel = MethodChannel('com.photonmeteor/camera');

  setUp(() {
    CameraBridge.instance.debugIsAndroidOverride = true;
  });

  tearDown(() {
    CameraBridge.instance.debugIsAndroidOverride = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(cameraChannel, null);
  });

  group('Round 203: Per-lens orientationFix, preview wrap & UW discovery diagnostics', () {
    test('CustomLensSlot and CameraSessionInfo round-trip orientationFix with safe fallback', () {
      const slot = CustomLensSlot(
        id: 'tele_3x',
        label: '3x',
        candidateId: '3',
        openCameraId: '3',
        focal35mm: 72.0,
        zoomRatio: 3.0,
        maxPixels: 50000000,
        supportsRaw: true,
        orientationFix: 'flipV',
      );
      final restored = CustomLensSlot.fromMap(slot.toMap());
      expect(restored.orientationFix, 'flipV');
      expect(restored.copyWith(orientationFix: 'rotate180').orientationFix, 'rotate180');

      final invalid = CustomLensSlot.fromMap({
        ...slot.toMap(),
        'orientationFix': 'bogus_mode',
      });
      expect(invalid.orientationFix, 'auto');

      final sess = CameraSessionInfo.fromMap({
        'textureId': 7,
        'previewWidth': 1080,
        'previewHeight': 1440,
        'sensorOrientation': 270,
        'orientationFix': 'flipV',
        'activeLensId': '3',
        'supportsRaw': true,
        'minEvSteps': -12,
        'maxEvSteps': 12,
        'evStep': 0.33,
        'minExposureNs': 100000,
        'maxExposureNs': 1000000000,
      });
      expect(sess.orientationFix, 'flipV');
      expect(sess.sensorOrientation, 270);
    });

    test('CameraPage.wrapPreviewWithOrientationFix wraps flipV, flipH, rotate180 and passthrough auto', () {
      const child = SizedBox(width: 10, height: 10);

      expect(
        CameraPage.wrapPreviewWithOrientationFix(child: child, orientationFix: 'auto'),
        same(child),
      );
      expect(
        CameraPage.wrapPreviewWithOrientationFix(child: child, orientationFix: 'flipV'),
        isA<Transform>(),
      );
      expect(
        CameraPage.wrapPreviewWithOrientationFix(child: child, orientationFix: 'flipH'),
        isA<Transform>(),
      );
      final rot = CameraPage.wrapPreviewWithOrientationFix(child: child, orientationFix: 'rotate180');
      expect(rot, isA<RotatedBox>());
      expect((rot as RotatedBox).quarterTurns, 2);
    });

    test('CameraAutoCalibrator preserves existing orientationFix and logs f35/z on Stage 1 failure', () async {
      final tempDir = await Directory.systemTemp.createTemp('pm_r203_cal_');
      addTearDown(() => tempDir.deleteSync(recursive: true));
      final calFile = File('${tempDir.path}/cal.json');

      String activeId = '';
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(cameraChannel, (call) async {
        switch (call.method) {
          case 'getCameraEnvironmentReport':
            return {
              'socFamily': 'MEDIATEK',
              'romLabel': 'OriginOS 6',
              'platformPolicy': {'closeCooldownMs': 0},
              'report': '--- Environment & Hardware Audit ---',
            };
          case 'testOpenCandidate':
            final args = Map<dynamic, dynamic>.from(call.arguments as Map);
            activeId = args['candidateId']?.toString() ?? '';
            if (activeId == '4') {
              return {'ok': false, 'error': 'Camera error 4'};
            }
            return {
              'ok': true,
              'textureId': 1,
              'previewWidth': 1080,
              'previewHeight': 1440,
              'sensorOrientation': 90,
              'orientationFix': args['orientationFix']?.toString() ?? 'auto',
              'activeLensId': activeId,
              'activeLensFacing': 'back',
              'supportsRaw': args['supportsRaw'] == true,
              'minEvSteps': -12,
              'maxEvSteps': 12,
              'evStep': 0.33,
              'minExposureNs': 100000,
              'maxExposureNs': 1000000000,
              'lenses': const [],
            };
          case 'probeActivePreviewHealth':
            return {
              'opened': true,
              'blackScreen': false,
              'fps': 30.0,
              'previewAvgLinY': 0.25,
              'zslActive': true,
              'subPreviewFallback': false,
              'subPreviewCorrupt': false,
              'subPreviewBlackBorderFrac': 0.0,
            };
          case 'probeAndCalibrateActiveLens':
            return {
              'ok': true,
              'blackScreen': false,
              'rawCorrupt': false,
              'score': 90,
              'report': 'OK $activeId',
            };
          case 'probeHdrBurstCapture':
            return null;
          default:
            return null;
        }
      });

      final candidates = [
        const RawCameraCandidate(
          candidateId: '4',
          openCameraId: '4',
          focal35mm: 15.0,
          zoomRatio: 0.63,
          maxPixels: 50000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '0.6x',
        ),
        const RawCameraCandidate(
          candidateId: '0@zoom_uw',
          openCameraId: '0',
          zoomRatioOverride: 0.67,
          focal35mm: 16.0,
          zoomRatio: 0.67,
          maxPixels: 12000000,
          supportsRaw: false,
          isLogical: true,
          isPhysicalSub: false,
          isZoomFallback: true,
          label: '0.6x',
        ),
        const RawCameraCandidate(
          candidateId: '0',
          openCameraId: '0',
          focal35mm: 24.0,
          zoomRatio: 1.0,
          maxPixels: 12000000,
          supportsRaw: true,
          isLogical: true,
          isPhysicalSub: false,
          label: '1x',
        ),
        const RawCameraCandidate(
          candidateId: '3',
          openCameraId: '3',
          focal35mm: 85.0,
          zoomRatio: 3.5,
          maxPixels: 50000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '3.5x',
        ),
      ];

      final existing = [
        const CustomLensSlot(
          id: 'auto_tele_3x',
          label: '3.5x',
          candidateId: '3',
          openCameraId: '3',
          focal35mm: 85.0,
          zoomRatio: 3.5,
          maxPixels: 50000000,
          supportsRaw: true,
          orientationFix: 'flipV',
        ),
      ];

      final res = await CameraAutoCalibrator.run(
        isZh: true,
        initialCandidates: candidates,
        existingSlots: existing,
        autoApply: false,
        platformIsAndroidOverride: true,
        settleDelay: Duration.zero,
        calibrationOverrideFile: calFile,
      );

      // Failed hidden UW '4' logs f35 & z, and logical UW '0@zoom_uw' succeeds
      expect(res.report, contains('FAIL open: 4'));
      expect(res.report, contains('f35=15.0, z=0.63'));
      expect(res.recommendedSlots.any((s) => s.candidateId == '0@zoom_uw'), isTrue);

      // Existing periscope orientationFix ('flipV') is preserved across re-calibration
      final tele = res.recommendedSlots.firstWhere((s) => s.candidateId == '3');
      expect(tele.orientationFix, 'flipV');
    });
  });
}

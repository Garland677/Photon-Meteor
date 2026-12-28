import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/services/app_update_service.dart';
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

  group('Round 200 (v1.3.6): Hidden OEM lens discovery, quality-gated fallback & version bump', () {
    test('AppUpdateService default version is 1.3.6', () {
      AppUpdateService.instance.resetForTest();
      expect(AppUpdateService.instance.currentVersion, '1.3.6');
    });

    test('RawCameraCandidate round-trips isHiddenId & isZoomFallback and formats subtitle', () {
      final hidden = RawCameraCandidate.fromMap({
        'candidateId': '4',
        'openCameraId': '4',
        'focal35mm': 65.0,
        'zoomRatio': 2.7,
        'maxPixels': 50000000,
        'supportsRaw': true,
        'isLogical': false,
        'isPhysicalSub': false,
        'isHiddenId': true,
        'isZoomFallback': false,
        'facing': 'back',
        'label': '3x',
      });
      expect(hidden.isHiddenId, isTrue);
      expect(hidden.isZoomFallback, isFalse);
      expect(hidden.subtitle, contains('隐藏独立 4'));
      expect(hidden.subtitle, contains('RAW'));
      expect(hidden.toMap()['isHiddenId'], isTrue);

      final zoomFb = RawCameraCandidate.fromMap({
        'candidateId': '0@zoom_tele',
        'openCameraId': '0',
        'zoomRatioOverride': 3.0,
        'focal35mm': 72.0,
        'zoomRatio': 3.0,
        'maxPixels': 12000000,
        'supportsRaw': false,
        'isLogical': true,
        'isPhysicalSub': false,
        'isHiddenId': false,
        'isZoomFallback': true,
        'facing': 'back',
        'label': '3x',
      });
      expect(zoomFb.isZoomFallback, isTrue);
      expect(zoomFb.subtitle, contains('逻辑变焦 0'));
      expect(zoomFb.toMap()['isZoomFallback'], isTrue);
    });

    test('formatCamera2ApiBadges includes hidden ID, zoom fallback & fallback markers', () {
      final zhHidden = CameraAutoCalibrator.formatCamera2ApiBadges({
        'isHiddenId': true,
        'fallbackFrom': '3',
        'supportsRaw': false,
      }, isZh: true);
      expect(zhHidden, contains('隐藏ID'));
      expect(zhHidden, contains('已自动回退'));

      final enZoom = CameraAutoCalibrator.formatCamera2ApiBadges({
        'isZoomFallback': true,
        'supportsRaw': false,
      }, isZh: false);
      expect(enZoom, contains('ZoomFallback'));
    });

    test('Hidden RAW prioritized when healthy; corrupt hidden RAW falls back to optical JPG over logical zoom', () async {
      final tempDir = await Directory.systemTemp.createTemp('pm_r200_a_');
      addTearDown(() => tempDir.deleteSync(recursive: true));
      final calFile = File('${tempDir.path}/cal.json');

      String activeCandidateId = '';
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(cameraChannel, (call) async {
        switch (call.method) {
          case 'getCameraEnvironmentReport':
            return {'report': '--- Environment & Hardware Audit ---\n  hiddenId=3 hiddenId=4'};
          case 'testOpenCandidate':
            final args = Map<dynamic, dynamic>.from(call.arguments as Map);
            activeCandidateId = args['candidateId']?.toString() ?? '';
            return {
              'ok': true,
              'textureId': 1,
              'previewWidth': 1080,
              'previewHeight': 1440,
              'sensorOrientation': 90,
              'activeLensId': activeCandidateId,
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
              'previewAvgLinY': 0.22,
              'zslActive': true,
              'subPreviewFallback': false,
              'subPreviewCorrupt': false,
              'subPreviewBlackBorderFrac': 0.0,
            };
          case 'probeAndCalibrateActiveLens':
            if (activeCandidateId == '3') {
              // Hidden UW RAW corrupt -> should fall back to 3_jpg (optical), NOT 0@zoom_uw
              return {
                'ok': true,
                'blackScreen': false,
                'rawCorrupt': true,
                'score': 0,
                'report': 'UW hidden RAW corrupt',
              };
            }
            return {
              'ok': true,
              'blackScreen': false,
              'rawCorrupt': false,
              'score': 92,
              'wbGainR': 1.0,
              'wbGainB': 1.0,
              'exposureBiasEv': 0.0,
              'report': 'OK $activeCandidateId',
            };
          case 'probeHdrBurstCapture':
            return null;
          default:
            return null;
        }
      });

      final candidates = [
        // Hidden UW RAW + optical JPG + logical zoom fallback
        const RawCameraCandidate(
          candidateId: '3',
          openCameraId: '3',
          focal35mm: 15.0,
          zoomRatio: 0.6,
          maxPixels: 8000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '0.6x',
        ),
        const RawCameraCandidate(
          candidateId: '3_jpg',
          openCameraId: '3',
          focal35mm: 15.0,
          zoomRatio: 0.6,
          maxPixels: 8000000,
          supportsRaw: false,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '0.6x',
        ),
        const RawCameraCandidate(
          candidateId: '0@zoom_uw',
          openCameraId: '0',
          zoomRatioOverride: 0.6,
          focal35mm: 15.0,
          zoomRatio: 0.6,
          maxPixels: 12000000,
          supportsRaw: false,
          isLogical: true,
          isPhysicalSub: false,
          isZoomFallback: true,
          label: '0.6x',
        ),
        // Hidden Tele RAW + optical JPG + logical zoom fallback
        const RawCameraCandidate(
          candidateId: '4',
          openCameraId: '4',
          focal35mm: 65.0,
          zoomRatio: 2.7,
          maxPixels: 50000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '3x',
        ),
        const RawCameraCandidate(
          candidateId: '4_jpg',
          openCameraId: '4',
          focal35mm: 65.0,
          zoomRatio: 2.7,
          maxPixels: 50000000,
          supportsRaw: false,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '3x',
        ),
        const RawCameraCandidate(
          candidateId: '0@zoom_tele',
          openCameraId: '0',
          zoomRatioOverride: 3.0,
          focal35mm: 72.0,
          zoomRatio: 3.0,
          maxPixels: 12000000,
          supportsRaw: false,
          isLogical: true,
          isPhysicalSub: false,
          isZoomFallback: true,
          label: '3x',
        ),
      ];

      final res = await CameraAutoCalibrator.run(
        isZh: true,
        initialCandidates: candidates,
        autoApply: false,
        platformIsAndroidOverride: true,
        settleDelay: Duration.zero,
        calibrationOverrideFile: calFile,
      );

      final uwSlot = res.recommendedSlots.firstWhere((s) => s.zoomRatio < 0.85);
      final teleSlot = res.recommendedSlots.firstWhere((s) => s.zoomRatio >= 2.4);
      expect(uwSlot.candidateId, '3_jpg');
      expect(teleSlot.candidateId, '4');
      expect(teleSlot.supportsRaw, isTrue);

      final uwRow = res.summaryRows.firstWhere((r) => r['candidateId'] == '3_jpg');
      expect(uwRow['fallbackFrom'], '3');
      expect(uwRow['isHiddenId'], isTrue);
    });

    test('Blocked hidden ID falls back to logical zoom; quality defect triggers fallback; all-failed non-main bucket is omitted', () async {
      final tempDir = await Directory.systemTemp.createTemp('pm_r200_b_');
      addTearDown(() => tempDir.deleteSync(recursive: true));
      final calFile = File('${tempDir.path}/cal.json');

      String activeCandidateId = '';
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(cameraChannel, (call) async {
        switch (call.method) {
          case 'getCameraEnvironmentReport':
            return {'report': '--- Environment & Hardware Audit ---'};
          case 'testOpenCandidate':
            final args = Map<dynamic, dynamic>.from(call.arguments as Map);
            activeCandidateId = args['candidateId']?.toString() ?? '';
            // OEM blocks opening hidden tele ID 4
            if (activeCandidateId == '4' || activeCandidateId == '4_jpg') {
              return null;
            }
            return {
              'ok': true,
              'textureId': 1,
              'previewWidth': 1080,
              'previewHeight': 1440,
              'sensorOrientation': 90,
              'activeLensId': activeCandidateId,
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
              'previewAvgLinY': 0.2,
              'zslActive': true,
              'subPreviewFallback': false,
              'subPreviewCorrupt': false,
              'subPreviewBlackBorderFrac': 0.0,
            };
          case 'probeAndCalibrateActiveLens':
            if (activeCandidateId == '3') {
              // All UW candidates fail Stage 2 -> should be omitted from recommendedSlots
              return {'ok': false, 'blackScreen': true, 'rawCorrupt': false, 'score': 0, 'report': 'UW black'};
            }
            if (activeCandidateId == '0') {
              // Main RAW has severe quality defect score=30 -> probes 0_jpg (score=88) and prefers 0_jpg
              return {'ok': true, 'blackScreen': false, 'rawCorrupt': false, 'score': 30, 'report': 'Main RAW defective'};
            }
            return {
              'ok': true,
              'blackScreen': false,
              'rawCorrupt': false,
              'score': 88,
              'report': 'Healthy $activeCandidateId',
            };
          case 'probeHdrBurstCapture':
            return null;
          default:
            return null;
        }
      });

      final candidates = [
        // UW hidden only, fails Stage 2 -> must be omitted
        const RawCameraCandidate(
          candidateId: '3',
          openCameraId: '3',
          focal35mm: 15.0,
          zoomRatio: 0.6,
          maxPixels: 8000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '0.6x',
        ),
        // Main RAW defective (score 30) -> falls back to 0_jpg (score 88)
        const RawCameraCandidate(
          candidateId: '0',
          openCameraId: '0',
          focal35mm: 24.0,
          zoomRatio: 1.0,
          maxPixels: 12000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          label: '1x',
        ),
        const RawCameraCandidate(
          candidateId: '0_jpg',
          openCameraId: '0',
          focal35mm: 24.0,
          zoomRatio: 1.0,
          maxPixels: 12000000,
          supportsRaw: false,
          isLogical: false,
          isPhysicalSub: false,
          label: '1x',
        ),
        // Tele hidden blocked -> falls back to 0@zoom_tele
        const RawCameraCandidate(
          candidateId: '4',
          openCameraId: '4',
          focal35mm: 65.0,
          zoomRatio: 2.7,
          maxPixels: 50000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '3x',
        ),
        const RawCameraCandidate(
          candidateId: '0@zoom_tele',
          openCameraId: '0',
          zoomRatioOverride: 3.0,
          focal35mm: 72.0,
          zoomRatio: 3.0,
          maxPixels: 12000000,
          supportsRaw: false,
          isLogical: true,
          isPhysicalSub: false,
          isZoomFallback: true,
          label: '3x',
        ),
      ];

      final res = await CameraAutoCalibrator.run(
        isZh: true,
        initialCandidates: candidates,
        autoApply: false,
        platformIsAndroidOverride: true,
        settleDelay: Duration.zero,
        calibrationOverrideFile: calFile,
      );

      // UW failed all candidates -> omitted from recommendedSlots, present in summaryRows as omitted
      expect(res.recommendedSlots.where((s) => s.zoomRatio < 0.85), isEmpty);
      final uwRow = res.summaryRows.firstWhere((r) => r['candidateId'] == '3');
      expect(uwRow['omitted'], isTrue);
      expect(uwRow['warnings'], contains('ALL_CANDIDATES_FAILED_OMITTED'));

      // Main fell back from defective RAW (score 30) to healthy 0_jpg (score 88)
      final mainSlot = res.recommendedSlots.firstWhere((s) => s.zoomRatio >= 0.85 && s.zoomRatio <= 1.45);
      expect(mainSlot.candidateId, '0_jpg');

      // Tele fell back from blocked hidden ID 4 to 0@zoom_tele
      final teleSlot = res.recommendedSlots.firstWhere((s) => s.zoomRatio >= 2.4);
      expect(teleSlot.candidateId, '0@zoom_tele');
      final teleRow = res.summaryRows.firstWhere((r) => r['candidateId'] == '0@zoom_tele');
      expect(teleRow['isZoomFallback'], isTrue);
    });
  });
}

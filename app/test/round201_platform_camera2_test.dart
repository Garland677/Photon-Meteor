import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/pages/lens_calibration_page.dart';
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

  group('Round 201: Non-Qualcomm platform policy, main-first probe order, error propagation & single TXT export', () {
    test('Stage 1 probes main first, restores focal-length display order, and logs native open error + platformPolicy', () async {
      final tempDir = await Directory.systemTemp.createTemp('pm_r201_probe_');
      addTearDown(() => tempDir.deleteSync(recursive: true));
      final calFile = File('${tempDir.path}/cal.json');

      final openOrder = <String>[];
      String activeCandidateId = '';

      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(cameraChannel, (call) async {
        switch (call.method) {
          case 'getCameraEnvironmentReport':
            return {
              'socFamily': 'MEDIATEK',
              'romLabel': 'OriginOS 6',
              'platformPolicy': {
                'preferStandaloneOverPhysicalRaw': true,
                'avoidPhysicalPreviewBinding': true,
                'disableVideoStabOnPhysicalSub': true,
                'closeCooldownMs': 350,
                'conservativeZsl': false,
                'allowHiddenIdProbing': true,
                'blockManualCcmWhenAwbAuto': true,
              },
              'report': '--- Environment & Hardware Audit ---\nPlatformProfile: socFamily=MEDIATEK rom=OriginOS 6',
            };
          case 'testOpenCandidate':
            final args = Map<dynamic, dynamic>.from(call.arguments as Map);
            activeCandidateId = args['candidateId']?.toString() ?? '';
            openOrder.add(activeCandidateId);
            if (activeCandidateId == '0@phys_4_raw') {
              return {'ok': false, 'error': 'Camera error 4'};
            }
            return {
              'ok': true,
              'textureId': 1,
              'previewWidth': 1080,
              'previewHeight': 1440,
              'sensorOrientation': 90,
              'activeLensId': activeCandidateId,
              'activeLensFacing': activeCandidateId == '1' ? 'front' : 'back',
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
              'score': 92,
              'report': 'OK $activeCandidateId',
            };
          case 'probeHdrBurstCapture':
            return null;
          default:
            return null;
        }
      });

      final candidates = [
        // Deliberately pass UW first in initialCandidates to prove Stage 1 reorders to main-first
        const RawCameraCandidate(
          candidateId: '0@phys_4_raw',
          openCameraId: '0',
          physicalCameraId: '4',
          zoomRatioOverride: 0.67,
          focal35mm: 16.0,
          zoomRatio: 0.67,
          maxPixels: 12000000,
          supportsRaw: true,
          isLogical: true,
          isPhysicalSub: true,
          label: '0.6x',
        ),
        const RawCameraCandidate(
          candidateId: '4',
          openCameraId: '4',
          focal35mm: 16.0,
          zoomRatio: 0.67,
          maxPixels: 12000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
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
          focal35mm: 72.0,
          zoomRatio: 3.0,
          maxPixels: 12000000,
          supportsRaw: true,
          isLogical: false,
          isPhysicalSub: false,
          isHiddenId: true,
          label: '3x',
        ),
        const RawCameraCandidate(
          candidateId: '1',
          openCameraId: '1',
          focal35mm: 24.0,
          zoomRatio: 1.0,
          maxPixels: 12000000,
          supportsRaw: false,
          isLogical: false,
          isPhysicalSub: false,
          facing: 'front',
          label: '前置',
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

      // 1. Stage 1 MUST probe main ('0') first before UW ('4' / '0@phys_4_raw')
      expect(openOrder.first, '0');

      // 2. Native open error for '0@phys_4_raw' MUST be logged verbatim (never swallowed)
      expect(res.report, contains('FAIL open: 0@phys_4_raw'));
      expect(res.report, contains('err=Camera error 4'));
      expect(res.report, contains('elapsedMs='));

      // 3. Final recommendedSlots MUST be restored to canonical focal-length order: uw -> main -> tele -> front
      expect(res.recommendedSlots.map((s) => s.candidateId).toList(), ['4', '0', '3', '1']);

      // 4. Structured diagnostics JSON includes socFamily, romLabel & platformPolicy
      final diag = jsonDecode(res.debugDiagJson) as Map<String, dynamic>;
      expect(diag['socFamily'], 'MEDIATEK');
      expect(diag['romLabel'], 'OriginOS 6');
      expect((diag['platformPolicy'] as Map)['closeCooldownMs'], 350);
    });

    test('saveDiagnosticsReport exports unified TXT with location & bytes, and LensCalibrationPage no longer invokes saveDebugBundleZip', () async {
      String? capturedFileName;
      String? capturedReport;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(cameraChannel, (call) async {
        if (call.method == 'saveDiagnosticsReport') {
          final args = Map<dynamic, dynamic>.from(call.arguments as Map);
          capturedFileName = args['fileName']?.toString();
          capturedReport = args['report']?.toString();
          return {
            'ok': true,
            'fileName': capturedFileName,
            'location': 'Downloads/PhotonMeteor/$capturedFileName',
            'bytes': capturedReport?.length ?? 0,
          };
        }
        return null;
      });

      final res = await CameraBridge.instance.saveDiagnosticsReport(
        report: '=== Diagnostics ===\n--- Structured Diagnostics JSON ---\n{"socFamily":"MEDIATEK"}',
        fileName: 'pm_camera_debug_20261227000000.txt',
      );
      expect(res?['ok'], isTrue);
      expect(res?['location'], 'Downloads/PhotonMeteor/pm_camera_debug_20261227000000.txt');
      expect(capturedFileName, endsWith('.txt'));
      expect(capturedReport, contains('Structured Diagnostics JSON'));

      // Verify LensCalibrationPage no longer calls saveDebugBundleZip
      final pageSrc = File('lib/pages/lens_calibration_page.dart').readAsStringSync();
      expect(pageSrc.contains('saveDebugBundleZip'), isFalse);
      expect(pageSrc.contains('pm_camera_debug_'), isTrue);
    });

    test('LensCalibrationPage.sanitizeOpenCameraId strips synthetic suffixes across init & reset', () {
      expect(LensCalibrationPage.sanitizeOpenCameraId('0@phys_4_raw'), '0');
      expect(LensCalibrationPage.sanitizeOpenCameraId('0@phys_4_jpg'), '0');
      expect(LensCalibrationPage.sanitizeOpenCameraId('0@zoom_tele_jpg'), '0');
      expect(LensCalibrationPage.sanitizeOpenCameraId('2_jpg'), '2');
      expect(LensCalibrationPage.sanitizeOpenCameraId('3_raw'), '3');
      expect(LensCalibrationPage.sanitizeOpenCameraId('0:4'), '0');
      expect(LensCalibrationPage.sanitizeOpenCameraId('4'), '4');

      final pageSrc = File('lib/pages/lens_calibration_page.dart').readAsStringSync();
      expect(RegExp(r'LensCalibrationPage\.sanitizeOpenCameraId\(l\.id\)').allMatches(pageSrc).length, greaterThanOrEqualTo(2));
    });
  });
}

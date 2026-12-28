import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/camera_bridge.dart';

void main() {
  group('Round 209: Split-AE drag convergence & apply-confirmation invariants', () {
    test('PhotonCameraController.kt eliminates 2-frame false confirm and guards antibanding/priority state', () {
      final ktFile = File('android/app/src/main/kotlin/com/photonmeteor/photon_meteor/PhotonCameraController.kt');
      expect(ktFile.existsSync(), isTrue);
      final src = ktFile.readAsStringSync();

      // 1. No premature frame-2 release in onCaptureCompleted
      expect(src.contains('spotAeTagMatchedFrames >= 2'), isFalse);
      expect(src.contains('priorityAeTagMatchedFrames >= 2'), isFalse);
      expect(src.contains('val stableClamped = spotAeTagMatchedFrames >= 4 && expStableWithPrev && isoStableWithPrev'), isTrue);
      expect(src.contains('val stableClamped = priorityAeTagMatchedFrames >= 4 && expStableWithPrev && isoStableWithPrev'), isTrue);

      // 2. Tv/Av setSplitAeRegion resets direction/hold memory and preserves in-flight waitingApply
      expect(src.contains('val wasConverging = priorityAePermanentConverging'), isTrue);
      expect(src.contains('priorityAeLastDir = 0'), isTrue);
      expect(src.contains('priorityAeLastDirMs = 0L'), isTrue);

      // 3. P & Tv/Av post-release convergence budgets increased
      expect(src.contains('if (dragging) 2500L else 2200L'), isTrue);
      expect(src.contains('val maxMs = if (spotAeForFlash) 1350L else 2200L'), isTrue);
      expect(src.contains('spotAeSteps >= 10'), isTrue);
      expect(src.contains('priorityAePermanentSteps >= 10'), isTrue);
      expect(src.contains('(now - priorityAePermanentStartMs) >= 2400L'), isTrue);

      // 4. Antibanding stall recovery in both P and Av modes
      expect(src.contains('snapAntibanding: Boolean = true'), isTrue);
      expect(src.contains('snapAntibanding = false'), isTrue);
      expect(src.contains('val pinnedBySnap ='), isTrue);

      // 5. Synchronous waiting-apply arming before cameraHandler?.post in stepPriorityAeFromImage
      expect(src.contains('// Round 209: arm waiting flag synchronously before posting'), isTrue);
    });

    testWidgets('CameraPage preview GestureDetector wires onPanCancel to finish split-AE drag cleanly', (WidgetTester tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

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
        hwMaxAnalogIso: 3200,
        lenses: [
          CameraLensInfo(id: 'b1', label: '1x', zoomRatio: 1.0, supportsRaw: true),
        ],
      );

      await tester.pumpWidget(
        MaterialApp(
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          locale: const Locale('zh'),
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            initialSessionForTest: mockSession,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();

      final previewLayer = find.byKey(const ValueKey<String>('camera_preview_gesture_layer'));
      final detector = tester.widget<GestureDetector>(previewLayer);
      expect(detector.onPanEnd, isNotNull);
      expect(detector.onPanCancel, isNotNull);

      final previewRect = tester.getRect(previewLayer);
      await tester.longPressAt(previewRect.center);
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);

      // Start a drag gesture, cross pan touch slop to detach AE ring, then cancel mid-flight
      final gesture = await tester.startGesture(previewRect.center);
      await gesture.moveBy(const Offset(30, -20));
      await tester.pump();
      await gesture.moveBy(const Offset(40, -25));
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);

      await gesture.cancel();
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);
    });
  });
}

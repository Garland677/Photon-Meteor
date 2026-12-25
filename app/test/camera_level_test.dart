import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/utils/camera_level_controller.dart';

/// Helper to construct a unit gravity vector `(gx, gy, gz)` for a rear camera
/// given `pitchDeg` (+ = tilted up, - = tilted down) and `rollDeg` (0 = upright
/// portrait, 90 = landscape left-edge-down).
(double, double, double) gravityFromPitchRoll(double pitchDeg, double rollDeg) {
  final p = pitchDeg * math.pi / 180.0;
  final r = rollDeg * math.pi / 180.0;
  final uz = -math.sin(p);
  final xy = math.cos(p);
  final ux = xy * math.sin(r);
  final uy = xy * math.cos(r);
  return (ux * 9.81, uy * 9.81, uz * 9.81);
}

void main() {
  group('CameraLevelController - Standard Horizon Mode', () {
    test('maps pitch 0° to center, +85° upward to bottom exit, -85° downward to top exit', () {
      expect(CameraLevelController.pitchToNormY(0.0), closeTo(0.5, 1e-6));
      expect(CameraLevelController.pitchToNormY(85.0), closeTo(1.0, 1e-6));
      expect(CameraLevelController.pitchToNormY(-85.0), closeTo(0.0, 1e-6));
      expect(CameraLevelController.pitchToNormY(42.5), closeTo(0.75, 1e-6));
      expect(CameraLevelController.pitchToNormY(-42.5), closeTo(0.25, 1e-6));

      final ctrl = CameraLevelController();
      var g = gravityFromPitchRoll(0.0, 0.0);
      var s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.showHorizonLine, isTrue);
      expect(s.pitchDeg, closeTo(0.0, 1e-3));

      g = gravityFromPitchRoll(85.5, 0.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.showHorizonLine, isFalse);
      expect(s.isZenithOrNadir, isTrue);

      g = gravityFromPitchRoll(-85.5, 0.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.showHorizonLine, isFalse);
      expect(s.isZenithOrNadir, isTrue);
    });

    test('turns horizon line green within 1° in both portrait and landscape and vibrates once', () {
      final ctrl = CameraLevelController();

      // Tilted away from level and pitch != 0 -> white line, LEDs off, no vibrate
      var g = gravityFromPitchRoll(15.0, 10.0);
      var s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isFalse);
      expect(s.leftLed, CameraLevelLedColor.off);
      expect(s.rightLed, CameraLevelLedColor.off);
      expect(s.shouldVibrate, isFalse);

      // Enter 0.8° portrait level -> green line + single vibration
      g = gravityFromPitchRoll(15.0, 0.8);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isTrue);
      expect(s.shouldVibrate, isTrue);

      // Stay level -> no duplicate vibration
      g = gravityFromPitchRoll(15.0, 0.2);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isTrue);
      expect(s.shouldVibrate, isFalse);

      // Rotate to landscape (90.7°, within 1° of 90°) after leaving level first
      g = gravityFromPitchRoll(15.0, 45.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isFalse);

      g = gravityFromPitchRoll(15.0, 90.7);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isTrue);
      expect(s.shouldVibrate, isTrue);
    });

    test('lights both edge LEDs green at center pitch and deduplicates simultaneous level+center vibration', () {
      final ctrl = CameraLevelController();

      // Start off-center and tilted
      var g = gravityFromPitchRoll(12.0, 8.0);
      ctrl.updateGravity(g.$1, g.$2, g.$3);

      // Align both pitch (0°) and roll (0°) on the same frame -> single deduplicated vibration
      g = gravityFromPitchRoll(0.0, 0.0);
      var s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isTrue);
      expect(s.leftLed, CameraLevelLedColor.green);
      expect(s.rightLed, CameraLevelLedColor.green);
      expect(s.shouldVibrate, isTrue);

      // Staying aligned does not re-vibrate
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.shouldVibrate, isFalse);
    });

    test('normal mode lights RED when only center height aligns, then GREEN when roll also aligns', () {
      final ctrl = CameraLevelController();

      // Start off-center & tilted
      var g = gravityFromPitchRoll(15.0, 12.0);
      var s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.leftLed, CameraLevelLedColor.off);
      expect(s.rightLed, CameraLevelLedColor.off);

      // Center height aligned (pitch 0°), roll still tilted (12°) -> RED LEDs + vibrate
      g = gravityFromPitchRoll(0.0, 12.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isFalse);
      expect(s.leftLed, CameraLevelLedColor.red);
      expect(s.rightLed, CameraLevelLedColor.red);
      expect(s.shouldVibrate, isTrue);

      // Now level roll (0°) while staying centered -> GREEN LEDs + GREEN line + vibrate (red->green)
      g = gravityFromPitchRoll(0.0, 0.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.horizonLineGreen, isTrue);
      expect(s.leftLed, CameraLevelLedColor.green);
      expect(s.rightLed, CameraLevelLedColor.green);
      expect(s.shouldVibrate, isTrue);
    });

    test('front camera mirrored preview preserves identical roll direction as rear camera', () {
      final ctrl = CameraLevelController();
      // Tilted phone (ux < 0, uy > 0 -> rollDeg = -15°)
      final g = gravityFromPitchRoll(0.0, -15.0);

      ctrl.updateContext(isFrontCamera: false, previewAspect: 3.0 / 4.0);
      final rearSnap = ctrl.updateGravity(g.$1, g.$2, g.$3);

      ctrl.updateContext(isFrontCamera: true, previewAspect: 3.0 / 4.0);
      final frontSnap = ctrl.updateGravity(g.$1, g.$2, g.$3);

      expect(rearSnap.rollDeg, closeTo(-15.0, 1e-3));
      expect(frontSnap.rollDeg, closeTo(-15.0, 1e-3));
    });

  });

  group('CameraLevelController - Zenith / Nadir 2-Axis Mode', () {
    test('long-edge 5° red / 2° green and short-edge left->right LED / right->left LED / 2° both', () {
      final ctrl = CameraLevelController();
      // Helper for pointing straight UP (rear camera toward ceiling, uz < 0)
      (double, double, double) zenithVec(double shortTiltRightDeg, double longTiltDeg) {
        // For pointingUp, camera tilted left means ux > 0, so tiltRight = -asin(ux)
        final ux = -math.sin(shortTiltRightDeg * math.pi / 180.0);
        final uy = math.sin(longTiltDeg * math.pi / 180.0);
        final uz = -math.sqrt((1.0 - ux * ux - uy * uy).clamp(0.0, 1.0));
        return (ux * 9.81, uy * 9.81, uz * 9.81);
      }

      // Long axis 6° -> pitch is 84° (< 85°), not yet in zenith mode, both LEDs off
      var v = zenithVec(0.0, 6.0);
      var s = ctrl.updateGravity(v.$1, v.$2, v.$3);
      expect(s.isZenithOrNadir, isFalse);
      expect(s.leftLed, CameraLevelLedColor.off);
      expect(s.rightLed, CameraLevelLedColor.off);

      // Long axis 3.5° (within 5° -> red allowed), short axis tilted LEFT (-3.5°) -> right LED red, left off + vibrate
      v = zenithVec(-3.5, 3.5);
      s = ctrl.updateGravity(v.$1, v.$2, v.$3);
      expect(s.leftLed, CameraLevelLedColor.off);
      expect(s.rightLed, CameraLevelLedColor.red);
      expect(s.shouldVibrate, isTrue);

      // Tilted RIGHT (+3.5°), long axis 3.5° -> left LED red, right off + vibrate (left off->red)
      v = zenithVec(3.5, 3.5);
      s = ctrl.updateGravity(v.$1, v.$2, v.$3);
      expect(s.leftLed, CameraLevelLedColor.red);
      expect(s.rightLed, CameraLevelLedColor.off);
      expect(s.shouldVibrate, isTrue);

      // Short axis within 2° (0.5°), long axis still 3.5° -> both red + vibrate (right off->red)
      v = zenithVec(0.5, 3.5);
      s = ctrl.updateGravity(v.$1, v.$2, v.$3);
      expect(s.leftLed, CameraLevelLedColor.red);
      expect(s.rightLed, CameraLevelLedColor.red);
      expect(s.shouldVibrate, isTrue);

      // Long axis enters 2° (1.0°), short axis still within 2° (0.5°) -> both green + vibrate (red->green)
      v = zenithVec(0.5, 1.0);
      s = ctrl.updateGravity(v.$1, v.$2, v.$3);
      expect(s.leftLed, CameraLevelLedColor.green);
      expect(s.rightLed, CameraLevelLedColor.green);
      expect(s.shouldVibrate, isTrue);
    });
  });

  group('CameraLevelController - Record Angle & Front/Rear Symmetry', () {
    test('records angle, relocates LEDs, shows red on height match and green on full match, clears cleanly', () {
      final ctrl = CameraLevelController();
      ctrl.updateContext(isFrontCamera: false, previewAspect: 3.0 / 4.0);

      // Hold phone at pitch +20°, roll +10° and record
      var g = gravityFromPitchRoll(20.0, 10.0);
      ctrl.updateGravity(g.$1, g.$2, g.$3);
      var s = ctrl.recordCurrentAngle();
      expect(s.hasRecordedAngle, isTrue);
      expect(s.leftLedNormY, isNot(closeTo(0.5, 1e-3)));
      expect(s.rightLedNormY, isNot(closeTo(0.5, 1e-3)));
      expect(s.leftLedNormY, isNot(closeTo(s.rightLedNormY, 1e-3)));

      // Move far away first
      g = gravityFromPitchRoll(-10.0, -20.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.leftLed, CameraLevelLedColor.off);
      expect(s.rightLed, CameraLevelLedColor.off);
      expect(s.horizonLineGreen, isFalse);

      // Match recorded pitch (20°), wrong roll (0°) -> both LEDs RED + vibrate
      g = gravityFromPitchRoll(20.0, 0.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.leftLed, CameraLevelLedColor.red);
      expect(s.rightLed, CameraLevelLedColor.red);
      expect(s.horizonLineGreen, isFalse);
      expect(s.shouldVibrate, isTrue);

      // Match both recorded pitch (20°) and roll (10°) -> both LEDs GREEN + line GREEN + vibrate (red->green)
      g = gravityFromPitchRoll(20.0, 10.0);
      s = ctrl.updateGravity(g.$1, g.$2, g.$3);
      expect(s.leftLed, CameraLevelLedColor.green);
      expect(s.rightLed, CameraLevelLedColor.green);
      expect(s.horizonLineGreen, isTrue);
      expect(s.shouldVibrate, isTrue);

      // Switch to front camera -> left/right LED groove heights mirror symmetrically
      final prevLeftY = s.leftLedNormY;
      final prevRightY = s.rightLedNormY;
      final frontSnap = ctrl.updateContext(isFrontCamera: true, previewAspect: 3.0 / 4.0);
      expect(frontSnap.leftLedNormY, closeTo(prevRightY, 1e-5));
      expect(frontSnap.rightLedNormY, closeTo(prevLeftY, 1e-5));

      // Clear recorded angle -> LEDs reset to 0.5
      final cleared = ctrl.clearRecordedAngle();
      expect(cleared.hasRecordedAngle, isFalse);
      expect(cleared.leftLedNormY, closeTo(0.5, 1e-6));
      expect(cleared.rightLedNormY, closeTo(0.5, 1e-6));
    });
  });

  group('CameraPage Widget Integration - Level, Record Angle & Draggable AF Ring', () {
    testWidgets('renders horizon level, edge LEDs, and record-angle single/double tap', (tester) async {
      await tester.pumpWidget(
        MaterialApp(
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Horizon overlay, edge LEDs (initially off), and both record-angle corner buttons exist
      expect(find.byKey(const ValueKey<String>('camera_horizon_level_overlay')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_level_led_left_off')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_level_led_right_off')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_record_angle_btn_left')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_record_angle_btn_right')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_record_angle_led_off_left')), findsOneWidget);

      // Feed level upright gravity -> both edge LEDs light green
      CameraBridge.instance.onGravityChanged?.call(0.0, 9.81, 0.0);
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_level_led_left_green')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_level_led_right_green')), findsOneWidget);

      // Single tap left Record Angle button -> green LED turns ON
      await tester.tap(find.byKey(const ValueKey<String>('camera_record_angle_btn_left')));
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_record_angle_led_on_left')), findsOneWidget);

      // Second tap within 320ms (double tap) -> clears recorded angle, LED turns OFF
      await tester.pump(const Duration(milliseconds: 120));
      await tester.tap(find.byKey(const ValueKey<String>('camera_record_angle_btn_left')));
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_record_angle_led_off_left')), findsOneWidget);
    });

    testWidgets('long-press lock prioritizes AE drag on overlap, then allows dragging AF ring', (tester) async {
      await tester.pumpWidget(
        MaterialApp(
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();

      final gestureFinder = find.byKey(const ValueKey<String>('camera_preview_gesture_layer'));
      expect(gestureFinder, findsOneWidget);
      final rect = tester.getRect(gestureFinder);
      final startCenter = rect.center;

      // Long-press at preview center to enter permanent lock (merged AF+AE)
      await tester.longPressAt(startCenter);
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);

      // Drag from overlapping center -> prioritizes AE ring, splitting AE away from AF
      await tester.dragFrom(startCenter, const Offset(80, 0));
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);

      // Now drag from the original AF position (startCenter) to move the AF ring
      await tester.dragFrom(startCenter, const Offset(-60, -40));
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);
    });
  });

  group('Round 198 lens-switch single black gate', () {
    test('stale telemetry during opening never lifts black gate', () {
      // Old lens is on generation 3; user taps new lens -> opening=true, ready=-1.
      expect(
        CameraPage.shouldShowPreviewBlackGate(
          enableNativeCamera: true,
          opening: true,
          readyGeneration: -1,
          sessionGeneration: 3,
        ),
        isTrue,
      );
      // In-flight exposure telemetry from old lens must be ignored while opening.
      expect(
        CameraPage.shouldAllowTelemetryFallback(
          opening: true,
          readyGeneration: -1,
          sessionGeneration: 3,
        ),
        isFalse,
      );
      // Even if readyGeneration happened to equal old sessionGeneration, opening keeps veil on.
      expect(
        CameraPage.shouldShowPreviewBlackGate(
          enableNativeCamera: true,
          opening: true,
          readyGeneration: 3,
          sessionGeneration: 3,
        ),
        isTrue,
      );
      // Native returns new lens generation 4, opening becomes false, first frame not yet arrived.
      expect(
        CameraPage.shouldShowPreviewBlackGate(
          enableNativeCamera: true,
          opening: false,
          readyGeneration: -1,
          sessionGeneration: 4,
        ),
        isTrue,
      );
      expect(
        CameraPage.shouldAllowTelemetryFallback(
          opening: false,
          readyGeneration: -1,
          sessionGeneration: 4,
        ),
        isTrue,
      );
      // New lens first frame arrives (readyGeneration == 4) -> black gate lifts cleanly once.
      expect(
        CameraPage.shouldShowPreviewBlackGate(
          enableNativeCamera: true,
          opening: false,
          readyGeneration: 4,
          sessionGeneration: 4,
        ),
        isFalse,
      );
    });
  });
}

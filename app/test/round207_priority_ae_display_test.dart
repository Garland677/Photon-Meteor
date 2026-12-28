import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/widgets/tactile_ruler_slider.dart';

void main() {
  group('Round 207: Drag-to-lock Shutter/ISO/EV, continuous Tv/Av telemetry & display sync', () {
    test('computePriorityAeStep enforces deadband, highlight guard, segmented gain & reversal damping', () {
      // 1. Within +/-0.12 EV deadband -> zero step
      final deadband = CameraPage.computePriorityAeStep(
        targetLinY: 0.18,
        measuredLinY: 0.172,
        clippedFrac: 0.0,
        isSpotMode: false,
        lastDir: 0,
        msSinceLastDir: 5000,
      );
      expect(deadband.stepEv, 0.0);

      // 2. Highlight clip guard freezes brightening in global mode, but allows in spot mode
      final guardGlobal = CameraPage.computePriorityAeStep(
        targetLinY: 0.18,
        measuredLinY: 0.09,
        clippedFrac: 0.08,
        isSpotMode: false,
        lastDir: 0,
        msSinceLastDir: 5000,
      );
      expect(guardGlobal.stepEv, 0.0);

      final spotBrighten = CameraPage.computePriorityAeStep(
        targetLinY: 0.18,
        measuredLinY: 0.09,
        clippedFrac: 0.08,
        isSpotMode: true,
        lastDir: 0,
        msSinceLastDir: 5000,
      );
      expect(spotBrighten.stepEv, greaterThan(0.5));

      // 3. Large error (>1.2 EV) uses 0.80x fast convergence capped at +/-2.0 EV
      final fast = CameraPage.computePriorityAeStep(
        targetLinY: 0.18,
        measuredLinY: 0.03,
        clippedFrac: 0.0,
        isSpotMode: false,
        lastDir: 0,
        msSinceLastDir: 5000,
      );
      expect(fast.stepEv, closeTo(2.0, 0.05));
      expect(fast.nextDir, 1);
      expect(fast.enterHold, isFalse);

      // 4. Direction reversal within 2000ms halves step and enters hold window (anti-hunting)
      final rev = CameraPage.computePriorityAeStep(
        targetLinY: 0.18,
        measuredLinY: 0.36, // errEv = -1.0 -> -0.68 -> halved to -0.34
        clippedFrac: 0.0,
        isSpotMode: false,
        lastDir: 1,
        msSinceLastDir: 600,
      );
      expect(rev.stepEv, closeTo(-0.34, 0.02));
      expect(rev.nextDir, -1);
      expect(rev.enterHold, isTrue);
    });

    test('CameraSessionInfo parses hwMaxAnalogIso with safe null fallback', () {
      final info = CameraSessionInfo.fromMap(const {
        'textureId': 1,
        'activeLensId': '0',
        'supportsRaw': true,
        'minEvSteps': -12,
        'maxEvSteps': 12,
        'evStep': 0.333333,
        'minExposureNs': 100000,
        'maxExposureNs': 1000000000,
        'minIso': 50,
        'maxTotalIso': 12800,
        'hwMaxAnalogIso': 3200,
        'lenses': <dynamic>[],
      });
      expect(info.maxTotalIso, 12800);
      expect(info.hwMaxAnalogIso, 3200);

      final legacy = CameraSessionInfo.fromMap(const {
        'textureId': 1,
        'activeLensId': '0',
        'supportsRaw': true,
        'minEvSteps': -12,
        'maxEvSteps': 12,
        'evStep': 0.333333,
        'minExposureNs': 100000,
        'maxExposureNs': 1000000000,
        'lenses': <dynamic>[],
      });
      expect(legacy.hwMaxAnalogIso, isNull);
    });

    testWidgets(
      'Opening Shutter/ISO stays AUTO, dragging locks independently (Tv, Av, M + EV), double-tap unlocks, and telemetry updates free param only',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(412, 915);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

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

        // Seed Auto telemetry: 1/100s (10_000_000 ns), ISO 200
        CameraBridge.instance.onExposureMeterTelemetry?.call(10000000, 200, 'ok', 0.0);
        await tester.pumpAndSettle();
        expect(find.text('1/100'), findsOneWidget);
        expect(find.text('ISO 200'), findsOneWidget);

        // 1. Open ISO panel -> stays AUTO (red dot still ON)
        await tester.tap(find.byKey(const ValueKey<String>('camera_param_iso')));
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_on')), findsOneWidget);

        // Drag ISO slider to lock ISO (Av mode)
        final isoFinder = find.byKey(const ValueKey<String>('camera_inline_iso_slider'));
        final isoRect = tester.getRect(isoFinder);
        await tester.dragFrom(
          Offset(isoRect.center.dx, isoRect.top + 14),
          const Offset(45, 0),
        );
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);

        // Wait past 250ms drag debounce, then feed continuous Av telemetry (e.g. scene darkened -> 1/50s)
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 280)));
        CameraBridge.instance.onExposureMeterTelemetry?.call(20000000, 999, 'ok', 0.0);
        await tester.pumpAndSettle();
        // Free shutter updates to 1/50, while locked ISO is NOT overwritten to 999!
        expect(find.text('1/50'), findsOneWidget);
        expect(find.text('ISO 999'), findsNothing);

        // 2. Open EV panel while ISO is locked -> ISO stays locked!
        await tester.tap(find.byKey(const ValueKey<String>('camera_param_ev')));
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);

        // 3. Open Shutter panel and drag -> BOTH Shutter & ISO locked (Mode M)!
        await tester.tap(find.byKey(const ValueKey<String>('camera_param_shutter')));
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);

        final sFinder = find.byKey(const ValueKey<String>('camera_inline_shutter_slider'));
        final sRect = tester.getRect(sFinder);
        await tester.dragFrom(
          Offset(sRect.center.dx, sRect.top + 14),
          const Offset(-40, 0),
        );
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_off')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);

        // In Mode M, live meter deviation shows on EV pill without overwriting locked shutter/ISO
        CameraBridge.instance.onExposureMeterTelemetry?.call(50000000, 1600, 'over_clamped', 1.4);
        await tester.pumpAndSettle();
        expect(find.text('EV +1.4'), findsOneWidget);
        expect(find.text('ISO 1600'), findsNothing);

        // 4. Double-tap Shutter slider -> unlocks Shutter back to AUTO while ISO remains locked!
        final sVal = tester.widget<TactileRulerSlider>(sFinder).value;
        final thumbX = sRect.left + 10.0 + ((sVal + 8.0) / 16.0) * (sRect.width - 20.0);
        final thumbPos = Offset(thumbX, sRect.top + 14);
        await tester.tapAt(thumbPos);
        await tester.pump(const Duration(milliseconds: 60));
        await tester.tapAt(thumbPos);
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);
      },
    );
  });
}

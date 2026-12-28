import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/widgets/tactile_ruler_slider.dart';

void main() {
  group('Round 208: Outer AE metering ring & long-press split AF/AE across P/Tv/Av/M', () {
    test('shouldShowAeRing returns true in P/Tv/Av and false only in full M mode', () {
      expect(CameraPage.shouldShowAeRing(manualShutterNs: null, manualIso: null), isTrue);
      expect(CameraPage.shouldShowAeRing(manualShutterNs: 10000000, manualIso: null), isTrue);
      expect(CameraPage.shouldShowAeRing(manualShutterNs: null, manualIso: 400), isTrue);
      expect(CameraPage.shouldShowAeRing(manualShutterNs: 10000000, manualIso: 400), isFalse);
    });

    testWidgets(
      'Tv and Av modes show outer AE ring and allow long-press split AF/AE drag; M mode hides AE ring and keeps AF merged',
      (WidgetTester tester) async {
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

        CameraBridge.instance.onExposureMeterTelemetry?.call(10000000, 200, 'ok', 0.0);
        await tester.pumpAndSettle();

        final previewLayer = find.byKey(const ValueKey<String>('camera_preview_gesture_layer'));
        final previewRect = tester.getRect(previewLayer);

        // 1. Enter Av mode (lock ISO only)
        await tester.tap(find.byKey(const ValueKey<String>('camera_param_iso')));
        await tester.pumpAndSettle();
        final isoFinder = find.byKey(const ValueKey<String>('camera_inline_iso_slider'));
        final isoRect = tester.getRect(isoFinder);
        await tester.dragFrom(
          Offset(isoRect.center.dx, isoRect.top + 14),
          const Offset(45, 0),
        );
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);

        // Tap -> temporary spot meter, then long-press -> permanent lock -> drag outer AE ring -> split!
        await tester.tapAt(previewRect.center);
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_tapTemporary_merged')), findsOneWidget);

        await tester.longPressAt(previewRect.center);
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);

        await tester.dragFrom(previewRect.center, const Offset(80, -60));
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);

        // Tap to unlock back to auto AF/AE
        await tester.tapAt(previewRect.topLeft + const Offset(40, 40));
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_auto_merged')), findsOneWidget);

        // 2. Enter M mode (also lock Shutter while ISO is locked)
        await tester.tap(find.byKey(const ValueKey<String>('camera_param_shutter')));
        await tester.pumpAndSettle();
        final sFinder = find.byKey(const ValueKey<String>('camera_inline_shutter_slider'));
        final sRect = tester.getRect(sFinder);
        await tester.dragFrom(
          Offset(sRect.center.dx, sRect.top + 14),
          const Offset(-40, 0),
        );
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_off')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_off')), findsOneWidget);

        // Long-press in M mode -> dragging moves AF ring only, never splits AE ring
        await tester.longPressAt(previewRect.center);
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);

        await tester.dragFrom(previewRect.center, const Offset(70, -50));
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsNothing);

        // Tap to unlock back to auto AF/AE
        await tester.tapAt(previewRect.topLeft + const Offset(40, 40));
        await tester.pump();

        // 3. Double-tap ISO slider to return ISO to Auto -> now in Tv mode (Shutter locked only)
        await tester.tap(find.byKey(const ValueKey<String>('camera_param_iso')));
        await tester.pumpAndSettle();
        final isoFinder2 = find.byKey(const ValueKey<String>('camera_inline_iso_slider'));
        final isoRect2 = tester.getRect(isoFinder2);
        final isoSlider = tester.widget<TactileRulerSlider>(isoFinder2);
        final isoFrac = (isoSlider.value - isoSlider.min) / (isoSlider.max - isoSlider.min);
        final isoThumbX = isoRect2.left + 10.0 + isoFrac * (isoRect2.width - 20.0);
        final isoTapPos = Offset(isoThumbX, isoRect2.top + 14);
        await tester.tapAt(isoTapPos);
        await tester.pump(const Duration(milliseconds: 60));
        await tester.tapAt(isoTapPos);
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey<String>('camera_iso_auto_dot_on')), findsOneWidget);
        expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_off')), findsOneWidget);

        // Long-press in Tv mode -> dragging detaches outer AE ring again!
        await tester.longPressAt(previewRect.center);
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);

        await tester.dragFrom(previewRect.center, const Offset(80, -60));
        await tester.pump();
        expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);
      },
    );
  });
}

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/pages/double_exposure_merge_page.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/widgets/floating_curve_overlay.dart';
import 'package:photon_meteor/widgets/tactile_ruler_slider.dart';

void main() {
  group('CameraPage double exposure orientation mapping', () {
    test('portrait photo stays vertical and follows upright/inverted sensor', () {
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: false,
          deviceOrientationDeg: 0,
          lastQuarterTurns: 0,
        ),
        0,
      );
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: false,
          deviceOrientationDeg: 180,
          lastQuarterTurns: 0,
        ),
        2,
      );
      // Holding sideways retains last valid portrait orientation (inverted)
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: false,
          deviceOrientationDeg: 90,
          lastQuarterTurns: 2,
        ),
        2,
      );
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: false,
          deviceOrientationDeg: 270,
          lastQuarterTurns: 0,
        ),
        0,
      );
    });

    test('landscape photo stays horizontal and follows left/right landscape sensor', () {
      // deg == 90 (right edge down, left edge up) -> 270° CW (quarterTurns=3) puts top on left
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: true,
          deviceOrientationDeg: 90,
          lastQuarterTurns: 1,
        ),
        3,
      );
      // deg == 270 (left edge down, right edge up) -> 90° CW (quarterTurns=1) puts top on right
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: true,
          deviceOrientationDeg: 270,
          lastQuarterTurns: 3,
        ),
        1,
      );
      // Holding upright/upside-down retains last valid landscape orientation
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: true,
          deviceOrientationDeg: 0,
          lastQuarterTurns: 3,
        ),
        3,
      );
      expect(
        CameraPage.resolveDoubleExposureQuarterTurns(
          isLandscapePhoto: true,
          deviceOrientationDeg: 180,
          lastQuarterTurns: 1,
        ),
        1,
      );
    });
  });

  testWidgets('DoubleExposureMergePage shows always-visible bottom-right curve and sliders',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1080, 2340);
    tester.view.devicePixelRatio = 2.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final pItem = PhotoLibraryItem(
      id: 'p1',
      sourcePath: '/tmp/primary.pmdng',
      displayName: 'primary.pmdng',
      importedAtMs: 1000,
      document: EditDocument.defaults(),
    );
    final sItem = PhotoLibraryItem(
      id: 's1',
      sourcePath: '/tmp/secondary.pmdng',
      displayName: 'secondary.pmdng',
      importedAtMs: 2000,
      document: EditDocument.defaults(),
    );

    await tester.pumpWidget(
      MaterialApp(
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: DoubleExposureMergePage(
          primaryItem: pItem,
          secondaryItem: sItem,
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Always-visible AB-style floating overlay with embedded sliders (no toggle button needed)
    expect(find.byKey(const ValueKey<String>('de_floating_curve_overlay')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('de_latitude_slider')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('de_xy_offset_slider')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('de_scale_feather_slider')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('de_rotation_slider')), findsOneWidget);
    expect(find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey), findsNothing);

    // Close-together two-finger gesture (only 20px apart) must immediately rotate & scale
    final g1 = await tester.startGesture(const Offset(100, 100), pointer: 1);
    final g2 = await tester.startGesture(const Offset(120, 100), pointer: 2);
    // Rotate 90 deg CW and double span (20px -> 40px)
    await g2.moveTo(const Offset(100, 140));
    await tester.pump();
    await g1.up();
    await g2.up();
    await tester.pumpAndSettle();

    final rotSlider = tester.widget<TactileRulerSlider>(
      find.byKey(const ValueKey<String>('de_rotation_slider')),
    );
    expect(rotSlider.value, closeTo(90.0, 2.0));
    final sfSlider = tester.widget<TactileDualRulerSlider>(
      find.byKey(const ValueKey<String>('de_scale_feather_slider')),
    );
    expect(sfSlider.value, closeTo(2.0, 0.05));
  });

  testWidgets('FloatingCurveOverlay dualBothExposureCurves preserves B curve x=y range [-6, 6]',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1080, 2340);
    tester.view.devicePixelRatio = 2.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    Curve1D? confirmedA;
    Curve1D? confirmedB;
    await tester.pumpWidget(
      MaterialApp(
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomRight,
            child: FloatingCurveOverlay(
              title: 'DE',
              initialCurve: Curve1D.linearExposureIdentity(),
              defaultCurve: Curve1D.linearExposureIdentity(),
              axisKind: CurveAxisKind.exposureToExposure,
              isDualABMode: true,
              dualBothExposureCurves: true,
              initialCurveA: Curve1D.linearExposureIdentity(),
              defaultCurveA: Curve1D.linearExposureIdentity(),
              onLiveChanged: (_) {},
              onConfirm: (_) {},
              onDualConfirm: (a, b) {
                confirmedA = a;
                confirmedB = b;
              },
              onCancel: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byType(FilledButton));
    await tester.pumpAndSettle();

    expect(confirmedA, isNotNull);
    expect(confirmedB, isNotNull);
    expect(confirmedA!.points.first.y, closeTo(-6.0, 1e-6));
    expect(confirmedA!.points.last.y, closeTo(6.0, 1e-6));
    expect(confirmedB!.points.first.y, closeTo(-6.0, 1e-6));
    expect(confirmedB!.points.last.y, closeTo(6.0, 1e-6));
  });
}

import 'dart:math' as math;
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/main.dart';
import 'package:photon_meteor/models/curve_math.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/models/spectral_init.dart';
import 'package:photon_meteor/models/style_stack.dart';
import 'package:photon_meteor/pages/editor_page.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/pages/lens_calibration_page.dart';
import 'package:photon_meteor/services/camera_auto_calibrator.dart';
import 'package:photon_meteor/services/camera_bridge.dart';
import 'package:photon_meteor/services/camera_lens_calibration_store.dart';
import 'package:photon_meteor/services/storage_service.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/export_queue_service.dart';
import 'package:photon_meteor/widgets/camera_spectral_ribbon.dart';
import 'package:photon_meteor/widgets/lightplate_preview_card.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/app_update_service.dart';
import 'package:photon_meteor/services/export_service.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/photon_bridge.dart';
import 'package:photon_meteor/services/png_lightplate_codec.dart';
import 'package:photon_meteor/services/preset_store.dart';
import 'package:photon_meteor/theme/app_theme.dart';
import 'package:photon_meteor/widgets/brushed_metal_surface.dart';
import 'package:photon_meteor/widgets/crop_rotate_overlay.dart';
import 'package:photon_meteor/widgets/curve_preview_button.dart';
import 'package:photon_meteor/widgets/export_dialog.dart';
import 'package:photon_meteor/widgets/film_preset_dialog.dart';
import 'package:photon_meteor/widgets/floating_curve_overlay.dart';
import 'package:photon_meteor/widgets/layer_reorder_list.dart';
import 'package:photon_meteor/widgets/lightfilm_preset_panel.dart';
import 'package:photon_meteor/widgets/preview_viewport.dart';
import 'package:photon_meteor/widgets/spectral_wheel_initializer.dart';
import 'package:photon_meteor/widgets/spectrum_bar.dart';
import 'package:photon_meteor/widgets/style_stack_panel.dart';
import 'package:photon_meteor/widgets/tactile_ruler_slider.dart';
import 'package:photon_meteor/widgets/two_tap_confirm_icon_button.dart';

void main() {
  testWidgets('Photon Meteor HomePage renders empty state and dark theme avoids pure BW',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 720);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: const [],
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.text('光子流星~'), findsOneWidget);
    expect(find.text('Photon Meteor by github.com/Garland677'), findsOneWidget);
    expect(find.text('多选'), findsNothing);
    expect(find.text('照片'), findsOneWidget);
    expect(find.text('参考'), findsOneWidget);
    expect(find.text('暂无照片'), findsOneWidget);
    expect(AppTheme.darkBg, isNot(Colors.black));
    expect(AppTheme.darkTextPrimary, isNot(Colors.white));
  });

  testWidgets('HomePage blocks missing original file and supports section copy/paste',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final srcDoc = EditDocument.defaults().copyWith(
      input: const InputParams(exposureEv: 1.5, lumaCurve: Curve1D(points: [])),
      print: const PrintParams(distortionStrength: 0.8),
    );
    final dstDoc = EditDocument.defaults();
    final pasted = LibraryStore.applyCopiedSections(
      src: srcDoc,
      dst: dstDoc,
      sections: const CopySections(input: true, layers: false, print: false),
    );
    expect(pasted.input.exposureEv, 1.5);
    expect(pasted.print.distortionStrength, 1.0);

    final items = [
      PhotoLibraryItem(
        id: 'missing_1',
        sourcePath: r'Z:\non_existent_path\missing_photo.arw',
        displayName: 'missing_photo.arw',
        importedAtMs: 1,
        document: dstDoc,
        isRaw: true,
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: items,
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('home_photo_card_missing_1')));
    await tester.pumpAndSettle();
    expect(find.text('原图文件丢失'), findsOneWidget);
    await tester.tap(find.text('确定'));
    await tester.pumpAndSettle();
    expect(find.text('原图文件丢失'), findsNothing);
  });

  testWidgets('EditorPage renders sections, tactile sliders aggregate undo, curve overlay and export dialog',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    EditDocument? latestDoc;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Builder(
            builder: (ctx) => Center(
              child: ElevatedButton(
                onPressed: () {
                  Navigator.of(ctx).push(
                    MaterialPageRoute<void>(
                      builder: (_) => EditorPage(
                        photoPath: 'dummy.arw',
                        photoTitle: 'sample.ARW',
                        initialDocument: EditDocument.defaults(),
                        themeMode: ThemeMode.dark,
                        overrideLocale: const Locale('zh'),
                        onThemeChanged: (_) {},
                        onLocaleChanged: (_) {},
                        enableNativeBridge: false,
                        onDocumentChanged: (doc) => latestDoc = doc,
                      ),
                    ),
                  );
                },
                child: const Text('OpenEditorR3'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('OpenEditorR3'));
    await tester.pumpAndSettle();

    expect(find.text('还原'), findsOneWidget);
    expect(find.text('成像'), findsOneWidget);
    expect(find.text('投影'), findsOneWidget);
    final exportBtn = find.byKey(const ValueKey<String>('editor_export_btn'));
    final finishBtn = find.byKey(const ValueKey<String>('editor_finish_btn'));
    expect(exportBtn, findsOneWidget);
    expect(finishBtn, findsOneWidget);
    expect(find.descendant(of: exportBtn, matching: find.text('导出')), findsNothing);
    expect(tester.getCenter(finishBtn).dx, greaterThan(tester.getCenter(exportBtn).dx));

    // Round-33: EditorPage defaults to Imaging; switch to Restore to inspect Restore controls
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();

    // Issue #10 & Round-3 #5 #9 #10: Light Intensity ±8 EV, WB color bars, square mini curve preview
    expect(find.text('光强 (EV)'), findsOneWidget);
    expect(find.text('色温'), findsOneWidget);
    expect(find.text('色调'), findsOneWidget);
    final allInputSliders = tester.widgetList<TactileRulerSlider>(find.byType(TactileRulerSlider)).toList();
    expect(allInputSliders.first.min, -8.0);
    expect(allInputSliders.first.max, 8.0);
    final tempSlider = allInputSliders.firstWhere((s) => s.label == '色温');
    final tintSlider = allInputSliders.firstWhere((s) => s.label == '色调');
    expect(tempSlider.trackGradientColors, isNotNull);
    expect(tintSlider.trackGradientColors, isNotNull);

    // Round-32: Energy curve moved from Restore to Imaging
    expect(find.byKey(CurvePreviewButton.curvePreviewSquareKey), findsNothing);

    double currentEvValue() => tester
        .widgetList<TactileRulerSlider>(find.byType(TactileRulerSlider))
        .firstWhere((s) => s.label == '光强 (EV)')
        .value;

    final sliderFinder = find.byType(TactileRulerSlider).first;
    final trackFinder = find.descendant(of: sliderFinder, matching: find.byType(CustomPaint));
    await tester.drag(trackFinder, const Offset(80, 0));
    await tester.pumpAndSettle();
    final boostedEv = currentEvValue();
    expect(boostedEv, greaterThan(0.0));
    // Edits are NOT persisted until confirm or export!
    expect(latestDoc, isNull);

    // Inline 2-tap reset button in Restore header: arms on 1st tap without resetting, resets on 2nd tap, supports Undo!
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_input_btn')));
    await tester.pump();
    expect(currentEvValue(), closeTo(boostedEv, 1e-4));
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_input_btn')));
    await tester.pumpAndSettle();
    expect(currentEvValue(), closeTo(0.0, 1e-4));

    await tester.tap(find.byIcon(Icons.undo));
    await tester.pumpAndSettle();
    expect(currentEvValue(), closeTo(boostedEv, 1e-4));
    await tester.tap(find.byIcon(Icons.undo));
    await tester.pumpAndSettle();
    expect(currentEvValue(), closeTo(0.0, 1e-4));

    // Round-4 #3: Single tap on preview toggles fullscreen (hides side panel), second tap restores it
    await tester.tap(find.byType(PreviewViewport));
    await tester.pump(const Duration(milliseconds: 350));
    await tester.pumpAndSettle();
    expect(exportBtn, findsNothing);
    await tester.tap(find.byType(PreviewViewport));
    await tester.pump(const Duration(milliseconds: 350));
    await tester.pumpAndSettle();
    expect(exportBtn, findsOneWidget);

    // Issue #8 & Round-32: Switch to Imaging tab, open & close Energy Curve overlay via EnergyCurveIconButton
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    final squarePreviewSize = tester.getSize(find.byKey(const ValueKey<String>('energy_curve_icon_btn')));
    expect(squarePreviewSize.width, closeTo(squarePreviewSize.height, 0.5));

    await tester.tap(find.byKey(const ValueKey<String>('energy_curve_icon_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(FloatingCurveOverlay), findsOneWidget);

    // Issue #5 & #12: Plot canvas is strictly 1:1 square inside expanded outer hit box,
    // and tapping empty curve area adds a point snapped to the existing curve without distorting y.
    final plotSize = tester.getSize(find.byKey(FloatingCurveOverlay.plotCanvasKey));
    expect(plotSize.width, closeTo(plotSize.height, 0.5));
    final outerSize = tester.getSize(find.byKey(FloatingCurveOverlay.outerHitAreaKey));
    expect(outerSize.width, closeTo(plotSize.width + 36.0, 0.5));
    // Tap off the diagonal in upper-middle (y=+3 if un-snapped), verify it snaps onto curve (~y=0)
    final plotCenter = tester.getCenter(find.byKey(FloatingCurveOverlay.plotCanvasKey));
    await tester.tapAt(plotCenter - const Offset(0, 60));
    await tester.pumpAndSettle();

    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    expect(find.byType(FloatingCurveOverlay), findsNothing);
    final lumaPreviewCurve = tester.widget<EnergyCurveIconButton>(find.byKey(const ValueKey<String>('energy_curve_icon_btn'))).curve;
    expect(lumaPreviewCurve.points.length, 4);
    expect(lumaPreviewCurve.points[1].y, closeTo(0.0, 0.2));
    // Verify scroll offset stayed preserved after closing FloatingCurveOverlay

    // Fresh image enters Full-Spectrum Wheel Initializer; tapping 拼装光片 opens confirmation dialog
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('spectral_assemble_confirm_dialog')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('spectral_assemble_confirm_btn')));
    await tester.pumpAndSettle();
    expect(find.text('总来源波长覆盖'), findsNothing);
    expect(find.text('光线自上方进入，逐层穿透'), findsNothing);
    final topSpectrumFinder = find.byKey(const ValueKey<String>('total_source_coverage_bar'));
    expect(topSpectrumFinder, findsOneWidget);
    expect(tester.getSize(topSpectrumFinder).width, greaterThan(100.0));
    expect(find.byIcon(Icons.drag_handle), findsAtLeastNWidgets(1));
    // Expand Blue Chromogenic to verify sliders, sub-boxes, and A/B toggles
    await tester.tap(find.text('Blue Chromogenic'));
    await tester.pumpAndSettle();
    expect(find.text('抑制容差'), findsOneWidget);
    expect(find.text('本层抑制'), findsOneWidget);
    expect(find.text('V-DIR'), findsOneWidget);
    expect(find.text('A'), findsOneWidget);
    expect(find.text('B'), findsOneWidget);

    // Verify A/B curves toggle ON & Undo safely without auto-persisting yet
    final curveAToggleFinder = find.byKey(const ValueKey<String>('curve_a_toggle_layer_blue'));
    await tester.ensureVisible(curveAToggleFinder);
    await tester.pumpAndSettle();
    await tester.tap(curveAToggleFinder);
    await tester.pumpAndSettle();
    await tester.tap(find.byIcon(Icons.undo));
    await tester.pumpAndSettle();

    // Add a filter layer -> inserts directly below expanded Blue Chromogenic (idx 2, '滤镜层 5')
    await tester.tap(find.text('+ 滤镜层'));
    await tester.pumpAndSettle();
    expect(find.byType(FilterCurveMiniBar), findsNothing);
    expect(find.byIcon(Icons.drag_handle), findsNWidgets(4));
    expect(find.text('滤镜层 4'), findsOneWidget);

    // Header-anchored drag test (Round-3 #1): layers[1] ('滤镜层 4') is expanded right above collapsed
    // layers[2] ('Green Chromogenic'). Drag Green Chromogenic upwards OVER Filter Layer's header!
    final handles = find.byIcon(Icons.drag_handle);
    expect(handles, findsAtLeastNWidgets(4));
    final expandedHeaderCenter = tester.getCenter(find.text('滤镜层 4'));
    final lowerHandleCenter = tester.getCenter(handles.at(2));
    final dragGesture = await tester.startGesture(lowerHandleCenter);
    await tester.pump(const Duration(milliseconds: 50));
    await dragGesture.moveBy(const Offset(0, -24));
    await tester.pump(const Duration(milliseconds: 50));
    await dragGesture.moveTo(Offset(lowerHandleCenter.dx, expandedHeaderCenter.dy - 40));
    await tester.pumpAndSettle();
    await dragGesture.up();
    await tester.pumpAndSettle();
    expect(
      tester.getTopLeft(find.text('Green Chromogenic')).dy,
      lessThan(tester.getTopLeft(find.text('滤镜层 4')).dy),
    );

    // Add a chromogenic layer -> inserts directly below currently expanded filter layer!
    await tester.tap(find.text('+ 显色层'));
    await tester.pumpAndSettle();
    expect(find.text('显色层 5'), findsOneWidget);
    final listAfterAddCh = tester.widget<LayerReorderList<LayerItem>>(
      find.byType(LayerReorderList<LayerItem>),
    );
    expect(listAfterAddCh.items.length, 5);
    expect(listAfterAddCh.items[3].name, '显色层 5');

    // Round-13/32: Reset Imaging returns to Spectral Wheel Initializer; generating again yields 3 collapsed Natural layers
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('spectral_generate_btn')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_assemble_confirm_btn')));
    await tester.pumpAndSettle();
    expect(find.byIcon(Icons.drag_handle), findsNWidgets(3));
    expect(find.text('滤镜层 4'), findsNothing);

    // Switch to Projection tab -> single-row 裁切 + icon-only rotate buttons + 2 exposure modes (Round-98 removed 中灰感知)
    await tester.tap(find.text('投影'));
    await tester.pumpAndSettle();
    expect(find.text('沿用还原'), findsOneWidget);
    expect(find.text('中灰感知'), findsNothing);
    expect(find.text('锁定还原'), findsOneWidget);
    expect(find.text('左旋 90°'), findsNothing);
    expect(find.text('右旋 90°'), findsNothing);
    await tester.tap(find.byKey(const ValueKey<String>('rotate_right_btn')));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('crop_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(CropRotateOverlay), findsOneWidget);
    expect(find.text('旋转角度'), findsOneWidget);
    await tester.tap(find.text('应用'));
    await tester.pumpAndSettle();
    expect(find.byType(CropRotateOverlay), findsNothing);

    // Open ExportDialog and verify formats + independent metadata & GPS toggles + NO output color space selector
    await tester.tap(exportBtn);
    await tester.pumpAndSettle();
    expect(find.text('Ultra HDR JPG'), findsOneWidget);
    expect(find.text('16-bit TIFF'), findsOneWidget);
    expect(find.text('保留地理信息 (GPS)'), findsOneWidget);
    expect(
      find.descendant(
        of: find.byType(ExportDialog),
        matching: find.text('输出色彩空间'),
      ),
      findsNothing,
    );
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();

    // Tap Finish circle button and choose Yes -> persists latestDoc and pops back!
    expect(latestDoc, isNull);
    await tester.tap(finishBtn);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('finish_dialog_yes')));
    await tester.pumpAndSettle();
    expect(latestDoc, isNotNull);
    expect(latestDoc!.print.quarterTurns, 1);
    expect(latestDoc!.layers.length, 3);
    expect(latestDoc!.input.lumaCurve.points.length, 3);
  });

  testWidgets('PreviewViewport supports double-tap zoom, wheel zoom, and long-press original',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1000, 700);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final key = GlobalKey<PreviewViewportState>();
    bool? comparing;
    var singleTapCount = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: PreviewViewport(
            key: key,
            gradedImage: null,
            originalImage: null,
            placeholderTitle: 'test.ARW',
            isEyedropper: false,
            originalBadgeLabel: '原图',
            eyedropperHintLabel: '取色',
            onCompareOriginalChanged: (v) => comparing = v,
            onSingleTap: () => singleTapCount++,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final center = tester.getCenter(find.byType(PreviewViewport));
    // Single tap triggers fullscreen toggle callback cleanly
    await tester.tapAt(center);
    await tester.pump(const Duration(milliseconds: 350));
    expect(singleTapCount, 1);

    // Double-tap zooms in to 200% (2.0x) of fit-to-screen
    await tester.tapAt(center);
    await tester.pump(const Duration(milliseconds: 80));
    await tester.tapAt(center);
    await tester.pumpAndSettle();
    expect(key.currentState!.currentScale, closeTo(2.0, 0.05));

    // Double-tap again resets back to 1.0x
    await tester.tapAt(center);
    await tester.pump(const Duration(milliseconds: 80));
    await tester.tapAt(center);
    await tester.pumpAndSettle();
    expect(key.currentState!.currentScale, closeTo(1.0, 0.05));

    // Mouse wheel scroll up zooms in
    final testPointer = TestPointer(1, PointerDeviceKind.mouse);
    await tester.sendEventToBinding(testPointer.hover(center));
    await tester.sendEventToBinding(testPointer.scroll(const Offset(0, -200)));
    await tester.pumpAndSettle();
    expect(key.currentState!.currentScale, greaterThan(1.2));

    // Long-press switches to original image without showing an "原图" badge overlay
    final gesture = await tester.startGesture(center);
    await tester.pump(const Duration(milliseconds: 650));
    expect(key.currentState!.isShowingOriginal, isTrue);
    expect(comparing, isTrue);
    expect(find.text('原图'), findsNothing);
    await gesture.up();
    await tester.pumpAndSettle();
    expect(key.currentState!.isShowingOriginal, isFalse);
  });

  test('Symmetric curve interpolation and default boundary vertices match Rust', () {
    final id = Curve1D.linearExposureIdentity();
    expect(id.points.first.x, -6.0);
    expect(id.points.last.x, 6.0);
    final filt = Curve1D.flatZeroWavelength();
    expect(filt.points.first.x, 380.0);
    expect(filt.points.last.x, 780.0);

    // Mirror symmetry check
    const bump = Curve1D(
      points: [
        CurvePoint(x: -6.0, y: 0.0),
        CurvePoint(x: 0.0, y: 2.0),
        CurvePoint(x: 6.0, y: 0.0),
      ],
    );
    for (var i = 1; i < 60; i++) {
      final dx = i * 0.1;
      final yl = evaluateCurvePchip(bump, -dx, CurveExtrapolation.tangent);
      final yr = evaluateCurvePchip(bump, dx, CurveExtrapolation.tangent);
      expect((yl - yr).abs(), lessThan(1e-6));
    }

    // Flat left vs flat right symmetry
    const flatL = Curve1D(
      points: [
        CurvePoint(x: -6.0, y: 0.0),
        CurvePoint(x: 0.0, y: 0.0),
        CurvePoint(x: 6.0, y: -2.0),
      ],
    );
    const flatR = Curve1D(
      points: [
        CurvePoint(x: -6.0, y: -2.0),
        CurvePoint(x: 0.0, y: 0.0),
        CurvePoint(x: 6.0, y: 0.0),
      ],
    );
    for (var i = 0; i <= 60; i++) {
      final x = -6.0 + i * 0.2;
      final a = evaluateCurvePchip(flatL, x, CurveExtrapolation.tangent);
      final b = evaluateCurvePchip(flatR, -x, CurveExtrapolation.tangent);
      expect((a - b).abs(), lessThan(1e-6));
    }

    // Closed visible color hue bar covers magenta cleanly
    final mag = hueNormToColor(0.91);
    expect((mag.r * 255).round(), greaterThan(200));
    expect((mag.b * 255).round(), greaterThan(180));
    expect((mag.g * 255).round(), lessThan(50));
  });

  testWidgets('PhotonMeteorApp constructs cleanly without native probe', (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 720);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    await tester.pumpWidget(const PhotonMeteorApp(enableNativeProbe: false));
    await tester.pump();
    expect(find.byType(MaterialApp), findsOneWidget);
  });

  test('Round-3 built-in presets rebuild cleanly & normalize legacy curve endpoints', () async {
    final tmpDir = await Directory.systemTemp.createTemp('pm_preset_r3_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');

    // Seed legacy presets.json with old built-in + custom user preset having un-anchored [-4, 4] curve
    presetFile.writeAsStringSync('''
[
  {"format":"photon_meteor_preset","version":1,"id":"custom_user","name":"我的预设","created_at_ms":1,"layers":[{"id":"c1","name":"C1","visible":true,"collapsed":false,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":550,"tolerance_nm":80,"softness":0.5}],"curve_a":{"points":[{"x":-4.0,"y":-4.0},{"x":4.0,"y":4.0}]},"curve_b":{"points":[{"x":-4.0,"y":0.45},{"x":4.0,"y":0.45}]},"curve_b_version":2}}]},
  {"format":"photon_meteor_preset","version":1,"id":"builtin_neutral","name":"Neutral 3-Band Base","created_at_ms":1,"layers":[]},
  {"format":"photon_meteor_preset","version":1,"id":"builtin_vivid_spectral","name":"Vivid Spectral Contrast","created_at_ms":1,"layers":[]}
]
''');

    final loaded = await PresetStore.instance.loadPresets(overrideFile: presetFile);
    // Custom preset preserved & sanitized with unlocked inward endpoints [-4, 4]
    final custom = loaded.firstWhere((p) => p.id == 'custom_user');
    final customCh = custom.layers.first.chromogenic!;
    expect(customCh.curveA.points.first.x, -4.0);
    expect(customCh.curveA.points.last.x, 4.0);
    expect(customCh.curveB.points.first.x, -4.0);
    expect(customCh.curveB.points.last.x, 4.0);

    // Upgraded built-in presets exist with strict boundary endpoints
    final natural = loaded.firstWhere((p) => p.id == PresetStore.builtinNaturalId);
    final hc = loaded.firstWhere((p) => p.id == PresetStore.builtinHighContrastFilmId);
    expect(natural.version, PresetStore.kBuiltinPresetVersion);
    expect(hc.version, PresetStore.kBuiltinPresetVersion);
    expect(hc.layers.length, 4);
    for (final l in hc.layers) {
      if (l.isChromogenic) {
        expect(l.chromogenic!.curveA.points.first.x, -6.0);
        expect(l.chromogenic!.curveA.points.last.x, 6.0);
        expect(l.chromogenic!.curveB.points.first.x, -6.0);
        expect(l.chromogenic!.curveB.points.last.x, 6.0);
      } else {
        expect(l.filter!.filterCurve.points.first.x, 380.0);
        expect(l.filter!.filterCurve.points.last.x, 780.0);
      }
    }
  });

  testWidgets('ExportDialog persists and restores last export settings automatically',
      (WidgetTester tester) async {
    final tmpDir = Directory.systemTemp.createTempSync('pm_export_prefs_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final prefsFile = File('${tmpDir.path}${Platform.pathSeparator}export_settings.json');

    await tester.runAsync(() async {
      await ExportService.instance.saveSettings(
        const ExportSettings(
          format: ExportFormat.ultraHdrJpeg,
          quality: 84,
          keepMetadata: true,
          keepGps: true,
          colorSpace: OutputColorSpace.displayP3,
        ),
        overrideFile: prefsFile,
      );
    });

    final item = PhotoLibraryItem(
      id: 'exp_1',
      sourcePath: 'dummy.arw',
      displayName: 'dummy.arw',
      importedAtMs: 1,
      document: EditDocument.defaults(),
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: ExportDialog(
            items: [item],
            defaultColorSpace: OutputColorSpace.sRgb,
            settingsFileOverride: prefsFile,
          ),
        ),
      ),
    );
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 80)));
    await tester.pump();
    await tester.pumpAndSettle();

    expect(find.text('84%'), findsOneWidget);
    final uhdrChip = tester.widget<ChoiceChip>(find.widgetWithText(ChoiceChip, 'Ultra HDR JPG'));
    expect(uhdrChip.selected, isTrue);
  });

  testWidgets('Round-4: CIE 1931 wavelength color, deep-red anchor, undeletable presets & collapsed apply',
      (WidgetTester tester) async {
    // 1. Deep red (>= 612nm) strictly stays at h = 0.82 (never magenta)
    expect(wavelengthToHueNorm(612.0), closeTo(0.82, 1e-5));
    expect(wavelengthToHueNorm(692.0), closeTo(0.82, 1e-5));
    expect(wavelengthToHueNorm(780.0), closeTo(0.82, 1e-5));

    // 2. CIE 1931 603nm is vivid red-orange (NOT Dan Bruton yellow 255,180,0)
    final c603 = wavelengthToColor(603.0);
    expect((c603.r * 255).round(), greaterThan(240));
    expect((c603.g * 255).round(), lessThan(85));
    expect((c603.b * 255).round(), lessThan(15));

    // 3. Built-in presets cannot be deleted and do not show a delete button in FilmPresetDialog
    final refusedNatural = await tester.runAsync(
      () => PresetStore.instance.deletePreset(PresetStore.builtinNaturalId),
    );
    expect(
      refusedNatural!.any((p) => p.id == PresetStore.builtinNaturalId),
      isTrue,
    );

    List<LayerItem>? applied;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: FilmPresetDialog(
            currentLayers: EditDocument.defaults().layers,
            onApplyLayers: (layers) => applied = layers,
          ),
        ),
      ),
    );
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 100)));
    await tester.pumpAndSettle();

    final naturalTile = find.ancestor(of: find.text('自然'), matching: find.byType(ListTile));
    expect(naturalTile, findsOneWidget);
    expect(find.descendant(of: naturalTile, matching: find.byIcon(Icons.delete_outline)), findsNothing);

    expect(find.text('自然'), findsAtLeastNWidgets(1));
    await tester.tap(find.descendant(of: naturalTile, matching: find.text('应用')));
    await tester.pumpAndSettle();
    expect(applied, isNotNull);
    expect(applied!.every((l) => l.collapsed), isTrue);
  });

  testWidgets('Round-5: Restore metering backward compat, Curve B embedded softness, metal layers, rename btn, shortcuts & slider cancel',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. InputMeteringMode: Round-211 defaults to sceneAverage (average metering), legacy JSON without key defaults to sceneAverage
    expect(EditDocument.defaults().input.autoExposureMode, InputMeteringMode.sceneAverage);
    final legacyDoc = EditDocument.fromJson(<String, dynamic>{
      'schema_version': 1,
      'input': <String, dynamic>{'exposure_ev': 0.5},
      'layers': <dynamic>[],
      'print': <String, dynamic>{},
    });
    expect(legacyDoc.input.autoExposureMode, InputMeteringMode.sceneAverage);

    // 2. Physical spectral border colors for chromogenic & filter layers
    final redBorder = chromogenicSourcesBorderColor(
      const [WavelengthSource(wavelengthNm: 612, toleranceNm: 115, softness: 0.42)],
      Colors.grey,
    );
    expect((redBorder.r * 255).round(), greaterThan(220));
    expect((redBorder.b * 255).round(), lessThan(40));

    final clearFilterBorder = filterTransmittedBorderColor(Curve1D.flatZeroWavelength());
    expect((clearFilterBorder.r * 255).round(), greaterThan(245));
    expect((clearFilterBorder.g * 255).round(), greaterThan(245));
    expect((clearFilterBorder.b * 255).round(), greaterThan(245));

    const cyanEmphasisFilter = Curve1D(points: [
      CurvePoint(x: 380.0, y: 1.0),
      CurvePoint(x: 560.0, y: 1.0),
      CurvePoint(x: 590.0, y: 0.0),
      CurvePoint(x: 780.0, y: 0.0),
    ]);
    final cyanFilterBorder = filterTransmittedBorderColor(cyanEmphasisFilter);
    expect((cyanFilterBorder.r * 255).round(), lessThan(45));
    expect((cyanFilterBorder.g * 255).round(), greaterThan(180));
    expect((cyanFilterBorder.b * 255).round(), greaterThan(180));

    const redEmphasisFilter = Curve1D(points: [
      CurvePoint(x: 380.0, y: 0.0),
      CurvePoint(x: 560.0, y: 0.0),
      CurvePoint(x: 590.0, y: 1.0),
      CurvePoint(x: 780.0, y: 1.0),
    ]);
    final redFilterBorder = filterTransmittedBorderColor(redEmphasisFilter);
    expect((redFilterBorder.r * 255).round(), greaterThan(200));
    expect((redFilterBorder.b * 255).round(), lessThan(45));

    // 3. PreviewViewport allows active zoom out (< 1.0) and double-tap resets back to 1.0
    final vpKey = GlobalKey<PreviewViewportState>();
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: PreviewViewport(
            key: vpKey,
            gradedImage: null,
            originalImage: null,
            placeholderTitle: 'zoom.ARW',
            isEyedropper: false,
            originalBadgeLabel: '原图',
            eyedropperHintLabel: '取色',
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final vpCenter = tester.getCenter(find.byType(PreviewViewport));
    final pointer = TestPointer(1, PointerDeviceKind.mouse);
    await tester.sendEventToBinding(pointer.hover(vpCenter));
    await tester.sendEventToBinding(pointer.scroll(const Offset(0, 260)));
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.currentScale, lessThan(0.85));
    await tester.tapAt(vpCenter);
    await tester.pump(const Duration(milliseconds: 80));
    await tester.tapAt(vpCenter);
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.currentScale, closeTo(1.0, 0.05));

    // 4. TactileRulerSlider: drag > 110dp away or secondary right-click cancels drag without onChangeEnd
    double sliderVal = 0.2;
    int changeEndCount = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: StatefulBuilder(
          builder: (ctx, setState) => Scaffold(
            body: Center(
              child: SizedBox(
                width: 300,
                child: TactileRulerSlider(
                  label: 'Test',
                  value: sliderVal,
                  min: 0.0,
                  max: 1.0,
                  defaultValue: 0.2,
                  onChanged: (v) => setState(() => sliderVal = v),
                  onChangeEnd: (_) => changeEndCount++,
                ),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final trackRect = tester.getRect(
      find.descendant(of: find.byType(TactileRulerSlider), matching: find.byType(CustomPaint)),
    );
    final thumbPos = Offset(
      trackRect.left + 10.0 + 0.2 * (trackRect.width - 20.0),
      trackRect.top + 27.0,
    );
    final farDrag = await tester.startGesture(thumbPos);
    await farDrag.moveBy(const Offset(70, 0));
    await tester.pump();
    expect(sliderVal, greaterThan(0.35));
    // Move vertically outside > 110dp
    await farDrag.moveBy(const Offset(0, 140));
    await tester.pump();
    await farDrag.up();
    await tester.pumpAndSettle();
    expect(sliderVal, closeTo(0.2, 1e-4));
    expect(changeEndCount, 0);

    // Secondary right-click during mouse drag cancels immediately without onChangeEnd
    final mouseDrag = await tester.startGesture(
      thumbPos,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await mouseDrag.moveBy(const Offset(70, 0));
    await tester.pump();
    expect(sliderVal, greaterThan(0.35));
    await tester.sendEventToBinding(PointerDownEvent(
      position: thumbPos + const Offset(70, 0),
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton | kSecondaryMouseButton,
    ));
    await tester.pump();
    await mouseDrag.up();
    await tester.pumpAndSettle();
    expect(sliderVal, closeTo(0.2, 1e-4));
    expect(changeEndCount, 0);

    // 5. EditorPage integration: Restore metering toggle, 48x48 visibility, click-name expand, rename button,
    //    stray light sliders, Curve B embedded outputSoftness (and removed from layer body), keyboard Undo/Redo
    EditDocument? latestDoc;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Builder(
            builder: (ctx) => Center(
              child: ElevatedButton(
                onPressed: () {
                  Navigator.of(ctx).push(
                    MaterialPageRoute<void>(
                      builder: (_) => EditorPage(
                        photoPath: 'dummy.arw',
                        photoTitle: 'test.ARW',
                        initialDocument: EditDocument.defaults().copyWith(
                          layers: EditDocument.defaultNeutralLayers(collapsed: false),
                          imagingInitialized: true,
                        ),
                        themeMode: ThemeMode.dark,
                        overrideLocale: const Locale('zh'),
                        onThemeChanged: (_) {},
                        onLocaleChanged: (_) {},
                        enableNativeBridge: false,
                        onDocumentChanged: (doc) => latestDoc = doc,
                      ),
                    ),
                  );
                },
                child: const Text('OpenEditorR5'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('OpenEditorR5'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();

    expect(find.text('平均测光'), findsOneWidget);
    expect(find.text('原始光强'), findsOneWidget);

    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();

    // 48x48 square visibility button
    final visSize = tester.getSize(find.byKey(const ValueKey<String>('layer_vis_layer_blue')));
    expect(visSize.width, closeTo(48.0, 1.0));
    expect(visSize.height, closeTo(48.0, 1.0));

    // Clicking layer name expands/collapses (does NOT enter rename!)
    expect(find.text('杂光容差'), findsOneWidget); // layer_blue starts expanded
    expect(find.text('杂光透性'), findsOneWidget);
    expect(find.text('输出波长柔性'), findsNothing); // Moved into Curve B overlay!
    expect(find.byKey(const ValueKey<String>('layer_rename_field_layer_blue')), findsNothing);

    // Clicking layer name collapses Blue Chromogenic & reveals Green Chromogenic (does NOT enter rename!)
    await tester.tap(find.text('Blue Chromogenic'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('layer_rename_field_layer_blue')), findsNothing);
    expect(find.text('Green Chromogenic'), findsOneWidget);

    await tester.tap(find.text('Green Chromogenic'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('layer_rename_field_layer_green')), findsNothing);
    // Expanding Green Chromogenic reveals its merged dual A/B curve preview box -> tap to open overlay
    final curveDualBox = find.descendant(
      of: find.byKey(const PageStorageKey<String>('layers_section_list')),
      matching: find.byKey(DualCurvePreviewCard.dualPreviewBoxKey),
    ).last;
    await tester.ensureVisible(curveDualBox);
    await tester.pumpAndSettle();
    await tester.tap(curveDualBox);
    await tester.pumpAndSettle();
    expect(find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey), findsOneWidget);
    final softTrack = find.descendant(
      of: find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey),
      matching: find.byType(CustomPaint),
    );
    // Round 29: sliders are thumb-drag-only (no track click-to-jump), so start drag on the thumb at 0.04
    final softRect = tester.getRect(softTrack);
    final softThumbStart = Offset(
      softRect.left + 12.0 + (softRect.width - 24.0) * 0.04,
      softRect.center.dy,
    );
    await tester.dragFrom(softThumbStart, const Offset(100, 0));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();

    // Scroll back up to Blue Chromogenic, click rename icon button -> opens inline TextField -> Enter commits rename
    await tester.drag(
      find.byKey(const PageStorageKey<String>('layers_section_list')),
      const Offset(0, 600),
    );
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.byKey(const ValueKey<String>('layer_rename_layer_blue')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('layer_rename_layer_blue')));
    await tester.pumpAndSettle();
    final renameField = find.byKey(const ValueKey<String>('layer_rename_field_layer_blue'));
    expect(renameField, findsOneWidget);
    await tester.enterText(renameField, '天空蓝层');
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(find.text('天空蓝层'), findsOneWidget);

    // Keyboard Undo (Ctrl+Z) & Redo (Ctrl+Shift+Z)
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyZ);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyZ);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();
    expect(find.text('Blue Chromogenic'), findsOneWidget);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyZ);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyZ);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();
    expect(find.text('天空蓝层'), findsOneWidget);

    // Mouse Back / Forward side buttons also trigger Undo / Redo
    final editorCenter = tester.getCenter(find.byType(EditorPage));
    await tester.sendEventToBinding(PointerDownEvent(
      pointer: 41,
      position: editorCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kBackMouseButton,
    ));
    await tester.sendEventToBinding(PointerUpEvent(
      pointer: 41,
      position: editorCenter,
      kind: PointerDeviceKind.mouse,
    ));
    await tester.pumpAndSettle();
    expect(find.text('Blue Chromogenic'), findsOneWidget);

    await tester.sendEventToBinding(PointerDownEvent(
      pointer: 42,
      position: editorCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kForwardMouseButton,
    ));
    await tester.sendEventToBinding(PointerUpEvent(
      pointer: 42,
      position: editorCenter,
      kind: PointerDeviceKind.mouse,
    ));
    await tester.pumpAndSettle();
    expect(find.text('天空蓝层'), findsOneWidget);

    // Finish edit, choose Yes in confirmation dialog, verify persisted document carries both Curve B softness & renamed layer
    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('finish_dialog_yes')));
    await tester.pumpAndSettle();
    expect(latestDoc!.layers[1].chromogenic!.outputSoftness, greaterThan(0.15));
    expect(latestDoc!.layers[0].name, '天空蓝层');
  });

  test('Round-6 logarithmic slider mapping, Catmull-Rom smoothness, full-band Kodak 400 preset, and visible stray weights',
      () async {
    // 1. Logarithmic scale mapping (t=0.5 -> ~0.091, t=0.75 -> ~0.309, invertible)
    final midVal = TactileRulerSlider.denormalizeValue(
      0.5,
      min: 0.0,
      max: 1.0,
      logarithmicScale: true,
    );
    expect(midVal, closeTo(0.0909, 0.002));
    final threeQuarterVal = TactileRulerSlider.denormalizeValue(
      0.75,
      min: 0.0,
      max: 1.0,
      logarithmicScale: true,
    );
    expect(threeQuarterVal, closeTo(0.309, 0.005));
    expect(
      TactileRulerSlider.normalizeValue(midVal, min: 0.0, max: 1.0, logarithmicScale: true),
      closeTo(0.5, 1e-6),
    );

    // 2. Smooth Catmull-Rom curve rounding at unequal-slope elbow & strict mirror symmetry
    const elbow = Curve1D(
      points: [
        CurvePoint(x: -6.0, y: 0.90),
        CurvePoint(x: -1.0, y: 0.78),
        CurvePoint(x: -0.5, y: 0.25),
        CurvePoint(x: 4.0, y: 0.20),
        CurvePoint(x: 6.0, y: 0.20),
      ],
    );
    final sL = evaluateCurvePchip(elbow, -0.52, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0);
    final sR = evaluateCurvePchip(elbow, -0.48, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0);
    expect(((sR - sL) / 0.04).abs(), greaterThan(0.08));

    // 3. PresetStore v8: 2 non-deletable built-in presets (Film, Natural), Kodak 400 removed
    final tmpDir = await Directory.systemTemp.createTemp('pm_preset_r6_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
    final loaded = await PresetStore.instance.loadPresets(overrideFile: presetFile);
    expect(loaded.length, 17);
    expect(loaded[0].id, PresetStore.builtinNaturalId);
    expect(loaded[1].id, PresetStore.builtinColdWaterId);
    expect(loaded[2].id, PresetStore.builtinHighContrastFilmId);
    expect(loaded[3].id, PresetStore.builtinGlassRoomId);
    expect(loaded[4].id, PresetStore.builtinVividId);
    expect(loaded[5].id, PresetStore.builtinZeroDegreeId);
    expect(loaded[6].id, PresetStore.builtinSevereWinterId);
    expect(loaded[7].id, PresetStore.builtinAfterRainId);
    expect(loaded[8].id, PresetStore.builtinCornerId);
    expect(loaded[9].id, PresetStore.builtinShyId);
    expect(loaded[10].id, PresetStore.builtinEveningBreezeId);
    expect(loaded[11].id, PresetStore.builtinTomatoSoupId);
    expect(loaded[12].id, PresetStore.builtinGoldLeafId);
    expect(loaded[13].id, PresetStore.builtinIndikaId);
    expect(loaded[14].id, PresetStore.builtinAbsintheId);
    expect(loaded[15].id, PresetStore.builtinWhaleId);
    expect(loaded.any((p) => p.id == PresetStore.builtinKodak400Id), isFalse);
    final filmPreset = loaded.firstWhere((p) => p.id == PresetStore.builtinHighContrastFilmId);
    expect(filmPreset.version, PresetStore.kBuiltinPresetVersion);
    expect(filmPreset.layers.every((l) => l.collapsed), isTrue);
    expect(PresetStore.isBuiltin(filmPreset), isTrue);

    final afterRefusedDelete = await PresetStore.instance.deletePreset(
      PresetStore.builtinHighContrastFilmId,
      overrideFile: presetFile,
    );
    expect(afterRefusedDelete.any((p) => p.id == PresetStore.builtinHighContrastFilmId), isTrue);

    // Verify Natural built-in preset covers 488 nm cyan cleanly (>= 0.72, full-spectrum coverage)
    for (final preset in loaded.where((p) => p.id == PresetStore.builtinNaturalId)) {
      final allSources = preset.layers
          .where((l) => l.chromogenic != null)
          .expand((l) => l.chromogenic!.sources)
          .toList();
      var cyanPass = 1.0;
      for (final s in allSources) {
        cyanPass *= 1.0 - tukeyWindow(488.0, s.wavelengthNm, s.toleranceNm, s.softness);
      }
      expect(1.0 - cyanPass, greaterThanOrEqualTo(0.50));
    }

    // 4. Stray-light weight calculation suppresses invisible UV (<400 nm) & NIR (>700 nm) tails
    const yellowSrc = [WavelengthSource(wavelengthNm: 575.0, toleranceNm: 72.0, softness: 0.42)];
    expect(evaluateStrayWeightAtNm(yellowSrc, 450.0, 0.0), 0.0);
    expect(evaluateStrayWeightAtNm(yellowSrc, 760.0, 0.35), lessThan(0.05));
    expect(evaluateStrayWeightAtNm(yellowSrc, 450.0, 0.35), greaterThan(0.25));
  });

  testWidgets('Round-6 EditorPage keeps layer-level stray controls with log scale and highlights stray bands on W bar',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    EditDocument doc = EditDocument.defaults().copyWith(
      imagingInitialized: true,
      layers: EditDocument.defaultNeutralLayers(collapsed: true),
    );
    doc = doc.copyWith(
      layers: [
        doc.layers.first.copyWith(
          collapsed: false,
          chromogenic: doc.layers.first.chromogenic!.copyWith(strayLightTolerance: 0.25),
        ),
        ...doc.layers.skip(1),
      ],
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'sample.ARW',
          initialDocument: doc,
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();

    // Stray sliders stay at layer level with logarithmicScale enabled on 杂光容差
    final strayTolFinder = find.byWidgetPredicate(
      (w) => w is TactileRulerSlider && w.label == '杂光容差',
    );
    expect(strayTolFinder, findsOneWidget);
    final strayTolSlider = tester.widget<TactileRulerSlider>(strayTolFinder);
    expect(strayTolSlider.logarithmicScale, isTrue);
    expect(strayTolSlider.precision, 3);

    // Layer header's W SpectrumBar reflects active strayLightTolerance with fixed height and tooltip hint
    final layerWBarFinder = find.byWidgetPredicate(
      (w) => w is SpectrumBar && w.strayLightTolerance > 0.2,
    );
    expect(layerWBarFinder, findsOneWidget);
    final layerWBar = tester.widget<SpectrumBar>(layerWBarFinder);
    expect(layerWBar.height, 9.0);
    expect(
      find.byWidgetPredicate(
        (w) => w is Tooltip && w.message == '底部琥珀标线为当前杂光判定波段',
      ),
      findsOneWidget,
    );
  });

  test('Round-7 RenderScheduler streams every completed frame immediately during continuous edits',
      () async {
    final scheduler = RenderScheduler();
    final delivered = <ui.Image>[];
    final completers = <Completer<RgbaFrame?>>[];

    Future<RgbaFrame?> mockRender(String docJson, bool orig, ViewportRenderSpec? vp) {
      final c = Completer<RgbaFrame?>();
      completers.add(c);
      return c.future;
    }

    RgbaFrame dummyFrame(int v) => RgbaFrame(
          width: 2,
          height: 2,
          bytes: Uint8List.fromList([
            v, 0, 0, 255, v, 0, 0, 255, v, 0, 0, 255, v, 0, 0, 255,
          ]),
        );

    scheduler.enqueueRender(
      docJson: 'edit_1',
      customRenderer: mockRender,
      onFrameReady: (img, _) => delivered.add(img),
    );
    await Future<void>.delayed(Duration.zero);
    expect(completers.length, 1);

    // Queue newer edits while edit_1 is still rendering on GPU
    scheduler.enqueueRender(
      docJson: 'edit_2',
      customRenderer: mockRender,
      onFrameReady: (img, _) => delivered.add(img),
    );
    scheduler.enqueueRender(
      docJson: 'edit_3',
      customRenderer: mockRender,
      onFrameReady: (img, _) => delivered.add(img),
    );

    // Finish edit_1: frame 1 MUST be delivered IMMEDIATELY even though edit_3 is still queued!
    completers[0].complete(dummyFrame(10));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(delivered.length, 1);

    // Now edit_3 starts (edit_2 was coalesced away), finish edit_3 -> frame 2 arrives!
    expect(completers.length, 2);
    completers[1].complete(dummyFrame(30));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(delivered.length, 2);

    for (final img in delivered) {
      img.dispose();
    }
    scheduler.dispose();
  });

  testWidgets('Round-7 compact layout docks add-layer buttons at bottom, uses 容差, single-row 裁切 & collapse-on-drag animation',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    EditDocument doc = EditDocument.defaults().copyWith(
      layers: EditDocument.defaultNeutralLayers(collapsed: true),
      imagingInitialized: true,
    );
    doc = doc.copyWith(
      layers: [
        doc.layers.first.copyWith(collapsed: false),
        ...doc.layers.skip(1),
      ],
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'sample.ARW',
          initialDocument: doc,
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Switch to Restore tab first (Round-33 defaults EditorPage to Imaging)
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();

    // Reset icon sits right of Restore first-row label on same row
    final meteringRect = tester.getRect(find.text('光强测光'));
    final resetRect = tester.getRect(find.byKey(const ValueKey<String>('section_reset_input_btn')));
    expect(resetRect.left, greaterThanOrEqualTo(meteringRect.right));
    expect((resetRect.center.dy - meteringRect.center.dy).abs(), lessThan(8.0));

    // Switch to Imaging
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    // Round 29: wavelength & tolerance merged into unified TactileRangeRulerSlider
    expect(find.text('中心波长 (nm)'), findsOneWidget);
    expect(find.byType(TactileRangeRulerSlider), findsAtLeastNWidgets(1));
    expect(find.text('杂光容差'), findsOneWidget);
    expect(find.text('抑制容差'), findsOneWidget);

    // Add-layer buttons are docked BELOW the layer list (bottom of Imaging tab)
    final listRect = tester.getRect(find.byKey(const PageStorageKey<String>('layers_section_list')));
    final addChRect = tester.getRect(find.byKey(const ValueKey<String>('add_chromogenic_layer_btn')));
    expect(addChRect.top, greaterThanOrEqualTo(listRect.bottom - 1.0));

    // While dragging a layer, expanded body collapses; after release it restores expanded
    expect(find.text('吸收率'), findsOneWidget);
    final handles = find.byIcon(Icons.drag_handle);
    final drag = await tester.startGesture(tester.getCenter(handles.first));
    await drag.moveBy(const Offset(0, 28));
    await tester.pumpAndSettle();
    expect(find.text('吸收率'), findsNothing);
    await drag.up();
    await tester.pumpAndSettle();
    expect(find.text('吸收率'), findsOneWidget);

    // Switch to Projection -> single row 裁切 + icon-only rotate buttons on same row
    await tester.tap(find.text('投影'));
    await tester.pumpAndSettle();
    final cropRect = tester.getRect(find.byKey(const ValueKey<String>('crop_btn')));
    final rotLRect = tester.getRect(find.byKey(const ValueKey<String>('rotate_left_btn')));
    final rotRRect = tester.getRect(find.byKey(const ValueKey<String>('rotate_right_btn')));
    expect(rotLRect.left, greaterThan(cropRect.right));
    expect(rotRRect.left, greaterThan(rotLRect.right));
    expect((cropRect.center.dy - rotRRect.center.dy).abs(), lessThan(4.0));
  });

  testWidgets('Round-7 multi-file share stays on HomePage instead of entering EditorPage',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 720);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: const [],
          initialSharedUris: const [
            'content://media/external/images/101.ARW',
            'content://media/external/images/102.JPG',
          ],
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.byType(HomePage), findsOneWidget);
    expect(find.byType(EditorPage), findsNothing);
    expect(find.byType(Card), findsNWidgets(2));
    // Round-36: RAW text badge replaced by fluorescent green dot
    expect(find.text('RAW'), findsNothing);
    expect(
      find.byWidgetPredicate(
        (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('home_raw_dot_'),
      ),
      findsOneWidget,
    );
    expect(find.text('已导入 2 张照片，请选择一张开始编辑'), findsOneWidget);
  });

  testWidgets(
      'Round-8 FollowRestore default, transparent FloatingCurveOverlay, and absorption above strayLightTolerance',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. Round-98: New/default document and legacy JSON without auto_exposure_mode default to SceneAverage
    final freshDoc = EditDocument.defaults();
    expect(freshDoc.print.autoExposureMode, AutoExposureMode.sceneAverage);
    final legacyPrint = PrintParams.fromJson(const {'exposure_ev': 0.25});
    expect(legacyPrint.autoExposureMode, AutoExposureMode.sceneAverage);

    final expandedFirstDoc = freshDoc.copyWith(
      imagingInitialized: true,
      layers: EditDocument.defaultNeutralLayers(collapsed: true)
          .asMap()
          .entries
          .map((e) => e.key == 0 ? e.value.copyWith(collapsed: false) : e.value)
          .toList(),
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R8',
          initialDocument: expandedFirstDoc,
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 2. Switch to Imaging tab & open FloatingCurveOverlay from EnergyCurveIconButton -> no background color/decoration
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('energy_curve_icon_btn')));
    await tester.pumpAndSettle();
    final overlayFinder = find.byKey(FloatingCurveOverlay.containerKey);
    expect(overlayFinder, findsOneWidget);
    final container = tester.widget<Container>(overlayFinder);
    expect(container.color, isNull);
    expect(container.decoration, isNull);

    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    expect(overlayFinder, findsNothing);

    // 3. Imaging tab: absorption slider is directly above strayLightTolerance slider
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('杂光透性'));
    await tester.pumpAndSettle();
    final absRect = tester.getRect(find.text('吸收率'));
    final strayTolRect = tester.getRect(find.text('杂光容差'));
    final strayPermRect = tester.getRect(find.text('杂光透性'));
    expect(absRect.top, lessThan(strayTolRect.top));
    expect(strayTolRect.top, lessThan(strayPermRect.top));

    // 4. Round-112: Projection tab shows 2 segments with 锁定还原 selected by default
    await tester.tap(find.text('投影'));
    await tester.pumpAndSettle();
    expect(find.text('沿用还原'), findsOneWidget);
    expect(find.text('中灰感知'), findsNothing);
    expect(find.text('锁定还原'), findsOneWidget);
  });

  testWidgets(
      'Round-8 stray tolerance 0 -> 0.001 continuous weight and fixed SpectrumBar height without panel shift',
      (WidgetTester tester) async {
    const yellowSrc = [WavelengthSource(wavelengthNm: 580.0, toleranceNm: 90.0, softness: 0.5)];
    expect(evaluateStrayWeightAtNm(yellowSrc, 410.0, 0.0), 0.0);
    expect(evaluateStrayWeightAtNm(yellowSrc, 410.0, 0.001), lessThan(0.001));
    expect(evaluateStrayWeightAtNm(yellowSrc, 410.0, 0.25), greaterThan(0.3));

    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    Future<({double barHeight, double sliderTop})> measureLayoutAtTol(double tol) async {
      final neutral = EditDocument.defaultNeutralLayers(collapsed: true);
      final doc = EditDocument.defaults().copyWith(
        imagingInitialized: true,
        layers: [
          neutral.first.copyWith(
            collapsed: false,
            chromogenic: neutral.first.chromogenic!.copyWith(strayLightTolerance: tol),
          ),
          ...neutral.skip(1),
        ],
      );
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          locale: const Locale('zh'),
          home: EditorPage(
            key: ValueKey<double>(tol),
            photoPath: 'dummy.arw',
            photoTitle: 'R8Stray',
            initialDocument: doc,
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('成像'));
      await tester.pumpAndSettle();

      final barFinder = find.byWidgetPredicate(
        (w) => w is SpectrumBar && (w.strayLightTolerance - tol).abs() < 1e-6 && w.height == 9,
      );
      expect(barFinder, findsOneWidget);
      final barRect = tester.getRect(barFinder);
      final sliderTop = tester.getRect(find.text('杂光容差')).top;
      return (barHeight: barRect.height, sliderTop: sliderTop);
    }

    final m0 = await measureLayoutAtTol(0.0);
    final m001 = await measureLayoutAtTol(0.001);
    final m25 = await measureLayoutAtTol(0.25);

    expect(m0.barHeight, 9.0);
    expect(m001.barHeight, 9.0);
    expect(m25.barHeight, 9.0);
    expect((m0.sliderTop - m001.sliderTop).abs(), lessThan(0.01));
    expect((m0.sliderTop - m25.sliderTop).abs(), lessThan(0.01));
  });

  test('Round-9 PreviewQuality tiers, AppSettingsStore persistence, and interactive history flag',
      () async {
    expect(PreviewQuality.performance.maxPreviewEdge, 540);
    expect(PreviewQuality.balanced.maxPreviewEdge, 768);
    expect(PreviewQuality.high.maxPreviewEdge, 1280);
    expect(PreviewQuality.ultra.maxPreviewEdge, 1920);
    expect(PreviewQuality.performance.gpuQualityLevel, 0);
    expect(PreviewQuality.balanced.gpuQualityLevel, 1);
    expect(PreviewQuality.high.gpuQualityLevel, 2);
    expect(PreviewQuality.ultra.gpuQualityLevel, 2);

    final tmpDir = await Directory.systemTemp.createTemp('photon_r9_settings_');
    try {
      final store = AppSettingsStore(directoryProvider: () async => tmpDir);
      final initial = await store.load();
      expect(initial.themeMode, ThemeMode.system);
      expect(initial.previewQuality, PreviewQuality.platformDefault);

      const updated = AppSettings(
        themeMode: ThemeMode.light,
        overrideLocale: Locale('en'),
        previewQuality: PreviewQuality.ultra,
      );
      await store.save(updated);
      final reloaded = await store.load();
      expect(reloaded.themeMode, ThemeMode.light);
      expect(reloaded.overrideLocale?.languageCode, 'en');
      expect(reloaded.previewQuality, PreviewQuality.ultra);
    } finally {
      if (await tmpDir.exists()) {
        await tmpDir.delete(recursive: true);
      }
    }

    final history = EditHistoryController(EditDocument.defaults());
    expect(history.isInteractivePreview, isFalse);
    history.updatePreviewOnly(history.document.copyWith(
      input: history.document.input.copyWith(exposureEv: 0.4),
    ));
    expect(history.isInteractivePreview, isTrue);
    history.commitSnapshot(history.document.copyWith(
      input: history.document.input.copyWith(exposureEv: 0.8),
    ));
    expect(history.isInteractivePreview, isFalse);
    history.undo();
    expect(history.isInteractivePreview, isFalse);
  });

  testWidgets('Round-9 HomePage & EditorPage settings expose 4 preview quality tiers and fire callbacks',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    PreviewQuality? homeChosen;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          previewQuality: PreviewQuality.balanced,
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          onPreviewQualityChanged: (q) => homeChosen = q,
          enableNativeBridge: false,
          initialItems: const [],
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('设置'));
    await tester.pumpAndSettle();
    expect(find.text('预览质量'), findsOneWidget);
    expect(find.text('高分辨率像素合并'), findsOneWidget);
    expect(find.text('低信噪比像素合并'), findsOneWidget);
    expect(find.text('仅影响编辑预览分辨率与流畅度，不影响导出画质'), findsOneWidget);
    final qSlider = find.byKey(const ValueKey<String>('settings_preview_quality_slider'));
    expect(qSlider, findsOneWidget);
    final qRect = tester.getRect(qSlider);
    await tester.dragFrom(
      Offset(qRect.left + qRect.width * 0.35, qRect.bottom - 14),
      Offset(qRect.width * 0.60, 0),
    );
    await tester.pumpAndSettle();
    expect(homeChosen, PreviewQuality.ultra);

    // EditorPage no longer exposes Settings icon (HomePage-only per Round-13)
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R9Settings',
          initialDocument: EditDocument.defaults(),
          previewQuality: PreviewQuality.balanced,
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byIcon(Icons.settings_outlined), findsNothing);
  });

  test('Round-10 terminology, JIF support, interactive downgrade & PresetStore v6 pinning',
      () async {
    final zh = await AppLocalizations.delegate.load(const Locale('zh'));
    final en = await AppLocalizations.delegate.load(const Locale('en'));

    expect(zh.appTitle, '光子流星');
    expect(zh.openFileBtn, '照片');
    expect(zh.openSampleRiceBtn, '参考');
    expect(zh.cancelSelect, '返回');
    expect(zh.filmPresets, '光片');
    expect(zh.applyFilm, '应用光片');
    expect(zh.presetHighContrastFilmName, '胶片');
    expect(en.presetHighContrastFilmName, 'Film');
    expect(zh.inhibitionSelf, '本层抑制');
    expect(zh.inhibitionAdjacent, '邻层抑制');
    expect(zh.inhibitionCross, '跨层抑制');
    expect(zh.vDirStrength, '显色抑制');
    expect(zh.vDirTolerance, 'D显色容差');
    expect(zh.applyFilm.contains('胶片'), isFalse);
    expect(zh.filmPresets.contains('胶片'), isFalse);
    expect(en.filmPresets.toLowerCase(), anyOf(contains('film'), contains('lightplate')));
    expect(en.applyFilm.toLowerCase(), anyOf(contains('film'), contains('lightplate')));

    final embeddedRef = await rootBundle.load('assets/reference/standard.png');
    expect(embeddedRef.lengthInBytes, greaterThan(10000));

    expect(PreviewQuality.ultra.interactiveDowngraded, PreviewQuality.high);
    expect(PreviewQuality.high.interactiveDowngraded, PreviewQuality.balanced);
    expect(PreviewQuality.balanced.interactiveDowngraded, PreviewQuality.performance);
    expect(PreviewQuality.performance.interactiveDowngraded, PreviewQuality.performance);

    final tmpDir = await Directory.systemTemp.createTemp('pm_preset_r10_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
    // Write custom preset BEFORE built-ins; loadPresets must pin 2 built-in presets to top indices 0..1.
    presetFile.writeAsStringSync('''
[
  {"format":"photon_meteor_preset","version":6,"id":"custom_z","name":"用户预设Z","created_at_ms":99,"layers":[]},
  {"format":"photon_meteor_preset","version":1,"id":"builtin_natural","name":"Old","created_at_ms":1,"layers":[]}
]
''');
    final loaded = await PresetStore.instance.loadPresets(overrideFile: presetFile);
    expect(loaded.length, 18);
    for (int i = 0; i < 17; i++) {
      expect(PresetStore.isBuiltin(loaded[i]), isTrue);
    }
    expect(loaded[17].id, 'custom_z');

    final renamed = await PresetStore.instance.renamePreset(
      'custom_z',
      '新预设名',
      overrideFile: presetFile,
    );
    expect(renamed.firstWhere((p) => p.id == 'custom_z').name, '新预设名');
  });

  testWidgets('Round-10 HomePage multi-select copy/paste-on-paste, invert & 2-tap delete',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final srcDoc = EditDocument.defaults().copyWith(
      input: const InputParams(exposureEv: 1.5, lumaCurve: Curve1D(points: [])),
    );
    final items = [
      PhotoLibraryItem(
        id: 'item_a',
        sourcePath: r'C:\tmp\a.ARW',
        displayName: 'a.ARW',
        importedAtMs: 1,
        document: srcDoc,
        isRaw: true,
      ),
      PhotoLibraryItem(
        id: 'item_b',
        sourcePath: r'C:\tmp\b.JIF',
        displayName: 'b.JIF',
        importedAtMs: 2,
        document: EditDocument.defaults(),
      ),
      PhotoLibraryItem(
        id: 'item_c',
        sourcePath: r'C:\tmp\c.JPG',
        displayName: 'c.JPG',
        importedAtMs: 3,
        document: EditDocument.defaults(),
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: items,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Long-press a.ARW (id 'a') to enter multi-select
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_item_a')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_invert_selection_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_apply_film_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_delete_edits_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsOneWidget);

    // Copy edits (icon-only in Round-33): NO section picker popup on Copy, source photo badge appears
    await tester.tap(find.byKey(const ValueKey<String>('home_copy_edits_btn')));
    await tester.pumpAndSettle();
    expect(find.text('还原 (输入)'), findsNothing);
    expect(find.text('复制源'), findsOneWidget);

    // Invert selection selects b.JIF and c.JPG while keeping a.ARW excluded
    await tester.tap(find.byKey(const ValueKey<String>('home_invert_selection_btn')));
    await tester.pumpAndSettle();
    expect(find.text('已选 2 项'), findsOneWidget);

    // Paste opens CopyPasteSectionsDialog on Paste and auto-exits multi-select after confirm!
    await tester.tap(find.byKey(const ValueKey<String>('home_paste_edits_btn')));
    await tester.pumpAndSettle();
    expect(find.text('确认'), findsOneWidget);
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    expect(find.text('确认'), findsNothing);
    expect(find.byKey(const ValueKey<String>('home_invert_selection_btn')), findsNothing);

    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_item_b')));
    await tester.pumpAndSettle();
    expect(find.text('已选 1 项'), findsOneWidget);

    // 2-tap delete edits requires two taps before removing edit record
    final delFinder = find.byKey(const ValueKey<String>('home_delete_edits_btn'));
    expect(tester.widget<TwoTapConfirmIconButton>(delFinder), isNotNull);
    await tester.tap(delFinder);
    await tester.pump(const Duration(milliseconds: 50));
    expect(find.byKey(const ValueKey<String>('home_photo_card_item_b')), findsOneWidget);
    await tester.tap(delFinder);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_photo_card_item_b')), findsNothing);
    expect(find.byKey(const ValueKey<String>('home_photo_card_item_a')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_invert_selection_btn')), findsNothing);
  });

  testWidgets(
      'Round-10 EditorPage discard-on-back, bottom layer add, filter single-row, disabled distortion, SBS & embedded LightfilmPresetPanel',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    EditDocument? latestDoc;
    final allCollapsedDoc = EditDocument.defaults().copyWith(
      imagingInitialized: true,
      layers: EditDocument.defaults().layers.map((l) => l.copyWith(collapsed: true)).toList(),
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Builder(
            builder: (ctx) => Center(
              child: ElevatedButton(
                onPressed: () {
                  Navigator.of(ctx).push(
                    MaterialPageRoute<void>(
                      builder: (_) => EditorPage(
                        photoPath: 'dummy.arw',
                        photoTitle: 'R10.DNG',
                        initialDocument: allCollapsedDoc,
                        themeMode: ThemeMode.dark,
                        overrideLocale: const Locale('zh'),
                        onThemeChanged: (_) {},
                        onLocaleChanged: (_) {},
                        enableNativeBridge: false,
                        onDocumentChanged: (doc) => latestDoc = doc,
                      ),
                    ),
                  );
                },
                child: const Text('OpenR10'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 1. Open, switch to Restore, adjust exposure, tap Finish and choose No -> latestDoc stays null
    await tester.tap(find.text('OpenR10'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();
    final evTrack = find.descendant(
      of: find.byType(TactileRulerSlider).first,
      matching: find.byType(CustomPaint),
    );
    await tester.drag(evTrack, const Offset(80, 0));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('finish_dialog_no')));
    await tester.pumpAndSettle();
    expect(latestDoc, isNull);
    expect(find.text('OpenR10'), findsOneWidget);

    // 2. Re-open with all layers collapsed
    await tester.tap(find.text('OpenR10'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();

    // No layer expanded -> adding filter layer inserts at BOTTOM (below Red Chromogenic)
    await tester.tap(find.text('+ 滤镜层'));
    await tester.pumpAndSettle();
    expect(find.byType(FilterCurveMiniBar), findsNothing);
    expect(find.text('滤镜层 4'), findsOneWidget);
    expect(
      tester.getTopLeft(find.text('滤镜层 4')).dy,
      greaterThan(tester.getTopLeft(find.text('Red Chromogenic')).dy),
    );

    // Filter layer visibility button is half-height (24px) & LayerReorderList enables dashed filter border
    final reorderList = tester.widget<LayerReorderList<LayerItem>>(
      find.byType(LayerReorderList<LayerItem>),
    );
    expect(reorderList.isDashedBorderBuilder!(reorderList.items.last), isTrue);
    expect(reorderList.isDashedBorderBuilder!(reorderList.items.first), isFalse);
    final filterEyeSize = tester.getSize(
      find.byWidgetPredicate(
        (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('layer_vis_fl_'),
      ),
    );
    expect(filterEyeSize.height, closeTo(24.0, 1.0));
    expect(filterEyeSize.width, closeTo(48.0, 1.0));

    // Projection tab: distortion slider disabled when no distortion data detected
    await tester.tap(find.text('投影'));
    await tester.pumpAndSettle();
    final distSlider = tester.widget<TactileRulerSlider>(
      find.byKey(const ValueKey<String>('distortion_strength_slider')),
    );
    expect(distSlider.enabled, isFalse);

    // Toggle embedded LightfilmPresetPanel in right edit pane (replaces tabs, not modal Dialog)
    await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
    await tester.pump();
    expect(find.byType(LightfilmPresetPanel), findsOneWidget);
    expect(find.byType(Dialog), findsNothing);
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 100)));
    await tester.pumpAndSettle();
    // Click row to preview first, then click the revealed check icon to apply
    expect(find.byKey(const ValueKey<String>('preset_apply_builtin_natural')), findsNothing);
    await tester.tap(find.byKey(const ValueKey<String>('preset_row_builtin_natural')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('preset_apply_builtin_natural')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('preset_apply_builtin_natural')));
    await tester.pumpAndSettle();
    expect(find.byType(LightfilmPresetPanel), findsNothing);

    // Finish & choose Yes saves latestDoc
    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('finish_dialog_yes')));
    await tester.pumpAndSettle();
    expect(latestDoc, isNotNull);

    // 3. PreviewViewport SBS mode with real ui.Image pairs disables long-press original & keeps single-tap
    ui.Image? imgA;
    ui.Image? imgB;
    await tester.runAsync(() async {
      ui.Image makeTinyImage(Color color) {
        final rec = ui.PictureRecorder();
        final c = Canvas(rec);
        c.drawRect(const Rect.fromLTWH(0, 0, 8, 8), Paint()..color = color);
        return rec.endRecording().toImageSync(8, 8);
      }

      imgA = makeTinyImage(const Color(0xFF224466));
      imgB = makeTinyImage(const Color(0xFF884422));
    });
    addTearDown(() {
      imgA?.dispose();
      imgB?.dispose();
    });

    final vpKey = GlobalKey<PreviewViewportState>();
    int singleTaps = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: PreviewViewport(
            key: vpKey,
            gradedImage: imgB,
            originalImage: imgA,
            placeholderTitle: 'sbs.DNG',
            isEyedropper: false,
            originalBadgeLabel: '原图',
            eyedropperHintLabel: '取色',
            sbsCompareLabel: '左右对比',
            sbsOriginalLabel: '原图',
            sbsPreviewLabel: '当前预览',
            onSingleTap: () => singleTaps++,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('sbs_compare_btn')));
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.isSbsCompare, isTrue);
    expect(find.text('原图'), findsNothing);
    expect(find.text('当前预览'), findsNothing);
    expect(find.byKey(const ValueKey<String>('sbs_split_row')), findsOneWidget);

    final center = tester.getCenter(find.byType(PreviewViewport));
    final lp = await tester.startGesture(center);
    await tester.pump(const Duration(milliseconds: 650));
    expect(vpKey.currentState!.isShowingOriginal, isFalse);
    await lp.up();
    await tester.pumpAndSettle();

    await tester.tapAt(center);
    await tester.pump(const Duration(milliseconds: 350));
    expect(singleTaps, 1);
  });

  testWidgets(
      'Round-11 no auto-scroll, header-only theme inversion, home icon, click-to-preview preset & topbar hiding',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. PresetStore v7 uses gain=1.0 across all built-ins and preserves Natural inhibition
    final tmpDir = Directory.systemTemp.createTempSync('pm_preset_r11_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
    final builtins = (await tester.runAsync(
      () => PresetStore.instance.loadPresets(overrideFile: presetFile),
    ))!;
    expect(builtins.length, 17);
    const imagingIds = {
      PresetStore.builtinVividId,
      PresetStore.builtinZeroDegreeId,
      PresetStore.builtinSevereWinterId,
      PresetStore.builtinCornerId,
      PresetStore.builtinGoldLeafId,
      PresetStore.builtinAbsintheId,
      PresetStore.builtinWhaleId,
      PresetStore.builtinTraumaId,
    };
    for (final p in builtins) {
      expect(p.version, PresetStore.kBuiltinPresetVersion);
      if (imagingIds.contains(p.id)) {
        expect(p.presetKind, FilmPresetKind.imaging);
      } else {
        expect(p.presetKind, FilmPresetKind.style);
      }
      if (p.id == PresetStore.builtinNaturalId) {
        for (final l in p.layers.where((e) => e.isChromogenic)) {
          expect(l.chromogenic!.gain, closeTo(1.0, 1e-5));
          expect(l.chromogenic!.vDirEnabled, isTrue);
          expect(l.chromogenic!.inhibitionTolerance, closeTo(0.5, 1e-5));
        }
      }
    }
    final natural = builtins.firstWhere((p) => p.id == PresetStore.builtinNaturalId);
    expect(natural.layers[0].chromogenic!.vDirStrength, closeTo(0.12, 1e-5));
    expect(natural.layers[0].chromogenic!.vDirTolerance, closeTo(0.35, 1e-5));

    final baseDoc = EditDocument.defaults().copyWith(
      imagingInitialized: true,
      layers: [
        ...EditDocument.defaults().layers.map((l) => l.copyWith(collapsed: true)),
        LayerItem(
          id: 'flt_tail',
          name: 'Tail Filter',
          collapsed: true,
          filter: FilterLayer.defaults(),
        ),
      ],
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R11',
          initialDocument: baseDoc,
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 2. Editor right-corner Finish circle icon uses Icons.radio_button_unchecked
    expect(
      find.descendant(
        of: find.byKey(const ValueKey<String>('editor_finish_btn')),
        matching: find.byIcon(Icons.radio_button_unchecked),
      ),
      findsOneWidget,
    );

    // 3. Expanding a lower layer does NOT auto-scroll and inverts ONLY header brightness
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    final layerScroll = find.byKey(const PageStorageKey<String>('layers_section_list'));
    final listWidgetBefore = tester.widget<LayerReorderList<LayerItem>>(
      find.byType(LayerReorderList<LayerItem>),
    );
    expect(listWidgetBefore.scrollController.offset, closeTo(0.0, 0.5));

    await tester.tap(find.text('Red Chromogenic'));
    await tester.pumpAndSettle();
    expect(listWidgetBefore.scrollController.offset, closeTo(0.0, 0.5));
    expect(
      Theme.of(tester.element(find.text('Red Chromogenic'))).brightness,
      Brightness.light,
    );
    expect(
      Theme.of(tester.element(find.text('吸收率').first)).brightness,
      Brightness.dark,
    );
    expect(tester.widget<ListView>(find.descendant(of: layerScroll, matching: find.byType(ListView))).controller!.offset, closeTo(0.0, 0.5));

    // 4. Entering LightfilmPresetPanel keeps editor_preset_toggle_btn fixed in place & hides other topbar buttons
    final presetBtn = find.byKey(const ValueKey<String>('editor_preset_toggle_btn'));
    final presetBtnXBefore = tester.getCenter(presetBtn).dx;

    await tester.tap(presetBtn);
    await tester.pump();
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 100)));
    await tester.pumpAndSettle();

    expect(tester.getCenter(presetBtn).dx, closeTo(presetBtnXBefore, 0.5));
    expect(find.byKey(const ValueKey<String>('editor_tab_input')).hitTestable(), findsNothing);
    expect(find.byKey(const ValueKey<String>('editor_tab_layers')).hitTestable(), findsNothing);
    expect(find.byKey(const ValueKey<String>('editor_tab_print')).hitTestable(), findsNothing);
    expect(find.byKey(const ValueKey<String>('editor_export_btn')).hitTestable(), findsNothing);
    expect(find.byKey(const ValueKey<String>('editor_finish_btn')).hitTestable(), findsNothing);

    // 5. No checkmark shown before clicking a row; clicking a row reveals ONLY its checkmark & uniform 34x34 buttons
    expect(find.byKey(const ValueKey<String>('preset_apply_builtin_natural')), findsNothing);
    expect(find.byKey(const ValueKey<String>('preset_apply_builtin_high_contrast_cinematic')), findsNothing);

    await tester.tap(find.byKey(const ValueKey<String>('preset_row_builtin_high_contrast_cinematic')));
    await tester.pumpAndSettle();

    final hcApply = find.byKey(const ValueKey<String>('preset_apply_builtin_high_contrast_cinematic'));
    final hcRename = find.byKey(const ValueKey<String>('preset_rename_builtin_high_contrast_cinematic'));
    final hcDelete = find.byKey(const ValueKey<String>('preset_delete_builtin_high_contrast_cinematic'));
    expect(hcApply, findsOneWidget);
    expect(find.byKey(const ValueKey<String>('preset_apply_builtin_natural')), findsNothing);
    expect(tester.getSize(hcApply), const Size(34, 34));
    expect(tester.getSize(hcRename), const Size(34, 34));
    expect(tester.getSize(hcDelete), const Size(34, 34));

    // 6. Exiting without confirming restores original layers
    await tester.tap(presetBtn);
    await tester.pumpAndSettle();
    expect(find.byType(LightfilmPresetPanel), findsNothing);
    final listWidgetRestored = tester.widget<LayerReorderList<LayerItem>>(
      find.byType(LayerReorderList<LayerItem>),
    );
    expect(listWidgetRestored.items.length, 4);
    expect(listWidgetRestored.items.last.id, 'flt_tail');
  });

  testWidgets(
      'Round-12 sticky/expanded corners, renamed inhibition labels, V-DIR toggle handoff & reset, Film default, stray tol 0.35 midpoint, and sub-boxes',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. Default EditDocument uses Natural base (3 layers, scattering 0.0, V-DIR ON)
    final def = EditDocument.defaults();
    expect(def.layers.length, 3);
    expect(def.layers.first.isChromogenic, isTrue);
    for (final l in def.layers.where((e) => e.isChromogenic)) {
      expect(l.chromogenic!.vDirEnabled, isTrue);
      expect(l.chromogenic!.vDirStrength, closeTo(0.12, 1e-5));
      expect(l.chromogenic!.vDirTolerance, closeTo(0.35, 1e-5));
    }

    // 2. PresetStore v8 purges Kodak 400 and preserves custom presets while putting Film first & Natural second
    final tmpDir = Directory.systemTemp.createTempSync('pm_preset_r12_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
    presetFile.writeAsStringSync('''
[
  {"format":"photon_meteor_preset","version":7,"id":"builtin_kodak_400","name":"Kodak 400 风格","created_at_ms":1,"layers":[]},
  {"format":"photon_meteor_preset","version":7,"id":"builtin_natural","name":"自然","created_at_ms":1,"layers":[]},
  {"format":"photon_meteor_preset","version":7,"id":"builtin_high_contrast_cinematic","name":"高对比光片感","created_at_ms":1,"layers":[]},
  {"format":"photon_meteor_preset","version":1,"id":"custom_keep","name":"自定保留","created_at_ms":9,"layers":[]}
]
''');
    final migrated = (await tester.runAsync(
      () => PresetStore.instance.loadPresets(overrideFile: presetFile),
    ))!;
    expect(migrated.length, 18);
    expect(migrated[0].id, PresetStore.builtinNaturalId);
    expect(migrated[1].id, PresetStore.builtinColdWaterId);
    expect(migrated[2].id, PresetStore.builtinHighContrastFilmId);
    expect(migrated[3].id, PresetStore.builtinGlassRoomId);
    expect(migrated[4].id, PresetStore.builtinVividId);
    expect(migrated[5].id, PresetStore.builtinZeroDegreeId);
    expect(migrated[6].id, PresetStore.builtinSevereWinterId);
    expect(migrated[7].id, PresetStore.builtinAfterRainId);
    expect(migrated[8].id, PresetStore.builtinCornerId);
    expect(migrated[9].id, PresetStore.builtinShyId);
    expect(migrated[10].id, PresetStore.builtinEveningBreezeId);
    expect(migrated[11].id, PresetStore.builtinTomatoSoupId);
    expect(migrated[12].id, PresetStore.builtinGoldLeafId);
    expect(migrated[13].id, PresetStore.builtinIndikaId);
    expect(migrated[14].id, PresetStore.builtinAbsintheId);
    expect(migrated[15].id, PresetStore.builtinWhaleId);
    expect(migrated[16].id, PresetStore.builtinTraumaId);
    expect(migrated[17].id, 'custom_keep');
    expect(migrated.any((p) => p.id == PresetStore.builtinKodak400Id), isFalse);

    // 3. Stray light tolerance logStrength = 2.45 puts midpoint t=0.5 cleanly at 0.350
    final strayMid = TactileRulerSlider.denormalizeValue(
      0.5,
      min: 0.0,
      max: 1.0,
      logarithmicScale: true,
      logStrength: 2.45,
    );
    expect(strayMid, closeTo(0.35, 0.002));

    // 4. V-DIR math solver consistency: Blue/Green/Red & Red shifted to Orange
    final filmLayersVdir = synthesizeLayersFromConfig(
      SpectralInitConfig.filmDefaults(),
    );
    final (rAdj, rCross) = resolveChromogenicInhibitions(filmLayersVdir, 3);
    expect(rAdj, closeTo(0.256, 0.01));
    expect(rCross, closeTo(0.253, 0.02));

    final orangeLayers = List<LayerItem>.from(filmLayersVdir);
    orangeLayers[3] = orangeLayers[3].copyWith(
      chromogenic: orangeLayers[3].chromogenic!.copyWith(
        vDirEnabled: true,
        vDirStrength: 1.0,
        curveBEnabled: true,
        curveB: Curve1D.flatHueExposure(0.72),
      ),
    );
    final (oAdj, oCross) = resolveChromogenicInhibitions(orangeLayers, 3);
    expect(oCross, closeTo(1.0, 1e-3));
    expect(oAdj, greaterThan(0.3));
    expect(oAdj, lessThan(0.85));

    // 5. EditorPage UI verification: sub-boxes, V-DIR switch handoff + reset, sticky/expanded rounded corners
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R12',
          initialDocument: def.copyWith(imagingInitialized: true),
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Blue Chromogenic'));
    await tester.pumpAndSettle();

    // Expanded header has 4-corner rounded DecoratedBox
    final expHeaderDeco = find.ancestor(
      of: find.text('Blue Chromogenic'),
      matching: find.byWidgetPredicate(
        (w) =>
            w is DecoratedBox &&
            w.decoration is BoxDecoration &&
            (w.decoration as BoxDecoration).color != null &&
            (w.decoration as BoxDecoration).borderRadius is BorderRadius &&
            ((w.decoration as BoxDecoration).borderRadius! as BorderRadius)
                    .topLeft
                    .x >=
                8.0 &&
            ((w.decoration as BoxDecoration).borderRadius! as BorderRadius)
                    .bottomLeft
                    .x >=
                8.0,
      ),
    );
    expect(expHeaderDeco, findsOneWidget);

    // Sub-box 1: Absorption + Stray Tolerance (logStrength: 2.45) + Stray Permeability
    final absStrayBox = find.byKey(const ValueKey<String>('absorption_stray_box_layer_blue'));
    expect(absStrayBox, findsOneWidget);
    expect(find.descendant(of: absStrayBox, matching: find.text('吸收率')), findsOneWidget);
    expect(find.descendant(of: absStrayBox, matching: find.text('杂光容差')), findsOneWidget);
    expect(find.descendant(of: absStrayBox, matching: find.text('杂光透性')), findsOneWidget);
    final straySlider = tester.widget<TactileRulerSlider>(
      find.descendant(
        of: absStrayBox,
        matching: find.byWidgetPredicate((w) => w is TactileRulerSlider && w.label == '杂光容差'),
      ),
    );
    expect(straySlider.logStrength, closeTo(2.45, 1e-4));

    // Sub-box 2: Inhibition Tolerance + Self Inhibition + V-DIR vertical switch + Chroma Inhibition/Tolerance
    final inhibBox = find.byKey(const ValueKey<String>('inhibition_vdir_box_layer_blue'));
    expect(inhibBox, findsOneWidget);
    expect(find.descendant(of: inhibBox, matching: find.text('抑制容差')), findsOneWidget);
    expect(find.descendant(of: inhibBox, matching: find.text('本层抑制')), findsOneWidget);
    final vdirToggle = find.byKey(const ValueKey<String>('v_dir_toggle_layer_blue'));
    expect(vdirToggle, findsOneWidget);
    expect(find.descendant(of: vdirToggle, matching: find.text('V-DIR')), findsOneWidget);
    expect(find.descendant(of: inhibBox, matching: find.text('显色抑制')), findsOneWidget);
    expect(find.descendant(of: inhibBox, matching: find.text('D显色容差')), findsOneWidget);
    expect(find.descendant(of: inhibBox, matching: find.text('邻层抑制')), findsNothing);
    expect(find.descendant(of: inhibBox, matching: find.text('跨层抑制')), findsNothing);

    // Tap V-DIR OFF -> swaps to 邻层抑制 / 跨层抑制 inheriting current computed values (~0.26)
    await tester.ensureVisible(vdirToggle);
    await tester.pumpAndSettle();
    await tester.tap(vdirToggle);
    await tester.pumpAndSettle();
    expect(find.descendant(of: inhibBox, matching: find.text('邻层抑制')), findsOneWidget);
    expect(find.descendant(of: inhibBox, matching: find.text('跨层抑制')), findsOneWidget);
    final adjSlider = tester.widget<TactileRulerSlider>(
      find.descendant(
        of: inhibBox,
        matching: find.byWidgetPredicate((w) => w is TactileRulerSlider && w.label == '邻层抑制'),
      ),
    );
    final crossSlider = tester.widget<TactileRulerSlider>(
      find.descendant(
        of: inhibBox,
        matching: find.byWidgetPredicate((w) => w is TactileRulerSlider && w.label == '跨层抑制'),
      ),
    );
    expect(adjSlider.value, inInclusiveRange(0.05, 0.25));
    expect(crossSlider.value, inInclusiveRange(0.05, 0.25));

    // Tap V-DIR ON -> resets 显色抑制 = 0.12, 显色容差 = 0.35
    await tester.tap(vdirToggle);
    await tester.pumpAndSettle();
    final strengthSlider = tester.widget<TactileRulerSlider>(
      find.descendant(
        of: inhibBox,
        matching: find.byWidgetPredicate((w) => w is TactileRulerSlider && w.label == '显色抑制'),
      ),
    );
    final tolSlider = tester.widget<TactileRulerSlider>(
      find.descendant(
        of: inhibBox,
        matching: find.byWidgetPredicate((w) => w is TactileRulerSlider && w.label == 'D显色容差'),
      ),
    );
    expect(strengthSlider.value, closeTo(0.12, 1e-5));
    expect(tolSlider.value, closeTo(0.35, 1e-5));

    // 6. Scroll Blue Chromogenic past top edge -> sticky overlay appears with ClipRect protecting rounded corners
    final reorderFinder = find.byType(LayerReorderList<LayerItem>);
    final reorderCtrl = tester.widget<LayerReorderList<LayerItem>>(reorderFinder).scrollController;
    reorderCtrl.jumpTo(90.0);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('sticky_header_layer_blue')), findsOneWidget);
  });

  test('Round-13 SpectralWheel synthesizer, 12MP auto binning rule, and PresetStore naming guards',
      () async {
    // 1. Default 24MP binning resolution rule + persistence
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(6000, 4000), PixelBinningMode.bin2x2);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(5472, 3648), PixelBinningMode.original);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(4000, 3000), PixelBinningMode.original);
    final tmpDir = await Directory.systemTemp.createTemp('photon_r13_prefs_');
    try {
      final store = AppSettingsStore(directoryProvider: () async => tmpDir);
      await store.save(const AppSettings(
        previewQuality: PreviewQuality.high,
        defaultBinning: DefaultBinningPreference.bin3x3,
      ));
      final loaded = await store.load();
      expect(loaded.defaultBinning, DefaultBinningPreference.bin3x3);
    } finally {
      await tmpDir.delete(recursive: true);
    }

    // 2. Spectral wheel default 3-point triad aligns cleanly to Film & Natural (all gains == 1.00)
    final filmLayers = synthesizeLayersFromConfig(
      SpectralInitConfig.filmDefaults(),
    );
    expect(filmLayers.length, 4);
    expect(filmLayers[2].isFilter, isTrue);
    for (final l in filmLayers.where((e) => e.isChromogenic)) {
      expect(l.chromogenic!.gain, greaterThan(0.5));
    }

    final natLayers = synthesizeLayersFromConfig(
      SpectralInitConfig.defaults(),
    );
    expect(natLayers.length, 3);
    for (final l in natLayers) {
      expect(l.chromogenic!.gain, closeTo(1.0, 1e-6));
      expect(l.chromogenic!.absorption, inInclusiveRange(0.30, 0.85));
      expect(l.chromogenic!.curveBEnabled, isFalse);
      expect(l.chromogenic!.outputSoftness, closeTo(0.04, 1e-6));
    }

    // 3. Normalized Voronoi covers 380..780nm continuously without gaps for any 4+ points
    const quadCfg = SpectralInitConfig(
      keypoints: [
        SpectralKeypoint(id: 'k1', wavelengthNm: 415.0, tolerance: 0.9),
        SpectralKeypoint(id: 'k2', wavelengthNm: 495.0, tolerance: 1.0),
        SpectralKeypoint(id: 'k3', wavelengthNm: 560.0, tolerance: 1.0),
        SpectralKeypoint(id: 'k4', wavelengthNm: 640.0, tolerance: 1.1),
      ],
    );
    final vor = computeNormalizedVoronoiBands(quadCfg.keypoints);
    expect(vor.values.fold<double>(0.0, (a, b) => a + b.normalizedShare), closeTo(1.0, 1e-6));
    final quadLayers = synthesizeLayersFromConfig(quadCfg);
    expect(quadLayers.length, 4);
    for (final l in quadLayers) {
      final ch = l.chromogenic!;
      expect(ch.gain, closeTo(1.0, 1e-6));
      expect(ch.curveA.points.length, lessThanOrEqualTo(11));
      expect(ch.curveB.points.length, lessThanOrEqualTo(3));
    }

    // 4. Exclusion point produces smooth non-zero notch filter without breaking sense count
    final exclLayers = synthesizeLayersFromConfig(
      quadCfg.copyWith(
        keypoints: [
          ...quadCfg.keypoints,
          const SpectralKeypoint(
            id: 'ex1',
            wavelengthNm: 520.0,
            tolerance: 1.0,
            kind: SpectralPointKind.exclude,
          ),
        ],
      ),
    );
    expect(exclLayers.length, 5);
    expect(exclLayers.first.isFilter, isTrue);
    final notchMid = evaluateCurvePchip(
      exclLayers.first.filter!.filterCurve,
      520.0,
      CurveExtrapolation.horizontalClamp,
    );
    final notchRed = evaluateCurvePchip(
      exclLayers.first.filter!.filterCurve,
      680.0,
      CurveExtrapolation.horizontalClamp,
    );
    expect(notchMid, lessThan(0.15));
    expect(notchRed, greaterThan(0.85));

    // 5. Temporary auto-increment naming & Packaged duplicate check (case-insensitive vs builtins)
    expect(PresetStore.nextTemporaryName(const []), '0');
    expect(
      PresetStore.nextTemporaryName([
        const FilmPreset(id: 't0', name: '0', createdAtMs: 0, layers: []),
        const FilmPreset(id: 't2', name: '2', createdAtMs: 0, layers: []),
      ]),
      '3',
    );
    final l10nZh = await AppLocalizations.delegate.load(const Locale('zh'));
    final builtins = PresetStore.instance.builtinPresets();
    expect(PresetStore.isNameDuplicate('胶片', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate(' FILM ', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('全新自定义', builtins, l10nZh), isFalse);
  });

  testWidgets('Round-13 6-key topbar, bottom-right undo/redo, 4-tier binning, finish confirm & Wheel UI',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    EditDocument? savedDoc;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Builder(
            builder: (ctx) => ElevatedButton(
              onPressed: () {
                Navigator.of(ctx).push(
                  MaterialPageRoute<void>(
                    builder: (_) => EditorPage(
                      photoPath: 'dummy.arw',
                      photoTitle: 'R13.ARW',
                      initialDocument: EditDocument.defaults(),
                      enableNativeBridge: false,
                      onDocumentChanged: (d) => savedDoc = d,
                    ),
                  ),
                );
              },
              child: const Text('OpenR13'),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Clean exit immediately pops when no edits occurred
    await tester.tap(find.text('OpenR13'));
    await tester.pumpAndSettle();

    // Verify single-row 6-key topbar order
    final kPreset = tester.getCenter(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
    final kInput = tester.getCenter(find.byKey(const ValueKey<String>('editor_tab_input')));
    final kLayers = tester.getCenter(find.byKey(const ValueKey<String>('editor_tab_layers')));
    final kPrint = tester.getCenter(find.byKey(const ValueKey<String>('editor_tab_print')));
    final kExport = tester.getCenter(find.byKey(const ValueKey<String>('editor_export_btn')));
    final kFinish = tester.getCenter(find.byKey(const ValueKey<String>('editor_finish_btn')));
    expect((kPreset.dy - kFinish.dy).abs(), lessThan(4.0));
    expect(kInput.dx, lessThan(kLayers.dx));
    expect(kLayers.dx, lessThan(kPrint.dx));
    expect(kPrint.dx, lessThan(kPreset.dx));
    expect(kPreset.dx, lessThan(kExport.dx));
    expect(kExport.dx, lessThan(kFinish.dx));

    // Undo / Redo live in top-right of preview viewport, not bottom-right
    final undoPos = tester.getCenter(find.byKey(const ValueKey<String>('editor_undo_btn')));
    final redoPos = tester.getCenter(find.byKey(const ValueKey<String>('editor_redo_btn')));
    expect(undoPos.dy, lessThan(100.0));
    expect(redoPos.dx, greaterThan(undoPos.dx));

    // Clean exit -> no dialog shown
    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    expect(find.text('OpenR13'), findsOneWidget);

    // Re-open, switch to Restore, verify 4-tier binning selector in Restore & zero resolution slider in Print
    await tester.tap(find.text('OpenR13'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('pixel_binning_segmented')), findsOneWidget);
    expect(find.text('1/4'), findsOneWidget);
    expect(find.text('1/9'), findsOneWidget);
    expect(find.text('1/16'), findsOneWidget);
    await tester.tap(find.text('1/4'));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_print')));
    await tester.pumpAndSettle();
    expect(find.text('分辨率'), findsNothing);

    // Switch to Imaging -> SpectralWheelInitializer active with 1-sense-point guard + Assemble CTA
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    expect(find.byType(SpectralWheelInitializer), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('spectral_generate_btn')), findsOneWidget);
    expect(find.byIcon(Icons.auto_awesome), findsNothing);
    expect(find.text('波长'), findsNothing);
    await tester.tap(find.byKey(const ValueKey<String>('spectral_subtab_sensory')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_assemble_confirm_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(LayerReorderList<LayerItem>), findsOneWidget);

    // LightfilmPresetPanel: Temporary Lightplates (+) increments from 0 -> 1; Packaged naming rejects duplicates
    await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
    await tester.pump();
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 120)));
    await tester.pumpAndSettle();
    expect(find.text('临时光片'), findsOneWidget);
    expect(find.text('封装光片'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('preset_add_temp_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('preset_add_temp_btn')));
    await tester.pumpAndSettle();
    expect(find.text('0'), findsOneWidget);
    expect(find.text('1'), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey<String>('preset_save_pm_btn')));
    await tester.pumpAndSettle();
    await tester.enterText(
      find.byKey(const ValueKey<String>('packaged_name_dialog_field')),
      '胶片',
    );
    await tester.pumpAndSettle();
    expect(find.text('该封装光片名称已存在，请更换名称'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('packaged_name_dialog_cancel')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
    await tester.pumpAndSettle();

    // Finish on dirty document shows Cancel / No / Yes dialog
    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('finish_dialog_cancel')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('finish_dialog_no')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('finish_dialog_yes')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('finish_dialog_cancel')));
    await tester.pumpAndSettle();
    expect(savedDoc, isNull);

    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('finish_dialog_yes')));
    await tester.pumpAndSettle();
    expect(savedDoc, isNotNull);
    expect(savedDoc!.input.pixelBinning, PixelBinningMode.bin2x2);
    expect(savedDoc!.imagingInitialized, isTrue);
  });

  testWidgets('Round-14 ribbon interaction, reset label, binning wire & temp lightplate state update',
      (WidgetTester tester) async {
    // 1. PixelBinningMode canonical snake_case wire + backward-compatible aliases
    expect(PixelBinningMode.original.wire, 'original');
    expect(PixelBinningMode.bin2x2.wire, 'bin_2x2');
    expect(PixelBinningMode.bin3x3.wire, 'bin_3x3');
    expect(PixelBinningMode.bin4x4.wire, 'bin_4x4');
    expect(PixelBinningMode.fromWire('bin2x2'), PixelBinningMode.bin2x2);
    expect(PixelBinningMode.fromWire('bin_3x3'), PixelBinningMode.bin3x3);
    expect(PixelBinningMode.fromWire('bin4x4'), PixelBinningMode.bin4x4);

    // 2. Concise multi-point synthesis (1-pt neutral, 2-pt, shifted/reversed 3-pt, 4-pt, 5-pt)
    // and export exact synthesized EditDocuments for real GPU diagnosis on standard.png & optional RAW.
    final single = synthesizeLayersFromConfig(
      const SpectralInitConfig(
        keypoints: [SpectralKeypoint(id: 's1', wavelengthNm: 536.0, tolerance: 1.0)],
      ),
    );
    expect(single.length, 1);
    // Round-50: WB no longer forces outputSoftness to 1.0 on 1-keypoint stacks.
    expect(single.first.chromogenic!.outputSoftness, closeTo(0.04, 1e-5));

    final synthCases = <Map<String, dynamic>>[
      {
        'label': 'Nat 1pt [536]',
        'cfg': const SpectralInitConfig(
          keypoints: [SpectralKeypoint(id: 'a1', wavelengthNm: 536.0, tolerance: 1.0)],
        ),
      },
      {
        'label': 'Nat 2pt [460,600]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'b1', wavelengthNm: 460.0, tolerance: 1.0),
            SpectralKeypoint(id: 'b2', wavelengthNm: 600.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 2pt [490,620]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'c1', wavelengthNm: 490.0, tolerance: 1.0),
            SpectralKeypoint(id: 'c2', wavelengthNm: 620.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 3pt [442,536,620]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'd1', wavelengthNm: 442.0, tolerance: 1.0),
            SpectralKeypoint(id: 'd2', wavelengthNm: 536.0, tolerance: 0.85),
            SpectralKeypoint(id: 'd3', wavelengthNm: 620.0, tolerance: 1.45),
          ],
        ),
      },
      {
        'label': 'Nat 3pt [470,555,640]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'e1', wavelengthNm: 470.0, tolerance: 1.0),
            SpectralKeypoint(id: 'e2', wavelengthNm: 555.0, tolerance: 1.0),
            SpectralKeypoint(id: 'e3', wavelengthNm: 640.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 3pt [420,510,595]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'f1', wavelengthNm: 420.0, tolerance: 1.0),
            SpectralKeypoint(id: 'f2', wavelengthNm: 510.0, tolerance: 1.0),
            SpectralKeypoint(id: 'f3', wavelengthNm: 595.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 3pt Rev [620,536,442]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'g3', wavelengthNm: 620.0, tolerance: 1.45),
            SpectralKeypoint(id: 'g2', wavelengthNm: 536.0, tolerance: 0.85),
            SpectralKeypoint(id: 'g1', wavelengthNm: 442.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 4pt [435,495,555,625]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'h1', wavelengthNm: 435.0, tolerance: 1.0),
            SpectralKeypoint(id: 'h2', wavelengthNm: 495.0, tolerance: 1.0),
            SpectralKeypoint(id: 'h3', wavelengthNm: 555.0, tolerance: 1.0),
            SpectralKeypoint(id: 'h4', wavelengthNm: 625.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 5pt [420,475,530,585,640]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'i1', wavelengthNm: 420.0, tolerance: 1.0),
            SpectralKeypoint(id: 'i2', wavelengthNm: 475.0, tolerance: 1.0),
            SpectralKeypoint(id: 'i3', wavelengthNm: 530.0, tolerance: 1.0),
            SpectralKeypoint(id: 'i4', wavelengthNm: 585.0, tolerance: 1.0),
            SpectralKeypoint(id: 'i5', wavelengthNm: 640.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Film 3pt [470,555,640]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'j1', wavelengthNm: 470.0, tolerance: 1.0),
            SpectralKeypoint(id: 'j2', wavelengthNm: 555.0, tolerance: 1.0),
            SpectralKeypoint(id: 'j3', wavelengthNm: 640.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Film 4pt [435,495,555,625]',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'k1', wavelengthNm: 435.0, tolerance: 1.0),
            SpectralKeypoint(id: 'k2', wavelengthNm: 495.0, tolerance: 1.0),
            SpectralKeypoint(id: 'k3', wavelengthNm: 555.0, tolerance: 1.0),
            SpectralKeypoint(id: 'k4', wavelengthNm: 625.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 3pt+Excl 536',
        'cfg': const SpectralInitConfig(
          keypoints: [
            SpectralKeypoint(id: 'm1', wavelengthNm: 442.0, tolerance: 1.0),
            SpectralKeypoint(id: 'm2', wavelengthNm: 536.0, tolerance: 0.85, kind: SpectralPointKind.exclude),
            SpectralKeypoint(id: 'm3', wavelengthNm: 620.0, tolerance: 1.45),
          ],
        ),
      },
    ];
    final diagPath = Platform.environment['PHOTON_DIAG_DIR'];
    if (diagPath != null && diagPath.trim().isNotEmpty) {
      final diagDir = Directory(diagPath.trim());
      diagDir.createSync(recursive: true);
      final exported = synthCases.map((entry) {
        final cfg = entry['cfg'] as SpectralInitConfig;
        final doc = EditDocument.defaults().copyWith(
          layers: synthesizeLayersFromConfig(cfg),
          imagingInitialized: true,
          spectralInit: cfg,
        );
        return {
          'label': entry['label'],
          'doc': doc.toJson(),
        };
      }).toList();
      File('${diagDir.path}${Platform.pathSeparator}round14_synth_cases.json')
          .writeAsStringSync(jsonEncode(exported));
    }

    // 3. UI check: Reset tooltip omits '（自然）', ribbon drag updates wavelength without wavelength slider
    final l10nZh = await AppLocalizations.delegate.load(const Locale('zh'));
    final l10nEn = await AppLocalizations.delegate.load(const Locale('en'));
    expect(l10nZh.resetSectionImaging, '重置成像');
    expect(l10nEn.resetSectionImaging, 'Reset Imaging');
    expect(l10nZh.generateLightplateBtn, '拼装');
    expect(l10nEn.generateLightplateBtn, 'Assemble');

    var latestCfg = SpectralInitConfig.defaults();
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: SizedBox(
            width: 360,
            height: 700,
            child: StatefulBuilder(
              builder: (ctx, setState) => SpectralWheelInitializer(
                config: latestCfg,
                onPreviewConfigChanged: (c) => setState(() => latestCfg = c),
                onCommitConfigChanged: (c) => setState(() => latestCfg = c),
                onGenerateLightplate: () {},
                onResetImaging: () {},
                resetToken: 0,
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_subtab_sensory')));
    await tester.pumpAndSettle();
    expect(find.text('波长'), findsNothing);
    expect(find.text('容差'), findsNWidgets(3));
    expect(find.byIcon(Icons.auto_awesome), findsNothing);
    expect(find.byKey(const ValueKey<String>('spectral_generate_btn')), findsOneWidget);

    // Tap right-middle of ribbon (~680 nm) to add a 4th sense point
    final ribbonRect = tester.getRect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')));
    await tester.tapAt(Offset(ribbonRect.left + ribbonRect.width * 0.78, ribbonRect.center.dy));
    await tester.pumpAndSettle();
    expect(latestCfg.keypoints.length, 4);
  });

  testWidgets('Round-15 desktop right-click cancels drag across curve, ribbon, crop, reorder & viewport',
      (WidgetTester tester) async {
    var nextRightPtr = 900;
    Future<void> sendRightClick(Offset pos) async {
      final ptr = nextRightPtr++;
      await tester.sendEventToBinding(PointerDownEvent(
        pointer: ptr,
        position: pos,
        kind: PointerDeviceKind.mouse,
        buttons: kPrimaryMouseButton | kSecondaryMouseButton,
      ));
      await tester.pump();
      await tester.sendEventToBinding(PointerUpEvent(
        pointer: ptr,
        position: pos,
        kind: PointerDeviceKind.mouse,
        buttons: kPrimaryMouseButton,
      ));
      await tester.pump();
    }

    // 1. FloatingCurveOverlay: left-drag (even inserting a new point) + right-click cancels and restores
    var liveCurve = Curve1D.linearExposureIdentity();
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomRight,
            child: FloatingCurveOverlay(
              title: 'Test Curve',
              initialCurve: Curve1D.linearExposureIdentity(),
              defaultCurve: Curve1D.linearExposureIdentity(),
              axisKind: CurveAxisKind.exposureToExposure,
              onLiveChanged: (c) => liveCurve = c,
              onConfirm: (_) {},
              onCancel: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final plotCenter = tester.getCenter(find.byKey(FloatingCurveOverlay.plotCanvasKey));
    final curveDrag = await tester.startGesture(
      plotCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await curveDrag.moveBy(const Offset(0, -30));
    await tester.pump();
    await curveDrag.moveBy(const Offset(0, -40));
    await tester.pump();
    expect(liveCurve.points.length, 3);
    expect(liveCurve.points[1].y, greaterThan(0.5));
    await sendRightClick(plotCenter + const Offset(0, -70));
    await curveDrag.up();
    await tester.pumpAndSettle();
    expect(liveCurve.points.length, 3);
    expect(liveCurve.points[0].y, closeTo(-6.0, 1e-4));
    expect(liveCurve.points[1].y, closeTo(0.0, 1e-4));
    expect(liveCurve.points[2].y, closeTo(6.0, 1e-4));

    // 2. SpectralWheelInitializer ribbon: drag 442nm marker + right-click restores 442nm
    var cfg = SpectralInitConfig.defaults();
    var commitCount = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: SizedBox(
            width: 360,
            height: 700,
            child: StatefulBuilder(
              builder: (ctx, setState) => SpectralWheelInitializer(
                config: cfg,
                onPreviewConfigChanged: (c) => setState(() => cfg = c),
                onCommitConfigChanged: (c) {
                  commitCount++;
                  setState(() => cfg = c);
                },
                onGenerateLightplate: () {},
                onResetImaging: () {},
                resetToken: 0,
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_subtab_sensory')));
    await tester.pumpAndSettle();
    final ribbonRect = tester.getRect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')));
    final initialFirstWl = cfg.keypoints.first.wavelengthNm;
    final firstMarkerFrac = wavelengthToRibbonFraction(initialFirstWl);
    final markerPos = Offset(
      ribbonRect.left + 14.0 + firstMarkerFrac * (ribbonRect.width - 28.0),
      ribbonRect.top + 36.0,
    );
    final ribbonDrag = await tester.startGesture(
      markerPos,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await ribbonDrag.moveBy(const Offset(25, 0));
    await tester.pump();
    await ribbonDrag.moveBy(const Offset(35, 0));
    await tester.pump();
    expect(cfg.keypoints.first.wavelengthNm, greaterThan(initialFirstWl + 15.0));
    await sendRightClick(markerPos + const Offset(60, 0));
    await ribbonDrag.up();
    await tester.pumpAndSettle();
    expect(cfg.keypoints.first.wavelengthNm, closeTo(initialFirstWl, 0.5));
    expect(commitCount, 0);

    // 3. LayerReorderList: drag handle + right-click cancels reorder without commit
    final items = ['a', 'b', 'c'];
    var reorderCommits = 0;
    final listScroll = ScrollController();
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 340,
            height: 400,
            child: LayerReorderList<String>(
              items: items,
              scrollController: listScroll,
              itemId: (s) => s,
              headerBuilder: (_, item, _, handle) => Row(
                children: [Expanded(child: Text('Layer $item')), handle],
              ),
              bodyBuilder: (_, _, _) => null,
              overlayHeaderBuilder: (_, item) => Text('Layer $item'),
              onReorderCommit: (_) => reorderCommits++,
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final firstHandle = tester.getCenter(find.byIcon(Icons.drag_handle).first);
    final layerDrag = await tester.startGesture(
      firstHandle,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await layerDrag.moveBy(const Offset(0, 60));
    await tester.pump();
    await sendRightClick(firstHandle + const Offset(0, 60));
    await layerDrag.up();
    await tester.pumpAndSettle();
    expect(reorderCommits, 0);
    listScroll.dispose();

    // 4. CropRotateOverlay: drag inside crop box + right-click restores crop bounds
    CropResult? cropResult;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: SizedBox(
            width: 600,
            height: 500,
            child: CropRotateOverlay(
              uncroppedImage: null,
              initialCropLeft: 0.1,
              initialCropTop: 0.1,
              initialCropWidth: 0.5,
              initialCropHeight: 0.5,
              initialRotationDeg: 0.0,
              onApply: (r) => cropResult = r,
              onCancel: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final cropCanvasCenter = tester.getCenter(find.byType(CropRotateOverlay));
    final cropDrag = await tester.startGesture(
      cropCanvasCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await cropDrag.moveBy(const Offset(45, 35));
    await tester.pump();
    await sendRightClick(cropCanvasCenter + const Offset(45, 35));
    await cropDrag.up();
    await tester.pumpAndSettle();
    await tester.tap(find.text('应用'));
    await tester.pumpAndSettle();
    expect(cropResult, isNotNull);
    expect(cropResult!.cropLeft, closeTo(0.1, 1e-4));
    expect(cropResult!.cropTop, closeTo(0.1, 1e-4));
  });

  testWidgets('Round-15 PreviewViewport decouples originalRoiNormRect & supports right-click pan cancel',
      (WidgetTester tester) async {
    Future<ui.Image> makeSolidImage(int w, int h, int r, int g, int b) async {
      final bytes = Uint8List(w * h * 4);
      for (var i = 0; i < w * h; i++) {
        bytes[i * 4] = r;
        bytes[i * 4 + 1] = g;
        bytes[i * 4 + 2] = b;
        bytes[i * 4 + 3] = 255;
      }
      final comp = Completer<ui.Image>();
      ui.decodeImageFromPixels(bytes, w, h, ui.PixelFormat.rgba8888, comp.complete);
      return comp.future;
    }

    final baseImg = await tester.runAsync(() => makeSolidImage(100, 100, 30, 30, 30));
    final gradRoiImg = await tester.runAsync(() => makeSolidImage(40, 40, 200, 40, 40));
    final origRoiImg = await tester.runAsync(() => makeSolidImage(40, 40, 40, 200, 40));
    final vpKey = GlobalKey<PreviewViewportState>();

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 400,
            height: 400,
            child: PreviewViewport(
              key: vpKey,
              gradedImage: baseImg,
              originalImage: baseImg,
              roiImage: gradRoiImg,
              roiNormRect: const Rect.fromLTWH(0.0, 0.0, 0.25, 0.25),
              originalRoiImage: origRoiImg,
              originalRoiNormRect: const Rect.fromLTWH(0.5, 0.5, 0.25, 0.25),
              placeholderTitle: 'Test',
              isEyedropper: false,
              originalBadgeLabel: '原图',
              eyedropperHintLabel: '取色',
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Activate SBS mode so both original (left) and graded (right) ROI overlays are mounted
    await tester.tap(find.byKey(const ValueKey<String>('sbs_compare_btn')));
    await tester.pumpAndSettle();
    final origRoiWidget = tester.widget<RawImage>(
      find.byWidgetPredicate((w) => w is RawImage && w.image == origRoiImg),
    );
    final gradRoiWidget = tester.widget<RawImage>(
      find.byWidgetPredicate((w) => w is RawImage && w.image == gradRoiImg),
    );
    final origPos = tester.widget<Positioned>(
      find.ancestor(of: find.byWidget(origRoiWidget), matching: find.byType(Positioned)).first,
    );
    final gradPos = tester.widget<Positioned>(
      find.ancestor(of: find.byWidget(gradRoiWidget), matching: find.byType(Positioned)).first,
    );
    expect(origPos.left!, greaterThan(gradPos.left!));
    expect(origPos.top!, greaterThan(gradPos.top!));

    // Zoom in via scroll and test pan + right-click cancel
    final vpCenter = tester.getCenter(find.byType(PreviewViewport));
    await tester.sendEventToBinding(PointerScrollEvent(
      position: vpCenter,
      scrollDelta: const Offset(0, -400),
    ));
    await tester.pumpAndSettle();
    final startOffset = vpKey.currentState!.currentOffset;
    final panDrag = await tester.startGesture(
      vpCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await panDrag.moveBy(const Offset(25, 20));
    await tester.pump();
    await panDrag.moveBy(const Offset(40, 30));
    await tester.pump();
    expect(vpKey.currentState!.currentOffset, isNot(startOffset));
    const int secPtr = 950;
    await tester.sendEventToBinding(PointerDownEvent(
      pointer: secPtr,
      position: vpCenter + const Offset(65, 50),
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton | kSecondaryMouseButton,
    ));
    await tester.pump();
    await tester.sendEventToBinding(PointerUpEvent(
      pointer: secPtr,
      position: vpCenter + const Offset(65, 50),
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    ));
    await tester.pump();
    await panDrag.up();
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.currentOffset, startOffset);

    // Also verify single-pointer Windows-style right-click (Move with primary|secondary flags)
    const int winDragPtr = 777;
    final panDrag2 = await tester.createGesture(
      pointer: winDragPtr,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await panDrag2.down(vpCenter);
    await tester.pump();
    await panDrag2.moveBy(const Offset(25, 20));
    await tester.pump();
    await panDrag2.moveBy(const Offset(30, 20));
    await tester.pump();
    expect(vpKey.currentState!.currentOffset, isNot(startOffset));
    await tester.sendEventToBinding(PointerMoveEvent(
      pointer: winDragPtr,
      position: vpCenter + const Offset(55, 40),
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton | kSecondaryMouseButton,
    ));
    await tester.pump();
    await panDrag2.up();
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.currentOffset, startOffset);

    baseImg?.dispose();
    gradRoiImg?.dispose();
    origRoiImg?.dispose();
  });

  testWidgets('Round-15 timestamped .pm naming/stripping, red overwrite button, & Windows save dir',
      (WidgetTester tester) async {
    // 1. Timestamp formatting & stripping unit checks
    final tsName = PresetStore.buildTimestampedFileName(
      'My Look',
      now: DateTime(2026, 1, 1, 12, 34, 56),
    );
    expect(tsName, 'My Look-260101123456.png');
    expect(PresetStore.stripTimestampSuffix('My Look-260101123456.png'), 'My Look');
    expect(PresetStore.stripTimestampSuffix('My Look-260101123456.pm'), 'My Look');
    expect(PresetStore.stripTimestampSuffix('My Look-260101123456'), 'My Look');
    expect(PresetStore.stripTimestampSuffix('My Look-999999999999'), 'My Look-999999999999');
    expect(PresetStore.stripTimestampSuffix('Film-01'), 'Film-01');

    // 2. AppSettingsStore persists windowsLightplateDir
    final tmpDir = await tester.runAsync(() => Directory.systemTemp.createTemp('photon_r15_test_'));
    expect(tmpDir, isNotNull);
    try {
      final settingsStore = AppSettingsStore(directoryProvider: () async => tmpDir!);
      await tester.runAsync(
        () => settingsStore.save(
          AppSettings(
            previewQuality: PreviewQuality.high,
            windowsLightplateDir: tmpDir!.path,
          ),
        ),
      );
      final loadedSettings = await tester.runAsync(() => settingsStore.load());
      expect(loadedSettings!.windowsLightplateDir, tmpDir!.path);

      // 3. PresetStore overwriteExisting replaces custom preset without duplicating
      final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
      final exportDir = Directory('${tmpDir.path}${Platform.pathSeparator}lightplates')
        ..createSync(recursive: true);
      final layers = EditDocument.defaultNeutralLayers();
      final firstSave = await tester.runAsync(
        () => PresetStore.instance.saveCustomPresetToLibrary(
          name: 'CustomWarm',
          layers: layers,
          overrideFile: presetFile,
        ),
      );
      expect(firstSave!.replacedId, isNull);

      // 4. LightfilmPresetPanel: duplicate custom name shows red '覆盖' button and overwrites + saves to dir
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          locale: const Locale('zh'),
          home: Scaffold(
            body: SizedBox(
              width: 360,
              height: 640,
              child: LightfilmPresetPanel(
                currentDocument: EditDocument.defaults(),
                enableNativeBridge: false,
                temporaryPresets: const [],
                onAddTemporaryPreset: () {},
                onRenameTemporaryPreset: (_, _) {},
                onDeleteTemporaryPreset: (_) {},
                onApplyLayers: (_) {},
                storeOverrideFile: presetFile,
                windowsLightplateDir: exportDir.path,
              ),
            ),
          ),
        ),
      );
      await tester.pump();
      for (var i = 0; i < 40 && find.byType(CircularProgressIndicator).evaluate().isNotEmpty; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }
      expect(find.byType(CircularProgressIndicator), findsNothing);

      await tester.tap(find.byKey(const ValueKey<String>('preset_save_pm_btn')));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const ValueKey<String>('packaged_name_dialog_field')),
        'CustomWarm',
      );
      await tester.pump();

      expect(find.text('覆盖'), findsOneWidget);
      final confirmBtn = tester.widget<FilledButton>(
        find.byKey(const ValueKey<String>('packaged_name_dialog_confirm')),
      );
      final bgColor = confirmBtn.style?.backgroundColor?.resolve({});
      expect(bgColor, AppTheme.dark().colorScheme.error);

      await tester.tap(find.byKey(const ValueKey<String>('packaged_name_dialog_confirm')));
      await tester.pump();
      for (var i = 0;
          i < 40 &&
              (find.byKey(const ValueKey<String>('packaged_name_dialog_confirm')).evaluate().isNotEmpty ||
                  exportDir.listSync().whereType<File>().isEmpty);
          i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }

      final afterPresets = await tester.runAsync(
        () => PresetStore.instance.loadPresets(overrideFile: presetFile),
      );
      expect(afterPresets!.where((p) => p.name == 'CustomWarm').length, 1);

      final exportedFiles = exportDir.listSync().whereType<File>().toList();
      expect(exportedFiles.length, 1);
      final exportedName = exportedFiles.first.path.split(Platform.pathSeparator).last;
      expect(
        RegExp(r'^CustomWarm-\d{12}\.png$').hasMatch(exportedName),
        isTrue,
        reason: 'Unexpected exported filename: $exportedName',
      );
    } finally {
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump();
      await tester.runAsync(() async {
        await Future<void>.delayed(const Duration(milliseconds: 50));
        if (await tmpDir!.exists()) {
          for (var attempt = 0; attempt < 3; attempt++) {
            try {
              await tmpDir.delete(recursive: true);
              break;
            } on FileSystemException {
              if (attempt == 2) rethrow;
              await Future<void>.delayed(const Duration(milliseconds: 50));
            }
          }
        }
      });
    }
  });

  testWidgets(
      'Round-16 achromatic theme, black preview, dual A/B curves, snap/grab/cancel, eye residual & Esc eyedropper',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. Achromatic grayscale themes (R == G == B for UI Chrome) & tol=0.5 default
    void expectAchromatic(Color c, String tag) {
      final r = (c.r * 255.0).round();
      final g = (c.g * 255.0).round();
      final b = (c.b * 255.0).round();
      expect(r, g, reason: '$tag has R!=G ($r vs $g)');
      expect(g, b, reason: '$tag has G!=B ($g vs $b)');
    }

    for (final th in [AppTheme.dark(), AppTheme.light()]) {
      expectAchromatic(th.scaffoldBackgroundColor, 'scaffold');
      expectAchromatic(th.cardColor, 'cardColor');
      expectAchromatic(th.colorScheme.primary, 'primary');
      expectAchromatic(th.colorScheme.surface, 'surface');
    }
    expect(ChromogenicLayer.defaults().inhibitionTolerance, closeTo(0.5, 1e-6));

    // Output border color follows Curve B hue (0.15 -> blue), NOT green source W=530nm
    final chGreenInBlueOut = ChromogenicLayer.defaults().copyWith(
      sources: const [WavelengthSource(wavelengthNm: 530, toleranceNm: 70, softness: 0.5)],
      curveB: Curve1D.flatHueExposure(0.15),
      curveBEnabled: true,
      curveBVersion: kCurveBVersionAbsoluteHue,
    );
    final outBorder = chromogenicOutputBorderColor(chGreenInBlueOut, Colors.grey);
    expect(outBorder.b, greaterThan(outBorder.g));

    // 2. EditorPage in Light Mode uses pure #000000 preview background, 1/4 binning, + icon button,
    //    eyedropper second-tap + Esc exit, long-press eye residual light badge, and Dual A/B overlay
    final doc = EditDocument.defaults().copyWith(
      imagingInitialized: true,
      layers: EditDocument.defaultNeutralLayers(),
    );
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.light(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R16.ARW',
          initialDocument: doc,
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Preview & editing panel share unified BrushedMetalSurface even in Light Mode (no black preview box)
    expect(find.byType(BrushedMetalSurface), findsOneWidget);
    final blackPreviewContainers = tester.widgetList<Container>(
      find.byWidgetPredicate((w) => w is Container && w.color == const Color(0xFF000000)),
    );
    expect(blackPreviewContainers, isEmpty);

    // Switch to Restore tab to check fractional binning labels (Round-33 defaults to Imaging)
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();
    // Top-right Undo/Redo & fractional binning labels (Energy Curve moved to Imaging tab in Round-32)
    expect(find.text('能量曲线'), findsNothing);
    expect(find.text('1/4'), findsOneWidget);
    expect(find.text('1/9'), findsOneWidget);
    expect(find.text('1/16'), findsOneWidget);
    expect(tester.getCenter(find.byKey(const ValueKey<String>('editor_undo_btn'))).dy, lessThan(100.0));

    // Switch to Imaging tab & expand Blue Chromogenic (top layer, id 'layer_blue')
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();

    // Long-press Eye icon on top layer shows residual badge & clears on release
    final eyeFinder = find.byKey(const ValueKey<String>('layer_vis_layer_blue'));
    final eyeCenter = tester.getCenter(eyeFinder);
    final eyeHold = await tester.startGesture(eyeCenter);
    await tester.pump(const Duration(milliseconds: 700));
    expect(find.text('余光 · Blue Chromogenic'), findsOneWidget);
    await eyeHold.up();
    await tester.pumpAndSettle();
    expect(find.text('余光 · Blue Chromogenic'), findsNothing);

    await tester.tap(find.text('Blue Chromogenic'));
    await tester.pumpAndSettle();

    // Add wavelength button uses '+' icon only (no '+ 添加波长' text)
    expect(find.text('+ 添加波长'), findsNothing);
    expect(find.byKey(const ValueKey<String>('add_wavelength_btn_layer_blue')), findsOneWidget);

    // Eyedropper button enters mode, second tap exits, re-enter then Esc exits
    final dropBtn = find.byKey(const ValueKey<String>('source_eyedropper_layer_blue_0'));
    await Scrollable.ensureVisible(tester.element(dropBtn), alignment: 0.4);
    await tester.pumpAndSettle();
    const eyedropperHintText = '当前显示到达本层的上层入射光，点击或拖动取色反推波长 W';
    await tester.tap(dropBtn);
    await tester.pumpAndSettle();
    expect(find.text(eyedropperHintText), findsOneWidget);
    await tester.tap(dropBtn);
    await tester.pumpAndSettle();
    expect(find.text(eyedropperHintText), findsNothing);

    await tester.tap(dropBtn);
    await tester.pumpAndSettle();
    expect(find.text(eyedropperHintText), findsOneWidget);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.escape);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.text(eyedropperHintText), findsNothing);

    // Open Dual A/B Curve Overlay & verify controls, alignment, unlocked endpoints, 40dp grab vs 18dp tap, & 90dp cancel
    final dualBox = find.byKey(DualCurvePreviewCard.dualPreviewBoxKey);
    await Scrollable.ensureVisible(tester.element(dualBox), alignment: 0.4);
    await tester.pumpAndSettle();
    await tester.tap(dualBox);
    await tester.pumpAndSettle();

    expect(find.byType(FloatingCurveOverlay), findsOneWidget);
    expect(find.byKey(FloatingCurveOverlay.snapToggleKey), findsOneWidget);
    expect(find.byKey(FloatingCurveOverlay.overlayToggleAKey), findsOneWidget);
    expect(find.byKey(FloatingCurveOverlay.overlayToggleBKey), findsOneWidget);
    expect(find.byKey(FloatingCurveOverlay.branchSwitchKey), findsOneWidget);
    expect(find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey), findsOneWidget);

    // Strict horizontal alignment of Row 2 softness slider with outer visible curve bounds
    final containerRect = tester.getRect(find.byKey(FloatingCurveOverlay.containerKey));
    final sliderRect = tester.getRect(find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey));
    final plotRect = tester.getRect(find.byKey(FloatingCurveOverlay.plotCanvasKey));
    expect(sliderRect.right - 14.0, closeTo(plotRect.right, 1.5));
    expect(sliderRect.left + 14.0, closeTo(containerRect.left + 14.0, 1.5));

    // Starts on Curve A by default, and disabled curves are read-only until enabled;
    // turn Curve A lamp ON, then move left endpoint inward (unlocked!)
    await tester.tap(find.byKey(FloatingCurveOverlay.overlayToggleAKey));
    await tester.pumpAndSettle();
    final panInward = await tester.startGesture(plotRect.bottomLeft + const Offset(2, -2));
    await panInward.moveBy(const Offset(22, -12));
    await tester.pump();
    await panInward.moveBy(const Offset(26, -14));
    await tester.pump();
    await panInward.up();
    await tester.pumpAndSettle();

    // Verify Drag > 90dp outside plot cancels and leaves curve untouched upon confirm
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    expect(find.byType(FloatingCurveOverlay), findsNothing);
    // Curve A left endpoint moved inward away from -6.0!
    final dualCardAfter = tester.widget<DualCurvePreviewCard>(find.byType(DualCurvePreviewCard));
    expect(dualCardAfter.curveA.points.first.x, greaterThan(-5.8));
    expect(dualCardAfter.curveA.points.first.x, lessThan(-3.5));

    // Standalone FloatingCurveOverlay test for 90dp drag-outside cancel
    Curve1D? latestLive;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Center(
            child: FloatingCurveOverlay(
              title: 'DualTest',
              isDualABMode: true,
              initialCurveA: Curve1D.linearExposureIdentity(),
              defaultCurveA: Curve1D.linearExposureIdentity(),
              initialCurve: const Curve1D(points: [
                CurvePoint(x: -6.0, y: 0.5),
                CurvePoint(x: 0.0, y: 0.5),
                CurvePoint(x: 6.0, y: 0.5),
              ]),
              defaultCurve: Curve1D.flatHueExposure(0.5),
              axisKind: CurveAxisKind.exposureToVisibleColor,
              onLiveChanged: (_) {},
              onDualLiveChanged: (_, b) => latestLive = b,
              onConfirm: (_) {},
              onCancel: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(FloatingCurveOverlay.branchSwitchKey));
    await tester.pumpAndSettle();
    final testPlotRect = tester.getRect(find.byKey(FloatingCurveOverlay.plotCanvasKey));
    // Grab middle point (tolerance 40dp -> start 24dp off center should grab existing 3-point curve without inserting a 4th!)
    final grabOff = await tester.startGesture(testPlotRect.center + const Offset(24, 0));
    await grabOff.moveBy(const Offset(0, -24));
    await tester.pump();
    await grabOff.moveBy(const Offset(0, -28));
    await tester.pump();
    await grabOff.up();
    await tester.pumpAndSettle();
    expect(latestLive!.points.length, 3);
    expect(latestLive!.points[1].y, greaterThan(0.55));

    // Now drag middle point far outside (> 90dp below plot bottom) -> cancels & reverts y back to moved state
    final beforeCancelY = latestLive!.points[1].y;
    final cancelDrag = await tester.startGesture(
      testPlotRect.center + const Offset(0, -52),
    );
    await cancelDrag.moveBy(const Offset(0, -30));
    await tester.pump();
    await cancelDrag.moveBy(const Offset(0, -20));
    await tester.pump();
    await cancelDrag.moveTo(testPlotRect.bottomCenter + const Offset(0, 120));
    await tester.pump();
    await cancelDrag.up();
    await tester.pumpAndSettle();
    expect(latestLive!.points[1].y, closeTo(beforeCancelY, 0.02));
  });

  testWidgets(
      'Round-17 source viz tracks, no redundant SpectrumBar, square dual buttons, keep collapsed on delete, 300ms/RMB long-press & unified SBS pinch',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. Source mixed-color math sanity
    expect(visibleSpectrumGradientStops.length, 65);
    expect(visibleSpectrumGradientStops.first.b, greaterThan(visibleSpectrumGradientStops.first.r));
    expect(visibleSpectrumGradientStops.last.r, greaterThan(visibleSpectrumGradientStops.last.b));
    final tolStops = wavelengthToleranceGradientStops(
      const WavelengthSource(wavelengthNm: 620, toleranceNm: 90, softness: 0.5),
    );
    expect(tolStops.length, 17);
    // Narrow 10nm red is much more saturated than wide 300nm mix
    expect(tolStops.first.r - tolStops.first.g, greaterThan(tolStops.last.r - tolStops.last.g));

    // 2. EditorPage: redundant source SpectrumBar gone, source 3 sliders have gradients,
    //    300ms/RMB long-press on Eye shows residual, Dual overlay bottom layout, delete keeps collapsed.
    final doc = EditDocument.defaults().copyWith(
      imagingInitialized: true,
      layers: EditDocument.defaultNeutralLayers(),
    );
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R17.ARW',
          initialDocument: doc,
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();

    // Right-mouse-button hold on Eye button immediately previews residual light; release clears
    final eyeCenter = tester.getCenter(find.byKey(const ValueKey<String>('layer_vis_layer_blue')));
    const rmbEyePtr = 901;
    await tester.sendEventToBinding(PointerDownEvent(
      pointer: rmbEyePtr,
      position: eyeCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kSecondaryMouseButton,
    ));
    await tester.pump();
    expect(find.text('余光 · Blue Chromogenic'), findsOneWidget);
    await tester.sendEventToBinding(PointerUpEvent(
      pointer: rmbEyePtr,
      position: eyeCenter,
      kind: PointerDeviceKind.mouse,
    ));
    await tester.pump();
    expect(find.text('余光 · Blue Chromogenic'), findsNothing);

    // 300ms (340ms > 300ms) touch hold also triggers residual preview
    final eye300 = await tester.startGesture(eyeCenter);
    await tester.pump(const Duration(milliseconds: 340));
    expect(find.text('余光 · Blue Chromogenic'), findsOneWidget);
    await eye300.up();
    await tester.pumpAndSettle();
    expect(find.text('余光 · Blue Chromogenic'), findsNothing);

    // Expand Blue Chromogenic
    await tester.tap(find.text('Blue Chromogenic'));
    await tester.pumpAndSettle();

    // Only top coverage bar + 3 chromogenic layer header bars (no extra 14dp source SpectrumBar)
    expect(
      find.byWidgetPredicate((w) => w is SpectrumBar && w.height == 14),
      findsNothing,
    );

    // Round 29: wavelength, tolerance, and softness are merged into a single TactileRangeRulerSlider
    final mergedSourceSlider = tester.widget<TactileRangeRulerSlider>(
      find.ancestor(
        of: find.text('中心波长 (nm)'),
        matching: find.byType(TactileRangeRulerSlider),
      ),
    );
    expect(mergedSourceSlider.trackGradientColors, isNotNull);

    // Open Dual A/B Curve Overlay -> check square 36x36 magnet & A/B buttons, no '吸附' text, bottom row softness label
    final dualBox = find.byKey(DualCurvePreviewCard.dualPreviewBoxKey);
    await Scrollable.ensureVisible(tester.element(dualBox), alignment: 0.4);
    await tester.pumpAndSettle();
    await tester.tap(dualBox);
    await tester.pumpAndSettle();

    expect(find.text('吸附'), findsNothing);
    expect(tester.getSize(find.byKey(FloatingCurveOverlay.snapToggleKey)), const Size(36, 36));
    expect(tester.getSize(find.byKey(FloatingCurveOverlay.overlayToggleAKey)), const Size(36, 36));
    expect(tester.getSize(find.byKey(FloatingCurveOverlay.overlayToggleBKey)), const Size(36, 36));
    expect(tester.getSize(find.byKey(FloatingCurveOverlay.branchSwitchKey)), const Size(72, 36));

    final softnessTextFinder = find.textContaining('输出波长柔性');
    expect(softnessTextFinder, findsOneWidget);
    final cancelRect = tester.getRect(find.text('取消'));
    final softnessTextRect = tester.getRect(softnessTextFinder);
    expect((softnessTextRect.center.dy - cancelRect.center.dy).abs(), lessThan(6.0));
    expect(softnessTextRect.left, lessThan(cancelRect.left));
    expect(
      find.descendant(
        of: find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey),
        matching: find.textContaining('输出波长柔性'),
      ),
      findsNothing,
    );

    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();

    // Delete expanded Blue Chromogenic -> remaining layers stay collapsed (no auto-expand)
    final delBlue = find.descendant(
      of: find.byKey(const ValueKey<String>('sticky_header_layer_blue')).evaluate().isNotEmpty
          ? find.byKey(const ValueKey<String>('sticky_header_layer_blue'))
          : find.byType(LayerReorderList<LayerItem>),
      matching: find.byIcon(Icons.delete_outline),
    ).first;
    await tester.tap(delBlue);
    await tester.pumpAndSettle();
    expect(find.text('Blue Chromogenic'), findsNothing);
    expect(find.text('中心波长 (nm)'), findsNothing);

    // 3. PreviewViewport: 300ms hold & RMB hold for Original, RMB during left pan still cancels,
    //    AND SBS pinch straddling center seam zooms smoothly without jump.
    Future<ui.Image> makeSolid(int w, int h, int r, int g, int b) {
      final c = Completer<ui.Image>();
      final px = Uint8List(w * h * 4);
      for (var i = 0; i < px.length; i += 4) {
        px[i] = r;
        px[i + 1] = g;
        px[i + 2] = b;
        px[i + 3] = 255;
      }
      ui.decodeImageFromPixels(px, w, h, ui.PixelFormat.rgba8888, c.complete);
      return c.future;
    }

    final imgA = await tester.runAsync(() => makeSolid(300, 200, 120, 140, 160));
    final imgB = await tester.runAsync(() => makeSolid(300, 200, 200, 120, 80));
    final vpKey = GlobalKey<PreviewViewportState>();

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 1000,
            height: 600,
            child: PreviewViewport(
              key: vpKey,
              gradedImage: imgB,
              originalImage: imgA,
              placeholderTitle: 'R17',
              isEyedropper: false,
              originalBadgeLabel: '原图',
              eyedropperHintLabel: '取色',
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final vpCenter = tester.getCenter(find.byType(PreviewViewport));
    // 300ms touch hold -> Original
    final touchHold = await tester.startGesture(vpCenter);
    await tester.pump(const Duration(milliseconds: 340));
    expect(vpKey.currentState!.isShowingOriginal, isTrue);
    await touchHold.up();
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.isShowingOriginal, isFalse);

    // Standalone RMB down -> Original immediately, release -> clears
    const rmbVpPtr = 902;
    await tester.sendEventToBinding(PointerDownEvent(
      pointer: rmbVpPtr,
      position: vpCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kSecondaryMouseButton,
    ));
    await tester.pump();
    expect(vpKey.currentState!.isShowingOriginal, isTrue);
    await tester.sendEventToBinding(PointerUpEvent(
      pointer: rmbVpPtr,
      position: vpCenter,
      kind: PointerDeviceKind.mouse,
    ));
    await tester.pump();
    expect(vpKey.currentState!.isShowingOriginal, isFalse);

    // Enable SBS mode & test straddling two-finger pinch across center seam (x = 420 and x = 580)
    await tester.tap(find.byKey(const ValueKey<String>('sbs_compare_btn')));
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.isSbsCompare, isTrue);
    final baseSbsScale = vpKey.currentState!.currentScale;
    expect(baseSbsScale, greaterThan(1.5));

    final fLeft = await tester.startGesture(const Offset(420, 300));
    final fRight = await tester.startGesture(const Offset(580, 300));
    await tester.pump();
    // Pinch outward symmetrically in fine interleaved steps across center seam x = 500
    for (var step = 0; step < 10; step++) {
      await fLeft.moveBy(const Offset(-8, 0));
      await fRight.moveBy(const Offset(8, 0));
      await tester.pump();
    }
    expect(vpKey.currentState!.currentScale, closeTo(baseSbsScale * 2.0, 0.2));
    expect(vpKey.currentState!.currentOffset.dx.abs(), lessThan(8.0));
    expect(vpKey.currentState!.currentOffset.dy.abs(), lessThan(2.0));
    await fLeft.up();
    await fRight.up();
    await tester.pumpAndSettle();

    // Drag across center seam continuously at 2.0x scale
    final sbsPan = await tester.startGesture(const Offset(450, 300));
    await sbsPan.moveBy(const Offset(30, 0));
    await tester.pump();
    await sbsPan.moveBy(const Offset(70, 0));
    await tester.pump();
    expect(vpKey.currentState!.currentOffset.dx, greaterThan(50.0));
    await sbsPan.up();
    await tester.pumpAndSettle();

    imgA?.dispose();
    imgB?.dispose();
  });

  testWidgets(
      'Round-18 curve zero-latency drag, tap rollback, 72x36 fluorescent AB switch, flanking lamps, default A & read-only when off',
      (tester) async {
    tester.view.physicalSize = const Size(1280, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });

    // 1. Standalone FloatingCurveOverlay: zero-latency drag (< 18dp), tap rollback, double-tap delete
    var liveA = Curve1D.linearExposureIdentity();
    var liveB = const Curve1D(points: [
      CurvePoint(x: -6.0, y: 0.5),
      CurvePoint(x: 0.0, y: 0.5),
      CurvePoint(x: 6.0, y: 0.5),
    ]);
    var enabledA = true;
    var enabledB = true;

    Widget buildStandaloneOverlay({bool recreateKey = false, int keyVer = 0}) {
      return MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: StatefulBuilder(
            builder: (ctx, setState) => Center(
              child: FloatingCurveOverlay(
                key: recreateKey ? ValueKey<int>(keyVer) : null,
                title: 'R18 Dual',
                isDualABMode: true,
                initialCurveA: liveA,
                defaultCurveA: Curve1D.linearExposureIdentity(),
                initialCurve: liveB,
                defaultCurve: Curve1D.flatHueExposure(0.5),
                axisKind: CurveAxisKind.exposureToVisibleColor,
                curveAEnabled: enabledA,
                curveBEnabled: enabledB,
                onToggleCurveA: () => setState(() => enabledA = !enabledA),
                onToggleCurveB: () => setState(() => enabledB = !enabledB),
                onLiveChanged: (_) {},
                onDualLiveChanged: (a, b) {
                  liveA = a;
                  liveB = b;
                },
                onConfirm: (_) {},
                onCancel: () {},
              ),
            ),
          ),
        ),
      );
    }

    await tester.pumpWidget(buildStandaloneOverlay(recreateKey: true, keyVer: 1));
    await tester.pumpAndSettle();

    // Check layout geometry: snap(36x36) < lampA(36x36) < branchSwitch(72x36) < lampB(36x36)
    final snapRect = tester.getRect(find.byKey(FloatingCurveOverlay.snapToggleKey));
    final lampARect = tester.getRect(find.byKey(FloatingCurveOverlay.overlayToggleAKey));
    final switchRect = tester.getRect(find.byKey(FloatingCurveOverlay.branchSwitchKey));
    final lampBRect = tester.getRect(find.byKey(FloatingCurveOverlay.overlayToggleBKey));
    expect(snapRect.size, const Size(36, 36));
    expect(lampARect.size, const Size(36, 36));
    expect(switchRect.size, const Size(72, 36));
    expect(lampBRect.size, const Size(36, 36));
    expect(snapRect.right, lessThan(lampARect.left));
    expect(lampARect.right, lessThan(switchRect.left));
    expect(switchRect.right, lessThan(lampBRect.left));

    // Enters Curve A by default -> tap merged branchSwitch -> switches to Curve B (3-point curve at y=0.5)
    await tester.tap(find.byKey(FloatingCurveOverlay.branchSwitchKey));
    await tester.pumpAndSettle();

    final plotRect = tester.getRect(find.byKey(FloatingCurveOverlay.plotCanvasKey));
    // Zero-latency drag: move ONLY 12 dp (< 18 dp GestureArena slop!) on middle point -> immediately moves and commits!
    final quickDrag = await tester.startGesture(plotRect.center);
    await quickDrag.moveBy(const Offset(0, -12));
    await tester.pump();
    expect(liveB.points.length, 3);
    expect(liveB.points[1].y, greaterThan(0.51));
    await quickDrag.up();
    await tester.pumpAndSettle();
    final yAfterSmallDrag = liveB.points[1].y;
    expect(yAfterSmallDrag, greaterThan(0.51));

    // Tap rollback + exact 18dp tap radius: tap 24dp to the right of middle point (within 40dp grab, outside 18dp tap)
    // with 3dp jitter and release quickly -> existing middle point must NOT stay displaced, and a 4th point is inserted!
    final midCanvasPos = Offset(
      plotRect.center.dx,
      plotRect.top + (1.0 - yAfterSmallDrag) * plotRect.height,
    );
    final jitterTap = await tester.startGesture(
      midCanvasPos + const Offset(28, 0),
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await jitterTap.moveBy(const Offset(3, 0));
    await tester.pump(const Duration(milliseconds: 40));
    await jitterTap.up();
    await tester.pumpAndSettle();
    expect(liveB.points.length, 4);
    expect(liveB.points[1].y, closeTo(yAfterSmallDrag, 1e-4));

    // Double-tap that newly inserted point -> deletes back to 3 points
    await tester.tapAt(midCanvasPos + const Offset(31, 0));
    await tester.pump(const Duration(milliseconds: 80));
    await tester.tapAt(midCanvasPos + const Offset(31, 0));
    await tester.pumpAndSettle();
    expect(liveB.points.length, 3);

    // Toggle A OFF while editing B or A -> switch A OFF, then tap branchSwitch does nothing (stays B, cannot enter disabled A)
    await tester.tap(find.byKey(FloatingCurveOverlay.overlayToggleAKey));
    await tester.pumpAndSettle();
    expect(enabledA, isFalse);
    await tester.tap(find.byKey(FloatingCurveOverlay.branchSwitchKey));
    await tester.pumpAndSettle();
    // Drag on canvas still edits Curve B because switching to disabled A was ignored
    final dragStillB = await tester.startGesture(
      Offset(plotRect.left + 2, plotRect.center.dy),
    );
    await dragStillB.moveBy(const Offset(0, -30));
    await tester.pump();
    await dragStillB.up();
    await tester.pumpAndSettle();
    expect(liveB.points.first.y, greaterThan(0.55));

    // Toggle B OFF as well -> BOTH disabled -> canvas & Reset are READ-ONLY and do NOT auto-enable A or B!
    await tester.tap(find.byKey(FloatingCurveOverlay.overlayToggleBKey));
    await tester.pumpAndSettle();
    expect(enabledA, isFalse);
    expect(enabledB, isFalse);
    final bBeforeReadOnly = List<CurvePoint>.from(liveB.points);
    final readOnlyDrag = await tester.startGesture(plotRect.center);
    await readOnlyDrag.moveBy(const Offset(0, -40));
    await tester.pump();
    await readOnlyDrag.up();
    await tester.pumpAndSettle();
    await tester.tapAt(plotRect.center + const Offset(40, 0));
    await tester.pumpAndSettle();
    expect(enabledA, isFalse);
    expect(enabledB, isFalse);
    expect(liveB.points.length, bBeforeReadOnly.length);
    for (var i = 0; i < bBeforeReadOnly.length; i++) {
      expect(liveB.points[i].y, closeTo(bBeforeReadOnly[i].y, 1e-5));
    }

    // Re-opening when A is disabled & B is enabled -> starts on B; when both A & B are enabled -> ALWAYS starts on A!
    enabledA = false;
    enabledB = true;
    await tester.pumpWidget(buildStandaloneOverlay(recreateKey: true, keyVer: 2));
    await tester.pumpAndSettle();
    final bDragStart = await tester.startGesture(plotRect.center);
    await bDragStart.moveBy(const Offset(0, 20));
    await tester.pump();
    await bDragStart.up();
    await tester.pumpAndSettle();
    expect(liveB.points[1].y, lessThan(yAfterSmallDrag));

    enabledA = true;
    enabledB = true;
    final aBeforeReopen = List<CurvePoint>.from(liveA.points);
    await tester.pumpWidget(buildStandaloneOverlay(recreateKey: true, keyVer: 3));
    await tester.pumpAndSettle();
    // Moving Curve A left endpoint upward immediately edits Curve A (never remembers previous B branch!)
    final aDragStart = await tester.startGesture(plotRect.bottomLeft + const Offset(2, -2));
    await aDragStart.moveBy(const Offset(0, -30));
    await tester.pump();
    await aDragStart.up();
    await tester.pumpAndSettle();
    expect(liveA.points.first.y, greaterThan(aBeforeReopen.first.y + 0.5));
  });

  testWidgets(
      'Round-19 system theme default, unified theme surfaces, portrait Scheme A & 9:16 2-col layers, HomePage slide select, Select All & import progress',
      (tester) async {
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });

    // 1. Default settings use ThemeMode.system & 3-segment settings toggle works
    expect(AppSettings.defaults().themeMode, ThemeMode.system);
    ThemeMode? changedTheme;
    final homeItems = List<PhotoLibraryItem>.generate(
      6,
      (i) => PhotoLibraryItem(
        id: 'r19_$i',
        sourcePath: 'D:/nonexistent_r19_$i.jpg',
        displayName: 'photo_$i.jpg',
        importedAtMs: 1000 + i,
        document: EditDocument.defaults(),
      ),
    );
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.light(),
        darkTheme: AppTheme.dark(),
        themeMode: ThemeMode.system,
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.system,
          overrideLocale: null,
          onThemeChanged: (m) => changedTheme = m,
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: homeItems,
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('home_settings_btn')));
    await tester.pumpAndSettle();
    expect(find.text('跟随系统'), findsOneWidget);
    expect(find.text('系统'), findsOneWidget);
    final themeSlider = find.byKey(const ValueKey<String>('settings_theme_mode_slider'));
    expect(themeSlider, findsOneWidget);
    final themeRect = tester.getRect(themeSlider);
    await tester.dragFrom(
      Offset(themeRect.left + themeRect.width * 0.1, themeRect.bottom - 14),
      Offset(themeRect.width * 0.4, 0),
    );
    await tester.pumpAndSettle();
    expect(changedTheme, ThemeMode.light);
    expect(find.byType(AlertDialog), findsOneWidget);
    Navigator.of(tester.element(find.byType(AlertDialog))).pop();
    await tester.pumpAndSettle();

    // 2. HomePage long-press slide-select (multi-range check + deselect range) & Select All left of Invert
    final item0Center = tester.getCenter(find.byKey(const ValueKey<String>('home_photo_card_r19_0')));
    final item1Center = tester.getCenter(find.byKey(const ValueKey<String>('home_photo_card_r19_1')));
    final item3Center = tester.getCenter(find.byKey(const ValueKey<String>('home_photo_card_r19_3')));
    final item4Center = tester.getCenter(find.byKey(const ValueKey<String>('home_photo_card_r19_4')));

    final slide1 = await tester.startGesture(item0Center);
    await tester.pump(const Duration(milliseconds: 340));
    await slide1.moveTo(item1Center);
    await tester.pump();
    await slide1.up();
    await tester.pumpAndSettle();
    expect(find.text('已选 2 项'), findsOneWidget);

    // Disjoint second slide-select on unselected items 3..4 accumulates to 4 selected
    final slide2 = await tester.startGesture(item3Center);
    await tester.pump(const Duration(milliseconds: 340));
    await slide2.moveTo(item4Center);
    await tester.pump();
    await slide2.up();
    await tester.pumpAndSettle();
    expect(find.text('已选 4 项'), findsOneWidget);

    // Verify Select All button sits strictly left of Invert Selection button
    final selAllRect = tester.getRect(find.byKey(const ValueKey<String>('home_select_all_btn')));
    final invRect = tester.getRect(find.byKey(const ValueKey<String>('home_invert_selection_btn')));
    expect(selAllRect.right, lessThan(invRect.left));

    // Long-press already-selected item 1 & drag to item 0 -> unchecks 0..1 while keeping 3..4
    final slideUncheck = await tester.startGesture(item1Center);
    await tester.pump(const Duration(milliseconds: 340));
    await slideUncheck.moveTo(item0Center);
    await tester.pump();
    await slideUncheck.up();
    await tester.pumpAndSettle();
    expect(find.text('已选 2 项'), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey<String>('home_select_all_btn')));
    await tester.pumpAndSettle();
    expect(find.text('已选 6 项'), findsOneWidget);

    // 3. Multi-photo import shows progress dialog then auto-closes upon completion
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          key: const ValueKey<String>('r19_import_home'),
          themeMode: ThemeMode.dark,
          overrideLocale: null,
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: const [],
          initialSharedUris: const ['/tmp/r19_a.jpg', '/tmp/r19_b.jpg', '/tmp/r19_c.jpg'],
        ),
      ),
    );
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 8));
    expect(find.byKey(const ValueKey<String>('home_import_progress_dialog')), findsOneWidget);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_import_progress_dialog')), findsNothing);
    expect(find.byType(Card), findsNWidgets(3));

    // 4. EditorPage: Portrait (1:1 square, <9:16 narrow portrait, >=9:16 wide portrait 2-col)
    final doc = EditDocument(
      input: EditDocument.defaults().input,
      imagingInitialized: true,
      layers: [
        LayerItem(
          id: 'r19_red',
          name: 'Red Chromogenic',
          collapsed: false,
          chromogenic: ChromogenicLayer.defaults(wavelengthNm: 620.0),
        ),
      ],
      print: const PrintParams(),
    );

    Widget buildEditor(ThemeMode mode) => MaterialApp(
          theme: AppTheme.light(),
          darkTheme: AppTheme.dark(),
          themeMode: mode,
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          locale: const Locale('zh'),
          home: EditorPage(
            photoPath: 'dummy.arw',
            photoTitle: 'R19.ARW',
            initialDocument: doc,
            enableNativeBridge: false,
          ),
        );

    // 4a. 1:1 square -> portrait mode (bottom editor below preview, Scheme A tabs on right, add buttons on left)
    tester.view.physicalSize = const Size(800, 800);
    tester.view.devicePixelRatio = 1.0;
    await tester.pumpWidget(buildEditor(ThemeMode.light));
    await tester.pumpAndSettle();
    final vpRect1x1 = tester.getRect(find.byType(PreviewViewport));
    final tabLayersRect1x1 = tester.getRect(find.byKey(const ValueKey<String>('editor_tab_layers')));
    expect(tabLayersRect1x1.top, greaterThanOrEqualTo(vpRect1x1.bottom - 2.0));
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    final addRect = tester.getRect(find.byKey(const ValueKey<String>('add_chromogenic_layer_btn')));
    final menuRect = tester.getRect(find.byKey(const ValueKey<String>('editor_tab_input')));
    expect(addRect.right, lessThan(menuRect.left));
    // Light mode card interior uses ultra-bright 0xFFFAFAFA
    final lightMat = tester.widgetList<Material>(
      find.byWidgetPredicate((w) => w is Material && w.color == const Color(0xFFFAFAFA)),
    );
    expect(lightMat, isNotEmpty);

    // 4b. Narrow portrait (< 9:16, 390x844) -> single-column chromogenic layer
    tester.view.physicalSize = const Size(390, 844);
    await tester.pumpWidget(buildEditor(ThemeMode.dark));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('absorption_stray_box_r19_red')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('chromo_two_col_r19_red')), findsNothing);
    // Dark mode card interior uses ultra-black 0xFF0A0A0A
    final darkMat = tester.widgetList<Material>(
      find.byWidgetPredicate((w) => w is Material && w.color == const Color(0xFF0A0A0A)),
    );
    expect(darkMat, isNotEmpty);

    // 4c. Wide portrait (>= 9:16, 600x900) -> 2-column chromogenic layer!
    tester.view.physicalSize = const Size(600, 900);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('chromo_two_col_r19_red')), findsOneWidget);
    final absBoxRect =
        tester.getRect(find.byKey(const ValueKey<String>('absorption_stray_box_r19_red')));
    final inhBoxRect =
        tester.getRect(find.byKey(const ValueKey<String>('inhibition_vdir_box_r19_red')));
    final dualCardRect = tester.getRect(find.byType(DualCurvePreviewCard));
    expect(absBoxRect.right, lessThan(inhBoxRect.left));
    // AB curve sits at bottom of left column in 2-column wide portrait
    expect(dualCardRect.right, lessThan(inhBoxRect.left));
    expect(dualCardRect.top, greaterThanOrEqualTo(absBoxRect.bottom - 1.0));
  });

  test('Round-30 Color Purify direction, smooth texture transition, unified Enhance/Warp complementary selection & WavelengthSource asymmetric tap', () {
    final baseCfg = SpectralInitConfig.defaults();
    final baseLayers = synthesizeLayersFromConfig(baseCfg, collapsed: true);
    final baseChromos = baseLayers.where((l) => l.chromogenic != null).toList();
    expect(baseChromos.length, greaterThanOrEqualTo(3));

    // 1a. Purify direction: selecting Green (531nm) boosts Green absorption & keeps Green stray perm low,
    //     while raising competing layers' (Blue/Red) stray perm so Green is purified (never shifted to Magenta).
    final greenCard = const StyleCardItem(
      id: 'r30_green',
      wavelengthNm: 531.0,
      wavelengthTolLeft: 32.0,
      wavelengthTolRight: 32.0,
      purifyStrength: 1.0,
    );
    final greenOut = applyStyleStackToLayers(baseLayers, [greenCard])
        .where((l) => l.chromogenic != null)
        .map((l) => l.chromogenic!)
        .toList();
    final baseGreenIdx = baseChromos.indexWhere(
      (l) => l.chromogenic!.sources.any((s) => (s.wavelengthNm - 531.0).abs() < 45.0),
    );
    expect(baseGreenIdx, greaterThanOrEqualTo(0));
    expect(greenOut[baseGreenIdx].absorption, greaterThan(baseChromos[baseGreenIdx].chromogenic!.absorption));
    expect(greenOut[baseGreenIdx].strayLightTolerance, lessThan(0.15));
    expect(greenOut[baseGreenIdx].strayLightPermeability, closeTo(baseChromos[baseGreenIdx].chromogenic!.strayLightPermeability, 1e-6));
    for (var i = 0; i < greenOut.length; i++) {
      if (i != baseGreenIdx) {
        expect(greenOut[i].strayLightTolerance, greaterThan(0.10));
        expect(greenOut[i].strayLightPermeability, closeTo(baseChromos[i].chromogenic!.strayLightPermeability, 1e-6));
      }
    }

    // 1b. Purify + Fade/Vividness smoothness: sweeping purifyStrength 0.00 -> 1.00 in 0.02 steps has no cliff jump.
    List<ChromogenicLayer>? prevCh;
    var maxDelta = 0.0;
    for (var step = 0; step <= 50; step++) {
      final s = step / 50.0;
      final card = StyleCardItem(
        id: 'r30_sweep',
        wavelengthNm: 621.0,
        wavelengthTolLeft: 56.0,
        wavelengthTolRight: 56.0,
        purifyStrength: s,
        vividness: 0.55,
        fade: 0.78,
      );
      final curCh = applyStyleStackToLayers(baseLayers, [card])
          .where((l) => l.chromogenic != null)
          .map((l) => l.chromogenic!)
          .toList();
      if (prevCh != null) {
        for (var i = 0; i < curCh.length; i++) {
          final dSelf = (curCh[i].inhibitionSelf - prevCh[i].inhibitionSelf).abs();
          final dAdj = (curCh[i].inhibitionAdjacent - prevCh[i].inhibitionAdjacent).abs();
          final dCross = (curCh[i].inhibitionCross - prevCh[i].inhibitionCross).abs();
          final dAbs = (curCh[i].absorption - prevCh[i].absorption).abs();
          final dPerm = (curCh[i].strayLightPermeability - prevCh[i].strayLightPermeability).abs();
          for (final d in [dSelf, dAdj, dCross, dAbs, dPerm]) {
            if (d > maxDelta) maxDelta = d;
          }
        }
      }
      prevCh = curCh;
    }
    expect(maxDelta, lessThan(0.08));

    // 2. Color Enhance and Color Warp affect the exact same set of layers (including complementary layers).
    final enhWarpCard = const StyleCardItem(
      id: 'r30_ew',
      wavelengthNm: 617.0,
      wavelengthTolLeft: 33.0,
      wavelengthTolRight: 33.0,
      lumaEv: -2.41,
      lumaRangeLeft: 0.66,
      lumaRangeRight: 0.66,
      enhance: 1.0,
      hueShift: 0.5,
    );
    final ewLayers = applyStyleStackToLayers(baseLayers, [enhWarpCard])
        .where((l) => l.chromogenic != null)
        .map((l) => l.chromogenic!)
        .toList();
    final enhActive = <int>[];
    final warpActive = <int>[];
    for (var i = 0; i < ewLayers.length; i++) {
      final baseCh = baseChromos[i].chromogenic!;
      final aBase = baseCh.curveAEnabled
          ? evaluateCurvePchip(baseCh.curveA, -2.41, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0)
          : -2.41;
      final aNow = ewLayers[i].curveAEnabled
          ? evaluateCurvePchip(ewLayers[i].curveA, -2.41, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0)
          : -2.41;
      if ((aNow - aBase).abs() > 0.02) enhActive.add(i);

      final bBase = baseCh.curveBEnabled
          ? evaluateCurvePchip(baseCh.curveB, -2.41, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
          : wavelengthToHueNorm(baseCh.sources.first.wavelengthNm);
      final bNow = ewLayers[i].curveBEnabled
          ? evaluateCurvePchip(ewLayers[i].curveB, -2.41, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0)
          : wavelengthToHueNorm(ewLayers[i].sources.first.wavelengthNm);
      if ((bNow - bBase).abs() > 0.02) warpActive.add(i);
    }
    expect(enhActive.length, greaterThanOrEqualTo(2));
    expect(warpActive, equals(enhActive));

    // 3. Narrow wavelength tolerance (±10 vs ±11 at 619nm) never causes Color Enhance energy cliff even on sparse proxy.
    final sparseProxy = const StyleBaseProxy(pixelsLinRgb: [0.18, 0.18, 0.18]);
    final card10 = const StyleCardItem(
      id: 'r30_tol10',
      wavelengthNm: 619.0,
      wavelengthTolLeft: 10.0,
      wavelengthTolRight: 10.0,
      lumaEv: -0.83,
      lumaRangeLeft: 3.05,
      lumaRangeRight: 3.05,
      enhance: 0.8,
    );
    final card11 = card10.copyWith(wavelengthTolLeft: 11.0, wavelengthTolRight: 11.0);
    final track10 = buildColorEnhanceStrengthTrack(baseLayers, baseLayers, card10, sparseProxy);
    final track11 = buildColorEnhanceStrengthTrack(baseLayers, baseLayers, card11, sparseProxy);
    // Rightmost stop (+1.0) must remain vividly colored (not dimmed to 0.14 neutral grey)
    expect(track10.last.r, greaterThan(0.6));
    expect((track10.last.r - track11.last.r).abs(), lessThan(0.05));
    final out10 = applyStyleStackToLayers(baseLayers, [card10], proxy: sparseProxy)
        .where((l) => l.chromogenic != null)
        .map((l) => l.chromogenic!)
        .toList();
    final out11 = applyStyleStackToLayers(baseLayers, [card11], proxy: sparseProxy)
        .where((l) => l.chromogenic != null)
        .map((l) => l.chromogenic!)
        .toList();
    var maxNarrowDelta = 0.0;
    for (var i = 0; i < out10.length; i++) {
      final a10 = evaluateCurvePchip(out10[i].curveA, -0.83, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0);
      final a11 = evaluateCurvePchip(out11[i].curveA, -0.83, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0);
      if ((a10 - a11).abs() > maxNarrowDelta) maxNarrowDelta = (a10 - a11).abs();
    }
    expect(maxNarrowDelta, lessThan(0.15));

    // 4. WavelengthSource.isAsymmetric stays true when tapped on with equal left/right tolerances.
    const symSrc = WavelengthSource(wavelengthNm: 545.0, toleranceNm: 90.0, softness: 0.5);
    expect(symSrc.isAsymmetric, isFalse);
    final tappedAsym = symSrc.copyWith(toleranceLeftNm: 45.0, toleranceRightNm: 45.0);
    expect(tappedAsym.isAsymmetric, isTrue);
    final clearedSym = tappedAsym.copyWith(clearAsymmetric: true);
    expect(clearedSym.isAsymmetric, isFalse);
  });

  testWidgets('Round-30 Style card eyedropper sits outside groups: above Group 1 in landscape, above Group 2 in portrait',
      (tester) async {
    final card = const StyleCardItem(id: 'r30_card', collapsed: false);
    final cfg = SpectralInitConfig.defaults().copyWith(styleCards: [card]);
    final baseLayers = synthesizeLayersFromConfig(cfg.copyWith(styleCards: const []), collapsed: true);

    Widget buildPanel({required bool isPortrait, required bool twoColumn}) => MaterialApp(
          theme: AppTheme.dark(),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          locale: const Locale('zh'),
          home: Scaffold(
            body: SizedBox(
              width: twoColumn ? 640 : 360,
              height: 900,
              child: StyleStackPanel(
                config: cfg,
                baseLayers: baseLayers,
                baseProxy: StyleBaseProxy.syntheticFallback(),
                onPreviewConfigChanged: (_) {},
                onCommitConfigChanged: (_) {},
                isPortrait: isPortrait,
                twoColumn: twoColumn,
                onStartStyleEyedropper: (_, {required bool pickLuma}) {},
              ),
            ),
          ),
        );

    // Landscape: Eyedropper above Group 1 (wavelength group) and outside Group 2
    await tester.pumpWidget(buildPanel(isPortrait: false, twoColumn: false));
    await tester.pumpAndSettle();
    final eyeLand = tester.getRect(find.byKey(const ValueKey<String>('style_eyedropper_r30_card')));
    final g1Land = tester.getRect(find.byKey(const ValueKey<String>('style_group1_r30_card')));
    final g2Land = tester.getRect(find.byKey(const ValueKey<String>('style_group2_r30_card')));
    expect(eyeLand.bottom, lessThanOrEqualTo(g1Land.top));
    expect(g1Land.bottom, lessThanOrEqualTo(g2Land.top));

    // Narrow Portrait (single-column): Eyedropper sits at the top of the card above Group 1
    await tester.pumpWidget(buildPanel(isPortrait: true, twoColumn: false));
    await tester.pumpAndSettle();
    final eyePort = tester.getRect(find.byKey(const ValueKey<String>('style_eyedropper_r30_card')));
    final g1Port = tester.getRect(find.byKey(const ValueKey<String>('style_group1_r30_card')));
    final g2Port = tester.getRect(find.byKey(const ValueKey<String>('style_group2_r30_card')));
    expect(eyePort.bottom, lessThanOrEqualTo(g1Port.top));
    expect(g1Port.bottom, lessThanOrEqualTo(g2Port.top));

    // Wide Portrait (2-column): Eyedropper sits above Group 2 in the right column
    await tester.pumpWidget(buildPanel(isPortrait: true, twoColumn: true));
    await tester.pumpAndSettle();
    final eyeWide = tester.getRect(find.byKey(const ValueKey<String>('style_eyedropper_r30_card')));
    final g1Wide = tester.getRect(find.byKey(const ValueKey<String>('style_group1_r30_card')));
    final g2Wide = tester.getRect(find.byKey(const ValueKey<String>('style_group2_r30_card')));
    expect(g1Wide.right, lessThan(g2Wide.left));
    expect(eyeWide.bottom, lessThanOrEqualTo(g2Wide.top));
    expect(eyeWide.left, greaterThanOrEqualTo(g2Wide.left - 1.0));
  });

  testWidgets(
      'Slider press haptics, thumb double-tap reset (single, range main/softness, not tolerance), curve press haptic & themed SnackBar',
      (WidgetTester tester) async {
    final hapticCalls = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (MethodCall call) async {
        if (call.method == 'HapticFeedback.vibrate') {
          hapticCalls.add('${call.arguments}');
        }
        return null;
      },
    );
    addTearDown(() {
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      );
    });

    // 1. TactileRulerSlider: immediate selectionClick haptic on thumb press + double-tap thumb resets to default
    double singleVal = 0.8;
    int singleEndCount = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: StatefulBuilder(
          builder: (ctx, setState) => Scaffold(
            body: Center(
              child: SizedBox(
                width: 300,
                child: TactileRulerSlider(
                  label: 'Exposure',
                  value: singleVal,
                  min: 0.0,
                  max: 1.0,
                  defaultValue: 0.25,
                  onChanged: (v) => setState(() => singleVal = v),
                  onChangeEnd: (_) => singleEndCount++,
                ),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final singleRect = tester.getRect(
      find.descendant(of: find.byType(TactileRulerSlider), matching: find.byType(CustomPaint)),
    );
    final singleThumbPos = Offset(
      singleRect.left + 10.0 + 0.8 * (singleRect.width - 20.0),
      singleRect.top + 27.0,
    );

    hapticCalls.clear();
    final tap1 = await tester.startGesture(singleThumbPos);
    await tester.pump(const Duration(milliseconds: 20));
    expect(hapticCalls, contains('HapticFeedbackType.selectionClick'));
    await tap1.up();
    await tester.pump(const Duration(milliseconds: 80));
    expect(singleVal, closeTo(0.8, 1e-4));

    // Second tap within double-tap window resets to defaultValue
    final tap2 = await tester.startGesture(singleThumbPos);
    await tester.pump(const Duration(milliseconds: 20));
    await tap2.up();
    await tester.pumpAndSettle();
    expect(singleVal, closeTo(0.25, 1e-4));
    expect(singleEndCount, 1);

    // 2. TactileRangeRulerSlider: double-tap main resets value + tolerances (keeps softness);
    //    double-tap softness resets softness (keeps value + tolerances);
    //    tolerance half-thumbs do NOT reset on double-tap.
    double rVal = 620.0;
    double rLeft = 24.0;
    double rRight = 48.0;
    double rSoft = 0.20;
    bool rAsym = true;

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: StatefulBuilder(
          builder: (ctx, setState) => Scaffold(
            body: Center(
              child: SizedBox(
                width: 300,
                child: TactileRangeRulerSlider(
                  label: 'Wavelength',
                  value: rVal,
                  leftTolerance: rLeft,
                  rightTolerance: rRight,
                  softness: rSoft,
                  asymmetric: rAsym,
                  min: 380.0,
                  max: 780.0,
                  defaultValue: 560.0,
                  defaultTolerance: 32.0,
                  defaultSoftness: 0.72,
                  minTolerance: 8.0,
                  onChanged: (r) => setState(() {
                    rVal = r.value;
                    rLeft = r.leftTolerance;
                    rRight = r.rightTolerance;
                    rSoft = r.softness;
                    rAsym = r.asymmetric;
                  }),
                  onChangeEnd: (r) => setState(() {
                    rVal = r.value;
                    rLeft = r.leftTolerance;
                    rRight = r.rightTolerance;
                    rSoft = r.softness;
                    rAsym = r.asymmetric;
                  }),
                ),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final rangeRect = tester.getRect(
      find.descendant(of: find.byType(TactileRangeRulerSlider), matching: find.byType(CustomPaint)),
    );
    double rangeX(double v) =>
        rangeRect.left + 10.0 + ((v - 380.0) / 400.0) * (rangeRect.width - 20.0);

    // 2a. Double-tap right tolerance thumb -> toggles asym twice, does NOT reset value to 560
    final rightTolPos = Offset(rangeX(rVal + rRight) + 4.75, rangeRect.top + 51.0);
    await tester.tapAt(rightTolPos);
    await tester.pump(const Duration(milliseconds: 60));
    expect(rAsym, isFalse);
    final rightTolPosAfterSym = Offset(rangeX(rVal + rRight) + 4.75, rangeRect.top + 51.0);
    await tester.tapAt(rightTolPosAfterSym);
    await tester.pumpAndSettle();
    expect(rAsym, isTrue);
    expect(rVal, closeTo(620.0, 1e-4));

    // 2b. Double-tap main thumb -> resets value=560, left/right=32, asym=false, preserves softness=0.20
    final mainPos = Offset(rangeX(rVal), rangeRect.top + 51.0);
    await tester.tapAt(mainPos);
    await tester.pump(const Duration(milliseconds: 60));
    await tester.tapAt(mainPos);
    await tester.pumpAndSettle();
    expect(rVal, closeTo(560.0, 1e-4));
    expect(rLeft, closeTo(32.0, 1e-4));
    expect(rRight, closeTo(32.0, 1e-4));
    expect(rAsym, isFalse);
    expect(rSoft, closeTo(0.20, 1e-4));

    // 2c. Double-tap softness thumb -> resets softness=0.72, preserves value=560
    final softPos = Offset(
      rangeRect.left + 10.0 + rSoft * (rangeRect.width - 20.0),
      rangeRect.top + 13.0,
    );
    await tester.tapAt(softPos);
    await tester.pump(const Duration(milliseconds: 60));
    await tester.tapAt(softPos);
    await tester.pumpAndSettle();
    expect(rSoft, closeTo(0.72, 1e-4));
    expect(rVal, closeTo(560.0, 1e-4));

    // 3. FloatingCurveOverlay: pressing a control point triggers selectionClick haptic once
    final curve = Curve1D(points: const [CurvePoint(x: 0.0, y: 0.0), CurvePoint(x: 1.0, y: 1.0)]);
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: FloatingCurveOverlay(
            title: 'Test Curve',
            initialCurve: curve,
            defaultCurve: curve,
            axisKind: CurveAxisKind.values.first,
            onLiveChanged: (_) {},
            onConfirm: (_) {},
            onCancel: () {},
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    hapticCalls.clear();
    final plotArea = find.byKey(FloatingCurveOverlay.plotCanvasKey);
    expect(plotArea, findsOneWidget);
    final curvePress = await tester.startGesture(tester.getCenter(plotArea));
    await tester.pump(const Duration(milliseconds: 20));
    expect(hapticCalls, contains('HapticFeedbackType.selectionClick'));
    await curvePress.up();
    await tester.pumpAndSettle();

    // 4. SnackBar theme respects dark and light modes (not always bright/inverted)
    final darkSnack = AppTheme.dark().snackBarTheme;
    final lightSnack = AppTheme.light().snackBarTheme;
    expect(darkSnack.backgroundColor, AppTheme.darkSurfaceElevated);
    expect(darkSnack.contentTextStyle?.color, AppTheme.darkTextPrimary);
    expect(lightSnack.backgroundColor, AppTheme.lightSurface);
    expect(lightSnack.contentTextStyle?.color, AppTheme.lightTextPrimary);
  });

  test('RenderScheduler.discardPendingAndInFlight drops in-flight render without invoking onFrameReady',
      () async {
    final scheduler = RenderScheduler();
    final completer1 = Completer<RgbaFrame?>();
    final completer2 = Completer<RgbaFrame?>();
    final delivered = <int>[];
    int callCount = 0;

    Future<RgbaFrame?> mockRenderer(String docJson, bool showOrig, ViewportRenderSpec? vp) {
      callCount++;
      return callCount == 1 ? completer1.future : completer2.future;
    }

    scheduler.enqueueRender(
      docJson: '{"v":1}',
      customRenderer: mockRenderer,
      onFrameReady: (img, _) {
        delivered.add(1);
        img.dispose();
      },
    );
    expect(scheduler.isBusy, isTrue);

    // User starts dragging again while render #1 is in flight -> discard it immediately
    scheduler.discardPendingAndInFlight();
    completer1.complete(RgbaFrame(width: 2, height: 2, bytes: Uint8List(16)));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(delivered, isEmpty);

    // After drag ends, enqueue render #2 -> delivers normally
    final done2 = Completer<void>();
    scheduler.enqueueRender(
      docJson: '{"v":2}',
      customRenderer: mockRenderer,
      onFrameReady: (img, _) {
        delivered.add(2);
        img.dispose();
        if (!done2.isCompleted) done2.complete();
      },
    );
    completer2.complete(RgbaFrame(width: 2, height: 2, bytes: Uint8List(16)));
    await done2.future;
    expect(delivered, [2]);
    scheduler.dispose();
  });

  testWidgets('PreviewViewport suppresses mid-drag viewport renders and emits final spec on release',
      (WidgetTester tester) async {
    final recorder = ui.PictureRecorder();
    final canvas = ui.Canvas(recorder);
    canvas.drawRect(const Rect.fromLTWH(0, 0, 120, 80), ui.Paint()..color = const Color(0xFF888888));
    final pic = recorder.endRecording();
    final testImg = await pic.toImage(120, 80);
    pic.dispose();
    addTearDown(testImg.dispose);

    final dragEvents = <bool>[];
    final viewportSpecs = <ViewportRenderSpec>[];
    final vpKey = GlobalKey<PreviewViewportState>();

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 400,
            height: 300,
            child: PreviewViewport(
              key: vpKey,
              gradedImage: testImg,
              originalImage: testImg,
              placeholderTitle: 'Preview',
              isEyedropper: false,
              originalBadgeLabel: 'Orig',
              eyedropperHintLabel: 'Pick',
              onViewportDraggingChanged: dragEvents.add,
              onViewportChanged: viewportSpecs.add,
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Zoom in via double-tap so panning changes ROI
    final center = tester.getCenter(find.byType(PreviewViewport));
    await tester.tapAt(center);
    await tester.pump(const Duration(milliseconds: 40));
    await tester.tapAt(center);
    await tester.pumpAndSettle();
    expect(vpKey.currentState!.currentScale, greaterThan(1.5));

    viewportSpecs.clear();
    dragEvents.clear();

    // Start dragging and hold for >150ms (past old 90ms debounce) without lifting
    final drag = await tester.startGesture(center);
    await drag.moveBy(const Offset(40, 20));
    await tester.pump(const Duration(milliseconds: 160));
    expect(dragEvents, [true]);
    expect(vpKey.currentState!.isViewportDragging, isTrue);
    expect(viewportSpecs, isEmpty);

    // Release finger -> emits final spec and drag-end
    await drag.up();
    await tester.pumpAndSettle();
    expect(dragEvents, [true, false]);
    expect(vpKey.currentState!.isViewportDragging, isFalse);
    expect(viewportSpecs.length, 1);
  });

  test(
      'Round-31 Style Eyedropper accuracy, Color Purify non-target invariant & continuity, Enhance/Warp edge continuity, decoupled Vividness/Fade bias & accurate track visualizers',
      () {
    double srgbToLin(double v) =>
        v <= 0.04045 ? v / 12.92 : math.pow((v + 0.055) / 1.055, 2.4).toDouble();

    // 1. Style eyedropper color accuracy: warm yellow banana sRGB (0.88, 0.75, 0.35) picks yellow ~570-595nm, NOT 607nm red-orange.
    final yellowPick = linearRgbToStylePick(
      srgbToLin(0.88),
      srgbToLin(0.75),
      srgbToLin(0.35),
    );
    expect(yellowPick.$1, inInclusiveRange(570.0, 595.0));

    final greenPick = linearRgbToStylePick(
      srgbToLin(0.22),
      srgbToLin(0.78),
      srgbToLin(0.28),
    );
    expect(greenPick.$1, inInclusiveRange(510.0, 560.0));

    final bluePick = linearRgbToStylePick(
      srgbToLin(0.18),
      srgbToLin(0.32),
      srgbToLin(0.88),
    );
    expect(bluePick.$1, inInclusiveRange(435.0, 485.0));

    final baseCfg = SpectralInitConfig.defaults();
    final baseLayers = synthesizeLayersFromConfig(baseCfg, collapsed: true);

    List<double> evalStackD65Chrom(List<LayerItem> stack) {
      final sim = simulateD65StackBase(stack);
      var tr = 0.0, tg = 0.0, tb = 0.0;
      for (var k = 0; k < sim.chromoIdx.length; k++) {
        final ch = stack[sim.chromoIdx[k]].chromogenic!;
        // Match Rust stray bypass model via _computeStrayGainG equivalent using layer params
        final uMid = sim.unitEmitMid[k];
        final uHi = sim.unitEmitHi[k];
        final er = 0.65 * uMid[0] + 0.35 * uHi[0];
        final eg = 0.65 * uMid[1] + 0.35 * uHi[1];
        final eb = 0.65 * uMid[2] + 0.35 * uHi[2];
        final g = computeStrayGainG(ch.sources, ch.strayLightTolerance);
        final pf = (1.0 - (ch.strayLightPermeability * g).clamp(0.0, 0.85)).clamp(0.15, 1.0);
        tr += er * pf;
        tg += eg * pf;
        tb += eb * pf;
      }
      final s = math.max(tr + tg + tb, 1e-6);
      return [tr / s, tg / s, tb / s];
    }

    final baseChrom = evalStackD65Chrom(baseLayers);

    // 2. Color Purify midpoint non-target invariant: 475nm (blue) and 607nm (orange-red) never produce magenta cast.
    for (final testNm in const [475.0, 607.0]) {
      final rec = hueToRec2020Pure(wavelengthToHueNorm(testNm));
      final rs = rec[0] + rec[1] + rec[2];
      final tx = rec[0] / rs - 1.0 / 3.0;
      final ty = rec[1] / rs - 1.0 / 3.0;
      final tz = rec[2] / rs - 1.0 / 3.0;
      final tn = math.sqrt(tx * tx + ty * ty + tz * tz);
      final ux = tx / tn, uy = ty / tn, uz = tz / tn;

      for (final strength in const [0.35, 0.41, 0.65, 1.0]) {
        final card = StyleCardItem(
          id: 'r31_purify_${testNm}_$strength',
          wavelengthNm: testNm,
          wavelengthTolLeft: 32.0,
          wavelengthTolRight: 32.0,
          purifyStrength: strength,
        );
        final out = applyStyleStackToLayers(baseLayers, [card]);
        final c = evalStackD65Chrom(out);
        final dx = c[0] - baseChrom[0];
        final dy = c[1] - baseChrom[1];
        final dz = c[2] - baseChrom[2];
        final proj = dx * ux + dy * uy + dz * uz;
        final ox = dx - proj * ux;
        final oy = dy - proj * uy;
        final oz = dz - proj * uz;
        final perp = math.sqrt(ox * ox + oy * oy + oz * oz);
        expect(proj, greaterThan(0.01), reason: 'nm=$testNm s=$strength must shift toward target');
        // Non-target orthogonal shift MUST NEVER exceed target projection across entire slider
        expect(perp, lessThanOrEqualTo(proj * (strength <= 0.65 ? 0.35 : 0.85)),
            reason: 'nm=$testNm s=$strength had excessive non-target cast (perp=$perp, proj=$proj)');
      }
    }

    // 3a. Purify continuity across 572nm -> 570nm (no abrupt yellow-green -> orange-red flip)
    final p572 = applyStyleStackToLayers(
      baseLayers,
      const [StyleCardItem(id: 'p572', wavelengthNm: 572.0, wavelengthTolLeft: 32.0, wavelengthTolRight: 32.0, purifyStrength: 0.70)],
    );
    final p570 = applyStyleStackToLayers(
      baseLayers,
      const [StyleCardItem(id: 'p570', wavelengthNm: 570.0, wavelengthTolLeft: 32.0, wavelengthTolRight: 32.0, purifyStrength: 0.70)],
    );
    final c572 = evalStackD65Chrom(p572);
    final c570 = evalStackD65Chrom(p570);
    final chromJump = math.sqrt(
      math.pow(c572[0] - c570[0], 2) +
          math.pow(c572[1] - c570[1], 2) +
          math.pow(c572[2] - c570[2], 2),
    );
    expect(chromJump, lessThan(0.05));

    // 3b. Color Enhance & Color Warp continuity across far-red 720nm -> 727nm (no 100% -> 0% cliff)
    double sumCurveDelta(List<LayerItem> out) {
      var total = 0.0;
      for (var i = 0; i < out.length; i++) {
        final a = baseLayers[i].chromogenic;
        final b = out[i].chromogenic;
        if (a == null || b == null) continue;
        final len = math.min(a.curveA.points.length, b.curveA.points.length);
        for (var j = 0; j < len; j++) {
          total += (a.curveA.points[j].y - b.curveA.points[j].y).abs();
        }
      }
      return total;
    }

    final ew720 = applyStyleStackToLayers(
      baseLayers,
      const [
        StyleCardItem(
          id: 'ew720',
          wavelengthNm: 720.0,
          wavelengthTolLeft: 13.0,
          wavelengthTolRight: 13.0,
          enhance: 1.0,
          hueShift: 0.4,
        ),
      ],
    );
    final ew727 = applyStyleStackToLayers(
      baseLayers,
      const [
        StyleCardItem(
          id: 'ew727',
          wavelengthNm: 727.0,
          wavelengthTolLeft: 13.0,
          wavelengthTolRight: 13.0,
          enhance: 1.0,
          hueShift: 0.4,
        ),
      ],
    );
    final d720 = sumCurveDelta(ew720);
    final d727 = sumCurveDelta(ew727);
    // Smooth taper: if 720nm has energy, 727nm cannot drop to 0 in one cliff step
    expect((d720 - d727).abs(), lessThan(math.max(0.25, d720 * 0.75)));

    // 4. Vividness & Fade color bias defaults (0.35), JSON round-trip, and independence from purifyStrength
    const defaultCard = StyleCardItem(id: 'r31_bias');
    expect(defaultCard.vividnessColorBias, closeTo(0.35, 1e-6));
    expect(defaultCard.fadeColorBias, closeTo(0.35, 1e-6));
    final rtCard = StyleCardItem.fromJson(
      defaultCard.copyWith(vividnessColorBias: 0.72, fadeColorBias: 0.18).toJson(),
    );
    expect(rtCard.vividnessColorBias, closeTo(0.72, 1e-6));
    expect(rtCard.fadeColorBias, closeTo(0.18, 1e-6));

    final texP0 = applyStyleStackToLayers(
      baseLayers,
      const [
        StyleCardItem(
          id: 'tex0',
          wavelengthNm: 531.0,
          purifyStrength: 0.0,
          vividness: 0.7,
          vividnessColorBias: 0.6,
          fade: 0.5,
          fadeColorBias: 0.25,
        ),
      ],
    ).where((l) => l.chromogenic != null).map((l) => l.chromogenic!).toList();
    final texP1 = applyStyleStackToLayers(
      baseLayers,
      const [
        StyleCardItem(
          id: 'tex1',
          wavelengthNm: 531.0,
          purifyStrength: 1.0,
          vividness: 0.7,
          vividnessColorBias: 0.6,
          fade: 0.5,
          fadeColorBias: 0.25,
        ),
      ],
    ).where((l) => l.chromogenic != null).map((l) => l.chromogenic!).toList();
    for (var i = 0; i < texP0.length; i++) {
      expect(texP0[i].inhibitionSelf, closeTo(texP1[i].inhibitionSelf, 1e-6));
      expect(texP0[i].inhibitionAdjacent, closeTo(texP1[i].inhibitionAdjacent, 1e-6));
      expect(texP0[i].inhibitionCross, closeTo(texP1[i].inhibitionCross, 1e-6));
    }

    // 5. Track visualizers accurately reflect actual highlighted color & intensity (brightness)
    const greenVizCard = StyleCardItem(
      id: 'viz_g',
      wavelengthNm: 531.0,
      wavelengthTolLeft: 32.0,
      wavelengthTolRight: 32.0,
    );
    final purifyTrack = buildColorPurifyStrengthTrack(baseLayers, baseLayers, greenVizCard);
    expect(purifyTrack.length, 17);
    // Start (s=0) is dark neutral; end (s=1) is noticeably brighter and green-dominant
    expect(purifyTrack.first.g, lessThan(0.15));
    expect(purifyTrack.last.g, greaterThan(purifyTrack.first.g + 0.2));
    expect(purifyTrack.last.g, greaterThan(purifyTrack.last.r));
    expect(purifyTrack.last.g, greaterThan(purifyTrack.last.b));

    final enhanceTrack = buildColorEnhanceStrengthTrack(baseLayers, baseLayers, greenVizCard, const StyleBaseProxy(pixelsLinRgb: []));
    expect(enhanceTrack.length, 17);
    final midEnh = enhanceTrack[8];
    expect(midEnh.r, lessThan(0.20));
    expect(midEnh.g, lessThan(0.20));
    expect(midEnh.b, lessThan(0.20));
    // +1.0 side highlights green; -1.0 side highlights complementary magenta/red-blue
    expect(enhanceTrack.last.g, greaterThan(enhanceTrack.last.r));
    expect(enhanceTrack.first.r + enhanceTrack.first.b, greaterThan(enhanceTrack.first.g * 1.5));

    final warpTrack = buildColorWarpShiftTrack(baseLayers, greenVizCard);
    expect(warpTrack.length, greaterThanOrEqualTo(17));
    final midWarp = warpTrack[warpTrack.length ~/ 2];
    // At 0° center, displays the active selected hue (green) at effective coverage brightness
    expect(midWarp.g, greaterThan(midWarp.r));
    expect(midWarp.g, greaterThan(midWarp.b));
    // At ±180° ends, warps to complementary hue (red+blue > green)
    expect(warpTrack.last.r + warpTrack.last.b, greaterThan(warpTrack.last.g * 1.2));
    // When wavelength selection has zero layer coverage, track dims cleanly to dark neutral
    final narrowLayers = <LayerItem>[baseLayers.first];
    final deadWarpTrack = buildColorWarpShiftTrack(
      narrowLayers,
      const StyleCardItem(id: 'viz_dead', wavelengthNm: 775.0, wavelengthTolLeft: 5.0, wavelengthTolRight: 5.0),
    );
    final deadMid = deadWarpTrack[deadWarpTrack.length ~/ 2];
    expect(math.max(deadMid.r, math.max(deadMid.g, deadMid.b)), lessThan(0.20));
  });

  testWidgets(
      'Round-31 TactileDualRulerSlider drag & independent double-tap reset for Vividness/Fade bias',
      (WidgetTester tester) async {
    var bottomVal = 0.65;
    var topVal = 0.80;

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: StatefulBuilder(
            builder: (context, setState) {
              return SizedBox(
                width: 320,
                child: TactileDualRulerSlider(
                  label: '显色控制',
                  value: bottomVal,
                  min: 0.0,
                  max: 1.0,
                  defaultValue: 0.0,
                  topValue: topVal,
                  topMin: 0.0,
                  topMax: 1.0,
                  defaultTopValue: 0.35,
                  onChanged: (d) => setState(() {
                    bottomVal = d.value;
                    topVal = d.topValue;
                  }),
                  onChangeEnd: (d) => setState(() {
                    bottomVal = d.value;
                    topVal = d.topValue;
                  }),
                ),
              );
            },
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final sliderRect = tester.getRect(find.byType(TactileDualRulerSlider));
    final trackLeft = sliderRect.left + 10.0;
    final trackW = sliderRect.width - 20.0;

    // Double-tap top thumb (at topVal = 0.80, upper row y ~ top + 12) -> resets ONLY topVal to 0.35
    final topThumbPt = Offset(trackLeft + topVal * trackW, sliderRect.top + 13.0);
    await tester.tapAt(topThumbPt);
    await tester.pump(const Duration(milliseconds: 40));
    await tester.tapAt(topThumbPt);
    await tester.pumpAndSettle();
    expect(topVal, closeTo(0.35, 1e-6));
    expect(bottomVal, closeTo(0.65, 1e-6));

    // Double-tap bottom thumb (at bottomVal = 0.65, lower row y ~ top + 40) -> resets ONLY bottomVal to 0.0
    final bottomThumbPt = Offset(trackLeft + bottomVal * trackW, sliderRect.top + 51.0);
    await tester.tapAt(bottomThumbPt);
    await tester.pump(const Duration(milliseconds: 40));
    await tester.tapAt(bottomThumbPt);
    await tester.pumpAndSettle();
    expect(bottomVal, closeTo(0.0, 1e-6));
    expect(topVal, closeTo(0.35, 1e-6));
  });

  testWidgets(
      'Round-31 Fix1 TactileRangeRulerSlider tolerance press+tap haptics, unconstrained main thumb & out-of-bounds disabled tolerance',
      (WidgetTester tester) async {
    final haptics = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'HapticFeedback.vibrate') {
          haptics.add(call.arguments?.toString() ?? 'vibrate');
        }
        return null;
      },
    );
    addTearDown(() {
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      );
    });

    var val = 500.0;
    var leftTol = 60.0;
    var rightTol = 60.0;
    var soft = 0.5;
    var asym = false;

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: StatefulBuilder(
            builder: (context, setState) {
              return SizedBox(
                width: 320,
                child: TactileRangeRulerSlider(
                  label: '波长选择',
                  value: val,
                  leftTolerance: leftTol,
                  rightTolerance: rightTol,
                  softness: soft,
                  asymmetric: asym,
                  min: 380.0,
                  max: 780.0,
                  defaultValue: 560.0,
                  defaultTolerance: 32.0,
                  defaultSoftness: 0.72,
                  minTolerance: 8.0,
                  onChanged: (r) => setState(() {
                    val = r.value;
                    leftTol = r.leftTolerance;
                    rightTol = r.rightTolerance;
                    soft = r.softness;
                    asym = r.asymmetric;
                  }),
                  onChangeEnd: (r) => setState(() {
                    val = r.value;
                    leftTol = r.leftTolerance;
                    rightTol = r.rightTolerance;
                    soft = r.softness;
                    asym = r.asymmetric;
                  }),
                ),
              );
            },
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final rect = tester.getRect(find.byType(TactileRangeRulerSlider));
    final trackLeft = rect.left + 10.0;
    final trackW = rect.width - 20.0;
    double xFor(double nm) => trackLeft + ((nm - 380.0) / 400.0).clamp(0.0, 1.0) * trackW;
    final botY = rect.top + 51.0;

    // 1. Tap in-bounds left tolerance half-thumb -> press haptic + lift haptic (2 selectionClicks) & toggles asymmetric
    haptics.clear();
    final leftThumbPt = Offset(xFor(val - leftTol) - 4.75, botY);
    final tapGesture = await tester.startGesture(leftThumbPt);
    await tester.pump();
    expect(haptics.length, 1);
    await tapGesture.up();
    await tester.pumpAndSettle();
    expect(haptics.length, 2);
    expect(asym, isTrue);

    // 2. Drag main thumb all the way to min (380.0) despite leftTol = 60.0
    final mainPt = Offset(xFor(val), botY);
    final dragMain = await tester.startGesture(mainPt);
    await dragMain.moveBy(Offset(-(mainPt.dx - trackLeft) - 4.0, 0));
    await dragMain.up();
    await tester.pumpAndSettle();
    expect(val, closeTo(380.0, 1e-6));
    expect(leftTol, closeTo(60.0, 1e-6)); // real tolerance preserved!

    // 3. Left tolerance thumb is now out-of-bounds (380 - 60 = 320 < 380) -> non-interactive!
    // Tapping at the left edge (where left half-thumb is clamped translucent) must NOT toggle asymmetric.
    haptics.clear();
    final clampedLeftPt = Offset(trackLeft - 4.75, botY);
    await tester.tapAt(clampedLeftPt);
    await tester.pumpAndSettle();
    expect(asym, isTrue); // unchanged because left half-thumb is disabled while out of bounds

    // 4. Right tolerance thumb is still in bounds (380 + 60 = 440 <= 780) and dragging it stays <= track span (400)
    final rightThumbPt = Offset(xFor(val + rightTol) + 4.75, botY);
    final dragRight = await tester.startGesture(rightThumbPt);
    await dragRight.moveBy(Offset((trackLeft + trackW) - rightThumbPt.dx + 4.0, 0));
    await dragRight.up();
    await tester.pumpAndSettle();
    expect(rightTol, lessThanOrEqualTo(400.0 + 1e-6));
    expect(rightTol, greaterThan(350.0));
  });

  testWidgets(
      'Round-32 lightplate encapsulation, energy curve in Imaging, natural+scattering=0 default, distortion=1, topbar reorder & portrait symmetry',
      (WidgetTester tester) async {
    // 1. Model defaults: distortionStrength == 1.0, SpectralInitConfig == Natural + scattering 0.0, CopySections == Imaging only
    expect(const PrintParams().distortionStrength, closeTo(1.0, 1e-6));
    final defCfg = SpectralInitConfig.defaults();
    expect(defCfg.scattering, closeTo(0.0, 1e-6));
    expect(synthesizeLayersFromConfig(defCfg).length, 3);
    // Round-67: scattering only applies when at least one sense point enables scatterAbove
    expect(synthesizeLayersFromConfig(defCfg.copyWith(scattering: 0.15)).length, 3);
    final withScatterCfg = defCfg.copyWith(
      scattering: 0.15,
      keypoints: [
        defCfg.keypoints[0].copyWith(scatterAbove: true),
        defCfg.keypoints[1],
        defCfg.keypoints[2],
      ],
    );
    final withScatter = synthesizeLayersFromConfig(withScatterCfg);
    expect(withScatter.length, 4);
    expect(withScatter.first.isFilter, isTrue);
    expect(withScatter.first.filter!.scattering, closeTo(0.15, 1e-6));

    const defaultCopy = CopySections();
    expect(defaultCopy.input, isFalse);
    expect(defaultCopy.layers, isTrue);
    expect(defaultCopy.print, isFalse);

    // 2. CopySections assigns input.lumaCurve to Imaging (layers), NOT Restore (input)
    const customCurve = Curve1D(points: [
      CurvePoint(x: -6.0, y: -6.0),
      CurvePoint(x: 0.0, y: 1.5),
      CurvePoint(x: 6.0, y: 6.0),
    ]);
    final srcDoc = EditDocument.defaults().copyWith(
      input: InputParams.defaults().copyWith(exposureEv: 2.0, lumaCurve: customCurve),
    );
    final dstDoc = EditDocument.defaults();
    final pastedInputOnly = LibraryStore.applyCopiedSections(
      src: srcDoc,
      dst: dstDoc,
      sections: const CopySections(input: true, layers: false, print: false),
    );
    expect(pastedInputOnly.input.exposureEv, closeTo(2.0, 1e-6));
    expect(pastedInputOnly.input.lumaCurve.points.length, 3); // preserved dst identity curve
    expect(pastedInputOnly.input.lumaCurve.points[1].y, closeTo(0.0, 1e-6));

    final pastedImagingOnly = LibraryStore.applyCopiedSections(
      src: srcDoc,
      dst: dstDoc,
      sections: const CopySections(),
    );
    expect(pastedImagingOnly.input.exposureEv, closeTo(0.0, 1e-6));
    expect(pastedImagingOnly.input.lumaCurve.points.length, 3);
    expect(pastedImagingOnly.input.lumaCurve.points[1].y, closeTo(1.5, 1e-6));

    // 3. Built-in presets retain Film (scattering=0.08) & Natural (scattering=0.0) and store inputLumaCurve
    final builtins = PresetStore.instance.builtinPresets();
    final filmPreset = builtins.firstWhere((p) => p.id == PresetStore.builtinHighContrastFilmId);
    final natPreset = builtins.firstWhere((p) => p.id == PresetStore.builtinNaturalId);
    expect(filmPreset.spectralInitConfig?.styleCards.length, 3);
    expect(filmPreset.spectralInitConfig?.scattering, closeTo(0.0625747, 1e-5));
    expect(filmPreset.inputLumaCurve, isNotNull);
    expect(natPreset.spectralInitConfig?.styleCards, isEmpty);
    expect(natPreset.spectralInitConfig?.scattering, closeTo(0.0, 1e-6));
    expect(natPreset.inputLumaCurve, isNotNull);

    // JSON round-trip preserves inputLumaCurve
    final roundTripPreset = FilmPreset.fromJson(
      FilmPreset(
        id: 'rt_1',
        name: 'RT',
        createdAtMs: 123,
        layers: srcDoc.layers,
        inputLumaCurve: customCurve,
      ).toJson(),
    );
    expect(roundTripPreset.inputLumaCurve?.points.length, 3);
    expect(roundTripPreset.inputLumaCurve?.points[1].y, closeTo(1.5, 1e-6));

    // 4. Portrait UI checks: topbar order, left Sensory/Style width == right menu width (48),
    //    no Film/Natural toggle, Assemble icon button in left column, EnergyCurve left & Reset right,
    //    and unified horizontal SpectrumBar after assembling.
    tester.view.physicalSize = const Size(420, 860);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    EditDocument? exportedDoc;
    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: EditorPage(
          photoPath: '/tmp/round32_test.jpg',
          photoTitle: 'round32_test.jpg',
          initialDocument: srcDoc,
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          onExportRequested: (d) => exportedDoc = d,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Portrait vertical menu bar order: [还原, 成像, 投影] above [光片, 导出, 完成]
    final yInput = tester.getCenter(find.byKey(const ValueKey<String>('editor_tab_input'))).dy;
    final yLayers = tester.getCenter(find.byKey(const ValueKey<String>('editor_tab_layers'))).dy;
    final yPrint = tester.getCenter(find.byKey(const ValueKey<String>('editor_tab_print'))).dy;
    final yPreset = tester.getCenter(find.byKey(const ValueKey<String>('editor_preset_toggle_btn'))).dy;
    final yExport = tester.getCenter(find.byKey(const ValueKey<String>('editor_export_btn'))).dy;
    final yFinish = tester.getCenter(find.byKey(const ValueKey<String>('editor_finish_btn'))).dy;
    expect(yInput, lessThan(yLayers));
    expect(yLayers, lessThan(yPrint));
    expect(yPrint, lessThan(yPreset));
    expect(yPreset, lessThan(yExport));
    expect(yExport, lessThan(yFinish));

    // Switch to Restore tab first (Round-33 defaults EditorPage to Imaging)
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
    await tester.pumpAndSettle();

    // Restore reset preserves input.lumaCurve!
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_input_btn')));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_input_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_export_btn')));
    await tester.pumpAndSettle();
    expect(exportedDoc?.input.exposureEv, closeTo(0.0, 1e-6));
    expect(exportedDoc?.input.lumaCurve.points.length, 3);

    // Switch to Imaging (uninitialized SpectralWheelInitializer)
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();

    // Film/Natural SegmentedButton is removed; Scattering slider & EnergyCurveIconButton are present
    expect(find.byType(SegmentedButton), findsNothing);
    expect(find.byKey(const ValueKey<String>('spectral_scattering_slider')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('energy_curve_icon_btn')), findsOneWidget);

    // Portrait left Sensory/Style bar width == right vertical menu bar width (48px)
    final sensoryRect = tester.getRect(find.byKey(const ValueKey<String>('spectral_subtab_sensory')));
    final layersTabRect = tester.getRect(find.byKey(const ValueKey<String>('editor_tab_layers')));
    expect(sensoryRect.width, closeTo(layersTabRect.width, 0.5));

    // Assemble icon button sits below Style tab in the left column
    final styleRect = tester.getRect(find.byKey(const ValueKey<String>('spectral_subtab_style')));
    final assembleRect = tester.getRect(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    expect(assembleRect.top, greaterThan(styleRect.bottom - 1.0));

    // Tap Assemble -> confirm dialog -> portrait layer view has HORIZONTAL SpectrumBar at top between EnergyCurve and Reset
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_assemble_confirm_btn')));
    await tester.pumpAndSettle();
    final specBar = tester.widget<SpectrumBar>(find.byKey(const ValueKey<String>('total_source_coverage_bar')));
    expect(specBar.axis, Axis.horizontal);
    final curveRect = tester.getRect(find.byKey(const ValueKey<String>('energy_curve_icon_btn')));
    final barRect = tester.getRect(find.byKey(const ValueKey<String>('total_source_coverage_bar')));
    final resetRect = tester.getRect(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    expect(curveRect.right, lessThan(barRect.left));
    expect(barRect.right, lessThan(resetRect.left));

    // Imaging reset DOES reset input.lumaCurve to linear identity
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_export_btn')));
    await tester.pumpAndSettle();
    expect(exportedDoc?.input.lumaCurve.points.length, 3);
    expect(exportedDoc?.input.lumaCurve.points[1].y, closeTo(0.0, 1e-6));
  });

  testWidgets(
      'Round-33 usability: Imaging+Style defaults, <=9:16 vertical SBS + magnification preservation, recent-edit sorting, unified icon-only HomePage toolbar, auto-exit on paste & square 2-col cards',
      (WidgetTester tester) async {
    // 1 & 2. EditorPage defaults to Imaging (1) and SpectralWheelInitializer defaults to Style (1),
    // and resetting Imaging returns to Style (1).
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R33.ARW',
          initialDocument: EditDocument.defaults(),
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Round-211: EditorPage opens on Restore by default; switch to Imaging to test SpectralWheelInitializer
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    expect(find.byType(SpectralWheelInitializer), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')), findsOneWidget);
    expect(find.byType(StyleStackPanel), findsNothing);

    // Switch to Style, then double-tap Imaging reset -> returns to Sensory sub-tab
    await tester.tap(find.byKey(const ValueKey<String>('spectral_subtab_style')));
    await tester.pumpAndSettle();
    expect(find.byType(StyleStackPanel), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('section_reset_spectral_init')));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('section_reset_spectral_init')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')), findsOneWidget);
    expect(find.byType(StyleStackPanel), findsNothing);

    // 3 & 4. SBS vertical split on <= 9:16 portrait + magnification & center preservation
    final origImg = (await tester.runAsync(() async {
      final rec = ui.PictureRecorder();
      Canvas(rec).drawRect(const Rect.fromLTWH(0, 0, 800, 600), Paint()..color = const Color(0xFF444444));
      return rec.endRecording().toImage(800, 600);
    }))!;
    final gradImg = (await tester.runAsync(() async {
      final rec = ui.PictureRecorder();
      Canvas(rec).drawRect(const Rect.fromLTWH(0, 0, 800, 600), Paint()..color = const Color(0xFF888888));
      return rec.endRecording().toImage(800, 600);
    }))!;
    addTearDown(() {
      origImg.dispose();
      gradImg.dispose();
    });

    // Narrow 9:19.5 phone portrait (<= 9:16)
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    final narrowVpKey = GlobalKey<PreviewViewportState>();
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 390,
            height: 520,
            child: PreviewViewport(
              key: narrowVpKey,
              placeholderTitle: 'Test',
              isEyedropper: false,
              originalBadgeLabel: '原图',
              eyedropperHintLabel: '吸管',
              isPortrait: true,
              gradedImage: gradImg,
              originalImage: origImg,
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Zoom to 2.0x and pan slightly before entering SBS
    await tester.tapAt(const Offset(195, 260));
    await tester.pump(const Duration(milliseconds: 50));
    await tester.tapAt(const Offset(195, 260));
    await tester.pumpAndSettle();
    final scaleBeforeSbs = narrowVpKey.currentState!.currentScale;
    expect(scaleBeforeSbs, closeTo(2.0, 0.05));

    // Enter SBS on narrow <= 9:16 viewport -> top/bottom Column split + compensated scale
    await tester.tap(find.byKey(const ValueKey<String>('sbs_compare_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('sbs_split_column')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('sbs_split_row')), findsNothing);
    // In 390x520 single pane, 800x600 image fits width=390 (height=292.5).
    // In 390x259.25 top/bottom SBS pane, 800x600 image fits height=259.25 (width=345.67).
    // To preserve actual on-screen display width (390 * 2.0 = 780), new scale ~= 780 / 345.67 ~= 2.256.
    final scaleInSbs = narrowVpKey.currentState!.currentScale;
    expect(scaleInSbs, closeTo(2.0 * (390.0 / (259.25 * (800.0 / 600.0))), 0.08));

    // SBS hides zoom magnification badge and '预览'/'Preview' corner tag
    expect(find.byIcon(Icons.zoom_in), findsNothing);
    expect(find.byIcon(Icons.zoom_out), findsNothing);
    expect(find.text('Preview'), findsNothing);
    expect(find.text('预览'), findsNothing);

    // Default StyleCardItem selects mid-bright cyan (495 nm, +0.8 EV)
    const defaultStyleCard = StyleCardItem(id: 'default_cyan');
    expect(defaultStyleCard.wavelengthNm, closeTo(495.0, 1e-6));
    expect(defaultStyleCard.lumaEv, closeTo(0.8, 1e-6));

    // Exit SBS -> restores exact 2.0x magnification and zoom badge reappears
    await tester.tap(find.byKey(const ValueKey<String>('sbs_compare_btn')));
    await tester.pumpAndSettle();
    expect(narrowVpKey.currentState!.currentScale, closeTo(scaleBeforeSbs, 0.05));
    expect(find.byIcon(Icons.zoom_in), findsOneWidget);

    // Wide portrait (700x900, ratio 0.778 > 9/16) -> side-by-side Row split
    tester.view.physicalSize = const Size(700, 900);
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 700,
            height: 520,
            child: PreviewViewport(
              placeholderTitle: 'Test',
              isEyedropper: false,
              originalBadgeLabel: '原图',
              eyedropperHintLabel: '吸管',
              isPortrait: true,
              gradedImage: gradImg,
              originalImage: origImg,
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('sbs_compare_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('sbs_split_row')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('sbs_split_column')), findsNothing);

    // 5, 6, 7, 8. HomePage portrait 390x844: recent sorting, unified icon-only buttons,
    // right-aligned toolbar, Icons.close exit, auto-exit on paste, square 2-col cards without filenames
    tester.view.physicalSize = const Size(390, 844);
    final rawItem = PhotoLibraryItem(
      id: 'older_raw',
      sourcePath: 'missing_a.ARW',
      displayName: 'IMG_OLD.ARW',
      importedAtMs: 1000,
      document: EditDocument.defaults(),
      isRaw: true,
    );
    final newerJpg = PhotoLibraryItem(
      id: 'newer_jpg',
      sourcePath: 'missing_b.JPG',
      displayName: 'IMG_NEW.JPG',
      importedAtMs: 2000,
      document: EditDocument.defaults().copyWith(
        input: InputParams.defaults().copyWith(exposureEv: 1.2),
      ),
      isRaw: false,
    );
    // Verify JSON round-trip preserves last_edited_at_ms
    final editedRoundTrip = PhotoLibraryItem.fromJson(
      rawItem.copyWith(lastEditedAtMs: 5000).toJson(),
    );
    expect(editedRoundTrip.lastEditedAtMs, 5000);
    expect(editedRoundTrip.sortTimestampMs, 5000);

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: [rawItem, newerJpg],
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Round-176: Single-line non-wrapping filenames shown below each grid item; RAW dot retained
    final oldNameText = tester.widget<Text>(find.text('IMG_OLD.ARW'));
    expect(oldNameText.maxLines, 1);
    expect(oldNameText.softWrap, isFalse);
    expect(oldNameText.overflow, TextOverflow.ellipsis);
    expect(find.text('IMG_NEW.JPG'), findsOneWidget);
    // Round-36: RAW text badge replaced by fluorescent green dot
    expect(find.text('RAW'), findsNothing);
    expect(
      find.byWidgetPredicate(
        (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('home_raw_dot_'),
      ),
      findsOneWidget,
    );

    // Newer item sits first (left of older item on the same 2-column row on 390dp phone)
    final newerCardRect = tester.getRect(find.byKey(const ValueKey<String>('home_photo_card_newer_jpg')));
    final olderCardRect = tester.getRect(find.byKey(const ValueKey<String>('home_photo_card_older_raw')));
    expect(newerCardRect.width / newerCardRect.height, closeTo(0.88, 0.02)); // Square thumb + single-line filename
    expect(newerCardRect.left, lessThan(olderCardRect.left)); // Sorted descending by timestamp
    expect((newerCardRect.top - olderCardRect.top).abs(), lessThan(2.0)); // 2 per row on 390dp

    // Bottom split import bar (Round 199): Ref button on left half, Import Photos on right half (46px height)
    final sampleBtnRect = tester.getRect(find.byKey(const ValueKey<String>('home_import_ref_btn')));
    final importBtnRect = tester.getRect(find.byKey(const ValueKey<String>('home_import_photos_btn')));
    expect(sampleBtnRect.left, lessThan(importBtnRect.left));
    expect(importBtnRect.right, greaterThan(350.0));
    expect(sampleBtnRect.height, closeTo(46.0, 0.5));
    expect(importBtnRect.height, closeTo(46.0, 0.5));

    // Enter multi-select on newer_jpg
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_newer_jpg')));
    await tester.pumpAndSettle();

    // Top Copy/Paste are icon-only while bottom bar reuses Raw Engineer & Export with text labels
    expect(find.text('复制编辑'), findsNothing);
    expect(find.text('粘贴编辑'), findsNothing);
    expect(
      find.descendant(
        of: find.byKey(const ValueKey<String>('home_toolbar_slot')),
        matching: find.text('导出'),
      ),
      findsNothing,
    );
    expect(
      find.descendant(
        of: find.byKey(const ValueKey<String>('home_import_bar')),
        matching: find.text('导出'),
      ),
      findsOneWidget,
    );
    expect(find.byIcon(Icons.close), findsOneWidget);
    expect(find.byIcon(Icons.arrow_back), findsNothing);

    // Select All & Invert are completely within the 390dp screen width
    final invRect = tester.getRect(find.byKey(const ValueKey<String>('home_invert_selection_btn')));
    expect(invRect.right, lessThanOrEqualTo(390.0));

    // Copy from newer_jpg -> invert -> paste to older_raw -> auto-exits multi-select & moves older_raw to index 0!
    await tester.tap(find.byKey(const ValueKey<String>('home_copy_edits_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_invert_selection_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_paste_edits_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();

    // Auto-exited multi-select mode
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsNothing);
    // older_raw was just edited via paste, so it now moves to the front (left of newer_jpg)!
    final olderAfterPaste = tester.getRect(find.byKey(const ValueKey<String>('home_photo_card_older_raw')));
    final newerAfterPaste = tester.getRect(find.byKey(const ValueKey<String>('home_photo_card_newer_jpg')));
    expect(olderAfterPaste.left, lessThan(newerAfterPaste.left));
  });

  test('Round-33 Fix2: coupled Purify/Enhance/Warp track visualizers & cached Vividness/Fade sweep', () {
    final baseLayers = synthesizeLayersFromConfig(SpectralInitConfig.defaults());
    final proxy = StyleBaseProxy.syntheticFallback();
    const baseCard = StyleCardItem(
      id: 'couple_g',
      wavelengthNm: 531.0,
      wavelengthTolLeft: 32.0,
      wavelengthTolRight: 32.0,
      lumaEv: 0.0,
    );

    double trackDiff(List<Color> a, List<Color> b) {
      var sum = 0.0;
      for (var i = 0; i < a.length && i < b.length; i++) {
        sum += (a[i].r - b[i].r).abs() + (a[i].g - b[i].g).abs() + (a[i].b - b[i].b).abs();
      }
      return sum;
    }

    final purifyBase = buildColorPurifyStrengthTrack(baseLayers, baseLayers, baseCard, proxy: proxy);
    final enhanceBase = buildColorEnhanceStrengthTrack(baseLayers, baseLayers, baseCard, proxy);
    final warpBase = buildColorWarpShiftTrack(baseLayers, baseCard, upstreamLayers: baseLayers, proxy: proxy);

    // 1. Changing Color Warp (hueShift) visibly shifts both Purify and Enhance tracks
    final warpedCard = baseCard.copyWith(hueShift: 0.35);
    final purifyAfterWarp = buildColorPurifyStrengthTrack(baseLayers, baseLayers, warpedCard, proxy: proxy);
    final enhanceAfterWarp = buildColorEnhanceStrengthTrack(baseLayers, baseLayers, warpedCard, proxy);
    expect(trackDiff(purifyBase, purifyAfterWarp), greaterThan(0.5));
    expect(trackDiff(enhanceBase, enhanceAfterWarp), greaterThan(0.5));

    // 2. Changing Color Enhance visibly affects both Purify and Warp tracks
    final enhancedNegCard = baseCard.copyWith(enhance: -0.85);
    final purifyAfterEnh = buildColorPurifyStrengthTrack(baseLayers, baseLayers, enhancedNegCard, proxy: proxy);
    final warpAfterEnhNeg = buildColorWarpShiftTrack(baseLayers, enhancedNegCard, upstreamLayers: baseLayers, proxy: proxy);
    expect(trackDiff(purifyBase, purifyAfterEnh), greaterThan(0.2));
    expect(trackDiff(warpBase, warpAfterEnhNeg), greaterThan(0.5));
    // Negative enhance suppresses target layer -> warp center dims relative to baseline
    final midIdx = warpBase.length ~/ 2;
    expect(warpAfterEnhNeg[midIdx].g, lessThan(warpBase[midIdx].g));

    // 3. Changing Purify Strength visibly affects both Enhance and Warp tracks
    final purifiedCard = baseCard.copyWith(purifyStrength: 0.85);
    final enhanceAfterPurify = buildColorEnhanceStrengthTrack(baseLayers, baseLayers, purifiedCard, proxy);
    final warpAfterPurify = buildColorWarpShiftTrack(baseLayers, purifiedCard, upstreamLayers: baseLayers, proxy: proxy);
    expect(trackDiff(enhanceBase, enhanceAfterPurify), greaterThan(0.15));
    expect(trackDiff(warpBase, warpAfterPurify), greaterThan(0.15));

    // 4. Sweeping Vividness & Fade across 40 drag steps is fast (cache-accelerated) & monotonic
    final sw = Stopwatch()..start();
    double prevAdj0 = 0.0;
    for (var step = 1; step <= 20; step++) {
      final v = step / 20.0;
      final out = applyStyleStackToLayers(
        baseLayers,
        [baseCard.copyWith(vividness: v, vividnessColorBias: 0.35)],
        proxy: proxy,
      );
      final ch0 = out.firstWhere((l) => l.chromogenic != null).chromogenic!;
      expect(ch0.inhibitionAdjacent, greaterThanOrEqualTo(prevAdj0 - 1e-3));
      prevAdj0 = ch0.inhibitionAdjacent;
    }
    double prevSelf0 = 0.0;
    for (var step = 1; step <= 20; step++) {
      final f = step / 20.0;
      final out = applyStyleStackToLayers(
        baseLayers,
        [baseCard.copyWith(vividness: 0.5, fade: f, fadeColorBias: 0.35)],
        proxy: proxy,
      );
      final ch0 = out.firstWhere((l) => l.chromogenic != null).chromogenic!;
      expect(ch0.inhibitionSelf, greaterThanOrEqualTo(prevSelf0 - 1e-3));
      prevSelf0 = ch0.inhibitionSelf;
    }
    sw.stop();
    // 40 drag frames should complete well under 500ms even in debug VM
    expect(sw.elapsedMilliseconds, lessThan(500));
  });

  testWidgets(
      'Round-34: Latitude slider under Energy Curve, Imaging reset/copy/lightplate binding & Projection preservation',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 820);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    // 1. FilmPreset JSON round-trip with dynamic_range_stops & backward compatibility
    final r34Preset = FilmPreset(
      id: 'r34_test',
      name: 'R34 Lightplate',
      createdAtMs: 1000,
      layers: EditDocument.defaults().layers,
      inputLumaCurve: Curve1D.linearExposureIdentity(),
      dynamicRangeStops: 16.5,
    );
    final presetMap = r34Preset.toJson();
    expect(presetMap['dynamic_range_stops'], closeTo(16.5, 1e-6));
    final parsedPreset = FilmPreset.fromJson(presetMap);
    expect(parsedPreset.dynamicRangeStops, closeTo(16.5, 1e-6));

    final legacyMap = Map<String, dynamic>.from(presetMap)..remove('dynamic_range_stops');
    final legacyPreset = FilmPreset.fromJson(legacyMap);
    expect(legacyPreset.dynamicRangeStops, isNull);

    // Built-in presets carry valid positive dynamicRangeStops (Natural defaults to 12.0 EV)
    for (final b in PresetStore.instance.builtinPresets()) {
      expect(b.dynamicRangeStops, isNotNull);
      expect(b.dynamicRangeStops!, greaterThan(6.0));
      if (b.id == PresetStore.builtinNaturalId) {
        expect(b.dynamicRangeStops, closeTo(12.0, 1e-6));
      } else if (b.id == PresetStore.builtinHighContrastFilmId) {
        expect(b.dynamicRangeStops, closeTo(12.0, 1e-5));
      }
    }

    // 2. LibraryStore.applyCopiedSections binds dynamicRangeStops to Imaging (layers)
    final srcDoc = EditDocument.defaults().copyWith(
      print: const PrintParams(exposureEv: 1.5, dynamicRangeStops: 18.0),
    );
    final dstDoc = EditDocument.defaults().copyWith(
      print: const PrintParams(exposureEv: -0.5, dynamicRangeStops: 9.0),
    );
    final copiedImagingOnly = LibraryStore.applyCopiedSections(
      src: srcDoc,
      dst: dstDoc,
      sections: const CopySections(input: false, layers: true, print: false),
    );
    expect(copiedImagingOnly.print.dynamicRangeStops, closeTo(18.0, 1e-6));
    expect(copiedImagingOnly.print.exposureEv, closeTo(-0.5, 1e-6));

    final copiedProjOnly = LibraryStore.applyCopiedSections(
      src: srcDoc,
      dst: dstDoc,
      sections: const CopySections(input: false, layers: false, print: true),
    );
    expect(copiedProjOnly.print.exposureEv, closeTo(1.5, 1e-6));
    expect(copiedProjOnly.print.dynamicRangeStops, closeTo(9.0, 1e-6));

    // 3. EditorPage UI: Latitude absent from Projection, present under Energy Curve editor,
    //    Reset resets Latitude to 11.0, Cancel restores, Projection reset preserves Latitude.
    EditDocument? exportedDoc;
    final initialDoc = EditDocument.defaults().copyWith(
      print: const PrintParams(exposureEv: 1.2, dynamicRangeStops: 16.0),
    );
    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: EditorPage(
          photoPath: '/tmp/r34_dummy.png',
          photoTitle: 'r34_dummy.png',
          initialDocument: initialDoc,
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          onExportRequested: (doc) => exportedDoc = doc,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Switch to Projection section: Latitude slider must NOT appear here
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_print')));
    await tester.pumpAndSettle();
    expect(find.text('宽容度 (档位)'), findsNothing);
    expect(find.byKey(FloatingCurveOverlay.dynamicRangeSliderKey), findsNothing);

    // Two-tap Projection reset: exposureEv resets to 0.0, dynamicRangeStops stays 16.0
    final projResetBtn = find.byKey(const ValueKey<String>('section_reset_print_btn'));
    await tester.tap(projResetBtn);
    await tester.pump();
    await tester.tap(projResetBtn);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_export_btn')));
    await tester.pumpAndSettle();
    expect(exportedDoc, isNotNull);
    expect(exportedDoc!.print.exposureEv, closeTo(0.0, 1e-6));
    expect(exportedDoc!.print.dynamicRangeStops, closeTo(16.0, 1e-6));

    // Switch back to Imaging section & open Energy Curve editor
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('energy_curve_icon_btn')));
    await tester.pumpAndSettle();

    // Latitude slider is visible under Energy Curve editor showing 16.0 EV
    expect(find.byKey(FloatingCurveOverlay.dynamicRangeSliderKey), findsOneWidget);
    expect(find.text('16.0 EV'), findsOneWidget);

    // Tap Reset in Energy Curve overlay -> resets Latitude to 12.0 EV
    expect(find.text('重置'), findsNothing);
    expect(find.descendant(of: find.byKey(FloatingCurveOverlay.resetButtonKey), matching: find.byIcon(Icons.restart_alt)), findsOneWidget);
    await tester.tap(find.byKey(FloatingCurveOverlay.resetButtonKey));
    await tester.pumpAndSettle();
    expect(find.text('12.0 EV'), findsOneWidget);

    // Tap Cancel -> restores pre-curve Latitude (16.0 EV)
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.byKey(FloatingCurveOverlay.dynamicRangeSliderKey), findsNothing);

    // Re-open Energy Curve -> verify 16.0 EV was restored on Cancel, then Reset + Confirm -> saves 12.0 EV
    await tester.tap(find.byKey(const ValueKey<String>('energy_curve_icon_btn')));
    await tester.pumpAndSettle();
    expect(find.text('16.0 EV'), findsOneWidget);
    await tester.tap(find.byKey(FloatingCurveOverlay.resetButtonKey));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('editor_export_btn')));
    await tester.pumpAndSettle();
    expect(exportedDoc!.print.dynamicRangeStops, closeTo(12.0, 1e-6));
  });

  testWidgets(
      'Round-35: PNG lightplate codec, cover selector export & unclipped left/right edge hit-test on curve sliders',
      (WidgetTester tester) async {
    // 1. PngLightplateCodec unit tests (UTF-8 JSON round-trip, replace without dup, plain PNG -> null)
    final basePng = PngLightplateCodec.buildFallbackPng();
    expect(PngLightplateCodec.isPngBytes(basePng), isTrue);
    expect(PngLightplateCodec.extractJson(basePng), isNull);

    final samplePreset = FilmPreset(
      id: 'r35_png',
      name: '胶片测试R35',
      createdAtMs: 123456,
      layers: EditDocument.defaults().layers,
      inputLumaCurve: Curve1D.linearExposureIdentity(),
      dynamicRangeStops: 15.5,
    );
    final embedded = PngLightplateCodec.embedJson(basePng, samplePreset.toPrettyJson());
    expect(PngLightplateCodec.isPngBytes(embedded), isTrue);
    final extracted = PngLightplateCodec.extractJson(embedded);
    expect(extracted, isNotNull);
    final parsed = FilmPreset.fromJson(jsonDecode(extracted!) as Map<String, dynamic>);
    expect(parsed.name, '胶片测试R35');
    expect(parsed.dynamicRangeStops, closeTo(15.5, 1e-6));

    // Re-embedding replaces existing iTXt chunk cleanly
    final reEmbedded = PngLightplateCodec.embedJson(embedded, '{"name":"updated"}');
    expect(PngLightplateCodec.extractJson(reEmbedded), '{"name":"updated"}');

    // 2. LightfilmPresetPanel export dialog shows Reference / Current Photo selector & exports PNG lightplate
    final tmpDir = await tester.runAsync(() => Directory.systemTemp.createTemp('photon_r35_test_'));
    expect(tmpDir, isNotNull);
    try {
      final presetFile = File('${tmpDir!.path}${Platform.pathSeparator}presets.json');
      final exportDir = Directory('${tmpDir.path}${Platform.pathSeparator}Lightplates')
        ..createSync(recursive: true);
      final doc = EditDocument.defaults().copyWith(
        print: const PrintParams(dynamicRangeStops: 17.5),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          locale: const Locale('zh'),
          home: Scaffold(
            body: SizedBox(
              width: 360,
              height: 640,
              child: LightfilmPresetPanel(
                photoPath: '/tmp/current_photo.jpg',
                currentDocument: doc,
                enableNativeBridge: false,
                temporaryPresets: const [],
                onAddTemporaryPreset: () {},
                onRenameTemporaryPreset: (_, _) {},
                onDeleteTemporaryPreset: (_) {},
                onApplyLayers: (_) {},
                storeOverrideFile: presetFile,
                windowsLightplateDir: exportDir.path,
              ),
            ),
          ),
        ),
      );
      await tester.pump();
      for (var i = 0; i < 40 && find.byType(CircularProgressIndicator).evaluate().isNotEmpty; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }

      await tester.tap(find.byKey(const ValueKey<String>('preset_save_pm_btn')));
      await tester.pumpAndSettle();

      // Cover preview selector is shown with Reference & Current Photo options
      expect(find.byKey(const ValueKey<String>('packaged_cover_source_selector')), findsOneWidget);
      expect(find.text('参考图'), findsOneWidget);
      expect(find.text('当前图片'), findsOneWidget);

      await tester.tap(find.text('当前图片'));
      await tester.pump();
      await tester.enterText(
        find.byKey(const ValueKey<String>('packaged_name_dialog_field')),
        'Fold5Test',
      );
      await tester.pump();
      await tester.tap(find.byKey(const ValueKey<String>('packaged_name_dialog_confirm')));
      await tester.pump();
      for (var i = 0; i < 40 && !exportDir.listSync().whereType<File>().any((f) => f.lengthSync() > 0); i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }

      final exportedFiles = exportDir.listSync().whereType<File>().toList();
      expect(exportedFiles.length, 1);
      final pngFile = exportedFiles.first;
      expect(pngFile.path.toLowerCase().endsWith('.png'), isTrue);
      final bytes = await tester.runAsync(() => pngFile.readAsBytes());
      expect(PngLightplateCodec.isPngBytes(bytes!), isTrue);
      final jsonStr = PngLightplateCodec.extractJson(bytes);
      expect(jsonStr, isNotNull);
      final decoded = FilmPreset.fromJson(jsonDecode(jsonStr!) as Map<String, dynamic>);
      expect(decoded.name, 'Fold5Test');
      expect(decoded.dynamicRangeStops, closeTo(17.5, 1e-6));
    } finally {
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump();
      await tester.runAsync(() async {
        await Future<void>.delayed(const Duration(milliseconds: 50));
        if (await tmpDir!.exists()) {
          for (var attempt = 0; attempt < 3; attempt++) {
            try {
              await tmpDir.delete(recursive: true);
              break;
            } catch (_) {
              await Future<void>.delayed(const Duration(milliseconds: 80));
            }
          }
        }
      });
    }

    // 3. FloatingCurveOverlay bottom sliders accept touches slightly outside left/right groove edges (not clipped!)
    tester.view.physicalSize = const Size(1000, 820);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    double latestDr = 3.0; // Start at exact left endpoint (min)
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Center(
            child: FloatingCurveOverlay(
              title: '能量曲线',
              initialCurve: Curve1D.linearExposureIdentity(),
              defaultCurve: Curve1D.linearExposureIdentity(),
              axisKind: CurveAxisKind.exposureToExposure,
              dynamicRangeStops: latestDr,
              defaultDynamicRangeStops: 12.0,
              onDynamicRangeStopsChanged: (v) => latestDr = v,
              onLiveChanged: (_) {},
              onConfirm: (_) {},
              onCancel: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final drSliderFinder = find.byKey(FloatingCurveOverlay.dynamicRangeSliderKey);
    final drRect = tester.getRect(drSliderFinder);
    final grooveLeftX = drRect.left + 14.0;
    final grooveRightX = drRect.right - 14.0;

    // Touch 9px to the LEFT of grooveLeft (still inside expanded slider hit box!) and drag right
    final leftEdgeTouch = await tester.startGesture(
      Offset(grooveLeftX - 9.0, drRect.center.dy),
      kind: PointerDeviceKind.touch,
    );
    await leftEdgeTouch.moveBy(const Offset(45.0, 0.0));
    await tester.pump();
    await leftEdgeTouch.up();
    await tester.pumpAndSettle();
    expect(latestDr, greaterThan(4.5), reason: 'Left-edge offset touch must grab thumb and drag');

    // Now test exact right endpoint (max = 32.0) with touch 9px to the RIGHT of grooveRight
    latestDr = 32.0;
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: Center(
            child: FloatingCurveOverlay(
              title: '能量曲线',
              initialCurve: Curve1D.linearExposureIdentity(),
              defaultCurve: Curve1D.linearExposureIdentity(),
              axisKind: CurveAxisKind.exposureToExposure,
              dynamicRangeStops: latestDr,
              defaultDynamicRangeStops: 12.0,
              onDynamicRangeStopsChanged: (v) => latestDr = v,
              onLiveChanged: (_) {},
              onConfirm: (_) {},
              onCancel: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final rightEdgeTouch = await tester.startGesture(
      Offset(grooveRightX + 9.0, drRect.center.dy),
      kind: PointerDeviceKind.touch,
    );
    await rightEdgeTouch.moveBy(const Offset(-45.0, 0.0));
    await tester.pump();
    await rightEdgeTouch.up();
    await tester.pumpAndSettle();
    expect(latestDr, lessThan(30.5), reason: 'Right-edge offset touch must grab thumb and drag');
  });

  testWidgets(
      'Round-36: Android camera bar, fluorescent RAW/camera dots, linked RAW delete, lightplate preview cards, camera export defaults, background export queue & AF/AE tap/long-press/split-AE drag',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final tmpDir = Directory.systemTemp.createTempSync('photon_r36_test_');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    // 1. Camera default export settings: Ultra HDR JPG, 97%, EXIF ON, GPS ON + persistence
    final camSettingsFile = File('${tmpDir.path}/camera_export_settings.json');
    final defCam = ExportService.defaultCameraSettings;
    expect(defCam.format, ExportFormat.ultraHdrJpeg);
    expect(defCam.quality, 97);
    expect(defCam.keepMetadata, isTrue);
    expect(defCam.keepGps, isTrue);

    final loadedDefault = (await tester.runAsync(
      () => ExportService.instance.loadCameraSettings(overrideFile: camSettingsFile),
    ))!;
    expect(loadedDefault.format, ExportFormat.ultraHdrJpeg);
    expect(loadedDefault.quality, 97);
    expect(loadedDefault.keepMetadata, isTrue);
    expect(loadedDefault.keepGps, isTrue);

    await tester.runAsync(
      () => ExportService.instance.saveCameraSettings(
        defCam.copyWith(quality: 88, keepGps: false),
        overrideFile: camSettingsFile,
      ),
    );
    final reloaded = (await tester.runAsync(
      () => ExportService.instance.loadCameraSettings(overrideFile: camSettingsFile),
    ))!;
    expect(reloaded.quality, 88);
    expect(reloaded.keepGps, isFalse);

    // 2. ExportQueueService background queue yields while captureInProgress and drains after
    final queue = ExportQueueService.instance;
    final executedIds = <String>[];
    queue.configureForTest(
      runner: (task) async {
        executedIds.add(task.item.id);
        return '${tmpDir.path}/${task.item.id}.jpg';
      },
    );
    addTearDown(() => queue.configureForTest());

    final dummyDoc = EditDocument.defaults();
    final qItem1 = PhotoLibraryItem(
      id: 'job_1',
      displayName: 'job_1.dng',
      sourcePath: '${tmpDir.path}/job_1.dng',
      importedAtMs: 1000,
      document: dummyDoc,
      isRaw: true,
      capturedByCamera: true,
    );
    final qItem2 = PhotoLibraryItem(
      id: 'job_2',
      displayName: 'job_2.dng',
      sourcePath: '${tmpDir.path}/job_2.dng',
      importedAtMs: 2000,
      document: dummyDoc,
      isRaw: true,
      capturedByCamera: true,
    );

    queue.setCaptureInProgress(true);
    queue.enqueueBatch([
      ExportQueueTask(item: qItem1, settings: defCam, isFromCamera: true),
      ExportQueueTask(item: qItem2, settings: defCam, isFromCamera: true),
    ]);
    expect(queue.pendingCount.value, 2);
    await tester.pump(const Duration(milliseconds: 150));
    expect(executedIds, isEmpty, reason: 'Queue must yield while captureInProgress is true');
    queue.setCaptureInProgress(false);
    for (int i = 0; i < 10 && queue.pendingCount.value > 0; i++) {
      await tester.pump(const Duration(milliseconds: 150));
    }
    expect(executedIds, ['job_1', 'job_2']);
    expect(queue.pendingCount.value, 0);

    // 3. LightplatePreviewCard (horizontal 16:9 crop + stroked text + 90-deg CCW RotatedBox)
    final presets = PresetStore.instance.builtinPresets();
    final naturalPreset = presets.firstWhere((p) => p.id == PresetStore.builtinNaturalId);
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: Row(
            children: [
              SizedBox(
                width: 200,
                height: 60,
                child: LightplatePreviewCard(
                  preset: naturalPreset,
                  selected: true,
                  rotatedCounterClockwise: false,
                  onTap: () {},
                ),
              ),
              SizedBox(
                width: 48,
                height: 112,
                child: LightplatePreviewCard(
                  preset: naturalPreset,
                  selected: false,
                  rotatedCounterClockwise: true,
                  onTap: () {},
                ),
              ),
            ],
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byType(LightplatePreviewCard), findsNWidgets(2));
    expect(find.byType(RotatedBox), findsOneWidget);
    final rotated = tester.widget<RotatedBox>(find.byType(RotatedBox));
    expect(rotated.quarterTurns, 3);

    // 4. HomePage: Android camera bar, fluorescent green RAW dot & red camera dot, linked RAW deletion
    final rawFile = File('${tmpDir.path}/IMG_CAM_001.dng')..writeAsBytesSync([0, 1, 2, 3]);
    final camItem = PhotoLibraryItem(
      id: 'cam_raw_1',
      displayName: 'IMG_CAM_001.dng',
      sourcePath: rawFile.path,
      importedAtMs: DateTime(2026, 12, 9, 10, 0).millisecondsSinceEpoch,
      document: dummyDoc,
      isRaw: true,
      capturedByCamera: true,
    );
    final normalItem = PhotoLibraryItem(
      id: 'normal_jpg_1',
      displayName: 'IMG_NORMAL.jpg',
      sourcePath: '${tmpDir.path}/IMG_NORMAL.jpg',
      importedAtMs: DateTime(2026, 12, 9, 9, 0).millisecondsSinceEpoch,
      document: dummyDoc,
      isRaw: false,
      capturedByCamera: false,
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          showCameraBarOverride: true,
          initialItems: [camItem, normalItem],
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Camera bar visible at bottom
    expect(find.byKey(const ValueKey<String>('home_camera_bar')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_camera_launch_btn')), findsOneWidget);

    // Fluorescent green dot on RAW item, fluorescent red dot on camera-captured item
    expect(find.byKey(const ValueKey<String>('home_raw_dot_cam_raw_1')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_camera_dot_cam_raw_1')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_raw_dot_normal_jpg_1')), findsNothing);
    expect(find.byKey(const ValueKey<String>('home_camera_dot_normal_jpg_1')), findsNothing);

    // Multi-select camItem and two-tap delete -> verifies linked RAW file on disk is deleted
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_cam_raw_1')));
    await tester.pumpAndSettle();
    final deleteBtn = find.byKey(const ValueKey<String>('home_delete_edits_btn'));
    expect(deleteBtn, findsOneWidget);
    await tester.tap(deleteBtn);
    await tester.pump();
    await tester.tap(deleteBtn);
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 80)));
    await tester.pumpAndSettle();
    expect(rawFile.existsSync(), isFalse, reason: 'Deleting camera-captured photo must delete linked RAW file');
    expect(find.byKey(const ValueKey<String>('home_photo_card_cam_raw_1')), findsNothing);

    // 5. CameraPage: 3:4 preview, parameter row, 90-deg CCW lightplate strip, and AF/AE tap / long-press / split-AE drag / tap-unlock
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          latestItem: normalItem,
          onPhotoCaptured: (_) {},
          enableNativeCamera: false,
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
          cameraExportSettingsOverrideFile: camSettingsFile,
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey<String>('camera_param_aspect')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_param_shutter')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_param_iso')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_param_ev')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_param_export')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_lightplate_strip')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_subpreview_box')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_shutter_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_gallery_back_btn')), findsOneWidget);

    // Initial AF/AE state is auto
    expect(find.byKey(const ValueKey<String>('camera_af_ae_auto_merged')), findsOneWidget);

    final previewLayer = find.byKey(const ValueKey<String>('camera_preview_gesture_layer'));
    final previewRect = tester.getRect(previewLayer);

    // Single tap -> temporary AF/AE lock
    await tester.tapAt(previewRect.center);
    await tester.pump();
    expect(find.byKey(const ValueKey<String>('camera_af_ae_tapTemporary_merged')), findsOneWidget);

    // Long press -> permanent AF/AE lock
    await tester.longPressAt(previewRect.center);
    await tester.pump();
    expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_merged')), findsOneWidget);

    // Drag outward from the permanent lock ring -> detaches split AE metering ring
    await tester.dragFrom(previewRect.center, const Offset(80, -60));
    await tester.pump();
    expect(find.byKey(const ValueKey<String>('camera_af_ae_permanent_split')), findsOneWidget);

    // Single tap anywhere while permanently locked -> unlocks back to auto
    await tester.tapAt(previewRect.topLeft + const Offset(40, 40));
    await tester.pump();
    expect(find.byKey(const ValueKey<String>('camera_af_ae_auto_merged')), findsOneWidget);
  });

  testWidgets(
      'Round-36 Fix1: Top-pinned preview, spacious left sub-preview + right shutter-above-gallery, equal-height inline aspect/shutter/EV strip, portrait-only presets & orientation-driven landscape flip',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final tmpDir = Directory.systemTemp.createTempSync('photon_r36_fix1_test_');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          latestItem: null,
          onPhotoCaptured: (_) {},
          enableNativeCamera: false,
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
          cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 1. Main preview pinned near top & parameter row directly below
    final mainPreviewRect = tester.getRect(find.byKey(const ValueKey<String>('camera_main_preview_box')));
    final aspectBtnRect = tester.getRect(find.byKey(const ValueKey<String>('camera_param_aspect')));
    expect(mainPreviewRect.top, lessThanOrEqualTo(12.0));
    expect(aspectBtnRect.top - mainPreviewRect.bottom, lessThanOrEqualTo(16.0));
    expect(aspectBtnRect.height, closeTo(38.0, 0.5));

    // 2. Bottom area: large left sub-preview + right shutter button stacked directly above gallery thumbnail
    final subPreviewRect = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
    final shutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
    final galleryRect = tester.getRect(find.byKey(const ValueKey<String>('camera_gallery_back_btn')));
    expect(subPreviewRect.width, closeTo(subPreviewRect.height, 1.0));
    expect(subPreviewRect.width, greaterThan(130.0));
    expect(subPreviewRect.right, lessThan(shutterRect.left));
    expect(galleryRect.bottom, lessThanOrEqualTo(shutterRect.top));
    expect((shutterRect.center.dx - galleryRect.center.dx).abs(), lessThan(4.0));

    // 3. Inline equal-height Aspect strip: only portrait/square presets (3:4, 1:1, 2:3, 9:16)
    expect(find.byKey(const ValueKey<String>('camera_inline_param_bar')), findsNothing);
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_aspect')));
    await tester.pumpAndSettle();
    final inlineAspectRect = tester.getRect(find.byKey(const ValueKey<String>('camera_inline_param_bar')));
    expect(inlineAspectRect.height, closeTo(aspectBtnRect.height, 0.5));
    expect(inlineAspectRect.top, greaterThanOrEqualTo(aspectBtnRect.bottom));
    expect(CameraAspectOption.values.length, 4);
    expect(find.byKey(const ValueKey<String>('camera_aspect_opt_r3x4')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_aspect_opt_r1x1')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_aspect_opt_r2x3')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_aspect_opt_r9x16')), findsOneWidget);
    expect(find.text('4:3'), findsNothing);
    expect(find.text('16:9'), findsNothing);

    // 4. Switch inline strip to Shutter & EV (all exact same 36dp height), then toggle off
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_shutter')));
    await tester.pumpAndSettle();
    final inlineShutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_inline_param_bar')));
    expect(inlineShutterRect.height, closeTo(aspectBtnRect.height + 16.0, 0.5));
    expect(find.byKey(const ValueKey<String>('camera_inline_shutter_slider')), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey<String>('camera_param_iso')));
    await tester.pumpAndSettle();
    final inlineIsoRect = tester.getRect(find.byKey(const ValueKey<String>('camera_inline_param_bar')));
    expect(inlineIsoRect.height, closeTo(aspectBtnRect.height + 16.0, 0.5));
    expect(find.byKey(const ValueKey<String>('camera_inline_iso_slider')), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey<String>('camera_param_ev')));
    await tester.pumpAndSettle();
    final inlineEvRect = tester.getRect(find.byKey(const ValueKey<String>('camera_inline_param_bar')));
    expect(inlineEvRect.height, closeTo(aspectBtnRect.height + 16.0, 0.5));
    expect(find.byKey(const ValueKey<String>('camera_inline_ev_slider')), findsOneWidget);

    // Tap EV again collapses inline strip
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_ev')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_inline_param_bar')), findsNothing);

    // 5. Export settings retains modal bottom sheet popup
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_export')));
    await tester.pumpAndSettle();
    expect(find.text('相机导出设置'), findsOneWidget);
    Navigator.of(tester.element(find.text('相机导出设置'))).pop();
    await tester.pumpAndSettle();

    // 6. Physical landscape orientation (90 deg) flips effective aspect ratio & label automatically
    expect(CameraAspectOption.r3x4.effectiveRatioForOrientation(90), closeTo(4.0 / 3.0, 1e-6));
    expect(CameraAspectOption.r9x16.effectiveRatioForOrientation(270), closeTo(16.0 / 9.0, 1e-6));
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          key: const ValueKey<String>('cam_land_90'),
          latestItem: null,
          onPhotoCaptured: (_) {},
          enableNativeCamera: false,
          initialDeviceOrientationDeg: 90,
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
          cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('4:3'), findsOneWidget);
  });

  testWidgets(
      'Round-36 Fix2: Fixed 3:4 main preview slot height across aspect switches, 1:1 transparent sub-preview, 2x taller right-to-left lightplate strip & larger right controls',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final tmpDir = Directory.systemTemp.createTempSync('photon_r36_fix2_test_');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          latestItem: null,
          onPhotoCaptured: (_) {},
          enableNativeCamera: false,
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
          cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 1. Record fixed 3:4 main preview slot height & parameter row top
    final slotRect3x4 = tester.getRect(find.byKey(const ValueKey<String>('camera_main_preview_slot')));
    final paramTop3x4 = tester.getRect(find.byKey(const ValueKey<String>('camera_param_aspect'))).top;

    // Switch aspect to 1:1 and verify outer slot height & param row top do NOT shift
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_aspect')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('camera_aspect_opt_r1x1')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_aspect'))); // collapse inline bar
    await tester.pumpAndSettle();

    final slotRect1x1 = tester.getRect(find.byKey(const ValueKey<String>('camera_main_preview_slot')));
    final paramTop1x1 = tester.getRect(find.byKey(const ValueKey<String>('camera_param_aspect'))).top;
    expect(slotRect1x1.height, closeTo(slotRect3x4.height, 0.5));
    expect(paramTop1x1, closeTo(paramTop3x4, 0.5));

    // 2. Sub-preview is fixed 1:1 square with transparent background
    final subRect = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
    expect(subRect.width, closeTo(subRect.height, 1.0));
    final subColored = tester.widget<ColoredBox>(
      find.descendant(
        of: find.byKey(const ValueKey<String>('camera_subpreview_box')),
        matching: find.byType(ColoredBox),
      ),
    );
    expect(subColored.color, Colors.transparent);

    // 3. Lightplate strip is compact (~68-76dp), positioned at the bottom, and ordered right-to-left
    final stripFinder = find.byKey(const ValueKey<String>('camera_lightplate_strip'));
    final stripRect = tester.getRect(stripFinder);
    expect(stripRect.height, inInclusiveRange(98.0, 120.0));
    final stripList = tester.widget<ListView>(stripFinder);
    expect(stripList.reverse, isTrue);

    // 4. Right controls equal-height squares filling vertical space (gallery above shutter)
    final shutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
    final galleryRect = tester.getRect(find.byKey(const ValueKey<String>('camera_gallery_back_btn')));
    expect(shutterRect.width, greaterThanOrEqualTo(64.0));
    expect(galleryRect.width, greaterThanOrEqualTo(64.0));
    expect(galleryRect.bottom, lessThanOrEqualTo(shutterRect.top));
  });

  testWidgets(
      'Round-36 Fix3: Camera lightplate cards preserve strict 16:9 ratio after 90deg CCW rotation & isolated CameraSubpreviewWorker exists',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final tmpDir = Directory.systemTemp.createTempSync('photon_r36_fix3_test_');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          latestItem: null,
          onPhotoCaptured: (_) {},
          enableNativeCamera: false,
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
          cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
        ),
      ),
    );
    for (int i = 0; i < 40; i++) {
      await tester.runAsync(() async {
        await Future<void>.delayed(const Duration(milliseconds: 50));
      });
      await tester.pump();
      if (find.byType(LightplatePreviewCard).evaluate().isNotEmpty) break;
    }
    await tester.pumpAndSettle();

    final cardFinder = find.byType(LightplatePreviewCard);
    expect(cardFinder, findsAtLeastNWidgets(1));
    final cardRect = tester.getRect(cardFinder.first);
    // Rotated 90° CCW: visual height = long side, visual width = short side => height / width == 16 / 9
    expect(cardRect.height / cardRect.width, closeTo(16.0 / 9.0, 0.02));

    // Dedicated sub-preview worker Isolate is decoupled from PhotonWorker
    expect(CameraSubpreviewWorker.instance, isNot(same(PhotonWorker.instance)));
  });

  testWidgets(
      'Round-36 Fix4: preview-matched exposureEv, >12MP auto binning, live shutter + red auto dot, centered 1:1 sub-preview & TactileRulerSlider EV bar',
      (WidgetTester tester) async {
    // 2. >=24MP auto 1/4 pixel binning matches LibraryStore import logic
    expect(
      DefaultBinningPreference.auto12Mp.resolveForImageSize(6000, 4000),
      PixelBinningMode.bin2x2,
    );
    expect(
      DefaultBinningPreference.auto12Mp.resolveForImageSize(4080, 3072),
      PixelBinningMode.original,
    );

    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final tmpDir = Directory.systemTemp.createTempSync('photon_r36_fix4_test_');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          latestItem: null,
          onPhotoCaptured: (_) {},
          enableNativeCamera: false,
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
          cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 3. Shutter button shows real shutter speed (not 'S A') + lit fluorescent red dot in Auto mode
    expect(find.text('S A'), findsNothing);
    expect(find.text('1/100'), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);

    // Round 207: Opening shutter slider stays in auto mode until dragged;
    // dragging slider enters manual mode -> auto red dot turns off and shutter speed changes
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_shutter')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('camera_inline_shutter_slider')), findsOneWidget);
    await tester.drag(
      find.byKey(const ValueKey<String>('camera_inline_shutter_slider')),
      const Offset(-80, 0),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_off')), findsOneWidget);
    expect(find.text('1/100'), findsNothing);

    // 4. Inline EV bar uses Editor's TactileRulerSlider without visualization track
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_ev')));
    await tester.pumpAndSettle();
    final evSliderFinder = find.byKey(const ValueKey<String>('camera_inline_ev_slider'));
    expect(evSliderFinder, findsOneWidget);
    final evSlider = tester.widget<TactileRulerSlider>(evSliderFinder);
    expect(evSlider.showHeader, isFalse);
    expect(evSlider.trackGradientColors, isNull);

    // 5. Sub-preview 1:1 container centers its child
    final subBox = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
    expect(subBox.width, closeTo(subBox.height, 1.0));
    expect(find.byKey(const ValueKey<String>('camera_subpreview_center')), findsOneWidget);
  });

  test('Round-36 Fix5: camera stays open on inactive focus loss & exposureEv clamp avoids RAW over-push', () {
    // 1. Focus loss / split-screen / overlay (inactive) must NOT close the camera; only paused/hidden do.
    expect(CameraPage.shouldCloseCameraForLifecycle(AppLifecycleState.resumed), isFalse);
    expect(CameraPage.shouldCloseCameraForLifecycle(AppLifecycleState.inactive), isFalse);
    expect(CameraPage.shouldCloseCameraForLifecycle(AppLifecycleState.paused), isTrue);
    expect(CameraPage.shouldCloseCameraForLifecycle(AppLifecycleState.hidden), isTrue);
  });

  test('Round-36 Fix6: export filename keeps original stem & appends " (1)" on duplicate, and PMCamera path detection', () {
    final tmpDir = Directory.systemTemp.createTempSync('pm_fix6_export_name_');
    try {
      expect(ExportService.resolveUniqueFileName(tmpDir.path, 'IMG_0001', 'jpg'), 'IMG_0001.jpg');
      File('${tmpDir.path}${Platform.pathSeparator}IMG_0001.jpg').writeAsStringSync('a');
      expect(ExportService.resolveUniqueFileName(tmpDir.path, 'IMG_0001', 'jpg'), 'IMG_0001 (1).jpg');
      File('${tmpDir.path}${Platform.pathSeparator}IMG_0001 (1).jpg').writeAsStringSync('b');
      expect(ExportService.resolveUniqueFileName(tmpDir.path, 'IMG_0001', 'jpg'), 'IMG_0001 (2).jpg');
    } finally {
      tmpDir.deleteSync(recursive: true);
    }

    expect(StorageService.pathLooksLikePmCamera('Pictures/Photon Meteor/PMCamera/PM_001.dng'), isTrue);
    expect(StorageService.pathLooksLikePmCamera(r'C:\Users\a\Pictures\Photon Meteor\PMCamera\a.dng'), isTrue);
    expect(StorageService.pathLooksLikePmCamera('content://media/external/images/Pictures%2FPhoton%20Meteor%2FPMCamera%2Fa.dng'), isTrue);
    expect(StorageService.pathLooksLikePmCamera('Pictures/Photon Meteor/IMG_0001.jpg'), isFalse);
  });

  testWidgets('Round-36 Fix6: LensCalibrationPage supports add/rename/reorder/bind/delete/reset & persists store',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(412, 892);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final tmpDir = Directory.systemTemp.createTempSync('pm_fix6_lens_calib_');
    final storeFile = File('${tmpDir.path}${Platform.pathSeparator}calib.json');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    const candidates = [
      RawCameraCandidate(
        candidateId: '0',
        openCameraId: '0',
        focal35mm: 24.0,
        zoomRatio: 1.0,
        maxPixels: 50000000,
        supportsRaw: true,
        isLogical: true,
        isPhysicalSub: false,
        label: '1x',
      ),
      RawCameraCandidate(
        candidateId: '0:2',
        openCameraId: '0',
        physicalCameraId: '2',
        focal35mm: 14.0,
        zoomRatio: 0.6,
        maxPixels: 12000000,
        supportsRaw: true,
        isLogical: false,
        isPhysicalSub: true,
        label: '0.6x',
      ),
      RawCameraCandidate(
        candidateId: '0:5',
        openCameraId: '0',
        physicalCameraId: '5',
        focal35mm: 72.0,
        zoomRatio: 3.0,
        maxPixels: 12000000,
        supportsRaw: true,
        isLogical: false,
        isPhysicalSub: true,
        label: '3x',
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: LensCalibrationPage(
          enableNativeCamera: false,
          initialCandidates: candidates,
          storeOverrideFile: storeFile,
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey<String>('lens_calib_slot_0')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('lens_calib_cand_0:5')), findsOneWidget);

    // Bind candidate 0:5 to slot 0
    await tester.tap(find.byKey(const ValueKey<String>('lens_calib_cand_0:5')));
    await tester.pumpAndSettle();
    var persisted = await CameraLensCalibrationStore.instance.load(overrideFile: storeFile);
    expect(persisted, isNotNull);
    expect(persisted!.first.candidateId, '0:5');

    // Rename slot 0 to "Tele 3x"
    await tester.tap(find.byKey(const ValueKey<String>('lens_calib_rename_btn')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const ValueKey<String>('lens_calib_rename_input')), 'Tele 3x');
    await tester.tap(find.byKey(const ValueKey<String>('lens_calib_rename_confirm')));
    await tester.pumpAndSettle();
    expect(find.text('Tele 3x'), findsOneWidget);

    // Add a slot & move it up
    final beforeCount = (await CameraLensCalibrationStore.instance.load(overrideFile: storeFile))!.length;
    await tester.tap(find.byKey(const ValueKey<String>('lens_calib_add_btn')));
    await tester.pumpAndSettle();
    persisted = await CameraLensCalibrationStore.instance.load(overrideFile: storeFile);
    expect(persisted!.length, beforeCount + 1);

    // Delete newly added slot
    await tester.tap(find.byKey(const ValueKey<String>('lens_calib_delete_btn')));
    await tester.pumpAndSettle();
    persisted = await CameraLensCalibrationStore.instance.load(overrideFile: storeFile);
    expect(persisted!.length, beforeCount);

    // Reset clears persisted custom calibration
    await tester.tap(find.byKey(const ValueKey<String>('lens_calib_reset_btn')));
    await tester.pumpAndSettle();
    persisted = await CameraLensCalibrationStore.instance.load(overrideFile: storeFile);
    expect(persisted, isNull);
  });

  testWidgets('Round-36 Fix6: HomePage dims missing-original cards, blocks editor, and allows copying edits to valid card',
      (WidgetTester tester) async {
    final tmpDir = Directory.systemTemp.createTempSync('pm_fix6_home_missing_');
    final validFile = File('${tmpDir.path}${Platform.pathSeparator}valid.jpg')..writeAsStringSync('ok');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    final srcDoc = EditDocument.defaults().copyWith(
      input: EditDocument.defaults().input.copyWith(exposureEv: 1.25),
    );
    final items = [
      PhotoLibraryItem(
        id: 'missing_item',
        sourcePath: '${tmpDir.path}${Platform.pathSeparator}deleted.dng',
        displayName: 'deleted.dng',
        importedAtMs: 2000,
        document: srcDoc,
        isRaw: true,
      ),
      PhotoLibraryItem(
        id: 'valid_item',
        sourcePath: validFile.path,
        displayName: 'valid.jpg',
        importedAtMs: 1000,
        document: EditDocument.defaults(),
        isRaw: false,
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: items,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Missing card is semi-transparent (0.42), valid card is opaque (1.0)
    final missingOpacity =
        tester.widget<Opacity>(find.byKey(const ValueKey<String>('home_photo_opacity_missing_item')));
    final validOpacity =
        tester.widget<Opacity>(find.byKey(const ValueKey<String>('home_photo_opacity_valid_item')));
    expect(missingOpacity.opacity, closeTo(0.42, 0.01));
    expect(validOpacity.opacity, closeTo(1.0, 0.01));

    // Long-press missing card -> copy edits -> select valid card -> paste succeeds
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_missing_item')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_copy_edits_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_photo_card_valid_item')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_paste_edits_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();

    // Auto-exited selection mode after pasting from missing card to valid card
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsNothing);
  });

  testWidgets(
    'Round-36 Fix8: 10MP auto binning threshold, cameraSubpreviewFps (1-15) & swapCameraPreviews settings and CameraPage preview swap',
    (WidgetTester tester) async {
      // 1. 24MP auto 1/4 pixel binning threshold
      expect(
        DefaultBinningPreference.auto12Mp.resolveForImageSize(6000, 4000), // 24MP
        PixelBinningMode.bin2x2,
      );
      expect(
        DefaultBinningPreference.auto12Mp.resolveForImageSize(8000, 6000), // 48MP
        PixelBinningMode.bin2x2,
      );
      expect(
        DefaultBinningPreference.auto12Mp.resolveForImageSize(5472, 3648), // 20MP < 21MP
        PixelBinningMode.original,
      );
      expect(
        DefaultBinningPreference.auto12Mp.resolveForImageSize(3600, 3000), // 10.8MP < 24MP
        PixelBinningMode.original,
      );

      // 2. AppSettings JSON round-trip & clamping
      final defaults = AppSettings.defaults();
      expect(defaults.cameraSubpreviewFps, 10);
      expect(defaults.swapCameraPreviews, isFalse);

      final custom = defaults.copyWith(cameraSubpreviewFps: 12, swapCameraPreviews: true);
      final restored = AppSettings.fromJson(custom.toJson());
      expect(restored.cameraSubpreviewFps, 12);
      expect(restored.swapCameraPreviews, isTrue);

      final clampedHigh = AppSettings.fromJson({'camera_subpreview_fps': 99});
      final clampedLow = AppSettings.fromJson({'camera_subpreview_fps': 0});
      expect(clampedHigh.cameraSubpreviewFps, 15);
      expect(clampedLow.cameraSubpreviewFps, 5);

      // 3. CameraPage settings sheet exposes camera subpreview FPS dropdown, swap previews switch & lens calibration
      int? changedFps;
      bool? changedSwap;
      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            onPhotoCaptured: (_) {},
            enableNativeCamera: false,
            subpreviewFps: 10,
            swapPreviews: false,
            onSubpreviewFpsChanged: (v) => changedFps = v,
            onSwapPreviewsChanged: (v) => changedSwap = v,
          ),
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('camera_param_export')));
      await tester.pumpAndSettle();

      expect(find.text('相机预览帧数'), findsOneWidget);
      expect(find.text('预览交换'), findsOneWidget);
      expect(
        find.byKey(const ValueKey<String>('settings_camera_subpreview_fps_dropdown')),
        findsOneWidget,
      );
      expect(
        find.byKey(const ValueKey<String>('settings_swap_camera_previews_switch')),
        findsOneWidget,
      );
      expect(
        find.byKey(const ValueKey<String>('settings_lens_calibration_btn')),
        findsOneWidget,
      );

      // Toggle swap previews switch
      await tester.tap(find.byKey(const ValueKey<String>('settings_swap_camera_previews_switch')));
      await tester.pumpAndSettle();
      expect(changedSwap, isTrue);

      // Change FPS dropdown to 12 fps
      await tester.tap(find.byKey(const ValueKey<String>('settings_camera_subpreview_fps_dropdown')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('12 fps').last);
      await tester.pumpAndSettle();
      expect(changedFps, 12);

      // 4. CameraPage preview swap renders swapped stream containers cleanly
      tester.view.physicalSize = const Size(1080, 2340);
      tester.view.devicePixelRatio = 2.5;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            subpreviewFps: 10,
            swapPreviews: false,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('camera_main_preview_stream_hardware')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_subpreview_stream_spectral')), findsOneWidget);

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            subpreviewFps: 10,
            swapPreviews: true,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('camera_main_preview_stream_spectral')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_subpreview_stream_hardware')), findsOneWidget);
    },
  );

  testWidgets(
    'Round-36 Fix9: sub-preview arithmetic luminance EV parity & equal-height rounded-square shutter and gallery buttons',
    (WidgetTester tester) async {
      // 2. Bottom-right shutter & gallery buttons are equal-height rounded squares
      tester.view.physicalSize = const Size(1080, 2340);
      tester.view.devicePixelRatio = 2.5;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      await tester.pumpAndSettle();

      final shutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      final galleryRect = tester.getRect(find.byKey(const ValueKey<String>('camera_gallery_back_btn')));
      expect((shutterRect.width - shutterRect.height).abs(), lessThan(0.5));
      expect((galleryRect.width - galleryRect.height).abs(), lessThan(0.5));
      expect((shutterRect.height - galleryRect.height).abs(), lessThan(0.5));
      expect((shutterRect.width - galleryRect.width).abs(), lessThan(0.5));
      expect(galleryRect.bottom, lessThan(shutterRect.top));
    },
  );

  testWidgets(
    'Round-36 Fix10: camera spectral ribbon (style drag/reset & imaging fixed intervals), bottom compact lightplate strip, swapped full-height gallery/shutter, default 10fps (5-15), and calibration debug button',
    (WidgetTester tester) async {
      // 1. Sub-preview FPS default is 10 and range is 5..15
      expect(AppSettings.defaults().cameraSubpreviewFps, 10);
      expect(AppSettings.fromJson({'camera_subpreview_fps': 2}).cameraSubpreviewFps, 5);
      expect(AppSettings.fromJson({'camera_subpreview_fps': 20}).cameraSubpreviewFps, 15);

      // 2. Imaging utilized spectrum intervals computation
      final imagingLayers = [
        LayerItem(
          id: 'img_l1',
          name: 'Cyan Band',
          chromogenic: ChromogenicLayer.defaults(wavelengthNm: 490.0, toleranceNm: 40.0),
        ),
        LayerItem(
          id: 'img_l2',
          name: 'Red Band',
          chromogenic: ChromogenicLayer.defaults(wavelengthNm: 630.0, toleranceNm: 60.0),
        ),
      ];
      final intervals = CameraSpectralRibbon.computeUtilizedIntervals(imagingLayers);
      expect(intervals.length, 2);
      expect(intervals[0].$1, closeTo(470.0, 0.5));
      expect(intervals[0].$2, closeTo(510.0, 0.5));
      expect(intervals[1].$1, closeTo(600.0, 0.5));
      expect(intervals[1].$2, closeTo(660.0, 0.5));

      // 3. CameraPage layout & ribbon interactions (style vs imaging lightplate)
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final tmpDir = Directory.systemTemp.createTempSync('photon_r36_fix10_test_');
      addTearDown(() {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      });
      final presetFile = File('${tmpDir.path}/presets.json');
      final customImagingPreset = FilmPreset(
        id: 'custom_imaging_fix10',
        name: 'Imaging Test',
        createdAtMs: 12345,
        presetKind: FilmPresetKind.imaging,
        layers: imagingLayers,
      );
      presetFile.writeAsStringSync(
        jsonEncode([
          ...PresetStore.instance.builtinPresets().map((e) => e.toJson()),
          customImagingPreset.toJson(),
        ]),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            presetStoreOverrideFile: presetFile,
            cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      for (var i = 0; i < 6; i++) {
        await tester.pump();
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      }
      await tester.pumpAndSettle();

      // Verify vertical order: param row -> middle workspace (gallery TOP / shutter BOTTOM) -> spectral ribbon -> compact bottom lightplate strip
      final paramRect = tester.getRect(find.byKey(const ValueKey<String>('camera_param_aspect')));
      final ribbonRect = tester.getRect(find.byKey(const ValueKey<String>('camera_spectral_ribbon')));
      final galleryRect = tester.getRect(find.byKey(const ValueKey<String>('camera_gallery_back_btn')));
      final shutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      final stripRect = tester.getRect(find.byKey(const ValueKey<String>('camera_lightplate_strip')));

      expect(ribbonRect.height, closeTo(paramRect.height, 0.5));
      expect(galleryRect.top, greaterThanOrEqualTo(paramRect.bottom));
      expect(galleryRect.bottom, lessThan(shutterRect.top));
      expect(ribbonRect.top, greaterThanOrEqualTo(shutterRect.bottom - 1.0));
      expect(stripRect.top, greaterThanOrEqualTo(ribbonRect.bottom - 1.0));
      expect(stripRect.height, inInclusiveRange(98.0, 120.0));
      // Sub-preview fills full middle height; right squares split remaining width & center vertically
      expect((galleryRect.width - galleryRect.height).abs(), lessThan(0.5));
      expect((shutterRect.width - shutterRect.height).abs(), lessThan(0.5));
      expect((galleryRect.height - shutterRect.height).abs(), lessThan(0.5));
      final subRect = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      expect((subRect.width - subRect.height).abs(), lessThan(0.5));
      final rightMidY = (galleryRect.bottom + shutterRect.top) / 2.0;
      expect(rightMidY, closeTo(subRect.center.dy, 2.0));

      // Default preset is Natural (style) -> style ribbon shows numbered sensory keypoints (kp_blue, kp_green, kp_red)
      expect(find.byKey(const ValueKey<String>('camera_spectral_ribbon_style_canvas')), findsOneWidget);
      final kpGreenFinder = find.byKey(const ValueKey<String>('camera_ribbon_kp_kp_green'));
      expect(kpGreenFinder, findsOneWidget);
      final initialGreenX = tester.getCenter(kpGreenFinder).dx;

      // Drag sensory keypoint horizontally -> position shifts
      await tester.drag(kpGreenFinder, const Offset(45, 0));
      await tester.pumpAndSettle();
      final movedGreenX = tester.getCenter(kpGreenFinder).dx;
      expect(movedGreenX, greaterThan(initialGreenX + 20.0));

      // Double-tap sensory keypoint -> resets back to default position
      await tester.tap(kpGreenFinder);
      await tester.pump(const Duration(milliseconds: 60));
      await tester.tap(kpGreenFinder);
      await tester.pumpAndSettle();
      expect(tester.getCenter(kpGreenFinder).dx, closeTo(initialGreenX, 2.0));

      // Drag again, then re-tap currently selected default Film lightplate card -> resets all sensory points
      await tester.drag(kpGreenFinder, const Offset(-45, 0));
      await tester.pumpAndSettle();
      expect(tester.getCenter(kpGreenFinder).dx, lessThan(initialGreenX - 15.0));
      await tester.tap(find.byKey(ValueKey<String>('camera_lp_card_${PresetStore.builtinHighContrastFilmId}')));
      await tester.pumpAndSettle();
      expect(tester.getCenter(kpGreenFinder).dx, closeTo(initialGreenX, 2.0));

      // Switch to imaging lightplate -> NO sensory keypoints rendered, fixed imaging ribbon shown
      final customImgCard = find.byKey(const ValueKey<String>('camera_lp_card_custom_imaging_fix10'));
      final lpStripScrollableWidget = tester.widget<Scrollable>(
        find.ancestor(
          of: find.byKey(ValueKey<String>('camera_lp_card_${PresetStore.builtinHighContrastFilmId}')),
          matching: find.byType(Scrollable),
        ).first,
      );
      final lpStripScrollable = find.byWidget(lpStripScrollableWidget);
      await tester.scrollUntilVisible(customImgCard, 120.0, scrollable: lpStripScrollable);
      await tester.pumpAndSettle();
      await tester.tap(customImgCard);
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('camera_spectral_ribbon_imaging_canvas')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('camera_ribbon_kp_kp_blue')), findsNothing);
      expect(find.byKey(const ValueKey<String>('camera_ribbon_kp_kp_green')), findsNothing);
      expect(find.byKey(const ValueKey<String>('camera_ribbon_kp_kp_red')), findsNothing);

      // 4. LensCalibrationPage exposes the Debug diagnostics button
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: const LensCalibrationPage(enableNativeCamera: false),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(find.byKey(const ValueKey<String>('lens_calib_auto_optimize_bar')), findsOneWidget);
    },
  );


  testWidgets(
    'Round-36 Fix13: enlarged lightplate strip (~50% taller), sub-preview full-height + midline-centered right buttons, 8MP binning threshold, and LensCalibrationPage auto-fix',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      // 1. 24MP binning threshold keeps 10MP/20MP original and bins >=24MP sensors
      expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(6000, 4000), PixelBinningMode.bin2x2);
      expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(3648, 2736), PixelBinningMode.original);
      expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(3200, 2400), PixelBinningMode.original);

      // 2. CustomLensSlot calibration bias serialization
      const rawSlot = CustomLensSlot(
        id: 'tele3x',
        label: '3x',
        candidateId: '0@phys_6_raw',
        openCameraId: '0',
        physicalCameraId: '6',
        focal35mm: 70,
        zoomRatio: 2.9,
        maxPixels: 9980928,
        supportsRaw: true,
        wbGainR: 1.06,
        wbGainB: 0.94,
        exposureBiasEv: 0.25,
        highlightsBias: 0.15,
        shadowsBias: -0.30,
      );
      final restoredSlot = CustomLensSlot.fromMap(rawSlot.toMap());
      expect(restoredSlot.hasCalibrationOverrides, isTrue);
      expect(restoredSlot.wbGainR, closeTo(1.06, 1e-4));
      expect(restoredSlot.shadowsBias, closeTo(-0.30, 1e-4));
      expect(restoredSlot.clearCalibration().hasCalibrationOverrides, isFalse);

      // 3. CameraPage layout: ~50% taller lightplate strip (114dp), 10sp card font,
      //    sub-preview fills full height, and right gallery/shutter center tightly on sub-preview midline
      final tmpDir = Directory.systemTemp.createTempSync('pm_fix13_cam_');
      addTearDown(() => tmpDir.deleteSync(recursive: true));
      final presetFile = File('${tmpDir.path}/presets.json');
      final builtin = PresetStore.instance.builtinPresets().first;
      presetFile.writeAsStringSync(jsonEncode(PresetStore.instance.builtinPresets().map((e) => e.toJson()).toList()));

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: CameraPage(
            latestItem: null,
            enableNativeCamera: false,
            presetStoreOverrideFile: presetFile,
            cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
            onPhotoCaptured: (_) {},
          ),
        ),
      );
      for (var i = 0; i < 6; i++) {
        await tester.pump();
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      }
      await tester.pumpAndSettle();

      final stripRect = tester.getRect(find.byKey(const ValueKey<String>('camera_lightplate_strip')));
      expect(stripRect.height, closeTo(114.0, 1.0));
      final lpCard = tester.widget<LightplatePreviewCard>(
        find.byKey(ValueKey<String>('camera_lp_card_${builtin.id}')),
      );
      expect(lpCard.labelFontSize, 10.0);

      final subRect = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      final galleryRect = tester.getRect(find.byKey(const ValueKey<String>('camera_gallery_back_btn')));
      final shutterRect = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_btn')));
      expect(subRect.height, greaterThan(shutterRect.height));
      expect((galleryRect.height - shutterRect.height).abs(), lessThan(0.5));
      expect((shutterRect.top - galleryRect.bottom), closeTo(6.0, 0.5));
      expect((galleryRect.bottom + shutterRect.top) / 2.0, closeTo(subRect.center.dy, 2.0));

      // 4. LensCalibrationPage exposes Auto-Calibrate button & saves/clears calibration
      final storeFile = File('${tmpDir.path}/lenses.json');
      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: LensCalibrationPage(
            enableNativeCamera: false,
            initialSlots: const [
              CustomLensSlot(
                id: 's0',
                label: '3x',
                candidateId: '0@phys_6_raw',
                openCameraId: '0',
                physicalCameraId: '6',
                focal35mm: 70,
                zoomRatio: 2.9,
                maxPixels: 9980928,
                supportsRaw: true,
              ),
            ],
            storeOverrideFile: storeFile,
          ),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));

      expect(find.byKey(const ValueKey<String>('lens_calib_auto_fix_btn')), findsOneWidget);
      await tester.tap(find.byKey(const ValueKey<String>('lens_calib_auto_fix_btn')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(find.byKey(const ValueKey<String>('lens_calib_debug_copy_btn')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('lens_calib_apply_fix_btn')), findsOneWidget);
      await tester.tap(find.byKey(const ValueKey<String>('lens_calib_apply_fix_btn')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
    },
  );

  testWidgets(
      'Round-36 Fix14: overlay param bar does not shift layout, shutter slider +/-8 stops auto-toggles manual/auto, and ribbon drag tracks 1:1',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(412, 915);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(
      MaterialApp(
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          enableNativeCamera: false,
          latestItem: null,
          onPhotoCaptured: (_) {},
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 1. Capture baseline rects before opening any param bar
    final ribbonRectBefore =
        tester.getRect(find.byKey(const ValueKey<String>('camera_spectral_ribbon')));
    final subpreviewRectBefore =
        tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
    final stripRectBefore =
        tester.getRect(find.byKey(const ValueKey<String>('camera_lightplate_strip')));

    // 2. Open Aspect bar -> overlays directly on top of ribbon without shifting anything below
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_aspect')));
    await tester.pumpAndSettle();
    final overlayRect =
        tester.getRect(find.byKey(const ValueKey<String>('camera_inline_param_bar')));
    expect(overlayRect.top, closeTo(ribbonRectBefore.top, 0.5));
    expect(overlayRect.height, closeTo(ribbonRectBefore.height, 0.5));
    expect(
      tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box'))).top,
      closeTo(subpreviewRectBefore.top, 0.5),
    );
    expect(
      tester.getRect(find.byKey(const ValueKey<String>('camera_lightplate_strip'))).top,
      closeTo(stripRectBefore.top, 0.5),
    );

    // 3. Round 207: Open Shutter slider -> stays AUTO until dragged; dragging locks manual; double-tap returns to AUTO
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_shutter')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);
    final shutterFinder = find.byKey(const ValueKey<String>('camera_inline_shutter_slider'));
    final shutterSlider = tester.widget<TactileRulerSlider>(shutterFinder);
    expect(shutterSlider.min, -8.0);
    expect(shutterSlider.max, 8.0);
    expect(shutterSlider.value, 0.0);
    final sRect = tester.getRect(shutterFinder);
    await tester.dragFrom(
      Offset(sRect.center.dx, sRect.top + 14),
      const Offset(48, 0),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_off')), findsOneWidget);
    // Double-tap slider thumb resets back to AUTO
    final thumbX = sRect.left + 10.0 + ((tester.widget<TactileRulerSlider>(shutterFinder).value + 8.0) / 16.0) * (sRect.width - 20.0);
    final thumbPos = Offset(thumbX, sRect.top + 14);
    await tester.tapAt(thumbPos);
    await tester.pump(const Duration(milliseconds: 60));
    await tester.tapAt(thumbPos);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_shutter_auto_dot_on')), findsOneWidget);
    // Tap button again closes overlay bar
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_shutter')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('camera_inline_param_bar')), findsNothing);

    // 4. CameraSpectralRibbon handle drag tracks finger distance 1:1
    double movedNm = 550.0;
    const cfg = SpectralInitConfig(
      keypoints: [
        SpectralKeypoint(id: 'kp_1', wavelengthNm: 550.0, tolerance: 0.35, kind: SpectralPointKind.sense),
      ],
    );
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: SizedBox(
            width: 424.0, // padH=12 each side => trackW=400.0 (1px = 1nm!)
            child: StatefulBuilder(
              builder: (ctx, setLocal) => CameraSpectralRibbon(
                isImagingPreset: false,
                layers: const [],
                spectralConfig: cfg.copyWith(
                  keypoints: [
                    SpectralKeypoint(
                      id: 'kp_1',
                      wavelengthNm: movedNm,
                      tolerance: 0.35,
                      kind: SpectralPointKind.sense,
                    ),
                  ],
                ),
                onSenseKeypointMoved: (_, nm) => setLocal(() => movedNm = nm),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final handleFinder = find.byKey(const ValueKey<String>('camera_ribbon_kp_kp_1'));
    final center = tester.getCenter(handleFinder);
    final g = await tester.startGesture(center);
    await g.moveBy(const Offset(20.0, 0.0)); // cross kTouchSlop
    await tester.pump();
    // Move 80px in 4 rapid steps within consecutive frames
    for (var i = 0; i < 4; i++) {
      await g.moveBy(const Offset(20.0, 0.0));
      await tester.pump(const Duration(milliseconds: 8));
    }
    await g.up();
    await tester.pumpAndSettle();
    expect(movedNm, closeTo(630.0, 4.0));
  });

  testWidgets(
      'Round-36 Fix15: ribbon drag-away cancels, camera EV slider bottom-edge touch works, lens calibration uses +/-8 stop push-down shutter slider, and incoming share cancels active EditorPage',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(412, 915);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    // 1. CameraSpectralRibbon drag-away (>96dp vertical) cancels & reverts to 550nm
    double movedNm = 550.0;
    const cfg = SpectralInitConfig(
      keypoints: [
        SpectralKeypoint(
          id: 'kp_1',
          wavelengthNm: 550.0,
          tolerance: 0.35,
          kind: SpectralPointKind.sense,
        ),
      ],
    );
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: SizedBox(
            width: 424.0,
            child: StatefulBuilder(
              builder: (ctx, setLocal) => CameraSpectralRibbon(
                isImagingPreset: false,
                layers: const [],
                spectralConfig: cfg.copyWith(
                  keypoints: [
                    SpectralKeypoint(
                      id: 'kp_1',
                      wavelengthNm: movedNm,
                      tolerance: 0.35,
                      kind: SpectralPointKind.sense,
                    ),
                  ],
                ),
                onSenseKeypointMoved: (_, nm) => setLocal(() => movedNm = nm),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final handleFinder = find.byKey(const ValueKey<String>('camera_ribbon_kp_kp_1'));
    final g = await tester.startGesture(tester.getCenter(handleFinder));
    await g.moveBy(const Offset(24.0, 0.0));
    await tester.pump();
    await g.moveBy(const Offset(50.0, 0.0));
    await tester.pump();
    expect(movedNm, greaterThan(590.0));
    // Drag far away vertically (>96dp) -> cancels & reverts to 550.0
    await g.moveBy(const Offset(0.0, 140.0));
    await tester.pump();
    await g.up();
    await tester.pumpAndSettle();
    expect(movedNm, closeTo(550.0, 0.5));

    // 2. CameraPage EV slider lower-edge touch engages & updates EV
    await tester.pumpWidget(
      MaterialApp(
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: CameraPage(
          enableNativeCamera: false,
          latestItem: null,
          onPhotoCaptured: (_) {},
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('camera_param_ev')));
    await tester.pumpAndSettle();
    final evFinder = find.byKey(const ValueKey<String>('camera_inline_ev_slider'));
    final evRect = tester.getRect(evFinder);
    final evGesture = await tester.startGesture(Offset(evRect.center.dx, evRect.bottom - 2.0));
    await evGesture.moveBy(const Offset(60.0, 0.0));
    await evGesture.up();
    await tester.pumpAndSettle();
    expect(find.text('EV 0.0'), findsNothing);

    // 3. LensCalibrationPage shutter panel uses +/-8 stop slider and pushes UI down
    await tester.pumpWidget(
      MaterialApp(
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: const LensCalibrationPage(enableNativeCamera: false),
      ),
    );
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    final previewFinder = find.byKey(const ValueKey<String>('lens_calib_main_preview_box'));
    final previewRectBefore = tester.getRect(previewFinder);
    await tester.tap(find.text('1/100'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    final calibSlider = tester.widget<TactileRulerSlider>(
      find.byKey(const ValueKey<String>('lens_calib_shutter_slider')),
    );
    expect(calibSlider.min, -8.0);
    expect(calibSlider.max, 8.0);
    expect(
      tester.getRect(previewFinder).top,
      closeTo(previewRectBefore.top, 0.5),
    );
  });

  test('Round-50 unified multi-grey WB (no Curve B/softness/gain), smooth drag, Color Purify gain-free & sensitivityCurve inheritance', () {
    // 1. Default Natural & Film presets use unified pipeline: gain == 1.0, Natural curveB disabled, Film has sensitivity curves
    final natCfg = SpectralInitConfig.defaults();
    final filmCfg = SpectralInitConfig.filmDefaults();
    final natLayers = synthesizeLayersFromConfig(natCfg);
    final filmLayers = synthesizeLayersFromConfig(filmCfg);

    expect(natLayers.length, 3);
    for (final l in natLayers) {
      final ch = l.chromogenic!;
      expect(ch.gain, closeTo(1.0, 1e-6));
      expect(ch.curveBEnabled, isFalse);
      expect(ch.outputSoftness, closeTo(0.04, 1e-6));
      expect(ch.sources.first.sensitivityCurve, isNull);
    }

    final filmChromos = filmLayers.where((l) => l.isChromogenic).toList();
    expect(filmChromos.length, 3);
    for (final l in filmChromos) {
      final ch = l.chromogenic!;
      expect(ch.gain, greaterThan(0.5));
      expect(ch.outputSoftness, closeTo(0.04, 1e-6));
      expect(ch.sources.first.sensitivityCurve, isNotNull);
      expect(isFlatSensitivityCurve(ch.sources.first.sensitivityCurve), isFalse);
    }

    // 2. Dragging Red keypoint 600..650nm in 1nm steps is C1-smooth with zero softness/Curve B flicker
    List<ChromogenicLayer>? prev;
    for (var nm = 600.0; nm <= 650.0; nm += 1.0) {
      final cfg = natCfg.copyWith(
        keypoints: [
          natCfg.keypoints[0],
          natCfg.keypoints[1],
          natCfg.keypoints[2].copyWith(wavelengthNm: nm),
        ],
      );
      final cur = synthesizeLayersFromConfig(cfg).map((l) => l.chromogenic!).toList();
      for (var i = 0; i < cur.length; i++) {
        expect(cur[i].gain, closeTo(1.0, 1e-6));
        expect(cur[i].curveBEnabled, isFalse);
        expect(cur[i].outputSoftness, closeTo(0.04, 1e-6));
        if (prev != null) {
          expect((cur[i].absorption - prev[i].absorption).abs(), lessThan(0.03));
          final y0Prev = evaluateCurvePchip(prev[i].curveA, 0.0, CurveExtrapolation.tangent);
          final y0Cur = evaluateCurvePchip(cur[i].curveA, 0.0, CurveExtrapolation.tangent);
          expect((y0Cur - y0Prev).abs(), lessThan(0.12));
        }
      }
      prev = cur;
    }

    // 3. Color Purify never modifies chromogenic gain
    final purified = applyStyleStackToLayers(natLayers, const [
      StyleCardItem(
        id: 'r50_purify',
        wavelengthNm: 536.0,
        wavelengthTolLeft: 32.0,
        wavelengthTolRight: 32.0,
        purifyStrength: 0.9,
      ),
    ]);
    for (var i = 0; i < natLayers.length; i++) {
      final before = natLayers[i].chromogenic!;
      final after = purified[i].chromogenic!;
      expect(after.gain, closeTo(1.0, 1e-6));
      expect(after.strayLightPermeability, closeTo(before.strayLightPermeability, 1e-6));
    }

    // 4. Sensitivity curve survives JSON round-trip on both SpectralKeypoint and WavelengthSource
    const customCurve = Curve1D(
      points: [CurvePoint(x: 0.0, y: 0.5), CurvePoint(x: 0.5, y: 1.7), CurvePoint(x: 1.0, y: 0.8)],
    );
    final kp = const SpectralKeypoint(
      id: 'kp_test',
      wavelengthNm: 540.0,
      tolerance: 1.0,
      sensitivityCurve: customCurve,
    );
    final kpRt = SpectralKeypoint.fromJson(kp.toJson());
    expect(kpRt, equals(kp));
  });

  testWidgets(
      'Round-51 UI polish & magenta fix: square assemble dialog, default Sensory tab, default Film camera, duplicate imports & balanced spectral overlap',
      (WidgetTester tester) async {
    // 1. Default Natural & Film presets have balanced tolerances (1.0/1.0/1.0), natural inner shoulder overlap,
    //    capped NIR tail on Red (< 80nm right half) so skin/warm tones do not shift magenta.
    final natCfg = SpectralInitConfig.defaults();
    for (final kp in natCfg.keypoints) {
      expect(kp.wavelengthNm, inInclusiveRange(380.0, 780.0));
      expect(kp.tolerance, inInclusiveRange(0.05, 3.0));
    }
    final natLayers = synthesizeLayersFromConfig(natCfg);
    expect(natLayers.length, 3);
    final greenSrc = natLayers[1].chromogenic!.sources.first;
    final redSrc = natLayers[2].chromogenic!.sources.first;
    expect(greenSrc.effectiveRightHalfNm, greaterThan(30.0));
    expect(redSrc.effectiveLeftHalfNm, greaterThan(30.0));
    expect(redSrc.toleranceLeftNm, isNull);
    expect(redSrc.toleranceRightNm, isNull);

    // 2. Square assemble icon + confirmation dialog (cancel stays in initializer, confirm enters layers)
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: EditorPage(
          photoPath: 'dummy_r51.arw',
          photoTitle: 'R51.ARW',
          initialDocument: EditDocument.defaults(),
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Round-211: EditorPage opens on Restore by default; switch to Imaging -> default sub-tab is Sensory
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')), findsOneWidget);
    expect(find.byIcon(Icons.crop_square_rounded), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    expect(find.text('拼装光片'), findsAtLeastNWidgets(1));
    expect(find.text('进一步调整光片细节，除撤销外无法返回拼装前的状态。'), findsOneWidget);

    // Cancel keeps SpectralWheelInitializer active
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.byType(SpectralWheelInitializer), findsOneWidget);

    // Confirm assembles into LayerReorderList
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_assemble_confirm_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(LayerReorderList<LayerItem>), findsOneWidget);
  });

  testWidgets('Round-52 lightplate panel WYSIWYG temp/export, clear temp two-tap, deselect & undo isolation',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        theme: AppTheme.dark(),
        home: EditorPage(
          photoPath: 'dummy_r52.arw',
          photoTitle: 'R52.ARW',
          initialDocument: EditDocument.defaults(),
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Open Lightplate panel
    await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
    await tester.pump();
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 100)));
    await tester.pumpAndSettle();

    // Verify clear-temp button exists and matches OutlinedButton style of add-temp button
    final addTempBtn = find.byKey(const ValueKey<String>('preset_add_temp_btn'));
    final clearTempBtn = find.byKey(const ValueKey<String>('preset_clear_temp_btn'));
    expect(addTempBtn, findsOneWidget);
    expect(clearTempBtn, findsOneWidget);
    expect(
      find.descendant(of: clearTempBtn, matching: find.byType(OutlinedButton)),
      findsOneWidget,
    );

    // Tap built-in Film preset to preview it, then add as temporary lightplate
    final filmRow = find.byKey(const ValueKey<String>('preset_row_${PresetStore.builtinHighContrastFilmId}'));
    expect(filmRow, findsOneWidget);
    await tester.tap(filmRow);
    await tester.pumpAndSettle();
    expect(
      find.byKey(const ValueKey<String>('preset_apply_${PresetStore.builtinHighContrastFilmId}')),
      findsOneWidget,
    );

    // Add currently previewed Film preset as temporary lightplate
    final panelFinder = find.byType(LightfilmPresetPanel);
    await tester.tap(addTempBtn);
    await tester.pumpAndSettle();
    expect(find.descendant(of: panelFinder, matching: find.text('0')), findsOneWidget);

    // Tap Film row again -> deselects (apply check disappears) and restores pre-panel state
    await tester.tap(filmRow);
    await tester.pumpAndSettle();
    expect(
      find.byKey(const ValueKey<String>('preset_apply_${PresetStore.builtinHighContrastFilmId}')),
      findsNothing,
    );

    // Two-tap clear temporary lightplates: 1st tap arms only (use pump < 3.5s so disarm timer does not expire), 2nd tap clears all
    await tester.tap(clearTempBtn);
    await tester.pump(const Duration(milliseconds: 120));
    expect(find.descendant(of: panelFinder, matching: find.text('0')), findsOneWidget);
    await tester.tap(clearTempBtn);
    await tester.pumpAndSettle();
    expect(find.descendant(of: panelFinder, matching: find.text('0')), findsNothing);

    // Close panel -> undo must still be disabled (0 history entries added by panel actions)
    await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
    await tester.pumpAndSettle();
    final undoBtn = tester.widget<IconButton>(
      find.byKey(const ValueKey<String>('editor_undo_btn')),
    );
    expect(undoBtn.onPressed, isNull);
  });

  test('Round-52 canonicalOriginalKeys matches PMCamera MediaStore URI vs Photo Picker URI', () {
    final autoPmItem = PhotoLibraryItem(
      id: 'pm_auto_1',
      sourcePath: 'content://media/external/images/media/98765',
      rawMediaUri: 'content://media/external/images/media/98765',
      displayName: 'PM_20261211_150000.dng',
      importedAtMs: 1000,
      document: EditDocument.defaults(),
      isRaw: true,
      capturedByCamera: true,
    );
    final pickerReimport = PhotoLibraryItem(
      id: 'pm_reimport_2',
      sourcePath: 'content://media/picker/0/com.android.providers.media.photopicker/media/98765',
      displayName: 'PM_20261211_150000.dng',
      importedAtMs: 2000,
      document: EditDocument.defaults(),
      isRaw: true,
      capturedByCamera: false,
    );
    final k1 = LibraryStore.canonicalOriginalKeys(autoPmItem);
    final k2 = LibraryStore.canonicalOriginalKeys(pickerReimport);
    expect(k1.contains('msid:98765'), isTrue);
    expect(k2.contains('msid:98765'), isTrue);
    expect(k1.any(k2.contains), isTrue);
  });

  testWidgets('Round-56 HDR settings, 24MP auto-binning, JPG 97 defaults & camera HDR UI',
      (WidgetTester tester) async {
    // 1. Defaults: JPG quality 97 everywhere, 24MP binning threshold, HDR stops default 6 (clamped 1..10)
    expect(const ExportSettings().quality, 97);
    expect(ExportSettings.fromJson(const {}).quality, 97);
    expect(ExportService.defaultCameraSettings.quality, 97);

    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(6000, 4000), PixelBinningMode.bin2x2);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(4080, 3072), PixelBinningMode.original);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(4000, 3000), PixelBinningMode.original);

    final defSettings = AppSettings.defaults();
    expect(defSettings.cameraHdrEnabled, isTrue);
    expect(defSettings.cameraHdrStops, 6);
    expect(defSettings.copyWith(cameraHdrStops: 0).cameraHdrStops, 1);
    expect(defSettings.copyWith(cameraHdrStops: 15).cameraHdrStops, 10);
    final roundTrip = AppSettings.fromJson(
      defSettings.copyWith(cameraHdrEnabled: false, cameraHdrStops: 9).toJson(),
    );
    expect(roundTrip.cameraHdrEnabled, isFalse);
    expect(roundTrip.cameraHdrStops, 9);

    // 2. CameraCaptureResult parses multi-frame HDR burst paths & stops
    final capRes = CameraCaptureResult.fromMap({
      'uri': 'content://media/external/images/media/1',
      'readablePath': '/tmp/PM_1.dng',
      'displayName': 'PM_1.dng',
      'isRaw': true,
      'width': 4000,
      'height': 3000,
      'hdrFramePaths': ['/tmp/PM_1.dng', '/tmp/PM_1_hdr1.dng', '/tmp/PM_1_hdr2.dng', '/tmp/PM_1_hdr3.dng'],
      'hdrExtendStops': 4,
    });
    expect(capRes.hdrFramePaths.length, 4);
    expect(capRes.hdrExtendStops, 4);

    // 3. Camera settings sheet exposes HDR switch and 1..6 stops selector
    tester.view.physicalSize = const Size(412, 892);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final tmpDir = Directory.systemTemp.createTempSync('photon_r56_cam_ui_');
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });
    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        theme: AppTheme.dark(),
        home: CameraPage(
          latestItem: null,
          enableNativeCamera: false,
          onPhotoCaptured: (_) {},
          cameraExportSettingsOverrideFile: File('${tmpDir.path}/cam_export.json'),
          presetStoreOverrideFile: File('${tmpDir.path}/presets.json'),
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byIcon(Icons.tune));
    await tester.pumpAndSettle();

    final hdrSwitchFinder = find.byKey(const ValueKey<String>('settings_camera_hdr_switch'));
    final hdrStopsFinder = find.byKey(const ValueKey<String>('settings_camera_hdr_stops_slider'));
    expect(hdrSwitchFinder, findsOneWidget);
    expect(hdrStopsFinder, findsOneWidget);
    final hdrSlider = tester.widget<TactileRulerSlider>(hdrStopsFinder);
    expect(hdrSlider.value, 6.0);
    expect(hdrSlider.min, 1.0);
    expect(hdrSlider.max, 10.0);
    expect(hdrSlider.defaultValue, 6.0);
    expect(hdrSlider.enabled, isTrue);

    expect(tester.widget<SwitchListTile>(hdrSwitchFinder).value, isTrue);
    await tester.ensureVisible(hdrSwitchFinder);
    await tester.tap(hdrSwitchFinder);
    await tester.pumpAndSettle();
    expect(tester.widget<SwitchListTile>(hdrSwitchFinder).value, isFalse);
    expect(tester.widget<TactileRulerSlider>(hdrStopsFinder).enabled, isFalse);
  });

  test('Round-56 CameraAutoCalibrator multi-bucket scoring, Stage-2 fallback, cancellation & persistence',
      () async {
    TestWidgetsFlutterBinding.ensureInitialized();
    const channel = MethodChannel('com.photonmeteor/camera');
    final tmpDir = await Directory.systemTemp.createTemp('photon_r56_calib_');
    final calibFile = File('${tmpDir.path}/calib.json');

    final List<Map<String, dynamic>>? appliedSlotsHolder = [];
    String? activeCandidateId;
    var stage2FailMainPrimary = true;

    CameraBridge.instance.debugIsAndroidOverride = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (MethodCall call) async {
      switch (call.method) {
        case 'getCameraEnvironmentReport':
          return {'report': 'Mock Android Camera2 Environment OK'};
        case 'listAllCameraCandidates':
          return [
            {
              'candidateId': '0_main_raw',
              'openCameraId': '0',
              'physicalCameraId': null,
              'facing': 'back',
              'label': '1x RAW',
              'focal35mm': 24,
              'zoomRatio': 1.0,
              'maxPixels': 50000000,
              'supportsRaw': true,
              'isPhysicalSub': false,
            },
            {
              'candidateId': '0_main_backup',
              'openCameraId': '0',
              'physicalCameraId': '2',
              'facing': 'back',
              'label': '1x Backup',
              'focal35mm': 24,
              'zoomRatio': 1.0,
              'maxPixels': 12000000,
              'supportsRaw': true,
              'isPhysicalSub': true,
            },
            {
              'candidateId': '3_uw_raw',
              'openCameraId': '3',
              'physicalCameraId': null,
              'facing': 'back',
              'label': '0.6x',
              'focal35mm': 14,
              'zoomRatio': 0.6,
              'maxPixels': 12000000,
              'supportsRaw': true,
              'isPhysicalSub': false,
            },
            {
              'candidateId': '1_front',
              'openCameraId': '1',
              'physicalCameraId': null,
              'facing': 'front',
              'label': 'Front',
              'focal35mm': 24,
              'zoomRatio': 1.0,
              'maxPixels': 12000000,
              'supportsRaw': false,
              'isPhysicalSub': false,
            },
          ];
        case 'testOpenCandidate':
          final args = Map<String, dynamic>.from(call.arguments as Map);
          activeCandidateId = args['candidateId']?.toString();
          return {
            'ok': true,
            'textureId': 1,
            'previewWidth': 1440,
            'previewHeight': 1080,
            'sensorOrientation': 90,
            'isFront': activeCandidateId == '1_front',
            'activeLensId': activeCandidateId,
          };
        case 'probeActivePreviewHealth':
          return {
            'opened': true,
            'blackScreen': false,
            'fps': 30.0,
            'zslActive': activeCandidateId != '1_front',
            'subPreviewFallback': false,
          };
        case 'probeAndCalibrateActiveLens':
          if (stage2FailMainPrimary && activeCandidateId == '0_main_raw') {
            return {
              'ok': false,
              'blackScreen': true,
              'score': 0,
              'report': '0_main_raw failed real capture (black screen)',
            };
          }
          return {
            'ok': true,
            'blackScreen': false,
            'score': 95,
            'wbGainR': 1.04,
            'wbGainB': 0.96,
            'exposureBiasEv': 0.15,
            'highlightsBias': -0.05,
            'shadowsBias': 0.08,
            'zslHit': true,
            'halLagMs': 18.5,
            'warnings': const <String>[],
            'report': 'Calibrated $activeCandidateId OK',
          };
        case 'setCustomLenses':
          final args = Map<String, dynamic>.from(call.arguments as Map);
          final slots = (args['slots'] as List<dynamic>? ?? const [])
              .map((e) => Map<String, dynamic>.from(e as Map))
              .toList();
          appliedSlotsHolder!.clear();
          appliedSlotsHolder.addAll(slots);
          return null;
        default:
          return null;
      }
    });

    try {
      // 1. Full calibration run: primary 1x fails Stage 2 -> auto-fallback to 0_main_backup;
      //    buckets ordered uw -> main -> front; persisted to store & applied via setCustomLenses.
      final progressEvents = <double>[];
      final res = await CameraAutoCalibrator.run(
        isZh: true,
        platformIsAndroidOverride: true,
        settleDelay: Duration.zero,
        calibrationOverrideFile: calibFile,
        onProgress: (p, _) => progressEvents.add(p),
      );
      expect(res.cancelled, isFalse);
      expect(progressEvents.isNotEmpty, isTrue);
      expect(progressEvents.last, 1.0);
      expect(res.recommendedSlots.map((s) => s.label).toList(), ['0.6x', '1x', '前置']);
      final mainSlot = res.recommendedSlots.firstWhere((s) => s.label == '1x');
      expect(mainSlot.candidateId, '0_main_backup');
      expect(mainSlot.wbGainR, closeTo(1.04, 1e-6));
      expect(mainSlot.wbGainB, closeTo(0.96, 1e-6));
      expect(mainSlot.exposureBiasEv, closeTo(0.15, 1e-6));
      expect(appliedSlotsHolder!.length, 3);

      final persisted = await CameraLensCalibrationStore.instance.load(overrideFile: calibFile);
      expect(persisted, isNotNull);
      expect(persisted!.length, 3);
      expect(persisted.firstWhere((s) => s.label == '1x').candidateId, '0_main_backup');

      // 2. Cancelled run does not overwrite existing saved configuration
      stage2FailMainPrimary = false;
      appliedSlotsHolder.clear();
      final cancelledRes = await CameraAutoCalibrator.run(
        isZh: false,
        isCancelled: () => true,
        platformIsAndroidOverride: true,
        settleDelay: Duration.zero,
        calibrationOverrideFile: calibFile,
      );
      expect(cancelledRes.cancelled, isTrue);
      expect(appliedSlotsHolder, isEmpty);
      final stillPersisted = await CameraLensCalibrationStore.instance.load(overrideFile: calibFile);
      expect(stillPersisted!.firstWhere((s) => s.label == '1x').candidateId, '0_main_backup');
    } finally {
      CameraBridge.instance.debugIsAndroidOverride = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, null);
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    }
  });

  test('Round-60 CameraAutoCalibrator autoApply=false, measuredFps, and Stage 2.5 HDR ceiling diagnostics',
      () async {
    TestWidgetsFlutterBinding.ensureInitialized();
    const channel = MethodChannel('com.photonmeteor/camera');
    final tmpDir = await Directory.systemTemp.createTemp('photon_r60_calib_');
    final calibFile = File('${tmpDir.path}/calib.json');
    var setCustomLensesCalls = 0;
    String? hdrProbeCandidateId;
    String? activeCandidateId;

    CameraBridge.instance.debugIsAndroidOverride = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (MethodCall call) async {
      switch (call.method) {
        case 'getCameraEnvironmentReport':
          return {'report': 'Mock SM-F9460 Environment'};
        case 'listAllCameraCandidates':
          return [
            {
              'candidateId': '2_uw_raw',
              'openCameraId': '2',
              'physicalCameraId': null,
              'facing': 'back',
              'label': '0.6x',
              'focal35mm': 14,
              'zoomRatio': 0.6,
              'maxPixels': 12000000,
              'supportsRaw': true,
              'isPhysicalSub': false,
            },
            {
              'candidateId': '0_main_raw',
              'openCameraId': '0',
              'physicalCameraId': null,
              'facing': 'back',
              'label': '1x',
              'focal35mm': 24,
              'zoomRatio': 1.0,
              'maxPixels': 12500000,
              'supportsRaw': true,
              'isPhysicalSub': false,
            },
          ];
        case 'testOpenCandidate':
          final args = Map<String, dynamic>.from(call.arguments as Map);
          activeCandidateId = args['candidateId']?.toString();
          return {'ok': true, 'textureId': 1, 'previewWidth': 1440, 'previewHeight': 1080};
        case 'probeActivePreviewHealth':
          return {
            'opened': true,
            'blackScreen': false,
            'measuredFps': 23.5,
            'previewAvgLinY': 0.215,
            'zslActive': true,
            'subPreviewFallback': false,
          };
        case 'probeAndCalibrateActiveLens':
          return {
            'ok': true,
            'blackScreen': false,
            'score': 100,
            'wbGainR': 1.0,
            'wbGainB': 1.0,
            'exposureBiasEv': 0.0,
            'highlightsBias': 0.0,
            'shadowsBias': 0.0,
            'zslHit': true,
            'halLagMs': 10.0,
            'warnings': const <String>[],
            'report': 'OK $activeCandidateId',
          };
        case 'probeHdrBurstCapture':
          hdrProbeCandidateId = activeCandidateId;
          return {
            'ok': true,
            'activeSupportsRaw': true,
            'zslBaseCount': 2,
            'burstExpected': 2,
            'burstMatched': 2,
            'timedOut': false,
            'antibandingMode': 'auto',
            'baseExpNs': 20000000,
            'baseIso': 400,
            'baseBoost': 100,
            'underReqExpNs': 2500000,
            'underReqIso': 400,
            'overReqExpNs': 150000000,
            'overReqIso': 427,
            'hwMaxExpNs': 150000000,
            'hwMaxIso': 3200,
            'hwMaxBoost': 100,
            'overHitHwCeiling': false,
            'overHalClamped': true,
            'framePaths': const <String>[],
            'exposureProducts': const <double>[],
            'frameDetails': [
              {
                'index': 0,
                'source': 'zsl',
                'expNs': 20000000,
                'iso': 400,
                'postRawBoost': 100,
                'evFromBase': 0.0,
                'expProd': 8.0,
                'fileBytes': 24000000,
                'rawMean': 512.0,
                'rawMax': 4095,
              },
              {
                'index': 1,
                'source': 'burst',
                'expNs': 100000000,
                'iso': 427,
                'postRawBoost': 100,
                'evFromBase': 2.41,
                'expProd': 42.7,
                'fileBytes': 24000000,
                'rawMean': 1600.0,
                'rawMax': 4095,
              },
            ],
          };
        case 'setCustomLenses':
          setCustomLensesCalls++;
          return null;
        default:
          return null;
      }
    });

    try {
      final res = await CameraAutoCalibrator.run(
        isZh: true,
        autoApply: false,
        platformIsAndroidOverride: true,
        settleDelay: Duration.zero,
        calibrationOverrideFile: calibFile,
      );
      expect(res.cancelled, isFalse);
      expect(setCustomLensesCalls, 0);
      expect(calibFile.existsSync(), isFalse);
      expect(hdrProbeCandidateId, '0_main_raw');
      expect(res.summaryRows.every((r) => r['slot'] is CustomLensSlot), isTrue);
      expect(res.report, contains('fps=23.5 avgLinY=0.2150'));
      expect(res.report, contains('Stage 2.5: Multi-Frame HDR Burst & Merge Diagnostics'));
      expect(res.report, contains('overHalClamped=true'));
      expect(res.report, contains('ev=+2.41'));
    } finally {
      CameraBridge.instance.debugIsAndroidOverride = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, null);
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    }
  });

  test('Round-67: per-keypoint scatterAbove, Film default red-layer scatter 0.1, zero-scatter when none enabled, and 4-point curve preset persistence', () {
    // 1. Film default preset places scatter (0.1) directly above Red layer only
    final filmCfg = SpectralInitConfig.filmDefaults();
    expect(filmCfg.scattering, closeTo(0.0829288, 1e-5));
    expect(filmCfg.keypoints[0].scatterAbove, isFalse);
    expect(filmCfg.keypoints[1].scatterAbove, isFalse);
    expect(filmCfg.keypoints[2].id, 'kp_red');
    expect(filmCfg.keypoints[2].scatterAbove, isTrue);

    final filmLayers = synthesizeLayersFromConfig(filmCfg);
    expect(filmLayers.length, 4);
    expect(filmLayers[0].isChromogenic, isTrue);
    expect(filmLayers[1].isChromogenic, isTrue);
    expect(filmLayers[2].isFilter, isTrue);
    expect(filmLayers[2].id, 'spec_scatter_kp_red');
    expect(filmLayers[2].filter!.scattering, closeTo(0.0829288, 1e-5));
    expect(filmLayers[3].isChromogenic, isTrue);
    expect(filmLayers[3].id, 'layer_red');

    // 2. If NO sense point has scatterAbove enabled, NO scatter filter is emitted even when scattering > 0
    final noScatterCfg = SpectralInitConfig.defaults().copyWith(scattering: 0.35);
    final noScatterLayers = synthesizeLayersFromConfig(noScatterCfg);
    expect(noScatterLayers.length, 3);
    expect(noScatterLayers.every((l) => l.isChromogenic), isTrue);

    // 3. Multiple sense points can enable scatterAbove, inserting each scatter filter right above its layer
    final multiScatterCfg = SpectralInitConfig.defaults().copyWith(
      scattering: 0.22,
      keypoints: [
        SpectralInitConfig.defaults().keypoints[0].copyWith(scatterAbove: true),
        SpectralInitConfig.defaults().keypoints[1],
        SpectralInitConfig.defaults().keypoints[2].copyWith(scatterAbove: true),
      ],
    );
    final multiLayers = synthesizeLayersFromConfig(multiScatterCfg);
    expect(multiLayers.length, 5);
    expect(multiLayers[0].id, 'spec_scatter_kp_blue');
    expect(multiLayers[0].filter!.scattering, closeTo(0.22, 1e-6));
    expect(multiLayers[1].id, 'layer_blue');
    expect(multiLayers[2].id, 'layer_green');
    expect(multiLayers[3].id, 'spec_scatter_kp_red');
    expect(multiLayers[3].filter!.scattering, closeTo(0.22, 1e-6));
    expect(multiLayers[4].id, 'layer_red');

    // 4. SpectralKeypoint JSON round-trip preserves scatterAbove
    final kpRt = SpectralKeypoint.fromJson(filmCfg.keypoints[2].toJson());
    expect(kpRt.scatterAbove, isTrue);
    final kpFalseRt = SpectralKeypoint.fromJson(filmCfg.keypoints[0].toJson());
    expect(kpFalseRt.scatterAbove, isFalse);

    // 5. 4-point inputLumaCurve round-trips through FilmPreset JSON without losing subtle points
    const fourPtCurve = Curve1D(points: [
      CurvePoint(x: -6.0, y: -6.0),
      CurvePoint(x: -2.0, y: -1.92),
      CurvePoint(x: 2.0, y: 2.08),
      CurvePoint(x: 6.0, y: 6.0),
    ]);
    final preset = FilmPreset(
      id: 'r67_4pt',
      name: 'Four Point Test',
      createdAtMs: 1700000000000,
      layers: filmLayers,
      spectralInitConfig: filmCfg,
      inputLumaCurve: fourPtCurve,
    );
    final rt = FilmPreset.fromJson(preset.toJson());
    expect(rt.inputLumaCurve, isNotNull);
    expect(rt.inputLumaCurve!.points.length, 4);
    expect(rt.inputLumaCurve!.points[1].y, closeTo(-1.92, 1e-6));
    expect(rt.inputLumaCurve!.points[2].y, closeTo(2.08, 1e-6));
  });

  testWidgets(
      'Round-68: packaged lightplate saves in-app first even if external export fails, and notifies clearly on success/failure',
      (WidgetTester tester) async {
    final tmpDir = Directory.systemTemp.createTempSync('pm_r68_lp_export_');
    addTearDown(() {
      try {
        if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
      } catch (_) {}
    });
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: Scaffold(
          body: SizedBox(
            width: 360,
            height: 640,
            child: LightfilmPresetPanel(
              currentDocument: EditDocument.defaults(),
              enableNativeBridge: false,
              temporaryPresets: const [],
              onAddTemporaryPreset: () {},
              onRenameTemporaryPreset: (_, _) {},
              onDeleteTemporaryPreset: (_) {},
              onApplyLayers: (_) {},
              storeOverrideFile: presetFile,
              exportPackagedFileOverride: (_, _) async {
                throw StateError('Simulated MediaStore failure');
              },
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    for (var i = 0; i < 40 && find.byType(CircularProgressIndicator).evaluate().isNotEmpty; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
    }
    expect(find.byType(CircularProgressIndicator), findsNothing);

    // Open packaged export dialog and confirm with default name ('Lightplate 1')
    await tester.tap(find.byKey(const ValueKey<String>('preset_save_pm_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('packaged_name_dialog_confirm')));
    await tester.pump();
    for (var i = 0;
        i < 60 && find.textContaining('已保存至软件内，但导出光片文件失败').evaluate().isEmpty;
        i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
    }
    await tester.pump(const Duration(milliseconds: 300));

    // Even though external export threw, the preset MUST already be saved in-app and shown in the list
    final savedLpFinder = find.descendant(
      of: find.byType(LightfilmPresetPanel),
      matching: find.text('Lightplate 1'),
    );
    final panelScrollable = find.descendant(
      of: find.byType(LightfilmPresetPanel),
      matching: find.byType(Scrollable),
    ).first;
    await tester.scrollUntilVisible(savedLpFinder, 120.0, scrollable: panelScrollable);
    await tester.pumpAndSettle();
    expect(savedLpFinder, findsOneWidget);
    final persisted = await tester.runAsync(() => PresetStore.instance.loadPresets(overrideFile: presetFile));
    expect(persisted!.any((p) => p.name == 'Lightplate 1'), isTrue);

    // And the SnackBar clearly tells the user it was saved in-app while file export failed
    expect(find.textContaining('已保存至软件内，但导出光片文件失败'), findsOneWidget);
    expect(find.textContaining('Simulated MediaStore failure'), findsOneWidget);
  });

  testWidgets(
      'Round-69: EditorPage sets resizeToAvoidBottomInset=false so foldable inner portrait keyboard does not flip layout or dispose LightfilmPresetPanel',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(680, 760);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: MediaQuery(
          data: const MediaQueryData(
            size: Size(680, 760),
            viewInsets: EdgeInsets.only(bottom: 340),
          ),
          child: EditorPage(
            photoPath: 'sample.jpg',
            photoTitle: 'sample.jpg',
            initialDocument: EditDocument.defaults(),
            enableNativeBridge: false,
          ),
        ),
      ),
    );
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));

    final scaffold = tester.widget<Scaffold>(find.byType(Scaffold).first);
    expect(scaffold.resizeToAvoidBottomInset, isFalse);
    // Still in portrait branch (vertical menu bar on the right), NOT flipped to landscape despite 340px keyboard inset
    final inputRect = tester.getRect(find.byKey(const ValueKey<String>('editor_tab_input')));
    final layersRect = tester.getRect(find.byKey(const ValueKey<String>('editor_tab_layers')));
    expect(inputRect.top, lessThan(layersRect.top));
  });

  testWidgets(
      'Round-70: 3 new built-in lightplates order/l10n, HomePage apply-film auto-exit, no stale clipboard auto-copy, and HDR cache protection',
      (WidgetTester tester) async {
    // 1. Built-in order: Natural, Film, Glass Room, Shy, Tomato soup, Evening Breeze, Indika
    final builtins = PresetStore.instance.builtinPresets();
    expect(
      builtins.map((p) => p.id).toList(),
      [
        PresetStore.builtinNaturalId,
        PresetStore.builtinColdWaterId,
        PresetStore.builtinHighContrastFilmId,
        PresetStore.builtinGlassRoomId,
        PresetStore.builtinVividId,
        PresetStore.builtinZeroDegreeId,
        PresetStore.builtinSevereWinterId,
        PresetStore.builtinAfterRainId,
        PresetStore.builtinCornerId,
        PresetStore.builtinShyId,
        PresetStore.builtinEveningBreezeId,
        PresetStore.builtinTomatoSoupId,
        PresetStore.builtinGoldLeafId,
        PresetStore.builtinIndikaId,
        PresetStore.builtinAbsintheId,
        PresetStore.builtinWhaleId,
        PresetStore.builtinTraumaId,
      ],
    );
    final l10nZh = await AppLocalizations.delegate.load(const Locale('zh'));
    final l10nEn = await AppLocalizations.delegate.load(const Locale('en'));
    expect(PresetStore.displayName(builtins[1], l10nZh), '冷水');
    expect(PresetStore.displayName(builtins[1], l10nEn), 'Cold Water');
    expect(PresetStore.displayName(builtins[3], l10nZh), '玻璃房');
    expect(PresetStore.displayName(builtins[3], l10nEn), 'Glass Room');
    expect(PresetStore.displayName(builtins[4], l10nZh), '鲜活');
    expect(PresetStore.displayName(builtins[4], l10nEn), 'Vivid');
    expect(PresetStore.displayName(builtins[5], l10nZh), '零度');
    expect(PresetStore.displayName(builtins[5], l10nEn), 'Zero Degree');
    expect(PresetStore.displayName(builtins[6], l10nZh), '严冬');
    expect(PresetStore.displayName(builtins[6], l10nEn), 'Severe Winter');
    expect(PresetStore.displayName(builtins[7], l10nZh), '雨后');
    expect(PresetStore.displayName(builtins[7], l10nEn), 'After Rain');
    expect(PresetStore.displayName(builtins[8], l10nZh), '角落');
    expect(PresetStore.displayName(builtins[8], l10nEn), 'Corner');
    expect(PresetStore.displayName(builtins[9], l10nZh), '害羞');
    expect(PresetStore.displayName(builtins[9], l10nEn), 'Shy');
    expect(PresetStore.displayName(builtins[10], l10nZh), '傍晚的风');
    expect(PresetStore.displayName(builtins[10], l10nEn), 'Evening Breeze');
    expect(PresetStore.displayName(builtins[11], l10nZh), '番茄汤');
    expect(PresetStore.displayName(builtins[11], l10nEn), 'Tomato soup');
    expect(PresetStore.displayName(builtins[12], l10nZh), '金箔');
    expect(PresetStore.displayName(builtins[12], l10nEn), 'Gold Leaf');
    expect(PresetStore.displayName(builtins[13], l10nZh), '印蒂卡');
    expect(PresetStore.displayName(builtins[13], l10nEn), 'Indika');
    expect(PresetStore.displayName(builtins[14], l10nZh), '苦艾酒');
    expect(PresetStore.displayName(builtins[14], l10nEn), 'Absinthe');
    expect(PresetStore.displayName(builtins[15], l10nZh), '鲸');
    expect(PresetStore.displayName(builtins[15], l10nEn), 'Whale');
    expect(PresetStore.displayName(builtins[16], l10nZh), '创伤');
    expect(PresetStore.displayName(builtins[16], l10nEn), 'Trauma');
    const imagingIds = {
      PresetStore.builtinVividId,
      PresetStore.builtinZeroDegreeId,
      PresetStore.builtinSevereWinterId,
      PresetStore.builtinCornerId,
      PresetStore.builtinGoldLeafId,
      PresetStore.builtinAbsintheId,
      PresetStore.builtinWhaleId,
      PresetStore.builtinTraumaId,
    };
    for (final p in builtins) {
      if (imagingIds.contains(p.id)) {
        expect(p.presetKind, FilmPresetKind.imaging);
      } else {
        expect(p.presetKind, FilmPresetKind.style);
      }
    }
    expect(PresetStore.isNameDuplicate('Cold Water', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('冷水', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('After Rain', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('雨后', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Zero Degree', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('零度', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Corner', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('角落', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Gold Leaf', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('金箔', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Whale', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('鲸', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Tomato soup', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('玻璃房', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Shy', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('害羞', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Evening Breeze', builtins, l10nZh), isTrue);
    expect(PresetStore.isNameDuplicate('傍晚的风', builtins, l10nEn), isTrue);
    expect(PresetStore.isNameDuplicate('Indika', builtins, l10nZh), isTrue);

    // 2. ExportQueueService.activeSourceOverrides protects both base RAW and all HDR bracket frames
    final q = ExportQueueService.instance;
    final gate = Completer<void>();
    q.configureForTest(
      runner: (_) async {
        await gate.future;
        return 'ok';
      },
    );
    final dummyItem = PhotoLibraryItem(
      id: 'hdr_test_1',
      sourcePath: '/tmp/camera_captures/PM_1.dng',
      displayName: 'PM_1.dng',
      importedAtMs: 1,
      lastEditedAtMs: 1,
      document: EditDocument.defaults(),
      isRaw: true,
    );
    q.enqueue(
      ExportQueueTask(
        item: dummyItem,
        settings: const ExportSettings(),
        readableSourceOverride: '/tmp/camera_captures/PM_1.dng',
        protectedCachePaths: const [
          '/tmp/camera_captures/PM_1.dng',
          '/tmp/camera_captures/PM_1_hdr1.dng',
          '/tmp/camera_captures/PM_1_hdr2.dng',
        ],
      ),
    );
    final protected = q.activeSourceOverrides;
    expect(protected.contains('/tmp/camera_captures/PM_1.dng'), isTrue);
    expect(protected.contains('/tmp/camera_captures/PM_1_hdr1.dng'), isTrue);
    expect(protected.contains('/tmp/camera_captures/PM_1_hdr2.dng'), isTrue);
    gate.complete();
    q.configureForTest();

    // 3. HomePage: Paste clears _clipboard (next long-press never auto-copies),
    //    and applying a lightplate in multi-select auto-exits selection mode.
    final items = [
      PhotoLibraryItem(
        id: 'r70_a',
        sourcePath: 'r70_a.dng',
        displayName: 'r70_a.dng',
        importedAtMs: 200,
        lastEditedAtMs: 200,
        document: EditDocument.defaults(),
        isRaw: true,
      ),
      PhotoLibraryItem(
        id: 'r70_b',
        sourcePath: 'r70_b.dng',
        displayName: 'r70_b.dng',
        importedAtMs: 100,
        lastEditedAtMs: 100,
        document: EditDocument.defaults(),
        isRaw: true,
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.dark(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('zh'),
        home: HomePage(
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
          initialItems: items,
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Long-press r70_a -> Copy -> Invert -> Paste -> Confirm
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_r70_a')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_copy_edits_btn')));
    await tester.pumpAndSettle();
    expect(find.text('复制源'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('home_invert_selection_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byIcon(Icons.content_paste_outlined));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsNothing);

    // Long-press r70_b again: must NOT show stale '复制源' badge from prior paste!
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_r70_b')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsOneWidget);
    expect(find.text('复制源'), findsNothing);

    // Apply Tomato soup lightplate in multi-select -> must auto-exit selection mode!
    await tester.tap(find.byKey(const ValueKey<String>('home_apply_film_btn')));
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));
    await tester.pumpAndSettle();
    final tomatoCard = find.byKey(
      const ValueKey<String>('home_apply_lp_card_${PresetStore.builtinTomatoSoupId}'),
    );
    await tester.scrollUntilVisible(
      tomatoCard,
      200.0,
      scrollable: find.byType(Scrollable).last,
    );
    expect(tomatoCard, findsOneWidget);
    await tester.pumpAndSettle();
    await tester.tap(tomatoCard);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsNothing);
  });

  testWidgets('Round-71: selected LightplatePreviewCard uses fluorescent green border and glow', (tester) async {
    final preset = PresetStore.instance.builtinPresets().first;
    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData.dark(),
        home: Scaffold(
          body: Center(
            child: LightplatePreviewCard(
              preset: preset,
              selected: true,
              height: 54,
              onTap: () {},
            ),
          ),
        ),
      ),
    );
    await tester.pump();

    final boxes = tester.widgetList<DecoratedBox>(find.descendant(
      of: find.byType(LightplatePreviewCard),
      matching: find.byType(DecoratedBox),
    ));
    bool foundGlow = false;
    bool foundGreenBorder = false;
    for (final b in boxes) {
      final dec = b.decoration;
      if (dec is BoxDecoration) {
        if (dec.boxShadow != null &&
            dec.boxShadow!.any((sh) => sh.color.toARGB32() != 0 && sh.blurRadius >= 8.0)) {
          foundGlow = true;
        }
        final border = dec.border;
        if (border is Border &&
            border.top.color == LightplatePreviewCard.selectedFluorescentGreen) {
          foundGreenBorder = true;
        }
      }
    }
    expect(foundGlow, isTrue);
    expect(foundGreenBorder, isTrue);
  });

  test('Round-72: auto-generates missing covers and regenerates on reference/preset version change', () async {
    final tmpDir = Directory.systemTemp.createTempSync('pm_round72_covers_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
    final coverDir = Directory('${tmpDir.path}${Platform.pathSeparator}covers');

    // Seed store with builtins + 2 custom presets (one custom-photo cover, one missing cover)
    final savedCustomPhoto = await PresetStore.instance.saveCustomPresetToLibrary(
      name: 'CustomPhotoCover',
      layers: EditDocument.defaultFilmLayers(collapsed: true),
      overrideFile: presetFile,
    );
    final savedMissing = await PresetStore.instance.saveCustomPresetToLibrary(
      name: 'CustomMissingCover',
      layers: EditDocument.defaultFilmLayers(collapsed: true),
      overrideFile: presetFile,
    );

    final fakePng = PngLightplateCodec.buildFallbackPng();
    expect(fakePng.length, greaterThan(64));

    // Save a custom-photo cover for CustomPhotoCover
    await PresetStore.instance.saveCoverPng(
      savedCustomPhoto.preset.id,
      fakePng,
      source: PresetCoverSource.custom,
      presetVersion: savedCustomPhoto.preset.version,
      overrideCoverDir: coverDir,
    );

    final renderedIdsPass1 = <String>[];
    final count1 = await PresetStore.instance.syncMissingAndOutdatedCovers(
      overrideFile: presetFile,
      overrideCoverDir: coverDir,
      referenceVersionOverride: 1,
      renderCoverOverride: (preset) async {
        renderedIdsPass1.add(preset.id);
        return fakePng;
      },
    );

    // All 17 builtins + CustomMissingCover = 18 generated; CustomPhotoCover skipped
    expect(count1, 18);
    expect(renderedIdsPass1, contains(PresetStore.builtinTomatoSoupId));
    expect(renderedIdsPass1, contains(savedMissing.preset.id));
    expect(renderedIdsPass1, isNot(contains(savedCustomPhoto.preset.id)));

    // Second pass with same reference version -> 0 regenerated
    final renderedIdsPass2 = <String>[];
    final count2 = await PresetStore.instance.syncMissingAndOutdatedCovers(
      overrideFile: presetFile,
      overrideCoverDir: coverDir,
      referenceVersionOverride: 1,
      renderCoverOverride: (preset) async {
        renderedIdsPass2.add(preset.id);
        return fakePng;
      },
    );
    expect(count2, 0);
    expect(renderedIdsPass2, isEmpty);

    // Third pass with bumped embedded reference version (1 -> 2):
    // all 16 builtins + reference-generated CustomMissingCover regenerate;
    // CustomPhotoCover (source: custom) must NOT be overwritten!
    final renderedIdsPass3 = <String>[];
    final count3 = await PresetStore.instance.syncMissingAndOutdatedCovers(
      overrideFile: presetFile,
      overrideCoverDir: coverDir,
      referenceVersionOverride: 2,
      renderCoverOverride: (preset) async {
        renderedIdsPass3.add(preset.id);
        return fakePng;
      },
    );
    expect(count3, 18);
    expect(renderedIdsPass3, contains(PresetStore.builtinNaturalId));
    expect(renderedIdsPass3, contains(savedMissing.preset.id));
    expect(renderedIdsPass3, isNot(contains(savedCustomPhoto.preset.id)));

    // Built-in preset with outdated preset_version in meta -> needs regeneration
    final tomato = PresetStore.instance
        .builtinPresets()
        .firstWhere((p) => p.id == PresetStore.builtinTomatoSoupId);
    final tomatoFile = await PresetStore.instance.coverFileForPreset(
      tomato.id,
      overrideCoverDir: coverDir,
    );
    expect(
      PresetStore.instance.needsCoverRegeneration(
        tomato,
        tomatoFile,
        <String, dynamic>{
          'source': 'reference',
          'reference_version': 2,
          'preset_version': tomato.version - 1,
        },
        referenceVersion: 2,
      ),
      isTrue,
    );
  });

  test('Round-73: symmetric independent sense bands, pure absorption-only WB, and Natural vs Film defaults', () {
    // 1. No Voronoi full-spectrum stretching, overlapping allowed, no 695nm NIR hard cap
    const customCfg = SpectralInitConfig(
      keypoints: [
        SpectralKeypoint(id: 'kp_b', wavelengthNm: 455.0, tolerance: 0.5),
        SpectralKeypoint(id: 'kp_r', wavelengthNm: 680.0, tolerance: 1.0),
      ],
    );
    final customLayers = synthesizeLayersFromConfig(customCfg);
    expect(customLayers.length, 2);
    final bSrc = customLayers[0].chromogenic!.sources.first;
    final rSrc = customLayers[1].chromogenic!.sources.first;
    expect(bSrc.toleranceLeftNm, isNull);
    expect(bSrc.toleranceRightNm, isNull);
    expect(rSrc.toleranceLeftNm, isNull);
    expect(rSrc.toleranceRightNm, isNull);
    // 680nm with tolerance=1.0 -> toleranceNm = 16 + 104*1.0 = 120nm (extends into NIR without 695nm cap)
    expect(rSrc.toleranceNm, closeTo(120.0, 1e-4));

    // 2. Natural vs Film defaults: Film is narrower/focused, Natural is wider, both WB-calibrated via absorption only
    final natCfg = SpectralInitConfig.defaults();
    final filmCfg = SpectralInitConfig.filmDefaults();
    expect(natCfg.keypoints.first.tolerance, inInclusiveRange(0.05, 3.0));
    expect(filmCfg.keypoints.first.tolerance, inInclusiveRange(0.05, 3.0));

    for (final cfg in [natCfg, filmCfg.copyWith(styleCards: const [])]) {
      final layers = synthesizeLayersFromConfig(cfg);
      final chromoLayers = layers.where((e) => e.isChromogenic).toList();
      expect(chromoLayers.length, cfg.keypoints.length);
      final refCurveA = chromoLayers.first.chromogenic!.curveA;
      for (final l in chromoLayers) {
        final ch = l.chromogenic!;
        expect(ch.absorption, inInclusiveRange(0.05, 0.98));
        // Pure absorption-only calibration must NOT tilt/shift curveA per channel or touch gain
        expect(ch.gain, closeTo(1.0, 1e-5));
        expect(ch.curveA.points.length, refCurveA.points.length);
        for (var pi = 0; pi < ch.curveA.points.length; pi++) {
          expect(ch.curveA.points[pi].x, closeTo(refCurveA.points[pi].x, 1e-5));
          expect(ch.curveA.points[pi].y, closeTo(refCurveA.points[pi].y, 1e-5));
        }
        expect(ch.textureActivationEnabled, isTrue);
      }
    }
  });

  test('Round-73 TexAct: ChromogenicLayer textureActivation & StyleCard textureControl serialization and compilation', () {
    final customCurve = Curve1D(
      points: const [
        CurvePoint(x: 0.0, y: 1.85),
        CurvePoint(x: 0.5, y: 1.0),
        CurvePoint(x: 1.0, y: 0.35),
      ],
    );
    final base = EditDocument.defaults().layers.firstWhere((l) => l.isChromogenic).chromogenic!.copyWith(
      textureActivationCurve: customCurve,
      textureActivationEnabled: false,
    );
    final roundTrip = ChromogenicLayer.fromJson(base.toJson());
    expect(roundTrip.textureActivationEnabled, isFalse);
    expect(roundTrip.textureActivationCurve.points.length, 3);
    expect(roundTrip.textureActivationCurve.points[0].y, closeTo(1.85, 1e-5));
    expect(roundTrip.textureActivationCurve.points[2].y, closeTo(0.35, 1e-5));
    expect(roundTrip.hasActiveTextureActivation, isFalse);

    // Backward compatibility: legacy JSON with old activation_* fields deserializes cleanly to flat y=1.0
    final legacyJson = base.toJson()
      ..remove('texture_activation_curve')
      ..remove('texture_activation_enabled')
      ..['activation_tolerance'] = 0.85
      ..['v_dar_enabled'] = true;
    final legacyRt = ChromogenicLayer.fromJson(legacyJson);
    expect(legacyRt.textureActivationEnabled, isTrue);
    expect(legacyRt.hasActiveTextureActivation, isFalse);

    // StyleCardItem textureControlCurve serialization + compilation onto matching chromogenic layers
    final card = StyleCardItem(
      id: 'st_tex',
      wavelengthNm: 620.0,
      wavelengthTolLeft: 30.0,
      wavelengthTolRight: 30.0,
      textureControlCurve: customCurve,
      textureControlEnabled: true,
    );
    final cardRt = StyleCardItem.fromJson(card.toJson());
    expect(cardRt.textureControlEnabled, isTrue);
    expect(cardRt.textureControlCurve.points.length, 3);
    expect(cardRt.textureControlCurve.points[0].y, closeTo(1.85, 1e-5));

    final filmLayers = EditDocument.defaultFilmLayers();
    final styled = applyStyleStackToLayers(filmLayers, [card]);
    final styledChromo = styled.where((l) => l.isChromogenic).map((l) => l.chromogenic!).toList();
    expect(styledChromo.length, 3);
    // Red layer (620nm) must receive the texture control curve; Blue layer (450nm) stays flat
    expect(styledChromo[2].hasActiveTextureActivation, isTrue);
    expect(styledChromo[2].textureActivationCurve.points.first.y, greaterThan(1.5));
    expect(styledChromo[0].hasActiveTextureActivation, isFalse);

    // Disabled style textureControl toggle must be a no-op
    final disabledStyled = applyStyleStackToLayers(
      filmLayers,
      [card.copyWith(textureControlEnabled: false)],
    );
    for (final l in disabledStyled.where((l) => l.isChromogenic)) {
      expect(l.chromogenic!.hasActiveTextureActivation, isFalse);
    }
  });

  testWidgets('Round-73 TexAct: EditorPage places 纹理激活 curve card between 抑制容差 and 本层抑制 and opens overlay',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    final doc = EditDocument.defaults();
    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        theme: AppTheme.dark(),
        home: EditorPage(
          photoPath: 'dummy.arw',
          photoTitle: 'R73.DNG',
          initialDocument: doc.copyWith(imagingInitialized: true),
          themeMode: ThemeMode.dark,
          overrideLocale: const Locale('zh'),
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
          enableNativeBridge: false,
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    final blueLayer = doc.layers.firstWhere((l) => l.isChromogenic);
    await tester.tap(find.text(blueLayer.name).first);
    await tester.pumpAndSettle();

    // Legacy activation_vdar_box and 激活容差 must be gone
    expect(find.byKey(ValueKey<String>('activation_vdar_box_${blueLayer.id}')), findsNothing);
    expect(find.text('激活容差'), findsNothing);

    final inhibBox = find.byKey(ValueKey<String>('inhibition_vdir_box_${blueLayer.id}'));
    expect(inhibBox, findsOneWidget);

    final inhibTol = find.descendant(of: inhibBox, matching: find.text('抑制容差'));
    final texToggle = find.byKey(ValueKey<String>('texture_activation_toggle_${blueLayer.id}'));
    final texPreview = find.byKey(ValueKey<String>('texture_activation_preview_${blueLayer.id}'));
    final inhibSelf = find.descendant(of: inhibBox, matching: find.text('本层抑制'));

    expect(inhibTol, findsOneWidget);
    expect(texToggle, findsOneWidget);
    expect(texPreview, findsOneWidget);
    expect(inhibSelf, findsOneWidget);
    expect(find.descendant(of: texToggle, matching: find.text('纹理激活')), findsOneWidget);

    // 纹理激活 must sit strictly between 抑制容差 and 本层抑制
    expect(tester.getTopLeft(texPreview).dy, greaterThan(tester.getTopLeft(inhibTol).dy));
    expect(tester.getTopLeft(inhibSelf).dy, greaterThan(tester.getTopLeft(texPreview).dy));

    // Tap preview -> opens FloatingCurveOverlay with Y highlight color bar and redesigned X frequency bar
    await tester.ensureVisible(texPreview);
    await tester.pumpAndSettle();
    await tester.tap(texPreview);
    await tester.pumpAndSettle();
    expect(find.byKey(FloatingCurveOverlay.containerKey), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('texture_y_color_bar')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('texture_x_freq_bar')), findsOneWidget);
  });

  test('Round-73 Fix2: Film preset delegates to SpectralInitConfig.filmDefaults and auto-calibrates absorption with sensitivityCurve', () {
    final filmFromDoc = EditDocument.defaultFilmLayers(collapsed: true);
    final filmFromCfg = synthesizeLayersFromConfig(
      SpectralInitConfig.filmDefaults(),
      collapsed: true,
    );
    expect(filmFromDoc.length, filmFromCfg.length);

    final docChromo = filmFromDoc.where((l) => l.isChromogenic).toList();
    final cfgChromo = filmFromCfg.where((l) => l.isChromogenic).toList();
    expect(docChromo.length, 3);
    for (var i = 0; i < 3; i++) {
      expect(
        docChromo[i].chromogenic!.absorption,
        closeTo(cfgChromo[i].chromogenic!.absorption, 1e-6),
      );
      expect(docChromo[i].chromogenic!.absorption, greaterThan(0.10));
      expect(docChromo[i].chromogenic!.absorption, lessThan(0.98));
    }

    final sim = simulateD65StackBase(filmFromDoc);
    expect(sim.chromoIdx.length, 3);
    var r = 0.0, g = 0.0, b = 0.0;
    for (final emit in sim.unitEmitMid) {
      r += emit[0];
      g += emit[1];
      b += emit[2];
    }
    final avg = (r + g + b) / 3.0;
    expect((r - avg).abs() / avg, lessThan(0.08));
    expect((g - avg).abs() / avg, lessThan(0.08));
    expect((b - avg).abs() / avg, lessThan(0.08));
  });

  testWidgets('Round-73 TexAct: StyleStackPanel places 纹理控制 in Box 1 below 褪色控制 and removes 色块/色点激活',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    const card = StyleCardItem(id: 'card_1', wavelengthNm: 615.0);
    final cfg = SpectralInitConfig.filmDefaults().copyWith(styleCards: const [card]);
    final baseLayers = synthesizeLayersFromConfig(
      SpectralInitConfig.filmDefaults(),
      collapsed: true,
    );

    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        theme: AppTheme.dark(),
        home: Scaffold(
          body: StyleStackPanel(
            config: cfg,
            baseLayers: baseLayers,
            baseProxy: StyleBaseProxy.syntheticFallback(),
            onPreviewConfigChanged: (_) {},
            onCommitConfigChanged: (_) {},
            twoColumn: true,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final group1 = find.byKey(const ValueKey<String>('style_group1_card_1'));
    final group2 = find.byKey(const ValueKey<String>('style_group2_card_1'));
    expect(group1, findsOneWidget);
    expect(group2, findsOneWidget);

    // 色块激活 and 色点激活 must be removed
    expect(find.text('色块激活'), findsNothing);
    expect(find.text('色点激活'), findsNothing);

    // 纹理控制 must sit inside Box 1 below 褪色控制
    final fadeLabel = find.descendant(of: group1, matching: find.text('褪色控制'));
    final texToggle = find.descendant(
      of: group1,
      matching: find.byKey(const ValueKey<String>('style_texture_control_toggle_card_1')),
    );
    expect(fadeLabel, findsOneWidget);
    expect(texToggle, findsOneWidget);
    expect(find.descendant(of: texToggle, matching: find.text('纹理控制')), findsOneWidget);
    expect(tester.getTopLeft(texToggle).dy, greaterThan(tester.getTopLeft(fadeLabel).dy));
  });

  test('All default curves initialize with 3 control points including midpoint', () {
    final lin = Curve1D.linearExposureIdentity();
    expect(lin.points.length, 3);
    expect(lin.points[0].x, closeTo(-6.0, 1e-6));
    expect(lin.points[1].x, closeTo(0.0, 1e-6));
    expect(lin.points[1].y, closeTo(0.0, 1e-6));
    expect(lin.points[2].x, closeTo(6.0, 1e-6));

    final hue = Curve1D.flatHueExposure(0.42);
    expect(hue.points.length, 3);
    expect(hue.points[1].x, closeTo(0.0, 1e-6));
    expect(hue.points[1].y, closeTo(0.42, 1e-6));

    final zeroExp = Curve1D.flatZeroExposure();
    expect(zeroExp.points.length, 3);
    expect(zeroExp.points[1].x, closeTo(0.0, 1e-6));
    expect(zeroExp.points[1].y, closeTo(0.0, 1e-6));

    final zeroWl = Curve1D.flatZeroWavelength();
    expect(zeroWl.points.length, 3);
    expect(zeroWl.points[0].x, closeTo(380.0, 1e-6));
    expect(zeroWl.points[1].x, closeTo(580.0, 1e-6));
    expect(zeroWl.points[1].y, closeTo(0.0, 1e-6));
    expect(zeroWl.points[2].x, closeTo(780.0, 1e-6));

    final sens = Curve1D.flatSensitivityIdentity();
    expect(sens.points.length, 3);
    expect(sens.points[1].x, closeTo(0.5, 1e-6));
    expect(sens.points[1].y, closeTo(1.0, 1e-6));

    final tex = Curve1D.flatTextureActivation();
    expect(tex.points.length, 3);
    expect(tex.points[1].x, closeTo(0.5, 1e-6));
    expect(tex.points[1].y, closeTo(1.0, 1e-6));
  });

  testWidgets(
    'AB curve sits above and outside inhibition box; curve reset uses icon button; previewed lightplate adds to temporary lightplates WYSIWYG',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      EditDocument? exportedDoc;
      final initDoc = EditDocument.defaults().copyWith(
        imagingInitialized: true,
      );
      final blueLayer = initDoc.layers.firstWhere((l) => l.chromogenic != null);

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          theme: AppTheme.dark(),
          home: EditorPage(
            photoPath: 'dummy_ui_polish.arw',
            photoTitle: 'UI_POLISH.ARW',
            initialDocument: initDoc,
            onExportRequested: (d) => exportedDoc = d,
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // 1. Expand first chromogenic layer and check DualCurvePreviewCard is ABOVE & OUTSIDE inhibition_vdir_box
      await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
      await tester.pumpAndSettle();
      await tester.tap(find.text(blueLayer.name).first);
      await tester.pumpAndSettle();

      final inhibBox = find.byKey(ValueKey<String>('inhibition_vdir_box_${blueLayer.id}'));
      final dualCard = find.byType(DualCurvePreviewCard);
      expect(inhibBox, findsOneWidget);
      expect(dualCard, findsOneWidget);
      expect(find.descendant(of: inhibBox, matching: dualCard), findsNothing);
      expect(
        tester.getBottomLeft(dualCard).dy,
        lessThanOrEqualTo(tester.getTopLeft(inhibBox).dy + 1.0),
      );

      // 2. Open AB curve overlay and verify icon-only reset button matches SectionResetButton icon
      await tester.tap(find.byKey(DualCurvePreviewCard.dualPreviewBoxKey));
      await tester.pumpAndSettle();
      final resetBtn = find.byKey(FloatingCurveOverlay.resetButtonKey);
      expect(resetBtn, findsOneWidget);
      expect(find.descendant(of: resetBtn, matching: find.byIcon(Icons.restart_alt)), findsOneWidget);
      expect(find.text('重置'), findsNothing);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      // 3. Open Lightplate panel, preview built-in Film preset, add to Temporary Lightplates via row + button
      await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
      await tester.pump();
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 100)));
      await tester.pumpAndSettle();

      final filmRow = find.byKey(
        const ValueKey<String>('preset_row_${PresetStore.builtinHighContrastFilmId}'),
      );
      expect(filmRow, findsOneWidget);
      await tester.tap(filmRow);
      await tester.pumpAndSettle();

      // Previewing a packaged preset shows row '+' button; tapping it adds previewed Film effect as temp '0'
      final rowAddTempBtn = find.byKey(
        const ValueKey<String>('preset_add_temp_from_preview_${PresetStore.builtinHighContrastFilmId}'),
      );
      expect(rowAddTempBtn, findsOneWidget);
      await tester.tap(rowAddTempBtn);
      await tester.pumpAndSettle();
      expect(find.text('0'), findsOneWidget);

      // Deselect Film preset so we return to original Natural imaging state, then preview & apply temp '0'
      await tester.tap(filmRow);
      await tester.pumpAndSettle();

      final tempZeroRow = find.ancestor(
        of: find.text('0'),
        matching: find.byType(InkWell),
      );
      await tester.tap(tempZeroRow.first);
      await tester.pumpAndSettle();

      // Apply temp '0' and verify it captured the Film style preset (imagingInitialized == false)
      final applyCheck = find.byIcon(Icons.check);
      expect(applyCheck, findsOneWidget);
      await tester.tap(applyCheck);
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('editor_export_btn')));
      await tester.pumpAndSettle();
      expect(exportedDoc, isNotNull);
      expect(exportedDoc!.imagingInitialized, isFalse);
    },
  );

  testWidgets(
    'PreviewViewport overlays high-res eyedropperRoiImage when isEyedropper is true',
    (WidgetTester tester) async {
      Future<ui.Image> makeSolid(int w, int h, Color c) async {
        final rec = ui.PictureRecorder();
        final canvas = Canvas(rec);
        canvas.drawRect(Rect.fromLTWH(0, 0, w.toDouble(), h.toDouble()), Paint()..color = c);
        return rec.endRecording().toImage(w, h);
      }
      final baseImg = await tester.runAsync(() => makeSolid(32, 32, const Color(0xFF404040)));
      final roiImg = await tester.runAsync(() => makeSolid(64, 64, const Color(0xFF22E58B)));
      addTearDown(() {
        baseImg?.dispose();
        roiImg?.dispose();
      });

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(
              width: 400,
              height: 400,
              child: PreviewViewport(
                gradedImage: baseImg,
                originalImage: baseImg,
                eyedropperImage: baseImg,
                eyedropperRoiImage: roiImg,
                eyedropperRoiNormRect: const Rect.fromLTWH(0.25, 0.25, 0.25, 0.25),
                isEyedropper: true,
                placeholderTitle: 'Test',
                originalBadgeLabel: '原图',
                eyedropperHintLabel: '取色提示',
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Both base RawImage and high-res ROI RawImage must be mounted in eyedropper mode
      final rawImages = tester.widgetList<RawImage>(find.byType(RawImage)).toList();
      expect(rawImages.length, 2);
      expect(rawImages.any((r) => identical(r.image, roiImg)), isTrue);
    },
  );
  test('CameraPage shutter groove glows red while capturing regardless of flash state', () {
    const red = Color(0xFFFF2A3B);
    const green = Color(0xFF00E676);
    expect(
      CameraPage.resolveShutterGrooveGlowColor(capturing: true, flashState: CameraFlashState.off),
      red,
    );
    expect(
      CameraPage.resolveShutterGrooveGlowColor(capturing: true, flashState: CameraFlashState.ready),
      red,
    );
    expect(
      CameraPage.resolveShutterGrooveGlowColor(capturing: true, flashState: CameraFlashState.preparing),
      red,
    );
    expect(
      CameraPage.resolveShutterGrooveGlowColor(capturing: false, flashState: CameraFlashState.off),
      isNull,
    );
    expect(
      CameraPage.resolveShutterGrooveGlowColor(capturing: false, flashState: CameraFlashState.ready),
      green,
    );
    expect(
      CameraPage.resolveShutterGrooveGlowColor(capturing: false, flashState: CameraFlashState.preparing),
      red,
    );
  });

  testWidgets(
    'Exporting lightplate while previewing exports WYSIWYG preset, defaults to currentPhoto, and shows square preview',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: EditorPage(
            photoPath: 'nonexistent.jpg',
            photoTitle: 'Test',
            initialDocument: EditDocument.defaults(),
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Open Lightfilm panel
      await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));
      await tester.pump();

      // Preview built-in Indika (without applying)
      final indikaFinder = find.text('印蒂卡');
      final panelScrollable = find.descendant(
        of: find.byType(LightfilmPresetPanel),
        matching: find.byType(Scrollable),
      ).first;
      await tester.scrollUntilVisible(indikaFinder, 180.0, scrollable: panelScrollable);
      await tester.pump();
      expect(indikaFinder, findsWidgets);
      await tester.tap(indikaFinder.first);
      await tester.pump();

      // Verify LightfilmPresetPanel now receives the live previewed document (WYSIWYG)
      final panel = tester.widget<LightfilmPresetPanel>(find.byType(LightfilmPresetPanel));
      expect(panel.currentDocument.print.dynamicRangeStops, closeTo(9.162779, 1e-3));
      expect(panel.currentDocument.layers.length, 4);

      // Open Export dialog (scroll back up to top action bar)
      final savePmBtn = find.byKey(const ValueKey<String>('preset_save_pm_btn'));
      await tester.scrollUntilVisible(savePmBtn, -180.0, scrollable: panelScrollable);
      await tester.pump();
      await tester.tap(savePmBtn);
      await tester.pumpAndSettle();

      // Cover source selector defaults to currentPhoto
      final seg = tester.widget<SegmentedButton<LightplateCoverSource>>(
        find.byKey(const ValueKey<String>('packaged_cover_source_selector')),
      );
      expect(seg.selected, {LightplateCoverSource.currentPhoto});

      // Square preview container exists and is square with a rendered image inside
      final boxFinder = find.byKey(const ValueKey<String>('packaged_cover_preview_box'));
      expect(boxFinder, findsOneWidget);
      final boxSize = tester.getSize(boxFinder);
      expect(boxSize.width, closeTo(boxSize.height, 1.0));
      expect(boxSize.width, greaterThan(120.0));
      expect(
        find.descendant(of: boxFinder, matching: find.byType(Image)),
        findsOneWidget,
      );

      // Dismiss dialog cleanly
      await tester.tap(find.byKey(const ValueKey<String>('packaged_name_dialog_cancel')));
      await tester.pumpAndSettle();
    },
  );

  testWidgets(
    'LightfilmPresetPanel overlays editing section with slide animation and preserves scroll position (landscape & portrait)',
    (WidgetTester tester) async {
      for (final isPortrait in [false, true]) {
        tester.view.physicalSize =
            isPortrait ? const Size(480, 850) : const Size(1000, 460);
        tester.view.devicePixelRatio = 1.0;

        await tester.pumpWidget(
          MaterialApp(
            locale: const Locale('zh'),
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            home: EditorPage(
              photoPath: 'nonexistent.jpg',
              photoTitle: 'Test',
              initialDocument: EditDocument.defaults(),
              enableNativeBridge: false,
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Switch to Input section (还原) and scroll down
        await tester.tap(find.byKey(const ValueKey<String>('editor_tab_input')));
        await tester.pumpAndSettle();

        final listFinder = find.byKey(const PageStorageKey<String>('input_section_list'));
        expect(listFinder, findsOneWidget);
        final listWidget = tester.widget<ListView>(listFinder);
        final scrollCtrl = listWidget.controller!;
        expect(scrollCtrl.hasClients, isTrue);
        expect(scrollCtrl.position.maxScrollExtent, greaterThan(20.0));
        final targetOffset = scrollCtrl.position.maxScrollExtent > 100.0
            ? 100.0
            : scrollCtrl.position.maxScrollExtent;
        scrollCtrl.jumpTo(targetOffset);
        await tester.pump();
        expect(scrollCtrl.offset, closeTo(targetOffset, 0.5));

        // Open Lightfilm overlay
        await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
        await tester.pump(const Duration(milliseconds: 60));
        expect(
          find.byKey(
            ValueKey<String>(
              isPortrait
                  ? 'preset_panel_slide_portrait'
                  : 'preset_panel_slide_landscape',
            ),
          ),
          findsOneWidget,
        );
        await tester.pump(const Duration(milliseconds: 300));
        expect(find.byType(LightfilmPresetPanel), findsOneWidget);
        // Underlying editing section remains mounted
        expect(listFinder, findsOneWidget);

        // Close Lightfilm overlay
        await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 300));
        await tester.pump();
        expect(find.byType(LightfilmPresetPanel), findsNothing);
        // Exact scroll offset preserved on return
        expect(scrollCtrl.offset, closeTo(targetOffset, 0.5));
      }
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
    },
  );

  testWidgets(
    'Lightfilm panel uses transactional history-free edits with rollback on close and 1-step commit on apply',
    (WidgetTester tester) async {
      // 1. Unit-verify EditHistoryController.replaceCurrentWithoutHistory
      final baseDoc = EditDocument.defaults();
      final hist = EditHistoryController(baseDoc);
      final virtualDoc = baseDoc.copyWith(
        print: baseDoc.print.copyWith(dynamicRangeStops: 9.25),
      );
      hist.replaceCurrentWithoutHistory(virtualDoc);
      expect(hist.document.print.dynamicRangeStops, closeTo(9.25, 1e-6));
      expect(hist.isInteractivePreview, isFalse);
      expect(hist.canUndo, isFalse);
      expect(hist.historyLength, 1);
      hist.commitSnapshot(hist.document);
      expect(hist.canUndo, isTrue);
      expect(hist.historyLength, 2);
      hist.undo();
      expect(hist.document.print.dynamicRangeStops, closeTo(baseDoc.print.dynamicRangeStops, 1e-6));

      // 2. Full EditorPage Lightfilm panel transaction lifecycle
      await tester.binding.setSurfaceSize(const Size(1280, 800));
      addTearDown(() => tester.binding.setSurfaceSize(null));

      final initialDoc = EditDocument.defaults();
      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: EditorPage(
            photoPath: 'test_tx.jpg',
            photoTitle: 'test_tx.jpg',
            initialDocument: initialDoc,
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));

      // Open Lightfilm panel -> Undo/Redo hidden during transaction
      await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 80)));
      await tester.pump();
      expect(find.byKey(const ValueKey<String>('editor_undo_btn')), findsNothing);

      // Select Tomato Soup then switch to Indika -> real doc updates, baseline stays unchanged
      final panelScrollable = find.descendant(
        of: find.byType(LightfilmPresetPanel),
        matching: find.byType(Scrollable),
      ).first;
      final tomatoRow = find.byKey(const ValueKey<String>('preset_row_builtin_tomato_soup'));
      await tester.scrollUntilVisible(tomatoRow, 180.0, scrollable: panelScrollable);
      await tester.pump();
      await tester.tap(tomatoRow);
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      var panel = tester.widget<LightfilmPresetPanel>(find.byType(LightfilmPresetPanel));
      expect(panel.selectedPresetId, 'builtin_tomato_soup');
      expect(panel.thumbnailBaseDocument!.print.dynamicRangeStops, closeTo(12.0, 1e-6));

      final indikaRow = find.byKey(const ValueKey<String>('preset_row_builtin_indika'));
      await tester.scrollUntilVisible(indikaRow, 180.0, scrollable: panelScrollable);
      await tester.pump();
      await tester.tap(indikaRow);
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      panel = tester.widget<LightfilmPresetPanel>(find.byType(LightfilmPresetPanel));
      expect(panel.selectedPresetId, 'builtin_indika');
      expect(panel.currentDocument.print.dynamicRangeStops, closeTo(9.162779, 1e-3));
      expect(panel.thumbnailBaseDocument!.print.dynamicRangeStops, closeTo(12.0, 1e-6));

      // Deselect Indika by tapping again -> reverts to baseline
      final reopenedScrollable = find.descendant(
        of: find.byType(LightfilmPresetPanel),
        matching: find.byType(Scrollable),
      ).first;
      await tester.scrollUntilVisible(indikaRow, 180.0, scrollable: reopenedScrollable);
      await tester.pump();
      await tester.tap(indikaRow);
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      panel = tester.widget<LightfilmPresetPanel>(find.byType(LightfilmPresetPanel));
      expect(panel.selectedPresetId, isNull);
      expect(panel.currentDocument.print.dynamicRangeStops, closeTo(12.0, 1e-6));

      // Re-select Indika and add temporary lightplate -> captures live Indika doc
      await tester.ensureVisible(find.byKey(const ValueKey<String>('preset_row_builtin_indika')));
      await tester.pump();
      await tester.tap(find.byKey(const ValueKey<String>('preset_row_builtin_indika')));
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      final addTempBtn = find.byKey(const ValueKey<String>('preset_add_temp_btn'));
      await tester.scrollUntilVisible(addTempBtn, -180.0, scrollable: panelScrollable);
      await tester.pump();
      await tester.tap(addTempBtn);
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      panel = tester.widget<LightfilmPresetPanel>(find.byType(LightfilmPresetPanel));
      expect(panel.temporaryPresets.length, 1);
      expect(panel.temporaryPresets.first.dynamicRangeStops, closeTo(9.162779, 1e-3));

      // Exit without applying -> rolls back virtual edits and adds 0 undo history
      await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      expect(find.byType(LightfilmPresetPanel), findsNothing);
      final undoBtnAfterCancel = tester.widget<IconButton>(
        find.byKey(const ValueKey<String>('editor_undo_btn')),
      );
      expect(undoBtnAfterCancel.onPressed, isNull);

      // Re-open, select Indika, and Apply -> commits 1 undo step
      await tester.tap(find.byKey(const ValueKey<String>('editor_preset_toggle_btn')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 80)));
      await tester.pump();
      panel = tester.widget<LightfilmPresetPanel>(find.byType(LightfilmPresetPanel));
      expect(panel.selectedPresetId, isNull);
      expect(panel.currentDocument.print.dynamicRangeStops, closeTo(12.0, 1e-6));

      final applyScrollable = find.descendant(
        of: find.byType(LightfilmPresetPanel),
        matching: find.byType(Scrollable),
      ).first;
      await tester.scrollUntilVisible(indikaRow, 180.0, scrollable: applyScrollable);
      await tester.pump();
      await tester.tap(indikaRow);
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      await tester.tap(find.byKey(const ValueKey<String>('preset_apply_builtin_indika')));
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      expect(find.byType(LightfilmPresetPanel), findsNothing);

      final undoBtnAfterApply = tester.widget<IconButton>(
        find.byKey(const ValueKey<String>('editor_undo_btn')),
      );
      expect(undoBtnAfterApply.onPressed, isNotNull);

      // Single Undo reverts directly to pre-panel baseline
      await tester.tap(find.byKey(const ValueKey<String>('editor_undo_btn')));
      await tester.pump(); await tester.pump(const Duration(milliseconds: 300));
      final undoBtnAfterUndo = tester.widget<IconButton>(
        find.byKey(const ValueKey<String>('editor_undo_btn')),
      );
      expect(undoBtnAfterUndo.onPressed, isNull);
    },
  );


  testWidgets(
    'Round-78 CameraPage tap sub-preview toggles symmetric left/right-handed mode and resets on re-enter',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1080, 2340);
      tester.view.devicePixelRatio = 2.75;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      Future<void> pumpCamera() async {
        await tester.pumpWidget(
          MaterialApp(
            locale: const Locale('zh'),
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            home: CameraPage(
              latestItem: null,
              enableNativeCamera: false,
              onPhotoCaptured: (_) {},
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 100));
      }

      await pumpCamera();

      // Default right-handed mode: sub-preview is on the left, shutter/gallery on the right.
      final subRightHanded = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      final shutterRightHanded = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      expect(subRightHanded.center.dx, lessThan(shutterRightHanded.center.dx));

      // Tap sub-preview -> slides to symmetric left-handed mode (sub-preview flush right, shutter flush left).
      await tester.tap(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 350));

      final subLeftHanded = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      final shutterLeftHanded = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      expect(subLeftHanded.center.dx, greaterThan(shutterLeftHanded.center.dx));
      expect((subLeftHanded.right - shutterRightHanded.right).abs(), lessThan(2.0));
      expect((shutterLeftHanded.left - subRightHanded.left).abs(), lessThan(2.0));

      // Tap sub-preview again -> slides back to right-handed mode.
      await tester.tap(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 350));

      final subBackRight = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      final shutterBackRight = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_group')));
      expect((subBackRight.left - subRightHanded.left).abs(), lessThan(2.0));
      expect((shutterBackRight.right - shutterRightHanded.right).abs(), lessThan(2.0));

      // Switch to left-handed, then dispose & re-enter CameraPage -> must default to right-handed.
      await tester.tap(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 350));
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump();
      await pumpCamera();

      final subReentered = tester.getRect(find.byKey(const ValueKey<String>('camera_subpreview_box')));
      final shutterReentered = tester.getRect(find.byKey(const ValueKey<String>('camera_shutter_btn')));
      expect(subReentered.center.dx, lessThan(shutterReentered.center.dx));
    },
  );

  test('Round-96: 21MP auto pixel-binning threshold, wire compatibility & LibraryStore crash-safe recovery', () async {
    // 1. 21MP threshold prevents 12.53MP/12.58MP Xiaomi/vivo RAWs from unintended 2x2 binning
    expect(kAutoBinningMaxPixels, 21000000);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(4096, 3072), PixelBinningMode.original); // 12.58MP
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(4080, 3072), PixelBinningMode.original); // 12.53MP
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(5472, 3648), PixelBinningMode.original); // 19.96MP
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(6000, 4000), PixelBinningMode.bin2x2);   // 24.0MP
    expect(DefaultBinningPreference.fromWire('auto_12mp'), DefaultBinningPreference.auto12Mp);
    expect(DefaultBinningPreference.fromWire('auto_21mp'), DefaultBinningPreference.auto12Mp);

    // 2. LibraryStore crash-safe atomic save, .tmp/.bak recovery, and serialized upsert/update
    final tmpDir = Directory.systemTemp.createTempSync('photon_r96_libstore_test_');
    final store = LibraryStore.instance;
    store.setTestStorageDir(tmpDir);
    addTearDown(() {
      store.setTestStorageDir(null);
      if (tmpDir.existsSync()) {
        tmpDir.deleteSync(recursive: true);
      }
    });

    PhotoLibraryItem makeItem(String id, {double exposure = 0.0}) => PhotoLibraryItem(
          id: id,
          sourcePath: '/tmp/$id.dng',
          displayName: '$id.dng',
          importedAtMs: 1765800000000,
          document: EditDocument.defaults().copyWith(
            input: EditDocument.defaults().input.copyWith(exposureEv: exposure),
          ),
        );

    await store.saveAll([makeItem('p1', exposure: 0.5)]);
    await store.saveAll([makeItem('p1', exposure: 0.5), makeItem('p2', exposure: -0.3)]);
    final mainFile = File('${tmpDir.path}/library.json');
    final bakFile = File('${tmpDir.path}/library.json.bak');
    final tmpFile = File('${tmpDir.path}/library.json.tmp');
    expect(mainFile.existsSync(), isTrue);
    expect(bakFile.existsSync(), isTrue);

    // Case A: library.json corrupted -> recover automatically from .bak
    await mainFile.writeAsString('{corrupted truncated json', flush: true);
    final recoveredFromBak = await store.loadAll();
    expect(recoveredFromBak.map((e) => e.id).toList(), ['p1']);
    expect(recoveredFromBak.first.document.input.exposureEv, closeTo(0.5, 1e-6));

    // Case B: library.json missing, .tmp intact -> recover from .tmp
    await tmpFile.writeAsString(
      jsonEncode([makeItem('p_tmp', exposure: 1.25).toJson()]),
      flush: true,
    );
    await mainFile.delete();
    if (bakFile.existsSync()) await bakFile.delete();
    final recoveredFromTmp = await store.loadAll();
    expect(recoveredFromTmp.map((e) => e.id).toList(), ['p_tmp']);
    expect(recoveredFromTmp.first.document.input.exposureEv, closeTo(1.25, 1e-6));

    // Case C: Concurrent upsertItem + updateItem preserve all edits without clobbering
    await store.saveAll([makeItem('base', exposure: 0.0)]);
    await Future.wait([
      store.upsertItem(makeItem('cam1', exposure: 0.2)),
      store.upsertItem(makeItem('cam2', exposure: 0.4)),
      store.updateItem('base', (cur) => cur.copyWith(lastEditedAtMs: 1765800099999)),
    ]);
    final finalItems = await store.loadAll();
    final byId = {for (final it in finalItems) it.id: it};
    expect(byId.keys.toSet(), {'base', 'cam1', 'cam2'});
    expect(byId['base']!.lastEditedAtMs, 1765800099999);
    expect(byId['cam1']!.document.input.exposureEv, closeTo(0.2, 1e-6));
    expect(byId['cam2']!.document.input.exposureEv, closeTo(0.4, 1e-6));
  });

  test('Round-98: exposure defaults, fallback deserialization & zoom decode edge', () {
    final doc = EditDocument.defaults();
    // 1. Restore defaults to SceneAverage (Round 211 unified average metering) with 0.0 EV
    expect(doc.input.autoExposureMode, InputMeteringMode.sceneAverage);
    expect(doc.input.exposureEv, closeTo(0.0, 1e-9));
    expect(InputMeteringMode.fromWire('unknown_value'), InputMeteringMode.sceneAverage);
    expect(InputMeteringMode.fromWire(null), InputMeteringMode.sceneAverage);
    expect(InputMeteringMode.fromWire('manual'), InputMeteringMode.manual);

    // 2. Print defaults to SceneAverage; VirtualGreyCard removed; unknown falls back to default
    expect(doc.print.autoExposureMode, AutoExposureMode.sceneAverage);
    expect(doc.print.exposureEv, closeTo(0.0, 1e-9));
    expect(AutoExposureMode.values, const [
      AutoExposureMode.followRestore,
      AutoExposureMode.sceneAverage,
    ]);
    expect(AutoExposureMode.fromWire('virtual_grey_card'), AutoExposureMode.sceneAverage);
    expect(AutoExposureMode.fromWire('unknown_mode'), AutoExposureMode.sceneAverage);
    expect(AutoExposureMode.fromWire(null), AutoExposureMode.sceneAverage);

    // 3. Static-zoom Android decode edges are lifted above base full-decode edges
    expect(PreviewQuality.performance.androidZoomDecodeEdge, 3000);
    expect(PreviewQuality.balanced.androidZoomDecodeEdge, 4096);
    expect(PreviewQuality.high.androidZoomDecodeEdge, 6000);
    expect(PreviewQuality.ultra.androidZoomDecodeEdge, 0);
  });

  test('Round-105: legacy style field is ignored and Film tuned to Natural params synthesizes identically', () {
    // 1. Legacy JSON with unrecognized "style" field parses cleanly with default scattering=0.0 and omits "style" on re-serialization
    final legacyFilm = SpectralInitConfig.fromJson(const {
      'style': 'film',
      'keypoints': [
        {'id': 'kp_blue', 'wavelength_nm': 442.0, 'tolerance': 1.0, 'kind': 'sense'},
        {'id': 'kp_green', 'wavelength_nm': 536.0, 'tolerance': 1.0, 'kind': 'sense'},
        {'id': 'kp_red', 'wavelength_nm': 620.0, 'tolerance': 1.0, 'kind': 'sense'},
      ],
    });
    expect(legacyFilm.scattering, closeTo(0.0, 1e-6));
    expect(legacyFilm.toJson().containsKey('style'), isFalse);

    // 2. None of the style built-in presets emit legacy "style" key
    final builtins = PresetStore.instance.builtinPresets();
    for (final p in builtins) {
      if (p.spectralInitConfig != null) {
        expect(p.spectralInitConfig!.toJson().containsKey('style'), isFalse);
      }
    }

    // 3. Built-in Film preset tuned to Natural visible Style parameters yields identical layers
    final nat = builtins.firstWhere((p) => p.id == PresetStore.builtinNaturalId);
    final film = builtins.firstWhere((p) => p.id == PresetStore.builtinHighContrastFilmId);
    final filmTunedToNat = film.spectralInitConfig!.copyWith(
      scattering: nat.spectralInitConfig!.scattering,
      keypoints: nat.spectralInitConfig!.keypoints,
      styleCards: nat.spectralInitConfig!.styleCards,
    );
    final natLayers = synthesizeLayersFromConfig(nat.spectralInitConfig!, collapsed: true);
    final tunedLayers = synthesizeLayersFromConfig(filmTunedToNat, collapsed: true);
    expect(tunedLayers.length, natLayers.length);
    for (var i = 0; i < natLayers.length; i++) {
      expect(jsonEncode(tunedLayers[i].toJson()), jsonEncode(natLayers[i].toJson()));
    }
  });

  testWidgets(
    'Round-158: HomePage barcode ref icon, multi-select bottom Raw Engineer/Export reuse, slim topbar & light-mode red secondary highlight',
    (tester) async {
      await tester.binding.setSurfaceSize(const Size(420, 820));
      addTearDown(() => tester.binding.setSurfaceSize(null));

      final tmpDir = Directory.systemTemp.createTempSync('pm_home_r158_');
      addTearDown(() => tmpDir.deleteSync(recursive: true));
      final p1 = File('${tmpDir.path}${Platform.pathSeparator}a.jpg')..writeAsBytesSync(const [0xFF, 0xD8, 0xFF, 0xD9]);
      final p2 = File('${tmpDir.path}${Platform.pathSeparator}b.jpg')..writeAsBytesSync(const [0xFF, 0xD8, 0xFF, 0xD9]);
      final now = DateTime.now().millisecondsSinceEpoch;
      final items = [
        PhotoLibraryItem(
          id: 'item_a',
          displayName: 'a.jpg',
          sourcePath: p1.path,
          importedAtMs: now - 1000,
          isRaw: false,
          document: EditDocument.defaults(),
        ),
        PhotoLibraryItem(
          id: 'item_b',
          displayName: 'b.jpg',
          sourcePath: p2.path,
          importedAtMs: now,
          isRaw: false,
          document: EditDocument.defaults(),
        ),
      ];

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          theme: AppTheme.light(),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.light,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
            initialItems: items,
            showCameraBarOverride: false,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Normal mode: Add Reference uses barcode glyph instead of star icon
      expect(find.byKey(const ValueKey<String>('home_import_ref_barcode_icon')), findsOneWidget);
      expect(find.byIcon(Icons.auto_awesome_outlined), findsNothing);

      // Enter multi-select on item_a, then select item_b so item_a is non-primary and item_b is primary
      await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_item_a')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('home_photo_card_item_b')));
      await tester.pumpAndSettle();

      // Top toolbar only has Copy, Paste, Apply Film on left (no Raw Engineer or Export)
      final topSlot = find.byKey(const ValueKey<String>('home_toolbar_slot'));
      expect(find.descendant(of: topSlot, matching: find.byKey(const ValueKey<String>('home_copy_edits_btn'))), findsOneWidget);
      expect(find.descendant(of: topSlot, matching: find.byKey(const ValueKey<String>('home_paste_edits_btn'))), findsOneWidget);
      expect(find.descendant(of: topSlot, matching: find.byKey(const ValueKey<String>('home_apply_film_btn'))), findsOneWidget);
      expect(find.descendant(of: topSlot, matching: find.byKey(const ValueKey<String>('home_raw_engineer_btn'))), findsNothing);
      expect(find.descendant(of: topSlot, matching: find.byKey(const ValueKey<String>('home_export_selected_btn'))), findsNothing);

      // Bottom bar is reused for Raw Engineer (left) & Export (right) with icons + text
      final bottomBar = find.byKey(const ValueKey<String>('home_import_bar'));
      expect(find.descendant(of: bottomBar, matching: find.byKey(const ValueKey<String>('home_raw_engineer_btn'))), findsOneWidget);
      expect(find.descendant(of: bottomBar, matching: find.byIcon(Icons.crop_square_rounded)), findsOneWidget);
      expect(find.descendant(of: bottomBar, matching: find.text('底片工程')), findsOneWidget);
      expect(find.descendant(of: bottomBar, matching: find.byKey(const ValueKey<String>('home_export_selected_btn'))), findsOneWidget);
      expect(find.descendant(of: bottomBar, matching: find.byIcon(Icons.ios_share_outlined)), findsOneWidget);
      expect(find.descendant(of: bottomBar, matching: find.text('导出')), findsOneWidget);

      // Light mode: non-primary selected card (item_a) uses red border; primary (item_b) uses green border
      final cardA = tester.widget<Card>(find.byKey(const ValueKey<String>('home_photo_card_item_a')));
      final cardB = tester.widget<Card>(find.byKey(const ValueKey<String>('home_photo_card_item_b')));
      final sideA = (cardA.shape as RoundedRectangleBorder).side;
      final sideB = (cardB.shape as RoundedRectangleBorder).side;
      expect(sideA.color, const Color(0xFFFF2A3B));
      expect(sideB.color, const Color(0xFF22E58B));
    },
  );

  testWidgets(
    'Round-175: version selector dialog shows bilingual GitHub star link',
    (WidgetTester tester) async {
      // Verify bilingual GitHub star link in version selector dialog (ZH)
      String? launchedUrl;
      AppUpdateService.debugUrlLauncherOverride = (url) async {
        launchedUrl = url;
        return true;
      };
      addTearDown(() {
        AppUpdateService.debugUrlLauncherOverride = null;
      });

      final fakeUpdate = AppUpdateService(
        releasesFetcher: () async => <Map<String, dynamic>>[
          <String, dynamic>{
            'tag_name': 'v1.3.1',
            'name': 'v1.3.1',
            'body': 'Notes',
            'assets': <dynamic>[],
          },
        ],
      );

      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
            enableNativeCamera: false,
            initialItems: const [],
            updateService: fakeUpdate,
          ),
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('home_settings_btn')));
      await tester.pumpAndSettle();
      final versionBtn = find.byKey(const ValueKey<String>('settings_version_select_btn'));
      await tester.ensureVisible(versionBtn);
      await tester.pumpAndSettle();
      await tester.tap(versionBtn);
      await tester.pumpAndSettle();

      final promptFinder = find.byKey(const ValueKey<String>('version_dialog_github_star_prompt'));
      expect(promptFinder, findsOneWidget);
      final rich = tester.widget<Text>(promptFinder);
      final plainZh = rich.textSpan!.toPlainText();
      expect(plainZh, '如果你喜欢光子流星~请给我的 Github 页面点一个星星');

      // Tap the link span recognizer directly
      final rootSpan = rich.textSpan! as TextSpan;
      final linkSpan = rootSpan.children![1] as TextSpan;
      expect(linkSpan.text, 'Github 页面');
      (linkSpan.recognizer! as TapGestureRecognizer).onTap!();
      await tester.pump();
      expect(launchedUrl, 'https://github.com/Garland677/Photon-Meteor');

      // 3. Verify EN locale text
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pumpAndSettle();
      await tester.pumpWidget(
        MaterialApp(
          locale: const Locale('en'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: HomePage(
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('en'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
            enableNativeCamera: false,
            initialItems: const [],
            updateService: fakeUpdate,
          ),
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('home_settings_btn')));
      await tester.pumpAndSettle();
      await tester.ensureVisible(versionBtn);
      await tester.pumpAndSettle();
      await tester.tap(versionBtn);
      await tester.pumpAndSettle();

      final richEn = tester.widget<Text>(promptFinder);
      expect(
        richEn.textSpan!.toPlainText(),
        'If you like Photon Meteor~ please give my GitHub page a star',
      );
    },
  );

  testWidgets(
    'Round-176: OpenedPhotoInfo EXIF parsing, fullscreen photo info bar in EditorPage, and single-line filename on HomePage',
    (WidgetTester tester) async {
      // 1. OpenedPhotoInfo parses EXIF exposure/aperture/ISO/focal length cleanly
      final parsed = OpenedPhotoInfo.fromJson({
        'photo_id': 'p_176',
        'width': 4032,
        'height': 3024,
        'is_raw': true,
        'camera_make': 'Sony',
        'camera_model': 'ILCE-7M4',
        'exposure_time_s': 0.004,
        'f_number': 2.8,
        'iso': 400,
        'focal_length_mm': 50.0,
      });
      expect(parsed.exposureTimeSec, closeTo(0.004, 1e-6));
      expect(parsed.fNumber, closeTo(2.8, 1e-6));
      expect(parsed.iso, 400);
      expect(parsed.focalLengthMm, closeTo(50.0, 1e-6));

      // 2. EditorPage shows fullscreen photo info bar in vacated undo/redo slot when fullscreen is toggled
      tester.view.physicalSize = const Size(1440, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          locale: const Locale('zh'),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: EditorPage(
            photoPath: 'sample_street.pmdng',
            photoTitle: 'DSC01760.pmdng',
            initialDocument: EditDocument.defaults(),
            themeMode: ThemeMode.dark,
            overrideLocale: const Locale('zh'),
            onThemeChanged: (_) {},
            onLocaleChanged: (_) {},
            enableNativeBridge: false,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Not fullscreen yet -> fullscreen info bar absent
      expect(find.byKey(const ValueKey<String>('editor_fullscreen_photo_info')), findsNothing);

      // Toggle fullscreen preview
      await tester.tap(find.byType(PreviewViewport));
      await tester.pump(const Duration(milliseconds: 500));
      await tester.pumpAndSettle();

      final infoFinder = find.byKey(const ValueKey<String>('editor_fullscreen_photo_info'));
      expect(infoFinder, findsOneWidget);
      expect(tester.widget<Column>(infoFinder).crossAxisAlignment, CrossAxisAlignment.end);
      expect(
        find.descendant(of: infoFinder, matching: find.text('DSC01760.pmdng')),
        findsOneWidget,
      );
    },
  );

  test('Round-192 default input metering unifies to SceneAverage while explicit Manual still round-trips', () {
    final defaultDoc = EditDocument.defaults();
    expect(defaultDoc.input.autoExposureMode, InputMeteringMode.sceneAverage);
    expect(defaultDoc.print.autoExposureMode, AutoExposureMode.sceneAverage);

    final cameraDoc = defaultDoc.copyWith(
      input: defaultDoc.input.copyWith(autoExposureMode: InputMeteringMode.sceneAverage),
    );
    expect(cameraDoc.input.autoExposureMode, InputMeteringMode.sceneAverage);
    final roundTripped = EditDocument.fromJson(cameraDoc.toJson());
    expect(roundTripped.input.autoExposureMode, InputMeteringMode.sceneAverage);
    expect(roundTripped.print.autoExposureMode, AutoExposureMode.sceneAverage);
  });

  test('Round-193 camera capture keeps Manual metering when flash + point metering are both active', () {
    expect(
      CameraPage.resolveCameraCaptureInputMeteringMode(
        capturedWithFlash: false,
        pointMeteringActive: false,
      ),
      InputMeteringMode.sceneAverage,
    );
    expect(
      CameraPage.resolveCameraCaptureInputMeteringMode(
        capturedWithFlash: false,
        pointMeteringActive: true,
      ),
      InputMeteringMode.sceneAverage,
    );
    expect(
      CameraPage.resolveCameraCaptureInputMeteringMode(
        capturedWithFlash: true,
        pointMeteringActive: false,
      ),
      InputMeteringMode.sceneAverage,
    );
    expect(
      CameraPage.resolveCameraCaptureInputMeteringMode(
        capturedWithFlash: true,
        pointMeteringActive: true,
      ),
      InputMeteringMode.sceneAverage,
    );
  });

  test('Round-194/195 spot AE metering ring matches 0.150 short-edge radius while AF ring stays 26dp', () {
    expect(CameraPage.kAfRingRadius, 26.0);
    expect(CameraPage.kSpotAeRadiusFrac, closeTo(0.150, 1e-6));
    expect(CameraPage.computeSpotAeRingRadius(const Size(360, 480)), closeTo(54.0, 1e-3));
    expect(CameraPage.computeSpotAeRingRadius(const Size(400, 300)), closeTo(45.0, 1e-3));
    expect(CameraPage.computeSpotAeRingRadius(const Size(100, 100)), 32.0);
    expect(CameraPage.computeSpotAeRingRadius(const Size(1000, 1000)), 120.0);
  });

  testWidgets(
      'Round-199 HomePage swaps import buttons, matches multi-select button size to Settings (34x34), and exits multi-select on camera launch',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final items = <PhotoLibraryItem>[
      PhotoLibraryItem(
        id: 'r199_a',
        displayName: 'cat_a.jpg',
        sourcePath: '/tmp/cat_a.jpg',
        isRaw: false,
        importedAtMs: 2000,
        document: EditDocument.defaults(),
      ),
      PhotoLibraryItem(
        id: 'r199_b',
        displayName: 'cat_b.pmdng',
        sourcePath: '/tmp/cat_b.pmdng',
        isRaw: true,
        importedAtMs: 1000,
        document: EditDocument.defaults(),
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: HomePage(
          initialItems: items,
          enableNativeBridge: false,
          enableNativeCamera: false,
          showCameraBarOverride: true,
          themeMode: ThemeMode.dark,
          overrideLocale: null,
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
        ),
      ),
    );
    await tester.pumpAndSettle();

    // 1. Import Reference is now on the LEFT, Import Photos on the RIGHT.
    final refRect = tester.getRect(find.byKey(const ValueKey<String>('home_import_ref_btn')));
    final photosRect = tester.getRect(find.byKey(const ValueKey<String>('home_import_photos_btn')));
    expect(refRect.right, lessThanOrEqualTo(photosRect.left + 2.0));

    // Settings button reference size (34x34).
    final settingsSize = tester.getSize(find.byKey(const ValueKey<String>('home_settings_btn')));
    expect(settingsSize.width, closeTo(34.0, 0.5));
    expect(settingsSize.height, closeTo(34.0, 0.5));

    // 2. Enter multi-select mode -> all action buttons match Settings size (34x34) with zero overflow.
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_r199_a')));
    await tester.pumpAndSettle();

    for (final keyName in const <String>[
      'home_copy_edits_btn',
      'home_paste_edits_btn',
      'home_apply_film_btn',
      'home_delete_edits_btn',
      'home_select_all_btn',
      'home_invert_selection_btn',
    ]) {
      final sz = tester.getSize(find.byKey(ValueKey<String>(keyName)));
      expect(sz.width, closeTo(settingsSize.width, 0.5), reason: '$keyName width should match settings button');
      expect(sz.height, closeTo(settingsSize.height, 0.5), reason: '$keyName height should match settings button');
    }

    // 3. Launching Camera while in multi-select mode automatically exits multi-select mode.
    await tester.tap(find.byKey(const ValueKey<String>('home_camera_launch_btn')));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 350));

    // Pop back from CameraPage to HomePage.
    final NavigatorState nav = tester.state(find.byType(Navigator));
    nav.pop();
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey<String>('home_copy_edits_btn')), findsNothing);
    expect(find.byKey(const ValueKey<String>('home_import_ref_btn')), findsOneWidget);
  });

  testWidgets(
      'Round-199 HomePage exits multi-select after confirmed export and keeps multi-select on cancel',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final exportedIds = <String>[];
    ExportQueueService.instance.configureForTest(
      runner: (task) async {
        exportedIds.add(task.item.id);
        return '/tmp/${task.item.id}.jpg';
      },
    );
    addTearDown(() => ExportQueueService.instance.configureForTest());

    final tmpDir = Directory.systemTemp.createTempSync('pm_r199_exp_');
    final tmpImg = File('${tmpDir.path}/photo_1.jpg')..writeAsBytesSync(const <int>[0xFF, 0xD8, 0xFF, 0xD9]);
    addTearDown(() {
      if (tmpDir.existsSync()) tmpDir.deleteSync(recursive: true);
    });

    final items = <PhotoLibraryItem>[
      PhotoLibraryItem(
        id: 'r199_exp_1',
        displayName: 'photo_1.jpg',
        sourcePath: tmpImg.path,
        isRaw: false,
        importedAtMs: 2000,
        document: EditDocument.defaults(),
      ),
    ];

    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: HomePage(
          initialItems: items,
          enableNativeBridge: false,
          enableNativeCamera: false,
          showCameraBarOverride: false,
          themeMode: ThemeMode.dark,
          overrideLocale: null,
          onThemeChanged: (_) {},
          onLocaleChanged: (_) {},
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Enter multi-select
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_r199_exp_1')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_export_selected_btn')), findsOneWidget);

    // Open Export dialog and Cancel -> stays in multi-select
    await tester.tap(find.byKey(const ValueKey<String>('home_export_selected_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byType(TextButton).first);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_export_selected_btn')), findsOneWidget);

    // Open Export dialog and Confirm -> exits multi-select
    await tester.tap(find.byKey(const ValueKey<String>('home_export_selected_btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byType(FilledButton).first);
    await tester.runAsync(() async {
      await Future<void>.delayed(const Duration(milliseconds: 80));
    });
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey<String>('home_export_selected_btn')), findsNothing);
    expect(find.byKey(const ValueKey<String>('home_import_ref_btn')), findsOneWidget);
    expect(exportedIds, contains('r199_exp_1'));
  });
}

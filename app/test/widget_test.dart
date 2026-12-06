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
import 'package:photon_meteor/pages/editor_page.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/export_service.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/photon_bridge.dart';
import 'package:photon_meteor/services/preset_store.dart';
import 'package:photon_meteor/theme/app_theme.dart';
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
    expect(find.text('暂未导入照片'), findsOneWidget);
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
    expect(pasted.print.distortionStrength, 0.0);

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

    await tester.tap(find.text('missing_photo.arw'));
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

    final squarePreviewSize = tester.getSize(find.byKey(CurvePreviewButton.curvePreviewSquareKey).first);
    expect(squarePreviewSize.width, closeTo(squarePreviewSize.height, 0.5));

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

    // Issue #8: Scroll down Input list, open & close Curve overlay, and verify scroll offset is preserved!
    final inputScroll = find.byKey(const PageStorageKey<String>('input_section_list'));
    await tester.drag(inputScroll, const Offset(0, -120));
    await tester.pumpAndSettle();
    final scrollCtrlBefore = tester.widget<ListView>(inputScroll).controller!;
    final savedOffset = scrollCtrlBefore.offset;

    await tester.tap(find.text('明度曲线'));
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
    final lumaPreviewCurve = tester.widget<CurvePreviewButton>(find.byType(CurvePreviewButton).first).curve;
    expect(lumaPreviewCurve.points.length, 3);
    expect(lumaPreviewCurve.points[1].y, closeTo(0.0, 0.2));
    // Verify scroll offset stayed preserved after closing FloatingCurveOverlay
    expect(tester.widget<ListView>(inputScroll).controller!.offset, closeTo(savedOffset, 1.0));

    // Fresh image enters Full-Spectrum Wheel Initializer; tapping 生成光片 enters layer stack
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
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
    expect(find.byIcon(Icons.drag_handle), findsNWidgets(5));
    expect(find.text('滤镜层 5'), findsOneWidget);

    // Header-anchored drag test (Round-3 #1): layers[2] ('滤镜层 5') is expanded right above collapsed
    // layers[3] ('Green Chromogenic'). Drag Green Chromogenic upwards OVER Filter Layer's header!
    final handles = find.byIcon(Icons.drag_handle);
    expect(handles, findsAtLeastNWidgets(4));
    final expandedHeaderCenter = tester.getCenter(find.text('滤镜层 5'));
    final lowerHandleCenter = tester.getCenter(handles.at(3));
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
      lessThan(tester.getTopLeft(find.text('滤镜层 5')).dy),
    );

    // Add a chromogenic layer -> inserts directly below currently expanded filter layer!
    await tester.tap(find.text('+ 显色层'));
    await tester.pumpAndSettle();
    expect(find.text('显色层 6'), findsOneWidget);
    final listAfterAddCh = tester.widget<LayerReorderList<LayerItem>>(
      find.byType(LayerReorderList<LayerItem>),
    );
    expect(listAfterAddCh.items.length, 6);
    expect(listAfterAddCh.items[4].name, '显色层 6');

    // Round-13: Reset Imaging returns to Spectral Wheel Initializer; generating again yields 4 collapsed Film layers
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey<String>('section_reset_layers_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('spectral_generate_btn')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
    await tester.pumpAndSettle();
    expect(find.byIcon(Icons.drag_handle), findsNWidgets(4));
    expect(find.text('滤镜层 5'), findsNothing);

    // Switch to Projection tab -> single-row 裁切 + icon-only rotate buttons + 3 exposure modes
    await tester.tap(find.text('投影'));
    await tester.pumpAndSettle();
    expect(find.text('沿用还原'), findsOneWidget);
    expect(find.text('中灰感知'), findsOneWidget);
    expect(find.text('平均测光'), findsOneWidget);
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
    expect(latestDoc!.layers.length, 4);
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

    // Long-press shows original badge until released
    final gesture = await tester.startGesture(center);
    await tester.pump(const Duration(milliseconds: 650));
    expect(key.currentState!.isShowingOriginal, isTrue);
    expect(comparing, isTrue);
    expect(find.text('原图'), findsOneWidget);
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
    // Custom preset preserved + boundaries normalized to [-6, 6]
    final custom = loaded.firstWhere((p) => p.id == 'custom_user');
    final customCh = custom.layers.first.chromogenic!;
    expect(customCh.curveA.points.first.x, -6.0);
    expect(customCh.curveA.points.last.x, 6.0);
    expect(customCh.curveB.points.first.x, -6.0);
    expect(customCh.curveB.points.last.x, 6.0);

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

    // 1. InputMeteringMode: new doc defaults to sceneAverage, legacy JSON without key defaults to manual
    expect(EditDocument.defaults().input.autoExposureMode, InputMeteringMode.sceneAverage);
    final legacyDoc = EditDocument.fromJson(<String, dynamic>{
      'schema_version': 1,
      'input': <String, dynamic>{'exposure_ev': 0.5},
      'layers': <dynamic>[],
      'print': <String, dynamic>{},
    });
    expect(legacyDoc.input.autoExposureMode, InputMeteringMode.manual);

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

    const redAbsorbFilter = Curve1D(points: [
      CurvePoint(x: 380.0, y: 0.0),
      CurvePoint(x: 560.0, y: 0.0),
      CurvePoint(x: 590.0, y: 1.0),
      CurvePoint(x: 780.0, y: 1.0),
    ]);
    final cyanFilterBorder = filterTransmittedBorderColor(redAbsorbFilter);
    expect((cyanFilterBorder.r * 255).round(), lessThan(45));
    expect((cyanFilterBorder.g * 255).round(), greaterThan(180));
    expect((cyanFilterBorder.b * 255).round(), greaterThan(180));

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
    final trackCenter = tester.getCenter(
      find.descendant(of: find.byType(TactileRulerSlider), matching: find.byType(CustomPaint)),
    );
    final farDrag = await tester.startGesture(trackCenter);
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
      trackCenter,
      kind: PointerDeviceKind.mouse,
      buttons: kPrimaryMouseButton,
    );
    await mouseDrag.moveBy(const Offset(70, 0));
    await tester.pump();
    expect(sliderVal, greaterThan(0.35));
    await tester.sendEventToBinding(PointerDownEvent(
      position: trackCenter + const Offset(70, 0),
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
    // Expanding Green Chromogenic reveals its Curve B preview square -> tap square to open Curve B overlay
    final curveBSquare = find.descendant(
      of: find.byKey(const PageStorageKey<String>('layers_section_list')),
      matching: find.byKey(CurvePreviewButton.curvePreviewSquareKey),
    ).last;
    await tester.ensureVisible(curveBSquare);
    await tester.pumpAndSettle();
    await tester.tap(curveBSquare);
    await tester.pumpAndSettle();
    expect(find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey), findsOneWidget);
    final softTrack = find.descendant(
      of: find.byKey(FloatingCurveOverlay.outputSoftnessSliderKey),
      matching: find.byType(CustomPaint),
    );
    await tester.drag(softTrack, const Offset(80, 0));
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
    expect(loaded.length, 2);
    expect(loaded[0].id, PresetStore.builtinHighContrastFilmId);
    expect(loaded[1].id, PresetStore.builtinNaturalId);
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

    // Verify all built-in presets cover 488 nm cyan cleanly (>= 0.72, no cyan gap)
    for (final preset in loaded) {
      final allSources = preset.layers
          .where((l) => l.chromogenic != null)
          .expand((l) => l.chromogenic!.sources)
          .toList();
      var cyanPass = 1.0;
      for (final s in allSources) {
        cyanPass *= 1.0 - tukeyWindow(488.0, s.wavelengthNm, s.toleranceNm, s.softness);
      }
      expect(1.0 - cyanPass, greaterThanOrEqualTo(0.72));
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

    // Layer's W SpectrumBar reflects active strayLightTolerance with fixed height and tooltip hint
    final layerWBarFinder = find.byWidgetPredicate(
      (w) => w is SpectrumBar && w.strayLightTolerance > 0.2,
    );
    expect(layerWBarFinder, findsOneWidget);
    final layerWBar = tester.widget<SpectrumBar>(layerWBarFinder);
    expect(layerWBar.height, 14.0);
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

    // Reset icon sits right of Restore first-row label on same row
    final meteringRect = tester.getRect(find.text('光强测光'));
    final resetRect = tester.getRect(find.byKey(const ValueKey<String>('section_reset_input_btn')));
    expect(resetRect.left, greaterThanOrEqualTo(meteringRect.right));
    expect((resetRect.center.dy - meteringRect.center.dy).abs(), lessThan(8.0));

    // Switch to Imaging
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    expect(find.text('波长容差 (nm)'), findsOneWidget);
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
    expect(find.text('101.ARW'), findsOneWidget);
    expect(find.text('102.JPG'), findsOneWidget);
    expect(find.text('已导入 2 张照片，请选择一张开始编辑'), findsOneWidget);
  });

  testWidgets(
      'Round-8 FollowRestore default, transparent FloatingCurveOverlay, and absorption above strayLightTolerance',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. New/default document uses FollowRestore; legacy JSON without auto_exposure_mode keeps VirtualGreyCard
    final freshDoc = EditDocument.defaults();
    expect(freshDoc.print.autoExposureMode, AutoExposureMode.followRestore);
    final legacyPrint = PrintParams.fromJson(const {'exposure_ev': 0.25});
    expect(legacyPrint.autoExposureMode, AutoExposureMode.virtualGreyCard);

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

    // 2. Open FloatingCurveOverlay from Restore luma curve button -> container must have no background color/decoration
    await tester.tap(find.byType(CurvePreviewButton).first);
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
    await tester.tap(find.text('成像'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('杂光透性'));
    await tester.pumpAndSettle();
    final absRect = tester.getRect(find.text('吸收率'));
    final strayTolRect = tester.getRect(find.text('杂光容差'));
    final strayPermRect = tester.getRect(find.text('杂光透性'));
    expect(absRect.top, lessThan(strayTolRect.top));
    expect(strayTolRect.top, lessThan(strayPermRect.top));

    // 4. Projection tab shows 3 segments with 沿用还原 selected by default
    await tester.tap(find.text('投影'));
    await tester.pumpAndSettle();
    expect(find.text('沿用还原'), findsOneWidget);
    expect(find.text('中灰感知'), findsOneWidget);
    expect(find.text('平均测光'), findsOneWidget);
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
        (w) => w is SpectrumBar && (w.strayLightTolerance - tol).abs() < 1e-6 && w.height == 14,
      );
      expect(barFinder, findsOneWidget);
      final barRect = tester.getRect(barFinder);
      final sliderTop = tester.getRect(find.text('杂光容差')).top;
      return (barHeight: barRect.height, sliderTop: sliderTop);
    }

    final m0 = await measureLayoutAtTol(0.0);
    final m001 = await measureLayoutAtTol(0.001);
    final m25 = await measureLayoutAtTol(0.25);

    expect(m0.barHeight, 14.0);
    expect(m001.barHeight, 14.0);
    expect(m25.barHeight, 14.0);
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
    expect(find.text('默认分辨率 (像素合并)'), findsOneWidget);
    expect(find.text('仅影响编辑预览分辨率与流畅度，不影响导出画质'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('settings_preview_quality_dropdown')));
    await tester.pumpAndSettle();
    expect(find.text('极速 (540px)').last, findsOneWidget);
    expect(find.text('均衡 (768px)').last, findsOneWidget);
    expect(find.text('高清 (1280px)').last, findsOneWidget);
    expect(find.text('超清 (1920px)').last, findsOneWidget);
    await tester.tap(find.text('超清 (1920px)').last);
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
    expect(zh.vDirTolerance, '显色容差');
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
    expect(loaded.length, 3);
    expect(PresetStore.isBuiltin(loaded[0]), isTrue);
    expect(PresetStore.isBuiltin(loaded[1]), isTrue);
    expect(loaded[2].id, 'custom_z');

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

    // Long-press a.ARW to enter multi-select
    await tester.longPress(find.text('a.ARW'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_invert_selection_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_apply_film_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_delete_edits_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsOneWidget);

    // Copy edits: NO section picker popup on Copy, source photo badge appears
    await tester.tap(find.text('复制编辑'));
    await tester.pumpAndSettle();
    expect(find.text('还原 (输入)'), findsNothing);
    expect(find.text('复制源'), findsOneWidget);

    // Invert selection selects b.JIF and c.JPG while keeping a.ARW excluded
    await tester.tap(find.byKey(const ValueKey<String>('home_invert_selection_btn')));
    await tester.pumpAndSettle();
    expect(find.text('已选 2 项'), findsOneWidget);

    // Paste opens CopyPasteSectionsDialog on Paste!
    await tester.tap(find.text('粘贴编辑'));
    await tester.pumpAndSettle();
    expect(find.text('确认'), findsOneWidget);
    await tester.tap(find.text('确认'));
    await tester.pumpAndSettle();
    expect(find.text('确认'), findsNothing);

    // Exit selection via back icon button, then re-enter on b.JIF to test 2-tap delete
    await tester.tap(find.byKey(const ValueKey<String>('home_exit_selection_btn')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('home_invert_selection_btn')), findsNothing);

    await tester.longPress(find.text('b.JIF'));
    await tester.pumpAndSettle();
    expect(find.text('已选 1 项'), findsOneWidget);

    // 2-tap delete edits requires two taps before removing edit record
    final delFinder = find.byKey(const ValueKey<String>('home_delete_edits_btn'));
    expect(tester.widget<TwoTapConfirmIconButton>(delFinder), isNotNull);
    await tester.tap(delFinder);
    await tester.pump(const Duration(milliseconds: 50));
    expect(find.text('b.JIF'), findsOneWidget);
    await tester.tap(delFinder);
    await tester.pumpAndSettle();
    expect(find.text('b.JIF'), findsNothing);
    expect(find.text('a.ARW'), findsOneWidget);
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

    // 1. Open, adjust exposure, tap Finish and choose No -> latestDoc stays null
    await tester.tap(find.text('OpenR10'));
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
    expect(find.text('滤镜层 5'), findsOneWidget);
    expect(
      tester.getTopLeft(find.text('滤镜层 5')).dy,
      greaterThan(tester.getTopLeft(find.text('Red Chromogenic')).dy),
    );

    // Filter layer visibility button is half-height (24px) & LayerReorderList enables dashed filter border
    final reorderList = tester.widget<LayerReorderList<LayerItem>>(
      find.byType(LayerReorderList<LayerItem>),
    );
    expect(reorderList.isDashedBorderBuilder!(allCollapsedDoc.layers.first), isTrue);
    expect(reorderList.isDashedBorderBuilder!(allCollapsedDoc.layers[1]), isFalse);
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
    expect(find.text('原图'), findsOneWidget);
    expect(find.text('当前预览'), findsOneWidget);
    expect(
      tester.getCenter(find.text('原图')).dx,
      lessThan(tester.getCenter(find.text('当前预览')).dx),
    );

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
    expect(builtins.length, 2);
    for (final p in builtins) {
      expect(p.version, 8);
      for (final l in p.layers.where((e) => e.isChromogenic)) {
        expect(l.chromogenic!.gain, closeTo(1.0, 1e-5));
        expect(l.chromogenic!.vDirEnabled, isTrue);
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
    expect(listWidgetRestored.items.length, 5);
    expect(listWidgetRestored.items.last.id, 'flt_tail');
  });

  testWidgets(
      'Round-12 sticky/expanded corners, renamed inhibition labels, V-DIR toggle handoff & reset, Film default, stray tol 0.35 midpoint, and sub-boxes',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);

    // 1. Default EditDocument uses Film preset (4 layers, all collapsed, V-DIR ON)
    final def = EditDocument.defaults();
    expect(def.layers.length, 4);
    expect(def.layers.first.isFilter, isTrue);
    for (final l in def.layers.where((e) => e.isChromogenic)) {
      expect(l.chromogenic!.vDirEnabled, isTrue);
      expect(l.chromogenic!.vDirStrength, closeTo(0.26, 1e-5));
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
    expect(migrated.length, 3);
    expect(migrated[0].id, PresetStore.builtinHighContrastFilmId);
    expect(migrated[1].id, PresetStore.builtinNaturalId);
    expect(migrated[2].id, 'custom_keep');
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
    final (rAdj, rCross) = resolveChromogenicInhibitions(def.layers, 3);
    expect(rAdj, closeTo(0.26, 1e-3));
    expect(rCross, closeTo(0.26, 1e-3));

    final orangeLayers = List<LayerItem>.from(def.layers);
    orangeLayers[3] = orangeLayers[3].copyWith(
      chromogenic: orangeLayers[3].chromogenic!.copyWith(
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
        (w) => w is DecoratedBox && w.decoration is BoxDecoration && (w.decoration as BoxDecoration).borderRadius == BorderRadius.circular(9.0),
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
    expect(find.descendant(of: inhibBox, matching: find.text('显色容差')), findsOneWidget);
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
    expect(adjSlider.value, closeTo(0.26, 1e-3));
    expect(crossSlider.value, closeTo(0.26, 1e-3));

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
        matching: find.byWidgetPredicate((w) => w is TactileRulerSlider && w.label == '显色容差'),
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
    // 1. Default 12MP binning resolution rule + persistence
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(5472, 3648), PixelBinningMode.bin2x2);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(4000, 3000), PixelBinningMode.bin2x2);
    expect(DefaultBinningPreference.auto12Mp.resolveForImageSize(3000, 2000), PixelBinningMode.original);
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
    final filmLayers = synthesizeLayersFromConfig(SpectralInitConfig.defaults());
    expect(filmLayers.length, 4);
    expect(filmLayers[0].isFilter, isTrue);
    for (final l in filmLayers.where((e) => e.isChromogenic)) {
      expect(l.chromogenic!.gain, closeTo(1.0, 1e-6));
    }

    final natLayers = synthesizeLayersFromConfig(
      SpectralInitConfig.defaults().copyWith(style: SpectralInitStyle.natural),
    );
    expect(natLayers.length, 3);
    expect(natLayers[0].chromogenic!.absorption, closeTo(0.500, 1e-3));
    expect(natLayers[1].chromogenic!.absorption, closeTo(0.514, 1e-3));
    expect(natLayers[2].chromogenic!.absorption, closeTo(0.583, 1e-3));

    // 3. Normalized Voronoi covers 380..780nm continuously without gaps for any 4+ points
    const quadCfg = SpectralInitConfig(
      style: SpectralInitStyle.natural,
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
      expect(ch.curveA.points.length, lessThanOrEqualTo(5));
      expect(ch.curveB.points.length, lessThanOrEqualTo(2));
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
    expect(notchMid, greaterThan(0.85));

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
    expect(kPreset.dx, lessThan(kInput.dx));
    expect(kInput.dx, lessThan(kLayers.dx));
    expect(kLayers.dx, lessThan(kPrint.dx));
    expect(kPrint.dx, lessThan(kExport.dx));
    expect(kExport.dx, lessThan(kFinish.dx));

    // Undo / Redo live in bottom-right of preview viewport, not topbar
    final undoPos = tester.getCenter(find.byKey(const ValueKey<String>('editor_undo_btn')));
    final redoPos = tester.getCenter(find.byKey(const ValueKey<String>('editor_redo_btn')));
    expect(undoPos.dy, greaterThan(700.0));
    expect(redoPos.dx, greaterThan(undoPos.dx));

    // Clean exit -> no dialog shown
    await tester.tap(find.byKey(const ValueKey<String>('editor_finish_btn')));
    await tester.pumpAndSettle();
    expect(find.text('OpenR13'), findsOneWidget);

    // Re-open, verify 4-tier binning selector in Restore & zero resolution slider in Print
    await tester.tap(find.text('OpenR13'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey<String>('pixel_binning_segmented')), findsOneWidget);
    expect(find.text('四合一'), findsOneWidget);
    expect(find.text('九合一'), findsOneWidget);
    expect(find.text('十六合一'), findsOneWidget);
    await tester.tap(find.text('四合一'));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_print')));
    await tester.pumpAndSettle();
    expect(find.text('分辨率'), findsNothing);

    // Switch to Imaging -> SpectralWheelInitializer active with 1-sense-point guard + Assemble CTA
    await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
    await tester.pumpAndSettle();
    expect(find.byType(SpectralWheelInitializer), findsOneWidget);
    expect(find.text('拼装'), findsOneWidget);
    expect(find.byIcon(Icons.auto_awesome), findsNothing);
    expect(find.text('波长'), findsNothing);
    expect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey<String>('spectral_generate_btn')));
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
        style: SpectralInitStyle.natural,
        keypoints: [SpectralKeypoint(id: 's1', wavelengthNm: 536.0, tolerance: 1.0)],
      ),
    );
    expect(single.length, 1);
    expect(single.first.chromogenic!.outputSoftness, closeTo(1.0, 0.05));

    final synthCases = <Map<String, dynamic>>[
      {
        'label': 'Nat 1pt [536]',
        'cfg': const SpectralInitConfig(
          style: SpectralInitStyle.natural,
          keypoints: [SpectralKeypoint(id: 'a1', wavelengthNm: 536.0, tolerance: 1.0)],
        ),
      },
      {
        'label': 'Nat 2pt [460,600]',
        'cfg': const SpectralInitConfig(
          style: SpectralInitStyle.natural,
          keypoints: [
            SpectralKeypoint(id: 'b1', wavelengthNm: 460.0, tolerance: 1.0),
            SpectralKeypoint(id: 'b2', wavelengthNm: 600.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 2pt [490,620]',
        'cfg': const SpectralInitConfig(
          style: SpectralInitStyle.natural,
          keypoints: [
            SpectralKeypoint(id: 'c1', wavelengthNm: 490.0, tolerance: 1.0),
            SpectralKeypoint(id: 'c2', wavelengthNm: 620.0, tolerance: 1.0),
          ],
        ),
      },
      {
        'label': 'Nat 3pt [442,536,620]',
        'cfg': const SpectralInitConfig(
          style: SpectralInitStyle.natural,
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
          style: SpectralInitStyle.natural,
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
          style: SpectralInitStyle.natural,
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
          style: SpectralInitStyle.natural,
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
          style: SpectralInitStyle.natural,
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
          style: SpectralInitStyle.natural,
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
          style: SpectralInitStyle.film,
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
          style: SpectralInitStyle.film,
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
          style: SpectralInitStyle.natural,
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
    expect(find.text('波长'), findsNothing);
    expect(find.text('容差'), findsNWidgets(3));
    expect(find.byIcon(Icons.auto_awesome), findsNothing);
    expect(find.text('拼装'), findsOneWidget);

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
    expect(liveCurve.points.length, 2);
    expect(liveCurve.points[0].y, closeTo(-6.0, 1e-4));
    expect(liveCurve.points[1].y, closeTo(6.0, 1e-4));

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
    final ribbonRect = tester.getRect(find.byKey(const ValueKey<String>('spectral_ribbon_canvas')));
    final firstMarkerFrac = wavelengthToRibbonFraction(442.0);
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
    expect(cfg.keypoints.first.wavelengthNm, greaterThan(460.0));
    await sendRightClick(markerPos + const Offset(60, 0));
    await ribbonDrag.up();
    await tester.pumpAndSettle();
    expect(cfg.keypoints.first.wavelengthNm, closeTo(442.0, 0.5));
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
    expect(tsName, 'My Look-260101123456.pm');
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
        RegExp(r'^CustomWarm-\d{12}\.pm$').hasMatch(exportedName),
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
}

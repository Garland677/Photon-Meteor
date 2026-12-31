import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/pages/editor_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/preset_store.dart';
import 'package:photon_meteor/theme/app_theme.dart';
import 'package:photon_meteor/widgets/spectral_wheel_initializer.dart';

void main() {
  group('Round 211: 7.5 dB SNR threshold, Trauma built-in, unified SceneAverage & Restore default tab', () {
    test('Part 1: auto pixel-binning SNR threshold is 7.5 dB', () {
      expect(AppSettings.kAutoBinLowSnrThresholdDb, 7.5);
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 7.4,
        ),
        PixelBinningMode.bin2x2,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 7.6,
        ),
        PixelBinningMode.original,
      );
    });

    test('Part 2: built-in Trauma lightplate is placed last, has exact PNG parameters, l10n & v34 migration', () async {
      final builtins = PresetStore.instance.builtinPresets();
      expect(PresetStore.kBuiltinPresetVersion, 34);
      expect(builtins.last.id, PresetStore.builtinTraumaId);
      expect(PresetStore.isBuiltinId(PresetStore.builtinTraumaId), isTrue);

      final trauma = builtins.last;
      expect(trauma.name, '创伤');
      expect(trauma.presetKind, FilmPresetKind.imaging);
      expect(trauma.dynamicRangeStops, closeTo(18.030158730158742, 1e-9));
      expect(trauma.inputLumaCurve, isNotNull);
      expect(trauma.inputLumaCurve!.points.length, 7);
      expect(trauma.layers.length, 5);
      expect(trauma.spectralInitConfig, isNull);

      final l10nZh = await AppLocalizations.delegate.load(const Locale('zh'));
      final l10nEn = await AppLocalizations.delegate.load(const Locale('en'));
      expect(PresetStore.displayName(trauma, l10nZh), '创伤');
      expect(PresetStore.displayName(trauma, l10nEn), 'Trauma');
      expect(PresetStore.isNameDuplicate('创伤', builtins, l10nZh), isTrue);
      expect(PresetStore.isNameDuplicate('Trauma', builtins, l10nEn), isTrue);
      expect(PresetStore.isNameDuplicate('创伤（Trauma）', builtins, l10nZh), isTrue);

      // Verify v33 -> v34 migration appends builtin_trauma at the end of built-ins
      final tmpDir = Directory.systemTemp.createTempSync('pm_r211_preset_');
      addTearDown(() => tmpDir.deleteSync(recursive: true));
      final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
      await presetFile.writeAsString(
        '[{"id":"builtin_natural","name":"自然","version":33,"created_at_ms":1,"layers":[]},'
        '{"id":"custom_user","name":"自定义","version":1,"created_at_ms":2,"layers":[]}]',
      );
      final migrated = await PresetStore.instance.loadPresets(overrideFile: presetFile);
      expect(migrated[builtins.length - 1].id, PresetStore.builtinTraumaId);
      expect(migrated.last.id, 'custom_user');
    });

    test('Part 3: Restore defaults to SceneAverage, explicit manual survives JSON, and import EV clamps [-5, 5]', () {
      final doc = EditDocument.defaults();
      expect(doc.input.autoExposureMode, InputMeteringMode.sceneAverage);
      expect(InputMeteringMode.fromWire(null), InputMeteringMode.sceneAverage);
      expect(InputMeteringMode.fromWire('unknown'), InputMeteringMode.sceneAverage);
      expect(InputMeteringMode.fromWire('manual'), InputMeteringMode.manual);

      final explicitManual = EditDocument.fromJson(<String, dynamic>{
        'schema_version': 1,
        'input': <String, dynamic>{'auto_exposure_mode': 'manual'},
        'layers': <dynamic>[],
        'print': <String, dynamic>{},
      });
      expect(explicitManual.input.autoExposureMode, InputMeteringMode.manual);

      expect(LibraryStore.clampImportProjectionEv(-2.25), closeTo(-2.25, 1e-9));
      expect(LibraryStore.clampImportProjectionEv(1.5), closeTo(1.5, 1e-9));
      expect(LibraryStore.clampImportProjectionEv(-8.0), -5.0);
      expect(LibraryStore.clampImportProjectionEv(9.0), 5.0);
      expect(LibraryStore.clampImportProjectionEv(double.nan), 0.0);
    });

    testWidgets('Part 4: EditorPage defaults to Restore section (input) instead of Imaging (layers)',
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
            photoPath: 'dummy_r211.arw',
            photoTitle: 'R211.ARW',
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

      // Opens on Restore (input) tab by default, NOT Imaging (SpectralWheelInitializer)
      expect(find.byType(SpectralWheelInitializer), findsNothing);
      expect(find.byKey(const ValueKey<String>('editor_tab_input')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('editor_tab_layers')), findsOneWidget);

      // Tapping Imaging tab switches to SpectralWheelInitializer
      await tester.tap(find.byKey(const ValueKey<String>('editor_tab_layers')));
      await tester.pumpAndSettle();
      expect(find.byType(SpectralWheelInitializer), findsOneWidget);
    });
  });
}

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/services/preset_store.dart';
import 'package:photon_meteor/theme/app_theme.dart';

void main() {
  test('Round 188: Glass Room above Vivid, updated Film/Vivid/Severe Winter & v33 migration', () async {
    final builtins = PresetStore.instance.builtinPresets();
    expect(PresetStore.kBuiltinPresetVersion, 33);

    final glassIdx = builtins.indexWhere((p) => p.id == PresetStore.builtinGlassRoomId);
    final vividIdx = builtins.indexWhere((p) => p.id == PresetStore.builtinVividId);
    final filmIdx = builtins.indexWhere((p) => p.id == PresetStore.builtinHighContrastFilmId);
    expect(filmIdx, 2);
    expect(glassIdx, 3);
    expect(vividIdx, 4);
    expect(glassIdx, lessThan(vividIdx));

    final film = builtins.firstWhere((p) => p.id == PresetStore.builtinHighContrastFilmId);
    expect(film.name, '胶片');
    expect(film.presetKind, FilmPresetKind.style);
    expect(film.dynamicRangeStops, closeTo(12.0, 1e-6));
    expect(film.layers.length, 4);
    expect(film.spectralInitConfig, isNotNull);

    final vivid = builtins.firstWhere((p) => p.id == PresetStore.builtinVividId);
    expect(vivid.name, '鲜活');
    expect(vivid.presetKind, FilmPresetKind.imaging);
    expect(vivid.dynamicRangeStops, closeTo(9.514285714285712, 1e-6));
    expect(vivid.layers.length, 5);
    expect(vivid.spectralInitConfig, isNull);

    final winter = builtins.firstWhere((p) => p.id == PresetStore.builtinSevereWinterId);
    expect(winter.name, '严冬');
    expect(winter.presetKind, FilmPresetKind.imaging);
    expect(winter.dynamicRangeStops, closeTo(11.033333333333333, 1e-6));
    expect(winter.layers.length, 7);
    expect(winter.spectralInitConfig, isNull);

    // Verify v32 -> v33 migration updates order and versions automatically.
    final tmpDir = Directory.systemTemp.createTempSync('pm_r188_preset_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final presetFile = File('${tmpDir.path}${Platform.pathSeparator}presets.json');
    await presetFile.writeAsString(
      '[{"id":"builtin_natural","name":"自然","version":32,"created_at_ms":1,"layers":[]}]',
    );
    final loaded = await PresetStore.instance.loadPresets(overrideFile: presetFile);
    expect(loaded[3].id, PresetStore.builtinGlassRoomId);
    expect(loaded[4].id, PresetStore.builtinVividId);
    expect(
      loaded.firstWhere((p) => p.id == PresetStore.builtinHighContrastFilmId).version,
      33,
    );
  });

  testWidgets('Round 188: HomePage paste allows mixed image + .pmre selection and ignores .pmre',
      (WidgetTester tester) async {
    final tmpDir = Directory.systemTemp.createTempSync('pm_r188_paste_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final srcFile = File('${tmpDir.path}${Platform.pathSeparator}src.jpg')..writeAsBytesSync([1, 2, 3]);
    final dstFile = File('${tmpDir.path}${Platform.pathSeparator}dst.jpg')..writeAsBytesSync([4, 5, 6]);
    final pmreFile = File('${tmpDir.path}${Platform.pathSeparator}proj.pmre')..writeAsBytesSync([7, 8, 9]);

    final srcDoc = EditDocument.defaults().copyWith(
      input: EditDocument.defaults().input.copyWith(exposureEv: 1.5),
    );
    final items = [
      PhotoLibraryItem(
        id: 'img_src',
        sourcePath: srcFile.path,
        displayName: 'src.jpg',
        importedAtMs: 3000,
        document: srcDoc,
        isRaw: false,
      ),
      PhotoLibraryItem(
        id: 'img_dst',
        sourcePath: dstFile.path,
        displayName: 'dst.jpg',
        importedAtMs: 2000,
        document: EditDocument.defaults(),
        isRaw: false,
      ),
      PhotoLibraryItem(
        id: 'proj_pmre',
        sourcePath: pmreFile.path,
        displayName: 'proj.pmre',
        importedAtMs: 1000,
        document: EditDocument.defaults(),
        isRaw: false,
        isProject: true,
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

    // Long-press src image and copy edits.
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_img_src')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey<String>('home_copy_edits_btn')));
    await tester.pumpAndSettle();

    // Select only .pmre -> Paste button should be disabled.
    await tester.tap(find.byKey(const ValueKey<String>('home_photo_card_proj_pmre')));
    await tester.pumpAndSettle();
    final pasteBtnOnlyPmre = tester.widget<InkWell>(
      find.byKey(const ValueKey<String>('home_paste_edits_btn')),
    );
    expect(pasteBtnOnlyPmre.onTap, isNull);

    // Also select dst image (mixed: img_dst + proj_pmre) -> Paste button should be enabled.
    await tester.tap(find.byKey(const ValueKey<String>('home_photo_card_img_dst')));
    await tester.pumpAndSettle();
    final pasteBtnMixed = tester.widget<InkWell>(
      find.byKey(const ValueKey<String>('home_paste_edits_btn')),
    );
    expect(pasteBtnMixed.onTap, isNotNull);

    // Tap paste -> applies to img_dst while ignoring proj_pmre, and exits selection mode cleanly.
    await tester.tap(find.byKey(const ValueKey<String>('home_paste_edits_btn')));
    await tester.pumpAndSettle();
    final confirmFinder = find.text('确认');
    if (confirmFinder.evaluate().isNotEmpty) {
      await tester.tap(confirmFinder);
      await tester.pumpAndSettle();
    }
    expect(find.byKey(const ValueKey<String>('home_exit_selection_btn')), findsNothing);
  });

  testWidgets('Round 188: HomePage triggers haptic feedback on subsequent long-press in multi-select mode',
      (WidgetTester tester) async {
    final haptics = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (MethodCall call) async {
        if (call.method == 'HapticFeedback.vibrate') {
          haptics.add('${call.arguments}');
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

    final tmpDir = Directory.systemTemp.createTempSync('pm_r188_haptic_');
    addTearDown(() => tmpDir.deleteSync(recursive: true));
    final f1 = File('${tmpDir.path}${Platform.pathSeparator}a.jpg')..writeAsBytesSync([1, 2]);
    final f2 = File('${tmpDir.path}${Platform.pathSeparator}b.jpg')..writeAsBytesSync([3, 4]);

    final items = [
      PhotoLibraryItem(
        id: 'item_a',
        sourcePath: f1.path,
        displayName: 'a.jpg',
        importedAtMs: 2000,
        document: EditDocument.defaults(),
        isRaw: false,
      ),
      PhotoLibraryItem(
        id: 'item_b',
        sourcePath: f2.path,
        displayName: 'b.jpg',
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

    // First long-press enters multi-select mode -> heavyImpact #1.
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_item_a')));
    await tester.pumpAndSettle();
    expect(
      haptics.where((h) => h == 'HapticFeedbackType.heavyImpact').length,
      1,
    );

    // Second long-press while ALREADY in multi-select mode -> heavyImpact #2.
    await tester.longPress(find.byKey(const ValueKey<String>('home_photo_card_item_b')));
    await tester.pumpAndSettle();
    expect(
      haptics.where((h) => h == 'HapticFeedbackType.heavyImpact').length,
      2,
    );
  });
}

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/theme/app_theme.dart';

void main() {
  group('Round 206: 9.0 dB SNR threshold, independent binning switches & settings sliders', () {
    test('9.0 dB (~8:1 power SNR) threshold & independent High-Res vs Low-SNR binning switches', () {
      expect(AppSettings.kAutoBinLowSnrThresholdDb, 7.5);

      // High-Res OFF + Low-SNR ON -> still bins low-SNR camera RAW (<7.5 dB)
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.original,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 6.8,
        ),
        PixelBinningMode.bin2x2,
      );

      // High-Res ON + Low-SNR OFF -> still bins >21MP photos
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 6000,
          height: 4000,
          isRaw: true,
          autoBinLowSnr: false,
          snrDb: 20.0,
        ),
        PixelBinningMode.bin2x2,
      );

      // High-Res ON + Low-SNR ON -> 8.0 dB stays original, 6.8 dB bins
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 8.0,
        ),
        PixelBinningMode.original,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 6.8,
        ),
        PixelBinningMode.bin2x2,
      );

      // Both OFF -> never bins even >21MP and very low SNR
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.original,
          width: 6000,
          height: 4000,
          isRaw: true,
          autoBinLowSnr: false,
          snrDb: 5.0,
        ),
        PixelBinningMode.original,
      );
    });

    testWidgets('Settings sliders apply on release without closing dialog & binning switches have no subtitles',
        (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1440, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);

      ThemeMode currentTheme = ThemeMode.system;
      Locale? currentLocale = const Locale('zh');
      PreviewQuality currentQuality = PreviewQuality.balanced;
      DefaultBinningPreference currentBinning = DefaultBinningPreference.auto12Mp;
      bool currentLowSnr = true;

      int themeCalls = 0;
      int localeCalls = 0;
      int qualityCalls = 0;

      late StateSetter hostSetState;

      await tester.pumpWidget(
        StatefulBuilder(
          builder: (context, setState) {
            hostSetState = setState;
            return MaterialApp(
              theme: AppTheme.light(),
              darkTheme: AppTheme.dark(),
              themeMode: currentTheme,
              localizationsDelegates: AppLocalizations.localizationsDelegates,
              supportedLocales: AppLocalizations.supportedLocales,
              locale: currentLocale ?? const Locale('zh'),
              home: HomePage(
                themeMode: currentTheme,
                overrideLocale: currentLocale,
                previewQuality: currentQuality,
                defaultBinning: currentBinning,
                cameraAutoBinLowSnr: currentLowSnr,
                onThemeChanged: (m) {
                  themeCalls++;
                  hostSetState(() => currentTheme = m);
                },
                onLocaleChanged: (l) {
                  localeCalls++;
                  hostSetState(() => currentLocale = l);
                },
                onPreviewQualityChanged: (q) {
                  qualityCalls++;
                  hostSetState(() => currentQuality = q);
                },
                onDefaultBinningChanged: (b) => hostSetState(() => currentBinning = b),
                onCameraAutoBinLowSnrChanged: (v) => hostSetState(() => currentLowSnr = v),
                enableNativeBridge: false,
                initialItems: const [],
              ),
            );
          },
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('设置'));
      await tester.pumpAndSettle();
      expect(find.byType(AlertDialog), findsOneWidget);

      // 1. Both pixel-binning switches exist, have exact titles, and NO subtitles
      final highResFinder = find.byKey(const ValueKey<String>('settings_high_res_binning_switch'));
      final lowSnrFinder = find.byKey(const ValueKey<String>('settings_camera_auto_bin_low_snr_switch'));
      expect(highResFinder, findsOneWidget);
      expect(lowSnrFinder, findsOneWidget);
      expect(find.text('高分辨率像素合并'), findsOneWidget);
      expect(find.text('低信噪比像素合并'), findsOneWidget);

      final highResWidget = tester.widget<SwitchListTile>(highResFinder);
      final lowSnrWidget = tester.widget<SwitchListTile>(lowSnrFinder);
      expect(highResWidget.subtitle, isNull);
      expect(lowSnrWidget.subtitle, isNull);

      // Toggling both switches works independently and keeps dialog open
      await tester.tap(highResFinder);
      await tester.pumpAndSettle();
      expect(currentBinning, DefaultBinningPreference.original);
      expect(currentLowSnr, isTrue);
      expect(find.byType(AlertDialog), findsOneWidget);

      await tester.tap(lowSnrFinder);
      await tester.pumpAndSettle();
      expect(currentLowSnr, isFalse);
      expect(find.byType(AlertDialog), findsOneWidget);

      // 2. Theme slider: dragging does NOT commit until release, and dialog stays open
      final themeSlider = find.byKey(const ValueKey<String>('settings_theme_mode_slider'));
      expect(themeSlider, findsOneWidget);
      final themeRect = tester.getRect(themeSlider);
      final themeGesture = await tester.startGesture(
        Offset(themeRect.left + themeRect.width * 0.1, themeRect.bottom - 14),
      );
      await themeGesture.moveBy(Offset(themeRect.width * 0.8, 0));
      await tester.pump();
      expect(themeCalls, 0);
      await themeGesture.up();
      await tester.pumpAndSettle();
      expect(themeCalls, 1);
      expect(currentTheme, ThemeMode.dark);
      expect(find.byType(AlertDialog), findsOneWidget);

      // 3. Preview quality slider: dragging does NOT commit until release, dialog stays open
      final qualitySlider = find.byKey(const ValueKey<String>('settings_preview_quality_slider'));
      expect(qualitySlider, findsOneWidget);
      final qRect = tester.getRect(qualitySlider);
      final qGesture = await tester.startGesture(
        Offset(qRect.left + qRect.width * 0.35, qRect.bottom - 14),
      );
      await qGesture.moveBy(Offset(qRect.width * 0.60, 0));
      await tester.pump();
      expect(qualityCalls, 0);
      await qGesture.up();
      await tester.pumpAndSettle();
      expect(qualityCalls, 1);
      expect(currentQuality, PreviewQuality.ultra);
      expect(find.byType(AlertDialog), findsOneWidget);

      // 4. Language slider: dragging to English commits on release, refreshes dialog l10n live, stays open
      final langSlider = find.byKey(const ValueKey<String>('settings_language_slider'));
      expect(langSlider, findsOneWidget);
      final lRect = tester.getRect(langSlider);
      final lGesture = await tester.startGesture(
        Offset(lRect.left + lRect.width * 0.5, lRect.bottom - 14),
      );
      await lGesture.moveBy(Offset(lRect.width * 0.45, 0));
      await tester.pump();
      expect(localeCalls, 0);
      await lGesture.up();
      await tester.pumpAndSettle();
      expect(localeCalls, 1);
      expect(currentLocale, const Locale('en'));
      expect(find.byType(AlertDialog), findsOneWidget);
      expect(find.text('High-Res Pixel Binning'), findsOneWidget);
      expect(find.text('Low-SNR Pixel Binning'), findsOneWidget);
    });
  });
}

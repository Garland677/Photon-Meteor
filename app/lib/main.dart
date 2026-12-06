import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'l10n/app_localizations.dart';
import 'pages/home_page.dart';
import 'services/app_settings_store.dart';
import 'theme/app_theme.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  if (Platform.isAndroid) {
    await SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
  }
  await SystemChrome.setPreferredOrientations([
    DeviceOrientation.landscapeLeft,
    DeviceOrientation.landscapeRight,
  ]);
  final initialSettings = await AppSettingsStore.instance.load();
  runApp(PhotonMeteorApp(initialSettings: initialSettings));
}

class PhotonMeteorApp extends StatefulWidget {
  const PhotonMeteorApp({
    super.key,
    this.enableNativeProbe = true,
    this.initialSettings,
  });

  final bool enableNativeProbe;
  final AppSettings? initialSettings;

  @override
  State<PhotonMeteorApp> createState() => _PhotonMeteorAppState();
}

class _PhotonMeteorAppState extends State<PhotonMeteorApp> {
  late ThemeMode _themeMode = widget.initialSettings?.themeMode ?? ThemeMode.dark;
  late Locale? _overrideLocale = widget.initialSettings?.overrideLocale;
  late PreviewQuality _previewQuality =
      widget.initialSettings?.previewQuality ?? PreviewQuality.platformDefault;
  late DefaultBinningPreference _defaultBinning =
      widget.initialSettings?.defaultBinning ?? DefaultBinningPreference.auto12Mp;
  late String? _windowsLightplateDir = widget.initialSettings?.windowsLightplateDir;

  @override
  void initState() {
    super.initState();
    if (widget.enableNativeProbe && widget.initialSettings == null) {
      _loadSavedSettings();
    }
  }

  Future<void> _loadSavedSettings() async {
    final s = await AppSettingsStore.instance.load();
    if (!mounted) return;
    setState(() {
      _themeMode = s.themeMode;
      _overrideLocale = s.overrideLocale;
      _previewQuality = s.previewQuality;
      _defaultBinning = s.defaultBinning;
      _windowsLightplateDir = s.windowsLightplateDir;
    });
  }

  void _persistSettings() {
    if (!widget.enableNativeProbe) return;
    AppSettingsStore.instance.save(
      AppSettings(
        themeMode: _themeMode,
        overrideLocale: _overrideLocale,
        previewQuality: _previewQuality,
        defaultBinning: _defaultBinning,
        windowsLightplateDir: _windowsLightplateDir,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      debugShowCheckedModeBanner: false,
      title: 'Photon Meteor',
      theme: AppTheme.light(),
      darkTheme: AppTheme.dark(),
      themeMode: _themeMode,
      locale: _overrideLocale,
      localizationsDelegates: AppLocalizations.localizationsDelegates,
      supportedLocales: AppLocalizations.supportedLocales,
      builder: (context, child) {
        final isDark = Theme.of(context).brightness == Brightness.dark;
        final overlayStyle = SystemUiOverlayStyle(
          statusBarColor: Colors.transparent,
          systemNavigationBarColor: Colors.transparent,
          systemNavigationBarDividerColor: Colors.transparent,
          statusBarIconBrightness: isDark ? Brightness.light : Brightness.dark,
          systemNavigationBarIconBrightness: isDark ? Brightness.light : Brightness.dark,
          statusBarBrightness: isDark ? Brightness.dark : Brightness.light,
          systemNavigationBarContrastEnforced: false,
        );
        return AnnotatedRegion<SystemUiOverlayStyle>(
          value: overlayStyle,
          child: child ?? const SizedBox.shrink(),
        );
      },
      home: HomePage(
        themeMode: _themeMode,
        overrideLocale: _overrideLocale,
        previewQuality: _previewQuality,
        defaultBinning: _defaultBinning,
        windowsLightplateDir: _windowsLightplateDir,
        onThemeChanged: (mode) {
          setState(() => _themeMode = mode);
          _persistSettings();
        },
        onLocaleChanged: (locale) {
          setState(() => _overrideLocale = locale);
          _persistSettings();
        },
        onPreviewQualityChanged: (quality) {
          setState(() => _previewQuality = quality);
          _persistSettings();
        },
        onDefaultBinningChanged: (binning) {
          setState(() => _defaultBinning = binning);
          _persistSettings();
        },
        onWindowsLightplateDirChanged: (dir) {
          setState(() => _windowsLightplateDir = dir);
          _persistSettings();
        },
        enableNativeBridge: widget.enableNativeProbe,
      ),
    );
  }
}

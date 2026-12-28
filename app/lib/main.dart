import 'package:flutter/foundation.dart';
import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'l10n/app_localizations.dart';
import 'pages/home_page.dart';
import 'widgets/windows_title_bar.dart';
import 'services/app_settings_store.dart';
import 'theme/app_theme.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  if (Platform.isAndroid) {
    await SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
  }
  final initialSettings = await AppSettingsStore.instance.load();
  runApp(PhotonMeteorApp(initialSettings: initialSettings));
}

class PhotonMeteorApp extends StatefulWidget {
  const PhotonMeteorApp({
    super.key,
    this.enableNativeProbe = true,
    this.initialSettings,
    this.settingsOverrideFile,
  });

  final bool enableNativeProbe;
  final AppSettings? initialSettings;
  final File? settingsOverrideFile;

  @override
  State<PhotonMeteorApp> createState() => _PhotonMeteorAppState();
}

class _PhotonMeteorAppState extends State<PhotonMeteorApp> {
  late ThemeMode _themeMode = widget.initialSettings?.themeMode ?? ThemeMode.system;
  late Locale? _overrideLocale = widget.initialSettings?.overrideLocale;
  late PreviewQuality _previewQuality =
      widget.initialSettings?.previewQuality ?? PreviewQuality.platformDefault;
  late DefaultBinningPreference _defaultBinning =
      widget.initialSettings?.defaultBinning ?? DefaultBinningPreference.auto12Mp;
  late bool _cameraAutoBinLowSnr =
      widget.initialSettings?.cameraAutoBinLowSnr ?? true;
  late String? _windowsLightplateDir = widget.initialSettings?.windowsLightplateDir;
  late int _cameraSubpreviewFps = (widget.initialSettings?.cameraSubpreviewFps ?? 10).clamp(5, 15);
  late bool _swapCameraPreviews = widget.initialSettings?.swapCameraPreviews ?? false;

  @override
  void initState() {
    super.initState();
    if (widget.enableNativeProbe && widget.initialSettings == null) {
      _loadSavedSettings();
    }
  }

  Future<void> _loadSavedSettings() async {
    final s = await AppSettingsStore.instance.load(
      overrideFile: widget.settingsOverrideFile,
    );
    if (!mounted) return;
    setState(() {
      _themeMode = s.themeMode;
      _overrideLocale = s.overrideLocale;
      _previewQuality = s.previewQuality;
      _defaultBinning = s.defaultBinning;
      _cameraAutoBinLowSnr = s.cameraAutoBinLowSnr;
      _windowsLightplateDir = s.windowsLightplateDir;
      _cameraSubpreviewFps = s.cameraSubpreviewFps.clamp(5, 15);
      _swapCameraPreviews = s.swapCameraPreviews;
    });
  }

  void _persistGlobalSettings() {
    if (!widget.enableNativeProbe && widget.settingsOverrideFile == null) return;
    unawaited(
      AppSettingsStore.instance.update(
        (current) => current.copyWith(
          themeMode: _themeMode,
          overrideLocale: _overrideLocale,
          clearLocale: _overrideLocale == null,
          previewQuality: _previewQuality,
          defaultBinning: _defaultBinning,
          cameraAutoBinLowSnr: _cameraAutoBinLowSnr,
          windowsLightplateDir: _windowsLightplateDir,
          clearWindowsLightplateDir: _windowsLightplateDir == null,
        ),
        overrideFile: widget.settingsOverrideFile,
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
        final body = child ?? const SizedBox.shrink();
        final wrapped = (!kIsWeb && Platform.isWindows)
            ? Column(
                children: [
                  const WindowsTitleBar(title: 'Photon Meteor'),
                  Expanded(child: body),
                ],
              )
            : body;
        return AnnotatedRegion<SystemUiOverlayStyle>(
          value: overlayStyle,
          child: wrapped,
        );
      },
      home: HomePage(
        themeMode: _themeMode,
        overrideLocale: _overrideLocale,
        previewQuality: _previewQuality,
        defaultBinning: _defaultBinning,
        cameraAutoBinLowSnr: _cameraAutoBinLowSnr,
        windowsLightplateDir: _windowsLightplateDir,
        cameraSubpreviewFps: _cameraSubpreviewFps,
        swapCameraPreviews: _swapCameraPreviews,
        onThemeChanged: (mode) {
          setState(() => _themeMode = mode);
          _persistGlobalSettings();
        },
        onLocaleChanged: (locale) {
          setState(() => _overrideLocale = locale);
          _persistGlobalSettings();
        },
        onPreviewQualityChanged: (quality) {
          setState(() => _previewQuality = quality);
          _persistGlobalSettings();
        },
        onDefaultBinningChanged: (binning) {
          setState(() => _defaultBinning = binning);
          _persistGlobalSettings();
        },
        onCameraAutoBinLowSnrChanged: (enabled) {
          setState(() => _cameraAutoBinLowSnr = enabled);
          _persistGlobalSettings();
        },
        onWindowsLightplateDirChanged: (dir) {
          setState(() => _windowsLightplateDir = dir);
          _persistGlobalSettings();
        },
        onCameraSubpreviewFpsChanged: (fps) {
          setState(() => _cameraSubpreviewFps = fps.clamp(5, 15));
        },
        onSwapCameraPreviewsChanged: (swap) {
          setState(() => _swapCameraPreviews = swap);
        },
        enableNativeBridge: widget.enableNativeProbe,
      ),
    );
  }
}

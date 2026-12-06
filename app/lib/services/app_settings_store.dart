import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:path_provider/path_provider.dart';

import '../models/edit_document.dart';

/// Default initial pixel-binning preference assigned when importing new photos.
enum DefaultBinningPreference {
  auto12Mp('auto_12mp'),
  original('original'),
  bin2x2('bin2x2'),
  bin3x3('bin3x3'),
  bin4x4('bin4x4');

  const DefaultBinningPreference(this.wire);
  final String wire;

  static DefaultBinningPreference fromWire(String? w) => values.firstWhere(
        (e) => e.wire == w,
        orElse: () => auto12Mp,
      );

  PixelBinningMode resolveForImageSize(int origWidth, int origHeight) {
    switch (this) {
      case DefaultBinningPreference.auto12Mp:
        final px = origWidth * origHeight;
        return px >= 12000000 ? PixelBinningMode.bin2x2 : PixelBinningMode.original;
      case DefaultBinningPreference.original:
        return PixelBinningMode.original;
      case DefaultBinningPreference.bin2x2:
        return PixelBinningMode.bin2x2;
      case DefaultBinningPreference.bin3x3:
        return PixelBinningMode.bin3x3;
      case DefaultBinningPreference.bin4x4:
        return PixelBinningMode.bin4x4;
    }
  }
}

/// User-configurable preview resolution & GPU shader complexity tier.
/// Affects ONLY interactive editor preview decoding/rendering — full-resolution
/// exports always run at native pixel dimensions and `gpuQualityLevel = 2`.
enum PreviewQuality {
  performance(
    wire: 'performance',
    maxPreviewEdge: 540,
    viewportShortCap: 480,
    roiMaxWorkPx: 260000,
    androidFullDecodeEdge: 1600,
    gpuQualityLevel: 0,
  ),
  balanced(
    wire: 'balanced',
    maxPreviewEdge: 768,
    viewportShortCap: 680,
    roiMaxWorkPx: 520000,
    androidFullDecodeEdge: 2400,
    gpuQualityLevel: 1,
  ),
  high(
    wire: 'high',
    maxPreviewEdge: 1280,
    viewportShortCap: 1280,
    roiMaxWorkPx: 1500000,
    androidFullDecodeEdge: 3600,
    gpuQualityLevel: 2,
  ),
  ultra(
    wire: 'ultra',
    maxPreviewEdge: 1920,
    viewportShortCap: 1920,
    roiMaxWorkPx: 2400000,
    androidFullDecodeEdge: 4096,
    gpuQualityLevel: 2,
  );

  const PreviewQuality({
    required this.wire,
    required this.maxPreviewEdge,
    required this.viewportShortCap,
    required this.roiMaxWorkPx,
    required this.androidFullDecodeEdge,
    required this.gpuQualityLevel,
  });

  final String wire;
  final int maxPreviewEdge;
  final int viewportShortCap;
  final int roiMaxWorkPx;
  final int androidFullDecodeEdge;
  final int gpuQualityLevel;

  static PreviewQuality get platformDefault =>
      Platform.isAndroid ? PreviewQuality.balanced : PreviewQuality.high;

  /// One tier lower than the current quality for responsive slider dragging.
  PreviewQuality get interactiveDowngraded => switch (this) {
        PreviewQuality.ultra => PreviewQuality.high,
        PreviewQuality.high => PreviewQuality.balanced,
        PreviewQuality.balanced => PreviewQuality.performance,
        PreviewQuality.performance => PreviewQuality.performance,
      };

  static PreviewQuality fromWire(String? w) => values.firstWhere(
        (e) => e.wire == w,
        orElse: () => platformDefault,
      );
}

class AppSettings {
  const AppSettings({
    this.themeMode = ThemeMode.dark,
    this.overrideLocale,
    required this.previewQuality,
    this.defaultBinning = DefaultBinningPreference.auto12Mp,
    this.windowsLightplateDir,
  });

  factory AppSettings.defaults() => AppSettings(
        themeMode: ThemeMode.dark,
        overrideLocale: null,
        previewQuality: PreviewQuality.platformDefault,
        defaultBinning: DefaultBinningPreference.auto12Mp,
        windowsLightplateDir: null,
      );

  final ThemeMode themeMode;
  final Locale? overrideLocale;
  final PreviewQuality previewQuality;
  final DefaultBinningPreference defaultBinning;
  final String? windowsLightplateDir;

  AppSettings copyWith({
    ThemeMode? themeMode,
    Locale? overrideLocale,
    bool clearLocale = false,
    PreviewQuality? previewQuality,
    DefaultBinningPreference? defaultBinning,
    String? windowsLightplateDir,
    bool clearWindowsLightplateDir = false,
  }) =>
      AppSettings(
        themeMode: themeMode ?? this.themeMode,
        overrideLocale: clearLocale ? null : (overrideLocale ?? this.overrideLocale),
        previewQuality: previewQuality ?? this.previewQuality,
        defaultBinning: defaultBinning ?? this.defaultBinning,
        windowsLightplateDir: clearWindowsLightplateDir
            ? null
            : (windowsLightplateDir ?? this.windowsLightplateDir),
      );

  Map<String, dynamic> toJson() => {
        'theme_mode': themeMode == ThemeMode.light ? 'light' : 'dark',
        'locale': overrideLocale?.languageCode,
        'preview_quality': previewQuality.wire,
        'default_binning': defaultBinning.wire,
        'windows_lightplate_dir': windowsLightplateDir,
      };

  factory AppSettings.fromJson(Map<String, dynamic> json) {
    final themeWire = json['theme_mode'] as String?;
    final locWire = json['locale'] as String?;
    final dirWire = (json['windows_lightplate_dir'] as String?)?.trim();
    return AppSettings(
      themeMode: themeWire == 'light' ? ThemeMode.light : ThemeMode.dark,
      overrideLocale: (locWire != null && locWire.isNotEmpty) ? Locale(locWire) : null,
      previewQuality: PreviewQuality.fromWire(json['preview_quality'] as String?),
      defaultBinning: DefaultBinningPreference.fromWire(json['default_binning'] as String?),
      windowsLightplateDir: (dirWire != null && dirWire.isNotEmpty) ? dirWire : null,
    );
  }
}

class AppSettingsStore {
  AppSettingsStore({Future<Directory> Function()? directoryProvider})
      : _directoryProvider = directoryProvider ?? getApplicationDocumentsDirectory;

  static final AppSettingsStore instance = AppSettingsStore();

  final Future<Directory> Function() _directoryProvider;

  Future<File> _settingsFile() async {
    final dir = await _directoryProvider();
    return File('${dir.path}${Platform.pathSeparator}photon_meteor_settings.json');
  }

  Future<AppSettings> load() async {
    try {
      final f = await _settingsFile();
      if (!await f.exists()) return AppSettings.defaults();
      final raw = await f.readAsString();
      if (raw.trim().isEmpty) return AppSettings.defaults();
      final map = jsonDecode(raw) as Map<String, dynamic>;
      return AppSettings.fromJson(map);
    } catch (_) {
      return AppSettings.defaults();
    }
  }

  Future<void> save(AppSettings settings) async {
    try {
      final f = await _settingsFile();
      await f.parent.create(recursive: true);
      final tmp = File('${f.path}.tmp');
      await tmp.writeAsString(jsonEncode(settings.toJson()), flush: true);
      if (await f.exists()) {
        await f.delete();
      }
      await tmp.rename(f.path);
    } catch (_) {}
  }
}

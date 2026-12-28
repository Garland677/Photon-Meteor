import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'storage_service.dart';

import '../models/edit_document.dart';

/// Threshold above which auto pixel-binning applies 2x2 (1/4) reduction.
const int kAutoBinningMaxPixels = 21000000;

/// Default initial pixel-binning preference assigned when importing new photos.
enum DefaultBinningPreference {
  auto12Mp('auto_21mp'),
  original('original'),
  bin2x2('bin2x2'),
  bin3x3('bin3x3'),
  bin4x4('bin4x4');

  const DefaultBinningPreference(this.wire);
  final String wire;

  static DefaultBinningPreference fromWire(String? w) {
    if (w == 'auto_12mp' || w == 'auto_21mp') {
      return auto12Mp;
    }
    return values.firstWhere(
      (e) => e.wire == w,
      orElse: () => auto12Mp,
    );
  }

  PixelBinningMode resolveForImageSize(int origWidth, int origHeight) {
    switch (this) {
      case DefaultBinningPreference.auto12Mp:
        final px = origWidth * origHeight;
        return px > kAutoBinningMaxPixels ? PixelBinningMode.bin2x2 : PixelBinningMode.original;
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
    androidZoomDecodeEdge: 3000,
    gpuQualityLevel: 0,
  ),
  balanced(
    wire: 'balanced',
    maxPreviewEdge: 768,
    viewportShortCap: 680,
    roiMaxWorkPx: 520000,
    androidFullDecodeEdge: 2400,
    androidZoomDecodeEdge: 4096,
    gpuQualityLevel: 1,
  ),
  high(
    wire: 'high',
    maxPreviewEdge: 1280,
    viewportShortCap: 1280,
    roiMaxWorkPx: 1500000,
    androidFullDecodeEdge: 3600,
    androidZoomDecodeEdge: 6000,
    gpuQualityLevel: 2,
  ),
  ultra(
    wire: 'ultra',
    maxPreviewEdge: 1920,
    viewportShortCap: 1920,
    roiMaxWorkPx: 2400000,
    androidFullDecodeEdge: 4096,
    androidZoomDecodeEdge: 0,
    gpuQualityLevel: 2,
  );

  const PreviewQuality({
    required this.wire,
    required this.maxPreviewEdge,
    required this.viewportShortCap,
    required this.roiMaxWorkPx,
    required this.androidFullDecodeEdge,
    required this.androidZoomDecodeEdge,
    required this.gpuQualityLevel,
  });

  final String wire;
  final int maxPreviewEdge;
  final int viewportShortCap;
  final int roiMaxWorkPx;
  final int androidFullDecodeEdge;
  final int androidZoomDecodeEdge;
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

  /// One tier higher than the current quality for crisp fullscreen inspection.
  PreviewQuality get fullscreenUpgraded => switch (this) {
        PreviewQuality.performance => PreviewQuality.balanced,
        PreviewQuality.balanced => PreviewQuality.high,
        PreviewQuality.high => PreviewQuality.ultra,
        PreviewQuality.ultra => PreviewQuality.ultra,
      };

  static PreviewQuality fromWire(String? w) => values.firstWhere(
        (e) => e.wire == w,
        orElse: () => platformDefault,
      );
}


/// Camera auto-export pixel mode:
/// - `none`: save RAW to library only, skip auto-export
/// - `half`: one-time 1/4 (2x2) binning for camera auto-export without modifying photo edit document
/// - `full`: use default export binning configured in app settings
enum CameraExportPixels {
  none('none'),
  half('half'),
  full('full');

  const CameraExportPixels(this.wire);
  final String wire;

  static CameraExportPixels fromWire(String? w) => values.firstWhere(
        (e) => e.wire == w,
        orElse: () => CameraExportPixels.full,
      );
}

class AppSettings {
  const AppSettings({
    this.themeMode = ThemeMode.system,
    this.overrideLocale,
    required this.previewQuality,
    this.defaultBinning = DefaultBinningPreference.auto12Mp,
    this.windowsLightplateDir,
    this.cameraSubpreviewFps = 10,
    this.swapCameraPreviews = false,
    this.cameraHdrEnabled = true,
    this.cameraHdrStops = 6,
    this.cameraAntibandingMode = 'auto',
    this.cameraExportPixels = CameraExportPixels.full,
    this.cameraDefaultPresetId,
    this.cameraAspectRatio = 'r3x4',
    this.cameraAutoBinLowSnr = true,
  });

  /// Round 204: Unified full-image linear Bayer SNR threshold (dB) below which
  /// camera-captured RAW photos automatically enable 1/4 (2x2) pixel binning.
  static const double kAutoBinLowSnrThresholdDb = 9.0;

  factory AppSettings.defaults() => AppSettings(
        themeMode: ThemeMode.system,
        overrideLocale: null,
        previewQuality: PreviewQuality.platformDefault,
        defaultBinning: DefaultBinningPreference.auto12Mp,
        windowsLightplateDir: null,
        cameraSubpreviewFps: 10,
        swapCameraPreviews: false,
        cameraHdrEnabled: true,
        cameraHdrStops: 6,
        cameraAntibandingMode: 'auto',
        cameraExportPixels: CameraExportPixels.full,
        cameraDefaultPresetId: null,
        cameraAspectRatio: 'r3x4',
        cameraAutoBinLowSnr: true,
      );

  final ThemeMode themeMode;
  final Locale? overrideLocale;
  final PreviewQuality previewQuality;
  final DefaultBinningPreference defaultBinning;
  final String? windowsLightplateDir;
  final int cameraSubpreviewFps;
  final bool swapCameraPreviews;
  final bool cameraHdrEnabled;
  final int cameraHdrStops;
  final String cameraAntibandingMode;
  final CameraExportPixels cameraExportPixels;
  final String? cameraDefaultPresetId;
  final String cameraAspectRatio;
  final bool cameraAutoBinLowSnr;

  AppSettings copyWith({
    ThemeMode? themeMode,
    Locale? overrideLocale,
    bool clearLocale = false,
    PreviewQuality? previewQuality,
    DefaultBinningPreference? defaultBinning,
    String? windowsLightplateDir,
    bool clearWindowsLightplateDir = false,
    int? cameraSubpreviewFps,
    bool? swapCameraPreviews,
    bool? cameraHdrEnabled,
    int? cameraHdrStops,
    String? cameraAntibandingMode,
    CameraExportPixels? cameraExportPixels,
    String? cameraDefaultPresetId,
    bool clearCameraDefaultPresetId = false,
    String? cameraAspectRatio,
    bool? cameraAutoBinLowSnr,
  }) =>
      AppSettings(
        themeMode: themeMode ?? this.themeMode,
        overrideLocale: clearLocale ? null : (overrideLocale ?? this.overrideLocale),
        previewQuality: previewQuality ?? this.previewQuality,
        defaultBinning: defaultBinning ?? this.defaultBinning,
        windowsLightplateDir: clearWindowsLightplateDir
            ? null
            : (windowsLightplateDir ?? this.windowsLightplateDir),
        cameraSubpreviewFps: (cameraSubpreviewFps ?? this.cameraSubpreviewFps).clamp(5, 15),
        swapCameraPreviews: swapCameraPreviews ?? this.swapCameraPreviews,
        cameraHdrEnabled: cameraHdrEnabled ?? this.cameraHdrEnabled,
        cameraHdrStops: (cameraHdrStops ?? this.cameraHdrStops).clamp(1, 10),
        cameraAntibandingMode: cameraAntibandingMode ?? this.cameraAntibandingMode,
        cameraExportPixels: cameraExportPixels ?? this.cameraExportPixels,
        cameraDefaultPresetId: clearCameraDefaultPresetId
            ? null
            : (cameraDefaultPresetId ?? this.cameraDefaultPresetId),
        cameraAspectRatio: _normAspectRatio(cameraAspectRatio ?? this.cameraAspectRatio),
        cameraAutoBinLowSnr: cameraAutoBinLowSnr ?? this.cameraAutoBinLowSnr,
      );

  Map<String, dynamic> toJson() => {
        'theme_mode': switch (themeMode) {
          ThemeMode.light => 'light',
          ThemeMode.dark => 'dark',
          ThemeMode.system => 'system',
        },
        'locale': overrideLocale?.languageCode,
        'preview_quality': previewQuality.wire,
        'default_binning': defaultBinning.wire,
        'windows_lightplate_dir': windowsLightplateDir,
        'camera_subpreview_fps': cameraSubpreviewFps.clamp(5, 15),
        'swap_camera_previews': swapCameraPreviews,
        'camera_hdr_enabled': cameraHdrEnabled,
        'camera_hdr_stops': cameraHdrStops.clamp(1, 10),
        'camera_antibanding_mode': cameraAntibandingMode,
        'camera_export_pixels': cameraExportPixels.wire,
        'camera_default_preset_id': cameraDefaultPresetId,
        'camera_aspect_ratio': _normAspectRatio(cameraAspectRatio),
        'camera_auto_bin_low_snr': cameraAutoBinLowSnr,
      };

  static String _normAntibanding(String? raw) {
    return switch (raw?.toLowerCase()) {
      '50hz' => '50hz',
      '60hz' => '60hz',
      'off' => 'off',
      _ => 'auto',
    };
  }

  static String _normAspectRatio(String? raw) {
    return switch (raw) {
      'r1x1' => 'r1x1',
      'r2x3' => 'r2x3',
      'r9x16' => 'r9x16',
      _ => 'r3x4',
    };
  }

  factory AppSettings.fromJson(Map<String, dynamic> json) {
    final themeWire = json['theme_mode'] as String?;
    final locWire = json['locale'] as String?;
    final dirWire = (json['windows_lightplate_dir'] as String?)?.trim();
    return AppSettings(
      themeMode: switch (themeWire) {
        'light' => ThemeMode.light,
        'dark' => ThemeMode.dark,
        _ => ThemeMode.system,
      },
      overrideLocale: (locWire != null && locWire.isNotEmpty) ? Locale(locWire) : null,
      previewQuality: PreviewQuality.fromWire(json['preview_quality'] as String?),
      defaultBinning: DefaultBinningPreference.fromWire(json['default_binning'] as String?),
      windowsLightplateDir: (dirWire != null && dirWire.isNotEmpty) ? dirWire : null,
      cameraSubpreviewFps: ((json['camera_subpreview_fps'] as num?)?.toInt() ?? 10).clamp(5, 15),
      swapCameraPreviews: json['swap_camera_previews'] as bool? ?? false,
      cameraHdrEnabled: json['camera_hdr_enabled'] as bool? ?? true,
      cameraHdrStops: ((json['camera_hdr_stops'] as num?)?.toInt() ?? 6).clamp(1, 10),
      cameraAntibandingMode: _normAntibanding(json['camera_antibanding_mode'] as String?),
      cameraExportPixels: CameraExportPixels.fromWire(json['camera_export_pixels'] as String?),
      cameraDefaultPresetId: (json['camera_default_preset_id'] as String?)?.trim().isNotEmpty == true
          ? (json['camera_default_preset_id'] as String).trim()
          : null,
      cameraAspectRatio: _normAspectRatio(json['camera_aspect_ratio'] as String?),
      cameraAutoBinLowSnr: json['camera_auto_bin_low_snr'] as bool? ?? true,
    );
  }
}

class AppSettingsStore {
  AppSettingsStore({Future<Directory> Function()? directoryProvider})
      : _directoryProvider = directoryProvider ?? (() => StorageService.instance.appDataDir());

  static final AppSettingsStore instance = AppSettingsStore();

  final Future<Directory> Function() _directoryProvider;
  final Map<String, Future<void>> _writeChains = <String, Future<void>>{};
  int _tmpCounter = 0;

  Future<File> _settingsFile() async {
    final dir = await _directoryProvider();
    return File('${dir.path}${Platform.pathSeparator}photon_meteor_settings.json');
  }

  AppSettings _readSync(File f) {
    try {
      if (!f.existsSync()) return AppSettings.defaults();
      final raw = f.readAsStringSync();
      if (raw.trim().isEmpty) return AppSettings.defaults();
      final map = jsonDecode(raw) as Map<String, dynamic>;
      return AppSettings.fromJson(map);
    } catch (_) {
      return AppSettings.defaults();
    }
  }

  void _writeAtomicSync(File f, AppSettings settings) {
    File? tmp;
    try {
      if (!f.parent.existsSync()) {
        f.parent.createSync(recursive: true);
      }
      final seq = ++_tmpCounter;
      tmp = File('${f.path}.${DateTime.now().microsecondsSinceEpoch}.$seq.tmp');
      tmp.writeAsStringSync(jsonEncode(settings.toJson()), flush: true);
      try {
        tmp.renameSync(f.path);
      } catch (_) {
        if (f.existsSync()) {
          f.deleteSync();
        }
        tmp.renameSync(f.path);
      }
    } catch (_) {
      if (tmp != null && tmp.existsSync()) {
        try {
          tmp.deleteSync();
        } catch (_) {}
      }
    }
  }

  Future<T> _enqueue<T>(String key, Future<T> Function() action) {
    final prev = _writeChains[key] ?? Future<void>.value();
    final completer = Completer<T>();
    late final Future<void> next;
    next = prev.catchError((_) {}).then((_) async {
      try {
        final res = await action();
        completer.complete(res);
      } catch (e, st) {
        completer.completeError(e, st);
      }
    }).whenComplete(() {
      if (identical(_writeChains[key], next)) {
        _writeChains.remove(key);
      }
    });
    _writeChains[key] = next;
    return completer.future;
  }

  Future<AppSettings> load({File? overrideFile}) async {
    try {
      final f = overrideFile ?? await _settingsFile();
      final pending = _writeChains[f.path];
      if (pending != null) {
        await pending.catchError((_) {});
      }
      return _readSync(f);
    } catch (_) {
      return AppSettings.defaults();
    }
  }

  /// Atomically loads, transforms, and persists settings in a serialized per-file queue
  /// so concurrent updates from HomePage and CameraPage never overwrite each other.
  Future<AppSettings> update(
    AppSettings Function(AppSettings current) transform, {
    File? overrideFile,
  }) async {
    final f = overrideFile ?? await _settingsFile();
    return _enqueue<AppSettings>(f.path, () async {
      final current = _readSync(f);
      final next = transform(current);
      _writeAtomicSync(f, next);
      return next;
    });
  }

  Future<void> save(AppSettings settings, {File? overrideFile}) async {
    try {
      final f = overrideFile ?? await _settingsFile();
      await _enqueue<void>(f.path, () async {
        _writeAtomicSync(f, settings);
      });
    } catch (_) {}
  }
}

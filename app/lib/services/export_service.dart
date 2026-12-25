import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';

import '../models/edit_document.dart';
import 'app_settings_store.dart';
import 'library_store.dart';
import 'photon_bridge.dart';
import 'storage_service.dart';

enum ExportFormat {
  tiff8('tiff8', '8-bit TIFF', 'tif', 'image/tiff'),
  tiff16('tiff16', '16-bit TIFF', 'tif', 'image/tiff'),
  jpeg('jpeg', 'JPG', 'jpg', 'image/jpeg'),
  png('png', 'PNG', 'png', 'image/png'),
  ultraHdrJpeg('ultra_hdr_jpeg', 'Ultra HDR JPG', 'jpg', 'image/jpeg');

  const ExportFormat(this.wire, this.label, this.ext, this.mimeType);
  final String wire;
  final String label;
  final String ext;
  final String mimeType;

  static ExportFormat fromWire(String? wire) =>
      values.firstWhere((e) => e.wire == wire, orElse: () => ExportFormat.jpeg);
}

class ExportSettings {
  const ExportSettings({
    this.format = ExportFormat.jpeg,
    this.quality = 97,
    this.keepMetadata = true,
    this.keepGps = false,
    this.colorSpace = OutputColorSpace.sRgb,
    this.windowsOutputDir,
  });

  final ExportFormat format;
  final int quality;
  final bool keepMetadata;
  final bool keepGps;
  final OutputColorSpace colorSpace;
  final String? windowsOutputDir;

  ExportSettings copyWith({
    ExportFormat? format,
    int? quality,
    bool? keepMetadata,
    bool? keepGps,
    OutputColorSpace? colorSpace,
    String? windowsOutputDir,
  }) =>
      ExportSettings(
        format: format ?? this.format,
        quality: quality ?? this.quality,
        keepMetadata: keepMetadata ?? this.keepMetadata,
        keepGps: keepGps ?? this.keepGps,
        colorSpace: colorSpace ?? this.colorSpace,
        windowsOutputDir: windowsOutputDir ?? this.windowsOutputDir,
      );

  Map<String, dynamic> toJson() => {
        'format': format.wire,
        'quality': quality.clamp(10, 100),
        'keep_metadata': keepMetadata,
        'keep_gps': keepGps,
        'color_space': colorSpace.wire,
        'windows_output_dir': windowsOutputDir,
      };

  factory ExportSettings.fromJson(Map<String, dynamic> json) => ExportSettings(
        format: ExportFormat.fromWire(json['format'] as String?),
        quality: ((json['quality'] as num?)?.toInt() ?? 97).clamp(10, 100),
        keepMetadata: json['keep_metadata'] as bool? ?? true,
        keepGps: json['keep_gps'] as bool? ?? false,
        colorSpace: OutputColorSpace.fromWire(json['color_space'] as String?),
        windowsOutputDir: json['windows_output_dir'] as String?,
      );

  String toOptionsJson({
    OutputColorSpace? colorSpaceOverride,
    String? thumbnailPath,
    int? thumbnailMaxEdge,
  }) => jsonEncode({
        'format': format.wire,
        'quality': quality.clamp(10, 100),
        'keep_metadata': keepMetadata,
        'keep_gps': keepMetadata ? keepGps : false,
        'color_space': (colorSpaceOverride ?? colorSpace).wire,
        if (thumbnailPath != null && thumbnailPath.isNotEmpty)
          'thumbnail_path': thumbnailPath,
        if (thumbnailMaxEdge != null && thumbnailMaxEdge > 0)
          'thumbnail_max_edge': thumbnailMaxEdge,
      });
}

class ExportService {
  ExportService._();
  static final ExportService instance = ExportService._();

  static const ExportSettings defaultCameraSettings = ExportSettings(
    format: ExportFormat.ultraHdrJpeg,
    quality: 97,
    keepMetadata: true,
    keepGps: true,
  );

  ExportSettings? _cachedSettings;
  ExportSettings? _cachedCameraSettings;

  Future<File> _settingsFile() async {
    final folder = await StorageService.instance.appDataDir();
    return File('${folder.path}${Platform.pathSeparator}export_settings.json');
  }

  /// Synchronously returns in-memory cached settings or reads [overrideFile] if supplied.
  ExportSettings? loadCachedOrOverride([File? overrideFile]) {
    if (overrideFile != null) {
      try {
        if (!overrideFile.existsSync()) return null;
        final decoded = jsonDecode(overrideFile.readAsStringSync()) as Map<String, dynamic>;
        return ExportSettings.fromJson(decoded);
      } catch (_) {
        return null;
      }
    }
    return _cachedSettings;
  }

  /// Loads last persisted export settings, returning `null` if none saved or unavailable.
  Future<ExportSettings?> loadSavedSettings({File? overrideFile}) async {
    final quick = loadCachedOrOverride(overrideFile);
    if (quick != null) return quick;
    try {
      final file = overrideFile ?? await _settingsFile();
      if (!file.existsSync()) return null;
      final decoded = jsonDecode(file.readAsStringSync()) as Map<String, dynamic>;
      final parsed = ExportSettings.fromJson(decoded);
      if (overrideFile == null) {
        _cachedSettings = parsed;
      }
      return parsed;
    } catch (_) {
      return null;
    }
  }

  int _tmpCounter = 0;

  void _writeJsonAtomicSync(File file, Map<String, dynamic> payload) {
    File? tmp;
    try {
      if (!file.parent.existsSync()) {
        file.parent.createSync(recursive: true);
      }
      final seq = ++_tmpCounter;
      tmp = File('${file.path}.${DateTime.now().microsecondsSinceEpoch}.$seq.tmp');
      tmp.writeAsStringSync(jsonEncode(payload), flush: true);
      try {
        tmp.renameSync(file.path);
      } catch (_) {
        if (file.existsSync()) {
          file.deleteSync();
        }
        tmp.renameSync(file.path);
      }
    } catch (_) {
      if (tmp != null && tmp.existsSync()) {
        try {
          tmp.deleteSync();
        } catch (_) {}
      }
    }
  }

  /// Persists export settings so future exports remember user choices.
  Future<void> saveSettings(ExportSettings settings, {File? overrideFile}) async {
    if (overrideFile == null) {
      _cachedSettings = settings;
    }
    try {
      final file = overrideFile ?? await _settingsFile();
      _writeJsonAtomicSync(file, settings.toJson());
    } catch (_) {}
  }

  Future<File> _cameraSettingsFile() async {
    final folder = await StorageService.instance.appDataDir();
    return File('${folder.path}${Platform.pathSeparator}camera_export_settings.json');
  }

  Future<ExportSettings> loadCameraSettings({File? overrideFile}) async {
    if (overrideFile == null && _cachedCameraSettings != null) {
      return _cachedCameraSettings!;
    }
    try {
      final file = overrideFile ?? await _cameraSettingsFile();
      if (!file.existsSync()) return defaultCameraSettings;
      final decoded = jsonDecode(file.readAsStringSync()) as Map<String, dynamic>;
      final parsed = ExportSettings.fromJson(decoded);
      if (overrideFile == null) {
        _cachedCameraSettings = parsed;
      }
      return parsed;
    } catch (_) {
      return defaultCameraSettings;
    }
  }

  Future<void> saveCameraSettings(ExportSettings settings, {File? overrideFile}) async {
    if (overrideFile == null) {
      _cachedCameraSettings = settings;
    }
    try {
      final file = overrideFile ?? await _cameraSettingsFile();
      _writeJsonAtomicSync(file, settings.toJson());
    } catch (_) {}
  }

  Future<String> exportSingle({
    required PhotoLibraryItem item,
    required ExportSettings settings,
    String? readableSourceOverride,
    String? thumbnailPath,
    int? thumbnailMaxEdge,
  }) async {
    final hasOverride = readableSourceOverride != null && File(readableSourceOverride).existsSync();
    final readableSrc = hasOverride
        ? readableSourceOverride
        : await StorageService.instance.acquireReadablePath(item.sourcePath);
    try {
      final baseName = _stripExt(item.displayName);
      final ext = settings.format.ext;

      final docJson = item.document.toJsonString();
      final optsJson = settings.toOptionsJson(
        colorSpaceOverride: item.document.print.outputColorSpace,
        thumbnailPath: thumbnailPath,
        thumbnailMaxEdge: thumbnailMaxEdge,
      );

      if (Platform.isAndroid) {
        final outFileName = '$baseName.$ext';
        final tmpDir = await getTemporaryDirectory();
        final tmpPath =
            '${tmpDir.path}${Platform.pathSeparator}exp_${DateTime.now().microsecondsSinceEpoch}.$ext';
        try {
          final res = await PhotonExportWorker.instance.exportPhoto(
            srcPath: readableSrc,
            docJson: docJson,
            exportOptionsJson: optsJson,
            outPath: tmpPath,
          );
          if (res['ok'] != true) {
            throw StateError(res['error']?.toString() ?? 'Export failed');
          }
          debugPrint(
            '[PhotonExport] fmt=${settings.format.wire} ${res['width']}x${res['height']} '
            'bytes=${res['bytes']} total=${res['total_ms']}ms'
            '(dec=${res['decode_ms']},gpu=${res['gpu_spectral_ms']},sen=${res['sensor_finalize_ms']},enc=${res['encode_ms']})',
          );
          return await StorageService.instance.saveExportedToPictures(
            tempPath: tmpPath,
            fileName: outFileName,
            mimeType: settings.format.mimeType,
            dateTakenMs: item.importedAtMs > 0 ? item.importedAtMs : null,
          );
        } finally {
          try {
            final leftover = File(tmpPath);
            if (await leftover.exists()) {
              await leftover.delete();
            }
          } catch (_) {}
        }
      } else {
        final dir = settings.windowsOutputDir ??
            await StorageService.instance.resolveWindowsExportDir(
              (await AppSettingsStore.instance.load()).windowsLightplateDir,
            );
        final outFileName = resolveUniqueFileName(dir, baseName, ext);
        final outPath = '$dir${Platform.pathSeparator}$outFileName';
        final res = await PhotonExportWorker.instance.exportPhoto(
          srcPath: readableSrc,
          docJson: docJson,
          exportOptionsJson: optsJson,
          outPath: outPath,
        );
        if (res['ok'] != true) {
          throw StateError(res['error']?.toString() ?? 'Export failed');
        }
        debugPrint(
          '[PhotonExport] fmt=${settings.format.wire} ${res['width']}x${res['height']} '
          'bytes=${res['bytes']} total=${res['total_ms']}ms'
          '(dec=${res['decode_ms']},gpu=${res['gpu_spectral_ms']},sen=${res['sensor_finalize_ms']},enc=${res['encode_ms']})',
        );
        return outPath;
      }
    } finally {
      if (!hasOverride) {
        await StorageService.instance.releaseReadablePath(readableSrc);
      }
    }
  }

  static String _stripExt(String name) {
    final idx = name.lastIndexOf('.');
    if (idx <= 0) return name;
    return name.substring(0, idx);
  }

  /// Keeps original filename (`name.ext`); if a file with that name already exists in [dirPath],
  /// appends ` (1)`, ` (2)`, etc. (`name (1).ext`).
  static String resolveUniqueFileName(String dirPath, String baseName, String ext) {
    final cleanBase = baseName.trim().isEmpty ? 'photo' : baseName.trim();
    var candidate = '$cleanBase.$ext';
    if (!File('$dirPath${Platform.pathSeparator}$candidate').existsSync()) {
      return candidate;
    }
    var index = 1;
    while (true) {
      candidate = '$cleanBase ($index).$ext';
      if (!File('$dirPath${Platform.pathSeparator}$candidate').existsSync()) {
        return candidate;
      }
      index++;
    }
  }
}

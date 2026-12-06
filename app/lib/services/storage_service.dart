import 'dart:io';

import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

class StorageService {
  StorageService._();
  static final StorageService instance = StorageService._();

  static const MethodChannel _channel = MethodChannel('com.photonmeteor/storage');
  final Map<String, Future<String>> _inflightMaterialize = {};

  static String _stableHashHex(String input) {
    var hash = 0x811c9dc5;
    for (var i = 0; i < input.length; i++) {
      hash ^= input.codeUnitAt(i);
      hash = (hash * 0x01000193) & 0xFFFFFFFF;
    }
    return '${hash.toRadixString(16).padLeft(8, '0')}_${input.length}';
  }

  /// Queries real filename (including extension when available) for a content:// URI on Android.
  Future<String?> getDisplayName(String sourcePath) async {
    if (!sourcePath.startsWith('content://')) {
      final segs = sourcePath.split(RegExp(r'[/\\]'));
      return segs.lastWhere((s) => s.isNotEmpty, orElse: () => 'photo');
    }
    if (!Platform.isAndroid) return null;
    try {
      final name = await _channel.invokeMethod<String>('getUriDisplayName', {'uri': sourcePath});
      if (name != null && name.trim().isNotEmpty) {
        return name.trim();
      }
    } catch (_) {}
    return null;
  }

  static String _extractSafeExtension(String? displayName, String fallbackUri) {
    final candidate = (displayName ?? fallbackUri.split('?').first).split(RegExp(r'[/\\]')).last;
    final dot = candidate.lastIndexOf('.');
    if (dot > 0 && dot < candidate.length - 1) {
      final ext = candidate.substring(dot).replaceAll(RegExp(r'[^A-Za-z0-9.]'), '');
      if (ext.length >= 2 && ext.length <= 8) return ext;
    }
    return '';
  }

  Future<File?> _findExistingCachedUriFile(String sourcePath) async {
    try {
      final cacheDir = await getTemporaryDirectory();
      final tempDir = Directory('${cacheDir.path}${Platform.pathSeparator}uri_read');
      if (!await tempDir.exists()) return null;
      final prefix = 'src_${_stableHashHex(sourcePath)}';
      await for (final ent in tempDir.list()) {
        if (ent is File) {
          final base = ent.path.split(Platform.pathSeparator).last;
          if (base.startsWith(prefix) && await ent.length() > 0) {
            return ent;
          }
        }
      }
      // Also check legacy hashCode file if present and non-empty
      final legacy = File('${tempDir.path}${Platform.pathSeparator}src_${sourcePath.hashCode.abs()}');
      if (await legacy.exists() && await legacy.length() > 0) {
        return legacy;
      }
    } catch (_) {}
    return null;
  }

  /// Checks whether the original file/URI still exists and is readable.
  Future<bool> checkOriginalExists(String sourcePath) async {
    if (sourcePath.startsWith('content://')) {
      if (!Platform.isAndroid) return false;
      try {
        final ok = await _channel.invokeMethod<bool>('checkUriExists', {'uri': sourcePath});
        if (ok == true) return true;
      } catch (_) {}
      return (await _findExistingCachedUriFile(sourcePath)) != null;
    }
    return File(sourcePath).existsSync();
  }

  /// Resolves a readable local path for Rust decoding without creating permanent gallery copies.
  /// For content:// URIs on Android, streams to a temporary cache file (preserving extension) during decode/export.
  Future<String> resolveReadablePath(String sourcePath) async {
    if (!sourcePath.startsWith('content://')) {
      return sourcePath;
    }
    final inflight = _inflightMaterialize[sourcePath];
    if (inflight != null) return inflight;

    final future = _resolveContentUriSerialized(sourcePath);
    _inflightMaterialize[sourcePath] = future;
    try {
      return await future;
    } finally {
      _inflightMaterialize.remove(sourcePath);
    }
  }

  Future<String> _resolveContentUriSerialized(String sourcePath) async {
    final cacheDir = await getTemporaryDirectory();
    final tempDir = Directory('${cacheDir.path}${Platform.pathSeparator}uri_read');
    if (!await tempDir.exists()) {
      await tempDir.create(recursive: true);
    }
    final displayName = await getDisplayName(sourcePath);
    final ext = _extractSafeExtension(displayName, sourcePath);
    final dest = '${tempDir.path}${Platform.pathSeparator}src_${_stableHashHex(sourcePath)}$ext';
    try {
      final path = await _channel.invokeMethod<String>('materializeContentUri', {
        'uri': sourcePath,
        'destPath': dest,
      });
      if (path != null && File(path).existsSync() && File(path).lengthSync() > 0) {
        return path;
      }
    } catch (_) {
      final fallback = await _findExistingCachedUriFile(sourcePath);
      if (fallback != null) {
        return fallback.path;
      }
      rethrow;
    }
    final fallback = await _findExistingCachedUriFile(sourcePath);
    if (fallback != null) {
      return fallback.path;
    }
    throw const FileSystemException('Failed to read original content URI');
  }

  /// Default export directory: Pictures/Photon Meteor
  Future<String> defaultPicturesPhotonMeteorDir() async {
    if (Platform.isWindows) {
      final home = Platform.environment['USERPROFILE'] ?? '';
      final pics = Directory('$home${Platform.pathSeparator}Pictures${Platform.pathSeparator}Photon Meteor');
      if (!await pics.exists()) {
        await pics.create(recursive: true);
      }
      return pics.path;
    }
    return 'Pictures/Photon Meteor';
  }

  Future<String> saveExportedToPictures({
    required String tempPath,
    required String fileName,
    required String mimeType,
  }) async {
    final saved = await _channel.invokeMethod<String>('saveToPictures', {
      'tempPath': tempPath,
      'fileName': fileName,
      'mimeType': mimeType,
    });
    return saved ?? 'Pictures/Photon Meteor/$fileName';
  }

  /// Auto-saves an exported `.pm` packaged lightplate to Android `Download/Photon Meteor/Lightplates/`.
  Future<String> savePresetToAndroidDownloads({
    required String fileName,
    required String content,
  }) async {
    final saved = await _channel.invokeMethod<String>('savePresetToDownloads', {
      'fileName': fileName,
      'content': content,
    });
    return saved ?? 'Download/Photon Meteor/Lightplates/$fileName';
  }

  /// Default Windows directory for saving exported `.pm` lightplate presets: system Downloads folder.
  Future<String> defaultWindowsLightplateDir() async {
    try {
      final dl = await getDownloadsDirectory();
      if (dl != null) {
        if (!await dl.exists()) {
          await dl.create(recursive: true);
        }
        return dl.path;
      }
    } catch (_) {}
    final home = Platform.environment['USERPROFILE'] ?? '';
    if (home.isNotEmpty) {
      final dl = Directory('$home${Platform.pathSeparator}Downloads');
      if (!await dl.exists()) {
        await dl.create(recursive: true);
      }
      return dl.path;
    }
    final docs = await getApplicationDocumentsDirectory();
    if (!await docs.exists()) {
      await docs.create(recursive: true);
    }
    return docs.path;
  }

  /// Resolves the active Windows directory for saving `.pm` lightplate presets, falling back
  /// to [defaultWindowsLightplateDir] when [configuredDir] is empty or unavailable.
  Future<String> resolveWindowsLightplateDir(String? configuredDir) async {
    final trimmed = configuredDir?.trim();
    if (trimmed != null && trimmed.isNotEmpty) {
      try {
        final dir = Directory(trimmed);
        if (!await dir.exists()) {
          await dir.create(recursive: true);
        }
        return dir.path;
      } catch (_) {}
    }
    return defaultWindowsLightplateDir();
  }

  /// Launches Android's official Photo Picker (`ACTION_PICK_IMAGES`).
  /// Returns `null` when unsupported on the device so the caller can fall back to FilePicker.
  Future<List<String>?> pickPhotosAndroidPhotoPicker() async {
    if (!Platform.isAndroid) return null;
    try {
      final list = await _channel.invokeListMethod<String>('pickPhotos');
      return list;
    } catch (_) {
      return null;
    }
  }

  /// Ensures the embedded reference image (`assets/reference/standard.png`) is extracted to app
  /// documents directory and returns its readable absolute path.
  Future<String> ensureEmbeddedReferencePath() async {
    final docDir = await getApplicationDocumentsDirectory();
    final refDir = Directory(
      '${docDir.path}${Platform.pathSeparator}photon_meteor${Platform.pathSeparator}reference',
    );
    if (!await refDir.exists()) {
      await refDir.create(recursive: true);
    }
    final outFile = File('${refDir.path}${Platform.pathSeparator}standard.png');
    final data = await rootBundle.load('assets/reference/standard.png');
    final bytes = data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes);
    if (!await outFile.exists() || await outFile.length() != bytes.length) {
      await outFile.writeAsBytes(bytes, flush: true);
    }
    return outFile.path;
  }
}

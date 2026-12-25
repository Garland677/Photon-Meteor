import 'dart:io';
import 'photon_bridge.dart';

import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'app_settings_store.dart';

class StorageService {
  StorageService._();
  static final StorageService instance = StorageService._();

  static const MethodChannel _channel = MethodChannel('com.photonmeteor/storage');
  final Map<String, Future<String>> _inflightMaterialize = {};
  final Map<String, int> _activeReadableLeases = {};

  static String _normCacheKey(String path) => path.replaceAll('\\', '/');

  /// Returns true ONLY for ephemeral decoded/materialized copies managed by StorageService
  /// (`uri_read/` and `heic_cache/`). Never returns true for real user external files.
  static bool isManagedTransientCachePath(String? path) {
    if (path == null || path.isEmpty || path.startsWith('content://')) {
      return false;
    }
    final norm = _normCacheKey(path).toLowerCase();
    return norm.contains('/uri_read/') || norm.contains('/heic_cache/');
  }

  /// Acquires a ref-counted lease on a readable local path for [sourcePath].
  /// Always pair with [releaseReadablePath] (or use [withReadablePath]) so private
  /// `uri_read/` and `heic_cache/` copies are deleted immediately after use.
  Future<String> acquireReadablePath(String sourcePath) async {
    String? intermediateUriCopy;
    String resolved;
    if (sourcePath.startsWith('content://')) {
      final rawLocal = await _resolveContentUriCoalesced(sourcePath);
      resolved = await decodeHeicIfNeeded(rawLocal);
      if (resolved != rawLocal && isManagedTransientCachePath(rawLocal)) {
        intermediateUriCopy = rawLocal;
      }
    } else {
      resolved = await decodeHeicIfNeeded(sourcePath);
    }

    if (isManagedTransientCachePath(resolved)) {
      final key = _normCacheKey(resolved);
      _activeReadableLeases[key] = (_activeReadableLeases[key] ?? 0) + 1;
    }

    // If a content:// HEIC/AVIF was materialized to uri_read/ and decoded to heic_cache/*.png,
    // immediately remove the unleased intermediate uri_read/ copy.
    if (intermediateUriCopy != null) {
      final interKey = _normCacheKey(intermediateUriCopy);
      if ((_activeReadableLeases[interKey] ?? 0) <= 0) {
        try {
          final f = File(intermediateUriCopy);
          if (f.existsSync()) f.deleteSync();
        } catch (_) {}
      }
    }
    return resolved;
  }

  /// Releases a ref-counted lease obtained from [acquireReadablePath].
  /// When the last lease drops to 0, deletes the transient `uri_read/` or `heic_cache/` file.
  Future<void> releaseReadablePath(String? resolvedPath) async {
    if (!isManagedTransientCachePath(resolvedPath)) return;
    final key = _normCacheKey(resolvedPath!);
    final prev = _activeReadableLeases[key] ?? 0;
    if (prev <= 1) {
      _activeReadableLeases.remove(key);
      try {
        final f = File(resolvedPath);
        if (await f.exists()) {
          await f.delete();
        }
      } catch (_) {}
    } else {
      _activeReadableLeases[key] = prev - 1;
    }
  }

  /// Runs [action] with a leased readable path for [sourcePath] and immediately
  /// deletes any transient `uri_read/` or `heic_cache/` copy once [action] completes.
  Future<T> withReadablePath<T>(
    String sourcePath,
    Future<T> Function(String readablePath) action,
  ) async {
    final readable = await acquireReadablePath(sourcePath);
    try {
      return await action(readable);
    } finally {
      await releaseReadablePath(readable);
    }
  }

  /// Deletes any unleased cached copies (`uri_read/` & `heic_cache/`) associated with [sourcePath].
  Future<void> deleteCachedFilesForSource(String sourcePath) async {
    if (sourcePath.isEmpty) return;
    try {
      final cacheDir = await getTemporaryDirectory();
      if (sourcePath.startsWith('content://')) {
        final tempDir = Directory('${cacheDir.path}${Platform.pathSeparator}uri_read');
        if (await tempDir.exists()) {
          final prefix = 'src_${_stableHashHex(sourcePath)}';
          await for (final ent in tempDir.list()) {
            if (ent is! File) continue;
            final base = ent.path.split(Platform.pathSeparator).last;
            if (!base.startsWith(prefix)) continue;
            final key = _normCacheKey(ent.path);
            if ((_activeReadableLeases[key] ?? 0) > 0) continue;
            try {
              await ent.delete();
            } catch (_) {}
          }
        }
      } else if (_isHeicExtension(sourcePath)) {
        final heicDir = Directory('${cacheDir.path}${Platform.pathSeparator}heic_cache');
        if (await heicDir.exists()) {
          final srcFile = File(sourcePath);
          final stat = srcFile.existsSync() ? srcFile.statSync() : null;
          final sig = '${sourcePath}_${stat?.size ?? 0}_${stat?.modified.millisecondsSinceEpoch ?? 0}';
          final candidate = File('${heicDir.path}${Platform.pathSeparator}heic_${_stableHashHex(sig)}.png');
          final key = _normCacheKey(candidate.path);
          if ((_activeReadableLeases[key] ?? 0) <= 0 && await candidate.exists()) {
            try {
              await candidate.delete();
            } catch (_) {}
          }
        }
      }
    } catch (_) {}
  }

  /// Cleans up stale/unleased transient caches across both Android and Windows:
  /// `uri_read/`, `heic_cache/`, legacy `photon_export_cache/`, `file_picker/`, and
  /// orphaned `exp_*` temporary export files (preserving any actively leased or kept paths).
  Future<void> cleanupTransientCaches({
    Set<String> keepPaths = const <String>{},
  }) async {
    try {
      final cacheDir = await getTemporaryDirectory();
      final protected = <String>{
        ...keepPaths.where((p) => p.isNotEmpty).map(_normCacheKey),
        ..._activeReadableLeases.keys,
      };
      for (final sub in const <String>['uri_read', 'heic_cache', 'photon_export_cache', 'file_picker']) {
        final dir = Directory('${cacheDir.path}${Platform.pathSeparator}$sub');
        if (!await dir.exists()) continue;
        await for (final ent in dir.list(recursive: true, followLinks: false)) {
          if (ent is! File) continue;
          final key = _normCacheKey(ent.path);
          if (protected.contains(key)) continue;
          try {
            await ent.delete();
          } catch (_) {}
        }
      }
      // Also sweep orphaned `exp_*` temp export files older than 5 minutes.
      final now = DateTime.now();
      await for (final ent in cacheDir.list(recursive: false, followLinks: false)) {
        if (ent is! File) continue;
        final base = ent.path.split(Platform.pathSeparator).last;
        if (!base.startsWith('exp_')) continue;
        final key = _normCacheKey(ent.path);
        if (protected.contains(key)) continue;
        try {
          final mod = await ent.lastModified();
          if (now.difference(mod) >= const Duration(minutes: 5)) {
            await ent.delete();
          }
        } catch (_) {}
      }
    } catch (_) {}
  }

  /// Opens Android's native `ACTION_OPEN_DOCUMENT` picker returning persistent `content://` URIs
  /// without copying selected files into `cache/file_picker/`.
  Future<List<String>?> pickDocumentsAndroid() async {
    if (!Platform.isAndroid) return null;
    try {
      final res = await _channel.invokeMethod<List<dynamic>>('pickDocuments');
      if (res == null) return null;
      return res.whereType<String>().where((s) => s.trim().isNotEmpty).toList();
    } catch (_) {
      return null;
    }
  }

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
  /// Strictly verifies the real original source (never falls back to temporary cache).
  Future<bool> checkOriginalExists(String sourcePath) async {
    if (sourcePath.startsWith('content://')) {
      if (!Platform.isAndroid) return false;
      try {
        final ok = await _channel.invokeMethod<bool>('checkUriExists', {'uri': sourcePath});
        return ok == true;
      } catch (_) {
        return false;
      }
    }
    return File(sourcePath).existsSync();
  }

  /// Queries relative folder path (e.g. `Pictures/Photon Meteor/PMCamera/`) for an Android content:// URI.
  Future<String?> getUriRelativePath(String sourcePath) async {
    if (!sourcePath.startsWith('content://')) {
      return sourcePath;
    }
    if (!Platform.isAndroid) return null;
    try {
      final rel = await _channel.invokeMethod<String>('getUriRelativePath', {'uri': sourcePath});
      if (rel != null && rel.trim().isNotEmpty) {
        return rel.trim();
      }
    } catch (_) {}
    return null;
  }

  /// Returns true when [path] points to the private temporary `cache/camera_captures/` directory
  /// rather than a real user-facing original (such as a `PMCamera` MediaStore content:// URI).
  static bool isCameraCaptureCachePath(String? path) {
    if (path == null || path.isEmpty || path.startsWith('content://')) {
      return false;
    }
    final norm = path.replaceAll('\\', '/').toLowerCase();
    return norm.contains('/camera_captures/');
  }

  /// Safely removes a single temporary file inside `cache/camera_captures/`.
  static void deleteCameraCaptureCacheFile(String? path) {
    if (!isCameraCaptureCachePath(path)) return;
    try {
      final f = File(path!);
      if (f.existsSync()) {
        f.deleteSync();
      }
    } catch (_) {}
  }

  /// Purges orphaned files inside `cache/camera_captures/` except any paths in [keepPaths]
  /// (e.g., files currently in use by an active background export task).
  Future<void> cleanupCameraCaptureCache({
    Set<String> keepPaths = const <String>{},
    Duration minAge = const Duration(seconds: 60),
  }) async {
    if (!Platform.isAndroid) return;
    try {
      final cacheDir = await getTemporaryDirectory();
      final capDir = Directory('${cacheDir.path}${Platform.pathSeparator}camera_captures');
      if (!await capDir.exists()) return;
      final normalizedKeep = keepPaths
          .where((p) => p.isNotEmpty)
          .map((p) => p.replaceAll('\\', '/'))
          .toSet();
      final now = DateTime.now();
      await for (final entity in capDir.list()) {
        if (entity is! File) continue;
        final norm = entity.path.replaceAll('\\', '/');
        if (normalizedKeep.contains(norm)) continue;
        if (minAge > Duration.zero) {
          try {
            final modified = await entity.lastModified();
            if (now.difference(modified) < minAge) {
              continue;
            }
          } catch (_) {}
        }
        try {
          await entity.delete();
        } catch (_) {}
      }
    } catch (_) {}
  }

  /// Pure path check for whether a path/URI belongs to `Photon Meteor/PMCamera`.
  static bool pathLooksLikePmCamera(String? rawPath) {
    if (rawPath == null || rawPath.isEmpty) return false;
    var norm = rawPath.replaceAll('\\', '/');
    try {
      norm = Uri.decodeFull(norm);
    } catch (_) {}
    final lower = norm.toLowerCase();
    return lower.contains('photon meteor/pmcamera') ||
        lower.contains('/pmcamera/') ||
        lower.endsWith('/pmcamera');
  }

  /// Requests Android READ_MEDIA_IMAGES (API 33+) / READ_EXTERNAL_STORAGE (API <=32)
  /// so MediaStore queries can see all photos in `Pictures/Photon Meteor/PMCamera`.
  Future<bool> ensureMediaReadPermission() async {
    if (!Platform.isAndroid) return true;
    try {
      final ok = await _channel.invokeMethod<bool>('ensureMediaReadPermission');
      return ok ?? false;
    } catch (_) {
      return false;
    }
  }

  /// Scans Android MediaStore for image/RAW URIs inside any `PMCamera` folder.
  Future<List<String>> scanPmCameraPhotos() async {
    if (!Platform.isAndroid) return const <String>[];
    try {
      final list = await _channel.invokeListMethod<String>('scanPmCameraPhotos');
      if (list == null) return const <String>[];
      return list.map((e) => e.trim()).where((e) => e.isNotEmpty).toList();
    } catch (_) {
      return const <String>[];
    }
  }

  /// Checks whether the imported original resides inside `Pictures/Photon Meteor/PMCamera`.
  Future<bool> isInPmCameraFolder(String sourcePath) async {
    if (pathLooksLikePmCamera(sourcePath)) return true;
    if (sourcePath.startsWith('content://') && Platform.isAndroid) {
      final rel = await getUriRelativePath(sourcePath);
      return pathLooksLikePmCamera(rel);
    }
    return false;
  }

  /// Resolves a picker/document URI or file path for a PMCamera photo back to its canonical
  /// MediaStore `content://media/external/...` URI when available.
  Future<String?> resolveCanonicalPmCameraUri(String displayName) async {
    if (!Platform.isAndroid || displayName.trim().isEmpty) return null;
    try {
      final uri = await _channel.invokeMethod<String>(
        'resolveCanonicalPmCameraUri',
        {'displayName': displayName.trim()},
      );
      if (uri != null && uri.trim().isNotEmpty) return uri.trim();
    } catch (_) {}
    return null;
  }

  static bool _isHeicExtension(String path) {
    final lower = path.toLowerCase();
    return lower.endsWith('.heic') ||
        lower.endsWith('.heif') ||
        lower.endsWith('.hif') ||
        lower.endsWith('.avif');
  }

  static bool _isHeicMagic(String localPath) {
    try {
      final f = File(localPath);
      if (!f.existsSync()) return false;
      final raf = f.openSync(mode: FileMode.read);
      try {
        final hdr = raf.readSync(16);
        if (hdr.length < 12) return false;
        // ISO BMFF box: bytes 4..8 == 'ftyp', bytes 8..12 == brand
        if (hdr[4] == 0x66 && hdr[5] == 0x74 && hdr[6] == 0x79 && hdr[7] == 0x70) {
          final brand = String.fromCharCodes(hdr.sublist(8, 12)).toLowerCase();
          return brand == 'heic' ||
              brand == 'heix' ||
              brand == 'hevc' ||
              brand == 'hevx' ||
              brand == 'mif1' ||
              brand == 'msf1' ||
              brand == 'avif' ||
              brand == 'avis';
        }
      } finally {
        raf.closeSync();
      }
    } catch (_) {}
    return false;
  }

  /// Transparently decodes a local HEIC/HEIF file into a cached lossless PNG via the platform's
  /// native decoder (Android ImageDecoder / Windows WIC), returning the PNG path for Rust.
  Future<String> decodeHeicIfNeeded(String localPath) async {
    if (!_isHeicExtension(localPath) && !_isHeicMagic(localPath)) {
      return localPath;
    }
    if (!Platform.isAndroid && !Platform.isWindows) {
      return localPath;
    }
    final inflightKey = 'heic::$localPath';
    final inflight = _inflightMaterialize[inflightKey];
    if (inflight != null) return inflight;

    final future = _decodeHeicSerialized(localPath);
    _inflightMaterialize[inflightKey] = future;
    try {
      return await future;
    } finally {
      _inflightMaterialize.remove(inflightKey);
    }
  }

  Future<String> _decodeHeicSerialized(String localPath) async {
    final srcFile = File(localPath);
    final stat = srcFile.existsSync() ? srcFile.statSync() : null;
    final sig = '${localPath}_${stat?.size ?? 0}_${stat?.modified.millisecondsSinceEpoch ?? 0}';
    final cacheDir = await getTemporaryDirectory();
    final heicDir = Directory('${cacheDir.path}${Platform.pathSeparator}heic_cache');
    if (!await heicDir.exists()) {
      await heicDir.create(recursive: true);
    }
    final destPng = '${heicDir.path}${Platform.pathSeparator}heic_${_stableHashHex(sig)}.png';
    final destFile = File(destPng);
    if (destFile.existsSync() && destFile.lengthSync() > 0) {
      return destPng;
    }
    final decoded = await _channel.invokeMethod<String>('decodeHeicToPng', {
      'srcPath': localPath,
      'destPath': destPng,
    });
    if (decoded != null && File(decoded).existsSync() && File(decoded).lengthSync() > 0) {
      return decoded;
    }
    throw const FileSystemException('Failed to decode HEIC/HEIF image');
  }

  /// Resolves a readable local path for Rust decoding without creating permanent gallery copies.
  /// For content:// URIs on Android, streams to a temporary cache file (preserving extension) during decode/export.
  /// HEIC/HEIF files are transparently decoded via native platform codecs to cached lossless PNG.
  /// Deletes any materialized `uri_read` cache copy for [sourcePath] so subsequent reads
  /// (e.g. opening in EditorPage after multi-frame HDR DNG merge overwrites MediaStore) always
  /// fetch the fresh merged RAW bytes instead of a stale pre-merge copy.
  Future<void> invalidateCachedUri(String sourcePath) async {
    if (!sourcePath.startsWith('content://')) return;
    try {
      final cacheDir = await getTemporaryDirectory();
      final tempDir = Directory('${cacheDir.path}${Platform.pathSeparator}uri_read');
      if (!await tempDir.exists()) return;
      final prefix = 'src_${_stableHashHex(sourcePath)}';
      await for (final ent in tempDir.list()) {
        if (ent is File) {
          final base = ent.path.split(Platform.pathSeparator).last;
          if (base.startsWith(prefix)) {
            try {
              await ent.delete();
            } catch (_) {}
          }
        }
      }
    } catch (_) {}
  }

  Future<String> _resolveContentUriCoalesced(String sourcePath) async {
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

  Future<String> resolveReadablePath(String sourcePath) async {
    if (!sourcePath.startsWith('content://')) {
      return decodeHeicIfNeeded(sourcePath);
    }
    final local = await _resolveContentUriCoalesced(sourcePath);
    return decodeHeicIfNeeded(local);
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
    String? subDir,
    int? dateTakenMs,
  }) async {
    final saved = await _channel.invokeMethod<String>('saveToPictures', {
      'tempPath': tempPath,
      'fileName': fileName,
      'mimeType': mimeType,
      if (subDir != null && subDir.isNotEmpty) 'subDir': subDir,
      if (dateTakenMs != null && dateTakenMs > 0) 'dateTakenMs': dateTakenMs,
    });
    if (saved != null && saved.isNotEmpty) return saved;
    if (subDir != null && subDir.isNotEmpty) {
      return 'Pictures/Photon Meteor/$subDir/$fileName';
    }
    return 'Pictures/Photon Meteor/$fileName';
  }

  /// Saves a packaged `.png` lightplate into Android `Pictures/Photon Meteor/Lightplates/`
  /// via the proven MediaStore.Images pipeline (zero storage permissions needed on Android 10+).
  Future<String> saveLightplatePngToAndroidPictures({
    required String fileName,
    required Uint8List pngBytes,
  }) async {
    final tempDir = await getTemporaryDirectory();
    final tmpPath =
        '${tempDir.path}${Platform.pathSeparator}lp_${DateTime.now().microsecondsSinceEpoch}.png';
    final tmpFile = File(tmpPath);
    await tmpFile.writeAsBytes(pngBytes, flush: true);
    try {
      return await saveExportedToPictures(
        tempPath: tmpPath,
        fileName: fileName,
        mimeType: 'image/png',
        subDir: 'Lightplates',
      );
    } finally {
      if (await tmpFile.exists()) {
        try {
          await tmpFile.delete();
        } catch (_) {}
      }
    }
  }

  Directory? _cachedAppDataDir;
  bool _windowsLegacyMigrated = false;

  /// Returns the private internal app data directory for storing databases, settings,
  /// thumbnails metadata, presets, and reference assets:
  /// - Windows: `getApplicationSupportDirectory()` (`%APPDATA%\...`) so deleting
  ///   user-visible `Documents\Photon Meteor` or `Pictures\Photon Meteor` NEVER wipes
  ///   library records, settings, or edit history. Performs a one-time idempotent migration
  ///   from legacy `Documents\photon_meteor` on first run.
  /// - Android / other platforms: `<ApplicationDocumentsDirectory>/photon_meteor` (sandboxed).
  Future<Directory> appDataDir() async {
    if (_cachedAppDataDir != null) return _cachedAppDataDir!;
    if (Platform.isWindows) {
      final support = await getApplicationSupportDirectory();
      final folder = Directory('${support.path}${Platform.pathSeparator}photon_meteor');
      if (!await folder.exists()) {
        await folder.create(recursive: true);
      }
      if (!_windowsLegacyMigrated) {
        _windowsLegacyMigrated = true;
        await _migrateLegacyWindowsAppData(folder);
      }
      _cachedAppDataDir = folder;
      return folder;
    }
    final docDir = await getApplicationDocumentsDirectory();
    final folder = Directory('${docDir.path}${Platform.pathSeparator}photon_meteor');
    if (!await folder.exists()) {
      await folder.create(recursive: true);
    }
    _cachedAppDataDir = folder;
    return folder;
  }

  Future<void> _migrateLegacyWindowsAppData(Directory targetDir) async {
    try {
      final docDir = await getApplicationDocumentsDirectory();
      final legacyDir = Directory('${docDir.path}${Platform.pathSeparator}photon_meteor');
      final legacyRootSettings = File('${docDir.path}${Platform.pathSeparator}photon_meteor_settings.json');
      final targetSettings = File('${targetDir.path}${Platform.pathSeparator}photon_meteor_settings.json');
      if (await legacyRootSettings.exists() && !await targetSettings.exists()) {
        try {
          await legacyRootSettings.copy(targetSettings.path);
        } catch (_) {}
      }
      if (!await legacyDir.exists()) return;
      const internalFiles = <String>[
        'library.json',
        'library.json.bak',
        'export_settings.json',
        'camera_export_settings.json',
        'presets.json',
        'camera_lens_calibration.json',
        'photon_meteor_settings.json',
      ];
      for (final name in internalFiles) {
        final src = File('${legacyDir.path}${Platform.pathSeparator}$name');
        final dst = File('${targetDir.path}${Platform.pathSeparator}$name');
        if (await src.exists() && !await dst.exists()) {
          try {
            await src.copy(dst.path);
          } catch (_) {}
        }
      }
      for (final sub in const <String>['lightplate_covers', 'reference']) {
        final srcSub = Directory('${legacyDir.path}${Platform.pathSeparator}$sub');
        final dstSub = Directory('${targetDir.path}${Platform.pathSeparator}$sub');
        if (await srcSub.exists() && !await dstSub.exists()) {
          try {
            await dstSub.create(recursive: true);
            await for (final entity in srcSub.list(recursive: false, followLinks: false)) {
              if (entity is File) {
                final baseName = entity.uri.pathSegments.isNotEmpty
                    ? entity.uri.pathSegments.last
                    : entity.path.split(Platform.pathSeparator).last;
                final dstFile = File('${dstSub.path}${Platform.pathSeparator}$baseName');
                if (!await dstFile.exists()) {
                  await entity.copy(dstFile.path);
                }
              }
            }
          } catch (_) {}
        }
      }
    } catch (_) {}
  }

  /// Resolves the user's configured Windows export directory from [AppSettingsStore],
  /// falling back to `Pictures\Photon Meteor` only when unconfigured.
  Future<String> resolveConfiguredWindowsExportDir() async {
    String? configured;
    try {
      final settings = await AppSettingsStore.instance.load();
      configured = settings.windowsLightplateDir;
    } catch (_) {}
    return resolveWindowsExportDir(configured);
  }

  /// Persists a generated `.pmdng` file (e.g. Double Exposure merge) into `PMCamera`
  /// (`Documents/Photon Meteor/PMCamera` via MediaStore.Files on Android, or `PMCamera` folder on desktop)
  /// and returns the canonical persisted URI or path.
  Future<String> savePmdngToPmCamera({
    required String srcPath,
    required String displayName,
  }) async {
    if (Platform.isAndroid) {
      final saved = await _channel.invokeMethod<String>('savePmdngToPmCamera', {
        'srcPath': srcPath,
        'displayName': displayName,
      });
      if (saved != null && saved.isNotEmpty) {
        return saved;
      }
      return srcPath;
    }
    final baseDir = await resolveConfiguredWindowsExportDir();
    final pmCamDir = Directory('$baseDir${Platform.pathSeparator}PMCamera');
    if (!await pmCamDir.exists()) {
      await pmCamDir.create(recursive: true);
    }
    final dst = File('${pmCamDir.path}${Platform.pathSeparator}$displayName');
    await File(srcPath).copy(dst.path);
    return dst.path;
  }

  /// Round 189 (v1.3.5): Reads an image or Explorer-copied image file list from the
  /// Windows clipboard. Pathless screenshots/bitmaps are losslessly written as PNG copies
  /// into `<PMCamera>` so they have a durable file path managed by Photon Meteor.
  Future<({String kind, List<String> paths})?> readWindowsClipboardImageToPmCamera({
    String? overridePmCameraDir,
  }) async {
    final String pmCamPath;
    if (overridePmCameraDir != null && overridePmCameraDir.isNotEmpty) {
      pmCamPath = overridePmCameraDir;
    } else {
      final baseDir = await resolveConfiguredWindowsExportDir();
      pmCamPath = '$baseDir${Platform.pathSeparator}PMCamera';
    }
    final pmCamDir = Directory(pmCamPath);
    if (!await pmCamDir.exists()) {
      await pmCamDir.create(recursive: true);
    }
    final raw = await _channel.invokeMethod<dynamic>('readClipboardImage', {
      'destDir': pmCamDir.path,
    });
    if (raw is! Map) return null;
    final kind = raw['kind']?.toString() ?? '';
    final paths = (raw['paths'] as List<dynamic>?)
            ?.map((e) => e.toString())
            .where((e) => e.isNotEmpty)
            .toList() ??
        const <String>[];
    if (paths.isEmpty) return null;
    return (kind: kind, paths: paths);
  }

  /// Auto-saves a legacy `.pm` packaged lightplate to Android `Download/Photon Meteor/Lightplates/`.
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

  /// Resolves the unified Windows export directory (`Pictures\Photon Meteor` by default).
  Future<String> resolveWindowsExportDir(String? configuredDir) async {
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
    try {
      final base = await defaultPicturesPhotonMeteorDir();
      if (base.isNotEmpty && base != 'Pictures/Photon Meteor') {
        return base;
      }
    } catch (_) {}
    final docs = await getApplicationDocumentsDirectory();
    final fallback = Directory('${docs.path}${Platform.pathSeparator}Photon Meteor');
    if (!await fallback.exists()) {
      await fallback.create(recursive: true);
    }
    return fallback.path;
  }

  /// Default Windows directory for saving exported `.png` lightplate presets:
  /// `<ExportDir>/Lightplates` (default `Pictures\Photon Meteor\Lightplates`).
  Future<String> defaultWindowsLightplateDir() async {
    final base = await resolveConfiguredWindowsExportDir();
    final lpDir = Directory('$base${Platform.pathSeparator}Lightplates');
    if (!await lpDir.exists()) {
      await lpDir.create(recursive: true);
    }
    return lpDir.path;
  }

  /// Resolves the active Windows directory for saving `.png` lightplate presets as a `Lightplates`
  /// subfolder inside the unified export folder ([configuredDir] or `Pictures\Photon Meteor`).
  Future<String> resolveWindowsLightplateDir(String? configuredDir) async {
    final base = await resolveWindowsExportDir(configuredDir);
    final norm = base.replaceAll(RegExp(r'[/\\]+$'), '');
    final lower = norm.toLowerCase();
    final targetPath = (lower.endsWith('${Platform.pathSeparator}lightplates') ||
            lower.endsWith('/lightplates'))
        ? norm
        : '$norm${Platform.pathSeparator}Lightplates';
    final dir = Directory(targetPath);
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir.path;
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

  /// Bump whenever `assets/reference/standard.png` is replaced so all reference-based
  /// lightplate covers (including all built-in lightplates) automatically regenerate.
  static const int kEmbeddedReferenceVersion = 1;

  /// Ensures the embedded reference image (`assets/reference/standard.png`) is extracted to app
  /// documents directory and returns its readable absolute path.
  Future<String> ensureEmbeddedReferencePath() async {
    final dataDir = await appDataDir();
    final refDir = Directory(
      '${dataDir.path}${Platform.pathSeparator}reference',
    );
    if (!await refDir.exists()) {
      await refDir.create(recursive: true);
    }
    final outFile = File('${refDir.path}${Platform.pathSeparator}standard.png');
    final verFile = File('${refDir.path}${Platform.pathSeparator}standard.version');
    int? storedVer;
    try {
      if (await verFile.exists()) {
        storedVer = int.tryParse((await verFile.readAsString()).trim());
      }
    } catch (_) {}
    final data = await rootBundle.load('assets/reference/standard.png');
    final bytes = data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes);
    if (!await outFile.exists() ||
        await outFile.length() != bytes.length ||
        storedVer != kEmbeddedReferenceVersion) {
      await outFile.writeAsBytes(bytes, flush: true);
      try {
        await verFile.writeAsString('$kEmbeddedReferenceVersion', flush: true);
      } catch (_) {}
    }
    return outFile.path;
  }

  /// Generates (or reuses cached) 32-bit IEEE float Rec.2020 `.pmdng` reference chart
  /// on demand so importing the built-in reference photo matches real `.pmdng` grading feel
  /// without bundling a large binary inside the app package.
  Future<String> ensureEmbeddedReferencePmdngPath() async {
    final dataDir = await appDataDir();
    final refDir = Directory(
      '${dataDir.path}${Platform.pathSeparator}reference',
    );
    if (!await refDir.exists()) {
      await refDir.create(recursive: true);
    }
    final outFile = File('${refDir.path}${Platform.pathSeparator}standard_ref_32bit.pmdng');
    final verFile = File('${refDir.path}${Platform.pathSeparator}standard_ref_32bit.version');
    const int kPmdngRefVersion = 5;
    int? storedVer;
    try {
      if (await verFile.exists()) {
        storedVer = int.tryParse((await verFile.readAsString()).trim());
      }
    } catch (_) {}
    final needGen = !await outFile.exists() ||
        (await outFile.length()) < 1024 * 1024 ||
        storedVer != kPmdngRefVersion;
    if (needGen) {
      final ok = PhotonBridge.instance.generateReferencePmdng(outFile.path);
      if (ok && await outFile.exists()) {
        try {
          await verFile.writeAsString('$kPmdngRefVersion', flush: true);
        } catch (_) {}
        return outFile.path;
      }
      // Fallback to PNG reference if native FFI is unavailable (e.g. headless widget tests)
      return ensureEmbeddedReferencePath();
    }
    return outFile.path;
  }

  /// Batch-deletes MediaStore URIs or local files in PMCamera.
  /// On Android 11+, merges any non-owned URIs into a single system MediaStore.createDeleteRequest prompt.
  /// Returns the subset of original input strings whose backing files are confirmed deleted (or already absent).
  Future<Set<String>> deleteAndroidMediaUris(List<String> urisOrPaths) async {
    final cleaned = urisOrPaths.map((e) => e.trim()).where((e) => e.isNotEmpty).toList();
    if (cleaned.isEmpty) return const <String>{};
    if (Platform.isAndroid) {
      try {
        final res = await _channel.invokeListMethod<String>(
          'deleteMediaUris',
          {'uris': cleaned},
        );
        if (res != null) {
          return res.toSet();
        }
      } catch (_) {}
      return const <String>{};
    }
    final deleted = <String>{};
    for (final p in cleaned) {
      try {
        final f = File(p);
        if (!f.existsSync()) {
          deleted.add(p);
        } else {
          f.deleteSync();
          deleted.add(p);
        }
      } catch (_) {}
    }
    return deleted;
  }

  /// Returns the local PMRE project folder on desktop/non-Android platforms
  /// (`<exportDir>/PMRE`), creating it if needed.
  Future<Directory> pmreLocalDir() async {
    final base = await resolveConfiguredWindowsExportDir();
    final dir = Directory('$base${Platform.pathSeparator}PMRE');
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir;
  }

  /// Saves a `.pmre` Raw Engineer project JSON file to `Documents/Photon Meteor/PMRE` (Android)
  /// or `<exportDir>/PMRE` (Windows/Desktop). Returns the saved URI or file path.
  Future<String> savePmreProject({
    required String fileName,
    required String content,
  }) async {
    final safeName = fileName.toLowerCase().endsWith('.pmre') ? fileName : '$fileName.pmre';
    if (Platform.isAndroid) {
      final saved = await _channel.invokeMethod<String>('savePmreProject', {
        'fileName': safeName,
        'content': content,
      });
      if (saved != null && saved.isNotEmpty) return saved;
    }
    final dir = await pmreLocalDir();
    final file = File('${dir.path}${Platform.pathSeparator}$safeName');
    await file.writeAsString(content);
    return file.path;
  }

  /// Scans externally copied or previously saved `.pmre` files in the PMRE folder.
  /// Each entry contains `{fileName, uri, modifiedMs, content}`.
  Future<List<Map<String, dynamic>>> scanPmreProjects() async {
    if (Platform.isAndroid) {
      try {
        final rawList = await _channel.invokeListMethod<dynamic>('scanPmreProjects');
        if (rawList != null) {
          return rawList
              .whereType<Map<dynamic, dynamic>>()
              .map((m) => Map<String, dynamic>.from(m))
              .toList();
        }
      } catch (_) {}
      return const <Map<String, dynamic>>[];
    }
    final dir = await pmreLocalDir();
    final out = <Map<String, dynamic>>[];
    try {
      await for (final entity in dir.list(followLinks: false)) {
        if (entity is File && entity.path.toLowerCase().endsWith('.pmre')) {
          try {
            final content = await entity.readAsString();
            final stat = await entity.stat();
            final name = entity.path.split(RegExp(r'[/\\]')).last;
            out.add(<String, dynamic>{
              'fileName': name,
              'uri': entity.path,
              'modifiedMs': stat.modified.millisecondsSinceEpoch,
              'content': content,
            });
          } catch (_) {}
        }
      }
    } catch (_) {}
    out.sort((a, b) => ((b['modifiedMs'] as int?) ?? 0).compareTo((a['modifiedMs'] as int?) ?? 0));
    return out;
  }

  /// Deletes a `.pmre` project file purely inside Photon Meteor's PMRE folder.
  Future<bool> deletePmreProject(String fileName) async {
    final safeName = fileName.toLowerCase().endsWith('.pmre') ? fileName : '$fileName.pmre';
    if (Platform.isAndroid) {
      try {
        final ok = await _channel.invokeMethod<bool>('deletePmreProject', {'fileName': safeName});
        return ok ?? false;
      } catch (_) {
        return false;
      }
    }
    try {
      final dir = await pmreLocalDir();
      final f = File('${dir.path}${Platform.pathSeparator}$safeName');
      if (await f.exists()) {
        await f.delete();
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  /// Deletes a MediaStore URI or local file created by Photon Meteor (e.g., camera-captured DNG).
  Future<bool> deleteAndroidMediaUri(String uriOrPath) async {
    if (uriOrPath.isEmpty) return false;
    if (Platform.isAndroid && uriOrPath.startsWith('content://')) {
      try {
        final ok = await _channel.invokeMethod<bool>('deleteMediaUri', {'uri': uriOrPath});
        return ok ?? false;
      } catch (_) {
        return false;
      }
    }
    try {
      final f = File(uriOrPath);
      if (f.existsSync()) {
        f.deleteSync();
        return true;
      }
    } catch (_) {}
    return false;
  }
}

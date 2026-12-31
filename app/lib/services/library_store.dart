import 'dart:convert';
import 'dart:async';
import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:path_provider/path_provider.dart';

import '../models/edit_document.dart';
import '../models/raw_engineer_project.dart';
import 'app_settings_store.dart';
import 'photon_bridge.dart';
import 'storage_service.dart';

class CopySections {
  const CopySections({
    this.input = false,
    this.layers = true,
    this.print = false,
  });

  final bool input;
  final bool layers;
  final bool print;

  bool get anySelected => input || layers || print;
}

class PhotoLibraryItem {
  const PhotoLibraryItem({
    required this.id,
    required this.sourcePath,
    required this.displayName,
    required this.importedAtMs,
    required this.document,
    this.lastEditedAtMs,
    this.thumbnailPath,
    this.isRaw = false,
    this.capturedByCamera = false,
    this.rawMediaUri,
    this.isProject = false,
    this.pmreFileName,
  });

  final String id;
  final String sourcePath;
  final String displayName;
  final int importedAtMs;
  final int? lastEditedAtMs;
  final EditDocument document;
  final String? thumbnailPath;
  final bool isRaw;
  final bool capturedByCamera;
  final String? rawMediaUri;
  final bool isProject;
  final String? pmreFileName;

  int get sortTimestampMs => lastEditedAtMs ?? importedAtMs;

  PhotoLibraryItem copyWith({
    String? sourcePath,
    String? displayName,
    EditDocument? document,
    int? lastEditedAtMs,
    String? thumbnailPath,
    bool? isRaw,
    bool? capturedByCamera,
    String? rawMediaUri,
    bool? isProject,
    String? pmreFileName,
  }) =>
      PhotoLibraryItem(
        id: id,
        sourcePath: sourcePath ?? this.sourcePath,
        displayName: displayName ?? this.displayName,
        importedAtMs: importedAtMs,
        lastEditedAtMs: lastEditedAtMs ?? this.lastEditedAtMs,
        document: document ?? this.document,
        thumbnailPath: thumbnailPath ?? this.thumbnailPath,
        isRaw: isRaw ?? this.isRaw,
        capturedByCamera: capturedByCamera ?? this.capturedByCamera,
        rawMediaUri: rawMediaUri ?? this.rawMediaUri,
        isProject: isProject ?? this.isProject,
        pmreFileName: pmreFileName ?? this.pmreFileName,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'source_path': sourcePath,
        'display_name': displayName,
        'imported_at_ms': importedAtMs,
        if (lastEditedAtMs != null) 'last_edited_at_ms': lastEditedAtMs,
        'document': document.toJson(),
        'thumbnail_path': thumbnailPath,
        'is_raw': isRaw,
        if (capturedByCamera) 'captured_by_camera': true,
        if (rawMediaUri != null) 'raw_media_uri': rawMediaUri,
        if (isProject) 'is_project': true,
        if (pmreFileName != null) 'pmre_file_name': pmreFileName,
      };

  factory PhotoLibraryItem.fromJson(Map<String, dynamic> json) => PhotoLibraryItem(
        id: json['id'] as String,
        sourcePath: json['source_path'] as String,
        displayName: json['display_name'] as String,
        importedAtMs: json['imported_at_ms'] as int? ?? 0,
        lastEditedAtMs: json['last_edited_at_ms'] as int?,
        document: EditDocument.fromJson(json['document'] as Map<String, dynamic>),
        thumbnailPath: json['thumbnail_path'] as String?,
        isRaw: json['is_raw'] as bool? ?? false,
        capturedByCamera: json['captured_by_camera'] as bool? ?? false,
        rawMediaUri: json['raw_media_uri'] as String?,
        isProject: json['is_project'] as bool? ?? false,
        pmreFileName: json['pmre_file_name'] as String?,
      );
}

class LibraryStore {
  LibraryStore._();
  static final LibraryStore instance = LibraryStore._();

  Future<void> _ioQueue = Future<void>.value();
  Directory? _overrideStorageDir;

  /// Overrides the storage directory for unit tests. Pass null to restore default.
  void setTestStorageDir(Directory? dir) {
    _overrideStorageDir = dir;
    _ioQueue = Future<void>.value();
  }

  Future<T> _enqueueIo<T>(Future<T> Function() action) {
    final prev = _ioQueue;
    final next = prev.catchError((_) {}).then((_) => action());
    _ioQueue = next.then<void>((_) {}, onError: (_) {});
    return next;
  }

  Future<File> _indexFile() async {
    final override = _overrideStorageDir;
    final folder = override ?? await StorageService.instance.appDataDir();
    if (!await folder.exists()) {
      await folder.create(recursive: true);
    }
    return File('${folder.path}${Platform.pathSeparator}library.json');
  }

  Future<Directory> _thumbDir() async {
    final cache = await getTemporaryDirectory();
    final dir = Directory('${cache.path}${Platform.pathSeparator}photon_thumbs');
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir;
  }

  static List<PhotoLibraryItem> sortByRecent(List<PhotoLibraryItem> items) {
    final sorted = List<PhotoLibraryItem>.from(items);
    sorted.sort((a, b) => b.sortTimestampMs.compareTo(a.sortTimestampMs));
    return sorted;
  }

  List<PhotoLibraryItem>? _tryParseLibraryJson(String raw) {
    if (raw.trim().isEmpty) return null;
    try {
      final decoded = jsonDecode(raw);
      if (decoded is! List<dynamic>) return null;
      final list = decoded
          .map((e) => PhotoLibraryItem.fromJson(e as Map<String, dynamic>))
          .toList();
      return sortByRecent(list);
    } catch (_) {
      return null;
    }
  }

  Future<void> _atomicReplaceFile(File tmp, File target) async {
    try {
      await tmp.rename(target.path);
      return;
    } catch (_) {
      // On Windows, File.rename may fail if target exists; .bak is already flushed.
      if (await target.exists()) {
        await target.delete();
      }
      await tmp.rename(target.path);
    }
  }

  Future<void> _saveAllUnlocked(List<PhotoLibraryItem> items) async {
    final file = await _indexFile();
    final tmp = File('${file.path}.tmp');
    final bak = File('${file.path}.bak');
    final bakTmp = File('${file.path}.bak.tmp');

    final payload = jsonEncode(items.map((e) => e.toJson()).toList());
    await tmp.writeAsString(payload, flush: true);
    if (!await tmp.exists() || await tmp.length() == 0) {
      throw StateError('LibraryStore temporary file write produced empty file');
    }

    // Preserve previous valid library.json into library.json.bak before replacing.
    if (await file.exists()) {
      try {
        final prevRaw = await file.readAsString();
        if (_tryParseLibraryJson(prevRaw) != null) {
          await bakTmp.writeAsString(prevRaw, flush: true);
          await _atomicReplaceFile(bakTmp, bak);
        }
      } catch (_) {}
    }

    await _atomicReplaceFile(tmp, file);
  }

  Future<List<PhotoLibraryItem>> _loadAllUnlocked() async {
    final file = await _indexFile();
    final tmp = File('${file.path}.tmp');
    final bak = File('${file.path}.bak');

    Future<List<PhotoLibraryItem>?> readCandidate(File f) async {
      try {
        if (!await f.exists()) return null;
        final raw = await f.readAsString();
        return _tryParseLibraryJson(raw);
      } catch (_) {
        return null;
      }
    }

    final primary = await readCandidate(file);
    if (primary != null) {
      return primary;
    }

    // 3-tier crash recovery: try .tmp (crash mid-rename) then .bak (last known good).
    final fromTmp = await readCandidate(tmp);
    if (fromTmp != null) {
      try {
        await _saveAllUnlocked(fromTmp);
      } catch (_) {}
      return fromTmp;
    }

    final fromBak = await readCandidate(bak);
    if (fromBak != null) {
      try {
        await _saveAllUnlocked(fromBak);
      } catch (_) {}
      return fromBak;
    }

    // Preserve corrupt primary file for forensics instead of silently deleting it.
    if (await file.exists()) {
      try {
        final corrupt = File('${file.path}.corrupt.${DateTime.now().millisecondsSinceEpoch}');
        await file.copy(corrupt.path);
      } catch (_) {}
    }
    return [];
  }

  Future<List<PhotoLibraryItem>> loadAll() {
    return _enqueueIo(_loadAllUnlocked);
  }

  Future<void> saveAll(List<PhotoLibraryItem> items) {
    final snapshot = List<PhotoLibraryItem>.from(items);
    return _enqueueIo(() => _saveAllUnlocked(snapshot));
  }

  /// Atomically inserts or replaces [item] by id inside the serialized I/O queue,
  /// preventing concurrent read-modify-write races from wiping existing library entries.
  Future<List<PhotoLibraryItem>> upsertItem(PhotoLibraryItem item) {
    return _enqueueIo(() async {
      final existing = await _loadAllUnlocked();
      final idx = existing.indexWhere((e) => e.id == item.id);
      final next = List<PhotoLibraryItem>.from(existing);
      if (idx >= 0) {
        next[idx] = item;
      } else {
        next.insert(0, item);
      }
      final sorted = sortByRecent(next);
      await _saveAllUnlocked(sorted);
      return sorted;
    });
  }

  /// Atomically updates the item matching [id] inside the serialized I/O queue.
  /// Returns the updated item if found, or null if absent.
  Future<PhotoLibraryItem?> updateItem(
    String id,
    PhotoLibraryItem Function(PhotoLibraryItem current) updater,
  ) {
    return _enqueueIo(() async {
      final existing = await _loadAllUnlocked();
      final idx = existing.indexWhere((e) => e.id == id);
      if (idx < 0) return null;
      final updated = updater(existing[idx]);
      final next = List<PhotoLibraryItem>.from(existing);
      next[idx] = updated;
      await _saveAllUnlocked(sortByRecent(next));
      return updated;
    });
  }

  static const _rawExtensions = {
    '.arw',
    '.dng',
    '.pmdng',
    '.cr2',
    '.cr3',
    '.crw',
    '.nef',
    '.nrw',
    '.raf',
    '.orf',
    '.ori',
    '.rw2',
    '.pef',
    '.srw',
    '.3fr',
    '.fff',
    '.iiq',
    '.rwl',
    '.erf',
    '.mrw',
    '.x3f',
    '.mos',
    '.kdc',
    '.dcr',
    '.sr2',
    '.srf',
    '.gpr',
  };

  static bool looksLikeRaw(String path) {
    final lower = path.toLowerCase();
    final dot = lower.lastIndexOf('.');
    if (dot < 0) return false;
    return _rawExtensions.contains(lower.substring(dot));
  }

  /// Imports references to existing files without duplicating original image files.
  /// Round 211: Clamps imported photo's original-brightness projection EV compensation
  /// to the editor Print exposure slider range `[-5.0, 5.0]`.
  static double clampImportProjectionEv(double ev) =>
      ev.isFinite ? ev.clamp(-5.0, 5.0) : 0.0;

  Future<List<PhotoLibraryItem>> importPaths(
    List<String> sourcePaths, {
    DefaultBinningPreference binningPreference = DefaultBinningPreference.auto12Mp,
    bool generateThumbnails = false,
    bool allowDuplicates = false,
    bool markAsPmCamera = false,
    void Function(int done, int total, String currentName)? onProgress,
  }) async {
    final items = await loadAll();
    final seen = items.map((it) => it.sourcePath).toSet();
    final pending = <String>[];
    for (final raw in sourcePaths) {
      final src = raw.trim();
      if (src.isEmpty) continue;
      if (!allowDuplicates && seen.contains(src)) continue;
      seen.add(src);
      pending.add(src);
    }

    final total = pending.length;
    final now = DateTime.now().millisecondsSinceEpoch;
    for (var i = 0; i < total; i++) {
      final src = pending[i];
      final resolvedName = await StorageService.instance.getDisplayName(src);
      final name = (resolvedName != null && resolvedName.isNotEmpty)
          ? resolvedName
          : _extractDisplayName(src);
      onProgress?.call(i, total, name);

      var initialDoc = EditDocument.defaults(
        pixelBinning: binningPreference == DefaultBinningPreference.auto12Mp
            ? PixelBinningMode.original
            : binningPreference.resolveForImageSize(0, 0),
      );
      bool? detectedRaw;
      try {
        final probe = await StorageService.instance.withReadablePath(
          src,
          (readable) async {
            final meta = await PhotonWorker.instance.inspectImage(readable);
            double origCompEv = 0.0;
            try {
              origCompEv = await PhotonWorker.instance.measureOriginalBrightnessEv(readable);
            } catch (_) {}
            return (meta: meta, origCompEv: origCompEv);
          },
        );
        final meta = probe.meta;
        if (meta['is_raw'] is bool) {
          detectedRaw = meta['is_raw'] as bool;
        }
        final ow = (meta['width'] as num?)?.toInt() ?? 0;
        final oh = (meta['height'] as num?)?.toInt() ?? 0;
        if (ow > 0 && oh > 0) {
          final binMode = binningPreference.resolveForImageSize(ow, oh);
          initialDoc = initialDoc.copyWith(
            input: initialDoc.input.copyWith(pixelBinning: binMode),
          );
        }
        final csWire = meta['detected_color_space'] as String?;
        final compEv = clampImportProjectionEv(probe.origCompEv);
        if ((csWire != null && csWire.isNotEmpty) || compEv.abs() > 1e-4) {
          initialDoc = initialDoc.copyWith(
            print: initialDoc.print.copyWith(
              outputColorSpace: (csWire != null && csWire.isNotEmpty)
                  ? OutputColorSpace.fromWire(csWire)
                  : initialDoc.print.outputColorSpace,
              exposureEv: compEv,
            ),
          );
        }
      } catch (_) {}

      final inPmCamera = markAsPmCamera || await StorageService.instance.isInPmCameraFolder(src);
      String? canonicalPmUri;
      if (inPmCamera) {
        canonicalPmUri = await StorageService.instance.resolveCanonicalPmCameraUri(name) ?? src;
      }
      var item = PhotoLibraryItem(
        id: 'photo_${now}_$i',
        sourcePath: src,
        displayName: name,
        importedAtMs: now + i,
        document: initialDoc,
        isRaw: detectedRaw ?? (looksLikeRaw(name) || looksLikeRaw(src)),
        capturedByCamera: inPmCamera,
        rawMediaUri: inPmCamera ? canonicalPmUri : null,
      );
      if (generateThumbnails) {
        try {
          item = await refreshThumbnail(item);
        } catch (_) {}
      }
      items.insert(0, item);
      final sortedStep = sortByRecent(items);
      await saveAll(sortedStep);
      onProgress?.call(i + 1, total, name);
    }
    final sorted = sortByRecent(items);
    await saveAll(sorted);
    return sorted;
  }

  static final RegExp _mediaStoreIdRe = RegExp(
    r'(?:media|file)/(\d+)$|(?:image|document|video)(?:%3A|:)(\d+)$',
    caseSensitive: false,
  );

  /// Extracts canonical identity keys for an item's underlying original file so that
  /// duplicate imports via different URI schemes (e.g., MediaStore URI vs Android Photo Picker
  /// URI vs Documents URI vs file path) are reliably recognized as referencing the same original.
  static Set<String> canonicalOriginalKeys(PhotoLibraryItem item) {
    final keys = <String>{};
    void addPathKeys(String? raw) {
      if (raw == null) return;
      final trimmed = raw.trim();
      if (trimmed.isEmpty) return;
      keys.add(Platform.isWindows ? trimmed.toLowerCase() : trimmed);
      final cleaned = trimmed.split('?').first;
      final m = _mediaStoreIdRe.firstMatch(cleaned);
      if (m != null) {
        final id = m.group(1) ?? m.group(2);
        if (id != null && id.isNotEmpty) {
          keys.add('msid:$id');
        }
      }
    }

    addPathKeys(item.sourcePath);
    addPathKeys(item.rawMediaUri);

    // Always include displayName / filename keys as well so that even if a re-imported
    // copy via Android Photo Picker / File Picker stripped RELATIVE_PATH (capturedByCamera=false),
    // it still matches the surviving PMCamera original by MediaStore ID or filename.
    final dn = item.displayName.trim().toLowerCase();
    if (dn.isNotEmpty) {
      keys.add('pm_name:$dn');
    }
    for (final raw in [item.sourcePath, item.rawMediaUri]) {
      if (raw == null || raw.trim().isEmpty) continue;
      final seg = _extractDisplayName(raw).trim().toLowerCase();
      if (seg.contains('.')) {
        keys.add('pm_name:$seg');
      }
    }
    return keys;
  }

  /// Removes edit records & cached thumbnails from Photon Meteor.
  /// For PMCamera (red-dot) photos owned/managed by Photon Meteor, deletes the underlying originals
  /// ONLY when the last remaining edit referencing that original is being deleted (using Android 11+
  /// batch MediaStore.createDeleteRequest when needed), and only removes records whose originals
  /// were confirmed deleted so denied deletions won't bounce back on re-scan.
  Future<List<PhotoLibraryItem>> deleteEditRecords(Set<String> ids) async {
    final items = await loadAll();
    // Collect canonical original keys still referenced by surviving edit records so deleting
    // one duplicate edit (even if re-imported via Photo Picker with a different URI) never removes
    // a PMCamera original still used by another edit.
    final survivingKeys = <String>{};
    for (final it in items) {
      if (ids.contains(it.id)) continue;
      survivingKeys.addAll(canonicalOriginalKeys(it));
    }
    final pmTargets = <String>[];
    final queuedTargetByKey = <String, String>{};
    final pmTargetByItemId = <String, String>{};
    for (final it in items) {
      if (!ids.contains(it.id)) continue;
      if (it.isProject) continue;
      final isPmItem = it.capturedByCamera ||
          it.id.startsWith('de_') ||
          it.id.startsWith('re_out_') ||
          it.displayName.toUpperCase().startsWith('PM_DE_') ||
          it.displayName.toUpperCase().startsWith('PM_RE_') ||
          StorageService.pathLooksLikePmCamera(it.sourcePath) ||
          StorageService.pathLooksLikePmCamera(it.rawMediaUri);
      if (isPmItem) {
        final itemKeys = canonicalOriginalKeys(it);
        final stillReferencedBySurviving = itemKeys.any(survivingKeys.contains);
        if (stillReferencedBySurviving) continue;
        final rawTarget = (it.rawMediaUri != null && it.rawMediaUri!.isNotEmpty)
            ? it.rawMediaUri!
            : it.sourcePath;
        if (rawTarget.isNotEmpty) {
          String? existingQueued;
          for (final k in itemKeys) {
            final q = queuedTargetByKey[k];
            if (q != null) {
              existingQueued = q;
              break;
            }
          }
          final effectiveTarget = existingQueued ?? rawTarget;
          if (existingQueued == null) {
            pmTargets.add(effectiveTarget);
          }
          for (final k in itemKeys) {
            queuedTargetByKey[k] = effectiveTarget;
          }
          pmTargetByItemId[it.id] = effectiveTarget;
        }
      }
    }

    final confirmedDeletedTargets = pmTargets.isNotEmpty
        ? await StorageService.instance.deleteAndroidMediaUris(pmTargets)
        : const <String>{};

    final next = <PhotoLibraryItem>[];
    for (final it in items) {
      if (ids.contains(it.id)) {
        if (it.isProject) {
          final pmreName = it.pmreFileName ?? '${it.displayName}.pmre';
          await StorageService.instance.deletePmreProject(pmreName);
          if (it.sourcePath.isNotEmpty) {
            final localF = File(it.sourcePath);
            if (await localF.exists()) {
              try { await localF.delete(); } catch (_) {}
            }
          }
        }
        final pmTarget = pmTargetByItemId[it.id];
        if (pmTarget != null && !confirmedDeletedTargets.contains(pmTarget)) {
          // User denied Android system delete consent (or deletion failed):
          // keep the record so it doesn't silently vanish and re-import on next home visit.
          next.add(it);
          continue;
        }
        if (it.thumbnailPath != null) {
          final f = File(it.thumbnailPath!);
          if (await f.exists()) {
            await f.delete();
          }
        }
        await StorageService.instance.deleteCachedFilesForSource(it.sourcePath);
      } else {
        next.add(it);
      }
    }
    await saveAll(next);
    return next;
  }

  static EditDocument applyCopiedSections({
    required EditDocument src,
    required EditDocument dst,
    required CopySections sections,
  }) {
    InputParams? nextInput;
    if (sections.input && sections.layers) {
      nextInput = src.input;
    } else if (sections.input) {
      // Energy curve belongs to Imaging (layers), so copying Restore alone preserves destination lumaCurve.
      nextInput = src.input.copyWith(lumaCurve: dst.input.lumaCurve);
    } else if (sections.layers) {
      nextInput = dst.input.copyWith(lumaCurve: src.input.lumaCurve);
    }
    PrintParams? nextPrint;
    if (sections.print && sections.layers) {
      nextPrint = src.print;
    } else if (sections.print) {
      // Latitude (dynamicRangeStops) belongs to Imaging (layers), so copying Projection alone preserves destination dynamicRangeStops.
      nextPrint = src.print.copyWith(dynamicRangeStops: dst.print.dynamicRangeStops);
    } else if (sections.layers) {
      nextPrint = dst.print.copyWith(dynamicRangeStops: src.print.dynamicRangeStops);
    }
    return dst.copyWith(
      input: nextInput,
      layers: sections.layers ? List<LayerItem>.from(src.layers) : null,
      print: nextPrint,
      imagingInitialized: sections.layers ? src.imagingInitialized : null,
      spectralInit: sections.layers ? src.spectralInit : null,
    );
  }

  /// Writes an instant lightweight PNG thumbnail from an in-memory RGBA preview buffer
  /// (<10ms, zero RAW decode or GPU work) so newly captured photos appear immediately
  /// and survive unexpected app termination before full background export/render finishes.
  Future<PhotoLibraryItem> writeQuickPreviewThumbnail(
    PhotoLibraryItem item,
    Uint8List rgba,
    int width,
    int height,
  ) async {
    if (width <= 0 || height <= 0 || rgba.length < width * height * 4) {
      return item;
    }
    try {
      final completer = Completer<ui.Image>();
      ui.decodeImageFromPixels(
        rgba,
        width,
        height,
        ui.PixelFormat.rgba8888,
        completer.complete,
      );
      final img = await completer.future;
      final byteData = await img.toByteData(format: ui.ImageByteFormat.png);
      img.dispose();
      if (byteData == null) return item;
      final thumbDir = await _thumbDir();
      final outPng =
          '${thumbDir.path}${Platform.pathSeparator}${item.id}_quick_${DateTime.now().millisecondsSinceEpoch}.png';
      await File(outPng).writeAsBytes(byteData.buffer.asUint8List(), flush: false);
      return item.copyWith(thumbnailPath: outPng);
    } catch (_) {
      return item;
    }
  }

  Future<String> allocateThumbnailPath(String itemId) async {
    final thumbDir = await _thumbDir();
    return '${thumbDir.path}${Platform.pathSeparator}${itemId}_${DateTime.now().millisecondsSinceEpoch}.png';
  }

  Future<PhotoLibraryItem> refreshThumbnail(
    PhotoLibraryItem item, {
    String? readableSourceOverride,
    bool deleteOldImmediately = true,
    bool background = false,
  }) async {
    try {
      final hasOverride = readableSourceOverride != null &&
          readableSourceOverride.isNotEmpty &&
          await File(readableSourceOverride).exists();
      final readable = hasOverride
          ? readableSourceOverride
          : await StorageService.instance.acquireReadablePath(item.sourcePath);
      if (readable.isEmpty) return item;
      final outPng = await allocateThumbnailPath(item.id);
      final docJson = item.document.toJsonString();
      final Map<String, dynamic> res;
      try {
        res = background
            ? await PhotonExportWorker.instance.renderExportThumbnailPng(
                srcPath: readable,
                docJson: docJson,
                maxEdge: 380,
                outPngPath: outPng,
              )
            : await PhotonWorker.instance.renderThumbnailPng(
                srcPath: readable,
                docJson: docJson,
                maxEdge: 380,
                outPngPath: outPng,
              );
      } finally {
        if (!hasOverride) {
          await StorageService.instance.releaseReadablePath(readable);
        }
      }
      final outFile = File(outPng);
      if (res['ok'] == true && await outFile.exists() && await outFile.length() > 0) {
        if (deleteOldImmediately && item.thumbnailPath != null && item.thumbnailPath != outPng) {
          final old = File(item.thumbnailPath!);
          if (await old.exists()) {
            try { await old.delete(); } catch (_) {}
          }
        }
        return item.copyWith(thumbnailPath: outPng);
      } else if (await outFile.exists()) {
        try { await outFile.delete(); } catch (_) {}
      }
    } catch (_) {}
    return item;
  }

  static String _extractDisplayName(String src) {
    final cleaned = src.split('?').first;
    final segs = cleaned.split(RegExp(r'[/\\]'));
    return segs.lastWhere((s) => s.isNotEmpty, orElse: () => 'photo');
  }

  /// Directory storing `.pmre` JSON files:
  /// - On Windows (when not overridden in tests), directly uses the unified `<exportDir>\PMRE`
  ///   so `.pmre` files live in ONE canonical folder instead of being duplicated in Documents.
  /// - On Android, uses app private storage cache alongside the MediaStore copy.
  Future<Directory> pmreCacheDir() async {
    if (_overrideStorageDir == null && Platform.isWindows) {
      return StorageService.instance.pmreLocalDir();
    }
    final root = (await _indexFile()).parent;
    final dir = Directory('${root.path}${Platform.pathSeparator}pmre');
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir;
  }

  /// Resolves every plate in [project] against [allItems] by filename,
  /// prioritizing items located in `PMCamera` when duplicate filenames exist.
  /// Returns `(resolvedPathsByPlateId, missingFileNames)`.
  ({Map<String, String> resolvedPaths, List<String> missingFileNames}) resolvePmrePlates(
    RawEngineerProject project,
    List<PhotoLibraryItem> allItems,
  ) {
    final plainItems = allItems.where((it) => !it.isProject).toList();
    final byId = <String, PhotoLibraryItem>{for (final it in plainItems) it.id: it};
    final byLowerName = <String, List<PhotoLibraryItem>>{};
    for (final it in plainItems) {
      final key = it.displayName.trim().toLowerCase();
      if (key.isEmpty) continue;
      (byLowerName[key] ??= <PhotoLibraryItem>[]).add(it);
    }

    bool isPmCameraItem(PhotoLibraryItem it) =>
        it.capturedByCamera ||
        StorageService.pathLooksLikePmCamera(it.sourcePath) ||
        StorageService.pathLooksLikePmCamera(it.rawMediaUri);

    final resolved = <String, String>{};
    final missing = <String>[];

    for (final plate in project.allPlates) {
      PhotoLibraryItem? matched;
      // 1. Check filename matches first with PMCamera priority
      final nameKey = plate.sourceFileName.trim().toLowerCase();
      final candidates = byLowerName[nameKey];
      if (candidates != null && candidates.isNotEmpty) {
        final pmCandidates = candidates.where(isPmCameraItem).toList();
        matched = pmCandidates.isNotEmpty ? pmCandidates.first : candidates.first;
      }
      // 2. Fallback to stored sourceItemId
      matched ??= plate.sourceItemId.isNotEmpty ? byId[plate.sourceItemId] : null;

      if (matched != null && matched.sourcePath.isNotEmpty) {
        resolved[plate.id] = matched.sourcePath;
      } else if (plate.sourcePath.isNotEmpty && File(plate.sourcePath).existsSync()) {
        resolved[plate.id] = plate.sourcePath;
      } else {
        missing.add(plate.sourceFileName.isNotEmpty ? plate.sourceFileName : plate.name);
      }
    }
    return (resolvedPaths: resolved, missingFileNames: missing);
  }

  /// Loads a [RawEngineerProject] from a `.pmre` [PhotoLibraryItem].
  Future<RawEngineerProject?> loadRawEngineerProject(PhotoLibraryItem item) async {
    if (!item.isProject) return null;
    try {
      final f = File(item.sourcePath);
      if (await f.exists()) {
        final raw = await f.readAsString();
        return RawEngineerProject.tryParseJson(raw);
      }
    } catch (_) {}
    return null;
  }

  /// Saves (creates or updates) a `.pmre` project both in app cache and in the user-visible
  /// `PMRE` folder (`Documents/Photon Meteor/PMRE` on Android / `<exportDir>/PMRE` on Windows),
  /// and upserts its [PhotoLibraryItem] card on the HomePage.
  Future<PhotoLibraryItem> saveRawEngineerProject({
    required RawEngineerProject project,
    Uint8List? previewRgba,
    int previewW = 0,
    int previewH = 0,
    String? existingItemId,
  }) async {
    final cacheDir = await pmreCacheDir();
    final safeFileName = '${project.name.replaceAll(RegExp(r'[^a-zA-Z0-9_\-一-鿿]'), '_')}.pmre';
    final cacheFile = File('${cacheDir.path}${Platform.pathSeparator}$safeFileName');
    final pretty = project.toPrettyJson();
    await cacheFile.writeAsString(pretty);
    if (!Platform.isWindows || _overrideStorageDir != null) {
      await StorageService.instance.savePmreProject(fileName: safeFileName, content: pretty);
    }

    String? thumbPath;
    if (previewRgba != null && previewW > 0 && previewH > 0) {
      final thumbDir = await _thumbDir();
      final thumbFile = File('${thumbDir.path}${Platform.pathSeparator}${project.id}_${DateTime.now().millisecondsSinceEpoch}.png');
      final pngBytes = await _encodeRgbaToPng(previewRgba, previewW, previewH);
      if (pngBytes != null) {
        await thumbFile.writeAsBytes(pngBytes, flush: true);
        thumbPath = thumbFile.path;
      }
    }

    final items = await loadAll();
    final targetId = existingItemId ?? project.id;
    final idx = items.indexWhere((e) => e.id == targetId || (e.isProject && e.pmreFileName == safeFileName));
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    final item = idx >= 0
        ? items[idx].copyWith(
            sourcePath: cacheFile.path,
            lastEditedAtMs: nowMs,
            thumbnailPath: thumbPath ?? items[idx].thumbnailPath,
            isProject: true,
            pmreFileName: safeFileName,
          )
        : PhotoLibraryItem(
            id: targetId,
            sourcePath: cacheFile.path,
            displayName: project.name,
            importedAtMs: project.createdAtMs > 0 ? project.createdAtMs : nowMs,
            lastEditedAtMs: nowMs,
            document: EditDocument.defaults(),
            thumbnailPath: thumbPath,
            isRaw: false,
            capturedByCamera: false,
            isProject: true,
            pmreFileName: safeFileName,
          );
    if (idx >= 0) {
      items[idx] = item;
    } else {
      items.insert(0, item);
    }
    await saveAll(items);
    return item;
  }

  /// Auto-syncs externally copied `.pmre` files from `Documents/Photon Meteor/PMRE` (Android)
  /// or `<exportDir>/PMRE` (Windows) into [LibraryStore].
  Future<int> syncExternalPmreProjects() async {
    final scanned = await StorageService.instance.scanPmreProjects();
    if (scanned.isEmpty) return 0;
    final items = await loadAll();
    final cacheDir = await pmreCacheDir();
    int added = 0;
    for (final entry in scanned) {
      final fileName = entry['fileName'] as String? ?? '';
      final content = entry['content'] as String? ?? '';
      final modMs = (entry['modifiedMs'] as int?) ?? DateTime.now().millisecondsSinceEpoch;
      if (fileName.isEmpty || content.isEmpty) continue;
      final parsed = RawEngineerProject.tryParseJson(content);
      if (parsed == null) continue;
      final cacheFile = File('${cacheDir.path}${Platform.pathSeparator}$fileName');
      await cacheFile.writeAsString(content);
      final existingIdx = items.indexWhere(
        (e) => e.isProject && (e.id == parsed.id || (e.pmreFileName?.toLowerCase() == fileName.toLowerCase())),
      );
      if (existingIdx < 0) {
        items.insert(
          0,
          PhotoLibraryItem(
            id: parsed.id,
            sourcePath: cacheFile.path,
            displayName: parsed.name,
            importedAtMs: parsed.createdAtMs > 0 ? parsed.createdAtMs : modMs,
            lastEditedAtMs: parsed.updatedAtMs > 0 ? parsed.updatedAtMs : modMs,
            document: EditDocument.defaults(),
            isRaw: false,
            capturedByCamera: false,
            isProject: true,
            pmreFileName: fileName,
          ),
        );
        added++;
      } else {
        // Keep cache file updated if external file is newer
        final existing = items[existingIdx];
        if (modMs > (existing.lastEditedAtMs ?? existing.importedAtMs)) {
          items[existingIdx] = existing.copyWith(
            sourcePath: cacheFile.path,
            lastEditedAtMs: modMs,
            pmreFileName: fileName,
          );
        }
      }
    }
    if (added > 0) {
      await saveAll(items);
    }
    return added;
  }

  static Future<Uint8List?> _encodeRgbaToPng(Uint8List rgba, int w, int h) async {
    // Minimal uncompressed PNG encoder (valid zlib stored blocks) so we don't need extra Flutter UI isolates.
    try {
      final raw = BytesBuilder(copy: false);
      for (int y = 0; y < h; y++) {
        raw.addByte(0); // filter type None
        final start = y * w * 4;
        raw.add(Uint8List.sublistView(rgba, start, start + w * 4));
      }
      final compressed = ZLibEncoder(level: 3).convert(raw.toBytes());
      final out = BytesBuilder(copy: false);
      out.add(const <int>[137, 80, 78, 71, 13, 10, 26, 10]);

      void writeChunk(String type, List<int> data) {
        final lenBuf = ByteData(4)..setUint32(0, data.length);
        out.add(lenBuf.buffer.asUint8List());
        final typeBytes = type.codeUnits;
        out.add(typeBytes);
        out.add(data);
        final crc = _crc32(<int>[...typeBytes, ...data]);
        final crcBuf = ByteData(4)..setUint32(0, crc);
        out.add(crcBuf.buffer.asUint8List());
      }

      final ihdr = ByteData(13)
        ..setUint32(0, w)
        ..setUint32(4, h)
        ..setUint8(8, 8)
        ..setUint8(9, 6)
        ..setUint8(10, 0)
        ..setUint8(11, 0)
        ..setUint8(12, 0);
      writeChunk('IHDR', ihdr.buffer.asUint8List());
      writeChunk('IDAT', compressed);
      writeChunk('IEND', const <int>[]);
      return out.toBytes();
    } catch (_) {
      return null;
    }
  }

  static int _crc32(List<int> data) {
    int crc = 0xFFFFFFFF;
    for (final b in data) {
      crc ^= b;
      for (int i = 0; i < 8; i++) {
        crc = (crc & 1) != 0 ? (crc >>> 1) ^ 0xEDB88320 : (crc >>> 1);
      }
    }
    return crc ^ 0xFFFFFFFF;
  }
}

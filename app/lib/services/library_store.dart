import 'dart:convert';
import 'dart:async';
import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:path_provider/path_provider.dart';

import '../models/edit_document.dart';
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

  int get sortTimestampMs => lastEditedAtMs ?? importedAtMs;

  PhotoLibraryItem copyWith({
    String? sourcePath,
    EditDocument? document,
    int? lastEditedAtMs,
    String? thumbnailPath,
    bool? isRaw,
    bool? capturedByCamera,
    String? rawMediaUri,
  }) =>
      PhotoLibraryItem(
        id: id,
        sourcePath: sourcePath ?? this.sourcePath,
        displayName: displayName,
        importedAtMs: importedAtMs,
        lastEditedAtMs: lastEditedAtMs ?? this.lastEditedAtMs,
        document: document ?? this.document,
        thumbnailPath: thumbnailPath ?? this.thumbnailPath,
        isRaw: isRaw ?? this.isRaw,
        capturedByCamera: capturedByCamera ?? this.capturedByCamera,
        rawMediaUri: rawMediaUri ?? this.rawMediaUri,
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
      );
}

class LibraryStore {
  LibraryStore._();
  static final LibraryStore instance = LibraryStore._();

  Future<void> _saveQueue = Future<void>.value();

  Future<File> _indexFile() async {
    final docDir = await getApplicationDocumentsDirectory();
    final folder = Directory('${docDir.path}${Platform.pathSeparator}photon_meteor');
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

  Future<List<PhotoLibraryItem>> loadAll() async {
    try {
      final file = await _indexFile();
      if (!await file.exists()) return [];
      final raw = await file.readAsString();
      final decoded = jsonDecode(raw) as List<dynamic>;
      final list = decoded
          .map((e) => PhotoLibraryItem.fromJson(e as Map<String, dynamic>))
          .toList();
      return sortByRecent(list);
    } catch (_) {
      return [];
    }
  }

  Future<void> saveAll(List<PhotoLibraryItem> items) {
    final snapshot = List<PhotoLibraryItem>.from(items);
    _saveQueue = _saveQueue.then((_) async {
      final file = await _indexFile();
      final tmp = File('${file.path}.tmp');
      await tmp.writeAsString(
        jsonEncode(snapshot.map((e) => e.toJson()).toList()),
        flush: true,
      );
      if (await file.exists()) {
        await file.delete();
      }
      await tmp.rename(file.path);
    });
    return _saveQueue;
  }

  static const _rawExtensions = {
    '.arw',
    '.dng',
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
  };

  static bool looksLikeRaw(String path) {
    final lower = path.toLowerCase();
    final dot = lower.lastIndexOf('.');
    if (dot < 0) return false;
    return _rawExtensions.contains(lower.substring(dot));
  }

  /// Imports references to existing files without duplicating original image files.
  Future<List<PhotoLibraryItem>> importPaths(
    List<String> sourcePaths, {
    DefaultBinningPreference binningPreference = DefaultBinningPreference.auto12Mp,
    bool generateThumbnails = false,
    bool allowDuplicates = false,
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
        final readable = await StorageService.instance.resolveReadablePath(src);
        final meta = await PhotonWorker.instance.inspectImage(readable);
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
        if (csWire != null && csWire.isNotEmpty) {
          initialDoc = initialDoc.copyWith(
            print: initialDoc.print.copyWith(
              outputColorSpace: OutputColorSpace.fromWire(csWire),
            ),
          );
        }
      } catch (_) {}

      final inPmCamera = await StorageService.instance.isInPmCameraFolder(src);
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
      final isPmItem = it.capturedByCamera ||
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

  Future<PhotoLibraryItem> refreshThumbnail(
    PhotoLibraryItem item, {
    String? readableSourceOverride,
    bool deleteOldImmediately = true,
  }) async {
    try {
      String readable = '';
      if (readableSourceOverride != null &&
          readableSourceOverride.isNotEmpty &&
          await File(readableSourceOverride).exists()) {
        readable = readableSourceOverride;
      } else {
        readable = await StorageService.instance.resolveReadablePath(item.sourcePath);
      }
      if (readable.isEmpty) return item;
      final thumbDir = await _thumbDir();
      final outPng = '${thumbDir.path}${Platform.pathSeparator}${item.id}_${DateTime.now().millisecondsSinceEpoch}.png';
      final docJson = item.document.toJsonString();
      final res = await PhotonWorker.instance.renderThumbnailPng(
        srcPath: readable,
        docJson: docJson,
        maxEdge: 380,
        outPngPath: outPng,
      );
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
}

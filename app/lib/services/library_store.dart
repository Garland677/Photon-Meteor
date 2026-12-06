import 'dart:convert';
import 'dart:io';

import 'package:path_provider/path_provider.dart';

import '../models/edit_document.dart';
import 'app_settings_store.dart';
import 'photon_bridge.dart';
import 'storage_service.dart';

class CopySections {
  const CopySections({
    this.input = true,
    this.layers = true,
    this.print = true,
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
    this.thumbnailPath,
    this.isRaw = false,
  });

  final String id;
  final String sourcePath;
  final String displayName;
  final int importedAtMs;
  final EditDocument document;
  final String? thumbnailPath;
  final bool isRaw;

  PhotoLibraryItem copyWith({
    EditDocument? document,
    String? thumbnailPath,
    bool? isRaw,
  }) =>
      PhotoLibraryItem(
        id: id,
        sourcePath: sourcePath,
        displayName: displayName,
        importedAtMs: importedAtMs,
        document: document ?? this.document,
        thumbnailPath: thumbnailPath ?? this.thumbnailPath,
        isRaw: isRaw ?? this.isRaw,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'source_path': sourcePath,
        'display_name': displayName,
        'imported_at_ms': importedAtMs,
        'document': document.toJson(),
        'thumbnail_path': thumbnailPath,
        'is_raw': isRaw,
      };

  factory PhotoLibraryItem.fromJson(Map<String, dynamic> json) => PhotoLibraryItem(
        id: json['id'] as String,
        sourcePath: json['source_path'] as String,
        displayName: json['display_name'] as String,
        importedAtMs: json['imported_at_ms'] as int? ?? 0,
        document: EditDocument.fromJson(json['document'] as Map<String, dynamic>),
        thumbnailPath: json['thumbnail_path'] as String?,
        isRaw: json['is_raw'] as bool? ?? false,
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

  Future<List<PhotoLibraryItem>> loadAll() async {
    try {
      final file = await _indexFile();
      if (!await file.exists()) return [];
      final raw = await file.readAsString();
      final decoded = jsonDecode(raw) as List<dynamic>;
      return decoded
          .map((e) => PhotoLibraryItem.fromJson(e as Map<String, dynamic>))
          .toList();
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
  }) async {
    final items = await loadAll();
    final now = DateTime.now().millisecondsSinceEpoch;
    for (var i = 0; i < sourcePaths.length; i++) {
      final src = sourcePaths[i].trim();
      if (src.isEmpty || items.any((it) => it.sourcePath == src)) continue;
      final resolvedName = await StorageService.instance.getDisplayName(src);
      final name = (resolvedName != null && resolvedName.isNotEmpty)
          ? resolvedName
          : _extractDisplayName(src);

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

      final item = PhotoLibraryItem(
        id: 'photo_${now}_$i',
        sourcePath: src,
        displayName: name,
        importedAtMs: now + i,
        document: initialDoc,
        isRaw: detectedRaw ?? (looksLikeRaw(name) || looksLikeRaw(src)),
      );
      items.insert(0, item);
    }
    await saveAll(items);
    return items;
  }

  /// Removes only edit records & cached thumbnails from Photon Meteor; never deletes original files.
  Future<List<PhotoLibraryItem>> deleteEditRecords(Set<String> ids) async {
    final items = await loadAll();
    final next = <PhotoLibraryItem>[];
    for (final it in items) {
      if (ids.contains(it.id)) {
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
    return dst.copyWith(
      input: sections.input ? src.input : null,
      layers: sections.layers ? List<LayerItem>.from(src.layers) : null,
      print: sections.print ? src.print : null,
      imagingInitialized: sections.layers ? src.imagingInitialized : null,
      spectralInit: sections.layers ? src.spectralInit : null,
    );
  }

  Future<PhotoLibraryItem> refreshThumbnail(PhotoLibraryItem item) async {
    try {
      final readable = await StorageService.instance.resolveReadablePath(item.sourcePath);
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
        if (item.thumbnailPath != null && item.thumbnailPath != outPng) {
          final old = File(item.thumbnailPath!);
          if (await old.exists()) await old.delete();
        }
        return item.copyWith(thumbnailPath: outPng);
      } else if (await outFile.exists()) {
        await outFile.delete();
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

import 'dart:convert';
import 'dart:io';

import 'package:path_provider/path_provider.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import 'photon_bridge.dart';

class PresetStore {
  PresetStore._();
  static final PresetStore instance = PresetStore._();

  static const String builtinNaturalId = 'builtin_natural';
  static const String builtinHighContrastFilmId = 'builtin_high_contrast_cinematic';
  static const String builtinKodak400Id = 'builtin_kodak_400';
  static const int kBuiltinPresetVersion = 8;

  static const Set<String> _legacyBuiltinIds = {
    'builtin_neutral',
    'builtin_vivid_spectral',
    builtinNaturalId,
    builtinHighContrastFilmId,
    builtinKodak400Id,
  };

  static bool isBuiltinId(String id) => _legacyBuiltinIds.contains(id);

  static bool isBuiltin(FilmPreset preset) => isBuiltinId(preset.id);

  /// Collapsed default Film preset layers used for new photos & resetting the Imaging section.
  List<LayerItem> defaultFilmPresetLayers() =>
      EditDocument.defaultFilmLayers(collapsed: true);

  /// Collapsed Natural preset layers.
  List<LayerItem> naturalPresetLayers() =>
      EditDocument.defaultNeutralLayers(collapsed: true);

  /// Returns the localized display name for built-in presets, or custom name as-is.
  static String displayName(FilmPreset preset, AppLocalizations l10n) {
    if (preset.id == builtinNaturalId || preset.id == 'builtin_neutral') {
      return l10n.presetNaturalName;
    }
    if (preset.id == builtinHighContrastFilmId || preset.id == 'builtin_vivid_spectral') {
      return l10n.presetHighContrastFilmName;
    }
    return preset.name;
  }

  /// Checks whether [candidate] collides case-insensitively with any existing packaged preset
  /// (including built-in ZH/EN localized names), optionally excluding [excludeId].
  static FilmPreset? findDuplicate(
    String candidate,
    List<FilmPreset> packagedPresets,
    AppLocalizations l10n, {
    String? excludeId,
  }) {
    final norm = candidate.trim().toLowerCase();
    if (norm.isEmpty) return null;
    for (final p in packagedPresets) {
      if (excludeId != null && p.id == excludeId) continue;
      if (p.name.trim().toLowerCase() == norm) return p;
      if (displayName(p, l10n).trim().toLowerCase() == norm) return p;
      if (isBuiltin(p)) {
        if (p.id == builtinNaturalId && (norm == '自然' || norm == 'natural')) {
          return p;
        }
        if (p.id == builtinHighContrastFilmId && (norm == '胶片' || norm == 'film')) {
          return p;
        }
      }
    }
    return null;
  }

  /// Checks whether [candidate] collides case-insensitively with any existing packaged preset.
  static bool isNameDuplicate(
    String candidate,
    List<FilmPreset> packagedPresets,
    AppLocalizations l10n, {
    String? excludeId,
  }) =>
      findDuplicate(candidate, packagedPresets, l10n, excludeId: excludeId) != null;

  static final RegExp _exportTimestampSuffixRe = RegExp(
    r'-(\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])([01]\d|2[0-3])([0-5]\d)([0-5]\d)$',
  );

  /// Formats `YYMMDDHHmmss` (e.g. `260101123456`) for exported `.pm` filenames.
  static String formatExportTimestamp(DateTime dt) {
    String p2(int n) => n.toString().padLeft(2, '0');
    return '${p2(dt.year % 100)}${p2(dt.month)}${p2(dt.day)}'
        '${p2(dt.hour)}${p2(dt.minute)}${p2(dt.second)}';
  }

  /// Builds `<safeName>-YYMMDDHHmmss.pm` for external `.pm` export files.
  static String buildTimestampedFileName(String presetName, {DateTime? now}) {
    final safe = presetName.trim().replaceAll(RegExp(r'[\\/:*?"<>|]'), '_');
    final base = safe.isEmpty ? 'Lightplate' : safe;
    return '$base-${formatExportTimestamp(now ?? DateTime.now())}.pm';
  }

  /// Strips an optional trailing `.pm` extension and `-YYMMDDHHmmss` timestamp suffix if valid.
  static String stripTimestampSuffix(String rawName) {
    var s = rawName.trim();
    if (s.toLowerCase().endsWith('.pm')) {
      s = s.substring(0, s.length - 3).trim();
    }
    final m = _exportTimestampSuffixRe.firstMatch(s);
    if (m != null) {
      final stripped = s.substring(0, m.start).trim();
      if (stripped.isNotEmpty) return stripped;
    }
    return s;
  }

  /// Computes auto-incrementing natural number name (`0, 1, 2, ...`) for temporary lightplates.
  static String nextTemporaryName(List<FilmPreset> temporaryPresets) {
    var maxN = -1;
    for (final t in temporaryPresets) {
      final parsed = int.tryParse(t.name.trim());
      if (parsed != null && parsed >= 0 && parsed > maxN) {
        maxN = parsed;
      }
    }
    return '${maxN + 1}';
  }

  Future<File> _storeFile() async {
    final dir = await getApplicationDocumentsDirectory();
    final folder = Directory('${dir.path}${Platform.pathSeparator}photon_meteor');
    if (!await folder.exists()) {
      await folder.create(recursive: true);
    }
    return File('${folder.path}${Platform.pathSeparator}presets.json');
  }

  /// Builds the Round-12 built-in presets with V-DIR enabled by default (Film first, then Natural).
  List<FilmPreset> builtinPresets() {
    final now = DateTime.now().millisecondsSinceEpoch;
    final filmLayers = EditDocument.defaultFilmLayers(collapsed: true);
    final naturalLayers = EditDocument.defaultNeutralLayers(collapsed: true);

    return [
      FilmPreset(
        id: builtinHighContrastFilmId,
        name: '胶片',
        version: kBuiltinPresetVersion,
        createdAtMs: now,
        layers: filmLayers,
      ),
      FilmPreset(
        id: builtinNaturalId,
        name: '自然',
        version: kBuiltinPresetVersion,
        createdAtMs: now,
        layers: naturalLayers,
      ),
    ];
  }

  Future<List<FilmPreset>> loadPresets({File? overrideFile}) async {
    try {
      final file = overrideFile ?? await _storeFile();
      final builtins = builtinPresets();
      if (!await file.exists()) {
        await _saveAll(builtins, overrideFile: file);
        return builtins;
      }
      final raw = await file.readAsString();
      final parsed = (jsonDecode(raw) as List<dynamic>)
          .map((e) => FilmPreset.fromJson(e as Map<String, dynamic>))
          .toList();

      // Upgrade legacy built-in presets (and purge removed Kodak 400) while preserving all custom presets.
      final needsUpgrade = !parsed.any((p) => p.id == builtinNaturalId && p.version >= kBuiltinPresetVersion) ||
          !parsed.any((p) => p.id == builtinHighContrastFilmId && p.version >= kBuiltinPresetVersion) ||
          parsed.any((p) => p.id == builtinKodak400Id) ||
          parsed.any((p) => p.id == 'builtin_neutral' || p.id == 'builtin_vivid_spectral');

      // Ensure built-ins are always pinned at the top, followed by user presets.
      final custom = parsed.where((p) => !_legacyBuiltinIds.contains(p.id)).toList();
      final builtinsFirst = [...builtins, ...custom];
      final alreadySorted = parsed.length == builtinsFirst.length &&
          parsed.length >= builtins.length &&
          builtins.asMap().entries.every((e) => parsed[e.key].id == e.value.id);

      if (!needsUpgrade && alreadySorted) {
        return parsed;
      }

      await _saveAll(builtinsFirst, overrideFile: file);
      return builtinsFirst;
    } catch (_) {
      return builtinPresets();
    }
  }

  Future<void> _saveAll(List<FilmPreset> presets, {File? overrideFile}) async {
    try {
      final file = overrideFile ?? await _storeFile();
      if (!await file.parent.exists()) {
        await file.parent.create(recursive: true);
      }
      final encoded = jsonEncode(presets.map((p) => p.toJson()).toList());
      await file.writeAsString(encoded, flush: true);
    } catch (_) {}
  }

  Future<List<FilmPreset>> saveAndExportPreset({
    required String name,
    required List<LayerItem> layers,
    String? exportFilePath,
    bool overwriteExisting = false,
    File? overrideFile,
  }) async {
    final saved = await saveCustomPresetToLibrary(
      name: name,
      layers: layers,
      overwriteExisting: overwriteExisting,
      overrideFile: overrideFile,
    );
    if (exportFilePath != null && exportFilePath.isNotEmpty) {
      await File(exportFilePath).writeAsString(saved.preset.toPrettyJson(), flush: true);
    }
    return saved.list;
  }

  Future<({FilmPreset preset, List<FilmPreset> list, String? replacedId})>
      saveCustomPresetToLibrary({
    required String name,
    required List<LayerItem> layers,
    bool overwriteExisting = false,
    File? overrideFile,
  }) async {
    final now = DateTime.now().millisecondsSinceEpoch;
    final resolvedName = name.trim().isEmpty ? 'Preset $now' : name.trim();
    final preset = FilmPreset(
      id: 'pm_$now',
      name: resolvedName,
      createdAtMs: now,
      layers: layers,
    );
    final list = await loadPresets(overrideFile: overrideFile);
    final builtins = list.where(isBuiltin).toList();
    final normTarget = resolvedName.toLowerCase();
    String? replacedId;
    final custom = <FilmPreset>[];
    for (final p in list.where((e) => !isBuiltin(e))) {
      if (overwriteExisting && p.name.trim().toLowerCase() == normTarget) {
        replacedId ??= p.id;
        continue;
      }
      custom.add(p);
    }
    custom.insert(0, preset);
    final next = [...builtins, ...custom];
    await _saveAll(next, overrideFile: overrideFile);
    return (preset: preset, list: next, replacedId: replacedId);
  }

  Future<List<FilmPreset>> importPresetJson(
    String rawJson, {
    String? overrideName,
    bool overwriteExisting = false,
    File? overrideFile,
  }) async {
    final validated = PhotonBridge.instance.validatePresetJson(rawJson);
    final map = jsonDecode(validated) as Map<String, dynamic>;
    if (map.containsKey('error')) {
      throw FormatException(map['error'].toString());
    }
    var preset = FilmPreset.fromJson(map);
    final trimmed = overrideName?.trim();
    if (trimmed != null && trimmed.isNotEmpty) {
      preset = FilmPreset(
        format: preset.format,
        version: preset.version,
        id: 'pm_${DateTime.now().millisecondsSinceEpoch}',
        name: trimmed,
        createdAtMs: preset.createdAtMs,
        layers: preset.layers,
      );
    }
    final list = await loadPresets(overrideFile: overrideFile);
    final builtins = list.where(isBuiltin).toList();
    final normTarget = preset.name.trim().toLowerCase();
    final custom = list
        .where(
          (p) =>
              !isBuiltin(p) &&
              p.id != preset.id &&
              (!overwriteExisting || p.name.trim().toLowerCase() != normTarget),
        )
        .toList();
    custom.insert(0, preset);
    final next = [...builtins, ...custom];
    await _saveAll(next, overrideFile: overrideFile);
    return next;
  }

  Future<List<FilmPreset>> importPresetFromFile(
    String path, {
    String? overrideName,
    File? overrideFile,
  }) async {
    final raw = await File(path).readAsString();
    return importPresetJson(
      raw,
      overrideName: overrideName,
      overrideFile: overrideFile,
    );
  }

  Future<List<FilmPreset>> renamePreset(
    String id,
    String newName, {
    File? overrideFile,
  }) async {
    final trimmed = newName.trim();
    final list = await loadPresets(overrideFile: overrideFile);
    if (isBuiltinId(id) || trimmed.isEmpty) {
      return list;
    }
    final next = list
        .map(
          (p) => p.id == id
              ? FilmPreset(
                  format: p.format,
                  version: p.version,
                  id: p.id,
                  name: trimmed,
                  createdAtMs: p.createdAtMs,
                  layers: p.layers,
                )
              : p,
        )
        .toList();
    await _saveAll(next, overrideFile: overrideFile);
    return next;
  }

  Future<List<FilmPreset>> deletePreset(String id, {File? overrideFile}) async {
    final list = await loadPresets(overrideFile: overrideFile);
    if (isBuiltinId(id)) {
      return list;
    }
    list.removeWhere((p) => p.id == id);
    await _saveAll(list, overrideFile: overrideFile);
    return list;
  }
}

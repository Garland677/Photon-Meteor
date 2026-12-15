import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import 'photon_bridge.dart';
import 'png_lightplate_codec.dart';
import 'storage_service.dart';
import '../models/spectral_init.dart';

enum PresetCoverSource {
  reference,
  custom,
}

class PresetStore {
  PresetStore._();
  static final PresetStore instance = PresetStore._();

  /// Incremented whenever any cached lightplate cover PNG is written or regenerated.
  final ValueNotifier<int> coverRevision = ValueNotifier<int>(0);
  final Map<String, Future<File?>> _inflightCovers = {};
  Future<int>? _coverSyncInFlight;

  static const String builtinNaturalId = 'builtin_natural';
  static const String builtinHighContrastFilmId = 'builtin_high_contrast_cinematic';
  static const String builtinTomatoSoupId = 'builtin_tomato_soup';
  static const String builtinGlassRoomId = 'builtin_glass_room';
  static const String builtinIndikaId = 'builtin_indika';
  static const String builtinKodak400Id = 'builtin_kodak_400';
  static const int kBuiltinPresetVersion = 23;

  static const Set<String> _legacyBuiltinIds = {
    'builtin_neutral',
    'builtin_vivid_spectral',
    builtinNaturalId,
    builtinHighContrastFilmId,
    builtinTomatoSoupId,
    builtinGlassRoomId,
    builtinIndikaId,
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
    if (preset.id == builtinTomatoSoupId) {
      return l10n.presetTomatoSoupName;
    }
    if (preset.id == builtinGlassRoomId) {
      return l10n.presetGlassRoomName;
    }
    if (preset.id == builtinIndikaId) {
      return l10n.presetIndikaName;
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
        if (p.id == builtinTomatoSoupId && (norm == '番茄汤' || norm == 'tomato soup')) {
          return p;
        }
        if (p.id == builtinGlassRoomId && (norm == '玻璃房' || norm == 'glass room')) {
          return p;
        }
        if (p.id == builtinIndikaId && (norm == '印蒂卡' || norm == 'indika')) {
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

  /// Builds `<safeName>-YYMMDDHHmmss.<extension>` (default `.png`) for external lightplate exports.
  static String buildTimestampedFileName(
    String presetName, {
    DateTime? now,
    String extension = 'png',
  }) {
    final safe = presetName.trim().replaceAll(RegExp(r'[\\/:*?"<>|]'), '_');
    final base = safe.isEmpty ? 'Lightplate' : safe;
    final cleanExt = extension.startsWith('.') ? extension.substring(1) : extension;
    return '$base-${formatExportTimestamp(now ?? DateTime.now())}.$cleanExt';
  }

  /// Strips an optional trailing `.png` or `.pm` extension and `-YYMMDDHHmmss` timestamp suffix if valid.
  static String stripTimestampSuffix(String rawName) {
    var s = rawName.trim();
    final lower = s.toLowerCase();
    if (lower.endsWith('.png')) {
      s = s.substring(0, s.length - 4).trim();
    } else if (lower.endsWith('.pm')) {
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

  /// Builds the built-in Film & Natural presets stored as Style-type lightplates
  /// (`FilmPresetKind.style`) while preserving their exact visual rendering.
  List<FilmPreset> builtinPresets() {
    final now = DateTime.now().millisecondsSinceEpoch;
    final naturalCfg = SpectralInitConfig.defaults().copyWith(
      style: SpectralInitStyle.natural,
      scattering: 0.0,
    );
    final naturalLayers = synthesizeLayersFromConfig(naturalCfg, collapsed: true);
    final identityCurve = Curve1D.linearExposureIdentity();

    return [
      FilmPreset(
        id: builtinNaturalId,
        name: '自然',
        version: kBuiltinPresetVersion,
        createdAtMs: now,
        layers: naturalLayers,
        presetKind: FilmPresetKind.style,
        spectralInitConfig: naturalCfg,
        inputLumaCurve: identityCurve,
        dynamicRangeStops: 11.0,
      ),
      _parseBuiltinJsonPreset(
        _builtinFilmJson,
        id: builtinHighContrastFilmId,
        name: '胶片',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinTomatoSoupJson,
        id: builtinTomatoSoupId,
        name: '番茄汤',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinGlassRoomJson,
        id: builtinGlassRoomId,
        name: '玻璃房',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinIndikaJson,
        id: builtinIndikaId,
        name: '印蒂卡',
        now: now,
      ),
    ];
  }

  static FilmPreset _parseBuiltinJsonPreset(
    String rawJson, {
    required String id,
    required String name,
    required int now,
    bool resynthesizeLayers = false,
  }) {
    final parsed = FilmPreset.fromJson(jsonDecode(rawJson) as Map<String, dynamic>);
    final collapsedLayers =
        resynthesizeLayers && parsed.spectralInitConfig != null
            ? synthesizeLayersFromConfig(
                parsed.spectralInitConfig!,
                collapsed: true,
              )
            : parsed.layers.map((l) => l.copyWith(collapsed: true)).toList();
    return FilmPreset(
      id: id,
      name: name,
      version: kBuiltinPresetVersion,
      createdAtMs: now,
      layers: collapsedLayers,
      presetKind: parsed.presetKind,
      spectralInitConfig: parsed.spectralInitConfig,
      inputLumaCurve: parsed.inputLumaCurve,
      dynamicRangeStops: parsed.dynamicRangeStops,
    );
  }

  static const String _builtinFilmJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797178538686","name":"Lightplate 1","created_at_ms":1797178538686,"preset_kind":"style","spectral_init_config":{"style":"film","scattering":0.08292879639967983,"keypoints":[{"id":"kp_blue","wavelength_nm":442.0,"tolerance":0.72,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.854},{"x":0.25,"y":0.945},{"x":0.5,"y":1.055},{"x":0.78,"y":1.025},{"x":1.0,"y":0.925}]}},{"id":"kp_green","wavelength_nm":546.0,"tolerance":0.78,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.92},{"x":0.25,"y":0.985},{"x":0.52,"y":1.045},{"x":0.78,"y":1.055},{"x":1.0,"y":0.965}]}},{"id":"kp_red","wavelength_nm":620.0,"tolerance":0.72,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.918},{"x":0.25,"y":1.063},{"x":0.55,"y":1.005},{"x":0.82,"y":0.909},{"x":1.0,"y":0.87}]},"scatter_above":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.100539536290637,"y":-2.9046491753168158},{"x":1.3042589467500303,"y":1.7470969054461696},{"x":6.0,"y":6.0}]},"dynamic_range_stops":9.964356288711585,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.0,"tolerance_nm":90.9,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.854},{"x":0.25,"y":0.945},{"x":0.5,"y":1.055},{"x":0.78,"y":1.025},{"x":1.0,"y":0.925}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.497,"inhibition_tolerance":0.5,"inhibition_self":0.08,"v_dir_enabled":true,"v_dir_strength":0.26,"v_dir_tolerance":0.35,"inhibition_adjacent":0.26,"inhibition_cross":0.26,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.5,"y":-2.5},{"x":0.0,"y":0.0},{"x":2.5,"y":3.0},{"x":6.0,"y":5.85}]},"curve_b":{"points":[{"x":-6.0,"y":0.144},{"x":0.0,"y":0.15},{"x":6.0,"y":0.154}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.03,"gain":1.0}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":546.0,"tolerance_nm":97.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.92},{"x":0.25,"y":0.985},{"x":0.52,"y":1.045},{"x":0.78,"y":1.055},{"x":1.0,"y":0.965}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.526,"inhibition_tolerance":0.5,"inhibition_self":0.08,"v_dir_enabled":true,"v_dir_strength":0.26,"v_dir_tolerance":0.35,"inhibition_adjacent":0.26,"inhibition_cross":0.26,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.5,"y":-2.5},{"x":0.0,"y":0.0},{"x":2.5,"y":3.0},{"x":6.0,"y":5.85}]},"curve_b":{"points":[{"x":-6.0,"y":0.4841137980085349},{"x":0.0,"y":0.48947368421052634},{"x":6.0,"y":0.4930867709815078}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.03,"gain":1.0}},{"id":"spec_scatter_kp_red","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.08292879639967983,"reflection":0.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":620.0,"tolerance_nm":90.9,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.918},{"x":0.25,"y":1.063},{"x":0.55,"y":1.005},{"x":0.82,"y":0.909},{"x":1.0,"y":0.87}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.546,"inhibition_tolerance":0.5,"inhibition_self":0.08,"v_dir_enabled":true,"v_dir_strength":0.26,"v_dir_tolerance":0.35,"inhibition_adjacent":0.26,"inhibition_cross":0.26,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.5,"y":-2.5},{"x":0.0,"y":0.0},{"x":2.5,"y":3.0},{"x":6.0,"y":5.85}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.8119999999999999}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.03,"gain":1.0}}]}''';
  static const String _builtinTomatoSoupJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797147879244","name":"番茄汤1","created_at_ms":1797147879244,"preset_kind":"style","spectral_init_config":{"style":"natural","scattering":0.07572199607641616,"keypoints":[{"id":"kp_blue","wavelength_nm":459.0971492305755,"tolerance":0.5296892653137377,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.24952963387996063},{"x":0.42225022206572504,"y":1.1528006099186603},{"x":1.0,"y":1.6631205366208217}]}},{"id":"kp_green","wavelength_nm":529.9832080191516,"tolerance":1.0573929978127383,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.2103777583713553},{"x":0.7024451993006134,"y":1.7494860649485275},{"x":0.996414323874508,"y":1.0061513964436064}]}},{"id":"kp_red","wavelength_nm":626.8195765951889,"tolerance":0.5121595185917218,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.051454668395819025},{"x":0.2486010497026043,"y":0.9559559237232408},{"x":1.0,"y":1.2854247949833588}]}}],"style_cards":[{"id":"style_0_1797029809766733","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":606.1606930376922,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.25,"luma_range_left":2.083618818344919,"luma_range_right":2.083618818344919,"luma_asym":false,"luma_softness":1.0,"purify_strength":0.0007604827413559629,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.1581804102019886,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.38412698412698393,"y":1.2126984126984124},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797030118406440","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":480.1756494686316,"wavelength_tol_left":43.25514457206452,"wavelength_tol_right":43.25514457206452,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.25,"luma_range_left":1.806514117839109,"luma_range_right":1.806514117839109,"luma_asym":false,"luma_softness":1.0,"purify_strength":0.0,"vividness":0.3532901162313387,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":-0.03954510255049681,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.276190476190476}]},"texture_control_enabled":true},{"id":"style_2_1797030249940634","order_index":2,"collapsed":true,"enabled":true,"wavelength_nm":610.1067395126838,"wavelength_tol_left":19.03783265478239,"wavelength_tol_right":19.03783265478239,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.22,"luma_range_left":4.143684579061353,"luma_range_right":4.143684579061353,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.1212397815849243,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.030202978459132,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_3_1797030467734998","order_index":3,"collapsed":true,"enabled":true,"wavelength_nm":535.4576818401238,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.25,"luma_range_left":2.380541700669226,"luma_range_right":2.380541700669226,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":-0.03117979239558444,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.559653,"y":-4.9710813},{"x":-0.1252674,"y":0.21255407},{"x":2.0949416,"y":3.5780253},{"x":6.0,"y":6.0}]},"dynamic_range_stops":9.3362465,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":459.1,"tolerance_nm":71.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.24952963387996063},{"x":0.42225022206572504,"y":1.1528006099186605},{"x":1.0,"y":1.6631205366208217}]}}],"stray_light_tolerance":0.039,"stray_light_permeability":1.0,"absorption":0.548,"inhibition_tolerance":0.587,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.352,"inhibition_cross":0.47,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.276190476190476}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.8750529206650646},{"x":-1.6875,"y":-1.6890618567292832},{"x":-1.5,"y":-1.5051220760353343},{"x":-1.3125,"y":-1.323162562082501},{"x":-1.125,"y":-1.143072797540945},{"x":-0.9375,"y":-0.964704968765913},{"x":-0.75,"y":-0.7878769142699804},{"x":-0.5625,"y":-0.6123757583394924},{"x":-0.375,"y":-0.43796215731462984},{"x":-0.1875,"y":-0.26437507383159237},{"x":0.0,"y":-0.09133698379400566},{"x":0.1875,"y":0.0814405877910814},{"x":0.375,"y":0.2542513125371871},{"x":0.5625,"y":0.42738820074421924},{"x":0.75,"y":0.60113775665567},{"x":0.9375,"y":0.7757742634935918},{"x":1.125,"y":0.9515543122690546},{"x":1.3125,"y":1.1287116835031428},{"x":1.5,"y":1.3074526839539606},{"x":1.6875,"y":1.4879520313690104},{"x":1.875,"y":1.6703493693507172},{"x":2.0625,"y":1.8547464818538684},{"x":2.25,"y":2.0412052628780195},{"x":2.4375,"y":2.2297464818538684},{"x":2.625,"y":2.420349369350717},{"x":2.8125,"y":2.6129520313690104},{"x":3.0,"y":2.8074526839539606},{"x":3.1875,"y":3.003711683503143},{"x":3.375,"y":3.201554312269055},{"x":3.5625,"y":3.400774263493592},{"x":3.75,"y":3.60113775665567},{"x":3.9375,"y":3.802388200744219},{"x":4.125,"y":4.004251312537187},{"x":4.3125,"y":4.206440587791081},{"x":4.5,"y":4.4086630162059945},{"x":4.6875,"y":4.610624926168407},{"x":4.875,"y":4.8120378426853705},{"x":5.0625,"y":5.012624241660507},{"x":5.25,"y":5.21212308573002},{"x":5.4375,"y":5.410295031234087},{"x":5.625,"y":5.606927202459055},{"x":5.8125,"y":5.801837437917499},{"x":6.0,"y":5.9948779239646655}]},"curve_b":{"points":[{"x":-6.0,"y":0.20576086956521755},{"x":-5.8125,"y":0.20576086956521755},{"x":-5.625,"y":0.20576086956521755},{"x":-5.4375,"y":0.20576086956521755},{"x":-5.25,"y":0.20576086956521755},{"x":-5.0625,"y":0.20577637530234938},{"x":-4.875,"y":0.20590120957287583},{"x":-4.6875,"y":0.20615017073586972},{"x":-4.5,"y":0.2065211928843116},{"x":-4.3125,"y":0.20701119723574513},{"x":-4.125,"y":0.20761611768035104},{"x":-3.9375,"y":0.2083309345219737},{"x":-3.75,"y":0.20914971613210787},{"x":-3.5625,"y":0.2100656681712043},{"x":-3.375,"y":0.21107118996884244},{"x":-3.1875,"y":0.21215793759492807},{"x":-3.0,"y":0.2133168930985383},{"x":-2.8125,"y":0.2145384393398686},{"x":-2.625,"y":0.2158124397943113},{"x":-2.4375,"y":0.2171283226664491},{"x":-2.25,"y":0.2184751686159716},{"x":-2.0625,"y":0.2198418013675587},{"x":-1.875,"y":0.22115555294230171},{"x":-1.6875,"y":0.22215423950446822},{"x":-1.5,"y":0.22280841765728354},{"x":-1.3125,"y":0.22311173985759614},{"x":-1.125,"y":0.22283501963735008},{"x":-0.9375,"y":0.2219137972580496},{"x":-0.75,"y":0.22039304547534488},{"x":-0.5625,"y":0.21833228013623862},{"x":-0.375,"y":0.2158038646953635},{"x":-0.1875,"y":0.2128909902864835},{"x":0.0,"y":0.2096853845965576},{"x":0.1875,"y":0.20628480977697894},{"x":0.375,"y":0.2027904150517199},{"x":0.5625,"y":0.19930401340364856},{"x":0.75,"y":0.19592535364086183},{"x":0.9375,"y":0.1927494592137975},{"x":1.125,"y":0.18986410336839254},{"x":1.3125,"y":0.18734751675614048},{"x":1.5,"y":0.18533159789078502},{"x":1.6875,"y":0.18392892831796903},{"x":1.875,"y":0.1830689971205266},{"x":2.0625,"y":0.1825482081748413},{"x":2.25,"y":0.18237306349553717},{"x":2.4375,"y":0.1825482081748413},{"x":2.625,"y":0.1830689971205266},{"x":2.8125,"y":0.18392892831796903},{"x":3.0,"y":0.18533159789078502},{"x":3.1875,"y":0.18734194718804686},{"x":3.375,"y":0.18981852598883808},{"x":3.5625,"y":0.19266422209872336},{"x":3.75,"y":0.19580116409719195},{"x":3.9375,"y":0.1991419019698295},{"x":4.125,"y":0.20259172694619831},{"x":4.3125,"y":0.20605119373543346},{"x":4.5,"y":0.20941877919050822},{"x":4.6875,"y":0.2125936078368127},{"x":4.875,"y":0.21547817291423588},{"x":5.0625,"y":0.21798098164975377},{"x":5.25,"y":0.22001905539684996},{"x":5.4375,"y":0.2215202189982104},{"x":5.625,"y":0.2224251191517077},{"x":5.8125,"y":0.2226889185453107},{"x":6.0,"y":0.22237618413595106}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.276}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":530.0,"tolerance_nm":126.0,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.2103777583713553},{"x":0.7024451993006134,"y":1.7494860649485275},{"x":0.996414323874508,"y":1.0061513964436064}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.521,"inhibition_tolerance":0.587,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.476,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0223},{"x":0.08333333333333333,"y":1.0194},{"x":0.16666666666666666,"y":1.0131},{"x":0.25,"y":1.0068},{"x":0.3333333333333333,"y":1.004},{"x":0.4166666666666667,"y":0.9994},{"x":0.5,"y":1.0},{"x":0.5833333333333334,"y":1.0234},{"x":0.6666666666666666,"y":1.0569},{"x":0.75,"y":1.0982},{"x":0.8333333333333334,"y":1.1452},{"x":0.9166666666666666,"y":1.1957},{"x":1.0,"y":1.2473}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.875012391218927},{"x":-1.6875,"y":-1.6878657041845824},{"x":-1.5,"y":-1.501199319121115},{"x":-1.3125,"y":-1.3149966077226114},{"x":-1.125,"y":-1.129231692679564},{"x":-0.9375,"y":-0.9438699638594228},{"x":-0.75,"y":-0.7588687686827467},{"x":-0.5625,"y":-0.5741782629238651},{"x":-0.375,"y":-0.38974240496493445},{"x":-0.1875,"y":-0.20550007367077988},{"x":0.0,"y":-0.02138628758601969},{"x":0.1875,"y":0.1626664988651289},{"x":0.375,"y":0.34672704803195387},{"x":0.5625,"y":0.5308639674190957},{"x":0.75,"y":0.715144341157116},{"x":0.9375,"y":0.8996323918601539},{"x":1.125,"y":1.0843881995628981},{"x":1.3125,"y":1.2694665032905308},{"x":1.5,"y":1.4549156091669948},{"x":1.6875,"y":1.640776426841802},{"x":1.875,"y":1.8270816534559893},{"x":2.0625,"y":2.0138551214248426},{"x":2.25,"y":2.201111323047312},{"x":2.4375,"y":2.3888551214248426},{"x":2.625,"y":2.577081653455989},{"x":2.8125,"y":2.7657764268418017},{"x":3.0,"y":2.954915609166995},{"x":3.1875,"y":3.1444665032905306},{"x":3.375,"y":3.3343881995628983},{"x":3.5625,"y":3.5246323918601536},{"x":3.75,"y":3.715144341157116},{"x":3.9375,"y":3.9058639674190956},{"x":4.125,"y":4.096727048031954},{"x":4.3125,"y":4.2876664988651285},{"x":4.5,"y":4.47861371241398},{"x":4.6875,"y":4.6694999263292205},{"x":4.875,"y":4.8602575950350655},{"x":5.0625,"y":5.050821737076135},{"x":5.25,"y":5.241131231317254},{"x":5.4375,"y":5.431130036140577},{"x":5.625,"y":5.620768307320436},{"x":5.8125,"y":5.810003392277388},{"x":6.0,"y":5.998800680878885}]},"curve_b":{"points":[{"x":-6.0,"y":0.4312499999999999},{"x":-5.8125,"y":0.4312499999999999},{"x":-5.625,"y":0.4312499999999999},{"x":-5.4375,"y":0.4312499999999999},{"x":-5.25,"y":0.4312499999999999},{"x":-5.0625,"y":0.4312654876429147},{"x":-4.875,"y":0.43139017623972364},{"x":-4.6875,"y":0.43163884688074816},{"x":-4.5,"y":0.43200943606975195},{"x":-4.3125,"y":0.43249886861702347},{"x":-4.125,"y":0.433103083157637},{"x":-3.9375,"y":0.43381706585310553},{"x":-3.75,"y":0.4346348919967604},{"x":-3.5625,"y":0.4355497751776176},{"x":-3.375,"y":0.43655412359475987},{"x":-3.1875,"y":0.4376396030549323},{"x":-3.0,"y":0.43879720613059225},{"x":-2.8125,"y":0.44001732690453044},{"x":-2.625,"y":0.4412898406808239},{"x":-2.4375,"y":0.44260418800067325},{"x":-2.25,"y":0.4439494622659499},{"x":-2.0625,"y":0.4453145002433412},{"x":-1.875,"y":0.44661775466548503},{"x":-1.6875,"y":0.44756069275153587},{"x":-1.5,"y":0.4481112660532869},{"x":-1.3125,"y":0.44826311331824753},{"x":-1.125,"y":0.4477412826882001},{"x":-0.9375,"y":0.44646852006259374},{"x":-0.75,"y":0.444498775559413},{"x":-0.5625,"y":0.4419030840607425},{"x":-0.375,"y":0.43876757356616425},{"x":-0.1875,"y":0.43519109041420845},{"x":0.0,"y":0.43128250377742994},{"x":0.1875,"y":0.42715776012189277},{"x":0.375,"y":0.42293676477430386},{"x":0.5625,"y":0.41874017219128423},{"x":0.75,"y":0.41468616885865295},{"x":0.9375,"y":0.4108873329023348},{"x":1.125,"y":0.4074476524612738},{"x":1.3125,"y":0.4044598108029811},{"x":1.5,"y":0.40206794349059294},{"x":1.6875,"y":0.4003944147467362},{"x":1.875,"y":0.39936027897123516},{"x":2.0625,"y":0.3987337316787518},{"x":2.25,"y":0.39852301978572857},{"x":2.4375,"y":0.3987337316787518},{"x":2.625,"y":0.39936027897123516},{"x":2.8125,"y":0.4003944147467362},{"x":3.0,"y":0.40206794349059294},{"x":3.1875,"y":0.4044542477342221},{"x":3.375,"y":0.40740212826764566},{"x":3.5625,"y":0.41080219525359607},{"x":3.75,"y":0.4145621242363451},{"x":3.9375,"y":0.41857824993128},{"x":4.125,"y":0.4227383085252656},{"x":4.3125,"y":0.42692441669552816},{"x":4.5,"y":0.4310162094830685},{"x":4.6875,"y":0.4348940549910938},{"x":4.875,"y":0.438442261846796},{"x":5.0625,"y":0.44155219551742664},{"x":5.25,"y":0.4441252219037435},{"x":5.4375,"y":0.44607540108375154},{"x":5.625,"y":0.4473318605305625},{"x":5.8125,"y":0.4478407854117563},{"x":6.0,"y":0.44767953692120277}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.276}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":626.8,"tolerance_nm":69.3,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.051454668395819025},{"x":0.2486010497026043,"y":0.9559559237232407},{"x":1.0,"y":1.2854247949833588}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.511,"inhibition_tolerance":0.587,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.354,"inhibition_cross":0.339,"texture_activation_curve":{"points":[{"x":0.38412698412698393,"y":1.2126984126984124},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.8749436795382617},{"x":-1.6875,"y":-1.6858378044842235},{"x":-1.5,"y":-1.4945488650413494},{"x":-1.3125,"y":-1.3011524400427201},{"x":-1.125,"y":-1.1057661468130415},{"x":-0.9375,"y":-0.9085472950292343},{"x":-0.75,"y":-0.7096897488286852},{"x":-0.5625,"y":-0.5094200597573976},{"x":-0.375,"y":-0.30799294769500035},{"x":-0.1875,"y":-0.10568621989962698},{"x":0.0,"y":0.09720477047637234},{"x":0.1875,"y":0.30037301586264437},{"x":0.375,"y":0.5035059782203609},{"x":0.5625,"y":0.7062918233092541},{"x":0.75,"y":0.9084256409158229},{"x":0.9375,"y":1.1096155269664094},{"x":1.125,"y":1.3095884062038579},{"x":1.3125,"y":1.5080954792815082},{"x":1.5,"y":1.7049171856201049},{"x":1.6875,"y":1.8998675830323912},{"x":1.875,"y":2.092798056754026},{"x":2.0625,"y":2.2836002838959404},{"x":2.25,"y":2.472208394185539},{"x":2.4375,"y":2.6586002838959404},{"x":2.625,"y":2.842798056754026},{"x":2.8125,"y":3.0248675830323912},{"x":3.0,"y":3.204917185620105},{"x":3.1875,"y":3.3830954792815082},{"x":3.375,"y":3.559588406203858},{"x":3.5625,"y":3.7346155269664094},{"x":3.75,"y":3.908425640915823},{"x":3.9375,"y":4.081291823309254},{"x":4.125,"y":4.253505978220361},{"x":4.3125,"y":4.425373015862644},{"x":4.5,"y":4.597204770476372},{"x":4.6875,"y":4.769313780100373},{"x":4.875,"y":4.942007052305},{"x":5.0625,"y":5.115579940242602},{"x":5.25,"y":5.290310251171315},{"x":5.4375,"y":5.466452704970766},{"x":5.625,"y":5.644233853186958},{"x":5.8125,"y":5.823847559957279},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.8199999999999998},{"x":-5.8125,"y":0.8199999999999998},{"x":-5.625,"y":0.8199999999999998},{"x":-5.4375,"y":0.8199999999999998},{"x":-5.25,"y":0.8199999999999998},{"x":-5.0625,"y":0.8200139398280146},{"x":-4.875,"y":0.8201261672085438},{"x":-4.6875,"y":0.8203499860289569},{"x":-4.5,"y":0.8206835390161489},{"x":-4.3125,"y":0.8211240583108701},{"x":-4.125,"y":0.8216678884357265},{"x":-3.9375,"y":0.8223105166287319},{"x":-3.75,"y":0.8230466102907004},{"x":-3.5625,"y":0.8238700612357395},{"x":-3.375,"y":0.8247740363776472},{"x":-3.1875,"y":0.825751034431609},{"x":-3.0,"y":0.8267929481606813},{"x":-2.8125,"y":0.8278911316505342},{"x":-2.625,"y":0.8290364720541936},{"x":-2.4375,"y":0.8302194652114465},{"x":-2.25,"y":0.8314302945154033},{"x":-2.0625,"y":0.8326589123717774},{"x":-1.875,"y":0.8338247663793739},{"x":-1.6875,"y":0.8346299019121739},{"x":-1.5,"y":0.8350433667054813},{"x":-1.3125,"y":0.8350562169734732},{"x":-1.125,"y":0.8343230387682496},{"x":-0.9375,"y":0.8327423181253106},{"x":-0.75,"y":0.830373897403498},{"x":-0.5625,"y":0.8272972141271908},{"x":-0.375,"y":0.8236091045974527},{"x":-0.1875,"y":0.8194211622140899},{"x":0.0,"y":0.8148567198482661},{"x":0.1875,"y":0.8100475353645105},{"x":0.375,"y":0.8051302670956155},{"x":0.5625,"y":0.8002428315222501},{"x":0.75,"y":0.7955207384579666},{"x":0.9375,"y":0.7910934996087258},{"x":1.125,"y":0.7870812044477531},{"x":1.3125,"y":0.7835913800573118},{"x":1.5,"y":0.7807748420351184},{"x":1.6875,"y":0.778759233247869},{"x":1.875,"y":0.7774744396525086},{"x":2.0625,"y":0.7766947982100776},{"x":2.25,"y":0.776432599767622},{"x":2.4375,"y":0.7766947982100776},{"x":2.625,"y":0.7774744396525086},{"x":2.8125,"y":0.778759233247869},{"x":3.0,"y":0.7807748420351184},{"x":3.1875,"y":0.7835863729544132},{"x":3.375,"y":0.787040229882858},{"x":3.5625,"y":0.7910168705059297},{"x":3.75,"y":0.7954090906939637},{"x":3.9375,"y":0.8000970915624244},{"x":4.125,"y":0.8049516443061284},{"x":4.3125,"y":0.8098375119768484},{"x":4.5,"y":0.8146170386595211},{"x":4.6875,"y":0.8191538121250383},{"x":4.875,"y":0.8233163041084384},{"x":5.0625,"y":0.8269813929287664},{"x":5.25,"y":0.8300376762145854},{"x":5.4375,"y":0.8323884869461899},{"x":5.625,"y":0.8339545337288294},{"x":5.8125,"y":0.8346760959689632},{"x":6.0,"y":0.8346547840216434}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.276}}]}''';
  static const String _builtinGlassRoomJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797328055992","name":"Lightplate 1","created_at_ms":1797328055992,"preset_kind":"style","spectral_init_config":{"style":"natural","scattering":0.0,"keypoints":[{"id":"kp_green","wavelength_nm":536.0,"tolerance":0.9520091087054844,"kind":"sense"},{"id":"kp_red","wavelength_nm":620.0,"tolerance":0.6652075127590226,"kind":"sense"},{"id":"kp_blue","wavelength_nm":442.0,"tolerance":1.0,"kind":"sense"}],"style_cards":[{"id":"style_0_1797036360144471","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":471.424545716383,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.22,"luma_range_left":2.4960922687241602,"luma_range_right":2.4960922687241602,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.06758055901990172,"vividness":0.14094112262807615,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":-0.02465777153428872,"texture_control_curve":{"points":[{"x":0.2587301587301589,"y":1.0952380952380953},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797036417032751","order_index":1,"collapsed":false,"enabled":true,"wavelength_nm":636.1455967956197,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.61,"luma_range_left":1.548546033521906,"luma_range_right":1.548546033521906,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.07376682591150388,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0608386193084578,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.6125049182758695,"y":-4.444594302575144},{"x":-0.08490959695866263,"y":0.585706394087766},{"x":3.820950733519929,"y":5.224947167595275},{"x":6.0,"y":6.0}]},"dynamic_range_stops":11.0,"layers":[{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":536.0,"tolerance_nm":115.0,"softness":0.36}],"stray_light_tolerance":0.114,"stray_light_permeability":1.0,"absorption":0.478,"inhibition_tolerance":0.528,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.226,"inhibition_cross":0.166,"texture_activation_curve":{"points":[{"x":0.2587301587301589,"y":1.0232625839471732},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.875},{"x":-1.6875,"y":-1.6875},{"x":-1.5,"y":-1.5},{"x":-1.3125,"y":-1.3125},{"x":-1.125,"y":-1.125},{"x":-0.9375,"y":-0.9375},{"x":-0.75,"y":-0.75},{"x":-0.5625,"y":-0.5625},{"x":-0.375,"y":-0.375},{"x":-0.1875,"y":-0.1875},{"x":0.0,"y":-0.00038908387749590664},{"x":0.1875,"y":0.18550183483788263},{"x":0.375,"y":0.37023722686664823},{"x":0.5625,"y":0.5539806553759679},{"x":0.75,"y":0.7369543713095913},{"x":0.9375,"y":0.9194261643017442},{"x":1.125,"y":1.10169351937451},{"x":1.3125,"y":1.2840660167598292},{"x":1.5,"y":1.4668470161296845},{"x":1.6875,"y":1.6503157088547729},{"x":1.875,"y":1.8347106001382079},{"x":2.0625,"y":2.020215398274751},{"x":2.25,"y":2.2069481458727287},{"x":2.4375,"y":2.394441350889504},{"x":2.625,"y":2.581941350889504},{"x":2.8125,"y":2.769441350889504},{"x":3.0,"y":2.956985619686547},{"x":3.1875,"y":3.1454543371167083},{"x":3.375,"y":3.335136867612057},{"x":3.5625,"y":3.5259040855953057},{"x":3.75,"y":3.71756269186211},{"x":3.9375,"y":3.9098666497884427},{"x":4.125,"y":4.102531741654634},{"x":4.3125,"y":4.295252383886761},{"x":4.5,"y":4.487719706371225},{"x":4.6875,"y":4.679639826211661},{"x":4.875,"y":4.8707512347935085},{"x":5.0625,"y":5.060840269481153},{"x":5.25,"y":5.249753754591882},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.44999999999999996},{"x":-5.8125,"y":0.44999999999999996},{"x":-5.625,"y":0.44999999999999996},{"x":-5.4375,"y":0.44999999999999996},{"x":-5.25,"y":0.44999999999999996},{"x":-5.0625,"y":0.44999999999999996},{"x":-4.875,"y":0.44999999999999996},{"x":-4.6875,"y":0.44999999999999996},{"x":-4.5,"y":0.44999999999999996},{"x":-4.3125,"y":0.44999999999999996},{"x":-4.125,"y":0.44999999999999996},{"x":-3.9375,"y":0.44999999999999996},{"x":-3.75,"y":0.44999999999999996},{"x":-3.5625,"y":0.44999999999999996},{"x":-3.375,"y":0.44999999999999996},{"x":-3.1875,"y":0.44999999999999996},{"x":-3.0,"y":0.44999999999999996},{"x":-2.8125,"y":0.44999999999999996},{"x":-2.625,"y":0.44999999999999996},{"x":-2.4375,"y":0.44999999999999996},{"x":-2.25,"y":0.44999999999999996},{"x":-2.0625,"y":0.449918756437228},{"x":-1.875,"y":0.4496201429864397},{"x":-1.6875,"y":0.449108686625487},{"x":-1.5,"y":0.4483960692157767},{"x":-1.3125,"y":0.4474985672149936},{"x":-1.125,"y":0.4464366799165007},{"x":-0.9375,"y":0.4452346612375395},{"x":-0.75,"y":0.4439199657503634},{"x":-0.5625,"y":0.44252262160917333},{"x":-0.375,"y":0.4410745446954436},{"x":-0.1875,"y":0.43960880964682536},{"x":0.0,"y":0.43815889441961153},{"x":0.1875,"y":0.43675791563924515},{"x":0.375,"y":0.4354378722037673},{"x":0.5625,"y":0.43422891441658984},{"x":0.75,"y":0.433158655341886},{"x":0.9375,"y":0.43225154011150857},{"x":1.125,"y":0.43152828758870876},{"x":1.3125,"y":0.4310054171412736},{"x":1.5,"y":0.43069487133276696},{"x":1.6875,"y":0.4306028691274433},{"x":1.875,"y":0.4306028691274433},{"x":2.0625,"y":0.4306028691274433},{"x":2.25,"y":0.4306028691274433},{"x":2.4375,"y":0.4306028691274433},{"x":2.625,"y":0.4306028691274433},{"x":2.8125,"y":0.4306088029567312},{"x":3.0,"y":0.430770613184563},{"x":3.1875,"y":0.4311501110646505},{"x":3.375,"y":0.43173862871840685},{"x":3.5625,"y":0.43252272417464566},{"x":3.75,"y":0.4334844883894111},{"x":3.9375,"y":0.43460195429547976},{"x":4.125,"y":0.43584959853868344},{"x":4.3125,"y":0.43719892444120756},{"x":4.5,"y":0.4386191128767498},{"x":4.6875,"y":0.4400777261913036},{"x":4.875,"y":0.44154144909174153},{"x":5.0625,"y":0.4429768495800148},{"x":5.25,"y":0.44435114255294006},{"x":5.4375,"y":0.4456329386266553},{"x":5.625,"y":0.4467929610823076},{"x":5.8125,"y":0.4478047145576518},{"x":6.0,"y":0.44864509021138765}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.049}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":620.0,"tolerance_nm":85.2,"softness":0.36}],"stray_light_tolerance":0.077,"stray_light_permeability":1.0,"absorption":0.589,"inhibition_tolerance":0.528,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.201,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.875},{"x":-1.6875,"y":-1.6875},{"x":-1.5,"y":-1.5},{"x":-1.3125,"y":-1.3125},{"x":-1.125,"y":-1.125},{"x":-0.9375,"y":-0.9375},{"x":-0.75,"y":-0.75},{"x":-0.5625,"y":-0.5625},{"x":-0.375,"y":-0.375},{"x":-0.1875,"y":-0.1875},{"x":0.0,"y":0.0010820533825778658},{"x":0.1875,"y":0.19305695441952897},{"x":0.375,"y":0.3882454081946598},{"x":0.5625,"y":0.5861925408657611},{"x":0.75,"y":0.7862802662067644},{"x":0.9375,"y":0.9877638535919804},{"x":1.125,"y":1.1898159886734505},{"x":1.3125,"y":1.3915757199789467},{"x":1.5,"y":1.5921993955912548},{"x":1.6875,"y":1.7909105763297182},{"x":1.875,"y":1.9870459724084633},{"x":2.0625,"y":2.180094685809732},{"x":2.25,"y":2.3697284366663407},{"x":2.4375,"y":2.557247333708875},{"x":2.625,"y":2.744747333708875},{"x":2.8125,"y":2.932247333708875},{"x":3.0,"y":3.1196242209191825},{"x":3.1875,"y":3.3044301900618405},{"x":3.375,"y":3.485860510381792},{"x":3.5625,"y":3.664274283799631},{"x":3.75,"y":3.8402090809267566},{"x":3.9375,"y":4.014349136645835},{"x":4.125,"y":4.187484868557661},{"x":4.3125,"y":4.360466113314298},{"x":4.5,"y":4.534151847528572},{"x":4.6875,"y":4.709359367933877},{"x":4.875,"y":4.886815937460712},{"x":5.0625,"y":5.067115758004791},{"x":5.25,"y":5.250684815517191},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.8199999999999998},{"x":-5.8125,"y":0.8199999999999998},{"x":-5.625,"y":0.8199999999999998},{"x":-5.4375,"y":0.8199999999999998},{"x":-5.25,"y":0.8199999999999998},{"x":-5.0625,"y":0.8199999999999998},{"x":-4.875,"y":0.8199999999999998},{"x":-4.6875,"y":0.8199999999999998},{"x":-4.5,"y":0.8199999999999998},{"x":-4.3125,"y":0.8199999999999998},{"x":-4.125,"y":0.8199999999999998},{"x":-3.9375,"y":0.8199999999999998},{"x":-3.75,"y":0.8199999999999998},{"x":-3.5625,"y":0.8199999999999998},{"x":-3.375,"y":0.8199999999999998},{"x":-3.1875,"y":0.8199999999999998},{"x":-3.0,"y":0.8199999999999998},{"x":-2.8125,"y":0.8199999999999998},{"x":-2.625,"y":0.8199999999999998},{"x":-2.4375,"y":0.8199999999999998},{"x":-2.25,"y":0.8199999999999998},{"x":-2.0625,"y":0.8198967226017793},{"x":-1.875,"y":0.8195171230468254},{"x":-1.6875,"y":0.8188669560617701},{"x":-1.5,"y":0.8179610717124075},{"x":-1.3125,"y":0.8168201607481889},{"x":-1.125,"y":0.8154702820174926},{"x":-0.9375,"y":0.8139422672734302},{"x":-0.75,"y":0.8122710169646634},{"x":-0.5625,"y":0.8104947030956371},{"x":-0.375,"y":0.8086538973632109},{"x":-0.1875,"y":0.8067906444833861},{"x":0.0,"y":0.8049475018737073},{"x":0.1875,"y":0.8031665676253574},{"x":0.375,"y":0.8014885189664498},{"x":0.5625,"y":0.7999516831783797},{"x":0.75,"y":0.7985911621858715},{"x":0.9375,"y":0.7974380308154188},{"x":1.125,"y":0.7965186270342117},{"x":1.3125,"y":0.7958539503807625},{"x":1.5,"y":0.7954591823273118},{"x":1.6875,"y":0.795342228465711},{"x":1.875,"y":0.795342228465711},{"x":2.0625,"y":0.795342228465711},{"x":2.25,"y":0.795342228465711},{"x":2.4375,"y":0.795342228465711},{"x":2.625,"y":0.795342228465711},{"x":2.8125,"y":0.7953497715919529},{"x":3.0,"y":0.7955554659111801},{"x":3.1875,"y":0.7960378863313147},{"x":3.375,"y":0.7967860141830863},{"x":3.5625,"y":0.7977827619365576},{"x":3.75,"y":0.799005363486929},{"x":3.9375,"y":0.8004258941411906},{"x":4.125,"y":0.8020119084289283},{"x":4.3125,"y":0.8037271811694349},{"x":4.5,"y":0.8055325348688722},{"x":4.6875,"y":0.8073867345494048},{"x":4.875,"y":0.8092474295720675},{"x":5.0625,"y":0.8110721209417651},{"x":5.25,"y":0.8128191320007827},{"x":5.4375,"y":0.8144485603397922},{"x":5.625,"y":0.815923189184339},{"x":5.8125,"y":0.8172093374403859},{"x":6.0,"y":0.8182776289835498}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.049}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.0,"tolerance_nm":120.0,"softness":0.36}],"stray_light_tolerance":0.113,"stray_light_permeability":1.0,"absorption":0.59,"inhibition_tolerance":0.528,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.217,"inhibition_cross":0.197,"texture_activation_curve":{"points":[{"x":0.2587301587301589,"y":1.0952380952380953},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.875},{"x":-1.6875,"y":-1.6875},{"x":-1.5,"y":-1.5},{"x":-1.3125,"y":-1.3125},{"x":-1.125,"y":-1.125},{"x":-0.9375,"y":-0.9375},{"x":-0.75,"y":-0.75},{"x":-0.5625,"y":-0.5625},{"x":-0.375,"y":-0.375},{"x":-0.1875,"y":-0.1875},{"x":0.0,"y":-0.0004084192663899149},{"x":0.1875,"y":0.18540253671036153},{"x":0.375,"y":0.37000054250095316},{"x":0.5625,"y":0.553557289487646},{"x":0.75,"y":0.7363060732980692},{"x":0.9375,"y":0.9185279912798208},{"x":1.125,"y":1.1005353118703987},{"x":1.3125,"y":1.2826529997844338},{"x":1.5,"y":1.4651994900480207},{"x":1.6875,"y":1.648467848350585},{"x":1.875,"y":1.8327084323289233},{"x":2.0625,"y":2.018114079598049},{"x":2.25,"y":2.2048086988529336},{"x":2.4375,"y":2.392301566195365},{"x":2.625,"y":2.579801566195365},{"x":2.8125,"y":2.767301566195365},{"x":3.0,"y":2.9548480349149853},{"x":3.1875,"y":3.1433648924232225},{"x":3.375,"y":3.333155883017643},{"x":3.5625,"y":3.5240854642700006},{"x":3.75,"y":3.715950731038759},{"x":3.9375,"y":3.908493419994848},{"x":4.125,"y":4.101415189317192},{"x":4.3125,"y":4.29439526956172},{"x":4.5,"y":4.487109441421227},{"x":4.6875,"y":4.679249217590327},{"x":4.875,"y":4.870540093874189},{"x":5.0625,"y":5.060757789746326},{"x":5.25,"y":5.249741517511384},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.1499999999999999},{"x":-5.8125,"y":0.1499999999999999},{"x":-5.625,"y":0.1499999999999999},{"x":-5.4375,"y":0.1499999999999999},{"x":-5.25,"y":0.1499999999999999},{"x":-5.0625,"y":0.1499999999999999},{"x":-4.875,"y":0.1499999999999999},{"x":-4.6875,"y":0.1499999999999999},{"x":-4.5,"y":0.1499999999999999},{"x":-4.3125,"y":0.1499999999999999},{"x":-4.125,"y":0.1499999999999999},{"x":-3.9375,"y":0.1499999999999999},{"x":-3.75,"y":0.1499999999999999},{"x":-3.5625,"y":0.1499999999999999},{"x":-3.375,"y":0.1499999999999999},{"x":-3.1875,"y":0.1499999999999999},{"x":-3.0,"y":0.1499999999999999},{"x":-2.8125,"y":0.1499999999999999},{"x":-2.625,"y":0.1499999999999999},{"x":-2.4375,"y":0.1499999999999999},{"x":-2.25,"y":0.1499999999999999},{"x":-2.0625,"y":0.1499069160218971},{"x":-1.875,"y":0.14956478272584306},{"x":-1.6875,"y":0.1489787868502428},{"x":-1.5,"y":0.1481623127678926},{"x":-1.3125,"y":0.1471340090631108},{"x":-1.125,"y":0.14591736259084898},{"x":-0.9375,"y":0.14454016202782638},{"x":-0.75,"y":0.1430338631683883},{"x":-0.5625,"y":0.14143287046198005},{"x":-0.375,"y":0.1397737512021926},{"x":-0.1875,"y":0.13809440031561282},{"x":0.0,"y":0.13643317482702066},{"x":0.1875,"y":0.13482801777008468},{"x":0.375,"y":0.13331559155377537},{"x":0.5625,"y":0.13193044057874204},{"x":0.75,"y":0.1307042022298206},{"x":0.9375,"y":0.1296648842659085},{"x":1.125,"y":0.12883622511190218},{"x":1.3125,"y":0.1282371516638774},{"x":1.5,"y":0.1278813469914497},{"x":1.6875,"y":0.12777593640907803},{"x":1.875,"y":0.12777593640907803},{"x":2.0625,"y":0.12777593640907803},{"x":2.25,"y":0.12777593640907803},{"x":2.4375,"y":0.12777593640907803},{"x":2.625,"y":0.12777593640907803},{"x":2.8125,"y":0.12778273503307536},{"x":3.0,"y":0.12796812744067543},{"x":3.1875,"y":0.12840293324134255},{"x":3.375,"y":0.12907722130215893},{"x":3.5625,"y":0.12997559062261654},{"x":3.75,"y":0.13107752209943424},{"x":3.9375,"y":0.13235784719082644},{"x":4.125,"y":0.133787322775746},{"x":4.3125,"y":0.1353332990780971},{"x":4.5,"y":0.13696046540026874},{"x":4.6875,"y":0.13863165663314714},{"x":4.875,"y":0.14030870212160362},{"x":5.0625,"y":0.14195329749704433},{"x":5.25,"y":0.14352787956402713},{"x":5.4375,"y":0.1449964842581959},{"x":5.625,"y":0.1463255680794422},{"x":5.8125,"y":0.14748477423844153},{"x":6.0,"y":0.1484476260174803}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.049}}]}''';
  static const String _builtinIndikaJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797148573343","name":"Lightplate 5","created_at_ms":1797148573343,"preset_kind":"style","spectral_init_config":{"style":"natural","scattering":0.0980374187611874,"keypoints":[{"id":"kp_blue","wavelength_nm":465.16521651986994,"tolerance":0.5584838000904445,"kind":"sense"},{"id":"kp_green","wavelength_nm":529.1557442978841,"tolerance":0.9234760029163465,"kind":"sense"},{"id":"kp_red","wavelength_nm":614.3845075884287,"tolerance":0.7130350109363071,"kind":"sense","scatter_above":true}],"style_cards":[{"id":"style_0_1797031949214486","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":609.9849904929833,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":1.89,"luma_range_left":1.6920006266457661,"luma_range_right":1.6920006266457661,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.19924647823519637,"fade_color_bias":0.35,"enhance":-0.584050745361185,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0730158730158732},{"x":0.32857142857142857,"y":1.358730158730159},{"x":0.49206349206349226,"y":1.0507936507936506},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797031977992999","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":480.00427826730805,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":1.2093983657962937,"luma_range_left":1.7744977944280311,"luma_range_right":1.7744977944280311,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.1429707553748732,"fade_color_bias":0.35,"enhance":-0.4197864732283516,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_2_1797032111273631","order_index":2,"collapsed":true,"enabled":true,"wavelength_nm":593.8589516017655,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":0.8,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.05187253250941326,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_3_1797032257901485","order_index":3,"collapsed":true,"enabled":true,"wavelength_nm":604.20532165868,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-0.24668281623751437,"luma_range_left":1.8157463783191674,"luma_range_right":1.8157463783191674,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":-0.1885997198562177,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_4_1797032347152834","order_index":4,"collapsed":true,"enabled":true,"wavelength_nm":543.366702350223,"wavelength_tol_left":44.77611005477581,"wavelength_tol_right":44.77611005477581,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-2.4408653314639333,"luma_range_left":2.7129030779513235,"luma_range_right":2.7129030779513235,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":-0.22966578788942438,"hue_shift":0.03574268884371823,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_5_1797032445105238","order_index":5,"collapsed":false,"enabled":true,"wavelength_nm":380.0,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":0.8,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.047149929964054024,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.4551557693376065,"y":-3.9893185963783155},{"x":-0.1981742448958066,"y":-0.23460775347570895},{"x":1.3047986335434816,"y":1.773391201165012},{"x":6.0,"y":6.0}]},"dynamic_range_stops":8.16277937235338,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":465.2,"tolerance_nm":74.1,"softness":0.36}],"stray_light_tolerance":0.126,"stray_light_permeability":1.0,"absorption":0.59,"inhibition_tolerance":0.563,"inhibition_self":0.264,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.910506875193269},{"x":-5.8125,"y":-5.697410134795266},{"x":-5.625,"y":-5.482341522876363},{"x":-5.4375,"y":-5.2658342493443},{"x":-5.25,"y":-5.048449349542072},{"x":-5.0625,"y":-4.8307648331537845},{"x":-4.875,"y":-4.613364504806448},{"x":-4.6875,"y":-4.396826672590672},{"x":-4.5,"y":-4.18171296289092},{"x":-4.3125,"y":-3.968557457859923},{"x":-4.125,"y":-3.757856365631439},{"x":-3.9375,"y":-3.550058423061827},{"x":-3.75,"y":-3.345556216622857},{"x":-3.5625,"y":-3.144678589310085},{"x":-3.375,"y":-2.9463747914119693},{"x":-3.1875,"y":-2.744510646152237},{"x":-3.0,"y":-2.5386361687991608},{"x":-2.8125,"y":-2.326738882401066},{"x":-2.625,"y":-2.108529624991293},{"x":-2.4375,"y":-1.885331660140732},{"x":-2.25,"y":-1.6586832150950441},{"x":-2.0625,"y":-1.430271198479038},{"x":-1.875,"y":-1.2034227131037312},{"x":-1.6875,"y":-0.9959952202509892},{"x":-1.5,"y":-0.8151662659618165},{"x":-1.3125,"y":-0.6607638865628935},{"x":-1.125,"y":-0.5314814078582635},{"x":-0.9375,"y":-0.4167088459751881},{"x":-0.75,"y":-0.30474436773165237},{"x":-0.5625,"y":-0.19194604120976744},{"x":-0.375,"y":-0.06935009440253487},{"x":-0.1875,"y":0.0663788155866894},{"x":0.0,"y":0.21657206305163962},{"x":0.1875,"y":0.38169138592564317},{"x":0.375,"y":0.556078396376581},{"x":0.5625,"y":0.7363530547055726},{"x":0.75,"y":0.9217154820891971},{"x":0.9375,"y":1.1071918460727481},{"x":1.125,"y":1.2772871056085175},{"x":1.3125,"y":1.4305182372155225},{"x":1.5,"y":1.5676403134461627},{"x":1.6875,"y":1.6994982018682785},{"x":1.875,"y":1.8530231858655806},{"x":2.0625,"y":2.032232802576299},{"x":2.25,"y":2.237187773710011},{"x":2.4375,"y":2.4592593960112614},{"x":2.625,"y":2.6843080486586377},{"x":2.8125,"y":2.909532436308493},{"x":3.0,"y":3.133359140908184},{"x":3.1875,"y":3.349499352116905},{"x":3.375,"y":3.553319916272951},{"x":3.5625,"y":3.7444082980682625},{"x":3.75,"y":3.922945067429299},{"x":3.9375,"y":4.089678770547703},{"x":4.125,"y":4.245875091509424},{"x":4.3125,"y":4.393243444507049},{"x":4.5,"y":4.538787743818387},{"x":4.6875,"y":4.698683602969095},{"x":4.875,"y":4.875175396788168},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.23157275240464759},{"x":-5.8125,"y":0.23326615076326873},{"x":-5.625,"y":0.23509000182582707},{"x":-5.4375,"y":0.23700903013269325},{"x":-5.25,"y":0.23898611938256487},{"x":-5.0625,"y":0.24098303030610113},{"x":-4.875,"y":0.24296114025909987},{"x":-4.6875,"y":0.2448821902306011},{"x":-4.5,"y":0.2467090248178927},{"x":-4.3125,"y":0.2484063108564103},{"x":-4.125,"y":0.24994122080537373},{"x":-3.9375,"y":0.25128406767166656},{"x":-3.75,"y":0.2524088791917667},{"x":-3.5625,"y":0.2532939001663692},{"x":-3.375,"y":0.2539220132319451},{"x":-3.1875,"y":0.2542810699310114},{"x":-3.0,"y":0.25436974930436285},{"x":-2.8125,"y":0.25436974930436285},{"x":-2.625,"y":0.25436974930436285},{"x":-2.4375,"y":0.25436974930436285},{"x":-2.25,"y":0.25436974930436285},{"x":-2.0625,"y":0.25436974930436285},{"x":-1.875,"y":0.25436974930436285},{"x":-1.6875,"y":0.25427293094669334},{"x":-1.5,"y":0.2539040641863819},{"x":-1.3125,"y":0.2532664882155573},{"x":-1.125,"y":0.2523725345156005},{"x":-0.9375,"y":0.2512394932196267},{"x":-0.75,"y":0.24988927870064326},{"x":-0.5625,"y":0.24834800572138205},{"x":-0.375,"y":0.24664548434357125},{"x":-0.1875,"y":0.24481464336571057},{"x":0.0,"y":0.2428908934407472},{"x":0.1875,"y":0.24091144219172067},{"x":0.375,"y":0.23891457457185905},{"x":0.5625,"y":0.23693891238781983},{"x":0.75,"y":0.2350226673077851},{"x":0.9375,"y":0.23320290180212289},{"x":1.125,"y":0.2315148123109092},{"x":1.3125,"y":0.22999104850270635},{"x":1.5,"y":0.22866108179094513},{"x":1.6875,"y":0.22755063532156328},{"x":1.875,"y":0.22668118645661406},{"x":2.0625,"y":0.22606955137641238},{"x":2.25,"y":0.2257275598345072},{"x":2.4375,"y":0.22565217391304349},{"x":2.625,"y":0.22565217391304349},{"x":2.8125,"y":0.22565217391304349},{"x":3.0,"y":0.22565217391304349},{"x":3.1875,"y":0.22565217391304349},{"x":3.375,"y":0.22565217391304349},{"x":3.5625,"y":0.22565217391304349},{"x":3.75,"y":0.22565217391304349},{"x":3.9375,"y":0.22565217391304349},{"x":4.125,"y":0.22565217391304349},{"x":4.3125,"y":0.22565217391304349},{"x":4.5,"y":0.22565217391304349},{"x":4.6875,"y":0.22565217391304349},{"x":4.875,"y":0.22565217391304349},{"x":5.0625,"y":0.22565217391304349},{"x":5.25,"y":0.22565217391304349},{"x":5.4375,"y":0.22565217391304349},{"x":5.625,"y":0.22565217391304349},{"x":5.8125,"y":0.22565217391304349},{"x":6.0,"y":0.22565217391304349}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.091}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":529.2,"tolerance_nm":112.0,"softness":0.36}],"stray_light_tolerance":0.082,"stray_light_permeability":1.0,"absorption":0.464,"inhibition_tolerance":0.563,"inhibition_self":0.299,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.886286436942929},{"x":-5.625,"y":-5.716461230821084},{"x":-5.4375,"y":-5.547558379714711},{"x":-5.25,"y":-5.3792181925347196},{"x":-5.0625,"y":-5.211070095599123},{"x":-4.875,"y":-5.042739799970997},{"x":-4.6875,"y":-4.873856540653917},{"x":-4.5,"y":-4.70406024763017},{"x":-4.3125,"y":-4.533008510045294},{"x":-4.125,"y":-4.360383198843293},{"x":-3.9375,"y":-4.185896619762847},{"x":-3.75,"y":-4.009297077688208},{"x":-3.5625,"y":-3.830373744733598},{"x":-3.375,"y":-3.6484666397282606},{"x":-3.1875,"y":-3.461074189007359},{"x":-3.0,"y":-3.268006268397358},{"x":-2.8125,"y":-3.0713006510668914},{"x":-2.625,"y":-2.8722133922380064},{"x":-2.4375,"y":-2.671243787523428},{"x":-2.25,"y":-2.468972242922405},{"x":-2.0625,"y":-2.266035265094656},{"x":-1.875,"y":-2.0637703568981403},{"x":-1.6875,"y":-1.8681931501423847},{"x":-1.5,"y":-1.6794635201216337},{"x":-1.3125,"y":-1.4974808485782396},{"x":-1.125,"y":-1.32181364646157},{"x":-0.9375,"y":-1.147291691588713},{"x":-0.75,"y":-0.9683496782445039},{"x":-0.5625,"y":-0.7839942554205002},{"x":-0.375,"y":-0.5913892924178749},{"x":-0.1875,"y":-0.3899730649366967},{"x":0.0,"y":-0.1800704581225627},{"x":0.1875,"y":0.03756052135664434},{"x":0.375,"y":0.2597773858420872},{"x":0.5625,"y":0.4842549552664776},{"x":0.75,"y":0.7096338871075363},{"x":0.9375,"y":0.9327980707114247},{"x":1.125,"y":1.1461765062556235},{"x":1.3125,"y":1.348315657407599},{"x":1.5,"y":1.5388427879589632},{"x":1.6875,"y":1.7225689782613296},{"x":1.875,"y":1.9116403459006295},{"x":2.0625,"y":2.107428781948264},{"x":2.25,"y":2.3096848305188193},{"x":2.4375,"y":2.513919598093883},{"x":2.625,"y":2.716158700213856},{"x":2.8125,"y":2.916490945189561},{"x":3.0,"y":3.1144132708580785},{"x":3.1875,"y":3.3077376704412482},{"x":3.375,"y":3.494984963066969},{"x":3.5625,"y":3.676338278511685},{"x":3.75,"y":3.8522565764844323},{"x":3.9375,"y":4.023444932329455},{"x":4.125,"y":4.1908136737086386},{"x":4.3125,"y":4.355428660813464},{"x":4.5,"y":4.520579813907793},{"x":4.6875,"y":4.6934337420861665},{"x":4.875,"y":4.875093061181321},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.43540256535445243},{"x":-5.8125,"y":0.43730532591540516},{"x":-5.625,"y":0.43935466761531927},{"x":-5.4375,"y":0.44151095373610527},{"x":-5.25,"y":0.4437324791267421},{"x":-5.0625,"y":0.4459762768307476},{"x":-4.875,"y":0.448198949118477},{"x":-4.6875,"y":0.4503575068510879},{"x":-4.5,"y":0.4524102009418707},{"x":-4.3125,"y":0.45431732983348994},{"x":-4.125,"y":0.4560420073735578},{"x":-3.9375,"y":0.45755087623691315},{"x":-3.75,"y":0.4588147530961626},{"x":-3.5625,"y":0.4598091930621142},{"x":-3.375,"y":0.46051496247715606},{"x":-3.1875,"y":0.4609184109171829},{"x":-3.0,"y":0.4610180541070583},{"x":-2.8125,"y":0.4610180541070583},{"x":-2.625,"y":0.4610180541070583},{"x":-2.4375,"y":0.4610180541070583},{"x":-2.25,"y":0.4610180541070583},{"x":-2.0625,"y":0.4610180541070583},{"x":-1.875,"y":0.4610180541070583},{"x":-1.6875,"y":0.46090926567484325},{"x":-1.5,"y":0.46049479431304374},{"x":-1.3125,"y":0.4597783920526306},{"x":-1.125,"y":0.4587739149696477},{"x":-0.9375,"y":0.4575007908515487},{"x":-0.75,"y":0.4559836434405642},{"x":-0.5625,"y":0.4542518161810949},{"x":-0.375,"y":0.45233880468242127},{"x":-0.1875,"y":0.4502816088735828},{"x":0.0,"y":0.44812001738052354},{"x":0.1875,"y":0.4458958379665059},{"x":0.375,"y":0.44365208891999663},{"x":0.5625,"y":0.44143216702954646},{"x":0.75,"y":0.4392790082380269},{"x":0.9375,"y":0.4372342572101733},{"x":1.125,"y":0.43533746187498945},{"x":1.3125,"y":0.43362530852153003},{"x":1.5,"y":0.4321309122422168},{"x":1.6875,"y":0.4308831764473684},{"x":1.875,"y":0.4299062338386972},{"x":2.0625,"y":0.4292189796540111},{"x":2.25,"y":0.4288347062107285},{"x":2.4375,"y":0.4287500000000002},{"x":2.625,"y":0.4287500000000002},{"x":2.8125,"y":0.4287500000000002},{"x":3.0,"y":0.4287500000000002},{"x":3.1875,"y":0.4287500000000002},{"x":3.375,"y":0.4287500000000002},{"x":3.5625,"y":0.4287500000000002},{"x":3.75,"y":0.4287500000000002},{"x":3.9375,"y":0.4287500000000002},{"x":4.125,"y":0.4287500000000002},{"x":4.3125,"y":0.4287500000000002},{"x":4.5,"y":0.4287500000000002},{"x":4.6875,"y":0.4287500000000002},{"x":4.875,"y":0.4287500000000002},{"x":5.0625,"y":0.4287500000000002},{"x":5.25,"y":0.4287500000000002},{"x":5.4375,"y":0.4287500000000002},{"x":5.625,"y":0.4287500000000002},{"x":5.8125,"y":0.4287500000000002},{"x":6.0,"y":0.4287500000000002}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.091}},{"id":"spec_scatter_kp_red","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.0980374187611874,"reflection":0.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":614.4,"tolerance_nm":90.2,"softness":0.36}],"stray_light_tolerance":0.037,"stray_light_permeability":1.0,"absorption":0.572,"inhibition_tolerance":0.563,"inhibition_self":0.184,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0730158730158732},{"x":0.32857142857142857,"y":1.358730158730159},{"x":0.49206349206349226,"y":1.0507936507936506},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.9121962797223695},{"x":-5.8125,"y":-5.699582741237943},{"x":-5.625,"y":-5.4850345551946305},{"x":-5.4375,"y":-5.269074865841662},{"x":-5.25,"y":-5.052254117589475},{"x":-5.0625,"y":-4.835139408756852},{"x":-4.875,"y":-4.6183035232115826},{"x":-4.6875,"y":-4.4023138520457925},{"x":-4.5,"y":-4.187721419554014},{"x":-4.3125,"y":-3.975050225764683},{"x":-4.125,"y":-3.764787111653239},{"x":-3.9375,"y":-3.5573723430557345},{"x":-3.75,"y":-3.3531910954013053},{"x":-3.5625,"y":-3.1525660039589662},{"x":-3.375,"y":-2.957866056853803},{"x":-3.1875,"y":-2.779476166853245},{"x":-3.0,"y":-2.6181750070128396},{"x":-2.8125,"y":-2.470082370576758},{"x":-2.625,"y":-2.332185053915321},{"x":-2.4375,"y":-2.2023456747074728},{"x":-2.25,"y":-2.078079633669319},{"x":-2.0625,"y":-1.956662176072311},{"x":-1.875,"y":-1.8325099056045127},{"x":-1.6875,"y":-1.678620385756282},{"x":-1.5,"y":-1.4898968515979565},{"x":-1.3125,"y":-1.2667081598879686},{"x":-1.125,"y":-1.0110079926213749},{"x":-0.9375,"y":-0.7429086713221209},{"x":-0.75,"y":-0.4842430413131545},{"x":-0.5625,"y":-0.2399228195059121},{"x":-0.375,"y":-0.02303443247540715},{"x":-0.1875,"y":0.16281106664568923},{"x":0.0,"y":0.3175721170968301},{"x":0.1875,"y":0.4428794791232138},{"x":0.375,"y":0.5504411364976318},{"x":0.5625,"y":0.6483929990442338},{"x":0.75,"y":0.7407230703273522},{"x":0.9375,"y":0.8386248607811466},{"x":1.125,"y":0.9715225742300437},{"x":1.3125,"y":1.1440906543112916},{"x":1.5,"y":1.356786034804138},{"x":1.6875,"y":1.5902585176250912},{"x":1.875,"y":1.7959488975888773},{"x":2.0625,"y":1.9677350409201286},{"x":2.25,"y":2.106213226211107},{"x":2.4375,"y":2.22846443634196},{"x":2.625,"y":2.3538583504133124},{"x":2.8125,"y":2.483998689563733},{"x":3.0,"y":2.6211958676489937},{"x":3.1875,"y":2.7751364317208074},{"x":3.375,"y":2.9526182247720993},{"x":3.5625,"y":3.153443900865465},{"x":3.75,"y":3.3763254449736673},{"x":3.9375,"y":3.6189763420453183},{"x":4.125,"y":3.8782489650594125},{"x":4.3125,"y":4.150309286176006},{"x":4.5,"y":4.422194414569205},{"x":4.6875,"y":4.6650664503635415},{"x":4.875,"y":4.87464816592968},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.8272133111489959},{"x":-5.8125,"y":0.8292764557010452},{"x":-5.625,"y":0.8314985367396326},{"x":-5.4375,"y":0.8338365765613807},{"x":-5.25,"y":0.8362453546814383},{"x":-5.0625,"y":0.8386782824517103},{"x":-4.875,"y":0.8410883041409993},{"x":-4.6875,"y":0.8434288070490952},{"x":-4.5,"y":0.8456545230521124},{"x":-4.3125,"y":0.8477224041421165},{"x":-4.125,"y":0.8495924550270537},{"x":-3.9375,"y":0.8512285066875052},{"x":-3.75,"y":0.8525989159287584},{"x":-3.5625,"y":0.8536771773980134},{"x":-3.375,"y":0.8544424362295908},{"x":-3.1875,"y":0.8548798914029612},{"x":-3.0,"y":0.8549879335332005},{"x":-2.8125,"y":0.8549879335332005},{"x":-2.625,"y":0.8549879335332005},{"x":-2.4375,"y":0.8549879335332005},{"x":-2.25,"y":0.8549879335332005},{"x":-2.0625,"y":0.8549879335332005},{"x":-1.875,"y":0.8549879335332005},{"x":-1.6875,"y":0.8548699753066866},{"x":-1.5,"y":0.8544205680877095},{"x":-1.3125,"y":0.8536437801665286},{"x":-1.125,"y":0.8525546355500475},{"x":-0.9375,"y":0.8511741995970217},{"x":-0.75,"y":0.8495291715888413},{"x":-0.5625,"y":0.8476513683335143},{"x":-0.375,"y":0.845577108790569},{"x":-0.1875,"y":0.8433465116189636},{"x":0.0,"y":0.8410027192342673},{"x":0.1875,"y":0.8385910633827747},{"x":0.375,"y":0.8361581883713476},{"x":0.5625,"y":0.8337511489107627},{"x":0.75,"y":0.8314165000213638},{"x":0.9375,"y":0.8291993966033167},{"x":1.125,"y":0.8271427200868677},{"x":1.3125,"y":0.8252862490542254},{"x":1.5,"y":0.8236658898742324},{"x":1.6875,"y":0.8223129822302726},{"x":1.875,"y":0.8212536929733334},{"x":2.0625,"y":0.820508510023831},{"x":2.25,"y":0.8200918461107376},{"x":2.4375,"y":0.8199999999999998},{"x":2.625,"y":0.8199999999999998},{"x":2.8125,"y":0.8199999999999998},{"x":3.0,"y":0.8199999999999998},{"x":3.1875,"y":0.8199999999999998},{"x":3.375,"y":0.8199999999999998},{"x":3.5625,"y":0.8199999999999998},{"x":3.75,"y":0.8199999999999998},{"x":3.9375,"y":0.8199999999999998},{"x":4.125,"y":0.8199999999999998},{"x":4.3125,"y":0.8199999999999998},{"x":4.5,"y":0.8199999999999998},{"x":4.6875,"y":0.8199999999999998},{"x":4.875,"y":0.8199999999999998},{"x":5.0625,"y":0.8199999999999998},{"x":5.25,"y":0.8199999999999998},{"x":5.4375,"y":0.8199999999999998},{"x":5.625,"y":0.8199999999999998},{"x":5.8125,"y":0.8199999999999998},{"x":6.0,"y":0.8199999999999998}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.091}}]}''';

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
      final needsUpgrade = !builtins.every(
            (b) => parsed.any((p) => p.id == b.id && p.version >= kBuiltinPresetVersion),
          ) ||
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
    final file = overrideFile ?? await _storeFile();
    if (!await file.parent.exists()) {
      await file.parent.create(recursive: true);
    }
    final encoded = jsonEncode(presets.map((p) => p.toJson()).toList());
    await file.writeAsString(encoded, flush: true);
  }

  Future<List<FilmPreset>> saveAndExportPreset({
    required String name,
    required List<LayerItem> layers,
    Curve1D? inputLumaCurve,
    double? dynamicRangeStops,
    String? exportFilePath,
    bool overwriteExisting = false,
    File? overrideFile,
  }) async {
    final saved = await saveCustomPresetToLibrary(
      name: name,
      layers: layers,
      inputLumaCurve: inputLumaCurve,
      dynamicRangeStops: dynamicRangeStops,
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
    FilmPresetKind presetKind = FilmPresetKind.imaging,
    SpectralInitConfig? spectralInitConfig,
    Curve1D? inputLumaCurve,
    double? dynamicRangeStops,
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
      presetKind: presetKind,
      spectralInitConfig: presetKind == FilmPresetKind.style ? spectralInitConfig : null,
      inputLumaCurve: inputLumaCurve,
      dynamicRangeStops: dynamicRangeStops,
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
        presetKind: preset.presetKind,
        spectralInitConfig: preset.spectralInitConfig,
        inputLumaCurve: preset.inputLumaCurve,
        dynamicRangeStops: preset.dynamicRangeStops,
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
                  presetKind: p.presetKind,
                  spectralInitConfig: p.spectralInitConfig,
                  inputLumaCurve: p.inputLumaCurve,
                  dynamicRangeStops: p.dynamicRangeStops,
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
    try {
      final dir = await _coverDir();
      final cover = await coverFileForPreset(id, overrideCoverDir: dir);
      if (cover.existsSync()) cover.deleteSync();
      final meta = await _readCoverMeta(dir);
      final entries = _metaEntries(meta);
      if (entries.remove(id) != null) {
        await _writeCoverMeta(dir, meta);
      }
    } catch (_) {}
    return list;
  }

  Future<Directory> _coverDir({Directory? overrideCoverDir}) async {
    if (overrideCoverDir != null) {
      if (!overrideCoverDir.existsSync()) {
        overrideCoverDir.createSync(recursive: true);
      }
      return overrideCoverDir;
    }
    final docDir = await getApplicationDocumentsDirectory();
    final dir = Directory(
      '${docDir.path}${Platform.pathSeparator}photon_meteor${Platform.pathSeparator}lightplate_covers',
    );
    if (!dir.existsSync()) {
      dir.createSync(recursive: true);
    }
    return dir;
  }

  String _safeCoverName(String presetId) =>
      presetId.replaceAll(RegExp(r'[^a-zA-Z0-9._-]'), '_');

  Future<File> coverFileForPreset(String presetId, {Directory? overrideCoverDir}) async {
    final dir = await _coverDir(overrideCoverDir: overrideCoverDir);
    return File('${dir.path}${Platform.pathSeparator}${_safeCoverName(presetId)}.png');
  }

  File _coverMetaFile(Directory dir) =>
      File('${dir.path}${Platform.pathSeparator}covers_meta.json');

  Future<Map<String, dynamic>> _readCoverMeta(Directory dir) async {
    try {
      final file = _coverMetaFile(dir);
      if (!await file.exists()) {
        return <String, dynamic>{'entries': <String, dynamic>{}};
      }
      final raw = jsonDecode(await file.readAsString());
      if (raw is Map<String, dynamic>) {
        final entries = raw['entries'];
        return <String, dynamic>{
          'entries': entries is Map
              ? Map<String, dynamic>.from(entries)
              : <String, dynamic>{},
        };
      }
    } catch (_) {}
    return <String, dynamic>{'entries': <String, dynamic>{}};
  }

  Map<String, dynamic> _metaEntries(Map<String, dynamic> meta) {
    final existing = meta['entries'];
    if (existing is Map<String, dynamic>) return existing;
    final created = existing is Map
        ? Map<String, dynamic>.from(existing)
        : <String, dynamic>{};
    meta['entries'] = created;
    return created;
  }

  Future<void> _writeCoverMeta(Directory dir, Map<String, dynamic> meta) async {
    try {
      final file = _coverMetaFile(dir);
      final tmp = File('${file.path}.tmp');
      await tmp.writeAsString(jsonEncode(meta), flush: true);
      try {
        await tmp.rename(file.path);
      } catch (_) {
        if (await file.exists()) {
          try {
            await file.delete();
          } catch (_) {}
        }
        await tmp.rename(file.path);
      }
    } catch (_) {}
  }

  /// Determines whether [preset]'s cached cover PNG is missing or stale and should be
  /// (re)generated from the embedded reference image.
  ///
  /// Built-in lightplates never ship with static pre-baked covers: they are always generated
  /// from the embedded reference image and regenerated whenever either the reference image
  /// version or the built-in preset version changes.
  bool needsCoverRegeneration(
    FilmPreset preset,
    File coverFile,
    Map<String, dynamic>? entry, {
    int referenceVersion = StorageService.kEmbeddedReferenceVersion,
  }) {
    if (!coverFile.existsSync() || coverFile.lengthSync() <= 64) {
      return true;
    }
    if (isBuiltin(preset)) {
      if (entry == null) return true;
      final src = entry['source'] as String?;
      final refVer = (entry['reference_version'] as num?)?.toInt();
      final presetVer = (entry['preset_version'] as num?)?.toInt();
      return src != 'reference' ||
          refVer != referenceVersion ||
          presetVer != preset.version;
    }
    if (entry != null && entry['source'] == 'reference') {
      final refVer = (entry['reference_version'] as num?)?.toInt();
      if (refVer != referenceVersion) {
        return true;
      }
    }
    return false;
  }

  Future<File?> saveCoverPng(
    String presetId,
    Uint8List pngBytes, {
    PresetCoverSource source = PresetCoverSource.custom,
    int? referenceVersion,
    int? presetVersion,
    Directory? overrideCoverDir,
  }) async {
    if (pngBytes.isEmpty) return null;
    try {
      final dir = await _coverDir(overrideCoverDir: overrideCoverDir);
      final file = await coverFileForPreset(presetId, overrideCoverDir: dir);
      final tmp = File('${file.path}.tmp_${DateTime.now().microsecondsSinceEpoch}');
      await tmp.writeAsBytes(pngBytes, flush: true);
      try {
        await tmp.rename(file.path);
      } catch (_) {
        if (await file.exists()) {
          try {
            await file.delete();
          } catch (_) {}
        }
        await tmp.rename(file.path);
      }

      final meta = await _readCoverMeta(dir);
      final entries = _metaEntries(meta);
      final effectiveSource = isBuiltinId(presetId) ? PresetCoverSource.reference : source;
      entries[presetId] = <String, dynamic>{
        'source': effectiveSource == PresetCoverSource.reference ? 'reference' : 'custom',
        'reference_version': effectiveSource == PresetCoverSource.reference
            ? (referenceVersion ?? StorageService.kEmbeddedReferenceVersion)
            : 0,
        'preset_version': presetVersion ?? 0,
      };
      await _writeCoverMeta(dir, meta);
      coverRevision.value = coverRevision.value + 1;
      return file;
    } catch (_) {
      return null;
    }
  }

  /// Ensures a cached PNG cover exists and is up-to-date for [preset], rendering one from
  /// the embedded reference photo via `renderThumbnailPng` when missing or stale.
  Future<File?> ensureCoverPng(
    FilmPreset preset, {
    bool forceRegenerate = false,
    int? referenceVersionOverride,
    Directory? overrideCoverDir,
    Future<Uint8List?> Function(FilmPreset preset)? renderCoverOverride,
  }) {
    if (overrideCoverDir != null || renderCoverOverride != null) {
      return _ensureCoverPngImpl(
        preset,
        forceRegenerate: forceRegenerate,
        referenceVersionOverride: referenceVersionOverride,
        overrideCoverDir: overrideCoverDir,
        renderCoverOverride: renderCoverOverride,
      );
    }
    final existing = _inflightCovers[preset.id];
    if (existing != null && !forceRegenerate) {
      return existing;
    }
    final fut = _ensureCoverPngImpl(
      preset,
      forceRegenerate: forceRegenerate,
      referenceVersionOverride: referenceVersionOverride,
    );
    _inflightCovers[preset.id] = fut;
    fut.whenComplete(() {
      if (identical(_inflightCovers[preset.id], fut)) {
        _inflightCovers.remove(preset.id);
      }
    });
    return fut;
  }

  Future<File?> _ensureCoverPngImpl(
    FilmPreset preset, {
    bool forceRegenerate = false,
    int? referenceVersionOverride,
    Directory? overrideCoverDir,
    Future<Uint8List?> Function(FilmPreset preset)? renderCoverOverride,
  }) async {
    try {
      final dir = await _coverDir(overrideCoverDir: overrideCoverDir);
      final file = await coverFileForPreset(preset.id, overrideCoverDir: dir);
      final refVer = referenceVersionOverride ?? StorageService.kEmbeddedReferenceVersion;
      final meta = await _readCoverMeta(dir);
      final entries = _metaEntries(meta);
      final rawEntry = entries[preset.id];
      final entry = rawEntry is Map ? Map<String, dynamic>.from(rawEntry) : null;

      if (!forceRegenerate &&
          !needsCoverRegeneration(preset, file, entry, referenceVersion: refVer)) {
        return file;
      }

      if (renderCoverOverride != null) {
        final rendered = await renderCoverOverride(preset);
        if (rendered != null && rendered.length > 64 && PngLightplateCodec.isPngBytes(rendered)) {
          return saveCoverPng(
            preset.id,
            rendered,
            source: PresetCoverSource.reference,
            referenceVersion: refVer,
            presetVersion: preset.version,
            overrideCoverDir: dir,
          );
        }
        return file.existsSync() && file.lengthSync() > 64 ? file : null;
      }

      final refPath = await StorageService.instance.ensureEmbeddedReferencePath();
      final baseDoc = EditDocument.defaults();
      final doc = baseDoc.copyWith(
        layers: preset.layers.map((l) => l.copyWith(collapsed: true)).toList(),
        input: preset.inputLumaCurve != null
            ? baseDoc.input.copyWith(lumaCurve: preset.inputLumaCurve)
            : baseDoc.input,
        print: preset.dynamicRangeStops != null
            ? baseDoc.print.copyWith(dynamicRangeStops: preset.dynamicRangeStops)
            : baseDoc.print,
        imagingInitialized: true,
      );
      final tmpOut = File(
        '${dir.path}${Platform.pathSeparator}.tmp_render_${_safeCoverName(preset.id)}_${DateTime.now().microsecondsSinceEpoch}.png',
      );
      try {
        await PhotonWorker.instance.renderThumbnailPng(
          srcPath: refPath,
          docJson: doc.toJsonString(),
          maxEdge: 720,
          outPngPath: tmpOut.path,
        );
        if (await tmpOut.exists() && await tmpOut.length() > 64) {
          final bytes = await tmpOut.readAsBytes();
          if (PngLightplateCodec.isPngBytes(bytes)) {
            return saveCoverPng(
              preset.id,
              bytes,
              source: PresetCoverSource.reference,
              referenceVersion: refVer,
              presetVersion: preset.version,
              overrideCoverDir: dir,
            );
          }
        }
      } finally {
        try {
          if (await tmpOut.exists()) {
            await tmpOut.delete();
          }
        } catch (_) {}
      }
      return file.existsSync() && file.lengthSync() > 64 ? file : null;
    } catch (_) {
      return null;
    }
  }

  /// Scans all stored lightplates (built-in + custom) and automatically generates or
  /// regenerates covers using the embedded reference image whenever a cover is missing,
  /// a built-in preset was updated, or `StorageService.kEmbeddedReferenceVersion` changed.
  ///
  /// Returns the number of covers successfully generated in this pass.
  Future<int> syncMissingAndOutdatedCovers({
    bool enableNativeBridge = true,
    File? overrideFile,
    Directory? overrideCoverDir,
    int? referenceVersionOverride,
    Future<Uint8List?> Function(FilmPreset preset)? renderCoverOverride,
  }) {
    if (!enableNativeBridge && renderCoverOverride == null) {
      return Future<int>.value(0);
    }
    if (overrideFile != null || overrideCoverDir != null || renderCoverOverride != null) {
      return _syncMissingAndOutdatedCoversImpl(
        overrideFile: overrideFile,
        overrideCoverDir: overrideCoverDir,
        referenceVersionOverride: referenceVersionOverride,
        renderCoverOverride: renderCoverOverride,
      );
    }
    final existing = _coverSyncInFlight;
    if (existing != null) return existing;
    final fut = _syncMissingAndOutdatedCoversImpl(
      referenceVersionOverride: referenceVersionOverride,
    );
    _coverSyncInFlight = fut;
    fut.whenComplete(() {
      if (identical(_coverSyncInFlight, fut)) {
        _coverSyncInFlight = null;
      }
    });
    return fut;
  }

  Future<int> _syncMissingAndOutdatedCoversImpl({
    File? overrideFile,
    Directory? overrideCoverDir,
    int? referenceVersionOverride,
    Future<Uint8List?> Function(FilmPreset preset)? renderCoverOverride,
  }) async {
    var generated = 0;
    try {
      final presets = await loadPresets(overrideFile: overrideFile);
      final dir = await _coverDir(overrideCoverDir: overrideCoverDir);
      final refVer = referenceVersionOverride ?? StorageService.kEmbeddedReferenceVersion;
      final meta = await _readCoverMeta(dir);
      final entries = _metaEntries(meta);

      for (final preset in presets) {
        final file = await coverFileForPreset(preset.id, overrideCoverDir: dir);
        final rawEntry = entries[preset.id];
        final entry = rawEntry is Map ? Map<String, dynamic>.from(rawEntry) : null;
        if (!needsCoverRegeneration(preset, file, entry, referenceVersion: refVer)) {
          continue;
        }
        final saved = await ensureCoverPng(
          preset,
          forceRegenerate: true,
          referenceVersionOverride: refVer,
          overrideCoverDir: dir,
          renderCoverOverride: renderCoverOverride,
        );
        if (saved != null && saved.existsSync() && saved.lengthSync() > 64) {
          generated++;
        }
      }
    } catch (_) {}
    return generated;
  }
}

import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';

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
  static const String builtinColdWaterId = 'builtin_cold_water';
  static const String builtinTomatoSoupId = 'builtin_tomato_soup';
  static const String builtinGlassRoomId = 'builtin_glass_room';
  static const String builtinShyId = 'builtin_shy';
  static const String builtinEveningBreezeId = 'builtin_evening_breeze';
  static const String builtinGoldLeafId = 'builtin_gold_leaf';
  static const String builtinIndikaId = 'builtin_indika';
  static const String builtinAfterRainId = 'builtin_after_rain';
  static const String builtinZeroDegreeId = 'builtin_zero_degree';
  static const String builtinCornerId = 'builtin_corner';
  static const String builtinWhaleId = 'builtin_whale';
  static const String builtinVividId = 'builtin_vivid';
  static const String builtinSevereWinterId = 'builtin_severe_winter';
  static const String builtinAbsintheId = 'builtin_absinthe';
  static const String builtinKodak400Id = 'builtin_kodak_400';
  static const String builtinTraumaId = 'builtin_trauma';
  static const int kBuiltinPresetVersion = 34;

  static const Set<String> _legacyBuiltinIds = {
    'builtin_neutral',
    'builtin_vivid_spectral',
    builtinNaturalId,
    builtinHighContrastFilmId,
    builtinColdWaterId,
    builtinTomatoSoupId,
    builtinGlassRoomId,
    builtinShyId,
    builtinEveningBreezeId,
    builtinGoldLeafId,
    builtinIndikaId,
    builtinAfterRainId,
    builtinZeroDegreeId,
    builtinCornerId,
    builtinWhaleId,
    builtinVividId,
    builtinSevereWinterId,
    builtinAbsintheId,
    builtinKodak400Id,
    builtinTraumaId,
  };

  static bool isBuiltinId(String id) => _legacyBuiltinIds.contains(id);

  static bool isBuiltin(FilmPreset preset) => isBuiltinId(preset.id);

  /// Collapsed default Film preset layers used for new photos & resetting the Imaging section.
  List<LayerItem> defaultFilmPresetLayers() =>
      EditDocument.defaultFilmLayers(collapsed: true);

  /// Returns the real built-in Film ('胶片') preset directly from [builtinPresets] (zero hardcoding).
  FilmPreset builtinFilmPreset() {
    return builtinPresets().firstWhere(
      (p) => p.id == builtinHighContrastFilmId,
      orElse: () => builtinPresets().first,
    );
  }

  /// Applies the built-in Film ('胶片') preset (layers, spectralInit, inputLumaCurve,
  /// dynamicRangeStops, imagingInitialized) onto [base] identically to EditorPage.
  EditDocument applyBuiltinFilmPreset(EditDocument base) {
    final preset = builtinFilmPreset();
    final clonedLayers = preset.layers
        .map((l) => LayerItem.fromJson(l.toJson()).copyWith(collapsed: true))
        .toList();
    final nextInput = preset.inputLumaCurve != null
        ? base.input.copyWith(lumaCurve: Curve1D.fromJson(preset.inputLumaCurve!.toJson()))
        : base.input;
    final nextPrint = preset.dynamicRangeStops != null
        ? base.print.copyWith(dynamicRangeStops: preset.dynamicRangeStops!.clamp(3.0, 32.0))
        : base.print;
    return base.copyWith(
      layers: clonedLayers,
      spectralInit: preset.spectralInitConfig != null
          ? SpectralInitConfig.fromJson(preset.spectralInitConfig!.toJson())
          : base.spectralInit,
      input: nextInput,
      print: nextPrint,
      imagingInitialized: preset.presetKind != FilmPresetKind.style,
    );
  }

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
    if (preset.id == builtinShyId) {
      return l10n.presetShyName;
    }
    if (preset.id == builtinEveningBreezeId) {
      return l10n.presetEveningBreezeName;
    }
    if (preset.id == builtinColdWaterId) {
      return l10n.presetColdWaterName;
    }
    if (preset.id == builtinGoldLeafId) {
      return l10n.presetGoldLeafName;
    }
    if (preset.id == builtinIndikaId) {
      return l10n.presetIndikaName;
    }
    if (preset.id == builtinAfterRainId) {
      return l10n.presetAfterRainName;
    }
    if (preset.id == builtinZeroDegreeId) {
      return l10n.presetZeroDegreeName;
    }
    if (preset.id == builtinCornerId) {
      return l10n.presetCornerName;
    }
    if (preset.id == builtinWhaleId) {
      return l10n.presetWhaleName;
    }
    if (preset.id == builtinVividId) {
      return l10n.presetVividName;
    }
    if (preset.id == builtinSevereWinterId) {
      return l10n.presetSevereWinterName;
    }
    if (preset.id == builtinAbsintheId) {
      return l10n.presetAbsintheName;
    }
    if (preset.id == builtinTraumaId) {
      return l10n.presetTraumaName;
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
        if (p.id == builtinShyId && (norm == '害羞' || norm == 'shy')) {
          return p;
        }
        if (p.id == builtinEveningBreezeId && (norm == '傍晚的风' || norm == 'evening breeze')) {
          return p;
        }
        if (p.id == builtinColdWaterId && (norm == '冷水' || norm == 'cold water')) {
          return p;
        }
        if (p.id == builtinGoldLeafId && (norm == '金箔' || norm == 'gold leaf')) {
          return p;
        }
        if (p.id == builtinIndikaId && (norm == '印蒂卡' || norm == 'indika')) {
          return p;
        }
        if (p.id == builtinAfterRainId && (norm == '雨后' || norm == 'after rain')) {
          return p;
        }
        if (p.id == builtinZeroDegreeId && (norm == '零度' || norm == 'zero degree')) {
          return p;
        }
        if (p.id == builtinCornerId && (norm == '角落' || norm == 'corner')) {
          return p;
        }
        if (p.id == builtinWhaleId && (norm == '鲸' || norm == 'whale')) {
          return p;
        }
        if (p.id == builtinVividId && (norm == '鲜活' || norm == 'vivid')) {
          return p;
        }
        if (p.id == builtinSevereWinterId && (norm == '严冬' || norm == 'severe winter')) {
          return p;
        }
        if (p.id == builtinAbsintheId && (norm == '苦艾酒' || norm == 'absinthe')) {
          return p;
        }
        if (p.id == builtinTraumaId &&
            (norm == '创伤' || norm == 'trauma' || norm == '创伤（trauma）' || norm == '创伤(trauma)')) {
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
    final folder = await StorageService.instance.appDataDir();
    return File('${folder.path}${Platform.pathSeparator}presets.json');
  }

  /// Builds the built-in Film & Natural presets stored as Style-type lightplates
  /// (`FilmPresetKind.style`) while preserving their exact visual rendering.
  List<FilmPreset> builtinPresets() {
    final now = DateTime.now().millisecondsSinceEpoch;
    final naturalCfg = SpectralInitConfig.defaults().copyWith(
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
        dynamicRangeStops: 12.0,
      ),
      _parseBuiltinJsonPreset(
        _builtinColdWaterJson,
        id: builtinColdWaterId,
        name: '冷水',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinFilmJson,
        id: builtinHighContrastFilmId,
        name: '胶片',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinGlassRoomJson,
        id: builtinGlassRoomId,
        name: '玻璃房',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinVividJson,
        id: builtinVividId,
        name: '鲜活',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinZeroDegreeJson,
        id: builtinZeroDegreeId,
        name: '零度',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinSevereWinterJson,
        id: builtinSevereWinterId,
        name: '严冬',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinAfterRainJson,
        id: builtinAfterRainId,
        name: '雨后',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinCornerJson,
        id: builtinCornerId,
        name: '角落',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinShyJson,
        id: builtinShyId,
        name: '害羞',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinEveningBreezeJson,
        id: builtinEveningBreezeId,
        name: '傍晚的风',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinTomatoSoupJson,
        id: builtinTomatoSoupId,
        name: '番茄汤',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinGoldLeafJson,
        id: builtinGoldLeafId,
        name: '金箔',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinIndikaJson,
        id: builtinIndikaId,
        name: '印蒂卡',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinAbsintheJson,
        id: builtinAbsintheId,
        name: '苦艾酒',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinWhaleJson,
        id: builtinWhaleId,
        name: '鲸',
        now: now,
      ),
      _parseBuiltinJsonPreset(
        _builtinTraumaJson,
        id: builtinTraumaId,
        name: '创伤',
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

  static const String _builtinColdWaterJson = r'''{
  "format": "photon_meteor_preset",
  "version": 1,
  "id": "pm_1797658449995",
  "name": "冷水",
  "created_at_ms": 1797658449995,
  "preset_kind": "style",
  "spectral_init_config": {
    "scattering": 0.0,
    "keypoints": [
      {
        "id": "kp_blue",
        "wavelength_nm": 447.5213675213673,
        "tolerance": 0.4225475610288281,
        "kind": "sense",
        "sensitivity_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.7428571428571429,
              "y": 0.06031746031745966
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        }
      },
      {
        "id": "kp_green",
        "wavelength_nm": 533.8461538461538,
        "tolerance": 0.47302202770531293,
        "kind": "sense",
        "sensitivity_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.19365079365079402,
              "y": 0.406349206349206
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        }
      },
      {
        "id": "kp_red",
        "wavelength_nm": 598.8034188034186,
        "tolerance": 1.7547989788564708,
        "kind": "sense",
        "sensitivity_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.13333333333333333,
              "y": 1.5492063492063495
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        }
      }
    ],
    "style_cards": [
      {
        "id": "style_0_1797657804489663",
        "order_index": 0,
        "collapsed": true,
        "enabled": true,
        "wavelength_nm": 495.0,
        "wavelength_tol_left": 32.0,
        "wavelength_tol_right": 32.0,
        "wavelength_asym": false,
        "wavelength_softness": 0.72,
        "luma_ev": 0.8,
        "luma_range_left": 0.8,
        "luma_range_right": 0.8,
        "luma_asym": false,
        "luma_softness": 0.78,
        "purify_strength": 0.04006127017791812,
        "vividness": 0.0,
        "vividness_color_bias": 0.35,
        "fade": 0.0,
        "fade_color_bias": 0.35,
        "enhance": 0.0,
        "hue_shift": 0.0,
        "texture_control_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_control_enabled": true
      },
      {
        "id": "style_1_1797657824654638",
        "order_index": 1,
        "collapsed": true,
        "enabled": true,
        "wavelength_nm": 556.5043679370625,
        "wavelength_tol_left": 32.0,
        "wavelength_tol_right": 32.0,
        "wavelength_asym": false,
        "wavelength_softness": 0.72,
        "luma_ev": 2.13,
        "luma_range_left": 3.7726405090137867,
        "luma_range_right": 3.7726405090137867,
        "luma_asym": false,
        "luma_softness": 0.78,
        "purify_strength": 0.025921998350418824,
        "vividness": 0.0,
        "vividness_color_bias": 0.35,
        "fade": 0.25921998350418346,
        "fade_color_bias": 0.4301225403558378,
        "enhance": 2.220446049250313e-16,
        "hue_shift": 0.025921998350417197,
        "texture_control_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_control_enabled": true
      },
      {
        "id": "style_2_1797657929569162",
        "order_index": 2,
        "collapsed": false,
        "enabled": true,
        "wavelength_nm": 469.972652497443,
        "wavelength_tol_left": 32.0,
        "wavelength_tol_right": 32.0,
        "wavelength_asym": false,
        "wavelength_softness": 0.72,
        "luma_ev": 2.13,
        "luma_range_left": 3.4629904559915134,
        "luma_range_right": 3.4629904559915134,
        "luma_asym": false,
        "luma_softness": 0.78,
        "purify_strength": 0.0,
        "vividness": 0.11075762931542253,
        "vividness_color_bias": 0.35,
        "fade": 0.0,
        "fade_color_bias": 0.35,
        "enhance": 0.09897490279250643,
        "hue_shift": -0.009426181218333385,
        "texture_control_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_control_enabled": true
      }
    ]
  },
  "input_luma_curve": {
    "points": [
      {
        "x": -6.0,
        "y": -6.0
      },
      {
        "x": -2.495238095238112,
        "y": -3.3714285714285714
      },
      {
        "x": 0.3238095238095253,
        "y": -0.038095238095239736
      },
      {
        "x": 6.0,
        "y": 6.0
      }
    ]
  },
  "dynamic_range_stops": 10.987301587301598,
  "layers": [
    {
      "id": "layer_blue",
      "name": "Blue Chromogenic",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 447.5,
            "tolerance_nm": 59.9,
            "softness": 0.36,
            "sensitivity_curve": {
              "points": [
                {
                  "x": 0.0,
                  "y": 1.0
                },
                {
                  "x": 0.7428571428571429,
                  "y": 0.06031746031745966
                },
                {
                  "x": 1.0,
                  "y": 1.0
                }
              ]
            }
          }
        ],
        "stray_light_tolerance": 0.09,
        "stray_light_permeability": 1.0,
        "absorption": 0.494,
        "inhibition_tolerance": 0.568,
        "inhibition_self": 0.256,
        "v_dir_enabled": false,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.187,
        "inhibition_cross": 0.217,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -6.0
            },
            {
              "x": -5.8125,
              "y": -5.8125
            },
            {
              "x": -5.625,
              "y": -5.625
            },
            {
              "x": -5.4375,
              "y": -5.4375
            },
            {
              "x": -5.25,
              "y": -5.25
            },
            {
              "x": -5.0625,
              "y": -5.0625
            },
            {
              "x": -4.875,
              "y": -4.875
            },
            {
              "x": -4.6875,
              "y": -4.6875
            },
            {
              "x": -4.5,
              "y": -4.5
            },
            {
              "x": -4.3125,
              "y": -4.3125
            },
            {
              "x": -4.125,
              "y": -4.125
            },
            {
              "x": -3.9375,
              "y": -3.9373750429028758
            },
            {
              "x": -3.75,
              "y": -3.7489217024120696
            },
            {
              "x": -3.5625,
              "y": -3.5595407613547554
            },
            {
              "x": -3.375,
              "y": -3.369254560358306
            },
            {
              "x": -3.1875,
              "y": -3.1780961921546846
            },
            {
              "x": -3.0,
              "y": -2.986109108525919
            },
            {
              "x": -2.8125,
              "y": -2.793346604211337
            },
            {
              "x": -2.625,
              "y": -2.599871183906385
            },
            {
              "x": -2.4375,
              "y": -2.4057538198714172
            },
            {
              "x": -2.25,
              "y": -2.211073108968105
            },
            {
              "x": -2.0625,
              "y": -2.0159143391356635
            },
            {
              "x": -1.875,
              "y": -1.8203684763946903
            },
            {
              "x": -1.6875,
              "y": -1.6245310844103458
            },
            {
              "x": -1.5,
              "y": -1.4285011894476265
            },
            {
              "x": -1.3125,
              "y": -1.2323801042000642
            },
            {
              "x": -1.125,
              "y": -1.0362702244616775
            },
            {
              "x": -0.9375,
              "y": -0.8402738129345388
            },
            {
              "x": -0.75,
              "y": -0.6444917846171255
            },
            {
              "x": -0.5625,
              "y": -0.44902250819983885
            },
            {
              "x": -0.375,
              "y": -0.25396063770396143
            },
            {
              "x": -0.1875,
              "y": -0.05939598824110079
            },
            {
              "x": 0.0,
              "y": 0.13458753075385887
            },
            {
              "x": 0.1875,
              "y": 0.32791291214591567
            },
            {
              "x": 0.375,
              "y": 0.5205109657419594
            },
            {
              "x": 0.5625,
              "y": 0.7123211400880924
            },
            {
              "x": 0.75,
              "y": 0.9032922416614743
            },
            {
              "x": 0.9375,
              "y": 1.0933830429145843
            },
            {
              "x": 1.125,
              "y": 1.2825627719499364
            },
            {
              "x": 1.3125,
              "y": 1.4708114780092014
            },
            {
              "x": 1.5,
              "y": 1.6583529240625772
            },
            {
              "x": 1.6875,
              "y": 1.8458529240625772
            },
            {
              "x": 1.875,
              "y": 2.033352924062577
            },
            {
              "x": 2.0625,
              "y": 2.220852924062577
            },
            {
              "x": 2.25,
              "y": 2.408352924062577
            },
            {
              "x": 2.4375,
              "y": 2.595852924062577
            },
            {
              "x": 2.625,
              "y": 2.783352924062577
            },
            {
              "x": 2.8125,
              "y": 2.970852924062577
            },
            {
              "x": 3.0,
              "y": 3.1581964074239184
            },
            {
              "x": 3.1875,
              "y": 3.344685639896206
            },
            {
              "x": 3.375,
              "y": 3.5302483287282422
            },
            {
              "x": 3.5625,
              "y": 3.7149074840758955
            },
            {
              "x": 3.75,
              "y": 3.898696847693888
            },
            {
              "x": 3.9375,
              "y": 4.081660492172588
            },
            {
              "x": 4.125,
              "y": 4.263852297471678
            },
            {
              "x": 4.3125,
              "y": 4.445335310968094
            },
            {
              "x": 4.5,
              "y": 4.626180998619188
            },
            {
              "x": 4.6875,
              "y": 4.80646839613532
            },
            {
              "x": 4.875,
              "y": 4.986283170243714
            },
            {
              "x": 5.0625,
              "y": 5.165716601193291
            },
            {
              "x": 5.25,
              "y": 5.344864498585652
            },
            {
              "x": 5.4375,
              "y": 5.523826063409265
            },
            {
              "x": 5.625,
              "y": 5.7027027097929155
            },
            {
              "x": 5.8125,
              "y": 5.881596860472869
            },
            {
              "x": 6.0,
              "y": 6.0
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.16793478260869565
            },
            {
              "x": -5.8125,
              "y": 0.16793478260869565
            },
            {
              "x": -5.625,
              "y": 0.16793478260869565
            },
            {
              "x": -5.4375,
              "y": 0.16793478260869565
            },
            {
              "x": -5.25,
              "y": 0.16793478260869565
            },
            {
              "x": -5.0625,
              "y": 0.16793478260869565
            },
            {
              "x": -4.875,
              "y": 0.16793478260869565
            },
            {
              "x": -4.6875,
              "y": 0.16793478260869565
            },
            {
              "x": -4.5,
              "y": 0.16794809459264437
            },
            {
              "x": -4.3125,
              "y": 0.16807072038455262
            },
            {
              "x": -4.125,
              "y": 0.16832054044888256
            },
            {
              "x": -3.9375,
              "y": 0.16869045779881997
            },
            {
              "x": -3.75,
              "y": 0.16915084865337793
            },
            {
              "x": -3.5625,
              "y": 0.1696931042052039
            },
            {
              "x": -3.375,
              "y": 0.17031192616335034
            },
            {
              "x": -3.1875,
              "y": 0.17100131207675395
            },
            {
              "x": -3.0,
              "y": 0.17175461313989682
            },
            {
              "x": -2.8125,
              "y": 0.17256459775609923
            },
            {
              "x": -2.625,
              "y": 0.17342352025768593
            },
            {
              "x": -2.4375,
              "y": 0.17432319413869446
            },
            {
              "x": -2.25,
              "y": 0.17525506911813737
            },
            {
              "x": -2.0625,
              "y": 0.17621031132040899
            },
            {
              "x": -1.875,
              "y": 0.17717988583444
            },
            {
              "x": -1.6875,
              "y": 0.17815464089486577
            },
            {
              "x": -1.5,
              "y": 0.17912539291686502
            },
            {
              "x": -1.3125,
              "y": 0.18008301161153817
            },
            {
              "x": -1.125,
              "y": 0.18101850441071488
            },
            {
              "x": -0.9375,
              "y": 0.18192309943885543
            },
            {
              "x": -0.75,
              "y": 0.18278832628514063
            },
            {
              "x": -0.5625,
              "y": 0.1836060938507511
            },
            {
              "x": -0.375,
              "y": 0.1843687645745169
            },
            {
              "x": -0.1875,
              "y": 0.18506922437428264
            },
            {
              "x": 0.0,
              "y": 0.18570094768119083
            },
            {
              "x": 0.1875,
              "y": 0.18625805698924758
            },
            {
              "x": 0.375,
              "y": 0.18673537639261562
            },
            {
              "x": 0.5625,
              "y": 0.1871284786376195
            },
            {
              "x": 0.75,
              "y": 0.1874337252749878
            },
            {
              "x": 0.9375,
              "y": 0.18764829955985762
            },
            {
              "x": 1.125,
              "y": 0.1877702318120258
            },
            {
              "x": 1.3125,
              "y": 0.18779870205882365
            },
            {
              "x": 1.5,
              "y": 0.18779717748588975
            },
            {
              "x": 1.6875,
              "y": 0.18779717748588975
            },
            {
              "x": 1.875,
              "y": 0.18779717748588975
            },
            {
              "x": 2.0625,
              "y": 0.18779717748588975
            },
            {
              "x": 2.25,
              "y": 0.18779717748588975
            },
            {
              "x": 2.4375,
              "y": 0.18779717748588975
            },
            {
              "x": 2.625,
              "y": 0.18779717748588975
            },
            {
              "x": 2.8125,
              "y": 0.18779717748588975
            },
            {
              "x": 3.0,
              "y": 0.18780000440939237
            },
            {
              "x": 3.1875,
              "y": 0.1877455090779303
            },
            {
              "x": 3.375,
              "y": 0.18759748823722155
            },
            {
              "x": 3.5625,
              "y": 0.18735729032769832
            },
            {
              "x": 3.75,
              "y": 0.18702712431890145
            },
            {
              "x": 3.9375,
              "y": 0.18661003991815894
            },
            {
              "x": 4.125,
              "y": 0.18610990007407557
            },
            {
              "x": 4.3125,
              "y": 0.18553134601407595
            },
            {
              "x": 4.5,
              "y": 0.18487975512197607
            },
            {
              "x": 4.6875,
              "y": 0.18416119202573
            },
            {
              "x": 4.875,
              "y": 0.18338235332659836
            },
            {
              "x": 5.0625,
              "y": 0.18255050645844317
            },
            {
              "x": 5.25,
              "y": 0.18167342321919877
            },
            {
              "x": 5.4375,
              "y": 0.18075930856531452
            },
            {
              "x": 5.625,
              "y": 0.17981672530367465
            },
            {
              "x": 5.8125,
              "y": 0.1788545153538088
            },
            {
              "x": 6.0,
              "y": 0.17788171828571353
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": true,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 1.116
      }
    },
    {
      "id": "layer_green",
      "name": "Green Chromogenic",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 533.8,
            "tolerance_nm": 65.2,
            "softness": 0.36,
            "sensitivity_curve": {
              "points": [
                {
                  "x": 0.0,
                  "y": 1.0
                },
                {
                  "x": 0.19365079365079402,
                  "y": 0.406349206349206
                },
                {
                  "x": 1.0,
                  "y": 1.0
                }
              ]
            }
          }
        ],
        "stray_light_tolerance": 0.001,
        "stray_light_permeability": 1.0,
        "absorption": 0.465,
        "inhibition_tolerance": 0.568,
        "inhibition_self": 0.148,
        "v_dir_enabled": false,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.217,
        "inhibition_cross": 0.0,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -6.0
            },
            {
              "x": -5.8125,
              "y": -5.8125
            },
            {
              "x": -5.625,
              "y": -5.625
            },
            {
              "x": -5.4375,
              "y": -5.4375
            },
            {
              "x": -5.25,
              "y": -5.25
            },
            {
              "x": -5.0625,
              "y": -5.0625
            },
            {
              "x": -4.875,
              "y": -4.875
            },
            {
              "x": -4.6875,
              "y": -4.6875
            },
            {
              "x": -4.5,
              "y": -4.5
            },
            {
              "x": -4.3125,
              "y": -4.3125
            },
            {
              "x": -4.125,
              "y": -4.125
            },
            {
              "x": -3.9375,
              "y": -3.9375266816649823
            },
            {
              "x": -3.75,
              "y": -3.7502302452253975
            },
            {
              "x": -3.5625,
              "y": -3.5631318761875246
            },
            {
              "x": -3.375,
              "y": -3.3762268042330015
            },
            {
              "x": -3.1875,
              "y": -3.189507963183051
            },
            {
              "x": -3.0,
              "y": -3.002966074926085
            },
            {
              "x": -2.8125,
              "y": -2.8165897596172385
            },
            {
              "x": -2.625,
              "y": -2.6303656708409644
            },
            {
              "x": -2.4375,
              "y": -2.444278654131311
            },
            {
              "x": -2.25,
              "y": -2.258311926967077
            },
            {
              "x": -2.0625,
              "y": -2.072447278103975
            },
            {
              "x": -1.875,
              "y": -1.8866652838762648
            },
            {
              "x": -1.6875,
              "y": -1.7009455388987627
            },
            {
              "x": -1.5,
              "y": -1.5152668984290902
            },
            {
              "x": -1.3125,
              "y": -1.329607729511541
            },
            {
              "x": -1.125,
              "y": -1.1439461679196365
            },
            {
              "x": -0.9375,
              "y": -0.9582603778455703
            },
            {
              "x": -0.75,
              "y": -0.7725288112521117
            },
            {
              "x": -0.5625,
              "y": -0.5867304638065544
            },
            {
              "x": -0.375,
              "y": -0.40084512435688524
            },
            {
              "x": -0.1875,
              "y": -0.21485361498705613
            },
            {
              "x": 0.0,
              "y": -0.028738018800132447
            },
            {
              "x": 0.1875,
              "y": 0.15751810727614546
            },
            {
              "x": 0.375,
              "y": 0.34392953718895714
            },
            {
              "x": 0.5625,
              "y": 0.5305092002848085
            },
            {
              "x": 0.75,
              "y": 0.7172680277429372
            },
            {
              "x": 0.9375,
              "y": 0.9042148227416845
            },
            {
              "x": 1.125,
              "y": 1.0913561558999147
            },
            {
              "x": 1.3125,
              "y": 1.278696287235363
            },
            {
              "x": 1.5,
              "y": 1.466187437400208
            },
            {
              "x": 1.6875,
              "y": 1.653687437400208
            },
            {
              "x": 1.875,
              "y": 1.841187437400208
            },
            {
              "x": 2.0625,
              "y": 2.028687437400208
            },
            {
              "x": 2.25,
              "y": 2.216187437400208
            },
            {
              "x": 2.4375,
              "y": 2.403687437400208
            },
            {
              "x": 2.625,
              "y": 2.591187437400208
            },
            {
              "x": 2.8125,
              "y": 2.778687437400208
            },
            {
              "x": 3.0,
              "y": 2.966220857867016
            },
            {
              "x": 3.1875,
              "y": 3.1539366836277773
            },
            {
              "x": 3.375,
              "y": 3.341850351108374
            },
            {
              "x": 3.5625,
              "y": 3.529956947028294
            },
            {
              "x": 3.75,
              "y": 3.7182492666251337
            },
            {
              "x": 3.9375,
              "y": 3.906717899228206
            },
            {
              "x": 4.125,
              "y": 4.095351340032529
            },
            {
              "x": 4.3125,
              "y": 4.2841361267456195
            },
            {
              "x": 4.5,
              "y": 4.473056999484079
            },
            {
              "x": 4.6875,
              "y": 4.6620970820208365
            },
            {
              "x": 4.875,
              "y": 4.851238082230285
            },
            {
              "x": 5.0625,
              "y": 5.040460509350577
            },
            {
              "x": 5.25,
              "y": 5.229743905482556
            },
            {
              "x": 5.4375,
              "y": 5.419067088575732
            },
            {
              "x": 5.625,
              "y": 5.608408404015273
            },
            {
              "x": 5.8125,
              "y": 5.797745981821815
            },
            {
              "x": 6.0,
              "y": 5.987057996409232
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.44312499999999977
            },
            {
              "x": -5.8125,
              "y": 0.44312499999999977
            },
            {
              "x": -5.625,
              "y": 0.44312499999999977
            },
            {
              "x": -5.4375,
              "y": 0.44312499999999977
            },
            {
              "x": -5.25,
              "y": 0.44312499999999977
            },
            {
              "x": -5.0625,
              "y": 0.44312499999999977
            },
            {
              "x": -4.875,
              "y": 0.44312499999999977
            },
            {
              "x": -4.6875,
              "y": 0.44312499999999977
            },
            {
              "x": -4.5,
              "y": 0.44313378576555285
            },
            {
              "x": -4.3125,
              "y": 0.4432147174630834
            },
            {
              "x": -4.125,
              "y": 0.4433795960059146
            },
            {
              "x": -3.9375,
              "y": 0.4436215174733671
            },
            {
              "x": -3.75,
              "y": 0.4439084334281691
            },
            {
              "x": -3.5625,
              "y": 0.444232899459565
            },
            {
              "x": -3.375,
              "y": 0.44459181565606376
            },
            {
              "x": -3.1875,
              "y": 0.44498180838985046
            },
            {
              "x": -3.0,
              "y": 0.4453992614848956
            },
            {
              "x": -2.8125,
              "y": 0.44584034899914626
            },
            {
              "x": -2.625,
              "y": 0.446301069333201
            },
            {
              "x": -2.4375,
              "y": 0.4467772803737946
            },
            {
              "x": -2.25,
              "y": 0.44726473537863964
            },
            {
              "x": -2.0625,
              "y": 0.4477591193096564
            },
            {
              "x": -1.875,
              "y": 0.44825608532424854
            },
            {
              "x": -1.6875,
              "y": 0.44875129113893686
            },
            {
              "x": -1.5,
              "y": 0.44924043498624644
            },
            {
              "x": -1.3125,
              "y": 0.4497192908940928
            },
            {
              "x": -1.125,
              "y": 0.4501837430269324
            },
            {
              "x": -0.9375,
              "y": 0.4506298188394642
            },
            {
              "x": -0.75,
              "y": 0.45105372080656037
            },
            {
              "x": -0.5625,
              "y": 0.4514518565072405
            },
            {
              "x": -0.375,
              "y": 0.45182086685571066
            },
            {
              "x": -0.1875,
              "y": 0.452157652288667
            },
            {
              "x": 0.0,
              "y": 0.4524593967350503
            },
            {
              "x": 0.1875,
              "y": 0.45272358921212397
            },
            {
              "x": 0.375,
              "y": 0.4529480429099897
            },
            {
              "x": 0.5625,
              "y": 0.4531309116453641
            },
            {
              "x": 0.75,
              "y": 0.4532707035844712
            },
            {
              "x": 0.9375,
              "y": 0.4533662921541839
            },
            {
              "x": 1.125,
              "y": 0.4534169240799626
            },
            {
              "x": 1.3125,
              "y": 0.45342241263360505
            },
            {
              "x": 1.5,
              "y": 0.45342067010192744
            },
            {
              "x": 1.6875,
              "y": 0.45342067010192744
            },
            {
              "x": 1.875,
              "y": 0.45342067010192744
            },
            {
              "x": 2.0625,
              "y": 0.45342067010192744
            },
            {
              "x": 2.25,
              "y": 0.45342067010192744
            },
            {
              "x": 2.4375,
              "y": 0.45342067010192744
            },
            {
              "x": 2.625,
              "y": 0.45342067010192744
            },
            {
              "x": 2.8125,
              "y": 0.45342067010192744
            },
            {
              "x": 3.0,
              "y": 0.4534253165133477
            },
            {
              "x": 3.1875,
              "y": 0.4534073074655176
            },
            {
              "x": 3.375,
              "y": 0.4533440335538603
            },
            {
              "x": 3.5625,
              "y": 0.45323597593637577
            },
            {
              "x": 3.75,
              "y": 0.4530839930535384
            },
            {
              "x": 3.9375,
              "y": 0.4528893146861923
            },
            {
              "x": 4.125,
              "y": 0.452653533108047
            },
            {
              "x": 4.3125,
              "y": 0.4523785913802143
            },
            {
              "x": 4.5,
              "y": 0.45206676885468444
            },
            {
              "x": 4.6875,
              "y": 0.4517206639730238
            },
            {
              "x": 4.875,
              "y": 0.4513431744657974
            },
            {
              "x": 5.0625,
              "y": 0.4509374750771695
            },
            {
              "x": 5.25,
              "y": 0.45050699295772345
            },
            {
              "x": 5.4375,
              "y": 0.4500553808866492
            },
            {
              "x": 5.625,
              "y": 0.4495864885019365
            },
            {
              "x": 5.8125,
              "y": 0.449104331733998
            },
            {
              "x": 6.0,
              "y": 0.44861306065405526
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": true,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 1.116
      }
    },
    {
      "id": "layer_red",
      "name": "Red Chromogenic",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 598.8,
            "tolerance_nm": 198.5,
            "softness": 0.36,
            "sensitivity_curve": {
              "points": [
                {
                  "x": 0.0,
                  "y": 1.0
                },
                {
                  "x": 0.13333333333333333,
                  "y": 1.5492063492063495
                },
                {
                  "x": 1.0,
                  "y": 1.0
                }
              ]
            }
          }
        ],
        "stray_light_tolerance": 0.04,
        "stray_light_permeability": 1.0,
        "absorption": 0.655,
        "inhibition_tolerance": 0.568,
        "inhibition_self": 0.23,
        "v_dir_enabled": false,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.172,
        "inhibition_cross": 0.151,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -6.0
            },
            {
              "x": -5.8125,
              "y": -5.8125
            },
            {
              "x": -5.625,
              "y": -5.625
            },
            {
              "x": -5.4375,
              "y": -5.4375
            },
            {
              "x": -5.25,
              "y": -5.25
            },
            {
              "x": -5.0625,
              "y": -5.0625
            },
            {
              "x": -4.875,
              "y": -4.875
            },
            {
              "x": -4.6875,
              "y": -4.6875
            },
            {
              "x": -4.5,
              "y": -4.5
            },
            {
              "x": -4.3125,
              "y": -4.3125
            },
            {
              "x": -4.125,
              "y": -4.125
            },
            {
              "x": -3.9375,
              "y": -3.9375282975216437
            },
            {
              "x": -3.75,
              "y": -3.750244189005945
            },
            {
              "x": -3.5625,
              "y": -3.563170142965379
            },
            {
              "x": -3.375,
              "y": -3.3763011001884147
            },
            {
              "x": -3.1875,
              "y": -3.1896295665645087
            },
            {
              "x": -3.0,
              "y": -3.0031457020944083
            },
            {
              "x": -2.8125,
              "y": -2.8168374377634326
            },
            {
              "x": -2.625,
              "y": -2.6306906188895924
            },
            {
              "x": -2.4375,
              "y": -2.4446891732439404
            },
            {
              "x": -2.25,
              "y": -2.2588153019463375
            },
            {
              "x": -2.0625,
              "y": -2.073049690869284
            },
            {
              "x": -1.875,
              "y": -1.887371740038902
            },
            {
              "x": -1.6875,
              "y": -1.7017598083083858
            },
            {
              "x": -1.5,
              "y": -1.5161914703978474
            },
            {
              "x": -1.3125,
              "y": -1.330643783247597
            },
            {
              "x": -1.125,
              "y": -1.1450935585212851
            },
            {
              "x": -0.9375,
              "y": -0.9595176380222835
            },
            {
              "x": -0.75,
              "y": -0.7738931687520892
            },
            {
              "x": -0.5625,
              "y": -0.5881978743437751
            },
            {
              "x": -0.375,
              "y": -0.40241031964657725
            },
            {
              "x": -0.1875,
              "y": -0.2165101653190488
            },
            {
              "x": 0.0,
              "y": -0.030478409406883993
            },
            {
              "x": 0.1875,
              "y": 0.15570238696389524
            },
            {
              "x": 0.375,
              "y": 0.3420478924590319
            },
            {
              "x": 0.5625,
              "y": 0.5285718194335394
            },
            {
              "x": 0.75,
              "y": 0.7152857610650275
            },
            {
              "x": 0.9375,
              "y": 0.9021990536572769
            },
            {
              "x": 1.125,
              "y": 1.0893186657495313
            },
            {
              "x": 1.3125,
              "y": 1.2766491153486
            },
            {
              "x": 1.5,
              "y": 1.4641397295624428
            },
            {
              "x": 1.6875,
              "y": 1.6516397295624428
            },
            {
              "x": 1.875,
              "y": 1.8391397295624428
            },
            {
              "x": 2.0625,
              "y": 2.0266397295624428
            },
            {
              "x": 2.25,
              "y": 2.2141397295624428
            },
            {
              "x": 2.4375,
              "y": 2.4016397295624428
            },
            {
              "x": 2.625,
              "y": 2.5891397295624428
            },
            {
              "x": 2.8125,
              "y": 2.7766397295624428
            },
            {
              "x": 3.0,
              "y": 2.964175173991546
            },
            {
              "x": 3.1875,
              "y": 3.151904070281955
            },
            {
              "x": 3.375,
              "y": 3.3398427896981966
            },
            {
              "x": 3.5625,
              "y": 3.5279861214087243
            },
            {
              "x": 3.75,
              "y": 3.716326424326665
            },
            {
              "x": 3.9375,
              "y": 3.904853717865813
            },
            {
              "x": 4.125,
              "y": 4.093555800483717
            },
            {
              "x": 4.3125,
              "y": 4.282418394603876
            },
            {
              "x": 4.5,
              "y": 4.471425316195759
            },
            {
              "x": 4.6875,
              "y": 4.660558666998475
            },
            {
              "x": 4.875,
              "y": 4.849799047104988
            },
            {
              "x": 5.0625,
              "y": 5.039125785381934
            },
            {
              "x": 5.25,
              "y": 5.228517184988258
            },
            {
              "x": 5.4375,
              "y": 5.417950781076561
            },
            {
              "x": 5.625,
              "y": 5.60740360761634
            },
            {
              "x": 5.8125,
              "y": 5.79685247016996
            },
            {
              "x": 6.0,
              "y": 5.986274221381504
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.7599999999999998
            },
            {
              "x": -5.8125,
              "y": 0.7599999999999998
            },
            {
              "x": -5.625,
              "y": 0.7599999999999998
            },
            {
              "x": -5.4375,
              "y": 0.7599999999999998
            },
            {
              "x": -5.25,
              "y": 0.7599999999999998
            },
            {
              "x": -5.0625,
              "y": 0.7599999999999998
            },
            {
              "x": -4.875,
              "y": 0.7599999999999998
            },
            {
              "x": -4.6875,
              "y": 0.7599999999999998
            },
            {
              "x": -4.5,
              "y": 0.7600132904376566
            },
            {
              "x": -4.3125,
              "y": 0.7601357177519279
            },
            {
              "x": -4.125,
              "y": 0.7603851334666079
            },
            {
              "x": -3.9375,
              "y": 0.7607518325549576
            },
            {
              "x": -3.75,
              "y": 0.7611914929701595
            },
            {
              "x": -3.5625,
              "y": 0.7616934399084982
            },
            {
              "x": -3.375,
              "y": 0.7622528519903764
            },
            {
              "x": -3.1875,
              "y": 0.7628644302165841
            },
            {
              "x": -3.0,
              "y": 0.7635224474406366
            },
            {
              "x": -2.8125,
              "y": 0.7642208010101197
            },
            {
              "x": -2.625,
              "y": 0.7649530681057661
            },
            {
              "x": -2.4375,
              "y": 0.7657125632925801
            },
            {
              "x": -2.25,
              "y": 0.7664923977869771
            },
            {
              "x": -2.0625,
              "y": 0.7672855399375706
            },
            {
              "x": -1.875,
              "y": 0.7680848764148482
            },
            {
              "x": -1.6875,
              "y": 0.7688832736064455
            },
            {
              "x": -1.5,
              "y": 0.7696736387199419
            },
            {
              "x": -1.3125,
              "y": 0.7704489801039149
            },
            {
              "x": -1.125,
              "y": 0.7712024663102419
            },
            {
              "x": -0.9375,
              "y": 0.7719274834361638
            },
            {
              "x": -0.75,
              "y": 0.7726176903032393
            },
            {
              "x": -0.5625,
              "y": 0.7732670710517873
            },
            {
              "x": -0.375,
              "y": 0.7738699847535644
            },
            {
              "x": -0.1875,
              "y": 0.7744212116720102
            },
            {
              "x": 0.0,
              "y": 0.774915995828195
            },
            {
              "x": 0.1875,
              "y": 0.77535008356138
            },
            {
              "x": 0.375,
              "y": 0.7757197578056401
            },
            {
              "x": 0.5625,
              "y": 0.7760218678380408
            },
            {
              "x": 0.75,
              "y": 0.7762538542891768
            },
            {
              "x": 0.9375,
              "y": 0.7764137692432445
            },
            {
              "x": 1.125,
              "y": 0.7765002912919936
            },
            {
              "x": 1.3125,
              "y": 0.7765130200258588
            },
            {
              "x": 1.5,
              "y": 0.7765106290699366
            },
            {
              "x": 1.6875,
              "y": 0.7765106290699366
            },
            {
              "x": 1.875,
              "y": 0.7765106290699366
            },
            {
              "x": 2.0625,
              "y": 0.7765106290699366
            },
            {
              "x": 2.25,
              "y": 0.7765106290699366
            },
            {
              "x": 2.4375,
              "y": 0.7765106290699366
            },
            {
              "x": 2.625,
              "y": 0.7765106290699366
            },
            {
              "x": 2.8125,
              "y": 0.7765106290699366
            },
            {
              "x": 3.0,
              "y": 0.7765167325403395
            },
            {
              "x": 3.1875,
              "y": 0.7764835145470501
            },
            {
              "x": 3.375,
              "y": 0.7763763459356325
            },
            {
              "x": 3.5625,
              "y": 0.7761960905926522
            },
            {
              "x": 3.75,
              "y": 0.7759442465700566
            },
            {
              "x": 3.9375,
              "y": 0.775622934727251
            },
            {
              "x": 4.125,
              "y": 0.7752348822527311
            },
            {
              "x": 4.3125,
              "y": 0.7747834011737926
            },
            {
              "x": 4.5,
              "y": 0.7742723620004552
            },
            {
              "x": 4.6875,
              "y": 0.773706162686693
            },
            {
              "x": 4.875,
              "y": 0.7730896931281723
            },
            {
              "x": 5.0625,
              "y": 0.772428295450676
            },
            {
              "x": 5.25,
              "y": 0.7717277203770374
            },
            {
              "x": 5.4375,
              "y": 0.7709940799924762
            },
            {
              "x": 5.625,
              "y": 0.7702337972584772
            },
            {
              "x": 5.8125,
              "y": 0.7694535526535555
            },
            {
              "x": 6.0,
              "y": 0.7686602283451809
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": true,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 1.116
      }
    }
  ]
}''';
  static const String _builtinGoldLeafJson = r'''{
  "format": "photon_meteor_preset",
  "version": 1,
  "id": "pm_1797660898509",
  "name": "金箔2",
  "created_at_ms": 1797660898509,
  "preset_kind": "imaging",
  "input_luma_curve": {
    "points": [
      {
        "x": -6.0,
        "y": -6.0
      },
      {
        "x": -3.333333333333329,
        "y": -2.8571428571428577
      },
      {
        "x": 0.09523809523810023,
        "y": 0.5523809523809504
      },
      {
        "x": 0.6476190476190311,
        "y": 1.8857142857142817
      },
      {
        "x": 2.5904761904761866,
        "y": 4.876190476190475
      },
      {
        "x": 6.0,
        "y": 6.0
      }
    ]
  },
  "dynamic_range_stops": 10.020634920634931,
  "layers": [
    {
      "id": "layer_blue",
      "name": "Blue Chromogenic",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 452.8998398136016,
            "tolerance_nm": 138.8,
            "softness": 0.36,
            "sensitivity_curve": {
              "points": [
                {
                  "x": 0.0,
                  "y": 1.0
                },
                {
                  "x": 0.8777777777777774,
                  "y": 0.2952380952380953
                },
                {
                  "x": 1.0,
                  "y": 1.0
                }
              ]
            }
          }
        ],
        "stray_light_tolerance": 0.192,
        "stray_light_permeability": 1.0,
        "absorption": 0.525,
        "inhibition_tolerance": 0.522,
        "inhibition_self": 0.0,
        "v_dir_enabled": false,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.23009313941530846,
        "inhibition_cross": 0.0,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.17777777777777742,
              "y": 1.1650793650793645
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -6.0
            },
            {
              "x": 0.5904761904761857,
              "y": 0.17142857142857082
            },
            {
              "x": 6.0,
              "y": 6.0
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.10397277619499766
            },
            {
              "x": 0.0,
              "y": 0.10397277619499766
            },
            {
              "x": 6.0,
              "y": 0.10397277619499766
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": false,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 1.024
      }
    },
    {
      "id": "layer_red",
      "name": "Red Chromogenic",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 643.2,
            "tolerance_nm": 69.2,
            "softness": 0.36,
            "sensitivity_curve": {
              "points": [
                {
                  "x": 0.0,
                  "y": 1.0
                },
                {
                  "x": 0.16507936507936435,
                  "y": 0.3396825396825405
                },
                {
                  "x": 1.0,
                  "y": 1.0
                }
              ]
            }
          }
        ],
        "stray_light_tolerance": 0.3231808479142306,
        "stray_light_permeability": 1.0,
        "absorption": 0.458,
        "inhibition_tolerance": 0.522,
        "inhibition_self": 0.3099045493987841,
        "v_dir_enabled": false,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.0,
        "inhibition_cross": 0.0,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -6.0
            },
            {
              "x": 0.0,
              "y": 0.0
            },
            {
              "x": 6.0,
              "y": 6.0
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.82
            },
            {
              "x": 0.0,
              "y": 0.82
            },
            {
              "x": 6.0,
              "y": 0.82
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": false,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 1.024
      }
    },
    {
      "id": "layer_green",
      "name": "Green Chromogenic",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 554.4,
            "tolerance_nm": 103.9,
            "softness": 0.36,
            "sensitivity_curve": {
              "points": [
                {
                  "x": 0.0,
                  "y": 1.0
                },
                {
                  "x": 0.17142857142857035,
                  "y": 0.2539682539682526
                },
                {
                  "x": 1.0,
                  "y": 1.0
                }
              ]
            }
          }
        ],
        "stray_light_tolerance": 0.09,
        "stray_light_permeability": 1.0,
        "absorption": 0.5300190901202418,
        "inhibition_tolerance": 0.522,
        "inhibition_self": 0.6470806991446635,
        "v_dir_enabled": false,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.0,
        "inhibition_cross": 0.7526199500514169,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.5,
              "y": 1.0
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -5.9049726324481595
            },
            {
              "x": -5.25,
              "y": -5.082134590916493
            },
            {
              "x": -4.78125,
              "y": -4.584348308858817
            },
            {
              "x": -4.40625,
              "y": -4.201205995146252
            },
            {
              "x": -3.46875,
              "y": -3.263844551333887
            },
            {
              "x": -3.09375,
              "y": -2.8979036420040623
            },
            {
              "x": -2.71875,
              "y": -2.545513919583123
            },
            {
              "x": -1.3125,
              "y": -1.2737710013940289
            },
            {
              "x": -1.03125,
              "y": -1.012674764276933
            },
            {
              "x": -0.75,
              "y": -0.7428113232074077
            },
            {
              "x": -0.46875,
              "y": -0.46019823737425086
            },
            {
              "x": 0.46875,
              "y": 0.5078215165513096
            },
            {
              "x": 1.21875,
              "y": 1.2604536634587356
            },
            {
              "x": 1.6875,
              "y": 1.7224089802671263
            },
            {
              "x": 2.4375,
              "y": 2.4461428550154287
            },
            {
              "x": 2.8125,
              "y": 2.8132132554022324
            },
            {
              "x": 6.0,
              "y": 6.0
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.5224696356275303
            },
            {
              "x": 0.0,
              "y": 0.5224696356275303
            },
            {
              "x": 6.0,
              "y": 0.5224696356275303
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": false,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 1.024
      }
    },
    {
      "id": "spec_scatter_kp_green",
      "name": "Optical Scatter Veil",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "filter",
        "filter_curve": {
          "points": [
            {
              "x": 380.0,
              "y": 0.0
            },
            {
              "x": 580.0,
              "y": 0.0
            },
            {
              "x": 780.0,
              "y": 0.0
            }
          ]
        },
        "scattering": 0.10101010768235962,
        "scattering_threshold": 0.5,
        "reflection": 0.0
      }
    },
    {
      "id": "ch_1797659511518877",
      "name": "显色层 5",
      "visible": true,
      "collapsed": true,
      "kind": {
        "type": "chromogenic",
        "sources": [
          {
            "wavelength_nm": 587.2596475899229,
            "tolerance_nm": 69.67001601864035,
            "softness": 0.42
          }
        ],
        "stray_light_tolerance": 0.5269122769033155,
        "stray_light_permeability": 1.0,
        "absorption": 1.0,
        "inhibition_tolerance": 0.5,
        "inhibition_self": 0.0,
        "v_dir_enabled": true,
        "v_dir_strength": 0.12,
        "v_dir_tolerance": 0.35,
        "inhibition_adjacent": 0.12,
        "inhibition_cross": 0.12,
        "texture_activation_curve": {
          "points": [
            {
              "x": 0.0,
              "y": 1.0
            },
            {
              "x": 0.3444444444444441,
              "y": 0.7714285714285714
            },
            {
              "x": 0.6920634920634928,
              "y": 0.2666666666666666
            },
            {
              "x": 1.0,
              "y": 1.0
            }
          ]
        },
        "texture_activation_enabled": true,
        "curve_a": {
          "points": [
            {
              "x": -6.0,
              "y": -6.0
            },
            {
              "x": -0.5904761904761866,
              "y": 1.1047619047619035
            },
            {
              "x": 0.285714285714298,
              "y": 2.514285714285716
            },
            {
              "x": 6.0,
              "y": 6.0
            }
          ]
        },
        "curve_b": {
          "points": [
            {
              "x": -6.0,
              "y": 0.45
            },
            {
              "x": 0.0,
              "y": 0.45
            },
            {
              "x": 6.0,
              "y": 0.45
            }
          ]
        },
        "curve_a_enabled": true,
        "curve_b_enabled": false,
        "curve_b_version": 2,
        "output_softness": 0.04,
        "gain": 2.0874869292436387
      }
    }
  ]
}''';
  static const String _builtinFilmJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1798091944733","name":"胶片2","created_at_ms":1798091944733,"preset_kind":"style","spectral_init_config":{"scattering":0.06257466903006731,"keypoints":[{"id":"kp_blue","wavelength_nm":442.0,"tolerance":1.180712556427361,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.819047619047619,"y":1.4507936507936503},{"x":1.0,"y":1.0}]}},{"id":"kp_green","wavelength_nm":536.4102564102564,"tolerance":0.78,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5571428571428572,"y":1.3555555555555554},{"x":1.0,"y":1.0}]}},{"id":"kp_red","wavelength_nm":620.0,"tolerance":0.72,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.22857142857142804,"y":0.5523809523809524},{"x":1.0,"y":1.0}]},"scatter_above":true}],"style_cards":[{"id":"film_card_blue","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":494.7705554106615,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.65,"luma_ev":-3.905087765728173,"luma_range_left":1.4252150347590449,"luma_range_right":1.4252150347590449,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.030225639212914393,"vividness_color_bias":0.35,"fade":0.027,"fade_color_bias":0.35,"enhance":0.05184399670083773,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"film_card_green","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":546.0,"wavelength_tol_left":34.0,"wavelength_tol_right":34.0,"wavelength_asym":false,"wavelength_softness":0.65,"luma_ev":-0.3922705314009678,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.85,"purify_strength":0.0,"vividness":0.11270472487333516,"vividness_color_bias":0.35,"fade":0.027,"fade_color_bias":0.35,"enhance":0.009426181218333385,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"film_card_red","order_index":2,"collapsed":true,"enabled":true,"wavelength_nm":616.2295275126663,"wavelength_tol_left":34.0,"wavelength_tol_right":40.0,"wavelength_asym":false,"wavelength_softness":0.65,"luma_ev":0.8,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.85,"purify_strength":0.0,"vividness":0.049487451396253095,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.515660623809522,"y":-4.088527952380955},{"x":-0.7552708785714284,"y":-1.4552584685714276},{"x":0.3428571428571434,"y":0.666666666666667},{"x":3.147619,"y":4.634352},{"x":6.0,"y":5.85}]},"dynamic_range_stops":12.0,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.0,"tolerance_nm":138.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.819047619047619,"y":1.4507936507936503},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.497,"inhibition_tolerance":0.537,"inhibition_self":0.047,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.222,"inhibition_cross":0.196,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.995984735716924},{"x":-5.8125,"y":-5.804625612180382},{"x":-5.625,"y":-5.612331491092892},{"x":-5.4375,"y":-5.419436921236681},{"x":-5.25,"y":-5.226318352589361},{"x":-5.0625,"y":-5.033367866465636},{"x":-4.875,"y":-4.840965814855364},{"x":-4.6875,"y":-4.649454278270638},{"x":-4.5,"y":-4.459113194296428},{"x":-4.3125,"y":-4.2701408226692825},{"x":-4.125,"y":-4.082453987522023},{"x":-3.9375,"y":-3.8949539875220234},{"x":-3.75,"y":-3.7074539875220234},{"x":-3.5625,"y":-3.5199718950078025},{"x":-3.375,"y":-3.3334420305786434},{"x":-3.1875,"y":-3.1483277144025186},{"x":-3.0,"y":-2.964462465991451},{"x":-2.8125,"y":-2.781592640997376},{"x":-2.625,"y":-2.5993951313090307},{"x":-2.4375,"y":-2.4174999125477705},{"x":-2.25,"y":-2.2355158655274376},{"x":-2.0625,"y":-2.053058069775956},{"x":-1.875,"y":-1.8697746644912507},{"x":-1.6875,"y":-1.6863448537217347},{"x":-1.5,"y":-1.5034030305493669},{"x":-1.3125,"y":-1.3203757740193063},{"x":-1.125,"y":-1.1375301267154472},{"x":-0.9375,"y":-0.9543743299376073},{"x":-0.75,"y":-0.770106087696852},{"x":-0.5625,"y":-0.5841285526186787},{"x":-0.375,"y":-0.3967015121114812},{"x":-0.1875,"y":-0.2089941384771415},{"x":0.0,"y":-0.01962521466777332},{"x":0.1875,"y":0.17136419340292025},{"x":0.375,"y":0.36332965499454617},{"x":0.5625,"y":0.5554464798841817},{"x":0.75,"y":0.7468620237775464},{"x":0.9375,"y":0.9368531563330117},{"x":1.125,"y":1.125},{"x":1.3125,"y":1.3125},{"x":1.5,"y":1.5},{"x":1.6875,"y":1.6875},{"x":1.875,"y":1.875},{"x":2.0625,"y":2.0625},{"x":2.25,"y":2.25},{"x":2.4375,"y":2.4375},{"x":2.625,"y":2.625},{"x":2.8125,"y":2.8125},{"x":3.0,"y":3.0},{"x":3.1875,"y":3.1875},{"x":3.375,"y":3.375},{"x":3.5625,"y":3.5625},{"x":3.75,"y":3.75},{"x":3.9375,"y":3.9375},{"x":4.125,"y":4.125},{"x":4.3125,"y":4.3125},{"x":4.5,"y":4.5},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.15},{"x":0.0,"y":0.15},{"x":6.0,"y":0.15}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.067}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":536.4,"tolerance_nm":97.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5571428571428572,"y":1.3555555555555554},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.575,"inhibition_tolerance":0.537,"inhibition_self":0.035,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.267,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.996572718480703},{"x":-5.8125,"y":-5.805778712944575},{"x":-5.625,"y":-5.614186627979287},{"x":-5.4375,"y":-5.422082022088046},{"x":-5.25,"y":-5.229786219089219},{"x":-5.0625,"y":-5.037633885134076},{"x":-4.875,"y":-4.845949674654746},{"x":-4.6875,"y":-4.655025574961293},{"x":-4.5,"y":-4.46510053045286},{"x":-4.3125,"y":-4.27634376832925},{"x":-4.125,"y":-4.088684292737554},{"x":-3.9375,"y":-3.9011842927375544},{"x":-3.75,"y":-3.7136842927375544},{"x":-3.5625,"y":-3.526199577907033},{"x":-3.375,"y":-3.33952764985417},{"x":-3.1875,"y":-3.1540639815882763},{"x":-3.0,"y":-2.969666471504193},{"x":-2.8125,"y":-2.78611861814017},{"x":-2.625,"y":-2.6031446283278386},{"x":-2.4375,"y":-2.4204286629031464},{"x":-2.25,"y":-2.23763687695227},{"x":-2.0625,"y":-2.0544407165551344},{"x":-1.875,"y":-1.8705398463068184},{"x":-1.6875,"y":-1.685262204057465},{"x":-1.5,"y":-1.4980555961084387},{"x":-1.3125,"y":-1.3090946504873677},{"x":-1.125,"y":-1.1195821882650427},{"x":-0.9375,"y":-0.9302038293521163},{"x":-0.75,"y":-0.7413064727642544},{"x":-0.5625,"y":-0.5531481850623938},{"x":-0.375,"y":-0.36561663862992283},{"x":-0.1875,"y":-0.17820630343022062},{"x":0.0,"y":0.008485605991281646},{"x":0.1875,"y":0.1944768458308475},{"x":0.375,"y":0.3800460568801431},{"x":0.5625,"y":0.5655498210372546},{"x":0.75,"y":0.7513568070609427},{"x":0.9375,"y":0.9377796840997124},{"x":1.125,"y":1.125},{"x":1.3125,"y":1.3125},{"x":1.5,"y":1.5},{"x":1.6875,"y":1.6875},{"x":1.875,"y":1.875},{"x":2.0625,"y":2.0625},{"x":2.25,"y":2.25},{"x":2.4375,"y":2.4375},{"x":2.625,"y":2.625},{"x":2.8125,"y":2.8125},{"x":3.0,"y":3.0},{"x":3.1875,"y":3.1875},{"x":3.375,"y":3.375},{"x":3.5625,"y":3.5625},{"x":3.75,"y":3.75},{"x":3.9375,"y":3.9375},{"x":4.125,"y":4.125},{"x":4.3125,"y":4.3125},{"x":4.5,"y":4.5},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.4516194331983803},{"x":0.0,"y":0.4516194331983803},{"x":6.0,"y":0.4516194331983803}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.067}},{"id":"spec_scatter_kp_red","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.06257466903006731,"scattering_threshold":0.5,"reflection":0.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":620.0,"tolerance_nm":90.9,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.22857142857142804,"y":0.5523809523809524},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.535,"inhibition_tolerance":0.537,"inhibition_self":0.053,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.205,"inhibition_cross":0.228,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.831623941477864},{"x":-5.625,"y":-5.655767067675757},{"x":-5.4375,"y":-5.481368459249512},{"x":-5.25,"y":-5.307513860068229},{"x":-5.0625,"y":-5.133251051332335},{"x":-4.875,"y":-4.9576563003832845},{"x":-4.6875,"y":-4.779898821661127},{"x":-4.5,"y":-4.599298751522484},{"x":-4.3125,"y":-4.415374591254565},{"x":-4.125,"y":-4.228328343914969},{"x":-3.9375,"y":-4.040828343914969},{"x":-3.75,"y":-3.853328343914969},{"x":-3.5625,"y":-3.6657848533328554},{"x":-3.375,"y":-3.4759287570486292},{"x":-3.1875,"y":-3.2826348237451657},{"x":-3.0,"y":-3.0863073722320276},{"x":-2.8125,"y":-2.887562409718882},{"x":-2.625,"y":-2.687184644903388},{"x":-2.4375,"y":-2.486072728540968},{"x":-2.25,"y":-2.2851765427809783},{"x":-2.0625,"y":-2.0854309154157784},{"x":-1.875,"y":-1.8876903846699766},{"x":-1.6875,"y":-1.6935361035670202},{"x":-1.5,"y":-1.5042499815021197},{"x":-1.3125,"y":-1.3195107748203077},{"x":-1.125,"y":-1.136153938223288},{"x":-0.9375,"y":-0.9525210159847322},{"x":-0.75,"y":-0.7678978285835072},{"x":-0.5625,"y":-0.5817530806149367},{"x":-0.375,"y":-0.3943180269394234},{"x":-0.1875,"y":-0.20663342922871455},{"x":0.0,"y":-0.017469770018626457},{"x":0.1875,"y":0.17313639506176154},{"x":0.375,"y":0.3646114133407114},{"x":0.5625,"y":0.5562211706301767},{"x":0.75,"y":0.7472066688768403},{"x":0.9375,"y":0.936924199414295},{"x":1.125,"y":1.125},{"x":1.3125,"y":1.3125},{"x":1.5,"y":1.5},{"x":1.6875,"y":1.6875},{"x":1.875,"y":1.875},{"x":2.0625,"y":2.0625},{"x":2.25,"y":2.25},{"x":2.4375,"y":2.4375},{"x":2.625,"y":2.625},{"x":2.8125,"y":2.8125},{"x":3.0,"y":3.0},{"x":3.1875,"y":3.1875},{"x":3.375,"y":3.375},{"x":3.5625,"y":3.5625},{"x":3.75,"y":3.75},{"x":3.9375,"y":3.9375},{"x":4.125,"y":4.125},{"x":4.3125,"y":4.3125},{"x":4.5,"y":4.5},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.067}}]}''';
  static const String _builtinTomatoSoupJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797147879244","name":"番茄汤1","created_at_ms":1797147879244,"preset_kind":"style","spectral_init_config":{"scattering":0.07572199607641616,"keypoints":[{"id":"kp_blue","wavelength_nm":459.0971492305755,"tolerance":0.5296892653137377,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.24952963387996063},{"x":0.42225022206572504,"y":1.1528006099186603},{"x":1.0,"y":1.6631205366208217}]}},{"id":"kp_green","wavelength_nm":529.9832080191516,"tolerance":1.0573929978127383,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.2103777583713553},{"x":0.7024451993006134,"y":1.7494860649485275},{"x":0.996414323874508,"y":1.0061513964436064}]}},{"id":"kp_red","wavelength_nm":626.8195765951889,"tolerance":0.5121595185917218,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":0.051454668395819025},{"x":0.2486010497026043,"y":0.9559559237232408},{"x":1.0,"y":1.2854247949833588}]}}],"style_cards":[{"id":"style_0_1797029809766733","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":606.1606930376922,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.25,"luma_range_left":2.083618818344919,"luma_range_right":2.083618818344919,"luma_asym":false,"luma_softness":1.0,"purify_strength":0.0007604827413559629,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.1581804102019886,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.38412698412698393,"y":1.2126984126984124},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797030118406440","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":480.1756494686316,"wavelength_tol_left":43.25514457206452,"wavelength_tol_right":43.25514457206452,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.25,"luma_range_left":1.806514117839109,"luma_range_right":1.806514117839109,"luma_asym":false,"luma_softness":1.0,"purify_strength":0.0,"vividness":0.3532901162313387,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":-0.03954510255049681,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.276190476190476}]},"texture_control_enabled":true},{"id":"style_2_1797030249940634","order_index":2,"collapsed":true,"enabled":true,"wavelength_nm":610.1067395126838,"wavelength_tol_left":19.03783265478239,"wavelength_tol_right":19.03783265478239,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.22,"luma_range_left":4.143684579061353,"luma_range_right":4.143684579061353,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.1212397815849243,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.030202978459132,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_3_1797030467734998","order_index":3,"collapsed":true,"enabled":true,"wavelength_nm":535.4576818401238,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.25,"luma_range_left":2.380541700669226,"luma_range_right":2.380541700669226,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":-0.03117979239558444,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.559653,"y":-4.9710813},{"x":-0.1252674,"y":0.21255407},{"x":2.0949416,"y":3.5780253},{"x":6.0,"y":6.0}]},"dynamic_range_stops":10.3362465,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":459.1,"tolerance_nm":71.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.24952963387996063},{"x":0.42225022206572504,"y":1.1528006099186605},{"x":1.0,"y":1.6631205366208217}]}}],"stray_light_tolerance":0.039,"stray_light_permeability":1.0,"absorption":0.548,"inhibition_tolerance":0.587,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.352,"inhibition_cross":0.47,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.276190476190476}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.8750529206650646},{"x":-1.6875,"y":-1.6890618567292832},{"x":-1.5,"y":-1.5051220760353343},{"x":-1.3125,"y":-1.323162562082501},{"x":-1.125,"y":-1.143072797540945},{"x":-0.9375,"y":-0.964704968765913},{"x":-0.75,"y":-0.7878769142699804},{"x":-0.5625,"y":-0.6123757583394924},{"x":-0.375,"y":-0.43796215731462984},{"x":-0.1875,"y":-0.26437507383159237},{"x":0.0,"y":-0.09133698379400566},{"x":0.1875,"y":0.0814405877910814},{"x":0.375,"y":0.2542513125371871},{"x":0.5625,"y":0.42738820074421924},{"x":0.75,"y":0.60113775665567},{"x":0.9375,"y":0.7757742634935918},{"x":1.125,"y":0.9515543122690546},{"x":1.3125,"y":1.1287116835031428},{"x":1.5,"y":1.3074526839539606},{"x":1.6875,"y":1.4879520313690104},{"x":1.875,"y":1.6703493693507172},{"x":2.0625,"y":1.8547464818538684},{"x":2.25,"y":2.0412052628780195},{"x":2.4375,"y":2.2297464818538684},{"x":2.625,"y":2.420349369350717},{"x":2.8125,"y":2.6129520313690104},{"x":3.0,"y":2.8074526839539606},{"x":3.1875,"y":3.003711683503143},{"x":3.375,"y":3.201554312269055},{"x":3.5625,"y":3.400774263493592},{"x":3.75,"y":3.60113775665567},{"x":3.9375,"y":3.802388200744219},{"x":4.125,"y":4.004251312537187},{"x":4.3125,"y":4.206440587791081},{"x":4.5,"y":4.4086630162059945},{"x":4.6875,"y":4.610624926168407},{"x":4.875,"y":4.8120378426853705},{"x":5.0625,"y":5.012624241660507},{"x":5.25,"y":5.21212308573002},{"x":5.4375,"y":5.410295031234087},{"x":5.625,"y":5.606927202459055},{"x":5.8125,"y":5.801837437917499},{"x":6.0,"y":5.9948779239646655}]},"curve_b":{"points":[{"x":-6.0,"y":0.20576086956521755},{"x":-5.8125,"y":0.20576086956521755},{"x":-5.625,"y":0.20576086956521755},{"x":-5.4375,"y":0.20576086956521755},{"x":-5.25,"y":0.20576086956521755},{"x":-5.0625,"y":0.20577637530234938},{"x":-4.875,"y":0.20590120957287583},{"x":-4.6875,"y":0.20615017073586972},{"x":-4.5,"y":0.2065211928843116},{"x":-4.3125,"y":0.20701119723574513},{"x":-4.125,"y":0.20761611768035104},{"x":-3.9375,"y":0.2083309345219737},{"x":-3.75,"y":0.20914971613210787},{"x":-3.5625,"y":0.2100656681712043},{"x":-3.375,"y":0.21107118996884244},{"x":-3.1875,"y":0.21215793759492807},{"x":-3.0,"y":0.2133168930985383},{"x":-2.8125,"y":0.2145384393398686},{"x":-2.625,"y":0.2158124397943113},{"x":-2.4375,"y":0.2171283226664491},{"x":-2.25,"y":0.2184751686159716},{"x":-2.0625,"y":0.2198418013675587},{"x":-1.875,"y":0.22115555294230171},{"x":-1.6875,"y":0.22215423950446822},{"x":-1.5,"y":0.22280841765728354},{"x":-1.3125,"y":0.22311173985759614},{"x":-1.125,"y":0.22283501963735008},{"x":-0.9375,"y":0.2219137972580496},{"x":-0.75,"y":0.22039304547534488},{"x":-0.5625,"y":0.21833228013623862},{"x":-0.375,"y":0.2158038646953635},{"x":-0.1875,"y":0.2128909902864835},{"x":0.0,"y":0.2096853845965576},{"x":0.1875,"y":0.20628480977697894},{"x":0.375,"y":0.2027904150517199},{"x":0.5625,"y":0.19930401340364856},{"x":0.75,"y":0.19592535364086183},{"x":0.9375,"y":0.1927494592137975},{"x":1.125,"y":0.18986410336839254},{"x":1.3125,"y":0.18734751675614048},{"x":1.5,"y":0.18533159789078502},{"x":1.6875,"y":0.18392892831796903},{"x":1.875,"y":0.1830689971205266},{"x":2.0625,"y":0.1825482081748413},{"x":2.25,"y":0.18237306349553717},{"x":2.4375,"y":0.1825482081748413},{"x":2.625,"y":0.1830689971205266},{"x":2.8125,"y":0.18392892831796903},{"x":3.0,"y":0.18533159789078502},{"x":3.1875,"y":0.18734194718804686},{"x":3.375,"y":0.18981852598883808},{"x":3.5625,"y":0.19266422209872336},{"x":3.75,"y":0.19580116409719195},{"x":3.9375,"y":0.1991419019698295},{"x":4.125,"y":0.20259172694619831},{"x":4.3125,"y":0.20605119373543346},{"x":4.5,"y":0.20941877919050822},{"x":4.6875,"y":0.2125936078368127},{"x":4.875,"y":0.21547817291423588},{"x":5.0625,"y":0.21798098164975377},{"x":5.25,"y":0.22001905539684996},{"x":5.4375,"y":0.2215202189982104},{"x":5.625,"y":0.2224251191517077},{"x":5.8125,"y":0.2226889185453107},{"x":6.0,"y":0.22237618413595106}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.276}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":530.0,"tolerance_nm":126.0,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.2103777583713553},{"x":0.7024451993006134,"y":1.7494860649485275},{"x":0.996414323874508,"y":1.0061513964436064}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.521,"inhibition_tolerance":0.587,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.476,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0223},{"x":0.08333333333333333,"y":1.0194},{"x":0.16666666666666666,"y":1.0131},{"x":0.25,"y":1.0068},{"x":0.3333333333333333,"y":1.004},{"x":0.4166666666666667,"y":0.9994},{"x":0.5,"y":1.0},{"x":0.5833333333333334,"y":1.0234},{"x":0.6666666666666666,"y":1.0569},{"x":0.75,"y":1.0982},{"x":0.8333333333333334,"y":1.1452},{"x":0.9166666666666666,"y":1.1957},{"x":1.0,"y":1.2473}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.875012391218927},{"x":-1.6875,"y":-1.6878657041845824},{"x":-1.5,"y":-1.501199319121115},{"x":-1.3125,"y":-1.3149966077226114},{"x":-1.125,"y":-1.129231692679564},{"x":-0.9375,"y":-0.9438699638594228},{"x":-0.75,"y":-0.7588687686827467},{"x":-0.5625,"y":-0.5741782629238651},{"x":-0.375,"y":-0.38974240496493445},{"x":-0.1875,"y":-0.20550007367077988},{"x":0.0,"y":-0.02138628758601969},{"x":0.1875,"y":0.1626664988651289},{"x":0.375,"y":0.34672704803195387},{"x":0.5625,"y":0.5308639674190957},{"x":0.75,"y":0.715144341157116},{"x":0.9375,"y":0.8996323918601539},{"x":1.125,"y":1.0843881995628981},{"x":1.3125,"y":1.2694665032905308},{"x":1.5,"y":1.4549156091669948},{"x":1.6875,"y":1.640776426841802},{"x":1.875,"y":1.8270816534559893},{"x":2.0625,"y":2.0138551214248426},{"x":2.25,"y":2.201111323047312},{"x":2.4375,"y":2.3888551214248426},{"x":2.625,"y":2.577081653455989},{"x":2.8125,"y":2.7657764268418017},{"x":3.0,"y":2.954915609166995},{"x":3.1875,"y":3.1444665032905306},{"x":3.375,"y":3.3343881995628983},{"x":3.5625,"y":3.5246323918601536},{"x":3.75,"y":3.715144341157116},{"x":3.9375,"y":3.9058639674190956},{"x":4.125,"y":4.096727048031954},{"x":4.3125,"y":4.2876664988651285},{"x":4.5,"y":4.47861371241398},{"x":4.6875,"y":4.6694999263292205},{"x":4.875,"y":4.8602575950350655},{"x":5.0625,"y":5.050821737076135},{"x":5.25,"y":5.241131231317254},{"x":5.4375,"y":5.431130036140577},{"x":5.625,"y":5.620768307320436},{"x":5.8125,"y":5.810003392277388},{"x":6.0,"y":5.998800680878885}]},"curve_b":{"points":[{"x":-6.0,"y":0.4312499999999999},{"x":-5.8125,"y":0.4312499999999999},{"x":-5.625,"y":0.4312499999999999},{"x":-5.4375,"y":0.4312499999999999},{"x":-5.25,"y":0.4312499999999999},{"x":-5.0625,"y":0.4312654876429147},{"x":-4.875,"y":0.43139017623972364},{"x":-4.6875,"y":0.43163884688074816},{"x":-4.5,"y":0.43200943606975195},{"x":-4.3125,"y":0.43249886861702347},{"x":-4.125,"y":0.433103083157637},{"x":-3.9375,"y":0.43381706585310553},{"x":-3.75,"y":0.4346348919967604},{"x":-3.5625,"y":0.4355497751776176},{"x":-3.375,"y":0.43655412359475987},{"x":-3.1875,"y":0.4376396030549323},{"x":-3.0,"y":0.43879720613059225},{"x":-2.8125,"y":0.44001732690453044},{"x":-2.625,"y":0.4412898406808239},{"x":-2.4375,"y":0.44260418800067325},{"x":-2.25,"y":0.4439494622659499},{"x":-2.0625,"y":0.4453145002433412},{"x":-1.875,"y":0.44661775466548503},{"x":-1.6875,"y":0.44756069275153587},{"x":-1.5,"y":0.4481112660532869},{"x":-1.3125,"y":0.44826311331824753},{"x":-1.125,"y":0.4477412826882001},{"x":-0.9375,"y":0.44646852006259374},{"x":-0.75,"y":0.444498775559413},{"x":-0.5625,"y":0.4419030840607425},{"x":-0.375,"y":0.43876757356616425},{"x":-0.1875,"y":0.43519109041420845},{"x":0.0,"y":0.43128250377742994},{"x":0.1875,"y":0.42715776012189277},{"x":0.375,"y":0.42293676477430386},{"x":0.5625,"y":0.41874017219128423},{"x":0.75,"y":0.41468616885865295},{"x":0.9375,"y":0.4108873329023348},{"x":1.125,"y":0.4074476524612738},{"x":1.3125,"y":0.4044598108029811},{"x":1.5,"y":0.40206794349059294},{"x":1.6875,"y":0.4003944147467362},{"x":1.875,"y":0.39936027897123516},{"x":2.0625,"y":0.3987337316787518},{"x":2.25,"y":0.39852301978572857},{"x":2.4375,"y":0.3987337316787518},{"x":2.625,"y":0.39936027897123516},{"x":2.8125,"y":0.4003944147467362},{"x":3.0,"y":0.40206794349059294},{"x":3.1875,"y":0.4044542477342221},{"x":3.375,"y":0.40740212826764566},{"x":3.5625,"y":0.41080219525359607},{"x":3.75,"y":0.4145621242363451},{"x":3.9375,"y":0.41857824993128},{"x":4.125,"y":0.4227383085252656},{"x":4.3125,"y":0.42692441669552816},{"x":4.5,"y":0.4310162094830685},{"x":4.6875,"y":0.4348940549910938},{"x":4.875,"y":0.438442261846796},{"x":5.0625,"y":0.44155219551742664},{"x":5.25,"y":0.4441252219037435},{"x":5.4375,"y":0.44607540108375154},{"x":5.625,"y":0.4473318605305625},{"x":5.8125,"y":0.4478407854117563},{"x":6.0,"y":0.44767953692120277}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.276}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":626.8,"tolerance_nm":69.3,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":0.051454668395819025},{"x":0.2486010497026043,"y":0.9559559237232407},{"x":1.0,"y":1.2854247949833588}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.511,"inhibition_tolerance":0.587,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.354,"inhibition_cross":0.339,"texture_activation_curve":{"points":[{"x":0.38412698412698393,"y":1.2126984126984124},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125},{"x":-3.9375,"y":-3.9375},{"x":-3.75,"y":-3.75},{"x":-3.5625,"y":-3.5625},{"x":-3.375,"y":-3.375},{"x":-3.1875,"y":-3.1875},{"x":-3.0,"y":-3.0},{"x":-2.8125,"y":-2.8125},{"x":-2.625,"y":-2.625},{"x":-2.4375,"y":-2.4375},{"x":-2.25,"y":-2.25},{"x":-2.0625,"y":-2.0625},{"x":-1.875,"y":-1.8749436795382617},{"x":-1.6875,"y":-1.6858378044842235},{"x":-1.5,"y":-1.4945488650413494},{"x":-1.3125,"y":-1.3011524400427201},{"x":-1.125,"y":-1.1057661468130415},{"x":-0.9375,"y":-0.9085472950292343},{"x":-0.75,"y":-0.7096897488286852},{"x":-0.5625,"y":-0.5094200597573976},{"x":-0.375,"y":-0.30799294769500035},{"x":-0.1875,"y":-0.10568621989962698},{"x":0.0,"y":0.09720477047637234},{"x":0.1875,"y":0.30037301586264437},{"x":0.375,"y":0.5035059782203609},{"x":0.5625,"y":0.7062918233092541},{"x":0.75,"y":0.9084256409158229},{"x":0.9375,"y":1.1096155269664094},{"x":1.125,"y":1.3095884062038579},{"x":1.3125,"y":1.5080954792815082},{"x":1.5,"y":1.7049171856201049},{"x":1.6875,"y":1.8998675830323912},{"x":1.875,"y":2.092798056754026},{"x":2.0625,"y":2.2836002838959404},{"x":2.25,"y":2.472208394185539},{"x":2.4375,"y":2.6586002838959404},{"x":2.625,"y":2.842798056754026},{"x":2.8125,"y":3.0248675830323912},{"x":3.0,"y":3.204917185620105},{"x":3.1875,"y":3.3830954792815082},{"x":3.375,"y":3.559588406203858},{"x":3.5625,"y":3.7346155269664094},{"x":3.75,"y":3.908425640915823},{"x":3.9375,"y":4.081291823309254},{"x":4.125,"y":4.253505978220361},{"x":4.3125,"y":4.425373015862644},{"x":4.5,"y":4.597204770476372},{"x":4.6875,"y":4.769313780100373},{"x":4.875,"y":4.942007052305},{"x":5.0625,"y":5.115579940242602},{"x":5.25,"y":5.290310251171315},{"x":5.4375,"y":5.466452704970766},{"x":5.625,"y":5.644233853186958},{"x":5.8125,"y":5.823847559957279},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.8199999999999998},{"x":-5.8125,"y":0.8199999999999998},{"x":-5.625,"y":0.8199999999999998},{"x":-5.4375,"y":0.8199999999999998},{"x":-5.25,"y":0.8199999999999998},{"x":-5.0625,"y":0.8200139398280146},{"x":-4.875,"y":0.8201261672085438},{"x":-4.6875,"y":0.8203499860289569},{"x":-4.5,"y":0.8206835390161489},{"x":-4.3125,"y":0.8211240583108701},{"x":-4.125,"y":0.8216678884357265},{"x":-3.9375,"y":0.8223105166287319},{"x":-3.75,"y":0.8230466102907004},{"x":-3.5625,"y":0.8238700612357395},{"x":-3.375,"y":0.8247740363776472},{"x":-3.1875,"y":0.825751034431609},{"x":-3.0,"y":0.8267929481606813},{"x":-2.8125,"y":0.8278911316505342},{"x":-2.625,"y":0.8290364720541936},{"x":-2.4375,"y":0.8302194652114465},{"x":-2.25,"y":0.8314302945154033},{"x":-2.0625,"y":0.8326589123717774},{"x":-1.875,"y":0.8338247663793739},{"x":-1.6875,"y":0.8346299019121739},{"x":-1.5,"y":0.8350433667054813},{"x":-1.3125,"y":0.8350562169734732},{"x":-1.125,"y":0.8343230387682496},{"x":-0.9375,"y":0.8327423181253106},{"x":-0.75,"y":0.830373897403498},{"x":-0.5625,"y":0.8272972141271908},{"x":-0.375,"y":0.8236091045974527},{"x":-0.1875,"y":0.8194211622140899},{"x":0.0,"y":0.8148567198482661},{"x":0.1875,"y":0.8100475353645105},{"x":0.375,"y":0.8051302670956155},{"x":0.5625,"y":0.8002428315222501},{"x":0.75,"y":0.7955207384579666},{"x":0.9375,"y":0.7910934996087258},{"x":1.125,"y":0.7870812044477531},{"x":1.3125,"y":0.7835913800573118},{"x":1.5,"y":0.7807748420351184},{"x":1.6875,"y":0.778759233247869},{"x":1.875,"y":0.7774744396525086},{"x":2.0625,"y":0.7766947982100776},{"x":2.25,"y":0.776432599767622},{"x":2.4375,"y":0.7766947982100776},{"x":2.625,"y":0.7774744396525086},{"x":2.8125,"y":0.778759233247869},{"x":3.0,"y":0.7807748420351184},{"x":3.1875,"y":0.7835863729544132},{"x":3.375,"y":0.787040229882858},{"x":3.5625,"y":0.7910168705059297},{"x":3.75,"y":0.7954090906939637},{"x":3.9375,"y":0.8000970915624244},{"x":4.125,"y":0.8049516443061284},{"x":4.3125,"y":0.8098375119768484},{"x":4.5,"y":0.8146170386595211},{"x":4.6875,"y":0.8191538121250383},{"x":4.875,"y":0.8233163041084384},{"x":5.0625,"y":0.8269813929287664},{"x":5.25,"y":0.8300376762145854},{"x":5.4375,"y":0.8323884869461899},{"x":5.625,"y":0.8339545337288294},{"x":5.8125,"y":0.8346760959689632},{"x":6.0,"y":0.8346547840216434}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.276}}]}''';
  static const String _builtinGlassRoomJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797830196266","name":"玻璃房2","created_at_ms":1797830196266,"preset_kind":"style","spectral_init_config":{"scattering":0.0,"keypoints":[{"id":"kp_green","wavelength_nm":536.0,"tolerance":0.9520091087054844,"kind":"sense"},{"id":"kp_red","wavelength_nm":620.0,"tolerance":0.6652075127590226,"kind":"sense"},{"id":"kp_blue","wavelength_nm":442.0,"tolerance":1.0,"kind":"sense"}],"style_cards":[{"id":"style_0_1797036360144471","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":471.424545716383,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.22,"luma_range_left":4.124559336003525,"luma_range_right":4.124559336003525,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.06758055901990172,"vividness":0.14094112262807615,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.08483563096500535,"hue_shift":-0.03879704336178963,"texture_control_curve":{"points":[{"x":0.2587301587301589,"y":1.0952380952380953},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797036417032751","order_index":1,"collapsed":false,"enabled":true,"wavelength_nm":595.6130175567833,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.22,"luma_range_left":1.70848476334399,"luma_range_right":1.70848476334399,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.17509827400859462,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0608386193084578,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.6125049182758695,"y":-4.444594302575144},{"x":-0.08490959695866263,"y":0.585706394087766},{"x":3.820950733519929,"y":5.224947167595275},{"x":6.0,"y":6.0}]},"dynamic_range_stops":12.0,"layers":[{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":536.0,"tolerance_nm":115.0,"softness":0.36}],"stray_light_tolerance":0.063,"stray_light_permeability":1.0,"absorption":0.47,"inhibition_tolerance":0.528,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.226,"inhibition_cross":0.166,"texture_activation_curve":{"points":[{"x":0.2587301587301589,"y":1.0232625839471732},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.062492225259518},{"x":-4.875,"y":-4.874865193236103},{"x":-4.6875,"y":-4.687083488319688},{"x":-4.5,"y":-4.499149469842318},{"x":-4.3125,"y":-4.311066772790969},{"x":-4.125,"y":-4.122840277363844},{"x":-3.9375,"y":-3.9344760680977835},{"x":-3.75,"y":-3.7459813829091217},{"x":-3.5625,"y":-3.557364552474765},{"x":-3.375,"y":-3.368634930461192},{"x":-3.1875,"y":-3.1798028151857274},{"x":-3.0,"y":-2.9908793633661825},{"x":-2.8125,"y":-2.80187649668123},{"x":-2.625,"y":-2.6128068019240844},{"x":-2.4375,"y":-2.423683425585728},{"x":-2.25,"y":-2.2345199637505546},{"x":-2.0625,"y":-2.0453303482265888},{"x":-1.875,"y":-1.8561287298639544},{"x":-1.6875,"y":-1.6669293600388224},{"x":-1.5,"y":-1.4777464712954362},{"x":-1.3125,"y":-1.2885941581458578},{"x":-1.125,"y":-1.0994862590257573},{"x":-0.9375,"y":-0.9104362403948941},{"x":-0.75,"y":-0.7214854742908023},{"x":-0.5625,"y":-0.5329340430274618},{"x":-0.375,"y":-0.3448528866650393},{"x":-0.1875,"y":-0.15721788400810302},{"x":0.0,"y":0.030012528161763467},{"x":0.1875,"y":0.21689493002634103},{"x":0.375,"y":0.40349780220426656},{"x":0.5625,"y":0.589897872418319},{"x":0.75,"y":0.776176105778789},{"x":0.9375,"y":0.9624135360671132},{"x":1.125,"y":1.1486871427441265},{"x":1.3125,"y":1.335065975771954},{"x":1.5,"y":1.5216855383422778},{"x":1.6875,"y":1.7086666431370012},{"x":1.875,"y":1.8960291804320335},{"x":2.0625,"y":2.0835291804320337},{"x":2.25,"y":2.2710291804320337},{"x":2.4375,"y":2.4585291804320337},{"x":2.625,"y":2.646033949007492},{"x":2.8125,"y":2.8337914451943904},{"x":3.0,"y":3.0219296553533983},{"x":3.1875,"y":3.2104095241508475},{"x":3.375,"y":3.399071246844947},{"x":3.5625,"y":3.587817182800864},{"x":3.75,"y":3.776575346033956},{"x":3.9375,"y":3.9652670222492117},{"x":4.125,"y":4.153810744739971},{"x":4.3125,"y":4.342126454326175},{"x":4.5,"y":4.530139639312717},{"x":4.6875,"y":4.717785252014301},{"x":4.875,"y":4.9050112088738},{"x":5.0625,"y":5.091781301089868},{"x":5.25,"y":5.278077371001984},{"x":5.4375,"y":5.464074852926822},{"x":5.625,"y":5.650004874696262},{"x":5.8125,"y":5.835881277827951},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.44999999999999996},{"x":-5.8125,"y":0.44999999999999996},{"x":-5.625,"y":0.44999999999999996},{"x":-5.4375,"y":0.44999999999999996},{"x":-5.25,"y":0.44999999999999996},{"x":-5.0625,"y":0.44999362235960394},{"x":-4.875,"y":0.4498894176512833},{"x":-4.6875,"y":0.44965833435544655},{"x":-4.5,"y":0.4493023078384768},{"x":-4.3125,"y":0.4488243198899058},{"x":-4.125,"y":0.44822837374936064},{"x":-3.9375,"y":0.4475194605786754},{"x":-3.75,"y":0.44670351765996275},{"x":-3.5625,"y":0.4457873786697537},{"x":-3.375,"y":0.44477871644566047},{"x":-3.1875,"y":0.4436859787249081},{"x":-3.0,"y":0.4425183173929357},{"x":-2.8125,"y":0.4412855118346197},{"x":-2.625,"y":0.43999788703007603},{"x":-2.4375,"y":0.438666227080992},{"x":-2.25,"y":0.4373016848917344},{"x":-2.0625,"y":0.43591568876166065},{"x":-1.875,"y":0.43451984667094745},{"x":-1.6875,"y":0.43312584906155704},{"x":-1.5,"y":0.4317453709275709},{"x":-1.3125,"y":0.4303899740349033},{"x":-1.125,"y":0.42907101008932025},{"x":-0.9375,"y":0.42779952566375323},{"x":-0.75,"y":0.4265861696811586},{"x":-0.5625,"y":0.4254411042277697},{"x":-0.375,"y":0.42437391944369995},{"x":-0.1875,"y":0.42339355320370187},{"x":0.0,"y":0.42250821626077273},{"x":0.1875,"y":0.4217253234795437},{"x":0.375,"y":0.42105143173538195},{"x":0.5625,"y":0.42049218499931906},{"x":0.75,"y":0.42005226706872234},{"x":0.9375,"y":0.41973536233960695},{"x":1.125,"y":0.4195441249491185},{"x":1.3125,"y":0.41948015654663395},{"x":1.5,"y":0.41948015652953874},{"x":1.6875,"y":0.41948015652953874},{"x":1.875,"y":0.41948015652953874},{"x":2.0625,"y":0.41948015652953874},{"x":2.25,"y":0.41948015652953874},{"x":2.4375,"y":0.41948015652953874},{"x":2.625,"y":0.41948015652953874},{"x":2.8125,"y":0.41948015652953874},{"x":3.0,"y":0.41948015652953874},{"x":3.1875,"y":0.41948672541052545},{"x":3.375,"y":0.41959152937915833},{"x":3.5625,"y":0.4198232053147124},{"x":3.75,"y":0.42017981288733486},{"x":3.9375,"y":0.42065836544104274},{"x":4.125,"y":0.4212548550075337},{"x":4.3125,"y":0.42196428587367873},{"x":4.5,"y":0.42278071642156734},{"x":4.6875,"y":0.4236973088906819},{"x":4.875,"y":0.4247063866454386},{"x":5.0625,"y":0.4257994984684639},{"x":5.25,"y":0.42696748934114215},{"x":5.4375,"y":0.4282005771186299},{"x":5.625,"y":0.4294884344571732},{"x":5.8125,"y":0.43082027530756783},{"x":6.0,"y":0.43218494525036455}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.049}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":620.0,"tolerance_nm":85.2,"softness":0.36}],"stray_light_tolerance":0.07,"stray_light_permeability":1.0,"absorption":0.655,"inhibition_tolerance":0.528,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.201,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.062530346851537},{"x":-4.875,"y":-4.87552618616144},{"x":-4.6875,"y":-4.689125754345878},{"x":-4.5,"y":-4.503319842312983},{"x":-4.3125,"y":-4.318094261755074},{"x":-4.125,"y":-4.1334299639784176},{"x":-3.9375,"y":-3.9493031994396484},{"x":-3.75,"y":-3.765685716652695},{"x":-3.5625,"y":-3.582544998800326},{"x":-3.375,"y":-3.3998445360686573},{"x":-3.1875,"y":-3.2175441314237583},{"x":-3.0,"y":-3.035600237269429},{"x":-2.8125,"y":-2.853966320166567},{"x":-2.625,"y":-2.672593250559535},{"x":-2.4375,"y":-2.4914297142455006},{"x":-2.25,"y":-2.3104226421406038},{"x":-2.0625,"y":-2.1295176547435903},{"x":-1.875,"y":-1.9486595175744361},{"x":-1.6875,"y":-1.7677926037735834},{"x":-1.5,"y":-1.5868613599874268},{"x":-1.3125,"y":-1.4058107716381765},{"x":-1.125,"y":-1.2245868236813686},{"x":-0.9375,"y":-1.043136952992097},{"x":-0.75,"y":-0.8612914986234418},{"x":-0.5625,"y":-0.6777963187263306},{"x":-0.375,"y":-0.49235745479271276},{"x":-0.1875,"y":-0.30507914136896286},{"x":0.0,"y":-0.11613846100208858},{"x":0.1875,"y":0.07422484384209946},{"x":0.375,"y":0.2657214546063224},{"x":0.5625,"y":0.45802780781614744},{"x":0.75,"y":0.6508029172515014},{"x":0.9375,"y":0.8437058596971643},{"x":1.125,"y":1.0364130661134394},{"x":1.3125,"y":1.2286345711380415},{"x":1.5,"y":1.419824672400242},{"x":1.6875,"y":1.6094994729985435},{"x":1.875,"y":1.7975756085456984},{"x":2.0625,"y":1.9850756085456984},{"x":2.25,"y":2.1725756085456984},{"x":2.4375,"y":2.3600756085456984},{"x":2.625,"y":2.547555622427781},{"x":2.8125,"y":2.7339764009286562},{"x":3.0,"y":2.9188015258834863},{"x":3.1875,"y":3.102192380657525},{"x":3.375,"y":3.284786563416579},{"x":3.5625,"y":3.4669832544930816},{"x":3.75,"y":3.6490848436337298},{"x":3.9375,"y":3.8314222876629027},{"x":4.125,"y":4.014338437861591},{"x":4.3125,"y":4.198170592994758},{"x":4.5,"y":4.383233133174812},{"x":4.6875,"y":4.569801087401649},{"x":4.875,"y":4.758095443716619},{"x":5.0625,"y":4.948270927571844},{"x":5.25,"y":5.140406855289667},{"x":5.4375,"y":5.33377137802122},{"x":5.625,"y":5.527399414885284},{"x":5.8125,"y":5.721236739357509},{"x":6.0,"y":5.915230275144785}]},"curve_b":{"points":[{"x":-6.0,"y":0.8199999999999998},{"x":-5.8125,"y":0.8199999999999998},{"x":-5.625,"y":0.8199999999999998},{"x":-5.4375,"y":0.8199999999999998},{"x":-5.25,"y":0.8199999999999998},{"x":-5.0625,"y":0.8199918926979022},{"x":-4.875,"y":0.8198594269271935},{"x":-4.6875,"y":0.819565672188332},{"x":-4.5,"y":0.8191130887329092},{"x":-4.3125,"y":0.81850546703311},{"x":-4.125,"y":0.8177478960357885},{"x":-3.9375,"y":0.8168467205415746},{"x":-3.75,"y":0.8158094880659665},{"x":-3.5625,"y":0.8146448856274588},{"x":-3.375,"y":0.813362666992117},{"x":-3.1875,"y":0.8119735709839373},{"x":-3.0,"y":0.8104892315451628},{"x":-2.8125,"y":0.8089220802998125},{"x":-2.625,"y":0.8072852424364743},{"x":-2.4375,"y":0.8055924267823649},{"x":-2.25,"y":0.8038578109893035},{"x":-2.0625,"y":0.8020959227931932},{"x":-1.875,"y":0.8003215183414789},{"x":-1.6875,"y":0.7985494586076176},{"x":-1.5,"y":0.7967945849276101},{"x":-1.3125,"y":0.7950715947010005},{"x":-1.125,"y":0.7933949182973699},{"x":-0.9375,"y":0.7917785981992571},{"x":-0.75,"y":0.7902361713937078},{"x":-0.5625,"y":0.7887805559974423},{"x":-0.375,"y":0.7874239430651815},{"x":-0.1875,"y":0.7861776944872538},{"x":0.0,"y":0.7850522478316098},{"x":0.1875,"y":0.7840570289272146},{"x":0.375,"y":0.7832003729209447},{"x":0.5625,"y":0.7824894544691521},{"x":0.75,"y":0.7819302276485591},{"x":0.9375,"y":0.7815273760897377},{"x":1.125,"y":0.7812842737508168},{"x":1.3125,"y":0.7812029566599419},{"x":1.5,"y":0.7812029566382102},{"x":1.6875,"y":0.7812029566382102},{"x":1.875,"y":0.7812029566382102},{"x":2.0625,"y":0.7812029566382102},{"x":2.25,"y":0.7812029566382102},{"x":2.4375,"y":0.7812029566382102},{"x":2.625,"y":0.7812029566382102},{"x":2.8125,"y":0.7812029566382102},{"x":3.0,"y":0.7812029566382102},{"x":3.1875,"y":0.781211307046715},{"x":3.375,"y":0.7813445346014194},{"x":3.5625,"y":0.7816390427081297},{"x":3.75,"y":0.782092364805655},{"x":3.9375,"y":0.7827007042355434},{"x":4.125,"y":0.7834589660398152},{"x":4.3125,"y":0.7843607996322013},{"x":4.5,"y":0.7853986519855063},{"x":4.6875,"y":0.7865638308896428},{"x":4.875,"y":0.7878465777505368},{"x":5.0625,"y":0.7892361493202025},{"x":5.25,"y":0.7907209076734794},{"x":5.4375,"y":0.79228841767786},{"x":5.625,"y":0.793925551140082},{"x":5.8125,"y":0.7956185967572318},{"x":6.0,"y":0.7973533749515058}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.049}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.0,"tolerance_nm":120.0,"softness":0.36}],"stray_light_tolerance":0.153,"stray_light_permeability":1.0,"absorption":0.565,"inhibition_tolerance":0.528,"inhibition_self":0.0,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.217,"inhibition_cross":0.197,"texture_activation_curve":{"points":[{"x":0.2587301587301589,"y":1.0952380952380953},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.062454454572475},{"x":-4.875,"y":-4.874210284676416},{"x":-4.6875,"y":-4.6850600211229265},{"x":-4.5,"y":-4.49501748518192},{"x":-4.3125,"y":-4.304103971073606},{"x":-4.125,"y":-4.112348067625356},{"x":-3.9375,"y":-3.919785418834861},{"x":-3.75,"y":-3.7264584253448985},{"x":-3.5625,"y":-3.532415889329913},{"x":-3.375,"y":-3.3377126057685627},{"x":-3.1875,"y":-3.1424089035253884},{"x":-3.0,"y":-2.946570140085145},{"x":-2.8125,"y":-2.7502661541714857},{"x":-2.625,"y":-2.553570680834417},{"x":-2.4375,"y":-2.356560733905287},{"x":-2.25,"y":-2.159315960991357},{"x":-2.0625,"y":-1.9619179764119996},{"x":-1.875,"y":-1.7644496776633134},{"x":-1.6875,"y":-1.5669945511358865},{"x":-1.5,"y":-1.3696359729004577},{"x":-1.3125,"y":-1.1724565104175295},{"x":-1.125,"y":-0.9755372310192415},{"x":-0.9375,"y":-0.7789570229551066},{"x":-0.75,"y":-0.5830216157512373},{"x":-0.5625,"y":-0.3901310591535628},{"x":-0.375,"y":-0.20083317222852376},{"x":-0.1875,"y":-0.014908492436852029},{"x":0.0,"y":0.16800157226438875},{"x":0.1875,"y":0.3483749373044893},{"x":0.375,"y":0.5267834594729132},{"x":0.5625,"y":0.703863231621956},{"x":0.75,"y":0.8802820149865043},{"x":0.9375,"y":1.056705407058572},{"x":1.125,"y":1.2337634021538493},{"x":1.3125,"y":1.4120189802966419},{"x":1.5,"y":1.5923961412709657},{"x":1.6875,"y":1.7756982200222033},{"x":1.875,"y":1.9620861310989894},{"x":2.0625,"y":2.1495861310989897},{"x":2.25,"y":2.3370861310989897},{"x":2.4375,"y":2.5245861310989897},{"x":2.625,"y":2.7121247094169973},{"x":2.8125,"y":2.9017078828660186},{"x":3.0,"y":3.0943710756657046},{"x":3.1875,"y":3.2898161991827517},{"x":3.375,"y":3.4869998321262154},{"x":3.5625,"y":3.685209969570185},{"x":3.75,"y":3.8838589572085684},{"x":3.9375,"y":4.082301860959613},{"x":4.125,"y":4.27986870049972},{"x":4.3125,"y":4.475898194971974},{"x":4.5,"y":4.669771369564018},{"x":4.6875,"y":4.8609433760391125},{"x":4.875,"y":5.048971964912815},{"x":5.0625,"y":5.23354120769896},{"x":5.25,"y":5.414479296701177},{"x":5.4375,"y":5.5931788989787545},{"x":5.625,"y":5.771481765018044},{"x":5.8125,"y":5.949470526196142},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.1499999999999999},{"x":-5.8125,"y":0.1499999999999999},{"x":-5.625,"y":0.1499999999999999},{"x":-5.4375,"y":0.1499999999999999},{"x":-5.25,"y":0.1499999999999999},{"x":-5.0625,"y":0.14999269288398098},{"x":-4.875,"y":0.14987330140905564},{"x":-4.6875,"y":0.14960854009485836},{"x":-4.5,"y":0.1492006263675565},{"x":-4.3125,"y":0.14865297658189824},{"x":-4.125,"y":0.14797017740859508},{"x":-3.9375,"y":0.14715794742008437},{"x":-3.75,"y":0.14622308919640314},{"x":-3.5625,"y":0.1451734323522904},{"x":-3.375,"y":0.14401776796268084},{"x":-3.1875,"y":0.14276577493578668},{"x":-3.0,"y":0.14142793895040717},{"x":-2.8125,"y":0.14001546463638315},{"x":-2.625,"y":0.13854018173369775},{"x":-2.4375,"y":0.13701444601616464},{"x":-2.25,"y":0.13545103580947981},{"x":-2.0625,"y":0.13386304497032375},{"x":-1.875,"y":0.13226377322283112},{"x":-1.6875,"y":0.13066661477088104},{"x":-1.5,"y":0.12908494611910193},{"x":-1.3125,"y":0.127532014042111},{"x":-1.125,"y":0.12602082464026787},{"x":-0.9375,"y":0.12456403441111874},{"x":-0.75,"y":0.12317384424883238},{"x":-0.5625,"y":0.12186189725939967},{"x":-0.375,"y":0.12063918124741546},{"x":-0.1875,"y":0.11951593669113203},{"x":0.0,"y":0.11850157097651581},{"x":0.1875,"y":0.1176045796086056},{"x":0.375,"y":0.11683247506004912},{"x":0.5625,"y":0.1161917238527217},{"x":0.75,"y":0.11568769239937948},{"x":0.9375,"y":0.11532460205893669},{"x":1.125,"y":0.1151054937817848},{"x":1.3125,"y":0.11503220264125669},{"x":1.5,"y":0.11503220262166969},{"x":1.6875,"y":0.11503220262166969},{"x":1.875,"y":0.11503220262166969},{"x":2.0625,"y":0.11503220262166969},{"x":2.25,"y":0.11503220262166969},{"x":2.4375,"y":0.11503220262166969},{"x":2.625,"y":0.11503220262166969},{"x":2.8125,"y":0.11503220262166969},{"x":3.0,"y":0.11503220262166969},{"x":3.1875,"y":0.11503972884963254},{"x":3.375,"y":0.11515980692090921},{"x":3.5625,"y":0.11542524724597936},{"x":3.75,"y":0.11583382671183107},{"x":3.9375,"y":0.11638212338802911},{"x":4.125,"y":0.11706554518603185},{"x":4.3125,"y":0.11787836831880139},{"x":4.5,"y":0.11881378523860575},{"x":4.6875,"y":0.11986396165151958},{"x":4.875,"y":0.12102010213112147},{"x":5.0625,"y":0.12227252378185494},{"x":5.25,"y":0.12361073733511518},{"x":5.4375,"y":0.12502353499885865},{"x":5.625,"y":0.1264990843249869},{"x":5.8125,"y":0.12802502730833987},{"x":6.0,"y":0.12958858388733074}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.049}}]}''';
  static const String _builtinShyJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797486236014","name":"害羞","created_at_ms":1797486236014,"preset_kind":"style","spectral_init_config":{"scattering":0.06493506922437459,"keypoints":[{"id":"kp_blue","wavelength_nm":442.3931623931622,"tolerance":1.2,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.16825396825396843,"y":2.0},{"x":1.0,"y":1.0}]},"scatter_above":true},{"id":"kp_green","wavelength_nm":517.6068376068375,"tolerance":1.2,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.796825396825397,"y":1.403174603174603},{"x":1.0,"y":1.0}]},"scatter_above":true},{"id":"kp_red","wavelength_nm":641.5384615384615,"tolerance":1.2,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8174603174603178,"y":0.4984126984126982},{"x":1.0,"y":1.0}]}}],"style_cards":[{"id":"style_0_1797482324282678","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":492.3383961632898,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-3.95,"luma_range_left":2.3266878755744127,"luma_range_right":2.3266878755744127,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.09661835748792244,"vividness":0.1979498055850116,"vividness_color_bias":0.9037881465771183,"fade":0.0,"fade_color_bias":0.35,"enhance":0.1885236243666757,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797482407232424","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":553.746698294613,"wavelength_tol_left":48.02450807116759,"wavelength_tol_right":48.02450807116759,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":0.8,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.07776599505125567,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.11782726522917458,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.19841269841269876,"y":0.853968253968254},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_2_1797482452791714","order_index":2,"collapsed":false,"enabled":true,"wavelength_nm":628.9097443148341,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-2.1534721469088174,"luma_range_left":0.974478614351356,"luma_range_right":0.974478614351356,"luma_asym":false,"luma_softness":0.959097443148344,"purify_strength":0.12254035583834127,"vividness":0.07069635913750441,"vividness_color_bias":0.7294037940379401,"fade":0.0,"fade_color_bias":0.35,"enhance":0.14610580888417468,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.209523809523809},{"x":0.2555555555555548,"y":1.0920634920634917},{"x":0.4984126984126983,"y":1.0190476190476194}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.571428571428573,"y":-5.085714285714286},{"x":-2.6285714285714286,"y":-2.3428571428571425},{"x":-0.6285714285714405,"y":5.329070518200751e-15},{"x":0.685714285714285,"y":2.114285714285714},{"x":2.3428571428571416,"y":3.885714285714288},{"x":4.3047619047619,"y":4.647619047619049},{"x":6.0,"y":6.0}]},"dynamic_range_stops":9.974603174603164,"layers":[{"id":"spec_scatter_kp_blue","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.06493506922437459,"scattering_threshold":0.5,"reflection":0.0}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.4,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.16825396825396843,"y":2.0},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.155,"stray_light_permeability":1.0,"absorption":0.412,"inhibition_tolerance":0.569,"inhibition_self":0.118,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.287,"inhibition_cross":0.3,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.908317969932141},{"x":-5.8125,"y":-5.709417080352708},{"x":-5.625,"y":-5.511277744320571},{"x":-5.4375,"y":-5.314179562349408},{"x":-5.25,"y":-5.118374773545249},{"x":-5.0625,"y":-4.924081626792104},{"x":-4.875,"y":-4.73147864519667},{"x":-4.6875,"y":-4.540699934521853},{"x":-4.5,"y":-4.351831658902903},{"x":-4.3125,"y":-4.164291308134066},{"x":-4.125,"y":-3.9767913081340667},{"x":-3.9375,"y":-3.791273676947543},{"x":-3.75,"y":-3.613935221270182},{"x":-3.5625,"y":-3.444270450096838},{"x":-3.375,"y":-3.2806334344482675},{"x":-3.1875,"y":-3.1220898927557745},{"x":-3.0,"y":-2.9663343878322714},{"x":-2.8125,"y":-2.8104952697246297},{"x":-2.625,"y":-2.651839751303911},{"x":-2.4375,"y":-2.4880329224761875},{"x":-2.25,"y":-2.3173544122673264},{"x":-2.0625,"y":-2.1406880194811717},{"x":-1.875,"y":-1.9578547333347054},{"x":-1.6875,"y":-1.7672763884714735},{"x":-1.5,"y":-1.570115488963362},{"x":-1.3125,"y":-1.3681906378235156},{"x":-1.125,"y":-1.1637746414736825},{"x":-0.9375,"y":-0.9593482751284073},{"x":-0.75,"y":-0.7573345483283095},{"x":-0.5625,"y":-0.5598402045082381},{"x":-0.375,"y":-0.36843043543352816},{"x":-0.1875,"y":-0.18354835066977673},{"x":0.0,"y":0.0010156662179408896},{"x":0.1875,"y":0.1875},{"x":0.375,"y":0.375},{"x":0.5625,"y":0.5625},{"x":0.75,"y":0.75},{"x":0.9375,"y":0.9375},{"x":1.125,"y":1.125},{"x":1.3125,"y":1.3125},{"x":1.5,"y":1.5},{"x":1.6875,"y":1.6875},{"x":1.875,"y":1.875},{"x":2.0625,"y":2.0625},{"x":2.25,"y":2.25},{"x":2.4375,"y":2.4375},{"x":2.625,"y":2.625},{"x":2.8125,"y":2.8125},{"x":3.0,"y":3.0},{"x":3.1875,"y":3.1875},{"x":3.375,"y":3.375},{"x":3.5625,"y":3.5625},{"x":3.75,"y":3.75},{"x":3.9375,"y":3.9375},{"x":4.125,"y":4.125},{"x":4.3125,"y":4.3125},{"x":4.5,"y":4.5},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.1512820512820506},{"x":0.0,"y":0.1512820512820506},{"x":6.0,"y":0.1512820512820506}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.123}},{"id":"spec_scatter_kp_green","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.06493506922437459,"scattering_threshold":0.5,"reflection":0.0}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":517.6,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.796825396825397,"y":1.403174603174603},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.124,"stray_light_permeability":1.0,"absorption":0.716,"inhibition_tolerance":0.569,"inhibition_self":0.074,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.303,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.19841269841269876,"y":0.853968253968254},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.851795999298425},{"x":-5.8125,"y":-5.645866461405577},{"x":-5.625,"y":-5.441167974814431},{"x":-5.4375,"y":-5.238152513752594},{"x":-5.25,"y":-5.0372278227324765},{"x":-5.0625,"y":-4.8387467010729335},{"x":-4.875,"y":-4.642997731374184},{"x":-4.6875,"y":-4.450197695600637},{"x":-4.5,"y":-4.260485878076083},{"x":-4.3125,"y":-4.072920651058657},{"x":-4.125,"y":-3.8854206510586566},{"x":-3.9375,"y":-3.6997266311288954},{"x":-3.75,"y":-3.5214840137131955},{"x":-3.5625,"y":-3.3502322857754496},{"x":-3.375,"y":-3.1845499930821273},{"x":-3.1875,"y":-3.0245771832044412},{"x":-3.0,"y":-2.868486021364408},{"x":-2.8125,"y":-2.7135949647240603},{"x":-2.625,"y":-2.5573154369732043},{"x":-2.4375,"y":-2.3973903961478804},{"x":-2.25,"y":-2.232095131864636},{"x":-2.0625,"y":-2.0620539979571593},{"x":-1.875,"y":-1.8869044679844493},{"x":-1.6875,"y":-1.7049959591685417},{"x":-1.5,"y":-1.5171668933663378},{"x":-1.3125,"y":-1.3248514076046487},{"x":-1.125,"y":-1.129901274151969},{"x":-0.9375,"y":-0.9343673256641034},{"x":-0.75,"y":-0.7402628633593324},{"x":-0.5625,"y":-0.549333258876003},{"x":-0.375,"y":-0.3628552848431696},{"x":-0.1875,"y":-0.18111215889662002},{"x":0.0,"y":0.0016418244312965706},{"x":0.1875,"y":0.1875},{"x":0.375,"y":0.375},{"x":0.5625,"y":0.5625},{"x":0.75,"y":0.75},{"x":0.9375,"y":0.9375},{"x":1.125,"y":1.125},{"x":1.3125,"y":1.3125},{"x":1.5,"y":1.5},{"x":1.6875,"y":1.6875},{"x":1.875,"y":1.875},{"x":2.0625,"y":2.0625},{"x":2.25,"y":2.25},{"x":2.4375,"y":2.4375},{"x":2.625,"y":2.625},{"x":2.8125,"y":2.8125},{"x":3.0,"y":3.0},{"x":3.1875,"y":3.1875},{"x":3.375,"y":3.375},{"x":3.5625,"y":3.5625},{"x":3.75,"y":3.75},{"x":3.9375,"y":3.9375},{"x":4.125,"y":4.125},{"x":4.3125,"y":4.3125},{"x":4.5,"y":4.5},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.3925213675213673},{"x":0.0,"y":0.3925213675213673},{"x":6.0,"y":0.3925213675213673}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.123}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":641.5,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8174603174603178,"y":0.4984126984126982},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.095,"stray_light_permeability":1.0,"absorption":0.635,"inhibition_tolerance":0.569,"inhibition_self":0.095,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.191,"inhibition_cross":0.177,"texture_activation_curve":{"points":[{"x":0.0,"y":1.2095},{"x":0.08333333333333333,"y":1.1631},{"x":0.16666666666666666,"y":1.1208},{"x":0.25,"y":1.0855},{"x":0.3333333333333333,"y":1.0566},{"x":0.4166666666666667,"y":1.0328},{"x":0.5,"y":1.0119},{"x":0.5833333333333334,"y":1.0128},{"x":0.6666666666666666,"y":1.0139},{"x":0.75,"y":1.0151},{"x":0.8333333333333334,"y":1.0164},{"x":0.9166666666666666,"y":1.0177},{"x":1.0,"y":1.019}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-6.0},{"x":-5.625,"y":-6.0},{"x":-5.4375,"y":-5.92902264768578},{"x":-5.25,"y":-5.774623339341264},{"x":-5.0625,"y":-5.614199025592755},{"x":-4.875,"y":-5.447038160554193},{"x":-4.6875,"y":-5.272606234124028},{"x":-4.5,"y":-5.090559818848531},{"x":-4.3125,"y":-4.903220646340813},{"x":-4.125,"y":-4.715720646340813},{"x":-3.9375,"y":-4.523572114984127},{"x":-3.75,"y":-4.312243926659618},{"x":-3.5625,"y":-4.082921426279882},{"x":-3.375,"y":-3.839282751689441},{"x":-3.1875,"y":-3.581213413438927},{"x":-3.0,"y":-3.3134858151347184},{"x":-2.8125,"y":-3.0429859242869766},{"x":-2.625,"y":-2.776352091897149},{"x":-2.4375,"y":-2.519361632338544},{"x":-2.25,"y":-2.276414825227271},{"x":-2.0625,"y":-2.0458597339834226},{"x":-1.875,"y":-1.8285799928454949},{"x":-1.6875,"y":-1.6287713245869992},{"x":-1.5,"y":-1.4442209020070242},{"x":-1.3125,"y":-1.2711820497324127},{"x":-1.125,"y":-1.1048340680090938},{"x":-0.9375,"y":-0.9398462639724738},{"x":-0.75,"y":-0.7709882954005643},{"x":-0.5625,"y":-0.5937244736945589},{"x":-0.375,"y":-0.40473141444742666},{"x":-0.1875,"y":-0.20325022906600723},{"x":0.0,"y":-0.0040481769130740084},{"x":0.1875,"y":0.1875},{"x":0.375,"y":0.375},{"x":0.5625,"y":0.5625},{"x":0.75,"y":0.75},{"x":0.9375,"y":0.9375},{"x":1.125,"y":1.125},{"x":1.3125,"y":1.3125},{"x":1.5,"y":1.5},{"x":1.6875,"y":1.6875},{"x":1.875,"y":1.875},{"x":2.0625,"y":2.0625},{"x":2.25,"y":2.25},{"x":2.4375,"y":2.4375},{"x":2.625,"y":2.625},{"x":2.8125,"y":2.8125},{"x":3.0,"y":3.0},{"x":3.1875,"y":3.1875},{"x":3.375,"y":3.375},{"x":3.5625,"y":3.5625},{"x":3.75,"y":3.75},{"x":3.9375,"y":3.9375},{"x":4.125,"y":4.125},{"x":4.3125,"y":4.3125},{"x":4.5,"y":4.5},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.123}}]}''';
  static const String _builtinEveningBreezeJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797489454300","name":"傍晚的风","created_at_ms":1797489454300,"preset_kind":"style","spectral_init_config":{"scattering":0.1443001538319439,"keypoints":[{"id":"kp_blue","wavelength_nm":442.3931623931622,"tolerance":0.4819993121187259,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.7873015873015875,"y":0.4634920634920636},{"x":1.0,"y":1.0}]}},{"id":"kp_green","wavelength_nm":534.7008547008545,"tolerance":0.7312905178626367,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8238095238095238,"y":0.47936507936507966},{"x":1.0,"y":1.0}]}},{"id":"kp_red","wavelength_nm":606.4957264957263,"tolerance":0.36495849147540793,"kind":"sense"},{"id":"kp_1797488106939678","wavelength_nm":592.8205128205128,"tolerance":0.10335120451102234,"kind":"sense","scatter_above":true}],"style_cards":[{"id":"style_0_1797487331189188","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":484.63120065983276,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-3.95,"luma_range_left":2.661105219747848,"luma_range_right":2.661105219747848,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.3322728879462708,"fade_color_bias":0.6445681630729356,"enhance":0.08954872157417282,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797487483824594","order_index":1,"collapsed":false,"enabled":true,"wavelength_nm":628.7365503006874,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.1146174917355505,"luma_range_left":2.1126428655590828,"luma_range_right":2.1126428655590828,"luma_asym":false,"luma_softness":0.19793330976788004,"purify_strength":0.09190526687875655,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.17202780723459438,"fade_color_bias":0.35,"enhance":0.2073759868033458,"hue_shift":0.04477436078708641,"texture_control_curve":{"points":[{"x":0.0,"y":1.234920634920635},{"x":0.25873015873015837,"y":1.1301587301587304},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.628571428571428,"y":-5.180952380952382},{"x":-3.1047619047619004,"y":-3.809523809523808},{"x":-0.057142857142864045,"y":-0.666666666666667},{"x":1.9809523809523721,"y":2.2285714285714278},{"x":3.999999999999993,"y":5.066666666666666},{"x":6.0,"y":6.0}]},"dynamic_range_stops":10.020634920634917,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.4,"tolerance_nm":66.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.7873015873015875,"y":0.4634920634920636},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.094,"stray_light_permeability":1.0,"absorption":0.485,"inhibition_tolerance":0.589,"inhibition_self":0.254,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.956354043692571},{"x":-5.8125,"y":-5.765169608050597},{"x":-5.625,"y":-5.574329885062434},{"x":-5.4375,"y":-5.383902003801213},{"x":-5.25,"y":-5.193944815242299},{"x":-5.0625,"y":-5.00450770934739},{"x":-4.875,"y":-4.815629622316807},{"x":-4.6875,"y":-4.627338253964393},{"x":-4.5,"y":-4.439638655093809},{"x":-4.3125,"y":-4.252138655093809},{"x":-4.125,"y":-4.064638655093809},{"x":-3.9375,"y":-3.8771386550938094},{"x":-3.75,"y":-3.6896386550938094},{"x":-3.5625,"y":-3.5021386550938094},{"x":-3.375,"y":-3.3146386550938094},{"x":-3.1875,"y":-3.127409176095051},{"x":-3.0,"y":-2.9407799543717266},{"x":-2.8125,"y":-2.7547344296234093},{"x":-2.625,"y":-2.5692433666183505},{"x":-2.4375,"y":-2.3842663853373307},{"x":-2.25,"y":-2.199752772619798},{"x":-2.0625,"y":-2.0156425015081303},{"x":-1.875,"y":-1.8318674378010036},{"x":-1.6875,"y":-1.64835270956392},{"x":-1.5,"y":-1.465018212069461},{"x":-1.3125,"y":-1.2817802179176858},{"x":-1.125,"y":-1.0985530599729416},{"x":-0.9375,"y":-0.9152508532897338},{"x":-0.75,"y":-0.7317892214166173},{"x":-0.5625,"y":-0.5480869923790659},{"x":-0.375,"y":-0.36490403423040096},{"x":-0.1875,"y":-0.20394206993366853},{"x":0.0,"y":-0.06429129700422798},{"x":0.1875,"y":0.07561460868518853},{"x":0.375,"y":0.23744948094942275},{"x":0.5625,"y":0.42292576996778564},{"x":0.75,"y":0.6100038268419176},{"x":0.9375,"y":0.79749214474996},{"x":1.125,"y":0.98499214474996},{"x":1.3125,"y":1.17249214474996},{"x":1.5,"y":1.35999214474996},{"x":1.6875,"y":1.54749214474996},{"x":1.875,"y":1.73499214474996},{"x":2.0625,"y":1.92249214474996},{"x":2.25,"y":2.10999214474996},{"x":2.4375,"y":2.29749214474996},{"x":2.625,"y":2.48499214474996},{"x":2.8125,"y":2.67249214474996},{"x":3.0,"y":2.85999214474996},{"x":3.1875,"y":3.04749214474996},{"x":3.375,"y":3.23499214474996},{"x":3.5625,"y":3.42249214474996},{"x":3.75,"y":3.60999214474996},{"x":3.9375,"y":3.805478524586946},{"x":4.125,"y":4.02876168427088},{"x":4.3125,"y":4.264530021366652},{"x":4.5,"y":4.4898122071882725},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.15130434782608693},{"x":-5.8125,"y":0.15130434782608693},{"x":-5.625,"y":0.15130434782608693},{"x":-5.4375,"y":0.15130434782608693},{"x":-5.25,"y":0.15130434782608693},{"x":-5.0625,"y":0.15130434782608693},{"x":-4.875,"y":0.15130434782608693},{"x":-4.6875,"y":0.15130434782608693},{"x":-4.5,"y":0.15130434782608693},{"x":-4.3125,"y":0.15130434782608693},{"x":-4.125,"y":0.15130434782608693},{"x":-3.9375,"y":0.15130434782608693},{"x":-3.75,"y":0.15130434782608693},{"x":-3.5625,"y":0.15130434782608693},{"x":-3.375,"y":0.15130434782608693},{"x":-3.1875,"y":0.15130434782608693},{"x":-3.0,"y":0.15130434782608693},{"x":-2.8125,"y":0.15130434782608693},{"x":-2.625,"y":0.15130434782608693},{"x":-2.4375,"y":0.15130434782608693},{"x":-2.25,"y":0.15130434782608693},{"x":-2.0625,"y":0.15130434782608693},{"x":-1.875,"y":0.15130434782608693},{"x":-1.6875,"y":0.15130434782608693},{"x":-1.5,"y":0.15130434782608693},{"x":-1.3125,"y":0.15130434782608693},{"x":-1.125,"y":0.15130434782608693},{"x":-0.9375,"y":0.15130434782608693},{"x":-0.75,"y":0.15130434782608693},{"x":-0.5625,"y":0.15130434782608693},{"x":-0.375,"y":0.1515717649546846},{"x":-0.1875,"y":0.1590691616543105},{"x":0.0,"y":0.1735254719761834},{"x":0.1875,"y":0.1880608099335228},{"x":0.375,"y":0.19575767958861956},{"x":0.5625,"y":0.19607870861317345},{"x":0.75,"y":0.19607870861317345},{"x":0.9375,"y":0.19607870861317345},{"x":1.125,"y":0.19607870861317345},{"x":1.3125,"y":0.19607870861317345},{"x":1.5,"y":0.19607870861317345},{"x":1.6875,"y":0.19607870861317345},{"x":1.875,"y":0.19607870861317345},{"x":2.0625,"y":0.19607870861317345},{"x":2.25,"y":0.19607870861317345},{"x":2.4375,"y":0.19607870861317345},{"x":2.625,"y":0.19607870861317345},{"x":2.8125,"y":0.19607870861317345},{"x":3.0,"y":0.19607870861317345},{"x":3.1875,"y":0.19607870861317345},{"x":3.375,"y":0.19607870861317345},{"x":3.5625,"y":0.19607870861317345},{"x":3.75,"y":0.19607870861317345},{"x":3.9375,"y":0.19352467297306375},{"x":4.125,"y":0.1820812571809347},{"x":4.3125,"y":0.16664509514660342},{"x":4.5,"y":0.1545623929562101},{"x":4.6875,"y":0.15130434782608693},{"x":4.875,"y":0.15130434782608693},{"x":5.0625,"y":0.15130434782608693},{"x":5.25,"y":0.15130434782608693},{"x":5.4375,"y":0.15130434782608693},{"x":5.625,"y":0.15130434782608693},{"x":5.8125,"y":0.15130434782608693},{"x":6.0,"y":0.15130434782608693}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.119}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":534.7,"tolerance_nm":92.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8238095238095238,"y":0.47936507936507966},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.121,"stray_light_permeability":1.0,"absorption":0.378,"inhibition_tolerance":0.589,"inhibition_self":0.282,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.947420058139101},{"x":-5.8125,"y":-5.755481447366532},{"x":-5.625,"y":-5.563958109229265},{"x":-5.4375,"y":-5.372930913596152},{"x":-5.25,"y":-5.182470757776471},{"x":-5.0625,"y":-4.992637141470409},{"x":-4.875,"y":-4.803476970813661},{"x":-4.6875,"y":-4.615023615555103},{"x":-4.5,"y":-4.427283160358363},{"x":-4.3125,"y":-4.239783160358363},{"x":-4.125,"y":-4.052283160358363},{"x":-3.9375,"y":-3.864783160358363},{"x":-3.75,"y":-3.677283160358363},{"x":-3.5625,"y":-3.489783160358363},{"x":-3.375,"y":-3.302283160358363},{"x":-3.1875,"y":-3.11510905489066},{"x":-3.0,"y":-2.9286580746632778},{"x":-2.8125,"y":-2.7429102696119445},{"x":-2.625,"y":-2.557830420281853},{"x":-2.4375,"y":-2.3733698811799835},{"x":-2.25,"y":-2.189467558558851},{"x":-2.0625,"y":-2.006051138412556},{"x":-1.875,"y":-1.823038540002185},{"x":-1.6875,"y":-1.6403395656944175},{"x":-1.5,"y":-1.4578577139512698},{"x":-1.3125,"y":-1.275492119029532},{"x":-1.125,"y":-1.093139578401568},{"x":-0.9375,"y":-0.9106966271459311},{"x":-0.75,"y":-0.7280616176121454},{"x":-0.5625,"y":-0.5451367625579916},{"x":-0.375,"y":-0.3626587081196216},{"x":-0.1875,"y":-0.20211706951026254},{"x":0.0,"y":-0.06259701489361864},{"x":0.1875,"y":0.07728322395142376},{"x":0.375,"y":0.239009790112302},{"x":0.5625,"y":0.4242864403655333},{"x":0.75,"y":0.611278128785178},{"x":0.9375,"y":0.7987640554604554},{"x":1.125,"y":0.9862640554604554},{"x":1.3125,"y":1.1737640554604554},{"x":1.5,"y":1.3612640554604554},{"x":1.6875,"y":1.5487640554604554},{"x":1.875,"y":1.7362640554604554},{"x":2.0625,"y":1.9237640554604554},{"x":2.25,"y":2.1112640554604556},{"x":2.4375,"y":2.2987640554604556},{"x":2.625,"y":2.4862640554604556},{"x":2.8125,"y":2.6737640554604556},{"x":3.0,"y":2.8612640554604556},{"x":3.1875,"y":3.0487640554604556},{"x":3.375,"y":3.2362640554604556},{"x":3.5625,"y":3.4237640554604556},{"x":3.75,"y":3.6112640554604556},{"x":3.9375,"y":3.806677882496496},{"x":4.125,"y":4.029635967676746},{"x":4.3125,"y":4.264965807840897},{"x":4.5,"y":4.4899047588723935},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.4459375000000001},{"x":-5.8125,"y":0.4459375000000001},{"x":-5.625,"y":0.4459375000000001},{"x":-5.4375,"y":0.4459375000000001},{"x":-5.25,"y":0.4459375000000001},{"x":-5.0625,"y":0.4459375000000001},{"x":-4.875,"y":0.4459375000000001},{"x":-4.6875,"y":0.4459375000000001},{"x":-4.5,"y":0.4459375000000001},{"x":-4.3125,"y":0.4459375000000001},{"x":-4.125,"y":0.4459375000000001},{"x":-3.9375,"y":0.4459375000000001},{"x":-3.75,"y":0.4459375000000001},{"x":-3.5625,"y":0.4459375000000001},{"x":-3.375,"y":0.4459375000000001},{"x":-3.1875,"y":0.4459375000000001},{"x":-3.0,"y":0.4459375000000001},{"x":-2.8125,"y":0.4459375000000001},{"x":-2.625,"y":0.4459375000000001},{"x":-2.4375,"y":0.4459375000000001},{"x":-2.25,"y":0.4459375000000001},{"x":-2.0625,"y":0.4459375000000001},{"x":-1.875,"y":0.4459375000000001},{"x":-1.6875,"y":0.4459375000000001},{"x":-1.5,"y":0.4459375000000001},{"x":-1.3125,"y":0.4459375000000001},{"x":-1.125,"y":0.4459375000000001},{"x":-0.9375,"y":0.4459375000000001},{"x":-0.75,"y":0.4459375000000001},{"x":-0.5625,"y":0.4459375000000001},{"x":-0.375,"y":0.4462027573223828},{"x":-0.1875,"y":0.45363960096741485},{"x":0.0,"y":0.46797915426238634},{"x":0.1875,"y":0.48239709692264654},{"x":0.375,"y":0.4900318024710404},{"x":0.5625,"y":0.49035023869054095},{"x":0.75,"y":0.49035023869054095},{"x":0.9375,"y":0.49035023869054095},{"x":1.125,"y":0.49035023869054095},{"x":1.3125,"y":0.49035023869054095},{"x":1.5,"y":0.49035023869054095},{"x":1.6875,"y":0.49035023869054095},{"x":1.875,"y":0.49035023869054095},{"x":2.0625,"y":0.49035023869054095},{"x":2.25,"y":0.49035023869054095},{"x":2.4375,"y":0.49035023869054095},{"x":2.625,"y":0.49035023869054095},{"x":2.8125,"y":0.49035023869054095},{"x":3.0,"y":0.49035023869054095},{"x":3.1875,"y":0.49035023869054095},{"x":3.375,"y":0.49035023869054095},{"x":3.5625,"y":0.49035023869054095},{"x":3.75,"y":0.49035023869054095},{"x":3.9375,"y":0.4878168308317461},{"x":4.125,"y":0.4764658382911755},{"x":4.3125,"y":0.4611543470992494},{"x":4.5,"y":0.44916923138516096},{"x":4.6875,"y":0.4459375000000001},{"x":4.875,"y":0.4459375000000001},{"x":5.0625,"y":0.4459375000000001},{"x":5.25,"y":0.4459375000000001},{"x":5.4375,"y":0.4459375000000001},{"x":5.625,"y":0.4459375000000001},{"x":5.8125,"y":0.4459375000000001},{"x":6.0,"y":0.4459375000000001}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.119}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":606.5,"tolerance_nm":54.0,"softness":0.36}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.096,"inhibition_tolerance":0.589,"inhibition_self":0.447,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.234920634920635},{"x":0.25873015873015837,"y":1.1301587301587304},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.885950757151765},{"x":-5.625,"y":-5.70363358307089},{"x":-5.4375,"y":-5.520677282935388},{"x":-5.25,"y":-5.336990527505808},{"x":-5.0625,"y":-5.15249666983432},{"x":-4.875,"y":-4.967135285883085},{"x":-4.6875,"y":-4.780863389059008},{"x":-4.5,"y":-4.59367314115628},{"x":-4.3125,"y":-4.40617314115628},{"x":-4.125,"y":-4.21867314115628},{"x":-3.9375,"y":-4.03117314115628},{"x":-3.75,"y":-3.8436731411562803},{"x":-3.5625,"y":-3.6561731411562803},{"x":-3.375,"y":-3.4686731411562803},{"x":-3.1875,"y":-3.280753326919628},{"x":-3.0,"y":-3.091901989626637},{"x":-2.8125,"y":-2.902144828760342},{"x":-2.625,"y":-2.711527213687423},{"x":-2.4375,"y":-2.520111809069281},{"x":-2.25,"y":-2.3279773152903127},{"x":-2.0625,"y":-2.1352168865650794},{"x":-1.875,"y":-1.9419362585207114},{"x":-1.6875,"y":-1.7482516228905083},{"x":-1.5,"y":-1.5542872920377946},{"x":-1.3125,"y":-1.3601732002535556},{"x":-1.125,"y":-1.1660422920522475},{"x":-0.9375,"y":-0.9720278499615371},{"x":-0.75,"y":-0.7782608155179129},{"x":-0.5625,"y":-0.5848671573166658},{"x":-0.375,"y":-0.3905278655689362},{"x":-0.1875,"y":-0.15792497488697266},{"x":0.0,"y":0.11138791834124238},{"x":0.1875,"y":0.3803461892625637},{"x":0.375,"y":0.6116987112136935},{"x":0.5625,"y":0.802507070086588},{"x":0.75,"y":0.9906618722294294},{"x":0.9375,"y":1.178180001352474},{"x":1.125,"y":1.365680001352474},{"x":1.3125,"y":1.553180001352474},{"x":1.5,"y":1.740680001352474},{"x":1.6875,"y":1.928180001352474},{"x":1.875,"y":2.115680001352474},{"x":2.0625,"y":2.303180001352474},{"x":2.25,"y":2.490680001352474},{"x":2.4375,"y":2.678180001352474},{"x":2.625,"y":2.865680001352474},{"x":2.8125,"y":3.053180001352474},{"x":3.0,"y":3.240680001352474},{"x":3.1875,"y":3.428180001352474},{"x":3.375,"y":3.615680001352474},{"x":3.5625,"y":3.803180001352474},{"x":3.75,"y":3.990680001352474},{"x":3.9375,"y":4.164451043741243},{"x":4.125,"y":4.29043813144254},{"x":4.3125,"y":4.394962619698968},{"x":4.5,"y":4.517513288688883},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.7949999999999999},{"x":-5.8125,"y":0.7949999999999999},{"x":-5.625,"y":0.7949999999999999},{"x":-5.4375,"y":0.7949999999999999},{"x":-5.25,"y":0.7949999999999999},{"x":-5.0625,"y":0.7949999999999999},{"x":-4.875,"y":0.7949999999999999},{"x":-4.6875,"y":0.7949999999999999},{"x":-4.5,"y":0.7949999999999999},{"x":-4.3125,"y":0.7949999999999999},{"x":-4.125,"y":0.7949999999999999},{"x":-3.9375,"y":0.7949999999999999},{"x":-3.75,"y":0.7949999999999999},{"x":-3.5625,"y":0.7949999999999999},{"x":-3.375,"y":0.7949999999999999},{"x":-3.1875,"y":0.7949999999999999},{"x":-3.0,"y":0.7949999999999999},{"x":-2.8125,"y":0.7949999999999999},{"x":-2.625,"y":0.7949999999999999},{"x":-2.4375,"y":0.7949999999999999},{"x":-2.25,"y":0.7949999999999999},{"x":-2.0625,"y":0.7949999999999999},{"x":-1.875,"y":0.7949999999999999},{"x":-1.6875,"y":0.7949999999999999},{"x":-1.5,"y":0.7949999999999999},{"x":-1.3125,"y":0.7949999999999999},{"x":-1.125,"y":0.7949999999999999},{"x":-0.9375,"y":0.7949999999999999},{"x":-0.75,"y":0.7949999999999999},{"x":-0.5625,"y":0.7949999999999999},{"x":-0.375,"y":0.7951532341518923},{"x":-0.1875,"y":0.7994493584528786},{"x":0.0,"y":0.8077330479206504},{"x":0.1875,"y":0.8160620214461796},{"x":0.375,"y":0.8204724468366933},{"x":0.5625,"y":0.8206564014343973},{"x":0.75,"y":0.8206564014343973},{"x":0.9375,"y":0.8206564014343973},{"x":1.125,"y":0.8206564014343973},{"x":1.3125,"y":0.8206564014343973},{"x":1.5,"y":0.8206564014343973},{"x":1.6875,"y":0.8206564014343973},{"x":1.875,"y":0.8206564014343973},{"x":2.0625,"y":0.8206564014343973},{"x":2.25,"y":0.8206564014343973},{"x":2.4375,"y":0.8206564014343973},{"x":2.625,"y":0.8206564014343973},{"x":2.8125,"y":0.8206564014343973},{"x":3.0,"y":0.8206564014343973},{"x":3.1875,"y":0.8206564014343973},{"x":3.375,"y":0.8206564014343973},{"x":3.5625,"y":0.8206564014343973},{"x":3.75,"y":0.8206564014343973},{"x":3.9375,"y":0.8191928994991713},{"x":4.125,"y":0.8126356452093844},{"x":4.3125,"y":0.8037904855511044},{"x":4.5,"y":0.7968669102647228},{"x":4.6875,"y":0.7949999999999999},{"x":4.875,"y":0.7949999999999999},{"x":5.0625,"y":0.7949999999999999},{"x":5.25,"y":0.7949999999999999},{"x":5.4375,"y":0.7949999999999999},{"x":5.625,"y":0.7949999999999999},{"x":5.8125,"y":0.7949999999999999},{"x":6.0,"y":0.7949999999999999}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.119}},{"id":"spec_scatter_kp_1797488106939678","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.1443001538319439,"scattering_threshold":0.5,"reflection":0.0}},{"id":"spec_layer_3_kp_1797488106939678","name":"593 nm Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":592.8,"tolerance_nm":26.7,"softness":0.36}],"stray_light_tolerance":0.005,"stray_light_permeability":1.0,"absorption":0.635,"inhibition_tolerance":0.589,"inhibition_self":0.407,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.101785115505529},{"x":0.25873015873015837,"y":1.0563944558881986},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.874724482218567},{"x":-5.625,"y":-5.691615160705109},{"x":-5.4375,"y":-5.5079643976958295},{"x":-5.25,"y":-5.323694822788342},{"x":-5.0625,"y":-5.138741503818199},{"x":-4.875,"y":-4.953053252007857},{"x":-4.6875,"y":-4.7665936508709335},{"x":-4.5,"y":-4.579356060199527},{"x":-4.3125,"y":-4.391856060199527},{"x":-4.125,"y":-4.204356060199527},{"x":-3.9375,"y":-4.016856060199527},{"x":-3.75,"y":-3.8293560601995265},{"x":-3.5625,"y":-3.6418560601995265},{"x":-3.375,"y":-3.4543560601995265},{"x":-3.1875,"y":-3.2665004107206563},{"x":-3.0,"y":-3.077855612945662},{"x":-2.8125,"y":-2.888443438427174},{"x":-2.625,"y":-2.6983023222400617},{"x":-2.4375,"y":-2.5074853513266553},{"x":-2.25,"y":-2.316059197439016},{"x":-2.0625,"y":-2.1241027770239205},{"x":-1.875,"y":-1.9317056649871354},{"x":-1.6875,"y":-1.738966294220613},{"x":-1.5,"y":-1.5459899770824723},{"x":-1.3125,"y":-1.3528867885983837},{"x":-1.125,"y":-1.159769353932425},{"x":-0.9375,"y":-0.9667505845996632},{"x":-0.75,"y":-0.77394140892303},{"x":-0.5625,"y":-0.5814485423527362},{"x":-0.375,"y":-0.3889767755779097},{"x":-0.1875,"y":-0.1863189783653358},{"x":0.0,"y":0.02604212646546388},{"x":0.1875,"y":0.23785983103001082},{"x":0.375,"y":0.43884506645233645},{"x":0.5625,"y":0.6281607356957093},{"x":0.75,"y":0.81621545733336},{"x":0.9375,"y":1.0037308155861304},{"x":1.125,"y":1.1912308155861304},{"x":1.3125,"y":1.3787308155861304},{"x":1.5,"y":1.5662308155861304},{"x":1.6875,"y":1.7537308155861304},{"x":1.875,"y":1.9412308155861304},{"x":2.0625,"y":2.1287308155861306},{"x":2.25,"y":2.3162308155861306},{"x":2.4375,"y":2.5037308155861306},{"x":2.625,"y":2.6912308155861306},{"x":2.8125,"y":2.8787308155861306},{"x":3.0,"y":3.0662308155861306},{"x":3.1875,"y":3.2537308155861306},{"x":3.375,"y":3.4412308155861306},{"x":3.5625,"y":3.6287308155861306},{"x":3.75,"y":3.8162308155861306},{"x":3.9375,"y":3.9999528529193964},{"x":4.125,"y":4.170525603759817},{"x":4.3125,"y":4.335192232538395},{"x":4.5,"y":4.504819342641441},{"x":4.6875,"y":4.6875},{"x":4.875,"y":4.875},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.7327272727272724},{"x":-5.8125,"y":0.7327272727272724},{"x":-5.625,"y":0.7327272727272724},{"x":-5.4375,"y":0.7327272727272724},{"x":-5.25,"y":0.7327272727272724},{"x":-5.0625,"y":0.7327272727272724},{"x":-4.875,"y":0.7327272727272724},{"x":-4.6875,"y":0.7327272727272724},{"x":-4.5,"y":0.7327272727272724},{"x":-4.3125,"y":0.7327272727272724},{"x":-4.125,"y":0.7327272727272724},{"x":-3.9375,"y":0.7327272727272724},{"x":-3.75,"y":0.7327272727272724},{"x":-3.5625,"y":0.7327272727272724},{"x":-3.375,"y":0.7327272727272724},{"x":-3.1875,"y":0.7327272727272724},{"x":-3.0,"y":0.7327272727272724},{"x":-2.8125,"y":0.7327272727272724},{"x":-2.625,"y":0.7327272727272724},{"x":-2.4375,"y":0.7327272727272724},{"x":-2.25,"y":0.7327272727272724},{"x":-2.0625,"y":0.7327272727272724},{"x":-1.875,"y":0.7327272727272724},{"x":-1.6875,"y":0.7327272727272724},{"x":-1.5,"y":0.7327272727272724},{"x":-1.3125,"y":0.7327272727272724},{"x":-1.125,"y":0.7327272727272724},{"x":-0.9375,"y":0.7327272727272724},{"x":-0.75,"y":0.7327272727272724},{"x":-0.5625,"y":0.7327272727272724},{"x":-0.375,"y":0.7327719433040274},{"x":-0.1875,"y":0.7340243426416797},{"x":0.0,"y":0.7364391906479104},{"x":0.1875,"y":0.7388672397907863},{"x":0.375,"y":0.7401529600006453},{"x":0.5625,"y":0.7402065861530054},{"x":0.75,"y":0.7402065861530054},{"x":0.9375,"y":0.7402065861530054},{"x":1.125,"y":0.7402065861530054},{"x":1.3125,"y":0.7402065861530054},{"x":1.5,"y":0.7402065861530054},{"x":1.6875,"y":0.7402065861530054},{"x":1.875,"y":0.7402065861530054},{"x":2.0625,"y":0.7402065861530054},{"x":2.25,"y":0.7402065861530054},{"x":2.4375,"y":0.7402065861530054},{"x":2.625,"y":0.7402065861530054},{"x":2.8125,"y":0.7402065861530054},{"x":3.0,"y":0.7402065861530054},{"x":3.1875,"y":0.7402065861530054},{"x":3.375,"y":0.7402065861530054},{"x":3.5625,"y":0.7402065861530054},{"x":3.75,"y":0.7402065861530054},{"x":3.9375,"y":0.7397799483916376},{"x":4.125,"y":0.7378683880283907},{"x":4.3125,"y":0.7352898611233576},{"x":4.5,"y":0.7332715114445878},{"x":4.6875,"y":0.7327272727272724},{"x":4.875,"y":0.7327272727272724},{"x":5.0625,"y":0.7327272727272724},{"x":5.25,"y":0.7327272727272724},{"x":5.4375,"y":0.7327272727272724},{"x":5.625,"y":0.7327272727272724},{"x":5.8125,"y":0.7327272727272724},{"x":6.0,"y":0.7327272727272724}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.119}}]}''';
  static const String _builtinIndikaJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797148573343","name":"Lightplate 5","created_at_ms":1797148573343,"preset_kind":"style","spectral_init_config":{"scattering":0.0980374187611874,"keypoints":[{"id":"kp_blue","wavelength_nm":465.16521651986994,"tolerance":0.5584838000904445,"kind":"sense"},{"id":"kp_green","wavelength_nm":529.1557442978841,"tolerance":0.9234760029163465,"kind":"sense"},{"id":"kp_red","wavelength_nm":614.3845075884287,"tolerance":0.7130350109363071,"kind":"sense","scatter_above":true}],"style_cards":[{"id":"style_0_1797031949214486","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":609.9849904929833,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":1.89,"luma_range_left":1.6920006266457661,"luma_range_right":1.6920006266457661,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.19924647823519637,"fade_color_bias":0.35,"enhance":-0.584050745361185,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0730158730158732},{"x":0.32857142857142857,"y":1.358730158730159},{"x":0.49206349206349226,"y":1.0507936507936506},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797031977992999","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":480.00427826730805,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":1.2093983657962937,"luma_range_left":1.7744977944280311,"luma_range_right":1.7744977944280311,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.1429707553748732,"fade_color_bias":0.35,"enhance":-0.4197864732283516,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_2_1797032111273631","order_index":2,"collapsed":true,"enabled":true,"wavelength_nm":593.8589516017655,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":0.8,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.05187253250941326,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_3_1797032257901485","order_index":3,"collapsed":true,"enabled":true,"wavelength_nm":604.20532165868,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-0.24668281623751437,"luma_range_left":1.8157463783191674,"luma_range_right":1.8157463783191674,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":-0.1885997198562177,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_4_1797032347152834","order_index":4,"collapsed":true,"enabled":true,"wavelength_nm":543.366702350223,"wavelength_tol_left":44.77611005477581,"wavelength_tol_right":44.77611005477581,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":-2.4408653314639333,"luma_range_left":2.7129030779513235,"luma_range_right":2.7129030779513235,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":-0.22966578788942438,"hue_shift":0.03574268884371823,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_5_1797032445105238","order_index":5,"collapsed":false,"enabled":true,"wavelength_nm":380.0,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":0.8,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.047149929964054024,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":0.0,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.4551557693376065,"y":-3.9893185963783155},{"x":-0.1981742448958066,"y":-0.23460775347570895},{"x":1.3047986335434816,"y":1.773391201165012},{"x":6.0,"y":6.0}]},"dynamic_range_stops":9.16277937235338,"layers":[{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":465.2,"tolerance_nm":74.1,"softness":0.36}],"stray_light_tolerance":0.126,"stray_light_permeability":1.0,"absorption":0.59,"inhibition_tolerance":0.563,"inhibition_self":0.264,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.910506875193269},{"x":-5.8125,"y":-5.697410134795266},{"x":-5.625,"y":-5.482341522876363},{"x":-5.4375,"y":-5.2658342493443},{"x":-5.25,"y":-5.048449349542072},{"x":-5.0625,"y":-4.8307648331537845},{"x":-4.875,"y":-4.613364504806448},{"x":-4.6875,"y":-4.396826672590672},{"x":-4.5,"y":-4.18171296289092},{"x":-4.3125,"y":-3.968557457859923},{"x":-4.125,"y":-3.757856365631439},{"x":-3.9375,"y":-3.550058423061827},{"x":-3.75,"y":-3.345556216622857},{"x":-3.5625,"y":-3.144678589310085},{"x":-3.375,"y":-2.9463747914119693},{"x":-3.1875,"y":-2.744510646152237},{"x":-3.0,"y":-2.5386361687991608},{"x":-2.8125,"y":-2.326738882401066},{"x":-2.625,"y":-2.108529624991293},{"x":-2.4375,"y":-1.885331660140732},{"x":-2.25,"y":-1.6586832150950441},{"x":-2.0625,"y":-1.430271198479038},{"x":-1.875,"y":-1.2034227131037312},{"x":-1.6875,"y":-0.9959952202509892},{"x":-1.5,"y":-0.8151662659618165},{"x":-1.3125,"y":-0.6607638865628935},{"x":-1.125,"y":-0.5314814078582635},{"x":-0.9375,"y":-0.4167088459751881},{"x":-0.75,"y":-0.30474436773165237},{"x":-0.5625,"y":-0.19194604120976744},{"x":-0.375,"y":-0.06935009440253487},{"x":-0.1875,"y":0.0663788155866894},{"x":0.0,"y":0.21657206305163962},{"x":0.1875,"y":0.38169138592564317},{"x":0.375,"y":0.556078396376581},{"x":0.5625,"y":0.7363530547055726},{"x":0.75,"y":0.9217154820891971},{"x":0.9375,"y":1.1071918460727481},{"x":1.125,"y":1.2772871056085175},{"x":1.3125,"y":1.4305182372155225},{"x":1.5,"y":1.5676403134461627},{"x":1.6875,"y":1.6994982018682785},{"x":1.875,"y":1.8530231858655806},{"x":2.0625,"y":2.032232802576299},{"x":2.25,"y":2.237187773710011},{"x":2.4375,"y":2.4592593960112614},{"x":2.625,"y":2.6843080486586377},{"x":2.8125,"y":2.909532436308493},{"x":3.0,"y":3.133359140908184},{"x":3.1875,"y":3.349499352116905},{"x":3.375,"y":3.553319916272951},{"x":3.5625,"y":3.7444082980682625},{"x":3.75,"y":3.922945067429299},{"x":3.9375,"y":4.089678770547703},{"x":4.125,"y":4.245875091509424},{"x":4.3125,"y":4.393243444507049},{"x":4.5,"y":4.538787743818387},{"x":4.6875,"y":4.698683602969095},{"x":4.875,"y":4.875175396788168},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.23157275240464759},{"x":-5.8125,"y":0.23326615076326873},{"x":-5.625,"y":0.23509000182582707},{"x":-5.4375,"y":0.23700903013269325},{"x":-5.25,"y":0.23898611938256487},{"x":-5.0625,"y":0.24098303030610113},{"x":-4.875,"y":0.24296114025909987},{"x":-4.6875,"y":0.2448821902306011},{"x":-4.5,"y":0.2467090248178927},{"x":-4.3125,"y":0.2484063108564103},{"x":-4.125,"y":0.24994122080537373},{"x":-3.9375,"y":0.25128406767166656},{"x":-3.75,"y":0.2524088791917667},{"x":-3.5625,"y":0.2532939001663692},{"x":-3.375,"y":0.2539220132319451},{"x":-3.1875,"y":0.2542810699310114},{"x":-3.0,"y":0.25436974930436285},{"x":-2.8125,"y":0.25436974930436285},{"x":-2.625,"y":0.25436974930436285},{"x":-2.4375,"y":0.25436974930436285},{"x":-2.25,"y":0.25436974930436285},{"x":-2.0625,"y":0.25436974930436285},{"x":-1.875,"y":0.25436974930436285},{"x":-1.6875,"y":0.25427293094669334},{"x":-1.5,"y":0.2539040641863819},{"x":-1.3125,"y":0.2532664882155573},{"x":-1.125,"y":0.2523725345156005},{"x":-0.9375,"y":0.2512394932196267},{"x":-0.75,"y":0.24988927870064326},{"x":-0.5625,"y":0.24834800572138205},{"x":-0.375,"y":0.24664548434357125},{"x":-0.1875,"y":0.24481464336571057},{"x":0.0,"y":0.2428908934407472},{"x":0.1875,"y":0.24091144219172067},{"x":0.375,"y":0.23891457457185905},{"x":0.5625,"y":0.23693891238781983},{"x":0.75,"y":0.2350226673077851},{"x":0.9375,"y":0.23320290180212289},{"x":1.125,"y":0.2315148123109092},{"x":1.3125,"y":0.22999104850270635},{"x":1.5,"y":0.22866108179094513},{"x":1.6875,"y":0.22755063532156328},{"x":1.875,"y":0.22668118645661406},{"x":2.0625,"y":0.22606955137641238},{"x":2.25,"y":0.2257275598345072},{"x":2.4375,"y":0.22565217391304349},{"x":2.625,"y":0.22565217391304349},{"x":2.8125,"y":0.22565217391304349},{"x":3.0,"y":0.22565217391304349},{"x":3.1875,"y":0.22565217391304349},{"x":3.375,"y":0.22565217391304349},{"x":3.5625,"y":0.22565217391304349},{"x":3.75,"y":0.22565217391304349},{"x":3.9375,"y":0.22565217391304349},{"x":4.125,"y":0.22565217391304349},{"x":4.3125,"y":0.22565217391304349},{"x":4.5,"y":0.22565217391304349},{"x":4.6875,"y":0.22565217391304349},{"x":4.875,"y":0.22565217391304349},{"x":5.0625,"y":0.22565217391304349},{"x":5.25,"y":0.22565217391304349},{"x":5.4375,"y":0.22565217391304349},{"x":5.625,"y":0.22565217391304349},{"x":5.8125,"y":0.22565217391304349},{"x":6.0,"y":0.22565217391304349}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.091}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":529.2,"tolerance_nm":112.0,"softness":0.36}],"stray_light_tolerance":0.082,"stray_light_permeability":1.0,"absorption":0.464,"inhibition_tolerance":0.563,"inhibition_self":0.299,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.886286436942929},{"x":-5.625,"y":-5.716461230821084},{"x":-5.4375,"y":-5.547558379714711},{"x":-5.25,"y":-5.3792181925347196},{"x":-5.0625,"y":-5.211070095599123},{"x":-4.875,"y":-5.042739799970997},{"x":-4.6875,"y":-4.873856540653917},{"x":-4.5,"y":-4.70406024763017},{"x":-4.3125,"y":-4.533008510045294},{"x":-4.125,"y":-4.360383198843293},{"x":-3.9375,"y":-4.185896619762847},{"x":-3.75,"y":-4.009297077688208},{"x":-3.5625,"y":-3.830373744733598},{"x":-3.375,"y":-3.6484666397282606},{"x":-3.1875,"y":-3.461074189007359},{"x":-3.0,"y":-3.268006268397358},{"x":-2.8125,"y":-3.0713006510668914},{"x":-2.625,"y":-2.8722133922380064},{"x":-2.4375,"y":-2.671243787523428},{"x":-2.25,"y":-2.468972242922405},{"x":-2.0625,"y":-2.266035265094656},{"x":-1.875,"y":-2.0637703568981403},{"x":-1.6875,"y":-1.8681931501423847},{"x":-1.5,"y":-1.6794635201216337},{"x":-1.3125,"y":-1.4974808485782396},{"x":-1.125,"y":-1.32181364646157},{"x":-0.9375,"y":-1.147291691588713},{"x":-0.75,"y":-0.9683496782445039},{"x":-0.5625,"y":-0.7839942554205002},{"x":-0.375,"y":-0.5913892924178749},{"x":-0.1875,"y":-0.3899730649366967},{"x":0.0,"y":-0.1800704581225627},{"x":0.1875,"y":0.03756052135664434},{"x":0.375,"y":0.2597773858420872},{"x":0.5625,"y":0.4842549552664776},{"x":0.75,"y":0.7096338871075363},{"x":0.9375,"y":0.9327980707114247},{"x":1.125,"y":1.1461765062556235},{"x":1.3125,"y":1.348315657407599},{"x":1.5,"y":1.5388427879589632},{"x":1.6875,"y":1.7225689782613296},{"x":1.875,"y":1.9116403459006295},{"x":2.0625,"y":2.107428781948264},{"x":2.25,"y":2.3096848305188193},{"x":2.4375,"y":2.513919598093883},{"x":2.625,"y":2.716158700213856},{"x":2.8125,"y":2.916490945189561},{"x":3.0,"y":3.1144132708580785},{"x":3.1875,"y":3.3077376704412482},{"x":3.375,"y":3.494984963066969},{"x":3.5625,"y":3.676338278511685},{"x":3.75,"y":3.8522565764844323},{"x":3.9375,"y":4.023444932329455},{"x":4.125,"y":4.1908136737086386},{"x":4.3125,"y":4.355428660813464},{"x":4.5,"y":4.520579813907793},{"x":4.6875,"y":4.6934337420861665},{"x":4.875,"y":4.875093061181321},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.43540256535445243},{"x":-5.8125,"y":0.43730532591540516},{"x":-5.625,"y":0.43935466761531927},{"x":-5.4375,"y":0.44151095373610527},{"x":-5.25,"y":0.4437324791267421},{"x":-5.0625,"y":0.4459762768307476},{"x":-4.875,"y":0.448198949118477},{"x":-4.6875,"y":0.4503575068510879},{"x":-4.5,"y":0.4524102009418707},{"x":-4.3125,"y":0.45431732983348994},{"x":-4.125,"y":0.4560420073735578},{"x":-3.9375,"y":0.45755087623691315},{"x":-3.75,"y":0.4588147530961626},{"x":-3.5625,"y":0.4598091930621142},{"x":-3.375,"y":0.46051496247715606},{"x":-3.1875,"y":0.4609184109171829},{"x":-3.0,"y":0.4610180541070583},{"x":-2.8125,"y":0.4610180541070583},{"x":-2.625,"y":0.4610180541070583},{"x":-2.4375,"y":0.4610180541070583},{"x":-2.25,"y":0.4610180541070583},{"x":-2.0625,"y":0.4610180541070583},{"x":-1.875,"y":0.4610180541070583},{"x":-1.6875,"y":0.46090926567484325},{"x":-1.5,"y":0.46049479431304374},{"x":-1.3125,"y":0.4597783920526306},{"x":-1.125,"y":0.4587739149696477},{"x":-0.9375,"y":0.4575007908515487},{"x":-0.75,"y":0.4559836434405642},{"x":-0.5625,"y":0.4542518161810949},{"x":-0.375,"y":0.45233880468242127},{"x":-0.1875,"y":0.4502816088735828},{"x":0.0,"y":0.44812001738052354},{"x":0.1875,"y":0.4458958379665059},{"x":0.375,"y":0.44365208891999663},{"x":0.5625,"y":0.44143216702954646},{"x":0.75,"y":0.4392790082380269},{"x":0.9375,"y":0.4372342572101733},{"x":1.125,"y":0.43533746187498945},{"x":1.3125,"y":0.43362530852153003},{"x":1.5,"y":0.4321309122422168},{"x":1.6875,"y":0.4308831764473684},{"x":1.875,"y":0.4299062338386972},{"x":2.0625,"y":0.4292189796540111},{"x":2.25,"y":0.4288347062107285},{"x":2.4375,"y":0.4287500000000002},{"x":2.625,"y":0.4287500000000002},{"x":2.8125,"y":0.4287500000000002},{"x":3.0,"y":0.4287500000000002},{"x":3.1875,"y":0.4287500000000002},{"x":3.375,"y":0.4287500000000002},{"x":3.5625,"y":0.4287500000000002},{"x":3.75,"y":0.4287500000000002},{"x":3.9375,"y":0.4287500000000002},{"x":4.125,"y":0.4287500000000002},{"x":4.3125,"y":0.4287500000000002},{"x":4.5,"y":0.4287500000000002},{"x":4.6875,"y":0.4287500000000002},{"x":4.875,"y":0.4287500000000002},{"x":5.0625,"y":0.4287500000000002},{"x":5.25,"y":0.4287500000000002},{"x":5.4375,"y":0.4287500000000002},{"x":5.625,"y":0.4287500000000002},{"x":5.8125,"y":0.4287500000000002},{"x":6.0,"y":0.4287500000000002}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.091}},{"id":"spec_scatter_kp_red","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.0980374187611874,"reflection":0.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":614.4,"tolerance_nm":90.2,"softness":0.36}],"stray_light_tolerance":0.037,"stray_light_permeability":1.0,"absorption":0.572,"inhibition_tolerance":0.563,"inhibition_self":0.184,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0730158730158732},{"x":0.32857142857142857,"y":1.358730158730159},{"x":0.49206349206349226,"y":1.0507936507936506},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-5.9121962797223695},{"x":-5.8125,"y":-5.699582741237943},{"x":-5.625,"y":-5.4850345551946305},{"x":-5.4375,"y":-5.269074865841662},{"x":-5.25,"y":-5.052254117589475},{"x":-5.0625,"y":-4.835139408756852},{"x":-4.875,"y":-4.6183035232115826},{"x":-4.6875,"y":-4.4023138520457925},{"x":-4.5,"y":-4.187721419554014},{"x":-4.3125,"y":-3.975050225764683},{"x":-4.125,"y":-3.764787111653239},{"x":-3.9375,"y":-3.5573723430557345},{"x":-3.75,"y":-3.3531910954013053},{"x":-3.5625,"y":-3.1525660039589662},{"x":-3.375,"y":-2.957866056853803},{"x":-3.1875,"y":-2.779476166853245},{"x":-3.0,"y":-2.6181750070128396},{"x":-2.8125,"y":-2.470082370576758},{"x":-2.625,"y":-2.332185053915321},{"x":-2.4375,"y":-2.2023456747074728},{"x":-2.25,"y":-2.078079633669319},{"x":-2.0625,"y":-1.956662176072311},{"x":-1.875,"y":-1.8325099056045127},{"x":-1.6875,"y":-1.678620385756282},{"x":-1.5,"y":-1.4898968515979565},{"x":-1.3125,"y":-1.2667081598879686},{"x":-1.125,"y":-1.0110079926213749},{"x":-0.9375,"y":-0.7429086713221209},{"x":-0.75,"y":-0.4842430413131545},{"x":-0.5625,"y":-0.2399228195059121},{"x":-0.375,"y":-0.02303443247540715},{"x":-0.1875,"y":0.16281106664568923},{"x":0.0,"y":0.3175721170968301},{"x":0.1875,"y":0.4428794791232138},{"x":0.375,"y":0.5504411364976318},{"x":0.5625,"y":0.6483929990442338},{"x":0.75,"y":0.7407230703273522},{"x":0.9375,"y":0.8386248607811466},{"x":1.125,"y":0.9715225742300437},{"x":1.3125,"y":1.1440906543112916},{"x":1.5,"y":1.356786034804138},{"x":1.6875,"y":1.5902585176250912},{"x":1.875,"y":1.7959488975888773},{"x":2.0625,"y":1.9677350409201286},{"x":2.25,"y":2.106213226211107},{"x":2.4375,"y":2.22846443634196},{"x":2.625,"y":2.3538583504133124},{"x":2.8125,"y":2.483998689563733},{"x":3.0,"y":2.6211958676489937},{"x":3.1875,"y":2.7751364317208074},{"x":3.375,"y":2.9526182247720993},{"x":3.5625,"y":3.153443900865465},{"x":3.75,"y":3.3763254449736673},{"x":3.9375,"y":3.6189763420453183},{"x":4.125,"y":3.8782489650594125},{"x":4.3125,"y":4.150309286176006},{"x":4.5,"y":4.422194414569205},{"x":4.6875,"y":4.6650664503635415},{"x":4.875,"y":4.87464816592968},{"x":5.0625,"y":5.0625},{"x":5.25,"y":5.25},{"x":5.4375,"y":5.4375},{"x":5.625,"y":5.625},{"x":5.8125,"y":5.8125},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.8272133111489959},{"x":-5.8125,"y":0.8292764557010452},{"x":-5.625,"y":0.8314985367396326},{"x":-5.4375,"y":0.8338365765613807},{"x":-5.25,"y":0.8362453546814383},{"x":-5.0625,"y":0.8386782824517103},{"x":-4.875,"y":0.8410883041409993},{"x":-4.6875,"y":0.8434288070490952},{"x":-4.5,"y":0.8456545230521124},{"x":-4.3125,"y":0.8477224041421165},{"x":-4.125,"y":0.8495924550270537},{"x":-3.9375,"y":0.8512285066875052},{"x":-3.75,"y":0.8525989159287584},{"x":-3.5625,"y":0.8536771773980134},{"x":-3.375,"y":0.8544424362295908},{"x":-3.1875,"y":0.8548798914029612},{"x":-3.0,"y":0.8549879335332005},{"x":-2.8125,"y":0.8549879335332005},{"x":-2.625,"y":0.8549879335332005},{"x":-2.4375,"y":0.8549879335332005},{"x":-2.25,"y":0.8549879335332005},{"x":-2.0625,"y":0.8549879335332005},{"x":-1.875,"y":0.8549879335332005},{"x":-1.6875,"y":0.8548699753066866},{"x":-1.5,"y":0.8544205680877095},{"x":-1.3125,"y":0.8536437801665286},{"x":-1.125,"y":0.8525546355500475},{"x":-0.9375,"y":0.8511741995970217},{"x":-0.75,"y":0.8495291715888413},{"x":-0.5625,"y":0.8476513683335143},{"x":-0.375,"y":0.845577108790569},{"x":-0.1875,"y":0.8433465116189636},{"x":0.0,"y":0.8410027192342673},{"x":0.1875,"y":0.8385910633827747},{"x":0.375,"y":0.8361581883713476},{"x":0.5625,"y":0.8337511489107627},{"x":0.75,"y":0.8314165000213638},{"x":0.9375,"y":0.8291993966033167},{"x":1.125,"y":0.8271427200868677},{"x":1.3125,"y":0.8252862490542254},{"x":1.5,"y":0.8236658898742324},{"x":1.6875,"y":0.8223129822302726},{"x":1.875,"y":0.8212536929733334},{"x":2.0625,"y":0.820508510023831},{"x":2.25,"y":0.8200918461107376},{"x":2.4375,"y":0.8199999999999998},{"x":2.625,"y":0.8199999999999998},{"x":2.8125,"y":0.8199999999999998},{"x":3.0,"y":0.8199999999999998},{"x":3.1875,"y":0.8199999999999998},{"x":3.375,"y":0.8199999999999998},{"x":3.5625,"y":0.8199999999999998},{"x":3.75,"y":0.8199999999999998},{"x":3.9375,"y":0.8199999999999998},{"x":4.125,"y":0.8199999999999998},{"x":4.3125,"y":0.8199999999999998},{"x":4.5,"y":0.8199999999999998},{"x":4.6875,"y":0.8199999999999998},{"x":4.875,"y":0.8199999999999998},{"x":5.0625,"y":0.8199999999999998},{"x":5.25,"y":0.8199999999999998},{"x":5.4375,"y":0.8199999999999998},{"x":5.625,"y":0.8199999999999998},{"x":5.8125,"y":0.8199999999999998},{"x":6.0,"y":0.8199999999999998}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.091}}]}''';
  static const String _builtinAfterRainJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797759717159","name":"雨后","created_at_ms":1797759717159,"preset_kind":"style","spectral_init_config":{"scattering":0.1479076576777429,"keypoints":[{"id":"kp_red","wavelength_nm":612.4786324786323,"tolerance":1.2,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.39365079365079403,"y":0.39365079365079336},{"x":1.0,"y":1.0}]}},{"id":"kp_blue","wavelength_nm":435.55555555555543,"tolerance":1.3247763173657447,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8269841269841268,"y":1.46031746031746},{"x":1.0,"y":1.0}]},"scatter_above":true},{"id":"kp_green","wavelength_nm":530.4273504273503,"tolerance":0.37736703135074745,"kind":"sense","sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.21111111111111075,"y":0.39682539682539697},{"x":1.0,"y":1.0}]}}],"style_cards":[{"id":"style_0_1797758321172964","order_index":0,"collapsed":true,"enabled":true,"wavelength_nm":468.6066925886649,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.22,"luma_range_left":3.3735595616825735,"luma_range_right":3.3735595616825735,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.18616707906209526,"fade_color_bias":0.35,"enhance":-0.10368799340167367,"hue_shift":0.035348179568753024,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_1_1797758780878623","order_index":1,"collapsed":true,"enabled":true,"wavelength_nm":610.9999999999999,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":2.27,"luma_range_left":3.6154992137210185,"luma_range_right":3.6154992137210185,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.0,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.0,"fade_color_bias":0.35,"enhance":-0.018852362436668435,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true},{"id":"style_2_1797758817261683","order_index":2,"collapsed":true,"enabled":true,"wavelength_nm":486.21608531195915,"wavelength_tol_left":32.0,"wavelength_tol_right":32.0,"wavelength_asym":false,"wavelength_softness":0.72,"luma_ev":0.541771021442117,"luma_range_left":0.8,"luma_range_right":0.8,"luma_asym":false,"luma_softness":0.78,"purify_strength":0.11311417462000789,"vividness":0.0,"vividness_color_bias":0.35,"fade":0.2733592553316835,"fade_color_bias":0.35,"enhance":-0.1602450807116772,"hue_shift":0.0,"texture_control_curve":{"points":[{"x":0.0,"y":1.276190476190476},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_control_enabled":true}]},"input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.266666666666671,"y":-5.067583986611733},{"x":-3.257142857142857,"y":-3.904761904761904},{"x":0.26666666666666394,"y":0.07619047619047592},{"x":2.7809523809523853,"y":3.295238095238087},{"x":3.714285714285719,"y":4.952380952380951},{"x":6.0,"y":6.0}]},"dynamic_range_stops":9.97460317460318,"layers":[{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":612.5,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.39365079365079403,"y":0.39365079365079336},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.111,"stray_light_permeability":1.0,"absorption":0.476,"inhibition_tolerance":0.582,"inhibition_self":0.403,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.125008858814639},{"x":-3.9375,"y":-3.9377793887358075},{"x":-3.75,"y":-3.7509115162873052},{"x":-3.5625,"y":-3.5639063029440905},{"x":-3.375,"y":-3.3765090707338796},{"x":-3.1875,"y":-3.1887207487220737},{"x":-3.0,"y":-3.000547713082174},{"x":-2.8125,"y":-2.812001677136713},{"x":-2.625,"y":-2.6230995089106086},{"x":-2.4375,"y":-2.433862978870966},{"x":-2.25,"y":-2.2443184414588564},{"x":-2.0625,"y":-2.054496454900071},{"x":-1.875,"y":-1.8644313446017369},{"x":-1.6875,"y":-1.674160716189133},{"x":-1.5,"y":-1.4837249249023299},{"x":-1.3125,"y":-1.2931665086466266},{"x":-1.125,"y":-1.1025295924667202},{"x":-0.9375,"y":-0.9118592725859022},{"x":-0.75,"y":-0.7156702242945084},{"x":-0.5625,"y":-0.4996871723017303},{"x":-0.375,"y":-0.26853097276409565},{"x":-0.1875,"y":-0.031134825598406315},{"x":0.0,"y":0.20217416055847356},{"x":0.1875,"y":0.4219249145667502},{"x":0.375,"y":0.6215928963928887},{"x":0.5625,"y":0.8109953631460448},{"x":0.75,"y":0.9997511018376103},{"x":0.9375,"y":1.1738068210840356},{"x":1.125,"y":1.3287584047569378},{"x":1.3125,"y":1.4719062054433034},{"x":1.5,"y":1.6130582986103872},{"x":1.6875,"y":1.762604201556234},{"x":1.875,"y":1.92899591901989},{"x":2.0625,"y":2.1138768350148602},{"x":2.25,"y":2.3013768350148602},{"x":2.4375,"y":2.4888768350148602},{"x":2.625,"y":2.6763768350148602},{"x":2.8125,"y":2.8638768350148602},{"x":3.0,"y":3.051361456827352},{"x":3.1875,"y":3.238411851760084},{"x":3.375,"y":3.425067637206579},{"x":3.5625,"y":3.6113630853835756},{"x":3.75,"y":3.7973145748942145},{"x":3.9375,"y":3.9829433766335223},{"x":4.125,"y":4.168275366974115},{"x":4.3125,"y":4.353340677135362},{"x":4.5,"y":4.53817328341605},{"x":4.6875,"y":4.722810543774822},{"x":4.875,"y":4.907292686974453},{"x":5.0625,"y":5.091662261155344},{"x":5.25,"y":5.275963549261999},{"x":5.4375,"y":5.460241959205984},{"x":5.625,"y":5.6445433970037096},{"x":5.8125,"y":5.828913631372605},{"x":6.0,"y":5.967543535239584}]},"curve_b":{"points":[{"x":-6.0,"y":0.8199999999999998},{"x":-5.8125,"y":0.8199999999999998},{"x":-5.625,"y":0.8199999999999998},{"x":-5.4375,"y":0.8199999999999998},{"x":-5.25,"y":0.8199999999999998},{"x":-5.0625,"y":0.8199999999999998},{"x":-4.875,"y":0.8199999999999998},{"x":-4.6875,"y":0.8199999999999998},{"x":-4.5,"y":0.8199999999999998},{"x":-4.3125,"y":0.8199999999999998},{"x":-4.125,"y":0.8199999999999998},{"x":-3.9375,"y":0.8199999999999998},{"x":-3.75,"y":0.8200038433213699},{"x":-3.5625,"y":0.8201555778017617},{"x":-3.375,"y":0.820526549759975},{"x":-3.1875,"y":0.8211121165671604},{"x":-3.0,"y":0.8219049499892246},{"x":-2.8125,"y":0.8228951278979943},{"x":-2.625,"y":0.8240702584443746},{"x":-2.4375,"y":0.8254156351394912},{"x":-2.25,"y":0.8269144209030221},{"x":-2.0625,"y":0.8285478587753907},{"x":-1.875,"y":0.8302955066568065},{"x":-1.6875,"y":0.8321354931354481},{"x":-1.5,"y":0.8340447912031588},{"x":-1.3125,"y":0.8359995064331653},{"x":-1.125,"y":0.8379751760133396},{"x":-0.9375,"y":0.8399470748926747},{"x":-0.75,"y":0.8418905252096178},{"x":-0.5625,"y":0.843781205129841},{"x":-0.375,"y":0.84559545322841},{"x":-0.1875,"y":0.8473105646070831},{"x":0.0,"y":0.8489050750408977},{"x":0.1875,"y":0.8503590295980152},{"x":0.375,"y":0.8516542323711103},{"x":0.5625,"y":0.8527744741949705},{"x":0.75,"y":0.8537057355004771},{"x":0.9375,"y":0.8544363617662918},{"x":1.125,"y":0.854957209372514},{"x":1.3125,"y":0.8552617600309849},{"x":1.5,"y":0.8553477519396533},{"x":1.6875,"y":0.8553477519396533},{"x":1.875,"y":0.8553477519396533},{"x":2.0625,"y":0.8553477519396533},{"x":2.25,"y":0.8553477519396533},{"x":2.4375,"y":0.8553477519396533},{"x":2.625,"y":0.8553477519396533},{"x":2.8125,"y":0.8553477519396533},{"x":3.0,"y":0.8553432486600154},{"x":3.1875,"y":0.8551881242306663},{"x":3.375,"y":0.8548138130071541},{"x":3.5625,"y":0.854224999408467},{"x":3.75,"y":0.8534290523015478},{"x":3.9375,"y":0.8524359327816207},{"x":4.125,"y":0.8512580695113685},{"x":4.3125,"y":0.8499102031790775},{"x":4.5,"y":0.8484092020223064},{"x":4.6875,"y":0.8467738507257696},{"x":4.875,"y":0.8450246153353222},{"x":5.0625,"y":0.8431833871300958},{"x":5.25,"y":0.84127320865817},{"x":5.4375,"y":0.8393179853643753},{"x":5.625,"y":0.8373421864191406},{"x":5.8125,"y":0.8353705384924477},{"x":6.0,"y":0.8334277163052337}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.143}},{"id":"spec_scatter_kp_blue","name":"Optical Scatter Veil","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.1479076576777429,"scattering_threshold":0.5,"reflection":0.0}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":435.6,"tolerance_nm":153.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8269841269841268,"y":1.46031746031746},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.525,"inhibition_tolerance":0.582,"inhibition_self":0.273,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.276190476190476},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.124997040657273},{"x":-3.9375,"y":-3.937406668436227},{"x":-3.75,"y":-3.749729220605389},{"x":-3.5625,"y":-3.5633951358909157},{"x":-3.375,"y":-3.379115428915538},{"x":-3.1875,"y":-3.1968490584566824},{"x":-3.0,"y":-3.016529602211772},{"x":-2.8125,"y":-2.838066098134139},{"x":-2.625,"y":-2.661344194780432},{"x":-2.4375,"y":-2.4862275961426707},{"x":-2.25,"y":-2.3125597827333575},{"x":-2.0625,"y":-2.140165987217148},{"x":-1.875,"y":-1.9688553996811469},{"x":-1.6875,"y":-1.7984235747481625},{"x":-1.5,"y":-1.628655010199537},{"x":-1.3125,"y":-1.4593258646183431},{"x":-1.125,"y":-1.2902067798168795},{"x":-0.9375,"y":-1.1210657724964626},{"x":-0.75,"y":-0.9604672291511667},{"x":-0.5625,"y":-0.83095774469864},{"x":-0.375,"y":-0.7250363455611454},{"x":-0.1875,"y":-0.6283502238590896},{"x":0.0,"y":-0.5243379371309053},{"x":0.1875,"y":-0.39780935168604425},{"x":0.375,"y":-0.238271875607606},{"x":0.5625,"y":-0.06123554859648883},{"x":0.75,"y":0.11809118670198587},{"x":0.9375,"y":0.32213259671515415},{"x":1.125,"y":0.5579509859561883},{"x":1.3125,"y":0.8139772806011996},{"x":1.5,"y":1.0746256321325933},{"x":1.6875,"y":1.3224874381492424},{"x":1.875,"y":1.5435578338297262},{"x":2.0625,"y":1.7352231981230029},{"x":2.25,"y":1.9227231981230029},{"x":2.4375,"y":2.110223198123003},{"x":2.625,"y":2.297723198123003},{"x":2.8125,"y":2.485223198123003},{"x":3.0,"y":2.67276784362263},{"x":3.1875,"y":2.8617789797116324},{"x":3.375,"y":3.052844914292852},{"x":3.5625,"y":3.245913101019775},{"x":3.75,"y":3.4409134197338775},{"x":3.9375,"y":3.6377513737543112},{"x":4.125,"y":3.8363092793683706},{"x":4.3125,"y":4.036447747566825},{"x":4.5,"y":4.238007439383001},{"x":4.6875,"y":4.440811072748962},{"x":4.875,"y":4.644665655614356},{"x":5.0625,"y":4.849364917223204},{"x":5.25,"y":5.054691906947127},{"x":5.4375,"y":5.2604217279615915},{"x":5.625,"y":5.466324371351235},{"x":5.8125,"y":5.672167614962848},{"x":6.0,"y":5.877719950505777}]},"curve_b":{"points":[{"x":-6.0,"y":0.12629629629629635},{"x":-5.8125,"y":0.12629629629629635},{"x":-5.625,"y":0.12629629629629635},{"x":-5.4375,"y":0.12629629629629635},{"x":-5.25,"y":0.12629629629629635},{"x":-5.0625,"y":0.12629629629629635},{"x":-4.875,"y":0.12629629629629635},{"x":-4.6875,"y":0.12629629629629635},{"x":-4.5,"y":0.12629629629629635},{"x":-4.3125,"y":0.12629629629629635},{"x":-4.125,"y":0.12629629629629635},{"x":-3.9375,"y":0.12629629629629635},{"x":-3.75,"y":0.12630001557313597},{"x":-3.5625,"y":0.12644685277054224},{"x":-3.375,"y":0.1268058514801278},{"x":-3.1875,"y":0.12737251891550017},{"x":-3.0,"y":0.1281397633638628},{"x":-2.8125,"y":0.12909798293717145},{"x":-2.625,"y":0.13023518573755855},{"x":-2.4375,"y":0.13153713993317928},{"x":-2.25,"y":0.1329875518663195},{"x":-2.0625,"y":0.134568269964779},{"x":-1.875,"y":0.13625951190462837},{"x":-1.6875,"y":0.13804011218144918},{"x":-1.5,"y":0.13988778699176052},{"x":-1.3125,"y":0.141779413109701},{"x":-1.125,"y":0.1436913172688894},{"x":-0.9375,"y":0.145599572427916},{"x":-0.75,"y":0.14748029721176947},{"x":-0.5625,"y":0.14930995478176134},{"x":-0.375,"y":0.15106564739365425},{"x":-0.1875,"y":0.15272540295767256},{"x":0.0,"y":0.15426845001415979},{"x":0.1875,"y":0.155675477683624},{"x":0.375,"y":0.15692887733796002},{"x":0.5625,"y":0.15801296296838507},{"x":0.75,"y":0.15891416749223675},{"x":0.9375,"y":0.1596212125418952},{"x":1.125,"y":0.1601252496109642},{"x":1.3125,"y":0.16041997079129566},{"x":1.5,"y":0.16050318728128454},{"x":1.6875,"y":0.16050318728128454},{"x":1.875,"y":0.16050318728128454},{"x":2.0625,"y":0.16050318728128454},{"x":2.25,"y":0.16050318728128454},{"x":2.4375,"y":0.16050318728128454},{"x":2.625,"y":0.16050318728128454},{"x":2.8125,"y":0.16050318728128454},{"x":3.0,"y":0.160498829346559},{"x":3.1875,"y":0.16034871161197373},{"x":3.375,"y":0.15998648141303518},{"x":3.5625,"y":0.15941667197748277},{"x":3.75,"y":0.1586464143395241},{"x":3.9375,"y":0.1576853480965783},{"x":4.125,"y":0.15654550077193052},{"x":4.3125,"y":0.15524113729303846},{"x":4.5,"y":0.15378858146924324},{"x":4.6875,"y":0.1522060117030446},{"x":4.875,"y":0.15051323349156798},{"x":5.0625,"y":0.14873143156531854},{"x":5.25,"y":0.14688290476614374},{"x":5.4375,"y":0.1449907869823499},{"x":5.625,"y":0.1430787576334036},{"x":5.8125,"y":0.14117074532743534},{"x":6.0,"y":0.13929062840020623}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.143}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":530.4,"tolerance_nm":55.2,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.21111111111111075,"y":0.39682539682539697},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.745,"inhibition_tolerance":0.582,"inhibition_self":0.346,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0361858331223253},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.8125,"y":-5.8125},{"x":-5.625,"y":-5.625},{"x":-5.4375,"y":-5.4375},{"x":-5.25,"y":-5.25},{"x":-5.0625,"y":-5.0625},{"x":-4.875,"y":-4.875},{"x":-4.6875,"y":-4.6875},{"x":-4.5,"y":-4.5},{"x":-4.3125,"y":-4.3125},{"x":-4.125,"y":-4.124997028958328},{"x":-3.9375,"y":-3.937406299475643},{"x":-3.75,"y":-3.7496827798932704},{"x":-3.5625,"y":-3.5615620846159324},{"x":-3.375,"y":-3.372915798525533},{"x":-3.1875,"y":-3.1837575242088034},{"x":-3.0,"y":-2.994107086301684},{"x":-2.8125,"y":-2.8039902935044423},{"x":-2.625,"y":-2.6134386276173567},{"x":-2.4375,"y":-2.4224888633575814},{"x":-2.25,"y":-2.231182623564651},{"x":-2.0625,"y":-2.0395658751929595},{"x":-1.875,"y":-1.847688372214663},{"x":-1.6875,"y":-1.6556030522069523},{"x":-1.5,"y":-1.4633653939655364},{"x":-1.3125,"y":-1.2710327439644458},{"x":-1.125,"y":-1.0786636198650852},{"x":-0.9375,"y":-0.88631699956008},{"x":-0.75,"y":-0.6952960117969722},{"x":-0.5625,"y":-0.5088804658767607},{"x":-0.375,"y":-0.3260967129036164},{"x":-0.1875,"y":-0.1449981398159912},{"x":0.0,"y":0.03667897679091215},{"x":0.1875,"y":0.22100998183961051},{"x":0.375,"y":0.4094121768953451},{"x":0.5625,"y":0.5996315501752253},{"x":0.75,"y":0.7894648539343435},{"x":0.9375,"y":0.9820415895058653},{"x":1.125,"y":1.1783272158999862},{"x":1.3125,"y":1.3766610303278808},{"x":1.5,"y":1.5748300804698696},{"x":1.6875,"y":1.7708696524857626},{"x":1.875,"y":1.9631189605405357},{"x":2.0625,"y":2.1512082475533374},{"x":2.25,"y":2.3387082475533374},{"x":2.4375,"y":2.5262082475533374},{"x":2.625,"y":2.7137082475533374},{"x":2.8125,"y":2.9012082475533374},{"x":3.0,"y":3.088699908504235},{"x":3.1875,"y":3.2758857805488986},{"x":3.375,"y":3.4625470825155893},{"x":3.5625,"y":3.6486863597157355},{"x":3.75,"y":3.834320203980102},{"x":3.9375,"y":4.019471335406106},{"x":4.125,"y":4.204168324934451},{"x":4.3125,"y":4.388445245776449},{"x":4.5,"y":4.572341257956407},{"x":4.6875,"y":4.75590013104901},{"x":4.875,"y":4.939169710944838},{"x":5.0625,"y":5.122201337159002},{"x":5.25,"y":5.305049217799793},{"x":5.4375,"y":5.487769769829104},{"x":5.625,"y":5.670420932667714},{"x":5.8125,"y":5.853061463521399},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.4324999999999999},{"x":-5.8125,"y":0.4324999999999999},{"x":-5.625,"y":0.4324999999999999},{"x":-5.4375,"y":0.4324999999999999},{"x":-5.25,"y":0.4324999999999999},{"x":-5.0625,"y":0.4324999999999999},{"x":-4.875,"y":0.4324999999999999},{"x":-4.6875,"y":0.4324999999999999},{"x":-4.5,"y":0.4324999999999999},{"x":-4.3125,"y":0.4324999999999999},{"x":-4.125,"y":0.4324999999999999},{"x":-3.9375,"y":0.4324999999999999},{"x":-3.75,"y":0.43250271818861874},{"x":-3.5625,"y":0.432610032383288},{"x":-3.375,"y":0.4328724022601791},{"x":-3.1875,"y":0.4332865443205458},{"x":-3.0,"y":0.43384727567162673},{"x":-2.8125,"y":0.43454757888935647},{"x":-2.625,"y":0.43537868983981687},{"x":-2.4375,"y":0.4363302073603592},{"x":-2.25,"y":0.4373902234277667},{"x":-2.0625,"y":0.4385454721844295},{"x":-1.875,"y":0.43978149595750504},{"x":-1.6875,"y":0.4410828261933739},{"x":-1.5,"y":0.442433177043035},{"x":-1.3125,"y":0.44381564917576455},{"x":-1.125,"y":0.4452129412703594},{"x":-0.9375,"y":0.446607566537198},{"x":-0.75,"y":0.4479820715613949},{"x":-0.5625,"y":0.4493192547282807},{"x":-0.375,"y":0.45060238149765697},{"x":-0.1875,"y":0.45181539383272495},{"x":0.0,"y":0.4529431111627258},{"x":0.1875,"y":0.4539714203642986},{"x":0.375,"y":0.4548874523839763},{"x":0.5625,"y":0.4556797432914348},{"x":0.75,"y":0.4563383777479473},{"x":0.9375,"y":0.4568551130945715},{"x":1.125,"y":0.4572234825071324},{"x":1.3125,"y":0.457438875927042},{"x":1.5,"y":0.45749969369504706},{"x":1.6875,"y":0.45749969369504706},{"x":1.875,"y":0.45749969369504706},{"x":2.0625,"y":0.45749969369504706},{"x":2.25,"y":0.45749969369504706},{"x":2.4375,"y":0.45749969369504706},{"x":2.625,"y":0.45749969369504706},{"x":2.8125,"y":0.45749969369504706},{"x":3.0,"y":0.45749650875101544},{"x":3.1875,"y":0.4573867970153165},{"x":3.375,"y":0.45712206544340805},{"x":3.5625,"y":0.4567056270901064},{"x":3.75,"y":0.4561426935857522},{"x":3.9375,"y":0.45544030991385287},{"x":4.125,"y":0.45460726624473313},{"x":4.3125,"y":0.45365398792857103},{"x":4.5,"y":0.4525924050245367},{"x":4.6875,"y":0.45143580299884034},{"x":4.875,"y":0.45019865646017543},{"x":5.0625,"y":0.4488964480133153},{"x":5.25,"y":0.4475454744978695},{"x":5.4375,"y":0.4461626430370813},{"x":5.625,"y":0.44476525944906165},{"x":5.8125,"y":0.4433708116684516},{"x":6.0,"y":0.4419967508889371}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.143}}]}''';
  static const String _builtinZeroDegreeJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797755495056","name":"零度","created_at_ms":1797755495056,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.2952380952381004,"y":-3.7333333333333387},{"x":0.43809523809522855,"y":-0.1714285714285655},{"x":3.1619047619047578,"y":3.6190476190476097},{"x":6.0,"y":6.0}]},"dynamic_range_stops":10.98730158730158,"layers":[{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":620.0,"tolerance_nm":99.66156982670759,"softness":0.36}],"stray_light_tolerance":0.10411282408535026,"stray_light_permeability":1.0,"absorption":0.98,"inhibition_tolerance":0.5,"inhibition_self":0.24792363951902843,"v_dir_enabled":true,"v_dir_strength":0.0,"v_dir_tolerance":0.2,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":0.577777777777778},{"x":0.17460317460317443,"y":0.9111111111111108},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.0476190476190497,"y":-3.447619047619046},{"x":-2.2476190476190494,"y":-2.7189821258340037},{"x":1.2380952380952364,"y":2.152380952380952},{"x":3.2190476190476147,"y":4.62857142857143},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":1.0,"gain":1.0}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":479.2750400465998,"tolerance_nm":95.00160186398705,"softness":0.36}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":1.0,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.7781460261495516,"v_dir_tolerance":0.21762891141472016,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.19365079365079346,"y":1.3206349206349208},{"x":0.3253968253968256,"y":1.019047619047619},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.6857142857142855,"y":-4.838095238095235},{"x":-0.13333333333333552,"y":-2.266666666666668},{"x":3.3523809523809494,"y":3.1047619047619044},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.2715490436302168},{"x":0.0,"y":0.2715490436302168},{"x":6.0,"y":0.2715490436302168}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":1.0,"gain":1.0}}]}''';
  static const String _builtinCornerJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797768141578","name":"角落","created_at_ms":1797768141578,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.84761904761905,"y":-6.0},{"x":-1.9238095238095152,"y":-3.619047619047618},{"x":0.9904761904761852,"y":-0.4190476190476229},{"x":2.952380952380949,"y":4.095238095238095},{"x":6.0,"y":6.0}]},"dynamic_range_stops":12.0,"layers":[{"id":"fl_1797754989953449","name":"滤镜层 3","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.11850819100731884,"scattering_threshold":0.5,"reflection":0.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":624.6599679627204,"tolerance_nm":105.85024027959867,"softness":0.36}],"stray_light_tolerance":0.34839683083477613,"stray_light_permeability":0.6082806495599358,"absorption":0.709929341762737,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.23174603174603156,"y":0.8158730158730154},{"x":0.42698412698412735,"y":0.9396825396825399},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.790476190476192,"y":-4.076190476190475},{"x":-1.2761904761904788,"y":-0.24761904761904674},{"x":1.2761904761904717,"y":2.4761904761904745},{"x":2.685714285714287,"y":3.1334231872428013},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":1.0,"gain":1.0}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":552.3098878695208,"tolerance_nm":47.600640745594546,"softness":0.36}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":1.0,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":3.009523809523806,"y":3.276190476190477},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":1.0,"gain":1.0}},{"id":"fl_1797756983814890","name":"滤镜层 4","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":1.0,"scattering_threshold":0.23004531195538516,"reflection":0.0}},{"id":"ch_1797756986764904","name":"显色层 5","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":547.6499199068007,"tolerance_nm":464.70016018639853,"softness":0.42}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":1.0,"inhibition_tolerance":1.0,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.0,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.42539682539682555,"y":0.0},{"x":1.0,"y":0.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-0.256190476190465,"y":-6.0},{"x":1.3523809523809565,"y":0.4380952380952339},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.7753968253968253},{"x":6.0,"y":0.7642857142857142}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.04,"gain":1.0}}]}''';
  static const String _builtinWhaleJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797761857640","name":"鲸","created_at_ms":1797761857640,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.2571428571428633,"y":-4.83809523809524},{"x":0.1333333333333293,"y":-0.40000000000000036},{"x":3.1809523809523785,"y":2.7428571428571438},{"x":6.0,"y":6.0}]},"dynamic_range_stops":13.012698412698418,"layers":[{"id":"fl_1797761813556105","name":"滤镜层 4","visible":true,"collapsed":false,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.7784361566167072,"scattering_threshold":0.7765191123504123,"reflection":0.0}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":462.1,"tolerance_nm":328.0,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8238095238095238,"y":1.2539682539682542},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.7264547638591321,"stray_light_permeability":1.0,"absorption":0.6231054915086138,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.5430938739532833,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.380952380952379,"y":-3.4095238095238107},{"x":-0.13333333333334174,"y":-0.9714285714285698},{"x":3.428571428571429,"y":3.1238095238095234},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.21538461538461534},{"x":6.0,"y":0.21538461538461534}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.0,"gain":1.0}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":533.8,"tolerance_nm":52.3,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.24285714285714285,"y":0.33968253968253936},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.98,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.0,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.6095238095238136,"y":-4.876190476190475},{"x":0.0,"y":-0.1714285714285726},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.44326923076923064},{"x":0.0,"y":0.44326923076923064},{"x":6.0,"y":0.44326923076923064}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.4621251819505098,"gain":1.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":623.4901121304791,"tolerance_nm":99.9,"softness":0.36}],"stray_light_tolerance":0.6887757735845943,"stray_light_permeability":0.6553861410685506,"absorption":0.9693837857939753,"inhibition_tolerance":0.5,"inhibition_self":0.44626255113425156,"v_dir_enabled":true,"v_dir_strength":0.39030997502570747,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-2.3428571428571425,"y":-5.25714285714286},{"x":-0.2857142857142865,"y":-0.7809523809523808},{"x":2.799999999999999,"y":3.5809523809523807},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.49851528384279425,"gain":1.0}}]}''';

  static const String _builtinTraumaJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1798636562838","name":"创伤（Trauma）","created_at_ms":1798636562838,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.314285714285714,"y":-5.638095238095236},{"x":-2.0,"y":-4.152380952380956},{"x":-0.05714285714285694,"y":0.3238095238095209},{"x":0.5523809523809557,"y":1.7523809523809462},{"x":1.6380952380952305,"y":3.238095238095239},{"x":6.0,"y":6.0}]},"dynamic_range_stops":18.030158730158742,"layers":[{"id":"ch_1798634168175396","name":"显色层 5","visible":true,"collapsed":false,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":505.71020824231886,"tolerance_nm":329.56108926751085,"softness":0.42}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.0359675220032241,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":1.0,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":1.0,"gain":1.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":618.814911897481,"tolerance_nm":115.13971166448232,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8269841269841274,"y":0.3904761904761904},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.607729753732509,"stray_light_permeability":0.9504152720961938,"absorption":0.5041527209619447,"inhibition_tolerance":0.5,"inhibition_self":0.36940622288335256,"v_dir_enabled":true,"v_dir_strength":0.0,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":0.30793650793650773},{"x":0.5,"y":1.0},{"x":1.0,"y":1.6095238095238096}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.828571428571429,"y":-5.4476190476190425},{"x":-2.5523809523809557,"y":-4.361904761904764},{"x":-0.11428571428571477,"y":-0.07619047619047414},{"x":2.5333333333333172,"y":3.4476190476190407},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.019047619047615427,"y":0.8206349206349206},{"x":6.0,"y":0.7358730158730155}]},"curve_a_enabled":true,"curve_b_enabled":true,"curve_b_version":2,"output_softness":0.0,"gain":2.0038340885325896}},{"id":"fl_1798632605258697","name":"滤镜层 3","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.5019170442662948,"scattering_threshold":0.07476472638550014,"reflection":0.0}},{"id":"ch_1798633525450805","name":"显色层 4","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":549.9799038881607,"tolerance_nm":72.0,"softness":0.42}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.03596752200322412,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.1460317460317464,"y":0.21269841269841194},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.0}},{"id":"ch_1798632374255771","name":"显色层 2","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":477.7504004659965,"tolerance_nm":118.59967962720305,"softness":0.42}],"stray_light_tolerance":0.7404747959326234,"stray_light_permeability":1.0,"absorption":0.2590987975703461,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.0,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":0.46984126984127017},{"x":0.5,"y":1.0},{"x":1.0,"y":1.3206349206349204}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-1.790476190476186,"y":-2.2857142857142856},{"x":4.590476190476199,"y":-1.1238095238095198},{"x":5.238095238095232,"y":-0.1904761904761898},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.2931696013068179},{"x":6.0,"y":0.4582489663861834}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.0,"gain":0.4330196351806626}}]}''';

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
    final dataDir = await StorageService.instance.appDataDir();
    final dir = Directory(
      '${dataDir.path}${Platform.pathSeparator}lightplate_covers',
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

  static const String _builtinVividJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1798088977736","name":"鲜活2","created_at_ms":1798088977736,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.05238095238097,"y":-3.9707666666666714},{"x":-2.2476190476190387,"y":-2.7389571428571355},{"x":0.4952380952380855,"y":0.9935719570652353},{"x":1.6047619047618884,"y":2.6153047619047616},{"x":6.0,"y":5.85}]},"dynamic_range_stops":9.514285714285712,"layers":[{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":626.2,"tolerance_nm":91.9,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.1873015873015864,"y":0.23809523809523925},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.133,"stray_light_permeability":1.0,"absorption":0.45285298128176465,"inhibition_tolerance":0.544,"inhibition_self":0.219,"v_dir_enabled":true,"v_dir_strength":0.15819597473189095,"v_dir_tolerance":0.35,"inhibition_adjacent":0.182,"inhibition_cross":0.142,"texture_activation_curve":{"points":[{"x":0.0,"y":1.1056},{"x":0.08333333333333333,"y":1.0818},{"x":0.16666666666666666,"y":1.0631},{"x":0.25,"y":1.0463},{"x":0.3333333333333333,"y":1.0285},{"x":0.4166666666666667,"y":1.0065},{"x":0.5,"y":0.9772},{"x":0.5833333333333334,"y":0.9406},{"x":0.6666666666666666,"y":0.8996},{"x":0.75,"y":0.855},{"x":0.8333333333333334,"y":0.8076},{"x":0.9166666666666666,"y":0.7583},{"x":1.0,"y":0.7079}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.144}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":456.9,"tolerance_nm":66.1,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.819047619047619,"y":1.4507936507936505},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.093,"stray_light_permeability":1.0,"absorption":0.647,"inhibition_tolerance":0.544,"inhibition_self":0.141,"v_dir_enabled":true,"v_dir_strength":0.22577346848832086,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12865946819450633,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-5.276190476190472,"y":-5.0285714285714285},{"x":0.0,"y":-0.2476190476190494},{"x":3.0285714285714285,"y":3.2952380952380924},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.19866220735785947},{"x":0.0,"y":0.19866220735785947},{"x":6.0,"y":0.19866220735785947}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.144}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":535.6,"tolerance_nm":84.2,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8142857142857143,"y":1.4984126984126982},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.27950133811773203,"stray_light_permeability":1.0,"absorption":0.4403737448865732,"inhibition_tolerance":0.544,"inhibition_self":0.164,"v_dir_enabled":false,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.209,"inhibition_cross":0.3705260760981356,"texture_activation_curve":{"points":[{"x":0.0,"y":1.2507936507936512},{"x":0.5111111111111118,"y":0.9428571428571428},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.933333333333329,"y":-4.64761904761905},{"x":-3.1619047619047578,"y":-3.104761904761907},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.4486111111111118},{"x":0.0,"y":0.4486111111111118},{"x":6.0,"y":0.4486111111111118}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.144}},{"id":"fl_1797826768235335","name":"滤镜层 5","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.2463111420936458,"scattering_threshold":0.5,"reflection":0.0}},{"id":"ch_1797826672768675","name":"显色层 4","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":587.2596475899215,"tolerance_nm":37.050240279598256,"softness":0.42}],"stray_light_tolerance":0.250769799759861,"stray_light_permeability":0.8115780339655392,"absorption":1.0,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.234920634920635},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-0.8952380952380992,"y":-2.361904761904763},{"x":0.6285714285714139,"y":0.41904761904760957},{"x":1.2380952380952426,"y":1.6952380952380999},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.0}}]}''';
  static const String _builtinSevereWinterJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1798086813420","name":"严冬2","created_at_ms":1798086813420,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.209523809523802,"y":-4.761904761904764},{"x":-1.676190476190472,"y":-2.609523809523807},{"x":0.019047619047615427,"y":-0.3619047619047535},{"x":1.3714285714285719,"y":1.847619047619049},{"x":2.3047619047619,"y":3.8631107092976293},{"x":3.142857142857155,"y":5.206337480948491},{"x":6.0,"y":6.0}]},"dynamic_range_stops":11.033333333333333,"layers":[{"id":"fl_1797837362443802","name":"滤镜层 7","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.03253166027651806,"scattering_threshold":0.24904147786685255,"reflection":0.0}},{"id":"layer_blue","name":"Blue Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":442.0,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.8825396825396822,"y":0.257142857142856},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.497,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-4.895238095238099,"y":-4.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.15},{"x":0.0,"y":0.15},{"x":6.0,"y":0.15}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.6775545851528395,"gain":1.0}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":537.1649919906798,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.7793650793650797,"y":0.6285714285714286},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.5413774709235848,"stray_light_permeability":1.0,"absorption":0.7830257840585105,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.48687045123726325,"gain":1.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":620.0,"tolerance_nm":140.8,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.7444444444444441,"y":0.8412698412698405},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.7013131275567126,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.3109798736594689,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.6862882096069869,"gain":1.0}},{"id":"fl_1797836390649075","name":"滤镜层 4","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.032531660276516466,"scattering_threshold":0.19559660741257062,"reflection":0.0}},{"id":"ch_1797836391782318","name":"显色层 5","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":605.2119818615637,"tolerance_nm":72.0,"softness":0.42}],"stray_light_tolerance":0.5154989435520096,"stray_light_permeability":1.0,"absorption":1.0,"inhibition_tolerance":0.5,"inhibition_self":0.27023676707574185,"v_dir_enabled":true,"v_dir_strength":0.27866020273248127,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.0}},{"id":"ch_1797836415102235","name":"显色层 6","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":475.4204164846369,"tolerance_nm":72.0,"softness":0.42}],"stray_light_tolerance":0.24874983112418492,"stray_light_permeability":1.0,"absorption":1.0,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.4196914940502424,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":false,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.0}}]}''';
  static const String _builtinAbsintheJson = r'''{"format":"photon_meteor_preset","version":1,"id":"pm_1797833560579","name":"苦艾酒","created_at_ms":1797833560579,"preset_kind":"imaging","input_luma_curve":{"points":[{"x":-6.0,"y":-6.0},{"x":-3.2761904761904717,"y":-4.990476190476192},{"x":-0.34285714285715585,"y":-0.038095238095235295},{"x":1.3333333333333286,"y":1.6622883107860593},{"x":3.1809523809523856,"y":3.2952380952380906},{"x":6.0,"y":6.0}]},"dynamic_range_stops":11.493650793650815,"layers":[{"id":"ch_1797831122607770","name":"显色层 4","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":456.78054463375616,"tolerance_nm":83.6499199067996,"softness":0.42,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.23809523809523808,"y":1.46031746031746},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.23675939405002366,"stray_light_permeability":1.0,"absorption":0.43016610883847717,"inhibition_tolerance":0.5,"inhibition_self":0.5008057518284363,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.12,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-0.9333333333333282,"y":0.30476190476190546},{"x":1.3904761904761855,"y":1.490767613915315},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.6236972343522565,"gain":1.0}},{"id":"fl_1797832631065107","name":"滤镜层 5","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.03717904031602132,"scattering_threshold":0.5,"reflection":0.0}},{"id":"layer_red","name":"Red Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":668.9296636085627,"tolerance_nm":138.4700160186403,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.7428571428571429,"y":1.5650793650793655},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.3368714816200352,"stray_light_permeability":1.0,"absorption":1.0,"inhibition_tolerance":0.5,"inhibition_self":0.0,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.1523809523809523},{"x":0.5,"y":1.0},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":-1.4476190476190567,"y":-2.419047619047621},{"x":1.5238095238095024,"y":2.133333333333333},{"x":3.409523809523815,"y":3.3333333333333286},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.82},{"x":0.0,"y":0.82},{"x":6.0,"y":0.82}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.0,"gain":1.0}},{"id":"fl_1797831014828059","name":"滤镜层 3","visible":true,"collapsed":true,"kind":{"type":"filter","filter_curve":{"points":[{"x":380.0,"y":0.0},{"x":580.0,"y":0.0},{"x":780.0,"y":0.0}]},"scattering":0.08365284071104598,"scattering_threshold":0.7230742418961326,"reflection":0.0}},{"id":"layer_green","name":"Green Chromogenic","visible":true,"collapsed":true,"kind":{"type":"chromogenic","sources":[{"wavelength_nm":539.4949759720394,"tolerance_nm":84.88038444735685,"softness":0.36,"sensitivity_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.2571428571428571,"y":1.5555555555555558},{"x":1.0,"y":1.0}]}}],"stray_light_tolerance":0.0,"stray_light_permeability":1.0,"absorption":0.7136071649931832,"inhibition_tolerance":0.5,"inhibition_self":0.4090740052063965,"v_dir_enabled":true,"v_dir_strength":0.12,"v_dir_tolerance":0.35,"inhibition_adjacent":0.12,"inhibition_cross":0.0,"texture_activation_curve":{"points":[{"x":0.0,"y":1.0},{"x":0.7428571428571429,"y":0.5174603174603167},{"x":1.0,"y":1.0}]},"texture_activation_enabled":true,"curve_a":{"points":[{"x":-6.0,"y":-6.0},{"x":0.0,"y":0.0},{"x":1.638095238095243,"y":2.5333333333333297},{"x":2.1609523809523736,"y":3.7714285714285616},{"x":2.4952380952381006,"y":4.857142857142854},{"x":3.3333333333333393,"y":5.812548839505045},{"x":6.0,"y":6.0}]},"curve_b":{"points":[{"x":-6.0,"y":0.45},{"x":0.0,"y":0.45},{"x":6.0,"y":0.45}]},"curve_a_enabled":true,"curve_b_enabled":false,"curve_b_version":2,"output_softness":0.04,"gain":1.0}}]}''';
}

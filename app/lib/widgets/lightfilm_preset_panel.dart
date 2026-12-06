import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/storage_service.dart';
import 'two_tap_confirm_icon_button.dart';

/// Embedded lightplate preset panel replacing the right editor sections when active.
/// Shows:
/// 1) Session-scoped "Temporary Lightplates" group at the top with `+` auto-numbering (`0, 1, 2...`);
/// 2) "Packaged Lightplates" group below with icon-only Export/Import naming modals & duplicate checks.
class LightfilmPresetPanel extends StatefulWidget {
  const LightfilmPresetPanel({
    super.key,
    required this.currentDocument,
    required this.enableNativeBridge,
    required this.temporaryPresets,
    required this.onAddTemporaryPreset,
    required this.onRenameTemporaryPreset,
    required this.onDeleteTemporaryPreset,
    required this.onApplyLayers,
    this.onPreviewLayers,
    this.storeOverrideFile,
    this.windowsLightplateDir,
  });

  final EditDocument currentDocument;
  final bool enableNativeBridge;
  final List<FilmPreset> temporaryPresets;
  final VoidCallback onAddTemporaryPreset;
  final void Function(String id, String newName) onRenameTemporaryPreset;
  final ValueChanged<String> onDeleteTemporaryPreset;
  final ValueChanged<List<LayerItem>> onApplyLayers;
  final ValueChanged<List<LayerItem>>? onPreviewLayers;
  final File? storeOverrideFile;
  final String? windowsLightplateDir;

  @override
  State<LightfilmPresetPanel> createState() => _LightfilmPresetPanelState();
}

class _LightfilmPresetPanelState extends State<LightfilmPresetPanel> {
  final TextEditingController _renameCtrl = TextEditingController();
  final FocusNode _renameFocus = FocusNode();

  List<FilmPreset> _presets = [];
  bool _loading = true;
  String? _renamingTempId;
  String? _previewingPresetId;
  String? _error;

  final Map<String, ui.Image> _thumbImages = {};
  final Set<String> _renderingIds = {};
  bool _renderLoopRunning = false;
  bool _reschedulePending = false;
  bool _disposed = false;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void didUpdateWidget(covariant LightfilmPresetPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    final activeTempIds = widget.temporaryPresets.map((e) => e.id).toSet();
    final removedTempIds = _thumbImages.keys
        .where((k) => k.startsWith('temp_') && !activeTempIds.contains(k))
        .toList();
    for (final id in removedTempIds) {
      _thumbImages.remove(id)?.dispose();
    }
    final hasMissingTempThumb = widget.temporaryPresets.any(
      (p) => !_thumbImages.containsKey(p.id) && !_renderingIds.contains(p.id),
    );
    if (hasMissingTempThumb ||
        oldWidget.temporaryPresets.length != widget.temporaryPresets.length) {
      _scheduleThumbnails();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _renameCtrl.dispose();
    _renameFocus.dispose();
    for (final img in _thumbImages.values) {
      img.dispose();
    }
    _thumbImages.clear();
    super.dispose();
  }

  Future<void> _load() async {
    final list = await PresetStore.instance.loadPresets(
      overrideFile: widget.storeOverrideFile,
    );
    if (!mounted) return;
    setState(() {
      _presets = list;
      _loading = false;
    });
    _scheduleThumbnails();
  }

  Future<void> _scheduleThumbnails() async {
    if (!widget.enableNativeBridge || _disposed) return;
    if (_renderLoopRunning) {
      _reschedulePending = true;
      return;
    }
    _renderLoopRunning = true;
    try {
      do {
        _reschedulePending = false;
        final queue = <FilmPreset>[...widget.temporaryPresets, ..._presets];
        for (final p in queue) {
          if (_disposed || !mounted) break;
          if (_thumbImages.containsKey(p.id) || _renderingIds.contains(p.id)) continue;
          _renderingIds.add(p.id);
          try {
            final previewDoc = widget.currentDocument.copyWith(
              layers: p.layers.map((l) => l.copyWith(collapsed: true)).toList(),
              imagingInitialized: true,
            );
            final frame = await PhotonWorker.instance.renderViewportRgba(
              docJson: previewDoc.toJsonString(),
              roiLeft: 0.0,
              roiTop: 0.0,
              roiW: 1.0,
              roiH: 1.0,
              viewportShortPx: 120,
              isZoomed: false,
              qualityLevel: 0,
              maxWorkPx: 24000,
            );
            if (_disposed || !mounted) break;
            if (frame != null && frame.width > 0 && frame.height > 0) {
              final comp = Completer<ui.Image>();
              ui.decodeImageFromPixels(
                frame.bytes,
                frame.width,
                frame.height,
                ui.PixelFormat.rgba8888,
                comp.complete,
              );
              final img = await comp.future;
              if (_disposed || !mounted) {
                img.dispose();
                break;
              }
              setState(() {
                _thumbImages[p.id]?.dispose();
                _thumbImages[p.id] = img;
              });
            }
          } catch (_) {
            // Graceful fallback when native GPU is unavailable (e.g., widget tests)
          } finally {
            _renderingIds.remove(p.id);
          }
        }
      } while (_reschedulePending && !_disposed && mounted);
    } finally {
      _renderLoopRunning = false;
      _reschedulePending = false;
    }
  }

  Future<String?> _showPackagedNameDialog({
    required String title,
    required String initialName,
    String? excludeId,
    bool allowOverwriteCustom = false,
  }) async {
    return showDialog<String>(
      context: context,
      builder: (ctx) => _PackagedNameDialog(
        title: title,
        initialName: initialName,
        presets: _presets,
        excludeId: excludeId,
        allowOverwriteCustom: allowOverwriteCustom,
      ),
    );
  }

  String _suggestPackagedExportName() {
    final l10n = AppLocalizations.of(context)!;
    final base = 'Lightplate';
    var idx = 1;
    while (PresetStore.isNameDuplicate('$base $idx', _presets, l10n)) {
      idx++;
    }
    return '$base $idx';
  }

  Future<void> _exportPackagedPreset() async {
    final l10n = AppLocalizations.of(context)!;
    final chosenName = await _showPackagedNameDialog(
      title: l10n.presetNameDialogExportTitle,
      initialName: _suggestPackagedExportName(),
      allowOverwriteCustom: true,
    );
    if (chosenName == null || !mounted) return;

    final safeFile = PresetStore.buildTimestampedFileName(chosenName);
    if (Platform.isAndroid) {
      final saved = await PresetStore.instance.saveCustomPresetToLibrary(
        name: chosenName,
        layers: widget.currentDocument.layers,
        overwriteExisting: true,
        overrideFile: widget.storeOverrideFile,
      );
      try {
        final dest = await StorageService.instance.savePresetToAndroidDownloads(
          fileName: safeFile,
          content: saved.preset.toPrettyJson(),
        );
        if (!mounted) return;
        setState(() {
          if (saved.replacedId != null) {
            _thumbImages.remove(saved.replacedId)?.dispose();
          }
          _presets = saved.list;
          _error = null;
        });
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.presetExportSuccessMsg(dest))),
        );
        _scheduleThumbnails();
      } catch (e) {
        if (!mounted) return;
        setState(() {
          if (saved.replacedId != null) {
            _thumbImages.remove(saved.replacedId)?.dispose();
          }
          _presets = saved.list;
          _error = e.toString();
        });
        _scheduleThumbnails();
      }
      return;
    }

    try {
      final dirPath = await StorageService.instance.resolveWindowsLightplateDir(
        widget.windowsLightplateDir,
      );
      final exportPath = '$dirPath${Platform.pathSeparator}$safeFile';
      final saved = await PresetStore.instance.saveCustomPresetToLibrary(
        name: chosenName,
        layers: widget.currentDocument.layers,
        overwriteExisting: true,
        overrideFile: widget.storeOverrideFile,
      );
      await File(exportPath).writeAsString(saved.preset.toPrettyJson(), flush: true);
      if (!mounted) return;
      setState(() {
        if (saved.replacedId != null) {
          _thumbImages.remove(saved.replacedId)?.dispose();
        }
        _presets = saved.list;
        _error = null;
      });
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(l10n.presetExportSuccessMsg(exportPath))),
      );
      _scheduleThumbnails();
    } catch (e) {
      if (!mounted) return;
      setState(() => _error = e.toString());
    }
  }

  Future<void> _importPm() async {
    final l10n = AppLocalizations.of(context)!;
    try {
      final res = await FilePicker.platform.pickFiles(
        type: FileType.custom,
        allowedExtensions: ['pm'],
      );
      if (res == null || res.files.single.path == null || !mounted) return;
      final filePath = res.files.single.path!;
      final raw = await File(filePath).readAsString();
      final validated = PhotonBridge.instance.validatePresetJson(raw);
      final map = jsonDecode(validated) as Map<String, dynamic>;
      if (map.containsKey('error')) {
        throw FormatException(map['error'].toString());
      }
      final parsed = FilmPreset.fromJson(map);
      if (!mounted) return;
      final fileStem = filePath.split(RegExp(r'[/\\]')).last;
      final rawName = parsed.name.trim().isNotEmpty ? parsed.name : fileStem;
      final stripped = PresetStore.stripTimestampSuffix(rawName);
      final chosenName = await _showPackagedNameDialog(
        title: l10n.presetNameDialogImportTitle,
        initialName: stripped.isNotEmpty ? stripped : rawName,
        allowOverwriteCustom: true,
      );
      if (chosenName == null || !mounted) return;

      final updated = await PresetStore.instance.importPresetJson(
        validated,
        overrideName: chosenName,
        overwriteExisting: true,
        overrideFile: widget.storeOverrideFile,
      );
      if (!mounted) return;
      final validIds = updated.map((p) => p.id).toSet();
      setState(() {
        final removedIds = _thumbImages.keys
            .where((id) => !id.startsWith('temp_') && !validIds.contains(id))
            .toList();
        for (final id in removedIds) {
          _thumbImages.remove(id)?.dispose();
        }
        _presets = updated;
        _error = null;
      });
      _scheduleThumbnails();
    } catch (e) {
      if (!mounted) return;
      setState(() => _error = e.toString());
    }
  }

  Future<void> _renamePackaged(FilmPreset preset, AppLocalizations l10n) async {
    final nextName = await _showPackagedNameDialog(
      title: l10n.presetNameDialogRenameTitle,
      initialName: PresetStore.displayName(preset, l10n),
      excludeId: preset.id,
    );
    if (nextName == null || !mounted) return;
    final updated = await PresetStore.instance.renamePreset(
      preset.id,
      nextName,
      overrideFile: widget.storeOverrideFile,
    );
    if (!mounted) return;
    setState(() => _presets = updated);
  }

  void _startInlineTempRename(FilmPreset preset) {
    setState(() {
      _renamingTempId = preset.id;
      _renameCtrl.text = preset.name;
      _renameCtrl.selection = TextSelection(baseOffset: 0, extentOffset: preset.name.length);
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _renamingTempId == preset.id) {
        _renameFocus.requestFocus();
      }
    });
  }

  void _commitTempRename(String id) {
    final nextName = _renameCtrl.text.trim();
    setState(() => _renamingTempId = null);
    if (nextName.isEmpty) return;
    widget.onRenameTemporaryPreset(id, nextName);
  }

  Future<void> _deletePackagedPreset(String id) async {
    final updated = await PresetStore.instance.deletePreset(
      id,
      overrideFile: widget.storeOverrideFile,
    );
    if (!mounted) return;
    setState(() {
      _presets = updated;
      if (_previewingPresetId == id) {
        _previewingPresetId = null;
      }
      _thumbImages.remove(id)?.dispose();
    });
  }

  void _selectForPreview(FilmPreset preset) {
    setState(() => _previewingPresetId = preset.id);
    widget.onPreviewLayers?.call(
      preset.layers.map((l) => l.copyWith(collapsed: true)).toList(),
    );
  }

  Widget _buildPresetActionButton({
    required Key key,
    required IconData icon,
    required String tooltip,
    required ThemeData theme,
    VoidCallback? onTap,
    bool accent = false,
  }) {
    final enabled = onTap != null;
    final borderColor = !enabled
        ? theme.disabledColor.withValues(alpha: 0.28)
        : accent
            ? theme.colorScheme.primary
            : theme.dividerColor.withValues(alpha: 0.85);
    final bgColor = accent && enabled
        ? theme.colorScheme.primary.withValues(alpha: 0.14)
        : Colors.transparent;
    final fgColor = !enabled
        ? theme.disabledColor
        : accent
            ? theme.colorScheme.primary
            : theme.iconTheme.color;

    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          key: key,
          borderRadius: BorderRadius.circular(8),
          onTap: onTap,
          child: Container(
            width: 34,
            height: 34,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: bgColor,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: borderColor, width: accent ? 1.4 : 1.15),
            ),
            child: Icon(icon, size: 18, color: fgColor),
          ),
        ),
      ),
    );
  }

  Widget _buildPresetRow({
    required FilmPreset preset,
    required bool isTemporary,
    required bool isDark,
    required ThemeData theme,
    required AppLocalizations l10n,
  }) {
    final isBuiltin = !isTemporary && PresetStore.isBuiltin(preset);
    final displayName = isTemporary ? preset.name : PresetStore.displayName(preset, l10n);
    final isPreviewing = _previewingPresetId == preset.id;
    final thumbImg = _thumbImages[preset.id];
    final isRenamingInline = isTemporary && _renamingTempId == preset.id;

    return Container(
      margin: const EdgeInsets.only(bottom: 7),
      padding: const EdgeInsets.all(6),
      decoration: BoxDecoration(
        color: isPreviewing
            ? theme.colorScheme.primary.withValues(alpha: isDark ? 0.16 : 0.08)
            : isDark
                ? Colors.white.withValues(alpha: 0.03)
                : Colors.black.withValues(alpha: 0.03),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: isPreviewing
              ? theme.colorScheme.primary
              : theme.dividerColor.withValues(alpha: 0.7),
          width: isPreviewing ? 1.5 : 1,
        ),
      ),
      child: Row(
        children: [
          Expanded(
            child: Material(
              color: Colors.transparent,
              child: InkWell(
                key: ValueKey<String>('preset_row_${preset.id}'),
                borderRadius: BorderRadius.circular(8),
                onTap: () => _selectForPreview(preset),
                child: Row(
                  children: [
                    ClipRRect(
                      borderRadius: BorderRadius.circular(7),
                      child: SizedBox(
                        width: 56,
                        height: 44,
                        child: thumbImg != null
                            ? RawImage(image: thumbImg, fit: BoxFit.cover)
                            : Container(
                                color: isDark ? Colors.white10 : Colors.black12,
                                alignment: Alignment.center,
                                child: const Icon(Icons.photo_filter_outlined, size: 18),
                              ),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          if (isRenamingInline)
                            TextField(
                              controller: _renameCtrl,
                              focusNode: _renameFocus,
                              decoration: const InputDecoration(
                                isDense: true,
                                contentPadding: EdgeInsets.symmetric(horizontal: 6, vertical: 4),
                                border: OutlineInputBorder(),
                              ),
                              onSubmitted: (_) => _commitTempRename(preset.id),
                              onTapOutside: (_) => _commitTempRename(preset.id),
                            )
                          else
                            Text(
                              displayName,
                              style: theme.textTheme.bodyMedium?.copyWith(
                                fontSize: 13,
                                fontWeight: isPreviewing ? FontWeight.w600 : FontWeight.w500,
                              ),
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          const SizedBox(height: 4),
                          Row(
                            children: [
                              if (isBuiltin)
                                Container(
                                  margin: const EdgeInsets.only(right: 6),
                                  padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                                  decoration: BoxDecoration(
                                    color: theme.colorScheme.primary.withValues(alpha: 0.16),
                                    borderRadius: BorderRadius.circular(4),
                                  ),
                                  child: Text(
                                    l10n.builtinPresetTag,
                                    style: TextStyle(
                                      fontSize: 10,
                                      color: theme.colorScheme.primary,
                                    ),
                                  ),
                                ),
                              Text(
                                '${preset.layers.length}',
                                style: theme.textTheme.bodySmall?.copyWith(fontSize: 11),
                              ),
                            ],
                          ),
                        ],
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
          const SizedBox(width: 6),
          if (isPreviewing) ...[
            _buildPresetActionButton(
              key: ValueKey<String>('preset_apply_${preset.id}'),
              icon: Icons.check,
              tooltip: l10n.applyPreset,
              theme: theme,
              accent: true,
              onTap: () => widget.onApplyLayers(
                preset.layers.map((l) => l.copyWith(collapsed: true)).toList(),
              ),
            ),
            const SizedBox(width: 4),
          ],
          _buildPresetActionButton(
            key: ValueKey<String>('preset_rename_${preset.id}'),
            icon: Icons.edit_outlined,
            tooltip: l10n.renamePreset,
            theme: theme,
            onTap: isBuiltin
                ? null
                : (isTemporary
                    ? () => _startInlineTempRename(preset)
                    : () => _renamePackaged(preset, l10n)),
          ),
          const SizedBox(width: 4),
          TwoTapConfirmIconButton(
            key: ValueKey<String>('preset_delete_${preset.id}'),
            icon: Icons.delete_outline,
            tooltip: l10n.layerDelete,
            armedTooltip: l10n.deleteConfirmHint,
            enabled: !isBuiltin,
            size: 34,
            iconSize: 18,
            resetToken: isTemporary ? widget.temporaryPresets.length : _presets.length,
            onConfirmed: () {
              if (isTemporary) {
                if (_previewingPresetId == preset.id) {
                  setState(() => _previewingPresetId = null);
                }
                widget.onDeleteTemporaryPreset(preset.id);
              } else {
                _deletePackagedPreset(preset.id);
              }
            },
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;

    return ListView(
      padding: const EdgeInsets.fromLTRB(12, 10, 12, 12),
      children: [
        // 1. Temporary Lightplates group (in-session only)
        Row(
          children: [
            Expanded(
              child: Text(
                l10n.temporaryLightplatesTitle,
                style: theme.textTheme.titleMedium?.copyWith(fontSize: 14),
              ),
            ),
            Tooltip(
              message: l10n.temporaryLightplatesTitle,
              child: OutlinedButton(
                key: const ValueKey<String>('preset_add_temp_btn'),
                onPressed: widget.onAddTemporaryPreset,
                style: OutlinedButton.styleFrom(
                  minimumSize: const Size(34, 32),
                  padding: const EdgeInsets.symmetric(horizontal: 10),
                  shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                ),
                child: const Icon(Icons.add, size: 18),
              ),
            ),
          ],
        ),
        const SizedBox(height: 8),
        if (widget.temporaryPresets.isEmpty)
          Padding(
            padding: const EdgeInsets.only(bottom: 10),
            child: Text(
              l10n.noTemporaryLightplates,
              style: theme.textTheme.bodySmall?.copyWith(fontSize: 11.5),
            ),
          )
        else
          for (final temp in widget.temporaryPresets)
            _buildPresetRow(
              preset: temp,
              isTemporary: true,
              isDark: isDark,
              theme: theme,
              l10n: l10n,
            ),

        const Divider(height: 18),

        // 2. Packaged Lightplates group (persistent, no duplicate names)
        Row(
          children: [
            Expanded(
              child: Text(
                l10n.packagedLightplatesTitle,
                style: theme.textTheme.titleMedium?.copyWith(fontSize: 14),
              ),
            ),
            Tooltip(
              message: l10n.saveCurrentAsPreset,
              child: OutlinedButton(
                key: const ValueKey<String>('preset_save_pm_btn'),
                onPressed: _exportPackagedPreset,
                style: OutlinedButton.styleFrom(
                  minimumSize: const Size(34, 32),
                  padding: const EdgeInsets.symmetric(horizontal: 10),
                  shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                ),
                child: const Icon(Icons.save_alt, size: 17),
              ),
            ),
            const SizedBox(width: 6),
            Tooltip(
              message: l10n.importPmFile,
              child: OutlinedButton(
                key: const ValueKey<String>('preset_import_pm_btn'),
                onPressed: _importPm,
                style: OutlinedButton.styleFrom(
                  minimumSize: const Size(34, 32),
                  padding: const EdgeInsets.symmetric(horizontal: 10),
                  shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                ),
                child: const Icon(Icons.file_open_outlined, size: 17),
              ),
            ),
          ],
        ),
        if (_error != null) ...[
          const SizedBox(height: 6),
          Text(
            _error!,
            style: TextStyle(color: theme.colorScheme.error, fontSize: 11.5),
          ),
        ],
        const SizedBox(height: 8),
        if (_loading)
          const Padding(
            padding: EdgeInsets.symmetric(vertical: 20),
            child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
          )
        else if (_presets.isEmpty)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 16),
            child: Center(child: Text(l10n.noPresets)),
          )
        else
          for (final p in _presets)
            _buildPresetRow(
              preset: p,
              isTemporary: false,
              isDark: isDark,
              theme: theme,
              l10n: l10n,
            ),
      ],
    );
  }
}

class _PackagedNameDialog extends StatefulWidget {
  final String title;
  final String initialName;
  final List<FilmPreset> presets;
  final String? excludeId;
  final bool allowOverwriteCustom;

  const _PackagedNameDialog({
    required this.title,
    required this.initialName,
    required this.presets,
    this.excludeId,
    this.allowOverwriteCustom = false,
  });

  @override
  State<_PackagedNameDialog> createState() => _PackagedNameDialogState();
}

class _PackagedNameDialogState extends State<_PackagedNameDialog> {
  late final TextEditingController _ctrl;

  @override
  void initState() {
    super.initState();
    _ctrl = TextEditingController(text: widget.initialName)
      ..selection = TextSelection(
        baseOffset: 0,
        extentOffset: widget.initialName.length,
      );
  }

  @override
  void dispose() {
    _ctrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final trimmed = _ctrl.text.trim();
    final isEmpty = trimmed.isEmpty;
    final dup = isEmpty
        ? null
        : PresetStore.findDuplicate(
            trimmed,
            widget.presets,
            l10n,
            excludeId: widget.excludeId,
          );
    final isBuiltinDup = dup != null && PresetStore.isBuiltin(dup);
    final isCustomDup = dup != null && !isBuiltinDup;
    final isOverwrite = isCustomDup && widget.allowOverwriteCustom;
    final String? errText = isEmpty
        ? l10n.presetNameEmptyError
        : ((isBuiltinDup || (isCustomDup && !widget.allowOverwriteCustom))
            ? l10n.presetNameDuplicateError
            : null);
    final canSubmit = !isEmpty && !isBuiltinDup && (widget.allowOverwriteCustom || !isCustomDup);

    return AlertDialog(
      title: Text(widget.title, style: const TextStyle(fontSize: 16)),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          TextField(
            key: const ValueKey<String>('packaged_name_dialog_field'),
            controller: _ctrl,
            autofocus: true,
            decoration: InputDecoration(
              hintText: l10n.presetNameHint,
              errorText: errText,
              helperText: isOverwrite ? l10n.presetNameOverwriteHint : null,
              helperMaxLines: 2,
              helperStyle: isOverwrite
                  ? TextStyle(color: theme.colorScheme.error, fontSize: 11.5)
                  : null,
              border: const OutlineInputBorder(),
              isDense: true,
            ),
            onChanged: (_) => setState(() {}),
            onSubmitted: (_) {
              if (canSubmit) Navigator.of(context).pop(trimmed);
            },
          ),
        ],
      ),
      actions: [
        TextButton(
          key: const ValueKey<String>('packaged_name_dialog_cancel'),
          onPressed: () => Navigator.of(context).pop(),
          child: Text(l10n.cancelSelect),
        ),
        FilledButton(
          key: const ValueKey<String>('packaged_name_dialog_confirm'),
          style: isOverwrite
              ? FilledButton.styleFrom(
                  backgroundColor: theme.colorScheme.error,
                  foregroundColor: theme.colorScheme.onError,
                )
              : null,
          onPressed: canSubmit ? () => Navigator.of(context).pop(trimmed) : null,
          child: Text(isOverwrite ? l10n.presetOverwriteBtn : l10n.okBtn),
        ),
      ],
    );
  }
}

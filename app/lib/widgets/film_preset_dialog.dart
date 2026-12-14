import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../services/preset_store.dart';

class FilmPresetDialog extends StatefulWidget {
  const FilmPresetDialog({
    super.key,
    required this.currentLayers,
    required this.onApplyLayers,
    this.currentInputLumaCurve,
    this.currentDynamicRangeStops,
  });

  final List<LayerItem> currentLayers;
  final ValueChanged<List<LayerItem>> onApplyLayers;
  final Curve1D? currentInputLumaCurve;
  final double? currentDynamicRangeStops;

  @override
  State<FilmPresetDialog> createState() => _FilmPresetDialogState();
}

class _FilmPresetDialogState extends State<FilmPresetDialog> {
  final TextEditingController _nameController = TextEditingController();
  List<FilmPreset> _presets = [];
  bool _loading = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    _nameController.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    final list = await PresetStore.instance.loadPresets();
    if (!mounted) return;
    setState(() {
      _presets = list;
      _loading = false;
    });
  }

  Future<void> _saveAndExportPm() async {
    final name = _nameController.text.trim().isEmpty
        ? 'Preset ${DateTime.now().hour}:${DateTime.now().minute}'
        : _nameController.text.trim();

    String? outPath;
    try {
      outPath = await FilePicker.platform.saveFile(
        dialogTitle: name,
        fileName: '$name.pm',
        type: FileType.custom,
        allowedExtensions: const ['pm'],
      );
    } catch (_) {
      // On Android or headless tests, saveFile might not be picked; still save in-app.
    }

    final updated = await PresetStore.instance.saveAndExportPreset(
      name: name,
      layers: widget.currentLayers,
      inputLumaCurve: widget.currentInputLumaCurve,
      dynamicRangeStops: widget.currentDynamicRangeStops,
      exportFilePath: outPath,
    );
    if (!mounted) return;
    _nameController.clear();
    setState(() {
      _presets = updated;
      _error = null;
    });
  }

  Future<void> _importPm() async {
    try {
      final res = await FilePicker.platform.pickFiles(
        type: FileType.custom,
        allowedExtensions: const ['pm', 'json'],
      );
      final path = res?.files.single.path;
      if (path == null) return;
      final updated = await PresetStore.instance.importPresetFromFile(path);
      if (!mounted) return;
      setState(() {
        _presets = updated;
        _error = null;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _error = e.toString());
    }
  }

  Future<void> _deletePreset(String id) async {
    final updated = await PresetStore.instance.deletePreset(id);
    if (!mounted) return;
    setState(() => _presets = updated);
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    return AlertDialog(
      title: Text(l10n.filmModalTitle),
      content: SizedBox(
        width: 500,
        height: 360,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Expanded(
                  child: TextField(
                    controller: _nameController,
                    decoration: InputDecoration(
                      hintText: l10n.presetNameHint,
                      isDense: true,
                      border: const OutlineInputBorder(),
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                FilledButton(
                  onPressed: _saveAndExportPm,
                  child: Text(l10n.saveCurrentAsPreset),
                ),
                const SizedBox(width: 8),
                OutlinedButton(
                  onPressed: _importPm,
                  child: Text(l10n.importPmFile),
                ),
              ],
            ),
            if (_error != null) ...[
              const SizedBox(height: 6),
              Text(_error!, style: TextStyle(color: theme.colorScheme.error, fontSize: 12)),
            ],
            const SizedBox(height: 12),
            Expanded(
              child: _loading
                  ? const Center(child: CircularProgressIndicator())
                  : _presets.isEmpty
                      ? Center(child: Text(l10n.noPresets))
                      : ListView.separated(
                          itemCount: _presets.length,
                          separatorBuilder: (_, _) => const Divider(height: 1),
                          itemBuilder: (_, idx) {
                            final preset = _presets[idx];
                            return ListTile(
                              dense: true,
                              title: Text(PresetStore.displayName(preset, l10n)),
                              subtitle: Text('${preset.layers.length} layers'),
                              trailing: Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  TextButton(
                                    onPressed: () {
                                      widget.onApplyLayers(preset.layers);
                                      Navigator.of(context).pop();
                                    },
                                    child: Text(l10n.applyPreset),
                                  ),
                                  if (!PresetStore.isBuiltin(preset))
                                    IconButton(
                                      icon: const Icon(Icons.delete_outline, size: 18),
                                      onPressed: () => _deletePreset(preset.id),
                                    ),
                                ],
                              ),
                            );
                          },
                        ),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: Text(l10n.curveCancel),
        ),
      ],
    );
  }
}

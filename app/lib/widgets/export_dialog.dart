import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../services/app_settings_store.dart';
import '../services/export_queue_service.dart';
import '../services/export_service.dart';
import '../services/library_store.dart';
import '../services/storage_service.dart';
import 'tactile_ruler_slider.dart';

class ExportDialog extends StatefulWidget {
  const ExportDialog({
    super.key,
    required this.items,
    required this.defaultColorSpace,
    this.settingsFileOverride,
  });

  final List<PhotoLibraryItem> items;
  final OutputColorSpace defaultColorSpace;
  final File? settingsFileOverride;

  @override
  State<ExportDialog> createState() => _ExportDialogState();
}

class _ExportDialogState extends State<ExportDialog> {
  late ExportSettings _settings;
  String _destLabel = 'Pictures/Photon Meteor';
  bool _exporting = false;
  int _doneCount = 0;
  String? _error;

  @override
  void initState() {
    super.initState();
    final immediate = ExportService.instance.loadCachedOrOverride(widget.settingsFileOverride);
    _settings = immediate ?? ExportSettings(colorSpace: widget.defaultColorSpace);
    if (Platform.isWindows &&
        _settings.windowsOutputDir != null &&
        _settings.windowsOutputDir!.isNotEmpty) {
      _destLabel = _settings.windowsOutputDir!;
    }
    _initDefaultsAndSaved();
  }

  Future<void> _initDefaultsAndSaved() async {
    final saved = await ExportService.instance.loadSavedSettings(
      overrideFile: widget.settingsFileOverride,
    );
    String? defaultDir;
    try {
      if (Platform.isWindows) {
        final appSettings = await AppSettingsStore.instance.load();
        defaultDir = await StorageService.instance
            .resolveWindowsExportDir(appSettings.windowsLightplateDir);
      } else {
        defaultDir = await StorageService.instance.defaultPicturesPhotonMeteorDir();
      }
    } catch (_) {}
    if (!mounted) return;

    setState(() {
      var next = saved ?? _settings;
      if (Platform.isWindows) {
        final savedDir = next.windowsOutputDir;
        if (savedDir != null && savedDir.isNotEmpty && Directory(savedDir).existsSync()) {
          _destLabel = savedDir;
        } else if (defaultDir != null && defaultDir.isNotEmpty) {
          _destLabel = defaultDir;
          next = next.copyWith(windowsOutputDir: defaultDir);
        }
      } else if (defaultDir != null && defaultDir.isNotEmpty) {
        _destLabel = defaultDir;
      }
      _settings = next;
    });
  }

  void _updateSettings(ExportSettings next) {
    setState(() => _settings = next);
    ExportService.instance.saveSettings(
      next,
      overrideFile: widget.settingsFileOverride,
    );
  }

  Future<void> _pickWindowsDir() async {
    final picked = await FilePicker.platform.getDirectoryPath();
    if (picked == null || !mounted) return;
    _destLabel = picked;
    _updateSettings(_settings.copyWith(windowsOutputDir: picked));
  }

  Future<void> _startExport() async {
    final l10n = AppLocalizations.of(context)!;
    await ExportService.instance.saveSettings(
      _settings,
      overrideFile: widget.settingsFileOverride,
    );
    if (!mounted) return;
    ExportQueueService.instance.configureNotificationLabels(
      title: l10n.exportQueueNotificationTitle,
      bodyBuilder: (n) => l10n.exportQueueNotificationBody(n),
    );
    if (Platform.isAndroid) {
      await ExportQueueService.instance.requestNotificationPermission();
    }
    if (!mounted) return;
    ExportQueueService.instance.enqueueBatch(
      widget.items.map(
        (it) => ExportQueueTask(
          item: it,
          settings: _settings,
        ),
      ),
    );
    Navigator.of(context).pop(true);
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text(l10n.exportQueuedMsg(widget.items.length))),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final showQuality = _settings.format == ExportFormat.jpeg ||
        _settings.format == ExportFormat.ultraHdrJpeg;

    return AlertDialog(
      title: Text(l10n.exportDialogTitle),
      content: SizedBox(
        width: 480,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(l10n.exportFormatLabel, style: theme.textTheme.bodySmall),
              const SizedBox(height: 8),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: ExportFormat.values.map((fmt) {
                  final sel = _settings.format == fmt;
                  return ChoiceChip(
                    label: Text(fmt.label),
                    selected: sel,
                    onSelected: _exporting
                        ? null
                        : (_) => _updateSettings(_settings.copyWith(format: fmt)),
                  );
                }).toList(),
              ),
              const SizedBox(height: 14),
              if (showQuality) ...[
                TactileRulerSlider(
                  label: l10n.exportQualityLabel,
                  value: _settings.quality.toDouble(),
                  min: 50.0,
                  max: 100.0,
                  defaultValue: 97.0,
                  precision: 0,
                  suffix: '%',
                  divisions: 25,
                  enabled: !_exporting,
                  onChanged: (v) => _updateSettings(_settings.copyWith(quality: v.round())),
                  onChangeEnd: (v) => _updateSettings(_settings.copyWith(quality: v.round())),
                ),
              ],
              const SizedBox(height: 8),
              SwitchListTile(
                dense: true,
                contentPadding: EdgeInsets.zero,
                title: Text(l10n.exportKeepMetadata),
                value: _settings.keepMetadata,
                onChanged: _exporting
                    ? null
                    : (v) => _updateSettings(_settings.copyWith(keepMetadata: v)),
              ),
              SwitchListTile(
                dense: true,
                contentPadding: EdgeInsets.zero,
                title: Text(l10n.exportKeepGps),
                value: _settings.keepMetadata && _settings.keepGps,
                onChanged: (_exporting || !_settings.keepMetadata)
                    ? null
                    : (v) => _updateSettings(_settings.copyWith(keepGps: v)),
              ),
              const SizedBox(height: 8),
              Row(
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(l10n.exportDestination, style: theme.textTheme.bodySmall),
                        const SizedBox(height: 2),
                        Text(
                          _destLabel,
                          style: theme.textTheme.bodyMedium?.copyWith(fontSize: 12),
                          overflow: TextOverflow.ellipsis,
                        ),
                      ],
                    ),
                  ),
                  if (Platform.isWindows)
                    OutlinedButton(
                      onPressed: _exporting ? null : _pickWindowsDir,
                      child: Text(l10n.exportChangeFolder),
                    ),
                ],
              ),
              if (_exporting) ...[
                const SizedBox(height: 14),
                LinearProgressIndicator(
                  value: widget.items.isEmpty ? null : _doneCount / widget.items.length,
                ),
                const SizedBox(height: 6),
                Text(
                  l10n.exportingProgress(_doneCount, widget.items.length),
                  style: theme.textTheme.bodySmall,
                ),
              ],
              if (_error != null) ...[
                const SizedBox(height: 8),
                Text(_error!, style: TextStyle(color: theme.colorScheme.error, fontSize: 12)),
              ],
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: _exporting ? null : () => Navigator.of(context).pop(false),
          child: Text(l10n.curveCancel),
        ),
        FilledButton(
          onPressed: _exporting ? null : _startExport,
          child: Text(l10n.exportStart),
        ),
      ],
    );
  }
}

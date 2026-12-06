import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../services/app_settings_store.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/share_intent_service.dart';
import '../services/storage_service.dart';
import '../widgets/copy_paste_sections_dialog.dart';
import '../widgets/export_dialog.dart';
import '../widgets/two_tap_confirm_icon_button.dart';
import 'editor_page.dart';

class _CopiedClipboard {
  const _CopiedClipboard({required this.sourceItemId, required this.document});
  final String sourceItemId;
  final EditDocument document;
}

class HomePage extends StatefulWidget {
  const HomePage({
    super.key,
    required this.themeMode,
    required this.overrideLocale,
    required this.onThemeChanged,
    required this.onLocaleChanged,
    this.previewQuality,
    this.onPreviewQualityChanged,
    this.defaultBinning,
    this.onDefaultBinningChanged,
    this.windowsLightplateDir,
    this.onWindowsLightplateDirChanged,
    this.enableNativeBridge = true,
    this.initialItems,
    this.initialSharedUris,
  });

  final ThemeMode themeMode;
  final Locale? overrideLocale;
  final ValueChanged<ThemeMode> onThemeChanged;
  final ValueChanged<Locale?> onLocaleChanged;
  final PreviewQuality? previewQuality;
  final ValueChanged<PreviewQuality>? onPreviewQualityChanged;
  final DefaultBinningPreference? defaultBinning;
  final ValueChanged<DefaultBinningPreference>? onDefaultBinningChanged;
  final String? windowsLightplateDir;
  final ValueChanged<String?>? onWindowsLightplateDirChanged;
  final bool enableNativeBridge;
  final List<PhotoLibraryItem>? initialItems;
  final List<String>? initialSharedUris;

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  final ShareIntentService _shareService = ShareIntentService();
  List<PhotoLibraryItem> _items = [];
  bool _loading = true;
  bool _selectionMode = false;
  final Set<String> _selectedIds = {};
  _CopiedClipboard? _clipboard;
  final List<String> _thumbQueue = [];
  bool _thumbWorkerActive = false;
  late PreviewQuality _previewQuality =
      widget.previewQuality ?? PreviewQuality.platformDefault;
  late DefaultBinningPreference _defaultBinning =
      widget.defaultBinning ?? DefaultBinningPreference.auto12Mp;
  late String? _windowsLightplateDir = widget.windowsLightplateDir;

  @override
  void initState() {
    super.initState();
    _init();
  }

  @override
  void didUpdateWidget(covariant HomePage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.previewQuality != null && widget.previewQuality != _previewQuality) {
      _previewQuality = widget.previewQuality!;
    }
    if (widget.defaultBinning != null && widget.defaultBinning != _defaultBinning) {
      _defaultBinning = widget.defaultBinning!;
    }
    if (widget.windowsLightplateDir != oldWidget.windowsLightplateDir) {
      _windowsLightplateDir = widget.windowsLightplateDir;
    }
  }

  Future<void> _init() async {
    if (widget.initialItems != null) {
      setState(() {
        _items = List<PhotoLibraryItem>.from(widget.initialItems!);
        _loading = false;
      });
    } else {
      final loaded = await LibraryStore.instance.loadAll();
      if (!mounted) return;
      setState(() {
        _items = loaded;
        _loading = false;
      });
    }

    if (widget.initialSharedUris != null && widget.initialSharedUris!.isNotEmpty) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          _handleIncomingSharedUris(widget.initialSharedUris!);
        }
      });
    }

    if (widget.enableNativeBridge) {
      _listenSharedIntents();
    }
  }

  Future<void> _listenSharedIntents() async {
    _shareService.listen((uris) {
      _handleIncomingSharedUris(uris);
    });
    final initial = await _shareService.fetchInitialSharedUris();
    if (initial.isNotEmpty) {
      await _handleIncomingSharedUris(initial);
    }
  }

  Future<void> _handleIncomingSharedUris(List<String> uris) async {
    final cleaned = uris.map((u) => u.trim()).where((u) => u.isNotEmpty).toList();
    if (cleaned.isEmpty) return;

    late final List<PhotoLibraryItem> updated;
    if (widget.initialItems != null) {
      final now = DateTime.now().millisecondsSinceEpoch;
      final list = List<PhotoLibraryItem>.from(_items);
      for (var i = 0; i < cleaned.length; i++) {
        final src = cleaned[i];
        if (list.any((it) => it.sourcePath == src)) continue;
        final seg = src.split(RegExp(r'[/\\]')).last;
        list.insert(
          0,
          PhotoLibraryItem(
            id: 'shared_${now}_$i',
            sourcePath: src,
            displayName: seg.isEmpty ? 'photo_$i' : seg,
            importedAtMs: now + i,
            document: EditDocument.defaults(
              pixelBinning: _defaultBinning == DefaultBinningPreference.auto12Mp
                  ? PixelBinningMode.original
                  : _defaultBinning.resolveForImageSize(0, 0),
            ),
            isRaw: LibraryStore.looksLikeRaw(src),
          ),
        );
      }
      updated = list;
    } else {
      var binningPref = _defaultBinning;
      if (widget.enableNativeBridge && widget.defaultBinning == null) {
        final loadedSettings = await AppSettingsStore.instance.load();
        binningPref = loadedSettings.defaultBinning;
        if (mounted) {
          setState(() => _defaultBinning = binningPref);
        }
      }
      updated = await LibraryStore.instance.importPaths(
        cleaned,
        binningPreference: binningPref,
      );
    }

    if (!mounted) return;
    setState(() => _items = updated);

    if (cleaned.length > 1) {
      if (widget.enableNativeBridge) {
        _enqueueThumbnails(
          cleaned
              .map((u) => updated.where((it) => it.sourcePath == u).firstOrNull)
              .whereType<PhotoLibraryItem>(),
        );
      }
      Navigator.of(context).popUntil((route) => route.isFirst);
      final l10n = AppLocalizations.of(context);
      if (l10n != null) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.importedSharedPhotosMsg(cleaned.length))),
        );
      }
      return;
    }

    final first = updated.firstWhere(
      (it) => it.sourcePath == cleaned.first,
      orElse: () => updated.first,
    );
    if (widget.enableNativeBridge) {
      _enqueueThumbnails([first]);
    }
    await _openPhoto(first);
  }

  static const _supportedImportExtensions = [
    'jpg',
    'jpeg',
    'jif',
    'jfif',
    'png',
    'tif',
    'tiff',
    'bmp',
    'webp',
    'arw',
    'dng',
    'cr2',
    'cr3',
    'crw',
    'nef',
    'nrw',
    'raf',
    'orf',
    'ori',
    'rw2',
    'pef',
    'srw',
    '3fr',
    'fff',
    'iiq',
    'rwl',
    'erf',
    'mrw',
    'x3f',
    'mos',
    'kdc',
    'dcr',
    'sr2',
    'srf',
  ];

  Future<void> _importPhotos({bool forceFilePicker = false}) async {
    List<String> paths = [];
    if (Platform.isAndroid && !forceFilePicker) {
      final picked = await StorageService.instance.pickPhotosAndroidPhotoPicker();
      if (picked != null) {
        paths = picked.where((p) => p.trim().isNotEmpty).toList();
      } else {
        forceFilePicker = true;
      }
    }

    if (!Platform.isAndroid || forceFilePicker) {
      final res = await FilePicker.platform.pickFiles(
        allowMultiple: true,
        type: Platform.isWindows ? FileType.custom : FileType.any,
        allowedExtensions: Platform.isWindows ? _supportedImportExtensions : null,
      );
      if (res == null) return;
      paths = res.paths.whereType<String>().where((p) => p.trim().isNotEmpty).toList();
    }

    if (paths.isEmpty) return;
    final updated = await LibraryStore.instance.importPaths(
      paths,
      binningPreference: _defaultBinning,
    );
    if (!mounted) return;
    setState(() => _items = updated);
    if (widget.enableNativeBridge) {
      _enqueueThumbnails(
        paths
            .map((p) => updated.where((e) => e.sourcePath == p).firstOrNull)
            .whereType<PhotoLibraryItem>(),
      );
    }
  }

  Future<void> _importReference() async {
    final path = await StorageService.instance.ensureEmbeddedReferencePath();
    final updated = await LibraryStore.instance.importPaths(
      [path],
      binningPreference: _defaultBinning,
    );
    if (!mounted) return;
    setState(() => _items = updated);
    final item = updated.where((e) => e.sourcePath == path).firstOrNull;
    if (item != null) {
      if (widget.enableNativeBridge) {
        _enqueueThumbnails([item]);
      }
      await _openPhoto(item);
    }
  }

  void _enqueueThumbnails(Iterable<PhotoLibraryItem> items) {
    for (final it in items) {
      if (!_thumbQueue.contains(it.id)) {
        _thumbQueue.add(it.id);
      }
    }
    if (!_thumbWorkerActive) {
      _drainThumbQueue();
    }
  }

  Future<void> _drainThumbQueue() async {
    _thumbWorkerActive = true;
    try {
      while (_thumbQueue.isNotEmpty && mounted) {
        final nextId = _thumbQueue.removeAt(0);
        final current = _items.where((e) => e.id == nextId).firstOrNull;
        if (current == null) continue;
        await _refreshItemThumbnail(current);
      }
    } finally {
      _thumbWorkerActive = false;
    }
  }

  Future<void> _refreshItemThumbnail(PhotoLibraryItem item) async {
    final refreshed = await LibraryStore.instance.refreshThumbnail(item);
    if (!mounted) return;
    final idx = _items.indexWhere((e) => e.id == item.id);
    if (idx >= 0) {
      setState(() => _items[idx] = refreshed);
      if (widget.initialItems == null) {
        await LibraryStore.instance.saveAll(_items);
      }
    }
  }

  Future<void> _openPhoto(PhotoLibraryItem item) async {
    final l10n = AppLocalizations.of(context)!;
    final exists = await StorageService.instance.checkOriginalExists(item.sourcePath);
    if (!mounted) return;
    if (!exists) {
      await showDialog<void>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: Text(l10n.originalMissingTitle),
          content: Text(l10n.originalMissingBody(item.sourcePath)),
          actions: [
            FilledButton(
              onPressed: () => Navigator.of(ctx).pop(),
              child: Text(l10n.okBtn),
            ),
          ],
        ),
      );
      return;
    }

    var savedAnyChange = false;
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => EditorPage(
          photoPath: item.sourcePath,
          photoTitle: item.displayName,
          initialDocument: item.document,
          previewQuality: _previewQuality,
          defaultBinning: _defaultBinning,
          windowsLightplateDir: _windowsLightplateDir,
          enableNativeBridge: widget.enableNativeBridge,
          onDocumentChanged: (doc) {
            savedAnyChange = true;
            final idx = _items.indexWhere((e) => e.id == item.id);
            if (idx >= 0) {
              _items[idx] = _items[idx].copyWith(document: doc);
              if (widget.initialItems == null) {
                LibraryStore.instance.saveAll(_items);
              }
              if (widget.enableNativeBridge) {
                _enqueueThumbnails([_items[idx]]);
              }
            }
          },
        ),
      ),
    );

    if (!mounted) return;
    if (savedAnyChange) {
      setState(() {});
    }
  }

  void _exitSelectionMode() {
    setState(() {
      _selectionMode = false;
      _selectedIds.clear();
      _clipboard = null;
    });
  }

  void _invertSelection() {
    final copiedId = _clipboard?.sourceItemId;
    setState(() {
      final allEligible = _items.map((e) => e.id).where((id) => id != copiedId);
      final next = <String>{};
      for (final id in allEligible) {
        if (!_selectedIds.contains(id)) {
          next.add(id);
        }
      }
      _selectedIds
        ..clear()
        ..addAll(next);
    });
  }

  void _copySelected() {
    if (_selectedIds.length != 1) return;
    final src = _items.firstWhere((e) => e.id == _selectedIds.first);
    final l10n = AppLocalizations.of(context)!;
    setState(() {
      _clipboard = _CopiedClipboard(sourceItemId: src.id, document: src.document);
      _selectedIds.remove(src.id);
    });
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(l10n.copiedEditsToast)));
  }

  Future<void> _pasteToSelected() async {
    final clip = _clipboard;
    if (clip == null || _selectedIds.isEmpty) return;
    final sections = await showDialog<CopySections>(
      context: context,
      builder: (_) => const CopyPasteSectionsDialog(isPaste: true),
    );
    if (sections == null || !mounted) return;

    final updated = <PhotoLibraryItem>[];
    final changed = <PhotoLibraryItem>[];
    for (final it in _items) {
      if (_selectedIds.contains(it.id) && it.id != clip.sourceItemId) {
        final nextDoc = LibraryStore.applyCopiedSections(
          src: clip.document,
          dst: it.document,
          sections: sections,
        );
        final nextItem = it.copyWith(document: nextDoc);
        updated.add(nextItem);
        changed.add(nextItem);
      } else {
        updated.add(it);
      }
    }
    setState(() => _items = updated);
    if (widget.initialItems == null) {
      await LibraryStore.instance.saveAll(_items);
    }
    if (widget.enableNativeBridge) {
      _enqueueThumbnails(changed);
    }
  }

  Future<void> _applyFilmPresetToSelected() async {
    if (_selectedIds.isEmpty) return;
    final presets = await PresetStore.instance.loadPresets();
    if (!mounted) return;
    final l10n = AppLocalizations.of(context)!;

    final chosen = await showDialog<FilmPreset>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(l10n.filmModalTitle),
        content: SizedBox(
          width: 380,
          height: 280,
          child: presets.isEmpty
              ? Center(child: Text(l10n.noPresets))
              : ListView.separated(
                  itemCount: presets.length,
                  separatorBuilder: (_, _) => const Divider(height: 1),
                  itemBuilder: (_, i) {
                    final p = presets[i];
                    return ListTile(
                      title: Text(PresetStore.displayName(p, l10n)),
                      subtitle: Text('${p.layers.length} layers'),
                      onTap: () => Navigator.of(ctx).pop(p),
                    );
                  },
                ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: Text(l10n.curveCancel),
          ),
        ],
      ),
    );
    if (chosen == null || !mounted) return;

    final updated = <PhotoLibraryItem>[];
    final changed = <PhotoLibraryItem>[];
    for (final it in _items) {
      if (_selectedIds.contains(it.id)) {
        final nextItem = it.copyWith(
          document: it.document.copyWith(
            layers: chosen.layers.map((l) => l.copyWith(collapsed: true)).toList(),
            imagingInitialized: true,
          ),
        );
        updated.add(nextItem);
        changed.add(nextItem);
      } else {
        updated.add(it);
      }
    }
    setState(() => _items = updated);
    if (widget.initialItems == null) {
      await LibraryStore.instance.saveAll(_items);
    }
    if (widget.enableNativeBridge) {
      _enqueueThumbnails(changed);
    }
  }

  Future<void> _exportSelected() async {
    if (_selectedIds.isEmpty) return;
    final targets = _items.where((e) => _selectedIds.contains(e.id)).toList();
    final exported = await showDialog<bool>(
      context: context,
      builder: (_) => ExportDialog(
        items: targets,
        defaultColorSpace: targets.first.document.print.outputColorSpace,
      ),
    );
    if (exported == true && mounted && widget.enableNativeBridge) {
      _enqueueThumbnails(targets);
    }
  }

  Future<void> _deleteSelected() async {
    if (_selectedIds.isEmpty) return;
    if (widget.initialItems != null) {
      setState(() {
        _items.removeWhere((e) => _selectedIds.contains(e.id));
        _selectedIds.clear();
        _selectionMode = false;
        _clipboard = null;
      });
      return;
    }
    final next = await LibraryStore.instance.deleteEditRecords(_selectedIds);
    if (!mounted) return;
    setState(() {
      _items = next;
      _selectedIds.clear();
      _selectionMode = false;
      _clipboard = null;
    });
  }

  void _openSettingsDialog() {
    final l10n = AppLocalizations.of(context)!;
    final version = widget.enableNativeBridge ? PhotonBridge.instance.engineVersion() : 'Test Mode';
    final gpu = widget.enableNativeBridge ? PhotonBridge.instance.probeGpu() : 'Test Mode';

    showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(l10n.settings),
        content: SizedBox(
          width: 380,
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Text(l10n.themeModeLabel),
                const SizedBox(height: 8),
                SegmentedButton<ThemeMode>(
                  segments: [
                    ButtonSegment(value: ThemeMode.light, label: Text(l10n.themeLight)),
                    ButtonSegment(value: ThemeMode.dark, label: Text(l10n.themeDark)),
                  ],
                  selected: {
                    Theme.of(context).brightness == Brightness.dark
                        ? ThemeMode.dark
                        : ThemeMode.light,
                  },
                  onSelectionChanged: (sel) {
                    widget.onThemeChanged(sel.first);
                    Navigator.of(ctx).pop();
                  },
                ),
                const SizedBox(height: 14),
                Text(l10n.languageLabel),
                const SizedBox(height: 8),
                DropdownButtonFormField<Locale?>(
                  initialValue: widget.overrideLocale,
                  items: [
                    DropdownMenuItem(value: null, child: Text(l10n.languageSystem)),
                    DropdownMenuItem(value: const Locale('zh'), child: Text(l10n.languageChinese)),
                    DropdownMenuItem(value: const Locale('en'), child: Text(l10n.languageEnglish)),
                  ],
                  onChanged: (loc) {
                    widget.onLocaleChanged(loc);
                    Navigator.of(ctx).pop();
                  },
                ),
                const SizedBox(height: 14),
                Text(l10n.previewQualityLabel),
                const SizedBox(height: 8),
                DropdownButtonFormField<PreviewQuality>(
                  key: const ValueKey<String>('settings_preview_quality_dropdown'),
                  initialValue: _previewQuality,
                  items: [
                    DropdownMenuItem(
                      value: PreviewQuality.performance,
                      child: Text(l10n.previewQualityPerformance),
                    ),
                    DropdownMenuItem(
                      value: PreviewQuality.balanced,
                      child: Text(l10n.previewQualityBalanced),
                    ),
                    DropdownMenuItem(
                      value: PreviewQuality.high,
                      child: Text(l10n.previewQualityHigh),
                    ),
                    DropdownMenuItem(
                      value: PreviewQuality.ultra,
                      child: Text(l10n.previewQualityUltra),
                    ),
                  ],
                  onChanged: (q) {
                    if (q == null) return;
                    setState(() => _previewQuality = q);
                    widget.onPreviewQualityChanged?.call(q);
                    Navigator.of(ctx).pop();
                  },
                ),
                const SizedBox(height: 6),
                Text(
                  l10n.previewQualityHint,
                  style: Theme.of(ctx).textTheme.bodySmall?.copyWith(
                        fontSize: 11,
                        color: Theme.of(ctx).textTheme.bodySmall?.color?.withValues(alpha: 0.72),
                      ),
                ),
                const SizedBox(height: 14),
                Text(l10n.defaultBinningLabel),
                const SizedBox(height: 8),
                DropdownButtonFormField<DefaultBinningPreference>(
                  key: const ValueKey<String>('settings_default_binning_dropdown'),
                  initialValue: _defaultBinning,
                  items: [
                    DropdownMenuItem(
                      value: DefaultBinningPreference.auto12Mp,
                      child: Text(l10n.defaultBinningAuto12Mp),
                    ),
                    DropdownMenuItem(
                      value: DefaultBinningPreference.original,
                      child: Text(l10n.pixelBinningOriginal),
                    ),
                    DropdownMenuItem(
                      value: DefaultBinningPreference.bin2x2,
                      child: Text(l10n.pixelBinning2x2),
                    ),
                    DropdownMenuItem(
                      value: DefaultBinningPreference.bin3x3,
                      child: Text(l10n.pixelBinning3x3),
                    ),
                    DropdownMenuItem(
                      value: DefaultBinningPreference.bin4x4,
                      child: Text(l10n.pixelBinning4x4),
                    ),
                  ],
                  onChanged: (pref) {
                    if (pref == null) return;
                    setState(() => _defaultBinning = pref);
                    widget.onDefaultBinningChanged?.call(pref);
                    Navigator.of(ctx).pop();
                  },
                ),
                const SizedBox(height: 6),
                Text(
                  l10n.defaultBinningHint,
                  style: Theme.of(ctx).textTheme.bodySmall?.copyWith(
                        fontSize: 11,
                        color: Theme.of(ctx).textTheme.bodySmall?.color?.withValues(alpha: 0.72),
                      ),
                ),
                if (Platform.isWindows) ...[
                  const SizedBox(height: 14),
                  StatefulBuilder(
                    builder: (sbCtx, setSbState) => Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Text(l10n.windowsLightplateDirLabel),
                        const SizedBox(height: 6),
                        FutureBuilder<String>(
                          future: StorageService.instance.resolveWindowsLightplateDir(
                            _windowsLightplateDir,
                          ),
                          builder: (_, snap) {
                            final shown = _windowsLightplateDir ?? snap.data ?? '';
                            return Text(
                              shown,
                              style: Theme.of(ctx).textTheme.bodySmall?.copyWith(fontSize: 11.5),
                              maxLines: 2,
                              overflow: TextOverflow.ellipsis,
                            );
                          },
                        ),
                        const SizedBox(height: 8),
                        Row(
                          children: [
                            OutlinedButton(
                              key: const ValueKey<String>('settings_pick_lightplate_dir_btn'),
                              onPressed: () async {
                                final picked = await FilePicker.platform.getDirectoryPath();
                                if (picked == null || picked.trim().isEmpty) return;
                                setState(() => _windowsLightplateDir = picked);
                                widget.onWindowsLightplateDirChanged?.call(picked);
                                if (sbCtx.mounted) setSbState(() {});
                              },
                              child: Text(l10n.exportChangeFolder),
                            ),
                            if (_windowsLightplateDir != null) ...[
                              const SizedBox(width: 8),
                              TextButton(
                                key: const ValueKey<String>('settings_reset_lightplate_dir_btn'),
                                onPressed: () {
                                  setState(() => _windowsLightplateDir = null);
                                  widget.onWindowsLightplateDirChanged?.call(null);
                                  if (sbCtx.mounted) setSbState(() {});
                                },
                                child: Text(l10n.windowsLightplateDirReset),
                              ),
                            ],
                          ],
                        ),
                      ],
                    ),
                  ),
                ],
                const SizedBox(height: 16),
                Text(l10n.engineVersionLabel, style: Theme.of(ctx).textTheme.bodySmall),
                Text(version, style: Theme.of(ctx).textTheme.bodyMedium),
                const SizedBox(height: 8),
                Text(l10n.gpuBackendLabel, style: Theme.of(ctx).textTheme.bodySmall),
                Text(gpu, style: Theme.of(ctx).textTheme.bodyMedium),
              ],
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: Text(l10n.okBtn),
          ),
        ],
      ),
    );
  }

  Widget _buildTopIconBtn({
    required Key key,
    required IconData icon,
    required String tooltip,
    required VoidCallback? onPressed,
    bool filled = false,
  }) {
    final theme = Theme.of(context);
    if (filled) {
      return Tooltip(
        message: tooltip,
        child: FilledButton(
          key: key,
          onPressed: onPressed,
          style: FilledButton.styleFrom(
            minimumSize: const Size(36, 34),
            padding: const EdgeInsets.symmetric(horizontal: 10),
            shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
          ),
          child: Icon(icon, size: 18),
        ),
      );
    }
    return Tooltip(
      message: tooltip,
      child: OutlinedButton(
        key: key,
        onPressed: onPressed,
        style: OutlinedButton.styleFrom(
          minimumSize: const Size(36, 34),
          padding: const EdgeInsets.symmetric(horizontal: 10),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
        ),
        child: Icon(
          icon,
          size: 18,
          color: onPressed == null ? theme.disabledColor : null,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);

    return PopScope(
      canPop: !_selectionMode,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop && _selectionMode) {
          _exitSelectionMode();
        }
      },
      child: Scaffold(
        body: SafeArea(
          child: Padding(
            padding: const EdgeInsets.all(20),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  crossAxisAlignment: CrossAxisAlignment.center,
                  children: [
                    Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Text('光子流星~', style: theme.textTheme.headlineSmall),
                        Text('Photon Meteor by github.com/Garland677', style: theme.textTheme.bodySmall),
                      ],
                    ),
                    const SizedBox(width: 12),
                    Expanded(
                      child: Align(
                        alignment: Alignment.centerRight,
                        child: SingleChildScrollView(
                          scrollDirection: Axis.horizontal,
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              if (_selectionMode) ...[
                                Text(
                                  l10n.selectedCount(_selectedIds.length),
                                  style: theme.textTheme.bodyMedium,
                                ),
                                const SizedBox(width: 8),
                                OutlinedButton(
                                  onPressed: _selectedIds.length == 1 ? _copySelected : null,
                                  child: Text(l10n.copyEdits),
                                ),
                                const SizedBox(width: 6),
                                OutlinedButton(
                                  onPressed: (_clipboard != null && _selectedIds.isNotEmpty)
                                      ? _pasteToSelected
                                      : null,
                                  child: Text(l10n.pasteEdits),
                                ),
                                const SizedBox(width: 6),
                                OutlinedButton(
                                  onPressed: _selectedIds.isNotEmpty ? _exportSelected : null,
                                  child: Text(l10n.exportBtn),
                                ),
                                const SizedBox(width: 6),
                                _buildTopIconBtn(
                                  key: const ValueKey<String>('home_apply_film_btn'),
                                  icon: Icons.photo_filter_outlined,
                                  tooltip: l10n.applyFilm,
                                  onPressed:
                                      _selectedIds.isNotEmpty ? _applyFilmPresetToSelected : null,
                                ),
                                const SizedBox(width: 6),
                                TwoTapConfirmIconButton(
                                  key: const ValueKey<String>('home_delete_edits_btn'),
                                  icon: Icons.delete_outline,
                                  tooltip: l10n.deleteEdits,
                                  armedTooltip: l10n.deleteConfirmHint,
                                  enabled: _selectedIds.isNotEmpty,
                                  resetToken: _selectedIds.length ^ (_selectionMode ? 1 : 0),
                                  onConfirmed: _deleteSelected,
                                ),
                                const SizedBox(width: 6),
                                _buildTopIconBtn(
                                  key: const ValueKey<String>('home_invert_selection_btn'),
                                  icon: Icons.flip_to_back_outlined,
                                  tooltip: l10n.invertSelection,
                                  onPressed: _items.isNotEmpty ? _invertSelection : null,
                                ),
                                const SizedBox(width: 6),
                                _buildTopIconBtn(
                                  key: const ValueKey<String>('home_exit_selection_btn'),
                                  icon: Icons.arrow_back,
                                  tooltip: l10n.cancelSelect,
                                  filled: true,
                                  onPressed: _exitSelectionMode,
                                ),
                              ] else ...[
                                GestureDetector(
                                  onLongPress: Platform.isAndroid
                                      ? () => _importPhotos(forceFilePicker: true)
                                      : null,
                                  child: FilledButton.icon(
                                    key: const ValueKey<String>('home_import_photos_btn'),
                                    onPressed: () => _importPhotos(),
                                    icon: const Icon(Icons.add_photo_alternate_outlined, size: 18),
                                    label: Text(l10n.openFileBtn),
                                  ),
                                ),
                                const SizedBox(width: 8),
                                OutlinedButton(
                                  key: const ValueKey<String>('home_import_ref_btn'),
                                  onPressed: _importReference,
                                  child: Text(l10n.openSampleRiceBtn),
                                ),
                              ],
                            ],
                          ),
                        ),
                      ),
                    ),
                    if (!_selectionMode) ...[
                      const SizedBox(width: 4),
                      IconButton(
                        key: const ValueKey<String>('home_settings_btn'),
                        tooltip: l10n.settings,
                        icon: const Icon(Icons.settings_outlined),
                        onPressed: _openSettingsDialog,
                      ),
                    ],
                  ],
                ),
                const SizedBox(height: 16),
                Expanded(
                  child: _loading
                      ? const Center(child: CircularProgressIndicator())
                      : _items.isEmpty
                          ? _buildEmptyState(l10n, theme)
                          : _buildPhotoGrid(l10n, theme),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildEmptyState(AppLocalizations l10n, ThemeData theme) {
    return Center(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(Icons.photo_library_outlined, size: 54, color: theme.colorScheme.primary),
          const SizedBox(height: 12),
          Text(l10n.libraryEmptyTitle, style: theme.textTheme.titleMedium),
          const SizedBox(height: 6),
          Text(l10n.libraryEmptySubtitle, style: theme.textTheme.bodySmall),
        ],
      ),
    );
  }

  Widget _buildPhotoGrid(AppLocalizations l10n, ThemeData theme) {
    return GridView.builder(
      gridDelegate: const SliverGridDelegateWithMaxCrossAxisExtent(
        maxCrossAxisExtent: 240,
        mainAxisSpacing: 12,
        crossAxisSpacing: 12,
        childAspectRatio: 1.25,
      ),
      itemCount: _items.length,
      itemBuilder: (context, idx) {
        final item = _items[idx];
        final isSel = _selectedIds.contains(item.id);
        final isCopySource = _selectionMode && _clipboard?.sourceItemId == item.id;
        final thumbExists = item.thumbnailPath != null && File(item.thumbnailPath!).existsSync();

        return GestureDetector(
          onTap: () {
            if (_selectionMode) {
              if (isCopySource) return;
              setState(() {
                if (isSel) {
                  _selectedIds.remove(item.id);
                } else {
                  _selectedIds.add(item.id);
                }
              });
            } else {
              _openPhoto(item);
            }
          },
          onLongPress: () {
            if (isCopySource) return;
            if (!_selectionMode) {
              HapticFeedback.heavyImpact();
            }
            setState(() {
              _selectionMode = true;
              _selectedIds.add(item.id);
            });
          },
          child: Opacity(
            opacity: isCopySource ? 0.38 : 1.0,
            child: Card(
              elevation: 0,
              clipBehavior: Clip.antiAlias,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(10),
                side: BorderSide(
                  color: isSel ? theme.colorScheme.primary : theme.dividerColor,
                  width: isSel ? 2.2 : 1.0,
                ),
              ),
              child: Stack(
                fit: StackFit.expand,
                children: [
                  if (thumbExists)
                    Image.file(
                      File(item.thumbnailPath!),
                      key: ValueKey<String>(item.thumbnailPath!),
                      fit: BoxFit.cover,
                    )
                  else
                    Container(
                      color: theme.colorScheme.surfaceContainerHighest.withValues(alpha: 0.4),
                      child: const Icon(Icons.image_outlined, size: 36),
                    ),
                  Positioned(
                    left: 0,
                    right: 0,
                    bottom: 0,
                    child: Container(
                      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 5),
                      color: Colors.black.withValues(alpha: 0.45),
                      child: Row(
                        children: [
                          if (item.isRaw)
                            Container(
                              margin: const EdgeInsets.only(right: 6),
                              padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 1),
                              decoration: BoxDecoration(
                                color: theme.colorScheme.primary.withValues(alpha: 0.85),
                                borderRadius: BorderRadius.circular(3),
                              ),
                              child: const Text(
                                'RAW',
                                style: TextStyle(fontSize: 9, color: Colors.white),
                              ),
                            ),
                          Expanded(
                            child: Text(
                              item.displayName,
                              style: const TextStyle(fontSize: 11, color: Color(0xFFE0E4EA)),
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                  if (isCopySource)
                    Positioned(
                      top: 6,
                      left: 6,
                      child: Container(
                        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                        decoration: BoxDecoration(
                          color: Colors.black.withValues(alpha: 0.68),
                          borderRadius: BorderRadius.circular(4),
                        ),
                        child: Text(
                          l10n.sourcePhotoBadge,
                          style: const TextStyle(fontSize: 10, color: Color(0xFFE0E4EA)),
                        ),
                      ),
                    ),
                  if (_selectionMode && !isCopySource)
                    Positioned(
                      top: 6,
                      right: 6,
                      child: CircleAvatar(
                        radius: 12,
                        backgroundColor: isSel
                            ? theme.colorScheme.primary
                            : Colors.black.withValues(alpha: 0.55),
                        child: Icon(
                          isSel ? Icons.check : Icons.circle_outlined,
                          size: 14,
                          color: const Color(0xFFE0E4EA),
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

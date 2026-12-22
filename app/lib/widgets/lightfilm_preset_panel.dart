import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../models/style_stack.dart';
import '../services/photon_bridge.dart';
import '../services/png_lightplate_codec.dart';
import '../services/preset_store.dart';
import '../services/storage_service.dart';
import 'two_tap_confirm_icon_button.dart';

enum LightplateCoverSource {
  reference,
  currentPhoto,
}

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
    this.onClearTemporaryPresets,
    required this.onApplyLayers,
    this.onApplyPreset,
    this.onPreviewLayers,
    this.onPreviewPreset,
    this.onCancelPreview,
    this.thumbnailBaseDocument,
    this.selectedPresetId,
    this.useControlledSelection = false,
    this.styleBaseProxy,
    this.photoPath,
    this.storeOverrideFile,
    this.windowsLightplateDir,
    this.exportPackagedFileOverride,
  });

  final EditDocument currentDocument;
  final EditDocument? thumbnailBaseDocument;
  final String? selectedPresetId;
  final bool useControlledSelection;
  final StyleBaseProxy? styleBaseProxy;
  final String? photoPath;
  final bool enableNativeBridge;
  final List<FilmPreset> temporaryPresets;
  final VoidCallback onAddTemporaryPreset;
  final void Function(String id, String newName) onRenameTemporaryPreset;
  final ValueChanged<String> onDeleteTemporaryPreset;
  final VoidCallback? onClearTemporaryPresets;
  final ValueChanged<List<LayerItem>> onApplyLayers;
  final ValueChanged<FilmPreset>? onApplyPreset;
  final ValueChanged<List<LayerItem>>? onPreviewLayers;
  final ValueChanged<FilmPreset>? onPreviewPreset;
  final VoidCallback? onCancelPreview;
  final File? storeOverrideFile;
  final String? windowsLightplateDir;
  final Future<String> Function(String fileName, Uint8List pngBytes)? exportPackagedFileOverride;

  @override
  State<LightfilmPresetPanel> createState() => _LightfilmPresetPanelState();
}

class _LightfilmPresetPanelState extends State<LightfilmPresetPanel> {
  final TextEditingController _renameCtrl = TextEditingController();
  final FocusNode _renameFocus = FocusNode();

  List<FilmPreset> _presets = [];
  bool _loading = true;
  String? _renamingTempId;
  String? _localSelectedPresetId;
  String? _error;

  String? get _activeSelectedPresetId =>
      widget.useControlledSelection ? widget.selectedPresetId : _localSelectedPresetId;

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
            final thumbBase = widget.thumbnailBaseDocument ?? widget.currentDocument;
            final isStylePreset = p.presetKind == FilmPresetKind.style &&
                p.spectralInitConfig != null;
            final thumbLayers = isStylePreset
                ? synthesizeLayersFromConfig(
                    p.spectralInitConfig!,
                    collapsed: true,
                    styleProxy: widget.styleBaseProxy,
                  )
                : p.layers.map((l) => l.copyWith(collapsed: true)).toList();
            final previewDoc = thumbBase.copyWith(
              input: p.inputLumaCurve != null
                  ? thumbBase.input.copyWith(lumaCurve: p.inputLumaCurve)
                  : thumbBase.input,
              print: p.dynamicRangeStops != null
                  ? thumbBase.print.copyWith(
                      dynamicRangeStops: p.dynamicRangeStops,
                    )
                  : thumbBase.print,
              layers: thumbLayers,
              imagingInitialized: !isStylePreset,
              spectralInit: isStylePreset ? p.spectralInitConfig : thumbBase.spectralInit,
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
    final res = await showDialog<_PackagedDialogResult>(
      context: context,
      builder: (ctx) => _PackagedNameDialog(
        title: title,
        initialName: initialName,
        presets: _presets,
        excludeId: excludeId,
        allowOverwriteCustom: allowOverwriteCustom,
        showCoverSelector: false,
      ),
    );
    return res?.name;
  }

  Future<_PackagedDialogResult?> _showExportPackagedDialog({
    required String title,
    required String initialName,
    required Future<Uint8List> Function(LightplateCoverSource source) loadPreviewBytes,
  }) async {
    return showDialog<_PackagedDialogResult>(
      context: context,
      builder: (ctx) => _PackagedNameDialog(
        title: title,
        initialName: initialName,
        presets: _presets,
        allowOverwriteCustom: true,
        showCoverSelector: true,
        hasCurrentPhoto: widget.photoPath != null && widget.photoPath!.isNotEmpty,
        loadPreviewBytes: loadPreviewBytes,
      ),
    );
  }

  Future<Uint8List> _renderCoverPngBytes(
    LightplateCoverSource source,
    FilmPreset preset, {
    EditDocument? docSnapshot,
  }) async {
    if (widget.enableNativeBridge) {
      try {
        final tempDir = await getTemporaryDirectory();
        final outPng =
            '${tempDir.path}${Platform.pathSeparator}lp_cover_${DateTime.now().microsecondsSinceEpoch}.png';
        String srcPath;
        var leasedSrc = false;
        EditDocument renderDoc;
        if (source == LightplateCoverSource.currentPhoto &&
            widget.photoPath != null &&
            widget.photoPath!.isNotEmpty) {
          srcPath = await StorageService.instance.acquireReadablePath(widget.photoPath!);
          leasedSrc = true;
          renderDoc = docSnapshot ?? widget.currentDocument;
        } else {
          srcPath = await StorageService.instance.ensureEmbeddedReferencePath();
          final isStylePreset = preset.presetKind == FilmPresetKind.style &&
              preset.spectralInitConfig != null;
          final refLayers = isStylePreset
              ? synthesizeLayersFromConfig(
                  preset.spectralInitConfig!,
                  collapsed: true,
                )
              : preset.layers.map((l) => l.copyWith(collapsed: true)).toList();
          renderDoc = EditDocument.defaults().copyWith(
            input: EditDocument.defaults().input.copyWith(
                  lumaCurve: preset.inputLumaCurve ?? Curve1D.linearExposureIdentity(),
                ),
            print: EditDocument.defaults().print.copyWith(
                  dynamicRangeStops: preset.dynamicRangeStops ?? 12.0,
                ),
            layers: refLayers,
            imagingInitialized: !isStylePreset,
            spectralInit: isStylePreset ? preset.spectralInitConfig : null,
          );
        }
        try {
          await PhotonWorker.instance.renderThumbnailPng(
            srcPath: srcPath,
            docJson: renderDoc.toJsonString(),
            maxEdge: 720,
            outPngPath: outPng,
          );
        } finally {
          if (leasedSrc) {
            await StorageService.instance.releaseReadablePath(srcPath);
          }
        }
        final outFile = File(outPng);
        if (await outFile.exists() && await outFile.length() > 0) {
          final bytes = await outFile.readAsBytes();
          try {
            await outFile.delete();
          } catch (_) {}
          if (PngLightplateCodec.isPngBytes(bytes)) {
            return bytes;
          }
        }
      } catch (_) {
        // Fall through to bundled reference PNG or minimal fallback PNG
      }
    }
    try {
      final data = await rootBundle.load('assets/reference/standard.png');
      final bytes = data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes);
      if (PngLightplateCodec.isPngBytes(bytes)) {
        return bytes;
      }
    } catch (_) {}
    return PngLightplateCodec.buildFallbackPng();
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
    final messenger = ScaffoldMessenger.maybeOf(context);
    final docSnapshot = widget.currentDocument;
    final overrideFile = widget.storeOverrideFile;
    final winDir = widget.windowsLightplateDir;
    final exportOverride = widget.exportPackagedFileOverride;

    final isStylePreset = !docSnapshot.imagingInitialized;
    final previewPreset = FilmPreset(
      id: 'export_preview',
      name: 'preview',
      createdAtMs: 0,
      layers: docSnapshot.layers.map((l) => l.copyWith(collapsed: true)).toList(),
      presetKind: isStylePreset ? FilmPresetKind.style : FilmPresetKind.imaging,
      spectralInitConfig: isStylePreset ? docSnapshot.effectiveSpectralInit : null,
      inputLumaCurve: Curve1D(points: List<CurvePoint>.from(docSnapshot.input.lumaCurve.points)),
      dynamicRangeStops: docSnapshot.print.dynamicRangeStops,
    );

    final dialogRes = await _showExportPackagedDialog(
      title: l10n.presetNameDialogExportTitle,
      initialName: _suggestPackagedExportName(),
      loadPreviewBytes: (source) => _renderCoverPngBytes(
        source,
        previewPreset,
        docSnapshot: docSnapshot,
      ),
    );
    if (dialogRes == null) return;
    final chosenName = dialogRes.name;
    final coverSource = dialogRes.coverSource;

    // Phase 1: Always save into the in-app lightplate library first and immediately update UI.
    ({FilmPreset preset, List<FilmPreset> list, String? replacedId}) saved;
    Uint8List coverBytes;
    try {
      saved = await PresetStore.instance.saveCustomPresetToLibrary(
        name: chosenName,
        layers: docSnapshot.layers,
        presetKind: isStylePreset ? FilmPresetKind.style : FilmPresetKind.imaging,
        spectralInitConfig: isStylePreset ? docSnapshot.effectiveSpectralInit : null,
        inputLumaCurve: Curve1D(points: List<CurvePoint>.from(docSnapshot.input.lumaCurve.points)),
        dynamicRangeStops: docSnapshot.print.dynamicRangeStops,
        overwriteExisting: true,
        overrideFile: overrideFile,
      );
      coverBytes = dialogRes.previewBytes ??
          await _renderCoverPngBytes(
            coverSource,
            saved.preset,
            docSnapshot: docSnapshot,
          );
      await PresetStore.instance.saveCoverPng(
        saved.preset.id,
        coverBytes,
        source: coverSource == LightplateCoverSource.reference
            ? PresetCoverSource.reference
            : PresetCoverSource.custom,
        presetVersion: saved.preset.version,
      );
    } catch (e) {
      if (mounted) {
        setState(() => _error = e.toString());
      }
      messenger?.showSnackBar(
        SnackBar(content: Text(e.toString())),
      );
      return;
    }

    if (mounted) {
      setState(() {
        if (saved.replacedId != null) {
          _thumbImages.remove(saved.replacedId)?.dispose();
        }
        _presets = saved.list;
        _error = null;
      });
      _scheduleThumbnails();
    }

    // Phase 2: Export the packaged PNG file externally and notify success or failure independently.
    final safeFile = PresetStore.buildTimestampedFileName(chosenName, extension: 'png');
    try {
      final packagedPng = PngLightplateCodec.embedJson(
        coverBytes,
        saved.preset.toPrettyJson(),
      );
      final String dest;
      if (exportOverride != null) {
        dest = await exportOverride(safeFile, packagedPng);
      } else if (Platform.isAndroid) {
        dest = await StorageService.instance.saveLightplatePngToAndroidPictures(
          fileName: safeFile,
          pngBytes: packagedPng,
        );
      } else {
        final dirPath = await StorageService.instance.resolveWindowsLightplateDir(winDir);
        final exportPath = '$dirPath${Platform.pathSeparator}$safeFile';
        await File(exportPath).writeAsBytes(packagedPng, flush: true);
        dest = exportPath;
      }
      messenger?.showSnackBar(
        SnackBar(content: Text(l10n.presetExportSuccessMsg(dest))),
      );
    } catch (e) {
      messenger?.showSnackBar(
        SnackBar(content: Text(l10n.presetExportFileFailedMsg(e.toString()))),
      );
    }
  }

  Future<void> _importPm() async {
    final l10n = AppLocalizations.of(context)!;
    final messenger = ScaffoldMessenger.maybeOf(context);
    final overrideFile = widget.storeOverrideFile;
    try {
      final res = await FilePicker.platform.pickFiles(
        type: Platform.isAndroid ? FileType.any : FileType.custom,
        allowedExtensions: Platform.isAndroid ? null : const ['png', 'pm'],
      );
      if (res == null || res.files.single.path == null) return;
      final filePath = res.files.single.path!;
      final bytes = await File(filePath).readAsBytes();
      final String raw;
      Uint8List? importedPngCover;
      if (PngLightplateCodec.isPngBytes(bytes)) {
        final extracted = PngLightplateCodec.extractJson(bytes);
        if (extracted == null || extracted.trim().isEmpty) {
          throw FormatException(l10n.presetInvalidPngError);
        }
        raw = extracted;
        importedPngCover = bytes;
      } else {
        raw = utf8.decode(bytes);
      }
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
      if (chosenName == null) return;

      final updated = await PresetStore.instance.importPresetJson(
        validated,
        overrideName: chosenName,
        overwriteExisting: true,
        overrideFile: overrideFile,
      );
      if (importedPngCover != null) {
        final importedItem = updated.where((p) => p.name == chosenName).lastOrNull;
        if (importedItem != null) {
          await PresetStore.instance.saveCoverPng(
            importedItem.id,
            importedPngCover,
            source: PresetCoverSource.custom,
            presetVersion: importedItem.version,
          );
        }
      }
      if (mounted) {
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
      }
    } catch (e) {
      if (mounted) {
        setState(() => _error = e.toString());
      }
      messenger?.showSnackBar(
        SnackBar(content: Text(e.toString())),
      );
    }
  }

  Future<void> _renamePackaged(FilmPreset preset, AppLocalizations l10n) async {
    final overrideFile = widget.storeOverrideFile;
    final nextName = await _showPackagedNameDialog(
      title: l10n.presetNameDialogRenameTitle,
      initialName: PresetStore.displayName(preset, l10n),
      excludeId: preset.id,
    );
    if (nextName == null) return;
    final updated = await PresetStore.instance.renamePreset(
      preset.id,
      nextName,
      overrideFile: overrideFile,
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
    final wasPreviewing = _activeSelectedPresetId == id;
    setState(() {
      _presets = updated;
      if (!widget.useControlledSelection && wasPreviewing) {
        _localSelectedPresetId = null;
      }
      _thumbImages.remove(id)?.dispose();
    });
    if (wasPreviewing) {
      widget.onCancelPreview?.call();
    }
  }

  void _selectForPreview(FilmPreset preset) {
    if (_activeSelectedPresetId == preset.id) {
      if (!widget.useControlledSelection) {
        setState(() => _localSelectedPresetId = null);
      }
      widget.onCancelPreview?.call();
      return;
    }
    if (!widget.useControlledSelection) {
      setState(() => _localSelectedPresetId = preset.id);
    }
    if (widget.onPreviewPreset != null) {
      widget.onPreviewPreset!.call(preset);
    } else {
      widget.onPreviewLayers?.call(
        preset.layers.map((l) => l.copyWith(collapsed: true)).toList(),
      );
    }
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
    final isPreviewing = _activeSelectedPresetId == preset.id;
    final thumbImg = _thumbImages[preset.id];
    final isRenamingInline = isTemporary && _renamingTempId == preset.id;

    return Container(
      margin: const EdgeInsets.only(bottom: 7),
      padding: const EdgeInsets.all(6),
      decoration: BoxDecoration(
        color: isPreviewing
            ? const Color(0xFF22E58B).withValues(alpha: isDark ? 0.14 : 0.10)
            : isDark
                ? Colors.white.withValues(alpha: 0.03)
                : Colors.black.withValues(alpha: 0.03),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: isPreviewing
              ? const Color(0xFF22E58B)
              : theme.dividerColor.withValues(alpha: 0.7),
          width: isPreviewing ? 1.8 : 1,
        ),
        boxShadow: isPreviewing
            ? [
                BoxShadow(
                  color: const Color(0xFF22E58B).withValues(alpha: isDark ? 0.45 : 0.30),
                  blurRadius: 8,
                  spreadRadius: 0.5,
                ),
              ]
            : null,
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
                              Container(
                                padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                                decoration: BoxDecoration(
                                  color: (preset.presetKind == FilmPresetKind.style
                                          ? theme.colorScheme.tertiary
                                          : theme.colorScheme.secondary)
                                      .withValues(alpha: 0.16),
                                  borderRadius: BorderRadius.circular(4),
                                ),
                                child: Text(
                                  Localizations.localeOf(context)
                                          .languageCode
                                          .toLowerCase()
                                          .startsWith('zh')
                                      ? (preset.presetKind == FilmPresetKind.style ? '风格' : '成像')
                                      : (preset.presetKind == FilmPresetKind.style ? 'Style' : 'Imaging'),
                                  style: TextStyle(
                                    fontSize: 9.5,
                                    fontWeight: FontWeight.w600,
                                    color: preset.presetKind == FilmPresetKind.style
                                        ? theme.colorScheme.tertiary
                                        : theme.colorScheme.secondary,
                                  ),
                                ),
                              ),
                              const SizedBox(width: 4),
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
            if (!isTemporary) ...[
              _buildPresetActionButton(
                key: ValueKey<String>('preset_add_temp_from_preview_${preset.id}'),
                icon: Icons.add,
                tooltip: l10n.temporaryLightplatesTitle,
                theme: theme,
                onTap: widget.onAddTemporaryPreset,
              ),
              const SizedBox(width: 4),
            ],
            _buildPresetActionButton(
              key: ValueKey<String>('preset_apply_${preset.id}'),
              icon: Icons.check,
              tooltip: l10n.applyPreset,
              theme: theme,
              accent: true,
              onTap: () {
                if (widget.onApplyPreset != null) {
                  widget.onApplyPreset!(preset);
                } else {
                  widget.onApplyLayers(
                    preset.layers.map((l) => l.copyWith(collapsed: true)).toList(),
                  );
                }
              },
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
                final wasPreviewing = _activeSelectedPresetId == preset.id;
                if (wasPreviewing) {
                  if (!widget.useControlledSelection) {
                    setState(() => _localSelectedPresetId = null);
                  }
                  widget.onCancelPreview?.call();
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
            const SizedBox(width: 6),
            TwoTapConfirmIconButton(
              key: const ValueKey<String>('preset_clear_temp_btn'),
              icon: Icons.delete_sweep_outlined,
              tooltip: l10n.clearTemporaryLightplates,
              armedTooltip: l10n.clearTemporaryLightplatesConfirmHint,
              enabled: widget.temporaryPresets.isNotEmpty &&
                  widget.onClearTemporaryPresets != null,
              matchOutlinedButton: true,
              iconSize: 18,
              resetToken: widget.temporaryPresets.length,
              onConfirmed: () {
                final activeId = _activeSelectedPresetId;
                final wasPreviewingTemp = activeId != null &&
                    widget.temporaryPresets.any((p) => p.id == activeId);
                if (wasPreviewingTemp) {
                  if (!widget.useControlledSelection) {
                    setState(() => _localSelectedPresetId = null);
                  }
                  widget.onCancelPreview?.call();
                }
                widget.onClearTemporaryPresets?.call();
              },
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

class _PackagedDialogResult {
  const _PackagedDialogResult({
    required this.name,
    required this.coverSource,
    this.previewBytes,
  });

  final String name;
  final LightplateCoverSource coverSource;
  final Uint8List? previewBytes;
}

class _PackagedNameDialog extends StatefulWidget {
  final String title;
  final String initialName;
  final List<FilmPreset> presets;
  final String? excludeId;
  final bool allowOverwriteCustom;
  final bool showCoverSelector;
  final bool hasCurrentPhoto;
  final Future<Uint8List> Function(LightplateCoverSource source)? loadPreviewBytes;

  const _PackagedNameDialog({
    required this.title,
    required this.initialName,
    required this.presets,
    this.excludeId,
    this.allowOverwriteCustom = false,
    this.showCoverSelector = false,
    this.hasCurrentPhoto = true,
    this.loadPreviewBytes,
  });

  @override
  State<_PackagedNameDialog> createState() => _PackagedNameDialogState();
}

class _PackagedNameDialogState extends State<_PackagedNameDialog> {
  late final TextEditingController _ctrl;
  late LightplateCoverSource _coverSource;
  final Map<LightplateCoverSource, Uint8List> _previewCache = {};
  final Set<LightplateCoverSource> _loadingSources = {};

  @override
  void initState() {
    super.initState();
    _coverSource = widget.hasCurrentPhoto
        ? LightplateCoverSource.currentPhoto
        : LightplateCoverSource.reference;
    _ctrl = TextEditingController(text: widget.initialName)
      ..selection = TextSelection(
        baseOffset: 0,
        extentOffset: widget.initialName.length,
      );
    if (widget.showCoverSelector && widget.loadPreviewBytes != null) {
      _ensurePreviewLoaded(_coverSource);
    }
  }

  Future<void> _ensurePreviewLoaded(LightplateCoverSource source) async {
    final loader = widget.loadPreviewBytes;
    if (loader == null || _previewCache.containsKey(source) || _loadingSources.contains(source)) {
      return;
    }
    _loadingSources.add(source);
    try {
      final bytes = await loader(source);
      if (!mounted) return;
      setState(() {
        _previewCache[source] = bytes;
        _loadingSources.remove(source);
      });
    } catch (_) {
      if (!mounted) return;
      setState(() {
        _loadingSources.remove(source);
      });
    }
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

    void submit() {
      if (!canSubmit) return;
      Navigator.of(context).pop(
        _PackagedDialogResult(
          name: trimmed,
          coverSource: _coverSource,
          previewBytes: _previewCache[_coverSource],
        ),
      );
    }

    final previewBytes = _previewCache[_coverSource];
    final isLoadingPreview = _loadingSources.contains(_coverSource);

    return AlertDialog(
      insetPadding: const EdgeInsets.symmetric(horizontal: 24, vertical: 20),
      title: Text(widget.title, style: const TextStyle(fontSize: 16)),
      content: SizedBox(
        width: widget.showCoverSelector ? 360 : 300,
        child: SingleChildScrollView(
          child: Column(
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
                onSubmitted: (_) => submit(),
              ),
              if (widget.showCoverSelector) ...[
                const SizedBox(height: 12),
                Text(
                  l10n.presetPreviewSourceLabel,
                  style: theme.textTheme.bodySmall,
                ),
                const SizedBox(height: 6),
                SegmentedButton<LightplateCoverSource>(
                  key: const ValueKey<String>('packaged_cover_source_selector'),
                  showSelectedIcon: false,
                  style: ButtonStyle(
                    visualDensity: VisualDensity.compact,
                    padding: WidgetStateProperty.all(
                      const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                    ),
                  ),
                  segments: [
                    ButtonSegment<LightplateCoverSource>(
                      value: LightplateCoverSource.reference,
                      label: Text(
                        l10n.presetPreviewReference,
                        style: const TextStyle(fontSize: 12),
                      ),
                    ),
                    ButtonSegment<LightplateCoverSource>(
                      value: LightplateCoverSource.currentPhoto,
                      enabled: widget.hasCurrentPhoto,
                      label: Text(
                        l10n.presetPreviewCurrentPhoto,
                        style: const TextStyle(fontSize: 12),
                      ),
                    ),
                  ],
                  selected: {_coverSource},
                  onSelectionChanged: (sel) {
                    if (sel.isEmpty) return;
                    final next = sel.first;
                    setState(() => _coverSource = next);
                    _ensurePreviewLoaded(next);
                  },
                ),
                const SizedBox(height: 12),
                Center(
                  child: ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 280, maxHeight: 280),
                    child: AspectRatio(
                      aspectRatio: 1.0,
                      child: Container(
                        key: const ValueKey<String>('packaged_cover_preview_box'),
                        decoration: BoxDecoration(
                          color: theme.colorScheme.surfaceContainerHighest.withValues(alpha: 0.35),
                          borderRadius: BorderRadius.circular(8),
                          border: Border.all(color: theme.dividerColor),
                        ),
                        child: previewBytes != null && previewBytes.isNotEmpty
                            ? Padding(
                                padding: const EdgeInsets.all(6),
                                child: Center(
                                  child: ClipRRect(
                                    borderRadius: BorderRadius.circular(4),
                                    child: Image.memory(
                                      previewBytes,
                                      key: ValueKey<String>('packaged_cover_preview_img_${_coverSource.name}'),
                                      gaplessPlayback: true,
                                      fit: BoxFit.contain,
                                    ),
                                  ),
                                ),
                              )
                            : Center(
                                child: isLoadingPreview
                                    ? const SizedBox(
                                        width: 24,
                                        height: 24,
                                        child: CircularProgressIndicator(strokeWidth: 2),
                                      )
                                    : const Icon(Icons.image_outlined, size: 36),
                              ),
                      ),
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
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
          onPressed: canSubmit ? submit : null,
          child: Text(isOverwrite ? l10n.presetOverwriteBtn : l10n.okBtn),
        ),
      ],
    );
  }
}

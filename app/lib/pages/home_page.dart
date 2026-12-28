import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../models/spectral_init.dart';
import '../services/app_settings_store.dart';
import '../services/app_update_service.dart';
import '../services/export_queue_service.dart';
import '../services/export_service.dart';
import '../services/library_store.dart';
import '../services/photon_bridge.dart';
import '../services/preset_store.dart';
import '../services/share_intent_service.dart';
import '../services/storage_service.dart';
import '../widgets/app_long_press.dart';
import '../widgets/glow_assets.dart';
import '../widgets/copy_paste_sections_dialog.dart';
import '../widgets/brushed_metal_surface.dart';
import '../widgets/export_dialog.dart';
import '../widgets/lightplate_preview_card.dart';
import '../widgets/tactile_ruler_slider.dart';
import '../widgets/two_tap_confirm_icon_button.dart';
import 'camera_page.dart';
import 'editor_page.dart';
import '../models/raw_engineer_project.dart';
import 'double_exposure_merge_page.dart';
import 'raw_engineer_page.dart';

class _CopiedClipboard {
  const _CopiedClipboard({required this.sourceItemId, required this.document});
  final String sourceItemId;
  final EditDocument document;
}

class HomePage extends StatefulWidget {
  /// Round 189: Filters external dropped or clipboard-pasted paths to supported
  /// image / RAW / `.pmre` extensions while ignoring unsupported files and directories.
  @visibleForTesting
  static List<String> filterSupportedExternalImportPaths(Iterable<String> rawPaths) {
    final supported = <String>{
      ..._HomePageState._supportedImportExtensions,
      'pmre',
    };
    final out = <String>[];
    final seen = <String>{};
    for (final raw in rawPaths) {
      final p = raw.trim();
      if (p.isEmpty) continue;
      final norm = p.toLowerCase();
      if (!seen.add(norm)) continue;
      final dot = norm.lastIndexOf('.');
      if (dot < 0 || dot == norm.length - 1) continue;
      final ext = norm.substring(dot + 1);
      if (!supported.contains(ext)) continue;
      if (FileSystemEntity.typeSync(p) == FileSystemEntityType.directory) continue;
      out.add(p);
    }
    return out;
  }

  /// Exact hit-test math matching SliverGridDelegateWithMaxCrossAxisExtent (childAspectRatio = 0.88).
  @visibleForTesting
  static int? computeGridHitIndex({
    required double viewportWidth,
    required double viewportHeight,
    required double localDx,
    required double localDy,
    required double scrollOffset,
    required int itemCount,
    required bool isPortrait,
    double spacing = 12.0,
    double childAspectRatio = 0.88,
  }) {
    if (itemCount <= 0 || viewportWidth <= 0) return null;
    final maxCrossAxisExtent = isPortrait ? 220.0 : 260.0;
    final crossAxisCount = math.max(
      1,
      ((viewportWidth + spacing) / (maxCrossAxisExtent + spacing)).ceil(),
    );
    final usableWidth = math.max(0.0, viewportWidth - spacing * (crossAxisCount - 1));
    final tileWidth = usableWidth / crossAxisCount;
    if (tileWidth <= 0) return null;
    final tileHeight = tileWidth / childAspectRatio;
    final colStride = tileWidth + spacing;
    final rowStride = tileHeight + spacing;

    final clampedDx = localDx.clamp(0.0, viewportWidth);
    final clampedDy = viewportHeight > 0 ? localDy.clamp(0.0, viewportHeight) : localDy;
    final contentY = math.max(0.0, clampedDy + scrollOffset);

    final col = (clampedDx / colStride).floor().clamp(0, crossAxisCount - 1);
    final maxRow = (itemCount - 1) ~/ crossAxisCount;
    final row = (contentY / rowStride).floor().clamp(0, maxRow);
    var idx = row * crossAxisCount + col;
    if (idx >= itemCount) {
      idx = itemCount - 1;
    }

    final cellRow = idx ~/ crossAxisCount;
    final cellCol = idx % crossAxisCount;
    final rect = Rect.fromLTWH(cellCol * colStride, cellRow * rowStride, tileWidth, tileHeight);
    final cx = clampedDx.clamp(rect.left, rect.right);
    final cy = contentY.clamp(rect.top, rect.bottom);
    final dx = clampedDx - cx;
    final dy = contentY - cy;
    return (dx * dx + dy * dy) <= 72.0 * 72.0 ? idx : null;
  }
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
    this.cameraAutoBinLowSnr,
    this.onCameraAutoBinLowSnrChanged,
    this.windowsLightplateDir,
    this.onWindowsLightplateDirChanged,
    this.cameraSubpreviewFps,
    this.onCameraSubpreviewFpsChanged,
    this.swapCameraPreviews,
    this.onSwapCameraPreviewsChanged,
    this.enableNativeBridge = true,
    this.initialItems,
    this.initialSharedUris,
    this.showCameraBarOverride,
    this.enableNativeCamera = true,
    this.updateService,
  });

  final ThemeMode themeMode;
  final Locale? overrideLocale;
  final ValueChanged<ThemeMode> onThemeChanged;
  final ValueChanged<Locale?> onLocaleChanged;
  final PreviewQuality? previewQuality;
  final ValueChanged<PreviewQuality>? onPreviewQualityChanged;
  final DefaultBinningPreference? defaultBinning;
  final ValueChanged<DefaultBinningPreference>? onDefaultBinningChanged;
  final bool? cameraAutoBinLowSnr;
  final ValueChanged<bool>? onCameraAutoBinLowSnrChanged;
  final String? windowsLightplateDir;
  final ValueChanged<String?>? onWindowsLightplateDirChanged;
  final int? cameraSubpreviewFps;
  final ValueChanged<int>? onCameraSubpreviewFpsChanged;
  final bool? swapCameraPreviews;
  final ValueChanged<bool>? onSwapCameraPreviewsChanged;
  final bool enableNativeBridge;
  final List<PhotoLibraryItem>? initialItems;
  final List<String>? initialSharedUris;
  final bool? showCameraBarOverride;
  final bool enableNativeCamera;
  final AppUpdateService? updateService;

  static bool areAllThumbnailsExternallyCleared(
    List<PhotoLibraryItem> items,
    Set<String> missingOriginalIds,
  ) => _HomePageState.areAllThumbnailsExternallyCleared(items, missingOriginalIds);

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> with WidgetsBindingObserver {
  final ShareIntentService _shareService = ShareIntentService();
  List<PhotoLibraryItem> _items = [];
  bool _loading = true;
  bool _selectionMode = false;
  PhotoLibraryItem? _doubleExposurePrimaryItem;
  final Set<String> _selectedIds = {};
  final Map<String, int> _pmrePlateCounts = <String, int>{};
  final Set<String> _missingOriginalIds = {};
  bool _pmCameraScanBusy = false;
  bool _cameraOpen = false;
  bool _mediaReadPermPrompted = false;
  _CopiedClipboard? _clipboard;
  final List<String> _thumbQueue = [];
  bool _thumbWorkerActive = false;
  late PreviewQuality _previewQuality =
      widget.previewQuality ?? PreviewQuality.platformDefault;
  late DefaultBinningPreference _defaultBinning =
      widget.defaultBinning ?? DefaultBinningPreference.auto12Mp;
  late bool _cameraAutoBinLowSnr = widget.cameraAutoBinLowSnr ?? true;
  late String? _windowsLightplateDir = widget.windowsLightplateDir;
  late int _cameraSubpreviewFps = (widget.cameraSubpreviewFps ?? 10).clamp(5, 15);
  late bool _swapCameraPreviews = widget.swapCameraPreviews ?? false;

  final ScrollController _gridScrollCtrl = ScrollController();
  final GlobalKey _gridViewportKey = GlobalKey();
  final ValueNotifier<int> _selectionVersion = ValueNotifier<int>(0);
  bool _gridIsPortrait = true;
  int? _slideAnchorIdx;
  Set<String>? _slideBaseSelectedIds;
  bool _slideSelectValue = true;
  Timer? _slideAutoScrollTimer;
  Offset? _lastSlideGlobalPos;

  static const MethodChannel _windowChannel = MethodChannel('com.photonmeteor/window');
  bool _externalImportBusy = false;

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_handleHomeKeyEvent);
    _windowChannel.setMethodCallHandler(null);
    WidgetsBinding.instance.removeObserver(this);
    _slideAutoScrollTimer?.cancel();
    _selectionVersion.dispose();
    _gridScrollCtrl.dispose();
    super.dispose();
  }

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    HardwareKeyboard.instance.addHandler(_handleHomeKeyEvent);
    _windowChannel.setMethodCallHandler(_handleWindowChannelCall);
    _init();
  }

  Future<dynamic> _handleWindowChannelCall(MethodCall call) async {
    if (call.method == 'onFilesDropped') {
      if (!mounted || !(ModalRoute.of(context)?.isCurrent ?? true)) return null;
      final raw = (call.arguments as List<dynamic>?)
              ?.map((e) => e.toString())
              .toList() ??
          const <String>[];
      unawaited(_importExternalDroppedOrClipboardPaths(raw, markAsPmCamera: false));
    }
    return null;
  }

  bool _handleHomeKeyEvent(KeyEvent event) {
    if (event is! KeyDownEvent) return false;
    if (event.logicalKey != LogicalKeyboardKey.keyV) return false;
    final hw = HardwareKeyboard.instance;
    if (!hw.isControlPressed || hw.isAltPressed || hw.isMetaPressed) return false;
    if (!mounted || !(ModalRoute.of(context)?.isCurrent ?? true)) return false;
    final focusedCtx = FocusManager.instance.primaryFocus?.context;
    if (focusedCtx != null) {
      if (focusedCtx.widget is EditableText ||
          focusedCtx.findAncestorWidgetOfExactType<EditableText>() != null) {
        return false;
      }
    }
    if (_selectionMode && _clipboard != null && _hasSelectedImage()) {
      unawaited(_pasteToSelected());
      return true;
    }
    if (!Platform.isWindows && widget.enableNativeBridge) return false;
    unawaited(_importFromWindowsClipboard());
    return true;
  }

  Future<void> _importFromWindowsClipboard() async {
    if (_externalImportBusy) return;
    _externalImportBusy = true;
    try {
      final clip = await StorageService.instance.readWindowsClipboardImageToPmCamera();
      if (clip == null || clip.paths.isEmpty || !mounted) return;
      await _importExternalDroppedOrClipboardPaths(
        clip.paths,
        markAsPmCamera: clip.kind == 'clipboard_copy',
      );
    } catch (e) {
      debugPrint('[HomePage] Windows clipboard import failed: $e');
    } finally {
      _externalImportBusy = false;
    }
  }

  Future<void> _importExternalDroppedOrClipboardPaths(
    List<String> rawPaths, {
    required bool markAsPmCamera,
  }) async {
    final valid = HomePage.filterSupportedExternalImportPaths(rawPaths);
    if (valid.isEmpty || !mounted) return;
    final updated = await _importPathsWithProgress(
      valid,
      binningPreference: _defaultBinning,
      markAsPmCamera: markAsPmCamera,
    );
    if (!mounted) return;
    setState(() {
      _items = updated;
    });
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      ExportQueueService.instance.setAppForeground(true);
      final isHomeTop = ModalRoute.of(context)?.isCurrent ?? true;
      if (isHomeTop) {
        unawaited(_syncOriginalsAndPmCamera());
      }
    } else if (state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden ||
        state == AppLifecycleState.detached) {
      ExportQueueService.instance.setAppForeground(false);
    }
  }

  AppUpdateService get _updateService => widget.updateService ?? AppUpdateService.instance;

  String _currentCoreVersion() {
    if (widget.enableNativeBridge) {
      final v = PhotonBridge.instance.engineVersion();
      final direct = AppUpdateService.normalizeVersion(v);
      if (direct != null) return direct;
      final m = RegExp(r'v?(\d+\.\d+\.\d+)').firstMatch(v);
      if (m != null) {
        final extracted = AppUpdateService.normalizeVersion(m.group(1)!);
        if (extracted != null) return extracted;
      }
    }
    return _updateService.currentVersion;
  }

  Future<void> _checkForAppUpdate({bool force = false}) async {
    if (!widget.enableNativeBridge && widget.updateService == null) return;
    await _updateService.checkForUpdates(
      currentVersion: _currentCoreVersion(),
      force: force,
    );
  }

  bool _checkedPendingUpdateResult = false;

  Future<void> _checkPendingUpdateResult() async {
    if (_checkedPendingUpdateResult) return;
    _checkedPendingUpdateResult = true;
    final res = await _updateService.consumePendingUpdateResult();
    if (res == null || !mounted) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final l10n = AppLocalizations.of(context)!;
      final title = res.success
          ? l10n.versionUpdateSuccessTitle
          : l10n.versionUpdateFailedTitle;
      final body = res.success
          ? l10n.versionUpdateSuccessBody(res.targetVersion)
          : (res.errorMessage != null && res.errorMessage!.isNotEmpty
              ? l10n.versionUpdateFailedBody(res.targetVersion, res.errorMessage!)
              : l10n.versionUpdateFailedBodyNoReason(res.targetVersion));
      showDialog<void>(
        context: context,
        builder: (dlgCtx) => AlertDialog(
          key: const ValueKey<String>('update_result_dialog'),
          title: Row(
            children: [
              Icon(
                res.success ? Icons.check_circle_outline_rounded : Icons.error_outline_rounded,
                size: 22,
                color: res.success
                    ? const Color(0xFF4ADE80)
                    : Theme.of(dlgCtx).colorScheme.error,
              ),
              const SizedBox(width: 8),
              Expanded(child: Text(title)),
            ],
          ),
          content: Text(body),
          actions: [
            TextButton(
              key: const ValueKey<String>('update_result_ok_btn'),
              onPressed: () => Navigator.of(dlgCtx).pop(),
              child: Text(l10n.okBtn),
            ),
          ],
        ),
      );
    });
  }

  bool _rebuildingThumbnails = false;

  /// Returns true when there is at least one non-project photo whose original exists,
  /// at least one of those items previously had a recorded thumbnail path, and ZERO
  /// of those thumbnail files currently exist on disk (e.g. wiped by an external cleaner).
  static bool areAllThumbnailsExternallyCleared(
    List<PhotoLibraryItem> items,
    Set<String> missingOriginalIds,
  ) {
    final rebuildable = items
        .where((it) => !it.isProject && !missingOriginalIds.contains(it.id))
        .toList();
    if (rebuildable.isEmpty) return false;
    var hadRecordedThumb = false;
    for (final it in rebuildable) {
      final p = it.thumbnailPath;
      if (p != null && p.isNotEmpty) {
        hadRecordedThumb = true;
        final f = File(p);
        if (f.existsSync() && f.lengthSync() > 0) {
          return false;
        }
      }
    }
    return hadRecordedThumb;
  }

  Future<void> _checkAndRebuildClearedThumbnails() async {
    if (!widget.enableNativeBridge || _rebuildingThumbnails || !mounted) return;
    if (!areAllThumbnailsExternallyCleared(_items, _missingOriginalIds)) return;
    final rebuildable = _items
        .where((it) => !it.isProject && !_missingOriginalIds.contains(it.id))
        .toList();
    if (rebuildable.isEmpty) return;

    _rebuildingThumbnails = true;
    final nav = Navigator.of(context, rootNavigator: true);
    final progress = ValueNotifier<({int done, int total, String name})>(
      (done: 0, total: rebuildable.length, name: rebuildable.first.displayName),
    );
    final route = DialogRoute<void>(
      context: context,
      barrierDismissible: false,
      builder: (ctx) => _buildRebuildThumbnailsDialog(ctx, progress),
    );
    final dialogFuture = nav.push(route);
    try {
      final updatedById = <String, PhotoLibraryItem>{};
      for (var i = 0; i < rebuildable.length; i++) {
        final it = rebuildable[i];
        progress.value = (done: i, total: rebuildable.length, name: it.displayName);
        try {
          final refreshed = await LibraryStore.instance.refreshThumbnail(it);
          updatedById[refreshed.id] = refreshed;
        } catch (_) {}
        progress.value = (done: i + 1, total: rebuildable.length, name: it.displayName);
      }
      if (updatedById.isNotEmpty) {
        final merged = _items
            .map((it) => updatedById[it.id] ?? it)
            .toList(growable: false);
        await LibraryStore.instance.saveAll(merged);
        if (mounted) {
          setState(() => _items = merged);
        }
      }
    } finally {
      _rebuildingThumbnails = false;
      if (route.navigator != null) {
        nav.removeRoute(route);
      }
      await dialogFuture;
      progress.dispose();
    }
  }

  Widget _buildRebuildThumbnailsDialog(
    BuildContext ctx,
    ValueNotifier<({int done, int total, String name})> progress,
  ) {
    final l10n = AppLocalizations.of(ctx)!;
    final theme = Theme.of(ctx);
    return AlertDialog(
      key: const ValueKey<String>('home_rebuild_thumbs_dialog'),
      title: Text(l10n.thumbnailsClearedRebuilding),
      content: SizedBox(
        width: 340,
        child: ValueListenableBuilder<({int done, int total, String name})>(
          valueListenable: progress,
          builder: (_, p, _) {
            final ratio = p.total > 0 ? (p.done / p.total).clamp(0.0, 1.0) : null;
            return Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                LinearProgressIndicator(value: ratio),
                const SizedBox(height: 10),
                Text(
                  l10n.importingProgress(p.done, p.total),
                  style: theme.textTheme.bodyMedium,
                ),
                if (p.name.isNotEmpty) ...[
                  const SizedBox(height: 4),
                  Text(
                    p.name,
                    style: theme.textTheme.bodySmall,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ],
              ],
            );
          },
        ),
      ),
    );
  }

  Future<void> _syncOriginalsAndPmCamera() async {
    if (widget.enableNativeBridge || widget.updateService != null) {
      unawaited(_checkPendingUpdateResult());
      unawaited(_updateService.cleanupUpdateCache());
      unawaited(_checkForAppUpdate());
    }
    unawaited(
      StorageService.instance.cleanupTransientCaches(
        keepPaths: ExportQueueService.instance.activeSourceOverrides,
      ),
    );
    await _reconcileLegacyCameraCacheItems();
    await _refreshOriginalAvailability();
    await _checkAndRebuildClearedThumbnails();
    await _scanAndImportPmCameraPhotos();
    await _syncExternalPmreProjectsAndValidate();
    await _syncMissingLightplateCovers();
  }

  Future<void> _syncMissingLightplateCovers() async {
    if (!widget.enableNativeBridge) return;
    try {
      await PresetStore.instance.syncMissingAndOutdatedCovers(
        enableNativeBridge: widget.enableNativeBridge,
      );
    } catch (e) {
      debugPrint('Lightplate cover auto-sync failed: $e');
    }
  }

  /// Migrates legacy camera records that mistakenly stored `cache/camera_captures/` paths
  /// to their real `PMCamera` MediaStore `content://` URIs, and deletes residual cache copies
  /// so deleted `PMCamera` RAWs are properly detected as missing originals.
  Future<void> _reconcileLegacyCameraCacheItems() async {
    if (!Platform.isAndroid || !widget.enableNativeBridge) return;
    final activeOverrides = ExportQueueService.instance.activeSourceOverrides;
    final legacyItems = _items.where((it) {
      return StorageService.isCameraCaptureCachePath(it.sourcePath) ||
          StorageService.isCameraCaptureCachePath(it.rawMediaUri);
    }).toList();

    if (legacyItems.isNotEmpty) {
      final pmUris = await StorageService.instance.scanPmCameraPhotos();
      final pmByName = <String, String>{};
      for (final uri in pmUris) {
        final name = await StorageService.instance.getDisplayName(uri);
        if (name != null && name.isNotEmpty) {
          pmByName.putIfAbsent(name.trim().toLowerCase(), () => uri);
        }
      }

      var changed = false;
      final updated = <PhotoLibraryItem>[];
      for (final it in _items) {
        final srcIsCache = StorageService.isCameraCaptureCachePath(it.sourcePath);
        final rawIsCache = StorageService.isCameraCaptureCachePath(it.rawMediaUri);
        if (!srcIsCache && !rawIsCache) {
          updated.add(it);
          continue;
        }
        final matchedUri = pmByName[it.displayName.trim().toLowerCase()];
        if (matchedUri != null) {
          if (srcIsCache && !activeOverrides.contains(it.sourcePath)) {
            StorageService.deleteCameraCaptureCacheFile(it.sourcePath);
          }
          if (rawIsCache &&
              it.rawMediaUri != it.sourcePath &&
              !activeOverrides.contains(it.rawMediaUri)) {
            StorageService.deleteCameraCaptureCacheFile(it.rawMediaUri);
          }
          updated.add(
            it.copyWith(
              sourcePath: matchedUri,
              rawMediaUri: matchedUri,
            ),
          );
          changed = true;
        } else {
          // Original was already deleted from PMCamera: purge residual private cache copy
          // so checkOriginalExists() accurately returns false.
          if (srcIsCache && !activeOverrides.contains(it.sourcePath)) {
            StorageService.deleteCameraCaptureCacheFile(it.sourcePath);
          }
          if (rawIsCache &&
              it.rawMediaUri != it.sourcePath &&
              !activeOverrides.contains(it.rawMediaUri)) {
            StorageService.deleteCameraCaptureCacheFile(it.rawMediaUri);
          }
          updated.add(it);
        }
      }

      if (changed) {
        await LibraryStore.instance.saveAll(updated);
        if (mounted) {
          setState(() => _items = updated);
        }
      }
    }

    await StorageService.instance.cleanupCameraCaptureCache(
      keepPaths: activeOverrides,
    );
  }

  static String? _mediaStoreNumericId(String pathOrUri) {
    if (!pathOrUri.startsWith('content://')) return null;
    final m = RegExp(r'/(\d+)(?:[?#].*)?$').firstMatch(pathOrUri);
    return m?.group(1);
  }

  Future<void> _scanAndImportPmCameraPhotos() async {
    if (!Platform.isAndroid || !widget.enableNativeBridge || _pmCameraScanBusy) {
      return;
    }
    _pmCameraScanBusy = true;
    try {
      if (!_mediaReadPermPrompted) {
        _mediaReadPermPrompted = true;
        await StorageService.instance.ensureMediaReadPermission();
      }
      final foundUris = await StorageService.instance.scanPmCameraPhotos();
      if (!mounted || foundUris.isEmpty) return;

      final existingPaths = <String>{};
      final existingMediaIds = <String>{};
      final existingActiveNames = <String>{};
      for (final it in _items) {
        existingPaths.add(it.sourcePath);
        final sid = _mediaStoreNumericId(it.sourcePath);
        if (sid != null) existingMediaIds.add(sid);
        if (it.rawMediaUri != null && it.rawMediaUri!.isNotEmpty) {
          existingPaths.add(it.rawMediaUri!);
          final rid = _mediaStoreNumericId(it.rawMediaUri!);
          if (rid != null) existingMediaIds.add(rid);
        }
        if (!_missingOriginalIds.contains(it.id)) {
          final normName = it.displayName.trim().toLowerCase();
          if (normName.isNotEmpty) {
            existingActiveNames.add(normName);
          }
        }
      }

      final newUris = <String>[];
      final seenNewNames = <String>{};
      for (final u in foundUris) {
        if (existingPaths.contains(u)) continue;
        final uid = _mediaStoreNumericId(u);
        if (uid != null && existingMediaIds.contains(uid)) continue;
        String? uName;
        if (u.startsWith('content://')) {
          uName = await StorageService.instance.getDisplayName(u);
        } else {
          uName = u.split(RegExp(r'[/\\]')).last;
        }
        final normName = uName?.trim().toLowerCase();
        if (normName != null && normName.isNotEmpty) {
          if (existingActiveNames.contains(normName)) continue;
          if (!seenNewNames.add(normName)) continue;
        }
        newUris.add(u);
      }
      if (newUris.isEmpty) return;

      List<PhotoLibraryItem> updated;
      try {
        updated = await _importPathsWithProgress(
          newUris,
          binningPreference: _defaultBinning,
          markAsPmCamera: true,
        );
      } catch (e) {
        debugPrint('PMCamera progress import fallback: $e');
        updated = await LibraryStore.instance.importPaths(
          newUris,
          binningPreference: _defaultBinning,
          generateThumbnails: widget.enableNativeBridge,
          markAsPmCamera: true,
        );
      }
      if (!mounted) return;
      setState(() => _items = updated);
    } catch (e) {
      debugPrint('PMCamera auto-import failed: $e');
    } finally {
      _pmCameraScanBusy = false;
    }
  }

  Future<void> _refreshOriginalAvailability() async {
    final snapshot = List<PhotoLibraryItem>.from(_items);
    if (snapshot.isEmpty) {
      if (_missingOriginalIds.isNotEmpty && mounted) {
        setState(() => _missingOriginalIds.clear());
      }
      return;
    }
    final nextMissing = <String>{};
    await Future.wait(
      snapshot.map((it) async {
        final ok = await StorageService.instance.checkOriginalExists(it.sourcePath);
        if (!ok) {
          nextMissing.add(it.id);
        }
      }),
    );
    if (!mounted) return;
    final changed = nextMissing.length != _missingOriginalIds.length ||
        !nextMissing.containsAll(_missingOriginalIds);
    if (changed) {
      setState(() {
        _missingOriginalIds
          ..clear()
          ..addAll(nextMissing);
      });
    }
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
    if (widget.cameraAutoBinLowSnr != null &&
        widget.cameraAutoBinLowSnr != _cameraAutoBinLowSnr) {
      _cameraAutoBinLowSnr = widget.cameraAutoBinLowSnr!;
    }
    if (widget.windowsLightplateDir != oldWidget.windowsLightplateDir) {
      _windowsLightplateDir = widget.windowsLightplateDir;
    }
    if (widget.cameraSubpreviewFps != null &&
        widget.cameraSubpreviewFps!.clamp(5, 15) != _cameraSubpreviewFps) {
      _cameraSubpreviewFps = widget.cameraSubpreviewFps!.clamp(5, 15);
    }
    if (widget.swapCameraPreviews != null && widget.swapCameraPreviews != _swapCameraPreviews) {
      _swapCameraPreviews = widget.swapCameraPreviews!;
    }
  }

  Future<void> _init() async {
    if (widget.initialItems != null) {
      setState(() {
        _items = LibraryStore.sortByRecent(widget.initialItems!);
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
      unawaited(ExportQueueService.instance.restorePendingExports(_items));
    }
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) {
        unawaited(_syncOriginalsAndPmCamera());
      }
    });
  }

  Future<void> _listenSharedIntents() async {
    _shareService.listen(
      (uris) {
        _handleIncomingSharedUris(uris);
      },
      onOpenCameraShortcut: () {
        if (!mounted || _cameraOpen) return;
        unawaited(_openCamera());
      },
    );
    final openCamera = await _shareService.consumeInitialOpenCamera();
    if (openCamera && mounted && !_cameraOpen) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && !_cameraOpen) {
          unawaited(_openCamera());
        }
      });
    }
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
      updated = await _importTestItemsWithProgress(cleaned);
    } else {
      var binningPref = _defaultBinning;
      if (widget.enableNativeBridge && widget.defaultBinning == null) {
        final loadedSettings = await AppSettingsStore.instance.load();
        binningPref = loadedSettings.defaultBinning;
        if (mounted) {
          setState(() => _defaultBinning = binningPref);
        }
      }
      updated = await _importPathsWithProgress(
        cleaned,
        binningPreference: binningPref,
        allowDuplicates: true,
      );
    }

    if (!mounted) return;
    setState(() => _items = updated);

    if (cleaned.length > 1) {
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
    // Cancel any active EditorPage (or sub-route) before opening the newly shared photo
    Navigator.of(context).popUntil((route) => route.isFirst);
    await _openPhoto(first);
  }

  static const _supportedImportExtensions = [
    'jpg',
    'jpeg',
    'jpe',
    'jif',
    'jfif',
    'png',
    'tif',
    'tiff',
    'bmp',
    'webp',
    'gif',
    'heic',
    'heif',
    'hif',
    'avif',
    'arw',
    'dng',
    'pmdng',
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
    'gpr',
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

    if (Platform.isAndroid && forceFilePicker) {
      final pickedDocs = await StorageService.instance.pickDocumentsAndroid();
      if (pickedDocs != null) {
        paths = pickedDocs;
      } else {
        final res = await FilePicker.platform.pickFiles(
          allowMultiple: true,
          type: FileType.any,
        );
        if (res == null) return;
        paths = res.paths.whereType<String>().where((p) => p.trim().isNotEmpty).toList();
      }
    } else if (!Platform.isAndroid) {
      final res = await FilePicker.platform.pickFiles(
        allowMultiple: true,
        type: Platform.isWindows ? FileType.custom : FileType.any,
        allowedExtensions: Platform.isWindows ? _supportedImportExtensions : null,
      );
      if (res == null) return;
      paths = res.paths.whereType<String>().where((p) => p.trim().isNotEmpty).toList();
    }

    if (paths.isEmpty) return;
    final updated = await _importPathsWithProgress(
      paths,
      binningPreference: _defaultBinning,
      allowDuplicates: true,
    );
    if (!mounted) return;
    setState(() => _items = updated);
  }

  Future<List<PhotoLibraryItem>> _importTestItemsWithProgress(List<String> cleaned) async {
    final now = DateTime.now().millisecondsSinceEpoch;
    final list = List<PhotoLibraryItem>.from(_items);
    final pending = List<String>.from(cleaned);
    if (pending.length <= 1 || !mounted) {
      for (var i = 0; i < pending.length; i++) {
        final src = pending[i];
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
      return list;
    }

    final nav = Navigator.of(context, rootNavigator: true);
    final progress = ValueNotifier<({int done, int total, String name})>(
      (done: 0, total: pending.length, name: ''),
    );
    final route = DialogRoute<void>(
      context: context,
      barrierDismissible: false,
      builder: (ctx) => _buildImportProgressDialog(ctx, progress),
    );
    final dialogFuture = nav.push(route);
    try {
      for (var i = 0; i < pending.length; i++) {
        final src = pending[i];
        final seg = src.split(RegExp(r'[/\\]')).last;
        final name = seg.isEmpty ? 'photo_$i' : seg;
        progress.value = (done: i, total: pending.length, name: name);
        await Future<void>.delayed(const Duration(milliseconds: 12));
        list.insert(
          0,
          PhotoLibraryItem(
            id: 'shared_${now}_$i',
            sourcePath: src,
            displayName: name,
            importedAtMs: now + i,
            document: EditDocument.defaults(
              pixelBinning: _defaultBinning == DefaultBinningPreference.auto12Mp
                  ? PixelBinningMode.original
                  : _defaultBinning.resolveForImageSize(0, 0),
            ),
            isRaw: LibraryStore.looksLikeRaw(src),
          ),
        );
        progress.value = (done: i + 1, total: pending.length, name: name);
      }
    } finally {
      if (route.navigator != null) {
        nav.removeRoute(route);
      }
      await dialogFuture;
      progress.dispose();
    }
    return list;
  }

  Future<List<PhotoLibraryItem>> _importPathsWithProgress(
    List<String> paths, {
    required DefaultBinningPreference binningPreference,
    bool allowDuplicates = false,
    bool markAsPmCamera = false,
  }) async {
    final genThumbs = widget.enableNativeBridge;
    if (paths.isEmpty || !mounted || (!genThumbs && paths.length <= 1)) {
      return LibraryStore.instance.importPaths(
        paths,
        binningPreference: binningPreference,
        generateThumbnails: genThumbs,
        allowDuplicates: allowDuplicates,
        markAsPmCamera: markAsPmCamera,
      );
    }

    final nav = Navigator.of(context, rootNavigator: true);
    final progress = ValueNotifier<({int done, int total, String name})>(
      (done: 0, total: paths.length, name: ''),
    );
    final route = DialogRoute<void>(
      context: context,
      barrierDismissible: false,
      builder: (ctx) => _buildImportProgressDialog(ctx, progress),
    );
    final dialogFuture = nav.push(route);

    try {
      return await LibraryStore.instance.importPaths(
        paths,
        binningPreference: binningPreference,
        generateThumbnails: genThumbs,
        allowDuplicates: allowDuplicates,
        markAsPmCamera: markAsPmCamera,
        onProgress: (done, total, currentName) {
          progress.value = (done: done, total: total, name: currentName);
        },
      );
    } finally {
      if (route.navigator != null) {
        nav.removeRoute(route);
      }
      await dialogFuture;
      progress.dispose();
    }
  }

  Widget _buildImportProgressDialog(
    BuildContext ctx,
    ValueNotifier<({int done, int total, String name})> progress,
  ) {
    final l10n = AppLocalizations.of(ctx)!;
    final theme = Theme.of(ctx);
    return AlertDialog(
      key: const ValueKey<String>('home_import_progress_dialog'),
      title: Text(l10n.importingTitle),
      content: SizedBox(
        width: 340,
        child: ValueListenableBuilder<({int done, int total, String name})>(
          valueListenable: progress,
          builder: (_, p, _) {
            final ratio = p.total > 0 ? (p.done / p.total).clamp(0.0, 1.0) : null;
            return Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                LinearProgressIndicator(value: ratio),
                const SizedBox(height: 10),
                Text(
                  l10n.importingProgress(p.done, p.total),
                  style: theme.textTheme.bodyMedium,
                ),
                if (p.name.isNotEmpty) ...[
                  const SizedBox(height: 4),
                  Text(
                    p.name,
                    style: theme.textTheme.bodySmall,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ],
              ],
            );
          },
        ),
      ),
    );
  }

  Future<void> _importReference() async {
    final path = await StorageService.instance.ensureEmbeddedReferencePmdngPath();
    final updated = await _importPathsWithProgress(
      [path],
      binningPreference: _defaultBinning,
      allowDuplicates: true,
    );
    if (!mounted) return;
    setState(() => _items = updated);
    final item = updated.where((e) => e.sourcePath == path).firstOrNull;
    if (item != null) {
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

  Future<void> _syncExternalPmreProjectsAndValidate() async {
    try {
      if (widget.initialItems == null) {
        final added = await LibraryStore.instance.syncExternalPmreProjects();
        if (added > 0 && mounted) {
          final reloaded = await LibraryStore.instance.loadAll();
          if (mounted) {
            setState(() => _items = reloaded);
          }
        }
      }
      final nextMissing = <String>{};
      final nextCounts = <String, int>{};
      for (final it in _items) {
        if (!it.isProject) continue;
        final proj = await LibraryStore.instance.loadRawEngineerProject(it);
        if (proj == null) {
          nextMissing.add(it.id);
          continue;
        }
        nextCounts[it.id] = proj.plateCount;
        final resolved = LibraryStore.instance.resolvePmrePlates(proj, _items);
        if (resolved.missingFileNames.isNotEmpty) {
          nextMissing.add(it.id);
        }
      }
      if (mounted) {
        setState(() {
          _pmrePlateCounts
            ..clear()
            ..addAll(nextCounts);
          for (final it in _items) {
            if (!it.isProject) continue;
            if (nextMissing.contains(it.id)) {
              _missingOriginalIds.add(it.id);
            } else {
              _missingOriginalIds.remove(it.id);
            }
          }
        });
      }
    } catch (e) {
      debugPrint('PMRE sync/validate failed: $e');
    }
  }

  bool _hasSelectedProject() {
    for (final id in _selectedIds) {
      for (final it in _items) {
        if (it.id == id && it.isProject) return true;
      }
    }
    return false;
  }

  bool _hasSelectedImage() {
    for (final id in _selectedIds) {
      for (final it in _items) {
        if (it.id == id && !it.isProject) return true;
      }
    }
    return false;
  }

  bool _canLaunchRawEngineer() {
    if (_selectedIds.isEmpty) return false;
    final selectedItems = <PhotoLibraryItem>[];
    for (final id in _selectedIds) {
      for (final it in _items) {
        if (it.id == id) {
          selectedItems.add(it);
          break;
        }
      }
    }
    if (selectedItems.isEmpty) return false;
    final projects = selectedItems.where((it) => it.isProject).toList();
    final plains = selectedItems.where((it) => !it.isProject).toList();
    if (projects.isEmpty) {
      return plains.isNotEmpty && plains.length <= kRawEngineerMaxPlates;
    }
    if (projects.length == 1 && plains.isNotEmpty) {
      final existingCount = _pmrePlateCounts[projects.first.id] ?? 1;
      return existingCount + plains.length <= kRawEngineerMaxPlates;
    }
    return false;
  }

  Future<void> _launchRawEngineerFromSelection() async {
    if (!_canLaunchRawEngineer()) return;
    final orderedSelected = <PhotoLibraryItem>[];
    for (final id in _selectedIds) {
      for (final it in _items) {
        if (it.id == id) {
          orderedSelected.add(it);
          break;
        }
      }
    }
    final projects = orderedSelected.where((it) => it.isProject).toList();
    final plains = orderedSelected.where((it) => !it.isProject).toList();
    final l10n = AppLocalizations.of(context)!;

    if (projects.length == 1) {
      // Append selected plain images to the bottom of the selected .pmre project
      final projItem = projects.first;
      final loaded = await LibraryStore.instance.loadRawEngineerProject(projItem);
      if (loaded == null || !mounted) return;
      if (loaded.plateCount + plains.length > kRawEngineerMaxPlates) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.rawEngineerMaxPlatesReached.replaceAll('10', '\$kRawEngineerMaxPlates'))),
        );
        return;
      }
      final extraPlates = <RePlateNode>[
        for (int i = 0; i < plains.length; i++)
          RePlateNode(
            id: 'plate_${DateTime.now().microsecondsSinceEpoch}_$i',
            name: plains[i].displayName,
            sourceFileName: plains[i].displayName,
            sourcePath: plains[i].sourcePath,
            sourceItemId: plains[i].id,
            quarterTurns: plains[i].document.print.quarterTurns,
          ),
      ];
      final updatedProj = loaded.appendPlates(extraPlates);
      _exitSelectionMode();
      await _openRawEngineerProject(updatedProj, existingItemId: projItem.id, baselineProject: loaded);
      return;
    }

    // Create a brand new .pmre project.
    // The LAST-selected item (fluorescent green border) becomes Plate #1 determining canvas size!
    final orderedPlains = List<PhotoLibraryItem>.from(plains);
    if (orderedPlains.length > 1) {
      final primary = orderedPlains.removeLast();
      orderedPlains.insert(0, primary);
    }
    final now = DateTime.now();
    final stamp =
        '${now.year}${now.month.toString().padLeft(2, '0')}${now.day.toString().padLeft(2, '0')}_'
        '${now.hour.toString().padLeft(2, '0')}${now.minute.toString().padLeft(2, '0')}${now.second.toString().padLeft(2, '0')}';
    final plates = <RePlateNode>[
      for (int i = 0; i < orderedPlains.length; i++)
        RePlateNode(
          id: 'plate_${now.microsecondsSinceEpoch}_$i',
          name: orderedPlains[i].displayName,
          sourceFileName: orderedPlains[i].displayName,
          sourcePath: orderedPlains[i].sourcePath,
          sourceItemId: orderedPlains[i].id,
          quarterTurns: orderedPlains[i].document.print.quarterTurns,
        ),
    ];
    final project = RawEngineerProject(
      id: 'pmre_${now.millisecondsSinceEpoch}',
      name: 'PM_RE_$stamp',
      createdAtMs: now.millisecondsSinceEpoch,
      updatedAtMs: now.millisecondsSinceEpoch,
      nodes: plates,
    );
    _exitSelectionMode();
    await _openRawEngineerProject(project, baselineProject: null);
  }

  Future<void> _openRawEngineerProject(
    RawEngineerProject project, {
    String? existingItemId,
    RawEngineerProject? baselineProject,
  }) async {
    final l10n = AppLocalizations.of(context)!;
    final resolved = LibraryStore.instance.resolvePmrePlates(project, _items);
    if (resolved.missingFileNames.isNotEmpty) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('${l10n.rawEngineerMissingSource}: ${resolved.missingFileNames.join(', ')}')),
        );
      }
      return;
    }
    final result = await Navigator.of(context).push<RawEngineerPageResult>(
      MaterialPageRoute<RawEngineerPageResult>(
        builder: (_) => RawEngineerPage(
          initialProject: project,
          resolvedPathsByPlateId: resolved.resolvedPaths,
          existingLibraryItemId: existingItemId,
          baselineProject: baselineProject,
          onOpenForTest: !widget.enableNativeBridge,
        ),
      ),
    );
    if (!mounted) {
      result?.assistPreviewImage?.dispose();
      return;
    }
    if (widget.initialItems == null) {
      final reloaded = await LibraryStore.instance.loadAll();
      if (mounted) {
        setState(() => _items = reloaded);
      }
    }
    await _syncExternalPmreProjectsAndValidate();
    if (result?.assistPreviewImage != null && mounted) {
      await _openCamera(doubleExposureOverlayImage: result!.assistPreviewImage);
    }
  }

  bool _isOpeningEditor = false;

  Future<void> _openPhoto(PhotoLibraryItem item) async {
    if (_isOpeningEditor || EditorPage.isAnyEditorActive) {
      return;
    }
    _isOpeningEditor = true;
    try {
      await _openPhotoImpl(item);
    } finally {
      _isOpeningEditor = false;
    }
  }

  Future<void> _openPhotoImpl(PhotoLibraryItem item) async {
    final l10n = AppLocalizations.of(context)!;
    if (item.isProject) {
      final proj = await LibraryStore.instance.loadRawEngineerProject(item);
      if (proj == null) {
        if (mounted) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(content: Text(l10n.rawEngineerMissingSource)),
          );
        }
        return;
      }
      await _openRawEngineerProject(proj, existingItemId: item.id, baselineProject: proj);
      return;
    }
    await ExportQueueService.instance.waitForItemPrepared(item.id);
    if (!mounted) return;
    final latestIdx = _items.indexWhere((e) => e.id == item.id);
    if (latestIdx >= 0) {
      item = _items[latestIdx];
    }
    final exists = await StorageService.instance.checkOriginalExists(item.sourcePath);
    if (!mounted) return;
    if (!exists) {
      if (!_missingOriginalIds.contains(item.id)) {
        setState(() => _missingOriginalIds.add(item.id));
      }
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
    final ui.Image? doubleExposureOverlay = await Navigator.of(context).push<ui.Image>(
      MaterialPageRoute<ui.Image>(
        builder: (_) => EditorPage(
          photoId: item.id,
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
              final nowMs = DateTime.now().millisecondsSinceEpoch;
              final updatedItem = _items[idx].copyWith(
                document: doc,
                lastEditedAtMs: nowMs,
              );
              _items[idx] = updatedItem;
              _items = LibraryStore.sortByRecent(_items);
              if (widget.initialItems == null) {
                LibraryStore.instance.saveAll(_items);
              }
              if (widget.enableNativeBridge) {
                _enqueueThumbnails([updatedItem]);
              }
            }
          },
        ),
      ),
    );

    if (!mounted) {
      doubleExposureOverlay?.dispose();
      return;
    }
    if (savedAnyChange) {
      setState(() {});
    }
    if (doubleExposureOverlay != null) {
      await _openCamera(doubleExposureOverlayImage: doubleExposureOverlay);
      return;
    }
    await _syncOriginalsAndPmCamera();
  }

  void _exitSelectionMode() {
    _slideAutoScrollTimer?.cancel();
    _slideAnchorIdx = null;
    _slideBaseSelectedIds = null;
    setState(() {
      _selectionMode = false;
      _selectedIds.clear();
      _clipboard = null;
      _doubleExposurePrimaryItem = null;
    });
  }

  void _startDoubleExposurePick() {
    if (_selectedIds.length != 1) return;
    final primaryId = _selectedIds.first;
    PhotoLibraryItem? primary;
    for (final it in _items) {
      if (it.id == primaryId) {
        primary = it;
        break;
      }
    }
    if (primary == null) return;
    HapticFeedback.selectionClick();
    setState(() {
      _doubleExposurePrimaryItem = primary;
      _clipboard = null;
      _selectedIds.clear();
    });
    _selectionVersion.value++;
  }

  Future<void> _completeDoubleExposurePick(PhotoLibraryItem secondary) async {
    final primary = _doubleExposurePrimaryItem;
    if (primary == null || !mounted) return;
    _exitSelectionMode();
    final merged = await Navigator.of(context).push<PhotoLibraryItem>(
      MaterialPageRoute<PhotoLibraryItem>(
        builder: (_) => DoubleExposureMergePage(
          primaryItem: primary,
          secondaryItem: secondary,
          defaultBinning: _defaultBinning,
          enableNativeBridge: widget.enableNativeBridge,
        ),
      ),
    );
    if (!mounted || merged == null) return;
    setState(() {
      _items.removeWhere((e) => e.id == merged.id);
      _items.insert(0, merged);
    });
    await _openPhoto(merged);
  }

  void _selectAll() {
    final copiedId = _clipboard?.sourceItemId;
    _selectedIds.clear();
    for (final it in _items) {
      if (it.id != copiedId) {
        _selectedIds.add(it.id);
      }
    }
    if (!_selectionMode) {
      setState(() {
        _selectionMode = true;
      });
    }
    _selectionVersion.value++;
  }

  void _invertSelection() {
    final copiedId = _clipboard?.sourceItemId;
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
    _selectionVersion.value++;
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

    final nowMs = DateTime.now().millisecondsSinceEpoch;
    final updated = <PhotoLibraryItem>[];
    final changed = <PhotoLibraryItem>[];
    for (final it in _items) {
      if (_selectedIds.contains(it.id) && !it.isProject && it.id != clip.sourceItemId) {
        final nextDoc = LibraryStore.applyCopiedSections(
          src: clip.document,
          dst: it.document,
          sections: sections,
        );
        final nextItem = it.copyWith(
          document: nextDoc,
          lastEditedAtMs: nowMs + changed.length,
        );
        updated.add(nextItem);
        changed.add(nextItem);
      } else {
        updated.add(it);
      }
    }
    final sorted = LibraryStore.sortByRecent(updated);
    _slideAutoScrollTimer?.cancel();
    _slideAnchorIdx = null;
    _slideBaseSelectedIds = null;
    setState(() {
      _items = sorted;
      _selectionMode = false;
      _selectedIds.clear();
      _clipboard = null;
      _selectionVersion.value++;
    });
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
                  separatorBuilder: (_, _) => const SizedBox(height: 6),
                  itemBuilder: (_, i) {
                    final p = presets[i];
                    return LayoutBuilder(
                      builder: (ctx, c) => LightplatePreviewCard(
                        key: ValueKey<String>('home_apply_lp_card_${p.id}'),
                        preset: p,
                        selected: false,
                        width: c.maxWidth,
                        height: 58,
                        onTap: () => Navigator.of(ctx).pop(p),
                      ),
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

    final nowMs = DateTime.now().millisecondsSinceEpoch;
    final updated = <PhotoLibraryItem>[];
    final changed = <PhotoLibraryItem>[];
    final isStylePreset =
        chosen.presetKind == FilmPresetKind.style && chosen.spectralInitConfig != null;
    final appliedLayers = isStylePreset
        ? synthesizeLayersFromConfig(chosen.spectralInitConfig!, collapsed: true)
        : chosen.layers.map((l) => l.copyWith(collapsed: true)).toList();
    for (final it in _items) {
      if (_selectedIds.contains(it.id)) {
        final nextItem = it.copyWith(
          document: it.document.copyWith(
            input: chosen.inputLumaCurve != null
                ? it.document.input.copyWith(
                    lumaCurve: Curve1D(points: List<CurvePoint>.from(chosen.inputLumaCurve!.points)),
                  )
                : it.document.input,
            print: chosen.dynamicRangeStops != null
                ? it.document.print.copyWith(
                    dynamicRangeStops: chosen.dynamicRangeStops,
                  )
                : it.document.print,
            layers: appliedLayers,
            imagingInitialized: !isStylePreset,
            spectralInit: isStylePreset ? chosen.spectralInitConfig : it.document.spectralInit,
          ),
          lastEditedAtMs: nowMs + changed.length,
        );
        updated.add(nextItem);
        changed.add(nextItem);
      } else {
        updated.add(it);
      }
    }
    final sorted = LibraryStore.sortByRecent(updated);
    _slideAutoScrollTimer?.cancel();
    _slideAnchorIdx = null;
    _slideBaseSelectedIds = null;
    setState(() {
      _items = sorted;
      _selectionMode = false;
      _selectedIds.clear();
      _clipboard = null;
      _selectionVersion.value++;
    });
    if (widget.initialItems == null) {
      await LibraryStore.instance.saveAll(_items);
    }
    if (widget.enableNativeBridge) {
      _enqueueThumbnails(changed);
    }
  }

  Future<void> _exportSelected() async {
    if (_selectedIds.isEmpty) return;
    final targets = _items
        .where((e) => _selectedIds.contains(e.id) && !_missingOriginalIds.contains(e.id))
        .toList();
    if (targets.isEmpty) return;
    final exported = await showDialog<bool>(
      context: context,
      builder: (_) => ExportDialog(
        items: targets,
        defaultColorSpace: targets.first.document.print.outputColorSpace,
      ),
    );
    if (exported == true && mounted) {
      _exitSelectionMode();
      if (widget.enableNativeBridge) {
        _enqueueThumbnails(targets);
      }
    }
  }

  Future<void> _deleteSelected() async {
    if (_selectedIds.isEmpty) return;
    if (widget.initialItems != null) {
      final survivingKeys = <String>{};
      for (final e in _items) {
        if (_selectedIds.contains(e.id)) continue;
        survivingKeys.addAll(LibraryStore.canonicalOriginalKeys(e));
      }
      final toDelete = _items.where((e) => _selectedIds.contains(e.id)).toList();
      final deletedKeys = <String>{};
      for (final it in toDelete) {
        if (it.capturedByCamera) {
          final itemKeys = LibraryStore.canonicalOriginalKeys(it);
          final target = it.rawMediaUri ?? it.sourcePath;
          if (target.isNotEmpty &&
              !itemKeys.any(survivingKeys.contains) &&
              !itemKeys.any(deletedKeys.contains)) {
            deletedKeys.addAll(itemKeys);
            await StorageService.instance.deleteAndroidMediaUri(target);
          }
        }
      }
      if (!mounted) return;
      setState(() {
        _items.removeWhere((e) => _selectedIds.contains(e.id));
        _selectedIds.clear();
        _selectionMode = false;
        _clipboard = null;
      });
      return;
    }
    final requestedIds = Set<String>.from(_selectedIds);
    final next = await LibraryStore.instance.deleteEditRecords(requestedIds);
    if (!mounted) return;
    final remainingIds = next.map((e) => e.id).toSet();
    final keptCount = requestedIds.where(remainingIds.contains).length;
    setState(() {
      _items = next;
      _selectedIds.clear();
      _selectionMode = false;
      _clipboard = null;
    });
    if (keptCount > 0) {
      final isZh = Localizations.localeOf(context).languageCode.toLowerCase().startsWith('zh');
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            isZh
                ? '有 $keptCount 张 PMCamera 照片未获系统删除授权，已保留在图库中'
                : '$keptCount PMCamera photo(s) were kept because system delete permission was denied',
          ),
        ),
      );
    }
  }

  Future<void> _openCamera({ui.Image? doubleExposureOverlayImage}) async {
    if (_cameraOpen) {
      doubleExposureOverlayImage?.dispose();
      return;
    }
    _cameraOpen = true;
    unawaited(SystemChrome.setPreferredOrientations(const [DeviceOrientation.portraitUp]));
    if (!mounted) {
      doubleExposureOverlayImage?.dispose();
      _cameraOpen = false;
      return;
    }
    if (_selectionMode) {
      _exitSelectionMode();
    }
    final latest = _items.isNotEmpty ? _items.first : null;
    try {
      await Navigator.of(context).push<void>(
      PageRouteBuilder<void>(
        transitionDuration: const Duration(milliseconds: 280),
        reverseTransitionDuration: const Duration(milliseconds: 240),
        pageBuilder: (ctx, anim, secAnim) => CameraPage(
          latestItem: latest,
          enableNativeCamera: widget.enableNativeCamera,
          doubleExposureOverlayImage: doubleExposureOverlayImage,
          subpreviewFps: _cameraSubpreviewFps,
          swapPreviews: _swapCameraPreviews,
          onSubpreviewFpsChanged: (fps) {
            final clamped = fps.clamp(5, 15);
            if (mounted) setState(() => _cameraSubpreviewFps = clamped);
            widget.onCameraSubpreviewFpsChanged?.call(clamped);
          },
          onSwapPreviewsChanged: (swap) {
            if (mounted) setState(() => _swapCameraPreviews = swap);
            widget.onSwapCameraPreviewsChanged?.call(swap);
          },
          onPhotoCaptured: (captured) {
            if (!mounted) return;
            setState(() {
              final idx = _items.indexWhere((e) => e.id == captured.id);
              if (idx >= 0) {
                _items[idx] = captured;
              } else {
                _items = LibraryStore.sortByRecent([captured, ..._items]);
              }
            });
          },
        ),
        transitionsBuilder: (ctx, anim, secAnim, child) {
          final curved = CurvedAnimation(
            parent: anim,
            curve: Curves.easeOutCubic,
            reverseCurve: Curves.easeInCubic,
          );
          return SlideTransition(
            position: Tween<Offset>(
              begin: const Offset(0.0, 1.0),
              end: Offset.zero,
            ).animate(curved),
            child: child,
          );
        },
      ),
    );
    } finally {
      _cameraOpen = false;
    }
    await SystemChrome.setPreferredOrientations(const []);
    if (!mounted) return;
    if (widget.enableNativeCamera && Platform.isAndroid) {
      await Future<void>.delayed(const Duration(milliseconds: 350));
      if (!mounted) return;
    }
    await _syncOriginalsAndPmCamera();
  }

  void _openSettingsDialog() {
    final version = widget.enableNativeBridge ? PhotonBridge.instance.engineVersion() : 'Test Mode';
    final gpu = widget.enableNativeBridge ? PhotonBridge.instance.probeGpu() : 'Test Mode';
    const themeOptions = <ThemeMode>[ThemeMode.system, ThemeMode.light, ThemeMode.dark];
    const localeOptions = <Locale?>[null, Locale('zh'), Locale('en')];
    int themeIdx = themeOptions.indexOf(widget.themeMode).clamp(0, themeOptions.length - 1);
    int langIdx = widget.overrideLocale == null
        ? 0
        : (widget.overrideLocale!.languageCode == 'zh' ? 1 : 2);
    int qualityIdx = _previewQuality.index.clamp(0, PreviewQuality.values.length - 1);

    showDialog<void>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (dlgCtx, setDlgState) {
          final l10n = AppLocalizations.of(dlgCtx)!;
          final isZh = Localizations.localeOf(dlgCtx).languageCode == 'zh';
          return AlertDialog(
            title: Text(l10n.settings),
            content: SizedBox(
              width: 380,
              child: SingleChildScrollView(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    TactileRulerSlider(
                      key: const ValueKey<String>('settings_theme_mode_slider'),
                      label: l10n.themeModeLabel,
                      value: themeIdx.toDouble(),
                      min: 0,
                      max: 2,
                      defaultValue: 0,
                      divisions: 2,
                      precision: 0,
                      valueFormatter: (v) {
                        final idx = v.round().clamp(0, 2);
                        return switch (idx) {
                          0 => l10n.themeSystem,
                          1 => l10n.themeLight,
                          _ => l10n.themeDark,
                        };
                      },
                      onChanged: (v) {
                        final nextIdx = v.round().clamp(0, 2);
                        if (nextIdx != themeIdx) {
                          setDlgState(() => themeIdx = nextIdx);
                        }
                      },
                      onChangeEnd: (v) {
                        final nextIdx = v.round().clamp(0, 2);
                        setDlgState(() => themeIdx = nextIdx);
                        widget.onThemeChanged(themeOptions[nextIdx]);
                      },
                    ),
                    const SizedBox(height: 12),
                    TactileRulerSlider(
                      key: const ValueKey<String>('settings_language_slider'),
                      label: l10n.languageLabel,
                      value: langIdx.toDouble(),
                      min: 0,
                      max: 2,
                      defaultValue: 0,
                      divisions: 2,
                      precision: 0,
                      valueFormatter: (v) {
                        final idx = v.round().clamp(0, 2);
                        return switch (idx) {
                          0 => l10n.languageSystem,
                          1 => l10n.languageChinese,
                          _ => l10n.languageEnglish,
                        };
                      },
                      onChanged: (v) {
                        final nextIdx = v.round().clamp(0, 2);
                        if (nextIdx != langIdx) {
                          setDlgState(() => langIdx = nextIdx);
                        }
                      },
                      onChangeEnd: (v) {
                        final nextIdx = v.round().clamp(0, 2);
                        setDlgState(() => langIdx = nextIdx);
                        widget.onLocaleChanged(localeOptions[nextIdx]);
                      },
                    ),
                    const SizedBox(height: 12),
                    TactileRulerSlider(
                      key: const ValueKey<String>('settings_preview_quality_slider'),
                      label: l10n.previewQualityLabel,
                      value: qualityIdx.toDouble(),
                      min: 0,
                      max: 3,
                      defaultValue: PreviewQuality.platformDefault.index.toDouble(),
                      divisions: 3,
                      precision: 0,
                      valueFormatter: (v) {
                        final idx = v.round().clamp(0, 3);
                        return switch (idx) {
                          0 => l10n.previewQualityPerformance,
                          1 => l10n.previewQualityBalanced,
                          2 => l10n.previewQualityHigh,
                          _ => l10n.previewQualityUltra,
                        };
                      },
                      onChanged: (v) {
                        final nextIdx = v.round().clamp(0, 3);
                        if (nextIdx != qualityIdx) {
                          setDlgState(() => qualityIdx = nextIdx);
                        }
                      },
                      onChangeEnd: (v) {
                        final nextIdx = v.round().clamp(0, 3);
                        final q = PreviewQuality.values[nextIdx];
                        setDlgState(() => qualityIdx = nextIdx);
                        setState(() => _previewQuality = q);
                        widget.onPreviewQualityChanged?.call(q);
                      },
                    ),
                    const SizedBox(height: 6),
                    Text(
                      l10n.previewQualityHint,
                      style: Theme.of(dlgCtx).textTheme.bodySmall?.copyWith(
                            fontSize: 11,
                            color: Theme.of(dlgCtx)
                                .textTheme
                                .bodySmall
                                ?.color
                                ?.withValues(alpha: 0.72),
                          ),
                    ),
                    const SizedBox(height: 10),
                    SwitchListTile.adaptive(
                      key: const ValueKey<String>('settings_high_res_binning_switch'),
                      contentPadding: EdgeInsets.zero,
                      dense: true,
                      title: Text(
                        isZh ? '高分辨率像素合并' : 'High-Res Pixel Binning',
                        style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
                      ),
                      value: _defaultBinning == DefaultBinningPreference.auto12Mp,
                      onChanged: (val) {
                        final next = val
                            ? DefaultBinningPreference.auto12Mp
                            : DefaultBinningPreference.original;
                        setState(() => _defaultBinning = next);
                        setDlgState(() {});
                        widget.onDefaultBinningChanged?.call(next);
                      },
                    ),
                    SwitchListTile.adaptive(
                      key: const ValueKey<String>('settings_camera_auto_bin_low_snr_switch'),
                      contentPadding: EdgeInsets.zero,
                      dense: true,
                      title: Text(
                        isZh ? '低信噪比像素合并' : 'Low-SNR Pixel Binning',
                        style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
                      ),
                      value: _cameraAutoBinLowSnr,
                      onChanged: (val) {
                        setState(() => _cameraAutoBinLowSnr = val);
                        setDlgState(() {});
                        widget.onCameraAutoBinLowSnrChanged?.call(val);
                      },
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
                          future: StorageService.instance.resolveWindowsExportDir(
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
                                final savedExp = await ExportService.instance.loadSavedSettings();
                                await ExportService.instance.saveSettings(
                                  (savedExp ?? const ExportSettings()).copyWith(
                                    windowsOutputDir: picked,
                                  ),
                                );
                                if (sbCtx.mounted) setSbState(() {});
                              },
                              child: Text(l10n.exportChangeFolder),
                            ),
                            if (_windowsLightplateDir != null) ...[
                              const SizedBox(width: 8),
                              TextButton(
                                key: const ValueKey<String>('settings_reset_lightplate_dir_btn'),
                                onPressed: () async {
                                  setState(() => _windowsLightplateDir = null);
                                  widget.onWindowsLightplateDirChanged?.call(null);
                                  final defDir = await StorageService.instance
                                      .resolveWindowsExportDir(null);
                                  final savedExp = await ExportService.instance.loadSavedSettings();
                                  await ExportService.instance.saveSettings(
                                    (savedExp ?? const ExportSettings()).copyWith(
                                      windowsOutputDir: defDir,
                                    ),
                                  );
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
                ListenableBuilder(
                  listenable: _updateService,
                  builder: (vCtx, _) {
                    final status = _updateService.status;
                    final statusLabel = switch (status) {
                      UpdateCheckStatus.upToDate => l10n.versionStatusUpToDate,
                      UpdateCheckStatus.updateAvailable => l10n.versionStatusUpdateAvailable,
                      UpdateCheckStatus.connectionFailed => l10n.versionStatusConnectionFailed,
                      UpdateCheckStatus.idle => null,
                    };
                    final statusColor = switch (status) {
                      UpdateCheckStatus.updateAvailable => const Color(0xFF00E676),
                      UpdateCheckStatus.connectionFailed => Theme.of(vCtx).colorScheme.error,
                      _ => Theme.of(vCtx).textTheme.bodySmall?.color,
                    };
                    return Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(l10n.engineVersionLabel, style: Theme.of(vCtx).textTheme.bodySmall),
                        const SizedBox(height: 4),
                        Row(
                          children: [
                            Expanded(
                              child: Text(version, style: Theme.of(vCtx).textTheme.bodyMedium),
                            ),
                            OutlinedButton(
                              key: const ValueKey<String>('settings_version_select_btn'),
                              style: OutlinedButton.styleFrom(
                                visualDensity: VisualDensity.compact,
                                padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
                              ),
                              onPressed: () => _openVersionSelectorDialog(vCtx, version),
                              child: Text(l10n.versionSelectBtn),
                            ),
                          ],
                        ),
                        if (statusLabel != null) ...[
                          const SizedBox(height: 2),
                          Text(
                            statusLabel,
                            key: const ValueKey<String>('settings_version_status_text'),
                            style: Theme.of(vCtx).textTheme.bodySmall?.copyWith(color: statusColor),
                          ),
                        ],
                      ],
                    );
                  },
                ),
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
          );
        },
      ),
    );
  }

  void _openVersionSelectorDialog(BuildContext parentCtx, String currentVersion) {
    final l10n = AppLocalizations.of(parentCtx)!;
    if (_updateService.status == UpdateCheckStatus.idle ||
        _updateService.status == UpdateCheckStatus.connectionFailed) {
      unawaited(_checkForAppUpdate(force: true));
    }
    showDialog<void>(
      context: parentCtx,
      builder: (dlgCtx) => AlertDialog(
        title: Text(l10n.versionSelectTitle),
        content: SizedBox(
          width: 340,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              ListenableBuilder(
            listenable: _updateService,
            builder: (listCtx, _) {
              final releases = _updateService.releases;
              final downloadingVer = _updateService.downloadingVersion;
              final progress = _updateService.downloadProgress;
              final normCur = AppUpdateService.normalizeVersion(currentVersion) ??
                  _updateService.currentVersion;

              if (_updateService.isChecking && releases.isEmpty) {
                return const SizedBox(
                  height: 100,
                  child: Center(child: CircularProgressIndicator()),
                );
              }
              if (releases.isEmpty) {
                return Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      _updateService.status == UpdateCheckStatus.connectionFailed
                          ? l10n.versionStatusConnectionFailed
                          : l10n.versionEmptyList,
                      style: Theme.of(listCtx).textTheme.bodyMedium,
                    ),
                    const SizedBox(height: 12),
                    OutlinedButton(
                      key: const ValueKey<String>('version_selector_retry_btn'),
                      onPressed: _updateService.isChecking
                          ? null
                          : () => unawaited(_checkForAppUpdate(force: true)),
                      child: Text(l10n.versionRetryBtn),
                    ),
                  ],
                );
              }

              return ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 340),
                child: ListView.separated(
                  shrinkWrap: true,
                  itemCount: releases.length,
                  separatorBuilder: (_, _) => const Divider(height: 1),
                  itemBuilder: (itemCtx, idx) {
                    final rel = releases[idx];
                    final isNewer = AppUpdateService.compareSemver(rel.version, normCur) > 0;
                    final isCurrent = AppUpdateService.compareSemver(rel.version, normCur) == 0;
                    final isThisDownloading = downloadingVer == rel.version;
                    final pct = (progress.clamp(0.0, 1.0) * 100).round();

                    return InkWell(
                      key: ValueKey<String>('version_item_${rel.version}'),
                      borderRadius: BorderRadius.circular(8),
                      onTap: () => _openVersionDetailDialog(
                        dlgCtx,
                        rel,
                        isCurrent: isCurrent,
                      ),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(vertical: 10, horizontal: 4),
                        child: Row(
                          children: [
                            SizedBox(
                              width: 22,
                              child: Center(
                                child: isNewer
                                    ? GlowDotAsset.green(
                                        key: ValueKey<String>('version_newer_dot_${rel.version}'),
                                        coreSize: 7.0,
                                        glowSize: 18.0,
                                      )
                                    : const SizedBox.shrink(),
                              ),
                            ),
                            const SizedBox(width: 4),
                            Expanded(
                              child: Row(
                                children: [
                                  Text(
                                    rel.version,
                                    style: Theme.of(itemCtx).textTheme.bodyMedium?.copyWith(
                                          fontWeight: FontWeight.w600,
                                        ),
                                  ),
                                  if (isCurrent) ...[
                                    const SizedBox(width: 6),
                                    Text(
                                      '(${l10n.versionCurrentTag})',
                                      style: Theme.of(itemCtx).textTheme.bodySmall,
                                    ),
                                  ],
                                ],
                              ),
                            ),
                            if (isThisDownloading) ...[
                              Text(
                                '$pct%',
                                style: Theme.of(itemCtx).textTheme.bodySmall?.copyWith(
                                      fontWeight: FontWeight.w700,
                                      color: Theme.of(itemCtx).colorScheme.primary,
                                      fontFeatures: const [FontFeature.tabularFigures()],
                                    ),
                              ),
                              const SizedBox(width: 4),
                            ],
                            Icon(
                              Icons.chevron_right_rounded,
                              size: 18,
                              color: Theme.of(itemCtx).textTheme.bodySmall?.color,
                            ),
                          ],
                        ),
                      ),
                    );
                  },
                ),
              );
            },
          ),
              const SizedBox(height: 12),
              const Divider(height: 1),
              const SizedBox(height: 10),
              _GithubStarPrompt(
                prefix: l10n.githubStarPrefix,
                linkText: l10n.githubStarLinkText,
                suffix: l10n.githubStarSuffix,
                url: AppUpdateService.repoPageUrl,
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dlgCtx).pop(),
            child: Text(l10n.okBtn),
          ),
        ],
      ),
    );
  }

  void _openVersionDetailDialog(
    BuildContext parentCtx,
    ReleaseVersionInfo rel, {
    required bool isCurrent,
  }) {
    final l10n = AppLocalizations.of(parentCtx)!;
    final showSubtitle = rel.title.isNotEmpty &&
        rel.title != rel.version &&
        rel.title != rel.tagName &&
        rel.title != 'v${rel.version}';
    final notesText = rel.releaseNotes.isNotEmpty
        ? rel.releaseNotes
        : l10n.versionReleaseNotesEmpty;

    showDialog<void>(
      context: parentCtx,
      builder: (detailCtx) {
        final theme = Theme.of(detailCtx);
        return AlertDialog(
          key: ValueKey<String>('version_detail_dialog_${rel.version}'),
          title: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Text(
                    rel.version,
                    style: theme.textTheme.titleMedium?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  if (isCurrent) ...[
                    const SizedBox(width: 8),
                    Text(
                      '(${l10n.versionCurrentTag})',
                      style: theme.textTheme.bodySmall,
                    ),
                  ],
                ],
              ),
              if (showSubtitle) ...[
                const SizedBox(height: 4),
                Text(
                  rel.title,
                  style: theme.textTheme.bodySmall,
                ),
              ],
            ],
          ),
          content: SizedBox(
            width: 340,
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 280),
              child: SingleChildScrollView(
                child: Text(
                  notesText,
                  key: ValueKey<String>('version_detail_notes_${rel.version}'),
                  style: theme.textTheme.bodyMedium?.copyWith(height: 1.45),
                ),
              ),
            ),
          ),
          actions: [
            ListenableBuilder(
              listenable: _updateService,
              builder: (btnCtx, _) {
                final downloadingVer = _updateService.downloadingVersion;
                final isThisDownloading = downloadingVer == rel.version;
                final canStart = downloadingVer == null;
                final progress = _updateService.downloadProgress;
                return Row(
                  mainAxisAlignment: MainAxisAlignment.end,
                  children: [
                    _VersionDownloadButton(
                      key: ValueKey<String>('version_download_btn_${rel.version}'),
                      label: l10n.versionDownloadBtn,
                      downloading: isThisDownloading,
                      progress: isThisDownloading ? progress : 0.0,
                      enabled: canStart,
                      onPressed: () async {
                        final ok = await _updateService.downloadAndInstall(rel);
                        if (!ok && mounted) {
                          ScaffoldMessenger.of(context).showSnackBar(
                            SnackBar(content: Text(l10n.versionDownloadFailed)),
                          );
                        }
                      },
                    ),
                    const SizedBox(width: 10),
                    Tooltip(
                      message: l10n.versionCancelTooltip,
                      child: ClipRRect(
                        borderRadius: BorderRadius.circular(8),
                        child: Material(
                          color: Colors.transparent,
                          child: InkWell(
                            key: const ValueKey<String>('version_detail_cancel_btn'),
                            onTap: () => Navigator.of(detailCtx).pop(),
                            child: Container(
                              width: 32,
                              height: 32,
                              decoration: BoxDecoration(
                                borderRadius: BorderRadius.circular(8),
                                border: Border.all(
                                  color: theme.dividerColor.withValues(alpha: 0.9),
                                  width: 1.0,
                                ),
                              ),
                              child: Icon(
                                Icons.close_rounded,
                                size: 17,
                                color: theme.colorScheme.onSurface,
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ],
                );
              },
            ),
          ],
        );
      },
    );
  }

  Widget _buildTopIconBtn({
    required Key key,
    required IconData icon,
    required String tooltip,
    required VoidCallback? onPressed,
    double size = 34,
    double iconSize = 18,
    bool showCenterGreenDot = false,
  }) {
    final theme = Theme.of(context);
    final enabled = onPressed != null;
    final borderColor = enabled
        ? theme.dividerColor.withValues(alpha: 0.85)
        : theme.disabledColor.withValues(alpha: 0.28);
    final fgColor = enabled ? theme.iconTheme.color : theme.disabledColor;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          key: key,
          onTap: onPressed,
          borderRadius: BorderRadius.circular(8),
          child: Container(
            width: size,
            height: size,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: Colors.transparent,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: borderColor, width: 1.0),
            ),
            child: showCenterGreenDot
                ? Stack(
                    alignment: Alignment.center,
                    children: [
                      Icon(icon, size: iconSize, color: fgColor),
                      const GlowDotAsset.green(
                        key: ValueKey<String>('home_settings_update_dot'),
                        coreSize: 4.5,
                        glowSize: 13.0,
                      ),
                    ],
                  )
                : Icon(icon, size: iconSize, color: fgColor),
          ),
        ),
      ),
    );
  }

  Widget _buildTopTextBtn({
    required Key key,
    IconData? icon,
    required String label,
    String? tooltip,
    required VoidCallback? onPressed,
  }) {
    final theme = Theme.of(context);
    final enabled = onPressed != null;
    final borderColor = enabled
        ? theme.dividerColor.withValues(alpha: 0.85)
        : theme.disabledColor.withValues(alpha: 0.28);
    final fgColor = enabled
        ? (theme.iconTheme.color ?? theme.colorScheme.onSurface)
        : theme.disabledColor;
    final btn = Material(
      color: Colors.transparent,
      child: InkWell(
        key: key,
        onTap: onPressed,
        borderRadius: BorderRadius.circular(8),
        child: Container(
          height: 34,
          padding: const EdgeInsets.symmetric(horizontal: 10),
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: Colors.transparent,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: borderColor, width: 1.0),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (icon != null) ...[
                Icon(icon, size: 18, color: fgColor),
                const SizedBox(width: 6),
              ],
              Text(
                label,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w500,
                  color: fgColor,
                ),
              ),
            ],
          ),
        ),
      ),
    );
    if (tooltip != null && tooltip.isNotEmpty) {
      return Tooltip(message: tooltip, child: btn);
    }
    return btn;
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
          child: LayoutBuilder(
            builder: (context, constraints) {
              final isPortrait = constraints.maxWidth <= constraints.maxHeight;
              const btnSize = 34.0;
              const btnIconSize = 18.0;
              final btnGap = isPortrait ? 3.0 : 6.0;

              final selectionToolbar = SizedBox(
                key: const ValueKey<String>('home_toolbar_slot'),
                height: 34,
                child: _selectionMode
                    ? ValueListenableBuilder<int>(
                        valueListenable: _selectionVersion,
                        builder: (context, _, _) => Row(
                          crossAxisAlignment: CrossAxisAlignment.center,
                          children: [
                            // Left-aligned actions: Copy, Paste, Apply Lightplate
                            _buildTopIconBtn(
                              key: const ValueKey<String>('home_copy_edits_btn'),
                              icon: Icons.content_copy_outlined,
                              tooltip: l10n.copyEdits,
                              onPressed: (_selectedIds.length == 1 && !_hasSelectedProject()) ? _copySelected : null,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                            SizedBox(width: btnGap),
                            _buildTopIconBtn(
                              key: const ValueKey<String>('home_paste_edits_btn'),
                              icon: Icons.content_paste_outlined,
                              tooltip: l10n.pasteEdits,
                              onPressed: (_clipboard != null && _hasSelectedImage())
                                  ? _pasteToSelected
                                  : null,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                            SizedBox(width: btnGap),
                            _buildTopIconBtn(
                              key: const ValueKey<String>('home_apply_film_btn'),
                              icon: Icons.photo_filter_outlined,
                              tooltip: l10n.applyFilm,
                              onPressed: _selectedIds.isNotEmpty ? _applyFilmPresetToSelected : null,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                            // Centered selection count
                            Expanded(
                              child: Center(
                                child: Padding(
                                  padding: const EdgeInsets.symmetric(horizontal: 4),
                                  child: FittedBox(
                                    fit: BoxFit.scaleDown,
                                    child: Text(
                                      _doubleExposurePrimaryItem != null
                                          ? l10n.doubleExposurePickSecondary
                                          : l10n.selectedCount(_selectedIds.length),
                                      maxLines: 1,
                                      style: (isPortrait
                                              ? theme.textTheme.bodySmall
                                              : theme.textTheme.bodyMedium)
                                          ?.copyWith(fontWeight: FontWeight.w500),
                                    ),
                                  ),
                                ),
                              ),
                            ),
                            // Right-aligned actions: Delete, Select All, Invert, Cancel (X)
                            TwoTapConfirmIconButton(
                              key: const ValueKey<String>('home_delete_edits_btn'),
                              icon: Icons.delete_outline,
                              tooltip: l10n.deleteEdits,
                              armedTooltip: l10n.deleteConfirmHint,
                              enabled: _selectedIds.isNotEmpty,
                              resetToken: _selectedIds.length ^ (_selectionMode ? 1 : 0),
                              onConfirmed: _deleteSelected,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                            SizedBox(width: btnGap),
                            _buildTopIconBtn(
                              key: const ValueKey<String>('home_select_all_btn'),
                              icon: Icons.select_all_outlined,
                              tooltip: l10n.selectAll,
                              onPressed: _items.isNotEmpty ? _selectAll : null,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                            SizedBox(width: btnGap),
                            _buildTopIconBtn(
                              key: const ValueKey<String>('home_invert_selection_btn'),
                              icon: Icons.flip_to_back_outlined,
                              tooltip: l10n.invertSelection,
                              onPressed: _items.isNotEmpty ? _invertSelection : null,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                            SizedBox(width: btnGap),
                            _buildTopIconBtn(
                              key: const ValueKey<String>('home_exit_selection_btn'),
                              icon: Icons.close,
                              tooltip: l10n.cancelSelect,
                              onPressed: _exitSelectionMode,
                              size: btnSize,
                              iconSize: btnIconSize,
                            ),
                          ],
                        ),
                      )
                    : const SizedBox.shrink(),
              );

              final titleColumn = Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text('光子流星~', style: theme.textTheme.headlineSmall),
                  Text('Photon Meteor by github.com/Garland677', style: theme.textTheme.bodySmall),
                ],
              );

              return Padding(
                padding: EdgeInsets.all(isPortrait ? 14 : 20),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    // Static title bar: title on left, Settings button only on right
                    Row(
                      crossAxisAlignment: CrossAxisAlignment.center,
                      children: [
                        Expanded(child: titleColumn),
                        ListenableBuilder(
                          listenable: _updateService,
                          builder: (ctx, _) => _buildTopIconBtn(
                            key: const ValueKey<String>('home_settings_btn'),
                            tooltip: l10n.settings,
                            icon: Icons.settings_outlined,
                            showCenterGreenDot: _updateService.hasNewerVersion,
                            onPressed: _openSettingsDialog,
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 10),
                    // Always-reserved toolbar slot prevents grid vertical jump on multi-select toggle
                    selectionToolbar,
                    SizedBox(height: isPortrait ? 10 : 12),
                    Expanded(
                      child: _loading
                          ? const Center(child: CircularProgressIndicator())
                          : _items.isEmpty
                              ? _buildEmptyState(l10n, theme)
                              : _buildPhotoGrid(l10n, theme, isPortrait: isPortrait),
                    ),
                    // Bottom split bar: Photos | Reference normally; Raw Engineer | Export in multi-select
                    const SizedBox(height: 10),
                    SizedBox(
                      key: const ValueKey<String>('home_import_bar'),
                      height: 46,
                      child: BrushedMetalSurface(
                        borderRadius: BorderRadius.circular(10),
                        child: _selectionMode
                            ? ValueListenableBuilder<int>(
                                valueListenable: _selectionVersion,
                                builder: (context, _, _) {
                                  final canRawEng = _canLaunchRawEngineer() &&
                                      _doubleExposurePrimaryItem == null;
                                  final canExport = _selectedIds.isNotEmpty &&
                                      _doubleExposurePrimaryItem == null;
                                  final rawColor = canRawEng
                                      ? theme.colorScheme.onSurface
                                      : theme.colorScheme.onSurface.withValues(alpha: 0.38);
                                  final exportColor = canExport
                                      ? theme.colorScheme.onSurface
                                      : theme.colorScheme.onSurface.withValues(alpha: 0.38);
                                  return Row(
                                    children: [
                                      Expanded(
                                        child: Material(
                                          color: Colors.transparent,
                                          child: InkWell(
                                            key: const ValueKey<String>('home_raw_engineer_btn'),
                                            onTap: canRawEng ? _launchRawEngineerFromSelection : null,
                                            borderRadius: const BorderRadius.horizontal(
                                              left: Radius.circular(10),
                                            ),
                                            child: Center(
                                              child: Row(
                                                mainAxisSize: MainAxisSize.min,
                                                children: [
                                                  Icon(
                                                    Icons.crop_square_rounded,
                                                    size: 19,
                                                    color: rawColor,
                                                  ),
                                                  const SizedBox(width: 6),
                                                  Text(
                                                    l10n.rawEngineer,
                                                    style: theme.textTheme.labelLarge?.copyWith(
                                                      color: rawColor,
                                                    ),
                                                  ),
                                                ],
                                              ),
                                            ),
                                          ),
                                        ),
                                      ),
                                      Container(
                                        width: 1,
                                        height: 22,
                                        color: theme.dividerColor.withValues(alpha: 0.65),
                                      ),
                                      Expanded(
                                        child: Material(
                                          color: Colors.transparent,
                                          child: InkWell(
                                            key: const ValueKey<String>('home_export_selected_btn'),
                                            onTap: canExport ? _exportSelected : null,
                                            borderRadius: const BorderRadius.horizontal(
                                              right: Radius.circular(10),
                                            ),
                                            child: Center(
                                              child: Row(
                                                mainAxisSize: MainAxisSize.min,
                                                children: [
                                                  Icon(
                                                    Icons.ios_share_outlined,
                                                    size: 18,
                                                    color: exportColor,
                                                  ),
                                                  const SizedBox(width: 6),
                                                  Text(
                                                    l10n.exportBtn,
                                                    style: theme.textTheme.labelLarge?.copyWith(
                                                      color: exportColor,
                                                    ),
                                                  ),
                                                ],
                                              ),
                                            ),
                                          ),
                                        ),
                                      ),
                                    ],
                                  );
                                },
                              )
                            : Row(
                                children: [
                                  Expanded(
                                    child: Material(
                                      color: Colors.transparent,
                                      child: InkWell(
                                        key: const ValueKey<String>('home_import_ref_btn'),
                                        onTap: _importReference,
                                        borderRadius: const BorderRadius.horizontal(
                                          left: Radius.circular(10),
                                        ),
                                        child: Center(
                                          child: Row(
                                            mainAxisSize: MainAxisSize.min,
                                            children: [
                                              _BarcodeGlyphIcon(
                                                key: const ValueKey<String>('home_import_ref_barcode_icon'),
                                                size: 18,
                                                color: theme.colorScheme.onSurface,
                                              ),
                                              const SizedBox(width: 6),
                                              Text(
                                                l10n.openSampleRiceBtn,
                                                style: theme.textTheme.labelLarge?.copyWith(
                                                  color: theme.colorScheme.onSurface,
                                                ),
                                              ),
                                            ],
                                          ),
                                        ),
                                      ),
                                    ),
                                  ),
                                  Container(
                                    width: 1,
                                    height: 22,
                                    color: theme.dividerColor.withValues(alpha: 0.65),
                                  ),
                                  Expanded(
                                    child: AppLongPressDetector(
                                      enableRightClickHold: false,
                                      behavior: HitTestBehavior.translucent,
                                      onLongPress: Platform.isAndroid
                                          ? () => _importPhotos(forceFilePicker: true)
                                          : null,
                                      child: Material(
                                        color: Colors.transparent,
                                        child: InkWell(
                                          key: const ValueKey<String>('home_import_photos_btn'),
                                          onTap: () => _importPhotos(),
                                          borderRadius: const BorderRadius.horizontal(
                                            right: Radius.circular(10),
                                          ),
                                          child: Center(
                                            child: Row(
                                              mainAxisSize: MainAxisSize.min,
                                              children: [
                                                Icon(
                                                  Icons.add_photo_alternate_outlined,
                                                  size: 19,
                                                  color: theme.colorScheme.onSurface,
                                                ),
                                                const SizedBox(width: 6),
                                                Text(
                                                  l10n.openFileBtn,
                                                  style: theme.textTheme.labelLarge?.copyWith(
                                                    color: theme.colorScheme.onSurface,
                                                  ),
                                                ),
                                              ],
                                            ),
                                          ),
                                        ),
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                      ),
                    ),
                    if (widget.showCameraBarOverride ?? Platform.isAndroid) ...[
                      const SizedBox(height: 10),
                      SizedBox(
                        key: const ValueKey<String>('home_camera_bar'),
                        height: 46,
                        child: Material(
                          color: Colors.transparent,
                          child: InkWell(
                            key: const ValueKey<String>('home_camera_launch_btn'),
                            onTap: _openCamera,
                            borderRadius: BorderRadius.circular(10),
                            child: BrushedMetalSurface(
                              borderRadius: BorderRadius.circular(10),
                              child: Center(
                                child: Icon(
                                  Icons.photo_camera_outlined,
                                  size: 22,
                                  color: theme.colorScheme.onSurface,
                                ),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ],
                  ],
                ),
              );
            },
          ),
        ),
      ),
    );
  }

  int? _hitTestGridIndex(Offset globalPos) {
    if (_items.isEmpty) return null;
    final gridCtx = _gridViewportKey.currentContext;
    if (gridCtx == null) return null;
    final gridBox = gridCtx.findRenderObject() as RenderBox?;
    if (gridBox == null || !gridBox.hasSize || !gridBox.attached) return null;
    final local = gridBox.globalToLocal(globalPos);
    final scrollOffset = _gridScrollCtrl.hasClients ? _gridScrollCtrl.offset : 0.0;
    return HomePage.computeGridHitIndex(
      viewportWidth: gridBox.size.width,
      viewportHeight: gridBox.size.height,
      localDx: local.dx,
      localDy: local.dy,
      scrollOffset: scrollOffset,
      itemCount: _items.length,
      isPortrait: _gridIsPortrait,
    );
  }

  void _applySlideRangeToIndex(int targetIdx) {
    final anchor = _slideAnchorIdx;
    final base = _slideBaseSelectedIds;
    if (anchor == null || base == null) return;
    final copiedId = _clipboard?.sourceItemId;
    final lo = math.min(anchor, targetIdx).clamp(0, _items.length - 1);
    final hi = math.max(anchor, targetIdx).clamp(0, _items.length - 1);
    final next = Set<String>.from(base);
    for (var i = lo; i <= hi; i++) {
      final id = _items[i].id;
      if (id == copiedId) continue;
      if (_slideSelectValue) {
        next.add(id);
      } else {
        next.remove(id);
      }
    }
    if (next.length != _selectedIds.length || !next.containsAll(_selectedIds)) {
      _selectedIds
        ..clear()
        ..addAll(next);
      _selectionVersion.value++;
    }
  }

  void _startSlideSelection(int idx, PhotoLibraryItem item) {
    if (_doubleExposurePrimaryItem != null) return;
    final isCopySource = _selectionMode && _clipboard?.sourceItemId == item.id;
    if (isCopySource) return;
    if (!_selectionMode) {
      _clipboard = null;
    }
    HapticFeedback.heavyImpact();
    final shouldSelect = _selectionMode ? !_selectedIds.contains(item.id) : true;
    _slideAnchorIdx = idx;
    _slideBaseSelectedIds = Set<String>.from(_selectedIds);
    _slideSelectValue = shouldSelect;
    setState(() {
      _selectionMode = true;
    });
    _applySlideRangeToIndex(idx);
    _slideAutoScrollTimer?.cancel();
    _slideAutoScrollTimer = Timer.periodic(
      const Duration(milliseconds: 16),
      (_) => _tickSlideAutoScroll(),
    );
  }

  void _updateSlideSelection(Offset globalPos) {
    if (_slideAnchorIdx == null) return;
    _lastSlideGlobalPos = globalPos;
    final hitIdx = _hitTestGridIndex(globalPos);
    if (hitIdx != null) {
      _applySlideRangeToIndex(hitIdx);
    }
  }

  void _endSlideSelection() {
    _slideAutoScrollTimer?.cancel();
    _slideAutoScrollTimer = null;
    _slideAnchorIdx = null;
    _slideBaseSelectedIds = null;
    _lastSlideGlobalPos = null;
  }

  void _tickSlideAutoScroll() {
    if (_slideAnchorIdx == null || _lastSlideGlobalPos == null || !_gridScrollCtrl.hasClients) {
      return;
    }
    final gridCtx = _gridViewportKey.currentContext;
    if (gridCtx == null) return;
    final gridBox = gridCtx.findRenderObject() as RenderBox?;
    if (gridBox == null || !gridBox.hasSize || !gridBox.attached) return;
    final gridRect = gridBox.localToGlobal(Offset.zero) & gridBox.size;
    final gy = _lastSlideGlobalPos!.dy;
    const edgeZone = 56.0;
    double delta = 0.0;
    if (gy < gridRect.top + edgeZone) {
      final ratio = ((gridRect.top + edgeZone) - gy) / edgeZone;
      delta = -8.0 * ratio.clamp(0.15, 1.5);
    } else if (gy > gridRect.bottom - edgeZone) {
      final ratio = (gy - (gridRect.bottom - edgeZone)) / edgeZone;
      delta = 8.0 * ratio.clamp(0.15, 1.5);
    }
    if (delta.abs() > 0.01) {
      final pos = _gridScrollCtrl.position;
      final next = (pos.pixels + delta).clamp(pos.minScrollExtent, pos.maxScrollExtent);
      if ((next - pos.pixels).abs() > 0.1) {
        _gridScrollCtrl.jumpTo(next);
        final hitIdx = _hitTestGridIndex(_lastSlideGlobalPos!);
        if (hitIdx != null) {
          _applySlideRangeToIndex(hitIdx);
        }
      }
    }
  }

  Widget _buildEmptyState(AppLocalizations l10n, ThemeData theme) {
    return Center(
      child: Text(
        l10n.libraryEmptyTitle,
        style: theme.textTheme.bodyMedium?.copyWith(
          color: theme.textTheme.bodySmall?.color?.withValues(alpha: 0.72),
        ),
      ),
    );
  }

  Widget _buildPhotoGrid(
    AppLocalizations l10n,
    ThemeData theme, {
    required bool isPortrait,
  }) {
    _gridIsPortrait = isPortrait;
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final maxCrossAxisExtent = isPortrait ? 220.0 : 260.0;

    return LayoutBuilder(
      builder: (context, gridConstraints) {
        const spacing = 12.0;
        final crossAxisCount = math.max(
          1,
          (gridConstraints.maxWidth / (maxCrossAxisExtent + spacing)).ceil(),
        );
        final usableWidth = math.max(
          0.0,
          gridConstraints.maxWidth - spacing * (crossAxisCount - 1),
        );
        final tileSize = usableWidth / crossAxisCount;
        final decodeWidth = (tileSize * dpr).ceil().clamp(160, 720);

        return GridView.builder(
          key: _gridViewportKey,
          controller: _gridScrollCtrl,
          padding: EdgeInsets.zero,
          gridDelegate: SliverGridDelegateWithMaxCrossAxisExtent(
            maxCrossAxisExtent: maxCrossAxisExtent,
            mainAxisSpacing: spacing,
            crossAxisSpacing: spacing,
            childAspectRatio: 0.88,
          ),
          itemCount: _items.length,
          itemBuilder: (context, idx) {
            final item = _items[idx];
            final isCopySource = _selectionMode && _clipboard?.sourceItemId == item.id;
            final isDePrimary = _selectionMode && _doubleExposurePrimaryItem?.id == item.id;
            final isLockedSource = isCopySource || isDePrimary;
            final isMissing = _missingOriginalIds.contains(item.id);
            final thumbPath = item.thumbnailPath;

            final placeholder = Container(
              color: theme.colorScheme.surfaceContainerHighest.withValues(alpha: 0.35),
              child: const Icon(Icons.image_outlined, size: 36),
            );

            final staticContent = RepaintBoundary(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Expanded(
                    child: Stack(
                      fit: StackFit.expand,
                children: [
                  if (thumbPath != null && thumbPath.isNotEmpty)
                    Padding(
                      padding: const EdgeInsets.all(6),
                      child: Center(
                        child: ClipRRect(
                          borderRadius: BorderRadius.circular(4),
                          child: Image.file(
                            File(thumbPath),
                            key: ValueKey<String>(thumbPath),
                            cacheWidth: decodeWidth,
                            gaplessPlayback: true,
                            filterQuality: FilterQuality.low,
                            fit: BoxFit.contain,
                            errorBuilder: (_, _, _) => placeholder,
                          ),
                        ),
                      ),
                    )
                  else
                    placeholder,
                  if (item.isProject)
                    Positioned(
                      key: ValueKey<String>('home_pmre_dot_${item.id}'),
                      left: 8,
                      bottom: 8,
                      child: const GlowDotAsset.yellow(coreSize: 8.0, glowSize: 28.0),
                    )
                  else if (item.isRaw)
                    Positioned(
                      key: ValueKey<String>('home_raw_dot_${item.id}'),
                      left: 8,
                      bottom: 8,
                      child: const GlowDotAsset.green(coreSize: 8.0, glowSize: 28.0),
                    ),
                  Positioned(
                    right: 8,
                    bottom: 8,
                    child: ValueListenableBuilder<Set<String>>(
                      valueListenable: ExportQueueService.instance.pendingItemIds,
                      builder: (context, pendingIds, _) {
                        final inQueue = pendingIds.contains(item.id);
                        if (!inQueue && !item.capturedByCamera && !item.isProject) {
                          return const SizedBox.shrink();
                        }
                        return RepaintBoundary(
                          child: KeyedSubtree(
                            key: ValueKey<String>('home_camera_dot_${item.id}'),
                            child: inQueue
                                ? const BreathingGlowDot.red(coreSize: 8.0, glowSize: 28.0)
                                : const GlowDotAsset.red(coreSize: 8.0, glowSize: 28.0),
                          ),
                        );
                      },
                    ),
                  ),
                  if (isLockedSource)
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
                          style: const TextStyle(fontSize: 10, color: Color(0xFFE4E4E4)),
                        ),
                      ),
                    ),
                ],
              ),
            ),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(6, 2, 6, 4),
                    child: Text(
                      item.displayName,
                      key: ValueKey<String>('home_photo_filename_${item.id}'),
                      maxLines: 1,
                      softWrap: false,
                      overflow: TextOverflow.ellipsis,
                      textAlign: TextAlign.center,
                      style: TextStyle(
                        fontSize: 10.5,
                        height: 1.15,
                        color: theme.colorScheme.onSurface.withValues(alpha: 0.72),
                      ),
                    ),
                  ),
                ],
              ),
            );

            return AppLongPressDetector(
              key: ValueKey<String>('home_photo_detector_${item.id}'),
              onTap: () {
                if (_selectionMode) {
                  if (_doubleExposurePrimaryItem != null) {
                    if (isDePrimary) return;
                    unawaited(_completeDoubleExposurePick(item));
                    return;
                  }
                  if (isLockedSource) return;
                  if (_selectedIds.contains(item.id)) {
                    _selectedIds.remove(item.id);
                    if (_selectedIds.isEmpty) {
                      _exitSelectionMode();
                      return;
                    }
                  } else {
                    _selectedIds.add(item.id);
                  }
                  _selectionVersion.value++;
                } else {
                  _openPhoto(item);
                }
              },
              onLongPress: () => _startSlideSelection(idx, item),
              onLongPressMoveUpdate: _updateSlideSelection,
              onLongPressEnd: _endSlideSelection,
              onLongPressCancel: _endSlideSelection,
              child: Opacity(
                key: ValueKey<String>('home_photo_opacity_${item.id}'),
                opacity: isLockedSource ? 0.38 : (isMissing ? 0.42 : 1.0),
                child: ValueListenableBuilder<int>(
                  valueListenable: _selectionVersion,
                  child: staticContent,
                  builder: (context, _, child) {
                    final isSel = _selectedIds.contains(item.id);
                    final isLastSel = isSel && _selectedIds.isNotEmpty && _selectedIds.last == item.id;
                    final isLight = theme.brightness == Brightness.light;
                    const Color selGreen = Color(0xFF22E58B);
                    final Color selSecondary =
                        isLight ? const Color(0xFFFF2A3B) : const Color(0xFFFFFFFF);
                    final Color selSecondaryGlow =
                        isLight ? const Color(0x99FF2A3B) : const Color(0x99FFFFFF);
                    final Color borderColor = isLastSel
                        ? selGreen
                        : isSel
                            ? selSecondary
                            : theme.dividerColor;
                    return DecoratedBox(
                      decoration: BoxDecoration(
                        borderRadius: BorderRadius.circular(6),
                        boxShadow: isLastSel
                            ? const [
                                BoxShadow(
                                  color: Color(0xAA22E58B),
                                  blurRadius: 10,
                                  spreadRadius: 0.6,
                                ),
                              ]
                            : isSel
                                ? [
                                    BoxShadow(
                                      color: selSecondaryGlow,
                                      blurRadius: 8,
                                      spreadRadius: 0.4,
                                    ),
                                  ]
                                : null,
                      ),
                      child: Card(
                        key: ValueKey<String>('home_photo_card_${item.id}'),
                        margin: EdgeInsets.zero,
                        elevation: 0,
                        clipBehavior: Clip.antiAlias,
                        color: theme.colorScheme.surfaceContainerHighest.withValues(alpha: 0.22),
                        shape: RoundedRectangleBorder(
                          borderRadius: BorderRadius.circular(6),
                          side: BorderSide(
                            color: borderColor,
                            width: isLastSel ? 2.2 : (isSel ? 1.8 : 1.0),
                          ),
                        ),
                        child: Stack(
                          fit: StackFit.expand,
                          children: [
                            ?child,
                          ],
                        ),
                      ),
                    );
                  },
                ),
              ),
            );
          },
        );
      },
    );
  }
}

class _VersionDownloadButton extends StatelessWidget {
  const _VersionDownloadButton({
    super.key,
    required this.label,
    required this.downloading,
    required this.progress,
    required this.enabled,
    required this.onPressed,
  });

  final String label;
  final bool downloading;
  final double progress;
  final bool enabled;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final fillColor = theme.colorScheme.primary.withValues(alpha: 0.38);
    final borderColor = downloading
        ? theme.colorScheme.primary
        : enabled
            ? theme.dividerColor.withValues(alpha: 0.9)
            : theme.disabledColor.withValues(alpha: 0.35);
    final fgColor = (enabled || downloading)
        ? theme.colorScheme.onSurface
        : theme.disabledColor;
    final pct = (progress.clamp(0.0, 1.0) * 100).round();

    return ClipRRect(
      borderRadius: BorderRadius.circular(8),
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          onTap: enabled ? onPressed : null,
          child: Container(
            width: 72,
            height: 32,
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: borderColor, width: downloading ? 1.2 : 1.0),
            ),
            child: Stack(
              fit: StackFit.expand,
              children: [
                if (downloading)
                  Align(
                    alignment: Alignment.bottomCenter,
                    child: FractionallySizedBox(
                      key: const ValueKey<String>('version_download_progress_fill'),
                      widthFactor: 1.0,
                      heightFactor: progress.clamp(0.0, 1.0),
                      child: ColoredBox(color: fillColor),
                    ),
                  ),
                Center(
                  child: downloading
                      ? Text(
                          '$pct%',
                          style: theme.textTheme.bodySmall?.copyWith(
                            fontWeight: FontWeight.w700,
                            color: fgColor,
                            fontFeatures: const [FontFeature.tabularFigures()],
                          ),
                        )
                      : Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Icon(Icons.download_rounded, size: 15, color: fgColor),
                            const SizedBox(width: 3),
                            Text(
                              label,
                              style: theme.textTheme.bodySmall?.copyWith(
                                fontWeight: FontWeight.w600,
                                color: fgColor,
                              ),
                            ),
                          ],
                        ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
class _BarcodeGlyphIcon extends StatelessWidget {
  const _BarcodeGlyphIcon({
    super.key,
    required this.size,
    required this.color,
  });

  final double size;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: size,
      height: size,
      child: CustomPaint(
        painter: _BarcodeGlyphPainter(color: color),
      ),
    );
  }
}

class _BarcodeGlyphPainter extends CustomPainter {
  const _BarcodeGlyphPainter({required this.color});

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final paint = Paint()
      ..color = color
      ..style = PaintingStyle.fill;
    final top = size.height * 0.16;
    final bottom = size.height * 0.84;
    final h = bottom - top;
    // Varying-width vertical bars resembling a crisp barcode glyph.
    const bars = <(double, double)>[
      (0.06, 0.11),
      (0.24, 0.07),
      (0.37, 0.14),
      (0.58, 0.08),
      (0.72, 0.07),
      (0.84, 0.10),
    ];
    for (final (xFrac, wFrac) in bars) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(size.width * xFrac, top, size.width * wFrac, h),
          const Radius.circular(0.6),
        ),
        paint,
      );
    }
  }

  @override
  bool shouldRepaint(covariant _BarcodeGlyphPainter oldDelegate) =>
      oldDelegate.color != color;
}
class _GithubStarPrompt extends StatefulWidget {
  const _GithubStarPrompt({
    required this.prefix,
    required this.linkText,
    required this.suffix,
    required this.url,
  });

  final String prefix;
  final String linkText;
  final String suffix;
  final String url;

  @override
  State<_GithubStarPrompt> createState() => _GithubStarPromptState();
}

class _GithubStarPromptState extends State<_GithubStarPrompt> {
  late final TapGestureRecognizer _tapRecognizer;

  @override
  void initState() {
    super.initState();
    _tapRecognizer = TapGestureRecognizer()
      ..onTap = () {
        unawaited(AppUpdateService.openExternalUrl(widget.url));
      };
  }

  @override
  void dispose() {
    _tapRecognizer.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final baseStyle = theme.textTheme.bodySmall?.copyWith(height: 1.45);
    final linkColor = theme.colorScheme.primary;
    return Text.rich(
      key: const ValueKey<String>('version_dialog_github_star_prompt'),
      TextSpan(
        style: baseStyle,
        children: [
          TextSpan(text: widget.prefix),
          TextSpan(
            text: widget.linkText,
            style: baseStyle?.copyWith(
              color: linkColor,
              fontWeight: FontWeight.w600,
              decoration: TextDecoration.underline,
              decorationColor: linkColor,
            ),
            mouseCursor: SystemMouseCursors.click,
            recognizer: _tapRecognizer,
          ),
          TextSpan(text: widget.suffix),
        ],
      ),
    );
  }
}

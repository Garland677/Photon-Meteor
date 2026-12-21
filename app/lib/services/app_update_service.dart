import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'app_settings_store.dart';
import 'storage_service.dart';

enum UpdateCheckStatus {
  idle,
  upToDate,
  updateAvailable,
  connectionFailed,
}

class ReleaseVersionInfo {
  const ReleaseVersionInfo({
    required this.version,
    required this.tagName,
    required this.assetName,
    required this.downloadUrl,
    this.title = '',
    this.releaseNotes = '',
    this.assetSize = 0,
    this.publishedAt,
  });

  final String version;
  final String tagName;
  final String assetName;
  final String downloadUrl;
  final String title;
  final String releaseNotes;
  final int assetSize;
  final String? publishedAt;
}

class PendingUpdateResult {
  const PendingUpdateResult({
    required this.success,
    required this.targetVersion,
    this.errorMessage,
  });

  final bool success;
  final String targetVersion;
  final String? errorMessage;
}

typedef ReleasesJsonFetcher = Future<List<Map<String, dynamic>>> Function();
typedef AssetDownloader = Future<File> Function(
  ReleaseVersionInfo release,
  void Function(double progress) onProgress,
);
typedef PackageInstaller = Future<bool> Function(
  ReleaseVersionInfo release,
  File downloadedFile,
);

/// Handles GitHub release checking, single-task version downloading with progress,
/// platform update script/installer launch, post-restart update result reporting,
/// and guaranteed update-cache cleanup.
class AppUpdateService extends ChangeNotifier {
  AppUpdateService({
    ReleasesJsonFetcher? releasesFetcher,
    AssetDownloader? assetDownloader,
    PackageInstaller? packageInstaller,
    bool? isAndroidOverride,
    bool? isWindowsOverride,
    Directory? resultDirOverride,
  })  : _releasesFetcher = releasesFetcher,
        _assetDownloader = assetDownloader,
        _packageInstaller = packageInstaller,
        _isAndroidOverride = isAndroidOverride,
        _isWindowsOverride = isWindowsOverride,
        _resultDirOverride = resultDirOverride;

  static final AppUpdateService instance = AppUpdateService();

  static const String repoPageUrl = 'https://github.com/Garland677/Photon-Meteor';
  static const String releasesPageUrl = 'https://github.com/Garland677/Photon-Meteor/releases';

  /// Test-only hook to intercept external browser launches in widget tests.
  static Future<bool> Function(String url)? debugUrlLauncherOverride;

  /// Opens an external HTTP(S) URL in the platform's default browser.
  static Future<bool> openExternalUrl(String url) async {
    final trimmed = url.trim();
    if (!trimmed.startsWith('https://') && !trimmed.startsWith('http://')) {
      return false;
    }
    final override = debugUrlLauncherOverride;
    if (override != null) {
      return override(trimmed);
    }
    try {
      if (Platform.isAndroid) {
        final ok = await _updateChannel.invokeMethod<bool>(
          'openUrl',
          <String, dynamic>{'url': trimmed},
        );
        return ok ?? false;
      }
      if (Platform.isWindows) {
        await Process.start(
          'explorer.exe',
          <String>[trimmed],
          mode: ProcessStartMode.detached,
        );
        return true;
      }
      if (Platform.isMacOS) {
        await Process.start(
          'open',
          <String>[trimmed],
          mode: ProcessStartMode.detached,
        );
        return true;
      }
      if (Platform.isLinux) {
        await Process.start(
          'xdg-open',
          <String>[trimmed],
          mode: ProcessStartMode.detached,
        );
        return true;
      }
    } catch (_) {}
    return false;
  }
  static const String releasesApiUrl =
      'https://api.github.com/repos/Garland677/Photon-Meteor/releases?per_page=30';
  static const String releasesAtomUrl =
      'https://github.com/Garland677/Photon-Meteor/releases.atom';
  static const MethodChannel _updateChannel = MethodChannel('com.photonmeteor/update');
  static const String pendingUpdateResultFileName = 'pending_update_result.json';
  static const String updateLogFileName = 'photon_meteor_update.log';
  /// Minimum release version exposed in the in-app version list.
  /// Versions below 1.2.2 lack in-app networking/update support and would strand users.
  static const String minSupportedReleaseVersion = '1.2.2';

  /// Live-verified GitHub mirror prefixes supporting both `releases.atom` and binary downloads.
  static const List<String> atomMirrorPrefixes = <String>[
    'https://gh-proxy.com/',
    'https://gh-proxy.org/',
    'https://hk.gh-proxy.com/',
    'https://cdn.gh-proxy.com/',
  ];

  /// Live-verified GitHub mirror prefixes supporting Release APK/ZIP binary downloads.
  static const List<String> downloadMirrorPrefixes = <String>[
    'https://gh-proxy.com/',
    'https://gh-proxy.org/',
    'https://hk.gh-proxy.com/',
    'https://cdn.gh-proxy.com/',
    'https://ghfast.top/',
  ];

  /// Returns candidate URLs in priority order: direct GitHub URL first, followed by mirrors.
  static List<String> buildCandidateUrls(String originalUrl, List<String> mirrorPrefixes) {
    final out = <String>[originalUrl];
    for (final prefix in mirrorPrefixes) {
      final norm = prefix.endsWith('/') ? prefix : '$prefix/';
      out.add('$norm$originalUrl');
    }
    return out;
  }

  /// Validates that downloaded bytes begin with the ZIP/APK local file header magic (`PK`).
  /// Rejects broken mirrors that return HTTP 200 HTML error/interstitial pages.
  static bool isValidZipOrApkHeader(List<int> bytes) =>
      bytes.length >= 2 && bytes[0] == 0x50 && bytes[1] == 0x4B;

  static final RegExp _threePartVersionRe = RegExp(r'^v?(\d+)\.(\d+)\.(\d+)$');

  final ReleasesJsonFetcher? _releasesFetcher;
  final AssetDownloader? _assetDownloader;
  final PackageInstaller? _packageInstaller;
  final bool? _isAndroidOverride;
  final bool? _isWindowsOverride;
  final Directory? _resultDirOverride;

  bool get _isAndroid => _isAndroidOverride ?? Platform.isAndroid;
  bool get _isWindows => _isWindowsOverride ?? Platform.isWindows;

  UpdateCheckStatus _status = UpdateCheckStatus.idle;
  List<ReleaseVersionInfo> _releases = const [];
  String _currentVersion = '1.3.2';
  String? _downloadingVersion;
  double _downloadProgress = 0.0;
  String? _lastError;
  bool _checking = false;
  DateTime? _lastCheckAt;

  UpdateCheckStatus get status => _status;
  List<ReleaseVersionInfo> get releases => _releases;
  String get currentVersion => _currentVersion;
  String? get downloadingVersion => _downloadingVersion;
  double get downloadProgress => _downloadProgress;
  String? get lastError => _lastError;
  bool get isChecking => _checking;
  bool get isDownloading => _downloadingVersion != null;

  bool get hasNewerVersion {
    if (_status == UpdateCheckStatus.updateAvailable) return true;
    for (final r in _releases) {
      if (compareSemver(r.version, _currentVersion) > 0) {
        return true;
      }
    }
    return false;
  }

  bool isVersionNewer(String version) => compareSemver(version, _currentVersion) > 0;

  /// Parses a strict three-digit semantic version (`X.Y.Z`, optionally prefixed with `v`).
  /// Returns `null` if invalid.
  static List<int>? parseThreePartVersion(String raw) {
    final m = _threePartVersionRe.firstMatch(raw.trim());
    if (m == null) return null;
    final major = int.tryParse(m.group(1)!);
    final minor = int.tryParse(m.group(2)!);
    final patch = int.tryParse(m.group(3)!);
    if (major == null || minor == null || patch == null) return null;
    return <int>[major, minor, patch];
  }

  /// Normalizes a valid three-digit version string to `X.Y.Z`.
  static String? normalizeVersion(String raw) {
    final parts = parseThreePartVersion(raw);
    if (parts == null) return null;
    return '${parts[0]}.${parts[1]}.${parts[2]}';
  }

  /// Compares two three-part semantic versions. Returns >0 if a > b, <0 if a < b, 0 if equal.
  static int compareSemver(String a, String b) {
    final pa = parseThreePartVersion(a);
    final pb = parseThreePartVersion(b);
    if (pa == null && pb == null) return 0;
    if (pa == null) return -1;
    if (pb == null) return 1;
    for (int i = 0; i < 3; i++) {
      if (pa[i] != pb[i]) return pa[i].compareTo(pb[i]);
    }
    return 0;
  }

  /// Fixed release package filename for the current platform.
  String expectedAssetName(String version) {
    final clean = normalizeVersion(version) ?? version.trim();
    if (_isAndroid) {
      return 'Photon-Meteor-v$clean-android-arm64.apk';
    }
    if (_isWindows) {
      return 'Photon-Meteor-v$clean-windows-x64.zip';
    }
    return 'Photon-Meteor-v$clean-windows-x64.zip';
  }

  /// Parses raw GitHub Releases JSON list into platform-matched [ReleaseVersionInfo] entries
  /// sorted descending by version.
  List<ReleaseVersionInfo> parseReleasesJson(List<Map<String, dynamic>> rawList) {
    final out = <ReleaseVersionInfo>[];
    final seen = <String>{};
    for (final item in rawList) {
      if (item['draft'] == true || item['prerelease'] == true) continue;
      final tag = (item['tag_name'] ?? item['name'] ?? '').toString().trim();
      final norm = normalizeVersion(tag);
      if (norm == null || !seen.add(norm)) continue;
      if (compareSemver(norm, minSupportedReleaseVersion) < 0) continue;

      final targetAssetName = expectedAssetName(norm);
      String? downloadUrl;
      int assetSize = 0;

      final assets = item['assets'];
      if (assets is List) {
        for (final a in assets) {
          if (a is! Map) continue;
          final name = a['name']?.toString() ?? '';
          if (name.toLowerCase() == targetAssetName.toLowerCase()) {
            downloadUrl = a['browser_download_url']?.toString();
            assetSize = (a['size'] as num?)?.toInt() ?? 0;
            break;
          }
        }
      }
      // Fallback to canonical GitHub Release asset URL (fixed naming format)
      downloadUrl ??=
          'https://github.com/Garland677/Photon-Meteor/releases/download/$tag/$targetAssetName';

      final title = (item['name'] ?? '').toString().trim();
      final body = (item['body'] ?? '').toString().replaceAll('\r\n', '\n').trim();

      out.add(
        ReleaseVersionInfo(
          version: norm,
          tagName: tag,
          assetName: targetAssetName,
          downloadUrl: downloadUrl,
          title: title,
          releaseNotes: body,
          assetSize: assetSize,
          publishedAt: item['published_at']?.toString(),
        ),
      );
    }
    out.sort((a, b) => compareSemver(b.version, a.version));
    return out;
  }

  /// Checks GitHub Releases for updates. Safe to call on every HomePage entry.
  Future<UpdateCheckStatus> checkForUpdates({
    required String currentVersion,
    bool force = false,
  }) async {
    final normCurrent = normalizeVersion(currentVersion);
    if (normCurrent != null) {
      _currentVersion = normCurrent;
    }
    if (_checking) return _status;
    if (!force &&
        _lastCheckAt != null &&
        _status != UpdateCheckStatus.idle &&
        DateTime.now().difference(_lastCheckAt!).inSeconds < 8) {
      return _status;
    }

    _checking = true;
    _lastError = null;
    notifyListeners();

    try {
      final rawList = _releasesFetcher != null
          ? await _releasesFetcher()
          : await _fetchReleasesFromGithub();
      final parsed = parseReleasesJson(rawList);
      _releases = parsed;
      final newer = parsed.any((r) => compareSemver(r.version, _currentVersion) > 0);
      _status = newer ? UpdateCheckStatus.updateAvailable : UpdateCheckStatus.upToDate;
      _lastCheckAt = DateTime.now();
    } catch (e) {
      _status = UpdateCheckStatus.connectionFailed;
      _lastError = e.toString();
      _lastCheckAt = DateTime.now();
    } finally {
      _checking = false;
      notifyListeners();
    }
    return _status;
  }

  /// Parses `reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings"`
  /// output and returns a `host:port` proxy string when `ProxyEnable` is `0x1`, or `null`.
  static String? parseWindowsRegistryProxyOutput(String regOutput) {
    final enableMatch = RegExp(r'ProxyEnable\s+REG_DWORD\s+0x([0-9a-fA-F]+)').firstMatch(regOutput);
    if (enableMatch == null) return null;
    final enabled = int.tryParse(enableMatch.group(1)!, radix: 16) ?? 0;
    if (enabled == 0) return null;

    final serverMatch = RegExp(r'ProxyServer\s+REG_SZ\s+(.+)').firstMatch(regOutput);
    if (serverMatch == null) return null;
    final raw = serverMatch.group(1)!.trim();
    if (raw.isEmpty) return null;

    String? pick;
    if (raw.contains('=')) {
      for (final part in raw.split(';')) {
        final kv = part.trim().split('=');
        if (kv.length != 2) continue;
        final scheme = kv[0].trim().toLowerCase();
        final addr = kv[1].trim();
        if (scheme == 'https' && addr.contains(':')) {
          pick = addr;
          break;
        }
        if (scheme == 'http' && addr.contains(':') && pick == null) {
          pick = addr;
        }
      }
    } else if (raw.contains(':')) {
      pick = raw;
    }
    if (pick == null) return null;
    pick = pick.replaceFirst(RegExp(r'^https?://', caseSensitive: false), '').trim();
    return pick.contains(':') ? pick : null;
  }

  Future<String?> _readWindowsSystemProxy() async {
    if (!_isWindows) return null;
    try {
      final res = await Process.run(
        'reg.exe',
        const <String>[
          'query',
          r'HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings',
        ],
      ).timeout(const Duration(seconds: 2));
      if (res.exitCode != 0) return null;
      return parseWindowsRegistryProxyOutput(res.stdout?.toString() ?? '');
    } catch (_) {
      return null;
    }
  }

  /// Parses GitHub's public `releases.atom` feed into the same JSON-like map structure
  /// consumed by [parseReleasesJson]. Used as a rate-limit-free fallback when
  /// `api.github.com` returns HTTP 403/429 or fails on shared proxy/NAT IPs.
  static List<Map<String, dynamic>> parseReleasesAtomXml(String xml) {
    String unescapeXml(String s) => s
        .replaceAll('&lt;', '<')
        .replaceAll('&gt;', '>')
        .replaceAll('&quot;', '"')
        .replaceAll('&#39;', "'")
        .replaceAll('&apos;', "'")
        .replaceAll('&amp;', '&');

    String htmlToPlainNotes(String rawHtml) {
      var s = unescapeXml(rawHtml);
      s = s.replaceAll(RegExp(r'<h[1-6][^>]*>', caseSensitive: false), '\n# ');
      s = s.replaceAll(RegExp(r'</h[1-6]>', caseSensitive: false), '\n');
      s = s.replaceAll(RegExp(r'<li[^>]*>', caseSensitive: false), '- ');
      s = s.replaceAll(RegExp(r'</li>', caseSensitive: false), '\n');
      s = s.replaceAll(RegExp(r'<br\s*/?>', caseSensitive: false), '\n');
      s = s.replaceAll(RegExp(r'</p>', caseSensitive: false), '\n');
      s = s.replaceAll(RegExp(r'<[^>]+>'), '');
      s = unescapeXml(s);
      s = s.replaceAll('\r\n', '\n').replaceAll(RegExp(r'\n{3,}'), '\n\n').trim();
      return s;
    }

    final out = <Map<String, dynamic>>[];
    final entryRe = RegExp(r'<entry\b[^>]*>([\s\S]*?)</entry>', caseSensitive: false);
    for (final m in entryRe.allMatches(xml)) {
      final entry = m.group(1) ?? '';
      final linkMatch = RegExp(
        r'''<link[^>]+href=["'][^"']*/releases/tag/([^"']+)["']''',
        caseSensitive: false,
      ).firstMatch(entry);
      final titleMatch = RegExp(r'<title[^>]*>([\s\S]*?)</title>', caseSensitive: false).firstMatch(entry);
      final updatedMatch = RegExp(r'<updated[^>]*>([\s\S]*?)</updated>', caseSensitive: false).firstMatch(entry);
      final contentMatch = RegExp(r'<content[^>]*>([\s\S]*?)</content>', caseSensitive: false).firstMatch(entry);

      final rawTag = linkMatch != null
          ? Uri.decodeComponent(linkMatch.group(1)!.trim())
          : unescapeXml(titleMatch?.group(1)?.trim() ?? '');
      if (rawTag.isEmpty) continue;

      final title = unescapeXml(titleMatch?.group(1)?.trim() ?? rawTag);
      final updated = updatedMatch?.group(1)?.trim();
      final body = contentMatch != null ? htmlToPlainNotes(contentMatch.group(1) ?? '') : '';

      out.add(<String, dynamic>{
        'tag_name': rawTag,
        'name': title,
        'draft': false,
        'prerelease': false,
        'body': body,
        'published_at': updated,
        'assets': const <Map<String, dynamic>>[],
      });
    }
    return out;
  }

  Future<HttpClient> _createHttpClient({
    Duration connectionTimeout = const Duration(seconds: 12),
  }) async {
    final client = HttpClient();
    client.connectionTimeout = connectionTimeout;

    String? systemProxy;
    if (_isAndroid) {
      try {
        final raw = await _updateChannel.invokeMethod<String>('getSystemProxy');
        if (raw != null && raw.trim().isNotEmpty && raw.contains(':')) {
          systemProxy = raw.trim();
        }
      } catch (_) {}
    } else if (_isWindows) {
      final hasEnvProxy = Platform.environment.keys.any(
        (k) => k.toLowerCase() == 'https_proxy' || k.toLowerCase() == 'http_proxy',
      );
      if (!hasEnvProxy) {
        systemProxy = await _readWindowsSystemProxy();
      }
    }

    if (systemProxy != null) {
      client.findProxy = (_) => 'PROXY $systemProxy; DIRECT';
    } else {
      client.findProxy = (uri) => HttpClient.findProxyFromEnvironment(
            uri,
            environment: Platform.environment,
          );
    }
    return client;
  }

  Future<List<Map<String, dynamic>>> _fetchReleasesFromAtomUrl(
    HttpClient client,
    String url,
  ) async {
    final req = await client
        .getUrl(Uri.parse(url))
        .timeout(const Duration(seconds: 8));
    req.headers.set(HttpHeaders.userAgentHeader, 'Photon-Meteor/$_currentVersion');
    req.headers.set(HttpHeaders.acceptHeader, 'application/atom+xml, application/xml, text/xml');
    final resp = await req.close().timeout(const Duration(seconds: 10));
    if (resp.statusCode != HttpStatus.ok) {
      throw HttpException('GitHub releases feed returned HTTP ${resp.statusCode} ($url)');
    }
    final body = await resp.transform(utf8.decoder).join().timeout(const Duration(seconds: 10));
    if (!body.contains('<feed')) {
      throw FormatException('Non-Atom response from $url');
    }
    final parsed = parseReleasesAtomXml(body);
    if (parsed.isEmpty) {
      throw FormatException('No release entries found in $url');
    }
    return parsed;
  }

  /// Fetches releases directly from `releases.atom` (no 60/hr `api.github.com` rate limit),
  /// automatically falling back across verified GitHub mirrors when direct access fails.
  Future<List<Map<String, dynamic>>> _fetchReleasesFromGithub() async {
    final client = await _createHttpClient(connectionTimeout: const Duration(seconds: 8));
    Object? lastError;
    try {
      for (final url in buildCandidateUrls(releasesAtomUrl, atomMirrorPrefixes)) {
        try {
          return await _fetchReleasesFromAtomUrl(client, url);
        } catch (e) {
          lastError = e;
        }
      }
      throw lastError ?? const HttpException('Failed to fetch GitHub releases');
    } finally {
      client.close(force: true);
    }
  }

  Future<Directory> _resolveUpdateCacheDir() async {
    if (_isAndroid) {
      try {
        final nativeDir = await _updateChannel.invokeMethod<String>('getUpdateCacheDir');
        if (nativeDir != null && nativeDir.isNotEmpty) {
          final dir = Directory(nativeDir);
          if (!await dir.exists()) {
            await dir.create(recursive: true);
          }
          return dir;
        }
      } catch (_) {}
    }
    final temp = await getTemporaryDirectory();
    final dir = Directory('${temp.path}${Platform.pathSeparator}photon_meteor_update');
    if (!await dir.exists()) {
      await dir.create(recursive: true);
    }
    return dir;
  }

  Future<File> resolvePendingUpdateResultFile() async {
    final dir = _resultDirOverride ?? await getApplicationSupportDirectory();
    if (!dir.existsSync()) {
      dir.createSync(recursive: true);
    }
    return File('${dir.path}${Platform.pathSeparator}$pendingUpdateResultFileName');
  }

  Future<File> resolveUpdateLogFile() async {
    if (_resultDirOverride != null) {
      if (!_resultDirOverride.existsSync()) {
        _resultDirOverride.createSync(recursive: true);
      }
      return File('${_resultDirOverride.path}${Platform.pathSeparator}$updateLogFileName');
    }
    if (_isWindows) {
      try {
        final appSettings = await AppSettingsStore.instance.load();
        final exportDirPath = await StorageService.instance.resolveWindowsExportDir(
          appSettings.windowsLightplateDir,
        );
        final exportDir = Directory(exportDirPath);
        if (!exportDir.existsSync()) {
          exportDir.createSync(recursive: true);
        }
        return File('${exportDir.path}${Platform.pathSeparator}$updateLogFileName');
      } catch (_) {}
    }
    final dir = await getApplicationSupportDirectory();
    if (!dir.existsSync()) {
      dir.createSync(recursive: true);
    }
    return File('${dir.path}${Platform.pathSeparator}$updateLogFileName');
  }

  /// Writes a pre-flight failure marker before launching the detached Windows updater
  /// so that if PowerShell fails to start or is killed externally, the next launch still
  /// surfaces a clear error dialog instead of failing silently.
  Future<void> writePreflightUpdateResult({
    required String targetVersion,
    required File resultFile,
    required File logFile,
  }) async {
    final payload = jsonEncode(<String, dynamic>{
      'status': 'failed',
      'targetVersion': targetVersion,
      'error': 'Updater did not finish (see ${logFile.path})',
    });
    await resultFile.writeAsString(payload, flush: true);
  }

  /// Reads and immediately deletes any pending update result written by the Windows updater.
  /// Returns `null` if no update result marker exists.
  Future<PendingUpdateResult?> consumePendingUpdateResult() async {
    try {
      final file = await resolvePendingUpdateResultFile();
      if (!file.existsSync()) return null;
      final raw = file.readAsStringSync(encoding: utf8);
      try {
        if (file.existsSync()) file.deleteSync();
      } catch (_) {}
      final cleaned = raw.replaceFirst('\uFEFF', '').trim();
      if (cleaned.isEmpty) return null;
      final decoded = jsonDecode(cleaned);
      if (decoded is! Map) return null;
      final status = decoded['status']?.toString().trim().toLowerCase() ?? '';
      final targetVersion = decoded['targetVersion']?.toString().trim() ?? '';
      final err = decoded['error']?.toString().trim();
      if (status != 'success' && status != 'failed') return null;
      return PendingUpdateResult(
        success: status == 'success',
        targetVersion: targetVersion.isNotEmpty ? targetVersion : _currentVersion,
        errorMessage: (err != null && err.isNotEmpty) ? err : null,
      );
    } catch (_) {
      return null;
    }
  }

  /// Removes any leftover update cache files (APK / ZIP / extracted dirs / scripts).
  Future<void> cleanupUpdateCache() async {
    if (isDownloading) return;
    if (_isAndroid) {
      try {
        await _updateChannel.invokeMethod('cleanupUpdateCache');
      } catch (_) {}
    }
    try {
      final temp = await getTemporaryDirectory();
      final dir = Directory('${temp.path}${Platform.pathSeparator}photon_meteor_update');
      if (await dir.exists()) {
        await dir.delete(recursive: true);
      }
    } catch (_) {}
  }

  /// Downloads [release] (enforcing single active download) and triggers platform installation.
  /// Allows re-downloading the currently installed version for repair.
  Future<bool> downloadAndInstall(ReleaseVersionInfo release) async {
    if (_downloadingVersion != null) {
      return false;
    }
    _downloadingVersion = release.version;
    _downloadProgress = 0.0;
    _lastError = null;
    notifyListeners();

    File? downloadedFile;
    var keepCacheForSystemInstaller = false;
    try {
      if (_assetDownloader != null) {
        downloadedFile = await _assetDownloader(release, (p) {
          _downloadProgress = p.clamp(0.0, 1.0);
          notifyListeners();
        });
      } else {
        downloadedFile = await _downloadReleaseAsset(release);
      }
      _downloadProgress = 1.0;
      notifyListeners();

      bool ok;
      if (_packageInstaller != null) {
        ok = await _packageInstaller(release, downloadedFile);
      } else if (_isAndroid) {
        ok = await _installAndroidApk(downloadedFile);
        // Android PackageInstaller reads the APK asynchronously after Intent launch;
        // startup cleanupUpdateCache() will purge it on next launch.
        keepCacheForSystemInstaller = ok;
      } else if (_isWindows) {
        ok = await _installWindowsZip(release, downloadedFile);
        // Windows updater script deletes the entire update cache directory after replacing files.
        keepCacheForSystemInstaller = ok;
      } else {
        ok = false;
      }
      if (!ok) {
        _lastError = 'Install failed';
      }
      return ok;
    } catch (e) {
      _lastError = e.toString();
      return false;
    } finally {
      _downloadingVersion = null;
      _downloadProgress = 0.0;
      notifyListeners();
      if (!keepCacheForSystemInstaller) {
        await _deleteFileQuietly(downloadedFile);
        await cleanupUpdateCache();
      }
    }
  }

  Future<File> _downloadSingleUrlToFile({
    required HttpClient client,
    required String url,
    required File dst,
    required File tmp,
    required int fallbackTotalBytes,
  }) async {
    if (await tmp.exists()) {
      await tmp.delete();
    }
    IOSink? sink;
    try {
      final req = await client
          .getUrl(Uri.parse(url))
          .timeout(const Duration(seconds: 12));
      req.headers.set(HttpHeaders.userAgentHeader, 'Photon-Meteor/$_currentVersion');
      final resp = await req.close().timeout(const Duration(seconds: 15));
      if (resp.statusCode != HttpStatus.ok) {
        throw HttpException('Download failed with HTTP ${resp.statusCode} ($url)');
      }
      final totalBytes = resp.contentLength > 0 ? resp.contentLength : fallbackTotalBytes;
      sink = tmp.openWrite();
      final headerProbe = <int>[];
      int received = 0;
      int lastNotifyMs = 0;
      await for (final chunk in resp) {
        if (headerProbe.length < 4) {
          for (final b in chunk) {
            if (headerProbe.length >= 4) break;
            headerProbe.add(b);
          }
          if (headerProbe.length >= 2 && !isValidZipOrApkHeader(headerProbe)) {
            throw FormatException('Invalid ZIP/APK header from $url');
          }
        }
        sink.add(chunk);
        received += chunk.length;
        if (totalBytes > 0) {
          final now = DateTime.now().millisecondsSinceEpoch;
          if (now - lastNotifyMs >= 60 || received >= totalBytes) {
            lastNotifyMs = now;
            _downloadProgress = (received / totalBytes).clamp(0.0, 0.99);
            notifyListeners();
          }
        }
      }
      await sink.flush();
      await sink.close();
      sink = null;
      if (received < 64 || !isValidZipOrApkHeader(headerProbe)) {
        throw FormatException('Incomplete or invalid archive downloaded from $url');
      }
      if (await dst.exists()) {
        await dst.delete();
      }
      await tmp.rename(dst.path);
      return dst;
    } catch (_) {
      try {
        await sink?.close();
      } catch (_) {}
      await _deleteFileQuietly(tmp);
      rethrow;
    }
  }

  Future<File> _downloadReleaseAsset(ReleaseVersionInfo release) async {
    final cacheDir = await _resolveUpdateCacheDir();
    final dst = File('${cacheDir.path}${Platform.pathSeparator}${release.assetName}');
    if (await dst.exists()) {
      await dst.delete();
    }
    final tmp = File('${dst.path}.part');

    final client = await _createHttpClient(connectionTimeout: const Duration(seconds: 12));
    Object? lastErr;
    try {
      for (final url in buildCandidateUrls(release.downloadUrl, downloadMirrorPrefixes)) {
        try {
          _downloadProgress = 0.0;
          notifyListeners();
          return await _downloadSingleUrlToFile(
            client: client,
            url: url,
            dst: dst,
            tmp: tmp,
            fallbackTotalBytes: release.assetSize,
          );
        } catch (e) {
          lastErr = e;
        }
      }
      await _deleteFileQuietly(dst);
      throw lastErr ?? const HttpException('All download sources failed');
    } finally {
      client.close(force: true);
    }
  }

  Future<bool> _installAndroidApk(File apkFile) async {
    final ok = await _updateChannel.invokeMethod<bool>('installApk', {
      'apkPath': apkFile.path,
    });
    return ok ?? false;
  }

  /// Extracts the raw executable filename without URL percent-encoding spaces or non-ASCII chars.
  static String extractExecutableName(String resolvedExecutable) {
    final parts = resolvedExecutable.split(RegExp(r'[\\/]')).where((s) => s.isNotEmpty).toList();
    return parts.isNotEmpty ? parts.last : 'photon_meteor.exe';
  }

  /// Encodes [text] as UTF-8 with BOM so Windows PowerShell 5.1 never falls back to ANSI/GBK.
  static List<int> encodeUtf8WithBom(String text) => <int>[0xEF, 0xBB, 0xBF, ...utf8.encode(text)];

  /// Resolves the absolute Windows PowerShell 5.1 executable path when available.
  static String resolveWindowsPowerShellPath({String? systemRoot}) {
    final root = (systemRoot ?? Platform.environment['SystemRoot'] ?? r'C:\Windows')
        .replaceAll(RegExp(r'[\\/]+$'), '');
    final candidate = '$root\\System32\\WindowsPowerShell\\v1.0\\powershell.exe';
    if (systemRoot != null) return candidate;
    return File(candidate).existsSync() ? candidate : 'powershell.exe';
  }

  /// Builds the UTF-8 JSON configuration consumed by [buildWindowsConfigDrivenUpdateScript].
  static Map<String, dynamic> buildWindowsUpdateConfig({
    required int targetPid,
    required String zipPath,
    required String extractDir,
    required String installDir,
    required String exeName,
    required String cacheDir,
    required String resultFilePath,
    required String logFilePath,
    required String targetVersion,
  }) {
    return <String, dynamic>{
      'targetPid': targetPid,
      'zipPath': zipPath,
      'extractDir': extractDir,
      'installDir': installDir,
      'exeName': exeName,
      'cacheDir': cacheDir,
      'resultFilePath': resultFilePath,
      'logFilePath': logFilePath,
      'targetVersion': targetVersion,
    };
  }

  /// Encodes a PowerShell script string into UTF-16LE Base64 for `-EncodedCommand`.
  static String encodePowerShellEncodedCommand(String script) {
    final units = script.codeUnits;
    final bytes = Uint8List(units.length * 2);
    for (int i = 0; i < units.length; i++) {
      final cu = units[i];
      bytes[i * 2] = cu & 0xFF;
      bytes[i * 2 + 1] = (cu >> 8) & 0xFF;
    }
    return base64Encode(bytes);
  }

  /// Generates a pure-ASCII Windows PowerShell update script suitable for `-EncodedCommand`.
  /// All dynamic paths (`configPath`, `logFilePath`, `aliveFlagPath`) are injected as UTF-8
  /// Base64 strings and decoded on line 1 inside an outer `try / catch / finally` so every
  /// error—even before config parsing—is guaranteed to be logged to the default export folder.
  static String buildWindowsEncodedUpdateScript({
    required String configPath,
    required String logFilePath,
    required String aliveFlagPath,
  }) {
    final cfgB64 = base64Encode(utf8.encode(configPath));
    final logB64 = base64Encode(utf8.encode(logFilePath));
    final flagB64 = base64Encode(utf8.encode(aliveFlagPath));
    return '''
\$ErrorActionPreference = 'Stop'
\$utf8NoBom = New-Object System.Text.UTF8Encoding(\$false)
\$ConfigPath = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('$cfgB64'))
\$logFilePath = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('$logB64'))
\$aliveFlagPath = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('$flagB64'))

function Write-UpdateLog([string]\$msg) {
    if ([string]::IsNullOrEmpty(\$logFilePath)) { return }
    try {
        \$parent = Split-Path -Path \$logFilePath -Parent
        if (\$parent -and -not (Test-Path -LiteralPath \$parent)) {
            New-Item -ItemType Directory -Path \$parent -Force | Out-Null
        }
        \$ts = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss.fff')
        [System.IO.File]::AppendAllText(\$logFilePath, "[\$ts] [PS] \$msg`r`n", \$utf8NoBom)
    } catch {}
}

\$updateStatus = 'failed'
\$updateError = ''
\$targetVersion = ''
\$resultFilePath = ''
\$exePath = ''
\$installDir = ''
\$cacheDir = ''

try {
    Write-UpdateLog "Updater process alive (PID=\$PID)"
    try {
        [System.IO.File]::WriteAllText(\$aliveFlagPath, "\$PID", \$utf8NoBom)
    } catch {
        Write-UpdateLog "Warning: failed to write alive flag: \$(\$_.Exception.Message)"
    }

    \$rawCfg = [System.IO.File]::ReadAllText(\$ConfigPath, [System.Text.Encoding]::UTF8)
    \$cfg = \$rawCfg | ConvertFrom-Json

    \$targetPid = [int]\$cfg.targetPid
    \$zipPath = [string]\$cfg.zipPath
    \$extractDir = [string]\$cfg.extractDir
    \$installDir = [string]\$cfg.installDir
    \$exeName = [string]\$cfg.exeName
    \$exePath = Join-Path \$installDir \$exeName
    \$cacheDir = [string]\$cfg.cacheDir
    \$resultFilePath = [string]\$cfg.resultFilePath
    \$targetVersion = [string]\$cfg.targetVersion

    Write-UpdateLog "Config loaded for v\$targetVersion (targetPid=\$targetPid, installDir=\$installDir)"

    for (\$i = 0; \$i -lt 120; \$i++) {
        if (-not (Get-Process -Id \$targetPid -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Milliseconds 250
    }
    Start-Sleep -Milliseconds 500
    Write-UpdateLog "Target process exited, beginning extraction"

    if (Test-Path -LiteralPath \$extractDir) {
        Remove-Item -LiteralPath \$extractDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    New-Item -ItemType Directory -Path \$extractDir -Force | Out-Null

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::ExtractToDirectory(\$zipPath, \$extractDir)
    Write-UpdateLog "Extracted zip to \$extractDir"

    \$srcExe = Get-ChildItem -LiteralPath \$extractDir -Filter \$exeName -Recurse -File | Select-Object -First 1
    \$srcRoot = if (\$srcExe) { \$srcExe.Directory.FullName } else { \$extractDir }
    \$srcRootNorm = \$srcRoot.TrimEnd('\\', '/')
    Write-UpdateLog "Resolved source root: \$srcRootNorm"

    \$files = Get-ChildItem -LiteralPath \$srcRootNorm -Recurse -File -Force
    \$copiedCount = 0
    foreach (\$f in \$files) {
        \$rel = \$f.FullName.Substring(\$srcRootNorm.Length).TrimStart('\\', '/')
        \$dstPath = Join-Path \$installDir \$rel
        \$dstParent = Split-Path -Path \$dstPath -Parent
        if (\$dstParent -and -not (Test-Path -LiteralPath \$dstParent)) {
            New-Item -ItemType Directory -Path \$dstParent -Force | Out-Null
        }
        \$copied = \$false
        \$lastErr = \$null
        for (\$attempt = 0; \$attempt -lt 10; \$attempt++) {
            try {
                Copy-Item -LiteralPath \$f.FullName -Destination \$dstPath -Force
                \$copied = \$true
                break
            } catch {
                \$lastErr = \$_
                Start-Sleep -Milliseconds 300
            }
        }
        if (-not \$copied -and \$lastErr) {
            throw \$lastErr
        }
        \$copiedCount++
    }
    Write-UpdateLog "Copied \$copiedCount files to \$installDir"
    \$updateStatus = 'success'
} catch {
    \$updateStatus = 'failed'
    \$updateError = \$_.Exception.Message
    Write-UpdateLog "Update failed: \$updateError"
} finally {
    if (-not [string]::IsNullOrEmpty(\$resultFilePath)) {
        try {
            \$resultParent = Split-Path -Path \$resultFilePath -Parent
            if (\$resultParent -and -not (Test-Path -LiteralPath \$resultParent)) {
                New-Item -ItemType Directory -Path \$resultParent -Force | Out-Null
            }
            \$payload = @{
                status = \$updateStatus
                targetVersion = \$targetVersion
                error = \$updateError
            } | ConvertTo-Json -Compress
            [System.IO.File]::WriteAllText(\$resultFilePath, \$payload, \$utf8NoBom)
            Write-UpdateLog "Wrote result marker: status=\$updateStatus"
        } catch {
            Write-UpdateLog "Failed to write result marker: \$(\$_.Exception.Message)"
        }
    }

    if (-not [string]::IsNullOrEmpty(\$exePath) -and (Test-Path -LiteralPath \$exePath)) {
        try {
            Write-UpdateLog "Relaunching \$exePath"
            Start-Process -FilePath \$exePath -WorkingDirectory \$installDir
        } catch {
            Write-UpdateLog "Failed to relaunch exe: \$(\$_.Exception.Message)"
        }
    } else {
        Write-UpdateLog "Executable not found for relaunch: \$exePath"
    }

    if (-not [string]::IsNullOrEmpty(\$cacheDir)) {
        try {
            Start-Process -FilePath 'cmd.exe' -ArgumentList "/c ping 127.0.0.1 -n 4 >nul & rmdir /s /q `"\$cacheDir`"" -WindowStyle Hidden
        } catch {}
    }
}
''';
  }

  /// Backward-compatible wrapper retained for existing unit tests.
  static String buildWindowsConfigDrivenUpdateScript() =>
      buildWindowsEncodedUpdateScript(
        configPath: r'C:\Temp\update_config.json',
        logFilePath: r'C:\Temp\photon_meteor_update.log',
        aliveFlagPath: r'C:\Temp\updater_alive.flag',
      );

  /// Backward-compatible wrapper retained for unit tests referencing the script template.
  static String buildWindowsUpdateScript({
    required int targetPid,
    required String zipPath,
    required String extractDir,
    required String installDir,
    required String exeName,
    required String cacheDir,
    required String resultFilePath,
    required String targetVersion,
  }) =>
      buildWindowsConfigDrivenUpdateScript();

  /// Encodes [text] as UTF-16LE with BOM (`FF FE`) so `wscript.exe` reads any Unicode path cleanly.
  static List<int> encodeUtf16LeWithBom(String text) {
    final units = text.codeUnits;
    final out = Uint8List(2 + units.length * 2);
    out[0] = 0xFF;
    out[1] = 0xFE;
    for (int i = 0; i < units.length; i++) {
      final cu = units[i];
      out[2 + i * 2] = cu & 0xFF;
      out[2 + i * 2 + 1] = (cu >> 8) & 0xFF;
    }
    return out;
  }

  /// Builds a tiny UTF-8 (no BOM) batch launcher that redirects `< NUL` (preventing
  /// PowerShell 5.1 ConsoleHost stdin hangs in detached GUI processes) and captures
  /// PowerShell stdout/stderr into [stdioLogPath] (avoiding Windows file-share lock
  /// contention on [logFilePath] while PowerShell runs), then merges it into [logFilePath].
  static String buildWindowsBatchLauncher({
    required String powershellExe,
    required String psScriptPath,
    required String logFilePath,
    required String stdioLogPath,
  }) {
    String escBat(String s) => s.replaceAll('%', '%%').replaceAll('"', '');
    final ps = escBat(powershellExe);
    final script = escBat(psScriptPath);
    final log = escBat(logFilePath);
    final stdio = escBat(stdioLogPath);
    return '@echo off\r\n'
        'chcp 65001 >nul\r\n'
        'echo [%DATE% %TIME%] [BAT] Launcher started >> "$log" 2>&1\r\n'
        '"$ps" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$script" < NUL > "$stdio" 2>&1\r\n'
        'set PS_EXIT=%ERRORLEVEL%\r\n'
        'echo [%DATE% %TIME%] [BAT] PowerShell exited with code %PS_EXIT% >> "$log" 2>&1\r\n'
        'if exist "$stdio" type "$stdio" >> "$log" 2>&1\r\n';
  }

  /// Builds a 2-line VBScript wrapper that launches [batchPath] hidden via `WScript.Shell.Run`,
  /// completely bypassing Dart's `DETACHED_PROCESS` Win32 console quirks.
  static String buildWindowsVbsLauncher(String batchPath) {
    final escaped = batchPath.replaceAll('"', '""');
    return 'Set sh = CreateObject("WScript.Shell")\r\n'
        'sh.Run """$escaped""", 0, False\r\n';
  }

  void _appendUpdateLogSync(File logFile, String message) {
    try {
      if (!logFile.parent.existsSync()) {
        logFile.parent.createSync(recursive: true);
      }
      logFile.writeAsStringSync(
        '[${DateTime.now().toIso8601String()}] [APP] $message\r\n',
        mode: FileMode.append,
        flush: true,
      );
    } catch (_) {}
  }

  Future<bool> _waitForUpdaterHandshake(File aliveFlag, {Duration timeout = const Duration(seconds: 5)}) async {
    final deadline = DateTime.now().add(timeout);
    while (DateTime.now().isBefore(deadline)) {
      if (aliveFlag.existsSync()) return true;
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    return aliveFlag.existsSync();
  }

  Future<bool> _installWindowsZip(ReleaseVersionInfo release, File zipFile) async {
    final cacheDir = zipFile.parent;
    final installDir = File(Platform.resolvedExecutable).parent.path;
    final exeName = extractExecutableName(Platform.resolvedExecutable);
    final currentPid = pid;
    final extractDir = '${cacheDir.path}${Platform.pathSeparator}extracted';
    final configFile = File('${cacheDir.path}${Platform.pathSeparator}update_config.json');
    final psScript = File('${cacheDir.path}${Platform.pathSeparator}apply_update.ps1');
    final batLauncher = File('${cacheDir.path}${Platform.pathSeparator}run_updater.bat');
    final vbsLauncher = File('${cacheDir.path}${Platform.pathSeparator}launch_updater.vbs');
    final stdioLog = File('${cacheDir.path}${Platform.pathSeparator}ps_stdio.log');
    final aliveFlag = File('${cacheDir.path}${Platform.pathSeparator}updater_alive.flag');
    final resultFile = await resolvePendingUpdateResultFile();
    final logFile = await resolveUpdateLogFile();

    if (aliveFlag.existsSync()) {
      try {
        aliveFlag.deleteSync();
      } catch (_) {}
    }

    // Start a fresh log in the user's default export folder before launching the updater.
    try {
      if (!logFile.parent.existsSync()) {
        logFile.parent.createSync(recursive: true);
      }
      logFile.writeAsStringSync(
        '[${DateTime.now().toIso8601String()}] [APP] Preparing Windows update to v${release.version} (pid=$currentPid, installDir=$installDir, zip=${zipFile.path})\r\n',
        flush: true,
      );
    } catch (_) {}

    final configMap = buildWindowsUpdateConfig(
      targetPid: currentPid,
      zipPath: zipFile.path,
      extractDir: extractDir,
      installDir: installDir,
      exeName: exeName,
      cacheDir: cacheDir.path,
      resultFilePath: resultFile.path,
      logFilePath: logFile.path,
      targetVersion: release.version,
    );
    configFile.writeAsStringSync(jsonEncode(configMap), flush: true);

    final scriptContent = buildWindowsEncodedUpdateScript(
      configPath: configFile.path,
      logFilePath: logFile.path,
      aliveFlagPath: aliveFlag.path,
    );
    psScript.writeAsBytesSync(encodeUtf8WithBom(scriptContent), flush: true);

    final powershellExe = resolveWindowsPowerShellPath();
    final batContent = buildWindowsBatchLauncher(
      powershellExe: powershellExe,
      psScriptPath: psScript.path,
      logFilePath: logFile.path,
      stdioLogPath: stdioLog.path,
    );
    // Batch files MUST be UTF-8 without BOM so cmd.exe recognizes `@echo off` at byte 0.
    batLauncher.writeAsBytesSync(utf8.encode(batContent), flush: true);

    final vbsContent = buildWindowsVbsLauncher(batLauncher.path);
    vbsLauncher.writeAsBytesSync(encodeUtf16LeWithBom(vbsContent), flush: true);

    await writePreflightUpdateResult(
      targetVersion: release.version,
      resultFile: resultFile,
      logFile: logFile,
    );

    var started = false;
    // Attempt 1: Launch hidden via WScript.Shell.Run (bypasses Dart DETACHED_PROCESS console
    // handle quirks and avoids any 8191-char command-line length limits).
    try {
      final proc = await Process.start(
        'wscript.exe',
        <String>['//B', '//NoLogo', vbsLauncher.path],
        workingDirectory: cacheDir.path,
        mode: ProcessStartMode.detached,
      );
      _appendUpdateLogSync(logFile, 'Spawned wscript launcher (pid=${proc.pid}), waiting for handshake...');
      started = await _waitForUpdaterHandshake(aliveFlag);
    } catch (e) {
      _appendUpdateLogSync(logFile, 'wscript launcher failed: $e');
    }

    // Attempt 2: Direct cmd.exe /c run_updater.bat (short command line, < NUL & >> log 2>&1).
    if (!started) {
      _appendUpdateLogSync(logFile, 'wscript handshake timed out; retrying via cmd.exe /c run_updater.bat...');
      try {
        final proc2 = await Process.start(
          'cmd.exe',
          <String>['/c', batLauncher.path],
          workingDirectory: cacheDir.path,
          mode: ProcessStartMode.detached,
        );
        _appendUpdateLogSync(logFile, 'Spawned cmd.exe batch launcher (pid=${proc2.pid}), waiting for handshake...');
        started = await _waitForUpdaterHandshake(aliveFlag);
      } catch (e) {
        _appendUpdateLogSync(logFile, 'cmd.exe batch launcher failed: $e');
      }
    }

    if (!started) {
      _appendUpdateLogSync(logFile, 'Updater handshake failed on all launch methods; aborting exit.');
      await _deleteFileQuietly(resultFile);
      return false;
    }

    _appendUpdateLogSync(logFile, 'Handshake confirmed! Exiting app so updater can replace binaries.');
    Future<void>.delayed(const Duration(milliseconds: 150), () => exit(0));
    return true;
  }

  Future<void> _deleteFileQuietly(File? file) async {
    if (file == null) return;
    try {
      if (await file.exists()) {
        await file.delete();
      }
    } catch (_) {}
  }

  @visibleForTesting
  void resetForTest() {
    _status = UpdateCheckStatus.idle;
    _releases = const [];
    _currentVersion = '1.3.2';
    _downloadingVersion = null;
    _downloadProgress = 0.0;
    _lastError = null;
    _checking = false;
    _lastCheckAt = null;
    notifyListeners();
  }
}

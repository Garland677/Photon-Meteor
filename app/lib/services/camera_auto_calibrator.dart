import 'dart:convert';
import 'dart:io';

import '../models/edit_document.dart';
import 'camera_bridge.dart';
import 'camera_lens_calibration_store.dart';
import 'export_service.dart';
import 'photon_bridge.dart';
import 'storage_service.dart';

class CameraAutoCalibrationResult {
  const CameraAutoCalibrationResult({
    required this.recommendedSlots,
    required this.summaryRows,
    required this.report,
    required this.cancelled,
    this.debugBundlePaths = const <String>[],
    this.debugDiagJson = '',
  });

  final List<CustomLensSlot> recommendedSlots;
  final List<Map<String, dynamic>> summaryRows;
  final String report;
  final bool cancelled;
  final List<String> debugBundlePaths;
  final String debugDiagJson;
}

/// Shared 3-stage hardware auto-calibration engine used by both
/// [LensCalibrationPage] and [CameraPage]'s first-launch in-place calibration flow.
class CameraAutoCalibrator {

  /// Formats a compact hardware Camera2 API metadata summary badge line for calibration cards (Round 189 / Round 200).
  static String formatCamera2ApiBadges(Map<String, dynamic> row, {bool isZh = true}) {
    final parts = <String>[];
    if (row['isHiddenId'] == true) {
      parts.add(isZh ? '隐藏ID' : 'HiddenID');
    } else if (row['isZoomFallback'] == true) {
      parts.add(isZh ? '逻辑变焦回退' : 'ZoomFallback');
    }
    if ((row['fallbackFrom']?.toString() ?? '').isNotEmpty) {
      parts.add(isZh ? '已自动回退' : 'Fallback');
    }
    final lscAvail = row['lscAvailable'] == true;
    final lscId = row['lscIsIdentity'] != false;
    final lscMax = (row['lscMaxGain'] as num?)?.toDouble() ?? 1.0;
    if (lscAvail && !lscId) {
      parts.add('LSC ${lscMax.toStringAsFixed(2)}x');
    } else if (lscAvail) {
      parts.add(isZh ? 'LSC=空(1.0x)' : 'LSC=1.0x');
    } else if (row['supportsRaw'] == true) {
      parts.add(isZh ? 'LSC=无' : 'LSC=none');
    }
    if (row['noiseProfileAvailable'] == true) {
      parts.add('NoiseProfile');
    }
    if (row['dynWhiteLevel'] != null) {
      parts.add('DynWL ${row['dynWhiteLevel']}');
    }
    final hpCnt = (row['hotPixelMapCount'] as num?)?.toInt() ?? 0;
    if (hpCnt > 0) {
      parts.add('BadPx $hpCnt');
    }
    if (row['oisModeActive'] == true) {
      final sc = (row['oisSampleCount'] as num?)?.toInt() ?? 0;
      parts.add(sc > 0 ? 'OIS($sc)' : 'OIS');
    }
    final rsMs = (row['rollingShutterMs'] as num?)?.toDouble() ?? -1.0;
    if (rsMs > 0) {
      parts.add('RS ${rsMs.toStringAsFixed(1)}ms');
    }
    return parts.join(' · ');
  }

  CameraAutoCalibrator._();

  /// Canonical focal-length display order for camera UI lens buttons.
  static const List<String> bucketOrder = [
    'uw',
    'main',
    'tele_2x',
    'tele_3x',
    'tele_5x',
    'tele_10x',
    'front',
  ];

  /// Round 201: Safe Stage 1 probe order — probe main sensor first before auxiliary
  /// physical sub-cameras so an unstable @phys_*_raw candidate cannot domino-crash the HAL
  /// before main camera 0 is validated.
  static const List<String> probeOrder = [
    'main',
    'uw',
    'tele_2x',
    'tele_3x',
    'tele_5x',
    'tele_10x',
    'front',
  ];

  static String bucketKeyForCandidate(RawCameraCandidate c) {
    if (c.isFront) return 'front';
    final z = c.zoomRatio;
    if (z < 0.85) return 'uw';
    if (z <= 1.45) return 'main';
    if (z < 2.4) return 'tele_2x';
    if (z < 4.0) return 'tele_3x';
    if (z < 7.5) return 'tele_5x';
    return 'tele_10x';
  }

  static String defaultLabelForBucket(String bucket, RawCameraCandidate c, {required bool isZh}) {
    switch (bucket) {
      case 'uw':
        return '0.6x';
      case 'main':
        return '1x';
      case 'tele_2x':
        return '2x';
      case 'tele_3x':
        return '3x';
      case 'tele_5x':
        return '5x';
      case 'tele_10x':
        return '10x';
      case 'front':
        return isZh ? '前置' : 'Front';
      default:
        return c.label;
    }
  }

  static Future<CameraAutoCalibrationResult> run({
    required bool isZh,
    bool Function()? isCancelled,
    void Function(double progress, String status)? onProgress,
    List<RawCameraCandidate>? initialCandidates,
    List<CustomLensSlot>? existingSlots,
    bool autoApply = true,
    bool keepDebugBundle = false,
    bool? platformIsAndroidOverride,
    Duration settleDelay = const Duration(milliseconds: 520),
    File? calibrationOverrideFile,
  }) async {
    bool cancelled() => isCancelled?.call() ?? false;
    void emit(double p, String msg) => onProgress?.call(p.clamp(0.0, 1.0), msg);

    final reportBuf = StringBuffer();
    reportBuf.writeln('=== Photon Meteor Full Auto-Optimization & Diagnostics ===');
    reportBuf.writeln('GeneratedAt: ${DateTime.now().toIso8601String()}');
    reportBuf.writeln();

    final recommendedSlots = <CustomLensSlot>[];
    final summaryRows = <Map<String, dynamic>>[];
    final debugBundlePaths = <String>[];
    final debugDiagMap = <String, dynamic>{
      'generatedAt': DateTime.now().toIso8601String(),
    };

    if (!(platformIsAndroidOverride ?? Platform.isAndroid)) {
      reportBuf.writeln('Non-Android platform: hardware probe skipped.');
      return CameraAutoCalibrationResult(
        recommendedSlots: recommendedSlots,
        summaryRows: summaryRows,
        report: reportBuf.toString().trimRight(),
        cancelled: false,
      );
    }

    // Stage 0: Environment & permissions audit + platform policy extraction
    emit(0.04, isZh ? '阶段 1/3：正在体检本机环境...' : 'Stage 1/3: Auditing environment...');
    final env = await CameraBridge.instance.getCameraEnvironmentReport();
    if (env != null && (env['report']?.toString().isNotEmpty ?? false)) {
      reportBuf.writeln(env['report'].toString().trimRight());
    } else {
      reportBuf.writeln('--- Environment Audit ---\n  unavailable (${env?['error'] ?? 'null'})');
    }
    reportBuf.writeln();

    final rawPolicy = env?['platformPolicy'];
    final platformPolicy = rawPolicy is Map
        ? rawPolicy.map((k, v) => MapEntry(k.toString(), v))
        : const <String, dynamic>{};
    final closeCooldownMs = ((platformPolicy['closeCooldownMs'] as num?)?.toInt() ?? 0).clamp(0, 1000);
    final effectiveCooldownMs = (settleDelay == Duration.zero) ? 0 : closeCooldownMs;
    if (env != null) {
      debugDiagMap['socFamily'] = env['socFamily']?.toString() ?? 'UNKNOWN';
      debugDiagMap['romLabel'] = env['romLabel']?.toString() ?? 'unknown';
      if (platformPolicy.isNotEmpty) {
        debugDiagMap['platformPolicy'] = platformPolicy;
      }
    }

    // Stage 1: Discover and probe all candidates across focal buckets + front camera
    final candidates = (initialCandidates != null && initialCandidates.isNotEmpty)
        ? List<RawCameraCandidate>.from(initialCandidates)
        : await CameraBridge.instance.listAllCameraCandidates();

    final buckets = <String, List<RawCameraCandidate>>{};
    for (final c in candidates) {
      buckets.putIfAbsent(bucketKeyForCandidate(c), () => <RawCameraCandidate>[]).add(c);
    }
    final orderedKeys = buckets.keys.toList()
      ..sort((a, b) {
        final ia = probeOrder.indexOf(a);
        final ib = probeOrder.indexOf(b);
        return (ia == -1 ? 99 : ia).compareTo(ib == -1 ? 99 : ib);
      });

    reportBuf.writeln(
      '--- Stage 1: Candidate Lens Probing (${candidates.length} candidates, ${orderedKeys.length} groups) ---',
    );
    final totalProbeCount = candidates.length.clamp(1, 999);
    var probedSoFar = 0;
    final rankedByBucket = <String, List<CustomLensSlot>>{};
    final candidateMetaById = <String, RawCameraCandidate>{
      for (final c in candidates) c.candidateId: c,
    };

    int candidateTierRank(RawCameraCandidate c) {
      if (c.supportsRaw && !c.isPhysicalSub && !c.isHiddenId && !c.isZoomFallback) return 0;
      if (c.supportsRaw && !c.isPhysicalSub && c.isHiddenId) return 1;
      if (c.supportsRaw && c.isPhysicalSub) return 2;
      if (!c.supportsRaw && !c.isPhysicalSub && !c.isZoomFallback) return c.isHiddenId ? 4 : 3;
      if (!c.supportsRaw && c.isPhysicalSub) return 5;
      return 6;
    }

    for (final bucket in orderedKeys) {
      if (cancelled()) break;
      final group = buckets[bucket]!;
      group.sort((a, b) {
        final tierCmp = candidateTierRank(a).compareTo(candidateTierRank(b));
        if (tierCmp != 0) return tierCmp;
        return b.maxPixels.compareTo(a.maxPixels);
      });

      final scored = <MapEntry<int, CustomLensSlot>>[];
      for (final cand in group) {
        if (cancelled()) break;
        probedSoFar++;
        var label = defaultLabelForBucket(bucket, cand, isZh: isZh);
        var preservedOrientationFix = 'auto';
        if (existingSlots != null && existingSlots.isNotEmpty) {
          for (final oldSlot in existingSlots) {
            if (oldSlot.candidateId == cand.candidateId ||
                bucketKeyForCandidate(RawCameraCandidate(
                  candidateId: oldSlot.candidateId,
                  openCameraId: oldSlot.openCameraId,
                  physicalCameraId: oldSlot.physicalCameraId,
                  zoomRatioOverride: oldSlot.zoomRatioOverride,
                  focal35mm: oldSlot.focal35mm,
                  zoomRatio: oldSlot.zoomRatio,
                  maxPixels: oldSlot.maxPixels,
                  supportsRaw: oldSlot.supportsRaw,
                  isLogical: false,
                  isPhysicalSub: oldSlot.physicalCameraId != null,
                  facing: oldSlot.facing,
                  label: oldSlot.label,
                )) == bucket) {
              label = oldSlot.label;
              preservedOrientationFix = oldSlot.orientationFix;
              break;
            }
          }
        }
        emit(
          0.08 + 0.42 * (probedSoFar / totalProbeCount),
          isZh
              ? '阶段 1/3：筛选 $label 候选 (${cand.candidateId}, $probedSoFar/$totalProbeCount)...'
              : 'Stage 1/3: Probing $label (${cand.candidateId}, $probedSoFar/$totalProbeCount)...',
        );
        final testSlot = CustomLensSlot.fromCandidate(
          cand,
          id: 'auto_${bucket}_${cand.candidateId}',
          label: label,
        ).copyWith(orientationFix: preservedOrientationFix);
        final openSw = Stopwatch()..start();
        final openedSession = await CameraBridge.instance.testOpenCandidate(testSlot);
        openSw.stop();
        if (openedSession == null) {
          final openErr = CameraBridge.instance.lastTestOpenError ?? 'unknown';
          reportBuf.writeln(
            '  [$bucket] FAIL open: ${cand.candidateId} (open=${cand.openCameraId}, phys=${cand.physicalCameraId ?? "none"}, f35=${cand.focal35mm.toStringAsFixed(1)}, z=${cand.zoomRatio.toStringAsFixed(2)}, hidden=${cand.isHiddenId}, zoomFb=${cand.isZoomFallback}, raw=${cand.supportsRaw}, elapsedMs=${openSw.elapsedMilliseconds}, err=$openErr)',
          );
          if (effectiveCooldownMs > 0) {
            reportBuf.writeln(
              '  [$bucket] Cooldown ${effectiveCooldownMs}ms after open failure to let HAL recover...',
            );
            await Future<void>.delayed(Duration(milliseconds: effectiveCooldownMs));
          }
          continue;
        }
        final health = await CameraBridge.instance.probeActivePreviewHealth();
        final opened = health?['opened'] == true;
        final black = health?['blackScreen'] == true;
        final fps = ((health?['measuredFps'] ?? health?['fps']) as num?)?.toDouble() ?? 0.0;
        final avgY = (health?['previewAvgLinY'] as num?)?.toDouble() ?? 0.0;
        final zslActive = health?['zslActive'] == true;
        final subFallback = health?['subPreviewFallback'] == true;
        final subCorrupt = health?['subPreviewCorrupt'] == true;
        final subBlackFrac = (health?['subPreviewBlackBorderFrac'] as num?)?.toDouble() ?? 0.0;

        // Round 200 (v1.3.6): Tiered candidate scoring with quality-defect penalties
        var score = 0;
        if (opened && !black) score += 1000;
        switch (candidateTierRank(cand)) {
          case 0: // Exposed standalone RAW
            score += 700;
          case 1: // Hidden OEM standalone RAW
            score += 650;
          case 2: // Physical sub-camera RAW
            score += 520;
          case 3: // Exposed standalone optical JPG
            score += 280;
          case 4: // Hidden OEM standalone optical JPG
            score += 260;
          case 5: // Physical sub-camera JPG
            score += 160;
          default: // Logical zoom fallback (@zoom_*)
            score += 40;
        }
        if (zslActive) score += 80;
        if (!subFallback) score += 30;
        if (subCorrupt) {
          score -= (subBlackFrac >= 0.35) ? 450 : 300;
        }
        final severeLowFps = fps > 0.0 && fps < 4.0;
        if (severeLowFps) score -= 450;
        score += (fps.clamp(0, 60)).round();
        score += ((cand.maxPixels / 1000000.0).clamp(0, 50)).round();

        final severePreviewDefect = (subCorrupt && subBlackFrac >= 0.35) || severeLowFps;
        reportBuf.writeln(
          '  [$bucket] ${opened && !black && !severePreviewDefect ? "PASS" : "WARN"}: ${cand.candidateId} | facing=${cand.facing} raw=${cand.supportsRaw} hidden=${cand.isHiddenId} zoomFb=${cand.isZoomFallback} '
          'fps=${fps.toStringAsFixed(1)} avgLinY=${avgY.toStringAsFixed(4)} black=$black zsl=$zslActive subFallback=$subFallback subCorrupt=$subCorrupt(border=${(subBlackFrac * 100).toStringAsFixed(0)}%) score=$score',
        );
        if (opened && !black) {
          scored.add(MapEntry(score, testSlot));
        }
      }
      if (scored.isNotEmpty) {
        scored.sort((a, b) => b.key.compareTo(a.key));
        rankedByBucket[bucket] = scored.map((e) => e.value).toList();
      }
    }
    reportBuf.writeln();

    // Stage 2: Deep real-capture calibration & multi-condition probe with quality-gated fallback
    reportBuf.writeln('--- Stage 2: Deep Real-Capture Calibration & Multi-Condition Probe ---');
    final bucketEntries = rankedByBucket.entries.toList();
    final totalSelected = bucketEntries.length.clamp(1, 99);
    var calibratedCount = 0;

    for (final entry in bucketEntries) {
      if (cancelled()) break;
      final bucketKey = entry.key;
      final candidatesForBucket = entry.value;
      calibratedCount++;
      CustomLensSlot? acceptedSlot;
      Map<String, dynamic>? acceptedRow;
      CustomLensSlot? bestDegradedSlot;
      Map<String, dynamic>? bestDegradedRow;
      int bestDegradedScore = -1;
      String? firstRejectedId;

      for (var cIdx = 0; cIdx < candidatesForBucket.length; cIdx++) {
        if (cancelled()) break;
        final slot = candidatesForBucket[cIdx].clearCalibration();
        final candMeta = candidateMetaById[slot.candidateId];
        final isHiddenId = candMeta?.isHiddenId ?? false;
        final isZoomFallback = candMeta?.isZoomFallback ?? false;
        final tryTag = cIdx == 0 ? '' : ' (备选#${cIdx + 1})';
        emit(
          0.52 + 0.42 * (calibratedCount / totalSelected),
          isZh
              ? '阶段 2/3：正在实拍校准 ${slot.label}$tryTag ($calibratedCount/$totalSelected)...'
              : 'Stage 2/3: Calibrating ${slot.label}$tryTag ($calibratedCount/$totalSelected)...',
        );

        final openedSession = await CameraBridge.instance.testOpenCandidate(slot);
        if (openedSession == null) {
          final openErr = CameraBridge.instance.lastTestOpenError ?? 'unknown';
          firstRejectedId ??= slot.candidateId;
          reportBuf.writeln(
            '=== ${slot.label} [${slot.candidateId}]$tryTag: FAILED to re-open in Stage 2 (err=$openErr) ===',
          );
          if (effectiveCooldownMs > 0) {
            await Future<void>.delayed(Duration(milliseconds: effectiveCooldownMs));
          }
          continue;
        }
        if (settleDelay > Duration.zero) {
          final extraUwDelay = (isZoomFallback && slot.zoomRatio < 0.95)
              ? const Duration(milliseconds: 250)
              : Duration.zero;
          await Future<void>.delayed(settleDelay + extraUwDelay);
        }
        final probe = await CameraBridge.instance.probeAndCalibrateActiveLens(
          slotLabel: '${slot.label} (${slot.candidateId})',
          testManualShutter: true,
        );
        final ok = probe?['ok'] == true;
        final blackScreen = probe?['blackScreen'] == true;
        final rawCorrupt = probe?['rawCorrupt'] == true;
        final score = (probe?['score'] as num?)?.toInt() ?? 0;
        final wbR = ((probe?['wbGainR'] as num?)?.toDouble() ?? 1.0).clamp(0.88, 1.15);
        final wbB = ((probe?['wbGainB'] as num?)?.toDouble() ?? 1.0).clamp(0.88, 1.15);
        final evBias = ((probe?['exposureBiasEv'] as num?)?.toDouble() ?? 0.0).clamp(-0.6, 0.6);
        final hiBias = ((probe?['highlightsBias'] as num?)?.toDouble() ?? 0.0).clamp(-0.35, 0.35);
        final shBias = ((probe?['shadowsBias'] as num?)?.toDouble() ?? 0.0).clamp(-0.35, 0.35);
        final oisSupported = probe?['oisSupported'] as bool? ?? true;
        final halMaxExpMs = ((probe?['halMaxExpMs'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 2000.0);
        final zslHit = probe?['zslHit'] == true;
        final halLagMs = ((probe?['halShutterLagMs'] ?? probe?['halLagMs']) as num?)?.toDouble() ?? -1.0;
        final flashSource = probe?['flashSource']?.toString() ?? 'unknown';
        final orientSensor = probe?['orientSensor']?.toString() ?? 'unknown';
        final warnings = (probe?['warnings'] as List<dynamic>? ?? const [])
            .map((e) => e.toString())
            .toList();
        final lscAvailable = probe?['lscAvailable'] == true;
        final lscIsIdentity = probe?['lscIsIdentity'] != false;
        final lscMaxGain = (probe?['lscMaxGain'] as num?)?.toDouble() ?? 1.0;
        final noiseProfileAvailable = probe?['noiseProfileAvailable'] == true;
        final dynWhiteLevel = (probe?['dynWhiteLevel'] as num?)?.toInt();
        final staticWhiteLevel = (probe?['staticWhiteLevel'] as num?)?.toInt();
        final hotPixelMapCount = (probe?['hotPixelMapCount'] as num?)?.toInt() ?? 0;
        final oisModeActive = probe?['oisModeActive'] == true;
        final oisSampleCount = (probe?['oisSampleCount'] as num?)?.toInt() ?? 0;
        final rollingShutterMs = (probe?['rollingShutterMs'] as num?)?.toDouble() ?? -1.0;
        final lensReport = probe?['report']?.toString() ?? 'No report';
        reportBuf.writeln(lensReport);
        reportBuf.writeln();

        if (!ok || blackScreen || (slot.supportsRaw && rawCorrupt)) {
          firstRejectedId ??= slot.candidateId;
          reportBuf.writeln(
            '  -> [$bucketKey] Candidate ${slot.candidateId} rejected (ok=$ok, black=$blackScreen, rawCorrupt=$rawCorrupt), trying next fallback...',
          );
          continue;
        }

        final calibrated = slot.copyWith(
          wbGainR: wbR,
          wbGainB: wbB,
          exposureBiasEv: evBias,
          highlightsBias: hiBias,
          shadowsBias: shBias,
          oisSupported: oisSupported,
          halMaxExpMs: halMaxExpMs,
        );
        final row = <String, dynamic>{
          'label': calibrated.label,
          'candidateId': calibrated.candidateId,
          'supportsRaw': calibrated.supportsRaw,
          'isHiddenId': isHiddenId,
          'isZoomFallback': isZoomFallback,
          if (firstRejectedId != null && firstRejectedId != calibrated.candidateId)
            'fallbackFrom': firstRejectedId,
          'ok': ok,
          'score': score,
          'wbR': wbR,
          'wbB': wbB,
          'evBias': evBias,
          'zslHit': zslHit,
          'halLagMs': halLagMs,
          'flashSource': flashSource,
          'orientSensor': orientSensor,
          'lscAvailable': lscAvailable,
          'lscIsIdentity': lscIsIdentity,
          'lscMaxGain': lscMaxGain,
          'noiseProfileAvailable': noiseProfileAvailable,
          'dynWhiteLevel': dynWhiteLevel,
          'staticWhiteLevel': staticWhiteLevel,
          'hotPixelMapCount': hotPixelMapCount,
          'oisModeActive': oisModeActive,
          'oisSampleCount': oisSampleCount,
          'rollingShutterMs': rollingShutterMs,
          'warnings': warnings,
          'slot': calibrated,
        };

        final hasNextCandidate = cIdx + 1 < candidatesForBucket.length;
        if (score < 45 && hasNextCandidate) {
          firstRejectedId ??= slot.candidateId;
          if (score > bestDegradedScore) {
            bestDegradedScore = score;
            bestDegradedSlot = calibrated;
            bestDegradedRow = row;
          }
          reportBuf.writeln(
            '  -> [$bucketKey] Candidate ${slot.candidateId} quality defect (score=$score < 45), probing next fallback...',
          );
          continue;
        }

        if (score < 45 && bestDegradedSlot != null && bestDegradedScore >= score) {
          acceptedSlot = bestDegradedSlot;
          acceptedRow = bestDegradedRow;
        } else {
          acceptedSlot = calibrated;
          acceptedRow = row;
        }
        break;
      }

      if (acceptedSlot == null && bestDegradedSlot != null) {
        acceptedSlot = bestDegradedSlot;
        acceptedRow = bestDegradedRow;
      }

      if (acceptedSlot != null && acceptedRow != null) {
        if ((acceptedRow['fallbackFrom']?.toString() ?? '').isNotEmpty) {
          reportBuf.writeln(
            '  -> [$bucketKey] Fallback selected: ${acceptedRow['fallbackFrom']} -> ${acceptedSlot.candidateId} (score=${acceptedRow['score']})',
          );
        }
        recommendedSlots.add(acceptedSlot);
        summaryRows.add(acceptedRow);
      } else if (candidatesForBucket.isNotEmpty) {
        final fb = candidatesForBucket.first.clearCalibration();
        final fbMeta = candidateMetaById[fb.candidateId];
        if (bucketKey == 'main') {
          recommendedSlots.add(fb);
          summaryRows.add({
            'label': fb.label,
            'candidateId': fb.candidateId,
            'supportsRaw': fb.supportsRaw,
            'isHiddenId': fbMeta?.isHiddenId ?? false,
            'isZoomFallback': fbMeta?.isZoomFallback ?? false,
            'ok': false,
            'score': 0,
            'wbR': 1.0,
            'wbB': 1.0,
            'evBias': 0.0,
            'zslHit': false,
            'halLagMs': -1.0,
            'warnings': const ['ALL_CANDIDATES_CAPTURE_FAILED'],
            'slot': fb,
          });
        } else {
          reportBuf.writeln(
            '  -> [$bucketKey] All ${candidatesForBucket.length} candidates failed in Stage 2; omitted from recommendedSlots.',
          );
          summaryRows.add({
            'label': fb.label,
            'candidateId': fb.candidateId,
            'supportsRaw': fb.supportsRaw,
            'isHiddenId': fbMeta?.isHiddenId ?? false,
            'isZoomFallback': fbMeta?.isZoomFallback ?? false,
            'ok': false,
            'omitted': true,
            'score': 0,
            'wbR': 1.0,
            'wbB': 1.0,
            'evBias': 0.0,
            'zslHit': false,
            'halLagMs': -1.0,
            'warnings': const ['ALL_CANDIDATES_FAILED_OMITTED'],
            'slot': fb,
          });
        }
      }
    }

    // Restore canonical focal-length display order (0.6x -> 1x -> 2x -> 3x -> 5x -> 10x -> Front)
    // after Stage 1/2 main-first safe probing.
    int displayOrderForSlot(CustomLensSlot s) {
      final key = bucketKeyForCandidate(RawCameraCandidate(
        candidateId: s.candidateId,
        openCameraId: s.openCameraId,
        physicalCameraId: s.physicalCameraId,
        zoomRatioOverride: s.zoomRatioOverride,
        focal35mm: s.focal35mm,
        zoomRatio: s.zoomRatio,
        maxPixels: s.maxPixels,
        supportsRaw: s.supportsRaw,
        isLogical: false,
        isPhysicalSub: s.physicalCameraId != null,
        facing: s.facing,
        label: s.label,
      ));
      final idx = bucketOrder.indexOf(key);
      return idx == -1 ? 99 : idx;
    }

    recommendedSlots.sort((a, b) => displayOrderForSlot(a).compareTo(displayOrderForSlot(b)));
    summaryRows.sort((a, b) {
      final sa = a['slot'] as CustomLensSlot?;
      final sb = b['slot'] as CustomLensSlot?;
      if (sa == null || sb == null) return 0;
      return displayOrderForSlot(sa).compareTo(displayOrderForSlot(sb));
    });

    // Stage 2.5: Multi-Frame HDR Burst & Merge Self-Test (Debug Diagnostics)
    if (!cancelled()) {
      final rawSlot = recommendedSlots
              .where((s) => s.supportsRaw && !s.isFront && (s.zoomRatio >= 0.85 && s.zoomRatio <= 1.45))
              .firstOrNull ??
          recommendedSlots.where((s) => s.supportsRaw && !s.isFront).firstOrNull ??
          recommendedSlots.where((s) => s.supportsRaw).firstOrNull;
      if (rawSlot != null) {
        emit(
          0.93,
          isZh
              ? '阶段 2.5/3：正在检测多帧 HDR 合成 (${rawSlot.label})...'
              : 'Stage 2.5/3: Probing Multi-Frame HDR (${rawSlot.label})...',
        );
        reportBuf.writeln('--- Stage 2.5: Multi-Frame HDR Burst & Merge Diagnostics (${rawSlot.label} / ${rawSlot.candidateId}) ---');
        final openedForHdr = await CameraBridge.instance.testOpenCandidate(rawSlot);
        if (openedForHdr == null) {
          reportBuf.writeln('  HDR probe skipped: failed to reopen RAW lens ${rawSlot.candidateId}.');
        } else {
          if (settleDelay > Duration.zero) {
            await Future<void>.delayed(settleDelay);
          }
          // Round 110: Probe full 6-EV bracket (covers both mid -3 EV & deep -6 EV night/high-contrast highlights)
          final hdrProbe = await CameraBridge.instance.probeHdrBurstCapture(hdrExtendStops: 6);
          if (hdrProbe == null) {
            reportBuf.writeln('  HDR probe unavailable on this host/channel.');
          } else {
            final paths = (hdrProbe['framePaths'] as List<dynamic>? ?? const [])
                .map((e) => e.toString())
                .where((e) => e.isNotEmpty)
                .toList();
            final expProds = (hdrProbe['exposureProducts'] as List<dynamic>? ?? const [])
                .whereType<num>()
                .map((e) => e.toDouble())
                .toList();
            final details = (hdrProbe['frameDetails'] as List<dynamic>? ?? const [])
                .whereType<Map<dynamic, dynamic>>()
                .toList();
            debugDiagMap['lens'] = {
              'label': rawSlot.label,
              'candidateId': rawSlot.candidateId,
              'openCameraId': rawSlot.openCameraId,
              'physicalCameraId': rawSlot.physicalCameraId,
            };
            debugDiagMap['exposureProducts'] = expProds;
            debugDiagMap['capture'] = {
              'ok': hdrProbe['ok'],
              'zslBaseCount': hdrProbe['zslBaseCount'],
              'burstMatched': hdrProbe['burstMatched'],
              'burstExpected': hdrProbe['burstExpected'],
              'timedOut': hdrProbe['timedOut'],
              'antibandingMode': hdrProbe['antibandingMode'],
              'burstWriteMs': hdrProbe['burstWriteMs'],
              'frameDetails': details
                  .map((m) => m.map((k, v) => MapEntry(k.toString(), v)))
                  .toList(),
            };
            reportBuf.writeln(
              '  Capture(6EV): ok=${hdrProbe['ok']} raw=${hdrProbe['activeSupportsRaw']} '
              'zslBase=${hdrProbe['zslBaseCount']} burstMatched=${hdrProbe['burstMatched']}/${hdrProbe['burstExpected']} '
              'timedOut=${hdrProbe['timedOut']} antibanding=${hdrProbe['antibandingMode']} '
              'write=${hdrProbe['burstWriteMs'] ?? "-"}ms sidecar=${hdrProbe['sidecarFormat'] ?? "dng"} '
              'err=${hdrProbe['error'] ?? "none"}',
            );
            if (hdrProbe['baseExpNs'] != null) {
              final baseMs = ((hdrProbe['baseExpNs'] as num?)?.toDouble() ?? 0.0) / 1e6;
              final underMs = ((hdrProbe['underReqExpNs'] as num?)?.toDouble() ?? 0.0) / 1e6;
              final overMs = ((hdrProbe['overReqExpNs'] as num?)?.toDouble() ?? 0.0) / 1e6;
              final hwMaxMs = ((hdrProbe['hwMaxExpNs'] as num?)?.toDouble() ?? 0.0) / 1e6;
              reportBuf.writeln(
                '  BracketTargets: base=${baseMs.toStringAsFixed(2)}ms/ISO${hdrProbe['baseIso']}(boost=${hdrProbe['baseBoost']}) '
                'under=${underMs.toStringAsFixed(2)}ms/ISO${hdrProbe['underReqIso']} '
                'over=${overMs.toStringAsFixed(2)}ms/ISO${hdrProbe['overReqIso']} | '
                'hwMax=${hwMaxMs.toStringAsFixed(1)}ms/ISO${hdrProbe['hwMaxIso']}/boost${hdrProbe['hwMaxBoost']} | '
                'overHitHwCeiling=${hdrProbe['overHitHwCeiling']} overHalClamped=${hdrProbe['overHalClamped']}',
              );
            }
            double measuredEffWhite = 1.0;
            for (final d in details) {
              final expMs = ((d['expNs'] as num?)?.toDouble() ?? 0.0) / 1e6;
              final evVal = (d['evFromBase'] as num?)?.toDouble();
              final evStr = evVal == null ? '' : ' ev=${evVal >= 0 ? "+" : ""}${evVal.toStringAsFixed(2)}';
              final p999 = (d['rawP999'] as num?)?.toInt();
              final wl = (d['whiteLevel'] as num?)?.toInt() ?? 0;
              final ewr = (d['effectiveWhiteRatio'] as num?)?.toDouble();
              if (ewr != null && ewr >= 0.85 && ewr < 0.995 && (d['rawMax'] as num? ?? 0) >= wl * 0.85) {
                measuredEffWhite = ewr.clamp(0.85, 1.0);
              }
              final p999Str = p999 == null ? '' : ' p999=$p999/${wl > 0 ? wl : "?"}(ewr=${ewr?.toStringAsFixed(3) ?? "-"})';
              reportBuf.writeln(
                '    frame[${d['index']}] src=${d['source']} exp=${expMs.toStringAsFixed(2)}ms '
                'iso=${d['iso']} boost=${d['postRawBoost']}$evStr '
                'expProd=${((d['expProd'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(3)} '
                'bytes=${d['fileBytes']} rawMean=${((d['rawMean'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(1)} rawMax=${d['rawMax']}$p999Str',
              );
            }
            String? outMerged;
            if (paths.length >= 2) {
              outMerged = '${paths.first}.merged_probe.dng';
              try {
                final mergeRes = await PhotonWorker.instance.mergeHdrDngBurst(
                  framePaths: paths,
                  outDngPath: outMerged,
                  maxExtendStops: 6.0,
                  exposureProducts: expProds.length == paths.length ? expProds : null,
                );
                debugDiagMap['rustMerge'] = mergeRes;
                final refNoise = ((mergeRes['ref_noise_std'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 0.1);
                if (refNoise > 0.0 || measuredEffWhite < 0.995) {
                  for (var ri = 0; ri < recommendedSlots.length; ri++) {
                    if (recommendedSlots[ri].candidateId == rawSlot.candidateId) {
                      recommendedSlots[ri] = recommendedSlots[ri].copyWith(
                        effectiveWhiteRatio: measuredEffWhite,
                        readNoiseFloor: refNoise,
                      );
                    }
                  }
                }
                reportBuf.writeln(
                  '  Rust Merge: ok=${mergeRes['ok']} merged=${mergeRes['merged_frames']}/${mergeRes['input_frames']} '
                  'dropped=${mergeRes['dropped_frames']}(hlDrop=${mergeRes['highlight_dropped'] ?? 0}/shDrop=${mergeRes['shadow_dropped'] ?? 0}/basePartial=${mergeRes['base_partial_frames'] ?? 0}) '
                  'headroom=${((mergeRes['headroom_stops'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(2)}EV '
                  'ratios=${mergeRes['frame_aligned_ratios']} empGains=${mergeRes['empirical_gain_ratios']} '
                  'dngWL=${mergeRes['dng_white_level']} dngBE=${((mergeRes['dng_baseline_exposure'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(2)}EV '
                  'noiseStd=${((mergeRes['ref_noise_std'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(5)}->'
                  '${((mergeRes['merged_noise_std'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(5)} '
                  'hlHealth=(blackHoles=${mergeRes['highlight_black_hole_px'] ?? 0}, zipper=${((mergeRes['highlight_zipper_score'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(4)}, magentaCells=${mergeRes['highlight_magenta_cells'] ?? 0}, hotPx=${mergeRes['hot_pixel_suppressed_total'] ?? 0}, blDrift=${((mergeRes['alt_black_offset_max_dn'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(2)}DN) '
                  'timing=${mergeRes['elapsed_ms'] ?? "-"}ms(dec=${mergeRes['decode_ms'] ?? "-"}/aln=${mergeRes['align_ms'] ?? "-"}/fus=${mergeRes['fusion_ms'] ?? "-"}/enc=${mergeRes['encode_ms'] ?? "-"}) '
                  'err=${mergeRes['error'] ?? "none"}',
                );
                if (mergeRes['ok'] == true && File(outMerged).existsSync()) {
                  final probeJpg = '${paths.first}.probe_uhdr.jpg';
                  final probeThumb = '${paths.first}.probe_thumb.png';
                  try {
                    final probeDoc = EditDocument.defaults().copyWith(imagingInitialized: true);
                    final probeOpts = ExportService.defaultCameraSettings.toOptionsJson(
                      thumbnailPath: probeThumb,
                      thumbnailMaxEdge: 380,
                    );
                    final expRes = await PhotonWorker.instance.exportPhoto(
                      srcPath: outMerged,
                      docJson: probeDoc.toJsonString(),
                      exportOptionsJson: probeOpts,
                      outPath: probeJpg,
                    );
                    debugDiagMap['rustExport'] = expRes;
                    final thumbOk = File(probeThumb).existsSync() && File(probeThumb).lengthSync() > 0;
                    reportBuf.writeln(
                      '  Rust Export(UltraHDR): ok=${expRes['ok']} ${expRes['width']}x${expRes['height']} '
                      'bytes=${expRes['bytes']} thumb=$thumbOk '
                      'fastDec=${expRes['fast_dec'] ?? false} gpuFastPath=${expRes['gpu_fast_path'] ?? false} '
                      'timing=${expRes['total_ms'] ?? "-"}ms(dec=${expRes['decode_ms'] ?? "-"}/gpu=${expRes['gpu_spectral_ms'] ?? "-"}/sen=${expRes['sensor_finalize_ms'] ?? "-"}/enc=${expRes['encode_ms'] ?? "-"}) '
                      'err=${expRes['error'] ?? "none"}',
                    );
                  } catch (e) {
                    reportBuf.writeln('  Rust Export(UltraHDR): EXCEPTION $e');
                  } finally {
                    StorageService.deleteCameraCaptureCacheFile(probeJpg);
                    StorageService.deleteCameraCaptureCacheFile(probeThumb);
                  }
                }
              } catch (e) {
                reportBuf.writeln('  Rust Merge: EXCEPTION $e');
              }
            } else {
              reportBuf.writeln('  Rust Merge: skipped (<2 RAW frames captured).');
            }
            if (keepDebugBundle) {
              debugBundlePaths.addAll(paths);
              if (outMerged != null && File(outMerged).existsSync()) {
                debugBundlePaths.add(outMerged);
              }
            } else {
              if (outMerged != null) {
                StorageService.deleteCameraCaptureCacheFile(outMerged);
              }
              for (final p in paths) {
                StorageService.deleteCameraCaptureCacheFile(p);
              }
            }
          }
        }
        reportBuf.writeln();
      }

      // Round 150: Stage 2.5b — Non-RAW lens (prefer front selfie) JPEG-HDR -> Bayer .pmdng self-test & Debug ZIP
      final nonRawSlot = recommendedSlots.where((s) => !s.supportsRaw && s.isFront).firstOrNull ??
          recommendedSlots.where((s) => !s.supportsRaw).firstOrNull;
      if (nonRawSlot != null && !cancelled()) {
        emit(
          0.95,
          isZh
              ? '阶段 2.5/3：正在检测非 RAW 多帧 JPEG-HDR (${nonRawSlot.label})...'
              : 'Stage 2.5/3: Probing Non-RAW JPEG-HDR (${nonRawSlot.label})...',
        );
        reportBuf.writeln(
          '--- Stage 2.5b: Non-RAW Multi-Frame JPEG-HDR Diagnostics (${nonRawSlot.label} / ${nonRawSlot.candidateId}) ---',
        );
        final openedForJpegHdr = await CameraBridge.instance.testOpenCandidate(nonRawSlot);
        if (openedForJpegHdr == null) {
          reportBuf.writeln('  JPEG-HDR probe skipped: failed to reopen non-RAW lens ${nonRawSlot.candidateId}.');
        } else {
          if (settleDelay > Duration.zero) {
            await Future<void>.delayed(settleDelay);
          }
          final jpegProbe = await CameraBridge.instance.probeHdrBurstCapture(hdrExtendStops: 6);
          if (jpegProbe == null) {
            reportBuf.writeln('  JPEG-HDR probe unavailable on this host/channel.');
          } else {
            final jPaths = (jpegProbe['framePaths'] as List<dynamic>? ?? const [])
                .map((e) => e.toString())
                .where((e) => e.isNotEmpty)
                .toList();
            final jExpProds = (jpegProbe['exposureProducts'] as List<dynamic>? ?? const [])
                .whereType<num>()
                .map((e) => e.toDouble())
                .toList();
            final jDetails = (jpegProbe['frameDetails'] as List<dynamic>? ?? const [])
                .whereType<Map<dynamic, dynamic>>()
                .toList();
            final nonRawDiag = <String, dynamic>{
              'lens': {
                'label': nonRawSlot.label,
                'candidateId': nonRawSlot.candidateId,
                'openCameraId': nonRawSlot.openCameraId,
                'physicalCameraId': nonRawSlot.physicalCameraId,
                'isFront': nonRawSlot.isFront,
              },
              'exposureProducts': jExpProds,
              'capture': {
                'ok': jpegProbe['ok'],
                'jpegHdrMode': jpegProbe['jpegHdrMode'],
                'burstMatched': jpegProbe['burstMatched'],
                'burstExpected': jpegProbe['burstExpected'],
                'timedOut': jpegProbe['timedOut'],
                'burstWriteMs': jpegProbe['burstWriteMs'],
                'frameDetails': jDetails
                    .map((m) => m.map((k, v) => MapEntry(k.toString(), v)))
                    .toList(),
              },
            };
            reportBuf.writeln(
              '  Capture(6EV JPEG-HDR): ok=${jpegProbe['ok']} mode=${jpegProbe['jpegHdrMode'] ?? "unknown"} '
              'burstMatched=${jpegProbe['burstMatched']}/${jpegProbe['burstExpected']} '
              'timedOut=${jpegProbe['timedOut']} write=${jpegProbe['burstWriteMs'] ?? "-"}ms '
              'err=${jpegProbe['error'] ?? "none"}',
            );
            for (final d in jDetails) {
              final expMs = ((d['expNs'] as num?)?.toDouble() ?? 0.0) / 1e6;
              final evVal = (d['evFromBase'] as num?)?.toDouble();
              final evStr = evVal == null ? '' : ' ev=${evVal >= 0 ? "+" : ""}${evVal.toStringAsFixed(2)}';
              reportBuf.writeln(
                '    frame[${d['index']}] src=${d['source']} exp=${expMs.toStringAsFixed(2)}ms '
                'iso=${d['iso']}$evStr '
                'expProd=${((d['expProd'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(3)} '
                'bytes=${d['fileBytes']} ${d['width'] ?? "?"}x${d['height'] ?? "?"}',
              );
            }
            String? outJpegPmdng;
            if (jPaths.length >= 2) {
              outJpegPmdng = '${jPaths.first}.merged_probe.pmdng';
              try {
                final mergeRes = await PhotonWorker.instance.mergeHdrJpegBurstToPmdng(
                  framePaths: jPaths,
                  outDngPath: outJpegPmdng,
                  maxExtendStops: 6.0,
                  exposureProducts: jExpProds.length == jPaths.length ? jExpProds : null,
                );
                nonRawDiag['rustMerge'] = mergeRes;
                reportBuf.writeln(
                  '  Rust JPEG-HDR Merge: ok=${mergeRes['ok']} merged=${mergeRes['merged_frames']}/${mergeRes['input_frames']} '
                  'dropped=${mergeRes['dropped_frames']}(hlDrop=${mergeRes['highlight_dropped'] ?? 0}/shDrop=${mergeRes['shadow_dropped'] ?? 0}) '
                  'headroom=${((mergeRes['headroom_stops'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(2)}EV '
                  'ratios=${mergeRes['frame_aligned_ratios']} empGains=${mergeRes['empirical_gain_ratios']} '
                  'dngBE=${((mergeRes['dng_baseline_exposure'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(2)}EV '
                  'noiseStd=${((mergeRes['ref_noise_std'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(5)}->'
                  '${((mergeRes['merged_noise_std'] as num?)?.toDouble() ?? 0.0).toStringAsFixed(5)} '
                  'timing=${mergeRes['elapsed_ms'] ?? "-"}ms(dec=${mergeRes['decode_ms'] ?? "-"}/aln=${mergeRes['align_ms'] ?? "-"}/fus=${mergeRes['fusion_ms'] ?? "-"}/enc=${mergeRes['encode_ms'] ?? "-"}) '
                  'err=${mergeRes['error'] ?? "none"}',
                );
              } catch (e) {
                reportBuf.writeln('  Rust JPEG-HDR Merge: EXCEPTION $e');
              }
            } else {
              reportBuf.writeln('  Rust JPEG-HDR Merge: skipped (<2 JPEG frames captured).');
            }
            debugDiagMap['nonRawJpegHdr'] = nonRawDiag;
            if (keepDebugBundle) {
              debugBundlePaths.addAll(jPaths);
              if (outJpegPmdng != null && File(outJpegPmdng).existsSync()) {
                debugBundlePaths.add(outJpegPmdng);
              }
            } else {
              if (outJpegPmdng != null) {
                StorageService.deleteCameraCaptureCacheFile(outJpegPmdng);
              }
              for (final jp in jPaths) {
                StorageService.deleteCameraCaptureCacheFile(jp);
              }
            }
          }
        }
        reportBuf.writeln();
      }
    }

    // Stage 3: Persist & apply automatically when completed (unless caller handles confirmation)
    final wasCancelled = cancelled();
    if (autoApply && !wasCancelled && recommendedSlots.isNotEmpty) {
      emit(0.96, isZh ? '阶段 3/3：正在应用校准配置...' : 'Stage 3/3: Applying calibrated lenses...');
      await CameraLensCalibrationStore.instance.save(
        recommendedSlots,
        overrideFile: calibrationOverrideFile,
      );
      await CameraBridge.instance.setCustomLenses(recommendedSlots);
    }
    emit(1.0, isZh ? '自动校准完成' : 'Auto-calibration complete');

    return CameraAutoCalibrationResult(
      recommendedSlots: recommendedSlots,
      summaryRows: summaryRows,
      report: reportBuf.toString().trimRight(),
      cancelled: wasCancelled,
      debugBundlePaths: debugBundlePaths,
      debugDiagJson: const JsonEncoder.withIndent('  ').convert(debugDiagMap),
    );
  }
}

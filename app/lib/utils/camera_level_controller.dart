import 'dart:math' as math;

enum CameraLevelLedColor {
  off,
  red,
  green,
}

/// Recorded target orientation for the camera level indicator.
class CameraRecordedAngle {
  const CameraRecordedAngle({
    required this.pitchDeg,
    required this.rollDeg,
    required this.recordedIsFront,
  });

  /// Target pitch in degrees (`0` = horizon, `+85` = up, `-85` = down).
  final double pitchDeg;

  /// Target horizon line angle on screen in degrees (`(-180, 180]`),
  /// stored in the coordinate frame of [recordedIsFront].
  final double rollDeg;

  /// Whether the angle was recorded while using the front camera.
  final bool recordedIsFront;
}

/// Immutable snapshot consumed by the horizon painter and edge LED grooves.
class CameraLevelSnapshot {
  const CameraLevelSnapshot({
    required this.hasSensorData,
    required this.pitchDeg,
    required this.rollDeg,
    required this.showHorizonLine,
    required this.horizonLineGreen,
    required this.leftLed,
    required this.rightLed,
    required this.leftLedNormY,
    required this.rightLedNormY,
    required this.isZenithOrNadir,
    required this.hasRecordedAngle,
    required this.shouldVibrate,
  });

  static const CameraLevelSnapshot initial = CameraLevelSnapshot(
    hasSensorData: false,
    pitchDeg: 0.0,
    rollDeg: 0.0,
    showHorizonLine: false,
    horizonLineGreen: false,
    leftLed: CameraLevelLedColor.off,
    rightLed: CameraLevelLedColor.off,
    leftLedNormY: 0.5,
    rightLedNormY: 0.5,
    isZenithOrNadir: false,
    hasRecordedAngle: false,
    shouldVibrate: false,
  );

  final bool hasSensorData;

  /// Continuous pitch angle in degrees (`-90..+90`, `+` = tilted upward).
  final double pitchDeg;

  /// Horizon line screen angle in degrees (`(-180, 180]`).
  final double rollDeg;

  /// False when sensor data is missing or `|pitchDeg| >= 85°` (line out of frame).
  final bool showHorizonLine;

  /// True when horizon line is aligned within tolerance (turns fluorescent green).
  final bool horizonLineGreen;

  final CameraLevelLedColor leftLed;
  final CameraLevelLedColor rightLed;

  /// Normalized vertical position (`0..1`) of the left edge LED groove on the main preview.
  final double leftLedNormY;

  /// Normalized vertical position (`0..1`) of the right edge LED groove on the main preview.
  final double rightLedNormY;

  /// True when `|pitchDeg| >= 85°` and no recorded angle is active.
  final bool isZenithOrNadir;

  final bool hasRecordedAngle;

  /// Edge-triggered haptic request for this update (already deduplicated).
  final bool shouldVibrate;
}

/// Pure-Dart state machine for the camera horizon level, zenith/nadir 2-axis
/// indicator, and "Record Angle" reference mode.
class CameraLevelController {
  static const double kPitchExitDeg = 85.0;
  static const double kLevelRollTolDeg = 1.0;
  static const double kLevelRollExitDeg = 1.3;
  static const double kPitchAlignTolDeg = 1.5;
  static const double kPitchAlignExitDeg = 1.9;
  static const double kZenithRedTolDeg = 5.0;
  static const double kZenithGreenTolDeg = 2.0;

  bool _hasSensorData = false;
  double _lastUx = 0.0;
  double _lastUy = 1.0;
  double _lastUz = 0.0;
  bool _isFrontCamera = false;
  double _previewAspect = 3.0 / 4.0; // width / height

  CameraRecordedAngle? _recorded;

  // Hysteresis & haptic edge-detection state
  bool _prevLineGreen = false;
  bool _prevCenterAligned = false;
  CameraLevelLedColor _prevLeftLed = CameraLevelLedColor.off;
  CameraLevelLedColor _prevRightLed = CameraLevelLedColor.off;

  CameraLevelSnapshot _snapshot = CameraLevelSnapshot.initial;
  CameraLevelSnapshot get snapshot => _snapshot;
  CameraRecordedAngle? get recordedAngle => _recorded;
  bool get hasRecordedAngle => _recorded != null;

  /// Updates the active camera facing (`isFront`) and preview aspect (`width / height`).
  /// Re-evaluates snapshot silently (no spurious haptic on camera/aspect switch).
  CameraLevelSnapshot updateContext({
    required bool isFrontCamera,
    required double previewAspect,
  }) {
    final safeAspect = previewAspect > 0.1 ? previewAspect : (3.0 / 4.0);
    if (_isFrontCamera == isFrontCamera && (_previewAspect - safeAspect).abs() < 1e-4) {
      return _snapshot;
    }
    _isFrontCamera = isFrontCamera;
    _previewAspect = safeAspect;
    if (_hasSensorData) {
      _snapshot = _computeSnapshot(allowHaptics: false);
    } else if (_recorded != null) {
      final ledYs = _computeRecordedLedNormYs(_recorded!, _isFrontCamera, _previewAspect);
      _snapshot = CameraLevelSnapshot(
        hasSensorData: false,
        pitchDeg: _snapshot.pitchDeg,
        rollDeg: _snapshot.rollDeg,
        showHorizonLine: false,
        horizonLineGreen: false,
        leftLed: CameraLevelLedColor.off,
        rightLed: CameraLevelLedColor.off,
        leftLedNormY: ledYs.$1,
        rightLedNormY: ledYs.$2,
        isZenithOrNadir: false,
        hasRecordedAngle: true,
        shouldVibrate: false,
      );
    }
    return _snapshot;
  }

  /// Processes a raw 3D gravity vector `(gx, gy, gz)` from Android `TYPE_GRAVITY`
  /// (or low-pass filtered `TYPE_ACCELEROMETER`).
  CameraLevelSnapshot updateGravity(double gx, double gy, double gz) {
    final mag = math.sqrt(gx * gx + gy * gy + gz * gz);
    if (mag < 1e-3 || !mag.isFinite) {
      return _snapshot;
    }
    _lastUx = (gx / mag).clamp(-1.0, 1.0);
    _lastUy = (gy / mag).clamp(-1.0, 1.0);
    _lastUz = (gz / mag).clamp(-1.0, 1.0);
    _hasSensorData = true;
    _snapshot = _computeSnapshot(allowHaptics: true);
    return _snapshot;
  }

  /// Records the current camera orientation as the reference angle (single tap).
  CameraLevelSnapshot recordCurrentAngle() {
    final pitchDeg = _currentPitchDeg();
    final rollDeg = _currentRollDeg();
    _recorded = CameraRecordedAngle(
      pitchDeg: pitchDeg,
      rollDeg: rollDeg,
      recordedIsFront: _isFrontCamera,
    );
    _snapshot = _computeSnapshot(allowHaptics: false);
    return _snapshot;
  }

  /// Clears any recorded angle and returns to standard horizon mode (double tap).
  CameraLevelSnapshot clearRecordedAngle() {
    if (_recorded == null) return _snapshot;
    _recorded = null;
    _snapshot = _computeSnapshot(allowHaptics: false);
    return _snapshot;
  }

  double _currentPitchDeg() {
    final zTerm = _isFrontCamera ? _lastUz : -_lastUz;
    return math.asin(zTerm.clamp(-1.0, 1.0)) * (180.0 / math.pi);
  }

  double _currentRollDeg() {
    // Front camera preview is horizontally mirrored natively (acting like a mirror),
    // which restores in-plane horizon roll to the exact same screen direction as the rear camera.
    final deg = math.atan2(_lastUx, _lastUy) * (180.0 / math.pi);
    return _normalizeAngle180(deg);
  }

  CameraLevelSnapshot _computeSnapshot({required bool allowHaptics}) {
    if (!_hasSensorData) {
      final ledYs = _recorded != null
          ? _computeRecordedLedNormYs(_recorded!, _isFrontCamera, _previewAspect)
          : (0.5, 0.5);
      return CameraLevelSnapshot(
        hasSensorData: false,
        pitchDeg: 0.0,
        rollDeg: 0.0,
        showHorizonLine: false,
        horizonLineGreen: false,
        leftLed: CameraLevelLedColor.off,
        rightLed: CameraLevelLedColor.off,
        leftLedNormY: ledYs.$1,
        rightLedNormY: ledYs.$2,
        isZenithOrNadir: false,
        hasRecordedAngle: _recorded != null,
        shouldVibrate: false,
      );
    }

    final pitchDeg = _currentPitchDeg();
    final rollDeg = _currentRollDeg();
    final showLine = pitchDeg.abs() < kPitchExitDeg;
    final isZenithOrNadir = !showLine && _recorded == null;

    bool lineGreen = false;
    bool centerAligned = false;
    CameraLevelLedColor leftLed = CameraLevelLedColor.off;
    CameraLevelLedColor rightLed = CameraLevelLedColor.off;
    double leftLedNormY = 0.5;
    double rightLedNormY = 0.5;

    if (_recorded != null) {
      final rec = _recorded!;
      final mirrorFlip = rec.recordedIsFront != _isFrontCamera;
      final targetPitch = rec.pitchDeg;
      final targetRoll = mirrorFlip ? _normalizeAngle180(-rec.rollDeg) : rec.rollDeg;
      final ledYs = _computeRecordedLedNormYs(rec, _isFrontCamera, _previewAspect);
      leftLedNormY = ledYs.$1;
      rightLedNormY = ledYs.$2;

      if (showLine) {
        final pitchDiff = (pitchDeg - targetPitch).abs();
        final rollDiff = _angularDiffDeg(rollDeg, targetRoll);

        final pitchTol = _prevCenterAligned ? kPitchAlignExitDeg : kPitchAlignTolDeg;
        final rollTol = _prevLineGreen ? kLevelRollExitDeg : kLevelRollTolDeg;

        centerAligned = pitchDiff <= pitchTol;
        lineGreen = rollDiff <= rollTol;

        if (centerAligned) {
          final ledColor = lineGreen ? CameraLevelLedColor.green : CameraLevelLedColor.red;
          leftLed = ledColor;
          rightLed = ledColor;
        }
      }
    } else if (showLine) {
      // Standard horizon mode
      final pitchTol = _prevCenterAligned ? kPitchAlignExitDeg : kPitchAlignTolDeg;
      final rollTol = _prevLineGreen ? kLevelRollExitDeg : kLevelRollTolDeg;

      centerAligned = pitchDeg.abs() <= pitchTol;
      lineGreen = _distanceToNearest90Deg(rollDeg) <= rollTol;

      if (centerAligned) {
        final ledColor = lineGreen ? CameraLevelLedColor.green : CameraLevelLedColor.red;
        leftLed = ledColor;
        rightLed = ledColor;
      }
    } else {
      // Zenith / Nadir 2-axis mode (|pitchDeg| >= 85°, horizon line out of frame)
      // Long-edge axis (Y): <= 2° allows green, <= 5° allows red, > 5° off.
      final longAxisDeg = (math.asin(_lastUy.clamp(-1.0, 1.0)) * (180.0 / math.pi)).abs();
      final CameraLevelLedColor allowedColor;
      if (longAxisDeg <= kZenithGreenTolDeg) {
        allowedColor = CameraLevelLedColor.green;
      } else if (longAxisDeg <= kZenithRedTolDeg) {
        allowedColor = CameraLevelLedColor.red;
      } else {
        allowedColor = CameraLevelLedColor.off;
      }

      if (allowedColor != CameraLevelLedColor.off) {
        // Short-edge axis (X):
        // Positive `tiltRightDeg` means camera points slightly right of vertical;
        // negative `tiltRightDeg` means camera points slightly left of vertical.
        // Tilted left -> right LED lights; tilted right -> left LED lights;
        // within 2° -> both LEDs light.
        final pointingUp = pitchDeg > 0;
        final rawShortDeg = math.asin(_lastUx.clamp(-1.0, 1.0)) * (180.0 / math.pi);
        final double tiltRightDeg = pointingUp ? -rawShortDeg : rawShortDeg;
        final shortAbs = tiltRightDeg.abs();
        if (shortAbs <= kZenithGreenTolDeg) {
          leftLed = allowedColor;
          rightLed = allowedColor;
        } else if (shortAbs <= kZenithRedTolDeg) {
          if (tiltRightDeg < 0) {
            rightLed = allowedColor;
            leftLed = CameraLevelLedColor.off;
          } else {
            leftLed = allowedColor;
            rightLed = CameraLevelLedColor.off;
          }
        }
      }
    }

    // Deduplicated haptic trigger:
    // - Line becomes level (false -> true)
    // - Any LED upgrades: off -> red, off -> green, or red -> green
    // Multiple simultaneous transitions on the same frame collapse into one vibration.
    final lineNewlyGreen = lineGreen && !_prevLineGreen;
    final leftUpgraded = _isLedUpgrade(_prevLeftLed, leftLed);
    final rightUpgraded = _isLedUpgrade(_prevRightLed, rightLed);
    final shouldVibrate = allowHaptics && (lineNewlyGreen || leftUpgraded || rightUpgraded);

    _prevLineGreen = lineGreen;
    _prevCenterAligned = centerAligned;
    _prevLeftLed = leftLed;
    _prevRightLed = rightLed;

    return CameraLevelSnapshot(
      hasSensorData: true,
      pitchDeg: pitchDeg,
      rollDeg: rollDeg,
      showHorizonLine: showLine,
      horizonLineGreen: lineGreen,
      leftLed: leftLed,
      rightLed: rightLed,
      leftLedNormY: leftLedNormY,
      rightLedNormY: rightLedNormY,
      isZenithOrNadir: isZenithOrNadir,
      hasRecordedAngle: _recorded != null,
      shouldVibrate: shouldVibrate,
    );
  }

  static bool _isLedUpgrade(CameraLevelLedColor prev, CameraLevelLedColor next) {
    if (prev == next) return false;
    if (prev == CameraLevelLedColor.off &&
        (next == CameraLevelLedColor.red || next == CameraLevelLedColor.green)) {
      return true;
    }
    if (prev == CameraLevelLedColor.red && next == CameraLevelLedColor.green) {
      return true;
    }
    return false;
  }

  /// Maps pitch angle (`-85..+85`) to normalized Y center (`0..1`),
  /// where `0°` -> `0.5`, `+85°` (up) -> `1.0`, `-85°` (down) -> `0.0`.
  static double pitchToNormY(double pitchDeg) {
    return (0.5 + (pitchDeg / kPitchExitDeg) * 0.5).clamp(0.0, 1.0);
  }

  /// Computes normalized Y positions (`0..1`) where the recorded horizon line
  /// intersects the left (`x = 0`) and right (`x = W`) edges of the preview.
  static (double, double) _computeRecordedLedNormYs(
    CameraRecordedAngle rec,
    bool currentIsFront,
    double previewAspect,
  ) {
    final mirrorFlip = rec.recordedIsFront != currentIsFront;
    final effRollDeg = mirrorFlip ? _normalizeAngle180(-rec.rollDeg) : rec.rollDeg;
    final centerNormY = pitchToNormY(rec.pitchDeg);
    final rad = effRollDeg * (math.pi / 180.0);
    final cosA = math.cos(rad);
    final sinA = math.sin(rad);
    // In normalized preview coordinates:
    // center is (0.5, centerNormY), half-width in height units is 0.5 * previewAspect.
    // Along line direction (cosA, sinA): dx = +-0.5 * previewAspect -> dy = dx * tan(rad).
    double dyNorm;
    if (cosA.abs() < 0.15) {
      // Nearly vertical line (landscape hold): align both edge grooves to center height.
      dyNorm = 0.0;
    } else {
      dyNorm = 0.5 * previewAspect * (sinA / cosA);
    }
    final leftY = (centerNormY - dyNorm).clamp(0.04, 0.96);
    final rightY = (centerNormY + dyNorm).clamp(0.04, 0.96);
    return (leftY, rightY);
  }

  static double _normalizeAngle180(double deg) {
    var d = deg % 360.0;
    if (d > 180.0) d -= 360.0;
    if (d <= -180.0) d += 360.0;
    return d;
  }

  static double _angularDiffDeg(double a, double b) {
    return _normalizeAngle180(a - b).abs();
  }

  static double _distanceToNearest90Deg(double deg) {
    final n = _normalizeAngle180(deg).abs();
    final mod90 = n % 90.0;
    return math.min(mod90, 90.0 - mod90);
  }
}

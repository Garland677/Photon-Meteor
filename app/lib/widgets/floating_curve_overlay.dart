import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../models/curve_math.dart';
import '../models/edit_document.dart';
import 'curve_preview_button.dart';
import 'glow_assets.dart';
import 'desktop_drag_cancel_guard.dart';
import 'spectrum_bar.dart';
import 'tactile_ruler_slider.dart';

enum CurveBranch { a, b }

enum CurveAxisKind {
  /// Input luma or Curve A: log exposure [-6, 6] -> log exposure [-6, 6], tangent extrapolated
  exposureToExposure,

  /// Raw Engineer plate energy curve: full 32-stop [-16, 16] -> [-16, 16] EV, tangent extrapolated
  rawEngineerEnergy32,

  /// Curve B: log exposure [-6, 6] -> absolute visible color hue [0, 1] (closed loop incl. magenta)
  exposureToVisibleColor,

  /// Filter absorption: wavelength [380, 780] nm -> absorption [0, 1], horizontal clamped
  wavelengthAbsorb,

  /// Per-source spectral sensitivity: normalized covered band [0, 1] -> response [0, 2], default y=1
  spectralSensitivity,

  /// Texture activation / style texture control: spatial freq [0, 1] (fine->solid) -> inhibitor gain [0, 2], default y=1
  textureActivation,
}

/// Transparent fixed-square curve editor overlay placed at the bottom-right while preview expands.
/// Includes an outer 18 dp touch-margin ring around the square plot so edge points are effortless
/// to grab, plus tap-to-snap point insertion without disturbing the curve until dragged.
class FloatingCurveOverlay extends StatefulWidget {
  const FloatingCurveOverlay({
    super.key,
    required this.title,
    required this.initialCurve,
    required this.defaultCurve,
    required this.axisKind,
    this.outputSoftness = 0.0,
    this.defaultOutputSoftness = 0.04,
    this.onOutputSoftnessChanged,
    this.dynamicRangeStops,
    this.defaultDynamicRangeStops = 12.0,
    this.onDynamicRangeStopsChanged,
    required this.onLiveChanged,
    required this.onConfirm,
    required this.onCancel,
    this.isDualABMode = false,
    this.dualBothExposureCurves = false,
    this.initialCurveA,
    this.defaultCurveA,
    this.curveAEnabled = true,
    this.curveBEnabled = true,
    this.initialActiveBranch,
    this.onToggleCurveA,
    this.onToggleCurveB,
    this.onDualLiveChanged,
    this.onDualConfirm,
    this.spectrumCenterNm,
    this.spectrumLeftHalfNm,
    this.spectrumRightHalfNm,
    this.spectrumSoftness,
    this.accentColor,
    this.textureYGradientColors,
    this.extraBottomControls,
    this.extraBottomHeight = 0.0,
  });

  final String title;
  final Curve1D initialCurve;
  final Curve1D defaultCurve;
  final CurveAxisKind axisKind;
  final double outputSoftness;
  final double defaultOutputSoftness;
  final ValueChanged<double>? onOutputSoftnessChanged;
  final double? dynamicRangeStops;
  final double defaultDynamicRangeStops;
  final ValueChanged<double>? onDynamicRangeStopsChanged;
  final ValueChanged<Curve1D> onLiveChanged;
  final ValueChanged<Curve1D> onConfirm;
  final VoidCallback onCancel;

  // Dual A/B mode fields
  final bool isDualABMode;
  final bool dualBothExposureCurves;
  final Curve1D? initialCurveA;
  final Curve1D? defaultCurveA;
  final bool curveAEnabled;
  final bool curveBEnabled;
  final CurveBranch? initialActiveBranch;
  final VoidCallback? onToggleCurveA;
  final VoidCallback? onToggleCurveB;
  final void Function(Curve1D curveA, Curve1D curveB)? onDualLiveChanged;
  final void Function(Curve1D curveA, Curve1D curveB)? onDualConfirm;
  final double? spectrumCenterNm;
  final double? spectrumLeftHalfNm;
  final double? spectrumRightHalfNm;
  final double? spectrumSoftness;
  final Color? accentColor;
  final List<Color>? textureYGradientColors;
  final WidgetBuilder? extraBottomControls;
  final double extraBottomHeight;

  static const Key containerKey = ValueKey<String>('floating_curve_container');
  static const Key plotCanvasKey = ValueKey<String>('floating_curve_plot_canvas');
  static const Key outerHitAreaKey = ValueKey<String>('floating_curve_outer_hit_area');
  static const Key outputSoftnessSliderKey = ValueKey<String>('curve_b_output_softness_slider');
  static const Key dynamicRangeSliderKey = ValueKey<String>('energy_curve_dynamic_range_slider');
  static const Key branchSwitchKey = ValueKey<String>('curve_ab_branch_switch');
  static const Key snapToggleKey = ValueKey<String>('curve_ab_snap_toggle');
  static const Key overlayToggleAKey = ValueKey<String>('curve_overlay_toggle_a');
  static const Key overlayToggleBKey = ValueKey<String>('curve_overlay_toggle_b');
  static const Key resetButtonKey = ValueKey<String>('curve_overlay_reset_btn');
  static const double outerHitPadding = 18.0;
  static const double cancelDragDistance = 90.0;
  static const double exactTapHitRadius = 18.0;
  static const double dragGrabHitRadius = 40.0;
  static const double tapMaxMoveDistanceMouse = 3.5;
  static const double tapMaxMoveDistanceTouch = 6.0;
  static const Duration tapMaxDuration = Duration(milliseconds: 250);

  @override
  State<FloatingCurveOverlay> createState() => _FloatingCurveOverlayState();
}

class _FloatingCurveOverlayState extends State<FloatingCurveOverlay> {
  late List<CurvePoint> _pointsA;
  late List<CurvePoint> _pointsB;
  late CurveBranch _activeBranch;
  late bool _curveAEnabled;
  late bool _curveBEnabled;
  bool _snapEnabled = true;
  double? _snappedNormX;
  late double _outputSoftness;
  late double _dynamicRangeStops;
  int? _activeIdx;
  Duration? _lastPointTapStamp;
  int? _lastPointTapIdx;
  final SecondaryClickDragCancelGuard _dragCancelGuard = SecondaryClickDragCancelGuard();
  List<CurvePoint>? _pointsBeforeDrag;
  int? _activePointer;
  bool _pointerIsSecondary = false;
  Offset? _pointerDownOuterLocal;
  Duration? _pointerDownStamp;
  double _maxPointerMoveDist = 0.0;
  Offset _grabOffset = Offset.zero;
  bool _didMutateDuringPointer = false;
  bool _insertedOnPointerDown = false;
  bool _dragCancelled = false;

  @override
  void dispose() {
    _dragCancelGuard.dispose();
    super.dispose();
  }

  bool get _isDual => widget.isDualABMode;
  CurveBranch get _effectiveBranch => _isDual ? _activeBranch : CurveBranch.b;
  bool get _isActiveBranchEditable {
    if (!_isDual) return true;
    return _activeBranch == CurveBranch.a ? _curveAEnabled : _curveBEnabled;
  }

  bool get _isUnitX =>
      widget.axisKind == CurveAxisKind.spectralSensitivity ||
      widget.axisKind == CurveAxisKind.textureActivation;

  double get _xMin => widget.axisKind == CurveAxisKind.wavelengthAbsorb
      ? 380.0
      : (_isUnitX
          ? 0.0
          : (-6.0));
  double get _xMax => widget.axisKind == CurveAxisKind.wavelengthAbsorb
      ? 780.0
      : (_isUnitX
          ? 1.0
          : (6.0));

  double _yMinFor(CurveBranch b) {
    if (_isDual) return (widget.dualBothExposureCurves || b == CurveBranch.a) ? -6.0 : 0.0;
    if (widget.axisKind == CurveAxisKind.rawEngineerEnergy32) return -6.0;
    return widget.axisKind == CurveAxisKind.exposureToExposure ? -6.0 : 0.0;
  }

  double _yMaxFor(CurveBranch b) {
    if (_isDual) return (widget.dualBothExposureCurves || b == CurveBranch.a) ? 6.0 : 1.0;
    if (widget.axisKind == CurveAxisKind.rawEngineerEnergy32) return 6.0;
    if (widget.axisKind == CurveAxisKind.exposureToExposure) return 6.0;
    if (_isUnitX) return 2.0;
    return 1.0;
  }

  CurveExtrapolation _modeFor(CurveBranch b) {
    if (_isDual) {
      return (widget.dualBothExposureCurves || b == CurveBranch.a)
          ? CurveExtrapolation.tangent
          : CurveExtrapolation.horizontalClamp;
    }
    return (widget.axisKind == CurveAxisKind.exposureToExposure ||
            widget.axisKind == CurveAxisKind.rawEngineerEnergy32)
        ? CurveExtrapolation.tangent
        : CurveExtrapolation.horizontalClamp;
  }

  double get _yMin => _yMinFor(_effectiveBranch);
  double get _yMax => _yMaxFor(_effectiveBranch);
  CurveExtrapolation get _mode => _modeFor(_effectiveBranch);

  List<CurvePoint> get _activePoints =>
      _effectiveBranch == CurveBranch.a ? _pointsA : _pointsB;

  set _activePoints(List<CurvePoint> pts) {
    if (_effectiveBranch == CurveBranch.a) {
      _pointsA = pts;
    } else {
      _pointsB = pts;
    }
  }

  List<CurvePoint> get _otherPoints =>
      _effectiveBranch == CurveBranch.a ? _pointsB : _pointsA;

  @override
  void initState() {
    super.initState();
    _curveAEnabled = widget.curveAEnabled;
    _curveBEnabled = widget.curveBEnabled;
    if (_isDual) {
      if (widget.initialActiveBranch != null) {
        final req = widget.initialActiveBranch!;
        if (req == CurveBranch.a && !_curveAEnabled && _curveBEnabled) {
          _activeBranch = CurveBranch.b;
        } else if (req == CurveBranch.b && !_curveBEnabled && _curveAEnabled) {
          _activeBranch = CurveBranch.a;
        } else {
          _activeBranch = req;
        }
      } else {
        _activeBranch = (!_curveAEnabled && _curveBEnabled)
            ? CurveBranch.b
            : CurveBranch.a;
      }
    } else {
      _activeBranch = CurveBranch.b;
    }
    _outputSoftness = widget.outputSoftness;
    _dynamicRangeStops =
        (widget.dynamicRangeStops ?? widget.defaultDynamicRangeStops).clamp(3.0, 32.0).toDouble();
    if (_isDual) {
      _pointsA = _sanitizePoints(
        (widget.initialCurveA ?? Curve1D.linearExposureIdentity()).points,
        widget.defaultCurveA ?? Curve1D.linearExposureIdentity(),
        yMin: -6.0,
        yMax: 6.0,
      );
      _pointsB = _sanitizePoints(
        widget.initialCurve.points,
        widget.defaultCurve,
        yMin: _yMinFor(CurveBranch.b),
        yMax: _yMaxFor(CurveBranch.b),
      );
    } else {
      _pointsB = _sanitizePoints(
        widget.initialCurve.points,
        widget.defaultCurve,
        yMin: _yMinFor(CurveBranch.b),
        yMax: _yMaxFor(CurveBranch.b),
      );
      _pointsA = const <CurvePoint>[];
    }
  }

  @override
  void didUpdateWidget(covariant FloatingCurveOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    var changed = false;
    if (oldWidget.curveAEnabled != widget.curveAEnabled) {
      _curveAEnabled = widget.curveAEnabled;
      changed = true;
    }
    if (oldWidget.curveBEnabled != widget.curveBEnabled) {
      _curveBEnabled = widget.curveBEnabled;
      changed = true;
    }
    if (oldWidget.dynamicRangeStops != widget.dynamicRangeStops &&
        widget.dynamicRangeStops != null) {
      _dynamicRangeStops = widget.dynamicRangeStops!.clamp(3.0, 32.0).toDouble();
      changed = true;
    }
    if (changed && _isDual) {
      if (_activeBranch == CurveBranch.a && !_curveAEnabled && _curveBEnabled) {
        _activeBranch = CurveBranch.b;
        _activeIdx = null;
        _snappedNormX = null;
      } else if (_activeBranch == CurveBranch.b && !_curveBEnabled && _curveAEnabled) {
        _activeBranch = CurveBranch.a;
        _activeIdx = null;
        _snappedNormX = null;
      } else if (!_isActiveBranchEditable) {
        _activeIdx = null;
        _snappedNormX = null;
      }
    }
  }

  void _toggleBranchEnabled(CurveBranch branch) {
    final nextEnabled = branch == CurveBranch.a ? !_curveAEnabled : !_curveBEnabled;
    setState(() {
      if (branch == CurveBranch.a) {
        _curveAEnabled = nextEnabled;
      } else {
        _curveBEnabled = nextEnabled;
      }
      final otherBranch = branch == CurveBranch.a ? CurveBranch.b : CurveBranch.a;
      final otherEnabled = otherBranch == CurveBranch.a ? _curveAEnabled : _curveBEnabled;
      if (!nextEnabled && _activeBranch == branch) {
        if (otherEnabled) {
          _activeBranch = otherBranch;
        }
        _activeIdx = null;
        _snappedNormX = null;
      } else if (nextEnabled && !otherEnabled) {
        _activeBranch = branch;
        _activeIdx = null;
        _snappedNormX = null;
      }
    });
    if (branch == CurveBranch.a) {
      widget.onToggleCurveA?.call();
    } else {
      widget.onToggleCurveB?.call();
    }
  }

  List<CurvePoint> _sanitizePoints(
    List<CurvePoint> raw,
    Curve1D fallback, {
    required double yMin,
    required double yMax,
  }) {
    if (raw.isEmpty) {
      return List<CurvePoint>.from(fallback.points);
    }
    return Curve1D(points: raw)
        .sanitized(
          xMin: _xMin,
          xMax: _xMax,
          minY: yMin,
          maxY: yMax,
        )
        .points;
  }

  Curve1D get _currentCurveA => Curve1D(points: List<CurvePoint>.unmodifiable(_pointsA));
  Curve1D get _currentCurveB => Curve1D(points: List<CurvePoint>.unmodifiable(_pointsB));
  Curve1D get _currentActiveCurve =>
      _effectiveBranch == CurveBranch.a ? _currentCurveA : _currentCurveB;

  void _emitLiveChange() {
    if (_isDual) {
      widget.onDualLiveChanged?.call(_currentCurveA, _currentCurveB);
    } else {
      widget.onLiveChanged(_currentCurveB);
    }
  }

  Offset _toCanvas(CurvePoint pt, Size plotSize, {double? yMin, double? yMax}) {
    final lo = yMin ?? _yMin;
    final hi = yMax ?? _yMax;
    final nx = ((pt.x - _xMin) / (_xMax - _xMin)).clamp(0.0, 1.0);
    final ny = ((pt.y - lo) / (hi - lo)).clamp(0.0, 1.0);
    return Offset(nx * plotSize.width, (1.0 - ny) * plotSize.height);
  }

  Offset _toPlotLocal(Offset outerLocal) {
    return outerLocal -
        const Offset(FloatingCurveOverlay.outerHitPadding, FloatingCurveOverlay.outerHitPadding);
  }

  CurvePoint _fromPlotLocal(Offset plotLocal, Size plotSize) {
    final nx = (plotLocal.dx / plotSize.width).clamp(0.0, 1.0);
    final ny = (1.0 - (plotLocal.dy / plotSize.height)).clamp(0.0, 1.0);
    return CurvePoint(
      x: _xMin + nx * (_xMax - _xMin),
      y: _yMin + ny * (_yMax - _yMin),
    );
  }

  double _distanceOutsidePlot(Offset plotLocal, Size plotSize) {
    final dx = plotLocal.dx < 0.0
        ? -plotLocal.dx
        : (plotLocal.dx > plotSize.width ? plotLocal.dx - plotSize.width : 0.0);
    final dy = plotLocal.dy < 0.0
        ? -plotLocal.dy
        : (plotLocal.dy > plotSize.height ? plotLocal.dy - plotSize.height : 0.0);
    return math.sqrt(dx * dx + dy * dy);
  }

  int _insertPointSnappedToCurve(double rawX) {
    final pts = _activePoints;
    final minGap = (_xMax - _xMin) * 0.015;
    var candidateX = rawX.clamp(_xMin + minGap, _xMax - minGap).toDouble();
    if (pts.isNotEmpty) {
      var insertPos = 0;
      while (insertPos < pts.length && pts[insertPos].x < candidateX) {
        insertPos++;
      }
      final leftBound = insertPos > 0 ? pts[insertPos - 1].x + minGap : _xMin + minGap;
      final rightBound = insertPos < pts.length ? pts[insertPos].x - minGap : _xMax - minGap;
      if (leftBound <= rightBound) {
        candidateX = candidateX.clamp(leftBound, rightBound).toDouble();
      } else {
        var bestIdx = 0;
        var bestDist = (pts[0].x - rawX).abs();
        for (var i = 1; i < pts.length; i++) {
          final d = (pts[i].x - rawX).abs();
          if (d < bestDist) {
            bestDist = d;
            bestIdx = i;
          }
        }
        return bestIdx;
      }
    }
    final snappedY = evaluateCurvePchip(
      _currentActiveCurve,
      candidateX,
      _mode,
      minY: _yMin,
      maxY: _yMax,
    ).clamp(_yMin, _yMax);
    final inserted = CurvePoint(x: candidateX, y: snappedY);
    pts.add(inserted);
    pts.sort((a, b) => a.x.compareTo(b.x));
    return pts.indexOf(inserted);
  }

  void _handleExactTap(
    Offset outerLocal,
    Size plotSize,
    Duration tapStamp, {
    required bool hadPriorMutation,
  }) {
    if (!_isActiveBranchEditable) return;
    final plotLocal = _toPlotLocal(outerLocal);
    final hitIdx = _findNearestPoint(
      plotLocal,
      plotSize,
      radius: FloatingCurveOverlay.exactTapHitRadius,
    );
    final pts = _activePoints;
    if (hitIdx != null) {
      final isDoubleTap = _lastPointTapIdx == hitIdx &&
          _lastPointTapStamp != null &&
          (tapStamp - _lastPointTapStamp!) < const Duration(milliseconds: 380);
      if (isDoubleTap && pts.length > 2) {
        setState(() {
          pts.removeAt(hitIdx);
          _activeIdx = null;
          _lastPointTapIdx = null;
          _lastPointTapStamp = null;
        });
        _emitLiveChange();
        return;
      }
      _lastPointTapIdx = hitIdx;
      _lastPointTapStamp = tapStamp;
      setState(() => _activeIdx = hitIdx);
      if (hadPriorMutation) {
        _emitLiveChange();
      }
      return;
    }
    _lastPointTapIdx = null;
    _lastPointTapStamp = null;
    final pt = _fromPlotLocal(plotLocal, plotSize);
    final idx = _insertPointSnappedToCurve(pt.x);
    setState(() => _activeIdx = idx);
    _emitLiveChange();
  }

  void _cancelActiveDrag() {
    if (_pointsBeforeDrag == null || _dragCancelled) return;
    _dragCancelGuard.disarm();
    final restored = List<CurvePoint>.from(_pointsBeforeDrag!);
    setState(() {
      _activePoints = restored;
      _activeIdx = null;
      _snappedNormX = null;
      _dragCancelled = true;
      _pointsBeforeDrag = null;
      _grabOffset = Offset.zero;
      _didMutateDuringPointer = false;
    });
    HapticFeedback.lightImpact();
    _emitLiveChange();
  }

  void _onPlotPointerDown(PointerDownEvent e, Size plotSize) {
    if (!_isActiveBranchEditable) return;
    if (_activePointer != null) {
      if (!_pointerIsSecondary && (e.buttons & kSecondaryMouseButton) != 0) {
        _cancelActiveDrag();
      }
      return;
    }
    final isSecondary = (e.buttons & kSecondaryMouseButton) != 0 &&
        (e.buttons & kPrimaryMouseButton) == 0;
    _activePointer = e.pointer;
    _pointerIsSecondary = isSecondary;
    _pointerDownOuterLocal = e.localPosition;
    _pointerDownStamp = e.timeStamp;
    _maxPointerMoveDist = 0.0;
    _dragCancelled = false;
    _didMutateDuringPointer = false;
    _insertedOnPointerDown = false;
    _snappedNormX = null;
    _pointsBeforeDrag = List<CurvePoint>.from(_activePoints);

    final plotLocal = _toPlotLocal(e.localPosition);
    final hitIdx = _findNearestPoint(
      plotLocal,
      plotSize,
      radius: FloatingCurveOverlay.dragGrabHitRadius,
    );
    if (hitIdx != null) {
      _grabOffset = _toCanvas(_activePoints[hitIdx], plotSize) - plotLocal;
      setState(() => _activeIdx = hitIdx);
      if (!isSecondary) {
        HapticFeedback.selectionClick();
        _dragCancelGuard.arm(_cancelActiveDrag);
      }
      return;
    }
    _grabOffset = Offset.zero;
    final pt = _fromPlotLocal(plotLocal, plotSize);
    final idx = _insertPointSnappedToCurve(pt.x);
    _insertedOnPointerDown = true;
    _didMutateDuringPointer = true;
    setState(() => _activeIdx = idx);
    if (!isSecondary) {
      HapticFeedback.selectionClick();
      _dragCancelGuard.arm(_cancelActiveDrag);
    }
    _emitLiveChange();
  }

  void _onPlotPointerMove(PointerMoveEvent e, Size plotSize) {
    if (_activePointer == null) return;
    if (!_pointerIsSecondary && (e.buttons & kSecondaryMouseButton) != 0) {
      _cancelActiveDrag();
      return;
    }
    if (e.pointer != _activePointer || _dragCancelled) return;
    if (_pointerDownOuterLocal != null) {
      _maxPointerMoveDist = math.max(
        _maxPointerMoveDist,
        (e.localPosition - _pointerDownOuterLocal!).distance,
      );
    }
    _updateDragAt(e.localPosition + _grabOffset, plotSize, rawOuterLocal: e.localPosition);
  }

  void _onPlotPointerUp(PointerUpEvent e, Size plotSize) {
    if (e.pointer != _activePointer) return;
    final wasCancelled = _dragCancelled;
    final isSecondary = _pointerIsSecondary;
    final downStamp = _pointerDownStamp;
    final maxDist = _maxPointerMoveDist;
    final beforePts = _pointsBeforeDrag;
    final didMutate = _didMutateDuringPointer;

    final insertedHere = _insertedOnPointerDown;
    final maxTapDist = e.kind == PointerDeviceKind.touch
        ? FloatingCurveOverlay.tapMaxMoveDistanceTouch
        : FloatingCurveOverlay.tapMaxMoveDistanceMouse;
    final elapsed = downStamp == null
        ? const Duration(seconds: 1)
        : (e.timeStamp - downStamp).abs();
    // Only treat as a select / double-tap-delete gesture when pointerDown hit an EXISTING
    // control point and pointer barely moved. If a new point was inserted on pointerDown (or
    // an existing point was dragged even subtly beyond tapDist), ALWAYS keep the new position!
    final isExistingPointTap = !wasCancelled &&
        !isSecondary &&
        !insertedHere &&
        maxDist <= maxTapDist &&
        elapsed <= FloatingCurveOverlay.tapMaxDuration;

    if (isExistingPointTap && beforePts != null) {
      _dragCancelGuard.disarm();
      setState(() {
        _activePoints = List<CurvePoint>.from(beforePts);
        _activePointer = null;
        _pointerIsSecondary = false;
        _pointerDownOuterLocal = null;
        _pointerDownStamp = null;
        _maxPointerMoveDist = 0.0;
        _grabOffset = Offset.zero;
        _pointsBeforeDrag = null;
        _snappedNormX = null;
        _dragCancelled = false;
        _didMutateDuringPointer = false;
        _insertedOnPointerDown = false;
      });
      _handleExactTap(
        e.localPosition,
        plotSize,
        e.timeStamp,
        hadPriorMutation: didMutate,
      );
      return;
    }
    if (insertedHere) {
      _lastPointTapIdx = null;
      _lastPointTapStamp = null;
    }
    _finishDrag();
  }

  void _onPlotPointerCancel(PointerCancelEvent e) {
    if (e.pointer != _activePointer) return;
    if (_pointsBeforeDrag != null && !_dragCancelled) {
      _cancelActiveDrag();
    }
    _finishDrag();
  }

  void _updateDragAt(
    Offset outerLocal,
    Size plotSize, {
    Offset? rawOuterLocal,
  }) {
    if (_dragCancelled) return;
    final idx = _activeIdx;
    final pts = _activePoints;
    if (idx == null || idx < 0 || idx >= pts.length) return;
    final cancelPlotLocal = _toPlotLocal(rawOuterLocal ?? outerLocal);
    if (_distanceOutsidePlot(cancelPlotLocal, plotSize) >
        FloatingCurveOverlay.cancelDragDistance) {
      _cancelActiveDrag();
      return;
    }
    final plotLocal = _toPlotLocal(outerLocal);
    final pt = _fromPlotLocal(plotLocal, plotSize);
    final domain = _xMax - _xMin;
    final minGap = domain * 0.015;
    final minAllowedX = idx == 0 ? _xMin : pts[idx - 1].x + minGap;
    final maxAllowedX = idx == pts.length - 1 ? _xMax : pts[idx + 1].x - minGap;
    var nextX = pt.x.clamp(minAllowedX, maxAllowedX);

    double? snappedNorm;
    if (_isDual && _snapEnabled) {
      final snapTol = domain * 0.01;
      var bestDiff = snapTol;
      double? snapTarget;
      for (final otherPt in _otherPoints) {
        if (otherPt.x < minAllowedX || otherPt.x > maxAllowedX) continue;
        final diff = (otherPt.x - nextX).abs();
        if (diff <= bestDiff) {
          bestDiff = diff;
          snapTarget = otherPt.x;
        }
      }
      if (snapTarget != null) {
        nextX = snapTarget;
        snappedNorm = ((nextX - _xMin) / domain).clamp(0.0, 1.0);
      }
    }

    final clamped = CurvePoint(
      x: nextX,
      y: pt.y.clamp(_yMin, _yMax),
    );
    _didMutateDuringPointer = true;
    setState(() {
      pts[idx] = clamped;
      _snappedNormX = snappedNorm;
    });
    _emitLiveChange();
  }

  void _finishDrag() {
    _dragCancelGuard.disarm();
    setState(() {
      _activePointer = null;
      _pointerIsSecondary = false;
      _pointerDownOuterLocal = null;
      _pointerDownStamp = null;
      _maxPointerMoveDist = 0.0;
      _grabOffset = Offset.zero;
      _activeIdx = null;
      _snappedNormX = null;
      _pointsBeforeDrag = null;
      _dragCancelled = false;
      _didMutateDuringPointer = false;
      _insertedOnPointerDown = false;
    });
  }

  int? _findNearestPoint(Offset plotLocal, Size plotSize, {required double radius}) {
    final pts = _activePoints;
    var bestDist = radius;
    int? bestIdx;
    for (var i = 0; i < pts.length; i++) {
      final d = (_toCanvas(pts[i], plotSize) - plotLocal).distance;
      if (d <= bestDist) {
        bestDist = d;
        bestIdx = i;
      }
    }
    return bestIdx;
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final theme = Theme.of(context);
    final mqSize = MediaQuery.of(context).size;

    const pad = FloatingCurveOverlay.outerHitPadding;
    final isTextureCurve = widget.axisKind == CurveAxisKind.textureActivation;
    final hasLeftBar = (_isDual && !widget.dualBothExposureCurves) ||
        widget.axisKind == CurveAxisKind.exposureToVisibleColor ||
        isTextureCurve;
    final hasLeftSoftnessSlider =
        !_isDual && widget.axisKind == CurveAxisKind.exposureToVisibleColor;
    final hasBottomBar = widget.axisKind == CurveAxisKind.wavelengthAbsorb ||
        widget.axisKind == CurveAxisKind.spectralSensitivity ||
        isTextureCurve;
    final hasDynamicRangeSlider = widget.onDynamicRangeStopsChanged != null;
    final chromeH = (_isDual
            ? (widget.dualBothExposureCurves ? 210.0 : 268.0)
            : (hasBottomBar
                ? 174.0
                : (hasLeftSoftnessSlider
                    ? 222.0
                    : (hasDynamicRangeSlider ? 226.0 : 150.0)))) +
        widget.extraBottomHeight +
        pad * 2;
    final chromeW = (hasLeftBar ? 82.0 : 58.0) + pad * 2;
    final maxSideByScreen = math.min(mqSize.width - chromeW, mqSize.height - chromeH);
    final plotSide = math.min(420.0, maxSideByScreen).clamp(170.0, 420.0);
    final hitSide = plotSide + pad * 2;
    final cardWidth = hitSide + (hasLeftBar ? 20.0 : 0.0) + 28.0;

    // Exact horizontal bounds of visible curve editor content:
    // with left SpectrumBar: vertical bar [0..16] + gap [4] + outerHitPadding [18] -> plot right [20 + pad + plotSide]
    // without left bar: plot starts at [pad] and ends at [pad + plotSide]
    final visibleLeft = hasLeftBar ? 0.0 : pad;
    final visibleWidth = hasLeftBar ? (20.0 + pad + plotSide) : plotSide;

    const outerPad = 14.0;
    const sliderHitPad = 14.0;
    const haloShadows = <Shadow>[
      Shadow(color: Color(0xD9000000), blurRadius: 4, offset: Offset(0, 1)),
    ];

    return Material(
      color: Colors.transparent,
      child: SizedBox(
        width: cardWidth,
        child: Container(
          key: FloatingCurveOverlay.containerKey,
          padding: const EdgeInsets.symmetric(vertical: outerPad),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Padding(
                padding: EdgeInsets.only(left: outerPad + visibleLeft, right: outerPad + pad),
                child: SizedBox(
                  width: visibleWidth,
                  child: Row(
                    children: [
                      Expanded(
                        child: Text(
                          widget.title,
                          style: theme.textTheme.titleMedium?.copyWith(
                            fontSize: 14,
                            color: Colors.white,
                            fontWeight: FontWeight.w600,
                            shadows: haloShadows,
                          ),
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      Tooltip(
                        message: l10n.curveReset,
                        child: Material(
                          color: Colors.transparent,
                          child: InkWell(
                            key: FloatingCurveOverlay.resetButtonKey,
                            borderRadius: BorderRadius.circular(8),
                            onTap: _isActiveBranchEditable
                                ? () {
                                    if (_isDual) {
                                      setState(() {
                                        if (_activeBranch == CurveBranch.a) {
                                          _pointsA = List<CurvePoint>.from(
                                            (widget.defaultCurveA ??
                                                    Curve1D.linearExposureIdentity())
                                                .points,
                                          );
                                        } else {
                                          _pointsB = List<CurvePoint>.from(widget.defaultCurve.points);
                                          _outputSoftness = widget.defaultOutputSoftness;
                                        }
                                        _activeIdx = null;
                                        _snappedNormX = null;
                                      });
                                      _emitLiveChange();
                                      if (_activeBranch == CurveBranch.b) {
                                        widget.onOutputSoftnessChanged?.call(_outputSoftness);
                                      }
                                    } else {
                                      setState(() {
                                        _pointsB = List<CurvePoint>.from(widget.defaultCurve.points);
                                        _outputSoftness = widget.defaultOutputSoftness;
                                        if (hasDynamicRangeSlider) {
                                          _dynamicRangeStops = widget.defaultDynamicRangeStops;
                                        }
                                        _activeIdx = null;
                                      });
                                      _emitLiveChange();
                                      if (hasLeftSoftnessSlider) {
                                        widget.onOutputSoftnessChanged?.call(_outputSoftness);
                                      }
                                      if (hasDynamicRangeSlider) {
                                        widget.onDynamicRangeStopsChanged?.call(_dynamicRangeStops);
                                      }
                                    }
                                  }
                                : null,
                            child: Container(
                              width: 34,
                              height: 34,
                              alignment: Alignment.center,
                              decoration: BoxDecoration(
                                color: Colors.black.withValues(alpha: 0.24),
                                borderRadius: BorderRadius.circular(8),
                                border: Border.all(
                                  color: Colors.white.withValues(
                                    alpha: _isActiveBranchEditable ? 0.78 : 0.30,
                                  ),
                                  width: 1.0,
                                ),
                              ),
                              child: Icon(
                                Icons.restart_alt,
                                size: 18,
                                color: _isActiveBranchEditable
                                    ? Colors.white
                                    : Colors.white.withValues(alpha: 0.35),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              const SizedBox(height: 2),
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: outerPad),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                  if (hasLeftBar) ...[
                    Padding(
                      padding: const EdgeInsets.only(top: pad, bottom: pad),
                      child: Container(
                        height: plotSide,
                        width: 16,
                        decoration: BoxDecoration(
                          borderRadius: BorderRadius.circular(5),
                          border: Border.all(
                            color: Colors.black.withValues(alpha: 0.72),
                            width: 1.0,
                          ),
                        ),
                        child: isTextureCurve
                            ? CustomPaint(
                                key: const ValueKey<String>('texture_y_color_bar'),
                                size: Size(16, plotSide),
                                painter: TextureHighlightColorBarPainter(
                                  stops: widget.textureYGradientColors,
                                  fallbackAccent: widget.accentColor,
                                ),
                              )
                            : SpectrumBar(
                                axis: Axis.vertical,
                                isFullHueWheel: true,
                                curveB: _currentCurveB,
                                outputSoftness: _outputSoftness,
                                width: 16,
                              ),
                      ),
                    ),
                    const SizedBox(width: 4),
                  ],
                  SizedBox(
                    key: FloatingCurveOverlay.outerHitAreaKey,
                    width: hitSide,
                    height: hitSide,
                    child: Listener(
                      behavior: HitTestBehavior.opaque,
                      onPointerDown: (e) => _onPlotPointerDown(e, Size(plotSide, plotSide)),
                      onPointerMove: (e) => _onPlotPointerMove(e, Size(plotSide, plotSide)),
                      onPointerUp: (e) => _onPlotPointerUp(e, Size(plotSide, plotSide)),
                      onPointerCancel: _onPlotPointerCancel,
                      child: Padding(
                        padding: const EdgeInsets.all(pad),
                        child: SizedBox(
                          key: FloatingCurveOverlay.plotCanvasKey,
                          width: plotSide,
                          height: plotSide,
                          child: CustomPaint(
                            size: Size(plotSide, plotSide),
                            painter: _CurveCanvasPainter(
                              curve: _isDual ? _currentCurveB : _currentCurveB,
                              curveA: _isDual ? _currentCurveA : null,
                              isDualABMode: _isDual,
                              dualBothExposureCurves: widget.dualBothExposureCurves,
                              activeBranch: _effectiveBranch,
                              activeEditable: _isActiveBranchEditable,
                              axisKind: widget.axisKind,
                              xMin: _xMin,
                              xMax: _xMax,
                              yMin: _yMin,
                              yMax: _yMax,
                              mode: _mode,
                              activeIdx: _activeIdx,
                              snappedNormX: _snappedNormX,
                              accent: widget.accentColor ?? theme.colorScheme.primary,
                              textureYGradientColors: widget.textureYGradientColors,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ],
                ),
              ),
              if (hasBottomBar) ...[
                Padding(
                  padding: EdgeInsets.only(
                    left: outerPad + (isTextureCurve ? (20.0 + pad) : visibleLeft),
                    right: outerPad + pad,
                  ),
                  child: isTextureCurve
                      ? Container(
                          key: const ValueKey<String>('texture_x_freq_bar'),
                          width: plotSide,
                          height: 16,
                          decoration: BoxDecoration(
                            borderRadius: BorderRadius.circular(5),
                            border: Border.all(
                              color: Colors.black.withValues(alpha: 0.72),
                              width: 1.0,
                            ),
                          ),
                          child: CustomPaint(
                            size: Size(plotSide, 16),
                            painter: const TextureFrequencyBarPainter(),
                          ),
                        )
                      : (widget.axisKind == CurveAxisKind.spectralSensitivity
                          ? _SensitivitySpectrumStrip(
                              width: visibleWidth,
                              centerNm: widget.spectrumCenterNm ?? 540.0,
                              leftHalfNm: widget.spectrumLeftHalfNm ?? 45.0,
                              rightHalfNm: widget.spectrumRightHalfNm ?? 45.0,
                              softness: widget.spectrumSoftness ?? 0.30,
                            )
                          : Container(
                              width: visibleWidth,
                              height: 16,
                              decoration: BoxDecoration(
                                borderRadius: BorderRadius.circular(5),
                                border: Border.all(
                                  color: Colors.black.withValues(alpha: 0.72),
                                  width: 1.0,
                                ),
                              ),
                              child: SpectrumBar(
                                axis: Axis.horizontal,
                                filterCurve: _currentCurveB,
                                height: 16,
                              ),
                            )),
                ),
              ],
              if (_isDual) ...[
                const SizedBox(height: 6),
                Padding(
                  padding: EdgeInsets.only(left: outerPad + visibleLeft, right: outerPad + pad),
                  child: SizedBox(
                    width: visibleWidth,
                    child: Row(
                      crossAxisAlignment: CrossAxisAlignment.center,
                      children: [
                        _OverlaySnapToggleButton(
                          key: FloatingCurveOverlay.snapToggleKey,
                          label: l10n.curveSnapLabel,
                          enabled: _snapEnabled,
                          onTap: () => setState(() => _snapEnabled = !_snapEnabled),
                        ),
                        Expanded(
                          child: Center(
                            child: Row(
                              mainAxisSize: MainAxisSize.min,
                              crossAxisAlignment: CrossAxisAlignment.center,
                              children: [
                                _CircularFluorescentLampToggle(
                                  key: FloatingCurveOverlay.overlayToggleAKey,
                                  tooltip: l10n.curveAShort,
                                  enabled: _curveAEnabled,
                                  onTap: () => _toggleBranchEnabled(CurveBranch.a),
                                ),
                                const SizedBox(width: 6),
                                _FluorescentBranchSwitch(
                                  key: FloatingCurveOverlay.branchSwitchKey,
                                  activeBranch: _activeBranch,
                                  curveAEnabled: _curveAEnabled,
                                  curveBEnabled: _curveBEnabled,
                                  onToggle: () {
                                    if (!_curveAEnabled || !_curveBEnabled) return;
                                    setState(() {
                                      _activeBranch = _activeBranch == CurveBranch.a
                                          ? CurveBranch.b
                                          : CurveBranch.a;
                                      _activeIdx = null;
                                      _snappedNormX = null;
                                    });
                                  },
                                ),
                                const SizedBox(width: 6),
                                _CircularFluorescentLampToggle(
                                  key: FloatingCurveOverlay.overlayToggleBKey,
                                  tooltip: l10n.curveBShort,
                                  enabled: _curveBEnabled,
                                  onTap: () => _toggleBranchEnabled(CurveBranch.b),
                                ),
                              ],
                            ),
                          ),
                        ),
                        if (visibleWidth >= 232.0) const SizedBox(width: 36),
                      ],
                    ),
                  ),
                ),
                if (!widget.dualBothExposureCurves) ...[
                  const SizedBox(height: 6),
                  Padding(
                    padding: EdgeInsets.only(
                      left: outerPad + visibleLeft - sliderHitPad,
                      right: outerPad + pad - sliderHitPad,
                    ),
                    child: SizedBox(
                      width: visibleWidth + sliderHitPad * 2,
                      child: TactileRulerSlider(
                        key: FloatingCurveOverlay.outputSoftnessSliderKey,
                        label: l10n.outputSoftness,
                        value: _outputSoftness,
                        min: 0.0,
                        max: 1.0,
                        defaultValue: widget.defaultOutputSoftness,
                        horizontalPadding: sliderHitPad,
                        showHeader: false,
                        onChanged: (v) {
                          setState(() => _outputSoftness = v);
                          widget.onOutputSoftnessChanged?.call(v);
                        },
                        onChangeEnd: (v) {
                          setState(() => _outputSoftness = v);
                          widget.onOutputSoftnessChanged?.call(v);
                        },
                      ),
                    ),
                  ),
                ],
                if (widget.extraBottomControls != null) ...[
                  const SizedBox(height: 8),
                  Padding(
                    padding: EdgeInsets.only(
                      left: outerPad + visibleLeft - sliderHitPad,
                      right: outerPad + pad - sliderHitPad,
                    ),
                    child: SizedBox(
                      width: visibleWidth + sliderHitPad * 2,
                      child: widget.extraBottomControls!(context),
                    ),
                  ),
                ],
              ] else if (hasLeftSoftnessSlider) ...[
                Padding(
                  padding: EdgeInsets.only(
                    left: outerPad + visibleLeft - sliderHitPad,
                    right: outerPad + pad - sliderHitPad,
                  ),
                  child: SizedBox(
                    width: visibleWidth + sliderHitPad * 2,
                    child: TactileRulerSlider(
                      key: FloatingCurveOverlay.outputSoftnessSliderKey,
                      label: l10n.outputSoftness,
                      value: _outputSoftness,
                      min: 0.0,
                      max: 1.0,
                      defaultValue: widget.defaultOutputSoftness,
                      horizontalPadding: sliderHitPad,
                      showHeader: false,
                      onChanged: (v) {
                        setState(() => _outputSoftness = v);
                        widget.onOutputSoftnessChanged?.call(v);
                      },
                      onChangeEnd: (v) {
                        setState(() => _outputSoftness = v);
                        widget.onOutputSoftnessChanged?.call(v);
                      },
                    ),
                  ),
                ),
              ] else if (hasDynamicRangeSlider) ...[
                Padding(
                  padding: EdgeInsets.only(left: outerPad + visibleLeft, right: outerPad + pad),
                  child: SizedBox(
                    width: visibleWidth,
                    child: Row(
                      children: [
                        Expanded(
                          child: Text(
                            l10n.dynamicRangeStops,
                            style: theme.textTheme.bodySmall?.copyWith(
                              fontSize: 12,
                              color: Colors.white,
                              fontWeight: FontWeight.w500,
                              shadows: haloShadows,
                            ),
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                        Text(
                          '${_dynamicRangeStops.toStringAsFixed(1)} EV',
                          style: theme.textTheme.bodySmall?.copyWith(
                            fontSize: 12,
                            color: Colors.white,
                            fontFeatures: const [FontFeature.tabularFigures()],
                            shadows: haloShadows,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
                const SizedBox(height: 2),
                Padding(
                  padding: EdgeInsets.only(
                    left: outerPad + visibleLeft - sliderHitPad,
                    right: outerPad + pad - sliderHitPad,
                  ),
                  child: SizedBox(
                    width: visibleWidth + sliderHitPad * 2,
                    child: TactileRulerSlider(
                      key: FloatingCurveOverlay.dynamicRangeSliderKey,
                      label: l10n.dynamicRangeStops,
                      value: _dynamicRangeStops,
                      min: 3.0,
                      max: 32.0,
                      defaultValue: widget.defaultDynamicRangeStops,
                      precision: 1,
                      suffix: ' EV',
                      horizontalPadding: sliderHitPad,
                      showHeader: false,
                      onChanged: (v) {
                        setState(() => _dynamicRangeStops = v);
                        widget.onDynamicRangeStopsChanged?.call(v);
                      },
                      onChangeEnd: (v) {
                        setState(() => _dynamicRangeStops = v);
                        widget.onDynamicRangeStopsChanged?.call(v);
                      },
                    ),
                  ),
                ),
              ],
              const SizedBox(height: 8),
              Padding(
                padding: EdgeInsets.only(left: outerPad + visibleLeft, right: outerPad + pad),
                child: SizedBox(
                  width: visibleWidth,
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.center,
                    children: [
                      if (_isDual || hasLeftBar) ...[
                        Expanded(
                          child: GestureDetector(
                            behavior: HitTestBehavior.opaque,
                            onDoubleTap: () {
                              HapticFeedback.selectionClick();
                              setState(() => _outputSoftness = widget.defaultOutputSoftness);
                              widget.onOutputSoftnessChanged?.call(widget.defaultOutputSoftness);
                            },
                            child: Text.rich(
                              TextSpan(
                                children: [
                                  TextSpan(text: '${l10n.outputSoftness}  '),
                                  TextSpan(
                                    text: _outputSoftness.toStringAsFixed(2),
                                    style: const TextStyle(
                                      fontFeatures: [FontFeature.tabularFigures()],
                                    ),
                                  ),
                                ],
                              ),
                              style: theme.textTheme.bodySmall?.copyWith(
                                fontSize: 12,
                                color: Colors.white,
                                shadows: haloShadows,
                              ),
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        ),
                        const SizedBox(width: 8),
                      ] else
                        const Spacer(),
                      OutlinedButton(
                        style: OutlinedButton.styleFrom(
                          foregroundColor: Colors.white,
                          side: BorderSide(
                            color: Colors.white.withValues(alpha: 0.80),
                            width: 1.2,
                          ),
                        ),
                        onPressed: widget.onCancel,
                        child: Text(
                          l10n.curveCancel,
                          style: const TextStyle(shadows: haloShadows),
                        ),
                      ),
                      const SizedBox(width: 10),
                      FilledButton(
                        onPressed: () {
                          if (_activePointer != null) {
                            _finishDrag();
                          }
                          if (_isDual) {
                            widget.onDualConfirm?.call(_currentCurveA, _currentCurveB);
                          } else {
                            widget.onConfirm(_currentCurveB);
                          }
                        },
                        child: Text(l10n.curveConfirm),
                      ),
                    ],
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _OverlaySnapToggleButton extends StatelessWidget {
  const _OverlaySnapToggleButton({
    super.key,
    required this.label,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final iconColor = enabled ? Colors.white : const Color(0xFF888888);
    return Tooltip(
      message: label,
      child: InkWell(
        borderRadius: BorderRadius.circular(9),
        onTap: onTap,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 140),
          width: 36,
          height: 36,
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: enabled
                ? Colors.white.withValues(alpha: 0.16)
                : const Color(0xFF1E1E1E).withValues(alpha: 0.85),
            borderRadius: BorderRadius.circular(9),
            border: Border.all(
              color: enabled
                  ? Colors.white.withValues(alpha: 0.82)
                  : const Color(0xFF555555),
              width: enabled ? 1.25 : 0.9,
            ),
          ),
          child: SizedBox(
            width: 18,
            height: 18,
            child: CustomPaint(
              painter: _MagnetIconPainter(color: iconColor),
            ),
          ),
        ),
      ),
    );
  }
}

/// Custom vector horseshoe magnet glyph without external asset dependencies.
class _MagnetIconPainter extends CustomPainter {
  const _MagnetIconPainter({required this.color});
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width;
    final h = size.height;
    final stroke = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = 2.2
      ..strokeCap = StrokeCap.butt
      ..strokeJoin = StrokeJoin.round;

    final leftX = w * 0.24;
    final rightX = w * 0.76;
    final topY = h * 0.16;
    final straightBottom = h * 0.56;
    final r = (rightX - leftX) * 0.5;

    final path = Path()
      ..moveTo(leftX, topY)
      ..lineTo(leftX, straightBottom)
      ..arcToPoint(
        Offset(rightX, straightBottom),
        radius: Radius.circular(r),
        clockwise: false,
      )
      ..lineTo(rightX, topY);
    canvas.drawPath(path, stroke);

    // Pole tip separation lines
    final polePaint = Paint()
      ..color = color.withValues(alpha: 0.90)
      ..strokeWidth = 1.6;
    final poleY = h * 0.30;
    canvas.drawLine(Offset(leftX - 1.6, poleY), Offset(leftX + 1.6, poleY), polePaint);
    canvas.drawLine(Offset(rightX - 1.6, poleY), Offset(rightX + 1.6, poleY), polePaint);
  }

  @override
  bool shouldRepaint(covariant _MagnetIconPainter oldDelegate) =>
      oldDelegate.color != color;
}

/// Circular fluorescent green lamp flanking the dual A/B branch switcher.
class _CircularFluorescentLampToggle extends StatelessWidget {
  const _CircularFluorescentLampToggle({
    super.key,
    required this.tooltip,
    required this.enabled,
    required this.onTap,
  });

  final String tooltip;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    const fg = CurvePreviewButton.fluorescentGreen;
    return Tooltip(
      message: tooltip,
      child: SizedBox(
        width: 36,
        height: 36,
        child: InkWell(
          customBorder: const CircleBorder(),
          onTap: onTap,
          child: Center(
            child: AnimatedContainer(
              duration: const Duration(milliseconds: 160),
              width: 20,
              height: 20,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: enabled
                    ? fg.withValues(alpha: 0.18)
                    : const Color(0xFF181818),
                border: Border.all(
                  color: enabled ? fg : const Color(0xFF4A4A4A),
                  width: enabled ? 1.4 : 1.0,
                ),
              ),
              child: Stack(
                alignment: Alignment.center,
                clipBehavior: Clip.none,
                children: [
                  if (enabled)
                    Positioned(
                      left: -7,
                      top: -7,
                      right: -7,
                      bottom: -7,
                      child: GlowPillAsset(color: fg.withValues(alpha: 0.58)),
                    ),
                  if (enabled)
                    GlowRadialAsset(size: 20, color: fg.withValues(alpha: 0.85)),
                  Container(
                    width: 9,
                    height: 9,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: enabled ? fg : const Color(0xFF3E3E3E),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Unified 72x36 fluorescent dual-square A/B branch switch: clicking anywhere on
/// the merged control toggles between Curve A and Curve B when both are enabled,
/// while dimming and locking whichever side's lamp switch is turned off.
class _FluorescentBranchSwitch extends StatelessWidget {
  const _FluorescentBranchSwitch({
    super.key,
    required this.activeBranch,
    required this.curveAEnabled,
    required this.curveBEnabled,
    required this.onToggle,
  });

  final CurveBranch activeBranch;
  final bool curveAEnabled;
  final bool curveBEnabled;
  final VoidCallback onToggle;

  @override
  Widget build(BuildContext context) {
    const fg = CurvePreviewButton.fluorescentGreen;
    final canSwitch = curveAEnabled && curveBEnabled;
    final isA = activeBranch == CurveBranch.a;
    final activeLit = isA ? curveAEnabled : curveBEnabled;

    Widget buildBaseHalf({
      required String label,
      required bool enabled,
      required BorderRadius borderRadius,
    }) {
      return Container(
        width: 36,
        height: 36,
        alignment: Alignment.center,
        decoration: BoxDecoration(
          color: enabled ? const Color(0xFF222222) : const Color(0xFF141414),
          borderRadius: borderRadius,
          border: Border.all(
            color: enabled ? const Color(0xFF4A4A4A) : const Color(0xFF2E2E2E),
            width: 1.0,
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 13,
            fontWeight: FontWeight.w700,
            color: enabled ? const Color(0xFF9E9E9E) : const Color(0xFF4D4D4D),
          ),
        ),
      );
    }

    return SizedBox(
      width: 72,
      height: 36,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: canSwitch ? onToggle : null,
        child: Stack(
          clipBehavior: Clip.none,
          children: [
            Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                buildBaseHalf(
                  label: 'A',
                  enabled: curveAEnabled,
                  borderRadius: const BorderRadius.horizontal(
                    left: Radius.circular(9),
                  ),
                ),
                buildBaseHalf(
                  label: 'B',
                  enabled: curveBEnabled,
                  borderRadius: const BorderRadius.horizontal(
                    right: Radius.circular(9),
                  ),
                ),
              ],
            ),
            if (activeLit)
              Positioned(
                left: isA ? 0 : 36,
                top: 0,
                width: 36,
                height: 36,
                child: AnimatedContainer(
                  duration: const Duration(milliseconds: 160),
                  alignment: Alignment.center,
                  decoration: BoxDecoration(
                    color: fg.withValues(alpha: 0.20),
                    borderRadius: isA
                        ? const BorderRadius.horizontal(left: Radius.circular(9))
                        : const BorderRadius.horizontal(right: Radius.circular(9)),
                    border: Border.all(
                      color: fg,
                      width: 1.35,
                    ),
                  ),
                  child: Stack(
                    alignment: Alignment.center,
                    clipBehavior: Clip.none,
                    children: [
                      Positioned(
                        left: -7,
                        top: -7,
                        right: -7,
                        bottom: -7,
                        child: GlowPillAsset(color: fg.withValues(alpha: 0.52)),
                      ),
                      Text(
                        isA ? 'A' : 'B',
                        style: const TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w800,
                          color: fg,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _CurveCanvasPainter extends CustomPainter {
  const _CurveCanvasPainter({
    required this.curve,
    this.curveA,
    this.isDualABMode = false,
    this.dualBothExposureCurves = false,
    this.activeBranch = CurveBranch.b,
    this.activeEditable = true,
    required this.axisKind,
    required this.xMin,
    required this.xMax,
    required this.yMin,
    required this.yMax,
    required this.mode,
    required this.activeIdx,
    this.snappedNormX,
    required this.accent,
    this.textureYGradientColors,
  });

  final Curve1D curve;
  final Curve1D? curveA;
  final bool isDualABMode;
  final bool dualBothExposureCurves;
  final CurveBranch activeBranch;
  final bool activeEditable;
  final CurveAxisKind axisKind;
  final double xMin;
  final double xMax;
  final double yMin;
  final double yMax;
  final CurveExtrapolation mode;
  final int? activeIdx;
  final double? snappedNormX;
  final Color accent;
  final List<Color>? textureYGradientColors;

  @override
  void paint(Canvas canvas, Size size) {
    final gridShadowPaint = Paint()
      ..color = Colors.black.withValues(alpha: 0.48)
      ..strokeWidth = 2.2;
    final gridPaint = Paint()
      ..color = Colors.white.withValues(alpha: 0.62)
      ..strokeWidth = 0.85;

    // 4x4 grid with dark halo + crisp light stroke for visibility over any photo
    for (var i = 0; i <= 4; i++) {
      final x = size.width * (i / 4.0);
      final y = size.height * (i / 4.0);
      canvas.drawLine(Offset(x, 0), Offset(x, size.height), gridShadowPaint);
      canvas.drawLine(Offset(0, y), Offset(size.width, y), gridShadowPaint);
      canvas.drawLine(Offset(x, 0), Offset(x, size.height), gridPaint);
      canvas.drawLine(Offset(0, y), Offset(size.width, y), gridPaint);
    }

    // Diagonal identity reference for exposure-to-exposure or dual A/B curves
    if (isDualABMode || axisKind == CurveAxisKind.exposureToExposure || axisKind == CurveAxisKind.rawEngineerEnergy32) {
      canvas.drawLine(
        Offset(0, size.height),
        Offset(size.width, 0),
        Paint()
          ..color = Colors.black.withValues(alpha: 0.52)
          ..strokeWidth = 2.4,
      );
      canvas.drawLine(
        Offset(0, size.height),
        Offset(size.width, 0),
        Paint()
          ..color = Colors.white.withValues(alpha: 0.82)
          ..strokeWidth = 1.0,
      );
    }

    if (isDualABMode && curveA != null) {
      void paintCurveB() {
        if (dualBothExposureCurves) {
          _paintMonoCurve(canvas, size, curve, -6.0, 6.0, CurveExtrapolation.tangent);
        } else {
          _paintSpectralCurve(canvas, size, curve);
        }
      }
      final bYMin = dualBothExposureCurves ? -6.0 : 0.0;
      final bYMax = dualBothExposureCurves ? 6.0 : 1.0;
      final bSpec = !dualBothExposureCurves;
      if (!activeEditable) {
        _paintWhiteCurveA(canvas, size, curveA!);
        _paintPoints(canvas, size, curveA!.points, -6.0, 6.0, isSpectral: false, dimAll: true);
        paintCurveB();
        _paintPoints(canvas, size, curve.points, bYMin, bYMax, isSpectral: bSpec, dimAll: true);
      } else if (activeBranch == CurveBranch.a) {
        paintCurveB();
        _paintPoints(canvas, size, curve.points, bYMin, bYMax, isSpectral: bSpec, dimAll: true);
        _paintSnapGuide(canvas, size);
        _paintWhiteCurveA(canvas, size, curveA!);
        _paintPoints(canvas, size, curveA!.points, -6.0, 6.0, isSpectral: false, dimAll: false);
      } else {
        _paintWhiteCurveA(canvas, size, curveA!);
        _paintPoints(canvas, size, curveA!.points, -6.0, 6.0, isSpectral: false, dimAll: true);
        _paintSnapGuide(canvas, size);
        paintCurveB();
        _paintPoints(canvas, size, curve.points, bYMin, bYMax, isSpectral: bSpec, dimAll: false);
      }
      return;
    }

    if (axisKind == CurveAxisKind.textureActivation) {
      // Crisp neutral y = 1.0 horizontal reference line
      final midY = size.height * 0.5;
      canvas.drawLine(
        Offset(0, midY),
        Offset(size.width, midY),
        Paint()
          ..color = Colors.black.withValues(alpha: 0.55)
          ..strokeWidth = 2.6,
      );
      canvas.drawLine(
        Offset(0, midY),
        Offset(size.width, midY),
        Paint()
          ..color = Colors.white.withValues(alpha: 0.85)
          ..strokeWidth = 1.15,
      );
      _paintTextureCurve(canvas, size, curve);
    } else if (axisKind == CurveAxisKind.exposureToVisibleColor) {
      _paintSpectralCurve(canvas, size, curve);
    } else {
      _paintMonoCurve(canvas, size, curve, yMin, yMax, mode);
    }
    _paintPoints(
      canvas,
      size,
      curve.points,
      yMin,
      yMax,
      isSpectral: axisKind == CurveAxisKind.exposureToVisibleColor,
      dimAll: false,
    );
  }

  void _paintSnapGuide(Canvas canvas, Size size) {
    final nx = snappedNormX;
    if (nx == null) return;
    final sx = nx * size.width;
    final shadowPaint = Paint()
      ..color = Colors.black.withValues(alpha: 0.65)
      ..strokeWidth = 3.0;
    final dashPaint = Paint()
      ..color = Colors.white
      ..strokeWidth = 1.4;
    const dashLen = 5.0;
    const gapLen = 4.0;
    for (var y = 0.0; y < size.height; y += dashLen + gapLen) {
      final yEnd = math.min(y + dashLen, size.height);
      canvas.drawLine(Offset(sx, y), Offset(sx, yEnd), shadowPaint);
      canvas.drawLine(Offset(sx, y), Offset(sx, yEnd), dashPaint);
    }
  }

  void _paintTextureCurve(Canvas canvas, Size size, Curve1D target) {
    const samples = 140;
    Offset? prev;
    final shadowPaint = Paint()
      ..color = Colors.black.withValues(alpha: 0.65)
      ..strokeWidth = 4.6
      ..strokeCap = StrokeCap.round;
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final y = evaluateCurvePchip(target, nx, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 2.0);
      final ny = (y / 2.0).clamp(0.0, 1.0);
      final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
      if (prev != null) {
        final midNy = (1.0 - (prev.dy + pt.dy) * 0.5 / size.height).clamp(0.0, 1.0);
        final segColor = (midNy - 0.5).abs() < 0.03
            ? Colors.white
            : Color.lerp(
                Colors.white,
                sampleTextureYColor(textureYGradientColors, midNy, fallbackAccent: accent),
                0.82,
              )!;
        canvas.drawLine(prev, pt, shadowPaint);
        canvas.drawLine(
          prev,
          pt,
          Paint()
            ..color = segColor
            ..strokeWidth = 2.6
            ..strokeCap = StrokeCap.round,
        );
      }
      prev = pt;
    }
  }

  void _paintSpectralCurve(Canvas canvas, Size size, Curve1D target) {
    const samples = 140;
    Offset? prev;
    final shadowPaint = Paint()
      ..color = Colors.black.withValues(alpha: 0.60)
      ..strokeWidth = 4.6
      ..strokeCap = StrokeCap.round;
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final x = xMin + nx * (xMax - xMin);
      final y = evaluateCurvePchip(target, x, CurveExtrapolation.horizontalClamp, minY: 0.0, maxY: 1.0);
      final ny = y.clamp(0.0, 1.0);
      final pt = Offset(nx * size.width, (1.0 - ny) * size.height);
      if (prev != null) {
        canvas.drawLine(prev, pt, shadowPaint);
        canvas.drawLine(
          prev,
          pt,
          Paint()
            ..color = hueNormToColor(ny)
            ..strokeWidth = 2.6
            ..strokeCap = StrokeCap.round,
        );
      }
      prev = pt;
    }
  }

  void _paintWhiteCurveA(Canvas canvas, Size size, Curve1D target) {
    const samples = 140;
    final path = Path();
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final x = xMin + nx * (xMax - xMin);
      final y = evaluateCurvePchip(target, x, CurveExtrapolation.tangent, minY: -6.0, maxY: 6.0);
      final ny = ((y + 6.0) / 12.0).clamp(0.0, 1.0);
      final px = nx * size.width;
      final py = (1.0 - ny) * size.height;
      if (i == 0) {
        path.moveTo(px, py);
      } else {
        path.lineTo(px, py);
      }
    }
    canvas.drawPath(
      path,
      Paint()
        ..color = Colors.black.withValues(alpha: 0.62)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 4.4
        ..strokeCap = StrokeCap.round,
    );
    canvas.drawPath(
      path,
      Paint()
        ..color = Colors.white
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2.3
        ..strokeCap = StrokeCap.round,
    );
  }

  void _paintMonoCurve(
    Canvas canvas,
    Size size,
    Curve1D target,
    double cYMin,
    double cYMax,
    CurveExtrapolation cMode,
  ) {
    const samples = 140;
    final path = Path();
    for (var i = 0; i <= samples; i++) {
      final nx = i / samples;
      final x = xMin + nx * (xMax - xMin);
      final y = evaluateCurvePchip(target, x, cMode, minY: cYMin, maxY: cYMax);
      final ny = ((y - cYMin) / (cYMax - cYMin)).clamp(0.0, 1.0);
      final px = nx * size.width;
      final py = (1.0 - ny) * size.height;
      if (i == 0) {
        path.moveTo(px, py);
      } else {
        path.lineTo(px, py);
      }
    }
    canvas.drawPath(
      path,
      Paint()
        ..color = Colors.black.withValues(alpha: 0.60)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 4.4
        ..strokeCap = StrokeCap.round,
    );
    canvas.drawPath(
      path,
      Paint()
        ..color = Color.lerp(accent, Colors.white, 0.35)!
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2.2
        ..strokeCap = StrokeCap.round,
    );
  }

  void _paintPoints(
    Canvas canvas,
    Size size,
    List<CurvePoint> points,
    double pYMin,
    double pYMax, {
    required bool isSpectral,
    required bool dimAll,
  }) {
    final alphaScale = dimAll ? 0.30 : 1.0;
    for (var i = 0; i < points.length; i++) {
      final pt = points[i];
      final nx = ((pt.x - xMin) / (xMax - xMin)).clamp(0.0, 1.0);
      final ny = ((pt.y - pYMin) / (pYMax - pYMin)).clamp(0.0, 1.0);
      final center = Offset(nx * size.width, (1.0 - ny) * size.height);
      final isSel = !dimAll && i == activeIdx;
      final dotColor = isSpectral
          ? hueNormToColor(pt.y)
          : (isDualABMode ? Colors.white : Color.lerp(accent, Colors.white, 0.25)!);

      canvas.drawCircle(
        center,
        isSel ? 9.5 : (dimAll ? 6.4 : 7.8),
        Paint()..color = Colors.black.withValues(alpha: 0.78 * alphaScale),
      );
      canvas.drawCircle(
        center,
        isSel ? 7.2 : (dimAll ? 4.8 : 5.8),
        Paint()..color = (isSel ? Colors.white : dotColor).withValues(alpha: alphaScale),
      );
      canvas.drawCircle(
        center,
        isSel ? 4.2 : (dimAll ? 2.4 : 3.0),
        Paint()..color = (isSel ? dotColor : Colors.white).withValues(alpha: alphaScale),
      );
    }
  }

  @override
  bool shouldRepaint(covariant _CurveCanvasPainter oldDelegate) => true;
}


class _SensitivitySpectrumStrip extends StatelessWidget {
  const _SensitivitySpectrumStrip({
    required this.width,
    required this.centerNm,
    required this.leftHalfNm,
    required this.rightHalfNm,
    required this.softness,
  });

  final double width;
  final double centerNm;
  final double leftHalfNm;
  final double rightHalfNm;
  final double softness;

  @override
  Widget build(BuildContext context) {
    final s = softness.clamp(0.0, 1.0);
    final lo = (centerNm - leftHalfNm * (1.0 + s)).clamp(380.0, 780.0).toDouble();
    final hi = (centerNm + rightHalfNm * (1.0 + s)).clamp(380.0, 780.0).toDouble();
    const labelStyle = TextStyle(
      fontSize: 10.0,
      fontWeight: FontWeight.w600,
      color: Colors.white,
      shadows: [Shadow(color: Color(0xD9000000), blurRadius: 4, offset: Offset(0, 1))],
    );
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Container(
          width: width,
          height: 16,
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(5),
            color: const Color(0xFF101010),
            border: Border.all(
              color: Colors.black.withValues(alpha: 0.72),
              width: 1.0,
            ),
          ),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(4),
            child: CustomPaint(
              size: Size(width, 16),
              painter: _SensitivitySpectrumStripPainter(
                loNm: lo,
                hiNm: hi,
                centerNm: centerNm,
                leftHalfNm: leftHalfNm,
                rightHalfNm: rightHalfNm,
                softness: s,
              ),
            ),
          ),
        ),
        const SizedBox(height: 3),
        Row(
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: [
            Text('${lo.round()} nm', style: labelStyle),
            Text('${centerNm.round()} nm', style: labelStyle.copyWith(color: Colors.white70)),
            Text('${hi.round()} nm', style: labelStyle),
          ],
        ),
      ],
    );
  }
}

class _SensitivitySpectrumStripPainter extends CustomPainter {
  const _SensitivitySpectrumStripPainter({
    required this.loNm,
    required this.hiNm,
    required this.centerNm,
    required this.leftHalfNm,
    required this.rightHalfNm,
    required this.softness,
  });

  final double loNm;
  final double hiNm;
  final double centerNm;
  final double leftHalfNm;
  final double rightHalfNm;
  final double softness;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    const steps = 48;
    final colors = <Color>[];
    final stops = <double>[];
    final span = math.max(hiNm - loNm, 1.0);
    for (var i = 0; i <= steps; i++) {
      final t = i / steps;
      final nm = loNm + t * span;
      final w = tukeyWindowAsym(nm, centerNm, leftHalfNm, rightHalfNm, softness).clamp(0.0, 1.0);
      final baseCol = wavelengthToColor(nm);
      // Visualize softness feathering smoothly over dark track while keeping edges readable
      final visAlpha = (0.18 + 0.82 * w).clamp(0.0, 1.0);
      colors.add(baseCol.withValues(alpha: visAlpha));
      stops.add(t);
    }
    canvas.drawRect(
      rect,
      Paint()
        ..shader = LinearGradient(colors: colors, stops: stops).createShader(rect),
    );
  }

  @override
  bool shouldRepaint(covariant _SensitivitySpectrumStripPainter oldDelegate) =>
      oldDelegate.loNm != loNm ||
      oldDelegate.hiNm != hiNm ||
      oldDelegate.centerNm != centerNm ||
      oldDelegate.leftHalfNm != leftHalfNm ||
      oldDelegate.rightHalfNm != rightHalfNm ||
      oldDelegate.softness != softness;
}

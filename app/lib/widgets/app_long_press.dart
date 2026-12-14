import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';

/// App-wide unified long-press trigger duration (300 ms across touch & mouse).
const Duration kAppLongPressDuration = Duration(milliseconds: 300);

/// Unified gesture detector that triggers long-press after `kAppLongPressDuration` (300 ms)
/// on touch/primary pointer AND triggers immediately when holding the secondary (right) mouse
/// button independently (when primary button is not pressed).
class AppLongPressDetector extends StatefulWidget {
  const AppLongPressDetector({
    super.key,
    required this.child,
    this.onTap,
    this.onLongPress,
    this.onLongPressStart,
    this.onLongPressMoveUpdate,
    this.onLongPressEnd,
    this.onLongPressCancel,
    this.enableRightClickHold = true,
    this.enabled = true,
    this.behavior = HitTestBehavior.opaque,
  });

  final Widget child;
  final VoidCallback? onTap;
  final VoidCallback? onLongPress;
  final ValueChanged<Offset>? onLongPressStart;
  final ValueChanged<Offset>? onLongPressMoveUpdate;
  final VoidCallback? onLongPressEnd;
  final VoidCallback? onLongPressCancel;
  final bool enableRightClickHold;
  final bool enabled;
  final HitTestBehavior behavior;

  @override
  State<AppLongPressDetector> createState() => _AppLongPressDetectorState();
}

class _AppLongPressDetectorState extends State<AppLongPressDetector> {
  int? _secondaryPointerId;

  bool get _hasLongPressHandler =>
      widget.onLongPress != null ||
      widget.onLongPressStart != null ||
      widget.onLongPressMoveUpdate != null ||
      widget.onLongPressEnd != null ||
      widget.onLongPressCancel != null;

  void _endSecondaryHold({required bool cancelled}) {
    if (_secondaryPointerId == null) return;
    _secondaryPointerId = null;
    if (cancelled) {
      if (widget.onLongPressCancel != null) {
        widget.onLongPressCancel!();
      } else {
        widget.onLongPressEnd?.call();
      }
    } else {
      widget.onLongPressEnd?.call();
    }
  }

  @override
  Widget build(BuildContext context) {
    final gestures = <Type, GestureRecognizerFactory>{};
    if (widget.enabled && widget.onTap != null) {
      gestures[TapGestureRecognizer] = GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
        () => TapGestureRecognizer(debugOwner: this),
        (r) => r.onTap = widget.onTap,
      );
    }
    if (widget.enabled && _hasLongPressHandler) {
      gestures[LongPressGestureRecognizer] =
          GestureRecognizerFactoryWithHandlers<LongPressGestureRecognizer>(
        () => LongPressGestureRecognizer(
          duration: kAppLongPressDuration,
          debugOwner: this,
        ),
        (r) {
          r.onLongPressStart = (d) {
            widget.onLongPressStart?.call(d.localPosition);
            widget.onLongPress?.call();
          };
          r.onLongPressMoveUpdate =
              (d) => widget.onLongPressMoveUpdate?.call(d.globalPosition);
          r.onLongPressEnd = (_) => widget.onLongPressEnd?.call();
          r.onLongPressCancel = () => widget.onLongPressCancel?.call();
        },
      );
    }

    return Listener(
      behavior: HitTestBehavior.translucent,
      onPointerDown: (e) {
        if (!widget.enabled || !widget.enableRightClickHold || !_hasLongPressHandler) {
          return;
        }
        if ((e.buttons & kSecondaryMouseButton) != 0 &&
            (e.buttons & kPrimaryMouseButton) == 0 &&
            _secondaryPointerId == null) {
          _secondaryPointerId = e.pointer;
          widget.onLongPressStart?.call(e.localPosition);
          widget.onLongPress?.call();
          widget.onLongPressMoveUpdate?.call(e.position);
        }
      },
      onPointerMove: (e) {
        if (e.pointer == _secondaryPointerId) {
          widget.onLongPressMoveUpdate?.call(e.position);
        }
      },
      onPointerUp: (e) {
        if (e.pointer == _secondaryPointerId) {
          _endSecondaryHold(cancelled: false);
        }
      },
      onPointerCancel: (e) {
        if (e.pointer == _secondaryPointerId) {
          _endSecondaryHold(cancelled: true);
        }
      },
      child: RawGestureDetector(
        behavior: widget.behavior,
        gestures: gestures,
        child: widget.child,
      ),
    );
  }
}

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';

/// Tracks global pointer events while a left-button drag is active on desktop so pressing
/// the right mouse button (`kSecondaryMouseButton`) anywhere immediately cancels the drag,
/// even if the cursor has moved outside the originating widget bounds.
class SecondaryClickDragCancelGuard {
  VoidCallback? _onCancel;
  bool _armed = false;

  bool get isArmed => _armed;

  void arm(VoidCallback onCancel) {
    disarm();
    _onCancel = onCancel;
    _armed = true;
    GestureBinding.instance.pointerRouter.addGlobalRoute(_handlePointerEvent);
  }

  void disarm() {
    if (_armed) {
      GestureBinding.instance.pointerRouter.removeGlobalRoute(_handlePointerEvent);
      _armed = false;
    }
    _onCancel = null;
  }

  void dispose() => disarm();

  void _handlePointerEvent(PointerEvent event) {
    if (!_armed) return;
    if ((event is PointerDownEvent || event is PointerMoveEvent) &&
        (event.buttons & kSecondaryMouseButton) != 0) {
      final cb = _onCancel;
      disarm();
      cb?.call();
    }
  }
}

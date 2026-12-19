import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

/// Compact icon-only action button that requires two taps to execute destructive actions:
/// - 1st tap: pulses border/background for 3.5s
/// - 2nd tap while armed: invokes [onConfirmed]
class TwoTapConfirmIconButton extends StatefulWidget {
  const TwoTapConfirmIconButton({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.armedTooltip,
    required this.onConfirmed,
    this.armedIcon,
    this.enabled = true,
    this.resetToken = 0,
    this.warnColor = const Color(0xFFE5534B),
    this.size = 34,
    this.iconSize = 18,
    this.borderRadius = 8,
    this.backgroundColor,
    this.borderColor,
    this.iconColor,
    this.matchOutlinedButton = false,
  });

  final IconData icon;
  final IconData? armedIcon;
  final String tooltip;
  final String armedTooltip;
  final VoidCallback onConfirmed;
  final bool enabled;
  final int resetToken;
  final Color warnColor;
  final double size;
  final double iconSize;
  final double borderRadius;
  final Color? backgroundColor;
  final Color? borderColor;
  final Color? iconColor;
  final bool matchOutlinedButton;

  @override
  State<TwoTapConfirmIconButton> createState() => _TwoTapConfirmIconButtonState();
}

class _TwoTapConfirmIconButtonState extends State<TwoTapConfirmIconButton>
    with SingleTickerProviderStateMixin {
  bool _armed = false;
  Timer? _timer;
  late final AnimationController _pulseCtrl = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 380),
  );

  @override
  void didUpdateWidget(covariant TwoTapConfirmIconButton oldWidget) {
    super.didUpdateWidget(oldWidget);
    if ((!widget.enabled || oldWidget.resetToken != widget.resetToken) && _armed) {
      _disarm();
    }
  }

  @override
  void dispose() {
    _timer?.cancel();
    _pulseCtrl.dispose();
    super.dispose();
  }

  void _disarm() {
    _timer?.cancel();
    _timer = null;
    _pulseCtrl.stop();
    _pulseCtrl.value = 0.0;
    if (mounted) {
      setState(() => _armed = false);
    }
  }

  void _handleTap() {
    if (!widget.enabled) return;
    if (!_armed) {
      HapticFeedback.selectionClick();
      setState(() => _armed = true);
      _pulseCtrl.repeat(reverse: true);
      _timer?.cancel();
      _timer = Timer(const Duration(milliseconds: 3500), _disarm);
      return;
    }
    _disarm();
    widget.onConfirmed();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return AnimatedBuilder(
      animation: _pulseCtrl,
      builder: (context, _) {
        final t = _armed ? _pulseCtrl.value : 0.0;
        final borderColor = !widget.enabled
            ? (widget.borderColor?.withValues(alpha: 0.45) ?? theme.disabledColor.withValues(alpha: 0.28))
            : _armed
                ? widget.warnColor.withValues(alpha: 0.50 + 0.50 * t)
                : (widget.borderColor ?? theme.dividerColor.withValues(alpha: 0.85));
        final bgColor = _armed
            ? widget.warnColor.withValues(alpha: 0.14 + 0.22 * t)
            : (widget.backgroundColor ?? Colors.transparent);
        final fgColor = !widget.enabled
            ? theme.disabledColor
            : _armed
                ? widget.warnColor
                : (widget.iconColor ?? theme.iconTheme.color);

        if (widget.matchOutlinedButton) {
          return Tooltip(
            message: _armed ? widget.armedTooltip : widget.tooltip,
            child: OutlinedButton(
              onPressed: widget.enabled ? _handleTap : null,
              style: OutlinedButton.styleFrom(
                minimumSize: const Size(34, 32),
                padding: const EdgeInsets.symmetric(horizontal: 10),
                shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
                backgroundColor: _armed ? bgColor : null,
                foregroundColor: _armed ? widget.warnColor : null,
                side: _armed
                    ? BorderSide(
                        color: widget.warnColor.withValues(alpha: 0.50 + 0.50 * t),
                        width: 1.4,
                      )
                    : null,
              ),
              child: Icon(
                _armed ? (widget.armedIcon ?? widget.icon) : widget.icon,
                size: widget.iconSize,
              ),
            ),
          );
        }

        return Tooltip(
          message: _armed ? widget.armedTooltip : widget.tooltip,
          child: Material(
            color: Colors.transparent,
            child: InkWell(
              borderRadius: BorderRadius.circular(widget.borderRadius),
              onTap: widget.enabled ? _handleTap : null,
              child: Container(
                width: widget.size,
                height: widget.size,
                alignment: Alignment.center,
                decoration: BoxDecoration(
                  color: bgColor,
                  borderRadius: BorderRadius.circular(widget.borderRadius),
                  border: Border.all(
                    color: borderColor,
                    width: _armed ? 1.4 : 1.0,
                  ),
                ),
                child: Icon(
                  _armed ? (widget.armedIcon ?? widget.icon) : widget.icon,
                  size: widget.iconSize,
                  color: fgColor,
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

import 'dart:async';

import 'package:flutter/material.dart';

/// Compact section-level reset button requiring two taps:
/// - 1st tap: arms the button and flashes a pulse border/glow for 3.5 seconds.
/// - 2nd tap while armed: invokes [onConfirmed] (commit snapshot so Undo/Redo works).
class SectionResetButton extends StatefulWidget {
  const SectionResetButton({
    super.key,
    required this.label,
    required this.confirmLabel,
    required this.onConfirmed,
    this.resetToken = 0,
    this.iconOnly = false,
  });

  final String label;
  final String confirmLabel;
  final VoidCallback onConfirmed;
  final int resetToken;
  final bool iconOnly;

  @override
  State<SectionResetButton> createState() => _SectionResetButtonState();
}

class _SectionResetButtonState extends State<SectionResetButton>
    with SingleTickerProviderStateMixin {
  bool _armed = false;
  Timer? _timer;
  late final AnimationController _pulseCtrl = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 420),
  );

  @override
  void didUpdateWidget(covariant SectionResetButton oldWidget) {
    super.didUpdateWidget(oldWidget);
    if ((oldWidget.resetToken != widget.resetToken || oldWidget.label != widget.label) &&
        _armed) {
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
    if (!_armed) {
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
    const warnColor = Color(0xFFFFB020);

    return AnimatedBuilder(
      animation: _pulseCtrl,
      builder: (context, _) {
        final t = _armed ? _pulseCtrl.value : 0.0;
        final borderColor = _armed
            ? warnColor.withValues(alpha: 0.45 + 0.55 * t)
            : theme.dividerColor.withValues(alpha: 0.75);
        final bgColor = _armed
            ? warnColor.withValues(alpha: 0.08 + 0.16 * t)
            : Colors.transparent;
        final button = Material(
          color: Colors.transparent,
          child: InkWell(
            borderRadius: BorderRadius.circular(8),
            onTap: _handleTap,
            child: Container(
              width: widget.iconOnly ? 34 : null,
              height: widget.iconOnly ? 34 : null,
              alignment: widget.iconOnly ? Alignment.center : null,
              padding: widget.iconOnly
                  ? EdgeInsets.zero
                  : const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
              decoration: BoxDecoration(
                color: bgColor,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: borderColor, width: _armed ? 1.3 : 1.0),
              ),
              child: widget.iconOnly
                  ? Icon(
                      _armed ? Icons.warning_amber_rounded : Icons.restart_alt,
                      size: 18,
                      color: _armed ? warnColor : theme.textTheme.bodySmall?.color,
                    )
                  : Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          _armed ? Icons.warning_amber_rounded : Icons.restart_alt,
                          size: 15,
                          color: _armed ? warnColor : theme.textTheme.bodySmall?.color,
                        ),
                        const SizedBox(width: 5),
                        Text(
                          _armed ? widget.confirmLabel : widget.label,
                          style: theme.textTheme.bodySmall?.copyWith(
                            fontSize: 12,
                            fontWeight: _armed ? FontWeight.w600 : FontWeight.w500,
                            color: _armed ? warnColor : null,
                          ),
                        ),
                      ],
                    ),
            ),
          ),
        );
        return widget.iconOnly
            ? Tooltip(
                message: _armed ? widget.confirmLabel : widget.label,
                child: button,
              )
            : button;
      },
    );
  }
}

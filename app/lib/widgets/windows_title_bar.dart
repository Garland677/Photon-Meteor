import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

/// Native Win32 immersive window controls communicating with `flutter_window.cpp`.
class WindowsTitleBar extends StatefulWidget {
  const WindowsTitleBar({super.key, this.title = 'Photon Meteor'});

  final String title;

  static const MethodChannel _channel = MethodChannel('com.photonmeteor/window');
  static const double barHeight = 32.0;

  @override
  State<WindowsTitleBar> createState() => _WindowsTitleBarState();
}

class _WindowsTitleBarState extends State<WindowsTitleBar> {
  bool _isMaximized = !kIsWeb && Platform.isWindows;

  @override
  void initState() {
    super.initState();
    _syncMaximized();
  }

  Future<void> _syncMaximized() async {
    if (kIsWeb || !Platform.isWindows) return;
    try {
      final res = await WindowsTitleBar._channel.invokeMethod<bool>('isMaximized');
      if (mounted && res != null) {
        setState(() => _isMaximized = res);
      }
    } catch (_) {}
  }

  Future<void> _startDrag() async {
    try {
      await WindowsTitleBar._channel.invokeMethod<void>('startDrag');
    } catch (_) {}
  }

  Future<void> _minimize() async {
    try {
      await WindowsTitleBar._channel.invokeMethod<void>('minimize');
    } catch (_) {}
  }

  Future<void> _toggleMaximize() async {
    try {
      final res = await WindowsTitleBar._channel.invokeMethod<bool>('toggleMaximize');
      if (mounted && res != null) {
        setState(() => _isMaximized = res);
      }
    } catch (_) {}
  }

  Future<void> _close() async {
    try {
      await WindowsTitleBar._channel.invokeMethod<void>('close');
    } catch (_) {}
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final bg = theme.scaffoldBackgroundColor;
    final fg = isDark ? const Color(0xFFD8DCE6) : const Color(0xFF1F2430);
    final subtleBorder = isDark
        ? Colors.white.withValues(alpha: 0.06)
        : Colors.black.withValues(alpha: 0.06);

    return Material(
      color: bg,
      child: Container(
        height: WindowsTitleBar.barHeight,
        decoration: BoxDecoration(
          color: bg,
          border: Border(bottom: BorderSide(color: subtleBorder, width: 0.5)),
        ),
        child: Row(
          children: [
            Expanded(
              child: GestureDetector(
                behavior: HitTestBehavior.translucent,
                onPanStart: (_) => _startDrag(),
                onDoubleTap: _toggleMaximize,
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 12),
                  child: Row(
                    children: [
                      Text(
                        widget.title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w500,
                          letterSpacing: 0.2,
                          color: fg.withValues(alpha: 0.85),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
            _CaptionButton(
              icon: Icons.remove_rounded,
              fg: fg,
              hoverBg: isDark
                  ? Colors.white.withValues(alpha: 0.10)
                  : Colors.black.withValues(alpha: 0.08),
              onTap: _minimize,
            ),
            _CaptionButton(
              icon: _isMaximized
                  ? Icons.filter_none_rounded
                  : Icons.crop_square_rounded,
              iconSize: _isMaximized ? 13 : 14,
              fg: fg,
              hoverBg: isDark
                  ? Colors.white.withValues(alpha: 0.10)
                  : Colors.black.withValues(alpha: 0.08),
              onTap: _toggleMaximize,
            ),
            _CaptionButton(
              icon: Icons.close_rounded,
              fg: fg,
              hoverFg: Colors.white,
              hoverBg: const Color(0xFFE81123),
              onTap: _close,
            ),
          ],
        ),
      ),
    );
  }
}

class _CaptionButton extends StatefulWidget {
  const _CaptionButton({
    required this.icon,
    required this.fg,
    required this.hoverBg,
    required this.onTap,
    this.hoverFg,
    this.iconSize = 15,
  });

  final IconData icon;
  final Color fg;
  final Color? hoverFg;
  final Color hoverBg;
  final VoidCallback onTap;
  final double iconSize;

  @override
  State<_CaptionButton> createState() => _CaptionButtonState();
}

class _CaptionButtonState extends State<_CaptionButton> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    return MouseRegion(
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: widget.onTap,
        child: Container(
          width: 44,
          height: WindowsTitleBar.barHeight,
          color: _hovered ? widget.hoverBg : Colors.transparent,
          alignment: Alignment.center,
          child: Icon(
            widget.icon,
            size: widget.iconSize,
            color: _hovered ? (widget.hoverFg ?? widget.fg) : widget.fg,
          ),
        ),
      ),
    );
  }
}

import 'dart:io';

import 'package:flutter/services.dart';

class ShareIntentService {
  static const MethodChannel _channel = MethodChannel('com.photonmeteor/share');

  void listen(
    void Function(List<String> uris) onUris, {
    VoidCallback? onOpenCameraShortcut,
  }) {
    if (!Platform.isAndroid) return;
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'onSharedUris') {
        final args = (call.arguments as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            const <String>[];
        if (args.isNotEmpty) {
          onUris(args);
        }
      } else if (call.method == 'onOpenCameraShortcut') {
        onOpenCameraShortcut?.call();
      }
    });
  }

  Future<List<String>> fetchInitialSharedUris() async {
    if (!Platform.isAndroid) return const <String>[];
    try {
      final result = await _channel.invokeMethod<List<dynamic>>('getInitialSharedUris');
      return result?.map((e) => e.toString()).toList() ?? const <String>[];
    } catch (_) {
      return const <String>[];
    }
  }

  Future<bool> consumeInitialOpenCamera() async {
    if (!Platform.isAndroid) return false;
    try {
      final result = await _channel.invokeMethod<bool>('consumeInitialOpenCamera');
      return result == true;
    } catch (_) {
      return false;
    }
  }
}

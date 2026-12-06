import 'package:flutter/material.dart';

class AppTheme {
  // Low-contrast eye-friendly dark palette (avoid pure black #000000 and pure white #FFFFFF).
  static const Color darkBg = Color(0xFF17181C);
  static const Color darkSurface = Color(0xFF202228);
  static const Color darkSurfaceElevated = Color(0xFF272A31);
  static const Color darkBorder = Color(0xFF343842);
  static const Color darkTextPrimary = Color(0xFFD6DAE0);
  static const Color darkTextSecondary = Color(0xFF939AA6);

  static const Color lightBg = Color(0xFFF3F4F6);
  static const Color lightSurface = Color(0xFFFAFAFC);
  static const Color lightBorder = Color(0xFFD7DCE3);
  static const Color lightTextPrimary = Color(0xFF1E222A);
  static const Color lightTextSecondary = Color(0xFF5D6573);

  static const Color accent = Color(0xFF4F8CC9);

  static ThemeData light() {
    final scheme = ColorScheme.fromSeed(
      seedColor: accent,
      brightness: Brightness.light,
      surface: lightSurface,
    );
    return ThemeData(
      useMaterial3: true,
      brightness: Brightness.light,
      colorScheme: scheme,
      scaffoldBackgroundColor: lightBg,
      cardColor: lightSurface,
      dividerColor: lightBorder,
      textTheme: const TextTheme(
        headlineSmall: TextStyle(color: lightTextPrimary, fontWeight: FontWeight.w600),
        titleMedium: TextStyle(color: lightTextPrimary, fontWeight: FontWeight.w600),
        bodyMedium: TextStyle(color: lightTextPrimary),
        bodySmall: TextStyle(color: lightTextSecondary),
      ),
    );
  }

  static ThemeData dark() {
    final scheme = ColorScheme.fromSeed(
      seedColor: accent,
      brightness: Brightness.dark,
      surface: darkSurface,
    ).copyWith(
      surface: darkSurface,
      surfaceContainerHighest: darkSurfaceElevated,
      onSurface: darkTextPrimary,
      onSurfaceVariant: darkTextSecondary,
      outline: darkBorder,
    );
    return ThemeData(
      useMaterial3: true,
      brightness: Brightness.dark,
      colorScheme: scheme,
      scaffoldBackgroundColor: darkBg,
      cardColor: darkSurface,
      dividerColor: darkBorder,
      textTheme: const TextTheme(
        headlineSmall: TextStyle(color: darkTextPrimary, fontWeight: FontWeight.w600),
        titleMedium: TextStyle(color: darkTextPrimary, fontWeight: FontWeight.w600),
        bodyMedium: TextStyle(color: darkTextPrimary),
        bodySmall: TextStyle(color: darkTextSecondary),
      ),
    );
  }
}

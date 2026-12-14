import 'package:flutter/material.dart';

class AppTheme {
  // Pure achromatic R==G==B dark & light palettes with zero slate/cyan tint.
  static const Color darkBg = Color(0xFF161616);
  static const Color darkSurface = Color(0xFF1F1F1F);
  static const Color darkSurfaceElevated = Color(0xFF282828);
  static const Color darkBorder = Color(0xFF363636);
  static const Color darkTextPrimary = Color(0xFFDADADA);
  static const Color darkTextSecondary = Color(0xFF969696);

  static const Color lightBg = Color(0xFFF3F3F3);
  static const Color lightSurface = Color(0xFFFAFAFA);
  static const Color lightBorder = Color(0xFFD8D8D8);
  static const Color lightTextPrimary = Color(0xFF1F1F1F);
  static const Color lightTextSecondary = Color(0xFF636363);

  static const Color accent = Color(0xFF888888);

  static ThemeData light() {
    const scheme = ColorScheme(
      brightness: Brightness.light,
      primary: Color(0xFF2A2A2A),
      onPrimary: Color(0xFFFAFAFA),
      primaryContainer: Color(0xFFE5E5E5),
      onPrimaryContainer: Color(0xFF161616),
      secondary: Color(0xFF5A5A5A),
      onSecondary: Color(0xFFFAFAFA),
      secondaryContainer: Color(0xFFEAEAEA),
      onSecondaryContainer: Color(0xFF1F1F1F),
      tertiary: Color(0xFF707070),
      onTertiary: Color(0xFFFAFAFA),
      error: Color(0xFFB3261E),
      onError: Color(0xFFFFFFFF),
      surface: lightSurface,
      onSurface: lightTextPrimary,
      surfaceContainerLowest: Color(0xFFFFFFFF),
      surfaceContainerLow: Color(0xFFF7F7F7),
      surfaceContainer: Color(0xFFF0F0F0),
      surfaceContainerHigh: Color(0xFFE9E9E9),
      surfaceContainerHighest: Color(0xFFE0E0E0),
      onSurfaceVariant: lightTextSecondary,
      outline: lightBorder,
      outlineVariant: Color(0xFFE4E4E4),
      shadow: Color(0xFF000000),
      scrim: Color(0xFF000000),
      inverseSurface: Color(0xFF242424),
      onInverseSurface: Color(0xFFF0F0F0),
      inversePrimary: Color(0xFFD0D0D0),
    );
    return ThemeData(
      useMaterial3: true,
      brightness: Brightness.light,
      colorScheme: scheme,
      scaffoldBackgroundColor: lightBg,
      cardColor: lightSurface,
      dividerColor: lightBorder,
      sliderTheme: const SliderThemeData(
        activeTrackColor: Color(0xFF444444),
        inactiveTrackColor: Color(0xFFD2D2D2),
        thumbColor: Color(0xFF2A2A2A),
      ),
      snackBarTheme: const SnackBarThemeData(
        backgroundColor: lightSurface,
        contentTextStyle: TextStyle(color: lightTextPrimary, fontSize: 13),
        actionTextColor: Color(0xFF2A2A2A),
        closeIconColor: lightTextSecondary,
        elevation: 4,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.vertical(top: Radius.circular(8)),
          side: BorderSide(color: lightBorder),
        ),
      ),
      textTheme: const TextTheme(
        headlineSmall: TextStyle(color: lightTextPrimary, fontWeight: FontWeight.w600),
        titleMedium: TextStyle(color: lightTextPrimary, fontWeight: FontWeight.w600),
        bodyMedium: TextStyle(color: lightTextPrimary),
        bodySmall: TextStyle(color: lightTextSecondary),
      ),
    );
  }

  static ThemeData dark() {
    const scheme = ColorScheme(
      brightness: Brightness.dark,
      primary: Color(0xFFE0E0E0),
      onPrimary: Color(0xFF161616),
      primaryContainer: Color(0xFF333333),
      onPrimaryContainer: Color(0xFFEEEEEE),
      secondary: Color(0xFFA0A0A0),
      onSecondary: Color(0xFF161616),
      secondaryContainer: Color(0xFF2C2C2C),
      onSecondaryContainer: Color(0xFFE0E0E0),
      tertiary: Color(0xFF888888),
      onTertiary: Color(0xFF161616),
      error: Color(0xFFCF6679),
      onError: Color(0xFF161616),
      surface: darkSurface,
      onSurface: darkTextPrimary,
      surfaceContainerLowest: Color(0xFF121212),
      surfaceContainerLow: Color(0xFF1A1A1A),
      surfaceContainer: darkSurface,
      surfaceContainerHigh: Color(0xFF242424),
      surfaceContainerHighest: darkSurfaceElevated,
      onSurfaceVariant: darkTextSecondary,
      outline: darkBorder,
      outlineVariant: Color(0xFF2C2C2C),
      shadow: Color(0xFF000000),
      scrim: Color(0xFF000000),
      inverseSurface: Color(0xFFEAEAEA),
      onInverseSurface: Color(0xFF1F1F1F),
      inversePrimary: Color(0xFF2A2A2A),
    );
    return ThemeData(
      useMaterial3: true,
      brightness: Brightness.dark,
      colorScheme: scheme,
      scaffoldBackgroundColor: darkBg,
      cardColor: darkSurface,
      dividerColor: darkBorder,
      sliderTheme: const SliderThemeData(
        activeTrackColor: Color(0xFFD0D0D0),
        inactiveTrackColor: Color(0xFF383838),
        thumbColor: Color(0xFFEAEAEA),
      ),
      snackBarTheme: const SnackBarThemeData(
        backgroundColor: darkSurfaceElevated,
        contentTextStyle: TextStyle(color: darkTextPrimary, fontSize: 13),
        actionTextColor: Color(0xFFE0E0E0),
        closeIconColor: darkTextSecondary,
        elevation: 4,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.vertical(top: Radius.circular(8)),
          side: BorderSide(color: darkBorder),
        ),
      ),
      textTheme: const TextTheme(
        headlineSmall: TextStyle(color: darkTextPrimary, fontWeight: FontWeight.w600),
        titleMedium: TextStyle(color: darkTextPrimary, fontWeight: FontWeight.w600),
        bodyMedium: TextStyle(color: darkTextPrimary),
        bodySmall: TextStyle(color: darkTextSecondary),
      ),
    );
  }
}

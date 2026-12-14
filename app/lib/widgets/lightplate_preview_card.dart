import 'dart:io';

import 'package:flutter/material.dart';

import '../l10n/app_localizations.dart';
import '../models/edit_document.dart';
import '../services/preset_store.dart';

/// Reusable packaged lightplate preview card shared by HomePage's Apply Lightplate dialog
/// and CameraPage's horizontal (90° CCW rotated) lightplate strip.
///
/// Displays the centered 16:9 crop of the lightplate's PNG cover with right-aligned stroked text,
/// subtle corner rounding, and selection border.
class LightplatePreviewCard extends StatefulWidget {
  static const Color selectedFluorescentGreen = Color(0xFF22E58B);

  const LightplatePreviewCard({
    super.key,
    required this.preset,
    required this.selected,
    required this.onTap,
    this.onLongPress,
    this.rotatedCounterClockwise = false,
    this.flipLabel = false,
    this.coverFileOverride,
    this.height = 54,
    this.width,
    this.labelFontSize = 12.5,
    this.labelPadding = const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
  });

  final FilmPreset preset;
  final bool selected;
  final VoidCallback onTap;
  final VoidCallback? onLongPress;
  final bool rotatedCounterClockwise;
  final bool flipLabel;
  final File? coverFileOverride;
  final double height;
  final double? width;
  final double labelFontSize;
  final EdgeInsetsGeometry labelPadding;

  @override
  State<LightplatePreviewCard> createState() => _LightplatePreviewCardState();
}

class _LightplatePreviewCardState extends State<LightplatePreviewCard> {
  File? _coverFile;
  int _coverRev = PresetStore.instance.coverRevision.value;

  @override
  void initState() {
    super.initState();
    PresetStore.instance.coverRevision.addListener(_onCoverRevisionChanged);
    _coverFile = widget.coverFileOverride;
    if (_coverFile == null) {
      _loadCover();
    }
  }

  @override
  void dispose() {
    PresetStore.instance.coverRevision.removeListener(_onCoverRevisionChanged);
    super.dispose();
  }

  void _onCoverRevisionChanged() {
    if (!mounted || widget.coverFileOverride != null) return;
    final nextRev = PresetStore.instance.coverRevision.value;
    if (nextRev == _coverRev) return;
    final cur = _coverFile;
    if (cur != null) {
      PaintingBinding.instance.imageCache.evict(FileImage(cur));
    }
    _coverRev = nextRev;
    _loadCover(forceRefreshUi: true);
  }

  @override
  void didUpdateWidget(covariant LightplatePreviewCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.preset.id != widget.preset.id ||
        oldWidget.preset.version != widget.preset.version ||
        oldWidget.coverFileOverride?.path != widget.coverFileOverride?.path) {
      _coverFile = widget.coverFileOverride;
      if (_coverFile == null) {
        _loadCover();
      }
    }
  }

  Future<void> _loadCover({bool forceRefreshUi = false}) async {
    final file = await PresetStore.instance.ensureCoverPng(widget.preset);
    if (!mounted) return;
    if (file != null && (forceRefreshUi || file.path != _coverFile?.path)) {
      if (forceRefreshUi) {
        PaintingBinding.instance.imageCache.evict(FileImage(file));
      }
      setState(() {
        _coverFile = file;
        _coverRev = PresetStore.instance.coverRevision.value;
      });
    }
  }

  Widget _buildStrokedLabel(String text, bool isDark) {
    final fillColor = isDark ? const Color(0xFFF4F4F4) : const Color(0xFF141414);
    final strokeColor = isDark ? const Color(0xEE000000) : const Color(0xEEFFFFFF);
    final fontSize = widget.labelFontSize;
    return Stack(
      alignment: Alignment.centerRight,
      children: [
        Text(
          text,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          textAlign: TextAlign.right,
          style: TextStyle(
            fontSize: fontSize,
            fontWeight: FontWeight.w600,
            foreground: Paint()
              ..style = PaintingStyle.stroke
              ..strokeWidth = 2.8
              ..strokeJoin = StrokeJoin.round
              ..color = strokeColor,
          ),
        ),
        Text(
          text,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          textAlign: TextAlign.right,
          style: TextStyle(
            fontSize: fontSize,
            fontWeight: FontWeight.w600,
            color: fillColor,
          ),
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final l10n = AppLocalizations.of(context);
    final label = l10n != null ? PresetStore.displayName(widget.preset, l10n) : widget.preset.name;
    final hasFile = _coverFile != null && _coverFile!.existsSync();

    final cardWidth = widget.width ?? (widget.height * (16.0 / 9.0));

    final innerCard = Container(
      width: cardWidth,
      height: widget.height,
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(5),
        boxShadow: widget.selected
            ? [
                BoxShadow(
                  color: LightplatePreviewCard.selectedFluorescentGreen.withValues(alpha: 0.75),
                  blurRadius: 7,
                  spreadRadius: 0.6,
                ),
                BoxShadow(
                  color: LightplatePreviewCard.selectedFluorescentGreen.withValues(alpha: 0.36),
                  blurRadius: 14,
                  spreadRadius: 1.4,
                ),
              ]
            : null,
      ),
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          onTap: widget.onTap,
          onLongPress: widget.onLongPress,
          borderRadius: BorderRadius.circular(5),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(5),
            child: DecoratedBox(
              position: DecorationPosition.foreground,
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(5),
                border: Border.all(
                  color: widget.selected
                      ? LightplatePreviewCard.selectedFluorescentGreen
                      : theme.dividerColor.withValues(alpha: 0.7),
                  width: widget.selected ? 2.0 : 1.0,
                ),
              ),
              child: Stack(
                fit: StackFit.expand,
                children: [
                  if (hasFile)
                    Image.file(
                      _coverFile!,
                      key: ValueKey<String>('lp_cover_${widget.preset.id}_${_coverFile!.path}_$_coverRev'),
                      fit: BoxFit.cover,
                      alignment: Alignment.center,
                      errorBuilder: (_, _, _) => Image.asset(
                        'assets/reference/standard.png',
                        fit: BoxFit.cover,
                        alignment: Alignment.center,
                      ),
                    )
                  else
                    Image.asset(
                      'assets/reference/standard.png',
                      fit: BoxFit.cover,
                      alignment: Alignment.center,
                    ),
                  // Gentle edge contrast scrim for readability without muddying the cover
                  DecoratedBox(
                    decoration: BoxDecoration(
                      gradient: LinearGradient(
                        begin: widget.flipLabel ? Alignment.centerRight : Alignment.centerLeft,
                        end: widget.flipLabel ? Alignment.centerLeft : Alignment.centerRight,
                        colors: [
                          Colors.transparent,
                          (isDark ? Colors.black : Colors.white).withValues(alpha: 0.22),
                        ],
                      ),
                    ),
                  ),
                  Align(
                    alignment: widget.flipLabel ? Alignment.centerLeft : Alignment.centerRight,
                    child: Padding(
                      padding: widget.labelPadding,
                      child: widget.flipLabel
                          ? RotatedBox(
                              quarterTurns: 2,
                              child: _buildStrokedLabel(label, isDark),
                            )
                          : _buildStrokedLabel(label, isDark),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );

    if (widget.rotatedCounterClockwise) {
      return RotatedBox(
        quarterTurns: 3,
        child: innerCard,
      );
    }
    return innerCard;
  }
}

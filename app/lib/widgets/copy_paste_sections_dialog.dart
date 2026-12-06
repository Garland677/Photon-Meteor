import 'package:flutter/material.dart';

import '../l10n/app_localizations.dart';
import '../services/library_store.dart';

class CopyPasteSectionsDialog extends StatefulWidget {
  const CopyPasteSectionsDialog({
    super.key,
    required this.isPaste,
    this.initial = const CopySections(),
  });

  final bool isPaste;
  final CopySections initial;

  @override
  State<CopyPasteSectionsDialog> createState() => _CopyPasteSectionsDialogState();
}

class _CopyPasteSectionsDialogState extends State<CopyPasteSectionsDialog> {
  late bool _input;
  late bool _layers;
  late bool _print;

  @override
  void initState() {
    super.initState();
    _input = widget.initial.input;
    _layers = widget.initial.layers;
    _print = widget.initial.print;
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    final any = _input || _layers || _print;
    return AlertDialog(
      title: Text(widget.isPaste ? l10n.pasteSectionsTitle : l10n.copySectionsTitle),
      content: SizedBox(
        width: 320,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            CheckboxListTile(
              title: Text(l10n.tabInput),
              value: _input,
              onChanged: (v) => setState(() => _input = v ?? false),
            ),
            CheckboxListTile(
              title: Text(l10n.tabLayers),
              value: _layers,
              onChanged: (v) => setState(() => _layers = v ?? false),
            ),
            CheckboxListTile(
              title: Text(l10n.tabPrint),
              value: _print,
              onChanged: (v) => setState(() => _print = v ?? false),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: Text(l10n.curveCancel),
        ),
        FilledButton(
          onPressed: any
              ? () => Navigator.of(context).pop(
                    CopySections(input: _input, layers: _layers, print: _print),
                  )
              : null,
          child: Text(l10n.curveConfirm),
        ),
      ],
    );
  }
}

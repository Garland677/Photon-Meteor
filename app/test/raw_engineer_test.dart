import 'dart:io';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/l10n/app_localizations.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/models/raw_engineer_project.dart';
import 'package:photon_meteor/pages/home_page.dart';
import 'package:photon_meteor/pages/raw_engineer_page.dart';
import 'package:photon_meteor/services/library_store.dart';
import 'package:photon_meteor/widgets/glow_assets.dart';
import 'package:photon_meteor/widgets/layer_visibility_eye_button.dart';
import 'package:photon_meteor/widgets/re_node_list.dart';

Widget _wrapApp(Widget child) => MaterialApp(
      locale: const Locale('zh'),
      localizationsDelegates: const [
        AppLocalizations.delegate,
        GlobalMaterialLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
      ],
      supportedLocales: AppLocalizations.supportedLocales,
      home: child,
    );

void main() {
  group('RawEngineerProject model & tree rules', () {
    test('nested grouping enforces max depth 3, group header below children, and ungroup preserves plates', () {
      final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
      final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
      final p3 = RePlateNode(id: 'p3', name: 'C.dng', sourceFileName: 'C.dng');
      var proj = RawEngineerProject(id: 're1', name: 'PM_RE_TEST', nodes: [p1, p2, p3]);

      // Depth 1 group
      final g1 = proj.groupNodes({'p1', 'p2'}, newGroupId: 'g1', newGroupName: 'Group 1');
      expect(g1, isNotNull);
      proj = g1!;
      // Group header sits BELOW its children in flattenForDisplay()
      final flat1 = proj.flattenForDisplay();
      expect(flat1.map((e) => e.node.id).toList(), ['p1', 'p2', 'g1', 'p3']);
      expect(flat1[0].depth, 1);
      expect(flat1[2].depth, 1);
      expect(flat1[3].depth, 0);

      // Depth 2 group (wrapping g1)
      final g2 = proj.groupNodes({'g1'}, newGroupId: 'g2', newGroupName: 'Group 2');
      expect(g2, isNotNull);
      proj = g2!;

      // Depth 3 group (wrapping g2) — allowed (group inside group inside group)
      final g3 = proj.groupNodes({'g2'}, newGroupId: 'g3', newGroupName: 'Group 3');
      expect(g3, isNotNull);
      proj = g3!;

      // Depth 4 group — must be rejected
      final g4 = proj.groupNodes({'g3'}, newGroupId: 'g4', newGroupName: 'Group 4');
      expect(g4, isNull);

      // Ungrouping g1 preserves p1 and p2
      final ungrouped = proj.ungroup('g1');
      expect(ungrouped.allPlates.map((p) => p.id).toList(), ['p1', 'p2', 'p3']);
      expect(ungrouped.findGroup('g1'), isNull);
    });

    test('moveNodesIntoGroup appends to end of group and blocks cycles', () {
      final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
      final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
      final g1 = ReGroupNode(id: 'g1', name: 'Group 1', children: [p1]);
      final proj = RawEngineerProject(id: 're2', name: 'PM_RE_MOVE', nodes: [g1, p2]);

      final moved = proj.moveNodesIntoGroup({'p2'}, 'g1');
      expect(moved, isNotNull);
      final updatedGroup = moved!.findGroup('g1')!;
      expect(updatedGroup.children.map((c) => c.id).toList(), ['p1', 'p2']);

      // Cycle: moving g1 into itself must fail
      expect(moved.moveNodesIntoGroup({'g1'}, 'g1'), isNull);
    });

    test('appendPlates caps at 50 plates and JSON round-trips cleanly', () {
      final initial = [
        for (int i = 0; i < 45; i++)
          RePlateNode(id: 'p$i', name: 'P$i.dng', sourceFileName: 'P$i.dng'),
      ];
      final extra = [
        for (int i = 45; i < 55; i++)
          RePlateNode(id: 'p$i', name: 'P$i.dng', sourceFileName: 'P$i.dng'),
      ];
      final proj = RawEngineerProject(id: 're3', name: 'PM_RE_CAP', nodes: initial).appendPlates(extra);
      expect(proj.plateCount, kRawEngineerMaxPlates);

      final parsed = RawEngineerProject.tryParseJson(proj.toPrettyJson());
      expect(parsed, isNotNull);
      expect(parsed!.plateCount, kRawEngineerMaxPlates);
      expect(parsed.name, 'PM_RE_CAP');
    });

    test('resolvePmrePlates prioritizes PMCamera when duplicate filenames exist', () {
      final p1 = RePlateNode(id: 'p1', name: 'DUP.dng', sourceFileName: 'DUP.dng');
      final proj = RawEngineerProject(id: 're4', name: 'PM_RE_DUP', nodes: [p1]);
      final items = [
        PhotoLibraryItem(
          id: 'ext_1',
          sourcePath: '/external/DCIM/DUP.dng',
          displayName: 'DUP.dng',
          importedAtMs: 100,
          document: EditDocument.defaults(),
          isRaw: true,
          capturedByCamera: false,
        ),
        PhotoLibraryItem(
          id: 'pm_1',
          sourcePath: '/Documents/Photon Meteor/PMCamera/DUP.dng',
          displayName: 'DUP.dng',
          importedAtMs: 200,
          document: EditDocument.defaults(),
          isRaw: true,
          capturedByCamera: true,
        ),
      ];
      final res = LibraryStore.instance.resolvePmrePlates(proj, items);
      expect(res.missingFileNames, isEmpty);
      expect(res.resolvedPaths['p1'], '/Documents/Photon Meteor/PMCamera/DUP.dng');
    });
  });

  group('RawEngineerPage widget interactions', () {
    testWidgets('LED multi-select, grouping below children, and inline Mask Editor work', (tester) async {
      final proj = RawEngineerProject(
        id: 're_ui',
        name: 'PM_RE_UI',
        nodes: [
          RePlateNode(id: 'p1', name: 'Plate 1', sourceFileName: 'p1.dng'),
          RePlateNode(id: 'p2', name: 'Plate 2', sourceFileName: 'p2.dng'),
        ],
      );

      await tester.pumpWidget(
        _wrapApp(
          RawEngineerPage(
            initialProject: proj,
            resolvedPathsByPlateId: const {'p1': '/tmp/p1.dng', 'p2': '/tmp/p2.dng'},
            onOpenForTest: true,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Top bar has Finish, Group, Assist Camera, Export buttons
      expect(find.byKey(const ValueKey<String>('re_finish_btn')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('re_group_btn')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('re_assist_camera_btn')), Platform.isWindows ? findsNothing : findsOneWidget);
      expect(find.byKey(const ValueKey<String>('re_export_btn')), findsOneWidget);

      // Tap p2 LED to multi-select without changing active p1, then tap Group
      await tester.tap(find.byKey(const ValueKey<String>('re_plate_led_p2')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('re_group_btn')));
      await tester.pumpAndSettle();

      // Group row should now exist
      final groupMaskFinder = find.byWidgetPredicate(
        (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('re_group_mask_'),
      );
      expect(groupMaskFinder, findsOneWidget);

      // Tap group mask button -> directly adds an inline cutout below the group (no secondary page)
      await tester.tap(groupMaskFinder);
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('re_group_btn')), findsOneWidget);
      expect(
        find.byWidgetPredicate(
          (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('re_mask_card_'),
        ),
        findsOneWidget,
      );
      expect(
        find.byWidgetPredicate(
          (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('re_mask_invert_btn_'),
        ),
        findsOneWidget,
      );
      final invertBtnFinder = find.byWidgetPredicate(
        (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('re_mask_invert_btn_'),
      );
      await tester.tap(invertBtnFinder);
      await tester.pumpAndSettle();
      final activeContainer = tester.widget<AnimatedContainer>(
        find.descendant(of: invertBtnFinder, matching: find.byType(AnimatedContainer)),
      );
      final activeDeco = activeContainer.decoration as BoxDecoration;
      expect(activeDeco.boxShadow, isNotNull);
      expect(activeDeco.boxShadow!.first.color.toARGB32() & 0x00FFFFFF, ReNodeList.fluorescentGreen.toARGB32() & 0x00FFFFFF);

      expect(
        find.byWidgetPredicate(
          (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('re_mask_reset_btn_'),
        ),
        findsOneWidget,
      );
      expect(
        find.byWidgetPredicate(
          (w) => w.key is ValueKey<String> && (w.key as ValueKey<String>).value.startsWith('re_group_mask_strength_slider_'),
        ),
        findsOneWidget,
      );
    });
  });

  test('kRawEngineerMaxPlates is 50 and duplicatePlate inserts right below original', () {
    expect(kRawEngineerMaxPlates, 50);
    final proj = RawEngineerProject(
      id: 'dup_test',
      name: 'DupTest',
      nodes: [
        RePlateNode(id: 'p1', name: 'Plate 1', sourceFileName: 'p1.pmdng', sourcePath: '/a/p1.pmdng'),
        RePlateNode(id: 'p2', name: 'Plate 2', sourceFileName: 'p2.pmdng', sourcePath: '/a/p2.pmdng'),
      ],
    );
    final dup = proj.duplicatePlate('p1');
    expect(dup, isNotNull);
    expect(dup!.project.plateCount, 3);
    expect(dup.project.nodes[0].id, 'p1');
    expect(dup.project.nodes[1].id, dup.newPlateId);
    expect(dup.project.nodes[2].id, 'p2');
  });

  test('moveNodesToSlot supports dragging above index 0 and dragging out of group', () {
    final base = RawEngineerProject(
      id: 'slot_test',
      name: 'SlotTest',
      nodes: [
        RePlateNode(id: 'p1', name: 'P1', sourceFileName: 'p1.pmdng', sourcePath: '/p1.pmdng'),
        RePlateNode(id: 'p2', name: 'P2', sourceFileName: 'p2.pmdng', sourcePath: '/p2.pmdng'),
        RePlateNode(id: 'p3', name: 'P3', sourceFileName: 'p3.pmdng', sourcePath: '/p3.pmdng'),
      ],
    );
    // Group p2 and p3
    final grouped = base.groupNodes({'p2', 'p3'}, newGroupId: 'g1', newGroupName: 'G1');
    expect(grouped, isNotNull);
    final grpId = grouped!.nodes.whereType<ReGroupNode>().first.id;

    // 1. Drag p2 out of group to root index 0 (above p1!)
    final movedOutTop = grouped.moveNodesToSlot(
      draggedIds: {'p2'},
      targetParentGroupId: null,
      targetIndex: 0,
    );
    expect(movedOutTop, isNotNull);
    expect(movedOutTop!.nodes.first.id, 'p2');
    final remGroup = movedOutTop.findGroup(grpId);
    expect(remGroup, isNotNull);
    expect(remGroup!.children.map((c) => c.id).toList(), ['p3']);

    // 2. Drag p3 out of group to root end -> empty group is pruned automatically
    final movedAllOut = movedOutTop.moveNodesToSlot(
      draggedIds: {'p3'},
      targetParentGroupId: null,
      targetIndex: movedOutTop.nodes.length,
    );
    expect(movedAllOut, isNotNull);
    expect(movedAllOut!.findGroup(grpId), isNull);
    expect(movedAllOut.nodes.map((n) => n.id).toList(), ['p2', 'p1', 'p3']);
  });

  test('ReGroupNode maskStrength serializes and defaults to 0.95', () {
    final g = ReGroupNode(
      id: 'g_mask',
      name: 'Group 1',
      maskStrength: 0.65,
      children: [
        RePlateNode(id: 'p1', name: 'P1', sourceFileName: 'p1.pmdng', sourcePath: '/p1.pmdng'),
      ],
    );
    final json = g.toJson();
    expect(json['mask_strength'], closeTo(0.65, 1e-6));
    final parsed = ReGroupNode.fromJson(json);
    expect(parsed.maskStrength, closeTo(0.65, 1e-6));

    final legacyJson = Map<String, dynamic>.from(json)..remove('mask_strength');
    final legacyParsed = ReGroupNode.fromJson(legacyJson);
    expect(legacyParsed.maskStrength, closeTo(0.95, 1e-6));
  });

  test('Round-140: RePlateNode.enabled defaults to true and round-trips false', () {
    final p = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    expect(p.enabled, isTrue);
    final disabled = p.copyWith(enabled: false);
    final parsed = RePlateNode.fromJson(disabled.toJson());
    expect(parsed.enabled, isFalse);
    final legacy = RePlateNode.fromJson(disabled.toJson()..remove('enabled'));
    expect(legacy.enabled, isTrue);
  });

  testWidgets('Round-140: ReNodeList eye toggle, thumbnail square, and 0ms tap', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng', enabled: false);
    final proj = RawEngineerProject(id: 're140', name: 'PM_RE_140', nodes: [p1, p2]);
    String? tappedId;
    String? toggledEyeId;

    await tester.pumpWidget(_wrapApp(Scaffold(
      body: ReNodeList(
        project: proj,
        activePlateId: 'p1',
        selectedNodeIds: const {},
        onSelectActivePlate: (id) => tappedId = id,
        onToggleLedMultiSelect: (_) {},
        onOpenPlateEnergyCurve: (_) {},
        onOpenGroupFilterCurve: (_) {},
        onAddGroupMask: (_) {},
        onDuplicatePlate: (_) {},
        onDeletePlate: (_) {},
        onUngroup: (_) {},
        onMoveToSlot: (_, __, ___) {},
        onTogglePlateEnabled: (id) => toggledEyeId = id,
      ),
    )));

    // Eye buttons exist for both plates
    expect(find.byKey(const ValueKey('re_plate_eye_p1')), findsOneWidget);
    expect(find.byKey(const ValueKey('re_plate_eye_p2')), findsOneWidget);
    // Thumbnail squares exist for both plates
    expect(find.byKey(const ValueKey('re_plate_thumb_p1')), findsOneWidget);
    expect(find.byKey(const ValueKey('re_plate_thumb_p2')), findsOneWidget);

    // Tapping eye triggers callback
    await tester.tap(find.byKey(const ValueKey('re_plate_eye_p1')));
    await tester.pump();
    expect(toggledEyeId, equals('p1'));

    // Instant 0ms single tap fires immediately without waiting 300ms double-tap timeout
    await tester.tap(find.text('B.dng'));
    await tester.pump();
    expect(tappedId, equals('p2'));
  });

  testWidgets('Round-140: RawEngineerPage undo/redo reverts plate visibility toggle', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
    final proj = RawEngineerProject(id: 're_undo', name: 'PM_RE_UNDO', nodes: [p1, p2]);

    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: proj,
      resolvedPathsByPlateId: const {'p1': 'A.dng', 'p2': 'B.dng'},
      onOpenForTest: true,
    )));
    await tester.pump();

    // Initially enabled -> visibility_outlined icon
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('re_plate_eye_p1')),
        matching: find.byIcon(Icons.visibility_outlined),
      ),
      findsOneWidget,
    );

    // Toggle plate p1 off
    await tester.tap(find.byKey(const ValueKey('re_plate_eye_p1')));
    await tester.pump();
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('re_plate_eye_p1')),
        matching: find.byIcon(Icons.visibility_off_outlined),
      ),
      findsOneWidget,
    );

    // Tap Undo button
    await tester.tap(find.byKey(const ValueKey('re_undo_btn')));
    await tester.pump();
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('re_plate_eye_p1')),
        matching: find.byIcon(Icons.visibility_outlined),
      ),
      findsOneWidget,
    );

    // Tap Redo button
    await tester.tap(find.byKey(const ValueKey('re_redo_btn')));
    await tester.pump();
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('re_plate_eye_p1')),
        matching: find.byIcon(Icons.visibility_off_outlined),
      ),
      findsOneWidget,
    );
  });

  testWidgets('Round-141: ReNodeList reuses LayerVisibilityEyeButton with right-click hold and cutout icon (no magic wand)', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
    final g1 = ReGroupNode(id: 'g1', name: 'Group 1', children: [p1, p2]);
    final proj = RawEngineerProject(id: 're_r141_eye', name: 'PM_RE_R141', nodes: [g1]);
    String? rmbStartedId;
    bool rmbEnded = false;

    await tester.pumpWidget(_wrapApp(Scaffold(
      body: ReNodeList(
        project: proj,
        activePlateId: 'p1',
        selectedNodeIds: const {},
        onSelectActivePlate: (_) {},
        onToggleLedMultiSelect: (_) {},
        onOpenPlateEnergyCurve: (_) {},
        onOpenGroupFilterCurve: (_) {},
        onAddGroupMask: (_) {},
        onDuplicatePlate: (_) {},
        onDeletePlate: (_) {},
        onUngroup: (_) {},
        onMoveToSlot: (_, _, _) {},
        onTogglePlateEnabled: (_) {},
        onLongPressPlateEyeStart: (id) => rmbStartedId = id,
        onLongPressPlateEyeEnd: () => rmbEnded = true,
      ),
    )));
    await tester.pump();

    // Shared StyleStack eye button widget is used
    expect(find.byType(LayerVisibilityEyeButton), findsNWidgets(3));
    // Magic wand icon is completely replaced by cutout icon CustomPaint
    expect(find.byIcon(Icons.auto_fix_high_outlined), findsNothing);

    // Desktop right-click hold on plate eye button triggers long-press preview
    final eyeCenter = tester.getCenter(find.byKey(const ValueKey('re_plate_eye_p1')));
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
    await mouse.down(eyeCenter);
    await tester.pump();
    expect(rmbStartedId, equals('p1'));
    await mouse.up();
    await tester.pump();
    expect(rmbEnded, isTrue);
  });

  testWidgets('Round-141: RawEngineerPage dirty detection compares against library baseline (new & appended projects prompt save)', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
    final p3 = RePlateNode(id: 'p3', name: 'C.dng', sourceFileName: 'C.dng');
    final baseProj = RawEngineerProject(id: 're_base', name: 'PM_RE_BASE', nodes: [p1, p2]);
    final appendedProj = baseProj.appendPlates([p3]);

    // Case 1: Brand-new project (existingLibraryItemId == null, baselineProject == null) -> prompts save immediately
    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: baseProj,
      resolvedPathsByPlateId: const {'p1': 'A.dng', 'p2': 'B.dng'},
      onOpenForTest: true,
    )));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('re_finish_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsOneWidget);

    // Dismiss Case 1 dialog & mount fresh MaterialApp for Case 2
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
    // Case 2: Appending plates to existing project (baselineProject != initialProject) -> prompts save immediately
    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: appendedProj,
      baselineProject: baseProj,
      existingLibraryItemId: 'lib_item_1',
      resolvedPathsByPlateId: const {'p1': 'A.dng', 'p2': 'B.dng', 'p3': 'C.dng'},
      onOpenForTest: true,
    )));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('re_finish_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsOneWidget);

    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
    // Case 3: Opening existing project unmodified (baselineProject == initialProject) -> no save prompt
    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: baseProj,
      baselineProject: baseProj,
      existingLibraryItemId: 'lib_item_1',
      resolvedPathsByPlateId: const {'p1': 'A.dng', 'p2': 'B.dng'},
      onOpenForTest: true,
    )));
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('re_finish_btn')));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsNothing);
  });

  testWidgets('Round-141: RawEngineerPage mask editor confirm circle tooltip says 确认 instead of 取消', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
    final g1 = ReGroupNode(id: 'g1', name: 'Group 1', children: [p1, p2]);
    final proj = RawEngineerProject(id: 're_tip', name: 'PM_RE_TIP', nodes: [g1]);

    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: proj,
      baselineProject: proj,
      existingLibraryItemId: 'lib_tip',
      resolvedPathsByPlateId: const {'p1': 'A.dng', 'p2': 'B.dng'},
      onOpenForTest: true,
    )));
    await tester.pump();

    // Enter mask editor by tapping group mask button
    await tester.tap(find.byKey(const ValueKey('re_group_mask_g1')));
    await tester.pumpAndSettle();

    final btn = tester.widget<IconButton>(find.byKey(const ValueKey('re_finish_btn')));
    expect(btn.tooltip, equals('结束编辑'));
  });

  test('Round-141: GlowDotAsset.yellow uses identical greenDotPath geometry with ColorFilter matrix', () {
    const yellow = GlowDotAsset.yellow();
    const green = GlowDotAsset.green();
    expect(yellow.assetPath, equals(green.assetPath));
    expect(yellow.coreSize, equals(green.coreSize));
    expect(yellow.glowSize, equals(green.glowSize));
    expect(yellow.tintColor, isNull);
    expect(yellow.colorMatrix, isNotNull);
  });

  testWidgets('Round-141: HomePage exits multi-select automatically when last selected item is deselected', (tester) async {
    final items = <PhotoLibraryItem>[
      PhotoLibraryItem(
        id: 'h1',
        sourcePath: '/tmp/h1.dng',
        displayName: 'h1.dng',
        importedAtMs: 1000,
        isRaw: true,
        document: EditDocument.defaults(),
      ),
      PhotoLibraryItem(
        id: 'h2',
        sourcePath: '/tmp/h2.dng',
        displayName: 'h2.dng',
        importedAtMs: 2000,
        isRaw: true,
        document: EditDocument.defaults(),
      ),
    ];

    await tester.pumpWidget(_wrapApp(HomePage(
      themeMode: ThemeMode.dark,
      overrideLocale: const Locale('zh'),
      onThemeChanged: (_) {},
      onLocaleChanged: (_) {},
      initialItems: items,
      enableNativeBridge: false,
    )));
    await tester.pumpAndSettle();

    // Long-press h1 to enter multi-select mode with 1 selected item
    await tester.longPress(find.byKey(const ValueKey('home_photo_detector_h1')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('home_raw_engineer_btn')), findsOneWidget);

    // Tap h1 again to deselect the last remaining item -> automatically exits multi-select mode
    await tester.tap(find.byKey(const ValueKey('home_photo_detector_h1')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('home_raw_engineer_btn')), findsNothing);
  });

  test('Round-142: ReGroupNode transform fields serialize and deserialize cleanly', () {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final g1 = ReGroupNode(
      id: 'g1',
      name: 'Group 1',
      offsetX: 0.25,
      offsetY: -0.15,
      scale: 1.4,
      rotationDeg: 30.0,
      flipX: true,
      children: [p1],
    );
    expect(g1.hasNonIdentityTransform, isTrue);
    final proj = RawEngineerProject(id: 're_r142_grp', name: 'PM_RE_R142', nodes: [g1]);
    final restored = RawEngineerProject.tryParseJson(proj.toPrettyJson())!;
    final rg = restored.findGroup('g1')!;
    expect(rg.offsetX, closeTo(0.25, 1e-6));
    expect(rg.offsetY, closeTo(-0.15, 1e-6));
    expect(rg.scale, closeTo(1.4, 1e-6));
    expect(rg.rotationDeg, closeTo(30.0, 1e-6));
    expect(rg.flipX, isTrue);
  });

  testWidgets('Round-142: ReNodeList supports group selection, double-tap reset, and X ungroup icon', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final g1 = ReGroupNode(id: 'g1', name: 'Group 1', scale: 1.25, children: [p1]);
    final proj = RawEngineerProject(id: 're_r142_nl', name: 'PM_RE_NL', nodes: [g1]);
    String? selectedGroup;
    String? resetGroup;

    await tester.pumpWidget(_wrapApp(Scaffold(
      body: ReNodeList(
        project: proj,
        activePlateId: null,
        activeGroupId: 'g1',
        selectedNodeIds: const {},
        onSelectActivePlate: (_) {},
        onSelectActiveGroup: (id) => selectedGroup = id,
        onResetGroupTransform: (id) => resetGroup = id,
        onToggleLedMultiSelect: (_) {},
        onOpenPlateEnergyCurve: (_) {},
        onOpenGroupFilterCurve: (_) {},
        onAddGroupMask: (_) {},
        onDuplicatePlate: (_) {},
        onDeletePlate: (_) {},
        onUngroup: (_) {},
        onMoveToSlot: (_, _, _) {},
      ),
    )));
    await tester.pump();

    // Ungroup button uses X icon (Icons.close), no longer call_split_outlined
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('re_group_ungroup_g1')),
        matching: find.byIcon(Icons.close),
      ),
      findsOneWidget,
    );
    expect(find.byIcon(Icons.call_split_outlined), findsNothing);

    // Single tap selects group; quick second tap resets group transform
    await tester.tap(find.text('Group 1'));
    await tester.pump(const Duration(milliseconds: 50));
    expect(selectedGroup, equals('g1'));

    await tester.tap(find.text('Group 1'));
    await tester.pump();
    expect(resetGroup, equals('g1'));
  });

  testWidgets('Round-143: Inline cutouts expand below selected group, edit auto-saves on switch, preview hosts undo/redo & fullscreen', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final m1 = ReMaskSpec(id: 'm1', name: '镂空 1');
    final g1 = ReGroupNode(id: 'g1', name: '编组 1', masks: [m1], children: [p1]);
    final proj = RawEngineerProject(id: 're_r143_edit', name: 'PM_RE_EDIT', nodes: [g1]);

    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: proj,
      resolvedPathsByPlateId: const {'p1': 'A.dng'},
      onOpenForTest: true,
    )));
    await tester.pumpAndSettle();

    // Undo/Redo and Fullscreen buttons exist on preview
    expect(find.byKey(const ValueKey('re_undo_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey('re_redo_btn')), findsOneWidget);
    expect(find.byKey(const ValueKey('re_fullscreen_btn')), findsOneWidget);

    // Group is unselected initially (p1 is active) -> cutouts & blocking strength are collapsed
    expect(find.byKey(const ValueKey('re_mask_card_m1')), findsNothing);
    expect(find.byKey(const ValueKey('re_group_mask_strength_slider_g1')), findsNothing);

    // Select Group 1 -> cutouts expand below Group 1 and blocking strength slider expands
    await tester.tap(find.text('编组 1'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('re_mask_card_m1')), findsOneWidget);
    expect(find.byKey(const ValueKey('re_group_mask_strength_slider_g1')), findsOneWidget);

    // Cutout header has NO edit / positive / negative buttons; only Reset (refresh_rounded) + Delete
    expect(find.byKey(const ValueKey('re_mask_edit_toggle_m1')), findsNothing);
    expect(find.byKey(const ValueKey('re_mask_pos_btn_m1')), findsNothing);
    expect(find.byKey(const ValueKey('re_mask_neg_btn_m1')), findsNothing);
    final resetBtn = find.byKey(const ValueKey('re_mask_reset_btn_m1'));
    expect(resetBtn, findsOneWidget);
    expect(find.descendant(of: resetBtn, matching: find.byIcon(Icons.refresh_rounded)), findsOneWidget);

    // Tapping Reset commits an undo snapshot
    await tester.tap(resetBtn);
    await tester.pump();
    final undoBtn = tester.widget<IconButton>(find.byKey(const ValueKey('re_undo_btn')));
    expect(undoBtn.onPressed, isNotNull);

    // Selecting plate p1 collapses group cutouts
    await tester.tap(find.text('A.dng'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('re_mask_card_m1')), findsNothing);

    // Fullscreen toggle works cleanly
    await tester.tap(find.byKey(const ValueKey('re_fullscreen_btn')));
    await tester.pumpAndSettle();
    expect(find.byIcon(Icons.fullscreen_exit), findsOneWidget);
  });

  test('Round-144: ReMaskSpec serializes normalized 0..1 feather_in/feather_out and clamps 0..100%', () {
    final spec = ReMaskSpec(
      id: 'm144',
      name: 'Cutout 144',
      featherInPx: 75.0,
      featherOutPx: 100.0,
    );
    final json = spec.toJson();
    expect(json['feather_in'], closeTo(0.75, 1e-6));
    expect(json['feather_out'], closeTo(1.0, 1e-6));
    expect(json.containsKey('feather_in_px'), isFalse);

    final rt = ReMaskSpec.fromJson(json);
    expect(rt.featherInPx, closeTo(75.0, 1e-6));
    expect(rt.featherOutPx, closeTo(100.0, 1e-6));

    // Legacy fallback still clamps cleanly to 0..100
    final legacy = ReMaskSpec.fromJson(<String, dynamic>{
      'id': 'm_old',
      'feather_in_px': 150.0,
      'feather_out_px': 20.0,
    });
    expect(legacy.featherInPx, 100.0);
    expect(legacy.featherOutPx, 20.0);
  });

  test('Round-151: default curves have 3 points and default polygon has 4 canvas corners', () {
    final energy = defaultReEnergyCurve();
    expect(energy.points.length, 3);
    expect(energy.points[0].x, -6.0);
    expect(energy.points[1].x, 0.0);
    expect(energy.points[2].x, 6.0);

    final absorb = defaultReAbsorptionCurve();
    expect(absorb.points.length, 3);
    expect(absorb.points[0].x, 380.0);
    expect(absorb.points[1].x, 580.0);
    expect(absorb.points[2].x, 780.0);

    final corners = defaultRePolygonVertices();
    expect(corners.length, 4);
    expect((corners[0].x, corners[0].y), (0.0, 0.0));
    expect((corners[1].x, corners[1].y), (1.0, 0.0));
    expect((corners[2].x, corners[2].y), (1.0, 1.0));
    expect((corners[3].x, corners[3].y), (0.0, 1.0));

    final mask = ReMaskSpec(
      id: 'poly1',
      name: 'Cutout 1',
      vertices: [
        const RePolygonVertex(x: 0.1, y: 0.2, smooth: true),
        const RePolygonVertex(x: 0.9, y: 0.2, smooth: false),
        const RePolygonVertex(x: 0.5, y: 0.8, smooth: true),
      ],
    );
    expect(mask.hasPolygon, isTrue);
    expect(mask.hasValidMask, isTrue);
    final rt = ReMaskSpec.fromJson(mask.toJson());
    expect(rt.vertices.length, 3);
    expect(rt.vertices[0].smooth, isTrue);
    expect(rt.vertices[1].smooth, isFalse);
    expect(rt.vertices[2].x, closeTo(0.5, 1e-6));
  });

  test('Round-152: duplicateGroup deep-clones children, masks, and transforms', () {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng', offsetX: 0.15);
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng', scale: 1.2);
    final m1 = ReMaskSpec(
      id: 'm1',
      name: '镂空 1',
      vertices: defaultRePolygonVertices(),
      featherInPx: 0.25,
    );
    final g1 = ReGroupNode(
      id: 'g1',
      name: '编组 1',
      children: [p1, p2],
      masks: [m1],
      maskStrength: 0.75,
      offsetY: -0.1,
    );
    final proj = RawEngineerProject(id: 're_dup_g', name: 'PM_RE_DUP_G', nodes: [g1]);
    final dup = proj.duplicateGroup('g1');
    expect(dup, isNotNull);
    expect(dup!.project.nodes.length, 2);
    expect(dup.project.plateCount, 4);
    expect(dup.clonedPlateIdToSourceId.length, 2);
    expect(dup.clonedPlateIdToSourceId.values.toSet(), {'p1', 'p2'});
    final clonedGroup = dup.project.findGroup(dup.newGroupId)!;
    expect(clonedGroup.maskStrength, closeTo(0.75, 1e-6));
    expect(clonedGroup.offsetY, closeTo(-0.1, 1e-6));
    expect(clonedGroup.masks.length, 1);
    expect(clonedGroup.masks.first.id, isNot('m1'));
    expect(clonedGroup.masks.first.featherInPx, closeTo(0.25, 1e-6));
  });

  testWidgets('Round-152: cutout row auto-collapses when unselected, has no expand_more chevron, and group duplicate works', (tester) async {
    final p1 = RePlateNode(id: 'p1', name: 'A.dng', sourceFileName: 'A.dng');
    final p2 = RePlateNode(id: 'p2', name: 'B.dng', sourceFileName: 'B.dng');
    final m1 = ReMaskSpec(id: 'm1', name: '镂空 1', vertices: defaultRePolygonVertices());
    final g1 = ReGroupNode(id: 'g1', name: '编组 1', children: [p1, p2], masks: [m1]);
    final proj = RawEngineerProject(id: 're_r152', name: 'PM_RE_R152', nodes: [g1]);

    await tester.pumpWidget(_wrapApp(RawEngineerPage(
      initialProject: proj,
      baselineProject: proj,
      existingLibraryItemId: 'lib_r152',
      resolvedPathsByPlateId: const {'p1': 'A.dng', 'p2': 'B.dng'},
      onOpenForTest: true,
    )));
    await tester.pump();

    // No expand_more chevron anywhere on cutout row
    expect(find.byIcon(Icons.expand_more), findsNothing);

    // Select group first -> cutout row is visible but collapsed (no feather slider)
    await tester.tap(find.byKey(const ValueKey('re_group_row_g1')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('re_mask_card_m1')), findsOneWidget);
    expect(find.textContaining('羽化'), findsNothing);

    // Select cutout -> expands sliders
    await tester.tap(find.text('镂空 1'));
    await tester.pumpAndSettle();
    expect(find.textContaining('羽化'), findsOneWidget);

    // Select group header again -> cutout collapses immediately
    await tester.tap(find.text('编组 1'));
    await tester.pumpAndSettle();
    expect(find.textContaining('羽化'), findsNothing);

    // Duplicate group button exists and clones the group
    expect(find.byKey(const ValueKey('re_group_duplicate_g1')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('re_group_duplicate_g1')));
    await tester.pump();
    expect(find.byIcon(Icons.layers_outlined), findsNWidgets(2));
  });

  test('Round-153: ReMaskSpec is polygon-only (no legacy alpha_base64) and maskStrength defaults to 0.95', () {
    final g = ReGroupNode(id: 'g153', name: 'G');
    expect(g.maskStrength, closeTo(0.95, 1e-6));
    final m = ReMaskSpec(id: 'm153', name: '镂空 1', vertices: defaultRePolygonVertices());
    final j = m.toJson();
    expect(j.containsKey('alpha_base64'), isFalse);
    expect(j.containsKey('mask_width'), isFalse);
    expect(j.containsKey('mask_height'), isFalse);
    expect(ReMaskSpec.fromJson(j).hasValidMask, isTrue);
  });
}

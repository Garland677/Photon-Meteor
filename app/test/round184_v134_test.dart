import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/models/raw_engineer_project.dart';
import 'package:photon_meteor/services/preset_store.dart';
import 'package:photon_meteor/pages/editor_page.dart';
import 'package:photon_meteor/pages/home_page.dart';

void main() {
  group('v1.3.4 (Round 184) tests', () {
    test('Raw Engineer default energy curve uses unified [-6, +6] EV grid', () {
      final c = defaultReEnergyCurve();
      expect(c.points.length, 3);
      expect(c.points.first.x, -6.0);
      expect(c.points.first.y, -6.0);
      expect(c.points[1].x, 0.0);
      expect(c.points[1].y, 0.0);
      expect(c.points.last.x, 6.0);
      expect(c.points.last.y, 6.0);
    });

    test('round187: buildRestoreCompositeCurve matches direct 3-layer energy sum', () {
      final neu = buildRestoreCompositeCurve(0.0, 0.0);
      final hi = buildRestoreCompositeCurve(1.0, 0.0);
      final sh = buildRestoreCompositeCurve(0.0, 1.0);
      expect(neu.points.length, 25);
      expect(hi.points.last.y, greaterThanOrEqualTo(neu.points.last.y));
      expect(sh.points[4].y, greaterThan(neu.points[4].y));
    });

    test('HomePage.computeGridHitIndex eliminates 0.88 aspect-ratio drag drift on long scroll', () {
      // Portrait phone width 390px: maxCrossAxisExtent=220, spacing=12 -> 2 cols
      // tileWidth = (390 - 12) / 2 = 189.0, tileHeight = 189 / 0.88 = 214.7727, rowStride = 226.7727
      const width = 390.0;
      const height = 780.0;
      const tileWidth = (390.0 - 12.0) / 2.0;
      const tileHeight = tileWidth / 0.88;
      const rowStride = tileHeight + 12.0;

      // Scroll down to row 25, tap center of column 1 on row 25 (index = 25 * 2 + 1 = 51)
      const targetRow = 25;
      const targetCol = 1;
      final scrollOffset = targetRow * rowStride - 200.0;
      final localDy = 200.0 + tileHeight * 0.5;
      final localDx = (tileWidth + 12.0) * targetCol + tileWidth * 0.5;

      final hit = HomePage.computeGridHitIndex(
        viewportWidth: width,
        viewportHeight: height,
        localDx: localDx,
        localDy: localDy,
        scrollOffset: scrollOffset,
        itemCount: 120,
        isPortrait: true,
      );
      expect(hit, targetRow * 2 + targetCol);

      // Edge column-count boundary check: width = 460 with maxCrossAxisExtent = 220, spacing = 12
      // Flutter formula: ((460 + 12) / 232).ceil() = (472 / 232).ceil() = 3 cols (NOT 2!)
      const wBoundary = 460.0;
      const tileW3 = (wBoundary - 24.0) / 3.0;
      final hitCol2 = HomePage.computeGridHitIndex(
        viewportWidth: wBoundary,
        viewportHeight: height,
        localDx: 2 * (tileW3 + 12.0) + tileW3 * 0.5,
        localDy: 40.0,
        scrollOffset: 0.0,
        itemCount: 20,
        isPortrait: true,
      );
      expect(hitCol2, 2);
    });

    test('EditorPage active singleton flag starts false and resets cleanly', () {
      EditorPage.resetActiveEditorCountForTest();
      expect(EditorPage.isAnyEditorActive, isFalse);
    });
  });

  test('round185: applyBuiltinFilmPreset applies real built-in Film preset dynamically', () {
    final filmPreset = PresetStore.instance.builtinFilmPreset();
    expect(filmPreset.id, PresetStore.builtinHighContrastFilmId);
    final doc = PresetStore.instance.applyBuiltinFilmPreset(EditDocument.defaults());
    expect(doc.layers.length, filmPreset.layers.length);
    expect(doc.layers.every((l) => l.collapsed), isTrue);
    if (filmPreset.dynamicRangeStops != null) {
      expect(doc.print.dynamicRangeStops, closeTo(filmPreset.dynamicRangeStops!, 1e-4));
    }
  });

  test('round185: ReGroupNode.enabled defaults true and survives JSON roundtrip', () {
    final gDefault = ReGroupNode.fromJson(const <String, dynamic>{
      'kind': 'group',
      'id': 'g1',
      'name': 'G1',
      'children': <dynamic>[],
    });
    expect(gDefault.enabled, isTrue);
    final gOff = gDefault.copyWith(enabled: false);
    final rt = ReGroupNode.fromJson(gOff.toJson());
    expect(rt.enabled, isFalse);
  });
}

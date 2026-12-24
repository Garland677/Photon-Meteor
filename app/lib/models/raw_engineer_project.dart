import 'dart:convert';
import 'dart:math' as math;

import 'curve_math.dart';
import 'edit_document.dart';

const int kRawEngineerMaxPlates = 50;
const int kRawEngineerMaxGroupDepth = 3;

/// Single vertex of a closed polygon/spline cutout in normalized canvas coordinates.
class RePolygonVertex {
  const RePolygonVertex({
    required this.x,
    required this.y,
    this.smooth = false,
  });

  final double x;
  final double y;
  final bool smooth;

  RePolygonVertex copyWith({double? x, double? y, bool? smooth}) => RePolygonVertex(
        x: x ?? this.x,
        y: y ?? this.y,
        smooth: smooth ?? this.smooth,
      );

  Map<String, dynamic> toJson() => <String, dynamic>{
        'x': x.clamp(-4.0, 5.0),
        'y': y.clamp(-4.0, 5.0),
        'smooth': smooth,
      };

  factory RePolygonVertex.fromJson(Map<String, dynamic> json) => RePolygonVertex(
        x: ((json['x'] as num?)?.toDouble() ?? 0.5).clamp(-4.0, 5.0),
        y: ((json['y'] as num?)?.toDouble() ?? 0.5).clamp(-4.0, 5.0),
        smooth: json['smooth'] as bool? ?? false,
      );
}

/// Default 4-corner full-canvas polygon vertices for a newly created cutout.
List<RePolygonVertex> defaultRePolygonVertices() => const <RePolygonVertex>[
      RePolygonVertex(x: 0.0, y: 0.0),
      RePolygonVertex(x: 1.0, y: 0.0),
      RePolygonVertex(x: 1.0, y: 1.0),
      RePolygonVertex(x: 0.0, y: 1.0),
    ];

/// Interactive closed polygon/spline cutout mask attached to a Raw Engineer Group node.
class ReMaskSpec {
  const ReMaskSpec({
    required this.id,
    this.name = '',
    this.vertices = const <RePolygonVertex>[],
    this.strength = 1.0,
    this.featherInPx = 0.0,
    this.featherOutPx = 0.0,
    this.gradientStrength = 0.0,
    this.gradientAngleDeg = 0.0,
    this.invert = false,
  });

  final String id;
  final String name;
  final List<RePolygonVertex> vertices;
  final double strength;
  final double featherInPx;
  final double featherOutPx;
  final double gradientStrength;
  final double gradientAngleDeg;
  final bool invert;

  bool get hasPolygon => vertices.length >= 3;
  bool get hasValidMask => hasPolygon;

  ReMaskSpec copyWith({
    String? id,
    String? name,
    List<RePolygonVertex>? vertices,
    double? strength,
    double? featherInPx,
    double? featherOutPx,
    double? gradientStrength,
    double? gradientAngleDeg,
    bool? invert,
  }) =>
      ReMaskSpec(
        id: id ?? this.id,
        name: name ?? this.name,
        vertices: vertices ?? this.vertices,
        strength: strength ?? this.strength,
        featherInPx: featherInPx ?? this.featherInPx,
        featherOutPx: featherOutPx ?? this.featherOutPx,
        gradientStrength: gradientStrength ?? this.gradientStrength,
        gradientAngleDeg: gradientAngleDeg ?? this.gradientAngleDeg,
        invert: invert ?? this.invert,
      );

  Map<String, dynamic> toJson() => <String, dynamic>{
        'id': id,
        'name': name,
        'vertices': vertices.map((v) => v.toJson()).toList(),
        'strength': strength.clamp(0.0, 1.0),
        'feather_in': (featherInPx / 100.0).clamp(0.0, 1.0),
        'feather_out': (featherOutPx / 100.0).clamp(0.0, 1.0),
        'gradient_strength': gradientStrength.clamp(0.0, 1.0),
        'gradient_angle_deg': gradientAngleDeg.clamp(-180.0, 180.0),
        'invert': invert,
      };

  factory ReMaskSpec.fromJson(Map<String, dynamic> json) => ReMaskSpec(
        id: json['id'] as String? ?? 'mask_${DateTime.now().microsecondsSinceEpoch}',
        name: json['name'] as String? ?? '',
        vertices: (json['vertices'] as List<dynamic>? ?? const <dynamic>[])
            .whereType<Map<String, dynamic>>()
            .map(RePolygonVertex.fromJson)
            .toList(),
        strength: ((json['strength'] as num?)?.toDouble() ?? 1.0).clamp(0.0, 1.0),
        featherInPx: (json['feather_in'] != null
                ? ((json['feather_in'] as num).toDouble() * 100.0)
                : ((json['feather_in_px'] as num?)?.toDouble() ?? 0.0))
            .clamp(0.0, 100.0),
        featherOutPx: (json['feather_out'] != null
                ? ((json['feather_out'] as num).toDouble() * 100.0)
                : ((json['feather_out_px'] as num?)?.toDouble() ?? 0.0))
            .clamp(0.0, 100.0),
        gradientStrength: ((json['gradient_strength'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 1.0),
        gradientAngleDeg: ((json['gradient_angle_deg'] as num?)?.toDouble() ?? 0.0).clamp(-180.0, 180.0),
        invert: json['invert'] as bool? ?? false,
      );
}

/// Default identity energy curve `y = x` over [-6, +6] EV (standard 3 points).
Curve1D defaultReEnergyCurve() => Curve1D(
      points: const <CurvePoint>[
        CurvePoint(x: -6.0, y: -6.0),
        CurvePoint(x: 0.0, y: 0.0),
        CurvePoint(x: 6.0, y: 6.0),
      ],
    );

/// Builds the read-only composite 3-layer Restore curve over `[-6, +6]` EV by summing
/// the exact linear energies of the 3 Raw Engineer preset layers:
/// `E_out = 2^c1(x) + 2^c2(x) + 2^c3(x)`, `y = log2(E_out)`.
Curve1D buildRestoreCompositeCurve(double highlights, double shadows) {
  final hi = highlights.isFinite ? highlights.clamp(-1.0, 1.0) : 0.0;
  final sh = shadows.isFinite ? shadows.clamp(-1.0, 1.0) : 0.0;
  final yA = (0.75 + 0.25 * hi).clamp(0.0, 1.0);
  final yB = (0.63 + 0.0625 * hi).clamp(0.0, 1.0);
  final yD = (0.37 + 0.25 * sh).clamp(0.0, 1.0);
  final yC = (0.42 + 0.0625 * sh).clamp(0.0, 1.0);

  double toEv(double u) => -6.0 + 12.0 * u;

  final c1 = Curve1D(
    points: <CurvePoint>[
      CurvePoint(x: toEv(0.50), y: toEv(0.00)),
      CurvePoint(x: toEv(0.75), y: toEv(yA)),
      CurvePoint(x: toEv(1.00), y: toEv(1.00)),
    ],
  );
  final c2 = Curve1D(
    points: <CurvePoint>[
      CurvePoint(x: toEv(0.25), y: toEv(0.00)),
      CurvePoint(x: toEv(0.50), y: toEv(yC)),
      CurvePoint(x: toEv(0.75), y: toEv(yB)),
      CurvePoint(x: toEv(1.00), y: toEv(0.75)),
    ],
  );
  final c3 = Curve1D(
    points: <CurvePoint>[
      CurvePoint(x: toEv(0.00), y: toEv(0.00)),
      CurvePoint(x: toEv(0.50), y: toEv(yD)),
      CurvePoint(x: toEv(1.00), y: toEv(0.50)),
    ],
  );

  const samples = 25;
  final pts = <CurvePoint>[];
  for (var i = 0; i < samples; i++) {
    final x = -6.0 + 12.0 * (i / (samples - 1));
    final e1 = math.pow(2.0, evaluateCurvePchip(c1, x, CurveExtrapolation.tangent).clamp(-24.0, 24.0)).toDouble();
    final e2 = math.pow(2.0, evaluateCurvePchip(c2, x, CurveExtrapolation.tangent).clamp(-24.0, 24.0)).toDouble();
    final e3 = math.pow(2.0, evaluateCurvePchip(c3, x, CurveExtrapolation.tangent).clamp(-24.0, 24.0)).toDouble();
    final y = (math.log(math.max(e1 + e2 + e3, 1e-12)) / math.ln2).clamp(-6.0, 6.0);
    pts.add(CurvePoint(x: x, y: y));
  }
  return Curve1D(points: pts);
}

/// Default zero-absorption spectral filter curve over 380–780 nm (standard 3 points).
Curve1D defaultReAbsorptionCurve() => Curve1D(
      points: const <CurvePoint>[
        CurvePoint(x: 380.0, y: 0.0),
        CurvePoint(x: 580.0, y: 0.0),
        CurvePoint(x: 780.0, y: 0.0),
      ],
    );

/// Base node in the Raw Engineer stacking tree.
sealed class ReNode {
  const ReNode({
    required this.id,
    required this.name,
  });

  final String id;
  final String name;

  Map<String, dynamic> toJson({Map<String, String>? resolvedPaths});

  factory ReNode.fromJson(Map<String, dynamic> json) {
    final kind = json['kind'] as String? ?? 'plate';
    if (kind == 'group') {
      return ReGroupNode.fromJson(json);
    }
    return RePlateNode.fromJson(json);
  }
}

/// A single RAW/image negative plate in the Raw Engineer stack.
class RePlateNode extends ReNode {
  RePlateNode({
    required super.id,
    required super.name,
    required this.sourceFileName,
    this.sourcePath = '',
    this.sourceItemId = '',
    this.quarterTurns = 0,
    Curve1D? energyCurve,
    this.offsetX = 0.0,
    this.offsetY = 0.0,
    this.scale = 1.0,
    this.rotationDeg = 0.0,
    this.flipX = false,
    this.flipY = false,
    this.enabled = true,
  }) : energyCurve = energyCurve ?? defaultReEnergyCurve();

  /// Original file name used to resolve the source image across devices (PMCamera prioritized).
  final String sourceFileName;

  /// Last known local file path (updated on resolve/save).
  final String sourcePath;

  /// Optional library item ID hint (for fast local lookup).
  final String sourceItemId;

  final int quarterTurns;
  final Curve1D energyCurve;
  final double offsetX;
  final double offsetY;
  final double scale;
  final double rotationDeg;
  final bool flipX;
  final bool flipY;
  final bool enabled;

  RePlateNode copyWith({
    String? id,
    String? name,
    String? sourceFileName,
    String? sourcePath,
    String? sourceItemId,
    int? quarterTurns,
    Curve1D? energyCurve,
    double? offsetX,
    double? offsetY,
    double? scale,
    double? rotationDeg,
    bool? flipX,
    bool? flipY,
    bool? enabled,
  }) =>
      RePlateNode(
        id: id ?? this.id,
        name: name ?? this.name,
        sourceFileName: sourceFileName ?? this.sourceFileName,
        sourcePath: sourcePath ?? this.sourcePath,
        sourceItemId: sourceItemId ?? this.sourceItemId,
        quarterTurns: quarterTurns ?? this.quarterTurns,
        energyCurve: energyCurve ?? this.energyCurve,
        offsetX: offsetX ?? this.offsetX,
        offsetY: offsetY ?? this.offsetY,
        scale: scale ?? this.scale,
        rotationDeg: rotationDeg ?? this.rotationDeg,
        flipX: flipX ?? this.flipX,
        flipY: flipY ?? this.flipY,
        enabled: enabled ?? this.enabled,
      );

  @override
  Map<String, dynamic> toJson({Map<String, String>? resolvedPaths}) => <String, dynamic>{
        'kind': 'plate',
        'id': id,
        'name': name,
        'source_file_name': sourceFileName,
        'source_path': resolvedPaths?[id] ?? sourcePath,
        'source_item_id': sourceItemId,
        'quarter_turns': quarterTurns,
        'energy_curve': energyCurve.toJson(),
        'offset_x': offsetX,
        'offset_y': offsetY,
        'scale': scale.clamp(0.1, 8.0),
        'rotation_deg': rotationDeg.clamp(-180.0, 180.0),
        'flip_x': flipX,
        'flip_y': flipY,
        'enabled': enabled,
      };

  factory RePlateNode.fromJson(Map<String, dynamic> json) {
    final curveRaw = json['energy_curve'];
    Curve1D curve = defaultReEnergyCurve();
    if (curveRaw is Map<String, dynamic>) {
      final parsed = Curve1D.fromJson(curveRaw);
      if (parsed.points.length >= 2) curve = parsed;
    }
    return RePlateNode(
      id: json['id'] as String? ?? 'plate_${DateTime.now().microsecondsSinceEpoch}',
      name: json['name'] as String? ?? (json['source_file_name'] as String? ?? 'Plate'),
      sourceFileName: json['source_file_name'] as String? ?? '',
      sourcePath: json['source_path'] as String? ?? '',
      sourceItemId: json['source_item_id'] as String? ?? '',
      quarterTurns: (json['quarter_turns'] as num?)?.toInt() ?? 0,
      energyCurve: curve,
      offsetX: (json['offset_x'] as num?)?.toDouble() ?? 0.0,
      offsetY: (json['offset_y'] as num?)?.toDouble() ?? 0.0,
      scale: ((json['scale'] as num?)?.toDouble() ?? 1.0).clamp(0.1, 8.0),
      rotationDeg: ((json['rotation_deg'] as num?)?.toDouble() ?? 0.0).clamp(-180.0, 180.0),
      flipX: json['flip_x'] as bool? ?? false,
      flipY: json['flip_y'] as bool? ?? false,
      enabled: json['enabled'] as bool? ?? true,
    );
  }
}

/// A group container with a 380–780nm spectral absorption filter and polygon cutout masks.
/// Visually displayed with its header BELOW its member nodes (top-to-bottom lightplate stacking).
class ReGroupNode extends ReNode {
  ReGroupNode({
    required super.id,
    required super.name,
    Curve1D? absorptionCurve,
    this.masks = const <ReMaskSpec>[],
    this.maskStrength = 0.95,
    this.offsetX = 0.0,
    this.offsetY = 0.0,
    this.scale = 1.0,
    this.rotationDeg = 0.0,
    this.flipX = false,
    this.enabled = true,
    this.children = const <ReNode>[],
  }) : absorptionCurve = absorptionCurve ?? defaultReAbsorptionCurve();

  final Curve1D absorptionCurve;
  final List<ReMaskSpec> masks;
  /// Shared physical stencil blocking strength (`0.0..1.0`, default `0.95`).
  /// Cutout regions remain 100% open; blocked area outside cutouts transmits `(1 - maskStrength)`.
  final double maskStrength;
  final double offsetX;
  final double offsetY;
  final double scale;
  final double rotationDeg;
  final bool flipX;
  final bool enabled;
  final List<ReNode> children;

  bool get hasNonTrivialFilter {
    if (absorptionCurve.points.length < 2) return false;
    var minY = absorptionCurve.points.first.y;
    var maxY = minY;
    for (final p in absorptionCurve.points) {
      if (p.y < minY) minY = p.y;
      if (p.y > maxY) maxY = p.y;
    }
    return (maxY - minY) > 0.002;
  }

  bool get hasActiveMasks => masks.any((m) => m.hasValidMask) && maskStrength > 0.0;

  bool get hasNonIdentityTransform =>
      offsetX.abs() > 1e-4 ||
      offsetY.abs() > 1e-4 ||
      (scale - 1.0).abs() > 1e-4 ||
      rotationDeg.abs() > 1e-3 ||
      flipX;

  ReGroupNode copyWith({
    String? id,
    String? name,
    Curve1D? absorptionCurve,
    List<ReMaskSpec>? masks,
    double? maskStrength,
    double? offsetX,
    double? offsetY,
    double? scale,
    double? rotationDeg,
    bool? flipX,
    bool? enabled,
    List<ReNode>? children,
  }) =>
      ReGroupNode(
        id: id ?? this.id,
        name: name ?? this.name,
        absorptionCurve: absorptionCurve ?? this.absorptionCurve,
        masks: masks ?? this.masks,
        maskStrength: maskStrength ?? this.maskStrength,
        offsetX: offsetX ?? this.offsetX,
        offsetY: offsetY ?? this.offsetY,
        scale: scale ?? this.scale,
        rotationDeg: rotationDeg ?? this.rotationDeg,
        flipX: flipX ?? this.flipX,
        enabled: enabled ?? this.enabled,
        children: children ?? this.children,
      );

  @override
  Map<String, dynamic> toJson({Map<String, String>? resolvedPaths}) => <String, dynamic>{
        'kind': 'group',
        'id': id,
        'name': name,
        'absorption_curve': absorptionCurve.toJson(),
        'masks': masks.map((m) => m.toJson()).toList(),
        'mask_strength': maskStrength.clamp(0.0, 1.0),
        'offset_x': offsetX,
        'offset_y': offsetY,
        'scale': scale.clamp(0.1, 8.0),
        'rotation_deg': rotationDeg.clamp(-180.0, 180.0),
        'flip_x': flipX,
        'enabled': enabled,
        'children': children.map((c) => c.toJson(resolvedPaths: resolvedPaths)).toList(),
      };

  factory ReGroupNode.fromJson(Map<String, dynamic> json) {
    final curveRaw = json['absorption_curve'];
    Curve1D curve = defaultReAbsorptionCurve();
    if (curveRaw is Map<String, dynamic>) {
      final parsed = Curve1D.fromJson(curveRaw);
      if (parsed.points.length >= 2) curve = parsed;
    }
    return ReGroupNode(
      id: json['id'] as String? ?? 'group_${DateTime.now().microsecondsSinceEpoch}',
      name: json['name'] as String? ?? 'Group',
      absorptionCurve: curve,
      masks: (json['masks'] as List<dynamic>? ?? const <dynamic>[])
          .whereType<Map<String, dynamic>>()
          .map(ReMaskSpec.fromJson)
          .toList(),
      maskStrength: ((json['mask_strength'] as num?)?.toDouble() ?? 0.95).clamp(0.0, 1.0),
      offsetX: (json['offset_x'] as num?)?.toDouble() ?? 0.0,
      offsetY: (json['offset_y'] as num?)?.toDouble() ?? 0.0,
      scale: ((json['scale'] as num?)?.toDouble() ?? 1.0).clamp(0.1, 8.0),
      rotationDeg: ((json['rotation_deg'] as num?)?.toDouble() ?? 0.0).clamp(-180.0, 180.0),
      flipX: json['flip_x'] as bool? ?? false,
      enabled: json['enabled'] as bool? ?? true,
      children: (json['children'] as List<dynamic>? ?? const <dynamic>[])
          .whereType<Map<String, dynamic>>()
          .map(ReNode.fromJson)
          .toList(),
    );
  }
}

/// Flattened display entry for rendering the top-to-bottom Raw Engineer list
/// where each Group's header bar sits BELOW its children with indentation per nesting depth.
class ReDisplayEntry {
  const ReDisplayEntry({
    required this.node,
    required this.depth,
    required this.parentGroupId,
    required this.indexInParent,
    required this.ancestorGroupIds,
  });

  final ReNode node;
  final int depth;
  final String? parentGroupId;
  final int indexInParent;
  final List<String> ancestorGroupIds;

  bool get isGroup => node is ReGroupNode;
  bool get isPlate => node is RePlateNode;
}

/// Complete `.pmre` Raw Engineer project file model.
class RawEngineerProject {
  const RawEngineerProject({
    required this.id,
    required this.name,
    this.version = 1,
    this.createdAtMs = 0,
    this.updatedAtMs = 0,
    this.nodes = const <ReNode>[],
  });

  final String id;
  final String name;
  final int version;
  final int createdAtMs;
  final int updatedAtMs;
  final List<ReNode> nodes;

  List<RePlateNode> get allPlates {
    final out = <RePlateNode>[];
    void walk(List<ReNode> list) {
      for (final n in list) {
        if (n is RePlateNode) {
          out.add(n);
        } else if (n is ReGroupNode) {
          walk(n.children);
        }
      }
    }

    walk(nodes);
    return out;
  }

  List<ReGroupNode> get allGroups {
    final out = <ReGroupNode>[];
    void walk(List<ReNode> list) {
      for (final n in list) {
        if (n is ReGroupNode) {
          walk(n.children);
          out.add(n);
        }
      }
    }

    walk(nodes);
    return out;
  }

  int get plateCount => allPlates.length;

  /// Flattened UI list in post-order for groups: children appear above their group header.
  List<ReDisplayEntry> flattenForDisplay() {
    final out = <ReDisplayEntry>[];
    void walk(List<ReNode> list, int depth, String? parentId, List<String> ancestors) {
      for (int i = 0; i < list.length; i++) {
        final n = list[i];
        if (n is RePlateNode) {
          out.add(ReDisplayEntry(
            node: n,
            depth: depth,
            parentGroupId: parentId,
            indexInParent: i,
            ancestorGroupIds: ancestors,
          ));
        } else if (n is ReGroupNode) {
          final nextAncestors = <String>[...ancestors, n.id];
          walk(n.children, depth + 1, n.id, nextAncestors);
          out.add(ReDisplayEntry(
            node: n,
            depth: depth + 1,
            parentGroupId: parentId,
            indexInParent: i,
            ancestorGroupIds: ancestors,
          ));
        }
      }
    }

    walk(nodes, 0, null, const <String>[]);
    return out;
  }

  ReNode? findNode(String id) {
    ReNode? walk(List<ReNode> list) {
      for (final n in list) {
        if (n.id == id) return n;
        if (n is ReGroupNode) {
          final found = walk(n.children);
          if (found != null) return found;
        }
      }
      return null;
    }

    return walk(nodes);
  }

  RePlateNode? findPlate(String id) {
    final n = findNode(id);
    return n is RePlateNode ? n : null;
  }

  ReGroupNode? findGroup(String id) {
    final n = findNode(id);
    return n is ReGroupNode ? n : null;
  }

  /// Returns how many levels of groups exist inside `node` (0 for a plate, 1 for a leaf group, etc.).
  static int subtreeGroupDepth(ReNode node) {
    if (node is RePlateNode) return 0;
    final g = node as ReGroupNode;
    int maxChild = 0;
    for (final c in g.children) {
      maxChild = math.max(maxChild, subtreeGroupDepth(c));
    }
    return 1 + maxChild;
  }

  /// Returns the nesting depth of the container holding `groupId` (1 for a root group, 2 for child group, etc.).
  int groupDepthOf(String groupId) {
    int walk(List<ReNode> list, int depth) {
      for (final n in list) {
        if (n is ReGroupNode) {
          if (n.id == groupId) return depth + 1;
          final d = walk(n.children, depth + 1);
          if (d > 0) return d;
        }
      }
      return 0;
    }

    return walk(nodes, 0);
  }

  RawEngineerProject copyWith({
    String? id,
    String? name,
    int? version,
    int? createdAtMs,
    int? updatedAtMs,
    List<ReNode>? nodes,
  }) =>
      RawEngineerProject(
        id: id ?? this.id,
        name: name ?? this.name,
        version: version ?? this.version,
        createdAtMs: createdAtMs ?? this.createdAtMs,
        updatedAtMs: updatedAtMs ?? this.updatedAtMs,
        nodes: nodes ?? this.nodes,
      );

  /// Updates a single plate by ID in place.
  RawEngineerProject updatePlate(String plateId, RePlateNode Function(RePlateNode) transform) {
    List<ReNode> walk(List<ReNode> list) => list
        .map((n) {
          if (n is RePlateNode && n.id == plateId) {
            return transform(n);
          }
          if (n is ReGroupNode) {
            return n.copyWith(children: walk(n.children));
          }
          return n;
        })
        .toList();
    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: walk(nodes),
    );
  }

  /// Updates a single group by ID in place.
  RawEngineerProject updateGroup(String groupId, ReGroupNode Function(ReGroupNode) transform) {
    List<ReNode> walk(List<ReNode> list) => list
        .map((n) {
          if (n is ReGroupNode) {
            final updatedChildren = walk(n.children);
            final g = n.copyWith(children: updatedChildren);
            return g.id == groupId ? transform(g) : g;
          }
          return n;
        })
        .toList();
    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: walk(nodes),
    );
  }

  /// Appends new plates to the bottom of the root stack (capped at [kRawEngineerMaxPlates]).
  RawEngineerProject appendPlates(List<RePlateNode> extra) {
    final remaining = kRawEngineerMaxPlates - plateCount;
    if (remaining <= 0 || extra.isEmpty) return this;
    final toAdd = extra.take(remaining).toList();
    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: <ReNode>[...nodes, ...toAdd],
    );
  }

  /// Deletes a plate by ID and removes any groups that become empty.
  /// Will not delete the last remaining plate in the project.
  RawEngineerProject deletePlate(String plateId) {
    if (plateCount <= 1) return this;
    List<ReNode> walk(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (n is RePlateNode) {
          if (n.id != plateId) out.add(n);
        } else if (n is ReGroupNode) {
          final nextChildren = walk(n.children);
          if (nextChildren.isNotEmpty) {
            out.add(n.copyWith(children: nextChildren));
          }
        }
      }
      return out;
    }

    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: walk(nodes),
    );
  }

  /// Ungroups a group node: deletes the group wrapper and splices its children in place.
  RawEngineerProject ungroup(String groupId) {
    List<ReNode> walk(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (n is ReGroupNode) {
          if (n.id == groupId) {
            out.addAll(n.children);
          } else {
            out.add(n.copyWith(children: walk(n.children)));
          }
        } else {
          out.add(n);
        }
      }
      return out;
    }

    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: walk(nodes),
    );
  }

  /// Checks whether grouping [selectedIds] respects the max 3-level group nesting limit.
  bool canGroupNodes(Set<String> selectedIds) {
    if (selectedIds.isEmpty) return false;
    final entries = flattenForDisplay();
    final matched = entries.where((e) => selectedIds.contains(e.node.id)).toList();
    if (matched.isEmpty) return false;
    // Filter out nodes whose ancestor is also selected
    final topSelected = matched
        .where((e) => !e.ancestorGroupIds.any(selectedIds.contains))
        .toList();
    if (topSelected.isEmpty) return false;
    final targetParentId = topSelected.first.parentGroupId;
    final targetDepth = targetParentId == null ? 0 : groupDepthOf(targetParentId);
    int maxSubDepth = 0;
    for (final e in topSelected) {
      maxSubDepth = math.max(maxSubDepth, subtreeGroupDepth(e.node));
    }
    return (targetDepth + 1 + maxSubDepth) <= kRawEngineerMaxGroupDepth;
  }

  /// Groups the specified node IDs into a new [ReGroupNode] inserted at the first selected node's position.
  /// Returns `null` if nesting would exceed [kRawEngineerMaxGroupDepth].
  RawEngineerProject? groupNodes(
    Set<String> selectedIds, {
    required String newGroupId,
    required String newGroupName,
  }) {
    if (!canGroupNodes(selectedIds)) return null;
    final entries = flattenForDisplay();
    final topSelected = entries
        .where((e) =>
            selectedIds.contains(e.node.id) &&
            !e.ancestorGroupIds.any(selectedIds.contains))
        .toList();
    if (topSelected.isEmpty) return null;

    final topIds = topSelected.map((e) => e.node.id).toSet();
    final anchorId = topSelected.first.node.id;
    final extracted = <ReNode>[];

    // Collect extracted nodes in display/stack order
    void collect(List<ReNode> list) {
      for (final n in list) {
        if (topIds.contains(n.id)) {
          extracted.add(n);
        } else if (n is ReGroupNode) {
          collect(n.children);
        }
      }
    }

    collect(nodes);
    if (extracted.isEmpty) return null;

    final newGroup = ReGroupNode(
      id: newGroupId,
      name: newGroupName,
      children: extracted,
    );

    List<ReNode> rebuild(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (n.id == anchorId) {
          out.add(newGroup);
        } else if (topIds.contains(n.id)) {
          continue;
        } else if (n is ReGroupNode) {
          final nextChildren = rebuild(n.children);
          if (nextChildren.isNotEmpty) {
            out.add(n.copyWith(children: nextChildren));
          }
        } else {
          out.add(n);
        }
      }
      return out;
    }

    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: rebuild(nodes),
    );
  }

  /// Moves one or more top-level/selected nodes into the end of [targetGroupId].
  /// Returns `null` if moving would create a cycle or exceed [kRawEngineerMaxGroupDepth].
  RawEngineerProject? moveNodesIntoGroup(Set<String> draggedIds, String targetGroupId) {
    if (draggedIds.isEmpty || draggedIds.contains(targetGroupId)) return null;
    final targetDepth = groupDepthOf(targetGroupId);
    if (targetDepth <= 0) return null;

    final entries = flattenForDisplay();
    final targetEntry = entries.where((e) => e.node.id == targetGroupId).firstOrNull;
    if (targetEntry == null) return null;
    // Prevent cycle: cannot drag an ancestor group into its own descendant
    if (targetEntry.ancestorGroupIds.any(draggedIds.contains)) return null;

    final topDragged = entries
        .where((e) =>
            draggedIds.contains(e.node.id) &&
            !e.ancestorGroupIds.any(draggedIds.contains))
        .toList();
    if (topDragged.isEmpty) return null;

    int maxSubDepth = 0;
    for (final e in topDragged) {
      maxSubDepth = math.max(maxSubDepth, subtreeGroupDepth(e.node));
    }
    if (targetDepth + maxSubDepth > kRawEngineerMaxGroupDepth) return null;

    final topIds = topDragged.map((e) => e.node.id).toSet();
    final extracted = <ReNode>[];

    List<ReNode> removeDragged(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (topIds.contains(n.id)) {
          extracted.add(n);
        } else if (n is ReGroupNode) {
          final nextChildren = removeDragged(n.children);
          if (nextChildren.isNotEmpty || n.id == targetGroupId) {
            out.add(n.copyWith(children: nextChildren));
          }
        } else {
          out.add(n);
        }
      }
      return out;
    }

    final without = removeDragged(nodes);
    if (extracted.isEmpty) return null;

    List<ReNode> appendToTarget(List<ReNode> list) => list
        .map((n) {
          if (n is ReGroupNode) {
            if (n.id == targetGroupId) {
              return n.copyWith(children: <ReNode>[...n.children, ...extracted]);
            }
            return n.copyWith(children: appendToTarget(n.children));
          }
          return n;
        })
        .toList();

    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: appendToTarget(without),
    );
  }

  /// Reorders [draggedIds] to appear before or after [targetNodeId] inside the target's parent container.
  /// Returns `null` if invalid or exceeds [kRawEngineerMaxGroupDepth].
  RawEngineerProject? reorderNodesRelativeTo(
    Set<String> draggedIds,
    String targetNodeId, {
    required bool insertAfter,
  }) {
    if (draggedIds.isEmpty || draggedIds.contains(targetNodeId)) return null;
    final entries = flattenForDisplay();
    final targetEntry = entries.where((e) => e.node.id == targetNodeId).firstOrNull;
    if (targetEntry == null) return null;
    if (targetEntry.ancestorGroupIds.any(draggedIds.contains)) return null;

    final topDragged = entries
        .where((e) =>
            draggedIds.contains(e.node.id) &&
            !e.ancestorGroupIds.any(draggedIds.contains))
        .toList();
    if (topDragged.isEmpty) return null;

    final targetParentDepth =
        targetEntry.parentGroupId == null ? 0 : groupDepthOf(targetEntry.parentGroupId!);
    int maxSubDepth = 0;
    for (final e in topDragged) {
      maxSubDepth = math.max(maxSubDepth, subtreeGroupDepth(e.node));
    }
    if (targetParentDepth + maxSubDepth > kRawEngineerMaxGroupDepth) return null;

    final topIds = topDragged.map((e) => e.node.id).toSet();
    final extracted = <ReNode>[];

    List<ReNode> removeDragged(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (topIds.contains(n.id)) {
          extracted.add(n);
        } else if (n is ReGroupNode) {
          final nextChildren = removeDragged(n.children);
          if (nextChildren.isNotEmpty || n.id == targetNodeId || n.id == targetEntry.parentGroupId) {
            out.add(n.copyWith(children: nextChildren));
          }
        } else {
          out.add(n);
        }
      }
      return out;
    }

    final without = removeDragged(nodes);
    if (extracted.isEmpty) return null;

    List<ReNode> insertNearTarget(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (n.id == targetNodeId) {
          if (!insertAfter) out.addAll(extracted);
          out.add(n);
          if (insertAfter) out.addAll(extracted);
        } else if (n is ReGroupNode) {
          out.add(n.copyWith(children: insertNearTarget(n.children)));
        } else {
          out.add(n);
        }
      }
      return out;
    }

    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: insertNearTarget(without),
    );
  }


  ReDisplayEntry? findEntry(String id) {
    for (final e in flattenForDisplay()) {
      if (e.node.id == id) return e;
    }
    return null;
  }

  /// Duplicates a single plate node right below the original in the same container (root or group).
  /// Returns `null` if the plate is not found or [kRawEngineerMaxPlates] is reached.
  ({RawEngineerProject project, String newPlateId})? duplicatePlate(String plateId) {
    if (allPlates.length >= kRawEngineerMaxPlates) return null;
    final newId = 'plate_${DateTime.now().microsecondsSinceEpoch}_${allPlates.length}';
    bool inserted = false;

    List<ReNode> walk(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (n is RePlateNode && n.id == plateId) {
          out.add(n);
          final cloned = n.copyWith(
            id: newId,
            energyCurve: Curve1D(
              points: n.energyCurve.points
                  .map((p) => CurvePoint(x: p.x, y: p.y))
                  .toList(),
            ),
          );
          out.add(cloned);
          inserted = true;
        } else if (n is ReGroupNode) {
          out.add(n.copyWith(children: walk(n.children)));
        } else {
          out.add(n);
        }
      }
      return out;
    }

    final nextNodes = walk(nodes);
    if (!inserted) return null;
    return (
      project: copyWith(
        updatedAtMs: DateTime.now().millisecondsSinceEpoch,
        nodes: nextNodes,
      ),
      newPlateId: newId,
    );
  }

  /// Deep-duplicates [groupId] including all nested subgroups, child plates, cutouts,
  /// filter curves, and transforms, inserting the clone adjacent to the original group.
  /// Returns `null` if [groupId] is not found or cloning would exceed [kRawEngineerMaxPlates].
  ({RawEngineerProject project, String newGroupId, Map<String, String> clonedPlateIdToSourceId})?
      duplicateGroup(String groupId) {
    final target = findGroup(groupId);
    if (target == null) return null;

    int countPlates(ReNode node) {
      if (node is RePlateNode) return 1;
      if (node is ReGroupNode) {
        var total = 0;
        for (final c in node.children) {
          total += countPlates(c);
        }
        return total;
      }
      return 0;
    }

    final addedPlates = countPlates(target);
    if (allPlates.length + addedPlates > kRawEngineerMaxPlates) return null;

    final baseTs = DateTime.now().microsecondsSinceEpoch;
    var seq = 0;
    final clonedPlateIdToSourceId = <String, String>{};

    ReMaskSpec cloneMask(ReMaskSpec m) {
      seq++;
      return m.copyWith(
        id: 'mask_${baseTs}_$seq',
        vertices: m.vertices
            .map((v) => RePolygonVertex(x: v.x, y: v.y, smooth: v.smooth))
            .toList(),
      );
    }

    ReNode cloneNode(ReNode node) {
      if (node is RePlateNode) {
        seq++;
        final newPlateId = 'plate_${baseTs}_$seq';
        clonedPlateIdToSourceId[newPlateId] = node.id;
        return node.copyWith(
          id: newPlateId,
          energyCurve: Curve1D(
            points: node.energyCurve.points
                .map((p) => CurvePoint(x: p.x, y: p.y))
                .toList(),
          ),
        );
      }
      final g = node as ReGroupNode;
      seq++;
      final newGrpId = 'grp_${baseTs}_$seq';
      return g.copyWith(
        id: newGrpId,
        absorptionCurve: Curve1D(
          points: g.absorptionCurve.points
              .map((p) => CurvePoint(x: p.x, y: p.y))
              .toList(),
        ),
        masks: g.masks.map(cloneMask).toList(),
        children: g.children.map(cloneNode).toList(),
      );
    }

    String? newRootGroupId;
    bool inserted = false;

    List<ReNode> walk(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (n is ReGroupNode && n.id == groupId) {
          out.add(n);
          final cloned = cloneNode(n) as ReGroupNode;
          newRootGroupId = cloned.id;
          out.add(cloned);
          inserted = true;
        } else if (n is ReGroupNode) {
          out.add(n.copyWith(children: walk(n.children)));
        } else {
          out.add(n);
        }
      }
      return out;
    }

    final nextNodes = walk(nodes);
    if (!inserted || newRootGroupId == null) return null;
    return (
      project: copyWith(
        updatedAtMs: DateTime.now().millisecondsSinceEpoch,
        nodes: nextNodes,
      ),
      newGroupId: newRootGroupId!,
      clonedPlateIdToSourceId: clonedPlateIdToSourceId,
    );
  }

  /// Moves [draggedIds] (as a contiguous block in visual order) into [targetParentGroupId]
  /// (`null` for root) at [targetIndex] (clamped to the destination list length after removal).
  /// Automatically prunes groups that become empty and enforces [kRawEngineerMaxGroupDepth].
  RawEngineerProject? moveNodesToSlot({
    required Set<String> draggedIds,
    required String? targetParentGroupId,
    required int targetIndex,
  }) {
    if (draggedIds.isEmpty) return null;
    final flat = flattenForDisplay();
    final draggedEntries = flat.where((e) => draggedIds.contains(e.node.id)).toList();
    if (draggedEntries.isEmpty) return null;

    // Exclude descendants whose ancestor is already in draggedIds
    final topDragged = <ReDisplayEntry>[];
    for (final e in draggedEntries) {
      if (!e.ancestorGroupIds.any(draggedIds.contains)) {
        topDragged.add(e);
      }
    }
    if (topDragged.isEmpty) return null;

    // Prevent dropping a group into itself or its own descendant
    if (targetParentGroupId != null) {
      String? cur = targetParentGroupId;
      while (cur != null) {
        if (topDragged.any((e) => e.node.id == cur)) return null;
        cur = findEntry(cur)?.parentGroupId;
      }
    }

    // Check max nesting depth
    final targetParentDepth =
        targetParentGroupId == null ? 0 : groupDepthOf(targetParentGroupId);
    int maxSubDepth = 0;
    for (final e in topDragged) {
      maxSubDepth = math.max(maxSubDepth, subtreeGroupDepth(e.node));
    }
    if (targetParentDepth + maxSubDepth > kRawEngineerMaxGroupDepth) return null;

    final topIds = topDragged.map((e) => e.node.id).toSet();
    final extracted = <ReNode>[];

    int removedBeforeTarget = 0;
    final List<ReNode> originalTargetList;
    if (targetParentGroupId == null) {
      originalTargetList = nodes;
    } else {
      final grp = findEntry(targetParentGroupId)?.node;
      if (grp is! ReGroupNode) return null;
      originalTargetList = grp.children;
    }
    for (var i = 0; i < originalTargetList.length && i < targetIndex; i++) {
      if (topIds.contains(originalTargetList[i].id)) {
        removedBeforeTarget++;
      }
    }

    List<ReNode> removeDragged(List<ReNode> list) {
      final out = <ReNode>[];
      for (final n in list) {
        if (topIds.contains(n.id)) {
          extracted.add(n);
        } else if (n is ReGroupNode) {
          final nextChildren = removeDragged(n.children);
          if (nextChildren.isNotEmpty || n.id == targetParentGroupId) {
            out.add(n.copyWith(children: nextChildren));
          }
        } else {
          out.add(n);
        }
      }
      return out;
    }

    final without = removeDragged(nodes);
    if (extracted.isEmpty) return null;

    final adjustedIndex = (targetIndex - removedBeforeTarget).clamp(0, 1 << 20);

    List<ReNode> insertIntoTarget(List<ReNode> list, String? currentParentId) {
      if (currentParentId == targetParentGroupId) {
        final out = List<ReNode>.from(list);
        final idx = adjustedIndex.clamp(0, out.length);
        out.insertAll(idx, extracted);
        return out;
      }
      return list.map((n) {
        if (n is ReGroupNode) {
          return n.copyWith(children: insertIntoTarget(n.children, n.id));
        }
        return n;
      }).toList();
    }

    return copyWith(
      updatedAtMs: DateTime.now().millisecondsSinceEpoch,
      nodes: insertIntoTarget(without, null),
    );
  }

  Map<String, dynamic> toJson({Map<String, String>? resolvedPaths}) => <String, dynamic>{
        'version': version,
        'id': id,
        'name': name,
        'created_at_ms': createdAtMs,
        'updated_at_ms': updatedAtMs,
        'nodes': nodes.map((n) => n.toJson(resolvedPaths: resolvedPaths)).toList(),
      };

  /// Serializes to the JSON string expected by Rust `ReProjectSpec` (with resolved local paths).
  String toRustProjectJson(Map<String, String> resolvedPathsByPlateId) =>
      jsonEncode(<String, dynamic>{
        'nodes': nodes.map((n) => n.toJson(resolvedPaths: resolvedPathsByPlateId)).toList(),
      });

  String toPrettyJson() => const JsonEncoder.withIndent('  ').convert(toJson());

  factory RawEngineerProject.fromJson(Map<String, dynamic> json) => RawEngineerProject(
        id: json['id'] as String? ?? 're_${DateTime.now().millisecondsSinceEpoch}',
        name: json['name'] as String? ?? 'PM_RE',
        version: (json['version'] as num?)?.toInt() ?? 1,
        createdAtMs: (json['created_at_ms'] as num?)?.toInt() ?? DateTime.now().millisecondsSinceEpoch,
        updatedAtMs: (json['updated_at_ms'] as num?)?.toInt() ?? DateTime.now().millisecondsSinceEpoch,
        nodes: (json['nodes'] as List<dynamic>? ?? const <dynamic>[])
            .whereType<Map<String, dynamic>>()
            .map(ReNode.fromJson)
            .toList(),
      );

  static RawEngineerProject? tryParseJson(String raw) {
    try {
      final decoded = jsonDecode(raw);
      if (decoded is Map<String, dynamic>) {
        return RawEngineerProject.fromJson(decoded);
      }
    } catch (_) {}
    return null;
  }
}

use crate::schema::{Curve1D, CurvePoint};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExtrapolationMode {
    /// Linearly extend past endpoints using the endpoint first derivative (used for luma / Curve A).
    Tangent,
    /// Clamp flat past endpoints and clamp output to [min, max] (used for Curve B / Filter curves).
    HorizontalClamp { min: f32, max: f32 },
}

fn sorted_unique_points(curve: &Curve1D) -> Vec<CurvePoint> {
    let mut pts = curve.points.clone();
    pts.retain(|p| p.x.is_finite() && p.y.is_finite());
    pts.sort_by(|a, b| a.x.total_cmp(&b.x));
    let mut clean: Vec<CurvePoint> = Vec::with_capacity(pts.len());
    for pt in pts {
        if let Some(last) = clean.last_mut() {
            if (pt.x - last.x).abs() < 1e-6 {
                *last = pt;
                continue;
            }
        }
        clean.push(pt);
    }
    clean
}

/// Computes strictly mirror-symmetric chord-length Catmull-Rom cubic Hermite tangents
/// with natural clamped boundary conditions for smooth, round control-point transitions.
fn compute_symmetric_tangents(pts: &[CurvePoint]) -> Vec<f32> {
    let n = pts.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![0.0];
    }
    if n == 2 {
        let slope = (pts[1].y - pts[0].y) / (pts[1].x - pts[0].x).max(1e-6);
        return vec![slope, slope];
    }

    let mut d = vec![0.0_f32; n];
    for k in 1..(n - 1) {
        let span = (pts[k + 1].x - pts[k - 1].x).max(1e-6);
        d[k] = (pts[k + 1].y - pts[k - 1].y) / span;
    }

    let delta_first = (pts[1].y - pts[0].y) / (pts[1].x - pts[0].x).max(1e-6);
    let delta_last = (pts[n - 1].y - pts[n - 2].y) / (pts[n - 1].x - pts[n - 2].x).max(1e-6);
    d[0] = clamp_natural_endpoint(delta_first, d[1]);
    d[n - 1] = clamp_natural_endpoint(delta_last, d[n - 2]);
    d
}

fn clamp_natural_endpoint(delta: f32, neighbor_d: f32) -> f32 {
    if delta.abs() <= 1e-8 {
        return 0.0;
    }
    let raw = 0.5 * (3.0 * delta - neighbor_d);
    if delta > 0.0 {
        raw.clamp(0.0, 2.5 * delta)
    } else {
        raw.clamp(2.5 * delta, 0.0)
    }
}

/// Evaluates a 1D curve using symmetric monotone cubic Hermite interpolation and endpoint extrapolation.
pub fn evaluate_curve(curve: &Curve1D, x: f32, mode: ExtrapolationMode) -> f32 {
    let pts = sorted_unique_points(curve);
    let raw = if pts.is_empty() {
        0.0
    } else if pts.len() == 1 {
        pts[0].y
    } else {
        let tangents = compute_symmetric_tangents(&pts);
        let first = pts[0];
        let last = pts[pts.len() - 1];

        if x <= first.x {
            match mode {
                ExtrapolationMode::Tangent => first.y + tangents[0] * (x - first.x),
                ExtrapolationMode::HorizontalClamp { .. } => first.y,
            }
        } else if x >= last.x {
            match mode {
                ExtrapolationMode::Tangent => last.y + tangents[pts.len() - 1] * (x - last.x),
                ExtrapolationMode::HorizontalClamp { .. } => last.y,
            }
        } else {
            let idx = pts
                .partition_point(|p| p.x <= x)
                .saturating_sub(1)
                .min(pts.len() - 2);
            let p0 = pts[idx];
            let p1 = pts[idx + 1];
            let h = (p1.x - p0.x).max(1e-6);
            let t = ((x - p0.x) / h).clamp(0.0, 1.0);
            let t2 = t * t;
            let t3 = t2 * t;

            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10 = t3 - 2.0 * t2 + t;
            let h01 = -2.0 * t3 + 3.0 * t2;
            let h11 = t3 - t2;

            h00 * p0.y + h10 * h * tangents[idx] + h01 * p1.y + h11 * h * tangents[idx + 1]
        }
    };

    match mode {
        ExtrapolationMode::Tangent => raw,
        ExtrapolationMode::HorizontalClamp { min, max } => raw.clamp(min, max),
    }
}

/// Bakes a 1D curve into a uniformly sampled lookup table over [x_min, x_max].
pub fn bake_curve_lut(
    curve: &Curve1D,
    x_min: f32,
    x_max: f32,
    samples: usize,
    mode: ExtrapolationMode,
) -> Vec<f32> {
    let n = samples.max(2);
    (0..n)
        .map(|i| {
            let t = i as f32 / (n - 1) as f32;
            let x = x_min + (x_max - x_min) * t;
            evaluate_curve(curve, x, mode)
        })
        .collect()
}

/// Unwraps circular hue control points (`y in [0, 1]`) along shortest circular arcs so
/// smooth Hermite interpolation crosses the `0.0 / 1.0` red boundary without sweeping
/// backwards through green/cyan.
fn unwrap_circular_hue_curve(curve: &Curve1D) -> Curve1D {
    let mut pts = sorted_unique_points(curve);
    if pts.len() >= 2 {
        pts[0].y = pts[0].y.rem_euclid(1.0);
        for i in 1..pts.len() {
            let prev = pts[i - 1].y;
            let mut cur = pts[i].y.rem_euclid(1.0);
            while cur - prev > 0.5 {
                cur -= 1.0;
            }
            while cur - prev < -0.5 {
                cur += 1.0;
            }
            pts[i].y = cur;
        }
    }
    Curve1D { points: pts }
}

/// Evaluates a circular hue curve (`[0, 1]` wrapping at red `0.0 == 1.0`) via shortest-arc
/// unwrapping followed by smooth Hermite interpolation and `rem_euclid(1.0)`.
pub fn evaluate_circular_hue_curve(curve: &Curve1D, x: f32) -> f32 {
    let unwrapped = unwrap_circular_hue_curve(curve);
    let raw = evaluate_curve(
        &unwrapped,
        x,
        ExtrapolationMode::HorizontalClamp {
            min: -8.0,
            max: 9.0,
        },
    );
    raw.rem_euclid(1.0)
}

/// Bakes a circular hue curve (`Curve B`) into a uniformly sampled `[0, 1)` lookup table
/// over `[x_min, x_max]` without rainbow wrap-around artifacts.
pub fn bake_circular_hue_curve_lut(
    curve: &Curve1D,
    x_min: f32,
    x_max: f32,
    samples: usize,
) -> Vec<f32> {
    let unwrapped = unwrap_circular_hue_curve(curve);
    let n = samples.max(2);
    (0..n)
        .map(|i| {
            let t = i as f32 / (n - 1) as f32;
            let x = x_min + (x_max - x_min) * t;
            evaluate_curve(
                &unwrapped,
                x,
                ExtrapolationMode::HorizontalClamp {
                    min: -8.0,
                    max: 9.0,
                },
            )
            .rem_euclid(1.0)
        })
        .collect()
}

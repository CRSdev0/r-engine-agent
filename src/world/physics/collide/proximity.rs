//! Distances between the sharp boundaries used by spatial queries.
use glam::{DVec3, Vec3};
use std::sync::{Arc, OnceLock};
use super::{contacts, cylinder, poly, sat, support, Pose, Shape};

/// Signed witness distance and a certified lower limit on separation along the outward target normal.
pub(crate) struct Proximity {
    pub distance: f64,
    pub plane_gap: f64,
    pub normal: DVec3,
    pub target: DVec3,
}

/// Playing-client query-boundaries: the moving shape keeps every nonzero axis of its override.
pub(crate) fn query_primitive(shape: Shape) -> Shape {
    let (half, kind) = match &shape {
        Shape::Box { half } => (*half, 0),
        Shape::Wedge { half } => (*half, 1),
        Shape::CornerWedge { half } => (*half, 2),
        Shape::Cylinder { r: 0.0, half_len } if half_len.is_finite() && *half_len >= 0.0 => {
            if *half_len == 0.0 { return Shape::Ball { r: 0.0 }; }
            return Shape::Box { half: Vec3::X * *half_len };
        }
        _ => return shape,
    };
    if !half.is_finite() || half.min_element() != 0.0 { return shape; }
    let active = half.cmpgt(Vec3::ZERO);
    let mask = active.bitmask();
    match mask.count_ones() {
        0 => Shape::Ball { r: 0.0 },
        1 => Shape::Box { half },
        _ => {
            // Keep each distinct projected unit polygon once across all cast sizes.
            static SHEETS: [[OnceLock<Arc<super::Hull>>; 3]; 3] =
                [const { [const { OnceLock::new() }; 3] }; 3];
            let axis = ((!mask) & 7).trailing_zeros() as usize;
            let unit = SHEETS[kind][axis].get_or_init(|| {
                let template = match kind {
                    1 => Shape::Wedge { half: Vec3::ONE },
                    2 => Shape::CornerWedge { half: Vec3::ONE },
                    _ => Shape::Box { half: Vec3::ONE },
                };
                let frame = poly::Frame::new(&template, &Pose::IDENTITY);
                let placed = poly::Placed::new(&template, &frame, &Pose::IDENTITY, Vec3::ZERO);
                let vertices = (0..placed.count() as u32).map(|i| Vec3::select(active, placed.vertex(i).as_vec3(), Vec3::ZERO).as_dvec3()).collect();
                Arc::new(super::Hull::query_sheet(vertices, DVec3::AXES[axis]))
            });
            Shape::Hull { hull: Arc::clone(unit), scale: Vec3::select(active, half, Vec3::ONE) }
        }
    }
}

/// Return the last separating axis before normalization and the actual target witness.
pub(crate) fn point_cast_axis(shape: &Shape, pose: &Pose, origin: DVec3, path: DVec3) -> Option<(f64, DVec3, DVec3)> {
    if !origin.is_finite() || !path.is_finite() || path == DVec3::ZERO || !contacts::valid(shape, pose) { return None; }
    let base = pose.pos.as_dvec3();
    let frame = poly::Frame::new(shape, pose);
    let target = poly::Placed::new(shape, &frame, pose, pose.pos);
    let (time, normal, witness) = support::point_cast(target, origin - base, path)?;
    Some((time, normal, base + witness))
}

pub(crate) fn point_cast(shape: &Shape, pose: &Pose, origin: DVec3, path: DVec3) -> Option<(f64, DVec3, DVec3)> {
    let (time, axis, point) = point_cast_axis(shape, pose, origin, path)?;
    Some((time, axis.try_normalize()?, point))
}

/// Both shapes are placed relative to the target. A moving ball of radius zero is a point ray.
pub(crate) fn proximity(
    a: &Shape, pa: &Pose, offset: DVec3, b: &Shape, pb: &Pose,
) -> Option<Proximity> {
    boundary_distance(a, pa, offset, b, pb, false)
}

/// The exact closest-feature normal gives the derivative along a grazing cast's search interval.
pub(crate) fn closest_features(a: &Shape, pa: &Pose, offset: DVec3, b: &Shape, pb: &Pose) -> Option<Proximity> {
    boundary_distance(a, pa, offset, b, pb, true)
}

fn boundary_distance(a: &Shape, pa: &Pose, offset: DVec3, b: &Shape, pb: &Pose, features: bool) -> Option<Proximity> {
    let moving_valid = match a {
        // Blockcast and Shapecast accept points, lines and sheets as moving boxes.
        Shape::Box { half } if half.min_element() == 0.0 && half.is_finite() => {
            contacts::valid(&Shape::Box { half: Vec3::ONE }, pa)
        }
        Shape::Cylinder { r, half_len: 0.0 } if *r > 0.0 && r.is_finite() => {
            contacts::valid(&Shape::Cylinder { r: *r, half_len: 1.0 }, pa)
        }
        Shape::Ball { r: 0.0 } => contacts::valid(&Shape::Ball { r: 1.0 }, pa),
        _ => contacts::valid(a, pa),
    };
    if !moving_valid || !contacts::valid(b, pb) || !offset.is_finite() {
        return None;
    }
    let origin = pb.pos.as_dvec3();
    let moving_frame = poly::Frame::new(a, pa);
    let mut moving = poly::Placed::new(a, &moving_frame, pa, pb.pos);
    moving.center += offset;
    let target_frame = poly::Frame::new(b, pb);
    let target = poly::Placed::new(b, &target_frame, pb, pb.pos);

    if let Shape::Ball { r } = a {
        let (raw, on_target, normal) = nearest_boundary(target, moving.center);
        let distance = raw - f64::from(*r);
        return Some(Proximity { distance, plane_gap: distance, normal, target: origin + on_target });
    }
    if let Shape::Box { half } = a && half.cmpgt(Vec3::ZERO).bitmask().count_ones() == 1 {
        let extent = moving.rot * half.as_dvec3();
        let start = moving.center - extent;
        let edge = 2.0 * extent;
        // The squared distance to a convex target has a monotone derivative along a
        // segment. The minimum may be an endpoint, a crossing, or an entire parallel edge.
        let mut lo = 0.0;
        let mut hi = 1.0;
        for _ in 0..54 {
            let t = (lo + hi) * 0.5;
            let p = start + t * edge;
            let (distance, nearest, normal) = nearest_boundary(target, p);
            if distance <= 0.0 {
                return Some(Proximity { distance, plane_gap: distance, normal, target: origin + nearest });
            }
            let slope = (p - nearest).dot(edge);
            if slope == 0.0 { lo = t; hi = t; break; }
            if slope < 0.0 { lo = t; } else { hi = t; }
        }
        let p = start + ((lo + hi) * 0.5) * edge;
        let (distance, nearest, normal) = nearest_boundary(target, p);
        let plane_gap = normal.dot(moving.support(-normal) - target.support(normal)).min(distance);
        return Some(Proximity { distance, plane_gap, normal, target: origin + nearest });
    }
    if let Shape::Ball { r } = b {
        let (raw, _, outward) = nearest_boundary(moving, target.center);
        let distance = raw - f64::from(*r);
        let normal = -outward;
        return Some(Proximity { distance, plane_gap: distance, normal, target: origin + target.center + normal * f64::from(*r) });
    }

    let hit = support::query(moving, target, f64::INFINITY, &mut false)?;
    let normal = (-hit.n).try_normalize()?;
    let gap_along = |n: DVec3| n.dot(moving.support(-n) - target.support(n));
    let distance = -hit.depth;
    let plane_gap = gap_along(normal).min(distance);
    let precision = ((moving.radius() + target.radius()) * 1e-12).max(1e-10);
    if distance <= 0.0 || (!features && distance - plane_gap <= precision) {
        return Some(Proximity { distance, plane_gap, normal, target: origin + hit.b });
    }

    // An iteration or repeated-vertex exit can give a loose upper bound. The closest features
    // determine the true distance for these pairs, including sides and rims of a finite cylinder.
    let (a, b) = if moving.faces() > 0 && target.faces() > 0 {
        let (a, b, _) = sat::closest(moving, target);
        (a, b)
    } else if matches!(moving.shape, Shape::Cylinder { .. }) && target.faces() > 0 {
        cylinder_poly_points(moving, target)
    } else if moving.faces() > 0 && matches!(target.shape, Shape::Cylinder { .. }) {
        let (b, a) = cylinder_poly_points(target, moving);
        (a, b)
    } else {
        return Some(Proximity { distance, plane_gap, normal, target: origin + hit.b });
    };
    let delta = a - b;
    let distance = delta.length();
    let direction = delta.normalize_or(normal);
    let plane_gap = gap_along(direction).min(distance);
    if plane_gap <= 0.0 && distance > precision && moving.faces() > 0 && target.faces() > 0
        && let Some(common) = poly_intersection(moving, target) {
        return Some(Proximity { distance: 0.0, plane_gap: 0.0, normal, target: origin + common });
    }
    Some(Proximity { distance, plane_gap, normal: direction, target: origin + b })
}

fn nearest_boundary(solid: poly::Placed<'_>, point: DVec3) -> (f64, DVec3, DVec3) {
    match solid.shape {
        Shape::Ball { r } => {
            let from_center = point - solid.center;
            let n = from_center.normalize_or(DVec3::Y);
            (from_center.length() - f64::from(*r), solid.center + n * f64::from(*r), n)
        }
        Shape::Box { half } if half.min_element() == 0.0 => {
            let local = solid.rot.transpose() * (point - solid.center);
            let half = half.as_dvec3();
            let nearest = solid.center + solid.rot * local.clamp(-half, half);
            let separation = point - nearest;
            (separation.length(), nearest, separation.normalize_or(solid.rot.y_axis))
        }
        Shape::Cylinder { .. } => {
            let (distance, n, _) = cylinder::signed_distance(solid, point);
            (distance, point - n * distance, n)
        }
        _ => {
            let (distance, boundary, n, _) = solid.nearest(point);
            (distance, boundary, n)
        }
    }
}

/// Compute the closest points only when the support simplex leaves the separation uncertain.
/// A closest point on the polyhedron lies on an edge or in the interior of a face.
fn cylinder_poly_points(cylinder: poly::Placed<'_>, solid: poly::Placed<'_>) -> (DVec3, DVec3) {
    if solid.nearest(cylinder.center).0 <= 0.0 { return (cylinder.center, cylinder.center); }

    let project = |point: DVec3| {
        let (distance, normal, _) = cylinder::signed_distance(cylinder, point);
        point - normal * distance.max(0.0)
    };
    let mut best = (f64::INFINITY, DVec3::ZERO, DVec3::ZERO);
    let mut keep = |cp: DVec3, pp: DVec3| {
        let squared = cp.distance_squared(pp);
        if squared < best.0 { best = (squared, cp, pp); }
    };

    for face in 0..solid.faces() {
        let n = solid.normal(face);
        let plane = solid.vertex(solid.indices(face)[0]);
        let near = cylinder.support(-n);
        let low = (near - plane).dot(n);
        if low >= 0.0 {
            let foot = near - n * low;
            if solid.on_face(face, foot, n) { keep(near, foot); }
        } else {
            let far = cylinder.support(n);
            let high = (far - plane).dot(n);
            if high >= 0.0 {
                let crossing = near.lerp(far, -low / (high - low));
                if solid.on_face(face, crossing, n) { return (crossing, crossing); }
            }
        }
    }

    for &(i, j) in solid.edges() {
        let start = solid.vertex(i);
        let edge = solid.vertex(j) - start;
        // The derivative of squared distance to a convex solid along a segment is monotone.
        // Clamping its zero includes endpoints, caps, sides, rims and edges through the cylinder.
        let mut lo = 0.0;
        let mut hi = 1.0;
        for _ in 0..54 {
            let t = (lo + hi) * 0.5;
            let pp = start + t * edge;
            let cp = project(pp);
            let derivative = (pp - cp).dot(edge);
            if derivative == 0.0 { lo = t; hi = t; break; }
            if derivative < 0.0 { lo = t; } else { hi = t; }
        }
        let pp = start + ((lo + hi) * 0.5) * edge;
        let cp = project(pp);
        if cp == pp { return (cp, pp); }
        keep(cp, pp);
    }
    (best.1, best.2)
}

/// A common point proves overlap when a closest-feature direction leaves a nonpositive plane gap.
/// Containment gives a vertex. Intersecting boundaries give an edge crossing the other face.
fn poly_intersection(a: poly::Placed<'_>, b: poly::Placed<'_>) -> Option<DVec3> {
    for (from, into) in [(a, b), (b, a)] {
        let v = from.vertex(0);
        if into.nearest(v).0 <= 0.0 { return Some(v); }
        for &(i, j) in from.edges() {
            let start = from.vertex(i);
            let finish = from.vertex(j);
            for face in 0..into.faces() {
                let n = into.normal(face);
                let base = into.vertex(into.indices(face)[0]);
                let low = n.dot(start - base);
                let high = n.dot(finish - base);
                if low == high || (low > 0.0 && high > 0.0) || (low < 0.0 && high < 0.0) { continue; }
                let point = start.lerp(finish, low / (low - high));
                if into.on_face(face, point, n) { return Some(point); }
            }
        }
    }
    None
}

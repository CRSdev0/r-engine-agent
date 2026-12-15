use super::contacts::Patch;
use super::poly::{Frame, Placed};
use super::{Manifold, Pose, Shape, contacts};
use glam::DVec3;

#[derive(Clone, Copy)]
enum Axis {
    A(usize),
    B(usize),
    Edge,
}

/// An almost-flat incident face can supply multiple valid witnesses on an edge's separating normal.
pub(super) fn flat_patch(a: Placed<'_>, b: Placed<'_>, n: DVec3, depth: f64, margin: f64, origin: glam::Vec3, out: &mut Manifold) -> bool {
    let (fa, fb) = (a.best_face(n), b.best_face(-n));
    if a.normal(fa).cross(n).length_squared() > 0.0001 || b.normal(fb).cross(n).length_squared() > 0.0001 {
        return false;
    }
    if depth > 0.0 && let (Shape::Box { half: ha }, Shape::Box { half: hb }) = (a.shape, b.shape)
        && !a.on_face(fa, b.center, n) && !b.on_face(fb, a.center, -n) {
        // Both centers overhang. A straight ledge can still support the entire incident
        // width along one tangent. Two partial extents meet at their supporting edge.
        let spans_width = |p: Placed<'_>, f: usize, h: DVec3, other: Placed<'_>, oh: DVec3| {
            let axis = f / 2;
            [(axis + 1) % 3, (axis + 2) % 3].into_iter().any(|i| {
                let t = p.rot.col(i);
                (other.center - p.center).dot(t).abs() + (other.rot.transpose() * t).abs().dot(oh) <= h[i]
            })
        };
        let (ha, hb) = (ha.as_dvec3(), hb.as_dvec3());
        if !spans_width(a, fa, ha, b, hb) && !spans_width(b, fb, hb, a, ha) { return false; }
    }
    let eps = (a.radius() + b.radius()) * 2e-11;
    if !contacts::clip(Patch::Face(a, fa), Patch::Face(b, fb), n, origin, margin, eps, out) { return false; }
    let deepest = out.points[..usize::from(out.len)].iter().map(|p| f64::from(p.depth)).fold(f64::NEG_INFINITY, f64::max);
    if (deepest - depth).abs() <= 4.0 * f64::from(f32::EPSILON) * (a.radius() + b.radius()) { return true; }
    out.len = 0;
    false
}

pub(super) fn collide(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    let (fa, fb) = (Frame::new(a, pa), Frame::new(b, pb));
    let a = Placed::new(a, &fa, pa, pa.pos);
    let b = Placed::new(b, &fb, pb, pa.pos);
    narrow(a, b, f64::from(margin), pa.pos, out)
}

pub(super) fn narrow(a: Placed<'_>, b: Placed<'_>, margin: f64, origin: glam::Vec3, out: &mut Manifold) -> bool {
    let scale = a.radius() + b.radius();
    let eps = scale * 2e-11;
    let boxes = match (a.shape, b.shape) {
        (Shape::Box { half: left }, Shape::Box { half: right }) => Some((left, right)),
        _ => None,
    };
    // Studio 0.747 overlap-exit: both wedge types leave a centered box by its negative local face in either order.
    let wedge_box = match (a.shape, b.shape) {
        (Shape::Box { .. }, Shape::Wedge { .. } | Shape::CornerWedge { .. }) => Some(true),
        (Shape::Wedge { .. } | Shape::CornerWedge { .. }, Shape::Box { .. }) => Some(false),
        _ => None,
    };
    let centered_wedge_box = if a.center == b.center { wedge_box } else { None };
    let wedge_face_rank = |axis| match (centered_wedge_box, axis) {
        (Some(true), Axis::A(i)) | (Some(false), Axis::B(i)) => i + 1,
        _ => 0,
    };
    let mut best = (f64::INFINITY, DVec3::X, Axis::Edge);
    let mut test = |n: DVec3, axis: Axis| {
        let (alo, ahi) = a.interval(n);
        let (blo, bhi) = b.interval(n);
        let forward = ahi - blo;
        let backward = bhi - alo;
        if forward.min(backward) < -margin - eps {
            return false;
        }
        let (d, n) = if matches!(axis, Axis::Edge) && backward < forward { (backward, -n) } else { (forward, n) };
        let tie = if matches!(axis, Axis::Edge) && !matches!(best.2, Axis::Edge) { scale * 4e-8 } else { eps };
        // The 0.05-stud box-ties controls take this high-aspect path. A centered face on B points back towards A.
        let centered_box_tie = boxes.is_some_and(|(left, right)| {
            let diff = (d - best.0).abs();
            let roundoff = (2.0 * f64::from(f32::EPSILON) * d.abs()).max(scale * 2e-13);
            if diff > roundoff || n.dot(b.center) != 0.0 || best.1.dot(b.center) != 0.0 {
                return false;
            }
            match (axis, best.2) {
                (Axis::A(i), Axis::A(j)) => i > j && (left[i / 2] == left[j / 2] || diff <= scale * 2e-13),
                (Axis::B(i), Axis::B(j)) => (i ^ 1) > (j ^ 1) && (right[i / 2] == right[j / 2] || diff <= scale * 2e-13),
                _ => false,
            }
        });
        let centered_wedge_tie = centered_wedge_box.is_some() && (d - best.0).abs() <= eps && wedge_face_rank(axis) > wedge_face_rank(best.2);
        // A wedge centred on a box along one axis only leaves by the box's negative face on that axis too. Studio 0.749,
        // fuzz round 008 seeds 1801, 1805 and 1711 (a wedge spawned at a floor's centre height, 8 or 0.5 studs along it):
        // the solver trace's contact rows point out of the floor's bottom and carry no force, so the wedge falls, where
        // the floor's top face held it up and slid it (217 studs at seed 1801).
        // The box's faces outrank the wedge's, and its negative face its positive one, as for a centred wedge.
        let plane_wedge_tie = wedge_box.is_some_and(|box_first| {
            let rank = |axis: Axis| match (box_first, axis) { (true, Axis::A(i)) | (false, Axis::B(i)) => i + 1, _ => 0 };
            (d - best.0).abs() <= eps && n.dot(best.1).abs() >= 1.0 - 1e-12 && n.dot(b.center) == 0.0 && rank(axis) > rank(best.2)
        });
        if d < best.0 - tie || (d < -eps && best.0 >= -eps) || centered_box_tie || centered_wedge_tie || plane_wedge_tie {
            best = (d, n, axis);
        }
        true
    };
    for i in 0..a.faces() {
        if !test(a.normal(i), Axis::A(i)) {
            return false;
        }
    }
    for i in 0..b.faces() {
        if !test(-b.normal(i), Axis::B(i)) {
            return false;
        }
    }
    if !a.directions(|x| {
        b.directions(|y| {
            let v = x.cross(y);
            let len = v.length_squared();
            if len <= 1e-26 {
                return true;
            }
            let n = v / len.sqrt();
            test(n, Axis::Edge)
        })
    }) {
        return false;
    }
    let (d, n, axis) = best;
    if (d < -eps || matches!(axis, Axis::Edge)) && flat_patch(a, b, n, d, margin, origin, out) { return true; }
    if d < -eps {
        // Common supporting features certify a plane gap directly, even when it is below float32 resolution.
        if contacts::clip(contacts::poly_patch(a, n, eps), contacts::poly_patch(b, -n, eps), n, origin, margin, eps, out) {
            return true;
        }
        // SAT gaps are distances between supporting planes. Near two separated corners the Euclidean gap is larger.
        let (wa, wb, id) = closest(a, b);
        let distance = wa.distance(wb);
        if distance > margin + eps {
            return false;
        }
        let normal = if distance < scale * 8e-8 || n.dot(wb - wa) <= 0.0 { n } else { (wb - wa) / distance };
        return contacts::single(origin, normal, (wa + wb) * 0.5, -distance, id, out);
    }
    let (ap, bp) = match axis {
        Axis::A(i) => (Patch::Face(a, i), Patch::Face(b, b.incident(-n, eps))),
        Axis::B(i) => (Patch::Face(a, a.incident(n, eps)), Patch::Face(b, i)),
        Axis::Edge => (contacts::poly_patch(a, n, eps), contacts::poly_patch(b, -n, eps)),
    };
    if contacts::clip(ap, bp, n, origin, margin, eps, out) {
        return true;
    }
    // At an edge tie the selected faces can have disjoint projections. The separating translation still fixes the normal exactly.
    let mut moved = b;
    moved.center += n * d;
    let (wa, wb, id) = closest(a, moved);
    // Coplanar sheets have no separating edge cross product in their plane.
    if a.faces() == 2 && b.faces() == 2 && d.abs() <= eps {
        let delta = wb - wa;
        let gap = delta.length();
        if gap > margin + eps {
            return false;
        }
        if gap > eps {
            return contacts::single(origin, delta / gap, (wa + wb) * 0.5, -gap, id, out);
        }
    }
    contacts::single(origin, n, (wa + wb - n * d) * 0.5, d, id, out)
}

pub(super) fn closest(a: Placed<'_>, b: Placed<'_>) -> (DVec3, DVec3, u32) {
    let mut best = (f64::INFINITY, DVec3::ZERO, DVec3::ZERO, 0);
    let mut keep = |p: DVec3, q: DVec3, i: u32, j: u32| {
        let d = p.distance_squared(q);
        if d < best.0 {
            best = (d, p, q, contacts::feature_id(i, j));
        }
    };
    for i in 0..a.count() as u32 {
        let p = a.vertex(i);
        let (_, q, _, j) = b.nearest(p);
        keep(p, q, a.vertex_id(i), j);
    }
    for j in 0..b.count() as u32 {
        let q = b.vertex(j);
        let (_, p, _, i) = a.nearest(q);
        keep(p, q, i, b.vertex_id(j));
    }
    // Endpoints are covered above. Skew edge interiors meet along their common perpendicular.
    for &(i, j) in a.edges() {
        let p = a.vertex(i);
        let u = a.vertex(j) - p;
        for &(k, l) in b.edges() {
            let q = b.vertex(k);
            let v = b.vertex(l) - q;
            let cross = u.cross(v);
            let det = cross.length_squared();
            if det <= 1e-28 * u.length_squared() * v.length_squared() {
                continue;
            }
            let delta = q - p;
            let s = delta.cross(v).dot(cross) / det;
            let t = delta.cross(u).dot(cross) / det;
            if (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t) {
                keep(p + s * u, q + t * v, a.edge_id(i, j), b.edge_id(k, l));
            }
        }
    }
    (best.1, best.2, best.3)
}

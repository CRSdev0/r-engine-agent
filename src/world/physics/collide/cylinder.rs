use super::contacts::{self, Patch};
use super::poly::{Frame, Placed, orthonormal};
use super::{Manifold, Pose, Shape, support};
use glam::{DMat3, DVec3, Vec3};

const RIM: f64 = Shape::CONTACT_RIM as f64;

pub(super) fn signed_distance(p: Placed<'_>, point: DVec3) -> (f64, DVec3, u32) {
    let (r, h) = p.cylinder_dimensions();
    let q = p.rot.transpose() * (point - p.center);
    let s = q.x.signum();
    let radial = DVec3::new(0.0, q.y, q.z);
    let len = radial.length();
    let side = radial.normalize_or(DVec3::Y);
    let x = q.x.abs() - h;
    let y = len - r;
    let cap = if s > 0.0 { 1 } else { 2 };
    let (d, n, id) = if x > 0.0 && y > 0.0 {
        let d = x.hypot(y);
        (d, (DVec3::X * (x * s) + side * y) / d, cap + 2)
    } else if x >= y {
        (x, DVec3::X * s, cap)
    } else {
        (y, side, 0)
    };
    (d, p.rot * n, id)
}

pub(super) fn ball(r: f32, pa: &Pose, shape: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    let frame = Frame::new(shape, pb);
    let p = Placed::new(shape, &frame, pb, pa.pos);
    let (distance, outward, id) = if matches!(shape, Shape::Cylinder { .. }) {
        signed_distance(p, DVec3::ZERO)
    } else {
        let (d, _, n, id) = p.nearest(DVec3::ZERO);
        (d, n, id)
    };
    let depth = f64::from(r) - distance;
    if depth < -f64::from(margin) {
        return false;
    }
    let n = -outward;
    contacts::single(pa.pos, n, n * (f64::from(r) - depth * 0.5), depth, id, out)
}

pub(super) fn ball_contact(point: DVec3, radius: f64, core: Placed<'_>, rim: f64, origin: Vec3, margin: f64, out: &mut Manifold) -> bool {
    let (distance, outward, id) = if let Shape::Ball { r } = core.shape {
        let delta = point - core.center;
        (delta.length() - f64::from(*r), delta.normalize_or(DVec3::NEG_X), 0)
    } else if matches!(core.shape, Shape::Cylinder { .. }) {
        signed_distance(core, point)
    } else {
        let (d, _, n, id) = core.nearest(point);
        (d, n, id)
    };
    let depth = radius + rim - distance;
    if depth < -margin {
        return false;
    }
    let n = -outward;
    contacts::single(origin, n, point + n * (radius - depth * 0.5), depth, id, out)
}

fn patch<'a>(p: Placed<'a>, n: DVec3) -> Patch<'a> {
    support_patch(p, n, 1e-9, 1e-11)
}

fn support_patch<'a>(p: Placed<'a>, n: DVec3, cap_sine: f64, side_sine: f64) -> Patch<'a> {
    let (r, h) = p.cylinder_dimensions();
    let x = p.rot.x_axis;
    let axial = n.dot(x);
    let radial = n - axial * x;
    let s = if axial >= 0.0 { 1.0 } else { -1.0 };
    let cap = if s > 0.0 { 0x100 } else { 0x200 };
    if radial.length_squared() < cap_sine * cap_sine {
        if r == 0.0 { return Patch::Point(p.center + x * (s * h), cap); }
        return Patch::Disk { center: p.center + x * (s * h), axis: x * s, tangent: p.rot.y_axis, r, id: cap };
    }
    let along = p.center + radial.normalize() * r;
    if axial.abs() < side_sine {
        if h == 0.0 { return Patch::Point(along, 0x300); }
        return Patch::Line { ends: [along - x * h, along + x * h], ids: [0x208, 0x108], id: 0x300 };
    }
    Patch::Point(along + x * (s * h), cap + 8)
}

/// Along a box axis the two solids are products of an interval and a disk or rectangle.
fn aligned_box(a: Placed<'_>, b: Placed<'_>, pa: &Pose, half: glam::Vec3, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    let relative_axis = b.rot.transpose() * a.rot.x_axis;
    let i = relative_axis.abs().max_position();
    if relative_axis.cross(DVec3::AXES[i]).length_squared() > 1e-26 {
        return None;
    }
    let h = half.as_dvec3();
    let (r, len) = a.cylinder_dimensions();
    let c = b.rot.transpose() * (a.center - b.center);
    let axial_sign = if c[i] < 0.0 { 1.0 } else { -1.0 };
    let axial_gap = c[i].abs() - h[i] - len;
    if axial_gap > margin + eps {
        return Some(false);
    }
    let mut toward = c.clamp(-h, h) - c;
    toward[i] = 0.0;
    let radial_distance = toward.length();
    let j = (i + 1) % 3;
    let k = (i + 2) % 3;
    let face = |axis, sign: f64| b.face_id(axis * 2 + usize::from(sign < 0.0));
    let (radial, radial_gap, box_feature) = if radial_distance > 0.0 {
        let mut feature = 0;
        for axis in [j, k] {
            if toward[axis] != 0.0 {
                feature |= face(axis, c[axis]);
            }
        }
        (toward / radial_distance, radial_distance - r, feature)
    } else {
        let side = if h[j] - c[j].abs() <= h[k] - c[k].abs() { j } else { k };
        let sign = if c[side] > 0.0 { -1.0 } else { 1.0 };
        (DVec3::AXES[side] * sign, -(r + h[side] - c[side].abs()), face(side, -sign))
    };
    if radial_gap > margin + eps {
        return Some(false);
    }
    let cap_id = |sign: f64| if relative_axis[i] * sign > 0.0 { 0x108 } else { 0x208 };
    if axial_gap > 0.0 && radial_gap > 0.0 {
        let gap = axial_gap.hypot(radial_gap);
        if gap > margin + eps {
            return Some(false);
        }
        let n = (DVec3::AXES[i] * (axial_sign * axial_gap) + radial * radial_gap) / gap;
        let wa = c + radial * r + DVec3::AXES[i] * (axial_sign * len);
        let id = contacts::feature_id(cap_id(axial_sign), box_feature | face(i, -axial_sign));
        return Some(contacts::single(pa.pos, b.rot * n, b.center + b.rot * (wa + n * (gap * 0.5)), -gap, id, out));
    }
    // Studio 0.747 overlap-exit: a centered radial face wins an equal cap depth in either collider order.
    let centered_tie = axial_gap == radial_gap && c[i] == 0.0 && radial.dot(c) == 0.0;
    if axial_gap >= radial_gap && !centered_tie {
        let n = b.rot.col(i) * axial_sign;
        let reference = i * 2 + usize::from(axial_sign > 0.0);
        return contacts::clip(patch(a, n), Patch::Face(b, reference), n, pa.pos, margin, eps, out).then_some(true);
    }
    let low = (c[i] - len).max(-h[i]);
    let high = (c[i] + len).min(h[i]);
    let count = if high > low { 2 } else { 1 };
    out.normal = (b.rot * radial).as_vec3();
    for (q, along) in [low, high].into_iter().take(count).enumerate() {
        let mut p = c + radial * (r + 0.5 * radial_gap);
        p[i] = along;
        let cylinder_id = if along == c[i] - len {
            cap_id(-1.0)
        } else if along == c[i] + len {
            cap_id(1.0)
        } else {
            0x300
        };
        let box_id = if along.abs() == h[i] { box_feature | face(i, along) } else { box_feature };
        out.points[q] = super::ContactPoint {
            pos: (pa.pos.as_dvec3() + b.center + b.rot * p).as_vec3(),
            depth: -radial_gap as f32,
            id: contacts::feature_id(cylinder_id, box_id),
        };
    }
    out.len = count as u8;
    Some(true)
}

fn parallel(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, out: &mut Manifold) -> bool {
    let (ra, ha) = a.cylinder_dimensions();
    let (rb, hb) = b.cylinder_dimensions();
    let x = a.rot.x_axis;
    let delta = b.center - a.center;
    let axial = delta.dot(x);
    let across = delta - axial * x;
    let dist = across.length();
    let side = across.normalize_or(a.rot.y_axis);
    let gap_x = axial.abs() - (ha + hb);
    let gap_r = dist - (ra + rb);
    let gap = if gap_x > 0.0 && gap_r > 0.0 { gap_x.hypot(gap_r) } else { gap_x.max(gap_r) };
    let eps = (a.radius() + b.radius()) * 2e-11;
    if gap > margin + eps {
        return false;
    }
    let cap = x * axial.signum();
    let n = if gap_x > 0.0 && gap_r > 0.0 {
        (cap * gap_x + side * gap_r) / gap
    } else if gap_x >= gap_r {
        cap
    } else {
        side
    };
    contacts::clip(patch(a, n), patch(b, -n), n, pa.pos, margin, eps, out)
}

/// A point buried by d in one face and at least d from every other face stays inside after any translation shorter than d.
/// This certifies the plane solution for a cylinder resting on a floor, including either cap and both ends of a generator.
fn plane(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    let mut best = (f64::INFINITY, 0, DVec3::ZERO, DVec3::ZERO);
    for f in 0..b.faces() {
        let n = -b.normal(f);
        let q = a.support(n);
        let depth = n.dot(q - b.vertex(b.indices(f)[0]));
        if depth < -margin - eps {
            return Some(false);
        }
        if depth < best.0 {
            best = (depth, f, n, q);
        }
    }
    let (d, f, n, p) = best;
    let clear = |q: DVec3| (0..b.faces()).all(|j| f == j || b.normal(j).dot(b.vertex(b.indices(j)[0]) - q) >= d.max(0.0) - eps);
    let source = patch(a, n);
    if !clear(p) {
        if matches!(source, Patch::Point(..)) {
            return None;
        }
        if !contacts::clip(source, Patch::Face(b, f), n, pa.pos, margin, eps, out) {
            return None;
        }
        let local = out.points[..out.len as usize].iter().map(|q| q.pos.as_dvec3() - pa.pos.as_dvec3() + n * f64::from(q.depth) * 0.5).sum::<DVec3>()
            / f64::from(out.len);
        if clear(local) {
            return Some(true);
        }
        out.len = 0;
        return None;
    }
    contacts::clip(source, Patch::Face(b, f), n, pa.pos, margin, eps, out).then_some(true)
}

fn vertex(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    for i in 0..b.count() as u32 {
        let p = b.vertex(i);
        let (distance, n, id) = signed_distance(a, p);
        if n.dot(p - b.support(-n)) > eps {
            continue;
        }
        if distance > margin + eps {
            return Some(false);
        }
        let other = contacts::poly_patch(b, -n, eps);
        if contacts::clip(patch(a, n), other, n, pa.pos, margin, eps, out) {
            return Some(true);
        }
        return Some(contacts::single(pa.pos, n, p - n * distance * 0.5, -distance, contacts::feature_id(id, i), out));
    }
    None
}

fn cap_against_cylinder(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    let (r, h) = a.cylinder_dimensions();
    for n in [a.rot.x_axis, -a.rot.x_axis] {
        let q = b.support(-n);
        let relative = q - a.center;
        let height = relative.dot(n);
        let d = h - height;
        if d < -margin - eps {
            return Some(false);
        }
        let radial = (relative - n * height).length();
        if height < -eps || r - radial < d.max(0.0) - eps {
            continue;
        }
        if contacts::clip(patch(a, n), patch(b, -n), n, pa.pos, margin, eps, out) {
            return Some(true);
        }
    }
    None
}

fn generators(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    let (ra, ha) = a.cylinder_dimensions();
    let (rb, hb) = b.cylinder_dimensions();
    let u = a.rot.x_axis;
    let v = b.rot.x_axis;
    let cross = u.cross(v);
    let det = cross.length_squared();
    if det < 1e-12 {
        return None;
    }
    let delta = b.center - a.center;
    let n = cross * (cross.dot(delta).signum() / det.sqrt());
    let d = ra + rb - delta.dot(n);
    if d < -margin - eps {
        return Some(false);
    }
    let s = delta.cross(v).dot(cross) / det;
    let t = delta.cross(u).dot(cross) / det;
    let left = ha - s.abs();
    let right = hb - t.abs();
    if left < 0.0 || right < 0.0 || d > ra.min(left) + rb.min(right) + eps {
        return None;
    }
    // The tangent balls at the two side witnesses certify the same minimum translation as their supporting planes.
    let p = a.center + u * s + n * (ra - d * 0.5);
    Some(contacts::single(pa.pos, n, p, d, contacts::feature_id(0x300, 0x300), out))
}

/// In the plane perpendicular to an edge, a cylinder projects to an ellipse plus a segment.
fn projected_minima(axis: DVec3, cyl: Placed<'_>, delta: DVec3, test: &mut impl FnMut(DVec3)) {
    let y = cyl.rot.x_axis;
    let first = axis.any_orthonormal_vector();
    let second = axis.cross(first);
    let projection = |p: DVec3| first * first.dot(p) + second * second.dot(p);
    let projected_axis = projection(y);
    let ss = projected_axis.length_squared();
    if ss < 1e-26 {
        let n = projection(delta).normalize_or(first);
        test(n);
        test(-n);
        return;
    }
    let u = projected_axis / ss.sqrt();
    let v = axis.cross(u);
    let du = u.dot(delta);
    let dv = v.dot(delta);
    let (r, h) = cyl.cylinder_dimensions();
    for n in [u, -u, v, -v] {
        test(n);
    }
    let v = v * dv.signum();
    let c = axis.dot(y).abs().min(1.0);
    for sign in [-1.0, 1.0] {
        let u = u * sign;
        let length = h * ss.sqrt() - du * sign;
        let at = |theta: f64| {
            let (s, k) = theta.sin_cos();
            u * k + v * s
        };
        if c < 1e-14 {
            let width = r - dv.abs();
            if length < 0.0 && width < 0.0 {
                test(at((-width).atan2(-length)));
            }
            continue;
        }
        // The angular derivative divided by cos(theta) is concave in tan(theta). Its first zero can be a minimum.
        let peak = if length <= 0.0 { std::f64::consts::FRAC_PI_2 } else { ((r * ss * c * c / length).powf(2.0 / 3.0) - c * c).max(0.0).sqrt().atan() };
        let derivative = |theta: f64| {
            let (s, k) = theta.sin_cos();
            -length * s - dv.abs() * k + r * ss * s * k / (c * k).hypot(s)
        };
        if dv != 0.0 && peak > 0.0 && derivative(peak) > 0.0 {
            let (mut lo, mut hi) = (0.0, peak);
            for _ in 0..48 {
                let mid = (lo + hi) * 0.5;
                if derivative(mid) < 0.0 {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            test(at((lo + hi) * 0.5));
        }
    }
}

/// If the whole other shape fits between the caps with enough room for the separating translation,
/// its contact is the distance between its transverse projection and a disk.
fn inside_caps(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    let (ra, ha) = a.cylinder_dimensions();
    let x = a.rot.x_axis;
    let left = x.dot(a.center - b.support(-x));
    let right = x.dot(b.support(x) - a.center);
    let clearance = ha - left.max(right);
    if clearance < 0.0 {
        return None;
    }
    let mut best = (f64::INFINITY, DVec3::ZERO);
    let mut test = |n: DVec3| {
        let d = ra + n.dot(a.center - b.support(-n));
        if d < best.0 {
            best = (d, n);
        }
    };
    let round = matches!(b.shape, Shape::Cylinder { .. });
    if round {
        projected_minima(x, b, b.center - a.center, &mut test);
    } else {
        // A nearly axial edge has a tiny transverse component. Form it in the cylinder basis before normalizing.
        let radial = |p: DVec3| a.rot.y_axis * p.dot(a.rot.y_axis) + a.rot.z_axis * p.dot(a.rot.z_axis);
        for &(i, j) in b.edges() {
            let edge = b.rot * (b.local_vertex(j) - b.local_vertex(i));
            if let Some(v) = radial(edge).try_normalize() {
                let n = x.cross(v);
                test(n);
                test(-n);
            }
        }
        for i in 0..b.count() as u32 {
            let p = b.vertex(i) - a.center;
            if let Some(n) = radial(p).try_normalize() {
                test(n);
                test(-n);
            }
        }
    }
    let (depth, n) = best;
    if depth < -margin - eps {
        return Some(false);
    }
    if depth > clearance + eps {
        return None;
    }
    let other = if round { patch(b, -n) } else { contacts::poly_patch(b, -n, eps) };
    contacts::clip(patch(a, n), other, n, pa.pos, margin, eps, out).then_some(true)
}

/// Minimize support distance on the faces, edge normal cones and vertices of a polyhedron. This resolves flat or nearly
/// symmetric contacts when the inscribed EPA polytope and the actual support plane still give different bounds.
fn poly_minimum(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, eps: f64, out: &mut Manifold) -> Option<bool> {
    let mut best = (f64::INFINITY, DVec3::ZERO);
    let x = a.rot.x_axis;
    let mut test = |n: DVec3| {
        let d = n.dot(a.support(n) - b.support(-n));
        if d < best.0 - eps {
            best = (d, n);
        }
    };
    for f in 0..b.faces() {
        test(-b.normal(f));
    }
    test(x);
    test(-x);
    for i in 0..b.count() as u32 {
        let p = b.vertex(i);
        test(signed_distance(a, p).1);
        let q = p - a.center;
        if let Some(n) = (q - x * x.dot(q)).try_normalize() {
            test(n);
            test(-n);
        }
    }
    for &(i, j) in b.edges() {
        let p = b.vertex(i);
        let e = (b.vertex(j) - p).normalize();
        projected_minima(e, a, p - a.center, &mut test);
    }
    let (d, n) = best;
    if d < -margin - eps {
        return Some(false);
    }
    let ca = patch(a, n);
    let cb = contacts::poly_patch(b, -n, eps);
    if contacts::clip(ca, cb, n, pa.pos, margin, eps * 8.0, out) {
        return Some(true);
    }
    let id = contacts::feature_id(ca.base_id(), cb.base_id());
    if let Patch::Point(q, _) = ca
        && b.nearest(q - n * d).0.abs() <= eps * 64.0
    {
        return Some(contacts::single(pa.pos, n, q - n * (0.5 * d), d, id, out));
    }
    if let Patch::Point(q, _) = cb
        && signed_distance(a, q + n * d).0.abs() <= eps * 64.0
    {
        return Some(contacts::single(pa.pos, n, q + n * (0.5 * d), d, id, out));
    }
    None
}

// On a cylinder generator the normal lies in a circle. The derivative of the support distance on that circle is
// the tangential difference of the two support points; its zero gives the rim-to-side contact without tessellating either cylinder.
fn generator(a: Placed<'_>, b: Placed<'_>, axis: DVec3, initial: DVec3) -> Option<DVec3> {
    if axis.dot(initial).abs() > 1e-2 {
        return None;
    }
    let u = (initial - axis * axis.dot(initial)).normalize();
    let v = axis.cross(u);
    let at = |angle: f64| {
        let (s, c) = angle.sin_cos();
        (u * c + v * s, v * c - u * s)
    };
    let derivative = |angle| {
        let (n, t) = at(angle);
        (a.support(n) - b.support(-n)).dot(t)
    };
    let (mut lo, mut hi) = (-0.02, 0.02);
    if derivative(lo) > 0.0 || derivative(hi) < 0.0 {
        return None;
    }
    for _ in 0..44 {
        let mid = (lo + hi) * 0.5;
        if derivative(mid) < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(at((lo + hi) * 0.5).0)
}

pub(super) fn collide(shape_a: &Shape, pa: &Pose, shape_b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    let fa = Frame::new(shape_a, pa);
    let a = Placed::new(shape_a, &fa, pa, pa.pos);
    let margin = f64::from(margin);
    let rot_b = orthonormal(pb);
    if let Shape::Box { half } = shape_b
        && box_face_separates(a, rot_b, pb.pos.as_dvec3() - pa.pos.as_dvec3(), *half, margin)
    {
        return false;
    }
    let fb = Frame::with_rot(shape_b, rot_b);
    let b = Placed::new(shape_b, &fb, pb, pa.pos);
    let hit = narrow(a, b, pa, margin, out);
    if hit && out.len < 4 {
        // A cap or generator tilted up to 0.01 radians still spans a resting patch.
        // Each added point is lifted to the actual surfaces and clipped by signed depth.
        let n = out.normal.as_dvec3().normalize();
        let ap = support_patch(a, n, 0.01, 0.01);
        if !matches!(ap, Patch::Point(..)) {
            let bp = if matches!(b.shape, Shape::Cylinder { .. }) {
                support_patch(b, -n, 0.01, 0.01)
            } else {
                let f = b.best_face(-n);
                if b.normal(f).dot(-n) < 0.99995 { return hit; }
                Patch::Face(b, f)
            };
            if !matches!(bp, Patch::Point(..)) && (out.len == 1 || matches!((ap, bp), (Patch::Disk { .. }, Patch::Disk { .. }))) {
                let eps = (a.radius() + b.radius()) * 2e-11;
                contacts::expand(ap, bp, n, pa.pos, margin, eps, out);
            }
        }
    }
    hit
}

/// `limit` exceeds the miss threshold `margin + eps` of `narrow` by `1e-6 * scale` plus 1e-12 of the offset, more than
/// the rounding of either computation of a support distance.
fn reject_limit(scale: f64, delta: DVec3, margin: f64) -> f64 {
    margin + scale * 2e-11 + scale * 1e-6 + delta.length() * 1e-12
}

/// Half-width of a cylinder's projection on the unit direction `n`.
fn reach(p: Placed<'_>, n: DVec3) -> f64 {
    let (r, h) = p.cylinder_dimensions();
    let c = p.rot.x_axis.dot(n);
    h * c.abs() + r * (1.0 - c * c).max(0.0).sqrt()
}

/// A box face plane with the whole cylinder `a` beyond it by more than the reject limit. `narrow` then returns the miss
/// before writing to `out`: `aligned_box` finds an axial or radial gap past `margin + eps` (the cylinder's extent along a
/// box axis is at most its axial and radial reach), and otherwise `plane` meets a face deeper than `-margin - eps`.
fn box_face_separates(a: Placed<'_>, rot: DMat3, center: DVec3, half: glam::Vec3, margin: f64) -> bool {
    let h = half.as_dvec3();
    let delta = center - a.center;
    let limit = reject_limit(a.radius() + h.length(), delta, margin);
    (0..3).any(|k| {
        let axis = rot.col(k);
        delta.dot(axis).abs() - h[k] - reach(a, axis) > limit
    })
}

/// Two cylinders `generators` has not decided, separated along the centre line, either axis or their cross product by
/// more than the reject limit, with neither between the other's caps (`inside_caps` computes the same clearance and
/// returns `None`). The rest of `narrow` then returns the miss before writing to `out`: a `cap_against_cylinder` clip
/// needs a support point of one inside the other's cap within `margin + 2 eps`, and GJK keeps its simplex inside the
/// Minkowski difference, so it neither certifies a gap within `margin + eps` nor encloses the origin. A round pair
/// with no witness is a miss.
fn cylinders_apart(a: Placed<'_>, b: Placed<'_>, margin: f64) -> bool {
    let delta = b.center - a.center;
    let limit = reject_limit(a.radius() + b.radius(), delta, margin);
    let (x, y) = (a.rot.x_axis, b.rot.x_axis);
    let apart = [delta, x, y, x.cross(y)].into_iter().filter_map(DVec3::try_normalize)
        .any(|n| delta.dot(n).abs() - reach(a, n) - reach(b, n) > limit);
    // The clearance `inside_caps` computes, in its own arithmetic.
    let outside_caps = |a: Placed<'_>, b: Placed<'_>| {
        let (_, ha) = a.cylinder_dimensions();
        let x = a.rot.x_axis;
        let left = x.dot(a.center - b.support(-x));
        let right = x.dot(b.support(x) - a.center);
        ha - left.max(right) < 0.0
    };
    apart && outside_caps(a, b) && outside_caps(b, a)
}

pub(super) fn rounded_patch<'a>(core: Placed<'a>, n: DVec3) -> Patch<'a> {
    match support_patch(core, n, 0.01, 0.01) {
        Patch::Disk { center, axis, tangent, r, id } => Patch::Disk { center: center + axis * RIM, axis, tangent, r, id },
        Patch::Line { ends, ids, id } => {
            let axis = core.rot.x_axis;
            let radial = (n - axis * n.dot(axis)).normalize();
            Patch::Line { ends: ends.map(|p| p + radial * RIM), ids, id }
        }
        Patch::Point(p, id) => Patch::Point(p + n * RIM, id),
        other => other,
    }
}

pub(super) fn narrow(a: Placed<'_>, b: Placed<'_>, pa: &Pose, margin: f64, out: &mut Manifold) -> bool {
    let scale = a.radius() + b.radius();
    let eps = scale * 2e-11;
    let round = matches!(b.shape, Shape::Cylinder { .. });
    if let Shape::Box { half } = b.shape
        && let Some(hit) = aligned_box(a, b, pa, *half, margin, eps, out)
    {
        return hit;
    }
    if round && a.rot.x_axis.cross(b.rot.x_axis).length_squared() <= 1e-26 {
        return parallel(a, b, pa, margin, out);
    }
    if round {
        if let Some(hit) = generators(a, b, pa, margin, eps, out) {
            return hit;
        }
        if cylinders_apart(a, b, margin) {
            return false;
        }
        if let Some(hit) = cap_against_cylinder(a, b, pa, margin, eps, out) {
            return hit;
        }
        if let Some(hit) = cap_against_cylinder(b, a, pa, margin, eps, out) {
            return contacts::flipped(hit, out);
        }
    } else {
        if let Some(hit) = plane(a, b, pa, margin, eps, out) {
            return hit;
        }
        if let Some(hit) = vertex(a, b, pa, margin, eps, out) {
            return hit;
        }
    }
    if let Some(hit) = inside_caps(a, b, pa, margin, eps, out) {
        return hit;
    }
    // Both placements are relative to pa.pos, including the reversed query's output origin.
    if round && let Some(hit) = inside_caps(b, a, pa, margin, eps, out) {
        return contacts::flipped(hit, out);
    }
    let mut separated = false;
    let Some(w) = support::query(a, b, margin, &mut separated) else {
        return !separated && !round && poly_minimum(a, b, pa, margin, eps, out).unwrap_or(false);
    };
    if !round
        && w.n.dot(a.support(w.n) - b.support(-w.n)) - w.depth > scale * 5e-8
        && let Some(hit) = poly_minimum(a, b, pa, margin, eps, out)
    {
        return hit;
    }
    let mut try_axis = |axis: DVec3| {
        let Some(mut n) = axis.try_normalize() else {
            return false;
        };
        if n.dot(w.n) < 0.0 {
            n = -n;
        }
        if n.dot(w.n) < 1.0 - 1e-5 {
            return false;
        }
        let d = n.dot(a.support(n) - b.support(-n));
        if (d - w.depth).abs() > scale * 5e-8 || d < -margin - eps {
            return false;
        }
        let other = if round {
            patch(b, -n)
        } else {
            let f = b.best_face(-n);
            if b.normal(f).dot(-n) > 1.0 - 1e-12 { Patch::Face(b, f) } else { contacts::poly_patch(b, -n, eps) }
        };
        contacts::clip(patch(a, n), other, n, pa.pos, margin, eps, out)
    };
    if !round {
        if try_axis(b.normal(b.best_face(-w.n))) {
            return true;
        }
    } else if try_axis(b.rot.x_axis) || try_axis(a.rot.x_axis.cross(b.rot.x_axis)) {
        return true;
    }
    if try_axis(a.rot.x_axis) || try_axis(w.n - a.rot.x_axis * a.rot.x_axis.dot(w.n)) || try_axis(w.n) {
        return true;
    }
    if generator(a, b, a.rot.x_axis, w.n).is_some_and(&mut try_axis) || (round && generator(a, b, b.rot.x_axis, w.n).is_some_and(&mut try_axis)) {
        return true;
    }
    let ap = patch(a, w.n);
    let bp = if round { patch(b, -w.n) } else { contacts::poly_patch(b, -w.n, eps) };
    let id = contacts::feature_id(ap.base_id(), bp.base_id());
    if let Patch::Point(q, _) = bp
        && signed_distance(a, q + w.n * w.depth).0.abs() < scale * 1e-7
    {
        return contacts::single(pa.pos, w.n, q + w.n * (w.depth * 0.5), w.depth, id, out);
    }
    if let Patch::Point(q, _) = ap {
        let p = q - w.n * w.depth;
        let residual = if round { signed_distance(b, p).0 } else { b.nearest(p).0 };
        if residual.abs() < scale * 1e-7 {
            return contacts::single(pa.pos, w.n, q - w.n * (w.depth * 0.5), w.depth, id, out);
        }
    }
    contacts::single(pa.pos, w.n, (w.a + w.b) * 0.5, w.depth, id, out)
}

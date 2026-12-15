use super::poly::Placed;
use super::{ContactPoint, Manifold};
use glam::{DVec2, DVec3, Vec3};

pub(super) fn valid(shape: &super::Shape, pose: &super::Pose) -> bool {
    let determinant = pose.rot.determinant();
    if !pose.pos.is_finite() || determinant <= 0.0 || !determinant.is_finite() { return false; }
    match shape {
        super::Shape::Ball { r } => *r > 0.0 && r.is_finite(),
        super::Shape::Cylinder { r, half_len } => *r > 0.0 && *half_len > 0.0 && r.is_finite() && half_len.is_finite(),
        super::Shape::Box { half } | super::Shape::Wedge { half } | super::Shape::CornerWedge { half }
        | super::Shape::Hull { scale: half, .. } | super::Shape::CookedHull { scale: half, .. } => half.cmpgt(Vec3::ZERO).all() && half.is_finite(),
    }
}

pub(super) fn flipped(hit: bool, out: &mut Manifold) -> bool {
    if hit {
        out.normal = -out.normal;
    }
    hit
}

pub(super) fn feature_id(a: u32, b: u32) -> u32 {
    a.wrapping_mul(0x9e37_79b1).rotate_left(13) ^ b.wrapping_mul(0x85eb_ca77)
}

#[derive(Clone, Copy, Default)]
struct Candidate {
    pos: DVec3,
    depth: f64,
    id: u32,
}

struct Candidates {
    points: [Candidate; 9],
    len: usize,
    eps: f64,
    margin: f64,
}

impl Candidates {
    fn add(&mut self, pos: DVec3, depth: f64, id: u32) {
        if !depth.is_finite() || !pos.is_finite() || depth < -self.margin - self.eps {
            return;
        }
        let point = Candidate { pos, depth, id };
        for p in &mut self.points[..self.len] {
            if p.id == id || p.pos.distance_squared(pos) <= self.eps * self.eps {
                if id < p.id || (id == p.id && depth > p.depth) {
                    *p = point;
                }
                return;
            }
        }
        self.points[self.len] = point;
        self.len += 1;
        if self.len == self.points.len() {
            self.reduce();
        }
    }

    fn reduce(&mut self) {
        if self.len <= 4 {
            return;
        }
        let patch = &self.points[..self.len];
        let span = patch.iter().map(|p| p.pos.distance_squared(patch[0].pos)).fold(0.0, f64::max).sqrt();
        let depth_band = 4.0 * f64::from(f32::EPSILON) * span;
        let depth = patch.iter().map(|p| p.depth).fold(f64::NEG_INFINITY, f64::max);
        let deepest = (0..self.len).filter(|&i| self.points[i].depth >= depth - depth_band)
            .min_by_key(|&i| self.points[i].id).unwrap();
        let mut best = [0; 4];
        let mut area = -1.0;
        for i in 0..self.len - 2 {
            if i == deepest {
                continue;
            }
            for j in i + 1..self.len - 1 {
                if j == deepest {
                    continue;
                }
                for k in j + 1..self.len {
                    if k == deepest {
                        continue;
                    }
                    let [a, b, c, d] = [deepest, i, j, k].map(|q| self.points[q].pos);
                    // The largest cross product pairs the two diagonals of the quadrilateral.
                    let measure =
                        (a - b).cross(c - d).length_squared().max((a - c).cross(b - d).length_squared()).max((a - d).cross(b - c).length_squared());
                    let area_band = 16.0 * f64::from(f32::EPSILON) * measure;
                    let ids = |indices: [usize; 4]| {
                        let mut ids = indices.map(|q| self.points[q].id);
                        ids.sort_unstable();
                        ids
                    };
                    if measure > area + area_band || ((measure - area).abs() <= area_band && ids([deepest, i, j, k]) < ids(best)) {
                        area = measure;
                        best = [deepest, i, j, k];
                    }
                }
            }
        }
        let keep = best.map(|i| self.points[i]);
        self.points[..4].copy_from_slice(&keep);
        self.len = 4;
    }

    fn write(mut self, n: DVec3, origin: Vec3, out: &mut Manifold) -> bool {
        self.reduce();
        self.points[..self.len].sort_unstable_by_key(|p| p.id);
        for (dst, p) in out.points.iter_mut().zip(&self.points[..self.len]) {
            *dst = ContactPoint { pos: (origin.as_dvec3() + p.pos).as_vec3(), depth: p.depth as f32, id: p.id };
        }
        out.normal = n.as_vec3();
        out.len = self.len as u8;
        self.len > 0
    }
}

#[derive(Clone, Copy)]
pub(super) enum Patch<'a> {
    Face(Placed<'a>, usize),
    Disk { center: DVec3, axis: DVec3, tangent: DVec3, r: f64, id: u32 },
    Line { ends: [DVec3; 2], ids: [u32; 2], id: u32 },
    Point(DVec3, u32),
}

impl Patch<'_> {
    fn len(self) -> usize {
        match self {
            Self::Face(p, i) => p.indices(i).len(),
            Self::Line { .. } => 2,
            Self::Point(..) => 1,
            Self::Disk { .. } => 0,
        }
    }
    fn vertex(self, i: usize) -> (DVec3, u32) {
        match self {
            Self::Face(p, f) => {
                let ix = p.indices(f)[i];
                (p.vertex(ix), p.vertex_id(ix))
            }
            Self::Line { ends, ids, .. } => (ends[i], ids[i]),
            Self::Point(p, id) => (p, id),
            _ => unreachable!(),
        }
    }
    pub(super) fn base_id(self) -> u32 {
        match self {
            Self::Face(p, i) => p.face_id(i),
            Self::Disk { id, .. } | Self::Line { id, .. } | Self::Point(_, id) => id,
        }
    }
    fn plane(self, n: DVec3) -> (DVec3, DVec3) {
        match self {
            Self::Face(p, i) => (p.vertex(p.indices(i)[0]), p.normal(i)),
            Self::Disk { center, axis, .. } => (center, axis),
            Self::Line { ends, .. } => {
                let e = (ends[1] - ends[0]).normalize();
                (ends[0], n - e * n.dot(e))
            }
            Self::Point(p, _) => (p, n),
        }
    }
    fn stable_id(self, point: DVec3, id: u32) -> u32 {
        if let Self::Disk { center, r, id: cap, .. } = self {
            return if (point.distance(center) - r).abs() <= 16.0 * f64::from(f32::EPSILON) * r { cap + 8 } else { cap };
        }
        let Self::Face(p, face) = self else { return id };
        if let super::Shape::Box { half } = p.shape {
            let axis = face / 2;
            let v = p.rot.transpose() * (point - p.center);
            let mut feature = p.face_id(face);
            for k in [(axis + 1) % 3, (axis + 2) % 3] {
                if (v[k].abs() - f64::from(half[k])).abs() <= 16.0 * f64::from(f32::EPSILON * half[k]) {
                    feature |= p.face_id(k * 2 + usize::from(v[k] < 0.0));
                }
            }
            return feature;
        }
        let limit = 8.0 * f64::from(f32::EPSILON) * p.radius();
        let ids = p.indices(face);
        for &i in ids {
            if p.vertex(i).distance_squared(point) <= limit * limit { return p.vertex_id(i); }
        }
        for (&i, &j) in ids.iter().zip(ids.iter().cycle().skip(1)) {
            let start = p.vertex(i);
            let e = p.vertex(j) - start;
            let t = (point - start).dot(e) / e.length_squared();
            if (0.0..=1.0).contains(&t) && (start + e * t).distance_squared(point) <= limit * limit {
                return p.edge_id(i, j);
            }
        }
        id
    }

    fn edge_id(self, i: usize) -> u32 {
        match self {
            Self::Line { id, .. } => id,
            Self::Face(p, f) => {
                let ids = p.indices(f);
                p.edge_id(ids[i], ids[(i + 1) % ids.len()])
            }
            _ => unreachable!(),
        }
    }
}

/// Project the incident features onto the contact plane, then lift each intersection back to both surfaces.
struct Plane {
    n: DVec3,
    u: DVec3,
    v: DVec3,
    eps: f64,
}

/// Vertices memoized per clip. Larger polygons (hull faces) read the rest straight from their patch.
const MEMO: usize = 8;

/// One clip's view of a patch: the values `Patch::vertex`, `Patch::plane` and `Plane::flat` return, each computed
/// once by the same expression. `classify` reads them many times per clip.
struct Outline<'a> {
    patch: Patch<'a>,
    len: usize,
    plane: (DVec3, DVec3),
    points: [(DVec3, u32); MEMO],
    flats: [DVec2; MEMO],
}

impl<'a> Outline<'a> {
    fn new(patch: Patch<'a>, plane: &Plane) -> Self {
        let len = patch.len();
        let mut outline = Self { patch, len, plane: patch.plane(plane.n), points: [(DVec3::ZERO, 0); MEMO], flats: [DVec2::ZERO; MEMO] };
        for i in 0..len.min(MEMO) {
            outline.points[i] = patch.vertex(i);
            outline.flats[i] = plane.flat(outline.points[i].0);
        }
        outline
    }
    fn vertex(&self, i: usize) -> (DVec3, u32) {
        if i < MEMO { self.points[i] } else { self.patch.vertex(i) }
    }
    fn flat(&self, plane: &Plane, i: usize) -> DVec2 {
        if i < MEMO { self.flats[i] } else { plane.flat(self.patch.vertex(i).0) }
    }
}

impl Plane {
    fn flat(&self, p: DVec3) -> DVec2 {
        DVec2::new(self.u.dot(p), self.v.dot(p))
    }
    /// `plane` is the patch's `Patch::plane(self.n)`.
    fn lift(&self, q: DVec2, plane: (DVec3, DVec3)) -> DVec3 {
        let p = self.u * q.x + self.v * q.y;
        let (start, normal) = plane;
        p + self.n * (normal.dot(start - p) / normal.dot(self.n))
    }
    // Distance along a projected ray to the rim of the actual (possibly tilted) cap.
    fn disk_exit(&self, disk: &Outline<'_>, q: DVec2, dir: DVec2) -> f64 {
        let Patch::Disk { center, r, axis, .. } = disk.patch else { unreachable!() };
        let base = self.lift(q, disk.plane) - center;
        let tangent = self.u * dir.x + self.v * dir.y;
        let ray = tangent - self.n * (axis.dot(tangent) / axis.dot(self.n));
        let b = base.dot(ray);
        let len2 = ray.length_squared();
        (-b + (b*b + len2 * (r*r - base.length_squared())).max(0.0).sqrt()) / len2
    }

    fn classify(&self, outline: &Outline<'_>, q: DVec2) -> Option<u32> {
        if let Patch::Disk { center, r, id, .. } = outline.patch {
            let d = self.lift(q, outline.plane).distance(center);
            return (d <= r + self.eps).then_some(if (d - r).abs() <= self.eps { id + 8 } else { id });
        }
        let count = outline.len;
        for i in 0..count {
            let id = outline.vertex(i).1;
            if q.distance_squared(outline.flat(self, i)) <= self.eps * self.eps {
                return Some(id);
            }
        }
        if count == 1 {
            return None;
        }
        let orientation = if outline.plane.1.dot(self.n) >= 0.0 { 1.0 } else { -1.0 };
        let mut boundary = None;
        for i in 0..(if count == 2 { 1 } else { count }) {
            let a = outline.flat(self, i);
            let e = outline.flat(self, (i + 1) % count) - a;
            let length = e.length();
            if length <= self.eps { continue; }
            let cross = orientation * e.perp_dot(q - a);
            if count > 2 && cross < -self.eps * length {
                return None;
            }
            if cross.abs() <= self.eps * length && (q - a).dot(e) >= -self.eps * length && (q - a - e).dot(e) <= self.eps * length {
                boundary = Some(outline.patch.edge_id(i));
            }
        }
        if count == 2 { boundary } else { Some(boundary.unwrap_or(outline.patch.base_id())) }
    }
}

/// A box completely inside the tangential extent of the reference face cannot cross any clipping edge.
fn contains_projection(reference: Patch<'_>, incident: Patch<'_>, n: DVec3, eps: f64) -> bool {
    let (Patch::Face(a, face), Patch::Face(b, _)) = (reference, incident) else { return false };
    let (super::Shape::Box { half: ha }, super::Shape::Box { half: hb }) = (a.shape, b.shape) else { return false };
    let axis = face / 2;
    if a.rot.col(axis).cross(n).length_squared() > 1e-26 {
        return false;
    }
    let delta = b.center - a.center;
    let local = a.rot.transpose() * delta;
    let radius = hb.as_dvec3().length() + 4.0 * eps + 4e-13 * delta.length();
    let j = (axis + 1) % 3;
    let k = (axis + 2) % 3;
    local[j].abs() + radius < f64::from(ha[j]) && local[k].abs() + radius < f64::from(ha[k])
}

pub(super) fn clip(a: Patch<'_>, b: Patch<'_>, n: DVec3, origin: Vec3, margin: f64, eps: f64, out: &mut Manifold) -> bool {
    // An edge-on sheet projects to a segment. Its supporting edge or vertex has a unique lift along n.
    let projectable = |patch, direction| match patch {
        Patch::Face(p, f) if p.normal(f).dot(n).abs() < 1e-10 => poly_patch(p, direction, eps),
        _ => patch,
    };
    let a = projectable(a, n);
    let b = projectable(b, -n);
    let u = n.any_orthonormal_vector();
    let plane = Plane { n, u, v: n.cross(u), eps };
    let (oa, ob) = (Outline::new(a, &plane), Outline::new(b, &plane));
    let mut candidates = Candidates { points: [Candidate::default(); 9], len: 0, eps, margin };
    let mut emit = |q: DVec2, ia: u32, ib: u32, branch: u32| {
        let pa = plane.lift(q, oa.plane);
        let pb = plane.lift(q, ob.plane);
        candidates.add((pa + pb) * 0.5, n.dot(pa - pb), feature_id(a.stable_id(pa, ia), b.stable_id(pb, ib)) ^ branch.wrapping_mul(0x27d4_eb2d));
    };
    for (reference, incident, reverse) in [(&oa, &ob, false), (&ob, &oa, true)] {
        if contains_projection(reference.patch, incident.patch, n, eps) {
            let face = reference.patch.base_id();
            for i in 0..incident.len {
                let (q, id) = (incident.flat(&plane, i), incident.vertex(i).1);
                if reverse { emit(q, id, face, 0); } else { emit(q, face, id, 0); }
            }
            return candidates.write(n, origin, out);
        }
    }
    for (p, other, reverse) in [(&oa, &ob, false), (&ob, &oa, true)] {
        let mut submit = |q, id, branch| {
            if let Some(other_id) = plane.classify(other, q) {
                if reverse {
                    emit(q, other_id, id, if branch != 0 { branch + 32 } else { 0 });
                } else {
                    emit(q, id, other_id, branch);
                }
            }
        };
        for i in 0..p.len {
            submit(p.flat(&plane, i), p.vertex(i).1, 0);
        }
        if let Patch::Disk { center, axis, tangent, r, id } = p.patch {
            let c = plane.flat(center);
            for (i, d) in [tangent, -tangent, axis.cross(tangent), -axis.cross(tangent)].into_iter().enumerate() {
                submit(c + plane.flat(d) * r, id + 8, i as u32 + 1);
            }
            if other.len >= 2 {
                let count = other.len;
                let edges = if count == 2 { 1 } else { count };
                for i in 0..edges {
                    let start = other.flat(&plane, i);
                    let end = other.flat(&plane, (i + 1) % count);
                    // Intersect in the plane of the actual cap; a tilted disk projects to an ellipse.
                    let start3 = plane.lift(start, p.plane);
                    let edge3 = plane.lift(end, p.plane) - start3;
                    let len = edge3.length();
                    if len <= eps { continue; }
                    let along = (center - start3).dot(edge3 / len);
                    let foot = start3 + edge3 * (along / len);
                    let delta = r * r - foot.distance_squared(center);
                    if delta < -eps * (2.0 * r + eps) { continue; }
                    let span = delta.max(0.0).sqrt();
                    for (branch, t) in [(5, along - span), (6, along + span)] {
                        if t >= -eps && t <= len + eps {
                            submit(start + (end - start) * (t / len).clamp(0.0, 1.0), id + 8, branch);
                        }
                    }
                    if let Some(d) = (foot - center).try_normalize() {
                        submit(plane.flat(center + d * r), id + 8, 7 + i as u32);
                    }
                }
            }
        }
    }
    if let (Patch::Disk { center: ca, r: ra, id: ia, .. }, Patch::Disk { center: cb, r: rb, id: ib, .. }) = (a, b) {
        let ca = plane.flat(ca);
        let cb = plane.flat(cb);
        let d = cb - ca;
        let len = d.length();
        if let (Patch::Disk { axis: ax, tangent, .. }, Patch::Disk { axis: bx, .. }) = (a,b)
            && (ax.cross(n).length_squared() > 1e-18 || bx.cross(n).length_squared() > 1e-18) {
            let frame = plane.flat(tangent).normalize();
            let between = d.try_normalize().unwrap_or(frame);
            let span_a = plane.disk_exit(&oa, ca, between);
            let span_b = plane.disk_exit(&ob, cb, -between);
            let left = (-span_a).max(len - span_b);
            let right = span_a.min(len + span_b);
            if left <= right {
                let center = ca + between * (0.5 * (left + right));
                for (i,direction) in [frame, frame.perp(), -frame, -frame.perp()].into_iter().enumerate() {
                    let step = plane.disk_exit(&oa,center,direction).min(plane.disk_exit(&ob,center,direction));
                    let q = center + direction * step;
                    if let (Some(i1),Some(i2)) = (plane.classify(&oa,q),plane.classify(&ob,q)) {
                        emit(q,i1,i2,64+i as u32);
                    }
                }
            }
        }
        if len > eps && len <= ra + rb + eps && len + ra.min(rb) + eps >= ra.max(rb) {
            let t = 0.5 * (len + (ra - rb) * (ra + rb) / len);
            let h = (ra * ra - t * t).max(0.0).sqrt();
            let u = d / len;
            let mid = ca + u * t;
            for (q, branch) in [(mid + u.perp() * h, 20), (mid - u.perp() * h, 21)] {
                if plane.classify(&oa, q).is_some() && plane.classify(&ob, q).is_some() {
                    emit(q, ia + 8, ib + 8, branch);
                }
            }
            for (p, ix) in [(ca + u * ra, 22), (cb - u * rb, 23)] {
                if let (Some(aid), Some(bid)) = (plane.classify(&oa, p), plane.classify(&ob, p)) {
                    emit(p, aid, bid, ix);
                }
            }
        }
    } else if oa.len >= 2 && ob.len >= 2 {
        let na = oa.len;
        let nb = ob.len;
        for i in 0..if na == 2 { 1 } else { na } {
            let p = oa.flat(&plane, i);
            let r = oa.flat(&plane, (i + 1) % na) - p;
            for j in 0..if nb == 2 { 1 } else { nb } {
                let q = ob.flat(&plane, j);
                let s = ob.flat(&plane, (j + 1) % nb) - q;
                let det = r.perp_dot(s);
                if det.abs() <= 1e-14 * r.length() * s.length() {
                    continue;
                }
                let t = (q - p).perp_dot(s) / det;
                let v = (q - p).perp_dot(r) / det;
                if t > 0.0 && t < 1.0 && v > 0.0 && v < 1.0 {
                    emit(p + r * t, a.edge_id(i), b.edge_id(j), 0);
                }
            }
        }
    }
    candidates.write(n, origin, out)
}

/// Keep the certified deepest witness when a near-aligned cap supplies a wider contact patch.
pub(super) fn expand(a: Patch<'_>, b: Patch<'_>, n: DVec3, origin: Vec3, margin: f64, eps: f64, out: &mut Manifold) {
    let mut wider = Manifold::default();
    if !clip(a, b, n, origin, margin, eps, &mut wider) || wider.len <= out.len { return; }
    let seed = *out.points[..usize::from(out.len)].iter().max_by(|a,b| a.depth.total_cmp(&b.depth)).unwrap();
    let points = &wider.points[..usize::from(wider.len)];
    let max_depth = points.iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max);
    if f64::from(seed.depth - max_depth) > 1024.0 * eps {
        if let Some(i) = points.iter().position(|p| p.id == seed.id) {
            wider.points[i] = seed;
        } else if wider.len < 4 {
            wider.points[usize::from(wider.len)] = seed;
            wider.len += 1;
        } else {
            // The nearest retained vertex covers the same region of the patch.
            let i = (0..points.len()).min_by(|&i, &j| points[i].pos.distance_squared(seed.pos)
                .total_cmp(&points[j].pos.distance_squared(seed.pos))).unwrap();
            wider.points[i] = seed;
        }
    }
    *out = wider;
}

pub(super) fn single(origin: Vec3, normal: DVec3, point: DVec3, depth: f64, id: u32, out: &mut Manifold) -> bool {
    let pos = (origin.as_dvec3() + point).as_vec3();
    let depth = depth as f32;
    if !pos.is_finite() || !depth.is_finite() || !normal.is_finite() { out.len = 0; return false; }
    out.normal = normal.as_vec3();
    out.points[0] = ContactPoint { pos, depth, id };
    out.len = 1;
    true
}

pub(super) fn poly_patch<'a>(p: Placed<'a>, n: DVec3, eps: f64) -> Patch<'a> {
    let face_index = p.best_face(n);
    if p.normal(face_index).cross(n).length_squared() < 1e-18 {
        return Patch::Face(p, face_index);
    }
    let h = p.support(n).dot(n);
    let extreme = |v: DVec3| (h - v.dot(n)).abs() <= eps;
    for &(i, j) in p.edges() {
        let ends = [p.vertex(i), p.vertex(j)];
        if extreme(ends[0]) && extreme(ends[1]) {
            return Patch::Line { ends, ids: [p.vertex_id(i), p.vertex_id(j)], id: p.edge_id(i, j) };
        }
    }
    let i = (0..p.count() as u32).max_by(|&a, &b| p.vertex(a).dot(n).total_cmp(&p.vertex(b).dot(n))).unwrap();
    Patch::Point(p.vertex(i), p.vertex_id(i))
}

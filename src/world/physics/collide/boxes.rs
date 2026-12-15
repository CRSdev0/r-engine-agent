use super::contacts::feature_id;
use super::{ContactPoint, Manifold, Pose, Shape};
use glam::{Mat3, Vec2, Vec3, Vec3A, Vec3Swizzles};

#[derive(Clone, Copy)]
enum Axis {
    A(usize),
    B(usize),
    Edge(usize, usize),
}

fn mask(axis: usize, sign: f32) -> u32 {
    1 << (axis + if sign < 0.0 { 3 } else { 0 })
}
fn feature(v: Vec3, omit: usize) -> u32 {
    (0..3).filter(|&i| i != omit).fold(0, |bits, i| bits | mask(i, v[i]))
}

// Studio 0.747, box-ties: centered face ties prefer local Z, then Y, then X. Off-centre, a bit-equal tie between two
// off-centre axes goes to the higher one too, as the common-frame path in `boxes_with` breaks it: in
// nextgen-triage/animation-constraint-pull two unit cubes sit at (-d, d, -0.073) from each other, x and y tie exactly, and
// Studio pushes them apart along y (frame 1 px 0.228; r-engine's old pick, x, gave 0.285).
fn minimum_face(depths: Vec3, centers: Vec3, half: Vec3) -> usize {
    let first = depths.min_position();
    if centers[first] == 0.0 {
        // Composing a common world rotation can round equal support radii one ULP apart.
        let roundoff = 2.0 * f32::EPSILON * depths[first].abs();
        for i in (first + 1..3).rev() {
            if centers[i] == 0.0 && (depths[i] == depths[first] || half[i] == half[first] && depths[i] - depths[first] <= roundoff) {
                return i;
            }
        }
    } else if offcentre_tie() {
        for i in (first + 1..3).rev() {
            if centers[i] != 0.0 && depths[i] == depths[first] {
                return i;
            }
        }
    }
    first
}

/// Kill switch: R_ENGINE_BOX_OFFCENTRE_TIE=0 gives a tie between off-centre axes to the lowest one, as before.
fn offcentre_tie() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_BOX_OFFCENTRE_TIE, &V, |v| v != Some("0"))
}

/// Kill switch: R_ENGINE_NG_BOX_FACE_SNAP=0 lets a NextGen edge axis win by eps alone, as before `snapped_face`.
fn face_snap() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_BOX_FACE_SNAP, &V, |v| v != Some("0"))
}

// NextGen: a winning edge axis that beats the face chosen before the edges by no more than 1e-4 * scale (the largest half
// extents of A and B summed, so the band scales with the boxes like eps) gives way to that face's clip, at any angle.
// nextgen-triage/animation-constraint-pull, where Studio keeps four points on the face and the edge has one: at solve 380
// A1 x B2 is 3.6e-6 rad off B's x normal and 1.15e-6 shallower than that face; at solve 382 A0 x B2 is 1.9e-3 rad off A's
// y normal and 7.9e-5 shallower (an angle limit of 1e-3 rad missed it). An axis within 1e-3 rad of a face normal of both
// boxes stays with flat_patch below.
fn snapped_face((i, j): (usize, usize), r: Mat3, t: Vec3, (da, db): (Vec3, Vec3), depth: f32, face: Axis, scale: f32) -> Option<Axis> {
    if !face_snap() {
        return None;
    }
    let cross = Vec3::AXES[i].cross(r.col(j));
    let det = cross.length_squared();
    if det < 1e-4 {
        return None;
    }
    let n = cross * (cross.dot(t).signum() / det.sqrt());
    let m = r.transpose() * (-n);
    if n.cross(Vec3::AXES[n.abs().max_position()]).length_squared() < 1e-6
        && m.cross(Vec3::AXES[m.abs().max_position()]).length_squared() < 1e-6 {
        return None;
    }
    let face_depth = match face {
        Axis::A(k) => da[k],
        Axis::B(k) => db[k],
        Axis::Edge(..) => return None,
    };
    (face_depth - depth <= 0.0001 * scale).then_some(face)
}

// Classify a witness by both physical box features even when their edges are flush within f32 resolution.
fn face_feature(half: Vec3, face: usize, sign: f32, vertex: Vec3) -> u32 {
    let mut bits = mask(face, sign);
    for k in [(face + 1) % 3, (face + 2) % 3] {
        if (vertex[k].abs() - half[k]).abs() <= 16.0 * f32::EPSILON * half[k] {
            bits |= mask(k, vertex[k]);
        }
    }
    bits
}

fn oriented(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose, margin: f32, edge_beats_both: bool, out: &mut Manifold) -> Option<bool> {
    if a.max_element().max(b.max_element()) > 128.0 * a.min_element().min(b.min_element()) {
        return None;
    }
    let inv = pa.rot.transpose();
    let r = inv * pb.rot;
    let t = inv * (pb.pos - pa.pos);
    let abs = Mat3::from_cols(r.x_axis.abs(), r.y_axis.abs(), r.z_axis.abs());
    let da = a + abs * b - t.abs();
    let eps = (a.max_element() + b.max_element()) * 1e-6;
    if da.min_element() < -margin - eps {
        return Some(false);
    }
    let rt = r.transpose();
    let ta = rt * t;
    let db = b + abs.transpose() * a - ta.abs();
    let ia = minimum_face(da, t, a);
    let ib = minimum_face(db, ta, b);
    // Two hysteresis rules, both by eps. A's face is kept unless B's is deeper by more than eps. With
    // `edge_beats_both` (NextGen) an edge must beat both faces by eps (`best`, the shallower face depth), then each later
    // edge the current edge winner by eps. Measured against the chosen face alone, as legacy still does, an edge parallel
    // to B's face normal won by its own rounding where B's face had lost the preference: measure-humanoid/death-collision
    // f7, a LowerTorso on an UpperLeg both turned about x, has da - db = 1.4901e-6 < eps, and A0 x B2 (the leg's y
    // normal) undercut da - eps by 4.97e-8, one point instead of four.
    let (mut depth, mut axis) = if da[ia] <= db[ib] + eps { (da[ia], Axis::A(ia)) } else { (db[ib], Axis::B(ib)) };
    let mut best = if edge_beats_both { da[ia].min(db[ib]) } else { depth };
    let face = axis;
    if depth < -margin - eps {
        return Some(false);
    }
    if depth <= eps {
        return None;
    }
    // Each lane tests one A edge against the same B edge. Resolve improving axes in their original order.
    let av = Vec3A::from(a);
    let offset = Vec3A::from(t);
    let (a1, a2) = (av.yzx(), av.zxy());
    let (t1, t2) = (offset.yzx(), offset.zxy());
    for j in 0..3 {
        let c = Vec3A::from(r.col(j));
        let (c1, c2) = (c.yzx(), c.zxy());
        let (raw, length2) = edge_lanes(j, (a1, a2), (t1, t2), (c1, c2), abs, b);
        let limit = best - eps;
        let active = length2.cmpgt(Vec3A::splat(1e-12));
        let mut candidates = (active & (raw.cmple(Vec3A::splat(eps)) | (raw * raw).cmplt(length2 * (limit * limit)))).bitmask();
        while candidates != 0 {
            let i = candidates.trailing_zeros() as usize;
            candidates &= candidates - 1;
            let (raw, len2) = (raw[i], length2[i]);
            let current = best - eps;
            if raw > eps && raw * raw >= current * current * len2 {
                continue;
            }
            let length = len2.sqrt();
            if raw < 0.0 && raw < -margin * length - eps {
                return Some(false);
            }
            let d = raw / length;
            if d <= eps {
                return None;
            }
            if d < best - eps {
                depth = d;
                best = d;
                axis = Axis::Edge(i, j);
            }
        }
    }
    if let (Axis::Edge(i, j), true) = (axis, edge_beats_both) {
        axis = snapped_face((i, j), r, t, (da, db), depth, face, a.max_element() + b.max_element()).unwrap_or(axis);
    }
    match axis {
        Axis::A(i) => face_contacts(a, Incident { half: b, rot: r, offset: t }, (i, if t[i] > 0.0 { 1.0 } else { -1.0 }), pa, false, margin, out),
        Axis::B(i) => face_contacts(b, Incident { half: a, rot: rt, offset: -ta }, (i, if ta[i] > 0.0 { -1.0 } else { 1.0 }), pb, true, margin, out),
        Axis::Edge(i, j) => {
            let u = Vec3::AXES[i];
            let v = r.col(j);
            let cross = u.cross(v);
            let det = cross.length_squared();
            if det < 1e-4 {
                return None;
            }
            let n = cross * (cross.dot(t).signum() / det.sqrt());
            let m = rt * (-n);
            let scale = a.max_element() + b.max_element();
            if (da[ia].min(db[ib]) - depth) <= 0.0001 * scale
                && n.cross(Vec3::AXES[n.abs().max_position()]).length_squared() < 1e-6
                && m.cross(Vec3::AXES[m.abs().max_position()]).length_squared() < 1e-6 {
                let (sa, sb) = (Shape::Box { half: a }, Shape::Box { half: b });
                let (fa, fb) = (super::poly::Frame::new(&sa, pa), super::poly::Frame::new(&sb, pb));
                let left = super::poly::Placed::new(&sa, &fa, pa, pa.pos);
                let right = super::poly::Placed::new(&sb, &fb, pb, pa.pos);
                if super::sat::flat_patch(left, right, (pa.rot * n).as_dvec3().normalize(), f64::from(depth), f64::from(margin), pa.pos, out) {
                    return Some(true);
                }
            }
            let mut left = n.signum() * a;
            left[i] = 0.0;
            let mut right = m.signum() * b;
            right[j] = 0.0;
            let right = t + r * right;
            let delta = right - left;
            let s = (delta[i] - v[i] * v.dot(delta)) / det;
            let q = v[i] * s - v.dot(delta);
            if s.abs() > a[i] + eps || q.abs() > b[j] + eps {
                return None;
            }
            let wa = left + u * s;
            let wb = right + v * q;
            if (wa - wb - depth * n).length_squared() > eps * eps {
                return None;
            }
            out.normal = pa.rot * n;
            out.points[0] = ContactPoint { pos: pa.pos + pa.rot * ((wa + wb) * 0.5), depth, id: feature_id(feature(n, i), feature(m, j)) };
            out.len = 1;
            Some(true)
        }
    }
}

/// The three edge axes A_i x B_j (lane i) for B's column `j` of `r`, unnormalized: their separation `raw` and squared
/// length, in `oriented`'s float32 order. `a12` and `t12` are A's half extents and the offset as (yzx, zxy), `c12` B's
/// column the same way.
fn edge_lanes(j: usize, (a1, a2): (Vec3A, Vec3A), (t1, t2): (Vec3A, Vec3A), (c1, c2): (Vec3A, Vec3A), abs: Mat3, b: Vec3) -> (Vec3A, Vec3A) {
    let k = (j + 1) % 3;
    let l = (j + 2) % 3;
    let rb = Vec3A::from(abs.col(l) * b[k] + abs.col(k) * b[l]);
    let length2 = c1 * c1 + c2 * c2;
    let raw = a1 * c2.abs() + a2 * c1.abs() + rb - (t2 * c1 - t1 * c2).abs();
    (raw, length2)
}

/// Kill switch: R_ENGINE_NG_BOX_UNIT_SAT=0 leaves a turned NextGen box pair at zero gap to its own reading (common frame for
/// equal turns, eps hysteresis, `round_to_faces`), as before `unit_race`.
fn unit_sat() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_BOX_UNIT_SAT, &V, |v| v != Some("0"))
}

/// The pose with each rotation column divided by its float32 length.
fn unit_pose(p: &Pose) -> Pose {
    let unit = |c: Vec3| c / c.dot(c).sqrt();
    Pose { pos: p.pos, rot: Mat3::from_cols(unit(p.rot.x_axis), unit(p.rot.y_axis), unit(p.rot.z_axis)) }
}

/// Every column is a signed unit axis.
fn axis_aligned(m: Mat3) -> bool {
    [m.x_axis, m.y_axis, m.z_axis].iter().all(|c| c.abs().max_element() == 1.0 && c.abs().element_sum() == 1.0)
}

/// `unit_race`'s winner: its depth, and the edge axis A_i x B_j as (i, j) when an edge won.
struct Race {
    depth: f32,
    edge: Option<(usize, usize)>,
}

/// The NextGen box pair's admission at zero gap (Studio 0.749, friction/ramp-admission-sweep, r0, 2 identical takes, 276
/// boxes on 69 turned ramps), on poses from `unit_pose`: all 15 axes read in `oriented`'s float32 order even when the two
/// turns are equal, and an edge axis winning only strictly below the shallowest face (no hysteresis). The winner's depth
/// decides: above 0 the pair overlaps, else it waits. Fits 275 of the 276 boxes (both one-point partials and 48
/// admitted), where the common-frame reading missed 16 and both partials; the one miss, Slope26.2_41A, is an edge winner
/// where Studio keeps four points. `None` past `oriented`'s size ratio.
///
/// Edge pairs within 0.01 rad of parallel (squared sine under 1e-4, `boxes_with`'s limit for building an edge contact)
/// do not race. measure-humanoid/drive-rebuild-probe: an R6 arm above and beside a leg of its rig, their z edges 5.95e-6
/// rad apart, read 5.4e-4 apart on that edge axis (5.35e-4 in f64) where every other axis overlaps by 2.25e-4 or more.
/// Racing it refused a pair `boxes_with` holds with four points, and the rig's max rotation error rose 12.2 -> 50.6
/// degrees; Studio's reading of such a pair is unmeasured. The sweep's pairs turn alike, so their edges are parallel
/// (length 0) or about 1 rad apart.
fn unit_race(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose) -> Option<Race> {
    if a.max_element().max(b.max_element()) > 128.0 * a.min_element().min(b.min_element()) {
        return None;
    }
    let inv = pa.rot.transpose();
    let r = inv * pb.rot;
    let t = inv * (pb.pos - pa.pos);
    let abs = Mat3::from_cols(r.x_axis.abs(), r.y_axis.abs(), r.z_axis.abs());
    let da = a + abs * b - t.abs();
    let ta = r.transpose() * t;
    let db = b + abs.transpose() * a - ta.abs();
    let mut race = Race { depth: da.min_element().min(db.min_element()), edge: None };
    let (av, offset) = (Vec3A::from(a), Vec3A::from(t));
    for j in 0..3 {
        let c = Vec3A::from(r.col(j));
        let (raw, length2) = edge_lanes(j, (av.yzx(), av.zxy()), (offset.yzx(), offset.zxy()), (c.yzx(), c.zxy()), abs, b);
        for i in 0..3 {
            // A parallel, near-parallel (see above) or NaN edge pair has no axis.
            if length2[i] > 1e-4 {
                let d = raw[i] / length2[i].sqrt();
                if d < race.depth {
                    race = Race { depth: d, edge: Some((i, j)) };
                }
            }
        }
    }
    Some(race)
}

/// The one point of an edge axis `unit_race` admits: friction/ramp-admission-sweep Slope26.2_41D and Slope28.7_66D, where
/// the box's x edge wins over the ramp's top face by one float32 step and Studio turns the box on frame 1 about its x and
/// z by 1.07e-4 and 3.95e-4 rad, a point 7 studs uphill of its centre on its +z side. The closest points of the ramp's
/// z edge and the box's x edge, each clamped to its edge's ends, and their midpoint: (60 + 50) / 2 - 48 = 7. A support
/// direction that reads exactly 0 takes the + end (the box's +z side).
fn race_edge(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose, (i, j): (usize, usize), depth: f32, out: &mut Manifold) -> bool {
    let inv = pa.rot.transpose();
    let r = inv * pb.rot;
    let t = inv * (pb.pos - pa.pos);
    let (u, v) = (Vec3::AXES[i], r.col(j));
    let cross = u.cross(v);
    let det = cross.length_squared();
    if det.is_nan() || det <= 1e-12 {
        return false;
    }
    let n = cross * (cross.dot(t).signum() / det.sqrt());
    let m = r.transpose() * (-n);
    let support = |dir: Vec3, half: Vec3, along: usize| {
        let mut end = Vec3::select(dir.cmplt(Vec3::ZERO), -half, half);
        end[along] = 0.0;
        end
    };
    let left = support(n, a, i);
    let right = t + r * support(m, b, j);
    let delta = right - left;
    let s = (delta[i] - v[i] * v.dot(delta)) / det;
    let q = (v[i] * s - v.dot(delta)).clamp(-b[j], b[j]);
    let wb = right + v * q;
    let wa = left + u * (wb - left)[i].clamp(-a[i], a[i]);
    out.normal = pa.rot * n;
    out.points[0] = ContactPoint { pos: pa.pos + pa.rot * ((wa + wb) * 0.5), depth, id: feature_id(feature(n, i), feature(m, j)) };
    out.len = 1;
    true
}

/// A pair `unit_race` refuses has no overlapping point; one it admits with no overlapping point gets the race's depth at
/// its deepest points (all four of a common-frame patch, which share one depth).
fn settle(out: &mut Manifold, depth: f32) {
    let points = &mut out.points[..usize::from(out.len)];
    if depth <= 0.0 {
        for p in points.iter_mut().filter(|p| p.depth > 0.0) {
            p.depth = 0.0;
        }
    } else if !points.iter().any(|p| p.depth > 0.0) {
        let deepest = points.iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max);
        for p in points.iter_mut().filter(|p| p.depth == deepest) {
            p.depth = depth;
        }
    }
}

/// The Next Generation box pair before the race: `boxes_with` (edge axes beat both faces), then `round` (collide/framed.rs
/// `round_to_faces`). A pair that holds contacts from the last step is read this way (collide/mod.rs
/// `collide_nextgen_with`): raced every step, a box turned 45° on a flat floor (solver-probes/client-friction dir45yaw45,
/// sliding at 30 studs/s) tipped 0.48 rad from frame 9, where Studio keeps it flat within 1e-5.
pub(super) fn boxes_held(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose, margin: f32, out: &mut Manifold, round: impl FnOnce(&mut Manifold)) -> bool {
    let hit = boxes_with(a, pa, b, pb, margin, true, out);
    if hit { round(out); }
    hit
}

/// The Next Generation box pair that holds no contact from the last step: `boxes_held`'s reading, except that a pair
/// that is not two axis-aligned turns and that `unit_race` reads within eps of touching is admitted or refused by the race
/// alone, after `round`; an edge winner it admits is `race_edge`'s point, and an admitted face winner keeps `boxes_with`'s
/// points, read with the margin widened to eps when it touches no closer.
///
/// Open lead, pair order: an admitted edge winner's point depends on which box is A. r-engine's A is the collider in the
/// lower `Bodies::shapes` slot (broad.rs builds `Pair(min, max)`); slots go out as assemblies are installed, and a freed
/// range is reused first-fit, so A is usually the assembly installed first. On Slope26.2_41D that is the ramp, and the
/// point turns the box 3.7:1 about z and x as Studio's does; with the box as A it would turn 1:2. Studio's own order is
/// unmeasured beyond that scene, so a scene that puts the box first and misses here is this lead, not a new bug.
///
/// Known miss, friction/ramp-admission-sweep Slope26.2_41A (1 of 276): Studio keeps 4 points. There, as on the sweep's
/// two one-corner partials (Slope26.2_41D, Slope28.7_66D, where Studio keeps 1), an edge undercuts the ramp's face by
/// one f32 ulp of the depth and wins the race. No depth threshold separates the three: an edge hysteresis >= 1e-7 gives
/// 41A its 4 points and the partials 4 as well. Untested lead: the split is in the edge contact built afterwards; the
/// old Edge branch's segment parameter |q| is 36 on 41A and 12 on the partials.
pub(super) fn boxes_nextgen(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose, margin: f32, out: &mut Manifold, round: impl FnOnce(&mut Manifold)) -> bool {
    let eps = (a.max_element() + b.max_element()) * 1e-6;
    let turned = !(axis_aligned(pa.rot) && axis_aligned(pb.rot));
    let raced = (turned && unit_sat()).then(|| (unit_pose(pa), unit_pose(pb)))
        .and_then(|(ua, ub)| unit_race(a, &ua, b, &ub).filter(|race| race.depth <= eps).map(|race| (race, ua, ub)));
    let Some((race, ua, ub)) = raced else { return boxes_held(a, pa, b, pb, margin, out, round) };
    let admit = race.depth > 0.0;
    let hit = match race.edge {
        Some(edge) if admit => race_edge(a, &ua, b, &ub, edge, race.depth, out),
        _ => false,
    } || boxes_with(a, pa, b, pb, margin, true, out)
        || admit && boxes_with(a, pa, b, pb, margin.max(eps), true, out);
    if !hit {
        return false;
    }
    round(out);
    settle(out, race.depth);
    true
}

#[derive(Clone, Copy, Default)]
struct ClipVertex {
    p: Vec3,
    incident: u32,
    reference: u32,
}

struct Incident {
    half: Vec3,
    rot: Mat3,
    offset: Vec3,
}

fn face_contacts(a: Vec3, incident: Incident, face_normal: (usize, f32), pose: &Pose, reverse: bool, margin: f32, out: &mut Manifold) -> Option<bool> {
    let Incident { half: b, rot: r, offset: t } = incident;
    let (axis, sign) = face_normal;
    let n = Vec3::AXES[axis] * sign;
    let dir = r.transpose() * -n;
    let face = dir.abs().max_position();
    let j = (face + 1) % 3;
    let k = (face + 2) % 3;
    let mut first = [ClipVertex::default(); 9];
    let mut second = [ClipVertex::default(); 9];
    let (mut poly, mut next) = (&mut first, &mut second);
    let mut len = 4;
    let mut nearest_edge = f32::INFINITY;
    let center = t + r.col(face) * (b[face] * dir[face].signum());
    let edge1 = r.col(j) * b[j];
    let edge2 = r.col(k) * b[k];
    let incident_face = mask(face, dir[face]);
    for (q, (s, w)) in [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)].into_iter().enumerate() {
        poly[q] = ClipVertex { p: center + edge1 * s + edge2 * w, incident: incident_face | mask(j, s) | mask(k, w), reference: mask(axis, sign) };
    }
    for i in [(axis + 1) % 3, (axis + 2) % 3] {
        for side in [-1.0, 1.0] {
            let count = len;
            len = 0;
            if count == 0 {
                return None;
            }
            let bit = mask(i, side);
            let mut last = poly[count - 1];
            let mut old = a[i] - side * last.p[i];
            for &cur in &poly[..count] {
                let d = a[i] - side * cur.p[i];
                nearest_edge = nearest_edge.min(d.abs());
                if (d < 0.0 && old > 0.0) || (d > 0.0 && old < 0.0) {
                    next[len] = ClipVertex {
                        p: last.p + (cur.p - last.p) * (old / (old - d)),
                        incident: last.incident & cur.incident,
                        reference: (last.reference & cur.reference) | bit,
                    };
                    len += 1;
                }
                if d >= 0.0 {
                    next[len] = cur;
                    if d == 0.0 {
                        next[len].reference |= bit;
                    }
                    len += 1;
                }
                last = cur;
                old = d;
            }
            std::mem::swap(&mut poly, &mut next);
        }
    }
    let mut num = 0;
    let mut deep = 0;
    let mut max_depth = f32::NEG_INFINITY;
    // Provenance from the clipping edges already identifies ordinary intersections.
    // A face-wide contact keeps its clipping features through a real tilt. If only
    // the incident edge reaches the reference plane, its coincident end features still matter.
    let roundoff = 16.0 * f32::EPSILON;
    let near_edge = nearest_edge <= roundoff * (a.max_element() + b.max_element())
        && (a[axis] - sign * center[axis] < -margin || dir.cross(Vec3::AXES[face]).length_squared() <= roundoff * roundoff);
    for i in 0..len {
        let mut q = poly[i];
        if near_edge {
            q.reference = face_feature(a, axis, sign, q.p);
            q.incident = face_feature(b, face, dir[face], r.transpose() * (q.p - t));
        }
        let depth = a[axis] - q.p[axis] * sign;
        if depth < -margin {
            continue;
        }
        if depth > max_depth {
            deep = num;
            max_depth = depth;
        }
        poly[num] = q;
        num += 1;
    }
    if num == 0 {
        return None;
    }
    let mut indices = [0, 1, 2, 3];
    if num > 4 {
        // Use the physical feature order to resolve numerically tied depths in a flat patch.
        if dir.cross(Vec3::AXES[face]).length_squared() < 1e-6 {
            let band = 4.0 * f32::EPSILON * (a.max_element() + b.max_element());
            deep = (0..num).filter(|&j| a[axis] - poly[j].p[axis] * sign >= max_depth - band)
                .min_by_key(|&j| if reverse { (poly[j].incident, poly[j].reference) } else { (poly[j].reference, poly[j].incident) }).unwrap_or(deep);
        }
        let x = (axis + 1) % 3;
        let y = (axis + 2) % 3;
        let base = poly[deep].p;
        let before = if deep == 0 { num - 1 } else { deep - 1 };
        let after = if deep + 1 == num { 0 } else { deep + 1 };
        let mut projected = [Vec2::ZERO; 9];
        let (mut far, mut distance) = (deep, 0.0);
        for (j, q) in poly[..num].iter().enumerate() {
            let v = Vec2::new(q.p[x] - base[x], q.p[y] - base[y]);
            projected[j] = v;
            if j != before && j != after && v.length_squared() > distance {
                distance = v.length_squared();
                far = j;
            }
        }
        // Keep the deepest point and its longest interior diagonal. The maximum-area quadrilateral on that diagonal
        // uses the vertex furthest from it on each side.
        let (mut low, mut high, mut left, mut right) = (0.0, 0.0, deep, deep);
        for (j, v) in projected[..num].iter().enumerate() {
            let area = projected[far].perp_dot(*v);
            if area < low {
                low = area;
                left = j;
            } else if area > high {
                high = area;
                right = j;
            }
        }
        if left == deep || right == deep {
            return None;
        }
        indices = [deep, left, far, right];
    }
    let count = num.min(4);
    for (i, &j) in indices[..count].iter().enumerate() {
        let q = poly[j];
        let depth = a[axis] - q.p[axis] * sign;
        let id = if reverse { feature_id(q.incident, q.reference) } else { feature_id(q.reference, q.incident) };
        if out.points[..i].iter().any(|p| p.id == id) {
            return None;
        }
        out.points[i] = ContactPoint { pos: pose.pos + pose.rot * (q.p + n * (depth * 0.5)), depth, id };
    }
    out.normal = pose.rot * (if reverse { -n } else { n });
    out.len = count as u8;
    Some(true)
}

/// The reference box face from a pair that first met exactly along a straight edge.
#[derive(Clone, Copy, Default)]
pub(in super::super) struct BoxEdge(u8);

impl BoxEdge {
    fn clear(&mut self) { self.0 = 0; }

    /// The two opposed faces are clipped again at their current poses. A gap across
    /// either tangent or along the old normal releases the old supporting edge.
    pub(in super::super) fn refresh(&mut self, a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, max_depth: f32, out: &mut Manifold) {
        let had_edge = self.0 != 0;
        if !matches!((a, b), (Shape::Box { .. }, Shape::Box { .. })) || out.len == 0 {
            self.clear();
            return;
        }
        if !had_edge && (out.len != 2 || out.points[..2].iter().any(|p| p.depth != 0.0)) { return; }
        let (fa, fb) = (super::poly::Frame::new(a, pa), super::poly::Frame::new(b, pb));
        let a = super::poly::Placed::new(a, &fa, pa, pa.pos);
        let b = super::poly::Placed::new(b, &fb, pb, pa.pos);
        let normal = out.normal.as_dvec3();
        let face = if had_edge { usize::from(self.0 - 1) } else { a.best_face(normal) };
        let n = a.normal(face);
        let incident = b.best_face(-n);
        if (!had_edge && n.dot(normal) < 1.0 - f64::from(f32::EPSILON)) || b.normal(incident).dot(-n) < 0.99995 {
            self.clear();
            return;
        }
        let mut clipped = Manifold::default();
        let depth = a.interval(n).1 - b.interval(n).0;
        let hit = if had_edge {
            // The incident box can tilt into the opening. Its lowest corner then lies
            // beyond the support. Measure depth at the two points that still touch.
            let eps = (a.radius() + b.radius()) * f64::from(f32::EPSILON);
            super::contacts::clip(super::contacts::Patch::Face(a, face), super::contacts::Patch::Face(b, incident),
                n, pa.pos, 0.0, eps, &mut clipped)
        } else {
            super::sat::flat_patch(a, b, n, depth, 0.0, pa.pos, &mut clipped)
        };
        if hit && clipped.len == 2 && clipped.points[..2].iter().all(|p| p.depth >= 0.0 && p.depth <= max_depth) {
            self.0 = 1 + face as u8;
            *out = clipped;
        } else {
            self.clear();
        }
    }
}

pub(super) fn boxes(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    boxes_with(a, pa, b, pb, margin, false, out)
}

/// `boxes`; with `edge_beats_both` (the Next Generation narrowphase) an edge axis has to beat both face depths by eps.
pub(super) fn boxes_with(a: Vec3, pa: &Pose, b: Vec3, pb: &Pose, margin: f32, edge_beats_both: bool, out: &mut Manifold) -> bool {
    if pa.rot != pb.rot {
        return oriented(a, pa, b, pb, margin, edge_beats_both, out)
            .unwrap_or_else(|| super::sat::collide(&Shape::Box { half: a }, pa, &Shape::Box { half: b }, pb, margin, out));
    }
    // In a common frame the contact rectangle is the intersection of two intervals in each tangent direction.
    let delta = pa.rot.transpose() * (pb.pos - pa.pos);
    let lower = (-a).max(delta - b);
    let upper = a.min(delta + b);
    let gaps = delta.abs() - (a + b);
    let sep = gaps.max(Vec3::ZERO);
    let dist2 = sep.length_squared();
    if dist2 > margin * margin {
        return false;
    }
    // Studio 0.747 measure-contact/overlap: a centered box exits at -X, and an X/Z tie exits at -Z.
    let axis = if gaps.z >= gaps.x.max(gaps.y) { 2 } else if gaps.y >= gaps.x { 1 } else { 0 };
    let signs = Vec3::select(delta.cmpgt(Vec3::ZERO), Vec3::ONE, Vec3::NEG_ONE);
    let n = if dist2 > 0.0 { sep * signs / dist2.sqrt() } else { Vec3::AXES[axis] * signs[axis] };
    let depth = if dist2 > 0.0 { -dist2.sqrt() } else { -gaps[axis] };
    let mut fixed = sep.cmpgt(Vec3::ZERO).bitmask() | (1 << axis);
    let mut low = lower;
    let mut high = upper;
    for k in 0..3 {
        if fixed & (1 << k) != 0 {
            let mid = 0.5 * (signs[k] * a[k] + delta[k] - signs[k] * b[k]);
            low[k] = mid;
            high[k] = mid;
        } else if low[k] == high[k] {
            fixed |= 1 << k;
        }
    }
    let normal = pa.rot * n;
    out.normal = normal;
    let mut len = 0;
    for mask in 0..8 {
        if mask & fixed != 0 {
            continue;
        }
        let mut p = low;
        let mut fa = 0u32;
        let mut fb = 0u32;
        for k in 0..3 {
            let bit = 1 << k;
            if mask & bit != 0 {
                p[k] = high[k];
            }
            if fixed & bit != 0 {
                fa |= bit << (if signs[k] < 0.0 { 3 } else { 0 });
                fb |= bit << (if signs[k] > 0.0 { 3 } else { 0 });
            } else if mask & bit == 0 {
                if -a[k] >= delta[k] - b[k] - 16.0 * f32::EPSILON * a[k] {
                    fa |= bit << 3;
                }
                if delta[k] - b[k] >= -a[k] - 16.0 * f32::EPSILON * b[k] {
                    fb |= bit << 3;
                }
            } else {
                if a[k] <= delta[k] + b[k] + 16.0 * f32::EPSILON * a[k] {
                    fa |= bit;
                }
                if delta[k] + b[k] <= a[k] + 16.0 * f32::EPSILON * b[k] {
                    fb |= bit;
                }
            }
        }
        out.points[len] = ContactPoint { pos: pa.pos + pa.rot * p, depth, id: feature_id(fa, fb) };
        len += 1;
    }
    out.len = len as u8;
    true
}

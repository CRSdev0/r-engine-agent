//! The Next Generation solver's points for a cylinder lying against a block, kept as Studio keeps them (FRICTION-O,
//! Studio 0.749).
//!
//! Studio starts such a pair with ONE point: the witness of a GJK on the 0.05-inset cores (the block's core minus the
//! cylinder's, first direction +Y) that stops once |v|² − v·w ≤ 10⁻³·|v|² (t5: 1 point for 7 solves, then 2, then 3;
//! t6/t7: 11 of 14 first patches to 4–6 digits in f64, Studio's own arithmetic is float32). The early stop leaves the
//! point off the cylinder's centre, so a cylinder set at rest on its side rolls or rocks from birth. TRIAGE-O's cuts
//! and FUZZ rows, witness from this f64 GJK against Studio:
//! - cyl-rest-origin (2x2x2 at the origin, g 196.2): across +1.727e-3 rolls it at 0.2259 rad/s², Studio 0.2256.
//! - cyl-rest-2043 (g 96), 2068, 2074, 2063: axial −0.0393, +0.0174, −0.0348, −0.0216 rock it about the vertical at
//!   0.0397, 0.0639, 0.1278 and 0.0114 rad/s per frame, Studio 0.0397, 0.0644, 0.1287 and 0.0114.
//!
//! Studio runs the witness again only once the cylinder has turned against the block by more than 10⁻³ over its
//! largest half size since the last run (t23, per-tick patches of 2043, 2063, 2068, 2074, 2109, 2150, 2153 and 2170: the
//! patch changes at turns × size of 1.04e-3 to 1.48e-3, never at 4.3e-4 to 9.0e-4). On a tilted cylinder the run lands
//! on the low end, which joins the kept point (2043: −0.0393, then +0.95, centroid 0.4554). A run that lands within 0.1
//! of a kept point along the axis leaves it as it is. Studio's own run starts from its last v, and on an untilted
//! cylinder on a small block its float32 v mirrors the point across the axis (2170: +4.9e-3, −4.9e-3, +5.9e-3), while
//! on a 240-stud floor its v's across part is rounding and the point stays (cyl-rest-origin rolls on). This f64 search
//! would mirror both, so it starts from +Y each time, which keeps the point on both.
//! Between runs a point keeps its axial coordinate and its offset across the axis from the centre (t6, t9), only its
//! depth is refreshed, a point that lifts clear drops out (t9: 3 points and 2 in turn), and the patch keeps the first
//! witness's normal (t9).
//!
//! The patch is given whichever way its normal points, so a block resting on a lying cylinder has it too
//! (shapes/block-on-cylinder and truss-on-cylinder: Studio one point for the first 14 solves where the rounded contact
//! gives two; r-engine's contact counts match Studio's from f1 to f12). Studio's points spreading along the whole axis from
//! the second tick under some resting blocks (t23 ot1/ot2, 2049, 2109) are not modelled yet. `R_ENGINE_NG_CYL_FIRST=0`
//! gives the patch only where its normal points up, as before.
//!
//! The same patch holds a cylinder lying on a wedge or a corner wedge (R_ENGINE_NG_GROW, on unless set to 0, which leaves the
//! patch to blocks with three points). Studio's counts per solve (L2 v10, shapes/cylinder-on-wedge, both takes): a
//! 2x2x2 cylinder set on a wedge's flat face has 1 point for 14 frames, where the rounded contact gives 2; one dropped
//! on a wedge has 1, 2, 3 and 4 points as it settles, with drops between. A patch on a wedge grows to four points, as
//! Studio's does (cylinder-on-wedge 4 from f54), and a run that lands clear of four kept points replaces the one whose
//! loss leaves the largest patch, never the deepest (Bullet's sortCachedPoints). A patch on a block keeps three and
//! replaces none: no shallow block-cylinder trace reaches four (t26's d15 does only on the deep path). Box and wedge
//! pairs are not grown: a block landing on a wedge and a wedge set on a block have Studio's 4 points from their first
//! solve, as the clipped contact gives. A wedge or corner wedge resting on a lying cylinder has the patch too, as a
//! block does, and Studio grows it (traced takes r0, L2 v13): shapes/wedge-on-cylinder's resting wedge has 1 point at
//! f1 and f2, 2 from f3 and 3 from f8; cornerwedge-on-cylinder's corner wedge 1 at its first solve, then 2, 3 and 4 by
//! f7. The rerun trigger (`TURN`) is interim, not fitted to Studio: with it r-engine's dropped cylinder has 1 point for its
//! first 12 solves, then 2, and does not reach Studio's 3 and 4 (L2 v12), and the resting wedge has 1 point to f4,
//! then 2; drop/cylinder-corner-low and hinge-pairs2 do not reach this patch.
use glam::{DMat3, DVec3, Quat, Vec3};
use super::cores::{core, INSET};
use super::{ContactPoint, Manifold, Pose, Shape};

/// Studio's GJK stops once the gap |v|² − v·w is under this share of |v|².
const STOP: f64 = 1e-3;
/// A fresh witness this close to a kept point along the axis is that point.
const SAME: f32 = 0.1;
/// The patch keeps its normal while the fresh witness's stays within this cosine of it.
const KEEP_NORMAL: f32 = 0.9;
/// A cylinder lies on the block while |axis·n| is under this; a cap that faces the block keeps the rounded contact.
const LYING: f32 = 0.5;
/// Feature ids of kept points, apart from the narrowphase's.
const ID: u32 = 0x5754_0000;
/// Studio keeps up to three (t5: 1 point, then 2, then 3), and four on a wedge with `grow` (see above).
const POINTS: usize = 4;
/// The witness runs again once the cylinder's turn against the block since the last run, times its largest half size,
/// passes this. Interim, not fitted to Studio (see above).
const TURN: f32 = 1e-3;

/// The patch for a block on any side of the cylinder, on unless `R_ENGINE_NG_CYL_FIRST=0`.
fn any_side() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_CYL_FIRST, &ON, |v| v != Some("0"))
}

/// R_ENGINE_NG_GROW=0 leaves the patch to cylinders on blocks, with three points.
fn grow() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_GROW, &ON, |v| v != Some("0"))
}

/// A kept point: its coordinate along the axis, its offset across it along axis × n, and its depth at the last redraw.
#[derive(Clone, Copy, Default, Debug)]
struct Kept {
    axial: f32,
    across: f32,
    depth: f32,
}

/// The kept point a run clear of four replaces: Bullet's sortCachedPoints in the patch's (axial, across) plane. The
/// deepest stays; of the rest, the one whose place the new point takes for the largest quad, the first on a tie.
fn replaced(kept: &[Kept; POINTS], new: Kept) -> usize {
    let deepest = (1..POINTS).fold(0, |b, i| if kept[i].depth > kept[b].depth { i } else { b });
    let at = |k: Kept| (k.axial, k.across);
    let (p, q) = (kept.map(at), at(new));
    let sub = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0, a.1 - b.1);
    let cross = |a: (f32, f32), b: (f32, f32)| (a.0 * b.1 - a.1 * b.0).abs();
    let area = [
        cross(sub(q, p[1]), sub(p[3], p[2])),
        cross(sub(q, p[0]), sub(p[3], p[2])),
        cross(sub(q, p[0]), sub(p[3], p[1])),
        cross(sub(q, p[0]), sub(p[2], p[1])),
    ];
    (0..POINTS).filter(|&i| i != deepest).fold(None, |b: Option<usize>, i| match b {
        Some(j) if area[j] >= area[i] => Some(j),
        _ => Some(i),
    }).unwrap_or(0)
}

/// A wedge's or corner wedge's core: its corners in its own frame, and whether a local point is inside it.
#[derive(Clone, Copy)]
struct Solid {
    corners: [DVec3; 6],
    len: usize,
    half: DVec3,
    corner_wedge: bool,
}

impl Solid {
    fn of(core: &Shape) -> Option<Self> {
        let (half, corner_wedge) = match *core {
            Shape::Wedge { half } => (half.as_dvec3(), false),
            Shape::CornerWedge { half } => (half.as_dvec3(), true),
            _ => return None,
        };
        let mut solid = Self { corners: [DVec3::ZERO; 6], len: 0, half, corner_wedge };
        // r-engine's corners (poly.rs): a wedge's top edge is at +z, a corner wedge's apex at (+x, +y, −z).
        for i in 0..8 {
            let s = DVec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 });
            let top = if corner_wedge { s.x > 0.0 && s.z < 0.0 } else { s.z > 0.0 };
            if s.y < 0.0 || top {
                solid.corners[solid.len] = s * half;
                solid.len += 1;
            }
        }
        Some(solid)
    }

    fn contains(&self, l: DVec3) -> bool {
        let (h, n) = (self.half, l / self.half);
        if !l.abs().cmple(h).all() { return false; }
        if self.corner_wedge { n.y - n.x <= 0.0 && n.y + n.z <= 0.0 } else { n.y - n.z <= 0.0 }
    }

    /// The farthest corner along `l`, on a tie the farthest along `tie` (a box's support, on a wedge).
    fn support(&self, l: DVec3, tie: DVec3) -> DVec3 {
        let mut best = self.corners[0];
        for &c in &self.corners[1..self.len] {
            let (s, b) = (dot(l, c), dot(l, best));
            if s > b || (s == b && dot(tie, c) > dot(tie, best)) { best = c; }
        }
        best
    }

    /// The core's point closest to `q`, which is outside it (local frame).
    fn nearest(&self, q: DVec3) -> DVec3 {
        let vertex = |d: DVec3| { let c = self.support(d, DVec3::ONE); Vertex { p: c - q, a: c, b: q } };
        let mut s = [Vertex::default(); 4];
        s[0] = vertex(-q);
        let (mut len, mut v, mut w8) = (1, s[0].p, [1.0, 0.0, 0.0]);
        for _ in 0..32 {
            let w = vertex(-v);
            let vv = dot(v, v);
            if vv - dot(v, w.p) <= 1e-12 * vv || s[..len].iter().any(|x| x.p == w.p) { break; }
            s[len] = w;
            len += 1;
            let Some(near) = closest(&s[..len]) else { break };
            let kept = near.idx.map(|i| s[i]);
            s[..near.count].copy_from_slice(&kept[..near.count]);
            len = near.count;
            v = near.v;
            w8 = near.weights;
        }
        (0..len).fold(DVec3::ZERO, |acc, k| acc + s[k].a * w8[k])
    }
}

/// A pair's kept witness points: empty unless the pair is a cylinder lying against a block. Every pair's contact cache
/// holds one, so it stays small.
#[derive(Clone, Copy, Default, Debug)]
pub struct WitnessPatch {
    /// From the block to the cylinder.
    normal: Vec3,
    /// The cylinder's rotation in the block's frame at the last run.
    turn: Quat,
    points: [Kept; POINTS],
    ids: [u16; POINTS],
    len: u8,
    /// The next point's id. It survives a reset, so a new point never takes a dropped one's id and its warm start.
    next: u16,
    /// The pair overlapped as its rounded contact on the last step. A patch starts only on a pair that has not, so a
    /// part pushed up out of a floor keeps its contact as it clears (solver-probes/position-shapes: a 4x2x2 cylinder
    /// set 0.3 into a floor rises smoothly in Studio; a fresh one-point patch 0.1 deep tipped it over).
    touched: bool,
}

#[derive(Clone, Copy, Default)]
struct Vertex {
    p: DVec3,
    a: DVec3,
    b: DVec3,
}

fn dot(a: DVec3, b: DVec3) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

/// Local axes are the columns of `rot`.
fn to_world(rot: &DMat3, l: DVec3) -> DVec3 {
    let (x, y, z) = (rot.x_axis, rot.y_axis, rot.z_axis);
    DVec3::new(x.x * l.x + y.x * l.y + z.x * l.z, x.y * l.x + y.y * l.y + z.y * l.z, x.z * l.x + y.z * l.y + z.z * l.z)
}

fn to_local(rot: &DMat3, d: DVec3) -> DVec3 {
    DVec3::new(dot(rot.x_axis, d), dot(rot.y_axis, d), dot(rot.z_axis, d))
}

struct Cores {
    block: DVec3,
    block_rot: DMat3,
    half: DVec3,
    /// A wedge's core in place of the box `half` gives.
    solid: Option<Solid>,
    /// The side, ±1 per local axis, the block's support takes on a zero direction component.
    tie: DVec3,
    cylinder: DVec3,
    cylinder_rot: DMat3,
    r: f64,
    h: f64,
}

#[derive(Clone, Copy)]
struct Nearest {
    sq: f64,
    idx: [usize; 3],
    weights: [f64; 3],
    count: usize,
    v: DVec3,
}

/// The closest point to the origin of a simplex's faces, edges and vertices, the first smallest in subset order.
fn closest(s: &[Vertex]) -> Option<Nearest> {
    let mut best: Option<Nearest> = None;
    for m in 1..(1usize << s.len()) {
        let mut idx = [0; 3];
        let mut count = 0;
        for i in (0..s.len()).filter(|i| (m >> i) & 1 == 1) {
            if count == 3 { count = 4; break; }
            idx[count] = i;
            count += 1;
        }
        let p = |k: usize| s[idx[k]].p;
        let w = match count {
            1 => [1.0, 0.0, 0.0],
            2 => {
                let e = p(1) - p(0);
                let t = -dot(p(0), e) / dot(e, e);
                if t <= 0.0 || t >= 1.0 { continue; }
                [1.0 - t, t, 0.0]
            }
            3 => {
                let (e, g) = (p(1) - p(0), p(2) - p(0));
                let (d00, d01, d11) = (dot(e, e), dot(e, g), dot(g, g));
                let (d20, d21) = (-dot(p(0), e), -dot(p(0), g));
                let den = d00 * d11 - d01 * d01;
                if den == 0.0 { continue; }
                let v = (d11 * d20 - d01 * d21) / den;
                let u = (d00 * d21 - d01 * d20) / den;
                if v <= 0.0 || u <= 0.0 || v + u >= 1.0 { continue; }
                [1.0 - v - u, v, u]
            }
            _ => continue,
        };
        let v = (0..count).fold(DVec3::ZERO, |acc, k| acc + p(k) * w[k]);
        let sq = dot(v, v);
        if best.is_none_or(|b| sq < b.sq) { best = Some(Nearest { sq, idx, weights: w, count, v }); }
    }
    best
}

impl Cores {
    /// A box's support takes the side `tie` gives on a zero direction component.
    fn block_support(&self, d: DVec3) -> DVec3 {
        let l = to_local(&self.block_rot, d);
        if let Some(solid) = &self.solid { return self.block + to_world(&self.block_rot, solid.support(l, self.tie)); }
        let side = |c: f64, h: f64, t: f64| if c < 0.0 { -h } else if c > 0.0 { h } else { t * h };
        let (h, t) = (self.half, self.tie);
        self.block + to_world(&self.block_rot, DVec3::new(side(l.x, h.x, t.x), side(l.y, h.y, t.y), side(l.z, h.z, t.z)))
    }

    /// The sides a fresh patch's search takes on a zero component: on each of the block's axes across the cylinder's,
    /// the side away from the cylinder's centre. EVENTS-O's ev-cyl/witness-sign probes (2x2x2 cylinders set on blocks,
    /// Studio 0.749): a cylinder 0.25 off a 6x6x6 block's centre line rolls 7.50e-4 stud/s by f3 away from it, either
    /// way, where this search gives 7.48e-4; set 1 off, the same side (1.55e-4, here 3.85e-5). A cylinder on the centre
    /// line has no away side, and Studio's float32 search then lands by its rounding, which this only stands in for: the
    /// point goes to − where the block's half height less 0.05 rounds up in float32 (6 tall: 9 world positions from z
    /// −1620 to 5000, widths 2.2 to 60, lengths 2.2, 10 and 60) and to + where it rounds down (heights 1, 2 and 20,
    /// the 190x2 and 240x1 floors of t7b and TRIAGE-O's cuts). It misses a block 3 long (+ at both positions) and a
    /// cylinder 0.5 along its axis from the centre (+). Along the cylinder's axis the side stays +, and reruns keep + on
    /// every axis (Studio's own start from its last v, see above).
    fn first_ties(block_rot: &DMat3, block: DVec3, outer: Vec3, cylinder: DVec3, axis: DVec3) -> DVec3 {
        let rel = to_local(block_rot, cylinder - block);
        let along = to_local(block_rot, axis);
        let up = to_local(block_rot, DVec3::Y).abs();
        let k = if up.x >= up.y && up.x >= up.z { 0 } else if up.y >= up.z { 1 } else { 2 };
        // Each half size less 0.05 on its own in float32 (the cores here round their insets to the largest axis,
        // which this does not follow).
        let rounded_up = f64::from(outer[k] - INSET) > f64::from(outer[k]) - 0.05;
        let tie = |i: usize| {
            if along[i].abs() >= f64::from(LYING) { 1.0 }
            else if rel[i] > 0.0 { -1.0 }
            else if rel[i] < 0.0 { 1.0 }
            else if rounded_up { -1.0 } else { 1.0 }
        };
        DVec3::new(tie(0), tie(1), tie(2))
    }

    /// A cylinder's support takes the sign of a zero axial component (t7b: −0 for an unturned cylinder, +0 after a yaw)
    /// and the local +y across a direction along the axis.
    fn cylinder_support(&self, d: DVec3) -> DVec3 {
        let l = to_local(&self.cylinder_rot, d);
        let n = l.y.hypot(l.z);
        let (y, z) = if n != 0.0 { (l.y / n, l.z / n) } else { (1.0, 0.0) };
        self.cylinder + to_world(&self.cylinder_rot, DVec3::new(self.h.copysign(l.x), y * self.r, z * self.r))
    }

    fn support(&self, d: DVec3) -> Vertex {
        let (a, b) = (self.block_support(d), self.cylinder_support(-d));
        Vertex { p: a - b, a, b }
    }

    /// Studio's early-stopped witness: the midpoint of the cores' witnesses and v, the block's core minus the
    /// cylinder's. None once the cores touch or overlap, where Studio's deep search takes over: the search stops only
    /// with the whole difference beyond the plane v·x = v·w > 0, which overlapping cores never give (CONTACT-O).
    fn witness(&self) -> Option<(DVec3, DVec3)> {
        let mut s = [Vertex::default(); 4];
        s[0] = self.support(DVec3::Y);
        let mut len = 1;
        let mut v = s[0].p;
        let mut w8 = [1.0, 0.0, 0.0];
        for _ in 0..64 {
            let vv = dot(v, v);
            if vv <= 1e-18 { return None; }
            let w = self.support(-v);
            let lower = dot(v, w.p);
            if vv - lower <= STOP * vv || s[..len].iter().any(|x| dot(x.p - w.p, x.p - w.p) == 0.0) {
                if lower <= 0.0 { return None; }
                let a = (0..len).fold(DVec3::ZERO, |acc, k| acc + s[k].a * w8[k]);
                let b = (0..len).fold(DVec3::ZERO, |acc, k| acc + s[k].b * w8[k]);
                return Some(((a + b) * 0.5, v));
            }
            s[len] = w;
            len += 1;
            let near = closest(&s[..len])?;
            let kept = near.idx.map(|i| s[i]);
            s[..near.count].copy_from_slice(&kept[..near.count]);
            len = near.count;
            v = near.v;
            w8 = near.weights;
        }
        None
    }
}

impl WitnessPatch {
    /// Gives `out`, a pair's rounded contact, Studio's kept witness points when the pair is a cylinder lying against a
    /// block with its core clear of the block's core. Otherwise forgets its points and leaves `out` as it is.
    pub fn update(&mut self, a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) {
        // (R_ENGINE_NEXTGEN_CYL_WITNESS=0 leaves every pair its rounded contact, for scoring the change)
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !crate::env_track::cached(crate::env_track::Key::R_ENGINE_NEXTGEN_CYL_WITNESS, &ON, |v| v != Some("0")) {
            return;
        }
        if !self.keep(a, pa, b, pb, margin, out) {
            self.restart(Vec3::ZERO);
            self.touched = out.points[..usize::from(out.len)].iter().any(|p| p.depth > 0.0);
        }
    }

    fn restart(&mut self, normal: Vec3) {
        *self = Self { normal, next: self.next, ..Self::default() };
    }

    fn keep(&mut self, a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
        let solid = |s: &Shape| matches!(s, Shape::Box { .. }) || grow() && matches!(s, Shape::Wedge { .. } | Shape::CornerWedge { .. });
        let (flip, block, block_pose, cylinder, pose) = match (a, b) {
            (_, Shape::Cylinder { .. }) if solid(a) => (false, a, pa, b, pb),
            (Shape::Cylinder { .. }, _) if solid(b) => (true, b, pb, a, pa),
            _ => return false,
        };
        if self.len == 0 && self.touched { return false; }
        let &Shape::Cylinder { r: radius, half_len: length } = cylinder else { return false };
        let (&Shape::Box { half: outer } | &Shape::Wedge { half: outer } | &Shape::CornerWedge { half: outer }) = block else { return false };
        let (Some((block_core, ib)), Some((Shape::Cylinder { r, half_len }, ic))) = (core(block), core(cylinder)) else { return false };
        let (Shape::Box { half } | Shape::Wedge { half } | Shape::CornerWedge { half }) = block_core else { return false };
        let wedge = Solid::of(&block_core);
        let axis = pose.rot.x_axis;
        let turn = Quat::from_mat3(&(block_pose.rot.transpose() * pose.rot));
        let since = self.turn.conjugate() * turn;
        if self.len == 0 || 2.0 * Vec3::new(since.x, since.y, since.z).length().min(1.0).asin() * radius.max(length) > TURN {
            let tie = if self.len == 0 {
                let (at, rot) = (block_pose.pos.as_dvec3(), block_pose.rot.as_dmat3());
                Cores::first_ties(&rot, at, outer, pose.pos.as_dvec3(), axis.as_dvec3())
            } else {
                DVec3::ONE
            };
            let cores = Cores {
                block: block_pose.pos.as_dvec3(), block_rot: block_pose.rot.as_dmat3(), half: half.as_dvec3(), solid: wedge,
                tie,
                cylinder: pose.pos.as_dvec3(), cylinder_rot: pose.rot.as_dmat3(), r: f64::from(r), h: f64::from(half_len),
            };
            let Some((mid, v)) = cores.witness() else { return false };
            let fresh = (-v).normalize().as_vec3();
            let facing = any_side() || fresh.y > 0.0;
            if !fresh.is_finite() || !facing || axis.dot(fresh).abs() >= LYING { return false; }
            if self.len == 0 || self.normal.dot(fresh) < KEEP_NORMAL { self.restart(fresh); }
            self.turn = turn;
            let rel = (mid - cores.cylinder).as_vec3();
            let new = Kept { axial: axis.dot(rel), across: axis.cross(self.normal).normalize().dot(rel), depth: 0.0 };
            let count = usize::from(self.len);
            let most = if grow() && cores.solid.is_some() { POINTS } else { 3 };
            if self.points[..count].iter().all(|k| (k.axial - new.axial).abs() > SAME) {
                let slot = if count < most { self.len += 1; count } else if most == POINTS { replaced(&self.points, new) } else { POINTS };
                if slot < POINTS {
                    self.points[slot] = new;
                    self.ids[slot] = self.next;
                    self.next = self.next.wrapping_add(1);
                }
            }
        }
        let n = self.normal;
        let side = axis.cross(n).normalize();
        // Every point is redrawn at the bottom of the core's rim, at its axial coordinate and its offset across. Its
        // depth is the insets less the cores' distance there: past a block's edge the closest point is on the edge, and
        // the distance, not its part along n, gives the rounded edge (CONTACT-O). A rim inside the block's core means
        // the cores overlap, which is the deep search's, as for a run that finds no separation.
        let down = (-n + axis * axis.dot(n)).normalize();
        // The depth is worked in f64 from the float32 poses and cores: the insets are rounded so that a core grown back
        // is its shape exactly, so a cylinder set exactly on a block reads 0 here, as its rounded contact does, and waits
        // for overlap like any new contact (CONTACT-O's strict admission); in float32 it read about +1e-7.
        let (block_at, block_rot, inverse) = (block_pose.pos.as_dvec3(), block_pose.rot.as_dmat3(), block_pose.rot.transpose().as_dmat3());
        let (core_half, insets) = (half.as_dvec3(), f64::from(ib) + f64::from(ic));
        let mut len = 0;
        // Drawn aside, so that a later rim inside the block's core leaves `out` the rounded contact whole.
        let mut drawn = out.points;
        let (points, ids) = (self.points, self.ids);
        for (&k, &id) in points.iter().zip(&ids).take(usize::from(self.len)) {
            let rim = pose.pos.as_dvec3() + axis.as_dvec3() * f64::from(k.axial) + down.as_dvec3() * f64::from(r);
            let inside = inverse * (rim - block_at);
            let local = match &wedge {
                Some(solid) if solid.contains(inside) => return false,
                Some(solid) => solid.nearest(inside),
                None if inside.abs().cmple(core_half).all() => return false,
                None => inside.clamp(-core_half, core_half),
            };
            let face = block_at + block_rot * local;
            let depth = (insets - rim.distance(face)) as f32;
            if depth < -margin { continue; }
            let mid = ((rim + face) * 0.5).as_vec3();
            drawn[len] = ContactPoint { pos: mid + n * ((ib - ic) * 0.5) + side * k.across, depth, id: ID | u32::from(id) };
            self.points[len] = Kept { depth, ..k };
            self.ids[len] = id;
            len += 1;
        }
        self.len = len as u8;
        if len == 0 { return false; }
        out.points = drawn;
        out.len = len as u8;
        out.normal = if flip { -n } else { n };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Mat3, Quat};

    fn floor(size: Vec3, top: f32) -> (Shape, Pose) {
        (Shape::Box { half: size * 0.5 }, Pose { pos: Vec3::new(0.0, top - size.y * 0.5, 0.0), rot: Mat3::IDENTITY })
    }

    fn lying(size: f32, at: Vec3) -> (Shape, Pose) {
        (Shape::Cylinder { r: size * 0.5, half_len: size * 0.5 }, Pose { pos: at, rot: Mat3::IDENTITY })
    }

    /// The first point of a fresh patch, relative to the cylinder's centre, and its normal.
    fn first(floor: &(Shape, Pose), cylinder: &(Shape, Pose)) -> (Vec3, Vec3, f32) {
        let mut patch = WitnessPatch::default();
        let mut m = Manifold::default();
        assert!(super::super::collide_rounded(&floor.0, &floor.1, &cylinder.0, &cylinder.1, 0.0, &mut m));
        patch.update(&floor.0, &floor.1, &cylinder.0, &cylinder.1, 0.0, &mut m);
        assert_eq!(m.len, 1);
        (m.points[0].pos - cylinder.1.pos, m.normal, m.points[0].depth)
    }

    #[test]
    fn nextgen_lying_cylinder_starts_from_studios_early_stopped_witness() {
        // t7b q01: a 2x2x2 cylinder at y 0.999 on a 190x2x190 floor. Studio's point is z +2.1801e-3, its normal z
        // 5.2416e-8; the f64 GJK gives +2.17748e-3 and 5.2203e-8.
        let (at, n, depth) = first(&floor(Vec3::new(190.0, 2.0, 190.0), 0.0), &lying(2.0, Vec3::new(0.0, 0.999, 0.0)));
        assert!((at.z - 2.177483e-3).abs() < 2e-8 && at.x.abs() < 1e-6, "{at}");
        assert!((n.z + 5.2203e-8).abs() < 1e-11 && (n.y - 1.0).abs() < 1e-7, "{n}");
        assert!((depth - 1e-3).abs() < 1e-6, "{depth}");
        // TRIAGE-O's cuts on a 240x1x240 floor, sunk 0.001: across +1.7267e-3 at the origin, axial −0.03929 at (5, 1, −1.5).
        let wide = floor(Vec3::new(240.0, 1.0, 240.0), 0.0);
        let (at, ..) = first(&wide, &lying(2.0, Vec3::new(0.0, 0.999, 0.0)));
        assert!((at.z - 1.726656e-3).abs() < 2e-8 && at.x.abs() < 1e-6, "{at}");
        // Away from the origin the f32 point is good to its ulp there.
        let (at, ..) = first(&wide, &lying(2.0, Vec3::new(5.0, 0.999, -1.5)));
        assert!((at.x + 0.0392887).abs() < 2e-6 && (at.z - 1.547279e-3).abs() < 2e-7, "{at}");
        let (at, ..) = first(&wide, &lying(1.5, Vec3::new(-3.0, 0.749, -0.7)));
        assert!((at.x - 0.0174057).abs() < 2e-6 && (at.z - 3.171337e-4).abs() < 2e-7, "{at}");
    }

    #[test]
    fn nextgen_lying_cylinder_starts_away_from_its_offset_on_a_block() {
        // EVENTS-O ev-cyl/witness-sign2, one 240 Hz tick after a 2x2x2 cylinder is set on a 6x6x6 block (y 1 − g/240²).
        let block = floor(Vec3::splat(6.0), 0.0);
        let across = |dz: f32| first(&block, &lying(2.0, Vec3::new(0.0, 0.996_593_8, dz))).0.z;
        let near = |got: f32, want: f32| (got - want).abs() < 0.01 * want.abs();
        // Centred: 3 − 0.05 rounds up in float32, so the point goes to − and Studio rolls it +z.
        assert!(near(across(0.0), -4.86e-4), "{}", across(0.0));
        // Off the centre line it goes away from the offset, mirrored either way.
        let (plus, minus) = (across(0.25), across(-0.25));
        assert!(near(plus, -9.18e-5) && near(minus, 9.18e-5), "{plus} {minus}");
        // On a 6x1x6 block 0.5 − 0.05 rounds down: +.
        let low = floor(Vec3::new(6.0, 1.0, 6.0), 0.0);
        let centred = first(&low, &lying(2.0, Vec3::new(0.0, 0.996_593_8, 0.0))).0.z;
        assert!(near(centred, 4.86e-4), "{centred}");
    }

    #[test]
    fn nextgen_lying_cylinder_set_exactly_on_a_block_reads_no_depth() {
        // shapes/cylinder-on-block's Rest: a 2x2x2 cylinder at (-14, 4, 0) on a 6x6x6 block at (-14, 0, 0). Studio lets
        // it fall one 240 Hz tick (f1 y 3.99658 = 4 − g/240²) before the contact starts, so its first witness must read
        // no overlap, as the rounded contact does, and wait for strict admission like any new contact.
        let block = (Shape::Box { half: Vec3::splat(3.0) }, Pose { pos: Vec3::new(-14.0, 0.0, 0.0), rot: Mat3::IDENTITY });
        let depth_at = |y: f32| {
            let cylinder = lying(2.0, Vec3::new(-14.0, y, 0.0));
            let mut m = Manifold::default();
            assert!(super::super::collide_rounded(&block.0, &block.1, &cylinder.0, &cylinder.1, 0.01, &mut m));
            WitnessPatch::default().update(&block.0, &block.1, &cylinder.0, &cylinder.1, 0.01, &mut m);
            assert_eq!(m.len, 1);
            m.points[0].depth
        };
        assert_eq!(depth_at(4.0), 0.0);
        assert!((depth_at(3.999) - 1e-3).abs() < 1e-6);
    }

    #[test]
    fn nextgen_lying_cylinder_keeps_its_points_and_drops_a_lifted_end() {
        let (floor_shape, floor_pose) = floor(Vec3::new(240.0, 1.0, 240.0), 0.0);
        let cylinder = Shape::Cylinder { r: 1.0, half_len: 1.0 };
        let mut patch = WitnessPatch::default();
        let mut step = |pose: Pose| {
            let mut m = Manifold::default();
            if !super::super::collide_rounded(&floor_shape, &floor_pose, &cylinder, &pose, 0.0, &mut m) { return Vec::new(); }
            patch.update(&floor_shape, &floor_pose, &cylinder, &pose, 0.0, &mut m);
            m.points[..usize::from(m.len)].iter().map(|p| (p.pos - pose.pos, p.depth, p.id)).collect::<Vec<_>>()
        };
        // Born resting: one point, axially off the centre.
        let rest = Pose { pos: Vec3::new(5.0, 0.998, -1.5), rot: Mat3::IDENTITY };
        let one = step(rest);
        assert_eq!(one.len(), 1);
        // Rolled 5e-4 rad about its axis and moved on, under the turn that runs the witness again: the same one point.
        let again = step(Pose { pos: Vec3::new(5.0, 0.998, -1.5005), rot: Mat3::from_quat(Quat::from_rotation_x(-5e-4)) });
        assert!(again.len() == 1 && again[0].2 == one[0].2 && (again[0].0 - one[0].0).length() < 1e-5, "{again:?} against {one:?}");
        // Rolled 0.05 rad: the witness runs again, and the kept point keeps its place under the centre. (The float32
        // rotation leaves the axis tilted by ~1e-8, which the f64 search follows to an end, so an end point may join.)
        let again = step(Pose { pos: Vec3::new(5.0, 0.998, -1.55), rot: Mat3::from_quat(Quat::from_rotation_x(-0.05)) });
        assert!(again.iter().any(|p| p.2 == one[0].2 && (p.0 - one[0].0).length() < 1e-5), "{again:?} against {one:?}");
        // Tipped 2° about z, its +x end lifts clear and only points at the −x end stay.
        let tipped = Pose { pos: Vec3::new(5.0, 1.028, -1.5), rot: Mat3::from_quat(Quat::from_rotation_z(2f32.to_radians())) };
        let left = step(tipped);
        assert!(!left.is_empty() && left.iter().all(|p| p.0.x < 0.0 && p.1 >= 0.0), "{left:?}");
    }

    #[test]
    fn nextgen_lying_cylinder_runs_its_witness_again_after_a_thousandth_turn() {
        // t23: Studio's 2043 cylinder (2x2x2 at (5, 1, −1.5), one point at axial −0.0393) keeps that one point through
        // smaller turns and gains its low end once the turn passes 1e-3 over its half size of 1.
        let (floor_shape, floor_pose) = floor(Vec3::new(240.0, 1.0, 240.0), 0.0);
        let cylinder = Shape::Cylinder { r: 1.0, half_len: 1.0 };
        for (tilt, points) in [(0.9e-3, 1), (1.1e-3, 2)] {
            let mut patch = WitnessPatch::default();
            let mut step = |pose: Pose| {
                let mut m = Manifold::default();
                assert!(super::super::collide_rounded(&floor_shape, &floor_pose, &cylinder, &pose, 0.0, &mut m));
                patch.update(&floor_shape, &floor_pose, &cylinder, &pose, 0.0, &mut m);
                m.points[..usize::from(m.len)].iter().map(|p| p.pos - pose.pos).collect::<Vec<_>>()
            };
            assert_eq!(step(Pose { pos: Vec3::new(5.0, 0.998, -1.5), rot: Mat3::IDENTITY }).len(), 1);
            // Turned about z so that the +x end dips.
            let tilted = step(Pose { pos: Vec3::new(5.0, 0.998, -1.5), rot: Mat3::from_quat(Quat::from_rotation_z(-tilt)) });
            assert_eq!(tilted.len(), points, "tilt {tilt}: {tilted:?}");
            assert!(points == 1 || tilted.iter().any(|p| (p.x - 0.95).abs() < 1e-3), "tilt {tilt}: {tilted:?}");
        }
        // A block resting on a lying cylinder has the one witness point.
        let block = (Shape::Box { half: Vec3::splat(1.0) }, Pose { pos: Vec3::new(0.0, 1.999, 0.0), rot: Mat3::IDENTITY });
        let pose = Pose { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let mut m = Manifold::default();
        assert!(super::super::collide_rounded(&block.0, &block.1, &cylinder, &pose, 0.0, &mut m));
        let mut patch = WitnessPatch::default();
        patch.update(&block.0, &block.1, &cylinder, &pose, 0.0, &mut m);
        assert_eq!((patch.len, m.len), (1, 1));
        assert!(m.normal.y < -0.999, "{:?}", m.normal);
    }

    #[test]
    fn nextgen_lying_cylinder_leaves_deep_pairs_and_block_edges_to_the_rounded_contact() {
        // CONTACT-O's review of the first version.
        let cylinder = Shape::Cylinder { r: 1.0, half_len: 1.0 };
        let step = |patch: &mut WitnessPatch, block: &(Shape, Pose), x: f32, y: f32| {
            let pose = Pose { pos: Vec3::new(x, y, 0.0), rot: Mat3::IDENTITY };
            let mut m = Manifold::default();
            assert!(super::super::collide_rounded(&block.0, &block.1, &cylinder, &pose, 0.0, &mut m));
            let rounded = m;
            patch.update(&block.0, &block.1, &cylinder, &pose, 0.0, &mut m);
            (rounded, m)
        };
        // Cores 0.1 into each other: the GJK finds no separation, so the pair keeps its rounded contact. It keeps it
        // while it still overlaps, cores clear or not, and once it stops overlapping a patch starts over under a new
        // id, so no warm start is inherited.
        let wide = floor(Vec3::new(240.0, 1.0, 240.0), 0.0);
        let mut patch = WitnessPatch::default();
        let (_, born) = step(&mut patch, &wide, 0.0, 0.999);
        assert_eq!((born.len, born.points[0].id), (1, ID));
        let (rounded, deep) = step(&mut patch, &wide, 0.0, 0.8);
        assert_eq!(patch.len, 0);
        assert_eq!((deep.len, deep.points[0].id, deep.points[0].depth), (rounded.len, rounded.points[0].id, rounded.points[0].depth));
        let (rounded, risen) = step(&mut patch, &wide, 0.0, 0.999);
        assert_eq!(patch.len, 0);
        assert_eq!((risen.len, risen.points[0].id), (rounded.len, rounded.points[0].id));
        // The rounded contact stops overlapping.
        patch.touched = false;
        let (_, clear) = step(&mut patch, &wide, 0.0, 0.999);
        assert_eq!((clear.len, clear.points[0].id), (1, ID | 1));
        // A point kept at the centre of a cylinder moved across a 4x1x4 block's edge stands 0.5 past it: the edge's
        // closest point is 0.55 away, so it drops out instead of keeping the face's depth.
        let block = floor(Vec3::new(4.0, 1.0, 4.0), 0.0);
        let mut patch = WitnessPatch { normal: Vec3::Y, len: 1, next: 1, ..WitnessPatch::default() };
        let (_, m) = step(&mut patch, &block, 2.5, 0.999);
        assert!(m.len > 0);
        for p in &m.points[..usize::from(m.len)] {
            assert!(p.pos.x < 2.0 + 1e-4 && p.depth < 1e-3 + 1e-6, "{p:?}");
        }
    }

    #[test]
    fn nextgen_lying_cylinder_under_a_block_keeps_one_point() {
        let step = |patch: &mut WitnessPatch, block: &(Shape, Pose), cylinder: &(Shape, Pose)| {
            let mut m = Manifold::default();
            assert!(super::super::collide_rounded(&block.0, &block.1, &cylinder.0, &cylinder.1, 0.0, &mut m));
            let rounded = m;
            patch.update(&block.0, &block.1, &cylinder.0, &cylinder.1, 0.0, &mut m);
            (rounded, m)
        };
        // A 4.5x2x2 drum along z, 0.001 into the underside of a 5x0.65x3 bed (measure-contact/hinge-pairs2's pair with
        // its cores clear): one witness point under the bed on its first tick and on the next, where the rounded
        // contact gives more.
        let bed = (Shape::Box { half: Vec3::new(2.5, 0.325, 1.5) }, Pose { pos: Vec3::new(0.0, 100.0, 0.0), rot: Mat3::IDENTITY });
        let drum = |depth: f32| (
            Shape::Cylinder { r: 1.0, half_len: 2.25 },
            Pose { pos: Vec3::new(1.8, 100.0 - 0.325 + depth - 1.0, 0.0), rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2) },
        );
        let mut patch = WitnessPatch::default();
        for tick in 0..2 {
            let (rounded, kept) = step(&mut patch, &bed, &drum(0.001));
            assert!(rounded.len > 1, "tick {tick}");
            assert_eq!(kept.len, 1, "tick {tick}");
            assert!(kept.normal.y < -0.999 && (kept.points[0].depth - 0.001).abs() < 1e-4, "tick {tick}: {:?} {:?}", kept.normal, kept.points[0]);
        }
        // hinge-pairs2's drum is born 0.1 in, where the cores touch: it keeps the rounded contact.
        let mut patch = WitnessPatch::default();
        let (rounded, born) = step(&mut patch, &bed, &drum(0.1));
        assert_eq!(patch.len, 0);
        assert_eq!((born.len, born.points[0].depth), (rounded.len, rounded.points[0].depth));
    }

    #[test]
    fn nextgen_lying_cylinder_on_a_wedge_face_starts_with_the_blocks_one_point() {
        // shapes/cylinder-on-wedge: a 2x2x2 cylinder on a 6x6x6 wedge turned over (its flat face up), Studio 1 point for
        // 14 frames. Sunk 0.001, the wedge's patch is the block's: the face's corners are the box's, and so are the ties.
        let rot = Mat3::from_rotation_x(std::f32::consts::PI);
        let pose = Pose { pos: Vec3::ZERO, rot };
        let cylinder = lying(2.0, Vec3::new(0.0, 3.999, 0.0));
        let (on_box, n_box, d_box) = first(&(Shape::Box { half: Vec3::splat(3.0) }, pose), &cylinder);
        let (on_wedge, n_wedge, d_wedge) = first(&(Shape::Wedge { half: Vec3::splat(3.0) }, pose), &cylinder);
        assert!(on_wedge.distance(on_box) < 1e-6 && n_wedge.distance(n_box) < 1e-6, "{on_wedge} {on_box}");
        assert!((d_wedge - d_box).abs() < 1e-7 && (d_wedge - 1e-3).abs() < 1e-5, "{d_wedge} {d_box}");
        // A corner wedge's square face, the same way.
        let (on_corner, ..) = first(&(Shape::CornerWedge { half: Vec3::splat(3.0) }, pose), &cylinder);
        assert!(on_corner.distance(on_box) < 1e-6, "{on_corner} {on_box}");
    }

    #[test]
    fn nextgen_patch_full_of_four_keeps_its_deepest_and_its_largest_spread() {
        let k = |axial: f32, across: f32, depth: f32| Kept { axial, across, depth };
        let kept = [k(-1.0, 0.01, 0.01), k(-0.3, -0.01, 0.02), k(0.3, 0.01, 0.005), k(1.0, -0.01, 0.01)];
        // Quads without point 0: 0.025; without point 2: 0.013; without point 3: 0.038. Point 1 is the deepest.
        assert_eq!(replaced(&kept, k(0.6, 0.0, 0.0)), 3);
        let deep_first = [k(-1.0, 0.01, 0.03), kept[1], kept[2], kept[3]];
        assert_ne!(replaced(&deep_first, k(-0.7, 0.0, 0.0)), 0);
    }

    #[test]
    fn nextgen_wedge_core_contains_and_nears_as_its_faces_do() {
        let wedge = Solid::of(&Shape::Wedge { half: Vec3::splat(1.0) }).unwrap();
        assert_eq!(wedge.len, 6);
        assert!(wedge.contains(DVec3::new(0.0, -0.5, 0.5)) && !wedge.contains(DVec3::new(0.0, 0.5, -0.5)));
        // Above the slope's middle, the nearest point is straight down the slope's normal.
        let q = DVec3::new(0.2, 1.0, -1.0);
        assert!(wedge.nearest(q).distance(DVec3::new(0.2, 0.0, 0.0)) < 1e-9, "{}", wedge.nearest(q));
        let corner = Solid::of(&Shape::CornerWedge { half: Vec3::splat(1.0) }).unwrap();
        assert_eq!(corner.len, 5);
        assert!(corner.contains(DVec3::new(0.9, 0.8, -0.9)) && !corner.contains(DVec3::new(-0.9, 0.8, -0.9)));
        assert!(corner.nearest(DVec3::new(0.0, -3.0, 0.0)).distance(DVec3::new(0.0, -1.0, 0.0)) < 1e-9);
    }
}

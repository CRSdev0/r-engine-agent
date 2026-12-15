//! Narrowphase: contact manifolds for every ordered pair of collider shapes.
//!
//! # Changing contact rules
//! Several places restate one rule for speed. Each must give the answer of the plain code bit for bit, and
//! `differential.rs` (run by `cargo test`) compares the whole module with `reference/`, the narrowphase before these
//! fast paths, on random, drifted, adversarial and boundary inputs. When you change a rule:
//! - `reference/` is a verbatim copy of this module's arithmetic (types renamed). Apply the same change there, in the
//!   same commit, so the differential test keeps comparing like with like.
//! - `poly::Frame` stores `rot * local_normal(i)` and `rot.col(k) * half[k]` for boxes and wedges; `Placed::normal` and
//!   `Placed::vertex` read them. A change to `local_normal`, `local_vertex` or the corner numbering changes both.
//! - `contacts::Outline` memoizes `Patch::vertex`, `Patch::plane` and `Plane::flat` for one clip.
//! - `cylinder::box_face_separates` and `cylinder::cylinders_apart` return misses before `narrow`, each proven against
//!   the miss conditions of `aligned_box`, `plane`, `generators`, `cap_against_cylinder`, `inside_caps` and
//!   `support::query`. A change to any of those, or to `eps`, must keep the proof in their comments true.
//! - `support::expand_polytope` keeps `order_key(h)` beside each face for the nearest-face scan
//!   (`min_by(total_cmp)`, first minimum).
use std::sync::Arc;
use glam::{Mat3, Vec3};

mod sphere;
mod boxes;
mod contacts;
mod cores;
mod cylinder;
mod cooked;
mod framed;
mod poly;
mod proximity;
pub(crate) use proximity::{closest_features, point_cast, point_cast_axis, proximity, query_primitive, Proximity};
mod sat;
mod support;
mod witness;
#[cfg(test)]
mod reference;
#[cfg(test)]
mod differential;
#[cfg(test)]
mod tests;

pub use cores::{collide_rounded, collide_rounded_with};
pub use framed::c7_on;
pub use framed::round_to_faces;
pub use poly::Hull;
pub use witness::WitnessPatch;
pub(super) use boxes::BoxEdge;

#[derive(Clone, Debug)]
pub enum Shape {
    Ball { r: f32 },
    Box { half: Vec3 },
    Cylinder { r: f32, half_len: f32 },
    Wedge { half: Vec3 },
    CornerWedge { half: Vec3 },
    Hull { hull: Arc<Hull>, scale: Vec3 },
    /// A shared mesh core with a spherical contact surface, created by `cooked_hull`.
    CookedHull { hull: Arc<Hull>, scale: Vec3 },
}

#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub pos: Vec3,
    pub rot: Mat3,
}

impl Pose {
    pub const IDENTITY: Self = Self { pos: Vec3::ZERO, rot: Mat3::IDENTITY };

    pub fn compose(self, local: Self) -> Self {
        Self { pos: self.pos + self.rot * local.pos, rot: self.rot * local.rot }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct ContactPoint {
    pub pos: Vec3,
    pub depth: f32,
    pub id: u32,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Manifold {
    pub normal: Vec3,
    pub points: [ContactPoint; 4],
    pub len: u8,
}

/// `collide` with the Next Generation solver's touch test, decided in float32 in the frame of the face's body: a ball meets
/// a box face when its centre there is within its radius of the face (`sphere::ball_box_with`); for other pairs an
/// overlap a float32 coordinate at the face cannot hold rounds away (`framed::round_to_faces`); a box pair's edge axis has
/// to beat both face depths (`boxes::boxes_with`).
pub fn collide_nextgen(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    collide_nextgen_with(a, pa, b, pb, margin, false, out)
}

/// `collide_nextgen` for a pair that may hold contacts from the last step (`in_contact`): a held box pair is read by
/// boxes.rs `boxes_held`, any other by `boxes_nextgen`.
pub fn collide_nextgen_with(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, in_contact: bool, out: &mut Manifold) -> bool {
    out.len = 0;
    match (a, b) {
        _ if !margin.is_finite() || margin < 0.0 || !contacts::valid(a, pa) || !contacts::valid(b, pb) => false,
        (Shape::Ball { r }, Shape::Box { half }) => sphere::ball_box_with(pa.pos, *r, pb, *half, margin, true, out),
        (Shape::Box { half }, Shape::Ball { r }) => {
            let hit = sphere::ball_box_with(pb.pos, *r, pa, *half, margin, true, out);
            if hit { out.normal = -out.normal; }
            hit
        }
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => {
            let round = |out: &mut Manifold| framed::round_to_faces(a, pa, b, pb, out);
            if in_contact { boxes::boxes_held(*ha, pa, *hb, pb, margin, out, round) }
            else { boxes::boxes_nextgen(*ha, pa, *hb, pb, margin, out, round) }
        }
        _ => {
            let hit = collide(a, pa, b, pb, margin, out);
            if hit { framed::round_to_faces(a, pa, b, pb, out); }
            hit
        }
    }
}

/// Surface midpoints with positive depth for overlap. The normal points from A towards B.
pub fn collide(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    out.len = 0;
    match (a, b) {
        _ if !margin.is_finite() || margin < 0.0 || !contacts::valid(a, pa) || !contacts::valid(b, pb) => false,
        (Shape::CookedHull { .. }, _) | (_, Shape::CookedHull { .. }) => cooked::collide(a, pa, b, pb, margin, out),
        (Shape::Ball { r: ra }, Shape::Ball { r: rb }) => sphere::balls(pa.pos, *ra, pb.pos, *rb, margin, out),
        (Shape::Ball { r }, Shape::Box { half }) => sphere::ball_box(pa.pos, *r, pb, *half, margin, out),
        (Shape::Box { half }, Shape::Ball { r }) => {
            let hit = sphere::ball_box(pb.pos, *r, pa, *half, margin, out);
            if hit { out.normal = -out.normal; }
            hit
        }
        (Shape::Ball { r }, _) => cylinder::ball(*r, pa, b, pb, margin, out),
        (_, Shape::Ball { r }) => contacts::flipped(cylinder::ball(*r, pb, a, pa, margin, out), out),
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => boxes::boxes(*ha, pa, *hb, pb, margin, out),
        (Shape::Cylinder { .. }, _) => cylinder::collide(a, pa, b, pb, margin, out),
        (_, Shape::Cylinder { .. }) => contacts::flipped(cylinder::collide(b, pb, a, pa, margin, out), out),
        _ => sat::collide(a, pa, b, pb, margin, out),
    }
}

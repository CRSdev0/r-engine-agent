//! Test-only reference: the narrowphase exactly as it was before its fast paths (r-engine e7d6bdc0 / 79c22e35),
//! with its own `Shape`, `Pose`, `Manifold` and `Hull` types. `differential.rs` calls it and the live module on the
//! same inputs and requires every output bit to match. Never edit the arithmetic here: a contact rule change goes into
//! the live module and is copied here verbatim in the same commit (see "Changing contact rules" in `../mod.rs`).
use std::sync::Arc;
use glam::{Mat3, Vec3};

mod sphere;
mod boxes;
mod contacts;
mod cylinder;
mod cooked;
mod poly;
mod sat;
mod support;

pub use poly::Hull;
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

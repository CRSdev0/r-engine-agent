//! Contact surfaces for saved convex mesh pieces.
use super::contacts::{self, Patch};
use super::poly::{Frame, Placed};
use super::{cylinder, sat, Hull, Manifold, Pose, Shape};
use glam::{DVec3, Vec3};
use std::sync::Arc;

impl Shape {
    pub(crate) const CONTACT_RIM: f32 = 0.05;

    /// Apply a per-instance physical scale to the shared, unscaled piece. The caller
    /// supplies the translation which keeps the entire mesh's bounds centered.
    pub fn cooked_hull(hull: Arc<Hull>, core_scale: Vec3) -> Option<Self> {
        if !core_scale.is_finite() || core_scale.cmplt(Vec3::ZERO).any() { return None; }
        let active = core_scale.cmpgt(Vec3::ZERO);
        let hull = if active.all() { hull } else { hull.projection(active.bitmask()) };
        let scale = Vec3::select(active, core_scale, Vec3::ONE);
        Some(Self::CookedHull { hull, scale })
    }

    fn contact_skin(&self) -> f64 {
        match self {
            Self::CookedHull { .. } | Self::Cylinder { .. } => f64::from(Self::CONTACT_RIM),
            _ => 0.0,
        }
    }
}

fn sphere_radius(core: Placed<'_>, skin: f64) -> Option<f64> {
    match core.shape {
        Shape::Ball { r } => Some(f64::from(*r) + skin),
        Shape::Cylinder { .. } if core.cylinder_dimensions() == (0.0, 0.0) => Some(skin),
        _ => None,
    }
}

fn surface(core: Placed<'_>, n: DVec3, skin: f64, eps: f64) -> Patch<'_> {
    if matches!(core.shape, Shape::Cylinder { .. }) { return cylinder::rounded_patch(core, n); }
    let f = core.best_face(n);
    let outward = core.normal(f);
    if outward.dot(n) >= 0.99995 {
        let mut face = core;
        face.center += outward * skin;
        return Patch::Face(face, f);
    }
    match contacts::poly_patch(core, n, eps) {
        Patch::Line { ends, ids, id } => Patch::Line { ends: ends.map(|p| p + n * skin), ids, id },
        Patch::Point(p, id) => Patch::Point(p + n * skin, id),
        face => face,
    }
}

pub(super) fn collide(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    let (ra, rb) = (a.contact_skin(), b.contact_skin());
    let (fa, fb) = (Frame::new(a, pa), Frame::new(b, pb));
    let a = Placed::new(a, &fa, pa, pa.pos).physical_core();
    let b = Placed::new(b, &fb, pb, pa.pos).physical_core();
    let margin = f64::from(margin);
    if let Some(radius) = sphere_radius(a, ra) {
        return cylinder::ball_contact(a.center, radius, b, rb, pa.pos, margin, out);
    }
    if let Some(radius) = sphere_radius(b, rb) {
        return contacts::flipped(cylinder::ball_contact(b.center, radius, a, ra, pa.pos, margin, out), out);
    }

    let reach = margin + ra + rb;
    let hit = if matches!(a.shape, Shape::Cylinder { .. }) {
        cylinder::narrow(a, b, &Pose::IDENTITY, reach, out)
    } else if matches!(b.shape, Shape::Cylinder { .. }) {
        contacts::flipped(cylinder::narrow(b, a, &Pose::IDENTITY, reach, out), out)
    } else {
        sat::narrow(a, b, reach, Vec3::ZERO, out)
    };
    if !hit { return false; }
    let n = out.normal.as_dvec3().normalize();
    let core = *out;
    let seed = *core.points[..usize::from(core.len)].iter().max_by(|a, b| a.depth.total_cmp(&b.depth)).unwrap();
    // The common support-plane witnesses move in opposite directions by the two radii.
    // Reclip any secondary points on the actual outer faces and generators.
    let shift = n * ((ra - rb) * 0.5);
    let pos = seed.pos.as_dvec3() + shift;
    if !contacts::single(pa.pos, n, pos, f64::from(seed.depth) + ra + rb, seed.id, out) { return false; }
    let eps = (a.radius() + b.radius() + ra + rb) * 2e-11;
    let (ap, bp) = (surface(a, n, ra, eps), surface(b, -n, rb, eps));
    if !matches!(ap, Patch::Point(..)) && !matches!(bp, Patch::Point(..)) {
        contacts::expand(ap, bp, n, pa.pos, margin, eps, out);
    } else if resting_corners() {
        keep_sunken_corners(&core, seed.id, shift, ra + rb, pa.pos, out);
    }
    true
}

/// Kill switch for [`keep_sunken_corners`]: R_ENGINE_COOKED_RESTING_CORNERS=0.
fn resting_corners() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_COOKED_RESTING_CORNERS, &ON, |value| value != Some("0"))
}

/// A face a little off the normal meets the other surface at one rounded corner, the seed. Studio keeps the corners that
/// touched on earlier solves (its contact count grows by one a solve, up to four); r-engine keeps no contact between frames, so
/// every other point the cores' narrowphase found that is already inside the other rounded surface stays a contact too: once
/// the cores meet, the corners of its face clip. With the seed alone, a cooked cube resting a degree off flat stood on one
/// corner a frame, rocked and sank 0.2 stud where Studio 0.749's rests flat (mesh-shapes/cube-fidelity-lanes,
/// client-roles/mesh-drop-local). While only the rims overlap, as at a first touch, the narrowphase finds the seed alone.
fn keep_sunken_corners(core: &Manifold, seed: u32, shift: DVec3, skins: f64, origin: Vec3, out: &mut Manifold) {
    for p in &core.points[..usize::from(core.len)] {
        let depth = f64::from(p.depth) + skins;
        if p.id == seed || depth <= 0.0 || usize::from(out.len) == out.points.len() { continue; }
        let pos = (origin.as_dvec3() + p.pos.as_dvec3() + shift).as_vec3();
        if !pos.is_finite() { continue; }
        out.points[usize::from(out.len)] = super::ContactPoint { pos, depth: depth as f32, id: p.id };
        out.len += 1;
    }
    out.points[..usize::from(out.len)].sort_unstable_by_key(|p| p.id);
}

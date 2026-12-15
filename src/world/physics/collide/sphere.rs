use glam::Vec3;
use super::{ContactPoint, Manifold, Pose};

fn point(out: &mut Manifold, normal: Vec3, pos: Vec3, depth: f32, id: u32) -> bool {
    out.normal = normal;
    out.points[0] = ContactPoint { pos, depth, id };
    out.len = 1;
    true
}

pub(super) fn balls(a: Vec3, ra: f32, b: Vec3, rb: f32, margin: f32, out: &mut Manifold) -> bool {
    let delta = b - a;
    let distance = delta.length();
    let depth = ra + rb - distance;
    if depth < -margin { return false; }
    let normal = if distance > 0.0 { delta / distance } else { Vec3::X };
    point(out, normal, a + normal * (ra - depth * 0.5), depth, 0)
}

pub(super) fn ball_box(centre: Vec3, r: f32, box_pose: &Pose, half: Vec3, margin: f32, out: &mut Manifold) -> bool {
    ball_box_with(centre, r, box_pose, half, margin, false, out)
}

/// `framed`: the Next Generation solver's face contact, worked out on the ball centre in the box's frame (Studio 0.749):
/// - It touches when the float32 local gap is within the radius (measure-contact/contact-gap, a ball approaching a face at
///   0.5 stud/s from 0 to 512 float steps above it). With an exact local coordinate only zero gap touches; a 4-stud floor
///   (centre y = 3 + gap locally) touches at 2^-23, where 3 + 2^-23 rounds to 3, and not at 2^-22; a 48-stud floor touches
///   up to 2^-20, where 25 + gap still rounds to 25, and not at 2^-19.
/// - Its normal is the local centre-to-face vector times the float32 reciprocal of its length, so gap · (1/gap) can come
///   out as 0.99999994. A ball at exactly 1 stud/s then approaches at 0.99999994 and does not bounce (measure-contact/
///   rebound-depth: all 21 lanes at 1 stud/s, 16 meeting the floor on a 60 Hz step and 5 born in it, bounce exactly when
///   this product is 1).
/// - Its depth is the radius less that float32 local gap. drop/ball-scale-corner SmallLow (residue 1, frame 5) lands
///   with its velocity exact but 1 ulp low in y (0.112674482 against 0.11267449) when the depth is measured from the
///   world face: the position correction is 2e-6 relative too small. The local gap moves it by 2.06e-6, inside the
///   1.5e-6 to 7.1e-6 window that gives Studio's y, and frames 5 to 7 match exactly.
///
/// The legacy contact measures the depth and contact point from the world face.
pub(super) fn ball_box_with(centre: Vec3, r: f32, box_pose: &Pose, half: Vec3, margin: f32, framed: bool, out: &mut Manifold) -> bool {
    let local = box_pose.rot.transpose() * (centre - box_pose.pos);
    let gaps = local.abs() - half;
    if gaps.cmpgt(Vec3::ZERO).bitmask().count_ones() <= 1 {
        let axis = if gaps.x >= gaps.y && gaps.x >= gaps.z { 0 } else if gaps.y >= gaps.z { 1 } else { 2 };
        let positive = local[axis] >= 0.0;
        let outward = box_pose.rot.col(axis) * if positive { 1.0 } else { -1.0 };
        // Legacy: measuring from the world face preserves the sphere's low bits on a thick slab.
        // Studio 0.747 overlap keeps them while correcting a 0.25-stud initial penetration.
        let plane = box_pose.pos + outward * half[axis];
        let depth = if framed { r - gaps[axis] } else { r - (centre - plane).dot(outward) };
        if depth < -margin { return false; }
        let feature = [1, 3, 9][axis] * if positive { 2 } else { 1 };
        let normal = if framed && gaps[axis] > 0.0 {
            let towards = local - local.clamp(-half, half);
            -(box_pose.rot * (towards * (1.0 / towards.length())))
        } else { -outward };
        return point(out, normal, centre - outward * (r - depth * 0.5), depth, feature);
    }
    let delta = local.clamp(-half, half) - local;
    let distance = delta.length();
    let depth = r - distance;
    if depth < -margin { return false; }
    let normal = box_pose.rot * (delta / distance);
    let feature = |axis: usize| if local[axis] < -half[axis] { 1 } else if local[axis] > half[axis] { 2 } else { 0 };
    point(out, normal, centre + normal * (r - depth * 0.5), depth, feature(0) + 3 * feature(1) + 9 * feature(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::physics::collide::{Shape, collide};
    use glam::Mat3;

    #[test]
    fn rigid_physics_sphere_measures_depth_from_the_near_face_of_a_thick_slab() {
        let slab = Pose { pos: Vec3::new(0.0, -24.0, 0.0), rot: Mat3::IDENTITY };
        let centre = Vec3::new(0.0, 1.947481, 0.0);
        let mut m = Manifold::default();
        assert!(ball_box(centre, 2.0, &slab, Vec3::new(8.0, 24.0, 8.0), 0.0, &mut m));
        assert_eq!(m.normal, Vec3::NEG_Y);
        assert_eq!(m.points[0].depth.to_bits(), (2.0 - centre.y).to_bits());
    }

    #[test]
    fn nextgen_ball_touches_a_face_on_its_centre_in_the_box_frame() {
        // measure-contact/contact-gap: which gaps above a face Studio 0.749 touches, per floor.
        let unit = Mat3::IDENTITY;
        let cases: [(f32, f32, f32, u32); 3] = [(0.5, 0.5, 2.0, 0), (-2.0, 2.0, 1.0, 1), (-24.0, 24.0, 1.0, 4)];
        for (y, half_y, rest, last) in cases {
            let floor = Pose { pos: Vec3::new(0.0, y, 0.0), rot: unit };
            let step = if rest == 2.0 { 2f32.powi(-22) } else { 2f32.powi(-23) };
            for k in 0..10u32 {
                let gap = if k == 0 { 0.0 } else { step * 2f32.powi(k as i32 - 1) };
                let centre = Vec3::new(0.0, rest + gap, 0.0);
                let mut m = Manifold::default();
                let framed = ball_box_with(centre, 1.0, &floor, Vec3::new(3.0, half_y, 3.0), 0.0, true, &mut m);
                assert_eq!(framed, k <= last, "floor y {y}, gap {gap}");
                assert_eq!(ball_box(centre, 1.0, &floor, Vec3::new(3.0, half_y, 3.0), 0.0, &mut m), k == 0, "legacy, floor y {y}, gap {gap}");
            }
        }
    }

    #[test]
    fn nextgen_ball_face_normal_is_scaled_by_the_float32_reciprocal_of_the_gap() {
        // measure-contact/rebound-depth: 1 stud/s balls on a 2-stud floor at y = -1; these bounce in Studio 0.749
        // exactly when the normal is exactly 1.
        let floor = Pose { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY };
        let half = Vec3::new(200.0, 1.0, 60.0);
        for (y, bounces) in [(1.0, true), (0.999, false), (0.997, true), (0.9875, false), (0.97, true),
            (0.998_958_47, true), (0.997_916_8, false), (0.991_666_9, false), (0.983_333_6, true)] {
            let mut m = Manifold::default();
            assert!(ball_box_with(Vec3::new(44.0, y, -16.0), 1.0, &floor, half, 0.0, true, &mut m));
            assert_eq!((m.normal.x, m.normal.z), (0.0, 0.0));
            assert_eq!(m.normal.y, if bounces { -1.0 } else { -0.99999994 }, "y {y}");
            assert!(ball_box(Vec3::new(44.0, y, -16.0), 1.0, &floor, half, 0.0, &mut m));
            assert_eq!(m.normal.y, -1.0, "legacy, y {y}");
        }
    }

    #[test]
    fn nextgen_ball_face_depth_is_the_radius_less_the_float32_local_gap() {
        // drop/ball-scale-corner SmallLow: a 0.2-stud ball over a 2-stud floor at y = -1. The local y, centre + 1,
        // drops the centre's low bits, and Studio's depth keeps that rounding.
        let floor = Pose { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY };
        let half = Vec3::new(225.0, 1.0, 225.0);
        let y = 0.08732514f32;
        let mut m = Manifold::default();
        assert!(ball_box_with(Vec3::new(224.93, y, 224.93), 0.1, &floor, half, 0.0, true, &mut m));
        let framed = m.points[0].depth;
        assert_eq!(framed.to_bits(), (0.1 - ((y + 1.0) - 1.0)).to_bits());
        assert!(ball_box(Vec3::new(224.93, y, 224.93), 0.1, &floor, half, 0.0, &mut m));
        assert_eq!(m.points[0].depth.to_bits(), (0.1 - y).to_bits(), "legacy");
        assert_ne!(framed, m.points[0].depth);
    }

    #[test]
    fn reversed_sphere_box_preserves_witnesses_and_features() {
        let shape = Shape::Box { half: Vec3::ONE };
        let ball = Shape::Ball { r: 0.5 };
        let b = Pose { pos: Vec3::ZERO, rot: Mat3::from_rotation_z(0.7) };
        let mut m = Manifold::default();
        for (x, expected) in [(0.8, 0.7), (1.3, 0.2), (1.55, -0.05)] {
            let a = Pose { pos: b.rot * (Vec3::X * x), rot: Mat3::IDENTITY };
            assert!(collide(&ball, &a, &shape, &b, 0.06, &mut m));
            let (n, p) = (m.normal, m.points[0]);
            assert!((p.depth - expected).abs() < 1e-6);
            assert!((p.pos - n * p.depth * 0.5).distance(b.rot.x_axis) < 1e-6);
            assert!(collide(&shape, &b, &ball, &a, 0.06, &mut m));
            assert_eq!(m.normal, -n);
            assert_eq!((m.points[0].pos, m.points[0].id), (p.pos, p.id));
        }
        let away = Pose { pos: Vec3::splat(8.0), rot: Mat3::IDENTITY };
        assert!(!collide(&ball, &away, &shape, &b, 0.06, &mut m));
        assert_eq!(m.len, 0);
    }
}

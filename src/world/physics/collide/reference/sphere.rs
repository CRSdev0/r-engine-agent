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
    let local = box_pose.rot.transpose() * (centre - box_pose.pos);
    let gaps = local.abs() - half;
    if gaps.cmpgt(Vec3::ZERO).bitmask().count_ones() <= 1 {
        let axis = if gaps.x >= gaps.y && gaps.x >= gaps.z { 0 } else if gaps.y >= gaps.z { 1 } else { 2 };
        let positive = local[axis] >= 0.0;
        let outward = box_pose.rot.col(axis) * if positive { 1.0 } else { -1.0 };
        // Measuring from the world face preserves the sphere's low bits on a thick slab.
        // Studio 0.747 overlap keeps them while correcting a 0.25-stud initial penetration.
        let plane = box_pose.pos + outward * half[axis];
        let depth = r - (centre - plane).dot(outward);
        if depth < -margin { return false; }
        let feature = [1, 3, 9][axis] * if positive { 2 } else { 1 };
        return point(out, -outward, centre - outward * (r - depth * 0.5), depth, feature);
    }
    let delta = local.clamp(-half, half) - local;
    let distance = delta.length();
    let depth = r - distance;
    if depth < -margin { return false; }
    let normal = box_pose.rot * (delta / distance);
    let feature = |axis: usize| if local[axis] < -half[axis] { 1 } else if local[axis] > half[axis] { 2 } else { 0 };
    point(out, normal, centre + normal * (r - depth * 0.5), depth, feature(0) + 3 * feature(1) + 9 * feature(2))
}


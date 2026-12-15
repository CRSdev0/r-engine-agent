//! The Next Generation solver's touch test for a face of a flat-faced solid (FRICTION-O, Studio 0.749).
use super::poly::{Frame, Placed};
use glam::Vec3;
use super::{Manifold, Pose, Shape};

/// A face counts as the contact's face when its normal is this close to the contact normal.
const ALIGNED: f64 = 1.0 - 1e-6;

/// Whether FLOAT-O's box–box rule is on: the framed reading here and nextgen/mod.rs `box_admission`. `R_ENGINE_NEXTGEN_C7=0`
/// restores the 1e-4 box-box first-contact tolerance and the world reading, for scoring the change.
pub fn c7_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NEXTGEN_C7, &ON, |value| value != Some("0"))
}

/// Whether a wedge's or corner wedge's own face keeps an overlap under half a float32 step from a box
/// (`round_to_faces`). `R_ENGINE_NG_WEDGE_UNROUNDED=0` rounds it away again, as every faced solid did before.
pub fn wedge_unrounded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_WEDGE_UNROUNDED, &ON, |value| value != Some("0"))
}

/// Clears the overlaps that a float32 coordinate in a face's own frame cannot hold. Studio measures a point against a
/// face in the frame of the face's body, in float32. A point lying on a face sits at that face's local offset `h` along
/// its normal, so an overlap of less than half a float32 step below `h` rounds away and the pair waits for its contact:
/// - shapes/turned-support-probe's BlockOnBlock (traced): the anchored block is turned by
///   `CFrame.Angles(math.rad(180), 0, 0)`, and float32 sin(pi) = -8.74e-8 tilts its top face. The resting body's
///   bottom corners at z = ±1 lie ±8.74e-8 into it. At its offset of 3 studs that is under half a step (1.19e-7), and
///   Studio's block stays level on frame 1 (q ~1e-11), like a body set exactly on a face. Measured in f64, the
///   deeper corners overlapped at once and tilted the body about x.
/// - friction/ramp-threshold-*: boxes 2.4e-7 to 9.5e-7 into their ramps, whole float32 steps, make their contact at once.
///
/// A wedge's or corner wedge's face keeps such an overlap from a box (`wedge_unrounded`): in shapes/block-on-wedge's
/// two traced takes (Studio 0.749) the block's two corners 8.74e-8 into the same turned face make 2 contacts on frame
/// 1's first solve, and with the wedge's face left unrounded all 60 solves pair with Studio's and their row sets agree.
/// shapes/turned-support-probe (traced) puts the same block on a turned Wedge, CornerWedge and Block: on frame 1 the
/// blocks on the Wedge and the CornerWedge are bit-identical and keep the tilt (r-engine's first solve has Studio's peak
/// angular speed, 0.413428575), and the block on the Block stays level. On the board, block and truss on a turned
/// wedge or corner wedge then track Studio to 2.9e-6 studs (0.027 rounded), while a wedge or corner wedge resting on
/// one tracks it only when rounded (7e-6 and 1.2e-5 studs; 1.7e-3 and 0.030 unrounded). So the key is the pair: a box
/// against a wedge-class face. Wedge-class pairs, a box's own face and a hull's face still round; no hull is traced.
/// Traced cylinder-on-wedge, wedge-on-cylinder and cornerwedge-on-cylinder read the same either way.
///
/// CONTACT-O's framed ball-box test is the same rule for a ball centre (measure-contact/contact-gap), so ball contacts
/// are left to it. The depths that stay are still measured in the world. Which body's frame Studio uses when both
/// bodies show a face is not measured. A point stays only when every such face keeps it, which fits the cases above.
pub fn round_to_faces(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, out: &mut Manifold) {
    if matches!(a, Shape::Ball { .. }) || matches!(b, Shape::Ball { .. }) { return; }
    if let (Shape::Box { half: ha }, Shape::Box { half: hb }) = (a, b) && c7_on() {
        // Box on box (FLOAT-O C7): the other box's corners placed in the world in float32, then read in each face box's
        // frame in float32. The overlap clears when either face reads none: TRIAGE-O floor3's co-falling cubes are
        // exactly on the face in the upper box's frame and 2^-21 into it in the lower's, and Studio admits them a tick
        // later (`c7_tests`). Which pairs then wait is nextgen/mod.rs `box_admission`.
        let outward = out.normal;
        let (da, db) = (framed_box_depth(*ha, pa, *hb, pb, outward), framed_box_depth(*hb, pb, *ha, pa, -outward));
        let apart = |d: Option<f32>| d.is_some_and(|d| d <= 0.0);
        if apart(da) || apart(db) {
            // (only a positive depth clears: a touching point keeps the narrowphase's own zero, -0.0 included)
            for p in &mut out.points[..usize::from(out.len)] { if p.depth > 0.0 { p.depth = 0.0; } }
        }
    }
    let n = out.normal.as_dvec3();
    let mut offsets = [None; 2];
    for (offset, (shape, pose, outward, other)) in offsets.iter_mut().zip([(a, pa, n, b), (b, pb, -n, a)]) {
        if !matches!(shape, Shape::Box { .. } | Shape::Wedge { .. } | Shape::CornerWedge { .. } | Shape::Hull { .. }) {
            continue;
        }
        if matches!(shape, Shape::Wedge { .. } | Shape::CornerWedge { .. }) && matches!(other, Shape::Box { .. }) && wedge_unrounded() {
            continue;
        }
        let frame = Frame::new(shape, pose);
        let placed = Placed::new(shape, &frame, pose, pose.pos);
        let face = placed.best_face(outward);
        let normal = placed.normal(face);
        if normal.dot(outward) < ALIGNED { continue; }
        let h = placed.indices(face).iter().map(|&i| placed.vertex(i).dot(normal)).fold(f64::NEG_INFINITY, f64::max);
        *offset = Some(h as f32);
    }
    for p in &mut out.points[..usize::from(out.len)] {
        if p.depth > 0.0 && offsets.iter().flatten().any(|&h| h - p.depth == h) {
            p.depth = 0.0;
        }
    }
}

/// The deepest float32 overlap of box Y's corners past box X's face whose outward normal is `outward`: each corner is
/// read in X's frame from Y's float32 relative centre and turn (`rotXᵀ·(posY − posX) + rotXᵀ·rotY·corner`), against X's
/// half extent. Studio 0.749 float-probes/side-seed2: pairs whose relative centre overlaps are admitted and pairs whose
/// world corners overlap while the relative centre reads 0 are not. `None` when no face of X lies along `outward`.
fn framed_box_depth(half_x: Vec3, px: &Pose, half_y: Vec3, py: &Pose, outward: Vec3) -> Option<f32> {
    let local = px.rot.transpose() * outward;
    let k = if local.x.abs() >= local.y.abs() && local.x.abs() >= local.z.abs() { 0 } else if local.y.abs() >= local.z.abs() { 1 } else { 2 };
    if f64::from(local[k].abs()) < ALIGNED * f64::from(local.length()) { return None; }
    let sign = local[k].signum();
    let h = half_x[k];
    let mut deepest = f32::NEG_INFINITY;
    let (offset, turn) = (px.rot.transpose() * (py.pos - px.pos), px.rot.transpose() * py.rot);
    for corner in 0..8u32 {
        let v = Vec3::new(if corner & 1 != 0 { half_y.x } else { -half_y.x }, if corner & 2 != 0 { half_y.y } else { -half_y.y },
            if corner & 4 != 0 { half_y.z } else { -half_y.z });
        let s = sign * (offset + turn * v)[k];
        deepest = deepest.max(h - s);
    }
    Some(deepest)
}

#[cfg(test)]
mod tests {
    use super::super::collide;
    use super::*;
    use glam::{Mat3, Vec3};

    fn deepest(m: &Manifold) -> f32 {
        m.points[..usize::from(m.len)].iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max)
    }

    /// A support turned by `CFrame.Angles(math.rad(±180), 0, 0)` in float32 under a 2-stud resting body, in either
    /// order of the pair: the world depth before and after `round_to_faces`.
    fn on_turned_support(support: &Shape, rest: &Shape, angle: f32, flip: bool) -> (f32, f32) {
        let support_pose = Pose { pos: Vec3::new(-14.0, 0.0, 0.0), rot: Mat3::from_rotation_x(angle) };
        assert!(support_pose.rot.y_axis.z.abs() > 8e-8, "float32 sin(pi) tilts the face");
        let rest_pose = Pose { pos: Vec3::new(-14.0, 4.0, 0.0), rot: Mat3::IDENTITY };
        let mut m = Manifold::default();
        let (a, pa, b, pb) = if flip { (rest, &rest_pose, support, &support_pose) } else { (support, &support_pose, rest, &rest_pose) };
        assert!(collide(a, pa, b, pb, 0.01, &mut m), "{rest:?} on {support:?}");
        let before = deepest(&m);
        round_to_faces(a, pa, b, pb, &mut m);
        (before, deepest(&m))
    }

    const RESTING: [Shape; 3] = [Shape::Wedge { half: Vec3::ONE }, Shape::Box { half: Vec3::ONE }, Shape::CornerWedge { half: Vec3::ONE }];

    #[test]
    fn nextgen_overlap_under_half_a_float_step_of_a_turned_face_rounds_away() {
        // shapes/turned-support-probe BlockOnBlock frame 1 (traced): the corners 8.74e-8 into a turned block's face
        // round away, and the resting block stays level. A wedge or corner wedge on a turned wedge or corner wedge
        // (shapes/{wedge,cornerwedge}-on-{wedge,cornerwedge}) rounds the same way.
        let pi = std::f32::consts::PI;
        let (block, wedge, corner) = (Shape::Box { half: Vec3::splat(3.0) }, Shape::Wedge { half: Vec3::splat(3.0) }, Shape::CornerWedge { half: Vec3::splat(3.0) });
        let [rest_wedge, rest_block, rest_corner] = &RESTING;
        let cases = [(&block, rest_wedge), (&block, rest_block), (&block, rest_corner), (&wedge, rest_wedge), (&wedge, rest_corner),
            (&corner, rest_wedge), (&corner, rest_corner)];
        for (support, rest) in cases {
            for (angle, flip) in [(pi, false), (pi, true), (-pi, false), (-pi, true)] {
                let (before, after) = on_turned_support(support, rest, angle, flip);
                assert!(before > 0.0 && before < 1.2e-7, "{rest:?} on {support:?} {angle} {flip}: world overlap {before}");
                assert!(after <= 0.0, "{rest:?} on {support:?} {angle} {flip}");
            }
        }
    }

    #[test]
    fn nextgen_overlap_under_half_a_float_step_of_a_turned_wedge_stays() {
        // shapes/block-on-wedge and shapes/turned-support-probe (Studio 0.749, traced): the block's corners 8.74e-8
        // into a turned wedge or corner wedge make their contact on frame 1, bit-identically. The same overlap stays
        // in either order and either turn.
        let pi = std::f32::consts::PI;
        let rest = &Shape::Box { half: Vec3::ONE };
        for support in [Shape::Wedge { half: Vec3::splat(3.0) }, Shape::CornerWedge { half: Vec3::splat(3.0) }] {
            for (angle, flip) in [(pi, false), (pi, true), (-pi, false), (-pi, true)] {
                let (before, after) = on_turned_support(&support, rest, angle, flip);
                assert!(before > 0.0 && before < 1.2e-7, "on {support:?} {angle} {flip}: world overlap {before}");
                assert_eq!(after, before, "on {support:?} {angle} {flip}");
            }
        }
    }

    #[test]
    fn nextgen_overlap_a_float_coordinate_holds_stays() {
        // A whole float32 step below a face's offset is an overlap: 1 - 1.19e-7 is a float32 value at an offset of 1 stud.
        let cube = Shape::Box { half: Vec3::ONE };
        let below = Pose { pos: Vec3::new(4.0, 0.0, -2.0), rot: Mat3::IDENTITY };
        let above = Pose { pos: Vec3::new(4.0, 2.0 - f32::EPSILON, -2.0), rot: Mat3::IDENTITY };
        let mut m = Manifold::default();
        assert!(collide(&cube, &below, &cube, &above, 0.01, &mut m));
        let before = deepest(&m);
        assert!(before > 0.0);
        round_to_faces(&cube, &below, &cube, &above, &mut m);
        assert_eq!(deepest(&m), before);
        // 2.4e-7 deep at a 3-stud offset is a whole float step (± the tilt's 8.74e-8): it stays too.
        let wedge = Shape::Wedge { half: Vec3::splat(3.0) };
        let floor = Pose { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(std::f32::consts::PI) };
        let sunk = Pose { pos: Vec3::new(0.0, 4.0 - 2.0 * f32::EPSILON, 0.0), rot: Mat3::IDENTITY };
        assert!(collide(&wedge, &floor, &cube, &sunk, 0.01, &mut m));
        assert!(deepest(&m) > 1.0e-7);
        round_to_faces(&wedge, &floor, &cube, &sunk, &mut m);
        assert!(deepest(&m) > 1.0e-7);
    }
}

#[cfg(test)]
mod c7_tests {
    use super::*;
    use glam::Mat3;

    /// TRIAGE-O floor3: 2-stud cubes created at y = 8 and 10 fall one 240 Hz tick together, 2^-21 into each other in
    /// float64. Read from the float32 relative centre (exact here: f32(upper − lower) = 2 − 2^-21), both frames see the same
    /// 2^-21; the world-corner reading saw 0 in the upper box's frame. They touch at depth 0 on their first test, so the
    /// overlap waits for a seed (Studio admits them a tick later).
    #[test]
    fn co_falling_cubes_read_their_gap_in_either_frame() {
        let m = 8.0 * 0.7f32;
        let dt = 1.0f32 / 240.0;
        let v = ((-196.2f32 * m) * dt) * (1.0 / m);
        let (lower, upper) = (8.0 + v * dt, 10.0 + v * dt);
        let half = Vec3::ONE;
        let pose = |y: f32| Pose { pos: Vec3::new(0.0, y, 0.0), rot: Mat3::IDENTITY };
        assert_eq!(f64::from(lower) + 1.0 - (f64::from(upper) - 1.0), 2f64.powi(-21), "float64 overlap");
        assert_eq!(framed_box_depth(half, &pose(lower), half, &pose(upper), Vec3::Y), Some(2f32.powi(-21)));
        assert_eq!(framed_box_depth(half, &pose(upper), half, &pose(lower), Vec3::NEG_Y), Some(2f32.powi(-21)));
        assert_eq!(framed_box_depth(half, &pose(upper), half, &pose(lower), Vec3::X), Some(2.0), "side faces");
    }
}

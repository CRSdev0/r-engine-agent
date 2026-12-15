//! The Next Generation solver's cylinder pairs, rounded as Studio collides them (FRICTION-O, Studio 0.749).
//!
//! Studio runs a pair with a cylinder on cores inset 0.05 stud and grown back by a 0.05 margin each (t6: the first
//! contact point is the midpoint of the cores' witnesses, and a lying 2-stud cylinder's points sit at its core's ends,
//! x = ±0.95). So the cylinder's rims and the partner's edges and corners are rounded by 0.05, while flat faces and the
//! cylinder's side stay where they are, and the contact normal is the rounded shapes' least overlap:
//! - fo-cyl/rim-admit: a cylinder of radius 2.5 born with its rim d into a floor at tilt b gets its contact only when
//!   d > 0.05·(sin b + cos b − 1). The thresholds are (6, 10]e-3, (16, 22]e-3 and (18, 24]e-3 at 10°, 30° and 45°,
//!   against 7.9, 18.3 and 20.7e-3, on all four residues. A 3.75° roll about the axis changes nothing (the rim is
//!   round, not faceted), and a block on its edge (box–box, exact) gets its contact at 3e-3.
//! - fo-cyl/ball-rim: a ball r 0.5 born d into a 45° rim is admitted at d 0.024 and 0.032 and misses at 0.018,
//!   against 0.05(√2 − 1) = 0.0207, on all four residues; on the side or a cap it is admitted at 0.005.
//! - t19 (seed-1504's f10 pair, a 3x5x0.5 wedge into an R 2.5 cylinder's cap rim): moved out along the sharp shapes'
//!   least overlap (a rim direction), Studio's patch normal is the cylinder's axis while the overlap is deep and
//!   switches to a rim direction between 0.02 and 0.04 stud out, within 0.35° of the rounded shapes' least overlap
//!   with the wedge's core at its bounding box inset (±(half − 0.05)), where the sharp rim direction is 1.6° off.
//! - Seed-1454: the rim 3.4e-3 into a 15° floor is 4.8e-3 clear once rounded, and Studio lands a frame later.
//! - t20: the wedge's bounding-box core keeps its slope plane through the centre, so the rounded slope stands 0.05
//!   outside the sharp one there and tilts by the core's change of aspect. Lying R 1 cylinders placed 0 to 0.08 off a
//!   12x4x16 wedge's slope rest, fall a frame late, catch or get pushed out as the rounded overlap −0.030 to +0.062
//!   predicts in 9 of 9 lanes (5 studs up the slope the slope stands 0.028 out, 5 down 0.072).
//! - t20: a 30° rim on plates 0.1, 0.2 and 2 thick is admitted alike (d 0.024 and not 0.012), so a thin partner keeps
//!   the cylinder's rounding.
use super::{Manifold, Pose, Shape, collide, collide_nextgen_with, round_to_faces};

/// Studio's collision margin: cores are inset this far and grown back by it.
pub(super) const INSET: f32 = 0.05;

/// A shape's core, inset along its bounding axes, and the inset: the margin, or 0.9 of the thinnest half extent of a
/// shape thinner than that, which keeps its surface where it is (t20: a 0.1-thick plate admits a rim as a thick one).
/// The inset is rounded so that the largest extent minus it is exact in f32 and the core grown back by it is the
/// shape again: a ball set exactly on a cylinder's side has no overlap and gets its contact a tick late, as on any
/// other part (shapes/ball-on-cylinder and cylinder-on-ball, every residue). A ball is its own core: it is exact as a
/// core plus a margin, and its normal stays through its centre (fo-cyl/ball-rim: no spin, as in Studio).
pub(super) fn core(shape: &Shape) -> Option<(Shape, f32)> {
    let inset = |thinnest: f32, largest: f32| largest - (largest - INSET.min(0.9 * thinnest));
    match *shape {
        Shape::Ball { r } => Some((Shape::Ball { r }, 0.0)),
        Shape::Cylinder { r, half_len } => {
            let m = inset(r.min(half_len), r.max(half_len));
            Some((Shape::Cylinder { r: r - m, half_len: half_len - m }, m))
        }
        Shape::Box { half } => {
            let m = inset(half.min_element(), half.max_element());
            Some((Shape::Box { half: half - m }, m))
        }
        Shape::Wedge { half } => {
            let m = inset(half.min_element(), half.max_element());
            Some((Shape::Wedge { half: half - m }, m))
        }
        Shape::CornerWedge { half } => {
            let m = inset(half.min_element(), half.max_element());
            Some((Shape::CornerWedge { half: half - m }, m))
        }
        Shape::Hull { .. } => None,
        Shape::CookedHull { .. } => None,
    }
}

/// The NextGen contact of a pair: a pair with a cylinder collides as its cores, within `margin` plus both insets, and
/// each point gets both insets of depth back. The points stay the midpoints of the cores' witnesses, which are the
/// rounded surfaces' midpoints too. Box, wedge, ball and hull pairs, and a cylinder against a hull, keep their exact
/// contact.
pub fn collide_rounded(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
    collide_rounded_with(a, pa, b, pb, margin, false, out)
}

/// `collide_rounded` for a pair that may hold contacts from the last step (`in_contact`): a held box pair is read by
/// boxes.rs `boxes_held`, any other by `boxes_nextgen`.
pub fn collide_rounded_with(a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, in_contact: bool, out: &mut Manifold) -> bool {
    // (R_ENGINE_NEXTGEN_CYL_CORES=0 collides the sharp shapes instead, for scoring the change)
    // Any other pair, and every pair with the switch off, is collide_nextgen's.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = crate::env_track::cached(crate::env_track::Key::R_ENGINE_NEXTGEN_CYL_CORES, &ON, |v| v != Some("0"));
    let rounded = on && (matches!(a, Shape::Cylinder { .. }) || matches!(b, Shape::Cylinder { .. }));
    let cores = if rounded { core(a).zip(core(b)) } else { None };
    let Some(((ca, ia), (cb, ib))) = cores else { return collide_nextgen_with(a, pa, b, pb, margin, in_contact, out) };
    if !collide(&ca, pa, &cb, pb, margin + ia + ib, out) {
        return false;
    }
    // The normal points from A to B, so A's rounded witness is its core's plus n·ia and B's its core's minus n·ib: the
    // midpoint moves by n·(ia − ib)/2 when one shape is thinner than the margin (CONTACT-O's review).
    let shift = out.normal * ((ia - ib) * 0.5);
    for p in &mut out.points[..usize::from(out.len)] {
        p.depth += ia + ib;
        p.pos += shift;
    }
    // A partner's face decides its overlap in float32 in its own frame, as for every NextGen pair (CONTACT-O).
    round_to_faces(a, pa, b, pb, out);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Mat3, Quat, Vec3};

    fn deepest(m: &Manifold) -> f32 {
        m.points[..usize::from(m.len)].iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max)
    }

    /// A cylinder of radius 2.5 and half-length 0.25 tilted `tilt` degrees about z, its lowest rim point `sunk` below
    /// the top of a wide floor: the deepest point of the sharp and of the rounded pair.
    fn rim(tilt: f32, sunk: f32) -> (f32, f32) {
        let floor = Shape::Box { half: Vec3::new(20.0, 1.0, 20.0) };
        let floor_pose = Pose { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY };
        let cylinder = Shape::Cylinder { r: 2.5, half_len: 0.25 };
        let b = tilt.to_radians();
        let pose = Pose { pos: Vec3::new(0.0, 0.25 * b.sin() + 2.5 * b.cos() - sunk, 0.0), rot: Mat3::from_rotation_z(b) };
        let mut m = Manifold::default();
        assert!(collide(&cylinder, &pose, &floor, &floor_pose, 0.01, &mut m));
        let sharp = deepest(&m);
        assert!(collide_rounded(&cylinder, &pose, &floor, &floor_pose, 0.01, &mut m));
        // The floor's face is not rounded, so the point is the midpoint between it (y 0) and the rounded rim.
        for p in &m.points[..usize::from(m.len)] {
            assert!((p.pos.y + p.depth * 0.5).abs() < 1e-5, "tilt {tilt}: point y {} depth {}", p.pos.y, p.depth);
        }
        (sharp, deepest(&m))
    }

    #[test]
    fn nextgen_cylinder_rim_is_rounded_by_the_margin() {
        // fo-cyl/rim-admit: the rim needs 0.05·(sin b + cos b − 1) of overlap before it touches.
        for (tilt, sunk) in [(10.0, 0.010), (30.0, 0.022), (45.0, 0.024), (30.0, 0.016)] {
            let (sharp, rounded) = rim(tilt, sunk);
            let b = f32::to_radians(tilt);
            let expect = sunk - 0.05 * (b.sin() + b.cos() - 1.0);
            assert!((sharp - sunk).abs() < 2e-4, "tilt {tilt}: sharp {sharp}");
            assert!((rounded - expect).abs() < 2e-4, "tilt {tilt} sunk {sunk}: {rounded} against {expect}");
        }
        assert!(rim(30.0, 0.016).1 < 0.0, "rounded clear of the floor");
    }

    #[test]
    fn nextgen_cylinder_rim_is_rounded_against_a_ball() {
        // fo-cyl/ball-rim: a ball r 0.5 straight above a 45° rim, d into it, needs d > 0.05(√2 − 1) = 0.0207.
        let cylinder = Shape::Cylinder { r: 2.0, half_len: 1.0 };
        let (s, c) = std::f32::consts::FRAC_PI_4.sin_cos();
        let pose = Pose { pos: Vec3::new(0.0, 5.0, 0.0), rot: Mat3::from_rotation_z(std::f32::consts::FRAC_PI_4) };
        let top = pose.pos + Vec3::new(c, s, 0.0) + 2.0 * Vec3::new(-s, c, 0.0);
        let ball = Shape::Ball { r: 0.5 };
        for (sunk, admitted) in [(0.018, false), (0.024, true), (0.032, true)] {
            let at = Pose { pos: top + Vec3::new(0.0, 0.5 - sunk, 0.0), rot: Mat3::IDENTITY };
            let mut m = Manifold::default();
            assert!(collide(&ball, &at, &cylinder, &pose, 0.01, &mut m));
            assert!((deepest(&m) - sunk).abs() < 2e-4, "sharp {} against {sunk}", deepest(&m));
            assert!(collide_rounded(&ball, &at, &cylinder, &pose, 0.01, &mut m));
            let expect = sunk - 0.05 * (std::f32::consts::SQRT_2 - 1.0);
            assert!((deepest(&m) - expect).abs() < 2e-4, "rounded {} against {expect}", deepest(&m));
            assert_eq!(deepest(&m) > 0.0, admitted, "sunk {sunk}");
        }
    }

    #[test]
    fn nextgen_faces_and_the_side_keep_their_depth() {
        // A lying cylinder on its side, a standing one on its cap and a block on a block: no rounding band is met.
        let floor = Shape::Box { half: Vec3::new(20.0, 1.0, 20.0) };
        let floor_pose = Pose { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY };
        let cylinder = Shape::Cylinder { r: 1.0, half_len: 1.5 };
        for pose in [
            Pose { pos: Vec3::new(0.0, 0.99, 0.0), rot: Mat3::IDENTITY },
            Pose { pos: Vec3::new(0.0, 1.49, 0.0), rot: Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2) },
        ] {
            let mut m = Manifold::default();
            assert!(collide(&cylinder, &pose, &floor, &floor_pose, 0.01, &mut m));
            let sharp = deepest(&m);
            assert!(collide_rounded(&cylinder, &pose, &floor, &floor_pose, 0.01, &mut m));
            for p in &m.points[..usize::from(m.len)] {
                assert!((p.depth - sharp).abs() < 1e-5, "{pose:?}: {sharp} -> {}", p.depth);
            }
        }
        let cube = Shape::Box { half: Vec3::ONE };
        let tilted = Pose { pos: Vec3::new(0.0, 30f32.to_radians().sin() + 30f32.to_radians().cos() - 0.003, 0.0), rot: Mat3::from_rotation_z(30f32.to_radians()) };
        let mut m = Manifold::default();
        assert!(collide(&cube, &tilted, &floor, &floor_pose, 0.01, &mut m));
        let before = deepest(&m);
        assert!(collide_rounded(&cube, &tilted, &floor, &floor_pose, 0.01, &mut m));
        assert_eq!(deepest(&m), before, "box pairs stay exact");
    }

    #[test]
    fn nextgen_deep_wedge_in_a_cylinder_cap_takes_the_rounded_normal() {
        // t19: seed-1504's f10 pair at Studio's f9 end pose, the cylinder moved out by s along the sharp shapes'
        // least overlap. Studio's first patch normal: the cylinder's axis at s 0 and 0.02, a rim direction from 0.04.
        let wedge = Shape::Wedge { half: Vec3::new(1.5, 2.5, 0.25) };
        let wedge_pose = Pose { pos: Vec3::new(1.636_793_4, 3.011_890_4, 1.189_948_8), rot: Mat3::from_quat(Quat::from_xyzw(0.030_289_86, 0.262_353_48, 0.119_283_66, 0.957_091_75)) };
        let cylinder = Shape::Cylinder { r: 2.5, half_len: 0.75 };
        let rot = Mat3::from_quat(Quat::from_xyzw(0.239_117_62, 0.099_045_76, -0.369_643_8, 0.892_399_1));
        let away = Vec3::new(-0.8627, -0.0348, -0.5045).normalize();
        let axis = rot * Vec3::X;
        let rim_normal = Vec3::new(0.8844, 0.0648, 0.4623).normalize();
        // The rounded shapes' least overlap (fit/deepcyl.mjs): deep along the axis, then along the rim.
        for (s, studio, depth) in [(0.0, axis, 0.1513), (0.02, axis, 0.1430), (0.06, rim_normal, 0.1139), (0.12, rim_normal, 0.0540)] {
            let pose = Pose { pos: Vec3::new(-2.0, 4.567_937_4, 1.0) + away * s, rot };
            let mut m = Manifold::default();
            assert!(collide_rounded(&cylinder, &pose, &wedge, &wedge_pose, 0.01, &mut m));
            let angle = m.normal.dot(studio).abs().min(1.0).acos().to_degrees();
            assert!(angle < 1.0, "s {s}: normal {:?} is {angle}° from Studio's {studio:?}", m.normal);
            assert!((deepest(&m) - depth).abs() < 5e-4, "s {s}: depth {} against {depth}", deepest(&m));
            // The point is the midpoint of the rounded surfaces: the cylinder's side of it, half the depth along the
            // normal (which points from the cylinder into the wedge), lies 0.05 outside the cylinder's core.
            let p = m.points[..usize::from(m.len)].iter().max_by(|x, y| x.depth.total_cmp(&y.depth)).unwrap();
            let local = rot.transpose() * (p.pos + m.normal * (p.depth * 0.5) - pose.pos);
            let outside = glam::Vec2::new((local.x.abs() - 0.70).max(0.0), (glam::Vec2::new(local.y, local.z).length() - 2.45).max(0.0)).length();
            assert!((outside - 0.05).abs() < 1e-3, "s {s}: the cylinder's witness is {outside} outside its core");
        }
    }

    #[test]
    fn nextgen_cylinder_meets_a_wedge_slope_rounded_about_its_core() {
        // t20: lying R 1 cylinders a gap g off a 12x4x16 wedge's slope, u studs along it from the centre. The core
        // (half − 0.05) keeps the slope through the centre and tilts it by the change of aspect, so the rounded slope
        // stands 0.05 out at the centre, 0.028 out 5 studs up and 0.072 out 5 studs down (Studio: rest, a late
        // contact, and a push out past 0.05 of overlap).
        let wedge = Shape::Wedge { half: Vec3::new(6.0, 2.0, 8.0) };
        let wedge_pose = Pose { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let cylinder = Shape::Cylinder { r: 1.0, half_len: 1.0 };
        let n = Vec3::new(0.0, 8.0, -2.0).normalize();
        let up = Vec3::new(0.0, 2.0, 8.0).normalize();
        for (u, g, depth) in [(0.0, 0.03, 0.0200), (5.0, 0.03, -0.0022), (-5.0, 0.01, 0.0622)] {
            let pose = Pose { pos: up * u + n * (1.0 + g), rot: Mat3::IDENTITY };
            let mut m = Manifold::default();
            assert!(collide_rounded(&cylinder, &pose, &wedge, &wedge_pose, 0.01, &mut m));
            assert!((deepest(&m) - depth).abs() < 5e-4, "u {u} g {g}: depth {} against {depth}", deepest(&m));
        }
    }

    #[test]
    fn nextgen_thin_partner_keeps_the_rim_rounded() {
        // t20: a 30° rim on a 0.1-thick plate is admitted at d 0.024 and not at 0.012, as on a thick floor.
        let cylinder = Shape::Cylinder { r: 2.5, half_len: 0.25 };
        let b = 30f32.to_radians();
        for (half_thickness, plate_y) in [(0.05, -0.05), (1.0, -1.0)] {
            let plate = Shape::Box { half: Vec3::new(10.0, half_thickness, 10.0) };
            let plate_pose = Pose { pos: Vec3::new(0.0, plate_y, 0.0), rot: Mat3::IDENTITY };
            for (sunk, admitted) in [(0.012, false), (0.024, true)] {
                let pose = Pose { pos: Vec3::new(0.0, 0.25 * b.sin() + 2.5 * b.cos() - sunk, 0.0), rot: Mat3::from_rotation_z(b) };
                let mut m = Manifold::default();
                let hit = collide_rounded(&cylinder, &pose, &plate, &plate_pose, 0.01, &mut m) && deepest(&m) > 0.0;
                assert_eq!(hit, admitted, "plate {half_thickness} sunk {sunk}: depth {}", deepest(&m));
            }
        }
        // The points stay the rounded surfaces' midpoints when the partner is thinner than the margin (insets 0.05 and
        // 0.009 on a 0.02 plate): the plate's side of the deepest point is on its top face, the cylinder's side 0.05
        // outside its core.
        let plate = Shape::Box { half: Vec3::new(10.0, 0.01, 10.0) };
        let plate_pose = Pose { pos: Vec3::new(0.0, -0.01, 0.0), rot: Mat3::IDENTITY };
        let pose = Pose { pos: Vec3::new(0.0, 0.25 * b.sin() + 2.5 * b.cos() - 0.024, 0.0), rot: Mat3::from_rotation_z(b) };
        let mut m = Manifold::default();
        assert!(collide_rounded(&cylinder, &pose, &plate, &plate_pose, 0.01, &mut m));
        let p = m.points[..usize::from(m.len)].iter().max_by(|x, y| x.depth.total_cmp(&y.depth)).unwrap();
        assert!((p.depth - (0.024 - 0.05 * (b.sin() + b.cos() - 1.0))).abs() < 2e-4, "depth {}", p.depth);
        let plate_side = p.pos - m.normal * (p.depth * 0.5);
        assert!(plate_side.y.abs() < 1e-4, "plate witness y {}", plate_side.y);
        let local = pose.rot.transpose() * (p.pos + m.normal * (p.depth * 0.5) - pose.pos);
        let outside = glam::Vec2::new((local.x.abs() - 0.20).max(0.0), (glam::Vec2::new(local.y, local.z).length() - 2.45).max(0.0)).length();
        assert!((outside - 0.05).abs() < 1e-3, "the cylinder's witness is {outside} outside its core");
    }
}

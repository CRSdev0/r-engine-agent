//! Deterministic reference checks for every ordered shape pair. Geometry below comes from the primitive vertices and planes.
use super::*;

struct Random(u64);
impl Random {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / 16_777_216.0
    }

    fn half(&mut self) -> Vec3 {
        Vec3::new(self.unit(), self.unit(), self.unit()) * 4.0 + Vec3::splat(0.13)
    }

    fn rotation(&mut self) -> Mat3 {
        Mat3::from_rotation_x(std::f32::consts::TAU * self.unit())
            * Mat3::from_rotation_y(std::f32::consts::TAU * self.unit())
            * Mat3::from_rotation_z(std::f32::consts::TAU * self.unit())
    }
}

fn primitive(kind: usize, h: Vec3, hull: &Arc<Hull>) -> Shape {
    match kind {
        0 => Shape::Ball { r: h.y },
        1 => Shape::Box { half: h },
        2 => Shape::Cylinder { r: h.y, half_len: h.x },
        3 => Shape::Wedge { half: h },
        4 => Shape::CornerWedge { half: h },
        _ => Shape::Hull { hull: hull.clone(), scale: h },
    }
}

// Interior plane distances suffice here: a point is on a convex boundary when its largest outward distance is zero.
fn surface(kind: usize, h: Vec3, p: Vec3) -> f32 {
    let n = |v: Vec3| v.normalize().dot(p);
    match kind {
        0 => p.length() - h.y,
        2 => (p.x.abs() - h.x).max(p.y.hypot(p.z) - h.y),
        3 => (p.x.abs() - h.x).max(-p.y - h.y).max(p.z - h.z).max(n(Vec3::new(0.0, h.z, -h.y))),
        4 => (p.x - h.x).max(-p.y - h.y).max(-p.z - h.z).max(n(Vec3::new(-h.y, h.x, 0.0))).max(n(Vec3::new(0.0, h.z, h.y))),
        _ => (p.abs() - h).max_element(),
    }
}

fn support_height(kind: usize, h: Vec3, n: Vec3) -> f32 {
    match kind {
        0 => h.y * n.length(),
        2 => h.x * n.x.abs() + h.y * n.y.hypot(n.z),
        3 | 4 => {
            let bottom = h.x * n.x.abs() - h.y * n.y + h.z * n.z.abs();
            let top = if kind == 3 { h.x * n.x.abs() + h.y * n.y + h.z * n.z } else { h.x * n.x + h.y * n.y - h.z * n.z };
            bottom.max(top)
        }
        _ => h.dot(n.abs()),
    }
}

#[test]
fn signed_distance_witnesses_and_reversal_across_all_ordered_pairs() {
    let vertices: Vec<_> = (0..8)
        .map(|i| Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 }))
        .collect();
    let hull = Arc::new(Hull::from_points(&vertices).unwrap());
    let mut random = Random(0x87d9_0431_c11d_f88f);
    let directions: Vec<_> = (0..=12)
        .flat_map(|lat| {
            (0..24).map(move |lon| {
                let (s, c) = (lat as f32 * std::f32::consts::PI / 12.0).sin_cos();
                let (y, x) = (lon as f32 * std::f32::consts::TAU / 24.0).sin_cos();
                Vec3::new(s * x, c, s * y)
            })
        })
        .collect();
    for i in 0..6 {
        for j in 0..6 {
            for case in 0..64 {
                let (ha, hb) = (random.half(), random.half());
                let (a, b) = (primitive(i, ha, &hull), primitive(j, hb, &hull));
                let pa = Pose { pos: random.half() - Vec3::splat(2.0), rot: random.rotation() };
                let normal = -pa.rot.y_axis;
                let size = ha.length() + hb.length();
                let tol = 8e-6 * size;
                let depth = 0.01 * ha.min_element().min(hb.min_element()) * if case % 3 == 0 { -1.0 } else { 1.0 };
                let margin = if case % 3 == 0 && case % 2 == 0 { -depth * 1.5 } else { 0.0 };
                let pb = if case % 2 == 0 {
                    // The opposed bottom features admit tangent balls larger than this prescribed overlap.
                    let rot = pa.rot * Mat3::from_rotation_y(random.unit() * 6.0) * Mat3::from_cols(Vec3::X, Vec3::NEG_Y, Vec3::NEG_Z);
                    Pose { pos: pa.pos + normal * (ha.y + hb.y - depth), rot }
                } else {
                    Pose { pos: pa.pos + (random.half() - Vec3::splat(2.0)) * (0.2 + random.unit() * 3.5), rot: random.rotation() }
                };
                let height = |n: Vec3| {
                    (pa.pos - pb.pos).dot(n)
                        + support_height(i, ha, pa.rot.transpose() * n)
                        + support_height(j, hb, pb.rot.transpose() * -n)
                };
                let mut f = Manifold::default();
                let mut r = Manifold::default();
                let hit = collide(&a, &pa, &b, &pb, margin, &mut f);
                assert_eq!(hit, collide(&b, &pb, &a, &pa, margin, &mut r), "reversal {i} {j} {case}");
                if case % 2 == 0 {
                    assert!(hit);
                } else {
                    let upper = directions.iter().map(|&n| height(n)).fold(f32::INFINITY, f32::min);
                    // Any direction is within pi/12 along the grid. The support function is Lipschitz on the unit sphere.
                    let lower = upper - (size + pa.pos.distance(pb.pos)) * std::f32::consts::PI / 12.0;
                    if upper < -margin - tol {
                        assert!(!hit, "sampled separating plane {i} {j} {case}");
                    }
                    if lower > -margin + tol {
                        assert!(hit, "sampled enclosed ball {i} {j} {case}");
                    }
                }
                if !hit {
                    assert_eq!((f.len, r.len), (0, 0));
                    continue;
                }
                let deepest = |m: &Manifold| m.points[..usize::from(m.len)].iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max);
                assert!((deepest(&f) - deepest(&r)).abs() < tol, "reversed depth {i} {j} {case}");
                assert!(f.normal.dot(-r.normal) > 0.999, "reversed normal {i} {j} {case}");
                for (m, n) in [(&f, f.normal), (&r, -r.normal)] {
                    assert!((1..=4).contains(&m.len) && (n.length() - 1.0).abs() < 2e-5);
                    assert!((height(n) - deepest(m)).abs() < tol, "support {i} {j} {case}");
                    if case % 2 == 0 {
                        assert!((deepest(m) - depth).abs() < tol && n.dot(normal) > 0.999);
                    }
                    for (k, pt) in m.points[..usize::from(m.len)].iter().enumerate() {
                        assert!(m.points[..k].iter().all(|other| other.id != pt.id));
                        let aw = pa.rot.transpose() * (pt.pos + n * (pt.depth * 0.5) - pa.pos);
                        let bw = pb.rot.transpose() * (pt.pos - n * (pt.depth * 0.5) - pb.pos);
                        assert!(surface(i, ha, aw).abs() < tol && surface(j, hb, bw).abs() < tol, "witness {i} {j} {case}");
                    }
                }
            }
        }
    }
}

#[test]
fn quantized_full_dimensional_clouds_retain_every_support_plane() {
    let mut random = Random(0x9412_f9b0_c212_342d);
    for case in 0..800 {
        let extent = 1.0 + (case % 9) as f32;
        let mut points = vec![Vec3::ZERO, Vec3::X * 0.25, Vec3::Y * 0.25, Vec3::Z * 0.25];
        for i in 0..8 + case % 32 {
            let value = |x: f32| ((x - 0.5) * extent * 2.0).round() * 0.25;
            let mut p = Vec3::new(value(random.unit()), value(random.unit()), value(random.unit()));
            if i % 4 == 0 {
                p.z = p.x + p.y;
            }
            if i % 7 == 0 {
                p.y = p.x;
                p.z = -p.x;
            }
            if i % 11 == 0 {
                p = points[points.len() / 2];
            }
            points.push(p);
        }
        let hull = Hull::from_points(&points).unwrap_or_else(|| panic!("quantized case {case}"));
        for (f, n) in hull.faces().iter().zip(hull.normals()) {
            let p = hull.vertices()[f[0] as usize].as_dvec3();
            assert!(points.iter().all(|q| n.dot(q.as_dvec3() - p) <= 1e-8), "quantized case {case}");
        }
    }
}

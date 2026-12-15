use super::*;
use glam::{Mat3, Vec3};

fn pose(pos: Vec3) -> Pose {
    Pose { pos, rot: Mat3::IDENTITY }
}
fn block(x: f32, y: f32, z: f32) -> Shape {
    Shape::Box { half: Vec3::new(x, y, z) }
}
fn cylinder(r: f32, half_len: f32) -> Shape {
    Shape::Cylinder { r, half_len }
}
fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 2e-5, "{a} vs {b}");
}

#[test]
fn resting_boxes_keep_four_feature_ids_while_sliding() {
    let a = block(5.0, 1.0, 5.0);
    let b = block(1.0, 1.0, 1.0);
    let mut m = Manifold::default();
    let mut ids = [0; 4];
    for (i, x) in [0.0, 0.0001, 0.001, 0.01].into_iter().enumerate() {
        assert!(collide(&a, &pose(Vec3::ZERO), &b, &pose(Vec3::new(x, 1.98, 0.2)), 0.0, &mut m));
        assert_eq!(m.normal, Vec3::Y);
        assert_eq!(m.len, 4);
        for p in &m.points {
            near(p.depth, 0.02);
            near(p.pos.y, 0.99);
            near((p.pos.x - x).abs(), 1.0);
            near((p.pos.z - 0.2).abs(), 1.0);
        }
        let mut current = m.points.map(|p| p.id);
        current.sort();
        assert!(current.windows(2).all(|p| p[0] != p[1]));
        if i == 0 {
            ids = current;
        } else {
            assert_eq!(current, ids);
        }
    }
}

#[test]
fn embedded_boxes_follow_the_observed_exit_faces() {
    let mut m = Manifold::default();
    let slab = block(4.0, 12.0, 12.0);
    let b = block(1.0, 1.0, 1.0);
    for (dx, n) in [(0.0, Vec3::NEG_X), (0.1, Vec3::X), (-0.1, Vec3::NEG_X), (1.0, Vec3::X), (-1.0, Vec3::NEG_X)] {
        assert!(collide(&slab, &Pose::IDENTITY, &b, &pose(Vec3::X * dx), 0.0, &mut m));
        assert_eq!(m.normal, n);
        assert_eq!(m.len, 4);
        for p in &m.points {
            near(p.depth, 5.0 - dx.abs());
        }
    }
    let slab = block(8.0, 24.0, 8.0);
    let b = block(2.0, 2.0, 2.0);
    assert!(collide(&slab, &pose(Vec3::new(108.0, -24.0, 20.0)), &b, &pose(Vec3::new(108.0, -18.0, 20.0)), 0.0, &mut m));
    assert_eq!(m.normal, Vec3::NEG_Z);
    for p in &m.points {
        near(p.depth, 10.0);
    }
}

#[test]
fn off_centre_boxes_give_an_exact_face_tie_to_the_higher_axis() {
    // nextgen-triage/animation-constraint-pull, solve 2: the x and y depths are bit-equal, z is deeper; Studio separates
    // the cubes along y. One cube is turned half way about z so the pair takes `oriented` (the common-frame path breaks
    // this tie the same way by itself); every face either box can pick then lies along x or y in the world.
    let cube = block(0.5, 0.5, 0.5);
    let at = Vec3::new(-0.167_645_29, 0.167_645_29, -0.072_929_3);
    let half_turn = Mat3::from_cols(Vec3::NEG_X, Vec3::NEG_Y, Vec3::Z);
    let mut m = Manifold::default();
    assert!(collide(&cube, &Pose::IDENTITY, &cube, &Pose { pos: at, rot: half_turn }, 0.0, &mut m));
    assert_eq!(m.normal, Vec3::Y);
    assert!(collide(&cube, &Pose { pos: at, rot: half_turn }, &cube, &Pose::IDENTITY, 0.0, &mut m));
    assert_eq!(m.normal, Vec3::NEG_Y);
}

#[test]
fn tilted_face_and_crossed_edges() {
    let thin = block(2.0, 0.2, 0.2);
    let pa = pose(Vec3::ZERO);
    let b = Pose { pos: Vec3::Y * 0.39, rot: Mat3::from_rotation_y(0.7) };
    let mut m = Manifold::default();
    assert!(collide(&thin, &pa, &thin, &b, 0.0, &mut m));
    assert_eq!(m.len, 4);
    near(m.normal.y, 1.0);
    for p in &m.points {
        near(p.depth, 0.01);
    }
    let a = Pose { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(0.4) };
    let ob = Mat3::from_rotation_y(0.7) * Mat3::from_rotation_x(-0.3);
    let n = a.rot.x_axis.cross(ob.x_axis).normalize();
    let off = |r: Mat3| r.y_axis * 0.2 * n.dot(r.y_axis).signum() + r.z_axis * 0.2 * n.dot(r.z_axis).signum();
    let b = Pose { pos: off(a.rot) + off(ob) - n * 0.01, rot: ob };
    assert!(collide(&thin, &a, &thin, &b, 0.0, &mut m));
    assert_eq!(m.len, 1);
    near(m.normal.dot(n), 1.0);
    near(m.points[0].depth, 0.01);
}

#[test]
fn rotated_box_clips_the_whole_incident_face() {
    let a = block(1.0, 1.0, 1.0);
    let b = Pose { pos: Vec3::new(0.1, 0.8, 0.2), rot: Mat3::from_rotation_y(0.37) * Mat3::from_rotation_z(0.18) };
    let mut m = Manifold::default();
    assert!(collide(&a, &Pose::IDENTITY, &a, &b, 0.02, &mut m));
    assert_eq!(m.len, 4);
    near(m.normal.y, 1.0);
    near(m.points.iter().map(|p| p.depth).fold(0.0, f32::max), 1.3628733);
}

#[test]
fn rotated_vertex_on_face_is_one_contact_at_first_touch() {
    let floor = block(4.0, 1.0, 4.0);
    let s = block(1.0, 1.0, 1.0);
    let rot = Mat3::from_rotation_z(0.4) * Mat3::from_rotation_x(0.3);
    let radius = (rot.transpose() * Vec3::Y).abs().element_sum();
    let b = Pose { pos: Vec3::Y * (1.0 + radius - 0.001), rot };
    let mut m = Manifold::default();
    assert!(collide(&floor, &pose(Vec3::ZERO), &s, &b, 0.0, &mut m));
    assert_eq!(m.len, 1);
    near(m.normal.y, 1.0);
    near(m.points[0].depth, 0.001);
}

#[test]
fn slopes_are_the_measured_wedge_and_corner_wedge_planes() {
    let h = Vec3::new(2.0, 3.0, 4.0);
    let ball = Shape::Ball { r: 0.5 };
    let cases = [
        (Shape::Wedge { half: h }, Vec3::ZERO, Vec3::new(0.0, 0.8, -0.6)),
        (Shape::CornerWedge { half: h }, Vec3::new(0.0, 0.0, -2.0), Vec3::new(-3.0, 2.0, 0.0).normalize()),
        (Shape::CornerWedge { half: h }, Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.8, 0.6)),
    ];
    for (s, q, n) in cases {
        let pa = pose(q + n * 0.49);
        let mut m = Manifold::default();
        assert!(collide(&ball, &pa, &s, &pose(Vec3::ZERO), 0.0, &mut m));
        near(m.normal.dot(-n), 1.0);
        near(m.points[0].depth, 0.01);
        assert!(m.points[0].pos.distance(q - n * 0.005) < 2e-5);
    }
}

#[test]
fn large_box_faces_preserve_incident_vertices_and_clip_at_the_boundary() {
    let floor = block(120.0, 0.25, 120.0);
    let box_shape = block(1.0, 1.0, 1.0);
    let mut placed = Pose { pos: Vec3::new(0.0, 1.2, 0.0), rot: Mat3::from_rotation_y(0.37) };
    let mut m = Manifold::default();
    assert!(collide(&floor, &Pose::IDENTITY, &box_shape, &placed, 0.0, &mut m));
    assert_eq!(m.len, 4);
    let mut ids = [16 | 1 | 4, 16 | 1 | 32, 16 | 8 | 4, 16 | 8 | 32].map(|v| super::contacts::feature_id(2, v));
    ids.sort_unstable();
    assert_eq!(m.points.map(|p| p.id), ids);
    for p in &m.points {
        near(p.pos.y, 0.225);
        near(p.depth, 0.05);
    }
    placed.pos.x = 119.8;
    assert!(collide(&floor, &Pose::IDENTITY, &box_shape, &placed, 0.0, &mut m));
    let points = &m.points[..usize::from(m.len)];
    assert!(points.len() >= 2 && points.iter().all(|p| p.pos.x <= 120.0));
    assert!(points.iter().any(|p| p.pos.x == 120.0));
}

#[test]
fn rotated_embedded_boxes_use_the_measured_face_in_both_orders() {
    let common = Mat3::from_rotation_x(0.29) * Mat3::from_rotation_y(0.47) * Mat3::from_rotation_z(-0.18);
    let relative = Mat3::from_rotation_y(0.37);
    let center = Vec3::new(280.0, 15.0, 350.0);
    for (outer, axis) in [(block(4.0, 12.0, 12.0), Vec3::NEG_X), (block(4.0, 12.0, 4.0), Vec3::NEG_Z), (block(4.0, 4.0, 4.0), Vec3::NEG_Y)] {
        for frame in [Mat3::IDENTITY, common] {
            for radius in [1.0, 0.025] {
                let inner = block(radius, radius, radius);
                let a = Pose { pos: center, rot: frame };
                let b = Pose { pos: center, rot: frame * relative };
                for (left, p, right, q) in [(&outer, &a, &inner, &b), (&inner, &b, &outer, &a)] {
                    let mut m = Manifold::default();
                    assert!(collide(left, p, right, q, 0.0, &mut m));
                    assert!(m.normal.dot(frame * axis) > 0.99999, "{left:?}, radius={radius}: {:?} vs {:?}", m.normal, frame * axis);
                }
            }
        }
    }
}

#[test]
fn packed_faces_borrow_the_authored_boundary_in_order() {
    let vertices = vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z];
    let faces = vec![vec![0, 2, 1], vec![0, 1, 3], vec![0, 3, 2], vec![1, 2, 3]];
    let hull = Hull::new(vertices, faces.clone()).unwrap();
    let packed = hull.faces();
    assert_eq!(packed.iter().len(), faces.len());
    for (i, face) in packed.iter().enumerate() {
        assert_eq!(face, faces[i]);
        assert_eq!(face, &packed[i]);
        if i > 0 {
            assert_eq!(packed[i - 1].as_ptr_range().end, face.as_ptr());
        }
    }
}

#[test]
fn decoded_cloud_shares_face_loops_at_two_scales() {
    let mut pts = vec![Vec3::ZERO, Vec3::Y, Vec3::Y];
    for x in [-1.0, 1.0] {
        for y in [-1.0, 1.0] {
            for z in [-1.0, 1.0] {
                pts.push(Vec3::new(x, y, z));
            }
        }
    }
    let h = Arc::new(Hull::from_points(&pts).unwrap());
    assert_eq!((h.vertices().len(), h.faces().len(), h.edges().len()), (8, 6, 12));
    let ball = Shape::Ball { r: 0.25 };
    let mut m = Manifold::default();
    for scale in [Vec3::new(0.1, 3.0, 0.5), Vec3::new(4.0, 0.6, 2.0)] {
        let s = Shape::Hull { hull: h.clone(), scale };
        assert!(collide(&s, &pose(Vec3::ZERO), &ball, &pose(Vec3::Y * (scale.y + 0.24)), 0.0, &mut m));
        near(m.normal.y, 1.0);
        near(m.points[0].depth, 0.01);
    }
    let wedge = Hull::from_points(&[Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z]).unwrap();
    let slope = Shape::Hull { hull: Arc::new(wedge), scale: Vec3::new(1.0, 2.0, 4.0) };
    let n = Vec3::new(1.0, 0.5, 0.25).normalize();
    let q = Vec3::new(1.0, 2.0, 4.0) / 3.0;
    assert!(collide(&slope, &pose(Vec3::ZERO), &ball, &pose(q + 0.24 * n), 0.0, &mut m));
    near(m.normal.dot(n), 1.0);
    near(m.points[0].depth, 0.01);
}

#[test]
fn triangulation_diagonals_do_not_split_a_resting_patch() {
    let v: Vec<_> =
        (0..8).map(|i| Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 })).collect();
    let mut triangles = Vec::new();
    for [a, b, c, d] in [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]] {
        triangles.push(vec![a, b, c]);
        triangles.push(vec![a, c, d]);
    }
    let h = Arc::new(Hull::new(v, triangles).unwrap());
    assert_eq!((h.faces().len(), h.edges().len()), (6, 12));
    let floor = Shape::Hull { hull: h, scale: Vec3::new(4.0, 1.0, 4.0) };
    let mut m = Manifold::default();
    assert!(collide(&floor, &Pose::IDENTITY, &block(1.0, 1.0, 1.0), &pose(Vec3::Y * 1.98), 0.0, &mut m));
    assert_eq!(m.len, 4);
    for p in &m.points {
        near(p.pos.x.abs(), 1.0);
        near(p.pos.z.abs(), 1.0);
        near(p.depth, 0.02);
    }
}

#[test]
fn flat_hull_has_two_sides_and_a_finite_boundary() {
    let pts = [Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 0.0, -1.0), Vec3::new(1.0, 0.0, 1.0), Vec3::new(-1.0, 0.0, 1.0), Vec3::ZERO];
    let h = Arc::new(Hull::from_points(&pts).unwrap());
    assert_eq!((h.faces().len(), h.edges().len()), (2, 4));
    let sheet = Shape::Hull { hull: h, scale: Vec3::ONE };
    let b = Shape::Ball { r: 0.2 };
    let mut m = Manifold::default();
    for sign in [-1.0, 1.0] {
        assert!(collide(&sheet, &pose(Vec3::ZERO), &b, &pose(Vec3::Y * sign * 0.19), 0.0, &mut m));
        near(m.normal.y, sign);
        near(m.points[0].depth, 0.01);
    }
    assert!(!collide(&sheet, &pose(Vec3::ZERO), &b, &pose(Vec3::X * 1.3), 0.0, &mut m));
    assert!(!collide(&sheet, &pose(Vec3::ZERO), &sheet, &pose(Vec3::X * 3.0), 0.01, &mut m));
    assert!(collide(&sheet, &pose(Vec3::ZERO), &sheet, &pose(Vec3::X * 2.03), 0.04, &mut m));
    near(m.points[0].depth, -0.03);
    near(m.normal.x, 1.0);
    assert!(Hull::from_points(&[Vec3::ZERO, Vec3::X, Vec3::X * 2.0]).is_none());
}

#[test]
fn signed_margin_at_corners_and_caps() {
    let s = block(1.0, 1.0, 1.0);
    let mut m = Manifold::default();
    let p = pose(Vec3::ZERO);
    for b in [s.clone(), cylinder(1.0, 1.0)] {
        let pos = Vec3::new(2.03, 2.04, 0.0);
        assert!(!collide(&s, &p, &b, &pose(pos), 0.049, &mut m));
        assert_eq!(m.len, 0);
        assert!(collide(&s, &p, &b, &pose(pos), 0.051, &mut m));
        near(m.points[0].depth, -0.05);
    }
    let ball = Shape::Ball { r: 0.2 };
    let cyl = cylinder(1.0, 0.5);
    assert!(collide(&ball, &pose(Vec3::new(0.56, 1.08, 0.0)), &cyl, &p, 0.0, &mut m));
    near(m.points[0].depth, 0.1);
}

#[test]
fn small_box_inside_a_long_cylinder_uses_its_transverse_projection() {
    let a = block(0.039231043, 0.14727688, 0.051687684);
    let b = cylinder(29.398853, 702.2907);
    let pa = Pose {
        pos: Vec3::ZERO,
        rot: Mat3::from_cols(
            Vec3::new(0.6462322, 0.7475044, -0.15369144),
            Vec3::new(-0.7266792, 0.5412408, -0.4230789),
            Vec3::new(-0.23306927, 0.3850916, 0.8929632),
        ),
    };
    let pb = Pose {
        pos: Vec3::ZERO,
        rot: Mat3::from_cols(
            Vec3::new(-0.28512427, 0.89662606, -0.3387712),
            Vec3::new(0.9159855, 0.358979, 0.17917764),
            Vec3::new(0.28226706, -0.2592216, -0.9236501),
        ),
    };
    let mut m = Manifold::default();
    assert!(collide(&a, &pa, &b, &pb, 0.0, &mut m));
    assert!(m.normal.dot(pb.rot.x_axis).abs() < 2e-6);
    let expected = (pa.rot.transpose() * m.normal).abs().dot(Vec3::new(0.039231043, 0.14727688, 0.051687684)) + 29.398853;
    near(m.points[0].depth, expected);
}

#[test]
fn wide_disk_against_a_thin_hull_edge_reaches_its_support_plane() {
    let a = cylinder(29.003744, 0.4301944);
    let pa = Pose {
        pos: Vec3::ZERO,
        rot: Mat3::from_cols(
            Vec3::new(-0.06442053, 0.9212044, -0.3837088),
            Vec3::new(0.14163949, -0.3721742, -0.917292),
            Vec3::new(-0.98781997, -0.11344075, -0.10650326),
        ),
    };
    let pb = Pose {
        pos: Vec3::ZERO,
        rot: Mat3::from_cols(
            Vec3::new(-0.5338199, 0.15252654, 0.8317283),
            Vec3::new(-0.81783456, -0.34310094, -0.46198308),
            Vec3::new(0.21490207, -0.9268319, 0.3078956),
        ),
    };
    let mut vertices = Vec::new();
    for i in 0..6 {
        let (s, c) = (std::f64::consts::TAU * i as f64 / 6.0).sin_cos();
        vertices.push(Vec3::new(c as f32, -1.0, s as f32));
        vertices.push(Vec3::new(0.21 + 0.72 * c as f32, 0.83, 0.72 * s as f32));
    }
    let scale = Vec3::new(0.044127423, 0.06327151, 120.09618);
    let hull = Shape::Hull { hull: Arc::new(Hull::from_points(&vertices).unwrap()), scale };
    let mut m = Manifold::default();
    assert!(collide(&a, &pa, &hull, &pb, 0.0, &mut m));
    let local = pa.rot.transpose() * m.normal;
    let support_a = 0.4301944 * local.x.abs() + 29.003744 * local.y.hypot(local.z);
    let support_b = vertices.iter().map(|v| m.normal.dot(pb.rot * (*v * scale))).fold(f32::INFINITY, f32::min);
    assert!((m.points[0].depth - support_a + support_b).abs() < 0.00015);
    assert!((28.709..28.726).contains(&m.points[0].depth));
}

#[test]
fn nearly_axial_wedge_edges_keep_the_cylinder_cap_contact() {
    let a = cylinder(0.32230493, 2.014821);
    let b = Shape::Wedge { half: Vec3::new(0.04099222, 0.7261134, 0.80469686) };
    let axis = Vec3::new(-0.43479022, -0.5250434, -0.731633);
    let pa = Pose {
        pos: Vec3::new(-1.3970587, 0.29277694, 1.0341835),
        rot: Mat3::from_cols(axis, Vec3::new(-0.682258, 0.72233784, -0.11292494), Vec3::new(0.5877767, 0.45006385, -0.6722805)),
    };
    let pb = Pose {
        pos: Vec3::new(-0.44254485, 1.975839, 1.9119384),
        rot: Mat3::from_cols(axis, Vec3::new(0.7090225, 0.30130148, -0.63757706), Vec3::new(0.5551978, -0.79595655, 0.24126469)),
    };
    let mut m = Manifold::default();
    assert!(collide(&a, &pa, &b, &pb, 0.0, &mut m));
    near(m.points[0].depth, 0.11492481);
    near(m.normal.dot(-axis), 1.0);
}

#[test]
fn skew_cylinders_keep_the_rim_witness_on_the_long_side() {
    // A very long generator and a small rim form nearly collinear EPA triangles.
    let thin = cylinder(0.12000872, 432.7503);
    let thick = cylinder(1.0719247, 8.46528);
    let pa = Pose {
        pos: Vec3::new(-264.66696, -305.3853, 43.655296),
        rot: Mat3::from_cols(
            Vec3::new(-0.7957195, 0.4091017, 0.44661644),
            Vec3::new(0.60424685, 0.58665377, 0.53918743),
            Vec3::new(-0.0414267, 0.69890857, -0.71401024),
        ),
    };
    let pb = Pose {
        pos: Vec3::new(78.532974, -479.8561, -153.22327),
        rot: Mat3::from_cols(
            Vec3::new(-0.1737937, 0.683677, -0.70878875),
            Vec3::new(0.19713119, -0.6810215, -0.70522976),
            Vec3::new(-0.96484977, -0.26228887, -0.016416805),
        ),
    };
    let mut m = Manifold::default();
    assert!(collide(&thick, &pb, &thin, &pa, 0.0, &mut m));
    assert!((m.points[0].depth - 0.43891346).abs() < 0.0001);
    let n = Vec3::new(0.46190992, 0.6922492, 0.554_464);
    assert!(m.normal.dot(n) > 0.99999);
}

#[test]
fn substep_contact_side_changes_with_wall_thickness_and_phase() {
    // Studio 0.747: one-stud balls at 1920 and 3840 studs/s can cross four-stud walls on a 1/240 s tick.
    let ball = Shape::Ball { r: 0.5 };
    let wall = block(2.0, 10.0, 10.0);
    let mut m = Manifold::default();
    for (x, normal) in [(-1.75, Vec3::X), (1.75, Vec3::NEG_X)] {
        assert!(collide(&ball, &pose(Vec3::X * x), &wall, &Pose::IDENTITY, 0.0, &mut m));
        assert_eq!(m.normal, normal);
    }
    assert!(!collide(&ball, &pose(Vec3::X * (-4.5)), &wall, &Pose::IDENTITY, 0.0, &mut m));
    assert!(!collide(&ball, &pose(Vec3::X * (-4.5 + 1920.0 / 240.0)), &wall, &Pose::IDENTITY, 0.0, &mut m));
}

#[test]
fn thin_box_hits_depend_on_the_substep_and_launch_phase() {
    // At 30 studs/s the 0.747 client stops the last two launches; at 120 it stops only the last.
    let projectile = block(0.025, 0.2, 0.5);
    let wall = block(0.05, 0.4, 2.0);
    for (speed, hz, stopped) in
        [(30.0, 120.0, [false, false, true, true]), (120.0, 240.0, [false, false, false, true]), (480.0, 240.0, [false; 4]), (1920.0, 240.0, [false; 4])]
    {
        for (i, gap) in [0.015, 0.075, 0.21, 0.47].into_iter().enumerate() {
            let mut x = -0.075 - gap;
            let mut m = Manifold::default();
            let impact = loop {
                x += speed / hz;
                if x > 0.075 {
                    break false;
                }
                if collide(&projectile, &pose(Vec3::X * x), &wall, &Pose::IDENTITY, 0.0, &mut m) {
                    break m.normal.x > 0.0;
                }
            };
            assert_eq!(impact, stopped[i], "speed {speed}, gap {gap}");
        }
    }
}

#[test]
fn cylinder_side_cap_and_lens_manifolds() {
    let cyl = cylinder(1.0, 2.0);
    let floor = block(5.0, 1.0, 5.0);
    let p = pose(Vec3::ZERO);
    let mut m = Manifold::default();
    assert!(collide(&floor, &p, &cyl, &pose(Vec3::Y * 1.99), 0.0, &mut m));
    assert_eq!(m.len, 2);
    near(m.points[0].pos.x.abs(), 2.0);
    near(m.points[1].pos.x.abs(), 2.0);
    let wall = block(1.0, 5.0, 5.0);
    assert!(collide(&wall, &p, &cyl, &pose(Vec3::X * 2.99), 0.0, &mut m));
    assert_eq!(m.len, 4);
    for q in &m.points {
        near(q.depth, 0.01);
        near(q.pos.y.hypot(q.pos.z), 1.0);
    }
    assert!(collide(&cyl, &p, &cyl, &pose(Vec3::new(3.99, 1.95, 0.0)), 0.0, &mut m));
    assert_eq!(m.len, 4);
    for q in &m.points {
        near(q.depth, 0.01);
        assert!(q.pos.y >= 0.95 - 1e-5 && q.pos.y <= 1.0 + 1e-5);
    }
}

#[test]
fn cylinder_and_box_use_the_endpoint_of_each_contact_interval() {
    let a = cylinder(1.0, 1.0);
    let b = block(2.0, 1.0, 1.0);
    let rotation = Mat3::from_rotation_x(0.71);
    let mut m = Manifold::default();
    let mut pa = Pose { pos: Vec3::new(0.5, 1.6, 1.8), rot: rotation };
    assert!(collide(&a, &pa, &b, &Pose::IDENTITY, 1e-5, &mut m));
    assert_eq!(m.len, 2);
    assert_ne!(m.points[0].id, m.points[1].id);
    near(m.normal.dot(Vec3::new(0.0, -0.6, -0.8)), 1.0);
    near(m.points[0].pos.x, -0.5);
    near(m.points[1].pos.x, 1.5);
    pa.pos = Vec3::new(3.03, 1.624, 1.832);
    assert!(!collide(&a, &pa, &b, &Pose::IDENTITY, 0.049, &mut m));
    assert!(collide(&a, &pa, &b, &Pose::IDENTITY, 0.051, &mut m));
    assert_eq!(m.len, 1);
    near(m.points[0].depth, -0.05);
    near(m.normal.dot(Vec3::new(-0.6, -0.48, -0.64)), 1.0);
}

#[test]
fn convex_hull_validation_and_displaced_local_vertices() {
    let offset = Vec3::new(4.0, 3.0, 2.0);
    let verts = vec![offset, offset + Vec3::X * 2.0, offset + Vec3::Y * 2.0, offset + Vec3::Z * 2.0];
    let faces = vec![vec![0, 1, 2], vec![0, 1, 3], vec![0, 2, 3], vec![1, 2, 3]];
    assert!(Hull::new(verts.clone(), faces[..3].to_vec()).is_none());
    let h = Shape::Hull { hull: Arc::new(Hull::new(verts, faces).unwrap()), scale: Vec3::ONE };
    let b = Shape::Ball { r: 0.5 };
    let n = Vec3::ONE.normalize();
    let q = offset + Vec3::splat(2.0 / 3.0);
    let mut m = Manifold::default();
    assert!(collide(&h, &pose(Vec3::ZERO), &b, &pose(q + 0.48 * n), 0.0, &mut m));
    near(m.points[0].depth, 0.02);
    near(m.normal.dot(n), 1.0);
}

#[test]
fn tilted_cylinders_keep_surface_contacts_in_both_orders() {
    let floor = block(8.0, 0.5, 8.0);
    let rod = cylinder(1.0, 2.0);
    for angle in [0.0, 1e-7, 1e-5, 0.001, 0.005] {
        for upright in [false, true] {
            let rot = Mat3::from_rotation_z(angle + if upright { std::f32::consts::FRAC_PI_2 } else { 0.0 });
            let body = Pose { pos: Vec3::Y * (0.47 + if upright { 2.0 } else { 1.0 }), rot };
            for reverse in [false, true] {
                let mut m = Manifold::default();
                let hit = if reverse {
                    collide(&rod, &body, &floor, &Pose::IDENTITY, 0.0, &mut m)
                } else {
                    collide(&floor, &Pose::IDENTITY, &rod, &body, 0.0, &mut m)
                };
                assert!(hit);
                assert_eq!(m.len, if upright { 4 } else { 2 }, "angle={angle} upright={upright} reverse={reverse}");
                let n = if reverse { -m.normal } else { m.normal };
                let mut lo = Vec3::splat(f32::INFINITY);
                let mut hi = Vec3::splat(f32::NEG_INFINITY);
                for pt in &m.points[..usize::from(m.len)] {
                    near((pt.pos + n * (pt.depth * 0.5)).y, 0.5);
                    let local = rot.transpose() * (pt.pos - n * (pt.depth * 0.5) - body.pos);
                    if upright {
                        near(local.x.abs(), 2.0);
                    } else {
                        near(local.y.hypot(local.z), 1.0);
                    }
                    lo = lo.min(local);
                    hi = hi.max(local);
                }
                if upright {
                    assert!((hi.y - lo.y).min(hi.z - lo.z) > 1.3);
                } else {
                    assert!(hi.x - lo.x > 3.9);
                }
            }
        }
        let other = Pose { pos: Vec3::X * 3.97, rot: Mat3::from_rotation_z(angle) };
        let mut m = Manifold::default();
        assert!(collide(&rod, &Pose::IDENTITY, &rod, &other, 0.0, &mut m));
        assert_eq!(m.len, 4, "cap-on-cap angle={angle} {m:?}");
    }
}

#[test]
fn flush_box_ids_survive_translation_rotation_and_clipped_octagons() {
    fn ids(a: &Shape, b: &Shape, p: Pose) -> [u32; 4] {
        let mut m = Manifold::default();
        assert!(collide(a, &Pose::IDENTITY, b, &p, 0.0, &mut m));
        assert_eq!(m.len, 4, "{p:?}");
        let mut ids = m.points.map(|p| p.id);
        ids.sort_unstable();
        assert!(ids.windows(2).all(|p| p[0] != p[1]));
        ids
    }
    let lower = block(2.0, 0.6, 1.0);
    for (width, yaw) in [(1.0, 0.0), (0.7, 0.0), (1.0, std::f32::consts::FRAC_PI_4)] {
        let upper = block(2.0, 0.6, width);
        let center = Vec3::Y * 1.19;
        let turn = Mat3::from_rotation_y(yaw);
        let base = ids(&lower, &upper, Pose { pos: center, rot: turn });
        for i in 0..2000 {
            let t = i as f32 * 0.718;
            let (s, c) = t.sin_cos();
            let p = Pose {
                pos: center + Vec3::new(s, 0.0, c) * 1e-6,
                rot: turn * Mat3::from_rotation_x(c * 1e-7) * Mat3::from_rotation_z(s * 1e-7),
            };
            assert_eq!(ids(&lower, &upper, p), base, "width={width} yaw={yaw} frame={i}");
        }
    }
}

#[test]
fn a_tilted_stack_keeps_the_features_that_intersected() {
    // Tower-twelve, layers 2 and 3 at fine tick 13, in the lower box's frame.
    let layer = block(2.5, 0.625, 2.5);
    let upper = Pose {
        pos: Vec3::new(-0.0003044234, 1.2396504, 0.0010994141),
        rot: Mat3::from_cols(
            Vec3::new(0.9999998, 0.00054089003, -0.000050753384),
            Vec3::new(-0.00054081035, 0.99999857, 0.0015575292),
            Vec3::new(0.000051595795, -0.0015575013, 0.99999875),
        ),
    };
    let mut m = Manifold::default();
    assert!(collide(&layer, &Pose::IDENTITY, &layer, &upper, 0.0, &mut m));
    assert_eq!(m.len, 4);
    let features = [(6, 24), (3, 20), (2, 49), (10, 48)];
    assert_eq!(m.points.map(|p| p.id), features.map(|(a, b)| super::contacts::feature_id(a, b)));
}

#[test]
fn turned_flat_bricks_keep_four_points_through_tilt_and_margin() {
    let brick = block(2.0, 0.6, 1.0);
    for angle in [std::f32::consts::FRAC_PI_6, std::f32::consts::FRAC_PI_4] {
        for i in 0..2000 {
            let (s, c) = (i as f32 * 0.613).sin_cos();
            let p = Pose {
                pos: Vec3::Y * 1.19,
                rot: Mat3::from_rotation_y(angle) * Mat3::from_rotation_x(s * 1e-5) * Mat3::from_rotation_z(c * 1e-5),
            };
            let mut m = Manifold::default();
            assert!(collide(&brick, &Pose::IDENTITY, &brick, &p, 0.0, &mut m));
            assert_eq!(m.len, 4, "angle={angle} frame={i}");
            assert!(m.normal.y > 0.99999);
        }
    }
    let p = Pose { pos: Vec3::Y * 1.22, rot: Mat3::from_rotation_z(0.001) };
    let floor = block(8.0, 0.6, 8.0);
    let mut m = Manifold::default();
    assert!(collide(&floor, &Pose::IDENTITY, &brick, &p, 0.05, &mut m));
    assert_eq!(m.len, 4);
    assert!(m.points.iter().all(|q| q.depth < 0.0 && q.depth >= -0.05));
}

#[test]
fn nearly_flat_boxes_keep_the_winning_edge_at_an_unsupported_corner() {
    // At the first changed pair in pile-100, the two outer corners overlap without either face supporting the opposite center.
    let cube = block(1.0, 1.0, 1.0);
    let lower = Pose { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(3e-6) * Mat3::from_rotation_z(-3e-6) };
    for (offset, count) in [(Vec3::new(-1.68, 1.95, 1.68), 1), (Vec3::Y * 1.95, 4)] {
        let upper = Pose { pos: offset, rot: Mat3::from_rotation_y(-1f32.to_radians()) };
        for (a, b, sign) in [(&lower, &upper, 1.0), (&upper, &lower, -1.0)] {
            let mut out = Manifold::default();
            assert!(collide(&cube, a, &cube, b, 0.0, &mut out));
            assert_eq!(out.len, count);
            assert!(out.normal.y * sign > 0.99999);
            for p in &out.points[..usize::from(out.len)] { near(p.depth, 0.05); }
        }
    }
}

#[test]
fn the_full_width_of_a_straight_ledge_supports_an_overhanging_box() {
    // Surface-motion-sorter, fine tick 310, just past the end of the belt.
    let ledge = block(8.0, 0.3, 2.5);
    let load = block(0.8, 0.8, 0.8);
    let pose = Pose {
        pos: Vec3::new(8.181358, 1.0944772, 0.000021),
        rot: Mat3::from_rotation_z(-0.00079183) * Mat3::from_rotation_x(0.0000438),
    };
    for (a, pa, b, pb) in [(&ledge, Pose::IDENTITY, &load, pose), (&load, pose, &ledge, Pose::IDENTITY)] {
        let mut m = Manifold::default();
        assert!(collide(a, &pa, b, &pb, 0.0, &mut m));
        assert_eq!(m.len, 4);
    }
}

#[test]
fn sheets_edge_on_floor_wedge_and_other_sheet_have_finite_witnesses() {
    let hull = Arc::new(
        Hull::from_points(&[Vec3::new(-1., 0., -1.), Vec3::new(1., 0., -1.), Vec3::new(1., 0., 1.), Vec3::new(-1., 0., 1.)]).unwrap(),
    );
    let sheet = Shape::Hull { hull, scale: Vec3::ONE };
    let floor = block(3., 0.5, 3.);
    let wedge = Shape::Wedge { half: Vec3::splat(1.) };
    let edge = Mat3::from_cols(Vec3::X, Vec3::Z, Vec3::NEG_Y);
    for (other, y, expected) in [(&floor, 1.49, 2u8), (&wedge, 0.8, 1), (&sheet, 0.0, 1)] {
        let p = Pose { pos: Vec3::Y * y, rot: edge };
        for reverse in [false, true] {
            let mut m = Manifold::default();
            let hit = if reverse {
                collide(&sheet, &p, other, &Pose::IDENTITY, 0., &mut m)
            } else {
                collide(other, &Pose::IDENTITY, &sheet, &p, 0., &mut m)
            };
            assert!(hit && m.len >= expected);
            for pt in &m.points[..usize::from(m.len)] {
                assert!(pt.pos.is_finite() && pt.depth.is_finite());
            }
            if std::ptr::eq(other, &floor) {
                assert_eq!(m.len, 2);
                near(m.points[0].depth, 0.01);
            }
        }
    }
}

#[test]
fn invalid_poses_and_shape_dimensions_clear_prior_contacts_in_both_orders() {
    let box_ = block(1., 1., 1.);
    let hull = Arc::new(Hull::from_points(&[Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z]).unwrap());
    let good = [
        box_.clone(), Shape::Ball { r: 1.0 }, cylinder(1.0, 1.0), Shape::Wedge { half: Vec3::ONE },
        Shape::CornerWedge { half: Vec3::ONE }, Shape::Hull { hull: hull.clone(), scale: Vec3::ONE },
    ];
    let test = |s: &Shape, p: Pose| {
        for other in &good {
            for reverse in [false, true] {
                let mut m = Manifold { len: 4, ..Manifold::default() };
                let hit = if reverse { collide(s, &p, other, &Pose::IDENTITY, 0.0, &mut m) }
                    else { collide(other, &Pose::IDENTITY, s, &p, 0.0, &mut m) };
                assert!(!hit && m.len == 0);
            }
        }
    };
    for bad in [0., -1., f32::INFINITY, f32::NAN] {
        let h = Vec3::new(1., bad, 1.);
        for s in [
            Shape::Ball { r: bad },
            Shape::Cylinder { r: 1., half_len: bad },
            Shape::Box { half: h },
            Shape::Wedge { half: h },
            Shape::CornerWedge { half: h },
            Shape::Hull { hull: hull.clone(), scale: h },
        ] {
            test(&s, Pose::IDENTITY);
        }
    }
    for p in [
        pose(Vec3::splat(f32::NAN)),
        pose(Vec3::splat(f32::INFINITY)),
        Pose { pos: Vec3::ZERO, rot: Mat3::ZERO },
        Pose { pos: Vec3::ZERO, rot: Mat3::from_cols(Vec3::X, Vec3::Y, Vec3::splat(f32::NAN)) },
    ] {
        for shape in &good { test(shape, p); }
    }
}

#[path = "verification.rs"]
mod verification;

#[test]
fn quantized_cloud_keeps_both_intersecting_coplanar_faces() {
    // Removing any one input made the former constructor succeed or the cloud lose volume.
    let points = [
        Vec3::new(0.75, 0.75, 1.5),
        Vec3::new(0.5, 1.0, 1.5),
        Vec3::new(-1.0, 1.0, 0.0),
        Vec3::new(-1.0, -0.75, -1.75),
        Vec3::new(-0.5, -0.5, 0.5),
        Vec3::new(0.0, 1.0, 1.0),
        Vec3::new(-0.25, -0.75, 0.75),
    ];
    let hull = Hull::from_points(&points).expect("a full-dimensional quarter-stud grid cloud");
    assert_eq!(hull.faces().len(), 6);
    for (face, n) in hull.faces().iter().zip(hull.normals()) {
        let a = hull.vertices()[face[0] as usize].as_dvec3();
        assert!(points.iter().all(|p| n.dot(p.as_dvec3() - a) <= 1e-9));
    }
}

#[test]
fn nearly_parallel_curved_support_requires_a_separating_plane_to_reject_the_margin() {
    let a = cylinder(5.0, 1.0);
    let b = cylinder(1.0, 1.0);
    for angle in [1e-7_f32, 1e-5, 0.001, 0.005] {
        let rot = Mat3::from_rotation_z(angle);
        let radius = angle.cos() + angle.sin();
        for gap in [0.0001_f32, 0.02] {
            let other = Pose { pos: Vec3::new(1.0 + radius + gap, 0.1, 0.0), rot };
            let (fa, fb) = (super::poly::Frame::new(&a, &Pose::IDENTITY), super::poly::Frame::new(&b, &other));
            let left = super::poly::Placed::new(&a, &fa, &Pose::IDENTITY, Vec3::ZERO);
            let right = super::poly::Placed::new(&b, &fb, &other, Vec3::ZERO);
            let mut separated = false;
            assert!(super::support::query(left, right, f64::from(gap)*0.5, &mut separated).is_none());
            assert!(separated, "angle={angle} gap={gap}");
            separated = false;
            let witness = super::support::query(left, right, f64::from(gap)*1.5, &mut separated).unwrap();
            assert!(!separated);
            assert!((witness.depth + f64::from(gap)).abs() < 5e-7 && witness.n.x > 0.99999);
        }
    }
}

#[test]
fn a_wedge_centred_on_a_floor_along_its_height_leaves_by_the_bottom() {
    // Fuzz round 008: a wedge spawned at a 2-stud floor's centre height, 8 or 0.5 studs along it, ties its depth up and
    // down. Studio's contact rows point out of the floor's bottom (seed 1801's solver trace: no force, the wedge falls).
    let floor = Shape::Box { half: Vec3::new(24.0, 1.0, 24.0) };
    let floor_pose = pose(Vec3::new(0.0, -1.0, 0.0));
    for (half, at) in [(Vec3::new(1.0, 1.5, 1.5), Vec3::new(-8.0, -1.0, 0.0)), (Vec3::new(0.5, 1.0, 1.5), Vec3::new(0.5, -1.0, 0.0))] {
        for wedge in [Shape::Wedge { half }, Shape::CornerWedge { half }] {
            for before in [false, true] {
                let mut out = Manifold::default();
                let hit = if before { collide(&wedge, &pose(at), &floor, &floor_pose, 0.0, &mut out) }
                    else { collide(&floor, &floor_pose, &wedge, &pose(at), 0.0, &mut out) };
                let exit = if before { -out.normal } else { out.normal };
                assert!(hit && out.len > 0 && exit.dot(Vec3::NEG_Y) > 0.99999, "{wedge:?} at {at} before={before}: exit {exit:?}");
            }
        }
    }
    // Off the centre plane the shallower face still wins: 0.1 above it the wedge leaves by the top.
    let mut out = Manifold::default();
    assert!(collide(&floor, &floor_pose, &Shape::Wedge { half: Vec3::new(1.0, 1.5, 1.5) }, &pose(Vec3::new(-8.0, -0.9, 0.0)), 0.0, &mut out));
    assert!(out.normal.dot(Vec3::Y) > 0.99999, "{:?}", out.normal);
}

#[test]
fn centered_primitives_follow_all_server_containment_lanes() {
    let quarter = Mat3::from_cols(Vec3::NEG_Z, Vec3::Y, Vec3::X);
    let half_turn = Mat3::from_cols(Vec3::NEG_X, Vec3::Y, Vec3::NEG_Z);
    let yaws = [Mat3::IDENTITY, quarter, half_turn, Mat3::from_rotation_y(1e-6), Mat3::from_rotation_y(-1e-6)];
    let mut count = 0;
    for (slab_half, inner_half, offset, wide) in [
        (Vec3::new(8.0, 24.0, 8.0), 2.0, 6.0, true),
        (Vec3::new(8.0, 24.0, 8.0), 2.0, 0.0, true),
        (Vec3::new(4.0, 12.0, 12.0), 1.0, 0.0, false),
    ] {
        let slab = Shape::Box { half: slab_half };
        let half = Vec3::splat(inner_half);
        let mut check = |shape: &Shape, rotation: Mat3, before: bool, expected: Vec3| {
            let inner = Pose { pos: Vec3::Y * offset, rot: rotation };
            let mut out = Manifold::default();
            let hit = if before {
                collide(shape, &inner, &slab, &Pose::IDENTITY, 0.0, &mut out)
            } else {
                collide(&slab, &Pose::IDENTITY, shape, &inner, 0.0, &mut out)
            };
            let exit = if before { -out.normal } else { out.normal };
            assert!(hit && out.len > 0 && exit.dot(expected) > 0.99999, "{shape:?} before={before} yaw={rotation:?} got {exit:?}, want {expected:?}");
            assert!(out.points[..usize::from(out.len)].iter().all(|p| p.pos.is_finite() && p.depth > 0.0));
            count += 1;
        };
        let slab_exit = if wide { Vec3::NEG_Z } else { Vec3::NEG_X };
        for (i, rot) in yaws.into_iter().enumerate() {
            let cube_exit = if wide { [Vec3::Z, Vec3::X, Vec3::NEG_Z, Vec3::Z, Vec3::Z][i] }
                else { [Vec3::X, Vec3::X, Vec3::NEG_X, Vec3::X, Vec3::X][i] };
            check(&Shape::Box { half }, rot, false, slab_exit);
            check(&Shape::Box { half }, rot, true, cube_exit);
        }
        if offset == 0.0 {
            for (shape, exit) in [
                (Shape::Ball { r: inner_half }, Vec3::X),
                (cylinder(inner_half, inner_half), if wide { Vec3::NEG_Z } else { Vec3::X }),
                (Shape::Wedge { half }, slab_exit),
                (Shape::CornerWedge { half }, slab_exit),
            ] {
                check(&shape, Mat3::IDENTITY, false, exit);
                check(&shape, Mat3::IDENTITY, true, exit);
            }
        }
    }
    assert_eq!(count, 46);
}

#[test]
fn cooked_hull_collapsed_axes_share_their_core_and_keep_both_surface_witnesses() {
    let vertices: Vec<_> = (0..8).map(|i| Vec3::new(
        if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 },
    )).collect();
    let source = Arc::new(Hull::from_points(&vertices).unwrap());
    assert!(Shape::cooked_hull(source.clone(), Vec3::new(1.0, -0.01, 1.0)).is_none());
    assert!(Shape::cooked_hull(source.clone(), Vec3::splat(f32::NAN)).is_none());
    assert!(Shape::cooked_hull(source.clone(), Vec3::splat(f32::INFINITY)).is_none());
    let rot = Mat3::from_rotation_y(0.307) * Mat3::from_rotation_x(-0.219);
    let at = Pose { pos: Vec3::new(-1.3, 0.4, 2.7), rot };
    for mask in 0..8 {
        let half = Vec3::new((mask & 1) as f32 * 0.7, ((mask >> 1) & 1) as f32 * 0.4, ((mask >> 2) & 1) as f32 * 0.9);
        let a = Shape::cooked_hull(source.clone(), half).unwrap();
        let other_size = Shape::cooked_hull(source.clone(), half * 1.75).unwrap();
        let (Shape::CookedHull { hull: one, .. }, Shape::CookedHull { hull: two, .. }) = (&a, &other_size) else { unreachable!() };
        assert!(Arc::ptr_eq(one, two));
        assert_eq!(Arc::ptr_eq(one, &source), mask == 7);
        let sd = |q: Vec3| { let d = q.abs() - half; d.max(Vec3::ZERO).length() + d.max_element().min(0.0) - 0.05 };
        for axis in [Vec3::X, Vec3::Y, Vec3::Z, Vec3::new(0.531, -0.72, 0.445).normalize()] {
            let normal = rot * axis;
            let surface = half * axis.signum() + axis * 0.05;
            for gap in [-0.015, 0.0, 0.02] {
                let b = Shape::Ball { r: 0.17 };
                let bp = pose(at.pos + rot * surface + normal * (0.17 + gap));
                for (left, lp, right, rp, sign) in [(&a, &at, &b, &bp, 1.0), (&b, &bp, &a, &at, -1.0)] {
                    let mut m = Manifold::default();
                    assert!(collide(left, lp, right, rp, 0.025, &mut m), "mask={mask} gap={gap}");
                    near(m.normal.dot(normal) * sign, 1.0);
                    near(m.points[0].depth, -gap);
                    let n = m.normal * sign;
                    let p = m.points[0];
                    near(sd(at.rot.transpose() * (p.pos + n * (0.5 * p.depth) - at.pos)), 0.0);
                    near((p.pos - n * (0.5 * p.depth) - bp.pos).length(), 0.17);
                }
            }
        }
        let floor = block(16.0, 0.5, 16.0);
        let on_floor = pose(Vec3::Y * (0.5 + half.y + 0.05 - 0.012));
        let mut m = Manifold::default();
        assert!(collide(&floor, &Pose::IDENTITY, &a, &on_floor, 0.0, &mut m));
        assert_eq!(m.len, (1 << ((mask & 1) + ((mask >> 2) & 1))) as u8, "mask={mask}");
        for point in &m.points[..usize::from(m.len)] { near(point.depth, 0.012); }
    }
}

#[test]
fn cooked_tetrahedron_preserves_the_measured_center_at_nonuniform_sizes() {
    let verts = [Vec3::ZERO, Vec3::X * 2.0, Vec3::Y * 2.0, Vec3::Z * 2.0];
    let hull = Arc::new(Hull::from_points(&verts).unwrap());
    let floor = block(24.0, 0.5, 24.0);
    for size in [Vec3::new(4.0, 6.0, 8.0), Vec3::new(0.52, 0.84, 1.3), Vec3::new(8.0, 3.0, 1.25)] {
        let query = size * 0.5;
        let core = (size - Vec3::splat(0.1)).max(Vec3::ZERO) * 0.5;
        let shift = query - core;
        let shape = Shape::cooked_hull(hull.clone(), core).unwrap();
        for angle in [0.0_f32, 0.23, -0.57, 0.91, -1.34] {
            let rot = Mat3::from_rotation_x(0.4 * angle) * Mat3::from_rotation_z(angle);
            let n = rot.transpose() * Vec3::NEG_Y;
            let support = 0.05 + verts.iter().map(|&v| n.dot(v * core + shift)).fold(f32::NEG_INFINITY, f32::max);
            let part = Pose { pos: Vec3::Y * (0.5 + support - 0.015), rot };
            let placed = part.compose(pose(shift));
            let mut m = Manifold::default();
            assert!(collide(&floor, &Pose::IDENTITY, &shape, &placed, 0.0, &mut m));
            near(m.normal.y, 1.0);
            near(m.points[..usize::from(m.len)].iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max), 0.015);
        }
    }
}

#[test]
fn a_cooked_cube_a_degree_off_the_floor_keeps_its_sunken_corners_once_the_cores_meet() {
    // Studio 0.749 mesh-shapes/cube-fidelity-lanes: the 2-stud cube mesh comes to rest flat. A bottom face 1.2 and 0.7
    // degrees off the floor meets it at one rounded corner. While only the rims overlap (the lowest corner less than the
    // rim's 0.05 inside) that is the single point, though at 0.03 a second corner is inside by its rim; once the cores meet,
    // every corner inside the floor is a contact too, at its own depth (the lowest corner's less 0.023, 0.040 and 0.063).
    let vertices: Vec<_> = (0..8).map(|i| Vec3::new(
        if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 },
    )).collect();
    let core = Vec3::splat(0.95);
    let cube = Shape::cooked_hull(Arc::new(Hull::from_points(&vertices).unwrap()), core).unwrap();
    let floor = block(40.0, 0.5, 10.0);
    let rot = Mat3::from_rotation_x(1.2_f32.to_radians()) * Mat3::from_rotation_z(0.7_f32.to_radians());
    let lowest = vertices.iter().map(|&v| (rot * (v * core)).y).fold(f32::INFINITY, f32::min);
    for (sunk, inside, count) in [(0.01, 1, 1), (0.03, 2, 1), (0.06, 3, 3), (0.08, 4, 4)] {
        let at = Pose { pos: Vec3::new(3.0, 0.5 + 0.05 - sunk - lowest, -2.0), rot };
        let mut depths: Vec<f32> = vertices.iter().map(|&v| 0.5 + 0.05 - (at.pos.y + (rot * (v * core)).y)).filter(|&d| d > 0.0).collect();
        depths.sort_by(|a, b| b.total_cmp(a));
        assert_eq!(depths.len(), inside);
        depths.truncate(count);
        for (a, pa, b, pb, sign) in [(&floor, &Pose::IDENTITY, &cube, &at, 1.0), (&cube, &at, &floor, &Pose::IDENTITY, -1.0)] {
            let mut m = Manifold::default();
            assert!(collide(a, pa, b, pb, 0.0, &mut m), "sunk={sunk}");
            near(m.normal.y * sign, 1.0);
            assert_eq!(usize::from(m.len), count, "sunk={sunk}");
            let mut got: Vec<f32> = m.points[..usize::from(m.len)].iter().map(|p| p.depth).collect();
            got.sort_by(|a, b| b.total_cmp(a));
            for (g, d) in got.iter().zip(&depths) { near(*g, *d); }
            for p in &m.points[..usize::from(m.len)] { near(p.pos.y, 0.5 - p.depth * 0.5); }
        }
    }
}

#[test]
fn wedge_faces_have_the_measured_contact_count_center_and_area() {
    // Studio 0.749, Next Generation solver. The cases give the local outward normal,
    // support height, number of rows, world X/Z centroid and area of the first patch.
    let half = Vec3::new(2.0, 3.0, 4.0);
    let wedge = Shape::Wedge { half };
    let corner = Shape::CornerWedge { half };
    let floor = block(10.0, 1.0, 10.0);
    let base = pose(-Vec3::Y);
    let cases = [
        (&wedge, -Vec3::Y, 3.0, 4, 0.0, 0.0, 32.0),
        (&wedge,  Vec3::Z, 4.0, 4, 0.0, 0.0, 24.0),
        (&wedge, Vec3::new(0.0, 4.0, -3.0), 0.0, 4, 0.0, 0.0, 40.0),
        (&wedge, -Vec3::X, 2.0, 3, 4.0 / 3.0, -1.0, 24.0),
        (&wedge,  Vec3::X, 2.0, 3, 4.0 / 3.0,  1.0, 24.0),
        (&corner, -Vec3::Y, 3.0, 4, 0.0, 0.0, 32.0),
        (&corner, Vec3::X, 2.0, 3, -4.0 / 3.0, 1.0, 24.0),
        (&corner, -Vec3::Z, 4.0, 3, 2.0 / 3.0, 1.0, 12.0),
        (&corner, Vec3::new(-3.0, 2.0, 0.0), 0.0, 3, -1.2018508, 4.0 / 3.0, 28.84441),
        (&corner, Vec3::new(0.0, 4.0, 3.0), 0.0, 3, 2.0 / 3.0, -5.0 / 3.0, 20.0),
    ];
    for (shape, outward, height, count, x, z, area) in cases {
        let up = -outward.normalize();
        let tangent = if up.x.abs() < 0.9 { Vec3::X } else { Vec3::Z };
        let right = (tangent - up * up.dot(tangent)).normalize();
        let rot = Mat3::from_cols(right, up, right.cross(up)).transpose();
        for depth in [0.002, 0.3] {
            let placed = Pose { pos: Vec3::Y * (height - depth), rot };
            for reverse in [false, true] {
                let mut m = Manifold::default();
                let (a, pa, b, pb) = if reverse { (shape, &placed, &floor, &base) } else { (&floor, &base, shape, &placed) };
                assert!(collide(a, pa, b, pb, 0.0, &mut m));
                assert_eq!(m.len, count, "{shape:?} {outward:?} at {depth}");
                let normal = if reverse { -Vec3::Y } else { Vec3::Y };
                assert!(m.normal.distance(normal) < 2e-5);
                let points = &mut m.points[..usize::from(count)];
                let center = points.iter().map(|p| p.pos).sum::<Vec3>() / f32::from(count);
                assert!(center.distance(Vec3::new(x, -depth * 0.5, z)) < 2e-5);
                for p in points.iter() { near(p.depth, depth); }
                points.sort_by(|a, b| {
                    let polar = |p: &ContactPoint| (p.pos.z - center.z).atan2(p.pos.x - center.x);
                    polar(a).total_cmp(&polar(b))
                });
                let twice_area: f32 = points.iter().zip(points.iter().cycle().skip(1))
                    .map(|(a, b)| (a.pos - center).cross(b.pos - center).y).sum();
                near(0.5 * twice_area.abs(), area);
            }
        }
    }
}

/// A pose from a CFrame's GetComponents (x, y, z, then the rotation row by row).
fn components(c: [f32; 12]) -> Pose {
    let [x, y, z, r00, r01, r02, r10, r11, r12, r20, r21, r22] = c;
    Pose { pos: Vec3::new(x, y, z), rot: Mat3::from_cols(Vec3::new(r00, r10, r20), Vec3::new(r01, r11, r21), Vec3::new(r02, r12, r22)) }
}

#[test]
fn nextgen_edge_along_the_other_box_face_normal_does_not_undercut_the_face_preference() {
    // measure-humanoid/death-collision, r15-break-destroy-first, frame 7: the dead R15's LowerTorso on each UpperLeg,
    // both turned about x, 0.039 deep. da - db = 1.4901e-6 sits inside eps (1.5e-6), so the LowerTorso's face is kept;
    // A0 x B2 is the leg's own y normal, and its rounding undercut da - eps by 4.97e-8: one point instead of four. The
    // NextGen narrowphase makes the edge beat both faces; legacy collide keeps its rule.
    // The poses are the land stack's own at that frame (world phase 1), from GetComponents printed to 9 digits; each
    // literal is the shortest one that gives the same f32.
    let torso = block(1.0, 0.3, 0.5);
    let leg = block(0.5, 0.425, 0.5);
    let lower = components([96.0, 34.209_15, 32.000_46, 1.0, 6.654_845_4e-19, 1.899_127_6e-19, -6.649_640_3e-19, 0.999_996_3,
        -0.002_727_909_7, -1.917_274_4e-19, 0.002_727_909_7, 0.999_996_3]);
    let legs = [
        components([95.499_99, 33.522_57, 32.000_237, 1.0, 0.000_128_620_9, 5.290_350_5e-7, -0.000_128_620_11, 0.999_999_17,
            -0.001_295_896_5, -6.957_139_4e-7, 0.001_295_896_5, 0.999_999_17]),
        components([96.500_01, 33.522_57, 32.000_237, 1.0, -0.000_128_620_9, -5.290_350_5e-7, 0.000_128_620_11, 0.999_999_17,
            -0.001_295_896_5, 6.957_139_4e-7, 0.001_295_896_5, 0.999_999_17]),
    ];
    for upper_leg in &legs {
        // Torso first: its own face, from the torso down into the leg.
        let mut m = Manifold::default();
        assert!(collide_nextgen(&torso, &lower, &leg, upper_leg, 0.01, &mut m));
        assert_eq!(m.len, 4);
        assert!(m.normal.dot(-lower.rot.y_axis) > 1.0 - 1e-6, "{:?}", m.normal);
        for p in &m.points { assert!(p.depth > 0.037 && p.depth < 0.0393, "{}", p.depth); }
        // Leg first: the face preference keeps the leg's face, from the leg up into the torso, still four points.
        let mut m = Manifold::default();
        assert!(collide_nextgen(&leg, upper_leg, &torso, &lower, 0.01, &mut m));
        assert_eq!(m.len, 4);
        assert!(m.normal.dot(upper_leg.rot.y_axis) > 1.0 - 1e-6, "{:?}", m.normal);
        for p in &m.points { assert!(p.depth > 0.037 && p.depth < 0.0393, "{}", p.depth); }
    }
}

/// nextgen-triage/animation-constraint-pull, solve 2: two unit cubes pulled apart, each turned 0.01 rad, every length
/// times `s`. Poses rebuilt from r-engine's logged velocities (dt 1/240). Returns the cube, the body and the pivot.
fn constraint_pull_pair(s: f32) -> (Shape, Pose, Pose) {
    let body = components([0.159_474_7, -0.159_473_39, -0.006_946_436_6, 0.999_928_06, 7.030_715e-5, -0.011_996_293, 7.360_663e-5,
        0.999_928_06, 0.011_995_657, 0.011_996_274, -0.011_995_677, 0.999_856_1]);
    let pivot = components([-0.159_474_7, 0.159_473_39, 0.006_946_436_6, 0.999_960_9, 3.879_086e-5, -0.008_843_509, 3.941_389e-5,
        0.999_960_9, 0.008_842_834, 0.008_843_507, -0.008_842_837, 0.999_921_8]);
    let scaled = |p: Pose| Pose { pos: p.pos * s, rot: p.rot };
    (block(0.5 * s, 0.5 * s, 0.5 * s), scaled(body), scaled(pivot))
}

#[test]
fn nextgen_edge_axis_along_one_box_face_normal_takes_that_face() {
    // A1 x B2 lies within 1e-3 rad of the pivot's x normal and beats that face by 1.15e-6, just past eps (1e-6): an
    // edge with one point, where Studio keeps four on the face. Either box as A gives the same four points.
    let (cube, body, pivot) = constraint_pull_pair(1.0);
    let mut both = Vec::new();
    for (pa, pb, sign) in [(&body, &pivot, 1.0), (&pivot, &body, -1.0)] {
        let mut m = Manifold::default();
        assert!(collide_nextgen(&cube, pa, &cube, pb, 0.01, &mut m));
        assert_eq!(m.len, 4);
        assert!(m.normal.dot(-pivot.rot.x_axis) * sign > 1.0 - 1e-6, "{:?}", m.normal);
        for p in &m.points[..4] { assert!(p.depth > 0.6 && p.depth < 0.7, "{}", p.depth); }
        both.push(m);
        // Legacy keeps the edge.
        let mut m = Manifold::default();
        assert!(collide(&cube, pa, &cube, pb, 0.01, &mut m));
        assert_eq!(m.len, 1);
    }
    for p in &both[0].points[..4] {
        let same = |q: &ContactPoint| (q.pos - p.pos).length() < 1e-5 && (q.depth - p.depth).abs() < 1e-5;
        assert!(both[1].points[..4].iter().any(same), "{:?} not in {:?}", p, &both[1].points[..4]);
    }
}

#[test]
fn nextgen_edge_axis_off_the_face_normal_inside_the_band_takes_the_face() {
    // animation-constraint-pull, solve 382 (poses rebuilt the same way): A0 x B2 is 1.9e-3 rad off the body's y normal
    // and beats that face by 7.9e-5, inside 1e-4 * scale. Studio keeps four points on the face.
    let cube = block(0.5, 0.5, 0.5);
    let body = components([0.199_092_84, -0.205_636_7, -0.013_471_287, 0.999_737_1, -0.011_206_522, -0.020_003_559,
        0.011_604_87, 0.999_734_4, 0.019_910_15, 0.019_775_124, -0.020_137_05, 0.999_601_66]);
    let pivot = components([-0.199_092_84, 0.205_636_7, 0.013_471_287, 0.999_802_77, -0.008_240_544, -0.018_071_33,
        0.008_566_687, 0.999_800_5, 0.018_044_977, 0.017_919_024, -0.018_196_22, 0.999_673_84]);
    for (pa, pb) in [(&body, &pivot), (&pivot, &body)] {
        let mut m = Manifold::default();
        assert!(collide_nextgen(&cube, pa, &cube, pb, 0.01, &mut m));
        assert_eq!(m.len, 4);
        assert!(m.normal.dot(body.rot.y_axis).abs() > 1.0 - 1e-6, "{:?}", m.normal);
        for p in &m.points[..4] { assert!(p.depth > 0.5 && p.depth < 0.7, "{}", p.depth); }
        let mut m = Manifold::default();
        assert!(collide(&cube, pa, &cube, pb, 0.01, &mut m));
        assert_eq!(m.len, 1);
    }
}

#[test]
fn nextgen_face_snap_is_the_same_at_any_box_size() {
    // The band, 1e-4 * (largest half extent of A + of B), scales with the boxes like eps, and the both-normals angle test
    // (cross^2 < 1e-6) has no unit. A power of two scales f32 exactly, so the same pose at 1/1024 and 1024 times its size
    // keeps the same four points, scaled.
    let (cube, body, pivot) = constraint_pull_pair(1.0);
    let mut unit = Manifold::default();
    assert!(collide_nextgen(&cube, &body, &cube, &pivot, 0.01, &mut unit));
    assert_eq!(unit.len, 4);
    for s in [1.0 / 1024.0, 1024.0] {
        let (cube, body, pivot) = constraint_pull_pair(s);
        let mut m = Manifold::default();
        assert!(collide_nextgen(&cube, &body, &cube, &pivot, 0.01 * s, &mut m), "scale {s}");
        assert_eq!(m.len, 4, "scale {s}");
        assert!((m.normal - unit.normal).length() < 1e-6, "scale {s}: {:?}", m.normal);
        for (p, q) in m.points[..4].iter().zip(&unit.points[..4]) {
            assert!((p.pos - q.pos * s).length() <= 1e-6 * s && (p.depth - q.depth * s).abs() <= 1e-6 * s, "scale {s}: {:?} vs {:?}", p, q);
        }
    }
}

#[test]
fn bars_crossed_at_right_angles_meet_edge_on_edge_at_one_point() {
    // The case the edge axes exist for: a bar along x turned 45 degrees about x, and a bar along z turned 45 degrees
    // about z above it, their edges crossed at 90 degrees about the contact normal, 0.01 deep.
    let along_x = block(2.0, 0.5, 0.5);
    let along_z = block(0.5, 0.5, 2.0);
    let reach = 0.5 * std::f32::consts::SQRT_2;
    let a = Pose { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(std::f32::consts::FRAC_PI_4) };
    let b = Pose { pos: Vec3::Y * (2.0 * reach - 0.01), rot: Mat3::from_rotation_z(std::f32::consts::FRAC_PI_4) };
    let lanes = [((&along_x, &a), (&along_z, &b), 1.0), ((&along_z, &b), (&along_x, &a), -1.0)];
    type Narrowphase = fn(&Shape, &Pose, &Shape, &Pose, f32, &mut Manifold) -> bool;
    let narrowphases: [Narrowphase; 2] = [collide, collide_nextgen];
    for ((first, second, sign), collide) in lanes.into_iter().flat_map(|lane| narrowphases.map(|f| (lane, f))) {
        let mut m = Manifold::default();
        assert!(collide(first.0, first.1, second.0, second.1, 0.0, &mut m));
        assert_eq!(m.len, 1);
        near(m.normal.y * sign, 1.0);
        near(m.points[0].depth, 0.01);
        near(m.points[0].pos.x, 0.0);
        near(m.points[0].pos.z, 0.0);
        near(m.points[0].pos.y, reach - 0.005);
    }
}

/// friction/ramp-admission-sweep (Studio 0.749, r0): a ramp (half 60 x 1 x 6) at (0, 0, z) turned about z by (c, s), and a
/// box set on its top face with the same turn, at the float32 poses Studio's take starts from.
fn ramp_pair(c: f32, s: f32, z: f32, half: Vec3, at: [f32; 2]) -> (Shape, Pose, Shape, Pose) {
    let rot = Mat3::from_cols(Vec3::new(c, s, 0.0), Vec3::new(-s, c, 0.0), Vec3::Z);
    (block(60.0, 1.0, 6.0), Pose { pos: Vec3::new(0.0, 0.0, z), rot }, Shape::Box { half }, Pose { pos: Vec3::new(at[0], at[1], z), rot })
}

/// The same pair mirrored in x: the ramp turned the other way, the box on the other side.
fn mirrored((ramp, pr, cube, pb): (Shape, Pose, Shape, Pose)) -> (Shape, Pose, Shape, Pose) {
    let flip = |p: Pose| {
        let m = |v: Vec3| Vec3::new(-v.x, v.y, v.z);
        Pose { pos: m(p.pos), rot: Mat3::from_cols(-m(p.rot.x_axis), m(p.rot.y_axis), m(p.rot.z_axis)) }
    };
    (ramp, flip(pr), cube, flip(pb))
}

/// The NextGen manifold at the NextGen margin (0), with either body as A.
fn nextgen_both((ramp, pr, cube, pb): &(Shape, Pose, Shape, Pose)) -> [Option<Manifold>; 2] {
    let one = |a: &Shape, pa: &Pose, b: &Shape, pb: &Pose| {
        let mut m = Manifold::default();
        collide_nextgen(a, pa, b, pb, 0.0, &mut m).then_some(m)
    };
    [one(ramp, pr, cube, pb), one(cube, pb, ramp, pr)]
}

/// The reading before `boxes::unit_race` (R_ENGINE_NG_BOX_UNIT_SAT=0): `boxes_with` and `round_to_faces`.
fn before_race((ramp, pr, cube, pb): &(Shape, Pose, Shape, Pose)) -> Option<Manifold> {
    let (Shape::Box { half: ha }, Shape::Box { half: hb }) = (ramp, cube) else { unreachable!() };
    let mut m = Manifold::default();
    let hit = boxes::boxes_with(*ha, pr, *hb, pb, 0.0, true, &mut m);
    if hit { framed::round_to_faces(ramp, pr, cube, pb, &mut m); }
    hit.then_some(m)
}

fn overlaps(m: &Option<Manifold>) -> bool {
    m.as_ref().is_some_and(|m| m.points[..usize::from(m.len)].iter().any(|p| p.depth > 0.0))
}

fn admitted_ramp_box() -> (Shape, Pose, Shape, Pose) {
    // Slope20_2A: Studio holds it on frame 1. The common frame reads a 9.5e-7 gap along the turned Y; with Y's columns
    // divided by their float32 length the race reads 4.8e-7 of overlap on the ramp's top face.
    ramp_pair(0.939_692_74, 0.342_020_15, 32.0, Vec3::new(1.5, 0.5, 1.5), [22.039_593, 9.618_022])
}

fn refused_ramp_box() -> (Shape, Pose, Shape, Pose) {
    // Slope26.3_42A: Studio lets it fall a tick. The common frame reads 9.5e-7 of overlap, the race exactly 0.
    ramp_pair(0.896_486_5, 0.443_071_25, 672.0, Vec3::new(1.5, 0.5, 1.5), [20.851_068, 11.978_438])
}

#[test]
fn nextgen_turned_box_pair_at_zero_gap_is_decided_by_the_unit_race() {
    let admitted = admitted_ramp_box();
    assert!(!overlaps(&before_race(&admitted)));
    for m in nextgen_both(&admitted) {
        let m = m.expect("the race admits the pair");
        assert_eq!(m.len, 4);
        for p in &m.points[..4] { assert!(p.depth > 0.0 && p.depth < 1e-5, "{}", p.depth); }
    }
    let refused = refused_ramp_box();
    assert!(overlaps(&before_race(&refused)));
    for m in nextgen_both(&refused) {
        assert!(!overlaps(&m), "the race refuses every point");
    }
}

#[test]
fn nextgen_unit_race_reads_mirrored_ramp_tilts_alike() {
    for pair in [admitted_ramp_box(), refused_ramp_box()] {
        let (plain, mirror) = (nextgen_both(&pair), nextgen_both(&mirrored(pair.clone())));
        for (p, q) in plain.iter().zip(&mirror) {
            assert_eq!(p.is_some(), q.is_some());
            let (Some(p), Some(q)) = (p, q) else { continue };
            assert_eq!(p.len, q.len);
            let depths = |m: &Manifold| { let mut d: Vec<u32> = m.points[..usize::from(m.len)].iter().map(|p| p.depth.to_bits()).collect(); d.sort(); d };
            assert_eq!(depths(p), depths(q));
        }
    }
}

#[test]
fn nextgen_unit_race_edge_winner_is_one_point_uphill_on_the_plus_z_side() {
    // Slope26.2_41D: the box's x edge beats the ramp's top face by one float32 step (1.67e-6 against 1.67e-6 + 1 ulp).
    // Studio keeps one point, turning the box about its x and z as a point 7 studs uphill of its centre on its +z side
    // would: the midpoint of the box's +x, +z corner (local x 50) and the ramp's +x end (60), with the ramp as A (r-engine's
    // pair order there). With the box as A the winner is the box's z edge against the ramp's x edge, whose clamped
    // midpoint is (2, -1, 4) from the box's centre: turns of 1:2 about z and x, where Studio's are 3.7:1.
    let pair = ramp_pair(0.897_258_4, 0.441_505_85, 656.0, Vec3::new(2.0, 1.0, 2.0), [42.185_394, 22.986_797]);
    let (_, ramp, _, cube) = pair.clone();
    for (order, (m, point)) in nextgen_both(&pair).into_iter().zip([Vec3::new(7.0, -1.0, 2.0), Vec3::new(2.0, -1.0, 4.0)]).enumerate() {
        let m = m.expect("the race admits the pair");
        assert_eq!(m.len, 1);
        assert!(m.points[0].depth > 0.0 && m.points[0].depth < 1e-5, "{}", m.points[0].depth);
        let local = ramp.rot.transpose() * (m.points[0].pos - cube.pos);
        assert!((local - point).abs().max_element() < 1e-3, "order {order}: {local:?}");
    }
}

#[test]
fn nextgen_unit_race_admits_only_a_pair_out_of_contact() {
    // The race is admission: the Slope26.2_41D pair holding contacts from the last step keeps its own reading (no
    // one-point edge contact), in either order, where the same pair out of contact gets the race's one point.
    let (ramp_shape, ramp, cube_shape, cube) = ramp_pair(0.897_258_4, 0.441_505_85, 656.0, Vec3::new(2.0, 1.0, 2.0), [42.185_394, 22.986_797]);
    for (a, pa, b, pb) in [(&ramp_shape, &ramp, &cube_shape, &cube), (&cube_shape, &cube, &ramp_shape, &ramp)] {
        let (mut fresh, mut held) = (Manifold::default(), Manifold::default());
        assert!(collide_nextgen_with(a, pa, b, pb, 0.0, false, &mut fresh));
        assert_eq!(fresh.len, 1);
        let hit = collide_nextgen_with(a, pa, b, pb, 0.0, true, &mut held);
        assert!(!hit || held.len > 1, "held: {} points", held.len);
    }
}

#[test]
fn nextgen_unit_race_leaves_near_parallel_edges_to_the_pre_race_reading() {
    // measure-humanoid/drive-rebuild-probe: an R6 arm above and beside a leg of its rig, at the poses r-engine reads them at.
    // Their z edges are 5.95e-6 rad apart and read 5.4e-4 apart on that edge axis; every other axis overlaps by 2.25e-4
    // or more. The race leaves the pair to `boxes_with`, which holds it with four points, in either order.
    let arm = Pose {
        pos: Vec3::new(-142.805_1, 2.998_043, 31.499_311),
        rot: Mat3::from_cols_array(&[
            0.030_291_624, -0.002_608_832_7, 0.999_537_9, 8.000_828e-5, 0.999_996_6, 0.002_607_605_2, -0.999_541_3, 9.827_054e-7,
            0.030_291_734,
        ]),
    };
    let leg = Pose {
        pos: Vec3::new(-142.835_4, 0.999_856_35, 30.499_212),
        rot: Mat3::from_cols_array(&[
            0.030_297_635, -0.000_574_130_8, 0.999_540_9, 1.774_664_5e-5, 0.999_999_8, 0.000_573_856_47, -0.999_541_1, 3.520_035_5e-7,
            0.030_297_643,
        ]),
    };
    let pair = (block(0.5, 1.0, 0.5), arm, block(0.5, 1.0, 0.5), leg);
    let swapped = (pair.2.clone(), pair.3, pair.0.clone(), pair.1);
    for (m, old) in nextgen_both(&pair).into_iter().zip([before_race(&pair), before_race(&swapped)]) {
        let (m, old) = (m.expect("the pair touches"), old.expect("boxes_with reads the pair"));
        assert_eq!(m.len, 4);
        assert_eq!(m.len, old.len);
        assert!(m.points[..4].iter().any(|p| p.depth > 2e-4));
        for (p, q) in m.points[..4].iter().zip(&old.points) {
            assert_eq!((p.pos, p.depth.to_bits(), p.id), (q.pos, q.depth.to_bits(), q.id));
        }
    }
}

#[test]
fn nextgen_unit_race_leaves_axis_aligned_pairs_to_the_common_frame() {
    // Equal turns that are axis-aligned keep the common frame's reading bit for bit, touching or 2^-21 apart.
    for gap in [0.0, 4.768_371_6e-7, -4.768_371_6e-7] {
        let pair = (block(1.0, 0.5, 1.0), pose(Vec3::ZERO), block(0.5, 0.5, 0.5), pose(Vec3::new(0.25, 1.0 + gap, -0.25)));
        let (a, pa, b, pb) = &pair;
        let mut m = Manifold::default();
        let hit = collide_nextgen(a, pa, b, pb, 0.0, &mut m);
        let old = before_race(&pair);
        assert_eq!(hit, old.is_some());
        if let Some(old) = old {
            assert_eq!(m.len, old.len);
            for (p, q) in m.points[..usize::from(m.len)].iter().zip(&old.points) {
                assert_eq!((p.pos, p.depth.to_bits(), p.id), (q.pos, q.depth.to_bits(), q.id));
            }
        }
    }
}

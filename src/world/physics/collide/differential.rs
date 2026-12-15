//! Differential fuzzer: the live narrowphase against `reference` (the module before its fast paths), bit for bit.
//! Every output bit counts: hit flag, length, normal, each point's position, depth and feature id, signed zeros and NaN
//! payloads included, and a panic on one side only. A fast path that cannot give the reference's answer for an input
//! must hand that input to the reference algorithm. `NARROWPHASE_FUZZ_N` (cases), `_SEED`, `_THREADS` and `_CLASS`
//! (`clean`, `drift`, `adversarial`, comma separated) widen a run; CI runs the default seed.
use crate::world::physics::collide as live;
use super::reference as base;
use glam::{Mat3, Quat, Vec3};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

#[test]
fn old_box_edge_reclips_until_the_first_positive_gap() {
    // At PH19 the centered cube has sunk below the ledge. Both 0.749 takes still
    // support it. A downward velocity on PH20 makes it rebound, clearing the edge.
    for side in [-1.0, 1.0] {
        for reverse in [false, true] {
            let base_shape = live::Shape::Box { half: Vec3::new(20.0, 0.5, 20.0) };
            let cube = live::Shape::Box { half: Vec3::ONE };
            let ref_base = base::Shape::Box { half: Vec3::new(20.0, 0.5, 20.0) };
            let ref_cube = base::Shape::Box { half: Vec3::ONE };
            let mut cache = crate::world::physics::contact::Cache::default();
            let mut plain_hint = base::BoxEdge::default();
            let fixed = live::Pose { pos: Vec3::new(side * 21.0, -0.5, 0.0), rot: Mat3::IDENTITY };
            for (height, supported) in [(1.0, true), (0.996_095_6, true), (0.995_441_14, true),
                                       (1.004_349_5, false), (0.958_103_3, false)] {
                let moving = live::Pose { pos: Vec3::Y * height, rot: Mat3::IDENTITY };
                let (sa, pa, sb, pb, ra, rb) = if reverse {
                    (&cube, &moving, &base_shape, &fixed, &ref_cube, &ref_base)
                } else { (&base_shape, &fixed, &cube, &moving, &ref_base, &ref_cube) };
                let (ap, bp) = (base::Pose { pos: pa.pos, rot: pa.rot }, base::Pose { pos: pb.pos, rot: pb.rot });
                let mut m = live::Manifold::default();
                let mut r = base::Manifold::default();
                let hit = cache.nextgen_manifold(sa, pa, sb, pb, &mut m);
                let plain_hit = base::collide(ra, &ap, rb, &bp, 0.0, &mut r);
                assert_eq!(hit, plain_hit);
                if !hit {
                    assert!(height > 1.0);
                    plain_hint = Default::default();
                    cache.len = 0;
                    continue;
                }
                plain_hint.refresh(ra, &ap, rb, &bp, 0.05, &mut r);
                assert_eq!(Out::new(true, m.len, m.normal, m.points.iter().map(|p| (p.depth, p.pos, p.id))),
                           Out::new(true, r.len, r.normal, r.points.iter().map(|p| (p.depth, p.pos, p.id))));
                if supported {
                    assert_eq!(m.normal, if reverse { Vec3::NEG_Y } else { Vec3::Y });
                    assert_eq!(m.len, 2);
                    for p in &m.points[..2] {
                        assert_eq!((p.pos.x, p.pos.z.abs()), (side, 1.0));
                        assert!((p.depth - (1.0 - height)).abs() < 2e-6);
                    }
                } else {
                    assert_eq!(m.normal.y, 0.0);
                }
                cache.refresh(&m, pa, pb, 0.05);
            }
        }
    }
}

#[test]
fn tilted_cube_retains_the_finite_support_edge() {
    // At PH19 in the single-edge fixture, the cube's lowest corner hangs over the opening.
    let ledge = live::Shape::Box { half: Vec3::new(20.0, 0.5, 20.0) };
    let cube = live::Shape::Box { half: Vec3::ONE };
    let fixed = live::Pose { pos: Vec3::new(-21.0, -0.5, 0.0), rot: Mat3::IDENTITY };
    let poses = [
        live::Pose { pos: Vec3::Y, rot: Mat3::IDENTITY },
        live::Pose {
            pos: Vec3::new(0.0002484254, 0.99584717, -2.17409e-10),
            rot: Mat3::from_quat(Quat::from_xyzw(-1.23348e-10, -3.1253e-12, -0.0001244525, 1.0).normalize()),
        },
    ];
    for reverse in [false, true] {
        let mut cache = crate::world::physics::contact::Cache::default();
        for (i, moving) in poses.iter().enumerate() {
            let (a, pa, b, pb) = if reverse { (&cube, moving, &ledge, &fixed) } else { (&ledge, &fixed, &cube, moving) };
            let mut out = live::Manifold::default();
            assert!(cache.nextgen_manifold(a, pa, b, pb, &mut out));
            assert_eq!(out.len, 2);
            let up = if reverse { -out.normal.y } else { out.normal.y };
            assert!(up > 0.99999);
            for p in &out.points[..2] {
                assert!((p.pos.x + 1.0).abs() < 2e-6);
                assert!((p.pos.z.abs() - 1.0).abs() < 2e-6);
                let depth = if i == 0 { 0.0 } else { 0.0039038984 };
                assert!((p.depth - depth).abs() < 2e-6);
            }
            cache.refresh(&out, pa, pb, 0.05);
        }
    }
}


#[derive(Clone)]
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn f(&mut self) -> f32 {
        (self.next() >> 40) as f32 / 16_777_216.0
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, p: f32) -> bool {
        self.f() < p
    }
    fn logu(&mut self, lo: f32, hi: f32) -> f32 {
        (lo.ln() + (hi.ln() - lo.ln()) * self.f()).exp()
    }
    fn unit(&mut self) -> Vec3 {
        loop {
            let v = Vec3::new(self.range(-1.0, 1.0), self.range(-1.0, 1.0), self.range(-1.0, 1.0));
            let l = v.length_squared();
            if l > 1e-4 && l <= 1.0 {
                return v / l.sqrt();
            }
        }
    }
    fn sign(&mut self) -> f32 {
        if self.chance(0.5) { 1.0 } else { -1.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Ball,
    Box,
    Cyl,
    Wedge,
    Corner,
    Hull,
}

#[derive(Clone, Copy, Debug)]
struct Spec {
    kind: Kind,
    d: Vec3,
    hull: usize,
}

struct Hulls {
    base: Vec<Arc<base::Hull>>,
    live: Vec<Arc<live::Hull>>,
    extent: Vec<f32>,
}

fn shapes(s: &Spec, h: &Hulls, cooked: bool) -> (base::Shape, live::Shape) {
    let d = s.d;
    match s.kind {
        Kind::Ball => (base::Shape::Ball { r: d.x }, live::Shape::Ball { r: d.x }),
        Kind::Box => (base::Shape::Box { half: d }, live::Shape::Box { half: d }),
        Kind::Cyl => (base::Shape::Cylinder { r: d.y, half_len: d.x }, live::Shape::Cylinder { r: d.y, half_len: d.x }),
        Kind::Wedge => (base::Shape::Wedge { half: d }, live::Shape::Wedge { half: d }),
        Kind::Corner => (base::Shape::CornerWedge { half: d }, live::Shape::CornerWedge { half: d }),
        Kind::Hull if cooked && d.is_finite() && !d.cmplt(Vec3::ZERO).any() => (
            base::Shape::cooked_hull(h.base[s.hull].clone(), d).unwrap(),
            live::Shape::cooked_hull(h.live[s.hull].clone(), d).unwrap(),
        ),
        Kind::Hull => (
            base::Shape::Hull { hull: h.base[s.hull].clone(), scale: d },
            live::Shape::Hull { hull: h.live[s.hull].clone(), scale: d },
        ),
    }
}

fn extent(s: &Spec, h: &Hulls) -> f32 {
    let d = s.d.abs();
    let e = match s.kind {
        Kind::Ball => d.x,
        Kind::Cyl => (d.x * d.x + d.y * d.y).sqrt(),
        Kind::Hull => h.extent[s.hull] * d.max_element(),
        _ => d.length(),
    };
    if e.is_finite() && e > 0.0 { e } else { 1.0 }
}

/// Every bit the solver can read from a call.
#[derive(Clone, Debug, PartialEq)]
struct Out {
    hit: bool,
    len: u8,
    normal: [u32; 3],
    points: Vec<(u32, [u32; 3], u32)>,
}

impl Out {
    fn new(hit: bool, len: u8, normal: Vec3, points: impl Iterator<Item = (f32, Vec3, u32)>) -> Self {
        if !hit {
            return Self { hit, len, normal: [0; 3], points: Vec::new() };
        }
        let points = points.take(usize::from(len).min(4)).map(|(d, p, id)| (d.to_bits(), p.to_array().map(f32::to_bits), id)).collect();
        Self { hit, len, normal: normal.to_array().map(f32::to_bits), points }
    }
}

#[derive(Clone, Copy)]
struct Case {
    a: Spec,
    b: Spec,
    pa: (Vec3, Mat3),
    pb: (Vec3, Mat3),
    margin: f32,
}

fn describe(c: &Case) -> String {
    let bits = |v: &[f32]| v.iter().map(|x| format!("{:#010x}", x.to_bits())).collect::<Vec<_>>().join(",");
    format!(
        "A={:?} d={:?} [{}] hull#{} pos=[{}] rot=[{}]  B={:?} d={:?} [{}] hull#{} pos=[{}] rot=[{}]  margin={:#010x}",
        c.a.kind, c.a.d, bits(&c.a.d.to_array()), c.a.hull, bits(&c.pa.0.to_array()), bits(&c.pa.1.to_cols_array()),
        c.b.kind, c.b.d, bits(&c.b.d.to_array()), c.b.hull, bits(&c.pb.0.to_array()), bits(&c.pb.1.to_cols_array()),
        c.margin.to_bits()
    )
}

fn run_base(cooked: bool, c: &Case, h: &Hulls) -> Result<Out, ()> {
    let (sa, _) = shapes(&c.a, h, cooked);
    let (sb, _) = shapes(&c.b, h, cooked);
    let (pa, pb) = (base::Pose { pos: c.pa.0, rot: c.pa.1 }, base::Pose { pos: c.pb.0, rot: c.pb.1 });
    catch_unwind(AssertUnwindSafe(|| {
        let mut m = base::Manifold::default();
        let hit = base::collide(&sa, &pa, &sb, &pb, c.margin, &mut m);
        Out::new(hit, m.len, m.normal, m.points.iter().map(|p| (p.depth, p.pos, p.id)))
    }))
    .map_err(|_| ())
}

fn run_live(cooked: bool, c: &Case, h: &Hulls) -> Result<Out, ()> {
    let (_, sa) = shapes(&c.a, h, cooked);
    let (_, sb) = shapes(&c.b, h, cooked);
    let (pa, pb) = (live::Pose { pos: c.pa.0, rot: c.pa.1 }, live::Pose { pos: c.pb.0, rot: c.pb.1 });
    catch_unwind(AssertUnwindSafe(|| {
        let mut m = live::Manifold::default();
        let hit = live::collide(&sa, &pa, &sb, &pb, c.margin, &mut m);
        Out::new(hit, m.len, m.normal, m.points.iter().map(|p| (p.depth, p.pos, p.id)))
    }))
    .map_err(|_| ())
}

fn kind(r: &mut Rng) -> Kind {
    [Kind::Ball, Kind::Box, Kind::Box, Kind::Cyl, Kind::Cyl, Kind::Cyl, Kind::Wedge, Kind::Corner, Kind::Hull, Kind::Hull][r.below(10) as usize]
}

fn dims(r: &mut Rng, tags: &mut Vec<&'static str>) -> Vec3 {
    let mut d = Vec3::new(r.logu(0.05, 20.0), r.logu(0.05, 20.0), r.logu(0.05, 20.0));
    match r.below(20) {
        0..=11 => {}
        12..=13 => {
            let i = r.below(3) as usize;
            d[i] *= r.logu(1e-4, 1e-2);
            if r.chance(0.3) {
                d[(i + 1) % 3] *= r.logu(1e-4, 1e-2);
            }
        }
        14..=15 => {
            let i = r.below(3) as usize;
            d[i] *= r.logu(1e2, 1e4);
            if r.chance(0.3) {
                d[(i + 1) % 3] *= r.logu(1e2, 1e4);
            }
        }
        16 => {
            let s = [0.5f32, 1.0, 2.0, 0.25][r.below(4) as usize];
            d = Vec3::splat(s);
            if r.chance(0.5) {
                d.y = 2.0 * s;
            }
        }
        17 => d *= r.logu(1e-5, 1e-2),
        18 => d *= r.logu(1e2, 1e4),
        _ => {
            tags.push("adversarial");
            d[r.below(3) as usize] = [0.0f32, -0.0, -1.0, f32::NAN, f32::INFINITY, 1e-40, 1e-30, f32::MAX][r.below(8) as usize];
        }
    }
    d
}

fn random_rotation(r: &mut Rng) -> Mat3 {
    let q = Quat::from_xyzw(r.range(-1.0, 1.0), r.range(-1.0, 1.0), r.range(-1.0, 1.0), r.range(-1.0, 1.0));
    Mat3::from_quat(if q.length_squared() < 1e-6 { Quat::IDENTITY } else { q.normalize() })
}

fn rotation(r: &mut Rng, tags: &mut Vec<&'static str>) -> Mat3 {
    use std::f32::consts::FRAC_PI_2;
    match r.below(21) {
        0..=5 => random_rotation(r),
        6..=7 => Mat3::IDENTITY,
        8..=9 => {
            Mat3::from_rotation_x(FRAC_PI_2 * r.below(4) as f32)
                * Mat3::from_rotation_y(FRAC_PI_2 * r.below(4) as f32)
                * Mat3::from_rotation_z(FRAC_PI_2 * r.below(4) as f32)
        }
        10 => {
            let p = [[0usize, 1, 2], [1, 2, 0], [2, 0, 1], [0, 2, 1], [1, 0, 2], [2, 1, 0]][r.below(6) as usize];
            let mut cols = [Vec3::ZERO; 3];
            for (i, &j) in p.iter().enumerate() {
                cols[i] = Vec3::AXES[j] * r.sign();
            }
            if Mat3::from_cols(cols[0], cols[1], cols[2]).determinant() < 0.0 {
                cols[2] = -cols[2];
            }
            Mat3::from_cols(cols[0], cols[1], cols[2])
        }
        11..=13 => {
            tags.push("drift");
            let base = if r.chance(0.5) { random_rotation(r) } else { Mat3::IDENTITY };
            let e = r.logu(1e-8, 1e-3);
            base + Mat3::from_cols(r.unit(), r.unit(), r.unit()) * e
        }
        14 => {
            tags.push("adversarial");
            random_rotation(r) * [0.5f32, 2.0, 1.0 + 1e-6, 1.0 - 1e-6, 1e-3, 1e3][r.below(6) as usize]
        }
        15..=16 => Mat3::from_axis_angle(r.unit(), r.logu(1e-9, 1e-1)),
        17 => {
            let mut a = Mat3::IDENTITY.to_cols_array();
            for i in [1usize, 2, 3, 5, 6, 7] {
                if r.chance(0.5) {
                    a[i] = -0.0;
                }
            }
            Mat3::from_cols_array(&a)
        }
        18 => {
            tags.push("adversarial");
            let mut a = random_rotation(r).to_cols_array();
            match r.below(4) {
                0 => a[r.below(9) as usize] = f32::NAN,
                1 => a[r.below(9) as usize] = f32::INFINITY,
                2 => {
                    for v in &mut a[6..9] {
                        *v = -*v;
                    }
                }
                _ => a = [0.0; 9],
            }
            Mat3::from_cols_array(&a)
        }
        19 => Mat3::from_rotation_y(r.range(-3.2, 3.2)),
        _ => Mat3::from_rotation_y(r.range(-3.2, 3.2)) * Mat3::from_rotation_x(FRAC_PI_2 * r.below(4) as f32),
    }
}

fn class(tags: &[&'static str]) -> &'static str {
    if tags.contains(&"adversarial") {
        "adversarial"
    } else if tags.contains(&"drift") {
        "drift"
    } else {
        "clean"
    }
}

fn case(r: &mut Rng, h: &Hulls, want: &[String]) -> (Case, &'static str) {
    loop {
        let mut tags = Vec::new();
        let c = case_once(r, h, &mut tags);
        let cls = class(&tags);
        if want.is_empty() || want.iter().any(|w| w == cls) {
            return (c, cls);
        }
    }
}

fn case_once(r: &mut Rng, h: &Hulls, tags: &mut Vec<&'static str>) -> Case {
    let mut a = Spec { kind: kind(r), d: Vec3::ONE, hull: r.below(h.base.len() as u64) as usize };
    let mut b = Spec { kind: kind(r), d: Vec3::ONE, hull: r.below(h.base.len() as u64) as usize };
    a.d = dims(r, tags);
    b.d = dims(r, tags);
    let ra = rotation(r, tags);
    let mut rb = rotation(r, tags);
    if r.chance(0.2) {
        // Near-parallel or anti-parallel to A: cylinder axes, stacked faces.
        rb = ra * Mat3::from_axis_angle(r.unit(), if r.chance(0.2) { 0.0 } else { r.logu(1e-9, 0.1) });
        if r.chance(0.3) {
            rb *= Mat3::from_axis_angle(Vec3::Y, std::f32::consts::PI);
        }
        if r.chance(0.2) {
            tags.push("drift");
            rb += Mat3::from_cols(r.unit(), r.unit(), r.unit()) * r.logu(1e-8, 1e-4);
        }
    }
    let mut pa = Vec3::new(r.range(-10.0, 10.0), r.range(-10.0, 10.0), r.range(-10.0, 10.0));
    match r.below(20) {
        0..=1 => pa += r.unit() * r.logu(1e3, 1e6),
        2 => {
            pa = pa.round();
            if r.chance(0.5) {
                pa.x = -0.0;
            }
        }
        3 => {
            tags.push("adversarial");
            pa[r.below(3) as usize] = [f32::NAN, f32::INFINITY, -f32::INFINITY, f32::MAX][r.below(4) as usize];
        }
        _ => {}
    }
    let dir = match r.below(10) {
        0..=4 => r.unit(),
        5..=7 => Vec3::AXES[r.below(3) as usize] * r.sign(),
        _ => {
            let c = ra.col(r.below(3) as usize);
            if c.is_finite() && c.length() > 1e-3 { c.normalize() * r.sign() } else { Vec3::Y }
        }
    };
    let span = extent(&a, h) + extent(&b, h);
    let pb = pa + dir * span * r.range(0.0, 1.25);
    let margin = match r.below(40) {
        0..=29 => 0.0,
        30..=35 => r.range(0.0, 0.2),
        36 => -0.0,
        _ => [-0.01f32, f32::NAN, f32::INFINITY, -f32::INFINITY][r.below(4) as usize],
    };
    if margin != 0.0 || margin.is_sign_negative() {
        tags.push("adversarial");
    }
    Case { a, b, pa: (pa, ra), pb: (pb, rb), margin }
}

#[derive(Default)]
struct Stats {
    total: u64,
    diffs: BTreeMap<String, (u64, Vec<String>)>,
}

impl Stats {
    fn check(&mut self, c: &Case, h: &Hulls, cls: &str) -> Result<Out, ()> {
        if matches!(c.a.kind, Kind::Hull) || matches!(c.b.kind, Kind::Hull) {
            let _ = self.compare(c, h, cls, true);
        }
        self.compare(c, h, cls, false)
    }

    fn compare(&mut self, c: &Case, h: &Hulls, cls: &str, cooked: bool) -> Result<Out, ()> {
        self.total += 1;
        let expected = run_base(cooked, c, h);
        let got = run_live(cooked, c, h);
        let key = match (&expected, &got) {
            (Ok(x), Ok(y)) if x == y => None,
            (Err(()), Err(())) => None,
            (Ok(_), Err(())) => Some("live panics"),
            (Err(()), Ok(_)) => Some("only the reference panics"),
            (Ok(x), Ok(y)) if x.hit != y.hit || x.len != y.len => Some("hit or length"),
            (Ok(x), Ok(y)) if x.points.iter().map(|p| p.2).ne(y.points.iter().map(|p| p.2)) => Some("feature id"),
            _ => Some("value bits"),
        };
        if let Some(key) = key {
            let surface = if cooked { "cooked" } else { "sharp" };
            let entry = self.diffs.entry(format!("{key} {cls} {surface} {:?}-{:?}", c.a.kind, c.b.kind)).or_default();
            entry.0 += 1;
            if entry.1.len() < 3 {
                entry.1.push(format!("{}\n      reference {:?}\n      live      {:?}", describe(c), expected, got));
            }
        }
        expected
    }

    fn merge(&mut self, other: Stats) {
        self.total += other.total;
        for (k, (n, examples)) in other.diffs {
            let entry = self.diffs.entry(k).or_default();
            entry.0 += n;
            entry.1.extend(examples.into_iter().take(3usize.saturating_sub(entry.1.len())));
        }
    }
}

fn small_motion(r: &mut Rng, p: (Vec3, Mat3), scale: f32) -> (Vec3, Mat3) {
    (p.0 + r.unit() * scale * r.logu(1e-7, 2e-2), p.1 * Mat3::from_axis_angle(r.unit(), r.logu(1e-7, 2e-2)))
}

fn worker(seed: u64, n: u64, h: &Hulls, want: &[String]) -> Stats {
    let mut r = Rng(seed);
    let mut st = Stats::default();
    while st.total < n {
        let (c, cls) = case(&mut r, h, want);
        let expected = st.check(&c, h, cls);
        // Find the reference's hit/miss boundary along the A->B line and probe a few ULPs around it.
        if r.chance(0.3) && matches!(&expected, Ok(o) if o.hit && o.len > 0) && c.pa.0.is_finite() && c.pb.0.is_finite() {
            let dir = c.pb.0 - c.pa.0;
            let dir = if dir.length() > 1e-6 { dir / dir.length() } else { Vec3::Y };
            let (mut lo, mut hi) = ((c.pb.0 - c.pa.0).length(), (extent(&c.a, h) + extent(&c.b, h)) * 2.0 + 1.0);
            let mut found = true;
            for _ in 0..48 {
                let mid = 0.5 * (lo + hi);
                if mid == lo || mid == hi {
                    break;
                }
                let mut t = c;
                t.pb.0 = c.pa.0 + dir * mid;
                match run_base(false, &t, h) {
                    Ok(o) if o.hit && o.len > 0 => lo = mid,
                    Ok(_) => hi = mid,
                    Err(()) => {
                        found = false;
                        break;
                    }
                }
            }
            if found {
                let at = c.pa.0 + dir * lo;
                for k in 0..10 {
                    let mut t = c;
                    let mut p = at;
                    if k > 0 {
                        let i = r.below(3) as usize;
                        for _ in 0..r.below(4) + 1 {
                            p[i] = if r.chance(0.5) { p[i].next_up() } else { p[i].next_down() };
                        }
                    }
                    t.pb.0 = p;
                    let _ = st.check(&t, h, cls);
                }
            }
        }
        // A short trajectory of small motions, as consecutive solver substeps see it.
        if r.chance(0.3) {
            let mut t = c;
            let scale = extent(&c.a, h) + extent(&c.b, h);
            for _ in 0..10 {
                t.pb = small_motion(&mut r, t.pb, scale);
                if r.chance(0.3) {
                    t.pa = small_motion(&mut r, t.pa, scale);
                }
                let _ = st.check(&t, h, cls);
            }
        }
    }
    st
}

fn hull_pool() -> Hulls {
    let mut r = Rng(0xC0FFEE);
    let mut clouds: Vec<Vec<Vec3>> = Vec::new();
    let corners = |h: Vec3| {
        (0..8).map(|i| Vec3::new(if i & 1 == 0 { -h.x } else { h.x }, if i & 2 == 0 { -h.y } else { h.y }, if i & 4 == 0 { -h.z } else { h.z })).collect::<Vec<_>>()
    };
    clouds.push(corners(Vec3::ONE));
    clouds.push(corners(Vec3::new(1.0, 0.01, 1.0)));
    clouds.push(vec![Vec3::new(1.0, 0.0, 0.0), Vec3::new(-0.5, 0.0, 0.8), Vec3::new(-0.5, 0.0, -0.8), Vec3::new(0.0, 1.2, 0.0)]);
    // A flat hexagon and a thin ridge.
    clouds.push((0..6).map(|i| {
        let t = i as f32 * std::f32::consts::TAU / 6.0;
        Vec3::new(t.cos(), 0.0, t.sin())
    }).collect());
    clouds.push(vec![Vec3::new(-1.0, 0.0, -0.02), Vec3::new(1.0, 0.0, -0.02), Vec3::new(-1.0, 0.0, 0.02), Vec3::new(1.0, 0.0, 0.02), Vec3::new(0.0, 0.6, 0.0)]);
    // Wheel-like prisms and a needle.
    for sides in [8usize, 16, 24, 48] {
        let mut v = Vec::new();
        for i in 0..sides {
            let t = i as f32 * std::f32::consts::TAU / sides as f32;
            v.push(Vec3::new(-0.3, t.cos(), t.sin()));
            v.push(Vec3::new(0.3, t.cos(), t.sin()));
        }
        clouds.push(v);
    }
    clouds.push(vec![Vec3::new(-5.0, 0.0, 0.0), Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.0, 0.05, 0.0), Vec3::new(0.0, 0.0, 0.05), Vec3::new(0.0, -0.03, -0.03)]);
    for _ in 0..20 {
        let n = 4 + r.below(36) as usize;
        let aniso = Vec3::new(r.logu(0.05, 3.0), r.logu(0.05, 3.0), r.logu(0.05, 3.0));
        clouds.push((0..n).map(|_| r.unit() * r.range(0.3, 1.0) * aniso).collect());
    }
    // A grid-quantized cloud with coplanar runs.
    clouds.push((0..30).map(|_| (r.unit() * 4.0).round() * 0.25).collect());
    let mut h = Hulls { base: Vec::new(), live: Vec::new(), extent: Vec::new() };
    for (i, v) in clouds.into_iter().enumerate() {
        match (base::Hull::from_points(&v), live::Hull::from_points(&v)) {
            (Some(b), Some(c)) => {
                // The live hull must hold the reference's topology and planes bit for bit.
                assert_eq!(b.vertices(), c.vertices(), "hull {i} vertices");
                assert!(!b.faces().is_empty() && b.faces().iter().eq(c.faces().iter()), "hull {i} faces");
                assert!(b.normals().iter().map(|n| n.to_array().map(f64::to_bits)).eq(c.normals().iter().map(|n| n.to_array().map(f64::to_bits))), "hull {i} normals");
                assert_eq!(b.edges(), c.edges(), "hull {i} edges");
                h.base.push(Arc::new(b));
                h.live.push(Arc::new(c));
                h.extent.push(v.iter().map(|p| p.length()).fold(0.0, f32::max));
            }
            (None, None) => {}
            (b, c) => panic!("hull {i}: reference builds {} and live builds {}", b.is_some(), c.is_some()),
        }
    }
    h
}

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

const FUZZ_THREAD: &str = "narrowphase-fuzz-";

/// Adversarial inputs can panic in either module (both sides are caught and compared). Silence only the fuzz threads'
/// panic messages; every other test's panics still reach the hook it had, concurrently or later.
fn quiet_fuzz_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !std::thread::current().name().is_some_and(|name| name.starts_with(FUZZ_THREAD)) {
                previous(info);
            }
        }));
    });
}

#[test]
fn narrowphase_matches_the_reference_bit_for_bit() {
    let n: u64 = env("NARROWPHASE_FUZZ_N", 240_000);
    let threads: u64 = env("NARROWPHASE_FUZZ_THREADS", 4);
    let seed: u64 = env("NARROWPHASE_FUZZ_SEED", 31);
    let want: Vec<String> = std::env::var("NARROWPHASE_FUZZ_CLASS").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    let hulls = hull_pool();
    quiet_fuzz_panics();
    let total = Mutex::new(Stats::default());
    let started = std::time::Instant::now();
    std::thread::scope(|s| {
        for t in 0..threads {
            let (hulls, total, want) = (&hulls, &total, &want);
            std::thread::Builder::new().name(format!("{FUZZ_THREAD}{t}")).spawn_scoped(s, move || {
                let st = worker(seed.wrapping_mul(1_000_003).wrapping_add(t), n / threads, hulls, want);
                total.lock().unwrap().merge(st);
            }).unwrap();
        }
    });
    let st = total.into_inner().unwrap();
    let differing: u64 = st.diffs.values().map(|d| d.0).sum();
    let mut report = format!("seed {seed}: {differing} of {} calls differ from the reference ({:.1} s)\n", st.total, started.elapsed().as_secs_f64());
    for (k, (count, examples)) in &st.diffs {
        report += &format!("== {k}: {count}\n");
        for e in examples {
            report += &format!("   - {e}\n");
        }
    }
    println!("{report}");
    if let Ok(path) = std::env::var("NARROWPHASE_FUZZ_OUT") {
        std::fs::write(path, &report).unwrap();
    }
    assert_eq!(differing, 0, "{report}");
}

/// Sizes that overflow f32 arithmetic once squared pass `contacts::valid` and must return like the reference.
#[test]
fn overflowing_sizes_return_like_the_reference() {
    let rot = Mat3::from_cols_array(&[0.32722324, -0.86111677, 0.38910547, -0.56135356, -0.5083854, -0.6530135, 0.76013637, -0.00474447, -0.64974654]);
    let pa = Vec3::new(f32::from_bits(0xc441_8bd5), f32::from_bits(0x431d_2377), f32::from_bits(0x441e_ce2b));
    let pb = Vec3::new(f32::from_bits(0xc441_f99f), f32::from_bits(0x431d_2377), f32::from_bits(0x441e_ce2b));
    let hulls = hull_pool();
    let spec = |kind, d| Spec { kind, d, hull: 0 };
    for (a, b) in [
        (spec(Kind::Box, Vec3::new(1.3322062, f32::MAX, 7.485227)), spec(Kind::Cyl, Vec3::new(f32::MAX, 5.6227207, 0.0))),
        (spec(Kind::Cyl, Vec3::new(f32::MAX, f32::MAX, 0.0)), spec(Kind::Box, Vec3::splat(f32::MAX))),
        (spec(Kind::Cyl, Vec3::new(f32::MAX, 1.0, 0.0)), spec(Kind::Cyl, Vec3::new(1.0, f32::MAX, 0.0))),
        (spec(Kind::Box, Vec3::new(f32::MAX, 1.0, 1.0)), spec(Kind::Box, Vec3::new(1.0, 1.0, f32::MAX))),
        (spec(Kind::Hull, Vec3::splat(f32::MAX)), spec(Kind::Cyl, Vec3::new(2.0, f32::MAX, 0.0))),
    ] {
        for (ra, rb) in [(rot, Mat3::IDENTITY), (Mat3::IDENTITY, rot), (Mat3::IDENTITY, Mat3::IDENTITY)] {
            let c = Case { a, b, pa: (pa, ra), pb: (pb, rb), margin: 0.0 };
            let (expected, got) = (run_base(false, &c, &hulls), run_live(false, &c, &hulls));
            assert!(got.is_ok(), "live panics: {}", describe(&c));
            assert_eq!(expected, got, "{}", describe(&c));
        }
    }
}

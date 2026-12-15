//! Aerodynamics: Workspace.FluidForces = Experimental, BasePart.EnableFluidForces, Workspace.AirDensity and GlobalWind.
//!
//! Measured in Studio 0.749 (NextGen) with FluidForceSensor:EvaluateAsync sweeps and stepped truth scenes
//! (results/AERO-O.md, spec/aerodynamics.md):
//! - Each face of a box takes a force along its inward normal at sample points: f = ρ·|u|²·w·C(s), with u the
//!   point's velocity through the air, s = u·n/|u|, only where u·n > 0. A *plate* (smallest dimension at most 0.2 of
//!   the middle one) uses a measured lift curve C(s); any other box C(s) = s. Dimensions below 0.05 count as 0.05.
//! - Each face is split along one diagonal, fixed per face (+x, -x, +y, -y, +z, -z take split 0, 1, 0, 1, 1, 0). Faces
//!   normal to the part's unique smallest dimension sample Strang's 3-point rule on both triangles, every other face
//!   the triangle centroids.
//! - Studio averages two passes: this mesh at the body's spin, and the mesh with every diagonal swapped at the
//!   opposite spin (its torque negated). So the force is even and the torque odd in the spin, except for the small
//!   chiral part the single diagonals leave (a torque about the flow axis from partly windward faces).
//! - A ball takes an isotropic drag K·ρ·d²·|v|·v plus a spin term, fitted (its mesh is not known yet).
//! - Air density falls with height: AirDensity·exp(-y·ln 20/100000) above 0. Every fluid-forced part has buoyancy -ρ·V·g.
//! - The force is implicit: each solver step uses the velocity at the step's end.

use glam::{Mat3, Vec3};

/// Lift curve knots C(s) at s = 0, 0.1, ..., 1 and the cubic spline's second derivatives (natural at 0, slope 1.303867 at 1).
const PLATE_C: [f32; 11] = [0.0, 0.31065866, 0.6118092, 0.8704122, 0.8296747, 0.74952245, 0.72050756, 0.7369189, 0.79280335, 0.8822043, 1.0];
const PLATE_M: [f32; 11] = [0.0, -2.9948394, 6.274499, -47.631718, 4.6481566, 5.3901787, 4.4735627, 3.9713147, 3.3250332, 2.8384411, 2.3580763];
/// Ball drag: F = -ρ·(BALL_DRAG·d²·|v| + BALL_SPIN_DRAG·d³·|ω|)·v; spin-down T = -ρ·(BALL_SPIN·d⁵·|ω| + BALL_SPIN_FLOW·d⁴·|v|)·ω.
const BALL_DRAG: f32 = 0.515135;
const BALL_SPIN_DRAG: f32 = 0.20754;
const BALL_SPIN: f32 = 2.48257e-4;
const BALL_SPIN_FLOW: f32 = 5.6045e-4;
const MIN_SIZE: f32 = 0.05;

fn plate_c(s: f32) -> f32 {
    let s = s.clamp(0.0, 1.0);
    let k = ((s * 10.0) as usize).min(9);
    let (a, c) = ((k as f32 + 1.0) * 0.1 - s, s - k as f32 * 0.1);
    let (a, c) = (a * 10.0, c * 10.0);
    a * PLATE_C[k] + c * PLATE_C[k + 1] + ((a * a * a - a) * PLATE_M[k] + (c * c * c - c) * PLATE_M[k + 1]) * (0.01 / 6.0)
}

#[derive(Clone, Copy, Debug)]
struct Sample { p: Vec3, n: Vec3, w: f32, plate: bool, tri: u8 }

#[derive(Clone, Copy, Debug)]
struct Ball { centre: Vec3, d: f32 }

/// One box part: its centre (body frame) and its face samples relative to that centre, for both passes; its box (for
/// shielding) and the shield factor of each face triangle (face * 2 + triangle), 1 when nothing blocks it.
#[derive(Clone, Debug, Default)]
struct Faces { centre: Vec3, samples: Vec<Sample>, mirror: Vec<Sample>, rot: Mat3, half: Vec3, shield: [f32; 12] }

/// A body's aerodynamic surface in its own frame (relative to its centre of mass, as installed).
#[derive(Clone, Debug, Default)]
pub struct AeroBody {
    parts: Vec<Faces>,
    balls: Vec<Ball>,
    /// Whether any face triangle is shielded (`finish`).
    shielded: bool,
    /// Buoyancy: total displaced volume and its first moment about the centre of mass.
    volume: f32,
    moment: Vec3,
}

/// Air for one frame: density at height 0 and the wind.
#[derive(Clone, Copy, Debug)]
pub struct Air { pub density: f32, pub wind: Vec3 }

impl Air {
    pub fn density_at(&self, y: f32) -> f32 {
        if y > 0.0 { self.density * (-y * (20.0f32.ln() / 100000.0)).exp() } else { self.density }
    }

    /// GlobalWind at height `y` (the body's centre of mass). Studio scales the horizontal part by
    /// ((y + 7.68e-5)/5)^(ln 3/ln 200): 1x at y = 5, 3x from y = 1000 up, nothing below y = -7.68e-5. The vertical part is
    /// never scaled. (Stepped probes s16-s18, 1e-6.)
    pub fn wind_at(&self, y: f32) -> Vec3 {
        const OFFSET: f32 = 7.68e-5;
        let scale = ((y + OFFSET).max(0.0) / 5.0).powf(3.0f32.ln() / 200.0f32.ln()).min(3.0);
        Vec3::new(self.wind.x * scale, self.wind.y, self.wind.z * scale)
    }
}

/// Barycentric rules on a triangle: one centroid point, or Strang's three interior points.
const CENTROID: [[f32; 3]; 1] = [[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]];
const STRANG: [[f32; 3]; 3] = [[2.0 / 3.0, 1.0 / 6.0, 1.0 / 6.0], [1.0 / 6.0, 2.0 / 3.0, 1.0 / 6.0], [1.0 / 6.0, 1.0 / 6.0, 2.0 / 3.0]];
/// Diagonal split per face (+x, -x, +y, -y, +z, -z) of the first pass: 0 cuts corner (-,-) to (+,+) of the face's
/// (k+1, k+2) axes, 1 the other diagonal (s19/s20: the torque about the flow axis from partly windward faces).
const SPLITS: [usize; 6] = [0, 1, 0, 1, 1, 0];

/// Shielding inside an assembly (s30-s51, results/AERO-O.md): each face triangle of a fluid-forced box casts N rays
/// outward, and every ray that hits another fluid-forced box of the assembly takes 1/N of that triangle's force away (in
/// both passes: the second pass reads the opposite face's triangle, so parts behind a face shield it too).
/// N = min(64, ceil(30·P·A_face/(A_x + A_y + A_z))), P the assembly's fluid-forced parts. Ray k starts at barycentric
/// RAY_ORIGINS[k]/24 of the triangle's vertices in TRI_VERTS order (the centroids of its 8x8 sub-triangles, in Studio's
/// order) and points along Halton(2, 3) point (67·g + k) mod 512, g from RAY_GROUP: cos θ = 1 - RAY_CAP·RI2 from the
/// face normal, azimuth 2π·(turn + sign·RI3) in the face's (k+1, k+2) axes (RAY_FRAME). Measured on every face of a
/// 2-stud cube (s50-s52): the JS twin (tools/shieldmodel.mjs) matched all 135,366 scanned occluder positions.
const RAY_ORIGINS: [[u8; 3]; 64] = [
    [8, 8, 8], [16, 4, 4], [4, 16, 4], [4, 4, 16], [4, 10, 10], [20, 2, 2], [8, 14, 2], [8, 2, 14], [10, 4, 10], [14, 8, 2],
    [2, 20, 2], [2, 8, 14], [10, 10, 4], [14, 2, 8], [2, 14, 8], [2, 2, 20], [10, 7, 7], [14, 5, 5], [2, 17, 5], [2, 5, 17],
    [2, 11, 11], [22, 1, 1], [10, 13, 1], [10, 1, 13], [8, 5, 11], [16, 7, 1], [4, 19, 1], [4, 7, 13], [8, 11, 5], [16, 1, 7],
    [4, 13, 7], [4, 1, 19], [7, 10, 7], [17, 2, 5], [5, 14, 5], [5, 2, 17], [5, 8, 11], [19, 4, 1], [7, 16, 1], [7, 4, 13],
    [11, 2, 11], [13, 10, 1], [1, 22, 1], [1, 10, 13], [11, 8, 5], [13, 4, 7], [1, 16, 7], [1, 4, 19], [7, 7, 10], [17, 5, 2],
    [5, 17, 2], [5, 5, 14], [5, 11, 8], [19, 1, 4], [7, 13, 4], [7, 1, 16], [11, 5, 8], [13, 7, 4], [1, 19, 4],
    // The last five are measured as a set; their order is not known yet.
    [1, 1, 22], [1, 7, 16], [1, 13, 10], [13, 1, 10], [11, 11, 2],
];
/// Vertex order (corner indices) of each face's two triangles, faces in this file's order, triangles as in `add_box`.
const TRI_VERTS: [[[usize; 3]; 2]; 6] =
    [[[0, 1, 2], [3, 0, 2]], [[3, 2, 1], [0, 3, 1]], [[0, 1, 2], [3, 0, 2]], [[2, 1, 3], [1, 0, 3]], [[1, 2, 3], [0, 1, 3]], [[1, 0, 2], [0, 3, 2]]];
/// Azimuth (turn, sign) of the rays per face.
const RAY_FRAME: [(f32, f32); 6] = [(0.5, -1.0), (0.0, 1.0), (0.25, -1.0), (0.25, -1.0), (0.0, -1.0), (0.0, 1.0)];
/// Halton group g of each triangle: 2·NormalId + triangle, with the two triangles of -y and -z the other way round.
const RAY_GROUP: [[usize; 2]; 6] = [[0, 1], [6, 7], [2, 3], [9, 8], [4, 5], [11, 10]];
/// The smallest ray budget of a part (see `AeroBody::finish`): a cube's triangles then cast 5 rays; any value in
/// (12, 15] does.
const RAY_PART_MIN: f32 = 15.0;
/// The Halton index wraps at 512 (-y and -z read 67·g mod 512).
const RAY_WRAP: usize = 512;
/// 1 - cos 75°: the rays fill a 75° cone around the normal, uniform in solid angle.
const RAY_CAP: f32 = 0.741_181;
const RAY_STRIDE: usize = 67;

impl AeroBody {
    pub fn is_empty(&self) -> bool { self.parts.is_empty() && self.balls.is_empty() && self.volume == 0.0 }

    /// Add a box part at `pos`/`rot` (body frame) with half extents `half`.
    pub fn add_box(&mut self, pos: Vec3, rot: Mat3, half: Vec3, forces: bool, volume_scale: f32) {
        let size = (half * 2.0).max(Vec3::splat(MIN_SIZE));
        let h = size * 0.5;
        // (plate-glide PlateOff: a part with EnableFluidForces off falls at exactly 196.2, no buoyancy either)
        if !forces { return; }
        self.add_volume(pos, size.x * size.y * size.z * volume_scale);
        let dims = size.to_array();
        let mut sorted = dims;
        sorted.sort_by(f32::total_cmp);
        let plate = sorted[0] <= 0.2 * sorted[1];
        let least = sorted[0];
        let unique = dims.iter().filter(|&&d| d == least).count() == 1;
        let corners = [[-1.0f32, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        let triangles = [[[0, 1, 2], [0, 2, 3]], [[1, 2, 3], [1, 3, 0]]];
        let mut part = Faces { centre: pos, rot, half: h, shield: [1.0; 12], ..Faces::default() };
        for k in 0..3 {
            let (i, j) = ((k + 1) % 3, (k + 2) % 3);
            let rule: &[[f32; 3]] = if unique && dims[k] == least { &STRANG } else { &CENTROID };
            let area = size[i] * size[j];
            let w = area / (2.0 * rule.len() as f32);
            for (face, sign) in [(2 * k, 1.0f32), (2 * k + 1, -1.0)] {
                let mut n = Vec3::ZERO;
                n[k] = sign;
                for (pass, split) in [SPLITS[face], 1 - SPLITS[face]].into_iter().enumerate() {
                    // The second pass is the opposite face's triangle seen from behind: it takes that triangle's shield.
                    let owner = if pass == 0 { face } else { face ^ 1 };
                    for (t, tri) in triangles[split].into_iter().enumerate() {
                        for bary in rule {
                            let mut local = Vec3::ZERO;
                            local[k] = sign * h[k];
                            local[i] = tri.iter().zip(bary).map(|(&c, &l)| l * corners[c][0]).sum::<f32>() * h[i];
                            local[j] = tri.iter().zip(bary).map(|(&c, &l)| l * corners[c][1]).sum::<f32>() * h[j];
                            let sample = Sample { p: rot * local, n: rot * n, w, plate, tri: (owner * 2 + t) as u8 };
                            if pass == 0 { part.samples.push(sample) } else { part.mirror.push(sample) }
                        }
                    }
                }
            }
        }
        self.parts.push(part);
    }

    /// Shield the boxes against each other once every part is added (R_ENGINE_AERO_SHIELD=0 leaves them unshielded).
    /// Balls count in P but neither cast nor block rays (not measured yet).
    pub fn finish(&mut self) {
        if self.parts.len() < 2 || !shield_enabled() { return; }
        let count = (self.parts.len() + self.balls.len()) as f32;
        let boxes: Vec<(Vec3, Mat3, Vec3)> = self.parts.iter().map(|p| (p.centre, p.rot, p.half)).collect();
        let corners = [[-1.0f32, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        // The assembly casts 30 rays per part, shared by area (one face of each axis per box): Studio 0.749 casts 29,
        // 36, 43, 48 and 54 rays per triangle from a 2-stud cube welded to 1-5 half-stud cubes and an occluder, 28 from
        // each big face of two welded 4x0.2x4 plates and 2 from their edges (shield-tee's touching edge reads 3 of 4
        // rays blocked at a 0.5 gap). A part keeps a budget of at least RAY_PART_MIN: a 0.05 cube welded to a 2-stud
        // cube casts 5 per triangle (4 of its back face's 10 hit the cube; its area share alone gives 1).
        let total: f32 = self.parts.iter().map(|p| { let h = p.half; 4.0 * (h.y * h.z + h.z * h.x + h.x * h.y) }).sum();
        for (me, part) in self.parts.iter_mut().enumerate() {
            let h = part.half;
            let areas = [4.0 * h.y * h.z, 4.0 * h.z * h.x, 4.0 * h.x * h.y];
            let own = areas[0] + areas[1] + areas[2];
            let shared = 30.0 * count * own / total >= RAY_PART_MIN;
            for face in 0..6 {
                let (k, sign) = (face / 2, if face % 2 == 0 { 1.0f32 } else { -1.0 });
                let (i, j) = ((k + 1) % 3, (k + 2) % 3);
                let share = if shared { 30.0 * count * areas[k] / total } else { RAY_PART_MIN * areas[k] / own };
                let rays = (share.ceil() as usize).clamp(1, RAY_ORIGINS.len());
                let (turn, turn_sign) = RAY_FRAME[face];
                for (t, verts) in TRI_VERTS[face].iter().enumerate() {
                    let mut blocked = 0;
                    for (r, bary) in RAY_ORIGINS[..rays].iter().enumerate() {
                        let mut local = Vec3::ZERO;
                        local[k] = sign * h[k];
                        for (&c, &l) in verts.iter().zip(bary) {
                            local[i] += f32::from(l) / 24.0 * corners[c][0] * h[i];
                            local[j] += f32::from(l) / 24.0 * corners[c][1] * h[j];
                        }
                        let index = ((RAY_STRIDE * RAY_GROUP[face][t] + r) % RAY_WRAP) as u32;
                        let cos = 1.0 - RAY_CAP * radical_inverse(index, 2);
                        let sin = (1.0 - cos * cos).max(0.0).sqrt();
                        let azimuth = std::f32::consts::TAU * (turn + turn_sign * radical_inverse(index, 3));
                        let mut dir = Vec3::ZERO;
                        dir[k] = sign * cos;
                        dir[i] = sin * azimuth.cos();
                        dir[j] = sin * azimuth.sin();
                        let (origin, dir) = (part.centre + part.rot * local, part.rot * dir);
                        if boxes.iter().enumerate().any(|(other, &(c, rot, half))| other != me && ray_hits_box(origin, dir, c, rot, half)) {
                            blocked += 1;
                        }
                    }
                    part.shield[face * 2 + t] = 1.0 - blocked as f32 / rays as f32;
                    self.shielded |= blocked > 0;
                }
            }
        }
    }

    pub fn add_ball(&mut self, pos: Vec3, diameter: f32, forces: bool) {
        let d = diameter.max(MIN_SIZE);
        if !forces { return; }
        self.add_volume(pos, std::f32::consts::PI / 6.0 * d * d * d);
        self.balls.push(Ball { centre: pos, d });
    }

    fn add_volume(&mut self, pos: Vec3, volume: f32) {
        self.volume += volume;
        self.moment += pos * volume;
    }

    /// Force and torque (about the centre of mass) in the world frame, for a body turned by `rot` from its installed
    /// frame, moving at `v` and spinning at `w` (world), in air `air` with density `rho` here.
    pub fn evaluate(&self, rot: Mat3, v: Vec3, w: Vec3, wind: Vec3, rho: f32) -> (Vec3, Vec3) {
        self.evaluate_with(rot, v, w, wind, rho, true)
    }

    /// The same without shielding.
    pub fn evaluate_unshielded(&self, rot: Mat3, v: Vec3, w: Vec3, wind: Vec3, rho: f32) -> (Vec3, Vec3) {
        self.evaluate_with(rot, v, w, wind, rho, false)
    }

    pub fn is_shielded(&self) -> bool { self.shielded }

    /// The force and torque the shielding takes away (shielded minus unshielded).
    pub fn shield_loss(&self, rot: Mat3, v: Vec3, w: Vec3, wind: Vec3, rho: f32) -> (Vec3, Vec3) {
        let (f, t) = self.evaluate_with(rot, v, w, wind, rho, true);
        let (f0, t0) = self.evaluate_with(rot, v, w, wind, rho, false);
        (f - f0, t - t0)
    }

    fn evaluate_with(&self, rot: Mat3, v: Vec3, w: Vec3, wind: Vec3, rho: f32, shielded: bool) -> (Vec3, Vec3) {
        const OPEN: [f32; 12] = [1.0; 12];
        let back = rot.transpose();
        let v = back * (v - wind);
        let w = back * w;
        let (mut force, mut torque) = (Vec3::ZERO, Vec3::ZERO);
        for part in &self.parts {
            // Each part as EvaluateAsync sees it: its own velocity, the two passes about its own centre.
            let at = v + w.cross(part.centre);
            let shield = if shielded { &part.shield } else { &OPEN };
            let (first, first_torque) = faces(&part.samples, shield, at, w, rho);
            let (second, second_torque) = faces(&part.mirror, shield, at, -w, rho);
            let f = (first + second) * 0.5;
            force += f;
            torque += (first_torque - second_torque) * 0.5 + part.centre.cross(f);
        }
        for ball in &self.balls {
            let u = v + w.cross(ball.centre);
            let (d, spin) = (ball.d, w.length());
            let f = u * -(rho * (BALL_DRAG * d * d * u.length() + BALL_SPIN_DRAG * d * d * d * spin));
            force += f;
            torque += ball.centre.cross(f) + w * -(rho * (BALL_SPIN * d.powi(5) * spin + BALL_SPIN_FLOW * d.powi(4) * u.length()));
        }
        (rot * force, rot * torque)
    }

    /// Buoyancy force and torque (world) under gravity `g` for a body turned by `rot`.
    pub fn buoyancy(&self, rot: Mat3, g: Vec3, rho: f32) -> (Vec3, Vec3) {
        if self.volume == 0.0 { return (Vec3::ZERO, Vec3::ZERO); }
        let force = g * -(rho * self.volume);
        let arm = rot * (self.moment / self.volume);
        (force, arm.cross(force))
    }
}

fn radical_inverse(mut i: u32, base: u32) -> f32 {
    let (mut f, mut r) = (1.0f64, 0.0f64);
    while i > 0 {
        f /= f64::from(base);
        r += f * f64::from(i % base);
        i /= base;
    }
    r as f32
}

/// Whether the ray from `origin` along `dir` meets the box at `centre`/`rot` with half extents `half` (ahead of the origin).
fn ray_hits_box(origin: Vec3, dir: Vec3, centre: Vec3, rot: Mat3, half: Vec3) -> bool {
    let back = rot.transpose();
    let (o, d) = (back * (origin - centre), back * dir);
    let (mut near, mut far) = (0.0f32, f32::INFINITY);
    for a in 0..3 {
        if d[a].abs() < 1e-12 {
            if o[a].abs() > half[a] { return false; }
            continue;
        }
        let (t0, t1) = ((-half[a] - o[a]) / d[a], (half[a] - o[a]) / d[a]);
        near = near.max(t0.min(t1));
        far = far.min(t0.max(t1));
        if near > far { return false; }
    }
    true
}

/// Force and torque of one pass over the face samples (body frame).
fn faces(samples: &[Sample], shield: &[f32; 12], v: Vec3, w: Vec3, rho: f32) -> (Vec3, Vec3) {
    let (mut force, mut torque) = (Vec3::ZERO, Vec3::ZERO);
    for s in samples {
        let u = v + w.cross(s.p);
        let un = u.dot(s.n);
        if un <= 0.0 { continue; }
        let u2 = u.length_squared();
        let speed = u2.sqrt();
        let c = if s.plate { plate_c(un / speed) } else { (un / speed).min(1.0) };
        let f = s.n * (-(rho * u2 * s.w * c * shield[s.tri as usize]));
        force += f;
        torque += s.p.cross(f);
    }
    (force, torque)
}

/// What one free-flight step needs to add the aerodynamic force.
#[derive(Clone, Copy)]
pub struct Flight<'a> {
    pub body: &'a AeroBody,
    pub air: Air,
    /// World rotation and centre of mass of the body when the flight started.
    pub start_rot: Mat3,
    pub start_centre: Vec3,
    pub mass: f32,
    /// Whether the body's shielding acts this frame: not in its first frame (Studio 0.749 fluid-probe/stack-fast, a
    /// welded stack launched at 30 stud/s: no shielding in frame 1, full from frame 2).
    pub shield: bool,
}

pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AERO, &ON, |value| value != Some("0"))
}

/// Stepped Studio takes the shielded part of the force at the step's starting state, not implicitly at its end
/// (shield-stack-1 dropped from rest: the pair's drag ratio is 1.00 at frame 1 and reaches the ray model's 0.70 only as
/// the speed grows; stack-fast: 0.72 from frame 2). R_ENGINE_AERO_SHIELD_LAG=0 takes it implicitly with the rest.
pub fn shield_lag_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AERO_SHIELD_LAG, &ON, |value| value != Some("0"))
}

/// Boxes of one assembly shield each other (`AeroBody::finish`); R_ENGINE_AERO_SHIELD=0 turns that off.
pub fn shield_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AERO_SHIELD, &ON, |value| value != Some("0"))
}

/// A fluid-forced NextGen body with unequal inertia turns by the implicit trapezoid at its world momentum (gravity.rs);
/// R_ENGINE_AERO_TRAPEZOID=0 carries its angular velocity instead, as before.
pub fn trapezoid_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AERO_TRAPEZOID, &ON, |value| value != Some("0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plate_curve_hits_its_knots() {
        for (k, &c) in PLATE_C.iter().enumerate() {
            assert!((plate_c(k as f32 * 0.1) - c).abs() < 2e-6, "knot {k}");
        }
    }

    #[test]
    fn face_on_plate_and_cube_drag() {
        // Studio: a 4x0.2x4 plate face-on at 10 stud/s takes ρ·v²·16; a 4-stud cube at any heading ρ·|v|·16·v.
        let mut plate = AeroBody::default();
        plate.add_box(Vec3::ZERO, Mat3::IDENTITY, Vec3::new(2.0, 0.1, 2.0), true, 1.0);
        let (f, _) = plate.evaluate(Mat3::IDENTITY, Vec3::new(0.0, -10.0, 0.0), Vec3::ZERO, Vec3::ZERO, 0.0012);
        assert!((f.y - 0.0012 * 100.0 * 16.0).abs() < 1e-5, "{f}");
        let mut cube = AeroBody::default();
        cube.add_box(Vec3::ZERO, Mat3::IDENTITY, Vec3::splat(2.0), true, 1.0);
        let v = Vec3::new(3.0, -4.0, 5.0);
        let (f, _) = cube.evaluate(Mat3::IDENTITY, v, Vec3::ZERO, Vec3::ZERO, 0.0012);
        let expect = v * -(0.0012 * v.length() * 16.0);
        assert!((f - expect).length() < 1e-4, "{f} {expect}");
    }

    #[test]
    fn partly_windward_faces_match_studio() {
        // Studio 0.749 (s19 c4-v30-wy5, in density units): a 4-stud cube at (30, 0, 0) spinning (0, 5, 0) feels
        // F (-15355.9, 0, 0) and T (353.2, -3209.9, 0): no side force, a torque about the flow axis.
        let mut cube = AeroBody::default();
        cube.add_box(Vec3::ZERO, Mat3::IDENTITY, Vec3::splat(2.0), true, 1.0);
        let (f, t) = cube.evaluate(Mat3::IDENTITY, Vec3::new(30.0, 0.0, 0.0), Vec3::new(0.0, 5.0, 0.0), Vec3::ZERO, 1.0);
        assert!((f - Vec3::new(-15355.9, 0.0, 0.0)).length() < 0.5, "{f}");
        assert!((t - Vec3::new(353.2, -3209.9, 0.0)).length() < 1.0, "{t}");
        // With the flow oblique (s20 c4-va-wy): F (-16027.4, 0, -5174.4), T (298.6, -3409.4, 17.9).
        let (f, t) = cube.evaluate(Mat3::IDENTITY, Vec3::new(30.0, 0.0, 10.0), Vec3::new(0.0, 5.0, 0.0), Vec3::ZERO, 1.0);
        assert!((f - Vec3::new(-16027.4, 0.0, -5174.4)).length() < 1.0, "{f}");
        assert!((t - Vec3::new(298.6, -3409.4, 17.9)).length() < 1.0, "{t}");
    }

    #[test]
    fn wind_grows_with_height() {
        // Studio 0.749, GlobalWind (0, 0, 20): a resting cube sees 2.0087 at y = 0, 20 at y = 5, 37.2221 at y = 100,
        // 60 from y = 1000 up and nothing at y = -0.001; GlobalWind (0, 20, 0) is 20 at every height.
        let air = Air { density: 0.0012, wind: Vec3::new(0.0, 0.0, 20.0) };
        for (y, z) in [(0.0, 2.0087), (5.0, 20.0), (100.0, 37.2221), (1000.0, 60.0), (5000.0, 60.0), (-0.001, 0.0)] {
            assert!((air.wind_at(y).z - z).abs() < 2e-4, "y {y}: {}", air.wind_at(y));
        }
        let up = Air { density: 0.0012, wind: Vec3::new(0.0, 20.0, 0.0) };
        assert_eq!(up.wind_at(-10.0), up.wind);
        assert_eq!(up.wind_at(1000.0), up.wind);
    }

    #[test]
    fn spinning_cube_matches_studio() {
        // Studio 0.749: a 4-stud cube spun at 10 rad/s about y reads T_y = -29.983079·ρ·100 (s12 w1-k10 / w4).
        let mut cube = AeroBody::default();
        cube.add_box(Vec3::ZERO, Mat3::IDENTITY, Vec3::splat(2.0), true, 1.0);
        let (_, t) = cube.evaluate(Mat3::IDENTITY, Vec3::ZERO, Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO, 0.0012);
        assert!((t.y / (0.0012 * 100.0) + 29.98308).abs() < 1e-3, "{t}");
    }

    #[test]
    fn a_tumbling_rod_stays_on_its_spin_axis() {
        // fluid-forces/rod-spin: a 0.4x12x0.4 rod of density 0.1 thrown at 20 studs/s along x, spinning 10 rad/s about z,
        // stepped at 240 Hz. Carrying world momentum with an explicit turn blew its tiny long-axis inertia up to 850 rad/s
        // by frame 9. With the implicit trapezoid its out-of-plane spin follows Studio's: frame 12 reads
        // (-0.2225, -0.0898) rad/s about x and y, and the rod stays in its plane (vz 1e-4).
        use crate::world::gravity::{Body, FlightDrift, FlightRules, Input, SinglePartFlight, flight_steps};
        let size = Vec3::new(0.4, 12.0, 0.4);
        let mass = 0.1 * size.x * size.y * size.z;
        let inertia = Mat3::from_diagonal(Vec3::new(size.y * size.y + size.z * size.z, size.x * size.x + size.z * size.z,
            size.x * size.x + size.y * size.y) * (mass / 12.0));
        let mut rod = AeroBody::default();
        rod.add_box(Vec3::ZERO, Mat3::IDENTITY, size * 0.5, true, 1.0);
        let air = Air { density: 0.0012, wind: Vec3::ZERO };
        let (mut centre, mut rot) = (Vec3::new(0.0, 100.0, 0.0), Mat3::IDENTITY);
        let (mut linear, mut spin) = (Vec3::new(20.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 10.0));
        for _ in 0..12 {
            let flight = Flight { body: &rod, air, start_rot: rot, start_centre: centre, mass, shield: true };
            let body = Body { mass, centre, inertia: rot * inertia * rot.transpose() };
            let single = SinglePartFlight { centre, mass, isotropic: false, centred: true, frame: Some((rot, inertia)) };
            let mut ticks = std::iter::repeat_n(1.0f32 / 240.0, 4);
            let (motion, _, _) = flight_steps::<true>(Input { linear, spin, ..Input::default() }, Some(body), (|_, _| Vec3::new(0.0, -196.2, 0.0), |_, _, _| None),
                Some(single), &mut FlightDrift::default(), FlightRules { next_generation: true, aero: Some(flight),
                    centre: None,
                    root: None }, |_, _| ticks.next().map(|dt| (dt, 0.0)));
            centre += motion.moved;
            rot = motion.rotation.map(|(r, _)| r).unwrap_or(Mat3::from_quat(motion.turn) * rot);
            (linear, spin) = (motion.linear, motion.omega);
        }
        assert!((spin.truncate() - glam::Vec2::new(-0.2225, -0.0898)).length() < 0.02, "{spin}");
        assert!(linear.z.abs() < 1e-3, "{linear}");
    }

    fn pair(at: Vec3) -> AeroBody {
        // A 2-stud cube with a 0.02 cube (0.05, the minimum part size) welded at `at`, both fluid-forced.
        let mut body = AeroBody::default();
        body.add_box(Vec3::ZERO, Mat3::IDENTITY, Vec3::ONE, true, 1.0);
        body.add_box(at, Mat3::IDENTITY, Vec3::splat(0.01), true, 1.0);
        body.finish();
        body
    }

    #[test]
    fn rays_match_studio_scans() {
        // Studio 0.749 sweeps (s50 g10, s35 back): the small cube 0.11 in front of the cube's +x face or 0.04 behind its -x
        // face takes one of its triangle's 20 rays exactly where that ray passes, and none between rays. The JS twin of
        // this rule (tools/shieldmodel.mjs) matched all 29241 + 22801 cells of both sweeps.
        let one = |i: usize| -> [f32; 12] { std::array::from_fn(|k| if k == i { 0.95 } else { 1.0 }) };
        for (at, expect) in [(Vec3::new(1.11, -1.02, -0.86), one(1)), (Vec3::new(-1.04, -0.96, 0.04), one(3)), (Vec3::new(1.11, 0.0, 0.0), [1.0; 12])] {
            let got = pair(at).parts[0].shield;
            assert!(got.iter().zip(&expect).all(|(a, b)| (a - b).abs() < 1e-6), "{at}: {got:?}");
        }
    }

    #[test]
    fn shielded_pair_force_matches_studio() {
        // Studio (s50 g10a cell -51 -43, y = 50, moving at (30, 0, 0)): F.x = T0 + O0 - 1.010·T0/80, T0 = -4.313534 the
        // cube's own force and O0 = -0.002695959 the small cube's: one ray off the cube's +x face, and 4 of the 10 rays
        // of the small cube's back face run into the cube.
        let body = pair(Vec3::new(1.11, -1.02, -0.86));
        let rho = Air { density: 0.0012, wind: Vec3::ZERO }.density_at(50.0);
        let (f, _) = body.evaluate(Mat3::IDENTITY, Vec3::new(30.0, 0.0, 0.0), Vec3::ZERO, Vec3::ZERO, rho);
        let (t0, o0) = (-4.313534f32, -0.002695959f32);
        let studio = t0 + o0 - 1.010 * t0 / 80.0;
        assert!((f.x - studio).abs() < 1e-4, "{f} vs {studio}");
    }
}

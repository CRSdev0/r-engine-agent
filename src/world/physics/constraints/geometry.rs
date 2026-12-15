use glam::{Mat3, Quat, Vec3};
use super::super::{collide::Pose, rows::{BodyId, DistanceGeometry, Jacobian, Logged, Row, Step}};
use super::{Coordinate, Limits};

const FREE: [f32; 2] = [f32::NEG_INFINITY, f32::INFINITY];
// Studio 0.747: before contact, both garage rollers retained -0.0000326633
// studs/s under 3.27 studs/s of gravity per step. The centered prismatic
// pusher retained -0.00003266 to -0.00003290. The blocked universal X spin
// in joint-axes fell by a factor of about 1e-5 on each subsequent step.
const JOINT_COMPLIANCE: f32 = 1.0e-5;

// Studio 0.749, solver-probes/joint-rows: the three point rows share
// 250 * rows / trace(J M^-1 J^T). The alignment and each bounded actuator
// or stop have independent penalties and lagged impulses (spec §13.2).
const POINT: u16 = 0;
const ALIGNMENT: u16 = 1;
/// Roblox's Align2Axes hinge friction (DebugSimPrimalAlign2AxesDeactivateHingeFriction): see Pair::axial_friction.
const AXIAL_FRICTION: f32 = 0.02;
pub(crate) const AXIAL_FRICTION_BLOCK: u16 = 2 + Scalar::AxialFriction as u16;

/// A soft lock's spring-damper per unit of effective mass and its force or torque cap (`Pair::soft_lock`).
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Soft {
    pub stiffness: f32,
    pub damping: f32,
    pub cap: f32,
}

/// R_ENGINE_AXIAL_FRICTION=0: no hinge friction row, as before it was emitted.
fn axial_friction_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AXIAL_FRICTION, &OFF, |value| value == Some("0"))
}

/// R_ENGINE_AXIAL_FRICTION_FIRST=0: no axial friction row until the alignment rows have a lagged impulse, as before.
fn axial_friction_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AXIAL_FRICTION_FIRST, &ON, |value| value != Some("0"))
}

/// The sine of a cone's swing at and below which the Next Generation solver gives the cone no row: see Pair::cone.
const CONE_FLOOR: f32 = 0.01;

/// R_ENGINE_CONE_FLOOR=0: a cone engages from a swing sine of 1e-6, and a 0° cone holds both tangents at its apex, as before.
fn cone_floor_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_CONE_FLOOR, &OFF, |value| value == Some("0"))
}

/// R_ENGINE_STOP_WARM=0: a joint stop starts every solve from zero force, as before stops were warm-started.
fn cold_stops() -> bool {
    static COLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_STOP_WARM, &COLD, |value| value == Some("0"))
}

/// R_ENGINE_MOTOR_WARM=0: a joint motor or servo (both drive the LinearMotor and AngularMotor rows) starts every solve
/// from zero force, as before they were warm-started.
fn warm_motors() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_MOTOR_WARM, &ON, |value| value != Some("0"))
}

#[derive(Clone, Copy)]
#[repr(u16)]
pub(super) enum Scalar {
    LinearMotor, AngularMotor, LinearUpper, LinearLower, AngularUpper, AngularLower,
    ConeUpper, ConeYUpper, ConeYLower, ConeZUpper, ConeZLower, Friction, AxialFriction,
}

#[derive(Default)]
pub(super) struct Warm {
    pub start: usize,
    pub count: usize,
    pub impulses: [f32; 5],
    pub impulse_dt: f32,
    previous_scalars: u16,
    scalars: u16,
    scalar_impulses: [f32; Scalar::AxialFriction as usize + 1],
    /// The step width of this emission, and of the solve the scalar impulses came from (Next Generation solver).
    pub width: f32,
    scalar_dt: f32,
    /// The step width the pivot's point impulses were solved over (Next Generation solver).
    pub point_dt: f32,
    /// Where this emission's two alignment rows sit among its structural rows (Next Generation solver).
    alignment_at: Option<usize>,
    /// What those two rows ended the constraint's last solve with: the only input of the hinge friction bound.
    pub alignment: Option<Alignment>,
    /// A soft lock's six impulses from its last solve (three point rows, then three angular rows; `Pair::soft_lock`).
    pub soft: [f32; 6],
    /// The step width the soft impulses were solved over, zero before the first solve.
    pub soft_dt: f32,
}

/// A hinge or cylinder's two alignment impulses from its last solve, and that solve's width. They belong to the
/// constraint, not to its rows' places or its ends.
#[derive(Clone, Copy)]
pub(super) struct Alignment {
    impulses: [f32; 2],
    dt: f32,
}

impl Warm {
    pub fn begin(&mut self, start: usize) {
        self.start = start;
        self.count = 0;
        self.scalars = 0;
        self.alignment_at = None;
    }

    pub fn solved(&mut self, rows: &[Row]) {
        let rows = &rows[self.start..];
        for (impulse, row) in self.impulses.iter_mut().zip(&rows[..self.count]) { *impulse = row.impulse; }
        if self.scalars != 0 {
            // An idle limit row (`Logged::Idle`) sits among the scalar rows but is not one of them.
            for row in rows[self.count..].iter().filter(|row| row.logged != Logged::Idle).take(self.scalars.count_ones() as usize) {
                self.scalar_impulses[(row.block - 2) as usize] = row.impulse;
            }
        }
        self.previous_scalars = self.scalars;
        self.scalar_dt = self.width;
        let dt = self.width;
        self.alignment = self.alignment_at.map(|at| Alignment { impulses: [rows[at].impulse, rows[at + 1].impulse], dt });
    }

    /// The constraint's ends or bodies changed: its rows start cold, but it keeps its alignment impulses. Studio 0.749
    /// zz-probe/hinge-rebuild2, a held bar spun at -0.05 rad/s: a new Attachment1, Attachment0 moved to another part, an
    /// Attachment1 turned about the axis, or a frame with the hinge disabled all brake the first frame as the kept hinge
    /// does (-0.04193); only a new HingeConstraint does not (-0.04999).
    /// Keep a soft lock's impulses (`soft_lock`'s rows, emitted from `start`) for its next solve.
    pub fn solved_soft(&mut self, rows: &[Row]) {
        let mut next = [0usize, 3];
        for row in &rows[self.start..self.start + self.count] {
            let side = usize::from(row.block == ALIGNMENT);
            if next[side] < 3 * (side + 1) { self.soft[next[side]] = row.impulse; next[side] += 1; }
        }
        self.soft_dt = self.width;
    }

    pub fn restart(&mut self) {
        *self = Self::resuming(self.alignment);
    }

    /// Cold rows for a constraint that comes back to the solve with the alignment impulses it left with.
    pub fn resuming(alignment: Option<Alignment>) -> Self {
        Warm { alignment, ..Warm::default() }
    }
}

pub(super) struct Rows<'a> {
    pub output: &'a mut Vec<Row>,
    pub warm: &'a mut Warm,
}

impl Rows<'_> {
    pub fn push(&mut self, row: Row) { self.output.push(row); }

    fn lock(&mut self, mut row: Row, correction: f32) {
        row.compliance = JOINT_COMPLIANCE;
        row.position_target = Some(correction);
        self.structural(row);
    }

    fn lock_error(&mut self, mut row: Row, block: u16, error: f32) {
        row.block = block;
        row.error = Some(error);
        self.structural(row);
    }

    fn structural(&mut self, mut row: Row) {
        row.impulse = self.warm.impulses[self.warm.count];
        self.warm.count += 1;
        self.push(row);
    }

    pub fn scalar(&mut self, mut row: Row, scalar: Scalar) {
        row.block = 2 + scalar as u16;
        let bit = 1 << (scalar as u16);
        if self.warm.previous_scalars & bit != 0 {
            row.impulse = self.warm.scalar_impulses[scalar as usize];
            // A stop carries force across starts, as a pivot's point rows do: the Next Generation solver starts it from
            // its last impulse (Row::warm) rescaled to this width. Studio 0.749, zz-probe/stop-rebound-one: the solve after
            // a restitution-0 impact starts from the impact's multipliers, and the slack stop's penalty lets the rod leave
            // with 0.9912 % of the swing at 60 Hz, 1.2259 % at 120, 1.3634 % at 240. cone-stop-rate: after a 60 Hz or
            // 120 Hz impact the 240 Hz rebound is exactly a quarter or a half of the rebound after a 240 Hz one.
            // A motor starts from its last impulse too. Studio 0.749, nextgen-mech/hoist-1000-hold: the prismatic motor holding
            // the load ends the first fine solve at 9.9168, and from that seed the second solve's seven velocity iterates match
            // Studio's to 6 digits (0.8108105 against 0.8108100 inertial; from zero 0.7200667). linkage-parallel's capped hinge
            // motor: the second solve's starting AL is 292.0676 seeded, Studio 292.0644, 276.9362 from zero.
            let motor = matches!(scalar, Scalar::LinearMotor | Scalar::AngularMotor);
            let stop = !motor && !matches!(scalar, Scalar::Friction | Scalar::AxialFriction);
            if (stop && !cold_stops()) || (motor && warm_motors()) {
                if self.warm.scalar_dt > 0.0 && self.warm.width > 0.0 { row.impulse *= self.warm.width / self.warm.scalar_dt; }
                row.warm = true;
            }
        }
        self.warm.scalars |= bit;
        self.push(row);
    }
}

pub(super) struct Pair {
    pub frames: [Pose; 2],
    bodies: [BodyId; 2],
    centres: [Vec3; 2],
    velocities: [(Vec3, Vec3); 2],
    prescribed: Option<usize>,
    pub dt: f32,
    pub next_generation: bool,
    pub ticks: usize,
    pose_fraction: f32,
}

impl Pair {
    pub fn new(step: &Step<'_>, bodies: [BodyId; 2], parts: [crate::InstanceId; 2], local: [Pose; 2]) -> Option<Self> {
        if bodies[0] == bodies[1] { return None; }
        let cadence = bodies.into_iter().filter(|&id| step.awake(id)).map(|id| step.cadence(id))
            .min_by(|a, b| a.dt.total_cmp(&b.dt))?;
        if !cadence.first_slice { return None; }
        let ticks = (240.0 * cadence.dt).round().max(1.0) as usize;
        let poses = [step.part_pose(parts[0])?, step.part_pose(parts[1])?];
        let frames = [poses[0].compose(local[0]), poses[1].compose(local[1])];
        let mut centres = bodies.map(|id| step.centre(id));
        let mut velocities = bodies.map(|id| step.velocities(id));
        let mut prescribed = None;
        for side in 0..2 {
            if step.inverse_mass(bodies[side]) == 0.0 && let Some(motion) = step.fixed_endpoint_motion(parts[side], poses[side].pos) {
                centres[side] = poses[side].pos;
                velocities[side] = motion;
                if motion != (Vec3::ZERO, Vec3::ZERO) { prescribed = Some(side); }
            }
        }
        Some(Self { frames, bodies, centres, velocities, prescribed,
            dt: cadence.dt, next_generation: step.next_generation, ticks, pose_fraction: 1.0 - (1.0_f32 / 9.0).powi(ticks as i32) })
    }

    pub fn apply_fixed_motion(&self, rows: &mut [Row]) {
        // Studio 0.747 hidden-attachment-ends: two distinct fixed supports
        // transmit their own written velocity, even with all geometry disabled.
        // The shared fixed slot has zero solver velocity. Move this endpoint's
        // term to the physical right-hand side. Its pose correction stays still.
        if let Some(side) = self.prescribed {
            let (linear, spin) = self.velocities[side];
            for row in rows {
                let j = row.jacobian[side];
                row.target -= j.linear.dot(linear) + j.angular.dot(spin);
            }
        }
    }

    pub fn gap(&self) -> Vec3 { self.frames[1].pos - self.frames[0].pos }

    pub fn distance_geometry(&self, target: f32) -> DistanceGeometry {
        DistanceGeometry { gap: self.gap(), arms: std::array::from_fn(|i| self.frames[i].pos - self.centres[i]),
            motion: self.velocities, target }
    }

    pub fn relative_spin(&self) -> Vec3 { self.velocities[1].1 - self.velocities[0].1 }

    pub fn velocity(&self, row: &Row) -> f32 {
        let [(v0, w0), (v1, w1)] = self.velocities;
        let [a, b] = row.jacobian;
        a.linear.dot(v0) + a.angular.dot(w0) + b.linear.dot(v1) + b.angular.dot(w1)
    }

    pub fn angular(&self, axis: Vec3) -> Row {
        let mut row = Row::single(self.bodies[0], Jacobian { linear: Vec3::ZERO, angular: -axis }, 0.0, FREE);
        row.bodies[1] = self.bodies[1];
        row.jacobian[1].angular = axis;
        row
    }

    /// Each end's world arm from its centre of mass to its attachment point.
    pub fn arms(&self) -> [Vec3; 2] {
        [self.frames[0].pos - self.centres[0], self.frames[1].pos - self.centres[1]]
    }

    pub fn point(&self, axis: Vec3) -> Row {
        let offsets = self.arms();
        Row::point(self.bodies, offsets, axis, 0.0, FREE)
    }

    /// A non-kinematic AnimationConstraint's six rows (Next Generation solver): three point rows from `goal`'s position,
    /// carried by end 0, to end 1's attachment, then three angular rows from `goal`'s rotation to end 1's, each a backward
    /// Euler spring-damper per unit of its own effective mass (`Row::soft`), its impulse capped at `Soft::cap`·h. Studio
    /// 0.749 counts them as two bilateral constraints of three rows (nextgen-triage/animation-constraint-pull: L3 A3), and
    /// they stay out of the position stage: measure-constraints/animation-joint's arms end each 1/60 s step at exactly
    /// x + h·v. Fitted there (five single-body arms, 64 frames: positions to 1e-7 stud, angles to 4e-6 rad): ω = 2π·60·
    /// Strength, K = ω², C = 2·Damping·ω, the error the attachment's offset and the rotation vector of the turn.
    pub fn soft_lock(&self, goal: Pose, linear: Soft, angular: Soft, rows: &mut Rows<'_>) {
        let h = self.dt;
        let gap = self.frames[1].pos - goal.pos;
        let mut delta = Quat::from_mat3(&(self.frames[1].rot * goal.rot.transpose())).normalize();
        if delta.w < 0.0 { delta = -delta; }
        let (axis, angle) = delta.to_axis_angle();
        let turn = if angle.is_finite() { axis * angle } else { Vec3::ZERO };
        for (soft, error, rotation) in [(linear, gap, false), (angular, turn, true)] {
            // Backward Euler of f = −m·(K·(e + h·J v) + C·J v): J v = −K·e/(h·K + C) − λ·w/(h·(h·K + C)).
            let response = h * (h * soft.stiffness + soft.damping);
            if !(response > 0.0 && response.is_finite()) { continue; }
            let bound = soft.cap.max(0.0) * h;
            // Each row starts from its impulse of the last solve, rescaled to this width: Studio 0.749's traced
            // measure-constraints/animation-cap matches solve for solve on 73 of 86 solves this way (the rest within 5e-5
            // relative) and on 23 started cold; animation-transform's 1/240 to 1/60 change on frame 2 to 3e-6. The rows are on the world axes,
            // each capped alone: animation-transform's birth arm (goal 0.5, 0.5, 0.25 away, MaxForce 10000 on mass 8)
            // takes the full cap on x and y and less on z.
            let carried = if rotation { 3 } else { 0 };
            let scale = if rows.warm.soft_dt > 0.0 { h / rows.warm.soft_dt } else { 0.0 };
            for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                let mut row = if rotation { self.angular(axis) } else {
                    Row::point(self.bodies, [goal.pos - self.centres[0], self.frames[1].pos - self.centres[1]], axis, 0.0, FREE)
                };
                row.target = -(soft.stiffness * h) * error.dot(axis) / response;
                row.soft = 1.0 / response;
                row.block = if rotation { ALIGNMENT } else { POINT };
                row.min_impulse = -bound;
                row.max_impulse = bound;
                // A zero cap is a fixed zero impulse that Studio still logs: measure-constraints/animation-cap's island of
                // six arms, MaxTorque 0 and MaxForce 0 among them, counts 12 constraints with L18 A18 on every solve.
                if bound == 0.0 { row.logged = Logged::Idle; }
                row.impulse = (rows.warm.soft[carried + i] * scale).clamp(-bound, bound);
                row.warm = scale > 0.0;
                rows.push(row);
                rows.warm.count += 1;
            }
        }
    }

    pub fn rail_row(&self, axis: Vec3) -> Row {
        // d((p1-p0)·axis0)/dt includes the rotation of the reference rail.
        // Evaluating both point velocities at p1 supplies that angular Jacobian.
        let p = self.frames[1].pos;
        Row::point(self.bodies, self.centres.map(|c| p - c), axis, 0.0, FREE)
    }

    /// A rail row's arms: from each centre of mass to end 1's attachment, the point `rail_row` holds on end 0's rail.
    pub fn rail_arms(&self) -> [Vec3; 2] {
        let p = self.frames[1].pos;
        self.centres.map(|c| p - c)
    }

    pub fn pin(&self, rows: &mut Rows<'_>) {
        let offsets = [self.frames[0].pos - self.centres[0], self.frames[1].pos - self.centres[1]];
        let error = self.gap();
        if self.next_generation {
            // Studio 0.749 joint-offset and universal-constraint-279: using
            // the midpoint of the gap predicts the first equal-mass endpoint
            // at 0.59682181 stud (face pivots) and 0.59730969 (centred pivots).
            let midpoint = [offsets[0] + 0.5 * error, offsets[1] - 0.5 * error];
            // Studio 0.749 pivot-rate-gap, phase 1 mature edits: one 1/60 s solve
            // moves each equal end 0.37346 stud for a 0.75 gap and 0.59713 for a
            // two-stud gap. The relative cap is 1.2 studs on this step, 0.3 at 240 Hz.
            let cap = 72.0 * self.dt;
            let error = error.clamp_length_max(cap);
            // The point rows carry force across physical starts: rescale the impulse when the width changes (Studio
            // 0.749 horizontal chain, the first 1/240 to 1/60 start: 20/28 PCR counts with force, 5/28 with impulse).
            let previous = std::mem::replace(&mut rows.warm.point_dt, self.dt);
            if previous != self.dt {
                let scale = if previous > 0.0 { self.dt / previous } else { 0.0 };
                let first = rows.warm.count;
                for impulse in rows.warm.impulses.iter_mut().skip(first).take(3) { *impulse *= scale; }
            }
            for (mut row, distance) in Row::pivot(self.bodies, midpoint).into_iter().zip(error.to_array()) {
                row.position_cap = Some(cap);
                // The point rows start from the multiplier they carried: Studio 0.749's hundred-link chain matches its PCR
                // counts on starts 2–4 only with the previous force (NEXTGEN-MEASURE, CONSTRAINTS-A).
                row.warm = true;
                rows.lock_error(row, POINT, distance);
            }
            return;
        }
        let target = if offsets == [Vec3::ZERO; 2] {
            // Studio 0.747: 54 centred hinge, socket and universal reads at one- and
            // two-stud gaps fit this relative travel within 1.23e-7 stud. With both
            // pivots at the centres of mass the three translation rows decouple.
            let distance = error.length();
            let speed = if distance > 0.0 && distance.is_finite() {
                let mut travelled = 0.0;
                for _ in 0..self.ticks {
                    let gap = distance - travelled;
                    let scaled = 0.01 * gap;
                    travelled += gap.min(0.3) / (1.001 * (1.0 + scaled * scaled).sqrt());
                }
                -error * ((travelled / distance) * (1.0 + JOINT_COMPLIANCE) / self.dt)
            } else { Vec3::ZERO };
            speed.to_array()
        } else {
            error.to_array().map(|gap| self.correction(gap, false))
        };
        for (row, speed) in Row::pivot(self.bodies, offsets).into_iter().zip(target) {
            rows.lock(row, speed);
        }
    }

    pub fn rail(&self, rows: &mut Rows<'_>) {
        let reference = self.frames[0].rot;
        if self.next_generation {
            // Studio 0.749 driven-joints, PH145: the passive prismatic and cylindrical
            // rails both recover 0.996017 stud of a one-stud edit on a single coarse start.
            let cap = 72.0 * self.dt;
            let transverse = self.gap().reject_from_normalized(reference.x_axis).clamp_length_max(cap);
            for axis in [reference.y_axis, reference.z_axis] {
                let mut row = self.rail_row(axis);
                row.position_cap = Some(cap);
                // Studio's position step carries the rail's curvature (S31 movers: nextgen `rail_curvature`).
                row.position_arm = Some(self.rail_arms());
                row.position_rail = true;
                rows.lock_error(row, POINT, transverse.dot(axis));
            }
            return;
        }
        for axis in [reference.y_axis, reference.z_axis] {
            rows.lock(self.rail_row(axis), self.correction(self.gap().dot(axis), false));
        }
    }

    pub fn correction(&self, error: f32, angular: bool) -> f32 {
        // Studio 0.747, driven-joints frame 145: a 1-stud rail offset left
        // 0.000153 stud after four ticks, with zero Y velocity. The 15-degree
        // reorientation advanced 11.96 degrees. Bound the angular pose step.
        let distance = -error * self.pose_fraction;
        if angular { self.angular_correction(distance) } else { distance / self.dt }
    }

    pub fn angular_correction(&self, distance: f32) -> f32 {
        let limit = 3.0_f32.to_radians() * self.ticks as f32;
        distance.clamp(-limit, limit) / self.dt
    }

    pub fn lock_angular(&self, axis: Vec3, error: f32, rows: &mut Rows<'_>) {
        rows.lock(self.angular(axis), self.correction(error, true));
    }

    pub fn lock_universal_angle(&self, axis: Vec3, error: f32, rows: &mut Rows<'_>) {
        if self.next_generation {
            // 0.749 universal-constraint-279: four fine corrections turn
            // each equal end 5.976096 degrees, i.e. 3 degrees * 250/251 per pair and tick.
            let cap = self.angular_step();
            rows.lock_error(self.angular(axis), ALIGNMENT, error.clamp(-cap, cap));
            return;
        }
        // Studio 0.747: in 18 equal-free centred universal captures, four fine
        // ticks rotated each end 5.99400579 degrees. The reported spin stayed zero.
        let target = if self.frames[0].pos == self.centres[0] && self.frames[1].pos == self.centres[1] {
            let limit = (3.0_f32 / 1.001).to_radians() * self.ticks as f32;
            let turn = (-error * self.pose_fraction).clamp(-limit, limit);
            turn * (1.0 + JOINT_COMPLIANCE) / self.dt
        } else { self.correction(error, true) };
        rows.lock(self.angular(axis), target);
    }

    pub fn align_axis(&self, reference: Mat3, rows: &mut Rows<'_>) {
        let moving = self.frames[1].rot.x_axis;
        if self.next_generation {
            // Studio 0.749, s34 ae_h*/ae_c*: the first pose correction for
            // a 60-degree bend is 1.14832091 rad. The bending direction has
            // Jacobian magnitude cos²(angle/2), the other transverse axis 1.
            // The two-row mean penalty reproduces all eight 5–60° corrections.
            let bend = reference.x_axis.cross(moving);
            let direction = bend.normalize_or_zero();
            let shrink = 0.5 * (1.0 - reference.x_axis.dot(moving).clamp(-1.0, 1.0));
            let lagged = rows.warm.alignment;
            rows.warm.alignment_at = Some(rows.warm.count);
            for normal in [reference.y_axis, reference.z_axis] {
                let jacobian = normal - direction * (shrink * direction.dot(normal));
                rows.lock_error(self.angular(jacobian), ALIGNMENT, bend.dot(normal));
            }
            self.axial_friction(reference.x_axis, lagged, rows);
            return;
        }
        let (axis, angle) = cross_axis(reference.x_axis, moving, 1e-6, || reference.y_axis);
        let turn = axis * angle;
        for normal in [reference.y_axis, reference.z_axis] {
            self.lock_angular(normal, turn.dot(normal), rows);
        }
    }

    /// A hinge or cylinder's friction about its free axis (Next Generation solver). Studio 0.749 measure-constraints/
    /// hinge-transverse-spin: the row opposes relative axial spin with an impulse bounded by 0.02 × the L2 norm of the
    /// two alignment rows' impulses from its last solve, rescaled to this width, so it acts from a new constraint's
    /// second solve. A passive hinge spun at (4, 1, 0) rad/s keeps 3.97404599 axial; a bar held by its hinge brakes
    /// 0.00807 rad/s a frame (zz-probe/hinge-rebuild), and at a constant rate once it rebounds off a stop
    /// (zz-probe/cyl-stop-sweep); so does a cylinder's free rotation, and a cylinder falling along its axis, whose
    /// alignment carries no load, keeps its spin until it lands on its slide limit (zz-probe/cyl-stop-decel).
    fn axial_friction(&self, axis: Vec3, lagged: Option<Alignment>, rows: &mut Rows<'_>) {
        if axial_friction_off() { return; }
        // Studio 0.749 keeps the row in every solve, a new hinge's first included, with a zero bound until the alignment
        // rows have an impulse to scale: rope-light-carrier-hinged logs 3 angular rows on all 43 solves of a hinge whose
        // alignment carries no load, and measure-constraints/chain-start-collidable 300 for 100 hinges from the first
        // solve. A zero bound makes it a Prescribed row of impulse 0, which moves nothing.
        let bound = match lagged {
            Some(Alignment { impulses: [y, z], dt: previous }) if previous > 0.0 => AXIAL_FRICTION * y.hypot(z) * (self.dt / previous),
            _ => 0.0,
        };
        let bound = if bound > 0.0 && bound.is_finite() { bound } else if axial_friction_first() { 0.0 } else { return };
        let mut row = self.angular(axis);
        row.min_impulse = -bound;
        row.max_impulse = bound;
        rows.scalar(row, Scalar::AxialFriction);
    }

    pub fn lock_rotation(&self, rows: &mut Rows<'_>) {
        let reference = self.frames[0].rot;
        let mut delta = Quat::from_mat3(&(self.frames[1].rot * reference.transpose())).normalize();
        if delta.w < 0.0 { delta = -delta; }
        // Studio 0.747 skew-joint-recovery: axial and oblique 120° errors
        // both turned 20.88746° at r1, then 11.98254° on four fine steps.
        // The 8° control retained 0.181724° at the first callback and
        // 0.054645° after the next coarse step. Physical spin stayed zero.
        let (axis, angle) = delta.to_axis_angle();
        let cap = 3.0_f32.to_radians() * self.ticks as f32;
        let travel = if angle > cap { cap.sin() } else { 0.7 * angle.sin() };
        if self.next_generation {
            // Studio 0.749 driven-joints: the coarse 15° attachment edit
            // turns 11.865001°, i.e. sin(12°)*250/251 radians. The next
            // four fine starts take the body to 14.995883°.
            let turn = axis * travel;
            for normal in [reference.x_axis, reference.y_axis, reference.z_axis] {
                rows.lock_error(self.angular(normal), ALIGNMENT, turn.dot(normal));
            }
            return;
        }
        let speed = -axis * (travel * (1.0 + JOINT_COMPLIANCE) / (1.001 * self.dt));
        for normal in [reference.x_axis, reference.y_axis, reference.z_axis] {
            rows.lock(self.angular(normal), speed.dot(normal));
        }
    }

    pub fn angular_step(&self) -> f32 { 3.0_f32.to_radians() * self.ticks as f32 }

    pub fn cone(&self, maximum: f32, restitution: f32, rows: &mut Rows<'_>) {
        // Studio 0.747, joint-axes: for both the socket and the universal joint
        // a 30-degree cone settled at 31 degrees; restitution .75 returned .750.
        if maximum >= std::f32::consts::PI { return; }
        let a = self.frames[0].rot;
        let b = self.frames[1].rot;
        let (axis, angle) = cross_axis(a.x_axis, b.x_axis, 1e-6, || {
            if self.next_generation && a.x_axis.dot(b.x_axis) > 0.0 {
                self.relative_spin().reject_from_normalized(a.x_axis).try_normalize().unwrap_or(a.y_axis)
            } else { a.y_axis }
        });
        if self.next_generation {
            // Studio 0.749 zz-probe/cone-apex, cone-apex2 and cone-apex3: a cone has no row while the sine of its swing
            // is at most 0.01, whatever its UpperAngle. A 0° cone tilted 0.0100 rad (sine 0.0099998) or less lets a
            // 3 rad/s swing through for the step, and one tilted 0.01001 rad stops it; so does a 0.6° cone on its limit,
            // while a 0.55° cone on its limit lets it through. Past the floor a 0° cone is a cone with limit 0.
            let floor = !cone_floor_off();
            if floor && a.x_axis.dot(b.x_axis) > 0.0 && a.x_axis.cross(b.x_axis).length() <= CONE_FLOOR { return; }
            if maximum == 0.0 && !floor {
                // At the cone apex the normal is undefined. Constrain each of
                // its two tangent directions even when both axes start aligned.
                for (normal, upper, lower) in [(a.y_axis, Scalar::ConeYUpper, Scalar::ConeYLower),
                    (a.z_axis, Scalar::ConeZUpper, Scalar::ConeZLower)] {
                    let at = Coordinate { row: self.angular(normal), value: (axis * angle).dot(normal), angular: true };
                    at.limit(self, at.value, 1.0, restitution, upper, rows);
                    at.limit(self, -at.value, -1.0, restitution, lower, rows);
                }
            } else {
                let at = Coordinate { row: self.angular(axis), value: angle, angular: true };
                at.limit(self, angle - maximum, 1.0, restitution, Scalar::ConeUpper, rows);
            }
            return;
        }
        if maximum == 0.0 {
            for normal in [a.y_axis, a.z_axis] {
                let mut row = self.angular(normal);
                row.position_target = Some(self.correction((axis * angle).dot(normal), true));
                rows.push(row);
            }
            return;
        }
        if angle >= maximum {
            let at = Coordinate { row: self.angular(axis), value: angle, angular: true };
            Limits::stop(&at, self, angle - maximum, 1.0, restitution, rows);
        }
    }
}

pub(super) fn cross_axis(a: Vec3, b: Vec3, min_sine: f32, fallback: impl FnOnce() -> Vec3) -> (Vec3, f32) {
    let cross = a.cross(b);
    let sine = cross.length();
    let axis = if sine > min_sine { cross / sine } else { fallback() };
    (axis, sine.atan2(a.dot(b)))
}

/// How far two axes are from perpendicular, the angle between them less π/2, as atan2(−dot, sine) rounded once to
/// float32. atan2(sine, dot) − π/2 in float32 loses the miss under half an ULP of π/2 (5.96e-8): two axes turned
/// 90° apart by a float32 angle keep cos(90°) = −4.371139e-8, which this reads in full. Studio 0.749
/// zz-probe/universal-perp (CONSTRAINTS-A-O): the first position solve's angular u of both free ends matches bit for
/// bit at that float32 miss and stays within a few ULP up to 0.05 rad; −dot alone (the sine of the miss) is 100-3500
/// ULP off from 0.01 rad.
pub(super) fn perpendicular_miss(a: Vec3, b: Vec3) -> f32 {
    (-f64::from(a.dot(b))).atan2(f64::from(a.cross(b).length())) as f32
}

// In both 0.747 driven-joints takes, projection of Y1 into A0's YZ plane
// tracked CurrentAngle within 0.00002 degrees even while the joint was disabled.
pub(super) fn angle(reference: Mat3, other: Mat3) -> f32 {
    other.y_axis.dot(reference.z_axis).atan2(other.y_axis.dot(reference.y_axis))
}

pub(super) fn position(frames: [Pose; 2]) -> f32 {
    (frames[1].pos - frames[0].pos).dot(frames[0].rot.x_axis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Drive;

    fn pair() -> Pair {
        Pair { frames: [Pose::IDENTITY; 2], bodies: [0, 1], centres: [Vec3::ZERO; 2],
            velocities: [(Vec3::ZERO, Vec3::ZERO); 2], prescribed: None, dt: 1.0 / 240.0,
            next_generation: true, ticks: 1, pose_fraction: 8.0 / 9.0 }
    }

    #[test]
    fn nextgen_articulated_blocks_keep_all_point_and_alignment_axes() {
        let mut pair = pair();
        pair.frames[1].pos = Vec3::new(0.0, 0.6, 0.8);
        pair.frames[1].rot = Mat3::from_rotation_z(0.4);
        let mut output = Vec::new();
        let mut warm = Warm::default();
        let mut rows = Rows { output: &mut output, warm: &mut warm };
        pair.pin(&mut rows);
        pair.align_axis(Mat3::IDENTITY, &mut rows);
        // Three point rows, two alignment rows, and the axial friction row Studio counts from the first solve, with a
        // zero bound until the alignment carries an impulse.
        assert_eq!(output.len(), 6);
        assert!(output[..3].iter().all(|row| row.block == POINT && row.target == 0.0));
        assert!(output[3..5].iter().all(|row| row.block == ALIGNMENT && row.target == 0.0));
        assert_eq!(output[5].block, AXIAL_FRICTION_BLOCK);
        assert_eq!((output[5].min_impulse, output[5].max_impulse), (0.0, 0.0));
        let error = Vec3::from_array(std::array::from_fn(|i| output[i].error.unwrap()));
        assert!((error - Vec3::new(0.0, 0.18, 0.24)).length() < 1e-6);
        assert_eq!(output[3].error, Some(0.0));
        assert!((output[4].error.unwrap() - 0.4_f32.sin()).abs() < 1e-7);
        assert_eq!(output[0].jacobian[0].angular, (0.5 * pair.gap()).cross(-Vec3::X));
        assert_eq!(output[0].jacobian[1].angular, (0.5 * pair.gap()).cross(Vec3::X));

        pair.next_generation = false;
        output.clear();
        let mut warm = Warm::default();
        let mut rows = Rows { output: &mut output, warm: &mut warm };
        pair.pin(&mut rows);
        pair.align_axis(Mat3::IDENTITY, &mut rows);
        assert_eq!(output.len(), 5);
        assert!(output.iter().all(|row| row.block == 0 && row.error.is_none() && row.position_target.is_some()));
    }

    #[test]
    fn perpendicular_miss_keeps_float32s_cos_of_a_quarter_turn() {
        // Studio 0.749 pivot-mature-rate: each free end of a universal turned 90° by CFrame.Angles turns 1.09278e-8
        // in qz, a quarter of the float32 miss; the old read gave 0.
        let quarter = Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2).y_axis;
        assert_eq!(perpendicular_miss(Vec3::Y, quarter), 4.371139e-8);
        let (_, separation) = cross_axis(Vec3::Y, quarter, 1e-4, || Vec3::Z);
        assert_eq!(separation - std::f32::consts::FRAC_PI_2, 0.0);
        for angle in [0.3_f32, 1.0, 2.0, 3.0] {
            let other = Mat3::from_rotation_z(angle).y_axis;
            let (_, separation) = cross_axis(Vec3::Y, other, 1e-4, || Vec3::Z);
            assert!((perpendicular_miss(Vec3::Y, other) - (separation - std::f32::consts::FRAC_PI_2)).abs() < 3e-7);
        }
    }

    #[test]
    fn nextgen_pivot_and_rail_caps_follow_the_physical_step() {
        let mut pair = pair();
        for (dt, cap) in [(1.0 / 240.0, 0.3), (1.0 / 60.0, 1.2)] {
            pair.dt = dt;
            let mut output = Vec::new();
            pair.frames[1].pos = Vec3::X * 2.0;
            pair.pin(&mut Rows { output: &mut output, warm: &mut Warm::default() });
            assert_eq!(output.len(), 3);
            assert!(output.iter().all(|row| row.position_cap == Some(cap)));
            assert_eq!(output[0].error, Some(cap));

            output.clear();
            pair.frames[1].pos = Vec3::new(4.0, -0.6, 0.8);
            pair.rail(&mut Rows { output: &mut output, warm: &mut Warm::default() });
            assert_eq!(output.len(), 2);
            assert!(output.iter().all(|row| row.position_cap == Some(cap)));
            let transverse = Vec3::new(0.0, output[0].error.unwrap(), output[1].error.unwrap());
            assert!((transverse - Vec3::new(0.0, -0.6, 0.8) * cap.min(1.0)).length() < 1e-6);
        }
    }

    #[test]
    fn nextgen_hinge_and_cylinder_bend_with_the_two_transverse_row_penalty() {
        let mut pair = pair();
        let mut output = Vec::new();
        let mut warm = Warm::default();
        for (degrees, observed) in [(5.0_f32, 0.086973317), (15.0, 0.262237668),
            (30.0, 0.533605158), (60.0, 1.14832091)] {
            for axis in [Vec3::Y, Vec3::Z, Vec3::new(0.0, 0.6, -0.8)] {
                pair.frames[1].rot = Mat3::from_axis_angle(axis, degrees.to_radians());
                warm.begin(0);
                output.clear();
                pair.align_axis(Mat3::IDENTITY, &mut Rows { output: &mut output, warm: &mut warm });
                // The penalty is the two alignment rows'; the zero-bound axial friction row has no error.
                output.retain(|row| row.block == ALIGNMENT);
                assert_eq!(output.len(), 2);
                let trace: f32 = output.iter().map(|r| r.jacobian[1].angular.length_squared()).sum();
                let bending: f32 = output.iter().map(|r| r.jacobian[1].angular.dot(axis).powi(2)).sum();
                let rhs: f32 = output.iter().map(|r| r.error.unwrap() * r.jacobian[1].angular.dot(axis)).sum();
                let correction = rhs / (bending + (1.0 / 250.0 + 1e-7) * trace / 2.0);
                assert!((f64::from(correction) - observed).abs() < 4e-7, "{degrees}° around {axis}: {correction}");
            }
        }
    }

    #[test]
    fn nextgen_hinge_friction_bound_reads_only_its_own_alignment_rows() {
        fn emit(pair: &Pair, warm: &mut Warm, output: &mut Vec<Row>, pivot: bool) {
            output.clear();
            warm.begin(0);
            warm.width = pair.dt;
            let mut rows = Rows { output, warm };
            if pivot { pair.pin(&mut rows) } else { pair.rail(&mut rows) }
            pair.align_axis(Mat3::IDENTITY, &mut rows);
        }
        let friction = |output: &[Row]| output.iter().find(|row| row.block == 2 + Scalar::AxialFriction as u16).copied();
        let mut pair = pair();
        pair.frames[1].pos = Vec3::new(0.0, 0.6, 0.8);
        let mut output = Vec::new();
        let mut warm = Warm::default();
        emit(&pair, &mut warm, &mut output, true);
        // The first solve has no lagged alignment impulse: the row is there (Studio counts it) with a zero bound.
        assert_eq!(output.len(), 6);
        let first = friction(&output).unwrap();
        assert_eq!((first.min_impulse, first.max_impulse), (0.0, 0.0));
        for (row, impulse) in output.iter_mut().zip([90.0, 90.0, 90.0, 3.0, -4.0, 0.0]) { row.impulse = impulse; }
        warm.solved(&output);

        // Two rail rows now sit before the alignment rows where three point rows were: the bound still reads the
        // alignment pair (|(3, -4)| = 5), never the 90 a positional read would find.
        pair.dt = 1.0 / 60.0;
        emit(&pair, &mut warm, &mut output, false);
        assert_eq!(output.len(), 5);
        let row = friction(&output).unwrap();
        assert!((row.max_impulse - 0.02 * 5.0 * 4.0).abs() < 1e-6, "{}", row.max_impulse);
        assert_eq!(row.min_impulse, -row.max_impulse);
        for (row, impulse) in output.iter_mut().zip([70.0, 70.0, 6.0, 8.0, 0.5]) { row.impulse = impulse; }
        warm.solved(&output);
        emit(&pair, &mut warm, &mut output, true);
        assert!((friction(&output).unwrap().max_impulse - 0.02 * 10.0).abs() < 1e-6);

        // New ends restart the rows but keep the constraint's pair; only a new constraint has none.
        warm.restart();
        emit(&pair, &mut warm, &mut output, true);
        assert!(output[..5].iter().all(|row| row.impulse == 0.0));
        assert!((friction(&output).unwrap().max_impulse - 0.02 * 10.0).abs() < 1e-6);
        let mut warm = Warm::default();
        emit(&pair, &mut warm, &mut output, true);
        assert_eq!(friction(&output).unwrap().max_impulse, 0.0);
    }

    #[test]
    fn nextgen_large_stop_edits_use_the_measured_pose_response() {
        let mut pair = pair();
        let mut output = Vec::new();
        for (ticks, degrees) in [(1, 15.0_f32), (4, 60.0)] {
            pair.ticks = ticks;
            pair.dt = ticks as f32 / 240.0;
            for sign in [-1.0, 1.0] {
                output.clear();
                let mut warm = Warm::default();
                let mut rows = Rows { output: &mut output, warm: &mut warm };
                let rail = Coordinate::slide(&pair);
                rail.limit(&pair, 3.0, sign, 0.0, Scalar::LinearUpper, &mut rows);
                let hinge = Coordinate::angle(&pair, Mat3::IDENTITY);
                hinge.limit(&pair, 85.0_f32.to_radians(), sign, 0.0, Scalar::AngularUpper, &mut rows);
                let distance = 0.7 * (3.0 - 0.05);
                assert_eq!(output[0].error, Some(sign * distance));
                assert_eq!(output[0].position_cap, Some(distance));
                assert!((output[1].error.unwrap() - sign * degrees.to_radians().sin()).abs() < 1e-6);
                assert!(output.iter().all(|row| row.target == 0.0));
            }
        }
    }

    /// A limit kept while inactive (`idle_limit`): logged idle, with a fixed zero impulse and no position error.
    fn idle(row: &Row) -> bool {
        row.logged == Logged::Idle && (row.min_impulse, row.max_impulse) == (0.0, 0.0) && row.error.is_none()
    }

    // Studio 0.749 measure-contact/hinge-pairs2: a SpringConstraint at its default gains (Stiffness and Damping 0) is one
    // constraint with one linear row, which moves nothing; a live spring keeps its force row.
    #[test]
    fn nextgen_spring_without_gains_keeps_an_idle_row() {
        use super::super::distance::{DistanceJoint, Gains};
        let mut pair = pair();
        pair.frames[1].pos = Vec3::new(0.0, 4.0, 0.0);
        let mut output = Vec::new();
        let mut warm = Warm::default();
        for (gains, travel, live) in [(Gains::new(0.0, 0.0, f32::INFINITY), None, false), (Gains::new(50.0, 0.0, 0.0), None, false),
            (Gains::new(0.0, 0.0, f32::INFINITY), Some([1.0, 6.0]), false), (Gains::new(50.0, 0.0, f32::INFINITY), None, true)] {
            output.clear();
            DistanceJoint::Spring { rest: 4.0, gains, travel }.emit(&pair, &mut Rows { output: &mut output, warm: &mut warm }, 0.0);
            assert_eq!(output.len(), 1 + usize::from(travel.is_some()));
            let spring = output[0];
            assert_eq!(spring.force.is_some(), live);
            if !live {
                assert_eq!((spring.min_impulse, spring.max_impulse, spring.error, spring.logged), (0.0, 0.0, None, Logged::Linear));
            }
            if travel.is_some() { assert!(idle(&output[1])); }
        }
        pair.next_generation = false;
        output.clear();
        DistanceJoint::Spring { rest: 4.0, gains: Gains::new(0.0, 0.0, f32::INFINITY), travel: None }
            .emit(&pair, &mut Rows { output: &mut output, warm: &mut warm }, 0.0);
        assert!(output.is_empty());
    }

    #[test]
    fn nextgen_articulated_stops_rebound_at_the_first_outside_start_and_keep_distinct_motor_bounds() {
        let limits = Limits { lower: -0.1, upper: 0.1, restitution: 0.5 };
        let motor = Drive::Motor { velocity: 3.0, effort: 12.0, acceleration: f32::INFINITY };
        let mut pair = pair();
        let mut warm = Warm::default();
        let mut output = Vec::new();
        for sign in [1.0, -1.0] {
            output.clear();
            warm.begin(0);
            pair.frames[1].pos.x = 0.09 * sign;
            pair.velocities[1].0.x = 4.0 * sign;
            limits.emit(&Coordinate::slide(&pair), &pair, &mut Rows { output: &mut output, warm: &mut warm });
            // Inside its limits the slide keeps only the limit pair's idle row, a fixed zero impulse: the previous step
            // may cross the bound at full speed.
            assert!(output.len() == 1 && idle(&output[0]), "the previous step may cross the bound at full speed");
            output.clear();
            pair.frames[1].pos.x = 0.11 * sign;
            let axis = Coordinate::slide(&pair);
            axis.drive(&pair, motor, Some(limits), &mut Rows { output: &mut output, warm: &mut warm });
            assert_eq!(output.len(), 2);
            let [drive, stop] = [output[0], output[1]];
            assert_ne!(drive.block, stop.block);
            assert_eq!((drive.min_impulse, drive.max_impulse), (-12.0 * pair.dt, 12.0 * pair.dt));
            assert_eq!((drive.target, drive.error), (3.0, None));
            assert_eq!((stop.target, stop.error.unwrap().abs()), (-2.0 * sign, 0.0));
            assert_eq!(if sign > 0.0 { stop.max_impulse } else { stop.min_impulse }, 0.0);
            assert_eq!(stop.impulse, 0.0);
            output[1].impulse = -sign;
            warm.solved(&output);
        }
        output.clear();
        pair.frames[1].pos.x = -0.19;
        Coordinate::slide(&pair).drive(&pair, Drive::Free, Some(limits), &mut Rows { output: &mut output, warm: &mut warm });
        assert!((output[0].error.unwrap() + 0.028).abs() < 1e-6);
        assert_eq!(output[0].impulse, 1.0);
        output.clear();
        pair.frames[1].pos.x = 0.0;
        Coordinate::slide(&pair).drive(&pair, Drive::Free, Some(limits), &mut Rows { output: &mut output, warm: &mut warm });
        assert!(output.len() == 1 && idle(&output[0]));
    }

    // Studio 0.749 nextgen-edge2/startup-slack-to-taut: a slack rope is one constraint with one linear row, which moves
    // nothing; at its Length it pulls.
    #[test]
    fn nextgen_slack_rope_keeps_an_idle_row() {
        let mut pair = pair();
        let mut output = Vec::new();
        for (gap, slack) in [(4.0, true), (5.0, false), (6.0, false)] {
            output.clear();
            pair.frames[1].pos = Vec3::new(0.0, gap, 0.0);
            super::super::rope::emit(&pair, &mut Rows { output: &mut output, warm: &mut Warm::default() }, 5.0, 0.0, None, 0.0);
            assert_eq!(output.len(), 1);
            assert_eq!(idle(&output[0]), slack);
        }
    }
}

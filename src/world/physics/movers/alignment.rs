use glam::{DMat3, DVec3, Mat3, Quat, Vec3};
use super::super::rows::{Row, Step};
use super::axes::{columns, At, Axes, Frame, Limit, Pair};
use super::{Kind, properties::Props};

#[derive(Clone, Copy, PartialEq)]
enum AlignType { All, Parallel, Perpendicular, LookAt }

enum Goal {
    Position { world: Vec3, centre: bool, parent: bool },
    Orientation { world: Mat3, kind: AlignType, look_at: Vec3 },
}

/// Studio 0.749 fuzz-reduce-c1/r1142-server: a soft AlignPosition at Responsiveness 4 drives its body as one at 5 does
/// (speed 0.40274 after frame 1; the radial controller gives 0.25875 at 4 and 0.40172 at 5, its best fit 5.006). Roblox
/// documents the property's range as 5 to 200; nothing above 200 has been measured, so only the floor applies.
const RESPONSE_FLOOR: f32 = 5.0;

/// R_ENGINE_ALIGN_RESPONSE_FLOOR=0: a soft AlignPosition drives at its Responsiveness however low, as before.
fn response_floor() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_ALIGN_RESPONSE_FLOOR, &ON, |value| value != Some("0"))
}

/// Studio 0.749 align-near-goal: the soft AlignPosition's position mode starts at this goal distance, in studs.
const NEAR_GOAL: f32 = 0.010;

pub(super) struct Alignment {
    goal: Goal,
    pub two: bool,
    pub force_frame: Frame,
    limit: Limit,
    speed: f32,
    p: f32,
    d: f32,
    reaction: bool,
    pub(super) rigid: bool,
    pub twist_impulse: Option<f32>,
    pub(super) all_axes_tangents: Option<[Vec3; 2]>,
}

impl Alignment {
    pub fn read(kind: Kind, props: &Props<'_>) -> Self {
        let k = props.k;
        let old = kind == Kind::BodyPosition;
        let angular = kind == Kind::AlignOrientation;
        let goal = match kind {
            Kind::AlignOrientation => {
                let mode = match props.choice(k.align_type) {
                    "PrimaryAxisParallel" => AlignType::Parallel,
                    "PrimaryAxisPerpendicular" => AlignType::Perpendicular,
                    "PrimaryAxisLookAt" => AlignType::LookAt,
                    // Studio 0.747 alignment: writing legacy Parallel directly kept PrimaryAxisOnly false and followed the full pose.
                    _ if props.boolean(k.primary_only) => AlignType::Parallel,
                    _ => AlignType::All,
                };
                let frame = props.cframe();
                Goal::Orientation { world: frame.matrix3.into(), kind: mode, look_at: frame.translation.into() }
            }
            _ => Goal::Position { world: props.vector(k.position), centre: old || props.boolean(k.centre), parent: old },
        };
        let rigid = !old && props.boolean(k.rigidity);
        let limit = if rigid { Limit::Unlimited }
            else if old { Limit::PerAxis(props.vector(k.max_force)) }
            else if !angular && props.choice(k.limit_mode) == "PerAxis" { Limit::PerAxis(props.vector(k.axes_force)) }
            else { Limit::Magnitude(props.number(if angular { k.max_torque } else { k.max_force })) };
        let mut response = props.number(k.responsiveness);
        if !old && !angular && response_floor() {
            response = response.max(RESPONSE_FLOOR);
        }
        let (p, d) = if old { legacy_gains(props) } else { (response * response * 0.25, response) };
        let force_frame = if !old && !angular && matches!(limit, Limit::PerAxis(_)) { props.frame(k.force_relative) } else { Frame::World };
        let primary = matches!(goal, Goal::Orientation { kind: AlignType::Parallel, .. });
        Self { goal, two: !old && props.choice(k.mode) == "TwoAttachment", force_frame, limit, p, d, rigid,
            twist_impulse: primary.then_some(0.0),
            all_axes_tangents: None,
            speed: if old || rigid { f32::INFINITY } else { props.number(if angular { k.max_spin } else { k.max_velocity }).max(0.0) },
            reaction: !old && props.boolean(if angular { k.reaction_torque } else { k.reaction_force }) }
    }

    pub fn rigid_orientation(&self) -> bool { self.rigid && matches!(self.goal, Goal::Orientation { .. }) }

    pub fn rigid_position_target(&self) -> Option<(Vec3, bool)> {
        match self.goal {
            Goal::Position { world, centre, .. } if self.rigid => Some((world, centre)),
            _ => None,
        }
    }

    pub fn fine_position_start(&self, step: &Step<'_>, pair: Pair, world: Vec3, centre: bool) -> bool {
        let a = pair.driven;
        let reference = pair.reference.filter(|_| self.two);
        if reference.is_some_and(|b| step.inverse_mass(b.body) != 0.0) { return false; }
        let point = if centre { a.centre } else { a.pose.pos };
        let error = reference.map_or(world, |b| b.pose.pos).as_dvec3() - point.as_dvec3();
        if error.length_squared() <= 0.03 * 0.03 { return false; }
        let inv_mass = step.inverse_mass(a.body);
        if inv_mass <= 0.0 { return false; }
        // 0.749 rigid-position-size and FUZZ 861: grade the translation of the COM.
        // The lever arm for the pose row ends halfway between the attachment and its goal.
        let arm = point.as_dvec3() - a.centre.as_dvec3() + 0.5 * error;
        let cross = DMat3::from_cols(arm.cross(DVec3::X), arm.cross(DVec3::Y), arm.cross(DVec3::Z));
        let inertia = step.inverse_inertia(a.body).as_dmat3();
        let mass = DMat3::IDENTITY + (0.05 / f64::from(inv_mass)) * cross.transpose() * inertia * cross;
        let mean = (mass.x_axis.x + mass.y_axis.y + mass.z_axis.z) / 3.0;
        let regularized = mass + ((1.0 / 250.0 + 1e-7) * mean) * DMat3::IDENTITY;
        let det = regularized.determinant();
        if !det.is_finite() || det <= 0.0 { return false; }
        let correction = (regularized.inverse() * error.clamp_length_max(0.3)).as_vec3();
        super::super::rows::correction_requests_fine_step(a.linear / 240.0, correction)
    }

    /// A legacy BodyPosition's goal, which its ReachedTarget watches.
    pub fn body_position_goal(&self) -> Option<Vec3> {
        match self.goal { Goal::Position { world, parent: true, .. } => Some(world), _ => None }
    }

    pub fn retain_history(&mut self, previous: &Self) {
        if self.rigid != previous.rigid { return; }
        if let (Some(last), Some(impulse)) = (previous.twist_impulse, &mut self.twist_impulse) { *impulse = last; }
        if matches!(self.goal, Goal::Orientation { kind: AlignType::All, .. })
            && matches!(previous.goal, Goal::Orientation { kind: AlignType::All, .. }) {
            self.all_axes_tangents = previous.all_axes_tangents;
        }
    }

    pub fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>, pair: Pair, dt: f32) {
        let mut a = pair.driven;
        let target = pair.reference.filter(|_| self.two);
        let (error, at, mut basis, dimensions, sign) = match self.goal {
            Goal::Position { world, centre, parent } => {
                // In 0.747 reaction-offsets the centred drive stayed level while the reference
                // spun about its offset Attachment1 (0.000006 rad/s² RMS over 22 steps).
                if centre && !parent { a.pose.pos = a.centre; }
                let goal = target.map_or(world, |b| b.pose.pos);
                (goal - a.pose.pos, if parent { At::Centre } else { At::Points }, self.force_frame.basis(pair), 3, -1.0)
            }
            Goal::Orientation { world, kind, look_at } => {
                let goal = target.map_or(world, |b| b.pose.rot);
                if kind == AlignType::All {
                    (rotation_error(a.pose.rot, goal), At::Angular, Mat3::IDENTITY, 3, 1.0)
                } else {
                    let x = a.pose.rot.x_axis.normalize_or_zero();
                    let aim = if kind == AlignType::LookAt { target.map_or(look_at, |b| b.pose.pos) - a.pose.pos } else { goal.x_axis };
                    let Some(y) = aim.try_normalize() else { return };
                    let axis = x.cross(y);
                    let angle = axis.length().atan2(x.dot(y));
                    let normal = axis.try_normalize().unwrap_or(a.pose.rot.y_axis);
                    if kind == AlignType::LookAt {
                        // Each axis perpendicular to the line of sight can move the attachment as well
                        // as turn the body. The angular position error is 2 tan(angle/2).
                        let [_, t, u] = position_axes(y);
                        let denominator = 1.0 + x.dot(y);
                        let error = if (self.rigid && !step.next_generation) || denominator <= 0.0 { normal * angle } else { axis * (2.0 / denominator) };
                        (error, At::LineOfSight(y / aim.length()), Mat3::from_cols(t, u, y), 2, 1.0)
                    } else if kind == AlignType::Perpendicular {
                        // The perpendicular arm of 0.747 alignment has C=0.841003 and K=0.391161 at R=10.
                        (normal * (angle - std::f32::consts::FRAC_PI_2), At::Angular, Mat3::from_cols(normal, Vec3::ZERO, Vec3::ZERO), 1, -1.0)
                    } else if step.next_generation {
                        // 0.749 primary-axis-twist, PH3–7: both driven tangents follow the virtual
                        // PD with 2*tan(angle/2), including after reversing the initial twist.
                        let [_, tangent, other] = position_axes(x);
                        let denominator = 1.0 + x.dot(y);
                        let error = if denominator > 0.0 { axis * (2.0 / denominator) } else { normal * angle };
                        (error, At::Angular, Mat3::from_cols(tangent, other, y), 2, -1.0)
                    } else {
                        // On the resumed 0.747 primary-parallel arm, the spin tangent to the
                        // cone was zero within 0.000015 rad/s while spin about the goal remained.
                        (normal * angle, At::Angular, Mat3::from_cols(normal, y.cross(normal), y), 2, 1.0)
                    }
                }
            }
        };
        let motion = Axes { pair: Pair { driven: a, reference: target }, at, reaction: self.reaction };
        if dimensions == 3 && !basis.is_finite() { basis = Mat3::IDENTITY; }
        let axes = columns(basis);
        if self.rigid {
            if !error.is_finite() { return; }
            if matches!(self.goal, Goal::Position { .. }) {
                rigid_position(rows, motion, error, dt, step.next_generation);
                return;
            }
            if step.next_generation {
                // In the 0.749 rigidModes trace, Parallel closed 0.40374 radians
                // toward a 0.4-radian goal in one fine start. LookAt closed over 0.5.
                let full_error = matches!(self.goal, Goal::Orientation { kind: AlignType::Parallel | AlignType::LookAt, .. });
                let correction = if matches!(self.goal, Goal::Orientation { kind: AlignType::All, .. }) {
                    // The initial AllAxes residual is sin(12°) on a coarse start and
                    // sin(3°) on a fine start. At 0.0351083 rad it is 0.7 sin(angle).
                    let angle = error.length().min(std::f32::consts::FRAC_PI_2);
                    let cap = (720.0_f32.to_radians() * dt).sin();
                    error.normalize_or_zero() * (0.7 * angle.sin()).min(cap)
                } else if full_error { error } else { error.clamp_length_max(3.0_f32.to_radians()) };
                for &axis in &axes[..dimensions] {
                    let mut row = motion.row(axis, 0.0, [f32::NEG_INFINITY, f32::INFINITY]);
                    row.error = Some(-axis.dot(correction));
                    if full_error { row.position_cap = Some(f32::INFINITY); }
                    rows.push(row);
                }
                self.emit_twist(rows, motion, axes[2]);
                return;
            }
            // Studio 0.747 alignment: a rigid 30-degree goal advanced at 12.54808 rad/s
            // in the pose channel, while the reported angular velocity stayed zero.
            let correction = error.clamp_length_max(12.54808 * dt) / dt;
            for &axis in &axes[..dimensions] {
                let mut row = motion.row(axis, 0.0, [f32::NEG_INFINITY, f32::INFINITY]);
                row.position_target = Some(axis.dot(correction));
                rows.push(row);
            }
            return;
        }
        if step.next_generation && matches!(self.goal, Goal::Position { parent: false, .. }) && error.is_finite()
            && error.length() <= NEAR_GOAL {
            self.near_goal(step, rows, motion, &axes, error, dt);
            return;
        }
        let mut relative = motion.relative_speed();
        // 0.749 align-incoming-speed: the radial controller kept +3 studs/s toward
        // the goal and started from zero at −3, including on an already running drive.
        if step.next_generation && matches!((&self.goal, self.limit), (Goal::Position { .. }, Limit::Magnitude(_)))
            && error.dot(relative) < 0.0 {
            relative = Vec3::ZERO;
        }
        // At R = 150 and 200, two physical steps per frame predicted the measured
        // position acceleration to 0.00034% and 0.00009% RMS in the held-out take.
        let ticks = ((dt * 240.0).round() as usize).max(1);
        let wanted = if matches!(at, At::LineOfSight(_)) {
            // Studio 0.747 control-edge-cases: one P,D update per physical step predicts
            // the 36 held-out Adaptive intervals to 0.000112 rad/s². Four Fixed steps
            // reproduce the other clock. Spin about the sightline remains free.
            // Both 0.749 look-at-goal and control-edge-cases pairs fit the single
            // update within 4.3e-7 rad/s at PH3–14.
            let transverse = relative - basis.z_axis * basis.z_axis.dot(relative);
            transverse + (self.p * error - self.d * transverse) * dt
        } else { controller(error, relative, self.p, self.d, sign, dt / ticks as f32, ticks) };
        if let (Goal::Position { .. }, Limit::Magnitude(force)) = (&self.goal, self.limit) {
            // Studio 0.747 alignment, pos.offset: at frame 40 the radial and transverse
            // forces each reached 16, giving 22.6274 together. The transverse target was
            // zero. The resumed off-axis arm fits three separate caps to 0.000014 studs/s².
            let radial = error.normalize_or_zero();
            let axes = if radial == Vec3::ZERO { axes } else { position_axes(radial) };
            let speed = radial.dot(wanted).clamp(-self.speed, self.speed);
            Limit::PerAxis(Vec3::splat(force)).drive(step, rows, motion, &axes, Vec3::X * speed, dt);
            return;
        }
        if step.next_generation && matches!(self.goal, Goal::Orientation { kind: AlignType::All, .. })
            && let Some(n) = error.try_normalize() && let Limit::Magnitude(torque) = self.limit {
            // In both all-axes-torque-frame takes, the goal edit at PH20 selects
            // the prior tangent farther from the new rotation axis.
            let [a, b] = self.all_axes_tangents.unwrap_or([Vec3::Y, Vec3::Z]);
            let previous = if n.dot(a).abs() <= n.dot(b).abs() { a } else { b };
            let tangent = (previous - n * n.dot(previous)).normalize();
            let other = n.cross(tangent);
            self.all_axes_tangents = Some([tangent, other]);
            let speed = wanted.dot(n).clamp(-self.speed, self.speed);
            Limit::PerAxis(Vec3::splat(torque)).drive(step, rows, motion, &[n, tangent, other], Vec3::X * speed, dt);
            return;
        }
        let command = if matches!(at, At::Angular) && dimensions == 2 && !step.next_generation {
            Vec3::X * basis.x_axis.dot(wanted).clamp(-self.speed, self.speed)
        } else if matches!(at, At::Angular) && dimensions == 2 {
            let transverse = Vec3::new(basis.x_axis.dot(wanted), basis.y_axis.dot(wanted), 0.0);
            transverse.clamp_length_max(self.speed)
        } else {
            basis.transpose() * wanted.clamp_length_max(self.speed)
        };
        if let (Some(_), Limit::Magnitude(torque)) = (self.twist_impulse, self.limit) {
            // Studio 0.747 movers/primary-axis-twist: both tangents reached 16 together.
            // On signed cubes and a 2 × 4 × 6 body, axial friction used about 2% of the
            // preceding physical step’s resultant tangent impulse, opposing either twist sign.
            let first = rows.len();
            Limit::PerAxis(Vec3::splat(torque)).drive(step, rows, motion, &axes[..2], command, dt);
            if rows.len() == first + 2 { self.emit_twist(rows, motion, axes[2]); }
        } else {
            // Studio 0.749's four soft orientation modes report a bounded constraint
            // with zero coupled projections. Vector LinearVelocity reports one.
            let limit = match (step.next_generation, self.limit) {
                (true, Limit::Magnitude(torque)) => Limit::PerAxis(Vec3::splat(torque)),
                _ => self.limit,
            };
            limit.drive(step, rows, motion, &axes[..dimensions], command, dt);
        }
    }

    /// Studio 0.749 measure-contact/align-near-goal(-free), align-hold-gate and align-hold-release: within 0.010 stud of
    /// its goal (0.009985 switched, 0.010006 did not) a soft AlignPosition stops driving velocity (free Side006 vx exactly
    /// 0) and closes a fixed share of the error in the position stage: x error ratio 0.8008 per 1/60 frame in free space,
    /// 0.8187 against a floor, identical at Responsiveness 5-100 and MaxVelocity 0.001. MaxForce 1 against gravity never
    /// moves (its rows keep the force cap). At zero error it holds its point against contact push-out: 0.027387 on PH20
    /// 2.05 deep, where a free block climbs 0.566. A legacy BodyPosition does not (mover-deep-overlap-holds).
    /// The share is per physical step, not per second: align-near-goal-free's Side006 birth frame (four 1/240 starts)
    /// closed 0.5656, against 0.59 for 0.2 a start and 0.185 for 12/s; coarse frames close 0.1992.
    fn near_goal(&self, step: &Step<'_>, rows: &mut Vec<Row>, motion: Axes, axes: &[Vec3; 3], error: Vec3, dt: f32) {
        let shift = error * 0.2;
        let caps = match self.limit {
            Limit::Magnitude(force) => Vec3::splat(force),
            Limit::PerAxis(force) => force,
            Limit::Unlimited => Vec3::splat(f32::INFINITY),
        };
        let start = rows.len();
        for (i, &axis) in axes.iter().enumerate() {
            let cap = caps[i].max(0.0) * dt;
            if cap.is_nan() || cap <= 0.0 || !axis.is_finite() || axis == Vec3::ZERO { continue; }
            let mut row = motion.row(axis, 0.0, [-cap, cap]);
            row.error = Some(-shift.dot(axis));
            rows.push(row);
        }
        if let Limit::Magnitude(force) = self.limit && force.is_finite() && rows.len() - start > 1 {
            step.limit_magnitude(rows, start, force * dt);
        }
    }

    fn emit_twist(&self, rows: &mut Vec<Row>, motion: Axes, axis: Vec3) {
        let Some(previous) = self.twist_impulse else { return };
        let friction = 0.02 * previous;
        if friction > 0.0 && friction.is_finite() {
            // Both rigid-mode 0.749 traces add a separate force-bounded group
            // on Parallel once the transverse rows have carried an impulse.
            let mut row = motion.row(axis, 0.0, [-friction, friction]);
            row.block = 1;
            rows.push(row);
        }
    }
}

fn position_axes(radial: Vec3) -> [Vec3; 3] {
    let a = radial.abs();
    let seed = if a.x <= a.y && a.x <= a.z { Vec3::X } else if a.y <= a.z { Vec3::Y } else { Vec3::Z };
    let tangent = radial.cross(seed).normalize();
    [radial, tangent, radial.cross(tangent)]
}

// Studio 0.747 movers/legacy-default-gains matched BodyPosition within 0.000049 studs/s RMS.
// In movers/legacy-angular-gains the same limits predicted BodyGyro spin at D = 500, 700
// and 1250 within 0.0000016 rad/s RMS over six coarse steps following the second goal change.
fn legacy_gains(props: &Props<'_>) -> (f32, f32) {
    let d = props.number(props.k.d);
    let scale = if d > 384.0 { 384.0 / d } else { 1.0 };
    (props.number(props.k.p) * scale * scale, d * scale)
}

fn rigid_position(rows: &mut Vec<Row>, mut motion: Axes, error: Vec3, dt: f32, next_generation: bool) {
    // Both Studio 0.747 rigid-position-size modes oppose motion at the common midpoint.
    // At a transverse 24-stud gap the block spun at 0.0041241 rad/s on frame one.
    // A settled rigid-goal-edit arm moved 1.19826245 studs toward a 3-stud goal
    // in one 1/60 s start. The limit is 72 studs/s before the block conditions it.
    let midpoint = motion.pair.driven.pose.pos + 0.5 * error;
    motion.pair.driven.pose.pos = midpoint;
    if let Some(b) = &mut motion.pair.reference { b.pose.pos = midpoint; }
    // The 0.749 rigidPosition trace advanced 1.193787 studs over starts of
    // widths [4,1,1,1]. Its 0.3-stud cap applies to each physical start.
    let correction = error.clamp_length_max(if next_generation { 0.3 } else { 72.0 * dt });
    let target = correction / dt;
    let mut block = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| {
        let mut row = motion.row(axis, 0.0, [f32::NEG_INFINITY, f32::INFINITY]);
        if next_generation { row.error = Some(-correction.dot(axis)); }
        else { row.position_target = Some(target.dot(axis)); }
        row
    });
    Row::use_midpoint_block(&mut block);
    rows.extend(block);
}

pub(super) struct Gyro {
    goal: Mat3,
    max_acceleration: Vec3,
    p: f32,
    d: f32,
    pub first_start: bool,
}

impl Gyro {
    pub fn read(props: &Props<'_>) -> Self {
        let k = props.k;
        let (p, d) = legacy_gains(props);
        Self { goal: props.cframe().matrix3.into(), max_acceleration: props.vector(k.max_torque).max(Vec3::ZERO), p, d, first_start: true }
    }

    pub fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>, pair: Pair, dt: f32) {
        let a = pair.driven;
        let to_local = a.pose.rot.transpose();
        let goal = to_local * self.goal;
        // Studio 0.747 legacy-movers, after the off-axis kick: the body's target up vector
        // sets pitch and roll, and the target back vector sets yaw. The Fixed B elastic
        // cube fit to 0.00412 rad/s² RMS; a shortest-rotation signal gave 4.269.
        let error = Vec3::new(goal.y_axis.z, goal.z_axis.x, -goal.y_axis.x);
        // Both clock modes applied a 1/240-second P,D increment at each physical start.
        // On the 2 × 4 × 6 block the MaxTorque components 16, 8 and 4 capped angular
        // acceleration at those values. Doubling a capped cube's density preserved its spin.
        let delta = (self.p * error - self.d * (to_local * a.spin)) / 240.0;
        let limit = self.max_acceleration * dt;
        if step.next_generation {
            // Studio 0.749 adds three bounded angular rows. BodyGyro's per-axis
            // ceiling limits angular acceleration, including on the doubled-mass cube.
            let motion = Axes { pair, at: At::Angular, reaction: false };
            // In the 0.749 legacy-movers probe the damped cube's next spin
            // follows the freely decayed spin plus the pre-damping PD increment.
            let wanted = (to_local * a.spin) * (-0.051295 * dt).exp() + delta;
            // The registry adds the spin other movers' fixed impulses give this body in the same step to these targets
            // (`gyro_targets_follow_forces`).
            for (i, axis) in columns(a.pose.rot).into_iter().enumerate() {
                let cap = axis.dot(step.angular_impulse(a.body, axis)) * limit[i];
                if cap > 0.0 { rows.push(motion.row(axis, wanted[i], [-cap, cap])); }
            }
            return;
        }
        let increment = if std::mem::take(&mut self.first_start) {
            super::startup::initial_gyro_increment(delta, limit, dt, a.spin == Vec3::ZERO)
        } else {
            delta.clamp(-limit, limit)
        };
        let world_delta = a.pose.rot * increment;
        let impulse = step.angular_impulse(a.body, world_delta);
        Axes { pair, at: At::Angular, reaction: false }.apply(rows, impulse);
    }
}

fn rotation_error(orientation: Mat3, goal: Mat3) -> Vec3 {
    // alignment, 0.747: the world shortest rotation for Rx(30°) Rz(20°) predicted the
    // held-out acceleration within 0.0000122 rad/s² RMS over 28 frames.
    let relative = (Quat::from_mat3(&goal) * Quat::from_mat3(&orientation).conjugate()).normalize();
    (if relative.w < 0.0 { -relative } else { relative }).to_scaled_axis()
}

// Studio 0.747 alignment-gains: four 1/240 s virtual ticks predicted take B at R=5,10,20,40
// to 0.00058–0.00069% relative acceleration RMS. The cube advanced one frame at the final command.
// BodyPosition with P=64,D=16 gave 57.81055 e - 14.83508 v, independent of the cube's density.
// In the 0.749 movers-bounded probe this also predicted every subsequent coarse
// AlignPosition command within 9e-7 stud/s at R5 and R20 (both takes).
fn controller(mut error: Vec3, mut velocity: Vec3, p: f32, d: f32, sign: f32, dt: f32, ticks: usize) -> Vec3 {
    for _ in 0..ticks {
        let acceleration = p * error - d * velocity;
        error += sign * dt * velocity;
        velocity += dt * acceleration;
    }
    velocity
}

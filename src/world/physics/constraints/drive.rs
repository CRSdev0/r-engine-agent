use glam::{Mat3, Quat};
use super::super::rows::{Logged, Row};
use super::{Pair, Rows, angle, position};
use super::distance::{idle_limit, idle_limits_on};
use super::geometry::Scalar;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Drive {
    Free,
    Motor { velocity: f32, effort: f32, acceleration: f32 },
    Servo { goal: f32, effort: f32, speed: f32, response: f32 },
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Limits {
    pub lower: f32,
    pub upper: f32,
    pub restitution: f32,
}

fn wrapped(angle: f32) -> f32 {
    if angle.abs() <= std::f32::consts::PI { angle }
    else { (angle + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI }
}

impl Limits {
    fn value(&self, at: &Coordinate) -> f32 {
        if at.angular {
            let mid = 0.5 * (self.lower + self.upper);
            mid + wrapped(at.value - mid)
        } else { at.value }
    }

    pub fn emit(&self, at: &Coordinate, pair: &Pair, rows: &mut Rows<'_>) {
        if at.angular && self.upper - self.lower >= std::f32::consts::TAU { return; }
        let value = self.value(at);
        if pair.next_generation {
            let (upper, lower) = if at.angular { (Scalar::AngularUpper, Scalar::AngularLower) }
                else { (Scalar::LinearUpper, Scalar::LinearLower) };
            let engaged = at.limit(pair, value - self.upper, 1.0, self.restitution, upper, rows)
                | at.limit(pair, self.lower - value, -1.0, self.restitution, lower, rows);
            // Studio 0.749 keeps one row for the limit pair on every solve, engaged or not: nextgen-mech-fix/joint-rows'
            // two limited hinges are 19 constraints with 24 angular rows on every solve, where r-engine had 17 and 22 until a
            // limit engaged; servo-limit-start-slack's prismatic limit is a constraint of its own from frame 5 on.
            if !engaged && idle_limits_on() { rows.push(idle_limit(at.row, 2 + upper as u16)); }
            return;
        }
        if self.upper == self.lower {
            let mut row = at.row;
            row.position_target = Some(pair.correction(value - self.lower, at.angular));
            rows.push(row);
        } else if value >= self.upper {
            Self::stop(at, pair, value - self.upper, 1.0, self.restitution, rows);
        } else if value <= self.lower {
            Self::stop(at, pair, self.lower - value, -1.0, self.restitution, rows);
        }
    }

    pub fn stop(at: &Coordinate, pair: &Pair, excess: f32, sign: f32, restitution: f32, rows: &mut Rows<'_>) {
        let mut row = at.row;
        // Studio 0.747, servo-and-stops: rebounds on either rotated stop were
        // 0.49998–0.50000 of approach speed at restitution .5. In driven-joints
        // the hinge rested at 30.294 degrees and the slider at 1.00000072 stud.
        row.target = -sign * restitution * (sign * pair.velocity(&row)).max(0.0);
        if sign > 0.0 { row.max_impulse = 0.0; } else { row.min_impulse = 0.0; }
        row.position_target = Some(if at.angular {
            // Studio 0.747, servo-and-stops: the sine of the error beyond one degree
            // predicted twelve held-out hinge corrections within 4.52e-6 rad. The
            // cylindrical stop, socket cone and twist, and universal cone follow it too.
            let error = (excess - 1.0_f32.to_radians()).clamp(0.0, std::f32::consts::FRAC_PI_2);
            pair.angular_correction(-sign * 0.999331 * error.sin())
        } else {
            // Studio 0.747, rotated prismatic stops: an overrun of 0.03333 stud
            // rebounded without pose correction. After subtracting 0.05 stud,
            // two independent captures recovered 0.699216 and 0.699230 of the excess.
            -sign * 0.69922 * (excess - 0.05).max(0.0) / pair.dt
        });
        rows.push(row);
    }
}

pub(super) struct Coordinate {
    pub row: Row,
    pub value: f32,
    pub angular: bool,
}

impl Coordinate {
    /// Pushes the stop's row when it is engaged, and says whether it did.
    pub fn limit(&self, pair: &Pair, excess: f32, sign: f32, restitution: f32, scalar: Scalar, rows: &mut Rows<'_>) -> bool {
        let mut row = self.row;
        let outward = sign * pair.velocity(&row);
        // Studio 0.749, s23 jc_hLimitR: 4.7721° crosses the 5° bound at
        // full speed. The next start at 5.9645° rebounds from 4.9947 to
        // 2.4973 rad/s, inside the separate pose allowance of one degree.
        if excess < 0.0 { return false; }
        row.target = -sign * restitution * outward.max(0.0);
        if sign > 0.0 { row.max_impulse = 0.0; } else { row.min_impulse = 0.0; }
        // In both servo-and-stops takes, the sine predicts all six
        // above-margin angular rebounds within 5.4e-8 rad after the solve.
        // jc_pLimit's 0.166667-stud start removes 0.0116202 at its 0.1 stop.
        let correction = if self.angular {
            // Studio 0.749 articulated-stop-edits: an 85° hinge, twist or cone
            // closes by 41.8958° on the r3 edit. Cap the angle before taking its sine.
            let cap = 15.0_f32.to_radians() * pair.ticks as f32;
            (excess - 1.0_f32.to_radians()).clamp(0.0, cap).sin()
        } else {
            // Both rail classes close 2.72668 studs of a three-stud overrun on
            // that edit. A stop removes 70% beyond its allowance at each solve.
            let correction = 0.7 * (excess - 0.05).max(0.0);
            row.position_cap = Some(correction);
            correction
        };
        row.error = Some(sign * correction);
        if self.angular && idle_limits_on() { row.logged = Logged::AngularLimit; }
        rows.scalar(row, scalar);
        true
    }

    pub fn slide(pair: &Pair) -> Self {
        Self { row: pair.rail_row(pair.frames[0].rot.x_axis), value: position(pair.frames), angular: false }
    }

    pub fn angle(pair: &Pair, reference: Mat3) -> Self {
        Self { row: pair.angular(reference.x_axis), value: angle(reference, pair.frames[1].rot), angular: true }
    }

    pub fn twist(pair: &Pair) -> Self {
        let [a, b] = pair.frames.map(|frame| frame.rot);
        let rotation = Quat::from_mat3(&(a.transpose() * b));
        let value = wrapped(2.0 * rotation.x.atan2(rotation.w));
        // Studio 0.747, articulation-frames: the isolated lower twist impact at
        // frame 35 changed spin by (2.523,-0.279,1.341), along Attachment1.X.
        Self { row: pair.angular(b.x_axis), value, angular: true }
    }

    pub fn drive(&self, pair: &Pair, drive: Drive, limits: Option<Limits>, rows: &mut Rows<'_>) {
        let mut row = self.row;
        let speed = pair.velocity(&row);
        let (command, effort) = match drive {
            Drive::Free => (0.0, 0.0),
            Drive::Motor { velocity, effort, acceleration } => {
                // Studio 0.747, driven-joints: a 1.5 acceleration cap gave 1.49999
                // in both units. Two free cubes share a 4 rad/s command as -2,+2.
                let delta = acceleration * pair.dt;
                (speed + (velocity - speed).clamp(-delta, delta), effort)
            }
            Drive::Servo { goal, effort, speed: maximum, response } => {
                let mut error = match limits {
                    // Studio 0.749 NextGen: a servo aims at its goal even past a limit. A prismatic servo with goal 12
                    // above its upper limit holds 25.000 stud/s into the stop (fuzz-nextgen-cuts/servo-limit-start-*),
                    // and a hinge servo to 135° between ±60° starts at 14.5977 rad/s (seed-2083), not 60/135 of it.
                    Some(bounds) if pair.next_generation => goal - bounds.value(self),
                    Some(bounds) => goal.clamp(bounds.lower, bounds.upper) - bounds.value(self),
                    None if self.angular => wrapped(goal - self.value),
                    None => goal - self.value,
                };
                let mut command = speed;
                // Studio 0.747, driven-joints: four 1/240-s controller updates
                // predicted both R=45 servos within 0.00080% RMS acceleration.
                // The physical step advances at the final command.
                // Studio 0.749, s23 jc_hServo: this also reproduces all 14
                // physical starts within 2.4e-7 rad/s, including the two
                // unsaturated coarse commands of 1.929827 and 1.690088 rad/s.
                let h = pair.dt / pair.ticks as f32;
                for _ in 0..pair.ticks {
                    let acceleration = 0.25 * response * response * error - response * command;
                    error += h * command;
                    command += h * acceleration;
                }
                // Studio 0.749 counts an angular servo's row as linear, a motor's by its axis: hinge-actuators' two
                // motors and one servo are 10 linear and 11 angular rows where r-engine had 9 and 12 (servo-hinge-start-still).
                if self.angular && idle_limits_on() { row.logged = Logged::Linear; }
                (command.clamp(-maximum, maximum), effort)
            }
        };
        if effort > 0.0 {
            let budget = effort * pair.dt;
            row.min_impulse = -budget;
            row.max_impulse = budget;
            row.target = command;
            if pair.next_generation {
                rows.scalar(row, if self.angular { Scalar::AngularMotor } else { Scalar::LinearMotor });
            } else { rows.push(row); }
        }
        if let Some(bounds) = limits { bounds.emit(self, pair, rows); }
    }
}

use glam::{Vec2, Vec3};
use super::super::rows::{Row, Step};
use super::axes::{columns, At, Axes, Frame, Limit, Pair};
use super::{Kind, properties::Props};

pub(super) enum Target {
    Vector(Vec3),
    Plane { axes: [Vec3; 2], speed: Vec2 },
    Line { axis: Vec3, speed: f32 },
}

pub(super) struct Velocity {
    pub frame: Frame,
    target: Target,
    limit: Limit,
    at: At,
    reaction: bool,
    legacy: bool,
}

impl Velocity {
    pub fn read(kind: Kind, p: &Props<'_>) -> Self {
        let k = p.k;
        let angular = matches!(kind, Kind::AngularVelocity | Kind::BodyAngularVelocity);
        // Studio 0.747 control-edge-cases: the two Body velocity drives had identical clipped and
        // unclipped trajectories at P = 0, 0.01, 0.25, 1 and 16. The caps are per world axis.
        if matches!(kind, Kind::BodyVelocity | Kind::BodyAngularVelocity) {
            let goal = p.vector(if angular { k.angular_velocity } else { k.velocity });
            let cap = p.vector(if angular { k.max_torque } else { k.max_force });
            return Self { frame: Frame::World, target: Target::Vector(goal), limit: Limit::PerAxis(cap),
                at: if angular { At::Angular } else { At::Centre }, reaction: false, legacy: true };
        }
        let frame = p.frame(k.relative);
        if angular {
            // Studio 0.747 velocity-movers: after the reference turned 30°, MaxTorque 16 gave
            // (16,16,0) in that frame. Independent axis caps predict the held-out eight
            // Adaptive and eighteen Fixed intervals to 0.000038 and 0.000054 rad/s² RMS.
            return Self { frame, target: Target::Vector(p.vector(k.angular_velocity)), limit: Limit::PerAxis(Vec3::splat(p.number(k.max_torque))),
                at: At::Angular, reaction: frame == Frame::Second && p.boolean(k.reaction_torque), legacy: false };
        }
        let target = match p.choice(k.velocity_mode) {
            "Line" => Target::Line { axis: if frame == Frame::World { p.vector(k.line_direction).normalize_or_zero() } else { Vec3::X },
                speed: p.number(k.line_velocity) },
            "Plane" => {
                // movers/attachment-axes, both Studio 0.747 takes: a rotated Attachment0 drove +Y
                // on its primary axis and -X on its secondary, with authored tangents +Z and +X.
                let axes = if frame == Frame::World {
                    let x = p.vector(k.tangent0).normalize_or_zero();
                    let tangent = p.vector(k.tangent1);
                    [x, (tangent - x * tangent.dot(x)).normalize_or_zero()]
                } else { [Vec3::X, Vec3::Y] };
                Target::Plane { axes, speed: p.vector2(k.plane_velocity) }
            }
            _ => Target::Vector(p.vector(k.vector_velocity)),
        };
        // velocity-movers: MaxForce 16 drove (3,4,0) at (1.2,1.6,0) studs/s² for mass 8.
        // PerAxis drove (2,1,0) for caps (16,8,0). Line still used MaxForce with MaxAxesForce zero.
        let limit = if !p.boolean(k.limits_enabled) {
            Limit::Unlimited
        } else if p.choice(k.limit_mode) == "PerAxis" && !matches!(target, Target::Line { .. }) {
            Limit::PerAxis(if matches!(target, Target::Plane { .. }) { p.vector2(k.plane_force).extend(0.0) } else { p.vector(k.axes_force) })
        } else { Limit::Magnitude(p.number(k.max_force)) };
        // The off-centre WorldLine accelerated to vz=0.93797 and wx=2.06749 on the first
        // sample while the driven attachment reached approximately 3 studs/s.
        Self { frame, target, limit, at: At::Points, reaction: frame == Frame::Second && p.boolean(k.reaction_force), legacy: false }
    }

    /// Studio 0.749 measure-contact/mover-awake-rules (blocks born 0.5 stud into the floor): a LinearVelocity with a
    /// nonzero Vector or Plane target and MaxForce above zero keeps its body awake to PH120, even blocked at (0, −3, 0).
    /// MaxForce 0, Enabled false and a Line drive sleep with the VectorForce control on PH32. A drive relative to
    /// Attachment1 and an AngularVelocity sleep on PH53 instead (open: one extra window, not modelled).
    pub fn keeps_awake(&self) -> bool {
        let force = match self.limit { Limit::Unlimited => true, Limit::Magnitude(f) => f > 0.0, Limit::PerAxis(f) => f != Vec3::ZERO };
        let moving = match self.target { Target::Vector(v) => v != Vec3::ZERO, Target::Plane { speed, .. } => speed != Vec2::ZERO, Target::Line { .. } => false };
        !self.legacy && matches!(self.at, At::Points) && self.frame != Frame::Second && force && moving
    }

    /// A Vector or Plane drive at the attachment's points, not relative to Attachment1, holds the point in NextGen's
    /// position stage (`emit`).
    pub fn holds_point(&self) -> bool {
        matches!(self.at, At::Points) && self.frame != Frame::Second && matches!(self.target, Target::Vector(_) | Target::Plane { .. })
    }

    pub fn emit(&self, step: &Step<'_>, rows: &mut Vec<Row>, pair: Pair, dt: f32) {
        let basis = self.frame.basis(pair);
        let motion = Axes { pair, at: self.at, reaction: self.reaction };
        let first = rows.len();
        match self.target {
            Target::Vector(target) if self.legacy => self.limit.drive_legacy(step, rows, motion, &columns(basis), target, dt),
            Target::Vector(target) => self.limit.drive(step, rows, motion, &columns(basis), target, dt),
            Target::Line { axis, speed } => self.limit.drive(step, rows, motion, &[basis * axis], Vec3::new(speed, 0.0, 0.0), dt),
            Target::Plane { axes, speed } => self.limit.drive(step, rows, motion, &[basis * axes[0], basis * axes[1]], speed.extend(0.0), dt),
        }
        // Studio 0.749 zz-probe/plane-lv-* and plane-mv-lv-moving (CONSTRAINTS-B-O): a Plane birth
        // snap turns the body about a LinearVelocity's attachment, bit-identical at MaxForce 10, 1000 and unlimited and at
        // VectorVelocity 0 or 6; BodyVelocity and AngularVelocity leave the snap alone. The point rows hold in the position stage.
        // measure-contact/mover-deep-overlap-holds: held 2.05 studs into the floor at MaxForce 1, the block climbs 0.02741,
        // 0.02703, 0.02666 on PH20-22 where a free one climbs 0.5665. A Line drive does not hold: fuzz-reduce-c1/r1279-nocontact's
        // Plane birth snap matches Studio to 3.6e-4 stud free and misses by 1.4 studs held. mover-awake-rules: Vector (also
        // blocked, also MaxForce 0) and Plane drives hold, push-out 1.594e-2 on PH1 where Line, Enabled false and a
        // drive relative to Attachment1 climb 0.1496 like the VectorForce control.
        if step.next_generation && self.holds_point() {
            for row in &mut rows[first..] { if row.error.is_none() && row.position_target.is_none() { row.position_target = Some(0.0); } }
            // mover-awake-rules NoForce: MaxForce 0 holds exactly like MaxForce 1 (1.594e-2 on PH1) though it drives nothing.
            // Its rows get the smallest nonzero bounds: zero bounds would also pin them in the position stage.
            if rows.len() == first {
                let held = match self.target {
                    Target::Vector(_) => columns(basis),
                    Target::Plane { axes, .. } => [basis * axes[0], basis * axes[1], Vec3::ZERO],
                    Target::Line { .. } => [Vec3::ZERO; 3],
                };
                for axis in held.into_iter().filter(|axis| axis.is_finite() && *axis != Vec3::ZERO) {
                    let mut row = motion.row(axis, 0.0, [-f32::MIN_POSITIVE, f32::MIN_POSITIVE]);
                    row.position_target = Some(0.0);
                    rows.push(row);
                }
            }
        }
        // 0.747 control-edge-cases: after a nominal start from rest at 60 Hz, both legacy
        // drives reached 3.999974–3.999976 for a target of 4, then 4 at the next physical step.
        if self.legacy && !step.next_generation {
            for row in &mut rows[first..] { row.compliance = 0.0000064; }
        }
    }
}

use crate::reflection::{NameId, Reflection};
use glam::Vec3;
use super::super::rows::{ImplicitForce, Logged, Row};
use super::{Inputs, Pair, Rows, rope::Winch};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum DistanceKind { Spring, Rod, Rope, Torsion, Plane }

pub(super) struct DistanceKeys {
    pub length: NameId,
    rest: NameId,
    lower: NameId,
    upper: NameId,
    stiffness: NameId,
    damping: NameId,
    force: NameId,
    torque: NameId,
    angle0: NameId,
    angle1: NameId,
    angle: NameId,
    limited: NameId,
    bounce: NameId,
    winch: NameId,
    goal: NameId,
    speed: NameId,
    effort: NameId,
    response: NameId,
}

impl DistanceKeys {
    pub fn new(reflection: &Reflection) -> Self {
        let n = |name| reflection.name_id(name).expect("reflected constraint property");
        Self {
            length: n("Length"),
            rest: n("FreeLength"),
            lower: n("MinLength"),
            upper: n("MaxLength"),
            stiffness: n("Stiffness"),
            damping: n("Damping"),
            force: n("MaxForce"),
            torque: n("MaxTorque"),
            angle0: n("LimitAngle0"),
            angle1: n("LimitAngle1"),
            angle: n("MaxAngle"),
            limited: n("LimitsEnabled"),
            bounce: n("Restitution"),
            winch: n("WinchEnabled"),
            goal: n("WinchTarget"),
            speed: n("WinchSpeed"),
            effort: n("WinchForce"),
            response: n("WinchResponsiveness"),
        }
    }

    pub fn properties(&self) -> [NameId; 18] {
        [self.length, self.rest, self.lower, self.upper, self.stiffness, self.damping,
            self.force, self.torque, self.angle0, self.angle1, self.angle, self.limited, self.bounce,
            self.winch, self.goal, self.speed, self.effort, self.response]
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Gains { stiffness: f32, damping: f32, cap: f32 }

impl Gains {
    #[cfg(test)]
    pub(super) fn new(stiffness: f32, damping: f32, cap: f32) -> Self { Self { stiffness, damping, cap } }

    /// Whether a spring born `stretch` off its FreeLength takes CORE-O's stiff-spring birth schedule: stiffer than 200
    /// and not saturated, k·stretch <= MaxForce (a saturated row has no curvature to set the step rate).
    pub(super) fn stiff_birth(&self, stretch: f32) -> bool { self.stiffness > 200.0 && self.stiffness * stretch <= self.cap }
}

impl Pair {
    pub(super) fn length_axis(&self) -> Option<(f32, Vec3)> {
        let gap = self.gap();
        Some((gap.length(), gap.try_normalize()?))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum DistanceJoint {
    Spring { rest: f32, gains: Gains, travel: Option<[f32; 2]> },
    Torsion { gains: Gains, stop: Option<(f32, f32)> },
    Rope { length: f32, restitution: f32, winch: Option<Winch> },
    Rod { length: f32, cones: Option<[f32; 2]> },
    Plane,
}

/// Whether NextGen keeps a row for an inactive limit ([`idle_limit`]). `R_ENGINE_IDLE_LIMIT_ROWS=0` drops those rows again, as
/// r-engine did before: a rod cone or spring stop between its limits then has no row, and the trace counts rows as it did
/// before this rule (no `Logged::AngularLimit` or `Logged::Linear` marks, an idle limit's rows one constraint per owner).
pub(crate) fn idle_limits_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_IDLE_LIMIT_ROWS, &ON, |value| value != Some("0"))
}

/// The row Studio 0.749's Next Generation solver keeps for a limit while it is inactive: r-engine solves it as a fixed zero
/// impulse, so it moves nothing, and the trace counts it under its limit's constraint (`Logged::Idle`). `block` is the
/// block the engaged row would take, so it never shares a block penalty with a live row. Studio's slack rod cone row
/// moves nothing either (measure-constraints/rod-cone-slack, cones of 10 and 20 degrees crossed mid-step): with this
/// row r-engine's start state matches Studio's on all 26 solves and the cone is engaged on the same frames (f11, f14, f22).
/// A live slack row (target: the slack per step) catches the crossing a step early (f11 unilateral rows: Studio 1, r-engine 0),
/// and one that also keeps its penalty in the Hessian while slack is off from the first Newton step (inertial term
/// after: Studio 0.0123, r-engine 0.774).
pub(super) fn idle_limit(mut row: Row, block: u16) -> Row {
    row.min_impulse = 0.0;
    row.max_impulse = 0.0;
    row.error = None;
    row.position_cap = None;
    row.block = block;
    row.logged = Logged::Idle;
    row
}

// The unilateral solver projects positive impulses. An upper stop acts
// against the coordinate Jacobian and has negative C when penetrated.
pub(super) fn upper_stop(mut row: Row, excess: f32, target: f32) -> Row {
    for j in &mut row.jacobian {
        j.linear = -j.linear;
        j.angular = -j.angular;
    }
    row.min_impulse = 0.0;
    row.target = -target;
    row.error = Some(-excess);
    row
}

impl DistanceJoint {
    pub fn emit(self, pair: &Pair, rows: &mut Rows<'_>, winch_speed: f32) {
        match self {
            Self::Plane => super::plane::emit(pair, rows),
            Self::Rod { length: target, cones } => super::rod::emit(pair, rows, target, cones),
            Self::Spring { rest, gains, travel } => super::spring::emit(pair, rows, rest, gains, travel),
            Self::Torsion { gains, stop } => super::torsion_spring::emit(pair, rows, gains, stop),
            Self::Rope { length: limit, restitution, winch } => super::rope::emit(pair, rows, limit, restitution, winch, winch_speed),
        }
    }
}

impl Gains {
    /// Whether the spring can push at all: a zero MaxForce, or zero stiffness and damping, has no row.
    pub(super) fn live(self) -> bool { self.cap > 0.0 && (self.stiffness > 0.0 || self.damping > 0.0) }

    pub(super) fn emit(self, mut row: Row, extension: f32, rows: &mut Rows<'_>) {
        if self.live() {
            row.force = Some(ImplicitForce { extension, stiffness: self.stiffness, damping: self.damping, max_force: self.cap });
            rows.push(row);
        }
    }
}

impl DistanceKind {
    pub fn read(self, input: &Inputs<'_>) -> DistanceJoint {
        let keys = &input.keys.distance;
        let number = |name| input.number(name).max(0.0);
        let angle = |name| number(name).min(180.0).to_radians();
        let enabled = |name| input.state.dom.boolean(input.id, name) == Some(true);
        let gains = |cap| Gains { stiffness: number(keys.stiffness), damping: number(keys.damping), cap: number(cap) };
        let restitution = || number(keys.bounce).min(1.0);
        match self {
            Self::Spring => DistanceJoint::Spring { rest: number(keys.rest).max(0.1), gains: gains(keys.force),
                travel: enabled(keys.limited).then(|| {
                    let lo = number(keys.lower);
                    [lo, number(keys.upper).max(lo).max(0.1)]
                }) },
            Self::Rod => DistanceJoint::Rod { length: number(keys.length).max(super::rod::MIN_LENGTH),
                cones: enabled(keys.limited).then(|| [angle(keys.angle0), angle(keys.angle1)]) },
            Self::Rope => DistanceJoint::Rope { length: number(keys.length), restitution: restitution(),
                winch: enabled(keys.winch).then(|| Winch { goal: number(keys.goal), speed: number(keys.speed),
                    force: number(keys.effort), response: number(keys.response) }) },
            Self::Torsion => DistanceJoint::Torsion { gains: gains(keys.torque),
                stop: enabled(keys.limited).then(|| (angle(keys.angle), restitution())) },
            Self::Plane => DistanceJoint::Plane,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::Gains;

    // Studio 0.749: stepping-stiff-spring Block1 (k 50000, stretched 1, MaxForce infinite) takes the birth schedule;
    // Block2 (k 200) and the saturated 2037 cuts (k 5000 at 2 over MaxForce 1000, k 50000 over 100) do not.
    #[test]
    fn only_stiff_unsaturated_springs_take_the_birth_schedule() {
        let gains = |stiffness, cap| Gains { stiffness, damping: 0.0, cap };
        assert!(gains(50000.0, f32::INFINITY).stiff_birth(1.0));
        assert!(!gains(200.0, f32::INFINITY).stiff_birth(1.0));
        assert!(!gains(5000.0, 1000.0).stiff_birth(2.0));
        assert!(!gains(50000.0, 100.0).stiff_birth(2.0));
        assert!(gains(5000.0, 1000.0).stiff_birth(0.2));
    }
}

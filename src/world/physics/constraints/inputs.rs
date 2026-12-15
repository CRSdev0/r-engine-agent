use crate::{InstanceId, State, reflection::{EnumItemId, NameId, Reflection}};
use super::{Drive, Limits};

#[derive(Clone, Copy)]
pub(super) struct DriveNames {
    kind: NameId,
    velocity: NameId,
    acceleration: NameId,
    motor_effort: NameId,
    goal: NameId,
    speed: NameId,
    response: NameId,
    servo_effort: NameId,
}

/// A non-kinematic AnimationConstraint's properties (`super::animation`).
#[derive(Clone, Copy)]
pub(super) struct AnimationNames {
    pub kinematic: NameId,
    pub linear_strength: NameId,
    pub angular_strength: NameId,
    pub linear_damping: NameId,
    pub angular_damping: NameId,
    pub max_force: NameId,
    pub max_torque: NameId,
}

#[derive(Clone, Copy)]
pub(super) struct StopNames {
    enabled: NameId,
    lower: NameId,
    pub upper: NameId,
    bounce: NameId,
}

pub(super) struct Keys {
    pub distance: super::distance::DistanceKeys,
    pub ends: [NameId; 2],
    pub enabled: NameId,
    pub anchored: NameId,
    pub cframe: NameId,
    pub transform: NameId,
    pub part_motion: [NameId; 4],
    pub hinge: DriveNames,
    pub slide: DriveNames,
    pub cylinder: DriveNames,
    pub hinge_stops: StopNames,
    pub slide_stops: StopNames,
    pub cylinder_stops: StopNames,
    pub twist_stops: StopNames,
    pub inclination: NameId,
    pub friction: NameId,
    pub max_angle: NameId,
    pub animation: AnimationNames,
    /// A Rotate's Part0, Part1, C0 and C1 (articulated.rs `Kind::Rotate`)
    pub rotate: [NameId; 4],
    motor: EnumItemId,
    servo: EnumItemId,
}

impl Keys {
    pub fn new(r: &Reflection) -> Self {
        let n = |s| r.name_id(s).expect("reflected joint property");
        let hinge = DriveNames { kind: n("ActuatorType"), velocity: n("AngularVelocity"), acceleration: n("MotorMaxAcceleration"),
            motor_effort: n("MotorMaxTorque"), goal: n("TargetAngle"), speed: n("AngularSpeed"),
            response: n("AngularResponsiveness"), servo_effort: n("ServoMaxTorque") };
        let slide = DriveNames { kind: n("ActuatorType"), velocity: n("Velocity"), acceleration: n("MotorMaxAcceleration"),
            motor_effort: n("MotorMaxForce"), goal: n("TargetPosition"), speed: n("Speed"),
            response: n("LinearResponsiveness"), servo_effort: n("ServoMaxForce") };
        let cylinder = DriveNames { kind: n("AngularActuatorType"), acceleration: n("MotorMaxAngularAcceleration"), ..hinge };
        let hinge_stops = StopNames { enabled: n("LimitsEnabled"), lower: n("LowerAngle"), upper: n("UpperAngle"), bounce: n("Restitution") };
        Self { ends: [n("Attachment0"), n("Attachment1")], enabled: n("Enabled"), anchored: n("Anchored"), cframe: n("CFrame"), transform: n("Transform"),
            part_motion: [n("Velocity"), n("RotVelocity"), n("AssemblyLinearVelocity"), n("AssemblyAngularVelocity")],
            distance: super::distance::DistanceKeys::new(r),
            hinge, slide, cylinder, hinge_stops, slide_stops: StopNames { lower: n("LowerLimit"), upper: n("UpperLimit"), ..hinge_stops },
            cylinder_stops: StopNames { enabled: n("AngularLimitsEnabled"), bounce: n("AngularRestitution"), ..hinge_stops },
            twist_stops: StopNames { enabled: n("TwistLimitsEnabled"), lower: n("TwistLowerAngle"), upper: n("TwistUpperAngle"), ..hinge_stops },
            inclination: n("InclinationAngle"), friction: n("MaxFrictionTorque"), max_angle: n("MaxAngle"),
            animation: AnimationNames { kinematic: n("IsKinematic"), linear_strength: n("LinearStrength"),
                angular_strength: n("AngularStrength"), linear_damping: n("LinearDamping"), angular_damping: n("AngularDamping"),
                max_force: n("MaxForce"), max_torque: n("MaxTorque") },
            rotate: [n("Part0"), n("Part1"), n("C0"), n("C1")],
            motor: r.enum_item("ActuatorType", "Motor").expect("ActuatorType.Motor"),
            servo: r.enum_item("ActuatorType", "Servo").expect("ActuatorType.Servo") }
    }

    pub fn properties(&self) -> Vec<NameId> {
        let mut names = self.distance.properties().to_vec();
        names.extend([self.enabled, self.anchored, self.cframe, self.transform, self.inclination, self.friction, self.max_angle]);
        names.extend(self.ends);
        names.extend(self.part_motion);
        for d in [self.hinge, self.slide, self.cylinder] {
            names.extend([d.kind, d.velocity, d.acceleration, d.motor_effort, d.goal, d.speed, d.response, d.servo_effort]);
        }
        for s in [self.hinge_stops, self.slide_stops, self.cylinder_stops, self.twist_stops] {
            names.extend([s.enabled, s.lower, s.upper, s.bounce]);
        }
        if super::animation::animcon_phys() {
            let a = self.animation;
            names.extend([a.kinematic, a.linear_strength, a.angular_strength, a.linear_damping, a.angular_damping, a.max_force, a.max_torque]);
        }
        if super::articulated::rotate_hinge() {
            names.extend(self.rotate);
        }
        names.sort_unstable();
        names.dedup();
        names
    }
}

pub(super) struct Inputs<'a> {
    pub keys: &'a Keys,
    pub state: &'a State,
    pub id: InstanceId,
}

impl Inputs<'_> {
    pub fn number(&self, key: NameId) -> f32 {
        self.state.dom.number(self.id, key).filter(|n| !n.is_nan()).unwrap_or(0.0) as f32
    }

    pub fn drive(&self, keys: DriveNames, angular: bool) -> Drive {
        let kind = self.state.dom.raw_get(self.id, keys.kind).and_then(crate::value::Value::as_enum);
        if kind == Some(self.keys.motor) {
            Drive::Motor { velocity: self.number(keys.velocity), effort: self.number(keys.motor_effort).max(0.0),
                acceleration: self.number(keys.acceleration).max(0.0) }
        } else if kind == Some(self.keys.servo) {
            let goal = self.number(keys.goal);
            Drive::Servo { goal: if angular { goal.to_radians() } else { goal }, speed: self.number(keys.speed).abs(),
                response: self.number(keys.response).max(0.0), effort: self.number(keys.servo_effort).max(0.0) }
        } else { Drive::Free }
    }

    pub fn limits(&self, keys: StopNames, angular: bool) -> Option<Limits> {
        if self.state.dom.boolean(self.id, keys.enabled) != Some(true) { return None; }
        let coordinate = |key| if angular { self.number(key).to_radians() } else { self.number(key) };
        let lower = coordinate(keys.lower);
        Some(Limits { lower, upper: coordinate(keys.upper).max(lower), restitution: self.number(keys.bounce).clamp(0.0, 1.0) })
    }

    pub fn cone(&self, upper: NameId) -> Option<(f32, f32)> {
        let stops = self.keys.hinge_stops;
        (self.state.dom.boolean(self.id, stops.enabled) == Some(true))
            .then(|| (self.number(upper).clamp(0.0, 180.0).to_radians(), self.number(stops.bounce).clamp(0.0, 1.0)))
    }
}

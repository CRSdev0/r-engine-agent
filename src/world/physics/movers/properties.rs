use glam::{Affine3A, Vec2, Vec3};
use crate::{InstanceId, NameId, Reflection, State, Value};
use crate::world::frame;
use super::axes::Frame;

macro_rules! properties {
    ($($field:ident = $name:literal),+ $(,)?) => {
        pub(super) struct Keys { $(pub $field: NameId),+ }
        impl Keys {
            pub fn new(r: &Reflection) -> Self {
                Self { $($field: r.name_id($name).unwrap_or(NameId::MAX)),+ }
            }
            pub fn inputs(&self) -> Vec<NameId> {
                let mut names: Vec<_> = [$(self.$field),+].into_iter().filter(|&key| key != NameId::MAX).collect();
                names.sort_unstable();
                names.dedup();
                names
            }
        }
    };
}

properties! {
    attachment0 = "Attachment0", attachment1 = "Attachment1", enabled = "Enabled", anchored = "Anchored",
    cframe = "CFrame", transform = "Transform", mode = "Mode", relative = "RelativeTo", centre = "ApplyAtCenterOfMass",
    vector_velocity = "VectorVelocity", velocity_mode = "VelocityConstraintMode", line_direction = "LineDirection",
    line_velocity = "LineVelocity", plane_velocity = "PlaneVelocity", tangent0 = "PrimaryTangentAxis", tangent1 = "SecondaryTangentAxis",
    max_force = "MaxForce", max_torque = "MaxTorque", limits_enabled = "ForceLimitsEnabled", limit_mode = "ForceLimitMode",
    axes_force = "MaxAxesForce", plane_force = "MaxPlanarAxesForce", reaction_force = "ReactionForceEnabled", reaction_torque = "ReactionTorqueEnabled",
    velocity = "Velocity", angular_velocity = "AngularVelocity", responsiveness = "Responsiveness", rigidity = "RigidityEnabled",
    max_velocity = "MaxVelocity", max_spin = "MaxAngularVelocity", force_relative = "ForceRelativeTo", align_type = "AlignType",
    primary_only = "PrimaryAxisOnly", position = "Position", p = "P", d = "D",
    force = "Force", torque = "Torque", magnitude = "Magnitude", inverse_square = "InverseSquareLaw", location = "Location",
    target = "Target", target_offset = "TargetOffset", target_radius = "TargetRadius", max_thrust = "MaxThrust", max_speed = "MaxSpeed",
    turn_p = "TurnP", turn_d = "TurnD", cartoon = "CartoonFactor",
    reached = "ReachedTarget", linear_motion = "AssemblyLinearVelocity", angular_motion = "AssemblyAngularVelocity",
    rot_velocity = "RotVelocity",
}

pub(super) struct Props<'a> {
    pub state: &'a State,
    pub r: &'a Reflection,
    pub id: InstanceId,
    pub k: &'a Keys,
}

impl Props<'_> {
    fn value(&self, name: NameId) -> Option<&Value> { self.state.dom.raw_get(self.id, name) }
    pub fn boolean(&self, name: NameId) -> bool { self.state.dom.boolean(self.id, name).unwrap_or(false) }
    pub fn number(&self, name: NameId) -> f32 { self.state.dom.number(self.id, name).unwrap_or(0.0) as f32 }
    pub fn vector(&self, name: NameId) -> Vec3 { self.value(name).and_then(frame::vector_of).unwrap_or(Vec3::ZERO) }
    pub fn vector2(&self, name: NameId) -> Vec2 {
        self.value(name).and_then(Value::as_vector2).map_or(Vec2::ZERO, |v| Vec2::new(v.x, v.y))
    }
    pub fn cframe(&self) -> Affine3A { frame::affine_of(self.value(self.k.cframe)) }
    pub fn reference(&self, name: NameId) -> Option<InstanceId> {
        self.value(name).and_then(Value::as_instance).filter(|&id| self.state.dom.get(id).is_some())
    }
    pub fn choice(&self, name: NameId) -> &str {
        self.value(name).and_then(Value::as_enum).map_or("", |id| self.r.enum_item_info(id).name.as_ref())
    }
    pub fn frame(&self, name: NameId) -> Frame {
        match self.choice(name) { "Attachment0" => Frame::First, "Attachment1" => Frame::Second, _ => Frame::World }
    }
}

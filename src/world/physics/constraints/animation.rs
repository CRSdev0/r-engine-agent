//! A non-kinematic AnimationConstraint in the Next Generation solver: a soft weld that pulls Attachment1 toward
//! Attachment0·Transform, as a spring-damper on each of three point and three angular rows whose impulse MaxForce and
//! MaxTorque cap (`Pair::soft_lock`). A kinematic one is a rigid joint of world/joints.rs and emits nothing here.
use glam::{Mat3, Vec3};
use super::super::collide::Pose;
use super::{Inputs, Pair, Rows, geometry::Soft};

/// R_ENGINE_ANIMCON_PHYS=0: a non-kinematic AnimationConstraint holds nothing, as before: no rows and no island link.
pub(super) fn animcon_phys() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_ANIMCON_PHYS, &ON, |value| value != Some("0"))
}

/// The angular frequency of Strength 1: Studio 0.749 measure-constraints/animation-joint's elastic arm (Strength 0.02,
/// Damping 0) accelerates by −56.849·x per 1/60 s step on every frame, (2π·60·0.02)², and its 0.04 arm by four times that.
/// nextgen-triage/animation-constraint-pull's 240 Hz solves use the same ω: their rows start at −52.788 stud/s for a
/// 0.5-stud offset (Studio's logged feasibility 0.21995 at h = 1/240), which 2π·60 gives and 2π·240 does not.
const STRENGTH_FREQUENCY: f32 = 2.0 * std::f32::consts::PI * 60.0;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Animation {
    offset: Vec3,
    turn: Mat3,
    linear: Soft,
    angular: Soft,
}

impl Animation {
    /// None for a kinematic constraint.
    pub fn read(input: &Inputs<'_>) -> Option<Self> {
        let keys = input.keys.animation;
        if input.state.dom.boolean(input.id, keys.kinematic) == Some(true) { return None; }
        let transform = crate::world::frame::affine_of(input.state.dom.raw_get(input.id, input.keys.transform));
        // Studio 0.749 animation-joint: Damping 1 is critical (the soft arm's −acc = K·x + 2ω·v on every frame).
        let soft = |strength: f32, damping: f32, cap: f32| {
            let omega = STRENGTH_FREQUENCY * strength.max(0.0);
            Soft { stiffness: omega * omega, damping: 2.0 * damping.max(0.0) * omega, cap: cap.max(0.0) }
        };
        Some(Self {
            offset: transform.translation.into(),
            turn: Mat3::from(transform.matrix3),
            linear: soft(input.number(keys.linear_strength), input.number(keys.linear_damping), input.number(keys.max_force)),
            angular: soft(input.number(keys.angular_strength), input.number(keys.angular_damping), input.number(keys.max_torque)),
        })
    }

    pub fn emit(&self, pair: &Pair, rows: &mut Rows<'_>) {
        // The goal is Attachment0·Transform, as a Motor6D's Part0·C0·Transform (animation-joint's arms settle at the
        // reference's CFrame·Transform after the PH65 write).
        let goal = pair.frames[0].compose(Pose { pos: self.offset, rot: self.turn });
        pair.soft_lock(goal, self.linear, self.angular, rows);
    }
}

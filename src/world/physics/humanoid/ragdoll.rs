//! Studio 0.747 death-collision measured the public collision flags and struck
//! each body part with a separately filtered witness, before and after death.
use crate::{Engine, InstanceId, instance, value::Value, world::{humanoid, joints}};

const R6: &[&[u8]] = &[b"Torso", b"Left Arm", b"Right Arm", b"Left Leg", b"Right Leg"];
const R15: &[&[u8]] = &[b"UpperTorso", b"LowerTorso", b"LeftUpperArm", b"LeftLowerArm", b"LeftHand",
    b"RightUpperArm", b"RightLowerArm", b"RightHand", b"LeftUpperLeg", b"LeftLowerLeg", b"LeftFoot",
    b"RightUpperLeg", b"RightLowerLeg", b"RightFoot"];

/// Whether a rig of either type has a limb of this name.
pub(in crate::world) fn is_limb(name: &[u8]) -> bool {
    name == b"Head" || R6.contains(&name) || R15.contains(&name)
}

/// The limbs of a rig whose collision flags its Humanoid sets: all but the head and the root.
pub(in crate::world) fn limbs(r15: bool) -> &'static [&'static [u8]] {
    if r15 { R15 } else { R6 }
}

/// Sets the flag of the limb `part` inside the write that made it one, unsignalled: the torso's on, the others' when `all` collide. A
/// part of no limb's name in this type of rig keeps its own (Studio 0.747 and 0.749, a server and a client:
/// measure-humanoid/limb-choice r6-*, r15-* and limb-*, dead-head-triggers dead-new-limbs).
pub(in crate::world) fn flag_limb(engine: &Engine, state: &mut crate::State, part: InstanceId, r15: bool, all: bool) {
    let Some(collide) = engine.reflection.name_id("CanCollide") else { return };
    let name = state.dom.at(part).name.clone();
    if !limbs(r15).contains(&name.as_bytes()) { return; }
    let collidable = all || matches!(name.as_bytes(), b"Torso" | b"LowerTorso" | b"UpperTorso");
    if state.dom.boolean(part, collide) != Some(collidable) {
        instance::raw_set_unsignalled(state, &engine.reflection, &engine.hooks.borrow(), part, collide, Value::Bool(collidable));
    }
}

pub(in crate::world) fn set_collisions(engine: &Engine, id: InstanceId, root: InstanceId, r15: bool, new_state: u8) {
    let reflection = &engine.reflection;
    let Some(collide) = reflection.name_id("CanCollide") else { return };
    let mut state = engine.state.borrow_mut();
    let hooks = engine.hooks.borrow();
    // dead-speed-reentry: with joints intact the requested Running frame
    // restored the walking mask before its callback, even at zero Health.
    let walking = matches!(new_state, humanoid::GETTING_UP | humanoid::RUNNING);
    // No state sets the head. authored-recovery left a noncolliding one alone
    // in Ragdoll and GettingUp, dead-head-edges keep-false-before-death in a
    // death that kept the joints; humanoid.rs corpses gives it back after one
    // that broke them. GettingUp restored torso/limb flags before StateChanged,
    // including when a script had changed the flags in held Ragdoll.
    for &name in limbs(r15) {
        if let Some(part) = humanoid::limb_of(&state, reflection, id, name) {
            flag_limb(engine, &mut state, part, r15, !walking);
        }
    }
    if walking { return; }
    // In death-collision only the separated root signalled CanCollide before Died.
    let torso = humanoid::limb_of(&state, reflection, id, if r15 { b"LowerTorso" } else { b"Torso" });
    let joined = torso.is_some_and(|t| joints::root_part(&mut state, reflection, t) == joints::root_part(&mut state, reflection, root));
    if !joined && state.dom.boolean(root, collide) != Some(true) {
        instance::raw_set(&mut state, reflection, &hooks, root, collide, Value::Bool(true));
    }
}

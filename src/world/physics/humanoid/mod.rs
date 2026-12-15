//! The legacy Humanoid supplies inputs and owns events before Stepped. This source
//! reads those inputs after PreSimulation and applies impulses to the same bodies as contacts.
mod activity;
mod floor;
mod climb;
mod motion;
pub(in crate::world) mod ragdoll;
pub(in crate::world) mod scale;
pub(in crate::world) mod seat;
pub(super) mod steady;
pub(super) mod walk;
pub(super) mod translation;
#[cfg(test)]
mod tests;

use std::{cell::RefCell, rc::Rc};
use glam::Vec3;
use crate::{Engine, InstanceId, NameId, Reflection, State, instance, reflection::EnumItemId, value::Value};
use crate::world::{frame, humanoid as state_machine};
use super::rows::{self, BodyId, Jacobian, Row, Step};
use super::collide::Pose;
use floor::{Footprint, Sensor, Surface};
use state_machine::{CLIMBING, DEAD, FALLING_DOWN, FLYING, FREEFALL, GETTING_UP, JUMPING, LANDED, PHYSICS, PLATFORM_STANDING, RAGDOLL, RUNNING, SEATED, SWIMMING};

pub(in crate::world) type Handle = Rc<RefCell<Controllers>>;

struct Names {
    size: NameId, hip: NameId, walk_speed: NameId, auto_rotate: NameId, slope: NameId,
    material: NameId, floor: NameId, air: EnumItemId, gravity: NameId, group: NameId,
    seat: crate::ClassId, vehicle_seat: crate::ClassId, truss: crate::ClassId,
    velocity: NameId, angular_velocity: NameId, running: NameId, climbing: NameId,
    evaluate: NameId,
}

impl Names {
    fn new(r: &Reflection) -> Option<Self> {
        Some(Self { size: r.name_id("Size")?, hip: r.name_id("HipHeight")?, walk_speed: r.name_id("WalkSpeed")?,
            auto_rotate: r.name_id("AutoRotate")?, slope: r.name_id("MaxSlopeAngle")?, material: r.name_id("Material")?,
            floor: r.name_id("FloorMaterial")?, air: r.enum_item("Material", "Air")?, gravity: r.name_id("Gravity")?, group: r.name_id("CollisionGroupId")?,
            seat: r.class_id("Seat")?, vehicle_seat: r.class_id("VehicleSeat")?, truss: r.class_id("TrussPart")?,
            velocity: r.name_id("AssemblyLinearVelocity")?, angular_velocity: r.name_id("AssemblyAngularVelocity")?,
            running: r.name_id("Running")?, climbing: r.name_id("Climbing")?,
            evaluate: r.name_id("EvaluateStateMachine")?,
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(in crate::world) struct WalkInput {
    pub direction: Vec3,
    pub strength: f32,
}

impl WalkInput {
    fn scaled(self) -> Vec3 { self.direction * self.strength }

    fn velocity(self, speed: f32) -> Vec3 {
        // All eight velocity-rounding inputs distinguished this multiplication order.
        (self.direction * speed) * self.strength
    }
}

/// Accepted input captured at the Humanoid's state step. Script writes in PreSimulation
/// first drive the rig on the next frame, as in measure-humanoid/walking and jump-arc.
pub(in crate::world) struct Input {
    pub id: InstanceId, pub root: InstanceId, pub state: u8, pub can_support: bool, pub walk: WalkInput,
    pub legs: [Option<InstanceId>; 2], pub is_r15: bool, pub power_mode: bool, pub jump: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct Drive {
    root: InstanceId, state: u8, can_support: bool, walk: WalkInput, speed: f32, size: Vec3,
    clearance: f32, rotates: bool, slope_cos: f32, launch: f32, is_r15: bool, gravity: f32,
}

impl Drive {
    fn driven(self) -> bool { !matches!(self.state, DEAD | PHYSICS | SEATED | PLATFORM_STANDING | RAGDOLL | FALLING_DOWN) }

    fn material_reach(self, tracking: bool) -> f32 {
        material_reach(self.is_r15, tracking, self.clearance, self.size.y)
    }
}

fn material_reach(is_r15: bool, tracking: bool, clearance: f32, root_height: f32) -> f32 {
    // vertical-reach and reach-dimensions: acquisition and retention differed
    // on both rigs. These fits include short and tall roots and changed R6 legs.
    let (target, root) = match (is_r15, tracking) {
        (false, false) => (1.4, -0.05),
        (false, true) => (1.8, -0.25),
        (true, false) => (1.4, 0.6),
        (true, true) => (1.8, 0.4),
    };
    target * clearance + root * root_height
}

#[derive(Clone, Copy, Default)]
pub(in crate::world) struct Feedback {
    ground: bool,
    airborne: f32,
    age: f32,
    speed: f32,
    spin: f32,
    upright: f32,
    sampled: bool,
    pub(in crate::world) seat: Option<InstanceId>,
    pub(in crate::world) ladder: bool,
    /// Running may enter Climbing on this step (HUMANOID-O's NextGen cadence: every third Humanoid step).
    ladder_due: bool,
}

impl Feedback {
    pub(in crate::world) fn next(self, state: u8, disabled: u32) -> Option<u8> {
        // Studio 0.747 state-requests, ordered state-transitions, ledge-to-floor and E09:
        // the upright trip lasted 2.996–3.029 s. Landed occupied two 60-Hz steps in E09.
        let to = match state {
            RUNNING | FREEFALL if self.ladder && (self.ladder_due || state == FREEFALL) && disabled & (1 << CLIMBING) == 0 => CLIMBING,
            FALLING_DOWN if self.age >= 3.0 - 1e-5 => GETTING_UP,
            // ragdoll-threshold: either speed at 1 recovered, 1.005 held. Two 0.8
            // components on one vector held, but separate linear and angular 0.8s recovered.
            RAGDOLL if self.speed <= 1.0 && self.spin <= 1.0 => GETTING_UP,
            // Both unsupported ragdoll-threshold controls recovered to Running one
            // sample after GettingUp. They returned to Freefall on the following sample.
            GETTING_UP if self.upright > 0.0 => RUNNING,
            JUMPING => FREEFALL,
            FREEFALL if self.ground => LANDED,
            LANDED if self.age >= 1.0 / 30.0 - 1e-6 => RUNNING,
            RUNNING if self.sampled && !self.ground && self.airborne >= 0.1 => FREEFALL,
            FLYING if self.ground => RUNNING,
            SWIMMING => GETTING_UP,
            CLIMBING if !self.ladder => RUNNING,
            _ => return None,
        };
        (disabled & (1 << to) == 0).then_some(to)
    }
}

struct Rig {
    id: InstanceId,
    holder: InstanceId,
    drive: Drive,
    sensor: Sensor,
    feedback: Feedback,
    launch_pending: bool,
    jumped_from_climb: bool,
    floor: Option<EnumItemId>,
    material_frame: Option<u64>,
    walk_plane: Option<floor::WalkPlane>,
    saw_air: bool,
    touchdown_brake: bool,
    /// The planar walk target of the last step with traction (HUMANOID-O's NextGen air rule).
    floor_target: Option<Vec3>,
    in_range: bool,
    floor_part: Option<InstanceId>,
    sensed_floor: Option<InstanceId>,
    floor_offset: Vec3,
    floor_velocity: Vec3,
    /// The floor part's velocity when the Humanoid step ran (frame, part, linear, angular): HUMANOID-O's NextGen belt rule.
    latched_floor: Option<(u64, InstanceId, Vec3, Vec3)>,
    /// The live floor velocity at the contact point minus the latched one, along which the floor rows are corrected.
    floor_lag: Vec3,
    planar_floor_velocity: Vec3,
    relative: Vec3,
    support_speed: Option<f32>,
    impulse_lift: Option<(usize, Option<InstanceId>, f32)>,
    lowering: Option<InstanceId>,
    onset: bool,
    pair_speed: Option<f32>,
    /// The HipHeight the controller last read (NextGen pairs: only a changed value holds 240 Hz).
    hip: f32,
    turning: motion::Turning,
    settings_dirty: bool,
    input_frame: u64,
    changed: bool,
    reported_speed: f32,
    binding: activity::Binding,
    first_observation: Option<(floor::Observation, Option<climb::Ladder>)>,
    /// The parts of the rider's body at its latest emission, and those of the frame before (`held_parts`).
    own_parts: Vec<InstanceId>,
    held_parts: Vec<InstanceId>,
    parts_frame: Option<u64>,
    /// Humanoid steps since the controller took the rig or its state last changed, whether it has stepped,
    /// and whether its last physics step was NextGen.
    steps: u32,
    stepped: bool,
    next_generation: bool,
    /// The rig had a floor material at its latest Humanoid step.
    floor_at_step: bool,
}

impl Rig {
    fn change_state(&mut self, next: u8) {
        self.feedback.age = 0.0;
        if motion::climb_cadence_reset_enabled() { self.steps = 0; }
        self.launch_pending = next == JUMPING;
        self.jumped_from_climb = self.drive.state == CLIMBING && next == JUMPING;
        self.turning.reset();
    }

    fn sampled_lift(&mut self, incoming: Option<rows::IncomingImpulse>, floor: Option<Surface>, lift: f32) -> f32 {
        let Some(sample) = incoming else { self.impulse_lift = None; return lift };
        let part = floor.map(|s| s.part);
        if let Some((tick, support, height)) = self.impulse_lift
            && tick == sample.start_tick && support == part { return height; }
        self.impulse_lift = Some((sample.start_tick, part, lift));
        lift
    }

    /// NextGen (HUMANOID-O, Studio 0.749): Studio senses the floor at the Humanoid step, before PreSimulation, and the
    /// support keeps that floor for the frame. A limb freed from the root's assembly in PreSimulation becomes a floor
    /// only from the next frame. drive-rebuild-probe limbscol: the rig on its freed, socketed legs rose +0.161 at
    /// f30, the frame of the rebuild, and +18.2 at f31. socket-ragdoll: no kick at all at f22, where PlatformStand,
    /// written with the rebuild, stops the support before the legs can carry it. Off with
    /// R_ENGINE_HUMANOID_O_SENSE_FRAME=0.
    fn hold_parts(&mut self, step: &Step<'_>, body: BodyId) {
        let frame = step.state.sched.frame;
        if self.parts_frame != Some(frame) {
            let previous = self.parts_frame == Some(frame.wrapping_sub(1));
            std::mem::swap(&mut self.held_parts, &mut self.own_parts);
            if !(previous && step.next_generation && motion::sense_frame_enabled()) { self.held_parts.clear(); }
            self.parts_frame = Some(frame);
        }
        let parts = step.parts(body);
        self.own_parts.clear();
        self.own_parts.extend_from_slice(parts);
        self.held_parts.retain(|p| !parts.contains(p));
    }

    fn observe(&self, step: &Step<'_>, body: BodyId, pose: Pose) -> (floor::Observation, Option<climb::Ladder>) {
        let drive = self.drive;
        // All 784 inside/outside preparations in climb-attach-range agreed.
        // Turning the root away prevented attachment even when Move pointed in.
        let climbs = matches!(drive.state, CLIMBING | RUNNING | FREEFALL);
        let front = if climbs { climb::reach(drive.is_r15, true) } else { 0.0 };
        // The zero-HipHeight R15 fixture remained in Freefall even while its torso
        // was resting on the slab (standing-dimensions, both roles).
        let senses = !matches!(drive.state, PHYSICS | SEATED | PLATFORM_STANDING)
            && (drive.state != DEAD || self.material_frame != Some(step.state.sched.frame))
            && (!drive.is_r15 || drive.clearance > drive.size.y * 0.5);
        let reach = drive.material_reach(true).max(drive.clearance);
        let footprint = Footprint::from_pose(pose, drive.size, reach, front);
        let observation = if senses && reach > 0.0 {
            let can_step = drive.state == RUNNING && self.support_speed.is_some();
            let direction = drive.walk.scaled();
            let sample_walk = drive.state == RUNNING && direction != Vec3::ZERO && self.material_frame != Some(step.state.sched.frame);
            footprint.sense(step, body, self.sensor, &self.held_parts, direction.normalize_or_zero(), can_step, sample_walk)
        } else { floor::Observation::default() };
        let ladder = if observation.possible_ladder || drive.state == CLIMBING || !senses && climbs {
            // The slit sweeps held the upright root at its standing clearance.
            // A rising character can face a different partition later in the same frame.
            // NextGen (HUMANOID-O): the stations hang from the floor, so a root an impact tipped or pressed a little low still
            // samples: climbing-slit-contact lane 300 entered Climbing at f58 tipped ~0.003 rad and 0.0018 stud low. A risen
            // root does not: climbing-slit-probe-facing's rigs left Climbing one or two frames after it lifted them.
            // R_ENGINE_HUMANOID_O_CADENCE=0 turns this off with the cadence.
            let tipped_ok = step.next_generation && climb::wide_samples_enabled() && motion::climb_cadence_enabled();
            let sample_floor = observation.wall_floor.filter(|&y| {
                let rise = pose.pos.y - y - drive.clearance;
                !drive.is_r15 && drive.state != FREEFALL && drive.can_support && if tipped_ok {
                    pose.rot.y_axis.y >= 0.99999 && (-0.0025..=0.0001).contains(&rise)
                } else { pose.rot.y_axis.y == 1.0 && rise.abs() <= 0.0001 }
            });
            climb::find(step, body, &footprint, drive.clearance, drive.is_r15, self.sensor, sample_floor)
        } else { None };
        (observation, ladder)
    }

    fn relative_velocity(&self, state: &State, names: &Names, v: Vec3) -> Vec3 {
        let floor = self.floor_part.filter(|&p| state.dom.get(p).is_some()).and_then(|part| {
            let linear = state.dom.raw_get(part, names.velocity).and_then(frame::vector_of)?;
            let spin = state.dom.raw_get(part, names.angular_velocity).and_then(frame::vector_of).unwrap_or_default();
            Some(linear + spin.cross(self.floor_offset))
        }).unwrap_or(self.floor_velocity);
        v - floor
    }
}

pub(in crate::world) struct Controllers {
    names: Names,
    rigs: Vec<Rig>,
    slots: Vec<usize>,
    holders: Vec<usize>,
    activity: activity::Activity,
    steady: steady::Steady,
    walkers: walk::Batch,
    translation: translation::Groups,
    changed: Vec<InstanceId>,
    /// Humanoids with EvaluateStateMachine off and their root parts (NextGen: their assemblies step 2-tick pairs).
    unevaluated: Vec<(InstanceId, InstanceId)>,
}

impl Controllers {
    fn index(&self, id: InstanceId) -> Option<usize> {
        let i = *self.slots.get(id.index as usize)?;
        self.rigs.get(i).filter(|r| r.id == id).map(|_| i)
    }

    /// The Humanoid step samples its floor's velocity; a PreSimulation write reaches the controller next frame (NextGen).
    pub(in crate::world) fn latch_floor(&mut self, state: &State, id: InstanceId) {
        let Some(i) = self.index(id) else { return };
        let n = &self.names;
        let r = &mut self.rigs[i];
        r.latched_floor = r.floor_part.filter(|&p| state.dom.get(p).is_some()).map(|part| {
            let linear = state.dom.raw_get(part, n.velocity).and_then(frame::vector_of).unwrap_or_default();
            let angular = state.dom.raw_get(part, n.angular_velocity).and_then(frame::vector_of).unwrap_or_default();
            (state.sched.frame, part, linear, angular)
        });
    }

    pub(in crate::world) fn feedback(&mut self, id: InstanceId, delta: f32) -> Option<Feedback> {
        let i = self.index(id)?;
        let r = &mut self.rigs[i];
        r.feedback.age += delta;
        // NextGen (HUMANOID-O, Studio 0.749): Running enters Climbing on a rig's first step, then only on
        // every third Humanoid step counted from its last state change. Rigs created a frame apart in batches of five
        // started climbing at f58, f56, f57, f58, f56, f57, f58 in climbing-slit-probe-facing and -ghost (same pose and
        // arrival each); ghost's probe-285 left Climbing at f57, f62, f70, f78, f86, f94 and re-entered at f60, f68, f76,
        // f84, f92, f97; rigs made just before the run that face an opening climbed on their first step (climbing-slit-
        // window w25-k22..k27, held55 probe-400..415). Running-to-Climbing gaps after the last state change are multiples
        // of 3 in climbing-seams 110/110, truss-release 140/168 and climbing-gap-height 234/274; Freefall-to-Climbing
        // gaps are not (1, 4-7, 14-16 steps; client/upright-diagonal's releases reattach one step into Freefall).
        // Off with R_ENGINE_HUMANOID_O_CADENCE=0.
        r.feedback.ladder_due = !(r.next_generation && motion::climb_cadence_enabled()) || r.steps % 3 == 2
            || !r.stepped && motion::climb_first_step_enabled();
        r.steps += 1;
        r.floor_at_step = r.floor.is_some();
        r.stepped = true;
        Some(r.feedback)
    }

    fn remove(&mut self, id: InstanceId) {
        let Some(i) = self.index(id) else { return };
        self.unwatch_root(i);
        self.slots[id.index as usize] = usize::MAX;
        let rig = self.rigs.swap_remove(i);
        self.translation.removed(i);
        self.holders[rig.holder.index as usize] -= 1;
        if let Some(other) = self.rigs.get(i) { self.slots[other.id.index as usize] = i; }
    }

    fn add_holder(&mut self, holder: InstanceId) {
        let i = holder.index as usize;
        if self.holders.len() <= i { self.holders.resize(i + 1, 0); }
        self.holders[i] += 1;
    }

    fn invalidate_holder(&mut self, state: &State, holder: Option<InstanceId>) {
        let Some(holder) = holder.filter(|id| self.holders.get(id.index as usize).is_some_and(|&n| n != 0)) else { return };
        let Some(instance) = state.dom.get(holder) else { return };
        for &child in &instance.children {
            if let Some(i) = self.index(child) { self.rigs[i].settings_dirty = true; }
        }
    }

    pub(in crate::world) fn update_input(&mut self, state: &mut State, id: InstanceId, root: InstanceId, machine: u8, walk: WalkInput, can_support: bool) -> bool {
        let Some(index) = self.index(id) else { return false };
        let rig = &mut self.rigs[index];
        if rig.settings_dirty || rig.drive.root != root || state.dom.at(id).parent != Some(rig.holder) { return false; }
        rig.onset = false;
        rig.pair_speed = None;
        if rig.drive.state != machine || rig.drive.walk != walk || rig.drive.can_support != can_support {
            let before = rig.drive.state;
            if rig.drive.state != machine {
                rig.change_state(machine);
            }
            rig.drive.state = machine;
            rig.drive.can_support = can_support;
            rig.drive.walk = walk;
            rig.input_frame = state.sched.frame;
            rows::wake(state, root);
            hold_on_release(state, root, before, machine);
        }
        true
    }

    /// A Humanoid whose state machine is off releases its rig every step. NextGen keeps the root's assembly at 120 Hz when
    /// the controller was driving the rig as the state machine went off; a rig that never had it on follows its free
    /// assembly (upright-response r6-passive-pitch and freefall-contact r15-zero-passive are exact at f0 that way).
    pub(in crate::world) fn release_unevaluated(&mut self, state: &mut State, id: InstanceId, root: Option<InstanceId>) {
        let tracked = self.index(id).is_some() || self.unevaluated.iter().any(|&(h, _)| h == id);
        self.release(state, id);
        self.unevaluated.retain(|&(h, _)| h != id);
        let next_generation = state.physics.as_ref().is_some_and(|scene| scene.next_generation());
        if let Some(root) = root.filter(|_| tracked && next_generation && motion::idle_pairs_enabled()) { self.unevaluated.push((id, root)); }
    }

    pub(in crate::world) fn release(&mut self, state: &mut State, id: InstanceId) {
        if let Some(i) = self.index(id) {
            rows::wake(state, self.rigs[i].drive.root);
            self.remove(id);
        }
    }

    pub(in crate::world) fn sync(&mut self, engine: &Engine, state: &mut State, input: Input) {
        let Some(holder) = state.dom.at(input.id).parent else { return };
        let n = &self.names;
        let size = |id| state.dom.raw_get(id, n.size).and_then(frame::vector_of).unwrap_or(Vec3::ZERO);
        let root_size = size(input.root);
        let legs = input.legs.map(|leg| leg.map_or(0.0, |id| size(id).y));
        let number = |name, default| state.dom.number(input.id, name).unwrap_or(default) as f32;
        let gravity = state.dom.number(engine.world().workspace, n.gravity).unwrap_or(196.2) as f32;
        let drive = Drive { root: input.root, state: input.state, can_support: input.can_support, walk: input.walk, speed: number(n.walk_speed, 16.0),
            size: root_size, clearance: motion::clearance(root_size.y, number(n.hip, 0.0), legs),
            rotates: state.dom.boolean(input.id, n.auto_rotate) != Some(false), slope_cos: number(n.slope, 89.0).clamp(0.0, 89.0).to_radians().cos(),
            launch: motion::launch_speed(input.power_mode, input.jump, gravity), is_r15: input.is_r15, gravity };
        let hip = number(n.hip, 0.0);
        let idx = self.index(input.id);
        let group = super::group_index(state, input.root, n.group).map_or(0, |g| 1 << g);
        let sensor = Sensor { pair_margin: self.translation.enabled, group, material_name: n.material, truss: n.truss };
        match idx {
            Some(i) => {
                if self.rigs[i].holder != holder {
                    self.holders[self.rigs[i].holder.index as usize] -= 1;
                    self.add_holder(holder);
                    self.rigs[i].holder = holder;
                }
                let r = &mut self.rigs[i];
                let previous = r.drive;
                if drive.clearance != previous.clearance {
                    if let Some(track) = self.translation.rider(i) { track.height_changed(previous.clearance, drive.clearance); }
                    r.lowering = (drive.clearance < previous.clearance && previous.clearance <= drive.material_reach(true) && r.floor.is_some())
                        .then_some(r.floor_part).flatten();
                    r.onset = r.lowering.is_some() || drive.clearance > previous.clearance && r.support_speed.is_some();
                } else { r.onset = false; }
                r.pair_speed = None;
                if previous.state != drive.state || previous.root != drive.root {
                    r.change_state(drive.state);
                }
                r.drive = drive;
                r.hip = hip;
                r.sensor = sensor;
                r.settings_dirty = false;
                r.input_frame = state.sched.frame;
                if previous.root != drive.root { self.watch_root(i, Some(previous.root)); }
                if previous != drive { rows::wake(state, input.root); }
                hold_on_release(state, input.root, previous.state, drive.state);
            }
            None => {
                scale::placed(state, input.id);
                // In all four awake-state-machine takes, detaching or disabling
                // a Humanoid preserved its last FloorMaterial until it sensed again.
                let floor = state.dom.raw_get(input.id, self.names.floor).and_then(Value::as_enum).filter(|m| *m != self.names.air);
                let slot = input.id.index as usize;
                if self.slots.len() <= slot { self.slots.resize(slot + 1, usize::MAX); }
                self.slots[slot] = self.rigs.len();
                self.add_holder(holder);
                self.rigs.push(Rig { id: input.id, holder, drive, sensor, feedback: Feedback::default(), launch_pending: drive.state == JUMPING,
                    jumped_from_climb: false, floor, material_frame: None, walk_plane: None, saw_air: false, touchdown_brake: false, floor_target: None,
                    in_range: false, floor_part: None, sensed_floor: None, floor_offset: Vec3::ZERO, floor_velocity: Vec3::ZERO, latched_floor: None, floor_lag: Vec3::ZERO, planar_floor_velocity: Vec3::ZERO,
                    relative: Vec3::ZERO, changed: false, reported_speed: 0.0,
                    binding: activity::Binding::default(), first_observation: None,
                    own_parts: Vec::new(), held_parts: Vec::new(), parts_frame: None,
                    steps: 0, stepped: false, next_generation: false,
                    floor_at_step: false,
                    support_speed: None, impulse_lift: None, lowering: None, onset: false, pair_speed: None, turning: motion::Turning::default(),
                    settings_dirty: false, input_frame: state.sched.frame,
                    hip,
                });
                self.translation.added(self.rigs.len());
                self.watch_root(self.rigs.len() - 1, None);
                if drive.walk.direction != Vec3::ZERO || drive.state == JUMPING { rows::wake(state, input.root); }
            }
        }
    }
}

struct Motors {
    controls: Handle,
    supports: Vec<(BodyId, BodyId)>,
    speeds: Vec<(BodyId, f32)>,
    redundant: Vec<(usize, BodyId)>,
    // Count only bodies used by this emission. Slots outside the current generation
    // belong to an earlier step, including sleeping mechanisms and destroyed parts.
    uses: Vec<(u64, u8)>,
    generation: u64,
}

fn count_drive(uses: &mut Vec<(u64, u8)>, generation: u64, body: BodyId) {
    if uses.len() <= body { uses.resize(body + 1, (0, 0)); }
    let (stamp, count) = &mut uses[body];
    if *stamp == generation { *count = 2; } else { (*stamp, *count) = (generation, 1); }
}

impl rows::Source for Motors {
    fn active(&self) -> bool {
        let controls = self.controls.borrow();
        controls.activity.active() || !controls.unevaluated.is_empty()
    }

    fn bodies_changed(&mut self, step: &Step<'_>, changes: &[rows::BodyChange]) {
        self.controls.borrow_mut().bodies_changed(step, changes);
    }

    fn connections(&mut self, step: &Step<'_>, out: &mut Vec<rows::Connection>) {
        let mut controls = self.controls.borrow_mut();
        controls.bind(step);
        let Controllers { activity, slots, rigs, walkers, .. } = &mut *controls;
        for id in &activity.awake {
            let r = &mut rigs[slots[id.index as usize]];
            r.first_observation = None;
            let saved = r.binding.body.and_then(|body| walkers.mixed.floor(body).map(|floor| [body, floor]));
            if let Some(bodies) = saved && !walkers.check {
                // Preserve both the registration order and the ordinary floor connection's clock.
                r.hold_parts(step, bodies[0]);
                out.push(rows::Connection { owner: *id, bodies });
                continue;
            }
            let Some(body) = r.binding.body.filter(|&b| step.awake(b)) else { continue };
            if !r.drive.driven() { continue; }
            let Some(pose) = step.part_pose(r.drive.root) else { continue };
            r.hold_parts(step, body);
            let (observation, ladder) = r.observe(step, body, pose);
            r.first_observation = Some((observation, ladder));
            let floor = observation.floor.filter(|s| {
                if r.launch_pending || r.drive.state == JUMPING || !r.drive.can_support { return false; }
                let (linear, spin) = step.velocities(s.body);
                let floor_v = linear + spin.cross(s.point - step.centre(s.body));
                let v = step.drive_velocities(body).0.y - floor_v.y;
                let fall = (r.drive.gravity * step.frame_dt - v).max(0.0) * step.frame_dt;
                let gap = pose.pos.y - s.height;
                gap <= r.drive.clearance + fall + motion::SUPPORT_SLOP || r.lowering == Some(s.part)
                    || r.drive.state == RUNNING && gap <= r.drive.material_reach(r.in_range)
            });
            let partner = ladder.filter(|_| r.drive.state == CLIMBING).map(|l| l.body)
                .or_else(|| floor.map(|s| s.body)).unwrap_or(body);
            if walkers.check { walkers.mixed.expect(*id, saved.unwrap_or([body, partner])); }
            out.push(rows::Connection { owner: *id, bodies: [body, partner] });
        }
    }

    fn nextgen_connections(&mut self, step: &Step<'_>, out: &mut Vec<rows::Connection>, rates: &mut Vec<([BodyId; 2], usize)>) {
        let start = out.len();
        self.connections(step, out);
        // NextGen (L4-HUMANOID): a climbing rig stays at 240 Hz under the pair cadence (physics/mod.rs mechanism_rates
        // asks 2 for every supported rig; the smaller request wins). The climbing laws below are single-tick laws, and no
        // Studio capture shows a climb in pairs.
        if motion::pairs_enabled() {
            let controls = self.controls.borrow();
            for connection in &out[start..] {
                let climbing = controls.index(connection.owner).is_some_and(|i| controls.rigs[i].drive.state == CLIMBING);
                if climbing && connection.bodies[0] != connection.bodies[1] { rates.push((connection.bodies, 1)); }
            }
        }
        // Studio 0.749 state-transitions sit, stand, ask-Seated and ask-PlatformStanding: a rig its controller has let
        // go of still steps at 240 Hz. It falls 10, 36 and 78 g·h² over the first three frames, where its free
        // assembly would take 60 Hz (16, 48, 96).
        let mut controls = self.controls.borrow_mut();
        for id in &controls.activity.awake {
            let r = &controls.rigs[controls.slots[id.index as usize]];
            if !matches!(r.drive.state, SEATED | PLATFORM_STANDING) { continue; }
            if let Some(body) = r.binding.body.filter(|&b| step.awake(b)) { rates.push(([body, body], 1)); }
        }
        // NextGen (L4-HUMANOID, Studio 0.749): a rig whose Humanoid has EvaluateStateMachine off steps 2-tick pairs.
        // awake-state-machine (f31 write, both residues), state-transitions evaluate (f36) and freefall-corners *-off:
        // the released standing rig falls 12, 28 and 44 g·h² over its first three frames with vy -3.27 a frame, where
        // its free assembly took 60 Hz (16, 32, 48). Off with R_ENGINE_HUMANOID_IDLE_PAIRS=0.
        let evaluate = controls.names.evaluate;
        let dom = &step.state.dom;
        controls.unevaluated.retain(|&(h, root)| dom.get(h).is_some() && dom.get(root).is_some() && dom.boolean(h, evaluate) == Some(false));
        for &(h, root) in &controls.unevaluated {
            if controls.index(h).is_some() { continue; }
            if let Some(body) = step.body(root).filter(|&b| step.awake(b)) { rates.push(([body, body], 2)); }
        }
    }

    fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>) {
        self.supports.clear();
        self.speeds.clear();
        self.redundant.clear();
        self.generation += 1;
        let start = rows.len();
        let mut controls = self.controls.borrow_mut();
        controls.bind(step);
        let Controllers { names, rigs, slots, activity, changed, steady, translation, walkers, .. } = &mut *controls;
        let trial = translation.enabled && translation.prepare(step, activity, slots, rigs);
        let first = steady.first_emission(step.state.sched.frame);
        let decay = motion::turn_decay(step.dt);
        for id in &activity.awake {
            let index = slots[id.index as usize];
            let r = &mut rigs[index];
            let Some(body) = r.binding.body else { continue };
            if !step.awake(body) || !walkers.check && walkers.mixed.floor(body).is_some() {
                // A direct motor still counts as a drive and a support in emission
                // order. Redundancy indices exist only for rows in the solver buffer.
                if let Some(floor) = walkers.mixed.floor(body).or_else(|| walkers.slices.floor(index)) {
                    count_drive(&mut self.uses, self.generation, body);
                    self.supports.push((body, floor));
                }
                continue;
            }
            if r.drive.driven() && !step.cadence(body).first_slice { continue; }
            let first_row = rows.len();
            count_drive(&mut self.uses, self.generation, body);
            let Some(pose) = step.part_pose(r.drive.root) else { continue };
            let drive = r.drive;
            let (v, spin) = step.velocities(body);
            let incoming = step.incoming_impulse(body);
            let (drive_v, drive_spin) = if incoming.is_some() { step.drive_velocities(body) } else { (v, spin) };
            let reach = drive.material_reach(true).max(drive.clearance);
            r.hold_parts(step, body);
            let verify = walkers.check && r.first_observation.is_some() && r.material_frame == Some(step.state.sched.frame) && !step.next_generation;
            let (observation, ladder) = r.first_observation.take().unwrap_or_else(|| r.observe(step, body, pose));
            if verify {
                let (expected, climb) = r.observe(step, body, pose);
                let bits = |s: floor::Surface| (s.body, s.part, s.point.to_array().map(f32::to_bits), s.height.to_bits(),
                    s.normal.to_array().map(f32::to_bits), s.friction.to_bits(), s.material);
                assert_eq!(observation.floor.map(bits), expected.floor.map(bits));
                assert_eq!(observation.clear, expected.clear);
                assert_eq!(observation.flat_margin.to_bits(), expected.flat_margin.to_bits());
                assert_eq!(ladder.is_some(), climb.is_some());
                assert_eq!(observation.wall_floor.map(f32::to_bits), expected.wall_floor.map(f32::to_bits));
                assert_eq!(observation.possible_ladder, expected.possible_ladder);
                assert_eq!(observation.walk_plane.is_some(), expected.walk_plane.is_some());
            }
            let (support_y, walk_pairs) = if translation.enabled && let Some(track) = translation.rider(index) {
                track.sample(step, body, r, trial.then_some(observation), pose, v)
            } else { (pose.pos.y, None) };
            let isolated_floor = walk_pairs.is_some();
            let floor = observation.floor.filter(|_| drive.state != DEAD);
            // slopes-steps: at each pavement/ramp crossing the same blend
            // drove every tick in the frame, including after a ray crossed the seam.
            if r.material_frame != Some(step.state.sched.frame) { r.walk_plane = observation.walk_plane; }
            r.feedback.ladder = ladder.is_some();
            r.next_generation = step.next_generation;
            let lift = floor.map_or(0.0, |s| {
                let height = r.walk_plane.filter(|_| drive.state == RUNNING && step.inverse_mass(s.body) == 0.0)
                    .and_then(|plane| plane.support_height(pose.pos)).unwrap_or(s.height);
                height + drive.clearance - support_y
            });
            let lift = r.sampled_lift(incoming, floor, lift);
            let previous_floor = r.floor;
            let gap = floor.map_or(f32::INFINITY, |s| pose.pos.y - s.height);
            let sensed = gap <= drive.material_reach(r.in_range);
            r.in_range = sensed;
            if let Some(s) = floor.filter(|_| sensed) {
                let (linear, angular) = step.velocities(s.body);
                let mobile = step.inverse_mass(s.body) > 0.0;
                let point = if mobile { Vec3::new(pose.pos.x, s.height, pose.pos.z) } else { s.point };
                r.floor_offset = point - step.centre(s.body);
                r.floor_velocity = linear + angular.cross(r.floor_offset);
                // NextGen (HUMANOID-O, Studio 0.749): an anchored floor's velocity reaches the controller as the Humanoid
                // step saw it. platforms/belt-24 writes the belt's velocity at PH40; Studio's rig stays at rest through f40
                // and takes 14.4207020 in f41, where r-engine's took it in f40. Off with R_ENGINE_HUMANOID_O_BELT=0.
                r.floor_lag = Vec3::ZERO;
                if step.next_generation && !mobile && motion::belt_rule_enabled()
                    && let Some((_, _, l, a)) = r.latched_floor.filter(|f| f.0 == step.state.sched.frame && f.1 == s.part) {
                    let latched = l + a.cross(r.floor_offset);
                    r.floor_lag = r.floor_velocity - latched;
                    r.floor_velocity = latched;
                }
                // impulse-transfer: 40 free-plate endpoints fit the velocity at
                // the root's vertical projection, held for this frame. Refreshing
                // it every tick missed the rider speed by up to 0.749 stud/s.
                if mobile && (r.material_frame != Some(step.state.sched.frame) || r.floor_part != Some(s.part)) {
                    r.planar_floor_velocity = r.floor_velocity;
                }
            }
            r.relative = v - r.floor_velocity;
            let drive_relative = drive_v - r.floor_velocity;
            // At spawn, the same downward spring as a lowered HipHeight acts on a
            // sensed floor. The R6 corner walk started 0.2 stud high and reached
            // -4.541458 studs/s on its first three-tick sample. An airborne landing
            // still follows gravity until the support height itself is crossed.
            if !r.feedback.sampled && drive.state == RUNNING && sensed && lift < 0.0 {
                r.lowering = floor.map(|s| s.part);
            }
            // Rising from an impulse can release the support row. During a HipHeight rise the
            // suspension can brake the upward speed it applied on its preceding tick.
            let lowering = r.lowering.is_some() && floor.map(|s| s.part) == r.lowering && lift < 0.0 && !r.launch_pending;
            if !lowering { r.lowering = None; }
            // A supported rider raised above the target can coast or be pulled
            // back on this tick. The direct-write and lowered-floor controls
            // agree. Larger HipHeight changes keep their existing suspension.
            // NextGen (L4-HUMANOID): the rule holds without the paired-translation tracker (`isolated_floor` is only set when
            // R_ENGINE_HUMANOID_PAIRED_TRANSLATION=1): Humanoid rigs step 2-tick pairs of their own. measure-humanoid/pose-rate-*
            // (Gravity 0, a Running R6 written 0.125 above its target at +2.8846159 stud/s, the tie of pulls_down): Studio pulls
            // it back and coasts down at -2.8849559 from f25; without the rule r-engine held +2.8846159 and rose (cluster S11).
            // Off with R_ENGINE_HUMANOID_RETURN=0.
            let still_anchored_floor = floor.is_some_and(|s| step.inverse_mass(s.body) == 0.0 && step.velocities(s.body) == (Vec3::ZERO, Vec3::ZERO));
            // The tracker's own exclusions hold here too: no incoming impulse (external-forces kept an impulse's speed for two
            // ticks), no contact candidate (a loaded spring can still push up beside a contact: walking/other), and the
            // support's deadband (a rig at rest within 1e-5 of its target stays supported).
            let returns = step.next_generation && motion::return_rule_enabled() && drive.state == RUNNING && still_anchored_floor
                && incoming.is_none() && !step.has_contact_candidate(body) && lift < -motion::SUPPORT_SLOP;
            let above_target = (isolated_floor || returns) && sensed && lift < 0.0;
            // A HipHeight drop or spawn above the target keeps its lowering under the NextGen rule.
            let lowering = if above_target { returns && lowering || motion::pulls_down(lift, drive_relative.y, drive.clearance, step.dt) } else { lowering };
            // In walking/other both roots kept ground traction while a side
            // contact gave them small positive vertical speeds. A loaded spring
            // can still push up as it approaches its target. A launch or a large
            // external upward impulse separates the rider from the floor.
            let loaded = motion::spring_acceleration(lift, drive_relative.y) >= -drive.gravity;
            let retained = r.support_speed.is_some() && floor.is_some_and(|s| Some(s.part) == r.floor_part);
            // state-transitions/disable-Landed sensed Brick in Freefall and fell
            // below 1.7 studs of clearance. The other two disabled-state controls
            // settled at three studs in Running or Landed on the same catch floor.
            let suspended = if above_target { lowering } else {
                drive.can_support && floor.is_some() && (lift >= -motion::SUPPORT_SLOP || lowering || retained && loaded) && !r.launch_pending && drive.state != JUMPING
                    // NextGen (HUMANOID-O): a standing rig asked into Freefall or GettingUp fell free for that frame, four ticks
                    // (state-transitions ask-Freefall/ask-GettingUp f40, ask-Swimming/ask-Ragdoll's GettingUp f41: vy -3.27),
                    // and Landed or Running caught it on the next. Swimming held it on its legs at g·h² (ask-Swimming f40).
                    && !(step.next_generation && motion::states_enabled() && matches!(drive.state, FREEFALL | GETTING_UP | SWIMMING))
                    && (loaded || drive_relative.y <= motion::REST_SPEED || r.support_speed.is_some_and(|last| drive_relative.y <= last + motion::REST_SPEED) || lowering && r.onset)
            };
            // In rig-comparison both roles expose the material for the root's
            // starting height on the frame, including on the way up through a jump.
            if r.material_frame != Some(step.state.sched.frame) {
                r.material_frame = Some(step.state.sched.frame);
                let material_floor = observation.floor.filter(|s| pose.pos.y - s.height <= drive.material_reach(previous_floor.is_some()));
                r.sensed_floor = material_floor.map(|s| s.part);
                r.floor = material_floor.filter(|_| drive.state != DEAD).and_then(|s| s.material);
                // In 13 decisive rig-comparison/vertical-reach intervals the
                // stronger speed brake acted on the first full Running sample
                // below the target, after Air. Short rises that kept their floor
                // continued using the ordinary spring.
                r.touchdown_brake = r.saw_air && r.floor.is_some() && gap <= drive.clearance && drive.state == RUNNING;
                if r.floor.is_none() { r.saw_air = true; }
                else if gap <= drive.clearance { r.saw_air = false; }
            }
            r.floor_part = floor.filter(|_| sensed).map(|s| s.part);
            if previous_floor != r.floor && !r.changed { changed.push(r.id); r.changed = true; }
            r.feedback.sampled = true;
            r.feedback.seat = floor.filter(|s| suspended && [names.seat, names.vehicle_seat].contains(&step.state.dom.at(s.part).class)).map(|s| s.part);
            r.feedback.ground = sensed && (suspended || r.relative.y <= motion::REST_SPEED);
            // external-forces/impulse-ledge lost Concrete at PH51 and entered
            // Freefall at PH57. Its spring had already let go at PH49.
            r.feedback.airborne = if sensed || suspended { 0.0 } else { r.feedback.airborne + step.dt };
            r.feedback.upright = pose.rot.y_axis.y;
            r.feedback.speed = v.length();
            r.feedback.spin = spin.length();
            if !drive.driven() {
                r.support_speed = None;
                continue;
            }
            let mass = step.inverse_mass(body).recip();
            if !mass.is_finite() { continue; }
            let contact = step.has_contact_candidate(body);
            // NextGen (L4-HUMANOID): a supported rig steps 2-tick pairs (physics/mod.rs mechanism_rates).
            let paired_step = step.next_generation && motion::pairs_enabled() && (step.cadence(body).dt * 240.0).round() == 2.0;
            let mut walking_off = false;
            if drive.state == CLIMBING && let Some(ladder) = ladder {
                // climbing: 5.6, 11.2 and 16.8 at WalkSpeed 8, 16 and 24. Across four
                // ticks 10.3924026 approached 11.2 to 11.1840296. A three-tick stop
                // left 0.5906249 of the initial 11.2 studs/s.
                let offset = pose.pos - step.centre(ladder.body);
                let (linear, angular) = step.velocities(ladder.body);
                let relative = drive_v - (linear + angular.cross(offset));
                let along = drive.walk.scaled().dot(ladder.toward);
                // In both climbing/away takes the first return to Concrete turned
                // the rig and drove it outward at WalkSpeed while still Climbing.
                // The next sample retained 0.375 of its vertical error per tick.
                // NextGen (HUMANOID-O, Studio 0.749, with the climb cadence): the walk-off starts in the frame whose
                // Humanoid step already reports the floor. measure-humanoid/climbing away: FloorMaterial turned Concrete
                // at h114 in all four residues and the rig turned and drove outward from f114, not in f113's physics,
                // where r-engine first senses the floor.
                walking_off = sensed && along < 0.0
                    && (r.floor_at_step || !(step.next_generation && motion::climb_cadence_enabled()));
                let wanted = if walking_off { 0.0 } else { 0.7 * drive.speed * along };
                let speed = relative.y + (wanted - relative.y) * (150.0 * step.dt).min(1.0);
                // In climbing/ladder-2 the head hit an anchored rung. A free
                // tick called for +8.60957 studs/s including gravity support,
                // while the measured non-gravity change was only +2.78218.
                // Leave the contact solver free to oppose the sampled drive.
                let limits = if contact && step.inverse_mass(ladder.body) == 0.0 {
                    let effort = mass * (speed - relative.y + drive.gravity * step.dt);
                    [effort.min(0.0), effort.max(0.0)]
                } else { [f32::NEG_INFINITY, f32::INFINITY] };
                rows.push(Row::point([ladder.body, body], [offset, Vec3::ZERO], Vec3::Y,
                    speed + (v.y - drive_v.y), limits));
                self.supports.push((body, ladder.body));
                if step.inverse_mass(ladder.body) != 0.0 { count_drive(&mut self.uses, self.generation, ladder.body); }
                r.support_speed = None;
                if !walking_off {
                    // Reacquiring the truss in the air braked the inward speed from
                    // -16 to -13.617 and -11.829 over four and three ticks (143/s).
                    let planar = Vec3::new(relative.x, 0.0, relative.z);
                    let acceleration = floor.filter(|_| sensed).map_or(motion::AIR_ACCELERATION, |s| motion::traction(s.friction, mass));
                    let target = motion::drive_speed(planar, Vec3::ZERO, acceleration, step.dt);
                    for axis in [Vec3::X, Vec3::Z] {
                        let effort = (target - planar).dot(axis) * mass;
                        let limits = if incoming.is_some() { [effort, effort] } else { [effort.min(0.0), effort.max(0.0)] };
                        rows.push(Row::point([ladder.body, body], [offset, Vec3::ZERO], axis, (target + (v - drive_v)).dot(axis), limits));
                    }
                    let tilt = pose.rot.y_axis.cross(Vec3::Y);
                    let restore = motion::upright_speed(tilt, drive_spin, true, step.dt, decay[0]);
                    if contact || incoming.is_some() {
                        contact_torque(rows, step, body, restore, None, drive_spin * decay[0]);
                    } else {
                        for axis in [Vec3::X, Vec3::Z] { rows.push(single_angular(body, axis, restore.dot(axis))); }
                    }
                    for row in &mut rows[first_row..] { row.mechanism = Some(r.id); }
                    continue;
                }
            }
            let ground = floor.filter(|_| suspended && !walking_off);
            // external-forces: at PH50 both idle and ledge rigs were rising at
            // +10.095 with vx 21.7542. Four ticks later the broad Concrete floor
            // braked to 5.59034, the lost ledge to 19.37087. Both still read Running.
            let traction = ground.or_else(|| floor.filter(|_| (drive.state == RUNNING || walking_off) && sensed));
            let level = ground.is_some_and(|s| s.normal == Vec3::Y && step.velocities(s.body).1 == Vec3::ZERO);
            let isolated = incoming.is_none() && step.uncoupled(body) && observation.clear && level && ground.is_some_and(|s| step.inverse_mass(s.body) == 0.0);
            let mobile_floor = traction.filter(|s| step.inverse_mass(s.body) != 0.0);
            if let Some(s) = mobile_floor { count_drive(&mut self.uses, self.generation, s.body); }
            if let Some(s) = ground {
                // NextGen (L4-HUMANOID): the support speed is Studio's force law (motion::support_force_speed).
                let force_law = step.next_generation && motion::support_force_enabled();
                let support_mass = if force_law { step.grouped_mass(body) } else { mass };
                let support_acceleration = |v: f32| if lowering {
                    motion::lowering_acceleration(lift, v, drive.clearance, drive.gravity)
                } else if r.touchdown_brake && lift >= 0.0 {
                    motion::touchdown_acceleration(lift, v)
                } else {
                    let a = motion::spring_acceleration(lift, v);
                    if isolated_floor && lift >= 0.0 { a.max(-drive.gravity) } else { a }
                };
                let next_speed = |v: f32| if force_law {
                    motion::support_force_speed(support_acceleration(v), v, support_mass, drive.gravity, step.dt)
                } else if lowering {
                    motion::lowering_speed(lift, v, drive.clearance, drive.gravity, step.dt)
                } else if r.touchdown_brake && lift >= 0.0 {
                    motion::touchdown_speed(lift, v, step.dt)
                } else {
                    let speed = motion::support_speed(lift, v, step.dt);
                    // yaw-height-cadence: after a 0.20-stud rise at g=24, upward speed
                    // lost at most 0.4 per four ticks, even while the floor was sensed.
                    if isolated_floor && lift >= 0.0 { speed.max(v - drive.gravity * step.dt) } else { speed }
                };
                let target = if paired_step && force_law {
                    // A 2-tick step takes the mean of both ticks' support forces, from the error at its start.
                    motion::support_force_pair_speed(support_acceleration, drive_relative.y, support_mass, drive.gravity, step.dt)
                } else if paired_step {
                    // HUMANOID-C seeds 1234/1256: both ticks of a 2-tick step update the speed from the error at its start.
                    next_speed(next_speed(drive_relative.y))
                } else if r.onset && !isolated_floor {
                    // standing-onset: hold position for two velocity ticks and integrate
                    // their final speed over both intervals, on the first moving frame only.
                    r.pair_speed.take().unwrap_or_else(|| {
                        let first = next_speed(drive_relative.y);
                        let second = next_speed(first);
                        r.pair_speed = Some(second);
                        second
                    })
                } else { next_speed(drive_relative.y) };
                r.support_speed = Some(target);
                let mut limits = [f32::NEG_INFINITY, f32::INFINITY];
                let target = if incoming.is_some() {
                    // In both external-forces takes, a grounded +15 Y impulse
                    // retained its speed for two ticks. The sampled support
                    // still balanced gravity during that first physical group.
                    let change = target - drive_relative.y;
                    if step.inverse_mass(s.body) == 0.0 {
                        // On a 2-tick step gravity has integrated over both ticks (CORE-O review, L4-HUMANOID).
                        let effort = mass * (change + drive.gravity * if paired_step { 2.0 * step.dt } else { step.dt });
                        limits = [effort, effort];
                    }
                    r.relative.y + change
                } else { target };
                // NextGen (HUMANOID-O, Studio 0.749): Studio's support row on a free floor is asymmetric. It measures the
                // rider's velocity against the full floor velocity and puts a tenth of the impulse on the floor.
                // measure-humanoid/free-floor-reaction: a 4x1x4 block on a k 4000 spring sagged 0.0613 under a 12.6-mass R6
                // (its full weight would be 0.618). machines/passenger-elevator: the rider kept pace with an 8 stud/s servo
                // deck. r-engine's rows are symmetric, so this is a stand-in. The floor end is scaled by 0.1, and for a floor
                // outside the rig's own model the target adds the other 0.9 of the start-of-tick floor speed. That is exact
                // for a floor driven from outside. A floor in the rig's own model keeps the plain target, which approximates
                // the self-supported case. drive-rebuild-probe limbscol: a rig on its own freed, socketed legs rose at
                // root/leg vy +18.22/+18.03 at f31, and following the leg's own speed gained about 110 stud/s a frame. Known
                // miss: a foreign body jointed under the rider counts as outside. Off with R_ENGINE_HUMANOID_O_FREE_FLOOR=0.
                let free_floor = step.next_generation && motion::free_floor_support_enabled() && step.inverse_mass(s.body) != 0.0;
                let carried = free_floor && !step.state.dom.is_descendant_of(s.part, r.holder);
                let mut row = floor_row(step, body, s, Vec3::Y, if carried { target + 0.9 * r.floor_velocity.y } else { target }, limits);
                if free_floor {
                    row.jacobian[0].linear *= 0.1;
                    row.jacobian[0].angular *= 0.1;
                }
                // NextGen (L4-HUMANOID, Studio 0.749): Studio solves no row for a rig standing on its own legs (CORE-O's
                // L6-rowset: drive-rebuild-probe, rock-burst-ghost-player and ground-stand-drop log no Humanoid rows until
                // f10-16). Its support is a force inside the root's inertial velocity. r-engine's solved row kept its 1e-7 joint
                // compliance, so a standing root held vy -2^-23 (2 ulps of g·h) where Studio holds 0: 79 rows of clusters
                // S4/S6 on main 20be662ad. On a still anchored floor, with no contact candidate and no incoming impulse, the
                // speed replaces the root's vertical inertial velocity after gravity, and the row carries no impulse. With a
                // contact the row stays: walking, climbing-slit-probe-facing and climb-attach-range moved away from Studio
                // when the speed also went in under contact (crowd-crossing and jump-arc moved toward it).
                if force_law && incoming.is_none() && step.inverse_mass(s.body) == 0.0 && r.floor_velocity == Vec3::ZERO && !contact {
                    self.speeds.push((body, target));
                    row.min_impulse = 0.0;
                    row.max_impulse = 0.0;
                }
                rows.push(row);
                self.supports.push((body, s.body));
            } else { r.support_speed = None; }
            if r.launch_pending {
                if r.jumped_from_climb {
                    // truss-release: 84 launches on two faces preserved the tangent
                    // velocity. The impulse points halfway up and back from the root,
                    // including when the root is yawed away from the truss normal.
                    let back = pose.rot.z_axis;
                    let horizontal = Vec3::new(back.x, 0.0, back.z).normalize_or_zero();
                    let axis = (Vec3::Y + horizontal).normalize();
                    let target = drive.launch + drive.gravity * step.dt;
                    let impulse = (target - drive_v.dot(axis)) * mass;
                    rows.push(single_linear(body, axis, target, [impulse, impulse]));
                    r.launch_pending = false;
                } else {
                    let (speed, again) = if step.next_generation && motion::launch_force_enabled() {
                        motion::launch_tick(drive.launch, drive_relative.y, step.grouped_mass(body), drive.gravity, step.dt)
                    } else { (drive.launch, false) };
                    rows.push(single_linear(body, Vec3::Y, speed + r.floor_velocity.y + (v.y - drive_v.y), [0.0, f32::INFINITY]));
                    r.launch_pending = again;
                }
            }
            let walk_normal = traction.map_or(Vec3::Y, |s| r.walk_plane.map_or(s.normal, |p| p.normal));
            let desired = motion::walk_velocity(drive.walk, drive.speed, walk_normal, drive.slope_cos);
            let relative = if mobile_floor.is_some() { drive_v - r.planar_floor_velocity }
                else if traction.is_some() { drive_relative } else { drive_v };
            let current = Vec3::new(relative.x, 0.0, relative.z);
            let air_rule = step.next_generation && motion::air_rule_enabled();
            // Running over Air keeps the walk target it had on its last floor step: walking/speed-64 left the floor at f89
            // walking +X, ignored Move(0) from PH93 and held vx 64 through f95, braking from f96 (Freefall); platforms/belt-24
            // left the belt at f100 with no input and braked to rest at the air rate from f100, still Running.
            let walk_target = Vec3::new(desired.x, 0.0, desired.z);
            let flat = if !air_rule { walk_target } else if traction.is_some() { r.floor_target = Some(walk_target); walk_target }
                else if drive.state == RUNNING { r.floor_target.unwrap_or(walk_target) } else { walk_target };
            // traction-inertia: horizontal acceleration scales with assembly mass and
            // mixed friction, with the same coefficient at all three Workspace gravities.
            let acceleration = traction.map_or(motion::AIR_ACCELERATION, |s| motion::traction(s.friction, mass));
            let once = motion::drive_speed(current, flat, acceleration, step.dt);
            let target = if paired_step { motion::drive_speed(once, flat, acceleration, step.dt) } else { once };
            let cap = mass * acceleration * step.dt * if paired_step { 2.0 } else { 1.0 };
            // Both the three- and four-tick truss releases retained their full
            // outward speed until Freefall resumed planar braking.
            // NextGen (HUMANOID-O, Studio 0.749): the launch frame keeps its planar speed (platforms belt-jump and
            // constraint-jump f86: vx 12 through all four ticks, then braking from f87), and the air brake is the exact
            // capped impulse (jump-arc air-stop and both platform jumps lose 0.5958333 = 143/240 studs/s a tick, and the
            // small-error tail goes 0.0714836 -> 0.0014136 = 0.375^4). A bounded joint row in the NextGen solve gave 87.6 %.
            // The floor walk is the exact capped impulse too: walking/speed-32 and speed-64 gain 16.1638622 studs/s in each
            // of the first frames from rest on Concrete (4.0409656 a tick), where the bounded row reached 14.1704893 (87.67 %).
            let exact_walk = step.next_generation && motion::walk_rule_enabled() && traction.is_some() && !contact;
            let coasting = air_rule && drive.state == JUMPING;
            let planar_axes: &[Vec3] = if r.jumped_from_climb || coasting { &[] } else { &[Vec3::X, Vec3::Z] };
            for &axis in planar_axes {
                let speed = target.dot(axis);
                if isolated && speed == current.dot(axis) { self.redundant.push((rows.len(), body)); }
                // wall-oblique: on the smooth wall the sustained tangential loss
                // was 0.04250–0.04251 studs/s, the mixed wall friction times the
                // requested normal speed. Bound each component by the walking
                // impulse computed before contacts, including at a zero speed error.
                let effort = (speed - current.dot(axis)) * mass;
                let limits = if incoming.is_some() || mobile_floor.is_some() || air_rule && traction.is_none() && !contact || exact_walk {
                    // A running +16 X rig received +32 Z and ended the frame at
                    // +16 X / +23.9181 Z. Only the last two ticks braked the push.
                    [effort, effort]
                } else if contact {
                    [effort.min(0.0), effort.max(0.0)]
                } else { [-cap, cap] };
                rows.push(match traction {
                    Some(s) => {
                        let mut row = floor_row(step, body, s, axis, speed - r.floor_lag.dot(axis), limits);
                        // impulse-transfer: across 40 free-plate samples with
                        // either mass, the plate took 10% of the opposing planar
                        // impulse. A vertical kick left it at rest.
                        if mobile_floor.is_some() {
                            row.jacobian[0].linear *= 0.1;
                            row.jacobian[0].angular = r.floor_offset.cross(row.jacobian[0].linear);
                        }
                        row
                    }
                    None => single_linear(body, axis, speed, limits),
                });
            }
            let tilt = pose.rot.y_axis.cross(Vec3::Y);
            // Removing the truss left the measured climbing gain in effect until
            // the state changed, even when the climbing drive no longer had a face.
            // Studio 0.749 game-moves/dash-linearvelocity(-air) (solver trace f30): a rig whose root a mover drives acts
            // outside the solve, and in the air it balances at the ground gain (the -air rig's tilt is exact through f32
            // at 7000, 8% short at 5000; with it the -air root's flight is exact, x and y to 1e-4 from f30 to f67).
            let mover_root = step.next_generation && motion::mover_root_enabled() && step.mover_driven(body);
            let supported = ground.is_some() || drive.state == CLIMBING || mover_root;
            let restore = motion::upright_speed(tilt, drive_spin, supported, step.dt, decay[0]);
            let restore = if paired_step { motion::upright_speed(tilt, restore, supported, step.dt, decay[0]) } else { restore };
            let upright = isolated && tilt == Vec3::ZERO && spin.x == 0.0 && spin.z == 0.0 && step.upright_principal_axis(body);
            let heading = flat.normalize_or_zero();
            let (yaw, yaw_rest) = if drive.state == JUMPING {
                // In both matched-rig jumps the launch frame retained its prior spin,
                // subject only to CORE's free angular decay. The air motor resumed one frame later.
                (None, false)
            } else if drive.rotates && (heading != Vec3::ZERO || walk_pairs.is_some() && r.turning.has_heading() && drive_spin.y != 0.0) {
                let forward = -pose.rot.z_axis;
                // speed-change-and-height-return: with no further heading request,
                // yaw decayed from -2.566746 to -0.296766 over four fine ticks.
                let angle = if heading == Vec3::ZERO { 0.0 } else { forward.cross(heading).y.atan2(forward.dot(heading)) };
                // NextGen (L4-HUMANOID): on the pair cadence the turn takes the rig's own rate (walking-rate-endpoints
                // r6-turn-1 f3: two 2-tick pairs give Studio's -3.6048269 rad/s; four single ticks gave -3.2786462).
                let paired = if step.next_generation && motion::pairs_enabled() { paired_step }
                    else { walk_pairs.unwrap_or(drive.state == RUNNING && level && r.relative.y.abs() <= motion::REST_SPEED && !r.onset) };
                let once = r.turning.speed(step.state.sched.frame, angle, drive_spin.y, step.dt, paired, decay);
                // On a paired turn the second call returns the held 2·dt speed (Turning::paired_speed), so a pair gets one
                // update; a sharp (fine) turn gets two single updates.
                let target = if paired_step { r.turning.speed(step.state.sched.frame, angle, once, step.dt, paired, decay) } else { once };
                (Some(target), angle == 0.0 && r.turning.can_skip_straight())
            } else {
                r.turning.reset();
                ((drive_spin.y != 0.0).then_some(0.0), drive_spin.y == 0.0)
            };
            // Under a mover the solve holds only the mover's rows: the rig's spin from the off-centre mover is taken back
            // between solves, a fixed torque from the state before the solve, as against a contact. Studio's take-back
            // fits 7000·tilt + 100·spin to 0.05 rad/s² over the 7 solves after f30's first.
            if contact || incoming.is_some() || mover_root {
                contact_torque(rows, step, body, restore, yaw, drive_spin * decay[0]);
            } else {
                for axis in [Vec3::X, Vec3::Z] {
                    if upright { self.redundant.push((rows.len(), body)); }
                    rows.push(single_angular(body, axis, restore.dot(axis)));
                }
                if let Some(target) = yaw { rows.push(single_angular(body, Vec3::Y, target)); }
            }
            if first && !trial && r.input_frame != step.state.sched.frame && drive.state == RUNNING
                && upright && yaw_rest && spin == Vec3::ZERO && pose.rot.y_axis == Vec3::Y
                && current == flat && r.relative.y.abs() <= motion::REST_SPEED && r.floor_velocity == Vec3::ZERO
                && r.support_speed.is_some() && r.lowering.is_none() && !r.onset && r.pair_speed.is_none()
                && r.feedback.seat.is_none() && ladder.is_none()
                && let Some(s) = ground {
                steady.riders.push(steady::Rider { body, root: drive.root, floor: s.part, size: drive.size, reach,
                    turning: (drive.rotates && heading != Vec3::ZERO).then_some(slots[id.index as usize]) });
            }
            if walkers.check && let Some(floor) = walkers.mixed.floor(body).or_else(|| walkers.slices.floor(index)) {
                assert_eq!(self.uses[body], (self.generation, 1));
                assert_eq!(self.supports.last(), Some(&(body, floor)));
            }
            for row in &mut rows[first_row..] { row.mechanism = Some(r.id); }
        }
        // A second humanoid can stand on this rig across a gap, or share its
        // assembly. Retain the complete motor for either form of coupling.
        if first { steady.riders.retain(|r| self.uses[r.body].1 == 1); }
        let can_wake_support = self.supports.iter().any(|&(_, floor)| step.inverse_mass(floor) > 0.0 && !step.awake(floor));
        if !self.redundant.is_empty() && !steady.ordinary_rows() && !can_wake_support {
            let mut candidates = self.redundant.iter().copied().peekable();
            let mut write = start;
            for read in start..rows.len() {
                if let Some((_, body)) = candidates.next_if(|(index, _)| *index == read)
                    && self.uses[body].1 == 1 { continue; }
                if read != write { rows[write] = rows[read]; }
                write += 1;
            }
            rows.truncate(write);
        }
    }

    fn supports(&self) -> &[(BodyId, BodyId)] { &self.supports }

    fn support_speeds(&self) -> &[(BodyId, f32)] { &self.speeds }
}

fn floor_row(step: &Step<'_>, body: BodyId, floor: Surface, axis: Vec3, target: f32, limits: [f32; 2]) -> Row {
    Row::point([floor.body, body], [floor.point - step.centre(floor.body), Vec3::ZERO], axis, target, limits)
}

/// HUMANOID-O's state rules (limb collisions in FallingDown, Physics and Swimming) apply: NextGen with `R_ENGINE_HUMANOID_O_STATES` on.
pub(in crate::world) fn state_collisions(engine: &Engine) -> bool {
    motion::states_enabled() && engine.state.borrow().physics.as_ref().is_some_and(|scene| scene.next_generation())
}

fn single_linear(body: BodyId, axis: Vec3, target: f32, limits: [f32; 2]) -> Row {
    Row::single(body, Jacobian { linear: axis, angular: Vec3::ZERO }, target, limits)
}

fn single_angular(body: BodyId, axis: Vec3, target: f32) -> Row {
    Row::single(body, Jacobian { linear: Vec3::ZERO, angular: axis }, target, [f32::NEG_INFINITY, f32::INFINITY])
}

// In wall-oblique both rotating rigs turned from their input heading of −63.42°
// to about −90° against either wall. Apply the torque that produces the free
// servo response. A contact can add its own angular impulse in the same solve.
fn contact_torque(rows: &mut Vec<Row>, step: &Step<'_>, body: BodyId, upright: Vec3, yaw: Option<f32>, free_spin: Vec3) {
    let target = Vec3::new(upright.x, yaw.unwrap_or(free_spin.y), upright.z);
    let impulse = step.angular_impulse(body, target - free_spin);
    let magnitude = impulse.length();
    if magnitude > 0.0 && magnitude.is_finite() {
        let axis = Jacobian { linear: Vec3::ZERO, angular: impulse / magnitude };
        rows.push(Row::single(body, axis, 0.0, [magnitude, magnitude]));
    }
}

pub(in crate::world) fn install(engine: &Rc<Engine>) -> Option<Handle> {
    seat::install(engine);
    scale::install(engine);
    let controls = Rc::new(RefCell::new(Controllers { names: Names::new(&engine.reflection)?, rigs: Vec::new(), slots: Vec::new(),
        holders: Vec::new(), activity: activity::Activity::default(), changed: Vec::new(),
        walkers: walk::Batch::new(),
        steady: steady::Steady::new(), translation: translation::Groups::from_environment(),
        unevaluated: Vec::new(),
    }));
    let humanoid = engine.reflection.class_id("Humanoid")?;
    for (name, relative) in [("GetMoveVelocity", false), ("GetRelativeVelocityAtFloor", true)] {
        let method_name = engine.reflection.name_id(name)?;
        let drivers = controls.clone();
        engine.behaviors.borrow_mut().add_method(humanoid, method_name, crate::services::method(move |lua, engine, id, _| {
            let state = engine.state.borrow();
            let drivers = drivers.borrow();
            // Creator Hub Humanoid: retain the last floor's point velocity in flight.
            let v = drivers.index(id).map_or(Vec3::ZERO, |i| {
                let rig = &drivers.rigs[i];
                if relative {
                    if state.dom.get(rig.drive.root).is_none() { return Vec3::ZERO; }
                    let v = state.dom.raw_get(rig.drive.root, drivers.names.velocity).and_then(frame::vector_of).unwrap_or_default();
                    rig.relative_velocity(&state, &drivers.names, v)
                } else { rig.drive.walk.velocity(rig.drive.speed) }
            });
            Ok(crate::lua::values([crate::lua::convert::to_lua(lua, engine, &frame::vector_value(v))?]))
        }));
    }
    rows::register(engine, Motors { controls: controls.clone(), supports: Vec::new(), redundant: Vec::new(), uses: Vec::new(), generation: 0,
        speeds: Vec::new(),
    });
    let properties: Vec<_> = ["RigType", "HipHeight", "WalkSpeed", "AutoRotate", "MaxSlopeAngle",
        "UseJumpPower", "JumpPower", "JumpHeight", "Gravity"].iter().filter_map(|s| engine.reflection.name_id(s)).collect();
    let gravity = controls.borrow().names.gravity;
    let hip_height = engine.reflection.name_id("HipHeight");
    let cache = controls.clone();
    let watched = properties.clone();
    // Both rig observers reject quiet writes.
    engine.hooks.borrow_mut().add_non_motion_hook(&properties, Box::new(move |state, id, name| {
        if state.quiet_write || !watched.contains(&name) { return; }
        let mut drivers = cache.borrow_mut();
        if name == gravity {
            for rig in &mut drivers.rigs { rig.settings_dirty = true; }
        } else if let Some(i) = drivers.index(id) {
            drivers.rigs[i].settings_dirty = true;
            let root = drivers.rigs[i].drive.root;
            let held_hip = drivers.rigs[i].hip;
            drop(drivers);
            // NextGen (L4-HUMANOID, Studio 0.749): a HipHeight write holds the rig at 240 Hz for 60 ticks. standing-onset
            // r6-0.25 (HipHeight written at PH31) takes single ticks through f47 and 2-tick pairs from f48 (fit/tail5.cjs:
            // f48-f53 exact). Against pairs without the hold, hipheight-change 0.109 -> 4.2e-5 and standing-onset
            // 0.0142 -> 7.6e-5. A WalkSpeed write does not hold (speed-change-and-height-return moved away with it).
            // A write of the same value does not hold (a script setting HipHeight every frame would pin the rig at 240 Hz).
            let changed = state.dom.number(id, name).unwrap_or(0.0) as f32 != held_hip;
            if Some(name) == hip_height && changed && motion::pairs_enabled() && state.physics.as_ref().is_some_and(|scene| scene.next_generation()) {
                rows::hold_fine_after_edit(state, root);
            }
        }
    }));
    let reflection = engine.reflection.clone();
    let part = reflection.class_id("BasePart")?;
    let cache = controls.clone();
    let watched: Vec<_> = ["Name", "Size", "CollisionGroup", "CollisionGroupId"]
        .iter().filter_map(|s| reflection.name_id(s)).collect();
    let property_names = watched.clone();
    // A quiet write never invalidates the rig holder.
    engine.hooks.borrow_mut().add_non_motion_hook(&watched, Box::new(move |state, id, name| {
        if !state.quiet_write && property_names.contains(&name)
            && let Some(obj) = state.dom.get(id) && reflection.class(obj.class).is_a(part) {
            cache.borrow_mut().invalidate_holder(state, obj.parent);
            if name == crate::K::Name as NameId {
                crate::world::humanoid::limb_renamed(state, id);
            }
        }
    }));
    let reflection = engine.reflection.clone();
    let owner = Rc::downgrade(engine);
    let cache = controls.clone();
    engine.hooks.borrow_mut().hierarchy_changed.push(Box::new(move |state, id, old, new| {
        let Some(obj) = state.dom.get(id) else { return };
        if obj.class == humanoid && old.is_some() && old != new {
            cache.borrow_mut().release(state, id);
            for holder in [old, new].into_iter().flatten() {
                crate::world::humanoid::limbs_reset(state, holder);
            }
        } else if reflection.class(obj.class).is_a(part) {
            let mut drivers = cache.borrow_mut();
            drivers.invalidate_holder(state, old);
            drivers.invalidate_holder(state, new);
            drop(drivers);
            if let Some(engine) = owner.upgrade() {
                crate::world::humanoid::limb_moved(&engine, state, id, old, new);
            }
        }
        if let Some(engine) = owner.upgrade() {
            crate::world::humanoid::take_limbs(&engine, state);
        }
    }));
    Some(controls)
}

/// NextGen (L4-HUMANOID, Studio 0.749 state-transitions sit and stand): a standing rig told to sit or platform-stand falls
/// 10 g·h² in its first frame, four single ticks. Under pairs a lower source rate only takes effect after one more 2-tick
/// step (rate.rs promote_after_start: 14 g·h²), so the release holds the rig at 240 Hz at once.
fn hold_on_release(state: &mut State, root: InstanceId, before: u8, after: u8) {
    let let_go = |s| matches!(s, SEATED | PLATFORM_STANDING);
    if let_go(after) && !let_go(before) && motion::pairs_enabled() && state.physics.as_ref().is_some_and(|scene| scene.next_generation()) {
        rows::hold_fine_after_edit(state, root);
    }
}

/// NextGen (L4-HUMANOID): a supported rig steps 2-tick pairs (`R_ENGINE_HUMANOID_PAIRS=0` keeps every rig at 240 Hz).
pub(in crate::world) fn pairs_enabled() -> bool { motion::pairs_enabled() }

/// NextGen (Studio 0.749 dash-linearvelocity): a rig whose root a mover drives steps at 240 Hz and acts outside the solve
/// (`R_ENGINE_HUMANOID_MOVER_ROOT=0` keeps it on pairs with its balance rows in the solve).
pub(in crate::world) fn mover_root_enabled() -> bool { motion::mover_root_enabled() }

pub(in crate::world) enum SpeedReport { Change, EnterDrive, State(u8) }

/// speed-events measured these signals after Heartbeat and before Stepped. Reads
/// inside the callback saw the current root and support velocities, including a
/// conveyor's newly assigned velocity while the rider was still stationary.
pub(in crate::world) fn speed_event(state: &mut State, id: InstanceId, report: SpeedReport) -> bool {
    let Some(handle) = &state.humanoids.control else { return false };
    let reading = {
        let mut controls = handle.borrow_mut();
        let Some(i) = controls.index(id) else { return false };
        let Controllers { names, rigs, .. } = &mut *controls;
        let r = &mut rigs[i];
        let kind = match report { SpeedReport::Change => r.drive.state, SpeedReport::EnterDrive => RUNNING, SpeedReport::State(s) => s };
        if !matches!(kind, RUNNING | CLIMBING) || state.dom.get(r.drive.root).is_none() { return false; }
        let v = state.dom.raw_get(r.drive.root, names.velocity).and_then(frame::vector_of).unwrap_or_default();
        let (event, speed) = if kind == CLIMBING {
            (names.climbing, v.y)
        } else {
            let relative = r.relative_velocity(state, names, v);
            (names.running, relative.x.hypot(relative.z))
        };
        let filtered = if speed.abs() < 0.5 { 0.0 } else { speed };
        let previous = if matches!(report, SpeedReport::EnterDrive) { 0.0 } else { r.reported_speed };
        let forced = matches!(report, SpeedReport::State(_));
        if !forced && (filtered - previous).abs() <= 0.05 * previous.abs() { return true; }
        r.reported_speed = filtered;
        (event, if forced { speed } else { filtered })
    };
    if instance::has_event_handlers(state, id, reading.0) {
        instance::fire_event(state, id, reading.0, vec![Value::Number(reading.1 as f64)]);
    }
    true
}

/// FloorMaterial is sensed in each world. The server also owns contact seating for remote riders.
pub(in crate::world) fn observe_replica(engine: &Engine, state: &mut State, id: InstanceId, root: InstanceId,
    is_r15: bool, legs: [Option<InstanceId>; 2]) -> Option<InstanceId> {
    let control = state.humanoids.control.clone()?;
    let control = control.borrow();
    let names = &control.names;
    let scene = state.physics.as_deref()?;
    let schedule = rows::Schedule { first: scene.clock.next, count: 0, slice: 0, frame_dt: 0.0 };
    let step = Step::new(state, &scene.bodies, &scene.broad, &scene.sources.world_clock, &scene.sources.distances, &scene.sources.invalid_rotations, schedule, scene.next_generation());
    let body = step.body(root)?;
    let pose = frame::affine_of(state.dom.raw_get(root, scene.names.shape.cframe));
    let pose = Pose { pos: pose.translation.into(), rot: pose.matrix3.into() };
    let size = |part| state.dom.raw_get(part, names.size).and_then(frame::vector_of).unwrap_or(Vec3::ZERO);
    let root_size = size(root);
    let clearance = motion::clearance(root_size.y, state.dom.number(id, names.hip).unwrap_or(0.0) as f32, legs.map(|p| p.map_or(0.0, |p| size(p).y)));
    let tracking = state.dom.raw_get(id, names.floor).and_then(Value::as_enum).is_some_and(|m| m != names.air);
    let reach = material_reach(is_r15, tracking, clearance, root_size.y);
    let sensor = Sensor { pair_margin: false, group: super::group_index(state, root, names.group).map_or(0, |g| 1 << g),
        material_name: names.material, truss: names.truss };
    let footprint = Footprint::from_pose(pose, root_size, reach, 0.0);
    let floor = footprint.sense(&step, body, sensor, &[], Vec3::ZERO, false, false).floor;
    let machine = state_machine::state_now(state, &engine.reflection, id);
    let material = floor.filter(|_| machine != Some(DEAD)).and_then(|s| s.material).unwrap_or(names.air);
    let seat = floor.filter(|s| pose.pos.y - s.height <= clearance + 0.00001
        && matches!(machine, Some(RUNNING | LANDED | FREEFALL))
        && [names.seat, names.vehicle_seat].contains(&state.dom.at(s.part).class)).map(|s| s.part);
    set_floor_material(state, &engine.reflection, id, names.floor, material);
    seat
}

fn set_floor_material(state: &mut State, reflection: &Reflection, id: InstanceId, name: NameId, material: EnumItemId) {
    if state.dom.get(id).is_some() && state.dom.raw_get(id, name).and_then(Value::as_enum) != Some(material) {
        state.dom.exchange(id, name, Value::EnumItem(material));
        instance::fire_computed_changed(state, reflection, id, name);
    }
}

pub(in crate::world) fn death_floor(state: &mut State, reflection: &Reflection, id: InstanceId, entering: bool) {
    let Some(handle) = state.humanoids.control.as_ref() else { return };
    let (name, value) = {
        let mut controls = handle.borrow_mut();
        let Some(i) = controls.index(id) else { return };
        let Controllers { names, rigs, .. } = &mut *controls;
        let r = &mut rigs[i];
        // dead-speed-reentry: the zero-health rig's three StateChanged callbacks
        // already read Air, Concrete, Air. The public state changes ahead of the
        // next physics interval; the underlying floor was sampled on the previous one.
        r.floor = if entering { None } else {
            r.sensed_floor.filter(|&p| state.dom.get(p).is_some())
                .and_then(|p| state.dom.raw_get(p, names.material).and_then(Value::as_enum))
        };
        (names.floor, r.floor.unwrap_or(names.air))
    };
    set_floor_material(state, reflection, id, name, value);
}

pub(super) fn publish(engine: &Engine) {
    let mut state = engine.state.borrow_mut();
    let Some(handle) = state.humanoids.control.clone() else { return };
    let mut controls = handle.borrow_mut();
    if let Some(scene) = &mut state.physics {
        controls.publish_resting(scene, engine.world().workspace);
    }
    let (floor_name, air) = (controls.names.floor, controls.names.air);
    while let Some(id) = controls.changed.pop() {
        let Some(i) = controls.index(id) else { continue };
        let rig = &mut controls.rigs[i];
        rig.changed = false;
        let material = rig.floor.unwrap_or(air);
        set_floor_material(&mut state, &engine.reflection, id, floor_name, material);
    }
}

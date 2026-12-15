//! Seat and VehicleSeat attachment on the authoritative server. Studio 0.747
//! measure-humanoid/seats measures the weld and property signal ordering.
use std::rc::Rc;
use glam::{Affine3A, Vec3};
use crate::{ClassId, Engine, InstanceId, NameId, Reflection, State, instance, loopback::replicate, lua::none, services::method, value::Value};
use crate::world::{frame, humanoid, joints, parts};

#[derive(Clone, Copy)]
struct Names {
    seat: ClassId, vehicle: ClassId, humanoid: ClassId, weld: ClassId,
    sit: NameId, jump: NameId, health: NameId, disabled: NameId, occupant: NameId, seat_part: NameId,
    part0: NameId, part1: NameId, c0: NameId, c1: NameId,
}

impl Names {
    fn new(r: &Reflection) -> Option<Self> {
        Some(Self { seat: r.class_id("Seat")?, vehicle: r.class_id("VehicleSeat")?, humanoid: r.class_id("Humanoid")?,
            weld: r.class_id("Weld")?, sit: r.name_id("Sit")?, jump: r.name_id("Jump")?, health: r.name_id("Health")?, disabled: r.name_id("Disabled")?,
            occupant: r.name_id("Occupant")?, seat_part: r.name_id("SeatPart")?, part0: r.name_id("Part0")?,
            part1: r.name_id("Part1")?, c0: r.name_id("C0")?, c1: r.name_id("C1")? })
    }
}

#[derive(Clone, Copy)]
struct Mount {
    seat: InstanceId, humanoid: InstanceId, root: InstanceId, weld: InstanceId,
}

pub(in crate::world) struct Seats {
    n: Names,
    mounted: Vec<Mount>,
    // Creator Hub Seat: the same humanoid can board the same seat again after three seconds.
    cooldowns: Vec<(InstanceId, InstanceId, f64)>,
}

pub(in crate::world) fn part(state: &State, humanoid: InstanceId) -> Option<InstanceId> {
    let n = state.humanoids.seats.as_ref()?.n;
    state.dom.raw_get(humanoid, n.seat_part)?.as_instance()
}

pub(in crate::world) fn install(engine: &Rc<Engine>) {
    let Some(n) = Names::new(&engine.reflection) else { return };
    let Some(sit) = engine.reflection.name_id("Sit") else { return };
    engine.state.borrow_mut().humanoids.seats = Some(Seats { n, mounted: Vec::new(), cooldowns: Vec::new() });
    let enter = method(move |_, engine, seat, args| {
        let Some(h) = parts::object_argument(args, 1)? else { return crate::lua::raise("Argument 1 missing or nil") };
        attach(engine, seat, h, false);
        Ok(none())
    });
    let mut behaviors = engine.behaviors.borrow_mut();
    for class in [n.seat, n.vehicle] { behaviors.add_method(class, sit, enter.clone()); }
    if engine.options.server() {
        let weak = Rc::downgrade(engine);
        // Only Disabled can dismount a seat.
        engine.hooks.borrow_mut().add_non_motion_hook(&[n.disabled], Box::new(move |state, seat, name| {
            if name == n.disabled && state.dom.boolean(seat, name) == Some(true)
                && state.humanoids.seats.as_ref().is_some_and(|s| s.mounted.iter().any(|m| m.seat == seat))
                && let Some(engine) = weak.upgrade() {
                instance::raw_set(state, &engine.reflection, &engine.hooks.borrow(), seat, n.occupant, Value::Nil);
            }
        }));
    }
}

pub(in crate::world) fn attach(engine: &Engine, seat: InstanceId, humanoid: InstanceId, touch: bool) {
    if !engine.options.server() { return; }
    let reflection = &engine.reflection;
    let mut state = engine.state.borrow_mut();
    let Some(seats) = &state.humanoids.seats else { return };
    let n = seats.n;
    if !state.dom.get(seat).is_some_and(|part| part.class == n.seat || part.class == n.vehicle)
        || state.dom.get(humanoid).is_none_or(|h| h.class != n.humanoid)
        || state.dom.number(humanoid, n.health).is_some_and(|health| health <= 0.0)
        || touch && state.dom.boolean(seat, n.disabled) == Some(true)
        || state.dom.raw_get(seat, n.occupant).and_then(Value::as_instance).is_some() || part(&state, humanoid).is_some()
        || seats.cooldowns.iter().any(|&(s, h, until)| (s, h) == (seat, humanoid) && state.sched.now < until) {
        return;
    }
    let Some(root) = humanoid::root_part(&state, reflection, humanoid) else { return };
    let world = joints::world_root(&state, reflection, seat);
    if world != Some(engine.world().workspace) || world != joints::world_root(&state, reflection, root) { return; }
    let weld = instance::create_named(&mut state, reflection, n.weld, "SeatWeld");
    instance::raw_set_silent(&mut state, reflection, weld, n.c0, frame::cframe_value(&Affine3A::from_translation(Vec3::Y * 0.5)));
    instance::raw_set_silent(&mut state, reflection, weld, n.c1, frame::cframe_value(&Affine3A::from_translation(Vec3::NEG_Y * 1.5)));
    instance::raw_set_silent(&mut state, reflection, weld, n.part0, Value::Instance(seat));
    instance::raw_set_silent(&mut state, reflection, weld, n.part1, Value::Instance(root));
    let hooks = engine.hooks.borrow();
    let logged = replicate::logged(&state);
    if instance::set_parent(&mut state, reflection, &hooks, weld, Some(seat)).is_err() { return; }
    instance::raw_set(&mut state, reflection, &hooks, seat, n.occupant, Value::Instance(humanoid));
    instance::raw_set(&mut state, reflection, &hooks, humanoid, n.seat_part, Value::Instance(seat));
    instance::raw_set(&mut state, reflection, &hooks, humanoid, n.sit, Value::Bool(true));
    // (a client hears Sit, Occupant, SeatPart, then the SeatWeld: Studio 0.747, tools/parity/probes/loopback/seat_replication.luau)
    replicate::reorder(&mut state, logged, &[
        (humanoid, Some(n.sit)),
        (seat, Some(n.occupant)),
        (humanoid, Some(n.seat_part)),
        (weld, None),
    ]);
    state.humanoids.seats.as_mut().unwrap().mounted.push(Mount { seat, humanoid, root, weld });
}

pub(in crate::world) fn advance(engine: &Engine) { release(engine, false); }

/// A seat disabled while occupied frees its rider in the same frame on NextGen: Studio 0.749 drops the rig in the frame of
/// a PreSimulation `Disabled = true` (seats disable-after f67: four single ticks of fall, py 35.9659348, vy -3.27 at every
/// residue; HUMANOID-O), where the Humanoid step's release would wait for the next frame. Runs before the physics step and
/// releases only the mounts whose Occupant was cleared (the Disabled hook). `R_ENGINE_HUMANOID_O_SEAT=0` turns it off.
pub(in crate::world::physics) fn release_vacated(engine: &Engine) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_SEAT, &ON, |value| value != Some("0")) || !engine.options.server() { return; }
    let state = engine.state.borrow();
    if !state.physics.as_ref().is_some_and(|scene| scene.next_generation())
        || state.humanoids.seats.as_ref().is_none_or(|seats| seats.mounted.is_empty()) { return; }
    drop(state);
    release(engine, true);
}

fn release(engine: &Engine, vacated_only: bool) {
    let mut state = engine.state.borrow_mut();
    let now = state.sched.now;
    let Some(seats) = &mut state.humanoids.seats else { return };
    if !vacated_only { seats.cooldowns.retain(|&(_, _, until)| until > now); }
    let n = seats.n;
    for index in (0..seats.mounted.len()).rev() {
        let m = state.humanoids.seats.as_ref().unwrap().mounted[index];
        let gone = |id| state.dom.get(id).is_none_or(|instance| instance.parent.is_none());
        let vacated = state.dom.get(m.seat).is_none() || state.dom.raw_get(m.seat, n.occupant).and_then(Value::as_instance) != Some(m.humanoid);
        if vacated_only && !vacated { continue; }
        let release = vacated || gone(m.seat) || gone(m.humanoid) || gone(m.root) || gone(m.weld)
            || state.dom.at(m.weld).parent != Some(m.seat)
            || state.dom.raw_get(m.weld, n.part1).and_then(Value::as_instance) != Some(m.root)
            || state.dom.boolean(m.humanoid, n.sit) != Some(true)
            || state.dom.boolean(m.humanoid, n.jump) == Some(true)
            || state.dom.number(m.humanoid, n.health).is_some_and(|health| health <= 0.0)
            || joints::world_root(&state, &engine.reflection, m.root) != Some(engine.world().workspace)
            || joints::world_root(&state, &engine.reflection, m.seat) != Some(engine.world().workspace);
        if !release { continue; }
        let seats = state.humanoids.seats.as_mut().unwrap();
        seats.mounted.swap_remove(index);
        seats.cooldowns.push((m.seat, m.humanoid, now + 3.0));
        let reflection = &engine.reflection;
        let hooks = engine.hooks.borrow();
        let logged = replicate::logged(&state);
        if state.dom.get(m.humanoid).is_some() { instance::raw_set(&mut state, reflection, &hooks, m.humanoid, n.seat_part, Value::Nil); }
        if state.dom.get(m.seat).is_some() { instance::raw_set(&mut state, reflection, &hooks, m.seat, n.occupant, Value::Nil); }
        if state.dom.get(m.weld).is_some() { crate::services::players::destroy_tree(&mut state, reflection, &hooks, m.weld); }
        if state.dom.get(m.humanoid).is_some() { instance::raw_set(&mut state, reflection, &hooks, m.humanoid, n.sit, Value::Bool(false)); }
        // (a client standing up hears SeatPart, Sit, then the weld's removal and Occupant: the same probe, left by Jump)
        replicate::reorder(&mut state, logged, &[
            (m.humanoid, Some(n.seat_part)),
            (m.humanoid, Some(n.sit)),
            (m.weld, None),
            (m.seat, Some(n.occupant)),
        ]);
    }
}

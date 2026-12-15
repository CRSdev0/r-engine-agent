//! Rigid assemblies, integrated after PreSimulation. Geometry and script writes enter the solver at frame boundaries.
mod aero_names;
mod body;
mod broad;
mod cell_trim;
pub mod collide;
mod constraints;
mod contact;
mod controllers;
mod endpoint;
pub(crate) mod events;
pub(super) mod humanoid;
mod island;
mod ldl;
mod movers;
mod nextgen;
mod parallel;
pub use parallel::{JobThreads, enter_job, set_job_tokens};
mod rate;
pub mod rows;
mod skateboard;
mod sleep;
mod solver;
mod fallen;
mod stiffness;

use std::rc::Rc;
use std::time::Instant;
use glam::{Mat3, Quat, Vec3};
use crate::{ClassId, Engine, InstanceId, NameId, State};
use super::{gravity::{self, Input, Motion}, joints, query};
use body::{Bodies, Collider};
use broad::Broad;
use collide::{Pose, Shape};
use contact::{Contacts, Material};
use island::Islands;
use sleep::Sleep;
use solver::Solver;

#[derive(Default)]
struct Parts {
    items: Vec<InstanceId>,
    seen: Vec<Option<InstanceId>>,
}

impl Parts {
    fn add(&mut self, part: InstanceId) -> bool {
        let at = part.index as usize;
        if self.seen.len() <= at { self.seen.resize(at + 1, None); }
        if self.seen[at] == Some(part) { return false; }
        self.seen[at] = Some(part);
        self.items.push(part);
        true
    }

    fn clear(&mut self) {
        for id in self.items.drain(..) { self.seen[id.index as usize] = None; }
    }

    fn contains(&self, part: InstanceId) -> bool { self.seen.get(part.index as usize) == Some(&Some(part)) }
}

#[derive(Clone, Copy)]
struct Participation {
    anchored: NameId,
    collide: NameId,
    touch: NameId,
    query: NameId,
}

impl Participation {
    fn enabled(self, dom: &crate::dom::Dom, part: InstanceId) -> bool {
        let obj = dom.at(part);
        [self.collide, self.touch, self.query].into_iter().any(|key| {
            dom.raw_get_of(obj, key).and_then(crate::value::Value::as_bool) != Some(false)
        })
    }

    fn enters(self, state: &mut State, reflection: &crate::reflection::Reflection, part: InstanceId) -> bool {
        self.enabled(&state.dom, part) || state.dom.boolean(part, self.anchored) != Some(true)
            && joints::grid_root(state, reflection, part) == part
    }

    fn member(self, dom: &crate::dom::Dom, part: InstanceId, root: InstanceId, anchored: bool) -> bool {
        part == root && !anchored || self.enabled(dom, part)
    }
}

struct Names {
    shape: query::ShapeNames,
    world_root: ClassId,
    part: ClassId,
    terrain: ClassId,
    participation: Participation,
    group: NameId,
    gravity: NameId,
    fixed: Option<(NameId, crate::reflection::EnumItemId)>,
    fluid: aero_names::Fluid,
    spring: Option<ClassId>,
    hinge: Option<ClassId>,
    torsion: Option<ClassId>,
    humanoid: Option<ClassId>,
    align_position: Option<(ClassId, NameId)>,
    linear_velocity: Option<ClassId>,
    vector_force: Option<ClassId>,
    skateboard: Option<skateboard::Names>,
}

// One fine tick of the physics clock (step-flight, Fixed).
const FINE_DT: f32 = 1.0 / 240.0;

// A motion write needs a fresh first observation. Other changes can
// invalidate the connections and geometry used throughout a frame.
#[derive(PartialEq)]
/// What changed in the scene since the last frame. `Poses`: only rigs' own parts moved against their bodies (an animation's
/// Motor6D.Transform), which a walker's frame path reads afresh.
enum SceneEdits { None, Poses, Motion, Sleep, Other }

#[derive(Clone, Copy)]
struct Frame<'a> {
    reflection: &'a crate::Reflection,
    workspace: InstanceId,
    gravity: Vec3,
    stream: Option<f32>,
    dt: f32,
    fixed: bool,
    schedule: rows::Schedule,
    /// Air for aerodynamics, when the world has Workspace.FluidForces Experimental.
    air: Option<crate::world::aero::Air>,
}

#[derive(Clone, Copy)]
struct Substep {
    index: usize,
    dt: f32,
    gravity: Vec3,
}

impl Substep {
    fn duration(self, clock: rows::Clock) -> Option<(usize, f32)> {
        clock.starting(self.index).map(|stride| (stride, self.dt * stride as f32))
    }

    fn pair(self, bodies: &Bodies, ends: [body::BodyId; 2]) -> Option<(usize, f32)> {
        let [a, b] = ends;
        if bodies.inv_mass[a] == 0.0 { return self.duration(bodies.meta[b].clock()); }
        if bodies.inv_mass[b] == 0.0 { return self.duration(bodies.meta[a].clock()); }
        let a = self.duration(bodies.meta[a].clock())?;
        let b = self.duration(bodies.meta[b].clock())?;
        Some(if a.0 >= b.0 { a } else { b })
    }

    fn nextgen_pair(self, bodies: &Bodies, [a, b]: [body::BodyId; 2]) -> Option<(usize, f32)> {
        let active = |id: body::BodyId| bodies.inv_mass[id] > 0.0 && bodies.meta[id].prepared && !bodies.meta[id].held;
        match (active(a), active(b)) {
            (true, true) => self.pair(bodies, [a, b]),
            (true, false) => self.duration(bodies.meta[a].clock()),
            (false, true) => self.duration(bodies.meta[b].clock()),
            (false, false) => None,
        }
    }
}

/// An assembly to install: world, parts, the body to reuse, and the body a fresh one's parts came from.
type Install = (InstanceId, Rc<[InstanceId]>, Option<body::BodyId>, Option<body::BodyId>);

pub(crate) struct Physics {
    names: Names,
    dirty: bool,
    masks_changed: bool,
    written_groups: u32,
    exclusions_changed: bool,
    pending: Parts,
    /// Roots whose network owner changed since the last topology pass (they are in `pending` too).
    handed: Parts,
    candidates: Parts,
    conveyors: Parts,
    reanchored: Parts,
    roots: Parts,
    retiring: Vec<body::BodyId>,
    departing: Vec<InstanceId>,
    reserved: Vec<bool>,
    /// Assemblies to install.
    next: Vec<Install>,
    pieces: body::Pieces,
    members: Vec<InstanceId>,
    hierarchy_scratch: Vec<InstanceId>,
    flights: humanoid::walk::flight::Flights,
    /// Where the parts a script placed since the last frame were before it (none but on a frame of motion edits).
    placed: Vec<broad::Bounds>,
    reframed: Vec<body::BodyId>,
    rate_writes: Parts,
    /// Roots of the moving ends of joints connected this frame (`rate::note_connect_hold`).
    connect_holds: Parts,
    rate_members: Vec<body::BodyId>,
    prepared: usize,
    driven_bodies: Vec<body::BodyId>,
    awake_parts: usize,
    /// NextGen bodies that froze last frame and still count in GetNumAwakeParts until this frame starts.
    awake_lag: Vec<(body::BodyId, InstanceId)>,
    /// Whether a NextGen body in this world has left GetNumAwakeParts by freezing yet ([`awake_check_tick`]).
    slept_once: bool,
    /// Sleepers in their awake lag that a registry write released this frame ([`registry_lag_wake`]); `advance` moves
    /// them to `registry_wakes_due`, which the next frame's `edits` wakes.
    registry_lag_wakes: Vec<(body::BodyId, InstanceId)>,
    registry_wakes_due: Vec<(body::BodyId, InstanceId)>,
    gravity: f32,
    clock: rows::FineClock,
    bodies: Bodies,
    /// Aerodynamic surface per body id (world/aero.rs), when the world has Workspace.FluidForces Experimental. Engine
    /// side, beside the body store: only free flight (world::gravity) reads it. Every install writes its entry.
    aero: Vec<Option<Rc<crate::world::aero::AeroBody>>>,
    broad: Broad,
    sleep: Sleep,
    sleep_changed: bool,
    islands: Islands,
    contacts: Contacts,
    events: events::Events,
    solver: Solver,
    nextgen: nextgen::NextGen,
    nextgen_sleep: nextgen::SleepChecks,
    /// `Some(true)` forces the Next Generation solver, `Some(false)` the legacy one (`Options::physics_solver`).
    solver_override: Option<bool>,
    /// The place's saved `Workspace.NextGenerationPhysicsSolver`: 0 Default, 1 Disabled, 2 Enabled.
    place_solver: u32,
    mechanical_links: Option<constraints::MechanicalLinks>,
    fallen: fallen::FallenParts,
    sources: rows::Sources,
    foci: Vec<gravity::Focus>,
    spheres: Vec<(Vec3, f32)>,
    mass_parts: gravity::MassParts,
    /// Whether a legacy assembly also integrates with the welded mass a script reads as AssemblyMass (`joints::solver_mass`), as a
    /// NextGen one does. Studio 0.747 measure-humanoid/dead-passive-feet: a jointed rig held up by a VectorForce of
    /// Gravity * AssemblyMass keeps a vertical velocity of exactly 0. Kill switch: R_ENGINE_LEGACY_WELDED_MASS=0.
    legacy_welded_mass: bool,
    cell_trim: cell_trim::CellTrim,
    timings: Option<Vec<StepTiming>>,
    /// NextGen free flight holds a band promotion for 60 ticks (`R_ENGINE_PHYSICS_BAND_HOLD=0` turns it off).
    band_hold: bool,
}


#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct StepTiming {
    frame: u64,
    dt: f64,
    wall_ns: u64,
    skipped: bool,
    first_fine_tick: usize,
    last_fine_tick: usize,
}

pub(super) fn install(engine: &Rc<Engine>) {
    let r = &engine.reflection;
    let (Some(shape), Some(world_root), Some(part), Some(terrain)) = (query::ShapeNames::resolve(r), r.class_id("WorldRoot"), r.class_id("BasePart"), r.class_id("Terrain")) else { return };
    let (Some(anchored), Some(collidable), Some(group), Some(gravity)) = (r.name_id("Anchored"), r.name_id("CanCollide"), r.name_id("CollisionGroupId"), r.name_id("Gravity")) else { return };
    let (Some(touch), Some(query)) = (r.name_id("CanTouch"), r.name_id("CanQuery")) else { return };
    let participation = Participation { anchored, collide: collidable, touch, query };
    let fixed = r.name_id("PhysicsSteppingMethod").zip(r.enum_item("PhysicsSteppingMethod", "Fixed"));
    let requested = crate::env_track::var(crate::env_track::Key::R_ENGINE_PHYSICS_BIRTH_TICKS).and_then(|v| birth_ticks(&v));
    let phase = crate::env_track::var(crate::env_track::Key::R_ENGINE_PHYSICS_WORLD_PHASE).and_then(|v| v.parse::<u8>().ok()).filter(|&p| p < 4);
    let clock = rows::FineClock::new(phase, requested);
    if !engine.options.edit_mode() {
        engine.state.borrow_mut().sched.set_initial_game_time(f64::from(clock.origin) / 240.0);
    }
    engine.state.borrow_mut().physics = Some(Box::new(Physics {
        names: Names { shape, world_root, part, terrain, participation, group, gravity, fixed, fluid: aero_names::Fluid::resolve(r), spring: r.class_id("SpringConstraint"), hinge: r.class_id("HingeConstraint"), torsion: r.class_id("TorsionSpringConstraint"), humanoid: r.class_id("Humanoid"),
            align_position: r.class_id("AlignPosition").zip(r.name_id("Responsiveness")), skateboard: skateboard::Names::resolve(r),
            linear_velocity: r.class_id("LinearVelocity"),
            vector_force: r.class_id("VectorForce") }, dirty: true, masks_changed: false, written_groups: 0, exclusions_changed: true,
        pending: Parts::default(), handed: Parts::default(), candidates: Parts::default(), conveyors: Parts::default(), reanchored: Parts::default(), roots: Parts::default(), retiring: Vec::new(), departing: Vec::new(), reserved: Vec::new(), next: Vec::new(), pieces: body::Pieces::default(), members: Vec::new(),
        flights: humanoid::walk::flight::Flights::new(),
        placed: Vec::new(),
        hierarchy_scratch: Vec::new(), reframed: Vec::new(), rate_writes: Parts::default(), rate_members: Vec::new(), driven_bodies: Vec::new(), prepared: 0, awake_parts: 0, awake_lag: Vec::new(), slept_once: false, registry_lag_wakes: Vec::new(), registry_wakes_due: Vec::new(), gravity: 196.2, clock,
        connect_holds: Parts::default(),
        bodies: Bodies::default(), aero: Vec::new(), broad: Broad::default(), sleep: Sleep::default(), sleep_changed: true,
        islands: Islands::default(), contacts: Contacts::default(), events: events::Events::new(r), solver: Solver::default(),
        nextgen: nextgen::NextGen::new(), nextgen_sleep: nextgen::SleepChecks::default(), solver_override: engine.options.physics_solver.map(|s| s == crate::PhysicsSolver::NextGeneration), place_solver: 0, mechanical_links: None, sources: rows::Sources::default(), foci: Vec::new(), spheres: Vec::new(),
        fallen: fallen::FallenParts::new(r),
        mass_parts: Vec::new(), timings: crate::env_track::var_os(crate::env_track::Key::R_ENGINE_PHYSICS_TIMING).filter(|v| v == "1").map(|_| Vec::with_capacity(1024)),
        legacy_welded_mass: crate::env_track::var_os(crate::env_track::Key::R_ENGINE_LEGACY_WELDED_MASS).is_none_or(|v| v != "0"),
        band_hold: crate::env_track::var_os(crate::env_track::Key::R_ENGINE_PHYSICS_BAND_HOLD).is_none_or(|v| v != "0"),
        cell_trim: Default::default(),
    }));

    engine.state.borrow_mut().joints.physics_links = Some(Vec::new());
    let mut hooks = engine.hooks.borrow_mut();
    let parts: Vec<_> = r.classes.iter().map(|class| class.is_a(part) && !class.is_a(terrain)).collect();
    let parts = Rc::new(parts);
    let hier = parts.clone();
    let roots: Vec<_> = r.classes.iter().map(|class| class.is_a(world_root)).collect();
    let exclusion = r.class_id("NoCollisionConstraint");
    if let Some(class) = exclusion { engine.state.borrow_mut().dom.count_of_class(class); }
    hooks.hierarchy_changed.push(Box::new(move |state, id, old, new| {
        let Some(workspace) = state.collection.departures.workspace() else { return };
        let Some(scene) = &mut state.physics else { return };
        let in_workspace = |parent| parent == workspace || state.dom.home(parent) == Some(workspace) && state.dom.get(parent).is_some_and(|obj| !roots[obj.class as usize]);
        let (was, is) = (old.is_some_and(in_workspace), new.is_some_and(in_workspace));
        if was && !is && !scene.fallen.stepped.is_empty() {
            scene.hierarchy_scratch.push(id);
            while let Some(node) = scene.hierarchy_scratch.pop() {
                if scene.fallen.stepped.remove(&node) { scene.fallen.departed.insert(node); }
                if let Some(obj) = state.dom.get(node) { obj.children.copy_to(&mut scene.hierarchy_scratch); }
            }
        }
        if scene.dirty { return; }
        if !was && !is { return; }
        scene.hierarchy_scratch.push(id);
        while let Some(node) = scene.hierarchy_scratch.pop() {
            let Some(obj) = state.dom.get(node) else { continue };
            if roots[obj.class as usize] { continue; }
            if exclusion == Some(obj.class) || hier[obj.class as usize] && exclusion.is_some_and(|class| state.dom.tracked_count(class) != 0) {
                scene.exclusions_changed = true;
            }
            if hier[obj.class as usize] {
                scene.bodies.endpoints.mark(node);
                scene.bodies.endpoints.mark_root(node);
                if scene.bodies.find(node).is_some() {
                    scene.pending.add(node);
                } else if state.dom.home(node) == Some(workspace) {
                    if participation.enabled(&state.dom, node) { scene.pending.add(node); }
                    else if state.dom.boolean(node, anchored) != Some(true) { scene.candidates.add(node); }
                }
            }
            obj.children.copy_to(&mut scene.hierarchy_scratch);
        }
    }));
    let properties: Vec<_> = ["CFrame", "Name", "Size", "Shape", "Anchored", "CanCollide", "CanTouch", "CanQuery", "Massless", "Material", "CustomPhysicalProperties",
        "CollisionGroup", "CollisionGroupId", "RootPriority"].into_iter()
        .chain(crate::derived::material_variant_physics().then_some("MaterialVariant")).filter_map(|s| r.name_id(s)).collect();
    let name = r.name_id("Name");
    let size = r.name_id("Size");
    let group_name = r.name_id("CollisionGroup");
    hooks.add_property_hook_for(&properties, Box::new(move |state, id, key| {
        let Some(scene) = &mut state.physics else { return };
        if key == anchored || key == scene.names.shape.cframe {
            scene.bodies.endpoints.mark(id);
            scene.bodies.endpoints.mark_root(id);
        }
        let Some(body) = scene.bodies.find(id) else {
            if ![anchored, collidable, touch, query].contains(&key) || !parts[state.dom.at(id).class as usize] { return; }
            let Some(workspace) = state.collection.departures.workspace() else { return };
            if state.dom.home(id) == Some(workspace) {
                if key == anchored && !scene.dirty { scene.reanchored.add(id); }
                if participation.enabled(&state.dom, id) {
                    scene.pending.add(id);
                } else if key == anchored {
                    scene.candidates.add(id);
                }
            }
            return;
        };
        if (key == touch || key == query) && participation.enabled(&state.dom, id) { return; }
        if Some(key) == group_name {
            scene.events.group_changed(id);
            scene.bodies.meta[body].group_written = true;
        } else {
            scene.events.property_written(id, key == scene.names.shape.cframe || Some(key) == size);
        }
        let resized_asleep = Some(key) == size && scene.sleep.sleeping(body);
        let m = &scene.bodies.meta[body];
        let keep_resize_asleep = resized_asleep && scene.next_generation() && !m.reframe
            && (m.keep_resize_asleep || !scene.bodies.parts[m.parts.clone()].iter().any(|part|
                scene.pending.seen.get(part.index as usize) == Some(&Some(*part))));
        scene.bodies.meta[body].resized_asleep = resized_asleep;
        scene.bodies.meta[body].keep_resize_asleep = keep_resize_asleep;
        if key == scene.names.shape.cframe && scene.bodies.meta[body].valid && super::frame::affine_of(state.dom.raw_get(id, key)).is_finite() {
            scene.note_pose(body);
        } else if Some(key) != name || scene.bodies.meta[body].parts.len() > 1 {
            scene.pending.add(id);
        }
    }));
    if let Some(can_touch) = r.name_id("CanTouch") {
        let owner = Rc::downgrade(engine);
        hooks.add_property_hook_for(&[can_touch], Box::new(move |state, id, _| {
            if let Some(engine) = owner.upgrade() {
                let _ = events::sync_interest(&engine, state, id, events::InterestChange::CanTouch);
            }
        }));
    }
    if let Some(exclusion) = exclusion {
        let keys: Vec<_> = ["Part0", "Part1", "Enabled"].into_iter().filter_map(|name| r.name_id(name)).collect();
        hooks.add_property_hook_for(&keys, Box::new(move |state, id, _| {
            if state.dom.at(id).class == exclusion && let Some(scene) = &mut state.physics { scene.exclusions_changed = true; }
        }));
    }
    let velocity: Vec<_> = ["Velocity", "RotVelocity", "AssemblyLinearVelocity", "AssemblyAngularVelocity"].into_iter().filter_map(|s| r.name_id(s)).collect();
    hooks.add_property_hook_for(&velocity, Box::new(|state, id, _| {
        let stepping = state.gravity.is_stepping();
        if let Some(scene) = &mut state.physics && let Some(body) = scene.bodies.find(id) {
            // (a script's velocity write after the body's first step: NextGen checks its sensor touches on a substep, events.rs
            // sample; publication writes these too, with `stepping` set)
            if !stepping && !scene.bodies.meta[body].first { let root = scene.bodies.meta[body].root; scene.events.scripted.insert(root); }
            scene.bodies.drive_samples.discard(body);
            scene.note_rate_write(body);
            scene.refresh_motion(body);
        }
    }));
    hooks.add_property_hook_for(&[gravity], Box::new(|state, world, _| {
        if let Some(scene) = &mut state.physics {
            scene.sleep_changed |= scene.sleep.gravity_changed(&mut scene.bodies, world, scene.clock.next, &mut scene.events);
        }
    }));
    hooks.instance_freed.push(Box::new(move |state, id| {
        if let Some(scene) = &mut state.physics {
            scene.events.freed(&state.dom, id);
            scene.fallen.stepped.remove(&id);
            scene.fallen.departed.remove(&id);
            scene.events.scripted.remove(&id);
            if exclusion == Some(state.dom.at(id).class) { scene.exclusions_changed = true; }
            scene.bodies.endpoints.mark(id);
            scene.bodies.endpoints.mark_root(id);
            if scene.bodies.find(id).is_some() { scene.pending.add(id); }
        }
    }));
    drop(hooks);
    events::install(engine);
    movers::install(engine);
    controllers::install(engine);
    if let (Some(workspace), Some(count)) = (r.class_id("Workspace"), r.name_id("GetNumAwakeParts")) {
        engine.behaviors.borrow_mut().add_method(workspace, count, crate::services::method(|_, engine, _, _| {
            // Studio 0.747 sleep-writes: a write wakes a part at the simulation step, never inside the write itself.
            let n = engine.state.borrow().physics.as_ref().map_or(0, |scene| scene.awake_parts);
            Ok(crate::lua::values([mlua::Value::Number(n as f64)]))
        }));
    }
    constraints::install(engine);
}

/// Without physics nothing keeps the awake count: Workspace:GetNumAwakeParts answers 0 and reports itself, like the
/// Humanoid states physics decides (world/humanoid.rs).
pub(super) fn install_count_without_physics(engine: &Rc<Engine>) {
    let r = &engine.reflection;
    if let (Some(workspace), Some(count)) = (r.class_id("Workspace"), r.name_id("GetNumAwakeParts")) {
        engine.behaviors.borrow_mut().add_method(workspace, count, crate::services::method(|lua, engine, _, _| {
            engine.missing(lua, "Workspace", "GetNumAwakeParts (the count physics keeps)")?;
            Ok(crate::lua::values([mlua::Value::Number(0.0)]))
        }));
    }
}

/// The smallest half extent a NextGen Block collides at along each axis: Studio 0.749 collides a Block thinner than 0.05
/// studs as 0.05 thick, the same floor as its mass ([`gravity`]'s MASS_MIN_SIZE) and as a Box-fidelity MeshPart's
/// ([`crate::meshes_collision::box_half`]). CONTACT-O zz-probe/thin-plate-dense: a 1-stud cube landing on a 60 Hz step
/// is caught when it starts within (0.05 - t) / 2 of a plate t thick (t = 0.001: 0.0197 caught, 0.0247 missed; 0.01:
/// 0.0197 / 0.0247; 0.03: 0.0097 / 0.0147), and falls through otherwise; zz-probe/thin-plate-rest: a cube placed 0.02
/// above a 0.001 plate rests there (0.0183 above the real top at frame 89, where r-engine let it drop 0.05), and a cube on a
/// 0.001, 0.01 or 0.03 plate, or a 0.001 plate on a floor, starts in contact at once, as one overlapping does.
/// `R_ENGINE_NEXTGEN_THIN_FLOOR=0` collides the part's own size.
const COLLISION_MIN_HALF: f32 = 0.025;

fn thin_floor() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_THIN_FLOOR, &ON, |value| value.is_none_or(|v| v != "0"))
}

/// Studio 0.749 fo-probe/wake-hard and wake-stack, residues 0-3: a striker that wakes a sleeping plate also wakes the box
/// asleep on it and the box asleep on that box. All three are in the strike frame's first solve. A velocity write on the
/// plate leaves its load asleep (fo-probe/hold-slide), and a 0.5 stud/s push wakes nothing (fo-probe/wake-gentle), so
/// only an impact wake reaches the loads. `R_ENGINE_IMPACT_WAKES_LOADS=0` wakes the struck body alone.
fn impact_wakes_loads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_IMPACT_WAKES_LOADS, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// Studio 0.749 scratch/cellwake lane A, residues 0 and 3: an impact wake also wakes, in the same frame, every sleeper
/// whose 0.3-padded bounds touch an eight-stud contact cell of the struck body, touching it or not. Those cell-mates
/// wake nothing further: a straddler woken from cell 1 leaves its cell-2 neighbour asleep. A velocity write wakes no
/// cell-mate. r-engine takes the cells of every body the impact wakes (the struck body's sleep group, riders and loads), as
/// lane E needs: its plate strike wakes Qhi, which shares a cell with the upper boxes only. The sleepers a struck body
/// rests on wake with it and bring their own cells (scratch/cellwake2 lane N: T on the plank Pk wakes Z, which shares a
/// cell with Pk only). That goes one level down: no Studio take has shown the supports' own supports waking.
/// `R_ENGINE_IMPACT_WAKES_CELLS=0` turns both off.
fn impact_wakes_cells() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_IMPACT_WAKES_CELLS, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// A filter change (a NoCollisionConstraint edit, or a collision-group mask write through an open touch) wakes a body
/// without the aligned release hold only while the body still counts as awake: in the frame after it froze, before
/// GetNumAwakeParts drops it (`awake_lag`). Woken after that, it takes the hold like any other release. Studio 0.749
/// events/filter-sleep-frame (ten balls resting inside walls, released on frames 25 to 48, residues 1 and 2): balls
/// released while the count still holds them push out once a frame, the rest four (residue 1) or two (residue 2);
/// events/filter-group-sleeper: long-asleep balls take the hold whatever the filter edit; events/filter-switch-causes,
/// TogetherStill: a mask write and a constraint disable in the same slice, in the ball's lag frame, push it out once a
/// frame at all four residues. `R_ENGINE_FILTER_WAKE_LAG=0` restores the exemption for every constraint-edit wake and none for
/// a mask write's.
fn filter_wake_in_lag() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_FILTER_WAKE_LAG, &ON, |value| value != Some("0"))
}

/// Marks the bodies a filter change woke (`awake[from..]`) as filter wakes: with [`filter_wake_in_lag`], those still
/// counted awake; without it, every one a constraint edit woke (`edit`) and none a mask write woke.
fn mark_filter_wakes(bodies: &mut body::Bodies, from: usize, edit: bool) {
    let lag = filter_wake_in_lag();
    if !lag && !edit { return; }
    for index in from..bodies.awake.len() {
        let id = bodies.awake[index];
        let m = &mut bodies.meta[id];
        if !lag || m.published_awake != 0 { m.filter_wake = true; }
    }
}

/// A collision-group change wakes a body as a filter change ([`mark_filter_wakes`]): a write to its own part's
/// CollisionGroup (the part is indexed again, so the wake comes in the retiring pass) and a registry write that changes its
/// group bits or names its group (`update_masks`, which runs first when both come in one frame). Studio 0.749
/// events/filter-sleep-property (balls let into their walls by their own group, released by writing CollisionGroup =
/// "Default" on frames 25 to 48, residues 1 and 2): the release in the frame after the ball froze pushes out once a frame,
/// later ones take the release hold, as in events/filter-sleep-frame. `R_ENGINE_GROUP_FILTER_WAKE=0` gives both the hold.
/// `update_masks` marks a wake only when the part's own CollisionGroup was also written in that frame
/// ([`registry_wake_hold`]), so a property write behaves the same with or without a registry write beside it. Not
/// measured: a registry write alone releasing a sleeper in its lag frame (events/filter-sleep-registry still diverges
/// at frame 31 with or without this switch).
fn group_filter_wake() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_GROUP_FILTER_WAKE, &ON, |value| value != Some("0"))
}

/// A registry write alone (no write to the part's own CollisionGroup in that frame) is not a filter wake, so a
/// sleeper released that way in its lag frame takes the release hold like the later releases. Studio 0.749
/// events/filter-sleep-registry (the filter-sleep-property balls released by `CollisionGroupSetCollidable` on their
/// group and the wall's, frames 25 to 48, residues 1 and 2): the hold lowers its frame-31 peak from 0.199 to 0.082 stud,
/// and [`registry_lag_wake`] moves that release to the next frame. `R_ENGINE_REGISTRY_WAKE_HOLD=0` marks it as a filter wake.
fn registry_wake_hold() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_REGISTRY_WAKE_HOLD, &ON, |value| value != Some("0"))
}

/// A registry write alone (no write to the part's own CollisionGroup in that frame) doesn't wake a NextGen sleeper in its
/// awake lag (the frame after it froze, while GetNumAwakeParts still counts it): the ball stays still that frame and the
/// next frame releases it with the aligned hold, step for step as a release written in that next frame. Studio 0.749
/// events/filter-sleep-registry: the ball released in its lag frame (At31 at residue 1, At32 at residue 2) doesn't move
/// in that frame and then matches the ball released one frame later (At32, At33) on every frame, and GetNumAwakeParts
/// leaves it out the frame after the write (4 at residue 1 on frame 32, 5 at residue 2 on frame 33). A write to the
/// part's own CollisionGroup in the lag frame still pushes out once a frame (events/filter-sleep-property).
/// `R_ENGINE_REGISTRY_LAG_WAKE=0` wakes it in the frame of the write.
fn registry_lag_wake() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_REGISTRY_LAG_WAKE, &ON, |value| value != Some("0"))
}

/// Whether a registry write (`written`, the groups it named) leaves the wake of sleeper `id` to the next frame
/// ([`registry_lag_wake`]).
fn defers_registry_wake(sleep: &Sleep, b: &Bodies, id: body::BodyId, written: u32, next_generation: bool) -> bool {
    next_generation && written != 0 && sleep.sleeping(id) && b.meta[id].published_awake != 0 && !b.meta[id].group_written
        && registry_lag_wake()
}

/// Whether a body that freezes in contact leaves GetNumAwakeParts on its freeze frame instead of a frame later
/// (`awake_lag`). Studio 0.749 measure-contact/sleep-birth-grid (resting cubes born on frames 0, 5, ... 25, residues 0
/// to 3) and measure-contact/sleep-{writes,gravity,speeds}: every cube's last position change is r-engine's freeze frame,
/// and the count drops on that frame at creation residues 0 and 3 and one frame later at 1 and 2. At residue 2 the
/// frame-0 cube drops late but cubes born on later frames drop on their freeze frame: this rule decides the world's
/// first freeze, [`awake_check_tick`] the later ones. A body without contact keeps the lag at every residue
/// (events/awake-visual-members, events/filter-switch-causes TogetherStill).
/// `R_ENGINE_AWAKE_LAG_RESIDUE=0` keeps it at every residue.
fn awake_drop_on_freeze(origin: u8) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    matches!(origin & 3, 0 | 3)
        && crate::env_track::cached(crate::env_track::Key::R_ENGINE_AWAKE_LAG_RESIDUE, &ON, |value| value != Some("0"))
}

/// After the world's first freeze, a NextGen body that freezes in contact leaves GetNumAwakeParts on the frame after the
/// one that held its sleep check's tick: on its freeze frame when the check's deadline passed during the previous
/// frame's step (`SleepChecks::froze_late`), a frame later when the check fell on this frame's step.
/// Studio 0.749 measure-contact/sleep-birth-grid: the cubes born on frames 5 to 25 leave the count on their freeze frame
/// at every residue but 1 (residue 2 too, check 3 ticks before the step); measure-contact/sleep-writes: the cube frozen
/// again after each write (f190, f270, ...) at residue 2 as well; events/sleep-entry-release: balls 14 to 29 on their
/// freeze frame at residues 0, 2 and 3 and a frame later at 1. The world's first freeze keeps [`awake_drop_on_freeze`]:
/// a fitted proxy, not a mechanism, resting on the frame-0 cubes (late at residue 2) and sleep-entry-release's first
/// ball (f43), which still leaves a frame later than r-engine at residues 0 and 3 (one awake note off at f44). No tick grid
/// separates that ball from ball 14. Lead: the awake counter's own update clock may start at the world's first freeze.
/// `R_ENGINE_AWAKE_CHECK_TICK=0` keeps the residue rule for every freeze.
fn awake_check_tick() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_AWAKE_CHECK_TICK, &ON, |value| value != Some("0"))
}

/// [`broad::Broad::remember_moved_load`]: a sleeping load moved by a pose write takes one step on its old support contact,
/// and a sleeping support under it keeps sleeping. NextGen only. `R_ENGINE_MOVED_LOAD=0` drops the old contact and wakes the
/// support.
fn moved_load_rule() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_MOVED_LOAD, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// Studio 0.749 wake-triggers/struck-sleeper-sink, 48 lanes over residues 0-3: a sleeper an awake body strikes from
/// above while already overlapping it loses its pairs with anchored bodies for every step of that frame (they are left
/// out of the frame's gather), and sinks into the floor (r0 A0.3 and A0.5: without it r-engine leaves the support 0.18-0.22
/// stud high). These lanes don't separate the whole frame from a single substep. A support already awake (a cell-mate
/// woken a step earlier) keeps its floor, and so does one struck sideways while overlapping (Studio EBallKeptStruck,
/// 0.015 deep at 7 stud/s, r1 and r3). The wake itself stays a predicted hit: Studio wakes a sleeper the step before
/// contact (A lanes, 0.068 stud short at 9 stud/s), so the sink applies only to sleepers still asleep once overlapped.
/// Gates, logged on the 48 lanes and 8 board scenes: every overlapping strike in the lanes comes straight down (cos 1.0
/// to gravity, 9.8-18.8 stud/s). On the board, strikes from above are at cos >= 0.993 and side strikes (pool-break,
/// settled-tower-side-impulse, spiral-two-fronts, settling-shelves) at cos <= 0.044, so any angle cutoff in 0.05-0.99
/// keeps every row; 0.5 is unmeasured inside that range. The closing cutoff is the wake's 1 stud/s: the lanes allow
/// 0-9.8, and stacking/heavy-on-light bounds it from above (a strike at 1.015 stud/s sinks there). Not separated by
/// these lanes: a struck sleeper that is also a moved load may get its anchored support back through the retained
/// contacts (`Broad::include_retained` runs after the drop). NextGen only. `R_ENGINE_STRUCK_SINK=0` keeps every contact
/// of a struck sleeper.
pub(super) fn struck_sink() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_STRUCK_SINK, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// A sleeper keeps its velocity reading, so a striker closes on it at their relative speed, spin at the contact point
/// included. Studio 0.749 scratch/tower30-all, residues 1 and 2: layers reporting up to 2.39 stud/s settle onto sleeping
/// layers reporting 0.20-0.32 stud/s less and don't wake them, while a 1.5 stud/s strike on a still sleeper does
/// (scratch/cellwake). NextGen only. `R_ENGINE_IMPACT_RELATIVE=0` closes at the striker's own speed.
fn impact_relative() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_IMPACT_RELATIVE, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// Anchored MeshParts enter physics as one conservative placeholder box collider and lazily
/// decode/expand into their exact convex hulls on first broadphase overlap before narrowphase.
/// `R_ENGINE_PHYSICS_LAZY_MESH_COLLIDERS=0` eagerly builds all anchored convex hulls at assembly.
fn lazy_mesh_colliders_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_PHYSICS_LAZY_MESH_COLLIDERS, &ON, |value| value != Some("0"))
}

/// Emit each convex piece with its pose relative to the part and its own local bounds centre and half extents, with the
/// Next Generation solver's mesh and union surfaces when `next_generation`. With `floor`, a Block collides at least
/// [`COLLISION_MIN_HALF`] along each axis.
fn solver_colliders(state: &State, part: &query::Solid, next_generation: bool, floor: bool, mut emit: impl FnMut(Shape, Pose, Vec3, Vec3)) {
    if crate::meshes_collision::colliders(state, part.part, part.half_extents() * 2.0, next_generation, &mut emit) {
        return;
    }
    let mut half = crate::meshes_collision::box_half(state, part.part, part.half_extents());
    if floor && matches!(part.shape, query::Shape::Box(_)) { half = half.max(Vec3::splat(COLLISION_MIN_HALF)); }
    let shape = match part.shape {
        query::Shape::Ball(r) => Shape::Ball { r },
        query::Shape::Box(_) | query::Shape::Truss(_) => Shape::Box { half },
        query::Shape::Cylinder(half_len, r) => Shape::Cylinder { half_len, r },
        query::Shape::Wedge(half) => Shape::Wedge { half },
        query::Shape::CornerWedge(half) => Shape::CornerWedge { half },
    };
    emit(shape, Pose::IDENTITY, Vec3::ZERO, half);
}

fn group_index(state: &State, part: InstanceId, name: NameId) -> Option<usize> {
    let group = state.dom.number(part, name).unwrap_or(0.0);
    (0.0..f64::from(u32::BITS)).contains(&group).then_some(group as usize)
}

fn collision_filter(state: &State, part: InstanceId, name: NameId, masks: &[u32]) -> (u32, u32) {
    group_index(state, part, name).map_or((0, u32::MAX), |g| (1 << g, masks[g]))
}

fn rim(shape: &query::Shape, half: Vec3) -> f32 {
    match shape {
        query::Shape::Ball(r) => *r,
        query::Shape::Cylinder(height, radius) => height.hypot(*radius),
        _ => half.length(),
    }
}

/// One Newton–Schulz step in double, `1.5·R − 0.5·R·(RᵀR)` on rows, each sum in index order.
pub(crate) fn newton_schulz64(r: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let gram: [[f64; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| r[0][i] * r[0][j] + r[1][i] * r[1][j] + r[2][i] * r[2][j]));
    std::array::from_fn(|i| std::array::from_fn(|j| 1.5 * r[i][j] - 0.5 * (r[i][0] * gram[0][j] + r[i][1] * gram[1][j] + r[i][2] * gram[2][j])))
}

/// Studio 0.749's NextGen pose step ([`body::frame_step`]) of a stored float32 frame turning at `spin` for `dt`, by the raw
/// ω·dt (float32 ω times float32 dt, kept in float64): a free single part's frame steps by the solver bodies' law.
pub(crate) fn raw_frame_step(stored: Mat3, spin: Vec3, dt: f32) -> Mat3 {
    body::frame_step(stored, body::FrameTurn::Raw(spin.to_array().map(|c| f64::from(c) * f64::from(dt))))
}

/// [`newton_schulz64`] of a double matrix (rows), rounded to float32 once at the end. An anisotropic part's free turn
/// (gravity.rs, `Trapezoid`) stores its float64 rotation through it.
pub(crate) fn orthonormal_step64(r: [[f64; 3]; 3]) -> Mat3 {
    let n = newton_schulz64(r);
    let column = |j: usize| Vec3::new(n[0][j] as f32, n[1][j] as f32, n[2][j] as f32);
    Mat3::from_cols(column(0), column(1), column(2))
}

fn motion_input(input: Input) -> Input {
    let finite = |v: Vec3| if v.is_finite() { v } else { Vec3::select(v.is_finite_mask(), v, Vec3::ZERO) };
    Input { linear: finite(input.linear), spin: finite(input.spin), push: finite(input.push),
        twist: finite(input.twist), blast_twist: finite(input.blast_twist), ..input }
}

/// Mirror the place's saved `Workspace.NextGenerationPhysicsSolver` (RolloutState: 0 Default, 1 Disabled, 2 Enabled).
pub(crate) fn set_place_solver(state: &mut State, value: u32) {
    let Some(scene) = &mut state.physics else { return };
    let before = scene.next_generation();
    scene.place_solver = value;
    if before != scene.next_generation() && let Some(links) = scene.mechanical_links.clone() { links.solver_changed(state); }
}

impl Physics {
    /// Whether this world steps with the Next Generation solver: the host's override, else the place's setting, with
    /// `Default` resolved through `nextgen::DEFAULT_IS_NEXTGEN`.
    pub(super) fn next_generation(&self) -> bool {
        self.solver_override.unwrap_or(match self.place_solver { 2 => true, 1 => false, _ => nextgen::DEFAULT_IS_NEXTGEN })
    }

    fn withdraw_published(&mut self, body: body::BodyId) {
        self.bodies.meta[body].publish_awake(&mut self.awake_parts, 0);
    }

    pub(crate) fn clock_summary(&self, state: &State, workspace: InstanceId) -> serde_json::Value {
        let fixed = self.fixed(state, workspace);
        let phase_source = if self.clock.phase_override.is_some() { "override" } else if self.clock.measured_birth.is_some() { "birthTicks" } else { "default" };
        serde_json::json!({ "method": if fixed { "Fixed" } else { "Adaptive" },
            "birthTicks": if fixed { Some(4) } else { self.clock.measured_birth },
            "source": if fixed { "fixed" } else if self.clock.measured_birth.is_some() { "override" } else { "default" },
            "phaseVersion": 2, "worldPhase": self.clock.origin, "phaseSource": phase_source,
            "solver": if self.next_generation() { "nextgen" } else { "legacy" },
            "firstFrameFineTicks": self.clock.first_slots })
    }

    fn fixed(&self, state: &State, workspace: InstanceId) -> bool {
        self.names.fixed.is_some_and(|(name, fixed)| state.dom.raw_get(workspace, name).and_then(crate::value::Value::as_enum) == Some(fixed))
    }

    pub(crate) fn timing_summary(&self) -> Option<serde_json::Value> {
        let steps = self.timings.as_ref()?;
        Some(serde_json::json!({ "steps": steps.len(), "skippedSteps": steps.iter().filter(|s| s.skipped).count(),
            "simulatedSeconds": steps.iter().map(|s| s.dt).sum::<f64>(),
            "wallNs": steps.iter().map(|s| s.wall_ns).sum::<u64>(), "frames": steps }))
    }

    pub(crate) fn pivot_holds_apart(&self, a: InstanceId, b: InstanceId) -> bool { self.broad.pivots.contains(a, b) }

    pub(crate) fn mask_written(&mut self, groups: u32, affects: impl Fn(InstanceId, InstanceId) -> bool) {
        self.written_groups |= groups;
        self.broad.wake.clear();
        self.events.mask_written(&self.bodies, affects, &mut self.broad.wake);
        for &id in &self.broad.wake {
            if !self.sleep.sleeping(id) { continue; }
            let from = self.bodies.awake.len();
            self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events);
            mark_filter_wakes(&mut self.bodies, from, false);
        }
    }

    pub(crate) fn geometry_changed(&mut self) { self.masks_changed = true; }

    fn note_pose(&mut self, id: body::BodyId) {
        self.note_rate_write(id);
        if !self.bodies.meta[id].reframe {
            let moved_asleep = self.next_generation() && self.bodies.inv_mass[id] > 0.0 && self.sleep.sleeping(id);
            self.bodies.meta[id].reframe = true;
            self.bodies.meta[id].moved_asleep = moved_asleep;
            self.reframed.push(id);
        }
    }

    pub(super) fn untracked_visual(&self, dom: &crate::dom::Dom, part: InstanceId) -> bool {
        self.bodies.find(part).is_none() && !self.names.participation.enabled(dom, part)
    }

    /// Whether this side has stepped the assembly at `root` as a free body.
    pub(crate) fn stepped(&self, root: InstanceId) -> bool {
        self.bodies.find(root).is_some_and(|id| self.bodies.inv_mass[id] > 0.0 && !self.bodies.meta[id].first)
    }

    /// The assemblies in `world`: each root and its centre of mass, anchored ones and the ones another side steps (installed
    /// fixed) included (automatic ownership by distance, world/ownership.rs).
    pub(crate) fn assembly_roots(&self, world: InstanceId) -> impl Iterator<Item = (InstanceId, Vec3)> + '_ {
        let bodies = &self.bodies;
        bodies.meta.iter().enumerate().filter(move |&(_, m)| m.valid && m.world == world).map(|(id, m)| (m.root, bodies.pos[id]))
    }

    pub(crate) fn ownership_changed(&mut self, root: InstanceId) {
        self.pending.add(root);
        self.handed.add(root);
    }

    pub(crate) fn motion_changed(&mut self, part: InstanceId) {
        self.bodies.endpoints.mark(part);
        self.bodies.endpoints.mark_root(part);
        if let Some(id) = self.bodies.find(part) { self.refresh_motion(id); }
    }

    fn refresh_motion(&mut self, id: body::BodyId) {
        if self.bodies.inv_mass[id] == 0.0 {
            self.note_pose(id);
        } else {
            self.bodies.meta[id].refresh = true;
            self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events);
        }
    }

    fn assemble(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup,
        world: InstanceId, parts: &[InstanceId], reuse: Option<body::BodyId>) -> body::BodyId {
        let root = parts[0];
        let next_generation = self.next_generation();
        let welded_mass = next_generation || self.legacy_welded_mass;
        let flags = self.names.participation;
        let anchored = state.dom.boolean(root, flags.anchored) == Some(true);
        self.members.clear();
        self.members.extend(parts.iter().copied().filter(|&part| flags.member(&state.dom, part, root, anchored)));
        let carries_visuals = !anchored && self.members.len() != parts.len();
        let assembly = parts;
        let parts = &self.members[..];
        let p = &mut self.pieces;
        p.clear();
        p.masses.extend(parts.iter().enumerate().map(|(i, &part)| gravity::solver_mass(state, setup, i, part, next_generation)));
        let mut mass = if carries_visuals {
            // A joint-carried visual can still contribute to its carrier's mass and inertia.
            gravity::body_with_scratch(state, setup, assembly, &mut self.mass_parts, |i, part| gravity::solver_mass(state, setup, i, part, next_generation))
        } else {
            gravity::body_with_scratch(state, setup, parts, &mut self.mass_parts, |i, _| p.masses[i])
        };
        if welded_mass && !anchored && assembly.len() > 1
            && let Some(grouped) = joints::solver_mass(state, &engine.reflection, root, setup) {
            mass.mass = grouped;
        }
        let valid = Bodies::valid(&mass);
        let names = &self.names;
        let masks = crate::services::physics::contact_masks(engine, state, world);
        let mut radius = 0.0_f32;
        let mut flight_shape = FlightShape::Other;
        let mut box_bounds = (!anchored && !carries_visuals && parts.len() > 1)
            .then_some((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)));
        let mut min_edge = f32::INFINITY;
        let mut aero_body = (!anchored && valid && names.fluid.active(state, world)).then(crate::world::aero::AeroBody::default);
        let mut defer_meshes = anchored && valid && lazy_mesh_colliders_enabled();
        let mut any_deferred_candidate = false;
        if defer_meshes {
            for &member in parts {
                let collidable = state.dom.boolean(member, flags.collide) != Some(false);
                let (can_touch, _) = self.events.flags(state, member);
                if !(collidable || can_touch) { continue; }
                let solid = query::solid_with(state, &engine.reflection, &names.shape, member);
                let frame_pos = Vec3::from(solid.frame.translation) - mass.centre;
                let frame_rot = Mat3::from(solid.frame.matrix3);
                if !(frame_pos.is_finite() && frame_rot.is_finite() && solid.half_extents().is_finite()) { continue; }
                if crate::meshes_collision::deferred_bounds(state, member, solid.half_extents() * 2.0, next_generation).is_some() {
                    any_deferred_candidate = true;
                } else {
                    defer_meshes = false;
                    break;
                }
            }
            defer_meshes &= any_deferred_candidate;
        }
        let mut has_deferred = false;
        for (index, &member) in parts.iter().enumerate() {
            let solid = query::solid_with(state, &engine.reflection, &names.shape, member);
            if assembly.len() == 1 {
                // Studio 0.749 zz-probe/spin-band-classes: FlagStand, Seat and SkateboardPlatform fly a plain Part's
                // cuboid band (10 of 10 lanes). A MeshPart or union only collides as its bounding box here, so it has none.
                // A SkateboardPlatform changes rate at a Part's speed cuts (measure-movers/skateboard-air: on both band
                // changes the 2x1x4 boards gain the 2 + 1 carried ticks of their 1.5 g, the first at f10).
                let block_part = engine.reflection.is_a(state.dom.at(member).class, "Part");
                flight_shape = FlightShape::from_part(solid.shape, Mat3::from(solid.frame.matrix3), block_part);
            }
            let edge = 2.0 * solid.half_extents().min_element();
            if edge > 0.0 { min_edge = min_edge.min(edge); }
            let frame = Pose { pos: Vec3::from(solid.frame.translation) - mass.centre, rot: Mat3::from(solid.frame.matrix3) };
            if let Some(aero) = &mut aero_body {
                let forces = names.fluid.part_enabled(state, member);
                match solid.shape {
                    query::Shape::Ball(r) => aero.add_ball(frame.pos, 2.0 * r, forces),
                    query::Shape::Box(half) | query::Shape::Truss(half) => aero.add_box(frame.pos, frame.rot, half, forces, 1.0),
                    // (not measured yet: a wedge, corner wedge or cylinder flies as its box with its own volume)
                    query::Shape::Wedge(half) => aero.add_box(frame.pos, frame.rot, half, forces, 0.5),
                    query::Shape::CornerWedge(half) => aero.add_box(frame.pos, frame.rot, half, forces, 1.0 / 3.0),
                    query::Shape::Cylinder(length, radius) => aero.add_box(frame.pos, frame.rot, Vec3::new(length, radius, radius), forces, std::f32::consts::FRAC_PI_4),
                }
            }
            if let Some((lo, hi)) = &mut box_bounds {
                if let query::Shape::Box(half) = solid.shape {
                    let extent = frame.rot.x_axis.abs() * half.x + frame.rot.y_axis.abs() * half.y + frame.rot.z_axis.abs() * half.z;
                    *lo = lo.min(frame.pos - extent);
                    *hi = hi.max(frame.pos + extent);
                } else { box_bounds = None; }
            }
            radius = radius.max(frame.pos.length() + rim(&solid.shape, solid.half_extents()));
            p.poses.push(frame);
            let start = p.colliders.len();
            let collidable = state.dom.boolean(member, flags.collide) != Some(false);
            let (can_touch, interested) = self.events.flags(state, member);
            if valid && frame.pos.is_finite() && frame.rot.is_finite() && solid.half_extents().is_finite()
                && (collidable || can_touch) {
                let (group, mask) = collision_filter(state, member, names.group, &masks);
                let material = Material::from_properties(gravity::physical_properties(state, setup, member));
                let entered = if can_touch { super::broadphase::entered_at(state, member) } else { 0 };
                if defer_meshes
                    && let Some((centre, half)) = crate::meshes_collision::deferred_bounds(state, member, solid.half_extents() * 2.0, next_generation)
                {
                    radius = radius.max((frame.pos + frame.rot * centre).length() + half.length());
                    let pose = Pose { pos: mass.centre + frame.pos, rot: frame.rot };
                    p.colliders.push(Collider {
                        body: 0, part: member, serial: state.dom.at(member).serial, entered, part_index: index,
                        shape: Shape::Box { half }, local: Pose::IDENTITY, from_body: frame, pose, centre, half,
                        group, mask, material, floor_geometry: body::FloorGeometry::Collider,
                        collidable, can_touch, interested, deferred_mesh: true,
                    });
                    has_deferred = true;
                } else {
                    solver_colliders(state, &solid, next_generation, next_generation && thin_floor(), |shape, local, centre, half| {
                        let at = frame.compose(local);
                        let extent = if let Shape::Ball { r } = &shape { *r } else { half.length() };
                        radius = radius.max((at.pos + at.rot * centre).length() + extent);
                        let pose = Pose { pos: mass.centre + at.pos, rot: at.rot };
                        p.colliders.push(Collider { body: 0, part: member, serial: state.dom.at(member).serial, entered, part_index: index, shape, local,
                            from_body: at, pose, centre, half, group, mask, material, floor_geometry: body::FloorGeometry::Collider,
                            collidable, can_touch, interested, deferred_mesh: false });
                    });
                }
                body::MeshFloor::bind(state, &solid, &mut p.colliders[start..]);
            }
            p.ranges.push(start..p.colliders.len());
        }
        let board = if !anchored && valid && assembly.len() == 1 && parts.len() == 1 { skateboard::Board::of(state, names.skateboard, root, p.poses[0].rot) } else { None };
        let b = &mut self.bodies;
        let fixed = anchored || super::ownership::remote(engine, state, root);
        let id = b.install(reuse, world, parts, mass, fixed.then_some(root), p);
        if has_deferred {
            b.meta[id].has_deferred = true;
            b.deferred_count += 1;
        }
        b.meta[id].board = board;
        b.meta[id].rank = body::Rank::of(state, &engine.reflection, root, parts.len(), &mass);
        b.visual_count(id, assembly.len() - parts.len());
        if !anchored && mass.mass.is_nan() { self.fallen.invalid_mass.add(root); }
        let readmitted = self.next_generation() && self.fallen.departed.contains(&self.bodies.meta[id].root);
        // A body that changes hands was in the world all along: the side that takes it over steps it on the ordinary
        // grid from its first frame, with no newborn's fine start (Studio 0.749 ownership-handoff-auto at world phase 1:
        // the client's first owned frame is one frame of travel, the server's next frame holds that pose).
        let handed = reuse.is_some() && assembly.iter().any(|&part| self.handed.contains(part));
        let b = &mut self.bodies;
        if !anchored && b.meta[id].first && b.meta[id].rate_change.is_none() && !readmitted && !handed {
            let start = self.clock.frame_first;
            let prefix = rows::FineClock::birth_prefix(state.sched.game_time, start);
            b.meta[id].rate_change = Some(rows::RateChange { tick: start + prefix, before: 1 });
        }
        b.meta[id].radius = radius;
        b.meta[id].flight_shape = if let Some((lo, hi)) = box_bounds {
            FlightShape::WeldedBoxes { launch_cut: (hi - lo + Vec3::splat(0.6)) * 30.0 }
        } else { flight_shape };
        b.meta[id].min_edge = min_edge;
        if self.aero.len() <= id { self.aero.resize(id + 1, None); }
        self.aero[id] = aero_body.filter(|a| !a.is_empty()).map(|mut a| { a.finish(); Rc::new(a) });
        if fixed {
            let input = motion_input(gravity::take_motion::<true>(state, setup, parts, root));
            b.velocity.linear[id] = input.linear;
            b.velocity.spin[id] = input.spin;
            let followers = parts.strip_prefix(&[root]).unwrap_or(parts);
            if !followers.is_empty() && (input.linear != Vec3::ZERO || input.spin != Vec3::ZERO) { gravity::hold(state, setup, root, followers); }
        }
        id
    }

    /// Expands deferred anchored MeshPart bodies in place into their exact convex hull colliders
    /// and updates `Broad::fixed` and `Broad::moving_geometry.mesh_floors`.
    pub(super) fn expand_deferred_bodies(&mut self, reflection: &crate::Reflection, state: &State, to_expand: &mut Vec<body::BodyId>) -> bool {
        if to_expand.is_empty() || self.bodies.deferred_count == 0 {
            to_expand.clear();
            return false;
        }
        to_expand.sort_unstable();
        to_expand.dedup();
        let next_generation = self.next_generation();
        let floor = next_generation && thin_floor();
        let mut expanded = false;
        for &id in to_expand.iter() {
            if !self.bodies.live(id) || !self.bodies.meta[id].has_deferred {
                continue;
            }
            let old_shapes = self.bodies.meta[id].shapes.clone();
            self.broad.remove(old_shapes);
            let part_range = self.bodies.meta[id].parts.clone();
            let body_pos = self.bodies.pos[id];
            let valid = self.bodies.meta[id].valid;
            let p = &mut self.pieces;
            p.clear();
            let mut radius = self.bodies.meta[id].radius;
            for (local_idx, part_idx) in part_range.enumerate() {
                let member = self.bodies.parts[part_idx];
                let existing_range = self.bodies.part_shapes[part_idx].clone();
                let start = p.colliders.len();
                if valid && !existing_range.is_empty() && state.dom.get(member).is_some() {
                    let old = &self.bodies.shapes[existing_range.start];
                    let (serial, entered, group, mask, material, collidable, can_touch, interested) = (
                        old.serial, old.entered, old.group, old.mask, old.material,
                        old.collidable, old.can_touch, old.interested,
                    );
                    let solid = query::solid_with(state, reflection, &self.names.shape, member);
                    let frame = self.bodies.part_pose[part_idx];
                    if frame.pos.is_finite() && frame.rot.is_finite() && solid.half_extents().is_finite() {
                        solver_colliders(state, &solid, next_generation, floor, |shape, local, centre, half| {
                            let at = frame.compose(local);
                            let extent = if let Shape::Ball { r } = &shape { *r } else { half.length() };
                            radius = radius.max((at.pos + at.rot * centre).length() + extent);
                            let pose = Pose { pos: body_pos + at.pos, rot: at.rot };
                            p.colliders.push(Collider {
                                body: id, part: member, serial, entered, part_index: local_idx,
                                shape, local, from_body: at, pose, centre, half,
                                group, mask, material, floor_geometry: body::FloorGeometry::Collider,
                                collidable, can_touch, interested, deferred_mesh: false,
                            });
                        });
                        body::MeshFloor::bind(state, &solid, &mut p.colliders[start..]);
                    }
                }
                p.ranges.push(start..p.colliders.len());
            }
            self.bodies.meta[id].radius = radius;
            self.bodies.replace_shapes(id, p);
            self.broad.reserve(self.bodies.shapes.len());
            self.broad.fixed_body(&self.bodies, id);
            expanded = true;
        }
        to_expand.clear();
        expanded
    }

    fn expand_deferred_in_pairs(&mut self, reflection: &crate::Reflection, state: &State) -> bool {
        if self.bodies.deferred_count == 0 {
            return false;
        }
        let mut to_expand = Vec::new();
        for pair in self.broad.pairs.iter().chain(&self.broad.held).chain(&self.broad.touch_pairs) {
            let a = &self.bodies.shapes[pair.0];
            let b = &self.bodies.shapes[pair.1];
            if a.deferred_mesh { to_expand.push(a.body); }
            if b.deferred_mesh { to_expand.push(b.body); }
        }
        self.expand_deferred_bodies(reflection, state, &mut to_expand)
    }

    fn expand_deferred_in_touch_pairs(&mut self, reflection: &crate::Reflection, state: &State) -> bool {
        if self.bodies.deferred_count == 0 {
            return false;
        }
        let mut to_expand = Vec::new();
        for pair in &self.broad.touch_pairs {
            let a = &self.bodies.shapes[pair.0];
            let b = &self.bodies.shapes[pair.1];
            if a.deferred_mesh { to_expand.push(a.body); }
            if b.deferred_mesh { to_expand.push(b.body); }
        }
        self.expand_deferred_bodies(reflection, state, &mut to_expand)
    }

    pub(super) fn conveyor_changed(&mut self, root: InstanceId) { self.conveyors.add(root); }

    fn keep_conveyor_motion(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup) {
        for &root in &self.conveyors.items {
            if state.dom.get(root).is_none() || state.dom.boolean(root, self.names.participation.anchored) != Some(true)
                || super::world_root_of(state, &engine.reflection, self.names.world_root, root) != Some(engine.world().workspace) { continue; }
            let parts = joints::assembly_parts(state, &engine.reflection, root);
            if let Some((&first, followers)) = parts.split_first() && first == root && !followers.is_empty() {
                gravity::hold(state, setup, root, followers);
            }
        }
        self.conveyors.clear();
    }

    fn collect_topology(&mut self, engine: &Engine, state: &mut State) {
        let r = &engine.reflection;
        let workspace = engine.world().workspace;
        let flags = self.names.participation;
        joints::ready(state, r);
        if !state.joints.rewelded.is_empty() {
            let parts = std::mem::take(&mut state.joints.rewelded);
            self.events.rewelded(&self.bodies, &parts);
        }
        if let Some(mut ends) = state.joints.physics_links.take() {
            self.events.rigid_links_changed(state, r, &self.bodies, &ends);
            for id in ends.drain(..) {
                self.bodies.endpoints.mark(id);
                self.bodies.endpoints.mark_root(id);
                self.candidates.add(id);
            }
            state.joints.physics_links = Some(ends);
        }
        // An anchor inserted in the middle of a rigid tree can divide parts between several roots.
        if self.bodies.mixed != 0 {
            for &id in &self.reanchored.items {
                if state.dom.get(id).is_some() && joints::link_count(state, id) != 0 {
                    for &part in joints::linked_parts(state, r, id).iter() {
                        if self.bodies.find(part).is_some() { self.candidates.add(part); }
                    }
                }
            }
        }
        if !self.dirty {
            for &id in &self.candidates.items {
                let previous = self.bodies.find(id);
                if state.dom.get(id).is_none() || super::world_root_of(state, r, self.names.world_root, id) != Some(workspace) {
                    if previous.is_some() { self.pending.add(id); }
                    continue;
                }
                let root = joints::grid_root(state, r, id);
                self.bodies.endpoints.mark_root(root);
                let anchored = state.dom.boolean(root, flags.anchored) == Some(true);
                if previous.is_none() && self.bodies.mixed == 0 && !flags.member(&state.dom, id, root, anchored) { continue; }
                if !self.roots.add(root) { continue; }
                let assembly = joints::assembly_parts(state, r, root);
                let mut active = assembly.iter().copied().filter(|&p| flags.member(&state.dom, p, root, anchored));
                let old = previous.or_else(|| assembly.iter().find_map(|&p| self.bodies.find(p)));
                if let Some(body) = old {
                    let meta = &self.bodies.meta[body];
                    if meta.root == root && meta.anchored == (anchored || super::ownership::remote(engine, state, root))
                        && (anchored || meta.member_count() == assembly.len())
                        && active.eq(self.bodies.parts[meta.parts.clone()].iter().copied()) {
                        self.bodies.visual_count(body, assembly.len() - meta.parts.len());
                        continue;
                    }
                    self.pending.add(self.bodies.parts[meta.parts.start]);
                } else if let Some(part) = active.next() {
                    self.pending.add(part);
                }
            }
        }
        self.candidates.clear();
        self.roots.clear();
    }

    fn has_work(&self) -> bool {
        !self.conveyors.items.is_empty() || self.dirty || self.masks_changed || self.exclusions_changed || !self.events.changed_parts.is_empty()
            || !self.pending.items.is_empty() || !self.reframed.is_empty() || !self.fallen.invalid_mass.items.is_empty()
            || !self.bodies.awake.is_empty() || !self.bodies.changes.is_empty() || self.sources.pending()
            || !self.bodies.endpoints.pending.is_empty() || !self.bodies.endpoints.changed.is_empty() || self.broad.pivots.has_changes()
            || !self.registry_lag_wakes.is_empty() || !self.registry_wakes_due.is_empty()
            || self.next_generation() && self.mechanical_links.as_ref().is_some_and(constraints::MechanicalLinks::has_winches)
    }

    fn edits(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup) {
        let initial = self.dirty;
        if initial {
            state.gravity.scanned = true;
            let r = &engine.reflection;
            self.hierarchy_scratch.extend(state.dom.at(engine.world().workspace).children.iter().rev());
            while let Some(id) = self.hierarchy_scratch.pop() {
                let obj = state.dom.at(id);
                let class = r.class(obj.class);
                if class.is_a(self.names.world_root) { continue; }
                self.hierarchy_scratch.extend(obj.children.iter().rev());
                if class.is_a(self.names.part) && !class.is_a(self.names.terrain) && self.names.participation.enters(state, r, id) {
                    self.pending.add(id);
                }
            }
        }
        if std::mem::take(&mut self.exclusions_changed) {
            self.broad.exclusions.rebuild(state, &engine.reflection, |part| {
                self.events.invalidate(part);
                if let Some(id) = self.bodies.find(part) {
                    self.contacts.invalidate(self.bodies.meta[id].shapes.clone());
                    if self.bodies.inv_mass[id] > 0.0 {
                        let from = self.bodies.awake.len();
                        self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events);
                        mark_filter_wakes(&mut self.bodies, from, true);
                    }
                }
            });
            self.contacts.finish_edits();
        }
        for (a, b) in self.broad.pivots.drain_changes() {
            self.events.pivot_changed(a, b);
            for part in [a, b] {
                if let Some(id) = self.bodies.find(part) && self.sleep.sleeping(id) {
                    self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events);
                }
            }
        }
        // A registry release from the last frame's awake lag ([`registry_lag_wake`]) wakes now, as one written this frame.
        for (id, root) in std::mem::take(&mut self.registry_wakes_due) {
            if self.bodies.live(id) && self.bodies.meta[id].root == root && self.sleep.sleeping(id) {
                self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events);
            }
        }
        if self.masks_changed { self.update_masks(engine, state); }
        if self.pending.items.is_empty() && !initial { return; }
        self.broad.sleeping_changed(&self.bodies, &mut self.sleep);
        self.reserved.resize(self.bodies.meta.len(), false);
        let mut i = 0;
        while i < self.pending.items.len() {
            let part = self.pending.items[i];
            i += 1;
            if let Some(id) = self.bodies.find(part) && !self.bodies.meta[id].changed {
                self.bodies.meta[id].changed = true;
                self.retiring.push(id);
                if self.bodies.inv_mass[id] > 0.0 { self.departing.extend_from_slice(&self.bodies.parts[self.bodies.meta[id].parts.clone()]); }
                for &member in &self.bodies.parts[self.bodies.meta[id].parts.clone()] { self.pending.add(member); }
            }
            let Some(obj) = state.dom.get(part) else { continue };
            if !engine.reflection.class(obj.class).is_a(self.names.part) { continue; }
            let world = engine.world().workspace;
            // Four Studio 0.747 world-roots takes kept every WorldModel piece fixed until it entered Workspace.
            if super::world_root_of(state, &engine.reflection, self.names.world_root, part) != Some(world) { continue; }
            let next = joints::assembly_parts(state, &engine.reflection, part);
            let root = next[0];
            if !self.roots.add(root) { continue; }
            let flags = self.names.participation;
            let anchored = state.dom.boolean(root, flags.anchored) == Some(true);
            let mut reuse = None;
            let mut split_from = None;
            let mut has_member = false;
            for &member in next.iter() {
                let previous = self.bodies.find(member);
                let participates = flags.member(&state.dom, member, root, anchored);
                has_member |= participates;
                if participates || previous.is_some() { self.pending.add(member); }
                if let Some(id) = previous && self.bodies.meta[id].root == root { reuse = Some(id); }
                if let Some(id) = previous { split_from.get_or_insert(id); }
            }
            if has_member {
                if let Some(id) = reuse {
                    self.reserved[id] = true;
                    let m = &mut self.bodies.meta[id];
                    if m.keep_resize_asleep {
                        let physical = next.iter().copied().filter(|&part| flags.member(&state.dom, part, root, anchored));
                        m.keep_resize_asleep = !anchored && m.member_count() == next.len()
                            && physical.eq(self.bodies.parts[m.parts.clone()].iter().copied());
                    }
                }
                self.next.push((world, next, reuse, split_from.filter(|_| reuse.is_none())));
            }
        }
        self.broad.wake.clear();
        for i in 0..self.retiring.len() {
            let id = self.retiring[i];
            // Taken on every retire, the kept-asleep resize below too, so no later retire reads an old write.
            let group_written = std::mem::take(&mut self.bodies.meta[id].group_written);
            let meta = &self.bodies.meta[id];
            // Both sizes of the resting box in nextgen-edge kept their pose and velocity
            // through PH90. Rebuild its shapes without announcing a wake on the size write.
            if self.reserved[id] && meta.keep_resize_asleep && self.sleep.sleeping(id) {
                let first = self.broad.wake.len();
                self.broad.wake_neighbours(&self.bodies, id);
                self.broad.wake.extract_if(first.., |other| *other == id).for_each(drop);
                continue;
            }
            let members = &self.bodies.parts[meta.parts.clone()];
            self.events.woke(members);
            // Studio 0.747 events/removal-phase: the mover's invalid pose was published on
            // the preceding step. The incremental layout retires that lane before integration.
            if meta.invalid_rotation && state.dom.get(meta.root).is_some()
                && !super::frame::affine_of(state.dom.raw_get(meta.root, self.names.shape.cframe)).is_finite() {
                self.fallen.retire_invalid(engine, state, setup, &self.bodies, id);
            }
            if self.bodies.deferred_count != 0 && self.bodies.meta[id].has_deferred && self.broad.has_resting_overlap(&self.bodies, id) {
                let mut to_expand = vec![id];
                self.expand_deferred_bodies(&engine.reflection, state, &mut to_expand);
            }
            if self.next_generation() { self.broad.wake_overlapping(&self.bodies, id); }
            else { self.broad.wake_neighbours(&self.bodies, id); }
            let from = self.bodies.awake.len();
            self.sleep_changed |= if self.bodies.meta[id].resized_asleep { self.sleep.recheck(&mut self.bodies, id, &mut self.events) }
                else { self.sleep.wake(&mut self.bodies, id, &mut self.events) };
            if group_written && group_filter_wake() {
                mark_filter_wakes(&mut self.bodies, from, false);
            }
        }
        for &id in &self.broad.wake {
            if self.sleep.sleeping(id) { self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events); }
        }
        self.broad.sleeping_changed(&self.bodies, &mut self.sleep);
        for id in self.retiring.drain(..) {
            self.bodies.endpoints.mark_root(self.bodies.meta[id].root);
            let shapes = self.bodies.meta[id].shapes.clone();
            self.contacts.invalidate(shapes.clone());
            self.broad.remove(shapes);
            let reuse = self.reserved[id];
            if !reuse { self.bodies.notice(id, rows::BodyChangeKind::Removed); }
            self.bodies.meta[id].publish_awake(&mut self.awake_parts, 0);
            self.bodies.retire(id, reuse);
            self.reserved[id] = false;
        }
        self.reframed.retain(|&id| self.bodies.meta[id].valid);
        let mut next = std::mem::take(&mut self.next);
        let mut resized_sleeper = false;
        for (world, parts, reuse, split_from) in next.drain(..) {
            let retained = reuse.filter(|&id| self.bodies.meta[id].keep_resize_asleep && self.sleep.sleeping(id))
                .map(|id| (self.bodies.velocity.linear[id], self.bodies.velocity.spin[id]));
            let slept = reuse.is_some_and(|id| self.sleep.sleeping(id));
            let id = self.assemble(engine, state, setup, world, &parts, reuse);
            if self.next_generation() && rate::cut_birth_clock() { self.bodies.meta[id].split_from = split_from; }
            // Studio 0.749 nextgen-edge/shrink-above-support (FUZZ 1830): a sleeper carries no gravity force from its old
            // mass, so a cube flattened while asleep keeps still instead of taking 40 times its weight on the next step.
            if slept { self.bodies.meta[id].mass_before = self.bodies.meta[id].mass; }
            if let Some((linear, spin)) = retained {
                self.bodies.velocity.linear[id] = linear;
                self.bodies.velocity.spin[id] = spin;
                self.sleep.changed.push(id);
                resized_sleeper = true;
            }
            self.bodies.endpoints.mark_root(self.bodies.meta[id].root);
            self.bodies.notice(id, if reuse.is_some() { rows::BodyChangeKind::Changed } else { rows::BodyChangeKind::Added });
            if !initial {
                self.broad.fixed_body(&self.bodies, id);
                if self.bodies.deferred_count != 0 && self.bodies.meta[id].has_deferred && self.broad.has_resting_overlap(&self.bodies, id) {
                    let mut to_expand = vec![id];
                    self.expand_deferred_bodies(&engine.reflection, state, &mut to_expand);
                }
                self.broad.wake.clear();
                if self.next_generation() { self.broad.wake_overlapping(&self.bodies, id); }
                else { self.broad.wake_neighbours(&self.bodies, id); }
                for &other in &self.broad.wake { self.sleep_changed |= self.sleep.wake(&mut self.bodies, other, &mut self.events); }
            }
        }
        self.next = next;
        for part in self.departing.drain(..) {
            if self.bodies.find(part).is_none_or(|id| self.bodies.inv_mass[id] == 0.0) { state.gravity.left_flight(part); }
        }
        self.pending.clear();
        self.handed.clear();
        self.roots.clear();
        self.contacts.finish_edits();
        self.sleep.reserve(self.bodies.meta.len());
        self.broad.reserve(self.bodies.shapes.len());
        if resized_sleeper {
            self.bodies.compact_awake(&self.sleep);
            self.broad.sleeping_changed(&self.bodies, &mut self.sleep);
        }
        if initial { self.broad.topology(&self.bodies); }
        self.dirty = false;
    }

    fn update_masks(&mut self, engine: &Engine, state: &State) {
        self.masks_changed = false;
        let written = std::mem::take(&mut self.written_groups);
        let masks = crate::services::physics::contact_masks(engine, state, engine.world().workspace);
        let next_generation = self.next_generation();
        let b = &mut self.bodies;
        self.broad.wake.clear();
        for id in 0..b.meta.len() {
            if !b.meta[id].valid { continue; }
            let mut changed = false;
            for shape in &mut b.shapes[b.meta[id].shapes.clone()] {
                if state.dom.get(shape.part).is_none() { continue; }
                let filter = collision_filter(state, shape.part, self.names.group, &masks);
                if filter != (shape.group, shape.mask) { (shape.group, shape.mask) = filter; changed = true; }
            }
            if changed {
                self.contacts.invalidate(b.meta[id].shapes.clone());
                self.broad.wake_neighbours(b, id);
            }
            // In events/filter-sleep-participants, an identical write woke sleepers in
            // the named group. A bit change left an already awake body's quiet time intact.
            let asleep = self.sleep.sleeping(id);
            let named = asleep && written != 0 && b.parts[b.meta[id].parts.clone()].iter().any(|&part| {
                state.dom.get(part).is_some() && collision_filter(state, part, self.names.group, &masks).0 & written != 0
            });
            // [`registry_lag_wake`]: measured on this path, a lag-frame sleeper whose own mask the registry write changed
            // (filter-sleep-registry's ball). Assumed by symmetry: the `named` case here (an identical write naming the
            // sleeper's group) and the neighbour wake below (a sleeper whose own mask is unchanged, next to a body whose
            // mask changed); no capture isolates them. Unmeasured edges: a write reverted in the next frame doesn't cancel
            // the deferred wake (the sleeper wakes as a plain release, with nothing left to push it out); a registry write
            // and a write to the part's own CollisionGroup in the same lag frame take the property path (`group_written`,
            // woken that frame); a sleeper past its lag frame wakes in the write's frame with the hold, as before (measured:
            // filter-sleep-registry's later lanes).
            if (asleep || written == 0) && (changed || named) {
                if defers_registry_wake(&self.sleep, b, id, written, next_generation) {
                    if !self.registry_lag_wakes.iter().any(|&(other, _)| other == id) { self.registry_lag_wakes.push((id, b.meta[id].root)); }
                    continue;
                }
                let from = b.awake.len();
                self.sleep_changed |= self.sleep.wake(b, id, &mut self.events);
                if group_filter_wake() && (b.meta[id].group_written || !registry_wake_hold()) {
                    mark_filter_wakes(b, from, false);
                }
            }
        }
        for &id in &self.broad.wake {
            if defers_registry_wake(&self.sleep, b, id, written, next_generation) {
                if !self.registry_lag_wakes.iter().any(|&(other, _)| other == id) { self.registry_lag_wakes.push((id, b.meta[id].root)); }
            } else if written == 0 || self.sleep.sleeping(id) { self.sleep_changed |= self.sleep.wake(b, id, &mut self.events); }
        }
        self.contacts.finish_edits();
    }

    fn update_poses(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup) {
        if self.reframed.is_empty() { return; }
        if self.sleep_changed {
            self.broad.sleeping_changed(&self.bodies, &mut self.sleep);
            self.sleep_changed = false;
        }
        self.broad.wake.clear();
        let next_generation = self.next_generation();
        let welded_mass = next_generation || self.legacy_welded_mass;
        let moved_load = next_generation && moved_load_rule();
        if self.bodies.deferred_count != 0 {
            let mut to_expand = Vec::new();
            for &id in &self.reframed {
                if self.bodies.meta[id].has_deferred && self.broad.has_resting_overlap(&self.bodies, id) {
                    to_expand.push(id);
                } else if moved_load && self.bodies.meta[id].moved_asleep && self.bodies.inv_mass[id] > 0.0 {
                    self.broad.deferred_overlapping_fixed(&self.bodies, self.bodies.meta[id].shapes.clone(), &mut to_expand);
                }
            }
            self.expand_deferred_bodies(&engine.reflection, state, &mut to_expand);
        }
        let b = &mut self.bodies;
        let mut held = Vec::new();
        for &id in &self.reframed {
            b.endpoints.mark_root(b.meta[id].root);
            held.clear();
            if next_generation && b.inv_mass[id] == 0.0 && self.broad.has_resting_shapes() {
                self.broad.remember_support(b, id, Vec3::NEG_Y * self.gravity, &mut self.contacts);
            } else {
                if !self.contacts.retained.is_empty() {
                    let shapes = b.meta[id].shapes.clone();
                    self.contacts.retained.retain(|r| !shapes.contains(&r.pair.0) && !shapes.contains(&r.pair.1));
                }
                if moved_load && b.meta[id].moved_asleep && b.inv_mass[id] > 0.0 {
                    self.broad.remember_moved_load(b, id, Vec3::NEG_Y * self.gravity, &mut self.contacts, &mut held);
                }
            }
            // The sleeping supports a moved load keeps its old contact with stay asleep.
            let first = self.broad.wake.len();
            self.broad.wake_neighbours(b, id);
            if !held.is_empty() { self.broad.wake.extract_if(first.., |other| held.contains(other)).for_each(drop); }
            self.sleep_changed |= self.sleep.wake(b, id, &mut self.events);
            let range = b.meta[id].parts.clone();
            let parts = &b.parts[range.clone()];
            let masses = &b.part_mass[range.clone()];
            let mut body = if b.meta[id].visual_parts != 0 && !b.meta[id].anchored {
                let assembly = joints::assembly_parts(state, &engine.reflection, b.meta[id].root);
                gravity::body_with_scratch(state, setup, &assembly, &mut self.mass_parts, |i, part| gravity::solver_mass(state, setup, i, part, next_generation))
            } else {
                gravity::body_with_scratch(state, setup, parts, &mut self.mass_parts, |i, _| masses[i])
            };
            if welded_mass && !b.meta[id].anchored && (b.meta[id].visual_parts != 0 || parts.len() > 1)
                && let Some(grouped) = joints::solver_mass(state, &engine.reflection, b.meta[id].root, setup) {
                body.mass = grouped;
            }
            if !Bodies::valid(&body) {
                self.pending.add(parts[0]);
                self.broad.remove(b.meta[id].shapes.clone());
                self.contacts.invalidate(b.meta[id].shapes.clone());
                b.invalidate(id);
                continue;
            }
            if b.inv_mass[id] == 0.0 {
                let input = motion_input(gravity::take_motion::<true>(state, setup, parts, b.meta[id].root));
                b.velocity.linear[id] = input.linear;
                b.velocity.spin[id] = input.spin;
                let root = b.meta[id].root;
                let followers = parts.strip_prefix(&[root]).unwrap_or(parts);
                if !followers.is_empty() && (input.linear != Vec3::ZERO || input.spin != Vec3::ZERO) {
                    gravity::hold(state, setup, root, followers);
                }
            }
            b.set_frame(id, body);
            let mut radius = 0.0_f32;
            for index in range {
                let solid = query::solid_with(state, &engine.reflection, &self.names.shape, b.parts[index]);
                b.part_pose[index] = Pose { pos: Vec3::from(solid.frame.translation) - body.centre, rot: Mat3::from(solid.frame.matrix3) };
                radius = radius.max(b.part_pose[index].pos.length() + rim(&solid.shape, solid.half_extents()));
                for shape in &mut b.shapes[b.part_shapes[index].clone()] {
                    shape.from_body = b.part_pose[index].compose(shape.local);
                    let extent = if let Shape::Ball { r } = &shape.shape { *r } else { shape.half.length() };
                    radius = radius.max((shape.from_body.pos + shape.from_body.rot * shape.centre).length() + extent);
                }
            }
            b.meta[id].radius = radius;
            b.place_shapes(id);
            if b.inv_mass[id] == 0.0 { self.broad.fixed_body(b, id); }
            let first = self.broad.wake.len();
            self.broad.wake_neighbours(b, id);
            if !held.is_empty() { self.broad.wake.extract_if(first.., |other| held.contains(other)).for_each(drop); }
        }
        for &id in &self.broad.wake { self.sleep_changed |= self.sleep.wake(b, id, &mut self.events); }
        // Studio 0.749 probe-core-o/sleep-map: a load touching an anchored part CFramed before this frame skips this
        // frame's sleep check (quasi-games/moving-platform-oneway's rider tips on f32 instead of sleeping on f31).
        if next_generation && !self.reframed.is_empty() {
            for (pair, cache) in &self.contacts.current {
                let (Some(a), Some(c)) = (b.shapes.get(pair.0), b.shapes.get(pair.1)) else { continue };
                if cache.len == 0 || !b.live(a.body) || !b.live(c.body) { continue; }
                for (support, load) in [(a.body, c.body), (c.body, a.body)] {
                    if b.meta[support].reframe && b.inv_mass[support] == 0.0 && b.inv_mass[load] > 0.0 {
                        self.nextgen_sleep.hold_moved_support(load);
                    }
                }
            }
        }
        self.contacts.finish_edits();
        self.contacts.discard_reframed(b);
        self.contacts.held.extend(self.reframed.iter().copied().filter(|&id| b.meta[id].moved_asleep));
        for &id in &self.reframed { (b.meta[id].reframe, b.meta[id].moved_asleep) = (false, false); }
        self.reframed.clear();
    }

    fn prepare(&mut self, state: &mut State, setup: &gravity::Setup, frame: Frame<'_>, contact_wake: bool) {
        let Frame { workspace, gravity: g, stream, fixed, schedule, air, .. } = frame;
        let next_generation = self.next_generation();
        let skateboards = self.names.skateboard;
        let welded_mass = next_generation || self.legacy_welded_mass;
        let band_hold = next_generation && self.band_hold;
        let b = &mut self.bodies;
        let (trim, trim_gravity) = self.cell_trim.split();
        let log_cells = next_generation && !fixed && cell_trim::enabled();
        for &id in &b.awake[self.prepared..] {
            let m = &mut b.meta[id];
            m.prepared = true;
            m.near = false;
            // Read before the reset below: whether last frame tied this body to a rate source (`nextgen_rates`).
            let sourced = m.rate_link.has_source();
            if !m.rate_link.has_source() { m.last_source_width = 0; }
            m.rate_link = rate::RateLink::Free;
            m.requested_source_width = 4;
            m.source_change = None;
            m.stride = 1;
            m.driven_rate.ceiling = None;
            m.through = schedule.slice;
            if m.first { m.born = schedule.first + schedule.slice; }
            // A band promotion holds only when its frame ended without contact and without a rate source (see the flight
            // closure below): a part hung on a spring keeps the spring's clock (constraint-props/spring-stop-limits-off).
            if let Some((tick, width)) = m.band_hold.take() && !m.contact && !sourced {
                m.rate_change = Some(rows::RateChange::hold(tick, m.rate_change, width));
            }
            m.contact = false;
            m.constrained = false;
            m.humanoid = false;
            m.driven_awake = false;
            m.mover_before = m.mover_driven;
            m.mover_driven = false;
            m.mover_start = false;
            m.support = None;
            let parts = &b.parts[m.parts.clone()];
            m.held = m.world == workspace && !gravity::within_reach(state, setup, parts, m.root, stream, &self.foci, &mut self.spheres);
            if m.held { continue; }
            if let Some(board) = &mut m.board { board.read(state, skateboards, m.root); }
            let filter_wake = std::mem::take(&mut m.filter_wake);
            if std::mem::take(&mut m.woke_since_prepare) && next_generation {
                // Removing a support aligns the release to the edit tick. An
                // approaching body already has a clock for the contact solve,
                // and so does a body a filter change wakes in its awake lag
                // ([`filter_wake_in_lag`]).
                if !contact_wake && !filter_wake {
                    let at = schedule.first + schedule.slice;
                    m.rate_change = rows::RateChange::aligned_hold(at, None);
                }
                m.gravity_samples = Default::default();
            }
            let wrote = m.refresh;
            let resting = !m.first && b.velocity.linear[id] == Vec3::ZERO && b.velocity.spin[id] == Vec3::ZERO;
            let mut input = if m.refresh {
                m.refresh = false;
                motion_input(gravity::take_motion::<true>(state, setup, parts, m.root))
            } else {
                Input { linear: b.velocity.linear[id], spin: b.velocity.spin[id], first: m.first, ..Input::default() }
            };
            input.steering = m.board.is_some_and(|board| board.steering());
            m.last_linear = input.linear;
            m.last_spin = input.spin;
            m.start = b.pos[id];
            m.start_rot = b.rot[id];
            // A NextGen single part steps its own stored float32 frame in the solve (body.rs `step_stored_frame`).
            m.stored_frame = (next_generation && body::pose_matrix_on() && !m.anchored && m.visual_parts == 0 && parts.len() == 1)
                .then(|| gravity::stored_rotation(state, setup, parts[0]));
            m.stored_start = m.stored_frame;
            let aero_body = air.and(self.aero.get(id).cloned().flatten());
            let mut body = if input.blast_twist != Vec3::ZERO {
                let assembly;
                let members = if m.visual_parts == 0 { parts } else {
                    assembly = joints::assembly_parts(state, frame.reflection, m.root);
                    &assembly
                };
                Some(gravity::body_for_blast(state, setup, members, &mut self.mass_parts))
            } else if input.spin != Vec3::ZERO || input.twist != Vec3::ZERO || input.push != Vec3::ZERO || aero_body.is_some() || input.steering {
                // Script reads use the stored part frames. Recompute the same world inertia for a thrown spinning assembly.
                if m.visual_parts != 0 {
                    Some(b.world_body(id))
                } else {
                    let masses = &b.part_mass[m.parts.clone()];
                    Some(gravity::body_with_scratch(state, setup, parts, &mut self.mass_parts, |i, _| masses[i]))
                }
            } else if next_generation {
                // A NextGen assembly falls by gravity's force at its summed mass (gravity::flight_steps).
                Some(b.world_body(id))
            } else { None };
            let body_rot = b.rot[id];
            let board = b.meta[id].board.map(|board| (board, b.rot_mat[id], b.meta[id].mass));
            let mut flight_board = b.meta[id].board;
            let start_rotation = b.rot_mat[id];
            let steer = |turn: Quat, spin: Vec3, h: f32| flight_board.as_mut().and_then(|board| board.steer_in_flight(start_rotation, turn, spin, h));
            let m = &mut b.meta[id];
            if welded_mass && (m.visual_parts != 0 || parts.len() > 1) && let Some(body) = &mut body {
                body.mass = m.mass;
            }
            let flight = aero_body.as_deref().zip(air).zip(body).map(|((surface, air), body)| crate::world::aero::Flight {
                body: surface, air, start_rot: Mat3::from_quat(m.start_rot), start_centre: m.start, mass: body.mass, shield: !m.first });
            let single = if m.visual_parts == 0 && let [(mass, inertia, _)] = &b.part_mass[m.parts.clone()] {
                let isotropic = input.blast_twist == Vec3::ZERO && *inertia == Mat3::from_diagonal(Vec3::splat(inertia.x_axis.x));
                // A NextGen anisotropic part turns by the implicit trapezoid from its stored frame (gravity::trapezoid_step);
                // an isotropic one steps its stored frame (gravity::stored_frame_step).
                let frame = (next_generation && (!isotropic || gravity::frame_step_on()))
                    .then(|| (gravity::stored_rotation(state, setup, parts[0]), *inertia));
                Some(gravity::SinglePartFlight {
                    centre: m.start, mass: *mass, isotropic,
                    centred: b.part_pose[m.parts.start].pos == Vec3::ZERO, frame,
                })
            } else { None };
            let turning = input.spin != Vec3::ZERO || input.twist != Vec3::ZERO || input.blast_twist != Vec3::ZERO;
            // A NextGen assembly steps its world centre (gravity::FlightRules::centre).
            let assembly_centre = (next_generation && single.is_none()).then_some(m.start);
            // One that has not turned since its frame was set steps from its root part (gravity::FlightRules::root): the
            // root's stored position and its offset from the centre, which the frame kept (set_frame).
            let assembly_root = assembly_centre.filter(|_| b.rot[id] == Quat::IDENTITY)
                .and_then(|_| b.parts[m.parts.clone()].iter().position(|&part| part == m.root))
                .map(|index| (gravity::stored_position(state, setup, m.root), b.part_pose[m.parts.start + index].pos));
            let single_cut = match m.flight_shape {
                FlightShape::Cube { speed_cut } if single.is_some() => Some(Vec3::splat(speed_cut)),
                FlightShape::Cuboid { speed_cut } if next_generation && single.is_some() => {
                    // Across 481 advancing 0.749 s37/s38 intervals, the 4x1x1
                    // part kept its authored cuts through yaw, roll and compound tilt.
                    // probe-core-o/ghost-band's spinning 2x1.5x1 parts keep them too.
                    Some(speed_cut)
                }
                // Studio 0.749 drop/ball-scale-face SmallHigh and fuzz 1119: a free ball takes the swept bands of a
                // cube of its diameter. The 0.2-stud ball goes to 120 Hz at PH8 and 240 Hz at PH22; the 1-stud ball
                // at (4, -47.5) stud/s on PH30 (overlap 0.484) but not at (4, -45.9) on PH29 (0.50013).
                FlightShape::Ball if next_generation && single.is_some() => Some(Vec3::splat(linear_speed_cut(m.min_edge))),
                // The 0.2-stud wedge and cylinder of drop/wedge-scale-face and cylinder-scale-face take the same bands, from
                // the box as it lies in the world: quasi-games/casing-bounce's 0.5-stud casing stands upright, thrown at
                // (-12, 17.6) stud/s, and steps 60 Hz on its birth frame (0.53 kept), not 120 as its unturned box gives (0.43).
                FlightShape::Swept { half, rot } if next_generation && single.is_some() && !turning => {
                    let world = Mat3::from_quat(body_rot) * rot;
                    let extent = world.x_axis.abs() * half.x + world.y_axis.abs() * half.y + world.z_axis.abs() * half.z;
                    Some((2.0 * extent + Vec3::splat(0.6)) * 30.0)
                }
                // Studio 0.749 fluid-forces/glider-welded at every residue: a welded assembly thrown at creation keeps the swept
                // band of its root-frame box through the flight, not only at launch. The glider promotes to 120 Hz on PH11
                // (keep 0.464; PH10 0.5001) and to 240 Hz on PH35 (0.238).
                FlightShape::WeldedBoxes { launch_cut } if next_generation && !turning => Some(launch_cut),
                _ => None,
            };
            let velocity = input.linear + input.push * b.inv_mass[id];
            let (flight_shape, born) = (m.flight_shape, m.first);
            let stride_of = |velocity: Vec3| {
                let rate = if fixed {
                    // All 410 measured Fixed airborne intervals fit 240 Hz in Studio 0.747 step-flight.
                    Some(240.0)
                } else if let Some(cut) = single_cut {
                    Some(240.0 / turned_box_stride(velocity, if next_generation { input.spin } else { Vec3::ZERO }, cut) as f32)
                } else if matches!(flight_shape, FlightShape::WeldedBoxes { .. }) && turning {
                    None
                } else { flight_shape.rate(velocity, born) };
                if fixed { 1 } else { rate.map_or(4, |r| (240.0 / r) as usize) }
            };
            let flight_stride = stride_of(velocity);
            // Studio 0.749 zz-probe/unanchor-write-clock (r0, 2 takes): a contact body's first step keeps the band of the
            // velocity it published last frame. Written to (60, -40) stud/s on its 60 Hz boundary, a cube resting on the
            // floor solves the impact at 60 Hz, where the written velocity's band is 120. Its flight prediction keeps
            // the written band (the Launch15 rule below covers only bodies that were in flight).
            let published = m.published.take().filter(|&(_, end)| end == schedule.first).map(|(velocity, _)| velocity);
            m.band_start = published.filter(|_| next_generation);
            m.band_cut = single_cut.filter(|_| next_generation);
            m.stride = published.filter(|_| next_generation).map_or(flight_stride, stride_of);
            let first = schedule.first + schedule.slice;
            // A write that starts a single part already at rest in the world (not a creation) restarts its flight,
            // mid-step on a frame off the 60 Hz grid (gravity::Input::restart).
            input.restart = (next_generation && wrote && resting && input.spin != Vec3::ZERO && m.visual_parts == 0 && parts.len() == 1)
                .then(|| gravity::Restart { mid_step: !first.is_multiple_of(4),
                    inertia: gravity::body_for_blast(state, setup, parts, &mut self.mass_parts).inertia });
            let clock = rows::Clock::new(flight_stride, m.rate_change);
            if next_generation && !fixed { m.flight_spin.begin(first); } else { m.flight_spin = Default::default(); }
            let angular_clock = next_generation && (turning || m.flight_spin.active());
            if m.first {
                m.early_half_step = !fixed && flight_stride == 2 && clock.rate_change.is_some_and(|c| c.tick.saturating_sub(first) > 2);
            }
            let launch = m.early_half_step && clock.rate_change.is_some_and(|c| first < c.tick);
            // Studio 0.749 touch-write-cuts Launch15 (TRIAGE-O, r0): the frame's first flight step keeps the band of the
            // velocity published last frame. A script write or impulse since then promotes only after that step.
            let band_before = m.band_velocity.take()
                .filter(|&(_, end)| end == schedule.first && m.rate_link == rate::RateLink::Free)
                .map(|(velocity, _)| velocity);
            // Studio 0.749 (TRIAGE-O fuzz 1471, 1689, 1701, 1732: a Size or density edit on a falling part): the first step after a
            // mass change applies the old mass's gravity force over the new mass, dv = (m_old / m_new)·g·dt, and later steps the
            // new one. A one-step frame takes the whole ratio; 1701's two-step frame (3x mass at v -204) takes (r + 1)/2 of g/60.
            let mut gravity_scale = if next_generation && m.mass_before != m.mass { m.mass_before / m.mass } else { 1.0 };
            m.mass_before = m.mass;
            if next_generation { m.gravity_samples.begin(gravity_scale != 1.0); }
            let sample_gravity = |turn: Quat, linear: Vec3| {
                let g = if next_generation { m.gravity_samples.predict(g) } else { g };
                let g = if gravity_scale == 1.0 { g } else { g * std::mem::replace(&mut gravity_scale, 1.0) };
                match board {
                    Some((board, rotation, mass)) => {
                        let rotation = if turn == Quat::IDENTITY { rotation } else { Mat3::from_quat(turn) * rotation };
                        board.acceleration(rotation, g, linear, mass)
                    }
                    None => g,
                }
            };
            let clocked = !fixed && (single_cut.is_some() || launch || angular_clock);
            // A SkateboardPlatform's Steer keeps state from step to step, which a trimmed replay can't rebuild: a board
            // stays out of the cell test.
            let log_cells = log_cells && board.is_none();
            if log_cells {
                let drift = if clocked { m.flight_drift } else { gravity::FlightDrift::default() };
                let fluid = aero_body.clone().zip(flight).map(|(surface, f)| (surface, f.air, f.start_rot, f.start_centre, f.mass, f.shield));
                trim.begin(cell_trim::Replay { input, body, single, drift, aero: fluid,
                    centre: assembly_centre,
                    root: assembly_root }, trim_gravity.len());
            }
            let mut sample_gravity = sample_gravity;
            let sample_gravity = |turn: Quat, linear: Vec3| {
                let g = sample_gravity(turn, linear);
                if log_cells { trim_gravity.push(g); }
                g
            };
            let waits = self.flights.rides(id) && !wrote && !m.first && !clocked && single.is_none() && aero_body.is_none()
                && board.is_none() && m.visual_parts == 0 && parts.len() > 1;
            let waiting = body.filter(|_| waits).and_then(|body| {
                let count = schedule.count - schedule.slice;
                self.flights.wait((id, body), input, m.radius, clock.intervals(first, count), [frame.dt, count as f32 * FINE_DT], g)
            });
            let prediction = if let Some(waiting) = waiting {
                m.flight_end = 0;
                waiting
            } else if clocked {
                let mut tick = first;
                let end = schedule.first + schedule.count;
                let mut previous_end = m.flight_end;
                let mut previous_width = if next_generation && previous_end != 0 { m.flight_drift.fine_ticks() } else { 0 };
                let mut started_here = false;
                let result = gravity::flight_steps::<true>(input, body, (sample_gravity, steer), single, &mut m.flight_drift, gravity::FlightRules { next_generation, aero: flight,
                    centre: assembly_centre,
                    root: assembly_root }, |velocity, spin| {
                    if angular_clock && started_here { m.flight_spin.solved(clock, previous_end - previous_width, previous_width, spin); }
                    let band = if started_here { velocity } else { band_before.unwrap_or(velocity) };
                    let stride = single_cut.map_or(clock.stride, |cut| turned_box_stride(band, if next_generation { spin } else { Vec3::ZERO }, cut));
                    let linear_clock = rows::Clock { stride, ..clock };
                    let clock = if angular_clock { m.flight_spin.clock(linear_clock) } else { linear_clock };
                    while tick < end {
                        let at = tick;
                        tick += 1;
                        let width = match clock.flight_start(at, launch) {
                            Some(width) => width,
                            None if next_generation && at == previous_end && previous_width > 0 && previous_width < clock.stride => previous_width,
                            None => continue,
                        };
                        // Studio 0.749 measure-movers/skateboard-landing (Part lanes, all four residues): a free part whose
                        // band narrows below the width it was stepping at keeps the finer width for 60 ticks from that start,
                        // through a bounce and its apex, then rejoins its grid (solver-probes/bounce e0.5-h20 too: 120 Hz from
                        // PH25, impact PH27, held to PH34). The hold starts with the next frame, and only if this frame ends
                        // without contact: a ball whose band narrows in its impact frame steps 60 Hz after the bounce
                        // (bounce/weights-body-dominant residue 0, PH24). A newborn's birth band does not hold (CORE-O
                        // zz-probe/unanchor-write-clock), and a spin promotion holds through `FlightSpin`.
                        if band_hold && !m.first && previous_width > 0 && stride < previous_width && width == stride && m.band_hold.is_none() {
                            m.band_hold = Some((at, width));
                        }
                        // Studio 0.749 gravity-off-midflight PH25: the last published
                        // coarse pose stays in place. Only rewind a span begun in this callback.
                        let overlap = if next_generation && !started_here { 0 } else { previous_end.saturating_sub(at) };
                        previous_end = at + width;
                        previous_width = width;
                        started_here = true;
                        if log_cells { trim.step(at, width, overlap, velocity); }
                        return Some((width as f32 / 240.0, overlap as f32 / 240.0));
                    }
                    None
                });
                m.flight_end = previous_end;
                result
            } else {
                m.flight_end = 0;
                let intervals = clock.intervals(first, schedule.count - schedule.slice);
                let mut ticks = intervals.into_iter().flat_map(|(stride, count)| std::iter::repeat_n(stride, count));
                let mut at = first;
                gravity::flight_steps::<true>(input, body, (sample_gravity, steer), single, &mut gravity::FlightDrift::default(), gravity::FlightRules { next_generation, aero: flight,
                    centre: assembly_centre,
                    root: assembly_root }, |velocity, _| {
                    let width = ticks.next()?;
                    if log_cells { trim.step(at, width, 0, velocity); }
                    at += width;
                    Some((width as f32 / 240.0, 0.0))
                })
            };
            m.board_flight = flight_board;
            (m.predicted, b.velocity.linear[id], b.velocity.spin[id]) = prediction;
            let angular_impulse = input.twist != Vec3::ZERO || input.blast_twist != Vec3::ZERO;
            if input.push != Vec3::ZERO || angular_impulse {
                let delta = (b.velocity.linear[id] - input.linear, if angular_impulse { b.velocity.spin[id] - input.spin } else { Vec3::ZERO });
                if delta.0 != Vec3::ZERO || delta.1 != Vec3::ZERO {
                    b.drive_samples.record(id, m.root, first, clock, delta);
                }
            }
            // A script impulse enters NextGen's unconstrained velocity but not the start of the body's next solve, whose
            // slip sizes the slide allowance. FRICTION-O t12: on the solve after ApplyImpulse(30·m) on a resting 2-stud box
            // Roblox logs ½m|v0 − ṽ|² = 3642.77 = 42.7716 + ½·8·30² before its first iterate, and 42.7716 after a
            // velocity write, which does start the solve. Only the part an impulse moved is replaced: after an angular
            // impulse alone (t14, residue 1) Roblox's first term is ½I·Δω² + ½m(g·dt)² = 10.44269, so the linear start
            // stays the solve's usual one.
            let pushed = input.push != Vec3::ZERO;
            m.unkicked = (next_generation && (pushed || angular_impulse))
                .then(|| (pushed.then_some(input.linear), angular_impulse.then_some(input.spin)));
            m.unkicked_fresh = m.unkicked.is_some();
            if log_cells { trim.finish(b, id, trim_gravity.len()); }
        }
        self.prepared = b.awake.len();
    }

    fn gather(&mut self, state: &mut State, setup: &gravity::Setup, frame: Frame<'_>, updated: bool) {
        let next_generation = self.next_generation();
        self.broad.struck.clear();
        loop {
            // A linked awake body wakes its partner. Leave unrelated sleeping mechanisms alone.
            let mut woke = false;
            for [a, b] in self.sources.connections.iter().map(|c| c.bodies).chain(self.sources.rows.iter().map(|r| r.bodies)) {
                let bodies = &self.bodies;
                if !bodies.live(a) || !bodies.live(b) { continue; }
                if bodies.meta[a].world != bodies.meta[b].world || bodies.meta[a].held || bodies.meta[b].held { continue; }
                let active = |id| bodies.inv_mass[id] > 0.0 && !self.sleep.sleeping(id);
                if !active(a) && !active(b) { continue; }
                for (id, other) in [(a, b), (b, a)] {
                    if self.sleep.sleeping(id) && (!next_generation || Sleep::moving_joint_neighbor(&self.bodies, other)) {
                        woke |= self.sleep.wake(&mut self.bodies, id, &mut self.events);
                    }
                }
            }
            self.sleep_changed |= woke;
            self.prepare(state, setup, frame, false);
            if woke { continue; }
            if self.sleep_changed {
                self.broad.sleeping_changed(&self.bodies, &mut self.sleep);
                self.sleep_changed = false;
            }
            if next_generation && self.sleep.release_unsupported(&mut self.bodies, &mut self.broad,
                &self.contacts, frame.gravity, &mut self.events) {
                self.sleep_changed = true;
                continue;
            }
            loop {
                // A wake can add a moving obstacle on any pass around this loop.
                if !next_generation { humanoid::walk::mixed::guard(self, state, frame); }
                self.broad.find(&self.bodies, frame.dt, solver::MARGIN, updated.then_some(frame.gravity), self.events.touch_groups(state, frame.workspace));
                if !self.expand_deferred_in_pairs(frame.reflection, state) {
                    break;
                }
            }
            if next_generation && !self.broad.wake.is_empty() {
                self.broad.wake.clear();
                let relative = impact_relative();
                for &pair in &self.broad.pairs {
                    if let Some((id, from_above)) = self.sleep.impacted_assembly(&self.bodies, pair, frame.dt, updated, relative, frame.gravity) {
                        self.broad.wake.push(id);
                        if from_above { self.broad.struck.push(id); }
                    }
                }
            }
            if self.broad.wake.is_empty() { break; }
            let loads = next_generation && impact_wakes_loads();
            let cells = next_generation && impact_wakes_cells();
            let woken_from = self.sleep.changed.len();
            let struck = self.broad.wake.len();
            let mut index = 0;
            while index < self.broad.wake.len() {
                let id = self.broad.wake[index];
                index += 1;
                let woke = self.sleep.wake(&mut self.bodies, id, &mut self.events);
                self.sleep_changed |= woke;
                if woke && loads { self.broad.resting_loads(&self.bodies, id, frame.gravity); }
                // Only a struck body's own supports wake; a woken support doesn't wake the ones below it.
                if woke && cells && index <= struck { self.broad.resting_supports(&self.bodies, id, frame.gravity); }
            }
            if cells {
                // Every body this pass woke, its sleep group and riders included, wakes its cell-mates; they wake no more.
                self.broad.cell_wake.clear();
                for index in woken_from..self.sleep.changed.len() { self.broad.cell_mates(&self.bodies, self.sleep.changed[index]); }
                // `resting` still lists the bodies this pass woke (it follows `sleep.changed` later), so skip those.
                for index in 0..self.broad.cell_wake.len() {
                    let id = self.broad.cell_wake[index];
                    if self.sleep.sleeping(id) { self.sleep_changed |= self.sleep.wake(&mut self.bodies, id, &mut self.events); }
                }
            }
            if self.next_generation() { self.prepare(state, setup, frame, true); }
        }
        let b = &mut self.bodies;
        if !self.broad.struck.is_empty() {
            let struck = &self.broad.struck;
            let dropped = |own: usize, other: usize| struck.contains(&b.shapes[own].body) && b.inv_mass[b.shapes[other].body] == 0.0;
            self.broad.pairs.retain(|pair| !dropped(pair.0, pair.1) && !dropped(pair.1, pair.0));
            self.broad.struck.clear();
        }
        if next_generation { self.broad.include_retained(b, &self.sleep, &mut self.contacts); }
        self.contacts.pairs(&self.broad.pairs);
        self.sources.world_clock.reset(frame.fixed);
        b.pair_epoch += 1;
        for pair in self.broad.pairs.iter().chain(&self.broad.held) {
            for id in [b.shapes[pair.0].body, b.shapes[pair.1].body] {
                b.meta[id].near = true;
                b.meta[id].pair_epoch = b.pair_epoch;
            }
        }
        for pair in &self.broad.touch_pairs {
            for id in [b.shapes[pair.0].body, b.shapes[pair.1].body] {
                if b.meta[id].pair_epoch != b.pair_epoch {
                    b.meta[id].near = true;
                    b.meta[id].stride = 1;
                }
            }
        }
    }

    fn row_endpoints(&mut self) -> bool {
        let next_generation = self.next_generation();
        let b = &mut self.bodies;
        let mut woke = false;
        self.sources.point_starts.clear();
        let rows = self.sources.rows.iter().enumerate().map(|(index, row)| {
            if row.pivot_start { self.sources.point_starts.push(index); }
            row.bodies
        });
        for [a, c] in self.sources.connections.iter().map(|c| c.bodies).chain(rows) {
            if !b.live(a) || !b.live(c) { continue; }
            if b.meta[a].world != b.meta[c].world || b.meta[a].held || b.meta[c].held { continue; }
            if !b.meta[a].prepared && !b.meta[c].prepared { continue; }
            for (id, other) in [(a, c), (c, a)] {
                if b.inv_mass[id] == 0.0 { continue; }
                b.meta[id].near = true;
                if self.sleep.sleeping(id) && (!next_generation || Sleep::moving_joint_neighbor(b, other)) {
                    woke |= self.sleep.wake(b, id, &mut self.events);
                }
            }
        }
        self.sleep_changed |= woke;
        woke
    }

    fn mechanism_rates(&mut self, state: &State, frame: Frame<'_>) {
        self.driven_bodies.clear();
        self.islands.begin(self.bodies.meta.len(), &self.bodies.awake);
        if self.next_generation() {
            // Studio 0.749 game-moves/dash-linearvelocity (solver trace): while a LinearVelocity drives a standing rig's
            // root, each frame is 4 solves at 1/240 holding only the mover's 3 linear rows. The Humanoid acts on the
            // assembly outside the solve. Off with R_ENGINE_HUMANOID_MOVER_ROOT=0.
            // Measured per mover kind: LinearVelocity has Studio solver traces (dash-linearvelocity f30 and f45,
            // dash-peraxis-ground f20). AlignPosition has board rows only, no trace (measure-humanoid
            // reach-dimensions exact, vertical-reach, climbing-slit-probe-held55 and -held49). VectorForce is
            // assumed: no scene measures one on a rig's root.
            let mover_root = humanoid::mover_root_enabled();
            if mover_root {
                for connection in &self.sources.connections {
                    let Some(obj) = state.dom.get(connection.owner) else { continue };
                    let mover = Some(obj.class) == self.names.linear_velocity || Some(obj.class) == self.names.vector_force
                        || self.names.align_position.is_some_and(|(class, _)| class == obj.class);
                    if !mover { continue; }
                    for id in connection.bodies {
                        if self.bodies.live(id) { self.bodies.meta[id].mover_driven = true; }
                    }
                }
            }
            // The Humanoid rules of the legacy path below hold here too: in both moving-jump captures the active
            // controller updated every fine tick, and impulse transfer holds its delta for two fine ticks on an
            // anchored support. On 60 Hz steps a walking HumanoidRootPart gained a quarter of its drive per frame.
            for connection in &self.sources.connections {
                if state.dom.get(connection.owner).is_none_or(|obj| Some(obj.class) != self.names.humanoid) { continue; }
                let [body, partner] = connection.bodies;
                // Studio 0.749 characters/ferry-passenger and measure-humanoid/vertical-reach: a driven rig stays awake
                // riding a sliding ferry and held still in midair, where its assembly's own sleep check would pass.
                if self.bodies.live(body) { self.bodies.meta[body].humanoid = true; }
                if !frame.fixed && body != partner && self.bodies.live(partner) && self.bodies.inv_mass[partner] == 0.0 {
                    self.bodies.drive_samples.anchored_support(body, frame.schedule.first);
                }
                // NextGen (L4-HUMANOID, Studio 0.749): a supported rig steps 2-tick pairs, after single ticks up to the next
                // even tick from its birth (HUMANOID-C's newborn pairing). walking-rate-endpoints r6-turn-1, spawned 0.1 stud
                // high: r0 f1 is 1+1+2 ticks and r1 f1 1+2+2, both exact through f2 with the pair support law; at 240 Hz the
                // root sat g·h² high at f1 (cluster V14, 23 rows). standing-onset settles in pairs from f48 once the HipHeight
                // hold ends. A rig in the air (its connection is to itself) keeps single ticks: upright-response r6-air-pitch
                // and freefall-contact are exact at 240 Hz and gained a tick of gravity at f0 with pairs. Off with
                // R_ENGINE_HUMANOID_PAIRS=0.
                let driven = mover_root && self.bodies.live(body) && self.bodies.meta[body].mover_driven;
                let paired = body != partner && humanoid::pairs_enabled() && !driven;
                // Studio 0.749 quasi-games/dash-peraxis-ground (solver trace f20): the creation frame's first solve is
                // already 1/240, so the pair's width does not promote after one more 1/120 step.
                if driven && self.bodies.meta[body].last_source_width > 1 { self.bodies.meta[body].last_source_width = 0; }
                // Its first tick under the new mover integrates from mid-tick: (v before + v after) / 2 over the tick, half
                // a step of the new velocity behind (root x 35/60 vs 40/60 at 40 stud/s, turn 5/480 rad behind).
                if driven && !self.bodies.meta[body].mover_before { self.bodies.meta[body].mover_start = true; }
                // When the mover goes the rig keeps single ticks to the even tick after next, then pairs (dash f45: 36.91,
                // 33.82, then 2 x 27.64 stud/s, 126.01/240 studs, where two pairs gave 122.92/240).
                if paired && mover_root && self.bodies.live(body) && self.bodies.meta[body].mover_before {
                    let tick = (frame.schedule.first + 2) & !1;
                    let m = &mut self.bodies.meta[body];
                    if m.rate_change.is_none_or(|c| c.tick < tick) { m.rate_change = Some(rows::RateChange { tick, before: 1 }); }
                }
                self.sources.requested_rates.push((connection.bodies, if paired { 2 } else { 1 }));
                if paired && self.bodies.live(body) {
                    let first = frame.schedule.first;
                    let m = &mut self.bodies.meta[body];
                    if m.first && let Some(c) = &mut m.rate_change && c.before == 1 && c.tick > first {
                        c.tick = c.tick.min((first + 2) & !1);
                    }
                }
            }
            for &id in &self.sources.correction_rates.inputs.awake {
                if self.bodies.live(id) { self.bodies.meta[id].driven_awake = true; }
            }
            self.nextgen_rates(frame);
            self.bodies.drive_samples.select(&self.bodies.meta, frame.schedule.first);
            return;
        }
        let b = &self.bodies;
        let islands = &mut self.islands;
        for [a, c] in self.sources.connections.iter().map(|edge| edge.bodies).chain(self.sources.rows.iter().map(|r| r.bodies)) {
            if b.live(a) && b.live(c) && b.meta[a].prepared && b.meta[c].prepared && b.meta[a].world == b.meta[c].world {
                islands.join(a, c);
            }
        }
        if !self.broad.pairs.is_empty() || !self.broad.held.is_empty() {
            self.select_contact_rates(frame);
        }
        let b = &mut self.bodies;
        let islands = &mut self.islands;
        for connection in &self.sources.connections {
            let Some(obj) = state.dom.get(connection.owner) else { continue };
            let [body, partner] = connection.bodies;
            if !frame.fixed && body != partner && Some(obj.class) == self.names.humanoid
                && b.live(partner) && b.inv_mass[partner] == 0.0 {
                b.drive_samples.anchored_support(body, frame.schedule.first);
            }
            // Studio 0.747 springs-and-lengths and the adaptive gain sweep: the loaded
            // linear spring took two intervals; torsion and moderate alignment took one.
            // In both moving-jump captures the active humanoid controller updated every fine tick.
            let stride = if frame.fixed || Some(obj.class) == self.names.humanoid { 1 } else if Some(obj.class) == self.names.spring || self.names.align_position.is_some_and(|(class, name)|
                class == obj.class && state.dom.number(connection.owner, name).is_some_and(|r| r >= 100.0)) { 2 } else { 4 };
            for id in connection.bodies {
                if !b.live(id) || !b.meta[id].prepared { continue; }
                let m = &mut b.meta[id];
                // The articulated tip took four fine birth intervals alongside a free witness
                // advancing six or seven. Both single and multi-link hinged controls share this start.
                let hinge_birth = m.first && body != partner && Some(obj.class) == self.names.hinge;
                let mut limit = if hinge_birth { 1 } else { stride };
                let stride = m.stride.min(limit);
                // The spring joins its own half-step grid at birth. In springs-and-lengths it
                // starts [1,2] beside a three-tick free body and [1,1,2] beside a six-tick body.
                if m.first && stride == 2 && Some(obj.class) == self.names.spring
                    && let Some(change) = &mut m.rate_change
                    && let Some(left @ 1..=4) = change.tick.checked_sub(frame.schedule.first)
                {
                    change.tick = frame.schedule.first + 1 + ((left - 1) & (stride - 1));
                }
                let torsion = Some(obj.class) == self.names.torsion;
                if stride > 1 {
                    limit = limit.min(angular_stride(m, b.velocity.spin[id].length_squared(), torsion, frame.schedule.first));
                }
                m.stride = m.stride.min(limit);
                // Coupled bodies keep the mechanism/contact clock selected above. An
                // independent drive can change the speed grade at the next world slot.
                if body != partner {
                    m.driven_rate.ceiling = Some(0);
                } else if !frame.fixed && m.pair_epoch != b.pair_epoch && !m.held && b.inv_mass[id] > 0.0
                    && matches!(m.flight_shape, FlightShape::Cube { .. } | FlightShape::Ball) {
                    if m.driven_rate.ceiling.is_none() { self.driven_bodies.push(id); }
                    m.driven_rate.ceiling = Some(m.driven_rate.ceiling.unwrap_or(4).min(limit));
                }
            }
        }
        let members = || self.sources.connections.iter().flat_map(|edge| edge.bodies).chain(self.sources.rows.iter().flat_map(|r| r.bodies));
        for id in members() {
            if b.live(id) && b.meta[id].prepared {
                let root = islands.root(id);
                islands.stride[root] = islands.stride[root].min(b.meta[id].stride);
                islands.rate_change[root] = islands.rate_change[root].max(b.meta[id].rate_change);
            }
        }
        for id in members() {
            if b.live(id) && b.meta[id].prepared {
                let root = islands.root(id);
                b.meta[id].stride = islands.stride[root];
                b.meta[id].rate_change = islands.rate_change[root];
            }
        }
        if frame.schedule.count > 0 { self.driven_starts(frame.schedule); }
        self.bodies.drive_samples.select(&self.bodies.meta, frame.schedule.first);
    }

    /// Resample independent drives on the world grid using the last solved velocity.
    /// A faster start may interrupt a pose already advanced in this callback.
    fn driven_starts(&mut self, schedule: rows::Schedule) -> bool {
        let tick = schedule.first + schedule.slice;
        let b = &mut self.bodies;
        let mut starts = false;
        let mut changed = false;
        for &id in &self.driven_bodies {
            let m = &mut b.meta[id];
            let Some(limit) = m.driven_rate.ceiling else { continue };
            if limit == 0 { continue; }
            let old = m.clock();
            let velocity = b.velocity.linear[id];
            let want = match m.flight_shape {
                FlightShape::Cube { speed_cut } => cube_stride(velocity, speed_cut),
                _ => box_stride(velocity.length(), linear_speed_cut(m.min_edge)),
            };
            let cold = m.first && schedule.slice == 0;
            m.stride = m.driven_rate.select(old, tick, cold, want, limit);
            let clock = m.clock();
            changed |= m.stride != old.stride || clock.rate_change != old.rate_change;
            if clock.starting(tick).is_none() { continue; }
            starts = true;
            if m.through > schedule.slice {
                let unused = (m.through - schedule.slice) as f32 / 240.0;
                m.through = schedule.slice;
                m.last_pose_dt = (m.last_pose_dt - unused).max(0.0);
                b.pos[id] -= (b.velocity.linear[id] + b.correction.linear[id]) * unused;
                let spin = b.velocity.spin[id] + b.correction.spin[id];
                if spin != Vec3::ZERO { b.rotate(id, Quat::from_scaled_axis(-spin * unused)); }
                b.place_shapes(id);
            }
        }
        if changed { self.sources.world_clock.reset(false); }
        starts
    }

    fn select_contact_rates(&mut self, frame: Frame<'_>) {
        if frame.fixed { return; }
        let bodies = &mut self.bodies;
        let down = frame.gravity.normalize_or_zero();
        let check_drives = !self.sources.connections.is_empty();
        for pair in self.broad.pairs.iter().chain(&self.broad.held) {
            let (a, b) = (&bodies.shapes[pair.0], &bodies.shapes[pair.1]);
            let (i, j) = (a.body, b.body);
            // A newborn mobile pair keeps its birth clock. In rocket-contact-start the
            // touching and free controls took the same fine prefix and final coarse step.
            if bodies.inv_mass[i] > 0.0 && bodies.inv_mass[j] > 0.0 && bodies.meta[i].first && bodies.meta[j].first {
                continue;
            }
            // On the airborne rolling-drum cart, overlapping hinged drums shared the bed's
            // translation. Both native traces kept a single 60 Hz interval before landing.
            if !frame.fixed && check_drives && bodies.inv_mass[i] > 0.0 && bodies.inv_mass[j] > 0.0
                && self.islands.root(i) == self.islands.root(j) && bodies.velocity.spin[i] == bodies.velocity.spin[j]
                && bodies.velocity.linear[j] == bodies.velocity.linear[i] + bodies.velocity.spin[i].cross(bodies.pos[j] - bodies.pos[i]) {
                continue;
            }
            if !frame.fixed && down != Vec3::ZERO && bodies.inv_mass[i] > 0.0 && bodies.inv_mass[j] > 0.0
                && (unloaded_box_faces(bodies, a, b, down)
                    || on_mobile_support(bodies, a, b, down, frame.gravity) || on_mobile_support(bodies, b, a, down, frame.gravity)) {
                continue;
            }
            for (moving, other) in [(a, b), (b, a)] {
                let id = moving.body;
                if bodies.inv_mass[id] == 0.0 || bodies.meta[id].stride == 1 { continue; }
                let m = &mut bodies.meta[id];
                let stride = if bodies.inv_mass[other.body] == 0.0 {
                    let spin = bodies.velocity.spin[id];
                    let velocity = bodies.velocity.linear[id] + spin.cross(moving.pose.pos - bodies.pos[id]);
                    static_contact_stride(moving, other, velocity, spin, down, frame.gravity, m.parts.len() == 1 && m.shapes.len() == 1)
                } else { 1 };
                m.stride = m.stride.min(stride);
            }
        }
    }

    fn retire_invalid_on_next_slice(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup) -> bool {
        debug_assert_eq!(self.prepared, self.bodies.awake.len());
        let mut pending = std::mem::take(self.sources.invalid_rotations.get_mut());
        let mut removed = false;
        for id in pending.drain(..) {
            if !self.bodies.live(id) { continue; }
            self.fallen.retire_invalid(engine, state, setup, &self.bodies, id);
            let body = &mut self.bodies.meta[id];
            body.publish_awake(&mut self.awake_parts, 0);
            self.pending.add(body.root);
            self.contacts.invalidate(body.shapes.clone());
            self.broad.remove(body.shapes.clone());
            self.bodies.invalidate(id);
            removed = true;
        }
        *self.sources.invalid_rotations.get_mut() = pending;
        if removed {
            // Every body left in the compact awake list was prepared on the preceding slice.
            self.prepared = self.bodies.awake.len();
            self.contacts.finish_edits();
        }
        removed
    }

    fn prepare_winch_wake(&mut self, state: &mut State, setup: &gravity::Setup, frame: Frame<'_>) {
        self.sources.clear_rows();
        self.gather(state, setup, frame, true);
        self.sources.notify(state, &mut self.bodies, &self.broad, frame.schedule);
        self.sources.connect(state, &self.bodies, &self.broad, frame.schedule);
        self.mechanism_rates(state, frame);
        self.sources.world_clock.reset(frame.fixed);
    }

    fn advance(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup, mut schedule: rows::Schedule, edits: SceneEdits) {
        let steady_scene = edits == SceneEdits::None;
        // (the walkers' frame paths read every rig's body as it is now)
        // (a body that fell asleep or woke since the last frame: the broadphase files it below, before any walker reads it)
        let walk_scene = matches!(edits, SceneEdits::None | SceneEdits::Poses) || edits == SceneEdits::Sleep && humanoid::walk::sleep_scene()
            || edits == SceneEdits::Motion && humanoid::walk::placed_scene();
        let mut dt = schedule.frame_dt;
        let workspace = engine.world().workspace;
        if let Some(value) = state.dom.number(workspace, self.names.gravity).map(|g| g as f32).filter(|g| g.is_finite()) { self.gravity = value; }
        let g = Vec3::NEG_Y * self.gravity;
        self.prepared = 0;
        // Studio 0.749 events/awake-visual-members (6 cases at 4 residues): GetNumAwakeParts drops a NextGen body one
        // frame after the frame it freezes on.
        for (id, root) in std::mem::take(&mut self.awake_lag) {
            if self.bodies.live(id) && self.bodies.meta[id].root == root && self.sleep.sleeping(id) {
                self.bodies.meta[id].publish_awake(&mut self.awake_parts, 0);
            }
        }
        self.registry_wakes_due.append(&mut self.registry_lag_wakes);
        self.bodies.drive_samples.expire(schedule.first);
        if !self.fallen.invalid_mass.items.is_empty() { self.fallen.retire_invalid_mass(engine, state, setup, &self.bodies); }
        self.broad.sleeping_changed(&self.bodies, &mut self.sleep);
        self.events.next_generation = self.next_generation();
        self.events.touch_offset = [0, 3, 2, 3][usize::from(self.clock.origin & 3)];
        self.events.substep = 0;
        self.events.glimpsed.clear();
        if !self.events.changed_parts.is_empty() {
            loop {
                self.broad.changed_touches(&self.bodies, &self.sleep, &self.events.changed_parts, self.events.touch_groups(state, workspace));
                if !self.expand_deferred_in_touch_pairs(&engine.reflection, state) {
                    break;
                }
            }
            let next_generation = self.next_generation();
            self.events.sample(&self.bodies, &self.broad, state.sched.frame, events::TouchSample::Start, None, next_generation.then_some(&*state));
            self.events.changed_parts.clear();
        }
        let next_generation = self.next_generation();
        let fixed = self.fixed(state, workspace);
        let winches = self.mechanical_links.as_ref().filter(|w| next_generation && w.has_winches()).cloned();
        let mut first_winch_paid = false;
        if self.bodies.awake.is_empty() {
            self.rate_writes.clear();
            self.connect_holds.clear();
            self.sources.notify(state, &mut self.bodies, &self.broad, schedule);
            let crossing = winches.as_ref().and_then(|w| schedule.idle_starts(fixed).iter().find(|&slice| {
                w.advance_winches(self, state, rows::Schedule { slice, ..schedule }, fixed)
            }));
            let Some(slice) = crossing else {
                self.events.finish(state, &self.bodies, &self.sleep);
                return;
            };
            first_winch_paid = true;
            schedule.first += slice;
            schedule.count -= slice;
            dt = schedule.count as f32 / 240.0;
        }
        let steps = schedule.count;
        let stream = gravity::reach(state, &engine.reflection, setup, engine, &mut self.foci);
        self.sources.next_generation = next_generation;
        self.bodies.next_generation = next_generation;
        self.nextgen.frame = state.sched.frame;
        self.nextgen.frame_first = schedule.first;
        self.nextgen.world_phase = self.clock.origin;
        let h = FINE_DT;
        let air = self.names.fluid.air(state, workspace);
        let frame = Frame { reflection: &engine.reflection, workspace, gravity: g, stream, dt, fixed, schedule, air };
        if next_generation { self.apply_rate_writes(schedule.first); }
        self.cell_trim.clear();
        self.flights.expect(state, &self.bodies, !next_generation && walk_scene && air.is_none());
        self.prepare(state, setup, frame, false);
        self.flights.expect(state, &self.bodies, false);
        self.sources.notify(state, &mut self.bodies, &self.broad, schedule);
        self.sources.clear_rows();
        if !next_generation { humanoid::walk::begin(state, steps); }
        if !next_generation && walk_scene && humanoid::walk::advance(self, state, frame) {
            self.flights.discard();
            self.finish_frame(engine, state, setup, frame, false);
            return;
        }
        self.flights.fly(&mut self.bodies, g);
        if !next_generation && walk_scene { humanoid::walk::mixed::start(self, state, frame); }
        self.sources.connect(state, &self.bodies, &self.broad, schedule);
        let parallel_step = parallel::begin_step();
        self.gather(state, setup, frame, false);
        self.mechanism_rates(state, frame);
        self.sources.world_clock.reset(fixed);
        if !first_winch_paid && let Some(w) = &winches && self.sources.world_clock.starts(&self.bodies, schedule).contains(0)
            && w.advance_winches(self, state, schedule, fixed) {
            self.prepare_winch_wake(state, setup, frame);
        }
        self.sources.notify(state, &mut self.bodies, &self.broad, schedule);
        if steps > 0 { self.sources.emit(state, &self.bodies, &self.broad, schedule); }
        let before = self.bodies.awake.len();
        if self.row_endpoints() {
            self.gather(state, setup, frame, false);
            self.row_endpoints();
            for &id in &self.bodies.awake[before..] { self.islands.activate(id); }
        }
        let mut emit_mask = self.sources.emission_mask(&self.bodies, schedule);
        // A NextGen body that a source's rate request alone links (an undriven Humanoid rig in the air, Studio 0.749
        // game-moves/knockback-platformstand) has no pair, row or connection, and the free-flight finish leaves it to
        // these steps.
        let requested = next_generation && self.sources.requested_rates.iter().any(|&([a, b], stride)| a == b && matches!(stride, 1 | 2));
        if !self.broad.pairs.is_empty() || !self.broad.held.is_empty() || !self.broad.touch_pairs.is_empty() || emit_mask != 0
            || winches.is_some() || requested || !self.sources.invalid_rotations.get_mut().is_empty() {
            // Studio 0.747 roll-spin: the decay of a sphere spinning against a plane was 0.0512949 to 0.0512953 per second.
            let decay = gravity::physical_spin_damping(h);
            let half_decay = gravity::physical_spin_damping(2.0 * h);
            let coarse_decay = gravity::physical_spin_damping(4.0 * h);
            let damping = |stride| match stride { 1 => decay, 2 => half_decay, _ => coarse_decay };
            let mut escaped = false;
            let pair_translations = humanoid::translation::enabled(state);
            for substep in 0..steps {
                let schedule = rows::Schedule { slice: substep, ..schedule };
                let tick = Substep { index: schedule.first.wrapping_add(substep), dt: h, gravity: g };
                let remaining = Frame { dt: (steps - substep) as f32 * h, schedule, ..frame };
                // Studio 0.747 events/removal-phase: an invalid coarse step can move its partner.
                // The next world tick removes the assembly, even between two of its own steps.
                if substep != 0 && !self.sources.invalid_rotations.get_mut().is_empty()
                    && self.retire_invalid_on_next_slice(engine, state, setup) {
                    self.gather(state, setup, remaining, true);
                    emit_mask = self.sources.emission_mask(&self.bodies, schedule);
                }
                let driven = substep != 0 && self.driven_starts(schedule);
                let winch_woke = substep != 0 && winches.as_ref().is_some_and(|w| {
                    self.sources.world_clock.starts(&self.bodies, schedule).contains(substep) && w.advance_winches(self, state, schedule, fixed)
                });
                if winch_woke {
                    self.prepare_winch_wake(state, setup, remaining);
                    emit_mask = self.sources.emission_mask(&self.bodies, schedule);
                }
                if !next_generation && substep != 0 { humanoid::walk::mixed::guard(self, state, remaining); }
                let emit = driven || winch_woke || emit_mask & (1 << (tick.index & 3)) != 0;
                if substep != 0 && !emit { self.sources.clear_rows(); }
                if substep != 0 && (emit || escaped) {
                    let already_awake = self.bodies.awake.len();
                    if escaped && !winch_woke { self.gather(state, setup, remaining, true); }
                    if emit {
                        self.sources.notify(state, &mut self.bodies, &self.broad, schedule);
                        // Emission consumes the turn phase. Take the snapshot before that happens.
                        if !next_generation && edits == SceneEdits::Sleep && substep == 1 {
                            humanoid::walk::mixed::start(self, state, remaining);
                        }
                        // After a sleep change or a motion write the first ordinary tick has
                        // updated poses, bindings, rates, shapes and contacts. Check isolation
                        // again after any wake-ups in this tick's gather.
                        if !next_generation && edits != SceneEdits::Other {
                            humanoid::walk::slice::stage(self, state, remaining, edits == SceneEdits::Sleep);
                        }
                        self.sources.emit(state, &self.bodies, &self.broad, schedule);
                        if self.row_endpoints() {
                            self.gather(state, setup, remaining, true);
                            self.row_endpoints();
                        }
                    }
                    for &id in &self.bodies.awake[already_awake..] { self.islands.activate(id); }
                }
                escaped = false;
                let b = &mut self.bodies;
                if !next_generation { humanoid::walk::mixed::park(b, state, &self.sources, emit_mask, remaining.schedule.count - remaining.schedule.slice); }
                for i in 0..b.awake.len() {
                    let id = b.awake[i];
                    if !b.meta[id].near { continue; }
                    let clock = b.meta[id].clock();
                    let Some((stride, dt)) = tick.duration(clock) else { continue };
                    // A late pair catches up only the physical intervals that actually began
                    // before this slice. A shifted 60 Hz body may have none.
                    if b.meta[id].through < substep {
                        b.correction.linear[id] = Vec3::ZERO;
                        b.correction.spin[id] = Vec3::ZERO;
                        for missed in b.meta[id].through..substep {
                            if let Some(stride) = clock.starting(schedule.first + missed) {
                                let elapsed = h * stride as f32;
                                // The impulse went into a missed interval, not the coming solve.
                                b.meta[id].unkicked = None;
                                let gravity = if next_generation { b.meta[id].gravity_samples.integrate(g) } else { g };
                                b.apply_gravity(id, b.own_gravity(id, gravity), elapsed);
                                let steer = b.steer(id, elapsed);
                                b.velocity.spin[id] *= damping(stride);
                                b.add_steer(id, steer);
                                b.integrate_pose(id, elapsed);
                            }
                        }
                    }
                    if next_generation {
                        // Only the first solve after prepare starts without the frame's script impulses.
                        let m = &mut b.meta[id];
                        if m.unkicked_fresh { m.unkicked_fresh = false; } else { m.unkicked = None; }
                    }
                    if next_generation || b.meta[id].pair_epoch == b.pair_epoch {
                        b.before_contact_forces.linear[id] = b.velocity.linear[id];
                        b.before_contact_forces.spin[id] = b.velocity.spin[id];
                    }
                    let gravity = if next_generation { b.meta[id].gravity_samples.integrate(g) } else { g };
                    b.apply_gravity(id, b.own_gravity(id, gravity), dt);
                    let steer = b.steer(id, dt);
                    b.velocity.spin[id] *= damping(stride);
                    b.add_steer(id, steer);
                    b.correction.linear[id] = Vec3::ZERO;
                    b.correction.spin[id] = Vec3::ZERO;
                }
                // A source's force-driven speeds (a Humanoid's support, L4-HUMANOID) replace the inertial velocity gravity gave.
                if next_generation {
                    self.sources.apply_support_speeds(b, |b, id| b.meta[id].near && tick.duration(b.meta[id].clock()).is_some());
                }
                if !self.broad.touch_pairs.is_empty() {
                    let sample = if substep == 0 { events::TouchSample::Start } else { events::TouchSample::Step };
                    self.events.substep = substep;
                    self.events.sample(b, &self.broad, state.sched.frame, sample, Some(tick), next_generation.then_some(&*state));
                }
                if next_generation {
                    self.nextgen.step(b, &mut self.contacts, &mut self.islands, &mut self.sources.rows, self.sources.distances.get_mut(), tick);
                    let contacts = !self.contacts.current.is_empty();
                    if !fixed && (contacts || !self.sources.correction_rates.inputs.is_empty())
                        && self.sources.correction_rates.promote(b, &mut self.islands, &self.rate_members, tick, contacts) {
                        emit_mask = 0b1111;
                        self.sources.world_clock.reset(false);
                    }
                } else {
                    humanoid::walk::tick::solve(state, b, &mut self.sources.rows, tick, |b, rows| {
                        self.solver.step(b, &mut self.contacts, &mut self.islands, rows, &self.sources.point_starts, tick);
                    });
                }
                if emit || substep == 0 { self.sources.solved(); }
                // Studio 0.749 fuzz-reduce-c1/r1382-nocontact (CONSTRAINTS-B-O): a TorsionSpring joins two free cubes. In
                // f15 the 1-stud pivot passes its 120 Hz cut and both bodies take a half step over the old step's last half:
                // vy is off by exactly g/120 on both and y by 1.635/120 (1.21 studs by f54, exact with this rule). The same
                // holds for a Plane between free bodies (r1411-nocontact) and to an anchor (r1279, r1326). A constraint
                // island re-selects its linear rate after each step, as an independent drive does.
                let mut island_next: Vec<(body::BodyId, usize)> = Vec::new();
                if next_generation && !fixed {
                    for i in 0..b.awake.len() {
                        let id = b.awake[i];
                        let m = &b.meta[id];
                        if !m.near || m.rate_link != rate::RateLink::Source || m.pair_epoch == b.pair_epoch { continue; }
                        let Some((stride, _)) = tick.duration(m.clock()) else { continue };
                        let next = rate::nextgen_island_stride(b, id);
                        if next >= stride { continue; }
                        let root = self.islands.root(id);
                        match island_next.iter_mut().find(|entry| entry.0 == root) {
                            Some(entry) => entry.1 = entry.1.min(next),
                            None => island_next.push((root, next)),
                        }
                    }
                }
                for i in 0..b.awake.len() {
                    let id = b.awake[i];
                    if !b.meta[id].near { continue; }
                    let clock = b.meta[id].clock();
                    let Some((stride, dt)) = tick.duration(clock) else { continue };
                    let mut pose_width = stride;
                    if !island_next.is_empty() && b.meta[id].rate_link == rate::RateLink::Source && b.meta[id].pair_epoch != b.pair_epoch {
                        let root = self.islands.root(id);
                        if let Some(&(_, next)) = island_next.iter().find(|entry| entry.0 == root) && next < stride {
                            let m = &mut b.meta[id];
                            m.rate_change = Some(rows::RateChange::hold(tick.index + next, m.rate_change, next));
                            if next < m.stride {
                                m.stride = next;
                                if substep + next < steps { pose_width = next; }
                                emit_mask |= b.meta[id].clock().emission_mask(schedule);
                                self.sources.world_clock.reset(false);
                            }
                        }
                    }
                    if b.meta[id].rate_link.has_source() { b.meta[id].last_source_width = stride as u8; b.meta[id].mechanism_seen = true; }
                    if let Some(faster) = clock.promotion_at(tick.index) {
                        // 0.749 pivot-rate-gap PH9 uses the entire old impulse.
                        // Another start in this callback trims the old step's pose.
                        if substep + faster < steps { pose_width = faster; }
                        let m = &mut b.meta[id];
                        m.rate_change = Some(rows::RateChange::hold(tick.index + faster, m.rate_change, faster));
                    }
                    if next_generation && !fixed && b.meta[id].rate_link == rate::RateLink::IndependentDrive && b.meta[id].pair_epoch != b.pair_epoch {
                        let limit = self.sources.correction_rates.source_limit(id, b.meta[id].requested_source_width);
                        if let Some(width) = b.meta[id].rate_after_drive(tick.index, stride, b.before_contact_forces.linear[id],
                            b.velocity.linear[id], b.velocity.spin[id], limit) {
                            if substep + width < steps { pose_width = pose_width.min(width); }
                            emit_mask |= b.meta[id].clock().emission_mask(schedule);
                            self.sources.world_clock.reset(false);
                        }
                    }
                    let pose_dt = if pose_width == stride { dt } else { tick.dt * pose_width as f32 };
                    // Studio 0.749 game-moves/dash-linearvelocity(-air), quasi-games/dash-peraxis-ground: a Humanoid rig's first
                    // tick under a new mover moves at the mean of its velocity before and after the solve. One
                    // trace's first solve carries it: dash-linearvelocity f30 maxSpeed 38.611106 against Studio's
                    // 38.6111031. Humanoid rigs only (coordinator ruling): a script AssemblyLinearVelocity write
                    // (knockback-velocity-write) and plain-part LinearVelocity creation
                    // (movers/velocity-startup-cadence) already match Studio without it.
                    let mid_tick = next_generation && b.meta[id].mover_start;
                    let solved = (b.velocity.linear[id], b.velocity.spin[id]);
                    if mid_tick {
                        b.meta[id].mover_start = false;
                        b.velocity.linear[id] = (solved.0 + b.before_contact_forces.linear[id]) * 0.5;
                        b.velocity.spin[id] = (solved.1 + b.before_contact_forces.spin[id]) * 0.5;
                    }
                    let averaged = (b.velocity.linear[id], b.velocity.spin[id]);
                    if pair_translations && stride == 1 && b.meta[id].pair_epoch != b.pair_epoch
                        && let Some(origin) = humanoid::translation::completed(state, id, tick.index) {
                        b.integrate_pose_from(id, origin, 2.0 * pose_dt, pose_dt);
                    } else { b.integrate_trimmed_pose(id, pose_dt, dt); }
                    if mid_tick {
                        b.velocity.linear[id] = solved.0 + (b.velocity.linear[id] - averaged.0);
                        b.velocity.spin[id] = solved.1 + (b.velocity.spin[id] - averaged.1);
                    }
                    b.meta[id].through = substep + pose_width;
                    if !escaped && substep + pose_width < steps && (b.meta[id].contact || b.meta[id].constrained) {
                        escaped = self.broad.escaped(b, id, pose_dt, g);
                    }
                }
                if next_generation && !fixed && rate::constraint_half_grid(b, &mut self.islands, &self.rate_members, tick.index + 1,
                    &self.sources.correction_rates.inputs.row_ends) {
                    self.sources.world_clock.reset(false);
                }
                if next_generation && !fixed && rate::constraint_birth_bands(b, &mut self.islands, &self.rate_members, tick.index + 1) {
                    self.sources.world_clock.reset(false);
                }
                if next_generation && self.sources.correction_rates.release(b, &mut self.islands, tick) {
                    self.sources.world_clock.reset(false);
                }
                if next_generation && !fixed && rate::birth_bands(b, &mut self.islands, &self.rate_members, tick.index + 1, schedule.first + steps) {
                    self.sources.world_clock.reset(false);
                }
                if !next_generation { escaped = humanoid::walk::mixed::integrate(b, &self.broad, state, remaining, escaped); }
                #[cfg(test)]
                if !next_generation { humanoid::walk::mixed::tests::capture(b, &self.broad, &self.sources, &self.contacts, state, remaining, escaped); }
                if !next_generation && steady_scene && !escaped && humanoid::steady::after_substep(state, b, &self.broad, h, substep, steps) { break; }
                if !next_generation && steady_scene && substep == 0 && !escaped
                    && humanoid::walk::advance(self, state, Frame { schedule: rows::Schedule { slice: 1, ..schedule }, ..frame }) {
                    for slice in 1..steps { self.driven_starts(rows::Schedule { slice, ..schedule }); }
                    break;
                }
            }
        }
        // Release warm physics workers before free-flight finalization, sleep, and single-threaded DOM write-back.
        drop(parallel_step);
        self.finish_frame(engine, state, setup, frame, steps > 0);
    }

    fn finish_frame(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup, frame: Frame<'_>, emitted: bool) {
        let Frame { gravity: g, workspace, schedule, dt, .. } = frame;
        let next_generation = self.next_generation();
        let b = &mut self.bodies;
        if !next_generation { humanoid::walk::finish(state, b, frame); }
        if next_generation { self.cell_trim.apply(b, &self.broad.exclusions, schedule.first + schedule.count); }
        for i in 0..b.awake.len() {
            let id = b.awake[i];
            let solved = b.velocity.linear[id];
            let m = &mut b.meta[id];
            // FUZZ 2006: a near body that took the old weight in its prediction keeps the solver's pose this frame.
            let integrated = m.contact || m.constrained || m.rate_link.has_source()
                || (next_generation && m.near && m.gravity_samples.old_weight());
            if next_generation && !m.held { m.gravity_samples.finish(g, integrated); }
            if m.held || integrated {
                m.flight_end = 0;
                m.flight_spin = Default::default();
                if next_generation && !m.held { m.published = Some((solved, schedule.first + schedule.count)); }
                continue;
            }
            if b.meta[id].near {
                // Swept bounds may intersect even when the shapes miss. Publish the exact free-flight trajectory.
                b.meta[id].near = false;
                b.pos[id] = b.meta[id].start;
                if b.rot[id] != b.meta[id].start_rot { b.orientation(id, b.meta[id].start_rot); }
            }
            let moved = b.meta[id].predicted;
            if let Some(board) = b.meta[id].board_flight { b.meta[id].board = Some(board); }
            b.pos[id] = moved.single_position.unwrap_or_else(|| b.pos[id] + moved.moved);
            b.rotate(id, moved.turn);
            b.velocity.linear[id] = moved.linear;
            b.velocity.spin[id] = moved.omega;
            if next_generation {
                b.meta[id].band_velocity = Some((moved.linear, schedule.first + schedule.count));
                b.meta[id].published = b.meta[id].band_velocity;
            }
            b.place_shapes(id);
        }
        if !self.broad.touch_pairs.is_empty() {
            self.events.substep = usize::MAX;
            self.events.sample(b, &self.broad, state.sched.frame, events::TouchSample::Published, None, next_generation.then_some(&*state));
        }
        for id in self.sources.invalid_rotations.get_mut().drain(..) {
            b.meta[id].invalid_rotation = true;
            b.meta[id].recheck = false;
            b.meta[id].quiet = 0.0;
        }
        if emitted { self.sources.record_support(b); }
        self.sleep_changed |= if next_generation {
            self.nextgen_sleep.finish(&mut self.sleep, b, schedule, self.gravity)
        } else {
            self.sleep.finish(b, &mut self.islands, dt, g)
        };
        self.events.finish(state, b, &self.sleep);
        let height = self.fallen.height(state, workspace);
        let hooks = engine.hooks.borrow();
        let mut publication = gravity::Publication::default();
        let contact_drops_on_freeze = awake_drop_on_freeze(self.clock.origin);
        let by_check_tick = next_generation && self.slept_once && awake_check_tick();
        for index in 0..b.awake.len() {
            let id = b.awake[index];
            let m = &mut b.meta[id];
            let count = if m.world == workspace && !m.held && !self.sleep.sleeping(id) { m.member_count() } else { 0 };
            let froze = next_generation && count == 0 && m.published_awake != 0 && self.sleep.sleeping(id);
            self.slept_once |= froze;
            let drops = m.contact && if by_check_tick { self.nextgen_sleep.froze_late(id) } else { contact_drops_on_freeze };
            if froze && !drops {
                self.awake_lag.push((id, m.root));
            } else {
                m.publish_awake(&mut self.awake_parts, count);
            }
            if std::mem::take(&mut b.meta[id].recheck) && self.sleep.sleeping(id) {
                let m = &mut b.meta[id];
                m.prepared = false;
                b.pos[id] = m.start;
                let rotation = m.start_rot;
                if b.rot[id] != rotation { b.orientation(id, rotation); }
                b.place_shapes(id);
                continue;
            }
            if !next_generation && self.sleep.sleeping(id) && !b.meta[id].contact && !b.meta[id].constrained {
                // The first zero-velocity sample of sleep-free had no additional displacement.
                b.pos[id] = b.meta[id].start;
                if b.rot[id] != b.meta[id].start_rot { b.orientation(id, b.meta[id].start_rot); }
                b.meta[id].predicted = Motion { moved: Vec3::ZERO, single_position: None, turn: Quat::IDENTITY, centre: None, rotation: None, linear: Vec3::ZERO, omega: Vec3::ZERO,
                    root_position: None };
                b.place_shapes(id);
            }
            let below = height.is_some_and(|height| b.meta[id].world == workspace && !b.meta[id].held && fallen::below_height(b, id, height));
            let m = &mut b.meta[id];
            m.prepared = false;
            if m.held { continue; }
            let mut motion = if m.near {
                let turn = if m.start_rot == b.rot[id] { Quat::IDENTITY } else { (b.rot[id] * m.start_rot.conjugate()).normalize() };
                // A stored frame is the part's rotation itself, published every step (a still one too, so a frame after a fallback
                // cannot write the ulp between rot and start_rot); the turn still places its origin.
                let rotation = m.stored_frame.map(|frame| (frame, false));
                Motion { linear: b.velocity.linear[id], omega: b.velocity.spin[id], moved: b.pos[id] - m.start, single_position: None, turn,
                    centre: (turn != Quat::IDENTITY || b.velocity.spin[id] != Vec3::ZERO || rotation.is_some()).then_some(m.start), rotation,
                    root_position: None }
            } else { m.predicted };
            motion.linear = b.velocity.linear[id];
            motion.omega = b.velocity.spin[id];
            // The joint graph owns visual followers. They receive the carrier's published transform
            // without becoming solver parts or participating in collision or geometry updates.
            let linked;
            let parts = if m.visual_parts != 0 {
                linked = joints::assembly_parts(state, &engine.reflection, m.root);
                &linked[..]
            } else { &b.parts[m.parts.clone()] };
            if below { self.fallen.parts.extend_from_slice(parts); }
            if m.invalid_rotation {
                // In events/fall-assembly-root and fall-visual-members each follower kept
                // its last finite pose and velocities through removal and reparenting.
                publication = gravity::Publication::default();
                gravity::publish_invalid_rotation(state, &engine.reflection, &hooks, setup, m.root, motion);
                m.valid = false;
                self.pending.add(m.root);
            } else {
                publication.publish(state, &engine.reflection, &hooks, setup, (m.root, parts), motion);
            }
            if m.first && !m.anchored {
                self.fallen.departed.remove(&m.root);
                self.fallen.stepped.insert(m.root);
            }
            m.first = false;
            // The cut's other half is only meaningful in the cut frame; never let a BodyId outlive it.
            m.split_from = None;
        }
        if self.sleep_changed { b.compact_awake(&self.sleep); }
        self.rate_writes.clear();
        self.connect_holds.clear();
        let clear = anchored_first_frame();
        for index in 0..b.anchored_born.len() {
            let id = b.anchored_born[index];
            if clear && b.live(id) && b.meta[id].anchored { b.meta[id].first = false; }
        }
        b.anchored_born.clear();
    }
}

/// An anchored assembly is `first` only through the frame it was made in: the frame end clears it as it clears an awake
/// body's above. An anchored part is never prepared, so it used to stay `first` for good. What reads it: a script's
/// velocity write to an anchored part after that frame marks its assembly `scripted` as a free part's does (the sensor
/// touch substep, events.rs); CUT_BIRTH_CLOCK (rate.rs `split_halves`) sees an anchored kept side as old, and an
/// anchored split piece leaves the resting list after its cut frame (rate.rs). Unanchoring builds a new assembly, which
/// is `first` again. The rope-past birth rule reads `born_mobile` (articulated.rs), which leaves anchored parts out
/// either way. No row of the NextGen board moves with it: only the `scripted` touch reader has an effect Studio can
/// show, and events/anchored-velocity-touch (a sensor wall's velocity written after its birth frame) is its pending
/// test. Should Studio disagree, only that reader goes back to the old rule; the flag keeps this meaning for
/// `split_halves` and the resting list. `R_ENGINE_ANCHORED_FIRST_FRAME=0` keeps an anchored assembly `first` for good.
fn anchored_first_frame() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_ANCHORED_FIRST_FRAME, &ON, |value| value != Some("0"))
}

fn angular_stride(m: &mut body::Assembly, spin2: f32, torsion: bool, first: usize) -> usize {
    let rim2 = spin2 * (m.radius * m.radius);
    if torsion && m.radius <= m.min_edge {
        // The compact axis-and-defaults cube stayed coarse at 70 rad/s, then ran fine
        // for fifteen frames after reaching 226 rad/s. A fast reversal inside that
        // period did not reclassify it. The next coarse interval kept its original phase.
        let fast = rim2 > (90.0 * (m.min_edge + 0.6)).powi(2);
        if fast && m.rate_change.is_none_or(|change| change.tick < first) {
            m.rate_change = Some(rows::RateChange::hold_fine(first, m.rate_change));
        }
        return 4;
    }
    // A rotating 0.5 x 1 x 4 paddle ran at 120 or 240 Hz. A 0.2-stud-thick wedge
    // under constant torque ran at 240 Hz on all 29 post-birth intervals.
    if rim2 > (30.0 * m.min_edge).powi(2) { 1 }
    else if rim2 > (15.0 * m.min_edge).powi(2) { 2 }
    else { 4 }
}

fn birth_ticks(raw: &str) -> Option<u8> { raw.parse::<u8>().ok().filter(|&n| n <= 7) }

// Upper boxes in the standing tower continue on the free-flight grid until the
// impact below them produces relative closing motion. A swept pair alone cannot
// load two separated or just-touching parallel faces falling with equal velocities.
fn unloaded_box_faces(bodies: &Bodies, a: &Collider, b: &Collider, down: Vec3) -> bool {
    if bodies.velocity.linear[a.body] != bodies.velocity.linear[b.body]
        || bodies.velocity.spin[a.body] != Vec3::ZERO || bodies.velocity.spin[b.body] != Vec3::ZERO { return false; }
    let (Shape::Box { half: ah }, Shape::Box { half: bh }) = (&a.shape, &b.shape) else { return false };
    let ad = (a.pose.rot.transpose() * down).abs();
    let bd = (b.pose.rot.transpose() * down).abs();
    if ad.max_element() < 1.0 - 1e-6 || bd.max_element() < 1.0 - 1e-6 { return false; }
    let height = (*ah).dot(ad) + (*bh).dot(bd);
    let distance = (a.pose.pos - b.pose.pos).dot(down).abs();
    let scale = a.pose.pos.dot(down).abs().max(b.pose.pos.dot(down).abs()).max(1.0);
    distance >= height - 2.0 * f32::EPSILON * scale
}

// Studio 0.747 loaded-winch: a loose 1.8-stud cube on the 5 × 0.6 × 5 moving pan
// left all three cables on the same coarse grid. The pan rocked up to 1.54 degrees.
// Check the cargo footprint and relative motion over the proposed 60 Hz interval.
fn on_mobile_support(bodies: &Bodies, cargo: &Collider, base: &Collider, down: Vec3, gravity: Vec3) -> bool {
    let (Shape::Box { half: cargo_half }, Shape::Box { half }) = (&cargo.shape, &base.shape) else { return false };
    let to_base = base.pose.rot.transpose();
    let up = to_base * -down;
    let axis = up.abs().max_position();
    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
    if half[axis] >= half[u].min(half[v]) || up[u].abs() * half[u] + up[v].abs() * half[v] >= up[axis].abs() * half[axis] {
        return false;
    }

    let relative = to_base * cargo.pose.rot;
    let extent = relative.x_axis.abs() * cargo_half.x + relative.y_axis.abs() * cargo_half.y + relative.z_axis.abs() * cargo_half.z;
    let offset = to_base * (cargo.pose.pos - base.pose.pos);
    let margin_u = half[u] - offset[u].abs() - extent[u];
    let margin_v = half[v] - offset[v].abs() - extent[v];
    let gap = offset[axis] * up[axis].signum() - half[axis] - extent[axis];
    if margin_u <= 0.0 || margin_v <= 0.0 || gap < -solver::SLOP { return false; }

    let normal = base.pose.rot.col(axis) * up[axis].signum();
    let point = cargo.pose.pos - normal * extent[axis];
    let velocity_at = |id: body::BodyId| bodies.velocity.linear[id] + bodies.velocity.spin[id].cross(point - bodies.pos[id]);
    let speed = to_base * (velocity_at(cargo.body) - velocity_at(base.body));
    let normal_speed = speed[axis] * up[axis].signum();
    let dt = 1.0 / 60.0;
    let sweep = (bodies.velocity.spin[cargo.body] - bodies.velocity.spin[base.body]).length() * cargo_half.length() * dt;
    let fall = (-gravity.dot(normal)).max(0.0) * dt * dt;
    gap <= solver::SLOP + (-normal_speed).max(0.0) * dt + fall + sweep
        && normal_speed.abs() * dt + fall + sweep < 2.0 * half[axis].min(extent[axis])
        && speed[u].abs() * dt + sweep < margin_u && speed[v].abs() * dt + sweep < margin_v
}

fn static_contact_stride(moving: &Collider, wall: &Collider, velocity: Vec3, spin: Vec3, down: Vec3, gravity: Vec3, single: bool) -> usize {
    let Shape::Box { half: wall_half } = wall.shape else { return 1 };
    let to_wall = wall.pose.rot.transpose();
    let offset = to_wall * (moving.pose.pos - wall.pose.pos);
    let local_down = to_wall * down;
    let axis = local_down.abs().max_position();
    let flat = local_down[axis].abs() >= 1.0 - 1e-6;
    let h = 1.0 / 60.0;
    match moving.shape {
        Shape::Ball { r } if single => {
            let edge = offset.abs() + Vec3::splat(r);
            let centered = flat && (0..3).all(|i| i == axis || edge[i] <= wall_half[i]);
            if centered && spin == Vec3::ZERO && velocity.cross(down).length_squared() < 1e-10
                && (velocity + gravity * h).length() * h < 2.0 * r { 4 } else { 1 }
        }
        Shape::Box { half } => {
            let relative = to_wall * moving.pose.rot;
            let extent = relative.x_axis.abs() * half.x + relative.y_axis.abs() * half.y + relative.z_axis.abs() * half.z;
            let gap = offset.abs() - wall_half - extent;
            let rim_speed = spin.length() * half.length();
            let cut = box_speed_cut(half);
            let stride = if half.x == half.y && half.y == half.z {
                cube_stride(velocity, cut).min(box_stride(rim_speed, cut))
            } else { box_stride(velocity.length().max(rim_speed), cut) };
            // The .05-stud wall control at 30 and 120 studs/s sampled the approaching tile at 120 and 240 Hz.
            if gap.max_element() > 0.0 || stride == 1 { return stride; }
            // A glider on the approach keeps its physical interval until the next sample,
            // including the penetration accumulated during its preceding coarse fall.
            let dt = stride as f32 / 240.0;
            let approach = velocity.dot(down).max(0.0) * dt;
            if !flat || offset[axis] * local_down[axis] >= 0.0 || gap[axis] < -(solver::SLOP + approach) { return 1; }
            let vertical = moving.pose.rot.transpose() * down;
            if vertical.abs().max_element() < 1.0 - 1e-6 { return 1; }
            // In both domino takes the initial upward launch advanced in whole 1/60 s intervals.
            // Keep the entire footprint over the supporting face during the chosen physical step.
            let drift = (to_wall * velocity).abs() * dt + Vec3::splat(rim_speed * dt);
            let edge = offset.abs() + extent + drift;
            if (0..3).all(|i| i == axis || edge[i] <= wall_half[i]) { stride } else { 1 }
        }
        _ => 1,
    }
}

#[derive(Clone, Copy)]
/// `Swept` is a wedge, corner wedge or cylinder (its box's half extents, and its part's rotation in the body frame): everywhere
/// but its NextGen flight band it acts as `Other`.
enum FlightShape { Other, Ball, Cube { speed_cut: f32 }, Cuboid { speed_cut: Vec3 }, WeldedBoxes { launch_cut: Vec3 }, Swept { half: Vec3, rot: Mat3 } }

fn linear_speed_cut(edge: f32) -> f32 { 30.0 * (edge + 0.6) }

fn box_speed_cut(half: Vec3) -> f32 { linear_speed_cut(2.0 * half.min_element()) }

fn box_stride(speed: f32, cut: f32) -> usize {
    if speed < cut { 4 } else if speed < 3.0 * cut { 2 } else { 1 }
}

// On the measured cube sweeps the 60 Hz box retains half its volume at promotion,
// and the 120 Hz box retains one quarter. Each axis uses the side plus 0.6 stud.
fn cube_stride(velocity: Vec3, cut: f32) -> usize {
    swept_box_stride(velocity, Vec3::splat(cut))
}

/// Studio 0.749 (FRICTION-O fo-promote drop-spin, drop-vx and drop-sizes, two takes each; fluid-forces/ball-spin): a
/// turning body's band is the share of its start box (its authored size plus 0.6 stud, on world axes) that the end box
/// still covers, where the end box is the start box turned by the step's rotation exp([w] h) and moved by v h. It is
/// h = 1/60 above one half for 60 Hz and h = 1/120 above one quarter for 120 Hz. Each axis keeps
/// min(1, (a + b - |v h|) / 2a), with a the start half-size and b = sum_j |R_ij| a_j the turned one. Without a spin it
/// is the swept band. It puts all 14 promotions of the 12 lanes on Studio's frame: a 4-stud ball spun 16 rad/s about z
/// promotes at PH52, not PH43, and at 38 rad/s at PH60. The same ball with vx 33.6 also promotes at PH52 (not PH37).
/// A spin along the fall changes nothing, which matches PH43 in Studio. probe-core-o/ghost-band's 1.4 rad/s boxes keep PH20.
fn turned_box_stride(velocity: Vec3, spin: Vec3, cut: Vec3) -> usize {
    // A pivot solve can leave a spin of 1e-44 to 1e-30 rad/s, whose square is 0 in f32: it has no axis and turns nothing.
    let Some(axis) = spin.try_normalize() else { return swept_box_stride(velocity, cut) };
    let half = cut / 60.0;
    let keep = |h: f32| {
        let turn = Mat3::from_axis_angle(axis, spin.length() * h);
        (0..3).fold(1.0f32, |kept, i| {
            let turned = turn.row(i).abs().dot(half);
            kept * ((half[i] + turned - velocity[i].abs() * h) / (2.0 * half[i])).clamp(0.0, 1.0)
        })
    };
    if keep(1.0 / 60.0) > 0.5 { 4 } else if keep(1.0 / 120.0) > 0.25 { 2 } else { 1 }
}

fn swept_box_stride(velocity: Vec3, cut: Vec3) -> usize {
    let speed = velocity.abs();
    let overlap = |span: Vec3| {
        let fraction = (Vec3::ONE - speed / span).max(Vec3::ZERO);
        fraction.x * fraction.y * fraction.z
    };
    if overlap(2.0 * cut) > 0.5 { 4 } else if overlap(4.0 * cut) > 0.25 { 2 } else { 1 }
}

impl FlightShape {
    fn from_part(shape: query::Shape, rot: Mat3, ordinary_part: bool) -> Self {
        match shape {
            query::Shape::Box(half) | query::Shape::Truss(half) if half.x == half.y && half.x == half.z =>
                Self::Cube { speed_cut: box_speed_cut(half) },
            query::Shape::Box(half) if ordinary_part => Self::Cuboid { speed_cut: (2.0 * half + Vec3::splat(0.6)) * 30.0 },
            query::Shape::Ball(_) => Self::Ball,
            query::Shape::Wedge(half) | query::Shape::CornerWedge(half) => Self::Swept { half, rot },
            query::Shape::Cylinder(half_length, radius) => Self::Swept { half: Vec3::new(half_length, radius, radius), rot },
            _ => Self::Other,
        }
    }

    fn rate(self, velocity: Vec3, first: bool) -> Option<f32> {
        match self {
            // The speed bands apply with collisions disabled, including the distant winch-cadence driver.
            Self::Cube { speed_cut } => Some(240.0 / cube_stride(velocity, speed_cut) as f32),
            Self::WeldedBoxes { launch_cut } if first => Some(240.0 / swept_box_stride(velocity, launch_cut) as f32),
            Self::Ball if first && velocity == Vec3::ZERO => Some(60.0),
            _ => None,
        }
    }
}

pub(crate) fn step(engine: &Engine, delta: f64) -> bool {
    let start = engine.state.borrow().physics.as_ref().filter(|scene| scene.timings.is_some()).map(|scene| (Instant::now(), scene.clock.next));
    super::ownership::restore_velocities(&mut engine.state.borrow_mut(), &engine.reflection);
    humanoid::seat::release_vacated(engine);
    let (skipped, signals_pending) = simulate(engine, delta);
    humanoid::publish(engine);
    super::ownership::finish_step(engine);
    if let Some((start, first_fine_tick)) = start {
        let wall_ns = start.elapsed().as_nanos() as u64;
        let mut state = engine.state.borrow_mut();
        let frame = state.sched.frame;
        if let Some(scene) = state.physics.as_mut() && let Some(samples) = scene.timings.as_mut() {
            samples.push(StepTiming { frame, dt: delta, wall_ns, skipped, first_fine_tick, last_fine_tick: scene.clock.next });
        }
    }
    signals_pending
}

fn simulate(engine: &Engine, delta: f64) -> (bool, bool) {
    if !delta.is_finite() || delta <= 0.0 { return (true, false); }
    let mut state = engine.state.borrow_mut();
    let links = state.joints.physics_links.as_ref().is_some_and(|ends| !ends.is_empty());
    // (re-formed welds restart touches under NextGen alone: a legacy scene drops them unread)
    let rewelded = !state.joints.rewelded.is_empty() && state.physics.as_ref().is_some_and(|scene| scene.next_generation());
    if !rewelded { state.joints.rewelded.clear(); }
    let Some(scene) = &state.physics else { return (true, false) };
    let fixed = scene.clock.first_slots.is_none() && scene.clock.measured_birth.is_some() && scene.fixed(&state, engine.world().workspace);
    let scene = state.physics.as_mut().expect("installed physics state");
    let schedule = scene.clock.increment(delta, fixed);
    let topology = scene.dirty || !scene.candidates.items.is_empty() || !scene.reanchored.items.is_empty() || links || rewelded;
    if !topology && !scene.has_work() { return (true, false); }
    let Some(setup) = state.gravity.setup.clone() else { return (true, false) };
    // Property hooks from the single write-back see no scene to dirty or wake.
    let mut scene = state.physics.take().expect("installed physics state");
    if topology { scene.collect_topology(engine, &mut state); }
    let skipped = !scene.has_work();
    if !skipped {
        // Sources::notify consumes the rest/wake notices before the first
        // emission and again before each staged tick. Any change to the
        // assembly itself still requires the ordinary step.
        let rest_notices = scene.sleep_changed && scene.bodies.changes.iter()
            .all(|change| matches!(change.kind, rows::BodyChangeKind::Slept | rows::BodyChangeKind::Woke));
        let steady_assemblies = !topology && !scene.masks_changed && scene.pending.items.is_empty()
            && scene.conveyors.items.is_empty() && (scene.bodies.changes.is_empty() || rest_notices) && !scene.sources.pending()
            && scene.registry_wakes_due.is_empty();
        let edits = if !steady_assemblies {
            SceneEdits::Other
        } else if !scene.reframed.is_empty() || scene.bodies.awake.iter().any(|&id| scene.bodies.meta[id].refresh) {
            if scene.sleep_changed { SceneEdits::Other }
            else if humanoid::walk::posed_rigs(&state, &scene.reframed) && !scene.bodies.awake.iter().any(|&id| scene.bodies.meta[id].refresh) {
                SceneEdits::Poses
            } else { SceneEdits::Motion }
        } else if scene.sleep_changed { SceneEdits::Sleep } else { SceneEdits::None };
        scene.placed.clear();
        if edits == SceneEdits::Motion && humanoid::walk::placed_scene() {
            // A part a script moved still holds the place it left: a walker whose region reaches either place stays off its frame
            // path this frame (a touch there ends, and a gather would still see it there).
            for &id in &scene.reframed {
                if humanoid::walk::rider_body(&state, id) { continue; }
                let shapes = &scene.bodies.shapes[scene.bodies.meta[id].shapes.clone()];
                if let Some(bounds) = shapes.iter().map(broad::Bounds::of_collider).reduce(broad::Bounds::join) { scene.placed.push(bounds); }
            }
        }
        scene.edits(engine, &mut state, &setup);
        scene.update_poses(engine, &mut state, &setup);
        if !scene.placed.is_empty() {
            // and the place it went to (a body that moves on from there is an obstacle as any moving body is)
            for &id in &scene.reframed {
                if !scene.bodies.live(id) || humanoid::walk::rider_body(&state, id) { continue; }
                let shapes = &scene.bodies.shapes[scene.bodies.meta[id].shapes.clone()];
                if let Some(bounds) = shapes.iter().map(broad::Bounds::of_collider).reduce(broad::Bounds::join) { scene.placed.push(bounds); }
            }
        }
        scene.resolve_endpoints(engine, &mut state);
        if schedule.count > 0 {
            if !scene.conveyors.items.is_empty() { scene.keep_conveyor_motion(engine, &mut state, &setup); }
            scene.advance(engine, &mut state, &setup, schedule, edits);
            scene.sources.after_frame(&state, &scene.bodies, &scene.broad, schedule);
            scene.sources.end_frame(&mut state);
        }
    }
    scene.reanchored.clear();
    let fallen = (!scene.fallen.parts.is_empty()).then(|| std::mem::take(&mut scene.fallen.parts));
    let spent = (!scene.events.spent.is_empty()).then(|| std::mem::take(&mut scene.events.spent));
    let signals_pending = std::mem::take(&mut scene.events.deferred_touches) || fallen.is_some();
    state.physics = Some(scene);
    if let Some(mut spent) = spent {
        for part in spent.drain(..) { let _ = events::sync_interest(engine, &mut state, part, events::InterestChange::Disconnect); }
        state.physics.as_mut().expect("installed physics state").events.spent = spent;
    }
    if let Some(mut fallen) = fallen {
        drop(state);
        fallen::remove_fallen(engine, &fallen);
        fallen.clear();
        engine.state.borrow_mut().physics.as_mut().expect("installed physics state").fallen.parts = fallen;
    }
    (skipped, signals_pending)
}

#[cfg(test)]
pub(super) fn set_test_clock(engine: &Engine, phase: Option<u8>, count: Option<u8>) {
    let clock = rows::FineClock::new(phase, count);
    let mut state = engine.state.borrow_mut();
    state.sched.set_initial_game_time(f64::from(clock.origin) / 240.0);
    state.physics.as_mut().unwrap().clock = clock;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, RunContext, lua, world::tests::run};

    #[test]
    fn rigid_physics_free_spin_preserves_a_stationary_centre_of_mass() {
        let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Client, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        set_test_clock(&engine, Some(2), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            local p = Instance.new("CornerWedgePart")
            p.Name, p.Size, p.Parent = "Spinning", Vector3.new(1, 1.5, .5), workspace
            p.AssemblyAngularVelocity = Vector3.new(-2, 4, 0)
            assert(p.AssemblyLinearVelocity == Vector3.zero)
            assert(p.Velocity == Vector3.new(.25, .125, -.25))
            local legacy = Instance.new("Part")
            legacy.Name, legacy.Position, legacy.Parent = "Saved", Vector3.new(0, 40, 0), workspace
        "#);
        // Serialized places can contain the deprecated Velocity property without a stored assembly velocity.
        let saved = engine.state.borrow().dom.find_child(engine.world().workspace, b"Saved").unwrap();
        let velocity = engine.reflection.name_id("Velocity").unwrap();
        engine.state.borrow_mut().dom.exchange(saved, velocity, crate::world::frame::vector_value(Vec3::X * 5.0));
        crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            assert(workspace.Spinning.AssemblyLinearVelocity.Magnitude < 1e-6, tostring(workspace.Spinning.AssemblyLinearVelocity))
            assert(workspace.Saved.AssemblyLinearVelocity == Vector3.xAxis * 5)
        "#);
    }

    #[test]
    fn mobile_cargo_cadence_checks_relative_approach_and_support_footprint() {
        let world = InstanceId { index: 0, generation: 1 };
        let mut bodies = Bodies::default();
        let mut make_box = |index, half, pos| {
            let part = InstanceId { index, generation: 1 };
            let body = bodies.add(world, &[part], gravity::Body { mass: 8.0, centre: pos, inertia: Mat3::IDENTITY }, false);
            Collider { body, part, serial: index, entered: 0, shape: Shape::Box { half }, floor_geometry: body::FloorGeometry::Collider, local: Pose::IDENTITY, from_body: Pose::IDENTITY,
                pose: Pose { pos, rot: Mat3::IDENTITY }, part_index: 0, centre: Vec3::ZERO, half, group: 0, mask: 0,
                collidable: true, can_touch: true, interested: false, deferred_mesh: false, material: Material::from_properties([0.0; 6]) }
        };
        let mut base = make_box(1, Vec3::new(2.5, 0.3, 2.5), Vec3::ZERO);
        let mut cargo = make_box(2, Vec3::splat(0.9), Vec3::new(0.1, 1.22, 0.0));
        let supported = |b: &Bodies, c: &Collider, p: &Collider| on_mobile_support(b, c, p, Vec3::NEG_Y, Vec3::NEG_Y * 196.2);
        bodies.velocity.linear[base.body] = Vec3::Y * 90.0;
        bodies.velocity.linear[cargo.body] = Vec3::Y * 90.0;
        assert!(supported(&bodies, &cargo, &base));
        assert!(!supported(&bodies, &base, &cargo));
        base.pose.rot = Mat3::from_rotation_z(1.54_f32.to_radians());
        bodies.velocity.spin[base.body] = Vec3::Z * 0.24;
        assert!(supported(&bodies, &cargo, &base));
        bodies.velocity.linear[cargo.body] = Vec3::ZERO;
        assert!(!supported(&bodies, &cargo, &base));
        bodies.velocity.linear[cargo.body] = bodies.velocity.linear[base.body];
        cargo.pose.pos.y += 0.5;
        assert!(!supported(&bodies, &cargo, &base));
        cargo.pose.pos = Vec3::new(1.61, 1.22, 0.0);
        assert!(!supported(&bodies, &cargo, &base));
        cargo.pose.pos = Vec3::new(0.1, 1.22, 0.0);
        base.pose.rot = Mat3::from_rotation_z(0.5);
        assert!(!supported(&bodies, &cargo, &base));
    }


    #[test]
    fn hidden_articulated_ends_keep_separate_mobile_bodies() {
        let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        run(&vm, &engine, r#"
            game:GetService("Players").CharacterAutoLoads = false
            workspace.Gravity = 0
            local function endpoint(name, x, fixed)
                local part = Instance.new("Part")
                part.Name, part.Size, part.Anchored = name, Vector3.one, fixed
                part.CFrame = CFrame.new(x, 100, 0)
                part.CanCollide, part.CanTouch, part.CanQuery = false, false, false
                part.Parent = workspace
                return Instance.new("Attachment", part)
            end
            local a = endpoint("Anchor", 0, true)
            local p = endpoint("HingeEnd", 0, false)
            local b = endpoint("RopeEnd", 5, false)
            local hinge = Instance.new("HingeConstraint")
            hinge.Attachment0, hinge.Attachment1, hinge.Parent = a, p, a.Parent
            local rope = Instance.new("RopeConstraint")
            rope.Length = 40
            rope.Attachment0, rope.Attachment1, rope.Parent = p, b, b.Parent
            p.Parent.AssemblyAngularVelocity = 3 * Vector3.xAxis
            b.Parent.AssemblyLinearVelocity = 6 * Vector3.xAxis
        "#);
        let advance = || crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        for _ in 0..3 { advance(); }
        let world = engine.world().workspace;
        let part = |name: &[u8]| engine.state.borrow().dom.find_child(world, name).unwrap();
        let (anchor, hinge, rope) = (part(b"Anchor"), part(b"HingeEnd"), part(b"RopeEnd"));
        {
            let state = engine.state.borrow();
            let bodies = &state.physics.as_ref().unwrap().bodies;
            assert!(bodies.find(anchor).is_none());
            let hinge_body = bodies.find(hinge).unwrap();
            let rope_body = bodies.find(rope).unwrap();
            assert_ne!(hinge_body, rope_body);
            for (id, root) in [(hinge_body, hinge), (rope_body, rope)] {
                assert_eq!(bodies.meta[id].root, root);
                assert!(bodies.inv_mass[id] > 0.0);
                assert!(bodies.meta[id].shapes.is_empty());
            }
        }
        run(&vm, &engine, r#"
            assert(workspace.HingeEnd.AssemblyRootPart == workspace.HingeEnd)
            assert(workspace.RopeEnd.AssemblyRootPart == workspace.RopeEnd)
            assert(workspace.HingeEnd.AssemblyAngularVelocity.X > 2.9)
            assert(workspace.RopeEnd.Position.X > 5.2)
            workspace.RopeEnd.Anchored = true
        "#);
        advance();
        assert!(engine.state.borrow().physics.as_ref().unwrap().bodies.find(rope).is_none());
        run(&vm, &engine, "workspace.RopeEnd.Anchored = false");
        advance();
        assert!(engine.state.borrow().physics.as_ref().unwrap().bodies.find(rope).is_some());
    }

    #[test]
    fn rigid_physics_visual_parts_skip_edits_and_enter_when_any_physics_flag_turns_on() {
        struct Observer;
        impl rows::Source for Observer {
            fn active(&self) -> bool { false }
            fn emit(&mut self, _: &rows::Step<'_>, _: &mut Vec<rows::Row>) {}
        }
        let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        rows::register(&engine, Observer);
        engine.state.borrow_mut().physics.as_mut().unwrap().timings = Some(Vec::new());
        let harness = include_str!("../../../tests/data/physics-visual-parts.luau");
        run(&vm, &engine, &format!("(function()\n{harness}\nend)()()"));
        let advance = || crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        for _ in 0..19 { advance(); }
        let folder = engine.state.borrow().dom.find_child(engine.world().workspace, b"PhysicsVisuals").unwrap();
        {
            let state = engine.state.borrow();
            let scene = state.physics.as_ref().unwrap();
            let children = &state.dom.at(folder).children;
            assert_eq!(children.iter().count(), 1_000);
            assert!(children.iter().all(|&part| scene.bodies.find(part).is_none()));
            for body in &scene.bodies.meta {
                assert!(scene.bodies.parts[body.parts.clone()].iter().all(|&part| state.dom.at(part).parent != Some(folder)));
                assert!(scene.bodies.shapes[body.shapes.clone()].iter().all(|piece| state.dom.at(piece.part).parent != Some(folder)));
            }
            let samples = scene.timings.as_ref().unwrap();
            assert!(samples[1..].iter().all(|s| s.skipped), "a visual edit scheduled a physics step");
        }
        let present = |name: &str| {
            let state = engine.state.borrow();
            let part = state.dom.find_child(folder, name.as_bytes()).unwrap();
            state.physics.as_ref().unwrap().bodies.find(part).is_some()
        };
        for name in ["Probe", "VisualLimb"] {
            for flag in ["CanQuery", "CanTouch", "CanCollide"] {
                run(&vm, &engine, &format!("workspace.PhysicsVisuals.{name}.{flag} = true"));
                advance();
                assert!(present(name), "enabling {name}.{flag} did not register the part");
                assert!(!present("VisualRoot"));
                {
                    let state = engine.state.borrow();
                    let b = &state.physics.as_ref().unwrap().bodies;
                    let part = state.dom.find_child(folder, name.as_bytes()).unwrap();
                    let body = &b.meta[b.find(part).unwrap()];
                    assert!(body.anchored);
                    assert_eq!(body.shapes.len(), usize::from(flag == "CanCollide"));
                    if name == "VisualLimb" {
                        assert_eq!(body.root, state.dom.find_child(folder, b"VisualRoot").unwrap());
                    }
                }
                run(&vm, &engine, &format!("workspace.PhysicsVisuals.{name}.{flag} = false"));
                advance();
                assert!(!present(name), "disabling {name}.{flag} kept the visual part");
            }
        }
        run(&vm, &engine, "workspace.PhysicsVisuals.Probe.CanQuery = true");
        advance();
        run(&vm, &engine, r#"
            local probe = workspace.PhysicsVisuals.Probe
            local limb = Instance.new("Part")
            limb.Name = "Decoration"
            limb.CanCollide, limb.CanTouch, limb.CanQuery = false, false, false
            local joint = Instance.new("Motor6D")
            joint.Part0, joint.Part1, joint.Parent = probe, limb, limb
            limb.Parent = probe
        "#);
        advance();
        let skipped = || engine.state.borrow().physics.as_ref().unwrap().timings.as_ref().unwrap().last().unwrap().skipped;
        assert!(skipped(), "adding a visual limb rebuilt its participating anchor");
        run(&vm, &engine, "workspace.PhysicsVisuals.Probe.Decoration:Destroy()");
        advance();
        assert!(skipped(), "removing a visual limb rebuilt its participating anchor");
        run(&vm, &engine, "workspace.PhysicsVisuals.Probe.CanQuery = false");
        advance();
        run(&vm, &engine, "workspace.Gravity = 24; workspace.PhysicsVisuals.Probe.Anchored = false");
        advance();
        assert!(present("Probe"), "a free visual part still owns its flight");
        run(&vm, &engine, "assert(workspace.PhysicsVisuals.Probe.AssemblyLinearVelocity.Y < 0)");

        run(&vm, &engine, r#"
            local r = workspace.PhysicsVisuals.VisualRoot
            r.RootPriority = 127
            r.CanQuery = true
            r.Anchored = false
            workspace.Gravity = 0
        "#);
        advance();
        assert!(present("VisualRoot") && !present("VisualLimb"));
        run(&vm, &engine, r#"
            local r, l = workspace.PhysicsVisuals.VisualRoot, workspace.PhysicsVisuals.VisualLimb
            assert(l.AssemblyRootPart == r)
            l:ApplyImpulse(Vector3.new(12 * r.AssemblyMass, 0, 0))
        "#);
        advance();
        run(&vm, &engine, r#"
            local r, l = workspace.PhysicsVisuals.VisualRoot, workspace.PhysicsVisuals.VisualLimb
            assert(math.abs(r.AssemblyLinearVelocity.X - 12) < 0.0001)
            assert(math.abs(l.AssemblyLinearVelocity.X - 12) < 0.0001)
            assert(workspace:GetNumAwakeParts() == 3)
            assert((r.Position - l.Position).Magnitude < 0.0001)
            r.Motor6D.Enabled = false
        "#);
        advance();
        assert!(present("VisualLimb"), "a detached visual owns its free flight");
    }

    #[test]
    fn a_saved_place_turns_on_fluid_forces_with_its_air() {
        // Workspace.FluidForces has no script access: only the place sets it (the scored fluid-forces scenes run so).
        let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        let saved = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/physics-fluid.rbxlx");
        crate::project::load_snapshot(&engine, &saved, engine.world().game).unwrap();
        run(&vm, &engine, r#"
            assert(math.abs(workspace.AirDensity - 0.0024) < 1e-9, tostring(workspace.AirDensity))
            assert(workspace.GlobalWind == Vector3.new(0, 0, 3), tostring(workspace.GlobalWind))
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = "Plate", Vector3.new(4, 0.2, 4), Vector3.new(0, 100, 0)
            p.CustomPhysicalProperties = PhysicalProperties.new(0.1, 0.3, 0.5, 1, 1)
            p.Parent = workspace
            p.AssemblyLinearVelocity = Vector3.new(40, 0, 0)
        "#);
        for _ in 0..3 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        // A 4x0.2x4 plate of density 0.1 flat at 40 studs/s: edge drag slows it, the wind pushes it along z.
        run(&vm, &engine, r#"
            local v = workspace.Plate.AssemblyLinearVelocity
            assert(v.X < 39.99 and v.X > 30, tostring(v))
            assert(v.Z > 0, tostring(v))
        "#);
    }

    #[test]
    fn rigid_physics_replays_each_measured_birth_phase_on_independent_free_cubes() {
        assert_eq!(birth_ticks("0"), Some(0));
        assert_eq!(birth_ticks("3"), Some(3));
        assert_eq!(birth_ticks("8"), None);
        for (ticks, fixed, y) in [(0, false, 0.0), (1, false, -0.00166667), (2, false, -0.005), (3, false, -0.01), (4, false, -0.01666667), (5, false, -0.035), (6, false, -0.045), (7, false, -0.05666667), (7, true, -0.01666667)] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            if fixed {
                let saved = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/physics-fixed.rbxlx");
                crate::project::load_snapshot(&engine, &saved, engine.world().game).unwrap();
            }
            let effective = if fixed { 4 } else { ticks };
            set_test_clock(&engine, None, Some(ticks));
            {
                let state = engine.state.borrow();
                let clock = state.physics.as_ref().unwrap().clock_summary(&state, engine.world().workspace);
                assert_eq!(clock["birthTicks"], effective);
                assert_eq!(clock["source"], if fixed { "fixed" } else { "override" });
            }
            run(&vm, &engine, r#"
                workspace.Gravity = 96
                for i, collidable in {true,false} do
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.Position, p.CanCollide = "Cube"..i, Vector3.one, Vector3.new(10*i,0,0), collidable
                    p.Parent = workspace
                end
            "#);
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let vy = -0.4 * f64::from(effective);
            run(&vm, &engine, &format!(r#"
                for _,p in {{workspace.Cube1,workspace.Cube2}} do
                    assert(math.abs(p.Position.Y - ({y})) < 1e-6, tostring(p.Position.Y))
                    assert(math.abs(p.AssemblyLinearVelocity.Y - ({vy})) < 2e-6)
                end
            "#));
            let first_slots = engine.state.borrow().physics.as_ref().unwrap().clock.first_slots;
            assert_eq!(first_slots, Some(if fixed { 4 } else { usize::from(ticks.min(4)) }));
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let after_two = if fixed || effective <= 4 { -3.2 } else { vy - 1.6 };
            run(&vm, &engine, &format!("assert(math.abs(workspace.Cube1.AssemblyLinearVelocity.Y - ({after_two})) < 2e-6)"));
        }
    }

    #[test]
    fn driven_speed_crossings_use_the_new_velocity_before_the_next_row() {
        use std::cell::RefCell;
        struct Force {
            part: InstanceId,
            acceleration: f32,
            starts: Rc<RefCell<Vec<usize>>>,
        }
        impl rows::Source for Force {
            fn active(&self) -> bool { true }
            fn connections(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Connection>) {
                let body = step.body(self.part).unwrap();
                out.push(rows::Connection { owner: self.part, bodies: [body; 2] });
            }
            fn emit(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Row>) {
                let body = step.body(self.part).unwrap();
                let cadence = step.cadence(body);
                if !cadence.first_slice { return; }
                self.starts.borrow_mut().push((240.0 * cadence.dt).round() as usize);
                let mass_dt = cadence.dt / step.inverse_mass(body);
                for (axis, acceleration) in [(Vec3::Y, self.acceleration), (Vec3::X, 1.0)] {
                    let impulse = acceleration * mass_dt;
                    out.push(rows::Row::single(body, rows::Jacobian { linear: axis, angular: Vec3::ZERO }, 0.0, [impulse; 2]));
                }
            }
        }

        // A transverse unit acceleration independently identifies time by velocity and
        // travel by position. The r3 half step overlaps two ticks of the preceding drift.
        for (residue, ball, acceleration, starts, travel) in [
            (0, false, 4000.0 / 0.7, &[1,1,1,1][..], 10),
            (1, false, 4000.0 / 0.7, &[1,1,1,2][..], 16),
            (2, false, 4000.0 / 0.7, &[1,1,4][..], 27),
            (3, false, 4000.0 / 0.7, &[1,4,2][..], 25),
            (1, false, 2674.0 / 0.7, &[1,1,1,4][..], 34),
            (1, false, 2688.0 / 0.7, &[1,1,1,2][..], 16),
            (0, true, 363.7827 * 240.0, &[1,1,1,1][..], 10),
            (3, true, 363.7827 * 240.0, &[1,1,1,1][..], 10),
        ] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, &format!(r#"
                workspace.Gravity = 0
                local p = Instance.new("Part")
                p.Name, p.Size, p.CanCollide = "Driven", Vector3.one * {}, false
                p.Shape = Enum.PartType.{}
                p.Parent = workspace
            "#, if ball { 0.5 } else { 1.0 }, if ball { "Ball" } else { "Block" }));
            let part = engine.state.borrow().dom.find_child(engine.world().workspace, b"Driven").unwrap();
            let sampled = Rc::new(RefCell::new(Vec::new()));
            rows::register(&engine, Force { part, acceleration, starts: sampled.clone() });
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            assert_eq!(sampled.borrow().as_slice(), starts, "residue {residue}, acceleration {acceleration}");
            let ticks: usize = starts.iter().sum();
            run(&vm, &engine, &format!(r#"
                local p = workspace.Driven
                assert(math.abs(240 * p.AssemblyLinearVelocity.X - {ticks}) < 0.0001)
                assert(math.abs(240^2 * p.Position.X - {travel}) < 0.0001, tostring(p.Position.X))
            "#));
            if ball {
                sampled.borrow_mut().clear();
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                assert_eq!(sampled.borrow().as_slice(), &[1,1,1,1]);
            }
        }
    }

    #[test]
    fn touching_mobile_bodies_keep_the_world_birth_phase() {
        use std::cell::RefCell;
        struct Thrust {
            parts: [InstanceId; 2],
            starts: Rc<RefCell<Vec<usize>>>,
        }
        impl rows::Source for Thrust {
            fn active(&self) -> bool { true }
            fn emit(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Row>) {
                let [a, b] = self.parts.map(|part| step.body(part).unwrap());
                let driven = step.cadence(a);
                let passive = step.cadence(b);
                assert_eq!((driven.first_slice, driven.dt), (passive.first_slice, passive.dt));
                if driven.first_slice {
                    self.starts.borrow_mut().push((driven.dt * 240.0).round() as usize);
                    let impulse = 16.0 * driven.dt;
                    out.push(rows::Row::single(a, rows::Jacobian { linear: Vec3::X, angular: Vec3::ZERO }, 0.0, [impulse; 2]));
                }
            }
        }

        // Two equal mobile cubes share a face. Internal contact impulses cancel in their
        // summed velocity and displacement. Both measurements identify the native schedule.
        for (residue, starts, ticks, travel) in [(1, &[1,1,1,4][..], 7, 34), (2, &[1,1,4][..], 6, 27)] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 0
                for i, name in {"Driven", "Passive"} do
                    local part = Instance.new("Part")
                    part.Name, part.Size, part.Position = name, Vector3.one, Vector3.new(i - 1, 0, 0)
                    part.Parent = workspace
                end
            "#);
            let parts = [b"Driven".as_slice(), b"Passive".as_slice()].map(|name| engine.state.borrow().dom.find_child(engine.world().workspace, name).unwrap());
            let sampled = Rc::new(RefCell::new(Vec::new()));
            rows::register(&engine, Thrust { parts, starts: sampled.clone() });
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            assert_eq!(sampled.borrow().as_slice(), starts);
            run(&vm, &engine, &format!(r#"
                local a, b = workspace.Driven, workspace.Passive
                local perTick = 16 / a.AssemblyMass / 240
                assert(b.AssemblyLinearVelocity.X > 0, "the push reached the other cube")
                local ticks = (a.AssemblyLinearVelocity.X + b.AssemblyLinearVelocity.X) / perTick
                local travel = (a.Position.X + b.Position.X - 1) * 240 / perTick
                assert(math.abs(ticks - {ticks}) < 0.001, tostring(ticks))
                assert(math.abs(travel - {travel}) < 0.001, tostring(travel))
            "#));
        }
    }

    #[test]
    fn rigid_physics_spring_and_free_body_join_their_own_grid_from_one_world_phase() {
        use std::cell::RefCell;
        struct Spring(InstanceId, InstanceId, Rc<RefCell<Vec<usize>>>);
        impl rows::Source for Spring {
            fn active(&self) -> bool { true }
            fn connections(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Connection>) {
                let body = step.body(self.1).unwrap();
                out.push(rows::Connection { owner: self.0, bodies: [body; 2] });
            }
            fn emit(&mut self, step: &rows::Step<'_>, _: &mut Vec<rows::Row>) {
                let cadence = step.cadence(step.body(self.1).unwrap());
                if cadence.first_slice { self.2.borrow_mut().push((240.0 * cadence.dt).round() as usize); }
            }
        }
        for (residue, slots, free_ticks, starts) in [(2, 4, 6, &[1,1,2][..]), (1, 3, 3, &[1,2][..])] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 96
                for i, name in {"Free", "Load"} do
                    local part = Instance.new("Part")
                    part.Name, part.CanCollide, part.Position = name, false, Vector3.new(10*i,100,0)
                    part.Parent = workspace
                end
                Instance.new("SpringConstraint", workspace).Name = "Spring"
            "#);
            let find = |name| engine.state.borrow().dom.find_child(engine.world().workspace, name).unwrap();
            let sampled = Rc::new(RefCell::new(Vec::new()));
            rows::register(&engine, Spring(find(b"Spring"), find(b"Load"), sampled.clone()));
            crate::scheduler::step(&vm, &engine, Some(f64::from(slots) / 240.0)).unwrap();
            assert_eq!(sampled.borrow().as_slice(), starts);
            run(&vm, &engine, &format!("assert(math.abs(workspace.Free.AssemblyLinearVelocity.Y + {}) < 1e-5)", 0.4 * f64::from(free_ticks)));
        }
    }

    #[test]
    fn rigid_physics_glider_birth_integrates_each_fine_step_and_catches_up_at_second_post() {
        for first_ticks in [3, 4] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            set_test_clock(&engine, Some(0), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 19.62
                local root = Instance.new("Part")
                root.Name, root.Size, root.CanCollide, root.Position = "Glider", Vector3.new(2,1,1), false, Vector3.new(0,17,0)
                root.Parent = workspace
                local wing = Instance.new("Part")
                wing.Size, wing.CanCollide, wing.Position, wing.Parent = Vector3.one, false, Vector3.new(0,17,2), workspace
                local weld = Instance.new("WeldConstraint")
                weld.Part0, weld.Part1, weld.Parent = root, wing, root
                root.AssemblyLinearVelocity = Vector3.new(31,0,0)
            "#);
            let first_dt = f64::from(first_ticks) / 240.0;
            crate::scheduler::step(&vm, &engine, Some(first_dt)).unwrap();
            let first_y = 17.0 - 19.62 / (240.0 * 240.0) * f64::from(first_ticks * (first_ticks + 1) / 2);
            run(&vm, &engine, &format!(r#"
                local p = workspace.Glider
                assert(math.abs(p.Position.Y - {first_y}) < 3e-6, tostring(p.Position.Y))
                assert(math.abs(p.Position.X - 31 * {first_dt}) < 1e-6)
                assert(math.abs(p.AssemblyLinearVelocity.Y + 19.62 * {first_dt}) < 1e-6)
            "#));
            crate::scheduler::step(&vm, &engine, Some(f64::from(8 - first_ticks) / 240.0)).unwrap();
            run(&vm, &engine, r#"
                local p = workspace.Glider
                assert(math.abs(p.Position.Y - (17 - 19.62 * 42 / (240 * 240))) < 3e-6, tostring(p.Position.Y))
                assert(math.abs(p.AssemblyLinearVelocity.Y + 19.62 / 30) < 1e-6)
            "#);
            let state = engine.state.borrow();
            let clock = &state.physics.as_ref().unwrap().clock;
            assert_eq!(clock.first_slots, Some(first_ticks as usize));
            assert_eq!(clock.next, 8);
        }
    }

    #[test]
    fn rigid_physics_new_bodies_share_the_dgt_phase_across_simulation_callbacks() {
        for (residue, ticks) in [(0, 4), (3, 5)] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, &format!(r#"
                workspace.Gravity = 96
                local rs = game:GetService("RunService")
                for i, name in {{"PreSimulation","PostSimulation","Heartbeat"}} do
                    rs[name]:Once(function()
                        local p = Instance.new("Part")
                        p.Name, p.Size, p.CanCollide, p.Position = name, Vector3.one, false, Vector3.new(i*10,0,0)
                        p:SetAttribute("birthResidue", math.round(240 * workspace.DistributedGameTime) % 4)
                        p.Parent = workspace
                    end)
                end
                assert(math.round(240 * workspace.DistributedGameTime) % 4 == {residue})
            "#));
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let speed = 0.4 * f64::from(ticks);
            run(&vm, &engine, &format!(r#"
                for _,p in {{workspace.PreSimulation, workspace.PostSimulation, workspace.Heartbeat}} do
                    assert(p:GetAttribute("birthResidue") == {residue})
                end
                assert(math.abs(workspace.PreSimulation.AssemblyLinearVelocity.Y + {speed}) < 1e-6)
                assert(workspace.PostSimulation.Position.Y == 0 and workspace.Heartbeat.Position.Y == 0)
            "#));
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &format!(r#"
                for _,p in {{workspace.PostSimulation, workspace.Heartbeat}} do
                    assert(math.abs(p.AssemblyLinearVelocity.Y + {speed}) < 1e-6)
                end
                assert(math.abs(workspace.PreSimulation.AssemblyLinearVelocity.Y + {speed} + 1.6) < 2e-6)
            "#));
        }
    }

    #[test]
    fn rigid_physics_fast_torsion_retains_its_fine_rate_through_reversals() {
        let world = InstanceId { index: 0, generation: 1 };
        let part = InstanceId { index: 1, generation: 1 };
        let mut bodies = Bodies::default();
        let body = gravity::Body { mass: 8.0, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(16.0 / 3.0)) };
        let id = bodies.add(world, &[part], body, false);
        let m = &mut bodies.meta[id];
        m.min_edge = 2.0;
        m.radius = Vec3::ONE.length();
        m.rate_change = Some(rows::RateChange { tick: 3, before: 1 });
        let measured = [1.1583023_f32, 69.99034, -225.7695, 399.42487, -314.99905, 27.23149,
            277.87518, -403.2804, 268.15656, 40.017807, -322.08682, 395.92395, -214.02597,
            -105.92612, 357.20187, -377.59613, 154.13626, 168.66774];
        for (i, &spin) in measured.iter().enumerate() {
            let first = (i + 1) * 4;
            m.stride = angular_stride(m, spin * spin, true, first);
            let clock = m.clock();
            let starts: Vec<_> = (first..first + 4).filter_map(|tick| clock.starting(tick)).collect();
            let expected: &[usize] = match i { 0 | 1 => &[4], 17 => &[1, 1, 1, 4], _ => &[1, 1, 1, 1] };
            assert_eq!(starts, expected, "Studio interval ending at f{}", i + 2);
        }
    }

    #[test]
    fn rigid_physics_two_resting_layers_skip_all_two_hundred_measured_steps() {
        let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        engine.state.borrow_mut().physics.as_mut().unwrap().timings = Some(Vec::with_capacity(660));
        let prelude = include_str!("../../../tools/physics/prelude.luau");
        let scene = include_str!("../../../tools/physics/scenarios/perf/pile-1000-resting.luau");
        run(&vm, &engine, &format!("local PH = (function()\n{prelude}\nend)()(650, false, function() end, 451)\n{scene}"));
        let state = engine.state.borrow();
        let physics = state.physics.as_ref().unwrap();
        let samples = physics.timings.as_ref().unwrap();
        assert_eq!(physics.awake_parts, 0);
        assert!(samples.len() >= 650);
        assert!(samples[samples.len() - 200..].iter().all(|sample| sample.skipped));
    }

    /// Anchored MeshParts start as 1 deferred placeholder collider when `R_ENGINE_PHYSICS_LAZY_MESH_COLLIDERS`
    /// is on, stay unexpanded when untouched, and lazily expand into exact hulls on first broadphase
    /// overlap to produce bit-identical poses and velocities to eager hull construction.
    #[test]
    fn lazy_anchored_mesh_colliders_match_eager_bit_for_bit() {
        let simulate = |lazy: bool| -> (usize, usize, Vec<[u32; 6]>) {
            let job = crate::env_track::Job::new([(
                "R_ENGINE_PHYSICS_LAZY_MESH_COLLIDERS",
                Some(if lazy { "1" } else { "0" }),
            )])
            .unwrap();
            let _entered = crate::env_track::enter(Some(job));
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            run(&vm, &engine, r#"
                local asset = game:GetService("AssetService")
                local edit = asset:CreateEditableMesh()
                local v0 = edit:AddVertex(Vector3.new(-4, -1, -4))
                local v1 = edit:AddVertex(Vector3.new( 4, -1, -4))
                local v2 = edit:AddVertex(Vector3.new( 4, -1,  4))
                local v3 = edit:AddVertex(Vector3.new(-4, -1,  4))
                local v4 = edit:AddVertex(Vector3.new( 0,  2,  0))
                edit:AddTriangle(v0, v1, v2)
                edit:AddTriangle(v0, v2, v3)
                edit:AddTriangle(v0, v1, v4)
                edit:AddTriangle(v1, v2, v4)
                edit:AddTriangle(v2, v3, v4)
                edit:AddTriangle(v3, v0, v4)
                local near = asset:CreateMeshPartAsync(Content.fromObject(edit), { CollisionFidelity = Enum.CollisionFidelity.PreciseConvexDecomposition })
                near.Name, near.Anchored, near.Size, near.CFrame, near.Parent = "NearMesh", true, Vector3.new(8, 3, 8), CFrame.new(0, 0, 0), workspace
                local far = asset:CreateMeshPartAsync(Content.fromObject(edit), { CollisionFidelity = Enum.CollisionFidelity.PreciseConvexDecomposition })
                far.Name, far.Anchored, far.Size, far.CFrame, far.Parent = "FarMesh", true, Vector3.new(8, 3, 8), CFrame.new(500, 0, 0), workspace
                local ball = Instance.new("Part")
                ball.Name, ball.Shape, ball.Size, ball.CFrame, ball.Parent = "Ball", Enum.PartType.Ball, Vector3.new(2, 2, 2), CFrame.new(0.8, 6, 0.4), workspace
            "#);
            let mut trace = Vec::new();
            let mut deferred_after_step0 = 0;
            let ball = {
                let state = engine.state.borrow();
                let ws = engine.world().workspace;
                state.dom.at(ws).children.iter().copied()
                    .find(|&id| state.dom.at(id).name.as_bytes() == b"Ball")
                    .expect("Ball in workspace")
            };
            let cframe_name = engine.reflection.name_id("CFrame").unwrap();
            let vel_name = engine.reflection.name_id("AssemblyLinearVelocity").unwrap();
            for step in 0..45 {
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let state = engine.state.borrow();
                if step == 0 {
                    deferred_after_step0 = state.physics.as_ref().unwrap().bodies.deferred_count;
                }
                let pos = crate::world::frame::affine_of(state.dom.raw_get(ball, cframe_name)).translation;
                let vel = state.dom.raw_get(ball, vel_name).and_then(crate::world::frame::vector_of).unwrap_or(Vec3::ZERO);
                trace.push([
                    pos.x.to_bits(), pos.y.to_bits(), pos.z.to_bits(),
                    vel.x.to_bits(), vel.y.to_bits(), vel.z.to_bits(),
                ]);
            }
            let deferred_after_hit = engine.state.borrow().physics.as_ref().unwrap().bodies.deferred_count;
            (deferred_after_step0, deferred_after_hit, trace)
        };
        let (eager_0, eager_end, eager_trace) = simulate(false);
        let (lazy_0, lazy_end, lazy_trace) = simulate(true);
        assert_eq!((eager_0, eager_end), (0, 0), "eager mode never defers");
        assert_eq!(lazy_0, 2, "both anchored meshes start deferred before ball reaches near mesh");
        assert_eq!(lazy_end, 1, "near mesh expands on contact while far mesh stays deferred");
        assert_eq!(lazy_trace, eager_trace, "lazy mesh expansion must match eager physics bit-for-bit");
    }
}

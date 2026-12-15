use std::{cell::RefCell, rc::{Rc, Weak}};
use glam::{Affine3A, Mat3};
use rustc_hash::{FxHashMap, FxHashSet};
use crate::{Engine, InstanceId, State, reflection::{ClassId, NameId}, value::Value, world::{self, frame, joints}};
use super::super::{collide::Pose, rows::{self, BodyChange, BodyChangeKind, BodyId, Connection, Row, Source, Step}};
use super::{Alignment, Inputs, Keys, Pair, Rows, Warm, distance::{DistanceKind, DistanceJoint}, ball_socket::BallSocket, cylindrical::Cylindrical, hinge::Hinge,
    prismatic::Prismatic, universal::Universal};
use super::animation::{Animation, animcon_phys};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Hinge,
    Socket,
    Slider,
    Cylinder,
    Universal,
    Distance(DistanceKind),
    /// A non-kinematic AnimationConstraint (R_ENGINE_ANIMCON_PHYS), registered apart from `CLASSES`: it has no coordinate
    /// getters, debug-force methods or Active getter of its own here, and carries no Massless part's mass.
    Animation,
    /// A Rotate (a legacy JointInstance; `R_ENGINE_ROTATE_HINGE`), registered apart from `CLASSES`: a free hinge
    /// between Part0 * C0 and Part1 * C1 about their Z axis, its Active this registry's as a HingeConstraint's (Studio 0.747 and
    /// 0.749: false until physics has taken it, then true while it holds two assemblies; legacy-joints/rotate-hand-hung).
    Rotate,
    /// A RotateP or RotateV, registered as a Rotate is: its hinge also holds the two parts' turn about the axis (a motor at zero
    /// speed with no torque limit). Studio 0.747 and 0.749 stop a hung RotateP's and RotateV's spin about the axis and keep a
    /// sideways arm out (make-joints-surfaces' motor cases, pairs-drop); their torque and BaseAngle were not measured. A Motor or
    /// SteppingMotor face's SurfaceInput (Constant or Sin, ParamA, ParamB) is not modelled: a RotateV whose face would spin it in
    /// Studio is held at zero speed here.
    DrivenRotate,
}

pub(super) const CLASSES: &[(&str, Kind)] = &[("HingeConstraint", Kind::Hinge), ("BallSocketConstraint", Kind::Socket),
    ("PrismaticConstraint", Kind::Slider), ("CylindricalConstraint", Kind::Cylinder), ("UniversalConstraint", Kind::Universal),
    ("RodConstraint", Kind::Distance(DistanceKind::Rod)), ("RopeConstraint", Kind::Distance(DistanceKind::Rope)),
    ("SpringConstraint", Kind::Distance(DistanceKind::Spring)), ("TorsionSpringConstraint", Kind::Distance(DistanceKind::Torsion)),
    ("PlaneConstraint", Kind::Distance(DistanceKind::Plane))];

#[derive(Clone, Copy, PartialEq)]
enum Settings {
    Hinge(Hinge),
    Socket(BallSocket),
    Slider(Prismatic),
    Cylinder(Cylindrical),
    Universal(Universal),
    Distance(DistanceJoint),
    Animation(Animation),
}

impl Kind {
    /// None for a kinematic AnimationConstraint, which world/joints.rs holds as a rigid joint.
    fn read(self, input: &Inputs<'_>) -> Option<Settings> {
        Some(match self {
            Self::Hinge => Settings::Hinge(Hinge::read(input)),
            Self::Socket => Settings::Socket(BallSocket::read(input)),
            Self::Slider => Settings::Slider(Prismatic::read(input)),
            Self::Cylinder => Settings::Cylinder(Cylindrical::read(input)),
            Self::Universal => Settings::Universal(Universal::read(input)),
            Self::Distance(kind) => Settings::Distance(kind.read(input)),
            Self::Animation => Settings::Animation(Animation::read(input)?),
            Self::Rotate => Settings::Hinge(Hinge::free()),
            Self::DrivenRotate => Settings::Hinge(Hinge::held()),
        })
    }
}

#[derive(Clone, Copy)]
struct End {
    attachment: InstanceId,
    part: InstanceId,
    local: Pose,
}

impl PartialEq for End {
    fn eq(&self, other: &Self) -> bool {
        self.attachment == other.attachment && self.part == other.part && self.local.pos == other.local.pos && self.local.rot == other.local.rot
    }
}

pub(super) fn pose(frame: Affine3A) -> Pose { Pose { pos: frame.translation.into(), rot: Mat3::from(frame.matrix3) } }

fn attachment_part(state: &State, engine: &Engine, attachment: InstanceId) -> Option<InstanceId> {
    let mut parent = state.dom.parent_of(attachment)?;
    loop {
        let class = state.dom.at(parent).class;
        if engine.reflection.is_a(class, "BasePart") { return Some(parent); }
        if engine.reflection.is_a(class, "WorldRoot") { return None; }
        parent = state.dom.parent_of(parent)?;
    }
}

impl Keys {
    pub fn attachments(&self, state: &State, joint: InstanceId) -> Option<[InstanceId; 2]> {
        let find = |name| match state.dom.raw_get(joint, name) {
            Some(Value::Instance(id)) if state.dom.get(*id).is_some() => Some(*id),
            _ => None,
        };
        Some([find(self.ends[0])?, find(self.ends[1])?])
    }

    /// A Rotate's ends: its two parts while it is active (world/joints.rs `rotate_parts`: Enabled, in their world or in
    /// JointsService), at C0 and C1 turned so that the hinge's axis, a HingeConstraint attachment's X, is the joint frame's Z,
    /// the axis a legacy Motor turns about.
    fn rotate_ends(&self, state: &State, engine: &Engine, joint: InstanceId) -> Option<[End; 2]> {
        let parts = joints::rotate_parts(state, &engine.reflection, joint)?;
        let world = joints::world_root(state, &engine.reflection, parts[0])?;
        if !state.dom.is_descendant_of(world, engine.world().game) { return None; }
        let turn = Mat3::from_cols(glam::Vec3::Z, glam::Vec3::Y, -glam::Vec3::X);
        let end = |part, frame| {
            let local = pose(frame::affine_of(state.dom.raw_get(joint, frame)));
            End { attachment: joint, part, local: Pose { pos: local.pos, rot: local.rot * turn } }
        };
        Some([end(parts[0], self.rotate[2]), end(parts[1], self.rotate[3])])
    }

    fn endpoints(&self, state: &State, engine: &Engine, joint: InstanceId) -> Option<[End; 2]> {
        if state.dom.boolean(joint, self.enabled) == Some(false) { return None; }
        let world = joints::world_root(state, &engine.reflection, joint)?;
        if !state.dom.is_descendant_of(world, engine.world().game) { return None; }
        let endpoint = |attachment| {
            let part = attachment_part(state, engine, attachment)?;
            if joints::world_root(state, &engine.reflection, part) != Some(world) { return None; }
            let local = if state.dom.parent_of(attachment) == Some(part) {
                frame::affine_of(state.dom.raw_get(attachment, self.cframe))
            } else {
                world::world_cframe(state, engine, part).inverse() * world::world_cframe(state, engine, attachment)
            };
            Some(End { attachment, part, local: pose(local) })
        };
        let [a, b] = self.attachments(state, joint)?;
        let ends = [endpoint(a)?, endpoint(b)?];
        (ends[0].part != ends[1].part).then_some(ends)
    }
}

struct Joint {
    id: InstanceId,
    ends: [End; 2],
    settings: Settings,
    active: bool,
    warm: Warm,
    bodies: [Option<BodyId>; 2],
    running_slot: Option<usize>,
    pending_bind: bool,
    winch_dt: f32,
    winch_speed: f32,
    recovering_birth: bool,
}

impl Joint {
    /// A non-kinematic AnimationConstraint leaves a Massless part massless: Studio's count of a carried part's mass was
    /// measured on the ten `CLASSES` only (`carry`).
    fn carries_no_mass(&self) -> bool { matches!(self.settings, Settings::Animation(_)) }

    fn is_pivot(&self) -> bool {
        matches!(self.settings, Settings::Hinge(_) | Settings::Socket(_) | Settings::Universal(_))
    }

    fn edit_pivot(&self, state: &mut State, added: bool) {
        // Studio 0.747 joint-pair-free-axes and joint-welded-contact: direct
        // pivots suppress contact. A welded neighbour or a rail still collides.
        if self.is_pivot() && let Some(scene) = &mut state.physics {
            scene.broad.pivots.edit(self.ends.map(|end| end.part), added);
        }
    }

    fn cold_joint_requests_fine_step(&self, step: &Step<'_>, bodies: [BodyId; 2]) -> bool {
        let target = match self.settings {
            Settings::Distance(DistanceJoint::Rod { length, .. }) => Some(length),
            Settings::Hinge(_) | Settings::Socket(_) | Settings::Universal(_) => None,
            _ => return false,
        };
        let [Some(a), Some(b)] = self.ends.map(|end| {
            step.part_pose(end.part).map(|p| p.pos + p.rot * end.local.pos)
        }) else { return false };
        let separation_squared = a.distance_squared(b);
        // The signed 0.749 rod-start-threshold sweeps cross the same boundary
        // in compression and extension as a pivot does at an open gap.
        let gap_squared = target.map_or(separation_squared, |length| (separation_squared.sqrt() - length).powi(2));
        // Studio 0.749 pivot-rate-gap. At the first coarse boundary after one fine start,
        // signed 0.1875-stud gaps stayed coarse and 0.19 went fine. With three fine starts
        // the bracket moved to [0.785, 0.7875]. Each preceding capped pin correction
        // removes about 0.3 * 250/251 stud. The two-start holdout was coarse at 0.4,
        // fine at 0.5. The independently drifting free body retains its own rate.
        const BASE_GAP: f32 = 0.1875;
        const FINE_TRAVEL: f32 = 0.3 * 250.0 / 251.0;
        if gap_squared <= BASE_GAP * BASE_GAP { return false; }
        bodies.into_iter().any(|id| {
            if !step.awake(id) || step.inverse_mass(id) == 0.0 { return false; }
            let boundary = (0_usize..4).find(|&slice| {
                let cadence = step.cadence_at(id, slice);
                cadence.first_slice && cadence.dt >= 4.0 / 240.0
            }).unwrap_or(4);
            let recoverable_gap = BASE_GAP + boundary.saturating_sub(1) as f32 * FINE_TRAVEL;
            gap_squared > recoverable_gap * recoverable_gap
        })
    }

    fn check_active(&mut self, state: &mut State, engine: &Engine) -> bool {
        // Studio 0.747 joint-coordinate-reads, two takes: disabling or clearing
        // an end acts immediately. A new or restored connection first reports
        // Active after physics has registered it. A sleeping connection persists.
        if self.active {
            let roots = self.ends.map(|end| joints::root_part(state, &engine.reflection, end.part));
            self.active = matches!(roots, [Some(a), Some(b)] if a != b &&
                !(joints::is_anchored(state, a) && joints::is_anchored(state, b)));
        }
        self.active
    }

    fn wake(&self, state: &mut State) {
        for end in self.ends { rows::wake(state, end.part); }
    }

    fn emit(&mut self, step: &Step<'_>, output: &mut Vec<Row>, base: usize) {
        self.warm.begin(output.len() - base);
        let [Some(a), Some(b)] = self.bodies else { return };
        let Some(pair) = Pair::new(step, [a, b], self.ends.map(|end| end.part), self.ends.map(|end| end.local)) else { return };
        self.active = true;
        self.warm.width = pair.dt;
        let mut rows = Rows { output, warm: &mut self.warm };
        match self.settings {
            Settings::Hinge(j) => j.emit(&pair, &mut rows),
            Settings::Socket(j) => j.emit(&pair, &mut rows),
            Settings::Slider(j) => j.emit(&pair, &mut rows),
            Settings::Cylinder(j) => j.emit(&pair, &mut rows),
            Settings::Universal(j) => j.emit(&pair, &mut rows),
            Settings::Animation(j) => j.emit(&pair, &mut rows),
            Settings::Distance(j) => {
                // In Studio 0.749 rod-coincident both mobile ends leave the world
                // with NaN position and velocity. An anchored end stays in place.
                if matches!(j, DistanceJoint::Rod { .. }) && pair.gap() == glam::Vec3::ZERO {
                    for body in [a, b] {
                        if step.inverse_mass(body) > 0.0 { step.invalidate_rotation_at_writeback(body); }
                    }
                    return;
                }
                j.emit(&pair, &mut rows, self.winch_speed);
                let first = base + rows.warm.start;
                let emitted = &mut rows.output[first..];
                if matches!(j, DistanceJoint::Rod { .. } | DistanceJoint::Rope { winch: None, .. })
                    && let Some(axial) = emitted.first() {
                    step.distance_geometry(first, pair.distance_geometry(axial.target));
                }
                let spring = matches!(j, DistanceJoint::Spring { .. });
                for row in emitted.iter_mut() {
                    row.impulse = rows.warm.impulses[usize::from(row.block)];
                    // A spring held at exactly MinLength pulls through its stop (bounded both ways, spring.rs). That pull
                    // is no push to start the one-sided stop from once the length dips below the bound: such a row
                    // starts cold, as with R_ENGINE_SPRING_STOP_WARM=0.
                    if spring && row.impulse < 0.0 { row.warm_start_normal = false; }
                    if row.warm_start_normal { row.impulse_dt = rows.warm.impulse_dt; }
                }
                rows.warm.impulses.fill(0.0);
                rows.warm.count = emitted.len();
            }
        }
        let emitted = &mut rows.output[base + rows.warm.start..];
        pair.apply_fixed_motion(emitted);
        for row in emitted { row.mechanism = Some(self.id); }
    }
}

// The editing hooks maintain the dense list used by the substep. The slot
// lookup and hierarchy walks only run when the scene or its controls change.
struct Registry {
    keys: Rc<Keys>,
    kinds: Vec<Option<Kind>>,
    classes: Vec<(ClassId, Kind)>,
    joints: Vec<Joint>,
    index: FxHashMap<InstanceId, usize>,
    pending: Vec<(InstanceId, Kind)>,
    part_users: FxHashMap<InstanceId, Vec<InstanceId>>,
    body_users: Vec<Vec<InstanceId>>,
    awake: Vec<bool>,
    binding: Vec<InstanceId>,
    changed_users: Vec<InstanceId>,
    running: Vec<usize>,
    emitted: Vec<usize>,
    winches: Vec<InstanceId>,
    /// The alignment impulses of a constraint that left the solve while it still exists (disabled, an end out of the
    /// world), for when it comes back: Studio 0.749 zz-probe/hinge-rebuild2, a hinge disabled for a frame brakes on
    /// its first frame back. Dropped when the instance is freed: the DOM reuses an id only after instance_freed ran for
    /// it (lua::raw's collection is the only caller of Dom::free). The registry lives as long as its engine, and a place
    /// reload makes a new engine, so no pair outlives its world.
    parked: FxHashMap<InstanceId, Alignment>,
    /// The registered non-kinematic AnimationConstraints, which carry no Massless part's mass (`Joint::carries_no_mass`).
    animations: FxHashSet<InstanceId>,
    /// The constraints a legacy-solver run has listed as unemulated (`Registry::report_unsimulated`), each listed once.
    unsimulated: FxHashSet<InstanceId>,
    /// The script Destroy call whose root's detach made the last pass over every constraint ([`Registry::update_all`]), with the
    /// DOM's write and direct-write versions then: while that call goes on and nothing was written since, another pass finds
    /// what that one left (`Registry::destroyed_inside`)
    fresh: Option<(u64, u64, u64)>,
}

impl Registry {
    fn connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>, mut on_pair: impl FnMut(&mut Joint, [BodyId; 2])) {
        self.bind(step);
        for &slot in &self.running {
            let joint = &mut self.joints[slot];
            if let [Some(a), Some(b)] = joint.bodies {
                let bodies = [a, b];
                out.push(Connection { owner: joint.id, bodies });
                on_pair(joint, bodies);
            }
        }
    }

    fn set_running(&mut self, slot: usize, running: bool) {
        let at = &mut self.joints[slot].running_slot;
        if running {
            if at.is_none() {
                *at = Some(self.running.len());
                self.running.push(slot);
            }
        } else if let Some(i) = at.take() {
            self.running.swap_remove(i);
            if let Some(&moved) = self.running.get(i) { self.joints[moved].running_slot = Some(i); }
        }
    }

    fn forget_ends(&mut self, state: &mut State, slot: usize) {
        let joint = &mut self.joints[slot];
        joint.edit_pivot(state, false);
        for end in joint.ends {
            if let Some(list) = self.part_users.get_mut(&end.part) {
                list.retain(|&id| id != joint.id);
                if list.is_empty() {
                    self.part_users.remove(&end.part);
                    rows::release_endpoint(state, end.part);
                    carry(state, end.part, false);
                } else if animcon_phys() && !joint.carries_no_mass() && list.iter().all(|id| self.animations.contains(id)) {
                    // (only AnimationConstraints, which carry no mass, are left)
                    carry(state, end.part, false);
                }
            }
        }
        for body in joint.bodies.into_iter().flatten() { self.body_users[body].retain(|&id| id != joint.id); }
        joint.bodies = [None; 2];
        joint.recovering_birth = false;
        self.set_running(slot, false);
    }

    fn mark(&mut self, id: InstanceId) {
        if let Some(&slot) = self.index.get(&id) && !self.joints[slot].pending_bind {
            self.joints[slot].pending_bind = true;
            self.binding.push(id);
        }
    }

    fn track_ends(&mut self, state: &mut State, slot: usize) {
        let joint = &self.joints[slot];
        joint.edit_pivot(state, true);
        let massless = joint.carries_no_mass();
        for end in joint.ends {
            let users = self.part_users.entry(end.part).or_default();
            if users.is_empty() {
                rows::retain_endpoint(state, end.part);
                carry(state, end.part, !massless);
            } else if !massless && animcon_phys() {
                // (an AnimationConstraint, which carries no mass, may have come first)
                carry(state, end.part, true);
            }
            users.push(joint.id);
        }
        self.mark(joint.id);
    }

    fn bind(&mut self, step: &Step<'_>) {
        let mut pending = std::mem::take(&mut self.binding);
        for id in pending.drain(..) {
            let Some(&slot) = self.index.get(&id) else { continue };
            let joint = &mut self.joints[slot];
            joint.pending_bind = false;
            let bodies = joint.ends.map(|e| step.body(e.part));
            if bodies != joint.bodies {
                for body in joint.bodies.into_iter().flatten() { self.body_users[body].retain(|&owner| owner != id); }
                for body in bodies.into_iter().flatten() {
                    if self.body_users.len() <= body { self.body_users.resize_with(body + 1, Vec::new); }
                    self.body_users[body].push(id);
                }
                joint.bodies = bodies;
                joint.warm.restart();
            }
            let valid = matches!(bodies, [Some(a), Some(b)] if a != b &&
                (step.inverse_mass(a) > 0.0 || step.inverse_mass(b) > 0.0));
            joint.active &= valid;
            let running = valid && matches!(bodies, [Some(a), Some(b)] if
                (self.awake.get(a) == Some(&true) || self.awake.get(b) == Some(&true) || step.awake(a) || step.awake(b)));
            self.set_running(slot, running);
        }
        self.binding = pending;
    }

    fn bodies_changed(&mut self, step: &Step<'_>, changes: &[BodyChange]) {
        if self.joints.is_empty() { self.awake.clear(); return; }
        if !self.binding.is_empty() || changes.iter().any(|c| matches!(c.kind, BodyChangeKind::Added | BodyChangeKind::Changed)) {
            for b in step.awake_bodies() {
                if self.awake.len() <= b { self.awake.resize(b + 1, false); }
                self.awake[b] = true;
            }
        }
        let mut affected = std::mem::take(&mut self.changed_users);
        for change in changes {
            let b = change.body;
            if self.awake.len() <= b { self.awake.resize(b + 1, false); }
            match change.kind {
                BodyChangeKind::Removed | BodyChangeKind::Slept => self.awake[b] = false,
                BodyChangeKind::Woke => self.awake[b] = true,
                BodyChangeKind::Added | BodyChangeKind::Changed => {
                    self.awake[b] |= step.awake(b);
                    for &part in step.parts(b) {
                        if let Some(users) = self.part_users.get(&part) { affected.extend_from_slice(users); }
                    }
                }
            }
            if let Some(users) = self.body_users.get(b) { affected.extend_from_slice(users); }
        }
        for id in affected.drain(..) { self.mark(id); }
        self.changed_users = affected;
        self.bind(step);
    }

    /// Only the Next Generation solver simulates a spring, rod, rope, torsion spring, plane or non-kinematic AnimationConstraint.
    /// Under the legacy solver one that would act (Enabled, both attachments on two parts of the Workspace's world, not a
    /// WorldModel's, settings read) holds nothing, so the run's `unemulated` report lists it, once for each constraint (r-engine
    /// public issue 102: a lone SpringConstraint let its part fall with no word of it). Kill switch
    /// `R_ENGINE_LEGACY_UNSIMULATED_REPORT=0`.
    fn report_unsimulated(&mut self, state: &mut State, engine: &Engine, id: InstanceId, kind: Kind) {
        if state.physics.is_none() || self.unsimulated.contains(&id) || !legacy_unsimulated_report() { return; }
        // (a loopback client mounts no place, so it keeps the Default solver whatever its server runs, and the constraints it is
        // sent are the server's to report: counted there once)
        if engine.options.run_context == crate::RunContext::Client && engine.loopback.try_borrow().is_ok_and(|link| link.is_some()) { return; }
        // (a WorldModel's parts have no bodies under either solver)
        if joints::world_root(state, &engine.reflection, id) != Some(engine.world().workspace) { return; }
        if self.keys.endpoints(state, engine, id).is_none() || kind.read(&Inputs { keys: &self.keys, state, id }).is_none() { return; }
        self.unsimulated.insert(id);
        let class = &engine.reflection.class(state.dom.at(id).class).name;
        let article = if class.starts_with(['A', 'E', 'I', 'O', 'U']) { "an" } else { "a" };
        let member = format!("Active ({article} {class}, which only the Next Generation solver simulates)");
        engine.missing_unprompted_in(state, class, &member);
    }

    /// Whether `id`, which a script's Destroy just took from `old_parent` (itself destroyed and taken out by the same call), moved
    /// where no pass over every constraint can find anything new: the call's root was taken out by a pass of its own and nothing
    /// was written since. Every instance of the subtree was out of the DataModel since then and stays out, so no constraint of it
    /// or with an end in it can join the solve, and no other constraint read anything that changed: the pass would find each
    /// constraint as the last one left it. (A Model's PrimaryPart let go, an engine write during the call, moves the versions
    /// on: the next move makes a pass again.)
    fn destroyed_inside(&self, state: &State, id: InstanceId, old_parent: Option<InstanceId>, new_parent: Option<InstanceId>) -> bool {
        let Some(call) = state.dom.destroy_call else { return false };
        new_parent.is_none()
            && self.fresh == Some((call, state.dom.write_version, state.dom.direct_version))
            && state.dom.at(id).has(crate::dom::flags::DESTROYED)
            && old_parent.and_then(|parent| state.dom.get(parent)).is_some_and(|parent| parent.has(crate::dom::flags::DESTROYED) && parent.parent.is_none())
            && destroy_reuses_pass()
    }

    /// After a pass over every constraint ([`Registry::update_all`]) that a script's Destroy made as it took `id` out: what the
    /// moves of the rest of its subtree may reuse ([`Registry::destroyed_inside`])
    fn note_pass(&mut self, state: &State, id: InstanceId, new_parent: Option<InstanceId>) {
        self.fresh = match state.dom.destroy_call {
            Some(call) if new_parent.is_none() && state.dom.at(id).has(crate::dom::flags::DESTROYED) => Some((call, state.dom.write_version, state.dom.direct_version)),
            _ => None,
        };
    }

    /// Returns the removed constraint's alignment impulses.
    fn remove(&mut self, state: &mut State, id: InstanceId) -> Option<Alignment> {
        let slot = self.index.remove(&id)?;
        self.animations.remove(&id);
        let alignment = self.joints[slot].warm.alignment;
        self.joints[slot].wake(state);
        self.winches.retain(|&owner| owner != id);
        self.forget_ends(state, slot);
        self.joints.swap_remove(slot);
        if let Some(other) = self.joints.get(slot) {
            self.index.insert(other.id, slot);
            if let Some(at) = other.running_slot { self.running[at] = slot; }
        }
        alignment
    }

    fn update(&mut self, state: &mut State, engine: &Engine, id: InstanceId, kind: Kind) {
        if matches!(kind, Kind::Distance(_) | Kind::Animation) && !state.physics.as_ref().is_some_and(|scene| scene.next_generation()) {
            self.remove(state, id);
            self.report_unsimulated(state, engine, id, kind);
            return;
        }
        let ends = if matches!(kind, Kind::Rotate | Kind::DrivenRotate) { self.keys.rotate_ends(state, engine, id) } else { self.keys.endpoints(state, engine, id) };
        let Some(ends) = ends else {
            if let Some(alignment) = self.remove(state, id) { self.parked.insert(id, alignment); }
            return;
        };
        let Some(settings) = kind.read(&Inputs { keys: &self.keys, state, id }) else {
            self.remove(state, id);
            return;
        };
        let new_connection = if let Some(&slot) = self.index.get(&id) {
            let changed_ends = self.joints[slot].ends != ends;
            if !changed_ends && self.joints[slot].settings == settings { return; }
            self.joints[slot].wake(state);
            let changed_parts = self.joints[slot].ends.map(|e| e.part) != ends.map(|e| e.part);
            if changed_parts { self.forget_ends(state, slot); }
            let joint = &mut self.joints[slot];
            // In both slack-winch takes the old passive rope stops reporting
            // Active on the winch edit, then reports Active after the next step.
            let winch_changed = matches!((joint.settings, settings),
                (Settings::Distance(DistanceJoint::Rope { winch: old, .. }),
                 Settings::Distance(DistanceJoint::Rope { winch: new, .. })) if old.is_some() != new.is_some());
            if changed_ends || winch_changed { joint.warm.restart(); }
            if winch_changed || joint.ends.map(|e| (e.part, e.attachment)) != ends.map(|e| (e.part, e.attachment)) {
                joint.active = false;
            }
            joint.ends = ends;
            joint.settings = settings;
            joint.wake(state);
            if winch_changed && matches!(settings, Settings::Distance(DistanceJoint::Rope { winch: Some(_), .. }))
                && let Some(scene) = &mut state.physics {
                // In both 0.749 winch-endpoint-clock takes, the moving late
                // arm goes from one coarse to four fine starts at PH65.
                for end in ends {
                    if let Some(body) = scene.bodies.endpoint_body(end.part) { scene.note_rate_write(body); }
                }
            }
            if changed_parts { self.track_ends(state, slot); }
            else if changed_ends { self.mark(id); }
            changed_parts
        } else {
            self.index.insert(id, self.joints.len());
            let joint = Joint { id, ends, settings, active: false, warm: Warm::resuming(self.parked.remove(&id)),
                bodies: [None; 2], running_slot: None, pending_bind: false, recovering_birth: false, winch_dt: 1.0 / 240.0, winch_speed: 0.0 };
            if joint.carries_no_mass() { self.animations.insert(id); }
            joint.wake(state);
            // Studio 0.749 measure-constraints/torsion-stop-angle (all eight takes): a new constraint on a moving mature body
            // holds its island at the widest stride aligned with the current tick, as a velocity write does: 60 Hz at world
            // phase 0, 120 Hz at phase 2 and 240 Hz at phases 1 and 3, until the coarse start at least 60 ticks later. The arms
            // its stop leaves alone (a27 and a28) fell at those rates for all fifteen frames after the stop was enabled.
            // R_ENGINE_NEXTGEN_CONNECT_HOLD=0 turns it off.
            if connect_hold() && let Some(scene) = &mut state.physics && scene.next_generation() {
                for end in ends {
                    if let Some(body) = scene.bodies.endpoint_body(end.part)
                        && scene.bodies.live(body) && scene.bodies.meta[body].born != usize::MAX {
                        scene.note_connect_hold(body);
                    }
                }
            }
            self.joints.push(joint);
            self.track_ends(state, self.joints.len() - 1);
            true
        };
        if let Settings::Distance(DistanceJoint::Rope { winch, length, .. }) = settings {
            // Both already-moving ends in rope-mixed-starts switch to fine
            // starts on the PH30 connection. The rope first pulls at PH31.
            if new_connection && state.physics.as_ref().is_some_and(|scene|
                matches!(ends.map(|end| scene.bodies.endpoint_body(end.part)),
                    [Some(a), Some(b)] if a != b && scene.bodies.inv_mass[a] > 0.0 && scene.bodies.inv_mass[b] > 0.0)) {
                for end in ends { rows::hold_fine_after_edit(state, end.part); }
            }
            if winch.is_some_and(|m| m.running(length)) {
                if !self.winches.contains(&id) { self.winches.push(id); }
            } else {
                self.winches.retain(|&owner| owner != id);
                self.joints[self.index[&id]].winch_speed = 0.0;
            }
        }
    }

    fn update_all(&mut self, state: &mut State, engine: &Engine) {
        #[cfg(test)]
        PASSES.with(|passes| passes.set(passes.get() + 1));
        self.fresh = None;
        let mut pending = std::mem::take(&mut self.pending);
        for &(class, kind) in &self.classes {
            if let Some(slots) = state.dom.tracked_slots(class) {
                pending.extend(slots.iter().filter_map(|&slot| Some((state.dom.id_at_slot(slot)?, kind))));
            }
        }
        for (id, kind) in pending.drain(..) { self.update(state, engine, id, kind); }
        self.pending = pending;
    }

    /// Reads again each Rotate, RotateP and RotateV whose Part0 or Part1 is `part` (none unless `R_ENGINE_ROTATE_HINGE` registered them).
    /// It looks at every one of them, a property read each, for each part that enters or leaves the tree alone.
    fn update_rotates(&mut self, state: &mut State, engine: &Engine, part: InstanceId) {
        let mut pending = std::mem::take(&mut self.pending);
        for &(class, kind) in &self.classes {
            if !matches!(kind, Kind::Rotate | Kind::DrivenRotate) { continue; }
            if let Some(slots) = state.dom.tracked_slots(class) {
                let ends = [self.keys.rotate[0], self.keys.rotate[1]];
                let holds = |id: InstanceId| ends.iter().any(|&end| matches!(state.dom.raw_get(id, end), Some(Value::Instance(held)) if *held == part));
                pending.extend(slots.iter().filter_map(|&slot| state.dom.id_at_slot(slot)).filter(|&id| holds(id)).map(|id| (id, kind)));
            }
        }
        for (id, kind) in pending.drain(..) { self.update(state, engine, id, kind); }
        self.pending = pending;
    }

    fn moved_part(&mut self, state: &mut State, part: InstanceId) {
        if self.joints.is_empty() || state.dom.home(part).is_none() { return; }
        let body = state.physics.as_ref().and_then(|scene| scene.bodies.find(part));
        let mut affected = std::mem::take(&mut self.changed_users);
        if let Some(users) = body.and_then(|id| self.body_users.get(id)) { affected.extend_from_slice(users); }
        if let Some(users) = self.part_users.get(&part) { affected.extend_from_slice(users); }
        // Hidden fixed parts share one inertial slot. Only wake users of the
        // authored part or a retained welded member on its actual assembly.
        for end in rows::retained_parts_at_root(state, part) {
            if *end != part && let Some(users) = self.part_users.get(end) { affected.extend_from_slice(users); }
        }
        affected.sort_unstable();
        affected.dedup();
        for id in affected.drain(..) {
            if let Some(&slot) = self.index.get(&id) { self.joints[slot].wake(state); }
        }
        self.changed_users = affected;
    }

    fn moved_attachment(&mut self, state: &mut State, engine: &Engine, attachment: InstanceId) {
        let Some(part) = attachment_part(state, engine, attachment) else { return };
        let Some(users) = self.part_users.get(&part) else { return };
        let nested = !state.dom.at(attachment).children.is_empty();
        let mut affected = std::mem::take(&mut self.changed_users);
        for &owner in users {
            let joint = &self.joints[self.index[&owner]];
            if joint.ends.iter().any(|e| e.part == part && (e.attachment == attachment ||
                nested && state.dom.get(e.attachment).is_some() && state.dom.is_descendant_of(e.attachment, attachment))) {
                affected.push(owner);
            }
        }
        for owner in affected.drain(..) {
            if let Some(kind) = state.dom.get(owner).and_then(|i| self.kinds[i.class as usize]) { self.update(state, engine, owner, kind); }
        }
        self.changed_users = affected;
    }

    fn changed(&mut self, state: &mut State, engine: &Engine, id: InstanceId, name: NameId) {
        self.fresh = None;
        let Some(instance) = state.dom.get(id) else { return };
        let class = instance.class;
        if let Some(kind) = self.kinds[class as usize] {
            self.update(state, engine, id, kind);
            return;
        }
        if self.joints.is_empty() { return; }
        if name == self.keys.anchored && joints::is_anchored(state, id) {
            let body = state.physics.as_ref().and_then(|scene| scene.bodies.find(id));
            let users = body.and_then(|b| self.body_users.get(b)).filter(|u| !u.is_empty()).or_else(|| self.part_users.get(&id));
            for owner in users.into_iter().flatten() {
                if let Some(&slot) = self.index.get(owner) { self.joints[slot].check_active(state, engine); }
            }
        } else if (name == self.keys.cframe || name == self.keys.transform) && engine.reflection.is_a(class, "Attachment") {
            self.moved_attachment(state, engine, id);
        } else if (name == self.keys.cframe || self.keys.part_motion.contains(&name)) && engine.reflection.is_a(class, "BasePart") {
            self.moved_part(state, id);
        }
    }
}

#[derive(Clone)]
pub(in crate::world::physics) struct MechanicalLinks {
    registry: Rc<RefCell<Registry>>,
    engine: Weak<Engine>,
}

impl MechanicalLinks {
    pub fn solver_changed(&self, state: &mut State) {
        if let Some(engine) = self.engine.upgrade() { self.registry.borrow_mut().update_all(state, &engine); }
        // (a carrier's mass counts only under the Next Generation solver: `carry` reads the solver again)
        let parts: Vec<InstanceId> = self.registry.borrow().part_users.keys().copied().collect();
        for part in parts { carry(state, part, true); }
    }

    pub fn has_winches(&self) -> bool { !self.registry.borrow().winches.is_empty() }

    pub fn advance_winches(&self, scene: &mut super::super::Physics, state: &mut State, schedule: rows::Schedule, fixed: bool) -> bool {
        let mut registry = self.registry.borrow_mut();
        let Registry { keys, winches, index, joints, .. } = &mut *registry;
        let mut woke = false;
        winches.retain(|id| {
            let joint = &mut joints[index[id]];
            let Settings::Distance(DistanceJoint::Rope { ref mut length, winch: Some(motor), .. }) = joint.settings else { return false };
            let [Some(a), Some(b)] = joint.bodies else { return true };
            let bodies = &mut scene.bodies;
            if !bodies.live(a) || !bodies.live(b) { return true; }
            if fixed || bodies.inv_mass[a] == 0.0 { joint.winch_dt = 1.0 / 240.0; }
            else if let Some(ticks) = bodies.meta[a].clock().starting(schedule.first + schedule.slice) {
                joint.winch_dt = ticks as f32 / 240.0;
            }
            let previous = *length;
            joint.winch_speed = motor.advance(length, joint.winch_dt);
            if *length == previous {
                joint.winch_speed = 0.0;
                return false;
            }
            state.dom.at_mut(*id).store(keys.distance.length, Value::Number(f64::from(*length)));
            if *length < previous && motor.pulls() && (scene.sleep.sleeping(a) || scene.sleep.sleeping(b)) {
                let points = joint.ends.map(|end| bodies.endpoint_pose(end.part).map(|p| p.compose(end.local).pos));
                if let [Some(p), Some(q)] = points && p.distance_squared(q) >= *length * *length {
                    for body in [a, b] {
                        if bodies.inv_mass[body] > 0.0 { woke |= scene.sleep.wake(bodies, body, &mut scene.events); }
                    }
                }
            }
            // Use this last bound velocity on its own solve. The next world
            // start clears it when the drum reaches its target.
            true
        });
        scene.sleep_changed |= woke;
        woke
    }
}

struct Articulations(Rc<RefCell<Registry>>);

impl Source for Articulations {
    fn active(&self) -> bool {
        let registry = self.0.borrow();
        !registry.running.is_empty() || !registry.binding.is_empty()
    }

    fn bodies_changed(&mut self, step: &Step<'_>, changes: &[BodyChange]) { self.0.borrow_mut().bodies_changed(step, changes); }

    fn endpoints_changed(&mut self, step: &Step<'_>, parts: &[InstanceId]) {
        let mut registry = self.0.borrow_mut();
        let mut affected = std::mem::take(&mut registry.changed_users);
        for part in parts {
            if let Some(users) = registry.part_users.get(part) { affected.extend_from_slice(users); }
        }
        for id in affected.drain(..) { registry.mark(id); }
        registry.changed_users = affected;
        registry.bind(step);
    }

    fn connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>) {
        self.0.borrow_mut().connections(step, out, |_, _| {});
    }

    fn nextgen_motion_rate_inputs(&mut self, step: &Step<'_>, out: &mut Vec<Connection>,
        rates: &mut Vec<([BodyId; 2], usize)>, corrections: &mut rows::CorrectionRateInputs) {
        // Studio 0.749 fuzz-reduce-c1/r1314-nocontact-nomover (CONSTRAINTS-B-O): a body held only by a TorsionSpring to
        // an anchored pivot re-selects its speed rate after each step like a free body. At f23 it crosses to 120 Hz after
        // the 1/60 step from tick 0 and starts a 1/120 step at tick 2 over the old step's last half (vy +1.635 = g/120,
        // y +1.635/120). Such a torsion spring drives its body independently. Rods, ropes, hinges and planes to an anchor
        // were scored the same way and gained nothing measurable, so they keep the clock of the bodies they join.
        let first = out.len();
        let mut torsion = Vec::new();
        self.0.borrow_mut().connections(step, out, |joint, bodies| {
            torsion.push(matches!(joint.settings, Settings::Distance(DistanceJoint::Torsion { .. })));
            let rod = matches!(joint.settings, Settings::Distance(DistanceJoint::Rod { .. }));
            let cable = matches!(joint.settings, Settings::Distance(DistanceJoint::Rope { winch: None, .. }));
            // CORE-O's spring birth schedule (Studio 0.749 workspace-settings/stepping-stiff-spring, exact at all four
            // world residues). It applies to a spring born off its FreeLength: every arm of spring-rate-transition, -sweep,
            // -boundary and -brackets is born at FreeLength (k 0 to 4096, damping 0 to 144) and takes the ordinary birth,
            // while stepping-stiff-spring's Block1 (stretched 1.0) takes this one. vehicles/sprung-buggy (compressed 1.6
            // against 1.9) keeps the ordinary birth because its hinges and PrismaticConstraint share the spring's island
            // (`rigid_ends`, R_ENGINE_NEXTGEN_SPRING_JOINED_BIRTH). Stiffness 200 or less keeps the ordinary birth too (Block2,
            // stretched 1.0 at k 200); Studio's
            // split there fits k/mass > 2587 as well, but the step-rate choice has no mass at this point. A spring saturated at
            // birth keeps the ordinary birth as well: TRIAGE-O's fuzz-nextgen-cuts/spring-cap-soft-2037 (k 5000, stretched
            // 2, MaxForce 1000) and spring-cap-hard-2037 (k 50000, MaxForce 100) take Studio's full first frame (soft vx
            // -68.2091, hard vz 6.82091), where the schedule gave two thirds of it. The hook reads `springs` only during the
            // birth frames, so the length is tested every step.
            // Studio 0.749 solver-probes/rope-mixed-starts (both takes): an island only a slack rope holds takes single
            // ticks to its birth boundary. A spring at rest or saturated, a rod and a rope born taut or stretched take the
            // even-tick birth (zz-probe/spring-orbit, CONSTRAINTS-B-O's zz-probe/birth-force-lanes). A slack rope pushes no
            // row (rope::emit).
            let taut = |length: f32| matches!(joint.ends.map(|end| step.part_pose(end.part).map(|pose| pose.compose(end.local).pos)),
                [Some(p0), Some(p1)] if (p1 - p0).length() >= length);
            let row = match &joint.settings {
                Settings::Distance(DistanceJoint::Rope { length, winch, .. }) => taut(*length) && (*winch).is_none_or(|motor| motor.pulls()),
                _ => true,
            };
            if row {
                corrections.row_ends.push(bodies);
            } else {
                corrections.slack_ends.push(bodies);
            }
            if let Settings::Distance(DistanceJoint::Spring { rest, gains, .. }) = &joint.settings
                && let [Some(p0), Some(p1)] = joint.ends.map(|end| step.part_pose(end.part).map(|pose| pose.compose(end.local).pos))
                && let stretch = ((p1 - p0).length() - rest).abs()
                && stretch > 1e-3 && gains.stiff_birth(stretch) {
                corrections.springs.push(bodies);
            }
            // Studio 0.749 measure-constraints/torsion-stop-angle and constraint-props/spring-stop-inactive (solver traces): a
            // TorsionSpring or Spring with limits takes 240 Hz from the tick after its stop corrects a large overrun, as a hinge
            // or cone stop does. In torsion-stop-angle the arms 10 to 140 degrees past a 25-degree stop step at 240 Hz from f9
            // tick 1, when the stop is enabled, and the arms 0 to 3 degrees past keep 60 Hz. The stop corrects the overrun less
            // its 1-degree slop, so the travel rule alone splits them (0.075 rad at zero travel). R_ENGINE_NEXTGEN_DISTANCE_STOP_RATE=0
            // turns it off.
            if step.next_generation && distance_stop_rate() {
                match &joint.settings {
                    Settings::Distance(DistanceJoint::Spring { travel: Some(_), .. }) => corrections.stop_linear.push(bodies),
                    Settings::Distance(DistanceJoint::Torsion { stop: Some(_), .. }) => corrections.stop_angular.push(bodies),
                    _ => {}
                }
            }
            if matches!(joint.settings, Settings::Hinge(_) | Settings::Socket(_) | Settings::Slider(_) | Settings::Cylinder(_) | Settings::Universal(_)) {
                corrections.rigid_ends.push(bodies);
            }
            if matches!(joint.settings, Settings::Distance(_)) && !rod && !cable { return; }
            // A soft AnimationConstraint has no position correction to promote a rate with.
            if matches!(joint.settings, Settings::Animation(_)) { return; }
            let established = bodies.iter().any(|&id| step.previous_mechanism_dt(id).is_some());
            // Both rope-shorten takes use the whole coarse catch impulse, then
            // a quarter of its pose correction and three fine corrections.
            if cable {
                if established { corrections.linear.push(bodies); }
                // Studio 0.749 zz-probe/birth-force-lanes rope-past (CONSTRAINTS-B-O's solver trace at residue 3; residues 1
                // and 3 end f1 bit for bit alike): a rope born 1 stud past its Length keeps its island at 240 Hz while a
                // single tick's correction asks for a fine step (correction 0.633 of 0.754 moved on the birth tick), and
                // takes 120 Hz from the first two-tick start after a tick that doesn't (0.219 of 0.463, then 0.081 of
                // 0.417). That is 1,1,1,2 at r1, where the even-tick birth gave 1,2,2, and at r3; r2 keeps 1,1,2. A rope
                // born at or inside its Length keeps the plain birth. R_ENGINE_NEXTGEN_ROPE_PAST_BIRTH=0 turns it off.
                // With [`rope_late_promote`] that holds only for a rope with a mobile end in its first frame or one that has
                // stepped in a mechanism before; a rope past its Length on bodies that have only flown free takes the
                // correction promotion instead.
                if !established
                    && let Settings::Distance(DistanceJoint::Rope { length, .. }) = &joint.settings
                    && let [Some(p0), Some(p1)] = joint.ends.map(|end| step.part_pose(end.part).map(|pose| pose.compose(end.local).pos))
                    && (p1 - p0).length() > *length {
                    let fresh = bodies.iter().any(|&id| step.born_mobile(id) || step.mechanism_seen(id));
                    if rope_late_promote() && !fresh { corrections.linear.push(bodies); }
                    else if rope_past_birth() { corrections.initially_fine.extend(bodies); }
                }
                return;
            }
            // Studio 0.749 pivot-rate-gap. A cold mechanism can still be recovering on
            // its second callback. After that recovery ends, an attachment edit uses
            // the actual solved translation of either end (pivot-mature-travel).
            if (joint.is_pivot() || rod) && (!established || joint.recovering_birth) {
                joint.recovering_birth = joint.cold_joint_requests_fine_step(step, bodies);
                if joint.recovering_birth { rates.push((bodies, 1)); }
            }
            // Studio 0.749 articulated-stop-edits: the same mature rule distinguishes
            // the 0.1-stud rail stop from both signs of the 0.5-to-3-stud stops.
            if established && !joint.recovering_birth {
                corrections.linear.push(bodies);
                // Studio 0.749 angular-stop-rate. Free equal cubes cross the
                // 9.6/9.7-degree boundary on the solved rotation of either end.
                // An engaged cone corrects the rotation the same way (cone-stop-rate).
                if matches!(joint.settings, Settings::Hinge(hinge) if hinge.limits_enabled())
                    || matches!(joint.settings, Settings::Socket(socket) if socket.limits_enabled()) {
                    corrections.angular.push(bodies);
                }
            }
        });
        if step.next_generation {
            for (connection, torsion) in out[first..].iter_mut().zip(torsion) {
                if !torsion { continue; }
                let [a, b] = connection.bodies;
                let fixed = [a, b].map(|id| step.inverse_mass(id) == 0.0);
                if fixed[0] != fixed[1] { connection.bodies = if fixed[0] { [b, b] } else { [a, a] }; }
            }
        }
    }

    fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>) {
        let base = rows.len();
        let mut registry = self.0.borrow_mut();
        registry.bind(step);
        let Registry { running, joints, emitted, .. } = &mut *registry;
        emitted.clear();
        for &slot in running.iter() {
            let joint = &mut joints[slot];
            joint.emit(step, rows, base);
            if joint.warm.count > 0 { emitted.push(slot); }
        }
    }

    fn solved(&mut self, rows: &[Row]) {
        if rows.is_empty() { return; }
        let mut registry = self.0.borrow_mut();
        let Registry { joints, emitted, .. } = &mut *registry;
        for slot in emitted.drain(..) {
            let joint = &mut joints[slot];
            let warm = &mut joint.warm;
            if matches!(joint.settings, Settings::Animation(_)) {
                warm.solved_soft(rows);
            } else if matches!(joint.settings, Settings::Distance(_)) {
                for row in &rows[warm.start..warm.start + warm.count] {
                    warm.impulses[usize::from(row.block)] = row.impulse;
                    if row.warm_start_normal { warm.impulse_dt = row.impulse_dt; }
                }
            } else { warm.solved(rows); }
        }
    }
}

/// R_ENGINE_MASSLESS_CARRIER=0: a Massless part stays massless while it carries a constraint's attachment, as before.
fn massless_carriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_MASSLESS_CARRIER, &ON, |v| v != Some("0"))
}

/// Mark a part that starts or stops carrying a connection's attachment, and work its mass out again if that changed what it
/// weighs. Studio 0.749's Next Generation solver counts a Massless part's mass while an enabled connection of the ten `CLASSES`
/// attaches to it (zz-probe/massless-kinds: GetMass 0 -> 0.7, its assembly's AssemblyMass and AssemblyCenterOfMass follow).
/// Movers, LineForce, NoCollisionConstraint and a rope with one attachment leave it massless. The legacy solver was not measured.
fn carry(state: &mut State, part: InstanceId, carries: bool) {
    let carries = carries && massless_carriers() && state.physics.as_ref().is_some_and(|scene| scene.next_generation());
    if world::gravity::set_carrier(state, part, carries) {
        joints::mass_changed(state, part);
        if let Some(scene) = &mut state.physics && scene.bodies.find(part).is_some() { scene.pending.add(part); }
    }
}

pub(super) fn install(engine: &Rc<Engine>, keys: Rc<Keys>) {
    let reflection = &engine.reflection;
    let mut classes: Vec<_> = CLASSES.iter().filter_map(|&(name, kind)| Some((reflection.class_id(name)?, kind))).collect();
    if let Some(base) = reflection.class_id("PlaneConstraint") {
        for class in &reflection.classes {
            if class.id != base && class.is_a(base) { classes.push((class.id, Kind::Distance(DistanceKind::Plane))); }
        }
    }
    if animcon_phys() && let Some(class) = reflection.class_id("AnimationConstraint") { classes.push((class, Kind::Animation)); }
    if rotate_hinge() {
        classes.extend([("Rotate", Kind::Rotate), ("RotateP", Kind::DrivenRotate), ("RotateV", Kind::DrivenRotate)].iter()
            .filter_map(|&(name, kind)| Some((reflection.class_id(name)?, kind))));
    }
    let mut kinds = vec![None; reflection.classes.len()];
    let mut state = engine.state.borrow_mut();
    for &(class, kind) in &classes {
        kinds[class as usize] = Some(kind);
        state.dom.count_of_class(class);
    }
    let properties = keys.properties();
    let registry = Rc::new(RefCell::new(Registry { keys, kinds, classes, joints: Vec::new(), index: FxHashMap::default(),
        pending: Vec::new(), part_users: FxHashMap::default(), body_users: Vec::new(), awake: Vec::new(), binding: Vec::new(),
        changed_users: Vec::new(), running: Vec::new(), emitted: Vec::new(), winches: Vec::new(), parked: FxHashMap::default(),
        animations: FxHashSet::default(),
        unsimulated: FxHashSet::default(), fresh: None }));
    if let Some(scene) = &mut state.physics {
        scene.mechanical_links = Some(MechanicalLinks { registry: registry.clone(), engine: Rc::downgrade(engine) });
    }
    registry.borrow_mut().update_all(&mut state, engine);
    drop(state);
    if let Some(active) = reflection.name_id("Active") {
        let mut behaviors = engine.behaviors.borrow_mut();
        for &(class, kind) in &registry.borrow().classes {
            // (an AnimationConstraint keeps world/joints.rs's Active)
            if kind == Kind::Animation { continue; }
            let registry = registry.clone();
            behaviors.add_getter(class, active, crate::services::getter(move |_, engine, id| {
                let mut state = engine.state.borrow_mut();
                if matches!(kind, Kind::Distance(_)) && !state.physics.as_ref().is_some_and(|scene| scene.next_generation()) {
                    return Ok(mlua::Value::Boolean(state.dom.boolean(id, active).unwrap_or_default()));
                }
                let mut registry = registry.borrow_mut();
                let active = registry.index.get(&id).copied().is_some_and(|i| registry.joints[i].check_active(&mut state, engine));
                Ok(mlua::Value::Boolean(active))
            }));
        }
    }
    rows::register(engine, Articulations(registry.clone()));
    let mut hooks = engine.hooks.borrow_mut();
    let weak = Rc::downgrade(engine);
    let edits = registry.clone();
    let watched = properties.clone();
    // Edits are queued only with the physics scene present.
    hooks.add_non_motion_hook(&properties, Box::new(move |state, id, name| {
        if state.physics.is_some() && watched.binary_search(&name).is_ok() && let Some(engine) = weak.upgrade() {
            edits.borrow_mut().changed(state, &engine, id, name);
        }
    }));
    let weak = Rc::downgrade(engine);
    let tree = registry.clone();
    hooks.hierarchy_changed.push(Box::new(move |state, id, old_parent, new_parent| {
        if state.physics.is_none() { return; }
        let (Some(engine), Some(obj)) = (weak.upgrade(), state.dom.get(id)) else { return };
        let mut registry = tree.borrow_mut();
        if obj.children.is_empty() {
            if let Some(kind) = registry.kinds[obj.class as usize] {
                registry.update(state, &engine, id, kind);
                return;
            }
            // (a Rotate's ends are parts, not attachments: a part that enters or leaves alone can start or end one)
            if engine.reflection.is_a(obj.class, "BasePart") {
                registry.update_rotates(state, &engine, id);
                return;
            }
            if !engine.reflection.is_a(obj.class, "Attachment") { return; }
        }
        if registry.destroyed_inside(state, id, old_parent, new_parent) { return; }
        registry.update_all(state, &engine);
        registry.note_pass(state, id, new_parent);
    }));
    hooks.instance_freed.push(Box::new(move |state, id| {
        let mut registry = registry.borrow_mut();
        registry.remove(state, id);
        registry.parked.remove(&id);
        registry.unsimulated.remove(&id);
    }));
}

// (tests: how many passes over every constraint this thread made, Registry::update_all)
#[cfg(test)]
thread_local! {
    pub(super) static PASSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether the moves inside a script's Destroy reuse the constraint pass its root's detach made (`Registry::destroyed_inside`;
/// `R_ENGINE_DESTROY_CONSTRAINT_PASS`, on unless `0`). Off, each move that carries instances makes a pass of its own, as before.
fn destroy_reuses_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_DESTROY_CONSTRAINT_PASS, &ON, |value| value != Some("0"))
}

/// Whether a legacy-solver run lists the constraints it leaves unsimulated as unemulated (`Registry::report_unsimulated`;
/// `R_ENGINE_LEGACY_UNSIMULATED_REPORT`, on unless `0`).
fn legacy_unsimulated_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_LEGACY_UNSIMULATED_REPORT, &ON, |value| value != Some("0"))
}

/// Whether a Rotate holds its parts as a free hinge (`Kind::Rotate`; `R_ENGINE_ROTATE_HINGE`, on unless `0`). Off, a Rotate holds
/// nothing, as before.
pub(super) fn rotate_hinge() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_ROTATE_HINGE, &ON, |value| value != Some("0"))
}

/// L6's hold on a new constraint's moving ends (`R_ENGINE_NEXTGEN_CONNECT_HOLD`, on unless `0`). The two L6 switches work as
/// a pair: with this one off and `R_ENGINE_NEXTGEN_DISTANCE_STOP_RATE` on, measure-constraints/torsion-stop-angle gets worse
/// than with both off (0.0375 -> 0.1045 stud; both on: 0). Turning this off means turning that off too.
fn connect_hold() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_CONNECT_HOLD, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// L6's limited Spring and TorsionSpring stop rate (`R_ENGINE_NEXTGEN_DISTANCE_STOP_RATE`, on unless `0`). Keep it paired
/// with `R_ENGINE_NEXTGEN_CONNECT_HOLD`: this one alone makes measure-constraints/torsion-stop-angle worse than both off
/// (0.0375 -> 0.1045 stud; both on: 0). Turning the hold off means turning this off too.
fn distance_stop_rate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_DISTANCE_STOP_RATE, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// CORE-O's rope-past birth (`R_ENGINE_NEXTGEN_ROPE_PAST_BIRTH`, on unless `0`).
fn rope_past_birth() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_ROPE_PAST_BIRTH, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// A rope that pulls on bodies past their first frame and outside any mechanism (enabled late, or reaching its Length
/// for the first time) doesn't start fine from tick 0 as a rope born past its Length does: its island takes the coarse
/// step first, and the correction promotion (`rate::CorrectionRates::promote`) decides the fine ticks after it. Studio
/// 0.749 measure-constraints/rope-hidden-endpoints (r0 solver trace): four ropes enabled on frame 12 at 5.05 studs
/// against a Length of 4, on loads in free fall since frame 0, step 1/60 on tick 0 and then 240 Hz on ticks 1 to 3
/// (4b5, 1b4, 1b4, 1b4); r-engine took 240 Hz from tick 0. The same ropes enabled again on frame 48, after a mechanism from
/// frame 12 to 40 and eight frames of free fall, step 240 Hz from tick 0 with no hold (1b4 x4, then 4b5), as the
/// rope-past birth gives: a mobile end that has stepped in a mechanism before (`mechanism_seen`) keeps that rule.
/// The rule reads `born_mobile`, not `first`: an anchored part is never prepared, so it never clears `meta.first`, and
/// that alone had given the frame-12 ropes (anchored at one end) the rope-past birth.
/// `R_ENGINE_NEXTGEN_ROPE_LATE_PROMOTE=0` gives every rope past its Length outside a mechanism the rope-past birth again.
fn rope_late_promote() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_ROPE_LATE_PROMOTE, &ON, |v| v.is_none_or(|v| v != "0"))
}

use std::collections::VecDeque;
use glam::Vec3;
use rustc_hash::{FxHashMap, FxHashSet};
use crate::{ClassId, Engine, InstanceId, NameId, Reflection, State, instance, signal::SignalId, value::Value, world::joints};
use super::{Substep, body::Bodies, broad::{Broad, Pair}, collide::{self, Manifold, Pose, Shape}, sleep::Sleep};

type PartPair = (InstanceId, InstanceId);

fn sensor_meets_bounds(state: &State, bodies: &Bodies, a: &super::body::Collider, b: &super::body::Collider) -> bool {
    use crate::world::{frame, query};
    let (ball, radius, mesh) = match (&a.shape, &b.shape) {
        (Shape::Ball { r }, Shape::CookedHull { .. }) => (a, *r, b),
        (Shape::CookedHull { .. }, Shape::Ball { r }) => (b, *r, a),
        _ => return true,
    };
    // Sample the part's simulation pose; a script sees its last published pose until writeback.
    let body = Pose { pos: bodies.pos[mesh.body], rot: bodies.rot_mat[mesh.body] };
    let part = body.compose(bodies.part_pose[mesh.part_index]);
    let size = state.dom.raw_get(mesh.part, crate::K::Size as NameId).and_then(frame::vector_of).unwrap_or(Vec3::ONE);
    let solid = query::Solid { part: mesh.part, frame: glam::Affine3A::from_mat3_translation(part.rot, part.pos),
        shape: query::Shape::Box(size * 0.5) };
    query::sphere_meets_mesh_at(state, ball.pose.pos, radius, &solid)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TouchSample { Start, Step, Published }

fn ordered(a: InstanceId, b: InstanceId) -> PartPair {
    (a.min(b), a.max(b))
}

#[derive(Clone, Copy)]
struct TouchNames {
    begin: NameId,
    end: NameId,
    can_touch: NameId,
    transmitter: ClassId,
}

impl TouchNames {
    fn resolve(r: &Reflection) -> Option<Self> {
        Some(Self { begin: r.name_id("Touched")?, end: r.name_id("TouchEnded")?, can_touch: r.name_id("CanTouch")?,
            transmitter: r.class_id("TouchTransmitter")? })
    }
}

pub(super) struct Events {
    names: Option<TouchNames>,
    groups: Option<NameId>,
    blast: Option<BlastNames>,
    pending_blasts: Vec<(f64, InstanceId)>,
    armed_blasts: FxHashSet<InstanceId>,
    blast_expiries: VecDeque<(f64, InstanceId)>,
    pub deferred_touches: bool,
    /// The scene runs the Next Generation solver this frame.
    pub next_generation: bool,
    /// Roots a script set moving after their birth frame: NextGen checks their sensor touches on a substep of the frame
    /// ([`Events::touch_offset`]), the rest on the frame's starting pose.
    pub scripted: FxHashSet<InstanceId>,
    /// The substep whose starting pose the coming sample sees (0: the frame's start; `usize::MAX`: the published pose).
    pub substep: usize,
    /// The substep a NextGen frame checks scripted movers' sensor touches on, by world phase.
    pub touch_offset: usize,
    /// Sensor pairs seen overlapping this frame on a pose that is not checked, or begun on the checked one: at the published pose
    /// each that no longer overlaps ends this frame.
    pub glimpsed: Vec<(InstanceId, InstanceId)>,
    pub spent: Vec<InstanceId>,
    pub changed_parts: Vec<InstanceId>,
    owners: FxHashMap<SignalId, InstanceId>,
    interested: FxHashSet<InstanceId>,
    touches: TouchPairs,
}

impl Events {
    pub fn new(r: &Reflection) -> Self {
        Self { names: TouchNames::resolve(r), groups: r.name_id("TouchesUseCollisionGroups"),
            blast: BlastNames::resolve(r), pending_blasts: Vec::new(), armed_blasts: FxHashSet::default(), blast_expiries: VecDeque::new(),
            deferred_touches: false, next_generation: false, scripted: FxHashSet::default(), substep: 0, touch_offset: 0, glimpsed: Vec::new(), spent: Vec::new(), changed_parts: Vec::new(),
            owners: FxHashMap::default(), interested: FxHashSet::default(), touches: TouchPairs::default() }
    }

    pub fn listening(&self) -> bool { !self.interested.is_empty() }

    pub fn freed(&mut self, dom: &crate::dom::Dom, part: InstanceId) {
        if self.blast.is_some_and(|names| dom.at(part).class == names.class) { self.armed_blasts.remove(&part); }
        let Some(names) = self.names else { return };
        if let Some(signals) = dom.at(part).cold().signals.as_ref() {
            for signal in [names.begin, names.end].into_iter().filter_map(|name| signals.event(name)) {
                self.owners.remove(&signal);
            }
        }
        self.interested.remove(&part);
        self.invalidate(part);
    }

    pub fn touch_groups(&self, state: &State, workspace: InstanceId) -> Option<bool> {
        self.listening().then(|| self.groups.and_then(|name| state.dom.boolean(workspace, name)).unwrap_or(false))
    }

    fn arm(&mut self, blast: InstanceId, expiry: f64) {
        if self.armed_blasts.insert(blast) {
            self.pending_blasts.push((expiry, blast));
        }
    }

    pub fn flags(&self, state: &State, part: InstanceId) -> (bool, bool) {
        if !self.listening() { return (false, false); }
        let can_touch = self.names.is_some_and(|names| state.dom.boolean(part, names.can_touch) != Some(false));
        (can_touch, self.interested.contains(&part))
    }

    pub fn invalidate(&mut self, part: InstanceId) {
        self.touches.check_part(part, false);
    }

    pub fn property_written(&mut self, part: InstanceId, placement: bool) {
        self.touches.check_part(part, placement);
    }

    pub fn group_changed(&mut self, part: InstanceId) {
        if self.touches.has_open(part) {
            self.changed_parts.push(part);
            self.reset_part(part);
        } else {
            self.touches.check_part(part, false);
        }
    }

    pub fn pivot_changed(&mut self, a: InstanceId, b: InstanceId) {
        if let Some(part) = [a, b].into_iter().find(|p| self.interested.contains(p)) {
            self.changed_parts.push(part);
            if let Some(edge) = self.touches.find([a, b]) && !self.touches.edges[edge].scheduled {
                self.touches.edges[edge].scheduled = true;
                self.touches.check.push(edge);
            }
        }
    }

    fn reset_part(&mut self, part: InstanceId) {
        self.touches.check_part(part, false);
        if let Some(links) = self.touches.adjacent.get(part.index as usize) {
            for link in links {
                let touch = &mut self.touches.edges[link.edge];
                if touch.parts[link.end] == part { touch.restart(&mut self.touches.transitions); }
            }
        }
    }

    pub fn rigid_links_changed(&mut self, state: &mut State, reflection: &Reflection, bodies: &Bodies, ends: &[InstanceId]) {
        if self.touches.edges.len() == self.touches.free.len() { return; }
        for &end in ends {
            let Some(id) = bodies.find(end) else { continue };
            let previous = &bodies.meta[id];
            let members = &bodies.parts[previous.parts.clone()];
            if state.dom.get(previous.root).is_none() || !members.iter().any(|&part| self.touches.has_open(part)) { continue; }
            let current = joints::assembly_parts(state, reflection, previous.root);
            if current.first() == Some(&previous.root) && current.len() == previous.member_count()
                && current.iter().filter(|&&part| bodies.find(part) == Some(id)).count() == members.len() { continue; }
            // Studio 0.747 events/touch-weld-rebuild: each changed assembly ends and
            // restarts its persistent overlaps. GetTouchingParts continues to see them.
            for &part in members {
                if self.touches.has_open(part) {
                    self.reset_part(part);
                    self.changed_parts.push(part);
                }
            }
        }
    }

    /// Studio 0.749 NextGen, fuzz-nextgen-r1621/seed-1626 (events/touch-inline-mutations with a part welded to the sensor wall by
    /// a WeldConstraint the wall carries): the wall's open touches end and begin again when the wall is reparented inside the
    /// Workspace (PH19) and when its Position is written (PH29), as a changed assembly's do (`rigid_links_changed`); the scene
    /// without the weld fires nothing at either.
    pub fn rewelded(&mut self, bodies: &Bodies, parts: &[InstanceId]) {
        if !self.next_generation || self.touches.edges.len() == self.touches.free.len() { return; }
        for &part in parts {
            let Some(id) = bodies.find(part) else { continue };
            for &member in &bodies.parts[bodies.meta[id].parts.clone()] {
                if self.touches.has_open(member) {
                    self.reset_part(member);
                    self.changed_parts.push(member);
                }
            }
        }
    }

    pub fn mask_written(&mut self, bodies: &Bodies, affects: impl Fn(InstanceId, InstanceId) -> bool, wake: &mut Vec<super::body::BodyId>) {
        if !self.listening() || self.touches.edges.len() == self.touches.free.len() { return; }
        // Studio 0.747 events/filter-mask-contacts: either named singleton end restarts
        // the overlap, even on an identical mask write. Welded ends keep their contacts.
        for (edge, touch) in self.touches.edges.iter_mut().enumerate() {
            if !touch.open { continue; }
            let affected = touch.parts.into_iter().find(|&part| bodies.find(part).is_some_and(|id| {
                let body = &bodies.meta[id];
                body.member_count() == 1 && affects(body.world, part)
            }));
            if let Some(part) = affected {
                touch.restart(&mut self.touches.transitions);
                if !touch.scheduled {
                    touch.scheduled = true;
                    self.touches.check.push(edge);
                }
                self.changed_parts.push(part);
                wake.extend(touch.parts.iter().filter_map(|&part| bodies.find(part)));
            }
        }
        self.changed_parts.sort_unstable();
        self.changed_parts.dedup();
    }

    pub fn woke(&mut self, parts: &[InstanceId]) {
        if self.touches.edges.len() != self.touches.free.len() {
            for &part in parts { self.invalidate(part); }
        }
    }

    fn mute_part(&mut self, part: InstanceId) {
        let Some(links) = self.touches.adjacent.get(part.index as usize) else { return };
        for link in links {
            let touch = &mut self.touches.edges[link.edge];
            if touch.parts[link.end] == part {
                touch.reported &= !(1 << link.end);
                touch.can_report = false;
            }
        }
    }

    pub fn sample(&mut self, bodies: &Bodies, broad: &Broad, frame: u64, sample: TouchSample, tick: Option<Substep>, nextgen: Option<&State>) {
        let mut manifold = Manifold::default();
        let parts = |p: &Pair| p.touch_order(bodies).map(|s| s.part);
        for pieces in broad.touch_pairs.chunk_by(|x, y| parts(x) == parts(y)) {
            let first = pieces[0];
            let (a, b) = (&bodies.shapes[first.0], &bodies.shapes[first.1]);
            let [first_part, second_part] = parts(&first);
            // Studio 0.747 joint-welded-contact: direct pivots preserve geometric overlap but suppress the signal.
            if broad.pivots.contains(first_part, second_part) { continue; }
            let can_report = a.can_touch && b.can_touch;
            if !can_report && self.touches.find([first_part, second_part]).is_none() { continue; }
            let sensor = !a.collidable || !b.collidable || !a.allows(b) || broad.exclusions.contains(first_part, second_part);
            if sensor && nextgen.is_some_and(|state| !sensor_meets_bounds(state, bodies, a, b)) {
                self.touches.gap((first_part, second_part), f32::NEG_INFINITY, frame, true, can_report);
                continue;
            }
            // Studio 0.747 welded glider: the 60 Hz body already overlaps on fine ticks
            // 313–315, but the first Touched and contact solve both use tick 316.
            // Studio 0.749 NextGen, events/touch-substep-onset, -start and -late (2 takes per world phase; blocks and balls,
            // CanCollide=false and NoCollisionConstraint alike, a start from rest at PH1 to PH8, with or without a teleport): a sensor
            // touch of a mover a script set moving after its birth frame is seen on the pose after substep 0, 3, 2, 3 of each frame in
            // world phase 0, 1, 2, 3, begin and end; one moving since its birth frame only on the frame's starting pose (also
            // filters/sensor-watched, enter PH18 and leave PH49 in every phase).
            let mut glimpse = false;
            let checked = self.next_generation && sensor;
            if checked {
                let scripted = [a.body, b.body].into_iter().any(|id| self.scripted.contains(&bodies.meta[id].root));
                glimpse = self.substep != if scripted { self.touch_offset } else { 0 };
            } else if !sensor && tick.is_some_and(|t| t.pair(bodies, [a.body, b.body]).is_none()) { continue; }
            let depth = pieces.iter().map(|p| {
                let (a, b) = (&bodies.shapes[p.0], &bodies.shapes[p.1]);
                if collide::collide(&a.shape, &a.pose, &b.shape, &b.pose, 0.0, &mut manifold) {
                    manifold.points[..manifold.len as usize].iter().map(|p| p.depth).fold(f32::NEG_INFINITY, f32::max)
                } else { f32::NEG_INFINITY }
            }).fold(f32::NEG_INFINITY, f32::max);
            // Studio 0.749 NextGen: a sensor touches a ball exactly tangent to it (events/filter-switch-causes phase 2 and
            // touch-interest begin there) but not an exactly tangent box (filters/sensor-watched phase 0 neither begins nor stays).
            let ball = matches!(a.shape, collide::Shape::Ball { .. }) || matches!(b.shape, collide::Shape::Ball { .. });
            let tangent = !sensor || self.next_generation && ball;
            let touching = depth > 0.0 || tangent && depth == 0.0;
            let pair = (first_part, second_part);
            if glimpse {
                // Studio 0.749 NextGen, events/touch-teleport and touch-substep-late (all four world phases): a block crossing a
                // sensor at 600 studs/s between two checked poses fires Touched and TouchEnded in that frame, and so does one
                // begun on the checked pose (phase 2, substep 2) that is out of the sensor on the published one; slower movers
                // end only on the checked pose.
                let open = self.touches.is_open([first_part, second_part]);
                if touching {
                    if !open && !self.glimpsed.contains(&pair) { self.glimpsed.push(pair); }
                } else if sample == TouchSample::Published && self.glimpsed.contains(&pair) {
                    if !open { self.touches.observe(pair, frame, sensor, can_report, TouchSample::Step, true); }
                    self.touches.gap(pair, -1.0, frame, sensor, can_report);
                }
                continue;
            }
            if touching && checked && !self.glimpsed.contains(&pair) && !self.touches.is_open([first_part, second_part]) { self.glimpsed.push(pair); }
            if touching {
                self.touches.observe(pair, frame, sensor, can_report, sample, checked);
            } else if sensor || self.touches.early_end_frame == Some(frame) {
                // In events/touch-impact a placed overlap can first clear the floor at writeback; a checked sensor pair at exactly
                // zero depth (a tangent box) is apart.
                let depth = if checked && depth == 0.0 { -f32::MIN_POSITIVE } else { depth };
                self.touches.gap(pair, depth, frame, sensor, can_report);
            }
        }
    }

    pub fn finish(&mut self, state: &mut State, bodies: &Bodies, sleep: &Sleep) {
        if self.touches.check.is_empty() { return; }
        self.touches.finish(state.sched.frame, |part| bodies.find(part).is_some_and(|id| bodies.inv_mass[id] > 0.0 && !sleep.sleeping(id)));
        let Some(names) = self.names else { return };
        for (began, (a, b), ends) in self.touches.transitions.drain(..) {
            let event = if began { names.begin } else { names.end };
            if state.dom.get(a).is_none() || state.dom.get(b).is_none() { continue; }
            for (end, (part, other)) in [(a, b), (b, a)].into_iter().enumerate() {
                if ends & (1 << end) != 0 && instance::has_event_handlers(state, part, event) {
                    instance::fire_event(state, part, event, vec![Value::Instance(other)]);
                    self.deferred_touches = true;
                    if !instance::has_event_handlers(state, part, names.begin) && !instance::has_event_handlers(state, part, names.end) {
                        self.spent.push(part);
                    }
                }
            }
        }
    }
}

pub(crate) fn signal_created(state: &mut State, part: InstanceId, event: NameId, signal: SignalId) {
    if let Some(scene) = &mut state.physics && scene.events.names.is_some_and(|n| n.begin == event || n.end == event) {
        scene.events.owners.insert(signal, part);
    }
}

pub(crate) fn subscribe(engine: &Engine, state: &mut State, signal: SignalId) -> Result<(), crate::lua::Flow> {
    if let Some(&part) = state.physics.as_ref().and_then(|scene| scene.events.owners.get(&signal)) {
        sync_interest(engine, state, part, InterestChange::Connect)?;
    }
    Ok(())
}

pub(crate) fn disconnected(engine: &Engine, state: &mut State, signal: SignalId) {
    if let Some(&part) = state.physics.as_ref().and_then(|scene| scene.events.owners.get(&signal)) {
        let _ = sync_interest(engine, state, part, InterestChange::Disconnect);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InterestChange {
    Connect,
    Disconnect,
    CanTouch,
}

/// Studio 0.747 events/touch-lifecycle: the first listener creates TouchInterest, and the last
/// disconnect removes it. Muting keeps the connections. Re-enabling creates a fresh transmitter.
/// Deleting the child by hand leaves the listeners connected and a second Connect does not replace it.
pub(super) fn sync_interest(engine: &Engine, state: &mut State, part: InstanceId, change: InterestChange) -> Result<(), crate::lua::Flow> {
    let Some(names) = state.physics.as_ref().and_then(|scene| scene.events.names) else { return Ok(()) };
    if state.dom.get(part).is_none() { return Ok(()); }
    let can_touch = state.dom.boolean(part, names.can_touch) != Some(false);
    let enabled = can_touch && (change == InterestChange::Connect
        || instance::has_event_handlers(state, part, names.begin) || instance::has_event_handlers(state, part, names.end));
    let mut owned = state.physics.take().expect("installed physics state");
    let was_listening = owned.events.listening();
    // Both 0.747 events/touch-mute takes: the muted contact remains known to the other
    // endpoint. Only the part whose CanTouch returned to true receives the second Touched.
    if change == InterestChange::CanTouch && !can_touch { owned.events.mute_part(part); }
    let changed = if enabled { owned.events.interested.insert(part) } else { owned.events.interested.remove(&part) };
    if !changed && (change != InterestChange::CanTouch || !was_listening) {
        state.physics = Some(owned);
        return Ok(());
    }
    // events/touch-sleep: connecting the floor at frame 48 reopens its resting
    // contact. Both endpoints receive TouchEnded followed by Touched.
    if change == InterestChange::Connect { owned.events.reset_part(part); } else { owned.events.invalidate(part); }
    if let Some((_, body, index)) = owned.bodies.slot(part) {
        owned.events.changed_parts.push(part);
        let mut shapes = owned.bodies.part_shapes[index].clone();
        if changed && change != InterestChange::CanTouch && owned.next_generation() {
            owned.broad.sleeping_changed(&owned.bodies, &mut owned.sleep);
            if owned.bodies.deferred_count != 0 {
                let mut to_expand = Vec::new();
                if owned.bodies.meta[body].has_deferred {
                    to_expand.push(body);
                }
                if owned.sleep.sleeping(body) {
                    owned.broad.deferred_overlapping_fixed(&owned.bodies, shapes.clone(), &mut to_expand);
                }
                if owned.expand_deferred_bodies(&engine.reflection, state, &mut to_expand) {
                    shapes = owned.bodies.part_shapes[index].clone();
                }
            }
            owned.broad.touch_interest_wakes(&owned.bodies, &owned.sleep, body, shapes.clone());
            for &id in &owned.broad.wake {
                if owned.sleep.sleeping(id) { owned.sleep_changed |= owned.sleep.wake(&mut owned.bodies, id, &mut owned.events); }
            }
        }
        if can_touch && shapes.is_empty() && owned.events.listening() {
            owned.bodies.meta[body].resized_asleep |= owned.sleep.sleeping(body);
            owned.pending.add(part);
        }
        for collider in &mut owned.bodies.shapes[shapes] {
            collider.can_touch = can_touch;
            collider.interested = enabled;
        }
    }
    // The first listener admits touch-only shapes. The last one releases them.
    let listening = owned.events.listening();
    if was_listening != listening && !owned.dirty {
        let b = &mut owned.bodies;
        for (body, meta) in b.meta.iter_mut().enumerate() {
            if !meta.valid { continue; }
            for index in meta.parts.clone() {
                let part = b.parts[index];
                let shapes = b.part_shapes[index].clone();
                let collidable = state.dom.boolean(part, owned.names.participation.collide) != Some(false);
                let can_touch = listening && state.dom.boolean(part, names.can_touch) != Some(false);
                let has_shapes = !shapes.is_empty();
                if !collidable && has_shapes != can_touch {
                    meta.resized_asleep |= owned.sleep.sleeping(body);
                    owned.pending.add(part);
                } else if listening {
                    let interested = owned.events.interested.contains(&part);
                    for collider in &mut b.shapes[shapes] {
                        collider.can_touch = can_touch;
                        collider.interested = interested;
                    }
                }
            }
        }
    }
    state.physics = Some(owned);
    if !changed { return Ok(()); }
    let child = state.dom.find_child_of_class(part, names.transmitter);
    if enabled && child.is_none() {
        let child = instance::create_named(state, &engine.reflection, names.transmitter, "TouchInterest");
        instance::set_parent(state, &engine.reflection, &engine.hooks.borrow(), child, Some(part))?;
    } else if !enabled && let Some(child) = child {
        instance::set_parent(state, &engine.reflection, &engine.hooks.borrow(), child, None)?;
        // events/touch-mute: the old transmitter fires AncestryChanged without Destroying.
        // Writing its Parent back to the part fails.
        state.dom.at_mut(child).set_flag(crate::dom::flags::PARENT_LOCKED, true);
    }
    Ok(())
}

/// Studio 0.747, measure-constraints/pair-collision: enabling the constraint on a resting
/// pair releases the moving part. Unrelated pairs in the same scene keep their contacts.
#[derive(Default)]
pub(super) struct Exclusions {
    pairs: Vec<PartPair>,
    next: Vec<PartPair>,
}

impl Exclusions {
    pub fn contains(&self, a: InstanceId, b: InstanceId) -> bool {
        !self.pairs.is_empty() && self.pairs.binary_search(&ordered(a, b)).is_ok()
    }

    /// The pair list changes only on a scene edit. Wake the endpoints of edges that
    /// actually changed, including the old endpoint of a retargeted constraint.
    pub fn rebuild(&mut self, state: &mut State, reflection: &Reflection, mut changed: impl FnMut(InstanceId)) {
        let Some(class) = reflection.class_id("NoCollisionConstraint") else { return };
        self.next.clear();
        for constraint in state.dom.instances_of_class(class) {
            let Some((world, [Some(a), Some(b)])) = crate::world::parts::no_collision_ends(state, reflection, constraint) else { continue };
            if a != b && joints::world_root(state, reflection, a) == Some(world) && joints::world_root(state, reflection, b) == Some(world) {
                self.next.push(ordered(a, b));
            }
        }
        self.next.sort_unstable();
        self.next.dedup();
        let mut old = self.pairs.iter().copied().peekable();
        let mut new = self.next.iter().copied().peekable();
        loop {
            let (a, b) = match (old.peek(), new.peek()) {
                (Some(a), Some(b)) if a == b => { old.next(); new.next(); continue; }
                (Some(a), Some(b)) if a < b => old.next(),
                (_, Some(_)) => new.next(),
                (Some(_), None) => old.next(),
                (None, None) => break,
            }.expect("a changed edge");
            changed(a);
            changed(b);
        }
        std::mem::swap(&mut self.pairs, &mut self.next);
    }
}

#[derive(Clone, Copy)]
struct Link {
    edge: usize,
    end: usize,
}

#[derive(Clone, Copy)]
struct Touch {
    parts: [InstanceId; 2],
    slots: [usize; 2],
    seen: u64,
    began: u64,
    overlap: u64,
    scheduled: bool,
    placement: bool,
    open: bool,
    reported: u8,
    can_report: bool,
    sensor: bool,
    early_end_frame: Option<u64>,
}

impl Touch {
    fn restart(&mut self, transitions: &mut Vec<(bool, PartPair, u8)>) {
        if !self.open { return; }
        if self.can_report && self.reported != 0 {
            transitions.push((false, (self.parts[0], self.parts[1]), self.reported));
        }
        self.open = false;
        self.reported = 0;
    }
}

pub(in crate::world) fn has_placements(scene: &super::Physics) -> bool {
    !scene.events.touches.placements.is_empty()
}

/// [`has_placements`] in a NextGen scene (world/broadphase.rs finish_bulk_touch_placement)
pub(in crate::world) fn has_next_generation_placements(scene: &super::Physics) -> bool {
    scene.events.next_generation && has_placements(scene)
}

/// Studio 0.747 events/touch-inline-cell-boundary: only a last shared cell lost during
/// a script placement ends the pair, even when it returns before the next physics step.
pub(in crate::world) fn finish_placements(scene: &mut super::Physics, mut separated: impl FnMut([InstanceId; 2]) -> bool) {
    let touches = &mut scene.events.touches;
    for edge in touches.placements.drain(..) {
        let touch = &mut touches.edges[edge];
        if !std::mem::take(&mut touch.placement) || !touch.open || !separated(touch.parts) { continue; }
        touch.restart(&mut touches.transitions);
        scene.events.changed_parts.push(touch.parts[0]);
    }
}

const BOTH_ENDS: u8 = 0b11;

/// Only observed pairs acquire an edge. Their moving endpoints put them on the
/// next frame's check list. Contacts between two resting bodies stay in place.
#[derive(Default)]
pub(super) struct TouchPairs {
    adjacent: Vec<Vec<Link>>,
    edges: Vec<Touch>,
    free: Vec<usize>,
    check: Vec<usize>,
    next: Vec<usize>,
    early_end_frame: Option<u64>,
    placements: Vec<usize>,
    pub transitions: Vec<(bool, PartPair, u8)>,
}

impl TouchPairs {
    fn has_open(&self, part: InstanceId) -> bool {
        self.adjacent.get(part.index as usize).is_some_and(|links| links.iter().any(|link| {
            let edge = &self.edges[link.edge];
            edge.open && edge.parts[link.end] == part
        }))
    }

    pub fn check_part(&mut self, part: InstanceId, placement: bool) {
        let Some(links) = self.adjacent.get(part.index as usize) else { return };
        for link in links {
            let touch = &mut self.edges[link.edge];
            if touch.parts[link.end] != part { continue; }
            if !touch.scheduled {
                touch.scheduled = true;
                self.check.push(link.edge);
            }
            if placement && touch.open && !touch.placement {
                touch.placement = true;
                self.placements.push(link.edge);
            }
        }
    }

    /// `checked`: a NextGen sensor pair seen on its checked pose, which no later sample in the frame keeps or ends early.
    pub fn observe(&mut self, (a, b): PartPair, frame: u64, sensor: bool, can_report: bool, sample: TouchSample, checked: bool) {
        let parts = [a, b];
        let index = parts.map(|p| p.index as usize);
        // In events/touch-impact a new overlap after flight first fires on the next
        // physical sample. A pair placed already intersecting can begin and end in one frame.
        let report_now = can_report && (sensor || sample != TouchSample::Published);
        if let Some(edge) = self.find(parts) {
            let touch = &mut self.edges[edge];
            touch.can_report = can_report;
            if !sensor && sample == TouchSample::Start && touch.reported != 0 {
                touch.early_end_frame = Some(frame);
                self.early_end_frame = Some(frame);
            }
            // Studio 0.747 events/filter-switch-causes: disabling a local NoCollisionConstraint
            // preserves this overlap. Its physical response can still separate the parts this frame.
            if touch.sensor != sensor {
                touch.sensor = sensor;
                if !checked {
                    touch.early_end_frame = Some(frame);
                    self.early_end_frame = Some(frame);
                }
            }
            if !touch.open {
                touch.open = true;
                touch.began = frame;
            }
            if report_now && touch.reported != BOTH_ENDS {
                if touch.reported == 0 { touch.began = frame; }
                self.transitions.push((true, (a, b), BOTH_ENDS ^ touch.reported));
                touch.reported = BOTH_ENDS;
            }
            touch.seen = frame;
            touch.overlap = frame;
            if sample == TouchSample::Published { touch.early_end_frame = None; }
            if !touch.scheduled {
                touch.scheduled = true;
                self.check.push(edge);
            }
            return;
        }
        if !can_report { return; }
        let last = index[0].max(index[1]);
        if self.adjacent.len() <= last { self.adjacent.resize_with(last + 1, Vec::new); }
        let slots = index.map(|i| self.adjacent[i].len());
        let reported = if report_now { BOTH_ENDS } else { 0 };
        let early_end_frame = (!sensor && sample == TouchSample::Start).then_some(frame);
        if early_end_frame.is_some() { self.early_end_frame = early_end_frame; }
        let touch = Touch { parts, slots, seen: frame, began: frame, overlap: frame, scheduled: true, placement: false, open: true,
            reported, can_report, sensor, early_end_frame };
        let edge = if let Some(i) = self.free.pop() {
            self.edges[i] = touch;
            i
        } else {
            self.edges.push(touch);
            self.edges.len() - 1
        };
        for (end, i) in index.into_iter().enumerate() { self.adjacent[i].push(Link { edge, end }); }
        self.check.push(edge);
        if report_now { self.transitions.push((true, (a, b), BOTH_ENDS)); }
    }

    fn is_open(&self, parts: [InstanceId; 2]) -> bool {
        self.find(parts).is_some_and(|edge| self.edges[edge].open)
    }

    fn find(&self, parts: [InstanceId; 2]) -> Option<usize> {
        let left = self.adjacent.get(parts[0].index as usize)?;
        let right = self.adjacent.get(parts[1].index as usize)?;
        let (links, side) = if left.len() <= right.len() { (left, 0) } else { (right, 1) };
        links.iter().find_map(|link| {
            let touch = &self.edges[link.edge];
            (touch.parts[link.end] == parts[side] && touch.parts[link.end ^ 1] == parts[side ^ 1]).then_some(link.edge)
        })
    }

    fn gap(&mut self, pair: PartPair, depth: f32, frame: u64, sensor: bool, can_report: bool) {
        let Some(edge) = self.find([pair.0, pair.1]) else { return };
        let touch = &mut self.edges[edge];
        if !sensor && touch.early_end_frame != Some(frame) { return; }
        touch.can_report = can_report;
        if touch.open {
            touch.seen = frame;
            // Studio 0.747 events/touch-pair-order: separation during frame 12 is
            // reported in frame 13. A complete transit in one frame sends both events (touch-teleport).
            if depth < 0.0 && (!sensor || touch.overlap != frame || touch.began == frame) {
                touch.open = false;
                if can_report { self.transitions.push((false, pair, touch.reported)); }
                touch.reported = 0;
            }
        }
    }

    /// Studio 0.747 seed/ball-drop: the six impacts fire Touched in the impact frame,
    /// the first five fire TouchEnded in the following frame, and the final contact rests.
    pub fn finish(&mut self, frame: u64, mut moving: impl FnMut(InstanceId) -> bool) {
        for i in 0..self.check.len() {
            let edge = self.check[i];
            let touch = &mut self.edges[edge];
            if !touch.open || touch.seen != frame {
                self.end(edge);
            } else if touch.parts.into_iter().any(&mut moving) {
                // A rebound can leave the swept bounds and drop the pair from the last
                // broadphase pass. A placed contact still ends at this publication.
                if !touch.sensor && touch.early_end_frame == Some(frame) {
                    self.end(edge);
                } else {
                    self.next.push(edge);
                }
            } else {
                touch.scheduled = false;
            }
        }
        self.check.clear();
        std::mem::swap(&mut self.check, &mut self.next);
    }

    fn end(&mut self, edge: usize) {
        let Touch { parts, slots, open, can_report, reported, .. } = self.edges[edge];
        for (part, at) in parts.into_iter().zip(slots) {
            let neighbours = &mut self.adjacent[part.index as usize];
            neighbours.swap_remove(at);
            if let Some(replacement) = neighbours.get(at) {
                self.edges[replacement.edge].slots[replacement.end] = at;
            }
        }
        self.edges[edge].open = false;
        self.free.push(edge);
        if open && can_report && reported != 0 { self.transitions.push((false, (parts[0], parts[1]), reported)); }
    }
}

/// Whether this subtree crosses the simulated Workspace with awake parts or observed contacts.
/// In Studio 0.747 events/awake-membership-writes, rejoining also withdraws the surviving assembly.
pub(crate) fn workspace_crossing(state: &State, r: &Reflection, old: &[InstanceId], new: &[InstanceId]) -> Option<bool> {
    let scene = state.physics.as_deref()?;
    let published = scene.awake_parts != 0;
    if !published && scene.events.touches.edges.len() == scene.events.touches.free.len() { return None; }
    let workspace = state.collection.departures.workspace()?;
    let placed = |chain: &[InstanceId]| {
        chain.iter().copied().find(|&node| r.class(state.dom.at(node).class).is_a(scene.names.world_root)) == Some(workspace)
    };
    let after = placed(new);
    (placed(old) != after && (published || !after)).then_some(after)
}

fn withdraw_part(state: &mut State, r: &Reflection, part: InstanceId, entering: bool, visited: &mut FxHashSet<InstanceId>) {
    if let Some(scene) = &mut state.physics {
        // Studio 0.747 touch-inline-mutations: leaving and re-entering within one callback
        // ends the observed touch. A same-Workspace reparent keeps it open.
        if !entering && scene.events.touches.has_open(part) {
            scene.events.reset_part(part);
            scene.events.changed_parts.push(part);
        }
        if let Some(body) = scene.bodies.find(part) {
            scene.withdraw_published(body);
            if !entering { return; }
        }
    }
    if visited.contains(&part) || joints::link_count(state, part) == 0 { return; }
    // A visual follower can belong to a published assembly without occupying a solver slot.
    let members = joints::assembly_parts(state, r, part);
    if let Some(scene) = &mut state.physics {
        for &member in members.iter() {
            visited.insert(member);
            if let Some(body) = scene.bodies.find(member) { scene.withdraw_published(body); }
        }
    }
}

pub(crate) fn withdraw_tree(state: &mut State, r: &Reflection, root: InstanceId, entering: bool) {
    let Some(scene) = state.physics.as_deref() else { return };
    let (part, world_root) = (scene.names.part, scene.names.world_root);
    let mut pending = Vec::new();
    let mut visited = FxHashSet::default();
    let mut node = root;
    loop {
        let instance = state.dom.at(node);
        let class = r.class(instance.class);
        if !class.is_a(world_root) {
            instance.children.copy_to(&mut pending);
            if class.is_a(part) { withdraw_part(state, r, node, entering, &mut visited); }
        }
        let Some(next) = pending.pop() else { break };
        node = next;
    }
}

pub(super) fn install(engine: &std::rc::Rc<crate::Engine>) {
    install_explosions(engine);
    let reflection = &engine.reflection;
    let (Some(class), Some(method), Some(collide), Some(touch)) = (reflection.class_id("BasePart"),
        reflection.name_id("GetTouchingParts"), reflection.name_id("CanCollide"), reflection.name_id("CanTouch")) else { return };
    if let Some(anchored) = reflection.name_id("Anchored") {
        let r = reflection.clone();
        engine.hooks.borrow_mut().add_property_hook_for(&[anchored], Box::new(move |state, id, _| {
            if state.physics.as_ref().is_some_and(|scene| scene.awake_parts != 0)
                && state.dom.get(id).is_some_and(|obj| r.class(obj.class).is_a(class))
                && state.dom.boolean(id, anchored) == Some(true) {
                withdraw_part(state, &r, id, false, &mut FxHashSet::default());
            }
        }));
    }
    engine.behaviors.borrow_mut().add_method(class, method, crate::services::method(move |lua, engine, part, _| {
        let root = joints::world_root(&engine.state.borrow(), &engine.reflection, part);
        let mut found = Vec::new();
        if let Some(world) = root.and_then(|root| crate::world::query::take_in_of(engine, root)) {
            use crate::world::{grid, query};
            let (own, centre, half) = {
                let state = engine.state.borrow();
                let own = query::solid(&state, engine, part);
                // Studio 0.747: at Size.X = 128 a saved tetrahedron reports a touching block at local X = 90.
                let (centre, half) = query::touch_reach(&state, &own);
                (own, centre, half)
            };
            // part_world, client and server 0.747: two freshly anchored overlapping blocks
            // both report the free block first, then each other, even before a physics step.
            query::walk_box(engine, world, centre - half, centre + half, grid::UNANCHORED, |near, _| {
                let state = engine.state.borrow();
                let Some(scene) = &state.physics else { return };
                let own_collide = state.dom.boolean(part, collide) != Some(false);
                let own_touch = state.dom.boolean(part, touch) != Some(false);
                let own_interest = scene.events.interested.contains(&part);
                for (other, entry) in near {
                    if *other == part { continue; }
                    // Studio 0.747 events/touch-query: a listener on either side enables both readbacks.
                    // A zero gap returns no parts, while 0.01 studs of overlap does.
                    let reported = own_collide && entry.can_collide || own_touch && state.dom.boolean(*other, touch) != Some(false)
                        && (own_interest || scene.events.interested.contains(other));
                    if reported && parts_overlap(&state, &entry.solid, &own, scene.next_generation()) {
                        found.push(*other);
                    }
                }
            });
        }
        crate::world::parts::list(lua, engine, &found)
    }));
}

/// Studio 0.747 events/touch-solids: the small box meets the cylinder's side and end but
/// misses the corner of its rectangular bounds. The tangency control in touch-query is empty, and an overlap must exceed
/// [`QUERY_OVERLAP`](crate::world::query::QUERY_OVERLAP) (Studio 0.749 fuzz-nextgen-cuts/query-exit: a ball flush with a
/// cylinder's side or a wedge's bottom turned 90 degrees is not touching).
pub(in crate::world) fn parts_overlap(state: &State, a: &crate::world::query::Solid, b: &crate::world::query::Solid, next_generation: bool) -> bool {
    if next_generation && !crate::world::query::sphere_meets_mesh_bounds(state, a, b) { return false; }
    let pose = |s: &crate::world::query::Solid| collide::Pose {
        pos: Vec3::from(s.frame.translation), rot: glam::Mat3::from(s.frame.matrix3),
    };
    let (a_pose, b_pose) = (pose(a), pose(b));
    let mut manifold = Manifold::default();
    let mut overlap = false;
    super::solver_colliders(state, a, next_generation, false, |a, local_a, _, _| {
        let pa = a_pose.compose(local_a);
        super::solver_colliders(state, b, next_generation, false, |b, local_b, _, _| {
            if overlap { return; }
            let pb = b_pose.compose(local_b);
            if collide::collide(&a, &pa, &b, &pb, 0.0, &mut manifold) {
                // Studio 0.749 tilted sheets: a synchronous sphere query near a flat
                // mesh face first reports overlap at about 0.0002 stud of penetration.
                // Every other pair must overlap by more than QUERY_OVERLAP: flush parts are not touching.
                let min_depth = if matches!((&a, &b),
                    (Shape::Ball { .. }, Shape::CookedHull { .. }) |
                    (Shape::CookedHull { .. }, Shape::Ball { .. })) { 0.0002 } else { crate::world::query::QUERY_OVERLAP };
                overlap = manifold.points[..manifold.len as usize].iter().any(|point| point.depth > min_depth);
            }
        });
    });
    overlap
}

#[derive(Clone, Copy)]
struct BlastNames {
    class: ClassId,
    workspace: ClassId,
    field: ClassId,
    position: NameId,
    radius: NameId,
    pressure: NameId,
    fraction: NameId,
    kind: NameId,
    craters: crate::reflection::EnumItemId,
    hit: NameId,
}

impl BlastNames {
    fn resolve(r: &Reflection) -> Option<Self> {
        Some(Self { class: r.class_id("Explosion")?, workspace: r.class_id("Workspace")?, field: r.class_id("ForceField")?,
            position: r.name_id("Position")?, radius: r.name_id("BlastRadius")?, pressure: r.name_id("BlastPressure")?,
            fraction: r.name_id("DestroyJointRadiusPercent")?, kind: r.name_id("ExplosionType")?,
            craters: r.enum_item("ExplosionType", "Craters")?, hit: r.name_id("Hit")? })
    }
}

fn install_explosions(engine: &std::rc::Rc<Engine>) {
    let Some(names) = BlastNames::resolve(&engine.reflection) else { return };
    // Both Studio 0.747 explosion-range takes read back radius in [0, 100] and
    // joint fraction in [0, 1]. BlastPressure preserved a negative assignment.
    for (name, upper) in [(names.radius, 100.0), (names.fraction, 1.0)] {
        let Some(info) = engine.reflection.class_property(names.class, name).cloned() else { continue };
        engine.behaviors.borrow_mut().add_setter(names.class, name, std::rc::Rc::new(move |lua, engine, blast, value| {
            let Value::Number(number) = crate::lua::convert::coerce(lua, engine, &info, &value)? else { return Ok(()) };
            crate::lua::instance::set_property(engine, blast, name, Value::Number(number.clamp(0.0, upper)));
            Ok(())
        }));
    }
    engine.state.borrow_mut().dom.count_of_class(names.class);
    let owner = std::rc::Rc::downgrade(engine);
    // Both client explosion-lifetime takes expired 162 frames after placement and
    // fired Hit again after reparenting. The two explosion-entry server intervals
    // crossed 2.75 seconds (2.76667 and 2.77083 seconds at the removal sample). Six of
    // the eight Studio 0.749 explosion-entry server takes removed every explosion 166
    // frames after it entered the game (the other two 167 and 170, one explosion each),
    // so the server removes at the first frame past 2.75 seconds, not on it.
    let lifetime = if engine.options.server() { 2.75 + 0.5 / 60.0 } else { 2.7 };
    engine.hooks.borrow_mut().hierarchy_changed.push(Box::new(move |state, id, old, new| {
        if state.dom.tracked_count(names.class) == 0 { return; }
        let Some(scene) = &mut state.physics else { return };
        let dom = &state.dom;
        if dom.at(id).class != names.class && dom.at(id).children.is_empty() { return; }
        let Some(owner) = owner.upgrade() else { return };
        // events/explosion-entry: an Explosion parented to ReplicatedStorage uses its
        // one activation there. Moving it into Workspace later did not fire Hit.
        let game = owner.world().game;
        let inside = |p| p == game || dom.is_descendant_of_home(p, game);
        if !new.is_some_and(inside) || old.is_some_and(inside) { return; }
        if dom.at(id).class == names.class {
            scene.events.arm(id, state.sched.now + lifetime);
        } else if let Some(slots) = dom.tracked_slots(names.class) {
            for &slot in slots {
                if let Some(e) = dom.id_at_slot(slot) && dom.is_descendant_of(e, id) { scene.events.arm(e, state.sched.now + lifetime); }
            }
        }
    }));
}

/// Studio 0.747 events/explosion-pulse and games/knockback-ring: Hit follows the same
/// frame's Heartbeat. The first velocity change appears at a later physics step.
pub(crate) fn heartbeat(engine: &Engine) {
    let mut state = engine.state.borrow_mut();
    let now = state.sched.now;
    loop {
        let Some(scene) = &mut state.physics else { return };
        let Some(&(when, id)) = scene.events.blast_expiries.front() else { break };
        if now + 1e-9 < when { break; }
        scene.events.blast_expiries.pop_front();
        scene.events.armed_blasts.remove(&id);
        if state.dom.get(id).is_some_and(|node| node.parent.is_some()) {
            drop(state);
            // The retained instance reports AncestryChanged and its Destroying handler stays silent.
            let _ = crate::lua::instance::set_parent(engine, id, None);
            state = engine.state.borrow_mut();
        }
    }
    let Some(scene) = &mut state.physics else { return };
    if scene.events.pending_blasts.is_empty() { return; }
    let Some(names) = scene.events.blast else { return };
    let mut pending = std::mem::take(&mut scene.events.pending_blasts);
    // At a shared expiry time Studio unparents the last-placed explosion first.
    for batch in pending.chunk_by(|a, b| a.0 == b.0) {
        scene.events.blast_expiries.extend(batch.iter().rev().copied());
    }
    drop(state);
    for (_, blast) in pending.drain(..).rev() { explode(engine, names, blast); }
    let mut state = engine.state.borrow_mut();
    let events = &mut state.physics.as_mut().expect("installed physics state").events;
    if events.pending_blasts.is_empty() { events.pending_blasts = pending; }
}

fn explode(engine: &Engine, names: BlastNames, blast: InstanceId) {
    use crate::world::{frame, gravity, grid, humanoid, parts, query};
    let workspace = engine.world().workspace;
    let (origin, radius, pressure, fraction, craters, setup) = {
        let state = engine.state.borrow();
        if state.dom.get(blast).is_none() || !state.dom.is_descendant_of_home(blast, workspace) { return; }
        let Some(setup) = state.gravity.setup.clone() else { return };
        let value = |name| state.dom.number(blast, name).unwrap_or_default() as f32;
        (state.dom.raw_get(blast, names.position).and_then(frame::vector_of).unwrap_or(Vec3::ZERO),
            value(names.radius), value(names.pressure), value(names.fraction),
            matches!(state.dom.raw_get(blast, names.kind), Some(Value::EnumItem(item)) if *item == names.craters), setup)
    };
    if radius.is_nan() || radius <= 0.0 { return; }
    if craters && pressure > 0.0 && let Some(terrain) = crate::world::terrain(engine, workspace) {
        crate::world::excavate_explosion_crater(engine, terrain, origin, radius);
    }
    let Some(world) = query::take_in_of(engine, workspace) else { return };
    let bounds = Vec3::splat(radius);
    query::walk_box(engine, world, origin - bounds, origin + bounds, grid::UNANCHORED, |near, _| {
        for &(part, entry) in near {
            if !entry.can_query { continue; }
            let radius_squared = match entry.solid.shape {
                query::Shape::Ball(r) => r * r,
                query::Shape::Cylinder(half_length, r) => half_length * half_length + r * r,
                _ => entry.solid.half_extents().length_squared(),
            };
            // Studio 0.747 events/explosion-extent: radius 10 reaches the 22-stud cube
            // (enclosing radius 19.05), and skips the 30-stud plate (21.22).
            // The 120×1×80 slab is skipped at blast radii 10 and 30 but hit at 100.
            // Both explosion-range takes exclude balls and cylinders at exactly twice
            // the blast radius while including the sample just inside (1.99 times).
            let enclosing_radius = radius_squared.sqrt();
            if enclosing_radius >= 2.0 * radius { continue; }
            // Both 0.747 explosion-contact-shapes and explosion-filters takes hit a ball's
            // box corner, missed a rotated box's world-bounds corner and skipped CanQuery=false.
            if !query::bounds_overlap_sphere(&entry.solid, origin, radius) { continue; }
            let centre = frame::translation(&entry.solid.frame);
            let offset = centre - origin;
            let distance = offset.length();
            let mut state = engine.state.borrow_mut();
            if instance::has_event_handlers(&state, blast, names.hit) {
                instance::fire_event(&mut state, blast, names.hit, vec![Value::Instance(part), Value::Number(distance as f64)]);
            }
            if pressure.is_nan() || pressure <= 0.0 { continue; }
            // Studio 0.747 events/explosion-joints: a 10-stud blast with fraction 0.5
            // detaches the joints at 2 and 5 studs, preserving the one at 8 and those under a ForceField.
            if fraction > 0.0 && distance <= radius * fraction
                && !humanoid::field_protects(&state, &engine.reflection, names.workspace, names.field, Some(part)) {
                drop(state);
                parts::break_joints(engine, &[part]);
                state = engine.state.borrow_mut();
            }
            let direction = offset.try_normalize().unwrap_or(Vec3::Y);
            let assembly = joints::assembly_parts(&mut state, &engine.reflection, part);
            let body = gravity::body_of(&state, &setup, &assembly);
            // Studio 0.747 events/explosion-shapes: at pressure 6080 a 4×2×1 block
            // receives 7 momentum units face-on or edge-on. The two-stud sphere receives
            // 4/3 and the 1×4×4 cylinder receives 17/3. Each depends on its enclosing radius.
            let impulse = direction * (pressure * radius_squared / 4560.0);
            let twist = impulse * (enclosing_radius * 0.5) + (centre - body.centre).cross(impulse);
            gravity::blast_impulse(&mut state, &engine.reflection, &setup, part, impulse, twist);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigid_physics_reports_a_coarse_impact_on_the_pairs_next_physical_start() {
        use super::super::{body::Collider, collide::{Pose, Shape}, contact::Material};
        let part = |index| InstanceId { index, generation: 1 };
        let mut bodies = Bodies::default();
        for (i, stride) in [1, 4].into_iter().enumerate() {
            let id = part(i as u32 + 1);
            let pose = Pose { pos: Vec3::Y * i as f32 * 1.125, ..Pose::IDENTITY };
            let mass = crate::world::gravity::Body { mass: 1.0, centre: pose.pos, inertia: glam::Mat3::IDENTITY };
            let body = bodies.add(part(3), &[id], mass, i == 0);
            bodies.meta[body].stride = stride;
            bodies.shapes.push(Collider { body, part: id, serial: id.index, entered: 0, shape: Shape::Ball { r: 0.5 }, floor_geometry: crate::world::physics::body::FloorGeometry::Collider, local: Pose::IDENTITY,
                from_body: Pose::IDENTITY, pose, part_index: i, centre: pose.pos, half: Vec3::splat(0.5), group: 0, mask: 0,
                collidable: true, can_touch: true, interested: true, deferred_mesh: false, material: Material::from_properties([1.0; 6]) });
        }
        let mut events = Events::new(&Reflection::shared().unwrap());
        let mut broad = Broad::default();
        let tick = |index| Some(Substep { index, dt: 1.0 / 240.0, gravity: Vec3::ZERO });
        broad.touch_pairs.push(Pair(0, 1));
        events.sample(&bodies, &broad, 78, TouchSample::Start, tick(312), None);
        bodies.shapes[1].pose.pos.y = 0.75;
        for fine in 313..316 { events.sample(&bodies, &broad, 78, TouchSample::Step, tick(fine), None); }
        events.sample(&bodies, &broad, 78, TouchSample::Published, None, None);
        events.touches.finish(78, |_| true);
        assert!(events.touches.transitions.is_empty());
        events.sample(&bodies, &broad, 79, TouchSample::Start, tick(316), None);
        assert_eq!(events.touches.transitions, [(true, (part(1), part(2)), BOTH_ENDS)]);
    }

    #[test]
    fn rigid_physics_distinguishes_a_placed_overlap_from_an_incoming_impact() {
        let pair = (InstanceId { index: 4, generation: 1 }, InstanceId { index: 5, generation: 1 });
        let mut touches = TouchPairs::default();
        touches.observe(pair, 1, false, true, TouchSample::Start, false);
        touches.gap(pair, -0.1, 1, false, true);
        touches.finish(1, |_| true);
        assert_eq!(touches.transitions, [(true, pair, BOTH_ENDS), (false, pair, BOTH_ENDS)]);

        touches.transitions.clear();
        touches.observe(pair, 4, false, true, TouchSample::Published, false);
        touches.finish(4, |_| true);
        assert!(touches.transitions.is_empty());
        touches.observe(pair, 5, false, true, TouchSample::Start, false);
        touches.gap(pair, -0.1, 5, false, true);
        touches.finish(5, |_| true);
        assert_eq!(touches.transitions, [(true, pair, BOTH_ENDS)]);
        touches.finish(6, |_| false);
        assert_eq!(touches.transitions, [(true, pair, BOTH_ENDS), (false, pair, BOTH_ENDS)]);

        touches.transitions.clear();
        touches.observe(pair, 9, false, true, TouchSample::Start, false);
        touches.finish(9, |_| true);
        assert_eq!(touches.transitions, [(true, pair, BOTH_ENDS), (false, pair, BOTH_ENDS)]);

        touches.transitions.clear();
        touches.observe(pair, 10, false, true, TouchSample::Start, false);
        touches.observe(pair, 10, false, true, TouchSample::Published, false);
        touches.finish(10, |_| true);
        assert_eq!(touches.transitions, [(true, pair, BOTH_ENDS)]);
    }

    #[test]
    fn changing_a_pivot_rechecks_only_its_resting_touch_pair() {
        let part = |index| InstanceId { index, generation: 1 };
        let (base, pivot, neighbour) = (part(1), part(2), part(3));
        let mut events = Events::new(&Reflection::shared().unwrap());
        events.interested.insert(base);
        events.touches.observe((base, pivot), 1, true, true, TouchSample::Start, false);
        events.touches.observe((base, neighbour), 1, true, true, TouchSample::Start, false);
        events.touches.finish(1, |_| false);
        events.touches.transitions.clear();
        // On re-enable the direct pivot drops out of signal sampling; its other neighbour stays asleep.
        events.pivot_changed(pivot, base);
        events.touches.finish(2, |_| false);
        assert_eq!(events.touches.transitions, [(false, (base, pivot), BOTH_ENDS)]);
        assert_eq!(events.changed_parts, [base]);
    }

    #[test]
    fn rigid_physics_only_rechecks_awake_and_invalidated_touch_pairs() {
        let part = |index| InstanceId { index, generation: 1 };
        let (floor, a, b) = (part(8), part(3), part(12));
        let mut pairs = TouchPairs::default();
        pairs.observe((floor, a), 1, true, true, TouchSample::Start, false);
        pairs.observe((b, floor), 1, true, true, TouchSample::Start, false);
        pairs.finish(1, |_| false);
        assert!(pairs.check.is_empty());
        pairs.transitions.clear();
        pairs.check_part(b, false);
        pairs.observe((b, floor), 2, true, true, TouchSample::Start, false);
        pairs.finish(2, |p| p == b);
        assert_eq!(pairs.check.len(), 1);
        pairs.finish(3, |_| false);
        assert_eq!(pairs.transitions, [(false, (b, floor), BOTH_ENDS)]);
        pairs.transitions.clear();
        pairs.check_part(floor, false);
        pairs.finish(4, |_| false);
        assert_eq!(pairs.transitions, [(false, (floor, a), BOTH_ENDS)]);
        assert_eq!(pairs.free.len(), 2);
    }
}

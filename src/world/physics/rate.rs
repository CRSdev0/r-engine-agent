use super::rows::{Clock, RateChange, SourceChange};

/// The solved-speed brackets from 0.749 s16–s17 and the free PH5 writes
/// intersect between 0.774338 and 0.774433 radians per physical start.
const ROTATION_STEP: f64 = 0.77439;

/// Studio 0.749 gravity-off-midflight: after a PreSimulation gravity edit the
/// two half starts used the old gravity, then the new one. The coarse
/// gravity-pulse control used the old value for its only start.
/// A swept contact can discard either the free prediction or the integrated path.
#[derive(Default)]
pub(super) struct GravitySamples {
    last_y: Option<f32>,
    predicted: bool,
    integrated: bool,
    /// The prediction took the old weight of a mass change this frame.
    old_weight: bool,
}

impl GravitySamples {
    pub fn begin(&mut self, old_weight: bool) {
        self.predicted = false;
        self.integrated = false;
        self.old_weight = old_weight;
    }

    /// FUZZ 2006: only the free-flight prediction takes the old weight, so a near body that the solver finds no
    /// contact for keeps the solver's pose in that frame rather than publishing the prediction.
    pub fn old_weight(&self) -> bool {
        self.old_weight
    }

    fn sample(last_y: Option<f32>, started: &mut bool, current: glam::Vec3) -> glam::Vec3 {
        let y = if *started { current.y } else { last_y.unwrap_or(current.y) };
        *started = true;
        glam::Vec3::new(current.x, y, current.z)
    }

    pub fn predict(&mut self, current: glam::Vec3) -> glam::Vec3 {
        Self::sample(self.last_y, &mut self.predicted, current)
    }

    pub fn integrate(&mut self, current: glam::Vec3) -> glam::Vec3 {
        Self::sample(self.last_y, &mut self.integrated, current)
    }

    pub fn finish(&mut self, current: glam::Vec3, integrated: bool) {
        let stepped = if integrated { self.integrated } else { self.predicted };
        if stepped { self.last_y = Some(current.y); }
    }
}

impl super::Physics {
    /// Studio 0.749 s16: writing velocity or pose can hold a resting island at a faster rate.
    /// An equal impulse wakes it and changes its velocity while retaining its normal clock.
    pub(super) fn note_rate_write(&mut self, id: super::body::BodyId) {
        if self.next_generation() && self.bodies.inv_mass[id] > 0.0 {
            self.rate_writes.add(self.bodies.meta[id].root);
        }
    }

    /// A new joint's moving end takes the velocity write's `aligned_hold` (`R_ENGINE_NEXTGEN_CONNECT_HOLD`), but it is not a
    /// write: it leaves `written_frame_end` alone, which the written-stop cut and the cut-frame split (`split_halves`)
    /// read as a velocity or pose write. A birth hold still running keeps its tick and stride (`RateChange::hold`).
    pub(super) fn note_connect_hold(&mut self, id: super::body::BodyId) {
        if self.next_generation() && self.bodies.inv_mass[id] > 0.0 {
            self.connect_holds.add(self.bodies.meta[id].root);
        }
    }

    pub(super) fn apply_rate_writes(&mut self, first: usize) {
        for &root in &self.rate_writes.items {
            let Some(id) = self.bodies.find(root) else { continue };
            let m = &mut self.bodies.meta[id];
            m.rate_change = super::rows::RateChange::aligned_hold(first, m.rate_change);
            m.written_frame_end = Some(first.saturating_add(4));
        }
        for &root in &self.connect_holds.items {
            let Some(id) = self.bodies.find(root) else { continue };
            let m = &mut self.bodies.meta[id];
            m.rate_change = super::rows::RateChange::aligned_hold(first, m.rate_change);
        }
    }

    pub(super) fn nextgen_rates(&mut self, frame: super::Frame<'_>) {
        self.rate_members.clear();
        let bodies = &mut self.bodies;
        let islands = &mut self.islands;
        let mut resting = Vec::new();
        for pair in self.broad.pairs.iter().chain(&self.broad.held) {
            let ends = [bodies.shapes[pair.0].body, bodies.shapes[pair.1].body];
            for (piece, other) in [(ends[0], ends[1]), (ends[1], ends[0])] {
                let split_from = bodies.meta[piece].split_from;
                if piece != other && bodies.meta[piece].first && split_from.is_some_and(|kept| kept != other) {
                    resting.push(piece);
                }
            }
        }
        for pair in self.broad.pairs.iter().chain(&self.broad.held) {
            let ends = [bodies.shapes[pair.0].body, bodies.shapes[pair.1].body];
            let join = !split_halves(bodies, &resting, ends, frame.schedule.first);
            rate_edge(bodies, islands, &mut self.rate_members, ends, RateLink::Contact, 4, join);
        }
        // In the two Studio 0.749 rope-mixed-starts takes, both ends of a
        // slack cable shared the faster end's clock before either felt tension.
        let connections = self.sources.connections.iter().map(|edge| (edge.bodies, 4));
        let faster = self.sources.requested_rates.iter().copied().filter(|(_, stride)| matches!(stride, 1 | 2));
        for (ends, stride) in connections.chain(faster) {
            rate_edge(bodies, islands, &mut self.rate_members, ends, RateLink::Source, stride, true);
        }
        for &id in &self.rate_members {
            let root = islands.root(id);
            let band = bodies.meta[id].band_start.unwrap_or(bodies.velocity.linear[id]);
            let stride = if frame.fixed { 1 } else { bodies.meta[id].stride.min(nextgen_stride_at(bodies, id, band)) };
            islands.stride[root] = islands.stride[root].min(stride);
            islands.rate_change[root] = islands.rate_change[root].max(bodies.meta[id].rate_change);
            let previous = bodies.meta[id].last_source_width;
            if previous != 0 && (bodies.meta[root].last_source_width == 0 || previous < bodies.meta[root].last_source_width) {
                bodies.meta[root].last_source_width = previous;
            }
            bodies.meta[root].requested_source_width = bodies.meta[root].requested_source_width.min(bodies.meta[id].requested_source_width);
        }
        // Studio 0.749 measure-contact/spawn-thin-offset and spawn-depth-floor: a part deep in an anchored one pushes
        // out 4 times a frame while its depth is at least DEEP_LADDER_CUT, then 2 times for one frame, then once.
        if !frame.fixed {
            // The deepest overlap per body.
            let mut deep: Vec<(super::body::BodyId, f32)> = Vec::new();
            for (pair, cache) in &self.contacts.current {
                if cache.len == 0 { continue; }
                let (Some(a), Some(b)) = (bodies.shapes.get(pair.0), bodies.shapes.get(pair.1)) else { continue };
                let id = match (bodies.inv_mass[a.body] > 0.0, bodies.inv_mass[b.body] > 0.0) {
                    (true, false) => a.body,
                    (false, true) => b.body,
                    _ => continue,
                };
                let depth = cache.depth_at(&a.pose, &b.pose);
                match deep.iter_mut().find(|(other, _)| *other == id) {
                    Some(entry) => if depth > entry.1 { entry.1 = depth },
                    None => deep.push((id, depth)),
                }
            }
            // measure-contact/mover-deep-overlap(-holds): a block a mover holds in the position stage climbs 0.027 a
            // coarse frame from 2.05 studs deep and stays coarse.
            let held = &self.sources.correction_rates.inputs.held;
            for &id in &self.rate_members {
                let depth = deep.iter().find(|(other, _)| *other == id).map_or(0.0, |&(_, depth)| depth);
                // The coarse push estimate against the coarse step's travel, as correction_requests_fine_step.
                let push = DEEP_LADDER_SHARE * (depth - 0.051).max(0.0);
                let travel = bodies.velocity.linear[id].length() * (4.0 / 240.0);
                let fine = !held.contains(&id)
                    && depth >= DEEP_LADDER_CUT && push > 0.6 * ((travel * travel + push * push).sqrt() + 0.05);
                let m = &mut bodies.meta[id];
                let want: u8 = if fine { 1 } else if m.deep_stride == 1 && depth > 0.0 { 2 } else { 0 };
                m.deep_stride = want;
                if want > 0 {
                    let root = islands.root(id);
                    islands.stride[root] = islands.stride[root].min(usize::from(want));
                }
            }
        }
        // The even-tick birth below holds for contact islands (the clock test's Gap cube) and islands a joint row holds
        // (zz-probe/spring-orbit, birth-force-lanes); an island only a slack rope holds takes single ticks to its boundary
        // (solver-probes/rope-mixed-starts, both takes).
        let inputs = &self.sources.correction_rates.inputs;
        let roots = |ends: &[[super::body::BodyId; 2]], islands: &mut super::Islands| -> Vec<super::body::BodyId> {
            ends.iter().flatten().filter(|&&id| bodies.live(id) && bodies.inv_mass[id] > 0.0).map(|&id| islands.root(id)).collect()
        };
        let row_roots = roots(&inputs.row_ends, islands);
        let slack_only: Vec<_> = roots(&inputs.slack_ends, islands).into_iter().filter(|root| !row_roots.contains(root)).collect();
        let recovery = &mut self.sources.correction_rates;
        recovery.begin(bodies, islands);
        for &id in &self.rate_members {
            let root = islands.root(id);
            let previous = usize::from(bodies.meta[root].last_source_width);
            let requested = recovery.source_limit(root, bodies.meta[root].requested_source_width);
            let normal = Clock::new(islands.stride[root], islands.rate_change[root]);
            let current = normal.stride_at(frame.schedule.first);
            let m = &mut bodies.meta[id];
            m.stride = normal.stride.min(requested);
            m.rate_change = islands.rate_change[root];
            let clock = Clock::new(m.stride, m.rate_change);
            m.source_change = if previous == 0 { None }
                else if requested < previous.min(current) {
                    Some(clock.promote_after_start(frame.schedule.first, previous.min(current)))
                } else { clock.rejoin_after(frame.schedule.first, previous) };
            // Studio 0.749 zz-probe/spring-orbit (CONSTRAINTS-B-O): a 120 Hz island born more than 2 ticks before its
            // birth boundary takes single ticks to the even tick before it, then two-tick steps (r0 1,1,2; r1 1,2,2).
            if m.first && m.stride == 2 && m.source_change.is_none()
                && !slack_only.contains(&root)
                && let Some(change) = m.rate_change && change.before == 1 && change.tick.saturating_sub(frame.schedule.first) > 2 {
                m.rate_change = Some(RateChange { tick: change.tick, before: 2 });
                m.source_change = Some(SourceChange::Rejoin(RateChange { tick: change.tick - 2, before: 1 }));
            }
        }
        // CORE-O's stiff-spring births (Studio 0.749 workspace-settings/stepping-stiff-spring): a spring's island takes the
        // birth schedule of its earliest-born mobile end until it is on the four-tick grid. The schedule replaces the
        // body's own birth hold (single ticks to the grid) and leaves alone any other rate change that is still pending
        // or off the grid.
        let springs = &self.sources.correction_rates.inputs.springs;
        if springs.is_empty() { return; }
        // Studio 0.749 vehicles/sprung-buggy and machines/pressure-platform (r0 solver traces): a stiff spring born
        // stretched in an island that a hinge, ball, slider, cylinder or universal joint also holds keeps the plain
        // constraint birth, single ticks to the four-tick boundary (1,1,1,1), where the schedule below gave 1,1,2.
        // Measured: creation residue 0 only, and the PrismaticConstraint (pressure-platform: a spring and a
        // PrismaticConstraint; sprung-buggy: those and a HingeConstraint). Residues 1 to 3 and the ball, cylinder and
        // universal joints follow by extension, so a miss there is a lead, not a regression.
        // R_ENGINE_NEXTGEN_SPRING_JOINED_BIRTH=0 turns it off.
        let mut joined = Vec::new();
        if spring_joined_birth() {
            for &[a, c] in &self.sources.correction_rates.inputs.rigid_ends {
                for id in [a, c] {
                    if bodies.live(id) && bodies.inv_mass[id] > 0.0 { joined.push(islands.root(id)); }
                }
            }
        }
        let mut births: Vec<(super::body::BodyId, usize)> = Vec::new();
        for &[a, c] in springs {
            for id in [a, c] {
                if bodies.live(id) && bodies.inv_mass[id] > 0.0 && bodies.meta[id].born != usize::MAX {
                    let root = islands.root(id);
                    if !joined.contains(&root) { births.push((root, bodies.meta[id].born)); }
                }
            }
        }
        for &id in &self.rate_members {
            let root = islands.root(id);
            let Some(born) = births.iter().filter(|&&(r, _)| r == root).map(|&(_, born)| born).min() else { continue };
            let m = &mut bodies.meta[id];
            let first = frame.schedule.first;
            let (birth, own) = (super::rows::RateChange { tick: (born & !3) + 4, before: 1 }, super::rows::spring_birth_change(born));
            if m.rate_change.is_some_and(|change| change != birth && change != own && (change.tick > first || change.tick & 3 != 0)) { continue; }
            let Some(clock) = super::rows::spring_birth(born, first) else { continue };
            m.stride = clock.stride;
            m.rate_change = clock.rate_change;
            m.source_change = clock.source_change;
        }
    }
}

/// Studio 0.749 zz-probe/unanchor-write-clock (CORE-O, 4 residues, 2 takes each) and FRICTION-O's
/// fo-probe/impact-friction: an assembly unanchored this frame picks its band again from the velocity its last step
/// left, on the even tick before its birth boundary (where a 120 Hz island would join its half grid) and on the
/// boundary. A cube unanchored on the floor and written to (60, -40) stud/s solves the impact on a fine step and then
/// takes 60 Hz (r0 1,1,1,1|4; r1 1,2|4; r2 1,1|4), where one written 0.3 studs above the floor keeps 120 Hz until it
/// lands (r0 1,1,2|4; r1 1,2,2,2|4).
pub(super) fn birth_bands(bodies: &mut super::Bodies, islands: &mut super::Islands, members: &[super::body::BodyId],
    next: usize, end: usize) -> bool {
    let held = newborn_hold(bodies, islands, members, next);
    let due = |m: &super::body::Assembly| {
        let Some(change) = m.rate_change else { return false };
        let half_grid = change.before == 2 && change.tick == next + 2
            && matches!(m.source_change, Some(SourceChange::Rejoin(r)) if r.tick == next && r.before == 1);
        let rejoined = match m.source_change { None => true, Some(SourceChange::Rejoin(r)) => r.tick <= next, _ => false };
        half_grid || (change.tick == next && next < end && rejoined)
    };
    let mut roots: Vec<(super::body::BodyId, usize)> = Vec::new();
    for &id in members {
        let m = &bodies.meta[id];
        if m.first && due(m) { roots.push((islands.root(id), 4)); }
    }
    if roots.is_empty() { return held; }
    roots.sort_unstable();
    roots.dedup();
    // Only islands made of such newborn bodies in contact, with no other rate request.
    for &id in members {
        let root = islands.root(id);
        let Ok(i) = roots.binary_search_by_key(&root, |&(r, _)| r) else { continue };
        let m = &bodies.meta[id];
        let alone = m.first && due(m) && m.rate_link == RateLink::Contact && m.requested_source_width == 4
            && m.deep_stride == 0 && m.rate_change == bodies.meta[root].rate_change;
        roots[i].1 = match (alone, m.band_cut) {
            (true, Some(cut)) if roots[i].1 != 0 => roots[i].1
                .min(super::turned_box_stride(bodies.velocity.linear[id], bodies.velocity.spin[id], cut))
                .min(nextgen_stride(bodies, id)),
            _ => 0,
        };
    }
    let mut changed = false;
    for &id in members {
        let root = islands.root(id);
        let Ok(i) = roots.binary_search_by_key(&root, |&(r, _)| r) else { continue };
        let band = roots[i].1;
        if band == 0 { continue; }
        let m = &mut bodies.meta[id];
        let Some(change) = m.rate_change else { continue };
        if change.tick != next {
            if band != 2 {
                m.rate_change = Some(RateChange { tick: change.tick, before: 1 });
                m.source_change = None;
                changed = true;
            }
        } else if m.stride != band {
            m.stride = band;
            changed = true;
        }
    }
    changed || held
}

/// Studio 0.749 zz-probe/newborn-neighbor (CORE-O, residues 0 and 3): a part unanchored onto a free box resting on the
/// floor, whose contact with the box solves on the part's fine birth ticks, promotes the box, and their island keeps
/// 240 Hz until the first coarse start at least 60 ticks after the part's birth boundary. A cube unanchored 0.05 deep in
/// the box on frame 14 stays fine through frame 29 at r0 and through frame 29's first tick at r3 (r-engine took 60 Hz from
/// frame 15 and crept 4 times faster, 1.9e-3 stud by frame 29); a cube or ball touching the box holds the same way at r0,
/// where its contact comes inside the fine frame, and not at r3, where it comes on a coarse step. A newborn on an
/// anchored floor alone takes its coarse rate on the boundary (unanchor-write-clock Launch). Only free bodies in contact
/// hold: a ragdoll's limbs split off by destroyed motors are newborns joined to the mature root by socket rows, and
/// quasi-games/knockback-ragdoll-chain stays exact only without the hold. R_ENGINE_NEXTGEN_NEWBORN_HOLD=0 turns it off.
fn newborn_hold(bodies: &mut super::Bodies, islands: &mut super::Islands, members: &[super::body::BodyId], next: usize)
    -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_NEWBORN_HOLD, &ON, |value| value.is_none_or(|v| v != "0")) { return false; }
    let boundary = |m: &super::body::Assembly| matches!(m.rate_change, Some(c) if c.tick == next && c.before == 1);
    let mut roots: Vec<super::body::BodyId> = Vec::new();
    for &id in members {
        let m = &bodies.meta[id];
        if m.first && m.contact && !m.constrained && boundary(m) { roots.push(islands.root(id)); }
    }
    if roots.is_empty() { return false; }
    roots.sort_unstable();
    roots.dedup();
    let mut mature = vec![false; roots.len()];
    for &id in members {
        let m = &bodies.meta[id];
        if m.first || !m.prepared || !m.contact || m.constrained || bodies.inv_mass[id] == 0.0 { continue; }
        if let Ok(i) = roots.binary_search(&islands.root(id)) { mature[i] = true; }
    }
    let mut changed = false;
    for &id in members {
        let Ok(i) = roots.binary_search(&islands.root(id)) else { continue };
        let m = &mut bodies.meta[id];
        if !mature[i] || !boundary(m) { continue; }
        m.rate_change = Some(RateChange::hold(next, m.rate_change, 1));
        m.source_change = None;
        changed = true;
    }
    changed
}

/// The share of a deep overlap (less 0.051 studs) one coarse push removes (spawn-depth-floor).
const DEEP_LADDER_SHARE: f32 = 0.0975;
/// The depth, in studs, from which a part in an anchored one pushes out 4 times a frame (spawn-thin-offset).
const DEEP_LADDER_CUT: f32 = 0.82;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RateLink { Free, Contact, IndependentDrive, Source }

impl RateLink {
    pub fn has_source(self) -> bool { matches!(self, Self::IndependentDrive | Self::Source) }
}

#[derive(Default)]
pub(super) struct CorrectionRates {
    pub inputs: super::rows::CorrectionRateInputs,
    roots: Vec<super::body::BodyId>,
    recovering: Vec<RecoveringComponent>,
}

struct RecoveringComponent {
    root: super::body::BodyId,
    next_width: Option<usize>,
}

impl CorrectionRates {
    fn begin(&mut self, bodies: &super::Bodies, islands: &mut super::Islands) {
        self.recovering.clear();
        let mobile = |id: super::body::BodyId| bodies.live(id) && bodies.meta[id].prepared && !bodies.meta[id].held && bodies.inv_mass[id] != 0.0;
        for &id in &self.inputs.initially_fine {
            if !mobile(id) { continue; }
            let root = islands.root(id);
            if islands.stride[root] > 1 && bodies.meta[root].requested_source_width > 1 {
                self.recovering.push(RecoveringComponent { root, next_width: None });
            }
        }
        // Studio 0.749 fuzz-reduce-c1/r1337-nocontact, r1350-nocontact and r1373-nocontact (r0 solver traces): a body born
        // off its PrismaticConstraint or CylindricalConstraint rail moves 0.2 to 0.28 stud onto it on each fine birth tick,
        // and its island keeps 240 Hz across the birth boundary where its speed asks for 60 (r-engine took one 1/60 start there
        // and promoted only after it). r1373's corner wedge reaches the rail on its second fine tick of frame 2 and takes
        // 60 Hz from frame 3. A mature joint whose end's last step was fine and corrected it by more than
        // `rows::FINE_CORRECTION_FLOOR` keeps its island fine from the frame start, and `release` frees it as it does an
        // initially fine one. The travel does not weigh in: Studio holds after last-tick corrections of 0.054 stud or more
        // (21 boundaries, r1337 f2 to f14 and r1350 f2 to f9; at r1337 f3 against 0.037 stud of travel) and goes coarse
        // after 0.017 (r1350 f10), 0.002 (r1337 f15) and 3e-7 (r1373 f2). R_ENGINE_NEXTGEN_FINE_CORRECTION_HOLD=0 turns it off.
        if fine_correction_hold() {
            const FLOOR: f32 = super::rows::FINE_CORRECTION_FLOOR;
            for &[a, b] in &self.inputs.linear {
                for id in [a, b] {
                    if !mobile(id) || bodies.meta[id].last_source_width != 1 { continue; }
                    if (bodies.correction.linear[id] / 240.0).length_squared() <= FLOOR * FLOOR { continue; }
                    let root = islands.root(id);
                    if islands.stride[root] > 1 && bodies.meta[root].requested_source_width > 1 {
                        self.recovering.push(RecoveringComponent { root, next_width: None });
                    }
                }
            }
        }
        self.recovering.sort_unstable_by_key(|group| group.root);
        self.recovering.dedup_by_key(|group| group.root);
    }

    fn component(&self, root: super::body::BodyId) -> Option<usize> {
        self.recovering.binary_search_by_key(&root, |group| group.root).ok()
    }

    pub fn source_limit(&self, root: super::body::BodyId, requested: u8) -> usize {
        if self.component(root).is_some() { 1 } else { usize::from(requested) }
    }

    /// In both r1 rigid-position-size recordings the three-stud drive takes
    /// three fine starts and the aligned coarse start within the third callback.
    /// Test the correction that was actually delivered on the fine step.
    pub fn release(&mut self, bodies: &mut super::Bodies, islands: &mut super::Islands, tick: super::Substep) -> bool {
        if self.recovering.is_empty() { return false; }
        for group in &mut self.recovering { group.next_width = None; }
        for &id in &bodies.awake {
            let root = islands.root(id);
            let Some(i) = self.component(root) else { continue };
            let m = &bodies.meta[id];
            let group = &mut self.recovering[i];
            let width = group.next_width.get_or_insert(islands.stride[root]);
            if *width == 1 { continue; }
            if m.clock().starting(tick.index) != Some(1)
                || super::rows::correction_requests_fine_step(bodies.velocity.linear[id] * tick.dt, bodies.correction.linear[id] * tick.dt) {
                *width = 1;
            } else {
                *width = (*width).min(usize::from(m.requested_source_width)).min(nextgen_stride(bodies, id));
            }
        }
        if !self.recovering.iter().any(|group| group.next_width.is_some_and(|width| width > 1)) { return false; }
        for &id in &bodies.awake {
            let Some(i) = self.component(islands.root(id)) else { continue };
            let Some(width) = self.recovering[i].next_width.filter(|&width| width > 1) else { continue };
            let m = &mut bodies.meta[id];
            m.stride = width;
            let clock = Clock::new(width, m.rate_change);
            m.source_change = Some(clock.rejoin_after_start(tick.index, 1));
        }
        self.recovering.retain(|group| group.next_width.is_none_or(|width| width == 1));
        true
    }

    /// Studio 0.749 mature pivot and rod edits: both ends keep the impulse of
    /// the old physical start. A large solved correction on either mobile end
    /// makes the connected bodies start again on the next fine tick.
    pub fn promote(&mut self, bodies: &mut super::Bodies, islands: &mut super::Islands,
        members: &[super::body::BodyId], tick: super::Substep, contacts: bool) -> bool {
        self.roots.clear();
        let requests = |id: super::body::BodyId, velocity: glam::Vec3, correction: glam::Vec3, birth: bool, written_cut: bool| {
            let m = &bodies.meta[id];
            if (m.first && !birth) || !m.prepared || m.held || bodies.inv_mass[id] == 0.0 { return false; }
            let Some((width, dt)) = tick.duration(m.clock()) else { return false };
            // Studio 0.749 cone-stop-rate and cone-stop-fine (residue 0): a hinge or cone rod written 2 degrees past its
            // stop takes 240 Hz in the write's frame, and 1.75 degrees stays at 60. The stop corrects the overrun less
            // its 1-degree slop, so the step falls between 0.75 and 1 degree. Only the write's own frame: in
            // ballsocket-twist-restitution a bar spun at PH10 hits its twist stop at f16, inside the write's 60-tick
            // hold, and stays at 60 Hz. Elsewhere the travel ratio stands: angular-stop-rate edits the limit, and
            // there the cut is 0.075 at zero travel.
            if written_cut && m.written_frame_end.is_some_and(|end| tick.index < end) {
                return width > 1 && (correction * dt).length() > WRITTEN_STOP_CORRECTION;
            }
            width > 1 && super::rows::correction_requests_fine_step(velocity * dt, correction * dt)
        };
        // Studio's ten-box stack crosses the travel threshold on its coarse
        // PH8 solve and takes three more fine starts. The five-box stack stays coarse.
        if contacts {
            for &id in members {
                let m = &bodies.meta[id];
                if m.valid && m.rate_link == RateLink::Contact && m.contact
                    && requests(id, bodies.velocity.linear[id], bodies.correction.linear[id], false, false) {
                    self.roots.push(islands.root(id));
                }
            }
        }
        for (edges, velocity, correction, birth, written_cut) in [
            (&self.inputs.linear, &bodies.velocity.linear, &bodies.correction.linear, false, false),
            (&self.inputs.birth_linear, &bodies.velocity.linear, &bodies.correction.linear, true, false),
            (&self.inputs.angular, &bodies.velocity.spin, &bodies.correction.spin, false, true),
            (&self.inputs.stop_linear, &bodies.velocity.linear, &bodies.correction.linear, false, false),
            // A TorsionSpring stop is angular but takes no written-frame cut: its rate follows the travel rule alone
            // (measure-constraints/torsion-stop-angle splits its arms there, `articulated::distance_stop_rate`).
            (&self.inputs.stop_angular, &bodies.velocity.spin, &bodies.correction.spin, false, false),
        ] {
            for &[a, b] in edges {
                if !bodies.live(a) || !bodies.live(b) || bodies.meta[a].world != bodies.meta[b].world { continue; }
                for id in [a, b] {
                    if requests(id, velocity[id], correction[id], birth, written_cut) {
                        self.roots.push(islands.root(id));
                        break;
                    }
                }
            }
        }
        if self.roots.is_empty() { return false; }
        self.roots.sort_unstable();
        self.roots.dedup();
        for &id in members {
            if !bodies.live(id) || self.roots.binary_search(&islands.root(id)).is_err() { continue; }
            let m = &mut bodies.meta[id];
            let clock = m.clock();
            if let Some((width, _)) = tick.duration(clock) && width > 1 {
                m.stride = 1;
                m.source_change = Some(clock.promote_after_start(tick.index, width));
            }
        }
        true
    }
}

/// The angular stop correction, in radians per step, that takes a written body to the fine rate.
const WRITTEN_STOP_CORRECTION: f32 = 0.015;

/// Studio 0.749 float-probes/write-timing (FLOAT-O WRITE-TIMING, world phases 0-3): a joint cut installs the joint's
/// Part0 side fresh, and that side steps its own birth span (a velocity written in the cut frame carries 4 / 7 / 6
/// ticks at phases 0-2, resting or asleep, as a fresh flying piece does), while the side that kept the old assembly
/// keeps its clock and its mechanism-edit hold. The two halves still touch, but in the cut frame their contact does
/// not put them on one clock when the fresh piece rests on something else (`resting`); a cut pair in flight keeps
/// one clock (FW is exact that way at every phase). Their contact row is still solved, on every tick either half
/// steps; on a tick only one half steps, the other is a fixed end at its retained velocity and takes no impulse.
/// Only a cut whose assembly took a velocity or pose write in the cut frame splits (the kept body's
/// `written_frame_end`, so a write to either half before the reassembly counts): the probe measures a Part0-only write
/// (WA), a Part1-only write (WB) and both (ZW), and nothing else. Splitting every cut raised the peak error of a
/// script cut with no write (joint-breaks/weld-break-overlap, 0.032 -> 0.129) and of death joint breaks
/// (measure-humanoid/death-collision, characters/loose-limbs-stairs) on the full board.
/// Phase 3 is not fitted: Studio's Part0 carries 3|2 ticks, r-engine 5|4 with the split and 4|4 without it, and the split
/// moves its position further from Studio there (0.67 against 0.58 stud). R_ENGINE_CUT_BIRTH_CLOCK=0 joins them again.
fn split_halves(bodies: &super::Bodies, resting: &[super::body::BodyId], [a, b]: [super::body::BodyId; 2],
    first: usize) -> bool {
    let split = |piece: super::body::BodyId, kept: super::body::BodyId| {
        let m = &bodies.meta[piece];
        m.first && m.split_from == Some(kept) && !bodies.meta[kept].first && resting.contains(&piece)
            && bodies.meta[kept].written_frame_end == Some(first.saturating_add(4))
    };
    a != b && (split(a, b) || split(b, a))
}

/// Kill switch for [`split_halves`]: `R_ENGINE_CUT_BIRTH_CLOCK=0` (read once).
pub(super) fn cut_birth_clock() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_CUT_BIRTH_CLOCK, &ON, |v| v.is_none_or(|v| v != "0"))
}

fn rate_edge(bodies: &mut super::Bodies, islands: &mut super::Islands, members: &mut Vec<super::body::BodyId>,
    [a, b]: [super::body::BodyId; 2], link: RateLink, stride: usize, join: bool) {
    if !bodies.live(a) || !bodies.live(b) || bodies.meta[a].world != bodies.meta[b].world
        || bodies.meta[a].held || bodies.meta[b].held { return; }
    let awake = [a, b].map(|id| bodies.meta[id].prepared && bodies.inv_mass[id] > 0.0);
    if join && a != b && awake == [true, true] { islands.join(a, b); }
    for (id, active) in [a, b].into_iter().zip(awake) {
        if !active { continue; }
        let m = &mut bodies.meta[id];
        m.requested_source_width = m.requested_source_width.min(stride as u8);
        if m.rate_link == RateLink::Free { members.push(id); }
        m.rate_link = match (m.rate_link, link) {
            (RateLink::Free | RateLink::IndependentDrive, RateLink::Source) if a == b => RateLink::IndependentDrive,
            (_, RateLink::Source) => RateLink::Source,
            (RateLink::Free, _) => link,
            (prior, _) => prior,
        };
        m.near = true;
    }
}

fn nextgen_stride(bodies: &super::Bodies, id: super::body::BodyId) -> usize {
    nextgen_stride_at(bodies, id, bodies.velocity.linear[id])
}

fn nextgen_stride_at(bodies: &super::Bodies, id: super::body::BodyId, velocity: glam::Vec3) -> usize {
    if bodies.meta[id].rate_link == RateLink::IndependentDrive
        && let super::FlightShape::Cube { speed_cut } = bodies.meta[id].flight_shape {
        return super::cube_stride(velocity, speed_cut).min(nextgen_angular_stride(bodies.velocity.spin[id]));
    }
    // Studio 0.749 probe-core-o/ghost-band (2 takes) moves a falling 2x1.5x1 part with an AlignOrientation or BodyGyro
    // to 120 Hz on the same frame as a bare one (PH20, the 1.5-stud cut of 63 stud/s), with or without collision
    // geometry. The extent below would fall back to the 1-stud minimum edge for a part without collidable shapes and
    // promote it at PH16 (perf-baseline/movers-grouped).
    if bodies.meta[id].rate_link == RateLink::IndependentDrive
        && let super::FlightShape::Cuboid { speed_cut } = bodies.meta[id].flight_shape {
        return super::swept_box_stride(velocity, speed_cut).min(nextgen_angular_stride(bodies.velocity.spin[id]));
    }
    nextgen_linear_stride(bodies, id).min(nextgen_angular_stride(bodies.velocity.spin[id]))
}

pub(super) fn nextgen_linear_stride(bodies: &super::Bodies, id: super::body::BodyId) -> usize {
    let velocity = bodies.velocity.linear[id];
    let speed = velocity.length();
    // Studio 0.749 slab controls at 60 studs/s along X: four studs along
    // motion gave 60 Hz and one stud gave 120 Hz.
    let along = velocity.normalize_or_zero();
    let mut extent = 0.0_f32;
    if speed > 0.0 {
        for c in &bodies.shapes[bodies.meta[id].shapes.clone()] {
            let axes = c.pose.rot;
            let half = axes.x_axis.dot(along).abs() * c.half.x + axes.y_axis.dot(along).abs() * c.half.y
                + axes.z_axis.dot(along).abs() * c.half.z;
            extent = extent.max(2.0 * half);
        }
    }
    let extent = if extent > 0.0 { extent } else { bodies.meta[id].min_edge };
    super::box_stride(speed, super::linear_speed_cut(extent))
}

/// Studio 0.749 measure-constraints/small-sphere-spring at residues 1-3 (NEXTGEN-CORE's solver traces): spring balls born
/// off the four-tick grid take single ticks to it, and on the grid each constraint island takes the rate its own speed
/// and spin ask for then, not the one its creation velocity gave at the frame start. At r2 the spinning `small` and `weak`
/// balls keep 240 Hz on the grid tick while `centre` (pulled back to about its creation speed) and `large` take 60, and
/// `centre` returns to 240 on the next tick by its speed; at r1 all three small balls keep 240. r-engine stepped all five at
/// 60 Hz there, and a ball saturated at MaxForce 64 on 0.0038 mass ran away. The flight and contact bands have their own
/// rules; this one is for newborns on the single-tick birth hold that a constraint links (`RateLink::Source`).
/// R_ENGINE_NEXTGEN_CONSTRAINT_BIRTH_BAND=0 turns it off.
pub(super) fn constraint_birth_bands(bodies: &mut super::Bodies, islands: &mut super::Islands,
    members: &[super::body::BodyId], next: usize) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_CONSTRAINT_BIRTH_BAND, &ON, |v| v.is_none_or(|v| v != "0")) { return false; }
    let half_grid = constraint_half_grid_enabled();
    let due = |m: &super::body::Assembly| m.first && m.rate_link == RateLink::Source
        && matches!(m.rate_change, Some(change) if change.tick == next && (change.before == 1
            || half_grid && change.before == 2
                && matches!(m.source_change, Some(SourceChange::Rejoin(r)) if r.tick + 2 == next && r.before == 1)));
    let mut roots: Vec<(super::body::BodyId, usize)> = Vec::new();
    for &id in members {
        if !bodies.live(id) || !due(&bodies.meta[id]) { continue; }
        let root = islands.root(id);
        let band = nextgen_stride(bodies, id);
        match roots.iter_mut().find(|entry| entry.0 == root) {
            Some(entry) => entry.1 = entry.1.min(band),
            None => roots.push((root, band)),
        }
    }
    let mut changed = false;
    for &id in members {
        let root = islands.root(id);
        let Some(&(_, band)) = roots.iter().find(|entry| entry.0 == root) else { continue };
        let m = &mut bodies.meta[id];
        if band < m.stride {
            m.stride = band;
            changed = true;
        }
    }
    changed
}

/// Kill switch for the fine correction hold in `CorrectionRates::begin`: `R_ENGINE_NEXTGEN_FINE_CORRECTION_HOLD=0` (read once).
fn fine_correction_hold() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_FINE_CORRECTION_HOLD, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// Kill switch for the plain birth of a stiff spring's island that another joint holds: `R_ENGINE_NEXTGEN_SPRING_JOINED_BIRTH=0`
/// (read once).
fn spring_joined_birth() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_SPRING_JOINED_BIRTH, &ON, |v| v.is_none_or(|v| v != "0"))
}

fn constraint_half_grid_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_CONSTRAINT_HALF_GRID, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// Studio 0.749 fuzz-reduce-c1/r1121-noballast, -upright and -block (r0): a thin cylinder born at rest, pulled by a
/// non-kinematic AnimationConstraint saturated at MaxForce 4 toward an anchored part, moves 11/10 of r-engine's four 1/240
/// steps in frame 1 at the same velocity: Studio steps 1,1,2 (its spin passes the 120 Hz band within two ticks, 58 rad/s
/// by frame 1). A newborn island a joint row holds that is still on its single-tick birth hold picks its band again on
/// the even tick before its birth boundary, from the speed and spin its steps left, and on 120 Hz takes one two-tick
/// step to the boundary. That is the half grid the frame-start rule in `nextgen_rates` gives an island born at 120 Hz
/// (zz-probe/spring-orbit), and the even-tick pick `birth_bands` makes for contact newborns. Slower islands keep single
/// ticks (measure-constraints/animation-transform's AnimationConstraint cubes: four 1/240 steps in Studio's trace), and
/// an island only slack ropes hold keeps them too (solver-probes/rope-mixed-starts). On the boundary the island picks
/// its band again in `constraint_birth_bands`. `birth_bands` reads the same rate and Rejoin markers later in the tick as
/// its own half grid and leaves these islands alone only because its `alone` gate needs `RateLink::Contact`.
/// R_ENGINE_NEXTGEN_CONSTRAINT_HALF_GRID=0 turns it off.
pub(super) fn constraint_half_grid(bodies: &mut super::Bodies, islands: &mut super::Islands,
    members: &[super::body::BodyId], next: usize, row_ends: &[[super::body::BodyId; 2]]) -> bool {
    if !constraint_half_grid_enabled() { return false; }
    let due = |m: &super::body::Assembly| m.first && m.rate_link == RateLink::Source && m.source_change.is_none()
        && matches!(m.rate_change, Some(change) if change.before == 1 && change.tick == next + 2);
    let mut roots: Vec<(super::body::BodyId, usize)> = Vec::new();
    for &id in members {
        if !bodies.live(id) || !due(&bodies.meta[id]) { continue; }
        let root = islands.root(id);
        let band = nextgen_stride(bodies, id);
        match roots.iter_mut().find(|entry| entry.0 == root) {
            Some(entry) => entry.1 = entry.1.min(band),
            None => roots.push((root, band)),
        }
    }
    roots.retain(|&(root, band)| band == 2 && row_ends.iter().flatten()
        .any(|&id| bodies.live(id) && bodies.inv_mass[id] > 0.0 && islands.root(id) == root));
    if roots.is_empty() { return false; }
    let mut changed = false;
    for &id in members {
        let root = islands.root(id);
        if !roots.iter().any(|entry| entry.0 == root) { continue; }
        let m = &mut bodies.meta[id];
        let Some(change) = m.rate_change else { continue };
        if !due(m) { continue; }
        m.rate_change = Some(RateChange { tick: change.tick, before: 2 });
        m.source_change = Some(SourceChange::Rejoin(RateChange { tick: next, before: 1 }));
        changed = true;
    }
    changed
}

/// A constraint island's rate after one of its steps: its speed band and, with `R_ENGINE_NEXTGEN_ISLAND_SPIN` not `0`, the turn
/// its spin makes per step. Studio 0.749 measure-constraints/small-sphere-spring f2: the 0.2-stud `weak` ball, pulled at
/// an offset by a spring saturated at MaxForce 1, starts the frame at 120 Hz on its spin (58 rad/s) while moving at
/// 6 stud/s. After that step its spin has swung by hundreds of rad/s, and it takes 240 Hz from the next tick beside the
/// other two spring balls (one 240 Hz solve of three bodies on ticks 1-3). The 1-stud `large` ball spins at under
/// 12 rad/s and keeps 60 Hz.
pub(super) fn nextgen_island_stride(bodies: &super::Bodies, id: super::body::BodyId) -> usize {
    let linear = nextgen_linear_stride(bodies, id);
    if !island_spin_enabled() { return linear; }
    linear.min(nextgen_angular_stride(bodies.velocity.spin[id]))
}

fn island_spin_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_ISLAND_SPIN, &ON, |v| v.is_none_or(|v| v != "0"))
}

fn nextgen_angular_stride(spin: glam::Vec3) -> usize {
    let speed = f64::from(spin.length());
    if speed * 4.0 / 240.0 <= ROTATION_STEP { 4 } else if speed * 2.0 / 240.0 <= ROTATION_STEP { 2 } else { 1 }
}

/// A free body keeps the damping impulse of the start on which its spin promotes.
/// Near a boundary the new rate can outlast the speed that originally selected it.
#[derive(Default)]
pub(super) struct FlightSpin {
    hold_until: usize,
    promote_at: usize,
    held: u8,
    requested: u8,
    old_effort: u8,
}

impl FlightSpin {
    pub fn begin(&mut self, first: usize) {
        self.old_effort = 0;
        if first >= self.hold_until { self.held = 0; }
    }

    pub fn active(&self) -> bool { self.requested != 0 || self.held != 0 }

    pub fn solved(&mut self, clock: Clock, at: usize, effort: usize, spin: glam::Vec3) {
        let stride = nextgen_angular_stride(spin);
        self.requested = if stride < 4 { stride as u8 } else { 0 };
        if stride < effort {
            let hold = RateChange::hold(at + stride, clock.rate_change, stride);
            self.hold_until = hold.tick;
            self.held = stride as u8;
            self.promote_at = at;
            self.old_effort = effort as u8;
        }
    }

    pub fn clock(&self, mut clock: Clock) -> Clock {
        if self.requested != 0 { clock.stride = clock.stride.min(usize::from(self.requested)); }
        if self.old_effort != 0 {
            clock.stride = clock.stride.min(usize::from(self.held));
            clock.source_change = Some(clock.promote_after_start(self.promote_at, usize::from(self.old_effort)));
        } else if self.held != 0 {
            clock.source_change = Some(SourceChange::Rejoin(RateChange { tick: self.hold_until, before: usize::from(self.held) }));
        }
        clock
    }
}

impl super::body::Assembly {
    /// Studio 0.749 first-spin-650: the first two fine impulses brought the
    /// body to 49.25 rad/s, and the next half-step impulse to 98.5 rad/s.
    pub fn rate_after_drive(&mut self, tick: usize, width: usize, incoming: glam::Vec3, linear: glam::Vec3,
        spin: glam::Vec3, limit: usize) -> Option<usize> {
        let mut stride = nextgen_angular_stride(spin).min(limit);
        if let super::FlightShape::Cube { speed_cut } = self.flight_shape {
            // In all eight winch-endpoint-clock takes, the independent cube
            // crossed both linear bands under force and rejoined while braking.
            let next = super::cube_stride(linear, speed_cut);
            stride = stride.min(next);
            // In the eight 0.749 body-position-startup takes a newly driven
            // cube could take a half step two ticks before the first coarse
            // start. The 20-stud goal changed bands again before that slot.
            if self.first && width == 1 && next == 2 && stride == 2
                && let Some(change) = &mut self.rate_change
                && change.before == 1 && change.tick.checked_sub(tick) == Some(3) {
                change.before = 2;
                self.stride = 2;
                self.source_change = Some(Clock::new(2, self.rate_change).rejoin_after_start(tick, 1));
                return Some(2);
            }
            // The half- and triple-size cubes retained a promotion through
            // frame twelve while the position drive slowed them below its cut.
            if next < width {
                self.rate_change = Some(RateChange::hold(tick + next, self.rate_change, next));
            }
            if stride > self.stride && next <= super::cube_stride(incoming, speed_cut) { return None; }
        } else if matches!(self.flight_shape, super::FlightShape::Ball) {
            // FUZZ r1167-noweld (a 0.2-stud ball under VectorForce 24 and BodyPosition): Studio published five fine
            // ticks in frame 2, so vx 86.94 there; without this branch r-engine published four (75.45, 10 studs off by f30).
            // Studio 0.749 mover-props/lineforce-inverse-square, both takes: Ball2 (2 studs) began frame 128 at
            // 31.01 stud/s and left its 60 Hz drive at 119.87, past the ball's 78 stud/s band. Studio kept the whole
            // 1/60 s impulse, moved the ball 1/120 s and stepped the rest of the frame at 120 Hz (x 11.7398415,
            // vx 116.059738, both to the last digit). Only the faster band is measured, so a ball never coarsens here.
            let next = super::box_stride(linear.length(), super::linear_speed_cut(self.min_edge));
            stride = stride.min(next).min(self.stride);
            if next < width {
                self.rate_change = Some(RateChange::hold(tick + next, self.rate_change, next));
            }
        } else {
            stride = stride.min(self.stride);
        }
        if stride == self.stride { return None; }
        if stride > self.stride {
            self.source_change = Some(Clock::new(stride, self.rate_change).rejoin_after_start(tick, width));
        }
        self.stride = stride;
        Some(stride)
    }
}

/// The linear speed grade of an independently driven assembly. Keep it across callbacks so
/// a reversal near the target does not immediately cancel a promotion.
#[derive(Default)]
pub(super) struct DrivenRate {
    pub ceiling: Option<usize>,
    stride: usize,
    next_tick: usize,
    hold_until: usize,
    birth_boundary: Option<usize>,
}

impl DrivenRate {
    pub fn clock(&self, mut clock: Clock) -> Clock {
        if self.ceiling.is_some_and(|limit| limit > 0) && let Some(change) = &mut clock.rate_change
            && self.birth_boundary == Some(change.tick) {
            // The first step was fine. A driven body can join its half-step grid
            // before a slow free body reaches its first coarse boundary.
            change.before = clock.stride;
        }
        clock
    }

    pub fn select(&mut self, clock: Clock, tick: usize, cold: bool, want: usize, limit: usize) -> usize {
        let phase = clock.rate_change.map_or(0, |change| change.tick);
        if cold {
            self.stride = 1;
            self.hold_until = 0;
            self.birth_boundary = clock.rate_change.map(|change| change.tick);
        } else {
            if self.stride == 0 || self.next_tick != tick {
                self.stride = clock.stride;
                self.hold_until = 0;
            }
            let want = want.min(limit);
            if tick.wrapping_sub(phase).is_multiple_of(want) && (want <= self.stride || tick >= self.hold_until) {
                if want < self.stride { self.hold_until = tick.saturating_add(60); }
                self.stride = want;
            }
        }
        self.next_tick = tick.wrapping_add(1);
        self.stride = self.stride.min(limit);
        self.stride
    }
}

#[cfg(test)]
mod tests {
    use crate::{Engine, Options, PhysicsSolver, RunContext, world::tests::run};

    #[test]
    fn nextgen_filter_wake_keeps_the_frame_clock_only_in_the_awake_lag() {
        // Studio 0.749 events/filter-sleep-frame (residue 1): balls resting inside walls under a NoCollisionConstraint
        // are released one a frame. Those released while GetNumAwakeParts still counts them (up to the frame after they
        // froze) push out one depenetration step a frame (−1.5 → −1.52192307); those released once the count dropped take
        // the residue-1 release hold's four (−1.58148968). The "masked" lanes also write their own ball's group mask in the
        // same slice, which wakes the ball through its open touch first (events/filter-switch-causes, TogetherStill;
        // events/filter-group-sleeper): the same split. The "property" lanes are let into their wall by their own group
        // (one that doesn't collide with Default) and released by writing CollisionGroup = "Default"
        // (events/filter-sleep-property): the same split, beside the masked lanes (the frame's registry write wakes the
        // ball in update_masks) and alone (the part's re-index wakes it).
        for kinds in [r#""plain", "masked", "property""#, r#""property""#] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(1), None);
            run(&vm, &engine, &r#"
                workspace.Gravity = 0
                local service = game:GetService("PhysicsService")
                local post = game:GetService("RunService").PostSimulation
                local first, last = 24, 38
                local kinds = { KINDS }
                local lanes = {}
                service:RegisterCollisionGroup("Apart")
                service:CollisionGroupSetCollidable("Apart", "Default", false)
                for frame = first, last do
                    local group = "Lane" .. frame
                    service:RegisterCollisionGroup(group)
                    for index, kind in kinds do
                        local z = (frame * 3 + index) * 24
                        local wall = Instance.new("Part")
                        wall.Size, wall.Position, wall.Anchored = Vector3.new(2, 8, 8), Vector3.new(0, 100, z), true
                        wall.Parent = workspace
                        local ball = Instance.new("Part")
                        ball.Shape, ball.Size, ball.Position = Enum.PartType.Ball, Vector3.one * 2, Vector3.new(-1.5, 100, z)
                        if kind == "masked" then ball.CollisionGroup = group end
                        if kind == "property" then ball.CollisionGroup = "Apart" end
                        ball.Parent = workspace
                        ball:SetNetworkOwner(nil)
                        local exclusion = nil
                        if kind ~= "property" then
                            ball.Touched:Connect(function() end)
                            exclusion = Instance.new("NoCollisionConstraint")
                            exclusion.Part0, exclusion.Part1, exclusion.Parent = wall, ball, wall
                        end
                        lanes[kind .. frame] = { ball = ball, exclusion = exclusion, group = group }
                    end
                end
                local all, frame, dropped, moved = #kinds * (last - first + 1), 0, nil, {}
                local function read(at)
                    for _, kind in kinds do moved[kind .. at] = lanes[kind .. at].ball.Position.X end
                end
                while frame < last do
                    post:Wait()
                    frame += 1
                    if frame > first then read(frame - 1) end
                    if not dropped and workspace:GetNumAwakeParts() < all then dropped = frame end
                    if frame >= first then
                        for _, kind in kinds do
                            local lane = lanes[kind .. frame]
                            if lane.exclusion then lane.exclusion.Enabled = false end
                            if kind == "masked" then service:CollisionGroupSetCollidable(lane.group, lane.group, true) end
                            if kind == "property" then lane.ball.CollisionGroup = "Default" end
                        end
                    end
                end
                post:Wait()
                read(last)
                assert(dropped and dropped > first + 1 and dropped < last, "the count dropped on frame " .. tostring(dropped))
                for at = first, last do
                    local expected = if at < dropped then -1.52192307 else -1.58148968
                    for _, kind in kinds do
                        local x = moved[kind .. at]
                        assert(math.abs(x - expected) < 1e-5, string.format("%s%d (count dropped on %d) %.9g", kind, at, dropped, x))
                    end
                end
            "#.replace("KINDS", kinds));
        }
    }

    #[test]
    fn nextgen_registry_release_in_the_awake_lag_waits_a_frame() {
        // Studio 0.749 events/filter-sleep-registry (residue 1): balls let into their walls by their own group are
        // released by CollisionGroupSetCollidable alone. Released while still awake they push out once a frame; released
        // in the frame after they froze (the count still holds them) they stay still that frame and take the release
        // hold the next, as a ball released then does; released later they take the hold at once (mod.rs
        // registry_lag_wake).
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(1), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            local service = game:GetService("PhysicsService")
            local post = game:GetService("RunService").PostSimulation
            local first, last = 24, 38
            local balls = {}
            for frame = first, last do
                local group = "Registry" .. frame
                service:RegisterCollisionGroup(group)
                service:CollisionGroupSetCollidable(group, "Default", false)
                local wall = Instance.new("Part")
                wall.Size, wall.Position, wall.Anchored = Vector3.new(2, 8, 8), Vector3.new(0, 100, frame * 24), true
                wall.Parent = workspace
                local ball = Instance.new("Part")
                ball.Shape, ball.Size, ball.Position = Enum.PartType.Ball, Vector3.one * 2, Vector3.new(-1.5, 100, frame * 24)
                ball.CollisionGroup = group
                ball.Parent = workspace
                ball:SetNetworkOwner(nil)
                balls[frame] = ball
            end
            local all, frame, dropped, moved, later = last - first + 1, 0, nil, {}, {}
            while frame < last + 1 do
                post:Wait()
                frame += 1
                if frame > first and frame - 1 <= last then moved[frame - 1] = balls[frame - 1].Position.X end
                if frame > first + 1 then later[frame - 2] = balls[frame - 2].Position.X end
                if not dropped and workspace:GetNumAwakeParts() < all then dropped = frame end
                if frame >= first and frame <= last then service:CollisionGroupSetCollidable("Registry" .. frame, "Default", true) end
            end
            assert(dropped and dropped > first + 1 and dropped < last, "the count dropped on frame " .. tostring(dropped))
            for at = first, last - 1 do
                local x, y = moved[at], later[at]
                local expected = if at < dropped - 1 then -1.52192307 elseif at == dropped - 1 then -1.5 else -1.58148968
                assert(math.abs(x - expected) < 1e-5, string.format("Registry%d (count dropped on %d) %.9g", at, dropped, x))
                if at == dropped - 1 then
                    assert(math.abs(y + 1.58148968) < 1e-5, string.format("Registry%d next frame %.9g", at, y))
                end
            end
        "#);
    }

    #[test]
    fn nextgen_free_parts_take_the_swept_flight_bands() {
        // Studio 0.749 drop/ball-scale-face and fuzz 1119: a 1-stud ball at (4, -47.5) stud/s overlaps its doubled
        // swept cube by 0.484 and takes two-tick steps, and at (4, -45.9) by 0.50013 and keeps four-tick steps.
        // drop/wedge-scale-face: a 0.2-stud wedge takes the bands of its box. probe-core-o/ghost-band: a spinning
        // 2x1.5x1 part keeps its authored cuts (63 stud/s along its 1.5-stud side). zz-probe/spin-band-classes: a 2x1x4
        // FlagStand, Seat or SkateboardPlatform spinning at (1, 3, 0.5) takes 120 Hz at 58.9 stud/s and 60 at 45.8, as a Part.
        for (class, shape, size, velocity, spin, expected) in [
            ("Part", "Ball", "Vector3.one", "Vector3.new(4, -47.5, 0)", "Vector3.zero", &[2, 2][..]),
            ("Part", "Ball", "Vector3.one", "Vector3.new(4, -45.9, 0)", "Vector3.zero", &[4][..]),
            ("WedgePart", "", "Vector3.one * .2", "Vector3.new(0, -30, 0)", "Vector3.zero", &[2, 2][..]),
            ("Part", "Block", "Vector3.new(2, 1.5, 1)", "Vector3.new(0, 70, 0)", "Vector3.new(0, 2, 0)", &[2, 2][..]),
            ("Part", "Block", "Vector3.new(2, 1.5, 1)", "Vector3.new(0, 60, 0)", "Vector3.new(0, 2, 0)", &[4][..]),
            ("FlagStand", "", "Vector3.new(2, 1, 4)", "Vector3.new(0, -58.86, 0)", "Vector3.new(1, 3, 0.5)", &[2, 2][..]),
            ("Seat", "", "Vector3.new(2, 1, 4)", "Vector3.new(0, -58.86, 0)", "Vector3.new(1, 3, 0.5)", &[2, 2][..]),
            ("SkateboardPlatform", "", "Vector3.new(2, 1, 4)", "Vector3.new(0, -58.86, 0)", "Vector3.new(1, 3, 0.5)", &[2, 2][..]),
            ("SkateboardPlatform", "", "Vector3.new(2, 1, 4)", "Vector3.new(0, -45.78, 0)", "Vector3.new(1, 3, 0.5)", &[4][..]),
        ] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(0), None);
            let shape = if shape.is_empty() { String::new() } else { format!("p.Shape = Enum.PartType.{shape}") };
            run(&vm, &engine, &format!(r#"
                workspace.Gravity = 0
                local p = Instance.new("{class}")
                {shape}
                p.Size, p.Position, p.CanCollide, p.Parent = {size}, Vector3.new(0, 500, 0), false, workspace
                p:SetNetworkOwner(nil)
                p.AssemblyLinearVelocity, p.AssemblyAngularVelocity = {velocity}, {spin}
            "#));
            for _ in 0..3 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            let state = engine.state.borrow();
            let scene = state.physics.as_ref().unwrap();
            let &id = scene.bodies.awake.iter().find(|&&id| scene.bodies.inv_mass[id] > 0.0).unwrap();
            let starts: Vec<_> = (scene.clock.frame_first..scene.clock.next).filter_map(|tick| scene.bodies.meta[id].clock().starting(tick)).collect();
            assert_eq!(starts, expected, "{class} {shape} {size} at {velocity}");
        }
    }

    #[test]
    fn nextgen_band_promotion_holds_through_a_bounce() {
        // Studio 0.749 measure-movers/skateboard-landing, PartStillSameSpeed (all four residues): a 2x1x4 part dropped
        // from 8.75 studs crosses the 1-stud band (48 stud/s) on frame 15, lands on frame 18 and leaves at 26.84 stud/s.
        // Studio keeps two-tick steps through the apex until 60 ticks after the promotion, then steps at 60 Hz again.
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 196.2
            local floor = Instance.new("Part")
            floor.Size, floor.CFrame, floor.Anchored, floor.Parent = Vector3.new(120, 2, 30), CFrame.new(0, -1, 0), true, workspace
            local p = Instance.new("Part")
            p.Size, p.CFrame = Vector3.new(2, 1, 4), CFrame.new(0, 8.75, 0)
            p.CustomPhysicalProperties = PhysicalProperties.new(0.875, 0.3, 0.5)
            p.Parent = workspace
            p:SetNetworkOwner(nil)
        "#);
        let mut seen = Vec::new();
        for frame in 1..=34 {
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            if frame != 24 && frame != 34 { continue; }
            let state = engine.state.borrow();
            let scene = state.physics.as_ref().unwrap();
            let &id = scene.bodies.awake.iter().find(|&&id| scene.bodies.inv_mass[id] > 0.0).unwrap();
            let starts: Vec<_> = (scene.clock.frame_first..scene.clock.next).filter_map(|tick| scene.bodies.meta[id].clock().starting(tick)).collect();
            seen.push((frame, scene.bodies.velocity.linear[id].y > 0.0, starts));
        }
        assert_eq!(seen, [(24, true, vec![2, 2]), (34, false, vec![4])]);
    }

    #[test]
    fn nextgen_band_promotion_in_an_impact_frame_does_not_hold() {
        // Studio 0.749 bounce/weights-body-dominant, residue 0: a 2-stud ball (elasticity 0.95, weight 100) dropped from
        // 15 studs promotes in the frame it reaches the floor, and steps 60 Hz again after the bounce (PH25 onward).
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 196.2
            local floor = Instance.new("Part")
            floor.Size, floor.CFrame, floor.Anchored = Vector3.new(180, 2, 180), CFrame.new(0, -1, 0), true
            floor.CustomPhysicalProperties = PhysicalProperties.new(1, 0.3, 0.1, 1, 1)
            floor.Parent = workspace
            local ball = Instance.new("Part")
            ball.Shape, ball.Size, ball.CFrame = Enum.PartType.Ball, Vector3.new(2, 2, 2), CFrame.new(0, 15, 0)
            ball.CustomPhysicalProperties = PhysicalProperties.new(1, 0.3, 0.95, 1, 100)
            ball.Parent = workspace
            ball:SetNetworkOwner(nil)
        "#);
        let mut impact = None;
        let mut after = Vec::new();
        for frame in 1..=40 {
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let state = engine.state.borrow();
            let scene = state.physics.as_ref().unwrap();
            let &id = scene.bodies.awake.iter().find(|&&id| scene.bodies.inv_mass[id] > 0.0).unwrap();
            let m = &scene.bodies.meta[id];
            if impact.is_none() && m.band_hold.is_some() && m.contact {
                impact = Some(frame);
            } else if impact.is_some_and(|at| frame > at + 1 && frame <= at + 6) {
                after.push((scene.clock.frame_first..scene.clock.next).filter_map(|tick| m.clock().starting(tick)).collect::<Vec<_>>());
            }
        }
        assert!(impact.is_some(), "the ball promotes in its impact frame");
        assert_eq!(after, vec![vec![4]; 5]);
    }

    #[test]
    fn nextgen_band_promotion_on_a_spring_does_not_hold() {
        // Studio 0.749 constraint-props/spring-stop-limits-off: a 2-stud block hangs from an anchored hook on a soft
        // SpringConstraint and falls nearly free. Its band narrows on frame 29 at residues 0 and 3, but the spring's rate
        // source sets its clock: without a hold r-engine tracks Studio to 4.7e-7, and the hold put the block 0.177 off by
        // frame 40. A body tied to a rate source steps exactly as it does with the hold turned off.
        let runs = [true, false].map(|hold| (0..4u8).map(|residue| {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            engine.state.borrow_mut().physics.as_mut().unwrap().band_hold = hold;
            run(&vm, &engine, r#"
                workspace.Gravity = 196.2
                local hook = Instance.new("Part")
                hook.Size, hook.Position, hook.Anchored, hook.CanCollide = Vector3.new(1, 1, 1), Vector3.new(0, 20, 0), true, false
                hook.Parent = workspace
                local weight = Instance.new("Part")
                weight.Size, weight.Position, weight.CanCollide = Vector3.new(2, 2, 2), Vector3.new(0, 17, 0), false
                weight.Parent = workspace
                local a0, a1 = Instance.new("Attachment", hook), Instance.new("Attachment", weight)
                a1.Position = Vector3.new(0, 1, 0)
                local spring = Instance.new("SpringConstraint")
                spring.Attachment0, spring.Attachment1 = a0, a1
                spring.FreeLength, spring.Stiffness, spring.Damping = 2, 20, 0.5
                spring.LimitsEnabled, spring.MinLength, spring.MaxLength = false, 2, 5
                spring.Parent = hook
                weight:SetNetworkOwner(nil)
            "#);
            (1..=40).map(|_| {
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let state = engine.state.borrow();
                let scene = state.physics.as_ref().unwrap();
                let &id = scene.bodies.awake.iter().find(|&&id| scene.bodies.inv_mass[id] > 0.0).unwrap();
                (scene.bodies.pos[id], scene.bodies.velocity.linear[id])
            }).collect::<Vec<_>>()
        }).collect::<Vec<_>>());
        assert!(runs[1].iter().all(|frames| frames[39].1.y < -60.0), "the block falls fast enough to promote");
        assert_eq!(runs[0], runs[1]);
    }

    #[test]
    fn nextgen_anchoring_a_box_leaves_a_sleeping_neighbour_it_does_not_overlap_asleep() {
        // Studio 0.749 probe-core-o/neighbour-wake: anchoring a sleeping box 0.04 stud from a sleeping neighbour leaves
        // the neighbour asleep; only an overlap wakes it.
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            local post = game:GetService("RunService").PostSimulation
            local floor = Instance.new("Part")
            floor.Size, floor.Position, floor.Anchored, floor.Parent = Vector3.new(40, 2, 40), Vector3.new(0, -1, 0), true, workspace
            local a, b = Instance.new("Part"), Instance.new("Part")
            a.Size, a.Position, a.Parent = Vector3.one * 2, Vector3.new(0, 1, 0), workspace
            b.Size, b.Position, b.Parent = Vector3.one * 2, Vector3.new(2.04, 1, 0), workspace
            a:SetNetworkOwner(nil)
            b:SetNetworkOwner(nil)
            local frames = 0
            repeat post:Wait(); frames += 1 until workspace:GetNumAwakeParts() == 0 or frames == 300
            assert(workspace:GetNumAwakeParts() == 0, "the boxes never slept")
            b.Anchored = true
            post:Wait()
            assert(workspace:GetNumAwakeParts() == 0, "anchoring B woke A")
        "#);
    }

    #[test]
    fn nextgen_a_thrown_ball_and_a_released_box_wake_the_sleepers_they_hit() {
        // A ball thrown after the boxes have slept, and a box released by Anchored = false onto one, each wake the
        // sleeping box they hit. A sleeper is a solid obstacle in r-engine, so a wake that waits for a visitor to sink into it
        // never fires.
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            local post = game:GetService("RunService").PostSimulation
            local floor = Instance.new("Part")
            floor.Size, floor.Position, floor.Anchored, floor.Parent = Vector3.new(80, 2, 40), Vector3.new(0, -1, 0), true, workspace
            local a, d = Instance.new("Part"), Instance.new("Part")
            a.Size, a.Position, a.Parent = Vector3.one * 2, Vector3.new(0, 1, 0), workspace
            d.Size, d.Position, d.Parent = Vector3.one * 2, Vector3.new(20, 1, 0), workspace
            local c = Instance.new("Part")
            c.Size, c.Position, c.Anchored, c.Parent = Vector3.one * 2, Vector3.new(20, 3.5, 0), true, workspace
            for _, p in {a, d} do p:SetNetworkOwner(nil) end
            local frames = 0
            repeat post:Wait(); frames += 1 until workspace:GetNumAwakeParts() == 0 or frames == 300
            assert(workspace:GetNumAwakeParts() == 0, "the boxes never slept")
            for _ = 1, 30 do post:Wait() end
            local ball = Instance.new("Part")
            ball.Shape, ball.Size, ball.Position, ball.Parent = Enum.PartType.Ball, Vector3.one, Vector3.new(-6, 0.5, 0), workspace
            ball:SetNetworkOwner(nil)
            ball.AssemblyLinearVelocity = Vector3.xAxis * 20
            c.Anchored = false
            c:SetNetworkOwner(nil)
            local most = 0
            for _ = 1, 40 do post:Wait(); most = math.max(most, workspace:GetNumAwakeParts()) end
            assert(most == 4, "only " .. most .. " of the ball, the released box and the two boxes they hit woke")
        "#);
    }

    #[test]
    fn nextgen_contact_wakes_follow_the_domino_component_clock() {
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(2), None);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Size, floor.Position, floor.Anchored, floor.Parent =
                Vector3.new(200, 2, 200), Vector3.new(0, -1, 0), true, workspace
            for i = 1, 10 do
                local tile = Instance.new("Part")
                tile.Name, tile.Size = "Tile"..i, Vector3.new(.4, 4, 2)
                tile.Position, tile.Parent = Vector3.new(2.2*i, 2, 0), workspace
                tile:SetNetworkOwner(nil)
            end
        "#);
        // All 66 logged s27/cov_dom island steps at PH31–70 used 1/60 s,
        // including contacts that woke the next resting tile in the line.
        let mut observed = std::collections::BTreeSet::new();
        for frame in 1..=70 {
            if frame == 3 {
                run(&vm, &engine, "local p = workspace.Tile1; p:ApplyImpulse(Vector3.xAxis * (8 * p.AssemblyMass))");
            }
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            if frame < 31 { continue; }
            let state = engine.state.borrow();
            let scene = state.physics.as_ref().unwrap();
            for &id in &scene.bodies.awake {
                let body = &scene.bodies.meta[id];
                if scene.bodies.inv_mass[id] == 0.0 || !body.contact { continue; }
                let starts: Vec<_> = (scene.clock.frame_first..scene.clock.next)
                    .filter_map(|tick| body.clock().starting(tick)).collect();
                assert_eq!(starts, [4], "body {id} at frame {frame}");
                observed.insert(id);
            }
        }
        assert!(observed.len() >= 2);
    }

    #[test]
    fn nextgen_a_plate_flattened_near_a_floor_does_not_fall_through_it() {
        // FUZZ 2006: a cube carried by a moving floor shrinks 40x in mass at frame 70. Its old-weight flight reaches
        // the floor; the solver, which steps it, finds no contact, and the prediction used to be published (y -1.21).
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Name, floor.Size, floor.Position, floor.Anchored, floor.Parent = "Floor", Vector3.new(48, 2, 48), Vector3.new(0, -1, 0), true, workspace
            local body = Instance.new("Part")
            body.Name, body.Size, body.Position, body.Parent = "Body", Vector3.new(2, 2, 2), Vector3.new(0, 1, 0), workspace
        "#);
        let step = || crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        for _ in 0..5 { step(); }
        run(&vm, &engine, "workspace.Floor.AssemblyLinearVelocity = Vector3.new(0, 0, -6)");
        for _ in 5..70 { step(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 1, "the carried cube fell asleep")
            workspace.Body.Size = Vector3.new(2, 0.05, 2)
        "#);
        // r-engine, like main before the old-weight rule, lands it with a dip to -0.17 on its fifth frame.
        for _ in 0..10 {
            step();
            run(&vm, &engine, "assert(workspace.Body.Position.Y > -0.5, workspace.Body.Position)");
        }
    }

    #[test]
    fn nextgen_a_cube_flattened_while_asleep_does_not_take_its_old_weight() {
        // TRIAGE-O FUZZ 1830 (nextgen-edge/shrink-above-support with its edits): the cube has slept under two spawned
        // blocks when it is flattened 40x at frame 70. Studio keeps it frozen; stepped with its old weight it dropped
        // 3 studs in that frame.
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            local post = game:GetService("RunService").PostSimulation
            local function frames(n) for _ = 1, n do post:Wait() end end
            local floor = Instance.new("Part")
            floor.Size, floor.Position, floor.Anchored, floor.Parent = Vector3.new(48, 2, 48), Vector3.new(0, -1, 0), true, workspace
            local body = Instance.new("Part")
            body.Size, body.Position, body.Parent = Vector3.new(2, 2, 2), Vector3.new(0, 1, 0), workspace
            body:SetNetworkOwner(nil)
            frames(5)
            body.CanCollide = false
            frames(2)
            local a = Instance.new("Part")
            a.Size, a.Material, a.CFrame = Vector3.new(2, 2, 1), Enum.Material.Rubber, CFrame.new(body.Position + Vector3.new(-0.5, 3, 0))
            a.Parent = workspace
            a:SetNetworkOwner(nil)
            frames(1)
            body.CanCollide = true
            frames(6)
            local b = Instance.new("Part")
            b.Size, b.Material, b.CFrame = Vector3.new(3, 1, 3), Enum.Material.Glass, CFrame.new(body.Position + Vector3.new(0, 1, 0))
            b.Parent = workspace
            b:SetNetworkOwner(nil)
            frames(56)
            local rest = body.Position
            body.Size = Vector3.new(2, 0.05, 2)
            post:Wait()
            assert(rest.Y - body.Position.Y < 0.5, "the flattened cube dropped " .. (rest.Y - body.Position.Y))
        "#);
    }

    #[test]
    fn nextgen_contact_correction_promotes_the_ten_box_stack_on_its_eighth_frame() {
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 196.2
            local floor = Instance.new("Part")
            floor.Size, floor.Position, floor.Anchored, floor.Parent =
                Vector3.new(200, 2, 200), Vector3.new(0, -1, 0), true, workspace
            for _, n in {5, 10} do
                for i = 1, n do
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.Position = "S"..n.."_"..i, Vector3.one * 2, Vector3.new(4*n, 2*i-1, 0)
                    p.CustomPhysicalProperties, p.Parent = PhysicalProperties.new(1, .5, 0, 1, 1), workspace
                end
            end
        "#);
        let step = || crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        for _ in 0..7 { step(); }
        run(&vm, &engine, r#"assert(math.abs(workspace.S10_10.AssemblyLinearVelocity.Y + 22.8900) < .0001)"#);
        step();
        // PH8 of s06/stack10 ends at 17.7038803 with vy −.07312685 after
        // the shortened coarse pose and three fine solves. stack5 stays coarse.
        run(&vm, &engine, r#"
            local p, short = workspace.S10_10, workspace.S5_5
            assert(math.abs(p.Position.Y - 17.7038803) < .015, p.Position.Y)
            assert(math.abs(p.AssemblyLinearVelocity.Y + .07312685) < .01, p.AssemblyLinearVelocity.Y)
            assert(math.abs(short.AssemblyLinearVelocity.Y + .0818355) < .002, short.AssemblyLinearVelocity.Y)
        "#);
    }

    #[test]
    fn nextgen_free_spin_write_keeps_the_old_impulse_and_shortens_the_pose() {
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            for i = 1, 5 do
                local p = Instance.new("Part")
                p.Name, p.Shape, p.Size = "Spin"..i, Enum.PartType.Ball, Vector3.one
                p.Position, p.CanCollide, p.Parent = Vector3.new(10*i, 30, 0), false, workspace
            end
        "#);
        let step = || crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        for _ in 0..4 { step(); }
        run(&vm, &engine, r#"
            for i, speed in {46.5, 46.6, 50, 93, 93.2} do
                workspace["Spin"..i].AssemblyAngularVelocity = Vector3.xAxis * speed
            end
        "#);
        step();
        // The two 0.749 r0 takes resolve [4], [4,2] and [4,1,1,1] efforts,
        // while all five bodies advance exactly four fine ticks of rotation.
        run(&vm, &engine, r#"
            local w = {46.4602623, 46.5402794, 49.9359169, 92.8808136, 93.0606689}
            local turns = {.774337717, .775837175, .832443264, 1.54834460, 1.55150852}
            for i, want in w do
                local p = workspace["Spin"..i]
                local up = CFrame.fromAxisAngle(Vector3.xAxis, turns[i]).YVector
                assert(math.abs(p.AssemblyAngularVelocity.X - want) < .00004, p.AssemblyAngularVelocity)
                assert((p.CFrame.YVector - up).Magnitude < .000003, p.CFrame.YVector)
            end
        "#);
        for _ in 6..=16 { step(); }
        run(&vm, &engine, r#"
            for i, want in {46.0253944, 46.1046600, 49.4685173, 92.0114517, 92.1897125} do
                local p = workspace["Spin"..i]
                assert(math.abs(p.AssemblyAngularVelocity.X - want) < .00008, p.AssemblyAngularVelocity)
            end
        "#);
    }

    #[test]
    fn nextgen_linear_drive_joins_the_half_grid_and_keeps_its_delivered_promotion() {
        // The unregulated X-axis BodyForce measures the actual effort and pose
        // widths independently of the Y controller in body-position-startup.
        for (residue, short_moment, final_x) in [
            (0, 10, 0.022326395), (1, 17, 0.023506949), (2, 27, 0.022621533), (3, 17, 0.023281252),
        ] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 0
                local function lane(name, z, side, gap, cap, speed)
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.CanCollide = name, Vector3.one * side, false
                    p.Position = Vector3.new(0,0,z)
                    p.CustomPhysicalProperties = PhysicalProperties.new(.7/side^3, 0, 0)
                    p.Parent = workspace
                    p:SetNetworkOwner(nil)
                    local drive = Instance.new("BodyPosition")
                    drive.Position, drive.MaxForce = p.Position + Vector3.yAxis * gap, Vector3.yAxis * cap
                    local witness = Instance.new("BodyForce")
                    witness.Force, witness.Parent = Vector3.xAxis * p.AssemblyMass, p
                    drive.Parent = p
                    p.AssemblyLinearVelocity = Vector3.yAxis * speed
                end
                lane("Capped", 0, 1, 500, 8180, 0)
                lane("Coasting", 12, 1, 50, 0, 80)
                lane("Large", 24, 3, 50, 4000, 0)
                lane("Short", 36, 1, 20, 1e7, 0)
            "#);
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let odd = residue % 2;
            run(&vm, &engine, &format!(r#"
                local a, b = workspace.Capped, workspace.Coasting
                assert(math.abs(240*a.AssemblyLinearVelocity.X-5) < .00001)
                assert(math.abs(57600*a.Position.X-{}) < .00001)
                assert(math.abs(240*b.AssemblyLinearVelocity.X-{}) < .00001)
                assert(math.abs(57600*b.Position.X-{}) < .00001)
                assert(math.abs(57600*workspace.Short.Position.X-{}) < .00001)
            "#, 12 + odd, 4 + odd, 11 + 6*odd, short_moment));
            for _ in 2..=12 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, &format!("assert(math.abs(workspace.Large.Position.X - {final_x}) < 1e-8)"));
        }
    }

    #[test]
    fn nextgen_force_driven_cube_crosses_and_rejoins_the_world_speed_bands() {
        // Two winch-endpoint-clock takes at each residue. The distant cube
        // receives only its own VectorForce and has no contact or cable rows.
        for (residue, first, second, braking, final_x) in [
            (0, 224.5, 401.583313, 118.250008, 380.388428),
            (1, 153.666672, 295.333344, -94.25, 22.5380917),
            (2, 153.666672, 330.75, 47.4166718, 243.054749),
            (3, 224.5, 366.166656, 47.4166718, 260.760773),
        ] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 0
                local p = Instance.new("Part")
                p.Name, p.Size, p.CanCollide = "Driver", Vector3.one * 2, false
                p.Position, p.CustomPhysicalProperties = Vector3.new(-128,0,0), PhysicalProperties.new(1,0,0)
                p.Parent = workspace
                p.AssemblyLinearVelocity = Vector3.xAxis * 12
                local drive = Instance.new("VectorForce")
                drive.Name, drive.Attachment0 = "Drive", Instance.new("Attachment", p)
                drive.RelativeTo, drive.ApplyAtCenterOfMass = Enum.ActuatorRelativeTo.World, true
                drive.Force, drive.Parent = Vector3.yAxis * (24 * p.AssemblyMass), p
            "#);
            for frame in 1..=186 {
                let acceleration = match frame { 70 => Some(8500), 98 => Some(-8500), 74 | 102 => Some(0), _ => None };
                if let Some(x) = acceleration {
                    run(&vm, &engine, &format!("local p = workspace.Driver; p.Drive.Force = p.AssemblyMass * Vector3.new({x},24,0)"));
                }
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let expected = match frame { 70 => Some(first), 71 => Some(second), 101 => Some(braking), _ => None };
                if let Some(vx) = expected {
                    run(&vm, &engine, &format!("local v = workspace.Driver.AssemblyLinearVelocity.X; assert(math.abs(v - ({vx})) < .00015, tostring(v))"));
                }
            }
            run(&vm, &engine, &format!("local x = workspace.Driver.Position.X; assert(math.abs(x-{final_x}) < .0003, tostring(x))"));
        }
    }

    #[test]
    fn nextgen_off_centre_thrust_can_shorten_its_pose_after_a_half_step_impulse() {
        // Both r2 captures of first-spin-650 resolve effort widths [1,1,2,1].
        // The local thrust rotates with the four equal-duration poses.
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Client, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(2), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            local p = Instance.new("Part", workspace)
            p.Name, p.Size = "Driven", Vector3.new(.2,.5,1)
            local thrust = Instance.new("BodyThrust")
            thrust.Location, thrust.Force, thrust.Parent = Vector3.xAxis, Vector3.new(0,-10,0), p
        "#);
        crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            local p = workspace.Driven
            local x = CFrame.fromAxisAngle(Vector3.zAxis, -1.23119548815).XVector
            assert((p.Position - Vector3.new(-.00540050119,-.0286436304,0)).Magnitude < .000003, p.Position)
            assert((p.CFrame.XVector - x).Magnitude < .00002, p.CFrame.XVector)
            assert((p.AssemblyLinearVelocity - Vector3.new(-.813424945,-2.77003765,0)).Magnitude < .00004, p.AssemblyLinearVelocity)
            assert(math.abs(p.AssemblyAngularVelocity.Z + 123.105362) < .0004, p.AssemblyAngularVelocity)
        "#);
    }

    #[test]
    fn nextgen_slack_connection_schedules_both_bodies_without_a_force_row() {
        use crate::{InstanceId, world::physics::rows};

        struct Slack { rope: InstanceId, parts: [InstanceId; 2] }
        impl rows::Source for Slack {
            fn active(&self) -> bool { true }
            fn connections(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Connection>) {
                let [Some(a), Some(b)] = self.parts.map(|part| step.body(part)) else { return };
                out.push(rows::Connection { owner: self.rope, bodies: [a, b] });
            }
            fn emit(&mut self, _: &rows::Step<'_>, _: &mut Vec<rows::Row>) {}
        }
        // Studio 0.749 rope-mixed-starts PH29: the vertical displacement at equal
        // acceleration distinguishes two half steps (moment 12) from one coarse (16).
        for (speed, width) in [(48, 2), (120, 2), (240, 1)] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(1), None);
            run(&vm, &engine, &format!(r#"
                workspace.Gravity = 24
                for _, item in {{ {{"Large", 4, 0}}, {{"Small", 1, 5}} }} do
                    local name, side, offset = table.unpack(item)
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.CanCollide = name, Vector3.one * side, false
                    p.Position, p.Parent = Vector3.new(offset, 200, 0), workspace
                    p.AssemblyLinearVelocity = Vector3.new(offset, 0, {speed})
                end
                local rope = Instance.new("RopeConstraint")
                rope.Name, rope.Length, rope.Parent = "Slack", 1000, workspace
            "#));
            let part = |name: &[u8]| engine.state.borrow().dom.find_child(engine.world().workspace, name).unwrap();
            rows::register(&engine, Slack { rope: part(b"Slack"), parts: [part(b"Large"), part(b"Small")] });
            for _ in 0..28 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, r#"
                for _, p in {workspace.Large, workspace.Small} do
                    p:SetAttribute("PriorY", p.Position.Y)
                    p:SetAttribute("PriorVy", p.AssemblyLinearVelocity.Y)
                end
            "#);
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let moment = if width == 1 { 10 } else { 12 };
            run(&vm, &engine, &format!(r#"
                for _, p in {{workspace.Large, workspace.Small}} do
                    local y, vy = p:GetAttribute("PriorY"), p:GetAttribute("PriorVy")
                    local observed = (y + vy / 60 - p.Position.Y) * 240^2 / 24
                    assert(math.abs(observed - {moment}) < 0.16, observed)
                    assert(math.abs(p.AssemblyLinearVelocity.Y - vy + 0.4) < 0.00001)
                end
            "#));
        }
    }

    #[test]
    fn nextgen_connected_mechanism_rejoins_its_coarse_grid_after_a_rate_request() {
        check_mechanism_return(RateSignal::Explicit);
    }

    #[test]
    fn nextgen_large_solved_correction_promotes_the_connected_mobile_component() {
        check_mechanism_return(RateSignal::Translation);
    }

    #[test]
    fn nextgen_angular_stop_correction_promotes_the_connected_mobile_component() {
        check_mechanism_return(RateSignal::Rotation);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RateSignal { Explicit, Translation, Rotation }

    fn check_mechanism_return(signal: RateSignal) {
        use crate::{InstanceId, world::physics::rows};

        struct Mechanism { parts: [InstanceId; 3], frames: usize, signal: RateSignal, error: f32 }
        impl rows::Source for Mechanism {
            fn active(&self) -> bool { true }
            fn nextgen_motion_rate_inputs(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Connection>,
                rates: &mut Vec<([rows::BodyId; 2], usize)>, corrections: &mut rows::CorrectionRateInputs) {
                let [Some(a), Some(b), Some(c)] = self.parts.map(|part| step.body(part)) else { return };
                for bodies in [[a, b], [b, c]] { out.push(rows::Connection { owner: self.parts[0], bodies }); }
                self.frames += 1;
                if self.frames == 1 { assert_eq!(step.previous_mechanism_dt(c), None); }
                if self.frames == 9 { assert_eq!(step.previous_mechanism_dt(c), Some(4.0 / 240.0)); }
                if self.frames <= 2 || (self.signal == RateSignal::Explicit && self.frames == 9) { rates.push(([b, c], 1)); }
                if matches!(self.frames, 6 | 9) {
                    if self.signal == RateSignal::Translation {
                        corrections.linear.push([b, c]);
                        self.error = if self.frames == 6 { 0.02 } else { 1.2 };
                    } else if self.signal == RateSignal::Rotation {
                        // The two free cubes in 0.749 angular-stop-rate remain coarse
                        // at 9.6 degrees and promote at 9.7, with one degree of slop.
                        corrections.angular.push([b, c]);
                        let excess: f32 = if self.frames == 6 { 8.6 } else { 8.7 };
                        self.error = excess.to_radians().sin();
                    }
                }
            }
            fn emit(&mut self, step: &rows::Step<'_>, out: &mut Vec<rows::Row>) {
                if self.error == 0.0 { return; }
                let [_, Some(b), Some(c)] = self.parts.map(|part| step.body(part)) else { return };
                let cadence = step.cadence(b);
                if !cadence.first_slice { return; }
                let axis = glam::Vec3::X;
                let limits = [f32::NEG_INFINITY, f32::INFINITY];
                let mut row = if self.signal == RateSignal::Rotation {
                    let mut row = rows::Row::single(b, rows::Jacobian { linear: glam::Vec3::ZERO, angular: -axis }, 0.0, limits);
                    row.bodies[1] = c;
                    row.jacobian[1].angular = axis;
                    row
                } else {
                    let mut row = rows::Row::point([b, c], [glam::Vec3::ZERO; 2], axis, 0.0, limits);
                    row.position_cap = Some(72.0 * cadence.dt);
                    row
                };
                row.error = Some(std::mem::take(&mut self.error));
                row.mechanism = Some(self.parts[1]);
                out.push(row);
            }
        }
        // The two-stud gap used four singles for PH1/2 in all eight 0.749
        // pivot-rate-gap takes. On PH3 it stayed fine up to the coarse boundary.
        for (residue, ticks, moment) in [(0, 4, 16), (1, 7, 34), (2, 6, 27), (3, 5, 21)] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 24
                for i, name in {"A", "B", "C", "Free"} do
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.CanCollide = name, Vector3.one * 2, false
                    p.Position, p.Parent = Vector3.new(10*i, 0, 0), workspace
                    p.AssemblyLinearVelocity = Vector3.zAxis * 12
                end
            "#);
            let parts = [b"A", b"B", b"C"].map(|name| engine.state.borrow().dom.find_child(engine.world().workspace, name).unwrap());
            rows::register(&engine, Mechanism { parts, frames: 0, signal, error: 0.0 });
            for frame in 1..=26 {
                run(&vm, &engine, r#"
                    for _, p in {workspace.A, workspace.B, workspace.C, workspace.Free} do
                        p:SetAttribute("From", p.Position)
                        p:SetAttribute("Vy", p.AssemblyLinearVelocity.Y)
                    end
                "#);
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                // A PH9 edit first consumes the old coarse effort. A later
                // fine start in the callback truncates that step's pose.
                let (poses, efforts, ym) = match frame {
                    1 | 2 | 10..=24 => (4, 4, 10),
                    3 | 25 => (ticks, ticks, moment),
                    9 => [(4, 7, 22), (4, 4, 16), (2, 5, 9), (3, 6, 15)][residue as usize],
                    _ => (4, 4, 16),
                };
                let free_ticks = if frame == 1 { ticks } else { 4 };
                run(&vm, &engine, &format!(r#"
                    for _, p in {{workspace.A, workspace.B, workspace.C, workspace.Free}} do
                        local n = if p == workspace.Free then {free_ticks} else {poses}
                        local impulses = if p == workspace.Free then {free_ticks} else {efforts}
                        local d = p.Position - p:GetAttribute("From")
                        local vy = p:GetAttribute("Vy")
                        assert(math.abs(d.Z * 240 / 12 - n) < 0.0001, p.Name .. " r{residue} PH{frame} travel " .. d.Z)
                        assert(math.abs((vy - p.AssemblyLinearVelocity.Y) * 240 / 24 - impulses) < 0.0001, p.Name .. " r{residue} PH{frame} gravity")
                        if p ~= workspace.Free then
                            assert(math.abs((vy*n/240 - d.Y) * 240^2 / 24 - {ym}) < 0.001, p.Name .. " r{residue} PH{frame} moment")
                        end
                    end
                "#));
            }
        }
    }

    #[test]
    fn nextgen_written_stop_overrun_takes_the_fine_rate_past_a_degree() {
        // Studio 0.749 cone-stop-fine, both takes (residue 0): rods at rest at 10 degrees inside a
        // 30-degree hinge or cone stop are written 1.5 and 2 degrees past it at f8. The
        // 2-degree rods end f8 on the 31-degree pose; the 1.5-degree rods stay coarse,
        // land short of it and reach it on f9. Rig k has density 1 + 0.02k as in the probe.
        // Both Studio takes ran at creation residue 0 (game time 1.383 and 1.883 s, 120 ticks apart).
        let residue = 0;
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(residue), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            for _, rig in {{"hinge", 1.5, 4}, {"hinge", 2, 8}, {"cone", 1.5, 10}, {"cone", 2, 12}} do
                local kind, overrun, k = table.unpack(rig)
                local origin = Vector3.new(12 * k, 64, 0)
                local base = Instance.new("Part")
                base.Size, base.CFrame, base.Anchored, base.CanCollide = Vector3.one, CFrame.new(origin), true, false
                base.Parent = workspace
                local rod = Instance.new("Part")
                rod.Name, rod.Size, rod.CanCollide = kind .. overrun, Vector3.new(4, 1, 1), false
                rod.CFrame = CFrame.new(origin) * CFrame.Angles(0, 0, math.rad(10)) * CFrame.new(2, 0, 0)
                rod.CustomPhysicalProperties = PhysicalProperties.new(1 + 0.02 * k, 0, 0)
                rod:SetAttribute("K", k)
                rod:SetAttribute("Angle", 30 + overrun)
                rod.Parent = workspace
                local frame = if kind == "cone" then CFrame.identity
                    else CFrame.fromMatrix(Vector3.zero, Vector3.zAxis, Vector3.xAxis)
                local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
                a0.CFrame, a0.Parent = frame, base
                a1.CFrame, a1.Parent = CFrame.new(-2, 0, 0) * frame, rod
                local c = Instance.new(if kind == "cone" then "BallSocketConstraint" else "HingeConstraint")
                c.Attachment0, c.Attachment1, c.LimitsEnabled = a0, a1, true
                if kind == "cone" then
                    c.UpperAngle, c.TwistLimitsEnabled = 30, false
                else
                    c.LowerAngle, c.UpperAngle = -90, 30
                end
                c.Parent = rod
            end
        "#);
        for _ in 1..=7 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            for _, name in {"hinge1.5", "hinge2", "cone1.5", "cone2"} do
                local rod = workspace:FindFirstChild(name)
                local origin = Vector3.new(12 * rod:GetAttribute("K"), 64, 0)
                rod.CFrame = CFrame.new(origin) * CFrame.Angles(0, 0, math.rad(rod:GetAttribute("Angle"))) * CFrame.new(2, 0, 0)
                rod.AssemblyAngularVelocity = Vector3.zero
                rod.AssemblyLinearVelocity = Vector3.zero
            end
        "#);
        for (frame, short) in [(8, 65.0302505), (9, 65.0300751)] {
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &format!(r#"
                for _, t in {{ {{"hinge1.5", {short}}}, {{"cone1.5", {short}}}, {{"hinge2", 65.0300751}}, {{"cone2", 65.0300751}} }} do
                    local y = workspace:FindFirstChild(t[1]).Position.Y
                    assert(math.abs(y - t[2]) < 1e-5, t[1] .. " r{residue} f{frame} y " .. y)
                end
            "#));
        }
    }

    #[test]
    fn nextgen_gravity_edit_samples_current_gravity_on_wake() {
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(1), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            for _, item in {{"Rest", 128, 0}, {"Moving", 200, 12}} do
                local name, height, vx = table.unpack(item)
                local p = Instance.new("Part")
                p.Name, p.Size, p.CanCollide = name, Vector3.one * 2, false
                p.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
                p.Position, p.Parent = Vector3.yAxis * height, workspace
                p.AssemblyLinearVelocity = Vector3.xAxis * vx
            end
        "#);
        for _ in 1..=100 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        {
            let state = engine.state.borrow();
            let scene = state.physics.as_ref().unwrap();
            for (name, sleeping) in [(b"Rest".as_slice(), true), (b"Moving".as_slice(), false)] {
                let part = state.dom.find_child(engine.world().workspace, name).unwrap();
                assert_eq!(scene.sleep.sleeping(scene.bodies.find(part).unwrap()), sleeping);
            }
        }
        run(&vm, &engine, "workspace.Gravity = 24");
        // Both r1 takes of alignment and legacy-movers, from their PH100
        // height and velocity. The moving timebase retains its prior sample.
        for frame in 101..=132 {
            if frame == 131 { run(&vm, &engine, "workspace.Gravity = 0"); }
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let (y, vy, moving_y, moving_vy) = match frame {
                101 => (127.99583435, -0.400000036, 200.0, 0.0),
                116 => (127.04833221, -6.69999647, 199.19998169, -6.00000095),
                131 => (124.57333374, -12.69999218, 196.89999390, -11.99999714),
                132 => (124.36166382, -12.69999218, 196.69999695, -11.99999714),
                _ => continue,
            };
            run(&vm, &engine, &format!(r#"
                for _, t in {{ {{workspace.Rest,{y},{vy}}}, {{workspace.Moving,{moving_y},{moving_vy}}} }} do
                    local p = t[1]
                    assert(math.abs(p.Position.Y - t[2]) < 0.00001, p.Name .. " Y at {frame}: " .. p.Position.Y)
                    assert(math.abs(p.AssemblyLinearVelocity.Y - t[3]) < 0.000001, p.Name .. " Vy at {frame}: " .. p.AssemblyLinearVelocity.Y)
                end
            "#));
        }
    }

    #[test]
    fn nextgen_destroying_a_support_releases_a_sleeping_body_on_its_aligned_clock() {
        // Two 0.749 destroy-support takes at each residue. The gravity
        // impulse counts the solved ticks; Y distinguishes subdivisions.
        for (residue, held_moment, release_ticks, release_moment) in [(0, 16, 4, 16), (1, 10, 7, 34), (2, 12, 6, 28), (3, 10, 5, 21)] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                local floor = Instance.new("Part")
                floor.Name, floor.Size, floor.Anchored = "Floor", Vector3.new(48, 2, 48), true
                floor.Position, floor.Parent = -Vector3.yAxis, workspace
                local p = Instance.new("Part")
                p.Name, p.Size = "Body", Vector3.one * 2
                p.Position, p.Parent = Vector3.yAxis, workspace
            "#);
            for _ in 1..70 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            {
                let state = engine.state.borrow();
                let scene = state.physics.as_ref().unwrap();
                let part = state.dom.find_child(engine.world().workspace, b"Body").unwrap();
                assert!(scene.sleep.sleeping(scene.bodies.find(part).unwrap()));
            }
            run(&vm, &engine, "workspace.Floor:Destroy()");
            for frame in 70..=90 {
                run(&vm, &engine, r#"
                    local p = workspace.Body
                    p:SetAttribute("Y", p.Position.Y)
                    p:SetAttribute("Vy", p.AssemblyLinearVelocity.Y)
                "#);
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let (ticks, moment) = match frame {
                    70..=84 => (4, held_moment),
                    85 => (release_ticks, release_moment),
                    _ => (4, 16),
                };
                run(&vm, &engine, &format!(r#"
                    local p = workspace.Body
                    local y, vy = p:GetAttribute("Y"), p:GetAttribute("Vy")
                    local elapsed = (vy - p.AssemblyLinearVelocity.Y) * 240 / workspace.Gravity
                    local displacement = (y - p.Position.Y + vy * {ticks} / 240) * 240^2 / workspace.Gravity
                    assert(math.abs(elapsed - {ticks}) < 0.0001, "r{residue} PH{frame} ticks " .. elapsed)
                    assert(math.abs(displacement - {moment}) < 0.002, "r{residue} PH{frame} moment " .. displacement)
                "#));
            }
        }
    }

    #[test]
    fn nextgen_rectangular_boxes_regrade_in_free_flight() {
        // Studio 0.749 thrown-apex and collidable-flight-control, two takes
        // at each residue. Both sizes cross a speed boundary during a step.
        let apex = [(72.5323105, -67.5450134), (71.694809, -68.3625183),
            (71.9796524, -67.5450134), (72.2338333, -68.3625107)];
        let controls = [(54.4131393, -79.1949921), (53.4163857, -80.0124969),
            (53.7497787, -79.1949921), (54.066124, -80.0124969)];
        for residue in 0..4 {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue as u8), None);
            run(&vm, &engine, r#"
                for _, t in { {"Apex",1,0,80,18,42,-7}, {"Solid",4,-4,70,0,14,-3}, {"Ghost",4,4,70,0,14,-3} } do
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.CanCollide = t[1], Vector3.new(3,2,t[2]), t[1] == "Solid"
                    p.Position, p.Parent = Vector3.new(t[3],t[4],0), workspace
                    p.AssemblyLinearVelocity = Vector3.new(t[5],t[6],t[7])
                end
            "#);
            for frame in 1..=33 {
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let (names, (y, vy)) = match frame {
                    28 => ("workspace.Solid, workspace.Ghost", controls[residue]),
                    33 => ("workspace.Apex", apex[residue]),
                    _ => continue,
                };
                run(&vm, &engine, &format!(r#"
                    local expected = Vector3.new({y}, {vy}, 0)
                    for _, p in {{ {names} }} do
                        assert(p.Position.Y == expected.X and p.AssemblyLinearVelocity.Y == expected.Y, p.Name .. " r{residue} PH{frame}")
                    end
                "#));
            }
        }
    }

    #[test]
    fn nextgen_rotated_free_box_uses_its_authored_dimensions_at_both_speed_boundaries() {
        // Studio s37/s38: the diagonal boundaries lie between 54/59 and
        // 178/188 studs/s. A roll or compound tilt kept axial X motion coarse.
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(1), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 10
            local x,z,diagonal = Vector3.xAxis,Vector3.zAxis,Vector3.new(1,0,1).Unit
            local cases = {
                {0,90,0,x,100,16}, {0,0,90,x,100,16}, {45,0,45,x,100,16},
                {0,0,0,diagonal,54,16}, {0,45,0,diagonal,59,12},
                {0,0,0,diagonal,178,12}, {0,0,0,diagonal,188,10},
                {0,90,0,z,45,16}, {0,90,0,z,51,12}, {0,0,0,z,140,12}, {0,0,0,z,148,10}
            }
            local folder = Instance.new("Folder", workspace)
            folder.Name = "Flights"
            for i, t in cases do
                local p = Instance.new("Part")
                p.Name, p.Size, p.CanCollide = "Box" .. i, Vector3.new(4,1,1), false
                p.CFrame = CFrame.new(0, 10, i*10) * CFrame.Angles(math.rad(t[1]), math.rad(t[2]), math.rad(t[3]))
                p:SetAttribute("Launch", t[4]*t[5])
                p:SetAttribute("Moment", t[6])
                p.Parent = folder
            end
        "#);
        for frame in 1..=10 {
            run(&vm, &engine, &format!(r#"
                for _,p in workspace.Flights:GetChildren() do
                    p:SetAttribute("OldY", p.Position.Y)
                    p:SetAttribute("OldVy", p.AssemblyLinearVelocity.Y)
                    if {frame} == 3 then
                        p:ApplyImpulse(p:GetAttribute("Launch") * p.AssemblyMass)
                    end
                end
            "#));
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            if frame < 5 { continue; }
            run(&vm, &engine, r#"
                for _,p in workspace.Flights:GetChildren() do
                    local moment = (p:GetAttribute("OldY") + p:GetAttribute("OldVy")/60 - p.Position.Y)*240^2/10
                    assert(math.abs(moment - p:GetAttribute("Moment")) < .02, p.Name .. " moment " .. moment)
                end
            "#);
        }
    }

    #[test]
    fn nextgen_free_velocity_write_keeps_its_physical_grid_until_release() {
        // Two Studio 0.749 takes per residue and input order give the same
        // X travel, gravity impulse and vertical displacement through PH23.
        for (residue, held_moment, release_ticks, release_moment) in [(0, 16, 4, 16), (1, 10, 7, 34), (2, 12, 6, 28), (3, 10, 5, 21)] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position = "Body", Vector3.one * 2, Vector3.new(0,60,0)
                p.CanCollide, p.Parent = false, workspace
            "#);
            for _ in 0..7 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, r#"
                local p = workspace.Body
                p.AssemblyLinearVelocity = Vector3.new(2, 0, 0)
                p:ApplyImpulse(Vector3.new(12, 0, 0))
            "#);
            for frame in 8..=23 {
                run(&vm, &engine, r#"
                    local p = workspace.Body
                    p:SetAttribute("From", p.Position)
                    p:SetAttribute("Vy", p.AssemblyLinearVelocity.Y)
                "#);
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let (ticks, moment) = if frame == 23 { (release_ticks, release_moment) } else { (4, held_moment) };
                run(&vm, &engine, &format!(r#"
                    local p = workspace.Body
                    local d = p.Position - p:GetAttribute("From")
                    local vy = p:GetAttribute("Vy")
                    assert(math.abs(d.X * 240 / p.AssemblyLinearVelocity.X - {ticks}) < 0.0001)
                    assert(math.abs((vy - p.AssemblyLinearVelocity.Y) * 240 / workspace.Gravity - {ticks}) < 0.0001)
                    local moment = (vy * {ticks} / 240 - d.Y) * 240^2 / workspace.Gravity
                    assert(math.abs(moment - {moment}) < 0.015, moment)
                "#));
            }
        }
    }

    #[test]
    fn nextgen_resting_box_distinguishes_impulse_and_script_write() {
        for (settle, edit, promoted) in [
            (0, "b:ApplyImpulse(Vector3.xAxis * (10 * b.AssemblyMass))", false),
            (0, "b.AssemblyAngularVelocity = Vector3.yAxis", true),
            (40, "b:ApplyImpulse(Vector3.xAxis * (5 * b.AssemblyMass))", true),
        ] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(3), None);
            run(&vm, &engine, r#"
                local floor = Instance.new("Part")
                floor.Anchored, floor.Size = true, Vector3.new(2000, 2, 40)
                floor.Position = Vector3.new(0, -1, 0)
                local slick = PhysicalProperties.new(1, 0, 0, 100, 1)
                floor.CustomPhysicalProperties, floor.Parent = slick, workspace
                local b = Instance.new("Part")
                b.Name, b.Size, b.Position = "Box", Vector3.one * 2, Vector3.yAxis
                b.CustomPhysicalProperties, b.Parent = slick, workspace
            "#);
            let part = engine.state.borrow().dom.find_child(engine.world().workspace, b"Box").unwrap();
            for _ in 0..settle { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            for frame in 1..=19 {
                if frame == 3 {
                    let state = engine.state.borrow();
                    let scene = state.physics.as_ref().unwrap();
                    assert_eq!(scene.sleep.sleeping(scene.bodies.find(part).unwrap()), settle > 0);
                    drop(state);
                    run(&vm, &engine, &format!("local b = workspace.Box\n{edit}"));
                }
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                if frame < 3 { continue; }
                let state = engine.state.borrow();
                let scene = state.physics.as_ref().unwrap();
                let id = scene.bodies.find(part).unwrap();
                let clock = scene.bodies.meta[id].clock();
                let starts: Vec<_> = (scene.clock.frame_first..scene.clock.next).filter_map(|t| clock.starting(t)).collect();
                let expected: &[usize] = match (promoted, frame) {
                    (true, 3..=17) => &[1, 1, 1, 1],
                    (true, 18) => &[1, 4],
                    _ => &[4],
                };
                assert_eq!(starts, expected, "{edit} at frame {frame}");
            }
        }
    }

    #[test]
    fn nextgen_unanchored_written_cube_takes_its_band_from_its_impact() {
        // Studio 0.749 zz-probe/unanchor-write-clock, 2 takes per residue (FRICTION-O fo-probe/impact-friction): 1.5-stud
        // cubes, mu 0.4, e 0.5, gravity 196.2. Launch rests anchored on the floor and Gap 0.3 studs above it; both are
        // unanchored and written (60, -40, 0) on one frame. Launch solves its impact on a fine step and takes 60 Hz after
        // it. Gap keeps 120 Hz through its landing and joins the 60 Hz grid on the boundary after it. Open: at residues 1
        // and 2 Studio's Gap keeps 120 Hz from the frame start to the 60 Hz grid, where r-engine has no step; a rule for every
        // contact island that widens off its grid broke measure-contact/step-flight (a 0.2-stud cube at 240 Hz waits).
        // Per residue, Launch's and Gap's step widths in fine ticks on the write frame and the frame after it.
        type Widths = [&'static [usize]; 2];
        let expected: [(u8, Widths, Widths); 4] = [
            (0, [&[1, 1, 1, 1], &[4]], [&[1, 1, 2], &[4]]),
            (1, [&[1, 2, 4], &[4]], [&[1, 2, 2], &[2, 4]]),
            (2, [&[1, 1, 4], &[4]], [&[1, 1, 2], &[2, 4]]),
            (3, [&[1, 2, 2], &[4]], [&[1, 2, 2], &[4]]),
        ];
        for (residue, launch, gap) in expected {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 196.2
                local props = PhysicalProperties.new(1, 0.4, 0.5, 1, 1)
                local floor = Instance.new("Part")
                floor.Anchored, floor.Size, floor.Position = true, Vector3.new(400, 1, 400), Vector3.new(0, -0.5, 0)
                floor.CustomPhysicalProperties, floor.Parent = props, workspace
                for i, lane in { { "Launch", 0 }, { "Gap", 0.3 } } do
                    local p = Instance.new("Part")
                    p.Name, p.Anchored, p.Size = lane[1], true, Vector3.one * 1.5
                    p.Position = Vector3.new(-60, 0.75 + lane[2], i * 12)
                    p.CustomPhysicalProperties, p.Parent = props, workspace
                end
            "#);
            for _ in 0..9 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, r#"
                for _, name in { "Launch", "Gap" } do
                    local p = workspace[name]
                    p.Anchored = false
                    p.AssemblyLinearVelocity = Vector3.new(60, -40, 0)
                end
            "#);
            for frame in 0..2 {
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let state = engine.state.borrow();
                let scene = state.physics.as_ref().unwrap();
                for (name, want) in [("Launch", launch[frame]), ("Gap", gap[frame])] {
                    if name == "Gap" && matches!(residue, 1 | 2) { continue; }
                    let part = state.dom.find_child(engine.world().workspace, name.as_bytes()).unwrap();
                    let clock = scene.bodies.meta[scene.bodies.find(part).unwrap()].clock();
                    let starts: Vec<_> = (scene.clock.frame_first..scene.clock.next).filter_map(|t| clock.starting(t)).collect();
                    assert_eq!(starts, want, "{name} at residue {residue}, frame {frame} after the write");
                }
            }
        }
    }

    #[test]
    fn nextgen_part_unanchored_into_a_resting_box_holds_their_island_fine_for_60_ticks() {
        // Studio 0.749 zz-probe/newborn-neighbor (CORE-O, residues 0 and 3): a 1.5-stud cube anchored 0.05 deep in the top
        // of a free 3x1x3 box resting on the floor is unanchored. Their contact solves on the cube's fine birth ticks, and
        // the island stays at 240 Hz until the first coarse start at least 60 ticks after the birth boundary: 16 fine
        // frames at r0, 15 and one fine tick at r3.
        let expected: [(u8, usize, &[usize]); 2] = [(0, 16, &[4]), (3, 15, &[1, 4])];
        for (residue, fine_frames, last) in expected {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 196.2
                local function part(name, anchored, size, y, density)
                    local p = Instance.new("Part")
                    p.Name, p.Anchored, p.Size, p.Position = name, anchored, size, Vector3.new(0, y, 0)
                    p.CustomPhysicalProperties = PhysicalProperties.new(density, 0.4, 0.5, 1, 1)
                    p.Parent = workspace
                end
                part("Floor", true, Vector3.new(400, 1, 400), -0.5, 1)
                part("Box", false, Vector3.new(3, 1, 3), 0.5, 2)
                part("Cube", true, Vector3.one * 1.5, 1.7, 1.25)
            "#);
            for _ in 0..9 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, "workspace.Cube.Anchored = false");
            for frame in 0..=fine_frames {
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                let state = engine.state.borrow();
                let scene = state.physics.as_ref().unwrap();
                for name in ["Cube", "Box"] {
                    let part = state.dom.find_child(engine.world().workspace, name.as_bytes()).unwrap();
                    let clock = scene.bodies.meta[scene.bodies.find(part).unwrap()].clock();
                    let starts: Vec<_> = (scene.clock.frame_first..scene.clock.next).filter_map(|t| clock.starting(t)).collect();
                    let want: &[usize] = if frame < fine_frames { &[1, 1, 1, 1] } else { last };
                    assert_eq!(starts, want, "{name} at residue {residue}, frame {frame} after the unanchor");
                }
            }
        }
    }
}

//! One scalar velocity constraint. Body indices address the current assembly layout.
//! The projected impulse is in mass * studs/s for a point row and torque * seconds for an angular row.
use std::cell::{Cell, OnceCell, RefCell};
use glam::{Mat3, Vec3};
use crate::{Engine, InstanceId, State};
use super::{body::Bodies, broad::Broad, collide::Pose};
pub use super::body::{BodyId, Collider};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyChangeKind { Added, Removed, Changed, Woke, Slept }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BodyChange {
    pub body: BodyId,
    pub root: InstanceId,
    pub kind: BodyChangeKind,
}

#[derive(Clone, Copy, Debug)]
pub struct Cadence {
    /// Simulated seconds per physical island step.
    pub dt: f32,
    /// Physical steps whose first numeric slice occurs in this scheduler frame.
    pub steps: usize,
    pub first_slice: bool,
}

#[derive(Clone, Copy)]
pub struct Connection {
    pub owner: InstanceId,
    pub bodies: [BodyId; 2],
}

/// Attachment geometry for the velocity solve of an axial rod or taut cable.
#[derive(Clone, Copy)]
pub struct DistanceGeometry {
    /// Vector between the attachment points, from end zero to end one.
    pub gap: Vec3,
    /// Attachment offsets from the corresponding centres of mass.
    pub arms: [Vec3; 2],
    /// Start motion of each end. The solver uses these values for prescribed ends.
    pub motion: [(Vec3, Vec3); 2],
    /// Signed row target before the prescribed ends' motion is folded into the row.
    pub target: f32,
}

/// Established connections whose solved translations or rotations can raise their rate.
#[derive(Default)]
pub struct CorrectionRateInputs {
    pub linear: Vec<[BodyId; 2]>,
    pub angular: Vec<[BodyId; 2]>,
    /// Linear corrections that promote in the body's birth frame too. A ControllerManager's stand lift does (CONTROLLER-O
    /// c03low: the birth frame's coarse start is trimmed to one tick, `1+1+4+1`); a joint's birth offset closes on the
    /// coarse step instead (solver-probes/joint-offset).
    pub birth_linear: Vec<[BodyId; 2]>,
    /// Begin on fine steps for this body's linear correction. Its component can
    /// return to the ordinary grid once the delivered correction subsides.
    pub initially_fine: Vec<BodyId>,
    /// Bodies a drive keeps awake through this frame's sleep check.
    pub awake: Vec<BodyId>,
    /// Ends of a spring stiffer than 200 whose island takes the stiff-spring birth
    /// schedule (`spring_birth`).
    pub springs: Vec<[BodyId; 2]>,
    /// Ends of every hinge, ball, slider, cylinder and universal joint: a stiff spring's island that one of these also
    /// holds keeps the plain constraint birth (R_ENGINE_NEXTGEN_SPRING_JOINED_BIRTH in rate.rs).
    pub rigid_ends: Vec<[BodyId; 2]>,
    /// Ends of every joint that pushes a row, a rope only while taut or stretched.
    pub row_ends: Vec<[BodyId; 2]>,
    /// Ends of a slack rope, which pushes no row: an island only such ropes hold keeps single ticks to its birth boundary.
    pub slack_ends: Vec<[BodyId; 2]>,
    /// Bodies a mover holds in the position stage (a LinearVelocity's Vector or Plane drive at its points, a rigid
    /// AlignPosition). Contact push-out barely moves them, so they take no deep push-out ladder.
    pub held: Vec<BodyId>,
    /// Ends of a SpringConstraint with limits (`stop_linear`) or a TorsionSpringConstraint with limits (`stop_angular`):
    /// their stop corrections promote the island by the travel rule alone (`articulated::distance_stop_rate`).
    pub stop_linear: Vec<[BodyId; 2]>,
    pub stop_angular: Vec<[BodyId; 2]>,
}

/// CONSTRAINTS-B-O stiff-spring births (Studio 0.749 stepping-stiff-spring, creation residues 0-3). A spring island
/// takes single ticks up to the next even tick, two-tick steps up to the first four-tick boundary at least four ticks
/// after its birth, then four-tick steps. Frames start at the world phase and run every step that starts in them, so
/// a step can end after its frame. Steps per frame: r0 1,1,2|4, r1 1,2,2|2,4, r2 1,1,2|2,4, r3 1,2,2|4. That is
/// NEXTGEN-MEASURE's frame-locked solve order and fits both takes' poses and velocities at every residue. Returns the
/// island's clock for a frame that starts before that boundary, or `None` once the island is on the grid.
pub(super) fn spring_birth(born: usize, first: usize) -> Option<Clock> {
    let change = spring_birth_change(born);
    (first < change.tick).then(|| Clock {
        stride: 4,
        rate_change: Some(change),
        source_change: Some(SourceChange::Rejoin(RateChange { tick: (born + 2) & !1, before: 1 })),
    })
}

/// The two-tick hold of a spring island's birth: it ends on the first four-tick boundary at least four ticks after
/// the birth.
pub(super) fn spring_birth_change(born: usize) -> RateChange {
    RateChange { tick: (born + 7) & !3, before: 2 }
}

impl CorrectionRateInputs {
    pub(super) fn is_empty(&self) -> bool {
        self.linear.is_empty() && self.angular.is_empty() && self.birth_linear.is_empty()
            && self.stop_linear.is_empty()
            && self.stop_angular.is_empty()
    }
}

/// At or below this correction, in studs or radians, a joint asks for no fine step: the floor of
/// `correction_requests_fine_step`, which the fine correction hold in `CorrectionRates::begin` shares.
pub const FINE_CORRECTION_FLOOR: f32 = 0.03;

/// Signed physical travel and pose correction over the same old-width step, in
/// studs for translation or radians for rotation. The physical velocity includes forces.
pub fn correction_requests_fine_step(physical_travel: Vec3, correction: Vec3) -> bool {
    // Studio 0.749: 3,432 pivot comparisons in studs and 476 distinguishable
    // angular-stop edits in radians. Reversing motion can change the controlling end.
    if correction.length_squared() <= FINE_CORRECTION_FLOOR * FINE_CORRECTION_FLOOR { return false; }
    correction.length() > 0.6 * ((physical_travel + correction).length() + 0.05)
}

/// The world's 240 Hz grid. A callback can start a coarse step that ends after the callback.
pub(super) struct FineClock {
    pub frame_first: usize,
    pub next: usize,
    pub first_slots: Option<usize>,
    pub measured_birth: Option<u8>,
    pub phase_override: Option<u8>,
    pub origin: u8,
    remainder: f64,
}

impl FineClock {
    pub fn new(phase_override: Option<u8>, measured_birth: Option<u8>) -> Self {
        let origin = phase_override.unwrap_or_else(|| match measured_birth {
            Some(ticks @ 5..=7) => (8 - ticks) & 3,
            _ => 0,
        });
        Self { frame_first: usize::from(origin), next: usize::from(origin), first_slots: None, measured_birth, phase_override, origin, remainder: 0.0 }
    }

    pub fn increment(&mut self, delta: f64, fixed: bool) -> Schedule {
        // Keep the signed remainder if an observed short first callback deferred some fine ticks,
        // or a longer one used ticks in advance. Measured frame times already contain their catch-up.
        let elapsed = self.remainder + delta * 240.0;
        let ordinary = (elapsed + 1e-8).floor() as usize;
        let count = match (self.first_slots, fixed, self.measured_birth) {
            (None, false, Some(ticks)) => {
                let observed = usize::from(ticks);
                let prefix = 4 - usize::from(self.origin);
                // One coarse start can account for up to four effective fine ticks on the
                // witness. Preserve the observed callback duration wherever it fits that start.
                if observed > prefix && (observed - prefix).is_multiple_of(4) {
                    ordinary.clamp(observed - 3, observed)
                } else { observed }
            }
            _ => ordinary,
        };
        let schedule = Schedule { first: self.next, count, slice: 0, frame_dt: delta as f32 };
        self.frame_first = schedule.first;
        self.first_slots.get_or_insert(count);
        self.remainder = elapsed - count as f64;
        self.next = self.next.wrapping_add(count);
        schedule
    }

    /// The next ordinary 60 Hz boundary after the DGT observed when the body entered the world.
    pub fn birth_prefix(game_time: Option<f64>, tick: usize) -> usize {
        let residue = match game_time.map(|seconds| seconds * 240.0) {
            Some(ticks) if ticks.is_finite() => ticks.round().rem_euclid(4.0) as usize,
            _ => tick & 3,
        };
        4 - residue
    }
}

#[derive(Clone, Copy)]
pub(super) struct Schedule {
    pub first: usize,
    pub count: usize,
    pub slice: usize,
    pub frame_dt: f32,
}

/// A measured initial rate ends on this fine tick. Subsequent steps keep its phase.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct RateChange {
    pub tick: usize,
    pub before: usize,
}

impl RateChange {
    /// Mature mechanism edits hold the fine rate until the first coarse start at
    /// least 60 slots away. Further edits during the hold keep its original deadline.
    pub fn hold_fine(first: usize, previous: Option<Self>) -> Self {
        Self::hold(first, previous, 1)
    }

    /// Velocity writes and a sleep release in Studio 0.749 keep the widest
    /// aligned stride (4, 1, 2, 1 by residue) until the coarse boundary.
    pub fn aligned_hold(first: usize, previous: Option<Self>) -> Option<Self> {
        let phase = previous.map_or(0, |change| change.tick);
        let stride = match first.wrapping_sub(phase) & 3 {
            0 => return previous,
            2 => 2,
            _ => 1,
        };
        Some(Self::hold(first, previous, stride))
    }

    /// Studio 0.749 keeps a promotion of a mature body to a finer rate until the first coarse start at least 60 ticks
    /// later, on the body's grid. Triggers: mechanism edits (`hold_fine`), velocity writes (`aligned_hold`), a free
    /// body's speed band narrowing below the width it was stepping at, in a frame that ends without contact
    /// (`R_ENGINE_PHYSICS_BAND_HOLD`), and a newborn's contact on its fine birth ticks pulling a mature free body into its
    /// island (`rate::newborn_hold`, `R_ENGINE_NEXTGEN_NEWBORN_HOLD`). An active hold at least as fine keeps its deadline.
    /// Untested: a fast mature body landing on a resting mature free box (neither trigger covers it).
    pub fn hold(first: usize, previous: Option<Self>, stride: usize) -> Self {
        if let Some(change) = previous && change.before <= stride && first < change.tick {
            return change;
        }
        let earliest = first.saturating_add(60);
        let phase = previous.map_or(0, |change| change.tick);
        Self { tick: earliest.saturating_add(phase.wrapping_sub(earliest) & 3), before: stride }
    }
}

/// The assembly's normal stride and any measured change of physical rate.
#[derive(Clone, Copy)]
pub(super) struct Clock {
    pub stride: usize,
    pub rate_change: Option<RateChange>,
    pub source_change: Option<SourceChange>,
}

#[derive(Clone, Copy)]
pub(super) enum SourceChange { Rejoin(RateChange), Promote(RateChange) }

impl SourceChange {
    fn boundary(self) -> usize {
        match self { Self::Rejoin(c) | Self::Promote(c) => c.tick }
    }
}

impl Clock {
    pub fn new(stride: usize, rate_change: Option<RateChange>) -> Self {
        Self { stride, rate_change, source_change: None }
    }

    fn phase(self) -> usize { self.rate_change.map_or(0, |change| change.tick) }

    pub fn stride_at(self, tick: usize) -> usize {
        let stride = self.rate_change.filter(|change| tick < change.tick).map_or(self.stride, |change| self.stride.min(change.before));
        match self.source_change {
            Some(SourceChange::Rejoin(c)) if tick < c.tick => stride.min(c.before),
            Some(SourceChange::Promote(c)) if tick < c.tick => c.before,
            _ => stride,
        }
    }

    pub fn rejoin_after(self, first: usize, previous: usize) -> Option<SourceChange> {
        let stride = self.stride_at(first);
        let wait = self.phase().wrapping_sub(first) & (stride - 1);
        (previous < stride && wait != 0).then_some(SourceChange::Rejoin(RateChange { tick: first.saturating_add(wait), before: previous }))
    }

    /// Keep the start just taken in the world's history even when the next
    /// tick itself is aligned to the slower stride.
    pub fn rejoin_after_start(self, at: usize, previous: usize) -> SourceChange {
        let next = at.saturating_add(1);
        self.rejoin_after(next, previous).unwrap_or(SourceChange::Rejoin(RateChange { tick: next, before: previous }))
    }

    pub fn promote_after_start(self, first: usize, previous: usize) -> SourceChange {
        let wait = self.phase().wrapping_sub(first) & (previous - 1);
        SourceChange::Promote(RateChange { tick: first.saturating_add(wait + 1), before: previous })
    }

    pub fn promotion_at(self, tick: usize) -> Option<usize> {
        let SourceChange::Promote(c) = self.source_change? else { return None };
        (tick.checked_add(1) == Some(c.tick)).then(|| self.stride_at(c.tick))
    }

    pub fn starting(self, tick: usize) -> Option<usize> {
        let stride = self.stride_at(tick);
        (tick.wrapping_sub(self.phase()) & (stride - 1) == 0).then_some(stride)
    }

    /// A body launched on the half grid can take one half step before its first coarse boundary.
    pub fn flight_start(self, tick: usize, early_half_step: bool) -> Option<usize> {
        if early_half_step && let Some(change) = self.rate_change
            && change.before == 1 && tick < change.tick && change.tick - tick <= 2 {
            return (self.stride == 1 || change.tick - tick == 2).then_some(self.stride.min(2));
        }
        self.starting(tick)
    }

    /// Physical widths and counts in time order. Releasing a fine mechanism
    /// during the last half-step of a write hold can use all three widths.
    pub fn intervals(self, first: usize, count: usize) -> [(usize, usize); 3] {
        let phase = self.phase();
        let before = phase.saturating_sub(first).min(count);
        let starts = |start: usize, length: usize, stride: usize| {
            let offset = phase.wrapping_sub(start) & (stride - 1);
            length.saturating_sub(offset).div_ceil(stride)
        };
        let early = self.rate_change.map_or(self.stride, |change| self.stride.min(change.before));
        let Some(change) = self.source_change else {
            return [(early, starts(first, before, early)), (self.stride, starts(first + before, count - before, self.stride)), (self.stride, 0)];
        };
        let end = change.boundary().saturating_sub(first).min(count);
        let (a, b) = (end.min(before), end.max(before));
        [(0, a), (a, b), (b, count)].map(|(from, to)| {
            let stride = self.stride_at(first + from);
            (stride, starts(first + from, to - from, stride))
        })
    }

    pub(super) fn emission_mask(self, frame: Schedule) -> u8 {
        if matches!(self.source_change, Some(SourceChange::Promote(_))) {
            let mut starts = WorldStarts { first: frame.first, ends: [0; 4], missing_first: 0 };
            starts.include(self, frame.count);
            return starts.ends.iter().enumerate().fold(0, |mask, (residue, &end)| {
                let offset = residue.wrapping_sub(frame.first) & 3;
                let skipped = usize::from(starts.missing_first & (1 << residue) != 0) * 4;
                if offset + skipped < end { mask | (1 << residue) } else { mask }
            });
        }
        let phase = self.phase();
        let mask = |stride| match stride { 1 => 0b1111, 2 => 0b0101 << (phase & 1), _ => 1 << (phase & 3) };
        let mut result = mask(self.stride);
        if let Some(change) = self.rate_change && frame.first < change.tick { result |= mask(change.before); }
        if let Some(SourceChange::Rejoin(change)) = self.source_change && frame.first < change.tick { result |= mask(change.before); }
        result
    }
}

impl Schedule {
    fn starts_translation_pair(self, rate_change: Option<RateChange>) -> bool {
        let clock = Clock::new(2, rate_change);
        self.slice + 1 < self.count && clock.starting(self.first + self.slice) == Some(2)
    }

    pub fn idle_starts(self, fixed: bool) -> WorldStarts {
        WorldStarts { first: self.first, ends: if fixed { [self.count; 4] } else { [self.count, 0, 0, 0] }, missing_first: 0 }
    }

    fn cadence(self, clock: Clock) -> Cadence {
        let tick = self.first + self.slice;
        let intervals = clock.intervals(self.first, self.count);
        Cadence { dt: clock.stride_at(tick) as f32 / 240.0, steps: intervals.iter().map(|(_, count)| count).sum(),
            first_slice: self.slice < self.count && clock.starting(tick).is_some() }
    }
}

/// Change in world-space velocity from script impulses accepted in the first physical interval.
#[derive(Clone, Copy, Debug)]
pub struct IncomingImpulse {
    /// First simulation tick of this input sample. Stable across all emissions that share it.
    pub start_tick: usize,
    pub linear_delta: Vec3,
    pub angular_delta: Vec3,
    pub dt: f32,
}

struct DriveSample {
    body: BodyId,
    root: InstanceId,
    tick: usize,
    stride: usize,
    window: usize,
    anchored_support: bool,
    delta: (Vec3, Vec3),
}

impl DriveSample {
    fn set_clock(&mut self, clock: Clock) {
        for offset in 0..4 {
            if let Some(stride) = clock.starting(self.tick.wrapping_add(offset)) {
                self.stride = stride;
                self.window = offset + stride;
                return;
            }
        }
        unreachable!("a physical interval starts within four fine ticks");
    }

    fn covers(&self, tick: usize) -> bool { tick.wrapping_sub(self.tick) < self.window }
}

#[derive(Default)]
pub(super) struct DriveSamples {
    by_body: Vec<usize>,
    active: Vec<DriveSample>,
}

impl DriveSamples {
    pub fn is_empty(&self) -> bool { self.active.is_empty() }

    fn remove(&mut self, index: usize) {
        let removed = self.active.swap_remove(index);
        self.by_body[removed.body] = usize::MAX;
        if let Some(moved) = self.active.get(index) { self.by_body[moved.body] = index; }
    }

    pub fn discard(&mut self, body: BodyId) {
        if let Some(&index) = self.by_body.get(body) && index != usize::MAX { self.remove(index); }
    }

    pub fn expire(&mut self, tick: usize) {
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].covers(tick) { i += 1; continue; }
            self.remove(i);
        }
    }

    fn sample(&self, id: BodyId, root: InstanceId, tick: usize) -> Option<&DriveSample> {
        let sample = self.active.get(*self.by_body.get(id)?)?;
        (sample.root == root && sample.covers(tick)).then_some(sample)
    }

    /// Restitution samples motion before a script impulse on the first physical solve. A
    /// contact reached on a later interval sees the full velocity from the earlier impulse.
    pub(super) fn at_physical_start(&self, body: BodyId, root: InstanceId, tick: usize) -> Option<(Vec3, Vec3)> {
        if self.active.is_empty() { return None; }
        let sample = self.sample(body, root, tick)?;
        (tick.wrapping_sub(sample.tick) == sample.window - sample.stride).then_some(sample.delta)
    }

    pub fn record(&mut self, body: BodyId, root: InstanceId, tick: usize, clock: Clock, delta: (Vec3, Vec3)) {
        if self.by_body.len() <= body { self.by_body.resize(body + 1, usize::MAX); }
        let entry = self.by_body[body];
        let mut next = DriveSample { body, root, tick, stride: 1, window: 1, anchored_support: false, delta };
        next.set_clock(clock);
        if let Some(old) = self.active.get_mut(entry) {
            if old.root == root && old.covers(tick) {
                old.delta.0 += delta.0;
                old.delta.1 += delta.1;
            } else { *old = next; }
        } else {
            self.by_body[body] = self.active.len();
            self.active.push(next);
        }
    }

    pub fn anchored_support(&mut self, body: BodyId, tick: usize) {
        if let Some(sample) = self.by_body.get(body).and_then(|&i| self.active.get_mut(i))
            && sample.tick == tick { sample.anchored_support = true; }
    }

    pub fn select(&mut self, assemblies: &[super::body::Assembly], tick: usize) {
        for sample in &mut self.active {
            if sample.tick == tick && assemblies[sample.body].root == sample.root {
                // Impulse-transfer holds out the delta for two fine ticks on an anchored
                // support and one on a mobile plate of either measured mass.
                let clock = if sample.anchored_support { Clock::new(2, None) } else { assemblies[sample.body].clock() };
                sample.set_clock(clock);
            }
        }
    }
}

/// Numeric slice indices on which at least one physical island starts a step in this frame.
#[derive(Clone, Copy, Debug)]
pub struct WorldStarts {
    first: usize,
    // Each residue contributes a prefix. A promotion may skip its first
    // occurrence while completing the previous physical interval.
    ends: [usize; 4],
    missing_first: u8,
}

impl WorldStarts {
    pub fn contains(self, slice: usize) -> bool {
        let residue = self.first.wrapping_add(slice) & 3;
        slice < self.ends[residue] && (slice >= 4 || self.missing_first & (1 << residue) == 0)
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = usize> {
        let mut next = 0;
        (0..self.count()).map(move |_| {
            while !self.contains(next) { next += 1; }
            let slice = next;
            next += 1;
            slice
        })
    }

    pub fn count(self) -> usize {
        self.ends.into_iter().enumerate().map(|(residue, end)| {
            let offset = residue.wrapping_sub(self.first) & 3;
            end.saturating_sub(offset).div_ceil(4)
        }).sum::<usize>() - self.missing_first.count_ones() as usize
    }

    fn include(&mut self, clock: Clock, slices: usize) {
        let phase = clock.phase();
        let previous = *self;
        let rejoin = match clock.source_change { Some(SourceChange::Rejoin(c)) => Some(c), _ => None };
        for (residue, end) in self.ends.iter_mut().enumerate() {
            let from_phase = residue.wrapping_sub(phase);
            if from_phase & (clock.stride - 1) == 0 { *end = slices; continue; }
            for change in [clock.rate_change, rejoin].into_iter().flatten() {
                if from_phase & (change.before - 1) == 0 {
                    *end = (*end).max(change.tick.saturating_sub(self.first).min(slices));
                }
            }
        }
        if self.missing_first != 0 || matches!(clock.source_change, Some(SourceChange::Promote(_))) {
            self.missing_first = 0;
            for slice in 0..slices.min(4) {
                let tick = self.first + slice;
                let residue = tick & 3;
                if slice < self.ends[residue] && !previous.contains(slice) && clock.starting(tick).is_none() {
                    self.missing_first |= 1 << residue;
                }
            }
        }
    }
}

/// Shared by the sources on the simulation thread. Worlds without clock consumers never walk the awake list here.
#[derive(Default)]
pub(super) struct WorldClock {
    fixed: Cell<bool>,
    cached: Cell<Option<WorldStarts>>,
}

impl WorldClock {
    pub fn reset(&self, fixed: bool) {
        self.fixed.set(fixed);
        self.cached.set(None);
    }

    pub fn starts(&self, bodies: &Bodies, schedule: Schedule) -> WorldStarts {
        if self.fixed.get() || bodies.awake.is_empty() { return schedule.idle_starts(self.fixed.get()); }
        if let Some(starts) = self.cached.get() { return starts; }
        let mut starts = WorldStarts { first: schedule.first, ends: [0; 4], missing_first: 0 };
        let mut has_clock = false;
        for &id in &bodies.awake {
            let body = &bodies.meta[id];
            if !body.prepared || body.held { continue; }
            has_clock = true;
            starts.include(body.clock(), schedule.count);
            if starts.ends == [schedule.count; 4] && starts.missing_first == 0 { break; }
        }
        if !has_clock { starts = schedule.idle_starts(false); }
        self.cached.set(Some(starts));
        starts
    }
}

#[derive(Clone, Copy, Default)]
pub struct Jacobian {
    pub linear: Vec3,
    pub angular: Vec3,
}

#[derive(Clone, Copy)]
pub struct Row {
    pub bodies: [BodyId; 2],
    /// Stable source ownership. Equality rows that share a dynamic endpoint still solve together.
    pub mechanism: Option<InstanceId>,
    /// Compliance as a fraction of this row's inverse effective mass. Zero selects a rigid constraint.
    pub compliance: f32,
    pub jacobian: [Jacobian; 2],
    pub target: f32,
    /// Optional target in the independent pose solve, in studs/s or radians/s.
    pub position_target: Option<f32>,
    pub(super) joint_pose_mass: bool,
    pub(super) midpoint_axis: u8,
    pub(crate) pivot_start: bool,
    pub min_impulse: f32,
    pub max_impulse: f32,
    pub impulse: f32,
    /// Physical solve duration that produced the cached impulse; zero for a fresh row.
    pub impulse_dt: f32,
    /// Seed a Next Generation positive normal row with its previous solved force.
    /// A passive cable keeps this multiplier across its catch and clears it when slack.
    pub warm_start_normal: bool,
    /// A spring outside its travel range holds extension fixed while solving damping implicitly.
    pub clamped_extension: bool,
    /// One for scalar rows, two or three on the first row of a vector limit, zero on its remaining rows.
    pub(super) magnitude_axes: u8,
    /// Next Generation solver: the row's signed position error C at the start pose, in studs or radians, such that
    /// moving the ends by Δx with J·Δx = −C closes it. The position stage corrects it (at most 0.3 stud a step for a
    /// linear row). `None` falls back to `position_target`.
    pub error: Option<f32>,
    /// Next Generation solver: the penalty block. Consecutive rows with the same `mechanism`, bodies and block share one
    /// penalty, PenaltyScaling · rows / trace(J M⁻¹ Jᵀ) (NEXTGEN-MEASURE: a ball socket's three point rows, a hinge's
    /// two alignment rows, a motor row alone).
    pub block: u16,
    /// Next Generation solver: the block's PenaltyScaling, `None` for 250 (DebugSimPrimalPenaltyScaling); a rope row
    /// uses 20 (DebugSimPrimalPenaltyScalingRope; CONSTRAINTS-B: ρh² = 20·μ).
    pub penalty_scale: Option<f32>,
    /// Next Generation solver: the block's PenaltyScaling in the position stage, on the m^0.3 pose weights; `None`
    /// uses `penalty_scale`. Rope measured 20·μ in the velocity stage and 2·A in the position stage (CONSTRAINTS-B).
    pub position_penalty_scale: Option<f32>,
    /// Next Generation solver: the most of `error` the position stage corrects in one step. `None` caps a linear row at
    /// 0.3 stud and leaves an angular row uncapped; a PlaneConstraint's rows are uncapped (CONSTRAINTS-B: a 4-stud
    /// offset left 4/251 after one solve).
    pub position_cap: Option<f32>,
    /// Next Generation solver: an implicit finite force instead of a constraint (SpringConstraint, a slack rope's
    /// tension, a torsion spring). Integrated by backward Euler; `target`, the impulse bounds and `error` are unused.
    pub force: Option<ImplicitForce>,
    /// Next Generation solver: the world-frame arm from each body's centre of mass to the point a position-stage point
    /// block moves (an attachment), for the penalty's geometric stiffness in the position stage. `None` leaves it out.
    pub position_arm: Option<[Vec3; 2]>,
    /// Next Generation solver: for a distance row (a rod), the world span from end 0's attachment point to end 1's, with
    /// `position_arm` set too: the position stage adds the distance's curvature. `None` for a point block.
    pub position_span: Option<Vec3>,
    /// Next Generation solver: a rail row (prismatic, cylindrical): its normal turns with end 0 while the point it
    /// holds is end 1's attachment, `position_arm` giving both ends' arms to that point. The position stage adds the
    /// rail's curvature (normal and point both turning), not a point block's.
    pub position_rail: bool,
    /// Next Generation solver: the row's multiplier starts at `impulse` (already rescaled to this step's width by its
    /// emitter) instead of zero. A pivot's point rows carry it over (Studio 0.749's hundred-link chain), and so does a
    /// ControllerManager (CONTROLLER-O c09turn: Studio's turn row starts the first unsaturated frame at its bound).
    pub warm: bool,
    /// Next Generation solver: the row has no joint compliance (DebugSimPrimalVel/PosStageMinComplianceE7) in either stage;
    /// the legacy solver's `compliance` is not read there. A GroundController's stand row and walk are rigid (CONTROLLER-O:
    /// Studio holds a standing root at vy exactly 0 where the compliance leaves −1e-7·g·dt); its other rows and every other
    /// controller's carry the compliance.
    pub rigid: bool,
    /// Next Generation solver: a one-sided row's friction disc. Nonzero on a ControllerManager's stand row, which the next
    /// two rows, marked `tangent` 1 and 2, follow as a contact's tangent pair: their combined impulse is at most
    /// `disc`·(the stand row's impulse) (CONTROLLER-O: a walk takes no force while its stand row is slack).
    pub disc: f32,
    /// Next Generation solver: 1 and 2 for the two rows of a disc's tangent pair, right after the row with `disc`; 0
    /// for any other row. Only this marker pairs a joint row with a disc.
    pub tangent: u8,
    /// Next Generation solver: a mover force (VectorForce, Torque, LineForce, BodyForce, BodyThrust, RocketPropulsion),
    /// a fixed impulse added to its bodies' inertial velocity before the solve instead of solved as a row (`NextGen::step`).
    pub applied: bool,
    /// How Studio 0.749's Next Generation trace logs the row, where that differs from how it solves. Trace only.
    pub logged: Logged,
    /// Next Generation solver: a soft row's compliance per unit of its inverse effective mass, 1/(h·(h·K + C)) for a
    /// spring-damper of stiffness K and damping C per unit mass (a non-kinematic AnimationConstraint). The row then has
    /// its own effective mass 1/w for its penalty, PenaltyScaling/w, and compliance `soft`·w; zero for every other row.
    pub soft: f32,
}

/// How Studio 0.749's Next Generation trace (PrimalConvergenceTrace, PrimalObjective) logs a joint row, where that differs
/// from what the row solves as. It changes the logged counts and terms only, never the solve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Logged {
    #[default]
    AsSolved,
    /// A limit Studio keeps a row for on every solve while it is inactive: r-engine solves it as a fixed zero impulse, and the
    /// trace counts it as a row of its limit's constraint (rod cones, spring stops, hinge, prismatic and torsion limits,
    /// an AnimationConstraint's rows under a zero MaxForce or MaxTorque).
    Idle,
    /// An engaged rod cone: Studio counts it unilateral and leaves it out of `constraint_al` (measure-constraints/rod-cones).
    RodCone,
    /// A BodyVelocity or BodyAngularVelocity axis with MaxForce or MaxTorque 0 (movers/axes.rs `zero_axis_rows`): r-engine solves
    /// it as a fixed zero impulse, and the trace counts it as a row of its mover's constraint, in the mover's block
    /// (movers/velocity-first-steps: 25 linear and 15 angular rows for ten LinearVelocity lines and five of each mover with
    /// one capped axis).
    ZeroAxis,
    /// An engaged angular limit (a hinge, cylinder or twist limit, a torsion stop): Studio counts it unilateral, where an
    /// engaged linear limit is not (nextgen-mech-fix/joint-rows, measure-constraints/torsion-stop-angle).
    AngularLimit,
    /// A spring-type angular drive row Studio counts as a linear row: a torsion spring, kept at zero gains as a fixed zero
    /// impulse, and an angular servo (nextgen-triage/r1314-nocontact-nomover, servo-hinge-start-still, hinge-actuators).
    /// Also a SpringConstraint's row kept at zero gains, a fixed zero impulse of its own constraint (measure-contact/hinge-pairs2).
    Linear,
}

/// A force along a row, `f = −stiffness·(extension + dt·J v) − damping·J v`, capped at `max_force` in magnitude, solved
/// implicitly in the Next Generation solver's velocity stage (its Hessian is dt·(damping + dt·stiffness)). Springs of
/// stiffness 100 to 1e6 match backward Euler with the true stiffness to 1e-5 stud (spec §4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImplicitForce {
    /// Signed extension along the row at the start pose (studs or radians).
    pub extension: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub max_force: f32,
}

impl Row {
    pub(super) fn valid(&self) -> bool {
        self.target.is_finite() && self.impulse.is_finite() && self.jacobian.iter().all(|j| j.linear.is_finite() && j.angular.is_finite())
            && self.min_impulse <= self.max_impulse && self.min_impulse < f32::INFINITY && self.max_impulse > f32::NEG_INFINITY
    }

    /// Constrain one body against the inertial world, including a pure torque row.
    pub fn single(body: BodyId, jacobian: Jacobian, target: f32, limits: [f32; 2]) -> Self {
        Self { bodies: [body, body], mechanism: None, compliance: 0.0, jacobian: [jacobian, Jacobian::default()], target,
            position_target: None, joint_pose_mass: false, midpoint_axis: 0, pivot_start: false, min_impulse: limits[0], max_impulse: limits[1], impulse: 0.0, magnitude_axes: 1,
            impulse_dt: 0.0, warm_start_normal: false, clamped_extension: false, error: None, block: 0, penalty_scale: None, position_penalty_scale: None, position_cap: None, force: None, position_arm: None, position_span: None, warm: false, rigid: false,
            position_rail: false,
            disc: 0.0,
            tangent: 0,
            applied: false,
            logged: Logged::AsSolved,
            soft: 0.0,
        }
    }

    /// Constrain B's point velocity minus A's along a unit world axis. Offsets are measured from each centre of mass.
    pub fn point(bodies: [BodyId; 2], offsets: [Vec3; 2], axis: Vec3, target: f32, limits: [f32; 2]) -> Self {
        Self { bodies, mechanism: None, compliance: 0.0, jacobian: [Jacobian { linear: -axis, angular: offsets[0].cross(-axis) },
            Jacobian { linear: axis, angular: offsets[1].cross(axis) }], target, position_target: None, joint_pose_mass: false, midpoint_axis: 0, pivot_start: false,
            min_impulse: limits[0], max_impulse: limits[1], impulse: 0.0, impulse_dt: 0.0, warm_start_normal: false, clamped_extension: false, magnitude_axes: 1, error: None, block: 0, penalty_scale: None, position_penalty_scale: None, position_cap: None, force: None, position_arm: None, position_span: None, warm: false, rigid: false,
            position_rail: false,
            disc: 0.0,
            tangent: 0,
            applied: false,
            logged: Logged::AsSolved,
            soft: 0.0,
        }
    }

    /// Keep a full pivot together so the pose solve can account for the finite rotation of its arms.
    pub fn pivot(bodies: [BodyId; 2], offsets: [Vec3; 2]) -> [Self; 3] {
        let mut rows = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| Self::point(bodies, offsets, axis, 0.0, [f32::NEG_INFINITY, f32::INFINITY]));
        rows[0].pivot_start = true;
        rows
    }

    /// Use the measured joint mass and angular response in this bilateral row's pose block.
    pub fn use_joint_pose_mass(&mut self) { self.joint_pose_mass = true; }

    /// Three bilateral point rows authored at a common midpoint, in an orthonormal basis.
    /// Set all three pose targets before emitting the rows consecutively.
    pub fn use_midpoint_block(rows: &mut [Self; 3]) {
        for (row, axis) in rows.iter_mut().zip(1..=3) { row.midpoint_axis = axis; }
    }
}

/// Read-only state for a solver substep. Keep InstanceIds across frames and resolve them here.
pub struct Step<'a> {
    pub state: &'a State,
    pub dt: f32,
    pub frame_dt: f32,
    /// The world steps with the Next Generation solver: emit its rows (`Row::error`, `Row::block`, `Row::force`).
    pub next_generation: bool,
    schedule: Schedule,
    bodies: &'a Bodies,
    world_clock: &'a WorldClock,
    broad: &'a Broad,
    geometry_ready: OnceCell<()>,
    sole_source: bool,
    invalid_rotations: &'a RefCell<Vec<BodyId>>,
    distances: &'a RefCell<Vec<(usize, DistanceGeometry)>>,
}

impl<'a> Step<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(state: &'a State, bodies: &'a Bodies, broad: &'a Broad, world_clock: &'a WorldClock, distances: &'a RefCell<Vec<(usize, DistanceGeometry)>>,
        invalid_rotations: &'a RefCell<Vec<BodyId>>, schedule: Schedule, next_generation: bool) -> Self {
        Self { state, bodies, broad, world_clock, distances, invalid_rotations, schedule, frame_dt: schedule.frame_dt, dt: super::FINE_DT, geometry_ready: OnceCell::new(), sole_source: false, next_generation }
    }

    /// Associate an axial row with the two attachments used by its velocity derivative.
    pub fn distance_geometry(&self, row: usize, geometry: DistanceGeometry) {
        let mut distances = self.distances.borrow_mut();
        debug_assert!(distances.last().is_none_or(|(index, _)| *index < row));
        distances.push((row, geometry));
    }

    pub fn body(&self, part: InstanceId) -> Option<BodyId> { self.bodies.endpoint_body(part) }
    pub fn root(&self, id: BodyId) -> InstanceId { self.bodies.meta[id].root }
    pub fn cadence(&self, id: BodyId) -> Cadence { self.schedule.cadence(self.bodies.meta[id].clock()) }
    pub(super) fn fine_tick(&self) -> usize { self.schedule.first + self.schedule.slice }
    /// The body is in its first frame.
    pub(super) fn born(&self, id: BodyId) -> bool { self.bodies.meta[id].first }
    /// A body that moves, in its first frame. An anchored part is never prepared, so it keeps `first` for good.
    pub(super) fn born_mobile(&self, id: BodyId) -> bool { let m = &self.bodies.meta[id]; m.first && !m.anchored }
    /// The body has stepped in a mechanism before, this frame's or an earlier one (`Assembly::mechanism_seen`).
    pub(super) fn mechanism_seen(&self, id: BodyId) -> bool { self.bodies.meta[id].mechanism_seen }
    /// The frame starts off the 60 Hz world step's grid of fine ticks: a world at creation residue 1 to 3.
    pub(super) fn off_world_grid(&self) -> bool { !self.schedule.first.is_multiple_of(4) }
    pub(super) fn adaptive_translation(&self) -> bool { !self.world_clock.fixed.get() }

    /// Two complete numeric slices on this body's adaptive half-step grid.
    /// A callback or a birth-rate change between those slices keeps the ordinary step.
    pub(super) fn starts_translation_pair(&self, id: BodyId) -> bool {
        self.schedule.starts_translation_pair(self.bodies.meta[id].rate_change)
    }
    /// Endpoint cadence at a particular numeric slice of the current scheduler frame.
    pub fn cadence_at(&self, id: BodyId, slice: usize) -> Cadence {
        Schedule { slice, ..self.schedule }.cadence(self.bodies.meta[id].clock())
    }
    /// During nextgen_connections, the last physical solve width this body
    /// used in a mechanism. A newly admitted endpoint has no such solve.
    pub fn previous_mechanism_dt(&self, id: BodyId) -> Option<f32> {
        let width = self.bodies.meta[id].last_source_width;
        (width != 0).then_some(f32::from(width) / 240.0)
    }
    /// Read during row emission, after the current frame's mechanism rates have been selected.
    pub fn world_starts(&self) -> WorldStarts { self.world_clock.starts(self.bodies, self.schedule) }
    pub fn world_start(&self) -> bool { self.world_starts().contains(self.schedule.slice) }
    pub fn parts(&self, id: BodyId) -> &[InstanceId] { &self.bodies.parts[self.bodies.meta[id].parts.clone()] }
    /// Number of assembly members, including welded followers omitted from collision geometry.
    pub fn member_count(&self, id: BodyId) -> usize { self.bodies.meta[id].member_count() }
    pub fn awake_bodies(&self) -> impl Iterator<Item = BodyId> + '_ {
        self.bodies.awake.iter().copied().filter(|&id| self.awake(id))
    }
    /// Preserve the solved translation and publish the undefined orientation and velocities on this body.
    pub fn invalidate_rotation_at_writeback(&self, body: BodyId) {
        if self.bodies.live(body) && self.awake(body) { self.invalid_rotations.borrow_mut().push(body); }
    }

    /// Whether this body has a prospective contact in the last swept broadphase query before emission.
    pub fn has_contact_candidate(&self, id: BodyId) -> bool {
        self.bodies.pair_epoch != 0 && self.bodies.live(id) && self.bodies.meta[id].pair_epoch == self.bodies.pair_epoch
    }

    /// World-space angular impulse that produces a change in angular velocity for a mobile assembly.
    pub fn angular_impulse(&self, body: BodyId, delta_world_spin: Vec3) -> Vec3 {
        if self.bodies.live(body) && self.bodies.inv_mass[body] > 0.0 && delta_world_spin.is_finite() {
            self.bodies.angular_impulse(body, delta_world_spin)
        } else { Vec3::ZERO }
    }

    /// Angular impulse through the diagonal of the inertia in `frame`, products of inertia dropped.
    pub fn diagonal_angular_impulse(&self, body: BodyId, frame: Mat3, delta_world_spin: Vec3) -> Vec3 {
        if self.bodies.live(body) && self.bodies.inv_mass[body] > 0.0 && delta_world_spin.is_finite() {
            self.bodies.diagonal_angular_impulse(body, frame, delta_world_spin)
        } else { Vec3::ZERO }
    }

    pub fn centre(&self, id: BodyId) -> Vec3 { self.bodies.pos[id] }
    pub fn inverse_mass(&self, id: BodyId) -> f32 { self.bodies.inv_mass[id] }
    /// A LinearVelocity, AlignPosition or VectorForce acts on the body this step (NextGen mechanism walk).
    pub fn mover_driven(&self, id: BodyId) -> bool { self.bodies.live(id) && self.bodies.meta[id].mover_driven }
    /// The body's part masses summed in binary32 from its last member to its root, the order of Studio 0.749's
    /// Humanoid jump force (MEASURE-HUMANOID r6-assembly-mass-order: the five R6 leaves, then torso, then root
    /// give 12.600000381469727; root first gives 12.599998474121094).
    pub fn grouped_mass(&self, id: BodyId) -> f32 {
        self.bodies.part_mass[self.bodies.meta[id].parts.clone()].iter().rev().fold(0.0, |sum, m| sum + m.0)
    }
    /// World-space inverse inertia at the current orientation. Fixed and retired ends have no response.
    pub fn inverse_inertia(&self, id: BodyId) -> Mat3 {
        if self.bodies.live(id) && self.bodies.inv_mass[id] > 0.0 { self.bodies.inv_inertia[id] } else { Mat3::ZERO }
    }
    pub fn geometry_bounds(&self, id: BodyId) -> Option<(Vec3, Vec3)> {
        self.geometry_ready.get_or_init(|| self.broad.prepare_geometry(self.bodies));
        self.broad.geometry_bounds(self.bodies, id)
    }
    pub fn collider_bounds(&self, piece: &Collider) -> (Vec3, Vec3) { Broad::collider_bounds(piece) }
    pub(super) fn uncoupled(&self, body: BodyId) -> bool { self.sole_source && !self.has_contact_candidate(body) }
    pub fn upright_principal_axis(&self, id: BodyId) -> bool {
        let up = self.bodies.inv_inertia[id].y_axis;
        up.x == 0.0 && up.z == 0.0
    }

    /// Visit the collidable pieces whose current world bounds meet a box, excluding the
    /// owner's assembly and other WorldRoots. Multiple pieces can belong to the same part.
    pub fn visit_geometry(&self, owner: BodyId, lo: Vec3, hi: Vec3, visit: impl FnMut(&Collider)) {
        self.geometry_ready.get_or_init(|| self.broad.prepare_geometry(self.bodies));
        self.broad.visit_geometry(self.bodies, owner, lo, hi, visit);
    }

    pub(super) fn visit_floor_geometry(&self, owner: BodyId, lo: Vec3, hi: Vec3, visit: impl FnMut(&Collider)) {
        self.geometry_ready.get_or_init(|| self.broad.prepare_geometry(self.bodies));
        self.broad.visit_floor_geometry(self.bodies, owner, lo, hi, visit);
    }
    pub fn velocities(&self, id: BodyId) -> (Vec3, Vec3) { (self.bodies.velocity.linear[id], self.bodies.velocity.spin[id]) }

    fn drive_sample(&self, id: BodyId) -> Option<&DriveSample> {
        let tick = self.schedule.first.wrapping_add(self.schedule.slice);
        self.bodies.drive_samples.sample(id, self.root(id), tick)
    }

    /// Script impulse admitted to this assembly, with the duration of its first physical interval.
    pub fn incoming_impulse(&self, id: BodyId) -> Option<IncomingImpulse> {
        self.drive_sample(id).map(|s| IncomingImpulse { start_tick: s.tick, linear_delta: s.delta.0, angular_delta: s.delta.1, dt: s.stride as f32 / 240.0 })
    }

    /// Drive feedback excludes the incoming script impulse while retaining forces from preceding solver slices.
    pub fn drive_velocities(&self, id: BodyId) -> (Vec3, Vec3) {
        let (linear, spin) = self.velocities(id);
        self.drive_sample(id).map_or((linear, spin), |s| (linear - s.delta.0, spin - s.delta.1))
    }

    /// Limit the length of the accumulated impulses of the last two or three orthogonal rows.
    /// Pass the full emission buffer and its length before appending the rows. Their ordered body pair must be the same.
    pub fn limit_magnitude(&self, rows: &mut [Row], first: usize, max_impulse: f32) {
        let group = &mut rows[first..];
        assert!((2..=3).contains(&group.len()) && group.iter().all(|row| row.bodies == group[0].bodies && row.mechanism == group[0].mechanism && row.magnitude_axes == 1));
        assert!(max_impulse >= 0.0);
        if max_impulse.is_infinite() { return; }
        for row in &mut *group {
            row.min_impulse = -max_impulse;
            row.max_impulse = max_impulse;
            row.magnitude_axes = 0;
        }
        group[0].magnitude_axes = group.len() as u8;
    }

    /// True for a body participating in this step. An anchored endpoint can still have conveyor velocity.
    pub fn awake(&self, id: BodyId) -> bool { self.bodies.meta[id].prepared && !self.bodies.meta[id].held }
    pub(super) fn scheduled(&self, id: BodyId) -> bool { self.bodies.meta[id].prepared }

    pub fn part_pose(&self, part: InstanceId) -> Option<Pose> {
        self.bodies.endpoint_pose(part)
    }

    /// Prescribed point velocity and spin of a retained part represented by the inertial world.
    /// Ordinary bodies already include their kinematic velocity in the row Jacobian.
    pub fn fixed_endpoint_motion(&self, part: InstanceId, point: Vec3) -> Option<(Vec3, Vec3)> {
        let binding = self.bodies.endpoints.binding(part)?;
        (self.bodies.endpoints.world == Some(binding.body))
            .then(|| super::gravity::anchored_point_velocity(self.state, binding.root, point))
    }
}

pub trait Source {
    /// Called after queued ownership and sleep changes have reached the source.
    fn active(&self) -> bool;
    /// Called outside property hooks so sources can change inputs while borrowing their own registry.
    fn bodies_changed(&mut self, _step: &Step<'_>, _changes: &[BodyChange]) {}
    /// Retained parts whose ownership or authored frame changed since the preceding notification.
    fn endpoints_changed(&mut self, _step: &Step<'_>, _parts: &[InstanceId]) {}
    /// Once per frame, identify active constraint endpoints before their island cadence is selected.
    fn connections(&mut self, _step: &Step<'_>, _out: &mut Vec<Connection>) {}
    /// Append active connections and any faster stride required by a connected pair.
    /// Each request applies to that pair's mobile component for this frame.
    fn nextgen_connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>, _rates: &mut Vec<([BodyId; 2], usize)>) {
        self.connections(step, out);
    }
    /// Gather connections once. A source may also list the mature connections whose
    /// solved pose correction can promote the mobile component on this callback.
    fn nextgen_rate_inputs(&mut self, step: &Step<'_>, out: &mut Vec<Connection>,
        rates: &mut Vec<([BodyId; 2], usize)>, _corrections: &mut Vec<[BodyId; 2]>) {
        self.nextgen_connections(step, out, rates);
    }
    /// Gather both kinds of correction during the source's ordinary connection traversal.
    fn nextgen_motion_rate_inputs(&mut self, step: &Step<'_>, out: &mut Vec<Connection>,
        rates: &mut Vec<([BodyId; 2], usize)>, corrections: &mut CorrectionRateInputs) {
        self.nextgen_rate_inputs(step, out, rates, &mut corrections.linear);
    }
    /// A sensor can request another visit even when its first visit emitted no rows.
    fn continuous(&self) -> bool { false }
    fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>);
    /// Solved impulses in emission order, for warm starting and force readings.
    fn solved(&mut self, _rows: &[Row]) {}
    /// After the frame's last step, with its final poses, before `end_frame`.
    fn after_frame(&mut self, _step: &Step<'_>) {}
    /// Publish deferred effects after all body poses and velocities have been written for this frame.
    fn end_frame(&mut self, _state: &mut State) {}
    /// Riders linked to a floor across a gap in the most recent emission.
    fn supports(&self) -> &[(BodyId, BodyId)] { &[] }
    /// Next Generation: vertical speeds a source's force gives its bodies over this tick, written over the inertial
    /// velocity after gravity (the source's own row on that axis carries no impulse).
    fn support_speeds(&self) -> &[(BodyId, f32)] { &[] }
}

pub fn register(engine: &Engine, source: impl Source + 'static) {
    if let Some(scene) = &mut engine.state.borrow_mut().physics {
        scene.bodies.observed = true;
        scene.sources.list.push(Box::new(source));
    }
}

/// Retain the transform and inertial owner of a part referenced by an enabled constraint.
pub fn retain_endpoint(state: &mut State, part: InstanceId) {
    if let Some(scene) = &mut state.physics { scene.bodies.endpoints.retain(part); }
}

/// Retained endpoints that can inherit a write to this assembly root.
pub fn retained_parts_at_root(state: &State, root: InstanceId) -> &[InstanceId] {
    state.physics.as_ref().map_or(&[], |scene| scene.bodies.endpoints.at_root(root))
}

pub fn release_endpoint(state: &mut State, part: InstanceId) {
    if let Some(scene) = &mut state.physics { scene.bodies.endpoints.release(part); }
}

/// Wake a mechanism after a limit, control input or applied force changes.
pub fn wake(state: &mut State, part: InstanceId) {
    if let Some(scene) = &mut state.physics && let Some(id) = scene.bodies.endpoint_body(part) {
        scene.sleep_changed |= scene.sleep.wake(&mut scene.bodies, id, &mut scene.events);
    }
}

/// Retain the fine rate on a mobile endpoint after a measured mechanism edit.
/// The deadline belongs to the body so it survives removal of the connection.
pub fn hold_fine_after_edit(state: &mut State, part: InstanceId) {
    let Some(scene) = &mut state.physics else { return };
    let Some(id) = scene.bodies.endpoint_body(part) else { return };
    if !scene.bodies.live(id) || scene.bodies.inv_mass[id] == 0.0 { return; }
    let change = RateChange::hold_fine(scene.clock.next, scene.bodies.meta[id].rate_change);
    scene.sleep_changed |= scene.sleep.wake(&mut scene.bodies, id, &mut scene.events);
    scene.bodies.meta[id].rate_change = Some(change);
}

#[derive(Default)]
pub(super) struct Sources {
    pub world_clock: WorldClock,
    list: Vec<Box<dyn Source>>,
    initialized: usize,
    initial: Vec<BodyChange>,
    ends: Vec<usize>,
    pub rows: Vec<Row>,
    pub point_starts: Vec<usize>,
    pub connections: Vec<Connection>,
    pub requested_rates: Vec<([BodyId; 2], usize)>,
    pub correction_rates: super::rate::CorrectionRates,
    pub invalid_rotations: RefCell<Vec<BodyId>>,
    pub distances: RefCell<Vec<(usize, DistanceGeometry)>>,
    pub next_generation: bool,
    /// The sources' support speeds belong to the rows in `rows` (cleared with them).
    speeds_live: bool,
}

impl Sources {
    pub fn active_count(&self) -> usize { self.list.iter().filter(|s| s.active()).count() }

    pub fn only_source(&self) -> bool { self.list.iter().filter(|s| s.active()).take(2).count() == 1 }

    pub fn clear_rows(&mut self) {
        self.speeds_live = false;
        self.rows.clear();
        self.point_starts.clear();
        self.distances.get_mut().clear();
    }

    pub fn notify(&mut self, state: &State, bodies: &mut Bodies, broad: &Broad, schedule: Schedule) {
        if bodies.changes.iter().any(|e| matches!(e.kind, BodyChangeKind::Removed | BodyChangeKind::Changed)) {
            self.clear_rows();
        }
        let step = Step::new(state, bodies, broad, &self.world_clock, &self.distances, &self.invalid_rotations, schedule, self.next_generation);
        if !bodies.changes.is_empty() {
            for source in &mut self.list[..self.initialized] { source.bodies_changed(&step, &bodies.changes); }
        }
        if self.initialized < self.list.len() {
            self.initial.clear();
            for (body, assembly) in bodies.meta.iter().enumerate().filter(|(_, m)| !m.parts.is_empty()) {
                self.initial.push(BodyChange { body, root: assembly.root, kind: BodyChangeKind::Added });
            }
            for source in &mut self.list[self.initialized..] { source.bodies_changed(&step, &self.initial); }
            self.initialized = self.list.len();
        }
        if !bodies.endpoints.changed.is_empty() {
            for source in &mut self.list { source.endpoints_changed(&step, &bodies.endpoints.changed); }
        }
        bodies.changes.clear();
        bodies.endpoints.changed.clear();
    }

    pub fn pending(&self) -> bool { self.initialized < self.list.len() }
    pub fn connect(&mut self, state: &State, bodies: &Bodies, broad: &Broad, schedule: Schedule) {
        self.connections.clear();
        self.requested_rates.clear();
        self.correction_rates.inputs.linear.clear();
        self.correction_rates.inputs.angular.clear();
        self.correction_rates.inputs.birth_linear.clear();
        self.correction_rates.inputs.initially_fine.clear();
        self.correction_rates.inputs.awake.clear();
        self.correction_rates.inputs.springs.clear();
        self.correction_rates.inputs.rigid_ends.clear();
        self.correction_rates.inputs.row_ends.clear();
        self.correction_rates.inputs.slack_ends.clear();
        self.correction_rates.inputs.held.clear();
        self.correction_rates.inputs.stop_linear.clear();
        self.correction_rates.inputs.stop_angular.clear();
        let step = Step::new(state, bodies, broad, &self.world_clock, &self.distances, &self.invalid_rotations, schedule, self.next_generation);
        for source in &mut self.list {
            if !source.active() { continue; }
            if self.next_generation {
                source.nextgen_motion_rate_inputs(&step, &mut self.connections, &mut self.requested_rates, &mut self.correction_rates.inputs);
            } else {
                source.connections(&step, &mut self.connections);
            }
        }
    }
    pub fn emission_mask(&self, bodies: &Bodies, frame: Schedule) -> u8 {
        if self.list.iter().any(|source| source.active() && source.continuous()) { return 0b1111; }
        self.connections.iter().map(|edge| edge.bodies).chain(self.rows.iter().map(|row| row.bodies))
            .flatten().filter(|&id| bodies.live(id) && bodies.meta[id].prepared)
            .fold(0, |mask, id| mask | bodies.meta[id].clock().emission_mask(frame))
    }
    pub fn emit(&mut self, state: &State, bodies: &Bodies, broad: &Broad, schedule: Schedule) {
        self.clear_rows();
        self.ends.clear();
        let sole_source = self.only_source();
        let mut step = Step::new(state, bodies, broad, &self.world_clock, &self.distances, &self.invalid_rotations, schedule, self.next_generation);
        step.sole_source = sole_source;
        for source in &mut self.list {
            if source.active() { source.emit(&step, &mut self.rows); }
            self.ends.push(self.rows.len());
        }
        self.speeds_live = true;
    }

    pub fn solved(&mut self) {
        let mut start = 0;
        for (source, &end) in self.list.iter_mut().zip(&self.ends) {
            source.solved(&self.rows[start..end]);
            start = end;
        }
    }

    pub fn after_frame(&mut self, state: &State, bodies: &Bodies, broad: &Broad, schedule: Schedule) {
        if !self.list.iter().any(|source| source.active()) { return; }
        let step = Step::new(state, bodies, broad, &self.world_clock, &self.distances, &self.invalid_rotations, schedule, self.next_generation);
        for source in &mut self.list {
            if source.active() { source.after_frame(&step); }
        }
    }

    pub fn end_frame(&mut self, state: &mut State) {
        for source in &mut self.list { source.end_frame(state); }
    }

    /// Write each active source's support speeds over the inertial velocity of the bodies this tick steps.
    pub fn apply_support_speeds(&self, bodies: &mut Bodies, steps: impl Fn(&Bodies, BodyId) -> bool) {
        if !self.speeds_live { return; }
        for source in &self.list {
            if !source.active() { continue; }
            for &(body, speed) in source.support_speeds() {
                if bodies.live(body) && steps(bodies, body) { bodies.velocity.linear[body].y = speed; }
            }
        }
    }

    pub fn record_support(&self, bodies: &mut Bodies) {
        for source in &self.list {
            if source.active() {
                for &(rider, floor) in source.supports() {
                    if bodies.live(rider) && bodies.live(floor) && bodies.meta[rider].prepared && !bodies.meta[rider].held
                        && rider != floor && bodies.meta[rider].world == bodies.meta[floor].world {
                        bodies.meta[rider].support = Some(floor);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;
    use crate::{NameId, Options, RunContext, world::frame};

    #[test]
    fn mature_pivot_rate_uses_the_body_travel_after_gravity() {
        // PH9 pre-step velocities, gravity and the last coarse / first fine gap from
        // the paired native recordings. The width is the physical 1/60 s just solved.
        let cases = [
            (Vec3::new(0.0, -14.0, 12.0), 96.0, 0.590, 0.595),
            (Vec3::new(0.0, -13.2, 12.0), 96.0, 0.575, 0.580),
            (Vec3::new(8.0, -14.0, 12.0), 96.0, 0.450, 0.475),
            (Vec3::Z, 24.0, 0.150, 0.160),
            (18.0 * Vec3::Z, 24.0, 0.540, 0.560),
            (Vec3::new(6.0, 0.0, 1.0), 24.0, 0.100, 0.120),
            (Vec3::new(-6.0, 0.0, 1.0), 24.0, 0.100, 0.120),
        ];
        let dt = 1.0 / 60.0;
        for (velocity, gravity, coarse, fine) in cases {
            let travel = (velocity - Vec3::Y * (gravity * dt)) * dt;
            for (gap, promoted) in [(coarse, false), (fine, true)] {
                let correction = Vec3::X * (0.5 * (250.0 / 251.0) * gap);
                let ends = [correction, -correction].map(|c| correction_requests_fine_step(travel, c));
                assert_eq!(ends.contains(&true), promoted, "{velocity:?}, gap {gap}");
                if promoted && velocity.x != 0.0 {
                    assert_eq!(ends, [velocity.x < 0.0, velocity.x > 0.0]);
                }
            }
        }
    }

    #[derive(Default)]
    struct Observed {
        impulses: Vec3,
        published: Vec3,
        frames: usize,
    }

    struct OffsetDrive {
        part: InstanceId,
        cframe: NameId,
        dimensions: usize,
        speed: f32,
        observed: Rc<RefCell<Observed>>,
    }

    impl Source for OffsetDrive {
        fn active(&self) -> bool { true }

        fn connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>) {
            if let Some(body) = step.body(self.part) { out.push(Connection { owner: self.part, bodies: [body; 2] }); }
        }

        fn emit(&mut self, step: &Step<'_>, out: &mut Vec<Row>) {
            let body = step.body(self.part).unwrap();
            let cadence = step.cadence(body);
            if !cadence.first_slice { return; }
            assert_eq!(step.frame_dt, 1.0 / 60.0);
            let first = out.len();
            let offset = Vec3::new(1.0, 1.0, 0.0);
            for &axis in &[Vec3::X, Vec3::Y, Vec3::Z][..self.dimensions] {
                let jacobian = Jacobian { linear: axis, angular: offset.cross(axis) };
                let mut row = Row::single(body, jacobian, self.speed * axis.x, [-1.0, 1.0]);
                row.mechanism = Some(self.part);
                out.push(row);
            }
            step.limit_magnitude(out, first, 16.0 * cadence.dt);
        }

        fn solved(&mut self, rows: &[Row]) {
            let mut observed = self.observed.borrow_mut();
            for (i, row) in rows.iter().enumerate() { observed.impulses[i] = row.impulse; }
        }

        fn end_frame(&mut self, state: &mut State) {
            let mut observed = self.observed.borrow_mut();
            observed.published = frame::affine_of(state.dom.raw_get(self.part, self.cframe)).translation.into();
            observed.frames += 1;
        }
    }

    #[test]
    fn rigid_physics_offset_disk_and_sphere_publish_free_and_limited_impulses() {
        for (dimensions, speed) in [(2, 100.0), (3, 100.0), (2, 1.0), (3, 1.0), (2, 0.02), (3, 0.02)] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, ..Options::default() }).unwrap();
            let lua = mlua::Lua::new();
            crate::lua::start(&lua, &engine).unwrap();
            crate::world::tests::run(&lua, &engine, r#"
                workspace.Gravity = 0
                local p = Instance.new("Part")
                p.Name, p.Size, p.CanCollide = "Driven", Vector3.one * 2, false
                p.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
                p.Position, p.Parent = Vector3.zero, workspace
            "#);
            let part = engine.state.borrow().dom.find_child(engine.world().workspace, b"Driven").unwrap();
            // This projection covers one coarse physical interval on an already-live body.
            crate::scheduler::step(&lua, &engine, Some(1.0 / 60.0)).unwrap();
            let observed = Rc::new(RefCell::new(Observed::default()));
            register(&engine, OffsetDrive { part, cframe: engine.reflection.name_id("CFrame").unwrap(), dimensions, speed, observed: observed.clone() });
            crate::scheduler::step(&lua, &engine, Some(1.0 / 60.0)).unwrap();

            let sample = observed.borrow();
            let impulse = sample.impulses;
            let radius = 16.0 / 60.0;
            // The point's XY inverse effective mass is [[5,-3],[-3,5]] / 16.
            let free = Vec3::new(5.0, 3.0, 0.0) * speed;
            if free.length() <= radius {
                assert!(impulse.distance(free) < 1e-6, "{impulse:?}");
            } else {
                // Both 0.747 offset-cube-limits takes distinguish a bounded point
                // solve from normalizing the free impulse. With equal XY diagonals
                // the remaining point-speed error is normal to the impulse circle.
                let point_speed = Vec3::new(5.0 * impulse.x - 3.0 * impulse.y,
                    5.0 * impulse.y - 3.0 * impulse.x, 0.0) / 16.0;
                let remaining = Vec3::X * speed - point_speed;
                assert!((impulse.length() - radius).abs() < 1e-6);
                assert!(impulse.normalize().distance(remaining.normalize()) < 1e-6, "{impulse:?}");
                if speed == 1.0 {
                    // planeLate and vectorLate have the same measured one-start
                    // momentum change on their 8-unit mass at PH4.
                    let measured = Vec3::new(0.03329604, 0.001658812, 0.0) * 8.0;
                    assert!(impulse.distance(measured) < 0.00004, "{impulse:?}");
                }
            }
            assert!(sample.published.distance(impulse / (8.0 * 60.0)) < 1e-7);
            assert_eq!(sample.frames, 1);
        }
    }
}

#[cfg(test)]
mod support_tests {
    use super::*;
    use crate::{Engine, Options, lua, world::tests::run};

    #[test]
    fn humanoid_translation_pairs_respect_the_birth_deadline_and_callback_end() {
        let change = Some(RateChange { tick: 4, before: 1 });
        let starts = |first, count| (0..count).map(|slice|
            Schedule { first, count, slice, frame_dt: count as f32 / 240.0 }.starts_translation_pair(change)
        ).collect::<Vec<_>>();
        assert_eq!(starts(2, 4), [false, false, true, false]);
        assert_eq!(starts(3, 3), [false, true, false]);
        assert_eq!(starts(6, 3), [true, false, false]);
        assert_eq!(starts(9, 1), [false]);
    }

    struct Suspension {
        rider: InstanceId,
        links: Vec<(BodyId, BodyId)>,
    }

    impl Source for Suspension {
        fn active(&self) -> bool { true }

        fn connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>) {
            if let Some(body) = step.body(self.rider).filter(|&id| step.awake(id)) {
                out.push(Connection { owner: self.rider, bodies: [body; 2] });
            }
        }

        fn emit(&mut self, step: &Step<'_>, rows: &mut Vec<Row>) {
            self.links.clear();
            let Some(rider) = step.body(self.rider).filter(|&id| step.awake(id)) else { return };
            let pos = step.centre(rider);
            let mut floor = None;
            step.visit_geometry(rider, pos - Vec3::new(0.1, 3.1, 0.1), pos - Vec3::new(-0.1, 2.9, -0.1), |piece| {
                assert_ne!(piece.body, rider);
                if step.inverse_mass(piece.body) == 0.0 { floor = Some(piece.body); }
            });
            if let Some(floor) = floor {
                rows.push(Row::point([floor, rider], [Vec3::ZERO; 2], Vec3::Y, 0.0, [0.0, f32::INFINITY]));
                self.links.push((rider, floor));
            }
        }

        fn supports(&self) -> &[(BodyId, BodyId)] { &self.links }
    }

    #[test]
    fn rigid_physics_source_support_survives_reindex_and_wakes_across_a_gap() {
        let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Options::default() }).unwrap();
        let lua = mlua::Lua::new();
        lua::start(&lua, &engine).unwrap();
        run(&lua, &engine, r#"
            local floor = Instance.new("Part")
            floor.Name, floor.Size, floor.Position, floor.Anchored = "Support", Vector3.new(12, 1, 12), Vector3.new(0, -0.5, 0), true
            floor.Parent = workspace
            local rider = Instance.new("Part")
            rider.Name, rider.Size, rider.Position, rider.Parent = "Rider", Vector3.one, Vector3.new(0, 3, 0), workspace
        "#);
        let rider = engine.state.borrow().dom.find_child(engine.world().workspace, b"Rider").unwrap();
        register(&engine, Suspension { rider, links: Vec::with_capacity(1) });
        run(&lua, &engine, r#"
            local step = game:GetService("RunService").PostSimulation
            local rider, floor = workspace.Rider, workspace.Support
            for i = 1, 90 do step:Wait() end
            assert(workspace:GetNumAwakeParts() == 0 and math.abs(rider.Position.Y - 3) < 0.05, "rider did not sleep over the gap")
            local far = Instance.new("Part")
            far.Anchored, far.Position, far.Parent = true, Vector3.new(80, 80, 80), workspace
            step:Wait()
            assert(workspace:GetNumAwakeParts() == 0, "an unrelated part woke the rider")
            floor.Position += Vector3.new(30, 0, 0)
            for i = 1, 5 do step:Wait() end
            assert(rider.AssemblyLinearVelocity.Y < -1 and rider.Position.Y < 2.9, "support moved without waking the rider")
            rider.Position, rider.AssemblyLinearVelocity = Vector3.new(30, 3, 0), Vector3.zero
            for i = 1, 90 do step:Wait() end
            assert(workspace:GetNumAwakeParts() == 0, "rider did not sleep on the moved floor")
            floor:Destroy()
            for i = 1, 5 do step:Wait() end
            assert(rider.AssemblyLinearVelocity.Y < -1 and rider.Position.Y < 2.9, "support removed without waking the rider")
        "#);
    }
}

#[cfg(test)]
mod clock_tests {
    use super::{Clock, FineClock, RateChange, Schedule, SourceChange, WorldStarts};

    #[test]
    fn a_mature_rope_edit_preserves_the_first_deadline_and_coarse_phase() {
        // The mature slack rope in both Studio 0.747 residue pairs was enabled at PH9.
        for (first, mixed) in [(33, &[1, 1, 1, 4][..]), (35, &[1, 4][..])] {
            let birth = Some(RateChange { tick: 4, before: 1 });
            let mut change = RateChange::hold_fine(first, birth);
            for offset in [4, 20, 48] {
                change = RateChange::hold_fine(first + offset, Some(change));
            }
            let clock = Clock::new(4, Some(change));
            assert!((first..first + 60).all(|tick| clock.starting(tick) == Some(1)));
            let starts: Vec<_> = (first + 60..first + 64).filter_map(|tick| clock.starting(tick)).collect();
            assert_eq!(starts, mixed);
            let next = RateChange::hold_fine(first + 80, Some(change));
            assert_eq!(next.tick - change.tick, 80);
        }
    }

    #[test]
    fn stiff_spring_births_rejoin_the_frame_grid() {
        // Studio 0.749 stepping-stiff-spring, creation residues 0-3: the body is born at the world phase, frames start
        // there every four ticks, and each frame runs the steps that start in it.
        // (tick, width) of each start, then the widths each frame runs.
        type Birth = (&'static [(usize, usize)], &'static [&'static [usize]]);
        let expected: [Birth; 4] = [
            (&[(0, 1), (1, 1), (2, 2), (4, 4), (8, 4), (12, 4)], &[&[1, 1, 2], &[4], &[4], &[4]]),
            (&[(1, 1), (2, 2), (4, 2), (6, 2), (8, 4), (12, 4), (16, 4)], &[&[1, 2, 2], &[2, 4], &[4], &[4]]),
            (&[(2, 1), (3, 1), (4, 2), (6, 2), (8, 4), (12, 4), (16, 4)], &[&[1, 1, 2], &[2, 4], &[4], &[4]]),
            (&[(3, 1), (4, 2), (6, 2), (8, 4), (12, 4), (16, 4)], &[&[1, 2, 2], &[4], &[4], &[4]]),
        ];
        for (born, (starts, frames)) in expected.into_iter().enumerate() {
            let mut seen = Vec::new();
            for (k, &widths) in frames.iter().enumerate() {
                let first = born + 4 * k;
                let clock = super::spring_birth(born, first).unwrap_or(Clock::new(4, Some(super::spring_birth_change(born))));
                let frame: Vec<_> = (first..first + 4).filter_map(|tick| clock.starting(tick).map(|width| (tick, width))).collect();
                let intervals: Vec<_> = clock.intervals(first, 4).into_iter().flat_map(|(width, n)| std::iter::repeat_n(width, n)).collect();
                assert_eq!(frame.iter().map(|&(_, width)| width).collect::<Vec<_>>(), widths, "born {born} frame {first}");
                assert_eq!(intervals, widths, "born {born} frame {first} intervals");
                seen.extend(frame);
            }
            assert_eq!(seen, starts, "born {born}");
            // The hold ends on the four-tick grid, so the island needs no clock of its own after it.
            assert_eq!(super::spring_birth_change(born).tick & 3, 0);
            assert!(super::spring_birth(born, born + 4 * frames.len()).is_none());
        }
    }

    #[test]
    fn world_starts_include_each_islands_phase_and_rate_changes() {
        let clocks = [
            Clock::new(4, Some(RateChange { tick: 5, before: 1 })),
            Clock { stride: 4, rate_change: Some(RateChange { tick: 14, before: 2 }), source_change: Some(SourceChange::Rejoin(RateChange { tick: 10, before: 1 })) },
            Clock::new(2, Some(RateChange { tick: 19, before: 1 })),
            Clock::new(4, None),
        ];
        for first in 0..24 {
            for slices in [0, 1, 3, 4, 9, 24, 97] {
                for mask in 1..16 {
                    let mut starts = WorldStarts { first, ends: [0; 4], missing_first: 0 };
                    let active = clocks.iter().enumerate().filter(|(index, _)| mask & (1 << index) != 0).map(|(_, c)| c);
                    for &clock in active.clone() { starts.include(clock, slices); }
                    let expected: Vec<_> = (0..slices).filter(|slice| active.clone().any(|c| c.starting(first + slice).is_some())).collect();
                    assert_eq!(starts.iter().len(), expected.len());
                    assert!(starts.iter().eq(expected));
                    assert!(!starts.contains(slices));
                }
            }
        }
    }

    #[test]
    fn a_promoted_source_waits_for_the_previous_physical_start() {
        for first in 0..8 {
            for (previous, next) in [(4, 1), (4, 2), (2, 1)] {
                let target = Clock::new(next, None);
                let clock = Clock { source_change: Some(target.promote_after_start(first, previous)), ..target };
                let old_start = first.next_multiple_of(previous);
                for count in [0, 1, 2, 3, 4, 7, 8, 97] {
                    let schedule = Schedule { first, count, slice: 0, frame_dt: count as f32 / 240.0 };
                    let expected: Vec<_> = (0..count).filter_map(|slice| {
                        let tick = first + slice;
                        if tick == old_start { Some((slice, previous)) }
                        else if tick > old_start && tick % next == 0 { Some((slice, next)) }
                        else { None }
                    }).collect();
                    let intervals = clock.intervals(first, count).into_iter().flat_map(|(width, n)| std::iter::repeat_n(width, n));
                    assert!(intervals.eq(expected.iter().map(|&(_, width)| width)));
                    assert_eq!(schedule.cadence(clock).steps, expected.len());
                    let mask = expected.iter().fold(0, |bits, &(slice, _)| bits | (1 << ((first + slice) & 3)));
                    assert_eq!(clock.emission_mask(schedule), mask);
                    let mut starts = WorldStarts { first, ends: [0; 4], missing_first: 0 };
                    starts.include(clock, count);
                    assert!(starts.iter().eq(expected.iter().map(|&(slice, _)| slice)));
                    let half = Clock::new(2, None);
                    starts.include(half, count);
                    assert!(starts.iter().eq((0..count).filter(|slice| half.starting(first + slice).is_some()
                        || expected.iter().any(|&(s, _)| s == *slice))));
                }
            }
        }
    }

    #[test]
    fn mechanism_release_preserves_a_longer_write_hold_on_the_same_grid() {
        // A fine mechanism released just before the last half-step of a write
        // hold can take one fine, one half, then one coarse start in one callback.
        let held = Clock::new(4, Some(RateChange { tick: 8, before: 2 }));
        let clock = Clock { source_change: held.rejoin_after(5, 1), ..held };
        assert_eq!((5..9).filter_map(|t| clock.starting(t)).collect::<Vec<_>>(), [1, 2, 4]);
        for first in 0..15 {
            for count in [0, 1, 2, 4, 17] {
                let expected = (first..first + count).filter_map(|tick| clock.starting(tick)).collect::<Vec<_>>();
                let intervals = clock.intervals(first, count).into_iter().flat_map(|(width, n)| std::iter::repeat_n(width, n));
                assert!(intervals.eq(expected.iter().copied()));
                let schedule = Schedule { first, count, slice: 0, frame_dt: count as f32 / 240.0 };
                assert_eq!(schedule.cadence(clock).steps, expected.len());
                for tick in first..first + count {
                    if clock.starting(tick).is_some() { assert_ne!(clock.emission_mask(schedule) & (1 << (tick & 3)), 0); }
                }
            }
        }
    }

    #[test]
    fn one_world_interval_can_start_different_physical_steps() {
        for (residue, opportunities, spring, flight) in [
            (2, 4, vec![1, 1, 2], vec![1, 1, 4]),
            (1, 4, vec![1, 1, 1, 2], vec![1, 1, 1, 4]),
            (3, 3, vec![1, 2], vec![1, 4]),
        ] {
            let mut world = FineClock::new(Some(residue), None);
            let dgt = f64::from(residue) / 240.0;
            let frame = world.increment(opportunities as f64 / 240.0, false);
            let change = RateChange { tick: frame.first + FineClock::birth_prefix(Some(dgt), frame.first), before: 1 };
            let intervals = |stride| {
                let body = Clock::new(stride, Some(change));
                (frame.first..frame.first + frame.count).filter_map(|tick| body.starting(tick)).collect::<Vec<_>>()
            };
            assert_eq!(frame.count, opportunities);
            assert_eq!(intervals(1), vec![1; opportunities]);
            assert_eq!(intervals(2), spring);
            assert_eq!(intervals(4), flight);
        }
    }

    #[test]
    fn rigid_physics_fine_and_coarse_starts_share_one_gravity_wake_clock() {
        let clock = Clock::new(4, Some(RateChange { tick: 62, before: 2 }));
        let observed = |first| (0..4).filter_map(|slice| {
            let frame = Schedule { first, count: 4, slice, frame_dt: 1.0 / 60.0 };
            let cadence = frame.cadence(clock);
            if cadence.first_slice {
                assert_ne!(clock.emission_mask(frame) & (1 << ((first + slice) & 3)), 0);
                assert_eq!(clock.starting(first + slice), Some((cadence.dt * 240.0) as usize));
                Some((slice, cadence.dt, cadence.steps))
            } else { None }
        }).collect::<Vec<_>>();
        assert_eq!(observed(56), [(0, 1.0 / 120.0, 2), (2, 1.0 / 120.0, 2)]);
        assert_eq!(observed(60), [(0, 1.0 / 120.0, 2), (2, 1.0 / 60.0, 2)]);
        assert_eq!(observed(64), [(2, 1.0 / 60.0, 1)]);

        let torque = Clock::new(4, Some(RateChange { tick: 3, before: 1 }));
        assert_eq!(torque.intervals(0, 4), [(1, 3), (4, 1), (4, 0)]);
        assert_eq!(torque.intervals(4, 4), [(1, 0), (4, 1), (4, 0)]);
        assert_eq!((0..4).filter_map(|tick| torque.starting(tick)).collect::<Vec<_>>(), [1, 1, 1, 4]);
    }
}

use glam::Vec3;
use crate::InstanceId;
use super::{body::{Bodies, BodyId}, events::Events, island::Islands};

// Creator Hub, Physics / Sleep system. Angular thresholds measure rim speed in studs/s.
// Studio 0.747 sleep-speeds, a two-stud block on a frictionless plane: 0.32 stops, 0.329 keeps moving.
const LINEAR: f32 = 0.325;
const RIM: f32 = 0.42;
// Both 0.747 sleep-speeds takes stop a radius-0.5 ball at 0.5 rad/s. A radius-one ball at 0.3 stays awake.
const BALL_RIM: f32 = 0.25;
const ACCELERATION: f32 = 0.24;
// Both 0.747 sleep-speeds server takes stopped the slow boxes on frame 110 after the write on 80.
// Their PostSimulation clocks accumulated 124 fine ticks; the translating control ran on its own clock.
const CONTACT_QUIET_TIME: f32 = 124.0 / 240.0;
// The unsupported launch and resting hinge/rope controls slept after 32 nominal frames.
const FREE_QUIET_TIME: f32 = 127.0 / 240.0;
const NONE: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Support {
    first: BodyId,
    floor: BodyId,
    previous: BodyId,
    next: BodyId,
}

impl Support {
    const EMPTY: Self = Self { first: NONE, floor: NONE, previous: NONE, next: NONE };
}

#[derive(Default)]
pub(super) struct Sleep {
    group: Vec<BodyId>,
    head: Vec<BodyId>,
    next: Vec<BodyId>,
    supports: Vec<Support>,
    pub changed: Vec<BodyId>,
}

impl Sleep {
    pub fn reserve(&mut self, count: usize) {
        if self.group.len() < count {
            self.group.resize(count, NONE);
            self.head.resize(count, NONE);
            self.next.resize(count, NONE);
            self.supports.resize(count, Support::EMPTY);
            self.changed.reserve(count.saturating_sub(self.changed.len()));
        }
    }

    pub fn sleeping(&self, id: BodyId) -> bool { self.group[id] != NONE }

    /// A next-generation island can shed an individual assembly and keep solving its neighbors.
    pub fn sleep_assembly(&mut self, bodies: &mut Bodies, id: BodyId) {
        debug_assert!(!self.sleeping(id));
        self.group[id] = id;
        self.head[id] = id;
        self.next[id] = NONE;
        self.changed.push(id);
        self.attach_rider(bodies, id);
        bodies.notice(id, super::rows::BodyChangeKind::Slept);
    }

    pub fn moving_joint_neighbor(bodies: &Bodies, id: BodyId) -> bool {
        let m = &bodies.meta[id];
        // Creator Hub, Physics / Sleep system: an awake mechanical neighbor can wake a checking assembly.
        m.last_linear.length_squared() > 0.48 * 0.48 || m.last_spin.length_squared() * m.radius.powi(2) > 0.59 * 0.59
    }

    /// The sleeping body of `pair` that its awake partner strikes, if any, and whether the partner strikes it from above
    /// while already overlapping it ([`super::struck_sink`]). With `relative`, the striker closes at its speed relative
    /// to the sleeper's reported velocity and spin at the contact point.
    pub fn impacted_assembly(&self, bodies: &Bodies, pair: super::broad::Pair, dt: f32, updated: bool, relative: bool,
        gravity: Vec3) -> Option<(BodyId, bool)> {
        let a = &bodies.shapes[pair.0];
        let b = &bodies.shapes[pair.1];
        let (moving, resting, direction) = match (self.sleeping(a.body), self.sleeping(b.body)) {
            (false, true) => (a.body, b.body, 1.0),
            (true, false) => (b.body, a.body, -1.0),
            _ => return None,
        };
        let m = &bodies.meta[moving];
        let (v, w) = if updated { (bodies.velocity.linear[moving], bodies.velocity.spin[moving]) } else { (m.last_linear, m.last_spin) };
        // The 0.749 five-box stack sheds lower bodies while its top moves. A swept broadphase
        // pair alone would reactivate them. sleep/wake-touch wakes the resting target on impact.
        let bound = v.length() + w.length() * m.radius;
        if bound <= 1.0 { return None; }
        let mut manifold = super::collide::Manifold::default();
        if !super::collide::collide(&a.shape, &a.pose, &b.shape, &b.pose, bound * dt, &mut manifold) { return None; }
        let toward = manifold.normal * direction;
        let (rv, rw) = if relative { (bodies.velocity.linear[resting], bodies.velocity.spin[resting]) } else { (Vec3::ZERO, Vec3::ZERO) };
        let closing = |point: &super::collide::ContactPoint| {
            (v + w.cross(point.pos - bodies.pos[moving]) - rv - rw.cross(point.pos - bodies.pos[resting])).dot(toward)
        };
        let points = &manifold.points[..manifold.len as usize];
        let struck = points.iter().any(|point| {
            let closing = closing(point);
            closing > 1.0 && point.depth + closing * dt >= 0.0
        });
        if !struck { return None; }
        let from_above = super::struck_sink() && toward.dot(gravity.normalize_or_zero()) > 0.5
            && points.iter().any(|point| point.depth > 0.0 && closing(point) > 1.0);
        Some((resting, from_above))
    }

    pub fn wake(&mut self, bodies: &mut Bodies, id: BodyId, events: &mut Events) -> bool {
        let root = self.group[id];
        bodies.meta[id].quiet = 0.0;
        let mut woke = root != NONE;
        if woke { self.release(bodies, root, false, None, events); }
        while self.supports[id].first != NONE {
            let rider = self.supports[id].first;
            let group = self.group[rider];
            debug_assert_ne!(group, NONE);
            self.release(bodies, group, false, None, events);
            woke = true;
        }
        woke
    }

    pub fn release_unsupported(&mut self, bodies: &mut Bodies, broad: &mut super::broad::Broad,
        contacts: &super::contact::Contacts, gravity: Vec3, events: &mut Events) -> bool {
        if gravity == Vec3::ZERO || !broad.has_resting_shapes() { return false; }
        broad.wake.clear();
        let mut manifold = super::collide::Manifold::default();
        for (pair, cache) in &contacts.current {
            if cache.len == 0 { continue; }
            let a = &bodies.shapes[pair.0];
            let b = &bodies.shapes[pair.1];
            let along = cache.normal.dot(gravity);
            let (support, load) = if along < 0.0 { (a, b) } else if along > 0.0 { (b, a) } else { continue; };
            if !self.sleeping(load.body) || self.sleeping(support.body) || bodies.inv_mass[support.body] == 0.0
                || bodies.meta[support.body].held { continue; }
            if !super::collide::collide(&support.shape, &support.pose, &load.shape, &load.pose, 0.0, &mut manifold)
                || manifold.normal.dot(gravity) >= 0.0 {
                broad.wake.push(load.body);
            }
        }
        // Studio s06/stack5r10: S3 leaves a 0.01136-stud gap on PH45. Solve 955
        // advances S4 and S5 as one separated island, before contact returns in 956.
        let mut changed = false;
        let mut index = 0;
        while index < broad.wake.len() {
            let load = broad.wake[index];
            index += 1;
            if self.sleeping(load) && self.wake(bodies, load, events) {
                changed = true;
                broad.resting_loads(bodies, load, gravity);
            }
        }
        changed
    }

    pub fn recheck(&mut self, bodies: &mut Bodies, id: BodyId, events: &mut Events) -> bool {
        let group = self.group[id];
        if group == NONE { return false; }
        self.release(bodies, group, true, None, events);
        true
    }

    pub fn gravity_changed(&mut self, bodies: &mut Bodies, world: InstanceId, first: usize, events: &mut Events) -> bool {
        let mut changed = false;
        for root in 0..self.head.len() {
            if self.head[root] != NONE && bodies.meta[root].world == world {
                // A rebalanced support can stay asleep on this same step (Studio sleep-writes).
                // On an acknowledged 60 Hz clock, both roles took 30 half steps before the
                // last half step shared a frame with a coarse one. Ordinary-clock server takes
                // also used a finer wake grade. The role itself does not select it.
                let change = super::rows::RateChange { tick: first.saturating_add(62), before: 2 };
                self.release(bodies, root, true, Some(change), events);
                changed = true;
            }
        }
        changed
    }

    fn release(&mut self, bodies: &mut Bodies, root: BodyId, keep_quiet: bool, rate_change: Option<super::rows::RateChange>, events: &mut Events) {
        let mut current = self.head[root];
        self.head[root] = NONE;
        while current != NONE {
            self.detach_rider(current);
            self.group[current] = NONE;
            bodies.meta[current].woke_since_prepare = true;
            bodies.meta[current].recheck = keep_quiet;
            bodies.meta[current].rate_change = rate_change;
            if !keep_quiet { bodies.meta[current].quiet = 0.0; }
            bodies.meta[current].prepared = false;
            bodies.activate(current);
            events.woke(&bodies.parts[bodies.meta[current].parts.clone()]);
            self.changed.push(current);
            bodies.notice(current, super::rows::BodyChangeKind::Woke);
            current = self.next[current];
        }
    }

    /// Put every awake body of each quiet island to sleep. The Next Generation solver keeps its last velocity reading.
    pub fn put_quiet_islands_to_sleep(&mut self, bodies: &mut Bodies, islands: &mut Islands, keep_velocity: bool) -> bool {
        let mut changed = false;
        for &id in &bodies.awake {
            let root = islands.root(id);
            if islands.quiet[root] {
                self.group[id] = root;
                self.changed.push(id);
                self.next[id] = self.head[root];
                self.head[root] = id;
                self.attach_rider(bodies, id);
                if bodies.observed {
                    bodies.changes.push(super::rows::BodyChange { body: id, root: bodies.meta[id].root, kind: super::rows::BodyChangeKind::Slept });
                }
                if !keep_velocity {
                    bodies.velocity.linear[id] = Vec3::ZERO;
                    bodies.velocity.spin[id] = Vec3::ZERO;
                }
                changed = true;
            }
        }
        changed
    }

    fn attach_rider(&mut self, bodies: &Bodies, rider: BodyId) {
        let Some(floor) = bodies.meta[rider].support.filter(|&id| bodies.inv_mass[id] == 0.0) else { return };
        let first = self.supports[floor].first;
        if first != NONE { self.supports[first].previous = rider; }
        self.supports[rider].floor = floor;
        self.supports[rider].next = first;
        self.supports[floor].first = rider;
    }

    fn detach_rider(&mut self, rider: BodyId) {
        let link = self.supports[rider];
        if link.floor == NONE { return; }
        if link.previous == NONE { self.supports[link.floor].first = link.next; }
        else { self.supports[link.previous].next = link.next; }
        if link.next != NONE { self.supports[link.next].previous = link.previous; }
        self.supports[rider] = Support { first: link.first, ..Support::EMPTY };
    }

    pub fn finish(&mut self, bodies: &mut Bodies, islands: &mut Islands, dt: f32, gravity: Vec3) -> bool {
        for &id in &bodies.awake {
            let m = &mut bodies.meta[id];
            let (v, w) = (bodies.velocity.linear[id], bodies.velocity.spin[id]);
            let dv = (v - m.last_linear).length();
            let dw = (w - m.last_spin).length() * m.radius;
            // Studio 0.747 unsupported-drift, two client takes: 0.2 studs/s and 0.2 rad/s
            // stopped at frame 34 after release at frame 3, with either CanCollide value.
            let free_rest = gravity == Vec3::ZERO;
            let rim_limit = if matches!(m.flight_shape, super::FlightShape::Ball) { BALL_RIM } else { RIM };
            let balanced = !m.recheck || (bodies.pos[id] - m.start).length_squared() <= (LINEAR * dt).powi(2);
            let rest = balanced && !m.held && (m.contact || m.constrained || free_rest) && v.length_squared() < LINEAR * LINEAR
                && w.length() * m.radius < rim_limit && dv < ACCELERATION * dt && dw < ACCELERATION * dt;
            m.quiet = if rest { m.quiet + dt } else { 0.0 };
            let root = islands.root(id);
            let quiet_time = if m.contact { CONTACT_QUIET_TIME } else { FREE_QUIET_TIME };
            islands.quiet[root] &= m.quiet >= quiet_time;
        }
        self.put_quiet_islands_to_sleep(bodies, islands, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::gravity::Body;
    use glam::Mat3;

    #[test]
    fn nextgen_sleep_changes_one_assembly_and_preserves_its_motion_reading() {
        let world = InstanceId { index: 0, generation: 1 };
        let part = |index| InstanceId { index, generation: 1 };
        let mut bodies = Bodies::default();
        let mass = || Body { mass: 8.0, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(16.0 / 3.0)) };
        let lower = bodies.add(world, &[part(1), part(2)], mass(), false);
        let upper = bodies.add(world, &[part(3)], mass(), false);
        bodies.observed = true;
        bodies.velocity.linear[lower] = Vec3::Y * -0.6612;
        bodies.velocity.spin[lower] = Vec3::Z * 0.1;
        let mut sleep = Sleep::default();
        sleep.reserve(2);
        let capacity = sleep.changed.capacity();
        sleep.sleep_assembly(&mut bodies, lower);
        assert!(sleep.sleeping(lower));
        assert!(!sleep.sleeping(upper));
        assert_eq!(bodies.meta[lower].member_count(), 2);
        assert_eq!(bodies.velocity.linear[lower], Vec3::Y * -0.6612);
        assert_eq!(bodies.velocity.spin[lower], Vec3::Z * 0.1);
        assert_eq!(sleep.changed, [lower]);
        assert_eq!(sleep.changed.capacity(), capacity);
        assert!(matches!(bodies.changes.last(), Some(c) if c.body == lower && matches!(c.kind, super::super::rows::BodyChangeKind::Slept)));
    }
}

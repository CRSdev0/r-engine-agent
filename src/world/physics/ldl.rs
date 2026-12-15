//! Sparse LDLᵀ for the bilateral partition of each mechanism. Studio's published hybrid
//! solver finishes its PGS sweeps with a direct equality solve (Mizerski, GDC 2020).
use std::{cmp::Reverse, collections::{BTreeMap, BTreeSet, BinaryHeap}, sync::Arc};
use glam::{DVec3, Quat, Vec3};
use crate::InstanceId;
use super::{body::Velocities, solver::ExternalEquation};

const FIXED: usize = usize::MAX;
// The Jacobians and mass responses arrive as f32. Dampen the increment at
// their rounding scale to factor a redundant loop without changing its target.
const PIVOT_REGULARIZER: f64 = f32::EPSILON as f64;
type External = [(usize, ExternalEquation)];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Link {
    body: [usize; 2],
    root: InstanceId,
    owner: Option<InstanceId>,
    pose: bool,
    pivot: bool,
    joint_mass: bool,
}

#[derive(Default)]
pub(super) struct Direct {
    next: Vec<Link>,
    external: Vec<usize>,
    layouts: Vec<Layout>,
    active: usize,
    clock: u64,
    acquired: bool,
    rotation: Vec<Quat>,
    translation: Vec<DVec3>,
}

#[derive(Default)]
struct Layout {
    keys: Vec<Link>,
    groups: Vec<Group>,
    used: u64,
}

struct Group {
    handle: SymbolHandle,
    mechanism: Option<Box<Mechanism>>,
    members: Vec<usize>,
    // One row endpoint per mobile body. Its numerical slot is assigned by the worker.
    endpoints: Vec<(usize, usize)>,
}

// The component's ordering, numeric scratch and pin factor travel together.
// Only the coordinator thread touches the pool, before dispatch and after join.
#[derive(Default)]
pub(super) struct SymbolPool {
    roots: BTreeMap<InstanceId, Vec<usize>>,
    slots: Vec<SymbolSlot>,
    idle: Vec<usize>,
}

struct SymbolSlot {
    root: InstanceId,
    pattern: Arc<[Link]>,
    mechanism: Option<Box<Mechanism>>,
}

struct SymbolHandle {
    slot: usize,
    pattern: Arc<[Link]>,
}

impl SymbolPool {
    fn collect_idle(&mut self) {
        self.idle.clear();
        self.idle.extend(self.slots.iter().enumerate().filter(|(_, s)| Arc::strong_count(&s.pattern) == 1).map(|(i, _)| i));
    }

    fn register(&mut self, root: InstanceId, pattern: Vec<Link>) -> SymbolHandle {
        if let Some(slot) = self.roots.get(&root).and_then(|list| list.iter().copied().find(|&i|
            *self.slots[i].pattern == *pattern)) {
            return SymbolHandle { slot, pattern: self.slots[slot].pattern.clone() };
        }
        let mechanism = Some(Box::new(Mechanism::new(&pattern)));
        let pattern: Arc<[Link]> = Arc::from(pattern);
        let value = SymbolSlot { root, mechanism, pattern: pattern.clone() };
        let free = std::iter::from_fn(|| self.idle.pop()).find(|&i| Arc::strong_count(&self.slots[i].pattern) == 1);
        let slot = if let Some(slot) = free {
            let old = self.slots[slot].root;
            if let Some(owners) = self.roots.get_mut(&old) {
                owners.retain(|&i| i != slot);
                if owners.is_empty() { self.roots.remove(&old); }
            }
            self.slots[slot] = value;
            slot
        } else {
            self.slots.push(value);
            self.slots.len() - 1
        };
        self.roots.entry(root).or_default().push(slot);
        SymbolHandle { slot, pattern }
    }

    fn get(&mut self, handle: &SymbolHandle) -> &mut Option<Box<Mechanism>> {
        let slot = &mut self.slots[handle.slot];
        debug_assert!(Arc::ptr_eq(&slot.pattern, &handle.pattern));
        &mut slot.mechanism
    }
}

impl Direct {
    pub fn acquire(&mut self, pool: &mut SymbolPool, external: &External) {
        debug_assert!(!self.acquired);
        self.next.clear();
        self.external.clear();
        for (index, (source, eq)) in external.iter().enumerate() {
            if !eq.bilateral() { continue; }
            let [a, b] = eq.row.bodies;
            let pivot = eq.row.pivot_start && eq.row.position_target.is_some() && eq.row.jacobian[1].linear == Vec3::X
                && external.get(index + 1..index + 3).is_some_and(|tail| tail.iter().zip([(1, Vec3::Y), (2, Vec3::Z)])
                    .all(|((next, e), (offset, axis))| *next == *source + offset && e.row.mechanism == eq.row.mechanism
                        && e.bilateral() && e.row.bodies == [a, b] && e.row.jacobian[1].linear == axis && e.row.position_target.is_some()));
            self.next.push(Link { body: [if eq.mobile[0] { a } else { FIXED }, if eq.mobile[1] && a != b { b } else { FIXED }],
                root: eq.root, owner: eq.row.mechanism, pose: eq.row.position_target.is_some(), pivot, joint_mass: eq.needs_joint_pose_mass() });
            self.external.push(index);
        }
        if self.external.is_empty() { return; }
        // A 60 Hz mechanism skips three of the four fine slices. Remember the
        // layouts of the participating mechanisms so cadence alone never rebuilds a graph.
        if self.layouts.get(self.active).is_none_or(|layout| layout.keys != self.next) {
            self.active = self.layouts.iter().position(|layout| layout.keys == self.next).unwrap_or_else(|| self.rebuild(pool));
        }
        self.clock = self.clock.wrapping_add(1);
        let layout = &mut self.layouts[self.active];
        layout.used = self.clock;
        for group in &mut layout.groups {
            group.mechanism = pool.get(&group.handle).take();
            debug_assert!(group.mechanism.is_some());
        }
        self.acquired = true;
    }

    pub fn factor(&mut self, external: &mut External) {
        if !self.acquired { return; }
        for group in &mut self.layouts[self.active].groups {
            let mechanism = group.mechanism.as_deref_mut().expect("active mechanism");
            if mechanism.joint_mass {
                // Every row in this equality block sees the same pose inertia for a shared body.
                for &member in &group.members { external[self.external[member]].1.use_joint_pose_mass(); }
            }
            mechanism.velocity.factor::<false>(&group.members, &self.external, external);
            if let Some(pose) = &mut mechanism.pose { pose.factor::<true>(&group.members, &self.external, external); }
            if let Some(pivots) = &mut mechanism.pivots { pivots.prepare(&group.members, &self.external, external); }
        }
    }

    pub fn release(&mut self, pool: &mut SymbolPool) {
        if !self.acquired { return; }
        for group in &mut self.layouts[self.active].groups {
            *pool.get(&group.handle) = group.mechanism.take();
        }
        self.acquired = false;
    }

    fn rebuild(&mut self, pool: &mut SymbolPool) -> usize {
        // Four numeric slices can present at most four stable sets of active rows each frame.
        let slot = if self.layouts.len() < 4 {
            self.layouts.push(Layout::default());
            self.layouts.len() - 1
        } else {
            self.layouts.iter().enumerate().min_by_key(|(_, layout)| layout.used).unwrap().0
        };
        let layout = &mut self.layouts[slot];
        layout.groups.clear();
        pool.collect_idle();
        std::mem::swap(&mut layout.keys, &mut self.next);
        let keys = &layout.keys;
        // An immovable support cannot transfer impulses between its separate mechanisms.
        let count = keys.iter().flat_map(|key| key.body).filter(|&b| b != FIXED).max().map_or(0, |b| b + 1);
        let mut parents: Vec<_> = (0..count).collect();
        fn root(parents: &mut [usize], mut i: usize) -> usize {
            while parents[i] != i { parents[i] = parents[parents[i]]; i = parents[i]; }
            i
        }
        for link in keys {
            let [a, b] = link.body;
            if a != FIXED && b != FIXED {
                let i = root(&mut parents, a);
                let j = root(&mut parents, b);
                parents[i.max(j)] = i.min(j);
            }
        }
        let mut connected = BTreeMap::<usize, Vec<usize>>::new();
        for (index, link) in keys.iter().enumerate() {
            let body = link.body[0].min(link.body[1]);
            if body != FIXED { connected.entry(root(&mut parents, body)).or_default().push(index); }
        }
        for (_, mut members) in connected {
            // Number the endpoints by first occurrence in stable owner/row order.
            // Worker-local remaps and swaps in an unrelated source leave the factors reusable.
            members.sort_unstable_by_key(|&i| (keys[i].owner, i));
            let mut numbers = BTreeMap::new();
            let mut endpoints = Vec::new();
            let mut pattern = Vec::with_capacity(members.len());
            for &i in &members {
                let mut key = keys[i];
                for (side, b) in key.body.iter_mut().enumerate() {
                    if *b == FIXED { continue; }
                    let global = *b;
                    *b = *numbers.entry(global).or_insert_with(|| {
                        let number = endpoints.len();
                        endpoints.push((i, side));
                        number
                    });
                }
                pattern.push(key);
            }
            let id = pattern.iter().map(|key| key.root).min().expect("nonempty mechanism");
            let handle = pool.register(id, pattern);
            layout.groups.push(Group { handle, mechanism: None, members, endpoints });
        }
        slot
    }

    pub fn solve(&mut self, external: &mut External, velocity: &mut Velocities, pose: bool) {
        if !self.acquired { return; }
        for group in &mut self.layouts[self.active].groups {
            let m = group.mechanism.as_deref_mut().expect("active mechanism");
            if !pose || m.shared_pose { m.velocity.solve(external, velocity, pose); }
            else if let Some(factor) = &mut m.pose { factor.solve(external, velocity, true); }
        }
    }

    pub fn finish_pose(&mut self, external: &External, velocity: &Velocities, correction: &mut Velocities) {
        if !self.acquired { return; }
        for group in &mut self.layouts[self.active].groups {
            let mechanism = group.mechanism.as_deref_mut().expect("active mechanism");
            let Some(pivots) = &mut mechanism.pivots else { continue };
            let dt = external[pivots.factor.external[0]].1.dt;
            self.rotation.resize(velocity.linear.len(), Quat::IDENTITY);
            self.translation.resize(velocity.linear.len(), DVec3::ZERO);
            let bodies = group.endpoints.iter().map(|&(row, side)| external[self.external[row]].1.row.bodies[side]);
            for b in bodies.clone() {
                self.rotation[b] = Quat::from_scaled_axis((velocity.spin[b] + correction.spin[b]) * dt);
                self.translation[b] = DVec3::ZERO;
            }
            pivots.project(external, velocity, correction, &self.rotation, &mut self.translation, dt);
            for b in bodies { correction.linear[b] += self.translation[b].as_vec3(); }
        }
    }
}

struct Mechanism {
    velocity: Factor,
    shared_pose: bool,
    joint_mass: bool,
    pose: Option<Factor>,
    pivots: Option<Pivots>,
}

impl Mechanism {
    fn new(keys: &[Link]) -> Self {
        let velocity = Factor::symbolic(keys, (0..keys.len()).collect());
        let poses = keys.iter().filter(|key| key.pose).count();
        let joint_mass = keys.iter().any(|key| key.joint_mass);
        let shared_pose = poses == keys.len() && !joint_mass;
        let pose = (poses != 0 && !shared_pose).then(|| Factor::symbolic(keys, (0..keys.len()).filter(|&i| keys[i].pose).collect()));
        let pins: Vec<_> = (0..keys.len()).filter(|&i| keys[i].pivot).collect();
        let pivots = (!pins.is_empty()).then(|| Pivots::new(keys, pins));
        Self { velocity, shared_pose, joint_mass, pose, pivots }
    }
}

struct Entry {
    row: usize,
    ends: u8,
}

// Each column of L stores only its strict lower triangle. "previous" gives the
// earlier columns that contribute to it and the location of their shared entry.
#[derive(Default)]
struct Factor {
    order: Vec<usize>,
    external: Vec<usize>,
    original: Vec<Entry>,
    original_start: Vec<usize>,
    lower: Vec<usize>,
    start: Vec<usize>,
    previous: Vec<(usize, usize)>,
    previous_start: Vec<usize>,
    value: Vec<f64>,
    diagonal: Vec<f64>,
    inverse: Vec<f64>,
    compliance: Vec<f64>,
    work: Vec<f64>,
}

fn shared_ends(a: Link, b: Link) -> u8 {
    let mut mask = 0;
    for (i, body) in a.body.into_iter().enumerate() {
        if body == FIXED { continue; }
        for (j, other) in b.body.into_iter().enumerate() {
            if body == other { mask |= 1 << (2 * i + j); }
        }
    }
    mask
}

impl Factor {
    fn symbolic(keys: &[Link], selected: Vec<usize>) -> Self {
        let n = selected.len();
        let mut incident = BTreeMap::<usize, Vec<usize>>::new();
        let mut graph = vec![BTreeSet::new(); n];
        for (row, &id) in selected.iter().enumerate() {
            for body in keys[id].body.into_iter().filter(|&b| b != FIXED) {
                let others = incident.entry(body).or_default();
                for &other in others.iter() {
                    graph[row].insert(other);
                    graph[other].insert(row);
                }
                others.push(row);
            }
        }
        // Minimum-degree elimination keeps a chain narrow and handles branches and closed loops.
        // Record fill here so numeric factorization can traverse contiguous arrays every substep.
        let mut queue: BinaryHeap<_> = (0..n).map(|i| Reverse((graph[i].len(), i))).collect();
        let mut rank = vec![usize::MAX; n];
        let mut order = Vec::with_capacity(n);
        let mut columns = Vec::with_capacity(n);
        while let Some(Reverse((degree, i))) = queue.pop() {
            if rank[i] != usize::MAX || graph[i].len() != degree { continue; }
            rank[i] = order.len();
            order.push(selected[i]);
            let adjacent: Vec<_> = std::mem::take(&mut graph[i]).into_iter().collect();
            for &j in &adjacent {
                graph[j].remove(&i);
                graph[j].extend(adjacent.iter().copied().filter(|&k| k != j));
                queue.push(Reverse((graph[j].len(), j)));
            }
            columns.push(adjacent);
        }
        let mut f = Self { order, external: vec![0; n], work: vec![0.0; n], diagonal: vec![0.0; n],
            inverse: vec![0.0; n], compliance: vec![0.0; n], ..Self::default() };
        let mut previous = vec![Vec::new(); n];
        for (k, column) in columns.iter_mut().enumerate() {
            column.iter_mut().for_each(|i| *i = rank[*i]);
            column.sort_unstable();
            f.start.push(f.lower.len());
            f.original_start.push(f.original.len());
            for &i in std::iter::once(&k).chain(column.iter()) {
                let ends = shared_ends(keys[f.order[i]], keys[f.order[k]]);
                if ends != 0 { f.original.push(Entry { row: i, ends }); }
                if i != k {
                    previous[i].push((k, f.lower.len()));
                    f.lower.push(i);
                }
            }
        }
        f.start.push(f.lower.len());
        f.original_start.push(f.original.len());
        for row in previous {
            f.previous_start.push(f.previous.len());
            f.previous.extend(row);
        }
        f.previous_start.push(f.previous.len());
        f.value.resize(f.lower.len(), 0.0);
        f
    }

    fn bind(&mut self, members: &[usize], slots: &[usize]) {
        for (out, &member) in self.external.iter_mut().zip(&self.order) { *out = slots[members[member]]; }
    }

    fn factor<const POSE: bool>(&mut self, members: &[usize], slots: &[usize], equations: &External) {
        self.bind(members, slots);
        self.numeric(equations, coupling::<POSE>, |eq| f64::from(if POSE { eq.pose_softness() } else { eq.softness }), PIVOT_REGULARIZER);
    }

    fn numeric(&mut self, equations: &External, entry_value: impl Fn(&ExternalEquation, &ExternalEquation, u8) -> f64,
        softness: impl Fn(&ExternalEquation) -> f64, regularizer: f64) {
        for k in 0..self.order.len() {
            let eq = &equations[self.external[k]].1;
            let range = self.start[k]..self.start[k + 1];
            for &i in &self.lower[range.clone()] { self.work[i] = 0.0; }
            for entry in &self.original[self.original_start[k]..self.original_start[k + 1]] {
                self.work[entry.row] = entry_value(&equations[self.external[entry.row]].1, eq, entry.ends);
            }
            let original = self.work[k];
            // External softness is dimensionless compliance times inverse effective mass.
            // Only this physical term acts against the already applied impulse.
            self.compliance[k] = softness(eq);
            let mut d = original + self.compliance[k] + regularizer * original;
            for &(j, at) in &self.previous[self.previous_start[k]..self.previous_start[k + 1]] {
                let l = self.value[at];
                let ld = l * self.diagonal[j];
                d -= l * ld;
                let end = self.start[j + 1];
                for (&i, &v) in self.lower[at + 1..end].iter().zip(&self.value[at + 1..end]) { self.work[i] -= v * ld; }
            }
            // A row on an axis with zero mass response contributes no impulse.
            let inverse = if d > 0.0 { d.recip() } else { 0.0 };
            self.diagonal[k] = if inverse == 0.0 { 0.0 } else { d };
            self.inverse[k] = inverse;
            for (&i, value) in self.lower[range.clone()].iter().zip(&mut self.value[range]) { *value = self.work[i] * inverse; }
        }
    }

    fn solve(&mut self, equations: &mut External, velocity: &mut Velocities, pose: bool) {
        let mut any_residual = false;
        for ((&slot, rhs), &compliance) in self.external.iter().zip(&mut self.work).zip(&self.compliance) {
            let eq = &equations[slot].1;
            let (target, accumulated) = if pose { (eq.row.position_target.unwrap_or_default(), eq.position_impulse) }
                else { (eq.row.target, eq.row.impulse) };
            *rhs = f64::from(target) - f64::from(eq.speed(velocity)) - compliance * f64::from(accumulated);
            any_residual |= *rhs != 0.0;
        }
        if !any_residual { return; }
        substitute(&self.start, &self.lower, &self.value, &self.inverse, &mut self.work);
        // Keep the earlier projected solution if any updated impulse would
        // overflow its f32 accumulator.
        if self.external.iter().zip(&self.work).any(|(&slot, &delta)| {
            let eq = &equations[slot].1;
            let previous = if pose { eq.position_impulse } else { eq.row.impulse };
            !(previous + delta as f32).is_finite()
        }) { return; }
        for k in (0..self.work.len()).rev() {
            let eq = &mut equations[self.external[k]].1;
            let delta = self.work[k] as f32;
            if pose {
                eq.apply_pose(delta, velocity);
                eq.position_impulse += delta;
            } else {
                eq.apply(delta, velocity);
                eq.row.impulse += delta;
            }
        }
    }
}

fn substitute<T>(start: &[usize], lower: &[usize], value: &[f64], inverse: &[f64], rhs: &mut [T])
where T: Copy + std::ops::SubAssign + std::ops::Mul<f64, Output = T> {
    for k in 0..rhs.len() {
        let y = rhs[k];
        let range = start[k]..start[k + 1];
        for (&i, &v) in lower[range.clone()].iter().zip(&value[range]) { rhs[i] -= y * v; }
        rhs[k] = y * inverse[k];
    }
    for k in (0..rhs.len()).rev() {
        let range = start[k]..start[k + 1];
        let mut x = rhs[k];
        for (&i, &v) in lower[range.clone()].iter().zip(&value[range]) { x -= rhs[i] * v; }
        rhs[k] = x;
    }
}

// A tangent constraint gives the first-order motion of a pin. After the angular
// solution, the rotated lever arms give its exact chord. Project the remaining
// error onto the centre translations, conserving their mass-weighted sum.
// All three coordinates use the same scalar incidence matrix and its factors do
// not change with orientation. Redundant edges in a closed loop share the error.
struct Pivots {
    factor: Factor,
    weights: Vec<[f32; 2]>,
    rhs: Vec<DVec3>,
}

impl Pivots {
    fn new(keys: &[Link], pins: Vec<usize>) -> Self {
        let count = pins.len();
        Self { factor: Factor::symbolic(keys, pins), weights: vec![[f32::NAN; 2]; count], rhs: vec![DVec3::ZERO; count] }
    }

    fn prepare(&mut self, members: &[usize], slots: &[usize], equations: &External) {
        self.factor.bind(members, slots);
        let mut changed = false;
        for (old, &slot) in self.weights.iter_mut().zip(&self.factor.external) {
            let weights = [0, 1].map(|end| equations[slot].1.pose_response(end).linear.x);
            changed |= *old != weights;
            *old = weights;
        }
        if changed {
            self.factor.numeric(equations, |_, b, ends| {
                let [a, b] = [0, 1].map(|end| f64::from(b.pose_response(end).linear.x));
                match ends {
                    1 => -a, 2 => -b, 4 => a, 8 => b, 9 => -a + b, 6 => a - b,
                    _ => unreachable!("a point pair has at most two shared bodies"),
                }
            }, |_| 0.0, f64::EPSILON.sqrt());
        }
    }

    fn project(&mut self, equations: &External, velocity: &Velocities, correction: &Velocities,
        rotation: &[Quat], translation: &mut [DVec3], dt: f32) {
        for (&slot, rhs) in self.factor.external.iter().zip(&mut self.rhs) {
            let pin = [&equations[slot].1, &equations[slot + 1].1, &equations[slot + 2].1];
            let [x, y, z] = pin.map(|eq| &eq.row);
            let speed = |side: usize| {
                if !equations[slot].1.mobile[side] { return Vec3::ZERO; }
                // r × Y, r × Z and r × X carry r.x, r.y and r.z respectively.
                let lever = Vec3::new(y.jacobian[side].angular.z, z.jacobian[side].angular.x, x.jacobian[side].angular.y);
                let r = if side == 0 { -lever } else { lever };
                let b = x.bodies[side];
                velocity.linear[b] + correction.linear[b] + (rotation[b] * r - r) / dt
            };
            let target = Vec3::from_array(pin.map(|eq| {
                let pose_softness = eq.pose_softness();
                let loss = if pose_softness == eq.softness { eq.softness * (eq.row.impulse + eq.position_impulse) }
                    else { eq.softness * eq.row.impulse + pose_softness * eq.position_impulse };
                eq.row.target + eq.row.position_target.unwrap_or_default() - loss
            }));
            *rhs = (target - (speed(1) - speed(0))).as_dvec3();
        }
        let f = &self.factor;
        substitute(&f.start, &f.lower, &f.value, &f.inverse, &mut self.rhs);
        for ((&slot, &delta), weights) in f.external.iter().zip(&self.rhs).zip(&self.weights) {
            let bodies = equations[slot].1.row.bodies;
            for side in 0..2 {
                if weights[side] != 0.0 { translation[bodies[side]] += delta * f64::from(weights[side]); }
            }
        }
    }
}

#[inline]
fn coupling<const POSE: bool>(a: &ExternalEquation, b: &ExternalEquation, ends: u8) -> f64 {
    let dot = |i: usize, j: usize| {
        let axis = &a.row.jacobian[i];
        let response = if POSE { b.pose_response(j) } else { b.response[j] };
        f64::from(axis.linear.dot(response.linear) + axis.angular.dot(response.angular))
    };
    match ends {
        1 => dot(0, 0), 2 => dot(0, 1), 4 => dot(1, 0), 8 => dot(1, 1),
        9 => dot(0, 0) + dot(1, 1), 6 => dot(0, 1) + dot(1, 0),
        _ => unreachable!("a shared dynamic body belongs to one side of each row"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InstanceId, world::{gravity::Body, physics::{body::Bodies, rows::Row}}};
    use glam::{Mat3, Vec3};

    fn prepare(direct: &mut Direct, pool: &mut SymbolPool, rows: &mut External) {
        direct.release(pool);
        direct.acquire(pool, rows);
        direct.factor(rows);
    }

    fn ordering(direct: &Direct, group: usize) -> *const usize {
        direct.layouts[direct.active].groups[group].mechanism.as_deref().unwrap().velocity.order.as_ptr()
    }

    #[test]
    fn articulated_ldl_reuses_symbols_across_cadence_and_endpoint_remaps() {
        let id = |index| InstanceId { index, generation: 1 };
        let mut bodies = Bodies::default();
        for i in 0..5 {
            bodies.add(id(10), &[id(i + 1)], Body { mass: 2.0, centre: Vec3::ZERO, inertia: Mat3::IDENTITY }, i == 0);
        }
        let equation = |owner, pair| {
            let mut row = Row::point(pair, [Vec3::ZERO; 2], Vec3::X, 2.0, [f32::NEG_INFINITY, f32::INFINITY]);
            row.mechanism = Some(id(owner));
            ExternalEquation::new(row, &bodies, 1.0 / 60.0)
        };
        let mut rows = vec![(0, equation(20, [0, 1])), (1, equation(21, [1, 2])), (2, equation(22, [0, 3]))];
        let mut direct = Direct::default();
        let mut pool = SymbolPool::default();
        prepare(&mut direct, &mut pool, &mut rows);
        let slow = ordering(&direct, 0);
        let fast = ordering(&direct, 1);
        for _ in 0..12 {
            prepare(&mut direct, &mut pool, &mut rows[2..]);
            prepare(&mut direct, &mut pool, &mut rows);
        }
        assert_eq!(direct.layouts.len(), 2);
        assert_eq!(pool.slots.len(), 2);
        rows.swap(0, 1);
        rows[0].1.row.bodies[1] = 4;
        direct.release(&mut pool);
        let mut worker = Direct::default();
        prepare(&mut worker, &mut pool, &mut rows);
        assert_eq!(pool.slots.len(), 2);
        assert_eq!(ordering(&worker, 0), slow);
        assert_eq!(ordering(&worker, 1), fast);
        worker.release(&mut pool);
        prepare(&mut direct, &mut pool, &mut rows);
        assert_eq!(ordering(&direct, 0), slow);
    }

    #[test]
    fn articulated_pose_mass_shares_linear_correction_across_coupled_rows() {
        let world = InstanceId { index: 0, generation: 1 };
        let mut bodies = Bodies::default();
        let masses = [1.0, 3.0, 8.0];
        for (i, &mass) in masses.iter().enumerate() {
            let part = InstanceId { index: i as u32 + 1, generation: 1 };
            bodies.add(world, &[part], Body { mass, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(mass / 6.0)) }, false);
        }
        bodies.velocity.linear[2] = Vec3::X * 8.0;
        let mut rows = Vec::new();
        for (pair, target) in [([0, 1], 2.0), ([1, 2], 1.0)] {
            for mut row in Row::pivot(pair, [Vec3::ZERO; 2]) {
                row.position_target = Some(target * row.jacobian[1].linear.x);
                if pair == [0, 1] { row.use_joint_pose_mass(); }
                rows.push((rows.len(), ExternalEquation::new(row, &bodies, 1.0 / 240.0)));
            }
        }
        let mut direct = Direct::default();
        let mut pool = SymbolPool::default();
        prepare(&mut direct, &mut pool, &mut rows);
        direct.solve(&mut rows, &mut bodies.velocity, false);
        direct.solve(&mut rows, &mut bodies.correction, true);
        direct.finish_pose(&rows, &bodies.velocity, &mut bodies.correction);
        let total: f32 = masses.iter().map(|m| m.powf(0.3)).sum();
        let first = -(2.0 * masses[1].powf(0.3) + 3.0 * masses[2].powf(0.3)) / total;
        for (i, delta) in [0.0, 2.0, 3.0].into_iter().enumerate() {
            assert!((bodies.velocity.linear[i].x - 64.0 / 12.0).abs() < 0.00001);
            assert!((bodies.correction.linear[i].x - (first + delta)).abs() < 0.00001);
            assert_eq!(bodies.correction.spin[i], Vec3::ZERO);
        }
    }

    #[test]
    fn articulated_ldl_respects_compliance_and_independent_warm_impulses() {
        let world = InstanceId { index: 0, generation: 1 };
        let mut bodies = Bodies::default();
        for i in 0..2 {
            let part = InstanceId { index: i + 1, generation: 1 };
            bodies.add(world, &[part], Body { mass: 2.0, centre: Vec3::ZERO, inertia: Mat3::IDENTITY }, i == 0);
        }
        let dt = 1.0 / 60.0;
        let mut rows: Vec<_> = Row::pivot([0, 1], [Vec3::ZERO; 2]).into_iter().enumerate().map(|(i, mut row)| {
            row.compliance = 1.0;
            row.target = if i == 1 { 3.0 } else { 0.0 };
            row.position_target = Some(if i == 1 { -2.0 } else { 0.0 });
            (i, ExternalEquation::new(row, &bodies, dt))
        }).collect();
        let mut direct = Direct::default();
        let mut pool = SymbolPool::default();
        prepare(&mut direct, &mut pool, &mut rows);
        for _ in 0..2 {
            direct.solve(&mut rows, &mut bodies.velocity, false);
            direct.solve(&mut rows, &mut bodies.correction, true);
        }
        direct.finish_pose(&rows, &bodies.velocity, &mut bodies.correction);
        assert!((bodies.velocity.linear[1].y - 1.5).abs() < 0.000002);
        assert!((bodies.correction.linear[1].y + 1.0).abs() < 0.000002);
        assert!((rows[1].1.row.impulse - 3.0).abs() < 0.000002);
        assert!((rows[1].1.position_impulse + 2.0).abs() < 0.000002);
        direct.release(&mut pool);
        let mut row = rows[1].1.row;
        row.position_target = Some(f32::NAN);
        let mut kinetic_only = [(0, ExternalEquation::new(row, &bodies, dt))];
        assert!(kinetic_only[0].1.row.position_target.is_none());
        prepare(&mut direct, &mut pool, &mut kinetic_only);
        direct.solve(&mut kinetic_only, &mut bodies.correction, true);
        assert!((bodies.correction.linear[1].y + 1.0).abs() < 0.000002);
    }

    #[test]
    fn articulated_offset_pivots_follow_the_chord_of_a_finite_rotation() {
        let world = InstanceId { index: 0, generation: 1 };
        let mut bodies = Bodies::default();
        let dt = 1.0 / 60.0;
        for i in 0..4 {
            let part = InstanceId { index: i + 1, generation: 1 };
            let centre = Vec3::X * i as f32;
            bodies.add(world, &[part], Body { mass: 2.0, centre, inertia: Mat3::IDENTITY }, i == 0);
            bodies.velocity.spin[i as usize] = Vec3::Z * (18.0 * i as f32);
            bodies.velocity.linear[i as usize] = Vec3::Y * (-2.0 * i as f32);
        }
        let links = [[0, 1], [2, 1], [2, 3]];
        let offsets = |[a, b]: [usize; 2]| {
            let r = Vec3::X * if b > a { 0.5 } else { -0.5 };
            [r, -r]
        };
        let mut rows = Vec::new();
        for pair in links {
            for mut row in Row::pivot(pair, offsets(pair)) {
                row.position_target = Some(0.0);
                rows.push((rows.len(), ExternalEquation::new(row, &bodies, dt)));
            }
        }
        let mut direct = Direct::default();
        let mut pool = SymbolPool::default();
        prepare(&mut direct, &mut pool, &mut rows);
        direct.finish_pose(&rows, &bodies.velocity, &mut bodies.correction);
        for pair in links {
            let at = |i: usize, r: Vec3| bodies.pos[i] + dt * (bodies.velocity.linear[i] + bodies.correction.linear[i])
                + Quat::from_scaled_axis(dt * (bodies.velocity.spin[i] + bodies.correction.spin[i])) * r;
            let [a, b] = pair;
            let [ra, rb] = offsets(pair);
            assert!((at(b, rb) - at(a, ra)).length() < 0.000002);
        }
        assert_eq!(bodies.velocity.linear[3], Vec3::NEG_Y * 6.0);
        // Filtering a row or reaching the next owner must not complete an unrelated pivot.
        rows[1].1.row.mechanism = Some(world);
        rows[4].0 += 1;
        prepare(&mut direct, &mut pool, &mut rows);
        let keys = &direct.layouts[direct.active].keys;
        assert!(!keys[0].pivot && !keys[3].pivot && keys[6].pivot);
    }

    #[test]
    fn articulated_ldl_solves_a_branched_loop_and_keeps_unrelated_factors() {
        let world = InstanceId { index: 0, generation: 1 };
        let mut bodies = Bodies::default();
        for i in 0..7 {
            let part = InstanceId { index: i + 1, generation: 1 };
            let mass = if i == 3 { 1000.0 } else { 1.0 };
            bodies.add(world, &[part], Body { mass, centre: Vec3::ZERO, inertia: Mat3::IDENTITY }, i == 0);
        }
        let equality = |[a, b]: [usize; 2], pose: bool| {
            let mut row = Row::point([a, b], [Vec3::ZERO; 2], Vec3::Y, b as f32 - a as f32,
                [f32::NEG_INFINITY, f32::INFINITY]);
            row.position_target = pose.then_some(0.5 * row.target);
            ExternalEquation::new(row, &bodies, 1.0 / 60.0)
        };
        let mut rows: Vec<_> = [([0, 1], true), ([1, 2], true), ([2, 3], false), ([3, 1], false),
            ([2, 4], true), ([0, 5], true), ([5, 6], true)].into_iter()
            .enumerate().map(|(i, (link, pose))| (i, equality(link, pose))).collect();
        let mut direct = Direct::default();
        let mut pool = SymbolPool::default();
        prepare(&mut direct, &mut pool, &mut rows);
        assert_eq!(pool.slots.len(), 2);
        let unrelated = ordering(&direct, 1);
        direct.solve(&mut rows, &mut bodies.velocity, false);
        direct.solve(&mut rows, &mut bodies.correction, true);
        for (_, eq) in &rows {
            assert!((eq.speed(&bodies.velocity) - eq.row.target).abs() < 0.002);
            if let Some(target) = eq.row.position_target {
                assert!((eq.speed(&bodies.correction) - target).abs() < 0.0005);
            }
        }
        assert_eq!(bodies.correction.linear[3], Vec3::ZERO);
        rows.remove(2);
        prepare(&mut direct, &mut pool, &mut rows);
        assert_eq!(ordering(&direct, 1), unrelated);
    }
}

use std::cell::RefCell;
use glam::Vec3;
use super::{body::{Bodies, BodyId, Collider, FloorGeometry}, collide::Pose, events::Exclusions, parallel, sleep::Sleep};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Bounds { pub lo: Vec3, pub hi: Vec3 }

impl Bounds {
    /// Whether no two regions overlap, but for the pairs that `apart` says cannot meet.
    pub fn disjoint<T>(regions: &mut [(Self, T)], apart: impl Fn(&T, &T) -> bool) -> bool {
        regions.sort_unstable_by(|(a, _), (b, _)| a.lo.x.total_cmp(&b.lo.x));
        for (i, (a, first)) in regions.iter().enumerate() {
            for (b, second) in &regions[i + 1..] {
                if b.lo.x > a.hi.x { break; }
                if a.overlaps(*b) && !apart(first, second) { return false; }
            }
        }
        true
    }

    /// One local box encloses every collidable piece, at every orientation.
    /// Include the rounding of the two pose compositions and world-space AABB.
    /// A corner traverses fewer than 32 multiply/adds. Twice that allowance
    /// covers outward rounding of both the hull and each enclosed shape.
    pub fn walker_hull(b: &Bodies, id: BodyId, turned: bool) -> Option<Self> {
        let m = &b.meta[id];
        let mut bounds: Option<Self> = None;
        for piece in &b.shapes[m.shapes.clone()] {
            if !piece.collidable { continue; }
            if !matches!(piece.floor_geometry, FloorGeometry::Collider) || piece.centre != Vec3::ZERO
                || !turned && piece.from_body.rot != glam::Mat3::IDENTITY { return None; }
            // (a body's frame is the world's when it is assembled, so a rig that spawned turned keeps that turn in its pieces)
            let at = Self::at(piece.from_body, Vec3::ZERO, piece.half);
            bounds = Some(bounds.map_or(at, |all| all.join(at)));
        }
        let bounds = bounds?;
        bounds.finite().then_some(bounds)
    }

    /// A CFrame write can leave a non-axis-aligned part in the body frame.
    /// The current column still blocks its neighbours, even when that body
    /// stays on the ordinary path. Use the same oriented box as Bounds::of.
    pub fn walker_column(b: &Bodies, id: BodyId, pose: Pose) -> Option<Self> {
        let mut bounds: Option<Self> = None;
        for piece in &b.shapes[b.meta[id].shapes.clone()] {
            if !piece.collidable { continue; }
            if !matches!(piece.floor_geometry, FloorGeometry::Collider) { return None; }
            let at = Self::at(pose.compose(piece.from_body), piece.centre, piece.half);
            if !at.finite() { return None; }
            bounds = Some(bounds.map_or(at, |all| all.join(at)));
        }
        bounds.map(|b| b.swept(Vec3::ZERO, super::solver::MARGIN))
    }

    pub fn walker(self, radius: f32, pose: Pose, moved: Vec3, spin: Vec3, dt: f32) -> Option<Self> {
        const ROUNDING: f32 = 64.0 * f32::EPSILON;
        let scale = pose.pos.abs().max_element() + moved.abs().max_element() + radius;
        let pad = super::solver::MARGIN + radius * (spin.length() * dt).min(2.0) + ROUNDING * scale;
        let bounds = Self::at(pose, (self.lo + self.hi) * 0.5, (self.hi - self.lo) * 0.5);
        let swept = bounds.swept(moved, pad);
        swept.finite().then_some(swept)
    }

    fn finite(self) -> bool { self.lo.is_finite() && self.hi.is_finite() }
    fn area(self) -> f32 { let d = self.hi - self.lo; d.x * d.y + d.x * d.z + d.y * d.z }
    pub fn join(self, other: Self) -> Self { Self { lo: self.lo.min(other.lo), hi: self.hi.max(other.hi) } }
    pub fn meets(self, b: Self) -> bool { self.overlaps(b) }
    fn overlaps(self, b: Self) -> bool { self.lo.cmple(b.hi).all() && b.lo.cmple(self.hi).all() }
    fn shares_contact_cell(self, other: Self) -> bool {
        // Studio 0.749 retains one old support start when the expanded bounds touch
        // the same eight-stud cell. A lower face at exactly eight includes cell zero.
        let (a, b) = (self.contact_cells(), other.contact_cells());
        a.0.cmple(b.1).all() && b.0.cmple(a.1).all()
    }
    /// The lowest and highest eight-stud cells the bounds touch, padded by 0.3 ([`Self::shares_contact_cell`]).
    fn contact_cells(self) -> (Vec3, Vec3) {
        let pad = Vec3::splat(0.30);
        (((self.lo - pad) * 0.125).ceil() - Vec3::ONE, ((self.hi + pad) * 0.125).floor())
    }
    fn contains(self, b: Self) -> bool { self.lo.cmple(b.lo).all() && self.hi.cmpge(b.hi).all() }

    pub fn of_collider(shape: &Collider) -> Self { Self::of(shape) }

    fn of(shape: &Collider) -> Self {
        Self::at(shape.pose, shape.centre, shape.half)
    }

    fn at(pose: Pose, centre: Vec3, half: Vec3) -> Self {
        let half = pose.rot.x_axis.abs() * half.x + pose.rot.y_axis.abs() * half.y + pose.rot.z_axis.abs() * half.z;
        let centre = pose.pos + pose.rot * centre;
        Self { lo: centre - half, hi: centre + half }
    }

    fn mesh_floor(bodies: &Bodies, piece: &Collider) -> Option<Self> {
        if !piece.collidable { return None; }
        let FloorGeometry::Mesh(mesh) = &piece.floor_geometry else { return None };
        let frame = bodies.endpoint_pose(piece.part)?;
        // The sharp sheet can be farther from the contact core than a Humanoid's entire reach.
        // Include the first physical piece too, so clearance checks see its contact bounds.
        let bounds = Self::at(frame, mesh.centre, mesh.half).join(Self::of(piece));
        bounds.finite().then_some(bounds)
    }

    fn swept(self, moved: Vec3, pad: f32) -> Self {
        let pad = Vec3::splat(pad);
        Self { lo: self.lo + moved.min(Vec3::ZERO) - pad, hi: self.hi + moved.max(Vec3::ZERO) + pad }
    }
}

/// The lowest and highest eight-stud contact cells that bounds touch, as the broadphase pads them.
pub(super) fn contact_cells(lo: Vec3, hi: Vec3) -> (Vec3, Vec3) { Bounds { lo, hi }.contact_cells() }

#[derive(Clone, Copy, PartialEq)]
struct Proxy { slot: usize, bounds: Bounds }

const NONE: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Node {
    bounds: Bounds,
    parent: usize,
    left: usize,
    right: usize,
    height: u32,
}

impl Node {
    fn leaf(slot: usize, bounds: Bounds) -> Self {
        Self { bounds, parent: NONE, left: NONE, right: slot, height: 0 }
    }
}

struct Tree {
    nodes: Vec<Node>,
    root: usize,
    leaves: Vec<usize>,
    spare: Vec<usize>,
}

impl Default for Tree {
    fn default() -> Self { Self { nodes: Vec::new(), root: NONE, leaves: Vec::new(), spare: Vec::new() } }
}

impl Tree {
    fn build(&mut self, entries: &mut [Proxy]) {
        self.nodes.clear();
        self.spare.clear();
        self.leaves.fill(NONE);
        self.root = if entries.is_empty() { NONE } else { self.branch(entries, NONE) };
    }

    fn allocate(&mut self, node: Node) -> usize {
        if let Some(at) = self.spare.pop() {
            self.nodes[at] = node;
            at
        } else {
            self.nodes.push(node);
            self.nodes.len() - 1
        }
    }

    fn record(&mut self, slot: usize, node: usize) {
        if slot >= self.leaves.len() { self.leaves.resize(slot + 1, NONE); }
        self.leaves[slot] = node;
    }

    fn branch(&mut self, entries: &mut [Proxy], parent: usize) -> usize {
        let bounds = entries.iter().skip(1).fold(entries[0].bounds, |b, entry| b.join(entry.bounds));
        let at = self.allocate(Node { parent, ..Node::leaf(entries[0].slot, bounds) });
        if entries.len() == 1 {
            self.record(entries[0].slot, at);
        } else {
            let axis = (bounds.hi - bounds.lo).max_position();
            let middle = entries.len() / 2;
            let centre = |p: &Proxy| p.bounds.lo[axis] + p.bounds.hi[axis];
            entries.select_nth_unstable_by(middle, |a, b| centre(a).total_cmp(&centre(b)).then(a.slot.cmp(&b.slot)));
            let (left, right) = entries.split_at_mut(middle);
            let left = self.branch(left, at);
            let right = self.branch(right, at);
            self.nodes[at].left = left;
            self.nodes[at].right = right;
            self.update(at);
        }
        at
    }

    fn update(&mut self, at: usize) {
        let n = self.nodes[at];
        self.nodes[at].bounds = self.nodes[n.left].bounds.join(self.nodes[n.right].bounds);
        self.nodes[at].height = 1 + self.nodes[n.left].height.max(self.nodes[n.right].height);
    }

    fn replace(&mut self, parent: usize, old: usize, new: usize) {
        if parent == NONE { self.root = new; }
        else if self.nodes[parent].left == old { self.nodes[parent].left = new; }
        else { debug_assert_eq!(self.nodes[parent].right, old); self.nodes[parent].right = new; }
        self.nodes[new].parent = parent;
    }

    fn refit(&mut self, mut at: usize) {
        while at != NONE {
            let n = self.nodes[at];
            let (tall, short) = if self.nodes[n.left].height > self.nodes[n.right].height { (n.left, n.right) } else { (n.right, n.left) };
            if self.nodes[tall].height > self.nodes[short].height + 1 {
                let t = self.nodes[tall];
                let (keep, adopt) = if self.nodes[t.left].height > self.nodes[t.right].height { (t.left, t.right) } else { (t.right, t.left) };
                self.replace(n.parent, at, tall);
                self.nodes[tall].left = at;
                self.nodes[tall].right = keep;
                self.nodes[at].parent = tall;
                self.nodes[at].left = short;
                self.nodes[at].right = adopt;
                self.nodes[adopt].parent = at;
                self.update(at);
                at = tall;
            }
            self.update(at);
            at = self.nodes[at].parent;
        }
    }

    fn insert(&mut self, leaf: usize) {
        if self.root == NONE { self.root = leaf; return; }
        let bounds = self.nodes[leaf].bounds;
        let mut sibling = self.root;
        while self.nodes[sibling].left != NONE {
            let n = self.nodes[sibling];
            let cost = |at: usize| {
                let b = self.nodes[at].bounds;
                b.join(bounds).area() - b.area()
            };
            let left = cost(n.left);
            let right = cost(n.right);
            sibling = if left < right || (left == right && self.nodes[n.left].height < self.nodes[n.right].height) { n.left } else { n.right };
        }
        let old_parent = self.nodes[sibling].parent;
        let parent = self.allocate(Node { parent: old_parent, left: sibling, right: leaf, bounds: bounds.join(self.nodes[sibling].bounds), height: 1 });
        self.replace(old_parent, sibling, parent);
        self.nodes[sibling].parent = parent;
        self.nodes[leaf].parent = parent;
        self.refit(parent);
    }

    fn detach(&mut self, leaf: usize) {
        let parent = self.nodes[leaf].parent;
        self.nodes[leaf].parent = NONE;
        if parent == NONE { self.root = NONE; return; }
        let p = self.nodes[parent];
        let sibling = if p.left == leaf { p.right } else { p.left };
        self.replace(p.parent, parent, sibling);
        self.spare.push(parent);
        self.refit(p.parent);
    }

    fn set(&mut self, slot: usize, bounds: Bounds) {
        let leaf = self.leaves.get(slot).copied().unwrap_or(NONE);
        if leaf == NONE {
            let leaf = self.allocate(Node::leaf(slot, bounds));
            self.record(slot, leaf);
            self.insert(leaf);
        } else if self.nodes[leaf].bounds != bounds {
            let parent = self.nodes[leaf].parent;
            if parent == NONE || self.nodes[parent].bounds.contains(bounds) {
                self.nodes[leaf].bounds = bounds;
                self.refit(parent);
            } else {
                self.detach(leaf);
                self.nodes[leaf].bounds = bounds;
                self.insert(leaf);
            }
        }
    }

    fn remove(&mut self, slot: usize) {
        let Some(entry) = self.leaves.get_mut(slot) else { return };
        let leaf = std::mem::replace(entry, NONE);
        if leaf != NONE { self.detach(leaf); self.spare.push(leaf); }
    }

    fn overlaps(&self, bounds: Bounds, mut found: impl FnMut(usize)) {
        if self.root != NONE { self.query(self.root, bounds, &mut found); }
    }

    fn query(&self, at: usize, bounds: Bounds, found: &mut impl FnMut(usize)) {
        let node = &self.nodes[at];
        if !node.bounds.overlaps(bounds) { return; }
        if node.left == NONE { found(node.right); }
        else { self.query(node.left, bounds, found); self.query(node.right, bounds, found); }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Pair(pub usize, pub usize);

impl Pair {
    pub(super) fn touch_order(self, bodies: &Bodies) -> [&Collider; 2] {
        let (a, b) = (&bodies.shapes[self.0], &bodies.shapes[self.1]);
        if a.serial <= b.serial { [a, b] } else { [b, a] }
    }

    // Studio 0.747 events/touch-admission-order: pairs report in the order of their
    // earlier Workspace entrant. Within a pair the older instance still reports first.
    fn touch_key(self, bodies: &Bodies) -> [(u64, u32); 2] {
        let key = |shape: &Collider| (shape.entered, shape.serial);
        let a = key(&bodies.shapes[self.0]);
        let b = key(&bodies.shapes[self.1]);
        if a <= b { [a, b] } else { [b, a] }
    }
}

#[derive(Default)]
struct BroadChunk {
    pairs: Vec<Pair>,
    held: Vec<Pair>,
    touch_pairs: Vec<Pair>,
    wake: Vec<BodyId>,
}

#[derive(Default)]
pub(super) struct Broad {
    pub(super) pivots: super::constraints::PivotPairs,
    pub exclusions: Exclusions,
    fixed: Tree,
    resting: Tree,
    moving_geometry: RefCell<MovingGeometry>,
    active: Vec<Proxy>,
    listed: Vec<bool>,
    swept: Vec<(u64, Bounds)>,
    epoch: u64,
    scratch: Vec<Proxy>,
    chunks: Vec<BroadChunk>,
    #[cfg(test)]
    pub(super) last_chunks: usize,
    pub pairs: Vec<Pair>,
    /// Solid pairs between the two parts of an enabled pivot. They get no contact rows and no Touched, but their
    /// overlap still counts where a contact pair's would: the stepping rate and the bodies' near state. Studio 0.747
    /// steps the hinged links of chain-start-collidable at 240 Hz from f2, as a touching pair; without them, 60 Hz.
    pub held: Vec<Pair>,
    pub touch_pairs: Vec<Pair>,
    pub wake: Vec<BodyId>,
    /// Sleepers an impact wakes through a shared contact cell ([`Self::cell_mates`]). They wake after `wake`, and
    /// wake nothing else themselves.
    pub cell_wake: Vec<BodyId>,
    /// Sleepers an awake body struck from above while already overlapping them this gather ([`super::struck_sink`]).
    /// They step once without their pairs with anchored bodies.
    pub struck: Vec<BodyId>,
}

struct PairFilter<'a> {
    bodies: &'a Bodies,
    exclusions: &'a Exclusions,
    pivots: &'a super::constraints::PivotPairs,
    respect_touch_groups: bool,
}

impl PairFilter<'_> {
    #[inline]
    fn collect<const WATCHED: bool>(&self, a: usize, b: usize, solids: &mut Vec<Pair>, held: &mut Vec<Pair>, touches: &mut Vec<Pair>) -> bool {
        let (sa, sb) = (&self.bodies.shapes[a], &self.bodies.shapes[b]);
        if sa.body == sb.body || self.bodies.meta[sa.body].world != self.bodies.meta[sb.body].world { return false; }
        let pair = Pair(a.min(b), a.max(b));
        let groups = sa.allows(sb);
        if WATCHED && (sa.interested || sb.interested) && (groups || !self.respect_touch_groups) {
            touches.push(pair);
        }
        if !sa.collidable || !sb.collidable || !groups || self.exclusions.contains(sa.part, sb.part) { return false; }
        if self.pivots.contains(sa.part, sb.part) {
            held.push(pair);
            return false;
        }
        solids.push(pair);
        true
    }
}

#[derive(Default)]
struct MovingGeometry {
    tree: Tree,
    /// Sharp mesh surfaces are indexed once per part. Rigid contact gathers use their own trees.
    mesh_floors: Tree,
    slots: Vec<usize>,
    scratch: Vec<Proxy>,
    membership_changed: bool,
    epoch: u64,
    bodies: Vec<(u64, Bounds)>,
}

impl MovingGeometry {
    fn prepare(&mut self, bodies: &Bodies) {
        self.epoch += 1;
        self.bodies.resize(bodies.meta.len(), (0, Bounds::default()));
        let epoch = self.epoch;
        let mut measure = |index: usize| {
            let shape = &bodies.shapes[index];
            let bounds = Bounds::of(shape);
            if let Some(sharp) = Bounds::mesh_floor(bodies, shape) { self.mesh_floors.set(index, sharp); }
            let entry = &mut self.bodies[shape.body];
            *entry = (epoch, if entry.0 == epoch { entry.1.join(bounds) } else { bounds });
            bounds
        };
        if self.membership_changed {
            self.slots.clear();
            self.scratch.clear();
            for &id in &bodies.awake {
                if !bodies.live(id) || bodies.inv_mass[id] == 0.0 { continue; }
                for index in bodies.meta[id].shapes.clone() {
                    if !bodies.shapes[index].collidable { continue; }
                    let bounds = measure(index);
                    if bounds.finite() {
                        self.scratch.push(Proxy { slot: self.slots.len(), bounds });
                        self.slots.push(index);
                    }
                }
            }
            self.tree.leaves.clear();
            self.tree.build(&mut self.scratch);
            self.membership_changed = false;
        } else {
            // This tree is rebuilt top down at membership changes. Each leaf
            // belongs to an awake piece and follows its parent in the node array.
            for i in (0..self.tree.nodes.len()).rev() {
                let node = self.tree.nodes[i];
                self.tree.nodes[i].bounds = if node.left == NONE {
                    measure(self.slots[node.right])
                } else {
                    self.tree.nodes[node.left].bounds.join(self.tree.nodes[node.right].bounds)
                };
            }
        }
    }
}

impl Broad {
    pub fn isolated(&self, region: Bounds, floor: usize) -> bool {
        let mut supported = false;
        let mut clear = true;
        self.fixed.overlaps(region, |index| {
            if index == floor { supported = true; } else { clear = false; }
        });
        self.resting.overlaps(region, |_| clear = false);
        self.moving_geometry.borrow().mesh_floors.overlaps(region, |_| clear = false);
        clear && supported
    }

    /// [`Self::isolated`], but for fixed pieces `allowed` accepts.
    pub fn isolated_on(&self, bodies: &Bodies, region: Bounds, floor: usize, allowed: impl Fn(&Collider) -> bool) -> bool {
        let mut supported = false;
        let mut clear = true;
        self.fixed.overlaps(region, |index| {
            if index == floor { supported = true; } else if clear { clear = allowed(&bodies.shapes[index]); }
        });
        self.resting.overlaps(region, |_| clear = false);
        self.moving_geometry.borrow().mesh_floors.overlaps(region, |_| clear = false);
        clear && supported
    }

    pub fn prepare_geometry(&self, bodies: &Bodies) { self.moving_geometry.borrow_mut().prepare(bodies); }

    pub fn geometry_bounds(&self, bodies: &Bodies, owner: BodyId) -> Option<(Vec3, Vec3)> {
        let moving = self.moving_geometry.borrow();
        if let Some(&(stamp, bounds)) = moving.bodies.get(owner) && stamp != 0 && stamp == moving.epoch {
            return Some((bounds.lo, bounds.hi));
        }
        bodies.meta[owner].shapes.clone().filter(|&i| bodies.shapes[i].collidable).map(|i| Bounds::of(&bodies.shapes[i]))
            .reduce(Bounds::join).map(|bounds| (bounds.lo, bounds.hi))
    }

    pub fn collider_bounds(piece: &Collider) -> (Vec3, Vec3) {
        let bounds = Bounds::of(piece);
        (bounds.lo, bounds.hi)
    }

    pub fn visit_geometry(&self, bodies: &Bodies, owner: BodyId, lo: Vec3, hi: Vec3, mut visit: impl FnMut(&Collider)) {
        let bounds = Bounds { lo, hi };
        let mut found = |index: usize| {
            let shape = &bodies.shapes[index];
            if shape.collidable && shape.body != owner && bodies.meta[shape.body].world == bodies.meta[owner].world { visit(shape); }
        };
        self.fixed.overlaps(bounds, &mut found);
        self.resting.overlaps(bounds, &mut found);
        let moving = self.moving_geometry.borrow();
        moving.tree.overlaps(bounds, |slot| found(moving.slots[slot]));
    }

    pub fn visit_floor_geometry(&self, bodies: &Bodies, owner: BodyId, lo: Vec3, hi: Vec3, mut visit: impl FnMut(&Collider)) {
        if self.moving_geometry.borrow().mesh_floors.root == NONE {
            self.visit_geometry(bodies, owner, lo, hi, visit);
            return;
        }
        self.visit_geometry(bodies, owner, lo, hi, |piece| {
            if !matches!(piece.floor_geometry, FloorGeometry::Mesh(_)) { visit(piece); }
        });
        self.moving_geometry.borrow().mesh_floors.overlaps(Bounds { lo, hi }, |index| {
            let piece = &bodies.shapes[index];
            if piece.collidable && piece.body != owner && bodies.live(piece.body) && bodies.meta[piece.body].world == bodies.meta[owner].world {
                visit(piece);
            }
        });
    }

    pub fn topology(&mut self, bodies: &Bodies) {
        self.moving_geometry.get_mut().membership_changed = true;
        self.active.clear();
        self.listed.clear();
        self.listed.resize(bodies.shapes.len(), false);
        self.swept.clear();
        self.swept.resize(bodies.shapes.len(), (0, Bounds::default()));
        self.epoch = 1;
        self.scratch.clear();
        for (slot, shape) in bodies.shapes.iter().enumerate() {
            if bodies.inv_mass[shape.body] != 0.0 || !bodies.live(shape.body) { continue; }
            let bounds = Bounds::of(shape);
            if bounds.finite() { self.scratch.push(Proxy { slot, bounds }); }
        }
        self.fixed.build(&mut self.scratch);
        self.scratch.clear();
        for (slot, piece) in bodies.shapes.iter().enumerate() {
            if let Some(bounds) = Bounds::mesh_floor(bodies, piece) { self.scratch.push(Proxy { slot, bounds }); }
        }
        self.moving_geometry.get_mut().mesh_floors.build(&mut self.scratch);
    }

    pub fn fixed_body(&mut self, bodies: &Bodies, body: BodyId) {
        if bodies.inv_mass[body] != 0.0 { self.moving_geometry.get_mut().membership_changed = true; }
        for index in bodies.meta[body].shapes.clone() {
            let mesh_floors = &mut self.moving_geometry.get_mut().mesh_floors;
            if let Some(bounds) = Bounds::mesh_floor(bodies, &bodies.shapes[index]) { mesh_floors.set(index, bounds); }
            else { mesh_floors.remove(index); }
            let bounds = Bounds::of(&bodies.shapes[index]);
            if bodies.inv_mass[body] == 0.0 && bodies.meta[body].valid && bounds.finite() {
                self.fixed.set(index, bounds);
            } else {
                self.fixed.remove(index);
            }
        }
    }

    pub fn sleeping_changed(&mut self, bodies: &Bodies, sleep: &mut Sleep) {
        self.moving_geometry.get_mut().membership_changed |= !sleep.changed.is_empty();
        for i in 0..sleep.changed.len() {
            let id = sleep.changed[i];
            for index in bodies.meta[id].shapes.clone() {
                if let Some(sharp) = Bounds::mesh_floor(bodies, &bodies.shapes[index]) {
                    self.moving_geometry.get_mut().mesh_floors.set(index, sharp);
                }
                let bounds = Bounds::of(&bodies.shapes[index]);
                if sleep.sleeping(id) && bodies.live(id) && bounds.finite() { self.resting.set(index, bounds); }
                else { self.resting.remove(index); }
            }
        }
        sleep.changed.clear();
    }

    pub fn remove(&mut self, shapes: std::ops::Range<usize>) {
        self.moving_geometry.get_mut().membership_changed = true;
        for index in shapes {
            self.fixed.remove(index);
            self.resting.remove(index);
            self.moving_geometry.get_mut().mesh_floors.remove(index);
        }
    }

    pub fn reserve(&mut self, count: usize) {
        if self.swept.len() < count {
            self.swept.resize(count, (0, Bounds::default()));
            self.listed.resize(count, false);
        }
    }

    pub fn wake_neighbours(&mut self, bodies: &Bodies, body: BodyId) {
        self.wake_at(bodies, bodies, body);
    }

    pub fn has_resting_shapes(&self) -> bool { self.resting.root != NONE }

    /// Appends every deferred anchored body in `self.fixed` whose placeholder AABB overlaps any
    /// collidable shape in `shapes`.
    pub fn deferred_overlapping_fixed(&self, bodies: &Bodies, shapes: std::ops::Range<usize>, out: &mut Vec<BodyId>) {
        if bodies.deferred_count == 0 { return; }
        for a in &bodies.shapes[shapes] {
            if !a.collidable { continue; }
            let bounds = Bounds::of(a);
            self.fixed.overlaps(bounds, |slot| {
                let b = &bodies.shapes[slot];
                if b.deferred_mesh && bodies.live(b.body) && bodies.meta[b.body].world == bodies.meta[a.body].world {
                    out.push(b.body);
                }
            });
        }
    }

    /// Whether any resting sleeping shape overlaps any shape of `body` (padded by wake_at's 0.05).
    pub fn has_resting_overlap(&self, bodies: &Bodies, body: BodyId) -> bool {
        if !self.has_resting_shapes() { return false; }
        let m = &bodies.meta[body];
        let mut hit = false;
        for shape in &bodies.shapes[m.shapes.clone()] {
            if !shape.collidable { continue; }
            let bounds = Bounds::of(shape).swept(Vec3::ZERO, 0.05);
            self.resting.overlaps(bounds, |slot| {
                let other = &bodies.shapes[slot];
                if other.collidable && bodies.meta[other.body].world == m.world {
                    hit = true;
                }
            });
            if hit { return true; }
        }
        false
    }

    pub fn touch_interest_wakes(&mut self, bodies: &Bodies, sleep: &Sleep, body: BodyId, shapes: std::ops::Range<usize>) {
        self.wake.clear();
        if !self.has_resting_shapes() { return; }
        let sleeping = sleep.sleeping(body);
        let mut manifold = super::collide::Manifold::default();
        // Studio 0.749: the first or last touch listener wakes a ball resting on the edited
        // floor. In zero gravity a 0.01-stud overlap woke the box, exact tangency did not,
        // and attaching a listener to a free sleeping box left its pose unchanged.
        for a in &bodies.shapes[shapes] {
            if !a.collidable { continue; }
            let bounds = Bounds::of(a);
            let mut visit = |slot: usize| {
                let b = &bodies.shapes[slot];
                if b.body == body || !b.collidable || !bodies.live(b.body) || bodies.meta[b.body].world != bodies.meta[body].world
                    || !a.allows(b) || self.exclusions.contains(a.part, b.part) { return; }
                if super::collide::collide(&a.shape, &a.pose, &b.shape, &b.pose, 0.0, &mut manifold)
                    && manifold.points[..manifold.len as usize].iter().any(|point| point.depth > 0.0) {
                    if sleeping { self.wake.push(body); }
                    if sleep.sleeping(b.body) { self.wake.push(b.body); }
                }
            };
            self.resting.overlaps(bounds, &mut visit);
            if sleeping {
                self.fixed.overlaps(bounds, &mut visit);
                for proxy in &self.active {
                    if proxy.bounds.lo.x > bounds.hi.x { break; }
                    if bounds.overlaps(proxy.bounds) { visit(proxy.slot); }
                }
            }
        }
    }

    /// Append sleeping bodies touched by a contact normal pointing against gravity.
    pub fn resting_loads(&mut self, bodies: &Bodies, body: BodyId, gravity: Vec3) {
        Self::visit_resting_loads(&self.resting, &self.exclusions, bodies, body, gravity,
            |_, load| self.wake.push(bodies.shapes[load].body));
    }

    /// Append sleeping bodies `body` rests on (a contact normal along gravity): [`Self::resting_loads`] upside down.
    pub fn resting_supports(&mut self, bodies: &Bodies, body: BodyId, gravity: Vec3) {
        self.resting_loads(bodies, body, -gravity);
    }

    /// Append to `cell_wake` the sleeping bodies whose padded bounds touch an eight-stud contact cell (the cells
    /// [`Bounds::shares_contact_cell`] compares) that one of `body`'s shapes touches. They need not touch `body`.
    pub fn cell_mates(&mut self, bodies: &Bodies, body: BodyId) {
        let m = &bodies.meta[body];
        let pad = Vec3::splat(0.30);
        for shape in &bodies.shapes[m.shapes.clone()] {
            if !shape.collidable { continue; }
            let own = Bounds::of(shape);
            let (lo, hi) = own.contact_cells();
            // A sleeper shares one of these cells when its padded bounds reach the cells' span.
            let span = Bounds { lo: lo * 8.0 - pad, hi: (hi + Vec3::ONE) * 8.0 + pad };
            self.resting.overlaps(span, |slot| {
                let other = &bodies.shapes[slot];
                if other.body != body && other.collidable && bodies.meta[other.body].world == m.world
                    && own.shares_contact_cell(Bounds::of(other)) { self.cell_wake.push(other.body); }
            });
        }
    }

    fn visit_resting_loads(resting: &Tree, exclusions: &Exclusions, bodies: &Bodies, body: BodyId,
        gravity: Vec3, mut visit: impl FnMut(usize, usize)) {
        let m = &bodies.meta[body];
        let mut manifold = super::collide::Manifold::default();
        for fixed in m.shapes.clone() {
            let base = &bodies.shapes[fixed];
            if !base.collidable { continue; }
            resting.overlaps(Bounds::of(base), |slot| {
                let load = &bodies.shapes[slot];
                if load.body != body && load.collidable && bodies.meta[load.body].world == m.world
                    && base.allows(load) && !exclusions.contains(base.part, load.part)
                    && super::collide::collide(&base.shape, &base.pose, &load.shape, &load.pose, 0.0, &mut manifold)
                    && manifold.normal.dot(gravity) < 0.0 {
                    visit(fixed, slot);
                }
            });
        }
    }

    pub fn remember_support(&self, bodies: &Bodies, body: BodyId, gravity: Vec3, contacts: &mut super::contact::Contacts) {
        Self::visit_resting_loads(&self.resting, &self.exclusions, bodies, body, gravity, |fixed, load| {
            if bodies.meta[bodies.shapes[load].body].reframe { return; }
            let pair = Pair(fixed.min(load), fixed.max(load));
            contacts.retained.push(super::contact::RetainedSupport { pair, fixed,
                parts: [bodies.shapes[pair.0].part, bodies.shapes[pair.1].part], old_pose: bodies.shapes[fixed].pose,
                old_centre: bodies.pos[body], used: false, moved: false });
        });
    }

    /// Studio 0.749 wake-triggers/moved-load and moved-load-asleep: a sleeping load moved by a CFrame, Position or PivotTo
    /// write takes its first step on its old support contact, placed at its old pose, then falls. Lifted 0.1 to 5 studs,
    /// it sinks only the resting 5.5e-5 at residue 0, where that step is the whole frame. Moved 5 studs sideways off its
    /// pad, the old contact sits 5 studs from its new centre and only brakes the fall (0.0522 of 0.0546). A sleeping
    /// support stays asleep under it. Pushes one entry per support the load rests on, anchored or asleep, and adds the
    /// sleeping supports' bodies to `held`.
    pub fn remember_moved_load(&self, bodies: &Bodies, body: BodyId, gravity: Vec3, contacts: &mut super::contact::Contacts,
        held: &mut Vec<BodyId>) {
        let m = &bodies.meta[body];
        let mut manifold = super::collide::Manifold::default();
        for moved in m.shapes.clone() {
            let load = &bodies.shapes[moved];
            if !load.collidable { continue; }
            let mut visit = |slot: usize| {
                let base = &bodies.shapes[slot];
                if base.body != body && base.collidable && bodies.live(base.body) && bodies.meta[base.body].world == m.world
                    && !bodies.meta[base.body].reframe && base.allows(load) && !self.exclusions.contains(base.part, load.part)
                    && !self.pivots.contains(base.part, load.part)
                    && super::collide::collide(&base.shape, &base.pose, &load.shape, &load.pose, 0.0, &mut manifold)
                    && manifold.normal.dot(gravity) < 0.0 {
                    let pair = Pair(slot.min(moved), slot.max(moved));
                    contacts.retained.push(super::contact::RetainedSupport { pair, fixed: moved,
                        parts: [bodies.shapes[pair.0].part, bodies.shapes[pair.1].part], old_pose: load.pose,
                        old_centre: bodies.pos[body], used: false, moved: true });
                    if bodies.inv_mass[base.body] > 0.0 && !held.contains(&base.body) { held.push(base.body); }
                }
            };
            self.fixed.overlaps(Bounds::of(load), &mut visit);
            self.resting.overlaps(Bounds::of(load), &mut visit);
        }
    }

    pub fn include_retained(&mut self, bodies: &Bodies, sleep: &Sleep, contacts: &mut super::contact::Contacts) {
        if contacts.retained.is_empty() { return; }
        contacts.retained.retain(|entry| {
            let pair = entry.pair;
            let (Some(a), Some(b)) = (bodies.shapes.get(pair.0), bodies.shapes.get(pair.1)) else { return false; };
            let (support, load) = if entry.fixed == pair.0 { (a.body, b.body) } else { (b.body, a.body) };
            let kept = if entry.moved {
                // A moved load is the `fixed` end. Its support was anchored or asleep at the write; a strike, a cell wake
                // or another moved body can wake it in the same frame, and then the old contact goes.
                let (load, support) = (support, load);
                bodies.inv_mass[load] > 0.0 && !bodies.meta[load].held
                    && (bodies.inv_mass[support] == 0.0 || sleep.sleeping(support))
            } else { bodies.inv_mass[support] == 0.0 && bodies.inv_mass[load] > 0.0 && !bodies.meta[load].held };
            [a.part,b.part] == entry.parts && bodies.live(a.body) && bodies.live(b.body) && kept
                && bodies.meta[support].world == bodies.meta[load].world
                && a.collidable && b.collidable && a.allows(b) && !self.exclusions.contains(a.part,b.part)
                && !self.pivots.contains(a.part, b.part) && Bounds::of(a).shares_contact_cell(Bounds::of(b))
        });
        contacts.retained.sort_unstable_by_key(|entry| entry.pair);
        contacts.retained.dedup_by_key(|entry| entry.pair);
        self.pairs.extend(contacts.retained.iter().map(|entry| entry.pair));
        self.pairs.sort_unstable();
        self.pairs.dedup();
    }

    /// A transmitter changed on a resting part. The ordinary sweep covers every
    /// awake partner. Only this part looks up its fixed and sleeping neighbours.
    pub fn changed_touches(&mut self, bodies: &Bodies, sleep: &Sleep, parts: &[crate::InstanceId], groups: Option<bool>) {
        self.touch_pairs.clear();
        let Some(respect_groups) = groups else { return };
        for &part in parts {
            let Some((_, body, index)) = bodies.slot(part) else { continue };
            let fixed = bodies.inv_mass[body] == 0.0;
            if !fixed && !sleep.sleeping(body) { continue; }
            for own in bodies.part_shapes[index].clone() {
                let a = &bodies.shapes[own];
                let bounds = Bounds::of(a);
                let mut visit = |other: usize| {
                    let b = &bodies.shapes[other];
                    if a.body != b.body && bodies.meta[body].world == bodies.meta[b.body].world
                        && (a.interested || b.interested) && (!respect_groups || a.allows(b)) {
                        self.touch_pairs.push(Pair(own.min(other), own.max(other)));
                    }
                };
                if !fixed { self.fixed.overlaps(bounds, &mut visit); }
                self.resting.overlaps(bounds, visit);
            }
        }
        self.touch_pairs.sort_unstable_by_key(|p| p.touch_key(bodies));
    }

    /// Studio 0.749 probe-core-o/neighbour-wake{,-depth}: anchoring or unanchoring a sleeping box wakes a sleeping
    /// neighbour it overlaps (by 0.002 stud or more) on that frame, and leaves one at exact tangency or 0.04 stud away
    /// asleep.
    pub fn wake_overlapping(&mut self, bodies: &Bodies, body: BodyId) {
        let m = &bodies.meta[body];
        let mut manifold = super::collide::Manifold::default();
        for shape in &bodies.shapes[m.shapes.clone()] {
            if !shape.collidable { continue; }
            self.resting.overlaps(Bounds::of(shape), |index| {
                let other = &bodies.shapes[index];
                if other.collidable && bodies.meta[other.body].world == m.world && shape.allows(other)
                    && !self.exclusions.contains(shape.part, other.part)
                    && super::collide::collide(&shape.shape, &shape.pose, &other.shape, &other.pose, 0.0, &mut manifold)
                    && manifold.points[..manifold.len as usize].iter().any(|point| point.depth > 0.0) { self.wake.push(other.body); }
            });
        }
    }

    pub fn wake_at(&mut self, resting: &Bodies, scene: &Bodies, body: BodyId) {
        let m = &scene.meta[body];
        for shape in &scene.shapes[m.shapes.clone()] {
            let bounds = Bounds::of(shape).swept(Vec3::ZERO, 0.05);
            self.resting.overlaps(bounds, |index| {
                let other = &resting.shapes[index];
                if shape.collidable && other.collidable && resting.meta[other.body].world == m.world
                    && shape.allows(other) && !self.exclusions.contains(shape.part, other.part) && !self.pivots.contains(shape.part, other.part) {
                    self.wake.push(other.body);
                }
            });
        }
    }

    /// An impulse or positional correction can carry a shape beyond the free-flight sweep made at the frame boundary.
    pub fn escaped(&self, bodies: &Bodies, id: BodyId, h: f32, g: Vec3) -> bool {
        let delta = (bodies.velocity.linear[id] + g * h) * h;
        bodies.meta[id].shapes.clone().any(|i| {
            let (epoch, swept) = self.swept[i];
            epoch != self.epoch || !swept.contains(Bounds::of(&bodies.shapes[i]).swept(delta, 0.0))
        })
    }

    pub fn find(&mut self, bodies: &Bodies, dt: f32, margin: f32, gravity: Option<Vec3>, touch_groups: Option<bool>) {
        self.epoch += 1;
        for &id in &bodies.awake {
            let meta = &bodies.meta[id];
            if !meta.valid || meta.held || meta.shapes.is_empty() { continue; }
            let (moved, spin) = match gravity {
                Some(g) => ((bodies.velocity.linear[id] + g * dt) * dt, bodies.velocity.spin[id]),
                None => (meta.predicted.moved, meta.predicted.omega),
            };
            let rotation = meta.radius * (spin.length() * dt).min(2.0);
            let margin = margin + rotation;
            for index in meta.shapes.clone() {
                let shape = &bodies.shapes[index];
                let bounds = Bounds::of(shape).swept(moved, margin);
                if !bounds.finite() { continue; }
                if !self.listed[index] { self.active.push(Proxy { slot: index, bounds }); self.listed[index] = true; }
                self.swept[index] = (self.epoch, bounds);
            }
        }
        self.active.retain_mut(|proxy| {
            let (seen, bounds) = self.swept[proxy.slot];
            proxy.bounds = bounds;
            if seen != self.epoch { self.listed[proxy.slot] = false; }
            seen == self.epoch
        });
        // Repair the prior sweep order in place. A bulk teleport or a new scene falls back to n log n.
        let compare = |a: &Proxy, b: &Proxy| a.bounds.lo.x.total_cmp(&b.bounds.lo.x).then(a.slot.cmp(&b.slot));
        let mut budget = self.active.len().saturating_mul(4);
        for i in 1..self.active.len() {
            let mut j = i;
            while j > 0 && compare(&self.active[j], &self.active[j - 1]).is_lt() && budget > 0 {
                self.active.swap(j, j - 1);
                budget -= 1;
                j -= 1;
            }
            if budget == 0 { self.active.sort_unstable_by(compare); break; }
        }
        if let Some(respect_groups) = touch_groups {
            self.collect_pairs::<true>(bodies, respect_groups);
        } else {
            self.collect_pairs::<false>(bodies, false);
        }
    }

    // Choose once per sweep so unwatched worlds never read either collider's touch flags.
    fn collect_pairs<const WATCHED: bool>(&mut self, bodies: &Bodies, respect_groups: bool) {
        self.pairs.clear();
        self.held.clear();
        self.touch_pairs.clear();
        self.wake.clear();
        let active_len = self.active.len();
        let plan = if active_len >= parallel::BROAD_MIN_ACTIVE {
            let max_workers = parallel::active_workers();
            if max_workers >= 2 {
                parallel::plan_broadphase(self.estimate_find_work(), active_len, max_workers)
            } else {
                parallel::ChunkPlan { workers: 1, chunks: 1 }
            }
        } else {
            parallel::ChunkPlan { workers: 1, chunks: 1 }
        };
        #[cfg(test)]
        { self.last_chunks = 0; }
        if plan.workers >= 2 {
            self.find_parallel::<WATCHED>(bodies, plan, respect_groups);
        } else {
            let filter = PairFilter { bodies, exclusions: &self.exclusions, pivots: &self.pivots, respect_touch_groups: respect_groups };
            let mut pair = |a, b| filter.collect::<WATCHED>(a, b, &mut self.pairs, &mut self.held, &mut self.touch_pairs);
            for (i, a) in self.active.iter().enumerate() {
                self.fixed.overlaps(a.bounds, |index| { pair(a.slot, index); });
                self.resting.overlaps(a.bounds, |index| {
                    if pair(a.slot, index) { self.wake.push(bodies.shapes[index].body); }
                });
                for b in &self.active[i + 1..] {
                    if b.bounds.lo.x > a.bounds.hi.x { break; }
                    if a.bounds.overlaps(b.bounds) { pair(a.slot, b.slot); }
                }
            }
        }
        self.pairs.sort_unstable();
        self.held.sort_unstable();
        if WATCHED { self.touch_pairs.sort_unstable_by_key(|p| p.touch_key(bodies)); }
    }

    #[inline(never)]
    fn estimate_find_work(&self) -> usize {
        let n = self.active.len();
        if n == 0 { return 0; }
        let samples = 8.min(n);
        let mut sweep_sum = 0usize;
        for s in 0..samples {
            let i = s * n / samples;
            let hi_x = self.active[i].bounds.hi.x;
            let mut count = 0usize;
            for b in &self.active[i + 1..] {
                if b.bounds.lo.x > hi_x { break; }
                count += 1;
                if count >= 256 { break; }
            }
            sweep_sum += count;
        }
        let avg_sweep = sweep_sum / samples;
        let fixed_cost = if self.fixed.nodes.len() > 1 { self.fixed.nodes.len().ilog2() as usize * 2 } else { 1 };
        let resting_cost = if self.resting.nodes.len() > 1 { self.resting.nodes.len().ilog2() as usize * 2 } else { 0 };
        n.saturating_mul(avg_sweep + fixed_cost + resting_cost)
    }

    #[inline(never)]
    fn find_parallel<const WATCHED: bool>(&mut self, bodies: &Bodies, plan: parallel::ChunkPlan, respect_groups: bool) {
        let n = self.active.len();
        let chunk_count = plan.chunks.min(parallel::MAX_CHUNKS).min(n);
        if self.chunks.len() < chunk_count {
            self.chunks.resize_with(chunk_count, BroadChunk::default);
        }
        let fixed = &self.fixed;
        let resting = &self.resting;
        let active = &self.active;
        let chunks = &mut self.chunks[..chunk_count];
        let filter = PairFilter { bodies, exclusions: &self.exclusions, pivots: &self.pivots, respect_touch_groups: respect_groups };
        parallel::par_for_each_mut(chunks, plan.workers, |c, chunk| {
            chunk.pairs.clear();
            chunk.held.clear();
            if WATCHED { chunk.touch_pairs.clear(); }
            chunk.wake.clear();
            let start = c * n / chunk_count;
            let end = (c + 1) * n / chunk_count;
            let mut push_pair = |a, b| filter.collect::<WATCHED>(a, b, &mut chunk.pairs, &mut chunk.held, &mut chunk.touch_pairs);
            for (offset, a) in active[start..end].iter().enumerate() {
                let i = start + offset;
                fixed.overlaps(a.bounds, |index| { push_pair(a.slot, index); });
                resting.overlaps(a.bounds, |index| {
                    if push_pair(a.slot, index) { chunk.wake.push(bodies.shapes[index].body); }
                });
                for b in &active[i + 1..] {
                    if b.bounds.lo.x > a.bounds.hi.x { break; }
                    if a.bounds.overlaps(b.bounds) { push_pair(a.slot, b.slot); }
                }
            }
        });
        for chunk in &mut self.chunks[..chunk_count] {
            self.pairs.extend_from_slice(&chunk.pairs);
            self.held.extend_from_slice(&chunk.held);
            if WATCHED { self.touch_pairs.extend_from_slice(&chunk.touch_pairs); }
            self.wake.extend_from_slice(&chunk.wake);
        }
        #[cfg(test)]
        { self.last_chunks = chunk_count; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanoid_mesh_floor_bounds_follow_the_moving_welded_member() {
        use glam::{Mat3, Quat};
        use crate::{InstanceId, world::gravity::Body};
        use super::super::{body::{MeshFloor, Pieces}, collide::Shape, contact::Material};

        let id = |index| InstanceId { index, generation: 1 };
        let (world, root, sheet) = (id(0), id(1), id(2));
        let offset = Pose { pos: Vec3::X * 3.0, rot: Mat3::IDENTITY };
        let half = Vec3::splat(0.5);
        let mut pieces = Pieces::default();
        pieces.poses.extend([Pose::IDENTITY, offset]);
        pieces.ranges.extend([0..0, 0..1]);
        pieces.colliders.push(Collider {
            part: sheet, serial: sheet.index, entered: 0, body: 0, part_index: 1, collidable: true, can_touch: true, interested: false,
            deferred_mesh: false,
            shape: Shape::Box { half }, local: Pose::IDENTITY,
            pose: offset, from_body: offset, centre: Vec3::ZERO, half, group: 0, mask: 0,
            material: Material::from_properties([0.0; 6]),
            floor_geometry: FloorGeometry::Mesh(Box::new(MeshFloor { size: 2.0 * half, centre: 15.0 * Vec3::Y, half })),
        });
        let mass = || Body { mass: 1.0, centre: Vec3::ZERO, inertia: Mat3::IDENTITY };
        let mut bodies = Bodies::default();
        let support = bodies.install(None, world, &[root, sheet], mass(), None, &mut pieces);
        let owner = bodies.add(world, &[id(3)], mass(), true);
        let other_world = bodies.add(id(4), &[id(5)], mass(), true);
        let mut broad = Broad::default();
        broad.topology(&bodies);
        broad.prepare_geometry(&bodies);

        let hits = |broad: &Broad, bodies: &Bodies, owner, point: Vec3| {
            let (mut physical, mut sensor) = (0, 0);
            let d = Vec3::splat(0.01);
            broad.visit_geometry(bodies, owner, point - d, point + d, |_| physical += 1);
            broad.visit_floor_geometry(bodies, owner, point - d, point + d, |_| sensor += 1);
            (physical, sensor)
        };
        let top = offset.pos + 15.0 * Vec3::Y;
        assert_eq!(hits(&broad, &bodies, owner, top), (0, 1));
        assert_eq!(hits(&broad, &bodies, owner, offset.pos), (1, 1));
        assert_eq!(hits(&broad, &bodies, support, top), (0, 0));
        assert_eq!(hits(&broad, &bodies, other_world, top), (0, 0));
        bodies.pos[support] = Vec3::X * 50.0;
        bodies.rot[support] = Quat::from_rotation_x(0.5);
        bodies.rot_mat[support] = Mat3::from_quat(bodies.rot[support]);
        bodies.place_shapes(support);
        broad.prepare_geometry(&bodies);
        let moved = bodies.pos[support] + bodies.rot_mat[support] * top;
        assert_eq!(hits(&broad, &bodies, owner, top), (0, 0));
        assert_eq!(hits(&broad, &bodies, owner, moved), (0, 1));
        broad.remove(bodies.meta[support].shapes.clone());
        bodies.retire(support, false);
        broad.prepare_geometry(&bodies);
        assert_eq!(hits(&broad, &bodies, owner, moved), (0, 0));
    }

    #[test]
    fn rigid_physics_static_tree_tracks_local_edits_and_reuses_leaves() {
        let bounds = |x: f32, z: f32| Bounds { lo: Vec3::new(x, -1.0, z), hi: Vec3::new(x + 1.0, 1.0, z + 1.0) };
        let mut tree = Tree::default();
        let mut entries: Vec<_> = (0..256).map(|id| Some(bounds((id % 16) as f32 * 2.0, (id / 16) as f32 * 2.0))).collect();
        for (id, b) in entries.iter().enumerate() { tree.set(id, b.unwrap()); }
        let allocated = tree.nodes.len();
        for k in 0..180 {
            let id = (k * 73) % entries.len();
            if k % 5 == 0 { tree.remove(id); entries[id] = None; }
            else {
                let b = bounds((k * 3 % 30) as f32, (k * 11 % 31) as f32);
                tree.set(id, b);
                entries[id] = Some(b);
            }
            let region = bounds((k % 17) as f32, (k % 9) as f32).swept(Vec3::splat(4.0), 0.0);
            let mut found = Vec::new();
            tree.overlaps(region, |i| found.push(i));
            found.sort_unstable();
            let expected: Vec<_> = entries.iter().enumerate().filter_map(|(i, b)| b.filter(|b| b.overlaps(region)).map(|_| i)).collect();
            assert_eq!(found, expected);
        }
        assert_eq!(tree.nodes.len(), allocated);
        assert!(tree.nodes[tree.root].height < 16);
    }
}

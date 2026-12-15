//! A pair in one part of a crowd can change the next tick's contacts.
//! Keep gathering and integrating at the normal cadence. Between those
//! operations take only motors whose current sensor columns are clear.
use super::{Bodies, BodyId, Bounds, Controllers, Frame, H, Physics, Rig, State, Step, Walk, floor, motion, record_control, torque};
use crate::world::physics::collide::Pose;
use glam::Vec3;

#[derive(Default)]
pub(in crate::world::physics::humanoid) struct Slices {
    columns: Vec<Column>,
    owners: Vec<bool>,
    lanes: Vec<Lane>,
    pub(super) selected: Vec<(usize, Walk)>,
    goals: Vec<Vec3>,
    #[cfg(test)]
    pub(in crate::world::physics::humanoid) count: usize,
}

#[derive(Clone, Copy)]
enum Lane {
    Open(usize),
    Blocked,
    Direct(BodyId),
}

struct Column {
    rider: Option<usize>,
    resting: bool,
    bounds: Bounds,
}

impl Column {
    // All geometry and any floor rays of this rig fit in the horizontal
    // projection. Test both directions: another rig can stand on this one.
    fn new(index: usize, r: &Rig, b: &Bodies) -> Option<(Self, usize)> {
        let d = r.drive;
        let (_, i, part) = b.slot(d.root)?;
        if !super::eligible_body(b, i, r) || !matches!(d.state, super::RUNNING | super::super::JUMPING | super::super::FREEFALL | super::super::LANDED) {
            return None;
        }
        let pose = Pose { pos: b.pos[i], rot: b.rot_mat[i] };
        let root = pose.compose(b.part_pose[part]);
        let radius = super::sensor_radius(&d);
        let hull = Bounds::walker_column(b, i, pose)?;
        let bounds = hull.join(Bounds { lo: root.pos - Vec3::splat(radius), hi: root.pos + Vec3::splat(radius) });
        Some((Self { rider: Some(index), resting: false, bounds }, part))
    }

    fn obstacle(b: &Bodies, id: BodyId, frame: Frame<'_>) -> Option<Self> {
        let m = &b.meta[id];
        let pose = Pose { pos: b.pos[id], rot: b.rot_mat[id] };
        let mut bounds = Bounds::walker_column(b, id, pose)?;
        if m.prepared {
            // Same linear sweep and rotation bound as Broad::find after
            // a tick. The projection deliberately has no height limit.
            let dt = frame.dt;
            let moved = (b.velocity.linear[id] + frame.gravity * dt) * dt;
            let pad = Vec3::splat(m.radius * (b.velocity.spin[id].length() * dt).min(2.0));
            bounds.lo += moved.min(Vec3::ZERO) - pad;
            bounds.hi += moved.max(Vec3::ZERO) + pad;
            if !moved.is_finite() || !bounds.lo.is_finite() || !bounds.hi.is_finite() { return None; }
        }
        Some(Self { rider: None, resting: !m.prepared, bounds })
    }
}

impl super::Runner {
    // The isolated box is the sole surface in Footprint::sense. No other
    // geometry can supply a tread, wall or slope. The first tick has already
    // sampled the material, so this observation lasts only until emit.
    fn observation(&self, b: &Bodies, r: &Rig) -> Option<floor::Observation> {
        let piece = &b.shapes[self.platform];
        let pose = self.motion.pose.compose(self.root);
        let (point, _) = self.support(pose)?;
        let floor = floor::Surface { body: piece.body, part: piece.part, point, height: point.y,
            normal: Vec3::Y, friction: floor::walking_friction(piece.material), material: r.floor };
        let mut observation = floor::Observation { floor: Some(floor), clear: true, ..Default::default() };
        if r.sensor.pair_margin {
            let local = self.floor_local(pose.pos);
            observation.flat_margin = (self.half.x - local.x.abs()).min(self.half.z - local.z.abs())
                - floor::Footprint::radius(r.drive.size * 0.5);
        }
        Some(observation)
    }
}

impl Slices {
    fn separate(&mut self, b: &Bodies, rigs: &[Rig], loose: bool, frame: Frame<'_>, mixed: &super::mixed::Mixed) -> Option<bool> {
        self.columns.clear();
        let mut can_wake = false;
        self.lanes.clear();
        self.lanes.resize(rigs.len(), Lane::Blocked);
        if loose {
            self.owners.clear();
            self.owners.resize(b.meta.len(), false);
        }
        for (index, r) in rigs.iter().enumerate() {
            if loose && (r.drive.state == super::super::DEAD || r.binding.body.is_some_and(|id| !b.meta[id].prepared)) {
                self.lanes[index] = Lane::Blocked;
                continue;
            }
            if loose && std::mem::replace(&mut self.owners[r.binding.body?], true) { return None; }
            // The mixed guard already proved that none of the held sweeps
            // intersect any other shape or sensor column on this tick. They
            // cannot block another rider or wake a support. Keep them out of
            // both lists while running the original selection for everyone else.
            if mixed.held != 0 && mixed.floor(r.binding.body?).is_some() {
                self.lanes[index] = Lane::Blocked;
                continue;
            }
            let (column, part) = Column::new(index, r, b)?;
            self.lanes[index] = Lane::Open(part);
            self.columns.push(column);
        }
        if loose {
            // Every other moving or resting part is a potential floor, even if its
            // assembly is no longer driven. Rebuild from its current pose on each
            // tick. A contact can invalidate a prediction made at the frame start.
            for (id, m) in b.meta.iter().enumerate() {
                if !m.valid || m.anchored || self.owners[id] { continue; }
                if m.held || m.invalid_rotation || m.visual_parts != 0 { return None; }
                if !b.shapes[m.shapes.clone()].iter().any(|piece| piece.collidable) { continue; }
                self.columns.push(Column::obstacle(b, id, frame)?);
            }
        }
        self.columns.sort_unstable_by(|a, b| a.bounds.lo.x.total_cmp(&b.bounds.lo.x));
        for (index, a) in self.columns.iter().enumerate() {
            for b in &self.columns[index + 1..] {
                if b.bounds.lo.x > a.bounds.hi.x { break; }
                if a.bounds.lo.z <= b.bounds.hi.z && b.bounds.lo.z <= a.bounds.hi.z {
                    // A newly woken support forces a second gather. Do not
                    // hide any rider while an emitted row could wake one.
                    can_wake |= a.resting && b.rider.is_some() || b.resting && a.rider.is_some();
                    if let Some(i) = a.rider { self.lanes[i] = Lane::Blocked; }
                    if let Some(i) = b.rider { self.lanes[i] = Lane::Blocked; }
                }
            }
        }
        Some(can_wake)
    }

    pub(in crate::world::physics::humanoid) fn floor(&self, index: usize) -> Option<BodyId> {
        // Only between selection and solve. Active IDs can visit the rigs in
        // a different order than their slots in the controller.
        if self.selected.is_empty() { return None; }
        match self.lanes[index] {
            Lane::Direct(floor) => Some(floor),
            Lane::Open(_) | Lane::Blocked => None,
        }
    }

    fn solve(&mut self, step: &Step<'_>, packed: bool) {
        let inverse = |w: &Walk| step.b.inv_inertia[w.body];
        let mut start = 0;
        if packed {
            for group in self.selected.as_chunks_mut::<4>().0 {
                let spins = super::angular::torques(group.each_ref().map(|(_, w)| inverse(w)),
                    group.each_ref().map(|(_, w)| w.spin), std::array::from_fn(|i| self.goals[start + i]));
                for ((_, w), spin) in group.iter_mut().zip(spins) { w.spin = spin; }
                start += 4;
            }
        }
        for ((_, w), goal) in self.selected[start..].iter_mut().zip(&self.goals[start..]) {
            w.spin = torque(w.spin, inverse(w), *goal);
        }
        self.selected.retain(|(_, w)| w.spin.is_finite() && w.linear.is_finite());
    }

    pub(super) fn finish(&mut self, b: &mut Bodies, rigs: &mut [Rig], number: u64, check: bool) {
        for (index, w) in self.selected.drain(..) {
            let i = w.body;
            let r = &mut rigs[index];
            if check {
                assert_eq!(b.velocity.linear[i].to_array().map(f32::to_bits), w.linear.to_array().map(f32::to_bits), "slice linear {i} frame {number}");
                assert_eq!(b.velocity.spin[i].to_array().map(f32::to_bits), w.spin.to_array().map(f32::to_bits), "slice spin {i} frame {number}");
                assert_eq!(r.support_speed.map(f32::to_bits), Some(w.support.to_bits()));
                assert!(r.first_observation.is_none() && r.walk_plane.is_none() && r.in_range);
                assert_eq!(r.material_frame, Some(number));
                assert_eq!(r.parts_frame, Some(number));
                assert_eq!(r.own_parts, b.parts[b.meta[i].parts.clone()]);
                assert!(r.held_parts.is_empty());
                assert_eq!(r.feedback.ladder, w.feedback.ladder);
                assert_eq!(r.floor_part, r.sensed_floor);
                assert_eq!(r.floor_part.and_then(|p| b.slot(p)).map(|(_, id, _)| id), Some(w.floor));
                continue;
            }
            // Motors::emit includes direct riders in the support list.
            // Let record_support use the final tick, since a rider can
            // leave this floor before the frame ends.
            record_control(r, &w, number);
            b.meta[i].held = false;
            b.meta[i].constrained = true;
            b.meta[w.floor].constrained = true;
            b.velocity.linear[i] = w.linear;
            b.velocity.spin[i] = w.spin;
        }
    }
}

pub(in crate::world::physics) fn stage(scene: &mut Physics, state: &State, frame: Frame<'_>, sleep_changed: bool) {
    let Some(handle) = &state.humanoids.control else { return };
    if frame.air.is_some() || !scene.sources.only_source() || !scene.bodies.drive_samples.is_empty() { return; }
    let mut controls = handle.borrow_mut();
    let Controllers { rigs, steady, translation, walkers: batch, activity, .. } = &mut *controls;
    if !batch.enabled || batch.pending && batch.mixed.held == 0 || steady.ordinary_rows() || translation.enabled || !batch.per_slice { return; }
    let b = &mut scene.bodies;
    if rigs.is_empty() || sleep_changed && !batch.loose { return; }
    let loose = rigs.len() != b.awake.len() || rigs.len() != activity.awake.len()
        || b.awake.iter().any(|&i| activity.only_rider(i).is_none())
        || b.meta.iter().any(|m| m.valid && !m.anchored && !m.prepared);
    if loose && (!batch.loose || rigs.iter().any(|r| r.drive.state != super::super::DEAD
        && r.binding.body.is_none_or(|i| activity.only_rider(i) != Some(r.id)))) { return; }
    let slices = &mut batch.slices;
    let Some(can_wake) = slices.separate(b, rigs, loose, frame, &batch.mixed) else { return };
    let mut step = Step { state, b, frame, decay: motion::turn_decay(H), platform: None, turned: batch.turned };
    let slice = frame.schedule.slice;
    slices.goals.clear();
    for (index, r) in rigs.iter_mut().enumerate() {
        // Column::new validated the binding and body. Between separation
        // and selection Step holds only shared body access. No gather,
        // rebind or wake can occur until this loop has finished.
        let Lane::Open(part) = slices.lanes[index] else { continue };
        let Some(mut runner) = step.ready(index, r, Some(part)) else { continue };
        let Some(goal) = step.targets::<true, false>(&mut runner, slice) else { continue };
        if !scene.broad.isolated(runner.region, runner.platform) { continue; }
        if can_wake {
            // A sleeping support might be woken by another motor. Supply only
            // this tick's observation. Motors::emit still writes every row and
            // gather sees every body, even if a new contact changes the solve.
            if let Some(stats) = &mut batch.stats { stats.observations += 1; }
            r.first_observation = runner.observation(b, r).map(|floor| (floor, None));
            continue;
        }
        slices.selected.push((index, runner.motion));
        slices.goals.push(goal);
    }
    slices.solve(&step, batch.packed);
    for (index, w) in &slices.selected {
        slices.lanes[*index] = Lane::Direct(w.floor);
        if !batch.check { b.meta[w.body].held = true; }
        if let Some(stats) = &mut batch.stats && !std::mem::replace(&mut stats.seen[*index], true) { stats.direct += 1; }
    }
    #[cfg(test)]
    { slices.count += slices.selected.len(); }
    batch.direct_ticks += slices.selected.len();
}

#[test]
fn walking_batch_clears_support_when_a_rider_leaves_mid_frame() {
    use super::super::{steady::BodyState, tests::{RIG, walking_scene}};
    use crate::{RunContext, world::tests::run};

    let runs = [walking_scene(RunContext::Server), walking_scene(RunContext::Server)];
    for (index, (engine, lua)) in runs.iter().enumerate() {
        let handle = engine.state.borrow().humanoids.control.clone().unwrap();
        handle.borrow_mut().walkers.per_slice = index == 1;
        run(lua, engine, &format!(r#"{RIG}
            -- Keep the frame on the per-tick path with a distant falling part.
            part(workspace, "Drop", Vector3.one, Vector3.new(0, 1000, 80), true)
            floor.Size = Vector3.new(72, 1, 128)
            h:Move(Vector3.xAxis)
            local f = 0
            post:Connect(function()
                f += 1
                if f == 24 then
                    h.WalkSpeed = 1200
                    root.AssemblyLinearVelocity = Vector3.xAxis * 1200
                end
            end)
        "#));
    }
    let mut before = 0;
    for frame in 1..=42 {
        for (engine, lua) in &runs { crate::scheduler::step(lua, engine, None).unwrap(); }
        let a = runs[0].0.state.borrow();
        let b = runs[1].0.state.borrow();
        let controls = b.humanoids.control.as_ref().unwrap().borrow();
        let i = controls.rigs[0].binding.body.unwrap();
        let left = &a.physics.as_ref().unwrap().bodies;
        let right = &b.physics.as_ref().unwrap().bodies;
        if frame == 25 { before = controls.walkers.slices.count; }
        if frame == 26 {
            assert_eq!(controls.walkers.slices.count, before + 1);
            assert!(left.meta[i].support.is_none());
        }
        assert_eq!(BodyState::read(left, i).bits(), BodyState::read(right, i).bits());
        assert_eq!(left.meta[i].support, right.meta[i].support, "frame {frame}");
    }
}

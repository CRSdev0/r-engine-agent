//! Advance an isolated walker after its first ordinary substep has already reproduced
//! the incoming velocity exactly. The remainder of the frame must lie on the same
//! stationary box face, clear of contacts, edges, other mechanisms and changes of input.
use glam::{Mat3, Quat, Vec3};
use crate::{InstanceId, State};
use super::super::{body::{Bodies, BodyId}, broad::Broad, collide::{Pose, Shape}};

#[derive(Clone, Copy)]
pub(super) struct Rider {
    pub body: BodyId,
    pub root: InstanceId,
    pub floor: InstanceId,
    pub size: Vec3,
    pub reach: f32,
    pub turning: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode { Ordinary, Advance, Verify }

#[derive(Clone, Copy)]
pub(super) struct BodyState { position: Vec3, orientation: Quat, linear: Vec3, angular: Vec3 }

impl BodyState {
    pub(super) fn read(b: &Bodies, i: BodyId) -> Self {
        Self { position: b.pos[i], orientation: b.rot[i], linear: b.velocity.linear[i], angular: b.velocity.spin[i] }
    }

    pub(super) fn bits(self) -> ([u32; 3], [u32; 4], [u32; 3], [u32; 3]) {
        (self.position.to_array().map(f32::to_bits), self.orientation.to_array().map(f32::to_bits),
            self.linear.to_array().map(f32::to_bits), self.angular.to_array().map(f32::to_bits))
    }
}

pub(super) struct Steady {
    mode: Mode,
    frame: Option<u64>,
    pub riders: Vec<Rider>,
    expected: Vec<BodyState>,
    pub verified_frames: u64,
}

impl Steady {
    pub fn new() -> Self {
        let mode = match crate::env_track::var(crate::env_track::Key::R_ENGINE_HUMANOID_STEADY).as_deref() {
            Some("0" | "off") => Mode::Ordinary,
            Some("verify") => Mode::Verify,
            _ => Mode::Advance,
        };
        Self { mode, frame: None, riders: Vec::new(), expected: Vec::new(), verified_frames: 0 }
    }

    pub fn first_emission(&mut self, frame: u64) -> bool {
        if self.mode == Mode::Ordinary || self.frame == Some(frame) { return false; }
        self.frame = Some(frame);
        self.riders.clear();
        true
    }

    pub fn ordinary_rows(&self) -> bool { self.mode != Mode::Advance }

    #[cfg(test)]
    pub fn verify(&mut self) { self.mode = Mode::Verify; }

    #[cfg(test)]
    pub fn use_ordinary_solver(&mut self, ordinary: bool) {
        self.mode = if ordinary { Mode::Ordinary } else { Mode::Advance };
    }

    fn check(&mut self, b: &Bodies) {
        if self.expected.is_empty() { return; }
        for (i, expected) in self.expected.drain(..).enumerate() {
            assert_eq!(expected.bits(), BodyState::read(b, i).bits(), "steady Humanoid frame {:?}, body {i}", self.frame);
        }
        self.verified_frames += 1;
    }
}

fn end_position(mut position: Vec3, velocity: Vec3, h: f32, count: usize) -> Vec3 {
    let increment = (velocity + Vec3::ZERO) * h;
    for _ in 0..count { position += increment; }
    position
}

impl Rider {
    fn has_runway(self, b: &Bodies, broad: &Broad, h: f32, remaining: usize) -> bool {
        let Some((_, id, part)) = b.slot(self.root) else { return false };
        let here = Pose { pos: b.pos[id], rot: Mat3::from_quat(b.rot[id]) }.compose(b.part_pose[part]);
        let Some((body_lo, body_hi)) = broad.geometry_bounds(b, id) else { return false };
        // The sensing volume includes the widest possible front probe, the root's
        // footprint and every collidable piece, even on a rig with offset limbs.
        let radial = (self.size.x.max(self.size.z) + self.size.z).max(super::climb::reach(true, true));
        let lo = body_lo.min(here.pos - Vec3::new(radial, self.reach, radial));
        let hi = body_hi.max(here.pos + Vec3::new(radial, self.size.y * 0.5, radial));
        let displacement = end_position(b.pos[id], b.velocity.linear[id], h, remaining) - b.pos[id];
        let lo = lo + displacement.min(Vec3::ZERO);
        let hi = hi + displacement.max(Vec3::ZERO);
        let mut supported = false;
        let mut clear = true;
        broad.visit_floor_geometry(b, id, lo, hi, |piece| {
            if !matches!(piece.floor_geometry, super::super::body::FloorGeometry::Collider)
                || piece.part != self.floor || piece.pose.rot != Mat3::IDENTITY
                || b.inv_mass[piece.body] != 0.0 || b.velocity.linear[piece.body] != Vec3::ZERO || b.velocity.spin[piece.body] != Vec3::ZERO {
                clear = false;
                return;
            }
            if let Shape::Box { half } = &piece.shape {
                let min = piece.pose.pos - *half;
                let max = piece.pose.pos + *half;
                supported = min.x < lo.x && hi.x < max.x && min.z < lo.z && hi.z < max.z && max.y < body_lo.y;
            }
        });
        clear && supported
    }
}

/// Called after ordinary integration, so pending impulses have reached the bodies and
/// the actual solver has tested the floor once. Verification runs the remaining
/// ordinary substeps and compares every body's pose and velocities, including sleepers.
pub(in crate::world::physics) fn after_substep(state: &State, b: &mut Bodies, broad: &Broad, h: f32, substep: usize, steps: usize) -> bool {
    let Some(handle) = &state.humanoids.control else { return false };
    let mut controls = handle.borrow_mut();
    let super::Controllers { rigs, steady, .. } = &mut *controls;
    if steady.mode == Mode::Verify && substep + 1 == steps { steady.check(b); }
    if substep != 0 || steps <= 1 || steady.frame != Some(state.sched.frame)
        || steady.riders.is_empty() || steady.riders.len() != b.awake.len() || !broad.pairs.is_empty() || !broad.held.is_empty() || !broad.touch_pairs.is_empty() { return false; }
    let speed = b.velocity.linear[steady.riders[0].body];
    let remaining = steps - 1;
    if !steady.riders.iter().all(|rider| {
        let i = rider.body;
        let m = &b.meta[i];
        // A nonzero round-off velocity can still leave the vertical coordinate
        // unchanged. The ordinary step must reproduce both input bits in that case.
        m.prepared && m.valid && !m.invalid_rotation && m.stride == 1 && m.through == substep + 1
            && m.constrained && !m.contact && !m.held && !m.first
            && b.pos[i].y.to_bits() == m.start.y.to_bits()
            && b.rot[i] == m.start_rot && b.velocity.spin[i].to_array().map(f32::to_bits) == [0; 3]
            && m.last_spin.to_array().map(f32::to_bits) == [0; 3]
            && b.velocity.linear[i] == speed && speed.to_array().map(f32::to_bits) == m.last_linear.to_array().map(f32::to_bits)
            && b.correction.linear[i] == Vec3::ZERO && b.correction.spin[i] == Vec3::ZERO
    }) { return false; }
    broad.prepare_geometry(b);
    if !steady.riders.iter().all(|rider| rider.has_runway(b, broad, h, remaining)) { return false; }
    if steady.mode == Mode::Verify {
        steady.expected.extend((0..b.pos.len()).map(|i| BodyState::read(b, i)));
        for rider in &steady.riders {
            let body = &mut steady.expected[rider.body];
            body.position = end_position(body.position, body.linear, h, remaining);
        }
        return false;
    }
    for rider in &steady.riders {
        let i = rider.body;
        if let Some(rig) = rider.turning { rigs[rig].turning.skip_straight(remaining); }
        b.pos[i] = end_position(b.pos[i], b.velocity.linear[i], h, remaining);
        b.meta[i].through = steps;
        b.place_shapes(i);
    }
    true
}

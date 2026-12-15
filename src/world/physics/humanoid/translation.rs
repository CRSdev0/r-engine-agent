//! In both six-tick-birth FUZZ takes, seed 8 held its height during pairs of
//! force updates. Seed 163 used four separate advances when its sharp turn began.
use glam::Vec3;
use crate::{InstanceId, State};
use super::{BodyId, Rig, RUNNING, Step, activity::Activity, floor::Observation};

#[derive(Clone, Copy)]
struct Opening {
    body: BodyId,
    root: InstanceId,
    floor: InstanceId,
    closing_tick: usize,
    centre: Vec3,
    root_y: f32,
}

impl Opening {
    fn continues(self, body: BodyId, root: InstanceId, floor: InstanceId, tick: usize, centre: Vec3, movement: Vec3) -> bool {
        self.closing_tick == tick && self.body == body && self.root == root && self.floor == floor
            && self.centre + movement == centre
    }
}

#[derive(Default)]
pub(super) struct Groups {
    pub enabled: bool,
    riders: Vec<Rider>,
    qualified_tick: Option<usize>,
}

#[derive(Default)]
pub(super) struct Rider {
    open: Option<Opening>,
    closed: Option<Opening>,
    impulse_frame: Option<u64>,
    fast_walk: Option<FastWalk>,
    settling_after_resize: bool,
}

struct FastWalk {
    body: BodyId,
    root: InstanceId,
    floor: InstanceId,
    next_tick: usize,
    minimum_end: usize,
}

impl Groups {
    pub fn from_environment() -> Self {
        Self { enabled: crate::env_track::var(crate::env_track::Key::R_ENGINE_HUMANOID_PAIRED_TRANSLATION).as_deref() == Some("1"), ..Self::default() }
    }

    pub fn added(&mut self, count: usize) {
        if self.enabled { self.riders.resize_with(count, Rider::default); }
    }

    pub fn removed(&mut self, index: usize) {
        if index < self.riders.len() { self.riders.swap_remove(index); }
    }

    pub fn rider(&mut self, index: usize) -> Option<&mut Rider> { self.riders.get_mut(index) }

    pub fn prepare(&mut self, step: &Step<'_>, activity: &Activity, slots: &[usize], rigs: &mut [Rig]) -> bool {
        let qualified = independent(step, activity, slots, rigs);
        self.qualified_tick = qualified.then_some(step.fine_tick());
        qualified
    }
}

/// A second controller can apply a row to this rider through its floor, even
/// across the HipHeight gap. Check all prospective dynamic endpoints before
/// sampling a held height. Emission consumes these same observations.
fn independent(step: &Step<'_>, activity: &Activity, slots: &[usize], rigs: &mut [Rig]) -> bool {
    for &id in &activity.awake {
        let rig = &mut rigs[slots[id.index as usize]];
        let Some(body) = rig.binding.body else { return false };
        if activity.only_rider(body) != Some(id) || !step.uncoupled(body)
            || !rig.drive.driven() || !step.cadence(body).first_slice { return false; }
        let Some(pose) = step.part_pose(rig.drive.root) else { return false };
        let (observation, ladder) = rig.first_observation.unwrap_or_else(|| rig.observe(step, body, pose));
        rig.first_observation = Some((observation, ladder));
        if observation.floor.is_some_and(|floor| step.inverse_mass(floor.body) != 0.0)
            || ladder.is_some_and(|face| step.inverse_mass(face.body) != 0.0) { return false; }
    }
    true
}

impl Rider {
    pub fn height_changed(&mut self, previous: f32, current: f32) {
        // The slow and sharp turn controls displaced the suspension by up to 0.2 stud.
        // The two standing-onset recordings selected different rates after a 0.25-stud
        // rise. Leave larger changes on their ordinary suspension until it settles.
        let rounding = f32::EPSILON * previous.abs().max(current.abs());
        if (current - previous).abs() > 0.2 + rounding { self.settling_after_resize = true; }
    }

    /// Returns the height for the spring and, on an isolated floor, whether
    /// walking permits paired yaw updates. A sharp turn may still request singles.
    pub fn sample(&mut self, step: &Step<'_>, body: BodyId, r: &mut Rig, observation: Option<Observation>,
        pose: super::Pose, velocity: Vec3) -> (f32, Option<bool>) {
        self.closed = None;
        let previous = self.open.take();
        let last_walk = self.fast_walk.take();
        let ordinary = (pose.pos.y, None);
        if step.incoming_impulse(body).is_some() { self.impulse_frame = Some(step.state.sched.frame); }
        let Some(observation) = observation else { return ordinary };
        let Some(s) = observation.floor else { return ordinary };
        let drive = r.drive;
        let moving_speed = velocity.with_y(0.0).length();
        let travel = moving_speed.max(drive.speed) * (2.0 * step.dt);
        if drive.state != RUNNING || !drive.can_support || r.launch_pending || r.saw_air || r.touchdown_brake
            || pose.rot.y_axis.y != 1.0 || s.normal != Vec3::Y || !observation.clear || observation.possible_ladder
            || observation.flat_margin <= travel || pose.pos.y - s.height > drive.material_reach(r.in_range)
            || !step.uncoupled(body) || step.inverse_mass(s.body) != 0.0
            || step.velocities(s.body) != (Vec3::ZERO, Vec3::ZERO) || self.impulse_frame == Some(step.state.sched.frame)
            || !step.adaptive_translation() { return ordinary; }
        if self.settling_after_resize {
            let error = drive.clearance - (pose.pos.y - s.height);
            let next = super::motion::support_speed(error, velocity.y, step.dt);
            let dt = 2.0 * step.dt;
            if pose.pos.y + dt * velocity.y != pose.pos.y || pose.pos.y + dt * next != pose.pos.y {
                return ordinary;
            }
            self.settling_after_resize = false;
        }
        let tick = step.fine_tick();
        let starts_pair = step.starts_translation_pair(body);
        // At WalkSpeed 21 the axis and diagonal goals reached 21, while the
        // normalized 26.565-degree goal rounded below it (walking-rate-endpoints).
        const FINE_SPEED: f32 = 21.0;
        let fast_goal = drive.walk.velocity(drive.speed).length() >= FINE_SPEED;
        let active = last_walk.filter(|w| w.body == body && w.root == drive.root && w.floor == s.part && w.next_tick == tick);
        // Both early stops and 24-to-16 changes held the first 60 ticks. On a
        // late change the next frame used two singles before its first pair.
        let minimum_end = match active {
            Some(w) if tick < w.minimum_end || fast_goal || moving_speed > FINE_SPEED || !starts_pair => Some(w.minimum_end),
            None if fast_goal => Some(tick + 60),
            _ => None,
        };
        self.fast_walk = minimum_end.map(|minimum_end| FastWalk { body, root: drive.root, floor: s.part, next_tick: tick + 1, minimum_end });
        let walk_pairs = self.fast_walk.is_none();
        let heading = drive.walk.direction.with_y(0.0).normalize_or_zero();
        if drive.rotates && heading != Vec3::ZERO {
            let forward = -pose.rot.z_axis;
            let angle = forward.cross(heading).y.atan2(forward.dot(heading));
            // A high turn keeps single position advances even on the HipHeight write itself.
            if !r.turning.paired_on_floor(step.state.sched.frame, angle) { return (pose.pos.y, Some(walk_pairs)); }
        }
        if !walk_pairs { return (pose.pos.y, Some(false)); }
        let centre = step.centre(body);
        // The intermediate ordinary pose stays visible to collisions. A change of
        // support, script pose, or coupled velocity abandons the open group.
        if let Some(open) = previous && open.continues(body, drive.root, s.part, tick, centre, velocity * step.dt) {
            self.closed = Some(open);
            return (open.root_y, Some(true));
        }
        if starts_pair {
            self.open = Some(Opening { body, root: drive.root, floor: s.part, closing_tick: tick + 1,
                centre, root_y: pose.pos.y });
        }
        (pose.pos.y, Some(true))
    }
}

pub(in crate::world::physics) fn enabled(state: &State) -> bool {
    state.humanoids.control.as_ref().is_some_and(|handle| handle.borrow().translation.enabled)
}

pub(in crate::world::physics) fn completed(state: &State, body: BodyId, tick: usize) -> Option<Vec3> {
    let c = state.humanoids.control.as_ref()?.borrow();
    if c.translation.qualified_tick != Some(tick) { return None; }
    let id = c.activity.only_rider(body)?;
    let index = c.slots[id.index as usize];
    let group = c.translation.riders.get(index)?.closed?;
    (group.closing_tick == tick && group.body == body).then_some(group.centre)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanoid_translation_rejects_a_replaced_support_or_written_pose_and_velocity() {
        let root = InstanceId { index: 17, generation: 1 };
        let floor = InstanceId { index: 13, generation: 1 };
        let group = Opening { body: 3, root, floor, closing_tick: 17, centre: Vec3::new(1.0, 3.0, 0.0), root_y: 3.0 };
        let h = 1.0 / 240.0;
        let velocity = Vec3::X * 12.0;
        let reached = group.centre + velocity * h;
        assert!(group.continues(3, root, floor, 17, reached, velocity * h));
        assert!(!group.continues(3, root, root, 17, reached, velocity * h));
        assert!(!group.continues(3, root, floor, 18, reached, velocity * h));
        assert!(!group.continues(3, root, floor, 17, reached + Vec3::Y, velocity * h));
        assert!(!group.continues(3, root, floor, 17, reached, (velocity + Vec3::Z) * h));
    }
}

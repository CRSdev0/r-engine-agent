use glam::Vec3;
use super::super::rows::{Row, Step};
use super::axes::{At, Axes, Pair};
use super::properties::Props;
use crate::{InstanceId, NameId, State};
use crate::world::frame;

pub(super) struct Rocket {
    pub target: Option<InstanceId>,
    cframe: NameId,
    gravity: NameId,
    offset: Vec3,
    radius: f32,
    thrust: f32,
    speed: f32,
    cartoon: f32,
    turn_p: f32,
    turn_d: f32,
}

#[derive(Default)]
pub(super) struct Flight {
    pub reached: bool,
    checked_frame: Option<u64>,
}

impl Flight {
    pub fn check_after_frame(&mut self, frame: u64) -> bool { self.checked_frame.replace(frame) != Some(frame) }
    pub fn reset(&mut self, reached: bool) { *self = Self { reached, ..Self::default() }; }
}

impl Rocket {
    pub fn read(p: &Props<'_>) -> Self {
        let k = p.k;
        // Both 0.747 rocket-loaded-roll takes gave identical velocities at MaxSpeed 0,
        // 0.25, 0.5 and 1 throughout the 24-frame run. The getter retains the authored value.
        let speed = p.number(k.max_speed).max(1.0);
        Self { target: p.reference(k.target), cframe: k.cframe, gravity: p.r.name_id("Gravity").unwrap_or(NameId::MAX),
            offset: p.vector(k.target_offset), radius: p.number(k.target_radius).max(0.0),
            thrust: p.number(k.max_thrust).max(0.0), speed, cartoon: p.number(k.cartoon).clamp(0.0, 1.0),
            turn_p: p.number(k.turn_p), turn_d: p.number(k.turn_d) }
    }

    fn published_goal(&self, state: &State) -> Vec3 {
        self.target.filter(|&id| state.dom.get(id).is_some()).map_or(self.offset, |id| {
            frame::affine_of(state.dom.raw_get(id, self.cframe)).transform_point3(self.offset)
        })
    }

    pub fn reached_after_step(&self, state: &State, part: InstanceId) -> bool {
        if state.dom.get(part).is_none() { return false; }
        let frame = frame::affine_of(state.dom.raw_get(part, self.cframe));
        frame.matrix3.is_finite() && self.published_goal(state).distance_squared(frame.translation.into()) <= self.radius * self.radius
    }

    pub fn emit(&self, step: &Step<'_>, rows: &mut Vec<Row>, pair: Pair, dt: f32, flight: &mut Flight) -> bool {
        // Studio 0.747 rocket-propulsion: nil Target made TargetOffset a world point; the same
        // point relative to an anchored target gave the same motion. Changing radius affected only the signal.
        let goal = match self.target {
            None => self.offset,
            Some(part) => step.part_pose(part).map_or_else(|| self.published_goal(step.state), |pose| pose.pos + pose.rot * self.offset),
        };
        let a = pair.driven;
        let delta = goal - a.pose.pos;
        // All three coincident-target arms lost their parents without ReachedTarget in both
        // zero-budget takes, including the moving body and the CartoonFactor-one control.
        let Some(direction) = delta.try_normalize() else {
            step.invalidate_rotation_at_writeback(a.body);
            return false;
        };
        let forward = -a.pose.rot.z_axis;
        let motion = Axes { pair, at: At::Centre, reaction: false };
        let workspace = step.state.collection.departures.workspace();
        let g = Vec3::NEG_Y * workspace.and_then(|id| step.state.dom.number(id, self.gravity)).unwrap_or(196.2) as f32;
        // The first driven frame moved the strong cube 0.13888891 stud at 8.33333397 studs/s.
        // Apply the full physical-step impulse at its first numeric slice.
        // Studio 0.749 NextGen rocket-wedge (FUZZ 1172), 0.2 x 0.2 x 1 CornerWedge: with steering on,
        // the centre of mass moved faster than with thrust alone by about spin x (centre - origin):
        // frame 1 (0.308, 0.093, 0.021) stud/s against (0.366, 0.122, 0.025) for the end-of-frame spin.
        // Thrust alone and a block (centre at the origin) matched r-engine exactly, so the thrust reads the
        // velocity of the part's origin.
        let velocity = if step.next_generation {
            a.linear + a.spin.cross(a.pose.pos - a.centre)
        } else { a.linear };
        let demand = self.thrust_fraction(direction, velocity, g, step.inverse_mass(a.body));
        motion.apply_force(rows, demand * self.thrust * dt);

        // Studio 0.747 rocket-propulsion: the gravity pulse fits the normalized blend of
        // the thrust direction and the goal direction. On the fixed target the measured
        // acceleration RMS was 0.00000491 rad/s² or lower across four thrust and speed settings.
        // In the Adaptive terminal step, the dimensionless components fell from two
        // float32 epsilons to half an epsilon. Fixed stayed above that band.
        let thrust_direction = if demand.abs().max_element() <= f32::EPSILON { Vec3::ZERO } else { demand.normalize() };
        let Some(aim) = thrust_direction.lerp(direction, self.cartoon).try_normalize() else {
            step.invalidate_rotation_at_writeback(a.body);
            return false;
        };
        // In rocket-steering, zero, 0.001, 0.25, 1, 4 and 16 MaxTorque gave identical
        // yaw at TurnP 1024. Mass, density and the tested cuboid dimensions preserved the
        // free angular response. The cube sine fit had 0.00000119 rad/s² held-out RMS.
        // The compound 2 × 4 × 6 arm retained roll about the forward axis. With CORE’s
        // angular-momentum update, transverse damping fit take B to 0.000611 rad/s² RMS.
        let steering_spin = a.spin - forward * forward.dot(a.spin);
        let turn = (self.turn_p * forward.cross(aim) - self.turn_d * steering_spin) / 19.0;
        // Studio 0.749 NextGen rocket-wedge: steering alone spun the CornerWedge (0.42, -2.27, 1.96) rad/s
        // on frame 1. The full inertia gives (0.54, -2.16, -0.004); the diagonal of its body-frame
        // inertia gives (0.45, -2.26, 1.97), error 1.97 -> 0.033 rad/s. The diagonal is read in the
        // part's own axes: in the body's creation frame a block born turned (FUZZ r1214-block) has
        // products, and dropping those moved it 0.006 -> 0.066 stud from Studio.
        let impulse = if step.next_generation {
            step.diagonal_angular_impulse(a.body, a.pose.rot, turn * dt)
        } else { step.angular_impulse(a.body, turn * dt) };
        Axes { at: At::Angular, ..motion }.apply_force(rows, impulse);
        let entered = !flight.reached && delta.length_squared() <= self.radius * self.radius;
        flight.reached |= entered;
        entered
    }

    fn thrust_fraction(&self, direction: Vec3, velocity: Vec3, gravity: Vec3, inverse_mass: f32) -> Vec3 {
        let acceleration = self.thrust * inverse_mass;
        if acceleration <= 0.0 { return Vec3::ZERO; }
        // Studio 0.747 rocket-propulsion: eleven translating arms, including the gravity pulse
        // and a diagonal reversal. Max held-out RMS was 0.000203 studs/s² after re-firing.
        // Both horizontal components reached the acceleration cap together. ThrustP and ThrustD
        // variants followed the same curves. Work in units of MaxThrust to avoid dividing by mass.
        let weight = gravity / acceleration;
        let request = if weight.length_squared() <= 1.0 {
            let along = direction.dot(weight);
            direction * (along + (1.0 - weight.length_squared() + along * along).max(0.0).sqrt()) - weight
        } else {
            -weight.normalize_or_zero()
        };
        let demand = request - velocity.normalize_or_zero() * (velocity.length_squared() / (self.speed * self.speed));
        demand.clamp(Vec3::NEG_ONE, Vec3::ONE)
    }
}

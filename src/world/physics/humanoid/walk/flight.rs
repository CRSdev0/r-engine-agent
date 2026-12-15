//! A rider the whole-frame step takes uses its free flight for one thing: the sweep of the first tick, which shows that nothing else
//! is near. A sweep around that flight shows the same, so the flight itself waits here and is flown only when the frame turns out to
//! need it: before the first ordinary gather, with the same inputs (`R_ENGINE_WALK_FLIGHT=0` flies every one at once).
use glam::{Quat, Vec3};
use crate::{State, world::gravity};
use super::{Bodies, BodyId, RUNNING};
use gravity::{Body, FlightDrift, FlightRules, Input, Motion};

/// Slower riders can come to rest, and a sleeping body keeps its last flight: sleep::LINEAR is 0.325 studs/s, and half a second below
/// it comes first.
const MOVING: f32 = 1.0;
/// The most a rider's sweep may turn in the frame, radians: Bounds::walker stops growing at 2.
const TURN: f32 = 0.5;

struct Waiting {
    id: BodyId,
    body: Body,
    intervals: [(usize, usize); 3],
}

pub(in crate::world::physics) struct Flights {
    enabled: bool,
    riders: Vec<bool>,
    waiting: Vec<Waiting>,
}

impl Flights {
    pub fn new() -> Self {
        let enabled = crate::env_track::var(crate::env_track::Key::R_ENGINE_WALK_FLIGHT).as_deref() != Some("0");
        Self { enabled, riders: Vec::new(), waiting: Vec::new() }
    }

    /// Before a frame's first prepare: the bodies whose flights may wait. `open`: the whole-frame step will look at this frame.
    pub fn expect(&mut self, state: &State, b: &Bodies, open: bool) {
        self.riders.clear();
        let Some(handle) = state.humanoids.control.as_ref().filter(|_| open && self.enabled) else { return };
        let controls = handle.borrow();
        if !controls.walkers.enabled || controls.steady.ordinary_rows() || controls.translation.enabled
            || controls.activity.awake.len() != b.awake.len() { return; }
        self.riders.resize(b.meta.len(), false);
        for r in &controls.rigs {
            if r.drive.state == RUNNING && r.drive.walk.scaled() != Vec3::ZERO
                && let Some(i) = r.binding.body.filter(|&i| i < b.meta.len()) { self.riders[i] = true; }
        }
    }

    pub fn rides(&self, id: BodyId) -> bool { self.riders.get(id).copied().unwrap_or(false) }

    /// Leaves the flight of `id` for later: a motion whose sweep holds it, and the velocities the flight starts from. None: fly it now.
    /// `span`: the frame's length and the length of its ticks, in seconds.
    pub fn wait(&mut self, (id, body): (BodyId, Body), input: Input, radius: f32, intervals: [(usize, usize); 3], span: [f32; 2], g: Vec3)
        -> Option<(Motion, Vec3, Vec3)> {
        let v = input.linear;
        if g.y > 0.0 || v.length_squared() < MOVING * MOVING { return None; }
        let (inverse, momentum) = gravity::flight_momentum(&body, input.spin)?;
        // The turn keeps its momentum, so its spin stays below the inverse inertia's norm times it. The thousandth is for rounding.
        // A rise is added as if it were turn: the sweep grows by twice it, and below the start only the fall counts.
        let norm = (inverse.x_axis.length_squared() + inverse.y_axis.length_squared() + inverse.z_axis.length_squared()).sqrt();
        let spin = norm * momentum.length() * 1.001 + 2.0 * v.y.max(0.0) / radius;
        // (one step over the whole frame falls furthest)
        let dt = span[0].max(span[1]);
        let moved = (v + g * dt) * dt;
        let held = spin * dt <= TURN && moved.is_finite();
        if !held { return None; }
        self.waiting.push(Waiting { id, body, intervals });
        let bound = Motion { linear: v, omega: Vec3::X * spin, moved, single_position: None, turn: Quat::IDENTITY, centre: None,
            rotation: None, root_position: None };
        Some((bound, v, inverse * momentum))
    }

    /// The frame took every rider whole.
    pub fn discard(&mut self) { self.waiting.clear(); }

    /// The flights that waited, as prepare flies them.
    pub fn fly(&mut self, b: &mut Bodies, g: Vec3) {
        for w in self.waiting.drain(..) {
            let m = &mut b.meta[w.id];
            let input = Input { linear: m.last_linear, spin: m.last_spin, first: m.first, ..Input::default() };
            let prediction = fly(input, w.body, w.intervals, g);
            debug_assert_eq!(b.velocity.spin[w.id].to_array().map(f32::to_bits), prediction.2.to_array().map(f32::to_bits));
            (m.predicted, b.velocity.linear[w.id], b.velocity.spin[w.id]) = prediction;
        }
    }
}

fn fly(input: Input, body: Body, intervals: [(usize, usize); 3], g: Vec3) -> (Motion, Vec3, Vec3) {
    let mut ticks = intervals.into_iter().flat_map(|(stride, count)| std::iter::repeat_n(stride, count));
    gravity::flight_steps::<true>(input, Some(body), (|_: Quat, _: Vec3| g, |_: Quat, _: Vec3, _: f32| None), None,
        &mut FlightDrift::default(), FlightRules::default(), |_, _| Some((ticks.next()? as f32 / 240.0, 0.0)))
}

#[test]
fn walking_batch_waiting_flights_stay_inside_their_sweep() {
    use glam::Mat3;
    use super::H;
    // Tilted turns of a body with very unequal moments, over every mix of strides a 60 Hz frame can have.
    let mut flights = Flights { enabled: true, riders: Vec::new(), waiting: Vec::new() };
    let g = Vec3::NEG_Y * 196.2;
    let mut waited = 0;
    for k in 0..4000u32 {
        let at = |n: u32, scale: f32| ((k + 1).wrapping_mul(2_654_435_761).rotate_left(n) % 2001) as f32 * 0.001 * scale - scale;
        let axes = Mat3::from_quat(Quat::from_xyzw(at(3, 1.0), at(7, 1.0), at(11, 1.0), 1.0).normalize());
        let inertia = axes * Mat3::from_diagonal(Vec3::new(4.0, 40.0, 90.0)) * axes.transpose();
        let input = Input { linear: Vec3::new(at(1, 40.0), at(5, 2.0), at(9, 40.0)),
            spin: Vec3::new(at(13, 1.0), at(17, 1.0), at(21, 1.0)), ..Input::default() };
        let body = Body { mass: 12.6, centre: Vec3::ZERO, inertia };
        let intervals = [[(4, 1), (4, 0), (4, 0)], [(1, 4), (4, 0), (4, 0)], [(2, 1), (1, 2), (4, 0)]][(k % 3) as usize];
        let Some((bound, linear, spin)) = flights.wait((0, body), input, 3.0, intervals, [4.0 * H; 2], g) else { continue };
        waited += 1;
        let flown = fly(input, body, intervals, g);
        let bits = |v: Vec3| v.to_array().map(f32::to_bits);
        assert_eq!((bits(linear), bits(spin)), (bits(flown.1), bits(flown.2)), "start {k}");
        assert!(flown.0.omega.length() <= bound.omega.length(), "turn {k}");
        // Bounds::walker pads by the radius times the turn: what the bound adds to the flight's own pad must hold the rise.
        let pad = 3.0 * (bound.omega.length() - flown.0.omega.length()) * 4.0 * H + 1.0e-5;
        let (lo, hi) = (bound.moved.min(Vec3::ZERO) - pad, bound.moved.max(Vec3::ZERO) + pad);
        let moved = flown.0.moved;
        assert!(moved.cmpge(lo).all() && moved.cmple(hi).all(), "sweep {k}: {moved:?} outside {lo:?} {hi:?}");
    }
    assert!(waited > 1000, "{waited}");
}

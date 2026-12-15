use super::{Coordinate, Inputs, Limits, Pair, Rows};
use super::geometry::Scalar;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct BallSocket {
    cone: Option<(f32, f32)>,
    twist: Option<Limits>,
    friction: f32,
}

impl BallSocket {
    /// A cone limit (twist limits need one).
    pub fn limits_enabled(&self) -> bool { self.cone.is_some() }

    pub fn read(input: &Inputs<'_>) -> Self {
        let keys = input.keys;
        let cone = input.cone(keys.hinge_stops.upper);
        // Studio 0.747, control-edge-cases: twist alone allowed 546.8–552.6 degrees.
        // With both switches, the +25 degree stop held at 25.71–26.00 degrees.
        let twist = cone.and_then(|_| input.limits(keys.twist_stops, true));
        Self { cone, twist, friction: input.number(keys.friction).max(0.0) }
    }

    pub fn emit(&self, pair: &Pair, rows: &mut Rows<'_>) {
        pair.pin(rows);
        if let Some((angle, bounce)) = self.cone {
            pair.cone(angle, bounce, rows);
        }
        if let Some(stops) = self.twist {
            let axis = Coordinate::twist(pair);
            stops.emit(&axis, pair, rows);
        }
        // Studio 0.747, joint-axes: 8 torque removes 1.50 rad/s² on the mass-8
        // cube and 0.75 on mass 16. The budget acts against relative spin.
        if self.friction > 0.0 && let Some(direction) = pair.relative_spin().try_normalize() {
            let budget = self.friction * pair.dt;
            let mut row = pair.angular(direction);
            row.min_impulse = -budget;
            row.max_impulse = budget;
            if pair.next_generation { rows.scalar(row, Scalar::Friction); } else { rows.push(row); }
        }
    }
}

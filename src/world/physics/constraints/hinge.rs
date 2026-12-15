use super::{Coordinate, Inputs, Limits, Pair, Drive, Rows};

// Studio 0.747, driven-joints: a 4 rad/s axial launch survives, while the
// perpendicular spin vanishes. An accumulated 231.351 degrees reads -128.649.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Hinge {
    drive: Drive,
    stops: Option<Limits>,
}

impl Hinge {
    pub fn limits_enabled(&self) -> bool { self.stops.is_some() }

    /// A hinge with no motor, servo or limits: a Rotate's (articulated.rs `Kind::Rotate`).
    pub fn free() -> Self { Self { drive: Drive::Free, stops: None } }

    /// A hinge whose turn is held: a motor at zero speed with no torque or acceleration limit (articulated.rs `Kind::DrivenRotate`).
    pub fn held() -> Self {
        Self { drive: Drive::Motor { velocity: 0.0, effort: f32::INFINITY, acceleration: f32::INFINITY }, stops: None }
    }

    pub fn read(input: &Inputs<'_>) -> Self {
        Self { drive: input.drive(input.keys.hinge, true), stops: input.limits(input.keys.hinge_stops, true) }
    }

    pub fn emit(&self, pair: &Pair, rows: &mut Rows<'_>) {
        pair.pin(rows);
        let reference = pair.frames[0].rot;
        pair.align_axis(reference, rows);
        if self.drive != Drive::Free || self.stops.is_some() {
            let axis = Coordinate::angle(pair, reference);
            axis.drive(pair, self.drive, self.stops, rows);
        }
    }
}

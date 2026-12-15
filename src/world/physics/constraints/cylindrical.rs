use glam::Mat3;
use super::{Coordinate, Drive, Inputs, Limits, Pair, Rows, prismatic::Prismatic};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Cylindrical {
    slide: Prismatic,
    twist: Drive,
    stops: Option<Limits>,
    inclination: Mat3,
}

pub(super) fn inclination(angle: f32) -> Mat3 { Mat3::from_rotation_z(angle.to_radians()) }

impl Cylindrical {
    pub fn read(input: &Inputs<'_>) -> Self {
        Self { slide: Prismatic::read(input), twist: input.drive(input.keys.cylinder, true),
            stops: input.limits(input.keys.cylinder_stops, true), inclination: inclination(input.number(input.keys.inclination)) }
    }

    pub fn emit(&self, pair: &Pair, rows: &mut Rows<'_>) {
        // Studio 0.747, driven-joints: at 30 degrees the settled 4 rad/s motor
        // gives world spin (3.46410,2,0); the 2 studs/s slider still follows A0.X.
        pair.rail(rows);
        let reference = pair.frames[0].rot * self.inclination;
        pair.align_axis(reference, rows);
        self.slide.actuate(pair, rows);
        if self.twist != Drive::Free || self.stops.is_some() {
            Coordinate::angle(pair, reference).drive(pair, self.twist, self.stops, rows);
        }
    }
}

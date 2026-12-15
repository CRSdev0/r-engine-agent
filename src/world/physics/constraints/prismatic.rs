use super::{Coordinate, Drive, Inputs, Limits, Pair, Rows};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Prismatic {
    drive: Drive,
    stops: Option<Limits>,
}

impl Prismatic {
    pub fn read(input: &Inputs<'_>) -> Self {
        Self { drive: input.drive(input.keys.slide, false), stops: input.limits(input.keys.slide_stops, false) }
    }

    pub fn emit(&self, pair: &Pair, rows: &mut Rows<'_>) {
        pair.rail(rows);
        pair.lock_rotation(rows);
        self.actuate(pair, rows);
    }

    pub fn actuate(&self, pair: &Pair, rows: &mut Rows<'_>) {
        // Studio 0.747, driven-joints: (4,2,0) becomes (4,0,0), a force of
        // 16 accelerates mass 8 at 2 studs/s², and changing Size has no effect.
        // The opposed-rail take follows Attachment0 even at a primary-axis dot of −0.988.
        if self.drive != Drive::Free || self.stops.is_some() {
            let axis = Coordinate::slide(pair);
            axis.drive(pair, self.drive, self.stops, rows);
        }
    }
}

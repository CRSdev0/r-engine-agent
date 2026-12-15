use super::{Pair, Rows};

pub(super) fn emit(pair: &Pair, rows: &mut Rows<'_>) {
    let axis = pair.frames[0].rot.x_axis;
    let mut row = pair.rail_row(axis);
    row.error = Some(pair.gap().dot(axis));
    // At 0.125 to 4 studs of offset, plane-offset-clock recovers 250/251 of
    // the offset on the first mature solve in both Studio 0.749 takes.
    row.position_cap = Some(f32::INFINITY);
    rows.push(row);
}

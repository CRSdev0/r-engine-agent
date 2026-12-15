use super::{Pair, Rows};
use super::super::rows::Row;
use super::distance::{idle_limit, idle_limits_on, upper_stop};
use super::super::rows::Logged;
use glam::Vec3;

pub(super) const MIN_LENGTH: f32 = 0.2;

pub(super) fn install_length(engine: &crate::Engine) {
    let reflection = &engine.reflection;
    let (Some(class), Some(length)) = (reflection.class_id("RodConstraint"), reflection.name_id("Length")) else { return };
    // Both 0.749 rod-mass-and-grade takes read 0.200000003 on writes
    // from zero through 0.2. A 0.21-stud setting reads 0.209999993.
    let stored = |state: &crate::State, value: f64| {
        if state.physics.as_ref().is_some_and(|scene| scene.next_generation()) && value < f64::from(MIN_LENGTH) {
            f64::from(MIN_LENGTH)
        } else { value }
    };
    let mut behaviors = engine.behaviors.borrow_mut();
    behaviors.add_getter(class, length, crate::services::getter(move |_, engine, id| {
        let state = engine.state.borrow();
        Ok(mlua::Value::Number(stored(&state, state.dom.number(id, length).unwrap_or_default())))
    }));
    behaviors.add_setter(class, length, std::rc::Rc::new(move |lua, engine, id, value| {
        let property = engine.reflection.class_property(class, length).expect("reflected rod length");
        let mut value = crate::lua::convert::coerce(lua, engine, property, &value)?;
        let mut state = engine.state.borrow_mut();
        if let crate::value::Value::Number(number) = &mut value { *number = stored(&state, *number); }
        crate::instance::raw_set(&mut state, &engine.reflection, &engine.hooks.borrow(), id, length, value);
        Ok(())
    }));
}

impl Pair {
    fn rod_cone(&self, axis: Vec3, end: usize, limit: f32) -> Option<Row> {
        let sign = if end == 0 { 1.0 } else { -1.0 };
        let direction = sign * axis;
        let reference = self.frames[end].rot.x_axis;
        let cross = reference.cross(direction);
        let cosine = reference.dot(direction).clamp(-1.0, 1.0);
        if cosine > limit.cos() { return None; }
        let turn = cross.try_normalize()?;
        let mut row = self.point(sign * turn.cross(direction));
        // In the rod-cones captures, changing rod length from 2 to 4 to 8
        // preserves the ratio of transverse speed to angular speed at the stop.
        row.jacobian[end].angular -= turn;
        // Studio 0.749 rod-cone-recovery: at 80 degrees the first coarse
        // solve moves each cube 0.24371 stud. The cap applies in cosine
        // space before division by the cone gradient, in either end order.
        let stop = (limit + 1.0_f32.to_radians()).min(std::f32::consts::PI);
        let cap = 1.0 - (15.0_f32.to_radians() * self.ticks as f32).cos();
        let error = (stop.cos() - cosine).clamp(0.0, cap) / cross.length();
        row.block = 1 + end as u16;
        row.logged = Logged::RodCone;
        row.position_cap = Some(f32::INFINITY);
        Some(upper_stop(row, error, 0.0))
    }
}

pub(super) fn emit(pair: &Pair, rows: &mut Rows<'_>, target: f32, cones: Option<[f32; 2]>) {
    let Some((length, axis)) = pair.length_axis() else { return };
    let mut row = pair.point(axis);
    row.error = Some(length - target);
    // Both 0.749 rod-length-step takes close up to 1.2 * 250/251
    // studs on one coarse step in either direction at PH10.
    row.position_cap = Some(72.0 * pair.dt);
    // Studio 0.749 adds the rod's curvature k·|C|·∇²|p1 − p0| to the position stage, lumped onto world-axis diagonals
    // (CONSTRAINTS-B-O zz-probe/rod-xy-*, rod-born-*, rod-arm-y03*: a rod born off its length corrects up to 10.7° off its
    // line; with the term, rod-born-violated and rod-xy-30 go from .195 and .310 studs to 1e-6, rod-recovery .276 to 3e-5).
    // The row gives the kernel both arms and the span from end 0's attachment to end 1's.
    if pair.next_generation {
        row.position_arm = Some(pair.arms());
        row.position_span = Some(length * axis);
    }
    rows.push(row);
    // Studio 0.749 keeps both cone rows of a limited rod on every solve, engaged or not (measure-constraints/rod-cones:
    // five rods are 10 constraints with 15 linear rows on all 83 solves, unilateral 5 down to 0 as the cones let go).
    for (i, limit) in cones.into_iter().flatten().enumerate() {
        let engaged = if limit >= std::f32::consts::PI { None } else { pair.rod_cone(axis, i, limit) };
        if let Some(row) = engaged { rows.push(row); }
        else if pair.next_generation && idle_limits_on() { rows.push(idle_limit(pair.point(axis), 1 + i as u16)); }
    }
}

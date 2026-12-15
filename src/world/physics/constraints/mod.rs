//! Mechanical constraints registered with the dynamics solver.
mod animation;
mod articulated;
mod ball_socket;
mod cylindrical;
mod distance;
mod drive;
mod geometry;
mod hinge;
mod inputs;
mod pivot_pairs;
mod plane;
mod prismatic;
mod rod;
mod rope;
mod spring;
mod torsion_spring;
mod universal;
#[cfg(test)]
mod distance_tests;
#[cfg(test)]
mod massless_tests;
#[cfg(test)]
mod tests;

use std::rc::Rc;
use mlua::Value as LuaValue;
use crate::{Engine, services::{getter, method}, world};
pub(super) use articulated::MechanicalLinks;
/// The block of a hinge or cylinder's axial friction row (`Pair::axial_friction`).
pub(super) use geometry::AXIAL_FRICTION_BLOCK;
pub(super) use distance::idle_limits_on;
use articulated::{CLASSES, Kind, pose};
use drive::{Coordinate, Drive, Limits};
use geometry::{Alignment, Pair, Rows, Warm, angle, cross_axis, position};
use inputs::{Inputs, Keys};
pub(super) use pivot_pairs::PivotPairs;
pub(super) use rope::chain_rule as rope_chain_rule;
pub(super) use rope::fresh_linear as rope_fresh_linear;

pub(super) fn install(engine: &Rc<Engine>) {
    let keys = Rc::new(Keys::new(&engine.reflection));
    articulated::install(engine, keys.clone());
    rod::install_length(engine);
    torsion_spring::install_torsion_limit_alias(engine);
    let r = &engine.reflection;
    let mut behaviors = engine.behaviors.borrow_mut();
    for &(name, kind) in CLASSES {
        let Some(class) = r.class_id(name) else { continue };
        let coordinates: &[&str] = match kind {
            Kind::Hinge => &["CurrentAngle"],
            Kind::Slider => &["CurrentPosition"],
            Kind::Cylinder => &["CurrentAngle", "CurrentPosition"],
            Kind::Socket | Kind::Universal => &[],
            Kind::Distance(distance::DistanceKind::Rod | distance::DistanceKind::Rope) => &["CurrentDistance"],
            Kind::Distance(distance::DistanceKind::Spring) => &["CurrentLength"],
            Kind::Distance(distance::DistanceKind::Torsion) => &["CurrentAngle"],
            Kind::Distance(distance::DistanceKind::Plane) => &[],
            Kind::Animation => &[],
            Kind::Rotate => &[],
            Kind::DrivenRotate => &[],
        };
        for &coordinate in coordinates {
            let Some(name) = r.name_id(coordinate) else { continue };
            let keys = keys.clone();
            let linear = coordinate == "CurrentPosition";
            behaviors.add_getter(class, name, getter(move |_, engine, id| {
                let state = engine.state.borrow();
                if let Kind::Distance(kind) = kind {
                    let value = if state.physics.as_ref().is_some_and(|scene| scene.next_generation()) {
                        keys.attachments(&state, id).map_or(0.0, |ends| {
                            let [a, b] = ends.map(|end| pose(world::world_cframe(&state, engine, end)));
                            f64::from(if kind == distance::DistanceKind::Torsion {
                                let (u, v) = (a.rot.y_axis, b.rot.y_axis);
                                u.cross(v).length().atan2(u.dot(v)).to_degrees()
                            } else { a.pos.distance(b.pos) })
                        })
                    } else { state.dom.number(id, name).unwrap_or_default() };
                    return Ok(LuaValue::Number(value));
                }
                // Studio 0.747 joint-coordinate-reads: unparenting preserves both
                // Attachment properties, but resets all four readbacks to zero.
                if crate::world::joints::world_root(&state, &engine.reflection, id).is_none() {
                    return Ok(LuaValue::Number(0.0));
                }
                let Some(ends) = keys.attachments(&state, id) else { return Ok(LuaValue::Number(0.0)) };
                let frames = ends.map(|a| pose(world::world_cframe(&state, engine, a)));
                let value = if linear { position(frames) } else {
                    let mut reference = frames[0].rot;
                    if kind == Kind::Cylinder {
                        let input = Inputs { keys: &keys, state: &state, id };
                        reference *= cylindrical::inclination(input.number(keys.inclination));
                    }
                    angle(reference, frames[1].rot).to_degrees()
                };
                Ok(LuaValue::Number(f64::from(value)))
            }));
        }
        // Studio 0.747, joint-membership and driven-joints: both body IDs return
        // this error for both calls, including a running, torque-limited motor.
        if matches!(kind, Kind::Distance(_)) { continue; }
        for text in ["GetDebugAppliedForce", "GetDebugAppliedTorque"] {
            if let Some(name) = r.name_id(text) {
                behaviors.add_method(class, name, method(|lua, engine, _, args| {
                    world::camera_moves::int_argument(lua, engine, args, 1)?;
                    crate::lua::raise("Querying applied forces is not currently supported.")
                }));
            }
        }
    }
}

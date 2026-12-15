use core::fmt;
use std::ops;

use glam::IVec2;
use mlua::prelude::*;
use rbx_dom_weak::types::Vector2int16 as DomVector2int16;

use lune_utils::TableBuilder;

use crate::exports::LuaExportsTable;

use super::{super::*, vector3int16::int16_component};
use super::vector3int16::{divide_by_zero, operand_number, x86_i32};
use crate::datatypes::script_error::{luau_number, same_operands, userdata_of};

/**
    An implementation of the [Vector2int16](https://create.roblox.com/docs/reference/engine/datatypes/Vector2int16)
    Roblox datatype, backed by [`glam::IVec2`].

    This implements all documented properties, methods &
    constructors of the Vector2int16 class as of October 2025.
*/
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vector2int16(pub IVec2);

impl LuaExportsTable for Vector2int16 {
    const EXPORT_NAME: &'static str = "Vector2int16";

    fn create_exports_table(lua: Lua) -> LuaResult<LuaTable> {
        // (each component read as a client reads it: a number or a string Luau reads as one, anything else 0;
        // Studio 0.747, r-engine's tools/parity/probes/datatype_errors.luau)
        let vector2int16_new = |lua: &Lua, args: LuaMultiValue| {
            let x = args.get(0).and_then(|value| luau_number(lua, value));
            let y = args.get(1).and_then(|value| luau_number(lua, value));
            Ok(Vector2int16(IVec2 {
                x: int16_component(x),
                y: int16_component(y),
            }))
        };

        TableBuilder::new(lua)?
            .with_function("new", vector2int16_new)?
            .build_readonly()
    }
}

impl LuaUserData for Vector2int16 {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        // (an assignment raises as a client's does: datatypes::script_error::AssignMembers)
        fields.add_meta_field("__newindex", crate::datatypes::script_error::AssignMembers("Vector2int16"));
        // (a member it lacks raises as a client's does: datatypes::script_error::UnknownMembers)
        fields.add_meta_field("__index", crate::datatypes::script_error::UnknownMembers::without_methods("Vector2int16"));
        fields.add_field_method_get("X", |_, this| Ok(this.0.x));
        fields.add_field_method_get("Y", |_, this| Ok(this.0.y));
        // (Roblox's lowercase names, measured in a client: r-engine's tools/parity/probes/camelcase.luau)
        fields.add_field_method_get("x", |_, this| Ok(this.0.x));
        fields.add_field_method_get("y", |_, this| Ok(this.0.y));
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(LuaMetaMethod::Eq, userdata_impl_eq);
        methods.add_meta_method(LuaMetaMethod::ToString, userdata_impl_to_string);
        methods.add_meta_method(LuaMetaMethod::Unm, userdata_impl_unm);
        // (two Vector2int16s, whichever side: a client raises "invalid argument #2 (Vector2int16 expected, got number)" from the
        // calling line, Studio 0.747, r-engine's tools/parity/probes/datatype_errors.luau)
        methods.add_meta_function(LuaMetaMethod::Add, |_, (lhs, rhs): (LuaValue, LuaValue)| {
            let (a, b) = same_operands::<Vector2int16>(&lhs, &rhs, "Vector2int16")?;
            Ok(a + b)
        });
        methods.add_meta_function(LuaMetaMethod::Sub, |_, (lhs, rhs): (LuaValue, LuaValue)| {
            let (a, b) = same_operands::<Vector2int16>(&lhs, &rhs, "Vector2int16")?;
            Ok(a - b)
        });
        // * and / take a number on either side or another Vector2int16, as Vector3int16's do, but a number multiplies and
        // divides each component in doubles (Vector2int16(10, -10) * 1.5 is 15, -15, where a Vector3int16 truncates the
        // 1.5), and a division by a number 0 (or an operand that reads as 0) raises 'Divide by zero exception'
        // (Studio 0.747, r-engine's tools/parity/probes/datatype_errors.luau)
        methods.add_meta_function(LuaMetaMethod::Mul, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let scale = |v: Vector2int16, n: f64| Vector2int16(v.0.map(|c| x86_i32(f64::from(c) * n) as i16 as i32));
            Ok(match (userdata_of::<Vector2int16>(Some(&lhs)), userdata_of::<Vector2int16>(Some(&rhs))) {
                (Some(a), Some(b)) => *a * *b,
                (Some(a), None) => scale(*a, operand_number(lua, &rhs)),
                (None, Some(b)) => scale(*b, operand_number(lua, &lhs)),
                (None, None) => unreachable!("a Vector2int16's * has one"),
            })
        });
        methods.add_meta_function(LuaMetaMethod::Div, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let divided = |a: IVec2, b: IVec2| -> LuaResult<Vector2int16> {
                if b.x == 0 || b.y == 0 {
                    return Err(divide_by_zero());
                }
                Ok(Vector2int16(IVec2::new(a.x.wrapping_div(b.x), a.y.wrapping_div(b.y)).map(|c| c as i16 as i32)))
            };
            match (userdata_of::<Vector2int16>(Some(&lhs)), userdata_of::<Vector2int16>(Some(&rhs))) {
                (Some(a), Some(b)) => divided(a.0, b.0),
                (Some(a), None) => {
                    let n = operand_number(lua, &rhs);
                    if n == 0.0 {
                        return Err(divide_by_zero());
                    }
                    Ok(Vector2int16(a.0.map(|c| x86_i32(f64::from(c) / n) as i16 as i32)))
                }
                (None, Some(b)) => divided(IVec2::splat(x86_i32(operand_number(lua, &lhs))), b.0),
                (None, None) => unreachable!("a Vector2int16's / has one"),
            }
        });
    }
}

impl fmt::Display for Vector2int16 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, {}", self.0.x, self.0.y)
    }
}

/// Arithmetic results overflow the 16-bit integer as the constructor's components do: `Vector3int16.new(1, 2, 3) +
/// Vector3int16.new(32767, 0, 0)` is (-32768, 2, 3) in a playing client (Studio 0.744; addition measured, the other
/// operators taken to be the same 16-bit arithmetic).
fn wrap16(v: IVec2) -> IVec2 {
    IVec2 { x: v.x as i16 as i32, y: v.y as i16 as i32 }
}

impl ops::Neg for Vector2int16 {
    type Output = Self;
    fn neg(self) -> Self::Output {
        Vector2int16(wrap16(-self.0))
    }
}

impl ops::Add for Vector2int16 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self::Output {
        Vector2int16(wrap16(self.0 + rhs.0))
    }
}

impl ops::Sub for Vector2int16 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self::Output {
        Vector2int16(wrap16(self.0 - rhs.0))
    }
}

impl ops::Mul for Vector2int16 {
    type Output = Vector2int16;
    fn mul(self, rhs: Self) -> Self::Output {
        Self(wrap16(self.0 * rhs.0))
    }
}

impl ops::Mul<i32> for Vector2int16 {
    type Output = Vector2int16;
    fn mul(self, rhs: i32) -> Self::Output {
        Self(wrap16(self.0 * rhs))
    }
}

impl ops::Div for Vector2int16 {
    type Output = Vector2int16;
    fn div(self, rhs: Self) -> Self::Output {
        Self(wrap16(self.0 / rhs.0))
    }
}

impl ops::Div<i32> for Vector2int16 {
    type Output = Vector2int16;
    fn div(self, rhs: i32) -> Self::Output {
        Self(wrap16(self.0 / rhs))
    }
}

impl From<DomVector2int16> for Vector2int16 {
    fn from(v: DomVector2int16) -> Self {
        Vector2int16(IVec2 {
            x: v.x.clamp(i16::MIN, i16::MAX) as i32,
            y: v.y.clamp(i16::MIN, i16::MAX) as i32,
        })
    }
}

impl From<Vector2int16> for DomVector2int16 {
    fn from(v: Vector2int16) -> Self {
        DomVector2int16 {
            x: v.0.x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            y: v.0.y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        }
    }
}

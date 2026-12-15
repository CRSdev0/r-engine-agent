use core::fmt;
use std::ops;

use mlua::prelude::*;
use rbx_dom_weak::types::UDim as DomUDim;

use lune_utils::TableBuilder;

use crate::exports::LuaExportsTable;

use super::super::*;
use crate::datatypes::script_error::same_operands;

/**
    An implementation of the [UDim](https://create.roblox.com/docs/reference/engine/datatypes/UDim) Roblox datatype.

    This implements all documented properties, methods & constructors of the `UDim` class as of October 2025.
*/
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UDim {
    pub(crate) scale: f32,
    pub(crate) offset: i32,
}

impl UDim {
    pub(super) fn new(scale: f32, offset: i32) -> Self {
        Self { scale, offset }
    }
}

impl LuaExportsTable for UDim {
    const EXPORT_NAME: &'static str = "UDim";

    fn create_exports_table(lua: Lua) -> LuaResult<LuaTable> {
        let udim_new = |lua: &Lua, (scale, offset): (Option<f32>, Option<f64>)| {
            super::charge_host_nanos(lua, super::datatype_price::UDIM_NEW);
            Ok(UDim {
                scale: scale.unwrap_or_default(),
                offset: offset.map_or(0, |v| v as i32),
            })
        };

        TableBuilder::new(lua)?
            .with_function("new", udim_new)?
            .build_readonly()
    }
}

impl LuaUserData for UDim {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        // (an assignment raises as a client's does: datatypes::script_error::AssignMembers)
        fields.add_meta_field("__newindex", crate::datatypes::script_error::AssignMembers("UDim"));
        // (a member it lacks raises as a client's does: datatypes::script_error::UnknownMembers)
        fields.add_meta_field("__index", crate::datatypes::script_error::UnknownMembers::without_methods("UDim"));
        fields.add_field_method_get("Scale", |_, this| Ok(this.scale));
        fields.add_field_method_get("Offset", |_, this| Ok(this.offset));
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(LuaMetaMethod::Eq, |lua, this, value: LuaValue| {
            super::charge_host_nanos(lua, super::datatype_price::EQ);
            userdata_impl_eq(lua, this, value)
        });
        methods.add_meta_method(LuaMetaMethod::ToString, userdata_impl_to_string);
        methods.add_meta_method(LuaMetaMethod::Unm, |lua, this, ()| {
            super::charge_host_nanos(lua, super::datatype_price::ARITHMETIC);
            userdata_impl_unm(lua, this, ())
        });
        // (two UDims, whichever side: a client raises "invalid argument #2 (UDim expected, got number)" from the calling
        // line, Studio 0.747, r-engine's tools/parity/probes/datatype_errors.luau)
        methods.add_meta_function(LuaMetaMethod::Add, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let (a, b) = same_operands::<UDim>(&lhs, &rhs, "UDim")?;
            super::charge_host_nanos(lua, super::datatype_price::ARITHMETIC);
            Ok(a + b)
        });
        methods.add_meta_function(LuaMetaMethod::Sub, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let (a, b) = same_operands::<UDim>(&lhs, &rhs, "UDim")?;
            super::charge_host_nanos(lua, super::datatype_price::ARITHMETIC);
            Ok(a - b)
        });
    }
}

impl Default for UDim {
    fn default() -> Self {
        Self {
            scale: 0f32,
            offset: 0,
        }
    }
}

impl fmt::Display for UDim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Roblox prints the scale with 9 significant digits ("0.333333343, 7"; Studio 0.744)
        write!(f, "{}, {}", super::format_g(f64::from(self.scale), 9), self.offset)
    }
}

impl ops::Neg for UDim {
    type Output = Self;
    fn neg(self) -> Self::Output {
        UDim {
            scale: -self.scale,
            offset: -self.offset,
        }
    }
}

impl ops::Add for UDim {
    type Output = Self;
    fn add(self, rhs: Self) -> Self::Output {
        UDim {
            scale: self.scale + rhs.scale,
            offset: self.offset + rhs.offset,
        }
    }
}

impl ops::Sub for UDim {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self::Output {
        UDim {
            scale: self.scale - rhs.scale,
            offset: self.offset - rhs.offset,
        }
    }
}

impl From<DomUDim> for UDim {
    fn from(v: DomUDim) -> Self {
        UDim {
            scale: v.scale,
            offset: v.offset,
        }
    }
}

impl From<UDim> for DomUDim {
    fn from(v: UDim) -> Self {
        DomUDim {
            scale: v.scale,
            offset: v.offset,
        }
    }
}

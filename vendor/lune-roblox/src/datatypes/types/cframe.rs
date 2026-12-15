#![allow(clippy::items_after_statements)]

use core::fmt;
use std::ops;

use glam::{Mat3, Mat4, Vec3, Vec4};
use mlua::prelude::*;
use rbx_dom_weak::types::{CFrame as DomCFrame, Matrix3 as DomMatrix3, Vector3 as DomVector3};

use lune_utils::TableBuilder;

use crate::exports::LuaExportsTable;

use super::{super::*, Vector3, VectorArg, charge_host_nanos, float32 as f32m, native_vector};
use crate::datatypes::script_error::{
    argument_missing, cast_name, invalid_argument, invalid_method_arg, is_namecall, luau_arg_named, luau_number,
    luau_self, missing_argument, raise_script, reflected_arg, reflected_float_arg, script_error, type_name,
    unable_to_cast, userdata_of, MethodMembers,
};

/**
    An implementation of the [CFrame](https://create.roblox.com/docs/reference/engine/datatypes/CFrame)
    Roblox datatype, backed by [`glam::Mat4`].

    This implements most documented properties, methods & constructors of the `CFrame` class as of October 2025.
*/
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CFrame(pub Mat4);

/// What Studio spends on each CFrame operation beyond the instructions that reach it (the loads, the
/// call, the loop around it), in nanoseconds, so that the work clock's cost for a CFrame operation in a
/// loop is Studio's (an op_cost probe, one body run in a lobby's playtest client and
/// in r-engine). Negative where the call alone already counts more than Studio spent on all of it.
pub mod price {
    //! Nanoseconds beyond what the instructions that reach the operation count (the loads, the call, the loop
    //! around it). Each is the lobby playtest client's median of four runs (the op_cost probe's
    //! `datatype` rows, in its client DataModel) less what r-engine counts for the same
    //! loop with no price (the VM's own charge for the call: 1.6 for a member, 15.1 for a method, 28-31 for a
    //! constructor the prelude wraps). A CFrame the operation returns is a userdata the garbage collector
    //! sweeps, which a client with a big heap pays for: the same operations in an empty test place cost
    //! 40-50 ns less (`*` 20 against 62, Inverse 20 against 69), and the allocating rows vary 2-3x between
    //! runs (Lerp 85-140, `*` 30-78, new(Vector3) 15-78), so these are good to about +-30 %.
    //!
    //! `*`, Inverse and `==` are the exception: they are priced as a handler meets them, a few times a
    //! frame on a CFrame taken from an instance (a bridge_ops probe, 28 rigs, five motors each, the median
    //! of 210 frames; an empty test place's client and a match place's client, three runs, six readings each): Inverse
    //! 18-42 ns (median 24.5), `* CFrame.identity` 20-39 (24.6), `== CFrame.identity` 15-26 (22.2); the same
    //! operations in the op_cost loop of the lobby client read 69, 62 and (not probed). A cut that removes them
    //! from per-frame code (a rig's per-frame cuts) is priced from the first set; a loop of thousands of them reads
    //! about 40 ns low per operation in r-engine, as the test place's loop does.
    //!
    //! `:ToObjectSpace`, `:Lerp`, `.Rotation`, `CFrame.Angles` and `CFrame.fromEulerAngles*` follow: the same
    //! rig-frame bench (a match place's client, three runs, six readings each, medians in ns): ToObjectSpace 28.9 (24-64),
    //! Lerp 66.8 (44-88), Rotation 30.3 (9-66), Angles 28.6 (18-36), fromEulerAnglesXYZ 27.0 (16-34). The op_cost loop of
    //! the lobby client reads 71, 110, 63, 87 for the first four, 1.5-3x higher.
    //!
    //! `:ToWorldSpace`, `:PointToWorldSpace` and `:ToAxisAngle` follow (the same bench, a match place's client, six
    //! runs of six readings, medians in ns): ToWorldSpace 26.6 (16-121; the twin of ToObjectSpace, which reads 28.5),
    //! PointToWorldSpace 24.4 with the vector hoisted out of the loop, ToAxisAngle 22.2 here and 26.3 in the earlier three runs.
    //!
    //! Refitted (2026-11-07) where the parity bench (tools/cost-parity: a rendered client of a game's match place, nine sessions of
    //! the whole corpus, the median of 9 rounds of a loop each) has a row outside its held-out third, ns whole: GetComponents 22.0 (all
    //! twelve values taken 26.9), `cf + v` 22.1, Rotation 18.1, Angles 41.3, the twelve-number constructor 35.5, Inverse 36.3, Lerp
    //! 75.7, PointToObjectSpace 17.9, ToEulerAnglesXYZ 22.1, ToObjectSpace 20.2, `cf * v` 12.3, X / LookVector / RightVector 3.3-3.7.
    //! Those rows read 0.41-5.9x before (GetComponents 131 ns). `*`, `==`, lookAt and the three-number constructor keep their
    //! prices: their rows are held out (`*` 41.8, lookAt 43.3, new 18.8).
    pub const MEMBER: i32 = 1;
    pub const ROTATION: i32 = 17;
    pub const MUL_CFRAME: i32 = 21;
    /// `CFrame == CFrame` is a metamethod call in Studio (22.2 ns median in the rig frame), where the VM counts only the
    /// instruction
    pub const EQ: i32 = 17;
    pub const MUL_VECTOR: i32 = 11;
    pub const ADD_VECTOR: i32 = 21;
    pub const INVERSE: i32 = 26;
    pub const LERP: i32 = 66;
    pub const TO_WORLD: i32 = 10;
    pub const TO_OBJECT: i32 = 10;
    pub const POINT_TO_WORLD: i32 = 8;
    pub const POINT_TO_OBJECT: i32 = 7;
    pub const VECTOR_TO_WORLD: i32 = -4;
    pub const VECTOR_TO_OBJECT: i32 = 0;
    pub const COMPONENTS: i32 = 14;
    pub const EULER: i32 = 12;
    pub const AXIS_ANGLE: i32 = 10;
    /// (not measured)
    pub const ORTHONORMALIZE: i32 = 0;
    pub const NEW_VECTOR: i32 = -3;
    pub const NEW_XYZ: i32 = -2;
    pub const NEW_LOOK: i32 = 55;
    /// (not measured)
    pub const NEW_QUAT: i32 = 0;
    /// (the twelve-number constructor)
    pub const NEW_MATRIX: i32 = 8;
    /// (a Studio playtest client read Angles at 27-29 ns, below what the call counts here; a client of the match place 49.6)
    pub const ANGLES: i32 = 18;
    pub const FROM_AXIS_ANGLE: i32 = 48;
    /// (not measured)
    pub const ROTATION_BETWEEN: i32 = 0;
    pub const LOOK_AT: i32 = 55;
    /// `:FuzzyEq` comparing both parts, and answering from the position alone (a client stops at a position that differs). The
    /// parity bench's rows (a rendered client of a game's match place, six sessions of the whole corpus on a busy machine, each
    /// row scaled by its session's median r-engine / client over the datatype family's fit rows, 0.55-0.69, to the reference sessions'
    /// speed): a pair a micro-stud apart 26.5 ns whole (25.0-28.5), a pair a stud apart 15.5 (12.3-17.5), where the call counts
    /// 15.9 here; held out, two CFrames apart in both with an eps given 17.7 (r-engine 16.4).
    pub const FUZZY_EQ: i32 = 11;
    pub const FUZZY_EQ_MOVED: i32 = 0;
    /// (not measured)
    pub const ANGLE_BETWEEN: i32 = 0;
}

/// `CFrame:FuzzyEq(other, eps = 1e-5)` as a client answers it (measured in a playing client, Studio 0.744: 16,784 pairs at the
/// rotation threshold and 8,000 at the position one, every one decided alike; tools/parity/probes/cframe_fuzzyeq.luau keeps the
/// rules). Everything is single precision: eps is taken as a float and its absolute value is used (a negative eps behaves as its
/// size, NaN fails every comparison). Position, component by component: self's `a` and the other's `b` are equal, or
/// `|a - b| <= |eps| * (|a| + 1)`, the tolerance growing with self's component alone (`|eps|` once `|a| + 1` is infinite).
/// Rotation: the relative rotation `C = Ra^T Rb` (column dot products, as `:ToObjectSpace` makes them, summed in order without a
/// fused multiply-add), then `sqrt(sum of (C - I)^2, row by row) / sqrt(2) <= |eps|`: the angle between the two for small ones,
/// and the matrices' plain distance for ones that are not rotations (a stretched axis passes up to `sqrt(2) * eps`).
fn fuzzy_eq_position(a: &CFrame, b: &CFrame, eps: f32) -> bool {
    let eps = eps.abs();
    let (pa, pb) = (a.position(), b.position());
    for axis in 0..3 {
        let (x, y) = (pa[axis], pb[axis]);
        if x == y {
            continue;
        }
        let scale = x.abs() + 1.0;
        let tolerance = if scale.is_infinite() { eps } else { eps * scale };
        if !((x - y).abs() <= tolerance) {
            return false;
        }
    }
    true
}

/// The rotation half of [`fuzzy_eq_position`]'s rule
fn fuzzy_eq_rotation(a: &CFrame, b: &CFrame, eps: f32) -> bool {
    let eps = eps.abs();
    let (ra, rb) = (a.orientation(), b.orientation());
    let mut sum = 0.0f32;
    for i in 0..3 {
        let u = ra.col(i);
        for j in 0..3 {
            let v = rb.col(j);
            // (written out: the order of the sum and the absence of a fused multiply-add are the client's)
            let dot = u.x * v.x + u.y * v.y + u.z * v.z;
            let residual = dot - if i == j { 1.0 } else { 0.0 };
            sum += residual * residual;
        }
    }
    sum.sqrt() / std::f32::consts::SQRT_2 <= eps
}

/// The script-facing `FuzzyEq`: a C function, so that its errors are the client's plain strings raised from the calling line
/// (an mlua callback raises its error as a userdata with a traceback). Its upvalue is [`fuzzy_eq_checked`], which checks the
/// arguments as the client does and answers `(0, result)` or `(n, nil)`: argument `n` is not what it should be (1-3), or the
/// eps is out of range (4).
struct FuzzyEqMethod;

impl IntoLua for FuzzyEqMethod {
    fn into_lua(self, lua: &Lua) -> LuaResult<LuaValue> {
        let checked = lua.create_function(fuzzy_eq_checked)?;
        let method = unsafe {
            lua.exec_raw::<LuaFunction>(checked, |state| {
                mlua::ffi::lua_pushcclosurek(state, fuzzy_eq_c, c"FuzzyEq".as_ptr(), 1, None);
            })?
        };
        Ok(LuaValue::Function(method))
    }
}

fn fuzzy_eq_checked(lua: &Lua, args: LuaMultiValue) -> LuaResult<(i64, LuaValue)> {
    let cframe = |value: Option<&LuaValue>| match value {
        Some(LuaValue::UserData(ud)) => ud.borrow::<CFrame>().ok().map(|cf| *cf),
        _ => None,
    };
    let Some(this) = cframe(args.front()) else { return Ok((1, LuaValue::Nil)) };
    let Some(other) = cframe(args.get(1)) else { return Ok((2, LuaValue::Nil)) };
    let eps = match args.get(2) {
        None => 1e-5f32,
        Some(value) => match lua.coerce_number(value.clone())? {
            Some(number) => number as f32,
            None => return Ok((3, LuaValue::Nil)),
        },
    };
    // (Roblox's message for an eps whose size, as a float, is over 0.1; NaN passes it)
    if eps.abs() > 0.1 {
        return Ok((4, LuaValue::Nil));
    }
    let close = if fuzzy_eq_position(&this, &other, eps) {
        charge_host_nanos(lua, price::FUZZY_EQ);
        fuzzy_eq_rotation(&this, &other, eps)
    } else {
        charge_host_nanos(lua, price::FUZZY_EQ_MOVED);
        false
    };
    Ok((0, LuaValue::Boolean(close)))
}

/// A script's `typeof` of the argument at `index`, for an error message: a userdata's `__type` (not a newproxy's), Vector3
/// for a vector, else the basic type's name.
unsafe fn fuzzy_eq_type_name(state: *mut mlua::ffi::lua_State, index: std::ffi::c_int) -> String {
    use mlua::ffi;
    unsafe {
        let kind = ffi::lua_type(state, index);
        if kind == ffi::LUA_TVECTOR {
            return "Vector3".to_string();
        }
        if kind == ffi::LUA_TUSERDATA
            && ffi::lua_userdatatag(state, index) != ffi::LUA_UTAG_LIMIT + 1
            && ffi::luaL_getmetafield(state, index, c"__type".as_ptr()) != 0
        {
            let name = if ffi::lua_type(state, -1) == ffi::LUA_TSTRING {
                let mut length = 0;
                let text = ffi::lua_tolstring(state, -1, &mut length);
                Some(String::from_utf8_lossy(std::slice::from_raw_parts(text.cast::<u8>(), length)).into_owned())
            } else {
                None
            };
            ffi::lua_pop(state, 1);
            if let Some(name) = name {
                return name;
            }
        }
        std::ffi::CStr::from_ptr(ffi::lua_typename(state, kind)).to_string_lossy().into_owned()
    }
}

unsafe extern "C-unwind" fn fuzzy_eq_c(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        let count = ffi::lua_gettop(state);
        if count < 2 {
            let message = format!("Invalid number of arguments: {count}, CFrame.FuzzyEq expects 2 or 3.");
            ffi::lua_pushlstring(state, message.as_ptr().cast(), message.len());
            drop(message);
            ffi::lua_error(state);
        }
        let given = count.min(3);
        ffi::lua_pushvalue(state, ffi::lua_upvalueindex(1));
        for index in 1..=given {
            ffi::lua_pushvalue(state, index);
        }
        ffi::lua_call(state, given, 2);
        let status = ffi::lua_tointeger(state, -2);
        if status == 0 {
            return 1;
        }
        let to = if is_namecall() { "" } else { " to 'FuzzyEq'" };
        let message = match status {
            1 => format!("invalid argument #1 to 'FuzzyEq' (CFrame expected, got {})", fuzzy_eq_type_name(state, 1)),
            2 => format!("invalid argument #2{to} (CFrame expected, got {})", fuzzy_eq_type_name(state, 2)),
            3 => format!("invalid argument #3{to} (number expected, got {})", fuzzy_eq_type_name(state, 3)),
            _ => String::from("The eps value provided to FuzzyEq should be a small positive value <= 0.1"),
        };
        raise_script(state, message, status != 4)
    }
}

/// The script-facing `AngleBetween` (types::float32 `angle_between`): a C function, as [`FuzzyEqMethod`] is, so that its
/// errors are the client's plain strings (measured in a playing client, 0.747: tools/parity/probes/cframe_angle_between.luau).
/// Any count but two raises `Invalid number of arguments. CFrame:AngleBetween expected 2, got <n>.` without a position; a
/// non-CFrame raises from the calling line, argument #1 naming the method (only a `.` call can pass one) and argument #2
/// without the name, as a `:` call's does (a client names it in a `.` call too, which a method found through `__index`
/// cannot tell apart). Its upvalue checks the two values and answers `(0, angle)` or `(n, nil)` for a bad argument `n`.
struct AngleBetweenMethod;

impl IntoLua for AngleBetweenMethod {
    fn into_lua(self, lua: &Lua) -> LuaResult<LuaValue> {
        let checked = lua.create_function(angle_between_checked)?;
        let method = unsafe {
            lua.exec_raw::<LuaFunction>(checked, |state| {
                mlua::ffi::lua_pushcclosurek(state, angle_between_c, c"AngleBetween".as_ptr(), 1, None);
            })?
        };
        Ok(LuaValue::Function(method))
    }
}

fn angle_between_checked(lua: &Lua, (this, other): (LuaValue, LuaValue)) -> LuaResult<(i64, LuaValue)> {
    let cframe = |value: &LuaValue| match value {
        LuaValue::UserData(ud) => ud.borrow::<CFrame>().ok().map(|cf| *cf),
        _ => None,
    };
    let Some(this) = cframe(&this) else { return Ok((1, LuaValue::Nil)) };
    let Some(other) = cframe(&other) else { return Ok((2, LuaValue::Nil)) };
    charge_host_nanos(lua, price::ANGLE_BETWEEN);
    Ok((0, LuaValue::Number(f32m::angle_between(&this.rot(), &other.rot()))))
}

unsafe extern "C-unwind" fn angle_between_c(state: *mut mlua::ffi::lua_State) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        let count = ffi::lua_gettop(state);
        if count != 2 {
            let message = format!("Invalid number of arguments. CFrame:AngleBetween expected 2, got {count}.");
            ffi::lua_pushlstring(state, message.as_ptr().cast(), message.len());
            drop(message);
            ffi::lua_error(state);
        }
        ffi::lua_pushvalue(state, ffi::lua_upvalueindex(1));
        ffi::lua_pushvalue(state, 1);
        ffi::lua_pushvalue(state, 2);
        ffi::lua_call(state, 2, 2);
        let status = ffi::lua_tointeger(state, -2);
        if status == 0 {
            return 1;
        }
        let message = if status == 1 {
            format!("invalid argument #1 to 'AngleBetween' (CFrame expected, got {})", fuzzy_eq_type_name(state, 1))
        } else {
            let to = if is_namecall() { "" } else { " to 'AngleBetween'" };
            format!("invalid argument #2{to} (CFrame expected, got {})", fuzzy_eq_type_name(state, 2))
        };
        raise_script(state, message, true)
    }
}

/// A method under each of its names, made for each name by `$factory(name)` (it checks its own arguments, as a client
/// does, and charges its price once they pass)
macro_rules! aliased_named {
    ($methods:ident, [$($name:literal),+], $factory:expr) => {
        $($methods.add_function($name, ($factory)($name));)+
    };
}

/// A method under each of its names, charged `price` nanoseconds
#[allow(unused_macros)]
macro_rules! aliased {
    ($methods:ident, $price:expr, [$($name:literal),+], $function:expr) => {
        $($methods.add_method($name, charged_method($price, $function));)+
    };
}

#[allow(dead_code)]
fn charged_method<A, R>(
    price: i32,
    function: impl Fn(&Lua, &CFrame, A) -> LuaResult<R> + 'static,
) -> impl Fn(&Lua, &CFrame, A) -> LuaResult<R> + 'static {
    move |lua, this, args| {
        charge_host_nanos(lua, price);
        function(lua, this, args)
    }
}

/// An Enum.RotationOrder argument (the host's Enum items print as "Enum.RotationOrder.XYZ"; none is XYZ): the
/// order's name. Angles go by the letters of the name, x y z. Anything else is a playing client's error, without a
/// position (Studio 0.747, r-engine's tools/parity/probes/datatype_errors.luau): `Invalid type 'KeyCode' for enum
/// 'RotationOrder'` for an item of another enum, `Invalid value for enum 'RotationOrder'` for any other value, nil
/// passed as one too.
fn rotation_order(order: Option<&LuaValue>, function: &str) -> LuaResult<&'static str> {
    let text = match order {
        None => String::from("Enum.RotationOrder.XYZ"),
        Some(item @ LuaValue::UserData(_)) if type_name(item) == "EnumItem" => {
            let text = item.to_string()?;
            if !text.starts_with("Enum.RotationOrder.") {
                return Err(script_error(format!("Invalid type '{}' for enum 'RotationOrder'", cast_name(item)), false));
            }
            text
        }
        Some(_) => String::new(),
    };
    Ok(match text.strip_prefix("Enum.RotationOrder.") {
        Some("XYZ") => "XYZ",
        Some("XZY") => "XZY",
        Some("YXZ") => "YXZ",
        Some("YZX") => "YZX",
        Some("ZXY") => "ZXY",
        Some("ZYX") => "ZYX",
        // (Studio's message for a string: "Invalid value for enum 'RotationOrder'")
        _ => {
            let _ = function;
            return Err(script_error("Invalid value for enum 'RotationOrder'", false));
        }
    })
}

fn array(v: Vec3) -> f32m::Vec3 {
    [v.x, v.y, v.z]
}

/// CFrame's operations run in a playing client's float order (types::float32): products and spaces take each row dot
/// a column left to right and add the translation last, the inverse's position is `(-r0 p0 + -r1 p1) + -r2 p2` per
/// column, PointToObjectSpace is `R^T (v - p)` (not the inverse times v), ToObjectSpace the inverse times the frame.
impl CFrame {
    pub const IDENTITY: Self = Self(Mat4::IDENTITY);

    fn position(&self) -> Vec3 {
        self.0.w_axis.truncate()
    }

    fn orientation(&self) -> Mat3 {
        Mat3::from_cols(
            self.0.x_axis.truncate(),
            self.0.y_axis.truncate(),
            self.0.z_axis.truncate(),
        )
    }

    /// The rotation by rows
    fn rot(&self) -> f32m::Rot {
        let (x, y, z) = (self.0.x_axis, self.0.y_axis, self.0.z_axis);
        [[x.x, y.x, z.x], [x.y, y.y, z.y], [x.z, y.z, z.z]]
    }

    fn pos(&self) -> f32m::Vec3 {
        array(self.position())
    }

    fn from_parts(p: f32m::Vec3, r: f32m::Rot) -> Self {
        CFrame(Mat4::from_cols(
            Vec4::new(r[0][0], r[1][0], r[2][0], 0.0),
            Vec4::new(r[0][1], r[1][1], r[2][1], 0.0),
            Vec4::new(r[0][2], r[1][2], r[2][2], 0.0),
            Vec4::new(p[0], p[1], p[2], 1.0),
        ))
    }

    fn inverse(&self) -> Self {
        let (p, t) = (self.pos(), f32m::transpose(&self.rot()));
        let position = [0, 1, 2].map(|i| 0.0 - ((t[i][0] * p[0] + t[i][1] * p[1]) + t[i][2] * p[2]));
        Self::from_parts(position, t)
    }

    fn point_to_world(&self, v: Vec3) -> Vec3 {
        let (p, rv) = (self.pos(), f32m::mat_vec(&self.rot(), array(v)));
        Vec3::new(rv[0] + p[0], rv[1] + p[1], rv[2] + p[2])
    }

    fn point_to_object(&self, v: Vec3) -> Vec3 {
        let p = self.pos();
        Vec3::from_array(f32m::mat_t_vec(&self.rot(), [v.x - p[0], v.y - p[1], v.z - p[2]]))
    }

    fn vector_to_world(&self, v: Vec3) -> Vec3 {
        Vec3::from_array(f32m::mat_vec(&self.rot(), array(v)))
    }

    fn vector_to_object(&self, v: Vec3) -> Vec3 {
        Vec3::from_array(f32m::mat_t_vec(&self.rot(), array(v)))
    }
}

impl LuaExportsTable for CFrame {
    const EXPORT_NAME: &'static str = "CFrame";

    #[allow(clippy::too_many_lines)]
    fn create_exports_table(lua: Lua) -> LuaResult<LuaTable> {
        // The constructors check their arguments as a playing client does (Studio 0.747, r-engine's
        // tools/parity/probes/datatype_errors.luau): Angles, fromEulerAnglesXYZ / YXZ, fromOrientation and fromAxisAngle
        // go through its reflection, which casts the last argument first ("Argument 3 missing or nil", "Unable to cast
        // string to float"; a boolean is 1 or 0); the others as its Luau checks do, naming the constructor, from the
        // calling line ("missing argument #2 to 'lookAt' (Vector3 expected)"), an optional argument passed as nil
        // included; new counts its arguments first
        let angles = |lua: &Lua, args: &LuaMultiValue| -> LuaResult<(f32, f32, f32)> {
            let rz = reflected_float_arg(lua, args, 3)? as f32;
            let ry = reflected_float_arg(lua, args, 2)? as f32;
            let rx = reflected_float_arg(lua, args, 1)? as f32;
            Ok((rx, ry, rz))
        };

        let cframe_angles = move |lua: &Lua, args: LuaMultiValue| {
            let (rx, ry, rz) = angles(lua, &args)?;
            charge_host_nanos(lua, price::ANGLES);
            Ok(CFrame::from_parts([0.0; 3], f32m::from_euler("XYZ", rx, ry, rz)))
        };

        let cframe_from_axis_angle = |lua: &Lua, args: LuaMultiValue| {
            let r = reflected_float_arg(lua, &args, 2)? as f32;
            let v = match args.front() {
                None | Some(LuaValue::Nil) => return Err(argument_missing(1)),
                Some(value) => VectorArg::from_lua(value.clone(), lua).map_err(|_| unable_to_cast(value, "Vector3"))?,
            };
            charge_host_nanos(lua, price::FROM_AXIS_ANGLE);
            Ok(CFrame::from_parts([0.0; 3], f32m::from_axis_angle(array(v.0), r)))
        };

        let cframe_from_euler_angles_xyz = move |lua: &Lua, args: LuaMultiValue| {
            let (rx, ry, rz) = angles(lua, &args)?;
            charge_host_nanos(lua, price::ANGLES);
            Ok(CFrame::from_parts([0.0; 3], f32m::from_euler("XYZ", rx, ry, rz)))
        };

        // (the angles checked from the last, then the order: nil passed as one is no order)
        let cframe_from_euler_angles = |lua: &Lua, args: LuaMultiValue| {
            let mut angles = [0f32; 3];
            for index in (1..=3).rev() {
                angles[index - 1] = match args.get(index - 1) {
                    None => return Err(missing_argument(index, Some("fromEulerAngles"), "number")),
                    Some(value) => luau_number(lua, value).ok_or_else(|| invalid_argument(index, Some("fromEulerAngles"), "number", value))? as f32,
                };
            }
            let name = rotation_order(args.get(3), "fromEulerAngles")?;
            charge_host_nanos(lua, price::ANGLES);
            Ok(CFrame::from_parts([0.0; 3], f32m::from_euler(name, angles[0], angles[1], angles[2])))
        };

        let cframe_from_euler_angles_yxz = move |lua: &Lua, args: LuaMultiValue| {
            let (rx, ry, rz) = angles(lua, &args)?;
            charge_host_nanos(lua, price::ANGLES);
            Ok(CFrame::from_parts([0.0; 3], f32m::from_euler("YXZ", rx, ry, rz)))
        };

        let cframe_from_matrix = |lua: &Lua, args: LuaMultiValue| {
            let pos = vector_arg(lua, &args, 1, "fromMatrix")?;
            let rx = vector_arg(lua, &args, 2, "fromMatrix")?;
            let ry = vector_arg(lua, &args, 3, "fromMatrix")?;
            let rz = if matches!(args.get(3), None | Some(LuaValue::Nil)) { None } else { Some(vector_arg(lua, &args, 4, "fromMatrix")?) };
            charge_host_nanos(lua, price::NEW_MATRIX);
            // (a missing Z column is X cross Y, made a unit vector only when its square is above 1e-12: a shorter one,
            // a zero one and a not-a-number one stay as they are; Studio 0.747, r-engine's tools/parity/probes/datatype_edges.luau
            // and datatype_edges_more.luau `frommatrix`)
            let z = rz.map_or_else(
                || {
                    let cross = f32m::cross3(array(rx), array(ry));
                    if f32m::dot3(cross, cross) > 1e-12 { f32m::unit3(cross) } else { cross }
                },
                array,
            );
            Ok(CFrame::from_parts(array(pos), f32m::from_columns(array(rx), array(ry), z)))
        };

        let cframe_from_orientation = move |lua: &Lua, args: LuaMultiValue| {
            let (rx, ry, rz) = angles(lua, &args)?;
            charge_host_nanos(lua, price::ANGLES);
            Ok(CFrame::from_parts([0.0; 3], f32m::from_euler("YXZ", rx, ry, rz)))
        };

        // (types::float32 `rotation_between`: the vectors as given, measured to the bit in a playing client)
        let cframe_from_rotation_between_vectors = |lua: &Lua, args: LuaMultiValue| {
            let a = vector_arg(lua, &args, 1, "fromRotationBetweenVectors")?;
            let b = vector_arg(lua, &args, 2, "fromRotationBetweenVectors")?;
            charge_host_nanos(lua, price::ROTATION_BETWEEN);
            Ok(CFrame::from_parts([0.0; 3], f32m::rotation_between(array(a), array(b))))
        };

        let cframe_look_at = |lua: &Lua, args: LuaMultiValue| {
            let from = vector_arg(lua, &args, 1, "lookAt")?;
            let to = vector_arg(lua, &args, 2, "lookAt")?;
            let up = optional_vector_arg(lua, &args, 3, "lookAt")?;
            charge_host_nanos(lua, price::LOOK_AT);
            Ok(look_at(from, to, up.unwrap_or(Vec3::Y)))
        };

        // lookAlong takes the direction itself: far from the origin it is not lookAt(at, at + direction), whose sum
        // rounds (Studio 0.744, tools/parity/probes/cframe_order.luau)
        let cframe_look_along = |lua: &Lua, args: LuaMultiValue| {
            let at = vector_arg(lua, &args, 1, "lookAlong")?;
            let direction = vector_arg(lua, &args, 2, "lookAlong")?;
            let up = optional_vector_arg(lua, &args, 3, "lookAlong")?;
            charge_host_nanos(lua, price::LOOK_AT);
            Ok(CFrame::from_parts(array(at), f32m::look_along(array(direction), array(up.unwrap_or(Vec3::Y)))))
        };

        // new: 0 arguments (the identity), 1 (a position), 2 (a position looking at a point), 3 (three numbers), 7 (a
        // position and a quaternion) or 12 (a position and a matrix); any other count is the client's count error. Its
        // numbers read as a client reads them: a number or a string Luau reads as one, anything else 0 (CFrame.new(1, 2,
        // "x") is at 1, 2, 0, and three Vector3s are the identity: there is no look form with an up; Studio 0.747, r-engine's tools/parity/probes/datatype_errors.luau)
        let cframe_new = |lua: &Lua, args: LuaMultiValue| {
            charge_host_nanos(lua, match (args.len(), args.front()) {
                (1, _) => price::NEW_VECTOR,
                (2, _) => price::NEW_LOOK,
                (3, _) => price::NEW_XYZ,
                (7, _) => price::NEW_QUAT,
                (12, _) => price::NEW_MATRIX,
                _ => 0,
            });
            let mut n = [0.0f32; 12];
            let read_numbers = |args: &LuaMultiValue, buf: &mut [f32; 12]| {
                for (slot, value) in buf.iter_mut().zip(args.iter()) {
                    *slot = luau_number(lua, value).unwrap_or(0.0) as f32;
                }
            };
            match args.len() {
            0 => Ok(CFrame(Mat4::IDENTITY)),

            1 => Ok(CFrame(Mat4::from_translation(vector_arg(lua, &args, 1, "new")?))),

            // Roblox's CFrame.new(from, to): looking at `to`, as G3D's CoordinateFrame looks (types::float32)
            2 => {
                let (from, to) = (vector_arg(lua, &args, 1, "new")?, vector_arg(lua, &args, 2, "new")?);
                Ok(CFrame::from_parts(array(from), f32m::look_g3d(array(to - from))))
            }

            3 => {
                read_numbers(&args, &mut n);
                Ok(CFrame(Mat4::from_translation(Vec3::new(n[0], n[1], n[2]))))
            }

            // The quaternion made unit first, then the matrix (types::float32 `rot_from_quat`, as Lerp makes one; a playing
            // client, 0.747, 134 quaternions to the bit: tools/parity/probes/cframe_new_quat.luau). A zero quaternion gives
            // not-a-number.
            7 => {
                read_numbers(&args, &mut n);
                Ok(CFrame::from_parts([n[0], n[1], n[2]], f32m::rot_from_quat([n[3], n[4], n[5], n[6]])))
            }

            12 => {
                read_numbers(&args, &mut n);
                Ok(CFrame(Mat4::from_cols_array_2d(&[
                    [n[3], n[6], n[9], 0.0],
                    [n[4], n[7], n[10], 0.0],
                    [n[5], n[8], n[11], 0.0],
                    [n[0], n[1], n[2], 1.0],
                ])))
            }

            count => Err(script_error(format!("Invalid number of arguments: {count}"), false)),
            }
        };

        TableBuilder::new(lua)?
            .with_function("Angles", cframe_angles)?
            .with_value("identity", CFrame(Mat4::IDENTITY))?
            .with_function("fromAxisAngle", cframe_from_axis_angle)?
            .with_function("fromEulerAngles", cframe_from_euler_angles)?
            .with_function("fromEulerAnglesXYZ", cframe_from_euler_angles_xyz)?
            .with_function("fromEulerAnglesYXZ", cframe_from_euler_angles_yxz)?
            .with_function("fromMatrix", cframe_from_matrix)?
            .with_function("fromOrientation", cframe_from_orientation)?
            .with_function("fromRotationBetweenVectors", cframe_from_rotation_between_vectors)?
            .with_function("lookAlong", cframe_look_along)?
            .with_function("lookAt", cframe_look_at)?
            .with_function("new", cframe_new)?
            .build_readonly()
    }
}

impl LuaUserData for CFrame {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        // (an assignment raises as a client's does: datatypes::script_error::AssignMembers)
        fields.add_meta_field("__newindex", crate::datatypes::script_error::AssignMembers("CFrame"));
        // (a member it lacks raises as a client's does, and `:` resolves methods only: datatypes::script_error::MethodMembers)
        let members = MethodMembers::new("CFrame");
        fields.add_meta_field("__index", members.index());
        fields.add_meta_field("__namecall", members.namecall());
        // Vectors come back as Luau's native vector, which is what a script's Vector3 is; each read is
        // charged to the script as the one Luau call the engine's prelude spent on it before it was native
        fields.add_field_method_get("Position", |lua, this| {
            charge_host_nanos(lua, price::MEMBER);
            Ok(native_vector(this.position()))
        });
        // (Roblox still answers its deprecated lowercase members)
        fields.add_field_method_get("p", |lua, this| {
            charge_host_nanos(lua, price::MEMBER);
            Ok(native_vector(this.position()))
        });
        fields.add_field_method_get("Rotation", |lua, this| {
            charge_host_nanos(lua, price::ROTATION);
            Ok(CFrame(Mat4::from_cols(
                this.0.x_axis,
                this.0.y_axis,
                this.0.z_axis,
                Vec3::ZERO.extend(1.0),
            )))
        });
        // (and the lowercase x / y / z, measured in a client: r-engine's tools/parity/probes/camelcase.luau)
        for name in ["X", "x"] {
            fields.add_field_method_get(name, |lua, this| {
                charge_host_nanos(lua, price::MEMBER);
                Ok(this.position().x)
            });
        }
        for name in ["Y", "y"] {
            fields.add_field_method_get(name, |lua, this| {
                charge_host_nanos(lua, price::MEMBER);
                Ok(this.position().y)
            });
        }
        for name in ["Z", "z"] {
            fields.add_field_method_get(name, |lua, this| {
                charge_host_nanos(lua, price::MEMBER);
                Ok(this.position().z)
            });
        }
        for name in ["XVector", "RightVector", "rightVector"] {
            fields.add_field_method_get(name, |lua, this| {
                charge_host_nanos(lua, price::MEMBER);
                Ok(native_vector(this.orientation().x_axis))
            });
        }
        for name in ["YVector", "UpVector", "upVector"] {
            fields.add_field_method_get(name, |lua, this| {
                charge_host_nanos(lua, price::MEMBER);
                Ok(native_vector(this.orientation().y_axis))
            });
        }
        fields.add_field_method_get("ZVector", |lua, this| {
            charge_host_nanos(lua, price::MEMBER);
            Ok(native_vector(this.orientation().z_axis))
        });
        for name in ["LookVector", "lookVector"] {
            fields.add_field_method_get(name, |lua, this| {
                charge_host_nanos(lua, price::MEMBER);
                Ok(native_vector(-this.orientation().z_axis))
            });
        }
        // (a C function in the methods table: see FuzzyEqMethod)
        fields.add_field("FuzzyEq", FuzzyEqMethod);
        fields.add_field("AngleBetween", AngleBetweenMethod);
    }

    #[allow(clippy::too_many_lines)]
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        // Methods, and the deprecated lowercase names Roblox still answers, with a playing client's argument errors (Studio
        // 0.747, r-engine's tools/parity/probes/datatype_errors.luau): Inverse and Lerp go through its reflection ("Argument 1
        // missing or nil", "Unable to cast double to CoordinateFrame"), Lerp checking self, then the alpha, then the goal;
        // the others are checked as its Luau checks them, from the calling line (self named as a `.` call names it, a later
        // argument as a `:` call does), and the spaces take any number of frames or points after self
        aliased_named!(methods, ["Inverse", "inverse"], |_| |lua: &Lua, args: LuaMultiValue| {
            let this = reflected_arg::<CFrame>(&args, 1, "CoordinateFrame")?;
            charge_host_nanos(lua, price::INVERSE);
            Ok(this.inverse())
        });
        aliased_named!(methods, ["Lerp", "lerp"], |_| |lua: &Lua, args: LuaMultiValue| {
            let this = reflected_arg::<CFrame>(&args, 1, "CoordinateFrame")?;
            let alpha = reflected_float_arg(lua, &args, 3)? as f32;
            let goal = reflected_arg::<CFrame>(&args, 2, "CoordinateFrame")?;
            charge_host_nanos(lua, price::LERP);
            let (a, b) = (this.pos(), goal.pos());
            let position = [0, 1, 2].map(|i| f32m::lerp(a[i], b[i], alpha));
            Ok(CFrame::from_parts(position, f32m::lerp_rotation(&this.rot(), &goal.rot(), alpha)))
        });
        methods.add_function("Orthonormalize", |lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, "Orthonormalize", "CFrame")?;
            charge_host_nanos(lua, price::ORTHONORMALIZE);
            Ok(CFrame::from_parts(this.pos(), f32m::orthonormalize(&this.rot())))
        });
        aliased_named!(methods, ["ToWorldSpace", "toWorldSpace"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = *luau_self::<CFrame>(&args, name, "CFrame")?;
            if args.len() <= 2 {
                let cf = if args.len() < 2 { CFrame::IDENTITY } else { *luau_arg_named::<CFrame>(&args, 2, name, "CFrame")? };
                charge_host_nanos(lua, price::TO_WORLD);
                let mut out = LuaMultiValue::new();
                out.push_back(LuaValue::UserData(lua.create_userdata(this * cf)?));
                return Ok(out);
            }
            let frames = frames_of(&args, name)?;
            charge_host_nanos(lua, price::TO_WORLD);
            let mut out = LuaMultiValue::new();
            for cf in frames {
                out.push_back(LuaValue::UserData(lua.create_userdata(this * cf)?));
            }
            Ok(out)
        });
        aliased_named!(methods, ["ToObjectSpace", "toObjectSpace"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = *luau_self::<CFrame>(&args, name, "CFrame")?;
            if args.len() <= 2 {
                let cf = if args.len() < 2 { CFrame::IDENTITY } else { *luau_arg_named::<CFrame>(&args, 2, name, "CFrame")? };
                charge_host_nanos(lua, price::TO_OBJECT);
                let mut out = LuaMultiValue::new();
                out.push_back(LuaValue::UserData(lua.create_userdata(this.inverse() * cf)?));
                return Ok(out);
            }
            let frames = frames_of(&args, name)?;
            charge_host_nanos(lua, price::TO_OBJECT);
            let inverse = this.inverse();
            let mut out = LuaMultiValue::new();
            for cf in frames {
                out.push_back(LuaValue::UserData(lua.create_userdata(inverse * cf)?));
            }
            Ok(out)
        });
        aliased_named!(methods, ["PointToWorldSpace", "pointToWorldSpace"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = *luau_self::<CFrame>(&args, name, "CFrame")?;
            if args.len() <= 2 {
                let v = single_point_of(lua, &args, name)?;
                charge_host_nanos(lua, price::POINT_TO_WORLD);
                let mut out = LuaMultiValue::new();
                out.push_back(native_vector(this.point_to_world(v)));
                return Ok(out);
            }
            let (_, points) = points_of(lua, &args, name)?;
            charge_host_nanos(lua, price::POINT_TO_WORLD);
            let mut out = LuaMultiValue::new();
            for v3 in points {
                out.push_back(native_vector(this.point_to_world(v3)));
            }
            Ok(out)
        });
        aliased_named!(methods, ["PointToObjectSpace", "pointToObjectSpace"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = *luau_self::<CFrame>(&args, name, "CFrame")?;
            if args.len() <= 2 {
                let v = single_point_of(lua, &args, name)?;
                charge_host_nanos(lua, price::POINT_TO_OBJECT);
                let mut out = LuaMultiValue::new();
                out.push_back(native_vector(this.point_to_object(v)));
                return Ok(out);
            }
            let (_, points) = points_of(lua, &args, name)?;
            charge_host_nanos(lua, price::POINT_TO_OBJECT);
            let mut out = LuaMultiValue::new();
            for v3 in points {
                out.push_back(native_vector(this.point_to_object(v3)));
            }
            Ok(out)
        });
        aliased_named!(methods, ["VectorToWorldSpace", "vectorToWorldSpace"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = *luau_self::<CFrame>(&args, name, "CFrame")?;
            if args.len() <= 2 {
                let v = single_point_of(lua, &args, name)?;
                charge_host_nanos(lua, price::VECTOR_TO_WORLD);
                let mut out = LuaMultiValue::new();
                out.push_back(native_vector(this.vector_to_world(v)));
                return Ok(out);
            }
            let (_, points) = points_of(lua, &args, name)?;
            charge_host_nanos(lua, price::VECTOR_TO_WORLD);
            let mut out = LuaMultiValue::new();
            for v3 in points {
                out.push_back(native_vector(this.vector_to_world(v3)));
            }
            Ok(out)
        });
        aliased_named!(methods, ["VectorToObjectSpace", "vectorToObjectSpace"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = *luau_self::<CFrame>(&args, name, "CFrame")?;
            if args.len() <= 2 {
                let v = single_point_of(lua, &args, name)?;
                charge_host_nanos(lua, price::VECTOR_TO_OBJECT);
                let mut out = LuaMultiValue::new();
                out.push_back(native_vector(this.vector_to_object(v)));
                return Ok(out);
            }
            let (_, points) = points_of(lua, &args, name)?;
            charge_host_nanos(lua, price::VECTOR_TO_OBJECT);
            let mut out = LuaMultiValue::new();
            for v3 in points {
                out.push_back(native_vector(this.vector_to_object(v3)));
            }
            Ok(out)
        });
        #[rustfmt::skip]
        aliased_named!(methods, ["GetComponents", "components"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, name, "CFrame")?;
            charge_host_nanos(lua, price::COMPONENTS);
            let pos = this.position();
            let transposed = this.orientation().transpose();
            Ok((
                pos.x,               pos.y,                 pos.z,
                transposed.x_axis.x, transposed.x_axis.y,   transposed.x_axis.z,
                transposed.y_axis.x, transposed.y_axis.y,   transposed.y_axis.z,
                transposed.z_axis.x, transposed.z_axis.y,   transposed.z_axis.z,
            ))
        });
        aliased_named!(methods, ["ToEulerAnglesXYZ", "toEulerAnglesXYZ"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, name, "CFrame")?;
            charge_host_nanos(lua, price::EULER);
            Ok(f32m::to_euler("XYZ", &this.rot()))
        });
        // (and their lowercase names, measured in a client: r-engine's tools/parity/probes/camelcase.luau)
        aliased_named!(methods, ["ToEulerAnglesYXZ", "toEulerAnglesYXZ"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, name, "CFrame")?;
            charge_host_nanos(lua, price::EULER);
            Ok(f32m::to_euler("YXZ", &this.rot()))
        });
        aliased_named!(methods, ["ToOrientation", "toOrientation"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, name, "CFrame")?;
            charge_host_nanos(lua, price::EULER);
            Ok(f32m::to_euler("YXZ", &this.rot()))
        });
        // ToEulerAngles(order = Enum.RotationOrder.XYZ): the three angles in x, y, z order for the rotation order named
        aliased_named!(methods, ["ToEulerAngles", "toEulerAngles"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, name, "CFrame")?;
            let order = rotation_order(args.get(1), name)?;
            charge_host_nanos(lua, price::EULER);
            Ok(f32m::to_euler(order, &this.rot()))
        });
        aliased_named!(methods, ["ToAxisAngle", "toAxisAngle"], |name| move |lua: &Lua, args: LuaMultiValue| {
            let this = luau_self::<CFrame>(&args, name, "CFrame")?;
            charge_host_nanos(lua, price::AXIS_ANGLE);
            let (axis, angle) = f32m::to_axis_angle(&this.rot());
            Ok((native_vector(Vec3::from_array(axis)), angle))
        });
        // Metamethods
        methods.add_meta_method(LuaMetaMethod::Eq, |lua, this, other: LuaValue| {
            charge_host_nanos(lua, price::EQ);
            userdata_impl_eq(lua, this, other)
        });
        methods.add_meta_method(LuaMetaMethod::ToString, userdata_impl_to_string);
        // *, + and - check their operands as a client's Luau checks do, from the calling line: the first a CFrame
        // ("invalid argument #1 (CFrame expected, got number)", the CFrame on the right of a type with no * of its own),
        // the second a Vector3 (or a CFrame, for *)
        methods.add_meta_function(LuaMetaMethod::Mul, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let this = *userdata_of::<CFrame>(Some(&lhs)).ok_or_else(|| invalid_argument(1, None, "CFrame", &lhs))?;
            let this = &this;
            match &rhs {
                LuaValue::Vector(v) => {
                    charge_host_nanos(lua, price::MUL_VECTOR);
                    return Ok(native_vector(
                        (*this * Vector3(Vec3::new(v.x(), v.y(), v.z()))).0,
                    ));
                }
                LuaValue::UserData(ud) => {
                    if let Ok(cf) = ud.borrow::<CFrame>() {
                        charge_host_nanos(lua, price::MUL_CFRAME);
                        return Ok(LuaValue::UserData(lua.create_userdata(*this * *cf)?));
                    } else if let Ok(vec) = ud.borrow::<Vector3>() {
                        charge_host_nanos(lua, price::MUL_VECTOR);
                        return Ok(native_vector((*this * *vec).0));
                    }
                }
                _ => {}
            }
            Err(invalid_argument(2, None, "Vector3", &rhs))
        });
        methods.add_meta_function(LuaMetaMethod::Add, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let (this, vec) = translation(lua, &lhs, &rhs)?;
            charge_host_nanos(lua, price::ADD_VECTOR);
            Ok(this + Vector3(vec))
        });
        methods.add_meta_function(LuaMetaMethod::Sub, |lua, (lhs, rhs): (LuaValue, LuaValue)| {
            let (this, vec) = translation(lua, &lhs, &rhs)?;
            charge_host_nanos(lua, price::ADD_VECTOR);
            Ok(this - Vector3(vec))
        });
    }
}

/// Argument `index` (1-based) of constructor `name` as a Vector3, checked as a client's Luau checks it.
fn vector_arg(lua: &Lua, args: &LuaMultiValue, index: usize, name: &str) -> LuaResult<Vec3> {
    match args.get(index - 1) {
        None => Err(missing_argument(index, Some(name), "Vector3")),
        Some(value) => VectorArg::from_lua(value.clone(), lua).map(|v| v.0).map_err(|_| invalid_argument(index, Some(name), "Vector3", value)),
    }
}

/// An optional Vector3 argument: none when not passed, else checked as [`vector_arg`] (nil passed is no Vector3).
fn optional_vector_arg(lua: &Lua, args: &LuaMultiValue, index: usize, name: &str) -> LuaResult<Option<Vec3>> {
    if index > args.len() { Ok(None) } else { vector_arg(lua, args, index, name).map(Some) }
}

/// The CFrame and the Vector3 of a + or a -.
fn translation(lua: &Lua, lhs: &LuaValue, rhs: &LuaValue) -> LuaResult<(CFrame, Vec3)> {
    let this = *userdata_of::<CFrame>(Some(lhs)).ok_or_else(|| invalid_argument(1, None, "CFrame", lhs))?;
    let vec = VectorArg::from_lua(rhs.clone(), lua).map_err(|_| invalid_argument(2, None, "Vector3", rhs))?;
    Ok((this, vec.0))
}

/// Zero-allocation fast path for the single-point (or omitted-point) call to a space method.
fn single_point_of(lua: &Lua, args: &LuaMultiValue, name: &str) -> LuaResult<Vec3> {
    match args.get(1) {
        None => Ok(Vec3::ZERO),
        Some(LuaValue::Vector(v)) => Ok(Vec3::new(v.x(), v.y(), v.z())),
        Some(value) => VectorArg::from_lua(value.clone(), lua)
            .map(|v| v.0)
            .map_err(|_| invalid_method_arg(2, name, "Vector3", value)),
    }
}

/// Self and the points after it of a space method (PointToWorldSpace and the others).
fn points_of(lua: &Lua, args: &LuaMultiValue, name: &str) -> LuaResult<(CFrame, Vec<Vec3>)> {
    let this = *luau_self::<CFrame>(args, name, "CFrame")?;
    let points = args
        .iter()
        .enumerate()
        .skip(1)
        .map(|(index, value)| VectorArg::from_lua(value.clone(), lua).map(|v| v.0).map_err(|_| invalid_method_arg(index + 1, name, "Vector3", value)))
        .collect::<LuaResult<Vec<_>>>()?;
    // (nothing after self is one zero vector, as a playing client answers: Studio 0.747, r-engine's datatype_errors.luau)
    Ok((this, if points.is_empty() { vec![Vec3::ZERO] } else { points }))
}

/// The frames after self of ToWorldSpace or ToObjectSpace (none: one identity, as a playing client answers).
fn frames_of(args: &LuaMultiValue, name: &str) -> LuaResult<Vec<CFrame>> {
    if args.len() < 2 {
        return Ok(vec![CFrame::IDENTITY]);
    }
    (2..=args.len()).map(|index| luau_arg_named::<CFrame>(args, index, name, "CFrame").map(|cf| *cf)).collect()
}

impl fmt::Display for CFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // the twelve components in GetComponents' order, 9 significant digits each ("0, 0, 0, -4.37113883e-08, ...";
        // Studio 0.744)
        let pos = self.position();
        let transposed = self.orientation().transpose();
        let mut first = true;
        for value in [pos, transposed.x_axis, transposed.y_axis, transposed.z_axis].iter().flat_map(|v| [v.x, v.y, v.z]) {
            if !first {
                f.write_str(", ")?;
            }
            first = false;
            f.write_str(&super::format_g(f64::from(value), 9))?;
        }
        Ok(())
    }
}

impl ops::Mul for CFrame {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self::Output {
        let (p, r) = (self.pos(), self.rot());
        let rv = f32m::mat_vec(&r, rhs.pos());
        CFrame::from_parts([rv[0] + p[0], rv[1] + p[1], rv[2] + p[2]], f32m::mat_mul(&r, &rhs.rot()))
    }
}

impl ops::Mul<Vector3> for CFrame {
    type Output = Vector3;
    fn mul(self, rhs: Vector3) -> Self::Output {
        Vector3(self.point_to_world(rhs.0))
    }
}

impl ops::Add<Vector3> for CFrame {
    type Output = Self;
    fn add(self, rhs: Vector3) -> Self::Output {
        CFrame(Mat4::from_cols(
            self.0.x_axis,
            self.0.y_axis,
            self.0.z_axis,
            self.0.w_axis + rhs.0.extend(0.0),
        ))
    }
}

impl ops::Sub<Vector3> for CFrame {
    type Output = Self;
    fn sub(self, rhs: Vector3) -> Self::Output {
        CFrame(Mat4::from_cols(
            self.0.x_axis,
            self.0.y_axis,
            self.0.z_axis,
            self.0.w_axis - rhs.0.extend(0.0),
        ))
    }
}

impl From<DomCFrame> for CFrame {
    fn from(v: DomCFrame) -> Self {
        let transposed = v.orientation.transpose();
        CFrame(Mat4::from_cols(
            Vector3::from(transposed.x).0.extend(0.0),
            Vector3::from(transposed.y).0.extend(0.0),
            Vector3::from(transposed.z).0.extend(0.0),
            Vector3::from(v.position).0.extend(1.0),
        ))
    }
}

impl From<CFrame> for DomCFrame {
    fn from(v: CFrame) -> Self {
        let transposed = v.orientation().transpose();
        DomCFrame {
            position: DomVector3::from(Vector3(v.position())),
            orientation: DomMatrix3::new(
                DomVector3::from(Vector3(transposed.x_axis)),
                DomVector3::from(Vector3(transposed.y_axis)),
                DomVector3::from(Vector3(transposed.z_axis)),
            ),
        }
    }
}

/// CFrame.lookAt(from, to, up): at `from`, looking along `to - from` (types::float32 `look_along`; looking at itself
/// is not-a-number, as in Roblox)
fn look_at(from: Vec3, to: Vec3, up: Vec3) -> CFrame {
    CFrame::from_parts(array(from), f32m::look_along(array(to - from), array(up)))
}

#[cfg(test)]
mod cframe_test {
    use glam::{Mat4, Vec3};
    use rbx_dom_weak::types::{CFrame as DomCFrame, Matrix3 as DomMatrix3, Vector3 as DomVector3};

    use super::CFrame;

    #[test]
    fn dom_cframe_from_cframe() {
        let dom_cframe = DomCFrame::new(
            DomVector3::new(1.0, 2.0, 3.0),
            DomMatrix3::new(
                DomVector3::new(1.0, 2.0, 3.0),
                DomVector3::new(1.0, 2.0, 3.0),
                DomVector3::new(1.0, 2.0, 3.0),
            ),
        );

        let cframe = CFrame(Mat4::from_cols(
            Vec3::new(1.0, 1.0, 1.0).extend(0.0),
            Vec3::new(2.0, 2.0, 2.0).extend(0.0),
            Vec3::new(3.0, 3.0, 3.0).extend(0.0),
            Vec3::new(1.0, 2.0, 3.0).extend(1.0),
        ));

        assert_eq!(CFrame::from(dom_cframe), cframe);
    }

    #[test]
    fn cframe_from_dom_cframe() {
        let cframe = CFrame(Mat4::from_cols(
            Vec3::new(1.0, 2.0, 3.0).extend(0.0),
            Vec3::new(1.0, 2.0, 3.0).extend(0.0),
            Vec3::new(1.0, 2.0, 3.0).extend(0.0),
            Vec3::new(1.0, 2.0, 3.0).extend(1.0),
        ));

        let dom_cframe = DomCFrame::new(
            DomVector3::new(1.0, 2.0, 3.0),
            DomMatrix3::new(
                DomVector3::new(1.0, 1.0, 1.0),
                DomVector3::new(2.0, 2.0, 2.0),
                DomVector3::new(3.0, 3.0, 3.0),
            ),
        );

        assert_eq!(DomCFrame::from(cframe), dom_cframe);
    }
}

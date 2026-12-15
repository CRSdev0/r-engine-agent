//! Lighting's time of day: TimeOfDay and ClockTime are two views of one whole second of the day, which a place file stores
//! as TimeOfDay. Measured in Roblox 0.747 (a server and a client alike, a Rojo-built place storing TimeOfDay 13:42:36,
//! 2026-11-30; probe in docs/engine.md "Lighting's time of day"):
//! - ClockTime reads the second / 3600 as a float32 (13:42:36 is 13.710000038146973), TimeOfDay as "HH:MM:SS", and
//!   GetMinutesAfterMidnight the second / 60 (822.6). A place that stores none reads 14:00:00 (the class default).
//! - Writing ClockTime: a value outside [0, 24) is 0 (25.5, 24, 24.0001, -0.0001, inf: no wrap); else the float32 value's
//!   seconds, floored (23.9999 is 23:59:59; 13.9999999 is 14:00:00, the float32 being 14; 1.5 s is 1). NaN is 20:45:52: the
//!   32-bit conversion's INT_MIN seconds, wrapped into the day.
//! - Writing TimeOfDay reads the text as boost's duration_from_string: fields split at any of `- : , .` (empty ones
//!   dropped), the hours, minutes, seconds and a fraction (any more are ignored), a leading `-` negating the whole; the
//!   duration's whole seconds (toward zero) wrapped into the day: "25:00:00" is 01:00:00, "-1:00:00" 23:00:00, "100:00:00"
//!   04:00:00, "7.5" 07:05:00, ":30" 06:00:00, "7:" 07:00:00, "12:60:61" 13:01:01, "07:30:15.7" 07:30:15, "-0:00:01.5"
//!   23:59:59, "+5" 05:00:00. A field that does not read as an integer (" 13:00:00", "13:00:00 ", "1e1", "abc", minutes or
//!   seconds past 65535) raises "bad lexical cast: source type value could not be interpreted as target", an empty text
//!   "invalid string position". A number is written as its text (9.25 is 09:25:00).
//! - SetMinutesAfterMidnight(m): m * 60 truncated to a 32-bit second (NaN and out of range: INT_MIN), wrapped into the day
//!   (-30 is 23:30:00, 1500 is 01:00:00, -0.5 s is 00:00:00).
//! - A write that leaves the second where it was fires nothing; one that moves it fires TimeOfDay's Changed and property
//!   signal, then ClockTime's.
//!
//! Not measured: a fourth field that is not digits (boost's MSVC build reads it with _atoi64, which takes anything), and
//! hours past a 32-bit second's range.

use std::rc::Rc;

use mlua::prelude::*;

use super::{Behaviors, GetterFn, SetterFn};
use crate::{
    Engine, NameId,
    derived::{ReadFn, ViewEvents, WriteFn},
    instance as core,
    lua::{convert, raise},
    value::Value,
};

const DAY: i64 = 86_400;
/// The class default's second (Lighting.TimeOfDay "14:00:00")
const DEFAULT: i64 = 14 * 3600;

const BAD_CAST: &str = "bad lexical cast: source type value could not be interpreted as target";

/// A second wrapped into the day.
fn wrap(seconds: i64) -> i64 {
    seconds.rem_euclid(DAY)
}

/// A double converted to a 32-bit integer as x86's truncating conversion does: toward zero, and INT_MIN for NaN or a value
/// out of range.
fn int32(value: f64) -> i64 {
    if (-2_147_483_648.0..2_147_483_648.0).contains(&value) { value.trunc() as i64 } else { i64::from(i32::MIN) }
}

/// boost::lexical_cast of a field to an integer type of `max`: optional `+`, then digits, nothing else.
fn field(text: &[u8], max: i64) -> Result<i64, &'static str> {
    let digits = text.strip_prefix(b"+").unwrap_or(text);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(BAD_CAST);
    }
    let mut value: i64 = 0;
    for &digit in digits {
        value = value * 10 + i64::from(digit - b'0');
        if value > max {
            return Err(BAD_CAST);
        }
    }
    Ok(value)
}

/// The second of the day a TimeOfDay text names, as a write reads it (module docs), or the error it raises.
pub fn parse(text: &[u8]) -> Result<i64, &'static str> {
    if text.is_empty() {
        return Err("invalid string position");
    }
    let negative = text[0] == b'-';
    let mut whole: i64 = 0;
    for (index, token) in text.split(|byte| b"-:,.".contains(byte)).filter(|token| !token.is_empty()).enumerate() {
        match index {
            0 => whole += field(token, i64::from(i32::MAX))? * 3600,
            1 => whole += field(token, i64::from(u16::MAX))? * 60,
            2 => whole += field(token, i64::from(u16::MAX))?,
            // (the fraction: under a second, so the whole seconds toward zero are the fields' sum either way)
            _ => {}
        }
    }
    Ok(wrap(if negative { -whole } else { whole }))
}

/// The second of the day a ClockTime write sets (module docs).
pub fn from_clock(clock: f64) -> i64 {
    let clock = clock as f32;
    // (NaN is not outside: it goes on to the 32-bit conversion, as Roblox's does)
    if !clock.is_nan() && !(0.0..24.0).contains(&clock) {
        return 0;
    }
    wrap(int32((f64::from(clock) * 3600.0).floor()))
}

/// The second of the day SetMinutesAfterMidnight(`minutes`) sets (module docs).
pub fn from_minutes(minutes: f64) -> i64 {
    wrap(int32(minutes * 60.0))
}

/// "HH:MM:SS" of a second of the day.
pub fn format(seconds: i64) -> String {
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// ClockTime of a second of the day: its hours as a float32.
pub fn clock(seconds: i64) -> f64 {
    f64::from((seconds as f64 / 3600.0) as f32)
}

/// The second of the day a stored TimeOfDay holds (a file's text read as a write reads it; none, the class default's).
pub fn seconds(stored: Option<&Value>) -> i64 {
    match stored {
        Some(Value::String(text)) => parse(text.as_bytes()).unwrap_or(DEFAULT),
        _ => DEFAULT,
    }
}

/// A value a file gives Lighting, as Roblox loads it: a ClockTime (`rojo build` writes a project's as ClockTime) sets the time
/// of day, as a write does (a place file holding ClockTime 14.5 reads 14.5 and 14:30:00, and one holding TimeOfDay "7" reads
/// 07:00:00; measured in Roblox 0.747, a server and a client). TimeOfDay holds the time: a file's text is read as a write
/// reads it when it is read (one that does not read is the class default's: not measured).
pub fn mounted(reflection: &crate::Reflection, class: crate::ClassId, name: NameId, value: Value) -> (NameId, Value) {
    if &*reflection.class(class).name != "Lighting" || Some(name) != reflection.name_id("ClockTime") {
        return (name, value);
    }
    match (reflection.name_id("TimeOfDay"), value.as_number()) {
        (Some(time_of_day), Some(hours)) => (time_of_day, Value::String(format(from_clock(hours)).into())),
        _ => (name, value),
    }
}

/// Stores `next` (a second of the day) in TimeOfDay: its text when the second moves (TimeOfDay's events, then ClockTime's
/// view's), else the stored value again, which fires nothing and is still a write (the recorder's).
fn store(state: &mut crate::State, reflection: &crate::Reflection, hooks: &crate::Hooks, id: crate::InstanceId, time_of_day: NameId, next: i64) {
    let stored = state.dom.raw_get(id, time_of_day).cloned();
    let value = match stored {
        Some(stored) if seconds(Some(&stored)) == next => stored,
        _ => Value::String(format(next).into()),
    };
    core::raw_set(state, reflection, hooks, id, time_of_day, value);
}

/// TimeOfDay's getter and setter, and ClockTime as its view (after Derived.Install: derived::add_view).
pub fn install(engine: &Rc<Engine>) {
    let reflection = &engine.reflection;
    let (Some(lighting), Some(time_of_day)) = (reflection.class_id("Lighting"), reflection.name_id("TimeOfDay")) else { return };
    {
        let mut behaviors: std::cell::RefMut<Behaviors> = engine.behaviors.borrow_mut();
        let getter: GetterFn = Rc::new(move |lua, engine, id| {
            let text = format(seconds(engine.state.borrow().dom.raw_get(id, time_of_day)));
            Ok(LuaValue::String(lua.create_string(text)?))
        });
        behaviors.add_getter(lighting, time_of_day, getter);
        let setter: SetterFn = Rc::new(move |lua, engine, id, value| {
            let class = engine.state.borrow().dom.at(id).class;
            let Some(info) = engine.reflection.class_property(class, time_of_day).cloned() else { return Ok(()) };
            let Value::String(text) = convert::coerce(lua, engine, &info, &value)? else { return Ok(()) };
            let next = match parse(text.as_bytes()) {
                Ok(next) => next,
                Err(message) => return raise(message),
            };
            let hooks = engine.hooks.borrow();
            store(&mut engine.state.borrow_mut(), &engine.reflection, &hooks, id, time_of_day, next);
            Ok(())
        });
        behaviors.add_setter(lighting, time_of_day, setter);
        // GetMinutesAfterMidnight: the second / 60; SetMinutesAfterMidnight(m): m * 60 as a 32-bit second, wrapped, stored as a
        // TimeOfDay write is
        if let Some(name) = reflection.name_id("GetMinutesAfterMidnight") {
            behaviors.add_method(lighting, name, super::method(move |_, engine, id, _| {
                let second = seconds(engine.state.borrow().dom.raw_get(id, time_of_day));
                Ok(crate::lua::values([LuaValue::Number(second as f64 / 60.0)]))
            }));
        }
        if let Some(name) = reflection.name_id("SetMinutesAfterMidnight") {
            behaviors.add_method(lighting, name, super::method(move |_, engine, id, args| {
                let next = from_minutes(args.number(1).unwrap_or(0.0));
                let hooks = engine.hooks.borrow();
                store(&mut engine.state.borrow_mut(), &engine.reflection, &hooks, id, time_of_day, next);
                Ok(crate::lua::none())
            }));
        }
    }
    let read: ReadFn = Rc::new(|stored| Value::Number(clock(seconds(stored))));
    let write: WriteFn = Rc::new(move |state, reflection, hooks, id, value| {
        let Some(hours) = value.as_number() else { return };
        store(state, reflection, hooks, id, time_of_day, from_clock(hours));
    });
    crate::derived::add_view(engine, "Lighting", "ClockTime", "TimeOfDay", ViewEvents::After, read, write);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The measured writes (module docs; Roblox 0.747, a server and a client).
    #[test]
    fn writes_land_on_the_measured_seconds() {
        let text = |t: &str| parse(t.as_bytes()).map(format);
        for (written, read) in [
            ("13:42:36", "13:42:36"),
            ("07:06:42", "07:06:42"),
            ("25:00:00", "01:00:00"),
            ("24:00:00", "00:00:00"),
            ("7", "07:00:00"),
            ("7:30", "07:30:00"),
            ("1:2:3", "01:02:03"),
            ("07:30:15.5", "07:30:15"),
            ("07:30:15.7", "07:30:15"),
            ("12:60:61", "13:01:01"),
            ("-1:00:00", "23:00:00"),
            ("100:00:00", "04:00:00"),
            ("9", "09:00:00"),
            ("9.25", "09:25:00"),
            ("7.5", "07:05:00"),
            ("00:00:00.9", "00:00:00"),
            ("23:59:59.9", "23:59:59"),
            ("-0:00:01.5", "23:59:59"),
            ("1:2:3:4", "01:02:03"),
            ("7:", "07:00:00"),
            (":30", "06:00:00"),
            ("+5", "05:00:00"),
        ] {
            assert_eq!(text(written), Ok(read.to_string()), "{written}");
        }
        for bad in [" 13:00:00", "13:00:00 ", "abc", "1e1", "1e20", "0:70000"] {
            assert_eq!(parse(bad.as_bytes()), Err(BAD_CAST), "{bad}");
        }
        assert_eq!(parse(b""), Err("invalid string position"));
        for (written, read) in [
            (7.1117, "07:06:42"),
            (13.71, "13:42:36"),
            (25.5, "00:00:00"),
            (-1.25, "00:00:00"),
            (24.0, "00:00:00"),
            (48.0, "00:00:00"),
            (13.9999999, "14:00:00"),
            (0.0001, "00:00:00"),
            (12.000138888, "12:00:00"),
            (12.000416, "12:00:01"),
            (1e9, "00:00:00"),
            (-1e9, "00:00:00"),
            (f64::INFINITY, "00:00:00"),
            (f64::NAN, "20:45:52"),
            (23.9999, "23:59:59"),
            (24.0001, "00:00:00"),
            (-0.0001, "00:00:00"),
            (1.0 / 7200.0, "00:00:00"),
            (3.0 / 7200.0, "00:00:01"),
            (5.0 / 7200.0, "00:00:02"),
            (-0.5, "00:00:00"),
        ] {
            assert_eq!(format(from_clock(written)), read, "{written}");
        }
        for (minutes, read) in [(600.5, "10:00:30"), (-30.0, "23:30:00"), (1500.0, "01:00:00"), (0.5 / 60.0, "00:00:00"), (1.5 / 60.0, "00:00:01"), (0.01, "00:00:00"), (600.75, "10:00:45"), (-0.5 / 60.0, "00:00:00"), (f64::NAN, "20:45:52"), (1e12, "20:45:52")] {
            assert_eq!(format(from_minutes(minutes)), read, "{minutes}");
        }
        // (reads: ClockTime a float32 of the hours)
        assert_eq!(clock(parse(b"13:42:36").unwrap()), 13.710_000_038_146_973);
        assert_eq!(clock(parse(b"07:06:42").unwrap()), 7.111_666_679_382_324);
        assert_eq!(clock(parse(b"23:59:59").unwrap()), 23.999_721_527_099_61);
        assert_eq!(seconds(None), DEFAULT);
    }
}

//! ScriptEditorService's two calls for a script no editor has open (issue 78): `GetEditorSource(script): string` and
//! `UpdateSourceAsync(script, callback: (string) -> string?): ()`, as Studio's own code makes them. A game script never reaches them (the
//! service is hidden from it, and the calls' Call permit needs Plugin: lua/capabilities.rs). Measured alike on Roblox 0.747 (a
//! playing client's and a server's job at identity 4, two captures each) and in a Studio 0.748 playtest (a local plugin at identity 5,
//! its server and client, two playtests, and its edit DataModel): tools/parity/probes/script_editor.luau.
//!
//! - **GetEditorSource** answers the script's Source as code allowed to read it reads it (the text a write of the property or an
//!   update left; lua/modules.rs read_source), a Script's, a LocalScript's and a ModuleScript's alike. It does not yield and takes nil
//!   and an Instance of another class as no script: "Attempt to get editor source of nil script"; no argument at all is "Argument 1
//!   missing or nil", any other value "Unable to cast value to Object".
//! - **UpdateSourceAsync** casts its two arguments last to first, as a yielding method's: "Argument 2 missing or nil", "Unable to cast
//!   <value> to Function", "Argument 1 missing or nil", "Unable to cast value to Object", "Argument 1 is invalid: expected
//!   'LuaSourceContainer' instance type". Then it calls the callback once, at once and on the caller's behalf (the caller's identity
//!   and VM), with the script's text as its one argument, and does not yield. One result: nil leaves the script as it was; any other
//!   value becomes its new Source, as a write of the property does (Changed and the property's signal fire once, a module already
//!   required stays as its VM loaded it, a VM that requires it after loads the new text), a string as it is and any other value as its
//!   text ([`text_of`]). A write of Source inside the callback is overwritten by its result. No result, more than one, or a callback
//!   that yields (it is not waited for: it goes on as a thread of its own when its wait ends, and what it returns then is dropped)
//!   raise "ScriptEditorService: Unexpected error (Incorrect number of return values.) while invoking UpdateSourceAsync"; an error in
//!   the callback raises "ScriptEditorService: Unexpected error (Unexpected error (<its message>) while invoking callback) while
//!   invoking UpdateSourceAsync", a message that is not text read as nothing. A failed update leaves the script as it was. It returns
//!   nothing.

use std::{cell::RefCell, rc::Rc};

use mlua::prelude::*;

use super::{Behaviors, method};
use crate::{
    Engine, InstanceId,
    lua::{Flow, none, raise, values},
};

/// What a callback that answers no value, more than one, or yields raises
const RETURN_COUNT: &str = "ScriptEditorService: Unexpected error (Incorrect number of return values.) while invoking UpdateSourceAsync";

pub(super) fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors) {
    let reflection = engine.reflection.clone();
    let Some(service) = reflection.class_id("ScriptEditorService") else { return };
    let Some(container) = reflection.class_id("LuaSourceContainer") else { return };
    if let Some(name) = reflection.name_id("GetEditorSource") {
        behaviors.add_method(service, name, method(move |lua, engine, _, args| {
            let script = match args.get(1) {
                LuaValue::Nil if args.len() < 2 => return raise("Argument 1 missing or nil"),
                LuaValue::Nil => None,
                value => match crate::lua::instance_id(value) {
                    Some(id) => Some(id),
                    None => return raise("Unable to cast value to Object"),
                },
            };
            let Some(script) = script.filter(|&id| is_script(engine, id, container)) else {
                return raise("Attempt to get editor source of nil script");
            };
            let text = read(engine, script)?;
            Ok(values([LuaValue::String(lua.create_string(&text)?)]))
        }));
    }
    if let Some(name) = reflection.name_id("UpdateSourceAsync") {
        // (the callback runs on a coroutine the caller's thread makes, which takes the caller's context: lua/vms.rs)
        let runner: Rc<RefCell<Option<LuaFunction>>> = Rc::default();
        behaviors.add_method(service, name, method(move |lua, engine, _, args| {
            let callback = match args.get(2) {
                LuaValue::Function(callback) => callback.clone(),
                LuaValue::Nil => return raise("Argument 2 missing or nil"),
                other => return raise(format!("Unable to cast {} to Function", crate::lua::arguments::cast_name(engine, other))),
            };
            let script = match args.get(1) {
                LuaValue::Nil => return raise("Argument 1 missing or nil"),
                value => match crate::lua::instance_id(value) {
                    Some(id) if is_script(engine, id, container) => id,
                    Some(_) => return raise("Argument 1 is invalid: expected 'LuaSourceContainer' instance type"),
                    None => return raise("Unable to cast value to Object"),
                },
            };
            let text = read(engine, script)?;
            let cached = runner.borrow().clone();
            let run = match cached {
                Some(run) => run,
                None => {
                    let run = lua
                        .load(RUN_CALLBACK)
                        .set_name("=r-interface.editor")
                        .set_environment(lua.globals())
                        .into_function()?
                        .call::<LuaFunction>(())?;
                    *runner.borrow_mut() = Some(run.clone());
                    run
                }
            };
            let (finished, results): (bool, LuaTable) = run.call((callback, lua.create_string(&text)?))?;
            let count = results.raw_get::<i64>("n")? - 1;
            if !results.raw_get::<bool>(1)? {
                let message = match results.raw_get::<LuaValue>(2)? {
                    LuaValue::String(text) => text.to_string_lossy(),
                    value @ (LuaValue::Number(_) | LuaValue::Integer(_)) => lua.coerce_string(value)?.map(|text| text.to_string_lossy()).unwrap_or_default(),
                    _ => String::new(),
                };
                return raise(format!("ScriptEditorService: Unexpected error (Unexpected error ({message}) while invoking callback) while invoking UpdateSourceAsync"));
            }
            if !finished || count != 1 {
                return raise(RETURN_COUNT);
            }
            let result = results.raw_get::<LuaValue>(2)?;
            if !result.is_nil() {
                let source = text_of(lua, engine, &result)?;
                crate::lua::instance::write_source(engine, script, &source);
            }
            Ok(none())
        }));
    }
}

/// Runs a callback on a new coroutine of the running thread: whether it finished, and coroutine.resume's results packed
const RUN_CALLBACK: &str = "local create, resume, status, pack = coroutine.create, coroutine.resume, coroutine.status, table.pack
return function(Callback, Text)
	local Thread = create(Callback)
	local Results = pack(resume(Thread, Text))
	return status(Thread) == 'dead', Results
end";

/// Whether `id` is a LuaSourceContainer (a Script, LocalScript or ModuleScript)
fn is_script(engine: &Engine, id: InstanceId, container: crate::ClassId) -> bool {
    engine.state.borrow().dom.get(id).is_some_and(|instance| engine.reflection.class(instance.class).is_a(container))
}

/// The script's text as an allowed Source read gives it ("" for none), or that read's error
fn read(engine: &Engine, script: InstanceId) -> Result<Vec<u8>, Flow> {
    match crate::lua::modules::read_source(engine, script) {
        Ok(text) => Ok(text.as_deref().unwrap_or_default().to_vec()),
        Err(problem) => Err(Flow::Error(crate::ScriptError::at_caller(problem))),
    }
}

/// The text a callback's result other than nil becomes (measured: a string as it is, a number as C's `%.20g` writes it (5 is "5", 0.1
/// is "0.10000000000000000555"), a boolean "true" or "false", a table "{}", an Instance "Instance", a function "function", a Vector3
/// as its tostring "1, 2, 3"); another value as its tostring (not measured)
fn text_of(lua: &Lua, engine: &Engine, value: &LuaValue) -> Result<Vec<u8>, Flow> {
    Ok(match value {
        LuaValue::String(text) => text.as_bytes().to_vec(),
        LuaValue::Number(number) => percent_g(*number, 20).into_bytes(),
        LuaValue::Integer(number) => percent_g(*number as f64, 20).into_bytes(),
        LuaValue::Boolean(flag) => flag.to_string().into_bytes(),
        LuaValue::Table(_) => b"{}".to_vec(),
        LuaValue::Function(_) => b"function".to_vec(),
        other if crate::lua::instance_id(other).is_some() => b"Instance".to_vec(),
        other => {
            let _ = engine;
            let text: LuaString = lua.globals().get::<LuaFunction>("tostring")?.call(other.clone())?;
            text.as_bytes().to_vec()
        }
    })
}

/// C's `%.<precision>g` of `number`: `precision` significant digits, trailing zeros dropped, in exponent form (`1e+20`) when the
/// exponent is below -4 or at least `precision`
pub(crate) fn percent_g(number: f64, precision: usize) -> String {
    if !number.is_finite() {
        return if number.is_nan() { "nan".into() } else if number > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if number == 0.0 {
        return if number.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let scientific = format!("{:.*e}", precision - 1, number);
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |text: String| if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text };
    if exponent < -4 || exponent >= precision as i32 {
        format!("{}e{}{:02}", trim(mantissa.to_string()), if exponent < 0 { '-' } else { '+' }, exponent.abs())
    } else {
        trim(format!("{:.*}", (precision as i32 - 1 - exponent).max(0) as usize, number))
    }
}

#[cfg(test)]
mod tests {
    use super::percent_g;

    /// C's %.20g, as the callback's numbers are written (measured: 5 and 0.1)
    #[test]
    fn numbers_are_written_as_c_writes_them_with_twenty_digits() {
        assert_eq!(percent_g(5.0, 20), "5");
        assert_eq!(percent_g(0.1, 20), "0.10000000000000000555");
        assert_eq!(percent_g(-2.5, 20), "-2.5");
        assert_eq!(percent_g(1e20, 20), "1e+20");
        assert_eq!(percent_g(123456789.0, 20), "123456789");
        assert_eq!(percent_g(0.0001, 20), "0.00010000000000000000479");
        assert_eq!(percent_g(0.00001, 20), "1.0000000000000000818e-05");
        assert_eq!(percent_g(1.0 / 3.0, 20), "0.33333333333333331483");
    }
}

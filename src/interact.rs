//! Harness-side UI input helpers (`Context.Click`, `Context.Type`, `Context.Key`) and TextBox focus for a play client.
//!
//! These are harness tools, not RobloxScript capabilities: `VirtualInputManager`'s RobloxScript methods keep refusing a
//! game script as Roblox does, while a harness can drive the same client GUI with:
//! - `Context.Click(x, y)`: clicks the topmost clickable GuiObject at screen pixels (layout coordinates, the same
//!   `screenRect`/`rect` `r-engine run --inspect` reports; the topbar inset included), returns the object it clicked (or
//!   `nil`). A GuiButton gets `MouseButton1Down`, `InputBegan`, then on release `MouseButton1Click`, `MouseButton1Up`,
//!   `Activated` (with the InputObject and click count 1) and `InputEnded`; a TextBox takes focus and gets `InputBegan` /
//!   `InputEnded`; any Active GuiObject is a sink and gets `InputBegan` / `InputEnded`. Objects under a non-Active frame
//!   are reached as on a client; hidden, clipped and off-screen objects are not. `UserInputService.InputBegan` /
//!   `InputEnded` fire with `gameProcessedEvent` true when the GUI took the click.
//! - `Context.Type(text)`: inserts text at the focused TextBox's `CursorPosition` (up to the character boundary),
//!   writes `Text` (firing its `Changed` signal), and leaves the caret after it.
//! - `Context.Key(name)`: an `Enum.KeyCode` name (e.g. `"Return"`, `"Escape"`, `"Backspace"`, `"Delete"`, `"K"`). A
//!   focused TextBox edits its text with Backspace/Delete (and a newline on Return when `MultiLine`, else Return releases
//!   focus as submitted); Escape releases focus; otherwise the key fires `UserInputService.InputBegan` / `InputEnded` and
//!   is delivered to ContextActionService bindings and InputActions.
//!
//! TextBox focus (`TextBox:CaptureFocus`, `ReleaseFocus`, `IsFocused`, `UserInputService:GetFocusedTextBox`) is kept
//! here: one focused box per engine (`State::focused_text_box`), `Focused` / `FocusLost(submitted, InputObject?)`,
//! `UserInputService.TextBoxFocused` / `TextBoxFocusReleased`, caret reset to -1 on release, and `ClearTextOnFocus`
//! emptying the text on focus (when `TextEditable`). This is a small harness input layer, not the full r-interface input
//! model: no drags, multi-click selection, scroll wheels, touch, gamepad or caret hit-testing (a click puts the caret at
//! the end of the text).

use std::rc::Rc;

use mlua::prelude::*;
use rbx_dom_weak::types as dom;

use crate::{
    Engine, InstanceId, State, Value,
    instance as core,
    lua::{convert, instance_value, none, values},
    services::{self, Behaviors, MethodFn, method},
    value::Str,
};

pub(crate) fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors) {
    let reflection = engine.reflection.clone();
    if let Some(text_box) = reflection.class_id("TextBox") {
        if let Some(name) = reflection.name_id("CaptureFocus") {
            behaviors.add_method(
                text_box,
                name,
                method(|lua, engine, id, _| {
                    if let Err(error) = focus(lua, engine, id, true, None) {
                        return crate::lua::raise(error);
                    }
                    Ok(none())
                }),
            );
        }
        if let Some(name) = reflection.name_id("ReleaseFocus") {
            behaviors.add_method(
                text_box,
                name,
                method(|_lua, engine, id, args| {
                    unfocus(engine, id, matches!(args.get(1), LuaValue::Boolean(true)), None, true);
                    Ok(none())
                }),
            );
        }
        if let Some(name) = reflection.name_id("IsFocused") {
            behaviors.add_method(
                text_box,
                name,
                method(|_lua, engine, id, _| Ok(values([LuaValue::Boolean(focused(engine) == Some(id))]))),
            );
        }
    }
    if let Some(input) = reflection.class_id("UserInputService")
        && let Some(name) = reflection.name_id("GetFocusedTextBox")
    {
        let method_fn: MethodFn = std::rc::Rc::new(move |lua, engine, _, _| match focused(engine) {
            Some(id) => Ok(values([instance_value(lua, engine, id)?])),
            None => Ok(values([LuaValue::Nil])),
        });
        behaviors.add_method(input, name, method_fn);
    }
}

fn class_is(engine: &Engine, id: InstanceId, class: &str) -> bool {
    engine.state.borrow().dom.get(id).is_some_and(|instance| engine.reflection.is_a(instance.class, class))
}

fn raw_value(engine: &Engine, id: InstanceId, name: &str) -> Option<Value> {
    let name = engine.reflection.name_id(name)?;
    engine.state.borrow().dom.raw_get(id, name).cloned()
}

fn bool_prop(engine: &Engine, id: InstanceId, name: &str) -> Option<bool> {
    raw_value(engine, id, name).and_then(|value| value.as_bool())
}

fn number_prop(engine: &Engine, id: InstanceId, name: &str) -> Option<f64> {
    raw_value(engine, id, name).and_then(|value| value.as_number())
}

fn text_bytes(engine: &Engine, id: InstanceId) -> Vec<u8> {
    match raw_value(engine, id, "Text") {
        Some(Value::String(text)) => text.as_bytes().to_vec(),
        _ => Vec::new(),
    }
}

fn set_text(engine: &Engine, id: InstanceId, bytes: &[u8]) {
    if let Some(name) = engine.reflection.name_id("Text") {
        crate::lua::instance::set_property(engine, id, name, Value::String(Str::new(bytes)));
    }
}

fn set_number(engine: &Engine, id: InstanceId, name: &str, value: f64) {
    if let Some(name) = engine.reflection.name_id(name) {
        crate::lua::instance::set_property(engine, id, name, Value::Number(value));
    }
}

fn fire(engine: &Engine, id: InstanceId, event: &str, args: Vec<Value>) {
    if let Some(name) = engine.reflection.name_id(event) {
        core::fire_event(&mut engine.state.borrow_mut(), id, name, args);
    }
}

fn service(engine: &Engine, name: &str) -> Option<InstanceId> {
    services::find_service(engine, engine.world().game, name)
}

pub(crate) fn focused(engine: &Engine) -> Option<InstanceId> {
    let state = engine.state.borrow();
    let id = state.focused_text_box?;
    state.dom.get(id).is_some().then_some(id)
}

fn set_focused(engine: &Engine, id: Option<InstanceId>) {
    engine.state.borrow_mut().focused_text_box = id;
}

fn new_input(engine: &Rc<Engine>, kind: &str, state_name: &str, key: Option<&str>, x: f64, y: f64) -> Option<InstanceId> {
    let reflection = &engine.reflection;
    let class = reflection.class_id("InputObject")?;
    let kind_item = reflection.enum_item("UserInputType", kind)?;
    let state_item = reflection.enum_item("UserInputState", state_name)?;
    let key_item = key.and_then(|key| reflection.enum_item("KeyCode", key)).or_else(|| reflection.enum_item("KeyCode", "None"))?;
    let mut state = engine.state.borrow_mut();
    let id = core::create_named(&mut state, reflection, class, "InputObject");
    let set = |state: &mut State, name: &str, value: Value| {
        if let Some(name) = reflection.name_id(name) {
            core::raw_set_silent(state, reflection, id, name, value);
        }
    };
    set(&mut state, "UserInputType", Value::EnumItem(kind_item));
    set(&mut state, "UserInputState", Value::EnumItem(state_item));
    set(&mut state, "KeyCode", Value::EnumItem(key_item));
    set(&mut state, "Position", Value::Vector3(dom::Vector3::new(x as f32, y as f32, 0.0)));
    set(&mut state, "Delta", Value::Vector3(dom::Vector3::new(0.0, 0.0, 0.0)));
    Some(id)
}

fn set_input_state(engine: &Engine, object: InstanceId, state_name: &str) {
    let Some(item) = engine.reflection.enum_item("UserInputState", state_name) else { return };
    if let Some(name) = engine.reflection.name_id("UserInputState") {
        let mut state = engine.state.borrow_mut();
        core::raw_set_silent(&mut state, &engine.reflection, object, name, Value::EnumItem(item));
    }
}

fn lua_error(message: impl Into<String>) -> LuaError {
    LuaError::runtime(message.into())
}

pub(crate) fn focus(lua: &Lua, engine: &Rc<Engine>, id: InstanceId, capture: bool, input_object: Option<InstanceId>) -> Result<(), String> {
    if focused(engine) == Some(id) {
        return Ok(());
    }
    if let Some(current) = focused(engine) {
        unfocus(engine, current, false, input_object, !capture);
    }
    set_focused(engine, Some(id));
    fire(engine, id, "Focused", vec![]);
    if let Some(uis) = service(engine, "UserInputService") {
        fire(engine, uis, "TextBoxFocused", vec![Value::Instance(id)]);
    }
    if bool_prop(engine, id, "ClearTextOnFocus").unwrap_or(true) && bool_prop(engine, id, "TextEditable").unwrap_or(true) {
        set_text(engine, id, b"");
    }
    let length = text_bytes(engine, id).len() as f64;
    set_number(engine, id, "CursorPosition", length + 1.0);
    set_number(engine, id, "SelectionStart", -1.0);
    let _ = lua;
    Ok(())
}

pub(crate) fn unfocus(engine: &Rc<Engine>, id: InstanceId, submitted: bool, input_object: Option<InstanceId>, released: bool) {
    if focused(engine) != Some(id) {
        return;
    }
    set_focused(engine, None);
    let mut args = vec![Value::Bool(submitted)];
    if let Some(object) = input_object {
        args.push(Value::Instance(object));
    }
    fire(engine, id, "FocusLost", args);
    if released {
        if let Some(uis) = service(engine, "UserInputService") {
            fire(engine, uis, "TextBoxFocusReleased", vec![Value::Instance(id)]);
        }
        set_number(engine, id, "CursorPosition", -1.0);
        set_number(engine, id, "SelectionStart", -1.0);
    }
}

fn previous_char(bytes: &[u8], at: usize) -> usize {
    if at == 0 {
        return 0;
    }
    let mut index = at - 1;
    while index > 0 && bytes[index] & 0xC0 == 0x80 {
        index -= 1;
    }
    index
}

fn next_char(bytes: &[u8], at: usize) -> usize {
    if at >= bytes.len() {
        return bytes.len();
    }
    let mut index = at + 1;
    while index < bytes.len() && bytes[index] & 0xC0 == 0x80 {
        index += 1;
    }
    index
}

fn insert_text(engine: &Rc<Engine>, id: InstanceId, inserted: &[u8]) -> Result<(), String> {
    if !bool_prop(engine, id, "TextEditable").unwrap_or(true) {
        return Err("the focused TextBox is not TextEditable".into());
    }
    let mut bytes = text_bytes(engine, id);
    let length = bytes.len();
    let cursor = number_prop(engine, id, "CursorPosition").unwrap_or(length as f64 + 1.0);
    let at = if cursor.is_finite() {
        ((cursor.round() as i64 - 1).clamp(0, length as i64)) as usize
    } else {
        length
    };
    bytes.splice(at..at, inserted.iter().copied());
    set_text(engine, id, &bytes);
    let end = bytes.len() as f64 + 1.0;
    set_number(engine, id, "CursorPosition", end);
    set_number(engine, id, "SelectionStart", -1.0);
    Ok(())
}

fn delete_text(engine: &Rc<Engine>, id: InstanceId, before: bool) -> Result<(), String> {
    if !bool_prop(engine, id, "TextEditable").unwrap_or(true) {
        return Err("the focused TextBox is not TextEditable".into());
    }
    let mut bytes = text_bytes(engine, id);
    let length = bytes.len();
    let cursor = number_prop(engine, id, "CursorPosition").unwrap_or(length as f64 + 1.0);
    let caret = if cursor.is_finite() {
        ((cursor.round() as i64 - 1).clamp(0, length as i64)) as usize
    } else {
        length
    };
    let (from, to) = if before {
        (previous_char(&bytes, caret), caret)
    } else {
        (caret, next_char(&bytes, caret))
    };
    if from < to {
        bytes.drain(from..to);
        set_text(engine, id, &bytes);
        set_number(engine, id, "CursorPosition", from as f64 + 1.0);
        set_number(engine, id, "SelectionStart", -1.0);
    }
    Ok(())
}

/// `Context.Click(x, y)`: click at screen pixels (layout coordinates, topbar inset included); the object clicked or nil.
pub fn click(lua: &Lua, engine: &Rc<Engine>, x: f64, y: f64) -> LuaResult<Option<InstanceId>> {
    if engine.options.server() || engine.options.edit_mode() {
        return Err(lua_error("Context.Click: a play client run expected"));
    }
    if !x.is_finite() || !y.is_finite() {
        return Err(lua_error("Context.Click: finite screen coordinates expected"));
    }
    let objects = crate::gui::hit::screen_objects_at(engine, x, y);
    let target = {
        let state = engine.state.borrow();
        objects.into_iter().find(|&id| {
            let Some(instance) = state.dom.get(id) else { return false };
            let reflection = &engine.reflection;
            let class = instance.class;
            let active = reflection
                .name_id("Active")
                .and_then(|name| state.dom.raw_get(id, name))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            reflection.is_a(class, "GuiButton") || reflection.is_a(class, "TextBox") || active
        })
    };
    let text_box = target.filter(|&id| class_is(engine, id, "TextBox"));
    let button = target.filter(|&id| class_is(engine, id, "GuiButton"));
    let object = new_input(engine, "MouseButton1", "Begin", None, x, y).ok_or_else(|| lua_error("Context.Click: InputObject unavailable"))?;
    if let Some(current) = focused(engine)
        && Some(current) != text_box
    {
        unfocus(engine, current, false, Some(object), true);
    }
    if let Some(id) = text_box {
        focus(lua, engine, id, false, Some(object)).map_err(lua_error)?;
    }
    if let Some(id) = target {
        if button == Some(id) {
            fire(engine, id, "MouseButton1Down", vec![Value::Number(x), Value::Number(y)]);
        }
        fire(engine, id, "InputBegan", vec![Value::Instance(object)]);
    }
    let processed = target.is_some();
    if let Some(uis) = service(engine, "UserInputService") {
        fire(engine, uis, "InputBegan", vec![Value::Instance(object), Value::Bool(processed)]);
    }
    set_input_state(engine, object, "End");
    if let Some(id) = button {
        fire(engine, id, "MouseButton1Click", vec![]);
        fire(engine, id, "MouseButton1Up", vec![Value::Number(x), Value::Number(y)]);
        fire(engine, id, "Activated", vec![Value::Instance(object), Value::Number(1.0)]);
        fire(engine, id, "InputEnded", vec![Value::Instance(object)]);
    } else if let Some(id) = target {
        fire(engine, id, "InputEnded", vec![Value::Instance(object)]);
    }
    if let Some(uis) = service(engine, "UserInputService") {
        fire(engine, uis, "InputEnded", vec![Value::Instance(object), Value::Bool(processed)]);
    }
    crate::scheduler::flush_deferred(lua, engine)?;
    Ok(target)
}

/// `Context.Type(text)`: type into the focused TextBox.
pub fn type_text(lua: &Lua, engine: &Rc<Engine>, text: &LuaString) -> LuaResult<bool> {
    let Some(id) = focused(engine) else {
        return Err(lua_error("Context.Type: no TextBox is focused (Context.Click one first or call TextBox:CaptureFocus)"));
    };
    insert_text(engine, id, &text.as_bytes()).map_err(lua_error)?;
    crate::scheduler::flush_deferred(lua, engine)?;
    Ok(true)
}

/// `Context.Key(name)`: press and release a KeyCode by name.
pub fn key(lua: &Lua, engine: &Rc<Engine>, name: &str) -> LuaResult<bool> {
    let Some(item) = engine.reflection.enum_item("KeyCode", name) else {
        return Err(lua_error(format!("Context.Key: unknown Enum.KeyCode {name}")));
    };
    let mut handled_by_text = false;
    if let Some(id) = focused(engine) {
        handled_by_text = true;
        match name {
            "Return" | "Enter" | "KPEnter" => {
                if bool_prop(engine, id, "MultiLine").unwrap_or(false) {
                    insert_text(engine, id, b"\n").map_err(lua_error)?;
                } else {
                    unfocus(engine, id, true, None, true);
                }
            }
            "Escape" => unfocus(engine, id, false, None, true),
            "Backspace" => delete_text(engine, id, true).map_err(lua_error)?,
            "Delete" => delete_text(engine, id, false).map_err(lua_error)?,
            _ => {}
        }
    }
    if !handled_by_text {
        let object = new_input(engine, "Keyboard", "Begin", Some(name), 0.0, 0.0).ok_or_else(|| lua_error("Context.Key: InputObject unavailable"))?;
        if let Some(uis) = service(engine, "UserInputService") {
            fire(engine, uis, "InputBegan", vec![Value::Instance(object), Value::Bool(false)]);
        }
        let _ = crate::services::context_actions::deliver(lua, engine, object)?;
        crate::services::input_actions::deliver(engine, item, true);
        set_input_state(engine, object, "End");
        if let Some(uis) = service(engine, "UserInputService") {
            fire(engine, uis, "InputEnded", vec![Value::Instance(object), Value::Bool(false)]);
        }
        let _ = crate::services::context_actions::deliver(lua, engine, object)?;
        crate::services::input_actions::deliver(engine, item, false);
    }
    crate::scheduler::flush_deferred(lua, engine)?;
    Ok(true)
}

/// `Context.GlbBounds(path)`: the bounding box and counts of a local `.glb` file (glTF 2.0 binary).
pub fn glb_bounds(lua: &Lua, engine: &Rc<Engine>, path: &str) -> LuaResult<LuaTable> {
    let resolved = engine.options.local_file(path).unwrap_or_else(|| std::path::PathBuf::from(path));
    let bytes = std::fs::read(&resolved).map_err(|error| lua_error(format!("Context.GlbBounds: {}: {error}", resolved.display())))?;
    let info = crate::glb::read(&bytes).map_err(|error| lua_error(format!("Context.GlbBounds: {path}: {error}")))?;
    let vector = |lua: &Lua, v: [f32; 3]| -> LuaResult<LuaValue> {
        convert::to_lua(lua, engine, &Value::Vector3(dom::Vector3::new(v[0], v[1], v[2])))
    };
    let size = [info.max[0] - info.min[0], info.max[1] - info.min[1], info.max[2] - info.min[2]];
    let center = [(info.min[0] + info.max[0]) * 0.5, (info.min[1] + info.max[1]) * 0.5, (info.min[2] + info.max[2]) * 0.5];
    let table = lua.create_table()?;
    table.set("min", vector(lua, info.min)?)?;
    table.set("max", vector(lua, info.max)?)?;
    table.set("size", vector(lua, size)?)?;
    table.set("center", vector(lua, center)?)?;
    table.set("vertices", info.vertices)?;
    table.set("triangles", info.triangles)?;
    table.set("meshes", info.meshes)?;
    table.set("primitives", info.primitives)?;
    Ok(table)
}

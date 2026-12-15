//! ContextActionService: the actions scripts bind, what a bind and an unbind call, and which handlers an input runs. The core keeps the
//! bindings; a host that replays device input (a Layer) hands each input to [`deliver`], and one that draws touch buttons gives the
//! core its [`TouchButtons`].
//!
//! Measured in Roblox playing clients and servers (Studio 0.747, two sessions of each case alike; the key, mouse and script cases
//! also on 0.748): the script side tools/parity/probes/context_actions.luau, context_action_args.luau and context_action_covers.luau,
//! the device side with the client's own key, mouse, touch and gamepad input (VirtualInputManager).
//!
//! - **Order.** The bindings are one list by priority, the lowest first, and among equal priorities in the order they were bound; a
//!   binding's stackOrder is its place in that list now (GetBoundActionInfo), and the top of the list is asked first. Binding a bound
//!   name binds it anew, at the end of its priority, without the title, image and description it had.
//! - **Arguments** are cast from the last to the first: the priority (an int: a bool is 0 or 1, a number or the text of one is rounded
//!   half away from zero, one an int cannot hold is -2147483648), the touch button flag (a bool, a number, "true" and "false" in any
//!   case), the function (a newproxy, an Enum or a thread is taken, as no function), the name (a string parameter). Then a server
//!   raises "ContextActionService:BindAction can only be called from a local script", and an empty name "... called with an empty
//!   actionName". The inputs are read one by one, in their order: an item of KeyCode, UserInputType or PlayerActions, or a string
//!   (kept as it is); any other value, an explicit nil too, raises "... called with an invalid hotkey ...", with the Cancels of the
//!   inputs before it sent and nothing bound. The three binding methods all say BindAction.
//! - **Cancel.** Binding an input whose top binding is another action's (or the name's own) calls that binding's handler with Cancel,
//!   once for each input, whatever the two priorities ([`covers`]); an unbind calls the handler it takes out, after the action is
//!   gone; a bind of a bound name does both. UnbindAllActions calls none. Each Cancel comes inside the call, on a thread of its own,
//!   with an InputObject of its own (parentless, UserInputType and KeyCode None, UserInputState Cancel, Position and Delta 0). What a
//!   handler binds or unbinds meanwhile counts: the bind goes on with the bindings as they are then.
//! - **A selection's start** ([`selection_started`], the host's): GuiService.SelectedObject going from nil to an object while
//!   GuiNavigationEnabled is true cancels the top binding of each of [`NAVIGATION_KEYS`], in that order, as a bind of them would.
//! - **A handler** runs on a new thread each time, whose bottom it is, with the binding script's identity and globals, and may yield. Its
//!   first value passes the input on only when it is Enum.ContextActionResult.Pass: anything else, nothing, a yield and an error sink
//!   it. An error is logged as an uncaught one (ScriptContext.Error fires) and then "ContextActionService: Unexpected error while
//!   invoking callback: <message>" (no message for an error that is no string). A handler that is no function, or whose script was
//!   disabled or destroyed, is not called and sinks the input; its binding stays.
//! - **Input** ([`deliver`]): the bindings that take it ([`takes`]) as they were when it came run from the top until one sinks it; what
//!   a handler binds or unbinds meanwhile changes nothing for that input. Begin, Change and End each start at the top: an End goes to
//!   a binding that never had the Begin. Input a GUI took (gameProcessed: over an Active object or a ScrollingFrame, a selection's
//!   navigation presses, a selected button's Return and ButtonA, a focused TextBox's keyboard keys) never comes here; a key released
//!   after the focus ended does. Sunk input reaches UserInputService with gameProcessed true, and neither the legacy Mouse's button,
//!   wheel and key events (Mouse.Move fires) nor the Input Action System. The handlers run after the input's GUI objects' events (the
//!   deferred work queued before them runs first; that includes a key's LastInputTypeChanged when the host queued it, where a client
//!   fires it after the handlers: [`deliver`]), before a click's FocusLost of the focused TextBox, the legacy Mouse's event and UserInputService's.
//! - GetBoundActionInfo answers `{}` for a name that is not bound; a binding's table has inputTypes (when it has inputs), priorityLevel,
//!   stackOrder, createTouchButton (when true), and title, image and description (when set to a text that is not empty). SetTitle,
//!   SetImage, SetDescription, SetPosition and GetButton of a name that is not bound warn [`NOT_BOUND`]; UnbindAction does not.
//! - LocalToolEquipped and LocalToolUnequipped ([`tool_moved`]): a Tool becoming, or ceasing to be, a child of the local player's
//!   character. GetCurrentLocalToolIcon is the TextureId of the character's first Tool.
//! - **Activation** (E10: parity-backlog/probe/e10-activate, 0.747 clients, two sessions alike, and r-engine issue 74's activate.luau
//!   in three): a MouseButton1 press that no handler sank fires the local player's tool's Activated after the handlers (none for a
//!   ManualActivationOnly tool), its release Deactivated whatever the press did ([`deliver`]); a disabled or unequipped tool fires
//!   nothing. The tool is the last that came into the character ([`tool_moved`]); once any tool left it, or Character was written
//!   a model (the same one too; nil keeps it), none is until one comes. BindActivate keeps a list of keys for each UserInputType: a
//!   bind takes the list's last key out and adds its own (a bare one adds none), UnbindActivate takes the last out whichever key it
//!   names, UnbindAllActions empties every list. MouseButton1 needs none (unbinding it changes nothing), MouseButton2 never
//!   activates, and a key counts only for its own UserInputType. A key's press or release the GUI left and no binding sank then
//!   presses or releases MouseButton1 once for each of its type's keys that is its KeyCode ([`activations`]; the host makes them:
//!   the GUI under the mouse, the bindings of MouseButton1, the tool, the legacy Mouse's Button1Down), until one is taken; a
//!   gamepad's ButtonR2 activates because the default PlayerModule binds it.

use std::rc::Rc;

use mlua::prelude::*;
use rbx_dom_weak::types as dom;

use super::{Behaviors, FIRST, MethodFn, QUIET_FIRST, StringParam, cast_strings, method, values};
use crate::{
    ClassId, Engine, InstanceId, NameId, State, cost,
    instance as core,
    lua::{Args, Flow, Ret, enum_item_value, instance_value, none, raise, types::LEnumItem},
    reflection::{EnumId, EnumItemId, Reflection},
    scheduler::{self, Ran, Report},
    value::{Str, Value},
    world::camera::cast_name,
};

/// What a setter or GetButton warns for a name that is not bound
const NOT_BOUND: &str = "ContextActionService could not find the function passed in, doing nothing.";
const INVALID_HOTKEY: &str = "ContextActionService:BindAction called with an invalid hotkey (should be either Enum.KeyCode, Enum.UserInputType or string)";
const FIRST_TWO: &[StringParam] = &[StringParam::at(1), StringParam::at(2)];
/// A touch device's button of a binding, where no host makes it
const TOUCH_BUTTON: &str = "BindAction with createTouchButton on a touch device (no button is made)";

/// The KeyCodes a gamepad gives; every other one is the keyboard's where a binding of a UserInputType is compared with one of a KeyCode
/// (the mouse's, None and Thumbstick1Up too: measured with every KeyCode against Keyboard and Gamepad1)
const GAMEPAD_KEYS: [&str; 24] = [
    "ButtonX", "ButtonY", "ButtonA", "ButtonB", "ButtonR1", "ButtonL1", "ButtonR2", "ButtonL2", "ButtonR3", "ButtonL3", "ButtonStart", "ButtonSelect",
    "DPadLeft", "DPadRight", "DPadUp", "DPadDown", "Thumbstick1", "Thumbstick2", "ButtonCenter", "ButtonBack", "ButtonUp", "ButtonDown", "ButtonLeft", "ButtonRight",
];
/// The keys whose top bindings a client's GUI navigation cancels as it starts, in that order ([`selection_started`]; measured with
/// every KeyCode bound alone: not Down, ButtonBack or the other keys)
const NAVIGATION_KEYS: [&str; 18] = [
    "ButtonA", "Thumbstick1", "Left", "ButtonLeft", "DPadUp", "DPadDown", "DPadLeft", "Right", "D", "DPadRight", "Up", "A", "W", "S", "ButtonUp", "ButtonDown", "ButtonRight", "ButtonCenter",
];
/// The keys of each PlayerActions item (measured with every KeyCode, and by pressing them)
const PLAYER_ACTIONS: [(&str, &[&str]); 5] =
    [("CharacterForward", &["W", "Up"]), ("CharacterBackward", &["S", "Down"]), ("CharacterLeft", &["A"]), ("CharacterRight", &["D"]), ("CharacterJump", &["Space"])];

/// An input an action is bound to
#[derive(Clone, PartialEq)]
enum Input {
    /// An item of KeyCode, UserInputType or PlayerActions
    Item(EnumItemId),
    Text(Str),
}

/// What a binding calls: no function where a script gave a value that casts to none
#[derive(Clone)]
struct Handler {
    function: Option<LuaFunction>,
    /// The thread that bound it, where a script's: the handler's threads take its globals and owner tag (scripts.rs)
    binder: Option<LuaThread>,
}

struct Binding {
    name: Str,
    handler: Rc<Handler>,
    touch: bool,
    priority: i32,
    inputs: Vec<Input>,
    title: Option<Str>,
    image: Option<Str>,
    description: Option<Str>,
}

/// Interned reflection ids for ContextActionService hot paths (`install`, `selection_started`, `bind`, `deliver`, `cancel`, `tool_moved`).
struct Names {
    key_code: Option<EnumId>,
    user_input_type: Option<EnumId>,
    player_actions: Option<EnumId>,
    result_pass: Option<EnumItemId>,
    state_cancel: Option<EnumItemId>,
    state_begin: Option<EnumItemId>,
    state_end: Option<EnumItemId>,
    input_none: Option<EnumItemId>,
    input_keyboard: Option<EnumItemId>,
    input_mouse1: Option<EnumItemId>,
    key_none: Option<EnumItemId>,
    medium_priority: i32,
    gamepad_inputs: Vec<EnumItemId>,
    gamepad_keys: Vec<EnumItemId>,
    nav_keys: Vec<EnumItemId>,
    player_action_keys: Vec<(EnumItemId, [Option<EnumItemId>; 2])>,
    input_object: Option<ClassId>,
    service_class: ClassId,
    tool_class: Option<ClassId>,
    prop_user_input_type: Option<NameId>,
    prop_user_input_state: Option<NameId>,
    prop_key_code: Option<NameId>,
    prop_position: Option<NameId>,
    prop_delta: Option<NameId>,
    ev_tool_equipped: Option<NameId>,
    ev_tool_unequipped: Option<NameId>,
    prop_character: Option<NameId>,
    prop_texture_id: Option<NameId>,
}

impl Names {
    fn new(reflection: &Reflection, service_class: ClassId) -> Self {
        let user_input_type = reflection.enum_id("UserInputType");
        let gamepad_inputs = user_input_type
            .map(|id| {
                reflection.enums[id as usize]
                    .items
                    .iter()
                    .copied()
                    .filter(|&item| reflection.enum_item_info(item).name.starts_with("Gamepad"))
                    .collect()
            })
            .unwrap_or_default();
        let mut gamepad_keys: Vec<EnumItemId> = GAMEPAD_KEYS.iter().filter_map(|name| reflection.enum_item("KeyCode", name)).collect();
        gamepad_keys.sort_unstable();
        let nav_keys: Vec<EnumItemId> = NAVIGATION_KEYS.iter().filter_map(|name| reflection.enum_item("KeyCode", name)).collect();
        let player_action_keys: Vec<(EnumItemId, [Option<EnumItemId>; 2])> = PLAYER_ACTIONS
            .iter()
            .filter_map(|&(action, keys)| {
                let action = reflection.enum_item("PlayerActions", action)?;
                let k0 = keys.first().and_then(|k| reflection.enum_item("KeyCode", k));
                let k1 = keys.get(1).and_then(|k| reflection.enum_item("KeyCode", k));
                Some((action, [k0, k1]))
            })
            .collect();
        let medium_priority = reflection.enum_item("ContextActionPriority", "Medium").map_or(2000, |item| reflection.enum_item_info(item).value as i32);
        Self {
            key_code: reflection.enum_id("KeyCode"),
            user_input_type,
            player_actions: reflection.enum_id("PlayerActions"),
            result_pass: reflection.enum_item("ContextActionResult", "Pass"),
            state_cancel: reflection.enum_item("UserInputState", "Cancel"),
            state_begin: reflection.enum_item("UserInputState", "Begin"),
            state_end: reflection.enum_item("UserInputState", "End"),
            input_none: reflection.enum_item("UserInputType", "None"),
            input_keyboard: reflection.enum_item("UserInputType", "Keyboard"),
            input_mouse1: reflection.enum_item("UserInputType", "MouseButton1"),
            key_none: reflection.enum_item("KeyCode", "None"),
            medium_priority,
            gamepad_inputs,
            gamepad_keys,
            nav_keys,
            player_action_keys,
            input_object: reflection.class_id("InputObject"),
            service_class,
            tool_class: reflection.class_id("Tool"),
            prop_user_input_type: reflection.name_id("UserInputType"),
            prop_user_input_state: reflection.name_id("UserInputState"),
            prop_key_code: reflection.name_id("KeyCode"),
            prop_position: reflection.name_id("Position"),
            prop_delta: reflection.name_id("Delta"),
            ev_tool_equipped: reflection.name_id("LocalToolEquipped"),
            ev_tool_unequipped: reflection.name_id("LocalToolUnequipped"),
            prop_character: reflection.name_id("Character"),
            prop_texture_id: reflection.name_id("TextureId"),
        }
    }

    #[inline]
    fn is_gamepad_key(&self, key: EnumItemId) -> bool {
        self.gamepad_keys.binary_search(&key).is_ok()
    }

    #[inline]
    fn is_gamepad_input(&self, kind: EnumItemId) -> bool {
        self.gamepad_inputs.contains(&kind)
    }

    #[inline]
    fn type_has_key(&self, kind: EnumItemId, key: EnumItemId) -> bool {
        let gamepad_key = self.is_gamepad_key(key);
        if Some(kind) == self.input_keyboard {
            !gamepad_key
        } else {
            gamepad_key && self.is_gamepad_input(kind)
        }
    }

    #[inline]
    fn action_has_key(&self, action: EnumItemId, key: EnumItemId) -> bool {
        self.player_action_keys.iter().any(|&(a, keys)| a == action && (keys[0] == Some(key) || keys[1] == Some(key)))
    }

    #[inline]
    fn is_tool(&self, reflection: &Reflection, class: ClassId) -> bool {
        self.tool_class.is_some_and(|tool| reflection.class(class).is_a(tool))
    }
}

/// The bound actions ([`State::context_actions`])
#[derive(Default)]
pub struct Actions {
    /// By priority, the lowest first; among equal ones in the order they were bound (the last is the top)
    bound: Vec<Binding>,
    touch: Option<Rc<dyn TouchButtons>>,
    /// The local player's last character ([`tool_moved`])
    watched: Option<InstanceId>,
    /// The Tool MouseButton1 activates ([`deliver`]): the last that came into the local player's character, until a Tool leaves it
    /// ([`tool_moved`]) or Character is written ([`character_set`])
    tool: Option<InstanceId>,
    /// BindActivate's keys, a list for each UserInputType, in the order they were bound ([`activations`])
    activators: Vec<(EnumItemId, Vec<EnumItemId>)>,
    /// Interned reflection ids installed by [`install`]
    names: Option<Rc<Names>>,
}

/// A host's touch buttons: what a touch client's ContextActionTouch core script shows for the actions bound with createTouchButton.
/// The core calls it inside the script's call, with no engine borrow held; a button's touches call the action through [`call`].
pub trait TouchButtons {
    /// `action` was bound, and asked for a button
    fn bound(&self, lua: &Lua, engine: &Rc<Engine>, action: &LuaString) -> LuaResult<()>;
    /// `action` was unbound, by UnbindAction or a bind of its name (its handler's Cancel came before), whether it has a button or not
    fn unbound(&self, lua: &Lua, engine: &Rc<Engine>, action: &LuaString) -> LuaResult<()>;
    /// UnbindAllActions
    fn cleared(&self, lua: &Lua, engine: &Rc<Engine>) -> LuaResult<()>;
    /// SetTitle, SetImage or SetPosition (`what`: "Title", "Image", "Position") of a bound action, its value cast (a string, a UDim2)
    fn set(&self, lua: &Lua, engine: &Rc<Engine>, action: &LuaString, what: &'static str, value: LuaValue) -> LuaResult<()>;
    /// GetButton of a bound action: its button, or nil
    fn button(&self, lua: &Lua, engine: &Rc<Engine>, action: &LuaString) -> LuaResult<LuaValue>;
}

/// The host's touch buttons, from now on (a Layer, as it installs)
pub fn set_touch_buttons(engine: &Engine, buttons: Rc<dyn TouchButtons>) {
    engine.state.borrow_mut().context_actions.touch = Some(buttons);
}

/// Whether a new binding to `new` covers one to `bound` (its handler gets a Cancel): the same item or the same string, or a KeyCode
/// with its UserInputType (Keyboard, each gamepad) or its PlayerActions item, either way round. A mouse button's KeyCode and its
/// UserInputType, a string and its key, and two gamepads do not cover one another.
#[inline]
fn covers(reflection: &Reflection, names: &Names, new: &Input, bound: &Input) -> bool {
    if new == bound {
        return true;
    }
    let (&Input::Item(new), &Input::Item(bound)) = (new, bound) else { return false };
    let new_type = Some(reflection.enum_item_info(new).enum_type);
    let bound_type = Some(reflection.enum_item_info(bound).enum_type);
    if new_type == names.user_input_type && bound_type == names.key_code {
        names.type_has_key(new, bound)
    } else if new_type == names.key_code && bound_type == names.user_input_type {
        names.type_has_key(bound, new)
    } else if new_type == names.player_actions && bound_type == names.key_code {
        names.action_has_key(new, bound)
    } else if new_type == names.key_code && bound_type == names.player_actions {
        names.action_has_key(bound, new)
    } else {
        false
    }
}

/// Whether a binding to `bound` takes an input of the UserInputType `kind` and the KeyCode `key`: its type, its key (a keyboard's or a
/// gamepad's: a mouse button's KeyCode takes nothing, nor does None), a key of its PlayerActions item, or a string of one byte that
/// is the key's value ("k" is K, whatever the modifiers; "K" is no key, "\r" is Return)
#[inline]
fn takes(reflection: &Reflection, names: &Names, bound: &Input, kind: EnumItemId, key: EnumItemId) -> bool {
    let keyed = || (Some(kind) == names.input_keyboard || names.is_gamepad_input(kind)) && Some(key) != names.key_none;
    match bound {
        Input::Item(item) => {
            let item_type = Some(reflection.enum_item_info(*item).enum_type);
            if item_type == names.user_input_type {
                *item == kind
            } else if item_type == names.key_code {
                *item == key && keyed()
            } else {
                names.action_has_key(*item, key) && keyed()
            }
        }
        Input::Text(text) => text.len() == 1 && i64::from(text.as_bytes()[0]) == (reflection.enum_item_info(key).value as i64) && keyed(),
    }
}

/// Whether `value` is Enum.ContextActionResult.Pass
#[inline]
fn passes(names: &Names, value: Option<&LuaValue>) -> bool {
    match value {
        Some(LuaValue::UserData(item)) => item.borrow::<LEnumItem>().is_ok_and(|item| Some(item.0) == names.result_pass),
        _ => false,
    }
}

/// Charges `seconds` of a call's work beyond its price (cost.rs method)
fn charge(engine: &Engine, seconds: f64) {
    engine.state.borrow().sched.charge(seconds);
    crate::boundary::add_cost(seconds);
}

/// Runs `handler` for the action `name`, on a thread of its own: whether it passed the input on. `nested`: inside a script's call (a
/// Cancel), else as a resumption of the scheduler's own.
fn run(lua: &Lua, engine: &Rc<Engine>, names: &Names, (name, handler): (&Str, &Handler), state: EnumItemId, object: LuaValue, nested: bool) -> LuaResult<bool> {
    let Some(function) = &handler.function else { return Ok(false) };
    let thread = lua.create_thread(function.clone())?;
    crate::scripts::adopt_if(lua, &thread, handler.binder.as_ref());
    if !crate::scripts::may_resume(&engine.state.borrow(), &thread) {
        return Ok(false);
    }
    crate::lua::globals::memory_category_from(lua, &thread, handler.binder.as_ref());
    let args = (lua.create_string(name.as_bytes())?, enum_item_value(lua, engine, state)?, object).into_lua_multi(lua)?;
    let ran = if nested { scheduler::resume_own(lua, engine, &thread, args, Report::Callback) } else { scheduler::resume_apart(lua, engine, &thread, args, Report::Callback) };
    Ok(match ran {
        Ran::Returned(values) => passes(names, values.front()),
        Ran::Yielded => false,
        Ran::Raised(problem) => {
            let message = match &problem {
                LuaValue::String(text) => text.to_string_lossy(),
                _ => String::new(),
            };
            engine.output_error_with_script(format!("ContextActionService: Unexpected error while invoking callback: {message}"), None, None, false);
            false
        }
    })
}

/// The Cancel a bind or an unbind hands a handler (the module's comment), inside a script's call (`nested`) or not
fn cancel(lua: &Lua, engine: &Rc<Engine>, names: &Names, name: &Str, handler: &Handler, nested: bool) -> LuaResult<()> {
    if handler.function.is_none() {
        return Ok(());
    }
    let (Some(class), Some(state_item)) = (names.input_object, names.state_cancel) else { return Ok(()) };
    let reflection = &engine.reflection;
    let object = {
        let mut dom = engine.state.borrow_mut();
        dom.sched.charge(cost::ACTION_CANCELLED);
        crate::boundary::add_cost(cost::ACTION_CANCELLED);
        let object = core::create_named(&mut dom, reflection, class, "InputObject");
        let zero = Value::Vector3(dom::Vector3::new(0.0, 0.0, 0.0));
        let input_none = names.input_none.map_or(Value::Nil, Value::EnumItem);
        let key_none = names.key_none.map_or(Value::Nil, Value::EnumItem);
        for (property, value) in [
            (names.prop_user_input_type, input_none),
            (names.prop_user_input_state, Value::EnumItem(state_item)),
            (names.prop_key_code, key_none),
            (names.prop_position, zero.clone()),
            (names.prop_delta, zero),
        ] {
            if let Some(property) = property {
                core::raw_set_silent(&mut dom, reflection, object, property, value);
            }
        }
        object
    };
    run(lua, engine, names, (name, handler), state_item, instance_value(lua, engine, object)?, nested)?;
    Ok(())
}

/// The binding on top of those `input` covers, and how many bound inputs were compared to find it
fn covered(engine: &Engine, names: &Names, input: &Input) -> (Option<(Str, Rc<Handler>)>, usize) {
    let mut looked = 0;
    let state = engine.state.borrow();
    let found = state.context_actions.bound.iter().rev().find(|binding| {
        binding.inputs.iter().any(|bound| {
            looked += 1;
            covers(&engine.reflection, names, input, bound)
        })
    });
    (found.map(|binding| (binding.name.clone(), binding.handler.clone())), looked)
}

/// The binding on top of those `input` covers gets a Cancel
fn cover(lua: &Lua, engine: &Rc<Engine>, names: &Names, input: &Input) -> LuaResult<()> {
    let (covered, looked) = covered(engine, names, input);
    charge(engine, cost::ACTION_INPUT + looked as f64 * cost::ACTION_INPUT_COMPARED);
    match covered {
        Some((name, handler)) => cancel(lua, engine, names, &name, &handler, true),
        None => Ok(()),
    }
}

/// `name`'s binding goes, and its handler gets a Cancel; whether it was bound
fn unbind(lua: &Lua, engine: &Rc<Engine>, names: &Names, name: &Str) -> LuaResult<bool> {
    let (binding, buttons) = {
        let mut state = engine.state.borrow_mut();
        let actions = &mut state.context_actions;
        let Some(at) = actions.bound.iter().position(|binding| binding.name.as_bytes() == name.as_bytes()) else { return Ok(false) };
        (actions.bound.remove(at), actions.touch.clone())
    };
    charge(engine, cost::ACTION_UNBOUND);
    cancel(lua, engine, names, name, &binding.handler, true)?;
    if let Some(buttons) = buttons {
        buttons.unbound(lua, engine, &lua.create_string(name.as_bytes())?)?;
    }
    Ok(true)
}

/// A name argument, cast as a string parameter
fn name_argument(lua: &Lua, engine: &Engine, args: &Args) -> Result<Str, Flow> {
    text_argument(lua, engine, args, FIRST)
}

fn text_argument(lua: &Lua, engine: &Engine, args: &Args, params: &[StringParam]) -> Result<Str, Flow> {
    let cast = cast_strings(lua, engine, args, params)?;
    let args = cast.as_ref().unwrap_or(args);
    Ok(args.string(1).map_or_else(|| Str::new(b""), |text| Str::new(&text.as_bytes())))
}

/// Text of a true or false, in any case
fn is_text(text: &LuaString, word: &[u8]) -> bool {
    text.as_bytes().eq_ignore_ascii_case(word)
}

/// The touch button flag: a bool, a number (true unless 0), "true" or "false" in any case
fn bool_argument(engine: &Engine, value: &LuaValue, at: usize) -> Result<bool, Flow> {
    match value {
        LuaValue::Nil => raise(format!("Argument {at} missing or nil")),
        LuaValue::Boolean(on) => Ok(*on),
        LuaValue::Number(number) => Ok(*number != 0.0),
        LuaValue::Integer(number) => Ok(*number != 0),
        LuaValue::String(text) if is_text(text, b"true") => Ok(true),
        LuaValue::String(text) if is_text(text, b"false") => Ok(false),
        other => raise(format!("Unable to cast {} to bool", cast_name(engine, other))),
    }
}

/// The priority: a number rounded half away from zero (one an int cannot hold is -2147483648), the text of one, or a bool
fn int_argument(lua: &Lua, engine: &Engine, value: &LuaValue, at: usize) -> Result<i32, Flow> {
    let number = match value {
        LuaValue::Nil => return raise(format!("Argument {at} missing or nil")),
        LuaValue::Boolean(on) => f64::from(u8::from(*on)),
        LuaValue::Number(number) => *number,
        LuaValue::Integer(number) => *number as f64,
        text @ LuaValue::String(_) => match lua.coerce_number(text.clone())? {
            Some(number) => number,
            None => return raise("Unable to cast string to int"),
        },
        other => return raise(format!("Unable to cast {} to int", cast_name(engine, other))),
    };
    let whole = (number.abs() + 0.5).floor().copysign(number);
    Ok(if (-2147483648.0..=2147483647.0).contains(&whole) { whole as i32 } else { i32::MIN })
}

/// The function: a function, or what casts to none (a newproxy, an Enum, a thread)
fn function_argument(engine: &Engine, value: &LuaValue, at: usize) -> Result<Option<LuaFunction>, Flow> {
    match value {
        LuaValue::Nil => raise(format!("Argument {at} missing or nil")),
        LuaValue::Function(function) => Ok(Some(function.clone())),
        other => match cast_name(engine, other).as_str() {
            "null" => Ok(None),
            name => raise(format!("Unable to cast {name} to Function")),
        },
    }
}

/// An input as BindAction takes it
#[inline]
fn hotkey(engine: &Engine, names: &Names, value: &LuaValue) -> Option<Input> {
    match value {
        LuaValue::String(text) => Some(Input::Text(Str::new(&text.as_bytes()))),
        LuaValue::UserData(item) => {
            let item = item.borrow::<LEnumItem>().ok()?.0;
            let enum_type = Some(engine.reflection.enum_item_info(item).enum_type);
            (enum_type == names.key_code || enum_type == names.user_input_type || enum_type == names.player_actions).then_some(Input::Item(item))
        }
        _ => None,
    }
}

/// BindAction (`at_priority` false) and BindActionAtPriority
fn bind(lua: &Lua, engine: &Rc<Engine>, names: &Names, args: &Args, at_priority: bool) -> Ret {
    let priority = if at_priority { int_argument(lua, engine, args.get(4), 4)? } else { names.medium_priority };
    let touch = bool_argument(engine, args.get(3), 3)?;
    let function = function_argument(engine, args.get(2), 2)?;
    let name = name_argument(lua, engine, args)?;
    if engine.options.server() {
        return raise("ContextActionService:BindAction can only be called from a local script");
    }
    if name.is_empty() {
        charge(engine, cost::ACTION_EMPTY_NAME_REFUSED);
        return raise("ContextActionService:BindAction called with an empty actionName");
    }
    let mut inputs = Vec::new();
    for value in args.0.iter().skip(if at_priority { 5 } else { 4 }) {
        let Some(input) = hotkey(engine, names, value) else {
            charge(engine, cost::ACTION_HOTKEY_REFUSED);
            return raise(INVALID_HOTKEY);
        };
        cover(lua, engine, names, &input)?;
        inputs.push(input);
    }
    unbind(lua, engine, names, &name)?;
    let binder = crate::scripts::current_scripted(lua).then(|| lua.current_thread());
    let buttons = {
        let mut state = engine.state.borrow_mut();
        state.sched.charge(cost::ACTION_BOUND);
        crate::boundary::add_cost(cost::ACTION_BOUND);
        let actions = &mut state.context_actions;
        let at = actions.bound.iter().position(|binding| binding.priority > priority).unwrap_or(actions.bound.len());
        let handler = Rc::new(Handler { function, binder });
        actions.bound.insert(at, Binding { name: name.clone(), handler, touch, priority, inputs, title: None, image: None, description: None });
        actions.touch.clone()
    };
    if touch {
        match buttons {
            Some(buttons) => buttons.bound(lua, engine, &lua.create_string(name.as_bytes())?)?,
            None if engine.profile().device.touch_enabled() => engine.missing(lua, "ContextActionService", TOUCH_BUTTON)?,
            None => {}
        }
    }
    Ok(none())
}

/// Sets `name`'s text (empty: none): whether it is bound
fn set_text(engine: &Engine, name: &Str, value: &Str, field: fn(&mut Binding) -> &mut Option<Str>) -> bool {
    let mut state = engine.state.borrow_mut();
    let Some(binding) = state.context_actions.bound.iter_mut().find(|binding| binding.name.as_bytes() == name.as_bytes()) else { return false };
    *field(binding) = (!value.is_empty()).then(|| value.clone());
    true
}

/// SetTitle, SetImage and SetDescription (`shown`: what a touch button shows of it)
fn setter(shown: Option<&'static str>, field: fn(&mut Binding) -> &mut Option<Str>) -> MethodFn {
    method(move |lua, engine, _, args| {
        let cast = cast_strings(lua, engine, args, FIRST_TWO)?;
        let args = cast.as_ref().unwrap_or(args);
        let (Some(name), Some(value)) = (args.string(1), args.string(2)) else { return Ok(none()) };
        if !set_text(engine, &Str::new(&name.as_bytes()), &Str::new(&value.as_bytes()), field) {
            engine.warn(NOT_BOUND);
        } else if let Some(shown) = shown {
            let buttons = engine.state.borrow().context_actions.touch.clone();
            if let Some(buttons) = buttons {
                buttons.set(lua, engine, &name, shown, LuaValue::String(value))?;
            }
        }
        Ok(none())
    })
}

fn bound(engine: &Engine, name: &Str) -> bool {
    engine.state.borrow().context_actions.bound.iter().any(|binding| binding.name.as_bytes() == name.as_bytes())
}

/// GetBoundActionInfo's table of the binding at `at`
fn info(lua: &Lua, engine: &Rc<Engine>, at: usize) -> LuaResult<LuaTable> {
    let state = engine.state.borrow();
    let binding = &state.context_actions.bound[at];
    let table = lua.create_table()?;
    if !binding.inputs.is_empty() {
        let inputs = lua.create_table_with_capacity(binding.inputs.len(), 0)?;
        for input in &binding.inputs {
            match input {
                Input::Item(item) => inputs.raw_push(enum_item_value(lua, engine, *item)?)?,
                Input::Text(text) => inputs.raw_push(lua.create_string(text.as_bytes())?)?,
            }
        }
        table.raw_set("inputTypes", inputs)?;
    }
    table.raw_set("priorityLevel", binding.priority)?;
    table.raw_set("stackOrder", at + 1)?;
    if binding.touch {
        table.raw_set("createTouchButton", true)?;
    }
    let mut texts = 0;
    for (key, text) in [("title", &binding.title), ("image", &binding.image), ("description", &binding.description)] {
        if let Some(text) = text {
            table.raw_set(key, lua.create_string(text.as_bytes())?)?;
            texts += 1;
        }
    }
    let seconds = cost::ACTION_INFO + binding.inputs.len() as f64 * cost::ACTION_INFO_INPUT + f64::from(texts) * cost::ACTION_INFO_TEXT;
    drop(state);
    charge(engine, seconds);
    Ok(table)
}

/// An input (an InputObject, its state as the input's) no GUI took: the handlers bound to it run from the top until one sinks it.
/// Whether one did: the host then gives UserInputService's event gameProcessed true, fires none of the legacy Mouse's button, wheel
/// or key events (Mouse.Move still fires), and does not hand the input to [`super::input_actions::deliver`] or
/// [`super::input_actions::deliver_wheel`]. A host calls it for every input (keys, mouse buttons, movement and wheel, touches,
/// gamepad buttons, triggers and sticks) with no engine borrow held, after the GUI had it and before it fires the input's legacy
/// Mouse and UserInputService events. When a binding takes the input, the deferred work queued so far (the GUI objects' events of
/// the input) runs first, as a client runs it before its handlers. A known difference: a client fires a key's LastInputTypeChanged
/// after them, but a host that queues it before this call (r-interface does, for keys, mouse buttons, the wheel and sticks) gets it
/// before them here, as the flush runs it with the rest. The client's order in 0.747: a sinking ButtonX's "CAS PlayAct Begin
/// ButtonX; UIS LastInputType Gamepad1; UIS InputBegan" (r-interface play's Input/gamepad); a bound F that is also BindActivate's key
/// "KF:Begin, MB:Begin, LastInputType Keyboard, A.Activated, Mouse.Button1Down, ..., UIS.InputBegan" (r-interface's E10 extra), so
/// after the handlers of the MouseButton1 press the key makes too. Where a client fires it against the GUI objects' events is not
/// recorded. A MouseButton1 press or release none sank then activates or deactivates the local player's tool (the module's
/// "Activation"), the mouse's own and those a bound key makes ([`activations`]) alike.
pub fn deliver(lua: &Lua, engine: &Rc<Engine>, input: InstanceId) -> LuaResult<bool> {
    let (names, handlers, state_item, click) = {
        let state = engine.state.borrow();
        let actions = &state.context_actions;
        if actions.bound.is_empty() && actions.tool.is_none() {
            return Ok(false);
        }
        let Some(names) = actions.names.clone() else { return Ok(false) };
        let (Some(kind_name), Some(key_name), Some(state_name)) = (names.prop_user_input_type, names.prop_key_code, names.prop_user_input_state) else { return Ok(false) };
        let item = |name| state.dom.raw_get(input, name).and_then(Value::as_enum);
        let (Some(kind), Some(key), Some(state_item)) = (item(kind_name), item(key_name), item(state_name)) else { return Ok(false) };
        let taking = actions.bound.iter().rev().filter(|binding| binding.inputs.iter().any(|bound| takes(&engine.reflection, &names, bound, kind, key)));
        let handlers: Vec<_> = taking.map(|binding| (binding.name.clone(), binding.handler.clone())).collect();
        // (MouseButton1's press or release: the local player's tool's, when no handler sinks it)
        let click = (Some(kind) == names.input_mouse1).then_some(state_item).filter(|&at| Some(at) == names.state_begin || Some(at) == names.state_end);
        (names, handlers, state_item, click)
    };
    if !handlers.is_empty() {
        scheduler::flush_deferred(lua, engine)?;
    }
    for (name, handler) in handlers {
        if !run(lua, engine, &names, (&name, &handler), state_item, instance_value(lua, engine, input)?, false)? {
            return Ok(true);
        }
    }
    if let Some(at) = click {
        let tool = engine.state.borrow().context_actions.tool;
        if let Some(tool) = tool {
            super::tools::clicked(engine, tool, Some(at) == names.state_begin);
        }
    }
    Ok(false)
}

/// How many of BindActivate's keys a keyboard's or a gamepad's press or release `input` is: those bound for its UserInputType that are
/// its KeyCode (a key bound twice counts twice). For an input no GUI took and no binding sank ([`deliver`] false), a host presses
/// (Begin) or releases (End) MouseButton1 that many times where the mouse is, each as the mouse's own press or release goes but for
/// UserInputService's events and the InputActions: the GUI under the mouse, the bindings of MouseButton1 ([`deliver`] of a
/// MouseButton1 InputObject: the tool's Activated or Deactivated), the legacy Mouse's Button1Down or Button1Up. Before the input's own
/// legacy Mouse and UserInputService events, which are gameProcessed when the GUI took the press or a binding sank it.
pub fn activations(engine: &Engine, input: InstanceId) -> usize {
    let state = engine.state.borrow();
    let actions = &state.context_actions;
    if actions.activators.is_empty() {
        return 0;
    }
    let Some(names) = actions.names.as_ref() else { return 0 };
    let (Some(kind_name), Some(key_name), Some(state_name)) = (names.prop_user_input_type, names.prop_key_code, names.prop_user_input_state) else { return 0 };
    let item = |name| state.dom.raw_get(input, name).and_then(Value::as_enum);
    let (Some(kind), Some(key), Some(at)) = (item(kind_name), item(key_name), item(state_name)) else { return 0 };
    if Some(key) == names.key_none || (Some(at) != names.state_begin && Some(at) != names.state_end) {
        return 0;
    }
    actions.activators.iter().find(|(of, _)| *of == kind).map_or(0, |(_, keys)| keys.iter().filter(|&&bound| bound == key).count())
}

/// Calls the action `name`'s handler with `state` (a UserInputState's name) and `input`, as a touch button does: whether it is bound
pub fn call(lua: &Lua, engine: &Rc<Engine>, name: &LuaString, state: &str, input: LuaValue) -> LuaResult<bool> {
    let name = Str::new(&name.as_bytes());
    let (names, handler) = {
        let s = engine.state.borrow();
        let handler = s.context_actions.bound.iter().find(|binding| binding.name.as_bytes() == name.as_bytes()).map(|binding| binding.handler.clone());
        (s.context_actions.names.clone(), handler)
    };
    let (Some(names), Some(handler), Some(state)) = (names, handler, engine.reflection.enum_item("UserInputState", state)) else { return Ok(false) };
    run(lua, engine, &names, (&name, &handler), state, input, true)?;
    Ok(true)
}

/// A host's GUI selection started: GuiService.SelectedObject went from nil to an object while GuiNavigationEnabled was true (a
/// script's write, GuiService:Select, ButtonSelect's pick). As in a client, the top binding of each of [`NAVIGATION_KEYS`], in that
/// order, gets a Cancel, as a bind of the key would send it: a binding of several of them, or of their UserInputType or PlayerActions
/// item, gets one for each, and what a handler binds or unbinds meanwhile counts. Nothing else cancels them: a selection moved to
/// another object, a clear, GuiNavigationEnabled switched on during a selection. A host calls it with no engine borrow held, after
/// its write of SelectedObject (the handlers read the new selection) and before the write's events, inside the script's call or the
/// input that selected.
pub fn selection_started(lua: &Lua, engine: &Rc<Engine>) -> LuaResult<()> {
    let mut names: Option<Rc<Names>> = None;
    let mut nested = false;
    let mut idx = 0usize;
    loop {
        let hit = {
            let state = engine.state.borrow();
            let bound = &state.context_actions.bound;
            if bound.is_empty() {
                return Ok(());
            }
            let names_ref = match &names {
                Some(held) => held,
                None => {
                    let Some(held) = state.context_actions.names.clone() else { return Ok(()) };
                    state.sched.visit_resuming(&mut |_| nested = true);
                    names.insert(held)
                }
            };
            let nav = &names_ref.nav_keys;
            let mut found = None;
            while idx < nav.len() {
                let input = Input::Item(nav[idx]);
                idx += 1;
                if let Some(binding) = bound.iter().rev().find(|b| b.inputs.iter().any(|held| covers(&engine.reflection, names_ref, &input, held))) {
                    found = Some((binding.name.clone(), binding.handler.clone()));
                    break;
                }
            }
            found
        };
        match hit {
            Some((name, handler)) => cancel(lua, engine, names.as_ref().unwrap(), &name, &handler, nested)?,
            None => return Ok(()),
        }
    }
}

/// The local player's character
fn character(names: &Names, state: &State) -> Option<InstanceId> {
    let player = state.collection.departures.local()?;
    state.dom.get(player)?;
    match state.dom.raw_get(player, names.prop_character?) {
        Some(Value::Instance(character)) => Some(*character),
        _ => None,
    }
}

/// The local player's Character was written (services/players.rs): its tools are watched from now on, until another is (nil changes
/// nothing)
pub(crate) fn character_set(state: &mut State, player: InstanceId, character: InstanceId) {
    if state.collection.departures.local() == Some(player) {
        state.context_actions.watched = Some(character);
        state.context_actions.tool = None;
    }
}

/// `id` joins `parent`'s children (`equipped`) or leaves them, before ChildAdded and ChildRemoved: a Tool of the local player's character
/// fires LocalToolEquipped or LocalToolUnequipped. (A character that gets or loses its tools with it, a write of Character, fires
/// neither; a character anywhere, with or without a Humanoid, does, and the last one still does while Character is nil.)
#[inline]
pub(crate) fn tool_moved(state: &mut State, reflection: &Reflection, id: InstanceId, parent: InstanceId, equipped: bool) {
    if state.context_actions.watched != Some(parent) {
        return;
    }
    tool_moved_watched(state, reflection, id, equipped);
}

#[inline(never)]
fn tool_moved_watched(state: &mut State, reflection: &Reflection, id: InstanceId, equipped: bool) {
    let Some(names) = state.context_actions.names.clone() else { return };
    if !names.is_tool(reflection, state.dom.at(id).class) {
        return;
    }
    // (the tool MouseButton1 activates: the one that came, none after any left)
    state.context_actions.tool = equipped.then_some(id);
    let Some(event) = (if equipped { names.ev_tool_equipped } else { names.ev_tool_unequipped }) else { return };
    let Some(service) = state.collection.game.and_then(|game| state.dom.find_child_of_class(game, names.service_class)) else { return };
    core::fire_event(state, service, event, vec![Value::Instance(id)]);
}

/// BindActivate's and UnbindActivate's UserInputType: an item of it, its name or its number
fn type_argument(lua: &Lua, engine: &Engine, args: &Args) -> Result<EnumItemId, Flow> {
    super::enum_param(lua, engine, args.get(1), 1, "UserInputType").or_else(|flow| match args.get(1) {
        LuaValue::Nil => Err(flow),
        other => raise(format!("Unable to cast {} to UserInputType", cast_name(engine, other))),
    })
}

/// The checks after BindActivate's and UnbindActivate's casts
fn activate_refused(engine: &Engine, names: &Names, member: &str, kind: EnumItemId) -> Result<(), Flow> {
    if engine.options.server() {
        return raise(format!("ContextActionService:{member} can only be called from a local script"));
    }
    if Some(kind) == names.input_none {
        return raise(format!("ContextActionService:{member} called with Enum.UserInputType.None, must be some other input type."));
    }
    Ok(())
}

pub(super) fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors) {
    let reflection = engine.reflection.clone();
    let Some(class) = reflection.class_id("ContextActionService") else { return };
    let names = Rc::new(Names::new(&reflection, class));
    engine.state.borrow_mut().context_actions.names = Some(names.clone());
    let mut add = |member: &str, function: MethodFn| {
        if let Some(member) = reflection.name_id(member) {
            behaviors.add_method(class, member, function);
        }
    };
    let n = names.clone();
    add("BindAction", method(move |lua, engine, _, args| bind(lua, engine, &n, args, false)));
    let n = names.clone();
    add("BindActionAtPriority", method(move |lua, engine, _, args| bind(lua, engine, &n, args, true)));
    // (the deprecated name of BindAction: a host's BindAction, where it has one of its own)
    let bind_action = reflection.name_id("BindAction");
    let n = names.clone();
    add("BindActionToInputTypes", method(move |lua, engine, id, args| {
        let own = bind_action.and_then(|name| match engine.behaviors.borrow().find_method(&engine.reflection, class, name) {
            Some((_, super::Method::Rust(function))) => Some(function.clone()),
            _ => None,
        });
        match own {
            Some(function) => function(lua, engine, id, args),
            None => bind(lua, engine, &n, args, false),
        }
    }));
    let n = names.clone();
    add("UnbindAction", method(move |lua, engine, _, args| {
        let name = name_argument(lua, engine, args)?;
        unbind(lua, engine, &n, &name)?;
        Ok(none())
    }));
    add("UnbindAllActions", method(|lua, engine, _, _| {
        let (count, buttons) = {
            let mut state = engine.state.borrow_mut();
            let actions = &mut state.context_actions;
            actions.activators.clear();
            (std::mem::take(&mut actions.bound).len(), actions.touch.clone())
        };
        charge(engine, count as f64 * cost::ACTION_CLEARED);
        if let Some(buttons) = buttons {
            buttons.cleared(lua, engine)?;
        }
        Ok(none())
    }));
    add("SetTitle", setter(Some("Title"), |binding| &mut binding.title));
    add("SetImage", setter(Some("Image"), |binding| &mut binding.image));
    add("SetDescription", setter(None, |binding| &mut binding.description));
    add("SetPosition", method(|lua, engine, _, args| {
        charge(engine, cost::ACTION_POSITION + if args.get(2).is_string() { cost::ACTION_POSITION_TEXT } else { 0.0 });
        let position = super::udim2_argument(engine, args.get(2), 2)?;
        let name = name_argument(lua, engine, args)?;
        if !bound(engine, &name) {
            engine.warn(NOT_BOUND);
            return Ok(none());
        }
        let buttons = engine.state.borrow().context_actions.touch.clone();
        if let Some(buttons) = buttons {
            let value = crate::lua::convert::to_lua(lua, engine, &Value::UDim2(position))?;
            buttons.set(lua, engine, &lua.create_string(name.as_bytes())?, "Position", value)?;
        }
        Ok(none())
    }));
    // (a method that yields on a client until its touch button is there: its name is cast without the warning)
    add("GetButton", method(|lua, engine, _, args| {
        let name = text_argument(lua, engine, args, QUIET_FIRST)?;
        if !bound(engine, &name) {
            engine.warn(NOT_BOUND);
            return Ok(values([LuaValue::Nil]));
        }
        let buttons = engine.state.borrow().context_actions.touch.clone();
        Ok(values([match buttons {
            Some(buttons) => buttons.button(lua, engine, &lua.create_string(name.as_bytes())?)?,
            None => LuaValue::Nil,
        }]))
    }));
    add("GetBoundActionInfo", method(|lua, engine, _, args| {
        let name = name_argument(lua, engine, args)?;
        let at = engine.state.borrow().context_actions.bound.iter().position(|binding| binding.name.as_bytes() == name.as_bytes());
        Ok(values([LuaValue::Table(match at {
            Some(at) => info(lua, engine, at)?,
            None => lua.create_table()?,
        })]))
    }));
    add("GetAllBoundActionInfo", method(|lua, engine, _, _| {
        let names: Vec<Str> = engine.state.borrow().context_actions.bound.iter().map(|binding| binding.name.clone()).collect();
        charge(engine, names.len() as f64 * cost::ACTION_INFO_LISTED);
        let all = lua.create_table()?;
        for (at, name) in names.iter().enumerate() {
            all.raw_set(lua.create_string(name.as_bytes())?, info(lua, engine, at)?)?;
        }
        Ok(values([LuaValue::Table(all)]))
    }));
    let n = names.clone();
    add("BindActivate", method(move |lua, engine, _, args| {
        let kind = type_argument(lua, engine, args)?;
        activate_refused(engine, &n, "BindActivate", kind)?;
        let key_code = |value: &LuaValue| match hotkey(engine, &n, value) {
            Some(Input::Item(item)) if Some(engine.reflection.enum_item_info(item).enum_type) == n.key_code => Some(item),
            _ => None,
        };
        charge(engine, args.len().saturating_sub(2) as f64 * cost::ACTION_ACTIVATE_KEY);
        let Some(keys) = args.0.iter().skip(2).map(key_code).collect::<Option<Vec<_>>>() else {
            charge(engine, cost::ACTION_KEY_CODE_REFUSED);
            return raise("ContextActionService:BindActivate called with an invalid keyCode (should be Enum.KeyCode)");
        };
        let mut state = engine.state.borrow_mut();
        let activators = &mut state.context_actions.activators;
        let at = match activators.iter().position(|(of, _)| *of == kind) {
            Some(at) => at,
            None => {
                activators.push((kind, Vec::new()));
                activators.len() - 1
            }
        };
        let list = &mut activators[at].1;
        list.pop();
        list.extend(keys);
        if list.is_empty() {
            activators.swap_remove(at);
        }
        Ok(none())
    }));
    let n = names.clone();
    add("UnbindActivate", method(move |lua, engine, _, args| {
        if !args.get(2).is_nil() {
            super::enum_param(lua, engine, args.get(2), 2, "KeyCode").or_else(|_| raise(format!("Unable to cast {} to KeyCode", cast_name(engine, args.get(2)))))?;
        }
        let kind = type_argument(lua, engine, args)?;
        activate_refused(engine, &n, "UnbindActivate", kind)?;
        // (the last key bound for the type goes, whichever is named: [`activations`])
        let mut state = engine.state.borrow_mut();
        let activators = &mut state.context_actions.activators;
        if let Some(at) = activators.iter().position(|(of, _)| *of == kind) {
            activators[at].1.pop();
            if activators[at].1.is_empty() {
                activators.swap_remove(at);
            }
        }
        Ok(none())
    }));
    add("GetCurrentLocalToolIcon", method(move |lua, engine, _, _| {
        let icon = {
            let state = engine.state.borrow();
            let tool = character(&names, &state).filter(|&character| state.dom.get(character).is_some()).and_then(|character| {
                state.dom.children_of(character).iter().copied().find(|&child| names.is_tool(&engine.reflection, state.dom.at(child).class))
            });
            let text = tool.zip(names.prop_texture_id).and_then(|(tool, name)| state.dom.raw_get(tool, name).map(text_of));
            text.unwrap_or_default()
        };
        Ok(values([LuaValue::String(lua.create_string(icon)?)]))
    }));
}

/// A string or content property's text
fn text_of(value: &Value) -> Vec<u8> {
    match value {
        Value::String(text) => text.as_bytes().to_vec(),
        Value::Content(content) => content.uri().map(|uri| uri.as_bytes().to_vec()).unwrap_or_default(),
        _ => Vec::new(),
    }
}

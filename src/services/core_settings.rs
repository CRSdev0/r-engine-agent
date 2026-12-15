//! StarterGui:SetCore. Roblox's own UI is not emulated: each name Roblox's core scripts register takes, keeps or refuses its value as a
//! client's does, and nothing is drawn (no notification, chat line, prompt, developer console or avatar menu shows, so nothing a player
//! would press in one happens: a SendNotification's Callback is never invoked, which a client's is not either until a button is).
//!
//! Measured in rendered playing clients that run their core scripts (Roblox 0.747 --core-scripts StarterScript, two sessions of each
//! case alike: tools/parity/probes/core_settings.luau, set_core.luau), on a server and on a client without them (set_core_args.luau):
//!
//! - **The call** casts its value first, as a BindableEvent's argument is copied ("tables cannot be cyclic", "Invalid table key type
//!   used", "Max lua stack size reached"), then the name. A server then warns "StarterGui:SetCore must be called from a local script.",
//!   and a name no core script registered raises "SetCore: <name> has not been registered by the CoreScripts". A registered name raises
//!   nothing, whatever its value, and does not yield: a value the core script refuses changes nothing and is logged, "SetCore:
//!   Unexpected error while invoking callback: <text>" ([`refuse`]; a client's line has the core script's own place before the text,
//!   `CoreGui.RobloxGui.CoreScripts/BlockPlayerPrompt:66: `, which changes with Roblox's releases, and a line of the script's before it).
//! - SendNotification, ChatMakeSystemMessage, ChatWindowSize, ChatWindowPosition, ChatBarDisabled, VREnableControllerModels and
//!   VRLaserPointerMode take any value and say nothing (a notification without a Title or a Text too), PointsNotificationsActive and
//!   BadgesNotificationsActive anything, of which a boolean changes them.
//! - ChatActive reads its new value from the deferred queue's next place on: a read right after the SetCore, or in what was queued before
//!   it, still gets the one before. The other settings read theirs at once.
//! - A client's core scripts register ResetButtonCallback when they have built their menu, about 3 seconds after they start (until then
//!   it raises as no name of theirs), and the others before its first frame; here every name is registered from the start.

use std::rc::Rc;

use mlua::prelude::*;

use super::{CORE_SWITCHES, FIRST, cast_strings};
use crate::{
    Engine, State, cost,
    lua::{Args, Ret, bindable, instance_id, none, raise, typeof_value, types::LEnumItem},
};

/// The names SetCore takes on a client: those Roblox's core scripts register (Roblox's StarterGui documentation, its SetCore list and
/// the GetCore names it marks settable). Any other raises.
const SET_CORE: &[&str] = &[
    "ChatActive", "PointsNotificationsActive", "BadgesNotificationsActive", "ResetButtonCallback", "ChatMakeSystemMessage", "SendNotification",
    "TopbarEnabled", "DevConsoleVisible", "PromptSendFriendRequest", "PromptUnfriend", "PromptBlockPlayer", "PromptUnblockPlayer",
    "AvatarContextMenuEnabled", "AvatarContextMenuTarget", "AddAvatarContextMenuOption", "RemoveAvatarContextMenuOption", "AvatarContextMenuTheme",
    "CoreGuiChatConnections", "ChatWindowSize", "ChatWindowPosition", "ChatBarDisabled", "VREnableControllerModels", "VRLaserPointerMode",
];

/// AvatarContextMenuTheme's keys, with the typeof each takes
const THEME: [(&str, &str); 30] = [
    ("BackgroundImage", "string"), ("BackgroundTransparency", "number"), ("BackgroundColor", "Color3"), ("BackgroundImageScaleType", "EnumItem"),
    ("BackgroundImageSliceCenter", "Rect"), ("NameTagColor", "Color3"), ("NameUnderlineColor", "Color3"), ("ButtonFrameColor", "Color3"),
    ("ButtonFrameTransparency", "number"), ("ButtonColor", "Color3"), ("ButtonTransparency", "number"), ("ButtonHoverColor", "Color3"),
    ("ButtonHoverTransparency", "number"), ("ButtonUnderlineColor", "Color3"), ("ButtonImage", "string"), ("ButtonImageScaleType", "EnumItem"),
    ("ButtonImageSliceCenter", "Rect"), ("Font", "EnumItem"), ("TextColor", "Color3"), ("TextScale", "number"), ("ScrollLeftImage", "string"),
    ("ScrollRightImage", "string"), ("SelectedCharacterIndicator", "Instance"), ("Size", "UDim2"), ("MinSize", "Vector2"), ("MaxSize", "Vector2"),
    ("AspectRatio", "number"), ("AnchorPoint", "Vector2"), ("OnScreenPosition", "UDim2"), ("OffScreenPosition", "UDim2"),
];

/// The stack height the value's outermost table sits at (lua/bindable.rs)
const HEIGHT: usize = 2;

/// A value the core script of the name refused
fn refuse(engine: &Engine, text: &str) {
    charge(engine, cost::SET_CORE_REFUSED);
    engine.output_error_with_script(format!("SetCore: Unexpected error while invoking callback: {text}"), None, None, false);
}

fn charge(engine: &Engine, seconds: f64) {
    engine.state.borrow().sched.charge(seconds);
    crate::boundary::add_cost(seconds);
}

/// Whether `value` is an instance of `class`
fn is(engine: &Engine, value: &LuaValue, class: &str) -> bool {
    instance_id(value).is_some_and(|id| engine.reflection.is_a(engine.state.borrow().dom.at(id).class, class))
}

/// The enum of an EnumItem
fn enum_name(engine: &Engine, value: &LuaValue) -> Option<String> {
    match value {
        LuaValue::UserData(item) => item.borrow::<LEnumItem>().ok().map(|item| engine.reflection.enum_item_type_name(item.0).to_string()),
        _ => None,
    }
}

/// SetCore(name, value), its arguments as given
pub(super) fn set_core(lua: &Lua, engine: &Rc<Engine>, args: &Args, server: bool) -> Ret {
    let sent = match bindable::capture(lua, engine, args.get(2), HEIGHT, &mut bindable::Tally::default()) {
        Ok(sent) => sent,
        Err(refused) => return refused.raise(),
    };
    charge(engine, bindable::copy_price(&sent, false, &mut 0));
    let cast = cast_strings(lua, engine, args, FIRST)?;
    let name = cast.as_ref().unwrap_or(args).string(1).map(|text| text.to_string_lossy()).unwrap_or_default();
    if server {
        engine.output("warn", "StarterGui:SetCore must be called from a local script.", None);
        return Ok(none());
    }
    if !SET_CORE.contains(&name.as_str()) {
        return raise(format!("SetCore: {name} has not been registered by the CoreScripts"));
    }
    let value = bindable::rebuild(lua, &sent)?;
    match name.as_str() {
        "SendNotification" => {
            if let LuaValue::Table(table) = &value
                && !table.raw_get::<LuaValue>("Title")?.is_nil()
                && !table.raw_get::<LuaValue>("Text")?.is_nil()
            {
                charge(engine, cost::NOTIFICATION_SENT);
            }
        }
        // (the top bar's player list: `true` shows it, `false` hides it, and any other value, nil and none too, changes nothing. The
        // recorder keeps it for r-object: record/mod.rs `~StarterGui`)
        "TopbarEnabled" => match value {
            LuaValue::Boolean(on) => engine.state.borrow_mut().core_gui.topbar_off = !on,
            _ => refuse(engine, "SetCore TopbarEnabled argument must be a boolean"),
        },
        "ChatActive" => {
            charge(engine, cost::CHAT_ACTIVE_SET);
            let mut state = engine.state.borrow_mut();
            state.core_gui.chat_sent.push_back(sent);
            state.sched.defer(crate::scheduler::JobTarget::ChatActive, Vec::new());
        }
        "AvatarContextMenuTarget" => {
            charge(engine, cost::MENU_TARGET_SET);
            if !value.is_nil() && !is(engine, &value, "Player") {
                refuse(engine, "AvatarContextMenuTarget argument must be a Player or nil");
            }
        }
        "PromptSendFriendRequest" => prompt(lua, engine, &name, &value, "A user can not friend themselves!")?,
        "PromptUnfriend" => prompt(lua, engine, &name, &value, "A user can not unfriend themselves!")?,
        "PromptBlockPlayer" | "PromptUnblockPlayer" => prompt(lua, engine, &name, &value, "A user can not block themselves!")?,
        "AddAvatarContextMenuOption" => match &value {
            LuaValue::Table(option) => {
                let (label, event): (LuaValue, LuaValue) = (option.raw_get(1)?, option.raw_get(2)?);
                if !label.is_string() {
                    refuse(engine, "AddAvatarContextMenuOption first argument must be a table or Enum.AvatarContextMenuOption");
                } else if !is(engine, &event, "BindableEvent") {
                    refuse(engine, "AddAvatarContextMenuOption second table entry must be a BindableEvent");
                }
            }
            other => match enum_name(engine, other).as_deref() {
                Some("AvatarContextMenuOption") => {}
                Some(_) => refuse(engine, "AddAvatarContextMenuOption given EnumItem is not valid"),
                None => refuse(engine, "AddAvatarContextMenuOption first argument must be a table or Enum.AvatarContextMenuOption"),
            },
        },
        "RemoveAvatarContextMenuOption" => match enum_name(engine, &value).as_deref() {
            Some("AvatarContextMenuOption") => {}
            Some(_) => refuse(engine, "RemoveAvatarContextMenuOption given EnumItem is not valid"),
            None if value.is_string() => {}
            None => refuse(engine, "RemoveAvatarContextMenuOption first argument must be a string or Enum.AvatarContextMenuOption"),
        },
        "AvatarContextMenuTheme" => match &value {
            LuaValue::Table(theme) => {
                for entry in theme.clone().pairs::<LuaValue, LuaValue>() {
                    let (key, value) = entry?;
                    let key = key.to_string()?;
                    let Some((_, expected)) = THEME.iter().find(|(name, _)| *name == key) else {
                        refuse(engine, &format!("AvatarContextMenuTheme got invalid key: {key}"));
                        break;
                    };
                    let given = typeof_value(engine, &value);
                    if given != *expected {
                        refuse(engine, &format!("AvatarContextMenuTheme wrong type for key {key}: {given}. Expected type {expected}"));
                        break;
                    }
                }
            }
            _ => refuse(engine, "AvatarContextMenuTheme argument must be a table"),
        },
        "CoreGuiChatConnections" => {
            if let LuaValue::Table(connections) = &value {
                let table = |key: &str| -> LuaResult<bool> { Ok(connections.raw_get::<LuaValue>(key)?.is_table()) };
                if !table("ChatWindow")? {
                    refuse(engine, "Table 'ChatWindow' must be provided!");
                } else if table("SetCore")? != table("GetCore")? {
                    refuse(engine, "Both 'SetCore' and 'GetCore' must be tables if provided!");
                }
            }
        }
        _ => switch(engine, &name, &value),
    }
    Ok(none())
}

/// The value a SetCore("ChatActive") queued becomes what GetCore reads, in its place in the deferred queue
pub(crate) fn chat_active(state: &mut State) {
    if let Some(sent) = state.core_gui.chat_sent.pop_front() {
        state.core_gui.chat_active = Some(sent);
    }
}

/// A prompt of the core scripts' for a player: one for the local player or for no Player is refused. One for another player is Roblox's
/// dialog, which the player answers: not emulated, and it reports itself.
fn prompt(lua: &Lua, engine: &Rc<Engine>, name: &str, value: &LuaValue, themselves: &str) -> Result<(), crate::lua::Flow> {
    if !is(engine, value, "Player") {
        refuse(engine, &format!("Invalid argument to {name}"));
    } else if instance_id(value) == engine.world().local_player {
        refuse(engine, &format!("{name}: {themselves}"));
    } else {
        engine.missing(lua, "StarterGui", &format!("SetCore {name} of another player"))?;
    }
    Ok(())
}

/// The switches GetCore reads back ([`CORE_SWITCHES`])
fn switch(engine: &Engine, name: &str, value: &LuaValue) {
    let Some(index) = CORE_SWITCHES.iter().position(|(switch, _)| *switch == name) else { return };
    let on = match (name, value) {
        ("AvatarContextMenuEnabled", value) => Some(!matches!(value, LuaValue::Nil | LuaValue::Boolean(false))),
        (_, LuaValue::Boolean(on)) => Some(*on),
        ("ResetButtonCallback", value) if is(engine, value, "BindableEvent") => Some(true),
        ("ResetButtonCallback", _) => {
            engine.warn("ResetButtonCallback must be set to a BindableEvent or a boolean");
            None
        }
        ("DevConsoleVisible", _) => {
            refuse(engine, "DevConsoleVisible must be given a boolean value.");
            None
        }
        _ => None,
    };
    if let Some(on) = on {
        match name {
            "ResetButtonCallback" => charge(engine, cost::RESET_BUTTON_SET),
            "DevConsoleVisible" => charge(engine, cost::DEV_CONSOLE_SET),
            _ => {}
        }
        engine.state.borrow_mut().core_gui.settings[index] = Some(on);
    }
}

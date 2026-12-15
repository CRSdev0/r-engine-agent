//! TextService:FilterStringAsync and its TextFilterResults, and the Chat service's filter methods (measured on Roblox 0.747, a
//! playing client and its server, every case twice: tools/parity/probes/text_filter.luau, loopback/text_filter_players.luau; a Studio
//! 0.748 playtest prints the same lines). Roblox's filter is a web service, which a Studio session does not ask: its server answers the
//! text as it is, at once, where a thread cannot yield too. r-engine answers so in every run and reports each call (Output `missing`): nothing
//! is filtered. (A live server waits for the filter's answer, as Roblox documents.)
//!
//! - **FilterStringAsync(stringToFilter, fromUserId, textContext?)**: the arguments cast last to first (lua/arguments.rs), then a
//!   client raises "Must only be called from server scripts" whatever it passed, and a sender who is not in Players (who has left, in
//!   PlayerRemoving's handlers already) "The sender must be connected to the current server". Any text is taken (empty, NUL bytes, no
//!   UTF-8, 200,000 bytes), and the context and how often it is called change nothing. Each call answers a new parentless
//!   TextFilterResult, named so, whose Parent is locked by its class and which nothing copies (instance.rs UNCOPIED).
//! - **TextFilterResult** answers the text at once, when its sender has left and when it was destroyed too:
//!   GetNonChatStringForBroadcastAsync to anyone, GetNonChatStringForUserAsync for a player in Players ("The target user must be
//!   connected to the current server"), GetChatForUserAsync when the sender is there too ("Both users must be connected to the current
//!   server"; two players who may not chat, as the sim's without an account, "These two users cannot communicate (ChatService:CanUsersChat
//!   returned false)", where r-engine's players may, as a signed-in one in Studio may).
//! - **FilterAndTranslateStringAsync** refuses as FilterStringAsync does; a translated result is not emulated (nil).
//! - **Chat:FilterStringAsync(stringToFilter, playerFrom, playerTo)** and **FilterStringForBroadcast(stringToFilter, playerFrom)**
//!   answer the text on a client too, which warns of it at the session's first call of either. **FilterStringForPlayerAsync** logs an
//!   error at each call, then raises on a client; a server answers "" for "" at once and asks the web about any other text, which r-engine
//!   answers with the text, at the next resumption point (a thread that cannot yield is refused; the answer for a player without an
//!   account is "").

use std::{cell::Cell, rc::Rc};

use mlua::prelude::*;

use super::{Behaviors, connected, method, values};
use crate::{
    Engine, InstanceId, K, NameId, RunContext, cost, instance as core,
    lua::{Args, Flow, Ret, convert, instance_value, raise},
    scheduler::JobTarget,
    value::{Str, Value},
};

const SERVER_ONLY: &str = "Must only be called from server scripts";
const SENDER_LEFT: &str = "The sender must be connected to the current server";
const TARGET_LEFT: &str = "The target user must be connected to the current server";
const BOTH_LEFT: &str = "Both users must be connected to the current server";
const CHAT_ON_A_CLIENT: &str = "Calling Chat:FilterStringAsync or Chat:FilterStringForBroadcast from LocalScripts is deprecated and will be disabled in the future. Text filtering should be done from server-side Scripts. For more info see: https://devforum.roblox.com/t/deprecating-text-filtering-from-localscripts/46403";
const FOR_PLAYER_DEPRECATED: &str = "Chat:FilterStringForPlayer is deprecated. Move to FilterStringAsync or FilterStringForBroadcast depending on your use case.";
const FOR_PLAYER_ON_A_CLIENT: &str = "ChatService:FilterString called on a client, only works from server.";

/// What a result was made of, kept in the instance under names its class has no member of: no script reads them
const TEXT: NameId = K::Text as NameId;
const SENDER: NameId = K::UserId as NameId;

/// A playing client's script, which is refused
fn on_a_client(engine: &Engine) -> bool {
    engine.options.run_context == RunContext::Client && !engine.options.edit_mode()
}

/// Charges `seconds` of a call's work beyond its price (cost.rs method)
fn charge(engine: &Engine, seconds: f64) {
    engine.state.borrow().sched.charge(seconds);
    crate::boundary::add_cost(seconds);
}

/// What a call raises past its arguments' casts, at `price` past an error's
fn refuse<T>(engine: &Engine, price: f64, message: &str) -> Result<T, Flow> {
    charge(engine, price);
    raise(message)
}

/// An argument already cast (lua/arguments.rs CHECKED_STAND_INS): a user id
fn user_id(engine: &Engine, args: &Args, at: usize) -> Result<f64, Flow> {
    match convert::int64_argument(engine, args.get(at), at) {
        Ok(id) => Ok(id as f64),
        Err(message) => raise(message),
    }
}

/// The first argument, a string already cast
fn text(args: &Args) -> Vec<u8> {
    args.string(1).map(|text| text.as_bytes().to_vec()).unwrap_or_default()
}

/// The sender of a string to filter, or what a client's script and a sender who is not there get
fn sender(engine: &Rc<Engine>, args: &Args) -> Result<f64, Flow> {
    if on_a_client(engine) {
        return refuse(engine, cost::TEXT_FILTER_REFUSED, SERVER_ONLY);
    }
    let user = user_id(engine, args, 2)?;
    if !connected(engine, user) {
        return refuse(engine, cost::TEXT_FILTER_REFUSED, SENDER_LEFT);
    }
    Ok(user)
}

fn new_result(engine: &Engine, text: &[u8], sender: f64) -> InstanceId {
    let reflection = &engine.reflection;
    let class = reflection.class_id("TextFilterResult").expect("data/reflection.json has TextFilterResult");
    let mut state = engine.state.borrow_mut();
    let id = core::create_named(&mut state, reflection, class, "TextFilterResult");
    core::raw_set_silent(&mut state, reflection, id, TEXT, Value::String(Str::new(text)));
    core::raw_set_silent(&mut state, reflection, id, SENDER, Value::Number(sender));
    state.dom.at_mut(id).set_flag(crate::dom::flags::PARENT_LOCKED, true);
    id
}

/// A result's text
fn filtered(lua: &Lua, engine: &Engine, result: InstanceId) -> Ret {
    let text = match engine.state.borrow().dom.raw_get(result, TEXT) {
        Some(Value::String(text)) => text.clone(),
        _ => Str::new(b""),
    };
    Ok(values([LuaValue::String(lua.create_string(text.as_bytes())?)]))
}

pub(super) fn install(engine: &Rc<Engine>, behaviors: &mut Behaviors) {
    let reflection = engine.reflection.clone();
    let mut add = |class: &str, member: &str, function: super::MethodFn| {
        if let (Some(class), Some(member)) = (reflection.class_id(class), reflection.name_id(member)) {
            behaviors.add_method(class, member, function);
        }
    };
    add("TextService", "FilterStringAsync", method(|lua, engine, _, args| {
        let sender = sender(engine, args)?;
        engine.missing(lua, "TextService", "FilterStringAsync")?;
        charge(engine, cost::TEXT_FILTER_RESULT);
        let result = new_result(engine, &text(args), sender);
        Ok(values([instance_value(lua, engine, result)?]))
    }));
    add("TextService", "FilterAndTranslateStringAsync", method(|lua, engine, _, args| {
        sender(engine, args)?;
        engine.missing(lua, "TextService", "FilterAndTranslateStringAsync")?;
        Ok(values([LuaValue::Nil]))
    }));
    add("TextFilterResult", "GetNonChatStringForBroadcastAsync", method(|lua, engine, result, _| filtered(lua, engine, result)));
    add("TextFilterResult", "GetNonChatStringForUserAsync", method(|lua, engine, result, args| {
        if !connected(engine, user_id(engine, args, 1)?) {
            return refuse(engine, cost::TEXT_FILTER_TARGET_REFUSED, TARGET_LEFT);
        }
        filtered(lua, engine, result)
    }));
    add("TextFilterResult", "GetChatForUserAsync", method(|lua, engine, result, args| {
        let sender = engine.state.borrow().dom.number(result, SENDER);
        if !connected(engine, user_id(engine, args, 1)?) || !sender.is_some_and(|sender| connected(engine, sender)) {
            return refuse(engine, cost::TEXT_FILTER_REFUSED, BOTH_LEFT);
        }
        filtered(lua, engine, result)
    }));
    // (the warning is the session's one, whichever of the two was called)
    let warned = Rc::new(Cell::new(false));
    for member in ["FilterStringAsync", "FilterStringForBroadcast"] {
        let warned = warned.clone();
        add("Chat", member, method(move |lua, engine, _, args| {
            if on_a_client(engine) && !warned.replace(true) {
                engine.warn(CHAT_ON_A_CLIENT);
            }
            engine.missing(lua, "Chat", member)?;
            Ok(values([args.get(1).clone()]))
        }));
    }
    add("Chat", "FilterStringForPlayerAsync", method(|lua, engine, _, args| {
        engine.output_error_with_script(FOR_PLAYER_DEPRECATED.into(), None, None, false);
        if on_a_client(engine) {
            return refuse(engine, cost::TEXT_FILTER_REFUSED, FOR_PLAYER_ON_A_CLIENT);
        }
        charge(engine, cost::TEXT_FILTER_FOR_PLAYER);
        let text = text(args);
        if text.is_empty() {
            return Ok(values([LuaValue::String(lua.create_string("")?)]));
        }
        let thread = lua.current_thread();
        crate::lua::refuse_unyieldable(&thread, crate::lua::NOT_YIELDABLE)?;
        engine.missing(lua, "Chat", "FilterStringForPlayerAsync")?;
        engine.state.borrow_mut().sched.defer(JobTarget::Thread(thread), vec![Value::String(Str::new(&text))]);
        Err(Flow::Yield)
    }));
}

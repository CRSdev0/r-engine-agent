//! A read of a member Roblox's reflection data lists for an instance's class that the engine lacks: one only
//! data/reflection-security.json lists (services/reflection_data.rs), such as StudioService's methods and events, which rbx-dom does
//! not describe (lua/instance.rs `get` asks [`read`] where it would raise "is not a valid member").
//!
//! What a client does with such a member, measured on Roblox 0.747 at identity 4, a playing client and a server
//! (tools/parity/probes/studio_service_members.luau):
//! - a property reads as its Read permit allows: one that needs a capability the code lacks raises "The current thread cannot read
//!   'AlignDraggedObjects' (lacking capability RobloxScript)";
//! - a method reads as a function whatever it needs, and a call raises "The current thread cannot call 'CopyToClipboard' (lacking
//!   capability RobloxScript)" when its Call permit needs a capability the code lacks, else "Expected ':' not '.' calling member
//!   function GetUserId" without self;
//! - an event reads as a signal, and Connect raises "The current thread cannot connect 'OnSaveToRoblox' (lacking capability
//!   RobloxScript)" when its Listen permit needs a capability the code lacks;
//! - a name with a lower-case first letter reads the member, as other members do; a member with no permit for the action
//!   (a NotScriptable property's Read) is no member to a script.
//!
//! So the engine answers what a client raises where the code may not use the member: the read's refusal, a method that refuses its
//! call, a signal whose Connect, Once and ConnectParallel refuse (nothing fires it). Where the code may use it, the member is
//! not emulated ([`Engine::missing`]): the read raises `<Class>.<Member> is not emulated` with `--unemulated error` and is recorded
//! otherwise, raising what it did; a method there reads as a function whose call is that report, as any other unemulated method's.

use std::rc::Rc;

use mlua::prelude::*;

use super::{Args, Flow, raise, values};
use crate::{
    Engine, InstanceId,
    services::reflection_data::{self, Caps, Permits},
    value::Str,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Property,
    Method,
    Event,
}

/// A member the reflection data lists: the class that declares it, its name, what it is, and what its action (Read, Call, Listen)
/// needs
#[derive(Clone, Copy, Debug)]
struct Listed {
    declaring: u32,
    declaring_name: &'static str,
    name: &'static str,
    kind: Kind,
    need: Caps,
}

/// The capabilities `permits` asks of `action`; None when it permits no such action
fn need(permits: &Permits, action: &str) -> Option<Caps> {
    permits.iter().find(|(permit, _)| permit.0 == action).map(|&(_, caps)| caps)
}

/// The member `name` of `class` or of a class it derives from, as the reflection data lists it, with the permit its action needs
fn find_exact(class: &str, name: &str) -> Option<Listed> {
    let data = reflection_data::data();
    let mut at = data.index(class);
    while let Some(index) = at {
        let class = &data.classes[index as usize];
        let members = data.members(index);
        let listed = |name: &'static str, kind, need: Option<Caps>| {
            need.map(|need| Listed { declaring: index, declaring_name: &class.name, name, kind, need })
        };
        if let Some(property) = members.properties.iter().find(|property| &*property.name == name) {
            return listed(&property.name, Kind::Property, self::need(&property.permits, "Read"));
        }
        if let Some(method) = members.methods.iter().find(|method| &*method.name == name) {
            return listed(&method.name, Kind::Method, self::need(&method.permits, "Call"));
        }
        if let Some(event) = members.events.iter().find(|event| &*event.name == name) {
            return listed(&event.name, Kind::Event, self::need(&event.permits, "Listen"));
        }
        at = class.superclass;
    }
    None
}

/// [`find_exact`] for a key as a script wrote it: its own name, else (a client's rule) the name with its first letter upper-cased
fn find(class: &str, key: &[u8]) -> Option<Listed> {
    let key = std::str::from_utf8(key).ok()?;
    find_exact(class, key).or_else(|| {
        let first = key.chars().next().filter(char::is_ascii_lowercase)?;
        find_exact(class, &format!("{}{}", first.to_ascii_uppercase(), &key[first.len_utf8()..]))
    })
}

/// The member `key` names on instance `id`, when the reflection data lists it for its class and the engine lacks it
fn listed(engine: &Engine, id: InstanceId, key: &[u8]) -> Option<Listed> {
    let class = engine.state.borrow().dom.at(id).class;
    find(&engine.reflection.class(class).name, key)
}

/// The read of `key` on instance `id` when it names a member the reflection data lists for its class and the engine lacks; None for
/// a key that names none (and outside `--unemulated error` for a property or an event the code may use, once recorded: the read
/// raises as it did).
pub(crate) fn read(lua: &Lua, engine: &Rc<Engine>, id: InstanceId, key: &[u8]) -> Option<Result<LuaValue, Flow>> {
    let listed = listed(engine, id, key)?;
    let lacking = reflection_data::first_lacking(engine.capabilities(lua), listed.need);
    match (listed.kind, lacking) {
        (Kind::Method, _) => Some(function(lua, engine, listed).map(LuaValue::Function).map_err(Flow::from)),
        (Kind::Property, Some(capability)) => Some(super::instance::refused_named(engine, "read", listed.name, capability)),
        (Kind::Event, Some(_)) => Some(signal(lua, engine, id, listed).map_err(Flow::from)),
        (_, None) => match engine.missing(lua, listed.declaring_name, listed.name) {
            Err(error) => Some(Err(Flow::Error(error))),
            Ok(()) => None,
        },
    }
}

/// The signal a listed event reads as where the code may not connect to it, the same one each read of the instance's event:
/// [`connect_refusal`] refuses its Connect. Kept for the run, as few as the instances whose such events a script reads.
fn signal(lua: &Lua, engine: &Rc<Engine>, id: InstanceId, listed: Listed) -> LuaResult<LuaValue> {
    let key = (id, listed.name);
    let existing = engine.lua.borrow().listed_signals.get(&key).copied();
    let signal = match existing {
        Some(signal) => signal,
        None => {
            let label = format!("{}.{}", listed.declaring_name, listed.name);
            let signal = engine.state.borrow_mut().signals.create_restricted(Str::from(listed.name), Str::from(label.as_str()));
            engine.lua.borrow_mut().listed_signals.insert(key, signal);
            signal
        }
    };
    super::signal_value(lua, engine, signal)
}

/// What a Connect, Once or ConnectParallel of the signal labelled `label` (`<Class>.<Event>`) raises when it stands for an event
/// only the reflection data lists and the calling code lacks a capability its Listen permit needs (lua/types.rs `connect_as`)
pub(crate) fn connect_refusal(lua: &Lua, engine: &Engine, label: &[u8]) -> Option<String> {
    let (class, event) = std::str::from_utf8(label).ok()?.split_once('.')?;
    let listed = find_exact(class, event).filter(|listed| listed.kind == Kind::Event)?;
    let capability = reflection_data::first_lacking(engine.capabilities(lua), listed.need)?;
    Some(format!("The current thread cannot connect '{}' (lacking capability {capability})", listed.name))
}

/// The function a `:` call of `key` on instance `id` runs when it names a method the reflection data lists for its class and the
/// engine lacks (raw.rs `resolve_call`); None for any other key: a property or an event is no method to call (lua/raw.rs
/// namecall_index).
pub(crate) fn method_for_call(lua: &Lua, engine: &Rc<Engine>, id: InstanceId, key: &[u8]) -> LuaResult<Option<LuaFunction>> {
    match listed(engine, id, key) {
        Some(listed) if listed.kind == Kind::Method => function(lua, engine, listed).map(Some),
        _ => Ok(None),
    }
}

/// The function a listed method the engine lacks reads as, the same one each read: a call
/// refused for a capability the calling code lacks, else (with self) the method's unemulated report
fn function(lua: &Lua, engine: &Rc<Engine>, listed: Listed) -> LuaResult<LuaFunction> {
    let key = (listed.declaring, listed.name);
    if let Some(function) = engine.lua.borrow().listed.get(&key) {
        return Ok(function.clone());
    }
    let e = engine.clone();
    let function = super::library_function(lua, listed.name, move |lua, args| {
        if let Some(capability) = reflection_data::first_lacking(e.capabilities(lua), listed.need) {
            return raise(format!("The current thread cannot call '{}' (lacking capability {capability})", listed.name));
        }
        let data = reflection_data::data();
        let class = Args::new(args).instance(0).and_then(|id| e.state.borrow().dom.get(id).map(|instance| instance.class));
        if !class.and_then(|class| data.index(&e.reflection.class(class).name)).is_some_and(|class| data.is_a(class, listed.declaring)) {
            return raise(format!("Expected ':' not '.' calling member function {}", listed.name));
        }
        // (the stand-in answer: nil, the data giving no type)
        e.missing(lua, listed.declaring_name, listed.name)?;
        Ok(values([LuaValue::Nil]))
    })?;
    engine.lua.borrow_mut().listed.insert(key, function.clone());
    Ok(function)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// StudioService's members as data/reflection-security.json lists them: its methods and events (rbx-dom describes its properties
    /// alone), a lower-case first letter, and what each action needs
    #[test]
    fn listed_members_are_the_reflection_data() {
        let get_user_id = find("StudioService", b"GetUserId").unwrap();
        assert_eq!((get_user_id.kind, get_user_id.declaring_name, get_user_id.name), (Kind::Method, "StudioService", "GetUserId"));
        assert_eq!(get_user_id.need, reflection_data::caps_of("Plugin"));
        assert_eq!(find("StudioService", b"getUserId").unwrap().name, "GetUserId");
        assert_eq!(find("StudioService", b"CopyToClipboard").unwrap().need, reflection_data::caps_of("RobloxScript"));
        let event = find("StudioService", b"OnSaveToRoblox").unwrap();
        assert_eq!((event.kind, event.need), (Kind::Event, reflection_data::caps_of("RobloxScript")));
        // (a superclass's member, by the class that declares it; a name nothing lists)
        assert_eq!(find("StudioService", b"GetFullName").unwrap().declaring_name, "Instance");
        assert!(find("StudioService", b"GetUserID").is_none());
        assert!(find("StudioService", b"Nope").is_none());
        assert!(find("StudioService", b"").is_none());
        // (a NotScriptable property permits no Read: no member to a script)
        assert!(find("Model", b"WorldPivotData").is_none());
    }
}

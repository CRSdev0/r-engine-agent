//! The methods a game script may not call, for a capability it lacks ([`METHOD_CAPABILITIES`]).
//!
//! Measured in a playing client and its server at script identity 2 (Roblox 0.747, two sessions of each, and 0.748, one of each, all
//! alike): every method of data/reflection.json and data/reflection-security.json on every class a game script reaches, 2,392 of them on a
//! client and 2,380 on a server, read and called with nothing at all, which runs none of them
//! (tools/parity/probes/method_capabilities.luau).
//!
//! - A method reads as a function whatever it needs. A call raises "The current thread cannot call 'EnableCoverage' (lacking capability
//!   PluginOrOpenCloud)" exactly when its Call permit needs a capability the code lacks, 981 of them on a client, naming that one; every
//!   other one raises as a missing self does. The text has no position, and pcall catches it.
//! - The refusal comes before self and the arguments: with none, with any, on another instance or on none at all it is the same error, and
//!   whatever the side of the game would say (lua/sides.rs).
//! - Identity 4 (the command bar's, what a harness run at `--identity 4` has) holds Plugin, LocalUser and PluginOrOpenCloud: it calls the
//!   111 that need one of those (58, 40 and 13; one session of each side) and is refused the rest. A plugin's code (the edit run context) lacks LocalUser too (Studio 0.748, edit
//!   mode: the Workspace's and WorldRoot's).
//! - Fifteen of VoiceChatInternal's methods are called for all their permits say (tools/capability-properties.mjs CALLABLE).
//!
//! A host layer's behaviour for one takes its calls as they come, as the engine's own code would.

use mlua::Lua;

use super::{Flow, raise};
use crate::{ClassId, Engine, NameId, services::reflection_data};

/// The methods whose Call permit needs a capability a game script lacks: the class that declares each, its name and those capabilities,
/// sorted by the two names (tools/capability-properties.mjs).
pub(crate) const METHOD_CAPABILITIES: &[(&str, &str, &str)] = include!("method_capabilities.rs");

/// Those the engine emulates for code that may call them; every other one is an unemulated method, past its refusal.
pub(crate) const EMULATED: &[(&str, &str)] = &[
    ("Animator", "StepAnimations"), ("DataModel", "GetJobsInfo"), ("Instance", "GetDebugId"), ("Player", "LoadCharacterBlocking"),
    ("RenderSettings", "GetMaxQualityLevel"),
    ("RunService", "IsEdit"), ("ScriptEditorService", "GetEditorSource"), ("ScriptEditorService", "UpdateSourceAsync"),
];

/// What a call of a method needs that a game script lacks
pub(crate) struct Permit {
    /// The class that declares the method
    pub(crate) declaring: ClassId,
    name: NameId,
    need: u64,
}

impl Permit {
    /// Raises what a client raises for a call by code that lacks the capability.
    pub(crate) fn check(&self, lua: &Lua, engine: &Engine) -> Result<(), Flow> {
        match reflection_data::first_lacking(engine.capabilities(lua), self.need) {
            Some(capability) => raise(format!("The current thread cannot call '{}' (lacking capability {capability})", engine.reflection.name(self.name))),
            None => Ok(()),
        }
    }
}

/// What a call of method `name` of `class`, declared there or in a superclass, needs that a game script lacks; None for a method scripts call
pub(crate) fn permit(engine: &Engine, class: ClassId, name: NameId) -> Option<Permit> {
    let reflection = &engine.reflection;
    let declaring = reflection.declaring_class(class, name);
    let key = (&*reflection.class(declaring).name, reflection.name(name));
    let at = METHOD_CAPABILITIES.binary_search_by(|&(class, method, _)| (class, method).cmp(&key)).ok()?;
    Some(Permit { declaring, name, need: reflection_data::caps_of(METHOD_CAPABILITIES[at].2) })
}

/// Guards the engine's own behaviours for refused methods ([`EMULATED`]), before a host's layers, whose behaviours are called as they are.
pub(crate) fn guard_emulated(engine: &Engine) {
    let mut behaviors = engine.behaviors.borrow_mut();
    for &(class, method) in EMULATED {
        if let (Some(class), Some(method)) = (engine.class_id(class), engine.reflection.name_id(method)) {
            behaviors.guard(class, method);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, RunContext};

    /// The table is sorted by its lookup's key, and it is what data/reflection-security.json makes (tools/capability-properties.mjs, which
    /// tools/reflection-security.mjs runs): every method whose Call permit needs a capability a game script lacks, but the fifteen of
    /// VoiceChatInternal's it calls
    #[test]
    fn refused_methods_are_what_the_security_data_makes() {
        use reflection_data::{SCRIPT_CAPS, caps_of, holds};
        let security: serde_json::Value = serde_json::from_slice(crate::data::REFLECTION_SECURITY).unwrap();
        let mut made = std::collections::BTreeMap::new();
        for class in security["classes"].as_array().unwrap().iter().chain(security["extend"].as_array().unwrap()) {
            let name = class["name"].as_str().unwrap();
            let own = class["methods"].as_array().into_iter().flatten().map(|method| (method["name"].as_str().unwrap(), &method["permits"]));
            let more = class["permits"]["methods"].as_object().into_iter().flatten().map(|(method, permits)| (method.as_str(), permits));
            for (method, permits) in own.chain(more) {
                let need = permits["Call"].as_str().map_or(0, caps_of) & !SCRIPT_CAPS;
                if !holds(SCRIPT_CAPS, need) {
                    made.insert((name, method), need);
                }
            }
        }
        let listed: Vec<_> = METHOD_CAPABILITIES.iter().map(|&(class, method, need)| ((class, method), caps_of(need))).collect();
        assert!(listed.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for ((class, method), need) in &listed {
            assert_eq!(made.remove(&(*class, *method)), Some(*need), "{class}.{method}: run node tools/capability-properties.mjs");
        }
        assert!(made.len() == 15 && made.keys().all(|key| key.0 == "VoiceChatInternal"), "{made:?}");
        for &(class, method) in EMULATED {
            assert!(listed.iter().any(|row| row.0 == (class, method)), "{class}.{method}");
        }
    }

    /// Every behaviour the engine has for a refused method is guarded: one that is not would run for a game script.
    #[test]
    fn every_behaviour_of_a_refused_method_is_guarded() {
        let client = Options { mode: "play".into(), ..Options::default() };
        let server = Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() };
        for options in [client, server] {
            let engine = Engine::new(options).unwrap();
            crate::lua::start(&Lua::new(), &engine).unwrap();
            let behaviors = engine.behaviors.borrow();
            let mut open = Vec::new();
            for (class, name) in behaviors.method_keys() {
                if permit(&engine, class, name).is_some_and(|permit| engine.reflection.class(class).is_a(permit.declaring)) && !behaviors.is_guarded(class, name) {
                    open.push(format!("{}.{}", engine.reflection.class(class).name, engine.reflection.name(name)));
                }
            }
            assert!(open.is_empty(), "{open:?}");
        }
    }

    fn printed(options: Options, replace: bool, script: &str) -> Vec<String> {
        let engine = Engine::new(options).unwrap();
        let emulator = crate::Emulator::start(engine.clone(), &crate::mount::ProjectSpec::default()).unwrap();
        if replace {
            for (class, method) in [("Instance", "GetDebugId"), ("ScrollingFrame", "ScrollToTop")] {
                let (class, method) = (engine.class_id(class).unwrap(), engine.reflection.name_id(method).unwrap());
                engine.behaviors.borrow_mut().add_method(class, method, std::rc::Rc::new(|lua, _, _, _| Ok(super::super::values([mlua::Value::String(lua.create_string("a host's")?)]))));
            }
            engine.clear_member_cache();
        }
        let call = emulator.run("Test", script).unwrap();
        emulator.run_until(0.1).unwrap();
        assert!(call.is_finished().unwrap(), "{:?}", emulator.output());
        emulator.output().into_iter().filter(|entry| ["print", "missing", "error"].contains(&entry.kind)).map(|entry| entry.message).collect()
    }

    fn client() -> Options {
        Options { mode: "play".into(), ..Options::default() }
    }

    /// What a host's layer puts in a refused method's place is called as it is, through its value and with `:`; the refusal is the engine's
    /// own method's, and an unemulated one's
    #[test]
    fn a_hosts_behaviour_for_a_refused_method_is_not_refused() {
        let script = r#"
            local Frame = Instance.new("ScrollingFrame")
            print(select(2, pcall(Frame.GetDebugId, Frame)), select(2, pcall(function() return Frame:GetDebugId() end)))
            print(select(2, pcall(Frame.ScrollToTop, Frame)), select(2, pcall(function() return Frame:ScrollToTop() end)))
        "#;
        let refused = |name: &str, capability: &str| {
            let text = format!("The current thread cannot call '{name}' (lacking capability {capability})");
            format!("{text} {text}")
        };
        assert_eq!(printed(client(), false, script), [refused("GetDebugId", "Plugin"), refused("ScrollToTop", "RobloxScript")]);
        assert_eq!(printed(client(), true, script), ["a host's a host's", "a host's a host's"]);
    }

    /// A plugin's code, what an edit run has, calls what lacks only Plugin or PluginOrOpenCloud: the emulated ones answer and the rest
    /// report themselves by the instance's own class; its Players are its harness's, so it writes what they are
    #[test]
    fn an_edit_run_calls_a_plugins_methods_and_writes_its_players() {
        let edit = Options { mode: "edit".into(), run_context: RunContext::Edit, ..Options::default() };
        let script = r#"
            print(type(workspace:GetDebugId()), game:GetService("RunService"):IsEdit(), type(game:GetJobsInfo()))
            print(workspace:StepPhysics(1), pcall(function() return game:GetService("Stats"):GetMemoryCategoryNames() end))
            print(pcall(workspace.StepPhysics))
            print(pcall(function() return game:GetFastInt("x") end))
            local Person = Instance.new("Player")
            Person.UserId = 5
            Person.DisplayName = "Other"
            Person.DevTouchMovementMode = Enum.DevTouchMovementMode.Thumbstick
            print(Person.UserId, Person.DisplayName, Person.DevTouchMovementMode.Name)
        "#;
        assert_eq!(
            printed(edit, false, script),
            [
                // (the jobs are the engine process itself: a stand-in)
                "DataModel.GetJobsInfo is not emulated",
                "string true table",
                "WorldRoot.StepPhysics is not emulated",
                "nil false The current thread cannot call 'GetMemoryCategoryNames' (lacking capability InternalTest)",
                "false Expected ':' not '.' calling member function StepPhysics",
                "false The current thread cannot call 'GetFastInt' (lacking capability LocalUser)",
                "5 Other Thumbstick",
            ]
        );
    }
}

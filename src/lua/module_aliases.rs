//! Require aliases from `.config` ModuleScripts (`require("@Name/...")`), as Roblox resolves them (measured, Studio 0.747 and
//! 0.749, a playing client and a server: tools/parity/probes/require_aliases.luau, require_alias_values.luau and
//! require_alias_configs.luau).
//!
//! A path `@Name/...` that is neither `@self` nor `@game` is looked up from the requiring script's parent upwards: in each
//! directory the first child named exactly `.config` is the one read, and only when it is a ModuleScript. Its source runs in a reduced
//! environment, once per source text; what it returns must be a table of the shape [`parse`] checks, else it defines nothing
//! (silently). Its `luau.aliases` names the paths; the nearest config that defines the name (in any case) wins.

use std::{collections::BTreeMap, rc::Rc};

use mlua::{
    chunk::{ChunkMode, Compiler},
    prelude::*,
};

use super::{materialize, source_rc};
use crate::{Engine, InstanceId, reflection::KClass};

/// The name a configuration ModuleScript has
pub(super) const CONFIG_NAME: &[u8] = b".config";

/// The aliases a `.config` defines: lower-case name (ASCII only) -> the path it stands for, cut at a NUL as a C string is
#[derive(Default)]
pub(super) struct AliasTable {
    names: BTreeMap<String, String>,
}

/// What a lookup of an alias found
pub(super) enum Lookup {
    /// The config that defines it, and what it stands for
    Found { value: String, config: InstanceId },
    /// No config above defines it: whether any `.config` ModuleScript was read on the way up decides the error
    Missing { any_config: bool },
}

fn parent_of(engine: &Engine, id: InstanceId) -> Option<InstanceId> {
    engine.state.borrow().dom.at(id).parent
}

/// Whether `module` is named `.config`: a ModuleScript of that name is no module to require
pub(super) fn is_config_name(engine: &Engine, module: InstanceId) -> bool {
    engine.state.borrow().dom.at(module).name.as_bytes() == CONFIG_NAME
}

/// The config of directory `dir`: its first child named `.config`, when that is a ModuleScript
fn config_of(engine: &Engine, dir: InstanceId) -> Option<InstanceId> {
    materialize(engine, dir);
    let module_script = engine.reflection.k(KClass::ModuleScript);
    let state = engine.state.borrow();
    state.dom.find_child(dir, CONFIG_NAME).filter(|&config| Some(state.dom.at(config).class) == module_script)
}

/// Looks `name` (lower case) up from the directory `from` upwards
pub(super) fn find(lua: &Lua, engine: &Rc<Engine>, from: Option<InstanceId>, name: &str) -> Lookup {
    let mut any_config = false;
    let mut dir = from;
    while let Some(current) = dir {
        if let Some(config) = config_of(engine, current) {
            any_config = true;
            if let Some(value) = table_of(lua, engine, config).and_then(|table| table.names.get(name).cloned()) {
                return Lookup::Found { value, config };
            }
        }
        dir = parent_of(engine, current);
    }
    Lookup::Missing { any_config }
}

/// The aliases `config` defines now. A source text is run once (the result is kept by the text, so a config that returns
/// `os.clock()` keeps the value it first had, whichever instance holds the text, however it moves or is renamed; measured), and
/// a changed Source applies to the next lookup.
fn table_of(lua: &Lua, engine: &Rc<Engine>, config: InstanceId) -> Option<Rc<AliasTable>> {
    let source = source_rc(engine, config)?;
    if let Some(known) = engine.modules.borrow().alias_configs.get(&*source) {
        return known.clone();
    }
    let table = evaluate(lua, &source).map(Rc::new);
    engine.modules.borrow_mut().alias_configs.insert(Rc::from(&*source), table.clone());
    table
}

/// Runs a config's source and checks what it returned: None for a source that does not compile, raises, yields (it runs on a thread
/// of its own, where it may yield as far as it can tell, and a yield ends it, through `pcall` too), or does not return exactly one
/// value of the right shape. Compiled with no vector constructor: `Vector3.new` is a global the config does not have.
fn evaluate(lua: &Lua, source: &[u8]) -> Option<AliasTable> {
    let bytecode = Compiler::new().compile(source).ok()?;
    let environment = environment(lua).ok()?;
    let chunk = lua.load(&bytecode[..]).set_mode(ChunkMode::Binary).set_name("=config").set_environment(environment).into_function().ok()?;
    let thread = lua.create_thread(chunk).ok()?;
    let mut returned = thread.resume::<LuaMultiValue>(()).ok()?;
    if thread.status() != LuaThreadStatus::Finished || returned.len() != 1 {
        return None;
    }
    parse(returned.pop_front()?)
}

/// The globals a config sees (measured): the standard libraries and the base functions, `_G` the environment itself, `print`
/// printing nowhere, `typeof` naming a vector `vector`, and no `game`, `script`, `require`, `task`, `Instance`, datatype
/// constructors, `warn`, `shared`, `loadstring` or time functions; `os` and `debug` keep what a config reads of them. The
/// environment is read-only.
fn environment(lua: &Lua) -> LuaResult<LuaTable> {
    const GLOBALS: &[&str] = &[
        "_VERSION",
        "assert",
        "bit32",
        "buffer",
        "coroutine",
        "error",
        "gcinfo",
        "getfenv",
        "getmetatable",
        "ipairs",
        "math",
        "newproxy",
        "next",
        "pairs",
        "pcall",
        "rawequal",
        "rawget",
        "rawlen",
        "rawset",
        "select",
        "setfenv",
        "setmetatable",
        "string",
        "table",
        "tonumber",
        "tostring",
        "type",
        "unpack",
        "utf8",
        "vector",
        "xpcall",
    ];
    let globals = lua.globals();
    let environment = lua.create_table()?;
    for name in GLOBALS {
        environment.raw_set(*name, globals.raw_get::<LuaValue>(*name)?)?;
    }
    for (library, names) in [("os", &["clock", "date", "difftime", "time"][..]), ("debug", &["info", "traceback"][..])] {
        let kept = lua.create_table()?;
        if let LuaValue::Table(full) = globals.raw_get::<LuaValue>(library)? {
            for name in names {
                kept.raw_set(*name, full.raw_get::<LuaValue>(*name)?)?;
            }
        }
        environment.raw_set(library, kept)?;
    }
    environment.raw_set("print", lua.create_function(|_, _: LuaMultiValue| Ok(()))?)?;
    // (the game's typeof names a vector Vector3; a config's does not)
    let game_typeof = globals.raw_get::<LuaFunction>("typeof")?;
    let config_typeof = lua.create_function(move |lua, value: LuaValue| match value {
        LuaValue::Vector(_) => Ok(LuaValue::String(lua.create_string("vector")?)),
        other => game_typeof.call::<LuaValue>(other),
    })?;
    environment.raw_set("typeof", config_typeof)?;
    environment.raw_set("_G", environment.clone())?;
    environment.set_readonly(true);
    Ok(environment)
}

/// What a config returned, as a table of aliases (measured, 0.749: tools/parity/probes/require_alias_configs.luau). The value must
/// be a table whose string and number keys hold values a JSON document can (no function, thread, userdata, vector or buffer; no key
/// of another type), and whose `luau` key is a table. In it: every key is a string; `aliases` is a table of string names (shaped as
/// [`valid_name`] says) and string values; `languagemode` is `strict`, `nonstrict` or `nocheck`; `lint` is a table of rule names
/// to booleans; `globals` is an array of strings; any other key (`languageMode` and `lintErrors` among them) holds any such value.
/// Anything else makes the whole config define nothing. The tables are read raw.
fn parse(value: LuaValue) -> Option<AliasTable> {
    let LuaValue::Table(root) = value else { return None };
    for pair in root.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair.ok()?;
        if !matches!(key, LuaValue::String(_) | LuaValue::Integer(_) | LuaValue::Number(_)) || !convertible(&value, 0) {
            return None;
        }
    }
    let LuaValue::Table(luau) = root.raw_get::<LuaValue>("luau").ok()? else { return None };
    let mut names = BTreeMap::new();
    for pair in luau.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair.ok()?;
        let LuaValue::String(key) = key else { return None };
        match &*key.as_bytes() {
            b"aliases" => names = aliases_of(&value)?,
            b"languagemode" => match &value {
                LuaValue::String(mode) if matches!(&*mode.as_bytes(), b"strict" | b"nonstrict" | b"nocheck") => {}
                _ => return None,
            },
            b"lint" => lint_ok(&value)?,
            b"globals" => globals_ok(&value)?,
            // (any value the root's check took)
            _ => {}
        }
    }
    Some(AliasTable { names })
}

/// Whether a JSON document holds the value: nothing but booleans, numbers, strings and tables whose keys are strings or numbers
fn convertible(value: &LuaValue, depth: usize) -> bool {
    match value {
        LuaValue::Nil | LuaValue::Boolean(_) | LuaValue::Integer(_) | LuaValue::Number(_) | LuaValue::String(_) => true,
        LuaValue::Table(table) if depth < 100 => table.pairs::<LuaValue, LuaValue>().all(|pair| match pair {
            Ok((key, value)) => matches!(key, LuaValue::String(_) | LuaValue::Integer(_) | LuaValue::Number(_)) && convertible(&value, depth + 1),
            Err(_) => false,
        }),
        _ => false,
    }
}

/// The text up to its first NUL
fn c_string(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len())]
}

/// An alias name a config may define (measured): not empty, not `.` or `..`, made of ASCII letters, digits, `_`, `-` and `.`,
/// with one `@` allowed at the start (a name that is just `@` too)
fn valid_name(name: &[u8]) -> bool {
    if name == b"@" {
        return true;
    }
    if name.is_empty() || name == b"." || name == b".." {
        return false;
    }
    let rest = name.strip_prefix(b"@").unwrap_or(name);
    rest.iter().all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// A config's `aliases` table. Names that differ only in case are one alias: the one that sorts first by its bytes defines it
/// (measured: `AB` over `Ab`, `aB`, `ab`; `B` over `b`).
fn aliases_of(value: &LuaValue) -> Option<BTreeMap<String, String>> {
    let LuaValue::Table(table) = value else { return None };
    let mut entries: Vec<(Vec<u8>, String)> = Vec::new();
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (LuaValue::String(name), LuaValue::String(path)) = pair.ok()? else { return None };
        let name = c_string(&name.as_bytes()).to_vec();
        if !valid_name(&name) {
            return None;
        }
        entries.push((name, String::from_utf8_lossy(c_string(&path.as_bytes())).into_owned()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut names = BTreeMap::new();
    for (name, path) in entries {
        names.entry(String::from_utf8_lossy(&name).to_ascii_lowercase()).or_insert(path);
    }
    Some(names)
}

/// The lint rules a config's `lint` table may name (measured: these and `*` are accepted, any other name voids the config)
const LINT_RULES: &[&str] = &[
    "*",
    "UnknownGlobal",
    "DeprecatedGlobal",
    "GlobalUsedAsLocal",
    "LocalShadow",
    "SameLineStatement",
    "MultiLineStatement",
    "LocalUnused",
    "FunctionUnused",
    "ImportUnused",
    "BuiltinGlobalWrite",
    "PlaceholderRead",
    "UnreachableCode",
    "UnknownType",
    "ForRange",
    "UnbalancedAssignment",
    "ImplicitReturn",
    "DuplicateLocal",
    "FormatString",
    "TableLiteral",
    "UninitializedLocal",
    "DuplicateFunction",
    "DeprecatedApi",
    "TableOperations",
    "DuplicateCondition",
    "MisleadingAndOr",
    "CommentDirective",
    "IntegerParsing",
    "ComparisonPrecedence",
    "RedundantNativeAttribute",
];

fn lint_ok(value: &LuaValue) -> Option<()> {
    let LuaValue::Table(table) = value else { return None };
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (LuaValue::String(rule), LuaValue::Boolean(_)) = pair.ok()? else { return None };
        if !LINT_RULES.iter().any(|known| known.as_bytes() == &*rule.as_bytes()) {
            return None;
        }
    }
    Some(())
}

fn globals_ok(value: &LuaValue) -> Option<()> {
    let LuaValue::Table(table) = value else { return None };
    let length = table.raw_len();
    let mut count = 0;
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (LuaValue::Integer(index), LuaValue::String(_)) = pair.ok()? else { return None };
        if index < 1 || index as usize > length {
            return None;
        }
        count += 1;
    }
    (count == length).then_some(())
}

/// What an alias's value names, from `config` (the module that holds it) and as `current` was asked for (measured):
/// - `./` and `../` paths start at the config's parent, as a script's do, and separate at `/` alone (a `\` is part of a name);
/// - `@game/...` is absolute (`@Game` is not: a nested alias is matched as written, so only lower case names a config's alias);
/// - another `@name` is looked up in the configs above the one that holds the value (never in it or beside it), and its own value
///   is read from that config; one that is `current` itself raises `detected alias cycle (@x -> @x)`; `@rbx`, `@roblox` and `@std`
///   are reserved; with no config above the error is `@<name> is not a valid alias`, else `could not resolve alias "<name>"`;
/// - anything else (`.`, `..`, a bare name, a leading `/` or `\`, `x:y`, an empty value) raises `could not jump to alias "<value>"`.
pub(super) fn resolve_value(
    lua: &Lua,
    engine: &Rc<Engine>,
    value: &str,
    config: InstanceId,
    current: &str,
    fail: &dyn Fn(String) -> String,
) -> Result<Option<InstanceId>, String> {
    let dir = parent_of(engine, config);
    if value.starts_with("./") || value.starts_with("../") {
        return super::walk(engine, dir, value, fail);
    }
    let Some(alias) = value.strip_prefix('@') else { return Err(fail(format!("could not jump to alias \"{value}\""))) };
    let (name, rest) = match alias.find('/') {
        Some(at) => alias.split_at(at),
        None => (alias, ""),
    };
    match name {
        "game" => super::walk(engine, Some(engine.world().game), rest, fail),
        "rbx" | "roblox" | "std" => Err(fail(format!("@{name} is not a valid alias (ambiguous)"))),
        _ if name == current => Err(fail(format!("detected alias cycle (@{current} -> @{current})"))),
        _ => match find(lua, engine, dir.and_then(|dir| parent_of(engine, dir)), name) {
            Lookup::Found { value, config } => {
                let start = resolve_value(lua, engine, &value, config, name, fail)?;
                super::walk(engine, start, rest, fail)
            }
            Lookup::Missing { any_config } => Err(fail(missing(name, any_config))),
        },
    }
}

/// What an alias no config defines raises: `could not resolve alias "<name>"` when a `.config` was read on the way up (an invalid
/// one counts), else `@<name> is not a valid alias`
pub(super) fn missing(name: &str, any_config: bool) -> String {
    if any_config { format!("could not resolve alias \"{name}\"") } else { format!("@{name} is not a valid alias") }
}

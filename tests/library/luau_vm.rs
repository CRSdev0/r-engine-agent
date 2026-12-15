//! Patched Luau VM behaviour (patches/luau/, applied to luau0-src via [patch.crates-io]).
//!
//! Ported from the Lune-hosted runtime/tests/table_find.luau and runtime/tests/native_builtins.luau.
//! The Luau sources live in tests/luau/ and run through mlua directly, so they exercise the same VM
//! build the engine links.

use mlua::{chunk::Compiler, Function, Lua, LuaSerdeExt, Result, Table, Value};

const TABLE_FIND: &str = include_str!("../luau/table_find.luau");
const NATIVE_BUILTINS: &str = include_str!("../luau/native_builtins.luau");

fn codegen_supported() -> bool {
    unsafe { mlua::ffi::luau_codegen_supported() != 0 }
}

/// table.find fast path: holes, start index bounds, identity, __eq, and a frozen 191232-case hash
/// recorded on the unpatched VM. Runs once interpreted and once with JIT (native codegen) enabled
/// when the CPU supports it.
#[test]
fn table_find_fast_path() -> Result<()> {
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit);
        lua.load(TABLE_FIND).set_name("table_find").exec()?;
    }
    Ok(())
}

/// Luau 0.747 as a live 0.747 client runs it (its flag values, data/luau-flags.json): the buffer.readvectorf32x* and
/// writevectorf32x* functions are behind debug flags the client leaves off, so they do not exist and a call raises as any
/// missing function's does (the client's own capture: tools/parity/expected/buffer_vector_f32.txt); the integer type and
/// library are gone, and mlua's default libraries open none; mlua reads every value type by 0.747's tags
/// (patches/mlua-sys.patch: 0.747 moved each tag after LUA_TNUMBER down by one). Interpreted, and in native code when the
/// CPU supports it.
#[test]
fn release_747_library_and_type_tags_follow_the_client() -> Result<()> {
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit && codegen_supported());
        let report: String = lua
            .load(
                r#"
                local Names = {}
                for _, Name in { "readvectorf32x2", "readvectorf32x3", "readvectorf32x4", "writevectorf32x2", "writevectorf32x3", "writevectorf32x4" } do
                    table.insert(Names, Name .. "=" .. tostring(buffer[Name]))
                end
                local Ok, Message = pcall(function() return buffer.readvectorf32x3(buffer.create(12), 0) end)
                local Called = Ok and "ok" or (string.find(Message, "attempt to call a nil value", 1, true) and "missing" or Message)
                return table.concat(Names, " ") .. " | " .. Called .. " | integer=" .. tostring(integer)
            "#,
            )
            .set_name("release_747")
            .eval()?;
        assert_eq!(report, "readvectorf32x2=nil readvectorf32x3=nil readvectorf32x4=nil writevectorf32x2=nil writevectorf32x3=nil writevectorf32x4=nil | missing | integer=nil");
        let values: mlua::MultiValue = lua.load("return nil, true, 1.5, vector.create(1, 2, 3), 'text', {}, print, coroutine.create(print), buffer.create(2)").eval()?;
        let kinds: Vec<&str> = values.iter().map(|value| value.type_name()).collect();
        assert_eq!(kinds, ["nil", "boolean", "number", "vector", "string", "table", "function", "thread", "buffer"]);
    }
    Ok(())
}

/// Luau 0.749 as a live 0.749 client runs it (its flag values, data/luau-flags.json): an allocation past a limit raises
/// `memory allocation error: block too big`, as the client does, where the 0.749 tag names what was too big and the limit
/// (patches/luau/35-client-allocation-error.patch), and `while local` parses, its binding taking the condition's value each
/// iteration until the first falsy one (the client serves FFlagLuauExperimentalWhileLocalSyntax on). The client's own capture:
/// tools/parity/expected/luau_749.txt. Interpreted, and in native code when the CPU supports it.
#[test]
fn release_749_errors_and_while_local_follow_the_client() -> Result<()> {
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit && codegen_supported());
        let report: String = lua
            .load(
                r#"
                local Ok, Message = pcall(buffer.create, 2 ^ 30 + 1)
                local Seen, Index, Items = {}, 0, { "a", "b", false, "c" }
                while local Item = Items[Index + 1] do
                    Index += 1
                    table.insert(Seen, Item)
                end
                return tostring(Ok) .. " " .. Message .. " | " .. table.concat(Seen, " ")
            "#,
            )
            .set_name("release_749")
            .eval()?;
        assert_eq!(report, "false memory allocation error: block too big | a b");
    }
    Ok(())
}

/// The 0.750 client enables LuauCoroWrapFinalizeClear. A rejected finalizer must not run on a later close.
#[test]
fn release_750_wrapped_coroutine_discards_finalizers() -> Result<()> {
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit && codegen_supported());
        lua.load(r#"
            local thread
            local calls = 0
            local run = coroutine.wrap(function()
                thread = coroutine.running()
                coroutine.finally(thread, function()
                    calls += 1
                end)
            end)
            local ok, err = pcall(run)
            assert(not ok and string.find(err, "cannot run finalizers from a wrapped coroutine", 1, true))
            assert(coroutine.close(thread))
            assert(calls == 0)
        "#).set_name("release_750").exec()?;
    }
    Ok(())
}

/// A C function's values stop at Luau's own 8,000 stack slots, its arguments among them, as in a Roblox client
/// (patches/luau/39-host-stack-limit.patch; the client's edges: tools/parity/expected/cstack_limit.txt): table.unpack, its
/// builtin fast path, string.byte and coroutine.resume raise their errors one value past the edge. Interpreted, and in
/// native code when the CPU supports it.
#[test]
fn c_functions_stop_at_luaus_8000_stack_slots() -> Result<()> {
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit && codegen_supported());
        let report: String = lua
            .load(r##"
                local Big = table.create(9000, 0)
                local Text = string.rep("a", 9000)
                local function Edge(Function)
                    local Parts = {}
                    for _, Count in { 7997, 7998, 7999, 8000 } do
                        local Ok, Result = pcall(Function, Count)
                        table.insert(Parts, if Ok then tostring(Result) else (string.gsub(Result, "^[^:]*:%d+: ", "")))
                    end
                    return table.concat(Parts, ",")
                end
                return table.concat({
                    Edge(function(Count) return select("#", table.unpack(table.create(Count, 0))) end),
                    Edge(function(Count) return select("#", table.unpack(Big, 1, Count)) end),
                    Edge(function(Count) return select("#", string.byte(Text, 1, Count)) end),
                    Edge(function(Count)
                        local Ok, Result = coroutine.resume(coroutine.create(function(...) return select("#", ...) end), 0, 0, table.unpack(table.create(Count - 2, 0)))
                        return if Ok then Result else error(Result, 0)
                    end),
                }, "\n")
            "##)
            .set_name("cstack")
            .eval()?;
        assert_eq!(
            report,
            "7997,7998,7999,too many results to unpack\n\
             7997,too many results to unpack,too many results to unpack,too many results to unpack\n\
             7997,stack overflow (string slice too long),stack overflow (string slice too long),stack overflow (string slice too long)\n\
             7997,7998,7999,too many arguments to resume",
            "jit {jit}"
        );
    }
    Ok(())
}

/// The host keeps its own stack limit (patches/luau/39-host-stack-limit.patch), above the 8,000 slots a C function may
/// use: mlua holds every value Rust keeps on one thread's stack, and a Rust function may return more than a library
/// function can. The Rust pseudo-indices are the C ones (mlua-sys takes both limits from the build): the registry and the
/// globals read through them.
#[test]
fn the_host_keeps_its_own_stack_limit_past_luaus() -> Result<()> {
    assert_eq!(mlua::ffi::LUAI_MAXCSTACK, 8000);
    assert_eq!(mlua::ffi::LUAI_MAXHOSTCSTACK, 1_000_000);
    assert_eq!(mlua::ffi::LUA_REGISTRYINDEX, -mlua::ffi::LUAI_MAXHOSTCSTACK - 2000);
    let lua = Lua::new();
    let held = (0..20_000).map(|index| lua.create_table_from([(1, index)])).collect::<Result<Vec<Table>>>()?;
    assert_eq!(held[19_999].get::<i64>(1)?, 19_999);
    let many = lua.create_function(|_, count: usize| Ok(mlua::Variadic::from_iter(std::iter::repeat_n(0, count))))?;
    lua.globals().set("many", many)?;
    assert_eq!(lua.load("return select('#', many(20000))").eval::<i64>()?, 20_000);
    lua.set_named_registry_value("stack_limit_probe", 42)?;
    let (globals, registered): (Table, i64) = unsafe {
        lua.exec_raw((), |state| {
            mlua::ffi::lua_pushvalue(state, mlua::ffi::LUA_GLOBALSINDEX);
            mlua::ffi::lua_getfield(state, mlua::ffi::LUA_REGISTRYINDEX, c"stack_limit_probe".as_ptr());
        })?
    };
    assert_eq!(globals, lua.globals());
    assert_eq!(registered, 42);
    Ok(())
}

/// Lune's `Luau.load` with `environment` and `injectGlobals = false`: a fresh environment table
/// carrying the custom environment's metatable and raw fields. JIT is off because the environment
/// changed (as in Lune).
fn fresh_environment(lua: &Lua, custom: &Table) -> Result<Table> {
    let environment = lua.create_table()?;
    environment.set_metatable(custom.metatable())?;
    for pair in custom.pairs::<Value, Value>() {
        let (key, value) = pair?;
        environment.raw_set(key, value)?;
    }
    Ok(environment)
}

fn debug_name(options: &Table) -> Result<String> {
    Ok(options.get::<Option<String>>("debugName")?.unwrap_or_else(|| "luau.load(...)".into()))
}

/// Global names reachable from `table` and its `__index` chain (tools/native-host/lune.patch).
fn collect_names(table: &Table, names: &mut std::collections::BTreeSet<String>, depth: usize) -> Result<()> {
    if depth > 16 {
        return Err(mlua::Error::runtime("environment chain too deep"));
    }
    for pair in table.pairs::<Value, Value>() {
        if let (Value::String(key), _) = pair? {
            names.insert(key.to_str()?.to_string());
        }
    }
    if let Some(meta) = table.metatable() {
        match meta.raw_get::<Value>("__index")? {
            Value::Nil => (),
            Value::Table(parent) => collect_names(&parent, names, depth + 1)?,
            _ => return Err(mlua::Error::runtime("native environment requires table __index")),
        }
    }
    Ok(())
}

/// Installs the host globals native_builtins.luau used from Lune: Luau.compile / Luau.load /
/// Luau.loadNative (mirroring load_native in tools/native-host/lune.patch), Serde.encode('json')
/// and Process.env.R_INTERFACE_REQUIRE_NATIVE.
fn install_host(lua: &Lua) -> Result<()> {
    let luau = lua.create_table()?;
    luau.set(
        "compile",
        lua.create_function(|lua, (source, options): (mlua::String, Option<Table>)| {
            let level = match &options {
                Some(options) => options.get::<Option<u8>>("optimizationLevel")?.unwrap_or(1),
                None => 1,
            };
            let bytes = Compiler::new().set_optimization_level(level).compile(source.as_bytes())?;
            lua.create_string(bytes)
        })?,
    )?;
    luau.set(
        "load",
        lua.create_function(|lua, (bytecode, options): (mlua::String, Table)| -> Result<Function> {
            let custom: Table = options.get("environment")?;
            assert!(!options.get::<Option<bool>>("injectGlobals")?.unwrap_or(true), "harness supports injectGlobals=false only");
            let environment = fresh_environment(lua, &custom)?;
            lua.enable_jit(false);
            lua.load(bytecode.as_bytes().to_vec())
                .set_name(debug_name(&options)?)
                .set_environment(environment)
                .into_function()
        })?,
    )?;
    if codegen_supported() {
        luau.set(
            "loadNative",
            lua.create_function(|lua, (source, options): (mlua::String, Table)| -> Result<Function> {
                if options.get::<Option<bool>>("injectGlobals")?.unwrap_or(true) {
                    return Err(mlua::Error::runtime("native load requires injectGlobals=false"));
                }
                let custom: Table = options.get("environment")?;
                let environment = fresh_environment(lua, &custom)?;
                let mut names = std::collections::BTreeSet::new();
                collect_names(&environment, &mut names, 0)?;
                collect_names(&lua.globals(), &mut names, 0)?;
                let bytes = Compiler::new()
                    .set_optimization_level(2)
                    .set_mutable_globals(names)
                    .compile(source.as_bytes())?;
                environment.set_safeenv(true);
                let previous = lua.globals();
                unsafe {
                    lua.exec_raw::<()>((environment.clone(),), |state| {
                        mlua::ffi::lua_replace(state, mlua::ffi::LUA_GLOBALSINDEX);
                    })?;
                }
                lua.enable_jit(true);
                let loaded = lua
                    .load(bytes)
                    .set_name(debug_name(&options)?)
                    .set_environment(environment)
                    .into_function();
                unsafe {
                    lua.exec_raw::<()>((previous,), |state| {
                        mlua::ffi::lua_replace(state, mlua::ffi::LUA_GLOBALSINDEX);
                    })?;
                }
                lua.enable_jit(false);
                loaded
            })?,
        )?;
    }
    lua.globals().set("Luau", luau)?;

    let serde = lua.create_table()?;
    serde.set(
        "encode",
        lua.create_function(|lua, (format, value): (String, Value)| {
            assert_eq!(format, "json", "harness supports json only");
            let json: serde_json::Value = lua.from_value(value)?;
            Ok(serde_json::to_string(&json).map_err(mlua::Error::external)?)
        })?,
    )?;
    lua.globals().set("Serde", serde)?;

    let env = lua.create_table()?;
    if let Ok(value) = std::env::var("R_INTERFACE_REQUIRE_NATIVE") {
        env.set("R_INTERFACE_REQUIRE_NATIVE", value)?;
    }
    let process = lua.create_table()?;
    process.set("env", env)?;
    lua.globals().set("Process", process)?;
    Ok(())
}

/// Guarded builtin fast paths (math.floor, string.byte, table.insert) under replaced globals,
/// getfenv/setfenv, captured aliases, argument-order mutation, arity/coercion, exact errors and
/// allocation stress. Every check asserts its expected value in the O0 interpreter; when native
/// codegen is supported, the same checks run on O2 native code (safeenv, JIT) and the full JSON log
/// of values and error messages must match the interpreter's byte for byte. Without codegen support
/// (Luau.loadNative is nil) only the interpreted run and its assertions execute.
#[test]
fn native_builtins_guarded_fast_paths() -> Result<()> {
    let lua = Lua::new();
    install_host(&lua)?;
    if !codegen_supported() {
        eprintln!("luau_vm: native codegen unsupported on this build/CPU; interpreter-only comparison");
    }
    lua.load(NATIVE_BUILTINS).set_name("native_builtins").exec()
}

/// The interpreter runs a Luau iterator of a generic for as one of its frames (LUA_CALLINFO_FORGLOOP), so the iterator can
/// yield its coroutine as on Roblox; the stock VM raised "attempt to yield across metamethod/C-call boundary". Native code
/// keeps the stock C call. `const Name = value` parses as a local, as Roblox's Luau does.
#[test]
fn an_interpreted_iterator_yields_and_const_declares_a_local() -> Result<()> {
    let lua = Lua::new();
    lua.enable_jit(false);
    let result: String = lua
        .load(
            r#"
            const Limit = 3
            local function Count(State, Index)
                coroutine.yield("pause")
                if Index < State then
                    return Index + 1, Index * 2
                end
                return nil
            end
            local Thread = coroutine.wrap(function()
                local Seen = {}
                for Index, Double in Count, Limit, 0 do
                    table.insert(Seen, `{Index}/{Double}`)
                end
                return table.concat(Seen, " ")
            end)
            local Pauses = 0
            local Value = Thread()
            while Value == "pause" do
                Pauses += 1
                Value = Thread()
            end
            local const = 2
            return `{Value} {Pauses} {const}`
            "#,
        )
        .set_name("iterator_yield")
        .eval()?;
    assert_eq!(result, "1/0 2/2 3/4 4 2");
    Ok(())
}

/// `math.isnan`, `math.isinf` and `math.isfinite`, Luau's number classifiers (0.701; upstream's own since the 0.746 bump): the
/// results, the strings `luaL_checknumber` takes, the errors, one result, and a constant argument folded by the compiler, with the
/// same answers interpreted, natively compiled and through a plain C call (a table's field, never a fast call).
#[test]
fn math_number_classifiers_answer_as_luau_does() -> Result<()> {
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit && codegen_supported());
        let result: String = lua
            .load(
                r##"
                local K = { Zero = 0, One = 1, Huge = math.huge }
                local Field = { isnan = math.isnan, isinf = math.isinf, isfinite = math.isfinite }
                local Out = {}
                for _, Value in { K.Zero, -K.Zero, K.One, 1e308 * K.One, 5e-324 * K.One, K.Huge, -K.Huge, K.Zero / K.Zero, -(K.Zero / K.Zero), 1e308 * 10 * K.One } do
                    local Fast = `{math.isnan(Value)} {math.isinf(Value)} {math.isfinite(Value)}`
                    assert(Fast == `{Field.isnan(Value)} {Field.isinf(Value)} {Field.isfinite(Value)}`, "a C call answers as the fast call")
                    table.insert(Out, Fast)
                end
                for _, Text in { "1", " 1 ", "0x10", "1e400", "inf", "nan" } do
                    table.insert(Out, `{math.isnan(Text)} {math.isinf(Text)} {math.isfinite(Text)}`)
                end
                assert(math.isnan(0 / 0) and not math.isnan(0) and math.isinf(math.huge) and not math.isinf(-4) and math.isfinite(42) and not math.isfinite(-math.huge))
                assert(select("#", math.isnan(1)) == 1 and select("#", math.isfinite(1, 2, 3)) == 1)
                local function Error(Function, ...)
                    local Ok, Message = pcall(Function, ...)
                    assert(not Ok)
                    return Message
                end
                table.insert(Out, Error(math.isnan, nil))
                table.insert(Out, Error(math.isinf))
                table.insert(Out, Error(math.isfinite, "abc"))
                table.insert(Out, Error(math.isnan, {}))
                return table.concat(Out, "|")
                "##,
            )
            .set_name("classifiers")
            .eval()?;
        assert_eq!(
            result,
            "false false true|false false true|false false true|false false true|false false true|false true false|false true false|\
             true false false|true false false|false true false|\
             false false true|false false true|false false true|false true false|false true false|true false false|\
             invalid argument #1 to 'isnan' (number expected, got nil)|missing argument #1 to 'isinf' (number expected)|\
             invalid argument #1 to 'isfinite' (number expected, got string)|invalid argument #1 to 'isnan' (number expected, got table)",
            "jit {jit}"
        );
    }
    Ok(())
}

unsafe extern "C-unwind" {
    fn lua_setfloatmode(state: *mut mlua::ffi::lua_State, mode: std::ffi::c_int) -> std::ffi::c_int;
}

/// The smallest subnormal double times one, in the host's own arithmetic (never folded): 0 if the host ran in a flushing mode.
fn host_product() -> f64 {
    std::hint::black_box(5e-324_f64) * std::hint::black_box(1.0_f64)
}

/// lua_setfloatmode (patches/luau/19-float-mode.patch): in the flushing mode the interpreter makes a subnormal result zero and still
/// reads a subnormal operand as itself (x86 flush-to-zero without denormals-are-zero), a Rust function the script calls computes in
/// it too, and the host's own arithmetic finds its mode back once the interpreter returns, also when an error unwinds out of it (the
/// VM is built without unwind semantics on MSVC: where the error lands puts it back). The keep mode keeps subnormals; a compile asked
/// to (the mutable global "@floatmode:flush") folds constants in the flushing mode. Elsewhere than x86-64 nothing flushes.
/// Interpreted, and in native code when the CPU supports it (products by 3: native code drops a multiplication by 1).
#[test]
fn the_float_mode_flushes_subnormal_results_inside_the_interpreter_only() -> Result<()> {
    const PROBE: &str = r#"
        local B = buffer.create(8)
        buffer.writeu32(B, 0, 1)
        buffer.writeu32(B, 4, 0)
        local Sub = buffer.readf64(B, 0) -- the smallest subnormal, read at run time
        local F = buffer.create(4)
        buffer.writef32(F, 0, Sub + 1e-39) -- a float32 that is subnormal
        local Caught = select(2, pcall(function() error({ Sub * 3 }) end))[1] -- (a number would gain the error's position)
        return Sub * 3, buffer.readu32(F, 0), vector.create(Sub + 1e-39, 0, 0).X, Sub > 0, Sub * 2 ^ 60, HostProduct(Sub), Caught, Sub * 3
    "#;
    let flushes = cfg!(target_arch = "x86_64");
    let subnormal_f32 = (1e-39_f32) as f64;
    for jit in [false, true] {
        let lua = Lua::new();
        lua.enable_jit(jit && codegen_supported());
        let state = lua.current_thread().state();
        lua.globals().set("HostProduct", lua.create_function(|_, x: f64| Ok(std::hint::black_box(x) * std::hint::black_box(3.0)))?)?;
        type Probe = (f64, u32, f64, bool, f64, f64, f64, f64);
        // the default leaves the thread's mode as it is: kept
        let kept: Probe = lua.load(PROBE).eval()?;
        let three = 3.0 * 5e-324;
        assert_eq!(kept, (three, 0x000AE398, subnormal_f32, true, 5e-324 * 2f64.powi(60), three, three, three), "jit {jit}");

        assert_eq!(unsafe { lua_setfloatmode(state, 1) } != 0, flushes);
        let flushed: Probe = lua.load(PROBE).eval()?;
        if flushes {
            // (a caught error inside the interpreter keeps the mode for what runs after it)
            assert_eq!(flushed, (0.0, 0, 0.0, true, 5e-324 * 2f64.powi(60), 0.0, 0.0, 0.0), "jit {jit}");
        } else {
            assert_eq!(flushed, kept);
        }
        assert_eq!(host_product(), 5e-324, "the mode stays inside the interpreter (jit {jit})");
        // an error that unwinds out of the interpreter, from a nested entry too (a Rust function's call back into Luau)
        lua.globals().set("Reenter", lua.create_function(|lua, ()| lua.load("local B = buffer.create(8) buffer.writeu32(B, 0, 1) error(buffer.readf64(B, 0) * 3)").exec())?)?;
        assert!(lua.load("Reenter()").exec().is_err());
        assert_eq!(host_product(), 5e-324, "the mode stays inside the interpreter after an error (jit {jit})");
        lua.globals().set("Fail", lua.create_function(|_, ()| -> Result<()> { Err(mlua::Error::runtime("a Rust function's error")) })?)?;
        assert!(lua.load("Fail()").exec().is_err());
        assert_eq!(host_product(), 5e-324, "after a Rust function's error (jit {jit})");
        let resumed: Result<()> = lua.load("coroutine.wrap(function() error('in a coroutine') end)()").exec();
        assert!(resumed.is_err());
        assert_eq!(host_product(), 5e-324, "after an error in a coroutine (jit {jit})");

        unsafe { lua_setfloatmode(state, 2) };
        let kept_again: Probe = lua.load(PROBE).eval()?;
        assert_eq!(kept_again, kept, "the keep mode (jit {jit})");

        // constants fold in the flushing mode when the compile asks, whatever mode they then run in
        let folded: (f64, f64, f64) = lua.load("return 2 ^ -1074, 5e-324 * 1, vector.create(1e-45, 0, 0).X").set_compiler(Compiler::new().set_optimization_level(2).add_mutable_global("@floatmode:flush")).eval()?;
        assert_eq!(folded, if flushes { (0.0, 0.0, 0.0) } else { (5e-324, 5e-324, (1e-45_f32) as f64) }, "jit {jit}");
        let unfolded: (f64, f64) = lua.load("return 2 ^ -1074, 5e-324 * 1").set_compiler(Compiler::new().set_optimization_level(2)).eval()?;
        assert_eq!(unfolded, (5e-324, 5e-324), "jit {jit}");
        assert_eq!(host_product(), 5e-324, "the mode stays inside the compile (jit {jit})");
    }
    Ok(())
}


//! The light userdata keys a VM's registry is keyed by (mlua's statics and the engine's): the vendored Luau hashes such a key inside
//! the module by its registration index, its place in the order the process first used these keys, not by where the build put it
//! (patches/luau/40-light-userdata-index.patch). Registration closes once the process made its first engine VM
//! ([`keys_registered`]): by then every key mlua uses was registered, on one thread, in an order no build or thread count changes.
//! A key first used after that hashes into one shared slot ([`fallbacks`] counts those: a test that sees one has found a key to
//! register here). R_ENGINE_HASH_LIGHTUD_OFFSET=1 hashes by the key's offset in the image, as before.

unsafe extern "C" {
    fn lua_closelightudkeys();
    fn lua_lightudfallbacks() -> std::ffi::c_uint;
    #[cfg(test)]
    fn lua_setlightudfallbackhook(hook: Option<unsafe extern "C" fn(key: *const std::ffi::c_void)>);
}

/// Tests: where each key that hashed into the shared slot was first used, by its address (a backtrace each)
#[cfg(test)]
pub(crate) fn watch_fallbacks() -> &'static std::sync::Mutex<Vec<(usize, String)>> {
    static SEEN: std::sync::Mutex<Vec<(usize, String)>> = std::sync::Mutex::new(Vec::new());
    unsafe extern "C" fn seen(key: *const std::ffi::c_void) {
        let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !seen.iter().any(|(at, _)| *at == key as usize) {
            seen.push((key as usize, std::backtrace::Backtrace::force_capture().to_string()));
        }
    }
    // SAFETY: a process-wide hook the vendored Luau calls with a key's address
    unsafe { lua_setlightudfallbackhook(Some(seen)) };
    &SEEN
}

/// The process's first engine VM is made (emulator.rs): the keys mlua uses only later (an error's traceback, a userdata's
/// metatable, serde's array metatable, a coroutine's) are registered by a scratch VM that uses each once, then registration closes
pub fn keys_registered() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        warm();
        // SAFETY: a process-wide switch of the vendored Luau's tables
        unsafe { lua_closelightudkeys() };
    });
}

/// How many hashes of a key inside the module used the shared slot so far (a key registered too late)
pub fn fallbacks() -> u32 {
    // SAFETY: an atomic counter's read
    unsafe { lua_lightudfallbacks() }
}

struct Warm;

impl mlua::UserData for Warm {
    fn add_methods<M: mlua::UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("Get", |_, _, ()| Ok(1));
        methods.add_meta_method(mlua::MetaMethod::Index, |_, _, _: mlua::Value| Ok(2));
        methods.add_meta_method_mut(mlua::MetaMethod::NewIndex, |_, _, _: (mlua::Value, mlua::Value)| Ok(()));
    }
}

/// Each of mlua's keyed paths used once in a scratch VM
fn warm() {
    let lua = mlua::Lua::new();
    let _ = (|| -> mlua::Result<()> {
        let add = lua.create_function(|_, value: i64| Ok(value + 1))?;
        add.call::<i64>(1)?;
        let fails = lua.create_function(|_, ()| -> mlua::Result<()> { Err(mlua::Error::runtime("warm")) })?;
        let _ = fails.call::<()>(());
        lua.globals().set("Fails", fails)?;
        let _ = lua.load("error('warm')").exec();
        let _ = lua.load("return pcall(Fails), pcall(error, {}), xpcall(Fails, debug.traceback)").exec();
        lua.globals().set("Warm", lua.create_userdata(Warm)?)?;
        lua.load("local _ = Warm:Get(), Warm.Missing; Warm.Missing = 1").exec()?;
        let thread = lua.create_thread(lua.create_function(|_, ()| Ok(()))?)?;
        thread.resume::<()>(())?;
        let coroutine = lua.load("return coroutine.wrap(function() coroutine.yield(1) end)").eval::<mlua::Function>()?;
        coroutine.call::<i64>(())?;
        // (the engine's own: the private realm's marker, which keys a harness's environment metatable in the registry, and the
        // signal marker)
        let keys = lua.create_table()?;
        for key in [super::modules::private_marker(), super::signal_marker_ptr()] {
            keys.raw_set(mlua::LightUserData(key), true)?;
        }
        use mlua::LuaSerdeExt;
        let list = lua.to_value(&vec![1, 2])?;
        let _ = lua.from_value::<Vec<i64>>(list)?;
        let _ = lua.from_value::<serde_json::Value>(lua.create_table()?.into_lua(&lua)?)?;
        Ok(())
    })();
}

use mlua::IntoLua;

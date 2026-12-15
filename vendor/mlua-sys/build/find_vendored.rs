#![allow(dead_code)]

pub fn probe_lua() {
    #[cfg(feature = "lua55")]
    let artifacts = lua_src::Build::new().build(lua_src::Lua55);

    #[cfg(feature = "lua54")]
    let artifacts = lua_src::Build::new().build(lua_src::Lua54);

    #[cfg(feature = "lua53")]
    let artifacts = lua_src::Build::new().build(lua_src::Lua53);

    #[cfg(feature = "lua52")]
    let artifacts = lua_src::Build::new().build(lua_src::Lua52);

    #[cfg(feature = "lua51")]
    let artifacts = lua_src::Build::new().build(lua_src::Lua51);

    #[cfg(feature = "luajit")]
    let artifacts = luajit_src::Build::new()
        .lua52compat(cfg!(feature = "luajit52"))
        .build();

    // (the stack limits are luau0-src's: Luau's 8,000 slots for a C function, as in Roblox, and more for the host, which
    // keeps every value Rust holds on one thread's stack; src/luau/lua.rs takes the numbers the libraries were built with)
    #[cfg(feature = "luau")]
    let artifacts = luau0_src::Build::new()
        .enable_codegen(cfg!(feature = "luau-codegen"))
        .set_vector_size(if cfg!(feature = "luau-vector4") { 4 } else { 3 })
        .build();

    #[cfg(feature = "luau")]
    write_stack_limits(artifacts.max_cstack_size(), artifacts.max_host_cstack_size());

    artifacts.print_cargo_metadata();
}

/// Writes the stack limits src/luau/lua.rs binds (`$OUT_DIR/luau_stack_limits.rs`): those the Luau libraries were built
/// with, so the Rust pseudo-indices are always the C ones.
#[cfg(feature = "luau")]
pub fn write_stack_limits(max_cstack_size: usize, max_host_cstack_size: usize) {
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is not set"));
    let limits = format!(
        "// The stack limits the Luau libraries were built with (luau0-src), written by build/find_vendored.rs\n\
         /// Max number of Lua stack slots a C function can use (LUAI_MAXCSTACK)\n\
         pub const LUAI_MAXCSTACK: c_int = {max_cstack_size};\n\
         /// Max number of Lua stack slots the host can reserve with `lua_checkstack` (LUAI_MAXHOSTCSTACK)\n\
         pub const LUAI_MAXHOSTCSTACK: c_int = {max_host_cstack_size};\n"
    );
    std::fs::write(out_dir.join("luau_stack_limits.rs"), limits).expect("cannot write luau_stack_limits.rs");
}

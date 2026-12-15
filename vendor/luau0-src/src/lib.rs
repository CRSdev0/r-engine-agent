use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Luau's own limit on the stack slots a C function can use (luaconf.h's LUAI_MAXCSTACK), the default: what a script's
/// calls reach, as in Roblox (`table.unpack`, `string.byte`, `coroutine.resume` past it raise their errors).
pub const MAX_CSTACK_SIZE: usize = 8000;

/// The stack slots the host can reserve with `lua_hostcheckstack` (LUAI_MAXHOSTCSTACK), the default: mlua keeps every value
/// Rust holds on one thread's stack. The pseudo-indices (`LUA_REGISTRYINDEX` and those after it) lie past it.
pub const MAX_HOST_CSTACK_SIZE: usize = 1_000_000;

/// Represents the configuration for building Luau artifacts.
pub struct Build {
    out_dir: Option<PathBuf>,
    target: Option<String>,
    host: Option<String>,
    // Max number of Lua stack slots that a C function can use
    max_cstack_size: usize,
    // Max number of Lua stack slots that the host can reserve (at least max_cstack_size)
    max_host_cstack_size: usize,
    // Use longjmp instead of C++ exceptions
    use_longjmp: bool,
    // Enable code generator (jit)
    enable_codegen: bool,
    // Vector size, must be 3 (default) or 4
    vector_size: usize,
}

/// Represents the artifacts produced by the build process.
pub struct Artifacts {
    lib_dir: PathBuf,
    libs: Vec<String>,
    cpp_stdlib: Option<String>,
    max_cstack_size: usize,
    max_host_cstack_size: usize,
}

impl Default for Build {
    fn default() -> Self {
        Build {
            out_dir: env::var_os("OUT_DIR").map(PathBuf::from),
            target: env::var("TARGET").ok(),
            host: env::var("HOST").ok(),
            max_cstack_size: MAX_CSTACK_SIZE,
            max_host_cstack_size: MAX_HOST_CSTACK_SIZE,
            use_longjmp: false,
            enable_codegen: false,
            vector_size: 3,
        }
    }
}

impl Build {
    /// Creates a new `Build` instance with default settings.
    pub fn new() -> Build {
        Build::default()
    }

    /// Sets the output directory for the build artifacts.
    ///
    /// Default is the environment variable `OUT_DIR`.
    pub fn out_dir<P: AsRef<Path>>(&mut self, path: P) -> &mut Build {
        self.out_dir = Some(path.as_ref().to_path_buf());
        self
    }

    /// Sets the target architecture for the build.
    ///
    /// Default is the environment variable `TARGET`.
    pub fn target(&mut self, target: &str) -> &mut Build {
        self.target = Some(target.to_string());
        self
    }

    /// Sets the host architecture for the build.
    ///
    /// Default is the environment variable `HOST`.
    pub fn host(&mut self, host: &str) -> &mut Build {
        self.host = Some(host.to_string());
        self
    }

    /// Sets the maximum number of Lua stack slots that a C function can use.
    ///
    /// Default is [`MAX_CSTACK_SIZE`] (8,000, Luau's own).
    pub fn set_max_cstack_size(&mut self, size: usize) -> &mut Build {
        self.max_cstack_size = size;
        self
    }

    /// Sets the maximum number of Lua stack slots that the host can reserve with `lua_hostcheckstack` (raised to the
    /// C functions' limit if below it). The pseudo-indices lie past it.
    ///
    /// Default is [`MAX_HOST_CSTACK_SIZE`] (1,000,000).
    pub fn set_max_host_cstack_size(&mut self, size: usize) -> &mut Build {
        self.max_host_cstack_size = size;
        self
    }

    /// Sets whether to use longjmp instead of C++ exceptions.
    ///
    /// Default is false.
    pub fn use_longjmp(&mut self, r#use: bool) -> &mut Build {
        self.use_longjmp = r#use;
        self
    }

    /// Sets whether to enable the code generator (JIT).
    ///
    /// Default is false.
    pub fn enable_codegen(&mut self, enable: bool) -> &mut Build {
        self.enable_codegen = enable;
        self
    }

    /// Sets the vector size (3 or 4).
    ///
    /// Default is 3.
    pub fn set_vector_size(&mut self, size: usize) -> &mut Build {
        assert!(size == 3 || size == 4, "vector size must be 3 or 4");
        self.vector_size = size;
        self
    }

    /// Builds the Lua artifacts for the specified version.
    pub fn build(&mut self) -> Artifacts {
        let target = &self.target.as_ref().expect("TARGET is not set")[..];
        let host = &self.host.as_ref().expect("HOST is not set")[..];
        let out_dir = self.out_dir.as_ref().expect("OUT_DIR is not set");
        let build_dir = out_dir.join("luau-build");

        let source_base_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let luau_source_dir = source_base_dir.join("luau");
        let common_include_dir = luau_source_dir.join("Common").join("include");
        let vm_source_dir = luau_source_dir.join("VM").join("src");
        let vm_include_dir = luau_source_dir.join("VM").join("include");

        // Cleanup
        if build_dir.exists() {
            fs::remove_dir_all(&build_dir).unwrap();
        }

        // Configure C++
        let mut config = cc::Build::new();
        config
            .warnings(false)
            .cargo_metadata(false)
            .std("c++17")
            .cpp(true);

        // Extra compiler flags and include directories for the vendored C++.
        //
        // `LUAU_CXXFLAGS` is split on whitespace and appended to the compiler
        // command; `LUAU_INCLUDE_DIRS` uses the platform path separator. Both
        // are declared with `rerun-if-env-changed`, so changing either forces a
        // rebuild instead of silently reusing an artifact built with the old
        // settings.
        println!("cargo:rerun-if-env-changed=LUAU_CXXFLAGS");
        println!("cargo:rerun-if-env-changed=LUAU_INCLUDE_DIRS");
        if let Ok(flags) = env::var("LUAU_CXXFLAGS") {
            for flag in flags.split_whitespace() {
                config.flag(flag);
            }
        }
        if let Ok(dirs) = env::var("LUAU_INCLUDE_DIRS") {
            for dir in env::split_paths(&dirs) {
                config.include(dir);
            }
        }

        if target.ends_with("emscripten") {
            // cc-rs unconditionally adds `-fno-exceptions` for wasm32.
            // We need to re-enable exceptions and switch to the
            // wasm-native EH ABI that Rust's emscripten target uses.
            config.flag_if_supported("-fexceptions");
            config.flag_if_supported("-fwasm-exceptions");
        }

        // Common defines
        let max_host_cstack_size = self.max_host_cstack_size.max(self.max_cstack_size);
        config.define("LUAI_MAXCSTACK", &*self.max_cstack_size.to_string());
        config.define("LUAI_MAXHOSTCSTACK", &*max_host_cstack_size.to_string());
        config.define("LUA_VECTOR_SIZE", &*self.vector_size.to_string());
        config.define("LUA_API", "extern \"C\"");

        if self.use_longjmp {
            config.define("LUA_USE_LONGJMP", "1");
        }

        if cfg!(debug_assertions) {
            config.define("LUAU_ENABLE_ASSERT", None);
        } else {
            // this flag allows compiler to lower sqrt() into a single CPU instruction
            config.flag_if_supported("-fno-math-errno");
            if target.contains("msvc") {
                config.flag_if_supported("/Ob3");
                config.flag_if_supported("/Gw");
            }
        }

        config.include(&common_include_dir);

        let ast_lib_name = "luauast";
        let ast_source_dir = luau_source_dir.join("Ast").join("src");
        let ast_include_dir = luau_source_dir.join("Ast").join("include");

        let codegen_lib_name = "luaucodegen";
        let codegen_source_dir = luau_source_dir.join("CodeGen").join("src");
        let codegen_include_dir = luau_source_dir.join("CodeGen").join("include");

        let common_lib_name = "luaucommon";
        let common_source_dir = luau_source_dir.join("Common").join("src");

        let bytecode_lib_name = "luaubytecode";
        let bytecode_source_dir = luau_source_dir.join("Bytecode").join("src");
        let bytecode_include_dir = luau_source_dir.join("Bytecode").join("include");

        let inliner_lib_name = "luauinliner";
        let inliner_source_dir = luau_source_dir.join("Inliner").join("src");
        let inliner_include_dir = luau_source_dir.join("Inliner").join("include");

        let compiler_lib_name = "luaucompiler";
        let compiler_source_dir = luau_source_dir.join("Compiler").join("src");
        let compiler_include_dir = luau_source_dir.join("Compiler").join("include");

        let config_lib_name = "luauconfig";
        let config_source_dir = luau_source_dir.join("Config").join("src");
        let config_include_dir = luau_source_dir.join("Config").join("include");

        let custom_lib_name = "luaucustom";
        let custom_source_dir = luau_source_dir.join("Custom").join("src");

        let require_lib_name = "luaurequire";
        let require_source_dir = luau_source_dir.join("Require").join("src");
        let require_include_dir = luau_source_dir.join("Require").join("include");

        let vm_lib_name = "luauvm";

        // Configure every Luau static library into its own output subfolder and compile them
        // concurrently so heavy translation units across libraries overlap instead of hitting
        // nine serial barriers. cc shares one process-wide Cargo jobserver across all threads.
        let mut jobs: Vec<(&str, cc::Build)> = Vec::with_capacity(10);

        if self.enable_codegen {
            if target.ends_with("emscripten") {
                panic!("codegen (jit) is not supported on emscripten");
            }
            let mut b = config.clone();
            b.include(&codegen_include_dir)
                .include(&vm_include_dir)
                .include(&vm_source_dir)
                .define("LUACODEGEN_API", "extern \"C\"")
                .add_files_by_ext_sorted(&codegen_source_dir, "cpp");
            jobs.push((codegen_lib_name, b));
        }

        {
            let mut b = config.clone();
            b.include(&vm_include_dir)
                .add_files_by_ext_sorted(&vm_source_dir, "cpp");
            jobs.push((vm_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&compiler_include_dir)
                .include(&bytecode_include_dir)
                .include(&ast_include_dir)
                .define("LUACODE_API", "extern \"C\"")
                .add_files_by_ext_sorted(&compiler_source_dir, "cpp");
            jobs.push((compiler_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&ast_include_dir)
                .add_files_by_ext_sorted(&ast_source_dir, "cpp");
            jobs.push((ast_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&inliner_include_dir)
                .include(&bytecode_include_dir)
                .include(&bytecode_source_dir)
                .include(&vm_include_dir)
                .include(&vm_source_dir)
                .define("LUAJITINLINER_API", "extern \"C\"")
                .add_files_by_ext_sorted(&inliner_source_dir, "cpp");
            jobs.push((inliner_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&require_include_dir)
                .include(&ast_include_dir)
                .include(&config_include_dir)
                .include(&vm_include_dir)
                .add_files_by_ext_sorted(&require_source_dir, "cpp");
            jobs.push((require_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.add_files_by_ext_sorted(&common_source_dir, "cpp");
            jobs.push((common_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&bytecode_include_dir)
                .add_files_by_ext_sorted(&bytecode_source_dir, "cpp");
            jobs.push((bytecode_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&config_include_dir)
                .include(&ast_include_dir)
                .include(&compiler_include_dir)
                .include(&vm_include_dir)
                .add_files_by_ext_sorted(&config_source_dir, "cpp");
            jobs.push((config_lib_name, b));
        }
        {
            let mut b = config.clone();
            b.include(&vm_include_dir)
                .include(&vm_source_dir)
                .add_files_by_ext_sorted(&custom_source_dir, "cpp");
            jobs.push((custom_lib_name, b));
        }

        fs::create_dir_all(&build_dir).unwrap();
        let compiled_names: Vec<&str> = jobs.iter().map(|(name, _)| *name).collect();
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(jobs.len());
            for (name, mut builder) in jobs {
                let lib_dir = build_dir.join(name);
                fs::create_dir_all(&lib_dir).unwrap();
                builder.out_dir(&lib_dir);
                handles.push(scope.spawn(move || {
                    builder.compile(name);
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });

        for name in compiled_names {
            let lib_dir = build_dir.join(name);
            for archive in [format!("lib{name}.a"), format!("{name}.lib")] {
                let src = lib_dir.join(&archive);
                if src.exists() {
                    fs::rename(&src, build_dir.join(&archive)).unwrap();
                }
            }
        }

        let mut artifacts = Artifacts {
            lib_dir: build_dir,
            libs: vec![
                inliner_lib_name.to_string(),
                vm_lib_name.to_string(),
                bytecode_lib_name.to_string(),
                compiler_lib_name.to_string(),
                ast_lib_name.to_string(),
                common_lib_name.to_string(),
                config_lib_name.to_string(),
                custom_lib_name.to_string(),
                require_lib_name.to_string(),
            ],
            cpp_stdlib: Self::get_cpp_link_stdlib(target, host),
            max_cstack_size: self.max_cstack_size,
            max_host_cstack_size,
        };

        if self.enable_codegen {
            artifacts.libs.push(codegen_lib_name.to_string());
        }

        artifacts
    }

    /// Returns the C++ standard library:
    /// 1) Uses `CXXSTDLIB` environment variable if set
    /// 2) The default `c++` for OS X and BSDs
    /// 3) `c++_shared` for Android
    /// 4) `None` for MSVC
    /// 5) `stdc++` for anything else.
    ///
    /// Inspired by the `cc` crate.
    fn get_cpp_link_stdlib(target: &str, host: &str) -> Option<String> {
        // Try to get value from the `CXXSTDLIB` env variable
        let kind = if host == target { "HOST" } else { "TARGET" };
        let res = env::var(format!("CXXSTDLIB_{target}"))
            .or_else(|_| env::var(format!("CXXSTDLIB_{}", target.replace('-', "_"))))
            .or_else(|_| env::var(format!("{kind}_CXXSTDLIB")))
            .or_else(|_| env::var("CXXSTDLIB"))
            .ok();
        if res.is_some() {
            return res;
        }

        if target.contains("msvc") {
            None
        } else if target.contains("apple") | target.contains("freebsd") | target.contains("openbsd")
        {
            Some("c++".to_string())
        } else if target.contains("android") {
            Some("c++_shared".to_string())
        } else {
            Some("stdc++".to_string())
        }
    }
}

impl Artifacts {
    pub fn lib_dir(&self) -> &Path {
        &self.lib_dir
    }

    pub fn libs(&self) -> &[String] {
        &self.libs
    }

    /// The stack slots a C function can use, as the libraries were built (LUAI_MAXCSTACK).
    pub fn max_cstack_size(&self) -> usize {
        self.max_cstack_size
    }

    /// The stack slots the host can reserve, as the libraries were built (LUAI_MAXHOSTCSTACK); the pseudo-indices start
    /// 2,000 past it.
    pub fn max_host_cstack_size(&self) -> usize {
        self.max_host_cstack_size
    }

    pub fn print_cargo_metadata(&self) {
        println!("cargo:rustc-link-search=native={}", self.lib_dir.display());
        for lib in &self.libs {
            println!("cargo:rustc-link-lib=static={lib}");
        }
        if let Some(ref cpp_stdlib) = self.cpp_stdlib {
            println!("cargo:rustc-link-lib={cpp_stdlib}");
        }
        if let Some(version) = self.version() {
            println!("cargo:rustc-env=LUAU_VERSION={version}");
        }
    }

    pub fn version(&self) -> Option<String> {
        let pkg_version = env!("CARGO_PKG_VERSION");
        let (_, luau_version) = pkg_version.split_once("+luau")?;
        Some(format!("0.{luau_version}"))
    }
}

trait AddFilesByExt {
    fn add_files_by_ext_sorted(&mut self, dir: &Path, ext: &str) -> &mut Self;
}

impl AddFilesByExt for cc::Build {
    // It's important to keep the order of the files to get consistent builds between machines
    // if the order is not always the same, the final binary produces a different SHA256 which
    // might cause issues if one needs to verify which binary is being executed
    fn add_files_by_ext_sorted(&mut self, dir: &Path, ext: &str) -> &mut Self {
        let mut sources: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension() == Some(ext.as_ref()))
            .map(|e| e.path())
            .collect();

        // Sort largest files first (tie-broken by path for determinism) so heavy translation
        // units like lvmexecute.cpp, Compiler.cpp, and Parser.cpp start immediately instead of
        // forming a serial tail at the end of a parallel build.
        sources.sort_by(|a, b| {
            let len = |p: &PathBuf| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            len(b).cmp(&len(a)).then_with(|| a.cmp(b))
        });

        for source in sources {
            self.file(source);
        }

        self
    }
}

//! The digest of what decides a converted bundle (project/plan.rs, `<bundle>.plan` beside the bundle
//! files): the conversion and its file format, the reflection it resolves names and classes with,
//! the compiled-in dump and the decoders' versions. A plan file written by another build is used
//! when the digest is the same (a rebuild that touched none of these keeps every plan), and
//! converted again when it is not. Line endings are left out, so checkouts that differ only there
//! agree.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// The files and directories (every file below) a conversion depends on.
/// (src/world/frame.rs and lune-roblox's float32 module store a received part's or joint's rotation: project/received.rs)
const INPUTS: &[&str] = &[
    "build.rs",
    "Cargo.lock",
    "data",
    "src/lib.rs",
    "src/reflection.rs",
    "src/value.rs",
    "src/project.rs",
    "src/project",
    "src/world/frame.rs",
    "vendor/lune-roblox/src/datatypes/types/mod.rs",
];

fn files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(path).map(|read| read.flatten().map(|entry| entry.path()).collect()).unwrap_or_default();
        entries.sort();
        for entry in entries {
            files(&entry, out);
        }
    } else if path.is_file() {
        out.push(path.to_path_buf());
    }
}

/// FNV-1a, 64 bits, from `basis`.
fn fnv(basis: u64, bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(basis, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

fn write_if_changed(path: &Path, content: &str) {
    if fs::read_to_string(path).ok().as_deref() != Some(content) {
        fs::write(path, content).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    }
}

/// Stable 256-bit-style hex digest of the pinned Luau compiler, patches, and bytecode loader so any
/// compiler or patch change deterministically invalidates cached bytecode (including kind-5 engine chunks).
fn emit_luau_identity(root: &Path, out_dir: &Path) {
    const LUAU_INPUTS: &[&str] = &[
        "patches/luau",
        "vendor/luau0-src/luau/Compiler",
        "vendor/luau0-src/luau/Common",
        "vendor/luau0-src/luau/VM/src/lvmload.cpp",
    ];
    let mut list = Vec::new();
    for input in LUAU_INPUTS {
        let path = root.join(input);
        println!("cargo:rerun-if-changed={input}");
        files(&path, &mut list);
    }
    list.sort();
    let mut material = Vec::new();
    for file in &list {
        let relative = file.strip_prefix(root).unwrap_or(file).to_string_lossy().replace('\\', "/");
        let bytes = fs::read(file).unwrap_or_default();
        material.extend_from_slice(relative.as_bytes());
        material.push(0);
        material.extend(bytes.iter().copied().filter(|&byte| byte != b'\r'));
        material.push(0);
    }
    let low = fnv(0xcbf2_9ce4_8422_2325, material.iter().copied());
    let high = fnv(0x6c62_272e_07bb_0142, material.iter().copied().rev());
    write_if_changed(&out_dir.join("luau_identity.rs"), &format!("\"{high:016x}{low:016x}\"\n"));
}

/// The digest of what decides an animation file's decoded clip (src/animation/source.rs keeps each in the module store by
/// it): the model decoding the conversion digest covers (`conversion`, its material) and the animation code that reads the
/// clip out of the decoded model, so a build that changes either decodes every file again.
fn emit_clip_identity(root: &Path, out_dir: &Path, conversion: &[u8]) {
    const CLIP_INPUTS: &[&str] = &["src/animation"];
    let mut list = Vec::new();
    for input in CLIP_INPUTS {
        println!("cargo:rerun-if-changed={input}");
        files(&root.join(input), &mut list);
    }
    let mut material = conversion.to_vec();
    for file in &list {
        let relative = file.strip_prefix(root).unwrap_or(file).to_string_lossy().replace('\\', "/");
        let bytes = fs::read(file).unwrap_or_default();
        material.extend_from_slice(relative.as_bytes());
        material.push(0);
        material.extend(bytes.iter().copied().filter(|&byte| byte != b'\r'));
        material.push(0);
    }
    let low = fnv(0xcbf2_9ce4_8422_2325, material.iter().copied());
    let high = fnv(0x6c62_272e_07bb_0142, material.iter().copied().rev());
    write_if_changed(&out_dir.join("clip_identity.rs"), &format!("\"{high:016x}{low:016x}\"\n"));
}

/// Compiles `src/cpp_heap.cpp` on x86-64 Windows MSVC for the `r-engine` CLI binary (when `dhat-heap` is off). Its object
/// is linked into the `r-engine` binary alone (and that binary's own tests), never into the library: a host that links the
/// crate keeps its own allocator, and the crate's other test targets link no mimalloc for the object to call.
/// `src/main.rs` declares the object's functions under the same condition (`windows`, `target_env = "msvc"`,
/// `target_arch = "x86_64"`): on any other target, ARM64 Windows among them, neither side refers to the object.
fn build_cpp_heap(root: &Path, out_dir: &Path) {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let cli = std::env::var_os("CARGO_FEATURE_CLI").is_some();
    let dhat = std::env::var_os("CARGO_FEATURE_DHAT_HEAP").is_some();
    println!("cargo:rerun-if-changed=src/cpp_heap.cpp");
    if target_os == "windows" && target_env == "msvc" && target_arch == "x86_64" && cli && !dhat {
        let src = root.join("src/cpp_heap.cpp");
        let bytes = fs::read(&src).unwrap_or_default();
        let mut material = Vec::with_capacity(bytes.len() + 256);
        material.extend(bytes.iter().copied().filter(|&b| b != b'\r'));
        let mut env_vars: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| {
                matches!(k.as_str(), "TARGET" | "HOST" | "PROFILE" | "OPT_LEVEL" | "RUSTFLAGS" | "CARGO_ENCODED_RUSTFLAGS")
                    || k.starts_with("CXX")
                    || k.starts_with("CC")
                    || k.starts_with("CFLAGS")
                    || k.starts_with("CRATE_CC")
            })
            .collect();
        env_vars.sort();
        for (key, val) in env_vars {
            material.push(0);
            material.extend_from_slice(key.as_bytes());
            material.push(b'=');
            material.extend_from_slice(val.as_bytes());
        }
        let low = fnv(0xcbf2_9ce4_8422_2325, material.iter().copied());
        let high = fnv(0x6c62_272e_07bb_0142, material.iter().copied().rev());
        let fp = format!("{high:016x}{low:016x}");
        let fp_file = out_dir.join("cpp_heap.fingerprint");
        let objs_file = out_dir.join("cpp_heap.objs");
        if fs::read_to_string(&fp_file).ok().as_deref().map(str::trim) == Some(fp.as_str())
            && let Ok(listed) = fs::read_to_string(&objs_file)
        {
            let cached: Vec<PathBuf> = listed
                .lines()
                .filter(|line| !line.is_empty())
                .map(|rel| out_dir.join(rel))
                .collect();
            if !cached.is_empty() && cached.iter().all(|p| p.is_file()) {
                for object in cached {
                    println!("cargo:rustc-link-arg-bin=r-engine={}", object.display());
                }
                return;
            }
        }

        let mut build = cc::Build::new();
        build
            .cpp(true)
            .file(&src)
            .flag("/std:c++17")
            .flag("/EHsc")
            .opt_level(2)
            .warnings(true)
            .cargo_metadata(false);
        let objects = build.compile_intermediates();
        let mut rels = Vec::with_capacity(objects.len());
        for object in &objects {
            println!("cargo:rustc-link-arg-bin=r-engine={}", object.display());
            if let Ok(rel) = object.strip_prefix(out_dir) {
                rels.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
        if rels.len() == objects.len() && !rels.is_empty() {
            let _ = fs::write(&objs_file, rels.join("\n"));
            let _ = fs::write(&fp_file, format!("{fp}\n"));
        }
    }
}

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut list = Vec::new();
    for input in INPUTS {
        let path = root.join(input);
        // relative to the crate dir, so a build tree cloned to another folder keeps cargo's rerun list matching
        println!("cargo:rerun-if-changed={input}");
        files(&path, &mut list);
    }
    let mut material = Vec::new();
    for file in &list {
        let relative = file.strip_prefix(&root).unwrap_or(file).to_string_lossy().replace('\\', "/");
        let bytes = fs::read(file).unwrap_or_default();
        material.extend_from_slice(relative.as_bytes());
        material.push(0);
        material.extend(bytes.iter().copied().filter(|&byte| byte != b'\r'));
        material.push(0);
    }
    let low = fnv(0xcbf2_9ce4_8422_2325, material.iter().copied());
    let high = fnv(0x6c62_272e_07bb_0142, material.iter().copied().rev());
    // Written to OUT_DIR instead of cargo:rustc-env so editing a watched source file does not
    // change the crate-wide env fingerprint and invalidate rustc's incremental cache for modules
    // that do not read the digest.
    write_if_changed(&out_dir.join("conversion_digest.rs"), &format!("\"{high:016x}{low:016x}\"\n"));
    emit_clip_identity(&root, &out_dir, &material);
    emit_luau_identity(&root, &out_dir);
    build_cpp_heap(&root, &out_dir);
    build_vm_assert(&root);
}

/// Compiles `src/vm_assert.cpp`, which hands Luau's assertion hook to the engine (src/vm_assert.rs), into the library: every
/// build and every host has it.
fn build_vm_assert(root: &Path) {
    println!("cargo:rerun-if-changed=src/vm_assert.cpp");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file(root.join("src/vm_assert.cpp"))
        .include(root.join("vendor/luau0-src/luau/Common/include"))
        .warnings(true)
        .compile("r_engine_vm_assert");
}

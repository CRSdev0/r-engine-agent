# Building and releases

How to install and verify prebuilt `r-engine` binaries, build from source, configure Cargo features and mimalloc, and update the vendored Luau VM.

## Release binaries

[GitHub Releases](https://github.com/CRSdev0/r-engine-agent/releases) ship one flat zip per platform. Extract `r-engine.exe` (Windows) or `r-engine` (Linux/macOS) onto your `PATH`.

The rolling [canary](https://github.com/CRSdev0/r-engine-agent/releases/tag/canary) prerelease publishes `r-engine-canary-<os>-<arch>.zip` (Linux `x86_64`, Windows `x86_64`, macOS `arm64`) with stable download URLs and `SHA256SUMS`. It is the recommended install for agents and ephemeral containers: no Rust, Cargo or C++ toolchain is needed. Canary builds are builds of `main`, not versioned releases, and may break; every platform is built and smoke-tested before publishing.

### Platforms

| Platform | GitHub runner |
|---|---|
| Windows `x86_64` | `windows-latest` |
| Linux `x86_64` | `ubuntu-22.04` (chosen for a low glibc baseline) |
| macOS `arm64` | `macos-15` |

Maintainers develop and test on Windows. CI builds and smoke-tests every archive on a clean runner (`--version`, offline harness, recording, and `r-engine serve` with redirected caches and filesystem write checks) and publishes a release only when all three platforms pass.

### Runtime requirements and supported commands

- **Zero runtime dependencies for offline runs:** The patched Luau VM, Studio API reflection dump, rbx-dom's reflection database, and stubs are compiled in. An rbx-dom database that other tools keep on the machine (`.rbxreflection/database.msgpack` in the local data folder, or the file `RBX_DATABASE` names) is never read. Offline harnesses and recordings need no Rust, C++, Roblox Studio, GPU, or network. (Rendering a recording requires `r-object`; optional manifest bundles require a `R_ENGINE_ASSET_WORKER` that implements the protocol in [engine.md](engine.md#asset-bundles-srcprojectmodel_assetsrs-feature-bundles), plus `R_ENGINE_ASSET_WORKER_ARGS` with absolute paths if the worker takes a subcommand or file arguments, since standalone workers run in `<state dir>`; Windows hardware counters require the separate `r-engine-hw-counters` service.)
- **Included CLI commands:** `run`, `record`, `serve`, `--profile`, `profile report`, `profile diff`, and `profile try`.
- **Source-build-only commands:** `profile view` and `profile render` require the separate `r-engine-profile-view` binary from a workspace source build (release archives contain only one executable so tool managers like Rokit can install cleanly). Repository examples and `tools/` scripts also require a checkout.

### State paths and standalone behavior

Installed release binaries run strictly in standalone mode and never implicitly load `.env`, checkout snapshots, or local place content:

- **Default cache directory:**
  - Windows: `%LOCALAPPDATA%\r-engine`
  - Linux: `$XDG_CACHE_HOME/r-engine` (relative values ignored), else `~/.cache/r-engine`
  - macOS: `~/Library/Caches/r-engine`
- **Overrides:** Set `R_INTERFACE_STATE_DIR` (or legacy `R_INTERFACE_CACHE_DIR`) to relocate caches; `r-engine serve --state-dir <dir>` overrides for that service and its workers.
- **Project & `--repo`:** The project resolves from `--project`, else the parent of the first `--roots` entry, else the current directory. In standalone mode, `--repo <dir>` supplies input data only (never placing caches in `<repo>/.cache` or adding implicit mounts). Relative `PATH`/`NODE_PATH` entries and known paths resolve in the client; other relative env values resolve against the worker's state directory. On Windows, a bare `R_ENGINE_ASSET_WORKER` name is also searched next to the `r-engine` executable.
- **Service isolation:** Standalone services inherit their launcher's standalone mode and state directory and key on the full worker environment.
- **Cache lookup & output paths:** `--version` and `--help` work without a cache folder. Commands that need state validate the cache before writing anything (asking for `R_INTERFACE_STATE_DIR` if unavailable). Unnamed profile, boundary, and what-if outputs write under `<state dir>` (default `<state dir>/r-engine-profile` for `profile diff` and `profile report`) and print their paths; explicit `--out` paths are used verbatim.
- **Checkout builds vs. embedded hosts:** An `r-engine` binary compiled inside a checkout checks the unresolved launch path before the resolved executable path (so a symlinked or junctioned `target` directory keeps checkout mode directly and across `r-engine serve --source`), detects the nearest ancestor containing `Cargo.lock` + `Cargo.toml` for `r-engine`, and uses `<checkout>/.cache` (ignoring unrelated ancestor Cargo workspaces). Library hosts embedding the crate keep the standard `<repo>/.cache` default.

### How releases are built

`.github/workflows/release.yml` builds using Rust `1.90.0`, `node tools/vendor.mjs --check`, default features, and `cargo build --release --locked --bin r-engine --target <triple>` (`CARGO_PROFILE_RELEASE_INCREMENTAL=false`, `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=8`). Non-release dry runs on `main` (canaries) reuse a main-only dependency and `sccache` build cache keyed by runner image and compilers (pruning `r-engine`'s own crate before saving); version-bump release commits, `v*` tag fallback builds, `vars.RELEASE_BUILD_CACHE=off`, and manual `clean-build=true` runs start clean with no build cache.

Windows sets two build flags:
- `RUSTFLAGS="-C target-feature=+crt-static"` — statically links the C/C++ runtime so no VC++ redistributable is required.
- `CXXFLAGS_x86_64_pc_windows_msvc="-DMI_WIN_INIT_USE_FLS=1"` — makes `mimalloc` v2 initialize via FLS rather than an early TLS hook that runs before static CRT initialization (use `-D`, not `/D`, so Git Bash does not rewrite it as a path).

Windows verifies `--version` immediately after compiling. Pushes to the main branch that touch shipping paths (`src/**`, `vendor/**`, `data/**`, manifests, patches, release scripts) and manual runs perform dry runs that upload artifacts; tag pushes publish the zips of the passing dry run on the main branch (or build and test from scratch if none exist). Scheduled runs sweep `main` every 2 hours (skipping in seconds when nothing that ships changed since the newest passing run), and the `canary` tag publishes the latest passing zips.

### Verifying a release

Verify archive checksums against `SHA256SUMS` (`sha256sum -c SHA256SUMS` or `Get-FileHash <zip> -Algorithm SHA256`), then check GitHub build provenance:

```sh
gh attestation verify <zip> -R CRSdev0/r-engine-agent
```

Each archive includes GPL-3.0-or-later license terms, notices, crate license texts, and `SOURCE.md` linking the exact commit, pinned crates, vendored native sources, and rebuild commands (see `tools/release/README.md`).

## Requirements

- **Rust 1.90+** (edition 2024; the release workflow pins **1.90.0**, which is the tested toolchain for source builds).
- **C++ toolchain** for compiling the Luau VM (Visual Studio MSVC Build Tools on Windows; `.cargo/config.toml` links Windows via `rust-lld`).
- **Container/source-build note:** prefer the prebuilt canary above. If compiling from source in an ephemeral container, use Rust 1.90.0 and keep `.cargo/config.toml`'s `[cache] auto-clean-frequency = "never"` (it stops Cargo 1.88+ from deleting extracted crates with 2006 mtimes on `noatime` mounts mid-build; `CARGO_CACHE_AUTO_CLEAN_FREQUENCY=never` has the same effect).
- **Git** (for the `r-object-mesh` dependency pulled from `r-object` under the `meshes` feature).
- **Node.js 20+** (only needed for `tools/vendor.mjs`, parity scripts, and release/standalone smoke tests).

## Building from source

```sh
cargo build --release        # Builds target/release/r-engine(.exe)
cargo test --release         # Runs engine, VM, and process-guard tests
cargo test --profile iter <name>  # Quicker test iteration: release semantics, own crates at opt-level 1
```

The patched Luau VM (`vendor/luau0-src`), `vendor/mlua-sys`, and Lune's Roblox datatypes (`vendor/lune-roblox`, `vendor/lune-utils`) are vendored in-tree from pinned upstream archives plus `patches/`. Never edit `vendor/` directly; edit `patches/` and run `node tools/vendor.mjs` (verify with `node tools/vendor.mjs --check`). The archives are downloaded into `.cache/vendor/` and checked against their SHA-256; a download that fails on the network or with HTTP 5xx or 429 is tried again after 2, 4 and 8 s, while any other HTTP error and a checksum mismatch fail at once.

**Release profile & Cargo features:**
- `--release` uses `rust-lld` and Cargo's default ThinLTO across crate codegen units (`lto = false`) for cross-module inlining (~7 s vs. ~12 s incremental rebuilds, 5–25% faster property access; identical floating-point results).
- Default features: `jit` (Luau native codegen), `bundles` (asset-worker bundle loading), `meshes` (`EditableMesh` via `r-object-mesh`), and `cli` (`r-engine` binary). WebAssembly targets disable `jit` and `bundles`.
- Optional `dhat-heap` feature: writes `dhat-heap.json` on exit (`cargo build --release --features dhat-heap --target-dir target-dhat`).
- **Allocator:** Uses `mimalloc` v2 (commits segments page by page unless `MIMALLOC_EAGER_COMMIT=1`, and returns pages to the OS after each run). Warm-service shared state (bundles, bytecode, Studio hierarchy) allocates on a dedicated long-lived heap (`src/alloc.rs`, `alloc::long_lived`) so per-run arenas free cleanly. The library calls mimalloc only through the controls the binary installs (`alloc::Controls`: the service's idle collection and purge delay), so a program that embeds the crate links it with any allocator.

## Updating Luau

The embedded VM tracks upstream [Luau](https://github.com/luau-lang/luau) pinned in `patches/luau/upstream.json` (source archive SHA-256 + `luau0-src` build crate) plus ordered topic patches under `patches/luau/`. Each patch starts with a header explaining why it exists; backports include `# Upstream: 0.NNN` so bumps to that release drop them automatically.

```sh
node tools/vendor.mjs try latest        # Dry-run patch series against newest upstream Luau
node tools/vendor.mjs bump client       # Rebase series onto live Roblox client release (or latest / tag / commit)
node tools/vendor.mjs bump --continue   # Resume after resolving conflicts in .cache/vendor/bump (or --abort)
node tools/vendor.mjs edit              # Edit a mid-series topic in .cache/vendor/edit; finish with edit --finish
```

Useful `bump` flags: `--crate <version>` (switch `luau0-src` crate version if upstream file layout changed) and `--verify` (build, test, and run parity probes afterward).

**Post-bump checklist** (clean rebases don't guarantee that new upstream code paths are covered by topic hooks):
1. Audit upstream diffs touching any file patched by a topic (new call opcodes, allocations, table lookups, or free paths often need corresponding counters/hooks; every new non-opcode `lua_WorkCounters` write must set its bit in `global_State::workdirty`, `27-profile-dirty-mask`; a new entry into the interpreter or a new place that catches errors needs the float mode's set and restore, `19-float-mode`).
2. If Luau's C API or type tags changed (e.g., Luau 0.747 removing the integer type tag), update `mlua` and `mlua-sys` pins in `Cargo.toml` / `tools/vendor.mjs` (or temporarily bridge with `patches/mlua-sys.patch`). Keep the stack limits: the VM is built with Luau's own `LUAI_MAXCSTACK` (8,000) and a larger `LUAI_MAXHOSTCSTACK` for the host, both numbers come from `luau0-src` alone, and `mlua-sys` binds the ones the VM was built with (its pseudo-indices and `lua_checkstack`, which is `lua_hostcheckstack`).
3. Refresh live Roblox client Luau FFlags (`data/luau-flags.json`) and re-vendor: `node tools/luau-flags.mjs`.
4. Verify build, tests, and vendor integrity: `cargo build --release && cargo test --release && node tools/vendor.mjs --check`.
5. Run differential parity probes: `node tools/parity/run.mjs --diff`.
6. Check work-clock calibration in `tools/cost-parity/` and refit shifted prices without overfitting held-out rows.
7. Update downstream pins (`r-engine`, `luau0-src`, `mlua-sys`) in dependent crates (`r-interface`) and run their checks.
8. Update version entries in `THIRD_PARTY_NOTICES.md`.

A daily GitHub Actions workflow (`.github/workflows/luau-upstream.yml` → `node tools/luau-release.mjs`) tracks upstream Luau and live Roblox client releases and keeps one open tracking issue with conflict diagnostics and this checklist (test locally with `node tools/luau-release.mjs --dry-run`).

# Renamed: roblox-engine-emulator (ree) is now r-engine

On 2026-12-11 the three projects took new names: roblox-engine-emulator (`ree`) is **r-engine**, roblox-object-renderer
(`ror`) is **r-object** and roblox-ui-renderer (`rur`) is **r-interface**. Nothing reads the old names any more, with no
fallback: update scripts, environment variables, paths and pins. Every old name and its new one:

## Repository, site and install

| Old | New |
|---|---|
| github.com/Anime-Vanguards/roblox-engine-emulator | github.com/Anime-Vanguards/r-engine (GitHub redirects the old address) |
| the parity page, the repository's GitHub Pages site at `…github.io/roblox-engine-emulator/` | `…github.io/r-engine/` (the old page address does not redirect) |
| Rokit `ree = "…/roblox-engine-emulator@<version>"` | `r-engine = "…/r-engine@<version>"` (README.md, "Quick start") |
| `gh attestation verify <zip> -R …/roblox-engine-emulator` | `-R …/r-engine` (docs/building.md, "Release binaries") |

## Crates, binaries and release assets

| Old | New |
|---|---|
| package `roblox-engine-emulator`, library `roblox_engine_emulator` | package `r-engine`, library `r_engine` |
| binary `ree` (`ree.exe`) | binary `r-engine` (`r-engine.exe`) |
| `ree-profile-view` (library `ree_profile_view`) | `r-engine-profile-view` (library `r_engine_profile_view`) |
| `ree-test-host`, `ree-test-planted` | `r-engine-test-host`, `r-engine-test-planted` |
| `ree-hw-counters` | `r-engine-hw-counters` |
| dependency keys `ror-mesh`, `ror-archive` | `r-object-mesh`, `r-object-archive` (library paths `r_object_mesh`, `r_object_archive`) |
| `ree-<version>-<os>-<arch>.zip` | `r-engine-<version>-<os>-<arch>.zip` |
| canary `ree-canary-<os>-<arch>.zip` | `r-engine-canary-<os>-<arch>.zip` |
| a host's `CARGO_BIN_EXE_ree` | `CARGO_BIN_EXE_r-engine` |

## Environment variables

Every variable takes the new prefix: `REE_` becomes `R_ENGINE_`, `RUR_` becomes `R_INTERFACE_` and `ROR_` becomes
`R_OBJECT_` (`REE_HOST_CALL` is `R_ENGINE_HOST_CALL`, `RUR_STATE_DIR` is `R_INTERFACE_STATE_DIR`). One name changes beyond
the prefix: `RUR_NATIVE_ENGINE` is `R_INTERFACE_BIN`.

## Command-line flags of the tools

| Old | New |
|---|---|
| `--ree <exe>` (tools/physics, tools/parity, tools/resources, tools/cost-parity) | `--r-engine <exe>` |
| `--ree-only` (tools/physics/run.mjs perf) | `--r-engine-only` |
| `--rur <checkout>` (tools/parity/run.mjs) and a probe's `-- parity: rur-time=<s>` | `--r-interface <checkout>`, `-- parity: r-interface-time=<s>` |
| `tools/cost-parity/parity.py ree` and its output `ree.json` | `parity.py r-engine`, `r-engine.json` |
| `tools/hw-counters/attribution.ps1 -Ree <exe>` | `-REngine <exe>` |

## What scripts and other programs see

| Old | New |
|---|---|
| chunk names `rur.prelude`, `rur.record`, `rur.services`, ... in tracebacks and errors | `r-interface.prelude`, `r-interface.record`, `r-interface.services`, ... |
| chunk names `ree.readsource`, `ree.sharedtable`, ... | `r-engine.readsource`, `r-engine.sharedtable`, ... |
| the harness folder `ReplicatedStorage.RURFixtures` | `ReplicatedStorage.RInterfaceFixtures` |
| `__rurMouse`, `__rur_sorted`, `__rur_order`, `__rur_scope`, `__rur_next_order` | `__rInterfaceMouse`, `__r_interface_sorted`, `__r_interface_order`, `__r_interface_scope`, `__r_interface_next_order` |
| `r-engine serve` headers `X-REE: 1`, `X-REE-Token` | `X-R-Engine: 1`, `X-R-Engine-Token` |
| user agents `ree-vendor`, `ree-luau-release`, `ree-luau-flags`, `ree-unicode-normalization` | `r-engine-vendor`, `r-engine-luau-release`, `r-engine-luau-flags`, `r-engine-unicode-normalization` |

## Files, folders and formats

| Old | New |
|---|---|
| per-user cache `%LOCALAPPDATA%\ree`, `~/Library/Caches/ree`, `$XDG_CACHE_HOME/ree`, `~/.cache/ree` | the same folders named `r-engine` (the old one is no longer read: delete it, or move it to keep its caches) |
| a project's `rur.json` | `r-interface.json` |
| boot packs `*.rurboot` (`boot.rurboot`) | `*.r-interface-boot` (a new format version: an older pack is refused and the loose files load) |
| the counter service `ree-hw-counters`: its Windows service, Program Files folder, pipes `\\.\pipe\ree-hw-counters` and `-console`, build folder `%LOCALAPPDATA%\ree-hw-counters-build`, custom counters `ReeL2Misses`, `ReeLlcMisses`, `ReeLoadStallCycles` | `r-engine-hw-counters`, `\\.\pipe\r-engine-hw-counters`, `%LOCALAPPDATA%\r-engine-hw-counters-build`, `REngineL2Misses`, `REngineLlcMisses`, `REngineLoadStallCycles`: run `tools/hw-counters/setup.ps1` again |
| physics tool caches `~/.cache/ree-sim-captures`, `ree-physics-scores`, `ree-physics-pack` | `~/.cache/r-engine-sim-captures`, `r-engine-physics-scores`, `r-engine-physics-pack` |
| physics boards (`scoreboard.json`): keys `ree`, `reeMs`, `reeRange`, `reeIntervalSeconds`, ... | `rEngine`, `rEngineMs`, `rEngineRange`, `rEngineIntervalSeconds`, ... |
| parity page data `"engine": "ree"` and cause links to `ror`, `rur` | `"engine": "r-engine"`, `r-object`, `r-interface` |
| what-if comparisons, format `ree-what-if` | `r-engine-what-if` (a comparison written before is refused) |
| profiles written before 2026-11-08, whose engine caches are `ree_caches` | no longer read (newer profiles keep them in `emulator.caches`) |
| temporary files and folders `ree-*` | `r-engine-*` |
| `docs/media/ree-run.webp` | `docs/media/r-engine-run.webp` |

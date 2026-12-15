# Verification and test suites

How `r-engine`'s correctness, Roblox parity, and determinism are verified.

- **Unit, VM, and process-guard tests (`cargo test --release`):** Covers core engine unit tests, script API probes, 3D world and recorder behavior, Studio-measured rules, patched Luau VM tests (`tests/library/luau_vm.rs`), and CLI watchdog/process guards (`tests/cli.rs`). Requires ~2 GB free RAM and needs no Roblox Studio, GPU, game checkout, or network.
- **Downstream UI regression gate:** `r-interface`'s golden suite runs its fixtures and Studio comparison replays through `r-engine` and verifies output stays identical to Studio recordings.
- **Differential parity probes (`tools/parity/`, [README](../tools/parity/README.md)):** Runs identical Luau probes (scheduler, signals, instances, standard libraries, datatypes) in `r-engine` and in a real Roblox client. `node tools/parity/run.mjs` prints pass/diff tables; `cargo test --release --test parity` fails when a line that used to match stops matching, and tracks the remaining known gaps in `known.json` (plus `--server` for server scripts, `--loopback` for paired client+server sessions, and `--r-interface <checkout>` for probes requiring GUI layout).
- **Deterministic recordings:** Running `r-engine record` twice on the same harness and project produces byte-identical `scene.rbxm`, `playback.json`, `events.json`, `camera.json`, and `summary.json`.

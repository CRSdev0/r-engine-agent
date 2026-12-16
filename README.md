# r-engine - Emulated Roblox Engine in Rust (modified for autonomous agents)

> **Modified version of [Anime-Vanguards/r-engine](https://github.com/Anime-Vanguards/r-engine).**
> This repository is a derivative work based on `r-engine` by Anime-Vanguards (GPL-2.0-or-later; see
> [LICENSE](LICENSE), [NOTICE](NOTICE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)). All upstream
> code, documentation and behavior belong to the original r-engine authors; this copy keeps the upstream
> engine and adds agent-oriented tooling on top. The modifications were made with AI coding-agent assistance.
>
> **Changes in this modified version:**
> - `r-engine run --inspect <out.json> [--inspect-svg <out.svg>] [--scene-svg <out.svg>]`:
>   deterministic geometric diagnostic report (GUI draw order, rectangles, clips, overlaps, issues,
>   text fit, Workspace part projections through the CurrentCamera) plus explicitly approximate
>   geometry-only SVG previews (camera view and top-down +Y XZ plan).
> - `r-engine capabilities`: versioned machine-readable JSON manifest of commands, run limits, physics
>   defaults, inspection outputs, profiling entry points and the CPU-only render policy.
> - `r-engine run --summary-out <summary.json>` (alias `--json-out`): writes the same JSON summary as
>   stdout atomically to a file (including the spooled `output` array).
> - Structured QA verdicts (`summary.qa`): `Context.Pass`, `Context.Fail`, `Context.Unmeasured` and
>   `Context.Assert` record per-assertion statuses and evidence independently of engine `status`/`errors`;
>   `r-engine run --qa-exit` returns code `3` unless the verdict is `pass`. Batch and batch-stream results
>   carry a compact `qa` block and the job code. QA metadata records engine version, initial random seed,
>   simulated time/frame and a content fingerprint of explicit `--snapshot` files.
> - Boot diagnostics and live progress: `summary.boot` reports per-side booted script counts (`eligible`,
>   `started`, `failed` before frames), whether place scripts booted, and whether Roblox's default player
>   scripts were wanted/loaded/missing plus inserted names. `r-engine run --progress <file.jsonl>` writes
>   flushed JSONL lifecycle events (`start`, `mounted`, `boot`, `frame`, `finish`) for tailing one run.
> - `r-engine run --batch-stream` is documented as the JSONL live-batch interface: one result line per job
>   as soon as that job ends.
> - `r-engine run --fast-forward`: skips idle frames of server play runs without physics, with the same
>   clocks and Output as stepping every frame.
> - `r-engine build --rojo <file.project.json> | --roots ... -o <out.rbxl|out.rbxlx>`: exports the mounted
>   project as a place file (binary `.rbxl` or XML `.rbxlx`).
> - `r-engine run|record --run-context loopback --boot-scripts`: boots the place's own scripts on each side
>   before the harness starts.
> - `r-engine profile report <dir> --json [--top N] [--out <file|->]`: compact deterministic JSON profile
>   summary for agents; `--profile-luau` is an alias for `--profile work`.
> - `r-engine run --save-out <out.rbxl|out.rbxlx>`: saves the place after the run (project plus script-created or
>   changed instances), without the engine's starting scaffolding or harness fixture.
> - Harness UI input (`Context.Click`, `Context.Type`, `Context.Key`) with TextBox focus methods
>   (`CaptureFocus`, `ReleaseFocus`, `IsFocused`, `UserInputService:GetFocusedTextBox`), and `Context.GlbBounds(path)`
>   for local `.glb` bounds/counts.
> - Release ZIP timestamps use real dates (`--date`, `SOURCE_DATE_EPOCH`, or the commit date).
> - Cleaned repository layout and documentation for the above.
> - Release pipeline fixed and a rolling prebuilt `canary` release (Linux x86_64, Windows x86_64, macOS arm64)
>   so agents and containers do not need to compile Rust + Luau from source.
>
> See [docs/cli.md](docs/cli.md) for the full CLI reference (including
> [Geometry diagnostics](docs/cli.md#geometry-diagnostics-r-engine-run---inspect)). Images are still produced
> by the upstream contract: `r-engine record` + `r-object render` / `r-object video`. For the original
> project, documentation and releases visit
> [github.com/Anime-Vanguards/r-engine](https://github.com/Anime-Vanguards/r-engine).

`r-engine` runs Roblox Luau code outside Roblox Studio and the Roblox client. It emulates Roblox instances (using Studio reflection properties, defaults, and events), Roblox datatypes, deferred signals, a virtual-time `RunService` scheduler, standard services (`TweenService`, `Players`, `CollectionService`, `HttpService`, ...), `require` over Rojo project layouts, 3D world queries (CFrames, raycasts, shape casts, particle emits, sounds), and a 3D recorder whose output [r-object](https://github.com/Anime-Vanguards/r-object) renders to video.

All Luau executes inside an embedded, patched Luau VM (`mlua`) compiled directly into the Rust crate.

Formerly roblox-engine-emulator (ree): [what was renamed](docs/renamed.md).

Not affiliated with, endorsed by or sponsored by Roblox Corporation. Roblox is a trademark of Roblox Corporation.

> [!NOTE]
> Nearly all of the code in this repository was written by Anthropic's Claude under maintainer direction. Behavior is verified against Roblox Studio measurements, parity probes, and benchmarks, but Claude wrote almost all of the implementation.

<a href="https://anime-vanguards.github.io/r-engine/">
<picture>
<source media="(prefers-color-scheme: dark)" srcset="https://anime-vanguards.github.io/r-engine/summary-dark.svg">
<img src="https://anime-vanguards.github.io/r-engine/summary.svg" width="640" alt="r-engine's share of CI checks that match Roblox, per category">
</picture>
</a>

<a href="docs/media/cutscene-1.mp4"><img src="docs/media/cutscene-1.webp" width="100%" alt="A cutscene: a giant winged figure rises over a dark field, a burst of light, and a shockwave rolls over the ground"></a>

A live game's cutscene executed completely offline. The unmodified cutscene Luau builds the scene and drives cameras, animation tracks, VFX, tweens, and lighting changes inside `r-engine`; [r-object](https://github.com/Anime-Vanguards/r-object) renders the recorded `Workspace` to video. [MP4](docs/media/cutscene-1.mp4).

<a href="docs/media/game-logic-offline.mp4"><img src="docs/media/game-logic-offline.webp" width="100%" alt="Enemies walk a map's track while three units beside it hit them with a slash, arrows and a black hole"></a>

The same game's client code running on a match map: a harness walks animated enemies along the track while three units fire their unmodified attack modules at the nearest target. `r-engine` executed the Luau and recorded the scene; `r-object` rendered the frames. [MP4](docs/media/game-logic-offline.mp4).

Additional demo: [second cutscene from the same game](docs/media/cutscene-2.mp4) (4.8 s).

## What it is

`r-engine` ships both as an embeddable Rust crate (`r_engine`) and as a standalone CLI binary (`r-engine`):

- **UI renderer foundation:** [r-interface](https://github.com/Anime-Vanguards/r-interface) builds on `r-engine`, layering text shaping with real fonts, input, drawing, and scene export on top via the engine's extension hooks ([docs/engine.md](docs/engine.md)). (`r-engine` was extracted from `r-interface` on 2026-10-10.)
- **Headless 3D recording (`r-engine record`):** Runs a Luau harness against a project and writes a deterministic scene + timeline recording that `r-object` renders as stills or video.
- **Paired client + server (`r-engine run --run-context loopback`):** Runs a server and its client in a single process with live instance replication and remotes between them ([docs/engine.md](docs/engine.md#loopback-run-context---run-context-loopback-srcloopback)).
- **Roblox API metadata for tools:** Editors, documentation generators and linters can read Studio's classes, members and enums through the crate's `reflection` module, with no `Engine` needed: each property's Properties-panel category, deprecation messages, permits and security capabilities, parameters with their types and defaults, return types, and rbx-dom's tags and serialization, with members listed in a stable order ([docs/api.md](docs/api.md#class-member-and-enum-metadata)).

Every script-visible behavior is calibrated against Roblox Studio (or follows official Roblox documentation where not yet measured); [docs/engine.md](docs/engine.md) is the engine contract.

## Quick start

### Option 1: Install a prebuilt binary (recommended for agents and containers)

Download the zip for your platform from [Releases](https://github.com/CRSdev0/r-engine-agent/releases), or the
rolling [canary](https://github.com/CRSdev0/r-engine-agent/releases/tag/canary) prerelease with stable URLs
(`r-engine-canary-<os>-<arch>.zip` for Linux x86_64, Windows x86_64 and macOS arm64, plus `SHA256SUMS`). Extract
`r-engine` (Linux/macOS) or `r-engine.exe` (Windows) and put it on your `PATH`. On Linux x86_64:

```sh
curl -fL -o r-engine-canary-linux-x86_64.zip \
  https://github.com/CRSdev0/r-engine-agent/releases/download/canary/r-engine-canary-linux-x86_64.zip
mkdir -p r-engine-bin
unzip -o r-engine-canary-linux-x86_64.zip r-engine -d r-engine-bin
chmod +x r-engine-bin/r-engine
export PATH="$PWD/r-engine-bin:$PATH"
r-engine --version
```

The canary is a build of `main` (not a versioned release) and may break; it is built and smoke-tested on every
platform by `.github/workflows/release.yml` before publishing. Upstream `r-engine` releases and Rokit packages live at
[Anime-Vanguards/r-engine](https://github.com/Anime-Vanguards/r-engine) and do not include this fork's changes.

Release binaries run standalone: caches go to `R_INTERFACE_STATE_DIR`, else `R_INTERFACE_CACHE_DIR`, else your per-user `r-engine` cache directory, and `--repo` refers only to input data. `--version`, `--help`, and stateless commands work without a cache folder. See [docs/building.md](docs/building.md#release-binaries) for state paths, requirements, and provenance verification.

### Option 2: Build from source (only if you cannot use a prebuilt binary)

Requires **Rust 1.90+** (the release workflow pins 1.90.0) and a **C++ toolchain** for the vendored Luau VM ([docs/building.md](docs/building.md)). `.cargo/config.toml` disables Cargo's automatic cache cleaning so container builds on noatime mounts do not delete extracted crates with old mtimes:

```sh
cargo build --release        # Builds target/release/r-engine(.exe)
cargo test --release         # Runs engine and patched-VM tests
```

### Run your first harness

A harness is a `ModuleScript` returning `function(Context)`. Save this as `Spin.luau`:

```lua
return function(Context)
	local Part = Instance.new("Part")
	Part.Anchored = true
	Part.Size = Vector3.new(4, 1, 4)
	Part.Parent = workspace

	local RunService = game:GetService("RunService")
	RunService.Heartbeat:Connect(function(Dt)
		Part.CFrame *= CFrame.Angles(0, Dt * math.pi, 0)
	end)

	task.wait(Context.Seconds)
	print("done spinning")
end
```

Run it headless or record it for `r-object`:

```sh
r-engine run --harness Spin.luau --seconds 1                                       # JSON status + timestamped output
r-engine record --harness Spin.luau --out out/spin --seconds 2 --fps 60            # Record scene.rbxm + playback.json
r-object video out/spin/scene.rbxm --playback out/spin/playback.json --duration 2  # Render video with r-object
```

To run against a Rojo-structured project (`<root>/<Service>/...`), pass `--roots`:

```sh
r-engine run --harness Probe.luau --roots "game/shared;game/src"
```

Or pass a Rojo project file to `--rojo` to mount the place it describes, a `DataModel` tree whose `$path`s map folders into services, as roblox-ts and Rojo games have ([docs/cli.md](docs/cli.md#engine-options)):

```sh
r-engine run --harness Probe.luau --rojo default.project.json
```

`r-engine run` emits structured JSON containing the run status and every output line stamped with its virtual time. Its stdout is one JSON line; the human status line and diagnostics go to stderr. Use `--summary-out <file.json>` (or `--json-out <file.json>`) to also write the exact summary atomically to a file.

### Agent quick reference

- **Discover the build:** `r-engine capabilities` prints versioned JSON with the CPU-only render policy, timeout defaults, physics default, inspection outputs, profile kinds and commands.
- **Parameters without temporary harness files:** `--context '{"Scenario":"demo","Level":3}'` or `--context params.json` exposes the fields as `Context.Scenario`, `Context.Level`, alongside `Context.Seconds` and `Context.Fps`.
- **Timeouts:** defaults are 10 s of deterministic work clock (with a 60 s run-thread CPU backstop) per non-yielding resumption and 3 timeouts before abort; `--script-timeout 0`, `--max-script-timeouts 0` and `--max-wall-seconds 0` disable each limit. See [Limits and process guards](docs/cli.md#limits-and-process-guards).
- **Inspection without writing a harness:** a loopback run without `--harness` boots the place's own scripts; use `--inspect out.json`, `--inspect-svg view.svg` (camera/GUI geometry) and/or `--scene-svg plan.svg` (approximate top-down XZ part footprints). All are CPU-only geometry, not renders. Real images remain `r-engine record` + `r-object render`/`video`.
- **Humanoid movement:** `Humanoid:MoveTo` and character locomotion are simulated with `--physics on` (or `R_ENGINE_PHYSICS=1`); physics is off by default and without it the walk reports itself as unemulated.
- **Luau cost:** `--profile work` (alias `--profile-luau`) records per-function/line instructions and priced work; `r-engine profile report <dir> --json` prints a compact report. `os.clock` stays the deterministic game clock; host CPU/wall measurements come from `--profile cpu`/`--profile time`.
- **QA verdicts:** harnesses record `Context.Pass/Fail/Unmeasured/Assert`; `summary.qa.verdict` is separate from `status: "ok"`, and `--qa-exit` returns exit code `3` unless the verdict is `pass` (including no assertions). See [QA assertions and verdicts](docs/cli.md#qa-assertions-and-verdicts---qa-exit).
- **Live batch progress:** `r-engine run --batch-stream` reads JSONL jobs on stdin and writes one result line per job as soon as that job ends (first result can arrive before later jobs finish); docs in [Batch streams](docs/cli.md#batch-streams-r-engine-run---batch-stream).
- **Boot diagnostics and single-run progress:** check `summary.boot` for booted script counts and default player-script status; pass `--progress out/progress.jsonl` to `r-engine run` to tail flushed JSONL events (`start`, `mounted`, `boot`, `frame`, `finish`) while the run is going. See [Boot diagnostics and live progress](docs/cli.md#boot-diagnostics-and-live-progress-summaryboot---progress).

<img src="docs/media/r-engine-run.webp" width="100%" alt="A Luau harness that creates a Part, tweens it, raycasts at it and changes an attribute, and the JSON r-engine run prints for it">

## Profiling Luau performance

`r-engine run` and `r-engine record` accept `--profile all` to capture client-priced Luau work per function and source line, allocations, heap snapshots, inline cache stats, and frame-by-frame timelines.

> Note: The interactive terminal viewer (`r-engine profile view`) and headless screen renderer (`r-engine profile render`) require building the workspace from source (`r-engine-profile-view`). Release binaries can still collect full profiles and print text reports via `r-engine profile report <dir>`.

Try it on the intentionally slow demo harness in [tools/profile-demo/leaderboard.luau](tools/profile-demo/leaderboard.luau):

```sh
r-engine run --harness tools/profile-demo/leaderboard.luau --seconds 2 --profile all --profile-out out/leaderboard
r-engine profile view out/leaderboard
```

<img src="docs/media/profile-view-overview.webp" width="100%" alt="The profile viewer's Overview of the leaderboard: the run's totals as cards, its work frame by frame, the issues it found (a sort every frame, a site that allocates every frame, tables regrown) and the hottest functions on a heat scale">

Use `r-engine profile try` to benchmark alternative Luau implementations side by side across growing input sizes (examples in [tools/what-if/](tools/what-if)):

```sh
r-engine profile try tools/what-if/nested-keys.luau      # Writes what-if/nested-keys/
r-engine profile view what-if/nested-keys
```

<img src="docs/media/profile-view-compare.webp" width="100%" alt="The profile viewer's Compare view: two table layouts' cost by input size on a log-log plot, the second over the first by size, and every measured figure of one against the other">

Export any viewer tab headlessly to PNG, SVG, or plain text. The output is deterministic across machines, which makes it useful in PRs and for agents:

```sh
r-engine profile render out/leaderboard --out view.png
```

See [docs/cli.md](docs/cli.md#the-profile-viewer) for all views, keybindings, and options.

## Documentation

- [Building](docs/building.md): release binaries, build requirements, Cargo features, mimalloc, and updating Luau.
- [Command line](docs/cli.md): `run`, `record`, `serve`, harnesses and `Context`, engine flags, guards, animations, profiling, what-if comparisons, and environment variables.
- [Rust API](docs/api.md): embedding `r_engine`, writing custom layers/extensions, reading class and member metadata, and Cargo git dependencies.
- [Engine contract](docs/engine.md): internal architecture, Studio-measured rules, recording formats, and known limitations.
- [Verification](docs/verification.md) & [Source layout](docs/layout.md): test suites, parity probes, and repository structure.

## Status

Its maintainers use `r-engine` daily to run UI and VFX code offline, and Windows is the primary development platform. Prebuilt releases are compiled and smoke-tested on Windows `x86_64`, Linux `x86_64`, and macOS `arm64` before publishing. The Rust library API is not yet stable, so pin a release tag or commit.

For gaps and unemulated features (for example, physics beyond free fall in a run without `--physics on`, spring, rope and rod constraints under the legacy solver, terrain collision in any run, and pathfinding), see [docs/engine.md](docs/engine.md#known-limitations) and [docs/cli.md](docs/cli.md#what-is-not-simulated).

## Contributing, security, and license

- **Contributing:** [CONTRIBUTING.md](CONTRIBUTING.md) (coding agents: [AGENTS.md](AGENTS.md))
- **Security & help:** [SECURITY.md](SECURITY.md) · [SUPPORT.md](SUPPORT.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- **License:** GPL-2.0-or-later ([LICENSE](LICENSE)). Compiled binaries bundle third-party components and are distributed under GPL-3.0-or-later; see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Not affiliated with or endorsed by Roblox Corporation. Roblox, Roblox Studio, and Luau are trademarks of Roblox Corporation.

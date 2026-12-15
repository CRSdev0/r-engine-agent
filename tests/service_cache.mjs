// An installed r-engine stays standalone when --repo names input data. Its jobs, service and workers share one state dir.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { after, describe, test } from "node:test";
import { realPath } from "../tools/release/common.mjs";
import { pixelPng, removeTestFolder, servedRun, startManualService, stopServices } from "../tools/release/smoke.mjs";
import { installREngine, removeStage } from "./install.mjs";

const WINDOWS = process.platform === "win32";
const CONCURRENCY = os.availableParallelism() >= 8 ? Math.min(6, Math.floor(os.availableParallelism() / 4)) : 1;

function spawnAsync(executable, args, { cwd, env, timeout = 120_000 }) {
	return new Promise((resolve) => {
		const child = spawn(executable, args, { cwd, env, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
		let stdout = "";
		let stderr = "";
		let timedOut = false;
		const timer = setTimeout(() => {
			timedOut = true;
			child.kill();
		}, timeout);
		child.stdout.setEncoding("utf8");
		child.stderr.setEncoding("utf8");
		child.stdout.on("data", (chunk) => { stdout += chunk; });
		child.stderr.on("data", (chunk) => { stderr += chunk; });
		child.once("error", (error) => {
			clearTimeout(timer);
			resolve({ status: null, stdout, stderr, error });
		});
		child.once("close", (status) => {
			clearTimeout(timer);
			const error = timedOut ? new Error(`command timed out after ${timeout} ms: ${args.join(" ")}`) : null;
			resolve({ status, stdout, stderr, error });
		});
	});
}

// Environment variables with these prefixes steer r-engine and its helpers, so the check starts without them
const STEERING_VARIABLES = /^(R_ENGINE_|R_INTERFACE_|R_OBJECT_)/i;

const HARNESS = `return function()
local assets = game:GetService("AssetService")
local image = assets:CreateEditableImageAsync(Content.fromUri("pixel.png"))
assert(image.Size == Vector2.one, "local images come from the client's project")
assert(not game.ReplicatedStorage:FindFirstChild("SnapshotMarker"), "no implicit repo snapshots")
image:DrawRectangle(Vector2.zero, Vector2.one, Color3.new(1, 0, 0), 0, Enum.ImageCombineType.Overwrite)
assets:CreateSurfaceAppearanceAsync({ColorMap = Content.fromObject(image)})
print("standalone project ok")
end`;

// A check's folder: r-engine installed outside its checkout, an input repo, the client's project and a temporary folder, and the
// environment that redirects the user folders into it
function checkFolder() {
	// the real path of the temp folder: r-engine reports paths with links resolved, and the checks compare against them
	const root = realPath(fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-service-cache-")));
	const executable = path.join(root, WINDOWS ? "r-engine.exe" : "r-engine");
	// (a hard link to the staged r-engine: tests/install.mjs)
	installREngine(executable);
	const inputs = path.join(root, "inputs");
	const project = path.join(root, "project");
	for (const dir of [inputs, project, path.join(root, "temp")]) fs.mkdirSync(dir);
	fs.writeFileSync(path.join(inputs, "Cargo.lock"), "");
	fs.writeFileSync(path.join(inputs, "Cargo.toml"), '[package]\nname = "another-tool"\n');
	fs.writeFileSync(path.join(project, "Harness.luau"), HARNESS);
	fs.writeFileSync(path.join(project, "pixel.png"), pixelPng());
	// An old snapshot under the input repo must never become a standalone state fallback.
	const snapshots = path.join(inputs, ".cache", "snapshots", "TESTING");
	fs.mkdirSync(snapshots, { recursive: true });
	fs.writeFileSync(path.join(snapshots, "ReplicatedStorage.rbxmx"), '<roblox version="4"><Item class="Folder" referent="RBX0"><Properties><string name="Name">SnapshotMarker</string></Properties></Item></roblox>');
	const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !STEERING_VARIABLES.test(key)));
	Object.assign(env, {
		LOCALAPPDATA: path.join(root, "local"),
		HOME: path.join(root, "home"),
		USERPROFILE: path.join(root, "home"),
		XDG_CACHE_HOME: path.join(root, "xdg"),
		TMP: path.join(root, "temp"), TEMP: path.join(root, "temp"), TMPDIR: path.join(root, "temp"),
		// (a service exits 20 s after its last job; a loaded host spaced a check's jobs further apart than that, and a service the check
		// counted later was gone: each keeps its services for the check, which stops them at its end)
		R_ENGINE_PARENT_WATCH: "0", R_ENGINE_SERVE_WORKERS: "1", R_ENGINE_SERVE_IDLE: "300", R_ENGINE_SERVICE_LINK: "1",
	});
	return { root, executable, inputs, project, env };
}

// Installs r-engine outside its checkout, redirects user folders, and removes all files after a passing check.
function check(name, body) {
	test(name, async () => {
		const { root, executable, inputs, project, env } = checkFolder();
		const run = async (args, cwd = project, customEnv = env) => {
			const result = await spawnAsync(executable, args, { cwd, env: customEnv, timeout: 120_000 });
			assert.ifError(result.error);
			return result;
		};
		const rEngine = async (args, cwd) => {
			const result = await run(args, cwd);
			assert.equal(result.status, 0, result.stderr || result.stdout);
			return result.stdout;
		};
		let passed = false;
		try {
			await body({ root, inputs, project, env, rEngine, run, executable });
			passed = true;
		} finally {
			// Bootstrap failures have no usable state folder and cannot have started a service. A failure to stop one keeps
			// the folder, and fails the check only if its own body had passed.
			try {
				if (env.LOCALAPPDATA || env.HOME || env.R_INTERFACE_STATE_DIR || env.R_INTERFACE_CACHE_DIR) await stopServices(rEngine);
			} catch (error) {
				console.error(`service cleanup failed; files kept at ${root}: ${error.message}`);
				if (passed) throw error;
			}
			if (passed) await removeTestFolder(root);
			else console.error(`service cache check failed; files kept at ${root}`);
		}
	});
}

// Every file and directory under `root` with its content hash, apart from the folders a command may write in. A command
// that leaves this list unchanged wrote nothing else.
function contentsOf(root, writable = []) {
	const entries = [];
	function visit(folder) {
		for (const entry of fs.readdirSync(folder, { withFileTypes: true })) {
			const file = path.join(folder, entry.name);
			if (writable.includes(file)) continue;
			const hash = entry.isDirectory() ? null : createHash("sha256").update(fs.readFileSync(file)).digest("hex");
			entries.push([path.relative(root, file), hash]);
			if (entry.isDirectory()) visit(file);
		}
	}
	visit(root);
	return entries;
}

// The records of the running services, one per line of `serve --status` (no line when none runs)
async function runningServices(rEngine, cwd) {
	return (await rEngine(["serve", "--status"], cwd)).trim().split("\n").filter(Boolean).map(JSON.parse);
}

const VARIANTS ='return { sizes = {1}, variants = {{name = "one", run = function(n) return n end}} }';
const MISSING_CACHE_ERROR = "cannot find a per-user cache folder; set R_INTERFACE_STATE_DIR to a writable folder";

// Where the per-user cache of r-engine is on this platform, given the redirected user folders in `env`
function perUserCache(env) {
	if (process.platform === "win32") return path.join(env.LOCALAPPDATA, "r-engine");
	if (process.platform === "darwin") return path.join(env.HOME, "Library/Caches/r-engine");
	return path.join(env.HOME, ".cache/r-engine");
}

// Stops the services of a check and then the service the check started by hand, if any
async function stopAllServices(rEngine, started) {
	try {
		await stopServices(rEngine);
	} finally {
		if (started) {
			if (started.service.exitCode === null) started.service.kill();
			await started.closed;
		}
	}
}

describe("service cache", { concurrency: CONCURRENCY }, () => {
after(removeStage);

// A relative XDG_CACHE_HOME is ignored, so the cache is HOME/.cache/r-engine on Linux. A service normalizes its environment
// and changes its folder, so every job it runs must still use the cache the client's environment chose.
for (const manual of [false, true]) check(`relative XDG_CACHE_HOME keeps the per-user fallback, manual=${manual}`, async ({ root, project, env, rEngine, executable }) => {
	env.XDG_CACHE_HOME = "relative";
	const state = perUserCache(env);
	fs.mkdirSync(path.dirname(state), { recursive: true });
	const before = contentsOf(root, [state]);
	const job = ["--harness", "Harness.luau", "--seconds", "0.05", "--offline"];
	const direct = JSON.parse(await rEngine(["run", ...job]));
	assert.equal(direct.errors, 0);
	// every job leaves an image in the state it used, so the count shows which state that was
	const images = () => fs.readdirSync(path.join(state, "editable-images")).length;
	assert.equal(images(), 1);
	// A lone --service call runs in the client; the next call in its burst starts the service.
	if (!manual) {
		const firstServiceFallback = await rEngine(["run", "--service", ...job]);
		assert.equal(JSON.parse(firstServiceFallback).errors, 0);
	}
	const imagesBeforeService = images();
	const started = manual ? startManualService(executable, project, env) : null;
	try {
		if (started) await started.listening;
		let servicePid;
		for (let attempt = 0; attempt < 2; attempt++) {
			const served = JSON.parse(await servedRun(rEngine, ["run", "--service", ...job], servicePid ?? started?.service.pid));
			assert.equal(served.errors, 0);
			assert.deepEqual(served.output, direct.output);
			assert.equal(images(), imagesBeforeService + attempt + 1, "jobs keep the state chosen at service startup");
			const services = await runningServices(rEngine);
			assert.equal(services.length, 1);
			servicePid ??= started?.service.pid ?? services[0].pid;
			assert.equal(services[0].pid, servicePid);
		}
		assert.equal(JSON.parse(await servedRun(rEngine, ["serve", "--warm", ...job], servicePid)).warm, true);
		assert.equal((await runningServices(rEngine))[0].pid, servicePid, "warm-up finds the same service");
		const warmServed = JSON.parse(await servedRun(rEngine, ["run", "--service", ...job], servicePid));
		assert.equal(warmServed.errors, 0);
		assert.deepEqual(warmServed.output, direct.output);
		assert.equal(images(), imagesBeforeService + 3, "the warm run keeps the same state");
		assert(fs.readdirSync(path.join(state, "record")).length > 0);
		assert.deepEqual(contentsOf(root, [state]), before, "writes stay in the chosen per-user cache");
	} finally {
		await stopAllServices(rEngine, started);
	}
});

// A failed job exits 1 through the service as it does on its own, with the same summary: the client exits with the job's
// code. A run its script timeouts stop keeps 126 there too.
check("a failed job exits 1 through the service with its summary", async ({ project, env, rEngine, run, executable }) => {
	fs.writeFileSync(path.join(project, "Fails.luau"), 'return function() print("before") task.wait(0.1) error("boom") end');
	fs.writeFileSync(path.join(project, "Spins.luau"), 'return function() game:GetService("RunService").Heartbeat:Connect(function() while true do end end) end');
	const failing = ["--harness", "Fails.luau", "--seconds", "0.5", "--offline"];
	const spinning = ["--harness", "Spins.luau", "--seconds", "5", "--fps", "10", "--script-timeout", "0.02", "--max-script-timeouts", "2", "--offline"];
	const direct = await run(["run", ...failing]);
	assert.equal(direct.status, 1, direct.stderr);
	const summary = JSON.parse(direct.stdout);
	assert.equal(summary.status, "error");
	assert.match(summary.failure, /boom/);
	const started = startManualService(executable, project, env);
	try {
		await started.listening;
		for (const [job, code] of [[failing, 1], [spinning, 126]]) {
			const exits = async (args) => {
				const result = await run(args);
				assert.equal(result.status, code, result.stderr || result.stdout);
				return result.stdout;
			};
			// (the service ran it, not the client: it counts the job under `failed`)
			const printed = JSON.parse(await servedRun(rEngine, ["run", "--service", ...job], started.service.pid, { run: exits, counted: "failed" }));
			assert.equal(printed.status, "error");
			if (job === failing) assert.deepEqual(printed.output, summary.output);
		}
	} finally {
		await stopAllServices(rEngine, started);
	}
});

for (const kind of ["work,cpu", "boundary", "environment"]) {
	check(`unnamed ${kind} profiles stay in standalone state`, async ({ root, inputs, env, run }) => {
		env.R_INTERFACE_STATE_DIR = path.join(root, "state");
		const before = contentsOf(root, [env.R_INTERFACE_STATE_DIR]);
		const args = ["run", "--repo", inputs, "--harness", "Harness.luau", "--seconds", "0.05", "--offline"];
		if (kind === "environment") env.R_ENGINE_PROFILE = "work";
		else args.push("--profile", kind);
		const result = await run(args);
		assert.equal(result.status, 0, result.stderr);
		// the user never named this folder, so the run says where the profile went
		const profile = kind === "boundary" ? "r-engine-boundary.json" : "r-engine-profile/profile.json";
		const output = path.join(env.R_INTERFACE_STATE_DIR, profile);
		assert(fs.existsSync(output), `missing profile ${output}\n${result.stderr}`);
		assert(result.stderr.includes(path.dirname(output)), result.stderr);
		assert.deepEqual(contentsOf(root, [env.R_INTERFACE_STATE_DIR]), before);
	});
}

for (const fileInput of [false, true]) check(`profile diff and report keep unnamed outputs in state, fileInput=${fileInput}`, async ({ root, project, env, run }) => {
	env.R_INTERFACE_STATE_DIR = path.join(root, "state");
	for (const name of ["before", "after"]) {
		fs.mkdirSync(path.join(project, name));
		fs.writeFileSync(path.join(project, name, "profile.json"), '{"summary":"saved profile"}');
	}
	const beforeInput = fileInput ? "before/profile.json" : "before";
	const afterInput = fileInput ? "after/profile.json" : "after";
	const namedOut = path.join(project, "comparison");
	const stateOut = path.join(env.R_INTERFACE_STATE_DIR, "r-engine-profile");
	const unchanged = contentsOf(root, [env.R_INTERFACE_STATE_DIR, namedOut]);

	// a diff goes to the folder `--out` names, else to state, and the command says where
	for (const out of [null, namedOut]) {
		const diff = await run(["profile", "diff", beforeInput, afterInput, ...(out ? ["--out", out] : [])]);
		assert.equal(diff.status, 0, diff.stderr);
		const directory = out ?? stateOut;
		for (const file of ["diff.txt", "diff.json", "diff.html"]) assert(fs.existsSync(path.join(directory, file)), diff.stdout);
		assert(diff.stdout.includes(directory), diff.stdout);
	}

	// a report goes to state too, not beside the profile it was made from
	const report = await run(["profile", "report", afterInput]);
	assert.equal(report.status, 0, report.stderr);
	const page = path.join(stateOut, "report.html");
	assert(fs.existsSync(page), report.stdout);
	assert(report.stdout.includes(page), report.stdout);

	// nothing else was written, in the inputs' folders above all
	assert.deepEqual(contentsOf(root, [env.R_INTERFACE_STATE_DIR, namedOut]), unchanged);
});

check("checkout profile diff and report keep their host defaults", async ({ root, project, run }) => {
	// a Cargo.lock and a Cargo.toml naming this package above the binary make it a binary in its own checkout
	fs.writeFileSync(path.join(root, "Cargo.lock"), "");
	fs.writeFileSync(path.join(root, "Cargo.toml"), '[package]\nname = "r-engine"\n');
	const afterFolder = path.join(project, "after");
	fs.writeFileSync(path.join(project, "before.json"), '{"summary":"before"}');
	fs.mkdirSync(afterFolder);
	fs.writeFileSync(path.join(afterFolder, "profile.json"), '{"summary":"after"}');

	// the diff lands in the after folder and the report beside its profile, as before
	assert.equal((await run(["profile", "diff", "before.json", "after"])).status, 0);
	for (const file of ["diff.txt", "diff.json", "diff.html"]) assert(fs.existsSync(path.join(afterFolder, file)));
	const report = await run(["profile", "report", "after"]);
	assert.equal(report.status, 0, report.stderr);
	assert.equal(report.stdout, "after");
	assert(fs.existsSync(path.join(afterFolder, "report.html")));
});

check("relative dump and clock paths keep their client meaning through a warm service", async ({ root, project, env, rEngine }) => {
	// The paths point one folder above the project. The service runs in the state dir, two folders below the root,
	// where the same relative names would reach cache/dump.txt and nothing for the clock.
	env.R_INTERFACE_STATE_DIR = path.join(root, "cache/state");
	env.R_INTERFACE_ENGINE_DUMP = "../dump.txt";
	env.R_INTERFACE_CLOCK = "../clock.json";
	const dumpFile = path.join(root, "dump.txt");
	fs.writeFileSync(path.join(root, "clock.json"), JSON.stringify({ version: 2, mount: { start: 500, end: 500 }, unix: 1790000000000, events: [] }));
	fs.writeFileSync(path.join(project, "Harness.luau"), 'return function() assert(os.clock() >= 500 and os.clock() < 501, "the recorded clock was loaded") print("client clock ok") end');
	const args = ["--harness", "Harness.luau", "--seconds", "0.01", "--offline"];

	// a direct run is the reference for what the service must do
	const direct = JSON.parse(await rEngine(["run", ...args]));
	assert.equal(direct.errors, 0, JSON.stringify(direct));
	const dump = fs.readFileSync(dumpFile, "utf8");
	assert(dump.includes("DataModel"));

	assert.equal(JSON.parse(await servedRun(rEngine, ["serve", "--warm", ...args])).warm, true);
	const service = JSON.parse(await rEngine(["serve", "--status"]));
	let jobsDone = service.health.jobs.done;
	for (const absolute of [false, true]) {
		if (absolute) {
			// the same files spelled absolutely, with a `..` so the spelling differs from the relative form too
			env.R_INTERFACE_ENGINE_DUMP = `${project}${path.sep}..${path.sep}dump.txt`;
			env.R_INTERFACE_CLOCK = `${project}${path.sep}..${path.sep}clock.json`;
		}
		fs.unlinkSync(dumpFile);
		const served = JSON.parse(await servedRun(rEngine, ["run", "--service", ...args], service.pid));
		assert.equal(served.errors, 0, JSON.stringify(served));
		assert.deepEqual(served.output, direct.output);
		assert.equal(fs.readFileSync(dumpFile, "utf8"), dump);
		const services = await runningServices(rEngine);
		assert.equal(services.length, 1, "relative and absolute paths find the same service");
		assert.equal(services[0].pid, service.pid);
		assert.equal(services[0].health.jobs.done, ++jobsDone, "the warm service answered the job");
	}
	assert(!fs.existsSync(path.join(root, "cache/dump.txt")));
});

check("relative environment outputs distinguish services by client folder", async ({ root, project, env, rEngine }) => {
	env.R_INTERFACE_STATE_DIR = path.join(root, "state");
	env.R_INTERFACE_ENGINE_DUMP = "dump.txt";
	env.R_INTERFACE_BOUNDARY_PROFILE = "boundary.json";
	// a second client folder with the same project files
	const second = path.join(root, "second");
	fs.mkdirSync(second);
	fs.copyFileSync(path.join(project, "Harness.luau"), path.join(second, "Harness.luau"));
	fs.copyFileSync(path.join(project, "pixel.png"), path.join(second, "pixel.png"));
	const args = ["--harness", "Harness.luau", "--seconds", "0.01", "--offline"];

	// the same relative names, run from each folder, each write into that folder
	for (const folder of [project, second]) {
		// each folder's relative names make its own service: the warm-up must start a new one, and the run must be
		// completed by that one and not by the other folder's
		const inFolder = (argv) => rEngine(argv, folder);
		const pidsBefore = new Set((await runningServices(rEngine)).map((running) => running.pid));
		const warmReply = await servedRun(inFolder, ["serve", "--warm", ...args], undefined, { newService: true });
		assert.equal(JSON.parse(warmReply).warm, true);
		const service = (await runningServices(rEngine)).find((running) => !pidsBefore.has(running.pid));
		const runReply = await servedRun(inFolder, ["run", "--service", ...args], service.pid);
		assert.equal(JSON.parse(runReply).errors, 0);
		assert(fs.existsSync(path.join(folder, "dump.txt")));
	}

	// each folder keyed its own service (the warm-up and the run share one, so each answered two jobs)
	const services = await runningServices(rEngine);
	assert.equal(services.length, 2, "the same relative names refer to different files in each client folder");
	assert(services.every((info) => info.health.jobs.done === 2), JSON.stringify(services));
	assert(!fs.existsSync(path.join(env.R_INTERFACE_STATE_DIR, "dump.txt")));
});

check("profile try defaults to standalone state and honors an explicit output", async ({ root, inputs, project, env, run }) => {
	env.R_INTERFACE_STATE_DIR = path.join(root, "state");
	fs.writeFileSync(path.join(project, "Variants.luau"), VARIANTS);
	const explicit = path.join(project, "comparison");
	const before = contentsOf(root, [env.R_INTERFACE_STATE_DIR, explicit]);
	const results = await Promise.all([null, explicit].map((out) => {
		const args = ["profile", "try", "Variants.luau", "--repo", inputs, "--frames", "1", "--no-time", "--no-hw", "--no-check", "--offline"];
		if (out) args.push("--out", out);
		return run(args).then((result) => ({ out, result }));
	}));
	for (const { out, result } of results) {
		assert.equal(result.status, 0, result.stderr || result.stdout);
		const comparison = out ?? path.join(env.R_INTERFACE_STATE_DIR, "what-if/Variants");
		assert(fs.existsSync(path.join(comparison, "compare.json")), result.stdout);
		assert(result.stdout.includes(comparison), result.stdout);
	}
	assert.deepEqual(contentsOf(root, [env.R_INTERFACE_STATE_DIR, explicit]), before);
});

check("explicit profiles and recording output aliases keep their paths", async ({ root, inputs, project, env, run }) => {
	env.R_INTERFACE_STATE_DIR = path.join(root, "state");
	const named = path.join(project, "named");
	fs.mkdirSync(named);
	const before = contentsOf(root, [env.R_INTERFACE_STATE_DIR, named]);
	const args = ["--repo", inputs, "--harness", "Harness.luau", "--seconds", "0.05", "--offline"];
	// --profile-out is a folder for the work profile and a file for the boundary report; a recording's profile goes in its
	// own output folder, whichever flag names that folder
	const profileJobs = ["work", "boundary"].map((kind) => {
		const profileOut = path.join(named, kind === "boundary" ? "crossings.json" : "suite");
		return run(["run", ...args, "--profile", kind, "--profile-out", profileOut]).then((result) => ({ kind, profileOut, result }));
	});
	const recordJobs = ["--out", "--dir", "--dump-scene"].map((flag) => {
		const recording = path.join(named, flag.slice(2));
		return run(["record", ...args, flag, recording, "--profile", "work"]).then((result) => ({ recording, result }));
	});
	const [profileResults, recordResults] = await Promise.all([Promise.all(profileJobs), Promise.all(recordJobs)]);
	for (const { kind, profileOut, result } of profileResults) {
		assert.equal(result.status, 0, result.stderr);
		assert(fs.existsSync(kind === "boundary" ? profileOut : path.join(profileOut, "profile.json")));
	}
	for (const { recording, result } of recordResults) {
		assert.equal(result.status, 0, result.stderr);
		assert(fs.existsSync(path.join(recording, "scene.rbxm")));
		assert(fs.existsSync(path.join(recording, "profile/profile.json")));
	}
	assert.deepEqual(contentsOf(root, [env.R_INTERFACE_STATE_DIR, named]), before);
});

check("a warm standalone service reads relative frame times from the client", async ({ inputs, project, rEngine }) => {
	fs.writeFileSync(path.join(project, "frames.json"), "[0,0.01,0.02]");
	const args = ["--repo", inputs, "--harness", "Harness.luau", "--frame-times=frames.json", "--seconds", "0.02", "--offline"];
	const direct = JSON.parse(await rEngine(["run", ...args]));
	assert.equal(JSON.parse(await servedRun(rEngine, ["serve", "--warm", ...args])).warm, true);
	const service = JSON.parse(await rEngine(["serve", "--status"]));
	const served = JSON.parse(await servedRun(rEngine, ["run", "--service", ...args], service.pid));
	assert.equal(served.errors, 0);
	assert.deepEqual(served.output, direct.output);
	assert.equal(served.frames, direct.frames);
	assert.equal(JSON.parse(await rEngine(["serve", "--status"])).pid, service.pid, "the same warm service handled the job");
});

check("an input repo never substitutes for a missing per-user cache", async ({ root, inputs, project, env, rEngine, run }) => {
	for (const name of Object.keys(env)) if (/^(LOCALAPPDATA|XDG_CACHE_HOME|HOME|USERPROFILE)$/i.test(name)) delete env[name];
	const [ver, help, serveHelp] = await Promise.all([rEngine(["--version"]), rEngine(["--help"]), rEngine(["serve", "--help"])]);
	assert.match(ver, /^r-engine \d+\.\d+\.\d+/);
	assert.match(help, /^usage: r-engine/);
	assert.match(serveHelp, /^usage: r-engine serve/);
	// Reports and diffs also need state for their unnamed outputs.
	const prepare = (project) => {
		fs.writeFileSync(path.join(project, "profile.json"), '{"summary":"report without state"}');
		fs.writeFileSync(path.join(project, "Variants.luau"), VARIANTS);
	};
	prepare(project);
	const jobArgs = (inputs) => ["--repo", inputs, "--harness", "Harness.luau", "--offline", "--seconds", "0.05"];
	const args = jobArgs(inputs);
	// every command that needs state, with and without an explicit output: each fails before it writes anything
	const commandsIn = (project, args) => [
		["profile", "report", project],
		["profile", "diff", project, project],
		["profile", "diff", project, project, "--out", "comparison"],
		["run", ...args],
		["record", ...args, "--out", "recording"],
		["run", ...args, "--profile", "work"],
		["run", ...args, "--profile", "work,cpu"],
		["run", ...args, "--profile", "boundary"],
		["run", ...args, "--profile", "work", "--profile-out", "profile-out"],
		["record", ...args, "--out", "recording", "--profile", "work,cpu"],
		["profile", "try", "Variants.luau"],
		["profile", "try", "Variants.luau", "--out", "comparison"],
		["run", "--service", ...args],
		["run", "--service", ...args, "--profile", "work"],
		["record", "--service", ...args, "--out", "recording"],
		["serve"],
		["serve", "--status"],
		["serve", "--stop"],
		["serve", "--warm", ...args],
	];
	const commandError = new RegExp(`^r-engine(?: run| record| profile (?:try|diff|report)| serve| serve --warm)?: ${MISSING_CACHE_ERROR}\\r?\\n$`);
	const cases = commandsIn(project, args).map((_, index) => ({
		wrote: (command) => `writes before the missing-cache error: ${command.join(" ")}`,
		command: (folder) => commandsIn(folder.project, jobArgs(folder.inputs))[index],
		env: (folder) => folder.env,
		error: (stderr) => assert.match(stderr, commandError),
	}));
	// A drive-relative per-user folder is not an absolute cache root, even though Windows can resolve it.
	if (WINDOWS) {
		cases.unshift({
			wrote: () => "writes before the missing-cache error with drive-relative LOCALAPPDATA",
			command: (folder) => ["run", ...jobArgs(folder.inputs)],
			env: (folder) => ({ ...folder.env, LOCALAPPDATA: path.parse(folder.project).root.slice(0, -1) }),
			error: (stderr) => assert(stderr.includes(MISSING_CACHE_ERROR), stderr),
		});
	}
	// profiling that an environment variable switches on must not write before the error either
	for (const variable of ["R_ENGINE_PROFILE", "R_INTERFACE_BOUNDARY_PROFILE", "R_INTERFACE_LUAU_PROFILE", "R_INTERFACE_LUAU_ALLOC_PROFILE"]) {
		cases.push({
			wrote: () => `writes before the missing-cache error with ${variable}`,
			command: (folder) => ["run", "--service", ...jobArgs(folder.inputs)],
			env: (folder) => ({ ...folder.env, [variable]: variable === "R_ENGINE_PROFILE" ? "work" : "profile-from-env" }),
			error: (stderr) => assert.match(stderr, new RegExp(`^r-engine(?: run)?: ${MISSING_CACHE_ERROR}\\r?\\n$`)),
		});
	}
	// Each command in a folder of its own, made as this check's is, with no per-user folder: they run at once, and each command
	// fails before it writes anything in its folder (its input repo too: no editable images there). A folder whose command
	// wrote is kept for a look.
	await Promise.all(cases.map(async (one) => {
		const folder = checkFolder();
		for (const name of Object.keys(folder.env)) if (/^(LOCALAPPDATA|XDG_CACHE_HOME|HOME|USERPROFILE)$/i.test(name)) delete folder.env[name];
		prepare(folder.project);
		const before = contentsOf(folder.root);
		const command = one.command(folder);
		let passed = false;
		try {
			const result = await spawnAsync(folder.executable, command, { cwd: folder.project, env: one.env(folder), timeout: 120_000 });
			assert.ifError(result.error);
			assert.notEqual(result.status, 0, command.join(" "));
			one.error(result.stderr);
			assert.deepEqual(contentsOf(folder.root), before, one.wrote(command));
			assert(!fs.existsSync(path.join(folder.inputs, ".cache", "editable-images")));
			passed = true;
		} finally {
			if (passed) await removeTestFolder(folder.root);
			else console.error(`service cache check failed (${command.join(" ")}); files kept at ${folder.root}`);
		}
	}));
	assert(!fs.existsSync(path.join(inputs, ".cache", "editable-images")));
	// An explicit cache also works without any per-user folder, including service startup and warm-up.
	env.R_INTERFACE_STATE_DIR = path.join(project, "state");
	assert.equal(JSON.parse(await rEngine(["run", ...args])).errors, 0);
	assert.equal(JSON.parse(await servedRun(rEngine, ["serve", "--warm", ...args])).warm, true);
	assert.equal(JSON.parse(await servedRun(rEngine, ["run", "--service", ...args])).errors, 0);
});

for (const override of [null, "R_INTERFACE_CACHE_DIR", "R_INTERFACE_STATE_DIR"]) check(`--repo keeps standalone state, override=${override}`, async ({ root, inputs, project, env, rEngine }) => {
	const userCache = WINDOWS ? path.join(env.LOCALAPPDATA, "r-engine")
		: process.platform === "darwin" ? path.join(env.HOME, "Library/Caches/r-engine") : path.join(env.XDG_CACHE_HOME, "r-engine");
	if (override) env[override] = path.join(root, "override");
	const state = override ? env[override] : userCache;
	const job = ["--repo", "", "--repo", inputs, "--harness", "Harness.luau", "--seconds", "0.05", "--offline"];
	const images = () => fs.readdirSync(path.join(state, "editable-images")).length;
	const direct = JSON.parse(await rEngine(["run", ...job]));
	assert.equal(direct.errors, 0, JSON.stringify(direct));
	assert.equal(images(), 1);
	// Each service call gives the output of the direct run and adds one image. The first call may run in the client and
	// start the service; the next must be served by it.
	const assertServiceRun = (output, imageCount) => {
		const served = JSON.parse(output);
		assert.equal(served.errors, 0, JSON.stringify(served));
		assert.deepEqual(served.output, direct.output);
		assert.equal(images(), imageCount);
	};
	const firstServiceFallback = await rEngine(["run", "--service", ...job]);
	assertServiceRun(firstServiceFallback, 2);
	assertServiceRun(await servedRun(rEngine, ["run", "--service", ...job]), 3);
	const before = (await rEngine(["serve", "--status"])).trim().split("\n").map(JSON.parse);
	assert.equal(before.length, 1, "the burst started one service");
	// Empty and repeated roots must retain the current-project default during warm-up too.
	for (const roots of [[], ["--roots", ""], ["--roots", ";;"], ["--roots", "unused", "--roots", ""]]) {
		assert.equal(JSON.parse(await servedRun(rEngine, ["serve", "--warm", ...job, ...roots], before[0].pid)).warm, true);
	}
	assert.deepEqual((await rEngine(["serve", "--status"])).trim().split("\n").map(JSON.parse).map((info) => info.pid), before.map((info) => info.pid));
	assert(fs.readdirSync(path.join(state, "record")).length > 0, "run history uses standalone state too");
	assert(!fs.existsSync(path.join(inputs, ".cache", "editable-images")));
	assert(!fs.existsSync(path.join(inputs, ".cache", "record")));
	assert(!fs.existsSync(path.join(project, ".cache")));
});
});

// Process tests for the installed asset worker, with a local JSON worker and no downloads.
//
// Each check installs the r-engine binary in a fresh folder (a hard link to one staged copy) and runs it there, so it is a
// standalone install. The worker is a Node launcher that a --require script turns into a mock worker, and it logs every
// request it gets to a file. The checks read that log to see which executable ran and which paths it was sent.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { createHmac } from "node:crypto";
import { spawn } from "node:child_process";
import { after, describe, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { realPath } from "../tools/release/common.mjs";
import { SERVICE_WAIT_MS, removeTestFolder, servedRun, startManualService, stopServices, waitForProcesses } from "../tools/release/smoke.mjs";
import { installNode, installREngine, removeStage } from "./install.mjs";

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

// Environment variables with these prefixes steer r-engine and its helpers, so a check starts without them
const STEERING_VARIABLES = /^(R_ENGINE_|R_INTERFACE_|R_OBJECT_)/i;

const WINDOWS = process.platform === "win32";
const WORKER_FILE = WINDOWS ? "worker.exe" : "worker";
const HOST_WORKER_VARIABLE = "R_ENGINE_ASSET_WORKER";

// The per-user and temporary folder variables r-engine resolves against the client's folder before a worker sees them
const USER_FOLDER_VARIABLES = ["HOME", "USERPROFILE", "LOCALAPPDATA", "XDG_CACHE_HOME", "APPDATA", "TMP", "TEMP", "TMPDIR"];

// The model every asset or bundle reply holds
const MODEL_XML = '<roblox version="4"><Item class="KeyframeSequence" referent="RBX0"><Properties><string name="Name">Mock</string></Properties></Item></roblox>';

// Answers the worker protocol: one JSON request a line on stdin, one JSON reply a line on stdout. A catalog request
// lists one bundle; an asset or bundle request writes a small KeyframeSequence model to the requested `out` file. Each
// request is logged with the executable and folder that ran it and the PATH, user folders and worker variable it saw. Three
// variables change the reply:
//   R_ENGINE_REPLY_RELATIVE=1  the reply names its file relative to the worker's folder, as a worker that keeps its files
//                         beside itself would
//   R_ENGINE_REPLY_CACHED      the reply names this file, a cached copy of the worker's own, instead of `out`
//   R_ENGINE_SKIP_OUTPUT=1     the worker does not write `out`, as when it answers from its own cache
const MOCK_WORKER = `
const fs = require("node:fs");
const path = require("node:path");
// With R_ENGINE_WORKER_HELPER=1 this process is the helper tool: it only says it ran.
if (process.env.R_ENGINE_WORKER_HELPER === "1") {
	console.log("helper ok");
	process.exit(0);
}
// With R_ENGINE_WORKER_USES_HELPER=1 the worker starts a tool by its bare name "helper" first, as a real worker would start
// its own helpers: the lookup uses the PATH r-engine gave the worker.
if (process.env.R_ENGINE_WORKER_USES_HELPER === "1") {
	const helperEnv = { ...process.env, R_ENGINE_WORKER_HELPER: "1" };
	const result = require("node:child_process").spawnSync("helper", [], { encoding: "utf8", env: helperEnv });
	if (result.error || result.status !== 0 || !result.stdout.includes("helper ok")) throw new Error("helper failed");
}
// On Windows the worker holds a file open unshared for as long as it runs (libuv's UV_FS_O_EXLOCK, 0x10000000) and logs
// its path: Windows refuses to delete the file until the process has exited, which its process id cannot tell
// (waitForWorkers).
const running = process.platform === "win32" && process.env.R_ENGINE_WORKER_LOG ? process.env.R_ENGINE_WORKER_LOG + "." + process.pid + ".running" : undefined;
if (running) fs.openSync(running, fs.constants.O_CREAT | fs.constants.O_RDWR | 0x10000000);
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
	const request = JSON.parse(line);
	// The test roots are canonical, but the OS may report this executable through a link (macOS /var is /private/var),
	// so log its real path to compare with the paths the test built. On Unix the worker is a launcher script that runs
	// node with its own path as argv[1] (installWorker), because process.execPath is then the shared node.
	const worker = process.platform === "win32" ? process.execPath : process.argv[1];
	const logged = {
		...request,
		pid: process.pid,
		running,
		worker: fs.realpathSync.native(worker),
		cwd: process.cwd(),
		workerEnv: process.env.R_ENGINE_ASSET_WORKER,
		pathEnv: process.env.PATH,
		nodePath: process.env.NODE_PATH,
		moduleValue: process.env.WORKER_MODULE ? require("worker-tools") : undefined,
		customValue: process.env.WORKER_VALUE,
		customRelative: process.env.WORKER_RELATIVE,
		userFolders: Object.fromEntries(${JSON.stringify(USER_FOLDER_VARIABLES)}.map((name) => [name, process.env[name]])),
		drives: { HOMEDRIVE: process.env.HOMEDRIVE, SystemDrive: process.env.SystemDrive },
	};
	fs.appendFileSync(process.env.R_ENGINE_WORKER_LOG, JSON.stringify(logged) + "\\n");
	if (request.command === "catalog") { console.log(JSON.stringify({ bundles: ["Models/Props"] })); return; }
	if (process.env.R_ENGINE_SKIP_OUTPUT !== "1") {
		fs.mkdirSync(path.dirname(request.out), { recursive: true });
		fs.writeFileSync(request.out, ${JSON.stringify(MODEL_XML)});
	}
	const reported = process.env.R_ENGINE_REPLY_CACHED || request.out;
	const file = process.env.R_ENGINE_REPLY_CANONICAL === "1" ? fs.realpathSync.native(reported)
		: process.env.R_ENGINE_REPLY_RELATIVE === "1" ? path.relative(process.cwd(), reported) : reported;
	console.log(JSON.stringify({ file }));
});
`;

// Puts a mock worker (or helper, or decoy) at `file`, with the file mode `mode`.
//
// Windows installs node itself. On Unix a copy would not start: Homebrew's node on macOS finds its libnode library
// relative to where it is installed (@loader_path/../lib), so a lone copy makes dyld exit before the mock runs. The
// file is a small launcher instead, which runs the installed node by absolute path. It can't be `#!/usr/bin/env node`,
// because several checks set PATH to only the worker and helper folders, where `node` is not found.
//
// The launcher passes its own path to node as argv[1], and the mock logs that as the worker: a log of the shared node
// would not show which of the files on PATH the OS picked. The empty `-e` program stops node from treating "$0" as a
// script to run, so stdin is left to the mock that --require loads.
//
// r-engine and node are staged once and each install is a hard link to the staged file (tests/install.mjs).
function installWorker(file, mode = 0o755) {
	if (WINDOWS) {
		installNode(file);
	} else {
		const node = `'${process.execPath.replaceAll("'", "'\\''")}'`; // single-quoted for sh
		fs.writeFileSync(file, `#!/bin/sh\nexec ${node} -e '' "$0" "$@"\n`);
		fs.chmodSync(file, mode);
	}
}

// Runs `body` in a fresh folder with an installed r-engine. It gets:
//   env       the environment r-engine runs in; a check may add to it
//   r-engine       (cwd, args) runs r-engine and returns its output
//   failed    (cwd, args) the same for a run that fails (status "error", exit 1)
//   project   (name) makes a project folder holding a worker at helpers/worker
//   requests  () the requests the worker has logged so far
function check(name, body) {
	test(name, async () => {
		// the real path of the temp folder: r-engine reports paths with links resolved, and the checks compare against them
		const root = realPath(fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-worker-test-")));
		const executable = path.join(root, WINDOWS ? "r-engine.exe" : "r-engine");
		installREngine(executable);

		const mock = path.join(root, "mock.cjs");
		fs.writeFileSync(mock, MOCK_WORKER);
		const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !STEERING_VARIABLES.test(key)));
		Object.assign(env, {
			R_ENGINE_PARENT_WATCH: "0",
			R_ENGINE_SERVE_WORKERS: "1",
			// (a service exits 20 s after its last job; a loaded host spaced a check's jobs further apart than that, and a service the check
			// counted later was gone: each keeps its services for the check, which stops them at its end)
			R_ENGINE_SERVE_IDLE: "300",
			R_ENGINE_SERVICE_LINK: "1",
			R_INTERFACE_STATE_DIR: path.join(root, "state"),
			R_ENGINE_WORKER_LOG: path.join(root, "requests.jsonl"),
			NODE_OPTIONS: `--require=${JSON.stringify(mock)}`,
		});

		const rEngine = async (cwd, args) => {
			const result = await spawnAsync(executable, args, { cwd, env, timeout: 120_000 });
			assert.ifError(result.error);
			assert.equal(result.status, 0, result.stderr || result.stdout);
			return result.stdout;
		};
		// a run whose status is "error" exits 1, with its summary printed as for any run
		const failed = async (cwd, args) => {
			const result = await spawnAsync(executable, args, { cwd, env, timeout: 120_000 });
			assert.ifError(result.error);
			assert.equal(result.status, 1, result.stderr || result.stdout);
			return result.stdout;
		};
		const project = (folder) => {
			const directory = path.join(root, folder);
			fs.mkdirSync(path.join(directory, "helpers"), { recursive: true });
			const worker = path.join(directory, "helpers", WORKER_FILE);
			installWorker(worker);
			return directory;
		};
		const requests = () => fs.readFileSync(env.R_ENGINE_WORKER_LOG, "utf8").trim().split("\n").map(JSON.parse);

		// A passing check removes its folder; a failing one keeps it and says where it is
		let passed = false;
		try {
			await body({ root, env, rEngine, failed, project, requests, executable });
			passed = true;
		} finally {
			// Stop the services, then wait for the workers they started, so nothing holds the folder when it is removed.
			// A failure here keeps the folder, and fails the check only if its own body had passed.
			try {
				await stopServices((args) => rEngine(root, args));
				// the log exists only when a worker ran
				if (fs.existsSync(env.R_ENGINE_WORKER_LOG)) await waitForWorkers(requests());
			} catch (error) {
				console.error(`worker cleanup failed; files kept at ${root}: ${error.message}`);
				if (passed) throw error;
			}
			if (passed) await removeTestFolder(root);
			else console.error(`asset worker check failed; files kept at ${root}`);
		}
	});
}

// Waits until every worker that logged a request in `rows` has exited; one deadline covers all of them. r-engine stops each
// worker before its job counts as done, but Windows soon gives an exited process's id to another process, and a wait on
// that id lasted as long as the other process (CI runs failed with "process <id> did not stop" after a full 10 s). So on
// Windows a worker is gone once the file it held open unshared (MOCK_WORKER) can be deleted; elsewhere ids are handed out
// in turn and are not reused this soon, so a worker is gone once no process has its id.
async function waitForWorkers(rows) {
	if (!WINDOWS) return waitForProcesses(rows.map((row) => row.pid));
	const deadline = Date.now() + SERVICE_WAIT_MS;
	for (const { pid, running } of rows) {
		for (;;) {
			try {
				fs.rmSync(running, { force: true });
				break;
			} catch (error) {
				if (error.code !== "EBUSY" && error.code !== "EPERM") throw error;
				assert(Date.now() < deadline, `worker ${pid} did not stop (${running} is still held)`);
				await sleep(10);
			}
		}
	}
}

// Removes PATH from `env`. Windows spells it "Path" and a plain copy of the environment keeps that spelling.
function removePath(env) {
	for (const key of Object.keys(env)) {
		if (key.toUpperCase() === "PATH") delete env[key];
	}
}

// The value of variable `name` in `env`, whatever its spelling there
function getVariable(env, name) {
	const key = Object.keys(env).find((key) => key.toUpperCase() === name.toUpperCase());
	return key === undefined ? undefined : env[key];
}

// Sets variable `name` in `env` (a plain object) to `value` as a child sees it. Windows names variables in any case and a
// plain copy of the environment keeps the spelling it had: a shell may spell them `SYSTEMDRIVE` or `Path`, and a key of
// another case beside it is a second variable, of which the child reads the first in the block's order. So any spelling of
// the name is removed first.
function setVariable(env, name, value) {
	for (const key of Object.keys(env)) {
		if (key.toUpperCase() === name.toUpperCase()) delete env[key];
	}
	env[name] = value;
}

// Writes a harness in `project` that fetches animation `id` through the worker and returns the `r-engine` arguments that run it,
// directly or through the service
function animationJob(project, id, viaService = false, args = []) {
	fs.writeFileSync(path.join(project, "Harness.luau"), `return function()
local clip = game:GetService("AnimationClipProvider"):GetAnimationClipAsync("rbxassetid://${id}")
assert(clip.Name == "Mock")
print("worker asset ok")
end`);
	return ["run", "--harness", "Harness.luau", "--seconds", "0.05", ...args, ...(viaService ? ["--service"] : [])];
}

// Checks that the worker answered an animation job
function assertAnimation(output) {
	assert.match(output, /worker asset ok/);
	assert.equal(JSON.parse(output).errors, 0, output);
}

// `r-engine` as servedRun takes it: only the arguments, run from `directory`
function inDirectory(rEngine, directory) {
	return (args) => rEngine(directory, args);
}

// Runs the animation job. A direct job only has to be answered by the worker; a job through the service must also be
// completed by it, which servedRun proves: `expectedPid` names that service, or the one running service is expected.
async function fetchAnimation(rEngine, project, id, viaService = false, args = [], expectedPid) {
	const job = animationJob(project, id, viaService, args);
	const output = viaService ? await servedRun(inDirectory(rEngine, project), job, expectedPid) : await rEngine(project, job);
	assertAnimation(output);
}

// With no service running, the first `--service` call runs the job in the client (and starts the service), so it can't
// be held to servedRun the way the calls after it are.
async function fetchAnimationFallback(rEngine, project, id, args = []) {
	assertAnimation(await rEngine(project, animationJob(project, id, true, args)));
}

// Warms a service, waits until it has finished that job and returns its PID. With no `expectedPid` the warm-up must
// start a new service, as a changed environment or client folder does; with one, that service must do the job.
// (servedRun says which service did it: with a new service, the one that was not running when the warm-up began)
async function warmService(rEngine, directory, args = [], expectedPid) {
	const warmUp = ["serve", "--warm", "--roots", "root", ...args];
	let pid;
	const reply = await servedRun(inDirectory(rEngine, directory), warmUp, expectedPid, { newService: expectedPid === undefined, answered: (answered) => { pid = answered; } });
	assert.equal(JSON.parse(reply).warm, true);
	return pid;
}

// The completed-job count of each running service, by process id
async function serviceJobCounts(rEngine, directory) {
	const rows = (await rEngine(directory, ["serve", "--status"])).trim().split("\n").filter(Boolean).map((line) => JSON.parse(line));
	return new Map(rows.map((row) => [row.pid, row.health.jobs.done]));
}

// What the worker reports about its environment, which a direct and a served run must agree on
const WORKER_VIEW_FIELDS = ["nodePath", "moduleValue", "customValue", "customRelative", "cwd"];

describe("asset worker", { concurrency: CONCURRENCY }, () => {
after(removeStage);

// The worker is a Node script that reports its environment. A service is keyed by everything the worker receives, so
// each environment below differs from the one before it (NODE_PATH, then WORKER_VALUE set, then removed) and must
// get a service of its own. `servicesAfter` is how many automatic services are running once it has run.
for (const manual of [false, true]) check(`workers receive the full client environment after path resolution, manual=${manual}`, async ({ root, env, rEngine, project, requests, executable }) => {
	const directory = project("project");
	const rEngineInProject = (args) => rEngine(directory, args);
	fs.mkdirSync(path.join(directory, "root"));
	env.R_ENGINE_ASSET_WORKER = path.join(directory, "helpers", WORKER_FILE);
	// two folders that each hold a module of the same name, so the worker's `require` shows which NODE_PATH entry it got
	for (const name of ["first", "second"]) {
		const modules = path.join(directory, name);
		fs.mkdirSync(modules);
		fs.writeFileSync(path.join(modules, "worker-tools.js"), `module.exports = ${JSON.stringify(name)};`);
	}
	env.WORKER_MODULE = "1";
	// a variable r-engine does not know holds a relative value: it is passed unchanged and read from the state dir
	env.WORKER_RELATIVE = "unlisted-relative-value";
	const environments = [
		{ nodePath: "first", value: "one", servicesAfter: 1 },
		{ nodePath: path.join(directory, "second"), value: "two", servicesAfter: 2 },
		{ nodePath: path.join(directory, "second"), value: undefined, servicesAfter: 3 },
	];
	let id = 8000;
	// Run the direct baselines before starting automatic services so an earlier automatic service does not sit idle
	// waiting on later direct runs under load.
	const directByEnv = [];
	for (const { nodePath, value } of environments) {
		env.NODE_PATH = nodePath;
		if (value === undefined) delete env.WORKER_VALUE;
		else env.WORKER_VALUE = value;
		await fetchAnimation(rEngine, directory, ++id);
		const direct = requests().at(-1);
		assert.equal(direct.nodePath, path.resolve(directory, nodePath));
		assert.equal(direct.moduleValue, path.basename(nodePath));
		assert.equal(direct.customValue, value);
		assert.equal(direct.customRelative, env.WORKER_RELATIVE);
		assert.equal(direct.cwd, env.R_INTERFACE_STATE_DIR);
		directByEnv.push(direct);
	}
	const pidByEnv = [];
	const applyEnv = ({ nodePath, value }) => {
		env.NODE_PATH = nodePath;
		if (value === undefined) delete env.WORKER_VALUE;
		else env.WORKER_VALUE = value;
	};
	for (let index = 0; index < environments.length; index++) {
		const { servicesAfter } = environments[index];
		const direct = directByEnv[index];
		applyEnv(environments[index]);

		const started = manual ? startManualService(executable, directory, env) : null;
		try {
			if (started) await started.listening;
			const pid = await warmService(rEngine, directory, [], started?.service.pid);
			assert(pid, "a changed worker environment must select a new service");
			// The automatic services all keep running, so each must have an id of its own. A manual service is stopped
			// before the next one starts and Windows may give the next one its id (a CI run failed so); warmService has
			// already checked that the service started for this environment did the job.
			if (!manual) assert(!pidByEnv.includes(pid), "each environment must select a distinct service");
			pidByEnv.push(pid);
			const jobCounts = await serviceJobCounts(rEngine, directory);

			// the served runs: the worker sees what the direct one saw
			for (let job = 0; job < 2; job++) {
				const output = await servedRun(rEngineInProject, animationJob(directory, ++id, true), pid);
				assert.equal(JSON.parse(output).errors, 0, output);
				const served = requests().at(-1);
				for (const field of WORKER_VIEW_FIELDS) assert.equal(served[field], direct[field], field);
			}
			const jobCountsAfter = await serviceJobCounts(rEngine, directory);
			assert.equal(jobCountsAfter.get(pid), jobCounts.get(pid) + 2, "the expected service answered both jobs");
			assert.equal(jobCountsAfter.size, manual ? 1 : servicesAfter, "each environment gets its own service");
		} finally {
			if (started) {
				await stopServices(rEngineInProject);
				await started.closed;
			}
		}
	}
});

// The worker names the file it wrote by its real path while the state dir is reached through a link. That is the same
// file, and copying it onto itself would fail or empty it.
check("canonical asset replies through a state link never copy a file onto itself", async ({ root, env, rEngine, project }) => {
	const directory = project("project");
	const real = path.join(root, "real-state");
	fs.mkdirSync(real);
	env.R_INTERFACE_STATE_DIR = path.join(root, "linked-state");
	fs.symlinkSync(real, env.R_INTERFACE_STATE_DIR, WINDOWS ? "junction" : "dir");
	env.R_ENGINE_ASSET_WORKER = path.join(directory, "helpers", WORKER_FILE);
	env.R_ENGINE_REPLY_CANONICAL = "1";
	await fetchAnimation(rEngine, directory, 8101);
	await warmService(rEngine, directory);
	await fetchAnimation(rEngine, directory, 8102, true);
});

check("a bare worker name uses PATH despite decoys in the project and copied service folder", async ({ root, env, rEngine, project, requests, executable }) => {
	const directory = project("project");
	// serve --warm reads in its project's roots
	fs.mkdirSync(path.join(directory, "root"));
	// Neither the client's current folder nor the folder of the copied service's executable (the state dir's bin) may
	// supply the worker: a decoy sits in each, and only PATH names the real one.
	const serviceBin = path.join(env.R_INTERFACE_STATE_DIR, "bin");
	fs.mkdirSync(serviceBin, { recursive: true });
	for (const folder of [directory, serviceBin]) {
		const decoy = path.join(folder, WORKER_FILE);
		installWorker(decoy);
	}
	env.R_ENGINE_ASSET_WORKER = WORKER_FILE;
	removePath(env);
	env.PATH = path.join(directory, "helpers");

	// a direct run, then an automatic service with a warm-up and a job through it
	await fetchAnimation(rEngine, directory, 1001);
	await fetchAnimationFallback(rEngine, directory, 1002);
	const pid = await warmService(rEngine, directory);
	await fetchAnimation(rEngine, directory, 1003, true, [], pid);

	// the same through a service started by hand
	await stopServices((args) => rEngine(root, args));
	const service = startManualService(executable, directory, env);
	try {
		await service.listening;
		await fetchAnimation(rEngine, directory, 1004, true, [], service.service.pid);
		await warmService(rEngine, directory, [], service.service.pid);
		await fetchAnimation(rEngine, directory, 1005, true, [], service.service.pid);
		assert.equal((await rEngine(directory, ["serve", "--status"])).trim().split("\n").length, 1, "clients reuse the manual service");
	} finally {
		await stopServices((args) => rEngine(root, args));
		await service.closed;
	}
	assert.equal(requests().length, 5);
	assert(requests().every((row) => row.worker === path.join(directory, "helpers", WORKER_FILE)), JSON.stringify(requests()));
});

// A worker installed beside the binary is named without a path. The client resolves it before a copied service moves to
// the state dir, so a direct run, an automatic service and a manual one all run the same file, with no PATH to find it.
// ".exe" is added to a name without a dot only, so each spelling must resolve to the one file.
async function findsWorkerBesideBinary(name, { env, rEngine, project, requests, executable }) {
	const directory = project("project");
	// serve --warm reads in its project's roots
	fs.mkdirSync(path.join(directory, "root"));
	const worker = path.join(path.dirname(executable), WORKER_FILE);
	installWorker(worker);
	removePath(env);
	env.R_ENGINE_ASSET_WORKER = name;

	// a direct run, a first-call fallback, then a warm-up and a served job
	await fetchAnimation(rEngine, directory, 1401);
	await fetchAnimationFallback(rEngine, directory, 1402);
	await warmService(rEngine, directory);
	await fetchAnimation(rEngine, directory, 1403, true);

	// stop that service, so the manual one is the service the clients find
	await stopServices((args) => rEngine(directory, args));
	const service = startManualService(executable, directory, env);
	try {
		await service.listening;
		await fetchAnimation(rEngine, directory, 1404, true, [], service.service.pid);
		await warmService(rEngine, directory, [], service.service.pid);
		assert.equal((await rEngine(directory, ["serve", "--status"])).trim().split("\n").length, 1, "clients reuse the manual service");
	} finally {
		await stopServices((args) => rEngine(directory, args));
		await service.closed;
	}

	const rows = requests();
	assert.equal(rows.length, 4);
	// Windows paths are case-insensitive, and the name may be spelled in any case
	assert(rows.every((row) => row.worker.toLowerCase() === worker.toLowerCase()), JSON.stringify(rows));
}

if (WINDOWS) {
	for (const name of ["worker", "worker.exe", "worker.EXE"]) {
		check(`a worker beside the installed binary is found with PATH unset, name=${name}`, (context) => findsWorkerBesideBinary(name, context));
	}
}

check("direct, manual and warm workers resolve helper PATH and user folders", async ({ root, env, rEngine, project, requests, executable }) => {
	const directory = project("project");
	const helper = path.join(directory, "helpers", WINDOWS ? "helper.exe" : "helper");
	installWorker(helper);
	env.R_ENGINE_WORKER_USES_HELPER = "1";
	env.R_ENGINE_ASSET_WORKER = `.${path.sep}helpers${path.sep}${WORKER_FILE}`;
	// relative spellings: the worker runs in the state dir, so it only finds its helper if r-engine made them absolute
	env.PATH = ["helpers", env.PATH].join(path.delimiter);
	// relative spellings again: each variable must reach the worker resolved against the client's folder (the project)
	for (const name of USER_FOLDER_VARIABLES) env[name] = name.toLowerCase();
	fs.mkdirSync(path.join(directory, "root"));
	// one direct run, then a warm service and two served runs, then a manually started service and two more served runs
	await fetchAnimation(rEngine, directory, 1201);
	await warmService(rEngine, directory);
	await fetchAnimation(rEngine, directory, 1202, true);
	await fetchAnimation(rEngine, directory, 1203, true);
	await stopServices((args) => rEngine(root, args));
	const service = startManualService(executable, directory, env);
	try {
		await service.listening;
		await fetchAnimation(rEngine, directory, 1204, true, [], service.service.pid);
		await warmService(rEngine, directory, [], service.service.pid);
		await fetchAnimation(rEngine, directory, 1205, true, [], service.service.pid);
	} finally {
		await stopServices((args) => rEngine(root, args));
		await service.closed;
	}
	const rows = requests();
	assert.equal(rows.length, 5);
	assert(rows.every((row) => row.pathEnv.split(path.delimiter)[0] === path.join(directory, "helpers")), JSON.stringify(rows));
	for (const name of USER_FOLDER_VARIABLES) {
		assert(rows.every((row) => row.userFolders[name] === path.join(directory, env[name])), `${name}: ${JSON.stringify(rows)}`);
	}
});

if (WINDOWS) {
	for (const kind of ["drive-relative", "drive-root", "verbatim-root"]) {
		check(`Windows ${kind} environment paths keep their client meaning`, async ({ root, env, rEngine, project, requests, executable }) => {
			const directory = project("project");
			const driveRoot = path.parse(directory).root;
			const drive = driveRoot.slice(0, -1);
			// `C:` alone is the client's current folder on that drive, which is the project's; the others are the drive's root
			const { value, expected } = {
				"drive-relative": { value: drive, expected: directory },
				"drive-root": { value: driveRoot, expected: driveRoot },
				"verbatim-root": { value: path.toNamespacedPath(driveRoot), expected: driveRoot },
			}[kind];
			// The explicit state stays in the test folder; these values must only be forwarded to the worker. The drive is the
			// temporary folder's, which need not be the system's, so each variable is set whatever its spelling in the
			// environment this check inherited (setVariable).
			for (const name of USER_FOLDER_VARIABLES) setVariable(env, name, value);
			setVariable(env, "PATH", [value, getVariable(env, "PATH")].join(path.delimiter));
			setVariable(env, "NODE_PATH", value);
			setVariable(env, "HOMEDRIVE", drive);
			setVariable(env, "SystemDrive", drive);
			env.R_ENGINE_ASSET_WORKER = path.join(directory, "helpers", WORKER_FILE);
			fs.mkdirSync(path.join(directory, "root"));
			await fetchAnimation(rEngine, directory, 1251);
			await warmService(rEngine, directory);
			await fetchAnimation(rEngine, directory, 1252, true);
			await stopServices((args) => rEngine(root, args));
			const service = startManualService(executable, directory, env);
			try {
				await service.listening;
				await fetchAnimation(rEngine, directory, 1253, true, [], service.service.pid);
				await warmService(rEngine, directory, [], service.service.pid);
			} finally {
				await stopServices((args) => rEngine(root, args));
				await service.closed;
			}
			const rows = requests();
			assert.equal(rows.length, 3);
			for (const row of rows) {
				const firstPathEntry = row.pathEnv.split(path.delimiter)[0];
				for (const name of USER_FOLDER_VARIABLES) assert.equal(realPath(row.userFolders[name]), expected, name);
				assert.equal(realPath(firstPathEntry), expected);
				assert.equal(realPath(row.nodePath), expected);
				assert.deepEqual(row.drives, { HOMEDRIVE: drive, SystemDrive: drive });
			}
		});
	}
}

// An empty PATH entry names the client's current folder on Unix (Windows does not search it), at any position in the
// list. Two clients in different folders have different PATHs after resolving it, so each gets its own service and runs
// the worker in its own folder.
if (!WINDOWS) {
	for (const emptyAt of [0, 1, 2]) {
		check(`empty PATH entry resolves in the client at position ${emptyAt}`, async ({ env, rEngine, project, requests }) => {
			const first = project("first");
			const second = project("second");
			for (const directory of [first, second]) {
				installWorker(path.join(directory, WORKER_FILE));
				fs.mkdirSync(path.join(directory, "root"));
			}
			env.R_ENGINE_ASSET_WORKER = WORKER_FILE;
			const entries = ["missing-first", "missing-second"];
			entries.splice(emptyAt, 0, "");
			env.PATH = entries.join(path.delimiter);
			await fetchAnimation(rEngine, first, 1301);
			const firstPid = await warmService(rEngine, first);
			await fetchAnimation(rEngine, first, 1302, true, [], firstPid);
			const secondPid = await warmService(rEngine, second);
			await fetchAnimation(rEngine, second, 1303, true, [], secondPid);
			await warmService(rEngine, first, [], firstPid);
			await fetchAnimation(rEngine, second, 1304, true, [], secondPid);
			const rows = requests();
			assert.equal(rows.length, 4);
			assert(rows.slice(0, 2).every((row) => row.worker === path.join(first, WORKER_FILE)), JSON.stringify(rows));
			assert(rows.slice(2).every((row) => row.worker === path.join(second, WORKER_FILE)), JSON.stringify(rows));
			assert.equal((await rEngine(first, ["serve", "--status"])).trim().split("\n").length, 2, "resolved PATH separates client services");
		});
	}
}

// The file modes that make a worker unrunnable for the caller. Windows has no execute bit. Root can run a file when any
// execute bit is set, so mode 001 (only others may execute) is not a case for root.
function unrunnableModes() {
	if (WINDOWS) return [];
	return process.getuid() === 0 ? [0o644] : [0o644, 0o001];
}

// The lookup is the platform's own (execvp(3) on Linux and macOS), so it goes by the caller's permissions: a file the
// caller cannot execute fails with EACCES, is skipped, and the search goes on to the next PATH entry.
for (const mode of unrunnableModes()) {
	check(`worker lookup skips a file the caller cannot execute, mode=${mode.toString(8)}`, async ({ env, rEngine, project, requests }) => {
		const directory = project("project");
		const notExecutable = path.join(directory, "decoys");
		fs.mkdirSync(notExecutable);
		installWorker(path.join(notExecutable, WORKER_FILE), mode);
		env.R_ENGINE_ASSET_WORKER = WORKER_FILE;
		env.PATH = [notExecutable, path.join(directory, "helpers"), env.PATH].join(path.delimiter);
		// one direct run, an explicit first-call fallback, then a job the service must answer
		await fetchAnimation(rEngine, directory, 1101);
		await fetchAnimationFallback(rEngine, directory, 1102);
		await fetchAnimation(rEngine, directory, 1103, true);
		assert.equal(requests().length, 3);
		assert(requests().every((row) => row.worker === path.join(directory, "helpers", WORKER_FILE)));
	});
}

// Marks `root` as an r-engine checkout, so a copy of the binary in it is not a standalone run
function makeCheckout(root) {
	fs.writeFileSync(path.join(root, "Cargo.lock"), "");
	fs.writeFileSync(path.join(root, "Cargo.toml"), '[package]\nname = "r-engine"\n');
}

// A binary in its own checkout is a host, so it starts its own worker as it did before standalone binaries: the
// worker variable is passed on as it is and a missing worker fails at spawn.
check("a missing host worker keeps its spawn error in a checkout", async ({ root, env, rEngine, failed, project }) => {
	const directory = project("project");
	makeCheckout(root);
	env[HOST_WORKER_VARIABLE] = "r_engine_missing_host_worker";
	// Host lookup ignores the standalone failure channel, just as it ignores client-side resolution.
	env[`${HOST_WORKER_VARIABLE}_ERROR`] = "standalone lookup must not reach this host";
	fs.writeFileSync(path.join(directory, "Harness.luau"), `return function()
game:GetService("KeyframeSequenceProvider"):GetKeyframeSequenceAsync("rbxassetid://5101")
end`);
	const args = ["run", "--project", directory, "--harness", "Harness.luau", "--seconds", "0.05"];
	const direct = JSON.parse(await failed(directory, args));
	assert.equal(direct.errors, 1, JSON.stringify(direct));
	assert.match(direct.failure, /starting .*worker:/);
	// No service runs yet, so the first --service call may run in the client; the next must forward the same failure
	// through the service.
	const serviceArgs = [...args, "--service"];
	const firstServiceFallback = await failed(directory, serviceArgs);
	const servedReply = await servedRun(inDirectory(rEngine, directory), serviceArgs, undefined, { run: inDirectory(failed, directory), counted: "failed" });
	for (const output of [firstServiceFallback, servedReply]) {
		const served = JSON.parse(output);
		assert.equal(served.failure, direct.failure, JSON.stringify(served));
		assert.equal(served.errors, direct.errors);
	}
	assert((await rEngine(root, ["serve", "--status"])).trim(), "the service stays running after the failed job");
});

check("an unresolved worker stays unresolved when a decoy exists in the service directory", async ({ root, env, rEngine, failed, project }) => {
	const directory = project("project");
	// The name is on no PATH, but a worker of that name sits in the state dir's bin, beside the copied service's executable
	env.R_ENGINE_ASSET_WORKER = WINDOWS ? "only-in-state.exe" : "only-in-state";
	const decoy = path.join(env.R_INTERFACE_STATE_DIR, "bin", env.R_ENGINE_ASSET_WORKER);
	fs.mkdirSync(path.dirname(decoy), { recursive: true });
	installWorker(decoy);
	fs.writeFileSync(path.join(directory, "Harness.luau"), `return function()
game:GetService("KeyframeSequenceProvider"):GetKeyframeSequenceAsync("rbxassetid://5001")
end`);
	const args = ["run", "--harness", "Harness.luau", "--seconds", "0.05"];
	const direct = JSON.parse(await failed(directory, args));
	assert.match(direct.failure, WINDOWS ? /asset worker .*program not found/ : /starting .*worker:/);
	// No service runs yet, so the first --service call may run in the client; the next must forward the client's lookup
	// failure through the service.
	const serviceArgs = [...args, "--service"];
	const firstServiceFallback = await failed(directory, serviceArgs);
	const servedReply = await servedRun(inDirectory(rEngine, directory), serviceArgs, undefined, { run: inDirectory(failed, directory), counted: "failed" });
	for (const output of [firstServiceFallback, servedReply]) {
		const served = JSON.parse(output);
		assert.equal(served.failure, direct.failure, JSON.stringify(served));
		assert.equal(served.errors, direct.errors);
	}
	assert(!fs.existsSync(env.R_ENGINE_WORKER_LOG), "the decoy worker must never run");
	assert((await rEngine(root, ["serve", "--status"])).trim(), "the service stays running after the failed job");
});

check("relative workers belong to their client, including the service environment key", async ({ env, rEngine, project, requests }) => {
	const first = project("first");
	const second = project("second");
	env.R_ENGINE_ASSET_WORKER = `.${path.sep}helpers${path.sep}${WORKER_FILE}`;
	// each client may fall back on its first call, then its own service must answer; run second's lone fallback before
	// first's served job so first's automatic service only waits across one served run under parallel test load
	await fetchAnimation(rEngine, first, 2001);
	await fetchAnimationFallback(rEngine, first, 2002);
	await fetchAnimationFallback(rEngine, second, 2004);
	await fetchAnimation(rEngine, first, 2003, true);
	const firstPid = [...(await serviceJobCounts(rEngine, first)).keys()][0];
	// the second client names a different worker with the same text, so it must get its own service, not the first's
	const secondJob = animationJob(second, 2005, true);
	assertAnimation(await servedRun(inDirectory(rEngine, second), secondJob, undefined, { newService: true }));
	const pids = [...(await serviceJobCounts(rEngine, second)).keys()];
	assert.equal(pids.length, 2, "each relative worker gets its own service");
	assert(pids.includes(firstPid));
	const rows = requests();
	assert.equal(rows.length, 5);
	assert.equal(rows.filter((row) => row.worker.startsWith(first)).length, 3, JSON.stringify(rows));
	assert.equal(rows.filter((row) => row.worker.startsWith(second)).length, 2, JSON.stringify(rows));
});

check("relative state directories send absolute asset output paths", async ({ env, rEngine, project, requests }) => {
	const directory = project("project");
	env.R_ENGINE_ASSET_WORKER = path.join(directory, "helpers", WORKER_FILE);
	env.R_INTERFACE_STATE_DIR = "cache";
	try {
		await fetchAnimation(rEngine, directory, 3001);
		await fetchAnimationFallback(rEngine, directory, 3002);
		await fetchAnimation(rEngine, directory, 3003, true);
		assert(requests().every((row) => path.isAbsolute(row.out)));
		// a relative path used from inside the state dir would land in cache/cache
		assert(!fs.existsSync(path.join(directory, "cache/cache")));
	} finally {
		// the state dir is relative to the project here, so the check's own stop (from its root) would miss this service
		await stopServices((args) => rEngine(directory, args));
	}
});

for (const service of [false, true]) check(`relative asset replies are read from the worker directory, service=${service}`, async ({ env, rEngine, project, requests }) => {
	const directory = project("project");
	env.R_ENGINE_ASSET_WORKER = path.join(directory, "helpers", WORKER_FILE);
	env.R_ENGINE_REPLY_RELATIVE = "1";
	if (service) {
		fs.mkdirSync(path.join(directory, "root"));
		await warmService(rEngine, directory);
	}
	await fetchAnimation(rEngine, directory, 7001, service);
	await fetchAnimation(rEngine, directory, 7002, service);
	assert.equal(requests().length, 2);
	// the worker ran in the state dir, which is where its relative replies are read from
	assert(requests().every((row) => realPath(row.cwd) === realPath(env.R_INTERFACE_STATE_DIR)));
});

// Names the client's worker by a relative path, and makes any lookup through the host's variable fail, so a job
// that wrongly took the host path would show. The public build's host variable is R_ENGINE_ASSET_WORKER itself, so the
// real worker is named after it.
function useRelativeWorker(env) {
	env[HOST_WORKER_VARIABLE] = "r_engine_missing_host_worker";
	env.R_ENGINE_ASSET_WORKER = `.${path.sep}helpers${path.sep}${WORKER_FILE}`;
	env.R_ENGINE_REPLY_RELATIVE = "1";
}

for (const warm of [false, true]) check(`an input repo keeps the standalone worker and service, warm=${warm}`, async ({ root, env, rEngine, project, requests }) => {
	const directory = project("project");
	project("state"); // a decoy worker in the service folder must never replace the client's
	const inputs = path.join(root, "inputs");
	fs.mkdirSync(inputs);
	useRelativeWorker(env);
	fs.mkdirSync(path.join(directory, "root"));
	const pid = await warmService(rEngine, directory);
	const job = ["--repo", "", "--repo", inputs, "--project", directory];
	await fetchAnimation(rEngine, directory, 7101, false, job);
	if (warm) await warmService(rEngine, directory, job, pid);
	await fetchAnimation(rEngine, directory, 7102, true, job, pid);
	await fetchAnimation(rEngine, directory, 7103, true, job, pid);
	const rows = requests();
	const expected = path.join(directory, "helpers", WORKER_FILE);
	assert.equal(rows.length, 3);
	assert(rows.every((row) => row.workerEnv === expected && realPath(row.worker) === realPath(expected)), JSON.stringify(rows));
	assert(rows.every((row) => path.isAbsolute(row.out) && realPath(row.cwd) === realPath(env.R_INTERFACE_STATE_DIR)));
	assert(!fs.existsSync(path.join(inputs, ".cache")));
	assert.equal((await rEngine(root, ["serve", "--status"])).trim().split("\n").length, 1, "--repo and --warm find the same service");
});

// The X-R-Engine-Token a request to the service of `stateDir` at `port` carries (src/serve/token.rs): HMAC-SHA256 of
// "<port>/<nonce>" keyed with the state dir's token, the nonce from the service's record
function serviceProof(stateDir, port) {
	const services = path.join(stateDir, "services");
	const token = fs.readFileSync(path.join(services, "service.token"), "utf8").trim();
	const record = fs.readdirSync(services).filter((name) => name.endsWith(".json")).map((name) => JSON.parse(fs.readFileSync(path.join(services, name), "utf8"))).find((info) => info.port === port);
	return createHmac("sha256", token).update(`${port}/${record.nonce}`).digest("hex");
}

// POSTs `data` as JSON to the service of `stateDir` and resolves with its JSON reply; anything but a 200 rejects
function postJson(stateDir, port, endpoint, data) {
	return new Promise((resolve, reject) => {
		const body = JSON.stringify(data);
		const headers = { "X-R-Engine": "1", "X-R-Engine-Token": serviceProof(stateDir, port), "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) };
		const request = http.request({ hostname: "127.0.0.1", port, path: endpoint, method: "POST", headers }, (response) => {
			let text = "";
			response.on("data", (chunk) => text += chunk);
			response.on("end", () => {
				try {
					assert.equal(response.statusCode, 200, text);
					resolve(JSON.parse(text));
				} catch (error) {
					reject(error);
				}
			});
		});
		request.setTimeout(30_000, () => request.destroy(new Error("service request timed out")));
		request.on("error", reject);
		request.end(body);
	});
}

// Manual services use the same key and worker resolution as clients, including --repo and --warm.
for (const stateFlag of [false, true]) check(`a manual service is found by standalone run and warm clients with an input repo, stateFlag=${stateFlag}`, async ({ root, env, rEngine, project, requests, executable }) => {
	const caller = project("caller");
	project("state"); // a decoy worker in the service folder must never replace the client's
	const inputs = path.join(root, "inputs");
	fs.mkdirSync(inputs);
	useRelativeWorker(env);
	const source = fs.readFileSync(new URL("../src/project/model_assets.rs", import.meta.url), "utf8");
	// a relative path: the client's folder, not the service's state dir, must receive the dump
	env.R_INTERFACE_ENGINE_DUMP = "dump.txt";
	const manifest = path.join(caller, source.match(/^pub const MANIFEST: &str = "([^"]+)"/m)[1]);
	fs.mkdirSync(path.dirname(manifest), { recursive: true });
	fs.mkdirSync(path.join(caller, "root"));
	const stateArgs = stateFlag ? ["--state-dir", path.relative(caller, env.R_INTERFACE_STATE_DIR)] : [];
	const serviceEnv = { ...env };
	if (stateFlag) delete serviceEnv.R_INTERFACE_STATE_DIR; // only the flag chooses this service's state
	const { service, closed, listening } = startManualService(executable, caller, serviceEnv, stateArgs);
	let port;
	try {
		port = await listening;
		const job = ["--repo", inputs, "--project", caller];
		await fetchAnimation(rEngine, caller, 7201, false, job);
		// the direct job wrote the dump; remove it so the job through the manual service has to write it again
		fs.unlinkSync(path.join(caller, "dump.txt"));
		await fetchAnimation(rEngine, caller, 7202, true, job, service.pid);
		assert(fs.existsSync(path.join(caller, "dump.txt")), "the manual service uses the client's dump path");
		assert(!fs.existsSync(path.join(env.R_INTERFACE_STATE_DIR, "dump.txt")));
		// The manifest makes --warm read its catalog through normal CLI discovery.
		fs.writeFileSync(manifest, 'return { ["Models/Props"] = { AssetId = 7203, Version = 1 } }');
		await warmService(rEngine, caller, [...job, "--assets-at", "ReplicatedStorage.Bundles", "--assets", "*"], service.pid);
		await fetchAnimation(rEngine, caller, 7204, true, job, service.pid);
		const rows = requests();
		const expected = path.join(caller, "helpers", WORKER_FILE);
		assert(rows.some((row) => row.command === "catalog"), JSON.stringify(rows));
		assert(rows.every((row) => row.workerEnv === expected && realPath(row.worker) === realPath(expected)), JSON.stringify(rows));
		assert(rows.filter((row) => row.command === "asset").every((row) => path.isAbsolute(row.out)));
		assert(rows.every((row) => realPath(row.cwd) === realPath(env.R_INTERFACE_STATE_DIR)));
		const services = (await rEngine(caller, ["serve", "--status"])).trim().split("\n").map(JSON.parse);
		assert.equal(services.length, 1, "--warm must reuse the manual service");
		assert.equal(services[0].pid, service.pid, "run and warm discover the service started by hand");
		assert(!fs.existsSync(path.join(inputs, ".cache")));
	} finally {
		// Ask the service to shut down and wait until its process and pipes are closed, so it no longer holds the folder.
		// One that never listened is killed. A clean shutdown exits with 0; a killed one has no exit code.
		try {
			if (port) await postJson(env.R_INTERFACE_STATE_DIR, port, "/shutdown", {});
		} finally {
			if (!port) service.kill();
			assert.equal(await closed, port ? 0 : null);
		}
	}
});

// A bundle reply is imported from the output r-engine asked for, in the state dir, however the worker reports it: relative to
// its folder, or as a cached file of its own that it may not have copied to `out`. Converting the bundle writes a plan
// beside the imported model, so the plan must land in state too and never beside the worker's cache file.
async function bundleRepliesLoad({ root, env, rEngine, project, requests }, { cached, relative, service }) {
	const directory = project("project");
	env.R_ENGINE_ASSET_WORKER = path.join(directory, "helpers", WORKER_FILE);
	env.R_INTERFACE_STATE_DIR = "cache";
	if (relative) env.R_ENGINE_REPLY_RELATIVE = "1";
	if (cached) {
		// the worker's own cached copy, in a folder the test can check for stray writes
		const untouched = path.join(root, "untouched");
		fs.mkdirSync(untouched);
		env.R_ENGINE_REPLY_CACHED = path.join(untouched, "cached.rbxm");
		fs.writeFileSync(env.R_ENGINE_REPLY_CACHED, MODEL_XML);
	}

	// the project pins one bundle in its manifest, whose path differs between this tree and the public export
	const source = fs.readFileSync(new URL("../src/project/model_assets.rs", import.meta.url), "utf8");
	const manifest = path.join(directory, source.match(/^pub const MANIFEST: &str = "([^"]+)"/m)[1]);
	fs.mkdirSync(path.dirname(manifest), { recursive: true });
	fs.writeFileSync(manifest, 'return {\n\t["Models/Props"] = { AssetId = 4001, Version = 1 },\n}');
	fs.mkdirSync(path.join(directory, "root"));
	fs.writeFileSync(path.join(directory, "Harness.luau"), 'return function() assert(game.ReplicatedStorage.Bundles.Models.Props.ClassName == "KeyframeSequence") print("worker bundle ok") end');

	try {
		let pid;
		for (let attempt = 0; attempt < 2; attempt++) {
			const environmentChanges = cached && attempt === 1;
			// the second job's worker writes nothing at `out`, so r-engine has to copy the cached file there
			if (environmentChanges) env.R_ENGINE_SKIP_OUTPUT = "1";
			// The worker's environment is part of the service key, so a changed one needs a new service, and that one is
			// warmed. Its PID is kept so that both the warm-up and the bundle job are held to the same process.
			if (service) pid = await warmService(rEngine, directory, [], environmentChanges ? undefined : pid);
			// A fresh asset version makes every run read a worker reply rather than a cached bundle
			fs.writeFileSync(manifest, `return {\n\t["Models/Props"] = { AssetId = ${4001 + attempt}, Version = 1 },\n}`);
			const viaService = service ? ["--service"] : [];
			const job = ["run", "--harness", "Harness.luau", "--roots", "root", "--assets-at", "ReplicatedStorage.Bundles", "--assets", "*", "--seconds", "0.05", ...viaService];
			const output = service ? await servedRun(inDirectory(rEngine, directory), job, pid) : await rEngine(directory, job);
			assert.equal(JSON.parse(output).errors, 0, output);
			assert.match(output, /worker bundle ok/);
		}
		const assets = requests().filter((row) => row.command === "asset");
		assert.equal(assets.length, 2);
		assert(assets.every((row) => path.isAbsolute(row.out)));
		assert(!fs.existsSync(path.join(directory, "cache/cache")));
		if (cached) {
			assert.deepEqual(fs.readdirSync(path.dirname(env.R_ENGINE_REPLY_CACHED)), ["cached.rbxm"], "no plan or temporary write beside the reply");
			for (const row of assets) {
				assert(fs.existsSync(row.out), "the model is kept at the requested state path");
				const plans = fs.readdirSync(path.dirname(row.out)).filter((name) => name.startsWith(`${path.basename(row.out)}.`) && /\.[0-9a-f]{16}\.plan$/.test(name));
				assert.equal(plans.length, 1, "conversion writes its plan in state, named by its key");
			}
		}
	} finally {
		await stopServices((args) => rEngine(directory, args));
	}
}

for (const cached of [false, true]) {
	for (const relative of [false, true]) {
		for (const service of [false, true]) {
			check(`bundle replies load, cached=${cached}, relative=${relative}, service=${service}`, (context) => bundleRepliesLoad(context, { cached, relative, service }));
		}
	}
}

// A build whose `target` directory is a Windows junction or Unix symlink pointing outside the checkout must still
// detect its checkout directly and through `--service`, keeping caches in `<checkout>/.cache` rather than standalone mode.
test("a junctioned or symlinked target directory stays in checkout mode directly and through the service", async () => {
	const root = realPath(fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-linked-target-")));
	const checkout = path.join(root, "checkout");
	const realTarget = path.join(root, "real-target");
	const realRelease = path.join(realTarget, "release");
	const project = path.join(root, "project");
	const userCache = path.join(root, "user-cache");
	for (const dir of [checkout, realRelease, path.join(project, "helpers"), path.join(project, "root"), userCache]) {
		fs.mkdirSync(dir, { recursive: true });
	}
	fs.writeFileSync(path.join(checkout, "Cargo.toml"), '[package]\nname = "r-engine"\nversion = "0.1.0"\n');
	fs.writeFileSync(path.join(checkout, "Cargo.lock"), "");
	const rEngineName = WINDOWS ? "r-engine.exe" : "r-engine";
	installREngine(path.join(realRelease, rEngineName));
	const linkedTarget = path.join(checkout, "target");
	fs.symlinkSync(realTarget, linkedTarget, WINDOWS ? "junction" : "dir");
	const linkedExe = path.join(linkedTarget, "release", rEngineName);

	const mock = path.join(root, "mock.cjs");
	fs.writeFileSync(mock, MOCK_WORKER);
	const worker = path.join(project, "helpers", WORKER_FILE);
	installWorker(worker);

	const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !STEERING_VARIABLES.test(key)));
	Object.assign(env, {
		LOCALAPPDATA: userCache,
		HOME: userCache,
		USERPROFILE: userCache,
		XDG_CACHE_HOME: userCache,
		R_ENGINE_PARENT_WATCH: "0",
		R_ENGINE_SERVE_WORKERS: "1",
		R_ENGINE_SERVE_IDLE: "300",
		R_ENGINE_SERVICE_LINK: "1",
		R_ENGINE_WORKER_LOG: path.join(root, "requests.jsonl"),
		NODE_OPTIONS: `--require=${JSON.stringify(mock)}`,
		[HOST_WORKER_VARIABLE]: worker,
	});
	const rEngine = async (cwd, args) => {
		const result = await spawnAsync(linkedExe, args, { cwd, env, timeout: 120_000 });
		assert.ifError(result.error);
		assert.equal(result.status, 0, result.stderr || result.stdout);
		return result.stdout;
	};
	const requests = () => fs.readFileSync(env.R_ENGINE_WORKER_LOG, "utf8").trim().split("\n").map(JSON.parse);

	let passed = false;
	try {
		await fetchAnimation(rEngine, project, 9101, false);
		const pid = await warmService(rEngine, project);
		await fetchAnimation(rEngine, project, 9102, true, [], pid);

		assert.equal(requests().length, 2);
		assert(!fs.existsSync(path.join(userCache, "r-engine")), "checkout build must not fall back to standalone per-user cache");
		const servicesDir = path.join(checkout, ".cache", "services");
		const records = fs.readdirSync(servicesDir).filter((name) => name.endsWith(".json")).map((name) => JSON.parse(fs.readFileSync(path.join(servicesDir, name), "utf8")));
		assert.equal(records.length, 1);
		assert.equal(records[0].source.toLowerCase(), linkedExe.toLowerCase(), "service --source preserves the checkout path through the link");
		passed = true;
	} finally {
		try {
			await stopServices((args) => rEngine(project, args));
			if (fs.existsSync(env.R_ENGINE_WORKER_LOG)) await waitForWorkers(requests());
		} catch (error) {
			console.error(`linked target cleanup failed; files kept at ${root}: ${error.message}`);
			if (passed) throw error;
		}
		if (passed) {
			if (WINDOWS) fs.rmdirSync(linkedTarget);
			else fs.unlinkSync(linkedTarget);
			await removeTestFolder(root);
		} else {
			console.error(`linked target check failed; files kept at ${root}`);
		}
	}
});

// A checkout binary reached through a symlink outside the checkout (such as `~/.local/bin/r-engine -> <checkout>/target/release/r-engine`
// on Unix, or a directory junction outside the checkout on Windows) must hand its service the checkout path so both
// direct and served jobs stay in checkout mode rather than falling into standalone mode.
test("a checkout binary reached through a link outside the checkout keeps its service in checkout mode", async () => {
	const root = realPath(fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-outside-link-")));
	const checkout = path.join(root, "checkout");
	const releaseDir = path.join(checkout, "target", "release");
	const outsideDir = path.join(root, "local-bin");
	const project = path.join(root, "project");
	const userCache = path.join(root, "user-cache");
	for (const dir of [releaseDir, outsideDir, path.join(project, "helpers"), path.join(project, "root"), userCache]) {
		fs.mkdirSync(dir, { recursive: true });
	}
	fs.writeFileSync(path.join(checkout, "Cargo.toml"), '[package]\nname = "r-engine"\nversion = "0.1.0"\n');
	fs.writeFileSync(path.join(checkout, "Cargo.lock"), "");
	const rEngineName = WINDOWS ? "r-engine.exe" : "r-engine";
	const checkoutExe = path.join(releaseDir, rEngineName);
	installREngine(checkoutExe);

	const linkPath = WINDOWS ? path.join(outsideDir, "bin") : path.join(outsideDir, rEngineName);
	if (WINDOWS) fs.symlinkSync(releaseDir, linkPath, "junction");
	else fs.symlinkSync(checkoutExe, linkPath, "file");
	const linkedExe = WINDOWS ? path.join(linkPath, rEngineName) : linkPath;

	const mock = path.join(root, "mock.cjs");
	fs.writeFileSync(mock, MOCK_WORKER);
	const worker = path.join(project, "helpers", WORKER_FILE);
	installWorker(worker);

	const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !STEERING_VARIABLES.test(key)));
	Object.assign(env, {
		LOCALAPPDATA: userCache,
		HOME: userCache,
		USERPROFILE: userCache,
		XDG_CACHE_HOME: userCache,
		R_ENGINE_PARENT_WATCH: "0",
		R_ENGINE_SERVE_WORKERS: "1",
		R_ENGINE_SERVE_IDLE: "300",
		R_ENGINE_SERVICE_LINK: "1",
		R_ENGINE_WORKER_LOG: path.join(root, "requests.jsonl"),
		NODE_OPTIONS: `--require=${JSON.stringify(mock)}`,
		[HOST_WORKER_VARIABLE]: worker,
	});
	const rEngine = async (cwd, args) => {
		const result = await spawnAsync(linkedExe, args, { cwd, env, timeout: 120_000 });
		assert.ifError(result.error);
		assert.equal(result.status, 0, result.stderr || result.stdout);
		return result.stdout;
	};
	const requests = () => fs.readFileSync(env.R_ENGINE_WORKER_LOG, "utf8").trim().split("\n").map(JSON.parse);

	let passed = false;
	try {
		await fetchAnimation(rEngine, project, 9151, false);
		const pid = await warmService(rEngine, project);
		await fetchAnimation(rEngine, project, 9152, true, [], pid);

		assert.equal(requests().length, 2);
		assert(!fs.existsSync(path.join(userCache, "r-engine")), "symlinked checkout binary must not fall back to standalone per-user cache");
		const servicesDir = path.join(checkout, ".cache", "services");
		const records = fs.readdirSync(servicesDir).filter((name) => name.endsWith(".json")).map((name) => JSON.parse(fs.readFileSync(path.join(servicesDir, name), "utf8")));
		assert.equal(records.length, 1);
		assert.equal(records[0].source.toLowerCase(), checkoutExe.toLowerCase(), "service --source uses the checkout path rather than the outside link");
		passed = true;
	} finally {
		try {
			await stopServices((args) => rEngine(project, args));
			if (fs.existsSync(env.R_ENGINE_WORKER_LOG)) await waitForWorkers(requests());
		} catch (error) {
			console.error(`outside link cleanup failed; files kept at ${root}: ${error.message}`);
			if (passed) throw error;
		}
		if (passed) {
			if (WINDOWS) fs.rmdirSync(linkPath);
			else fs.unlinkSync(linkPath);
			await removeTestFolder(root);
		} else {
			console.error(`outside link check failed; files kept at ${root}`);
		}
	}
});

// A standalone release layout explains why it is standalone when no worker is configured, and starts workers that
// require subcommand arguments via R_ENGINE_ASSET_WORKER_ARGS.
check("standalone release layout explains missing worker and starts subcommand workers", async ({ root, env, rEngine, failed, project, requests, executable }) => {
	const directory = project("project");
	fs.mkdirSync(path.join(directory, "root"));
	fs.writeFileSync(path.join(directory, "Harness.luau"), `return function()
local clip = game:GetService("AnimationClipProvider"):GetAnimationClipAsync("rbxassetid://9201")
assert(clip.Name == "Mock")
print("worker asset ok")
end`);

	// 1. No worker configured: direct and served failures name standalone mode, the checked executable path, and the remedy
	delete env.R_ENGINE_ASSET_WORKER;
	delete env.R_ENGINE_ASSET_WORKER_ARGS;
	const missingArgs = ["run", "--harness", "Harness.luau", "--seconds", "0.05"];
	const directMissing = JSON.parse(await failed(directory, missingArgs));
	for (const expected of ["standalone mode", "Cargo.toml + Cargo.lock", "set R_ENGINE_ASSET_WORKER", "R_ENGINE_ASSET_WORKER_ARGS"]) {
		assert(directMissing.failure.includes(expected), `${expected} missing from: ${directMissing.failure}`);
	}
	assert(directMissing.failure.toLowerCase().includes(executable.toLowerCase()), `executable path missing from: ${directMissing.failure}`);
	const pidMissing = await warmService(rEngine, directory);
	const servedMissing = JSON.parse(await servedRun(inDirectory(rEngine, directory), [...missingArgs, "--service"], pidMissing, { run: inDirectory(failed, directory), counted: "failed" }));
	assert.equal(servedMissing.failure, directMissing.failure);
	await stopServices((args) => rEngine(root, args));

	// 2. Standalone release layout with R_ENGINE_ASSET_WORKER_ARGS passing a subcommand (works in both public and internal builds)
	const subcommandWorker = path.join(directory, "helpers", "subcommand-worker.cjs");
	fs.writeFileSync(subcommandWorker, `
const fs = require("node:fs");
const path = require("node:path");
const argv = process.argv.slice(2);
if (argv[0] !== "viewport-worker") {
	console.error("missing viewport-worker subcommand:", argv);
	process.exit(2);
}
const running = process.platform === "win32" && process.env.R_ENGINE_WORKER_LOG ? process.env.R_ENGINE_WORKER_LOG + "." + process.pid + ".running" : undefined;
if (running) fs.openSync(running, fs.constants.O_CREAT | fs.constants.O_RDWR | 0x10000000);
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
	const request = JSON.parse(line);
	fs.appendFileSync(process.env.R_ENGINE_WORKER_LOG, JSON.stringify({ ...request, pid: process.pid, running, argv }) + "\\n");
	fs.mkdirSync(path.dirname(request.out), { recursive: true });
	fs.writeFileSync(request.out, ${JSON.stringify(MODEL_XML)});
	console.log(JSON.stringify({ file: request.out }));
});
`);
	delete env.NODE_OPTIONS;
	env.R_ENGINE_ASSET_WORKER = process.execPath;
	env.R_ENGINE_ASSET_WORKER_ARGS = `${JSON.stringify(subcommandWorker)} viewport-worker`;
	await fetchAnimation(rEngine, directory, 9202, false);
	const pidArgs = await warmService(rEngine, directory);
	await fetchAnimation(rEngine, directory, 9203, true, [], pidArgs);

	// Changing R_ENGINE_ASSET_WORKER_ARGS selects a distinct service and reaches the worker
	env.R_ENGINE_ASSET_WORKER_ARGS = `${JSON.stringify(subcommandWorker)} viewport-worker --extra`;
	const pidArgs2 = await warmService(rEngine, directory);
	assert.notEqual(pidArgs2, pidArgs, "changed R_ENGINE_ASSET_WORKER_ARGS must select a distinct service");
	await fetchAnimation(rEngine, directory, 9204, true, [], pidArgs2);

	const rows = requests();
	assert.equal(rows.length, 3);
	assert.deepEqual(rows[0].argv, ["viewport-worker"]);
	assert.deepEqual(rows[1].argv, ["viewport-worker"]);
	assert.deepEqual(rows[2].argv, ["viewport-worker", "--extra"]);

});
});

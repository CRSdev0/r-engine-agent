// Tests of the release scripts: node --test tools/release/test.mjs
// tests/standalone.rs runs the full installed smoke on the built binary.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";
import { CORRECTIONS, ROOT, MANIFESTS, PLATFORMS, REPOSITORY, args, command, corrections, isMain, realPath, sourceText, version } from "./common.mjs";
import { licenses, normalPackages } from "./licenses.mjs";
import { DOCUMENTS, DOCUMENT_MODE, EXECUTABLE_MODE, checkArchive, crc32, readZip, releaseDate, zip } from "./package.mjs";
import { RENAMED, canaryAssets, canaryNotes, notes } from "./notes.mjs";
// The choice of the dry run a tag publishes from has tests of its own, run with these
import "./dry-run.test.mjs";
import "./nightly.test.mjs";
import "./build-cache.test.mjs";
import { SERVICE_WAIT_MS, checkAssetWorker, removeTestFolder, servedRun, waitForProcesses } from "./smoke.mjs";

// A fake `r-engine` whose single service has pid 41 and has completed one job. Once the job has run, the service has
// completed a second job ("served"), still shows one ("fallback": the client ran the job itself), or has been replaced
// by another process ("replaced").
function fakeServiceClient(outcome) {
	let jobRan = false;
	return (argv) => {
		if (argv[0] !== "serve") {
			jobRan = true;
			return "job output";
		}
		const pid = jobRan && outcome === "replaced" ? 42 : 41;
		const done = jobRan && outcome !== "fallback" ? 2 : 1;
		return JSON.stringify({ pid, health: { jobs: { done } } });
	};
}

test("served-run checks reject client fallback and a different service PID", async (t) => {
	// every clock read jumps past SERVICE_WAIT_MS, so the polling gives up at once instead of waiting
	let now = 0;
	t.mock.method(Date, "now", () => now += SERVICE_WAIT_MS + 1);
	assert.equal(await servedRun(fakeServiceClient("served"), ["run", "--service"], 41), "job output");
	for (const outcome of ["fallback", "replaced"]) {
		await assert.rejects(servedRun(fakeServiceClient(outcome), ["run", "--service"], 41), /expected service must/);
	}
});

test("process-alive checks treat EPERM as not our process, retry while ours runs, and rethrow other errors", async (t) => {
	let onKill;
	const kill = t.mock.method(process, "kill", (pid, signal) => onKill(pid, signal));

	// EPERM (another user's or kernel process, as PID 41 is on Linux) and ESRCH (no process) both mean our service is gone,
	// so servedRun fails immediately without waiting for SERVICE_WAIT_MS and waitForProcesses returns at once
	for (const code of ["EPERM", "ESRCH"]) {
		kill.mock.resetCalls();
		onKill = (pid, signal) => {
			assert.equal(pid, 41);
			assert.equal(signal, 0);
			throw Object.assign(new Error(`kill ${code}`), { code });
		};
		let jobRan = false;
		let statusPollsAfterJob = 0;
		const base = fakeServiceClient("replaced");
		const rEngine = (argv) => {
			if (argv[0] !== "serve") jobRan = true;
			else if (jobRan) statusPollsAfterJob += 1;
			return base(argv);
		};
		await assert.rejects(servedRun(rEngine, ["run", "--service"], 41), /expected service must stay running/);
		assert.equal(statusPollsAfterJob, 1, `should stop polling after ${code}`);
		assert.equal(kill.mock.callCount(), 1);

		kill.mock.resetCalls();
		await waitForProcesses([41]);
		assert.equal(kill.mock.callCount(), 1);
	}

	// when signal 0 succeeds, our service is still alive and too busy to answer serve --status yet, so servedRun retries
	kill.mock.resetCalls();
	onKill = (pid, signal) => {
		assert.equal(pid, 41);
		assert.equal(signal, 0);
		return true;
	};
	let jobRan = false;
	let statusPollsAfterJob = 0;
	const busyREngine = (argv) => {
		if (argv[0] !== "serve") {
			jobRan = true;
			return "job output";
		}
		if (!jobRan) return JSON.stringify({ pid: 41, health: { jobs: { done: 1 } } });
		statusPollsAfterJob += 1;
		return statusPollsAfterJob < 3 ? "" : JSON.stringify({ pid: 41, health: { jobs: { done: 2 } } });
	};
	assert.equal(await servedRun(busyREngine, ["run", "--service"], 41), "job output");
	assert.equal(statusPollsAfterJob, 3);
	assert.equal(kill.mock.callCount(), 2);

	// unexpected errors from process.kill are not swallowed
	onKill = () => { throw Object.assign(new Error("kill EINVAL"), { code: "EINVAL" }); };
	await assert.rejects(servedRun(fakeServiceClient("replaced"), ["run", "--service"], 41), { code: "EINVAL" });
	await assert.rejects(waitForProcesses([41]), { code: "EINVAL" });
});

test("a served-run check of a failing job runs it with its own runner and counts the service's failed jobs", async (t) => {
	// every clock read jumps past SERVICE_WAIT_MS, so the polling gives up at once instead of waiting
	let now = 0;
	t.mock.method(Date, "now", () => now += SERVICE_WAIT_MS + 1);
	for (const [counted, served] of [["failed", true], ["done", false]]) {
		let jobRan = false;
		const rEngine = (argv) => {
			assert.equal(argv[0], "serve", "the job goes to the runner that accepts its exit");
			return JSON.stringify({ pid: 41, health: { jobs: { done: 1, failed: jobRan ? 1 : 0 } } });
		};
		const run = () => {
			jobRan = true;
			return "failed job output";
		};
		const job = servedRun(rEngine, ["run", "--service"], 41, { run, counted });
		if (served) assert.equal(await job, "failed job output");
		else await assert.rejects(job, /expected service must/);
	}
});

test("served-run checks wait for previous work and delayed completion after the reply", async () => {
	// The job counts that successive `serve --status` calls report: first an earlier job queued, then running, then
	// done, which makes 5; after the reply the new job is still running, then released, and only then counted as the 6th.
	const beforeTheJob = [{ done: 4, queued: 1 }, { done: 4, running: 1 }, { done: 5, running: 0 }];
	const afterTheReply = [{ done: 5, running: 1 }, { done: 5, running: 0 }, { done: 6, running: 0 }];
	let jobRan = false;
	let priorPolls = 0;
	let completionPolls = 0;
	const rEngine = (argv) => {
		if (argv[0] === "run") {
			assert.equal(priorPolls, beforeTheJob.length, "the previous job must settle before this one starts");
			jobRan = true;
			return "job output";
		}
		const jobs = jobRan ? afterTheReply[completionPolls++] : beforeTheJob[priorPolls++];
		return JSON.stringify({ pid: 41, health: { jobs } });
	};
	assert.equal(await servedRun(rEngine, ["run", "--service"], 41), "job output");
	assert.equal(completionPolls, afterTheReply.length, "a reply can precede the completed-job counter");
});

test("a new-service check cannot be satisfied by an existing process or client fallback", async (t) => {
	// Every clock read jumps past SERVICE_WAIT_MS, so each wait ends after its first poll.
	let now = 0;
	t.mock.method(Date, "now", () => now += SERVICE_WAIT_MS + 1);
	// "served": a new process 42 completed one job. "old-only": no new process, only the old one 41 counted a job.
	// "fallback": a new process exists but completed nothing, so the client ran the job itself.
	for (const outcome of ["served", "old-only", "fallback"]) {
		let jobRan = false;
		const rEngine = (argv) => {
			if (!argv.includes("--status")) {
				jobRan = true;
				return "warm output";
			}
			const services = [{ pid: 41, health: { jobs: { done: jobRan ? 8 : 7 } } }];
			if (jobRan && outcome !== "old-only") {
				const newServiceDone = outcome === "served" ? 1 : 0;
				services.push({ pid: 42, health: { jobs: { done: newServiceDone } } });
			}
			return services.map((service) => JSON.stringify(service)).join("\n");
		};
		const job = servedRun(rEngine, ["serve", "--warm"], undefined, { newService: true });
		if (outcome === "served") assert.equal(await job, "warm output");
		else await assert.rejects(job, /expected service must/);
	}
});

test("the Unix asset-worker smoke runs only when the tested binary supports bundles", (t) => {
	const temp = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-bundles-"));
	t.after(() => fs.rmSync(temp, { recursive: true, force: true }));
	const env = { R_ENGINE_TEST_BINARY: "installed-r-engine" };
	for (const capability of ["unavailable", "available"]) {
		// a fake r-engine that prints what the capability probe would print, and a recorder in place of the node test run
		const calls = [];
		const rEngine = (argv) => {
			assert.equal(argv[0], "run");
			assert(fs.readFileSync(argv[2], "utf8").includes("this build downloads no assets"));
			return JSON.stringify({ errors: 0, output: [`bundles capability: ${capability}`] });
		};
		checkAssetWorker(rEngine, env, temp, (...args) => calls.push(args));
		const workerTestRuns = capability === "available" ? 1 : 0;
		assert.equal(calls.length, workerTestRuns);
		if (workerTestRuns) {
			const [, nodeArguments, options] = calls[0];
			assert(nodeArguments.includes(path.join(ROOT, "tests/asset_worker.mjs")));
			assert.equal(options.env.R_ENGINE_TEST_BINARY, env.R_ENGINE_TEST_BINARY);
		}
	}
	// a probe that reports an error fails the smoke instead of skipping the worker tests
	assert.throws(() => checkAssetWorker(() => JSON.stringify({ errors: 1 }), env, temp));
});

test("temporary-folder removal retries an initial busy handle and later Windows removal races", async (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-cleanup-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const remove = fs.promises.rm;
	const failures = ["EBUSY", "EPERM", "ENOTEMPTY"];
	let attempts = 0;
	t.mock.method(fs.promises, "rm", async (...args) => {
		const code = failures[attempts++];
		if (code) throw Object.assign(new Error(code), { code, path: root });
		return remove(...args);
	});
	assert.equal(await removeTestFolder(root), true);
	assert.equal(attempts, 4);
	assert(!fs.existsSync(root));
});

test("a held temporary folder reports its path without replacing the check result", async (t) => {
	const root = path.join(os.tmpdir(), "r-engine-release-held");
	const held = path.join(root, "state");
	t.mock.method(fs.promises, "rm", async () => { throw Object.assign(new Error("busy"), { code: "EBUSY", path: held }); });
	// Advance past the retry deadline without making the test wait ten seconds.
	let now = 0;
	t.mock.method(Date, "now", () => now += 11_000);
	const diagnostic = t.mock.method(console, "error", () => {});
	assert.equal(await removeTestFolder(root), false);
	assert(diagnostic.mock.calls[0].arguments[0].includes(held));
	assert(diagnostic.mock.calls[0].arguments[0].includes(`files kept at ${root}`));
});

test("real paths accept Windows drive-relative, drive-root and verbatim paths", { skip: process.platform !== "win32" }, (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-path-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const driveRoot = path.parse(root).root;
	const drive = driveRoot.slice(0, -1);
	assert.equal(realPath(drive), realPath(path.resolve(drive)));
	assert.equal(realPath(driveRoot), driveRoot);
	assert.equal(realPath(path.toNamespacedPath(driveRoot)), driveRoot);
	assert.equal(realPath(path.toNamespacedPath(root)), realPath(root));
});

test("release scripts run their main step through a linked folder", (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-main-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	// the space in the name is on purpose: a linked checkout can sit in any folder
	const linked = path.join(root, "linked checkout");
	fs.symlinkSync(ROOT, linked, process.platform === "win32" ? "junction" : "dir");

	// this file started as the script, from the real folder, and is asked about through the linked one
	assert.equal(isMain(pathToFileURL(path.join(linked, "tools/release/test.mjs")).href), true);
	// each script started through the link reaches its main step, which prints its usage and fails with no arguments
	for (const script of ["licenses.mjs", "package.mjs", "notes.mjs", "smoke.mjs"]) {
		assert.throws(() => command(process.execPath, [path.join(linked, "tools/release", script)]), /exit 1: usage:/, script);
	}
});

test("main detection compares file URLs when a path cannot be resolved", (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-main-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const original = process.argv[1];
	t.after(() => { process.argv[1] = original; });
	const missing = path.join(root, "missing.mjs");

	// the started script does not exist: only its own URL is the main module
	process.argv[1] = missing;
	assert.equal(isMain(pathToFileURL(missing).href), true);
	assert.equal(isMain(import.meta.url), false);

	// a module that does not exist is never the started script
	process.argv[1] = original;
	assert.equal(isMain(pathToFileURL(missing).href), false);
	assert.equal(isMain(import.meta.url), true);

	// a process with no script (an interactive session) has no main module
	delete process.argv[1];
	assert.equal(isMain(import.meta.url), false);
});

test("release manifests, lockfile and exact tag must agree", (t) => {
	const current = version();
	assert.equal(command("node", ["tools/release/version.mjs", "--tag", `v${current}`]).trim(), current);
	assert.throws(() => command("node", ["tools/release/version.mjs", "--tag", `v${current}-rc.1`]), /does not match/);

	// a copy of the manifests and lockfile to break
	const copy = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-version-"));
	t.after(() => fs.rmSync(copy, { recursive: true, force: true }));
	for (const file of [...MANIFESTS, "Cargo.lock"]) {
		fs.mkdirSync(path.dirname(path.join(copy, file)), { recursive: true });
		fs.copyFileSync(path.join(ROOT, file), path.join(copy, file));
	}
	assert.equal(version(copy), current);

	const viewerManifest = path.join(copy, MANIFESTS[1]);
	fs.writeFileSync(viewerManifest, fs.readFileSync(viewerManifest, "utf8").replace(`version = "${current}"`, 'version = "8.0.0"'));
	assert.throws(() => version(copy), /versions must agree/);

	fs.copyFileSync(path.join(ROOT, MANIFESTS[1]), viewerManifest);
	fs.writeFileSync(path.join(copy, "Cargo.lock"), "");
	assert.throws(() => version(copy), /Cargo.lock disagrees/);
});

test("normal dependencies alone are visited, including shared and cyclic edges", () => {
	const ids = ["engine", "normal", "shared", "build", "dev", "viewer"];
	const packages = ids.map((id) => ({ id, name: id === "engine" ? "r-engine" : id, version: "1.0.0" }));
	const dependency = (pkg, kind) => ({ pkg, name: pkg, dep_kinds: [{ kind, target: null }] });
	for (const pkg of packages) pkg.dependencies = ids.map((name) => ({ name, kind: null, target: null, optional: false }));
	const metadata = {
		packages,
		workspace_members: ["engine", "viewer"],
		resolve: {
			nodes: [
				{ id: "engine", deps: [dependency("normal", null), dependency("shared", null), dependency("build", "build"), dependency("dev", "dev")] },
				// normal and shared depend on each other
				{ id: "normal", deps: [dependency("shared", null)] },
				{ id: "shared", deps: [dependency("normal", null)] },
			],
		},
	};
	assert.deepEqual(normalPackages(metadata).map((pkg) => pkg.id).sort(), ["engine", "normal", "shared"]);
});

test("optional normal dependencies need an enabled feature, including aliases and weak forwarding", () => {
	// "required" is not optional; "renamed" is declared under the alias "alias-name"; "targeted" is for another platform
	const names = ["engine", "required", "direct", "implicit", "renamed", "weak", "inactive", "targeted"];
	const declarations = names.slice(1).map((name) => ({ name, kind: null, target: null, optional: name !== "required" }));
	const declaration = (name) => declarations.find((declared) => declared.name === name);
	declaration("renamed").rename = "alias-name";
	declaration("targeted").target = "cfg(windows)";
	const packages = names.map((name) => ({ id: name, name: name === "engine" ? "r-engine" : name, version: "1.0.0", dependencies: [] }));
	const [engine] = packages;
	engine.dependencies = declarations;
	engine.features = {
		// "direct" comes in through "nested", which names "default" again; "weak" is only configured here, not enabled
		default: ["nested", "implicit", "alias-name/fast", "weak?/fast"],
		nested: ["dep:direct", "default"],
		implicit: ["dep:implicit"],
		unused: ["dep:inactive"],
	};
	// the resolve graph has an edge for every declaration, named by its alias with underscores
	const edgeOf = (declared) => ({
		pkg: declared.name,
		name: (declared.rename ?? declared.name).replaceAll("-", "_"),
		dep_kinds: [{ kind: null, target: null }],
	});
	const metadata = {
		packages,
		workspace_members: ["engine"],
		resolve: {
			nodes: packages.map((pkg) => ({
				id: pkg.id,
				features: pkg.id === "engine" ? ["default"] : [],
				deps: pkg.id === "engine" ? declarations.map(edgeOf) : [],
			})),
		},
	};
	const idsOf = () => normalPackages(metadata).map((pkg) => pkg.id).sort();
	assert.deepEqual(idsOf(), ["direct", "engine", "implicit", "renamed", "required"]);
	metadata.resolve.nodes[0].features.push("dep:weak");
	assert(idsOf().includes("weak"), "weak forwarding configures an independently enabled dependency");
});

test("license output sorts packages and files by code units without locale collation", (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-license-order-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const names = ["r-engine", "a-crate", "Z-crate", "libmimalloc-sys", "zstd-sys"];
	const packages = names.map((name) => ({ id: name, name, version: "1.0.0", license: "MIT", manifest_path: path.join(root, name, "Cargo.toml"), dependencies: [] }));
	// every package has two license files whose names sort differently by code unit than by locale
	for (const pkg of packages) {
		fs.mkdirSync(path.dirname(pkg.manifest_path), { recursive: true });
		for (const file of ["LICENSE-z", "LICENSE-A"]) fs.writeFileSync(path.join(path.dirname(pkg.manifest_path), file), file);
	}
	// the texts the output adds for sources that are not crates
	const embeddedFiles = [
		"vendor/luau0-src/luau/LICENSE.txt",
		"vendor/luau0-src/luau/lua_LICENSE.txt",
		"vendor/luau0-src/LICENSE",
		"THIRD_PARTY_NOTICES.md",
		"libmimalloc-sys/c_src/mimalloc/v2/LICENSE",
		"zstd-sys/zstd/LICENSE",
	];
	for (const file of embeddedFiles) {
		fs.mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
		fs.writeFileSync(path.join(root, file), "license text");
	}
	const dependencies = names.slice(1);
	packages[0].dependencies = dependencies.map((name) => ({ name, kind: null, target: null, optional: false }));
	const metadata = {
		packages,
		workspace_root: root,
		workspace_members: [names[0]],
		resolve: {
			nodes: names.map((name) => ({
				id: name,
				deps: name === names[0] ? dependencies.map((pkg) => ({ pkg, name: pkg, dep_kinds: [{ kind: null, target: null }] })) : [],
			})),
		},
	};
	const output = licenses(metadata, root);
	assert(output.indexOf("Z-crate 1.0.0") < output.indexOf("a-crate 1.0.0"));
	assert(output.indexOf("--- LICENSE-A ---") < output.indexOf("--- LICENSE-z ---"));
	// the same output without localeCompare, so no step depends on the locale
	const original = String.prototype.localeCompare;
	try {
		String.prototype.localeCompare = () => { throw new Error("locale collation must not affect releases"); };
		assert.equal(licenses(metadata, root), output);
	} finally {
		String.prototype.localeCompare = original;
	}
});

test("each archive is deterministic, flat and has one executable first with Unix 0755", () => {
	assert.equal(crc32(Buffer.from("123456789")), 0xcbf43926);
	for (const platform of Object.values(PLATFORMS)) {
		const entries = [platform.exe, ...DOCUMENTS].map((name, index) => ({
			name,
			bytes: Buffer.from(`entry ${index}\n`),
			mode: index === 0 ? EXECUTABLE_MODE : DOCUMENT_MODE,
		}));
		const date = new Date(Date.UTC(2026, 11, 15, 12, 34, 56));
		const archive = zip(entries, date);
		assert.deepEqual(zip(entries, date), archive);
		assert.deepEqual(readZip(archive).map((entry) => entry.modified.toISOString()), entries.map(() => date.toISOString()));
		assert.notDeepEqual(zip(entries, new Date(Date.UTC(2026, 11, 16, 12, 34, 56))), archive);
		assert.deepEqual(checkArchive(archive, platform.exe).map(({ name, bytes, mode }) => ({ name, bytes, mode })), entries);

		// the binary must come first, and be the only executable
		assert.throws(() => checkArchive(zip([...entries].reverse(), date), platform.exe), /layout/);
		assert.throws(() => checkArchive(zip(entries.map((entry) => ({ ...entry, mode: DOCUMENT_MODE })), date), platform.exe), /executable modes/);

		// a changed byte in the first entry's name fails the zip's own checks
		const broken = Buffer.from(archive);
		broken[broken.indexOf(Buffer.from(platform.exe)) + platform.exe.length] ^= 1;
		assert.throws(() => readZip(broken));
	}
	assert.throws(() => zip([{ name: "folder/file", bytes: Buffer.alloc(0), mode: DOCUMENT_MODE }], new Date(Date.UTC(2026, 0, 1))), /flat/);
	assert.throws(() => zip([{ name: "file", bytes: Buffer.alloc(0), mode: DOCUMENT_MODE }], new Date(Date.UTC(1979, 11, 31))), /1980/);
});

test("release dates come from --date, SOURCE_DATE_EPOCH or the commit", () => {
	const commit = "a".repeat(40);
	assert.equal(releaseDate(commit, "2026-12-15", undefined).toISOString(), "2026-12-15T00:00:00.000Z");
	const epoch = "1797292800";
	assert.equal(releaseDate(commit, undefined, epoch).toISOString(), new Date(Number(epoch) * 1000).toISOString());
	assert.throws(() => releaseDate(commit, "not a date", undefined), /not a date/);
	assert.throws(() => releaseDate(commit, "1979-12-31", undefined), /1980/);
});

test("notes use the previous reachable release, never canary, and keep shell-looking subjects as text", () => {
	const sha = "a".repeat(40);
	for (const previous of [null, "v0.0.9"]) {
		const gitCalls = [];
		const subject = 'Support spaces $(echo data) `literal` "quotes"';
		const fakeGit = (program, argv) => {
			assert.equal(program, "git");
			gitCalls.push(argv);
			if (argv[0] === "rev-parse") return sha;
			// canary is a tag on main as well, and never a release
			if (argv[0] === "tag") return ["canary", "v0.1.0", previous].filter(Boolean).join("\n");
			return `${"c".repeat(40)}\t${subject}\n`;
		};
		const output = notes("0.1.0", fakeGit, new Map());
		assert(output.includes(`- ${subject}\n`));

		// the log covers the commits since the previous release, or all of them for the first, oldest first
		assert.deepEqual(gitCalls[2], ["log", "--format=%H%x09%s", "--reverse", previous ? "v0.0.9..v0.1.0" : "v0.1.0"]);
		for (const text of ["Installing", "Verifying", "SHA256SUMS", "gh attestation verify", "Corresponding Source", sha, "Rust 1.90.0"]) {
			assert(output.includes(text), text);
		}
	}
	assert.throws(() => sourceText("0.1.0", "short"), /full SHA/);
});

test("SOURCE.md links the exact commit and names its version, since a canary is not of its version tag's commit", () => {
	const commit = "a".repeat(40);
	const text = sourceText("0.1.0", commit);
	assert(text.includes(`The source is https://github.com/${REPOSITORY}/tree/${commit}, commit ${commit} (version v0.1.0).\n`));
	assert(text.includes(`GitHub's source archive: https://github.com/${REPOSITORY}/archive/${commit}.tar.gz\n`));
	assert.doesNotMatch(text, /refs\/tags|tree\/v0\.1\.0/);
	assert(text.includes("Git dependencies are available in their repositories at the pinned commits:"));
});

test("canary notes link the commit and list the commits since the latest release, which is never canary", () => {
	const sha = "b".repeat(40);
	const site = `https://github.com/${REPOSITORY}`;
	// the latest release and the number of commits since it
	for (const [latest, count] of [["v0.4.0", 3], [null, 1], ["v0.4.0", 0], ["v0.4.0", 52]]) {
		const gitCalls = [];
		const subjects = Array.from({ length: count }, (_, i) => `Change ${count - i} $(echo data) \`literal\``);
		const fakeGit = (program, argv) => {
			assert.equal(program, "git");
			gitCalls.push(argv);
			if (argv[0] === "tag") return (latest ? ["canary", latest, "v0.3.0"] : ["canary"]).join("\n");
			return subjects.map((subject, i) => `${i.toString(16).padStart(40, "0")}\t${subject}\n`).join("");
		};
		const output = canaryNotes(sha, "2026-11-16T01:42:09Z", fakeGit, new Map());
		assert.deepEqual(gitCalls[0], ["tag", "--merged", sha, "--sort=-version:refname"]);
		assert.deepEqual(gitCalls[1], ["log", "--format=%H%x09%s", latest ? `${latest}..${sha}` : sha]);
		assert(output.startsWith(`A build of main, not a release: it may break. Releases are at ${site}/releases.\n`));
		assert(output.includes(`- Commit: [${sha.slice(0, 10)}](${site}/commit/${sha})\n`));
		assert(output.includes("- Built: 2026-11-16 01:42 UTC\n"));
		const plural = count === 1 ? "" : "s";
		const since = latest ? `- ${count} commit${plural} since v0.4.0 ([compare](${site}/compare/v0.4.0...${sha}))` : "- 1 commit, no release yet:";
		assert(output.includes(since), since);
		// newest first as git lists them, at most 50, the rest counted
		for (const subject of subjects.slice(0, 50)) assert(output.includes(`- ${subject}\n`), subject);
		if (count > 50) assert(output.includes(`- and ${count - 50} earlier\n`) && !output.includes(`- ${subjects[50]}\n`));
		for (const name of canaryAssets()) assert(output.includes(`${site}/releases/download/canary/${name}\n`), name);
		for (const text of ["SHA256SUMS", "GPL-3.0-or-later", `${site}/tree/${sha}`, `${site}/archive/${sha}.tar.gz`]) assert(output.includes(text), text);
	}
	assert.deepEqual(canaryAssets(), ["r-engine-canary-windows-x86_64.zip", "r-engine-canary-linux-x86_64.zip", "r-engine-canary-macos-aarch64.zip"]);
	assert.throws(() => canaryNotes("short", "2026-11-16T01:42:09Z", () => ""), /full SHA/);
	assert.throws(() => canaryNotes(sha, "", () => ""), /build time/);
	assert.throws(() => canaryNotes(sha, "yesterday", () => ""), /build time/);
});

test("release and canary notes print a commit's corrected subject by its full SHA and leave the others as they are", (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-corrections-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const run = (program, argv) => command(program, argv, { cwd: root });
	const git = (...argv) => run("git", argv).trim();
	git("init", "--quiet");
	git("config", "user.name", "Release tests");
	git("config", "user.email", "release-test");
	git("commit", "--quiet", "--allow-empty", "-m", "First change");
	git("tag", "v0.0.1");
	git("commit", "--quiet", "--allow-empty", "-m", "Add a cut-off subject and \\");
	const cutOff = git("rev-parse", "HEAD");
	git("commit", "--quiet", "--allow-empty", "-m", "Second change");
	git("tag", "v0.1.0");
	git("commit", "--quiet", "--allow-empty", "-m", "yes");
	const placeholder = git("rev-parse", "HEAD");
	git("commit", "--quiet", "--allow-empty", "-m", "Third change");
	const head = git("rev-parse", "HEAD");
	const built = "2026-11-16T01:42:09Z";

	// without the file, every subject is printed as it went out
	assert.equal(corrections(root).size, 0);
	assert(notes("0.1.0", run, corrections(root)).includes("- Add a cut-off subject and \\\n- Second change\n"));
	assert(canaryNotes(head, built, run, corrections(root)).includes("- Third change\n- yes\n"));

	// with it, a corrected commit's line is its correction, kept as text, and a SHA outside the range is ignored
	fs.mkdirSync(path.join(root, "tools/release"), { recursive: true });
	const listed = { [cutOff]: "What it changed $(echo data) `literal`", [placeholder]: "What the placeholder changed", ["f".repeat(40)]: "Not a commit here" };
	fs.writeFileSync(path.join(root, CORRECTIONS), JSON.stringify(listed));
	const release = notes("0.1.0", run, corrections(root));
	assert(release.includes("- What it changed $(echo data) `literal`\n- Second change\n"));
	assert.doesNotMatch(release, /cut-off|placeholder|Not a commit here|First change|Third change/);
	const canary = canaryNotes(head, built, run, corrections(root));
	assert(canary.includes("- 2 commits since v0.1.0"));
	assert(canary.includes("- Third change\n- What the placeholder changed\n"));
	assert.doesNotMatch(canary, /- yes\n|What it changed|Not a commit here/);
});

test("the first release after the rename and the canary before it open with docs/renamed.md as a Renamed section", (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-renamed-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const run = (program, argv) => command(program, argv, { cwd: root });
	const git = (...argv) => run("git", argv).trim();
	git("init", "--quiet");
	git("config", "user.name", "Release tests");
	git("config", "user.email", "release-test");
	git("config", "core.autocrlf", "false");
	git("commit", "--quiet", "--allow-empty", "-m", "Before the rename");
	git("tag", "v0.1.0");
	const before = git("rev-parse", "HEAD");
	fs.mkdirSync(path.join(root, "docs"));
	fs.writeFileSync(path.join(root, RENAMED), "# Renamed: old is now new\r\n\r\nThe old names and the new.\r\n\r\n| Old | New |\r\n|---|---|\r\n| `old` | `new` |\r\n");
	git("add", RENAMED);
	git("commit", "--quiet", "-m", "Rename");
	const renamed = git("rev-parse", "HEAD");
	const built = "2026-11-16T01:42:09Z";
	const section = "## Renamed\n\nThe old names and the new.\n\n| Old | New |\n|---|---|\n| `old` | `new` |\n\n";
	// a canary of main after the rename, whose latest release is from before it, prints the section first
	assert(canaryNotes(renamed, built, run, new Map()).startsWith(section));
	git("tag", "v0.2.0");
	git("commit", "--quiet", "--allow-empty", "-m", "After the release");
	git("tag", "v0.3.0");

	// the first release with the file prints it first, below the title, without the file's own title
	const first = notes("0.2.0", run, new Map());
	assert(first.startsWith(`# r-engine v0.2.0\n\n${section}- Rename\n`), first.slice(0, 200));
	assert.doesNotMatch(first, /Renamed: old is now new/);
	// a release or canary whose previous release has the file, and a tree without it, carry none
	for (const output of [notes("0.3.0", run, new Map()), notes("0.1.0", run, new Map()), canaryNotes(git("rev-parse", "v0.3.0"), built, run, new Map()), canaryNotes(before, built, run, new Map())]) {
		assert.doesNotMatch(output, /## Renamed/);
	}
});

test("the corrections file is JSON data of full SHAs to one-line subjects, and the committed one corrects e6be7da", (t) => {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "r-engine-release-corrections-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	fs.mkdirSync(path.join(root, "tools/release"), { recursive: true });
	const file = path.join(root, CORRECTIONS);
	const read = (text) => {
		fs.writeFileSync(file, text);
		return corrections(root);
	};
	const sha = "a".repeat(40);
	assert.deepEqual([...read(`${String.fromCharCode(0xfeff)}{ "${sha}": "A subject" }`)], [[sha, "A subject"]]);
	// code is never run: a module or an expression is not JSON
	const ran = path.join(root, "ran");
	assert.throws(() => read(`export default (require("fs").writeFileSync(${JSON.stringify(ran)}, ""), {})`), /not valid JSON/);
	assert.throws(() => read(`({ "${sha}": "A subject" })`), /not valid JSON/);
	assert(!fs.existsSync(ran));
	assert.throws(() => read(`["${sha}"]`), /not an object/);
	assert.throws(() => read("null"), /not an object/);
	assert.throws(() => read(`{ "${sha.slice(0, 10)}": "A subject" }`), /not a full commit SHA/);
	assert.throws(() => read(`{ "${sha.toUpperCase()}": "A subject" }`), /not a full commit SHA/);
	assert.throws(() => read(`{ "${sha}": "Two\\nlines" }`), /not one line/);
	assert.throws(() => read(`{ "${sha}": " " }`), /not one line/);
	assert.throws(() => read(`{ "${sha}": 1 }`), /not one line/);
	fs.rmSync(file);
	assert.equal(corrections(root).size, 0);

	// the public commit whose `Public:` trailer was cut off at a backslash, corrected in both notes by default
	const cutOff = "e6be7da1699b181ff738784e466e97abdbe5d42d";
	const corrected = corrections().get(cutOff);
	assert.match(corrected, /^Under --native, debug\.loadmodule clones each module's cached template/);
	const fakeGit = (program, argv) => {
		if (argv[0] === "rev-parse") return sha;
		if (argv[0] === "tag") return "v0.11.0\nv0.10.0";
		return `${cutOff}\tAdd debug.loadmodule template cloning, fast JSON/env paths, and \\\n`;
	};
	for (const output of [notes("0.11.0", fakeGit), canaryNotes("b".repeat(40), "2026-11-16T01:42:09Z", fakeGit)]) {
		assert(output.includes(`- ${corrected}\n`));
		assert.doesNotMatch(output, /fast JSON\/env paths/);
	}
});

test("release workflow retains its publication boundary and pins", () => {
	const workflow = fs.readFileSync(path.join(ROOT, ".github/workflows/release.yml"), "utf8");
	const lines = workflow.split("\n");

	// the six jobs run on the public repository only
	assert.equal(lines.filter((line) => /^    if: .*repository.private/.test(line)).length, 6);

	// the publish job runs no repository code, and rust-cache / combined actions/cache@ are never used
	const publish = workflow.split(/^  publish:/m)[1];
	assert(!publish.includes("actions/checkout"));
	assert(!workflow.includes("rust-cache"));
	assert(!workflow.includes("uses: actions/cache@"));
	assert.doesNotMatch(workflow, /SCCACHE_GHA|ACTIONS_RUNTIME_TOKEN|ACTIONS_CACHE_URL|ACTIONS_RESULTS_URL/);

	// main-only release build caches never run on PRs, version-bump release commits, v* tag builds,
	// RELEASE_BUILD_CACHE=off, or clean-build; keys include runner image; r-engine's own crate is pruned before save.
	// The vendored archives cache (.cache/vendor) is SHA-256 re-verified by tools/vendor.mjs --check on every run,
	// so it may restore on release builds too, while still storing only on refs/heads/main after verification passes.
	const buildJob = workflow.replace(/\r\n/g, "\n").split(/^  build:\n/m)[1].split(/^  \S/m)[0];
	const cacheGate = "github.ref == 'refs/heads/main' && needs.version.outputs.release-commit != 'true' && vars.RELEASE_BUILD_CACHE != 'off' && !inputs.clean-build";
	assert.match(workflow, /clean-build:\r?\n\s+description:[^\r\n]+\r?\n\s+type: boolean\r?\n\s+default: false/);
	assert.match(workflow, /release-commit: \$\{\{ steps\.build-cache\.outputs\.release-commit \}\}/);
	assert.match(buildJob, /- name: Install sccache /);
	const buildSteps = buildJob.split(/^      - /m);
	const vendorSteps = buildSteps.filter((s) => /vendored archives cache/.test(s));
	assert.equal(vendorSteps.length, 2, "release build should restore and store the vendored archives cache");
	assert.match(vendorSteps[0], /continue-on-error: true/);
	assert.match(vendorSteps[0], /hashFiles\('patches\/luau\/upstream\.json', 'tools\/vendor\.mjs'\)/);
	assert.match(vendorSteps[1], /if: \$\{\{ !cancelled\(\) && github\.ref == 'refs\/heads\/main' && .*steps\.vendor-check\.outcome == 'success' \}\}/);
	assert(buildJob.indexOf("Restore the vendored archives cache") < buildJob.indexOf("node tools/vendor.mjs --check"));
	assert(buildJob.indexOf("node tools/vendor.mjs --check") < buildJob.indexOf("Store the vendored archives cache"));
	for (const step of buildSteps.filter((s) => /actions\/cache\/(restore|save)@|compile-cache\.mjs start|build-cache\.mjs --prune/.test(s) && !/vendored archives cache/.test(s))) {
		assert(step.includes(cacheGate), `cache step missing main/release-commit/kill-switch gate:\n${step}`);
	}
	assert.equal(buildJob.match(/steps\.image\.outputs\.name/g)?.length >= 4, true, "runner image must enter cache keys");
	assert(buildJob.indexOf("build-cache.mjs --prune") > 0 && buildJob.indexOf("build-cache.mjs --prune") < buildJob.indexOf("Store the compiled dependencies"));

	// the mimalloc define is spelled -D, in the workflow and in the rebuild instructions: Git Bash turns a /D value
	// in the environment into a path, and the define never reaches the compiler
	assert.match(workflow, /CXXFLAGS_x86_64_pc_windows_msvc:.*'-DMI_WIN_INIT_USE_FLS=1'/);
	assert(sourceText("0.1.0", "a".repeat(40)).includes('CXXFLAGS_x86_64_pc_windows_msvc="-DMI_WIN_INIT_USE_FLS=1"'));

	// the built Windows executable is started between the build and the packaging
	const buildStep = workflow.indexOf("run: cargo build --release --locked --bin r-engine");
	const startupStep = workflow.indexOf('run: \'"target/$TARGET/release/$BINARY" --version\'');
	const packageStep = workflow.indexOf("- name: Licenses and package");
	assert(startupStep > buildStep);
	assert(startupStep < packageStep, "startup must be checked before packaging");

	// it publishes the existing tag, never creating one
	assert(workflow.includes("--verify-tag"));
	assert(!workflow.includes('--target "$TAG"'));

	// every action is pinned to a full commit SHA
	for (const line of lines.filter((line) => line.includes("uses:"))) assert.match(line, /@[0-9a-f]{40}\b/);

	// contexts enter scripts through env, never inside a `run:` script
	let inRun = false;
	for (const line of lines) {
		if (/^        run:/.test(line)) inRun = true;
		else if (line.trim() && !/^          /.test(line)) inRun = false;
		if (inRun) assert(!line.includes("${{"), "contexts must enter scripts through env");
	}

	// the command line reads values with spaces, and rejects a name without its value
	assert.deepEqual(args(["--out", "folder with spaces"], ["out"]), { out: "folder with spaces" });
	assert.throws(() => args(["--out"], ["out"]), /incomplete/);
});

test("the canary publishes a passing run's zips as a prerelease under fixed names, and never builds, tags or becomes latest", () => {
	// Windows checkouts may have CRLF line ends
	const workflow = fs.readFileSync(path.join(ROOT, ".github/workflows/release.yml"), "utf8").replace(/\r\n/g, "\n");
	// a job's lines, up to the next job or the comment above it
	const job = (name) => workflow.split(new RegExp(`^  ${name}:\\n`, "m"))[1].split(/^  \S/m)[0];

	// the canary tag runs beside the version tags, and a scheduled run sweeps main's head every 2 hours
	assert.match(workflow, /^    tags: \['v\[0-9\]\+\.\[0-9\]\+\.\[0-9\]\+', 'canary'\]$/m);
	assert.match(workflow, /^  schedule:\n    - cron: "31 \*\/2 \* \* \*"$/m);
	// nightly runs and canary runs each share a group apart from the pushes' dry runs, and nothing is cancelled
	const group = /^  group: (.*)$/m.exec(workflow)[1];
	assert(group.startsWith("release-${{ github.event_name == 'schedule' && 'nightly' || github.event_name == 'push' && github.ref == 'refs/tags/canary' && 'canary' || "), group);
	assert.match(workflow, /^  cancel-in-progress: false$/m);

	// only a version tag reaches publish. The canary never builds: its version job finds the passing run's zips or fails
	// (--required, checked with dry-run.mjs), and build and smoke run only when it found none.
	assert.match(job("publish"), /^    if: .*github\.ref_type == 'tag' && github\.ref != 'refs\/tags\/canary' &&/m);
	assert.match(job("version"), /dry-run-date: \$\{\{ steps\.dry-run\.outputs\.run-date \}\}/);
	assert.match(job("notes"), /run: node tools\/release\/notes\.mjs --canary "\$GITHUB_SHA" --built "\$BUILT" --out/);

	const canary = job("canary");
	assert.match(canary, /^    if: .*github\.event_name == 'push' && github\.ref == 'refs\/tags\/canary' && .*needs\.version\.outputs\.dry-run != '' \}\}$/m);
	// it alone writes, and runs nothing from the repository; it attests the zips as publish does
	assert.match(canary, /^    permissions:\n      contents: write\n      id-token: write\n      attestations: write\n      actions: read #.*\n    steps:/m);
	assert.match(canary, /uses: actions\/attest-build-provenance@[0-9a-f]{40} .*\n        with:\n          subject-path: upload\/\*\.zip$/m);
	assert(!/actions\/checkout|\bnode\b|tools\//.test(canary));
	// the zips are the passing run's, under the fixed names the notes link
	assert.match(canary, /run-id: \$\{\{ needs\.version\.outputs\.dry-run \}\}/);
	const platforms = /for platform in (.*); do/.exec(canary)[1].split(" ");
	assert.deepEqual(platforms.map((platform) => `r-engine-canary-${platform}.zip`), canaryAssets());
	// the release of the existing tag, a prerelease and never latest; no tag is created or moved
	assert(!/--target|target_commitish|git push|git tag/.test(canary));
	assert.match(canary, /gh release create canary --verify-tag .*--prerelease --latest=false /);
	assert.match(canary, /gh release edit canary .*--prerelease --latest=false /);
	assert.match(canary, /BUILT: \$\{\{ needs\.version\.outputs\.dry-run-date \}\}/);
	assert(canary.includes('title="Canary (main ${GITHUB_SHA:0:10}, ${BUILT:0:10} ${BUILT:11:5}Z)"'));
	// transient GitHub 5xx on asset overwrite retries with backoff before giving up
	assert.match(canary, /for attempt in 1 2 3; do\n\s+if gh release upload canary upload\/\* --clobber -R "\$repo"; then break; fi\n\s+if \[ "\$attempt" -eq 3 \]; then exit 1; fi\n\s+sleep \$\(\(attempt \* 5\)\)\n\s+done/);
	// an existing release gets the new zips under the same names before the stale assets go and the title changes
	const order = ["gh release upload canary upload/* --clobber", "gh release delete-asset canary", "gh release edit canary"].map((text) => canary.indexOf(text));
	assert(order[0] > 0 && order[0] < order[1] && order[1] < order[2], "upload, then delete, then edit");
});

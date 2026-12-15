// A recording of NaNs and infinities is one r-object draws: `r-engine record` writes no `null` for them,
// and `r-object render` and `r-object video` take the recording while they are current.
//
//   node tests/r_object_playback.mjs <r-engine> <r-object>
//
// Not part of `cargo test`: it needs a built r-object, which is a separate repository.

import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [rEngine, rObject] = process.argv.slice(2).map((path) => resolve(path));
if (!rEngine || !rObject) {
	console.error("usage: node tests/r_object_playback.mjs <r-engine> <r-object>");
	process.exit(2);
}

// (one instance is made holding the values, so the scene file keeps them too; the rest are written to later)
const harness = `
return function()
	local nan, inf = 0 / 0, math.huge
	local gui = Instance.new("ScreenGui")
	local function frame(x)
		local made = Instance.new("Frame")
		made.Name = "Frame" .. x
		made.Position = UDim2.fromOffset(x, 20)
		made.Size = UDim2.fromOffset(60, 60)
		local padding = Instance.new("UIPadding")
		padding.Parent = made
		local child = Instance.new("ImageLabel")
		child.Size = UDim2.fromScale(1, 1)
		child.Parent = made
		local gradient = Instance.new("UIGradient")
		gradient.Parent = child
		made.Parent = gui
		return made
	end
	local function poison(made)
		made.Position = UDim2.new(nan, 0, nan, 0)
		made.Size = UDim2.new(0, 60, inf, 0)
		made.AnchorPoint = Vector2.new(nan, 0)
		made.Rotation = -inf
		made.BackgroundColor3 = Color3.new(nan, nan, nan)
		made.BackgroundTransparency = nan
		made.UIPadding.PaddingLeft = UDim.new(nan, 0)
		made.ImageLabel.SliceCenter = Rect.new(nan, 0, inf, 1)
		made.ImageLabel.UIGradient.Color = ColorSequence.new(Color3.new(nan, 0, 0))
		made.ImageLabel.UIGradient.Transparency = NumberSequence.new(nan)
	end
	local written = frame(20)
	poison(frame(100))
	gui.Parent = game:GetService("Players").LocalPlayer:WaitForChild("PlayerGui")

	local part = Instance.new("Part")
	part.Anchored = true
	part.Size = Vector3.new(4, 4, 4)
	part.Parent = workspace
	local light = Instance.new("PointLight")
	light.Parent = part
	local emitter = Instance.new("ParticleEmitter")
	emitter.Enabled = false
	emitter.Parent = part
	local born = Instance.new("Part")
	born.Name = "Born"
	born.Anchored = true
	born.Position = Vector3.new(6, 0, 0)
	born.Size = Vector3.new(nan, 1, 1)
	born.Transparency = nan
	born.Color = Color3.new(inf, 0, 0)
	born.Parent = workspace

	task.wait(0.1)
	poison(written)
	part.Size = Vector3.new(nan, inf, 1)
	part.Color = Color3.new(0, inf, 0)
	part.Transparency = nan
	part.CFrame = CFrame.new(nan, 0, 0)
	light.Brightness = inf
	light.Range = nan
	emitter.Lifetime = NumberRange.new(nan, nan)
	emitter.Speed = NumberRange.new(inf, inf)
	emitter.Size = NumberSequence.new(inf)
	emitter.Color = ColorSequence.new(Color3.new(nan, nan, nan))
	emitter.SpreadAngle = Vector2.new(nan, nan)
	emitter.Acceleration = Vector3.new(0, -inf, 0)
	emitter:Emit(inf)
	emitter:Emit(nan)
	emitter:Emit(3)
	game:GetService("Lighting").Brightness = nan
	game:GetService("Lighting").Ambient = Color3.new(nan, nan, nan)
	workspace.CurrentCamera.FieldOfView = nan
	task.wait(1)
end
`;

const dir = mkdtempSync(join(tmpdir(), "r-engine-r-object-playback-"));
const run = (exe, args) => {
	const done = spawnSync(exe, args, { cwd: dir, encoding: "utf8", timeout: 300_000 });
	if (done.status !== 0) {
		throw new Error(`${args.join(" ")}: exit ${done.status ?? done.signal}\n${done.stdout}\n${done.stderr}`);
	}
	return done.stdout;
};
let failed = false;
try {
	writeFileSync(join(dir, "harness.luau"), harness);
	run(rEngine, ["record", "--harness", "harness.luau", "--out", "record", "--seconds", "0.5", "--offline"]);
	const text = readFileSync(join(dir, "record", "playback.json"), "utf8");
	const holds = (value) => value === null || (typeof value === "object" && Object.values(value).some(holds));
	const playback = JSON.parse(text);
	const bad = [...playback.actions, ...playback.tweens, ...playback.motion].filter(holds);
	if (bad.length > 0) {
		throw new Error(`playback.json holds null:\n${bad.map((entry) => JSON.stringify(entry)).join("\n")}`);
	}
	const scene = join("record", "scene.rbxm");
	const recorded = join("record", "playback.json");
	run(rObject, ["render", scene, "--playback", recorded, "--time", "0.4", "--out", "render"]);
	run(rObject, ["video", scene, "--playback", recorded, "--duration", "0.4", "--out", "video"]);
	console.log(`ok: ${playback.actions.length} actions, no null; r-object render and r-object video took the recording`);
} catch (error) {
	failed = true;
	console.error(error.message);
} finally {
	if (process.env.R_ENGINE_TEST_KEEP) {
		console.log(`kept ${dir}`);
	} else {
		rmSync(dir, { recursive: true, force: true });
	}
}
process.exit(failed ? 1 : 0);

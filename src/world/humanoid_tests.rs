//! The Humanoid rules of humanoid.rs, as the probes it names measured them (tools/parity/probes/humanoid_*.luau run the whole of
//! them against the engine's own output; these keep each rule's shape beside the code).

use crate::{launch::Host, record::run};

/// The lines a play run's harness prints, on a client or a server: a rig with a root, anchored or free, and what its Humanoid
/// does, its events by name in the order they fire.
fn lines_of(name: &str, server: bool, source: &str) -> Vec<String> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-humanoid-{name}-{server}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let harness = dir.join("Humanoid.luau");
    std::fs::write(&harness, format!("return function(Context)
{PRELUDE}
{source}
end
")).unwrap();
    let mut words: Vec<String> = ["--harness", &harness.to_string_lossy(), "--roots", &dir.join("empty").to_string_lossy(), "--seconds", "60"].iter().map(|text| text.to_string()).collect();
    if server {
        words.extend(["--run-context".to_string(), "server".to_string()]);
    }
    let summary = run::run_only(&run::parse(&words, false).unwrap(), &Host::default()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(summary["status"], "ok", "{summary}");
    let lines: Vec<String> = summary["output"].as_array().unwrap().iter().filter(|line| line["kind"] != "missing").map(|line| line["message"].as_str().unwrap().to_string()).collect();
    assert_eq!(summary["errors"], 0, "{lines:?}");
    lines
}

const PRELUDE: &str = r#"
local S = Enum.HumanoidStateType
local Log = {}
local function Watch(H)
	for _, Event in { "Died", "StateChanged", "HealthChanged", "MoveToFinished", "Running", "FallingDown", "Ragdoll", "GettingUp", "Seated" } do
		H[Event]:Connect(function(...)
			local Args = { ... }
			for I, Value in Args do Args[I] = if typeof(Value) == "EnumItem" then Value.Name else tostring(Value) end
			table.insert(Log, `{Event}({table.concat(Args, ",")})`)
		end)
	end
end
local function Rig(Anchored, Fill)
	local Model = Instance.new("Model")
	local H = Instance.new("Humanoid")
	H.Parent = Model
	local function Part(Name)
		local X = Instance.new("Part")
		X.Name, X.Anchored, X.CanCollide, X.Position, X.Parent = Name, Anchored and Name == "HumanoidRootPart", false, Vector3.new(0, 50, 0), Model
		return X
	end
	local Root, Torso, Head = Part("HumanoidRootPart"), Part("Torso"), Part("Head")
	for _, Pair in { { "RootJoint", Root, Torso }, { "Neck", Torso, Head } } do
		local J = Instance.new("Motor6D")
		J.Name, J.Part0, J.Part1, J.Parent = Pair[1], Pair[2], Pair[3], Pair[2]
	end
	if Fill then Fill(H, Model) end
	Model.Parent = workspace
	return H, Model
end
local function Err(F, ...) return (select(2, pcall(F, ...))) end
local function Wait(Frames) for _ = 1, Frames do task.wait() end end
local function Show(Title, H)
	print(Title, table.concat(Log, " "), H:GetState().Name, H.Health)
	table.clear(Log)
end
"#;

/// TakeDamage takes off in float32 and is held to nothing, a script's Health write to 0..MaxHealth, a MaxHealth write to 0 and up;
/// each change fires HealthChanged with the value then (a MaxHealth change with the Health), and a MaxHealth write leaves Health
#[test]
fn damage_and_health_writes_are_kept_as_a_client_keeps_them() {
    let lines = lines_of("damage", false, r#"
	local H = Instance.new("Humanoid")
	Watch(H)
	H:TakeDamage(0.1) local A = H.Health
	H:TakeDamage(200) local B = H.Health
	H:TakeDamage(-500) local C = H.Health
	H.Health = -3 local D = H.Health
	H.Health = 500 local E = H.Health
	H.MaxHealth = -1 local F, G = H.Health, H.MaxHealth
	print(A == 99.9000015258789, math.round(B * 10) / 10, math.round(C * 10) / 10, D, E, F, G)
	task.wait()
	print(#Log, Log[#Log])
	print(Err(H.TakeDamage, H), Err(H.TakeDamage, H, {}), Err(H.TakeDamage, H, "x"))
	H.Health = 0 / 0
	print(H.Health ~= H.Health)
"#);
    assert_eq!(lines[0], "true -100.1 399.9 0 100 100 0");
    assert_eq!(lines[1], "6 HealthChanged(100)");
    assert_eq!(lines[2], "Argument 1 missing or nil Unable to cast Array to float Unable to cast string to float");
    assert_eq!(lines[3], "true");
}

/// A ForceField protects from the root part or an ancestor of it below the Workspace; without a root nothing does
#[test]
fn a_force_field_protects_from_the_root_up() {
    let lines = lines_of("field", false, r#"
	local function Try(Root, Place)
		local Model = Instance.new("Model")
		local H = Instance.new("Humanoid")
		H.Parent = Model
		local Part = Instance.new("Part")
		Part.Anchored, Part.Name, Part.Parent = true, if Root then "HumanoidRootPart" else "Body", Model
		Model.Parent = workspace
		local F = Instance.new("ForceField")
		F.Parent = if Place == "part" then Part elseif Place == "model" then Model elseif Place == "humanoid" then H else workspace
		H:TakeDamage(10)
		F:Destroy() Model:Destroy()
		return H.Health
	end
	print(Try(true, "model"), Try(true, "part"), Try(true, "humanoid"), Try(true, "workspace"), Try(false, "model"), Try(false, "part"))
"#);
    assert_eq!(lines, ["100 100 90 90 90 90"]);
}

/// A server kills the Humanoid of an anchored rig a frame on (Health set to 0, its joints kept) and a free one's (its joints taken
/// out first); a client kills only the one it moves, and leaves its Health below 0
#[test]
fn a_death_is_the_sides_that_moves_it_and_a_servers() {
    let source = r#"
	for _, Anchored in { true, false } do
		local H, Model = Rig(Anchored)
		Wait(3)
		Watch(H)
		H:TakeDamage(150)
		Wait(3)
		Show(if Anchored then "anchored" else "free", H)
		print(#Model.HumanoidRootPart:GetChildren(), #Model.Torso:GetChildren())
		H.Health = 50
		Wait(2)
		Show("healed", H)
		Model:Destroy()
	end
"#;
    let server = lines_of("death", true, source);
    assert_eq!(server[0], "anchored HealthChanged(-50) HealthChanged(0) FallingDown(false) Died() StateChanged(FallingDown,Dead) Dead 0");
    assert_eq!(server[1], "1 1");
    assert_eq!(server[2], "healed HealthChanged(50) HealthChanged(0) Dead 0");
    assert_eq!(server[3], "free HealthChanged(-50) HealthChanged(0) Running(0) Died() StateChanged(Running,Dead) Dead 0");
    assert_eq!(server[4], "0 0");
    let client = lines_of("death", false, source);
    assert_eq!(client[0], "anchored HealthChanged(-50) FallingDown -50");
    assert_eq!(client[1], "1 1");
    assert_eq!(client[3], "free HealthChanged(-50) Running(0) Died() StateChanged(Running,Dead) Dead -50");
    assert_eq!(client[4], "0 0");
    assert_eq!(client[5], "healed HealthChanged(50) Dead 50");
}

/// What was never seen alive does not die, one without a root does not, and the neck gone does kill (RequiresNeck)
#[test]
fn what_dies_is_what_was_seen_alive_and_what_loses_its_neck() {
    let lines = lines_of("alive", true, r#"
	local H = Rig(true, function(H) H.Health = 0 end)
	Wait(3)
	print(H:GetState().Name)
	H.Health = 50
	H.Health = 0
	Wait(2)
	print(H:GetState().Name)
	local Rootless = Instance.new("Humanoid")
	Rootless.Parent = workspace
	Rootless.Health = 50
	Rootless.Health = 0
	Wait(3)
	print(Rootless:GetState().Name)
	local Cut, Model = Rig(true)
	Wait(3)
	Model.Torso.Neck.Enabled = false
	Wait(2)
	print(Cut:GetState().Name, Cut.Health)
	local Kept, Other = Rig(true, function(H) H.RequiresNeck = false end)
	Wait(3)
	Other.Torso.Neck:Destroy()
	Wait(2)
	print(Kept:GetState().Name, Kept.Health)
	local Off = Rig(true, function(H) H:SetStateEnabled(S.Dead, false) end)
	Wait(3)
	Off.Health = 0
	Wait(2)
	print(Off:GetState().Name)
	Off:SetStateEnabled(S.Dead, true)
	Wait(2)
	print(Off:GetState().Name)
"#);
    assert_eq!(lines, ["FallingDown", "Dead", "Running", "Dead 0", "FallingDown 100", "FallingDown", "Dead"]);
}

/// Any joint the torso's list holds to the head is a neck, a ragdoll's BallSocketConstraint too: the Neck cut leaves the Humanoid
/// alive; a NoCollisionConstraint is no joint in the list, and the cut kills (humanoid_neck_kinds.luau), client and server alike (the
/// client's rig free, as a client kills only a Humanoid it moves)
#[test]
fn a_constraint_between_torso_and_head_keeps_the_neck() {
    let source = r#"
	for _, Kind in { "BallSocketConstraint", "NoCollisionConstraint" } do
		local Cut, Model = Rig(game:GetService("RunService"):IsServer(), function(_, Model)
			local J = Instance.new(Kind) :: any
			if Kind == "NoCollisionConstraint" then
				J.Part0, J.Part1 = Model.Torso, Model.Head
			else
				J.Attachment0, J.Attachment1 = Instance.new("Attachment", Model.Torso), Instance.new("Attachment", Model.Head)
			end
			J.Parent = Model.Torso
		end)
		Wait(3)
		print(Kind, #Model.Torso:GetJoints())
		Model.Torso.Neck.Enabled = false
		Wait(2)
		print(Kind, Cut:GetState() == S.Dead)
	end
"#;
    for server in [false, true] {
        let lines = lines_of("constraint-neck", server, source);
        assert_eq!(lines, ["BallSocketConstraint 3", "BallSocketConstraint false", "NoCollisionConstraint 2", "NoCollisionConstraint true"], "server {server}");
    }
}

/// ChangeState is taken at the step, the last of a frame, by a Humanoid free to move only, whatever is switched off; a birth's and
/// Sit's moves beside it
#[test]
fn a_request_is_taken_at_the_step() {
    let lines = lines_of("states", false, r#"
	local H = Rig(false)
	Watch(H)
	print(H:GetState().Name)
	Wait(2)
	Show("birth", H)
	H:SetStateEnabled(S.Physics, false)
	H:ChangeState(S.FallingDown)
	H:ChangeState(S.Physics)
	print(H:GetState().Name)
	Wait(2)
	Show("physics", H)
	H:ChangeState(S.GettingUp)
	Wait(3)
	Show("up", H)
	H.Sit = true
	Wait(2)
	H.Sit = false
	Wait(2)
	Show("sat", H)
	H:ChangeState("Nope") H:ChangeState() H:ChangeState(18.9)
	Wait(2)
	Show("none", H)
	print(Err(H.ChangeState, H, 17), Err(H.ChangeState, H, {}), Err(H.SetStateEnabled, H, "Nope", {}), Err(H.GetStateEnabled, H))
	local Held = Rig(true)
	Watch(Held)
	Wait(2)
	Held:ChangeState(S.Physics)
	Wait(2)
	Show("held", Held)
	local Loose = Instance.new("Humanoid")
	print(Loose:GetState().Name)
	Loose.EvaluateStateMachine = false
	print(Loose:GetState().Name)
	Loose:ChangeState(S.Physics)
	print(Loose:GetState().Name)
"#);
    assert_eq!(lines[0], "Running");
    assert_eq!(lines[1], "birth Running(0) Running(0) StateChanged(RunningNoPhysics,Running) Running 100");
    assert_eq!(lines[2], "Running");
    assert_eq!(lines[3], "physics Running(0) Ragdoll(true) StateChanged(Running,Physics) Physics 100");
    assert_eq!(lines[4], "up Ragdoll(false) GettingUp(true) StateChanged(Physics,GettingUp) GettingUp(false) Running(0) StateChanged(GettingUp,Running) Running 100");
    assert_eq!(lines[5], "sat Running(0) Seated(true) StateChanged(Running,Seated) Seated(false) Running(0) StateChanged(Seated,Running) Running 100");
    assert_eq!(lines[6], "none  Running 100");
    assert_eq!(lines[7], "Unable to cast double to HumanoidStateType Unable to cast Array to HumanoidStateType Unable to cast Array to bool Argument 1 missing or nil");
    assert_eq!(lines[8], "held Running(0) FallingDown(true) StateChanged(Running,FallingDown) FallingDown 100");
    assert_eq!(&lines[9..], ["None", "FallingDown", "Physics"]);
}

/// MoveTo's ends: there (true), the root moved by a script (false, at once), the root or the part gone (true), eight seconds of steps
/// (false); Move in some direction ends it without an event
#[test]
fn a_walk_ends_as_a_client_ends_it() {
    let lines = lines_of("walk", false, r#"
	local function Try(Title, Do, Frames)
		local H, Model = Rig(true)
		Wait(2)
		table.clear(Log)
		H.MoveToFinished:Connect(function(Reached) table.insert(Log, tostring(Reached)) end)
		H:MoveTo(Model.HumanoidRootPart.Position + Vector3.new(30, 0, 0))
		Wait(2)
		Do(H, Model.HumanoidRootPart, Model)
		Wait(Frames or 3)
		print(Title, table.concat(Log, " "))
		Model:Destroy()
	end
	Try("there", function(H, Root) H:MoveTo(Root.Position + Vector3.new(0.99, 40, 0)) end)
	Try("not there", function(H, Root) H:MoveTo(Root.Position + Vector3.new(1, 0, 0)) end)
	Try("moved", function(H, Root) Root.CFrame += Vector3.new(30, 0, 0) end)
	Try("not moved", function(H, Root) Root.CFrame = Root.CFrame end)
	Try("asked after", function(H, Root) Root.CFrame += Vector3.new(1, 0, 0) H:MoveTo(Vector3.zero) end)
	Try("root gone", function(H, Root) Root:Destroy() H.Parent.Torso:Destroy() end)
	Try("part gone", function(H, Root) local X = Instance.new("Part") X.Parent = workspace H:MoveTo(Vector3.zero, X) X:Destroy() end)
	Try("Move", function(H, Root) H:MoveTo(Root.Position) H:Move(Vector3.zAxis) end)
	Try("Move nowhere", function(H, Root) H:MoveTo(Root.Position) H:Move(Vector3.zero) end)
	Try("WalkToPoint", function(H, Root) H.WalkToPoint = Root.Position end)
	Try("time", function() end, 477)
	Try("more time", function() end, 479)
	local H = Instance.new("Humanoid")
	local X = Instance.new("Part")
	X.CFrame = CFrame.new(5, 0, 5)
	print(Err(H.MoveTo, H), Err(H.MoveTo, H, "a"), Err(H.MoveTo, H, "a", 5))
	H:MoveTo(Vector3.new(1, 2, 3), X)
	print(H.WalkToPoint, H.WalkToPart == X)
	H:MoveTo(Vector3.new(1, 2, 3), workspace)
	print(H.WalkToPoint, H.WalkToPart)
"#);
    assert_eq!(
        lines[..12],
        ["there true", "not there ", "moved false", "not moved ", "asked after false", "root gone true", "part gone true", "Move ", "Move nowhere true", "WalkToPoint true", "time ", "more time false"]
    );
    assert_eq!(lines[12], "Argument 1 missing or nil Unable to cast string to Vector3 Unable to cast value to Object");
    assert_eq!(lines[13], "-4, 2, -2 true");
    assert_eq!(lines[14], "1, 2, 3 nil");
}

/// RootPart is found by name under the Humanoid's parent, the torso's as the rig's type names it; a clone leaves out what a place
/// does not save
#[test]
fn the_root_is_found_by_name_and_a_clone_leaves_out_what_is_not_saved() {
    let lines = lines_of("root", false, r#"
	local function Root(Name, Rig)
		local Holder = Instance.new("Folder")
		local H = Instance.new("Humanoid")
		H.RigType = Enum.HumanoidRigType[Rig]
		H.Parent = Holder
		local X = Instance.new("Part")
		X.Name, X.Parent = Name, Holder
		return H.RootPart == X
	end
	print(Root("HumanoidRootPart", "R15"), Root("Torso", "R6"), Root("Torso", "R15"), Root("UpperTorso", "R15"), Root("UpperTorso", "R6"), Root("Head", "R6"))
	local H = Instance.new("Humanoid")
	H.Sit, H.PlatformStand, H.WalkToPoint, H.MaxHealth, H.Health = true, true, Vector3.one, 300, 250
	H:SetStateEnabled(S.Jumping, false)
	local C = H:Clone()
	print(C.Sit, C.PlatformStand, C.WalkToPoint, C.MaxHealth, C.Health, C:GetStateEnabled(S.Jumping))
"#);
    assert_eq!(lines, ["true true false true false false", "false false 0, 0, 0 300 250 true"]);
}


/// Move's direction: none for a NaN or an infinite component or a squared length of 1e-5 or less, each component held to 1e6, a
/// float32 unit; relative to a camera, x to the right of its flattened look, -z along it, y dropped, none for a vertical look
#[test]
fn a_move_direction_is_the_unit_a_client_makes() {
    use glam::Vec3;
    let unit = |v| super::walk_input(v, false).direction;
    assert_eq!(unit(Vec3::new(2.0, 0.0, 0.0)), Vec3::X);
    assert_eq!(unit(Vec3::new(3.0, 0.0, 4.0)), Vec3::new(0.6, 0.0, 0.8));
    assert_eq!(unit(Vec3::new(0.0, -3.0, 0.0)), Vec3::NEG_Y);
    assert_eq!(unit(Vec3::new(0.003162, 0.0, 0.0)), Vec3::ZERO);
    assert_eq!(unit(Vec3::new(0.0031623, 0.0, 0.0)), Vec3::X);
    assert_eq!(unit(Vec3::new(f32::NAN, 0.0, 0.0)), Vec3::ZERO);
    assert_eq!(unit(Vec3::new(f32::INFINITY, 0.0, 0.0)), Vec3::ZERO);
    // (held to 1e6 each: the y of 1e30 and 0.001 is 0.001 / 1e6)
    // (the sim: 0.707106829 each, a bit above 1/sqrt 2)
    let above = f32::from_bits(std::f32::consts::FRAC_1_SQRT_2.to_bits() + 1);
    assert_eq!(super::walk_input(Vec3::new(1.0, 1.0, 0.0), true).direction, Vec3::new(above, above, 0.0));
    assert_eq!(unit(Vec3::new(4e6, 4e6 / 3.0, 0.0)), Vec3::new(above, above, 0.0));
    assert_eq!(unit(Vec3::new(1e30, 0.001, 0.0)).y.to_bits(), 1.000_000_1e-9_f32.to_bits());
    let turned = super::camera_turned;
    // (a quarter turn to the left: forward is -x)
    let look = Vec3::new(-1.0, 0.0, 4.371_139e-8);
    assert_eq!(turned(look, Vec3::NEG_Z), look);
    assert_eq!(turned(look, Vec3::X), Vec3::new(-4.371_139e-8, 0.0, -1.0));
    assert_eq!(turned(look, Vec3::Y), Vec3::ZERO);
    assert_eq!(turned(Vec3::NEG_Y, Vec3::NEG_Z), Vec3::ZERO);
    // (looking down past the vertical, a hair toward +z: forward is +z, and a zero stays +0)
    let down = turned(Vec3::new(0.0, -1.0, 4.371_139e-8), Vec3::NEG_Z);
    assert_eq!((down.x.to_bits(), down.z), (0, 1.0));
}

/// Move sets MoveDirection in the call for a Humanoid in the DataModel, MoveTo and a new WalkToPoint set it to none, a clone starts
/// without it; a Jump write is taken at the step by a free rig (Jumping, then Freefall, Jump false) and held by an anchored one;
/// Torso reads the root, the legs the rig's parts, and a write changes nothing
#[test]
fn move_jump_and_the_legacy_limbs_read_as_a_client_reads_them() {
    let lines = lines_of("move", false, r#"
	local function D(H) return tostring(H.MoveDirection) end
	local Loose = Instance.new("Humanoid")
	Loose:Move(Vector3.xAxis)
	local Placed = Instance.new("Humanoid")
	Placed.Parent = game:GetService("ReplicatedStorage")
	Placed:Move(Vector3.new(0, 0, -2))
	local Clone = Placed:Clone()
	print(D(Loose), D(Placed), D(Clone))
	Placed:MoveTo(Vector3.one)
	local AfterMoveTo = D(Placed)
	Placed:Move(Vector3.xAxis)
	Placed.WalkToPoint = Vector3.new(7, 0, 0)
	print(AfterMoveTo, D(Placed))
	local Free, FreeModel = Rig(false)
	local Held = Rig(true)
	Wait(3)
	Watch(Free)
	Free.Jump, Held.Jump = true, true
	Wait(1)
	print(table.concat(Log, " "), Free.Jump, Held.Jump, Held:GetState().Name)
	table.clear(Log)
	local Left = Instance.new("Part")
	Left.Name, Left.Parent = "Left Leg", FreeModel
	Free.Torso = Left
	print(Free.Torso.Name, Free.LeftLeg == Left, Free.RightLeg, Err(function() Free.LeftLeg = Instance.new("Folder") end))
"#);
    assert_eq!(lines[0], "0, 0, 0 0, 0, -1 0, 0, 0");
    assert_eq!(lines[1], "0, 0, 0 0, 0, 0");
    assert_eq!(lines[2], "Running(0) StateChanged(Running,Jumping) false true FallingDown");
    assert!(lines[3].starts_with("HumanoidRootPart true nil ") && lines[3].ends_with("Expected BasePart got Folder for Humanoid.LeftLeg."), "{}", lines[3]);
}

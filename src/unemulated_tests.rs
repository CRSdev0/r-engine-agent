//! Members the engine does not emulate report themselves (docs/engine.md "Parity first"): the first use of each (in
//! `--unemulated error`, every use) writes an Output line of kind `missing` with the script's position, and `r-engine run` / `r-engine record` summaries list them all (`unemulated`:
//! member, count, first position). Each test runs a harness as `r-engine run` does (record::run).

use std::path::PathBuf;

use serde_json::{Value as Json, json};

use crate::{
    launch::Host,
    record::run::{self, RecordArgs},
};

/// A scratch folder of its own for a test, with an empty project folder in it
#[inline(never)]
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-unemulated-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    dir
}

/// The arguments of `r-engine run` (or `r-engine record` with `--out`) of `harness` (named `name`, mounted at
/// ReplicatedStorage.RInterfaceFixtures.<name>) for 0.2 s with no project, and `extra`
#[inline(never)]
fn args(dir: &std::path::Path, name: &str, harness: &str, extra: &[&str]) -> RecordArgs {
    let file = dir.join(format!("{name}.luau"));
    std::fs::write(&file, harness).unwrap();
    let mut words: Vec<String> = ["--harness", &file.to_string_lossy(), "--roots", &dir.join("empty").to_string_lossy(), "--seconds", "0.2"].iter().map(|s| s.to_string()).collect();
    words.extend(extra.iter().map(|s| s.to_string()));
    run::parse(&words, false).unwrap()
}

/// `r-engine run` of `harness`: its summary
#[inline(never)]
fn run_harness(name: &str, harness: &str, extra: &[&str]) -> Json {
    let dir = scratch(name);
    let summary = run::run_only(&args(&dir, name, harness, extra), &Host::default()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    summary
}

/// The summary's output lines of kind `missing`, as `message @ trace`
#[inline(never)]
fn missing_lines(summary: &Json) -> Vec<String> {
    summary["output"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line["kind"] == "missing")
        .map(|line| format!("{} @ {}", line["message"].as_str().unwrap(), line["trace"].as_str().unwrap_or("-")))
        .collect()
}

/// The summary's other output lines, as `kind: message`
#[inline(never)]
fn other_lines(summary: &Json) -> Vec<String> {
    summary["output"].as_array().unwrap().iter().filter(|line| line["kind"] != "missing").map(|line| format!("{}: {}", line["kind"].as_str().unwrap(), line["message"].as_str().unwrap())).collect()
}

/// A reflected method nothing implements that returns nothing (Humanoid:RemoveAccessories) changes nothing and says so: its
/// first call writes a `missing` line naming the script's line, and the summary lists it with every call counted and the
/// first call's position
#[test]
fn an_unimplemented_method_reports_its_first_call_and_counts_the_rest() {
    let summary = run_harness(
        "RemoveAccessories",
        r##"return function(Context)
	local Humanoid = Instance.new("Humanoid")
	print(select("#", Humanoid:RemoveAccessories()), Humanoid.Health)
	for _ = 1, 2 do
		Humanoid:RemoveAccessories()
	end
end
"##,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 0);
    assert_eq!(missing_lines(&summary), ["Humanoid.RemoveAccessories is not emulated @ ReplicatedStorage.RInterfaceFixtures.RemoveAccessories:3"]);
    assert_eq!(other_lines(&summary), ["print: 0 100"]);
    assert_eq!(summary["unemulated"], json!([{ "member": "Humanoid.RemoveAccessories", "count": 3, "first": "ReplicatedStorage.RInterfaceFixtures.RemoveAccessories:3" }]));
}

/// An unemulated method answers a value of the type the reflection says it returns, a new one each call, and reports itself as before;
/// one value, nil, where the type fixes none, and no value for a Tuple and for nothing (measured: tools/parity/probes/stand_ins.luau).
#[test]
fn an_unemulated_method_answers_a_value_of_its_type() {
    let summary = run_harness(
        "Types",
        r##"return function(Context)
	local function Is(Expected, ...)
		local Values = {}
		for Index = 1, select("#", ...) do
			local Value = select(Index, ...)
			table.insert(Values, `{typeof(Value)} {if type(Value) == "table" then #Value else tostring(Value)}`)
		end
		assert(table.concat(Values, ", ") == Expected, `{table.concat(Values, ", ")}, not {Expected}`)
	end
	local Humanoid, Analyzer, Terrain = Instance.new("Humanoid"), Instance.new("AudioAnalyzer"), workspace.Terrain
	Is("boolean false", Humanoid:HasStatus(Enum.Status.Poison))
	Is("string ", game:GetService("ModerationService"):CreateReviewableContentKey("x"))
	Is("table 0", Analyzer:GetSpectrum())
	Is("table 0", Instance.new("Part"):GetTouchingParts())
	Is("EnumItem Enum.AccessoryType.Unknown", game:GetService("AvatarEditorService"):GetAccessoryType(Enum.AvatarAssetType.Hat))
	Is("Vector3 0, 0, 0", Humanoid:GetMoveVelocity())
	Is("Vector2 0, 0", Instance.new("ScrollingFrame"):GetScrollVelocity())
	Is("UDim2 {0, 0}, {0, 0}", Instance.new("UIDragDetector"):GetReferencePosition())
	Is("CFrame 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1", game:GetService("VRService"):GetUserCFrame(Enum.UserCFrame.Head))
	assert(Instance.new("AudioRecorder"):GetTemporaryContent().SourceType == Enum.ContentSourceType.None)
	-- a class a script can make: new, named as it, without a parent; each call's own
	local Region = Region3int16.new(Vector3int16.new(), Vector3int16.new(1, 1, 1))
	local First, Second = Terrain:CopyRegion(Region), Terrain:CopyRegion(Region)
	assert(First.ClassName == "TerrainRegion" and First.Name == "TerrainRegion" and First.Parent == nil and First ~= Second)
	First.Parent = workspace
	assert(Analyzer:GetSpectrum() ~= Analyzer:GetSpectrum())
	-- a connection nothing fires
	local Drag = Instance.new("DragDetector")
	local One, Two = Drag:AddConstraintFunction(1, function() error("fired") end), Drag:AddConstraintFunction(1, function() end)
	Is("RBXScriptConnection Connection", One)
	assert(One ~= Two and One.Connected and Two.Connected)
	One:Disconnect()
	assert(not One.Connected and Two.Connected)
	-- nothing the type fixes: one nil; a Tuple and nothing: no value
	Is("nil nil", game:GetService("UserInputService"):GetDeviceGravity())
	Is("nil nil", Instance.new("TextChannel"):DisplaySystemMessage("x"))
	Is("", Terrain:GetWaterCell(1, 1, 1))
	Is("", Humanoid:RemoveAccessories())
	-- switched off in Roblox: no script has its value
	Is("", Instance.new("AudioStreamReader"):Read(1))
	Is("", game:GetService("AssetService"):CreateTextureAsync({}))
end
"##,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 0, "{summary}");
    assert!(other_lines(&summary).is_empty(), "{summary}");
    let counts: std::collections::HashMap<&str, u64> =
        summary["unemulated"].as_array().unwrap().iter().map(|entry| (entry["member"].as_str().unwrap(), entry["count"].as_u64().unwrap())).collect();
    assert_eq!(counts.len(), 18, "{summary}");
    assert_eq!((counts["AudioAnalyzer.GetSpectrum"], counts["DragDetector.AddConstraintFunction"], counts["Terrain.CopyRegion"]), (3, 2, 2));
    assert_eq!(counts["AssetService.CreateTextureAsync"], 1);
}

/// An unemulated method that waits answers at the next frame's start, after the render step and before wait()'s threads, where time() is
/// the last frame's still (measured in a 0.747 client), called with `:` and through pcall, and in the order of the calls; a thread that
/// cannot yield is refused and the call reports nothing; the exceptions answer at once.
#[test]
fn an_unemulated_async_method_answers_a_frame_later() {
    let summary = run_harness(
        "Waits",
        r##"return function(Context)
	local RunService, Avatars, Badges = game:GetService("RunService"), game:GetService("AvatarEditorService"), game:GetService("BadgeService")
	local Frame, Place = 0, "start"
	for _, Name in { "PreRender", "PreAnimation", "Heartbeat" } do
		RunService[Name]:Connect(function()
			Place = Name
			if Name == "Heartbeat" then
				Frame += 1
			end
		end)
	end
	task.wait()
	-- from task.wait's resumptions: the next frame's start
	local Order = {}
	for Index = 1, 3 do
		task.spawn(function()
			local Began, At = Frame, time()
			local Rules = Avatars:GetAvatarRulesAsync()
			assert(typeof(Rules) == "table" and Frame == Began + 1 and Place == "PreRender" and time() == At, `{Frame - Began} {Place} {time() - At}`)
			table.insert(Order, Index)
		end)
	end
	RunService.Heartbeat:Wait()
	assert(#Order == 0)
	task.wait()
	assert(table.concat(Order) == "123", table.concat(Order))
	-- every kind of answer, nothing included
	local function Waits(Expected, Method, ...)
		local Began = Frame
		local Results = table.pack(pcall(Method, ...))
		assert(Results[1] and Results.n == 2 and typeof(Results[2]) == Expected and Frame > Began, `{Results.n} {typeof(Results[2])} {Frame - Began} {tostring(Results[2])}`)
	end
	Waits("Instance", Avatars.ConformToAvatarRulesAsync, Avatars, Instance.new("HumanoidDescription"))
	Waits("Instance", Avatars.ConformToAvatarRules, Avatars, Instance.new("HumanoidDescription"))
	Waits("boolean", game:GetService("MarketplaceService").PlayerOwnsBundleAsync, game:GetService("MarketplaceService"), game:GetService("Players").LocalPlayer, 1)
	Waits("nil", game:GetService("GroupService").GetAlliesAsync, game:GetService("GroupService"), 1)
	Waits("EnumItem", Instance.new("VideoPlayer").LoadAsync, Instance.new("VideoPlayer"))
	local Began = Frame
	assert(select("#", game:GetService("SocialService"):PromptFeedbackSubmissionAsync()) == 0 and Frame > Began)
	-- a thread that is cancelled meanwhile stays so
	local Cancelled = task.spawn(function()
		Avatars:GetAvatarRulesAsync()
		error("resumed")
	end)
	task.cancel(Cancelled)
	-- a thread that cannot yield
	local Held = setmetatable({}, { __index = function(_, Name)
		return table.pack(pcall(game:GetService("InsertService")[Name], game:GetService("InsertService"), "x", 0))
	end })
	local Refused = Held.GetFreeModelsAsync
	assert(not Refused[1] and Refused[2] == "thread is not yieldable", tostring(Refused[2]))
	-- what a client answers in the call
	local At = Frame
	local Once = setmetatable({}, { __index = function()
		return { Badges:IsLegal(1), game:GetService("PointsService"):GetPointBalance(1), game:GetService("Chat"):CanUserChatAsync(1), typeof(game:GetService("SceneAnalysisService"):GetAudioMemoryAsync()) }
	end })
	local Answers = Once.x
	assert(Answers[1] == false and Answers[2] == 0 and Answers[3] == false and Answers[4] == "table" and Frame == At)
	task.wait()
end
"##,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 0, "{summary}");
    assert!(other_lines(&summary).is_empty(), "{summary}");
    let members: Vec<&str> = summary["unemulated"].as_array().unwrap().iter().map(|entry| entry["member"].as_str().unwrap()).collect();
    assert!(members.contains(&"AvatarEditorService.GetAvatarRulesAsync") && !members.contains(&"InsertService.GetFreeModelsAsync"), "{members:?}");
    assert_eq!(summary["unemulated"][0], json!({ "member": "AvatarEditorService.GetAvatarRulesAsync", "count": 4, "first": "ReplicatedStorage.RInterfaceFixtures.Waits:18" }));
}

/// What a Humanoid does that only physics decides reports itself, in a read, a request and a walk (world/humanoid.rs): health,
/// death and the states a script asks for do not, and neither does a Humanoid nothing has to move
#[test]
fn what_physics_decides_of_a_humanoid_reports_itself() {
    let summary = run_harness(
        "Physics",
        r#"return function(Context)
	local function Rig(Anchored)
		local Model = Instance.new("Model")
		local Humanoid = Instance.new("Humanoid")
		Humanoid.Parent = Model
		local Root = Instance.new("Part")
		Root.Name, Root.Anchored, Root.Position, Root.Parent = "HumanoidRootPart", Anchored, Vector3.new(0, 50, 0), Model
		Model.Parent = workspace
		task.wait() task.wait()
		return Humanoid
	end
	local Held = Rig(true)
	Held:ChangeState(Enum.HumanoidStateType.Jumping)
	Held:MoveTo(Vector3.new(90, 0, 0))
	Held:TakeDamage(500)
	task.wait() task.wait()
	print(Held:GetState().Name, Held.Health)
	local Free = Rig(false)
	Free:MoveTo(Free.RootPart.Position)
	Free:ChangeState(Enum.HumanoidStateType.Physics)
	task.wait() task.wait()
	print(Free:GetState().Name)
	Free:ChangeState(Enum.HumanoidStateType.Running)
	task.wait() task.wait()
	print(Free:GetState().Name)
	Free:ChangeState(Enum.HumanoidStateType.Jumping)
	Free:MoveTo(Vector3.new(90, 0, 0))
end
"#,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(other_lines(&summary), ["print: FallingDown -400", "print: Physics", "print: Running"], "{summary}");
    assert_eq!(
        missing_lines(&summary),
        [
            "Humanoid.GetState (a state physics decides) is not emulated @ ReplicatedStorage.RInterfaceFixtures.Physics:25",
            "Humanoid.ChangeState (a state physics decides) is not emulated @ ReplicatedStorage.RInterfaceFixtures.Physics:26",
            "Humanoid.MoveTo (the walk) is not emulated @ ReplicatedStorage.RInterfaceFixtures.Physics:27",
        ]
    );
}

/// Workspace:GetNumAwakeParts is the count physics keeps: without physics it answers 0 and reports itself in the words of the
/// Humanoid states physics decides; with physics it counts the falling part and reports nothing (a playing client's and its
/// server's views: loopback_session_tests.rs)
#[test]
fn the_awake_count_reports_itself_without_physics() {
    let harness = r#"return function(Context)
	local Part = Instance.new("Part")
	Part.Position = Vector3.new(0, 50, 0)
	Part.Parent = workspace
	task.wait() task.wait()
	print(workspace:GetNumAwakeParts())
	print(workspace:GetNumAwakeParts())
end
"#;
    let summary = run_harness("AwakeCount", harness, &[]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(other_lines(&summary), ["print: 0", "print: 0"], "{summary}");
    assert_eq!(missing_lines(&summary), ["Workspace.GetNumAwakeParts (the count physics keeps) is not emulated @ ReplicatedStorage.RInterfaceFixtures.AwakeCount:6"]);
    assert_eq!(
        summary["unemulated"],
        json!([{ "member": "Workspace.GetNumAwakeParts (the count physics keeps)", "count": 2, "first": "ReplicatedStorage.RInterfaceFixtures.AwakeCount:6" }])
    );
    let summary = run_harness("AwakeCountPhysics", harness, &["--physics", "on"]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(other_lines(&summary), ["print: 1", "print: 1"], "{summary}");
    assert!(missing_lines(&summary).is_empty() && summary.get("unemulated").is_none(), "{summary}");
}

/// A run that uses nothing unemulated has no `missing` line and no `unemulated` key: its summary is as it was
#[test]
fn a_clean_run_lists_nothing() {
    let summary = run_harness(
        "Clean",
        r#"return function(Context)
	local Part = Instance.new("Part")
	Part.Parent = workspace
	game:GetService("ContextActionService"):UnbindAction("none")
	game:GetService("AnalyticsService"):LogCustomEvent(nil, "event")
	game:GetService("Players").LocalPlayer:Move(Vector3.new(1, 0, 0))
	print(Part.Name)
end
"#,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    // (AnalyticsService warns as a 0.747 client does: tools/parity/probes/arg_checks.luau; so does Player:Move without a character,
    // as on a 0.749 client: tools/parity/probes/loopback/player_move.luau)
    assert_eq!(other_lines(&summary), [
        "warn: AnalyticsService can only be executed on the game server.",
        "warn: Player:Move called, but player currently has no character.",
        "print: Part",
    ]);
    assert!(missing_lines(&summary).is_empty(), "{summary}");
    let keys: Vec<&str> = summary.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["duration", "errors", "fps", "frames", "harness", "mode", "output", "status"]);
}

/// Methods the engine registered as doing nothing where a client does something a script can see report themselves now (a
/// stub in the engine's Luau, at the script's line, not the stub's), and the list orders the most used first, then by member;
/// Humanoid:Move is emulated (world/humanoid.rs: a loose Humanoid's changes nothing) and reports nothing
#[test]
fn stubs_that_do_nothing_report_themselves() {
    let summary = run_harness(
        "Stubs",
        r#"return function(Context)
	local Humanoid = Instance.new("Humanoid")
	Humanoid:Move(Vector3.zero)
	Humanoid:BuildRigFromAttachments()
	local StarterGui = game:GetService("StarterGui")
	StarterGui:SetCoreGuiEnabled(Enum.CoreGuiType.All, false)
	StarterGui:SetCoreGuiEnabled(Enum.CoreGuiType.Chat, false)
	game:GetService("Stats"):GetTotalMemoryUsageMb()
	game:GetService("MarketplaceService"):PromptProductPurchase(game:GetService("Players").LocalPlayer, 1)
end
"#,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    let at = |line: u32| format!("ReplicatedStorage.RInterfaceFixtures.Stubs:{line}");
    assert_eq!(
        summary["unemulated"],
        json!([
            { "member": "Humanoid.BuildRigFromAttachments", "count": 1, "first": at(4) },
            { "member": "MarketplaceService.PromptProductPurchase", "count": 1, "first": at(9) },
            { "member": "Stats.GetTotalMemoryUsageMb", "count": 1, "first": at(8) },
        ])
    );
}

/// A `missing` line is the engine's, not a script's: LogService.MessageOut never gets it and GetLogHistory does not hold it,
/// and it counts as no error
#[test]
fn a_missing_line_is_not_logged_to_scripts() {
    let summary = run_harness(
        "Logged",
        r#"return function(Context)
	local LogService = game:GetService("LogService")
	local Seen = {}
	LogService.MessageOut:Connect(function(Message) table.insert(Seen, Message) end)
	Instance.new("Humanoid"):RemoveAccessories()
	task.wait(0.05)
	local History = 0
	for _, Entry in LogService:GetLogHistory() do
		if string.find(Entry.message, "not emulated", 1, true) then History += 1 end
	end
	print(#Seen, History)
end
"#,
        &[],
    );
    assert_eq!(other_lines(&summary), ["print: 0 0"], "{summary}");
    assert_eq!(summary["errors"], 0);
    assert_eq!(missing_lines(&summary).len(), 1);
}

/// `r-engine record` writes the same list into summary.json (and its status line counts them)
#[test]
fn a_recording_lists_the_unemulated_members_too() {
    let dir = scratch("record");
    let out = dir.join("out");
    let harness = "return function(Context)\n\tInstance.new(\"Humanoid\"):RemoveAccessories()\nend\n";
    let args = args(&dir, "Recorded", harness, &["--out", &out.to_string_lossy()]);
    let summary = run::record(&args, &Host::default()).unwrap();
    let written: Json = serde_json::from_str(&std::fs::read_to_string(out.join("summary.json")).unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let expected = json!([{ "member": "Humanoid.RemoveAccessories", "count": 1, "first": "ReplicatedStorage.RInterfaceFixtures.Recorded:2" }]);
    assert_eq!(summary["unemulated"], expected, "{summary}");
    assert_eq!(written["unemulated"], expected);
}

/// The offline player's own answers stay quiet, Player's Async group methods as the older ones (public issue 19: a live game's
/// server asks IsInGroupAsync and GetRankInGroupAsync as the player joins, and r-engine raised "IsInGroupAsync is not a valid member
/// of Player" on both sides): the answers of a player in no group, no error, no `missing` line and no `unemulated` list
#[test]
fn the_offline_players_group_answers_stay_quiet_on_both_sides() {
    let summary = crate::loopback_tests::run_pair(
        "groups",
        r#"return {
	Server = function(Context)
		game:GetService("Players").CharacterAutoLoads = false
		game:GetService("Players").PlayerAdded:Connect(function(Player)
			print("server", Player:IsInGroupAsync(7), Player:GetRankInGroupAsync(7), Player:GetRoleInGroupAsync(7), Player:IsInGroup(7))
		end)
	end,
	Client = function(Context)
		local Player = game:GetService("Players").LocalPlayer
		print("client", Player:IsInGroupAsync(7), Player:GetRankInGroupAsync(7), Player:GetRoleInGroupAsync(7), Player:GetRankInGroup(7))
	end,
}
"#,
        None,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 0, "{summary}");
    let mut printed = other_lines(&summary);
    crate::sort::ord(&mut printed);
    assert_eq!(printed, ["print: client false 0 Guest 0", "print: server false 0 Guest false"], "{summary}");
    assert!(missing_lines(&summary).is_empty(), "{summary}");
    assert!(summary.get("unemulated").is_none(), "{summary}");
}

/// A loopback run's summary holds both sides' members: the server's use (its line forwarded into the one output list, with
/// its side) and the client's
#[test]
fn a_loopback_run_lists_both_sides() {
    let summary = crate::loopback_tests::run_pair(
        "unemulated",
        r#"return {
	Server = function(Context)
		game:GetService("Players").CharacterAutoLoads = false
		Instance.new("Humanoid"):RemoveAccessories()
	end,
	Client = function(Context)
		local Humanoid = Instance.new("Humanoid")
		Humanoid:RemoveAccessories()
		Humanoid:RemoveAccessories()
		game:GetService("Stats"):GetTotalMemoryUsageMb()
	end,
}
"#,
        None,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    let sides: Vec<String> = summary["output"].as_array().unwrap().iter().filter(|line| line["kind"] == "missing").map(|line| format!("{} {}", line["side"].as_str().unwrap(), line["message"].as_str().unwrap())).collect();
    assert_eq!(sides, ["server Humanoid.RemoveAccessories is not emulated", "client Humanoid.RemoveAccessories is not emulated", "client Stats.GetTotalMemoryUsageMb is not emulated"]);
    let list = summary["unemulated"].as_array().unwrap();
    assert_eq!(list[0]["member"], "Humanoid.RemoveAccessories");
    assert_eq!(list[0]["count"], 3);
    assert_eq!(list[1], json!({ "member": "Stats.GetTotalMemoryUsageMb", "count": 1, "first": "ReplicatedStorage.RInterfaceFixtures.unemulated:10" }));
}

/// Stand-ins for what a client fetches from the web (another account's name, an avatar, a badge) answer as before and report
/// themselves; a teleport setting is kept
#[test]
fn stand_ins_report_themselves() {
    let summary = run_harness(
        "Standins",
        r#"return function(Context)
	local Players = game:GetService("Players")
	local Description = Players:GetHumanoidDescriptionFromOutfitId(1)
	local Model = Players:CreateHumanoidModelFromUserId(1)
	print(Description.ClassName, Model:FindFirstChildOfClass("Humanoid") ~= nil, Players:GetNameFromUserIdAsync(123456789))
	local Teleport = game:GetService("TeleportService")
	Teleport:SetTeleportSetting("Key", 1)
	print(Teleport:GetTeleportSetting("Key"))
	game:GetService("BadgeService"):GetBadgeInfoAsync(1)
end
"#,
        &[],
    );
    assert_eq!(other_lines(&summary), ["print: HumanoidDescription true User123456789", "print: 1"], "{summary}");
    let at = |line: u32| format!("ReplicatedStorage.RInterfaceFixtures.Standins:{line}");
    assert_eq!(
        summary["unemulated"],
        json!([
            { "member": "BadgeService.GetBadgeInfoAsync", "count": 1, "first": at(9) },
            { "member": "Players.CreateHumanoidModelFromUserId", "count": 1, "first": at(4) },
            { "member": "Players.GetHumanoidDescriptionFromOutfitId", "count": 1, "first": at(3) },
            { "member": "Players.GetNameFromUserIdAsync", "count": 1, "first": at(5) },
        ])
    );
}

/// A server run has no client: FireClient, FireAllClients to a game with players and InvokeClient report themselves (at the
/// script's line, under pcall too), and FireAllClients with no player reaches no one, as in a client, so it stays quiet
#[test]
fn a_server_runs_remotes_to_clients_report_themselves() {
    let summary = run_harness(
        "Server",
        r#"return function(Context)
	local Players = game:GetService("Players")
	local Remote = Instance.new("RemoteEvent") Remote.Parent = game:GetService("ReplicatedStorage") -- (a parentless one does nothing)
	Remote:FireAllClients(1)
	local Player = Context.Join()
	Remote:FireClient(Player, 2)
	Remote:FireAllClients(3)
	local Function = Instance.new("RemoteFunction") Function.Parent = game:GetService("ReplicatedStorage")
	task.spawn(function() print(pcall(Function.InvokeClient, Function, Player, 1)) end)
	task.wait(0.05)
	Player.Parent = nil
	task.wait(0.05)
end
"#,
        &["--run-context", "server"],
    );
    assert_eq!(other_lines(&summary), ["print: false Player Player disconnected during remote call to ReplicatedStorage.RemoteFunction"], "{summary}");
    let at = |line: u32| format!("ReplicatedStorage.RInterfaceFixtures.Server:{line}");
    assert_eq!(
        summary["unemulated"],
        json!([
            { "member": "RemoteEvent.FireAllClients", "count": 1, "first": at(7) },
            { "member": "RemoteEvent.FireClient", "count": 1, "first": at(6) },
            { "member": "RemoteFunction.InvokeClient", "count": 1, "first": at(9) },
        ])
    );
}

/// SecurityCapabilities.fromCurrent answers a game script's set, measured in a playing client and a server, and stays quiet
/// there; a plugin's set (the edit run context) was not measured, so there it answers the same set and reports itself. A
/// ReflectionService filter by a SecurityCapabilities value filters quietly (an empty set lists the 157 classes that need no
/// capability, as a 0.747 client does)
#[test]
fn security_capabilities_from_current_reports_itself_in_the_edit_context() {
    let harness = r#"return function(Context)
	local Current = SecurityCapabilities.fromCurrent()
	print(Current:Contains(Enum.SecurityCapability.RunClientScript), Current:Contains(Enum.SecurityCapability.Plugin))
end
"#;
    let play = run_harness("FromCurrentPlay", harness, &[]);
    assert_eq!(play["status"], "ok", "{play}");
    assert!(missing_lines(&play).is_empty(), "{play}");
    assert_eq!(other_lines(&play), ["print: true false"]);
    let filtered = run_harness(
        "SecurityFilter",
        r#"return function(Context)
	local Reflection = game:GetService("ReflectionService")
	print(#Reflection:GetClasses({ Security = SecurityCapabilities.new() }), #Reflection:GetClasses())
end
"#,
        &[],
    );
    assert!(missing_lines(&filtered).is_empty(), "{filtered}");
    assert_eq!(other_lines(&filtered), ["print: 157 660"]);
    let edit = run_harness("FromCurrentEdit", harness, &["--mode", "edit", "--run-context", "edit"]);
    assert_eq!(edit["status"], "ok", "{edit}");
    assert_eq!(missing_lines(&edit), ["SecurityCapabilities.fromCurrent is not emulated @ ReplicatedStorage.RInterfaceFixtures.FromCurrentEdit:2"]);
    assert_eq!(other_lines(&edit), ["print: true false"]);
}

/// A method r-engine does not emulate checks its arguments as a client does before it reports itself: the last parameter first, a
/// missing one, a value its type does not take, and self (measured: tools/parity/probes/argument_checks.luau); a call a client runs
/// reports itself as before, and one it refuses reports nothing.
#[test]
fn an_unemulated_method_refuses_the_arguments_a_client_refuses() {
    let summary = run_harness(
        "Refused",
        r##"return function(Context)
	local Humanoid = Instance.new("Humanoid")
	local function Refused(Expected, Method, ...)
		local Ok, Message = pcall(Method, ...)
		assert(not Ok and Message == Expected, `{Ok} {Message}, not {Expected}`)
	end
	Refused("Argument 1 missing or nil", Humanoid.AddAccessory, Humanoid)
	Refused("Unable to cast value to Object", Humanoid.AddAccessory, Humanoid, 5)
	Refused("Expected ':' not '.' calling member function AddAccessory", Humanoid.AddAccessory, workspace, 5)
	Refused("Expected ':' not '.' calling member function AddAccessory", Humanoid.AddAccessory)
	local Badges, Ads = game:GetService("BadgeService"), game:GetService("AdService")
	Refused("Argument 2 missing or nil", Badges.AwardBadgeAsync, Badges)
	Refused("Argument 1 missing or nil", Badges.AwardBadgeAsync, Badges, nil, 1)
	Refused("Unable to cast Array to User", Badges.AwardBadgeAsync, Badges, {}, 1)
	Refused("Unable to cast string to int64", Badges.AwardBadgeAsync, Badges, {}, "1.5")
	local Creation = game:GetService("AvatarCreationService")
	Refused("Argument 1 missing or nil", Creation.PrepareAvatarForPreviewAsync, Creation, nil)
	Refused("Argument 1 is invalid: expected 'Model' instance type", Creation.PrepareAvatarForPreviewAsync, Creation, Humanoid)
	Refused("Invalid table key type used", Humanoid.AddAccessory, Humanoid, { [true] = 1 })
	local Ok, Message = pcall(function() Humanoid:AddAccessory("x") end)
	assert(not Ok and Message == "Unable to cast value to Object", Message)
	assert(#game:GetService("LogService"):GetLogHistory() == 0)
	-- what a client runs
	Ads:UnregisterAdOpportunity(nil)
	Ads.UnregisterAdOpportunity(Ads, Instance.new("Folder"))
	Badges:IsLegal("1")
	Badges:IsLegal(1.5, {})
	game:GetService("AnalyticsService"):FireCustomEvent(nil, 5)
	Humanoid:AddCustomStatus({})
end
"##,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    let missing: Vec<String> = missing_lines(&summary).into_iter().map(|line| line.split(" is").next().unwrap().to_string()).collect();
    assert_eq!(missing, ["AdService.UnregisterAdOpportunity", "BadgeService.IsLegal", "AnalyticsService.FireCustomEvent", "Humanoid.AddCustomStatus"]);
    assert_eq!(summary["unemulated"][0]["count"], 2, "{summary}");
    assert_eq!(summary["unemulated"][1]["count"], 2);
    assert_eq!(other_lines(&summary), ["warn: argument #1 expects a string, but table was passed"]);
}

/// A stand-in refuses what a client refuses before it answers or reports itself, and answers the rest as before; a host's behaviour in
/// its place takes its calls as they come.
#[test]
fn a_stand_in_refuses_the_arguments_a_client_refuses() {
    let summary = run_harness(
        "StandIns",
        r##"return function(Context)
	local Market, Players, Input = game:GetService("MarketplaceService"), game:GetService("Players"), game:GetService("UserInputService")
	local function Refused(Expected, Method, ...)
		local Ok, Message = pcall(Method, ...)
		assert(not Ok and Message == Expected, `{Ok} {Message}, not {Expected}`)
	end
	Refused("Argument 2 missing or nil", Market.PromptPurchase, Market, Players.LocalPlayer)
	Refused("Unable to cast string to bool", Market.PromptPurchase, Market, Players.LocalPlayer, 1, "x")
	Refused("Unable to cast string to User", Players.GetNameFromUserIdAsync, Players, "x")
	Refused("Argument 1 missing or nil", Input.IsKeyDown, Input)
	Refused("Unable to cast string to KeyCode", Input.IsKeyDown, Input, "Nope")
	local Ok, Message = pcall(function() Market:PromptPurchase(5, 1) end)
	assert(not Ok and Message == "Unable to cast value to Object", Message)
	Market:PromptPurchase(Players.LocalPlayer, 1)
	assert(Input:IsKeyDown(Enum.KeyCode.A) == false and Input:IsKeyDown("A") == false)
	assert(Players:GetNameFromUserIdAsync(156) == "builderman")
	assert(Players:GetNameFromUserIdAsync("156") == "builderman" and Players:GetNameFromUserIdAsync("987654") ~= nil)
end
"##,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(missing_lines(&summary), [
        "MarketplaceService.PromptPurchase is not emulated @ ReplicatedStorage.RInterfaceFixtures.StandIns:14",
        "Players.GetNameFromUserIdAsync is not emulated @ ReplicatedStorage.RInterfaceFixtures.StandIns:17",
    ]);
}

/// A refused argument costs what a client spends (cost.rs ARGUMENT_REFUSED: a 0.747 client, the row of each kind there), by the call's
/// function value as by `:`.
#[test]
fn a_refused_argument_costs_what_a_client_spends() {
    let summary = run_harness(
        "Prices",
        r##"return function(Context)
	task.wait()
	local Humanoid, Badges = Instance.new("Humanoid"), game:GetService("BadgeService")
	local Thousand, Keys = table.create(1000, 1), {}
	for Index = 1, 100 do
		Keys["key" .. Index] = Index
	end
	local function Costs(Label, Low, High, Function)
		Function()
		local Start = os.clock()
		for _ = 1, 100 do
			Function()
		end
		local Cost = (os.clock() - Start) / 100 * 1e6
		assert(Cost >= Low and Cost <= High, `{Label}: {Cost} us`)
	end
	Costs("missing", 3.2, 3.6, function() pcall(Humanoid.AddAccessory, Humanoid) end)
	Costs("self", 3.2, 3.6, function() pcall(Humanoid.AddAccessory, workspace, 5) end)
	Costs("cast", 3.7, 4.0, function() pcall(Humanoid.AddAccessory, Humanoid, 5) end)
	Costs("call", 3.7, 4.1, function() pcall(function() Humanoid:AddAccessory(5) end) end)
	Costs("yields", 4.3, 4.7, function() pcall(Badges.AwardBadgeAsync, Badges, 1, "x") end)
	Costs("1,000 numbers", 14.5, 16.5, function() pcall(Humanoid.AddAccessory, Humanoid, Thousand) end)
	Costs("100 keys", 10.5, 12, function() pcall(Humanoid.AddAccessory, Humanoid, Keys) end)
end
"##,
        &[],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
}

/// A server's methods on a client (lua/sides.rs): each raises its own words once its arguments pass, in a thread that cannot yield too, and
/// reports nothing. The data stores' constructors look at their names first (measured on a 0.747 and a 0.748 client whose stores are the
/// engine's own, of an unpublished place and of a published one: the captures' sessions answer those calls themselves, so no probe
/// holds them).
#[test]
fn a_client_is_refused_a_servers_methods() {
    let summary = run_harness(
        "ClientSide",
        r##"return function(Context)
	local function Is(Expected, Service, Name, ...)
		local Object = if typeof(Service) == "string" then game:GetService(Service) else Service
		local Arguments = table.pack(...)
		local function Check(How)
			local Ok, Message = pcall(Object[Name], Object, table.unpack(Arguments, 1, Arguments.n))
			assert(not Ok and Message == Expected, `{Name} {How}: {Ok} {Message}, not {Expected}`)
		end
		Check("called")
		table.sort({ 1, 2 }, function()
			Check("unyielding")
			return false
		end)
	end
	local Stores, Folder = "DataStore can't be accessed from client", Instance.new("Folder")
	Is(Stores, "DataStoreService", "GetDataStore", "x")
	Is(Stores, "DataStoreService", "GetDataStore", {})
	Is(Stores, "DataStoreService", "GetDataStore", "x", "s", Instance.new("DataStoreOptions"))
	Is("Argument 1 missing or nil", "DataStoreService", "GetDataStore")
	Is("DataStore name can't be empty string", "DataStoreService", "GetDataStore", "")
	Is("DataStore scope can't be empty string", "DataStoreService", "GetDataStore", "x", "")
	Is("510: Options instance not of type DataStoreOptions", "DataStoreService", "GetDataStore", "x", "s", Folder)
	Is(Stores, "DataStoreService", "GetGlobalDataStore")
	Is(Stores, "DataStoreService", "GetOrderedDataStore", "x")
	Is("DataStore name can't be empty string", "DataStoreService", "GetOrderedDataStore", "")
	Is(Stores, "DataStoreService", "ListDataStoresAsync")
	Is(Stores, "DataStoreService", "ListDataStoresAsync", "x", -5)
	Is("Unable to cast Array to int", "DataStoreService", "ListDataStoresAsync", "x", {})
	assert(#game:GetService("DataStoreService"):GetChildren() == 0)
	local Messaging = "MessagingService can only be executed by game server"
	Is(Messaging, "MessagingService", "PublishAsync", "topic", "message")
	Is(Messaging, "MessagingService", "PublishAsync", "topic")
	Is(Messaging, "MessagingService", "PublishAsync", "", {})
	Is("Argument 1 missing or nil", "MessagingService", "PublishAsync")
	Is(Messaging, "MessagingService", "SubscribeAsync", "topic", print)
	Is("Argument 2 missing or nil", "MessagingService", "SubscribeAsync", "topic")
	Is("Unable to cast double to Function", "MessagingService", "SubscribeAsync", "topic", 5)
	Is("BindToClose can only be called on the server.", game, "BindToClose", print)
	Is("Argument 1 missing or nil", game, "BindToClose")
	Is("InsertService cannot be used to load assets from the client", "InsertService", "LoadAsset", 1)
	local Player = game:GetService("Players").LocalPlayer
	Is("SocialService:CanSendGameInviteAsync Must prompt the LocalPlayer when called from a local script.", "SocialService", "CanSendGameInviteAsync", Folder)
	assert(game:GetService("SocialService"):CanSendGameInviteAsync(Player) == false)
	Is("Must only be called for the local user from local scripts", "TextChatService", "CanUserChatAsync", Player.UserId + 1)
	assert(game:GetService("TextChatService"):CanUserChatAsync(Player.UserId))
	local Ok, Message = pcall(function() game:GetService("ConfigService"):GetConfigAsync() end)
	assert(not Ok and Message == "ConfigService is only available in the game server.", Message)
	Ok, Message = pcall(function() Player.HasVerifiedBadge = true end)
	assert(not Ok and Message == "setHasVerifiedBadge can only be called by the backend server", Message)
	Player.HasVerifiedBadge = false
	assert(game:GetService("BadgeService"):AwardBadgeAsync(Player.UserId, 1) == false)
	assert(select("#", game:GetService("ConfigService"):SetTestingValue("x", 5)) == 0)
	-- a client's own still runs
	assert(game:GetService("AvatarEditorService"):GetOutfitsAsync() == nil)
end
"##,
        &["--mode", "play"],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    let missing: Vec<String> = missing_lines(&summary).into_iter().map(|line| line.split(" is").next().unwrap().to_string()).collect();
    assert_eq!(missing, ["AvatarEditorService.GetOutfitsAsync"]);
    assert_eq!(other_lines(&summary), [
        "warn: argument #1 expects a string, but table was passed",
        "warn: argument #1 expects a string, but table was passed",
        "warn: Sorry, badges can only be awarded by Roblox game servers",
        "error: ConfigService: Set testing value can only be called from the server.",
    ]);
}

/// A client's methods on a server likewise, where a server's own run
#[test]
fn a_server_is_refused_a_clients_methods() {
    let summary = run_harness(
        "ServerSide",
        r##"return function(Context)
	local Player = Context.Join()
	local function Is(Expected, Service, Name, ...)
		local Object = if typeof(Service) == "string" then game:GetService(Service) else Service
		local Ok, Message = pcall(Object[Name], Object, ...)
		assert(not Ok and Message == Expected, `{Name}: {Ok} {Message}, not {Expected}`)
	end
	Is("This method can only be called on the client", "AvatarEditorService", "GetOutfitsAsync")
	Is("SoundService:PlayLocalSound only works on a client.", "SoundService", "PlayLocalSound", Instance.new("Sound"))
	Is("Unable to cast value to Object", "SoundService", "PlayLocalSound", 5)
	Is("HumanoidDescription must not be nil", "AvatarEditorService", "PromptSaveAvatar", Instance.new("Folder"), Enum.HumanoidRigType.R15)
	Is("PromptSaveAvatar can only be called on the client", "AvatarEditorService", "PromptSaveAvatar", Instance.new("HumanoidDescription"), Enum.HumanoidRigType.R15)
	Is("TeleportService::PromptExperienceDetailsAsync can only be called on the client", "TeleportService", "PromptExperienceDetailsAsync", Player, 5)
	Is("GetDeviceRotation data can only be used from local scripts", "UserInputService", "GetDeviceRotation")
	Is("SocialService:GetUpcomingExperienceEventsAsync must be called on the client.", "SocialService", "GetUpcomingExperienceEventsAsync")
	Is("PlayerGui:SetTopbarTransparency can only be set from a local script.", Player.PlayerGui, "SetTopbarTransparency", 0.5)
	Is("AudioPlayer:Play(atTime) cannot be used on the server", Instance.new("AudioPlayer"), "Play", 5)
	Is("The user must be connected to the current server", "TextChatService", "CanUserChatAsync", Player.UserId + 1)
	Is("Both users must be connected to the current server", "TextChatService", "CanUsersChatAsync", Player.UserId, Player.UserId + 1)
	assert(game:GetService("TextChatService"):CanUsersChatAsync(Player.UserId, Player.UserId))
	assert(game:GetService("DataStoreService"):GetDataStore("x").Name == "x")
	game:BindToClose(function() end)
	local Ok, Message = pcall(function() Player.HasVerifiedBadge = true end)
	assert(not Ok and Message == "The current thread cannot set 'Player's Verified Badge Status' (lacking capability WritePlayer)", Message)
	local Played = Instance.new("AudioPlayer")
	assert(Played:Play() == nil and Played.IsPlaying)
end
"##,
        &["--mode", "play", "--run-context", "server"],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
    let missing: Vec<String> = missing_lines(&summary).into_iter().map(|line| line.split(" is").next().unwrap().to_string()).collect();
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(other_lines(&summary), [""; 0]);
}

/// Studio's edit DataModel is both sides: an edit run takes every call as before
#[test]
fn an_edit_run_is_refused_no_side() {
    for extra in [&["--mode", "edit"][..], &["--mode", "edit", "--run-context", "edit"]] {
        let summary = run_harness(
            "EditSide",
            r##"return function(Context)
	assert(game:GetService("DataStoreService"):GetDataStore("x").Name == "x")
	game:BindToClose(function() end)
	game:GetService("AvatarEditorService"):GetOutfitsAsync()
	game:GetService("ConfigService"):GetConfigAsync()
	assert(game:GetService("TextChatService"):CanUsersChatAsync(5, 6))
end
"##,
            extra,
        );
        assert_eq!(summary["status"], "ok", "{summary}");
        let missing: Vec<String> = missing_lines(&summary).into_iter().map(|line| line.split(" is").next().unwrap().to_string()).collect();
        assert_eq!(missing[..2], ["AvatarEditorService.GetOutfitsAsync", "ConfigService.GetConfigAsync"]);
    }
}

/// A refusal costs what a client spends (cost.rs SIDE_REFUSED_YIELDING, lua/sides.rs): a plain method's, a yielding one's, one the engine
/// throws and a data store's constructor's
#[test]
fn a_sides_refusal_costs_what_a_client_spends() {
    let summary = run_harness(
        "SidePrices",
        r##"return function(Context)
	task.wait()
	local function Costs(Low, High, Service, Name, ...)
		local Object = if typeof(Service) == "string" then game:GetService(Service) else Service
		local Method = Object[Name]
		pcall(Method, Object, ...)
		local Start = os.clock()
		for _ = 1, 100 do
			pcall(Method, Object, ...)
		end
		local Cost = (os.clock() - Start) / 100 * 1e6
		assert(Cost >= Low and Cost <= High, `{Name}: {Cost} us`)
	end
	Costs(3.2, 3.7, game, "BindToClose", print)
	Costs(3.2, 4.1, "SocialService", "GetPlayersByPartyId", "x")
	Costs(3.3, 4.3, "DataStoreService", "GetDataStore", "x")
	Costs(4.5, 5.0, "InsertService", "LoadAsset", 1)
	Costs(4.5, 5.4, "SocialService", "GetPartyAsync", "x")
	Costs(4.5, 5.4, "TeleportService", "ReserveServerAsync", 5)
	Costs(19, 21.5, "Players", "BanAsync", {})
	Costs(62, 67, "TextChatService", "CanUsersChatAsync", 5, 6)
end
"##,
        &["--mode", "play"],
    );
    assert_eq!(summary["status"], "ok", "{summary}");
}

/// A position in a `loadstring` chunk is written as the VM writes its own errors' there, in the raised error, the `missing`
/// line and the summary: `[string "Chunk"]` for a plain name, the name itself after `=` or `@`, each cut as Luau cuts a long
/// one. The VM's text is read from an error it raises in the same chunk
#[test]
fn a_chunks_position_is_written_as_the_vm_writes_it() {
    let names = [
        r#""Chunk""#,
        r#""=Equals""#,
        r#""@Folder/File.luau""#,
        r#"string.rep("n", 400)"#,
        r#""=" .. string.rep("e", 400)"#,
        r#""@" .. string.rep("a", 400)"#,
        r#""Two\nlines""#,
        "nil",
    ];
    for (case, name) in names.into_iter().enumerate() {
        let harness = format!(
            r#"return function(Context)
	local Chunk = loadstring("local Fail = ... if Fail then local Nothing = nil return Nothing.x end return game:GetService('Stats'):GetTotalMemoryUsageMb()", {name})
	print(pcall(Chunk, true))
	print(pcall(Chunk, false))
end
"#
        );
        let summary = run_harness(&format!("Chunks{case}"), &harness, &["--run-context", "server", "--load-string", "--unemulated", "error"]);
        let lines = other_lines(&summary);
        let vm = lines[0].strip_prefix("print: false ").and_then(|line| line.split_once(":1: attempt to index nil")).map(|(vm, _)| vm).unwrap_or_else(|| panic!("{name}: {summary}"));
        assert_eq!(lines[1], format!("print: false {vm}:1: Stats.GetTotalMemoryUsageMb is not emulated"), "{name}: {summary}");
        assert_eq!(missing_lines(&summary), [format!("Stats.GetTotalMemoryUsageMb is not emulated @ {vm}:1")], "{name}: {summary}");
        assert_eq!(summary["unemulated"][0]["first"], format!("{vm}:1"), "{name}: {summary}");
        match case {
            0 => assert_eq!(vm, r#"[string "Chunk"]"#),
            3 => assert!(vm.starts_with(r#"[string "nnn"#) && vm.ends_with(r#"..."]"#) && vm.len() < 300, "{vm}"),
            _ => {}
        }
    }
}

/// A member is named by the class that declares it, in the error, the `missing` line and the summary: a method used on two of
/// that class's subclasses is one entry with every use counted
#[test]
fn a_member_is_named_by_the_class_that_declares_it() {
    let harness = r#"return function(Context)
	local Part, Wedge = Instance.new("Part"), Instance.new("WedgePart")
	for _, Used in { Part, Part, Wedge } do
		print(pcall(function() return #Used:GetTouchingParts() end))
	end
end
"#;
    let at = "ReplicatedStorage.RInterfaceFixtures.Declaring:4";
    let report = run_harness("Declaring", harness, &["--run-context", "server", "--unemulated", "report"]);
    let error = run_harness("Declaring", harness, &["--run-context", "server", "--unemulated", "error"]);
    for summary in [&report, &error] {
        assert_eq!(summary["unemulated"], json!([{ "member": "BasePart.GetTouchingParts", "count": 3, "first": at }]), "{summary}");
        assert_eq!(missing_lines(summary)[0], format!("BasePart.GetTouchingParts is not emulated @ {at}"), "{summary}");
    }
    assert_eq!(missing_lines(&report).len(), 1, "{report}");
    assert_eq!(other_lines(&report), vec!["print: true 0".to_string(); 3], "{report}");
    assert_eq!(other_lines(&error), vec![format!("print: false {at}: BasePart.GetTouchingParts is not emulated"); 3], "{error}");
}

/// Properties and events are named so too, with what a report says after the member's name kept; what is no class's member
/// keeps the name it was reported under
#[test]
fn a_property_and_an_event_are_named_by_the_class_that_declares_them() {
    let engine = crate::Engine::new(crate::Options::default()).unwrap();
    for (class, member) in [("MeshPart", "CFrame"), ("WedgePart", "Touched"), ("Workspace", "StepPhysics (a note)"), ("Global", "DebuggerManager")] {
        engine.missing_unprompted(class, member);
    }
    let used: Vec<String> = engine.state.borrow().output.unemulated().into_iter().map(|used| used.member).collect();
    assert_eq!(used, ["BasePart.CFrame", "BasePart.Touched", "WorldRoot.StepPhysics (a note)", "Global.DebuggerManager"]);
}

/// The summary's output lines in the order written, each as `kind: message`, a `missing` line's trace after `@`
#[inline(never)]
fn ordered_lines(summary: &Json) -> Vec<String> {
    summary["output"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let trace = line["trace"].as_str().filter(|_| line["kind"] == "missing").map(|at| format!(" @ {at}")).unwrap_or_default();
            format!("{}: {}{trace}", line["kind"].as_str().unwrap(), line["message"].as_str().unwrap())
        })
        .collect()
}

/// In error mode every use writes its own `missing` line where it happened in the output, so a test runner that prints a marker
/// as each test starts can tell which test made a use that game code caught with `pcall`; report mode writes a member's first
/// use alone. Chunks `loadstring` made are among the callers
#[test]
fn strict_every_use_writes_its_line_in_order() {
    let harness = r#"return function(Context)
	local Part, Wedge = Instance.new("Part"), Instance.new("WedgePart")
	for Test, Used in { Part, Part, Wedge } do
		print("test " .. Test)
		pcall(function() Used:GetTouchingParts() end)
	end
	print("test 4")
	print(pcall(loadstring("local Nothing = nil return Nothing.x", "Chunk")))
	print("test 5")
	print(pcall(loadstring("return #Instance.new('Part'):GetTouchingParts()", "Chunk")))
end
"#;
    let report = run_harness("Ordered", harness, &["--run-context", "server", "--load-string", "--unemulated", "report"]);
    let error = run_harness("Ordered", harness, &["--run-context", "server", "--load-string", "--unemulated", "error"]);
    let at = "ReplicatedStorage.RInterfaceFixtures.Ordered:5";
    let used = format!("missing: BasePart.GetTouchingParts is not emulated @ {at}");
    let vm = r#"print: false [string "Chunk"]:1: attempt to index nil with 'x'"#;
    assert_eq!(ordered_lines(&report), ["print: test 1", used.as_str(), "print: test 2", "print: test 3", "print: test 4", vm, "print: test 5", "print: true 0"], "{report}");
    assert_eq!(
        ordered_lines(&error),
        [
            "print: test 1",
            used.as_str(),
            "print: test 2",
            used.as_str(),
            "print: test 3",
            used.as_str(),
            "print: test 4",
            vm,
            "print: test 5",
            r#"missing: BasePart.GetTouchingParts is not emulated @ [string "Chunk"]:1"#,
            r#"print: false [string "Chunk"]:1: BasePart.GetTouchingParts is not emulated"#,
        ],
        "{error}"
    );
    for summary in [&report, &error] {
        assert_eq!(summary["errors"], 0, "{summary}");
        assert_eq!(summary["unemulated"], json!([{ "member": "BasePart.GetTouchingParts", "count": 4, "first": at }]), "{summary}");
    }
}

/// The lines count towards a run's output cap as printed lines do: a loop of caught uses that passes it is stopped there and
/// the run fails the way a loop of prints does, so a run that succeeds is short of none
#[test]
fn strict_lines_past_the_output_cap_fail_the_run() {
    let capped = |name: &str, line: &str| {
        let harness = format!("return function(Context)
	local Part = Instance.new(\"Part\")
	for _ = 1, 1000000 do
		{line}
	end
end
");
        run_harness(name, &harness, &["--run-context", "server", "--unemulated", "error", "--max-output-bytes", "20000"])
    };
    let used = capped("CappedUses", "pcall(function() Part:GetTouchingParts() end)");
    let printed = capped("CappedPrints", "print(Part.Name)");
    assert_eq!(used["status"], "error");
    assert_eq!((&used["status"], &used["failure"]), (&printed["status"], &printed["failure"]));
    let uses = used["unemulated"][0]["count"].as_u64().unwrap();
    assert!((1..10_000).contains(&uses), "the script ran on past the cap: {uses} uses");
    assert!(!missing_lines(&used).is_empty());
}

/// A use the engine makes itself raises nowhere, and in error mode it writes its line each time too: a member's lines are as
/// many as its count
#[test]
fn strict_an_engines_own_use_writes_its_line_each_time() {
    for (unemulated, lines) in [(crate::UnemulatedMode::Report, 1), (crate::UnemulatedMode::Error, 2)] {
        let engine = crate::Engine::new(crate::Options { unemulated, ..crate::Options::default() }).unwrap();
        engine.missing_unprompted("Humanoid", "Jump (the jump)");
        engine.missing_unprompted("Humanoid", "Jump (the jump)");
        let state = engine.state.borrow();
        assert_eq!(state.output.entries.iter().filter(|line| line.kind == crate::output::MISSING).count(), lines);
        assert_eq!(state.output.unemulated()[0].count, 2);
    }
}

/// One use of each kind of report, run in both modes: `report` answers `reported` (what pcall gives, and whether a frame passed)
/// as the engine did without the option; `error` raises at the call's line before anything waits. The `missing` line and the
/// `unemulated` list are the same in both
#[track_caller]
fn both_modes(name: &str, setup: &str, call: &str, member: &str, reported: &str) {
    let harness = format!("return function(Context) local Frame = 0 game:GetService(\"RunService\").Heartbeat:Connect(function() Frame += 1 end)\n\t{setup}\n\tlocal Began = Frame\n\tlocal Results = table.pack(pcall(function()\n\t\t{call}\n\tend))\n\tprint(table.unpack(Results, 1, Results.n))\n\tprint(Frame > Began)\nend\n");
    let line = 5 + setup.matches('\n').count();
    let at = format!("ReplicatedStorage.RInterfaceFixtures.{name}:{line}");
    let report = run_harness(name, &harness, &["--unemulated", "report"]);
    let error = run_harness(name, &harness, &["--unemulated", "error"]);
    for summary in [&report, &error] {
        assert_eq!(summary["status"], "ok", "{summary}");
        assert_eq!(summary["errors"], 0, "{summary}");
        assert_eq!(missing_lines(summary), [format!("{member} is not emulated @ {at}")], "{summary}");
        assert_eq!(summary["unemulated"], json!([{ "member": member, "count": 1, "first": at }]), "{summary}");
    }
    let (answer, waited) = reported.split_once(" | ").unwrap();
    assert_eq!(other_lines(&report), [format!("print: {answer}"), format!("print: {waited}")], "{report}");
    assert_eq!(other_lines(&error), [format!("print: false {at}: {member} is not emulated"), "print: false".to_string()], "{error}");
}

#[test]
fn strict_an_unimplemented_method_raises() {
    both_modes("Unimplemented", r#"local Humanoid = Instance.new("Humanoid")"#, "return Humanoid:HasStatus(Enum.Status.Poison)", "Humanoid.HasStatus", "true false | false");
}

#[test]
fn strict_a_luau_stub_raises() {
    both_modes("Stub", r#"local Stats = game:GetService("Stats")"#, "return Stats:GetTotalMemoryUsageMb()", "Stats.GetTotalMemoryUsageMb", "true 0 | false");
}

/// (report: the answer comes a frame later; error: raised in the call, in the same frame)
#[test]
fn strict_a_yielding_method_raises_before_it_waits() {
    both_modes(
        "Yields",
        "local Avatars = game:GetService(\"AvatarEditorService\")\n\ttask.wait()",
        "return type(Avatars:GetAvatarRulesAsync())",
        "AvatarEditorService.GetAvatarRulesAsync",
        "true table | true",
    );
}

#[test]
fn strict_what_physics_decides_raises() {
    both_modes("Awake", "task.wait()", "return workspace:GetNumAwakeParts()", "Workspace.GetNumAwakeParts (the count physics keeps)", "true 0 | false");
    let rig = r#"local Model = Instance.new("Model")
	local Humanoid = Instance.new("Humanoid", Model)
	local Root = Instance.new("Part", Model)
	Root.Name, Root.Position = "HumanoidRootPart", Vector3.new(0, 50, 0)
	Model.Parent = workspace"#;
    both_modes("Walk", rig, "return Humanoid:MoveTo(Vector3.new(90, 0, 0))", "Humanoid.MoveTo (the walk)", "true | false");
}

#[test]
fn strict_an_unemulated_gui_method_raises() {
    both_modes("Emotes", r#"local Gui = game:GetService("GuiService")"#, "return Gui:SetEmotesMenuOpen(true)", "GuiService.SetEmotesMenuOpen", "true | false");
}

/// A raise is a string at the script's line wherever the report comes from: a property read, a method value run on a thread of its
/// own (no script line to name), the same member used again. Uncaught, it is the run's error
#[test]
fn strict_every_use_raises() {
    let summary = run_harness(
        "Every",
        r#"return function(Context)
	local Stats = game:GetService("Stats")
	for _ = 1, 2 do
		print(pcall(Stats.GetTotalMemoryUsageMb, Stats))
	end
	local Thread = coroutine.create(Stats.GetTotalMemoryUsageMb)
	print(coroutine.resume(Thread, Stats))
	Instance.new("Humanoid"):RemoveAccessories()
	print("not reached")
end
"#,
        &["--unemulated", "error"],
    );
    let raised = "ReplicatedStorage.RInterfaceFixtures.Every:4: Stats.GetTotalMemoryUsageMb is not emulated";
    let lines = other_lines(&summary);
    assert_eq!(lines[..3], [format!("print: false {raised}"), format!("print: false {raised}"), "print: false Stats.GetTotalMemoryUsageMb is not emulated".to_string()], "{summary}");
    assert!(lines.iter().any(|line| line.starts_with("error: ") && line.contains("Humanoid.RemoveAccessories is not emulated")), "{summary}");
    assert!(!lines.iter().any(|line| line.contains("not reached")), "{summary}");
    assert_eq!(summary["unemulated"][0]["count"], 3, "{summary}");
}

/// The host's fixed answers in place of a value the engine cannot know report like any stand-in
#[test]
fn strict_a_host_fallback_raises() {
    both_modes("Mouse", r#"local Input = game:GetService("UserInputService")"#, "return tostring(Input:GetMouseLocation())", "UserInputService.GetMouseLocation", "true -1000, -1000 | false");
    both_modes("Id", r#"local Players = game:GetService("Players")"#, "return Players:GetUserIdFromNameAsync(\"Someone\")", "Players.GetUserIdFromNameAsync", "true 1 | false");
    both_modes("Info", r#"local Users = game:GetService("UserService")"#, "return Users:GetUserInfosByUserIdsAsync({ 4242 })[1].Username", "UserService.GetUserInfosByUserIdsAsync", "true User4242 | false");
}

/// A test runner's path (docs/cli.md `--load-module`): each test runs under pcall in a module `debug.loadmodule` loaded, so the
/// raise is an ordinary error of that thread, with its stack, and the tests after it run
#[test]
fn strict_fails_only_the_test_that_used_it() {
    let summary = run_harness(
        "Runner",
        r#"return function(Context)
	local Module = Instance.new("ModuleScript")
	Module.Name = "Suite"
	Module.Source = "return function() game:GetService('Stats'):GetTotalMemoryUsageMb() end"
	local Test = debug.loadmodule(Module)()
	print(pcall(Test))
	print(xpcall(Test, function()
		return string.find(debug.traceback(), "Suite:1", 1, true) ~= nil
	end))
	print("next test")
end
"#,
        &["--mode", "edit", "--run-context", "edit", "--load-module", "--unemulated", "error"],
    );
    assert_eq!(summary["errors"], 0, "{summary}");
    let lines = other_lines(&summary);
    assert_eq!(lines.len(), 3, "{summary}");
    assert!(lines[0].starts_with("print: false ") && lines[0].ends_with("Suite:1: Stats.GetTotalMemoryUsageMb is not emulated"), "{summary}");
    assert_eq!(lines[1..], ["print: false true".to_string(), "print: next test".to_string()], "{summary}");
    assert_eq!(summary["unemulated"][0]["count"], 2, "{summary}");
}

/// A member Roblox's reflection data lists for the class and the engine lacks (StudioService's methods, at a plugin's identity 5,
/// which holds Plugin) is unemulated: it reads as a function whose call, by `:` or `.`, raises `<Class>.<Member> is not emulated`
/// under `--unemulated error` with a missing line each, and is recorded otherwise. What the identity may not use answers what a
/// client raises, and a name the data does not list is no member (lua/listed_members.rs; tools/parity/probes/studio_service_members.luau)
#[test]
fn a_listed_member_the_engine_lacks_is_unemulated() {
    let harness = r##"return function(Context)
	local Studio = game:FindService("StudioService")
	local function Try(Label, Call)
		local Ok, Answer = pcall(Call)
		print(Label, Ok, if Ok then typeof(Answer) else (string.gsub(tostring(Answer), "^.-:%d+: ", "")))
	end
	Try("read", function() return Studio.GetUserId end)
	Try("call", function() return Studio:GetUserId() end)
	Try("dot", function() return Studio.GetUserId(Studio) end)
	Try("lower", function() return Studio:getUserId() end)
	Try("refused call", function() return Studio:CopyToClipboard("x") end)
	Try("refused read", function() return Studio.Secrets end)
	Try("refused connect", function() return Studio.OnSaveToRoblox:Connect(function() end) end)
	Try("unlisted", function() return Studio.GetUserID end)
	Try("unlisted call", function() return Studio:Nope() end)
end
"##;
    let summary = run_harness("Listed", harness, &["--run-context", "server", "--identity", "5", "--unemulated", "error"]);
    let not_emulated = "StudioService.GetUserId is not emulated";
    assert_eq!(other_lines(&summary), [
        "print: read true function".to_string(),
        format!("print: call false {not_emulated}"),
        format!("print: dot false {not_emulated}"),
        format!("print: lower false {not_emulated}"),
        "print: refused call false The current thread cannot call 'CopyToClipboard' (lacking capability RobloxScript)".to_string(),
        "print: refused read false The current thread cannot read 'Secrets' (lacking capability RobloxScript)".to_string(),
        "print: refused connect false The current thread cannot connect 'OnSaveToRoblox' (lacking capability RobloxScript)".to_string(),
        "print: unlisted false GetUserID is not a valid member of StudioService \"StudioService\"".to_string(),
        "print: unlisted call false Nope is not a valid member of StudioService \"StudioService\"".to_string(),
    ], "{summary}");
    assert_eq!(missing_lines(&summary), [8, 9, 10].map(|line| format!("{not_emulated} @ ReplicatedStorage.RInterfaceFixtures.Listed:{line}")), "{summary}");
    // (recorded, not raised, without the option: the call answers nil)
    let summary = run_harness("ListedReport", r##"return function(Context)
	print(game:FindService("StudioService"):GetUserId())
end
"##, &["--run-context", "server", "--identity", "5"]);
    assert_eq!(other_lines(&summary), ["print: nil"], "{summary}");
    assert_eq!(missing_lines(&summary), [format!("{not_emulated} @ ReplicatedStorage.RInterfaceFixtures.ListedReport:2")], "{summary}");
}

//! A client's character sounds (world/character_sounds.rs): `r-engine record` runs of harnesses, their printed lines and their sound
//! logs (what a renderer's mixer hears, no audio made).

use std::path::PathBuf;

use serde_json::Value as Json;

use crate::{launch::Host, record::run};

static DIRS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Records harness `source` for `seconds` in a scratch repository whose roots hold `files` (path under the roots, text), offline,
/// `extra` words after; returns events.json.
pub(crate) fn record(name: &str, source: &str, files: &[(&str, &str)], seconds: f64, extra: &[&str]) -> Json {
    let unique = DIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!("r-engine-character-sounds-{name}-{}-{nanos}-{unique}", std::process::id()));
    let roots = dir.join("roots");
    std::fs::create_dir_all(&roots).unwrap();
    for (path, text) in files {
        let file = roots.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let harness = dir.join("Harness.luau");
    std::fs::write(&harness, source).unwrap();
    let out = dir.join("out");
    let mut words: Vec<String> = [
        "--harness", &harness.to_string_lossy(), "--roots", &roots.to_string_lossy(), "--repo", &dir.to_string_lossy(), "--offline",
        "--seconds", &seconds.to_string(), "--out", &out.to_string_lossy(),
    ]
    .iter()
    .map(|text| text.to_string())
    .collect();
    words.extend(extra.iter().map(|text| text.to_string()));
    let summary = run::record(&run::parse(&words, true).unwrap(), &Host::default()).unwrap();
    let events = std::fs::read_to_string(out.join("events.json")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(summary["status"], "ok", "{summary}");
    serde_json::from_str(&events).unwrap()
}

/// The run's printed lines, in order
pub(crate) fn printed(events: &Json) -> Vec<String> {
    events["output"].as_array().unwrap().iter().filter(|line| line["kind"] == "print").map(|line| line["message"].as_str().unwrap().to_string()).collect()
}

/// Its lines of every kind but print (errors, warnings, missing members)
pub(crate) fn others(events: &Json) -> Vec<String> {
    events["output"].as_array().unwrap().iter().filter(|line| line["kind"] != "print").map(|line| format!("{}: {}", line["kind"], line["message"])).collect()
}

/// Each sound log row as `event name`
fn brief(events: &Json) -> Vec<String> {
    events["sounds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| format!("{} {}", row["event"].as_str().unwrap(), row["sound"].as_str().unwrap().rsplit('.').next().unwrap()))
        .collect()
}

/// A character a client script makes for its own player: an anchored root part (nothing falls) and a Humanoid whose state machine
/// is off, so ChangeState moves it to any state at once; `Probe` prints each Sound's change.
const CHARACTER: &str = r#"
local RunService = game:GetService("RunService")
local Me = game:GetService("Players").LocalPlayer
local function Frames(N)
	for _ = 1, N do
		RunService.Heartbeat:Wait()
	end
end
local function Make()
	local C = Instance.new("Model")
	C.Name = "Me"
	local Root = Instance.new("Part")
	Root.Name = "HumanoidRootPart"
	Root.Anchored = true
	Root.Parent = C
	local H = Instance.new("Humanoid")
	H.EvaluateStateMachine = false
	H:ChangeState(Enum.HumanoidStateType.FallingDown)
	H.Parent = C
	C.PrimaryPart = Root
	C.Parent = workspace
	return C, H, Root
end
local function Probe(Root)
	for _, S in Root:GetChildren() do
		if S:IsA("Sound") then
			S.Changed:Connect(function(Name)
				if Name == "Playing" or Name == "Volume" or Name == "TimePosition" or Name == "PlaybackRegionsEnabled" or Name == "LoopRegion" then
					print(S.Name .. "." .. Name .. " " .. tostring(S[Name]))
				end
			end)
		end
	end
end
"#;

/// The nine Sounds come in a client's own character after its CharacterAdded handlers, as measured, and the states play them by the
/// measured rules (Running from where it was, Jumping, GettingUp and Died from the start, FreeFalling with its regions the first
/// time, Landing at its speed's volume, the looped ones stopped)
#[test]
fn a_client_character_takes_its_sounds_and_plays_them_by_state() {
    let source = format!(
        r#"{CHARACTER}
return function(Context)
	local C, H, Root = Make()
	Me.CharacterAdded:Connect(function(Added)
		print("added: " .. #Added.HumanoidRootPart:GetChildren() .. " children")
	end)
	Me.Character = C
	Frames(2)
	local Names = {{}}
	for _, S in Root:GetChildren() do
		table.insert(Names, S.Name .. (if S.Archivable then "" else "*") .. ":" .. string.format("%.9g", S.Volume) .. ":" .. S.RollOffMinDistance .. ":" .. S.RollOffMaxDistance .. ":" .. tostring(S.Looped) .. ":" .. string.format("%.9g", S.PlaybackSpeed) .. ":" .. S.SoundId)
	end
	print(table.concat(Names, " "))
	Probe(Root)
	for _, Step in {{ "Running", "Seated", "Running", "Jumping", "Freefall", "Landed", "Running", "Freefall", "GettingUp", "PlatformStanding", "Dead" }} do
		if Step == "Landed" then
			Root.AssemblyLinearVelocity = Vector3.new(0, -90, 0)
		end
		print("state " .. Step)
		H:ChangeState(Enum.HumanoidStateType[Step])
		Frames(2)
		Root.AssemblyLinearVelocity = Vector3.zero
	end
	print("lengths " .. string.format("%.17g %.17g", Root.Died.TimeLength, Root.FreeFalling.TimeLength))
end
"#
    );
    let events = record("states", &source, &[], 1.5, &[]);
    let lines = printed(&events);
    assert_eq!(lines[0], "added: 0 children", "a CharacterAdded handler finds none: {lines:?}");
    let ids = "rbxasset://sounds/";
    assert_eq!(
        lines[1],
        format!(
            "Climbing*:0.649999976:5:150:true:1:{ids}action_footsteps_plastic.mp3 Died*:0.649999976:5:150:false:1:{ids}uuhhh.mp3 \
             GettingUp*:0.649999976:5:150:false:1:{ids}action_get_up.mp3 Swimming*:0.649999976:5:150:true:1.60000002:{ids}action_swim.mp3 \
             Jumping*:0.649999976:5:150:false:1:{ids}action_jump.mp3 Landing*:0.649999976:5:150:false:1:{ids}action_jump_land.mp3 \
             Splash*:0.649999976:5:150:false:1:{ids}impact_water.mp3 FreeFalling*:0.649999976:5:150:true:1:{ids}action_falling.ogg \
             Running*:0.649999976:5:150:true:1.85000002:{ids}action_footsteps_plastic.mp3"
        )
    );
    // (the state machine off reads FallingDown: the Sounds started from it, nothing playing)
    assert_eq!(
        &lines[2..],
        [
            // (Running plays and the frame's rule stops it: both Changed handlers read it stopped, after PreSimulation's)
            "state Running",
            "Running.Playing false",
            "Running.Playing false",
            "state Seated",
            "state Running",
            "Running.Playing false",
            "Running.Playing false",
            "state Jumping",
            "Jumping.Playing true",
            "state Freefall",
            "FreeFalling.Volume 0",
            "FreeFalling.PlaybackRegionsEnabled true",
            "FreeFalling.LoopRegion 2 9 ",
            "FreeFalling.Playing true",
            "state Landed",
            "FreeFalling.Playing false",
            "Landing.Volume 0.800000011920929",
            "Landing.Playing true",
            "state Running",
            "Running.Playing false",
            "Running.Playing false",
            "state Freefall",
            "FreeFalling.TimePosition 0",
            "FreeFalling.Playing true",
            "state GettingUp",
            "FreeFalling.Playing false",
            "GettingUp.Playing true",
            "state PlatformStanding",
            "state Dead",
            "Died.Playing true",
            "lengths 0.33229024943310659 10",
        ]
        .map(String::from)
    );
    assert!(others(&events).iter().all(|line| !line.contains("Failed to load sound")), "{:?}", others(&events));
}

/// Running plays by the frame's rule: stopped at the next frame with nothing moving it (a client's own character, standing)
#[test]
fn running_stops_when_the_character_stands() {
    let source = format!(
        r#"{CHARACTER}
return function(Context)
	local C, H, Root = Make()
	Me.Character = C
	Frames(2)
	Probe(Root)
	H:ChangeState(Enum.HumanoidStateType.Running)
	Frames(3)
	print("playing " .. tostring(Root.Running.Playing))
end
"#
    );
    let lines = printed(&record("stands", &source, &[], 0.5, &[]));
    assert_eq!(lines, ["Running.Playing false", "Running.Playing false", "playing false"]);
}

/// A loopback client fills its own character and plays Died when the server kills it; the sound log hears them at the root part
/// with their ids and volumes; the server's recording hears none; a new character's Sounds come after the old one's are gone
#[test]
fn a_loopback_client_hears_its_character_die() {
    let source = r#"
local Players = game:GetService("Players")
local function Frames(N)
	for _ = 1, N do
		task.wait()
	end
end
return {
	Server = function(Context)
		local Me = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
		while not Me.Character do
			task.wait()
		end
		Frames(10)
		print("server sounds " .. #Me.Character.HumanoidRootPart:GetChildren())
		Me.Character.Humanoid.Health = 0
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer
		local C = Me.Character or Me.CharacterAdded:Wait()
		Frames(5)
		local Names = {}
		for _, S in C.HumanoidRootPart:GetChildren() do
			if S:IsA("Sound") then
				table.insert(Names, S.Name)
			end
		end
		print("client sounds " .. table.concat(Names, ","))
	end,
}
"#;
    let client = record("loopback-client", source, &[], 3.0, &["--run-context", "loopback"]);
    assert!(printed(&client).contains(&"client sounds Climbing,Died,GettingUp,Swimming,Jumping,Landing,Splash,FreeFalling,Running".to_string()), "{:?}", printed(&client));
    let rows = brief(&client);
    // (a join's character spawns at its frame's start, so the client's copy comes standing: Running's Playing at the Sounds' coming,
    // stopped by the frame's rule the same frame; Died's Playing: Playing writes are resumes, from TimePosition 0; it plays to its end)
    assert_eq!(rows, ["resume Running", "pause Running", "resume Died", "end Died"], "{:?}", others(&client));
    let died = client["sounds"].as_array().unwrap().iter().find(|row| row["sound"].as_str().unwrap().ends_with("Died")).unwrap();
    assert_eq!(died["timePosition"].as_f64(), Some(0.0), "{died}");
    assert_eq!(died["soundId"], "rbxasset://sounds/uuhhh.mp3", "{died}");
    assert!((died["volume"].as_f64().unwrap() - 0.65).abs() < 1e-6, "{died}");
    assert_eq!(died["emitter"]["path"], "Workspace.Player.HumanoidRootPart", "{died}");
    assert_eq!((died["rollOffMinDistance"].as_f64(), died["rollOffMaxDistance"].as_f64()), (Some(5.0), Some(150.0)), "{died}");
    let server = record("loopback-server", source, &[], 3.0, &["--run-context", "loopback", "--record-side", "server"]);
    assert!(printed(&server).contains(&"server sounds 3".to_string()), "{:?}", printed(&server));
    assert!(server["sounds"].as_array().is_none_or(|rows| rows.is_empty()), "{}", server["sounds"]);
}

/// A place that holds its own RbxCharacterSounds in StarterPlayerScripts (a game's script that turns them off, as measured: a
/// LocalScript or a Folder of that name saved in the place) gets none
#[test]
fn a_place_with_its_own_character_sounds_script_gets_none() {
    let source = format!(
        r#"{CHARACTER}
return function(Context)
	local C, H, Root = Make()
	Me.Character = C
	Frames(3)
	print("children " .. #Root:GetChildren())
end
"#
    );
    for (path, text) in [("StarterPlayer/StarterPlayerScripts/RbxCharacterSounds.client.luau", "script:Destroy()\n"), ("StarterPlayer/StarterPlayerScripts/RbxCharacterSounds/.gitkeep", "")] {
        let lines = printed(&record("own-script", &source, &[(path, text)], 0.3, &[]));
        assert_eq!(lines, ["children 0"], "{path}");
    }
    let lines = printed(&record("own-script-control", &source, &[], 0.3, &[]));
    assert_eq!(lines, ["children 9"]);
}

/// A server's characters get none, and a model that is no player's Character none on a client
#[test]
fn only_a_clients_players_characters_take_them() {
    let source = format!(
        r#"{CHARACTER}
return function(Context)
	local C, H, Root = Make()
	Frames(3)
	print("children " .. #Root:GetChildren())
end
"#
    );
    assert_eq!(printed(&record("no-character", &source, &[], 0.3, &[])), ["children 0"]);
}

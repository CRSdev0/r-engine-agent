//! A client's own character's mood track (world/character_mood.rs): `r-engine record` runs of harnesses and their printed lines. The
//! real client's answers to the same changes are the parity probes' (loopback/character_mood.luau, character_mood_changes.luau).

use crate::world::character_sounds::tests::{others, printed, record};

/// A character a client script makes for its own player, with all its mood needs; `Watch` prints its Animator's tracks' events with
/// the Heartbeats since `Mark`.
const CHARACTER: &str = r#"
local RunService = game:GetService("RunService")
local Me = game:GetService("Players").LocalPlayer
local IDLE = "rbxassetid://507766666"
local Frame, Zero = 0, 0
RunService.Heartbeat:Connect(function()
	Frame += 1
end)
local function Mark()
	Zero = Frame
end
local function Frames(N)
	for _ = 1, N do
		RunService.Heartbeat:Wait()
	end
end
local function New(Class, Name, Parent, Id)
	local X = Instance.new(Class)
	X.Name = Name
	if Id then
		X.AnimationId = Id
	end
	X.Parent = Parent
	return X
end
local function Make()
	local C = Instance.new("Model")
	C.Name = "Me"
	New("Part", "Head", C).Anchored = true
	New("FaceControls", "FaceControls", C.Head)
	New("Animation", "Mood", New("StringValue", "mood", New("Folder", "Animate", C)), "rbxassetid://14366558676")
	New("Animator", "Animator", New("Humanoid", "Humanoid", C))
	C.Humanoid.EvaluateStateMachine = false
	C.Parent = workspace
	return C
end
local function Playing(C)
	local Names = {}
	for _, T in C.Humanoid.Animator:GetPlayingAnimationTracks() do
		table.insert(Names, T.Name)
	end
	return #Names .. (if #Names > 0 then " " .. table.concat(Names, ",") else "")
end
local function Watch(C)
	C.Humanoid.Animator.AnimationPlayed:Connect(function(T)
		print("played " .. T.Name .. " +" .. Frame - Zero)
		T.Stopped:Connect(function()
			print("stopped " .. T.Name .. " +" .. Frame - Zero)
		end)
		T.Destroying:Connect(function()
			print("destroyed " .. T.Name)
		end)
	end)
end
"#;

/// The stand-in clips of the parity runs: IDLE's among them, as no test fetches an asset
const ANIMATIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tools/parity/animations");

fn lines(name: &str, body: &str) -> Vec<String> {
    let events = record(name, &format!("{CHARACTER}\nreturn function(Context)\n{body}\nend\n"), &[], 4.0, &["--animations", ANIMATIONS]);
    let others = others(&events);
    assert!(others.iter().all(|line| !line.contains("animation") && !line.contains("error")), "{others:?}");
    printed(&events)
}

/// The track plays 0.1 s after the character came, at Priority Core with Play's own weight, speed and fade, and ends with the
/// character; a character no player has gets none, nor one that is no longer the player's
#[test]
fn the_own_character_plays_its_mood_until_it_goes() {
    let printed = lines(
        "mood-own",
        r#"
	local Npc = Make()
	local C = Make()
	Watch(C)
	Me.CharacterAdded:Connect(function(Added)
		Mark()
		print("added, playing " .. Playing(Added))
	end)
	Me.Character = C
	Frames(5)
	print("playing " .. Playing(C))
	Frames(5)
	local T = C.Humanoid.Animator:GetPlayingAnimationTracks()[1]
	print(T.Priority.Name, T.Looped, T.Speed, T.WeightTarget, T.Length, T.Animation.Parent.Name)
	Frames(10)
	print(Playing(C), Playing(Npc))
	Mark()
	Me.Character = Npc
	Frames(10)
	print("old " .. Playing(C) .. ", new " .. Playing(Npc))
	Me.Character = nil
	Frames(2)
	print("none " .. Playing(Npc))
"#,
    );
    assert_eq!(
        printed,
        [
            "added, playing 0",
            "playing 0",
            "played Mood +6",
            "Core false 1 1 0 mood",
            "1 Mood 0",
            "added, playing 0",
            "stopped Mood +0",
            "destroyed Mood",
            "old 0, new 1 Mood",
            "none 0",
        ]
    );
}

/// What it needs, each missing in turn: none plays; and coming later, it plays 0.1 s after (but for the Humanoid)
#[test]
fn it_plays_once_everything_it_needs_is_there() {
    let printed = lines(
        "mood-needs",
        r#"
	local Cases = {
		{ "face", function(C) return C.Head.FaceControls end },
		{ "head", function(C) return C.Head end },
		{ "animate", function(C) return C.Animate end },
		{ "mood", function(C) return C.Animate.mood end },
		{ "animation", function(C) return C.Animate.mood.Mood end },
		{ "animator", function(C) return C.Humanoid.Animator end },
		{ "humanoid", function(C) return C.Humanoid end },
	}
	for _, Case in Cases do
		local C = Make()
		local X = Case[2](C)
		local Parent = X.Parent
		X.Parent = nil
		Me.Character = C
		Frames(10)
		X.Parent = Parent
		local Before = Playing(C)
		Frames(6)
		local Early = Playing(C)
		Frames(3)
		print(Case[1] .. ": " .. Before .. ", " .. Early .. ", " .. Playing(C))
		C:Destroy()
	end
"#,
    );
    assert_eq!(
        printed,
        [
            "face: 0, 0, 1 Mood",
            "head: 0, 0, 1 Mood",
            "animate: 0, 0, 1 Mood",
            "mood: 0, 0, 1 Mood",
            "animation: 0, 0, 1 Mood",
            "animator: 0, 0, 1 Mood",
            "humanoid: 0, 0, 0",
        ]
    );
}

/// The mood's Animation changed: the track ends in that frame and a new one plays 0.1 s later, where a script's task.delay
/// of that frame resumes; the mood taken out: it ends; a
/// script's stop holds until the next change
#[test]
fn a_changed_mood_plays_anew() {
    let printed = lines(
        "mood-changes",
        r#"
	local C = Make()
	Me.Character = C
	Frames(10)
	Watch(C)
	local function Step(What, Change)
		print(What)
		Mark()
		if What == "id" then
			task.delay(0.1, function()
				print("a delay of 0.1 s +" .. Frame - Zero)
			end)
		end
		Change(C.Animate:FindFirstChild("mood"))
		Frames(9)
		print("playing " .. Playing(C))
	end
	Step("id", function(Mood) Mood.Mood.AnimationId = IDLE end)
	Step("replaced", function(Mood) Mood.Mood:Destroy() New("Animation", "Next", Mood, IDLE) end)
	Step("out", function(Mood) Mood.Next.Parent = nil end)
	Step("second", function(Mood) New("Animation", "Second", Mood, IDLE) New("Folder", "F", Mood) end)
	Step("nothing", function(Mood) Mood.Value = "x" Mood.Name = "other" C.Head.FaceControls:Destroy() C.Humanoid.Health = 0 end)
	C.Animate.other.Name = "mood"
	Step("script", function() for _, T in C.Humanoid.Animator:GetPlayingAnimationTracks() do T:Stop() end end)
	Step("renamed", function(Mood) Mood.Second.Name = "Third" end)
	Step("empty", function(Mood) Mood.Third.AnimationId = "" end)
	Step("filled", function(Mood) Mood.Third.AnimationId = IDLE end)
	Step("mood", function(Mood) Mood.Parent = nil end)
"#,
    );
    assert_eq!(
        printed,
        [
            "id", "a delay of 0.1 s +7", "played Mood +7", "playing 1 Mood",
            // (each of the two changes has its Play: on the track there is)
            "replaced", "stopped Mood +1", "destroyed Mood", "played Next +7", "played Next +7", "playing 1 Next",
            "out", "stopped Next +1", "stopped Next +1", "destroyed Next", "destroyed Next", "played Next +7", "playing 1 Next",
            "second", "stopped Next +1", "destroyed Next", "played Second +7", "playing 1 Second",
            "nothing", "playing 1 Second",
            "script", "stopped Second +1", "playing 0",
            "renamed", "destroyed Second", "played Third +7", "playing 1 Third",
            "empty", "stopped Third +1", "destroyed Third", "playing 0",
            "filled", "played Third +7", "playing 1 Third",
            "mood", "stopped Third +1", "destroyed Third", "playing 0",
        ]
    );
}

/// Another Animator: the mood plays on it, and the last one's track is left as it was, without an event (a client's)
#[test]
fn another_animator_plays_the_mood_and_leaves_the_last_track() {
    let printed = lines(
        "mood-animator",
        r#"
	local C = Make()
	Me.Character = C
	Frames(10)
	local Old = C.Humanoid.Animator:GetPlayingAnimationTracks()[1]
	for _, Event in { "Stopped", "Ended", "Destroying" } do
		Old[Event]:Connect(function()
			print(Event)
		end)
	end
	C.Humanoid.Animator:Destroy()
	New("Animator", "Animator", C.Humanoid)
	Watch(C)
	Mark()
	Frames(12)
	print("playing " .. Playing(C) .. ", old " .. tostring(Old.IsPlaying) .. " " .. Old.WeightTarget)
	Me.Character = nil
	Frames(2)
	print("old " .. tostring(Old.IsPlaying))
"#,
    );
    assert_eq!(printed, ["played Mood +7", "playing 1 Mood, old true 1", "stopped Mood +13", "destroyed Mood", "old true"]);
}

/// A MoodsEnabled in the character's Animate, whatever it is: what plays plays on, and no mood is loaded from then on, for a later
/// character either
#[test]
fn moods_enabled_ends_the_moods_for_good() {
    let printed = lines(
        "mood-off",
        r#"
	local C = Make()
	New("BoolValue", "MoodsEnabled", C)
	Me.Character = C
	Frames(10)
	print("elsewhere " .. Playing(C))
	local Off = New("Folder", "MoodsEnabled", C.Animate)
	Frames(2)
	Off:Destroy()
	C.Animate.mood.Mood.AnimationId = IDLE
	Frames(10)
	print("kept " .. Playing(C))
	local Next = Make()
	Me.Character = Next
	Frames(10)
	print("old " .. Playing(C) .. ", next " .. Playing(Next))
"#,
    );
    assert_eq!(printed, ["elsewhere 1 Mood", "kept 1 Mood", "old 0, next 0"]);
}

/// A server's loaded R15 character: its client plays the default mood and says nothing of the asset it could not load; the server
/// lists the copy, at Core; an R6 one has none; a place's own Animate gets the default mood with its Animation
#[test]
fn a_loopback_client_plays_the_default_mood() {
    let source = r#"
local Players = game:GetService("Players")
local function Moods(C)
	local Out = {}
	for _, T in C:WaitForChild("Humanoid"):WaitForChild("Animator"):GetPlayingAnimationTracks() do
		table.insert(Out, T.Name .. " " .. T.Priority.Name .. " " .. T.Animation.AnimationId)
	end
	return #Out .. " " .. table.concat(Out, ",")
end
return {
	Server = function(Context)
		local Me = Players:GetPlayers()[1] or Players.PlayerAdded:Wait()
		while not Me.Character do
			task.wait()
		end
		task.wait(0.5)
		print("server " .. Moods(Me.Character))
	end,
	Client = function(Context)
		local Me = Players.LocalPlayer
		local C = Me.Character or Me.CharacterAdded:Wait()
		task.wait(0.3)
		print("client " .. Moods(C))
		local List = {}
		for _, X in C.Animate:GetChildren() do
			if X.Name == "mood" or X.Name == "ScaleDampeningPercent" then
				table.insert(List, X.Name .. " " .. #X:GetChildren())
			end
		end
		print("holds " .. table.concat(List, ", "))
	end,
}
"#;
    let own = [("StarterPlayer/StarterCharacterScripts/Animate.client.luau", "script:WaitForChild(\"mood\")\n")];
    for (name, files) in [("default", &[][..]), ("own-animate", &own[..])] {
        let client = record(&format!("mood-loopback-{name}"), source, files, 4.0, &["--run-context", "loopback"]);
        let lines = printed(&client);
        assert!(lines.contains(&"client 1 Animation1 Core http://www.roblox.com/asset/?id=14366558676".to_string()), "{name}: {lines:?}");
        let holds = if files.is_empty() { "holds ScaleDampeningPercent 0, mood 1" } else { "holds mood 1, ScaleDampeningPercent 0" };
        assert!(lines.contains(&holds.to_string()), "{name}: {lines:?}");
        assert!(others(&client).iter().all(|line| !line.contains("14366558676")), "{name}: {:?}", others(&client));
        let server = record(&format!("mood-loopback-{name}-server"), source, files, 4.0, &["--run-context", "loopback", "--record-side", "server"]);
        let lines = printed(&server);
        assert!(lines.contains(&"server 1 Animation Core http://www.roblox.com/asset/?id=14366558676".to_string()), "{name}: {lines:?}");
        assert!(others(&server).iter().all(|line| !line.contains("14366558676")), "{name}: {:?}", others(&server));
    }
}

/// Frames in which nothing of the character changed make no look, whatever else comes and goes
#[test]
fn frames_without_a_change_look_at_nothing() {
    let looks = |body: &str| {
        super::LOOKS.with(|looks| looks.set(0));
        lines("mood-looks", &format!("local C = Make()\nMe.Character = C\nFrames(10)\n{body}"));
        super::LOOKS.with(|looks| looks.get())
    };
    let few = looks("Frames(2)");
    assert!(few > 0);
    assert_eq!(looks("Frames(150)"), few);
    assert_eq!(looks("for _ = 1, 100 do New('Part', 'P', workspace) Frames(1) end"), few);
}

//! The audio graph's rules (services/audio.rs) as a 0.747 client and server showed them, run as `r-engine run` harnesses; AudioPlayer
//! cases play own tones (tests/data/sounds) placed in the run's download cache, so no asset is fetched.

use std::path::Path;

use crate::{launch::Host, record::run};

/// The printed lines of an `r-engine run` of `source` (a harness body) in `context`, and its `missing` members
fn run_lines(name: &str, context: &str, source: &str) -> (Vec<String>, Vec<String>) {
    run_with(name, context, source, "off")
}

fn run_with(name: &str, context: &str, source: &str, physics: &str) -> (Vec<String>, Vec<String>) {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-audio-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let cache = crate::state_dir(&dir).join("sounds");
    std::fs::create_dir_all(&cache).unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
    std::fs::copy(data.join("half_44k_mono.ogg"), cache.join("9100000006")).unwrap();
    std::fs::copy(data.join("two_44k_mono.ogg"), cache.join("9100000007")).unwrap();
    let harness = dir.join("Audio.luau");
    std::fs::write(&harness, format!("return function(Context)\n{source}\nend\n")).unwrap();
    let words: Vec<String> = [
        "--harness", &harness.to_string_lossy(), "--roots", &dir.join("empty").to_string_lossy(), "--repo", &dir.to_string_lossy(), "--offline",
        "--seconds", "4", "--run-context", context, "--physics", physics,
    ]
    .iter()
    .map(|text| text.to_string())
    .collect();
    let summary = run::run_only(&run::parse(&words, false).unwrap(), &Host::default()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 0, "{summary}");
    let output = summary["output"].as_array().unwrap();
    let of = |missing: bool| output.iter().filter(|line| (line["kind"] == "missing") == missing).map(|line| line["message"].as_str().unwrap().to_string()).collect();
    (of(false), of(true))
}

/// The graph's events: what a connection, a coming apart and a move of a wire across the DataModel's edge fire, in order and
/// frame, with Changed("Connected") at the steps a client raises it (tools/parity/probes/audio_wires.luau)
#[test]
fn wires_connect_and_come_apart_with_the_events_a_client_fires() {
    let (lines, missing) = run_lines(
        "wires",
        "client",
        r#"
	local Frame = 0
	game:GetService("RunService").Heartbeat:Connect(function() Frame += 1 end)
	local Labels = {}
	local function L(X) return if X == nil then "nil" else Labels[X] end
	local Box = Instance.new("Folder")
	Box.Parent = workspace
	local function Make(Class, Label)
		local X = Instance.new(Class)
		Labels[X] = Label
		if Class == "Wire" then
			X.Changed:Connect(function(P) print(`{Frame} {Label}.{P}`) end)
		else
			X.Parent = Box
			X.WiringChanged:Connect(function(C, Pin, W, O) print(`{Frame} {Label}.WC {C} {Pin} {L(W)} {L(O)}`) end)
		end
		return X
	end
	local A, F, G, O = Make("AudioPlayer", "A"), Make("AudioFader", "F"), Make("AudioFader", "G"), Make("AudioDeviceOutput", "O")
	local W = Make("Wire", "W")
	task.wait()
	Frame = 0
	print("pins", table.concat(F:GetInputPins(), ","), table.concat(Instance.new("AudioCompressor"):GetInputPins(), ","), #A:GetInputPins())
	W.SourceInstance = A
	print("parentless", W.Connected)
	W.TargetInstance = F
	W.Parent = Box
	print("in", W.Connected, #A:GetConnectedWires("Output"), #F:GetConnectedWires("Input"))
	task.wait()
	print("-- move target")
	W.TargetInstance = G
	task.wait()
	print("-- bad source pin")
	W.SourceName = "Bogus"
	print("bogus", W.Connected, #A:GetConnectedWires("Output"), #G:GetConnectedWires("Input"))
	task.wait()
	W.SourceName = "Output"
	task.wait()
	print("-- target leaves")
	G.Parent = nil
	print("left", W.Connected, #A:GetConnectedWires("Output"), #G:GetConnectedWires("Input"))
	task.wait()
	print("-- target back")
	G.Parent = Box
	task.wait()
	print("-- part refused")
	W.SourceInstance = workspace.Terrain
	print("source", L(W.SourceInstance), W.Connected, #G:GetConnectedWires("Input"))
	task.wait()
	print("-- loop")
	local V = Make("Wire", "V")
	V.SourceInstance, V.TargetInstance, V.Parent = G, G, Box
	print("loop", V.Connected, #G:GetConnectedWires("Input"))
	task.wait()
	print("-- wire leaves")
	W.SourceInstance = A
	task.wait()
	W.Parent = nil
	task.wait()
	print("pcall", pcall(F.GetConnectedWires, F))
"#,
    );
    assert!(missing.is_empty(), "{missing:?}");
    let expected = [
        "pins Input Input,Sidechain 0",
        "parentless false",
        "in true 1 1",
        "0 W.SourceInstance",
        "0 W.TargetInstance",
        "0 W.Connected",
        "0 A.WC true Output W F",
        "0 F.WC true Input W A",
        "0 W.Connected",
        "0 W.Parent",
        // the two writes outside the DataModel: Changed("Connected") at the next frame's audio step
        "1 W.Connected",
        "1 W.Connected",
        "-- move target",
        "1 A.WC false Output W F",
        "1 F.WC false Input W A",
        "1 W.Connected",
        "1 A.WC true Output W G",
        "1 G.WC true Input W A",
        "1 W.Connected",
        "1 W.TargetInstance",
        "-- bad source pin",
        "bogus false 0 0",
        "2 A.WC false Output W G",
        "2 G.WC false Input W A",
        "2 W.Connected",
        "2 W.SourceName",
        "3 A.WC true Output W G",
        "3 G.WC true Input W A",
        "3 W.Connected",
        "3 W.SourceName",
        "-- target leaves",
        "left false 1 0",
        "4 G.WC false Input W A",
        "5 A.WC false Output W G",
        "-- target back",
        "5 A.WC true Output W G",
        "5 G.WC true Input W A",
        "-- part refused",
        "source nil false 1",
        "6 A.WC false Output W G",
        "6 G.WC false Input W A",
        "6 W.Connected",
        "6 W.Connected",
        "6 W.SourceInstance",
        "-- loop",
        "loop false 1",
        "7 V.SourceInstance",
        "7 V.TargetInstance",
        "7 V.Parent",
        "8 V.Connected",
        "8 V.Connected",
        "-- wire leaves",
        "8 W.Connected",
        "8 A.WC true Output W G",
        "8 G.WC true Input W A",
        "8 W.Connected",
        "8 W.SourceInstance",
        "9 A.WC false Output W G",
        "9 G.WC false Input W A",
        "9 W.Parent",
        "10 W.Connected",
        "pcall false Argument 1 missing or nil",
    ];
    assert_eq!(lines, expected);
}

/// Attenuation curves (float32, held keys and volumes, the points limit, its errors) and audibility, read at each frame's audio step
/// (tools/parity/probes/audio_attenuation.luau)
#[test]
fn curves_and_audibility_follow_the_measured_laws() {
    let (lines, missing) = run_lines(
        "curves",
        "server",
        r#"
	local E, L = Instance.new("AudioEmitter"), Instance.new("AudioListener")
	local function Show(T)
		local Keys = {}
		for K in T do table.insert(Keys, K) end
		table.sort(Keys)
		local Parts = {}
		for _, K in Keys do table.insert(Parts, string.format("%.17g=%.17g", K, T[K])) end
		return table.concat(Parts, ",")
	end
	print("default", Show(E:GetDistanceAttenuation()), Show(L:GetAngleAttenuation()))
	E:SetDistanceAttenuation({ [0.1] = 2, [-1] = 0.2, [-2] = 0.7, [math.huge] = 0 / 0 })
	print("held", Show(E:GetDistanceAttenuation()))
	E:SetAngleAttenuation({ [200] = 0.2, [190] = 0.7, [181] = 0.4, ["5"] = "0.5" })
	print("angle", Show(E:GetAngleAttenuation()))
	print("key", pcall(E.SetDistanceAttenuation, E, { a = 1 }))
	print("value", pcall(L.SetAngleAttenuation, L, { [1] = true }))
	local Many = {}
	for I = 1, 401 do Many[I] = 0.5 end
	print("many", pcall(E.SetDistanceAttenuation, E, Many))
	print("kept", Show(E:GetAngleAttenuation()))
	E:SetDistanceAttenuation(nil)
	E:SetAngleAttenuation({})
	print("emptied", Show(E:GetDistanceAttenuation()))
	local function Holder(X)
		local Part = Instance.new("Part")
		Part.Anchored = true
		Part.CFrame = CFrame.new(X, 100, 0)
		Part.Parent = workspace
		return Part
	end
	local EP, LP = Holder(0), Holder(10)
	E.Parent, L.Parent = EP, LP
	local function A(Tag) print(Tag, string.format("%.17g", E:GetAudibilityFor(L)), string.format("%.17g", L:GetAudibilityFor(E))) end
	A("at 10")
	LP.CFrame = CFrame.new(20, 100, 0)
	A("moved, same frame")
	task.wait()
	A("next frame")
	E.DistanceAttenuationBounds = NumberRange.new(2, 40)
	for _, Mode in { "Linear", "LinearSquared", "Inverse", "InverseTapered" } do
		E.DistanceAttenuationMode = Enum.DistanceAttenuationMode[Mode]
		A(Mode)
	end
	E.DistanceAttenuationMode = Enum.DistanceAttenuationMode.Custom
	E:SetDistanceAttenuation({ [5] = 1, [20] = 0 })
	L:SetDistanceAttenuation({ [0] = 1, [40] = 0 })
	E:SetAngleAttenuation({ [90] = 0.5 })
	A("curves")
	E.AudioInteractionGroup = "x"
	A("groups")
	print("interacting", #E:GetInteractingListeners(), #L:GetInteractingEmitters())
	print("not a listener", E:GetAudibilityFor(EP), E:GetAudibilityFor(E))
"#,
    );
    assert!(missing.is_empty(), "{missing:?}");
    let expected = [
        "default  ",
        "held 0=0.20000000298023224,0.10000000149011612=1,3.4028234663852886e+38=0",
        "angle 5=0.5,180=0.20000000298023224",
        "key false AudioEmitter:SetDistanceAttenuation: numeric key expected.",
        "value false AudioListener:SetAngleAttenuation: numeric value expected.",
        "many false AudioEmitter:SetDistanceAttenuation called with too many points",
        "kept 5=0.5,180=0.20000000298023224",
        "emptied ",
        "at 10 0.40000000596046448 0.40000000596046448",
        "moved, same frame 0.40000000596046448 0.40000000596046448",
        "next frame 0.20000000298023224 0.20000000298023224",
        "Linear 0.52631580829620361 0.52631580829620361",
        "LinearSquared 0.27700832486152649 0.27700832486152649",
        "Inverse 0.10000000149011612 0.10000000149011612",
        "InverseTapered 0.10000000149011612 0.10000000149011612",
        // (0 at 20 on the emitter's curve)
        "curves 0 0",
        "groups 0 0",
        "interacting 0 0",
        "not a listener 0 0",
    ];
    assert_eq!(lines, expected);
}

/// An AudioPlayer loads at the next audio step, plays from the call on the game clock, Stop keeps its place, the end clears it and
/// fires Ended; Play(t) and Stop(t) answer ids of one count, a stop scheduled ahead stops at its time, Cancel takes one back; the
/// mixer's clock is seconds less 2^32 in 1,024-sample blocks (tools/parity/probes/audio_player.luau, audio_mixer.luau)
#[test]
fn an_audio_player_loads_plays_ends_and_takes_scheduled_actions() {
    let (lines, missing) = run_lines(
        "player",
        "client",
        r##"
	local Frame = 0
	game:GetService("RunService").Heartbeat:Connect(function() Frame += 1 end)
	local A = Instance.new("AudioPlayer")
	A.Ended:Connect(function(...) print(`{Frame} Ended {select("#", ...)}`) end)
	A.Changed:Connect(function(P) if P == "IsReady" or P == "TimeLength" or P == "IsPlaying" then print(`{Frame} {P}`) end end)
	A.Asset = "rbxassetid://9100000006"
	print("names", A.AssetId, A.AudioContent.Uri)
	task.wait()
	Frame = 0
	A.Parent = workspace
	print("parented", A.IsReady)
	task.wait()
	print("loaded", A.IsReady, A.TimeLength)
	print("play", A:Play(), A.IsPlaying)
	for _ = 1, 6 do task.wait() end
	print("moved", A.TimePosition > 0.09 and A.TimePosition < 0.11)
	print("stop", A:Stop(), A.IsPlaying)
	local Held = A.TimePosition
	task.wait()
	print("kept", A.TimePosition == Held)
	A:Play()
	while A.IsPlaying do task.wait() end
	print("ended", A.TimePosition)
	A.PlaybackSpeed, A.Volume = 50, 0 / 0
	print("limits", A.PlaybackSpeed, A.Volume)
	A.PlaybackSpeed = 1
	local SoundService = game:GetService("SoundService")
	local Mixer = SoundService:GetMixerTime()
	local Blocks = (Mixer + 4294967296) * 48000 / 1024
	print("mixer", Mixer + 4294967296 > 0 and Mixer + 4294967296 < 1e6, math.abs(Blocks - math.round(Blocks)) < 1e-3)
	A.Asset = "rbxassetid://9100000007"
	task.wait()
	local Play = A:Play(SoundService:GetMixerTime() + 0.2)
	local Stop = A:Stop(SoundService:GetMixerTime() + 0.2)
	print("ids", Play, Stop, A.IsPlaying, A:Cancel(Play), A:Cancel(Play), A:Cancel(99))
	local Start = Frame
	while A.IsPlaying do task.wait() end
	print("stopped after", Frame - Start, A.TimePosition > 0.15)
	print("past", A:Play(SoundService:GetMixerTime() - 1), A.IsPlaying)
"##,
    );
    assert!(missing.is_empty(), "{missing:?}");
    let at = |wanted: &str| lines.iter().position(|line| line == wanted).unwrap_or_else(|| panic!("no {wanted:?} in {lines:#?}"));
    // (written outside the DataModel: Changed IsReady and TimeLength as the asset changes, nothing loads until it comes in)
    assert_eq!(&lines[..3], ["names rbxassetid://9100000006 rbxassetid://9100000006", "0 IsReady", "0 TimeLength"]);
    assert!(at("parented false") < at("1 IsReady") && at("1 IsReady") < at("1 TimeLength") && at("1 TimeLength") < at("loaded true 0.5"));
    assert!(at("play nil true") < at("moved true") && at("stop nil false") < at("kept true"));
    let ended = lines.iter().position(|line| line.ends_with(" Ended 0")).expect("Ended");
    assert!(ended < at("ended 0"));
    assert!(lines.contains(&"limits 20 1".to_string()), "{lines:#?}");
    assert!(lines.contains(&"mixer true true".to_string()), "{lines:#?}");
    assert!(lines.contains(&"ids 0 1 true true false false".to_string()), "{lines:#?}");
    let stopped = lines.iter().find(|line| line.starts_with("stopped after ")).unwrap();
    let frames: u32 = stopped.split(' ').nth(2).unwrap().parse().unwrap();
    assert!((11..=14).contains(&frames) && stopped.ends_with("true"), "{stopped}");
    assert!(lines.contains(&"past nil true".to_string()), "{lines:#?}");
}

/// When an emitter's or a listener's place is read between two audio steps, with physics on and off: both parts move, one write
/// follows (tools/parity/probes/audio_place_reads.luau, audio_place_entry.luau)
#[test]
fn places_are_read_when_the_emitter_or_listener_itself_changes() {
    let source = r#"
local function Holder(X, Parent)
	local Part = Instance.new("Part")
	Part.Anchored, Part.CFrame, Part.Parent = true, CFrame.new(X, 100, 0), Parent
	return Part
end
local Model = Instance.new("Model")
Model.Parent = workspace
local EP, LP = Holder(0, workspace), Holder(20, Model)
local E, Li = Instance.new("AudioEmitter"), Instance.new("AudioListener")
E.Parent, Li.Parent = EP, LP
local function Read()
	local Heard = E:GetAudibilityFor(Li)
	return if Heard == 0 then "silent" else tostring(math.round(4 / Heard))
end
local function Try(What, Write)
	EP.CFrame, LP.CFrame = CFrame.new(0, 100, 0), CFrame.new(20, 100, 0)
	task.wait()
	task.wait()
	EP.CFrame, LP.CFrame = CFrame.new(-20, 100, 0), CFrame.new(60, 100, 0)
	Write()
	local Now = Read()
	task.wait()
	print(What, Now, Read())
end
Try("nothing", function() end)
Try("part Color", function() LP.Color = Color3.new(1, 0, 0) end)
Try("part Name", function() LP.Name = "Ear" end)
Try("model away and back", function() Model.Parent = nil Model.Parent = workspace end)
Try("listener Name", function() Li.Name = "Ear" end)
Try("listener Name again", function() Li.Name = "Ear" end)
Try("listener attribute", function() Li:SetAttribute("A", 1) end)
Try("listener tag", function() Li:AddTag("T") end)
Try("listener Parent", function() Li.Parent = workspace Li.Parent = LP end)
Try("emitter Name", function() E.Name = "Mouth" end)
Try("emitter bounds", function() E.DistanceAttenuationBounds = NumberRange.new(4, 9999) end)
Try("emitter curve", function() E:SetDistanceAttenuation({}) end)
local New, Late = Holder(20), Instance.new("AudioListener")
Late.Parent = New
New.CFrame = CFrame.new(30, 100, 0)
New.Parent = workspace
Li = Late
EP.CFrame = CFrame.new(0, 100, 0)
E.Name = "Voice"
print("came in", Read())
"#;
    let want = [
        "nothing 20 80", "part Color 20 80", "part Name 20 80", "model away and back 20 80", "listener Name 60 80", "listener Name again 20 80",
        "listener attribute 60 80", "listener tag 60 80", "listener Parent 60 80", "emitter Name 40 80", "emitter bounds 40 80",
        "emitter curve 20 80", "came in 30",
    ];
    for context in ["server", "client"] {
        for physics in ["on", "off"] {
            let (lines, _) = run_with("places", context, source, physics);
            assert_eq!(lines, want, "{context}, physics {physics}");
        }
    }
}

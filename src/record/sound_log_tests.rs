//! The sound log (record/mod.rs `Inner::hear`, world/sound.rs `Change`): `r-engine record` runs of harnesses on own Ogg Vorbis tones
//! (tests/data/sounds) placed in the run's download cache, so no asset is fetched. The shared fixture,
//! tests/data/sound-log/events.json, is what the recorder writes of tests/data/sound-log/harness.luau (a renderer's mixer reads it).

use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use crate::{launch::Host, record::run};

/// The tones a harness can name, as `rbxassetid://<id>`: the file and its id in the cache (2 s and 0.5 s)
const TONES: [(&str, u64); 2] = [("two_44k_mono.ogg", 9100000007), ("half_44k_mono.ogg", 9100000006)];

const PRELUDE: &str = r#"
local TWO, HALF = "rbxassetid://9100000007", "rbxassetid://9100000006"
local function Frames(Count)
	for _ = 1, Count do
		task.wait()
	end
end
local function New(Id, Name, Parent)
	local S = Instance.new("Sound")
	S.Name = Name
	S.SoundId = Id
	S.Parent = Parent or workspace
	return S
end
"#;

static DIRS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A run's repository: the tones in its download cache, an empty project.
fn scratch(name: &str) -> PathBuf {
    let unique = DIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-sound-log-{name}-{}-{nanos}-{unique}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let cache = crate::state_dir(&dir).join("sounds");
    std::fs::create_dir_all(&cache).unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
    for (file, id) in TONES {
        std::fs::copy(data.join(file), cache.join(id.to_string())).unwrap();
    }
    dir
}

/// Records the harness file `source` for `seconds` (offline, `extra` words after), returning events.json's text and the summary.
fn record_file(name: &str, source: &str, seconds: f64, extra: &[&str]) -> (String, Json) {
    let dir = scratch(name);
    let harness = dir.join("Sounds.luau");
    std::fs::write(&harness, source).unwrap();
    let out = dir.join("out");
    let mut words: Vec<String> = [
        "--harness", &harness.to_string_lossy(), "--roots", &dir.join("empty").to_string_lossy(), "--repo", &dir.to_string_lossy(), "--offline",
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
    (events, summary)
}

/// Records a client's harness body (the prelude's helpers in scope).
fn record(name: &str, body: &str, seconds: f64) -> (Json, Json) {
    let (events, summary) = record_file(name, &format!("{PRELUDE}\nreturn function(Context)\n{body}\nend\n"), seconds, &[]);
    (serde_json::from_str(&events).unwrap(), summary)
}

/// The sound log's rows.
fn rows(events: &Json) -> Vec<Json> {
    assert_eq!(events["soundVersion"], 2, "{events}");
    events["sounds"].as_array().unwrap().clone()
}

/// Each row as `event voice name` (the path's last name), with `local` marked.
fn brief(rows: &[Json]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let name = row["sound"].as_str().unwrap().rsplit('.').next().unwrap().to_string();
            let local = if row["local"] == true { " local" } else { "" };
            format!("{} {} {name}{local}", row["event"].as_str().unwrap(), row["voice"])
        })
        .collect()
}

fn number(row: &Json, key: &str) -> f64 {
    row[key].as_f64().unwrap_or_else(|| panic!("no {key} in {row}"))
}

fn near(value: f64, wanted: f64, what: &str) {
    assert!((value - wanted).abs() < 1e-4, "{what}: {value}, not {wanted}");
}

/// tests/data/sound-log/events.json is what the recorder writes of harness.luau, byte for byte (`R_ENGINE_WRITE_SOUND_FIXTURE=1`
/// rewrites it), and it holds every row kind, a loop, both regions, a seek, a group and two voices on one path.
#[test]
fn the_shared_fixture_is_what_the_recorder_writes() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sound-log");
    let source = std::fs::read_to_string(data.join("harness.luau")).unwrap();
    let (events, summary) = record_file("fixture", &source, 1.5, &[]);
    let fixture = data.join("events.json");
    if std::env::var_os("R_ENGINE_WRITE_SOUND_FIXTURE").is_some() {
        std::fs::write(&fixture, &events).unwrap();
    }
    let kept = std::fs::read_to_string(&fixture).unwrap_or_default().replace("\r\n", "\n");
    assert_eq!(events, kept, "the recorder no longer writes tests/data/sound-log/events.json: rewrite it with R_ENGINE_WRITE_SOUND_FIXTURE=1 once the change is meant");
    let events: Json = serde_json::from_str(&events).unwrap();
    let rows = rows(&events);
    assert_eq!(
        brief(&rows),
        ["play 1 Tone", "set 1 Tone", "set 1 Tone", "pause 1 Tone", "resume 1 Tone", "play 2 Tone", "end 1 Tone", "set 2 Tone", "stop 2 Tone", "play 3 Tone local", "play 4 Tone", "stop 4 Tone"]
    );
    assert!(rows.iter().all(|row| row["sound"] == "Workspace.Speaker.Tone"), "two Sounds, one path");
    // the first play is heard at its call, before frame 0's sample, its asset still loading
    assert_eq!((number(&rows[0], "time"), rows[0]["frame"].as_u64()), (0.0, Some(0)));
    near(number(&rows[0], "timePosition"), 0.0, "the first play");
    near(number(&rows[0], "groupVolume"), 0.5, "the group's gain");
    near(number(&rows[1], "timePosition"), 1.5, "the seek");
    near(number(&rows[2], "volume"), 0.25, "the volume");
    near(number(&rows[3], "timePosition"), number(&rows[4], "timePosition"), "a resume from where it held");
    near(number(&rows[3], "timePosition"), 1.5 + number(&rows[3], "time") - number(&rows[1], "time"), "the held playhead");
    // the short tone plays from its region's start and loops within the loop region
    assert_eq!(rows[5]["looped"], true);
    assert_eq!(rows[5]["playbackRegion"], serde_json::json!([0.1, 0.4]));
    assert_eq!(rows[5]["loopRegion"], serde_json::json!([0.2, 0.33]));
    near(number(&rows[5], "timePosition"), 0.1, "the region's start");
    assert_eq!(rows[0]["playbackRegion"], Json::Null);
    // the natural end, 0.45 s of playing after the resume
    near(number(&rows[6], "time") - number(&rows[4], "time"), 2.0 - number(&rows[4], "timePosition"), "the end");
    near(number(&rows[7], "playbackSpeed"), 2.0, "the speed");
    let looped = number(&rows[7], "timePosition");
    assert!((0.2..0.33).contains(&looped), "the loop goes round within its region: {looped}");
    near(number(&rows[9], "timePosition"), 0.0, "a local play starts at the TimePosition a read gives: 0 after the natural end");
    assert_eq!(summary["sounds"], 5, "the starts: plays, resumes, local plays");
    // its Sounds play flat: no place on any row and no listener (the file a recorder wrote before voices had places)
    assert!(rows.iter().all(|row| row.get("emitter").is_none() && row.get("rollOffMode").is_none()), "flat rows carry no place");
    assert!(events.get("listener").is_none(), "no listener without a placed voice");
}

/// Each `set` that only places a voice anew carries the playhead a reader that started the voice from the voice's previous row
/// has reached (r-object's audio.rs Voice: held to the played part's start, on by time × speed, round the loop), unrounded: a flat
/// reader that starts the voice again at every row plays on without a seam. `lengths`: each sound id's asset length.
fn seamless(rows: &[Json], lengths: &[(&str, f64)]) -> usize {
    let transport = ["soundId", "volume", "groupVolume", "playbackSpeed", "looped", "playbackRegion", "loopRegion"];
    let mut checked = 0;
    let mut last: std::collections::HashMap<u64, &Json> = std::collections::HashMap::new();
    for row in rows {
        let voice = row["voice"].as_u64().unwrap();
        if let Some(prev) = last.get(&voice)
            && row["event"] == "set"
            && transport.iter().all(|key| row[key] == prev[key])
            && ["emitter", "rollOffMode", "rollOffMinDistance", "rollOffMaxDistance", "rollOffScale", "dopplerScale", "distanceFactor"].iter().any(|key| row.get(key) != prev.get(key))
        {
            let length = lengths.iter().find(|(id, _)| row["soundId"] == *id).map_or(f64::INFINITY, |(_, length)| *length);
            let at = number(prev, "timePosition") + (number(row, "time") - number(prev, "time")) * number(prev, "playbackSpeed");
            let wanted = if prev["looped"] == true && at >= length { at % length } else { at };
            let got = number(row, "timePosition");
            assert!((got - wanted).abs() < 1e-9, "voice {voice} moves on from {got}, a reader has it at {wanted}: {row}");
            checked += 1;
        }
        last.insert(voice, row);
    }
    checked
}

/// tests/data/sound-log/spatial/events.json is what the recorder writes of spatial/harness.luau, byte for byte
/// (`R_ENGINE_WRITE_SOUND_FIXTURE=1` rewrites it): where each voice is heard from (#80 D), the rows that only place a voice anew, and the
/// listener (a renderer's mixer reads it)
#[test]
fn the_spatial_fixture_is_what_the_recorder_writes() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sound-log").join("spatial");
    let source = std::fs::read_to_string(data.join("harness.luau")).unwrap();
    let (events, _) = record_file("spatial", &source, 1.5, &[]);
    let fixture = data.join("events.json");
    if std::env::var_os("R_ENGINE_WRITE_SOUND_FIXTURE").is_some() {
        std::fs::write(&fixture, &events).unwrap();
    }
    let kept = std::fs::read_to_string(&fixture).unwrap_or_default().replace("\r\n", "\n");
    assert_eq!(events, kept, "the recorder no longer writes tests/data/sound-log/spatial/events.json: rewrite it with R_ENGINE_WRITE_SOUND_FIXTURE=1 once the change is meant");
    let events: Json = serde_json::from_str(&events).unwrap();
    let rows = rows(&events);
    // the flat Sound's rows carry no place; every row of the others does
    for row in &rows {
        assert_eq!(row.get("emitter").is_none(), row["sound"] == "Workspace.Flat", "{row}");
    }
    let of = |name: &str| -> Vec<&Json> { rows.iter().filter(|row| row["sound"].as_str().unwrap().ends_with(name)).collect() };
    let tone = of("Tone");
    assert_eq!(tone[0]["event"], "play");
    assert_eq!(tone[0]["emitter"], serde_json::json!({ "kind": "BasePart", "path": "Workspace.Speaker", "position": [0.0, 10.0, -5.0] }));
    assert_eq!((tone[0]["rollOffMode"].as_str(), number(tone[0], "rollOffMinDistance"), number(tone[0], "rollOffMaxDistance"), number(tone[0], "rollOffScale")), (Some("Linear"), 4.0, 40.0, 1.0));
    // a set a frame while the part moves, to x = 30, none while it keeps still, then the roll-off, flat, placed again, stop
    let moves: Vec<f64> = tone.iter().filter(|row| row["event"] == "set" && row["emitter"].is_object() && number(row, "rollOffMaxDistance") == 40.0).map(|row| row["emitter"]["position"][0].as_f64().unwrap()).collect();
    assert_eq!(moves, (1..=30).map(f64::from).collect::<Vec<_>>(), "one set a frame as it moves");
    let tail: Vec<String> = tone.iter().skip(31).map(|row| format!("{} {}", row["event"].as_str().unwrap(), row["emitter"].get("position").map_or("null".to_string(), |at| at.to_string()))).collect();
    assert_eq!(tail, ["set [30.0,10.0,-5.0]", "set null", "set [30.0,10.0,-5.0]", "stop [30.0,10.0,-5.0]"]);
    assert_eq!(number(tone[31], "rollOffMaxDistance"), 20.0);
    // SoundService's DopplerScale and DistanceFactor on every placed row, as a client has them by default
    assert!(tone.iter().filter(|row| row["emitter"].is_object()).all(|row| number(row, "dopplerScale") == 1.0 && number(row, "distanceFactor") == 3.33));
    assert!(tone[32].get("dopplerScale").is_none(), "a flat row has no Doppler"); 
    assert!(tone[32].get("rollOffMode").is_none(), "a flat row has no roll-off");
    // the Sound in the attachment of the turned part, heard at the attachment's world position
    let chime = of("Chime");
    assert_eq!(chime[0]["emitter"], serde_json::json!({ "kind": "Attachment", "path": "Workspace.Post.Bell", "position": [4.0, 10.0, 0.0] }));
    assert_eq!(chime.iter().map(|row| row["event"].as_str().unwrap()).collect::<Vec<_>>(), ["play", "stop"], "a still emitter writes nothing");
    assert_eq!(seamless(&rows, &[("rbxassetid://9100000007", 2.0), ("rbxassetid://9100000006", 0.5)]), 33);
    // the listener: the CFrame, the part's CFrame, the camera's
    let listener: Vec<Vec<f64>> = events["listener"].as_array().unwrap().iter().map(|entry| entry["cframe"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()).collect();
    assert_eq!(listener.len(), 3, "{listener:?}");
    assert_eq!(listener[0], [0.0, 10.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    assert_eq!(&listener[1][..3], [10.0, 10.0, 0.0]);
    near(listener[1][5], 1.0, "the part's turn");
    assert_eq!(&listener[2][..3], [0.0, 10.0, 10.0]);
}

/// A local play is heard from where its Sound's parent was at the call, and stays there (a 0.747 client: the part moved, or the
/// Sound reparented, while the copy plays changes nothing): its one row carries that place; a flat Sound's local play none
#[test]
fn a_local_play_is_heard_from_where_its_sound_was() {
    let (events, _) = record(
        "local-placed",
        r#"
	local P = Instance.new("Part")
	P.Anchored = true
	P.Position = Vector3.new(30, 0, 0)
	P.Parent = workspace
	local S = New(HALF, "Bell", P)
	S.RollOffMinDistance = 4
	Frames(2)
	game:GetService("SoundService"):PlayLocalSound(S)
	Frames(2)
	P.Position = Vector3.new(-30, 0, 0)
	Frames(3)
	local F = New(HALF, "Flat")
	Frames(2)
	game:GetService("SoundService"):PlayLocalSound(F)
"#,
        0.3,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Bell local", "play 2 Flat local"]);
    assert_eq!(rows[0]["emitter"], serde_json::json!({ "kind": "BasePart", "path": "Workspace.Part", "position": [30.0, 0.0, 0.0] }));
    assert_eq!(number(&rows[0], "rollOffMinDistance"), 4.0);
    assert!(rows[1].get("emitter").is_none(), "a flat Sound's local play is flat");
    assert!(!events["listener"].as_array().unwrap().is_empty(), "a placed local play brings the listener");
}

/// SoundService's DopplerScale and DistanceFactor are sampled with the rest of a placed voice's state: a change writes a `set`
#[test]
fn a_doppler_change_places_the_voice_anew() {
    let (events, _) = record(
        "doppler-fields",
        r#"
	local P = Instance.new("Part")
	P.Anchored = true
	P.Position = Vector3.new(0, 0, -20)
	P.Parent = workspace
	local S = New(TWO, "Hum", P)
	S.Looped = true
	S:Play()
	Frames(3)
	game:GetService("SoundService").DopplerScale = 2
	Frames(2)
	game:GetService("SoundService").DistanceFactor = 10
	Frames(2)
"#,
        0.3,
    );
    let rows = rows(&events);
    let got: Vec<(String, f64, f64)> = rows.iter().map(|row| (row["event"].as_str().unwrap().to_string(), number(row, "dopplerScale"), number(row, "distanceFactor"))).collect();
    assert_eq!(got, [("play".to_string(), 1.0, 3.33), ("set".to_string(), 2.0, 3.33), ("set".to_string(), 2.0, 10.0)]);
    assert_eq!(seamless(&rows, &[("rbxassetid://9100000007", 2.0)]), 2);
}

/// A write to a placed Sound (a Volume fade) carries where the Sound is heard from at the write: from its last row's place while
/// nothing of it changed, and anew after its part moved, the part was renamed, the Sound's roll-off or SoundService's RolloffScale
/// changed in the same frame, or something else was renamed (the part's path is looked at again and kept)
#[test]
fn a_placed_voice_s_writes_carry_its_place_at_the_write() {
    let (events, _) = record(
        "placed-writes",
        r#"
	local P = Instance.new("Part")
	P.Name = "Speaker"
	P.Anchored = true
	P.Position = Vector3.new(0, 10, -5)
	P.Parent = workspace
	local Other = Instance.new("Folder")
	Other.Parent = workspace
	local S = New(TWO, "Tone", P)
	S.Looped = true
	S:Play()
	Frames(2)
	S.Volume = 0.4
	Frames(1)
	P.Position = Vector3.new(3, 10, -5)
	S.Volume = 0.3
	Frames(1)
	P.Name = "Box"
	S.Volume = 0.2
	Frames(1)
	S.RollOffMaxDistance = 50
	S.Volume = 0.1
	Frames(1)
	game:GetService("SoundService").RolloffScale = 2
	S.Volume = 0.15
	Frames(1)
	Other.Name = "Elsewhere"
	S.Volume = 0.25
	Frames(1)
	S.Volume = 0.5
	S.Volume = 0.45
	Frames(1)
"#,
        0.4,
    );
    let rows = rows(&events);
    let got: Vec<String> = rows
        .iter()
        .map(|row| {
            format!(
                "{} {} {} {} {} {}",
                row["event"].as_str().unwrap(),
                row["volume"],
                row["emitter"]["path"].as_str().unwrap(),
                row["emitter"]["position"],
                row["rollOffMaxDistance"],
                row["rollOffScale"]
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            "play 0.5 Workspace.Speaker [0.0,10.0,-5.0] 10000.0 1.0",
            "set 0.4 Workspace.Speaker [0.0,10.0,-5.0] 10000.0 1.0",
            "set 0.3 Workspace.Speaker [3.0,10.0,-5.0] 10000.0 1.0",
            "set 0.2 Workspace.Box [3.0,10.0,-5.0] 10000.0 1.0",
            "set 0.1 Workspace.Box [3.0,10.0,-5.0] 50.0 1.0",
            "set 0.15 Workspace.Box [3.0,10.0,-5.0] 50.0 2.0",
            "set 0.25 Workspace.Box [3.0,10.0,-5.0] 50.0 2.0",
            "set 0.5 Workspace.Box [3.0,10.0,-5.0] 50.0 2.0",
            "set 0.45 Workspace.Box [3.0,10.0,-5.0] 50.0 2.0",
        ],
        "a row a write, each placed where the Sound was heard from then (no row of its own for a place a write already gave)"
    );
}

/// Many voices moving in one frame: a row each a frame, each playing on without a seam; a listener that never moves is one entry
#[test]
fn many_voices_moving_at_once_each_play_on_without_a_seam() {
    let (events, _) = record(
        "many-moving",
        r#"
	local Sounds = {}
	for Index = 1, 12 do
		local P = Instance.new("Part")
		P.Anchored = true
		P.Position = Vector3.new(Index, 0, -10)
		P.Parent = workspace
		local S = New(if Index % 2 == 0 then TWO else HALF, "Voice" .. Index, P)
		S.Looped = true
		S:Play()
		table.insert(Sounds, S)
	end
	Frames(2)
	for Step = 1, 20 do
		for Index, S in Sounds do
			S.Parent.Position = Vector3.new(Index, Step * 0.5, -10)
			if Step == 10 then
				S.RollOffMode = Enum.RollOffMode.LinearSquare -- the same frame: one row
			end
		end
		task.wait()
	end
"#,
        0.8,
    );
    let rows = rows(&events);
    let mut per_frame: std::collections::HashMap<(u64, u64), usize> = std::collections::HashMap::new();
    for row in rows.iter().filter(|row| row["event"] == "set") {
        *per_frame.entry((row["voice"].as_u64().unwrap(), row["frame"].as_u64().unwrap())).or_default() += 1;
    }
    assert!(per_frame.values().all(|&count| count == 1), "a row a voice a frame");
    assert_eq!(per_frame.len(), 12 * 20);
    assert_eq!(seamless(&rows, &[("rbxassetid://9100000007", 2.0), ("rbxassetid://9100000006", 0.5)]), 12 * 20);
    assert_eq!(events["listener"].as_array().unwrap().len(), 1, "the camera keeps still");
}

/// Two changes before a sample keep their own values, a rename shows from the change after it, and a Sound destroyed (and freed)
/// before the sample still closes its voice
#[test]
fn changes_in_one_frame_keep_their_own_values() {
    let (events, _) = record(
        "one-frame",
        r#"
local A = New(TWO, "First")
A:Play()
Frames(2)
A.Volume = 0.2
A.Name = "Renamed"
A.Volume = 0.3
A:Destroy()
A = nil
"#,
        0.2,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 First", "set 1 First", "set 1 Renamed", "stop 1 Renamed"]);
    near(number(&rows[1], "volume"), 0.2, "the first write");
    near(number(&rows[2], "volume"), 0.3, "the second");
    assert_eq!(rows[1]["frame"], rows[3]["frame"], "one frame");
}

/// A Playing write is heard as Resume or Pause; a Play of a playing Sound starts its voice again, as does one after a Pause; Stop
/// closes it and the next start is a new voice; Stop of a held Sound changes nothing
#[test]
fn transport_writes_and_calls_keep_or_open_voices() {
    let (events, summary) = record(
        "transport",
        r#"
local A = New(TWO, "Tone")
Frames(2)
A.Playing = true
Frames(3)
A.Playing = false
Frames(2)
A.Playing = true
Frames(2)
A:Play()
Frames(2)
A:Pause()
A:Stop()
A:Play()
Frames(2)
A:Stop()
A:Resume()
Frames(2)
A:Stop()
"#,
        0.5,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["resume 1 Tone", "pause 1 Tone", "resume 1 Tone", "play 1 Tone", "pause 1 Tone", "play 1 Tone", "stop 1 Tone", "resume 2 Tone", "stop 2 Tone"]);
    near(number(&rows[3], "timePosition"), 0.0, "a Play starts again");
    assert_eq!(summary["sounds"], 5);
}

/// A Sound whose asset does not load, or that has no SoundId, is never heard (the run says why); a recording without sounds still
/// says its version and has an empty log
#[test]
fn a_sound_that_does_not_load_is_never_heard() {
    let (events, summary) = record(
        "unheard",
        r#"
local Missing = New("rbxassetid://9100000099", "Missing")
Missing:Play()
local Empty = New("", "Empty")
Empty:Play()
game:GetService("SoundService"):PlayLocalSound(Empty)
Frames(3)
Missing:Stop()
"#,
        0.2,
    );
    assert_eq!(rows(&events), Vec::<Json>::new());
    assert_eq!(summary["sounds"], 0);
    assert!(events["output"].as_array().unwrap().iter().any(|line| line["message"].as_str().unwrap().starts_with("Failed to load sound rbxassetid://9100000099")), "{events}");
    let (events, _) = record("silent", "Frames(2)", 0.1);
    assert_eq!(events["soundVersion"], 2);
    assert_eq!(events["sounds"], serde_json::json!([]));
}

/// Each local play is a voice of its own, two in one frame included, beside the Sound's own playback
#[test]
fn local_plays_are_voices_of_their_own() {
    let (events, _) = record(
        "local",
        r#"
local A = New(HALF, "Ping")
A:Play()
Frames(2)
local Service = game:GetService("SoundService")
Service:PlayLocalSound(A)
Service:PlayLocalSound(A)
A.Volume = 0.1
"#,
        0.2,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Ping", "play 2 Ping local", "play 3 Ping local", "set 1 Ping"]);
    assert_eq!(rows[1]["time"], rows[2]["time"]);
}

/// The time of the first output line `text` printed.
fn printed_at(events: &Json, text: &str) -> f64 {
    let line = events["output"].as_array().unwrap().iter().find(|line| line["message"] == text).unwrap_or_else(|| panic!("no line {text:?} in {events}"));
    number(line, "time")
}

/// A Play() is heard at its call, as a client's audio starts in the call's mixer block (S01 kit start.luau, 16 plays a kind over two
/// sessions): a clone of a loaded Sound (loaded once parented) and a Sound whose asset is still loading alike
#[test]
fn a_play_is_heard_at_its_call() {
    let (events, _) = record(
        "at-call",
        r#"
local T = New(TWO, "Template")
Frames(2)
print("call")
local C = T:Clone()
C.Name = "Clone"
C.Parent = workspace
C:Play()
local F = New(HALF, "Fresh")
F:Play()
Frames(2)
"#,
        0.2,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Clone", "play 2 Fresh"]);
    let call = printed_at(&events, "call");
    for row in &rows {
        near(number(row, "time"), call, "heard at the call");
        near(number(row, "timePosition"), 0.0, "from the start");
    }
}

/// A copy (PlayLocalSound's, PlayOnRemove's) plays once from the Sound's TimePosition as a read gives it, never looped; PlayOnRemove's
/// for each removal from the DataModel (Destroy, an ancestor's Parent nil or Destroy), a clone of a template with it set alike, heard
/// from the part the Sound was in, none for a Sound never in the DataModel or with PlayOnRemove off (S01 kit local.luau, remove.luau, loops.luau; two sessions)
#[test]
fn copies_play_once_from_the_read() {
    let (events, _) = record(
        "copies",
        r#"
local Service = game:GetService("SoundService")
local A = New(TWO, "A")
A.Looped = true
A:Play()
Frames(30)
Service:PlayLocalSound(A)
A:Pause()
local P = Instance.new("Part")
P.Anchored = true
P.Position = Vector3.new(30, 0, 0)
P.Parent = workspace
local B = New(HALF, "B", P)
B.PlayOnRemove = true
B.TimePosition = 0.2
Frames(2)
B:Destroy()
local F = Instance.new("Folder")
F.Parent = workspace
local C = New(HALF, "C", F)
C.PlayOnRemove = true
Frames(1)
F.Parent = nil
F.Parent = workspace
F:Destroy()
local D = Instance.new("Sound")
D.SoundId = HALF
D.PlayOnRemove = true
D:Destroy()
local E = New(HALF, "E")
E.PlayOnRemove = true
E.PlayOnRemove = false
E:Destroy()
local G = Instance.new("Sound")
G.SoundId = HALF
G.PlayOnRemove = true
local H = G:Clone()
H.Name = "H"
H.Parent = workspace
Frames(1)
H:Destroy()
Frames(1)
"#,
        0.8,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 A", "play 2 A local", "pause 1 A", "play 3 B", "play 4 C", "play 5 C", "play 6 H"]);
    near(number(&rows[1], "timePosition"), 0.5, "a local copy of a playing Sound: its playhead");
    assert!([1, 3, 4, 5, 6].iter().all(|&at| rows[at]["looped"] == false), "copies never loop: {rows:#?}");
    assert!(rows[3..].iter().all(|row| row["local"] == false), "PlayOnRemove's copies are no local plays: {rows:#?}");
    near(number(&rows[3], "timePosition"), 0.2, "PlayOnRemove's copy: the TimePosition written");
    assert_eq!(rows[3]["sound"], "Workspace.Part.B");
    assert_eq!(rows[3]["emitter"]["kind"], "BasePart");
    assert_eq!(rows[3]["emitter"]["position"], serde_json::json!([30.0, 0.0, 0.0]));
    assert_eq!((rows[4]["sound"].as_str(), rows[5]["sound"].as_str()), (Some("Workspace.Folder.C"), Some("Workspace.Folder.C")));
    assert_eq!(rows[4]["time"], rows[5]["time"]);
}

/// A TimePosition written before the playback region of a playing Sound is heard at the write from the region's start, as a client's
/// audio goes there; a region that leaves the playhead behind is heard at the next step, where r-engine's playhead and a client's audio
/// take it a frame after the write (S01 kit seek.luau, two sessions: +15 to +22 ms against a write's -4 to +7)
#[test]
fn a_seek_is_heard_at_the_write_and_a_region_at_the_next_step() {
    let (events, _) = record(
        "region-seek",
        r#"
local S = New(TWO, "S")
Frames(1)
S.PlaybackRegionsEnabled = true
S.PlaybackRegion = NumberRange.new(1, 2)
S:Play()
Frames(3)
print("seek")
S.TimePosition = 0.25
Frames(3)
print("region")
S.PlaybackRegion = NumberRange.new(1.5, 2)
Frames(2)
S:Pause()
"#,
        0.3,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 S", "set 1 S", "set 1 S", "pause 1 S"]);
    near(number(&rows[1], "time"), printed_at(&events, "seek"), "the seek, at the write");
    near(number(&rows[1], "timePosition"), 1.0, "from the region's start");
    near(number(&rows[2], "time"), printed_at(&events, "region") + 1.0 / 60.0, "the region, at the next step");
    near(number(&rows[2], "timePosition"), 1.5, "from the new region's start");
    // (a pause holds the playhead's read: whole milliseconds)
    let on = 1.5 + number(&rows[3], "time") - number(&rows[2], "time");
    near(number(&rows[3], "timePosition"), (on * 1000.0).round() / 1000.0, "on from there");
}

/// The group gain is the SoundGroup's Volume times its parent groups'; a group's change writes a row for each voice it changes
#[test]
fn a_groups_volume_reaches_its_voices() {
    let (events, _) = record(
        "groups",
        r#"
local Service = game:GetService("SoundService")
local Outer = Instance.new("SoundGroup")
Outer.Volume = 0.5
Outer.Parent = Service
local Inner = Instance.new("SoundGroup")
Inner.Volume = 0.8
Inner.Parent = Outer
local A = New(TWO, "Grouped")
A.SoundGroup = Inner
local B = New(TWO, "Plain")
A:Play()
B:Play()
Frames(2)
Outer.Volume = 0.25
Inner.Parent = Service
A.SoundGroup = nil
"#,
        0.2,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Grouped", "play 2 Plain", "set 1 Grouped", "set 1 Grouped", "set 1 Grouped"]);
    let gains: Vec<f64> = rows.iter().map(|row| number(row, "groupVolume")).collect();
    assert_eq!(gains, [0.4, 1.0, 0.2, 0.8, 1.0]);
}

/// A group outside the DataModel gives no gain, whether it left itself, with a Folder holding it or destroyed (a 0.747 client's
/// mix, parity S03); back in, its gain is heard again. A move that keeps it in writes nothing.
#[test]
fn a_group_outside_the_data_model_gives_no_gain() {
    let (events, _) = record(
        "group-outside",
        r#"
local Service = game:GetService("SoundService")
local Outer = Instance.new("SoundGroup")
Outer.Volume = 0.5
Outer.Parent = Service
local Inner = Instance.new("SoundGroup")
Inner.Volume = 0.8
Inner.Parent = Outer
local A = New(TWO, "Grouped")
A.SoundGroup = Inner
A:Play()
Frames(2)
Outer.Parent = nil
Frames(1)
Outer.Parent = Service
Frames(1)
local Holder = Instance.new("Folder")
Holder.Parent = Service
Outer.Parent = Holder
Frames(1)
Holder.Parent = nil
Frames(1)
Holder.Parent = Service
Frames(1)
Inner:Destroy()
"#,
        0.3,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Grouped", "set 1 Grouped", "set 1 Grouped", "set 1 Grouped", "set 1 Grouped", "set 1 Grouped"]);
    let gains: Vec<f64> = rows.iter().map(|row| number(row, "groupVolume")).collect();
    assert_eq!(gains, [0.4, 1.0, 0.4, 1.0, 0.4, 1.0]);
}

/// A copy plays in the group its Sound had at the call and follows that group's gain while it plays, with a `set` from where its
/// playhead is (a 0.747 client's, parity S03): not the Sound's later group, nothing once the group left the DataModel (it plays
/// without one from then on, the group put back or not), nothing after its end.
#[test]
fn a_copy_follows_its_group() {
    let (events, _) = record(
        "copy-group",
        r#"
local Service = game:GetService("SoundService")
local K = Instance.new("SoundGroup")
K.Volume = 0.5
K.Parent = Service
local J = Instance.new("SoundGroup")
J.Volume = 0.25
J.Parent = Service
local A = New(TWO, "Tone")
A.SoundGroup = K
local B = New(HALF, "Ping")
B.SoundGroup = K
B.PlayOnRemove = true
Frames(2)
Service:PlayLocalSound(A)
Frames(6)
K.Volume = 0.8
Frames(3)
A.SoundGroup = J
A.Volume = 1
Frames(3)
K.Parent = nil
Frames(3)
K.Parent = Service
K.Volume = 0.3
B:Destroy()
Frames(3)
K.Volume = 0.6
Frames(40)
K.Volume = 0.9
"#,
        1.5,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Tone local", "set 1 Tone local", "set 1 Tone local", "play 2 Ping", "set 2 Ping"]);
    let gains: Vec<f64> = rows.iter().map(|row| number(row, "groupVolume")).collect();
    assert_eq!(gains, [0.5, 0.8, 1.0, 0.3, 0.6]);
    for (set, play) in [(1, 0), (2, 0), (4, 3)] {
        let on = number(&rows[set], "time") - number(&rows[play], "time");
        near(number(&rows[set], "timePosition"), number(&rows[play], "timePosition") + on, "the copy's playhead at its set");
        assert_eq!(rows[set]["local"], rows[play]["local"]);
        assert_eq!(rows[set]["volume"], rows[play]["volume"]);
    }
}

/// Leaving the DataModel holds a voice and coming back resumes it where it held (after the asset loads again); a new SoundId
/// while it plays holds it until the new asset loads
#[test]
fn leaving_the_data_model_holds_the_voice() {
    let (events, _) = record(
        "leave",
        r#"
local A = New(TWO, "Tone")
A:Play()
Frames(3)
A.Parent = nil
Frames(2)
A.Parent = workspace
Frames(3)
A.SoundId = HALF
Frames(2)
"#,
        0.3,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Tone", "pause 1 Tone", "resume 1 Tone", "pause 1 Tone", "resume 1 Tone"]);
    near(number(&rows[1], "timePosition"), number(&rows[2], "timePosition"), "where it held");
    assert_eq!(rows[4]["soundId"], "rbxassetid://9100000006");
    assert!(number(&rows[2], "time") > number(&rows[1], "time"), "heard again when it loads");
}

/// A frame that ran over its length moves time() and so the playheads on further than the frames: its sample writes where each
/// heard playhead is
#[test]
fn a_long_frame_moves_the_heard_playheads() {
    let (events, _) = record(
        "long-frame",
        r#"
local Held = Instance.new("Folder")
local A = New(TWO, "Tone")
A:Play()
Frames(2)
local From = os.clock()
while os.clock() - From < 0.2 do
	for _ = 1, 100 do
		local _ = Held.Name
	end
end
Frames(2)
"#,
        0.2,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Tone", "set 1 Tone"]);
    let moved = number(&rows[1], "timePosition") - (number(&rows[1], "time") - number(&rows[0], "time"));
    assert!(moved > 0.04, "the playhead went on by more than the frames: {moved}");
}

/// A loopback client hears its server's Play as a play of its copy, and its own sounds; the server's recording hears only the
/// server's
#[test]
fn a_loopback_recording_hears_its_own_side() {
    let source = format!(
        r#"{PRELUDE}
return {{
	Server = function(Context)
		Frames(3)
		local A = New(TWO, "FromServer")
		Frames(2)
		A:Play()
		Frames(3)
		A:Stop()
	end,
	Client = function(Context)
		local Mine = New(HALF, "ClientOnly")
		Mine:Play()
	end,
}}
"#
    );
    let (client, _) = record_file("loopback-client", &source, 0.3, &["--run-context", "loopback"]);
    let (server, _) = record_file("loopback-server", &source, 0.3, &["--run-context", "loopback", "--record-side", "server"]);
    let client: Json = serde_json::from_str(&client).unwrap();
    let server: Json = serde_json::from_str(&server).unwrap();
    assert_eq!(brief(&rows(&client)), ["play 1 ClientOnly", "play 2 FromServer", "stop 2 FromServer"]);
    assert_eq!(brief(&rows(&server)), ["play 1 FromServer", "stop 1 FromServer"]);
}

/// The audio graph's helpers for a harness body: a node of a class in a parent with properties, a wire from one to another
const GRAPH: &str = r#"
local function Node(Class, Name, Parent, Props)
	local N = Instance.new(Class)
	N.Name = Name
	for Key, Value in Props or {} do
		N[Key] = Value
	end
	N.Parent = Parent or workspace
	return N
end
local function Wire(From, To)
	local W = Instance.new("Wire")
	W.SourceInstance = From
	W.TargetInstance = To
	W.Parent = From
	return W
end
local function Player(Id, Name, Volume)
	local P = Node("AudioPlayer", Name, workspace, { Asset = Id, Volume = Volume or 1 })
	while not P.IsReady do
		task.wait()
	end
	return P
end
"#;

/// Records a harness body with the graph's helpers too.
fn record_graph(name: &str, body: &str, seconds: f64) -> Json {
    let (events, _) = record_file(name, &format!("{PRELUDE}{GRAPH}\nreturn function(Context)\n{body}\nend\n"), seconds, &[]);
    serde_json::from_str(&events).unwrap()
}

/// An AudioPlayer wired to an AudioDeviceOutput is a voice of the sound log: a flat one whose `groupVolume` is the sum over its
/// paths of each path's fader gains (a bypassed fader counts 1, series faders multiply; agsl kit flat.luau, two sessions of a 0.747
/// client), opened at the sample after its Play, `set` when a fader or its own values change and `stop` at its Stop; a player
/// wired to an analyzer alone, or to an output out of the DataModel, writes nothing. A row without places has no new fields.
#[test]
fn a_wired_player_is_a_flat_voice_with_its_paths_gains() {
    let events = record_graph(
        "graph-flat",
        r#"
local Out = Node("AudioDeviceOutput", "Out", game:GetService("SoundService"))
local A = Player(TWO, "Music", 0.5)
local F1 = Node("AudioFader", "F1", workspace, { Volume = 0.5 })
local F2 = Node("AudioFader", "F2", workspace, { Volume = 2, Bypass = true })
Wire(A, F1)
Wire(F1, F2)
Wire(F2, Out)
Wire(A, Out)
local Quiet = Player(HALF, "Analyzed")
Wire(Quiet, Node("AudioAnalyzer", "Analyzer"))
local Away = Player(HALF, "Away")
local Loose = Node("AudioDeviceOutput", "Loose")
Wire(Away, Loose)
Loose.Parent = nil
A:Play()
Quiet:Play()
Away:Play()
Frames(3)
F1.Volume = 0.25
Frames(3)
F2.Bypass = false
Frames(3)
A.Volume = 1
A.PlaybackSpeed = 1.5
Frames(3)
A:Stop()
Frames(2)
"#,
        0.4,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Music", "set 1 Music", "set 1 Music", "set 1 Music", "stop 1 Music"]);
    let gains: Vec<f64> = rows.iter().map(|row| number(row, "groupVolume")).collect();
    assert_eq!(gains, [1.5, 1.25, 1.5, 1.5, 1.5]);
    let volumes: Vec<f64> = rows.iter().map(|row| number(row, "volume")).collect();
    assert_eq!(volumes, [0.5, 0.5, 0.5, 1.0, 1.0]);
    near(number(&rows[3], "playbackSpeed"), 1.5, "speed");
    assert_eq!(rows[0]["soundId"], "rbxassetid://9100000007");
    assert_eq!(rows[0]["sound"], "Workspace.Music");
    for row in &rows {
        assert!(row.get("ears").is_none() && row.get("effects").is_none() && row.get("emitter").is_none(), "{row}");
        assert!(number(row, "time") >= number(&rows[0], "time"));
    }
    // each row carries where the playhead is: one after another play on without a seam
    for pair in rows.windows(2) {
        let played = (number(&pair[1], "time") - number(&pair[0], "time")) * number(&pair[0], "playbackSpeed");
        near(number(&pair[1], "timePosition"), number(&pair[0], "timePosition") + played, "seamless");
    }
    assert!(events.get("listener").is_none(), "{events}");
}

/// Through an AudioEmitter heard by an AudioListener a player is a voice of its own with `groupVolume` 0 and `ears`: each ear's share
/// of the source, the audibility panned by Sound's law to the side the emitter is on (agsl kit spatial.luau): 10 studs to the right
/// it is all in the right ear at `GetAudibilityFor`; moved, a `set` with its new shares. Effects on a path are named once each.
/// Its natural end is an `end`.
#[test]
fn a_player_heard_through_an_emitter_has_ears() {
    let events = record_graph(
        "graph-ears",
        r#"
local Out = Node("AudioDeviceOutput", "Out", game:GetService("SoundService"))
local LP = Node("Part", "LP", workspace, { Anchored = true, CFrame = CFrame.new() })
local EP = Node("Part", "EP", workspace, { Anchored = true, CFrame = CFrame.new(10, 0, 0) })
local E = Node("AudioEmitter", "E", EP)
local L = Node("AudioListener", "L", LP)
local Filter = Node("AudioFilter", "Filter")
local A = Player(HALF, "Voice", 0.5)
Wire(A, E)
Wire(L, Filter)
Wire(Filter, Out)
A:Play()
Frames(2)
print("aud " .. E:GetAudibilityFor(L))
EP.CFrame = CFrame.new(-10, 0, 0)
Frames(2)
print("aud2 " .. E:GetAudibilityFor(L))
"#,
        1.0,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Voice", "set 1 Voice", "end 1 Voice"]);
    let audibility = |prefix: &str| -> f64 {
        let line = events["output"].as_array().unwrap().iter().find(|line| line["message"].as_str().unwrap().starts_with(prefix)).unwrap();
        line["message"].as_str().unwrap()[prefix.len()..].parse().unwrap()
    };
    let (right, left) = (audibility("aud "), audibility("aud2 "));
    assert!(right > 0.0 && right < 1.0, "{right}");
    for (row, [l, r]) in rows.iter().zip([[0.0, right], [left, 0.0]]) {
        assert_eq!(number(row, "groupVolume"), 0.0);
        near(row["ears"][0].as_f64().unwrap(), l, "left ear");
        near(row["ears"][1].as_f64().unwrap(), r, "right ear");
        assert_eq!(row["effects"], serde_json::json!(["AudioFilter"]));
    }
    near(number(&rows[2], "timePosition"), 0.5, "ends at the asset's end");
}

/// A player heard both flat and through an emitter is two voices (agsl kit spatial.luau "spatial + flat": the two add), and a
/// bypassed effect is not named.
#[test]
fn flat_and_spatial_paths_are_two_voices() {
    let events = record_graph(
        "graph-both",
        r#"
local Out = Node("AudioDeviceOutput", "Out", game:GetService("SoundService"))
local LP = Node("Part", "LP", workspace, { Anchored = true })
local EP = Node("Part", "EP", workspace, { Anchored = true, CFrame = CFrame.new(0, 0, -10) })
local E = Node("AudioEmitter", "E", EP)
local L = Node("AudioListener", "L", LP)
local Reverb = Node("AudioReverb", "Reverb", workspace, { Bypass = true })
local A = Player(TWO, "Both")
Wire(A, E)
Wire(L, Out)
Wire(A, Reverb)
Wire(Reverb, Out)
A:Play()
Frames(3)
A:Stop()
Frames(1)
"#,
        0.3,
    );
    let rows = rows(&events);
    assert_eq!(brief(&rows), ["play 1 Both", "play 2 Both", "stop 1 Both", "stop 2 Both"]);
    assert_eq!(number(&rows[0], "groupVolume"), 1.0);
    assert!(rows[0].get("ears").is_none());
    let ears = &rows[1]["ears"];
    near(ears[0].as_f64().unwrap(), ears[1].as_f64().unwrap(), "in front: centred");
    assert!(rows.iter().all(|row| row.get("effects").is_none()), "{rows:?}");
}

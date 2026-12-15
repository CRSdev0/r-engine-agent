//! The Sound rules of sound.rs as a 0.747 client and server showed them (each test names what it keeps), run as `r-engine run`
//! harnesses on own Ogg Vorbis and MP3 tones (tests/data/sounds) placed in the run's download cache, so no asset is fetched.

use std::path::Path;

use crate::{launch::Host, record::run};

/// The tones a test can name, as `rbxassetid://<id>`: the file, and its id in the cache
const TONES: [(&str, u64); 8] = [
    ("half_44k_mono.ogg", 9100000006),
    ("two_44k_mono.ogg", 9100000007),
    ("odd_44k_mono.ogg", 9100000002),
    ("odd_48k_stereo.ogg", 9100000003),
    ("odd_22k_mono.ogg", 9100000005),
    ("tiny_44k_mono.ogg", 9100000008),
    ("shifted_44k_mono.ogg", 9100000016),
    ("lame_cbr_44k_stereo.mp3", 9100000020),
];

const PRELUDE: &str = r#"
local HALF, TWO, ODD, ODD48, ODD22, TINY, SHIFTED = "rbxassetid://9100000006", "rbxassetid://9100000007", "rbxassetid://9100000002",
	"rbxassetid://9100000003", "rbxassetid://9100000005", "rbxassetid://9100000008", "rbxassetid://9100000016"
local MP3 = "rbxassetid://9100000020"
local function Say(...)
	local Parts = table.pack(...)
	for I = 1, Parts.n do
		Parts[I] = if type(Parts[I]) == "number" then string.format("%.17g", Parts[I]) else tostring(Parts[I])
	end
	print(table.concat(Parts, " ", 1, Parts.n))
end
local function Trace(S, Tag)
	for _, E in { "Played", "Paused", "Resumed", "Stopped", "Ended", "Loaded", "DidLoop" } do
		S[E]:Connect(function(...)
			Say(Tag, "event", E, ...)
		end)
	end
	S.Changed:Connect(function(P)
		if P == "Playing" or P == "TimePosition" or P == "IsLoaded" or P == "TimeLength" then
			Say(Tag, "changed", P)
		end
	end)
end
local function St(S)
	return string.format("TP=%s Playing=%s IsPlaying=%s IsPaused=%s IsLoaded=%s TL=%s", tostring(S.TimePosition), tostring(S.Playing),
		tostring(S.IsPlaying), tostring(S.IsPaused), tostring(S.IsLoaded), tostring(S.TimeLength))
end
local function New(Id, Tag, Parent)
	local S = Instance.new("Sound")
	Trace(S, Tag)
	S.SoundId = Id
	S.Parent = if Parent == nil then workspace else Parent
	return S
end
local function Frames(N)
	for _ = 1, N do
		task.wait()
	end
end
"#;

/// The printed lines of an `r-engine run` harness (`context`: play's client or server, or loopback with `{ Server, Client }` sides,
/// each line then `side: text`), with the tones in its download cache.
fn lines_of(name: &str, context: &str, source: &str) -> Vec<String> {
    lines_with(name, context, source, &[], &[])
}

/// [`lines_of`] with `files` (name, text) written into the run's folder first and `words` added to the command line (`{dir}` in a
/// word is that folder): a `--mount` of a model file, say.
fn lines_with(name: &str, context: &str, source: &str, files: &[(&str, &str)], extra: &[&str]) -> Vec<String> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-sound-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let cache = crate::state_dir(&dir).join("sounds");
    std::fs::create_dir_all(&cache).unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("sounds");
    for (file, id) in TONES {
        std::fs::copy(data.join(file), cache.join(id.to_string())).unwrap();
    }
    let harness = dir.join("Sounds.luau");
    let body = if context == "loopback" { format!("{PRELUDE}\n{source}") } else { format!("{PRELUDE}\nreturn function(Context)\n{source}\nend\n") };
    std::fs::write(&harness, body).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let at = dir.to_string_lossy().to_string();
    let mut words: Vec<String> = [
        "--harness", &harness.to_string_lossy(), "--roots", &dir.join("empty").to_string_lossy(), "--repo", &dir.to_string_lossy(), "--offline",
        "--seconds", "6",
    ]
    .iter()
    .map(|text| text.to_string())
    .collect();
    // (an edit run is `--mode edit --run-context edit`)
    if context == "edit" {
        words.extend(["--mode", "edit"].map(String::from));
    }
    words.extend(["--run-context".to_string(), context.to_string()]);
    words.extend(extra.iter().map(|word| word.replace("{dir}", &at)));
    let summary = run::run_only(&run::parse(&words, false).unwrap(), &Host::default()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let lines: Vec<String> = summary["output"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line["kind"] != "missing")
        .map(|line| {
            let message = line["message"].as_str().unwrap();
            match line["side"].as_str() {
                Some(side) if context == "loopback" => format!("{side}: {message}"),
                _ => message.to_string(),
            }
        })
        .collect();
    assert_eq!(summary["status"], "ok", "{summary}");
    lines
}

fn index_of(lines: &[String], wanted: &str) -> usize {
    lines.iter().position(|line| line == wanted).unwrap_or_else(|| panic!("no line {wanted:?} in {lines:#?}"))
}

fn assert_in_order(lines: &[String], wanted: &[&str]) {
    let mut from = 0;
    for want in wanted {
        match lines[from..].iter().position(|line| line == want) {
            Some(at) => from += at + 1,
            None => panic!("no line {want:?} after line {from} in {lines:#?}"),
        }
    }
}

/// TimeLength is the stream's frames over its rate, to the bit, once the Sound loaded in the DataModel; an unparented one does
/// not load; the load fires Changed for IsLoaded and TimeLength, then Loaded(SoundId) (sound_length.rs and lengths.luau's tones)
#[test]
fn a_sound_loads_its_length_in_the_data_model() {
    let lines = lines_of("lengths", "client", r#"
for _, Id in { ODD, ODD48, ODD22, TINY, SHIFTED } do
	local S = Instance.new("Sound")
	Trace(S, "s")
	S.SoundId = Id
	Frames(2)
	Say("loose", St(S))
	S.Parent = workspace
	Say("parented", St(S))
	Frames(1)
	Say("length", S.TimeLength, S.IsLoaded)
end
"#);
    assert_in_order(&lines, &[
        "loose TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=false TL=0",
        "parented TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=false TL=0",
        "s changed IsLoaded",
        "s changed TimeLength",
        "s event Loaded rbxassetid://9100000002",
        "length 0.27993197278911564 true",
        "length 1.0416875000000001 true",
        "length 0.35269841269841268 true",
        "length 0.0022675736961451248 true",
        "length 0.29170068027210883 true",
    ]);
}

/// A half-second tone played to its end: Played, then Playing; the playhead in whole milliseconds of game time; at the end
/// Playing false and TimePosition 0 without Changed, then Ended once (play_end.luau)
#[test]
fn a_sound_plays_to_its_end_on_the_clock() {
    let lines = lines_of("end", "client", r#"
local S = New(HALF, "s")
Frames(1)
S:Play()
Say("after play", St(S))
local Start = time()
Frames(1)
Say("frame", St(S))
Say("whole ms", S.TimePosition * 1000 == math.round(S.TimePosition * 1000))
S.Ended:Wait()
local Took = math.round((time() - Start) * 60)
Say("ended after 30 frames", Took == 30 or Took == 31, St(S))
Frames(3)
Say("still", St(S))
"#);
    assert_in_order(&lines, &[
        "after play TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=0.5",
        "s event Played rbxassetid://9100000006",
        "s changed Playing",
        "frame TP=0.017 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=0.5",
        "whole ms true",
        // (a Wait resumes before the event's other handlers, as on a client: extra.luau)
        "ended after 30 frames true TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=0.5",
        "s event Ended rbxassetid://9100000006",
        "still TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=0.5",
    ]);
    assert_eq!(lines.iter().filter(|line| line.contains("event Ended")).count(), 1, "{lines:#?}");
    let after = index_of(&lines, "s event Ended rbxassetid://9100000006");
    assert!(!lines[after + 1].contains("changed"), "{lines:#?}");
}

/// An MP3 (LAME, an Info first frame, 12 frames after it) loads every frame a client plays, 13 x 1,152 at 44.1 kHz, and plays to
/// that end (the sound kit's mp3_lengths.luau: Ended 20 or 21 frames after Play on a client)
#[test]
fn an_mp3_plays_every_frame_a_client_plays() {
    let lines = lines_of("mp3", "client", r#"
local S = New(MP3, "s")
Frames(1)
Say("length", S.TimeLength, S.IsLoaded)
local Start = time()
S:Play()
S.Ended:Wait()
local Took = math.round((time() - Start) * 60)
Say("ended after 20 or 21 frames", Took == 20 or Took == 21)
"#);
    assert_in_order(&lines, &["s event Loaded rbxassetid://9100000020", "length 0.3395918367346939 true", "ended after 20 or 21 frames true"]);
}

/// A TimePosition written before Play() while the asset loads, in the game's SoundHandler order (id, TimePosition, then parent
/// and Play in the same frame): Play starts there and the playhead runs on from it once loaded (the sound kit's seek_load.luau,
/// client: 1.95 held, then 1.971, 1.993...)
#[test]
fn a_time_position_written_while_loading_is_where_play_starts() {
    let lines = lines_of("seek-loading", "client", r#"
local S = Instance.new("Sound")
S.SoundId = TWO
S.TimePosition = 1.5
S.Parent = workspace
S:Play()
Say("at play", St(S))
Frames(2)
Say("on", S.TimePosition > 1.5 and S.TimePosition < 1.6, S.IsLoaded)
S.Ended:Wait()
Say("ended")
"#);
    assert_in_order(&lines, &["at play TP=1.5 Playing=true IsPlaying=true IsPaused=false IsLoaded=false TL=0", "on true true", "ended"]);
}

/// An id a Sound of the run loaded before loads at once (S01 kit start.luau, unparented.luau; two sessions): a clone of a loaded
/// Sound is unloaded until parented, then loaded right away, its Changed and Loaded before the Play's Played; a new Sound of the id,
/// one coming back into the DataModel and a new SoundId alike; an id nobody loaded yet still loads at the next step
#[test]
fn an_id_loaded_before_loads_at_once() {
    let lines = lines_of("loaded-before", "client", r#"
local T = New(TWO, "t")
local H = New(HALF, "h")
Frames(1)
local C = T:Clone()
Trace(C, "c")
Say("clone", C.IsLoaded)
C.Parent = workspace
Say("parented", St(C))
C:Play()
Frames(1)
Say("playing", C.TimePosition > 0)
local N = Instance.new("Sound")
N.SoundId = TWO
N.Parent = workspace
Say("new", N.IsLoaded, N.TimeLength)
N.Parent = nil
Say("out", N.IsLoaded)
N.Parent = workspace
Say("back", N.IsLoaded)
N.SoundId = HALF
Say("new id", N.IsLoaded, N.TimeLength)
local F = New(ODD, "f")
Say("fresh", F.IsLoaded)
Frames(1)
Say("fresh later", F.IsLoaded)
"#);
    assert_in_order(&lines, &[
        "clone false",
        "parented TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=2",
        "c changed IsLoaded",
        "c changed TimeLength",
        "c event Loaded rbxassetid://9100000007",
        "c event Played rbxassetid://9100000007",
        "c changed Playing",
        "playing true",
        "new true 2",
        "out false",
        "back true",
        "new id true 0.5",
        "fresh false",
        "fresh later true",
    ]);
}

/// A Sound with no parent fires none of its methods' events (S01 kit start.luau's clone played then parented, unparented.luau, two
/// sessions; tools/parity/probes/sound_outside.luau, a client and a server): Play, Pause, Resume and Stop change Playing (its
/// Changed fires); parented, the Sound plays from where Play starts
#[test]
fn methods_of_a_sound_with_no_parent_fire_no_events() {
    let lines = lines_of("outside", "client", r#"
local L = New(TWO, "l")
Frames(1)
local U = Instance.new("Sound")
Trace(U, "u")
U.SoundId = TWO
U:Play()
U:Pause()
U:Resume()
U:Stop()
U.TimePosition = 1
U:Play()
Frames(2)
Say("outside", U.Playing)
U.Parent = workspace
Say("in", St(U))
Frames(1)
Say("moving", U.TimePosition > 1)
U:Stop()
Frames(1)
"#);
    let inside = index_of(&lines, "in TP=1 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2");
    assert!(!lines[..inside].iter().any(|line| line.starts_with("u event")), "{lines:#?}");
    assert!(lines[..inside].iter().filter(|line| *line == "u changed Playing").count() >= 4, "{lines:#?}");
    assert_in_order(&lines, &["outside true", "u event Loaded rbxassetid://9100000007", "moving true", "u event Stopped rbxassetid://9100000007"]);
}

/// A Play() is heard from the call, the asset still loading included (S01 kit start.luau's fresh ids: a client's audio starts in
/// the call's mixer block, 16 a kind over two sessions within 14 ms of a loaded Sound's): the playhead moves from the call while
/// IsLoaded waits for the step
#[test]
fn a_play_is_heard_from_the_call() {
    let lines = lines_of("from-call", "client", r#"
local F = New(ODD, "f")
F:Play()
Say("call", St(F))
Frames(1)
Say("next", F.IsLoaded, string.format("%.3f", F.TimePosition))
"#);
    assert_in_order(&lines, &["call TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=false TL=0", "next true 0.017"]);
}

/// A TimePosition written before the playback region while playing reads as written until the next step, and plays from the
/// region's start from the write; a region that leaves the playhead before it takes it at the next step; a Resume of a place
/// before the region reads its start at once; Play from 0 with a region from 1 starts there without a TimePosition Changed
/// (S01 kit seek.luau, two sessions: the next frame's read one mixer block past the start after a write, the start itself
/// after a region change)
#[test]
fn a_place_before_the_region_plays_from_its_start() {
    let lines = lines_of("region-seek", "client", r#"
local S = New(TWO, "s")
Frames(1)
S.PlaybackRegionsEnabled = true
S.PlaybackRegion = NumberRange.new(1, 2)
S:Play()
Say("play", S.TimePosition)
Frames(3)
S.TimePosition = 0.25
Say("written", S.TimePosition)
Frames(1)
Say("next", string.format("%.3f", S.TimePosition))
S.PlaybackRegion = NumberRange.new(1.5, 2)
Say("moved", S.TimePosition < 1.5)
Frames(1)
Say("taken", string.format("%.3f", S.TimePosition))
S:Pause()
S.TimePosition = 0.25
S:Resume()
Say("resumed", string.format("%.3f", S.TimePosition))
"#);
    assert_in_order(&lines, &["play 1", "written 0.25", "next 1.017", "moved true", "taken 1.500", "resumed 1.500"]);
    assert_eq!(lines.iter().filter(|line| *line == "s changed TimePosition").count(), 2, "{lines:#?}");
}

/// The methods' events and when they do nothing (control.luau, extra.luau): Pause at rest nothing, Resume at rest plays
/// (Resumed), Play while playing restarts without Played, Pause holds, Stop of a paused Sound nothing, Stop of a playing one
/// Stopped and TimePosition 0; each event before its property's Changed
#[test]
fn the_methods_fire_their_events_when_they_change_something() {
    let lines = lines_of("control", "client", r#"
local S = New(TWO, "s")
Frames(1)
S:Pause()
Say("pause at rest", St(S))
S:Resume()
Say("resume at rest", St(S))
Frames(6)
S:Play()
Say("play while playing", St(S))
Frames(6)
S:Pause()
local Held = S.TimePosition
Frames(3)
Say("held", S.TimePosition == Held, Held > 0)
S:Stop()
Say("stop while paused", S.TimePosition == Held, St(S))
S:Play()
Say("play while paused", St(S))
Frames(3)
S:Stop()
Say("stop", St(S))
Frames(1)
S:Stop()
Say("done")
"#);
    assert_in_order(&lines, &[
        "pause at rest TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=2",
        "resume at rest TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "s event Resumed rbxassetid://9100000007",
        "s changed Playing",
        "play while playing TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "s changed TimePosition",
        "s event Paused rbxassetid://9100000007",
        "s changed Playing",
        "held true true",
        "stop while paused true TP=0.1 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=2",
        "play while paused TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "s event Played rbxassetid://9100000007",
        "s changed TimePosition",
        "s changed Playing",
        "stop TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=2",
        "s event Stopped rbxassetid://9100000007",
        "s changed Playing",
        "s changed TimePosition",
        "done",
    ]);
    // (Play while playing fired no Played; the second Stop nothing)
    assert_eq!(lines.iter().filter(|line| line.contains("event Played")).count(), 1, "{lines:#?}");
    assert_eq!(lines.iter().filter(|line| line.contains("event Stopped")).count(), 1, "{lines:#?}");
}

/// Writes (writes.luau, speed_loop.luau): Playing is Resume / Pause without the event; a TimePosition written at rest is where
/// Play starts and reads as written, NaN changes nothing; one past the end while playing ends the Sound at the next step;
/// PlaybackSpeed is held to 0..20 in float32, 0 holds the playhead
#[test]
fn writes_move_the_transport_as_a_client_does() {
    let lines = lines_of("writes", "client", r#"
local S = New(TWO, "s")
Frames(1)
S.Playing = true
Frames(3)
S.Playing = false
local Held = S.TimePosition
Frames(2)
S.Playing = true
Frames(1)
Say("resumed from held", S.TimePosition > Held)
S:Stop()
S.TimePosition = 1.25
S.TimePosition = 0 / 0
Say("written", S.TimePosition)
S:Play()
Say("play from written", St(S))
Frames(1)
S.TimePosition = 5
Say("past the end", St(S))
Frames(1)
Say("ended", St(S))
S:Play()
Say("play again", St(S))
for _, V in { -1, 0.001, 100, 0 / 0 } do
	S.PlaybackSpeed = V
	Say("speed", if V ~= V then "nan" else V, S.PlaybackSpeed)
end
S.TimePosition = 0
S.PlaybackSpeed = 0
S:Play()
Frames(3)
Say("speed 0", St(S))
S.PlaybackSpeed = 2
Frames(3)
Say("speed 2", S.TimePosition)
"#);
    assert!(!lines.iter().any(|line| line.contains("event Resumed") || line.contains("event Paused")), "{lines:#?}");
    assert_in_order(&lines, &[
        "resumed from held true",
        "written 1.25",
        "play from written TP=1.25 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "past the end TP=5 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "s event Ended rbxassetid://9100000007",
        "ended TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=2",
        // (Play starts at the last TimePosition written, 5: it ends again at the next step)
        "play again TP=5 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "speed -1 0",
        "speed 0.001 0.0010000000474974513",
        "speed 100 20",
        "speed nan 20",
        "speed 0 TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "speed 2 0.10000000000000001",
    ]);
}

/// Loops (speed_loop.luau): DidLoop(SoundId, count since Play) at each wrap, the time past the end kept; Looped off while
/// playing ends it at the end
#[test]
fn a_looped_sound_goes_round_and_counts() {
    let lines = lines_of("loops", "client", r#"
local S = New(HALF, "s")
S.Looped = true
Frames(1)
S:Play()
Frames(61)
Say("after two rounds", S.TimePosition < 0.05)
S.Looped = false
S.Ended:Wait()
Say("ended")
S.Looped = true
S:Play()
Frames(34)
Say("again")
"#);
    assert_in_order(&lines, &[
        "s event DidLoop rbxassetid://9100000006 1",
        "s event DidLoop rbxassetid://9100000006 2",
        "after two rounds true",
        "ended",
        "s event Ended rbxassetid://9100000006",
        // (the count starts over at Play)
        "s event DidLoop rbxassetid://9100000006 1",
        "again",
    ]);
}

/// Regions (regions.luau): Play starts at PlaybackRegion's start and the Sound ends at its end; a LoopRegion within it is the
/// part looped; TimeLength stays the whole sound's
#[test]
fn regions_bound_the_part_played_and_looped() {
    let lines = lines_of("regions", "client", r#"
local S = New(TWO, "s")
Frames(1)
S.PlaybackRegion = NumberRange.new(0.5, 1)
S.PlaybackRegionsEnabled = true
S:Play()
Say("start", St(S))
S.Ended:Wait()
Say("ended", S.TimeLength)
S.Looped = true
S.LoopRegion = NumberRange.new(0.6, 0.8)
S:Play()
S.DidLoop:Wait()
Say("wrapped", S.TimePosition >= 0.6 and S.TimePosition < 0.7)
"#);
    assert_in_order(&lines, &[
        "start TP=0.5 Playing=true IsPlaying=true IsPaused=false IsLoaded=true TL=2",
        "ended 2",
        "s event Ended rbxassetid://9100000007",
        "wrapped true",
        "s event DidLoop rbxassetid://9100000007 1",
    ]);
}

/// An id that does not load and an empty one (misc.luau): unloaded, TimeLength 0, the failure said once; played, Playing and
/// IsPlaying true, the playhead still, no Ended
#[test]
fn a_sound_that_does_not_load_plays_without_moving() {
    let lines = lines_of("unloaded", "client", r#"
local S = New("rbxasset://sounds/none.ogg", "s")
local T = New("rbxasset://sounds/none.ogg", "t")
local E = New("", "e")
Frames(2)
S:Play()
E:Play()
Frames(40)
S:Stop()
S:Play()
S.Playing = false
S.Playing = true
Frames(3)
Say("missing", St(S))
Say("empty", St(E))
"#);
    assert_in_order(&lines, &[
        "s changed TimeLength",
        "s event Played rbxasset://sounds/none.ogg",
        "e event Played ",
        "missing TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=false TL=0",
        "empty TP=0 Playing=true IsPlaying=true IsPaused=false IsLoaded=false TL=0",
    ]);
    assert!(!lines.iter().any(|line| line.contains("event Ended") || line.contains("event Loaded")), "{lines:#?}");
    // (one try: playing again tries no load again, sound_transport.luau)
    assert_eq!(lines.iter().filter(|line| *line == "s changed TimeLength").count(), 1, "{lines:#?}");
    let said: Vec<&String> = lines.iter().filter(|line| line.starts_with("Failed to load sound")).collect();
    assert_eq!(said.len(), 1, "{lines:#?}");
    assert!(said[0].starts_with("Failed to load sound rbxasset://sounds/none.ogg: "), "{said:?}");
}

/// A failed sound load logs MessageError to LogService.MessageOut without firing ScriptContext.Error (measured in Roblox
/// Studio 0.749.0.7491426 on a playing client: bad rbxasset:// and rbxassetid:// loads emit zero ScriptContext.Error events).
#[test]
fn failed_sound_load_logs_message_out_without_script_context_error() {
    let lines = lines_of("unloaded-script-context", "client", r#"
local LogService = game:GetService("LogService")
local ScriptContext = game:GetService("ScriptContext")
local OutCount, ScriptErrCount = 0, 0
LogService.MessageOut:Connect(function(Message, Kind)
	if Kind == Enum.MessageType.MessageError and string.find(Message, "Failed to load sound", 1, true) then
		OutCount += 1
	end
end)
ScriptContext.Error:Connect(function()
	ScriptErrCount += 1
end)
local S = New("rbxasset://sounds/none.ogg", "s")
Frames(2)
S:Play()
Frames(4)
Say("counts", OutCount, ScriptErrCount)
"#);
    assert!(lines.contains(&"counts 1 0".to_string()), "{lines:#?}");
}

/// Out of the DataModel a Sound unloads and holds; back in it loads again (Loaded again) and goes on; a new SoundId loads that
/// one, the playhead kept (misc.luau)
#[test]
fn leaving_the_data_model_unloads_and_coming_back_loads_again() {
    let lines = lines_of("parent", "client", r#"
local S = New(TWO, "s")
Frames(1)
S:Play()
Frames(3)
S.Parent = nil
Frames(1)
local Held = S.TimePosition
Say("out", St(S))
Frames(3)
Say("held", S.TimePosition == Held)
S.Parent = workspace
Frames(2)
Say("back", S.IsLoaded, S.TimePosition > Held)
S.SoundId = HALF
Say("new id", S.IsLoaded)
Frames(1)
Say("loaded", S.TimeLength, S.IsPlaying)
"#);
    assert_in_order(&lines, &[
        "s changed IsLoaded",
        "out TP=0.05 Playing=true IsPlaying=true IsPaused=false IsLoaded=false TL=0",
        "held true",
        "s event Loaded rbxassetid://9100000007",
        "back true true",
        "new id false",
        "s event Loaded rbxassetid://9100000006",
        "loaded 0.5 true",
    ]);
}

/// PlayLocalSound: a client's leaves the Sound as it was; a server refuses it
#[test]
fn play_local_sound_leaves_the_sound_and_a_server_refuses_it() {
    let client = lines_of("local-client", "client", r#"
local S = New(HALF, "s")
Frames(1)
game:GetService("SoundService"):PlayLocalSound(S)
Frames(2)
Say("client", St(S))
"#);
    assert!(client.contains(&"client TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=0.5".to_string()), "{client:#?}");
    assert!(!client.iter().any(|line| line.contains("event Played")), "{client:#?}");
    let server = lines_of("local-server", "server", r#"
local S = New(HALF, "s")
Say("server", pcall(function() game:GetService("SoundService"):PlayLocalSound(S) end))
"#);
    assert!(server.contains(&"server false SoundService:PlayLocalSound only works on a client.".to_string()), "{server:#?}");
}

/// A server's Sound: it loads, plays and ends there too (server_basic.luau); its client hears Played, Paused, Resumed and Stopped
/// and plays its copy on its own clock, its own Ended included (loopback lb_*.luau)
#[test]
fn a_server_sound_plays_on_its_client_too() {
    let lines = lines_of("loopback", "loopback", r#"
return {
	Server = function(Context)
		local S = New(HALF, "server")
		Frames(2)
		S:Play()
		Frames(8)
		S:Pause()
		Frames(2)
		S:Resume()
		S.Ended:Wait()
		Frames(4)
		S:Play()
		Frames(2)
		S:Stop()
		Frames(4)
	end,
	Client = function(Context)
		local S = workspace:WaitForChild("Sound")
		Trace(S, "client")
		task.wait(1.5)
		print("@done")
	end,
}
"#);
    assert_in_order(&lines, &[
        "server: server event Played rbxassetid://9100000006",
        "server: server event Paused rbxassetid://9100000006",
        "server: server event Resumed rbxassetid://9100000006",
        "server: server event Ended rbxassetid://9100000006",
    ]);
    assert_in_order(&lines, &[
        "client: client event Played rbxassetid://9100000006",
        "client: client event Paused rbxassetid://9100000006",
        "client: client event Resumed rbxassetid://9100000006",
        "client: client event Ended rbxassetid://9100000006",
        "client: client event Played rbxassetid://9100000006",
        "client: client event Stopped rbxassetid://9100000006",
    ]);
}

/// Ancestor moves out of and back into the DataModel still unload/reload a Sound even after unrelated leaf moves advance
/// `checked_structure`, and changing region/loop properties mid-playback takes effect on the next step (window cache).
#[test]
fn ancestor_move_and_mid_play_region_changes_invalidate_caches() {
    let lines = lines_of("cache-invalidation", "client", r#"
local Holder = Instance.new("Folder")
Holder.Parent = workspace
local S = New(TWO, "s", Holder)
Frames(1)
S:Play()
Frames(2)
-- Churn unrelated leaves inside Workspace, then move the ancestor Folder out of the DataModel
local Leaf = Instance.new("Part")
Leaf.Parent = workspace
Frames(1)
Leaf.Parent = nil
Frames(1)
Holder.Parent = nil
Frames(2)
local Held = S.TimePosition
Say("out", S.IsLoaded, Held > 0)
Frames(3)
Say("still", S.TimePosition == Held)
Holder.Parent = workspace
Frames(2)
Say("back", S.IsLoaded, S.TimePosition > Held)
-- Tighten PlaybackRegion mid-playback so the cached window must refresh and end the Sound
S.PlaybackRegion = NumberRange.new(0, 0.05)
S.PlaybackRegionsEnabled = true
S.Ended:Wait()
Say("region-ended", S.IsPlaying, S.TimePosition)
"#);
    assert_in_order(&lines, &[
        "s event Loaded rbxassetid://9100000007",
        "s changed IsLoaded",
        "out false true",
        "still true",
        "s event Loaded rbxassetid://9100000007",
        "back true true",
        "region-ended false 0",
        "s event Ended rbxassetid://9100000007",
    ]);
}

/// A Sound's writes cost what a 0.747 client and server spend, each charged once (cost.rs SOUND_TIME_POSITION_WRITE, sound_write,
/// numeric_string): a TimePosition write a seek whatever it stores, more when it changes and more again for a Sound heard (playing and
/// loaded); a PlaybackSpeed write quiet unless it changes (held at 20, NaN); a TimePosition of NaN quiet; Volume, Looped and the
/// regions dearer when heard, the roll-off distances and PlaybackRegionsEnabled not; a numeric string the parse's price more.
/// TimePosition and PlaybackSpeed were charged twice (the setter's write and assign_member's), 0.60 us for any change, and the rest
/// 0.30 on either side.
#[test]
fn sound_writes_cost_what_a_client_and_a_server_spend_once() {
    use crate::cost::*;
    let body = r#"
local function Each(Call)
	Call()
	local Start = os.clock()
	for _ = 1, 50 do
		Call()
	end
	return (os.clock() - Start) / 50
end
-- (each call writes twice, the statements of the quiet row's, so a row reads its price less a quiet write's; the ranges made
-- once, as their constructor is priced apart)
local R5, R6 = NumberRange.new(0, 5), NumberRange.new(0, 6)
local function Rows(S, State)
	local Empty = Each(function() end)
	local Quiet = Each(function() S.Volume = 0.5 S.Volume = 0.5 end) - Empty
	local function Row(Name, Call)
		Say("price", State .. "/" .. Name, string.format("%.1f", (Each(Call) - Empty - Quiet) / 2 * 1e9))
	end
	Row("tp", function() S.TimePosition = 0.1 S.TimePosition = 0.2 end)
	Row("tp held", function() S.TimePosition = 0.1 S.TimePosition = 0.1 end)
	Row("tp nan", function() S.TimePosition = 0 / 0 S.TimePosition = 0 / 0 end)
	Row("tp text", function() S.TimePosition = "0.1" S.TimePosition = "0.2" end)
	Row("tp held text", function() S.TimePosition = "0.1" S.TimePosition = "0.1" end)
	Row("speed", function() S.PlaybackSpeed = 1 S.PlaybackSpeed = 1.25 end)
	Row("speed text", function() S.PlaybackSpeed = "1" S.PlaybackSpeed = "1.25" end)
	Row("speed held", function() S.PlaybackSpeed = 1 S.PlaybackSpeed = 1 end)
	Row("speed past 20", function() S.PlaybackSpeed = 100 S.PlaybackSpeed = 100 end)
	Row("speed nan", function() S.PlaybackSpeed = 0 / 0 S.PlaybackSpeed = 0 / 0 end)
	S.PlaybackSpeed = 1
	Row("volume", function() S.Volume = 0.5 S.Volume = 0.6 end)
	Row("volume text", function() S.Volume = "0.5" S.Volume = "0.6" end)
	Row("looped", function() S.Looped = false S.Looped = true end)
	Row("roll-off", function() S.RollOffMaxDistance = 1000 S.RollOffMaxDistance = 2000 end)
	Row("regions on", function() S.PlaybackRegionsEnabled = true S.PlaybackRegionsEnabled = false end)
	Row("region", function() S.PlaybackRegion = R5 S.PlaybackRegion = R6 end)
	Row("loop region", function() S.LoopRegion = R5 S.LoopRegion = R6 end)
	Row("name", function() S.Name = "a" S.Name = "b" end)
	S.Looped = true
	Say("state", State, St(S))
end
-- (no handlers: a Changed handler's run would be priced on each change)
local function Bare(Id)
	local S = Instance.new("Sound")
	S.SoundId = Id
	S.Looped = true
	S.Parent = workspace
	return S
end
local S = Bare(TWO)
Frames(2)
S:Play()
Frames(1)
Rows(S, "heard")
S:Pause()
Frames(1)
Rows(S, "paused")
S:Stop()
Frames(1)
Rows(S, "stopped")
local U = Bare("")
U:Play()
Frames(1)
Rows(U, "unloaded")
"#;
    let ns = |seconds: f64| seconds * 1e9;
    let quiet = ns(WRITE_QUIET);
    for (context, server) in [("client", false), ("server", true)] {
        let side = usize::from(server);
        let lines = lines_of("setter-prices", context, body);
        let price = |row: &str| -> f64 {
            let line = lines.iter().find(|line| line.starts_with(&format!("price {row} "))).unwrap_or_else(|| panic!("no {row} in {lines:#?}"));
            line.rsplit(' ').next().unwrap().parse().unwrap()
        };
        let near = |row: &str, want: f64| {
            let got = price(row);
            assert!((got - want).abs() <= 1.0, "{context} {row}: {got} ns over a quiet write, not {want}
{lines:#?}");
        };
        let state_line = |state: &str| lines.iter().find(|line| line.starts_with(&format!("state {state} "))).cloned().unwrap_or_default();
        assert!(state_line("heard").contains("Playing=true") && state_line("heard").contains("IsLoaded=true"), "{lines:#?}");
        assert!(state_line("unloaded").contains("Playing=true") && state_line("unloaded").contains("IsLoaded=false"), "{lines:#?}");
        let text = |property: &str| ns(numeric_string("Sound", property, server).unwrap());
        let member = |property: &str, heard: bool| ns(sound_write(property, heard, server).unwrap()) - quiet;
        for state in ["heard", "paused", "stopped", "unloaded"] {
            let heard = state == "heard";
            let at = |row: &str| format!("{state}/{row}");
            let tp = ns(if heard { SOUND_TIME_POSITION_HEARD[side] } else { SOUND_TIME_POSITION_CHANGED[side] }) - quiet;
            near(&at("tp"), tp);
            near(&at("tp held"), ns(SOUND_TIME_POSITION_WRITE[side]) - quiet);
            near(&at("tp nan"), 0.0);
            near(&at("tp text"), tp + text("TimePosition"));
            near(&at("tp held text"), ns(SOUND_TIME_POSITION_WRITE[side]) - quiet + text("TimePosition"));
            let speed = ns(if heard { SOUND_SPEED_HEARD[side] } else { SOUND_SPEED_CHANGED[side] }) - quiet;
            near(&at("speed"), speed);
            near(&at("speed text"), speed + text("PlaybackSpeed"));
            for held in ["speed held", "speed past 20", "speed nan"] {
                near(&at(held), 0.0);
            }
            near(&at("volume"), member("Volume", heard));
            near(&at("volume text"), member("Volume", heard) + text("Volume"));
            near(&at("looped"), member("Looped", heard));
            near(&at("roll-off"), member("RollOffMaxDistance", heard));
            near(&at("regions on"), member("PlaybackRegionsEnabled", heard));
            // (an upvalue against the quiet row's constant: an interpreted op apart)
            for (row, property) in [("region", "PlaybackRegion"), ("loop region", "LoopRegion")] {
                let got = price(&at(row));
                assert!((got - member(property, heard)).abs() <= 3.0, "{context} {state} {row}: {got}
{lines:#?}");
            }
            // (Name by class in the DataModel, cost.rs name_write; a server's Sound in the Workspace replicates, cost.rs REPLICATED_WRITE,
            // with no client in this run)
            let replicated = if server { ns(REPLICATED_WRITE[0]) } else { 0.0 };
            near(&at("name"), ns(name_write("Sound", true).unwrap()) + replicated - quiet);
        }
    }
}

/// If a host layer replaces a Sound getter after `world::sound::install`, `lua/raw.rs` falls back to the replacement instead of
/// using its C fast read.
#[test]
fn overridden_sound_getter_bypasses_fast_read() {
    let engine = crate::Engine::new(crate::Options::default()).unwrap();
    let lua = mlua::Lua::new();
    crate::lua::start(&lua, &engine).unwrap();
    let sound = engine.reflection.class_id("Sound").unwrap();
    let tp = engine.reflection.name_id("TimePosition").unwrap();
    let id = {
        let mut state = engine.state.borrow_mut();
        crate::instance::create(&mut state, &engine.reflection, sound)
    };
    let ud = crate::lua::instance_value(&lua, &engine, id).unwrap();
    let default_read: f64 = lua.load("local s = ...; return s.TimePosition").call(ud.clone()).unwrap();
    assert_eq!(default_read, 0.0);
    engine.behaviors.borrow_mut().add_getter(sound, tp, crate::services::getter(|_, _, _| Ok(mlua::Value::Number(42.5))));
    engine.clear_member_cache();
    let overridden: f64 = lua.load("local s = ...; return s.TimePosition").call(ud).unwrap();
    assert_eq!(overridden, 42.5);
}

/// A Sound that comes into the DataModel inside a tree loads as one parented itself (an id another Sound holds at once, Changed and
/// Loaded with it; another at the next step), and unloads at once when its ancestor leaves, a playing one holding its place and going
/// on from it when back; a move within the DataModel changes nothing (S02 kit client.luau C1-C4, C12; two sessions)
#[test]
fn a_sound_in_a_tree_loads_and_unloads_with_it() {
    let lines = lines_of("tree", "client", r#"
local Hold = New(TWO, "hold")
Frames(1)
local M = Instance.new("Model")
local A = Instance.new("Sound")
Trace(A, "a")
A.SoundId = TWO
A.Parent = M
Frames(1)
M.Parent = workspace
Say("in", St(A))
local M2 = Instance.new("Model")
local F = Instance.new("Folder")
F.Parent = M2
local B = Instance.new("Sound")
B.SoundId = ODD
B.Parent = F
M2.Parent = workspace
Say("fresh in", B.IsLoaded)
Frames(1)
Say("fresh later", B.IsLoaded)
M.Parent = nil
Say("out", A.IsLoaded)
M.Parent = workspace
Say("back", A.IsLoaded)
A:Play()
Frames(3)
M.Parent = nil
local Held = A.TimePosition
Say("playing out", A.Playing, A.IsLoaded)
Frames(3)
Say("held", A.TimePosition == Held)
M.Parent = workspace
Frames(2)
Say("goes on", A.TimePosition > Held)
M.Parent = game:GetService("ReplicatedStorage")
Say("moved", A.IsLoaded, A.IsPlaying)
"#);
    assert_in_order(&lines, &[
        "in TP=0 Playing=false IsPlaying=false IsPaused=true IsLoaded=true TL=2",
        "fresh in false",
        "a changed IsLoaded",
        "a changed TimeLength",
        "a event Loaded rbxassetid://9100000007",
        "fresh later true",
        "out false",
        "back true",
        "playing out true false",
        "held true",
        "goes on true",
        "moved true true",
    ]);
}

/// An id loads at once only while another Sound in the DataModel has it loaded: the only Sound of one out a frame and back, or a new
/// Sound of one whose Sounds are gone, loads at the next step (S02 kit reload.luau K1-K7, one session; edit.luau E7, two)
#[test]
fn an_id_loads_at_once_only_while_another_sound_holds_it() {
    let lines = lines_of("held", "client", r#"
local S = New(ODD, "s")
Frames(2)
Say("loaded", S.IsLoaded)
S.Parent = nil
Frames(1)
S.Parent = workspace
Say("back alone", S.IsLoaded)
Frames(1)
Say("later", S.IsLoaded)
local T = New(ODD, "t")
Say("second", T.IsLoaded)
S:Destroy()
T:Destroy()
Frames(1)
local U = New(ODD, "u")
Say("after both gone", U.IsLoaded)
Frames(1)
Say("u later", U.IsLoaded)
"#);
    assert_in_order(&lines, &["loaded true", "back alone false", "later true", "second true", "after both gone false", "u later true"]);
}

/// A clone of a playing Sound takes its TimePosition as read at the Clone, keeps Playing and plays from there once in the DataModel,
/// firing no Played; a clone of a paused one plays from its TimePosition (S02 kit C5-C7, C9; two sessions)
#[test]
fn a_clone_of_a_playing_sound_plays_from_its_read() {
    let lines = lines_of("clone", "client", r#"
local T = New(TWO, "t")
Frames(1)
T:Play()
Frames(12)
local C = T:Clone()
local Read = T.TimePosition
Trace(C, "c")
Say("clone", math.abs(C.TimePosition - Read) < 0.002, Read > 0.15, C.Playing, C.IsLoaded)
C.Parent = workspace
Say("parented", C.IsLoaded)
Frames(2)
Say("plays", C.TimePosition > Read)
T:Pause()
local P = T.TimePosition
local D = T:Clone()
D.Parent = workspace
D:Play()
Say("paused clone plays from", D.TimePosition == P, P > 0.15)
"#);
    assert_in_order(&lines, &["clone true true true false", "parented true", "c event Loaded rbxassetid://9100000007", "plays true", "paused clone plays from true true"]);
    assert!(!lines.iter().any(|line| line == "c event Played rbxassetid://9100000007"), "{lines:#?}");
}

/// A Sound mounted with the place is loaded before any script (IsLoaded true at the first read, no Loaded fired), one saved Playing
/// plays from its TimePosition from the start whatever asks of it (in the Workspace, a part, ReplicatedStorage) and ends there,
/// and Play of one saved at rest starts at its saved TimePosition (S02 kit P1-P8; two sessions)
#[test]
fn a_mounted_playing_sound_plays_from_the_start() {
    let sound = |extra: &str| format!(r#"{{"className": "Sound", "properties": {{"SoundId": "rbxassetid://9100000007"{extra}}}}}"#);
    let nested = r#"{"className": "Model", "children": [{"name": "Part", "className": "Part", "children": [{"name": "P2", "className": "Sound", "properties": {"SoundId": "rbxassetid://9100000007", "Playing": true}}]}]}"#;
    let (playing, from_half, at_rest) = (sound(r#", "Playing": true"#), sound(r#", "Playing": true, "TimePosition": 0.5"#), sound(r#", "TimePosition": 1"#));
    let files = [
        ("P1.model.json", playing.as_str()),
        ("P2.model.json", nested),
        ("P4.model.json", playing.as_str()),
        ("P5.model.json", from_half.as_str()),
        ("P6.model.json", from_half.as_str()),
        ("P8.model.json", at_rest.as_str()),
    ];
    let mounts = [
        "--mount", "Workspace/P1={dir}/P1.model.json", "--mount", "Workspace/P2={dir}/P2.model.json", "--mount", "ReplicatedStorage/P4={dir}/P4.model.json",
        "--mount", "Workspace/P5={dir}/P5.model.json", "--mount", "Workspace/P6={dir}/P6.model.json", "--mount", "Workspace/P8={dir}/P8.model.json",
    ];
    let lines = lines_with("mounted", "client", r#"
local P5 = workspace.P5
P5.Ended:Connect(function()
	Say("p5 ended", time() > 1.4 and time() < 1.6)
end)
local P1, P6, P8 = workspace.P1, workspace.P6, workspace.P8
Trace(P1, "p1")
Say("start", P1.IsLoaded, P1.Playing, P8.IsLoaded, P8.TimeLength)
Frames(30)
local P2 = workspace.P2.Part.P2
local P4 = game:GetService("ReplicatedStorage").P4
Say("playing", P1.TimePosition > 0.4, P2.TimePosition > 0.4, P4.TimePosition > 0.4, P6.TimePosition > 0.9)
P8:Play()
Say("p8 from", P8.TimePosition)
P1.Ended:Wait()
Say("p1 ended", P1.Playing, P1.TimePosition, time() > 1.9 and time() < 2.1)
"#, &files, &mounts);
    assert_in_order(&lines, &["start true true true 2", "playing true true true true", "p8 from 1", "p5 ended true", "p1 ended false 0 true"]);
    assert!(!lines.iter().any(|line| line.starts_with("p1 event Loaded") || line.starts_with("p1 changed IsLoaded")), "{lines:#?}");
}

/// A looped Sound started past its loop's end (a Play, a Resume, a TimePosition written while it plays): with a LoopRegion it goes
/// round at the next step keeping the time past the end, read exactly until the step after (at its frame's Heartbeat too, as a
/// client's); with none (the part played loops) it plays from the loop's start from the start, the time past the end dropped (S02
/// kit L1-L13; two sessions)
#[test]
fn a_loop_started_past_its_end_goes_round_as_a_client_does() {
    let lines = lines_of("loop-past-end", "client", r#"
local function Looped(Tag, Setup, Start)
	local S = Instance.new("Sound")
	S.SoundId = TWO
	S.Parent = workspace
	Frames(1)
	S.Looped = true
	Setup(S)
	Start(S)
	S.DidLoop:Wait()
	-- (the read in DidLoop's frame, at its Heartbeat, and a frame later)
	local At = S.TimePosition
	Frames(1)
	local Same = S.TimePosition == At
	Frames(1)
	local Next = S.TimePosition
	print(Tag, string.format("%.3f", At), At == math.round(At * 1000) / 1000, Same, Next == math.round(Next * 1000) / 1000)
	S:Destroy()
end
local function Region(S)
	S.PlaybackRegionsEnabled = true
	S.LoopRegion = NumberRange.new(0.6, 0.8)
	S.TimePosition = 1.5
end
Looped("L1", Region, function(S) S:Play() end)
Looped("L10", Region, function(S) S:Resume() end)
Looped("L4", function(S) S.TimePosition = 2.5 end, function(S) S:Play() end)
Looped("L5", function(S)
	S.PlaybackRegionsEnabled = true
	S.PlaybackRegion = NumberRange.new(0.5, 1.5)
	S.TimePosition = 1.8
end, function(S) S:Play() end)
Looped("L9", function() end, function(S)
	S:Play()
	Frames(6)
	S.TimePosition = 2.5
end)
"#);
    assert_in_order(&lines, &["L1 0.717 false true true", "L10 0.717 false true true", "L4 0.017 true true true", "L5 0.517 true true true", "L9 0.017 true true true"]);
}

/// In an edit run Sounds load and the methods fire their events, but no playhead moves: TimePosition holds, no Ended (Studio 0.748's
/// edit DataModel, S02 kit edit.luau; two hidden Studio sessions, two rounds each)
#[test]
fn an_edit_run_loads_sounds_but_plays_none() {
    let lines = lines_of("edit", "edit", r#"
local S = New(TWO, "s")
task.wait(0.1)
Say("loaded", S.IsLoaded, S.TimeLength)
S:Play()
task.wait(2.5)
Say("after", S.TimePosition, S.Playing, S.IsPlaying)
S:Stop()
task.wait(0.1)
"#);
    assert_in_order(&lines, &["s event Loaded rbxassetid://9100000007", "loaded true 2", "s event Played rbxassetid://9100000007", "after 0 true true", "s event Stopped rbxassetid://9100000007"]);
    assert!(!lines.iter().any(|line| line.contains("event Ended")), "{lines:#?}");
}

/// A server's Sound played in ServerStorage and moved into the Workspace inside a Model reaches its client at its TimePosition as read
/// then, and the client's copy loads and plays from it (S02 kit server.luau R4; two sessions)
#[test]
fn a_server_tree_with_a_playing_sound_reaches_its_client_at_the_read() {
    let lines = lines_of("tree-replicated", "loopback", r#"
return {
	Server = function(Context)
		local M = Instance.new("Model")
		local S = Instance.new("Sound")
		S.Name = "R4"
		S.SoundId = TWO
		S.Parent = M
		M.Parent = game:GetService("ServerStorage")
		S:Play()
		task.wait(0.5)
		M.Name = "R4Model"
		M.Parent = workspace
		task.wait(1.5)
	end,
	Client = function(Context)
		local S = workspace:WaitForChild("R4Model"):WaitForChild("R4")
		Say("arrived", S.Playing, S.TimePosition > 0.45 and S.TimePosition < 0.6)
		task.wait(0.5)
		Say("plays", S.IsLoaded, S.TimePosition > 0.9)
		print("@done")
	end,
}
"#);
    assert_in_order(&lines, &["client: arrived true true", "client: plays true true"]);
}

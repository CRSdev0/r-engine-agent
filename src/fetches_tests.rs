//! Live fetches (fetches.rs): no call on the engine's thread waits for a download, and a replay of a run gets its files at the
//! run's own frames.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use mlua::prelude::*;

use crate::{
    Engine, Options,
    animation::{
        Loading, enable,
        tests::{run, write_sequence},
    },
    fetches::{self, Arrival, Mode, tests::{begin_for_test, take_all}},
    lua as engine_lua,
};

/// A play engine that downloads, with a state dir of its own
fn start(name: &str) -> (Lua, Rc<Engine>, PathBuf) {
    let repo = std::env::temp_dir().join(format!("r-engine-fetches-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    let engine = Engine::new(Options { mode: "play".into(), repo: repo.clone(), ..Options::default() }).expect("engine");
    enable(&engine, Loading { directories: Vec::new(), download: true });
    (Lua::new(), engine, repo)
}

/// Downloads that end only once the test lets them, and only when `together` of them run at once
#[derive(Default)]
struct Gate {
    state: Mutex<(usize, bool)>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self, together: usize) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        self.changed.notify_all();
        let (state, waited) = self.changed.wait_timeout_while(state, Duration::from_secs(20), |(running, open)| *running < together || !*open).unwrap();
        drop(state);
        if waited.timed_out() { Err("the downloads did not run at once".into()) } else { Ok(()) }
    }

    fn open(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

const FOUR: &str = r#"
    local Model, Animator = Rig()
    shared.Tracks = {}
    for Id = 1, 4 do
        local Animation = Instance.new("Animation")
        Animation.AnimationId = `rbxassetid://{Id}`
        local Track = Animator:LoadAnimation(Animation)
        assert(Track.Length == 0, "on its way")
        Track:Play()
        table.insert(shared.Tracks, Track)
    end
"#;

const ON_THEIR_WAY: &str = r#"for _, Track in shared.Tracks do assert(Track.Length == 0 and Track.IsPlaying and Track.TimePosition == 0, "still on its way") end"#;
const HERE: &str = r#"task.wait() task.wait() for _, Track in shared.Tracks do assert(near(Track.Length, 0.8) and Track.TimePosition > 0, "its clip is here " .. Track.Length) end"#;

fn files(names: &[String]) -> Vec<String> {
    let mut names = names.to_vec();
    names.sort();
    names
}

/// Four LoadAnimations in one handler returned one after another, each after its own download (849 ms on one frame of a played
/// window). Here they return while every download is held, all four download at once, and the clips come when the host takes them.
#[test]
fn animations_download_together_beside_the_frames() {
    let (lua, engine, repo) = start("animations");
    let gate = Arc::new(Gate::default());
    let held = gate.clone();
    begin_for_test(&engine, Mode::Live, move |_, path| {
        held.pass(4)?;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_sequence(path);
        Ok(())
    });
    engine_lua::start(&lua, &engine).expect("start");
    // (past the 0.45 s a client's first fetch takes)
    run(&lua, &engine, FOUR, 0.6);
    assert_eq!(files(&fetches::asked(&engine)), ["animations/1.rbxm", "animations/2.rbxm", "animations/3.rbxm", "animations/4.rbxm"]);
    assert!(fetches::take(&engine).is_empty(), "nothing is here yet");
    gate.open();
    let arrived = take_all(&engine, 4);
    assert!(arrived.iter().all(|arrival| arrival.error.is_none()), "{arrived:?}");
    run(&lua, &engine, HERE, 0.8);
    assert!(fetches::asked(&engine).is_empty() && fetches::take(&engine).is_empty());
    let _ = std::fs::remove_dir_all(&repo);
}

/// A replay asks where its run asked and gets where the run got, though its cache holds every file from the start; a file the run
/// had is there at once, and an arrival the run logged that nothing here asked for is said.
#[test]
fn a_replay_gets_its_files_where_the_run_did() {
    let (lua, engine, repo) = start("replay");
    let cache = crate::state_dir(&repo).join("animations");
    std::fs::create_dir_all(&cache).unwrap();
    for id in 1..=5 {
        write_sequence(&cache.join(format!("{id}.rbxm")));
    }
    let asked: Vec<String> = (1..=4).map(|id| format!("animations/{id}.rbxm")).collect();
    begin_for_test(&engine, Mode::Replay(asked.clone()), |uri, _| panic!("{uri} is in the cache"));
    engine_lua::start(&lua, &engine).expect("start");
    run(&lua, &engine, FOUR, 0.6);
    assert_eq!(files(&fetches::asked(&engine)), asked);
    run(&lua, &engine, ON_THEIR_WAY, 0.7);
    let arrivals: Vec<Arrival> = asked.iter().map(|file| Arrival { file: file.clone(), error: None }).collect();
    fetches::give(&engine, &arrivals).expect("the run's arrivals");
    run(&lua, &engine, HERE, 0.9);
    run(
        &lua,
        &engine,
        r#"
        local Model, Animator = Rig()
        local Animation = Instance.new("Animation")
        Animation.AnimationId = "rbxassetid://5"
        local Track = Animator:LoadAnimation(Animation)
        task.wait(0.5)
        assert(near(Track.Length, 0.8), "the run had this one")
        "#,
        1.6,
    );
    assert!(fetches::asked(&engine).is_empty());
    let stray = Arrival { file: "animations/9.rbxm".into(), error: None };
    assert!(fetches::give(&engine, &[stray]).is_err_and(|error| error.contains("animations/9.rbxm")));
    let _ = std::fs::remove_dir_all(&repo);
}

/// A download that fails: its tracks play without keyframes and the id is warned about once, as with a download at the call; the
/// next LoadAnimation tries it again. A replay fails where the run did, though it could have the file.
#[test]
fn a_failed_download_is_tried_again() {
    let source = r#"
        local Model, Animator = Rig()
        shared.Again = function()
            local Animation = Instance.new("Animation")
            Animation.AnimationId = "rbxassetid://8"
            shared.Track = Animator:LoadAnimation(Animation)
            shared.Track:Play()
        end
        shared.Again()
    "#;
    for replay in [false, true] {
        let (lua, engine, repo) = start(if replay { "failed-replay" } else { "failed" });
        let tries = AtomicUsize::new(0);
        let mode = if replay { Mode::Replay(vec!["animations/8.rbxm".into()]) } else { Mode::Live };
        begin_for_test(&engine, mode, move |_, path| {
            if !replay && tries.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err("no such asset".into());
            }
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            write_sequence(path);
            Ok(())
        });
        engine_lua::start(&lua, &engine).expect("start");
        run(&lua, &engine, source, 0.1);
        let failed = Arrival { file: "animations/8.rbxm".into(), error: Some("no such asset".into()) };
        if replay {
            fetches::give(&engine, std::slice::from_ref(&failed)).unwrap();
        } else {
            assert_eq!(take_all(&engine, 1), [failed]);
        }
        let lines = run(&lua, &engine, "assert(shared.Track.Length == 0) shared.Again()", 0.2);
        assert_eq!(lines.iter().filter(|line| line.contains("Failed to load animation rbxassetid://8: no such asset")).count(), 1, "{lines:?}");
        assert_eq!(fetches::asked(&engine), ["animations/8.rbxm", "animations/8.rbxm"]);
        if replay {
            fetches::give(&engine, &[Arrival { file: "animations/8.rbxm".into(), error: None }]).unwrap();
        } else {
            take_all(&engine, 1);
        }
        run(&lua, &engine, r#"task.wait(0.5) assert(near(shared.Track.Length, 0.8), "the second try")"#, 1.0);
        let _ = std::fs::remove_dir_all(&repo);
    }
}

fn write_image(path: &Path) {
    let mut encoder = png::Encoder::new(std::fs::File::create(path).unwrap(), 2, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
}

/// The calls that wait for their asset yield for it, all at once, and the engine's frames go on; they end once it is here.
#[test]
fn async_calls_yield_until_their_file_is_here() {
    let (lua, engine, repo) = start("async");
    let gate = Arc::new(Gate::default());
    let held = gate.clone();
    begin_for_test(&engine, Mode::Live, move |uri, path| {
        held.pass(4)?;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        match uri {
            "rbxassetid://23" => write_image(path),
            "rbxassetid://24" => return Err("no such asset".into()),
            _ => write_sequence(path),
        }
        Ok(())
    });
    engine_lua::start(&lua, &engine).expect("start");
    run(
        &lua,
        &engine,
        r#"
        shared.Done, shared.Frames = {}, 0
        game:GetService("RunService").Heartbeat:Connect(function() shared.Frames += 1 end)
        local function Try(Name, Call)
            task.spawn(function()
                shared.Done[Name] = { pcall(Call) }
            end)
        end
        local Animation = Instance.new("Animation")
        Animation.AnimationId = "rbxassetid://21"
        Try("preload", function() game:GetService("ContentProvider"):PreloadAsync({ Animation }) end)
        Try("sequence", function() return Provider:GetKeyframeSequenceAsync("rbxassetid://22") end)
        Try("image", function() return game:GetService("AssetService"):CreateEditableImageAsync(Content.fromUri("rbxassetid://23")) end)
        Try("part", function() return game:GetService("AssetService"):CreateMeshPartAsync(Content.fromUri("rbxassetid://24")) end)
        "#,
        0.7,
    );
    run(&lua, &engine, r#"assert(next(shared.Done) == nil, "every call waits") assert(shared.Frames > 30, "the frames go on")"#, 0.75);
    assert_eq!(files(&fetches::asked(&engine)), ["animations/21.rbxm", "animations/22.rbxm", "images/23", "meshes/24"]);
    gate.open();
    take_all(&engine, 4);
    run(
        &lua,
        &engine,
        r#"
        task.wait(0.1)
        local Done = shared.Done
        assert(Done.preload and Done.preload[1], "the preload ends")
        assert(Done.sequence[1] and Done.sequence[2].ClassName == "KeyframeSequence" and #Done.sequence[2]:GetChildren() == 2, "the sequence")
        assert(Done.image[1] and Done.image[2].Size == Vector2.new(2, 1), "the image")
        assert(not Done.part[1] and string.find(Done.part[2], "Failed to load mesh asset.", 1, true) and string.find(Done.part[2], "no such asset", 1, true), tostring(Done.part[2]))
        "#,
        1.0,
    );
    let _ = std::fs::remove_dir_all(&repo);
}

/// A Sound whose file is on its way stays unloaded, its step asking nothing more of it, and says why when it cannot be had.
#[test]
fn a_sound_stays_unloaded_while_its_file_downloads() {
    let (lua, engine, repo) = start("sound");
    let gate = Arc::new(Gate::default());
    let held = gate.clone();
    begin_for_test(&engine, Mode::Live, move |_, _| {
        held.pass(1)?;
        Err("no such asset".into())
    });
    engine_lua::start(&lua, &engine).expect("start");
    run(
        &lua,
        &engine,
        r#"
        local Sound = Instance.new("Sound")
        Sound.SoundId = "rbxassetid://31"
        Sound.Parent = workspace
        Sound:Play()
        shared.Sound = Sound
        "#,
        0.5,
    );
    let lines = run(&lua, &engine, "assert(not shared.Sound.IsLoaded and shared.Sound.TimeLength == 0)", 0.6);
    assert!(!lines.iter().any(|line| line.contains("Failed to load sound")), "{lines:?}");
    assert_eq!(fetches::asked(&engine), ["sounds/31"]);
    gate.open();
    take_all(&engine, 1);
    let lines = run(&lua, &engine, "task.wait()", 0.8);
    assert_eq!(lines.iter().filter(|line| line.contains("Failed to load sound rbxassetid://31: no such asset")).count(), 1, "{lines:?}");
    let _ = std::fs::remove_dir_all(&repo);
}

/// Each engine's test downloads run on fetchers of their own. Two engines whose downloads each wait until four of them run at
/// once, asked for in turns, both get their files. Sharing the process's four fetchers, the first two files of each took them
/// all and both engines waited for good: two tests run side by side did that on a CI runner.
#[test]
fn engines_under_test_download_on_fetchers_of_their_own() {
    let engines: Vec<_> = ["own-a", "own-b"]
        .into_iter()
        .map(|name| {
            let (lua, engine, repo) = start(name);
            let gate = Arc::new(Gate::default());
            let held = gate.clone();
            begin_for_test(&engine, Mode::Live, move |_, path| {
                held.pass(4)?;
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                write_sequence(path);
                Ok(())
            });
            engine_lua::start(&lua, &engine).expect("start");
            (lua, engine, repo, gate)
        })
        .collect();
    for (turn, (which, ids)) in [(0, "{41, 42}"), (1, "{51, 52, 53, 54}"), (0, "{43, 44}")].into_iter().enumerate() {
        let (lua, engine, ..) = &engines[which];
        let source = format!(
            r#"local Model, Animator = Rig() for _, Id in {ids} do local Animation = Instance.new("Animation") Animation.AnimationId = `rbxassetid://{{Id}}` Animator:LoadAnimation(Animation) end"#
        );
        run(lua, engine, &source, 0.1 * (turn + 1) as f64);
    }
    for (_, _, _, gate) in &engines {
        gate.open();
    }
    for (_, engine, repo, _) in &engines {
        let arrived = take_all(engine, 4);
        assert!(arrived.iter().all(|arrival| arrival.error.is_none()), "{arrived:?}");
        let _ = std::fs::remove_dir_all(repo);
    }
}

//! A playing client's character sounds: the Sounds Roblox's own client script (RbxCharacterSounds, which a client runs from its
//! PlayerScripts and r-engine does not hold) puts in each player's character and plays as its Humanoid changes state. Measured in
//! Roblox 0.747.0.7471481 headless client and server (script identity 2, Workspace.SignalBehavior Deferred, standard R15
//! characters loaded without the appearance on a ground part or a SpawnLocation, the client's controls switched off so the probe
//! moved the Humanoid itself; each case taken twice and kept where both agree; probe loopback/character_sounds.luau):
//!
//! - **Whose.** Every player's character on a client, its own and the others' (each of two clients filled both); none on a server,
//!   none in a model that is no player's Character (a clone of a character put in the Workspace). None at all when the place holds
//!   its own RbxCharacterSounds in StarterPlayer.StarterPlayerScripts (a LocalScript or a Folder of that name, saved in the place:
//!   [`Characters::off`]); one a script puts there at run time stops nothing, nor does Roblox's own, which a run with the default player
//!   scripts puts there without its code for this module to stand in for (player_scripts.rs).
//! - **When.** In the flush that runs the player's CharacterAdded handlers, after them (the client script's handler is the oldest
//!   one): a game's CharacterAdded handler finds none, its ChildAdded and DescendantAdded handlers of the root part and the
//!   character see them come. A character holds them while it is the player's Character and keeps its Humanoid and
//!   HumanoidRootPart, moved out of the Workspace and back too, dead too; they are destroyed when it stops being the Character
//!   (a new one's: before the new one's are made, after its CharacterAdded handlers; Character nil: after CharacterRemoving's)
//!   or its Humanoid leaves it.
//! - **What.** Nine Sounds in the HumanoidRootPart, in [`SOUNDS`]' order, each not Archivable, Volume 0.65, RollOffMinDistance 5,
//!   RollOffMaxDistance 150, the rest at the class's defaults; then the Humanoid's state's step below, as a state change to it
//!   (the own character, in Running: Running playing at once; another's copy, still in FallingDown: nothing). Their ids are a
//!   client's own content: their lengths are those it reads (sound.rs [`length`]).
//! - **The states** ([`moved`], RunningNoPhysics counted as Running; only a state other than the last one taken does anything):
//!   Running stops every looped Sound playing but Running, and plays Running from where it was (Playing set). Jumping, GettingUp
//!   and Dead stop the looped ones and play Jumping, GettingUp, Died from the start (TimePosition 0, then Playing). Freefall sets
//!   FreeFalling's Volume 0, stops the others, plays FreeFalling from the start and, the first time, sets its
//!   PlaybackRegionsEnabled and LoopRegion 2..9 (its first two seconds once, then seven looped). Landed stops the looped ones
//!   and, when the root falls faster than 75 studs/s, plays Landing at Volume (speed - 50) / 50, held to 0..1 (75.2 studs/s:
//!   0.5042; 71.9: none). FallingDown and Seated stop the looped ones; PlatformStanding does nothing. They are made as the state
//!   changes, before StateChanged's handlers run (a game's handler reads them changed).
//! - **Each frame** (before Stepped's handlers: the client script's Stepped handler is newer than a game's), while it is among
//!   the looped ones playing: Running plays while the root moves at 0.5 studs/s or more (0.49: not) with a MoveDirection (a whole
//!   one or none: Move makes it a unit); FreeFalling's Volume goes up by 0.9 x the frame's dt while the root moves faster than
//!   75 studs/s, held to 1, and is 0 otherwise.
//! - **Heard** at the root part as any Sound placed there (the silent WASAPI tap, two sessions: Jumping, Landing and Running
//!   heard from their Playing write, within a mixer block, at Volume x 5 / 13 per ear x 1/sqrt 2 with the camera 13 studs off).
//!
//! Not followed: the Changed events of a state's writes run in the frame's flush after Stepped's and PreSimulation's handlers on
//! a client, here in the flush after the Humanoids' step (before Stepped's); the first Freefall's Changed for PlaybackRegion and
//! a second one for LoopRegion; Swimming, Climbing and Splash (not measured: r-engine has no water or climbing); a character a client
//! script sets as its own player's Character gets its Sounds at the next frame's start. A loopback client's copy of its own
//! character goes through FallingDown at its first step (world/humanoid.rs), which a client's own does not: its Running stops
//! and starts again there.
//!
//! Cost: nothing on a server or for a client without a player's character; a bound character a state change's few writes and,
//! each frame while Running or FreeFalling plays by the rules, two reads and a compare.

use std::{cell::Cell, rc::Rc};

use mlua::prelude::*;

use crate::{
    ClassId, Engine, InstanceId, NameId, State, instance as core,
    scheduler::{JobTarget, Muted},
    value::{Str, Value},
};

#[cfg(test)]
#[path = "character_sounds_tests.rs"]
pub(crate) mod tests;

/// Enum.HumanoidStateType's values the rules read (world/humanoid.rs keeps the same)
const FALLING_DOWN: u8 = 0;
const GETTING_UP: u8 = 2;
const JUMPING: u8 = 3;
const FREEFALL: u8 = 5;
const LANDED: u8 = 7;
const RUNNING: u8 = 8;
const RUNNING_NO_PHYSICS: u8 = 10;
const SEATED: u8 = 13;
const DEAD: u8 = 15;

/// The nine Sounds, in the order they come into the root part: name, SoundId, Looped, PlaybackSpeed (measured)
pub(crate) const SOUNDS: [(&str, &str, bool, f32); 9] = [
    ("Climbing", "rbxasset://sounds/action_footsteps_plastic.mp3", true, 1.0),
    ("Died", "rbxasset://sounds/uuhhh.mp3", false, 1.0),
    ("GettingUp", "rbxasset://sounds/action_get_up.mp3", false, 1.0),
    ("Swimming", "rbxasset://sounds/action_swim.mp3", true, 1.6),
    ("Jumping", "rbxasset://sounds/action_jump.mp3", false, 1.0),
    ("Landing", "rbxasset://sounds/action_jump_land.mp3", false, 1.0),
    ("Splash", "rbxasset://sounds/impact_water.mp3", false, 1.0),
    ("FreeFalling", "rbxasset://sounds/action_falling.ogg", true, 1.0),
    ("Running", "rbxasset://sounds/action_footsteps_plastic.mp3", true, 1.85),
];
const DIED: usize = 1;
const GETTING_UP_SOUND: usize = 2;
const JUMPING_SOUND: usize = 4;
const LANDING: usize = 5;
const FREE_FALLING: usize = 7;
const RUNNING_SOUND: usize = 8;
/// Looped-sound bits that [`step`] checks each frame.
const FRAME_RULED: u16 = (1 << RUNNING_SOUND) | (1 << FREE_FALLING);
/// The order a client destroys them in (measured, every take alike)
const DESTROY_ORDER: [usize; 9] = [0, 1, 2, 8, 6, 5, 3, 7, 4];

/// The lengths a client reads (TimeLength) of its content ids these Sounds play, which r-engine holds no file of (world/sound.rs)
const LENGTHS: [(&str, f64); 8] = [
    ("rbxasset://sounds/action_footsteps_plastic.mp3", 2.4816326530612245),
    ("rbxasset://sounds/uuhhh.mp3", 0.3322902494331066),
    ("rbxasset://sounds/action_get_up.mp3", 0.5746938775510204),
    ("rbxasset://sounds/action_swim.mp3", 4.884897959183673),
    ("rbxasset://sounds/action_jump.mp3", 0.3395918367346939),
    ("rbxasset://sounds/action_jump_land.mp3", 0.2612244897959184),
    ("rbxasset://sounds/impact_water.mp3", 2.3771428571428572),
    ("rbxasset://sounds/action_falling.ogg", 10.0),
];

/// The length a client reads of content id `uri` when it is one of these Sounds' (world/sound.rs length_of)
pub(crate) fn length(uri: &str) -> Option<f64> {
    LENGTHS.iter().find(|(id, _)| id.eq_ignore_ascii_case(uri.trim())).map(|&(_, seconds)| seconds)
}

/// One player's character with its Sounds
struct Bound {
    player: InstanceId,
    character: InstanceId,
    humanoid: InstanceId,
    root: InstanceId,
    sounds: [InstanceId; 9],
    /// The last state taken (RunningNoPhysics as Running)
    taken: u8,
    /// The looped Sounds playing by the rules, a bit each by index
    looped: u16,
    /// FreeFalling's regions set
    regions: bool,
    /// True when the last [`step`] pass needed no write for this character, was independent of `delta`,
    /// and saw every read instance parented (`parent.is_some()`), so unchanged DOM versions imply no work.
    step_settled: Cell<bool>,
    step_structure: Cell<u64>,
    /// `(root.version, humanoid.version, sound.version)` at the time `step_settled` was set.
    step_versions: Cell<(u32, u32, u32)>,
}

/// A client's characters with Sounds (State.sounds.characters; none on a server)
#[derive(Default)]
pub(crate) struct Characters {
    /// The place holds its own RbxCharacterSounds: nothing here (decided at the first look)
    off: Option<bool>,
    /// A Character changed or a client joined since the last look
    dirty: bool,
    /// A look's job is queued
    queued: bool,
    bound: Vec<Bound>,
    /// Characters still without a Humanoid or a root part, looked at each frame
    waiting: Vec<InstanceId>,
    /// State changes of bound Humanoids since the Humanoids' step began: (Humanoid, state)
    moves: Vec<(InstanceId, u8)>,
    /// A state's writes are being made ([`take_moves`]): their Changed events wait in `held` for [`step`]
    holding: bool,
    /// The properties those writes changed, whose Changed events [`step`] fires: (Sound, property)
    held: Vec<(InstanceId, NameId)>,
    /// What the rules read, interned at the first look
    names: Option<Rc<Names>>,
    /// Number of `bound` entries with `bound.looped & FRAME_RULED != 0`.
    frame_ruled: u32,
    /// True when every `FRAME_RULED` entry in `bound` settled at `settled_write_version` / `settled_structure_version`.
    all_settled: Cell<bool>,
    settled_write_version: Cell<u64>,
    settled_structure_version: Cell<u64>,
    /// Last `dom.structure_version` where [`network_step`] verified every bound character still holds its parts and `waiting` was empty.
    checked_structure: Cell<Option<u64>>,
}

/// What the rules read, interned once
struct Names {
    players: ClassId,
    player: ClassId,
    humanoid: ClassId,
    base_part: ClassId,
    sound: ClassId,
    character: NameId,
    archivable: NameId,
    sound_id: NameId,
    looped: NameId,
    playback_speed: NameId,
    volume: NameId,
    min_distance: NameId,
    max_distance: NameId,
    playing: NameId,
    time_position: NameId,
    regions_enabled: NameId,
    loop_region: NameId,
    velocity: NameId,
    move_direction: NameId,
}

impl Names {
    /// The engine's, interned once
    fn of(engine: &Engine) -> Option<Rc<Names>> {
        if let Some(names) = engine.state.borrow().sounds.characters.as_deref().and_then(|characters| characters.names.clone()) {
            return Some(names);
        }
        let names = Rc::new(Names::new(engine)?);
        if let Some(characters) = engine.state.borrow_mut().sounds.characters.as_deref_mut() {
            characters.names = Some(names.clone());
        }
        Some(names)
    }

    fn new(engine: &Engine) -> Option<Names> {
        let r = &engine.reflection;
        let name = |n: &str| r.name_id(n);
        Some(Names {
            players: r.class_id("Players")?,
            player: r.class_id("Player")?,
            humanoid: r.class_id("Humanoid")?,
            base_part: r.class_id("BasePart")?,
            sound: r.class_id("Sound")?,
            character: name("Character")?,
            archivable: name("Archivable")?,
            sound_id: name("SoundId")?,
            looped: name("Looped")?,
            playback_speed: name("PlaybackSpeed")?,
            volume: name("Volume")?,
            min_distance: name("RollOffMinDistance")?,
            max_distance: name("RollOffMaxDistance")?,
            playing: name("Playing")?,
            time_position: name("TimePosition")?,
            regions_enabled: name("PlaybackRegionsEnabled")?,
            loop_region: name("LoopRegion")?,
            velocity: name("AssemblyLinearVelocity")?,
            move_direction: name("MoveDirection")?,
        })
    }
}

/// A player's Character changed on a client (services/players.rs set_character), or a loopback client's copies came in
/// (world/sound.rs joined): the next look binds and unbinds.
#[inline]
pub(crate) fn changed(state: &mut State) {
    state.sounds.characters.get_or_insert_with(Box::default).dirty = true;
}

/// A Humanoid changed state (world/humanoid.rs, as it fires the state's events): kept for [`take_moves`] when it is a bound one's.
#[inline]
pub(crate) fn moved(state: &mut State, humanoid: InstanceId, to: u8) {
    if let Some(characters) = state.sounds.characters.as_deref_mut()
        && characters.bound.iter().any(|bound| bound.humanoid == humanoid)
    {
        characters.moves.push((humanoid, to));
    }
}

/// A client's network step (services/players.rs network_step, after a loopback run's receive point): when a Character changed,
/// a bound character lost its Humanoid or root part or a waiting one has them now, queues the look ([`look`]) as deferred
/// work, after the handlers of what came in (CharacterAdded's, CharacterRemoving's, the removals'). Nothing to look at: one compare.
pub(crate) fn network_step(lua: &Lua, engine: &Rc<Engine>) -> LuaResult<()> {
    {
        let state = engine.state.borrow();
        let Some(characters) = state.sounds.characters.as_deref() else { return Ok(()) };
        // (an edit run runs no player's scripts)
        if characters.queued || characters.off == Some(true) || engine.options.edit_mode() {
            return Ok(());
        }
        let sv = state.dom.structure_version;
        if !characters.dirty && characters.waiting.is_empty() && characters.checked_structure.get() == Some(sv) {
            return Ok(());
        }
        let lost = |bound: &Bound| {
            let child = |id: InstanceId| state.dom.get(id).is_some_and(|instance| instance.parent == Some(bound.character));
            !child(bound.humanoid) || !child(bound.root)
        };
        let ready = |&character: &InstanceId| {
            state.dom.get(character).is_some() && state.dom.find_child(character, b"Humanoid").is_some() && state.dom.find_child(character, b"HumanoidRootPart").is_some()
        };
        if !characters.dirty && !characters.waiting.iter().any(ready) && !characters.bound.iter().any(lost) {
            if characters.waiting.is_empty() {
                characters.checked_structure.set(Some(sv));
            }
            return Ok(());
        }
    }
    let weak = Rc::downgrade(engine);
    let job = lua.create_function(move |lua, ()| {
        if let Some(engine) = weak.upgrade() {
            look(lua, &engine);
        }
        Ok(())
    })?;
    let thread = lua.create_thread(job)?;
    let mut state = engine.state.borrow_mut();
    if let Some(characters) = state.sounds.characters.as_deref_mut() {
        characters.queued = true;
    }
    state.sched.defer(JobTarget::Thread(thread), Vec::new());
    Ok(())
}

/// The look (a deferred job of [`network_step`]'s): each bound character that is no longer its player's Character or lost its
/// Humanoid or root part has its Sounds destroyed, then each player's Character with both and no Sounds gets them, the engine's
/// own work no script pays for.
fn look(lua: &Lua, engine: &Rc<Engine>) {
    let Some(names) = Names::of(engine) else { return };
    let off = {
        let mut state = engine.state.borrow_mut();
        let Some(characters) = state.sounds.characters.as_deref_mut() else { return };
        characters.queued = false;
        characters.dirty = false;
        characters.off
    };
    let off = off.unwrap_or_else(|| {
        let off = own_script(engine);
        if let Some(characters) = engine.state.borrow_mut().sounds.characters.as_deref_mut() {
            characters.off = Some(off);
        }
        off
    });
    if off {
        return;
    }
    let muted = Muted::raise(&engine.state.borrow().sched.muted);
    // (the players' characters, in Players' order)
    let wanted: Vec<(InstanceId, InstanceId)> = {
        let state = engine.state.borrow();
        let players = state.collection.game.and_then(|game| state.dom.find_child_of_class(game, names.players));
        players
            .map(|players| {
                state.dom.at(players).children.iter().filter_map(|&player| {
                    if state.dom.at(player).class != names.player {
                        return None;
                    }
                    match state.dom.at(player).stored(names.character) {
                        Some(Value::Instance(character)) if state.dom.get(*character).is_some() => Some((player, *character)),
                        _ => None,
                    }
                }).collect()
            })
            .unwrap_or_default()
    };
    // (the Sounds of a character that lost them go first, as a client's do before it makes a new character's)
    let ended: Vec<[InstanceId; 9]> = {
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        let dom = &state.dom;
        let Some(characters) = state.sounds.characters.as_deref_mut() else { return };
        let mut ended = Vec::new();
        characters.bound.retain(|bound| {
            let child = |id: InstanceId| dom.get(id).is_some_and(|instance| instance.parent == Some(bound.character));
            let kept = wanted.contains(&(bound.player, bound.character)) && child(bound.humanoid) && child(bound.root);
            if !kept {
                ended.push(bound.sounds);
            }
            kept
        });
        characters.frame_ruled = characters.bound.iter().filter(|bound| bound.looped & FRAME_RULED != 0).count() as u32;
        characters.all_settled.set(false);
        characters.checked_structure.set(None);
        characters.waiting.clear();
        ended
    };
    for sounds in ended {
        for index in DESTROY_ORDER {
            if engine.state.borrow().dom.get(sounds[index]).is_some() {
                let _ = crate::lua::instance::destroy(lua, engine, sounds[index]);
            }
        }
    }
    for (player, character) in wanted {
        let parts = {
            let state = engine.state.borrow();
            if state.sounds.characters.as_deref().is_some_and(|characters| characters.bound.iter().any(|bound| bound.character == character)) {
                continue;
            }
            let is = |id: InstanceId, class: ClassId| engine.reflection.class(state.dom.at(id).class).is_a(class);
            let humanoid = state.dom.find_child(character, b"Humanoid").filter(|&id| is(id, names.humanoid));
            let root = state.dom.find_child(character, b"HumanoidRootPart").filter(|&id| is(id, names.base_part));
            humanoid.zip(root)
        };
        match parts {
            Some((humanoid, root)) => bind(engine, &names, player, character, humanoid, root),
            None => {
                if let Some(characters) = engine.state.borrow_mut().sounds.characters.as_deref_mut() {
                    characters.waiting.push(character);
                }
            }
        }
    }
    drop(muted);
}

/// Whether the place holds its own RbxCharacterSounds in StarterPlayer.StarterPlayerScripts (any instance of that name: a
/// LocalScript or a Folder alike, measured). The folders' children are made first (a project's lazy ones, a Studio snapshot's
/// placeholders), as a client's copy of StarterPlayerScripts makes them; no script found them, so no placeholder counts as used.
fn own_script(engine: &Engine) -> bool {
    let child = |parent: InstanceId, name: &[u8]| {
        crate::lua::instance::materialize(engine, parent);
        engine.state.borrow().dom.find_child(parent, name)
    };
    let game = engine.world().game;
    let Some(starter) = crate::services::find_service(engine, game, "StarterPlayer") else { return false };
    // (Roblox's own, which the run's server put in with the default player scripts, is this module's to stand in for:
    // player_scripts.rs)
    // (a split pair's client has it from the join: loopback/mod.rs join)
    let default = match engine.loopback() {
        Some(endpoint) if endpoint.bridge.split() => endpoint.bridge.server_default_sounds.get(),
        _ => engine.peer_server().is_some_and(|(_, server)| server.default_sounds.get()),
    };
    !default && child(starter, b"StarterPlayerScripts").is_some_and(|scripts| child(scripts, b"RbxCharacterSounds").is_some())
}

/// Makes a character's nine Sounds in its root part and takes the Humanoid's state.
fn bind(engine: &Rc<Engine>, names: &Names, player: InstanceId, character: InstanceId, humanoid: InstanceId, root: InstanceId) {
    let mut sounds = [root; 9];
    {
        let mut state = engine.state.borrow_mut();
        let reflection = &engine.reflection;
        for (index, &(name, id, looped, speed)) in SOUNDS.iter().enumerate() {
            let sound = core::create_named(&mut state, reflection, names.sound, name);
            for (property, value) in [
                (names.archivable, Value::Bool(false)),
                (names.volume, Value::Number(f64::from(0.65f32))),
                (names.min_distance, Value::Number(5.0)),
                (names.max_distance, Value::Number(150.0)),
                (names.sound_id, Value::String(Str::from(id))),
                (names.looped, Value::Bool(looped)),
                (names.playback_speed, Value::Number(f64::from(speed))),
            ] {
                core::raw_set_silent(&mut state, reflection, sound, property, value);
            }
            sounds[index] = sound;
        }
    }
    for &sound in &sounds {
        let _ = crate::lua::instance::set_parent(engine, sound, Some(root));
    }
    let state_now = crate::world::humanoid::state_now(&engine.state.borrow(), &engine.reflection, humanoid).unwrap_or(RUNNING);
    {
        let mut state = engine.state.borrow_mut();
        let Some(characters) = state.sounds.characters.as_deref_mut() else { return };
        characters.bound.push(Bound {
            player,
            character,
            humanoid,
            root,
            sounds,
            taken: u8::MAX,
            looped: 0,
            regions: false,
            step_settled: Cell::new(false),
            step_structure: Cell::new(0),
            step_versions: Cell::new((0, 0, 0)),
        });
        characters.checked_structure.set(None);
    }
    take(engine, names, humanoid, state_now);
}

/// The state changes of the Humanoids' step, taken in order (services/mod.rs, after the step and before the flush of its events).
pub(crate) fn take_moves(engine: &Rc<Engine>) {
    let moves = {
        let mut state = engine.state.borrow_mut();
        match state.sounds.characters.as_deref_mut() {
            Some(characters) if !characters.moves.is_empty() => std::mem::take(&mut characters.moves),
            _ => return,
        }
    };
    let Some(names) = Names::of(engine) else { return };
    let muted = Muted::raise(&engine.state.borrow().sched.muted);
    set_holding(engine, true);
    for (humanoid, to) in moves {
        take(engine, &names, humanoid, to);
    }
    set_holding(engine, false);
    drop(muted);
}

fn set_holding(engine: &Engine, on: bool) {
    if let Some(characters) = engine.state.borrow_mut().sounds.characters.as_deref_mut() {
        characters.holding = on;
    }
}

/// Bound Humanoid `humanoid` in state `to` (module documentation, "The states").
fn take(engine: &Rc<Engine>, names: &Names, humanoid: InstanceId, to: u8) {
    let to = if to == RUNNING_NO_PHYSICS { RUNNING } else { to };
    let (sounds, root, regions) = {
        let mut state = engine.state.borrow_mut();
        let Some(characters) = state.sounds.characters.as_deref_mut() else { return };
        let Some(bound) = characters.bound.iter_mut().find(|bound| bound.humanoid == humanoid) else { return };
        if bound.taken == to {
            return;
        }
        bound.taken = to;
        (bound.sounds, bound.root, bound.regions)
    };
    match to {
        RUNNING => {
            stop_looped(engine, names, humanoid, Some(RUNNING_SOUND));
            write(engine, sounds[RUNNING_SOUND], names.playing, Value::Bool(true));
            mark(engine, humanoid, RUNNING_SOUND, true);
        }
        JUMPING => {
            stop_looped(engine, names, humanoid, None);
            play(engine, names, sounds[JUMPING_SOUND]);
        }
        GETTING_UP => {
            stop_looped(engine, names, humanoid, None);
            play(engine, names, sounds[GETTING_UP_SOUND]);
        }
        DEAD => {
            stop_looped(engine, names, humanoid, None);
            play(engine, names, sounds[DIED]);
        }
        FREEFALL => {
            let falling = sounds[FREE_FALLING];
            write(engine, falling, names.volume, Value::Number(0.0));
            stop_looped(engine, names, humanoid, Some(FREE_FALLING));
            if !regions {
                write(engine, falling, names.regions_enabled, Value::Bool(true));
                write(engine, falling, names.loop_region, Value::NumberRange(rbx_dom_weak::types::NumberRange::new(2.0, 9.0)));
                if let Some(bound) = bound_mut(&mut engine.state.borrow_mut(), humanoid) {
                    bound.regions = true;
                }
            }
            play(engine, names, falling);
            mark(engine, humanoid, FREE_FALLING, true);
        }
        LANDED => {
            stop_looped(engine, names, humanoid, None);
            let speed = vector(&engine.state.borrow(), root, names.velocity).y.abs();
            if speed > 75.0 {
                let volume = ((f64::from(speed) - 50.0) / 50.0).clamp(0.0, 1.0);
                write(engine, sounds[LANDING], names.volume, Value::Number(f64::from(volume as f32)));
                play(engine, names, sounds[LANDING]);
            }
        }
        FALLING_DOWN | SEATED => stop_looped(engine, names, humanoid, None),
        _ => {}
    }
}

fn bound_mut(state: &mut State, humanoid: InstanceId) -> Option<&mut Bound> {
    state.sounds.characters.as_deref_mut()?.bound.iter_mut().find(|bound| bound.humanoid == humanoid)
}

/// Marks looped Sound `index` of `humanoid`'s character playing by the rules, or not.
fn mark(engine: &Engine, humanoid: InstanceId, index: usize, on: bool) {
    let mut state = engine.state.borrow_mut();
    let Some(characters) = state.sounds.characters.as_deref_mut() else { return };
    let Some(bound) = characters.bound.iter_mut().find(|bound| bound.humanoid == humanoid) else { return };
    let was = bound.looped & FRAME_RULED != 0;
    if on {
        bound.looped |= 1 << index;
    } else {
        bound.looped &= !(1 << index);
    }
    let now = bound.looped & FRAME_RULED != 0;
    if was != now {
        if now {
            characters.frame_ruled += 1;
        } else {
            characters.frame_ruled -= 1;
        }
    }
    bound.step_settled.set(false);
    characters.all_settled.set(false);
}

/// Stops the looped Sounds playing by the rules, but `except`.
fn stop_looped(engine: &Rc<Engine>, names: &Names, humanoid: InstanceId, except: Option<usize>) {
    let (sounds, looped) = {
        let mut state = engine.state.borrow_mut();
        let Some(characters) = state.sounds.characters.as_deref_mut() else { return };
        let Some(bound) = characters.bound.iter_mut().find(|bound| bound.humanoid == humanoid) else { return };
        let was = bound.looped & FRAME_RULED != 0;
        let keep = except.map_or(0, |index| bound.looped & (1 << index));
        let looped = bound.looped & !keep;
        bound.looped = keep;
        let now = bound.looped & FRAME_RULED != 0;
        if was != now {
            if now {
                characters.frame_ruled += 1;
            } else {
                characters.frame_ruled -= 1;
            }
        }
        if looped != 0 {
            bound.step_settled.set(false);
            characters.all_settled.set(false);
        }
        (bound.sounds, looped)
    };
    for (index, &sound) in sounds.iter().enumerate() {
        if looped & (1 << index) != 0 {
            write(engine, sound, names.playing, Value::Bool(false));
        }
    }
}

/// Plays `sound` from its start: TimePosition 0 (as a script's write: a playing one's read stored first), then Playing.
fn play(engine: &Rc<Engine>, names: &Names, sound: InstanceId) {
    if engine.state.borrow().dom.get(sound).is_none() {
        return;
    }
    crate::world::sound::store_read(&mut engine.state.borrow_mut(), &engine.reflection, sound);
    write(engine, sound, names.time_position, Value::Number(0.0));
    write(engine, sound, names.playing, Value::Bool(true));
}

/// A write of the client script's: Changed when it changes the value and the Sound's own rules after it, at once; a state's write
/// ([`Characters::holding`]) is stored and its rules run now, its Changed events wait for [`step`] (module documentation).
fn write(engine: &Engine, sound: InstanceId, name: NameId, value: Value) {
    let hooks = engine.hooks.borrow();
    let mut state = engine.state.borrow_mut();
    if state.dom.get(sound).is_none() {
        return;
    }
    let holding = state.sounds.characters.as_deref().is_some_and(|characters| characters.holding);
    if !holding {
        core::raw_set(&mut state, &engine.reflection, &hooks, sound, name, value);
    } else if core::raw_set_unsignalled(&mut state, &engine.reflection, &hooks, sound, name, value)
        && let Some(characters) = state.sounds.characters.as_deref_mut()
    {
        characters.held.push((sound, name));
    }
}

fn vector(state: &State, id: InstanceId, name: NameId) -> glam::Vec3 {
    match state.dom.get(id).and_then(|instance| instance.stored(name)) {
        Some(Value::Vector3(v)) => glam::Vec3::new(v.x, v.y, v.z),
        _ => glam::Vec3::ZERO,
    }
}

/// Evaluates all `FRAME_RULED` bound characters under a single shared [`State`] borrow, skipping any character
/// whose read instances are settled at unchanged DOM versions and updating the settled caches.
#[inline(never)]
fn scan_frame_ruled(
    state: &State,
    characters: &Characters,
    delta: f64,
    pending_first: &mut Option<(InstanceId, NameId, Value)>,
    pending_more: &mut Vec<(InstanceId, NameId, Value)>,
) {
    let Some(names) = characters.names.as_deref() else { return };
    let dom_wv = state.dom.write_version;
    let dom_sv = state.dom.structure_version;
    let mut all_settled = true;
    for bound in &characters.bound {
        let ruled = bound.looped & FRAME_RULED;
        if ruled == 0 {
            continue;
        }
        let single_running = ruled == (1 << RUNNING_SOUND);
        let single_falling = ruled == (1 << FREE_FALLING);
        if bound.step_settled.get() && bound.step_structure.get() == dom_sv {
            let (rv, hv, sv) = bound.step_versions.get();
            if single_running {
                if state.dom.get(bound.root).is_some_and(|i| i.version == rv)
                    && state.dom.get(bound.humanoid).is_some_and(|i| i.version == hv)
                    && state.dom.get(bound.sounds[RUNNING_SOUND]).is_some_and(|i| i.version == sv)
                {
                    continue;
                }
            } else if single_falling
                && state.dom.get(bound.root).is_some_and(|i| i.version == rv)
                && state.dom.get(bound.sounds[FREE_FALLING]).is_some_and(|i| i.version == sv)
            {
                continue;
            }
        }
        let root_inst = state.dom.get(bound.root);
        let vel = match root_inst.and_then(|instance| instance.stored(names.velocity)) {
            Some(Value::Vector3(v)) => glam::Vec3::new(v.x, v.y, v.z),
            _ => glam::Vec3::ZERO,
        };
        // Fast-path exact zero (matches (+0.0f32).sqrt() bit-for-bit, including -0.0); non-zero keeps
        // exact Vec3::length() so 1-ULP boundary values like f32::from_bits(0x3e7f_ffff).sqrt() == 0.5f32 match.
        let speed = if vel.x == 0.0 && vel.y == 0.0 && vel.z == 0.0 { 0.0 } else { vel.length() };
        let mut wanted = None;
        let mut can_settle = (single_running || single_falling) && root_inst.is_some_and(|i| i.parent.is_some());
        let mut hum_ver = 0u32;
        let mut sound_ver = 0u32;
        if ruled & (1 << RUNNING_SOUND) != 0 {
            let running = bound.sounds[RUNNING_SOUND];
            let hum_inst = state.dom.get(bound.humanoid);
            let moving = speed >= 0.5
                && match hum_inst.and_then(|instance| instance.stored(names.move_direction)) {
                    Some(Value::Vector3(v)) => v.x != 0.0 || v.y != 0.0 || v.z != 0.0,
                    _ => false,
                };
            let snd_inst = state.dom.get(running);
            let playing = snd_inst.is_some_and(|sound| matches!(sound.stored(names.playing), Some(Value::Bool(true))));
            if moving != playing {
                wanted = Some((running, names.playing, Value::Bool(moving)));
                can_settle = false;
            } else if can_settle && single_running {
                if let (Some(h), Some(s)) = (hum_inst, snd_inst)
                    && h.parent.is_some()
                    && s.parent.is_some()
                {
                    hum_ver = h.version;
                    sound_ver = s.version;
                } else {
                    can_settle = false;
                }
            }
        }
        if ruled & (1 << FREE_FALLING) != 0 {
            let falling = bound.sounds[FREE_FALLING];
            let snd_inst = state.dom.get(falling);
            if let Some(Value::Number(volume)) = snd_inst.and_then(|sound| sound.stored(names.volume)) {
                let to = if speed > 75.0 { (volume + 0.9 * delta).clamp(0.0, 1.0) } else { 0.0 };
                let to = f64::from(to as f32);
                if to != *volume {
                    wanted = Some((falling, names.volume, Value::Number(to)));
                    can_settle = false;
                } else if can_settle && single_falling {
                    if (speed <= 75.0 || speed.is_nan())
                        && let Some(s) = snd_inst
                        && s.parent.is_some()
                    {
                        sound_ver = s.version;
                    } else {
                        can_settle = false;
                    }
                }
            } else if can_settle && single_falling {
                if let Some(s) = snd_inst
                    && s.parent.is_some()
                {
                    sound_ver = s.version;
                } else {
                    can_settle = false;
                }
            }
        }
        if let Some(item) = wanted {
            bound.step_settled.set(false);
            all_settled = false;
            if pending_first.is_none() {
                *pending_first = Some(item);
            } else {
                pending_more.push(item);
            }
        } else if can_settle {
            bound.step_versions.set((root_inst.unwrap().version, hum_ver, sound_ver));
            bound.step_structure.set(dom_sv);
            bound.step_settled.set(true);
        } else {
            bound.step_settled.set(false);
            all_settled = false;
        }
    }
    if all_settled {
        characters.settled_write_version.set(dom_wv);
        characters.settled_structure_version.set(dom_sv);
        characters.all_settled.set(true);
    } else {
        characters.all_settled.set(false);
    }
}

/// Each frame, before Stepped's handlers (services/mod.rs): Running and FreeFalling by the root's speed (module documentation,
/// "Each frame"), `delta` the frame's dt. Nothing bound: one compare.
pub(crate) fn step(engine: &Rc<Engine>, delta: f64) {
    let mut pending_first: Option<(InstanceId, NameId, Value)> = None;
    let mut pending_more: Vec<(InstanceId, NameId, Value)> = Vec::new();
    let has_held = {
        let state = engine.state.borrow();
        let Some(characters) = state.sounds.characters.as_deref() else { return };
        if !characters.held.is_empty() {
            true
        } else {
            if characters.frame_ruled == 0 {
                return;
            }
            if characters.all_settled.get()
                && characters.settled_write_version.get() == state.dom.write_version
                && characters.settled_structure_version.get() == state.dom.structure_version
            {
                return;
            }
            scan_frame_ruled(&state, characters, delta, &mut pending_first, &mut pending_more);
            false
        }
    };
    if has_held {
        // (the Changed events of the states' writes, for the flush after Stepped's and PreSimulation's handlers)
        {
            let mut state = engine.state.borrow_mut();
            let state = &mut *state;
            if let Some(characters) = state.sounds.characters.as_deref_mut()
                && !characters.held.is_empty()
            {
                let mut held = std::mem::take(&mut characters.held);
                for &(sound, name) in &held {
                    if state.dom.get(sound).is_some() {
                        core::fire_computed_changed(state, &engine.reflection, sound, name);
                    }
                }
                held.clear();
                if let Some(characters) = state.sounds.characters.as_deref_mut()
                    && characters.held.is_empty()
                {
                    characters.held = held;
                }
            }
        }
        let state = engine.state.borrow();
        if let Some(characters) = state.sounds.characters.as_deref()
            && characters.frame_ruled > 0
        {
            scan_frame_ruled(&state, characters, delta, &mut pending_first, &mut pending_more);
        }
    }
    if let Some((sound, name, value)) = pending_first {
        let muted = Muted::raise(&engine.state.borrow().sched.muted);
        write(engine, sound, name, value);
        for (sound, name, value) in pending_more {
            write(engine, sound, name, value);
        }
        drop(muted);
    }
}

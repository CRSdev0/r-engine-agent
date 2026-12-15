//! Sounds: their asset's length and their playback on r-engine's clock, one [`Playback`] per Sound that anything asked of (the one owner
//! of a Sound's transport: methods, property writes, the step's natural ends and loops, a loopback client's replicated changes).
//! Measured in Roblox 0.747.0.7471481 playing client and server (headless, native audio; own Ogg Vorbis tones served as
//! `rbxasset://` files, script identity 2, Workspace.SignalBehavior Deferred, each case captured twice; docs/engine.md, Log
//! 2026-11-29, "Sounds"); a client and a server alike unless said:
//!
//! - **Loading.** A Sound loads its SoundId while it is in the DataModel (under the Workspace, a service, a part; not in a parentless
//!   tree): IsLoaded true, TimeLength the asset's length ([`crate::sound_length`]), Changed for IsLoaded then TimeLength, then
//!   Loaded(SoundId). An id another Sound in the DataModel has loaded now loads at once (a clone of a loaded Sound or a new Sound of
//!   its id parented, a Sound coming back, a new SoundId: IsLoaded true right after the move or write, its Changed and Loaded queued
//!   then, before a Play's Played); any other id (one whose Sounds all left or were destroyed since, a frame ago too: S02 kit
//!   reload.luau) completes its load at the frame's sound step after the Sound came into the DataModel or took the id
//!   ([`Sounds::held`]). Leaving the DataModel unloads it (IsLoaded false, TimeLength 0, Changed for IsLoaded only); coming back,
//!   or a new SoundId, loads it again and fires Loaded again. One that comes in or leaves inside a tree (a Model, a clone, a loopback
//!   client's replicated tree, an ancestor's Destroy) does so at the move as well ([`tree_moved`]). One in the DataModel before any
//!   script ran (a mount's, a join copy) is loaded from the first script on, quietly ([`Playback::quiet`]). An id that does not load
//!   says "Failed to load sound <id>: <why>" (an error line, once an id here) and stays unloaded, TimeLength 0 (its Changed fires all
//!   the same). An empty SoundId loads nothing and says nothing.
//! - **Transport.** Playing is the request; IsPlaying (isPlaying) reads it and IsPaused its opposite, unloaded or not, without
//!   Changed of their own. `Play()` fires Played(SoundId) unless it was playing (a playing Sound restarts without it), moves
//!   TimePosition to where it starts and sets Playing. `Pause()` of a playing Sound fires Paused and clears Playing, the playhead
//!   held; `Resume()` of one that is not playing fires Resumed and sets Playing, from the playhead (from rest too). `Stop()` of a
//!   playing Sound fires Stopped, clears Playing and moves TimePosition to 0; of one that is not playing (paused included) it does
//!   nothing. Writing Playing is Resume or Pause without the event. Each method's event fires before its property changes. A Sound
//!   with no parent changes Playing as the methods would but fires none of Played, Paused, Resumed and Stopped (one in a parentless
//!   tree fires them, as one in the DataModel does); a Sound played outside the DataModel starts when it comes in, from where Play
//!   would start.
//! - **Where the audio starts.** A Play() or Resume() is heard from the call (its mixer block), whether the asset was loaded or
//!   is loading: here the asset's length is read at the call ([`Load::Ready`]) and the playhead moves from it, while IsLoaded
//!   and Loaded still wait for the step as above.
//! - **Where Play starts**: at the last TimePosition a script wrote (at first the one it has when first looked at: a saved one, a
//!   clone's; 0 after a Stop), held to the playback region. So a Pause and a Play start over, while a TimePosition written at rest is
//!   where Play begins. Play moves TimePosition to that last one written (Changed only when that changes it) and its playhead, and
//!   reads, from the region's start before it.
//! - **Playing without a call**: a clone takes the TimePosition a read gives at the Clone and keeps Playing ([`copy_read`]); one, or
//!   any Sound whose Playing is true when it comes into the DataModel, plays from its TimePosition once loaded, firing no Played.
//!   One in the DataModel and Playing from the start (a place's saved playing Sound in any service, a join copy) plays from the
//!   first step ([`sweep`]).
//! - **Edit mode** (Studio 0.748's edit DataModel, hidden sessions): Sounds load and the methods fire their events and set Playing,
//!   but no playhead moves and nothing is heard ([`start_advancing`]).
//! - **The playhead** advances by the game time × PlaybackSpeed while the Sound plays and is loaded (an unloaded one that plays
//!   holds still: no end, no Ended). A read of a playing Sound's TimePosition is whole milliseconds (`round(t × 1000) / 1000`, as
//!   a client's audio position reads); a paused one holds the read it had. TimePosition moved by playback fires no Changed; one moved
//!   by a write, Play or Stop does. A written TimePosition reads as written (beyond the end, negative too; NaN changes nothing);
//!   while playing, past the end it ends the Sound at the next step and before the playback region it plays from the region's start.
//!   PlaybackSpeed is held to 0..20 (float32; NaN changes nothing); 0 holds the playhead with the Sound still playing.
//!   A write before the playback region (before 0 without one) is read as written until the next step, but the audio goes on from
//!   the region's start from the write: the step moves the playhead on from there, by the time since the write. A region written
//!   so the playhead falls before it moves the playhead at the next step instead, and a Resume (or a Playing write) of a Sound held
//!   before the region starts it at the region's start, read so at once.
//!   A script's TimePosition write costs a client a seek whatever it stores (0.30 us, the value it holds too), 0.39 when it
//!   changes and 0.55 when the Sound is heard; a PlaybackSpeed write 0.14 when it changes (0.185 heard) and a quiet write when it
//!   does not; NaN either way a quiet one ([`script_write`], cost.rs SOUND_TIME_POSITION_WRITE).
//! - **Natural end and loops** (the sound step: at a frame's start, before PreAnimation; a client's after its PreRender handlers).
//!   Not looped, a playhead at the end clears Playing and moves TimePosition to 0 without Changed, then fires Ended(SoundId) once.
//!   Looped, it goes round to the loop's start, the time past the end kept, and fires DidLoop(SoundId, loops since Play), once a
//!   step however many times it went round; one started past its loop's end goes round as [`wrap_of`] says.
//! - **Regions.** With PlaybackRegionsEnabled, PlaybackRegion (when its Max is above its Min) is the part played, held to the
//!   sound, and LoopRegion within it the part looped. TimeLength stays the whole asset's.
//! - **PlayLocalSound** on a client plays a copy nothing reads: the Sound's properties and events stay as they were. A server
//!   raises "SoundService:PlayLocalSound only works on a client." (lua/sides.rs). The copy plays from the Sound's TimePosition
//!   as a read gives it at the call (a playing Sound's playhead, a paused one's place, one written at rest), held to the
//!   playback region, once: it never loops, and later changes to the Sound (Volume, TimePosition, PlaybackSpeed, Stop,
//!   Destroy) do not reach it. It plays for a Sound outside the DataModel and for one whose asset is still loading. It plays in
//!   the SoundGroup the Sound had at the call and follows that group's gain (its Volume, the groups it is moved into) until the
//!   group leaves the DataModel, from when it plays without one ([`copy_group`]); so does PlayOnRemove's copy.
//! - **PlayOnRemove**: a Sound with it set that leaves the DataModel (Destroy, Parent nil, an ancestor's either, ClearAllChildren)
//!   plays such a copy too, from the removal (each removal one), heard from where its parent part or attachment was. None for a
//!   Sound never in the DataModel or already out of it.
//! - **Loopback.** A server's Played, Paused, Resumed and Stopped reach its client in their place among the frame's changes, and
//!   the client fires them; its copy plays, ends and loops on the client's own clock from the replicated Playing, TimePosition and
//!   the rest.
//!
//! Not modelled: where in the frame a client's mixer moves the playhead (a 1024-sample block of its 48 kHz output, 21.33 ms of real
//! time, whenever it falls), local and PlayOnRemove copies beyond a recording's rows (nothing a script reads), roll-off and panning (nothing a script reads: a
//! recording says where each voice is heard from, [`Listener`], and a renderer's mixer applies them), SoundGroups beyond the gain
//! a recording hears ([`group_volume`]), PlaybackLoudness (a playing Sound's read reports itself, Output `missing`), the mixer block
//! a client plays from the asset's start when a looped Sound starts past its LoopRegion's end, a mounted Sound saved playing in a
//! lazily imported model not made yet (it starts when something first asks of it), and a mounted Sound nothing asked of holding its
//! id for another's load.
//!
//! **What a recording hears** (record/mod.rs's sound log, through [`Sounds::observe`]; nothing is reported without an observer): each
//! [`Change`] of what a mixer would play, at the moment it happens, as this module's own state has it. A Sound is heard while its
//! playhead moves ([`Playback::advancing`]: Playing, its asset's length known, in the DataModel), so a Play() is heard at the call
//! (its asset still loading included), one whose asset does not load never, and a Sound that leaves the DataModel or takes a new
//! SoundId falls silent until it loads again.

use std::{
    path::PathBuf,
    rc::{Rc, Weak},
};

use mlua::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    ClassId, Engine, InstanceId, NameId, Reflection, State, instance as core,
    lua::{Args, none},
    services::{GetterFn, getter, method},
    value::{Str, Value},
};

#[cfg(test)]
#[path = "sound_tests.rs"]
mod tests;

/// What the rules read, interned once.
pub struct Names {
    pub sound: ClassId,
    pub sound_id: NameId,
    pub playing: NameId,
    pub time_position: NameId,
    pub playback_speed: NameId,
    pub looped: NameId,
    pub regions_enabled: NameId,
    pub playback_region: NameId,
    pub loop_region: NameId,
    pub is_loaded: NameId,
    pub time_length: NameId,
    pub played: NameId,
    pub paused: NameId,
    pub resumed: NameId,
    pub stopped: NameId,
    pub ended: NameId,
    pub loaded: NameId,
    pub did_loop: NameId,
    /// Whether a removal from the DataModel plays a copy (only a recording hears it)
    pub play_on_remove: NameId,
    /// What only a recording reads: the Sound's own gain, its SoundGroup and the group's (record/mod.rs's sound log)
    pub volume: NameId,
    pub sound_group: NameId,
    pub group: Option<ClassId>,
    /// The DataModel's class: a SoundGroup whose top ancestor is no DataModel gives no gain ([`group_gain`])
    pub data_model: Option<ClassId>,
}

impl Names {
    fn new(reflection: &Reflection) -> Option<Names> {
        let name = |text: &str| reflection.name_id(text);
        Some(Names {
            data_model: reflection.class_id("DataModel"),
            volume: name("Volume")?,
            sound_group: name("SoundGroup")?,
            group: reflection.class_id("SoundGroup"),
            sound: reflection.class_id("Sound")?,
            sound_id: name("SoundId")?,
            playing: name("Playing")?,
            time_position: name("TimePosition")?,
            playback_speed: name("PlaybackSpeed")?,
            looped: name("Looped")?,
            regions_enabled: name("PlaybackRegionsEnabled")?,
            playback_region: name("PlaybackRegion")?,
            loop_region: name("LoopRegion")?,
            is_loaded: name("IsLoaded")?,
            time_length: name("TimeLength")?,
            played: name("Played")?,
            paused: name("Paused")?,
            resumed: name("Resumed")?,
            stopped: name("Stopped")?,
            ended: name("Ended")?,
            loaded: name("Loaded")?,
            did_loop: name("DidLoop")?,
            play_on_remove: name("PlayOnRemove")?,
        })
    }
}

/// Where a Sound's asset is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Load {
    /// No SoundId
    None,
    /// An id that did not load: tried again for a new id, or when the Sound comes back into the DataModel
    Failed,
    /// A SoundId, outside the DataModel: it loads when it comes in
    Waiting,
    /// In the DataModel: loads at the next sound step
    Due,
    /// In the DataModel, its asset's length known (read at a Play() or Resume() call, or by another Sound before): its playhead can
    /// move as a client's audio does from the call, while the load a script sees (IsLoaded, TimeLength, Loaded) completes at the
    /// next sound step as [`Load::Due`]'s
    Ready(f64),
    /// Loaded: its length in seconds
    Loaded(f64),
}

impl Load {
    /// The asset's length, once it is known ([`Load::Ready`] or [`Load::Loaded`]).
    #[inline]
    pub fn length(self) -> Option<f64> {
        match self {
            Load::Ready(length) | Load::Loaded(length) => Some(length),
            _ => None,
        }
    }
}

/// One Sound's state.
#[derive(Clone, Copy, Debug)]
pub struct Playback {
    pub load: Load,
    /// The playhead (source seconds) at engine time `at`, moving at `speed` while it advances ([`Playback::advancing`])
    pub position: f64,
    pub at: f64,
    pub speed: f64,
    /// Whether the playhead moves: Playing, its asset's length known ([`Load::length`]) and in the DataModel
    pub advancing: bool,
    /// Where Play starts: the last TimePosition written (0 at first and after a Stop)
    pub start: f64,
    /// DidLoop's count since the last Play
    pub loops: u32,
    /// Listed for the step ([`Sounds::stepped`])
    listed: bool,
    /// A Play() (or a loopback server's, on a client's copy) not heard yet: the playhead's next start is a [`Change::Play`]
    pending_play: bool,
    /// The anchor is a TimePosition a script wrote while the Sound played: one before the playback region plays from the region's
    /// start from the write (the next step moves it there, on by the time since)
    seeked: bool,
    /// A region changed while the playhead moved: the next step takes it (as a client's audio does, a frame after the write) and a
    /// recording hears it there ([`Change::Set`])
    regions_due: bool,
    /// Its load completes without Changed or Loaded: a Sound in the DataModel since before anything asked of it (a mount's, a
    /// loopback client's join copy) was loaded before any script could listen ([`refresh_load`])
    quiet: bool,
    /// A read gives the playhead's exact place until the next step (a client's read after a LoopRegion wrap of a playhead that started
    /// past the loop's end: [`wrap_of`])
    exact: bool,
    /// The anchor is where a start put it (a Play, a Resume, a Playing write, a TimePosition written while it plays): no step has
    /// moved it since ([`wrap_of`])
    fresh: bool,
    /// Cached playback/loop window and Looped flag for [`Self::window_version`] (instance.version) and current load
    window_version: u32,
    window_valid: bool,
    looped: bool,
    /// The loop is a LoopRegion within the part played (not the part played itself)
    loop_region: bool,
    win_start: f64,
    /// `loop_end` when `looped`, else `win_end`
    active_end: f64,
    loop_start: f64,
}

impl Default for Playback {
    fn default() -> Self {
        Playback {
            load: Load::None,
            position: 0.0,
            at: 0.0,
            speed: 1.0,
            advancing: false,
            start: 0.0,
            loops: 0,
            listed: false,
            pending_play: false,
            seeked: false,
            regions_due: false,
            quiet: false,
            exact: false,
            fresh: false,
            window_version: 0,
            window_valid: false,
            looped: false,
            loop_region: false,
            win_start: 0.0,
            active_end: 0.0,
            loop_start: 0.0,
        }
    }
}

impl Playback {
    /// The playhead at engine time `now` (unrounded).
    #[inline]
    pub fn position_at(&self, now: f64) -> f64 {
        if self.advancing { self.position + (now - self.at) * self.speed } else { self.position }
    }
}

/// Which of Sound's default getters `lua/raw.rs` can answer directly in C without falling back through mlua.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FastRead {
    TimePosition,
    IsPlaying,
    IsPaused,
    IsLoaded,
    TimeLength,
}

type WeakGetter = Weak<dyn Fn(&Lua, &Rc<Engine>, InstanceId) -> Result<LuaValue, crate::lua::Flow>>;

/// Weak references to the getters [`install`] registered on `Sound`, so `lua/raw.rs` only uses its C fast path when no host
/// layer replaced the getter.
struct DefaultGetters {
    time_position: WeakGetter,
    is_loaded: WeakGetter,
    time_length: WeakGetter,
    is_playing: Option<(NameId, WeakGetter)>,
    is_playing_lower: Option<(NameId, WeakGetter)>,
    is_paused: Option<(NameId, WeakGetter)>,
}

/// Where SoundService hears from (lua/services.luau's SetListener tells it, `R.SoundListener`): the CurrentCamera until set.
/// A recording reads the CFrame it gives each frame (record/mod.rs `listen`), as a 0.747 client hears (measured 2026-11-30 on
/// own tones, docs/cli.md "Where a voice is heard from"): `Camera` the CurrentCamera's CFrame, `CFrame` the one given (the camera
/// moving changes nothing), `ObjectPosition` the object's position turned as the camera is, `ObjectCFrame` the object's CFrame;
/// a Model's is its pivot. An object that left the DataModel is heard where it was. (The CFrame boxed: State's layout as it was.)
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Listener {
    #[default]
    Camera,
    CFrame(Box<glam::Affine3A>),
    ObjectPosition(InstanceId),
    ObjectCFrame(InstanceId),
}

/// The engine's Sounds (State.sounds).
pub struct Sounds {
    /// Where SoundService hears from ([`Listener`])
    pub listener: Listener,
    names: Option<Rc<Names>>,
    pub kept: FxHashMap<InstanceId, Playback>,
    /// Those the step looks at: a load due or waiting, or playing and loaded
    stepped: Vec<InstanceId>,
    /// A transport change of this module's own is being stored: the property hook leaves it alone
    writing: bool,
    /// Each SoundId's length or why it has none, read once an engine ([`length_of`])
    lengths: FxHashMap<Str, Result<f64, String>>,
    /// The ids whose failure was said
    warned: FxHashSet<Str>,
    /// How many Sounds in the DataModel have each id loaded now: another Sound of one of these loads at once ([`refresh_load`]), of
    /// any other id at the next step (a 0.747 client reloads an id no Sound holds any more, a frame later too: S02 kit reload.luau)
    held: FxHashMap<Str, u32>,
    /// The id each of those Sounds holds ([`hold`], [`release`]: a SoundId write has stored the new one when the hook runs)
    holding: FxHashMap<InstanceId, Str>,
    /// The first step looked for Sounds that were in the DataModel and Playing before anything asked of them ([`sweep`])
    swept: bool,
    /// An edit run: Sounds load, but no playhead moves ([`start_advancing`])
    edit: bool,
    /// Who hears each [`Change`] (a recorder's sound log); None: nothing is reported
    observer: Option<Observer>,
    /// Number of entries in [`Self::kept`] whose `advancing` is true (lets non-advancing reads skip the map when 0)
    advancing_count: u32,
    /// `dom.structure_version` as of which every listed Sound's DataModel membership matches its [`Load`]
    checked_structure: u64,
    /// Interned `Playing` property name for [`fast_is_playing`] without dereferencing `Rc<Names>`
    playing_name: NameId,
    /// Interned `TimePosition` and `PlaybackSpeed` for [`script_write`]'s first look at every number write (none before [`install`])
    time_position_name: NameId,
    playback_speed_name: NameId,
    sound_class: ClassId,
    /// Default getters installed by [`install`], for [`fast_read`]
    getters: Option<DefaultGetters>,
    /// Cached `<state dir>/sounds` path so [`length_of`] avoids env lookups and path joins on every load
    sounds_dir: Option<PathBuf>,
    /// A client's characters with their Sounds (world/character_sounds.rs; none until a Character changes on a client)
    pub(crate) characters: Option<Box<super::character_sounds::Characters>>,
    /// The audio graph: wires, AudioPlayers, emitters and listeners (services/audio.rs; made at install)
    pub(crate) audio: Option<Box<crate::services::audio::Audio>>,
}

impl Default for Sounds {
    fn default() -> Self {
        Sounds {
            listener: Listener::Camera,
            names: None,
            kept: FxHashMap::default(),
            stepped: Vec::new(),
            writing: false,
            lengths: FxHashMap::default(),
            warned: FxHashSet::default(),
            held: FxHashMap::default(),
            holding: FxHashMap::default(),
            swept: false,
            edit: false,
            observer: None,
            advancing_count: 0,
            checked_structure: u64::MAX,
            playing_name: 0,
            time_position_name: NameId::MAX,
            playback_speed_name: NameId::MAX,
            sound_class: ClassId::MAX,
            getters: None,
            sounds_dir: None,
            characters: None,
            audio: None,
        }
    }
}

impl Sounds {
    /// Reports each [`Change`] from now on to `observer` (a recorder's sound log: one per engine, the recorded side's).
    pub fn observe(&mut self, observer: Observer) {
        self.observer = Some(observer);
    }

    /// The Sound class (`ClassId::MAX` before [`install`]).
    #[inline]
    pub(crate) fn sound_class(&self) -> ClassId {
        self.sound_class
    }

    /// Whether Sound `id` is heard (its playhead advancing) now.
    #[inline]
    pub(crate) fn is_heard(&self, id: InstanceId) -> bool {
        self.advancing_count > 0 && self.kept.get(&id).is_some_and(|kept| kept.advancing)
    }
}

/// What a Sound's playback did that a mixer hears, reported where it happens ([`Sounds::observe`]): the playhead started or stopped
/// moving, the playback closed, or what it plays changed in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The playhead started moving after a Play() (the Sound's, or a loopback server's on a client's copy), at the call or when the
    /// Sound loaded; a Play() of a playing Sound starts it again
    Play,
    /// It started moving otherwise: Resume(), a Playing write, a load or a return to the DataModel while Playing
    Resume,
    /// It stopped moving and holds its place: Pause(), a Playing write, leaving the DataModel, a new SoundId
    Pause,
    /// The playback closed: Stop() of a playing Sound (a loopback server's too, on a client's copy), or its Destroy
    Stop,
    /// It reached its natural end
    End,
    /// What it plays changed in place: a TimePosition write, PlaybackSpeed, Volume, Looped, the regions, its SoundGroup, a new
    /// SoundId while it was not heard
    Set,
    /// SoundService:PlayLocalSound: a copy of the Sound plays once from its TimePosition as a read gives it now, held to the playback
    /// region (never looped)
    Local,
    /// The Sound, with PlayOnRemove set, left the DataModel (it or an ancestor: `from` is the parent that one had): a copy plays as a
    /// local one does, heard from where the Sound's parent is, or `from` when it was the Sound that left
    Removed { from: InstanceId },
}

/// Hears each [`Change`] of a Sound, with the state as the change left it.
pub type Observer = Rc<dyn Fn(&State, InstanceId, Change)>;

/// Tells the observer, if any, of `change`.
#[inline]
fn report(state: &State, id: InstanceId, change: Change) {
    if let Some(observer) = &state.sounds.observer {
        observer(state, id, change);
    }
}

/// What a mixer plays of a Sound at a [`Change`] (record/mod.rs's sound log): its asset, gains, speed, where it plays from, and the
/// parts of the asset it plays and loops.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    pub sound_id: Str,
    /// The Sound's own Volume, and the product of its SoundGroup's and the groups that hold that group ([`group_volume`])
    pub volume: f64,
    pub group_volume: f64,
    pub speed: f64,
    /// Where it plays from, in seconds of the asset: the playhead now, as the next sound step will hold it (a playhead before the
    /// playback region at its start, one past a loop's end gone round, one past the end of a Sound not looped at the end); a held
    /// one where it holds; for a copy ([`Change::Local`], [`Change::Removed`]), the TimePosition a read gives now, held to the
    /// playback region's start
    pub position: f64,
    /// The Sound's Looped; false for a copy, which plays once
    pub looped: bool,
    /// With PlaybackRegionsEnabled, the part played and the part looped as the step plays them (held to the asset once its length is
    /// known); None where there is none (the whole asset; the part played)
    pub playback_region: Option<(f64, f64)>,
    pub loop_region: Option<(f64, f64)>,
}

/// Borrowed view of [`Heard`] for in-crate hot paths (record/mod.rs): avoids cloning `sound_id`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeardRef<'a> {
    pub sound_id: Option<&'a Str>,
    pub volume: f64,
    pub group_volume: f64,
    pub speed: f64,
    pub position: f64,
    pub looped: bool,
    pub playback_region: Option<(f64, f64)>,
    pub loop_region: Option<(f64, f64)>,
}

/// What `id`'s playback plays now ([`Heard`]); None for no Sound.
pub fn heard(state: &State, id: InstanceId, change: Change) -> Option<Heard> {
    let h = heard_ref(state, id, change)?;
    Some(Heard {
        sound_id: h.sound_id.cloned().unwrap_or_else(|| Str::from("")),
        volume: h.volume,
        group_volume: h.group_volume,
        speed: h.speed,
        position: h.position,
        looped: h.looped,
        playback_region: h.playback_region,
        loop_region: h.loop_region,
    })
}

/// Borrowed form of [`heard`]: single instance lookup, single `window` calculation, no `Str` clone.
pub(crate) fn heard_ref<'a>(state: &'a State, id: InstanceId, change: Change) -> Option<HeardRef<'a>> {
    let names = state.sounds.names.as_deref()?;
    let inst = state.dom.get(id)?;
    if inst.class != names.sound {
        return None;
    }
    let kept = state.sounds.kept.get(&id);
    let length = kept.and_then(|kept| kept.load.length());
    let enabled = matches!(inst.stored(names.regions_enabled), Some(Value::Bool(true)));
    let looped = matches!(inst.stored(names.looped), Some(Value::Bool(true)));
    let (win, playback_region, loop_region) = match (enabled, length) {
        (false, _) => (None, None, None),
        (true, Some(length)) => {
            let win = window_of(state, inst, names, length);
            let (start, end, loop_start, loop_end) = win;
            let played = range_of(state, inst, names.playback_region).filter(|(min, max)| max > min).map(|_| (start, end));
            let looping = range_of(state, inst, names.loop_region).filter(|(min, max)| max > min && max.min(end) > min.max(start)).map(|_| (loop_start, loop_end));
            (Some(win), played, looping)
        }
        // (its length not known: the regions as written, the played part from 0 and the looped part within it)
        (true, None) => {
            let played = range_of(state, inst, names.playback_region).filter(|(min, max)| max > min).map(|(min, max)| (min.max(0.0), max));
            let (start, end) = played.unwrap_or((0.0, f64::INFINITY));
            let looping = range_of(state, inst, names.loop_region).filter(|(min, max)| max > min && max.min(end) > min.max(start)).map(|(min, max)| (min.max(start), max.min(end)));
            (None, played, looping)
        }
    };
    let copy = matches!(change, Change::Local | Change::Removed { .. });
    let position = match (change, kept) {
        (Change::Local | Change::Removed { .. }, _) => {
            // (where a client's copy starts: the read now, a playing Sound's in whole milliseconds, held to the part played)
            let read = fast_time_position(state, id, names.time_position);
            let from = playback_region.map_or(0.0, |(start, _)| start);
            if read < from { from } else { read }
        }
        (_, Some(kept)) if kept.advancing => {
            let now = state.sched.time();
            let at = kept.position_at(now);
            match length {
                Some(length) => {
                    let (start, end, loop_start, loop_end) = win.unwrap_or((0.0, length, 0.0, length));
                    let at = if at < start { start } else { at };
                    if looped && loop_end > loop_start {
                        // (as the step will hold it: wrap_of's, a start past the end of a part played that loops from its start)
                        let span = loop_end - loop_start;
                        if at < loop_end {
                            at
                        } else if kept.fresh && kept.position >= loop_end && (loop_start, loop_end) == (start, end) {
                            loop_start + ((now - kept.at) * kept.speed) % span
                        } else {
                            loop_start + (at - loop_end) % span
                        }
                    } else {
                        at.min(end)
                    }
                }
                None => at,
            }
        }
        // (a held playhead is the TimePosition stored: where it stopped, or what a script wrote since)
        _ => match inst.stored(names.time_position) {
            Some(Value::Number(number)) => *number,
            _ => 0.0,
        },
    };
    let volume = match inst.stored(names.volume) {
        Some(Value::Number(number)) => *number,
        _ => 0.5,
    };
    let speed = match inst.stored(names.playback_speed) {
        Some(Value::Number(number)) => *number,
        _ => 1.0,
    };
    let sound_id = match inst.stored(names.sound_id) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    };
    Some(HeardRef {
        sound_id,
        volume,
        group_volume: group_gain_of(state, names, inst),
        speed,
        position,
        looped: looped && !copy,
        playback_region,
        loop_region,
    })
}

/// A Sound's SoundGroup gain ([`group_gain`]); 1 for no Sound.
pub fn group_volume(state: &State, id: InstanceId) -> f64 {
    state.sounds.names.as_deref().map_or(1.0, |names| group_gain(state, names, id))
}

/// A Sound's SoundGroup gain: the group its SoundGroup property names (being parented under a group is no membership), its Volume
/// times that of each SoundGroup it is parented to in turn, ending at the first parent that is not one (a Folder, a Model, a
/// Sound); 1 without a group, or with one outside the DataModel (no parent, in a group or a Folder with none, destroyed). Measured
/// on a 0.747 client's mix (a silent tap of its audio output, parity S03, two sessions; the docs' 0.5 x 0.5 = 0.25, nested groups'
/// 0.125): every product to 10 x 10 heard unclamped, a group put back into the DataModel heard again at once.
fn group_gain(state: &State, names: &Names, id: InstanceId) -> f64 {
    let Some(inst) = state.dom.get(id) else { return 1.0 };
    group_gain_of(state, names, inst)
}

#[inline]
fn group_gain_of(state: &State, names: &Names, inst: &crate::dom::Instance) -> f64 {
    let Some(&Value::Instance(first)) = inst.stored(names.sound_group) else { return 1.0 };
    chain(state, names, first).unwrap_or(1.0)
}

/// The gain of `first` and the SoundGroups it is parented to in turn ([`group_gain`]); None when it is no SoundGroup, or not in
/// the DataModel.
fn chain(state: &State, names: &Names, first: InstanceId) -> Option<f64> {
    let class = names.group?;
    let mut gain = 1.0;
    let mut at = first;
    loop {
        let inst = state.dom.get(at).filter(|instance| instance.class == class)?;
        gain *= match inst.stored(names.volume) {
            Some(Value::Number(number)) => *number,
            _ => 0.5,
        };
        match inst.parent {
            Some(parent) if state.dom.get(parent).is_some_and(|instance| instance.class == class) => at = parent,
            Some(parent) => {
                // (in the DataModel: its top ancestor is the game)
                let mut top = parent;
                while let Some(up) = state.dom.parent_of(top) {
                    top = up;
                }
                return (names.data_model.is_some() && state.dom.get(top).map(|instance| instance.class) == names.data_model).then_some(gain);
            }
            None => return None,
        }
    }
}

/// The SoundGroup a Sound's copy plays in (a local play's, PlayOnRemove's): the one its SoundGroup property names at the copy's
/// start, when that one is in the DataModel. A 0.747 client's copy stays in it whatever the Sound does after (its SoundGroup or
/// Volume changed, the Sound destroyed) and follows its gain ([`copy_gain`]) while it plays (parity S03, two sessions).
pub(crate) fn copy_group(state: &State, id: InstanceId) -> Option<InstanceId> {
    let names = state.sounds.names.as_deref()?;
    let Some(&Value::Instance(first)) = state.dom.get(id)?.stored(names.sound_group) else { return None };
    chain(state, names, first).map(|_| first)
}

/// The gain of a copy's group now ([`copy_group`]); None once it left the DataModel, from when the copy plays without a group for
/// good (put back, it gives the copy nothing again).
pub(crate) fn copy_gain(state: &State, group: InstanceId) -> Option<f64> {
    chain(state, state.sounds.names.as_deref()?, group)
}

/// What a script's write of a Sound's or a SoundGroup's Volume stores (lua/instance.rs, before the store; float32 after): held to
/// 0..10, an infinity to its end, NaN keeping the value it has (a 0.747 client and server alike, parity probe sound_group_volume).
/// Held in place; only NaN looks at the state ([`volume_held`]).
#[inline]
pub(crate) fn volume_as_stored(engine: &Engine, id: InstanceId, name: NameId, number: &mut f64) {
    if number.is_nan() {
        *number = volume_held(engine, id, name);
    } else {
        *number = number.clamp(0.0, 10.0);
    }
}

/// The Volume a NaN write keeps ([`volume_as_stored`]).
#[cold]
#[inline(never)]
fn volume_held(engine: &Engine, id: InstanceId, name: NameId) -> f64 {
    engine.state.borrow().dom.number(id, name).unwrap_or(0.5)
}

/// A client's TimePosition read of a playing Sound: whole milliseconds.
#[inline]
pub fn whole_ms(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

/// Identifies Sound's default getters for `lua/raw.rs`'s C read fast path (only when no layer replaced the getter).
pub(crate) fn fast_read(engine: &Engine, class: ClassId, name: NameId, found: &GetterFn) -> Option<FastRead> {
    let state = engine.state.borrow();
    let names = state.sounds.names.as_deref()?;
    if class != names.sound {
        return None;
    }
    let getters = state.sounds.getters.as_ref()?;
    let same = |weak: &WeakGetter| weak.upgrade().is_some_and(|g| Rc::ptr_eq(&g, found));
    if name == names.time_position && same(&getters.time_position) {
        return Some(FastRead::TimePosition);
    }
    if name == names.is_loaded && same(&getters.is_loaded) {
        return Some(FastRead::IsLoaded);
    }
    if name == names.time_length && same(&getters.time_length) {
        return Some(FastRead::TimeLength);
    }
    if let Some((member, ref weak)) = getters.is_playing
        && name == member
        && same(weak)
    {
        return Some(FastRead::IsPlaying);
    }
    if let Some((member, ref weak)) = getters.is_playing_lower
        && name == member
        && same(weak)
    {
        return Some(FastRead::IsPlaying);
    }
    if let Some((member, ref weak)) = getters.is_paused
        && name == member
        && same(weak)
    {
        return Some(FastRead::IsPaused);
    }
    None
}

/// C fast-path `Sound.TimePosition` read.
#[inline]
pub(crate) fn fast_time_position(state: &State, id: InstanceId, prop: NameId) -> f64 {
    if state.sounds.advancing_count > 0
        && let Some(kept) = state.sounds.kept.get(&id)
        && kept.advancing
    {
        return read_of(kept, state.sched.time());
    }
    stored_time_position(state, prop, id)
}

/// A moving playhead's TimePosition read: whole milliseconds, or its exact place just after a wrap that keeps it ([`Playback::exact`]).
#[inline]
fn read_of(kept: &Playback, now: f64) -> f64 {
    if kept.exact { kept.position } else { whole_ms(kept.position_at(now)) }
}

/// C fast-path `Sound.IsPlaying` / `isPlaying` read (and negated for `IsPaused`).
#[inline]
pub(crate) fn fast_is_playing(state: &State, id: InstanceId) -> bool {
    matches!(state.dom.at(id).stored(state.sounds.playing_name), Some(Value::Bool(true)))
}

/// C fast-path `Sound.IsLoaded` read; `None` when the Sound has never been looked at yet (falls back to `state_of`).
#[inline]
pub(crate) fn fast_is_loaded(state: &State, id: InstanceId) -> Option<bool> {
    state.sounds.kept.get(&id).map(|kept| matches!(kept.load, Load::Loaded(_)))
}

/// C fast-path `Sound.TimeLength` read; `None` when the Sound has never been looked at yet (falls back to `state_of`).
#[inline]
pub(crate) fn fast_time_length(state: &State, id: InstanceId) -> Option<f64> {
    state.sounds.kept.get(&id).map(|kept| match kept.load {
        Load::Loaded(length) => length,
        _ => 0.0,
    })
}

/// Whether a script's write (lua/instance.rs script_set_property, the one path a script's write takes, lua/raw.rs's fast one and
/// the coercing one alike: these have no setter) is a number for a Sound's TimePosition (`Some(true)`) or PlaybackSpeed
/// (`Some(false)`), which [`script_write`] stores; two compares of the name for any other write.
#[inline]
pub(crate) fn written(state: &State, id: InstanceId, name: NameId, value: &Value) -> Option<bool> {
    let sounds = &state.sounds;
    let time = name == sounds.time_position_name;
    ((time || name == sounds.playback_speed_name) && matches!(value, Value::Number(_)) && state.dom.at(id).class == sounds.sound_class).then_some(time)
}

/// A script's write of a Sound's TimePosition (`time`) or PlaybackSpeed ([`written`]): stores it and says whether it changed and
/// what it costs. NaN changes nothing; PlaybackSpeed is held to 0..20 (float32); a playing Sound's TimePosition is stored as its
/// read before the write, so a write of the value it last held still moves the playhead. Priced as a client's or a server's (cost.rs
/// SOUND_TIME_POSITION_WRITE): a TimePosition write costs a seek whatever it stores, more when it changes and more again when the
/// Sound is heard; a PlaybackSpeed write that stores nothing new is quiet.
pub(crate) fn script_write(engine: &Engine, id: InstanceId, name: NameId, time: bool, value: &Value) -> (bool, f64) {
    let &Value::Number(to) = value else { return (false, crate::cost::WRITE_QUIET) };
    if to.is_nan() {
        return (false, crate::cost::WRITE_QUIET);
    }
    let heard = if time { store_read(&mut engine.state.borrow_mut(), &engine.reflection, id) } else { heard_now(&engine.state.borrow(), id) };
    let stored = if time { to } else { f64::from(to.clamp(0.0, 20.0) as f32) };
    let changed = crate::lua::instance::set_property(engine, id, name, Value::Number(stored));
    use crate::cost::*;
    let side = usize::from(engine.options.server());
    let price = match (time, changed, heard) {
        (true, false, _) => SOUND_TIME_POSITION_WRITE[side],
        (true, true, false) => SOUND_TIME_POSITION_CHANGED[side],
        (true, true, true) => SOUND_TIME_POSITION_HEARD[side],
        (false, false, _) => WRITE_QUIET,
        (false, true, false) => SOUND_SPEED_CHANGED[side],
        (false, true, true) => SOUND_SPEED_HEARD[side],
    };
    (changed, price)
}

/// Whether Sound `id` is heard (its playhead moving) now
#[inline]
fn heard_now(state: &State, id: InstanceId) -> bool {
    state.sounds.is_heard(id)
}

/// A TimePosition write's first step ([`script_write`]; world/character_sounds.rs's writes alike): a heard Sound's TimePosition is
/// stored as its read, so a write of the value it last held still moves the playhead. Returns whether it is heard.
pub(crate) fn store_read(state: &mut State, reflection: &Reflection, id: InstanceId) -> bool {
    let sounds = &state.sounds;
    let held = if sounds.advancing_count > 0 { sounds.kept.get(&id).filter(|kept| kept.advancing).map(|kept| read_of(kept, state.sched.time())) } else { None };
    if let Some(before) = held {
        let name = state.sounds.time_position_name;
        core::raw_set_silent(state, reflection, id, name, Value::Number(before));
    }
    held.is_some()
}

fn names(state: &State) -> Option<Rc<Names>> {
    state.sounds.names.clone()
}

#[inline]
fn is_sound(state: &State, names: &Names, id: InstanceId) -> bool {
    state.dom.get(id).is_some_and(|instance| instance.class == names.sound)
}

#[inline]
fn in_data_model(state: &State, game: InstanceId, id: InstanceId) -> bool {
    state.dom.is_descendant_of(id, game)
}

#[inline]
fn has_sound_id(state: &State, names: &Names, id: InstanceId) -> bool {
    matches!(state.dom.at(id).stored(names.sound_id), Some(Value::String(text)) if !text.as_bytes().is_empty())
}

fn sound_id(state: &State, names: &Names, id: InstanceId) -> Str {
    match state.dom.at(id).stored(names.sound_id) {
        Some(Value::String(text)) => text.clone(),
        _ => Str::from(""),
    }
}

#[inline]
fn playing(state: &State, names: &Names, id: InstanceId) -> bool {
    matches!(state.dom.at(id).stored(names.playing), Some(Value::Bool(true)))
}

#[inline]
fn stored_time_position(state: &State, prop: NameId, id: InstanceId) -> f64 {
    match state.dom.at(id).stored(prop) {
        Some(Value::Number(number)) => *number,
        _ => 0.0,
    }
}

#[inline]
fn set_advancing(kept: &mut Playback, advancing_count: &mut u32, on: bool) {
    if kept.advancing != on {
        kept.advancing = on;
        if on {
            *advancing_count += 1;
        } else {
            *advancing_count = advancing_count.saturating_sub(1);
        }
    }
}

#[inline]
fn range_of(state: &State, inst: &crate::dom::Instance, name: NameId) -> Option<(f64, f64)> {
    match inst.stored(name).or_else(|| state.dom.defaults.get(inst.class, name)) {
        Some(Value::NumberRange(range)) => Some((f64::from(range.min), f64::from(range.max))),
        _ => None,
    }
}

/// The part played and the part looped: (start, end, loop start, loop end), in source seconds.
fn window_of(state: &State, inst: &crate::dom::Instance, names: &Names, length: f64) -> (f64, f64, f64, f64) {
    if !matches!(inst.stored(names.regions_enabled), Some(Value::Bool(true))) {
        return (0.0, length, 0.0, length);
    }
    let (start, end) = match range_of(state, inst, names.playback_region) {
        Some((min, max)) if max > min => (min.max(0.0).min(length), max.min(length)),
        _ => (0.0, length),
    };
    let (loop_start, loop_end) = match range_of(state, inst, names.loop_region) {
        Some((min, max)) if max > min && max.min(end) > min.max(start) => (min.max(start), max.min(end)),
        _ => (start, end),
    };
    (start, end, loop_start, loop_end)
}

/// The Sound's state, made at its first use: Play starts at the TimePosition it has then (one a place saved, a clone's: a 0.747
/// client's Play of a Sound saved at rest with TimePosition 2 starts at 2, of a clone of one paused at 0.597 at 0.597; S02 kit P8, C9).
#[inline]
fn kept(state: &mut State, id: InstanceId) -> &mut Playback {
    let prop = state.sounds.time_position_name;
    let dom = &state.dom;
    state.sounds.kept.entry(id).or_insert_with(|| Playback { start: first_start(dom, prop, id), ..Playback::default() })
}

#[cold]
fn first_start(dom: &crate::dom::Dom, prop: NameId, id: InstanceId) -> f64 {
    match dom.at(id).stored(prop) {
        Some(Value::Number(number)) if number.is_finite() => *number,
        _ => 0.0,
    }
}

/// Why a Sound's load is looked at again ([`refresh_load`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Look {
    /// It came into or left the DataModel, itself or with an ancestor: it loads as a client's does then
    Moved,
    /// It took a new SoundId
    NewId,
    /// Something asked of it (a read, a method, a Playing write): one nothing asked of before that is in the DataModel has been there
    /// since before any script could listen (a mount's, a loopback client's join copy: [`Playback::quiet`])
    Asked,
}

/// Counts `id` as holding its SoundId loaded ([`Sounds::held`]).
fn hold(sounds: &mut Sounds, id: InstanceId, uri: &Str) {
    if let std::collections::hash_map::Entry::Vacant(slot) = sounds.holding.entry(id) {
        slot.insert(uri.clone());
        *sounds.held.entry(uri.clone()).or_default() += 1;
    }
}

/// Stops counting `id` as holding an id loaded ([`hold`]).
fn release(sounds: &mut Sounds, id: InstanceId) {
    if let Some(uri) = sounds.holding.remove(&id)
        && let Some(count) = sounds.held.get_mut(&uri)
    {
        *count -= 1;
        if *count == 0 {
            sounds.held.remove(&uri);
        }
    }
}

/// A Sound's load to look at again: due when it has an id and is in the DataModel, waiting outside it; in it, an id another Sound in
/// the DataModel has loaded now loads at once (its Changed and Loaded fire now, as a client's do), and one whose length is known
/// ([`resolve`]) is ready. A loaded one stays loaded unless it takes a new id; a Playing one starts once its length is known. One
/// first asked of while in the DataModel loads quietly ([`Look::Asked`]): at once when its length is known, else at the next step.
fn refresh_load(state: &mut State, reflection: &Reflection, names: &Names, game: InstanceId, id: InstanceId, look: Look) {
    let inside = in_data_model(state, game, id);
    refresh_load_known(state, reflection, names, id, look, inside);
}

fn refresh_load_known(state: &mut State, reflection: &Reflection, names: &Names, id: InstanceId, look: Look, inside: bool) {
    let reload = look == Look::NewId;
    let has_id = has_sound_id(state, names, id);
    let first = match state.sounds.kept.get(&id) {
        Some(existing) if !reload && has_id && inside && matches!(existing.load, Load::Loaded(_) | Load::Ready(_) | Load::Failed) => return,
        Some(_) => false,
        None => true,
    };
    let (loaded, advancing) = state.sounds.kept.get(&id).map_or((false, false), |kept| (matches!(kept.load, Load::Loaded(_)), kept.advancing));
    if (loaded || advancing) && (reload || !inside || !has_id) {
        unload(state, names, id, reflection);
    }
    let quiet = first && look == Look::Asked && has_id && inside;
    let known = match (has_id, inside) {
        (true, true) => match state.dom.at(id).stored(names.sound_id) {
            Some(Value::String(uri)) => match state.sounds.lengths.get(uri) {
                Some(Ok(length)) => Some((*length, quiet || state.sounds.held.contains_key(uri))),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    let kept = kept(state, id);
    let next = match (has_id, inside, kept.load) {
        (false, _, _) => Load::None,
        (true, true, Load::Loaded(_) | Load::Failed) if !reload => return,
        (true, true, _) => match known {
            Some((length, true)) => Load::Loaded(length),
            Some((length, false)) => Load::Ready(length),
            None => Load::Due,
        },
        (true, false, _) => Load::Waiting,
    };
    (kept.load, kept.window_valid, kept.quiet) = (next, false, quiet && next == Load::Due);
    let list = next != Load::None && !kept.listed;
    if list {
        kept.listed = true;
        state.sounds.stepped.push(id);
    }
    if let Load::Loaded(_) = next {
        let uri = sound_id(state, names, id);
        hold(&mut state.sounds, id, &uri);
        if !quiet {
            loaded_now(state, reflection, names, id);
        }
    }
    if next.length().is_some() && playing(state, names, id) {
        start_advancing(state, names, id);
    }
}

/// A move that took `id`, an instance with children, into the DataModel or out of it (instance.rs reparent: `inside` where it is
/// now): every Sound below it loads or unloads as one that moved itself does ([`refresh_load`], the hierarchy hook has `id`'s own).
/// A 0.747 client loads a Sound that comes in inside a Model, a Folder, a clone or a replicated tree (Changed IsLoaded, TimeLength
/// and Loaded that frame for an id another Sound holds, at the step for any other), plays a Playing one from its TimePosition, and
/// unloads one that leaves with its ancestor at once, a playing one holding its place (S02 kit C1-C12, R1-R4; two sessions).
/// Leaving, only the Sounds something asked of have a load to undo. Nothing for an engine with no Sound (the class is counted from
/// [`install`] on); else one more walk of the tree that moved (the move walked it once already: cost.rs moved), in its order.
#[inline]
pub(crate) fn tree_moved(state: &mut State, reflection: &Reflection, id: InstanceId, inside: bool) {
    let class = state.sounds.sound_class;
    if class != ClassId::MAX && (inside || !state.sounds.kept.is_empty()) && state.dom.count_of_class(class) > 0 {
        tree_walk(state, reflection, id, inside, class);
    }
}

/// [`tree_moved`]'s walk, out of line.
#[inline(never)]
fn tree_walk(state: &mut State, reflection: &Reflection, id: InstanceId, inside: bool, class: ClassId) {
    let Some(names) = state.sounds.names.clone() else { return };
    if state.collection.game.is_none() {
        return;
    }
    let sounds = state.dom.descendants_where(id, |instance| instance.class == class);
    for sound in sounds {
        if inside || state.sounds.kept.contains_key(&sound) {
            refresh_load_known(state, reflection, &names, sound, Look::Moved, inside);
        }
    }
}

/// [`tree_moved`] when the caller already collected the moved subtree's descendant Sounds in preorder during its own crossing walk
/// (instance.rs `walk_crossing`), avoiding a second traversal and per-Sound ancestor walks.
#[inline]
pub(crate) fn tree_moved_list(state: &mut State, reflection: &Reflection, sounds: &[InstanceId], inside: bool) {
    if !sounds.is_empty() && (inside || !state.sounds.kept.is_empty()) {
        tree_refresh_list(state, reflection, sounds, inside);
    }
}

/// [`tree_moved_list`]'s refresh loop, out of line.
#[inline(never)]
fn tree_refresh_list(state: &mut State, reflection: &Reflection, sounds: &[InstanceId], inside: bool) {
    let Some(names) = state.sounds.names.clone() else { return };
    if state.collection.game.is_none() {
        return;
    }
    for &sound in sounds {
        if inside || state.sounds.kept.contains_key(&sound) {
            refresh_load_known(state, reflection, &names, sound, Look::Moved, inside);
        }
    }
}

/// A load that completed: Changed for IsLoaded and TimeLength, then Loaded(SoundId).
fn loaded_now(state: &mut State, reflection: &Reflection, names: &Names, id: InstanceId) {
    core::fire_computed_changed(state, reflection, id, names.is_loaded);
    core::fire_computed_changed(state, reflection, id, names.time_length);
    if core::has_event_handlers(state, id, names.loaded) {
        let uri = sound_id(state, names, id);
        core::fire_event(state, id, names.loaded, vec![Value::String(uri)]);
    }
}

/// Reads the asset's length of a Sound in the DataModel whose load is still to come, so a Play() or Resume() starts its playhead at
/// the call as a client's audio starts ([`Load::Ready`]): a file read or a download, once an id an engine, outside any state borrow.
/// A Sound loaded, ready or failed, or outside the DataModel, costs a look.
fn resolve(engine: &Engine, id: InstanceId) {
    let uri = {
        let state = engine.state.borrow();
        let Some(names) = state.sounds.names.as_deref() else { return };
        if state.sounds.kept.get(&id).is_some_and(|kept| matches!(kept.load, Load::Loaded(_) | Load::Ready(_) | Load::Failed)) {
            return;
        }
        let Some(Value::String(uri)) = state.dom.at(id).stored(names.sound_id) else { return };
        if uri.as_bytes().is_empty() || state.sounds.lengths.contains_key(uri) || !in_data_model(&state, engine.world().game, id) {
            return;
        }
        uri.clone()
    };
    let _ = length_of(engine, &uri);
}

/// Unloads a loaded (or ready) Sound: IsLoaded false (Changed, when it was loaded), the playhead held where it is (heard as a
/// [`Change::Pause`]).
fn unload(state: &mut State, names: &Names, id: InstanceId, reflection: &Reflection) {
    let now = state.sched.time();
    let sounds = &mut state.sounds;
    let kept = sounds.kept.entry(id).or_default();
    let was = kept.advancing;
    let loaded = matches!(kept.load, Load::Loaded(_));
    if kept.advancing {
        kept.position = read_of(kept, now);
        kept.at = now;
        set_advancing(kept, &mut sounds.advancing_count, false);
    }
    (kept.seeked, kept.regions_due, kept.exact, kept.quiet) = (false, false, false, false);
    kept.load = Load::None;
    kept.window_valid = false;
    let held = kept.position;
    release(sounds, id);
    if playing(state, names, id) {
        state.sounds.writing = true;
        core::raw_set_silent(state, reflection, id, names.time_position, Value::Number(held));
        state.sounds.writing = false;
    }
    if was {
        report(state, id, Change::Pause);
    }
    if loaded {
        core::fire_computed_changed(state, reflection, id, names.is_loaded);
    }
}

/// Starts the playhead (Playing, its length known, in the DataModel) from where it is held, a place before the part played from the
/// part's start (a client's Resume reads it so at once): heard as a [`Change::Play`] after a Play(), else a [`Change::Resume`]. In an
/// edit run no playhead moves: Studio 0.748's edit DataModel loads Sounds and fires the methods' events, but a Playing Sound is
/// silent and its TimePosition holds (no Ended, no DidLoop; S02 kit edit.luau, two hidden Studio sessions, two rounds each).
fn start_advancing(state: &mut State, names: &Names, id: InstanceId) {
    if state.sounds.edit {
        return;
    }
    let play = {
        let now = state.sched.time();
        let Some(length) = state.sounds.kept.get(&id).filter(|kept| !kept.advancing).and_then(|kept| kept.load.length()) else { return };
        let inst = state.dom.at(id);
        let from = if matches!(inst.stored(names.regions_enabled), Some(Value::Bool(true))) { window_of(state, inst, names, length).0 } else { 0.0 };
        let held = match inst.stored(names.time_position) {
            Some(Value::Number(number)) if number.is_finite() => number.max(from),
            _ => from,
        };
        let spd = match inst.stored(names.playback_speed) {
            Some(Value::Number(number)) => *number,
            _ => 1.0,
        };
        let sounds = &mut state.sounds;
        let Some(kept) = sounds.kept.get_mut(&id) else { return };
        (kept.position, kept.at, kept.speed, kept.seeked, kept.exact, kept.fresh) = (held, now, spd, false, false, true);
        set_advancing(kept, &mut sounds.advancing_count, true);
        let play = std::mem::take(&mut kept.pending_play);
        if !kept.listed {
            kept.listed = true;
            sounds.stepped.push(id);
        }
        play
    };
    report(state, id, if play { Change::Play } else { Change::Resume });
}

/// Stops the playhead where it is (a Pause, a Playing write, a Stop): the read it had is what it holds. Whether it was moving.
fn stop_advancing(engine: &Engine, state: &mut State, names: &Names, id: InstanceId) -> bool {
    let held = {
        let now = state.sched.time();
        let sounds = &mut state.sounds;
        let Some(kept) = sounds.kept.get_mut(&id) else { return false };
        kept.pending_play = false;
        kept.seeked = false;
        kept.regions_due = false;
        if !kept.advancing {
            return false;
        }
        kept.position = read_of(kept, now);
        (kept.at, kept.exact) = (now, false);
        set_advancing(kept, &mut sounds.advancing_count, false);
        kept.position
    };
    state.sounds.writing = true;
    core::raw_set_silent(state, &engine.reflection, id, names.time_position, Value::Number(held));
    state.sounds.writing = false;
    true
}

/// TimePosition read: a playing Sound's playhead in whole milliseconds, else the value held.
#[inline]
fn read_time_position(state: &State, names: &Names, id: InstanceId) -> f64 {
    fast_time_position(state, id, names.time_position)
}

/// Moves TimePosition to `to` as a method does: Changed when the read it had differs.
fn move_time_position(engine: &Engine, state: &mut State, names: &Names, id: InstanceId, to: f64) {
    let advancing_before = if state.sounds.advancing_count > 0 {
        state.sounds.kept.get(&id).filter(|kept| kept.advancing).map(|kept| read_of(kept, state.sched.time()))
    } else {
        None
    };
    let hooks = engine.hooks.borrow();
    state.sounds.writing = true;
    if let Some(before) = advancing_before {
        core::raw_set_silent(state, &engine.reflection, id, names.time_position, Value::Number(before));
    }
    core::raw_set(state, &engine.reflection, &hooks, id, names.time_position, Value::Number(to));
    state.sounds.writing = false;
}

/// Sets Playing as a method does (Changed when it changes; the hook leaves it alone).
fn set_playing(engine: &Engine, state: &mut State, names: &Names, id: InstanceId, on: bool) {
    let hooks = engine.hooks.borrow();
    state.sounds.writing = true;
    core::raw_set(state, &engine.reflection, &hooks, id, names.playing, Value::Bool(on));
    state.sounds.writing = false;
}

/// A method's event carrying SoundId: on this side, and on a loopback client's copy in its place among the frame's changes; none for
/// a Sound with no parent (a client's and a server's fire none of Played, Paused, Resumed and Stopped then; one in a parentless
/// tree fires them: tools/parity/probes/sound_outside.luau). Skips cloning SoundId and allocating the argument list when neither a
/// local handler nor loopback replication needs it.
fn fire(engine: &Engine, state: &mut State, names: &Names, id: InstanceId, event: NameId) {
    let replicate = state.loopback_log.is_some();
    let local = core::has_event_handlers(state, id, event);
    if !replicate && !local || state.dom.at(id).parent.is_none() {
        return;
    }
    let args = vec![Value::String(sound_id(state, names, id))];
    if replicate {
        if local {
            crate::loopback::remotes::fire_on_copies(engine, state, id, event, args.clone());
        } else {
            crate::loopback::remotes::fire_on_copies(engine, state, id, event, args);
            return;
        }
    }
    core::fire_event(state, id, event, args);
}

/// Sound:Play().
pub fn play(engine: &Rc<Engine>, id: InstanceId) -> Option<super::WorldEvent> {
    resolve(engine, id);
    let mut state = engine.state.borrow_mut();
    let names = names(&state)?;
    let state = &mut *state;
    refresh_load(state, &engine.reflection, &names, engine.world().game, id, Look::Asked);
    let was = playing(state, &names, id);
    if !was {
        fire(engine, state, &names, id, names.played);
    }
    // (TimePosition moves to the last one written, Changed when that changes it; a place before the playback region plays, and
    // reads, from the region's start: start_advancing. A client's Play() of a Sound at 0 with a region from 2 fires no Changed.)
    let start = state.sounds.kept.get(&id).map_or(0.0, |kept| kept.start);
    move_time_position(engine, state, &names, id, start);
    {
        // (a playing Sound starts again: heard as a Play of the playback it had; one not loaded yet is heard when it loads)
        let sounds = &mut state.sounds;
        let kept = sounds.kept.entry(id).or_default();
        (kept.loops, kept.pending_play) = (0, true);
        set_advancing(kept, &mut sounds.advancing_count, false);
    }
    set_playing(engine, state, &names, id, true);
    start_advancing(state, &names, id);
    Some(super::WorldEvent::SoundPlayed { sound: id, local: false })
}

/// Sound:Pause().
pub fn pause(engine: &Rc<Engine>, id: InstanceId) -> Option<super::WorldEvent> {
    let mut state = engine.state.borrow_mut();
    let names = names(&state)?;
    let state = &mut *state;
    if !playing(state, &names, id) {
        return None;
    }
    fire(engine, state, &names, id, names.paused);
    if stop_advancing(engine, state, &names, id) {
        report(state, id, Change::Pause);
    }
    set_playing(engine, state, &names, id, false);
    Some(super::WorldEvent::SoundStopped { sound: id })
}

/// Sound:Resume().
pub fn resume(engine: &Rc<Engine>, id: InstanceId) -> Option<super::WorldEvent> {
    {
        let state = engine.state.borrow();
        if playing(&state, names(&state)?.as_ref(), id) {
            return None;
        }
    }
    resolve(engine, id);
    let mut state = engine.state.borrow_mut();
    let names = names(&state)?;
    let state = &mut *state;
    refresh_load(state, &engine.reflection, &names, engine.world().game, id, Look::Asked);
    fire(engine, state, &names, id, names.resumed);
    set_playing(engine, state, &names, id, true);
    start_advancing(state, &names, id);
    Some(super::WorldEvent::SoundPlayed { sound: id, local: false })
}

/// Sound:Stop().
pub fn stop(engine: &Rc<Engine>, id: InstanceId) -> Option<super::WorldEvent> {
    let mut state = engine.state.borrow_mut();
    let names = names(&state)?;
    let state = &mut *state;
    if !playing(state, &names, id) {
        return None;
    }
    fire(engine, state, &names, id, names.stopped);
    // (heard where the playhead is, before it holds: a playback held since, or never heard, closes too)
    report(state, id, Change::Stop);
    stop_advancing(engine, state, &names, id);
    set_playing(engine, state, &names, id, false);
    move_time_position(engine, state, &names, id, 0.0);
    kept(state, id).start = 0.0;
    Some(super::WorldEvent::SoundStopped { sound: id })
}

/// A Sound's property changed (a script's write, a loopback client's replicated change, a clone's or a mount's store): a SoundId
/// loads again, Playing starts or holds the playhead, TimePosition moves it and is where Play starts, PlaybackSpeed takes over from
/// the playhead's place.
fn property_changed(engine: &Engine, state: &mut State, names: &Names, id: InstanceId, name: NameId) {
    if state.sounds.writing {
        return;
    }
    if name == names.sound_id {
        // (one heard falls silent until the new asset loads; one held plays the new asset when it starts)
        let heard = state.sounds.kept.get(&id).is_some_and(|kept| kept.advancing);
        refresh_load(state, &engine.reflection, names, engine.world().game, id, Look::NewId);
        if !heard {
            report(state, id, Change::Set);
        }
    } else if name == names.playing {
        if playing(state, names, id) {
            refresh_load(state, &engine.reflection, names, engine.world().game, id, Look::Asked);
            start_advancing(state, names, id);
        } else if stop_advancing(engine, state, names, id) {
            report(state, id, Change::Pause);
        }
    } else if name == names.time_position {
        let to = stored_time_position(state, names.time_position, id);
        let now = state.sched.time();
        let entry = kept(state, id);
        entry.start = to;
        if entry.advancing {
            // (read as written until the next step, which holds a place before the region at its start from now: step_loaded)
            (entry.position, entry.at, entry.seeked, entry.window_valid, entry.fresh) = (to, now, true, false, true);
        }
        report(state, id, Change::Set);
    } else if name == names.playback_speed {
        if let Some(entry) = state.sounds.kept.get_mut(&id) {
            let to = match state.dom.at(id).stored(names.playback_speed) {
                Some(Value::Number(number)) => *number,
                _ => 1.0,
            };
            if entry.advancing {
                let now = state.sched.time();
                entry.position = entry.position_at(now);
                entry.at = now;
            }
            entry.speed = to;
        }
        report(state, id, Change::Set);
    }
}

/// The length of SoundId `uri`, read once an engine: an asset id's from the download cache, `<state dir>/sounds/<id>` (fetched
/// into it as keyframes are, crate::fetches::have: not `--offline` beyond the worker's own cache). None while a live engine
/// downloads it: the Sound loads at a later step.
pub(crate) fn length_of(engine: &Engine, uri: &Str) -> Option<Result<f64, String>> {
    let cache = {
        let mut state = engine.state.borrow_mut();
        if let Some(known) = state.sounds.lengths.get(uri) {
            return Some(known.clone());
        }
        state.sounds.sounds_dir.get_or_insert_with(|| crate::state_dir(&engine.options.repo).join("sounds")).clone()
    };
    let text = String::from_utf8_lossy(uri.as_bytes());
    let mut fetching = false;
    let found = (|| {
        let trimmed = text.trim_start();
        if trimmed.len() >= 11 && trimmed.as_bytes()[..11].eq_ignore_ascii_case(b"rbxasset://") {
            // (a client's character sounds' content, whose lengths a client reads: world/character_sounds.rs)
            return super::character_sounds::length(trimmed).ok_or_else(|| "r-engine has none of Studio's own content files".to_string());
        }
        let asset = crate::content_id::asset(&text).ok_or_else(|| "not an asset id".to_string())?;
        let cached = cache.join(asset.file_stem());
        let stamp = match crate::files::stamp(&cached) {
            Some(stamp) if !stamp.directory && !crate::fetches::live(engine) => stamp,
            _ => {
                let wanted = crate::fetches::Wanted { uri: &text, asset, cached: &cached, cache: &cache, again: false, fresh: false };
                // (read on the thread that downloaded it: sound_length keeps it)
                let prepare = || Some(Box::new(|path: &std::path::Path| drop(crate::sound_length::of_file(path))) as crate::fetches::Prepare);
                if crate::fetches::have(engine, &wanted, prepare)? == crate::fetches::Have::Fetching {
                    fetching = true;
                    return Err(String::new());
                }
                crate::files::stamp(&cached).filter(|stamp| !stamp.directory).ok_or_else(|| format!("{}: not found", cached.display()))?
            }
        };
        crate::sound_length::of_file_stamped(&cached, stamp).map(crate::sound_length::Length::seconds)
    })();
    if fetching {
        return None;
    }
    engine.state.borrow_mut().sounds.lengths.insert(uri.clone(), found.clone());
    Some(found)
}

/// Whether a Sound in the DataModel holds `uri` loaded now ([`Sounds::held`]): an AudioPlayer of it loads at once (services/audio.rs)
pub(crate) fn held_loaded(state: &State, uri: &Str) -> bool {
    state.sounds.held.contains_key(uri)
}

/// The length [`length_of`] read of `uri` before, if it read one
pub(crate) fn known_length(state: &State, uri: &Str) -> Option<f64> {
    state.sounds.lengths.get(uri).and_then(|found| found.as_ref().ok().copied())
}

/// Whether the frame's sound step has anything to look at (no Sound asked of: no step, not even its profiler mark, after the first
/// one's [`sweep`]).
#[inline]
pub(crate) fn due(engine: &Engine) -> bool {
    let state = engine.state.borrow();
    !state.sounds.stepped.is_empty() || !state.sounds.swept
}

/// The first step after the DataModel was made or a loopback client's copies came in ([`joined`]): each Sound in it that is Playing
/// and that nothing asked of (a mount's saved playing one, a join copy of a playing one) plays from its TimePosition from now, as a
/// 0.747 server and client play those from the place's load, before any script (S02 kit P1-P7, two sessions: in the Workspace, a
/// part, SoundService, ReplicatedStorage, a server's ServerStorage; from a saved TimePosition of 10; their natural ends and loops
/// fire Ended and DidLoop). Its length is read now (a file read or a download, once an id an engine). One in a lazily imported model
/// that is not made yet starts when it is first asked of. Nothing in an edit run (no playhead moves) or an engine with no Sound.
#[cold]
#[inline(never)]
fn sweep(engine: &Rc<Engine>) {
    let found: Vec<InstanceId> = {
        let mut state = engine.state.borrow_mut();
        state.sounds.swept = true;
        let Some(names) = state.sounds.names.clone() else { return };
        if state.sounds.edit || state.dom.count_of_class(names.sound) == 0 {
            return;
        }
        let state = &*state;
        let names = &*names;
        let Some(game) = state.collection.game else { return };
        let Some(slots) = state.dom.tracked_slots(names.sound) else { return };
        slots
            .iter()
            .filter_map(|&slot| state.dom.id_at_slot(slot))
            .filter(|&id| !state.sounds.kept.contains_key(&id) && playing(state, names, id) && has_sound_id(state, names, id) && in_data_model(state, game, id))
            .collect()
    };
    for id in found {
        resolve(engine, id);
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        let Some(names) = names(state) else { return };
        if !state.sounds.kept.contains_key(&id) {
            refresh_load(state, &engine.reflection, &names, engine.world().game, id, Look::Asked);
        }
    }
}

/// A loopback client's copies of the server's DataModel came in (loopback/replicate.rs join): the next step looks for Playing ones
/// ([`sweep`]).
pub(crate) fn joined(state: &mut State) {
    state.sounds.swept = false;
    // (the players' characters among them get their Sounds: world/character_sounds.rs)
    super::character_sounds::changed(state);
    // (and the client's own its mood track: world/character_mood.rs)
    super::character_mood::changed(state);
}

/// The TimePosition a copy of the Sound `original` takes (instance.rs's Clone, a loopback server's tree or join copy for its client):
/// a playing Sound's read now, where a 0.747 client's copy plays from once it is in the DataModel and loaded, Playing kept and no
/// Played fired (a clone of a Sound 0.448 s in reads 0.448, one held out of the DataModel 0.5 s first still 0.427, a server's Sound
/// played 0.5 s in ServerStorage and then moved into the Workspace reaches its client at 0.491: S02 kit C5-C7, P4copy, R3, R4,
/// K6; two sessions). None for any other, which copies what it stores. One compare of the class for other instances.
#[inline]
pub(crate) fn copy_read(state: &State, class: ClassId, original: InstanceId) -> Option<(NameId, f64)> {
    let sounds = &state.sounds;
    if class != sounds.sound_class || sounds.advancing_count == 0 {
        return None;
    }
    let kept = sounds.kept.get(&original).filter(|kept| kept.advancing)?;
    Some((sounds.time_position_name, read_of(kept, state.sched.time())))
}

/// instance.rs's Clone made `copy` of the Sound `original`: it stores [`copy_read`]'s TimePosition, if any (out of line: Clone asks
/// [`Sounds::sound_class`] first).
#[inline(never)]
pub(crate) fn copied(state: &mut State, original: InstanceId, copy: InstanceId) {
    if let Some((name, at)) = copy_read(state, state.sounds.sound_class, original) {
        state.dom.at_mut(copy).store(name, Value::Number(at));
    }
}

/// [`copy_read`] put into the values a loopback server sends its client of `original` (loopback/replicate.rs: a tree that comes in,
/// the join's copies), in their name order.
#[inline]
pub(crate) fn put_read(state: &State, class: ClassId, original: InstanceId, props: &mut Vec<(NameId, Value)>) {
    if let Some((name, at)) = copy_read(state, class, original) {
        match props.binary_search_by_key(&name, |(n, _)| *n) {
            Ok(index) => props[index].1 = Value::Number(at),
            Err(index) => props.insert(index, (name, Value::Number(at))),
        }
    }
}

pub(crate) fn has_copy_read(state: &State, class: ClassId, original: InstanceId) -> bool {
    copy_read(state, class, original).is_some()
}

/// Outcome of one Sound's in-state step.
enum StepOut {
    Keep,
    Drop,
    LoadDue(Str),
}

/// The frame's sound step (services/mod.rs: at the frame's start, before PreAnimation): due loads complete, unloaded Sounds that
/// left the DataModel let go, playing ones end or go round. Whether it fired anything (the caller flushes then). Nothing to do
/// costs one look at an empty list.
pub(crate) fn step(engine: &Rc<Engine>) -> bool {
    if !engine.state.borrow().sounds.swept {
        sweep(engine);
    }
    let mut state = engine.state.borrow_mut();
    if state.sounds.stepped.is_empty() {
        return false;
    }
    let Some(names) = names(&state) else { return false };
    let game = engine.world().game;
    let now = state.sched.time();
    let start_structure = state.dom.structure_version;
    let check_tree = state.sounds.checked_structure != start_structure;
    let mut listed = std::mem::take(&mut state.sounds.stepped);
    let mut fired = false;
    let mut write = 0usize;
    for read in 0..listed.len() {
        let id = listed[read];
        let keep = match step_one(&mut state, &engine.reflection, &names, game, now, check_tree, id, &mut fired) {
            StepOut::Keep => true,
            StepOut::Drop => false,
            StepOut::LoadDue(uri) => {
                drop(state);
                let keep = complete_load(engine, &names, &uri, now, id, &mut fired);
                state = engine.state.borrow_mut();
                keep
            }
        };
        if keep {
            listed[write] = id;
            write += 1;
        } else if let Some(kept) = state.sounds.kept.get_mut(&id) {
            kept.listed = false;
        }
    }
    listed.truncate(write);
    if state.dom.structure_version == start_structure {
        state.sounds.checked_structure = start_structure;
    }
    if !state.sounds.stepped.is_empty() {
        listed.append(&mut state.sounds.stepped);
    }
    state.sounds.stepped = listed;
    fired
}

/// One Sound's step under a held state borrow; returns `StepOut::LoadDue` only when asset I/O is needed outside the borrow.
#[allow(clippy::too_many_arguments)]
fn step_one(state: &mut State, reflection: &Reflection, names: &Names, game: InstanceId, now: f64, check_tree: bool, id: InstanceId, fired: &mut bool) -> StepOut {
    let Some(instance) = state.dom.get(id) else { return StepOut::Drop };
    if instance.class != names.sound {
        return StepOut::Drop;
    }
    let version = instance.version;
    let Some(playback) = state.sounds.kept.get_mut(&id) else { return StepOut::Drop };
    let load = playback.load;
    // (an exact read lasts until this step, a start's anchor is fresh until it: wrap_of; one whose load completes here keeps it for
    // complete_load's step)
    playback.exact = false;
    let fresh = matches!(load, Load::Loaded(_)) && std::mem::take(&mut playback.fresh);
    if !check_tree {
        // Steady-state playing fast path: 1 FxHashMap lookup total, zero dom property lookups.
        if let Load::Loaded(_) = load
            && playback.advancing
            && playback.window_valid
            && playback.window_version == version
        {
            let raw_at = playback.position_at(now);
            let at = if raw_at < playback.win_start { playback.win_start } else { raw_at };
            if at < playback.active_end {
                if at != raw_at {
                    (playback.position, playback.at) = (at, now);
                }
                return StepOut::Keep;
            }
            // (a natural wrap here; a playhead that started past the loop's end takes step_loaded's)
            if playback.looped && playback.active_end > playback.loop_start && !(fresh && playback.position >= playback.active_end) {
                let span = playback.active_end - playback.loop_start;
                let wrapped = playback.loop_start + (at - playback.active_end) % span;
                (playback.position, playback.at) = (wrapped, now);
                playback.loops += 1;
                let count = playback.loops;
                if core::has_event_handlers(state, id, names.did_loop) {
                    let args = vec![Value::String(sound_id(state, names, id)), Value::Number(f64::from(count))];
                    core::fire_event(state, id, names.did_loop, args);
                    *fired = true;
                }
                return StepOut::Keep;
            }
        }
        return match load {
            Load::Loaded(length) => step_loaded(state, reflection, names, now, id, version, length, fresh, fired),
            Load::Waiting => StepOut::Keep,
            Load::Due | Load::Ready(_) => StepOut::LoadDue(sound_id(state, names, id)),
            Load::None | Load::Failed => StepOut::Drop,
        };
    }
    let inside = in_data_model(state, game, id);
    match load {
        Load::Loaded(_) if !inside => {
            unload(state, names, id, reflection);
            kept(state, id).load = Load::Waiting;
            *fired = true;
            StepOut::Keep
        }
        Load::Waiting if inside => {
            kept(state, id).load = Load::Due;
            StepOut::LoadDue(sound_id(state, names, id))
        }
        Load::Waiting => StepOut::Keep,
        Load::Ready(_) if !inside => {
            unload(state, names, id, reflection);
            kept(state, id).load = Load::Waiting;
            StepOut::Keep
        }
        Load::Due if !inside => {
            kept(state, id).load = Load::Waiting;
            StepOut::Keep
        }
        Load::Due | Load::Ready(_) => StepOut::LoadDue(sound_id(state, names, id)),
        Load::None | Load::Failed => StepOut::Drop,
        Load::Loaded(length) => step_loaded(state, reflection, names, now, id, version, length, fresh, fired),
    }
}

/// Completes a due asset load outside the state borrow, then runs the playing step if the Sound is already Playing.
fn complete_load(engine: &Rc<Engine>, names: &Names, uri: &Str, now: f64, id: InstanceId, fired: &mut bool) -> bool {
    let reflection = &engine.reflection;
    // (the asset's length: a file read or a download, once an id an engine, outside any state borrow; one on its way keeps the
    // Sound due)
    let Some(found) = length_of(engine, uri) else { return true };
    *fired = true;
    let failure = {
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        match found {
            Ok(length) => {
                let quiet = {
                    let kept = kept(state, id);
                    (kept.load, kept.window_valid) = (Load::Loaded(length), false);
                    std::mem::take(&mut kept.quiet)
                };
                hold(&mut state.sounds, id, uri);
                if !quiet {
                    loaded_now(state, reflection, names, id);
                }
                if !playing(state, names, id) {
                    return false;
                }
                start_advancing(state, names, id);
                let version = state.dom.at(id).version;
                let fresh = state.sounds.kept.get_mut(&id).is_some_and(|kept| std::mem::take(&mut kept.fresh));
                return matches!(step_loaded(state, reflection, names, now, id, version, length, fresh, fired), StepOut::Keep);
            }
            Err(why) => {
                let quiet = {
                    let kept = kept(state, id);
                    (kept.load, kept.window_valid) = (Load::Failed, false);
                    std::mem::take(&mut kept.quiet)
                };
                if !quiet {
                    core::fire_computed_changed(state, reflection, id, names.time_length);
                }
                state.sounds.warned.insert(uri.clone()).then_some(why)
            }
        }
    };
    if let Some(why) = failure {
        engine.output("error", format!("Failed to load sound {uri}: {why}"), None);
    }
    false
}

/// Where a looped playhead at `at`, past its loop's end, goes round to at a step, and whether a read gives that place exactly: the
/// loop's start plus the time past the end, within the loop. One that started past the end (a Play, a Resume or a TimePosition
/// written there: its `fresh` anchor is past it) goes as a 0.747 client's does (S02 kit L1-L13, two sessions): with a LoopRegion, so, read
/// exactly (not in whole milliseconds) until the next step (1.5 into 0.6..0.8: 0.717116, 0.7 plus the frame, in DidLoop and at the
/// next Heartbeat); with none (the part played loops), from the loop's start at the start, the time past the end dropped (6.5 into
/// a 6 s Sound plays from 0, 3.0 into a region 0.5..2.5 from 0.5).
#[inline]
fn wrap_of(kept: &Playback, at: f64, now: f64, fresh: bool) -> (f64, bool) {
    let span = kept.active_end - kept.loop_start;
    if !fresh || kept.position < kept.active_end {
        (kept.loop_start + (at - kept.active_end) % span, false)
    } else if kept.loop_region {
        (kept.loop_start + (at - kept.active_end) % span, true)
    } else {
        (kept.loop_start + ((now - kept.at) * kept.speed) % span, false)
    }
}

/// Steps one loaded Sound: checks cached window/looped state, advances or wraps/ends it.
#[allow(clippy::too_many_arguments)]
fn step_loaded(state: &mut State, reflection: &Reflection, names: &Names, now: f64, id: InstanceId, version: u32, length: f64, fresh: bool, fired: &mut bool) -> StepOut {
    let (win, looped) = {
        let Some(kept) = state.sounds.kept.get(&id) else { return StepOut::Drop };
        if !kept.advancing {
            return StepOut::Drop;
        }
        if !kept.window_valid || kept.window_version != version {
            let inst = state.dom.at(id);
            let win = window_of(state, inst, names, length);
            let looped = matches!(inst.stored(names.looped), Some(Value::Bool(true)));
            (Some(win), looped)
        } else {
            (None, false)
        }
    };
    {
        let Some(kept) = state.sounds.kept.get_mut(&id) else { return StepOut::Drop };
        if let Some((start, end, loop_start, loop_end)) = win {
            kept.win_start = start;
            kept.active_end = if looped { loop_end } else { end };
            kept.loop_start = loop_start;
            kept.looped = looped;
            kept.loop_region = (loop_start, loop_end) != (start, end);
            kept.window_version = version;
            kept.window_valid = true;
        }
        let raw_at = kept.position_at(now);
        // (a playhead before the region plays from its start: from now when the region left it behind, from the write when a script
        // wrote a place before it while the Sound played, as a client's audio goes there at the write)
        let at = if raw_at >= kept.win_start {
            raw_at
        } else if kept.seeked && kept.position < kept.win_start {
            kept.win_start + (now - kept.at) * kept.speed
        } else {
            kept.win_start
        };
        kept.seeked = false;
        let regions = std::mem::take(&mut kept.regions_due);
        if at < kept.active_end {
            if at != raw_at {
                (kept.position, kept.at) = (at, now);
            }
            if regions {
                report(state, id, Change::Set);
            }
            return StepOut::Keep;
        }
        if kept.looped && kept.active_end > kept.loop_start {
            let (wrapped, exact) = wrap_of(kept, at, now, fresh);
            (kept.position, kept.at, kept.exact) = (wrapped, now, exact);
            kept.loops += 1;
            let count = kept.loops;
            if regions {
                report(state, id, Change::Set);
            }
            if core::has_event_handlers(state, id, names.did_loop) {
                let args = vec![Value::String(sound_id(state, names, id)), Value::Number(f64::from(count))];
                core::fire_event(state, id, names.did_loop, args);
                *fired = true;
            }
            return StepOut::Keep;
        }
    }
    // (the natural end, heard where it ends: Playing and TimePosition change without Changed, then Ended)
    report(state, id, Change::End);
    {
        let sounds = &mut state.sounds;
        let kept = sounds.kept.entry(id).or_default();
        (kept.position, kept.at) = (0.0, now);
        set_advancing(kept, &mut sounds.advancing_count, false);
    }
    state.sounds.writing = true;
    core::raw_set_silent(state, reflection, id, names.playing, Value::Bool(false));
    core::raw_set_silent(state, reflection, id, names.time_position, Value::Number(0.0));
    state.sounds.writing = false;
    if core::has_event_handlers(state, id, names.ended) {
        let args = vec![Value::String(sound_id(state, names, id))];
        core::fire_event(state, id, names.ended, args);
        *fired = true;
    }
    StepOut::Drop
}

/// SoundService:PlayLocalSound(sound): a client plays a copy nothing reads (its properties and events stay as they were); the
/// recorder hears it as a local play. (A server refuses it before this runs: lua/sides.rs.)
fn play_local(engine: &Rc<Engine>, args: &Args) {
    if let Some(sound) = args.instance(1) {
        {
            let state = engine.state.borrow();
            if state.sounds.observer.is_some()
                && let Some(names) = state.sounds.names.as_deref()
                && is_sound(&state, names, sound)
                && copyable(&state, names, sound)
            {
                report(&state, sound, Change::Local);
            }
        }
        super::report(engine, super::WorldEvent::SoundPlayed { sound, local: true });
    }
}

/// Whether a copy of a Sound (a local play, PlayOnRemove's) has something to play: a SoundId, and not one that did not load.
fn copyable(state: &State, names: &Names, id: InstanceId) -> bool {
    let Some(Value::String(uri)) = state.dom.at(id).stored(names.sound_id) else { return false };
    !uri.as_bytes().is_empty()
        && state.sounds.kept.get(&id).is_none_or(|kept| kept.load != Load::Failed)
        && !matches!(state.sounds.lengths.get(uri), Some(Err(_)))
}

/// A move that took `id` out of the DataModel (`old` its parent before, `new` after): each Sound with PlayOnRemove set that left
/// with it (it, or one it holds, however it came: a script's write, a clone, a mount, a loopback copy) plays a copy, heard by a
/// recording as [`Change::Removed`], in id order. A move within the DataModel, or outside it, plays none. Only asked with an
/// observer, for a move from a parent of a Sound or of an instance that holds others; a removal from the DataModel with a Sound in the engine looks at the Sounds when there are
/// fewer of them than the removed instance has children, else walks what left once more (the move itself walked it).
#[inline(never)]
fn removed(weak: &Weak<Engine>, state: &mut State, names: &Names, id: InstanceId, old: Option<InstanceId>, new: Option<InstanceId>) {
    let Some(from) = old else { return };
    // (the Sound class is counted from install on)
    let sounds = state.dom.count_of_class(names.sound);
    if sounds == 0 {
        return;
    }
    let Some(engine) = weak.upgrade() else { return };
    let game = engine.world().game;
    let under = |parent: InstanceId| parent == game || in_data_model(state, game, parent);
    if new.is_some_and(under) || !under(from) {
        return;
    }
    let state = &*state;
    let children = state.dom.at(id).children.len();
    let on = |inst: &crate::dom::Instance| inst.class == names.sound && matches!(inst.stored(names.play_on_remove), Some(Value::Bool(true)));
    let mut left = Vec::new();
    if on(state.dom.at(id)) {
        left.push(id);
    }
    if children > sounds {
        if let Some(slots) = state.dom.tracked_slots(names.sound) {
            for &slot in slots {
                let Some(sound) = state.dom.id_at_slot(slot) else { continue };
                if sound != id && on(state.dom.at(sound)) && state.dom.is_descendant_of(sound, id) {
                    left.push(sound);
                }
            }
        }
    } else if children > 0 {
        left.extend(state.dom.descendants_where(id, on));
    }
    if left.len() > 1 {
        crate::sort::ord(&mut left);
    }
    for sound in left {
        if copyable(state, names, sound) {
            report(state, sound, Change::Removed { from });
        }
    }
}

/// A loopback server's Played, Paused or Stopped (`event`) reaching a client's copy (loopback/replicate.rs), before the changes
/// that follow it: what the copy's playback does next is heard as that call's (a start after Played as a Play, a Stopped closes the
/// playback). Only a recorded client asks.
pub(crate) fn replicated_event(engine: &Engine, state: &mut State, copy: InstanceId, event: NameId) {
    if state.sounds.observer.is_none() {
        return;
    }
    let Some(names) = names(state) else { return };
    if !is_sound(state, &names, copy) {
        return;
    }
    if event == names.played {
        // (a copy nothing asked of yet is looked at now, as the Playing write that follows looks at it)
        if !state.sounds.kept.contains_key(&copy) {
            refresh_load(state, &engine.reflection, &names, engine.world().game, copy, Look::Asked);
        }
        kept(state, copy).pending_play = true;
    } else if event == names.paused {
        if let Some(kept) = state.sounds.kept.get_mut(&copy) {
            kept.pending_play = false;
        }
    } else if event == names.stopped {
        if let Some(kept) = state.sounds.kept.get_mut(&copy) {
            kept.pending_play = false;
        }
        report(state, copy, Change::Stop);
    }
}

pub(super) fn install(engine: &Rc<Engine>) {
    let reflection = engine.reflection.clone();
    let Some(names) = Names::new(&reflection).map(Rc::new) else { return };
    {
        let mut state = engine.state.borrow_mut();
        state.sounds.playing_name = names.playing;
        state.sounds.time_position_name = names.time_position;
        state.sounds.playback_speed_name = names.playback_speed;
        state.sounds.sound_class = names.sound;
        state.sounds.names = Some(names.clone());
        state.sounds.edit = engine.options.edit_mode();
        // (the Sound class counted from here on, while the arena is small: a tree's move and the first step ask how many there are
        // and where, tree_moved and sweep; an engine that makes no Sound pays a bit test per instance made, as for any class)
        state.dom.count_of_class(names.sound);
    }
    let sound = names.sound;
    let mut behaviors = engine.behaviors.borrow_mut();
    // (each reports the transport change it made to the world's observers, a recorder: engine::world's SoundPlayed and SoundStopped)
    type Call = fn(&Rc<Engine>, InstanceId) -> Option<super::WorldEvent>;
    for (member, call) in [("Play", play as Call), ("Pause", pause), ("Resume", resume), ("Stop", stop)] {
        if let Some(member) = reflection.name_id(member) {
            behaviors.add_method(sound, member, method(move |_, engine, id, _| {
                if let Some(event) = call(engine, id) {
                    super::report(engine, event);
                }
                Ok(none())
            }));
        }
    }
    if let (Some(service), Some(member)) = (reflection.class_id("SoundService"), reflection.name_id("PlayLocalSound")) {
        behaviors.add_method(service, member, method(|_, engine, _, args| {
            // (nil itself: "SoundService:PlayLocalSound expects a Sound object.", measured, a 0.747 playing client:
            // tools/parity/probes/argument_checks_emulated.luau)
            if args.len() >= 2 && args.get(1).is_nil() {
                return crate::lua::raise("SoundService:PlayLocalSound expects a Sound object.");
            }
            play_local(engine, args);
            Ok(none())
        }));
    }
    let n = names.clone();
    let time_position_getter = getter(move |_, engine, id| Ok(LuaValue::Number(read_time_position(&engine.state.borrow(), &n, id))));
    let time_position_weak = Rc::downgrade(&time_position_getter);
    behaviors.add_getter(sound, names.time_position, time_position_getter);

    let n = names.clone();
    let is_loaded_getter = getter(move |_, engine, id| {
        let loaded = matches!(state_of(engine, &n, id), Some(Load::Loaded(_)));
        Ok(LuaValue::Boolean(loaded))
    });
    let is_loaded_weak = Rc::downgrade(&is_loaded_getter);
    behaviors.add_getter(sound, names.is_loaded, is_loaded_getter);

    let n = names.clone();
    let time_length_getter = getter(move |_, engine, id| {
        let length = match state_of(engine, &n, id) {
            Some(Load::Loaded(length)) => length,
            _ => 0.0,
        };
        Ok(LuaValue::Number(length))
    });
    let time_length_weak = Rc::downgrade(&time_length_getter);
    behaviors.add_getter(sound, names.time_length, time_length_getter);

    // PlaybackLoudness: 0 at rest, as a client reads it; a loaded Sound that plays has a loudness r-engine does not work out
    if let Some(member) = reflection.name_id("PlaybackLoudness") {
        behaviors.add_getter(sound, member, getter(move |lua, engine, id| {
            if engine.state.borrow().sounds.kept.get(&id).is_some_and(|kept| kept.advancing) {
                engine.missing(lua, "Sound", "PlaybackLoudness")?;
            }
            Ok(LuaValue::Number(0.0))
        }));
    }
    let mut is_playing_weak = None;
    let mut is_playing_lower_weak = None;
    let mut is_paused_weak = None;
    for (member, on) in [("IsPlaying", true), ("isPlaying", true), ("IsPaused", false)] {
        let Some(member_id) = reflection.name_id(member) else { continue };
        let n = names.clone();
        let g = getter(move |_, engine, id| Ok(LuaValue::Boolean(playing(&engine.state.borrow(), &n, id) == on)));
        let w = Rc::downgrade(&g);
        match member {
            "IsPlaying" => is_playing_weak = Some((member_id, w)),
            "isPlaying" => is_playing_lower_weak = Some((member_id, w)),
            "IsPaused" => is_paused_weak = Some((member_id, w)),
            _ => {}
        }
        behaviors.add_getter(sound, member_id, g);
    }
    engine.state.borrow_mut().sounds.getters = Some(DefaultGetters {
        time_position: time_position_weak,
        is_loaded: is_loaded_weak,
        time_length: time_length_weak,
        is_playing: is_playing_weak,
        is_playing_lower: is_playing_lower_weak,
        is_paused: is_paused_weak,
    });

    // (TimePosition and PlaybackSpeed have no setter: a script's write takes the plain write path, fast or slow, and
    // script_write stores and prices it there, once)
    drop(behaviors);

    let mut hooks = engine.hooks.borrow_mut();
    let watched = [
        names.sound_id, names.playing, names.time_position, names.playback_speed,
        names.volume, names.looped, names.regions_enabled, names.playback_region, names.loop_region, names.sound_group,
    ];
    let (n, weak) = (names.clone(), Rc::downgrade(engine));
    // A moving BasePart cannot be a Sound.
    hooks.add_non_motion_hook(&watched, Box::new(move |state, id, name| {
        let inst = state.dom.at(id);
        if inst.class != sound || state.sounds.writing {
            return;
        }
        if name == n.volume {
            // Volume cannot change playback/loop regions or Looped: carry the cached window across the
            // single version bump this write made so per-frame fades stay on step_one's fast path.
            if state.sounds.advancing_count > 0 {
                let version = inst.version;
                if let Some(kept) = state.sounds.kept.get_mut(&id)
                    && kept.window_valid
                    && kept.window_version.wrapping_add(1) == version
                {
                    kept.window_version = version;
                }
            }
            if state.sounds.observer.is_some() {
                report(state, id, Change::Set);
            }
            return;
        }
        if name == n.sound_id || name == n.playing || name == n.time_position || name == n.playback_speed {
            if let Some(engine) = weak.upgrade() {
                property_changed(&engine, state, &n, id, name);
            }
        } else {
            if name == n.sound_group && state.sounds.advancing_count > 0 {
                let version = inst.version;
                if let Some(kept) = state.sounds.kept.get_mut(&id)
                    && kept.window_valid
                    && kept.window_version.wrapping_add(1) == version
                {
                    kept.window_version = version;
                }
            }
            if state.sounds.observer.is_some() {
                let region = name == n.regions_enabled || name == n.playback_region || name == n.loop_region;
                if region && let Some(kept) = state.sounds.kept.get_mut(&id).filter(|kept| kept.advancing) {
                    // (a playing Sound takes a region at the next step, as a client's audio does a frame after the write: heard there)
                    (kept.regions_due, kept.window_valid) = (true, false);
                } else if region || name == n.looped || name == n.sound_group {
                    report(state, id, Change::Set);
                }
            }
        }
    }));
    let (n, weak) = (names.clone(), Rc::downgrade(engine));
    hooks.hierarchy_changed.push(Box::new(move |state, id, old, new| {
        let inst = state.dom.at(id);
        let is_this_sound = inst.class == sound;
        // (PlayOnRemove's copies, for a recording only, of a move from a parent of a Sound or of what holds anything)
        if state.sounds.observer.is_some()
            && old.is_some()
            && (is_this_sound || !inst.children.is_empty())
        {
            removed(&weak, state, &n, id, old, new);
        }
        if is_this_sound {
            // (a destroyed Sound's playback closes where its playhead is, before it unloads)
            if state.sounds.observer.is_some() && state.dom.at(id).has(crate::dom::flags::DESTROYED) {
                report(state, id, Change::Stop);
            }
            let Some(engine) = weak.upgrade() else { return };
            refresh_load(state, &engine.reflection, &n, engine.world().game, id, Look::Moved);
            if !state.sounds.stepped.is_empty() {
                let bump = u64::from(old.is_some()) + u64::from(new.is_some());
                if state.sounds.checked_structure.wrapping_add(bump) == state.dom.structure_version {
                    let same_side = state.dom.at(id).children.is_empty() || {
                        let game = engine.world().game;
                        let under = |p: Option<InstanceId>| p.is_some_and(|p| p == game || in_data_model(state, game, p));
                        under(old) == under(new)
                    };
                    if same_side {
                        state.sounds.checked_structure = state.dom.structure_version;
                    }
                }
            }
            return;
        }
        if !state.sounds.stepped.is_empty() {
            let bump = u64::from(old.is_some()) + u64::from(new.is_some());
            if state.sounds.checked_structure.wrapping_add(bump) == state.dom.structure_version {
                let same_side = state.dom.at(id).children.is_empty()
                    || weak.upgrade().is_some_and(|engine| {
                        let game = engine.world().game;
                        let under = |p: Option<InstanceId>| p.is_some_and(|p| p == game || in_data_model(state, game, p));
                        under(old) == under(new)
                    });
                if same_side {
                    state.sounds.checked_structure = state.dom.structure_version;
                }
            }
        }
    }));
    hooks.instance_freed.push(Box::new(|state, id| {
        if state.sounds.kept.is_empty() {
            return;
        }
        if state.sounds.observer.is_some() && state.sounds.kept.contains_key(&id) {
            // (a Sound freed before a step unloaded it: its playback closes where it is)
            report(state, id, Change::Stop);
        }
        if let Some(removed) = state.sounds.kept.remove(&id) {
            if removed.advancing {
                state.sounds.advancing_count = state.sounds.advancing_count.saturating_sub(1);
            }
            if matches!(removed.load, Load::Loaded(_)) {
                release(&mut state.sounds, id);
            }
            if removed.listed {
                state.sounds.stepped.retain(|&listed| listed != id);
            }
        }
    }));
    drop(hooks);
    // (the audio graph's AudioPlayers share these Sounds' asset lengths and loads: services/audio.rs)
    crate::services::audio::install(engine);
}

/// A Sound's load as a read finds it: one nothing asked of before is looked at now: in the DataModel, it has been loaded since before
/// any script could listen (its length read now; a 0.747 server's Sounds in the place read IsLoaded true from its first script on, a
/// client's from its first job: S02 kit P1-P8), else it loads when it comes in.
fn state_of(engine: &Rc<Engine>, names: &Names, id: InstanceId) -> Option<Load> {
    if !engine.state.borrow().sounds.kept.contains_key(&id) {
        resolve(engine, id);
    }
    let mut state = engine.state.borrow_mut();
    let state = &mut *state;
    if !state.sounds.kept.contains_key(&id) {
        refresh_load(state, &engine.reflection, names, engine.world().game, id, Look::Asked);
    }
    state.sounds.kept.get(&id).map(|kept| kept.load)
}

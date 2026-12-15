//! A playing client's mood track: the Animation in its own character's `Animate.mood`, which one of the core scripts a client runs
//! (r-engine runs none of them) plays beside the tracks Animate plays. The default one poses the face. Measured in Roblox
//! 0.749.0.7491426 and, for the changes, 0.747.0.7471481, headless clients running their core scripts and their server
//! (Workspace.SignalBehavior Deferred, exact 1/60 s frames, standard R15 characters loaded without the appearance, a probe reading
//! every track's events; each case in sessions of its own, taken twice and alike; probes loopback/character_mood.luau,
//! character_mood_changes.luau):
//!
//! - **Whose.** The client's own character, and no other: not another player's, not a model that is no player's Character. No server
//!   plays one. A client's track on its own character replicates as a script's does: the server and the other clients list a copy
//!   of it, its Priority Core.
//! - **What it needs.** A Humanoid when the character comes (one that comes later plays none); a FaceControls (by class, any name)
//!   in the child named Head, of any class; an instance of any class named Animate, a running script or not, holding one named mood;
//!   the first Animation among mood's own children, with an id; the Humanoid's Animator. Whatever of these but the Humanoid comes
//!   later plays it then. So an R6 character has none.
//! - **MoodsEnabled.** A child of that name in the character's Animate, of any class and value, at its coming or later: from then on
//!   the client loads no mood, for this character or any later one, though the child goes again. A track that plays goes on.
//! - **The track.** LoadAnimation, its Priority written Core whatever the asset's (an Action asset's reads Core), Play() without
//!   arguments 0.1 s after the character came (the sixth frame, where task.delay resumes): speed 1, weight 1, a fade of 0.1 s,
//!   Looped the asset's. It comes after Animate's first track in GetPlayingAnimationTracks, which Animate plays as it starts.
//! - **Changes.** A change of the Animation's id or Name, another Animation put in mood (which becomes the one played), a FaceControls,
//!   Head, Animate or mood that comes anew: the track is stopped and destroyed and a new one played 0.1 s later; another Animator:
//!   a new one played on it, the last one's left as it is. An emptied id: only the stop. The Animation taken out of mood: the same
//!   Animation played anew. Each such change has a Play of its own, on the track there is when its 0.1 s are over (an Animation
//!   replaced in one go fires AnimationPlayed twice for the new one). mood or the Head taken out: stopped and destroyed. The
//!   FaceControls or Animate taken out, mood renamed, another child put in it, its Value: nothing. Animate destroyed by a client's
//!   script ends the track; by the server, its Animation plays anew.
//! - **Life.** Dead, moved out of the Workspace and back: the track stays (Animate, which starts over there, stops and destroys every
//!   track, this one too, and it does not come back). Another Character, or none: stopped and destroyed, after CharacterAdded's and
//!   CharacterRemoving's handlers. A script that stops or destroys it, or a clip that ends: it stays so until one of the changes.
//!
//! Not followed: several of what it needs coming in one frame each have a Play of their own in Roblox where they come as separate
//! changes (here one); what changes in a frame's render step is seen at the next frame's start; Stopped's handlers for a client
//! script's change run at the next frame's first flush, in Roblox in the change's own.
//!
//! Cost: nothing on a server or for a client without a character. With one, two looks a frame of two compares each, and a look at
//! five child lists when anything in the DataModel came or went.

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    ClassId, Engine, InstanceId, NameId, State, animation,
    dom::flags::DESTROYED,
    scheduler::{JobTarget, Muted, TimerKind},
    value::Value,
};

#[cfg(test)]
#[path = "character_mood_tests.rs"]
mod tests;

#[cfg(test)]
thread_local! {
    /// The looks this thread's engines made (the tests' count)
    static LOOKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// How long after the load the track plays, in seconds (measured)
const DELAY: f64 = 0.1;

/// The asset of a default R15 character's mood (lua/rigs.luau). A client reads its track's Length as 0 and Looped false, as a track
/// without its clip reads here: what is lost without the file is the face it poses.
const DEFAULT: u64 = 14366558676;

/// Whether asset `id` is the default mood's, which a run that cannot load it plays without a warning (animation/source.rs)
pub(crate) fn is_default(id: u64) -> bool {
    id == DEFAULT
}

/// A client's mood track (State.mood; none until its own character changes, so none on a server)
#[derive(Default)]
pub(crate) struct Mood {
    /// A MoodsEnabled was in the character's Animate: no track is loaded any more
    off: bool,
    /// The player's Character changed since the last look
    dirty: bool,
    /// A look's job is queued
    queued: bool,
    bound: Option<Bound>,
    /// The track loaded last and not ended yet (pinned)
    track: Option<InstanceId>,
    /// `dom.structure_version` at the last look
    structure: u64,
    names: Option<Names>,
}

/// The own character and what the track needs of it, as the last look found them
struct Bound {
    character: InstanceId,
    humanoid: InstanceId,
    head: Option<InstanceId>,
    face: Option<InstanceId>,
    animate: Option<InstanceId>,
    /// Animate is in the character (one taken out is watched on, its mood's changes count)
    animate_in: bool,
    mood: Option<InstanceId>,
    animator: Option<InstanceId>,
    /// Everything was there once: changes of the mood's Animations count from then on
    ready: bool,
    /// mood's Animations
    animations: Vec<InstanceId>,
    /// The one played (pinned: it plays on when it is taken out), and its version
    animation: Option<InstanceId>,
    version: u32,
    /// The child_version of the character, the Head, Animate, mood and the Humanoid
    children: [u32; 5],
}

/// What a look reads, interned once
#[derive(Clone, Copy)]
struct Names {
    character: NameId,
    humanoid: ClassId,
    face_controls: ClassId,
    animation: ClassId,
    animator: ClassId,
}

impl Names {
    fn of(engine: &Engine) -> Option<Names> {
        let r = &engine.reflection;
        Some(Names {
            character: r.name_id("Character")?,
            humanoid: r.class_id("Humanoid")?,
            face_controls: r.class_id("FaceControls")?,
            animation: r.class_id("Animation")?,
            animator: r.class_id("Animator")?,
        })
    }
}

/// The client's own player's Character changed (services/players.rs set_character), or a loopback client's copies came in
/// (world/sound.rs joined): the next frame's start looks.
#[inline]
pub(crate) fn changed(state: &mut State) {
    state.mood.get_or_insert_with(Box::default).dirty = true;
}

/// A client's network step (services/players.rs network_step, after a loopback run's receive point): the own character's change is
/// looked at in deferred work, after the handlers of what came in; what else changed, now. Nothing changed: two compares.
pub(crate) fn network_step(lua: &Lua, engine: &Rc<Engine>) -> LuaResult<()> {
    {
        let state = engine.state.borrow();
        let Some(mood) = state.mood.as_deref() else { return Ok(()) };
        // (an edit run runs no player's scripts)
        if mood.queued || engine.options.edit_mode() {
            return Ok(());
        }
        if !mood.dirty {
            drop(state);
            let received = engine.loopback.borrow().is_some();
            look_if_changed(lua, engine, received);
            return Ok(());
        }
    }
    let weak = Rc::downgrade(engine);
    let job = lua.create_function(move |lua, ()| {
        if let Some(engine) = weak.upgrade() {
            take_character(lua, &engine);
        }
        Ok(())
    })?;
    let thread = lua.create_thread(job)?;
    let mut state = engine.state.borrow_mut();
    if let Some(mood) = state.mood.as_deref_mut() {
        mood.queued = true;
    }
    state.sched.defer(JobTarget::Thread(thread), Vec::new());
    Ok(())
}

/// A client's frame end (scheduler.rs heartbeat_handlers): what its scripts changed in the frame. Nothing changed: two compares.
#[inline]
pub(crate) fn frame_end(lua: &Lua, engine: &Rc<Engine>) {
    if engine.state.borrow().mood.as_deref().is_some_and(|mood| !mood.dirty && !mood.queued) {
        look_if_changed(lua, engine, false);
    }
}

/// Looks when the DataModel's tree or the played Animation changed since the last look, and something of the character did.
/// `received`: what changed is the server's (a loopback client's receive point).
fn look_if_changed(lua: &Lua, engine: &Rc<Engine>, received: bool) {
    {
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        let Some(mood) = state.mood.as_deref_mut() else { return };
        let Some(bound) = &mood.bound else { return };
        let written = bound.animation.is_some_and(|id| state.dom.get(id).is_some_and(|instance| instance.version != bound.version));
        if !written {
            if mood.structure == state.dom.structure_version {
                return;
            }
            mood.structure = state.dom.structure_version;
            if bound.children == child_versions(&state.dom, bound) {
                return;
            }
        }
    }
    look(lua, engine, received);
}

fn child_versions(dom: &crate::dom::Dom, bound: &Bound) -> [u32; 5] {
    [Some(bound.character), bound.head, bound.animate, bound.mood, Some(bound.humanoid)]
        .map(|id| id.and_then(|id| dom.get(id)).map_or(u32::MAX, |instance| instance.child_version))
}

/// The own character as it is now (a deferred job of [`network_step`]'s): the last one's track ends, and the new one's is loaded when
/// it has all it needs, the engine's own work no script pays for.
fn take_character(lua: &Lua, engine: &Rc<Engine>) {
    let (old, character) = {
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        let player = crate::scripts::world_of(state).1;
        let Some(mood) = state.mood.as_deref_mut() else { return };
        mood.queued = false;
        mood.dirty = false;
        if mood.names.is_none() {
            mood.names = Names::of(engine);
        }
        let Some(names) = mood.names else { return };
        let character = player.and_then(|player| state.dom.get(player)).and_then(|player| match player.stored(names.character) {
            Some(Value::Instance(character)) if state.dom.get(*character).is_some() => Some(*character),
            _ => None,
        });
        if mood.bound.as_ref().map(|bound| bound.character) == character {
            (None, None)
        } else {
            // (the Humanoid it comes with: one that comes later counts for nothing)
            let humanoid = character.and_then(|character| state.dom.find_child_of_class(character, names.humanoid));
            let new = character.zip(humanoid).map(|(character, humanoid)| Bound {
                character,
                humanoid,
                head: None,
                face: None,
                animate: None,
                animate_in: false,
                mood: None,
                animator: None,
                ready: false,
                animations: Vec::new(),
                animation: None,
                version: 0,
                children: [u32::MAX; 5],
            });
            (Some(std::mem::replace(&mut mood.bound, new)), character)
        }
    };
    let Some(old) = old else {
        // (the same character: a join's copies, say)
        look(lua, engine, false);
        return;
    };
    let muted = Muted::raise(&engine.state.borrow().sched.muted);
    end(lua, engine);
    drop(muted);
    if let Some(animation) = old.and_then(|bound| bound.animation) {
        engine.state.borrow_mut().dom.unpin(animation);
    }
    if character.is_some() {
        look(lua, engine, false);
    }
}

/// What a look found to do, in order
enum Act {
    /// The track stopped and destroyed
    End,
    /// The same, and the Animation's track loaded and due to play
    Load,
    /// Loaded on an Animator that came anew: the track of the one before is let go as it is
    Anew,
}

/// Compares the own character with what the last look found, and does what the changes ask for (module documentation, "Changes").
fn look(lua: &Lua, engine: &Rc<Engine>, received: bool) {
    #[cfg(test)]
    LOOKS.with(|looks| looks.set(looks.get() + 1));
    let mut acts: Vec<Act> = Vec::new();
    {
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        let Some(mood) = state.mood.as_deref_mut() else { return };
        let Some(names) = mood.names else { return };
        let dom = &mut state.dom;
        mood.structure = dom.structure_version;
        let Some(bound) = &mut mood.bound else { return };
        if dom.get(bound.character).is_none() {
            return;
        }
        let holds = |dom: &crate::dom::Dom, parent: Option<InstanceId>, id: Option<InstanceId>| {
            id.filter(|&id| parent.is_some() && dom.get(id).is_some_and(|instance| instance.parent == parent))
        };
        let mut came = false;
        // (each is kept while it stays where it was, whatever its name is now)
        let head = holds(dom, Some(bound.character), bound.head);
        if bound.head.is_some() && head.is_none() {
            acts.push(Act::End);
            bound.ready = false;
        }
        bound.head = head.or_else(|| dom.find_child(bound.character, b"Head").inspect(|_| came = true));
        bound.face = holds(dom, bound.head, bound.face)
            .or_else(|| bound.head.and_then(|head| dom.find_child_of_class(head, names.face_controls)).inspect(|_| came = true));
        let inside = holds(dom, Some(bound.character), bound.animate);
        // (mood leaves the Animate it was in, which may itself have left the character)
        let held = holds(dom, bound.animate, bound.mood);
        let mut animations = held.map(|id| animations_of(dom, &names, id));
        if let Some(lost) = bound.mood.filter(|_| held.is_none()) {
            let destroyed = inside.is_none() && dom.get(lost).is_none_or(|instance| instance.children.is_empty());
            acts.push(if received && destroyed && bound.ready { Act::Load } else { Act::End });
            bound.mood = None;
            bound.ready = false;
            bound.animations.clear();
        }
        let inside = inside.or_else(|| dom.find_child(bound.character, b"Animate"));
        if inside.is_some() && inside != bound.animate {
            (bound.animate, bound.mood, animations) = (inside, None, None);
            bound.animate_in = false;
        }
        came |= inside.is_some() && !bound.animate_in;
        bound.animate_in = inside.is_some();
        if let Some(animate) = inside {
            mood.off |= dom.find_child(animate, b"MoodsEnabled").is_some();
            if bound.mood.is_none()
                && let Some(found) = dom.find_child(animate, b"mood")
            {
                let list = animations_of(dom, &names, found);
                play_next(dom, bound, list.first().copied());
                (bound.mood, bound.animations) = (Some(found), list);
                came = true;
            }
        }
        let animator = holds(dom, Some(bound.humanoid), bound.animator).or_else(|| dom.get(bound.humanoid).and_then(|_| dom.find_child_of_class(bound.humanoid, names.animator)));
        let anew = animator.is_some() && animator != bound.animator;
        bound.animator = animator;
        // (what happened to the Animations it watches: one taken out, then those put in)
        if let Some(list) = animations {
            if bound.ready && bound.animation.is_some_and(|id| bound.animations.contains(&id) && !list.contains(&id)) {
                acts.push(Act::Load);
            }
            let watched = std::mem::replace(&mut bound.animations, list);
            for index in 0..bound.animations.len() {
                let added = bound.animations[index];
                if !watched.contains(&added) {
                    play_next(dom, bound, Some(added));
                    if bound.ready {
                        acts.push(Act::Load);
                    }
                }
            }
        }
        if came && bound.animate_in && bound.head.and(bound.face).and(bound.mood).is_some() {
            bound.ready = true;
            acts.push(Act::Load);
        } else if anew && bound.ready {
            acts.push(Act::Anew);
        }
        if let Some(instance) = bound.animation.and_then(|id| dom.get(id))
            && instance.version != bound.version
        {
            bound.version = instance.version;
            if bound.ready && acts.is_empty() {
                acts.push(Act::Load);
            }
        }
        bound.children = child_versions(dom, bound);
    }
    if acts.is_empty() {
        return;
    }
    let muted = Muted::raise(&engine.state.borrow().sched.muted);
    for act in acts {
        match act {
            Act::End => end(lua, engine),
            Act::Load => load(lua, engine, true),
            Act::Anew => load(lua, engine, false),
        }
    }
    drop(muted);
}

/// The Animations among the children of `mood`
fn animations_of(dom: &crate::dom::Dom, names: &Names, mood: InstanceId) -> Vec<InstanceId> {
    dom.at(mood).children.iter().copied().filter(|&child| dom.at(child).class == names.animation).collect()
}

/// Makes `animation` the one played, kept alive while it is.
fn play_next(dom: &mut crate::dom::Dom, bound: &mut Bound, animation: Option<InstanceId>) {
    if let Some(id) = animation {
        dom.pin(id);
        bound.version = dom.at(id).version;
    }
    if let Some(id) = std::mem::replace(&mut bound.animation, animation) {
        dom.unpin(id);
    }
}

/// Stops and destroys the track.
fn end(lua: &Lua, engine: &Rc<Engine>) {
    let track = engine.state.borrow_mut().mood.as_deref_mut().and_then(|mood| mood.track.take());
    let Some(track) = track else { return };
    if alive(&engine.state.borrow(), track) {
        animation::stop_engine_track(engine, track);
        let _ = crate::lua::instance::destroy(lua, engine, track);
    }
    engine.state.borrow_mut().dom.unpin(track);
}

fn alive(state: &State, track: InstanceId) -> bool {
    state.dom.get(track).is_some_and(|instance| !instance.has(DESTROYED))
}

/// Ends the track (or lets it go: `ends` false) and loads the Animation's, due to play in [`DELAY`]. After a MoodsEnabled, nothing.
fn load(lua: &Lua, engine: &Rc<Engine>, ends: bool) {
    let parts = {
        let state = engine.state.borrow();
        let Some(mood) = state.mood.as_deref() else { return };
        if mood.off {
            return;
        }
        mood.bound.as_ref().and_then(|bound| bound.animator.zip(bound.animation))
    };
    if ends {
        end(lua, engine);
    } else {
        let track = engine.state.borrow_mut().mood.as_deref_mut().and_then(|mood| mood.track.take());
        if let Some(track) = track {
            animation::let_go_engine_track(engine, track);
            engine.state.borrow_mut().dom.unpin(track);
        }
    }
    let Some((animator, animation)) = parts else { return };
    let Some(track) = animation::load_engine_track(engine, animator, animation) else { return };
    {
        let mut state = engine.state.borrow_mut();
        state.dom.pin(track);
        if let Some(mood) = state.mood.as_deref_mut() {
            mood.track = Some(track);
        }
    }
    let weak = Rc::downgrade(engine);
    let job = lua.create_function(move |_, ()| {
        if let Some(engine) = weak.upgrade() {
            let muted = Muted::raise(&engine.state.borrow().sched.muted);
            // (the track there is now, which a change since may have put there)
            let track = engine.state.borrow().mood.as_deref().and_then(|mood| mood.track);
            if let Some(track) = track.filter(|&track| alive(&engine.state.borrow(), track)) {
                animation::play_engine_track(&engine, track);
            }
            drop(muted);
        }
        Ok(())
    });
    if let Ok(thread) = job.and_then(|job| lua.create_thread(job)) {
        engine.state.borrow_mut().sched.schedule_task(TimerKind::Delay, DELAY, thread, Vec::new());
    }
}

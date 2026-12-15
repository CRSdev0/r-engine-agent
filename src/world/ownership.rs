//! Network authority for physics-enabled loopback sessions. Each sender names the assembly
//! root in its own DataModel. An ownership change invalidates in-flight motion from the previous grant.
//!
//! A side starts simulating a body at once and stops at the end of its frame (Studio 0.749,
//! loopback-ownership/auto-reassign-timing and awake-count-owners, 2 takes each): the server steps a body it gives to a
//! player in that frame and grants it at the frame's end ([`end_frame`]), in that frame's messages, and a client steps a
//! body the server takes back through the frame the revocation reaches it. Taking a body applies at once on both sides.
//! SetNetworkOwnershipAuto keeps the body's owner until the frame's end, where automatic ownership takes over.
//!
//! Automatic ownership gives each player its character, and any other free assembly to the player whose character is
//! nearest, within a radius that grows while the player stays ([`AUTO_RADIUS`]). A server script's write of such a body's
//! motion takes it back for three seconds ([`SERVER_WRITE_HOLD`]). R_ENGINE_AUTO_OWNER_DISTANCE=0 keeps every such body the
//! server's.
//!
//! A new owner goes on from its own view of the body, and a former one keeps its own last state until the new owner's
//! poses reach it (Studio 0.749 loopback-ownership/remote-view-lag, 6 takes): a grant carries no motion, and a client
//! takes neither the server's stepped pose nor its velocity writes for a body it simulates ([`keeps_own_motion`]). A body
//! handed over at rest in the client's view stays at rest there. Only a CFrame the server writes (a teleport) reaches the
//! owner, with a fresh grant that carries it.
//!
//! With `--receive-buffer` (off by default) each side shows a body the other side owns late, as Studio 0.749's
//! interpolation buffer does (loopback-ownership/remote-view-lag): a client about 9 frames behind the server, the server
//! about 14 behind the owning client. A side that gives a body away keeps its own last state for a while, and one that
//! takes a body over jumps to the newest motion that had reached it ([`show_buffered`]).
use std::collections::VecDeque;

use glam::{Affine3A, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{frame, gravity, joints};
use crate::{
    Engine, InstanceId, NameId, State,
    loopback::{Bridge, Side, bridge::Msg},
    value::Value,
};

/// `--receive-buffer` (Studio 0.749, loopback-ownership/remote-view-lag, 6 takes): frames a side waits before it shows the
/// other side's motion of a body that has arrived (r-engine's own transit is a frame or less each way)
const CLIENT_DELAY: u64 = 9;
const SERVER_DELAY: u64 = 13;
/// A client shows another player's body about as late as the server does: the server relays it as it shows it
const RELAYED_DELAY: u64 = 3;
/// Frames old the motion is that a side jumps to when it takes a body over: the newest that had reached it then (Studio's
/// transit: a new owner goes on about level with the server's view, D 0.5, and a server that takes a body back about 6
/// frames behind the client)
const CLIENT_TRANSIT: u64 = 4;
const SERVER_TRANSIT: u64 = 5;
/// Frames a side keeps showing its own last state of a body it gave away (Studio: a client 12 frames, the server 15-18)
const CLIENT_HOLD: u64 = 11;
const SERVER_HOLD: u64 = 17;
/// Automatic ownership by distance (Studio 0.749, loopback-ownership/auto-owner-distance): the server gives a free assembly
/// to the player whose character root is nearest while it lies within that player's simulation radius, and takes it back
/// once it does not. The radius grows while the player stays, AUTO_GROWTH studs a frame (about 4.3 a second) up to
/// AUTO_RADIUS_MAX: Studio's takes cross 18, 22 and 26 studs at PH9, 70 and 129, and a session's first take starts it at
/// 12 to 17 studs (later takes about 20 studs further on each).
const AUTO_RADIUS: f32 = 15.0;
const AUTO_GROWTH: f32 = 0.0712;
const AUTO_RADIUS_MAX: f32 = 1000.0;
/// Frames a new assembly waits, from the frame the server's scene first lists it (the one after it was made), before a
/// player can get it at that frame's end (Studio: parts made at PH50 and 150 are the player's at PH58 and 158 in every
/// take; r-engine reads them at the same frames; one made with the scene at PH0 at PH9, Studio PH8)
const AUTO_DELAY: u64 = 6;
/// Frames the server keeps an automatic body a player had once a server script writes its motion; the player gets it back at
/// the end of the last one (Studio: a velocity or a CFrame written at PH30 takes it back at once, and it is the player's
/// again at PH211; a Color write leaves it alone)
const SERVER_WRITE_HOLD: u64 = 180;

#[derive(Default)]
pub struct Ownership {
    manual: FxHashMap<InstanceId, Option<InstanceId>>,
    // Bodies given back to automatic ownership this frame, with the owner they keep until the frame's end.
    held: FxHashMap<InstanceId, Option<InstanceId>>,
    characters: FxHashMap<InstanceId, InstanceId>,
    grants: FxHashMap<InstanceId, Grant>,
    desired: FxHashMap<InstanceId, InstanceId>,
    next: u64,
    // Client-side grants arrive in the server's id space, possibly before the assembly's tree.
    incoming: FxHashMap<InstanceId, u64>,
    local: FxHashMap<InstanceId, u64>,
    pub(crate) client: Option<std::rc::Weak<Bridge>>,
    pub(crate) writing_replica_property: bool,
    pub(crate) from_player: Option<InstanceId>,
    // Properties supplied by an owner this frame. Keep the final writer when the server also writes one.
    pub(crate) owner_writes: FxHashMap<(InstanceId, crate::NameId), (Option<InstanceId>, bool)>,
    corrections: FxHashSet<InstanceId>,
    // Server: a player gets a body the server still steps this frame at the frame's end.
    deferred: bool,
    // Client: revocations that apply at the end of the frame they arrived in (the server's id, the copy's).
    releasing: Vec<(InstanceId, Option<InstanceId>)>,
    transient_velocity: FxHashMap<InstanceId, (Vec3, Vec3)>,
    last: FxHashMap<InstanceId, Motion>,
    /// `--receive-buffer` ([`crate::loopback::Spec`])
    pub(crate) receive_buffer: bool,
    /// `--receive-buffer`: remote bodies' motion waiting to show, by root
    buffered: FxHashMap<InstanceId, Buffered>,
    /// Client, `--receive-buffer`: the bodies another player owns (the server's ids), whose motion the server relays late
    relayed: FxHashSet<InstanceId>,
    /// Server: the frame each connected player joined; its simulation radius grows from then ([`AUTO_RADIUS`])
    joined: FxHashMap<InstanceId, u64>,
    /// Server: the frame each free assembly root was first seen; a player can get it [`AUTO_DELAY`] frames on
    seen: FxHashMap<InstanceId, u64>,
    /// Server: automatic bodies a server script's motion write took back, with the frame they may go to a player again
    taken: FxHashMap<InstanceId, u64>,
}

/// `--receive-buffer`: a remote body's motion waiting to show ([`show_buffered`])
#[derive(Default)]
struct Buffered {
    /// The first frame the body's motion shows again (a side that gave the body away keeps its own last state until then)
    hold_until: u64,
    /// Client: the server's physics moves of the body's parts (arrival frame, part, property, value), oldest first
    writes: VecDeque<(u64, InstanceId, NameId, Value)>,
    /// Server: the owner's poses (arrival frame, player, grant serial, pose), oldest first
    poses: VecDeque<(u64, InstanceId, u64, Motion)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Grant {
    player: InstanceId,
    serial: u64,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Motion {
    frame: Affine3A,
    linear: Vec3,
    angular: Vec3,
    state: Option<u8>,
}

#[derive(Clone)]
pub enum Packet {
    Grant { root: InstanceId, serial: Option<u64>, motion: Option<Motion> },
    Pose { root: InstanceId, serial: u64, motion: Motion },
    Walk { humanoid: InstanceId, direction: Vec3, strength: f32 },
    /// Server to a client, `--receive-buffer`: another player owns `root` from now on (`on`) or no longer does
    Relayed { root: InstanceId, on: bool },
}

impl Ownership {
    // (automatic ownership reads the grant: a body the server still steps reads the server until the frame's end)
    // (a body a server write took back reads the server at once; its grant goes at the frame's end)
    pub(super) fn owner(&self, root: InstanceId) -> Option<InstanceId> {
        self.manual.get(&root).or_else(|| self.held.get(&root)).copied().unwrap_or_else(|| {
            if self.taken.contains_key(&root) { None } else { self.grants.get(&root).map(|grant| grant.player) }
        })
    }

    pub(super) fn automatic(&self, root: InstanceId) -> bool {
        !self.manual.contains_key(&root)
    }

    /// `simulated`: physics runs, so automatic ownership takes over at the frame's end ([`end_frame`]).
    pub(super) fn set(&mut self, root: InstanceId, mode: Option<Option<InstanceId>>, simulated: bool) {
        if let Some(owner) = mode {
            self.held.remove(&root);
            self.manual.insert(root, owner);
        } else if let Some(owner) = self.manual.remove(&root)
            && simulated {
            self.held.entry(root).or_insert(owner);
        }
    }

    pub(super) fn forget(&mut self, id: InstanceId) {
        self.manual.remove(&id);
        self.held.remove(&id);
        self.transient_velocity.remove(&id);
        self.last.remove(&id);
        self.local.remove(&id);
        self.corrections.remove(&id);
        self.buffered.remove(&id);
        self.joined.remove(&id);
        self.seen.remove(&id);
        self.taken.remove(&id);
    }

    // A client write to another owner's assembly reads back inline. Restore the last authoritative
    // velocity before physics, or accept a newer server value if it arrives first.
    pub(super) fn velocity_written(&mut self, root: InstanceId, before: (Vec3, Vec3)) {
        let Some(link) = self.client.as_ref().and_then(std::rc::Weak::upgrade) else { return };
        if self.writing_replica_property {
            self.transient_velocity.remove(&root);
        } else if !self.local.contains_key(&root) && link.ids.borrow().to_server.get(root).is_some() {
            self.transient_velocity.entry(root).or_insert(before);
        }
    }

    pub(crate) fn server_write(state: &mut State, reflection: &crate::Reflection, id: InstanceId, name: crate::NameId) {
        if state.ownership.grants.is_empty() || state.quiet_write || state.ownership.from_player.is_some() { return; }
        let property = reflection.name(name);
        if !matches!(property, "CFrame" | "Velocity" | "RotVelocity" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity") {
            return;
        }
        let root = joints::grid_root(state, reflection, id);
        if !state.ownership.grants.contains_key(&root) { return; }
        // (an automatic body goes back to the server for SERVER_WRITE_HOLD frames; a character stays its player's)
        if !state.ownership.manual.contains_key(&root) && !state.ownership.characters.contains_key(&root) {
            let until = state.sched.heartbeat_count + SERVER_WRITE_HOLD;
            state.ownership.taken.insert(root, until);
            state.ownership.deferred = true;
            return;
        }
        // (a velocity the server writes never reaches the owner: only a teleport is corrected)
        if property == "CFrame" { state.ownership.corrections.insert(root); }
    }
}

fn character(state: &State, engine: &Engine, player: InstanceId) -> Option<InstanceId> {
    state.dom.get(player)?.stored(engine.reflection.name_id("Character")?)?.as_instance()
}

fn humanoid(state: &State, engine: &Engine, model: InstanceId) -> Option<InstanceId> {
    state.dom.find_child_of_class(model, engine.reflection.class_id("Humanoid")?)
}

fn character_body(state: &mut State, engine: &Engine, player: InstanceId) -> Option<(InstanceId, InstanceId)> {
    let model = character(state, engine, player)?;
    let h = humanoid(state, engine, model)?;
    let part = super::humanoid::root_part(state, &engine.reflection, h)?;
    if !state.dom.is_descendant_of(part, engine.world().workspace) { return None; }
    Some((h, joints::grid_root(state, &engine.reflection, part)))
}

fn snapshot(state: &State, engine: &Engine, root: InstanceId, h: Option<InstanceId>) -> Option<Motion> {
    let obj = state.dom.get(root)?;
    let named = |name| engine.reflection.name_id(name).and_then(|n| obj.stored(n));
    Some(Motion {
        frame: frame::affine_of(named("CFrame")),
        linear: named("AssemblyLinearVelocity").and_then(frame::vector_of).unwrap_or(Vec3::ZERO),
        angular: named("AssemblyAngularVelocity").and_then(frame::vector_of).unwrap_or(Vec3::ZERO),
        state: h.and_then(|id| super::humanoid::state_now(state, &engine.reflection, id)),
    })
}

fn notify(state: &mut State, root: InstanceId) {
    if let Some(scene) = &mut state.physics {
        scene.ownership_changed(root);
    }
}

pub(super) fn remote(engine: &Engine, state: &State, root: InstanceId) -> bool {
    if engine.options.server() {
        return state.ownership.grants.contains_key(&root);
    }
    !state.ownership.local.contains_key(&root) && crate::loopback::is_copy(engine, root)
}

fn send(bridge: &Bridge, from: Side, packet: Packet) {
    bridge.send(from, Msg::Physics(Box::new(packet)));
}

/// Server, `--receive-buffer`: tells every client but `owner`'s that `owner` owns `root` from now on (`on`) or no longer does
fn relay(links: &[std::rc::Rc<Bridge>], root: InstanceId, owner: InstanceId, on: bool) {
    for link in links.iter().filter(|b| connected_player(b).is_some_and(|player| player != owner)) {
        send(link, Side::Server, Packet::Relayed { root, on });
    }
}

fn connected_player(bridge: &Bridge) -> Option<InstanceId> {
    if bridge.joined.get() && !bridge.left.get() && !bridge.cut.get() {
        bridge.player.get().map(|(player, _)| player)
    } else {
        None
    }
}

pub(crate) fn update(engine: &Engine) {
    assign(engine, false);
}

/// The end of a side's frame, after its Heartbeat and before its messages go out ([`crate::scheduler::step_one`]): automatic
/// ownership takes over the bodies given back to it, the server grants the bodies it stepped this frame for a player, a
/// client lets go of the bodies the server took back.
pub(crate) fn end_frame(engine: &Engine) {
    if !engine.options.physics {
        return;
    }
    {
        let mut state = engine.state.borrow_mut();
        let ownership = &mut state.ownership;
        if !ownership.deferred && ownership.held.is_empty() && ownership.releasing.is_empty() {
            return;
        }
        ownership.held.clear();
    }
    let Some(endpoint) = engine.loopback() else { return };
    if endpoint.side != Side::Client {
        assign(engine, true);
        return;
    }
    // (the former owner keeps its own last state: the server's poses take over from the next frame)
    let mut state = engine.state.borrow_mut();
    let releasing = std::mem::take(&mut state.ownership.releasing);
    let ids = endpoint.bridge.ids.borrow();
    for (root, _) in releasing {
        state.ownership.incoming.remove(&root);
        if let Some(copy) = ids.to_client.get(root).filter(|&p| state.dom.get(p).is_some()) {
            state.ownership.last.remove(&copy);
            state.ownership.transient_velocity.remove(&copy);
            state.ownership.local.remove(&copy);
            // (`--receive-buffer`: the server's motion shows CLIENT_HOLD frames on)
            if state.ownership.receive_buffer {
                let hold_until = state.sched.heartbeat_count + 1 + CLIENT_HOLD;
                state.ownership.buffered.entry(copy).or_default().hold_until = hold_until;
            }
            notify(&mut state, copy);
        }
    }
}

/// Client: whether a replicated write of `name` on `part` leaves the body alone because this client simulates it (not one it
/// is letting go of this frame): the server's stepped pose (a quiet write) and any velocity the server writes. A CFrame a
/// script writes (a teleport) still applies.
pub(crate) fn keeps_own_motion(state: &mut State, reflection: &crate::Reflection, part: InstanceId, name: crate::NameId, quiet: bool) -> bool {
    if state.ownership.local.is_empty() {
        return false;
    }
    match reflection.name(name) {
        "Velocity" | "RotVelocity" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity" => {}
        "CFrame" if quiet => {}
        _ => return false,
    }
    let root = joints::grid_root(state, reflection, part);
    state.ownership.local.contains_key(&root) && !state.ownership.releasing.iter().any(|&(_, copy)| copy == Some(root))
}

/// Client, `--receive-buffer`: a physics move of a body this client does not simulate shows CLIENT_DELAY frames on
/// ([`show_buffered`]); any other write (`Some`) applies now. A script's write of a body's motion drops the older moves of
/// that property, which would undo it.
pub(crate) fn buffer_write(state: &mut State, reflection: &crate::Reflection, part: InstanceId, name: NameId, value: Value, quiet: bool) -> Option<Value> {
    if !state.ownership.receive_buffer
        || state.ownership.client.is_none()
        || !matches!(reflection.name(name), "CFrame" | "Velocity" | "RotVelocity" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity")
    {
        return Some(value);
    }
    let root = joints::grid_root(state, reflection, part);
    if !quiet {
        if let Some(body) = state.ownership.buffered.get_mut(&root) {
            body.writes.retain(|&(_, moved, property, _)| (moved, property) != (part, name));
        }
        return Some(value);
    }
    if joints::is_anchored(state, root) {
        return Some(value);
    }
    let now = state.sched.heartbeat_count;
    state.ownership.buffered.entry(root).or_default().writes.push_back((now, part, name, value));
    None
}

/// `--receive-buffer`, at a side's receive point: the remote bodies' motion that is due shows, a client's after CLIENT_DELAY
/// frames and the server's after SERVER_DELAY, unless the side still holds its own last state of the body.
pub(crate) fn show_buffered(engine: &Engine) {
    if !engine.options.physics {
        return;
    }
    let mut state = engine.state.borrow_mut();
    if state.ownership.buffered.is_empty() {
        return;
    }
    let now = state.sched.heartbeat_count;
    let mut buffered = std::mem::take(&mut state.ownership.buffered);
    let hooks = engine.hooks.borrow();
    let link = state.ownership.client.as_ref().and_then(std::rc::Weak::upgrade).filter(|_| !state.ownership.relayed.is_empty());
    for (&root, body) in buffered.iter_mut() {
        if now < body.hold_until {
            continue;
        }
        let relayed = link.as_ref().is_some_and(|link| link.ids.borrow().to_server.get(root).is_some_and(|id| state.ownership.relayed.contains(&id)));
        let delay = if relayed { RELAYED_DELAY } else { CLIENT_DELAY };
        while body.writes.front().is_some_and(|&(at, ..)| at + delay <= now) {
            let (_, part, name, value) = body.writes.pop_front().expect("a due write");
            show_write(&mut state, &engine.reflection, &hooks, part, name, value);
        }
        while body.poses.front().is_some_and(|&(at, ..)| at + SERVER_DELAY <= now) {
            let (_, player, serial, motion) = body.poses.pop_front().expect("a due pose");
            if owns(&state, root, player, serial) {
                apply_pose(engine, &mut state, player, root, motion);
            }
        }
    }
    buffered.retain(|_, body| now < body.hold_until || !body.writes.is_empty() || !body.poses.is_empty());
    state.ownership.buffered = buffered;
}

/// Client: a buffered physics move of `part`, unless the part is gone or this client simulates its body by now
fn show_write(state: &mut State, reflection: &crate::Reflection, hooks: &crate::Hooks, part: InstanceId, name: NameId, value: Value) {
    if state.dom.get(part).is_none_or(|instance| instance.flags & crate::dom::flags::DESTROYED != 0)
        || keeps_own_motion(state, reflection, part, name, true)
    {
        return;
    }
    state.ownership.writing_replica_property = true;
    crate::instance::raw_set_unsignalled(state, reflection, hooks, part, name, value);
    state.ownership.writing_replica_property = false;
}

/// Server: whether `player` still holds grant `serial` of `root`, so its poses move the body
fn owns(state: &State, root: InstanceId, player: InstanceId, serial: u64) -> bool {
    state.ownership.grants.get(&root) == Some(&Grant { player, serial })
        && !state.ownership.corrections.contains(&root)
        && state.ownership.owner(root) == Some(player)
}

/// Server: an owner's pose of `root` (and its humanoid's state, for its character), unless the body can take none
fn apply_pose(engine: &Engine, state: &mut State, player: InstanceId, root: InstanceId, motion: Motion) {
    if state.dom.get(root).is_none()
        || !state.dom.is_descendant_of(root, engine.world().workspace)
        || joints::root_part(state, &engine.reflection, root) != Some(root)
        || joints::is_anchored(state, root)
        || !motion.frame.is_finite()
        || !motion.linear.is_finite()
        || !motion.angular.is_finite()
    {
        return;
    }
    state.ownership.from_player = Some(player);
    gravity::receive_motion(engine, state, root, motion.frame, motion.linear, motion.angular);
    state.ownership.from_player = None;
    if let Some(to) = motion.state
        && let Some((h, body)) = character_body(state, engine, player)
        && body == root {
        super::humanoid::receive_state(engine, state, h, to);
    }
}

/// Server: automatic ownership by distance ([`AUTO_RADIUS`]). A free assembly in the Workspace that is no character, was
/// first seen [`AUTO_DELAY`] frames ago or more and is not one a server write took back goes to the player whose character
/// root is nearest, if it lies within that player's radius (`players`: each connected player's join frame).
fn by_distance(engine: &Engine, state: &mut State, players: &FxHashMap<InstanceId, u64>, wanted: &mut FxHashMap<InstanceId, InstanceId>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !crate::env_track::cached(crate::env_track::Key::R_ENGINE_AUTO_OWNER_DISTANCE, &ON, |v| v != Some("0")) {
        return;
    }
    let now = state.sched.heartbeat_count;
    let cframe = engine.reflection.name_id("CFrame");
    let centres: Vec<(InstanceId, Vec3, f32)> = state
        .ownership
        .characters
        .iter()
        .map(|(&root, &player)| {
            let at = Vec3::from(frame::affine_of(cframe.and_then(|name| state.dom.get(root)?.stored(name))).translation);
            let since = players.get(&player).copied().unwrap_or(now);
            (player, at, (AUTO_RADIUS + AUTO_GROWTH * now.saturating_sub(since) as f32).min(AUTO_RADIUS_MAX))
        })
        .collect();
    state.ownership.taken.retain(|_, until| *until > now);
    let before = std::mem::take(&mut state.ownership.seen);
    let mut seen = FxHashMap::with_capacity_and_hasher(before.len(), Default::default());
    if let Some(scene) = state.physics.as_ref() {
        // (a body a player has stays in the list: the server installs it fixed, but it is no anchored one)
        for (root, at) in scene.assembly_roots(engine.world().workspace) {
            if joints::is_anchored(state, root) {
                continue;
            }
            let first = *seen.entry(root).or_insert_with(|| before.get(&root).copied().unwrap_or(now));
            if now < first + AUTO_DELAY || state.ownership.characters.contains_key(&root) || state.ownership.taken.contains_key(&root) {
                continue;
            }
            let nearest = centres
                .iter()
                .map(|&(player, centre, radius)| (player, centre.distance(at), radius))
                .filter(|&(_, distance, radius)| distance <= radius)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((player, _, _)) = nearest {
                wanted.insert(root, player);
            }
        }
    }
    state.ownership.seen = seen;
}

fn assign(engine: &Engine, frame_end: bool) {
    let Some(endpoint) = engine.loopback() else { return };
    let mut state = engine.state.borrow_mut();
    if endpoint.side == Side::Client {
        let ids = endpoint.bridge.ids.borrow();
        if state.ownership.incoming.len() == state.ownership.local.len()
            && state
                .ownership
                .incoming
                .iter()
                .all(|(root, serial)| ids.to_client.get(*root).is_some_and(|id| state.ownership.local.get(&id) == Some(serial)))
        {
            return;
        }
        let wanted = state
            .ownership
            .incoming
            .iter()
            .filter_map(|(&root, &serial)| Some((ids.to_client.get(root)?, serial)))
            .collect::<FxHashMap<_, _>>();
        if wanted != state.ownership.local {
            let previous = std::mem::replace(&mut state.ownership.local, wanted);
            let changed: Vec<_> = previous
                .keys()
                .chain(state.ownership.local.keys())
                .copied()
                .filter(|root| previous.get(root) != state.ownership.local.get(root))
                .collect();
            for root in changed {
                state.ownership.last.remove(&root);
                notify(&mut state, root);
            }
        }
        return;
    }
    let links = endpoint.links.borrow();
    let now = state.sched.heartbeat_count;
    state.ownership.characters.clear();
    let mut players = FxHashMap::default();
    for player in links.iter().filter_map(|b| connected_player(b)) {
        players.insert(player, *state.ownership.joined.entry(player).or_insert(now));
        if let Some((_, root)) = character_body(&mut state, engine, player)
            && !joints::is_anchored(&state, root) {
            state.ownership.characters.insert(root, player);
        }
    }
    state.ownership.joined.retain(|player, _| players.contains_key(player));
    let mut wanted = std::mem::take(&mut state.ownership.desired);
    wanted.clear();
    by_distance(engine, &mut state, &players, &mut wanted);
    wanted.extend(&state.ownership.characters);
    for (&root, &owner) in state.ownership.manual.iter().chain(&state.ownership.held) {
        if let Some(player) = owner {
            wanted.insert(root, player);
        } else {
            wanted.remove(&root);
        }
    }
    wanted.retain(|root, player| {
        state.dom.get(*root).is_some()
            && state.dom.is_descendant_of(*root, engine.world().workspace)
            && !joints::is_anchored(&state, *root)
            && links.iter().any(|b| connected_player(b) == Some(*player))
    });
    let mut grants = std::mem::take(&mut state.ownership.grants);
    let mut moved = Vec::new();
    grants.retain(|&root, grant| {
        if wanted.get(&root) == Some(&grant.player) {
            return true;
        }
        // (`--receive-buffer`: the server goes on from the newest pose that had reached it SERVER_TRANSIT frames ago)
        if let Some(body) = state.ownership.buffered.remove(&root)
            && !state.ownership.corrections.contains(&root) {
            let now = state.sched.heartbeat_count;
            for (at, player, serial, motion) in body.poses {
                if at + SERVER_TRANSIT <= now && player == grant.player && serial == grant.serial {
                    apply_pose(engine, &mut state, player, root, motion);
                }
            }
        }
        if let Some(link) = links.iter().find(|b| connected_player(b) == Some(grant.player)) {
            send(link, Side::Server, Packet::Grant { root, serial: None, motion: None });
        }
        if state.ownership.receive_buffer {
            relay(&links, root, grant.player, false);
        }
        notify(&mut state, root);
        moved.push(root);
        false
    });
    state.ownership.deferred = false;
    for (&root, &player) in &wanted {
        if grants.contains_key(&root) && !state.ownership.corrections.contains(&root) {
            continue;
        }
        // (a body the server steps goes to its player at the frame's end; one passing between players goes at once, and
        // so does one the server has not stepped yet: Studio 0.749 never counts a part or character given away as it
        // is made in the server's awake parts, awake-count-owners and awake-count-characters)
        if !frame_end && !grants.contains_key(&root) && !moved.contains(&root)
            && state.physics.as_ref().is_some_and(|scene| scene.stepped(root)) {
            state.ownership.deferred = true;
            continue;
        }
        // (a new owner goes on from its own view; a teleport the server wrote goes with the fresh grant)
        let motion = if grants.contains_key(&root) { snapshot(&state, engine, root, None) } else { None };
        // (`--receive-buffer`: a body the server gives away keeps the server's last state SERVER_HOLD frames)
        if state.ownership.receive_buffer && !grants.contains_key(&root) {
            if !moved.contains(&root) {
                let hold_until = state.sched.heartbeat_count + 1 + SERVER_HOLD;
                state.ownership.buffered.entry(root).or_default().hold_until = hold_until;
            }
            relay(&links, root, player, true);
        }
        state.ownership.next += 1;
        let serial = state.ownership.next;
        grants.insert(root, Grant { player, serial });
        let link = links.iter().find(|b| connected_player(b) == Some(player)).expect("connected owner");
        send(link, Side::Server, Packet::Grant { root, serial: Some(serial), motion });
        notify(&mut state, root);
    }
    state.ownership.corrections.clear();
    state.ownership.grants = grants;
    state.ownership.desired = wanted;
}

pub(super) fn restore_velocities(state: &mut State, reflection: &crate::Reflection) {
    if state.ownership.transient_velocity.is_empty() {
        return;
    }
    let mut pending = std::mem::take(&mut state.ownership.transient_velocity);
    for (root, (linear, spin)) in pending.drain() {
        if state.dom.get(root).is_some() {
            gravity::restore_replica_velocity(state, reflection, root, linear, spin);
        }
    }
    state.ownership.transient_velocity = pending;
}

pub(crate) fn finish_step(engine: &Engine) {
    let Some(endpoint) = engine.loopback() else { return };
    if endpoint.side != Side::Client {
        return;
    }
    let mut state = engine.state.borrow_mut();
    if state.ownership.local.is_empty() { return; }
    let player_body = engine.world().local_player.and_then(|p| character_body(&mut state, engine, p));
    let roots = std::mem::take(&mut state.ownership.local);
    for (&root, &serial) in &roots {
        if state.dom.get(root).is_none() || !state.dom.is_descendant_of(root, engine.world().workspace) || joints::is_anchored(&state, root) {
            continue;
        }
        let h = player_body.filter(|&(_, body)| body == root).map(|(h, _)| h);
        let Some(current) = snapshot(&state, engine, root, h) else { continue };
        if state.ownership.last.get(&root) != Some(&current) {
            send(&endpoint.bridge, Side::Client, Packet::Pose { root, serial, motion: current });
            state.ownership.last.insert(root, current);
        }
    }
    state.ownership.local = roots;
}

pub(super) fn walk(engine: &Engine, state: &State, id: InstanceId, direction: Vec3, strength: f32) {
    let Some(endpoint) = engine.loopback() else { return };
    if endpoint.side != Side::Client {
        return;
    }
    let Some(player) = engine.world().local_player else { return };
    if character(state, engine, player).and_then(|m| humanoid(state, engine, m)) == Some(id) {
        send(&endpoint.bridge, Side::Client, Packet::Walk { humanoid: id, direction, strength });
    }
}

pub(crate) fn receive(engine: &Engine, bridge: &Bridge, side: Side, msg: &Packet) {
    if !engine.options.physics || bridge.cut.get() || bridge.left.get() {
        return;
    }
    let mut state = engine.state.borrow_mut();
    if let Packet::Relayed { root, on } = *msg {
        if side == Side::Client && on {
            state.ownership.relayed.insert(root);
        } else if side == Side::Client {
            state.ownership.relayed.remove(&root);
        }
        return;
    }
    if let Packet::Grant { root, serial, motion } = *msg {
        if side == Side::Client {
            // (a revocation waits for the frame's end: the client still steps the body in this frame)
            let Some(serial) = serial else {
                let copy = bridge.ids.borrow().to_client.get(root);
                state.ownership.releasing.push((root, copy));
                return;
            };
            state.ownership.releasing.retain(|&(released, _)| released != root);
            state.ownership.incoming.insert(root, serial);
            if let Some(copy) = bridge.ids.borrow().to_client.get(root).filter(|&p| state.dom.get(p).is_some()) {
                state.ownership.last.remove(&copy);
                state.ownership.transient_velocity.remove(&copy);
                // (`--receive-buffer`: the new owner jumps from its late view to the newest motion that had reached it
                // CLIENT_TRANSIT frames ago)
                if let Some(body) = state.ownership.buffered.remove(&copy) {
                    let now = state.sched.heartbeat_count;
                    let hooks = engine.hooks.borrow();
                    for (at, part, name, value) in body.writes {
                        if at + CLIENT_TRANSIT <= now {
                            show_write(&mut state, &engine.reflection, &hooks, part, name, value);
                        }
                    }
                }
                state.ownership.local.insert(copy, serial);
                if let Some(m) = motion {
                    gravity::receive_motion(engine, &mut state, copy, m.frame, m.linear, m.angular);
                }
                notify(&mut state, copy);
            }
        }
        return;
    }
    if side != Side::Server {
        return;
    }
    let Some((player, _)) = bridge.player.get() else { return };
    let ids = bridge.ids.borrow();
    let ids = ids.view(Side::Server);
    match *msg {
        Packet::Pose { root, serial, motion } => {
            let Some(root) = ids.to_server.get(root) else { return };
            // (`--receive-buffer`: the pose shows SERVER_DELAY frames on, if the player still owns the body then)
            if state.ownership.receive_buffer {
                let now = state.sched.heartbeat_count;
                state.ownership.buffered.entry(root).or_default().poses.push_back((now, player, serial, motion));
            } else if owns(&state, root, player, serial) {
                apply_pose(engine, &mut state, player, root, motion);
            }
        }
        Packet::Walk { humanoid: id, direction, strength } => {
            let Some(h) = ids.to_server.get(id) else { return };
            if character(&state, engine, player).and_then(|m| humanoid(&state, engine, m)) == Some(h)
                && direction.is_finite()
                && strength.is_finite()
            {
                state.ownership.from_player = Some(player);
                super::humanoid::receive_walk(engine, &mut state, h, direction, strength);
                state.ownership.from_player = None;
            }
        }
        Packet::Grant { .. } | Packet::Relayed { .. } => {}
    }
}

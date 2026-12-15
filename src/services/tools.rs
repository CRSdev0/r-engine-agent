//! Tools: when one is equipped, its grip, Humanoid:EquipTool / UnequipTools, and what a client does to its own. Measured in
//! Roblox 0.747 play sessions of a server and a client (script identity 2, Workspace.SignalBehavior Deferred), tools moved by
//! EquipTool, UnequipTools and Parent writes between a player's Backpack, its character, the Workspace and models with a Humanoid
//! built by the probe, on either side; kept checked by tools/parity/probes/loopback/character_tools.luau, character_grip.luau,
//! character_equipped.luau, character_client_tools.luau and character_outside_workspace.luau:
//!
//! - **Equipped.** A Tool is equipped when it comes into a model in the Workspace that holds a Humanoid (a player's character or
//!   another model, by any move; one in a Folder there too), and fires Equipped with a Mouse; a model in ReplicatedStorage,
//!   ServerStorage or out of the DataModel equips none. It is unequipped when it leaves that model, and fires Unequipped, after the
//!   new parent's ChildAdded and before the tool's AncestryChanged. A model that moves within the DataModel keeps its tools as they
//!   are (an equipped character to ReplicatedStorage and back: no event; one holding a tool from ReplicatedStorage into the
//!   Workspace: none equipped); one that leaves the DataModel unequips them (Unequipped before their AncestryChanged; a server
//!   removes the grip, a client keeps its own), and one that comes into it in the Workspace equips them, Equipped after their
//!   AncestryChanged (an NPC made out of the DataModel with its tool, an equipped character back from nil: [`left_data_model`],
//!   [`entered_data_model`]). A client equips so in its player's character; in another model only a tool with a handle that
//!   arrives there new from its server: one its server moves in, one without a handle, and the client's own moves and models equip
//!   none there (the server's grip arrives all the same). A tool whose RequiresHandle is off is always equipped there, a
//!   Humanoid with nothing else beside it too. One that requires a handle needs a part named Handle and the arm the grip holds it
//!   by: for an R15 Humanoid the model's RightHand and the Humanoid's root part (HumanoidRootPart); for an R6 one its Right Arm and
//!   its Torso holding a joint named Right Shoulder. Without them it stays in the model unequipped, and fires nothing either way.
//!   A handler connected to Equipped while the tool is equipped (Connect or Once) is called once at the next resumption point, with
//!   the Mouse, on either side, the tool old or new, in a character or another model, and a thread that calls Equipped:Wait() then
//!   resumes so: one connected k frames after the equip is called the frame it connects, and the handlers connected before are not
//!   called again; none is called so after the tool left, and Unequipped never is ([`connected`], [`waiting`]). A tool that arrives
//!   at a client as a new instance fires Equipped as it arrives, so a handler connected in ChildAdded hears it this way.
//! - **The grip.** An equipped tool with a handle is held by a Weld named RightGrip in the arm: Part0 the arm, Part1 the handle, C0
//!   an R15 hand's RightGripAttachment's CFrame when it has one (as the side that makes the grip holds it: a client's copy of the
//!   attachment crossed the network, its rotation in the network's form; measured on the default R15 rig,
//!   tools/parity/probes/loopback/character_r15.luau), else the arm's own grip point turned a quarter about X (R6's
//!   0,-1,0 whatever attachments its arm holds, R15's 0,-0.2,0), C1 the tool's Grip. It is made after Equipped fires.
//! - **Who makes it.** A player's own tool that comes into its character from its Backpack (a new one made there and moved in the
//!   same frame too) its client grips, in the client's own form (the matrix's last zero -0), and the server takes the client's grip
//!   2 to 3 frames later, as it crossed the network (+0 there): a frame later than a remote event the client fired as the tool
//!   arrived. r-engine's loopback client sends its grip to the server in the frame after it made it ([`send_grips`], [`grip_arrived`]):
//!   two frames after the server's call at the bridge's latency of one. A server with no client for the player makes the client's
//!   form at once, and a client run with no server grips every tool itself, its own player's in its own form, any other as the
//!   server's copy would read. Every other tool the server grips at once (one from the Workspace, ReplicatedStorage or
//!   ServerStorage, one made with no parent, a model that is no character), -0, and each client takes its copy (+0). The client's
//!   grip reaches the server even when the tool left meanwhile (unequipped the frame after the equip), and stays there; a grip
//!   holding the same handle in that arm takes its place (the client's next grip of that tool makes none), and an arm may hold
//!   several.
//! - **Its removal.** As the tool leaves, a server destroys the grip holding its handle in the model's arm (its own, the client's
//!   that arrived, or one left from before) before Unequipped; a client removes its own, and its copy of the server's, after the
//!   tool's AncestryChanged ([`moved`]). r-engine's loopback server sends that removal after the tool's move (which replicate.rs logs at
//!   the move's end): a client that took the move has taken the grip away already; one whose tool its own move took out (to nil,
//!   destroyed) takes it away so.
//! - **Several.** Parent writes may put two tools in one character, each equipped. EquipTool first puts every Tool in the model into
//!   the player's Backpack (UnequipTools), then the tool into the model: equipping the equipped one moves it out and back. Anything
//!   that is no Tool, nil included, is taken as nothing. UnequipTools puts the model's Tools into the player's Backpack in child order,
//!   last among its children, while the model is in the DataModel (ReplicatedStorage and ServerStorage too); an NPC's, and a
//!   character's out of the DataModel, go to nil.
//! - **Activate** fires Activated (Deactivate Deactivated) for an enabled, equipped tool, on the side that calls it; a server's call is
//!   also heard by the clients whose copy of the tool is equipped there (measured: a client heard it as it does the server's events),
//!   and a client's by its server when the tool is equipped there too, at the receive point a remote event fired before it reaches.
//!   A client's MouseButton1 (and the keys ContextActionService:BindActivate bound) activate its player's tool the same way
//!   ([`clicked`]; when, and which tool: services/context_actions.rs "Activation").
//! - **A client's own tools** ([`client_move`], [`from_client`]). A client's moves of its player's tool reach its server as a remote
//!   event fired before them does (the same receive point), when they go out of its Backpack or character into its character or
//!   Backpack (EquipTool, UnequipTools, Parent writes), or out of the character into the Workspace itself (a drop, CanBeDropped on),
//!   of a tool the server has where the client had it; the server's events are those of its own move, and the client's grip of the
//!   equip arrives with the move. Its other moves stay its own: into nil, ReplicatedStorage, a Folder, the Camera or an NPC, a
//!   Destroy, a tool from elsewhere into its character, a drop with CanBeDropped off; so do its property writes and its own new
//!   tools. Its EquipTool of a tool in the Workspace moves nothing itself: its server equips a dropped one (in the Workspace itself;
//!   one an NPC holds stays), and the client takes that move; one from elsewhere (ReplicatedStorage) it moves itself. Its own grip
//!   it takes away after the tool's AncestryChanged when the tool goes elsewhere in the DataModel than the Workspace (its Backpack,
//!   ReplicatedStorage); for a drop, and a grip of the server's, the server's removal reaches it 2 frames on; one whose tool went to
//!   nil or was destroyed stays. r-engine's loopback client sends these on its bridge (Msg::Tool); its server sends the client's own move
//!   back to no client but the others (replicate.rs).
//!
//! The engine's own step: the moves EquipTool and UnequipTools make are the calling script's to pay (a reparent's prices); the grip
//! and the events are muted.

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    ClassId, Engine, Hooks, InstanceId, NameId, Reflection, State, instance as core,
    loopback::bridge::{Msg, ToolAct},
    reflection::EnumItemId,
    scheduler::Muted,
    value::Value,
};

/// What the tools read, interned once ([`install`])
#[derive(Clone, Copy)]
struct Names {
    tool: ClassId,
    humanoid: ClassId,
    base_part: ClassId,
    joint: ClassId,
    attachment: ClassId,
    weld: ClassId,
    mouse: Option<ClassId>,
    player: Option<ClassId>,
    players: Option<ClassId>,
    backpack: Option<ClassId>,
    requires_handle: NameId,
    grip: NameId,
    rig_type: NameId,
    r15: Option<EnumItemId>,
    part0: NameId,
    part1: NameId,
    c0: NameId,
    c1: NameId,
    cframe: NameId,
    equipped: NameId,
    unequipped: NameId,
    enabled: Option<NameId>,
    activated: Option<NameId>,
    deactivated: Option<NameId>,
    manual_activation_only: Option<NameId>,
    character: Option<NameId>,
    can_be_dropped: Option<NameId>,
}

/// A tool equipped in a model, and the grip that holds it there
struct Held {
    tool: InstanceId,
    holder: InstanceId,
    grip: Option<InstanceId>,
}

/// The tools state (State.collection.tools)
#[derive(Default)]
pub(crate) struct Tools {
    /// The Tool class (the hot check: every move into a parent compares it)
    pub(crate) class: Option<ClassId>,
    names: Option<Names>,
    /// The tools equipped now, in no order (a few at a time)
    held: Vec<Held>,
    /// The Mouse an Equipped event passes, made at the first
    mouse: Option<InstanceId>,
    /// A server run (else a client's)
    server: bool,
    /// A loopback client's link to its server: the grips of its own tools go there, and the server's arrive as copies
    link: Option<Rc<crate::loopback::Bridge>>,
    /// A loopback server's players that have a client: their own tools' grips are their clients' to make
    clients: Vec<InstanceId>,
    /// A client's grips of tools that left their model, removed as the move ends ([`moved`])
    leaving: Vec<InstanceId>,
    /// A loopback client's own grips for its server, by the frame each was made in: (frame, tool, holder, grip), sent the frame
    /// after ([`send_grips`])
    outgoing: Vec<(u64, InstanceId, InstanceId, InstanceId)>,
    /// A loopback server taking a client's move of its tool ([`from_client`]): (the tool, the client's player). replicate.rs sends
    /// that move to every client but that one, which made it
    pub(crate) from_client: Option<(InstanceId, InstanceId)>,
    /// A loopback server's grips removed by its own move of their tool, for its clients after that move ([`moved`]): (grip, in the
    /// replicated containers before, a copy a client has)
    removed: Vec<(InstanceId, bool, bool)>,
    /// Tools in a model with a Humanoid out of the DataModel, (tool, model): equipped when the model comes into the DataModel in the
    /// Workspace ([`entered_data_model`]); a server's or a lone client's
    waiting: Vec<(InstanceId, InstanceId)>,
    /// A loopback client's tools that came into its character at its receive point before what holds them did (a copy coming back
    /// whole: each child enters in turn, the tool before its Handle), (tool, character): equipped at the receive point's end
    /// ([`received`])
    arrived: Vec<(InstanceId, InstanceId)>,
}

impl Tools {
    #[inline]
    pub(crate) fn has_held(&self) -> bool {
        !self.held.is_empty()
    }

    #[inline]
    pub(crate) fn has_outgoing(&self) -> bool {
        !self.outgoing.is_empty()
    }

    /// Whether a loopback client is taking its server's changes now (what arrives so comes as the server made it: accessories.rs)
    #[inline]
    pub(crate) fn receiving(&self) -> bool {
        self.link.as_ref().is_some_and(|link| link.receiving.get())
    }

    /// Whether a subtree coming into the DataModel may bring tools to equip ([`entered_data_model`]): none on a loopback client,
    /// whose copies' tools come in one by one
    #[inline]
    pub(crate) fn takes_entries(&self) -> bool {
        self.link.is_none()
    }

    /// The client's player whose move of `id` a loopback server is taking now ([`from_client`]): replicate.rs sends the move to
    /// the other clients only
    #[inline]
    pub(crate) fn moved_by(&self, id: InstanceId) -> Option<InstanceId> {
        self.from_client.filter(|&(tool, _)| tool == id).map(|(_, player)| player)
    }
}

pub(crate) fn install(state: &mut State, reflection: &Reflection, server: bool) {
    let class = |name| reflection.class_id(name);
    let name = |name| reflection.name_id(name);
    let (Some(tool), Some(humanoid), Some(base_part), Some(joint), Some(attachment), Some(weld)) =
        (class("Tool"), class("Humanoid"), class("BasePart"), class("JointInstance"), class("Attachment"), class("Weld"))
    else {
        return;
    };
    let (Some(requires_handle), Some(grip), Some(rig_type), Some(part0), Some(part1), Some(c0), Some(c1), Some(cframe), Some(equipped), Some(unequipped)) =
        (name("RequiresHandle"), name("Grip"), name("RigType"), name("Part0"), name("Part1"), name("C0"), name("C1"), name("CFrame"), name("Equipped"), name("Unequipped"))
    else {
        return;
    };
    // Track Tool count in Dom so entered_data_model skips scanning children of containers when no Tool exists
    state.dom.count_of_class(tool);
    state.collection.tools.class = Some(tool);
    state.collection.tools.server = server;
    state.collection.tools.names = Some(Names {
        tool,
        humanoid,
        base_part,
        joint,
        attachment,
        weld,
        mouse: class(if server { "Mouse" } else { "PlayerMouse" }),
        player: class("Player"),
        players: class("Players"),
        backpack: class("Backpack"),
        requires_handle,
        grip,
        rig_type,
        r15: reflection.enum_item("HumanoidRigType", "R15"),
        part0,
        part1,
        c0,
        c1,
        cframe,
        equipped,
        unequipped,
        enabled: name("Enabled"),
        activated: name("Activated"),
        deactivated: name("Deactivated"),
        manual_activation_only: name("ManualActivationOnly"),
        character: name("Character"),
        can_be_dropped: name("CanBeDropped"),
    });
}

/// A loopback run's client (loopback::connect): the grips of its own tools go to its server on `link`, the server's arrive as copies
pub(crate) fn set_loopback_client(state: &mut State, link: Rc<crate::loopback::Bridge>) {
    state.collection.tools.link = Some(link);
}

/// A loopback client's Simulation step (scheduler::heartbeat_timers): the grips it made in an earlier frame go to its server.
/// Measured: the server has a client's grip 2 to 3 frames after its call that put the tool in, a frame later than a remote event
/// the client fires as the tool arrives (1 frame at the bridge's latency of one), so the grip goes in the frame after the one it
/// was made in. None waiting: one check.
#[inline(never)]
pub(crate) fn send_grips(state: &mut State) {
    let now = state.sched.heartbeat_count;
    let tools = &mut state.collection.tools;
    let Some(link) = tools.link.clone() else { return };
    tools.outgoing.retain(|&(made, tool, holder, grip)| {
        if made >= now {
            return true;
        }
        link.send(crate::loopback::Side::Client, Msg::Tool { tool, act: ToolAct::Grip { holder, grip } });
        false
    });
}

/// A loopback server's player that has a client (loopback::connect): its own tools' grips are its client's to make
pub(crate) fn client_joined(state: &mut State, player: InstanceId) {
    state.collection.tools.clients.push(player);
}

/// Whether `model` is in the Workspace, where alone a tool is equipped (measured: a model in ReplicatedStorage, ServerStorage or out
/// of the DataModel equips none); a run with no Workspace takes any
#[inline]
fn in_workspace(state: &State, model: InstanceId) -> bool {
    let Some(workspace) = state.collection.departures.workspace() else { return true };
    model == workspace || state.dom.is_descendant_of_home(model, workspace)
}

/// Whether `at` is in the DataModel
#[inline]
fn in_data_model(state: &State, at: InstanceId) -> bool {
    state.collection.game.is_some_and(|game| at == game || state.dom.is_descendant_of(at, game))
}

/// Whether `id` is a Tool (no class derives from Tool: one compare)
#[inline]
fn is_tool(state: &State, names: &Names, id: InstanceId) -> bool {
    state.dom.at(id).class == names.tool
}

/// The Humanoid a model holds, when it is a model: the first child that is one
fn humanoid_of(state: &State, reflection: &Reflection, names: &Names, holder: InstanceId) -> Option<InstanceId> {
    state.dom.at(holder).children.iter().copied().find(|&child| {
        let class = state.dom.at(child).class;
        class == names.humanoid || reflection.class(class).is_a(names.humanoid)
    })
}

/// The child of `parent` named `name` that is a `class`
fn named_child(state: &State, reflection: &Reflection, parent: InstanceId, name: &[u8], class: ClassId) -> Option<InstanceId> {
    state.dom.at(parent).children.iter().copied().find(|&child| {
        let inst = state.dom.at(child);
        inst.name.as_bytes() == name && (inst.class == class || reflection.class(inst.class).is_a(class))
    })
}

/// The arm a handle is gripped by and whether the rig is R15 (whose arm's RightGripAttachment places the grip); none when the rig
/// cannot grip one
fn arm_of(state: &State, reflection: &Reflection, names: &Names, holder: InstanceId, humanoid: InstanceId) -> Option<(InstanceId, bool)> {
    let r15 = names.r15.is_some_and(|r15| matches!(state.dom.raw_get(humanoid, names.rig_type), Some(Value::EnumItem(item)) if *item == r15));
    let is_part = |class| reflection.class(class).flags & crate::reflection::class_flags::BASE_PART != 0;
    if r15 {
        let mut has_root = false;
        let mut hand = None;
        for &child in state.dom.at(holder).children.iter() {
            let inst = state.dom.at(child);
            let bytes = inst.name.as_bytes();
            if !has_root && bytes == b"HumanoidRootPart" && is_part(inst.class) {
                has_root = true;
                if hand.is_some() {
                    break;
                }
            } else if hand.is_none() && bytes == b"RightHand" && is_part(inst.class) {
                hand = Some(child);
                if has_root {
                    break;
                }
            }
        }
        has_root.then_some((hand?, true))
    } else {
        let mut torso = None;
        let mut arm = None;
        for &child in state.dom.at(holder).children.iter() {
            let inst = state.dom.at(child);
            let bytes = inst.name.as_bytes();
            if torso.is_none() && bytes == b"Torso" && is_part(inst.class) {
                torso = Some(child);
                if arm.is_some() {
                    break;
                }
            } else if arm.is_none() && bytes == b"Right Arm" && is_part(inst.class) {
                arm = Some(child);
                if torso.is_some() {
                    break;
                }
            }
        }
        let torso = torso?;
        named_child(state, reflection, torso, b"Right Shoulder", names.joint)?;
        Some((arm?, false))
    }
}

/// The RightGrip in the arm of `holder` (a model holding a Humanoid) that holds `tool`'s handle, if any
fn grip_holding(state: &State, reflection: &Reflection, names: &Names, holder: InstanceId, tool: InstanceId) -> Option<InstanceId> {
    let handle = named_child(state, reflection, tool, b"Handle", names.base_part)?;
    let humanoid = humanoid_of(state, reflection, names, holder)?;
    let (arm, _) = arm_of(state, reflection, names, holder, humanoid)?;
    grip_in(state, names, arm, handle)
}

/// The RightGrip Weld among `arm`'s children whose Part1 is `handle`
fn grip_in(state: &State, names: &Names, arm: InstanceId, handle: InstanceId) -> Option<InstanceId> {
    state.dom.at(arm).children.iter().copied().find(|&child| {
        let grip = state.dom.at(child);
        grip.class == names.weld && grip.name.as_bytes() == b"RightGrip" && matches!(state.dom.raw_get(child, names.part1), Some(Value::Instance(part)) if *part == handle)
    })
}

/// A move of `id` out of `old` into `new` (instance.rs reparent, after the new parent's ChildAdded, before the tool's AncestryChanged;
/// `out`: the move takes it out of the DataModel): an equipped tool leaving the model that holds it fires Unequipped; the grip
/// holding its handle there goes, on a server before Unequipped, on a client once the move ends ([`moved`]), as the module's "Its
/// removal" says; a model taking equipped tools out of the DataModel unequips them ([`left_data_model`]). Anything else: a class
/// check and a flag.
#[inline]
pub(crate) fn left(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId, old: InstanceId, new: Option<InstanceId>, out: bool) {
    if Some(state.dom.at(id).class) != state.collection.tools.class {
        if out {
            left_data_model(state, reflection, hooks, id);
        }
        return;
    }
    left_tool(state, reflection, hooks, id, old, new);
}

/// `id` (no tool) moved out of the DataModel: the tools equipped in it, or in a model below it, are unequipped
/// (measured: Unequipped fires, the server removes the grip, a client keeps its own); a server's and a lone client's are equipped
/// again when the model comes back in the Workspace ([`entered_data_model`]). A move within the DataModel changes nothing.
#[inline(never)]
pub(crate) fn left_data_model(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId) {
    let tools = &state.collection.tools;
    let Some(names) = tools.names else { return };
    if !tools.held.iter().any(|held| held.holder == id || state.dom.is_descendant_of(held.holder, id)) {
        return;
    }
    let (out, kept): (Vec<Held>, Vec<Held>) = std::mem::take(&mut state.collection.tools.held).into_iter().partition(|held| held.holder == id || state.dom.is_descendant_of(held.holder, id));
    state.collection.tools.held = kept;
    // (a destroyed model never comes back: its tools wait for nothing)
    let returns = state.collection.tools.takes_entries() && state.dom.at(id).flags & crate::dom::flags::DESTROYED == 0;
    let muted = Muted::raise(&state.sched.muted);
    for held in out {
        if state.collection.tools.server {
            let grip = held.grip.filter(|&grip| state.dom.get(grip).is_some()).or_else(|| grip_holding(state, reflection, &names, held.holder, held.tool));
            if let Some(grip) = grip {
                // (the copies went out of the clients' DataModels with the model: they keep theirs)
                let log = state.loopback_log.take();
                super::players::destroy_tree(state, reflection, hooks, grip);
                state.loopback_log = log;
            }
        }
        core::fire_event(state, held.tool, names.unequipped, Vec::new());
        if returns {
            state.collection.tools.waiting.push((held.tool, held.holder));
        }
    }
    drop(muted);
}

/// `id` (no tool) came into the DataModel (instance.rs reparent, at its end): the tools waiting in a model with a Humanoid below it,
/// or in it, are equipped when the model is in the Workspace ([`entered`]); one in ReplicatedStorage or elsewhere is not, nor later
/// when it moves to the Workspace (measured). A model with a Humanoid coming in holds its tools so too (a model made out of the
/// DataModel with its tools: a Clone's). A server's and a lone client's; a loopback client's copies' tools come in one by one.
#[inline]
pub(crate) fn entered_data_model(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId) {
    // (nothing waits and either no children or no Tool exists in the DOM at all)
    if state.collection.tools.waiting.is_empty()
        && (state.dom.at(id).children.is_empty()
            || state.collection.tools.class.is_some_and(|tool| state.dom.tracked_count(tool) == 0))
    {
        return;
    }
    entered_data_model_with(state, reflection, hooks, id);
}

#[inline(never)]
fn entered_data_model_with(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId) {
    let Some(names) = state.collection.tools.names else { return };
    let mut found: Vec<(InstanceId, InstanceId)> = Vec::new();
    if !state.collection.tools.waiting.is_empty() {
        let waiting = std::mem::take(&mut state.collection.tools.waiting);
        let (inside, out): (Vec<_>, Vec<_>) = waiting.into_iter().filter(|&(tool, holder)| state.dom.get(tool).is_some_and(|instance| instance.parent == Some(holder))).partition(|&(_, holder)| holder == id || state.dom.is_descendant_of(holder, id));
        state.collection.tools.waiting = out;
        found = inside;
    }
    // Check for a direct Tool child first (one u32 class compare per child, no reflection lookup) before scanning for a Humanoid
    if state.dom.tracked_count(names.tool) > 0
        && state.dom.at(id).children.iter().any(|&child| is_tool(state, &names, child))
        && humanoid_of(state, reflection, &names, id).is_some()
    {
        for &child in state.dom.at(id).children.iter() {
            if is_tool(state, &names, child) && !found.iter().any(|&(tool, _)| tool == child) {
                found.push((child, id));
            }
        }
    }
    for (tool, holder) in found {
        if in_workspace(state, holder) && !state.collection.tools.held.iter().any(|held| held.tool == tool) {
            entered(state, reflection, hooks, tool, Some(holder), holder, false, None);
        }
    }
}

#[inline(never)]
fn left_tool(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId, old: InstanceId, new: Option<InstanceId>) {
    let tools = &mut state.collection.tools;
    let Some(place) = tools.held.iter().position(|held| held.tool == id && held.holder == old) else { return };
    let Some(names) = tools.names else { return };
    let held = tools.held.swap_remove(place);
    let muted = Muted::raise(&state.sched.muted);
    let own = held.grip.filter(|&grip| state.dom.get(grip).is_some_and(|grip| grip.parent.is_some()));
    let tools = &state.collection.tools;
    if tools.server {
        let by_client = tools.moved_by(id).is_some();
        if let Some(grip) = own.or_else(|| grip_holding(state, reflection, &names, old, id)) {
            if by_client {
                // (a client's own move: the removal reaches that client, which keeps the grips it did not take away itself)
                super::players::destroy_tree(state, reflection, hooks, grip);
            } else {
                // (each client takes its own away after the tool's AncestryChanged, as the move reaches it; the removal goes after the
                // move ([`moved`]), which replicate.rs logs at its end: a Destroy logged now would come before it)
                let flags = state.dom.at(grip).flags;
                let log = state.loopback_log.take();
                super::players::destroy_tree(state, reflection, hooks, grip);
                if log.is_some() && flags & (crate::dom::flags::REPLICATED | crate::dom::flags::SENT) != 0 {
                    state.collection.tools.removed.push((grip, flags & crate::dom::flags::REPLICATED != 0, flags & crate::dom::flags::SENT != 0));
                }
                state.loopback_log = log;
            }
        }
    } else {
        let grip = match tools.link.as_ref() {
            // (a loopback client's own move: it takes its own grip away when the tool goes elsewhere in the DataModel than the
            // Workspace (its Backpack, ReplicatedStorage); a drop's its server's removal takes, as any grip of the server's)
            Some(link) if !link.receiving.get() => own.filter(|_| new.is_some_and(|new| in_data_model(state, new) && !in_workspace(state, new))),
            _ => own.or_else(|| grip_holding(state, reflection, &names, old, id)),
        };
        if let Some(grip) = grip {
            state.collection.tools.leaving.push(grip);
        }
    }
    core::fire_event(state, id, names.unequipped, Vec::new());
    drop(muted);
}

/// The local player's character (avoids scanning the player's children for Backpack): none on a server
#[inline]
fn own_character(state: &State, names: &Names) -> Option<InstanceId> {
    let player = state.collection.departures.local()?;
    let player = state.dom.get(player)?;
    names.character.and_then(|name| player.stored(name)).and_then(Value::as_instance)
}

/// The local player's Backpack and character (a client's own tools' places): none on a server
fn own_places(state: &State, names: &Names) -> (Option<InstanceId>, Option<InstanceId>) {
    let Some(player_id) = state.collection.departures.local() else { return (None, None) };
    let Some(player) = state.dom.get(player_id) else { return (None, None) };
    let character = names.character.and_then(|name| player.stored(name)).and_then(Value::as_instance);
    let backpack = names.backpack.and_then(|class| state.dom.find_child_of_class(player_id, class));
    (backpack, character)
}

/// A Tool's move from `old` to `parent` (instance.rs reparent, at its end, after the tool's AncestryChanged): a client's grip of a
/// tool that left its model goes now, a loopback client's own move goes to its server ([`client_move`]), and a tool coming into a
/// model is equipped ([`entered`])
#[inline(never)]
pub(crate) fn moved(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId, old: Option<InstanceId>, parent: Option<InstanceId>) {
    // (a loopback server's grip removals of the move, for its clients now that the move is logged: a client that still has the grip,
    // its tool gone from it by its own move, takes it away so; replicate.rs's hook logs a removal so, pinning a copy until it is sent)
    if !state.collection.tools.removed.is_empty() {
        for (grip, was, sent) in std::mem::take(&mut state.collection.tools.removed) {
            if sent {
                state.dom.pin(grip);
            }
            if let Some(log) = state.loopback_log.as_mut() {
                log.push(crate::loopback::replicate::Change::Moved { id: grip, parent: None, inside: false, was, held: sent, gone: true, by: None });
            }
        }
    }
    if !state.collection.tools.leaving.is_empty() {
        let leaving = std::mem::take(&mut state.collection.tools.leaving);
        let muted = Muted::raise(&state.sched.muted);
        for grip in leaving {
            if state.dom.get(grip).is_some() {
                super::players::destroy_tree(state, reflection, hooks, grip);
            }
        }
        drop(muted);
    }
    let (sent, known_character) = if state.collection.tools.link.is_some() {
        client_move(state, id, old, parent)
    } else {
        (false, None)
    };
    if let Some(parent) = parent {
        entered(state, reflection, hooks, id, old, parent, sent, known_character);
    }
}

/// A loopback client's own move of its player's tool, which reaches its server (the module's "A client's own tools"): out of its
/// Backpack or character into its character or Backpack, or out of its character into the Workspace, of a tool its server has.
/// A move made at its receive point is its server's. Returns whether it went, plus the local character when already read.
fn client_move(state: &State, id: InstanceId, old: Option<InstanceId>, parent: Option<InstanceId>) -> (bool, Option<Option<InstanceId>>) {
    let tools = &state.collection.tools;
    let (Some(link), Some(names), Some(old), Some(parent)) = (tools.link.as_ref(), tools.names, old, parent) else {
        return (false, None);
    };
    if link.receiving.get() {
        return (false, None);
    }
    let (backpack, character) = own_places(state, &names);
    let ours = |at: InstanceId| Some(at) == backpack || Some(at) == character;
    if !(ours(old) && (ours(parent) || (Some(old) == character && Some(parent) == state.collection.departures.workspace()))) {
        return (false, Some(character));
    }
    {
        let ids = link.ids.borrow();
        if ids.to_server.get(id).is_none() || ids.to_server.get(old).is_none() || ids.to_server.get(parent).is_none() {
            return (false, Some(character));
        }
    }
    link.send(crate::loopback::Side::Client, Msg::Tool { tool: id, act: ToolAct::Move { from: old, to: parent } });
    (true, Some(character))
}

/// A Tool's move into `parent` ([`moved`]): one coming into a model in the Workspace that holds a Humanoid is equipped when it can be
/// (the module's rules): Equipped with the Mouse, then its grip where this side makes it. `sent`: a loopback client's own move that
/// went to its server, its grip going right after it.
#[allow(clippy::too_many_arguments)]
fn entered(
    state: &mut State,
    reflection: &Reflection,
    hooks: &Hooks,
    id: InstanceId,
    old: Option<InstanceId>,
    parent: InstanceId,
    sent: bool,
    known_character: Option<Option<InstanceId>>,
) {
    let Some(names) = state.collection.tools.names else { return };
    let tools = &mut state.collection.tools;
    tools.held.retain(|held| held.tool != id);
    if !tools.waiting.is_empty() {
        tools.waiting.retain(|&(tool, _)| tool != id);
    }
    let Some(humanoid) = humanoid_of(state, reflection, &names, parent) else {
        arrived_early(state, &names, id, parent);
        return;
    };
    if !in_workspace(state, parent) {
        // (one out of the DataModel is equipped when its model comes into the Workspace: [`entered_data_model`])
        if state.collection.tools.takes_entries() && !in_data_model(state, parent) {
            state.collection.tools.waiting.push((id, parent));
        }
        return;
    }
    let requires = state.dom.boolean(id, names.requires_handle) != Some(false);
    // (a loopback client equips in its own character; in another model only a tool with a handle that arrives there new from its
    // server, measured: one its server moves there, one without a handle, and its own moves equip none)
    if let Some(link) = state.collection.tools.link.as_ref() {
        let character = known_character.unwrap_or_else(|| own_character(state, &names));
        if Some(parent) != character && !(link.receiving.get() && old.is_none() && requires) {
            return;
        }
    }
    let (handle, arm) = if requires {
        let (Some(handle), Some(arm)) = (named_child(state, reflection, id, b"Handle", names.base_part), arm_of(state, reflection, &names, parent, humanoid)) else {
            arrived_early(state, &names, id, parent);
            return;
        };
        (Some(handle), Some(arm))
    } else {
        (None, None)
    };
    let muted = Muted::raise(&state.sched.muted);
    let mouse = mouse(state, reflection, &names);
    if core::has_event_handlers(state, id, names.equipped) {
        core::fire_event(state, id, names.equipped, vec![mouse.map_or(Value::Nil, Value::Instance)]);
    }
    let grip = match (handle, arm) {
        (Some(handle), Some((arm, r15))) => {
            // (whose player's own tool, from its Backpack into its character: that player's client grips it)
            let owner = old.filter(|&old| super::players::backpack_holder(state, old) == Some(parent)).and_then(|old| state.dom.at(old).parent);
            let tools = &state.collection.tools;
            // (a client's rig came over the network: a loopback client holds its copy, a lone client run's stands in for one)
            let copied = tools.link.is_none();
            match (tools.server, owner) {
                // a client's own: made here in its own form, and sent to its server
                (false, Some(player)) if Some(player) == state.collection.departures.local() => {
                    let grip = make_grip(state, reflection, hooks, &names, id, handle, arm, r15, Form { network: copied, plus_zero: false });
                    if let Some(link) = state.collection.tools.link.as_ref() {
                        if sent {
                            // (its own move: the grip reaches the server with it, measured)
                            link.send(crate::loopback::Side::Client, Msg::Tool { tool: id, act: ToolAct::Grip { holder: parent, grip } });
                        } else {
                            let frame = state.sched.heartbeat_count;
                            state.collection.tools.outgoing.push((frame, id, parent, grip));
                        }
                    }
                    Some(grip)
                }
                // a loopback client's copy of the server's grip arrives; a lone client's stands in for it
                (false, _) if tools.link.is_some() => None,
                (false, _) => Some(make_grip(state, reflection, hooks, &names, id, handle, arm, r15, Form::RECEIVED)),
                // its client's grip arrives ([`grip_arrived`])
                (true, Some(player)) if tools.clients.contains(&player) => None,
                // no client: the client's grip as it would arrive
                (true, Some(_)) => Some(make_grip(state, reflection, hooks, &names, id, handle, arm, r15, Form::RECEIVED)),
                (true, None) => Some(make_grip(state, reflection, hooks, &names, id, handle, arm, r15, Form::OWN)),
            }
        }
        _ => None,
    };
    state.collection.tools.held.push(Held { tool: id, holder: parent, grip });
    drop(muted);
}

/// A loopback client's tool that came into its own character at its receive point and cannot be held there yet ([`Tools::arrived`])
fn arrived_early(state: &mut State, names: &Names, id: InstanceId, parent: InstanceId) {
    let tools = &state.collection.tools;
    if tools.link.as_ref().is_some_and(|link| link.receiving.get()) && Some(parent) == own_character(state, names) {
        state.collection.tools.arrived.push((id, parent));
    }
}

/// A loopback client's receive point ended (loopback/mod.rs receive): the tools that came into its character before what holds them
/// are equipped now that it is there (measured: a character coming back whole fires its tool's Equipped). None waiting: one check.
#[inline]
pub(crate) fn received(engine: &Engine) {
    if engine.state.borrow().collection.tools.arrived.is_empty() {
        return;
    }
    let reflection = &engine.reflection;
    let hooks = engine.hooks.borrow();
    let mut state = engine.state.borrow_mut();
    let state = &mut *state;
    for (tool, holder) in std::mem::take(&mut state.collection.tools.arrived) {
        if state.dom.get(tool).is_some_and(|instance| instance.parent == Some(holder)) && !state.collection.tools.held.iter().any(|held| held.tool == tool) {
            entered(state, reflection, &hooks, tool, None, holder, false, None);
        }
    }
}

/// What a loopback client did to its player's own tool `tool` arriving at its server on `bridge` (bridge Msg::Tool, the client's ids):
/// its grip ([`grip_arrived`]), its move, its EquipTool of a tool it does not hold, its Activate (the module's "A client's own tools")
pub(crate) fn from_client(engine: &Engine, bridge: &crate::loopback::Bridge, tool: InstanceId, act: ToolAct) {
    match act {
        ToolAct::Grip { holder, grip } => grip_arrived(engine, bridge, tool, holder, grip),
        ToolAct::Move { from, to } => client_moved(engine, bridge, tool, from, to),
        ToolAct::Equip { humanoid } => {
            let (Some(tool), Some(humanoid)) = server_ids(bridge, tool, humanoid) else { return };
            let Some((player, _)) = bridge.player.get() else { return };
            // (its own character's Humanoid, and a tool in the Workspace itself: a dropped one; one an NPC holds stays)
            let theirs = {
                let state = engine.state.borrow();
                let character = state.collection.tools.names.and_then(|names| names.character).and_then(|name| state.dom.get(player).and_then(|player| player.stored(name)));
                let dropped = state.dom.get(tool).and_then(|tool| tool.parent).is_some_and(|at| Some(at) == state.collection.departures.workspace());
                dropped && matches!(character, Some(Value::Instance(character)) if state.dom.get(humanoid).and_then(|humanoid| humanoid.parent) == Some(*character))
            };
            if theirs {
                equip_tool(engine, humanoid, Some(tool));
            }
        }
        ToolAct::Activate(on) => {
            let Some(tool) = bridge.ids.borrow().view(crate::loopback::Side::Server).to_server.get(tool) else { return };
            let mut state = engine.state.borrow_mut();
            let Some(names) = state.collection.tools.names else { return };
            let event = if on { names.activated } else { names.deactivated };
            let enabled = names.enabled.is_none_or(|enabled| state.dom.boolean(tool, enabled) != Some(false));
            if let Some(event) = event
                && enabled
                && state.dom.get(tool).is_some()
                && equipped(&state, tool)
            {
                core::fire_event(&mut state, tool, event, Vec::new());
            }
        }
    }
}

/// The server's instances of a client's `a` and `b`
fn server_ids(bridge: &crate::loopback::Bridge, a: InstanceId, b: InstanceId) -> (Option<InstanceId>, Option<InstanceId>) {
    let ids = bridge.ids.borrow();
    let ids = ids.view(crate::loopback::Side::Server);
    (ids.to_server.get(a), ids.to_server.get(b))
}

/// A client's move of its player's tool out of `from` into `to` arriving (the client's ids): the server moves it when it has the
/// tool in `from`, both its player's Backpack or character, or `to` the Workspace from the character; that client is sent no move
/// back (replicate.rs, [`Tools::moved_by`]).
fn client_moved(engine: &Engine, bridge: &crate::loopback::Bridge, tool: InstanceId, from: InstanceId, to: InstanceId) {
    let (Some(tool), Some(from), Some(to)) = ({
        let ids = bridge.ids.borrow();
        let ids = ids.view(crate::loopback::Side::Server);
        (ids.to_server.get(tool), ids.to_server.get(from), ids.to_server.get(to))
    }) else {
        return;
    };
    let Some((player, _)) = bridge.player.get() else { return };
    {
        let mut state = engine.state.borrow_mut();
        let Some(names) = state.collection.tools.names else { return };
        if state.dom.get(tool).and_then(|instance| instance.parent) != Some(from) {
            return;
        }
        let Some(player_inst) = state.dom.get(player) else { return };
        let character = names.character.and_then(|name| player_inst.stored(name)).and_then(Value::as_instance);
        // (a drop: a tool whose CanBeDropped is on, out of the character into the Workspace)
        let drop = Some(from) == character
            && Some(to) == state.collection.departures.workspace()
            && names.can_be_dropped.is_none_or(|name| state.dom.boolean(tool, name) != Some(false));
        if !drop {
            let backpack = if Some(from) == character && Some(to) == character {
                None
            } else {
                names.backpack.and_then(|class| state.dom.find_child_of_class(player, class))
            };
            let theirs = |at: InstanceId| Some(at) == backpack || Some(at) == character;
            if !(theirs(from) && theirs(to)) {
                return;
            }
        }
        state.collection.tools.from_client = Some((tool, player));
    }
    let _ = crate::lua::instance::set_parent(engine, tool, Some(to));
    engine.state.borrow_mut().collection.tools.from_client = None;
}

/// A loopback client's own grip arriving at its server on `bridge` (bridge Msg::Tool, sent by [`entered`] on the client; its ids):
/// the server's copy of it, the client's form as it crossed the network, paired with the client's (replicate.rs adopt). It comes
/// when the tool has left `holder` meanwhile too, and stays; a grip in the arm holding the handle already makes none.
pub(crate) fn grip_arrived(engine: &Engine, bridge: &crate::loopback::Bridge, tool: InstanceId, holder: InstanceId, grip: InstanceId) {
    let (Some(tool), Some(holder)) = ({
        let ids = bridge.ids.borrow();
        let ids = ids.view(crate::loopback::Side::Server);
        (ids.to_server.get(tool), ids.to_server.get(holder))
    }) else {
        return;
    };
    let reflection = &engine.reflection;
    let hooks = engine.hooks.borrow();
    let (made, arm, muted) = {
        let mut state = engine.state.borrow_mut();
        let state = &mut *state;
        let Some(names) = state.collection.tools.names else { return };
        if state.dom.get(tool).is_none() || state.dom.get(holder).is_none() {
            return;
        }
        let Some(handle) = named_child(state, reflection, tool, b"Handle", names.base_part) else { return };
        let Some(humanoid) = humanoid_of(state, reflection, &names, holder) else { return };
        let Some((arm, r15)) = arm_of(state, reflection, &names, holder, humanoid) else { return };
        if grip_in(state, &names, arm, handle).is_some() {
            return;
        }
        let muted = Muted::raise(&state.sched.muted);
        (new_grip(state, reflection, &names, tool, handle, arm, r15, Form::RECEIVED), arm, muted)
    };
    crate::loopback::replicate::adopt(engine, bridge, made, grip);
    let mut state = engine.state.borrow_mut();
    let _ = core::set_parent(&mut state, reflection, &hooks, made, Some(arm));
    if let Some(held) = state.collection.tools.held.iter_mut().find(|held| held.tool == tool && held.holder == holder && held.grip.is_none()) {
        held.grip = Some(made);
    }
    drop(muted);
}

/// Whether `signal` is the Equipped of a tool equipped now (one check while none is)
fn equipped_signal(state: &State, signal: crate::signal::SignalId) -> Option<Names> {
    let tools = &state.collection.tools;
    if tools.held.is_empty() {
        return None;
    }
    let names = tools.names?;
    tools
        .held
        .iter()
        .any(|held| state.dom.get(held.tool).and_then(|tool| tool.cold().signals.as_deref()).and_then(|signals| signals.event(names.equipped)) == Some(signal))
        .then_some(names)
}

/// A connection made to a `Tool.Equipped` signal while at least one tool is equipped (lua/types.rs Connect and Once):
/// Equipped of a tool equipped now calls it once, with the Mouse, at the next resumption point.
#[inline(never)]
pub(crate) fn connected_in_state(state: &mut State, reflection: &Reflection, signal: crate::signal::SignalId, connection: crate::signal::ConnectionId) {
    let target = crate::scheduler::JobTarget::Handler { connection, kind: crate::scheduler::DispatchKind::Signal(crate::cost::SignalKind::Unmeasured) };
    let (_, resume) = crate::cost::signal_costs(crate::cost::SignalKind::Unmeasured);
    let _ = replay_in_state(state, reflection, signal, target, resume);
}

/// A thread about to wait on a `Tool.Equipped` signal while at least one tool is equipped (lua/types.rs Wait):
/// Equipped of a tool equipped now resumes it at the next resumption point, with the Mouse, and the thread is taken;
/// any other comes back to wait as before.
#[inline(never)]
pub(crate) fn waiting_in_state(state: &mut State, reflection: &Reflection, signal: crate::signal::SignalId, thread: LuaThread) -> Option<LuaThread> {
    replay_in_state(state, reflection, signal, crate::scheduler::JobTarget::Thread(thread), crate::cost::RESUMED_SIGNAL_WAIT).err()
}

/// Equipped of a tool equipped now, for one handler or waiting thread: queued at the next resumption point with the Mouse (Ok); any
/// other signal hands the target back (a thread to wait as before)
fn replay_in_state(state: &mut State, reflection: &Reflection, signal: crate::signal::SignalId, target: crate::scheduler::JobTarget, resume: f64) -> Result<(), LuaThread> {
    let Some(names) = equipped_signal(state, signal) else {
        return match target {
            crate::scheduler::JobTarget::Thread(thread) => Err(thread),
            _ => Ok(()),
        };
    };
    let muted = Muted::raise(&state.sched.muted);
    let mouse = mouse(state, reflection, &names);
    state.sched.defer_handler(target, vec![mouse.map_or(Value::Nil, Value::Instance)], resume, signal);
    drop(muted);
    Ok(())
}

/// The Mouse an Equipped event passes (a Mouse on a server, a PlayerMouse on a client), made at the first, kept for the run
fn mouse(state: &mut State, reflection: &Reflection, names: &Names) -> Option<InstanceId> {
    if let Some(mouse) = state.collection.tools.mouse.filter(|&mouse| state.dom.get(mouse).is_some()) {
        return Some(mouse);
    }
    let made = core::create_named(state, reflection, names.mouse?, "Instance");
    state.dom.at_mut(made).set_flag(crate::dom::flags::PARENT_LOCKED, true);
    state.dom.pin(made);
    state.collection.tools.mouse = Some(made);
    Some(made)
}

/// How a grip's C0 reads where it is: an R15 attachment's CFrame in the network's form (`network`: the copy of a rig that crossed the
/// network), the quarter turn's last zero +0 (`plus_zero`: a grip that crossed it)
#[derive(Clone, Copy)]
struct Form {
    network: bool,
    plus_zero: bool,
}

impl Form {
    /// As the side that makes it from its own rig holds it
    const OWN: Form = Form { network: false, plus_zero: false };
    /// A client's grip as its server has it, or a server's as its client has it
    const RECEIVED: Form = Form { network: true, plus_zero: true };
}

/// The RightGrip Weld holding `handle` in `arm` ([`new_grip`]), in place
#[allow(clippy::too_many_arguments)]
fn make_grip(state: &mut State, reflection: &Reflection, hooks: &Hooks, names: &Names, tool: InstanceId, handle: InstanceId, arm: InstanceId, r15: bool, form: Form) -> InstanceId {
    let grip = new_grip(state, reflection, names, tool, handle, arm, r15, form);
    let _ = core::set_parent(state, reflection, hooks, grip, Some(arm));
    grip
}

/// The RightGrip Weld holding `handle` in `arm`, not yet in it: C0 an R15 arm's RightGripAttachment's CFrame, else the arm's grip
/// point turned a quarter about X (R6 0,-1,0 whatever its attachments, R15 0,-0.2,0), its zeros signed as the side that makes it
/// holds them (1 0 -0 / 0 0 1 / 0 -1 -0) or, for a grip that crossed the network, 0 last ([`Form`])
#[allow(clippy::too_many_arguments)]
fn new_grip(state: &mut State, reflection: &Reflection, names: &Names, tool: InstanceId, handle: InstanceId, arm: InstanceId, r15: bool, form: Form) -> InstanceId {
    use rbx_dom_weak::types::{self as dom, Variant};
    // (an R15 hand's RightGripAttachment, as the side that makes the grip holds it: a client's copy of it crossed the network, its
    // rotation in the network's form, measured on the default R15 rig: tools/parity/probes/loopback/character_r15.luau)
    let at = if r15 { named_child(state, reflection, arm, b"RightGripAttachment", names.attachment).and_then(|attachment| state.dom.raw_get(attachment, names.cframe).cloned()) } else { None };
    let at = match at {
        Some(Value::Dom(variant)) if form.network => match variant.as_ref() {
            Variant::CFrame(cframe) => Some(Value::Dom(Rc::new(Variant::CFrame(crate::project::received::replicated_cframe(cframe, false))))),
            _ => Some(Value::Dom(variant)),
        },
        other => other,
    };
    let c0 = at.unwrap_or_else(|| {
        let last = if form.plus_zero { 0.0 } else { -0.0 };
        let turned = dom::Matrix3::new(dom::Vector3::new(1.0, 0.0, -0.0), dom::Vector3::new(0.0, 0.0, 1.0), dom::Vector3::new(0.0, -1.0, last));
        let y = if r15 { -0.2 } else { -1.0 };
        Value::Dom(Rc::new(Variant::CFrame(dom::CFrame::new(dom::Vector3::new(0.0, y, 0.0), turned))))
    });
    let c1 = state.dom.raw_get(tool, names.grip).cloned().unwrap_or_else(|| Value::Dom(Rc::new(Variant::CFrame(dom::CFrame::new(dom::Vector3::new(0.0, 0.0, 0.0), dom::Matrix3::identity())))));
    let grip = core::create_named(state, reflection, names.weld, "RightGrip");
    core::raw_set_silent(state, reflection, grip, names.c0, c0);
    core::raw_set_silent(state, reflection, grip, names.c1, c1);
    core::raw_set_silent(state, reflection, grip, names.part0, Value::Instance(arm));
    core::raw_set_silent(state, reflection, grip, names.part1, Value::Instance(handle));
    grip
}

/// Whether `tool` is equipped now (Tool:Activate and Deactivate, services.luau)
pub(crate) fn equipped(state: &State, tool: InstanceId) -> bool {
    state.collection.tools.held.iter().any(|held| held.tool == tool)
}

/// Tool:Activate / Deactivate (services.luau): `event` on the tool when it is equipped and enabled, and on a loopback server on the
/// client's copy too. Returns whether it fired.
pub(crate) fn activate(engine: &Engine, tool: InstanceId, event: &str) -> bool {
    let mut state = engine.state.borrow_mut();
    let names = state.collection.tools.names;
    let event = match (event, names) {
        ("Activated", Some(n)) => n.activated,
        ("Deactivated", Some(n)) => n.deactivated,
        _ => engine.reflection.name_id(event),
    };
    let Some(event) = event else { return false };
    let enabled = names.and_then(|n| n.enabled).is_none_or(|enabled| state.dom.boolean(tool, enabled) != Some(false));
    if !enabled || !equipped(&state, tool) {
        return false;
    }
    core::fire_event(&mut state, tool, event, Vec::new());
    crate::loopback::remotes::fire_on_copies(engine, &mut state, tool, event, Vec::new());
    // (a loopback client's: its server's tool fires it too, when equipped there)
    if let (Some(link), Some(names)) = (state.collection.tools.link.as_ref(), names) {
        link.send(crate::loopback::Side::Client, Msg::Tool { tool, act: ToolAct::Activate(Some(event) == names.activated) });
    }
    true
}

/// MouseButton1 pressed (`begin`) or released for the local player's tool (context_actions::deliver): Activated, unless the tool is
/// ManualActivationOnly, or Deactivated, as [`activate`] fires them (an enabled, equipped tool; a loopback client's server hears it)
pub(crate) fn clicked(engine: &Engine, tool: InstanceId, begin: bool) {
    if begin {
        let state = engine.state.borrow();
        let manual = state.collection.tools.names.and_then(|names| names.manual_activation_only);
        if manual.is_some_and(|manual| state.dom.boolean(tool, manual) == Some(true)) {
            return;
        }
    }
    activate(engine, tool, if begin { "Activated" } else { "Deactivated" });
}

/// The Backpack of the player whose character `holder` is, while `holder` is in the DataModel
fn backpack_of_in(state: &State, names: &Names, holder: InstanceId) -> Option<InstanceId> {
    if !in_data_model(state, holder) {
        return None;
    }
    let (player_class, players_class, backpack, character) = (names.player?, names.players?, names.backpack?, names.character?);
    if let Some(local) = state.collection.departures.local()
        && let Some(player) = state.dom.get(local)
        && player.class == player_class
        && matches!(player.stored(character), Some(Value::Instance(held)) if *held == holder)
        && player.parent.is_some_and(|p| state.dom.at(p).class == players_class && state.dom.at(p).parent == state.collection.game)
    {
        return state.dom.find_child_of_class(local, backpack);
    }
    let players = state.collection.game.and_then(|game| state.dom.find_child_of_class(game, players_class))?;
    let player = state.dom.at(players).children.iter().copied().find(|&child| {
        let inst = state.dom.at(child);
        inst.class == player_class && matches!(inst.stored(character), Some(Value::Instance(held)) if *held == holder)
    })?;
    state.dom.find_child_of_class(player, backpack)
}

/// Collects the Tools under `holder` (inline for up to 4) and its player's Backpack only when at least one Tool is found.
fn collect_held_tools(state: &State, names: &Names, holder: InstanceId) -> ([InstanceId; 4], usize, Option<Vec<InstanceId>>, Option<InstanceId>) {
    let mut inline = [InstanceId { index: 0, generation: 0 }; 4];
    let mut count = 0usize;
    let mut extra: Option<Vec<InstanceId>> = None;
    for &child in state.dom.at(holder).children.iter() {
        if is_tool(state, names, child) {
            if let Some(vec) = extra.as_mut() {
                vec.push(child);
            } else if count < inline.len() {
                inline[count] = child;
                count += 1;
            } else {
                let mut vec = Vec::with_capacity(8);
                vec.extend_from_slice(&inline);
                vec.push(child);
                extra = Some(vec);
            }
        }
    }
    let backpack = if count > 0 { backpack_of_in(state, names, holder) } else { None };
    (inline, count, extra, backpack)
}

fn move_unequipped(engine: &Engine, inline: &[InstanceId; 4], count: usize, extra: Option<Vec<InstanceId>>, backpack: Option<InstanceId>) {
    if count == 0 {
        return;
    }
    let tools: &[InstanceId] = match extra.as_deref() {
        Some(vec) => vec,
        None => &inline[..count],
    };
    for &tool in tools {
        let _ = crate::lua::instance::set_parent(engine, tool, backpack);
    }
}

/// Humanoid:UnequipTools: the Tools of the Humanoid's model, in child order, into the Backpack of the player whose character it is
/// while the model is in the DataModel; any other model's go to nil (measured: an NPC's in the Workspace or out of the DataModel, a
/// character out of it; one in ReplicatedStorage or ServerStorage finds its player)
pub(crate) fn unequip_tools(engine: &Engine, humanoid: InstanceId) {
    let (inline, count, extra, backpack) = {
        let state = engine.state.borrow();
        let Some(names) = state.collection.tools.names else { return };
        let Some(holder) = state.dom.get(humanoid).and_then(|instance| instance.parent) else { return };
        collect_held_tools(&state, &names, holder)
    };
    move_unequipped(engine, &inline, count, extra, backpack);
}

/// Humanoid:EquipTool: anything but a Tool is nothing; a Tool goes into the Humanoid's model after UnequipTools ([`unequip_tools`])
pub(crate) fn equip_tool(engine: &Engine, humanoid: InstanceId, tool: Option<InstanceId>) {
    let Some(tool) = tool else { return };
    let (holder, inline, count, extra, backpack) = {
        let state = engine.state.borrow();
        let Some(names) = state.collection.tools.names else { return };
        let Some(holder) = state.dom.get(humanoid).and_then(|instance| instance.parent) else { return };
        if state.dom.get(tool).is_none() || !is_tool(&state, &names, tool) {
            return;
        }
        // (a loopback client's EquipTool of a tool in the Workspace for its own character: its server equips it (a dropped one), the
        // client moves nothing itself; measured)
        if let Some(link) = state.collection.tools.link.as_ref()
            && Some(holder) == own_character(&state, &names)
            && state.dom.at(tool).parent.is_some_and(|at| at != holder && in_workspace(&state, at) && state.collection.departures.workspace().is_some())
        {
            let ids = link.ids.borrow();
            let asked = ids.to_server.get(tool).is_some() && ids.to_server.get(humanoid).is_some();
            drop(ids);
            if asked {
                link.send(crate::loopback::Side::Client, Msg::Tool { tool, act: ToolAct::Equip { humanoid } });
            }
            return;
        }
        let (inline, count, extra, backpack) = collect_held_tools(&state, &names, holder);
        (holder, inline, count, extra, backpack)
    };
    move_unequipped(engine, &inline, count, extra, backpack);
    let _ = crate::lua::instance::set_parent(engine, tool, Some(holder));
}

/// The Lua side: R.ToolEquipped, R.ToolActivate, R.EquipTool, R.UnequipTools (lua/stubs.rs gives them to services.luau)
pub(crate) fn functions(lua: &Lua, engine: &Rc<Engine>, r: &LuaTable) -> LuaResult<()> {
    let id_of = |value: &LuaValue| crate::lua::instance_id(value).ok_or_else(|| LuaError::runtime("an Instance expected"));
    let e = engine.clone();
    r.set("ToolEquipped", crate::lua::lua_fn(lua, move |_, tool: LuaValue| Ok(equipped(&e.state.borrow(), id_of(&tool)?)))?)?;
    let e = engine.clone();
    r.set("ToolActivate", crate::lua::lua_fn(lua, move |_, (tool, event): (LuaValue, String)| Ok(activate(&e, id_of(&tool)?, &event)))?)?;
    let e = engine.clone();
    r.set(
        "EquipTool",
        crate::lua::lua_fn(lua, move |_, (humanoid, tool): (LuaValue, LuaValue)| {
            equip_tool(&e, id_of(&humanoid)?, crate::lua::instance_id(&tool));
            Ok(())
        })?,
    )?;
    let e = engine.clone();
    r.set(
        "UnequipTools",
        crate::lua::lua_fn(lua, move |_, humanoid: LuaValue| {
            unequip_tools(&e, id_of(&humanoid)?);
            Ok(())
        })?,
    )?;
    Ok(())
}

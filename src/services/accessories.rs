//! Accessories joined to their character: what a server does when an Accessory (any Accoutrement) comes into a character in the
//! Workspace, and what either side does when a character comes into the Workspace holding accessories. Measured in Roblox 0.747, a
//! server and a playing client (script identity 2, Workspace.SignalBehavior Deferred), two takes of each alike, with rigs built by
//! the probes and Players:CreateHumanoidModelFromDescriptionAsync's (tools/parity/probes/humanoid_accessories.luau,
//! humanoid_accessory_welds.luau, humanoid_accessory_match.luau):
//!
//! - **When.** A server joins an accessory as it comes into a model that holds a Humanoid while that model is in the Workspace (by
//!   Humanoid:AddAccessory or a Parent write alike), at once: the joint is there when the call returns. A client does not; its server's
//!   joint reaches it. Either side joins the accessories a character holds as the character comes into the Workspace (a model that
//!   holds a Humanoid, the moved instance or in it). Out of the Workspace nothing is joined. An instance a loopback client takes from
//!   its server is not joined again: its server's joint comes with it.
//! - **The Handle.** The accessory's child named Handle that is a BasePart; without one nothing happens. A server's Accessory (not
//!   a plain Accoutrement) that comes in gets an `OriginalSize` Vector3Value in its Handle holding the Handle's Size (kept when there is one), in a Folder that
//!   holds a Humanoid too, and with nothing to join it to; one that comes in with its character gets it only on an R15 Humanoid.
//! - **The match.** The character's parts are its BasePart descendants outside any accessory, in the order GetDescendants gives
//!   them, and the first part holding an Attachment (a direct child) named as one of the Handle's Attachments is the match; within
//!   that part, the attachment it holds last of those. An attachment in a Folder, or in another accessory's Handle, is no match.
//! - **The joint.** On an R15 Humanoid a RigidConstraint named `AccessoryRigidConstraint` in the Handle, Attachment0 the Handle's
//!   attachment and Attachment1 the character's; else a Weld named `AccessoryWeld` in the Handle, Part0 the Handle, Part1 the
//!   character's part, C0 and C1 the two attachments' CFrames (an R15 Humanoid in a place whose AvatarJointUpgrade is off was not
//!   measured). Without a match, a Weld named `HeadWeld` in the character's Head: Part0 the Head, Part1 the Handle, C0 (0, 0.5, 0)
//!   whatever the Head's size, C1 the accessory's AttachmentPoint; without a Head too, none. Only a model's accessory is joined (one
//!   in a Folder that holds a Humanoid is not). A joint the accessory had (an `AccessoryWeld` or `AccessoryRigidConstraint` in its
//!   Handle, the Head's `HeadWeld` holding it) is destroyed first. The Handle's CanCollide turns off when it is joined; Anchored,
//!   Massless and the rest stay. The joints then place it (world/joints.rs).
//! - **R15 sizes.** On an R15 Humanoid an Accessory's Handle takes the body's scales as it is joined: its Size is (OriginalSize * factor) *
//!   axes and each of its attachments' positions (their position * factor) * axes, where factor is the matched part's body factor
//!   (lua/rigs.luau BodyFactor: its kind's measured Normal and Slender from the Humanoid's BodyTypeScale and BodyProportionScale,
//!   clamped to 0..1) and axes its scales (HeadScale on each axis for the Head, else BodyWidthScale, BodyHeightScale,
//!   BodyDepthScale); a part of no kind, and the HeadWeld, factor 1 and the body's axes. A scale value the Humanoid lacks reads as
//!   none (BodyTypeScale and BodyProportionScale 0, the others 1). A later scale write does not size it again.
//! - **Leaving.** An accessory that leaves a model holding a Humanoid loses those joints, either side; one that goes out of the
//!   Workspace (to nil) turns CanCollide on again, one dropped in the Workspace keeps it off.
//!
//! Not emulated: the TouchInterest a server gives an accessory's Handle in the Workspace (a dropped hat is picked up by touch) and
//! the joint a server makes and replaces as the accessory comes in (DescendantAdded hears two AccessoryWelds and a TouchInterest
//! there; one AccessoryWeld stays), and a client's joining of its own accessories at a scale write.
//!
//! The engine's own step: the call that moved the accessory pays for the move; what is made here is not priced.

use std::rc::Rc;

use rbx_dom_weak::types::{self as dom, Variant};

use crate::{ClassId, Hooks, InstanceId, NameId, Reflection, State, instance as core, reflection::EnumItemId, scheduler::Muted, value::Value};

/// Interned ids the joins read and write
#[derive(Clone, Copy)]
pub(crate) struct Names {
    accoutrement: ClassId,
    /// Accessory, the one class that keeps an OriginalSize and takes an R15 body's scales
    accessory: Option<ClassId>,
    /// The classes an accessory is of (the dom counts each exactly): Accoutrement, Accessory, Hat
    kinds: [Option<ClassId>; 3],
    humanoid: ClassId,
    model: ClassId,
    base_part: ClassId,
    attachment: ClassId,
    joint: ClassId,
    weld: ClassId,
    rigid: ClassId,
    vector3_value: ClassId,
    number_value: Option<ClassId>,
    part0: NameId,
    part1: NameId,
    c0: NameId,
    c1: NameId,
    attachment0: NameId,
    attachment1: NameId,
    cframe: NameId,
    size: NameId,
    value: NameId,
    can_collide: NameId,
    attachment_point: NameId,
    rig_type: NameId,
    r15: Option<EnumItemId>,
}

/// The joins' state: the names, and whether the run is a server's (only a server joins an accessory that comes in)
#[derive(Default)]
pub(crate) struct Accessories {
    names: Option<Names>,
    server: bool,
}

pub(crate) fn install(state: &mut State, reflection: &Reflection, server: bool) {
    let class = |name| reflection.class_id(name);
    let name = |name| reflection.name_id(name);
    let (Some(accoutrement), Some(humanoid), Some(model), Some(base_part), Some(attachment), Some(joint), Some(weld), Some(rigid), Some(vector3_value)) = (
        class("Accoutrement"),
        class("Humanoid"),
        class("Model"),
        class("BasePart"),
        class("Attachment"),
        class("JointInstance"),
        class("Weld"),
        class("RigidConstraint"),
        class("Vector3Value"),
    ) else {
        return;
    };
    let (Some(part0), Some(part1), Some(c0), Some(c1), Some(attachment0), Some(attachment1), Some(cframe), Some(size), Some(value), Some(can_collide), Some(attachment_point), Some(rig_type)) = (
        name("Part0"),
        name("Part1"),
        name("C0"),
        name("C1"),
        name("Attachment0"),
        name("Attachment1"),
        name("CFrame"),
        name("Size"),
        name("Value"),
        name("CanCollide"),
        name("AttachmentPoint"),
        name("RigType"),
    ) else {
        return;
    };
    let kinds = [Some(accoutrement), class("Accessory"), class("Hat")];
    // (counted from now on, so a move can tell at once that no accessory exists)
    for kind in kinds.into_iter().flatten() {
        state.dom.count_of_class(kind);
    }
    state.collection.accessories = Accessories {
        names: Some(Names {
            accoutrement,
            accessory: class("Accessory"),
            kinds,
            humanoid,
            model,
            base_part,
            attachment,
            joint,
            weld,
            rigid,
            vector3_value,
            number_value: class("NumberValue"),
            part0,
            part1,
            c0,
            c1,
            attachment0,
            attachment1,
            cframe,
            size,
            value,
            can_collide,
            attachment_point,
            rig_type,
            r15: reflection.enum_item("HumanoidRigType", "R15"),
        }),
        server,
    };
}

/// How an accessory came to be joined: it came into its character (a server's), or its character came into the Workspace
#[derive(Clone, Copy, PartialEq)]
enum Path {
    CameIn,
    WithCharacter,
}

/// `id` moved from its old parent to its new one, `parents` (instance.rs reparent, at its end); `chains` are the old and new parent's
/// ancestors, nearest first, each parent included
#[inline]
pub(crate) fn moved(state: &mut State, reflection: &Reflection, hooks: &Hooks, id: InstanceId, parents: [Option<InstanceId>; 2], chains: [&[InstanceId]; 2]) {
    let Some(names) = state.collection.accessories.names else { return };
    // (no accessory anywhere: one class count each)
    if names.kinds.iter().flatten().all(|&kind| state.dom.tracked_count(kind) == 0) {
        return;
    }
    moved_with(state, reflection, hooks, &names, id, parents, chains);
}

#[inline(never)]
fn moved_with(state: &mut State, reflection: &Reflection, hooks: &Hooks, names: &Names, id: InstanceId, [old, new]: [Option<InstanceId>; 2], [old_chain, new_chain]: [&[InstanceId]; 2]) {
    let Some(workspace) = state.collection.departures.workspace() else { return };
    let (was_placed, placed) = (old_chain.contains(&workspace), new_chain.contains(&workspace));
    let _muted = Muted::raise(&state.sched.muted);
    if is_a(state, reflection, id, names.accoutrement) {
        if let Some(old) = old.filter(|&old| state.dom.get(old).is_some() && humanoid_of(state, reflection, names, old).is_some()) {
            let handle = handle_of(state, reflection, names, id);
            if let Some(handle) = handle
                && unjoin(state, reflection, hooks, names, handle, old)
                && !placed
            {
                core::raw_set(state, reflection, hooks, handle, names.can_collide, Value::Bool(true));
            }
        }
        if let Some(new) = new
            && placed
            && state.collection.accessories.server
            && let Some(humanoid) = humanoid_of(state, reflection, names, new)
        {
            join(state, reflection, hooks, names, id, (new, humanoid), Path::CameIn);
        }
        return;
    }
    // (a subtree coming into the Workspace: each character in it joins the accessories it holds; a loopback client's copies come with
    // their server's joints)
    if !placed || was_placed || state.dom.at(id).children.is_empty() || state.collection.tools.receiving() {
        return;
    }
    let mut found: Vec<(InstanceId, InstanceId, InstanceId)> = Vec::new();
    for kind in names.kinds.into_iter().flatten() {
        if state.dom.tracked_count(kind) == 0 {
            continue;
        }
        for accessory in state.dom.instances_of_class(kind) {
            let Some(holder) = state.dom.at(accessory).parent else { continue };
            if (holder == id || state.dom.is_descendant_of(holder, id)) && is_a(state, reflection, holder, names.model)
                && let Some(humanoid) = humanoid_of(state, reflection, names, holder)
            {
                found.push((accessory, holder, humanoid));
            }
        }
    }
    // (character by character, in the order they were made, each one's accessories in its children's order)
    found.sort_by_key(|&(accessory, holder, _)| (state.dom.at(holder).serial, state.dom.at(holder).children.iter().position(|&child| child == accessory)));
    for (accessory, holder, humanoid) in found {
        join(state, reflection, hooks, names, accessory, (holder, humanoid), Path::WithCharacter);
    }
}

#[inline]
fn is_a(state: &State, reflection: &Reflection, id: InstanceId, class: ClassId) -> bool {
    let own = state.dom.at(id).class;
    own == class || reflection.class(own).is_a(class)
}

/// The Humanoid `holder` holds: its first child that is one
fn humanoid_of(state: &State, reflection: &Reflection, names: &Names, holder: InstanceId) -> Option<InstanceId> {
    state.dom.at(holder).children.iter().copied().find(|&child| is_a(state, reflection, child, names.humanoid))
}

/// The accessory's Handle: its first child named Handle, when that is a BasePart
fn handle_of(state: &State, reflection: &Reflection, names: &Names, accessory: InstanceId) -> Option<InstanceId> {
    state.dom.find_child(accessory, b"Handle").filter(|&handle| is_a(state, reflection, handle, names.base_part))
}

fn cframe_of(state: &State, id: InstanceId, name: NameId) -> dom::CFrame {
    match state.dom.raw_get(id, name) {
        Some(Value::Dom(variant)) => match variant.as_ref() {
            Variant::CFrame(cframe) => *cframe,
            _ => dom::CFrame::new(dom::Vector3::new(0.0, 0.0, 0.0), dom::Matrix3::identity()),
        },
        _ => dom::CFrame::new(dom::Vector3::new(0.0, 0.0, 0.0), dom::Matrix3::identity()),
    }
}

fn cframe_value(cframe: dom::CFrame) -> Value {
    Value::Dom(Rc::new(Variant::CFrame(cframe)))
}

fn vector_of(state: &State, id: InstanceId, name: NameId) -> Option<dom::Vector3> {
    match state.dom.raw_get(id, name) {
        Some(Value::Vector3(vector)) => Some(*vector),
        _ => None,
    }
}

/// The joints `handle` has with the character `holder` ([`join`]'s): its children `AccessoryWeld` (a JointInstance) and
/// `AccessoryRigidConstraint` (a RigidConstraint), and the holder's Head's `HeadWeld` holding it. Destroys them; returns whether
/// there were any.
fn unjoin(state: &mut State, reflection: &Reflection, hooks: &Hooks, names: &Names, handle: InstanceId, holder: InstanceId) -> bool {
    let mut gone: Vec<InstanceId> = state
        .dom
        .at(handle)
        .children
        .iter()
        .copied()
        .filter(|&child| {
            let name = state.dom.at(child).name.as_bytes();
            (name == b"AccessoryWeld" && is_a(state, reflection, child, names.joint)) || (name == b"AccessoryRigidConstraint" && is_a(state, reflection, child, names.rigid))
        })
        .collect();
    if let Some(head) = state.dom.find_child(holder, b"Head") {
        gone.extend(state.dom.at(head).children.iter().copied().filter(|&child| {
            state.dom.at(child).name.as_bytes() == b"HeadWeld"
                && is_a(state, reflection, child, names.joint)
                && state.dom.raw_get(child, names.part1).and_then(Value::as_instance) == Some(handle)
        }));
    }
    let any = !gone.is_empty();
    for joint in gone {
        super::players::destroy_tree(state, reflection, hooks, joint);
    }
    any
}

/// The character's attachment that meets one of the Handle's: (the Handle's attachment, the character's, its part)
fn matched(state: &State, reflection: &Reflection, names: &Names, holder: InstanceId, handle: InstanceId) -> Option<(InstanceId, InstanceId, InstanceId)> {
    let own: Vec<InstanceId> = state.dom.at(handle).children.iter().copied().filter(|&child| is_a(state, reflection, child, names.attachment)).collect();
    if own.is_empty() {
        return None;
    }
    // (the character's BasePart descendants in GetDescendants' order, an accessory's subtree left out)
    let mut stack: Vec<InstanceId> = state.dom.at(holder).children.iter().rev().copied().collect();
    while let Some(node) = stack.pop() {
        if is_a(state, reflection, node, names.accoutrement) {
            continue;
        }
        if is_a(state, reflection, node, names.base_part) {
            for &attachment in state.dom.at(node).children.iter().rev() {
                if !is_a(state, reflection, attachment, names.attachment) {
                    continue;
                }
                let name = state.dom.at(attachment).name.as_bytes();
                if let Some(&mine) = own.iter().find(|&&mine| state.dom.at(mine).name.as_bytes() == name) {
                    return Some((mine, attachment, node));
                }
            }
        }
        stack.extend(state.dom.at(node).children.iter().rev().copied());
    }
    None
}

/// The body factor of a part of `kind` (lua/rigs.luau SCALING and BodyFactor, in float32 as Luau's vectors compute it):
/// { Normal, Slender }, measured at BodyTypeScale 1 with ProportionScale 0 and 1. An accessory's Head factor is the same on X as on Z
/// (the body's Head is a float step apart there): the seven Handle sizes humanoid_accessory_welds.luau and humanoid_accessory_match.luau
/// measured, default and scaled bodies, are (OriginalSize * factor) * axes to the float32 bit only so.
const SCALING: [(&str, [f64; 3], [f64; 3]); 9] = [
    ("Head", [0.942, 0.942, 0.942], [0.8962892293930054, 0.942, 0.8962892293930054]),
    ("UpperTorso", [1.033, 1.309, 1.14], [0.905346155166626, 1.204231858253479, 1.0133333206176758]),
    ("LowerTorso", [1.033, 1.309, 1.14], [0.9856870174407959, 1.0046048164367676, 1.0133333206176758]),
    ("UpperArm", [1.129, 1.342, 1.132], [1.0035555362701416, 1.2079209089279175, 1.0062222480773926]),
    ("LowerArm", [1.129, 1.342, 1.132], [1.0035555362701416, 1.2079209089279175, 1.0062222480773926]),
    ("Hand", [1.066, 1.174, 1.231], [0.9475555419921875, 1.174, 1.0942221879959106]),
    ("UpperLeg", [1.023, 1.506, 1.023], [0.9761450886726379, 1.4009301662445068, 0.909333348274231]),
    ("LowerLeg", [1.023, 1.506, 1.023], [0.9761450886726379, 1.3005181550979614, 0.909333348274231]),
    ("Foot", [1.079, 1.267, 1.129], [1.0295801162719727, 1.1332736015319824, 1.0035555362701416]),
];

/// A body part's kind by its name (rigs.luau KindOf): Head, or the kind its name ends with
fn kind_of(name: &[u8]) -> Option<usize> {
    if name == b"Head" {
        return Some(0);
    }
    SCALING.iter().skip(1).position(|(kind, _, _)| name.ends_with(kind.as_bytes())).map(|index| index + 1)
}

fn body_factor(kind: usize, body_type: f32, proportion: f32) -> [f32; 3] {
    let (_, normal, slender) = SCALING[kind];
    // (Vector3.new's floats; each operation rounded to float32, as Luau's vectors are)
    std::array::from_fn(|axis| {
        let (normal, slender) = (normal[axis] as f32, slender[axis] as f32);
        1.0 + body_type * ((normal + proportion * (slender - normal)) - 1.0)
    })
}

/// The Humanoid's scale value `name`, `missing` without one
fn scale_value(state: &State, names: &Names, humanoid: InstanceId, name: &[u8], missing: f64) -> f64 {
    state
        .dom
        .find_child(humanoid, name)
        .filter(|&value| Some(state.dom.at(value).class) == names.number_value)
        .and_then(|value| state.dom.number(value, names.value))
        .unwrap_or(missing)
}

/// Joins `accessory` to the character `holder` (whose Humanoid is `humanoid`) as the module's rules say
fn join(state: &mut State, reflection: &Reflection, hooks: &Hooks, names: &Names, accessory: InstanceId, (holder, humanoid): (InstanceId, InstanceId), path: Path) {
    let Some(handle) = handle_of(state, reflection, names, accessory) else { return };
    let r15 = names.r15.is_some_and(|r15| matches!(state.dom.raw_get(humanoid, names.rig_type), Some(Value::EnumItem(item)) if *item == r15));
    // (an Accessory's alone: a plain Accoutrement gets none, measured)
    let sized = names.accessory.is_some_and(|class| is_a(state, reflection, accessory, class));
    let original = if sized && (path == Path::CameIn || r15) { Some(original_size(state, reflection, hooks, names, handle)) } else { None };
    if !is_a(state, reflection, holder, names.model) {
        return;
    }
    let found = matched(state, reflection, names, holder, handle);
    let head = if found.is_none() { state.dom.find_child(holder, b"Head").filter(|&head| is_a(state, reflection, head, names.base_part)) } else { None };
    if found.is_none() && head.is_none() {
        return;
    }
    unjoin(state, reflection, hooks, names, handle, holder);
    if r15 && sized {
        let original = original.unwrap_or_else(|| vector_of(state, handle, names.size).unwrap_or(dom::Vector3::new(1.0, 1.0, 1.0)));
        resize(state, reflection, hooks, names, (handle, humanoid), (original, found.map(|(_, _, part)| part)));
    }
    let made = match found {
        Some((mine, theirs, _)) if r15 => {
            let rigid = core::create_named(state, reflection, names.rigid, "AccessoryRigidConstraint");
            core::raw_set_silent(state, reflection, rigid, names.attachment0, Value::Instance(mine));
            core::raw_set_silent(state, reflection, rigid, names.attachment1, Value::Instance(theirs));
            (rigid, handle)
        }
        Some((mine, theirs, part)) => {
            let weld = core::create_named(state, reflection, names.weld, "AccessoryWeld");
            let (c0, c1) = (cframe_of(state, mine, names.cframe), cframe_of(state, theirs, names.cframe));
            core::raw_set_silent(state, reflection, weld, names.c0, cframe_value(c0));
            core::raw_set_silent(state, reflection, weld, names.c1, cframe_value(c1));
            core::raw_set_silent(state, reflection, weld, names.part0, Value::Instance(handle));
            core::raw_set_silent(state, reflection, weld, names.part1, Value::Instance(part));
            (weld, handle)
        }
        None => {
            let head = head.expect("a Head without a match");
            let weld = core::create_named(state, reflection, names.weld, "HeadWeld");
            let top = dom::CFrame::new(dom::Vector3::new(0.0, 0.5, 0.0), dom::Matrix3::identity());
            let point = cframe_of(state, accessory, names.attachment_point);
            core::raw_set_silent(state, reflection, weld, names.c0, cframe_value(top));
            core::raw_set_silent(state, reflection, weld, names.c1, cframe_value(point));
            core::raw_set_silent(state, reflection, weld, names.part0, Value::Instance(head));
            core::raw_set_silent(state, reflection, weld, names.part1, Value::Instance(handle));
            (weld, head)
        }
    };
    core::raw_set(state, reflection, hooks, handle, names.can_collide, Value::Bool(false));
    let _ = core::set_parent(state, reflection, hooks, made.0, Some(made.1));
}

/// The Handle's `OriginalSize` (a Vector3Value child), made from its Size when it has none
fn original_size(state: &mut State, reflection: &Reflection, hooks: &Hooks, names: &Names, handle: InstanceId) -> dom::Vector3 {
    if let Some(kept) = state.dom.find_child(handle, b"OriginalSize").filter(|&kept| state.dom.at(kept).class == names.vector3_value) {
        return vector_of(state, kept, names.value).unwrap_or(dom::Vector3::new(0.0, 0.0, 0.0));
    }
    let size = vector_of(state, handle, names.size).unwrap_or(dom::Vector3::new(1.0, 1.0, 1.0));
    let kept = core::create_named(state, reflection, names.vector3_value, "OriginalSize");
    core::raw_set_silent(state, reflection, kept, names.value, Value::Vector3(size));
    let _ = core::set_parent(state, reflection, hooks, kept, Some(handle));
    size
}

/// An R15 body's Handle sized by its scales: (OriginalSize * factor) * axes, each attachment's position (position * factor) * axes;
/// `part` the character's part it is joined to (none for the HeadWeld)
fn resize(state: &mut State, reflection: &Reflection, hooks: &Hooks, names: &Names, (handle, humanoid): (InstanceId, InstanceId), (original, part): (dom::Vector3, Option<InstanceId>)) {
    let scale = |name: &[u8], missing: f64| scale_value(state, names, humanoid, name, missing);
    let (body_type, proportion) = (scale(b"BodyTypeScale", 0.0).clamp(0.0, 1.0) as f32, scale(b"BodyProportionScale", 0.0).clamp(0.0, 1.0) as f32);
    let body = [scale(b"BodyWidthScale", 1.0) as f32, scale(b"BodyHeightScale", 1.0) as f32, scale(b"BodyDepthScale", 1.0) as f32];
    let kind = part.and_then(|part| kind_of(state.dom.at(part).name.as_bytes()));
    let factor = kind.map_or([1.0; 3], |kind| body_factor(kind, body_type, proportion));
    let axes = if kind == Some(0) { [scale(b"HeadScale", 1.0) as f32; 3] } else { body };
    let scaled = |v: [f32; 3]| dom::Vector3::new((v[0] * factor[0]) * axes[0], (v[1] * factor[1]) * axes[1], (v[2] * factor[2]) * axes[2]);
    let size = scaled([original.x, original.y, original.z]);
    if vector_of(state, handle, names.size) != Some(size) {
        core::raw_set(state, reflection, hooks, handle, names.size, Value::Vector3(size));
    }
    let attachments: Vec<InstanceId> = state.dom.at(handle).children.iter().copied().filter(|&child| is_a(state, reflection, child, names.attachment)).collect();
    for attachment in attachments {
        let at = cframe_of(state, attachment, names.cframe);
        let position = scaled([at.position.x, at.position.y, at.position.z]);
        if position != at.position {
            core::raw_set(state, reflection, hooks, attachment, names.cframe, cframe_value(dom::CFrame::new(position, at.orientation)));
        }
    }
}

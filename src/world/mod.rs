//! The 3D world: what scripts see of parts, attachments, effects and the Workspace beyond stored
//! properties. Part and attachment CFrame views (Position, Orientation, Rotation, Axis, World*),
//! Workspace.Terrain, BulkMoveTo, the spatial queries (query.rs: Raycast, Blockcast, Spherecast,
//! Shapecast, GetPartBoundsInBox / InRadius, GetPartsInPart, FindPartOnRay*; region.rs: the Region3
//! queries, ArePartsTouchingOthers), the Camera's
//! projections (camera.rs: WorldTo*Point, *PointToRay), and the calls that
//! leave nothing in a property (ParticleEmitter:Emit / Clear, Trail:Clear, Sound:Play / Stop,
//! SoundService:PlayLocalSound), reported to observers as [`WorldEvent`]s (engine::record keeps
//! them). Part of the engine core: no layout, text, export, input or session dependency.
//!
//! Rigid assemblies (joints.rs): parts joined by Welds, Motor6Ds, WeldConstraints and the other rigid
//! joints move together when one of them moves, as Roblox's kinematics move them.
//!
//! Entry point: [`install`] (behaviours, from Engine.Start after the derived views).
//!
//! Fidelity (none of this is Studio-measured yet): the views follow Roblox's documented
//! definitions (Position = CFrame.Position, Orientation = CFrame:ToOrientation() in degrees,
//! Rotation = CFrame:ToEulerAnglesXYZ() in degrees, an attachment's World* = its parent part's
//! CFrame times its own); their change events fire after the CFrame's.

pub mod aero;
mod box_cast;
pub mod broadphase;
pub mod camera;
pub(crate) mod character_mood;
pub(crate) mod character_sounds;
mod convex;
mod camera_fov;
pub(crate) mod camera_moves;
mod faces;
pub mod frame;
pub mod gravity;
pub mod grid;
pub mod humanoid;
pub mod joints;
pub mod mouse;
pub(crate) mod ownership;
mod parts;
pub mod physics;
pub mod query;
mod region;
pub mod sound;
pub mod terrain;
mod terrain_colors;

#[cfg(test)]
mod tests;

use std::rc::Rc;

use glam::{Affine3A, Vec3};
use mlua::prelude::*;
use rbx_dom_weak::types::Variant;

use super::{
    Engine, InstanceId, NameId, State,
    derived::{self, ReadFn, ViewEvents, WriteFn},
    instance as core,
    lua::{Args, Flow, convert, none, raise, values},
    services::{GetterFn, MethodFn, SetterFn},
    value::Value,
};

/// What the world did that no property records.
#[derive(Clone, Debug, PartialEq)]
pub enum WorldEvent {
    /// `ParticleEmitter:Emit(count)`, from where the emitter was at the call (`from`, when observers
    /// are installed): Roblox spawns the particles in the call (not measured here), so a script that
    /// moves an attachment between calls in one frame leaves a burst at each place
    Emit { emitter: InstanceId, count: f64, from: Option<Emission> },
    /// `ParticleEmitter:Clear()`, `Trail:Clear()`
    Clear { instance: InstanceId },
    /// `Sound:Play()` (which starts or restarts it) or `:Resume()` that started it, or `SoundService:PlayLocalSound(sound)` on a
    /// client (`local`): world/sound.rs
    SoundPlayed { sound: InstanceId, local: bool },
    /// `Sound:Stop()` / `:Pause()` that stopped it (world/sound.rs)
    SoundStopped { sound: InstanceId },
}

/// Where an emit's particles leave from: the world CFrame of the emitter's part or attachment at the
/// call (a bone's where its animation puts it, as the recorder draws attachments), and a part's Size
/// then (a part's emitter spawns over it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Emission {
    pub cframe: Affine3A,
    pub part_size: Option<Vec3>,
}

/// Where `emitter` emits from now; None when it is on neither a part nor an attachment (r-object holds
/// such an emitter at the world's origin, as Studio draws one).
pub fn emission(state: &State, engine: &Engine, emitter: InstanceId) -> Option<Emission> {
    let parent = state.dom.parent_of(emitter)?;
    let class = state.dom.at(parent).class;
    if engine.reflection.is_a(class, "BasePart") {
        let part_size = match state.dom.raw_get(parent, crate::K::Size as NameId) {
            Some(Value::Vector3(size)) => Some(Vec3::new(size.x, size.y, size.z)),
            _ => None,
        };
        return Some(Emission { cframe: world_cframe(state, engine, parent), part_size });
    }
    if engine.reflection.is_a(class, "Bone") {
        return Some(Emission { cframe: transformed_world_cframe(state, engine, parent), part_size: None });
    }
    if engine.reflection.is_a(class, "Attachment") {
        return Some(Emission { cframe: world_cframe(state, engine, parent), part_size: None });
    }
    None
}

/// Whether anything observes the world's events (a recorder): what only they read is worked out then.
fn observed(engine: &Engine) -> bool {
    !engine.hooks.borrow().world_events.is_empty()
}

/// Reports `event` to every observer (Hooks.world_events).
pub fn report(engine: &Engine, event: WorldEvent) {
    let hooks = engine.hooks.borrow();
    if hooks.world_events.is_empty() {
        return;
    }
    let mut state = engine.state.borrow_mut();
    for observer in &hooks.world_events {
        observer(&mut state, &event);
    }
}

fn name(engine: &Engine, text: &str) -> Option<NameId> {
    engine.reflection.name_id(text)
}

/// A Vector3 argument or value (the native vector, or a Lune Vector3).
pub fn vector_arg(value: &LuaValue) -> Option<Vec3> {
    match convert::from_lua(value) {
        Value::Vector3(v) => Some(Vec3::new(v.x, v.y, v.z)),
        _ => None,
    }
}

/// A CFrame argument.
pub fn cframe_arg(value: &LuaValue) -> Option<Affine3A> {
    cframe_of(&convert::from_lua(value))
}

/// A CFrame value as a transform (None for anything else).
pub fn cframe_of(value: &Value) -> Option<Affine3A> {
    match value {
        Value::Dom(variant) => match &**variant {
            Variant::CFrame(cframe) => Some(frame::to_affine(cframe)),
            _ => None,
        },
        _ => None,
    }
}

/// BulkMoveTo's arguments, checked as a Studio 0.746 playing client checks them before any part moves, from the last to the first
/// (each message measured; the mode, the part list's checks and the names in the casts on 0.748):
/// - The mode, a BulkMoveMode (an item, its name or its value; nil takes FireAllEvents): "Unable to cast string to BulkMoveMode",
///   "Unable to cast KeyCode to BulkMoveMode".
/// - The frame list, an Array: "Argument 2 missing or nil", "Unable to cast CoordinateFrame to Array".
/// - The part list, a list of Instances (objects_arg: "Expected table argument, got userdata" for an Instance; a dictionary is an
///   empty list), each entry cast before the lengths are compared: "Unable to cast value to Object" (each entry before it costs
///   cost.rs LIST_CAST_FAILED).
/// - The lengths: "Length of part list (2) and length of CFrame list (1) do not match."
/// - Each part: "Can only call BulkMoveTo on BaseParts, partList[1] is a Folder."
/// - Each frame: "CFrame list must only contain CFrames, cframeList[1] is a Vector3." (a number "double", as casts name it).
///
/// A nil in the part list leaves its frame unused, and the lists still pair by index. Destroyed parts, parts with no parent
/// and parts outside the Workspace move. The list is read once, its Instances kept with their places and its holes counted, not
/// kept; a call that raises past the casts costs each entry's read (cost.rs BULK_LISTED), and one that moves its holes'
/// (BULK_HOLE), as a client spends them.
fn bulk_moves(lua: &Lua, engine: &Engine, args: &Args, base_part: Option<crate::ClassId>) -> Result<BulkMoves, Flow> {
    let mode = match args.get(3) {
        LuaValue::Nil => None,
        value => match engine.reflection.enum_id("BulkMoveMode").and_then(|id| convert::coerce_enum_arg(lua, engine, id, value)) {
            Some(item) => Some(item),
            None => return raise(format!("Unable to cast {} to BulkMoveMode", camera::cast_name(engine, value))),
        },
    };
    let cframes = array_arg(engine, args.get(2), 2)?;
    let parts = objects_arg(args, 1)?;
    let count = parts.raw_len();
    let mut listed: Vec<(usize, InstanceId)> = Vec::new();
    for index in 1..=count {
        let part: LuaValue = parts.raw_get(index).map_err(Flow::from)?;
        if part.is_nil() {
            continue;
        }
        match super::lua::instance_id(&part) {
            Some(id) => listed.push((index, id)),
            None => {
                query::charge_query(engine, (index - 1) as f64 * crate::cost::LIST_CAST_FAILED);
                return raise("Unable to cast value to Object");
            }
        }
    }
    let (read, holes) = (count as f64 * crate::cost::BULK_LISTED, count - listed.len());
    let frames = cframes.raw_len();
    if count != frames {
        query::charge_query(engine, read);
        return raise(format!("Length of part list ({count}) and length of CFrame list ({frames}) do not match."));
    }
    let mut moves = Vec::with_capacity(listed.len());
    for (index, id) in listed {
        // (an instance the engine has already freed has nothing to move)
        let Some(class) = engine.state.borrow().dom.get(id).map(|instance| instance.class) else { continue };
        let info = engine.reflection.class(class);
        if !base_part.is_some_and(|base| info.is_a(base)) {
            query::charge_query(engine, read);
            return raise(format!("Can only call BulkMoveTo on BaseParts, partList[{index}] is a {}.", info.name));
        }
        let frame: LuaValue = cframes.raw_get(index).map_err(Flow::from)?;
        let Some(target) = cframe_arg(&frame) else {
            query::charge_query(engine, read);
            return raise(format!("CFrame list must only contain CFrames, cframeList[{index}] is a {}.", camera::cast_name(engine, &frame)));
        };
        moves.push((id, target));
    }
    query::charge_query(engine, crate::cost::BULK_CALL + holes as f64 * crate::cost::BULK_HOLE);
    Ok(BulkMoves { moves, mode })
}

/// What BulkMoveTo was asked: each part's target and the mode it gave (None: the default, FireAllEvents).
struct BulkMoves {
    moves: Vec<(InstanceId, Affine3A)>,
    mode: Option<u32>,
}

/// An argument a method takes as an Array: a table keyed 1..n only, or an empty one. Measured: nil "Argument 2 missing or nil", a
/// CFrame "Unable to cast CoordinateFrame to Array", a table with other keys "Unable to cast Dictionary to Array", an Instance
/// "Unable to cast Instance to Array"; every other value named as camera.rs cast_name names it (measured with each kind of value
/// on GetPartsObscuringTarget's points and BulkMoveTo's frame list).
fn array_arg(engine: &Engine, value: &LuaValue, index: usize) -> Result<LuaTable, Flow> {
    match value {
        LuaValue::Nil => raise(format!("Argument {index} missing or nil")),
        LuaValue::Table(table) if table.raw_len() > 0 || table.clone().pairs::<LuaValue, LuaValue>().next().is_none() => Ok(table.clone()),
        LuaValue::Table(_) => raise("Unable to cast Dictionary to Array"),
        other => raise(format!("Unable to cast {} to Array", camera::cast_name(engine, other))),
    }
}

/// An argument a method takes as a list of Instances (an ignore list, BulkMoveTo's part list), as a client checks it: any table
/// (a dictionary too: its array part is the list), else "Argument <n> missing or nil" when the call has no such argument and
/// "Expected table argument, got <type>" for one it has, the type as Luau's `type()` names it: nil, userdata (an Instance, an
/// EnumItem, a CFrame), vector (a Vector3), number, string, boolean, function, thread or buffer (measured, Studio 0.748).
pub(super) fn objects_arg(args: &Args, index: usize) -> Result<LuaTable, Flow> {
    if args.len() <= index {
        return raise(format!("Argument {index} missing or nil"));
    }
    match args.get(index) {
        LuaValue::Table(table) => Ok(table.clone()),
        other => {
            let kind = match other {
                LuaValue::Number(_) | LuaValue::Integer(_) => "number",
                LuaValue::UserData(_) | LuaValue::LightUserData(_) => "userdata",
                other => other.type_name(),
            };
            raise(format!("Expected table argument, got {kind}"))
        }
    }
}

/// The list argument (1) of UnjoinFromOutsiders and JoinToOutsiders: the table [`objects_arg`] takes, its array part read raw, nil
/// holes skipped and any other entry that is no Instance "Unable to cast value to Object" (measured, 0.748 and 0.747), in order,
/// repeats kept (joints.rs walks them once). Each entry read and each hole cost what a playing client spends on them (cost.rs
/// UNJOIN_ENTRY, UNJOIN_HOLE; JoinToOutsiders' read with a mode of None: 0.04 to 0.09 us an entry at 1,000 and 10,000), and each
/// entry before one that raises LIST_CAST_FAILED, as an ignore list's do; the holes are counted, not kept.
fn joints_list(engine: &Engine, args: &Args) -> Result<Vec<InstanceId>, Flow> {
    let objects = objects_arg(args, 1)?;
    let mut listed = Vec::new();
    let length = objects.raw_len();
    for index in 1..=length {
        let entry: LuaValue = objects.raw_get(index).map_err(Flow::from)?;
        if entry.is_nil() {
            continue;
        }
        let Some(entry) = super::lua::instance_id(&entry) else {
            query::charge_query(engine, (index - 1) as f64 * crate::cost::LIST_CAST_FAILED);
            return raise("Unable to cast value to Object");
        };
        listed.push(entry);
    }
    let holes = length - listed.len();
    query::charge_query(engine, listed.len() as f64 * crate::cost::UNJOIN_ENTRY + holes as f64 * crate::cost::UNJOIN_HOLE);
    Ok(listed)
}

/// An ignore list (GetPartsObscuringTarget's, GetLargestCutoffDistance's): the table [`objects_arg`] takes, its Instances sorted
/// without repeats, nil holes skipped and any other entry that is no Instance "Unable to cast value to Object" (measured, Studio
/// 0.748 and 0.747, tools/parity/probes/camera_cutoff.luau and ignore_list_holes.luau). Each entry read costs what a playing
/// client spends reading it (cost.rs IGNORE_LISTED, IGNORE_HOLE), and each entry before one that raises LIST_CAST_FAILED; the
/// holes are counted, not kept.
pub(super) fn ignore_list(engine: &Engine, args: &Args, index: usize) -> Result<Vec<InstanceId>, Flow> {
    Ok(ordered_ignore_list(engine, args, index)?.ids)
}

/// An ignore list's Instances as [`ignore_list`] reads them, each with its first place among them (the order a client checks
/// them in: camera.rs parts_obscuring), and how many it holds, repeats counted.
pub(super) struct IgnoreList {
    pub ids: Vec<InstanceId>,
    pub places: Vec<u32>,
    pub count: usize,
}

pub(super) fn ordered_ignore_list(engine: &Engine, args: &Args, index: usize) -> Result<IgnoreList, Flow> {
    let table = objects_arg(args, index)?;
    let (mut pairs, mut holes) = (Vec::new(), 0usize);
    for at in 1..=table.raw_len() {
        let item: LuaValue = table.raw_get(at).map_err(Flow::from)?;
        if item.is_nil() {
            holes += 1;
            continue;
        }
        match super::lua::instance_id(&item) {
            Some(id) => pairs.push((id, pairs.len() as u32)),
            None => {
                query::charge_query(engine, (at - 1) as f64 * crate::cost::LIST_CAST_FAILED);
                return raise("Unable to cast value to Object");
            }
        }
    }
    let count = pairs.len();
    query::charge_query(engine, count as f64 * crate::cost::IGNORE_LISTED + holes as f64 * crate::cost::IGNORE_HOLE);
    // (each instance once, at its first place)
    pairs.sort_unstable();
    pairs.dedup_by_key(|(id, _)| *id);
    let (ids, places) = pairs.into_iter().unzip();
    Ok(IgnoreList { ids, places, count })
}

/// The interned name "CFrame" (not one of reflection.rs's pre-interned names).
pub fn cframe_name(engine: &Engine) -> NameId {
    engine.reflection.name_id("CFrame").expect("the reflection names CFrame")
}

/// An instance's world CFrame as Roblox places it: a part's CFrame, an attachment's (a bone's too)
/// parent's frame times its own, anything else the identity.
pub fn world_cframe(state: &State, engine: &Engine, id: InstanceId) -> Affine3A {
    let reflection = &engine.reflection;
    let class = state.dom.at(id).class;
    if reflection.is_a(class, "Attachment") {
        let own = frame::affine_of(state.dom.raw_get(id, cframe_name(engine)));
        return hung_from(state, engine, id) * own;
    }
    if reflection.is_a(class, "BasePart") {
        return frame::affine_of(state.dom.raw_get(id, cframe_name(engine)));
    }
    Affine3A::IDENTITY
}

/// The frame an attachment hangs from, measured in Studio (2026-10-17): its nearest ancestor that is
/// an attachment, a part or a model, past Folders, Configurations, Accessories and the like; a model's
/// is its pivot (one without parts or a stored pivot: the identity), a WorldModel's or the
/// Workspace's the identity, and none at all leaves its own CFrame as its world one. An effect kept its beams' attachments in a Folder
/// under a ball part: r-engine hung them from the origin, 2,900 studs off Studio's.
///
/// An attachment hangs from in turn what its own holder hangs from, times its own frame: a bone where its animation puts it
/// (CFrame * Transform, so a chain carries its parents' animation), any other attachment its CFrame. Measured in Studio: a child
/// bone's WorldCFrame carries its parent bone's Transform (not its own), and an Attachment under a bone follows the bone's
/// TransformedWorldCFrame (an animated creature rig: the attachments on its animated bones were 74 studs off Studio's, at their
/// rest pose). The chain is walked up with each attachment's frame kept and multiplied from the top down, not recursed through:
/// a script can nest attachments deeper than any thread's stack holds frames for.
fn hung_from(state: &State, engine: &Engine, id: InstanceId) -> Affine3A {
    // (the frames of the attachments above, nearest first: the first few in place, so a short chain allocates nothing)
    const INLINE: usize = 8;
    let mut inline = [Affine3A::IDENTITY; INLINE];
    let mut spill: Vec<Affine3A> = Vec::new();
    let mut count = 0;
    let mut from = id;
    let top = loop {
        match holder(state, engine, from) {
            Holder::Attachment(attachment) => {
                let own = if engine.reflection.is_a(state.dom.at(attachment).class, "Bone") {
                    transformed_cframe(state, engine, attachment)
                } else {
                    frame::affine_of(state.dom.raw_get(attachment, cframe_name(engine)))
                };
                if count < INLINE {
                    inline[count] = own;
                } else {
                    spill.push(own);
                }
                count += 1;
                from = attachment;
            }
            Holder::Top(frame) => break frame,
        }
    };
    (0..count).rev().fold(top, |frame, index| frame * if index < INLINE { inline[index] } else { spill[index - INLINE] })
}

/// What an attachment hangs from ([`hung_from`])
enum Holder {
    /// An attachment (a bone too), which hangs from its own holder
    Attachment(InstanceId),
    /// A frame that hangs from nothing: a part's CFrame, a model's pivot, or the identity
    Top(Affine3A),
}

/// The holder of `id`: its nearest ancestor that is an attachment, a part or a model, past the rest
fn holder(state: &State, engine: &Engine, id: InstanceId) -> Holder {
    let reflection = &engine.reflection;
    let mut at = state.dom.parent_of(id);
    while let Some(ancestor) = at {
        let class = state.dom.at(ancestor).class;
        if reflection.is_a(class, "Attachment") {
            return Holder::Attachment(ancestor);
        }
        if reflection.is_a(class, "BasePart") {
            return Holder::Top(frame::affine_of(state.dom.raw_get(ancestor, cframe_name(engine))));
        }
        if reflection.is_a(class, "Model") && !reflection.is_a(class, "WorldRoot") {
            return Holder::Top(model_pivot(state, engine, ancestor));
        }
        if reflection.is_a(class, "PVInstance") {
            return Holder::Top(Affine3A::IDENTITY);
        }
        at = state.dom.parent_of(ancestor);
    }
    Holder::Top(Affine3A::IDENTITY)
}

/// Model:GetPivot as lua/services.luau has it: the PrimaryPart's pivot, else the stored
/// WorldPivotData, else the centre of its parts' world-axis bounds (the identity without parts).
pub(crate) fn model_pivot(state: &State, engine: &Engine, model: InstanceId) -> Affine3A {
    let reflection = &engine.reflection;
    if let Some(Value::Instance(primary)) = name(engine, "PrimaryPart").and_then(|primary| state.dom.raw_get(model, primary)) {
        let offset = name(engine, "PivotOffset").map(|offset| frame::affine_of(state.dom.raw_get(*primary, offset))).unwrap_or(Affine3A::IDENTITY);
        return frame::affine_of(state.dom.raw_get(*primary, cframe_name(engine))) * offset;
    }
    if let Some(stored) = name(engine, "WorldPivotData").and_then(|data| state.dom.at(model).stored(data))
        && matches!(stored, Value::Dom(variant) if matches!(**variant, Variant::CFrame(_) | Variant::OptionalCFrame(Some(_))))
    {
        return frame::affine_of(Some(stored));
    }
    let (Some(size_name), cframe) = (name(engine, "Size"), cframe_name(engine)) else { return Affine3A::IDENTITY };
    let mut bounds: Option<(Vec3, Vec3)> = None;
    let mut stack = vec![model];
    while let Some(node) = stack.pop() {
        if reflection.is_a(state.dom.at(node).class, "BasePart") {
            let transform = frame::affine_of(state.dom.raw_get(node, cframe));
            let half = match state.dom.raw_get(node, size_name) {
                Some(Value::Vector3(size)) => Vec3::new(size.x, size.y, size.z) / 2.0,
                _ => Vec3::ZERO,
            };
            for corner in 0..8 {
                let sign = Vec3::new(if corner & 1 == 0 { -1.0 } else { 1.0 }, if corner & 2 == 0 { -1.0 } else { 1.0 }, if corner & 4 == 0 { -1.0 } else { 1.0 });
                let point = transform.transform_point3(half * sign);
                bounds = Some(bounds.map_or((point, point), |(low, high)| (low.min(point), high.max(point))));
            }
        }
        stack.extend(state.dom.children_of(node).iter().copied());
    }
    bounds.map_or(Affine3A::IDENTITY, |(low, high)| Affine3A::from_translation((low + high) / 2.0))
}

/// A Bone's world CFrame with the animation applied (Bone.TransformedWorldCFrame): its parent's
/// (a parent bone's own TransformedWorldCFrame, so a chain carries its parents' animation: [`hung_from`]) times
/// CFrame * Transform. WorldCFrame stays the un-transformed reference (Bone's documentation).
pub fn transformed_world_cframe(state: &State, engine: &Engine, id: InstanceId) -> Affine3A {
    let local = transformed_cframe(state, engine, id);
    hung_from(state, engine, id) * local
}

/// Bone.TransformedCFrame: CFrame * Transform, relative to its parent.
fn transformed_cframe(state: &State, engine: &Engine, id: InstanceId) -> Affine3A {
    let own = frame::affine_of(state.dom.raw_get(id, cframe_name(engine)));
    let transform = name(engine, "Transform").map(|transform| frame::affine_of(state.dom.raw_get(id, transform))).unwrap_or(Affine3A::IDENTITY);
    own * transform
}

/// A Bone's read-only animated member: `read` of the CFrame `of` gives.
fn bone_member(engine: &Rc<Engine>, member: &str, of: fn(&State, &Engine, InstanceId) -> Affine3A) {
    let (Some(class), Some(name)) = (engine.reflection.class_id("Bone"), name(engine, member)) else { return };
    let getter: GetterFn = Rc::new(move |lua, engine, id| {
        let value = frame::cframe_value(&of(&engine.state.borrow(), engine, id));
        Ok(convert::to_lua(lua, engine, &value)?)
    });
    engine.behaviors.borrow_mut().add_getter(class, name, getter);
}

/// Sets a CFrame property through RawSet (its change events and observers run).
fn set_cframe(engine: &Engine, id: InstanceId, transform: &Affine3A) {
    let hooks = engine.hooks.borrow();
    let mut state = engine.state.borrow_mut();
    core::raw_set(&mut state, &engine.reflection, &hooks, id, cframe_name(engine), frame::cframe_value(transform));
}

/// A view of a CFrame property: `read` turns the transform into the view's value, `write` the
/// assigned value and the current transform into the new one. `alone`: writing it moves a part
/// without its assembly (BasePart Position / Orientation / Rotation, joints.rs).
fn cframe_view(engine: &Rc<Engine>, class_name: &str, view: &str, read: fn(&Affine3A) -> Value, write: fn(&Affine3A, &Value) -> Option<Affine3A>, alone: bool) {
    let cframe = cframe_name(engine);
    let read: ReadFn = Rc::new(move |value| read(&frame::affine_of(value)));
    let write: WriteFn = Rc::new(move |state, reflection, hooks, id, value| {
        let current = frame::affine_of(state.dom.raw_get(id, cframe));
        let Some(next) = write(&current, &value) else { return };
        if alone {
            joints::move_alone(state, reflection, hooks, id, cframe, &next);
        } else {
            core::raw_set(state, reflection, hooks, id, cframe, frame::cframe_value(&next));
        }
    });
    derived::add_view(engine, class_name, view, "CFrame", ViewEvents::After, read, write);
}

fn read_position(t: &Affine3A) -> Value {
    frame::vector_value(frame::translation(t))
}

fn write_position(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(frame::with_translation(t, frame::vector_of(value)?))
}

fn read_orientation(t: &Affine3A) -> Value {
    frame::vector_value(frame::orientation(&t.matrix3.into()))
}

fn write_orientation(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(Affine3A::from_mat3_translation(frame::from_orientation(frame::vector_of(value)?), frame::translation(t)))
}

fn read_rotation(t: &Affine3A) -> Value {
    frame::vector_value(frame::rotation_xyz(&t.matrix3.into()))
}

/// A part's Orientation and Rotation: to the thousandth of a degree (frame::part_degrees)
fn read_part_orientation(t: &Affine3A) -> Value {
    frame::vector_value(frame::part_degrees(frame::orientation(&t.matrix3.into())))
}

fn read_part_rotation(t: &Affine3A) -> Value {
    frame::vector_value(frame::part_degrees(frame::rotation_xyz(&t.matrix3.into())))
}

fn write_rotation(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(Affine3A::from_mat3_translation(frame::from_rotation_xyz(frame::vector_of(value)?), frame::translation(t)))
}

/// An Attachment's Orientation and Rotation: the rotation stored as its CFrame write stores one (frame::attachment_stored)
fn write_attachment_orientation(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(frame::attachment_stored(t, &write_orientation(t, value)?))
}

fn write_attachment_rotation(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(frame::attachment_stored(t, &write_rotation(t, value)?))
}

fn read_axis(t: &Affine3A) -> Value {
    frame::vector_value(Vec3::from(t.matrix3.x_axis))
}

fn write_axis(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(frame::with_axis(t, frame::vector_of(value)?))
}

fn read_secondary_axis(t: &Affine3A) -> Value {
    frame::vector_value(Vec3::from(t.matrix3.y_axis))
}

fn write_secondary_axis(t: &Affine3A, value: &Value) -> Option<Affine3A> {
    Some(frame::with_secondary_axis(t, frame::vector_of(value)?))
}

/// An attachment's world-space member: `read` of its world CFrame; `write` (when settable) the
/// new world CFrame from the assigned value, stored relative to its parent.
fn world_member(engine: &Rc<Engine>, member: &str, read: fn(&Affine3A) -> Value, write: Option<fn(&Affine3A, &Value) -> Option<Affine3A>>) {
    let (Some(class), Some(name)) = (engine.reflection.class_id("Attachment"), name(engine, member)) else { return };
    let extra = crate::cost::read_property_extra(member);
    let getter: GetterFn = Rc::new(move |lua, engine, id| {
        if extra > 0.0 {
            engine.state.borrow().sched.charge(extra);
            crate::boundary::add_cost(extra);
        }
        let value = read(&world_cframe(&engine.state.borrow(), engine, id));
        Ok(convert::to_lua(lua, engine, &value)?)
    });
    let mut behaviors = engine.behaviors.borrow_mut();
    behaviors.add_getter(class, name, getter);
    let Some(write) = write else { return };
    let Some(info) = engine.reflection.class_property(class, name).cloned() else { return };
    let whole = member == "WorldCFrame";
    let local_axis: Option<fn(&Affine3A, Vec3) -> Affine3A> = match member {
        "WorldAxis" => Some(frame::with_axis),
        "WorldSecondaryAxis" => Some(frame::with_secondary_axis),
        _ => None,
    };
    let setter: SetterFn = Rc::new(move |lua, engine, id, value| {
        let assigned = convert::coerce(lua, engine, &info, &value)?;
        let (world, parent) = {
            let state = engine.state.borrow();
            (world_cframe(&state, engine, id), hung_from(&state, engine, id))
        };
        // (a WorldAxis or WorldSecondaryAxis write is the axis turned into the parent's space, `Rᵀ v` in a client's float order,
        // written as the Axis or SecondaryAxis: a -0 the local write makes stays, as on a client; measured,
        // tools/parity/probes/attachment_axes.luau `worldaxis`, `worldsecondary`)
        if let Some(local_axis) = local_axis {
            let Some(axis) = frame::vector_of(&assigned) else { return Ok(()) };
            let held = frame::affine_of(engine.state.borrow().dom.raw_get(id, cframe_name(engine)));
            let next = local_axis(&held, frame::vector_to_object(&parent, axis));
            if next != held {
                set_cframe(engine, id, &next);
            }
            return Ok(());
        }
        let Some(next) = write(&world, &assigned) else { return Ok(()) };
        // (a WorldCFrame write stores its parent's inverse times it, in a client's float order, as a CFrame write stores it:
        // frame::attachment_stored, frame::object_space)
        if whole {
            let held = frame::affine_of(engine.state.borrow().dom.raw_get(id, cframe_name(engine)));
            set_cframe(engine, id, &frame::attachment_stored(&held, &frame::object_space(&parent, &next)));
            return Ok(());
        }
        // (a write the attachment refuses leaves it as it was, without the float steps of going through its parent)
        if next == world {
            return Ok(());
        }
        set_cframe(engine, id, &(parent.inverse() * next));
        Ok(())
    });
    behaviors.add_setter(class, name, setter);
}

fn write_cframe(_: &Affine3A, value: &Value) -> Option<Affine3A> {
    cframe_of(value)
}

fn read_cframe(t: &Affine3A) -> Value {
    frame::cframe_value(t)
}

fn method(f: impl Fn(&Lua, &Rc<Engine>, InstanceId, &Args) -> Result<LuaMultiValue, Flow> + 'static) -> MethodFn {
    Rc::new(f)
}

/// Installs the world's behaviours (after Derived.Install, which owns the view table).
pub fn install(engine: &Rc<Engine>) {
    // Parts: Position, Orientation and Rotation are views of CFrame (writing one moves the part
    // without its assembly)
    cframe_view(engine, "BasePart", "Position", read_position, write_position, true);
    cframe_view(engine, "BasePart", "Orientation", read_part_orientation, write_orientation, true);
    cframe_view(engine, "BasePart", "Rotation", read_part_rotation, write_rotation, true);
    // Attachments: the same of their own CFrame, plus the axes
    cframe_view(engine, "Attachment", "Position", read_position, write_position, false);
    cframe_view(engine, "Attachment", "Orientation", read_orientation, write_attachment_orientation, false);
    cframe_view(engine, "Attachment", "Rotation", read_rotation, write_attachment_rotation, false);
    cframe_view(engine, "Attachment", "Axis", read_axis, write_axis, false);
    cframe_view(engine, "Attachment", "SecondaryAxis", read_secondary_axis, write_secondary_axis, false);
    world_member(engine, "WorldCFrame", read_cframe, Some(write_cframe));
    world_member(engine, "WorldPosition", read_position, Some(write_position));
    world_member(engine, "WorldOrientation", read_orientation, Some(write_orientation));
    world_member(engine, "WorldRotation", read_rotation, None);
    world_member(engine, "WorldAxis", read_axis, Some(write_axis));
    world_member(engine, "WorldSecondaryAxis", read_secondary_axis, Some(write_secondary_axis));
    bone_member(engine, "TransformedCFrame", transformed_cframe);
    bone_member(engine, "TransformedWorldCFrame", transformed_world_cframe);

    let reflection = engine.reflection.clone();
    let mut behaviors = engine.behaviors.borrow_mut();

    // ParticleEmitter:Emit(count = 16) / Clear(), Trail:Clear(): nothing is simulated, they are reported
    if let (Some(emitter), Some(emit), Some(clear)) = (reflection.class_id("ParticleEmitter"), name(engine, "Emit"), name(engine, "Clear")) {
        behaviors.add_method(emitter, emit, method(|_, engine, id, args| {
            let count = match args.get(1) {
                LuaValue::Nil => 16.0,
                _ => args.number(1).unwrap_or(16.0),
            };
            // (the frame's first Emit runs the engine's code for it cold, and an emitter the frame had not touched (the namecall's
            // touch said) is read cold: cost.rs Path::Emit, EMIT_COLD)
            {
                let state = engine.state.borrow();
                let mut touched = state.sched.touched.borrow_mut();
                touched.count(|ops| ops.emits += 1);
                let class = state.dom.at(id).class;
                let cold = touched.first_path(crate::cost::Path::Emit)
                    + if touched.take_last_cold() { touched.cold(crate::cost::EMIT_COLD, crate::cost::ColdKey::Instance(id.index, class)) } else { 0.0 };
                drop(touched);
                state.sched.charge(cold);
                crate::boundary::add_cost(cold);
            }
            let from = if observed(engine) { emission(&engine.state.borrow(), engine, id) } else { None };
            report(engine, WorldEvent::Emit { emitter: id, count, from });
            Ok(none())
        }));
        behaviors.add_method(emitter, clear, method(|_, engine, id, _| {
            report(engine, WorldEvent::Clear { instance: id });
            Ok(none())
        }));
    }
    if let (Some(trail), Some(clear)) = (reflection.class_id("Trail"), name(engine, "Clear")) {
        behaviors.add_method(trail, clear, method(|_, engine, id, _| {
            report(engine, WorldEvent::Clear { instance: id });
            Ok(none())
        }));
    }

    // Workspace.Terrain: its Terrain child, made when first asked for
    if let (Some(workspace), Some(member)) = (reflection.class_id("Workspace"), name(engine, "Terrain")) {
        behaviors.add_getter(workspace, member, Rc::new(move |lua, engine, id| match terrain(engine, id) {
            Some(found) => Ok(super::lua::instance_value(lua, engine, found)?),
            None => Ok(LuaValue::Nil),
        }));
    }

    // Terrain:CountCells(): r-engine's Terrain holds no voxels (measured on a Studio 0.747 playing client and server:
    // empty Terrain returns 0 and ignores extra arguments; wrong/missing self raises "Expected ':' not '.' calling
    // member function CountCells", tools/parity/probes/selection_terrain.luau).
    if let (Some(terrain_class), Some(count_cells)) = (reflection.class_id("Terrain"), name(engine, "CountCells")) {
        behaviors.add_method(terrain_class, count_cells, method(|_, _, _, _| Ok(values([LuaValue::Number(0.0)]))));
    }

    // Workspace:BulkMoveTo(parts, cframes, mode): each part's CFrame, with its events, once the lists pass a client's checks
    // (bulk_moves)
    if let (Some(world_root), Some(bulk)) = (reflection.class_id("WorldRoot"), name(engine, "BulkMoveTo")) {
        let base_part = reflection.class_id("BasePart");
        behaviors.add_method(world_root, bulk, method(move |lua, engine, _, args| {
            let BulkMoves { moves, mode } = bulk_moves(lua, engine, args, base_part)?;
            // (the default mode fires every event; Studio: 1.03 us a part, FireCFrameChanged 0.42)
            let each = match mode {
                Some(item) if &*engine.reflection.enum_item_info(item).name == "FireCFrameChanged" => crate::cost::BULK_MOVED,
                _ => crate::cost::BULK_MOVED_ALL_EVENTS,
            };
            // (the frame's first BulkMoveTo runs the engine's code for it cold, and a part the frame had not touched is read cold with
            // the emitters it carries: cost.rs Path::BulkMove, BULK_COLD_PART, BULK_COLD_EMITTER)
            let mut cold = engine.state.borrow().sched.touched.borrow_mut().first_path(crate::cost::Path::BulkMove);
            // (its moves carry their assemblies but pay nothing for the joints between assemblies: cost.rs JOINT_ACROSS; lowered when
            // the guard drops, a panic in a move included)
            let moving = joints::bulk_moving(&engine.state);
            for (id, target) in moves {
                {
                    let state = engine.state.borrow();
                    let mut touched = state.sched.touched.borrow_mut();
                    touched.count(|ops| ops.bulk_moved += 1);
                    if touched.mark_moved(id.index) {
                        let mut extra = crate::cost::BULK_COLD_PART;
                        for node in state.dom.descendants(id) {
                            if touched.is_emitter(state.dom.at(node).class) {
                                extra += crate::cost::BULK_COLD_EMITTER;
                            }
                        }
                        cold += touched.cold(extra, crate::cost::ColdKey::Instance(id.index, state.dom.at(id).class));
                    }
                }
                // (a part stores the rotation as a client does: frame::stored_rotation, measured through BulkMoveTo too)
                set_cframe(engine, id, &frame::stored_transform(&target));
                engine.state.borrow().sched.charge(each);
                // (booked to the call, so a boundary profile shows what BulkMoveTo's parts cost)
                crate::boundary::add_cost(each);
            }
            drop(moving);
            if cold > 0.0 {
                engine.state.borrow().sched.charge(cold);
                crate::boundary::add_cost(cold);
            }
            Ok(none())
        }));
    }
    // Workspace:UnjoinFromOutsiders(objects): the list is checked as an ignore list is (objects_arg; an entry that is no Instance
    // "Unable to cast value to Object", nil holes skipped, measured on 0.748), every entry before any joint goes (joints.rs; the
    // list's price: joints_list)
    if let (Some(workspace), Some(member)) = (reflection.class_id("Workspace"), name(engine, "UnjoinFromOutsiders")) {
        behaviors.add_method(workspace, member, method(|_, engine, id, args| {
            let listed = joints_list(engine, args)?;
            joints::unjoin_from_outsiders(engine, id, &listed)?;
            Ok(none())
        }));
    }
    // Workspace:JoinToOutsiders(objects, jointType) (a playing client and its server alike, Roblox 0.747: tools/parity/probes/
    // join_to_outsiders.luau): the mode is cast first, as an enum argument is (JointCreationMode: an item, an item's exact name, a
    // number cut toward zero to an item's value, so 0.5 and -0.5 are All, 1.5 Surface, 2.9 None, and 3, -1, NaN and infinities are
    // refused; nil or none "Argument 2 missing or nil", anything else "Unable to cast <what it is> to JointCreationMode", named as
    // a cast names it: camera::cast_name), then the list, as UnjoinFromOutsiders reads it, a mode of None too, which then makes
    // nothing. All and Surface do the same (joints.rs join_to_outsiders: the surfaces make no difference)
    if let (Some(workspace), Some(member), Some(modes)) = (reflection.class_id("Workspace"), name(engine, "JoinToOutsiders"), reflection.enum_id("JointCreationMode")) {
        behaviors.add_method(workspace, member, method(move |lua, engine, id, args| {
            let value = args.get(2);
            if value.is_nil() {
                return raise("Argument 2 missing or nil");
            }
            let cut = match value {
                LuaValue::Number(number) => LuaValue::Number(number.trunc()),
                other => other.clone(),
            };
            let Some(mode) = super::lua::convert::coerce_enum(lua, engine, modes, &cut) else {
                return raise(format!("Unable to cast {} to JointCreationMode", camera::cast_name(engine, value)));
            };
            let listed = joints_list(engine, args)?;
            query::charge_query(engine, crate::cost::JOIN_CAST);
            if &*engine.reflection.enum_item_info(mode).name != "None" {
                joints::join_to_outsiders(engine, id, &listed)?;
            }
            Ok(none())
        }));
    }
    drop(behaviors);
    broadphase::install(engine);
    query::install(engine);
    region::install(engine);
    terrain::install(engine);
    terrain_colors::install(engine);
    camera::install(engine);
    mouse::install(engine);
    keep_homes(engine);
    joints::install(engine);
    gravity::install(engine);
    if engine.options.physics && !engine.options.edit_mode() {
        let before = engine.hooks.borrow().named_property_hook_count();
        physics::install(engine);
        engine.hooks.borrow_mut().mark_physics_present_hooks_from(before);
    } else if !engine.options.physics {
        physics::install_count_without_physics(engine);
    }
    parts::install(engine);
    let before_humanoid = engine.hooks.borrow().named_property_hook_count();
    humanoid::install(engine);
    if let Some(cframe) = engine.reflection.name_id("CFrame") {
        engine.hooks.borrow_mut().mark_quiet_cframe_hooks_from(before_humanoid, cframe);
    }
    // (Sounds: loads, lengths and playback, Play / Pause / Resume / Stop and SoundService:PlayLocalSound included)
    sound::install(engine);
    engine.clear_member_cache();
}

/// The dom keeps each instance's home from here on (dom.rs Dom::home): its nearest WorldRoot or JointsService ancestor, where
/// [`world_root_of`] and joints.rs read which world a part or a joint is in without walking up to it.
fn keep_homes(engine: &Engine) {
    let reflection = &engine.reflection;
    let (Some(world_root), joints_service) = (reflection.class_id("WorldRoot"), reflection.class_id("JointsService")) else {
        return;
    };
    let homes = reflection.classes.iter().enumerate().map(|(class, info)| info.is_a(world_root) || joints_service.is_some_and(|service| service as usize == class)).collect();
    let mut state = engine.state.borrow_mut();
    state.dom.keep_homes(homes);
    // (what a WorldModel's change log follows below an instance that leaves its world: its index's parts, world/broadphase.rs)
    if let (Some(base_part), Some(terrain)) = (reflection.class_id("BasePart"), reflection.class_id("Terrain")) {
        let parts = reflection.classes.iter().map(|info| info.is_a(base_part) && !info.is_a(terrain)).collect();
        state.dom.keep_logged_classes(parts);
    }
    // (what no spatial index reads, the queries modelling no collision groups (query.rs): a write of either logs no part, in the
    // Workspace's log or a WorldModel's, from the start)
    state.dom.keep_unread(["CollisionGroup", "CollisionGroupId"].into_iter().filter_map(|name| reflection.name_id(name)).collect());
}

/// The WorldRoot `id` is in (its nearest WorldRoot ancestor: the Workspace or a WorldModel), from the homes the dom keeps
/// ([`keep_homes`]): one lookup, or two past JointsService, however deep `id` is.
pub(crate) fn world_root_of(state: &State, reflection: &super::Reflection, world_root: super::ClassId, id: InstanceId) -> Option<InstanceId> {
    let mut home = state.dom.home(id);
    while let Some(node) = home {
        if reflection.class(state.dom.at(node).class).is_a(world_root) {
            return Some(node);
        }
        home = state.dom.home(node);
    }
    None
}

/// Whether the live instance `id` is in the Workspace (dom.rs Dom::is_descendant_of_home) and how many WorldModels are above it (the
/// homes above it but the Workspace or JointsService at their top: cost.rs world_levels), from what the dom keeps above its home
/// (dom.rs Dom::homes_above): one lookup however deep it is and however many WorldModels are nested above it.
pub(crate) fn placement(dom: &crate::dom::Dom, reflection: &super::Reflection, workspace: InstanceId, id: InstanceId) -> (bool, u32) {
    let placed = dom.is_descendant_of_home(id, workspace);
    let above = dom.homes_above(id);
    let levels = match above.top {
        Some(top) if !placed && reflection.is_a(dom.at(top).class, "WorldModel") => above.homes,
        Some(_) => above.homes - 1,
        None => 0,
    };
    (placed, levels)
}

/// The Workspace's Terrain, made when it is missing (services/starting.rs)
pub fn terrain(engine: &Engine, workspace: InstanceId) -> Option<InstanceId> {
    crate::services::starting::terrain(engine, workspace)
}

/// An explosion's crater in the Terrain: FillBall(Air) of radius BlastRadius at the explosion, Water cells left as they were
/// (Studio 0.747 events/explosion-terrain, a radius-8 crater in solid rock: occupancy 216 to 180.15625; Studio 0.749
/// terrain/voxels-crater cell by cell: world/terrain.rs)
fn excavate_explosion_crater(engine: &Engine, _terrain: InstanceId, centre: glam::Vec3, radius: f32) {
    terrain::crater(engine, centre, radius);
}

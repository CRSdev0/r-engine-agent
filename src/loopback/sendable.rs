//! What a loopback batch is while it crosses from one side's thread to the other's: the same messages, each shared value
//! (an `Rc` the sender's engine holds) copied into a form another thread can own, and made again on the receiver's side
//! when the batch is taken. A value made again is equal to the one sent, field for field; nothing either side's scripts
//! can see changes (the stepping that uses this: `R_ENGINE_LOOPBACK_THREADS`, mod.rs).
//!
//! A script value (`Value::Lua`) is never sent (replicate.rs sends only stored property and attribute values, and a remote's
//! arguments are captured as [`Wire`] values): one met here is a fault of the sender, kept as nil.

use std::sync::Arc;

use rbx_dom_weak::types::{self as dom, Variant};

use super::{bridge::{Msg, Node}, wire::{Key, Wire}};
use crate::{
    InstanceId,
    reflection::EnumItemId,
    value::{ContentValue, FontValue, Str, Value},
};

/// A [`Str`] another thread can own
#[derive(Clone, Debug)]
pub(crate) struct SStr(Arc<[u8]>);

impl SStr {
    pub fn of(text: &Str) -> Self {
        SStr(Arc::from(text.as_bytes()))
    }

    pub fn made(&self) -> Str {
        Str::new(&self.0)
    }
}

/// A [`Value`] another thread can own (no script value: the module's notes)
#[derive(Clone, Debug)]
pub(crate) enum SValue {
    Nil,
    Bool(bool),
    Number(f64),
    String(SStr),
    EnumItem(EnumItemId),
    Instance(InstanceId),
    NoInstance,
    UDim(dom::UDim),
    UDim2(dom::UDim2),
    Vector2(dom::Vector2),
    Vector3(dom::Vector3),
    Color3(dom::Color3),
    Rect(dom::Rect),
    NumberRange(dom::NumberRange),
    NumberSequence(Arc<dom::NumberSequence>),
    ColorSequence(Arc<dom::ColorSequence>),
    Font { family: SStr, weight: EnumItemId, style: EnumItemId },
    Content(SContent),
    Dom(Arc<Variant>),
}

/// A [`ContentValue`] another thread can own
#[derive(Clone, Debug)]
pub(crate) enum SContent {
    None,
    Uri(SStr),
    Object(InstanceId),
    Opaque(u64, SStr),
}

impl SValue {
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Nil | Value::Lua(_) => SValue::Nil,
            Value::Bool(v) => SValue::Bool(*v),
            Value::Number(v) => SValue::Number(*v),
            Value::String(v) => SValue::String(SStr::of(v)),
            Value::EnumItem(v) => SValue::EnumItem(*v),
            Value::Instance(v) => SValue::Instance(*v),
            Value::NoInstance => SValue::NoInstance,
            Value::UDim(v) => SValue::UDim(*v),
            Value::UDim2(v) => SValue::UDim2(*v),
            Value::Vector2(v) => SValue::Vector2(*v),
            Value::Vector3(v) => SValue::Vector3(*v),
            Value::Color3(v) => SValue::Color3(*v),
            Value::Rect(v) => SValue::Rect(*v),
            Value::NumberRange(v) => SValue::NumberRange(*v),
            Value::NumberSequence(v) => SValue::NumberSequence(Arc::new((**v).clone())),
            Value::ColorSequence(v) => SValue::ColorSequence(Arc::new((**v).clone())),
            Value::Font(v) => SValue::Font { family: SStr::of(&v.family), weight: v.weight, style: v.style },
            Value::Content(v) => SValue::Content(match &**v {
                ContentValue::None => SContent::None,
                ContentValue::Uri(uri) => SContent::Uri(SStr::of(uri)),
                ContentValue::Object(id) => SContent::Object(*id),
                ContentValue::Opaque(serial, file) => SContent::Opaque(*serial, SStr::of(file)),
            }),
            Value::Dom(v) => SValue::Dom(Arc::new((**v).clone())),
        }
    }

    pub fn made(&self) -> Value {
        use std::rc::Rc;
        match self {
            SValue::Nil => Value::Nil,
            SValue::Bool(v) => Value::Bool(*v),
            SValue::Number(v) => Value::Number(*v),
            SValue::String(v) => Value::String(v.made()),
            SValue::EnumItem(v) => Value::EnumItem(*v),
            SValue::Instance(v) => Value::Instance(*v),
            SValue::NoInstance => Value::NoInstance,
            SValue::UDim(v) => Value::UDim(*v),
            SValue::UDim2(v) => Value::UDim2(*v),
            SValue::Vector2(v) => Value::Vector2(*v),
            SValue::Vector3(v) => Value::Vector3(*v),
            SValue::Color3(v) => Value::Color3(*v),
            SValue::Rect(v) => Value::Rect(*v),
            SValue::NumberRange(v) => Value::NumberRange(*v),
            SValue::NumberSequence(v) => Value::NumberSequence(Rc::new((**v).clone())),
            SValue::ColorSequence(v) => Value::ColorSequence(Rc::new((**v).clone())),
            SValue::Font { family, weight, style } => Value::Font(Rc::new(FontValue { family: family.made(), weight: *weight, style: *style })),
            SValue::Content(v) => Value::Content(Rc::new(match v {
                SContent::None => ContentValue::None,
                SContent::Uri(uri) => ContentValue::Uri(uri.made()),
                SContent::Object(id) => ContentValue::Object(*id),
                SContent::Opaque(serial, file) => ContentValue::Opaque(*serial, file.made()),
            })),
            SValue::Dom(v) => Value::Dom(Rc::new((**v).clone())),
        }
    }
}

/// A [`Wire`] value another thread can own
#[derive(Clone, Debug)]
pub(crate) enum SWire {
    Nil,
    Bool(bool),
    Number(f64),
    Vector([f32; 3]),
    String(SStr),
    Buffer(Arc<[u8]>),
    Instance(InstanceId),
    Handle(Option<InstanceId>),
    Value(SValue),
    Random(crate::lua::types::RandomState),
    TweenInfo { time: f64, style: EnumItemId, direction: EnumItemId, repeats: f64, reverses: bool, delay: f64 },
    DateTime(f64),
    User(crate::lua::users::LUser),
    ColorKeypoint(lune_roblox::datatypes::types::ColorSequenceKeypoint),
    NumberKeypoint(lune_roblox::datatypes::types::NumberSequenceKeypoint),
    Proxy { kind: Box<str>, fields: Box<[SWire]> },
    Table(Arc<[(SKey, SWire)]>),
}

/// A [`Key`] another thread can own
#[derive(Clone, Debug)]
pub(crate) enum SKey {
    Index(u32),
    Name(SStr),
}

impl SWire {
    pub fn of(wire: &Wire) -> Self {
        match wire {
            Wire::Nil => SWire::Nil,
            Wire::Bool(v) => SWire::Bool(*v),
            Wire::Number(v) => SWire::Number(*v),
            Wire::Vector(v) => SWire::Vector(*v),
            Wire::String(v) => SWire::String(SStr::of(v)),
            Wire::Buffer(v) => SWire::Buffer(Arc::from(&**v)),
            Wire::Instance(v) => SWire::Instance(*v),
            Wire::Handle(v) => SWire::Handle(*v),
            Wire::Value(v) => SWire::Value(SValue::of(v)),
            Wire::Random(v) => SWire::Random(*v),
            Wire::TweenInfo { time, style, direction, repeats, reverses, delay } => SWire::TweenInfo {
                time: *time, style: *style, direction: *direction, repeats: *repeats, reverses: *reverses, delay: *delay,
            },
            Wire::DateTime(v) => SWire::DateTime(*v),
            Wire::User(v) => SWire::User(*v),
            Wire::ColorKeypoint(v) => SWire::ColorKeypoint(*v),
            Wire::NumberKeypoint(v) => SWire::NumberKeypoint(*v),
            Wire::Proxy { kind, fields } => SWire::Proxy { kind: kind.clone(), fields: fields.iter().map(SWire::of).collect() },
            Wire::Table(entries) => SWire::Table(entries.iter().map(|(key, value)| (SKey::of(key), SWire::of(value))).collect()),
        }
    }

    pub fn made(&self) -> Wire {
        use std::rc::Rc;
        match self {
            SWire::Nil => Wire::Nil,
            SWire::Bool(v) => Wire::Bool(*v),
            SWire::Number(v) => Wire::Number(*v),
            SWire::Vector(v) => Wire::Vector(*v),
            SWire::String(v) => Wire::String(v.made()),
            SWire::Buffer(v) => Wire::Buffer(Rc::from(&**v)),
            SWire::Instance(v) => Wire::Instance(*v),
            SWire::Handle(v) => Wire::Handle(*v),
            SWire::Value(v) => Wire::Value(v.made()),
            SWire::Random(v) => Wire::Random(*v),
            SWire::TweenInfo { time, style, direction, repeats, reverses, delay } => Wire::TweenInfo {
                time: *time, style: *style, direction: *direction, repeats: *repeats, reverses: *reverses, delay: *delay,
            },
            SWire::DateTime(v) => Wire::DateTime(*v),
            SWire::User(v) => Wire::User(*v),
            SWire::ColorKeypoint(v) => Wire::ColorKeypoint(*v),
            SWire::NumberKeypoint(v) => Wire::NumberKeypoint(*v),
            SWire::Proxy { kind, fields } => Wire::Proxy { kind: kind.clone(), fields: fields.iter().map(SWire::made).collect() },
            SWire::Table(entries) => Wire::Table(entries.iter().map(|(key, value)| (key.made(), value.made())).collect()),
        }
    }
}

impl SKey {
    fn of(key: &Key) -> Self {
        match key {
            Key::Index(index) => SKey::Index(*index),
            Key::Name(name) => SKey::Name(SStr::of(name)),
        }
    }

    fn made(&self) -> Key {
        match self {
            SKey::Index(index) => Key::Index(*index),
            SKey::Name(name) => Key::Name(name.made()),
        }
    }
}

/// A [`crate::dom::ScriptSource`] another thread can own
#[derive(Clone, Debug)]
pub(crate) struct SSource {
    source: Option<Arc<[u8]>>,
    pinned_source: Option<Arc<[u8]>>,
    pinned_file: Option<Arc<crate::files::FileText>>,
    pinned_hash: Option<u64>,
    source_path: Option<Arc<str>>,
    stand_in: Option<Arc<str>>,
}

impl SSource {
    fn of(source: &crate::dom::ScriptSource) -> Self {
        SSource {
            source: source.source.as_deref().map(Arc::from),
            pinned_source: source.pinned_source.clone(),
            pinned_file: source.pinned_file.clone(),
            pinned_hash: source.pinned_hash,
            source_path: source.source_path.as_deref().map(Arc::from),
            stand_in: source.stand_in.as_deref().map(Arc::from),
        }
    }

    fn made(&self) -> crate::dom::ScriptSource {
        use std::rc::Rc;
        crate::dom::ScriptSource {
            source: self.source.as_deref().map(Rc::from),
            pinned_source: self.pinned_source.clone(),
            pinned_file: self.pinned_file.clone(),
            pinned_hash: self.pinned_hash,
            source_path: self.source_path.as_deref().map(Rc::from),
            stand_in: self.stand_in.as_deref().map(Rc::from),
        }
    }
}

/// A plan's props table as a batch carries it ([`crate::project::PlanProps::sent`])
type SPlan = (Arc<crate::project::ModelPlan>, Option<Arc<crate::Reflection>>);

/// A [`Node`] another thread can own
#[derive(Clone, Debug)]
pub(crate) struct SNode {
    id: InstanceId,
    class: crate::ClassId,
    parent: Option<u32>,
    props: Vec<(crate::NameId, SValue)>,
    plan_props: Option<(SPlan, u32)>,
    /// The Name the node's instance stores, which the sender's table holds ([`crate::project::PlanProps::sent_name`])
    plan_name: Option<SValue>,
    attributes: Vec<(SStr, SValue)>,
    plan_attributes: Option<(SPlan, u32)>,
    tags: Vec<SStr>,
    source: Option<SSource>,
    mesh: Option<crate::meshes_collision::SentBinding>,
    json: bool,
    studio: crate::dom::StudioNode,
    studio_flags: u16,
    waits: Vec<String>,
}

/// What the receiving side keeps while it makes a batch's messages again: one table for each plan, as the sender's instances of
/// a plan share one, and the receiver's engine state its mesh bindings are made in
pub(crate) struct Making<'a> {
    pub state: Option<&'a crate::State>,
    tables: rustc_hash::FxHashMap<usize, std::rc::Rc<crate::project::PlanProps>>,
}

impl<'a> Making<'a> {
    pub fn new(state: Option<&'a crate::State>) -> Self {
        Making { state, tables: Default::default() }
    }

    fn table(&mut self, (plan, reflection): &SPlan) -> std::rc::Rc<crate::project::PlanProps> {
        let key = Arc::as_ptr(plan) as *const u8 as usize;
        self.tables.entry(key).or_insert_with(|| std::rc::Rc::new(crate::project::PlanProps::of_sent(plan.clone(), reflection.clone()))).clone()
    }
}

impl STrack {
    pub(super) fn of(track: &crate::animation::TrackMsg) -> Self {
        STrack { animator: track.animator, asset: SStr::of(&track.asset), op: track.op.clone(), except: track.except }
    }

    pub(super) fn made(&self) -> crate::animation::TrackMsg {
        crate::animation::TrackMsg { animator: self.animator, asset: self.asset.made(), op: self.op.clone(), except: self.except }
    }
}

impl SNode {
    pub(super) fn of(node: &Node) -> Self {
        SNode {
            id: node.id,
            class: node.class,
            parent: node.parent,
            props: node.props.iter().map(|(name, value)| (*name, SValue::of(value))).collect(),
            plan_props: node.plan_props.as_ref().map(|(table, at)| (table.sent(), *at)),
            plan_name: node.plan_props.as_ref().and_then(|(table, at)| table.sent_name(*at)).map(|name| SValue::of(&name)),
            attributes: node.attributes.iter().map(|(name, value)| (SStr::of(name), SValue::of(value))).collect(),
            plan_attributes: node.plan_attributes.as_ref().map(|(table, at)| (table.sent(), *at)),
            tags: node.tags.iter().map(SStr::of).collect(),
            source: node.source.as_ref().map(SSource::of),
            mesh: node.mesh.as_ref().map(crate::meshes_collision::Binding::sent),
            json: node.json,
            studio: node.studio,
            studio_flags: node.studio_flags,
            waits: node.waits.clone(),
        }
    }

    pub(super) fn made(&self, making: &mut Making<'_>) -> Node {
        Node {
            id: self.id,
            class: self.class,
            parent: self.parent,
            props: self.props.iter().map(|(name, value)| (*name, value.made())).collect(),
            // (the receiver's table takes the node as the sender's had it: its Name and values)
            plan_props: self.plan_props.as_ref().map(|(plan, at)| {
                let table = making.table(plan);
                table.take_sent(*at, self.plan_name.as_ref().map(SValue::made));
                (table, *at)
            }),
            attributes: self.attributes.iter().map(|(name, value)| (name.made(), value.made())).collect(),
            plan_attributes: self.plan_attributes.as_ref().map(|(plan, at)| (making.table(plan), *at)),
            tags: self.tags.iter().map(SStr::made).collect(),
            source: self.source.as_ref().map(SSource::made),
            mesh: self.mesh.as_ref().map(|sent| crate::meshes_collision::received(making.state, sent)),
            json: self.json,
            studio: self.studio,
            studio_flags: self.studio_flags,
            waits: self.waits.clone(),
        }
    }
}

/// A [`crate::animation::TrackMsg`] another thread can own
#[derive(Clone)]
pub(crate) struct STrack {
    animator: InstanceId,
    asset: SStr,
    op: crate::animation::TrackOp,
    except: Option<InstanceId>,
}

/// A [`Msg`] another thread can own
#[derive(Clone)]
pub(crate) enum SMsg {
    Tree { parent: InstanceId, nodes: Vec<SNode>, groups: Box<[(u32, crate::services::physics::Snapshot)]> },
    Parent { id: InstanceId, parent: Option<InstanceId> },
    Detach { id: InstanceId },
    Prop { id: InstanceId, name: crate::NameId, value: SValue, quiet: bool },
    Mesh { id: InstanceId, binding: crate::meshes_collision::SentBinding },
    Attr { id: InstanceId, name: SStr, value: SValue },
    Attributes { id: InstanceId, attributes: Vec<(SStr, SValue)> },
    Tag { id: InstanceId, tag: SStr, added: bool },
    Destroy { id: InstanceId },
    Event { remote: InstanceId, args: Box<[SWire]> },
    Invoke { remote: InstanceId, call: u32, args: Box<[SWire]> },
    Return { call: u32, result: Result<Box<[SWire]>, String> },
    Fire { id: InstanceId, name: crate::NameId, values: Vec<SValue> },
    CollisionGroups(Box<crate::services::physics::Snapshot>),
    WorldGroups { id: InstanceId, snapshot: Box<crate::services::physics::Snapshot> },
    Track(Box<STrack>),
    Tool { tool: InstanceId, act: super::bridge::ToolAct },
    Physics(Box<crate::world::ownership::Packet>),
    Import { id: InstanceId, root: Box<SNode>, nodes: Vec<SNode>, groups: Vec<(u32, crate::services::physics::Snapshot)>, removed: Vec<InstanceId> },
}

impl SMsg {
    pub fn of(message: &Msg) -> Self {
        let wires = |args: &[Wire]| args.iter().map(SWire::of).collect::<Box<[SWire]>>();
        match message {
            Msg::Tree { parent, nodes, groups } => SMsg::Tree { parent: *parent, nodes: nodes.iter().map(SNode::of).collect(), groups: groups.clone() },
            Msg::Parent { id, parent } => SMsg::Parent { id: *id, parent: *parent },
            Msg::Detach { id } => SMsg::Detach { id: *id },
            Msg::Prop { id, name, value, quiet } => SMsg::Prop { id: *id, name: *name, value: SValue::of(value), quiet: *quiet },
            Msg::Mesh { id, binding } => SMsg::Mesh { id: *id, binding: binding.sent() },
            Msg::Attr { id, name, value } => SMsg::Attr { id: *id, name: SStr::of(name), value: SValue::of(value) },
            Msg::Attributes { id, attributes } => SMsg::Attributes { id: *id, attributes: attributes.iter().map(|(name, value)| (SStr::of(name), SValue::of(value))).collect() },
            Msg::Tag { id, tag, added } => SMsg::Tag { id: *id, tag: SStr::of(tag), added: *added },
            Msg::Destroy { id } => SMsg::Destroy { id: *id },
            Msg::Event { remote, args } => SMsg::Event { remote: *remote, args: wires(args) },
            Msg::Invoke { remote, call, args } => SMsg::Invoke { remote: *remote, call: *call, args: wires(args) },
            Msg::Return { call, result } => SMsg::Return { call: *call, result: result.as_ref().map(|args| wires(args)).map_err(Clone::clone) },
            Msg::Fire { id, name, values } => SMsg::Fire { id: *id, name: *name, values: values.iter().map(SValue::of).collect() },
            Msg::CollisionGroups(snapshot) => SMsg::CollisionGroups(snapshot.clone()),
            Msg::WorldGroups { id, snapshot } => SMsg::WorldGroups { id: *id, snapshot: snapshot.clone() },
            Msg::Track(track) => SMsg::Track(Box::new(STrack { animator: track.animator, asset: SStr::of(&track.asset), op: track.op.clone(), except: track.except })),
            Msg::Tool { tool, act } => SMsg::Tool { tool: *tool, act: *act },
            Msg::Physics(packet) => SMsg::Physics(packet.clone()),
            Msg::Import { id, import } => SMsg::Import {
                id: *id,
                root: Box::new(SNode::of(&import.root)),
                nodes: import.nodes.iter().map(SNode::of).collect(),
                groups: import.groups.clone(),
                removed: import.removed.clone(),
            },
        }
    }

    pub fn made(&self, making: &mut Making<'_>) -> Msg {
        let wires = |args: &[SWire]| args.iter().map(SWire::made).collect::<Box<[Wire]>>();
        match self {
            SMsg::Tree { parent, nodes, groups } => Msg::Tree { parent: *parent, nodes: nodes.iter().map(|node| node.made(making)).collect(), groups: groups.clone() },
            SMsg::Parent { id, parent } => Msg::Parent { id: *id, parent: *parent },
            SMsg::Detach { id } => Msg::Detach { id: *id },
            SMsg::Prop { id, name, value, quiet } => Msg::Prop { id: *id, name: *name, value: value.made(), quiet: *quiet },
            SMsg::Mesh { id, binding } => Msg::Mesh { id: *id, binding: crate::meshes_collision::received(making.state, binding) },
            SMsg::Attr { id, name, value } => Msg::Attr { id: *id, name: name.made(), value: value.made() },
            SMsg::Attributes { id, attributes } => Msg::Attributes { id: *id, attributes: attributes.iter().map(|(name, value)| (name.made(), value.made())).collect() },
            SMsg::Tag { id, tag, added } => Msg::Tag { id: *id, tag: tag.made(), added: *added },
            SMsg::Destroy { id } => Msg::Destroy { id: *id },
            SMsg::Event { remote, args } => Msg::Event { remote: *remote, args: wires(args) },
            SMsg::Invoke { remote, call, args } => Msg::Invoke { remote: *remote, call: *call, args: wires(args) },
            SMsg::Return { call, result } => Msg::Return { call: *call, result: result.as_ref().map(|args| wires(args)).map_err(Clone::clone) },
            SMsg::Fire { id, name, values } => Msg::Fire { id: *id, name: *name, values: values.iter().map(SValue::made).collect() },
            SMsg::CollisionGroups(snapshot) => Msg::CollisionGroups(snapshot.clone()),
            SMsg::WorldGroups { id, snapshot } => Msg::WorldGroups { id: *id, snapshot: snapshot.clone() },
            SMsg::Track(track) => Msg::Track(Box::new(crate::animation::TrackMsg { animator: track.animator, asset: track.asset.made(), op: track.op.clone(), except: track.except })),
            SMsg::Tool { tool, act } => Msg::Tool { tool: *tool, act: *act },
            SMsg::Physics(packet) => Msg::Physics(packet.clone()),
            SMsg::Import { id, root, nodes, groups, removed } => Msg::Import {
                id: *id,
                import: Box::new(super::bridge::Deferred {
                    root: root.made(making),
                    nodes: nodes.iter().map(|node| node.made(making)).collect(),
                    groups: groups.clone(),
                    removed: removed.clone(),
                }),
            },
        }
    }
}

// (the forms above cross between threads)
const _: () = {
    const fn send<T: Send>() {}
    send::<SValue>();
    send::<SWire>();
    send::<SMsg>();
};

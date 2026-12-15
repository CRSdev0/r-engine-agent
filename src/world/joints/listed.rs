//! Parts keep one ordered list of rigid joints, solver constraints and Rotate joints.
//! Studio 0.747 part_tree_kinds, part_joint_lists and joint-membership measured the swaps.
use rustc_hash::FxHashMap;
use super::{InstanceId, Joints, Kind, NameId, Reflection, Setup, State, Value, attachments, reference};
use crate::reflection::{ClassId, EnumItemId};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ends { Pair, Force, Velocity, Alignment }

pub(super) fn kind(reflection: &Reflection, class: ClassId) -> Kind {
    if ["Rotate", "RotateP", "RotateV"].iter().any(|name| reflection.is_a(class, name)) { return Kind::Rotate; }
    if !reflection.is_a(class, "Constraint") { return Kind::Other; }
    let ends = if ["VectorForce", "Torque"].iter().any(|name| reflection.is_a(class, name)) { Ends::Force }
        else if ["AngularVelocity", "LinearVelocity"].iter().any(|name| reflection.is_a(class, name)) { Ends::Velocity }
        else if ["AlignPosition", "AlignOrientation"].iter().any(|name| reflection.is_a(class, name)) { Ends::Alignment }
        else { Ends::Pair };
    Kind::Solver(ends)
}

pub(super) struct Modes {
    pub mode: Option<NameId>,
    pub relative_to: Option<NameId>,
    single: [Option<EnumItemId>; 2],
    other: Option<EnumItemId>,
}

impl Modes {
    pub fn new(r: &Reflection) -> Self {
        Self { mode: r.name_id("Mode"), relative_to: r.name_id("RelativeTo"),
            single: ["PositionAlignmentMode", "OrientationAlignmentMode"].map(|name| r.enum_item(name, "OneAttachment")),
            other: r.enum_item("ActuatorRelativeTo", "Attachment1") }
    }

    pub fn single(&self, state: &State, joint: InstanceId, setup: &Setup, ends: Ends) -> bool {
        let item = |name: Option<NameId>| name.and_then(|key| state.dom.raw_get(joint, key)).and_then(Value::as_enum);
        // Studio 0.747 joint-membership: a world-relative velocity names only A0,
        // whereas force and torque with both attachments occur at both parts.
        match ends {
            Ends::Pair => false,
            Ends::Force => setup.attachment1.and_then(|name| reference(state, joint, name)).is_none(),
            Ends::Velocity => item(self.relative_to) != self.other,
            Ends::Alignment => item(self.mode).is_some_and(|mode| self.single.contains(&Some(mode))),
        }
    }
}

pub(super) fn parts(state: &State, setup: &Setup, joint: InstanceId) -> [Option<InstanceId>; 2] {
    attachments(state, setup, joint).map(|a| enclosing_part(state, setup, state.dom.parent_of(a?)))
}

fn enclosing_part(state: &State, setup: &Setup, mut id: Option<InstanceId>) -> Option<InstanceId> {
    while let Some(node) = id {
        let object = state.dom.get(node)?;
        if setup.is_part_class(object.class) { return Some(node); }
        id = state.dom.parent_of(node);
    }
    None
}

pub(super) fn moved_descendants(state: &mut State, reflection: &Reflection, setup: &Setup, id: InstanceId,
    old: Option<InstanceId>, new: Option<InstanceId>) {
    let node = state.dom.at(id);
    if node.children.is_empty() || setup.is_part_class(node.class)
        || enclosing_part(state, setup, old) == enclosing_part(state, setup, new) { return; }
    for end in state.dom.descendants(id) {
        let Some(joints) = state.joints.by_attachment.get(&end).cloned() else { continue };
        for joint in joints {
            if state.dom.get(joint).is_some_and(|j| matches!(setup.kind(j.class), Kind::Solver(_))) {
                super::index_joint(state, reflection, setup, joint);
                super::refresh_attached(state, reflection, setup, joint, None);
            }
        }
    }
}

type Places = [(InstanceId, u32); 2];

/// In Studio 0.747 part_joint_lists, returning A registers its own Rotate between
/// the external rope and the Motor6D and Weld that already have a home. Returning
/// C, which owns no Rotate, preserves the external Weld, Hinge, Motor6D order.
pub(super) fn return_order(state: &State, setup: &Setup, part: InstanceId, joints: &mut [InstanceId], from_nil: bool) {
    if from_nil {
        // Studio 0.747 attachment-reads: the already-parented Rope, Weld and nested
        // socket returned in endpoint naming order. A Rotate under the part followed
        // its sibling Hinge; moving it outside put it between the weld and socket.
        if joints.iter().any(|&id| matches!(setup.kind(state.dom.at(id).class), Kind::Solver(_) | Kind::Rotate)) {
            joints.reverse();
        }
        return;
    }
    let mut at = 0;
    for i in 0..joints.len() {
        let joint = joints[i];
        let kind = setup.kind(state.dom.at(joint).class);
        if kind == Kind::Rotate && state.dom.parent_of(joint) == Some(part) {
            joints[at..=i].rotate_right(1);
            at += 1;
        } else if at == i && matches!(kind, Kind::Solver(_)) {
            at += 1;
        }
    }
}

fn moved(places: &mut FxHashMap<InstanceId, Places>, joint: InstanceId, part: InstanceId, index: usize) {
    super::step();
    if let Some(ends) = places.get_mut(&joint) {
        for slot in ends.iter_mut().filter(|slot| slot.0 == part) { slot.1 = index as u32; }
    }
}

impl Joints {
    pub(in crate::world) fn naming(&self, attachment: InstanceId) -> &[InstanceId] {
        self.by_attachment.get(&attachment).map(Vec::as_slice).unwrap_or_default()
    }

    pub(in crate::world) fn on_part(&self, part: InstanceId) -> &[InstanceId] {
        self.listed.get(&part).map(Vec::as_slice).unwrap_or_default()
    }

    pub(super) fn add_listed(&mut self, joint: InstanceId, parts: [InstanceId; 2]) {
        let [a, b] = parts;
        let places = if a == b {
            let count = self.single_count.entry(a).or_default();
            let list = self.listed.entry(a).or_default();
            let end = list.len();
            super::step();
            list.push(joint);
            list.swap(*count, end);
            if *count < end { moved(&mut self.listed_parts, list[end], a, end); }
            let at = *count as u32;
            *count += 1;
            [(a, at); 2]
        } else {
            parts.map(|part| {
                super::step();
                let list = self.listed.entry(part).or_default();
                list.push(joint);
                (part, (list.len() - 1) as u32)
            })
        };
        self.listed_parts.insert(joint, places);
        self.listings += 1;
        self.listed_stamps.insert(joint, self.listings);
    }

    pub(super) fn detach_listed(&mut self, joint: InstanceId) {
        let Some(places) = self.listed_parts.remove(&joint) else { return };
        self.listed_stamps.remove(&joint);
        let single = places[0].0 == places[1].0;
        for &(part, slot) in &places[..if single { 1 } else { 2 }] {
            let Some(list) = self.listed.get_mut(&part) else { continue };
            let mut slot = slot as usize;
            debug_assert_eq!(list.get(slot), Some(&joint));
            super::step();
            if single {
                // In V2,T4,R3,H1,S5, removing V2 leaves T4,S5,R3,H1.
                let count = self.single_count.get_mut(&part).expect("a listed one-ended constraint");
                *count -= 1;
                if slot != *count {
                    list.swap(slot, *count);
                    moved(&mut self.listed_parts, list[slot], part, slot);
                    slot = *count;
                }
                if *count == 0 { self.single_count.remove(&part); }
            }
            list.swap_remove(slot);
            if let Some(&next) = list.get(slot) { moved(&mut self.listed_parts, next, part, slot); }
            if list.is_empty() { self.listed.remove(&part); }
        }
    }
}

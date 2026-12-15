//! Update drive membership on topology and sleep changes. Emission only visits the dense awake list.
use rustc_hash::FxHashMap;
use crate::{InstanceId, Reflection, State};
use crate::world::joints;
use super::super::rows::{BodyChange, BodyChangeKind, BodyId, Step};
use super::registry::{Binding, Entry};

#[derive(Default)]
struct Body {
    root: Option<InstanceId>,
    awake: bool,
    drives: Vec<InstanceId>,
}

#[derive(Default)]
pub(super) struct Activity {
    bodies: Vec<Body>,
    roots: FxHashMap<InstanceId, BodyId>,
    parts: FxHashMap<InstanceId, Vec<InstanceId>>,
    affected: Vec<InstanceId>,
    pub awake: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Membership {
    pub bodies: [Option<BodyId>; 2],
    slot: Option<usize>,
}

fn distinct([a, b]: [Option<BodyId>; 2]) -> impl Iterator<Item = BodyId> {
    a.into_iter().chain(b.filter(|_| a != b))
}

impl Activity {
    pub fn subscribe(&mut self, id: InstanceId, binding: Binding) {
        for part in binding.parts().into_iter().flatten() {
            self.parts.entry(part).or_default().push(id);
        }
    }

    pub fn unsubscribe(&mut self, id: InstanceId, binding: Binding) {
        for part in binding.parts().into_iter().flatten() {
            if let Some(drives) = self.parts.get_mut(&part) {
                drives.retain(|&drive| drive != id);
                if drives.is_empty() { self.parts.remove(&part); }
            }
        }
    }

    pub fn resolve(&self, state: &mut State, reflection: &Reflection, binding: Binding) -> [Option<BodyId>; 2] {
        binding.parts().map(|part| part.and_then(|id| joints::root_part(state, reflection, id))
            .and_then(|root| self.roots.get(&root).copied()))
    }

    pub fn assign(&mut self, entries: &mut [Entry], index: usize, bodies: [Option<BodyId>; 2]) {
        let entry = &mut entries[index];
        if entry.membership.bodies != bodies {
            for id in distinct(entry.membership.bodies) { self.bodies[id].drives.retain(|&drive| drive != entry.id); }
            for id in distinct(bodies) { self.bodies[id].drives.push(entry.id); }
            entry.membership.bodies = bodies;
        }
        let [a, b] = bodies;
        let active = a.is_some() && (entry.binding.parts()[1].is_none() || b.is_some()) && a != b
            && distinct(bodies).any(|id| self.bodies[id].awake);
        match (entry.membership.slot, active) {
            (None, true) => {
                entry.membership.slot = Some(self.awake.len());
                self.awake.push(index);
            }
            (Some(slot), false) => {
                entry.membership.slot = None;
                self.awake.swap_remove(slot);
                if let Some(&moved) = self.awake.get(slot) { entries[moved].membership.slot = Some(slot); }
            }
            _ => {}
        }
    }

    pub fn moved(&mut self, membership: &Membership, index: usize) {
        if let Some(slot) = membership.slot { self.awake[slot] = index; }
    }

    pub fn changed(&mut self, step: &Step<'_>, changes: &[BodyChange], entries: &mut [Entry], by_id: &FxHashMap<InstanceId, usize>) {
        let mut affected = std::mem::take(&mut self.affected);
        for change in changes {
            let id = change.body;
            if id >= self.bodies.len() { self.bodies.resize_with(id + 1, Body::default); }
            let body = &mut self.bodies[id];
            affected.extend_from_slice(&body.drives);
            match change.kind {
                BodyChangeKind::Removed => {
                    if self.roots.get(&change.root) == Some(&id) { self.roots.remove(&change.root); }
                    body.root = None;
                    body.awake = false;
                }
                BodyChangeKind::Added | BodyChangeKind::Changed => {
                    if let Some(old) = body.root && old != change.root && self.roots.get(&old) == Some(&id) {
                        self.roots.remove(&old);
                    }
                    body.root = Some(change.root);
                    self.roots.insert(change.root, id);
                    body.awake = step.awake(id);
                    for part in step.parts(id) {
                        if let Some(drives) = self.parts.get(part) { affected.extend_from_slice(drives); }
                    }
                }
                BodyChangeKind::Woke => body.awake = true,
                BodyChangeKind::Slept => body.awake = false,
            }
        }
        affected.sort_unstable();
        affected.dedup();
        for drive in affected.drain(..) {
            if let Some(&index) = by_id.get(&drive) {
                let bodies = entries[index].binding.parts().map(|part| part.and_then(|p| step.body(p)));
                self.assign(entries, index, bodies);
            }
        }
        self.affected = affected;
    }
}

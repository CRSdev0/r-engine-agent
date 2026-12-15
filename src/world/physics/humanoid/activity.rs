//! A controller follows its root through assembly splits and joins. Only awake
//! controllers need a sensor or motor visit. Keep the emission order stable
//! when an island wakes or a humanoid is removed.
use crate::InstanceId;
use super::{Controllers, RUNNING, rows::{BodyChange, BodyChangeKind, BodyId, Step}};
use super::super::Physics;

#[derive(Default)]
pub(super) struct Binding {
    pub body: Option<BodyId>,
    awake_slot: Option<usize>,
    pending: bool,
}

#[derive(Default)]
struct Riders {
    ids: Vec<InstanceId>,
    supported_sleep: bool,
    publication_pending: bool,
}

#[derive(Default)]
pub(super) struct Activity {
    by_body: Vec<Riders>,
    publish: Vec<BodyId>,
    by_root: Vec<Vec<InstanceId>>,
    pending: Vec<InstanceId>,
    pub awake: Vec<InstanceId>,
    unordered: bool,
}

impl Activity {
    pub fn active(&self) -> bool { !self.awake.is_empty() || !self.pending.is_empty() }

    pub(super) fn only_rider(&self, body: BodyId) -> Option<InstanceId> {
        let [id] = self.by_body.get(body)?.ids.as_slice() else { return None };
        Some(*id)
    }
}

impl Controllers {
    fn supported_rider(&self, body: BodyId) -> bool {
        self.activity.by_body[body].ids.iter().any(|id| {
            let r = &self.rigs[self.slots[id.index as usize]];
            r.drive.state == RUNNING && r.feedback.ground && r.support_speed.is_some() && r.floor_part.is_some()
        })
    }

    fn set_supported_sleep(&mut self, body: BodyId, supported: bool) {
        let riders = &mut self.activity.by_body[body];
        if (supported || riders.supported_sleep) && !riders.publication_pending {
            riders.publication_pending = true;
            self.activity.publish.push(body);
        }
        riders.supported_sleep = supported;
    }

    fn resting_change(&mut self, change: &BodyChange, mobile: impl FnOnce() -> bool) {
        let Some(riders) = self.activity.by_body.get(change.body) else { return };
        if riders.ids.is_empty() { return; }
        let resting = match change.kind {
            BodyChangeKind::Slept => true,
            BodyChangeKind::Changed => riders.supported_sleep,
            BodyChangeKind::Added | BodyChangeKind::Removed | BodyChangeKind::Woke => false,
        };
        self.set_supported_sleep(change.body, resting && mobile() && self.supported_rider(change.body));
    }

    fn unbind(&mut self, body: BodyId, id: InstanceId) {
        let riders = &mut self.activity.by_body[body];
        riders.ids.retain(|&owner| owner != id);
        if riders.supported_sleep && !self.supported_rider(body) { self.set_supported_sleep(body, false); }
    }

    fn queue_binding(&mut self, i: usize) {
        let rig = &mut self.rigs[i];
        if !rig.binding.pending {
            rig.binding.pending = true;
            self.activity.pending.push(rig.id);
        }
    }

    pub(super) fn watch_root(&mut self, i: usize, old: Option<InstanceId>) {
        let rig = &self.rigs[i];
        if let Some(old) = old { self.activity.by_root[old.index as usize].retain(|&id| id != rig.id); }
        let root = rig.drive.root.index as usize;
        if self.activity.by_root.len() <= root { self.activity.by_root.resize_with(root + 1, Vec::new); }
        self.activity.by_root[root].push(rig.id);
        self.queue_binding(i);
    }

    fn set_awake(&mut self, i: usize, awake: bool) {
        let rig = &mut self.rigs[i];
        let ids = &mut self.activity.awake;
        match (rig.binding.awake_slot, awake) {
            (None, true) => {
                rig.binding.awake_slot = Some(ids.len());
                ids.push(rig.id);
                self.activity.unordered = true;
            }
            (Some(at), false) => {
                rig.binding.awake_slot = None;
                ids.swap_remove(at);
                if let Some(id) = ids.get(at) {
                    self.rigs[self.slots[id.index as usize]].binding.awake_slot = Some(at);
                    self.activity.unordered = true;
                }
            }
            _ => {}
        }
    }

    pub(super) fn unwatch_root(&mut self, i: usize) {
        let rig = &mut self.rigs[i];
        self.activity.by_root[rig.drive.root.index as usize].retain(|&id| id != rig.id);
        let id = rig.id;
        if let Some(body) = rig.binding.body.take() { self.unbind(body, id); }
        self.set_awake(i, false);
    }

    pub(super) fn bodies_changed(&mut self, step: &Step<'_>, changes: &[BodyChange]) {
        for change in changes {
            let body = change.body;
            self.resting_change(change, || {
                step.body(change.root) == Some(body) && step.inverse_mass(body) > 0.0
            });
            let count = self.activity.by_body.get(body).map_or(0, |r| r.ids.len());
            for at in 0..count {
                let id = self.activity.by_body[body].ids[at];
                let i = self.slots[id.index as usize];
                match change.kind {
                    BodyChangeKind::Woke => self.set_awake(i, true),
                    BodyChangeKind::Slept => self.set_awake(i, false),
                    _ => self.queue_binding(i),
                }
            }
            if matches!(change.kind, BodyChangeKind::Added | BodyChangeKind::Changed) {
                // Earlier changes in this batch may refer to a body which has
                // since been retired or reused. Resolve the current root first.
                if step.body(change.root) != Some(body) { continue; }
                for &part in step.parts(body) {
                    let slot = part.index as usize;
                    for at in 0..self.activity.by_root.get(slot).map_or(0, Vec::len) {
                        let id = self.activity.by_root[slot][at];
                        let i = self.slots[id.index as usize];
                        if self.rigs[i].drive.root == part { self.queue_binding(i); }
                    }
                }
            }
        }
    }

    pub(super) fn bind(&mut self, step: &Step<'_>) {
        while let Some(id) = self.activity.pending.pop() {
            let Some(i) = self.index(id) else { continue };
            let rig = &mut self.rigs[i];
            if !std::mem::take(&mut rig.binding.pending) { continue; }
            let body = step.body(rig.drive.root);
            if rig.binding.body != body {
                let previous = std::mem::replace(&mut rig.binding.body, body);
                if let Some(old) = previous { self.unbind(old, id); }
                if let Some(new) = body {
                    if self.activity.by_body.len() <= new { self.activity.by_body.resize_with(new + 1, Riders::default); }
                    self.activity.by_body[new].ids.push(id);
                }
            }
            self.set_awake(i, body.is_some_and(|b| step.scheduled(b)));
        }
        if std::mem::take(&mut self.activity.unordered) {
            self.activity.awake.sort_unstable();
            for (at, id) in self.activity.awake.iter().enumerate() {
                self.rigs[self.slots[id.index as usize]].binding.awake_slot = Some(at);
            }
        }
    }

    /// Studio awake-welded-members: a supported R6 publishes 7/8/9 members with
    /// zero/one/two visual followers. Anchoring withdraws that same contribution
    /// inside the write. A script that re-enables an already sleeping rig leaves it asleep.
    pub(super) fn publish_resting(&mut self, scene: &mut Physics, workspace: InstanceId) {
        let bodies = &mut scene.bodies;
        // Sleep transitions at write-back precede their delivery to row sources.
        for change in &bodies.changes {
            self.resting_change(change, || {
                let m = &bodies.meta[change.body];
                m.valid && m.root == change.root && m.world == workspace && !m.anchored
            });
        }
        while let Some(body) = self.activity.publish.pop() {
            let riders = &mut self.activity.by_body[body];
            riders.publication_pending = false;
            // Ordinary publication already owns the marker as soon as the body wakes.
            if bodies.live(body) && scene.sleep.sleeping(body) {
                let m = &mut bodies.meta[body];
                let count = if riders.supported_sleep && m.world == workspace && !m.anchored { m.member_count() } else { 0 };
                m.publish_awake(&mut scene.awake_parts, count);
            }
        }
    }
}

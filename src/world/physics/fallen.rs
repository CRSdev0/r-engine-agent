use crate::{Engine, InstanceId, NameId, Reflection, State};
use crate::world::{gravity, joints};
use super::body::{Bodies, BodyId};

pub(super) struct FallenParts {
    pub invalid_mass: super::Parts,
    plane: Option<(NameId, NameId)>,
    pub parts: Vec<InstanceId>,
    /// Roots that were already published as moving bodies. Studio 0.749 NextGen events/fall-readmission
    /// and fall-readmission-late (phase 1 and 3 takes): a part that fell or left Workspace and came back
    /// moved one whole frame (60 studs/s -> 1 stud) in its first frame, while a stored, cloned, new or
    /// newly unanchored part took the birth interval (1.25 studs).
    pub stepped: rustc_hash::FxHashSet<InstanceId>,
    /// Stepped roots whose part has left Workspace since. Only these come back without the birth interval: a weld made or
    /// broken inside Workspace rebuilds the body with its birth interval as before (machines/overhead-pickup).
    pub departed: rustc_hash::FxHashSet<InstanceId>,
}

impl FallenParts {
    pub fn new(reflection: &Reflection) -> Self {
        Self {
            invalid_mass: super::Parts::default(),
            plane: reflection.name_id("FallHeightEnabled").zip(reflection.name_id("FallenPartsDestroyHeight")),
            parts: Vec::new(),
            stepped: rustc_hash::FxHashSet::default(),
            departed: rustc_hash::FxHashSet::default(),
        }
    }

    pub fn retire_invalid_mass(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup, bodies: &Bodies) {
        for &root in &self.invalid_mass.items {
            let Some(id) = bodies.find(root) else { continue };
            let body = &bodies.meta[id];
            if body.root != root || body.anchored || !body.mass.is_nan() { continue; }
            let parts = joints::assembly_parts(state, &engine.reflection, root);
            if parts.len() == 1 {
                publish_invalid_root(engine, state, setup, root);
            } else {
                // In Studio 0.747 events/invalid-mass-motion, a welded follower keeps
                // its last published motion if the assembly completed an earlier step.
                let input = super::motion_input(gravity::take_motion::<true>(state, setup, &parts, root));
                let motion = gravity::Motion { moved: glam::Vec3::NAN, single_position: None, turn: glam::Quat::IDENTITY,
                    centre: None, rotation: None, linear: glam::Vec3::NAN, omega: input.spin,
                    root_position: None };
                let affected = if body.first { &parts[..] } else { std::slice::from_ref(&root) };
                gravity::publish(state, &engine.reflection, &engine.hooks.borrow(), setup, affected, root, motion);
            }
            self.parts.extend_from_slice(&parts);
        }
        self.invalid_mass.clear();
    }

    pub fn retire_invalid(&mut self, engine: &Engine, state: &mut State, setup: &gravity::Setup, bodies: &Bodies, id: BodyId) {
        let body = &bodies.meta[id];
        // In events/invalid-first-step the retained root reads all NaNs. In
        // events/fall-visual-members the welded follower retains its last finite transform.
        publish_invalid_root(engine, state, setup, body.root);
        if body.visual_parts == 0 {
            self.parts.extend_from_slice(&bodies.parts[body.parts.clone()]);
        } else {
            self.parts.extend_from_slice(&joints::assembly_parts(state, &engine.reflection, body.root));
        }
    }

    pub fn height(&self, state: &State, workspace: InstanceId) -> Option<f32> {
        let (enabled, height) = self.plane?;
        if state.dom.boolean(workspace, enabled) != Some(true) { return None; }
        state.dom.number(workspace, height).map(|height| height as f32)
    }
}

fn publish_invalid_root(engine: &Engine, state: &mut State, setup: &gravity::Setup, root: InstanceId) {
    let motion = gravity::Motion { moved: glam::Vec3::NAN, single_position: None, linear: glam::Vec3::NAN,
        omega: glam::Vec3::NAN, turn: glam::Quat::IDENTITY, centre: None, rotation: None,
        root_position: None };
    gravity::publish_invalid_rotation(state, &engine.reflection, &engine.hooks.borrow(), setup, root, motion);
}

pub(super) fn below_height(bodies: &Bodies, body: usize, height: f32) -> bool {
    let m = &bodies.meta[body];
    // The Adaptive rocket publishes its first invalid rotation. At the next step its incoming pose is invalid.
    if !m.start.is_finite() || !m.start_rot.is_finite() { return true; }
    if bodies.pos[body].y - m.radius > height { return false; }
    // Both Studio 0.747 events/fall-assembly-root takes kept the low welded follower
    // for six frames until the centre of its assembly root crossed the plane.
    let root = bodies.pos[body] + bodies.rot[body] * bodies.part_pose[m.parts.start].pos;
    root.y < height
}

/// Falling parts and empty ancestor Models leave the Workspace through the normal
/// parent setter, so retained instances and ancestry listeners see the transition.
pub(super) fn remove_fallen(engine: &Engine, parts: &[InstanceId]) {
    let reflection = &engine.reflection;
    let (Some(model), Some(base)) = (reflection.class_id("Model"), reflection.class_id("BasePart")) else { return };
    let workspace = engine.world().workspace;
    for &part in parts {
        let parent = {
            let state = engine.state.borrow();
            if state.dom.get(part).is_none() || !state.dom.is_descendant_of_home(part, workspace) { continue; }
            state.dom.at(part).parent
        };
        if crate::lua::instance::set_parent(engine, part, None).is_err() { continue; }
        let mut ancestor = parent;
        while let Some(node) = ancestor {
            if node == workspace { break; }
            let state = engine.state.borrow();
            let obj = state.dom.at(node);
            ancestor = obj.parent;
            if !reflection.class(obj.class).is_a(model) { continue; }
            if !state.dom.descendants_where(node, |child| reflection.class(child.class).is_a(base)).is_empty() { break; }
            drop(state);
            let _ = crate::lua::instance::set_parent(engine, node, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    #[test]
    fn rigid_physics_removes_a_nonfinite_assembly_after_its_first_published_pose() {
        let id = |index| InstanceId { index, generation: 1 };
        let parts = [id(6), id(7)];
        let mut bodies = Bodies::default();
        let body = crate::world::gravity::Body { mass: 2.0, centre: Vec3::Y * 128.0, inertia: glam::Mat3::IDENTITY };
        let lane = bodies.add(id(1), &parts, body, false);
        bodies.meta[lane].start = body.centre;
        bodies.rot[lane] = glam::Quat::from_array([f32::NAN; 4]);
        assert!(!below_height(&bodies, lane, -500.0));
        bodies.meta[lane].start_rot = bodies.rot[lane];
        assert!(below_height(&bodies, lane, -500.0));
    }
}

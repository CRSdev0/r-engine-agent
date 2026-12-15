//! Assembly bindings for parts explicitly used by constraint sources. A hidden part
//! can provide a joint frame without entering the scene's body or collider maps.
use glam::Vec3;
use rustc_hash::FxHashMap;
use crate::{Engine, InstanceId, State};
use super::{Physics, body::{Bodies, BodyId, Pieces}, collide::Pose, gravity, joints};

#[derive(Clone, Copy)]
pub(super) struct Binding {
    pub root: InstanceId,
    pub body: BodyId,
    pub local: Pose,
}

struct Lease {
    part: InstanceId,
    users: usize,
    binding: Option<Binding>,
    queued: bool,
}

impl Lease {
    fn enqueue(&mut self, pending: &mut Vec<InstanceId>) {
        if !self.queued {
            self.queued = true;
            pending.push(self.part);
        }
    }
}

#[derive(Default)]
pub(super) struct Endpoints {
    parts: FxHashMap<u32, Lease>,
    roots: FxHashMap<InstanceId, Vec<InstanceId>>,
    pub world: Option<BodyId>,
    pub pending: Vec<InstanceId>,
    pub changed: Vec<InstanceId>,
}

impl Endpoints {
    fn lease(&self, part: InstanceId) -> Option<&Lease> {
        self.parts.get(&part.index).filter(|lease| lease.part == part)
    }

    pub fn binding(&self, part: InstanceId) -> Option<Binding> { self.lease(part)?.binding }

    pub fn at_root(&self, root: InstanceId) -> &[InstanceId] {
        self.roots.get(&root).map_or(&[], Vec::as_slice)
    }

    pub fn retain(&mut self, part: InstanceId) {
        if let Some(lease) = self.parts.get_mut(&part.index) {
            if lease.part == part {
                lease.users += 1;
                lease.enqueue(&mut self.pending);
                return;
            }
            let old = lease.part;
            self.remove(old);
        }
        self.parts.insert(part.index, Lease { part, users: 1, binding: None, queued: true });
        self.pending.push(part);
    }

    pub fn release(&mut self, part: InstanceId) {
        let Some(lease) = self.parts.get_mut(&part.index)
            .filter(|lease| lease.part == part) else { return };
        lease.users -= 1;
        if lease.users == 0 { self.remove(part); }
    }

    fn remove(&mut self, part: InstanceId) {
        if let Some(lease) = self.parts.remove(&part.index)
            && let Some(binding) = lease.binding { self.forget_root(binding.root, part); }
    }

    fn forget_root(&mut self, root: InstanceId, part: InstanceId) {
        if let Some(parts) = self.roots.get_mut(&root) {
            parts.retain(|&p| p != part);
            if parts.is_empty() { self.roots.remove(&root); }
        }
    }

    fn bind(&mut self, part: InstanceId, next: Option<Binding>) {
        let old_root = self.binding(part).map(|b| b.root);
        let new_root = next.map(|b| b.root);
        if old_root != new_root {
            if let Some(root) = old_root { self.forget_root(root, part); }
            if let Some(root) = new_root { self.roots.entry(root).or_default().push(part); }
        }
        self.parts.get_mut(&part.index).expect("retained endpoint").binding = next;
        self.changed.push(part);
    }

    pub fn mark(&mut self, part: InstanceId) {
        if let Some(lease) = self.parts.get_mut(&part.index).filter(|lease| lease.part == part) {
            lease.enqueue(&mut self.pending);
        }
    }

    pub fn mark_root(&mut self, root: InstanceId) {
        if !self.roots.is_empty() && let Some(parts) = self.roots.get(&root) {
            for part in parts {
                if let Some(lease) = self.parts.get_mut(&part.index) { lease.enqueue(&mut self.pending); }
            }
        }
    }
}

impl Bodies {
    fn inertial_world(&mut self, workspace: InstanceId) -> BodyId {
        if let Some(id) = self.endpoints.world { return id; }
        let body = gravity::Body { mass: 1.0, centre: Vec3::ZERO, inertia: glam::Mat3::IDENTITY };
        let id = self.install(None, workspace, &[], body, Some(workspace), &mut Pieces::default());
        self.endpoints.world = Some(id);
        id
    }

    pub fn endpoint_body(&self, part: InstanceId) -> Option<BodyId> {
        if let Some(id) = self.find(part) { return self.live(id).then_some(id); }
        let binding = self.endpoints.binding(part)?;
        (self.live(binding.body) && (self.endpoints.world == Some(binding.body)
            || self.meta[binding.body].root == binding.root)).then_some(binding.body)
    }

    pub fn endpoint_pose(&self, part: InstanceId) -> Option<Pose> {
        let (body, local) = if let Some((_, body, index)) = self.slot(part) {
            if !self.live(body) { return None; }
            (body, self.part_pose[index])
        } else {
            let item = self.endpoints.binding(part)?;
            let id = self.endpoint_body(part)?;
            if self.endpoints.world == Some(id) { return Some(item.local); }
            (id, item.local)
        };
        Some(Pose { pos: self.pos[body], rot: self.rot_mat[body] }.compose(local))
    }
}

impl Physics {
    pub(super) fn resolve_endpoints(&mut self, engine: &Engine, state: &mut State) {
        if self.bodies.endpoints.pending.is_empty() { return; }
        let mut pending = std::mem::take(&mut self.bodies.endpoints.pending);
        for &part in &pending {
            let Some(lease) = self.bodies.endpoints.parts.get_mut(&part.index) else { continue };
            if lease.part != part || !std::mem::take(&mut lease.queued) { continue; }
            let owner = |binding: Binding| (binding.root, binding.body);
            let previous = lease.binding.map(owner);
            let binding = self.endpoint_binding(engine, state, part);
            if let Some(next) = binding && previous != Some(owner(next))
                && self.bodies.inv_mass[next.body] > 0.0 && self.sleep.sleeping(next.body) {
                // A new constraint can first acquire a hidden member while the carrier sleeps.
                // Source activation observes this wake in the same step as the resolved binding.
                self.sleep_changed |= self.sleep.wake(&mut self.bodies, next.body, &mut self.events);
            }
            self.bodies.endpoints.bind(part, binding);
        }
        pending.clear();
        self.bodies.endpoints.pending = pending;
        self.sleep.reserve(self.bodies.meta.len());
    }

    fn endpoint_binding(&mut self, engine: &Engine, state: &mut State, part: InstanceId) -> Option<Binding> {
        if let Some(id) = self.bodies.find(part) && self.bodies.live(id) {
            return Some(Binding { root: self.bodies.meta[id].root, body: id, local: Pose::IDENTITY });
        }
        let reflection = &engine.reflection;
        let workspace = engine.world().workspace;
        let obj = state.dom.get(part)?;
        if !reflection.class(obj.class).is_a(self.names.part)
            || crate::world::world_root_of(state, reflection, self.names.world_root, part) != Some(workspace) { return None; }
        let root = joints::grid_root(state, reflection, part);
        let frame = crate::world::world_cframe(state, engine, part);
        if !frame.is_finite() { return None; }
        let pose = Pose { pos: frame.translation.into(), rot: frame.matrix3.into() };
        let b = &mut self.bodies;
        let mut carrier = b.find(root);
        if carrier.is_none() && state.dom.boolean(root, self.names.participation.anchored) == Some(true) {
            if joints::link_count(state, root) != 0 {
                carrier = joints::assembly_parts(state, reflection, root).iter().find_map(|&p| b.find(p));
            }
            if carrier.is_none() { return Some(Binding { root, body: b.inertial_world(workspace), local: pose }); }
        }
        let body = carrier.filter(|&id| b.live(id))?;
        let inverse = b.rot_mat[body].transpose();
        Some(Binding { root, body, local: Pose { pos: inverse * (pose.pos - b.pos[body]), rot: inverse * pose.rot } })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, RunContext, lua, scheduler};
    use crate::world::{physics::rows, tests::run};
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn retained_visual_endpoints_share_fixed_inertia_and_follow_their_carrier() {
        type Motions = Rc<RefCell<Vec<(InstanceId, BodyId, Option<(Vec3, Vec3)>)>>>;
        struct Observer(Motions);
        impl rows::Source for Observer {
            fn active(&self) -> bool { false }
            fn emit(&mut self, _: &rows::Step<'_>, _: &mut Vec<rows::Row>) {}
            fn endpoints_changed(&mut self, step: &rows::Step<'_>, parts: &[InstanceId]) {
                let mut out = self.0.borrow_mut();
                for &part in parts {
                    if let (Some(id), Some(pose)) = (step.body(part), step.part_pose(part)) {
                        out.push((part, id, step.fixed_endpoint_motion(part, pose.pos + Vec3::X)));
                    }
                }
            }
        }

        let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        let samples = Rc::new(RefCell::new(Vec::new()));
        rows::register(&engine, Observer(samples.clone()));
        // Give the three referenced endpoints high instance indices among unreferenced decorations.
        let visuals = include_str!("../../../tests/data/physics-visual-parts.luau");
        run(&vm, &engine, &format!("(function()\n{visuals}\nend)()()"));
        run(&vm, &engine, r#"
            game:GetService("Players").CharacterAutoLoads = false
            workspace.Gravity = 0
            local function part(name, x, fixed, visible)
                local p = Instance.new("Part")
                p.Name, p.Anchored, p.CFrame = name, fixed, CFrame.new(x, 100, 0)
                p.CanCollide, p.CanTouch, p.CanQuery = visible, visible, visible
                p.Parent = workspace
                return p
            end
            local a, b = part("Left", -12, true, false), part("Right", 12, true, false)
            local root, limb = part("Carrier", 30, false, true), part("Tip", 34, false, false)
            root.RootPriority, limb.Massless = 127, true
            local weld = Instance.new("WeldConstraint")
            weld.Part0, weld.Part1, weld.Parent = root, limb, root
            a.AssemblyLinearVelocity, a.AssemblyAngularVelocity = Vector3.xAxis, Vector3.yAxis
            b.AssemblyLinearVelocity = -2 * Vector3.xAxis
        "#);
        let world = engine.world().workspace;
        let part = |name: &[u8]| engine.state.borrow().dom.find_child(world, name).unwrap();
        let (left, right, tip, carrier) = (part(b"Left"), part(b"Right"), part(b"Tip"), part(b"Carrier"));
        let advance = || scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        let carrier_sleeps = || {
            let state = engine.state.borrow();
            let physics = state.physics.as_ref().unwrap();
            physics.sleep.sleeping(physics.bodies.find(carrier).unwrap())
        };
        for _ in 0..40 { advance(); }
        assert!(carrier_sleeps());
        assert!(engine.state.borrow().physics.as_ref().unwrap().bodies.endpoints.parts.is_empty());
        {
            let mut s = engine.state.borrow_mut();
            for p in [left, left, right, tip] { rows::retain_endpoint(&mut s, p); }
            let ends = &s.physics.as_ref().unwrap().bodies.endpoints;
            assert_eq!(ends.parts.len(), 3);
            assert_eq!(ends.pending, [left, right, tip]);
        }
        advance();
        assert!(!carrier_sleeps());
        for _ in 0..40 { advance(); }
        assert!(carrier_sleeps());
        rows::retain_endpoint(&mut engine.state.borrow_mut(), tip);
        advance();
        assert!(carrier_sleeps());
        rows::release_endpoint(&mut engine.state.borrow_mut(), tip);
        let inspect = |p| {
            let s = engine.state.borrow();
            let bodies = &s.physics.as_ref().unwrap().bodies;
            (bodies.find(p), bodies.endpoint_body(p), bodies.endpoint_pose(p))
        };
        let shared = inspect(left).1.unwrap();
        {
            let state = engine.state.borrow();
            assert_eq!(rows::retained_parts_at_root(&state, left), &[left]);
            assert_eq!(rows::retained_parts_at_root(&state, carrier), &[tip]);
        }
        assert_eq!(inspect(left).0, None);
        assert_eq!(inspect(right).0, None);
        assert_eq!(inspect(right).1, Some(shared));
        assert_eq!(inspect(tip).0, None);
        assert_eq!(inspect(tip).1, inspect(carrier).0);
        assert_ne!(inspect(tip).1, Some(shared));
        assert_eq!(inspect(tip).2.unwrap().pos, Vec3::new(34.0, 100.0, 0.0));
        assert!(samples.borrow().contains(&(left, shared, Some((Vec3::X - Vec3::Z, Vec3::Y)))));
        assert!(samples.borrow().contains(&(right, shared, Some((-2.0 * Vec3::X, Vec3::ZERO)))));
        {
            let s = engine.state.borrow();
            let bodies = &s.physics.as_ref().unwrap().bodies;
            assert_eq!(bodies.inv_mass[shared], 0.0);
            assert!(bodies.meta[shared].parts.is_empty() && bodies.meta[shared].shapes.is_empty());
            assert!(!bodies.awake.contains(&shared));
        }
        rows::release_endpoint(&mut engine.state.borrow_mut(), left);
        run(&vm, &engine, r#"
            workspace.Left.CFrame = CFrame.new(-7,100,0)
            workspace.Carrier.AssemblyLinearVelocity = Vector3.new(12,0,0)
        "#);
        advance();
        assert_eq!(inspect(left).2.unwrap().pos.x, -7.0);
        let root_x = inspect(carrier).2.unwrap().pos.x;
        assert!(root_x > 30.0);
        assert!((inspect(tip).2.unwrap().pos.x - root_x - 4.0).abs() < 1e-5);
        rows::release_endpoint(&mut engine.state.borrow_mut(), left);
        assert_eq!(inspect(left).1, None);
        run(&vm, &engine, r#"
            local w = Instance.new("WorldModel")
            w.Parent = workspace
            workspace.Right.Parent = w
        "#);
        advance();
        assert_eq!(inspect(right).1, None);
        run(&vm, &engine, r#"
            workspace.WorldModel.Right.Parent = workspace
            workspace.Carrier.WeldConstraint:Destroy()
        "#);
        advance();
        assert_eq!(inspect(right).1, Some(shared));
        assert_eq!(inspect(tip).1, inspect(tip).0);
        assert_ne!(inspect(tip).1, inspect(carrier).0);
    }
}

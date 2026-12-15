use super::*;
use crate::world::physics::collide::Pose;
use crate::{Options, lua};
use mlua::Lua;
use rbx_dom_weak::{InstanceBuilder, WeakDom, types as dom};

pub(crate) const SHEET_HULL: &str = "Q1NHUEhTCAAAAAEAKLUv/SCgVQIAlAIBAAAACAAAAAwXBGDAwJqZGb4AAEDAAADAQJqZGT4AAEBAP7UKQD7AQA4gwDAYPRj4kitj2275ZGyD4r5APxhBEAAH8ME26BE=";
const UNION_DEFAULT: &str = "Q1NHUEhTCAAAAAYAKLUv/WAEAHUDANQDAgAAABAAAAAYAAAACAAAAAwALsBAwAAAwL9AQAAAwD8p7lMLtxsAAAA/AAAAwD/AQIAAwL8APwA/wL+AvxegcNRGxvoGACsg2g5OXJIjcdApLwDZnLf4ub/vy34Yk9PD6Bx4lrXWCdeZwzBT";

fn tetra(engine: &Engine, class: &str, with_mass: bool) -> InstanceId {
    tetra_center(engine, class, with_mass, Vec3::splat(0.5))
}

fn tetra_center(engine: &Engine, class: &str, with_mass: bool, centre: Vec3) -> InstanceId {
    tetra_sized(engine, class, with_mass, centre, Vec3::splat(2.0), Vec3::splat(2.0))
}

fn tetra_sized(engine: &Engine, class: &str, with_mass: bool, centre: Vec3, initial: Vec3, size: Vec3) -> InstanceId {
    // Four points at the origin and at distance two along each axis, saved at Default fidelity.
    let bytes = base64::decode("Q1NHUEhTCAAAAAIAKLUv/SBwBQEAYAEAAAAEBzAAQC8AQAgAPymsvNf9+BLMne3FBaxAd7U=").unwrap();
    let uniform = |v| dom::Vector3::new(v, v, v);
    let mut part = InstanceBuilder::new(class)
        .with_property("InitialSize", dom::Vector3::new(initial.x, initial.y, initial.z))
        .with_property("Size", dom::Vector3::new(size.x, size.y, size.z));
    if class == "UnionOperation" {
        part = part.with_property("PhysicsData", dom::BinaryString::from(bytes));
    } else {
        part = part.with_property("PhysicalConfigData", dom::SharedString::new(bytes));
    }
    if with_mass {
        part = part.with_property("UnscaledVolume", 4.0f32 / 3.0)
            .with_property("UnscaledCofm", dom::Vector3::new(centre.x, centre.y, centre.z))
            .with_property("UnscaledVolInertiaDiags", uniform(0.4))
            .with_property("UnscaledVolInertiaOffDiags", uniform(1.0 / 15.0));
    }
    let model = WeakDom::new(InstanceBuilder::new("DataModel").with_child(part));
    crate::project::convert_instances(engine, &model, model.root().children(), Some(engine.world().workspace))[0]
}

#[test]
fn zero_initial_axes_keep_finite_hull_scaling_and_use_box_mass() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let stored = Vec3::splat(2.0);
    let mesh = tetra_sized(&engine, "MeshPart", true, Vec3::splat(0.5), Vec3::new(2.0, 0.0, 2.0), stored);
    let legacy = tetra_sized(&engine, "MeshPart", true, Vec3::splat(0.5), Vec3::ZERO, stored);
    let stretched = Vec3::new(4.0, 6.0, 8.0);
    let resized = tetra_sized(&engine, "MeshPart", true, Vec3::splat(0.5), Vec3::ZERO, stretched);
    let state = engine.state.borrow();
    for (height, expected_mass) in [(2.0, 8.0), (0.001, 0.2), (0.5, 2.0)] {
        let size = Vec3::new(2.0, height, 2.0);
        let (pieces, scale) = geometry(&state, mesh, size).unwrap();
        assert_eq!(pieces.len(), 1);
        assert_eq!(scale, Vec3::new(1.0, height.max(0.05), 1.0));
        assert_eq!(geometry(&state, legacy, size).unwrap().1, Vec3::new(1.0, height.max(0.05) * 0.5, 1.0));
        let (weight, tensor, centre) = mass(&state, mesh, size, 1.0).unwrap();
        assert_eq!((weight, centre), (expected_mass, Vec3::ZERO));
        assert!(tensor.is_finite());
    }
    assert!(geometry(&state, mesh, Vec3::new(1.0, f32::NAN, 1.0)).is_none());
    assert!(geometry(&state, mesh, Vec3::new(1.0, f32::INFINITY, 1.0)).is_none());
    for part in [legacy, resized] {
        assert_eq!(geometry(&state, part, stretched).unwrap().1, Vec3::new(2.0, 3.0, 4.0));
        let (weight, tensor, centre) = mass(&state, part, stretched, 1.0).unwrap();
        assert_eq!((weight, centre), (192.0, Vec3::ZERO));
        assert_eq!(tensor, Mat3::from_diagonal(Vec3::new(1600.0, 1279.9999, 831.99994)));
    }
}

#[test]
fn file_mass_and_collision_are_independent_and_scaled_in_the_original_part_frame() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra(&engine, "MeshPart", true);
    let union = tetra(&engine, "UnionOperation", true);
    let legacy = tetra(&engine, "MeshPart", false);
    let mut state = engine.state.borrow_mut();
    let size = Vec3::new(3.0, 1.0, 4.0);
    for part in [mesh, union] {
        assert_eq!(fidelity_name(&state, part), Some("Default"));
        let (weight, tensor, centre) = mass(&state, part, size, 1.0).unwrap();
        assert_eq!(weight, 2.0);
        assert_eq!(centre, Vec3::new(0.75, 0.25, 1.0));
        assert!(tensor.abs_diff_eq(Mat3::from_cols(
            Vec3::new(1.275, 0.075, 0.3), Vec3::new(0.075, 1.875, 0.1), Vec3::new(0.3, 0.1, 0.75)), 1e-6));
    }
    let boxed = (12.0, Mat3::from_diagonal(Vec3::new(17.0, 25.0, 9.999999)), Vec3::ZERO);
    assert_eq!(mass(&state, legacy, size, 1.0), Some(boxed));
    let cache = state.mesh_collision.as_ref().unwrap().surfaces.get().unwrap();
    assert!(cache.borrow().by_content.values().flatten().filter_map(Weak::upgrade).all(|s| s.pieces.borrow().is_none()),
        "mass reads constructed the collision hulls");
    let (a, scale) = geometry(&state, mesh, size).unwrap();
    let (b, original) = geometry(&state, union, Vec3::splat(2.0)).unwrap();
    assert!(Rc::ptr_eq(&a, &b));
    assert_eq!(a.len(), 1);
    assert_eq!((a[0].centre, a[0].half), (Vec3::ONE, Vec3::ONE));
    assert_eq!(scale, Vec3::new(1.5, 0.5, 2.0));
    assert_eq!(original, Vec3::ONE);
    assert!(Rc::ptr_eq(&a, &geometry(&state, legacy, size).unwrap().0));
    apply(&mut state, legacy, mesh);
    assert_eq!(mass(&state, mesh, size, 1.0), Some(boxed));
    apply(&mut state, union, mesh);
    assert_eq!(mass(&state, mesh, size, 2.5).unwrap().0, 5.0);
    drop(state);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load("return function(p) p.Size=Vector3.new(3,1,4); return p.MeshSize == Vector3.one * 2 end")
        .set_environment(env).eval::<mlua::Function>().unwrap();
    assert!(check.call::<bool>(lua::instance_value(&lua, &engine, union).unwrap()).unwrap());
}

#[test]
fn a_client_can_decode_a_shared_file_before_any_server_part_uses_it() {
    let server = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let client = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let server_lua = Lua::new();
    let client_lua = Lua::new();
    lua::start(&server_lua, &server).unwrap();
    lua::start(&client_lua, &client).unwrap();
    let sent = tetra(&server, "MeshPart", true);
    let other = tetra(&server, "UnionOperation", true);
    let copy = tetra(&client, "MeshPart", true);
    let source = binding(&server.state.borrow(), sent).unwrap();
    receive(&mut client.state.borrow_mut(), copy, source);
    let size = Vec3::splat(2.0);
    let (client_hulls, _) = geometry(&client.state.borrow(), copy, size).unwrap();
    let (server_hulls, _) = geometry(&server.state.borrow(), other, size).unwrap();
    assert!(Rc::ptr_eq(&client_hulls, &server_hulls));
}

#[test]
fn saved_center_outside_the_collision_bounds_uses_the_scaled_padded_box_tensor() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let part = tetra_center(&engine, "MeshPart", true, Vec3::new(0.125, -0.25, 0.375));
    let (weight, tensor, centre) = mass(&engine.state.borrow(), part, Vec3::new(3.0, 1.0, 4.0), 1.0).unwrap();
    assert_eq!(weight, 2.0);
    assert_eq!(centre, Vec3::new(1.5, 0.5, 2.0));
    assert!(tensor.abs_diff_eq(Mat3::from_diagonal(Vec3::new(17.03695, 25.05363, 10.02385)), 1e-5));
}

#[test]
fn mass_limits_use_scaled_bounds_and_an_absolute_center_tolerance() {
    let bounds = Some(Bounds::Local { min: Vec3::ZERO, max: Vec3::splat(2.0) });
    let mut mass = Mass { bounds, moments: Moments {
        volume: 9.0, centre: Vec3::splat(0.5), diag: Vec3::splat(0.4), cross: Vec3::splat(1.0 / 15.0),
    } };
    let sample = |m: &Mass, x| m.scaled(Vec3::new(2.0 * x, 2.0, 2.0), Vec3::new(x, 1.0, 1.0), 1.0, false);
    for (x, expected_mass, ixx) in [(1.0, 8.012005, 0.35608914), (4.0, 32.036015, 1.423823), (0.25, 2.006004, 0.08915575)] {
        let (weight, tensor, _) = sample(&mass, x);
        assert!((weight - expected_mass).abs() < 5e-6);
        assert!((tensor.x_axis.x - ixx).abs() < 2e-6);
    }
    mass.moments.volume = 4.0 / 3.0;
    mass.moments.centre.x = -0.001;
    assert_eq!(sample(&mass, 1.0).2, mass.moments.centre);
    assert_eq!(sample(&mass, 4.0).2, Vec3::new(4.0, 1.0, 1.0));
    mass.moments.centre.x = -0.00101;
    assert_eq!(sample(&mass, 1.0).2, Vec3::ONE);
    assert_eq!(sample(&mass, 0.25).2.x, -0.00101 * 0.25);
    mass.moments.centre.x = -0.004;
    assert_eq!(sample(&mass, 0.25).2, Vec3::new(0.25, 1.0, 1.0));
}

#[test]
fn a_partial_saved_mass_record_is_nan_before_and_after_parenting() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let size = dom::Vector3::new(2.0, 2.0, 2.0);
    let model = WeakDom::new(InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("MeshPart")
        .with_property("InitialSize", size).with_property("Size", size).with_property("UnscaledVolume", 9.0f32)));
    let part = crate::project::convert_instances(&engine, &model, model.root().children(), None)[0];
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let inspect = lua.load(r#"
        return function(p)
            p.Anchored, p.CanCollide = true, false
            assert(p.Mass ~= p.Mass and p.AssemblyMass ~= p.AssemblyMass)
            p.Parent = workspace
            assert(p.AssemblyMass == math.huge)
            p.Anchored = false
            assert(p.Mass ~= p.Mass and p.AssemblyMass ~= p.AssemblyMass)
            assert(p.AssemblyCenterOfMass.X ~= p.AssemblyCenterOfMass.X)
            assert(p.Position == Vector3.zero)
            local torque = p:AngularAccelerationToTorque(Vector3.xAxis)
            local accel = p:TorqueToAngularAcceleration(Vector3.xAxis)
            assert(torque.X ~= torque.X and accel.X ~= accel.X)
            return function()
                local position = p.Position
                assert(position.X ~= position.X and position.Y ~= position.Y and position.Z ~= position.Z)
                local torque = p:AngularAccelerationToTorque(Vector3.xAxis, Vector3.zero)
                assert(torque.X == math.huge and torque.Y == math.huge and torque.Z == math.huge)
            end
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    let after_step = inspect.call::<mlua::Function>(lua::instance_value(&lua, &engine, part).unwrap()).unwrap();
    crate::world::physics::step(&engine, 1.0 / 60.0);
    after_step.call::<()>(()).unwrap();
}

#[test]
fn a_welded_partial_mass_uses_the_root_centre_and_identity_for_torque_reads() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let partial = tetra_center(&engine, "MeshPart", true, Vec3::NAN);
    let complete = tetra(&engine, "MeshPart", true);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load(r#"
        return function(mesh, complete)
            local root = Instance.new("Part")
            local unit = PhysicalProperties.new(1, .5, 0)
            root.Size, root.CustomPhysicalProperties, root.RootPriority = Vector3.one * 2, unit, 100
            root.Position, root.Parent = Vector3.new(12, 160, 40), workspace
            for _, p in {mesh, complete} do
                p.Anchored, p.Massless, p.RootPriority, p.CustomPhysicalProperties = false, true, -100, unit
                p.Position = root.Position + Vector3.xAxis * 3
            end
            local w = Instance.new("WeldConstraint")
            w.Part0, w.Part1, w.Parent = root, mesh, root
            local probe, spin = Vector3.new(1,2,-3), Vector3.new(.25,-.5,.75)
            for _, excluded in {true,false} do
                mesh.Massless = excluded
                for _, p in {root, mesh} do
                    assert(p.AssemblyRootPart == root)
                    assert(p:AngularAccelerationToTorque(probe, spin) == probe)
                    assert(p:TorqueToAngularAcceleration(probe, spin) == probe)
                    assert(p.AssemblyCenterOfMass == root.Position)
                    if excluded then assert(p.AssemblyMass == 8) else assert(p.AssemblyMass ~= p.AssemblyMass) end
                end
                if excluded then assert(mesh.Mass == 0) else assert(mesh.Mass ~= mesh.Mass) end
            end
            w.Part1 = complete
            assert((root:AngularAccelerationToTorque(probe) - probe * (16/3)).Magnitude < .00001)
            complete.Massless = false
            assert(root:AngularAccelerationToTorque(probe, spin) == Vector3.new(8.910714149475098,35.92142868041992,-64.54643249511719))
            assert(complete:TorqueToAngularAcceleration(probe, spin) == Vector3.new(.12044187635183334,.25310057401657104,-.02966410294175148))
            root.CustomPhysicalProperties = PhysicalProperties.new(0/0, .5, 0)
            assert(root.AssemblyCenterOfMass == root.Position)
            assert(complete:TorqueToAngularAcceleration(probe, spin) == probe)
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    let instance = |id| lua::instance_value(&lua, &engine, id).unwrap();
    check.call::<()>((instance(partial), instance(complete))).unwrap();
}

#[test]
fn a_rotated_weld_uses_the_stored_joint_frame_for_inertia() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let part = tetra(&engine, "MeshPart", true);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load(r#"
        return function(mesh)
            local root = Instance.new("Part")
            local unit = PhysicalProperties.new(1, .5, 0)
            root.Size, root.CustomPhysicalProperties, root.RootPriority = Vector3.one * 2, unit, 100
            root.Anchored, mesh.Anchored = true, true
            root.CFrame, root.Parent = CFrame.new(8192,7563,-8954) * CFrame.Angles(.27,-.63,.18), workspace
            mesh.CustomPhysicalProperties, mesh.RootPriority = unit, -100
            mesh.CFrame = root.CFrame * CFrame.new(3,0,0)
            local weld = Instance.new("WeldConstraint")
            weld.Part0, weld.Part1, weld.Parent = root, mesh, root
            root.Anchored, mesh.Anchored = false, false
            local probe, spin = Vector3.new(1,2,-3), Vector3.new(.25,-.5,.75)
            for _, p in {root, mesh} do
                assert(p.AssemblyRootPart == root)
                assert(p.AssemblyCenterOfMass == Vector3.new(8192.3447265625,7563.0634765625,-8953.6298828125))
                assert(p:AngularAccelerationToTorque(probe, spin) == Vector3.new(36.86104202270508,39.492576599121094,-51.25652313232422))
                assert(p:TorqueToAngularAcceleration(probe, spin) == Vector3.new(-.2656157910823822,.2331739068031311,-.08789476752281189))
            end
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    check.call::<()>(lua::instance_value(&lua, &engine, part).unwrap()).unwrap();
}

#[test]
fn a_welded_tetrahedron_accumulates_child_tensors_in_each_parent_frame() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let part = tetra(&engine, "MeshPart", true);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load(r#"
        return function(mesh)
            local unit = PhysicalProperties.new(1, .5, 0)
            local first = CFrame.new(2.1875,-.40625,2.6875) * CFrame.Angles(-.17,.23,.34)
            local last = CFrame.new(-1.125,2.75,.5625) * CFrame.Angles(.41,-.16,.22)
            local function join(a, b)
                local weld = Instance.new("WeldConstraint")
                weld.Part0, weld.Part1, weld.Parent = a, b, a
            end
            local distant = CFrame.new(8192,7563,-8954) * CFrame.Angles(.27,-.63,.18)
            local probe, spin = Vector3.new(1,2,-3), Vector3.new(.25,-.5,.75)
            for _, row in {
                { chain = true, pose = CFrame.identity,
                    spinning = Vector3.new(40.9832687, 44.5910263, -65.7045975),
                    inverse = Vector3.new(0.00472650491, 0.0948998332, -0.145118311), inverseSpin = Vector3.new(0.00191228418, 0.284989268, -0.0325538367) },
                { chain = false, pose = CFrame.identity,
                    spinning = Vector3.new(66.6430588, 29.6715927, -88.7479172),
                    inverse = Vector3.new(-0.109740749, 0.202318579, -0.167730242), inverseSpin = Vector3.new(0.0267995633, 0.487108231, -0.0739025325) },
                { chain = false, pose = distant,
                    spinning = Vector3.new(57.2053299, 11.8638687, -57.0454216),
                    inverse = Vector3.new(-0.0892909542, 0.292015493, -0.268342286), inverseSpin = Vector3.new(0.0972736552, 0.35870114, -0.273627043) },
            } do
                local root, middle, leaf = mesh:Clone(), Instance.new("Part"), mesh:Clone()
                for _, part in {root, middle, leaf} do
                    part.Anchored, part.CanCollide, part.CustomPhysicalProperties, part.Parent = true, false, unit, workspace
                end
                root.CFrame, root.RootPriority = row.pose, 100
                middle.Size, middle.CFrame, middle.RootPriority = Vector3.new(1.25,2.5,2), row.pose * first, -50
                local parent = if row.chain then middle else root
                leaf.CFrame, leaf.RootPriority = parent.CFrame * last, -100
                join(root, middle)
                join(parent, leaf)
                leaf.Anchored, middle.Anchored, root.Anchored = false, false, false
                for _, part in {root, middle, leaf} do
                    assert(part.AssemblyRootPart == root)
                    assert(part:AngularAccelerationToTorque(probe, spin) == row.spinning)
                    assert(part:TorqueToAngularAcceleration(probe) == row.inverse)
                    assert(part:TorqueToAngularAcceleration(probe, spin) == row.inverseSpin)
                end
                root:Destroy(); middle:Destroy(); leaf:Destroy()
            end
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    check.call::<()>(lua::instance_value(&lua, &engine, part).unwrap()).unwrap();
}

#[test]
fn disabled_mesh_physics_preserves_the_file_without_decoding_it() {
    let engine = Engine::new(Options { physics: false, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let part = tetra(&engine, "MeshPart", true);
    let state = engine.state.borrow();
    assert!(state.mesh_collision.is_none());
    assert!(mass(&state, part, Vec3::ONE, 1.0).is_none());
    assert!(geometry(&state, part, Vec3::ONE).is_none());
    assert!(state.dom.at(part).cold().unmodeled.as_ref().unwrap().bytes("PhysicalConfigData").unwrap().starts_with(b"CSGPHS"));
}

#[test]
fn touching_parts_finds_the_saved_mesh_overhang_in_both_directions() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra(&engine, "MeshPart", true);
    let probe = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let environment = lua::modules::environment(&lua, &engine, probe).unwrap();
    let check = lua.load(r#"
        return function(mesh)
            mesh.Anchored, mesh.CFrame, mesh.Size = true, CFrame.identity, Vector3.new(128, 2, 2)
            local box = Instance.new("Part")
            box.Size, box.Parent = Vector3.new(.45, .3, .6), workspace
            box.Touched:Connect(function() end)
            for _, collidable in {true, false} do
                box.CanCollide = collidable
                for _, row in {{90, true}, {-40, false}} do
                    box.Position = Vector3.new(row[1], .25, .15)
                    assert((table.find(mesh:GetTouchingParts(), box) ~= nil) == row[2])
                    assert((table.find(box:GetTouchingParts(), mesh) ~= nil) == row[2])
                end
            end
        end
    "#).set_environment(environment).eval::<mlua::Function>().unwrap();
    check.call::<()>(lua::instance_value(&lua, &engine, mesh).unwrap()).unwrap();
}

#[test]
fn a_ball_meets_the_saved_tetrahedron_outside_its_nominal_box() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra(&engine, "MeshPart", true);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let scene = lua.load(r#"
        return function(mesh)
            mesh.Anchored, mesh.Position = true, Vector3.new(0, 64, 0)
            local function ball(x, z)
                local b = Instance.new("Part")
                b.Shape, b.Size = Enum.PartType.Ball, Vector3.one * 0.2
                b.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
                b.Position, b.Parent = mesh.Position + Vector3.new(x, 3, z), workspace
                return b
            end
            local slope, gap = ball(1.3, 0.2), ball(-0.6, -0.6)
            return function()
                return slope.AssemblyLinearVelocity.X, gap.Position.Y - mesh.Position.Y
            end
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    let observe = scene.call::<mlua::Function>(lua::instance_value(&lua, &engine, mesh).unwrap()).unwrap();
    for _ in 0..24 { crate::world::physics::step(&engine, 1.0 / 60.0); }
    let (sideways, gap_y) = observe.call::<(f32, f32)>(()).unwrap();
    assert!(sideways > 0.1, "the ball missed the sloping face beyond Size / 2: {sideways}");
    assert!(gap_y < -3.0, "the empty corner caught a ball at {gap_y}");
}

#[test]
fn applying_the_same_size_mesh_refreshes_luau_mass_reads_on_a_welded_member_and_its_clone() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let source = tetra(&engine, "MeshPart", true);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load(r#"
        return function(source)
            local unit = PhysicalProperties.new(1, 0.5, 0)
            source.CustomPhysicalProperties = unit
            local target = Instance.new("MeshPart")
            assert(source.CollisionFidelity == Enum.CollisionFidelity.Default)
            assert(target.CollisionFidelity == Enum.CollisionFidelity.Box)
            target.CustomPhysicalProperties, target.Size = unit, Vector3.one * 2
            target.CFrame, target.Parent = CFrame.new(0, 20, 0), workspace
            local block = Instance.new("Part")
            block.Size, block.CustomPhysicalProperties = Vector3.one, PhysicalProperties.new(2, 0.5, 0)
            block.CFrame, block.Parent = target.CFrame * CFrame.new(3, 4, 0.5), workspace
            local weld = Instance.new("WeldConstraint")
            weld.Part0, weld.Part1, weld.Parent = target, block, block
            assert(target.AssemblyMass == 10)
            local oldCentre = target.AssemblyCenterOfMass
            target:ApplyMesh(source)
            assert(target.CollisionFidelity == Enum.CollisionFidelity.Default)
            assert(math.abs(target:GetMass() - 4/3) < 1e-5)
            assert(math.abs(block.AssemblyMass - 10/3) < 1e-5)
            local centre = target.CFrame:PointToObjectSpace(block.AssemblyCenterOfMass)
            assert((centre - Vector3.new(2, 2.6, 0.5)).Magnitude < 1e-5)
            assert(oldCentre ~= block.AssemblyCenterOfMass)
            local copy = target:Clone()
            copy.Size, copy.Parent = Vector3.new(3, 1, 4), workspace
            assert(math.abs(copy.Mass - 2) < 1e-5)
            assert((copy.CFrame:PointToObjectSpace(copy.AssemblyCenterOfMass) - Vector3.new(0.75, 0.25, 1)).Magnitude < 1e-5)
            assert((copy:AngularAccelerationToTorque(Vector3.xAxis, Vector3.zero) - Vector3.new(1.275, 0.075, 0.3)).Magnitude < 1e-5)
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    check.call::<()>(lua::instance_value(&lua, &engine, source).unwrap()).unwrap();
}

#[test]
fn two_authored_blocks_keep_their_visual_mass_at_each_fidelity() {
    let mut triangles = Vec::new();
    for (centre, half) in [(Vec3::new(-2.0, -0.5, -0.5), Vec3::ONE), (Vec3::new(2.5, 0.75, 1.0), Vec3::new(0.5, 0.75, 0.5))] {
        let corners: [Vec3; 8] = std::array::from_fn(|bits| centre + half * Vec3::new(
            if bits & 1 == 0 { -1.0 } else { 1.0 }, if bits & 2 == 0 { -1.0 } else { 1.0 }, if bits & 4 == 0 { -1.0 } else { 1.0 }));
        for [a, b, c, d] in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 4, 6, 2], [1, 3, 7, 5], [0, 1, 5, 4], [2, 6, 7, 3]] {
            triangles.push([corners[a], corners[b], corners[c]]);
            triangles.push([corners[a], corners[c], corners[d]]);
        }
    }
    for (fidelity, count) in [(Fidelity::Box, None), (Fidelity::Hull, Some(1)), (Fidelity::Default, Some(2)), (Fidelity::Precise, Some(2))] {
        let shape = Created::new(triangles.iter().copied(), fidelity);
        let (mass, inertia, centre) = shape.moments().unwrap().scaled(Vec3::ONE);
        assert_eq!(mass, 9.5);
        assert!(centre.abs_diff_eq(Vec3::new(-1.289474, -0.302632, -0.263158), 1e-6));
        assert!(inertia.x_axis.abs_diff_eq(Vec3::new(10.55537, -7.105263, -8.526316), 1e-5));
        assert_eq!(shape.pieces().map(|pieces| pieces.len()), count);
    }
}

#[test]
fn a_saved_tetrahedron_keeps_its_sharp_query_vertices_when_admitted_to_either_solver() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra(&engine, "MeshPart", true);
    let state = engine.state.borrow();
    let size = Vec3::new(3.0, 1.0, 4.0);
    let (pieces, query_scale) = geometry(&state, mesh, size).unwrap();
    for next_generation in [true, false] {
        let mut count = 0;
        assert!(colliders(&state, mesh, size, next_generation, |shape, pose, centre, half| {
            count += 1;
            let (hull, scale) = match shape {
                Shape::CookedHull { hull, scale } if next_generation => (hull, scale),
                Shape::Hull { hull, scale } if !next_generation => (hull, scale),
                _ => panic!("unexpected collider for solver"),
            };
            assert!(Arc::ptr_eq(&hull, &pieces[0].hull));
            let rim = if next_generation { 0.05 } else { 0.0 };
            assert!(scale.abs_diff_eq(query_scale - Vec3::splat(rim), 2e-7));
            assert!((pose.pos + centre).abs_diff_eq(query_scale, 2e-7));
            assert!(half.abs_diff_eq(query_scale, 2e-7));
        }));
        assert_eq!(count, 1);
    }
    let (again, scale) = geometry(&state, mesh, size).unwrap();
    assert!(Rc::ptr_eq(&pieces, &again));
    assert_eq!(scale, query_scale);
}

#[test]
fn shed_decoded_releases_cached_hulls_and_rebuilds_identically() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra(&engine, "MeshPart", true);
    let state = engine.state.borrow();
    let size = Vec3::new(3.0, 1.0, 4.0);
    let (before_pieces, before_tree, before_scale) = ray_geometry(&state, mesh, size).unwrap();
    let before_verts: Vec<Vec<[u32; 3]>> = before_pieces
        .iter()
        .map(|p| p.hull.vertices().iter().map(|v| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]).collect())
        .collect();
    let weak_pieces = Rc::downgrade(&before_pieces);
    drop((before_pieces, before_tree));
    assert!(weak_pieces.upgrade().is_some(), "surface should hold decoded pieces before shedding");

    state.mesh_collision.as_ref().unwrap().shed_decoded();
    assert!(weak_pieces.upgrade().is_none(), "shed_decoded should release cached file-backed pieces");

    let (after_pieces, _, after_scale) = ray_geometry(&state, mesh, size).unwrap();
    let after_verts: Vec<Vec<[u32; 3]>> = after_pieces
        .iter()
        .map(|p| p.hull.vertices().iter().map(|v| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]).collect())
        .collect();
    assert_eq!(after_scale, before_scale);
    assert_eq!(after_verts, before_verts);
}

#[test]
fn disjoint_union_contacts_reach_the_measured_support_planes() {
    use crate::world::physics::collide::{Manifold, collide};

    let bytes = base64::decode(UNION_DEFAULT).unwrap();
    let saved::Geometry::Pieces(groups) = saved::decode(&bytes).unwrap() else { panic!("expected the saved union") };
    let pieces: Vec<_> = groups.iter().map(|vertices| Piece::new(vertices).unwrap()).collect();
    let original = Vec3::new(6.0, 3.0, 3.0);
    let floor = Shape::Box { half: Vec3::new(20.0, 1.0, 20.0) };
    // At the final orientations of these three 0.747 drops the two-piece union supported a plane
    // at the measured offsets. Shrinking about each piece's centre moves it by 0.0406–0.0424 studs.
    for (size, direction, support) in [
        (original, Vec3::new(0.4506206, 0.8921187, 0.03263768), 2.720228),
        (Vec3::new(0.72, 0.51, 0.84), Vec3::new(0.4321156, 0.9018164, 0.001813004), 0.3694991),
        (Vec3::new(2.1, 4.5, 0.9), Vec3::new(0.4548594, 0.889855, 0.03551047), 2.476745),
    ] {
        let n = direction.normalize();
        let rot = Mat3::from_quat(glam::Quat::from_rotation_arc(Vec3::Y, -n));
        for delta in [-0.0001, 0.0001] {
            let pose = Pose { pos: n * (support + delta + 1.0), rot };
            let mut touching = false;
            cooked_colliders(&pieces, size, size / original, |shape, local, _, _| {
                touching |= collide(&shape, &local, &floor, &pose, 0.0, &mut Manifold::default());
            });
            assert_eq!(touching, delta < 0.0, "Size {size}, plane {support} + {delta}");
        }
    }
}

#[test]
fn flat_mesh_mass_uses_the_physical_thickness_scale_and_the_collision_volume_limit() {
    use crate::world::physics::collide::{Manifold, Pose, collide};

    let corners = [Vec3::new(-3.0, 0.0, -1.5), Vec3::new(-3.0, 0.0, 1.5),
        Vec3::new(3.0, 0.0, 1.5), Vec3::new(3.0, 0.0, -1.5)];
    for (fidelity, expected, ixx) in [(Fidelity::Box, 0.036018, 0.04576257),
                                      (Fidelity::Hull, 45.0, 57.174_62),
                                      (Fidelity::Default, 0.018009, 0.02288128)] {
        let shape = Created::new([[0, 1, 2], [0, 2, 3]].into_iter().map(|f| f.map(|i| corners[i])), fidelity);
        let mass = Mass { moments: shape.moments().unwrap(), bounds: shape.collision_bounds() };
        let (weight, tensor, centre) = mass.scaled(Vec3::new(6.0, 0.001, 3.0), Vec3::new(1.0, 50.0, 1.0), 1.0, false);
        assert!((weight - expected).abs() < 1e-5, "{weight}");
        assert!((tensor.x_axis.x - ixx).abs() < 1e-5, "{}", tensor.x_axis.x);
        assert_eq!(centre, Vec3::ZERO);
        if matches!(fidelity, Fidelity::Hull) {
            let pieces = shape.pieces().unwrap();
            let piece = &pieces[0];
            assert!(piece.half.abs_diff_eq(Vec3::new(6.0, 0.15, 3.0), 1e-6));
            let original = Vec3::new(6.0, 0.001, 3.0);
            for (height, top) in [(0.001, 0.0), (0.05, 0.0), (0.5, 60.0), (5.0, 735.0)] {
                let size = Vec3::new(6.0, height, 3.0);
                let scale = size.max(Vec3::splat(0.05)) / original;
                let contact = piece.sheet_contact_scale(size, original, scale);
                assert!((piece.half.y * contact.y - top).abs() <= 0.0001);
                let shape = Shape::Hull { hull: piece.hull.clone(), scale: contact };
                let pose = Pose { pos: Vec3::new(4.5, top + 0.19, 0.2), ..Pose::IDENTITY };
                let mut hit = Manifold::default();
                assert!(collide(&shape, &Pose::IDENTITY, &Shape::Ball { r: 0.2 }, &pose, 0.0, &mut hit));
                assert!(hit.normal.abs_diff_eq(Vec3::Y, 1e-6));
            }
        }
    }
}

#[test]
fn the_arms_of_a_tilted_concave_mesh_are_solid_and_its_inside_corner_is_open() {
    // All six Precise sites on the tilted L repeated in both 0.747 query-cross takes.
    let rotation = Mat3::from_rotation_x(0.29) * Mat3::from_rotation_y(-0.31) * Mat3::from_rotation_z(0.23);
    let outline = [(-2.0,-2.0),(2.0,-2.0),(2.0,-1.0),(-1.0,-1.0),(-1.0,2.0),(-2.0,2.0)];
    let cap = |y| outline.map(|(x,z)| rotation * Vec3::new(x,y,z));
    let (low, high) = (cap(-0.5), cap(0.5));
    let mut triangles = Vec::new();
    for i in 1..outline.len()-1 {
        triangles.push([low[0], low[i], low[i+1]]);
        triangles.push([high[0], high[i+1], high[i]]);
    }
    for i in 0..outline.len() {
        let j = (i + 1) % outline.len();
        triangles.push([low[i], high[i], high[j]]);
        triangles.push([low[i], high[j], low[j]]);
    }
    let mesh = Created::new(triangles.into_iter(), Fidelity::Precise);
    let pieces = mesh.pieces().unwrap();
    let ball = Shape::Ball { r: 0.06 };
    for (x,z,expected) in [(-1.6,1.0,true),(1.0,-1.6,true),(-1.6,-1.6,true),(0.0,0.0,false),(-0.7,-0.7,false),(2.5,2.5,false)] {
        let pose = Pose { pos: rotation * Vec3::new(x,0.0,z), ..Pose::IDENTITY };
        let hit = pieces.iter().any(|piece| {
            let hull = Shape::Hull { hull: piece.hull.clone(), scale: Vec3::ONE };
            crate::world::physics::collide::proximity(&ball, &pose, glam::DVec3::ZERO, &hull, &Pose::IDENTITY)
                .is_some_and(|p| p.distance <= 0.0)
        });
        assert_eq!(hit, expected, "site ({x},{z})");
    }
}

#[test]
fn an_open_triangle_uses_its_area_centroid_and_normal_thickness() {
    let triangle = [Vec3::new(-3.0, -1.0, -1.5), Vec3::new(-3.0, -1.0, 1.5), Vec3::new(3.0, 1.0, -1.5)];
    let shape = Created::new([triangle].into_iter(), Fidelity::Default);
    let (volume, inertia, center) = shape.moments().unwrap().scaled(Vec3::ONE);
    assert!((volume - 0.47434166).abs() < 1e-6);
    assert!(center.abs_diff_eq(Vec3::new(-1.0, -1.0 / 3.0, -0.5), 1e-6));
    assert!(inertia.x_axis.abs_diff_eq(Vec3::new(0.342669, -0.3161981, 0.23717083), 1e-6));
    let mut flat = triangle;
    for v in &mut flat { v.y = 0.0; }
    let shape = Created::new([flat].into_iter(), Fidelity::Hull);
    let (mass, tensor, center) = shape.moments().unwrap().scaled(Vec3::new(1.0, 50.0, 1.0));
    assert_eq!(mass, 22.5);
    assert_eq!(center, Vec3::new(-1.0, 0.0, -0.5));
    assert!(tensor.x_axis.abs_diff_eq(Vec3::new(22.96231, 0.0, 11.25), 1e-5));
}

#[test]
fn an_off_center_box_request_makes_a_hull_at_the_original_bounds() {
    let delta = Vec3::new(7.0, -2.0, 4.0);
    let vertices = [Vec3::ZERO, Vec3::X * 2.0, Vec3::Y * 2.0, Vec3::Z * 2.0].map(|p| p + delta);
    let shape = Created::new([[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]].into_iter().map(|f| f.map(|i| vertices[i])), Fidelity::Box);
    let pieces = shape.pieces().unwrap();
    assert_eq!(shape.fidelity_name(), "Hull");
    assert_eq!(pieces.len(), 1);
    assert_eq!((pieces[0].centre, pieces[0].half), (delta + Vec3::ONE, Vec3::ONE));
    assert_eq!(pieces[0].hull.vertices().len(), 8);
}

#[test]
fn loopback_delivers_a_mesh_with_its_tree_and_replaces_its_geometry_after_apply() {
    let summary = crate::loopback_tests::run_pair("mesh-collision-copy", r#"
        local store = game:GetService("ReplicatedStorage")
        local asset = game:GetService("AssetService")
        local unit = PhysicalProperties.new(1, 0.5, 0)
        return {
            Server = function()
                local mesh = asset:CreateEditableMesh()
                local ids = {}
                for _, v in {Vector3.zero, 2 * Vector3.xAxis, 2 * Vector3.yAxis, 2 * Vector3.zAxis} do
                    table.insert(ids, mesh:AddVertex(v))
                end
                for _, f in {{1,3,2}, {1,2,4}, {1,4,3}, {2,3,4}} do mesh:AddTriangle(ids[f[1]], ids[f[2]], ids[f[3]]) end
                local source = asset:CreateMeshPartAsync(Content.fromObject(mesh))
                source.Name, source.CustomPhysicalProperties, source.Parent = "Tetra", unit, store
                local target = Instance.new("MeshPart")
                target.Name, target.Size, target.CustomPhysicalProperties = "Target", Vector3.one * 2, unit
                target.Parent = store
                local swap = Instance.new("RemoteEvent")
                swap.Name = "Swap"
                swap.OnServerEvent:Connect(function() target:ApplyMesh(source) end)
                swap.Parent = store
            end,
            Client = function()
                local source, target = store:WaitForChild("Tetra"), store:WaitForChild("Target")
                assert(math.abs(source.Mass - 4/3) < 1e-5)
                assert(target.Mass == 8)
                store:WaitForChild("Swap"):FireServer()
                for _ = 1, 20 do
                    task.wait()
                    if math.abs(target.Mass - 4/3) < 1e-5 then print("received tetra mass"); return end
                end
                error(tostring(target.Mass))
            end,
        }
    "#, None, &["--physics", "on"]);
    let lines = crate::loopback_tests::lines(&summary);
    assert_eq!(summary["status"], "ok", "{lines:?}");
    assert!(lines.iter().any(|line| line == "client print: received tetra mass"), "{lines:?}");
}

#[test]
fn every_piece_from_the_authored_collision_files_constructs_a_hull() {
    // The eight simple lab files and eight 0.747 union and sheet exports contain 25 pieces,
    // including four explicit triangles. Each Box record takes the primitive path.
    let files = [
        ("shape-one-Default", 1, "Q1NHUEhTCAAAAAIAKLUv/SCgnQEAsAEAAAAIAAAADBcEYIC/P7dbFAC/Pz8NoLAcA5sDwBbxGurO0flwdYxD9Da8ChAwtNFl"),
        ("shape-one-Hull", 1, "Q1NHUEhTCAAAAAEAKLUv/SCgjQEAoAEAAAAIAAAADBcEYIC/Pz+1Cr8/DACAgKvAG6rxC2F/ggHv7iLGFBgAxIUDITTuEQ=="),
        ("shape-one-PreciseConvexDecomposition", 1, "Q1NHUEhTCAAAAAMAKLUv/SCgpQEAqAEAAAAIAAAADBcEYIC/P/epCgC/Pw0gkBIFel/Lo4bLAesEVgazdOS+YXCxACFcITTEEQ=="),
        ("shape-tetra-Default", 1, "Q1NHUEhTCAAAAAIAKLUv/SBwBQEAYAEAAAAEBzAAQC8AQAgAPymsvNf9+BLMne3FBaxAd7U="),
        ("cubes-two-Default", 2, "Q1NHUEhTCAAAAAIAKLUv/WAEAFUDAEQDAgAAABAAAAAYAAAACAAAAAwALsCAwAAAwL8AAIBAAADAPwAAgD9Rbrcotxs/v7+gvwAAvxigILvHzhiAKCBTDxfINNES9NhclNnbE/xKDDK8aviaXI+A9lzmG53hXZjs5O21s6swlQI="),
        ("cubes-two-PreciseConvexDecomposition", 2, "Q1NHUEhTCAAAAAMAKLUv/WAEAC0DAIQDAgAAABAAAAAYAAAACAAAAAwALsCAwAAAwL8AAIBAAADAPwAAgD8q7lMV9ykAAKC/vz+/vz+/vz8VoNDasms3EGeGtgM6GSAHrOF4TK28ZepnAT1bl/LT8DR89bOFv0cGQ5YB"),
        ("cubes-three-Default", 4, "Q1NHUEhTCAAAAAIAKLUv/WDIAI0EAHIEDxmwJx0AwIr2tdDqhLLOOqC5CoCCQasgQdimbc1of029MvXvWtoPjKKQ0zyGQgmJtOtvAWmZ+IX/+Is/CCqgwdlMW+8GoCygsg4Xphq51TjHB2z4toNxFsKDkq/RLf240F0uen82nbL/yM4ZOvRTbiBrS0bjZePRie1gwM+jMSMKyFIQECAAwOBg6GVhmGo="),
        ("cubes-three-PreciseConvexDecomposition", 3, "Q1NHUEhTCAAAAAMAKLUv/WBoALUDAELEDhvAJa0Bm9y/rlW81/fH74A6DvBgUKsvsJURT1JlVmaVUiE0ihQMAwFDODR1rhtw29nudIQSeNz48uRFHKAgd/aPzdAmqDIdehnQ1exy59IX29n3ZiS8DF2yFzLnpwzfuCi1dBNNB3jQ2xtxQhkNTvYGIAM="),
        ("sheet-Box", 0, "Q1NHUEhTAAAAAEJMT0NL"),
        ("sheet-Default", 2, "Q1NHUEhTCAAAAAIAKLUv/SC0vQEAmAB4QMDAvwAAQEA/AgwBAwIBDMAQgHByc3sQb2DgHYP307izPxQZyNcCgJWsoDK95IBhzTkBOQ=="),
        ("sheet-Hull", 1, SHEET_HULL),
        ("sheet-PreciseConvexDecomposition", 2, "Q1NHUEhTCAAAAAMAKLUv/SC01QEAqAB4QMDAvwAAQEA/AgwDAQIAQEDAPxCAcO7le+BeSWMw+Eo+ymGocFnXffFnrisOQTl6cQFszVkCXg=="),
        ("union-Box", 0, "Q1NHUEhTAAAAAEJMT0NL"),
        ("union-Default", 2, UNION_DEFAULT),
        ("union-Hull", 1, "Q1NHUEhTCAAAAAEAKLUv/SDs/QIA1AIBAAAADgAAABgvCKhAwAAAwL9AQAAAwD9aLlUUb08APwA/AABAgL/AvwA/AD8YoPBMo2vwTKToARelHZfmJNePMjgZ3vwGjGBwsP4rkoWd2cajwHRRsf2ABQu3IVI="),
        ("union-PreciseConvexDecomposition", 2, "Q1NHUEhTCAAAAAMAKLUv/WAEACUDADQDAgAAABAAAAAYAAAACAAAAAwALsBAwAAAwL9AQAAAwD8q7roU9ykAP4DAv8AAP8AAAMA/F6Dg8GL7GcAuGKoDpKVLMt3IWxfmO+PqfRUkNHsAbT3ux7rYRkbkgjPmeshiACk="),
    ];
    for (name, count, stream) in files {
        let bytes = base64::decode(stream).unwrap();
        match saved::decode(&bytes).unwrap() {
            saved::Geometry::Box => assert_eq!(count, 0, "{name}"),
            saved::Geometry::Pieces(pieces) => {
                assert_eq!(pieces.len(), count, "{name}");
                for (i, vertices) in pieces.iter().enumerate() {
                    assert!(Piece::new(vertices).is_some(), "{name} piece {i}");
                }
            }
        }
    }
}

#[test]
fn nextgen_sheet_overlaps_use_the_rounded_surface_in_both_query_orders() {
    for solver in [crate::PhysicsSolver::Legacy, crate::PhysicsSolver::NextGeneration] {
        let engine = Engine::new(Options {
            mode: "play".into(),
            physics: true,
            physics_solver: Some(solver),
            ..Options::default()
        }).unwrap();
        let lua = Lua::new();
        lua::start(&lua, &engine).unwrap();
        let initial = dom::Vector3::new(6.0, 0.001, 3.0);
        let saved = |data| InstanceBuilder::new("MeshPart")
            .with_property("PhysicalConfigData", dom::SharedString::new(base64::decode(data).unwrap()))
            .with_property("InitialSize", initial).with_property("Size", initial);
        let flat = "Q1NHUEhTCAAAAAIAKLUv/SC0vQEAmAB4QMDAvwAAQEA/AgwBAwIBDMAQgHByc3sQb2DgHYP307izPxQZyNcCgJWsoDK95IBhzTkBOQ==";
        let model = WeakDom::new(InstanceBuilder::new("DataModel").with_child(saved(SHEET_HULL)).with_child(saved(flat)));
        let ids = crate::project::convert_instances(&engine, &model, model.root().children(), Some(engine.world().workspace));
        let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
            engine.reflection.class_id("ModuleScript").unwrap(), "Test");
        let environment = lua::modules::environment(&lua, &engine, script).unwrap();
        let check = lua.load(r#"
            return function(mesh, flat, cooked)
                mesh.Anchored, mesh.CFrame, mesh.Size = true, CFrame.identity, Vector3.new(6,.5,3)
                local ball = Instance.new("Part")
                ball.Shape, ball.Size, ball.Anchored = Enum.PartType.Ball, Vector3.one*.1, true
                ball.Parent = workspace
                local function include(other)
                    local p = OverlapParams.new()
                    p.FilterType, p.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {other}
                    return p
                end
                local target, reverse = include(mesh), include(ball)
                for _, row in {{60.07,true},{60.12,false},{65,false},{74.98,false}} do
                    ball.Position = Vector3.yAxis * row[1]
                    local expected = cooked and row[2]
                    assert((workspace:GetPartsInPart(ball,target)[1] == mesh) == expected,
                        string.format("ball input at Y=%g, cooked=%s", row[1], tostring(cooked)))
                    assert((workspace:GetPartsInPart(mesh,reverse)[1] == ball) == expected,
                        string.format("mesh input at Y=%g, cooked=%s", row[1], tostring(cooked)))
                end
                local ray = RaycastParams.new()
                ray.FilterType, ray.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {mesh}
                local hit = assert(workspace:Raycast(Vector3.yAxis*80, -Vector3.yAxis*10, ray))
                assert(math.abs(hit.Position.Y - 75) < .00002)
                if cooked then
                    flat.Anchored, flat.Size = true, Vector3.new(6,.05,3)
                    local sheet = include(flat)
                    for _, angle in {0,.55} do
                        flat.CFrame = CFrame.Angles(0,0,angle)
                        ball.Position = flat.CFrame:PointToWorldSpace(Vector3.new(0,.075,.375))
                        assert((workspace:GetPartsInPart(ball,sheet)[1] == flat) == (angle ~= 0))
                        assert((workspace:GetPartsInPart(flat,reverse)[1] == ball) == (angle ~= 0))
                    end
                end
            end
        "#).set_environment(environment).eval::<mlua::Function>().unwrap();
        let mesh = lua::instance_value(&lua, &engine, ids[0]).unwrap();
        let flat = lua::instance_value(&lua, &engine, ids[1]).unwrap();
        check.call::<()>((mesh, flat, solver == crate::PhysicsSolver::NextGeneration)).unwrap();
    }
}

#[test]
fn workspace_rays_hit_the_saved_mesh_surface_beyond_the_parts_bounds() {
    let engine = Engine::new(Options { physics: true, ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let sheet_bytes = base64::decode(SHEET_HULL).unwrap();
    let flat_bytes = base64::decode("Q1NHUEhTCAAAAAIAKLUv/SC0vQEAmAB4QMDAvwAAQEA/AgwBAwIBDMAQgHByc3sQb2DgHYP307izPxQZyNcCgJWsoDK95IBhzTkBOQ==").unwrap();
    let size = dom::Vector3::new(6.0, 0.001, 3.0);
    let mesh = |bytes| InstanceBuilder::new("MeshPart")
        .with_property("PhysicalConfigData", dom::SharedString::new(bytes))
        .with_property("Size", size).with_property("InitialSize", size);
    let model = WeakDom::new(InstanceBuilder::new("DataModel").with_child(mesh(sheet_bytes)).with_child(mesh(flat_bytes)));
    let ids = crate::project::convert_instances(&engine, &model, model.root().children(), Some(engine.world().workspace));
    let tetra = tetra(&engine, "UnionOperation", true);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load(r#"
        return function(sheet, flat, tetra)
            local p = RaycastParams.new()
            p.FilterType = Enum.RaycastFilterType.Include
            p.FilterDescendantsInstances = {sheet}
            sheet.Anchored, sheet.CFrame = true, CFrame.new(0, 64, 0)
            for _, row in {{0.001,7.5},{0.05,7.5},{0.5,75},{5,750}} do
                sheet.Size = Vector3.new(6, row[1], 3)
                local floor = 64 + row[2]
                for _, ray in {{1088,-2048},{floor + 1,-2}} do
                    local h = assert(workspace:Raycast(Vector3.new(0.7, ray[1], 0.2), Vector3.yAxis * ray[2], p))
                    assert(math.abs(h.Position.Y - floor) < 0.00015 and h.Normal.Y > 0.99999)
                end
            end
            p.FilterDescendantsInstances = {flat}
            flat.Anchored, flat.CFrame = true, CFrame.identity
            for _, dy in {-1,1} do
                local h = assert(workspace:Raycast(Vector3.new(0.7, -dy, 0.2), Vector3.yAxis * dy * 2, p))
                assert(math.abs(h.Position.Y) < 0.00001 and h.Normal.Y * dy < -0.99999)
            end
            for _, dx in {-1,1} do
                local h = assert(workspace:Raycast(Vector3.new(-dx * 10, 0, .2), Vector3.xAxis * dx * 20, p))
                assert(math.abs(h.Position.X + dx * 3) < 0.00001)
                assert((h.Normal + Vector3.xAxis * dx).Magnitude < 0.00001)
            end
            assert(workspace:Raycast(Vector3.new(-10, .02, .2), Vector3.xAxis * 20, p) == nil)
            flat.Size = Vector3.new(2,.05,1)
            for _, run in {.25,2,12} do
                local start = Vector3.new(1 + run, .00025, .08)
                local path = -Vector3.xAxis * run * 2
                local h = assert(workspace:Raycast(start, path, p))
                local s = assert(workspace:Spherecast(start, 0, path, p))
                assert(math.abs(h.Position.Y) < 1e-6 and math.abs(s.Position.Y) < 1e-6)
                assert(math.abs(h.Distance - (start - h.Position).Magnitude) < 1e-6)
                local ny = if run == .25 then .0009999996 elseif run == 2 then .002052542 else .01231439
                assert(math.abs(h.Normal.Y - ny) < .00004 and math.abs(s.Normal.Y - ny) < .00004)
                assert(workspace:Raycast(Vector3.new(1 + run, .0005, .08), path, p) == nil)
            end
            -- The two 0.747 takes hit the leading edge and rejected the shared triangle diagonal.
            for _, row in {{2, 2, -.19, .00034, .00036}, {36, 2, .04, .00222, .00224}, {24, .25, .18, .00088, .00091}} do
                local span, run, z = row[1], row[2], row[3]
                flat.Size = Vector3.new(span, .05, span*.5)
                local path = -Vector3.xAxis*run*2
                for _, offset in {row[4], -row[4], row[5], -row[5]} do
                    local start = Vector3.new(span*.5+run, offset, span*z)
                    local ray, point = workspace:Raycast(start,path,p), workspace:Spherecast(start,0,path,p)
                    if math.abs(offset) == row[4] then
                        assert(ray and point and math.abs(ray.Position.X-span*.5) < .0001 and math.abs(point.Distance-run) < .0001)
                    else
                        assert(ray == nil and point == nil)
                    end
                end
            end
            for _, span in {6,36} do
                flat.Size = Vector3.new(span,.05,span*.5)
                for _, offset in {0,.00032,.005} do
                    local start = Vector3.new(span*.38,offset,span*.04)
                    local path = -Vector3.xAxis*(span+24)
                    assert(workspace:Raycast(start,path,p) == nil)
                    assert(workspace:Spherecast(start,0,path,p) == nil)
                end
            end
            local asset = game:GetService("AssetService")
            local edit = asset:CreateEditableMesh()
            local a,b,c = edit:AddVertex(Vector3.new(-3,0,-1.5)),edit:AddVertex(Vector3.new(-3,0,1.5)),edit:AddVertex(Vector3.new(3,0,1.5))
            edit:AddTriangle(a,b,c)
            local tri = asset:CreateMeshPartAsync(Content.fromObject(edit), {CollisionFidelity=Enum.CollisionFidelity.Default})
            tri.Anchored, tri.CFrame, tri.Size, tri.Parent = true, CFrame.identity, Vector3.new(36,.05,18), workspace
            p.FilterDescendantsInstances = {tri}
            local grazed = assert(workspace:Spherecast(Vector3.new(30,.0011,1.44),0,-60*Vector3.xAxis,p))
            assert(math.abs(grazed.Distance-27.12) < .00005 and math.abs(grazed.Position.X-2.88) < .00005)
            assert((grazed.Normal-Vector3.new(.447214,.0002375,-.894427)).Magnitude < .00005)
            p.FilterDescendantsInstances = {tetra}
            tetra.Anchored, tetra.CFrame = true, CFrame.identity
            local sample = assert(workspace:Raycast(Vector3.new(1.3, 5, 0.2), -Vector3.yAxis * 10, p))
            assert(math.abs(sample.Position.Y - 0.5) < 0.00001)
            assert((sample.Normal - Vector3.one.Unit).Magnitude < 0.00001)
            assert(workspace:Raycast(Vector3.new(-0.6, 5, -0.6), -Vector3.yAxis * 10, p) == nil)
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    let instance = |id| lua::instance_value(&lua, &engine, id).unwrap();
    check.call::<()>((instance(ids[0]), instance(ids[1]), instance(tetra))).unwrap();
}

#[test]
fn spatial_queries_meet_the_saved_tetrahedron_beyond_its_part_box() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra(&engine, "MeshPart", true);
    let probe = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let environment = lua::modules::environment(&lua, &engine, probe).unwrap();
    let check = lua.load(r#"
        return function(mesh)
            mesh.Anchored, mesh.CFrame = true, CFrame.identity
            local part = Instance.new("Part")
            part.Size, part.Anchored, part.Parent = Vector3.one * .3, true, workspace
            local params = RaycastParams.new()
            params.FilterType, params.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {mesh}
            local overlap = OverlapParams.new()
            overlap.FilterType, overlap.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {mesh}
            local origin, path = Vector3.new(1.3, 9, .2), Vector3.new(0, -18, 0)
            local outward = Vector3.one.Unit
            local function expect(hit, distance, point, normal)
                assert(hit and hit.Instance == mesh, "missing tetrahedron")
                assert(math.abs(hit.Distance - distance) < 1e-4, tostring(hit.Distance))
                assert((hit.Position - point).Magnitude < 1e-4, tostring(hit.Position))
                assert((hit.Normal - normal).Magnitude < 1e-4, tostring(hit.Normal))
            end
            part.CFrame = CFrame.new(origin)
            expect(workspace:Raycast(origin, path, params), 8.5, Vector3.new(1.3, .5, .2), outward)
            expect(workspace:Spherecast(origin, .15, path, params), 8.240193, Vector3.new(1.213398, .673204, .113400), outward)
            local corner = Vector3.new(1.15, .8, .05)
            expect(workspace:Blockcast(part.CFrame, part.Size, path, params), 8.05, corner, outward)
            expect(workspace:Shapecast(part, path, params), 8.05, corner, outward)
            expect(workspace:Raycast(Vector3.new(0,9,0),path,params), 7, Vector3.new(0,2,0), Vector3.yAxis)
            expect(workspace:Raycast(Vector3.new(8,0,.1), Vector3.xAxis * -16, params), 6.1,
                Vector3.new(1.9,0,.1), Vector3.new(1,0,1).Unit)
            part.Position = Vector3.new(-.6, 0, -.6)
            assert(workspace:Raycast(part.Position+Vector3.yAxis*9, path, params) == nil)
            local targetOnly = RaycastParams.new()
            targetOnly.FilterType, targetOnly.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {part}
            for _, row in {{0, 0, .130435, .130435},{1.3, .2, 1.260870, .304348}} do
                part.Position = Vector3.new(row[1], -6, row[2])
                local h = assert(workspace:Shapecast(mesh, -Vector3.yAxis*12, targetOnly))
                assert(h.Instance == part and (h.Position-Vector3.new(row[3], -5.85, row[4])).Magnitude < .00002, tostring(h.Position))
            end
            mesh.Size = Vector3.new(128,2,2)
            for _, row in {{90,true},{-40,false}} do
                local point = Vector3.new(row[1], .25, .15)
                assert((workspace:GetPartBoundsInBox(CFrame.new(point), part.Size, overlap)[1] == mesh) == row[2])
                assert((workspace:GetPartBoundsInRadius(point, .2, overlap)[1] == mesh) == row[2])
            end
        end
    "#).set_environment(environment).eval::<mlua::Function>().unwrap();
    check.call::<()>(lua::instance_value(&lua, &engine, mesh).unwrap()).unwrap();
}

#[test]
fn reparenting_restores_a_partial_mesh_as_a_query_target() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let mesh = tetra_center(&engine, "MeshPart", true, Vec3::NAN);
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let start = lua.load(r#"
        return function(mesh)
            workspace.Gravity = 0
            mesh.Anchored, mesh.CanCollide, mesh.CFrame = true, true, CFrame.identity
            local part = Instance.new("Part")
            part.Size, part.Anchored, part.Position, part.Parent = Vector3.one * .3, true, Vector3.new(.4,.1,.4), workspace
            local rays, incoming, outgoing = RaycastParams.new(), OverlapParams.new(), OverlapParams.new()
            for _, params in {rays, incoming} do
                params.FilterType, params.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {mesh}
            end
            outgoing.FilterType, outgoing.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {part}
            local function expect(visible)
                local hit = workspace:Raycast(Vector3.new(.4,9,.4), -Vector3.yAxis * 18, rays)
                assert((hit ~= nil) == visible)
                if hit then assert(math.abs(hit.Distance - 7.800003) < 1e-4) end
                assert((workspace:GetPartsInPart(part, incoming)[1] == mesh) == visible)
                assert(workspace:GetPartsInPart(mesh, outgoing)[1] == part)
            end
            expect(true)
            mesh.Anchored = false
            expect(true)
            return function()
                assert(mesh.Parent == nil and mesh.AssemblyRootPart == nil)
                mesh.Anchored, mesh.CFrame = true, CFrame.identity
                expect(false)
                mesh.Parent = workspace
                expect(true)
            end
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    let after_step = start.call::<mlua::Function>(lua::instance_value(&lua, &engine, mesh).unwrap()).unwrap();
    crate::world::physics::step(&engine, 1.0 / 60.0);
    after_step.call::<()>(()).unwrap();
}

#[test]
fn compound_ray_starts_and_shapecast_overrides_use_the_saved_pieces() {
    let engine = Engine::new(Options { physics: true, mode: "play".into(), ..Default::default() }).unwrap();
    let lua = Lua::new();
    lua::start(&lua, &engine).unwrap();
    let size = dom::Vector3::new(6.0, 3.0, 3.0);
    let mesh = InstanceBuilder::new("UnionOperation")
        .with_property("PhysicalConfigData", dom::SharedString::new(base64::decode(UNION_DEFAULT).unwrap()))
        .with_property("Size", size).with_property("InitialSize", size);
    let model = WeakDom::new(InstanceBuilder::new("DataModel").with_child(mesh));
    let ids = crate::project::convert_instances(&engine, &model, model.root().children(), Some(engine.world().workspace));
    let script = crate::instance::create_named(&mut engine.state.borrow_mut(), &engine.reflection,
        engine.reflection.class_id("ModuleScript").unwrap(), "Test");
    let env = lua::modules::environment(&lua, &engine, script).unwrap();
    let check = lua.load(r#"
        return function(union)
            union.Anchored, union.CFrame = true, CFrame.identity
            local only = RaycastParams.new()
            only.FilterType, only.FilterDescendantsInstances = Enum.RaycastFilterType.Include, {union}
            for _, site in {Vector3.new(-2,-.5,-.5),Vector3.new(-1,-.5,-.5),Vector3.new(-.9999,-.5,-.5),Vector3.new(-2,.5001,-.5)} do
                local path = (Vector3.new(2.5,.75,1)-site)*1.5
                assert(workspace:Raycast(site,path,only) == nil)
                assert(workspace:Spherecast(site,0,path,only).Instance == union)
            end
            local cf = CFrame.new(-1.05,2,-.5)*CFrame.Angles(.21,.43,-.14)
            local target = Instance.new("Part")
            target.Anchored, target.Position, target.Parent = true, Vector3.new(80,40,120), workspace
            for _, kind in {"Block","Ball","Cylinder","Wedge","CornerWedge"} do
                target.Shape = Enum.PartType[kind]
                for _, row in {{Vector3.zero, 1.5},{Vector3.new(.3,0,0), 1.497199},{Vector3.new(.3,0,.4), 1.463973}} do
                    local expected = if kind == "Ball" then 1.5 elseif kind == "Cylinder" and row[1].X > 0 then 1.497199 else row[2]
                    local h = assert(workspace:Shapecast(target, -Vector3.yAxis*4, only, cf, row[1]), kind)
                    assert(math.abs(h.Distance - expected) < .0001, string.format("%s: %.8f vs %.8f", kind, h.Distance, expected))
                end
            end
        end
    "#).set_environment(env).eval::<mlua::Function>().unwrap();
    check.call::<()>(lua::instance_value(&lua, &engine, ids[0]).unwrap()).unwrap();
}

/// A ray leaves out the pieces it cannot reach (ray.rs `pieces_ray`) and answers as it does from every piece: the same hit,
/// miss or suppressed start, to the bit, for rays at random through, beside, along and from inside saved compounds and a
/// sheet, at several scales.
#[test]
fn a_ray_skips_the_pieces_it_cannot_reach_and_answers_as_from_every_piece() {
    use glam::{DVec3, Vec3};
    let streams = [
        UNION_DEFAULT,
        "Q1NHUEhTCAAAAAIAKLUv/WDIAI0EAHIEDxmwJx0AwIr2tdDqhLLOOqC5CoCCQasgQdimbc1of029MvXvWtoPjKKQ0zyGQgmJtOtvAWmZ+IX/+Is/CCqgwdlMW+8GoCygsg4Xphq51TjHB2z4toNxFsKDkq/RLf240F0uen82nbL/yM4ZOvRTbiBrS0bjZePRie1gwM+jMSMKyFIQECAAwOBg6GVhmGo=",
        "Q1NHUEhTCAAAAAMAKLUv/WAEAC0DAIQDAgAAABAAAAAYAAAACAAAAAwALsCAwAAAwL8AAIBAAADAPwAAgD8q7lMV9ykAAKC/vz+/vz+/vz8VoNDasms3EGeGtgM6GSAHrOF4TK28ZepnAT1bl/LT8DR89bOFv0cGQ5YB",
        SHEET_HULL,
    ];
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn vec(&mut self) -> DVec3 {
            DVec3::new(self.next(), self.next(), self.next())
        }
    }
    // (a hit's bits, NaNs alike)
    let bits = |hit: Option<(f64, DVec3, DVec3)>| hit.map(|(t, n, p)| [t, n.x, n.y, n.z, p.x, p.y, p.z].map(f64::to_bits));
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut hits, mut suppressed, mut culled) = (0, 0, 0);
    for stream in streams {
        let saved::Geometry::Pieces(saved) = saved::decode(&base64::decode(stream).unwrap()).unwrap() else { panic!("a compound") };
        let pieces: Vec<Piece> = saved.iter().map(|vertices| Piece::new(vertices).unwrap()).collect();
        let (low, high) = pieces.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), piece| (low.min(piece.centre - piece.half), high.max(piece.centre + piece.half)));
        for scale in [DVec3::ONE, DVec3::new(2.0, 0.5, 3.0), DVec3::splat(40.0), DVec3::new(0.05, 7.0, 1.0)] {
            let (low, high) = (low.as_dvec3() * scale, high.as_dvec3() * scale);
            let extent = (high - low).max(DVec3::splat(0.01));
            let within = |rng: &mut Rng, reach: f64| low - extent * reach + extent * (1.0 + 2.0 * reach) * rng.vec();
            for index in 0..3000 {
                let vertex = {
                    let piece = &pieces[index % pieces.len()];
                    piece.hull.vertices()[index % piece.hull.vertices().len()].as_dvec3() * scale
                };
                let (start, end) = match index % 5 {
                    // through the compound's box from around it
                    0 => (within(&mut rng, 1.5), within(&mut rng, 0.1)),
                    // from near a corner of a piece, inside or just outside it
                    1 => (vertex + (rng.vec() - 0.5) * 2e-3, within(&mut rng, 1.0)),
                    // at a corner of a piece from afar
                    2 => (within(&mut rng, 3.0), vertex),
                    // short rays anywhere about it
                    3 => {
                        let start = within(&mut rng, 0.5);
                        (start, start + (rng.vec() - 0.5) * extent * 0.2)
                    }
                    // along an axis, grazing the box's faces
                    _ => {
                        let start = within(&mut rng, 0.2);
                        let mut end = start;
                        let axis = index % 3;
                        end[axis] = if rng.next() < 0.5 { low[axis] - extent[axis] } else { high[axis] + extent[axis] };
                        (start, end)
                    }
                };
                let path = end - start;
                let (o, d) = (start / scale, path / scale);
                let (start, path) = (o * scale, d * scale);
                let every = ray::pieces_ray(&pieces, None, scale, (o, d), (start, path), false);
                let some = ray::pieces_ray(&pieces, None, scale, (o, d), (start, path), true);
                assert_eq!(bits(some), bits(every), "start {start} path {path} scale {scale}: {some:?} against {every:?}");
                hits += usize::from(every.is_some());
                suppressed += usize::from(pieces.len() > 1 && every.is_none());
                culled += pieces.iter().filter(|piece| {
                    let a = (piece.centre - piece.half).as_dvec3() * scale;
                    let b = (piece.centre + piece.half).as_dvec3() * scale;
                    let (near, far) = (a.min(b) - 0.02, a.max(b) + 0.02);
                    let end = start + path;
                    (0..3).any(|axis| (start[axis] < near[axis] && end[axis] < near[axis]) || (start[axis] > far[axis] && end[axis] > far[axis]))
                }).count();
            }
        }
    }
    // (the rays tried hit, missed and were culled, all of them)
    assert!(hits > 1000 && suppressed > 1000 && culled > 1000, "{hits} hits, {suppressed} misses or suppressed, {culled} pieces culled");
}

#[test]
fn a_ray_through_a_compound_of_many_pieces_tests_the_pieces_its_tree_finds_with_the_same_answer() {
    use glam::{DVec3, Quat, Vec3};
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn vec(&mut self) -> DVec3 {
            DVec3::new(self.next(), self.next(), self.next())
        }
    }
    let bits = |hit: Option<(f64, DVec3, DVec3)>| hit.map(|(t, n, p)| [t, n.x, n.y, n.z, p.x, p.y, p.z].map(f64::to_bits));
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let (mut hits, mut suppressed, mut looked, mut every_piece, mut rays) = (0, 0, 0usize, 0usize, 0usize);
    for count in [9usize, 40, 160, 400] {
        // turned boxes of many sizes, some thin, some apart, some overlapping
        let pieces: Vec<Piece> = (0..count)
            .map(|index| {
                let size = (rng.vec() * 2.0 + 0.02).as_vec3() * if index % 7 == 0 { Vec3::new(1.0, 0.02, 1.0) } else { Vec3::ONE };
                let centre = ((rng.vec() - 0.5) * if index % 5 == 0 { 30.0 } else { 8.0 }).as_vec3();
                let turn = Quat::from_euler(glam::EulerRot::XYZ, rng.next() as f32 * 6.3, rng.next() as f32 * 6.3, rng.next() as f32 * 6.3);
                let corners: Vec<Vec3> = (0..8).map(|corner| centre + turn * (size * 0.5 * Vec3::new([-1.0, 1.0][corner & 1], [-1.0, 1.0][(corner >> 1) & 1], [-1.0, 1.0][corner >> 2]))).collect();
                Piece::new(&corners).expect("a box's hull")
            })
            .collect();
        let tree = ray::PieceTree::new(&pieces).expect("a tree of more than 8 pieces");
        let (low, high) = pieces.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), piece| (low.min(piece.centre - piece.half), high.max(piece.centre + piece.half)));
        for scale in [DVec3::ONE, DVec3::new(2.0, 0.5, 3.0), DVec3::splat(40.0), DVec3::new(0.05, 7.0, 1.0)] {
            let (low, high) = (low.as_dvec3() * scale, high.as_dvec3() * scale);
            let extent = (high - low).max(DVec3::splat(0.01));
            let within = |rng: &mut Rng, reach: f64| low - extent * reach + extent * (1.0 + 2.0 * reach) * rng.vec();
            for index in 0..1500 {
                let vertex = {
                    let piece = &pieces[index % pieces.len()];
                    piece.hull.vertices()[index % piece.hull.vertices().len()].as_dvec3() * scale
                };
                let (start, end) = match index % 5 {
                    0 => (within(&mut rng, 1.5), within(&mut rng, 0.1)),
                    1 => (vertex + (rng.vec() - 0.5) * 2e-3, within(&mut rng, 1.0)),
                    2 => (within(&mut rng, 3.0), vertex),
                    3 => {
                        let start = within(&mut rng, 0.5);
                        (start, start + (rng.vec() - 0.5) * extent * 0.2)
                    }
                    _ => {
                        let start = within(&mut rng, 0.2);
                        let mut end = start;
                        let axis = index % 3;
                        end[axis] = if rng.next() < 0.5 { low[axis] - extent[axis] } else { high[axis] + extent[axis] };
                        (start, end)
                    }
                };
                let path = end - start;
                let (o, d) = (start / scale, path / scale);
                let (start, path) = (o * scale, d * scale);
                let every = ray::pieces_ray(&pieces, None, scale, (o, d), (start, path), false);
                let culled = ray::pieces_ray(&pieces, None, scale, (o, d), (start, path), true);
                let treed = ray::pieces_ray(&pieces, Some(&tree), scale, (o, d), (start, path), true);
                assert_eq!(bits(culled), bits(every), "{count} pieces, start {start} path {path} scale {scale}: culled {culled:?} against {every:?}");
                assert_eq!(bits(treed), bits(every), "{count} pieces, start {start} path {path} scale {scale}: through the tree {treed:?} against {every:?}");
                hits += usize::from(every.is_some());
                suppressed += usize::from(every.is_none());
                looked += tree.met(scale, start, path).len();
                every_piece += pieces.len();
                rays += 1;
            }
        }
    }
    // (rays that hit and that missed, the tree looking at a small share of the pieces)
    assert!(hits > 1000 && suppressed > 1000 && looked * 4 < every_piece, "{rays} rays: {hits} hits, {suppressed} misses or suppressed, {looked} of {every_piece} pieces looked at");
}

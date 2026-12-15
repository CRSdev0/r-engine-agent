use crate::{Engine, Options, PhysicsSolver, RunContext, lua, world::tests::run};

fn make(solver: Option<PhysicsSolver>) -> (mlua::Lua, std::rc::Rc<Engine>) {
    let engine = Engine::new(Options { physics: true, physics_solver: solver, mode: "play".into(), run_context: RunContext::Server, ..Options::default() }).unwrap();
    let vm = mlua::Lua::new();
    lua::start(&vm, &engine).unwrap();
    super::super::set_test_clock(&engine, Some(0), None);
    (vm, engine)
}

fn frames(vm: &mlua::Lua, engine: &std::rc::Rc<Engine>, count: usize) {
    for _ in 0..count { crate::scheduler::step(vm, engine, Some(1.0 / 60.0)).unwrap(); }
}

#[test]
fn nextgen_cone_stop_at_restitution_zero_rebounds_from_its_warm_start() {
    // zz-probe/stop-rebound-one at creation residue 0: Studio 0.749 stops the rod dead in the 60 Hz impact solve, and the
    // next solve, warm-started from the stop's force, sends it back at 0.079296 rad/s (0.9912 % of the 8 rad/s swing)
    // in both takes. Started from zero force the stop gave no rebound (0.000664 rad/s).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local origin = Vector3.new(12, 64, 0)
        local function part(name, size, cframe, anchored)
            local p = Instance.new("Part")
            p.Name, p.Size, p.CFrame, p.Anchored = name, size, cframe, anchored
            p.CanCollide, p.CanTouch, p.CustomPhysicalProperties = false, false, PhysicalProperties.new(1, 0, 0)
            p.Parent = workspace
            return p
        end
        local base = part("Base", Vector3.one, CFrame.new(origin), true)
        local rod = part("Rod", Vector3.new(4, 1, 1), CFrame.new(origin) * CFrame.Angles(0, 0, math.rad(10)) * CFrame.new(2, 0, 0), false)
        local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
        a0.Parent = base
        a1.CFrame, a1.Parent = CFrame.new(-2, 0, 0), rod
        local socket = Instance.new("BallSocketConstraint")
        socket.Attachment0, socket.Attachment1 = a0, a1
        socket.LimitsEnabled, socket.UpperAngle = true, 30
        socket.Parent = rod
        _G.origin = origin
    "#);
    frames(&vm, &engine, 8);
    run(&vm, &engine, r#"
        local rod, origin = workspace.Rod, _G.origin
        local pose = CFrame.new(origin) * CFrame.Angles(0, 0, math.rad(30)) * CFrame.new(2, 0, 0)
        rod.CFrame = pose
        rod.AssemblyAngularVelocity = Vector3.zAxis * 8
        rod.AssemblyLinearVelocity = (Vector3.zAxis * 8):Cross(pose.Position - origin)
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, "local z = workspace.Rod.AssemblyAngularVelocity.Z assert(math.abs(z) < 1e-4, z)");
    frames(&vm, &engine, 1);
    run(&vm, &engine, "local z = workspace.Rod.AssemblyAngularVelocity.Z assert(math.abs(z + 0.079296) < 2e-6, z)");
}

#[test]
fn nextgen_slide_stops_rebound_away_from_either_limit() {
    // The cone's rule on the other row kind and both signs: a slider driven into its upper or its lower limit at
    // restitution 0 stops dead, then leaves the stop it hit, in the mirrored direction and at the same small speed.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local function part(name, size, cframe, anchored)
            local p = Instance.new("Part")
            p.Name, p.Size, p.CFrame, p.Anchored = name, size, cframe, anchored
            p.CanCollide, p.CanTouch, p.CustomPhysicalProperties = false, false, PhysicalProperties.new(1, 0, 0)
            p.Parent = workspace
            return p
        end
        for i, name in { "Upper", "Lower" } do
            local origin = Vector3.new(20 * i, 64, 0)
            local base = part(name .. "Base", Vector3.one, CFrame.new(origin), true)
            local slider = part(name, Vector3.new(2, 1, 1), CFrame.new(origin), false)
            local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
            a0.Parent, a1.Parent = base, slider
            local slide = Instance.new("PrismaticConstraint")
            slide.Attachment0, slide.Attachment1 = a0, a1
            slide.LimitsEnabled, slide.LowerLimit, slide.UpperLimit, slide.Restitution = true, -2, 2, 0
            slide.Parent = slider
        end
    "#);
    frames(&vm, &engine, 8);
    run(&vm, &engine, r#"
        for i, name in { "Upper", "Lower" } do
            local slider, side = workspace[name], if name == "Upper" then 1 else -1
            slider.CFrame = CFrame.new(Vector3.new(20 * i + 2 * side, 64, 0))
            slider.AssemblyLinearVelocity = Vector3.xAxis * 8 * side
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        for _, name in { "Upper", "Lower" } do
            local x = workspace[name].AssemblyLinearVelocity.X
            assert(math.abs(x) < 1e-3, name .. " " .. x)
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local up, down = workspace.Upper.AssemblyLinearVelocity.X, workspace.Lower.AssemblyLinearVelocity.X
        assert(up < -0.008 and up > -0.4, "upper " .. up)
        assert(math.abs(up + down) < 1e-4 * math.abs(up), string.format("upper %.9f lower %.9f", up, down))
    "#);
}

#[test]
fn nextgen_a_cone_has_no_row_until_its_swing_sine_passes_a_hundredth() {
    // zz-probe/cone-apex and cone-apex3, Studio 0.749 at residue 0, two identical takes: a rod swung off its cone's axis
    // at 3 rad/s goes on through the step on a 0° cone (UpperAngle 0) from the axis itself or a tilt of 0.0099 rad, and
    // on a 0.55° cone on its limit, but stops dead on a 0° cone tilted 0.0101 rad and on a 0.6° cone on its limit.
    // r-engine engaged the 0° cone at once and, warm-started, kicked the rod on its axis back at -0.516 rad/s.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        _G.cases = { { 0, 0 }, { 0, 0.0099 }, { 0.55, math.rad(0.55) }, { 0, 0.0101 }, { 0.6, math.rad(0.6) } }
        for i, case in _G.cases do
            local origin = Vector3.new(12 * i, 64, 0)
            local base = Instance.new("Part")
            base.Size, base.CFrame, base.Anchored, base.CanCollide = Vector3.one, CFrame.new(origin), true, false
            base.Parent = workspace
            local rod = Instance.new("Part")
            rod.Name, rod.Size, rod.CFrame, rod.CanCollide = "Rod" .. i, Vector3.new(4, 1, 1), CFrame.new(origin) * CFrame.new(2, 0, 0), false
            rod.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
            rod.Parent = workspace
            local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
            a0.Parent = base
            a1.CFrame, a1.Parent = CFrame.new(-2, 0, 0), rod
            local socket = Instance.new("BallSocketConstraint")
            socket.Attachment0, socket.Attachment1 = a0, a1
            socket.LimitsEnabled, socket.UpperAngle, socket.TwistLimitsEnabled = true, case[1], false
            socket.Parent = rod
        end
    "#);
    frames(&vm, &engine, 8);
    run(&vm, &engine, r#"
        for i, case in _G.cases do
            local origin, rod = Vector3.new(12 * i, 64, 0), workspace["Rod" .. i]
            local pose = CFrame.new(origin) * CFrame.fromAxisAngle(Vector3.zAxis, case[2]) * CFrame.new(2, 0, 0)
            rod.CFrame = pose
            rod.AssemblyAngularVelocity = Vector3.zAxis * 3
            rod.AssemblyLinearVelocity = (Vector3.zAxis * 3):Cross(pose.Position - origin)
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        for i = 1, 5 do
            local z = workspace["Rod" .. i].AssemblyAngularVelocity.Z
            if i <= 3 then assert(z > 2.99, "free " .. i .. " " .. z) else assert(math.abs(z) < 1e-3, "stopped " .. i .. " " .. z) end
        end
    "#);
}

#[test]
fn nextgen_hinge_holding_its_bar_brakes_axial_spin_at_a_constant_rate() {
    // zz-probe/cyl-stop-sweep, lane base, residue 0: a 3x0.8x0.8 bar hangs its weight (gravity 50) on a hinge about Y,
    // pivot 1.55 from its centre, and leaves its 45° stop. Studio 0.749's hinge friction row, bounded by 0.02 x the
    // alignment rows' last impulses, brakes it by 0.00288 rad/s every frame: -0.0322, -0.0294, -0.0265, -0.0236, then
    // holds it at rest. Without the row the bar kept -0.0672.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 50
        local origin = Vector3.new(14, 10, 0)
        local function part(name, size, cframe, anchored)
            local p = Instance.new("Part")
            p.Name, p.Size, p.CFrame, p.Anchored = name, size, cframe, anchored
            p.CanCollide, p.CanTouch = false, false
            p.Parent = workspace
            return p
        end
        local base = part("Base", Vector3.one, CFrame.new(origin), true)
        local pivot = origin + Vector3.new(0.55, 0, 0)
        local bar = part("Bar", Vector3.new(3, 0.8, 0.8), CFrame.new(pivot + Vector3.new(1.55, 0, 0)), false)
        local z = Vector3.yAxis:Cross(Vector3.xAxis).Unit
        local frame = CFrame.fromMatrix(pivot, Vector3.yAxis, z:Cross(Vector3.yAxis).Unit, z)
        local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
        a0.CFrame, a0.Parent = base.CFrame:ToObjectSpace(frame), base
        a1.CFrame, a1.Parent = bar.CFrame:ToObjectSpace(frame), bar
        local hinge = Instance.new("HingeConstraint")
        hinge.Attachment0, hinge.Attachment1 = a0, a1
        hinge.LimitsEnabled, hinge.LowerAngle, hinge.UpperAngle = true, -15, 45
        hinge.Parent = base
        _G.pivot = pivot
    "#);
    frames(&vm, &engine, 7);
    run(&vm, &engine, r#"
        local bar, pivot = workspace.Bar, _G.pivot
        local pose = CFrame.new(pivot) * CFrame.Angles(0, math.rad(45.87), 0) * CFrame.new(1.55, 0, 0)
        bar.CFrame = pose
        bar.AssemblyAngularVelocity = Vector3.new(0, 6.62, 0)
        bar.AssemblyLinearVelocity = Vector3.new(0, 6.62, 0):Cross(pose.Position - pivot)
        _G.spins = {}
    "#);
    for _ in 0..16 {
        frames(&vm, &engine, 1);
        run(&vm, &engine, "table.insert(_G.spins, workspace.Bar.AssemblyAngularVelocity.Y)");
    }
    run(&vm, &engine, r#"
        local spins, studio = _G.spins, { 0, -0.0322, -0.0294, -0.0265, -0.0236 }
        for i, expected in studio do
            assert(math.abs(spins[i] - expected) < 2e-4, string.format("frame %d: %.6f, Studio %.6f", i, spins[i], expected))
        end
        for i = #spins - 2, #spins do assert(math.abs(spins[i]) < 1e-4, string.format("frame %d still turns %.6f", i, spins[i])) end
    "#);
}

#[test]
fn nextgen_hinge_friction_lag_belongs_to_the_constraint() {
    // zz-probe/hinge-rebuild2: hinges hold a bar's weight (gravity 50) about Y, and each bar is set spinning at
    // -0.05 rad/s. Studio 0.749 brakes the first frame by 0.00807 from the alignment impulses of the hinge's last
    // solve: when it is kept, given a new Attachment1 in that frame, or disabled for the frame before. A new
    // HingeConstraint on the same attachments has no lagged impulse: the first frame keeps the spin and the brake
    // starts on the second.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 50
        _G.lanes = {}
        for i, name in { "Kept", "Attach1", "Toggled", "Fresh" } do
            local origin = Vector3.new(i * 14, 10, 0)
            local function part(suffix, size, cframe, anchored)
                local p = Instance.new("Part")
                p.Name, p.Size, p.CFrame, p.Anchored = name .. suffix, size, cframe, anchored
                p.CanCollide, p.CanTouch = false, false
                p.Parent = workspace
                return p
            end
            local base = part("Base", Vector3.one, CFrame.new(origin), true)
            local pivot = origin + Vector3.new(0.55, 0, 0)
            local bar = part("", Vector3.new(3, 0.8, 0.8), CFrame.new(pivot + Vector3.new(1.55, 0, 0)), false)
            local z = Vector3.yAxis:Cross(Vector3.xAxis).Unit
            local frame = CFrame.fromMatrix(pivot, Vector3.yAxis, z:Cross(Vector3.yAxis).Unit, z)
            local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
            a0.CFrame, a0.Parent = base.CFrame:ToObjectSpace(frame), base
            a1.CFrame, a1.Parent = bar.CFrame:ToObjectSpace(frame), bar
            local hinge = Instance.new("HingeConstraint")
            hinge.Attachment0, hinge.Attachment1 = a0, a1
            hinge.Parent = base
            _G.lanes[name] = { base = base, bar = bar, pivot = pivot, hinge = hinge, a0 = a0, a1 = a1, spins = {} }
        end
    "#);
    frames(&vm, &engine, 6);
    run(&vm, &engine, "_G.lanes.Toggled.hinge.Enabled = false");
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        for name, lane in _G.lanes do
            lane.bar.AssemblyAngularVelocity = Vector3.new(0, -0.05, 0)
            lane.bar.AssemblyLinearVelocity = Vector3.new(0, -0.05, 0):Cross(lane.bar.Position - lane.pivot)
        end
        local attach1 = _G.lanes.Attach1
        local fresh = Instance.new("Attachment")
        fresh.CFrame, fresh.Parent = attach1.a1.CFrame, attach1.bar
        attach1.hinge.Attachment1 = fresh
        _G.lanes.Toggled.hinge.Enabled = true
        local lane = _G.lanes.Fresh
        lane.hinge:Destroy()
        local hinge = Instance.new("HingeConstraint")
        hinge.Attachment0, hinge.Attachment1 = lane.a0, lane.a1
        hinge.Parent = lane.base
    "#);
    for _ in 0..2 {
        frames(&vm, &engine, 1);
        run(&vm, &engine, "for _, lane in _G.lanes do table.insert(lane.spins, lane.bar.AssemblyAngularVelocity.Y) end");
    }
    run(&vm, &engine, r#"
        local braked, unbraked = { -0.04193, -0.03386 }, { -0.04999, -0.04192 }
        local studio = { Kept = braked, Attach1 = braked, Toggled = braked, Fresh = unbraked }
        for name, expected in studio do
            for i, value in expected do
                local spin = _G.lanes[name].spins[i]
                local message = string.format("%s, frame %d: %.6f, Studio %.6f", name, i, spin, value)
                assert(math.abs(spin - value) < 5e-5, message)
            end
        end
    "#);
}

#[test]
fn nextgen_free_spin_samples_the_physical_damping_interval() {
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        for i, size in {Vector3.one*2, Vector3.one*2, Vector3.new(4,1,1), Vector3.new(4,1,1)} do
            local p = Instance.new("Part")
            p.Name = "Spin" .. i
            p.CanCollide, p.Size, p.Position = false, size, Vector3.new(10*i, 30, 0)
            if i == 1 then p.Shape = Enum.PartType.Ball end
            p.Parent = workspace
        end
    "#);
    frames(&vm, &engine, 4);
    run(&vm, &engine, r#"
        for i = 1,4 do
            workspace["Spin" .. i].AssemblyAngularVelocity = (if i == 4 then Vector3.yAxis else Vector3.xAxis) * 46.4
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        for i = 1,4 do
            local spin = workspace["Spin" .. i].AssemblyAngularVelocity
            local component = if i == 4 then spin.Y else spin.X
            assert(math.abs(component - 46.3603515625) < 0.000002, component)
        end
    "#);
}

#[test]
fn nextgen_falling_cube_keeps_the_published_pose_at_a_rate_change() {
    // Both r1 takes of gravity-off-midflight and gravity-increased-midflight
    // have the same promotion at PH25 and different gravity samples at PH26.
    for (gravity, y, vy) in [(0, 59.8281937, -85.8374939), (350, 59.8038902, -88.754158)] {
        let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
        super::super::set_test_clock(&engine, Some(1), None);
        run(&vm, &engine, r#"
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = "Body", Vector3.one * 2, Vector3.new(0, 80, 0)
            p.CanCollide, p.Parent = false, workspace
        "#);
        frames(&vm, &engine, 25);
        run(&vm, &engine, &format!(r#"
            assert(math.abs(workspace.Body.Position.Y - 61.2588196) < 0.00002, workspace.Body.Position.Y)
            assert(math.abs(workspace.Body.AssemblyLinearVelocity.Y + 84.2024918) < 0.00002)
            workspace.Gravity = {gravity}
        "#));
        frames(&vm, &engine, 1);
        run(&vm, &engine, &format!(r#"
            assert(math.abs(workspace.Body.Position.Y - {y}) < 0.00002, workspace.Body.Position.Y)
            assert(math.abs(workspace.Body.AssemblyLinearVelocity.Y - ({vy})) < 0.00002)
        "#));
    }
}

#[test]
fn nextgen_gravity_pulse_is_sampled_on_each_physical_start() {
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        for i, speed in {0, 100} do
            local p = Instance.new("Part")
            p.Name = if i == 1 then "Coarse" else "Half"
            p.CanCollide, p.Size, p.Position = false, Vector3.one * 2, Vector3.new(0, 60, i * 10)
            p.Parent, p.AssemblyLinearVelocity = workspace, Vector3.xAxis * speed
        end
    "#);
    frames(&vm, &engine, 11);
    run(&vm, &engine, "workspace.Gravity = 120");
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        assert(workspace.Coarse.Position.Y == 60 and workspace.Coarse.AssemblyLinearVelocity.Y == 0)
        assert(math.abs(workspace.Half.AssemblyLinearVelocity.Y + 1) < 0.000002)
        assert(math.abs(workspace.Half.Position.Y - (60 - 1/120)) < 0.000005)
        workspace.Gravity = 0
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        assert(math.abs(workspace.Coarse.AssemblyLinearVelocity.Y + 2) < 0.000002)
        assert(math.abs(workspace.Coarse.Position.Y - (60 - 2/60)) < 0.000005)
        assert(math.abs(workspace.Half.AssemblyLinearVelocity.Y + 2) < 0.000002)
        assert(math.abs(workspace.Half.Position.Y - (60 - 5/120)) < 0.000005)
    "#);
}

#[test]
fn nextgen_disconnected_sliders_group_by_their_physical_start() {
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    super::super::set_test_clock(&engine, Some(1), None);
    run(&vm, &engine, r#"
        local slick = PhysicalProperties.new(1, 0, 0, 100, 1)
        local function part(name, position, size, anchored)
            local p = Instance.new("Part")
            p.Name, p.Position, p.Size, p.Anchored = name, position, size, anchored
            p.CustomPhysicalProperties, p.Parent = slick, workspace
            return p
        end
        for i = 1, 6 do
            local x = if i == 6 then 300 else i * 4
            part("Pad", Vector3.new(x, -1, 0), Vector3.new(3, 2, 400), true)
            part("Slider" .. i, Vector3.new(x, 1, 0), Vector3.one * 2, false)
        end
        part("Airborne", Vector3.new(0, 80, 0), Vector3.one * 2, false)
    "#);
    frames(&vm, &engine, 2);
    run(&vm, &engine, r#"
        for i = 1, 6 do
            local p = workspace["Slider" .. i]
            p:ApplyImpulse(Vector3.zAxis * p.AssemblyMass * (if i == 6 then 120 else 5))
        end
    "#);
    frames(&vm, &engine, 2);
    // At a shared start, g2_fast120 shows the five slow sliders together and
    // the fast slider on its own. The airborne control contributes no rows.
    let mut shared_start = false;
    for _ in 0..4 {
        crate::scheduler::step(&vm, &engine, Some(1.0 / 240.0)).unwrap();
        let state = engine.state.borrow();
        let solver = &state.physics.as_ref().unwrap().nextgen;
        if solver.islands.len() != 2 { continue; }
        let mut counts: Vec<_> = solver.islands.iter().map(|island| {
            (island.stride, island.bodies.1 - island.bodies.0, island.eqs.1 - island.eqs.0)
        }).collect();
        counts.sort_unstable();
        assert_eq!(counts, [(2, 1, 12), (4, 6, 60)]);
        shared_start = true;
    }
    assert!(shared_start);
}

#[test]
fn nextgen_connected_pairs_keep_separate_islands_beside_independent_bodies() {
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local function box(x, y)
            local p = Instance.new("Part")
            p.Size, p.Position, p.Parent = Vector3.one * 2, Vector3.new(x, y, 0), workspace
            return p
        end
        local floor = box(0, -1)
        floor.Size, floor.Anchored = Vector3.new(128, 2, 16), true
        for _, x in {0, 8} do
            box(x, .99)
            box(x, 2.97)
        end
        box(16, .99)
        box(24, .99)
        box(32, 20)
    "#);
    frames(&vm, &engine, 3);
    let state = engine.state.borrow();
    let solver = &state.physics.as_ref().unwrap().nextgen;
    let mut groups: Vec<_> = solver.islands.iter().map(|island| {
        (island.bodies.1 - island.bodies.0, island.eqs.1 - island.eqs.0, island.solve, island.index)
    }).collect();
    groups.sort_unstable();
    // Two floor-supported pairs share one solve. The separate floor contacts
    // and the airborne body make a three-body batch in another solve.
    let [(2, 24, a, 0), (2, 24, b, 1), (3, 24, batch, 0)] = groups.as_slice() else {
        panic!("unexpected physical islands {groups:?}");
    };
    assert_eq!(a, b);
    assert_ne!(a, batch);
}

#[test]
fn nextgen_sleeping_mobile_boundary_uses_the_awake_clock() {
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        for i = 1, 2 do
            local p = Instance.new("Part")
            p.Name, p.Position, p.Parent = "Box" .. i, Vector3.yAxis * (10 + 3*i), workspace
        end
    "#);
    frames(&vm, &engine, 1);
    let mut state = engine.state.borrow_mut();
    let parts = [b"Box1", b"Box2"].map(|name| state.dom.find_child(engine.world().workspace, name).unwrap());
    let bodies = &mut state.physics.as_mut().unwrap().bodies;
    let [lower, upper] = parts.map(|part| bodies.find(part).unwrap());
    for (id, stride, prepared) in [(lower, 4, false), (upper, 1, true)] {
        assert!(bodies.inv_mass[id] > 0.0);
        let m = &mut bodies.meta[id];
        m.prepared = prepared;
        m.stride = stride;
        m.rate_change = None;
    }
    for index in 0..4 {
        let tick = super::super::Substep { index, dt: 1.0 / 240.0, gravity: glam::Vec3::ZERO };
        for ends in [[lower, upper], [upper, lower]] {
            assert_eq!(tick.nextgen_pair(bodies, ends), Some((1, tick.dt)));
        }
    }
}

#[test]
fn nextgen_sleeping_support_keeps_its_position_stage_correction() {
    use super::super::{Substep, broad::Pair, contact::Contacts, island::Islands};
    use glam::Vec3;
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        for i, name in {"Support","Load"} do
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = name, Vector3.one * 2, Vector3.yAxis * (10*i)
            p.CustomPhysicalProperties = PhysicalProperties.new(1,0.5,0,1,1)
            p.Parent = workspace
        end
    "#);
    frames(&vm, &engine, 1);
    let mut state = engine.state.borrow_mut();
    let parts = ["Support", "Load"].map(|name| state.dom.find_child(engine.world().workspace, name.as_bytes()).unwrap());
    let bodies = &mut state.physics.as_mut().unwrap().bodies;
    let [base, load] = parts.map(|part| bodies.find(part).unwrap());
    let dt = 1.0 / 60.0;
    let gravity = -196.2 * Vec3::Y;
    // Recorded PH31 end poses and velocities of S4 and S5 in s06/stack5.
    for (id, y, vy) in [(base, 6.917_037_5, -0.075_285_435), (load, 8.862_775, -0.081_831_93)] {
        bodies.pos[id] = Vec3::Y * y;
        bodies.velocity.linear[id] = Vec3::Y * vy;
        bodies.before_contact_forces.linear[id] = bodies.velocity.linear[id];
        bodies.meta[id].stride = 4;
        bodies.meta[id].rate_change = None;
        bodies.meta[id].prepared = id == load;
        bodies.meta[id].near = id == load;
        bodies.place_shapes(id);
    }
    // Represent the measured displacement on a fine support clock while the
    // load takes a coarse start. Both rates must give the same contact target.
    let support_dt = 1.0 / 240.0;
    bodies.meta[base].last_pose_dt = support_dt;
    bodies.correction.linear[base] = Vec3::Y * (-0.000_093_262_75 / support_dt);
    bodies.apply_gravity(load, gravity, dt);
    let mut contacts = Contacts::default();
    let mut islands = Islands::default();
    contacts.pairs(&[Pair(bodies.meta[base].shapes.start, bodies.meta[load].shapes.start)]);
    islands.begin(bodies.meta.len(), &[load]);
    let tick = Substep { index: 124, dt: 1.0 / 240.0, gravity };
    super::NextGen::default().step(bodies, &mut contacts, &mut islands, &mut [], &[], tick);
    let correction = bodies.correction.linear[load].y * dt;
    assert!((correction - 0.000_316_221_44).abs() < 0.0000006, "{correction}");
    assert!((bodies.velocity.linear[load].y + 0.081_831_93).abs() < 0.000002);
    assert_eq!(bodies.pos[base].y, 6.917_037_5);
}

#[test]
fn nextgen_resting_bodies_creep_into_their_support_at_the_measured_rate() {
    // solver-probes/rest-creep (Studio 0.749): a ball resting on a floor sinks at c/(1+c)·g·dt, 0.003273 stud/s at 60 Hz.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(60, 2, 20), Vector3.new(0, -1, 0), workspace
        local ball = Instance.new("Part")
        ball.Name, ball.Shape, ball.Size, ball.Position, ball.Parent = "Ball", Enum.PartType.Ball, Vector3.new(2, 2, 2), Vector3.new(0, 1, 0), workspace
    "#);
    frames(&vm, &engine, 6);
    run(&vm, &engine, r#"
        local v = workspace.Ball.AssemblyLinearVelocity
        assert(math.abs(v.Y + 0.003273) < 2e-6, tostring(v))
    "#);
}

#[test]
fn nextgen_an_impulse_slides_a_box_from_the_next_solve_on() {
    // solver-probes/slide-target v30-mu0 (FRICTION-O t12): ApplyImpulse enters the unconstrained velocity, not the start
    // of the solve, so the impulse step still sees a resting box: it creeps 5.45e-5 down at its 0.05 allowance, and its
    // fast-slide allowance lifts it 5.3e-4 only on the next step.
    // The rule is off by default (unkicked_start).
    super::UNKICKED_START.with(|on| on.set(Some(true)));
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local material = PhysicalProperties.new(1, 0, 0, 1, 1)
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.CustomPhysicalProperties, floor.Parent = true, Vector3.new(400, 2, 6), Vector3.new(150, -1, 8), material, workspace
        local box = Instance.new("Part")
        box.Name, box.Size, box.Position, box.CustomPhysicalProperties, box.Parent = "Box", Vector3.new(2, 2, 2), Vector3.new(0, 1, 8), material, workspace
    "#);
    frames(&vm, &engine, 2);
    run(&vm, &engine, r#"
        local box = workspace.Box
        workspace:SetAttribute("Before", box.Position.Y)
        box:ApplyImpulse(Vector3.new(30 * box.AssemblyMass, 0, 0))
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local y = workspace.Box.Position.Y
        assert(y < workspace:GetAttribute("Before"), "impulse step rose: " .. tostring(y - workspace:GetAttribute("Before")))
        workspace:SetAttribute("Before", y)
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local rise = workspace.Box.Position.Y - workspace:GetAttribute("Before")
        assert(rise > 1e-4, "no rise after the impulse step: " .. tostring(rise))
    "#);
}

#[test]
fn nextgen_a_resting_cube_absorbs_an_angular_impulse() {
    // nextgen-edge/impulse-angular-resting (FRICTION-O t14): ApplyAngularImpulse(0, 0, 8) gives a resting 2-stud cube
    // 2.14 rad/s in its unconstrained velocity only, so its floor contacts start the solve at rest and absorb it: Roblox
    // keeps ωz 0.0014. Started with the spin, the cube pivots on its lower edge at about 0.54 rad/s.
    // The rule is off by default (unkicked_start).
    super::UNKICKED_START.with(|on| on.set(Some(true)));
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(48, 2, 48), Vector3.new(0, -1, 0), workspace
        local cube = Instance.new("Part")
        cube.Name, cube.Size, cube.Position, cube.Parent = "Cube", Vector3.new(2, 2, 2), Vector3.new(0, 1, 0), workspace
    "#);
    frames(&vm, &engine, 3);
    run(&vm, &engine, r#"workspace.Cube:ApplyAngularImpulse(Vector3.new(0, 0, 8))"#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local w = workspace.Cube.AssemblyAngularVelocity
        assert(w.Magnitude < 0.01, "the cube kept its angular impulse: " .. tostring(w))
    "#);
}

#[test]
fn nextgen_blocks_kicked_apart_as_they_are_unanchored_keep_their_launch() {
    // far-origin/cutscene-props-50k: four overlapping anchored blocks are unanchored and kicked apart by ApplyImpulse in
    // one frame. Studio launches Debris4 at vx 30.0007 with no spin. Started from rest (unkicked_start), r-engine's solve does
    // not release the pair as Studio's does, and the friction between the blocks turns half of the launch into spin.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(80, 2, 80), Vector3.new(0, -1, 0), workspace
        for k = 1, 4 do
            local angle = k * math.pi / 2
            local block = Instance.new("Part")
            block.Name, block.Size, block.Anchored = "Debris" .. k, Vector3.new(1.2, 0.8, 1.6), true
            block.CFrame = CFrame.new(math.cos(angle), 1.5, math.sin(angle)) * CFrame.Angles(0, angle, 0.3)
            block.Parent = workspace
        end
    "#);
    frames(&vm, &engine, 2);
    run(&vm, &engine, r#"
        for k = 1, 4 do
            local angle = k * math.pi / 2
            local block = workspace["Debris" .. k]
            block.Anchored = false
            block:ApplyImpulse(Vector3.new(math.cos(angle) * 30, 45, math.sin(angle) * 30) * block.AssemblyMass)
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local block = workspace.Debris4
        local v, w = block.AssemblyLinearVelocity, block.AssemblyAngularVelocity
        assert(math.abs(v.X - 30) < 0.5, "launch lost along x: " .. tostring(v))
        assert(w.Magnitude < 0.5, "launch turned into spin: " .. tostring(w))
    "#);
}

#[test]
fn nextgen_spin_damping_comes_before_an_angular_impulse() {
    // CONTACT-O measure-contact/impulse-start take 1 (solves 229, 233): Studio damps the written spin and then adds I⁻¹L,
    // so the impulse itself is not damped on the step that consumes it. A cube spinning at 3 rad/s about the vertical on
    // a frictionless floor, given 3 rad/s more by ApplyAngularImpulse, keeps 3·(1 − e^(−0.0513·dt)) more than 6·e^(−0.0513/60)
    // after one frame: 6.4e-4 at 240 Hz to 2.6e-3 at 60 Hz. Damping both gives exactly 6·e^(−0.0513/60).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local material = PhysicalProperties.new(1, 0, 0, 1, 1)
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.CustomPhysicalProperties, floor.Parent = true, Vector3.new(48, 2, 48), Vector3.new(0, -1, 0), material, workspace
        local cube = Instance.new("Part")
        cube.Name, cube.Size, cube.Position, cube.CustomPhysicalProperties, cube.Parent = "Cube", Vector3.new(2, 2, 2), Vector3.new(0, 1, 0), material, workspace
    "#);
    frames(&vm, &engine, 3);
    run(&vm, &engine, r#"
        local cube = workspace.Cube
        cube.AssemblyAngularVelocity = Vector3.new(0, 3, 0)
        cube:ApplyAngularImpulse(Vector3.new(0, 3 * cube.AssemblyMass * 8 / 12, 0))
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local extra = workspace.Cube.AssemblyAngularVelocity.Y - 6 * math.exp(-0.051295 / 60)
        assert(extra > 4e-4 and extra < 3e-3, "the impulse was damped with the spin: " .. tostring(extra))
    "#);
}

#[test]
fn nextgen_first_contact_tolerance_by_pair() {
    // FRICTION-O rule 1 (shapes/*-on-* frame 1, all four residues): a pair created exactly touching waits one 240 Hz
    // tick for overlap, except a ball on a box, wedge, corner wedge or hull. Box on box is strict too, its depth read in
    // float32 in each box's frame (collide/framed.rs), and only box on box re-tests overlap on every solve
    // (measure-contact/box-cofall-admit).
    use super::super::collide::Shape;
    use glam::Vec3;
    let touch = super::NextGen::first_contact_tolerance;
    let (ball, half) = (Shape::Ball { r: 1.0 }, Vec3::ONE);
    for faced in [Shape::Box { half }, Shape::Wedge { half }, Shape::CornerWedge { half }] {
        assert_eq!((touch(&ball, &faced), touch(&faced, &ball)), (None, None), "{faced:?}");
    }
    assert_eq!(touch(&Shape::Box { half }, &Shape::Box { half }), Some(0.0));
    let recheck = super::NextGen::box_rows_need_overlap;
    assert!(recheck(&Shape::Box { half }, &Shape::Box { half }));
    assert!(!recheck(&Shape::Wedge { half }, &Shape::Box { half }) && !recheck(&ball, &Shape::Box { half }));
    assert_eq!(touch(&Shape::Wedge { half }, &Shape::Box { half }), Some(0.0));
    assert_eq!(touch(&Shape::CornerWedge { half }, &Shape::Wedge { half }), Some(0.0));
    let cylinder = Shape::Cylinder { r: 1.0, half_len: 1.0 };
    assert_eq!([touch(&ball, &ball), touch(&ball, &cylinder), touch(&cylinder, &ball)], [Some(0.0); 3]);
    assert_eq!(touch(&cylinder, &Shape::Box { half }), Some(0.0));
}

#[test]
fn nextgen_ball_point_keeps_its_impulse_across_a_feature_change() {
    // FRICTION-O (belt-train-transfer f3, fo-probe/link-*): a ball pair's one point keeps its carried impulse when the
    // feature it touches changes beyond the cache's match (feature id, then anchors within SLOP 0.05 on both bodies, and a
    // normal turned less than 25.8°), at any turn (Studio carried fo-probe/turn-write-90's 90°). A box pair or two points
    // still drop it: r-engine's cache as before, untraced in Studio.
    use super::super::collide::{ContactPoint, Manifold, Pose, Shape};
    use super::super::contact::Cache;
    use glam::Vec3;
    let one = |id: u32, x: f32, normal: Vec3| {
        let mut m = Manifold { normal, len: 1, ..Default::default() };
        m.points[0] = ContactPoint { id, depth: 0.01, pos: Vec3::X * x };
        m
    };
    let carried_by = |rule: bool, shapes: [&Shape; 2], next: &Manifold| {
        let mut cache = Cache::default();
        cache.refresh(&one(1, 0.0, Vec3::Y), &Pose::IDENTITY, &Pose::IDENTITY, 0.05);
        (cache.points[0].normal, cache.points[0].tangent, cache.points[0].slip) = (500.0, Vec3::X * 40.0, 2.0);
        let prior = (cache.len == 1).then(|| cache.points[0]);
        cache.refresh(next, &Pose::IDENTITY, &Pose::IDENTITY, 0.05);
        if rule && let Some(prior) = prior { super::NextGen::carry_ball_point(&mut cache, prior, shapes); }
        let p = cache.points[0];
        (p.feature, p.normal, p.tangent.x, p.slip)
    };
    let carried = |shapes: [&Shape; 2], next: &Manifold| carried_by(true, shapes, next);
    let (ball, block) = (Shape::Ball { r: 1.9 }, Shape::Box { half: Vec3::ONE });
    // Face to edge under the same normal: a new feature 0.4 stud away, past the anchor fallback. Warm with the rule,
    // cold without it (R_ENGINE_BALL_CONTACT_CARRY=0).
    assert_eq!(carried([&block, &ball], &one(2, 0.4, Vec3::Y)), (2, 500.0, 40.0, 2.0));
    assert_eq!(carried_by(false, [&block, &ball], &one(2, 0.4, Vec3::Y)), (2, 0.0, 0.0, 0.0), "the kill switch");
    // Within the anchor fallback the cache carries it either way.
    assert_eq!(carried_by(false, [&block, &ball], &one(2, 0.04, Vec3::Y)), (2, 500.0, 40.0, 2.0));
    // An edge 0.4 stud from the face point, tilted 11°: no feature or anchor match.
    let tilted = (Vec3::Y + Vec3::X * 0.2).normalize();
    assert_eq!(carried([&block, &ball], &one(2, 0.4, tilted)), (2, 500.0, 40.0, 2.0));
    assert_eq!(carried([&ball, &block], &one(2, 0.4, tilted)), (2, 500.0, 40.0, 2.0));
    assert_eq!(carried([&block, &block], &one(2, 0.4, tilted)), (2, 0.0, 0.0, 0.0), "a box pair");
    // A normal turned past the cache's gate: 90° here and at fo-probe/turn-write-90, 30.6° at link-slide-off f14.
    assert_eq!(carried([&ball, &block], &one(2, 0.4, Vec3::X)), (2, 500.0, 40.0, 2.0));
    assert_eq!(carried_by(false, [&ball, &block], &one(1, 0.0, Vec3::X)), (1, 0.0, 0.0, 0.0), "the cache's gate");
    let mut two = one(2, 0.4, tilted);
    two.len = 2;
    two.points[1] = ContactPoint { id: 3, depth: 0.01, pos: Vec3::Z };
    assert_eq!(carried([&ball, &block], &two), (2, 0.0, 0.0, 0.0), "two points");
    // A matched feature keeps its impulse with or without the rule.
    assert_eq!(carried([&block, &block], &one(1, 0.4, tilted)), (1, 500.0, 40.0, 2.0));
}

#[test]
fn nextgen_new_contact_waits_for_overlap() {
    // A wedge set exactly on a floor falls one 240 Hz tick (0.8175/240 = 0.0034 stud) before its contact holds it, as
    // Studio's shapes/wedge-on-* do on frame 1. A box overlapping an anchored floor is held at once however shallow the
    // overlap, as Studio's friction/ramp-threshold-* boxes 2.4e-7 to 9.5e-7 into their anchored ramps are (5e-5 and
    // 2e-4 into the floor here).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(100, 2, 100), Vector3.new(0, -1, 0), workspace
        local wedge = Instance.new("WedgePart")
        wedge.Name, wedge.Size, wedge.Position, wedge.Parent = "Wedge", Vector3.new(3, 2, 3), Vector3.new(-20, 1, 0), workspace
        local low = Instance.new("Part")
        low.Name, low.Size, low.Position, low.Parent = "Low", Vector3.new(3, 2, 3), Vector3.new(0, 1 - 5e-5, 0), workspace
        local deep = Instance.new("Part")
        deep.Name, deep.Size, deep.Position, deep.Parent = "Deep", Vector3.new(3, 2, 3), Vector3.new(20, 1 - 2e-4, 0), workspace
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local wedge, low, deep = workspace.Wedge.Position.Y, workspace.Low.Position.Y, workspace.Deep.Position.Y
        assert(1 - wedge > 0.0033, "wedge " .. wedge)
        assert(1 - 5e-5 - low < 0.001, "shallow box " .. low)
        assert(1 - 2e-4 - deep < 0.001, "deep box " .. deep)
    "#);
}

#[test]
fn nextgen_sleeping_block_moved_within_the_held_margin_keeps_its_contact() {
    // measure-contact/lift-margin3 to 5 (Studio 0.749): a block set 2e-6 off the floor it rests on while awake falls a
    // 240 Hz tick (0.8175/240 = 0.0034 stud) before its contact returns. Every lift-margin lane was awake when lifted.
    // Asleep, a block takes its first step on its old contact at any lift: wake-triggers/sleep-lift-margin (Studio 0.749,
    // r0) sinks only the resting 5.45e-5 on the write frame from 2e-6 to 0.05 (1e-5: 0.9999555), as moved-load-asleep and
    // lift-transform-writes do from 0.1 to 5 studs. No local player: its character would keep the world awake.
    let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration), mode: "play".into(),
        run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
    let vm = mlua::Lua::new();
    lua::start(&vm, &engine).unwrap();
    super::super::set_test_clock(&engine, Some(0), None);
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(100, 2, 20), Vector3.new(0, -1, 0), workspace
        for i, name in { "Awake", "Held", "Far" } do
            local block = Instance.new("Part")
            block.Name, block.Size, block.Position, block.Parent = name, Vector3.new(2, 2, 2), Vector3.new(i * 20 - 40, 1, 0), workspace
        end
    "#);
    frames(&vm, &engine, 4);
    run(&vm, &engine, r#"
        local awake = workspace.Awake
        assert(workspace:GetNumAwakeParts() == 3, "the blocks should still be awake")
        awake.CFrame = CFrame.new(awake.Position.X, 1 + 2e-6, 0)
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local y = workspace.Awake.Position.Y
        assert(1 - y > 0.0033, "awake block " .. y)
        workspace.Awake:Destroy()
    "#);
    frames(&vm, &engine, 70);
    run(&vm, &engine, r#"
        assert(workspace:GetNumAwakeParts() == 0, `the blocks should be asleep, {workspace:GetNumAwakeParts()} awake`)
        workspace.Held.CFrame = CFrame.new(0, 1 + 2e-6, 0)
        workspace.Far.CFrame = CFrame.new(20, 1 + 1e-5, 0)
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local held, far = workspace.Held.Position.Y, workspace.Far.Position.Y
        assert(1 - held < 1e-4, "held block " .. held)
        assert(math.abs(1 + 1e-5 - far) < 1e-4, "far block " .. far)
    "#);
}

#[test]
fn nextgen_slack_ceiling_row_leaves_when_the_f32_free_velocity_overshoots() {
    // measure-contact/slack-sweep-*: a block spawned 0.01 into a ceiling's underside and moving down at c0 gets slack
    // contact rows. At c0 in [32, 64) fl32(c0 + fl32(g/240)) rounds up, the rows leave at the third dual iterate and the
    // block falls freely; in [16, 32) it rounds down, they stay, and the step's 0.8175 stud/s of gravity reaches the
    // block as 0.395 (Studio 0.749: c0 = 20 ends its frame 0.42256 slower than free fall). A block 1.5 deep leaves the
    // velocity stage the same way and is still pushed out by the position stage. Under a ceiling tilted 0.5° the rows
    // stay at c0 = 40 (measure-contact/slack-sweep-tilt3): the gain along the normal falls short of the whole g·dt.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local ceiling = Instance.new("Part")
        ceiling.Anchored, ceiling.Size, ceiling.Position, ceiling.Parent = true, Vector3.new(60, 2, 20), Vector3.new(0, 20, 0), workspace
        local lanes = { { "Leave", 40, -10 }, { "LeaveFree", 40, 100 }, { "Stay", 20, 10 }, { "StayFree", 20, 120 },
            { "Deep", 40, -25, 1.5 }, { "DeepFree", 40, 140, 1.5 } }
        for _, lane in lanes do
            local block = Instance.new("Part")
            block.Name, block.Size, block.Parent = lane[1], Vector3.new(2, 2, 2), workspace
            block.Position = Vector3.new(lane[3], 18 + (lane[4] or 0.01), 0)
            block.AssemblyLinearVelocity = Vector3.new(0, -lane[2], 0)
        end
        local tilted = CFrame.new(-60, 20, 0) * CFrame.Angles(0, 0, math.rad(0.5))
        local slope = Instance.new("Part")
        slope.Anchored, slope.Size, slope.CFrame, slope.Parent = true, Vector3.new(10, 2, 20), tilted, workspace
        for name, cf in { Tilted = tilted, TiltedFree = tilted + Vector3.new(220, 0, 0) } do
            local block = Instance.new("Part")
            block.Name, block.Size, block.CFrame, block.Parent = name, Vector3.new(2, 2, 2), cf * CFrame.new(0, -1.99, 0), workspace
            block.AssemblyLinearVelocity = -tilted.UpVector * 40
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local function vy(name) return workspace[name].AssemblyLinearVelocity.Y end
        local held = vy("Tilted") - vy("TiltedFree")
        assert(held > 0.3, "tilted rows hold back " .. held)
        assert(math.abs(vy("Leave") - vy("LeaveFree")) < 1e-4, "leaving rows " .. vy("Leave") .. " against free fall " .. vy("LeaveFree"))
        local kept = vy("Stay") - vy("StayFree")
        assert(math.abs(kept - 0.42256) < 2e-3, "staying rows hold back " .. kept)
        local pushed = workspace.DeepFree.Position.Y - workspace.Deep.Position.Y
        assert(pushed > 0.1, "the deep block's push-out " .. pushed)
    "#);
}

#[test]
fn nextgen_contact_force_is_capped_at_penalty_max() {
    // measure-contact/force-cap: a 2.3e6-mass ball created touching a floor at 50 stud/s (no gravity or bounce) needs
    // far more than 1e9 of force to stop on its first frame. Studio leaves it approaching at -1.43; whatever the birth
    // phase, the capped multiplier leaves it below -1, where an uncapped contact stops it or pops it out at +0.30.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local material = PhysicalProperties.new(35, 0, 0, 1, 1)
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position = true, Vector3.new(40, 2, 40), Vector3.new(0, -1, 0)
        floor.CustomPhysicalProperties, floor.Parent = PhysicalProperties.new(1, 0, 0, 1, 1), workspace
        local ball = Instance.new("Part")
        ball.Name, ball.Shape, ball.Size = "Ball", Enum.PartType.Ball, Vector3.one * 50
        ball.Position, ball.CustomPhysicalProperties, ball.Parent = Vector3.new(0, 25, 0), material, workspace
        ball.AssemblyLinearVelocity = Vector3.new(0, -50, 0)
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local vy = workspace.Ball.AssemblyLinearVelocity.Y
        assert(vy < -1 and vy > -50, "vy " .. vy)
    "#);
}

#[test]
fn nextgen_sliding_box_loses_mu_g_dt_per_step() {
    // solver-probes/friction: a box sliding on a μ = 0.2 floor loses μ·g·dt of speed per 60 Hz step (within 0.2 %).
    let script = r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(400, 2, 20), Vector3.new(0, -1, 0), workspace
        floor.CustomPhysicalProperties = PhysicalProperties.new(1, 0.2, 0, 1, 1)
        local box = Instance.new("Part")
        box.Name, box.Size, box.Position, box.Parent = "Box", Vector3.new(2, 2, 2), Vector3.new(-150, 1, 0), workspace
        box.CustomPhysicalProperties = PhysicalProperties.new(1, 0.2, 0, 1, 1)
    "#;
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, script);
    frames(&vm, &engine, 4);
    run(&vm, &engine, "workspace.Box.AssemblyLinearVelocity = Vector3.new(30, 0, 0)");
    // The write holds the island at 240 Hz for 60 fine ticks; afterwards each 60 Hz step loses the full amount.
    frames(&vm, &engine, 25);
    run(&vm, &engine, "workspace:SetAttribute('Before', workspace.Box.AssemblyLinearVelocity.X)");
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local loss = workspace:GetAttribute("Before") - workspace.Box.AssemblyLinearVelocity.X
        assert(math.abs(loss - 0.654) < 2e-3, tostring(loss))
    "#);
}

#[test]
fn passive_cable_carries_the_catch_impulse_into_the_next_velocity_solve() {
    use super::super::rows::{self, Connection, Jacobian, Row, Source, Step};
    use glam::Vec3;

    struct Release { part: crate::InstanceId, warm: bool, cap: f32, previous_ticks: u8, emitted: bool }
    impl Source for Release {
        fn active(&self) -> bool { !self.emitted }
        fn connections(&mut self, step: &Step<'_>, out: &mut Vec<Connection>) {
            if let Some(id) = step.body(self.part) { out.push(Connection { owner: self.part, bodies: [id; 2] }); }
        }
        fn emit(&mut self, step: &Step<'_>, out: &mut Vec<Row>) {
            let Some(id) = step.body(self.part) else { return };
            let cadence = step.cadence(id);
            if !cadence.first_slice { return; }
            assert_eq!(cadence.dt, 1.0 / 240.0);
            let jacobian = Jacobian { linear: Vec3::X, angular: Vec3::ZERO };
            let mut row = Row::single(id, jacobian, 0.0, [0.0, self.cap]);
            if self.cap.is_infinite() { row.penalty_scale = Some(20.0); }
            row.impulse = 5.0;
            row.impulse_dt = f32::from(self.previous_ticks) / 240.0;
            row.warm_start_normal = self.warm;
            out.push(row);
            self.emitted = true;
        }
    }

    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        for i, name in {"Warm", "Cold", "Winch", "ReducedCap", "CoarseCatch", "HalfWinch"} do
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = name, Vector3.one, Vector3.new(0, 100, i * 10)
            p.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
            p.CanCollide, p.Parent = false, workspace
        end
    "#);
    for (name, warm, cap, previous_ticks) in [("Warm", true, f32::INFINITY, 1), ("Cold", false, f32::INFINITY, 1),
        ("Winch", true, 10.0, 1), ("ReducedCap", true, 0.05, 1),
        ("CoarseCatch", true, f32::INFINITY, 4), ("HalfWinch", true, 3.0, 2)] {
        let part = engine.state.borrow().dom.find_child(engine.world().workspace, name.as_bytes()).unwrap();
        rows::register(&engine, Release { part, warm, cap, previous_ticks, emitted: false });
    }
    frames(&vm, &engine, 1);
    // Both Studio density controls give 5/21 on the first Newton iteration,
    // followed by six iterations with zero tension and the same Hessian.
    run(&vm, &engine, r#"
        assert(math.abs(workspace.Warm.AssemblyLinearVelocity.X - 0.1776700) < 0.000002)
        assert(workspace.Cold.AssemblyLinearVelocity.X == 0)
        assert(math.abs(workspace.CoarseCatch.AssemblyLinearVelocity.X - 0.1776700 / 4) < 0.000002)
        local carry = (250 / 251)^6 / 251
        assert(math.abs(workspace.Winch.AssemblyLinearVelocity.X - 5 * carry) < 0.000002)
        assert(math.abs(workspace.HalfWinch.AssemblyLinearVelocity.X - 2.5 * carry) < 0.000002)
        assert(math.abs(workspace.ReducedCap.AssemblyLinearVelocity.X - 0.05 * carry) < 0.000002)
    "#);
}

#[test]
fn nextgen_selection_follows_the_override_then_the_place_then_the_default() {
    let (_vm, engine) = make(None);
    let check = |place: u32, expected: bool| {
        super::super::set_place_solver(&mut engine.state.borrow_mut(), place);
        assert_eq!(engine.state.borrow().physics.as_ref().unwrap().next_generation(), expected, "place {place}");
    };
    check(0, super::DEFAULT_IS_NEXTGEN);
    check(1, false);
    check(2, true);
    let (_vm, forced) = make(Some(PhysicsSolver::Legacy));
    super::super::set_place_solver(&mut forced.state.borrow_mut(), 2);
    assert!(!forced.state.borrow().physics.as_ref().unwrap().next_generation());
}

pub(super) fn equation(kind: super::Kind, joint: bool, k: f64) -> super::Eq {
    use super::{Eq, Write, FIXED, JOINT_PENALTY};
    Eq { body: [FIXED; 2], local: [FIXED; 2], j: [[0.0; 6]; 2], target: 0.0, lo: 0.0, hi: f64::INFINITY, capped: false, shift32: 0.0,
        alpha: 0.0, rho: k, k, mu: 0.0, kind, curved: false, friction: 0.0, mass: 1.0, lagged: 0.0, shift: 0.0, angular: false, joint, rigid: false, owner: None, block: 0,
        force: 0.0,
        exits: false,
        left: false,
        pin: false,
        soft: 0.0,
        rail: false,
        scale: JOINT_PENALTY, position_scale: JOINT_PENALTY, positional: false, sign: 1.0, boundary: 0.0, boundary_pose: 0.0, arm: None, span: None, write: Write::None, magnitude_axes: 1, active: true, p: 0.0, h: [0.0; 3], logged: super::Logged::AsSolved }
}

#[test]
fn nextgen_only_a_contact_normal_shares_its_penalty_with_its_tangents() {
    use super::{Eq, Kind};
    // A rope's one-sided row followed by a spring row, then a contact point.
    let mut eqs = [equation(Kind::Normal, true, 20.0), equation(Kind::Force, true, 3.0), equation(Kind::Bounded, true, 7.0),
        equation(Kind::Normal, false, 5.0), Eq { alpha: 0.05, ..equation(Kind::Tangent, false, 1.0) },
        Eq { alpha: 0.3, ..equation(Kind::TangentSecond, false, 1.0) }];
    super::NextGen::share_tangent_penalties(&mut eqs, &super::Local::default(), 196.2, 1.0 / 60.0, false, false, true);
    // The tangents take the normal's ρ = 5 and each its own compliance: 1/(1/5 + 0.05) = 4 and 1/(1/5 + 0.3) = 2.
    assert_eq!(eqs.map(|eq| eq.rho), [20.0, 3.0, 7.0, 5.0, 5.0, 5.0]);
    assert_eq!(eqs.map(|eq| eq.k), [20.0, 3.0, 7.0, 5.0, 4.0, 2.0]);
}

#[test]
fn nextgen_a_cold_contact_sizes_its_tangents_by_its_weight_alone() {
    use super::{Eq, Kind, Local, FIXED, FINE, PENALTY};
    // One body of mass 2 (inverse 0.5, no rotation): each tangent row's own effective mass 1/w_t is 2.
    let local = Local { inv_m: vec![0.5], inv_inertia: vec![[0.0; 9]], ..Local::default() };
    let on = |kind: Kind, axis: usize, k: f64| {
        let mut j = [[0.0; 6]; 2];
        j[0][axis] = 1.0;
        Eq { body: [0, FIXED], local: [0, FIXED], j, ..equation(kind, false, k) }
    };
    let contact = |mass: f64, lagged: f64| [Eq { mass, lagged, rho: 50.0, ..on(Kind::Normal, 1, 50.0) }, on(Kind::Tangent, 0, 1.0),
        on(Kind::TangentSecond, 2, 1.0)];
    let g = 196.2;
    let weight = |mass: f64| PENALTY * mass * g / (FINE * FINE);
    // Cold: the weight-only penalty, not the normal's impact-sized 50.
    let dt = 1.0 / 60.0;
    let mut eqs = contact(2.0, 0.0);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, true);
    assert_eq!([eqs[1].rho, eqs[2].rho], [weight(2.0); 2]);
    // Cold and light: the tangent row's own effective mass is the floor.
    let mut eqs = contact(0.1, 0.0);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, true);
    assert!(weight(0.1) < 2.0);
    assert_eq!([eqs[1].rho, eqs[2].rho], [2.0; 2]);
    // R_ENGINE_COLD_CONTACT=0: the normal's ρ.
    let mut eqs = contact(2.0, 0.0);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, false, true, true);
    assert_eq!([eqs[1].rho, eqs[2].rho], [50.0; 2]);
}

#[test]
fn nextgen_a_warm_contact_sizes_its_tangents_by_their_own_lagged_force() {
    use super::{Eq, Kind, Local, FIXED, FINE, PENALTY, PENALTY_MAX};
    // One body of mass 2 (inverse 0.5, no rotation), pressed by a lagged normal force of 500 (ρ_n 50 here) at 60 Hz.
    let local = Local { inv_m: vec![0.5], inv_inertia: vec![[0.0; 9]], ..Local::default() };
    let on = |kind: Kind, axis: usize, mu: f64| {
        let mut j = [[0.0; 6]; 2];
        j[0][axis] = 1.0;
        Eq { body: [0, FIXED], local: [0, FIXED], j, mu, lagged: 500.0, ..equation(kind, false, 1.0) }
    };
    let dt = 1.0 / 60.0;
    // The tangents' warm start is their lagged friction force times dt.
    let contact = |mass: f64, friction: [f64; 2]| [Eq { mass, rho: 50.0, k: 50.0, ..on(Kind::Normal, 1, 500.0 * dt) },
        on(Kind::Tangent, 0, friction[0] * dt), on(Kind::TangentSecond, 2, friction[1] * dt)];
    let g = 196.2;
    let size = |force: f64| PENALTY * force / (FINE * FINE);
    // Friction |(180, 240)| = 300 under the weight 2·196.2 = 392.4: the weight, not the normal's 50.
    let mut eqs = contact(2.0, [180.0, 240.0]);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, true);
    assert_eq!([eqs[1].rho, eqs[2].rho], [size(2.0 * g); 2]);
    // Friction |(360, 480)| = 600 over the weight: its own force.
    let mut eqs = contact(2.0, [360.0, 480.0]);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, true);
    let rho = size(600.0);
    assert!((eqs[1].rho - rho).abs() < 1e-12 * rho && (eqs[2].rho - rho).abs() < 1e-12 * rho);
    assert!((eqs[1].k - 1.0 / (1.0 / rho + eqs[1].alpha)).abs() < 1e-12 * rho);
    // A friction force of 1e7 passes PenaltyMax 1e9 at 750·F: capped as the normal's.
    let mut eqs = contact(2.0, [1e7, 0.0]);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, true);
    assert_eq!([eqs[1].rho, eqs[2].rho], [PENALTY_MAX / (FINE * FINE); 2]);
    // Light and barely loaded: the tangent row's own effective mass 1/w_t = 2 is the floor.
    let mut eqs = contact(0.1, [1.0, 0.0]);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, true);
    assert_eq!([eqs[1].rho, eqs[2].rho], [2.0; 2]);
    // R_ENGINE_WARM_TANGENT_RHO=0: the normal's ρ.
    let mut eqs = contact(2.0, [360.0, 480.0]);
    super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, false, true);
    assert_eq!([eqs[1].rho, eqs[2].rho], [50.0; 2]);
}

#[test]
fn nextgen_a_cold_contact_caps_its_tangent_penalty_at_penalty_max() {
    use super::{Eq, Kind, Local, FIXED, FINE, PENALTY, PENALTY_MAX};
    // FRICTION-O's heavy-body probe: Studio caps a new contact's weight penalty Penalty·m·|g| at PenaltyMax, which
    // binds above m·g = PenaltyMax/Penalty ≈ 1.33e6 (mass 6796 at 196.2).
    let on = |kind: Kind, axis: usize, k: f64| {
        let mut j = [[0.0; 6]; 2];
        j[0][axis] = 1.0;
        Eq { body: [0, FIXED], local: [0, FIXED], j, ..equation(kind, false, k) }
    };
    let (g, dt) = (196.2, 1.0 / 60.0);
    let tangents = |inv_m: f64, mass: f64, cold_cap: bool| {
        // One body (no rotation) whose tangent rows' own effective mass 1/w_t is 1/inv_m.
        let local = Local { inv_m: vec![inv_m], inv_inertia: vec![[0.0; 9]], ..Local::default() };
        let mut eqs = [Eq { mass, rho: 50.0, ..on(Kind::Normal, 1, 50.0) }, on(Kind::Tangent, 0, 1.0), on(Kind::TangentSecond, 2, 1.0)];
        super::NextGen::share_tangent_penalties(&mut eqs, &local, g, dt, true, true, cold_cap);
        [eqs[1].rho, eqs[2].rho]
    };
    let cap = PENALTY_MAX / (FINE * FINE);
    // Just above the cap (750·7000·196.2 = 1.03e9): PenaltyMax/240²; R_ENGINE_COLD_TANGENT_CAP=0 leaves it uncapped.
    assert!(PENALTY * 7000.0 * g > PENALTY_MAX);
    assert_eq!(tangents(0.5, 7000.0, true), [cap; 2]);
    assert_eq!(tangents(0.5, 7000.0, false), [PENALTY * 7000.0 * g / (FINE * FINE); 2]);
    // Just below (9.86e8): the cold law's own value, bit for bit, either way.
    assert!(PENALTY * 6700.0 * g < PENALTY_MAX);
    assert_eq!(tangents(0.5, 6700.0, true), [PENALTY * 6700.0 * g / (FINE * FINE); 2]);
    assert_eq!(tangents(0.5, 6700.0, true), tangents(0.5, 6700.0, false));
    // A row's own effective mass 1/w_t = 2^17 over the capped 17361: the floor still wins.
    assert!(cap < 131072.0);
    assert_eq!(tangents(2f64.powi(-17), 7000.0, true), [131072.0; 2]);
}

#[test]
fn nextgen_a_cold_contact_starts_from_its_closing_weight_or_its_impact() {
    use super::{Eq, Kind, NextGen, FIXED};
    // A 2-mass body's contact normal, pushing the body along `push` (and a second body along `other`, if any).
    let contact = |lagged: f64, push: [f64; 3], other: Option<[f64; 3]>| {
        let row = |v: [f64; 3]| [v[0], v[1], v[2], 0.0, 0.0, 0.0];
        let second = other.map_or(FIXED, |_| 1);
        Eq { body: [0, second], local: [0, second], j: [row(push), row(other.unwrap_or([0.0; 3]))], mass: 2.0, lagged,
            ..equation(Kind::Normal, false, 0.0) }
    };
    let (g, gravity, effective) = (196.2, [0.0, -196.2, 0.0], 1.5);
    let floor = contact(0.0, [0.0, 1.0, 0.0], None);
    let wall = contact(0.0, [1.0, 0.0, 0.0], None);
    let ceiling = contact(0.0, [0.0, -1.0, 0.0], None);
    let tilted = contact(0.0, [0.6, 0.8, 0.0], None);
    // A box resting on another free box: the lower one is pushed down, the upper one up; both fall alike.
    let stacked = contact(0.0, [0.0, -1.0, 0.0], Some([0.0, 1.0, 0.0]));
    let closing = |eq: &Eq| NextGen::closing_gravity(eq, gravity);
    assert_eq!([&floor, &wall, &ceiling, &stacked].map(closing), [g, 0.0, -g, 0.0]);
    assert!((closing(&tilted) - 0.8 * g).abs() < 1e-12);
    // Cold, slow: the weight m·g wins. Cold, fast: the point's own impact m_eff·(g_c + v/dt) wins.
    assert_eq!(NextGen::start_force(&floor, effective, 30.0, g, Some(closing(&floor))), 2.0 * g);
    assert_eq!(NextGen::start_force(&floor, effective, 2400.0, g, Some(closing(&floor))), effective * (g + 2400.0));
    // A wall impact gets no share of gravity; under a ceiling gravity takes its share off the approach; two free
    // bodies fall alike.
    assert_eq!(NextGen::start_force(&wall, effective, 2400.0, g, Some(closing(&wall))), effective * 2400.0);
    assert_eq!(NextGen::start_force(&ceiling, effective, 2400.0, g, Some(closing(&ceiling))), effective * (2400.0 - g));
    assert_eq!(NextGen::start_force(&stacked, effective, 2400.0, g, Some(closing(&stacked))), effective * 2400.0);
    // A slow approach under a ceiling (v/dt < g) keeps the weight floor, never a negative force.
    assert_eq!(NextGen::start_force(&ceiling, effective, 120.0, g, Some(closing(&ceiling))), 2.0 * g);
    // R_ENGINE_COLD_CONTACT=0 (no closing gravity) keeps the older sum.
    assert_eq!(NextGen::start_force(&floor, effective, 2400.0, g, None), 2.0 * g + effective * 2400.0);
    // A warm contact keeps max(m·g, its lagged force) either way.
    let warm = contact(500.0, [1.0, 0.0, 0.0], None);
    assert_eq!(NextGen::start_force(&warm, effective, 2400.0, g, Some(closing(&warm))), 500.0);
    assert_eq!(NextGen::start_force(&warm, effective, 2400.0, g, None), 500.0);
}

#[test]
fn nextgen_offset_socket_matches_the_point_velocity_and_impulse_of_both_ends() {
    use super::point::AngularPoint;
    use glam::{DQuat, DVec3};

    // Both Studio 0.749 limb-socket-control takes, first 1/60 s step after the chest's
    // +18 X impulse. The two bodies start unrotated. Their angular momentum is conserved
    // during the pose update, so the end tensor recovers the spin used in the solve.
    let mut point_velocities = [DVec3::ZERO; 2];
    let ends = [
        ([1., 2., 1.8], [0., 0.9, 1.3], [0.00148267845, -0.022031664, 0.0129333304, 0.999672516],
            [17.2835846, -6.6210022, -0.00278875092], [0.18159771, -2.64525318, 1.54989564], 18.),
        ([0.6, 1.8, 0.7], [0., 0.9, 0.], [0.000314177733, -0.000000231277837, -0.0835756366, 0.99650139],
            [3.41150236, -6.15427732, 0.013279764], [0.0377832763, 0.000442024495, -10.0408535], 0.),
    ];
    for (i, ([x,y,z], lever, q, velocity, reported, kick)) in ends.into_iter().enumerate() {
        let inertia = DVec3::new(y*y + z*z, x*x + z*z, x*x + y*y) / 12.;
        let orientation = DQuat::from_array(q).normalize();
        let momentum = orientation * (inertia * (orientation.conjugate() * DVec3::from_array(reported)));
        let spin = momentum / inertia;
        let lever = DVec3::from_array(lever);
        let velocity = DVec3::from_array(velocity);
        let point = AngularPoint::new(lever, spin, 1./60.);
        point_velocities[i] = velocity + spin.cross(lever) + point.quadratic;
        let joint_impulse = velocity - DVec3::new(kick, -6.54, 0.);
        assert!(point.angular_impulse(joint_impulse).distance(momentum) < 2e-6);
    }
    assert!(point_velocities[0].distance(point_velocities[1]) < 5e-6);
}

#[test]
fn nextgen_bridge_with_two_fixed_ends_keeps_its_hinged_planks_on_the_span() {
    // Both ends of nextgen-mech/footbridge-crossing hold a taut chain.
    // The undamped nonlinear point step sent Plank3 outside the span by PH4.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        game:GetService("Players").CharacterAutoLoads = false
        local previous
        for i = 0, 13 do
            local p = Instance.new("Part")
            p.Name = "Plank" .. i
            p.Size = Vector3.new(if i == 0 then 2 else 1.96, 0.5, 6)
            p.Position = Vector3.new(2 * i - 13, 12, 0)
            p.Anchored, p.Parent = i == 0 or i == 13, workspace
            if previous then
                local a, b = Instance.new("Attachment", previous), Instance.new("Attachment", p)
                a.Position, b.Position = Vector3.xAxis, -Vector3.xAxis
                a.Orientation, b.Orientation = Vector3.yAxis * 90, Vector3.yAxis * 90
                local joint = Instance.new("HingeConstraint")
                joint.Attachment0, joint.Attachment1, joint.Parent = a, b, previous
            end
            previous = p
        end
        local ball = Instance.new("Part")
        ball.Shape, ball.Size = Enum.PartType.Ball, Vector3.one * 2
        ball.Position, ball.Parent = Vector3.new(-8, 15, 0), workspace
        ball.AssemblyLinearVelocity = Vector3.xAxis * 16
    "#);
    for _ in 0..12 {
        frames(&vm, &engine, 1);
        run(&vm, &engine, r#"
            for i = 1, 12 do
                local p = workspace["Plank" .. i].Position
                assert((p - Vector3.new(2 * i - 13, 12, 0)).Magnitude < 3, tostring(p))
            end
        "#);
    }
}

#[test]
fn nextgen_projects_plane_and_vector_impulses_in_both_stages_of_the_velocity_solve() {
    use super::{Kind, Local, NextGen, Row, Write};
    let local = Local::default();
    for (width, demand, radius, length) in [(2, [3., -4., 0.], 2., 5.), (3, [3., -4., 12.], 2., 13.), (3, [1., 2., -2.], 4., 3.)] {
        let mut rows = [Row::single(0, Default::default(), 0.0, [-1., 1.]); 3];
        let mut eqs = [equation(Kind::Bounded, true, 1.0); 3];
        for i in 0..width {
            rows[i].magnitude_axes = if i == 0 { width as u8 } else { 0 };
            eqs[i].write = Write::Row(i as u32);
            eqs[i].target = demand[i];
            eqs[i].lo = -radius;
            eqs[i].hi = radius;
        }
        let group = &mut eqs[..width];
        NextGen::mark_magnitude_groups(group, &rows);
        NextGen::evaluate(&local, group, 1.0 / 60.0);
        NextGen::dual_update(&local, group, f64::INFINITY);
        let weight = f64::min(1.0, radius / length);
        for (eq, request) in group.iter().zip(demand) {
            assert!((eq.mu - request * weight).abs() < 1e-12);
            assert_eq!(eq.p, eq.mu);
            assert_eq!(eq.h, [weight, 0.0, 0.0]);
        }
        // A filtered member followed by an unrelated row must not borrow its impulse budget.
        group[0].magnitude_axes = 1;
        group[1].write = Write::Row(2);
        NextGen::mark_magnitude_groups(group, &rows);
        assert_eq!(group[0].magnitude_axes, 1);
    }
}

#[test]
fn nextgen_direct_two_body_matches_roblox_plane_pair_bits() {
    // measure-constraints/plane-offset-clock, the free pair: unit cubes 2 studs apart on a PlaneConstraint's normal (x),
    // closed by one position pass per 240 Hz tick. Studio 0.749 NextGen reads a −0.999998868 and b −0.999998927 after
    // 4 passes (creation residues 0, 1 and 3) and −0.999998808, −0.999998987 after 3 (residue 2).
    use super::{Kind, Local, NextGen};
    let weights = Local { m: vec![1.0; 2], inv_m: vec![1.0; 2], inertia: vec![[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]; 2],
        inv_inertia: vec![[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]; 2], ..Local::default() };
    let dt = 1.0 / 240.0;
    let h = dt as f32;
    let k32 = 1.0f32 / (1.0f32 / 125.0 + 1e-7f32 / 0.5);
    let solve = |passes: usize| {
        let (mut a, mut b) = (0.0f32, -2.0f32);
        for _ in 0..passes {
            let mut row = equation(Kind::Bounded, true, f64::from(k32));
            row.local = [0, 1];
            row.j[0][0] = -1.0;
            row.j[1][0] = 1.0;
            row.lo = f64::NEG_INFINITY;
            row.shift = f64::from(a - b);
            row.target = row.shift / dt;
            let correction = NextGen::direct_two_body(&weights, &[row], &[k32], None, 1, dt).unwrap();
            a += correction[0][0] * h;
            b += correction[1][0] * h;
        }
        (a, b)
    };
    assert_eq!(solve(4), (-0.99999887f32, -0.9999989f32));
    assert_eq!(solve(6), solve(4));
    assert_eq!(solve(3), (-0.9999988f32, -0.999999f32));
}

#[test]
fn nextgen_direct_two_body_pin_form_matches_roblox_socket_birth_bits() {
    // fuzz/ball-socket-constraint-52 and hinge-constraint-51: two free unit cubes (mass 0.7) a stud apart, joined at their
    // centres. Frame 1 is four 240 Hz position passes on the decoupled x pair, each with the midpoint arms ±C/2 in its block
    // mean and the 0.3 stud cap a target velocity of 72. Studio 0.749 NextGen reads the body at x 0.499793589; the plane
    // and rod form gives 0.499793559 (CONSTRAINTS-A-O).
    use super::{Kind, Local, NextGen, pin_penalty};
    let mass = f64::from(0.7f32);
    let w = mass.powf(0.3);
    let inertia = f64::from(0.7f32 * 2.0 / 12.0) * (w * 20.0 / mass);
    let weights = Local { m: vec![w; 2], inv_m: vec![1.0 / w; 2], inertia: vec![[inertia, 0.0, 0.0, 0.0, inertia, 0.0, 0.0, 0.0, inertia]; 2],
        inv_inertia: vec![[1.0 / inertia, 0.0, 0.0, 0.0, 1.0 / inertia, 0.0, 0.0, 0.0, 1.0 / inertia]; 2], ..Local::default() };
    let dt = 1.0 / 240.0;
    let h = dt as f32;
    let cap = 72.0 * h;
    let (mut a, mut b) = (0.0f32, 1.0f32);
    let mut path = Vec::new();
    for _ in 0..4 {
        let gap = b - a;
        let arm = f64::from(gap) / 2.0;
        let block = 3.0 / (6.0 / w + 4.0 * arm * arm / inertia);
        let pin = pin_penalty(250.0, block as f32, false, dt);
        let mut row = equation(Kind::Bounded, true, f64::from(pin[0]));
        row.local = [0, 1];
        row.j[0][0] = -1.0;
        row.j[1][0] = 1.0;
        row.lo = f64::NEG_INFINITY;
        row.shift = -f64::from(gap.min(cap));
        row.target = row.shift / dt;
        let correction = NextGen::direct_two_body(&weights, &[row], &[0.0], Some(&[pin]), 1, dt).unwrap();
        a += correction[0][0] * h;
        b += correction[1][0] * h;
        path.push(a);
    }
    assert_eq!(path, [0.14937344f32, 0.29876065, 0.4481583, 0.4997936]);
}

#[test]
fn nextgen_pin_eliminates_the_body_studio_numbers_first() {
    // zz-probe/pin-order-size axis21 and axis22, residue 0: a free 2x1x1 part (Attachment0) at x = 0 and a free 1.2-stud
    // cube one gap along +x on a centred BallSocketConstraint, gravity 0; the cube is made last in axis21 and first in
    // axis22. Studio 0.749 numbers the 2x1x1 part first in both (its largest face, 2, beats the cube's 1.44), and its pin
    // form eliminates that body first: frame 1 reads these x to the bit. Attachment 1's body first missed by 10 and 53 ulps.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local function part(name, size, x, z)
            local p = Instance.new("Part")
            p.Name, p.Size, p.CFrame, p.CanCollide = name, size, CFrame.new(x, 0, z), false
            p.Parent = workspace
            return p
        end
        for lane, gap in { 0.6, 1.1 } do
            local z = 80 * lane - 64
            local p, q
            if lane == 1 then
                p = part("P" .. lane, Vector3.new(2, 1, 1), 0, z)
                q = part("Q" .. lane, Vector3.one * 1.2, gap, z)
            else
                q = part("Q" .. lane, Vector3.one * 1.2, gap, z)
                p = part("P" .. lane, Vector3.new(2, 1, 1), 0, z)
            end
            local c = Instance.new("BallSocketConstraint")
            c.Attachment0, c.Attachment1 = Instance.new("Attachment", p), Instance.new("Attachment", q)
            c.Parent = p
        end
    "#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local studio = { P1 = "0.29342106", Q1 = "0.293421119", P2 = "0.537541091", Q2 = "0.538353384" }
        for name, x in studio do
            local got = string.format("%.9g", workspace[name].Position.X)
            assert(got == x, name .. ": " .. got .. ", Studio " .. x)
        end
    "#);
}

#[test]
fn nextgen_lumped_curvature_of_a_rod_matches_studios_traced_solves() {
    use super::{distance_curvature, lumped_curvature};
    // CONSTRAINTS-B-O zz-probe/rod-xy-*: one free ball (end 0) on a rod to an anchored pivot, no arm, C 0.3. The linear
    // diagonal is |C|/|d|·√(1 − n_i²) per unit penalty, the length of row i of I − n nᵀ.
    let d = [4.0, 2.0, 1.0];
    let length = 21f64.sqrt();
    let h = distance_curvature(d, [[0.0; 3]; 2], 0.3);
    let one = lumped_curvature(&h, [true, false], 0);
    for i in 0..3 {
        let n = d[i] / length;
        assert!((one[i] - 0.3 / length * (1.0 - n * n).sqrt()).abs() < 1e-12);
    }
    assert_eq!(one[3..], [0.0; 3]);
    // Two free balls (rod-born-violated): each row also holds the other end's −(I − n nᵀ), so √2 times as much.
    let two = lumped_curvature(&h, [true, true], 1);
    for i in 0..3 { assert!((two[i] - std::f64::consts::SQRT_2 * one[i]).abs() < 1e-12); }
    // An attachment off the centre (rod-arm-y03): the rotation rows fill in too.
    let arm = distance_curvature(d, [[0.0, 0.3, 0.0], [0.0; 3]], 0.3);
    assert!(lumped_curvature(&arm, [true, false], 0)[3..].iter().all(|&g| g > 0.0));
}

#[test]
fn nextgen_point_curvature_lumps_to_its_planar_part_on_the_normal_axis() {
    use super::{lumped_curvature, point_curvature};
    // A goal and arm in the xy plane (FUZZ 1038's rigid AlignPosition sweep): the z row is (0, 0, dt·k·u·a), so the turn
    // about z gets exactly dt·k·|u·a|.
    let (k, dt) = (100.0, 1.0 / 240.0);
    let block = point_curvature([2.0, 0.5, 0.0], [0.5, 0.25, 0.0], k, dt);
    let mut h = [[0.0; 12]; 12];
    for r in 0..3 { for c in 0..3 { h[3 + r][3 + c] = block[3 * r + c]; } }
    let g = lumped_curvature(&h, [true, false], 0);
    assert!((g[5] - dt * k * (2.0 * 0.5 + 0.5 * 0.25)).abs() < 1e-12);
    assert_eq!(g[..3], [0.0; 3]);
}

#[test]
fn nextgen_joint_rows_start_cold_unless_warm() {
    // The one warm rule (NEXTGEN-CORE, CONTROLLER-O): a joint row starts at zero unless its row carries its force over. A
    // Row::warm row starts at its carried impulse, signed as solved and clamped to its bounds; a warm_start_normal row
    // solved as a normal (a taut rope) at its lagged force over the step, at most its bound.
    use super::Kind;
    use super::super::rows::{Jacobian, Row};
    let eq = |kind: Kind, sign: f64, lo: f64, hi: f64| { let mut eq = equation(kind, true, 1.0); eq.sign = sign; eq.lo = lo; eq.hi = hi; eq };
    let row = |warm: bool, normal: bool, impulse: f32| {
        let mut row = Row::single(0, Jacobian { linear: glam::Vec3::X, angular: glam::Vec3::ZERO }, 0.0, [f32::NEG_INFINITY, f32::INFINITY]);
        row.warm = warm;
        row.warm_start_normal = normal;
        row.impulse = impulse;
        row
    };
    let (free, h) = ((f64::NEG_INFINITY, f64::INFINITY), 1.0 / 60.0);
    assert_eq!(eq(Kind::Bounded, 1.0, free.0, free.1).warm_start(&row(true, false, 2.5), h), 2.5);
    assert_eq!(eq(Kind::Bounded, 1.0, free.0, free.1).warm_start(&row(false, false, 2.5), h), 0.0);
    // A one-sided row authored as [−∞, 0] is solved flipped on [0, ∞]: its carried −2.5 starts at 2.5, a carried 3 at 0.
    assert_eq!(eq(Kind::Normal, -1.0, 0.0, f64::INFINITY).warm_start(&row(true, false, -2.5), h), 2.5);
    assert_eq!(eq(Kind::Normal, -1.0, 0.0, f64::INFINITY).warm_start(&row(true, false, 3.0), h), 0.0);
    // A bounded row starts inside its bounds.
    assert_eq!(eq(Kind::Bounded, 1.0, -1.0, 1.0).warm_start(&row(true, false, 2.5), h), 1.0);
    // A taut rope starts at its lagged force over the step, at most its bound; a row not solved as a normal does not.
    let mut rope = eq(Kind::Normal, 1.0, 0.0, f64::INFINITY);
    rope.lagged = 150.0;
    assert_eq!(rope.warm_start(&row(false, true, 0.0), h), 150.0 * h);
    rope.hi = 1.0;
    assert_eq!(rope.warm_start(&row(false, true, 0.0), h), 1.0);
    assert_eq!(eq(Kind::Bounded, 1.0, free.0, free.1).warm_start(&row(false, true, 2.5), h), 0.0);
    // A force or prescribed row never starts warm.
    assert_eq!(eq(Kind::Force, 1.0, free.0, free.1).warm_start(&row(true, false, 2.5), h), 0.0);
    assert_eq!(eq(Kind::Prescribed, 1.0, 0.0, 0.0).warm_start(&row(true, true, 2.5), h), 0.0);
}

const STANDING_ROOT: &str = r#"
    local floor = Instance.new("Part")
    floor.Name, floor.Anchored, floor.Size, floor.Position = "Floor", true, Vector3.new(200, 2, 200), Vector3.new(0, -1, 0)
    floor.Parent = workspace
    local model = Instance.new("Model")
    model.Name = "Walker"
    local root = Instance.new("Part")
    root.Name, root.Size, root.CFrame = "Root", Vector3.new(2, 2, 1), CFrame.new(0, 3, 0)
    root.Parent = model
    local cm = Instance.new("ControllerManager")
    local ground = Instance.new("GroundController")
    ground.GroundOffset = 2
    ground.Parent = cm
    local sensor = Instance.new("ControllerPartSensor")
    sensor.SensorMode, sensor.SearchDistance = Enum.SensorMode.Floor, 6
    sensor.Parent = root
    cm.RootPart, cm.GroundSensor, cm.FacingDirection, cm.ActiveController = root, sensor, Vector3.new(0, 0, -1), ground
    cm.Parent = model
    model.PrimaryPart = root
    model.Parent = workspace
"#;

#[test]
fn nextgen_controller_rows_hold_a_standing_root_without_compliance() {
    // CONTROLLER-O ground-turn: Studio's root reads vy exactly 0 after the 4-tick birth and after each 1/60 step. A compliant
    // stand row leaves −1e-7·g·dt: −8.175e-8 and −3.27e-7. r-engine's f64 iterate stops at −1.7e-20, the gradient's round-off
    // over m + k; Studio's float32 solve lands on 0 (FLOAT-O).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, STANDING_ROOT);
    for _ in 0..2 {
        frames(&vm, &engine, 1);
        run(&vm, &engine, r#"
            local root = workspace.Walker.Root
            assert(root.Position.Y == 3, root.Position.Y)
            assert(math.abs(root.AssemblyLinearVelocity.Y) < 1e-15, root.AssemblyLinearVelocity.Y)
        "#);
    }
}

#[test]
fn nextgen_joint_rows_keep_their_compliance() {
    // A ball socket at the body's centre: block mass m, α = 1e-7/m, so the held body settles at −α·λ = −1e-7·g·dt. The
    // write-back adds the solve's change to the inertial velocity in float32, whose step at g·dt (3.27) is 2^-22: the held
    // body shows that compliance as one such step below 0, where a rigid row writes exactly 0.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        local anchor = Instance.new("Part")
        anchor.Name, anchor.Anchored, anchor.CanCollide, anchor.Size, anchor.Position = "Anchor", true, false, Vector3.one, Vector3.new(0, 20, 0)
        anchor.Parent = workspace
        local body = Instance.new("Part")
        body.Name, body.CanCollide, body.Size, body.Position = "Body", false, Vector3.one * 2, Vector3.new(0, 20, 0)
        body.Parent = workspace
        local a0, a1 = Instance.new("Attachment"), Instance.new("Attachment")
        a0.Parent, a1.Parent = anchor, body
        local ball = Instance.new("BallSocketConstraint")
        ball.Attachment0, ball.Attachment1 = a0, a1
        ball.Parent = workspace
    "#);
    frames(&vm, &engine, 2);
    run(&vm, &engine, r#"
        local vy = workspace.Body.AssemblyLinearVelocity.Y
        local want = -1e-7 * workspace.Gravity / 60
        assert(vy < 0 and math.abs(vy - want) <= 2^-22, vy)
    "#);
}

#[test]
fn nextgen_air_controller_turns_only_with_a_command_or_without_maintained_spin() {
    // CONTROLLER-O batch 7: with MaintainAngularMomentum on, an AirController leaves the yaw free while there is no command
    // (a03turn), turns toward FacingDirection at BaseTurnSpeed as soon as any command stands (m03, along the look), and keeps
    // the spin again once the command ends (m05).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local model = Instance.new("Model")
        model.Name = "Flyer"
        local root = Instance.new("Part")
        root.Name, root.Size, root.CFrame = "Root", Vector3.new(2, 2, 1), CFrame.new(0, 60, 0)
        root.Parent = model
        local cm = Instance.new("ControllerManager")
        local air = Instance.new("AirController")
        air.Parent = cm
        cm.RootPart, cm.FacingDirection, cm.ActiveController = root, Vector3.new(1, 0, 0), air
        cm.Parent = model
        model.PrimaryPart = root
        model.Parent = workspace
    "#);
    fn spin(vm: &mlua::Lua, engine: &std::rc::Rc<Engine>, check: &str) {
        run(vm, engine, &format!(r#"
            local wy = workspace.Flyer.Root.AssemblyAngularVelocity.Y
            assert({check}, wy)
        "#));
    }
    frames(&vm, &engine, 2);
    spin(&vm, &engine, "wy == 0");
    run(&vm, &engine, "workspace.Flyer.ControllerManager.MovingDirection = Vector3.new(0, 0, -1)");
    frames(&vm, &engine, 2);
    spin(&vm, &engine, "math.abs(wy + 8) < 1e-3");
    run(&vm, &engine, "workspace.Flyer.ControllerManager.MovingDirection = Vector3.zero");
    frames(&vm, &engine, 2);
    spin(&vm, &engine, "wy < -7.9 and wy > -8");
}

#[test]
fn nextgen_ground_controller_rests_on_a_slope_along_its_hit_leg() {
    // CONTROLLER-O batch 10: a 2x2x1 root lifted onto a tilted floor. At 10° its footprint's edge rises 0.1675, under 0.2,
    // so the centre's hit decides and the root rests 2.97990 above the slope straight below it (w2a10), not 2.98 along the
    // normal. At 40° the edge rises 0.797 and decides: the root holds in the band from 3.4276 to 3.4566 (b40y*; w2a40
    // rests at 3.42892).
    for (degrees, low, high) in [(10.0, 2.9797, 2.9801), (40.0, 3.4270, 3.4570)] {
        let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
        run(&vm, &engine, &format!(r#"
            local floor = Instance.new("Part")
            floor.Anchored, floor.Size = true, Vector3.new(200, 2, 200)
            floor.CFrame = CFrame.Angles(0, 0, math.rad({degrees})) * CFrame.new(0, -1, 0)
            floor.Parent = workspace
            {STANDING_ROOT}
            workspace.Floor:Destroy()
            workspace.Walker.Root.CFrame = CFrame.new(0, 2.6, 0)
        "#));
        frames(&vm, &engine, 12);
        run(&vm, &engine, &format!(r#"
            local p = workspace.Walker.Root.Position
            local above = p.Y - p.X * math.tan(math.rad({degrees}))
            assert(above > {low} and above < {high}, above)
        "#));
    }
}

#[test]
fn nextgen_ground_controller_walks_up_a_slope_at_its_normal_load() {
    // CONTROLLER-O batch 13: walking up a z-slope the planar bound is μ²·g·max(n.y, cos 30°) against gravity's g·sinθ along
    // it (μ 1.15 for Plastic and the default Friction 2): 199.86 stud/s² at 15° (ua15) and 98.59 at 40° (ua40), not
    // μ²·g − g·sinθ (208.69 and 133.36).
    for (degrees, rate) in [(15.0, 199.86), (40.0, 98.59)] {
        let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
        run(&vm, &engine, &format!(r#"
            local floor = Instance.new("Part")
            floor.Anchored, floor.Size = true, Vector3.new(200, 2, 200)
            floor.CFrame = CFrame.Angles(math.rad({degrees}), 0, 0) * CFrame.new(0, -1, 0)
            floor.Parent = workspace
            {STANDING_ROOT}
            workspace.Floor:Destroy()
            workspace.Walker.Root.CFrame = CFrame.new(0, 2.6, 0)
        "#));
        frames(&vm, &engine, 12);
        run(&vm, &engine, "workspace.Walker.ControllerManager.MovingDirection = Vector3.new(0, 0, -1)");
        frames(&vm, &engine, 2);
        run(&vm, &engine, &format!(r#"
            local up = Vector3.new(0, math.sin(math.rad({degrees})), -math.cos(math.rad({degrees})))
            workspace:SetAttribute("Along", workspace.Walker.Root.AssemblyLinearVelocity:Dot(up))
        "#));
        frames(&vm, &engine, 1);
        run(&vm, &engine, &format!(r#"
            local up = Vector3.new(0, math.sin(math.rad({degrees})), -math.cos(math.rad({degrees})))
            local rate = (workspace.Walker.Root.AssemblyLinearVelocity:Dot(up) - workspace:GetAttribute("Along")) * 60
            assert(math.abs(rate - {rate}) < 0.5, rate)
        "#));
    }
}

#[test]
fn nextgen_swim_controller_brakes_a_stopped_command_by_its_force() {
    // CONTROLLER-O batch 8: without water a SwimController reaches its command in one frame (force 10000), and with no
    // command brakes the planar velocity by 1000/mass a second: 16 → 10.048 → 4.095 → 0 at mass 2.8.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local model = Instance.new("Model")
        model.Name = "Swimmer"
        local root = Instance.new("Part")
        root.Name, root.Size, root.CFrame = "Root", Vector3.new(2, 2, 1), CFrame.new(0, 30, 0)
        root.Parent = model
        local cm = Instance.new("ControllerManager")
        local swim = Instance.new("SwimController")
        swim.Parent = cm
        cm.RootPart, cm.FacingDirection, cm.ActiveController, cm.MovingDirection = root, Vector3.new(0, 0, -1), swim, Vector3.new(1, 0, 0)
        cm.Parent = model
        model.PrimaryPart = root
        model.Parent = workspace
    "#);
    fn speed(vm: &mlua::Lua, engine: &std::rc::Rc<Engine>, want: f64) {
        run(vm, engine, &format!(r#"
            local vx = workspace.Swimmer.Root.AssemblyLinearVelocity.X
            assert(math.abs(vx - {want}) < 1e-3, vx)
        "#));
    }
    frames(&vm, &engine, 2);
    speed(&vm, &engine, 16.0);
    run(&vm, &engine, "workspace.Swimmer.ControllerManager.MovingDirection = Vector3.zero");
    for want in [16.0 - 1000.0 / 2.8 / 60.0, 16.0 - 2000.0 / 2.8 / 60.0, 0.0] {
        frames(&vm, &engine, 1);
        speed(&vm, &engine, want);
    }
}

#[test]
fn nextgen_an_unloaded_contact_at_rest_keeps_its_friction_stiffness() {
    use super::{Eq, Kind, Local};
    let row = |kind: Kind, k: f64| Eq { friction: 0.5, ..equation(kind, false, k) };
    // A cold contact under a body at rest: no normal impulse yet and no trial friction impulse. The pair sticks with
    // its stiffness and no force (Roblox's first solve of a box born resting on a slope, FRICTION-O t10/t11).
    let mut eqs = [row(Kind::Normal, 5.0), row(Kind::Tangent, 4.0), row(Kind::TangentSecond, 2.0)];
    super::NextGen::evaluate(&Local::default(), &mut eqs, 1.0 / 60.0);
    assert_eq!(eqs.map(|eq| eq.p), [0.0; 3]);
    assert_eq!(eqs[1].h, [4.0, 0.0, 2.0]);
    // Slipping with no load, the pair is free.
    eqs[1].target = 1.0;
    super::NextGen::evaluate(&Local::default(), &mut eqs, 1.0 / 60.0);
    assert_eq!(eqs.map(|eq| eq.p), [0.0; 3]);
    assert_eq!(eqs[1].h, [0.0; 3]);
}

#[test]
fn nextgen_a_controller_walk_disc_keeps_its_own_penalty_and_has_no_stick_test() {
    use super::{Eq, Kind, Local};
    // One island: a contact point (normal, tangent pair) and a ControllerManager's stand row with its walk pair, the
    // joint rows `Row::disc` and `Row::tangent` make. Both discs have the coefficient 0.5.
    let contact = |kind: Kind, k: f64, alpha: f64| Eq { friction: 0.5, alpha, ..equation(kind, false, k) };
    let walk = |kind: Kind, k: f64| Eq { friction: if kind == Kind::Normal { 0.5 } else { 0.0 }, ..equation(kind, true, k) };
    let mut eqs = [contact(Kind::Normal, 5.0, 0.0), contact(Kind::Tangent, 1.0, 0.05), contact(Kind::TangentSecond, 1.0, 0.3),
        walk(Kind::Normal, 20.0), walk(Kind::Tangent, 7.0), walk(Kind::TangentSecond, 7.0)];
    super::NextGen::share_tangent_penalties(&mut eqs, &Local::default(), 196.2, 1.0 / 60.0, false, false, true);
    // The contact's tangents take its normal's ρ = 5 (stiffness 1/(1/5 + 0.05) = 4 and 2); the walk keeps the joint
    // penalty each of its rows was given.
    assert_eq!(eqs.map(|eq| eq.rho), [5.0, 5.0, 5.0, 20.0, 7.0, 7.0]);
    assert_eq!(eqs.map(|eq| eq.k), [5.0, 4.0, 2.0, 20.0, 7.0, 7.0]);
    // No load and no trial impulse: the contact pair sticks with its stiffness, the walk has no stick test and is free.
    super::NextGen::evaluate(&Local::default(), &mut eqs, 1.0 / 60.0);
    assert_eq!(eqs.map(|eq| eq.p), [0.0; 6]);
    assert_eq!(eqs[1].h, [4.0, 0.0, 2.0]);
    assert_eq!(eqs[4].h, [0.0; 3]);
    // A slack stand row with a walk that wants to move: still no force.
    eqs[4].target = 100.0;
    super::NextGen::evaluate(&Local::default(), &mut eqs, 1.0 / 60.0);
    assert_eq!([eqs[4].p, eqs[5].p], [0.0; 2]);
    // Loaded: each pair is bounded by 0.5 of its own normal's impulse, the stand row's 40 for the walk and the contact
    // normal's 10 for the contact (5). The walk's stand force is float32 over the float32 step as Studio stores it,
    // f32(40/h32)·h32 = 39.9999980 at 60 Hz, so its disc is 19.9999990; the contact's stays float64.
    for (e, target) in [(0, 2.0), (1, 100.0), (2, 100.0), (3, 2.0), (4, 100.0), (5, 100.0)] { eqs[e].target = target; }
    super::NextGen::evaluate(&Local::default(), &mut eqs, 1.0 / 60.0);
    assert_eq!([eqs[0].p, eqs[3].p], [10.0, 40.0]);
    assert!((eqs[1].p.hypot(eqs[2].p) - 5.0).abs() < 1e-12, "{:?}", eqs.map(|eq| eq.p));
    let h32 = f64::from((1.0f64 / 60.0) as f32);
    let walk_disc = 0.5 * (f64::from((40.0 / h32) as f32) * h32);
    assert!((walk_disc - 19.99999900857597).abs() < 1e-12, "{walk_disc}");
    assert!((eqs[4].p.hypot(eqs[5].p) - walk_disc).abs() < 1e-12, "{:?}", eqs.map(|eq| eq.p));
}

#[test]
fn nextgen_fast_slide_rises_to_the_allowance_floor_from_the_start_of_step_overlap() {
    // A frictionless 3x1x2 box written to 30 stud/s (Roblox's solver trace, 60 and 240 Hz): each step lifts it by
    // f·0.1·(d − a) with d its overlap at the start of the step, f = 4K/(A + 4K) = 0.950254 and a = −0.0025263177. The
    // resting box is on 60 Hz steps, so the write frame is one 1/60 step.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position = true, Vector3.new(170, 2, 5), Vector3.new(0, -1, 0)
        floor.CustomPhysicalProperties = PhysicalProperties.new(0.7, 0, 0, 1, 1)
        floor.Parent = workspace
        local box = Instance.new("Part")
        box.Name, box.Size, box.Position = "Box", Vector3.new(3, 1, 2), Vector3.new(-40, 0.5, 0)
        box.CustomPhysicalProperties = PhysicalProperties.new(0.7, 0, 0, 1, 1)
        box.Parent = workspace
    "#);
    frames(&vm, &engine, 7);
    run(&vm, &engine, "workspace:SetAttribute('Before', workspace.Box.Position.Y) workspace.Box.AssemblyLinearVelocity = Vector3.new(30, 0, 0)");
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local y0, box = workspace:GetAttribute("Before"), workspace.Box
        local creep = -box.AssemblyLinearVelocity.Y
        local y = y0 + 0.950254 * 0.1 * (0.5 - y0 - -0.0025263177) - creep / 60
        assert(math.abs(box.Position.Y - y) < 3e-7, string.format("%.9f against %.9f", box.Position.Y, y))
    "#);
}

#[test]
fn nextgen_thin_block_collides_five_hundredths_thick() {
    // Studio 0.749 zz-probe/thin-plate-rest: a 1-stud cube placed 0.02 above a 0.001-thick plate rests there (0.0183
    // above the plate's real top at frame 89) on the plate's 0.05 collision thickness; r-engine used to let it drop through
    // to rest 0.031 inside the real top.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        local plate = Instance.new("Part")
        plate.Size, plate.Position, plate.Anchored, plate.Parent = Vector3.new(4, 0.001, 4), Vector3.zero, true, workspace
        local cube = Instance.new("Part")
        cube.Name, cube.Size, cube.Position, cube.Parent = "Cube", Vector3.one, Vector3.new(0, 0.0005 + 0.5 + 0.02, 0), workspace
    "#);
    frames(&vm, &engine, 90);
    run(&vm, &engine, r#"
        local gap = workspace.Cube.Position.Y - 0.5 - 0.0005
        assert(gap > 0.01 and gap < 0.0245, gap)
    "#);
}

#[test]
fn nextgen_rolling_ball_allowance_shrinks_once_its_spin_passes_root_gravity() {
    // Roblox (FRICTION-O fo-spin/sunk-*): a ball rolling sunk into a ramp keeps its overlap while |ω|² ≤ |g| and is
    // pushed out toward 0.05·|g|/|ω|² beyond it. A 4-stud ball sunk 0.04 into a 28° ramp keeps it at |ω| ≈ 11 (frame
    // 20) and is lifted by frame 60 (|ω| ≈ 33, allowance 0.009); at the plain 0.05 allowance it would sink to 0.044.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local ramp = Instance.new("Part")
        ramp.Name, ramp.Anchored, ramp.Size = "Ramp", true, Vector3.new(300, 2, 20)
        ramp.CFrame, ramp.Material = CFrame.Angles(0, 0, math.rad(28)), Enum.Material.Wood
        ramp.Parent = workspace
        local ball = Instance.new("Part")
        ball.Name, ball.Shape, ball.Size, ball.Material = "Ball", Enum.PartType.Ball, Vector3.new(4, 4, 4), Enum.Material.Wood
        ball.CFrame = ramp.CFrame * CFrame.new(100, 2.96, 0)
        ball.Parent = workspace
    "#);
    let check = |rule: &str| format!(r#"
        local d = 3 - workspace.Ramp.CFrame:PointToObjectSpace(workspace.Ball.Position).Y
        local w = workspace.Ball.AssemblyAngularVelocity.Magnitude
        assert({rule}, string.format("depth %.5f at |w| %.2f", d, w))
    "#);
    frames(&vm, &engine, 20);
    run(&vm, &engine, &check("w * w < 196.2 and d > 0.04"));
    frames(&vm, &engine, 40);
    run(&vm, &engine, &check("w * w > 600 and d < 0.03"));
}

#[test]
fn nextgen_rolling_allowance_waits_a_step_after_the_slip_stops() {
    // Roblox (FRICTION-O fo-spin/zerog, zero gravity): 4-stud balls sunk 0.04 into a plate. Loaded by a VectorForce of
    // m·196.2 and spun at 20 rad/s, a ball slides to frame 6 and rolls from frame 7 (slip 0.06), but its allowance shrinks
    // toward 0.05·0.1/|ω|² only from frame 8, one step after its slip fell under 1 stud/s: its depth is 0.0200 after
    // frame 7 and 0.0128 after frame 12 (0.0153 and 0.0098 if it shrank at once, 0.020 if never). Spun at 4 rad/s with
    // no load, a ball slips at 8 stud/s for good and keeps the slide allowance 0.032 (0 if it shrank by spin).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local plate = Instance.new("Part")
        plate.Name, plate.Anchored, plate.Size = "Plate", true, Vector3.new(300, 2, 100)
        plate.Position, plate.Material = Vector3.new(0, -1, 0), Enum.Material.Wood
        plate.Parent = workspace
        for _, lane in { { "Loaded", 20, 196.2, -20 }, { "Free", 4, 0, 20 } } do
            local ball = Instance.new("Part")
            ball.Name, ball.Shape, ball.Size, ball.Material = lane[1], Enum.PartType.Ball, Vector3.new(4, 4, 4), Enum.Material.Wood
            ball.Position = Vector3.new(0, 2 - 0.04, lane[4])
            ball.Parent = workspace
            if lane[3] > 0 then
                local at = Instance.new("Attachment", ball)
                local force = Instance.new("VectorForce")
                force.Attachment0, force.RelativeTo, force.ApplyAtCenterOfMass = at, Enum.ActuatorRelativeTo.World, true
                force.Force = Vector3.new(0, -ball:GetMass() * lane[3], 0)
                force.Parent = ball
            end
            ball.AssemblyAngularVelocity = Vector3.new(0, 0, lane[2])
        end
    "#);
    let check = |name: &str, rule: &str| format!(r#"
        local d = 2 - workspace.{name}.Position.Y
        assert({rule}, string.format("{name} depth %.5f", d))
    "#);
    frames(&vm, &engine, 7);
    run(&vm, &engine, &check("Loaded", "d > 0.0185"));
    frames(&vm, &engine, 5);
    run(&vm, &engine, &check("Loaded", "d < 0.016"));
    frames(&vm, &engine, 18);
    run(&vm, &engine, &check("Free", "d > 0.03 and d < 0.036"));
}

#[test]
fn nextgen_a_saturated_spring_applies_its_full_max_force() {
    // CONSTRAINTS-B-O zz-probe spring-soft64 (Studio 0.749): a saturated spring row is flat, so every frame applies the
    // full ±MaxForce·h, flipping side between dual iterations, never the interior backward-Euler force. Two free 0.5-mass
    // cubes stretched 2 past FreeLength 4 (k 64, d 96, MaxForce 64): Roblox moves a by a whole number of MaxForce·h/m
    // steps; the interior force would give a pull of 0.57 stud/s at 60 Hz.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        local function body(name, x)
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position, p.CanCollide = name, Vector3.one, Vector3.new(x, 10, 0), false
            p.CustomPhysicalProperties = PhysicalProperties.new(0.5, 0, 0)
            p.Parent = workspace
            return p
        end
        local a, b = body("A", 0), body("B", 4)
        local spring = Instance.new("SpringConstraint")
        spring.FreeLength, spring.Stiffness, spring.Damping, spring.MaxForce = 4, 64, 96, 64
        spring.Attachment0, spring.Attachment1 = Instance.new("Attachment", a), Instance.new("Attachment", b)
        spring.Parent = a
    "#);
    frames(&vm, &engine, 2);
    run(&vm, &engine, r#"workspace.B.CFrame = CFrame.new(6, 10, 0)"#);
    frames(&vm, &engine, 1);
    run(&vm, &engine, r#"
        local a = workspace.A
        local steps = a.AssemblyLinearVelocity.X / (64 / 240 / a.AssemblyMass)
        assert(math.abs(steps) >= 0.999 and math.abs(steps - math.round(steps)) < 2e-3,
            "the spring applied an interior force: " .. tostring(a.AssemblyLinearVelocity.X))
    "#);
}

#[test]
fn nextgen_friction_basis_crosses_z_only_when_the_normal_leads_along_x() {
    // Studio's tangents: t1 = normalize(n × Z) when |n.x| is the largest component, normalize(X × n) otherwise.
    use glam::Vec3;
    let basis = |n: Vec3| super::NextGen::friction_basis(n, false);
    // A float32 floor normal 0.99999994 long still gets tangents exactly square to it.
    let floor = Vec3::new(0.0, 0.99999994, 0.0);
    assert_eq!(basis(floor), (Vec3::new(0.0, 0.0, 1.0), Vec3::new(1.0, 0.0, 0.0)));
    for n in [Vec3::new(0.8, 0.6, 0.0), Vec3::new(-0.70710677, 0.5, 0.5), Vec3::new(0.3, 0.1, 0.95), Vec3::new(0.6, 0.64, -0.48)] {
        let (t1, t2) = basis(n);
        let d = n.normalize();
        let a = d.abs();
        let expected = if a.x > a.y && a.x > a.z { d.cross(Vec3::Z) } else { Vec3::X.cross(d) }.normalize();
        assert_eq!(t1, expected, "{n}");
        assert!(t1.dot(d).abs() < 1e-7 && t2.dot(d).abs() < 1e-7 && t1.dot(t2).abs() < 1e-7, "{n}");
        assert!((t1.length() - 1.0).abs() < 1e-6 && (t2.length() - 1.0).abs() < 1e-6, "{n}");
    }
    // x largest: n × Z lies in the xy plane; z largest with |x| > |y| still takes X × n, which has no x.
    assert_eq!(basis(Vec3::new(0.8, 0.6, 0.0)).0.z, 0.0);
    assert_eq!(basis(Vec3::new(0.3, 0.1, 0.95).normalize()).0.x, 0.0);
    // The kill switch keeps main's basis: glam's on the unit normal, square to the short floor normal too.
    for n in [Vec3::new(0.8, 0.6, 0.0), floor] {
        let d = n.normalize();
        let t1 = d.any_orthonormal_vector();
        assert_eq!(super::NextGen::friction_basis(n, true), (t1, d.cross(t1)), "{n}");
    }
}

#[test]
fn nextgen_lying_cylinder_rolls_and_rocks_from_its_first_witness() {
    // TRIAGE-O fuzz-nextgen-cuts: a 2x2x2 cylinder set at rest on a 240x1x240 floor starts from one point, an
    // early-stopped GJK witness. At the origin it sits 1.727e-3 across the axis and Studio rolls the cylinder about
    // its axis at 0.2256 rad/s² (ω_x −9.420e-3 after frame 2, −2.071e-2 after frame 5, vz = ω_x·r). At (5, 1, −1.5)
    // under gravity 96 it sits 0.0393 along the axis and the cylinder rocks about the vertical (ω_z −0.0397 a frame)
    // until the far end's point comes, then stops (Studio: ω_z −0.0597 after frame 1, +1.0e-3 after frame 2). The far
    // end comes once the rock has turned the cylinder 1e-3, which on the cuts' world phase 2 is after frame 1.
    for (gravity, at) in [(196.2, "Vector3.new(0, 1, 0)"), (96.0, "Vector3.new(5, 1, -1.5)")] {
        let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
        super::super::set_test_clock(&engine, Some(2), None);
        run(&vm, &engine, &format!(r#"
            workspace.Gravity = {gravity}
            local floor = Instance.new("Part")
            floor.Name, floor.Anchored, floor.Size, floor.Position = "Floor", true, Vector3.new(240, 1, 240), Vector3.new(0, -0.5, 0)
            floor.Parent = workspace
            local c = Instance.new("Part")
            c.Name, c.Shape, c.Size, c.Position = "Cyl", Enum.PartType.Cylinder, Vector3.new(2, 2, 2), {at}
            c.Parent = workspace
        "#));
        let record = |name: &str| run(&vm, &engine, &format!("workspace:SetAttribute('{name}', workspace.Cyl.AssemblyAngularVelocity)"));
        frames(&vm, &engine, 1);
        record("w1");
        frames(&vm, &engine, 1);
        record("w2");
        frames(&vm, &engine, 3);
        run(&vm, &engine, &format!(r#"
            local c, w1, w2 = workspace.Cyl, workspace:GetAttribute("w1"), workspace:GetAttribute("w2")
            local w5 = c.AssemblyAngularVelocity
            if {gravity} > 100 then
                local gained = w5.X - w2.X
                assert(gained < -0.0102 and gained > -0.0124, string.format("ω_x gained %.5f over frames 3-5", gained))
                assert(math.abs(c.AssemblyLinearVelocity.Z - w5.X) < 0.001, string.format("vz %.5f against ω_x %.5f", c.AssemblyLinearVelocity.Z, w5.X))
            else
                assert(w1.Z < -0.03 and w1.Z > -0.07, string.format("ω_z %.5f after frame 1", w1.Z))
                assert(math.abs(w5.Z - w2.Z) < 0.01, string.format("ω_z %.5f after frame 2 and %.5f after frame 5", w2.Z, w5.Z))
            end
        "#));
    }
}

#[test]
fn nextgen_friction_carries_as_its_basis_components() {
    // FRICTION-O (fo-probe/link-land-motor f20, belt-train-transfer f4): Studio starts a warm point's tangent rows from
    // the components its friction had in the point's last basis, as they are, also where the basis flips between n × X
    // and n × Z. A contact crossing |n.x| = |n.y| in the xy plane: the slope friction, carried along the old t2, starts
    // along the new t2 (-Z), not along the new t1 down the slope as the projection would.
    use super::super::contact::Impulse;
    use glam::Vec3;
    let basis = |n: Vec3| super::NextGen::friction_basis(n, false);
    let warm_on = |before: Vec3, after: Vec3, components: [f32; 2]| {
        let (o1, o2) = basis(before);
        let warm = Impulse { basis: components, tangent: o1 * components[0] + o2 * components[1], ..Default::default() };
        let (t1, t2) = basis(after);
        (super::NextGen::warm_tangents(&warm, t1, t2, false), super::NextGen::warm_tangents(&warm, t1, t2, true))
    };
    let (rule, world) = warm_on(Vec3::new(0.70, 0.714, 0.0).normalize(), Vec3::new(0.714, 0.70, 0.0).normalize(), [0.0, 112.0]);
    assert!((basis(Vec3::new(0.714, 0.70, 0.0)).1 - Vec3::NEG_Z).length() < 1e-6);
    // Studio's relative sign (belt-train-transfer's Marker): friction down the slope before the flip is -Z after it.
    assert!(basis(Vec3::new(0.70, 0.714, 0.0)).1.x > 0.0 && basis(Vec3::new(0.70, 0.714, 0.0)).1.y < 0.0);
    assert_eq!(rule, [0.0, 112.0]);
    assert!((world[0] - 111.98).abs() < 0.01 && world[1].abs() < 1e-4, "the kill switch projects: {world:?}");
    // Without a flip the two differ only by the turn: 1.1° here.
    let (rule, world) = warm_on(Vec3::new(0.3, 0.95, 0.0).normalize(), Vec3::new(0.32, 0.947, 0.0).normalize(), [30.0, 112.0]);
    assert_eq!(rule, [30.0, 112.0]);
    assert!((world[0] - 30.0).abs() < 0.01 && (world[1] - 112.0).abs() < 0.03, "{world:?}");

    // The solve stores the components with the world-space force: a ball resting on an anchored ball, its slope
    // friction up the slope, against t2 = n × (X × n).
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        local function ball(name, d, pos, anchored)
            local p = Instance.new("Part")
            p.Name, p.Shape, p.Size, p.Position, p.Anchored = name, Enum.PartType.Ball, Vector3.one * d, pos, anchored
            p.Parent = workspace
        end
        ball("Hill", 22, Vector3.new(0, 20, 0), true)
        local a = math.rad(47)
        ball("Ball", 2, Vector3.new(0, 20, 0) + Vector3.new(math.cos(a), math.sin(a), 0) * 11.999, false)
    "#);
    let mut checked = 0;
    for _ in 0..12 {
        crate::scheduler::step(&vm, &engine, Some(1.0 / 240.0)).unwrap();
        let state = engine.state.borrow();
        let Some((_, cache)) = state.physics.as_ref().unwrap().contacts.current.first() else { continue };
        let p = cache.points[0];
        if cache.len != 1 || p.tangent == Vec3::ZERO { continue; }
        let (t1, t2) = basis(cache.normal);
        assert!((t1 * p.basis[0] + t2 * p.basis[1] - p.tangent).length() <= 1e-5 * p.tangent.length(), "{:?} {}", p.basis, p.tangent);
        assert!(p.basis[0].abs() < 1e-3 && p.basis[1] < -100.0, "{:?}", p.basis);
        checked += 1;
    }
    assert!(checked >= 8, "{checked}");
}

#[test]
fn nextgen_box_admission_seeds_waiting_pairs_to_a_bounded_fixpoint() {
    // `seed_waiting` with waiting pairs (`out` index, ends). Admission only turns a pair on, so no pair can flip in and
    // out: the loop ends within waiting.len() + 1 passes, and a chain listed from its far end takes exactly that many.
    let seed = |waiting: &[(usize, [usize; 2])], seeds: &[usize], bodies: usize| {
        let mut seeded = vec![false; bodies];
        for &id in seeds { seeded[id] = true; }
        let mut out = vec![Some(false); waiting.len()];
        let passes = super::seed_waiting(waiting, &mut seeded, &mut out);
        (out, seeded, passes)
    };
    let chain = [(0, [2, 3]), (1, [1, 2]), (2, [0, 1])];
    assert_eq!(seed(&chain, &[0], 4), (vec![Some(true); 3], vec![true; 4], chain.len() + 1));
    // A cycle with no seed stays waiting after one pass.
    let cycle = [(0, [0, 1]), (1, [1, 2]), (2, [2, 0])];
    assert_eq!(seed(&cycle, &[], 3), (vec![Some(false); 3], vec![false; 3], 1));
    // A seeded cycle with a chain off it, and a cycle not joined to it: every order of the list admits the same pairs.
    let mixed = [(0, [0, 1]), (1, [1, 2]), (2, [2, 0]), (3, [2, 3]), (4, [5, 6]), (5, [6, 7]), (6, [7, 5]), (7, [3, 4])];
    let admitted: Vec<_> = (0..8).map(|i| Some(![4, 5, 6].contains(&i))).collect();
    let reached: Vec<_> = (0..8).map(|id| id <= 4).collect();
    type Pair = (usize, [usize; 2]);
    fn orders(list: &mut Vec<Pair>, k: usize, each: &mut dyn FnMut(&[Pair])) {
        if k == list.len() { return each(list); }
        for i in k..list.len() {
            list.swap(k, i);
            orders(list, k + 1, each);
            list.swap(k, i);
        }
    }
    let mut count = 0;
    orders(&mut mixed.to_vec(), 0, &mut |list: &[(usize, [usize; 2])]| {
        let (out, seeded, passes) = seed(list, &[0], 8);
        assert_eq!((&out, &seeded), (&admitted, &reached), "{list:?}");
        assert!(passes <= list.len() + 1, "{list:?}: {passes} passes");
        count += 1;
    });
    assert_eq!(count, 40320);
}

#[test]
fn nextgen_box_admission_seeds_the_tower_to_its_fixpoint() {
    // Studio 0.749 float-probes/tower-levels at world phase 3 (takes 7 and 8, identical): ten 2-stud cubes created
    // exactly touching on an anchored floor. Their co-fall leaves 1-ulp overlaps between free levels, which wait until a
    // seeded level reaches them. r-engine is within 1.9e-6 of Studio over the 12 frames; seeding in one pass instead of to the
    // fixpoint leaves L10 0.41 stud low on frame 7 and L8 0.28 stud high on frame 12.
    let (vm, engine) = make(Some(PhysicsSolver::NextGeneration));
    super::super::set_test_clock(&engine, Some(3), None);
    run(&vm, &engine, r#"
        local material = PhysicalProperties.new(1, 0.5, 0, 1, 1)
        local floor = Instance.new("Part")
        floor.Anchored, floor.Size, floor.Position = true, Vector3.new(130, 2, 130), Vector3.new(0, -1, 0)
        floor.CustomPhysicalProperties, floor.Parent = material, workspace
        for level = 1, 10 do
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = "L" .. level, Vector3.one * 2, Vector3.new(0, 2 * level - 1, 0)
            p.CustomPhysicalProperties, p.Parent = material, workspace
        end
    "#);
    let studio = [
        (7, "0.985542893, 2.90893102, 4.79824400, 6.64396191, 8.62763309, 10.4235058, 12.1511736, 13.7972879, 15.7914705, 17.7886181"),
        (12, "0.969436526, 2.88078427, 4.77134752, 6.63553905, 8.58934975, 10.4226637, 12.2152405, 13.9631863, 15.9394035, 17.9274921"),
    ];
    let mut frame = 0;
    for (at, heights) in studio {
        frames(&vm, &engine, at - frame);
        frame = at;
        run(&vm, &engine, &format!(r#"
            for level, y in {{{heights}}} do
                local got = workspace["L" .. level].Position.Y
                assert(math.abs(got - y) < 1e-5, `frame {at} L{{level}} at {{got}}, Studio {{y}}`)
            end
        "#));
    }
}

#[test]
fn nextgen_a_body_born_off_its_rail_curves_its_position_step_as_studio() {
    // fuzz-reduce-c1/r1350-nocontact, Studio 0.749 trace solve 1:0: a 71.6-mass cylinder (a welded ballast in its
    // assembly) born 4.5 studs off a PrismaticConstraint's rail to an anchored pivot. Studio's first position step moves it
    // 0.271896498 stud and turns it 0.04941154 rad (max_position_correction). Without the rail's curvature: 0.346823.
    use super::{Blocks, Kind, Local, NextGen, FIXED};
    let m = 71.6048355102539;
    let inertia = [63.70270538330078, -0.9072059988975525, 1.832629550335696e-7, -0.9072059988975525, 82.21844482421875,
        -4.049707412719727, 1.832629550335696e-7, -4.049708366394043, 68.4166488647461];
    let inv_inertia = [0.01570039428770542, 0.0001737461716402322, 0.000010284314157615881, 0.0001737461716402322,
        0.012200208380818367, 0.0007221527630463243, 0.000010284316886099987, 0.000722152937669307, 0.014659070409834385];
    let local = Local { id: vec![0], m: vec![m], inv_m: vec![1.0 / m], inertia: vec![inertia], inv_inertia: vec![inv_inertia],
        vt: vec![[0.0; 6]], v: vec![[0.0; 6]], v0: vec![[0.0; 6]] };
    // The rail's two rows (block 0) at the pivot's arm, then the three rotation locks (block 1), with the shifts r-engine logged.
    let arm = [3.974331298, -0.006417247368, 0.0];
    let rows: [([f64; 6], u16, f64); 5] = [
        ([0.70710688829422, -0.6830127835273743, 0.1830127239227295, -0.0011744429357349873, -0.7273532152175903, -2.7099814414978027], 0, 0.30000001192092896),
        ([0.0, -0.2588191032409668, -0.9659260511398315, 0.006198612507432699, 3.8389101028442383, -1.0286328792572021], 0, -3.725290298461914e-9),
        ([0.0, 0.0, 0.0, -0.7071067690849304, -0.6830129027366638, 0.18301275372505188], 1, -0.01921672932803631),
        ([0.0, 0.0, 0.0, 0.70710688829422, -0.6830127835273743, 0.1830127239227295], 1, 0.046393319964408875),
        ([0.0, 0.0, 0.0, 0.0, -0.2588191032409668, -0.9659260511398315], 1, -0.014745524153113365),
    ];
    let step = |rail: bool| {
        let mut eqs: Vec<_> = rows.iter().map(|&(j, block, shift)| {
            let mut eq = equation(Kind::Bounded, true, 0.0);
            eq.local = [0, FIXED];
            eq.j[0] = j;
            eq.lo = f64::NEG_INFINITY;
            eq.block = block;
            eq.angular = block == 1;
            eq.shift = shift;
            eq.positional = true;
            if block == 0 && rail { (eq.arm, eq.rail) = (Some([arm, [0.0; 3]]), true); }
            eq
        }).collect();
        let (mut grad, mut delta, mut dense, mut diag) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (shift, _) = NextGen::position_stage(&local, &mut eqs, 196.2, 1.0 / 240.0, &mut grad, &mut delta, &mut dense, &mut diag,
            &mut Default::default(), &mut Blocks::default(), 1, 30, 0, None);
        let d = shift[0];
        ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt(), (d[3] * d[3] + d[4] * d[4] + d[5] * d[5]).sqrt())
    };
    let (moved, turned) = step(true);
    assert!((moved - 0.271896498).abs() < 2e-6 && (turned - 0.04941154).abs() < 2e-6, "{moved} {turned}");
    let (moved, turned) = step(false);
    assert!((moved - 0.346823).abs() < 2e-6 && (turned - 0.052062).abs() < 2e-6, "{moved} {turned}");
}

#[test]
fn nextgen_rail_curvature_is_the_hessian_of_the_rail_gap_on_both_ends() {
    // C = (R₀n)·(p₁ − p₀): the normal on end 0, the point at end 1's attachment, arms D (end 0) and r (end 1). Checked
    // against central differences of C over both ends' (linear, angular) coordinates.
    use super::{rail_curvature, Kind};
    let (n, d, r) = ([0.48, -0.6, 0.64], [2.5, -0.75, 1.25], [0.3, 0.9, -0.4]);
    let dt = 1.0 / 240.0;
    let mut eq = equation(Kind::Bounded, true, 1.0);
    eq.j[0][..3].copy_from_slice(&n);
    eq.target = 1.0 / dt;
    let h = rail_curvature(&[eq], [d, r], [true, true], dt);
    let rotate = |t: [f64; 3], x: [f64; 3]| {
        let angle = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
        if angle == 0.0 { return x; }
        let k = t.map(|v| v / angle);
        let (c, s) = (angle.cos(), angle.sin());
        let kx = [k[1] * x[2] - k[2] * x[1], k[2] * x[0] - k[0] * x[2], k[0] * x[1] - k[1] * x[0]];
        let kd = k[0] * x[0] + k[1] * x[1] + k[2] * x[2];
        std::array::from_fn(|i| x[i] * c + kx[i] * s + k[i] * kd * (1.0 - c))
    };
    // End 0's own point cancels against its normal's turn, so p₁ − c₀' is all C needs: D − r + x₁ + R₁r − x₀.
    let gap = |q: [f64; 12]| {
        let normal = rotate([q[3], q[4], q[5]], n);
        let turned = rotate([q[9], q[10], q[11]], r);
        (0..3).map(|i| normal[i] * (d[i] - r[i] + q[6 + i] + turned[i] - q[i])).sum::<f64>()
    };
    let e = 1e-4;
    for a in 0..12 { for b in 0..12 {
        let at = |sa: f64, sb: f64| { let mut q = [0.0; 12]; q[a] += sa * e; q[b] += sb * e; gap(q) };
        let exact = (at(1.0, 1.0) - at(1.0, -1.0) - at(-1.0, 1.0) + at(-1.0, -1.0)) / (4.0 * e * e);
        assert!((h[a][b] - exact).abs() < 1e-6, "{a},{b}: {} vs {exact}", h[a][b]);
    } }
}

#[test]
fn nextgen_trace_position_term_counts_the_turn() {
    // Studio's position-stage inertial term is ½·Δuᵀ·W·Δu over the move and the turn: fuzz-reduce-c1/r1314-nocontact's
    // rope corrects by rotation alone and Studio logs 3612.8663, where a move-only term logged 0.
    let (m, dt) = (8.0f64, 1.0 / 240.0);
    let local = super::Local { m: vec![m], inertia: vec![[2.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 4.0]], ..super::Local::default() };
    let shift = [[0.1, 0.0, 0.0, 0.01, 0.02, 0.0]];
    let mut step = super::trace::Step::new(0, 0, 0, dt, 1, &[], &[m], 1, 1, false);
    step.position(&local, &[], &shift, dt);
    let logged = step.finish(&local, &shift, dt)["stages"]["position"]["inertial_term_after"].as_f64().unwrap();
    let a = m.powf(0.3);
    let expected = (0.5 * a * 0.01 + 0.5 * a * 20.0 / m * (2.0 * 1e-4 + 3.0 * 4e-4)) / (dt * dt);
    assert!((logged - expected).abs() <= 1e-9 * expected, "{logged} vs {expected}");
}
